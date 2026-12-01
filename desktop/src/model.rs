//! The data the UI binds to. `LibrarySource` is the seam for the engine: today a
//! fixture (JSON exported from the app cache, or the committed fake sample); later the
//! Rust engine in engine/ (SQLite cache, network sync) implements the same trait and
//! fills the same `Library`.
//!
//! Everything past the Liked Tracks fields is optional (`serde(default)`), so the likes
//! export (desktop/tools/export-fixture.py) still loads and the other pages show their
//! empty states. Tracks, users and playlists are referenced by id from the page sections
//! (history, charts, profile tabs…), the way the cache stores them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use swiftcloud_core::playlist_parts::{self, PlaylistLike};

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Track {
    pub id: i64,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub plays: Option<i64>,
    #[serde(default)]
    pub plays_text: Option<String>,
    pub duration_ms: i64,
    /// Path relative to the fixture file.
    #[serde(default)]
    pub artwork: Option<String>,
    #[serde(default)]
    pub downloaded: bool,
    #[serde(default)]
    pub snippet: bool,
    #[serde(default)]
    pub unavailable: bool,
    /// The uploader (`users`), for artist links and profile pages.
    #[serde(default)]
    pub user_id: Option<i64>,
    #[serde(default)]
    pub genre: Option<String>,
    /// Upload date, ISO `YYYY-MM-DD`.
    #[serde(default)]
    pub created: Option<String>,
    #[serde(default)]
    pub likes: Option<i64>,
    #[serde(default)]
    pub reposts: Option<i64>,
    #[serde(default)]
    pub comments: Option<i64>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// A file from Local Files (no SoundCloud page, no like).
    #[serde(default)]
    pub local: bool,
    /// SoundCloud's waveform JSON (`wave.sndcdn.com`), fetched by the engine services.
    #[serde(default)]
    pub waveform_url: Option<String>,
    /// The track's page on soundcloud.com (Copy Link, Open on SoundCloud).
    #[serde(default)]
    pub permalink: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NowPlayingTrack {
    #[serde(flatten)]
    pub track: Track,
    #[serde(default)]
    pub waveform: Vec<f32>,
    #[serde(default = "yes")]
    pub liked: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Account {
    pub username: String,
    pub handle: String,
    #[serde(default)]
    pub avatar: Option<String>,
    /// The signed-in user's entry in `users` (Your Profile).
    #[serde(default)]
    pub user_id: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Playlist {
    /// 0 in the likes export: `FixtureSource` numbers those (negative ids).
    #[serde(default)]
    pub id: i64,
    pub title: String,
    #[serde(default)]
    pub artwork: Option<String>,
    #[serde(default)]
    pub owner: Option<i64>,
    #[serde(default)]
    pub track_ids: Vec<i64>,
    /// SoundCloud's count; larger than `track_ids` when tracks were removed or the
    /// playlist wasn't fully hydrated.
    #[serde(default)]
    pub track_count: Option<usize>,
    #[serde(default)]
    pub album: bool,
    #[serde(default = "yes")]
    pub public: bool,
    #[serde(default)]
    pub likes: Option<i64>,
    #[serde(default)]
    pub description: Option<String>,
    /// System playlist ("Mixed for you"…): no owner shown, kind "Mix".
    #[serde(default)]
    pub system: bool,
    /// `soundcloud:playlists:<id>` / `soundcloud:system-playlists:…` (the engine's lookup
    /// key; system playlists have no numeric id).
    #[serde(default)]
    pub urn: Option<String>,
    /// The playlist's page on soundcloud.com (Copy Link, Open on SoundCloud).
    #[serde(default)]
    pub permalink: Option<String>,
}

impl Track {
    /// The player's queue row (the shuffle keeps uploaders apart; unknown ones by id).
    pub fn queue_item(&self) -> crate::playback::QueueItem {
        crate::playback::QueueItem {
            id: self.id,
            duration: self.duration_ms as f64 / 1000.0,
            artist: self.user_id.unwrap_or(self.id),
            local: self.local,
        }
    }
}

impl Playlist {
    pub fn count(&self) -> usize {
        self.track_count.unwrap_or(0).max(self.track_ids.len())
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct User {
    pub id: i64,
    pub username: String,
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub full_name: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub followers: Option<i64>,
    #[serde(default)]
    pub followings: Option<i64>,
    #[serde(default)]
    pub track_count: Option<i64>,
    /// Playlists and albums the profile has (which tab opens first for a listener).
    #[serde(default)]
    pub playlist_count: Option<i64>,
    #[serde(default)]
    pub avatar: Option<String>,
    /// The profile banner's image URL (`visuals`); the page then uses the banner header.
    #[serde(default)]
    pub banner: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// Profile tabs: track ids (popular, tracks, reposts, likes) and playlist ids.
    #[serde(default)]
    pub popular: Vec<i64>,
    #[serde(default)]
    pub tracks: Vec<i64>,
    #[serde(default)]
    pub reposts: Vec<i64>,
    #[serde(default)]
    pub likes: Vec<i64>,
    #[serde(default)]
    pub playlists: Vec<i64>,
    #[serde(default)]
    pub albums: Vec<i64>,
    /// "Fans Also Like".
    #[serde(default)]
    pub related: Vec<i64>,
    /// The profile on soundcloud.com (Copy Link, Open on SoundCloud).
    #[serde(default)]
    pub permalink: Option<String>,
}

/// A liked or playlisted track SoundCloud stopped serving (UnavailableView).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Unavailable {
    pub track_id: i64,
    /// Saved details; None when it was removed before the app ever saw it.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub artwork: Option<String>,
    /// What the cache saved of it, for playing the download: length and waveform.
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub waveform_url: Option<String>,
    /// When its status last changed (Unix seconds): noticed gone, or back.
    #[serde(default)]
    pub updated: i64,
    /// When it was noticed back on SoundCloud.
    #[serde(default)]
    pub restored_at: Option<String>,
    /// The playlist it dropped out of; None = Liked Tracks.
    #[serde(default)]
    pub playlist: Option<i64>,
    #[serde(default)]
    pub playlist_title: Option<String>,
    /// "removed" (deleted / private / taken down) or "blocked".
    #[serde(default)]
    pub reason: String,
    /// ISO `YYYY-MM-DD`.
    pub first_seen: String,
    #[serde(default)]
    pub downloaded: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DownloadStatus {
    pub track_id: i64,
    /// queued | downloading | paused | failed
    pub state: String,
    #[serde(default)]
    pub progress: f32,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub eta_s: Option<f64>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Downloads {
    #[serde(default)]
    pub total_bytes: u64,
    /// Downloaded track ids; empty = the tracks marked `downloaded`.
    #[serde(default)]
    pub ready: Vec<i64>,
    #[serde(default)]
    pub active: Vec<DownloadStatus>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct LocalFiles {
    #[serde(default)]
    pub folders: Vec<String>,
    #[serde(default)]
    pub tracks: Vec<Track>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Selection {
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub playlists: Vec<i64>,
    #[serde(default)]
    pub users: Vec<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Home {
    #[serde(default)]
    pub selections: Vec<Selection>,
    #[serde(default)]
    pub trending: Vec<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FeedEntry {
    pub actor: i64,
    /// track | track_repost | playlist | playlist_repost
    pub kind: String,
    #[serde(default)]
    pub track: Option<i64>,
    #[serde(default)]
    pub playlist: Option<i64>,
    #[serde(default)]
    pub caption: Option<String>,
    /// "2 hr. ago" (Theme.relative output).
    #[serde(default)]
    pub ago: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Genre {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ChartList {
    /// trending | buzzing
    pub kind: String,
    pub genre: String,
    pub tracks: Vec<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Charts {
    #[serde(default)]
    pub genres: Vec<Genre>,
    #[serde(default)]
    pub lists: Vec<ChartList>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Comment {
    pub id: i64,
    pub track_id: i64,
    pub user_id: i64,
    pub body: String,
    #[serde(default)]
    pub at_ms: Option<i64>,
    #[serde(default)]
    pub ago: String,
    #[serde(default)]
    pub parent: Option<i64>,
    #[serde(default)]
    pub likes: i64,
    /// The signed-in account likes it (the heart is filled).
    #[serde(default)]
    pub liked_by_me: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Library {
    #[serde(default)]
    pub account: Option<Account>,
    pub likes_total: usize,
    #[serde(default)]
    pub likes_synced: String,
    #[serde(default)]
    pub unavailable_count: usize,
    #[serde(default)]
    pub downloads_active: usize,
    /// Your playlists and albums (the sidebar lists the playlists).
    #[serde(default)]
    pub playlists: Vec<Playlist>,
    /// The liked tracks, in library order.
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub now_playing: Option<NowPlayingTrack>,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub repeat: String,
    #[serde(default)]
    pub muted: bool,
    #[serde(default = "full")]
    pub volume: f32,

    /// Tracks referenced by the other sections that aren't liked.
    #[serde(default)]
    pub catalog: Vec<Track>,
    /// Playlists you liked (library) and others referenced by id.
    #[serde(default)]
    pub liked_playlists: Vec<Playlist>,
    #[serde(default)]
    pub catalog_playlists: Vec<Playlist>,
    #[serde(default)]
    pub users: Vec<User>,
    #[serde(default)]
    pub following: Vec<i64>,
    /// Recently played track ids, newest first.
    #[serde(default)]
    pub history: Vec<i64>,
    #[serde(default)]
    pub unavailable: Vec<Unavailable>,
    /// Local files in playlists (`local_rows.rs`).
    #[serde(skip)]
    pub local_rows: crate::local_rows::Rows,
    #[serde(default)]
    pub downloads: Downloads,
    #[serde(default)]
    pub local_files: LocalFiles,
    #[serde(default)]
    pub home: Home,
    #[serde(default)]
    pub feed: Vec<FeedEntry>,
    #[serde(default)]
    pub charts: Charts,
    #[serde(default)]
    pub recent_searches: Vec<String>,
    #[serde(default)]
    pub comments: Vec<Comment>,
    /// Remembered accounts (Account center).
    #[serde(default)]
    pub accounts: Vec<Account>,
    /// Equalizer: built-in preset name (eq.rs `built_in_named`) and on/off.
    #[serde(default)]
    pub eq_preset: Option<String>,
    #[serde(default)]
    pub eq_enabled: bool,

    /// Search and Charts come from the engine (`services.rs`), not from this data.
    #[serde(skip)]
    pub remote: bool,
    /// The engine's search results by query.
    #[serde(skip)]
    pub remote_search: HashMap<String, SearchResults>,

    /// Directory artwork paths are relative to.
    #[serde(skip)]
    pub base: PathBuf,
    #[serde(skip)]
    index: Index,
}

/// id → position lookups, built once after loading.
#[derive(Debug, Clone, Default)]
struct Index {
    tracks: HashMap<i64, (Bucket, usize)>,
    users: HashMap<i64, usize>,
    playlists: HashMap<i64, (Bucket, usize)>,
}

#[derive(Debug, Clone, Copy)]
enum Bucket {
    Likes,
    Catalog,
    Local,
    Own,
    Liked,
    Other,
}

fn full() -> f32 {
    1.0
}

impl Library {
    /// Numbers id-less playlists, folds 500+ playlists' parts into their main and builds
    /// the id index. Every source calls this once.
    pub fn prepare(mut self) -> Self {
        let mut next = -1;
        for p in self.playlists.iter_mut().chain(&mut self.liked_playlists).chain(&mut self.catalog_playlists) {
            if p.id == 0 {
                p.id = next;
                next -= 1;
            }
        }
        merge_parts(&mut self.playlists);
        merge_parts(&mut self.catalog_playlists);
        let mut ix = Index::default();
        for (b, list) in
            [(Bucket::Likes, &self.tracks), (Bucket::Catalog, &self.catalog), (Bucket::Local, &self.local_files.tracks)]
        {
            for (i, t) in list.iter().enumerate() {
                ix.tracks.entry(t.id).or_insert((b, i));
            }
        }
        if let Some(np) = &self.now_playing {
            if let std::collections::hash_map::Entry::Vacant(slot) = ix.tracks.entry(np.track.id) {
                self.catalog.push(np.track.clone());
                slot.insert((Bucket::Catalog, self.catalog.len() - 1));
            }
        }
        for (i, u) in self.users.iter().enumerate() {
            ix.users.insert(u.id, i);
        }
        for (b, list) in [
            (Bucket::Own, &self.playlists),
            (Bucket::Liked, &self.liked_playlists),
            (Bucket::Other, &self.catalog_playlists),
        ] {
            for (i, p) in list.iter().enumerate() {
                ix.playlists.entry(p.id).or_insert((b, i));
            }
        }
        self.index = ix;
        self
    }

    pub fn track(&self, id: i64) -> Option<&Track> {
        let &(b, i) = self.index.tracks.get(&id)?;
        match b {
            Bucket::Likes => self.tracks.get(i),
            Bucket::Local => self.local_files.tracks.get(i),
            _ => self.catalog.get(i),
        }
    }

    /// Tracks for ids, skipping unknown ones (removed or never cached).
    pub fn tracks_for(&self, ids: &[i64]) -> Vec<Track> {
        ids.iter().filter_map(|id| self.track(*id).cloned()).collect()
    }

    /// A playlist's tracks: SoundCloud's, then the local files put in it here.
    pub fn playlist_tracks(&self, p: &Playlist) -> Vec<Track> {
        let mut v = self.tracks_for(&p.track_ids);
        v.extend(self.local_rows.get(&p.id).map(|ids| self.tracks_for(ids)).unwrap_or_default());
        v
    }

    pub fn user_mut(&mut self, id: i64) -> Option<&mut User> {
        self.users.get_mut(*self.index.users.get(&id)?)
    }

    pub fn user(&self, id: i64) -> Option<&User> {
        self.users.get(*self.index.users.get(&id)?)
    }

    pub fn playlist(&self, id: i64) -> Option<&Playlist> {
        let &(b, i) = self.index.playlists.get(&id)?;
        match b {
            Bucket::Own => self.playlists.get(i),
            Bucket::Liked => self.liked_playlists.get(i),
            _ => self.catalog_playlists.get(i),
        }
    }

    /// Yours: not a system mix and not someone else's. A playlist that names no owner is
    /// yours only when your library lists it (a search or feed row can leave it out).
    pub fn owns(&self, p: &Playlist) -> bool {
        let me = self.account.as_ref().and_then(|a| a.user_id);
        !p.system && if p.owner.is_some() { p.owner == me } else { self.in_own_library(p.id) }
    }

    /// Yours to delete as a whole. A continuation part of a long playlist (it can turn up in
    /// a search) is deleted through its main playlist, which lists the part's tracks.
    pub fn can_delete(&self, p: &Playlist) -> bool {
        use swiftcloud_core::playlist_parts::{is_part_title, main_id_from_description};
        let part = is_part_title(&p.title) || main_id_from_description(p.description.as_deref()).is_some();
        self.owns(p) && (!part || self.in_own_library(p.id))
    }

    fn in_own_library(&self, id: i64) -> bool {
        self.playlists.iter().any(|p| p.id == id)
    }

    pub fn playlists_for(&self, ids: &[i64]) -> Vec<&Playlist> {
        ids.iter().filter_map(|id| self.playlist(*id)).collect()
    }

    pub fn me(&self) -> Option<&User> {
        self.user(self.account.as_ref()?.user_id?)
    }

    /// Every known track: likes, then the catalog, then local files.
    pub fn all_tracks(&self) -> impl Iterator<Item = &Track> {
        self.tracks.iter().chain(&self.catalog).chain(&self.local_files.tracks)
    }

    pub fn downloaded_ids(&self) -> Vec<i64> {
        if !self.downloads.ready.is_empty() {
            return self.downloads.ready.clone();
        }
        self.all_tracks().filter(|t| t.downloaded).map(|t| t.id).collect()
    }

    /// Charts: the fixture's list for kind + genre, else every known track of the genre
    /// (trending: most played first; buzzing: newest first), top 50.
    pub fn chart(&self, kind: &str, genre: &str) -> Vec<Track> {
        if let Some(l) = self.charts.lists.iter().find(|l| l.kind == kind && l.genre == genre) {
            return self.tracks_for(&l.tracks);
        }
        if self.remote {
            return Vec::new(); // not fetched yet
        }
        let name = self.charts.genres.iter().find(|g| g.id == genre).map(|g| g.name.to_lowercase());
        let mut out: Vec<Track> = self
            .tracks
            .iter()
            .chain(&self.catalog)
            .filter(|t| !t.unavailable)
            .filter(|t| match (&name, &t.genre) {
                _ if genre == "all-music" || genre.is_empty() => true,
                (Some(n), Some(g)) => g.to_lowercase() == *n,
                _ => false,
            })
            .cloned()
            .collect();
        if kind == "buzzing" {
            out.sort_by(|a, b| b.created.cmp(&a.created));
        } else {
            out.sort_by_key(|t| std::cmp::Reverse(t.plays.unwrap_or(0)));
        }
        out.truncate(50);
        out
    }

    /// Search the fixture: every word of the query must appear in the title, artist,
    /// genre or tags (TextQuery), or in a user's name / a playlist's title.
    pub fn search(&self, query: &str) -> SearchResults {
        if self.remote {
            // The engine's results; "From Your Library" is always the local match.
            let library = self.search_local(query).library;
            let found = self.remote_search.get(query).cloned().unwrap_or_default();
            return SearchResults { library, ..found };
        }
        self.search_local(query)
    }

    fn search_local(&self, query: &str) -> SearchResults {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let hit = |fields: &[&str]| {
            !words.is_empty() && {
                let hay = fields.join(" ").to_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            }
        };
        let mut seen = std::collections::HashSet::new();
        let tracks = self
            .tracks
            .iter()
            .chain(&self.catalog)
            .filter(|t| {
                let tags = t.tags.join(" ");
                hit(&[&t.title, &t.artist, t.genre.as_deref().unwrap_or(""), &tags])
            })
            .filter(|t| seen.insert(t.id))
            .cloned()
            .collect();
        let users = self
            .users
            .iter()
            .filter(|u| hit(&[&u.username, u.full_name.as_deref().unwrap_or(""), &u.handle]))
            .cloned()
            .collect();
        let playlists = self
            .playlists
            .iter()
            .chain(&self.liked_playlists)
            .chain(&self.catalog_playlists)
            .filter(|p| p.public && hit(&[&p.title]))
            .cloned()
            .collect();
        let library = self
            .tracks
            .iter()
            .filter(|t| {
                let tags = t.tags.join(" ");
                hit(&[&t.title, &t.artist, t.genre.as_deref().unwrap_or(""), &tags])
            })
            .cloned()
            .collect();
        SearchResults { tracks, users, playlists, library }
    }

    /// Nothing at all (sources fill in what they have, then `prepare`).
    pub fn empty() -> Library {
        Library {
            account: None,
            likes_total: 0,
            likes_synced: String::new(),
            unavailable_count: 0,
            downloads_active: 0,
            playlists: vec![],
            tracks: vec![],
            now_playing: None,
            shuffle: false,
            repeat: String::new(),
            muted: false,
            volume: 1.0,
            catalog: vec![],
            liked_playlists: vec![],
            catalog_playlists: vec![],
            users: vec![],
            following: vec![],
            history: vec![],
            local_rows: Default::default(),
            unavailable: vec![],
            downloads: Downloads::default(),
            local_files: LocalFiles::default(),
            home: Home::default(),
            feed: vec![],
            charts: Charts::default(),
            recent_searches: vec![],
            comments: vec![],
            accounts: vec![],
            eq_preset: None,
            eq_enabled: false,
            remote: false,
            remote_search: HashMap::new(),
            base: PathBuf::new(),
            index: Index::default(),
        }
    }

    /// Tracks, users and playlists fetched from the engine: newer copies replace the
    /// catalog's (liked tracks keep their rows), and the index learns the new ids.
    pub fn absorb(&mut self, tracks: &[Track], users: &[User], playlists: &[Playlist]) {
        for t in tracks {
            match self.index.tracks.get(&t.id) {
                Some(&(Bucket::Catalog, i)) => self.catalog[i] = t.clone(),
                Some(_) => {}
                None => {
                    self.catalog.push(t.clone());
                    self.index.tracks.insert(t.id, (Bucket::Catalog, self.catalog.len() - 1));
                }
            }
        }
        for u in users {
            if !self.index.users.contains_key(&u.id) {
                self.users.push(u.clone());
                self.index.users.insert(u.id, self.users.len() - 1);
            }
        }
        for p in playlists {
            if !self.index.playlists.contains_key(&p.id) {
                self.catalog_playlists.push(p.clone());
                self.index.playlists.insert(p.id, (Bucket::Other, self.catalog_playlists.len() - 1));
            }
        }
    }

    /// A track fetched again (a track page): the new details replace the held copy's,
    /// wherever it is held; one it didn't know is added. What only this side knows (a
    /// download) and a cover the new copy lacks stay.
    pub fn refresh_track(&mut self, t: &Track) {
        let Some(&(bucket, i)) = self.index.tracks.get(&t.id) else {
            return self.absorb(std::slice::from_ref(t), &[], &[]);
        };
        let slot = match bucket {
            Bucket::Likes => self.tracks.get_mut(i),
            Bucket::Local => None,
            _ => self.catalog.get_mut(i),
        };
        if let Some(slot) = slot {
            let (downloaded, artwork) = (slot.downloaded, slot.artwork.take());
            *slot = Track { downloaded, artwork: t.artwork.clone().or(artwork), ..t.clone() };
        }
    }

    /// A user fetched from the engine (a profile): the new details replace the held copy's
    /// (the profile tabs' ids stay where they are); one it didn't know is added. A banner
    /// or avatar the new copy lacks stays: a profile never loses its banner mid-view.
    pub fn refresh_user(&mut self, u: &User) {
        match self.index.users.get(&u.id) {
            Some(&i) => {
                let old = &mut self.users[i];
                let (banner, avatar) = (old.banner.take(), old.avatar.take());
                *old = User {
                    banner: u.banner.clone().or(banner),
                    avatar: u.avatar.clone().or(avatar),
                    popular: std::mem::take(&mut old.popular),
                    tracks: std::mem::take(&mut old.tracks),
                    reposts: std::mem::take(&mut old.reposts),
                    likes: std::mem::take(&mut old.likes),
                    playlists: std::mem::take(&mut old.playlists),
                    albums: std::mem::take(&mut old.albums),
                    related: std::mem::take(&mut old.related),
                    ..u.clone()
                };
            }
            None => self.absorb(&[], std::slice::from_ref(u), &[]),
        }
    }

    /// A user seen embedded in other data (a tab's tracks, a track page): what it says
    /// updates the held copy, but what it leaves out stays. Embedded users carry no banner,
    /// bio or counts, and replacing the profile with one made the page fall back from the
    /// banner header to the plain one the moment a tab's first page landed.
    pub fn merge_user(&mut self, u: &User) {
        let Some(&i) = self.index.users.get(&u.id) else {
            return self.absorb(&[], std::slice::from_ref(u), &[]);
        };
        let old = &mut self.users[i];
        if !u.username.is_empty() {
            old.username = u.username.clone();
        }
        if !u.handle.is_empty() {
            old.handle = u.handle.clone();
        }
        old.verified = u.verified;
        old.full_name = u.full_name.clone().or(old.full_name.take());
        old.location = u.location.clone().or(old.location.take());
        old.followers = u.followers.or(old.followers);
        old.followings = u.followings.or(old.followings);
        old.track_count = u.track_count.or(old.track_count);
        old.playlist_count = u.playlist_count.or(old.playlist_count);
        old.avatar = u.avatar.clone().or(old.avatar.take());
        old.banner = u.banner.clone().or(old.banner.take());
        old.description = u.description.clone().or(old.description.take());
        old.permalink = u.permalink.clone().or(old.permalink.take());
    }

    /// The users a replaced library (a sync's) has to take over from the one it replaces:
    /// unknown ones are added, and a known one only gains what the new copy lacks (the
    /// database may hold the user as an embedded stub: no banner, bio or counts, while the
    /// window holds the full profile).
    pub fn carry_users(&mut self, held: &[User]) {
        for h in held {
            let Some(&i) = self.index.users.get(&h.id) else {
                self.absorb(&[], std::slice::from_ref(h), &[]);
                continue;
            };
            let u = &mut self.users[i];
            u.full_name = u.full_name.take().or_else(|| h.full_name.clone());
            u.location = u.location.take().or_else(|| h.location.clone());
            u.followers = u.followers.or(h.followers);
            u.followings = u.followings.or(h.followings);
            u.track_count = u.track_count.or(h.track_count);
            u.playlist_count = u.playlist_count.or(h.playlist_count);
            u.avatar = u.avatar.take().or_else(|| h.avatar.clone());
            u.banner = u.banner.take().or_else(|| h.banner.clone());
            u.description = u.description.take().or_else(|| h.description.clone());
            u.permalink = u.permalink.take().or_else(|| h.permalink.clone());
        }
    }

    /// A playlist fetched in full (every track hydrated, long ones merged with their
    /// parts): the ids and counts replace the partial copy's, wherever it is held.
    pub fn refresh_playlist(&mut self, p: &Playlist) {
        let Some(&(bucket, i)) = self.index.playlists.get(&p.id) else {
            return self.absorb(&[], &[], std::slice::from_ref(p));
        };
        let slot = match bucket {
            Bucket::Own => self.playlists.get_mut(i),
            Bucket::Liked => self.liked_playlists.get_mut(i),
            _ => self.catalog_playlists.get_mut(i),
        };
        if let Some(slot) = slot {
            slot.track_ids = p.track_ids.clone();
            slot.track_count = p.track_count;
            slot.artwork = p.artwork.clone().or(slot.artwork.take());
            slot.likes = p.likes.or(slot.likes);
            slot.description = p.description.clone().or(slot.description.take());
            slot.urn = p.urn.clone().or(slot.urn.take());
        }
    }

    /// Threads the comments of `track` in the order they are held (the server's
    /// `threaded=1` order): a comment at the position of the root before it is its
    /// reply (CommentThread.group).
    pub fn thread_comments(&mut self, track: i64) {
        let mut root: Option<(i64, Option<i64>)> = None;
        for c in self.comments.iter_mut().filter(|c| c.track_id == track) {
            match root {
                Some((id, at)) if c.at_ms.is_some() && c.at_ms == at => c.parent = Some(id),
                _ => {
                    c.parent = None;
                    root = Some((c.id, c.at_ms));
                }
            }
        }
    }

    /// Only the account (pages show their empty states): `--state empty`.
    pub fn emptied(&self) -> Library {
        Library {
            account: self.account.clone(),
            muted: self.muted,
            volume: self.volume,
            users: self
                .me()
                .cloned()
                .map(|u| User {
                    popular: vec![],
                    tracks: vec![],
                    reposts: vec![],
                    likes: vec![],
                    playlists: vec![],
                    albums: vec![],
                    related: vec![],
                    ..u
                })
                .into_iter()
                .collect(),
            charts: Charts { genres: self.charts.genres.clone(), lists: vec![] },
            accounts: self.accounts.clone(),
            base: self.base.clone(),
            ..Library::empty()
        }
        .prepare()
    }
}

#[derive(Debug, Clone, Default)]
pub struct SearchResults {
    pub tracks: Vec<Track>,
    pub users: Vec<User>,
    pub playlists: Vec<Playlist>,
    /// Liked tracks that match ("From Your Library").
    pub library: Vec<Track>,
}

impl PlaylistLike for Playlist {
    fn id(&self) -> i64 {
        self.id
    }
    fn title(&self) -> &str {
        &self.title
    }
    fn owner_id(&self) -> Option<i64> {
        self.owner
    }
    fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }
    fn track_ids(&self) -> &[i64] {
        &self.track_ids
    }
    fn track_count(&self) -> i64 {
        self.count() as i64
    }
}

/// SoundCloud playlists hold 500 tracks; longer ones continue in hidden
/// "(k of n - UBC)" parts. Each part's tracks are appended to its main in part order
/// and the parts are dropped, so a 742-track playlist is one entry. The rules (which
/// main a part belongs to: its description marker, else title and owner) are the
/// engine's `playlist_parts`, as in the app.
pub fn merge_parts(playlists: &mut Vec<Playlist>) {
    let groups: Vec<(i64, Vec<Playlist>)> = playlist_parts::group(playlists)
        .into_iter()
        .map(|(main, parts)| (main, parts.into_iter().cloned().collect()))
        .collect();
    let hidden: HashSet<i64> = groups.iter().flat_map(|(_, parts)| parts.iter().map(|p| p.id)).collect();
    for (main_id, parts) in &groups {
        let Some(main) = playlists.iter_mut().find(|p| p.id == *main_id) else { continue };
        let refs: Vec<&Playlist> = parts.iter().collect();
        let count = playlist_parts::merged_track_count(&*main, &refs);
        main.track_ids = playlist_parts::merged_track_ids(&*main, &refs);
        main.track_count = usize::try_from(count).ok();
    }
    // An orphaned part (its main was deleted) stays visible under its own title.
    playlists.retain(|p| !hidden.contains(&p.id));
}

pub trait LibrarySource {
    fn load(&self) -> Result<Library, String>;
}

pub struct FixtureSource {
    pub path: PathBuf,
}

impl LibrarySource for FixtureSource {
    fn load(&self) -> Result<Library, String> {
        let text = std::fs::read_to_string(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        let mut lib: Library = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", self.path.display()))?;
        lib.base = self.path.parent().unwrap_or(Path::new(".")).to_path_buf();
        Ok(lib.prepare())
    }
}

/// The committed fake sample, compiled in: an installed build has no repo to read it
/// from, and it has no artwork files to resolve.
pub struct EmbeddedSample;

impl LibrarySource for EmbeddedSample {
    fn load(&self) -> Result<Library, String> {
        let lib: Library = serde_json::from_str(include_str!("../fixtures/sample.json"))
            .map_err(|e| format!("embedded sample: {e}"))?;
        Ok(lib.prepare())
    }
}

// ---------------------------------------------------------------- formatting (Theme.swift)

/// m:ss, or h:mm:ss.
pub fn time(ms: i64) -> String {
    let total = ms.max(0) / 1000;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// The waveform's hover bubble: the time at `fraction` (0…1, clamped) of a track
/// `duration_ms` long, `Theme.time(seconds: fraction * duration)`.
pub fn time_at(fraction: f32, duration_ms: i64) -> String {
    let fraction = f64::from(fraction).clamp(0.0, 1.0);
    time((fraction * duration_ms.max(0) as f64) as i64)
}

/// "1 hr 12 min" / "38 min" (Theme.longDuration).
pub fn long_duration(ms: i64) -> String {
    let minutes = ms / 60_000;
    if minutes >= 60 {
        format!("{} hr {} min", minutes / 60, minutes % 60)
    } else {
        format!("{} min", minutes.max(1))
    }
}

/// 3,732
pub fn grouped(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Compact count: 999, 12.3K, 1.2M (Theme.count).
pub fn compact(n: i64) -> String {
    if n < 1000 {
        return n.to_string();
    }
    for (div, suffix) in [(1_000_000_000f64, "B"), (1_000_000f64, "M"), (1_000f64, "K")] {
        let v = n as f64 / div;
        if v >= 1.0 {
            let r = (v * 10.0).round() / 10.0;
            if r >= 1000.0 && suffix != "B" {
                continue;
            }
            let s = format!("{r:.1}");
            return s.trim_end_matches(".0").to_string() + suffix;
        }
    }
    n.to_string()
}

pub fn plural(n: usize, one: &str) -> String {
    format!("{} {}", grouped(n), if n == 1 { one.to_string() } else { format!("{one}s") })
}

/// ByteCountFormatter (.file): 1,000-based, "12.4 MB".
pub fn bytes(n: u64) -> String {
    if n < 1000 {
        return format!("{n} bytes");
    }
    let mut v = n as f64;
    for unit in ["KB", "MB", "GB", "TB"] {
        v /= 1000.0;
        if v < 1000.0 || unit == "TB" {
            return if v < 10.0 && unit != "KB" { format!("{v:.1} {unit}") } else { format!("{v:.0} {unit}") };
        }
    }
    unreachable!()
}

/// `2026-03-14` → "Mar 14, 2026" (date: .abbreviated); other text passes through.
pub fn short_date(iso: &str) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let parts: Vec<&str> = iso.splitn(3, '-').collect();
    match parts[..] {
        [y, m, d] => match (m.parse::<usize>(), d.get(..2).unwrap_or(d).parse::<u32>()) {
            (Ok(m @ 1..=12), Ok(d)) => format!("{} {d}, {y}", MONTHS[m - 1]),
            _ => iso.to_string(),
        },
        _ => iso.to_string(),
    }
}

/// WaveformScrubber.amplitude: the peak of each bar's sample bucket (min 0.05), or the
/// placeholder ripple while there are no samples.
pub fn peaks(samples: &[f32], count: usize) -> Vec<f32> {
    let count = count.max(1);
    if samples.is_empty() {
        return (0..count).map(|i| 0.18 + 0.12 * (0.5 + 0.5 * (i as f32 * 0.45).sin())).collect();
    }
    let n = samples.len();
    (0..count)
        .map(|i| {
            let lo = i * n / count;
            let hi = ((i + 1) * n / count).max(lo + 1).min(n);
            samples[lo..hi].iter().copied().fold(0.0f32, f32::max).max(0.05)
        })
        .collect()
}

/// A stand-in waveform for tracks the fixture has no samples for: deterministic per id,
/// shaped like music (quiet intro, louder body, fade-out).
pub fn synthetic_waveform(id: i64, count: usize) -> Vec<f32> {
    let mut x = (id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..count)
        .map(|i| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let t = i as f32 / count.max(1) as f32;
            let envelope = (t * 8.0).min(1.0) * ((1.0 - t) * 10.0).min(1.0);
            let noise = (x % 1000) as f32 / 1000.0;
            (0.25 + 0.55 * envelope * (0.55 + 0.45 * noise)).min(1.0)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_time_is_the_time_under_the_pointer() {
        // 4:25 long: the pointer at the start, a quarter, the end, and past both ends.
        assert_eq!(time_at(0.0, 265_404), "0:00");
        assert_eq!(time_at(0.25, 265_404), "1:06");
        assert_eq!(time_at(1.0, 265_404), "4:25");
        assert_eq!(time_at(-0.2, 265_404), "0:00");
        assert_eq!(time_at(1.7, 265_404), "4:25");
        // Seconds round down (Int(seconds.rounded(.down))), hours appear from 1:00:00.
        assert_eq!(time_at(0.999, 60_000), "0:59");
        assert_eq!(time_at(0.5, 7_300_000), "1:00:50");
        // No length yet, or a pointer value that isn't a number.
        assert_eq!(time_at(0.5, 0), "0:00");
        assert_eq!(time_at(f32::NAN, 265_404), "0:00");
    }

    #[test]
    fn formats() {
        assert_eq!(time(265_404), "4:25");
        assert_eq!(time(3_725_000), "1:02:05");
        assert_eq!(grouped(3732), "3,732");
        assert_eq!(compact(37_390_010), "37.4M");
        assert_eq!(compact(352_500), "352.5K");
        assert_eq!(compact(5_300), "5.3K");
        assert_eq!(compact(999), "999");
        assert_eq!(peaks(&[0.1, 0.9, 0.2, 0.4], 2), vec![0.9, 0.4]);
        assert_eq!(long_duration(4_320_000), "1 hr 12 min");
        assert_eq!(long_duration(20_000), "1 min");
        assert_eq!(bytes(12_400_000), "12 MB");
        assert_eq!(bytes(1_450_000_000), "1.4 GB");
        assert_eq!(short_date("2026-03-14"), "Mar 14, 2026");
        assert_eq!(short_date("yesterday"), "yesterday");
    }

    #[test]
    fn comments_thread_by_position_per_track() {
        let c = |id, track_id, at_ms| Comment { id, track_id, at_ms, ..Default::default() };
        let mut lib = Library::empty();
        // Track 7: a root, two replies at its position, another root, an unpinned one that
        // never joins a thread; track 8 interleaved and independent.
        lib.comments = vec![
            c(1, 7, Some(500)),
            c(10, 8, Some(500)),
            c(2, 7, Some(500)),
            c(3, 7, Some(500)),
            c(4, 7, Some(900)),
            c(5, 7, None),
            c(6, 7, None),
        ];
        lib.thread_comments(7);
        let parents: Vec<Option<i64>> = lib.comments.iter().map(|c| c.parent).collect();
        assert_eq!(parents, [None, None, Some(1), Some(1), None, None, None]);
        // A later page whose first comment shares a position with a root that isn't the
        // one just before it starts its own thread (threads are contiguous).
        lib.comments.push(c(7, 7, Some(900)));
        lib.comments.push(c(8, 7, Some(900)));
        lib.thread_comments(7);
        let tail: Vec<Option<i64>> = lib.comments.iter().rev().take(2).map(|c| c.parent).collect();
        assert_eq!(tail, [Some(7), None]);
    }

    #[test]
    fn long_playlists_show_as_one() {
        let p = |id, title: &str, ids: Vec<i64>, count| Playlist {
            id,
            title: title.into(),
            owner: Some(1),
            track_ids: ids,
            track_count: Some(count),
            ..Default::default()
        };
        let mut v = vec![
            p(1, "Archive", vec![1, 2], 500),
            p(3, "Archive (3 of 3 - UBC)", vec![5], 12),
            p(2, "Archive (2 of 3 - UBC)", vec![3, 4], 500),
            p(4, "Other", vec![9], 1),
            p(5, "Gone (2 of 2 - UBC)", vec![7], 3),
        ];
        merge_parts(&mut v);
        let titles: Vec<&str> = v.iter().map(|p| p.title.as_str()).collect();
        assert_eq!(titles, ["Archive", "Other", "Gone (2 of 2 - UBC)"]);
        assert_eq!(v[0].track_ids, [1, 2, 3, 4, 5], "parts appended in order");
        assert_eq!(v[0].count(), 1012);
    }

    /// Engine mode: Search and Charts show only what the engine fetched, and fetched
    /// rows resolve by id without disturbing liked ones.
    #[test]
    fn remote_pages_use_fetched_results() {
        let t = |id, title: &str| Track { id, title: title.into(), artist: "A".into(), ..Default::default() };
        let mut lib = Library::empty();
        lib.tracks = vec![t(1, "night liked")];
        lib.charts.genres = vec![Genre { id: "all-genres".into(), name: "All".into() }];
        let mut lib = lib.prepare();
        lib.remote = true;
        assert!(lib.chart("trending", "all-genres").is_empty(), "no local fallback");
        let r = lib.search("night");
        assert!(r.tracks.is_empty() && r.library.len() == 1, "library matches stay local");
        lib.absorb(&[t(1, "changed"), t(2, "night found")], &[], &[]);
        assert_eq!(lib.track(1).unwrap().title, "night liked", "liked rows keep theirs");
        lib.remote_search
            .insert("night".into(), SearchResults { tracks: vec![t(2, "night found")], ..Default::default() });
        lib.charts.lists.push(ChartList { kind: "trending".into(), genre: "all-genres".into(), tracks: vec![2] });
        assert_eq!(lib.search("night").tracks.len(), 1);
        assert_eq!(lib.chart("trending", "all-genres")[0].title, "night found");
    }

    #[test]
    fn sample_fixture_resolves() {
        let lib = EmbeddedSample.load().unwrap();
        // Every id a page references resolves (fake data stays consistent).
        let me = lib.me().expect("account user");
        for id in lib.history.iter().chain(&lib.home.trending).chain(&me.popular) {
            assert!(lib.track(*id).is_some(), "track {id}");
        }
        for p in lib.playlists.iter().chain(&lib.liked_playlists).chain(&lib.catalog_playlists) {
            for id in &p.track_ids {
                assert!(lib.track(*id).is_some(), "playlist {} track {id}", p.title);
            }
        }
        for u in &lib.users {
            for id in u.related.iter() {
                assert!(lib.user(*id).is_some(), "user {id}");
            }
            for id in u.playlists.iter().chain(&u.albums) {
                assert!(lib.playlist(*id).is_some(), "playlist {id}");
            }
        }
        for f in &lib.feed {
            assert!(lib.user(f.actor).is_some());
        }
        assert!(lib.playlists.iter().all(|p| !playlist_parts::is_part_title(&p.title)), "parts are hidden");
        assert!(lib.playlists.iter().any(|p| p.count() > 500), "a 500+ playlist");
        let r = lib.search("night");
        assert!(!r.tracks.is_empty());
        assert!(!lib.chart("trending", "all-music").is_empty());
    }

    /// A track page refetches a track: the held copy takes the new details, keeps its
    /// download mark and a cover the new copy lacks; an unknown track is added.
    #[test]
    fn a_refetched_track_replaces_the_held_copy() {
        let mut lib = Library::empty();
        lib.catalog = vec![Track {
            id: 5,
            title: "Old".into(),
            plays: Some(1),
            downloaded: true,
            artwork: Some("https://x/a.jpg".into()),
            ..Default::default()
        }];
        let mut lib = lib.prepare();
        lib.refresh_track(&Track { id: 5, title: "New".into(), plays: Some(9), ..Default::default() });
        let t = lib.track(5).unwrap();
        assert_eq!((t.title.as_str(), t.plays, t.downloaded), ("New", Some(9), true));
        assert_eq!(t.artwork.as_deref(), Some("https://x/a.jpg"));
        lib.refresh_track(&Track { id: 6, title: "Unknown".into(), ..Default::default() });
        assert_eq!(lib.track(6).map(|t| t.title.as_str()), Some("Unknown"));
    }

    /// A fetched user replaces the held details but not the tab ids the library filled.
    #[test]
    fn a_refetched_user_keeps_the_tab_ids() {
        let mut lib = Library::empty();
        lib.users = vec![User { id: 3, username: "old".into(), likes: vec![1, 2], ..Default::default() }];
        let mut lib = lib.prepare();
        lib.refresh_user(&User { id: 3, username: "New".into(), followers: Some(10), ..Default::default() });
        let u = lib.user(3).unwrap();
        assert_eq!((u.username.as_str(), u.followers, u.likes.clone()), ("New", Some(10), vec![1, 2]));
        lib.refresh_user(&User { id: 4, username: "Other".into(), ..Default::default() });
        assert!(lib.user(4).is_some());
    }

    /// A user embedded in a tab's tracks knows less than the profile: merging it must not
    /// strip the banner (which picks the page's header), the bio or the counts.
    #[test]
    fn an_embedded_user_does_not_strip_the_profile() {
        let mut lib = Library::empty();
        lib.users = vec![User {
            id: 3,
            username: "Full".into(),
            banner: Some("https://i1.sndcdn.com/visuals-1-original.jpg".into()),
            description: Some("bio".into()),
            followers: Some(10),
            popular: vec![1],
            ..Default::default()
        }];
        let mut lib = lib.prepare();
        lib.merge_user(&User { id: 3, username: "Renamed".into(), followers: Some(11), ..Default::default() });
        let u = lib.user(3).unwrap();
        assert_eq!((u.username.as_str(), u.followers, u.description.as_deref()), ("Renamed", Some(11), Some("bio")));
        assert!(u.banner.is_some());
        assert_eq!(u.popular, vec![1]);
        lib.merge_user(&User { id: 9, username: "New".into(), ..Default::default() });
        assert!(lib.user(9).is_some());
    }

    /// A profile fetched again without a banner (a stale cached copy) keeps the one it had.
    #[test]
    fn a_refetched_profile_keeps_its_banner() {
        let banner = "https://i1.sndcdn.com/visuals-1-original.jpg";
        let mut lib = Library::empty();
        lib.users = vec![User { id: 3, username: "Full".into(), banner: Some(banner.into()), ..Default::default() }];
        let mut lib = lib.prepare();
        lib.refresh_user(&User { id: 3, username: "Full".into(), followers: Some(5), ..Default::default() });
        assert_eq!(lib.user(3).unwrap().banner.as_deref(), Some(banner));
    }

    /// A sync reads the database again: its copy of a user can be an embedded stub, and the
    /// full profile the window holds must not be replaced by it.
    #[test]
    fn a_synced_library_keeps_the_held_profile_details() {
        let banner = "https://i1.sndcdn.com/visuals-1-original.jpg";
        let held = vec![
            User {
                id: 3,
                username: "Full".into(),
                banner: Some(banner.into()),
                description: Some("bio".into()),
                followers: Some(10),
                ..Default::default()
            },
            User { id: 8, username: "Elsewhere".into(), ..Default::default() },
        ];
        let mut lib = Library::empty();
        lib.users = vec![User { id: 3, username: "Full".into(), followers: Some(12), ..Default::default() }];
        let mut lib = lib.prepare();
        lib.carry_users(&held);
        let u = lib.user(3).unwrap();
        assert_eq!((u.banner.as_deref(), u.description.as_deref(), u.followers), (Some(banner), Some("bio"), Some(12)));
        assert!(lib.user(8).is_some(), "a user only the window knew is carried over");
    }
}
