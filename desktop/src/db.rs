//! The real `LibrarySource`: the Mac app's database (`swiftcloud_core::cache`), read the way
//! its libraries read it, into the `Library` the pages bind to.
//!
//!   swiftcloud --db PATH            a scratch copy of PATH (the original is only read)
//!   SWIFTCLOUD_DB=PATH swiftcloud  the same without the flag
//!   SWIFTCLOUD_DB_INPLACE=1         PATH itself (read-only unless the engine services
//!                                    write: then the app's own file changes)
//!
//! The copy is opened read-only unless something will write (likes sync, downloads:
//! `engine.rs`). Liked Tracks, playlists (long ones already merged with their parts),
//! Unavailable, Downloads, History, Local Files and the account come from the cache;
//! artwork as image URLs (`art.rs` reads the Mac app's image cache, `artwork_cache`, or
//! fetches what is missing).
//! Feed, home and comments aren't cached by the app, so those pages stay empty until
//! the engine fetches them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use swiftcloud_core::cache::{
    swift, AppDatabase, CacheStore, CachedPlaylist, CachedTrack, CachedUser, Library as CacheLibrary, OpenMode,
    SavedEqualizer, SavedSession, UnavailableSource,
};
use swiftcloud_core::dto::{self, TrackInfo};
use swiftcloud_core::local_tracks::LocalTrack;
use swiftcloud_core::model_util::user_location;
use swiftcloud_core::offline_store::OfflineState;

use crate::model::{self, Library, LibrarySource};

/// A queue put back from the database.
pub struct SavedQueue {
    pub session: SavedSession,
    /// In play order.
    pub tracks: Vec<model::Track>,
    /// Index of the current track in `tracks`.
    pub cursor: usize,
}

/// An open app database (a scratch copy unless `SWIFTCLOUD_DB_INPLACE=1`).
pub struct Database {
    db: AppDatabase,
}

impl Database {
    /// `path`, else `SWIFTCLOUD_DB`. `writable`: the engine services will write.
    pub fn open(path: Option<&Path>, writable: bool) -> Result<Self, String> {
        let db = AppDatabase::open(path, !writable).map_err(|e| e.to_string())?;
        Ok(Self { db })
    }

    /// The app's own database (`default_database_path`) as the installed app opens it:
    /// in place and writable, made on a first run. `scratch`: a throwaway copy instead
    /// (second instances, test runs next to the real app).
    pub fn open_default(scratch: bool) -> Result<Self, String> {
        let db = if scratch {
            let path = swiftcloud_core::cache::default_database_path().ok_or("no home folder for the app database")?;
            AppDatabase::open_mode(&path, OpenMode::Scratch, false, true)
        } else {
            AppDatabase::open_default()
        };
        Ok(Self { db: db.map_err(|e| e.to_string())? })
    }

    /// Swift's default downloads folder for this database (`Offline` next to it).
    pub fn default_downloads_root(&self) -> PathBuf {
        swiftcloud_core::cache::default_downloads_root(self.db.source())
    }

    /// The store for the engine services (keep the `Database` alive with it).
    pub fn store(&self) -> Arc<CacheStore> {
        self.db.shared_store()
    }

    /// The soundcloud.com session a sign-in left in the database (Swift's `session.token`).
    pub fn stored_token(&self) -> Option<String> {
        swiftcloud_core::session::stored_token(&*self.db.shared_store())
    }

    pub fn is_read_only(&self) -> bool {
        self.db.store().is_read_only()
    }

    /// Working on a scratch copy (writes don't reach the source).
    pub fn is_copy(&self) -> bool {
        self.db.is_copy()
    }

    /// The queue the last run left (`Player.restoreSession`): its tracks from the library
    /// or the cache, in play order, and where the current one sits. Tracks the cache
    /// doesn't know any more are skipped; None when nothing usable is left.
    pub fn saved_queue(&self, lib: &mut Library) -> Option<SavedQueue> {
        let store = self.db.store();
        let session = store.session().ok()??;
        let missing: Vec<i64> = session.ids.iter().copied().filter(|&id| lib.track(id).is_none()).collect();
        if !missing.is_empty() {
            let ready: HashSet<i64> = store.ready_track_ids().ok()?.into_iter().collect();
            let mut art = Art;
            let found: Vec<model::Track> =
                store.tracks(&missing).ok()?.iter().map(|t| track(&mut art, t, ready.contains(&t.id))).collect();
            lib.absorb(&found, &[], &[]);
        }
        let (ids, cursor) = session.resolve(|id| lib.track(id).is_some())?;
        let tracks = ids.iter().filter_map(|&id| lib.track(id).cloned()).collect();
        Some(SavedQueue { session, tracks, cursor })
    }

