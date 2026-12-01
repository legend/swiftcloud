//! Typed reads (CoreKit `Networking/Catalog.swift`, plus `Catalog.availability` from
//! `Library/Unavailable.swift`): tracks, playlists, users and their profile tabs,
//! comments, search, charts, home selections, the feed, `/resolve`.
//!
//! Cache-first like Swift: reads go through the [`SyncStore`] when it has a fresh
//! copy, and everything fetched is written back so the next visit renders from disk.
//! Track hydration batches 50 ids per `GET /tracks?ids=` with 3 requests in flight
//! (api-v2's batch limit and ENDPOINTS.md's throttling advice).
//!
//! Charts: SoundCloud retired `GET /charts` (only trending/all-music still answered)
//! and its Top 50 pages, which is what broke the Mac app's charts, Top 50 and genre
//! tiles. The fix ported here reads what soundcloud.com shows now: the "Trending by
//! genre" system playlists (`soundcloud:system-playlists:trending-by-genre:<slug>`, 29
//! genres) and the editorial Buzzing playlists (5 genres, resolved from their
//! soundcloud.com URLs). Genres stored by older builds (`soundcloud:genres:<slug>`) map
//! to live slugs.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::api::{ApiClient, Method, RawPage};
use crate::auth::OfficialSession;
use crate::dto::{urn, Comment, FeedEntry, Page, Playlist, SearchResult, Selection, TrackInfo, User};
use crate::error::{Error, Result};
use crate::library_edit::is_part;
use crate::model_util::{is_system_playlist, system_playlist_id};
use crate::sync_store::{now_secs, SyncStore, TTL_SECS};

/// Batch size of `GET /tracks?ids=`.
pub const TRACK_BATCH: usize = 50;
const HYDRATE_IN_FLIGHT: usize = 3;
const AVAILABILITY_IN_FLIGHT: usize = 4;
const CONFIRM_IN_FLIGHT: usize = 6;

/// A chart genre: `id` is the slug used in the playlist urn/URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChartGenre {
    pub id: &'static str,
    pub name: &'static str,
}

const fn g(id: &'static str, name: &'static str) -> ChartGenre {
    ChartGenre { id, name }
}

/// Genres with a trending-by-genre playlist (all probed live by the Swift port).
pub const TRENDING_GENRES: &[ChartGenre] = &[
    g("all-genres", "All genres"),
    g("hip-hop", "Hip Hop"),
    g("trap", "Trap"),
    g("pop", "Pop"),
    g("electronic", "Electronic"),
    g("house", "House"),
    g("techno", "Techno"),
    g("edm", "EDM"),
    g("dubstep", "Dubstep"),
    g("trance", "Trance"),
    g("disco", "Disco"),
    g("rock", "Rock"),
    g("alternative-rock", "Alternative Rock"),
    g("indie", "Indie"),
    g("punk", "Punk"),
    g("metal", "Metal"),
    g("latin", "Latin"),
    g("reggaeton", "Reggaeton"),
    g("afrobeat", "Afrobeat"),
    g("dancehall", "Dancehall"),
    g("reggae", "Reggae"),
    g("soul", "Soul"),
    g("jazz", "Jazz"),
    g("blues", "Blues"),
    g("folk", "Folk"),
    g("country", "Country"),
    g("classical", "Classical"),
    g("ambient", "Ambient"),
    g("world", "World"),
];

/// Genres with a Buzzing playlist (soundcloud.com/buzzing-playlists/sets/buzzing-<slug>).
pub const BUZZING_GENRES: &[ChartGenre] = &[
    g("hip-hop", "Hip Hop & Rap"),
    g("electronic", "Electronic"),
    g("pop", "Pop"),
    g("r-b", "R&B"),
    g("mexico", "Mexico"),
];

/// Chart kinds: `trending` (default) or `buzzing`.
pub fn chart_genres(kind: &str) -> &'static [ChartGenre] {
    if kind == "buzzing" {
        BUZZING_GENRES
    } else {
        TRENDING_GENRES
    }
}

/// A stored genre that exists for `kind` (older builds stored `soundcloud:genres:<slug>`
/// from the retired /charts picker).
pub fn chart_genre(stored: &str, kind: &str) -> &'static str {
    const LEGACY: &[(&str, &str)] = &[
        ("all-music", "all-genres"),
        ("hiphoprap", "hip-hop"),
        ("rbsoul", "soul"),
        ("danceedm", "edm"),
        ("deephouse", "house"),
        ("alternativerock", "alternative-rock"),
        ("jazzblues", "jazz"),
        ("folksingersongwriter", "folk"),
        ("drumbass", "electronic"),
        ("piano", "classical"),
    ];
    let slug = stored.trim_start_matches("soundcloud:genres:");
    let slug = LEGACY.iter().find(|(old, _)| *old == slug).map(|(_, new)| *new).unwrap_or(slug);
    let genres = chart_genres(kind);
    if let Some(found) = genres.iter().find(|g| g.id == slug) {
        return found.id;
    }
    if kind == "buzzing" && slug == "soul" {
        return "r-b";
    }
    genres[0].id
}

