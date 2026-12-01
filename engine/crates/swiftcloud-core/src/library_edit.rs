//! The user's playlists and every playlist write (CoreKit `PlaylistLibrary` in
//! `Library/Libraries.swift`, over `Library/PlaylistParts.swift`).
//!
//! SoundCloud playlists hold 500 tracks. A longer playlist keeps its title and tracks
//! 1–500; the rest continue in hidden parts titled `<title> (k of n - UBC)`, 500 each,
//! whose description names the main playlist (`[ubc:main=<id>]`). The listing hides
//! the parts and shows each main merged with them. **Every edit goes through
//! [`PlaylistLibrary`]**, never a direct PUT: it re-reads the authoritative id lists
//! (api-v2, raw `tracks` array, refusing to save if ids are missing), applies the edit
//! to the whole list, and writes the main playlist first, then each part, creating,
//! renumbering or deleting parts as needed. That order means a failure part-way can
//! leave a track in two places but never loses one.
//!
//! Reads use api-v2; writes go to the official API (`OfficialSession`) with api-v2's
//! save wrapper `{"playlist": {…}}`, tracks as `[{"urn": …}]`.
//!
//! The rules themselves (title format, markers, chunking, which writes an edit needs)
//! are `playlist_parts`'s pure planner; this module reads the current state, asks it for
//! a plan and performs the plan's operations in order.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::api::Method;
use crate::catalog::Catalog;
use crate::dto::{urn, Playlist};
use crate::error::{Error, Result};
use crate::model_util::int_coerced;
use crate::playlist_parts::{self as parts, ExistingPart, PartSlot, PlaylistEdit, PlaylistLike, PlaylistOp, WritePlan};
use crate::sync::AccountProvider;

/// SoundCloud's per-playlist track limit.
pub const PART_LIMIT: usize = parts::LIMIT;

impl PlaylistLike for Playlist {
    fn id(&self) -> i64 {
        self.id
    }
    fn title(&self) -> &str {
        &self.title
    }
    fn owner_id(&self) -> Option<i64> {
        self.owner.as_ref().map(|o| o.id)
    }
    fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }
    fn track_ids(&self) -> &[i64] {
        &self.track_ids
    }
    fn track_count(&self) -> i64 {
        self.track_count
    }
}

/// True for a `(k of n - UBC)` part (they never list on their own).
pub fn is_part(p: &Playlist) -> bool {
    parts::is_part_title(&p.title)
}

/// Parts of each main playlist among one owner's playlists, in order (by k). A part
/// is matched by its description marker, else by base title and owner (anyone
/// else's parted playlists).
pub fn group_parts(playlists: &[Playlist]) -> HashMap<i64, Vec<Playlist>> {
    parts::group(playlists).into_iter().map(|(id, list)| (id, list.into_iter().cloned().collect())).collect()
}

/// One playlist made of the main playlist followed by its parts, in order.
pub fn merge_parts(main: &Playlist, parts: &[Playlist]) -> Playlist {
    if parts.is_empty() {
        return main.clone();
    }
    let refs: Vec<&Playlist> = parts.iter().collect();
    let mut p = main.clone();
    p.track_ids = parts::merged_track_ids(main, &refs);
    p.track_count = parts::merged_track_count(main, &refs);
    p.tracks.extend(parts.iter().flat_map(|part| part.tracks.iter().cloned()));
    p
}

fn track_refs(ids: &[i64]) -> Value {
    Value::Array(ids.iter().map(|&id| json!({ "urn": urn::track(id) })).collect())
}

/// The `{"playlist": {…}}` body of one planned write.
fn edit_json(edit: &PlaylistEdit) -> Value {
    let mut attrs = serde_json::Map::new();
    if let Some(t) = &edit.title {
        attrs.insert("title".into(), json!(t));
    }
    if let Some(d) = &edit.description {
        attrs.insert("description".into(), json!(d));
    }
    if let Some(s) = &edit.sharing {
        attrs.insert("sharing".into(), json!(s));
    }
    if let Some(t) = &edit.set_type {
        attrs.insert("set_type".into(), json!(t));
    }
    if let Some(ids) = &edit.tracks {
        attrs.insert("tracks".into(), track_refs(ids));
    }
    json!({ "playlist": attrs })
}

