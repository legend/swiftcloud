//! Library sync (CoreKit `Library/Libraries.swift`: `LikesLibrary`, `RepostLibrary`,
//! `FollowLibrary`, `HistoryStore`; `Library/Unavailable.swift`: `UnavailableLibrary`).
//!
//! Likes are cache-first. `load` paints from the store, then decides how much network
//! it needs: a full sync when the last one is older than 6 h, the cache is empty, or
//! the availability check never ran; otherwise one cheap request (the newest 50 like
//! ids) that triggers a full sync only when the head changed. A full sync pages the
//! like ids 200 at a time (`me/track_likes/ids`, ~0.2 s/page), then looks every id up
//! fresh in batches of 50 (`Catalog::availability`), which both refreshes metadata
//! and finds likes SoundCloud no longer serves; if that fails it falls back to
//! hydrating only what the cache lacks.
//!
//! Unavailable tracks: removed tracks (deleted, private, taken down: all a plain 404)
//! keep their id in the like ids but vanish from every lookup, so a like id that the
//! batch leaves out and a single lookup answers 404/403 is recorded as removed, with
//! the date it was first seen; listed tracks with `policy: BLOCK` are recorded as
//! blocked. Playlists drop removed tracks silently, so the store diffs each playlist
//! against its previous copy (`PlaylistDrop`) and [`UnavailableLibrary::check_playlist_drops`]
//! confirms which of those are really gone.
//!
//! Like/unlike, repost and follow writes go to the official API and are optimistic:
//! state changes first and rolls back if the request fails.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::api::{ApiClient, Method};
use crate::catalog::Embed;
use crate::catalog::{Availability, Catalog};
use crate::dto::{urn, TrackInfo};
use crate::error::{Error, Result};
use crate::sync_store::{now_secs, SyncStore, UnavailableReason, UnavailableRecord};

/// The signed-in SoundCloud user id, if any (Swift's `userIDProvider`).
pub type AccountProvider = Arc<dyn Fn() -> Option<i64> + Send + Sync>;

/// A fixed account (CLI, tests).
pub fn fixed_account(id: Option<i64>) -> AccountProvider {
    Arc::new(move || id)
}

/// Id sets kept in the cache (`kv`) between runs, one key per account, so the follow and
/// repost states show at once and the next launch refreshes them (Swift keeps them in
/// memory only and waits for the network).
fn saved_ids(catalog: &Catalog, key: &str) -> Option<HashSet<i64>> {
    let raw = catalog.store().value(key)?;
    serde_json::from_str::<Vec<i64>>(&raw).ok().map(|v| v.into_iter().collect())
}

fn save_ids(catalog: &Catalog, key: &str, ids: &HashSet<i64>) {
    let mut v: Vec<i64> = ids.iter().copied().collect();
    v.sort_unstable();
    if let Ok(s) = serde_json::to_string(&v) {
        catalog.store().set_value(key, &s);
    }
}

/// Page size of the `…/ids` endpoints (the observed maximum).
pub const IDS_PAGE: usize = 200;
/// How old a likes sync may get before `load` runs a full one (6 h).
pub const LIKES_SYNC_INTERVAL_SECS: i64 = 6 * 3600;
/// The cheap head check compares this many of the newest like ids.
pub const LIKES_HEAD: usize = 50;

const LAST_SYNC_KEY: &str = "likes.last_synced_at";
const AVAILABILITY_KEY: &str = "likes.availability_checked";

fn order_key(account: i64) -> String {
    format!("likes.order.{account}")
}

fn synced_key(account: i64) -> String {
    format!("{LAST_SYNC_KEY}.{account}")
}

/// The likes cache (`like_index` and its sync time, the Swift layout) holds the active
/// account's likes. Leaving an account puts its copy aside in the kv, entering one puts
/// its own back, so a switch repaints Liked Tracks at once and the load after it is the
/// one-request head check — not a full re-sync of every like on every switch. `to`:
/// None when signing out (the cache is left empty). An account never seen starts empty,
/// and its first load is the full sync.
pub fn swap_like_cache(store: &dyn SyncStore, from: Option<i64>, to: Option<i64>) {
    if from == to {
        return;
    }
    if let Some(from) = from {
        store.set_value(&order_key(from), &serde_json::to_string(&store.like_order()).unwrap_or_default());
        match store.value(LAST_SYNC_KEY) {
            Some(at) => store.set_value(&synced_key(from), &at),
            None => store.delete_value(&synced_key(from)),
        }
    }
    let ids: Vec<i64> =
        to.and_then(|id| store.value(&order_key(id))).and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default();
    store.set_like_order(&ids);
    match to.and_then(|id| store.value(&synced_key(id))) {
        Some(at) => store.set_value(LAST_SYNC_KEY, &at),
        None => store.delete_value(LAST_SYNC_KEY),
    }
}