/// Home page rows (HomeView's two loads): personalized selections and the trending
/// chart. Either may be empty when its request failed.
#[derive(Clone, Debug, Default)]
pub struct Home {
    pub selections: Vec<Selection>,
    pub trending: Vec<TrackInfo>,
}

/// A comment's like count and whether the signed-in account liked it (GraphQL
/// `userInteractions`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommentReaction {
    pub likes: u32,
    pub liked_by_me: bool,
}

const REACTION_TYPE: &str = "sc:interactiontype:reaction";
const LIKE_VALUE: &str = "sc:interactiontypevalue:like";
/// Comments per `userInteractions` call.
const REACTION_BATCH: usize = 50;
const REACTIONS_QUERY: &str = "query UserInteractions($parentUrn: String!, $interactionTypeUrn: String!, \
$targetUrns: [String!]!) {\n  user: userInteractions(parentUrn: $parentUrn, interactionTypeUrn: \
$interactionTypeUrn, targetUrns: $targetUrns) {\n    interactionCounts { count interactionTypeValueUrn }\n    \
targetUrn\n    userInteraction\n  }\n}";
const UPSERT_MUTATION: &str = "mutation UpsertInteraction($input: InteractionInput!) {\n  \
upsertInteraction(input: $input) { targetUrn interactionTypeValueUrn }\n}";
const REMOVE_MUTATION: &str = "mutation RemoveInteraction($input: InteractionInput!) {\n  \
removeInteraction(input: $input)\n}";
/// The people the signed-in account follows who liked a track — exactly what
/// soundcloud.com's track page shows ("X, Y and 27.5K others like this track"), in its
/// order, one call: the `TrackLikersClient` module's own query (found in the page's
/// bundle), read (not written), so no browser pass is needed.
const RELATED_LIKERS_QUERY: &str = "query RelatedTrackLikers($allTracksInput: AllTracksInput!) {\n  \
allTracks(allTracksInput: $allTracksInput) {\n    relatedLikers {\n      users {\n        urn\n        \
username\n        avatarUrl\n        permalinkUrl\n      }\n    }\n  }\n}";

/// One of [`Catalog::related_likers`]: GraphQL's User shape, not api-v2's.
#[derive(Clone, Debug)]
pub struct RelatedLiker {
    pub id: i64,
    pub username: String,
    pub avatar_url: Option<String>,
    /// The profile's last path segment (`soundcloud.com/<handle>`).
    pub handle: String,
}

/// Which of a set of ids SoundCloud still serves.
#[derive(Clone, Debug, Default)]
pub struct Availability {
    pub available: Vec<TrackInfo>,
    /// Confirmed gone (404/403 on the single lookup).
    pub missing: Vec<i64>,
}

pub struct Catalog {
    client: Arc<ApiClient>,
    store: Arc<dyn SyncStore>,
    official: Arc<OfficialSession>,
    /// When each profile was last fetched in full (`users/{id}`). A cached user row only
    /// stands in for a fetch if this process fetched it: rows also come from embedded
    /// users (search hits, feed actors, owners), which carry counts but no banner or bio.
    profiles_fetched: Mutex<HashMap<i64, i64>>,
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog").finish_non_exhaustive()
    }
}

impl Catalog {
    pub fn new(client: Arc<ApiClient>, store: Arc<dyn SyncStore>, official: Arc<OfficialSession>) -> Self {
        Self { client, store, official, profiles_fetched: Mutex::new(HashMap::new()) }
    }

    pub fn client(&self) -> &Arc<ApiClient> {
        &self.client
    }

    /// The reader for this account's own things, when the session's api-v2 token is
    /// absent but the official connection is live: the official api with the
    /// connection's token. The session client's pool and pacing carry over, and there is
    /// no 401 handler (a refused read must not set the session's renewal off). No
    /// `client_id` goes out — it would void the Bearer (see [`ApiClient::url`]). Built
    /// per call, so a refreshed token is the one used. `None` when the session's own api
    /// is signed in (it reads everything itself) or the connection is down.
    pub fn own_client(&self) -> Option<ApiClient> {
        if self.client.is_signed_in() {
            return None;
        }
        let token = self.official.access_token(false).ok()?;
        Some(self.client.probe_client(&token).with_base_url(self.official.api_base()).without_client_id())
    }

    pub fn store(&self) -> &Arc<dyn SyncStore> {
        &self.store
    }

    pub fn official(&self) -> &Arc<OfficialSession> {
        &self.official
    }