    /// The equalizer the last run left (`EqualizerStore.init`).
    pub fn saved_equalizer(&self) -> Option<SavedEqualizer> {
        self.db.store().equalizer().ok()?
    }

    /// The volume the last Rust run left (the Mac app keeps its own in UserDefaults).
    pub fn saved_volume(&self) -> Option<f32> {
        self.db.store().volume().ok()?
    }

    /// The database is the app's own file and open for writing: the player may save.
    pub fn can_save(&self) -> bool {
        !self.db.is_copy() && !self.db.store().is_read_only()
    }

    /// For the log: never the path's contents, only where it is and how it's open.
    pub fn describe(&self) -> String {
        let how = match (self.db.is_copy(), self.db.store().is_read_only()) {
            (true, true) => "a read-only scratch copy",
            (true, false) => "a scratch copy",
            (false, true) => "in place, read-only",
            (false, false) => "in place (writes reach the app's database)",
        };
        format!("{} ({how})", self.db.source().display())
    }
}

impl LibrarySource for Database {
    fn load(&self) -> Result<Library, String> {
        let base = self.db.source().parent().map(Path::to_path_buf).unwrap_or_default();
        read(self.db.store(), base).map_err(|e| e.to_string())
    }
}

/// Seconds → "5 min. ago" (`Date.formatted(.relative(presentation: .named,
/// unitsStyle: .abbreviated))`, the units it picks).
pub fn relative(secs_ago: i64) -> String {
    let s = secs_ago.max(0);
    let (min, hr, day) = (60, 3600, 86_400);
    match s {
        _ if s < min => "now".into(),
        _ if s < hr => format!("{} min. ago", s / min),
        _ if s < day => format!("{} hr. ago", s / hr),
        _ if s < 2 * day => "yesterday".into(),
        _ if s < 7 * day => format!("{} days ago", s / day),
        _ if s < 14 * day => "last week".into(),
        _ if s < 30 * day => format!("{} wk. ago", s / (7 * day)),
        _ if s < 60 * day => "last month".into(),
        _ if s < 365 * day => format!("{} mo. ago", s / (30 * day)),
        _ if s < 730 * day => "last year".into(),
        _ => format!("{} yr. ago", s / (365 * day)),
    }
}

/// Images are referred to by URL: the page asks `art.rs` for the size it draws, which reads
/// the Mac app's artwork cache (or fetches the image) off the UI thread.
struct Art;

impl Art {
    fn path(&mut self, url: Option<&str>) -> Option<String> {
        url.filter(|u| !u.is_empty()).map(str::to_string)
    }
}

fn date(reference: Option<f64>) -> Option<String> {
    reference.map(|r| swift::iso8601(swift::unix_from_reference(r) as i64)[..10].to_string())
}

fn track(art: &mut Art, t: &CachedTrack, downloaded: bool) -> model::Track {
    model::Track {
        id: t.id,
        title: t.title.clone(),
        artist: t.artist_name().to_string(),
        verified: t.user.as_ref().is_some_and(|u| u.verified),
        plays: t.play_count,
        plays_text: None,
        duration_ms: t.duration_ms,
        artwork: art.path(t.display_artwork_url()),
        downloaded,
        snippet: t.is_snippet(),
        unavailable: !t.is_playable(),
        user_id: t.user_id.or(t.user.as_ref().map(|u| u.id)),
        genre: t.genre.clone(),
        created: date(t.created_at),
        likes: t.likes_count,
        reposts: t.reposts_count,
        comments: t.comment_count,
        description: t.description_text.clone(),
        tags: t.tags.clone(),
        local: false,
        waveform_url: t.waveform_url.clone(),
        permalink: t.permalink_url.clone(),
    }
}

fn user(art: &mut Art, u: &CachedUser) -> model::User {
    model::User {
        id: u.id,
        username: u.username.clone(),
        handle: u.handle(),
        full_name: u.full_name.clone(),
        location: user_location(u.city.as_deref(), u.country.as_deref()),
        verified: u.verified,
        followers: u.followers_count,
        followings: u.followings_count,
        track_count: u.track_count,
        playlist_count: u.playlist_count,
        avatar: art.path(u.avatar_url.as_deref()),
        banner: art.path(u.banner_url.as_deref()),
        description: u.description_text.clone(),
        permalink: u.permalink_url.clone(),
        ..Default::default()
    }
}