/// A removed account's put-aside likes go with it.
pub fn forget_like_cache(store: &dyn SyncStore, account: i64) {
    store.delete_value(&order_key(account));
    store.delete_value(&synced_key(account));
}

/// What `LikesLibrary::load` ended up doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LikesRefresh {
    /// Signed out: cache only.
    CacheOnly,
    /// The newest likes matched the cache; nothing else fetched.
    HeadUnchanged,
    /// A full sync ran (stale, empty, never checked, or the head changed).
    FullSync,
    /// The head check failed (offline/expired); the cache stays usable.
    HeadCheckFailed,
}

/// A full likes sync starting or ending (`LikesLibrary::with_sync_observer`): the Mac app's
/// `isRefreshing` flipping, with `lastError` carried by the end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LikesSync {
    Started,
    /// Done; the error is the sync's failure (None: it worked).
    Finished(Option<String>),
}

#[derive(Default)]
struct LikesState {
    tracks: Vec<TrackInfo>,
    liked_ids: HashSet<i64>,
    is_loaded: bool,
    last_synced_at: Option<f64>,
    last_error: Option<String>,
}

/// Cached likes with optimistic like/unlike and background refresh. Thread-safe.
pub struct LikesLibrary {
    catalog: Arc<Catalog>,
    account: AccountProvider,
    unavailable: Option<Arc<UnavailableLibrary>>,
    /// Removed tracks that still play here (downloaded) stay in the list.
    keep_visible: Box<dyn Fn() -> HashSet<i64> + Send + Sync>,
    state: Mutex<LikesState>,
    syncing: Mutex<()>,
    observer: Option<Box<dyn Fn(LikesSync) + Send + Sync>>,
}

impl LikesLibrary {
    pub fn new(catalog: Arc<Catalog>, account: AccountProvider) -> Self {
        Self {
            catalog,
            account,
            unavailable: None,
            keep_visible: Box::new(HashSet::new),
            state: Mutex::default(),
            syncing: Mutex::new(()),
            observer: None,
        }
    }

    /// Told when a full sync starts and when it ends, on the thread that runs it (the
    /// state is already updated: `tracks`, `last_error`, `last_synced_at`).
    pub fn with_sync_observer(mut self, f: impl Fn(LikesSync) + Send + Sync + 'static) -> Self {
        self.observer = Some(Box::new(f));
        self
    }

    /// Record availability results after each full sync (AppCore's wiring).
    pub fn with_unavailable(mut self, lib: Arc<UnavailableLibrary>) -> Self {
        self.unavailable = Some(lib);
        self
    }

    pub fn with_keep_visible(mut self, f: impl Fn() -> HashSet<i64> + Send + Sync + 'static) -> Self {
        self.keep_visible = Box::new(f);
        self
    }

    /// Newest first.
    pub fn tracks(&self) -> Vec<TrackInfo> {
        self.state.lock().unwrap().tracks.clone()
    }

    pub fn total_count(&self) -> usize {
        self.state.lock().unwrap().liked_ids.len()
    }

    pub fn is_liked(&self, id: i64) -> bool {
        self.state.lock().unwrap().liked_ids.contains(&id)
    }

    pub fn is_loaded(&self) -> bool {
        self.state.lock().unwrap().is_loaded
    }

    /// Unix seconds of the last completed full sync.
    pub fn last_synced_at(&self) -> Option<f64> {
        self.state.lock().unwrap().last_synced_at
    }

    pub fn last_error(&self) -> Option<String> {
        self.state.lock().unwrap().last_error.clone()
    }

    /// Like position (0 = newest), for SmartShuffle's recency weighting.
    pub fn like_positions(&self) -> HashMap<i64, usize> {
        let st = self.state.lock().unwrap();
        let mut out = HashMap::with_capacity(st.tracks.len());
        for (i, t) in st.tracks.iter().enumerate() {
            out.entry(t.id()).or_insert(i);
        }
        out
    }

    /// Paint from cache, then refresh as described in the module docs.
    pub fn load(&self) -> LikesRefresh {
        self.reload_from_cache();
        let store = self.catalog.store();
        let last = store.value(LAST_SYNC_KEY).and_then(|s| s.parse::<f64>().ok());
        self.state.lock().unwrap().last_synced_at = last;
        if (self.account)().is_none() {
            return LikesRefresh::CacheOnly;
        }
        let stale = last.is_none_or(|ts| now_secs() as f64 - ts > LIKES_SYNC_INTERVAL_SECS as f64);
        // Builds from before the availability check: run it once now, not in up to 6 h.
        let never_checked = store.value(AVAILABILITY_KEY).is_none();
        let empty = self.state.lock().unwrap().tracks.is_empty();
        if stale || empty || never_checked {
            self.sync();
            return LikesRefresh::FullSync;
        }
        self.check_head()
    }