    // MARK: Tracks

    pub fn track(&self, id: i64, allow_stale: bool) -> Result<TrackInfo> {
        if let Some(t) = self.store.track(id) {
            let fresh = self.store.track_fetched_at(id).is_some_and(|at| now_secs() - at < TTL_SECS);
            if allow_stale || (fresh && Self::complete(&t)) {
                return Ok(t);
            }
        }
        let t = TrackInfo::from_json(&self.client.get(&format!("tracks/{id}"), &[])?)
            .ok_or_else(|| Error::Decoding("track object".into()))?;
        self.store.upsert_tracks(std::slice::from_ref(&t));
        Ok(t)
    }

    /// Hydrate in input order. Cached ids come from the store; ids SoundCloud doesn't
    /// return (deleted/private) are dropped. A cached copy without its transcodings came
    /// from a listing that embeds stubs (playlists carry `{id, …}` past the first few
    /// tracks): it can't be played or downloaded, so it is refreshed like a miss.
    pub fn tracks(&self, ids: &[i64]) -> Result<Vec<TrackInfo>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut seen = HashSet::new();
        let ids: Vec<i64> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        let cached = self.store.tracks(&ids);
        let mut fetch: Vec<i64> = cached.iter().filter(|t| !Self::complete(t)).map(|t| t.id()).collect();
        let known: HashSet<i64> = cached.iter().map(|t| t.id()).collect();
        fetch.extend(ids.iter().copied().filter(|id| !known.contains(id)));
        if !fetch.is_empty() {
            self.fetch_track_batches(&fetch)?;
        }
        Ok(self.store.tracks(&ids))
    }

    /// A cached copy that can be played and downloaded: it carries its transcodings.
    /// Local files (`file:` permalinks) never have any and don't need them.
    fn complete(t: &TrackInfo) -> bool {
        !t.track.transcodings.is_empty() || t.permalink_url.as_deref().is_some_and(|u| u.starts_with("file:"))
    }

    /// `GET /tracks?ids=` for every id (50 per request, 3 in flight), stored as they
    /// arrive. Returns what came back.
    pub fn fetch_track_batches(&self, ids: &[i64]) -> Result<Vec<TrackInfo>> {
        let batches: Vec<&[i64]> = ids.chunks(TRACK_BATCH).collect();
        let pages = parallel(&batches, HYDRATE_IN_FLIGHT, |batch| {
            let joined: Vec<String> = batch.iter().map(i64::to_string).collect();
            let page = RawPage::from_json(self.client.get("tracks", &[("ids", &joined.join(","))])?);
            let tracks: Vec<TrackInfo> = page.collection.iter().filter_map(TrackInfo::from_json).collect();
            self.store.upsert_tracks(&tracks);
            Ok(tracks)
        })?;
        Ok(pages.into_iter().flatten().collect())
    }

    pub fn related(&self, track_id: i64, limit: usize) -> Result<Vec<TrackInfo>> {
        Ok(self.track_page(&format!("tracks/{track_id}/related"), &[("limit", &limit.to_string())], None)?.items)
    }

    // MARK: Playlists

    /// Full playlist with every track hydrated (api-v2 only hydrates the first ~5).
    pub fn playlist(&self, id: i64, max_age_secs: i64) -> Result<Playlist> {
        if let Some(p) = self.store.playlist(id) {
            let fresh = self.store.playlist_fetched_at(id).is_some_and(|at| now_secs() - at < max_age_secs);
            if p.is_fully_hydrated() && fresh {
                return Ok(p);
            }
        }
        let j = self.client.get(&format!("playlists/{id}"), &[("representation", "full")])?;
        let p = Playlist::from_json(&j).ok_or_else(|| Error::Decoding(format!("playlist {id}")))?;
        self.hydrate(p)
    }

    /// System playlists ("Mixed for you", stations, trending-by-genre…) by urn.
    pub fn system_playlist(&self, urn: &str) -> Result<Playlist> {
        let j = self.client.get(&format!("system-playlists/{urn}"), &[])?;
        let p = Playlist::from_json(&j).ok_or_else(|| Error::Decoding("system playlist".into()))?;
        self.hydrate(p)
    }

    /// Either kind by urn.
    pub fn playlist_by_urn(&self, urn: &str) -> Result<Playlist> {
        if is_system_playlist(urn) {
            return self.system_playlist(urn);
        }
        let id = urn::numeric(urn).ok_or_else(|| Error::Decoding(format!("urn {urn}")))?;
        self.playlist(id, TTL_SECS)
    }

    /// Cached copy for instant first paint (may be partially hydrated).
    pub fn cached_playlist(&self, urn: &str) -> Option<Playlist> {
        let id = if is_system_playlist(urn) { system_playlist_id(urn) } else { urn::numeric(urn)? };
        self.store.playlist(id)
    }

    /// Cover for a playlist whose payload had no artwork: one request (no hydration),
    /// using the first embedded track's artwork like soundcloud.com.
    pub fn playlist_cover(&self, id: i64) -> Option<String> {
        if let Some(url) = self.store.playlist(id).and_then(|p| p.display_artwork_url().map(str::to_string)) {
            return Some(url);
        }
        let p = Playlist::from_json(&self.client.get(&format!("playlists/{id}"), &[]).ok()?)?;
        self.store.upsert_playlists(std::slice::from_ref(&p));
        p.display_artwork_url().map(str::to_string)
    }

    /// A playlist read some other way, with its tracks' details.
    pub fn hydrate_json(&self, j: &Value) -> Result<Playlist> {
        self.hydrate(Playlist::from_json(j).ok_or_else(|| Error::Decoding("playlist".into()))?)
    }

    fn hydrate(&self, p: Playlist) -> Result<Playlist> {
        self.store.upsert_tracks(&p.tracks);
        let tracks = self.tracks(&p.track_ids)?;
        let full = p.with_tracks(tracks);
        if let Some(owner) = &full.owner {
            self.store.upsert_users(std::slice::from_ref(owner));
        }
        self.store.upsert_playlists(std::slice::from_ref(&full));
        Ok(full)
    }

    // MARK: Users

    pub fn user(&self, id: i64, max_age_secs: i64) -> Result<User> {
        if max_age_secs > 0 {
            let full = self.profiles_fetched.lock().unwrap().get(&id).copied();
            if let (Some(u), Some(at)) = (self.store.user(id), full) {
                if u.followers_count.is_some() && now_secs() - at < max_age_secs {
                    return Ok(u);
                }
            }
        }
        let u = User::from_json(&self.client.get(&format!("users/{id}"), &[])?)
            .ok_or_else(|| Error::Decoding(format!("user {id}")))?;
        self.store.replace_user(&u);
        self.profiles_fetched.lock().unwrap().insert(id, now_secs());
        Ok(u)
    }

    pub fn user_tracks(&self, id: i64, next: Option<&str>) -> Result<Page<TrackInfo>> {
        self.track_page(&format!("users/{id}/tracks"), &[("limit", "50")], next)
    }

    pub fn user_top_tracks(&self, id: i64) -> Result<Vec<TrackInfo>> {
        Ok(self.track_page(&format!("users/{id}/toptracks"), &[("limit", "10")], None)?.items)
    }

    /// The links a user shows on their profile.
    pub fn user_links(&self, id: i64) -> Result<Vec<crate::profile_edit::Link>> {
        let j = self.client.get(&format!("users/{}/web-profiles", crate::dto::urn::user(id)), &[])?;
        crate::profile_edit::links_from(&j).ok_or_else(|| Error::Decoding("web profiles".into()))
    }

    /// Profile Playlists / Albums tab. Long playlists' `(k of n - UBC)` parts stay
    /// hidden; opening the main merges them.
    pub fn user_playlists(&self, id: i64, albums: bool, next: Option<&str>) -> Result<Page<Playlist>> {
        let path = if albums { format!("users/{id}/albums") } else { format!("users/{id}/playlists_without_albums") };
        let page = self.client.page(&path, &[("limit", "30")], next)?;
        let all: Vec<Playlist> = page.collection.iter().filter_map(Playlist::from_json).collect();
        self.store.upsert_playlists(&all);
        Ok(Page { items: all.into_iter().filter(|p| !is_part(p)).collect(), next: page.next_href })
    }

    /// `/users/<id>/track_likes`: another user's likes, hydrated.
    pub fn user_likes(&self, id: i64, next: Option<&str>) -> Result<Page<TrackInfo>> {
        let page = self.client.page(&format!("users/{id}/track_likes"), &[("limit", "50")], next)?;
        let tracks: Vec<TrackInfo> = page.collection.iter().filter_map(|j| TrackInfo::from_json(&j["track"])).collect();
        self.store.upsert_tracks(&tracks);
        Ok(Page { items: tracks, next: page.next_href })
    }

    /// Profile Reposts tab: `GET /stream/users/<id>/reposts`.
    pub fn user_reposts(&self, id: i64, next: Option<&str>) -> Result<Page<FeedEntry>> {
        let page = self.client.page(&format!("stream/users/{id}/reposts"), &[("limit", "30")], next)?;
        let entries: Vec<FeedEntry> =
            page.collection.iter().enumerate().filter_map(|(i, j)| FeedEntry::from_json(j, i)).collect();
        let tracks: Vec<TrackInfo> = entries.iter().filter_map(|e| e.track.clone()).collect();
        self.store.upsert_tracks(&tracks);
        Ok(Page { items: entries, next: page.next_href })
    }

    pub fn followers(&self, id: i64, next: Option<&str>) -> Result<Page<User>> {
        self.user_page(&format!("users/{id}/followers"), next)
    }

    pub fn followings(&self, id: i64, next: Option<&str>) -> Result<Page<User>> {
        self.user_page(&format!("users/{id}/followings"), next)
    }

    pub fn related_artists(&self, id: i64) -> Result<Vec<User>> {
        Ok(self.user_page(&format!("users/{id}/relatedartists"), None)?.items)
    }

    // MARK: Comments

    pub fn comments(&self, track_id: i64, next: Option<&str>) -> Result<Page<Comment>> {
        // threaded=1 keeps each thread (root + same-timestamp replies) contiguous.
        let q = [("threaded", "1"), ("filter_replies", "0"), ("limit", "50"), ("sort", "newest")];
        let page = self.client.page(&format!("tracks/{track_id}/comments"), &q, next)?;
        Ok(Page { items: page.collection.iter().filter_map(Comment::from_json).collect(), next: page.next_href })
    }

    /// Official API: `POST /tracks/{urn}/comments {"comment": {body, timestamp}}`.
    pub fn post_comment(&self, track_id: i64, body: &str, at_ms: Option<i64>) -> Result<Comment> {
        let mut attrs = json!({ "body": body });
        if let Some(ms) = at_ms {
            attrs["timestamp"] = json!(ms);
        }
        let j = self.official.request(
            Method::Post,
            &format!("tracks/{}/comments", urn::track(track_id)),
            Some(&json!({ "comment": attrs })),
        )?;
        Comment::from_json(&j).ok_or_else(|| Error::Decoding("comment".into()))
    }

    /// Reply = a comment at the parent's timestamp starting with "@handle" (how
    /// soundcloud.com threads replies).
    pub fn reply(&self, parent: &Comment, track_id: i64, body: &str) -> Result<Comment> {
        let handle = parent.user.as_ref().map(User::handle);
        self.reply_to(handle.as_deref(), parent.timestamp_ms, track_id, body)
    }

    /// [`Catalog::reply`] for a caller that kept only the parent's handle and position.
    pub fn reply_to(&self, handle: Option<&str>, at_ms: Option<i64>, track_id: i64, body: &str) -> Result<Comment> {
        let mut text = body.trim().to_string();
        if let Some(handle) = handle {
            if !text.starts_with(&format!("@{handle}")) {
                text = format!("@{handle} {text}");
            }
        }
        self.post_comment(track_id, &text, at_ms)
    }

    /// Like counts and my like state for the comments of one track (50 per GraphQL call).
    pub fn comment_reactions(&self, track_id: i64, ids: &[i64]) -> Result<HashMap<i64, CommentReaction>> {
        let mut out = HashMap::new();
        for chunk in ids.chunks(REACTION_BATCH) {
            let targets: Vec<String> = chunk.iter().map(|id| format!("soundcloud:comments:{id}")).collect();
            let data = self.client.graphql(
                "UserInteractions",
                REACTIONS_QUERY,
                json!({
                    "parentUrn": urn::track(track_id),
                    "interactionTypeUrn": REACTION_TYPE,
                    "targetUrns": targets,
                }),
            )?;
            for item in data["user"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                let Some(id) = item["targetUrn"].as_str().and_then(urn::numeric) else { continue };
                let likes = item["interactionCounts"]
                    .as_array()
                    .and_then(|c| c.iter().find(|c| c["interactionTypeValueUrn"] == LIKE_VALUE))
                    .and_then(|c| c["count"].as_u64())
                    .unwrap_or(0);
                out.insert(
                    id,
                    CommentReaction {
                        likes: u32::try_from(likes).unwrap_or(u32::MAX),
                        liked_by_me: item["userInteraction"] == LIKE_VALUE,
                    },
                );
            }
        }
        Ok(out)
    }

    /// Like or unlike a comment (soundcloud.com's comment heart: GraphQL
    /// `upsertInteraction` / `removeInteraction`). The gatekeeper only lets these through
    /// with a browser's pass ([`crate::browser::gate_pass`]); a refused pass is dropped so
    /// the next try reads the browsers again.
    pub fn set_comment_like(&self, track_id: i64, comment_id: i64, liked: bool) -> Result<()> {
        let pass = crate::browser::gate_pass().ok_or_else(|| {
            Error::Message(
                "Liking comments needs soundcloud.com opened once in a browser on this computer (Firefox, Chrome…). Open it there, then try again."
                    .into(),
            )
        })?;
        let input = json!({"input": {
            "parentUrn": urn::track(track_id),
            "interactionTypeUrn": REACTION_TYPE,
            "interactionTypeValueUrn": LIKE_VALUE,
            "targetUrn": format!("soundcloud:comments:{comment_id}"),
        }});
        let (operation, query) =
            if liked { ("UpsertInteraction", UPSERT_MUTATION) } else { ("RemoveInteraction", REMOVE_MUTATION) };
        match self.client.graphql_as(operation, query, input, &pass) {
            Ok(_) => Ok(()),
            Err(Error::BlockedByBotProtection) => {
                crate::browser::forget_gate_pass();
                Err(Error::Message(
                    "SoundCloud wants a browser check first: open soundcloud.com in your browser, then try again."
                        .into(),
                ))
            }
            Err(e) => Err(e),
        }
    }

    /// The people the signed-in account follows who liked `track_id` (up to `want`,
    /// which is all the page's line names), the site's own order. Signed out, or nobody
    /// followed liked it: an empty answer (the page shows no line).
    pub fn related_likers(&self, track_id: i64, want: usize) -> Result<Vec<RelatedLiker>> {
        let data = self.client.graphql(
            "RelatedTrackLikers",
            RELATED_LIKERS_QUERY,
            json!({"allTracksInput": {"trackKeys": [{"urn": urn::track(track_id)}]}}),
        )?;
        let users = data["allTracks"][0]["relatedLikers"]["users"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        Ok(users
            .iter()
            .filter_map(|u| {
                Some(RelatedLiker {
                    id: u["urn"].as_str().and_then(urn::numeric)?,
                    username: u["username"].as_str()?.to_string(),
                    avatar_url: u["avatarUrl"].as_str().map(str::to_string),
                    handle: u["permalinkUrl"]
                        .as_str()
                        .and_then(|url| url.trim_end_matches('/').rsplit('/').next())
                        .unwrap_or_default()
                        .to_string(),
                })
            })
            .take(want)
            .collect())
    }

    /// Tell SoundCloud a track was played: `POST me/play-history {"track_urn"}` —
    /// soundcloud.com's own call (a capture; the body is just the urn). Sent **as the
    /// browser's site session** (`Authorization: OAuth <its JWT>` + its User-Agent,
    /// [`crate::browser::site_session_of`]): the same POST on the app's own token is
    /// answered 204 and then quietly dropped, so the browser's is the only one that
    /// records. The local log stays the app's own.
    pub fn record_play_as(&self, track_id: i64, site: &crate::browser::SiteSession) -> Result<()> {
        let auth = format!("OAuth {}", site.jwt);
        let body = json!({"track_urn": urn::track(track_id)});
        self.client.post_as("me/play-history", &body, &auth, &site.user_agent).map(|_| ())
    }

    /// The official API has no comment delete; api-v2's may be refused by bot protection.
    pub fn delete_comment(&self, id: i64) -> Result<()> {
        self.client.delete(&format!("comments/{id}"))
    }

    // MARK: Discovery

    /// `category` ∈ tracks|users|playlists|albums, or "" for everything.
    pub fn search(&self, query: &str, category: &str, next: Option<&str>, limit: usize) -> Result<SearchResult> {
        let path = if category.is_empty() { "search".to_string() } else { format!("search/{category}") };
        let page = self.client.page(&path, &[("q", query), ("limit", &limit.to_string())], next)?;
        let mut out = SearchResult { next_href: page.next_href, total: page.total, ..SearchResult::default() };
        for j in &page.collection {
            match j["kind"].as_str() {
                Some("track") => out.tracks.extend(TrackInfo::from_json(j)),
                Some("user") => out.users.extend(User::from_json(j)),
                // "(k of n - UBC)" parts belong to a longer playlist; they never list alone.
                Some("playlist" | "system-playlist") => {
                    out.playlists.extend(Playlist::from_json(j).filter(|p| !is_part(p)))
                }
                _ => {}
            }
        }
        self.store.upsert_tracks(&out.tracks);
        self.store.upsert_users(&out.users);
        Ok(out)
    }

    /// Autocomplete: `GET /search/queries`.
    pub fn search_suggestions(&self, query: &str) -> Result<Vec<String>> {
        let page = RawPage::from_json(self.client.get("search/queries", &[("q", query), ("limit", "8")])?);
        Ok(page
            .collection
            .iter()
            .filter_map(|j| j["output"].as_str().or_else(|| j["query"].as_str()).map(str::to_string))
            .collect())
    }

    /// `kind` ∈ trending|buzzing; `genre` any stored or live slug (see module docs).
    pub fn charts(&self, kind: &str, genre: &str, limit: usize) -> Result<Vec<TrackInfo>> {
        let slug = chart_genre(genre, kind);
        let playlist = if kind == "buzzing" {
            let url = format!("https://soundcloud.com/buzzing-playlists/sets/buzzing-{slug}");
            let found = self
                .resolve(&url)?
                .playlists
                .into_iter()
                .next()
                .ok_or_else(|| Error::Decoding(format!("buzzing playlist {slug}")))?;
            self.playlist(found.id, TTL_SECS)?
        } else {
            self.system_playlist(&format!("soundcloud:system-playlists:trending-by-genre:{slug}"))?
        };
        let tracks: Vec<TrackInfo> = playlist.tracks.into_iter().take(limit).collect();
        self.store.upsert_tracks(&tracks);
        Ok(tracks)
    }

    /// Personalized home rows: "More of what you like", "Mixed for you", stations…
    pub fn mixed_selections(&self) -> Result<Vec<Selection>> {
        let page = RawPage::from_json(self.client.get("mixed-selections", &[("limit", "20")])?);
        Ok(page.collection.iter().filter_map(Selection::from_json).collect())
    }

    /// Both home loads, each failing soft like HomeView's `try?`.
    pub fn home(&self) -> Home {
        std::thread::scope(|s| {
            let sel = s.spawn(|| self.mixed_selections().unwrap_or_default());
            let trending = self.charts("trending", "all-genres", 20).unwrap_or_default();
            Home { selections: sel.join().unwrap_or_default(), trending }
        })
    }

    /// [`Catalog::home`] for a page that shows an error: `Err` only when both loads
    /// failed (HomeView's "SoundCloud didn't respond."). Rows that only make sense as
    /// a list ("Recently Played" duplicates Jump Back In) are left out.
    pub fn home_checked(&self) -> Result<Home> {
        let (selections, trending) = std::thread::scope(|s| {
            let sel = s.spawn(|| self.mixed_selections());
            let trending = self.charts("trending", "all-genres", 20);
            (sel.join().unwrap_or(Err(Error::Cancelled)), trending)
        });
        if let (Err(e), Err(_)) = (&selections, &trending) {
            return Err(e.clone());
        }
        let selections = selections.unwrap_or_default().into_iter().filter(|s| !s.id.contains("recently-played"));
        Ok(Home { selections: selections.collect(), trending: trending.unwrap_or_default() })
    }

    /// Feed: `GET /stream`, original uploads and reposts.
    pub fn stream(&self, next: Option<&str>) -> Result<Page<FeedEntry>> {
        let page = self.client.page("stream", &[("limit", "40"), ("promoted_playlist", "true")], next)?;
        let entries: Vec<FeedEntry> =
            page.collection.iter().enumerate().filter_map(|(i, j)| FeedEntry::from_json(j, i)).collect();
        let tracks: Vec<TrackInfo> = entries.iter().filter_map(|e| e.track.clone()).collect();
        let actors: Vec<User> = entries.iter().filter_map(|e| e.actor.clone()).collect();
        self.store.upsert_tracks(&tracks);
        self.store.upsert_users(&actors);
        Ok(Page { items: entries, next: page.next_href })
    }

    /// `GET /resolve?url=`: any soundcloud.com link to its object.
    pub fn resolve(&self, url: &str) -> Result<SearchResult> {
        let j = self.client.get("resolve", &[("url", url)])?;
        let mut out = SearchResult::default();
        match j["kind"].as_str() {
            Some("track") => out.tracks.extend(TrackInfo::from_json(&j)),
            Some("user") => out.users.extend(User::from_json(&j)),
            Some("playlist" | "system-playlist") => out.playlists.extend(Playlist::from_json(&j)),
            _ => {}
        }
        self.store.upsert_tracks(&out.tracks);
        self.store.upsert_users(&out.users);
        Ok(out)
    }

    // MARK: Availability (Unavailable.swift)

    /// Which of `ids` SoundCloud still serves, from a fresh lookup (refreshes cached
    /// metadata). Ids a batch leaves out are confirmed one by one: only a 404/403
    /// counts as missing, so a flaky batch never reports tracks as gone.
    pub fn availability(&self, ids: &[i64]) -> Result<Availability> {
        if ids.is_empty() {
            return Ok(Availability::default());
        }
        let batches: Vec<&[i64]> = ids.chunks(TRACK_BATCH).collect();
        let mut found: Vec<TrackInfo> = parallel(&batches, AVAILABILITY_IN_FLIGHT, |batch| {
            let joined: Vec<String> = batch.iter().map(i64::to_string).collect();
            let page = RawPage::from_json(self.client.get("tracks", &[("ids", &joined.join(","))])?);
            Ok(page.collection.iter().filter_map(TrackInfo::from_json).collect::<Vec<_>>())
        })?
        .into_iter()
        .flatten()
        .collect();
        self.store.upsert_tracks(&found);
        let returned: HashSet<i64> = found.iter().map(TrackInfo::id).collect();
        let unreturned: Vec<i64> = ids.iter().copied().filter(|id| !returned.contains(id)).collect();
        // (id, track, confirmed gone); other errors are unknown and claim neither.
        let checked = parallel(&unreturned, CONFIRM_IN_FLIGHT, |&id| {
            Ok(match self.client.get(&format!("tracks/{id}"), &[]) {
                Ok(j) => (id, TrackInfo::from_json(&j), false),
                Err(Error::Http { status: 404 | 403, .. }) => (id, None, true),
                Err(_) => (id, None, false),
            })
        })?;
        let mut missing = Vec::new();
        for (id, track, gone) in checked {
            if gone {
                missing.push(id);
            }
            if let Some(t) = track {
                self.store.upsert_tracks(std::slice::from_ref(&t));
                found.push(t);
            }
        }
        Ok(Availability { available: found, missing })
    }

    /// What soundcloud.com's embed service (public: no login goes with it) knows of tracks the
    /// api doesn't serve.
    pub fn embeds(&self, ids: &[i64]) -> Vec<(i64, Embed)> {
        const IN_FLIGHT: usize = 3;
        parallel(ids, IN_FLIGHT, |&id| Ok((id, self.embed(id)))).unwrap_or_default()
    }

    fn embed(&self, id: i64) -> Embed {
        let url = format!("https://api.soundcloud.com/tracks/{id}");
        let Some(site) = self.client.web_base() else { return Embed::Unknown };
        let sent = self.client.agent().get(&format!("{site}oembed"));
        match sent.query("format", "json").query("url", &url).call() {
            Ok(r) => match crate::api::read_json(Ok(r)).ok().and_then(|j| embedded(id, &j)) {
                Some(t) => Embed::There(Box::new(t)),
                None => Embed::Unknown,
            },
            Err(ureq::Error::Status(404, _)) => Embed::Gone,
            Err(_) => Embed::Unknown,
        }
    }

    // MARK: Paging helpers

    fn track_page(&self, path: &str, query: &[(&str, &str)], next: Option<&str>) -> Result<Page<TrackInfo>> {
        let page = self.client.page(path, query, next)?;
        let tracks: Vec<TrackInfo> = page.collection.iter().filter_map(TrackInfo::from_json).collect();
        self.store.upsert_tracks(&tracks);
        Ok(Page { items: tracks, next: page.next_href })
    }

    fn user_page(&self, path: &str, next: Option<&str>) -> Result<Page<User>> {
        let page = self.client.page(path, &[("limit", "50")], next)?;
        let users: Vec<User> = page.collection.iter().filter_map(User::from_json).collect();
        self.store.upsert_users(&users);
        Ok(Page { items: users, next: page.next_href })
    }

    /// Raw api-v2 GET for callers that need a field the models don't carry.
    pub fn raw(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        self.client.get(path, query)
    }
}