fn playlist(art: &mut Art, p: &CachedPlaylist) -> model::Playlist {
    let cover = p.artwork_url.as_deref().or_else(|| p.tracks.first().and_then(|t| t.display_artwork_url()));
    model::Playlist {
        id: p.id,
        title: p.title.clone(),
        artwork: art.path(cover),
        owner: p.owner.as_ref().map(|o| o.id),
        track_ids: p.track_ids.clone(),
        track_count: usize::try_from(p.track_count).ok(),
        album: p.is_album,
        public: p.is_public,
        likes: p.likes_count,
        description: p.description_text.clone(),
        system: p.is_system(),
        urn: Some(p.urn.clone()),
        permalink: p.permalink_url.clone(),
    }
}

/// How many plays of the log the History page reads (`HistoryStore.load`: 400).
pub const HISTORY_PLAYS: usize = 400;

/// The engine's api-v2 results (search, charts) as page rows, through the same
/// mapping as cached rows and with the same artwork lookup.
pub struct Converter {
    art: Art,
}

impl Converter {
    pub fn new(_store: &CacheStore) -> Self {
        Self { art: Art }
    }

    pub fn track(&mut self, t: &TrackInfo, downloaded: bool) -> model::Track {
        track(&mut self.art, &CachedTrack::from_info(t), downloaded)
    }

    /// A row read back from the cache (the listening history).
    pub fn cached_track(&mut self, t: &CachedTrack, downloaded: bool) -> model::Track {
        track(&mut self.art, t, downloaded)
    }

    pub fn user(&mut self, u: &dto::User) -> model::User {
        user(&mut self.art, &CachedUser::from_dto(u))
    }

    pub fn playlist(&mut self, p: &dto::Playlist) -> model::Playlist {
        playlist(&mut self.art, &CachedPlaylist::from_dto(p))
    }
}