    pub fn reset(&self) {
        *self.state.lock().unwrap() = LikesState::default();
    }

    fn reload_from_cache(&self) {
        let store = self.catalog.store();
        let ids = store.like_order();
        // Tracks SoundCloud removed stay liked (and listed under Unavailable), not
        // here, unless they're downloaded and still play.
        let keep = (self.keep_visible)();
        let gone: HashSet<i64> = (self.account)()
            .map(|a| store.unavailable_ids(a, "likes", Some(UnavailableReason::Removed)))
            .unwrap_or_default()
            .into_iter()
            .filter(|id| !keep.contains(id))
            .collect();
        let visible: Vec<i64> = ids.iter().copied().filter(|id| !gone.contains(id)).collect();
        let tracks = store.tracks(&visible);
        let mut st = self.state.lock().unwrap();
        st.tracks = tracks;
        st.liked_ids = ids.into_iter().collect();
        st.is_loaded = true;
    }

    /// One request: if the newest 50 like ids match the cache, nothing changed.
    pub fn check_head(&self) -> LikesRefresh {
        let head = match liked_head(&self.catalog) {
            Ok(head) => head,
            Err(_) => return LikesRefresh::HeadCheckFailed,
        };
        let cached: Vec<i64> = self.state.lock().unwrap().tracks.iter().take(head.len()).map(TrackInfo::id).collect();
        if head == cached {
            return LikesRefresh::HeadUnchanged;
        }
        self.sync();
        LikesRefresh::FullSync
    }

    /// Full sync (refresh button). Concurrent callers wait for the running one.
    pub fn sync(&self) {
        let _one = self.syncing.lock().unwrap();
        self.notify(LikesSync::Started);
        let error = self.perform_sync().err().map(|e| e.describe());
        self.state.lock().unwrap().last_error = error.clone();
        self.notify(LikesSync::Finished(error));
    }

    fn notify(&self, event: LikesSync) {
        if let Some(f) = &self.observer {
            f(event);
        }
    }

    fn perform_sync(&self) -> Result<()> {
        let store = self.catalog.store();
        let account = (self.account)();
        let before = store.like_order();
        let (ids, complete) = liked_ids(&self.catalog)?;
        crate::diag!("likes: {} ids read; painting them", ids.len());
        // The list paints at once: the lookups that follow only decide which of these
        // SoundCloud no longer has, and those drop out as they are found.
        if (self.account)() == account {
            store.set_like_order(&ids);
            self.reload_from_cache();
        }
        // Fresh lookup of every like (refreshes metadata, finds removed tracks); falls
        // back to hydrating only what the cache lacks.
        // The likes known to be gone are asked for too, and, where the list can't carry
        // taken-down tracks (the official api's), the ones that left it since last time.
        let mut asked = ids.clone();
        let listed: HashSet<i64> = ids.iter().copied().collect();
        let mut lost: Vec<i64> = match complete {
            true => Vec::new(),
            false => before.into_iter().filter(|id| !listed.contains(id)).collect(),
        };
        let gone = self.unavailable.as_ref().map(|u| u.gone_likes()).unwrap_or_default();
        asked.extend(gone.into_iter().chain(lost.iter().copied()).filter(|id| !listed.contains(id)));
        asked.sort_unstable();
        asked.dedup();
        let availability = self.catalog.availability(&asked);
        // The account switched while this ran (a sync of thousands takes a while): these
        // are the old account's likes, and the cache is the new one's now.
        if (self.account)() != account {
            return Ok(());
        }
        match availability {
            Ok(result) => {
                if let Some(u) = &self.unavailable {
                    lost.extend(&ids);
                    u.record_likes(&lost, &result);
                }
                store.set_value(AVAILABILITY_KEY, "1");
            }
            Err(_) => {
                let _ = self.catalog.tracks(&ids);
            }
        }
        // The looked-up tracks are in the store now: the list reads them.
        if (self.account)() == account {
            self.reload_from_cache();
        }
        let now =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        store.set_value(LAST_SYNC_KEY, &now.to_string());
        self.state.lock().unwrap().last_synced_at = Some(now);
        Ok(())
    }

    /// Optimistic toggle (`POST|DELETE likes/tracks/<urn>` on the official API); rolls
    /// back and returns the error on failure. `track` lets a like appear immediately
    /// even when it isn't cached yet.
    pub fn toggle_like(&self, track: &TrackInfo) -> Result<()> {
        let was = self.is_liked(track.id());
        self.apply(!was, track);
        let method = if was { Method::Delete } else { Method::Post };
        match self.catalog.official().request(method, &format!("likes/tracks/{}", track.urn()), None) {
            Ok(_) => Ok(()),
            Err(e) => {
                self.apply(was, track);
                Err(e)
            }
        }
    }