fn not_found(e: &Error) -> bool {
    matches!(e, Error::Http { status: 404, .. })
}

fn playlist_path(id: i64) -> String {
    format!("playlists/{}", urn::playlist(id))
}

#[derive(Default)]
struct State {
    playlists: Vec<Playlist>,
    /// Parts of the user's own long playlists, by main id.
    parts: HashMap<i64, Vec<Playlist>>,
    /// Parts found for other people's long playlists.
    foreign_parts: HashMap<i64, (Vec<Playlist>, Instant)>,
    liked: Vec<Playlist>,
    liked_ids: HashSet<i64>,
    /// The listing shows deletions ~20 s late: hide just-deleted ids for 2 minutes.
    recently_deleted: HashMap<i64, Instant>,
    /// What was just written to playlists only the account's own listing shows (private
    /// ones): the listing is late, and an edit built on its old answer would undo this one.
    written: HashMap<i64, (Written, Instant)>,
    last_error: Option<String>,
}

#[derive(Clone, Default)]
struct Written {
    title: Option<String>,
    sharing: Option<String>,
    set_type: Option<String>,
    ids: Option<Vec<i64>>,
}

impl State {
    /// The last write of `id` the listing may not show yet.
    fn written(&mut self, id: i64) -> Option<Written> {
        // Twice what the listing has been seen to take; a longer one would hide an edit made
        // elsewhere meanwhile.
        self.written.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(45));
        self.written.get(&id).map(|(w, _)| w.clone())
    }

    fn wrote(&mut self, id: i64, edit: &PlaylistEdit) {
        let mut w = self.written(id).unwrap_or_default();
        w.title = edit.title.clone().or(w.title);
        w.sharing = edit.sharing.clone().or(w.sharing);
        w.set_type = edit.set_type.clone().or(w.set_type);
        w.ids = edit.tracks.clone().or(w.ids);
        self.written.insert(id, (w, Instant::now()));
    }

    fn is_recently_deleted(&mut self, id: i64) -> bool {
        self.recently_deleted.retain(|_, at| at.elapsed() < Duration::from_secs(120));
        self.recently_deleted.contains_key(&id)
    }
}

/// The user's own playlists and liked playlists/albums, with editing. Thread-safe;
/// writes are serialized.
pub struct PlaylistLibrary {
    catalog: Arc<Catalog>,
    account: AccountProvider,
    state: Mutex<State>,
    writing: Mutex<()>,
}

impl PlaylistLibrary {
    pub fn new(catalog: Arc<Catalog>, account: AccountProvider) -> Self {
        Self { catalog, account, state: Mutex::default(), writing: Mutex::new(()) }
    }

    fn key(&self, kind: &str) -> String {
        format!("playlists.{kind}.{}", (self.account)().unwrap_or(0))
    }