/// The whole read: one pass over the tables the pages show.
fn read(store: &CacheStore, base: PathBuf) -> swiftcloud_core::cache::CacheResult<Library> {
    let cache = CacheLibrary::new(store)?;
    let mut art = Art;
    let account = cache.account_id();
    let offline = store.offline_rows()?;
    let ready: Vec<i64> = store.ready_track_ids()?;
    let ready_set: HashSet<i64> = ready.iter().copied().collect();

    // Liked Tracks (LikesLibrary.reloadFromCache: removed ones only when downloaded).
    let liked = cache.liked_cached_tracks()?;
    let tracks: Vec<model::Track> = liked.iter().map(|t| track(&mut art, t, ready_set.contains(&t.id))).collect();
    let mut users: HashMap<i64, model::User> = HashMap::new();
    for t in &liked {
        if let Some(u) = &t.user {
            users.entry(u.id).or_insert_with(|| user(&mut art, u));
        }
    }

    // Playlists: own (merged with their parts), then liked.
    let playlists_of = |ids: Vec<i64>| -> swiftcloud_core::cache::CacheResult<Vec<CachedPlaylist>> {
        let mut out = Vec::new();
        for id in ids {
            out.extend(store.playlist(id)?);
        }
        Ok(out)
    };
    let (own, liked_sets) = match account {
        Some(a) => (playlists_of(store.own_playlist_ids(a)?)?, playlists_of(store.liked_playlist_ids(a)?)?),
        None => (Vec::new(), Vec::new()),
    };
    for p in own.iter().chain(&liked_sets) {
        if let Some(o) = &p.owner {
            users.entry(o.id).or_insert_with(|| user(&mut art, o));
        }
    }

    // History (newest first, each track once) and Unavailable.
    let mut seen = HashSet::new();
    let history: Vec<i64> =
        store.recent_plays(HISTORY_PLAYS)?.into_iter().map(|p| p.track_id).filter(|id| seen.insert(*id)).collect();
    let unavailable_rows = cache.unavailable()?;

    // Every other track a page references, from the cache.
    let liked_ids: HashSet<i64> = tracks.iter().map(|t| t.id).collect();
    let mut wanted: Vec<i64> = Vec::new();
    let mut want = |id: i64| {
        if !liked_ids.contains(&id) && !wanted.contains(&id) {
            wanted.push(id);
        }
    };
    own.iter().chain(&liked_sets).flat_map(|p| p.track_ids.iter().copied()).for_each(&mut want);
    history.iter().copied().for_each(&mut want);
    offline.iter().map(|r| r.track_id).for_each(&mut want);
    let catalog: Vec<model::Track> =
        store.tracks(&wanted)?.iter().map(|t| track(&mut art, t, ready_set.contains(&t.id))).collect();

    let unavailable: Vec<model::Unavailable> = unavailable_rows
        .iter()
        .map(|u| {
            let (playlist, playlist_title) = match &u.source {
                UnavailableSource::Likes => (None, None),
                UnavailableSource::Playlist { id, title } => (Some(*id), Some(title.clone())),
            };
            model::Unavailable {
                track_id: u.track_id,
                title: u.track.as_ref().map(|t| t.title.clone()),
                artist: u.track.as_ref().map(|t| t.artist_name().to_string()),
                artwork: u.track.as_ref().and_then(|t| art.path(t.display_artwork_url())),
                duration_ms: u.track.as_ref().map_or(0, |t| t.duration_ms),
                waveform_url: u.track.as_ref().and_then(|t| t.waveform_url.clone()),
                playlist,
                playlist_title,
                reason: u.reason.as_str().to_string(),
                first_seen: swift::iso8601(u.first_seen)[..10].to_string(),
                updated: u.restored_at.unwrap_or(u.first_seen),
                restored_at: u.restored_at.map(|at| swift::iso8601(at)[..10].to_string()),
                downloaded: ready_set.contains(&u.track_id),
            }
        })
        .collect();

    // Downloads: finished newest first, the rest as the queue.
    let active: Vec<model::DownloadStatus> = offline
        .iter()
        .filter(|r| r.state != OfflineState::Ready)
        .map(|r| model::DownloadStatus {
            track_id: r.track_id,
            state: r.state.as_str().to_string(),
            progress: r.progress as f32,
            bytes: r.bytes.max(0) as u64,
            eta_s: None,
            message: r.message.clone(),
        })
        .collect();
    let total_bytes = offline.iter().filter(|r| r.state == OfflineState::Ready).map(|r| r.bytes.max(0) as u64).sum();

    // Local files (LocalTrack.asTrack's ids).
    let local_tracks = store
        .local_tracks()?
        .into_iter()
        .map(|r| {
            let id = LocalTrack {
                id: r.id.clone(),
                path: r.path.clone().into(),
                title: r.title.clone(),
                artist: r.artist.clone(),
                album: r.album.clone(),
                duration_ms: r.duration_ms,
            }
            .track_id();
            model::Track {
                id,
                title: r.title,
                artist: r.artist.unwrap_or_default(),
                duration_ms: r.duration_ms,
                artwork: r.artwork_path.filter(|p| Path::new(p).is_file()),
                genre: r.album,
                // `permalinkURL` of a local file is its file URL (Show in Finder reads it).
                permalink: Some(swiftcloud_core::local_tracks::file_url_native(&r.path)),
                local: true,
                ..Default::default()
            }
        })
        .collect();

    // The account and its profile (playlists and albums from the library).
    let me = match account {
        Some(a) => cache.account()?.map(|acc| {
            let avatar = art.path(acc.avatar_url.as_deref());
            let mut u = store.user(a).ok().flatten().map(|u| user(&mut art, &u)).unwrap_or_else(|| model::User {
                id: a,
                username: acc.username.clone(),
                ..Default::default()
            });
            u.handle = acc.handle.clone();
            u.playlists = own.iter().filter(|p| !p.is_album).map(|p| p.id).collect();
            u.albums = own.iter().filter(|p| p.is_album).map(|p| p.id).collect();
            u.likes = tracks.iter().take(50).map(|t| t.id).collect();
            users.insert(a, u);
            model::Account { username: acc.username, handle: acc.handle, avatar, user_id: Some(a) }
        }),
        None => None,
    };

    let now = swiftcloud_core::sync_store::now_secs();
    let likes_synced =
        cache.likes_synced_at()?.map(|at| format!("Synced {}", relative(now - at as i64))).unwrap_or_default();
    let genres = swiftcloud_core::catalog::TRENDING_GENRES
        .iter()
        .map(|g| model::Genre { id: g.id.to_string(), name: g.name.to_string() })
        .collect();
    let mut users: Vec<model::User> = users.into_values().collect();
    users.sort_by_key(|u| u.id);

    let mut lib = Library::empty();
    lib.account = me;
    // The switcher's accounts (`session.accounts`, most recently used first).
    lib.accounts = swiftcloud_core::session::accounts(store)
        .into_iter()
        .map(|a| model::Account {
            avatar: art.path(a.avatar_url.as_deref()),
            username: a.username,
            handle: a.handle,
            user_id: Some(a.id),
        })
        .collect();
    lib.likes_total = cache.likes_total()?;
    lib.likes_synced = likes_synced;
    lib.unavailable_count = unavailable.iter().filter(|u| u.restored_at.is_none()).count();
    lib.downloads_active = offline.iter().filter(|r| r.state.is_unfinished()).count();
    lib.playlists = own.iter().map(|p| playlist(&mut art, p)).collect();
    lib.liked_playlists = liked_sets.iter().map(|p| playlist(&mut art, p)).collect();
    lib.tracks = tracks;
    lib.catalog = catalog;
    lib.users = users;
    lib.history = history;
    lib.local_rows = crate::local_rows::load(store);
    lib.unavailable = unavailable;
    lib.downloads = model::Downloads { total_bytes, ready, active };
    lib.local_files = model::LocalFiles { folders: store.local_folders()?, tracks: local_tracks };
    lib.charts = model::Charts { genres, lists: Vec::new() };
    lib.base = base;
    // The Mac app's default volume (`Player.volume`); the last Rust run's replaces it.
    lib.volume = 0.8;
    Ok(lib.prepare())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small database written by the engine's cache: the pages read it like the app.
    #[test]
    fn reads_the_library_from_a_database() {
        use swiftcloud_core::cache::{CacheStore, CachedPlaylist, CachedTrack, CachedUser, UnavailableReason};
        let dir = std::env::temp_dir().join(format!("swiftcloud-db-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db.sqlite");
        {
            let store = CacheStore::open(&path).unwrap();
            let me = CachedUser::new(7, "Me");
            store.set_value("session.lastAccount", b"7").unwrap();
            store.set_value("session.me.7", &serde_json::to_vec(&me).unwrap()).unwrap();
            let t = |id: i64, title: &str| {
                let mut t = CachedTrack::new(id, title);
                t.user = Some(CachedUser::new(100 + id, format!("Artist {id}")));
                t.duration_ms = 1000 * id;
                t.artwork_url = Some(format!("https://i1.sndcdn.com/artworks-{id}-large.jpg"));
                t
            };
            store.upsert_tracks(&[t(1, "One"), t(2, "Two"), t(3, "Three"), t(4, "Gone")]).unwrap();
            store.set_like_order(&[2, 1, 4]).unwrap();
            let mut p = CachedPlaylist::new(50, "Mix");
            p.track_ids = vec![3, 1];
            p.track_count = 2;
            store.upsert_playlists(&[p]).unwrap();
            store.set_value("playlists.own.7", b"[50]").unwrap();
            store.note_unavailable(7, &[4], "likes", None, UnavailableReason::Removed).unwrap();
            store.record_play(3, "likes", 2_000).unwrap();
            store.record_play(3, "likes", 1_000).unwrap();
        }
        let lib = Database::open(Some(&path), false).unwrap().load().unwrap();
        assert_eq!(lib.account.as_ref().map(|a| a.username.as_str()), Some("Me"));
        let titles: Vec<&str> = lib.tracks.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["Two", "One"], "likes order, removed one hidden");
        assert_eq!((lib.likes_total, lib.unavailable.len()), (3, 1));
        assert_eq!(lib.unavailable[0].title.as_deref(), Some("Gone"));
        assert_eq!(lib.playlists[0].track_ids, [3, 1]);
        assert_eq!(lib.track(3).map(|t| t.artist.as_str()), Some("Artist 3"), "playlist tracks resolve");
        assert_eq!(lib.history, [3], "each track once, newest first");
        // Images are referred to by URL; the window asks `art` for the size it draws.
        assert_eq!(lib.track(1).and_then(|t| t.artwork.as_deref()), Some("https://i1.sndcdn.com/artworks-1-large.jpg"));
        assert_eq!(lib.me().map(|u| u.playlists.clone()), Some(vec![50]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_dates_read_like_foundations() {
        assert_eq!(relative(20), "now");
        assert_eq!(relative(5 * 60 + 9), "5 min. ago");
        assert_eq!(relative(7 * 3600), "7 hr. ago");
        assert_eq!(relative(30 * 3600), "yesterday");
        assert_eq!(relative(3 * 86_400), "3 days ago");
        assert_eq!(relative(400 * 86_400), "last year");
    }
}