    fn apply(&self, liked: bool, track: &TrackInfo) {
        let store = self.catalog.store();
        let mut st = self.state.lock().unwrap();
        if liked {
            if !st.liked_ids.insert(track.id()) {
                return;
            }
            st.tracks.insert(0, track.clone());
            store.upsert_tracks(std::slice::from_ref(track));
            let mut order = store.like_order();
            order.retain(|&id| id != track.id());
            order.insert(0, track.id());
            store.set_like_order(&order);
        } else {
            st.liked_ids.remove(&track.id());
            st.tracks.retain(|t| t.id() != track.id());
            store.remove_like(track.id());
        }
    }

    /// Unlike by id (tracks SoundCloud no longer serves have no `TrackInfo`). A 404
    /// means it's already gone on SoundCloud's side.
    pub fn unlike(&self, id: i64) -> Result<()> {
        let store = self.catalog.store();
        // The bookkeeping runs under the state lock, and a failure puts the id back where it
        // was instead of restoring a snapshot: Remove All unlikes several at once, and
        // snapshots taken by overlapping calls would drop each other's likes.
        let (was_listed, was_at) = {
            let mut st = self.state.lock().unwrap();
            let t = st.tracks.iter().find(|t| t.id() == id).cloned();
            st.liked_ids.remove(&id);
            st.tracks.retain(|t| t.id() != id);
            let at = store.like_order().iter().position(|&x| x == id);
            store.remove_like(id);
            (t, at)
        };
        match self.catalog.official().request(Method::Delete, &format!("likes/tracks/{}", urn::track(id)), None) {
            Ok(_) | Err(Error::Http { status: 404, .. }) => Ok(()),
            Err(e) => {
                let mut st = self.state.lock().unwrap();
                st.liked_ids.insert(id);
                if let Some(t) = was_listed {
                    st.tracks.insert(0, t);
                }
                let mut order = store.like_order();
                if !order.contains(&id) {
                    order.insert(was_at.unwrap_or(0).min(order.len()), id);
                    store.set_like_order(&order);
                }
                Err(e)
            }
        }
    }
}

/// Reposted tracks/playlists (ids only) with optimistic toggles.
pub struct RepostLibrary {
    catalog: Arc<Catalog>,
    account: AccountProvider,
    state: Mutex<(HashSet<i64>, HashSet<i64>)>,
}

impl RepostLibrary {
    pub fn new(catalog: Arc<Catalog>, account: AccountProvider) -> Self {
        Self { catalog, account, state: Mutex::default() }
    }

    fn keys(&self) -> Option<(String, String)> {
        let uid = (self.account)()?;
        Some((format!("reposts.tracks.{uid}"), format!("reposts.playlists.{uid}")))
    }

    /// Paint from the cache: the ids the last run saw (nothing when signed out).
    pub fn load_cached(&self) {
        let Some((tk, pk)) = self.keys() else { return };
        let mut st = self.state.lock().unwrap();
        if let Some(t) = saved_ids(&self.catalog, &tk) {
            st.0 = t;
        }
        if let Some(p) = saved_ids(&self.catalog, &pk) {
            st.1 = p;
        }
    }

    fn save(&self) {
        let Some((tk, pk)) = self.keys() else { return };
        let st = self.state.lock().unwrap();
        save_ids(&self.catalog, &tk, &st.0);
        save_ids(&self.catalog, &pk, &st.1);
    }

    /// `me/track_reposts/ids` and `me/playlist_reposts/ids`; a failed list keeps its
    /// previous state. The official api keeps no reposts list, so a connected-only
    /// account (no site session) keeps the cached ones.
    pub fn load(&self) {
        if (self.account)().is_none() || !self.catalog.client().is_signed_in() {
            return;
        }
        let client = self.catalog.client();
        let (t, p) = std::thread::scope(|s| {
            let p = s.spawn(|| client.all_ids("me/playlist_reposts/ids", IDS_PAGE));
            (client.all_ids("me/track_reposts/ids", IDS_PAGE), p.join().unwrap_or(Err(Error::Cancelled)))
        });
        let mut st = self.state.lock().unwrap();
        if let Ok(t) = t {
            st.0 = t.into_iter().collect();
        }
        if let Ok(p) = p {
            st.1 = p.into_iter().collect();
        }
        drop(st);
        self.save();
    }

    pub fn reset(&self) {
        *self.state.lock().unwrap() = Default::default();
    }