/// The embed service's answer for a track.
pub enum Embed {
    /// It is still there, with what is known of it: the api withholds it.
    There(Box<TrackInfo>),
    Gone,
    /// No answer, or none that says anything.
    Unknown,
}

/// The track of an oEmbed answer ("Title by Artist").
fn embedded(id: i64, j: &Value) -> Option<TrackInfo> {
    let artist = j["author_name"].as_str().unwrap_or("").trim();
    let full = j["title"].as_str()?.trim();
    let title = full.strip_suffix(&format!(" by {artist}")).unwrap_or(full);
    let cover = j["thumbnail_url"].as_str().filter(|u| u.contains("sndcdn.com") && !u.contains("placeholder"));
    TrackInfo::from_json(&serde_json::json!({
        "id": id, "title": title, "artwork_url": cover, "duration": 0, "policy": "BLOCK",
        "permalink_url": null, "user": {"id": 0, "username": artist},
    }))
}

/// Runs `f` over `items` on up to `workers` threads (Swift's task groups with a fixed
/// number in flight). Results keep input order. The first error stops new work and is
/// returned, like a throwing task group.
pub(crate) fn parallel<T: Sync, R: Send>(
    items: &[T],
    workers: usize,
    f: impl Fn(&T) -> Result<R> + Sync,
) -> Result<Vec<R>> {
    if items.len() <= 1 || workers <= 1 {
        return items.iter().map(&f).collect();
    }
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let results: Mutex<Vec<Option<Result<R>>>> = Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..workers.min(items.len()) {
            s.spawn(|| loop {
                if failed.load(Ordering::SeqCst) {
                    break;
                }
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(item) = items.get(i) else { break };
                let r = f(item);
                if r.is_err() {
                    failed.store(true, Ordering::SeqCst);
                }
                results.lock().unwrap()[i] = Some(r);
            });
        }
    });
    let mut out = Vec::with_capacity(items.len());
    let mut first_err = None;
    for r in results.into_inner().unwrap().into_iter().flatten() {
        match r {
            Ok(v) => out.push(v),
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(out),
    }
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
pub(crate) mod tests;