    fn ids_value(&self, kind: &str) -> Vec<i64> {
        self.catalog.store().value(&self.key(kind)).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    fn set_ids_value(&self, kind: &str, ids: impl Iterator<Item = i64>) {
        let ids: Vec<i64> = ids.collect();
        self.catalog.store().set_value(&self.key(kind), &serde_json::to_string(&ids).expect("json"));
    }

    /// Playlists and albums the user created, long ones merged with their parts.
    pub fn playlists(&self) -> Vec<Playlist> {
        self.state.lock().unwrap().playlists.clone()
    }

    pub fn liked(&self) -> Vec<Playlist> {
        self.state.lock().unwrap().liked.clone()
    }

    pub fn last_error(&self) -> Option<String> {
        self.state.lock().unwrap().last_error.clone()
    }

    /// Every playlist the user can add tracks to.
    pub fn editable(&self) -> Vec<Playlist> {
        let Some(uid) = (self.account)() else { return Vec::new() };
        self.playlists()
            .into_iter()
            .filter(|p| p.owner.as_ref().is_some_and(|o| o.id == uid) && !p.is_system())
            .collect()
    }

    pub fn playlist(&self, id: i64) -> Option<Playlist> {
        let st = self.state.lock().unwrap();
        st.playlists.iter().chain(st.liked.iter()).find(|p| p.id == id).cloned()
    }

    pub fn is_liked(&self, playlist: &Playlist) -> bool {
        self.state.lock().unwrap().liked_ids.contains(&playlist.id)
    }

    /// Ids of the hidden parts of an own playlist, in order.
    pub fn part_ids(&self, main_id: i64) -> Vec<i64> {
        self.state.lock().unwrap().parts.get(&main_id).map(|l| l.iter().map(|p| p.id).collect()).unwrap_or_default()
    }

    /// The main playlist a hidden part continues: the library's own record of its parts,
    /// else the `[ubc:main=<id>]` marker in the part's description. None for anything that
    /// isn't a part. A part is never shown on its own, so a link to one opens its main.
    pub fn main_of_part(&self, p: &Playlist) -> Option<i64> {
        if !is_part(p) {
            return None;
        }
        let known = {
            let st = self.state.lock().unwrap();
            st.parts.iter().find(|(_, list)| list.iter().any(|x| x.id == p.id)).map(|(main, _)| *main)
        };
        known.or_else(|| parts::main_id_from_description(p.description.as_deref()))
    }

    /// Cached state first, then a refresh.
    pub fn load(&self) {
        let store = self.catalog.store().clone();
        let parts_map: HashMap<String, Vec<i64>> =
            store.value(&self.key("parts")).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let parts = parts_map
            .into_iter()
            .filter_map(|(k, ids)| {
                Some((k.parse().ok()?, ids.into_iter().filter_map(|id| store.playlist(id)).collect()))
            })
            .collect();
        let playlists = self.ids_value("own").into_iter().filter_map(|id| store.playlist(id)).collect();
        let liked: Vec<Playlist> = self.ids_value("liked").into_iter().filter_map(|id| store.playlist(id)).collect();
        {
            let mut st = self.state.lock().unwrap();
            st.parts = parts;
            st.playlists = playlists;
            st.liked_ids = liked.iter().map(|p| p.id).collect();
            st.liked = liked;
        }
        self.refresh();
    }

    pub fn reset(&self) {
        *self.state.lock().unwrap() = State::default();
    }

    fn save_parts(&self, st: &State) {
        let map: HashMap<String, Vec<i64>> =
            st.parts.iter().map(|(k, v)| (k.to_string(), v.iter().map(|p| p.id).collect())).collect();
        self.catalog.store().set_value(&self.key("parts"), &serde_json::to_string(&map).expect("json"));
    }

    /// Own playlists and liked ones (`users/<uid>/playlist_likes`, public: the session
    /// api's either way). The own side reads the session api's `users/<uid>/playlists`;
    /// when only the official connection is live it reads that api's `me/playlists` —
    /// the `users/<uid>` route keeps an account's secret playlists to itself, and its
    /// own are the ones `me` opens.
    pub fn refresh(&self) {
        let Some(uid) = (self.account)() else { return };
        let client = self.catalog.client();
        let own_client = self.catalog.own_client();
        let (own, liked) = std::thread::scope(|s| {
            let liked = s.spawn(|| {
                client.all_items(&format!("users/{uid}/playlist_likes"), &[("limit", "50")], |j| {
                    Playlist::from_json(&j["playlist"])
                })
            });
            let own = match &own_client {
                Some(own) => own.all_items("me/playlists", &[("limit", "50")], Playlist::from_json),
                None => client.all_items(&format!("users/{uid}/playlists"), &[("limit", "50")], Playlist::from_json),
            };
            (own, liked.join().unwrap_or(Err(Error::Cancelled)))
        });
        let (own, liked) = match (own, liked) {
            (Ok(o), Ok(l)) => (o, l),
            (Err(e), _) | (_, Err(e)) => {
                let mut st = self.state.lock().unwrap();
                if st.playlists.is_empty() {
                    st.last_error = Some(e.to_string());
                }
                return;
            }
        };
        let mut st = self.state.lock().unwrap();
        let known: HashMap<i64, Playlist> =
            st.playlists.iter().chain(st.liked.iter()).map(|p| (p.id, p.clone())).rev().collect();
        // Keep previously hydrated tracks so covers/rows don't flicker back to stubs.
        // Liked playlists arrive with no track list at all; keep what we had.
        let keep_hydrated = |p: Playlist| -> Playlist {
            let Some(old) = known.get(&p.id) else { return p };
            if p.track_ids.is_empty() && !old.track_ids.is_empty() && old.track_ids.len() as i64 == p.track_count {
                return Playlist { tracks: old.tracks.clone(), track_ids: old.track_ids.clone(), ..p };
            }
            if old.tracks.len() > p.tracks.len() && old.track_ids == p.track_ids {
                return Playlist { tracks: old.tracks.clone(), ..p };
            }
            p
        };
        // Long playlists: hide the parts and show each main merged (dropping
        // just-deleted parts first, the listing lags).
        let own: Vec<Playlist> = own.into_iter().filter(|p| !st.is_recently_deleted(p.id)).collect();
        let groups = group_parts(&own);
        let part_ids: HashSet<i64> = groups.values().flatten().map(|p| p.id).collect();
        let all_parts: Vec<Playlist> = groups.values().flatten().cloned().collect();
        self.catalog.store().upsert_playlists(&all_parts);
        let playlists: Vec<Playlist> = own
            .iter()
            .filter(|p| !part_ids.contains(&p.id))
            .map(|p| merge_parts(p, groups.get(&p.id).map(Vec::as_slice).unwrap_or(&[])))
            .map(keep_hydrated)
            .collect();
        let liked: Vec<Playlist> = liked.into_iter().filter(|p| !is_part(p)).map(keep_hydrated).collect();
        st.parts = groups;
        self.save_parts(&st);
        st.liked_ids = liked.iter().map(|p| p.id).collect();
        let both: Vec<Playlist> = playlists.iter().chain(liked.iter()).cloned().collect();
        self.catalog.store().upsert_playlists(&both);
        self.set_ids_value("own", playlists.iter().map(|p| p.id));
        self.set_ids_value("liked", liked.iter().map(|p| p.id));
        st.playlists = playlists;
        st.liked = liked;
        st.last_error = None;
    }

    /// The playlist with its hidden parts appended (own or anyone's). Only a full
    /// 500-track playlist can have parts, so others cost nothing extra.
    pub fn merged(&self, p: &Playlist) -> Playlist {
        if !parts::may_have_parts(p.is_system(), &p.title, p.track_ids.len(), p.track_count) {
            return p.clone();
        }
        let own = self.state.lock().unwrap().parts.get(&p.id).cloned();
        let list = match own {
            Some(list) => list,
            None => match p.owner.as_ref().map(|o| o.id) {
                Some(owner) if Some(owner) != (self.account)() => self.foreign_parts_of(p, owner),
                _ => return p.clone(),
            },
        };
        if list.is_empty() {
            return p.clone();
        }
        let mut full = Vec::new();
        for part in &list {
            match self.full(part.id, 300) {
                Ok(f) => full.push(f),
                Err(_) => return p.clone(),
            }
        }
        let (main_ids, main_count) = parts::main_only(&p.track_ids, p.track_count);
        let main = Playlist {
            tracks: p.tracks.iter().take(main_ids.len()).cloned().collect(),
            track_ids: main_ids,
            track_count: main_count,
            ..p.clone()
        };
        let merged = merge_parts(&main, &full);
        self.absorb(&merged);
        self.catalog.store().upsert_playlists(std::slice::from_ref(&merged));
        merged
    }

    fn foreign_parts_of(&self, p: &Playlist, owner: i64) -> Vec<Playlist> {
        if let Some((parts, at)) = self.state.lock().unwrap().foreign_parts.get(&p.id) {
            if at.elapsed() < Duration::from_secs(600) {
                return parts.clone();
            }
        }
        let client = self.catalog.client();
        let mut all: Vec<Playlist> = Vec::new();
        let mut next = Some(client.url(&format!("users/{owner}/playlists_without_albums"), &[("limit", "200")]));
        while let Some(u) = next.take() {
            if all.len() >= 5000 {
                break;
            }
            let Ok(page) = client.page("", &[], Some(&u)) else { break };
            if page.collection.is_empty() {
                break;
            }
            all.extend(page.collection.iter().filter_map(Playlist::from_json));
            next = page.next_href.filter(|n| *n != u);
        }
        all.push(p.clone());
        let found = group_parts(&all).remove(&p.id).unwrap_or_default();
        self.state.lock().unwrap().foreign_parts.insert(p.id, (found.clone(), Instant::now()));
        found
    }

    /// Record a freshly hydrated copy (detail view) so the grid shows full data.
    pub fn absorb(&self, p: &Playlist) {
        let mut guard = self.state.lock().unwrap();
        let st = &mut *guard;
        for list in [&mut st.playlists, &mut st.liked] {
            if let Some(slot) = list.iter_mut().find(|x| x.id == p.id) {
                *slot = p.clone();
            }
        }
    }

    // MARK: Editing

    /// Creates a playlist; past 500 tracks the rest go into `(k of n - UBC)` parts.
    pub fn create(&self, title: &str, is_private: bool, track_ids: &[i64]) -> Result<Playlist> {
        self.create_as(title, is_private, track_ids, None)
    }

    /// The same as an album ("album"), an EP and so on.
    pub fn create_as(
        &self,
        title: &str,
        is_private: bool,
        track_ids: &[i64],
        set_type: Option<&str>,
    ) -> Result<Playlist> {
        let _w = self.writing.lock().unwrap();
        let plan = parts::plan_create(track_ids);
        let share = parts::sharing(is_private);
        let mut body = json!({"playlist": {"title": title, "sharing": share, "tracks": track_refs(&plan.main_tracks)}});
        if let Some(t) = set_type {
            body["playlist"]["set_type"] = json!(t);
        }
        let j = self.official(Method::Post, "playlists", Some(body))?;
        let id = urn::id_of(&j).ok_or_else(|| Error::Decoding("created playlist".into()))?;
        self.state.lock().unwrap().wrote(
            id,
            &PlaylistEdit {
                title: Some(title.into()),
                sharing: Some(share.into()),
                set_type: set_type.map(Into::into),
                tracks: Some(plan.main_tracks.clone()),
                ..Default::default()
            },
        );
        if plan.needs_parts() {
            self.run_write(id, parts::plan_write(id, title, share, &plan.main_tracks, &[], &plan.all))?;
        }
        self.reload(id)?;
        match self.playlist(id) {
            Some(p) => Ok(p),
            None => self.reread(id),
        }
    }

    pub fn rename(&self, playlist_id: i64, title: &str) -> Result<()> {
        let _w = self.writing.lock().unwrap();
        let part_ids = self.part_ids(playlist_id);
        self.run_updates(parts::plan_rename(playlist_id, title, &part_ids))?;
        if !part_ids.is_empty() {
            self.refresh_parts(playlist_id)?;
            self.reload(playlist_id)?;
        }
        Ok(())
    }

    /// Edits what is said about a playlist or album. A long one's hidden parts follow its
    /// title and privacy; the rest is the main's alone.
    pub fn edit(&self, playlist_id: i64, edit: &PlaylistEdit) -> Result<()> {
        if let Some(title) = &edit.title {
            self.rename(playlist_id, title)?;
        }
        if let Some(sharing) = &edit.sharing {
            self.set_privacy(playlist_id, sharing == "private")?;
        }
        let own = PlaylistEdit { title: None, sharing: None, tracks: None, ..edit.clone() };
        if own.is_empty() {
            return Ok(());
        }
        let _w = self.writing.lock().unwrap();
        self.run_updates(vec![PlaylistOp::Update { id: playlist_id, edit: own }])
    }

    pub fn set_privacy(&self, playlist_id: i64, is_private: bool) -> Result<()> {
        let _w = self.writing.lock().unwrap();
        self.run_updates(parts::plan_privacy(playlist_id, is_private, &self.part_ids(playlist_id)))
    }

    pub fn add(&self, track_ids: &[i64], playlist_id: i64) -> Result<()> {
        self.mutate(playlist_id, |ids| parts::add_tracks(ids, track_ids))
    }

    /// Removes several tracks in one write per playlist part.
    pub fn remove(&self, track_ids: &HashSet<i64>, playlist_id: i64) -> Result<()> {
        self.mutate(playlist_id, |ids| parts::remove_tracks(ids, track_ids))
    }

    /// Replace the order (drag-to-reorder); `ids` must be a permutation of the list.
    pub fn reorder(&self, playlist_id: i64, ids: &[i64]) -> Result<()> {
        self.mutate(playlist_id, |current| parts::reorder_tracks(current, ids))
    }

    /// Deletes the playlist (must succeed) and every part of it (failures ignored).
    pub fn delete(&self, playlist_id: i64) -> Result<()> {
        let _w = self.writing.lock().unwrap();
        let part_ids = self.part_ids(playlist_id);
        for op in parts::plan_delete(playlist_id, &part_ids) {
            let PlaylistOp::Delete { id, best_effort } = op else { continue };
            let sent = self.official(Method::Delete, &playlist_path(id), None);
            if !best_effort {
                sent?;
            }
            if id != playlist_id {
                self.catalog.store().delete_playlist(id);
            }
        }
        let mut st = self.state.lock().unwrap();
        st.parts.remove(&playlist_id);
        for id in &part_ids {
            st.recently_deleted.insert(*id, Instant::now());
        }
        self.save_parts(&st);
        st.recently_deleted.insert(playlist_id, Instant::now());
        st.playlists.retain(|p| p.id != playlist_id);
        self.set_ids_value("own", st.playlists.iter().map(|p| p.id));
        self.catalog.store().delete_playlist(playlist_id);
        Ok(())
    }

    /// Like/unlike someone else's playlist (or a system playlist, by urn). Optimistic:
    /// the lists change first and roll back on failure.
    pub fn toggle_like(&self, playlist: &Playlist) -> Result<()> {
        if (self.account)().is_none() {
            return Err(Error::NotAuthenticated);
        }
        let was = {
            let mut st = self.state.lock().unwrap();
            let was = st.liked_ids.contains(&playlist.id);
            if was {
                st.liked_ids.remove(&playlist.id);
                st.liked.retain(|p| p.id != playlist.id);
            } else {
                st.liked_ids.insert(playlist.id);
                st.liked.insert(0, playlist.clone());
            }
            was
        };
        // Official API: POST/DELETE /likes/playlists/{urn} covers system playlists too.
        let method = if was { Method::Delete } else { Method::Post };
        match self.official(method, &format!("likes/playlists/{}", playlist.urn), None) {
            Ok(_) => {
                self.catalog.store().upsert_playlists(std::slice::from_ref(playlist));
                let st = self.state.lock().unwrap();
                self.set_ids_value("liked", st.liked.iter().map(|p| p.id));
                Ok(())
            }
            Err(e) => {
                let mut st = self.state.lock().unwrap();
                if was {
                    st.liked_ids.insert(playlist.id);
                    st.liked.insert(0, playlist.clone());
                } else {
                    st.liked_ids.remove(&playlist.id);
                    st.liked.retain(|p| p.id != playlist.id);
                }
                Err(e)
            }
        }
    }

    fn official(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        self.catalog.official().request(method, path, body.as_ref())
    }

    /// Attribute updates in plan order (`plan_rename`, `plan_privacy`): the first is the
    /// main playlist, re-read after its write like Swift's `update`; the parts follow.
    fn run_updates(&self, ops: Vec<PlaylistOp>) -> Result<()> {
        for (i, op) in ops.iter().enumerate() {
            if let PlaylistOp::Update { id, edit } = op {
                self.official(Method::Put, &playlist_path(*id), Some(edit_json(edit)))?;
                self.state.lock().unwrap().wrote(*id, edit);
                if i == 0 {
                    self.reload(*id)?;
                }
            }
        }
        Ok(())
    }

    /// One playlist's authoritative ids, title and sharing (api-v2). Only the first ~5
    /// embedded tracks are hydrated; the rest are `{id, kind, policy}` stubs, so ids
    /// come from the raw array. Refuses to go on if the list looks incomplete.
    fn read(&self, playlist_id: i64) -> Result<(Vec<i64>, String, String)> {
        let j = match self.catalog.client().get(&format!("playlists/{playlist_id}"), &[("representation", "full")]) {
            Ok(j) => j,
            Err(e) if not_found(&e) => match self.own_json(playlist_id)? {
                Some(j) => j,
                None => return Err(e),
            },
            Err(e) => return Err(e),
        };
        let ids: Vec<i64> = j["tracks"]
            .as_array()
            .map(|a| a.iter().filter_map(|t| int_coerced(&t["id"])).collect())
            .unwrap_or_default();
        parts::check_complete(ids.len(), int_coerced(&j["track_count"])).map_err(Error::Decoding)?;
        let title = j["title"].as_str().unwrap_or("").to_string();
        let share = j["sharing"].as_str().unwrap_or("public").to_string();
        Ok((ids, title, share))
    }

    /// Edit the whole list (main + parts, in order) and write it back across the main
    /// playlist and as many 500-track parts as it needs.
    fn mutate(&self, playlist_id: i64, edit: impl FnOnce(&mut Vec<i64>)) -> Result<()> {
        let _w = self.writing.lock().unwrap();
        let (main_ids, title, share) = self.read(playlist_id)?;
        let mut existing = Vec::new();
        for id in self.part_ids(playlist_id) {
            let (track_ids, title, _) = self.read(id)?;
            existing.push(ExistingPart { id, title, track_ids });
        }
        let Some(plan) = parts::plan_mutate(playlist_id, &title, &share, &main_ids, &existing, edit) else {
            return Ok(());
        };
        self.run_write(playlist_id, plan)?;
        self.reload(playlist_id)
    }

    /// Performs a `plan_write` (main first, then each part, then the parts it drops; see
    /// module docs) and re-reads the parts it leaves.
    fn run_write(&self, main_id: i64, plan: WritePlan) -> Result<()> {
        let mut created: HashMap<usize, i64> = HashMap::new();
        for op in &plan.ops {
            match op {
                PlaylistOp::Update { id, edit } => {
                    self.official(Method::Put, &playlist_path(*id), Some(edit_json(edit)))?;
                    self.state.lock().unwrap().wrote(*id, edit);
                }
                PlaylistOp::Create { index, edit } => {
                    let j = self.official(Method::Post, "playlists", Some(edit_json(edit)))?;
                    let id = urn::id_of(&j).ok_or_else(|| Error::Decoding("created playlist part".into()))?;
                    self.state.lock().unwrap().wrote(id, edit);
                    created.insert(*index, id);
                }
                PlaylistOp::Delete { id, best_effort } => {
                    let sent = self.official(Method::Delete, &playlist_path(*id), None);
                    if !best_effort {
                        sent?;
                    }
                    self.state.lock().unwrap().recently_deleted.insert(*id, Instant::now());
                    self.catalog.store().delete_playlist(*id);
                }
            }
        }
        let mut fresh = Vec::new();
        for slot in &plan.parts_after {
            let id = match slot {
                PartSlot::Existing(id) => *id,
                PartSlot::Created(index) => created[index],
            };
            fresh.push(self.reread(id)?);
        }
        let mut st = self.state.lock().unwrap();
        if fresh.is_empty() {
            st.parts.remove(&main_id);
        } else {
            st.parts.insert(main_id, fresh);
        }
        self.save_parts(&st);
        Ok(())
    }

    fn refresh_parts(&self, main_id: i64) -> Result<()> {
        let Some(list) = self.state.lock().unwrap().parts.get(&main_id).cloned() else { return Ok(()) };
        let mut fresh = Vec::new();
        for p in list {
            fresh.push(self.reread(p.id)?);
        }
        let mut st = self.state.lock().unwrap();
        st.parts.insert(main_id, fresh);
        self.save_parts(&st);
        Ok(())
    }

    /// One of the account's own playlists as its listing has it, with what was just written.
    /// A private playlist's own address answers 404 (even to its owner); the listing has it,
    /// with every track's id. None: it isn't there.
    fn own_json(&self, playlist_id: i64) -> Result<Option<Value>> {
        let Some(uid) = (self.account)() else { return Ok(None) };
        let own = self.catalog.own_client();
        let path = match &own {
            Some(_) => "me/playlists".to_string(),
            None => format!("users/{uid}/playlists"),
        };
        let client = own.as_ref().unwrap_or(self.catalog.client());
        let mut next: Option<String> = None;
        loop {
            let page = client.page(&path, &[("limit", "50")], next.as_deref())?;
            if let Some(j) = page.collection.into_iter().find(|j| urn::id_of(j) == Some(playlist_id)) {
                return Ok(Some(self.with_written(playlist_id, j)));
            }
            match page.next_href {
                Some(n) if Some(&n) != next.as_ref() => next = Some(n),
                _ => return Ok(self.unlisted(playlist_id, uid)),
            }
        }
    }

    /// A playlist created a moment ago, which the listing doesn't have yet.
    fn unlisted(&self, playlist_id: i64, uid: i64) -> Option<Value> {
        let w = self.state.lock().unwrap().written(playlist_id)?;
        let (title, ids) = (w.title?, w.ids?);
        Some(json!({
            "id": playlist_id,
            "kind": "playlist",
            "title": title,
            "sharing": w.sharing.unwrap_or_else(|| "public".into()),
            "set_type": w.set_type,
            "track_count": ids.len(),
            "tracks": ids.iter().map(|id| json!({"id": id, "kind": "track"})).collect::<Vec<_>>(),
            "user": self.catalog.store().user(uid).map_or_else(|| json!({"id": uid, "username": ""}), |u| json!({
                "id": uid, "username": u.username,
            })),
        }))
    }

    fn with_written(&self, playlist_id: i64, mut j: Value) -> Value {
        let Some(w) = self.state.lock().unwrap().written(playlist_id) else { return j };
        if let Some(t) = w.title {
            j["title"] = json!(t);
        }
        if let Some(s) = w.sharing {
            j["sharing"] = json!(s);
        }
        if let Some(t) = w.set_type {
            j["is_album"] = json!(t != "playlist");
            j["set_type"] = json!(t);
        }
        if let Some(ids) = w.ids {
            let known: HashMap<i64, Value> = j["tracks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| Some((int_coerced(&t["id"])?, t.clone())))
                .collect();
            j["track_count"] = json!(ids.len());
            j["tracks"] = ids
                .iter()
                .map(|id| known.get(id).cloned().unwrap_or_else(|| json!({"id": id, "kind": "track"})))
                .collect();
        }
        j
    }

    /// `Catalog::playlist`, also for the account's private playlists.
    pub fn full(&self, playlist_id: i64, max_age_secs: i64) -> Result<Playlist> {
        match self.catalog.playlist(playlist_id, max_age_secs) {
            Err(e) if not_found(&e) => match self.own_json(playlist_id)? {
                Some(j) => self.catalog.hydrate_json(&j),
                None => Err(e),
            },
            other => other,
        }
    }

    fn reread(&self, playlist_id: i64) -> Result<Playlist> {
        self.full(playlist_id, 0)
    }

    /// Re-read the playlist (api-v2) after an official-API write, merged with its parts.
    fn reload(&self, playlist_id: i64) -> Result<()> {
        let fetched = self.reread(playlist_id)?;
        let mut st = self.state.lock().unwrap();
        let mut full = merge_parts(&fetched, st.parts.get(&playlist_id).map(Vec::as_slice).unwrap_or(&[]));
        if full.artwork_url.is_none() {
            full.artwork_url = st.playlists.iter().find(|p| p.id == full.id).and_then(|p| p.artwork_url.clone());
        }
        self.catalog.store().upsert_playlists(std::slice::from_ref(&full));
        match st.playlists.iter_mut().find(|p| p.id == full.id) {
            Some(slot) => *slot = full,
            None => st.playlists.insert(0, full),
        }
        self.set_ids_value("own", st.playlists.iter().map(|p| p.id));
        Ok(())
    }
}

impl std::fmt::Debug for PlaylistLibrary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaylistLibrary").finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "library_edit_tests.rs"]
mod tests;