    pub fn is_reposted_track(&self, id: i64) -> bool {
        self.state.lock().unwrap().0.contains(&id)
    }

    pub fn is_reposted_playlist(&self, id: i64) -> bool {
        self.state.lock().unwrap().1.contains(&id)
    }

    /// Every reposted track id.
    pub fn track_ids(&self) -> HashSet<i64> {
        self.state.lock().unwrap().0.clone()
    }

    /// Every reposted playlist id.
    pub fn playlist_ids(&self) -> HashSet<i64> {
        self.state.lock().unwrap().1.clone()
    }

    pub fn toggle_track(&self, id: i64) -> Result<()> {
        self.toggle(id, false, &format!("reposts/tracks/{}", urn::track(id)))
    }

    pub fn toggle_playlist(&self, id: i64) -> Result<()> {
        self.toggle(id, true, &format!("reposts/playlists/{}", urn::playlist(id)))
    }

    fn toggle(&self, id: i64, playlist: bool, path: &str) -> Result<()> {
        if (self.account)().is_none() {
            return Err(Error::NotAuthenticated);
        }
        let flip = |on: bool| {
            let mut st = self.state.lock().unwrap();
            let set = if playlist { &mut st.1 } else { &mut st.0 };
            if on {
                set.insert(id);
            } else {
                set.remove(&id);
            }
        };
        let was = if playlist { self.is_reposted_playlist(id) } else { self.is_reposted_track(id) };
        flip(!was);
        let method = if was { Method::Delete } else { Method::Post };
        self.catalog.official().request(method, path, None).map(|_| ()).inspect_err(|_| flip(was))?;
        self.save();
        Ok(())
    }
}

/// Followed users (ids) with an optimistic toggle.
pub struct FollowLibrary {
    catalog: Arc<Catalog>,
    account: AccountProvider,
    following: Mutex<HashSet<i64>>,
}

impl FollowLibrary {
    pub fn new(catalog: Arc<Catalog>, account: AccountProvider) -> Self {
        Self { catalog, account, following: Mutex::default() }
    }

    fn key(&self) -> Option<String> {
        (self.account)().map(|uid| format!("follows.ids.{uid}"))
    }

    /// Paint from the cache: the ids the last run saw (nothing when signed out).
    pub fn load_cached(&self) {
        let Some(key) = self.key() else { return };
        if let Some(ids) = saved_ids(&self.catalog, &key) {
            *self.following.lock().unwrap() = ids;
        }
    }

    fn save(&self) {
        if let Some(key) = self.key() {
            save_ids(&self.catalog, &key, &self.following.lock().unwrap());
        }
    }

    /// `users/<uid>/followings/ids`.
    pub fn load(&self) {
        let Some(uid) = (self.account)() else { return };
        if let Ok(ids) = self.catalog.client().all_ids(&format!("users/{uid}/followings/ids"), IDS_PAGE) {
            *self.following.lock().unwrap() = ids.into_iter().collect();
            self.save();
        }
    }

    pub fn reset(&self) {
        self.following.lock().unwrap().clear();
    }

    pub fn is_following(&self, id: i64) -> bool {
        self.following.lock().unwrap().contains(&id)
    }

    pub fn following_ids(&self) -> HashSet<i64> {
        self.following.lock().unwrap().clone()
    }

    /// `PUT|DELETE me/followings/<urn>` on the official API.
    pub fn toggle(&self, user_id: i64) -> Result<()> {
        let was = self.is_following(user_id);
        let flip = |on: bool| {
            let mut f = self.following.lock().unwrap();
            if on {
                f.insert(user_id);
            } else {
                f.remove(&user_id);
            }
        };
        flip(!was);
        let method = if was { Method::Delete } else { Method::Put };
        self.catalog
            .official()
            .request(method, &format!("me/followings/{}", urn::user(user_id)), None)
            .map(|_| ())
            .inspect_err(|_| flip(was))?;
        self.save();
        Ok(())
    }
}

/// Play history: the local log plus SoundCloud's (plays from other devices).
pub struct HistorySync {
    catalog: Arc<Catalog>,
}

impl HistorySync {
    pub fn new(catalog: Arc<Catalog>) -> Self {
        Self { catalog }
    }

    /// Merge `me/play-history/tracks` (newest 100, `{track, played_at}` with
    /// `played_at` in ms) into the local log; returns what was recorded. The official
    /// api keeps no play history, so a connected-only account merges nothing.
    pub fn sync_from_server(&self) -> Result<Vec<(TrackInfo, i64)>> {
        if !self.catalog.client().is_signed_in() {
            return Ok(Vec::new());
        }
        let page =
            crate::api::RawPage::from_json(self.catalog.client().get("me/play-history/tracks", &[("limit", "100")])?);
        let store = self.catalog.store();
        let mut out = Vec::new();
        for j in &page.collection {
            let (Some(t), Some(ms)) = (TrackInfo::from_json(&j["track"]), crate::api::int_coerced(&j["played_at"]))
            else {
                continue;
            };
            store.record_play(t.id(), "server", ms);
            out.push((t, ms));
        }
        let tracks: Vec<TrackInfo> = out.iter().map(|(t, _)| t.clone()).collect();
        store.upsert_tracks(&tracks);
        Ok(out)
    }

    /// Record a local play. SoundCloud logs the play itself when the stream is
    /// requested, and `sync_from_server` merges that back.
    pub fn record(&self, track: &TrackInfo, context: &str) {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        self.catalog.store().upsert_tracks(std::slice::from_ref(track));
        self.catalog.store().record_play(track.id(), context, ms);
    }
}

/// An unavailable entry with the details cached before it disappeared.
#[derive(Clone, Debug)]
pub struct UnavailableEntry {
    pub record: UnavailableRecord,
    pub track: Option<TrackInfo>,
}

impl UnavailableEntry {
    /// `"<track>|<source>"`, unique per entry.
    pub fn id(&self) -> String {
        format!("{}|{}", self.record.track_id, self.record.source)
    }

    /// The playlist the track dropped out of, for `playlist:<id>` sources.
    pub fn playlist_id(&self) -> Option<i64> {
        self.record.source.strip_prefix("playlist:").and_then(|s| s.parse().ok())
    }
}

/// Receives ids newly found unavailable.
pub type FoundCallback = Box<dyn Fn(&[i64]) + Send + Sync>;

/// Taken-down liked/playlisted tracks (their downloads must never be deleted).
pub struct UnavailableLibrary {
    catalog: Arc<Catalog>,
    account: AccountProvider,
    entries: Mutex<Vec<UnavailableEntry>>,
    checking: Mutex<()>,
    /// Called with ids newly found unavailable (downloads keep any copy they can).
    on_found: Option<FoundCallback>,
    /// Called with ids that are back on SoundCloud.
    on_restored: Option<FoundCallback>,
    /// What the embed service said of a track, and when.
    embeds: Mutex<HashMap<i64, (std::time::Instant, UnavailableReason)>>,
}

impl UnavailableLibrary {
    pub fn new(catalog: Arc<Catalog>, account: AccountProvider) -> Self {
        Self {
            catalog,
            account,
            entries: Mutex::default(),
            checking: Mutex::new(()),
            on_found: None,
            on_restored: None,
            embeds: Mutex::default(),
        }
    }

    pub fn with_on_found(mut self, f: impl Fn(&[i64]) + Send + Sync + 'static) -> Self {
        self.on_found = Some(Box::new(f));
        self
    }

    pub fn with_on_restored(mut self, f: impl Fn(&[i64]) + Send + Sync + 'static) -> Self {
        self.on_restored = Some(Box::new(f));
        self
    }

    pub fn entries(&self) -> Vec<UnavailableEntry> {
        self.entries.lock().unwrap().clone()
    }

    /// Every id currently unavailable (protected from bulk deletion).
    pub fn ids(&self) -> HashSet<i64> {
        self.entries.lock().unwrap().iter().map(|e| e.record.track_id).collect()
    }

    pub fn load(&self) {
        let Some(account) = (self.account)() else {
            self.entries.lock().unwrap().clear();
            return;
        };
        let store = self.catalog.store();
        let entries = store
            .unavailable(account)
            .into_iter()
            .map(|r| UnavailableEntry { track: store.track(r.track_id), record: r })
            .collect();
        *self.entries.lock().unwrap() = entries;
    }

    pub fn reset(&self) {
        self.entries.lock().unwrap().clear();
    }

    /// The likes known to be gone: looked at again with every sync, so one that returns is
    /// noticed whether or not it is still liked.
    pub fn gone_likes(&self) -> Vec<i64> {
        let Some(account) = (self.account)() else { return Vec::new() };
        self.catalog.store().unavailable_ids(account, "likes", None).into_iter().collect()
    }

    /// Why a track the api doesn't serve isn't there: `Removed`, or `Withheld` when
    /// soundcloud.com's embed service still knows it (blocked by the rights holder or here).
    /// Its details are kept where none are. A check that says nothing leaves what was known.
    fn reasons(&self, account: i64, missing: &[i64]) -> Vec<(i64, UnavailableReason)> {
        const FRESH: std::time::Duration = std::time::Duration::from_secs(24 * 3600);
        let store = self.catalog.store();
        let known: HashMap<i64, UnavailableReason> =
            store.unavailable(account).into_iter().map(|r| (r.track_id, r.reason)).collect();
        let ask: Vec<i64> = {
            let seen = self.embeds.lock().unwrap();
            missing.iter().copied().filter(|id| seen.get(id).is_none_or(|(at, _)| at.elapsed() > FRESH)).collect()
        };
        let found = self.catalog.embeds(&ask);
        let mut seen = self.embeds.lock().unwrap();
        for (id, embed) in found {
            let reason = match embed {
                Embed::There(track) => {
                    if store.track(id).is_none() {
                        store.upsert_tracks(std::slice::from_ref(&*track));
                    }
                    UnavailableReason::Withheld
                }
                Embed::Gone => UnavailableReason::Removed,
                Embed::Unknown => continue,
            };
            seen.insert(id, (std::time::Instant::now(), reason));
        }
        let reason = |id: &i64| {
            let was = known.get(id).copied().filter(|r| *r == UnavailableReason::Withheld);
            seen.get(id).map(|(_, r)| *r).or(was).unwrap_or(UnavailableReason::Removed)
        };
        missing.iter().map(|id| (*id, reason(id))).collect()
    }

    fn note(&self, account: i64, missing: &[i64], source: &str, title: Option<&str>) {
        let store = self.catalog.store();
        let reasons = self.reasons(account, missing);
        for reason in [UnavailableReason::Removed, UnavailableReason::Withheld] {
            let ids: Vec<i64> = reasons.iter().filter(|r| r.1 == reason).map(|r| r.0).collect();
            store.note_unavailable(account, &ids, source, title, reason);
        }
    }

    /// Marks what is back (by source) and says so once for all of them, whatever lists a
    /// track is in. Only what wasn't known is said: a check runs every few minutes.
    fn back(&self, account: i64, sources: impl IntoIterator<Item = (String, Vec<i64>)>) {
        let store = self.catalog.store();
        let news: std::collections::BTreeSet<i64> =
            sources.into_iter().flat_map(|(source, ids)| store.mark_restored(account, &ids, &source)).collect();
        if let Some(f) = self.on_restored.as_ref().filter(|_| !news.is_empty()) {
            f(&news.into_iter().collect::<Vec<_>>());
        }
    }

    /// After a likes sync: `ids` is every liked id, `result` what SoundCloud returned for
    /// them and for `gone_likes`. Nothing recorded is ever forgotten here: what is back is
    /// marked so, and an entry goes only when the person dismisses it.
    pub fn record_likes(&self, ids: &[i64], result: &Availability) {
        let Some(account) = (self.account)() else { return };
        let store = self.catalog.store();
        let liked: HashSet<i64> = ids.iter().copied().collect();
        let gone = store.unavailable_ids(account, "likes", None);
        let blocked: Vec<i64> =
            result.available.iter().filter(|t| t.is_blocked() && liked.contains(&t.id())).map(TrackInfo::id).collect();
        let removed: Vec<i64> =
            result.missing.iter().copied().filter(|id| liked.contains(id) || gone.contains(id)).collect();
        self.note(account, &removed, "likes", None);
        store.note_unavailable(account, &blocked, "likes", None, UnavailableReason::Blocked);
        let back: Vec<i64> =
            result.available.iter().filter(|t| !t.is_blocked() && gone.contains(&t.id())).map(TrackInfo::id).collect();
        self.back(account, [("likes".to_string(), back)]);
        self.load();
        let both: Vec<i64> = removed.into_iter().chain(blocked).collect();
        if !both.is_empty() {
            if let Some(f) = &self.on_found {
                f(&both);
            }
        }
    }

    /// Ids that dropped out of cached playlists: gone from SoundCloud → recorded; still
    /// there → removed on purpose, forgotten. Unknown results stay pending. The ones
    /// recorded before are looked at again: what is back is marked so.
    pub fn check_playlist_drops(&self) -> Result<()> {
        let Some(account) = (self.account)() else { return Ok(()) };
        let Ok(_one) = self.checking.try_lock() else { return Ok(()) };
        let store = self.catalog.store();
        let drops = store.pending_playlist_drops();
        let gone: Vec<(i64, String)> = store
            .unavailable(account)
            .into_iter()
            .filter(|r| r.restored_at.is_none() && r.source.starts_with("playlist:"))
            .map(|r| (r.track_id, r.source))
            .collect();
        let ids: HashSet<i64> = drops.iter().map(|d| d.track_id).chain(gone.iter().map(|g| g.0)).collect();
        if ids.is_empty() {
            return Ok(());
        }
        let result = self.catalog.availability(&ids.into_iter().collect::<Vec<_>>())?;
        let missing: HashSet<i64> = result.missing.iter().copied().collect();
        let alive: HashSet<i64> = result.available.iter().map(TrackInfo::id).collect();
        let playable: HashSet<i64> = result.available.iter().filter(|t| !t.is_blocked()).map(TrackInfo::id).collect();
        let mut found = Vec::new();
        for d in &drops {
            if missing.contains(&d.track_id) {
                let source = format!("playlist:{}", d.playlist_id);
                self.note(account, &[d.track_id], &source, Some(&d.playlist_title));
                store.clear_playlist_drop(d.playlist_id, d.track_id);
                found.push(d.track_id);
            } else if alive.contains(&d.track_id) {
                store.clear_playlist_drop(d.playlist_id, d.track_id);
            }
        }
        let mut sources: HashMap<String, Vec<i64>> = HashMap::new();
        for (id, source) in gone.into_iter().filter(|g| playable.contains(&g.0)) {
            sources.entry(source).or_default().push(id);
        }
        self.back(account, sources);
        self.load();
        if !found.is_empty() {
            if let Some(f) = &self.on_found {
                f(&found);
            }
        }
        Ok(())
    }

    /// Hide an entry (a likes entry comes back if it's still unavailable next sync).
    pub fn dismiss(&self, entry: &UnavailableEntry) {
        let Some(account) = (self.account)() else { return };
        self.catalog.store().delete_unavailable(account, entry.record.track_id, &entry.record.source);
        self.entries.lock().unwrap().retain(|e| e.id() != entry.id());
    }
}

macro_rules! opaque_debug {
    ($($t:ty),*) => {$(
        impl std::fmt::Debug for $t {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct(stringify!($t)).finish_non_exhaustive()
            }
        }
    )*};
}
opaque_debug!(LikesLibrary, RepostLibrary, FollowLibrary, HistorySync, UnavailableLibrary);

/// The account's liked ids: the session api's shortcut, or — the official api having no
/// shortcut — its likes pages, whose items are the tracks themselves. The flag says
/// whether the list still carries taken-down tracks (api-v2's does, the official
/// api's can't: see [`UnavailableLibrary::record_likes`]).
fn liked_ids(catalog: &Catalog) -> Result<(Vec<i64>, bool)> {
    match catalog.own_client() {
        Some(own) => official_like_ids(&own, false).map(|ids| (ids, false)),
        None => catalog.client().all_ids("me/track_likes/ids", IDS_PAGE).map(|ids| (ids, true)),
    }
}

/// The newest liked ids, for the cheap unchanged-check.
fn liked_head(catalog: &Catalog) -> Result<Vec<i64>> {
    match catalog.own_client() {
        Some(own) => official_like_ids(&own, true),
        None => Ok(catalog.client().get("me/track_likes/ids", &[("limit", &LIKES_HEAD.to_string())]).map(|j| {
            crate::api::RawPage::from_json(j).collection.iter().filter_map(crate::api::int_coerced).collect()
        })?),
    }
}

/// The liked ids on the official api, page by page (`Link`-header paging via the body's
/// `next_href`). `head`: only the first page — the unchanged-check's. The walk stops at
/// a repeated `next_href` and at [`LIKE_PAGES`] pages: a server that kept answering the
/// same page must not be read forever, and a library of two hundred thousand likes is
/// beyond anyone's.
fn official_like_ids(client: &ApiClient, head: bool) -> Result<Vec<i64>> {
    const LIKE_PAGES: usize = 1000;
    let mut out = Vec::new();
    let mut next: Option<String> = None;
    let mut walked: Option<String> = None;
    for _ in 0..LIKE_PAGES {
        let page = match next.take() {
            Some(href) => client.get_absolute(&href)?,
            None => client.get("me/likes/tracks", &[("limit", if head { "50" } else { "200" })])?,
        };
        let raw = crate::api::RawPage::from_json(page);
        // The items are the tracks themselves; an id inside a `track` wrapper is taken
        // too, should the api grow one.
        out.extend(raw.collection.iter().filter_map(|i| i["track"]["id"].as_i64().or_else(|| i["id"].as_i64())));
        let href = raw.next_href;
        if head || href.is_none() || walked.as_deref() == href.as_deref() {
            return Ok(out);
        }
        walked = href.clone();
        next = href;
    }
    Ok(out)
}

/// The fields of a `me` object the libraries need (the api-v2 `GET /me`).
pub fn me(catalog: &Catalog) -> Result<crate::dto::User> {
    // The account is read from the session's api — or the official connection's own,
    // when there is no soundcloud.com session and only the connection is live.
    let j: Value = match catalog.own_client() {
        Some(own) => own.get("me", &[])?,
        None => catalog.client().get("me", &[])?,
    };
    let u = crate::dto::User::from_json(&j).ok_or_else(|| Error::Decoding("me".into()))?;
    catalog.store().upsert_users(std::slice::from_ref(&u));
    Ok(u)
}

#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;
