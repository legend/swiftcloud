//! What the desktop UI reads from the cache, computed the way the Mac app's libraries
//! do it (`Library/Libraries.swift`, `Library/Unavailable.swift`):
//!
//! - Liked Tracks: `like_index` by position (newest first), without tracks SoundCloud
//!   removed unless they're downloaded (they still play), uncached ids skipped
//!   (`LikesLibrary.reloadFromCache`). The total counts every liked id.
//! - Sidebar playlists: the account's own list (`playlists.own.<id>`, long playlists
//!   already merged with their parts) without albums.
//! - Unavailable: the account's `unavailable_tracks` rows (the sidebar badge counts rows).
//!
//! `AppDatabase` opens the database the way the CLI harnesses do: `SWIFTCLOUD_DB`
//! names it, a scratch copy is used unless `SWIFTCLOUD_DB_INPLACE=1`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;

use super::tables::{OfflineState, UnavailableReason, UnavailableTrack};
use super::{CacheError, CacheResult, CacheStore, CachedTrack, ScratchDir};

/// A Liked Tracks row (the desktop fixture's `Track` fields).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LibraryTrack {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub verified: bool,
    pub plays: Option<i64>,
    pub duration_ms: i64,
    /// Track artwork, else the uploader's avatar (SoundCloud's `-large` 100 px size).
    pub artwork_url: Option<String>,
    pub waveform_url: Option<String>,
    pub permalink_url: Option<String>,
    pub downloaded: bool,
    pub snippet: bool,
    /// Not playable (unstreamable or blocked): the row is dimmed, "· Unavailable".
    pub unavailable: bool,
}

impl LibraryTrack {
    pub fn from_cached(t: &CachedTrack, downloaded: bool) -> Self {
        Self {
            id: t.id,
            title: t.title.clone(),
            artist: t.artist_name().to_string(),
            verified: t.user.as_ref().is_some_and(|u| u.verified),
            plays: t.play_count,
            duration_ms: t.duration_ms,
            artwork_url: t.display_artwork_url().map(str::to_string),
            waveform_url: t.waveform_url.clone(),
            permalink_url: t.permalink_url.clone(),
            downloaded,
            snippet: t.is_snippet(),
            unavailable: !t.is_playable(),
        }
    }
}

/// A sidebar playlist.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LibraryPlaylist {
    pub id: i64,
    pub title: String,
    /// Own artwork, else the first cached track's (`displayArtworkURL`).
    pub artwork_url: Option<String>,
    pub track_count: i64,
    pub is_album: bool,
}

/// The signed-in account as cached (`session.me…`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LibraryAccount {
    pub id: i64,
    pub username: String,
    pub handle: String,
    pub avatar_url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct LibraryCounts {
    /// Every liked id (the Liked Tracks header count).
    pub likes: usize,
    /// Rows Liked Tracks lists (cached, not removed unless downloaded).
    pub likes_listed: usize,
    /// The Unavailable badge.
    pub unavailable: usize,
    pub own_playlists: usize,
    pub liked_playlists: usize,
    pub downloads_ready: usize,
    /// Queued, downloading or paused.
    pub downloads_active: usize,
    pub local_tracks: usize,
    pub history: usize,
}

/// Read model over one store, for the account the database is signed in to.
pub struct Library<'a> {
    store: &'a CacheStore,
    account: Option<i64>,
}

impl<'a> Library<'a> {
    pub fn new(store: &'a CacheStore) -> CacheResult<Self> {
        Ok(Self { store, account: store.account_id()? })
    }

    /// For a specific account (the database may remember several).
    pub fn for_account(store: &'a CacheStore, account: Option<i64>) -> Self {
        Self { store, account }
    }

    pub fn account_id(&self) -> Option<i64> {
        self.account
    }

    pub fn account(&self) -> CacheResult<Option<LibraryAccount>> {
        let Some(id) = self.account else { return Ok(None) };
        let user = match self.store.account()? {
            Some(u) if u.id == id => Some(u),
            _ => self.store.user(id)?,
        };
        Ok(user.map(|u| LibraryAccount {
            id: u.id,
            handle: u.handle(),
            username: u.username,
            avatar_url: u.avatar_url,
        }))
    }

    fn ready_ids(&self) -> CacheResult<HashSet<i64>> {
        Ok(self.store.ready_track_ids()?.into_iter().collect())
    }

    /// Liked Tracks, newest first.
    pub fn likes(&self) -> CacheResult<Vec<LibraryTrack>> {
        let ready = self.ready_ids()?;
        Ok(self.liked_tracks(&ready)?.iter().map(|t| LibraryTrack::from_cached(t, ready.contains(&t.id))).collect())
    }

    /// The cached tracks behind `likes` (for playback: `CachedTrack::to_model`).
    pub fn liked_cached_tracks(&self) -> CacheResult<Vec<CachedTrack>> {
        self.liked_tracks(&self.ready_ids()?)
    }

    fn liked_tracks(&self, ready: &HashSet<i64>) -> CacheResult<Vec<CachedTrack>> {
        let ids = self.store.like_order()?;
        let gone = match self.account {
            Some(a) => self.store.unavailable_ids(a, "likes", Some(UnavailableReason::Removed))?,
            None => HashSet::new(),
        };
        let visible: Vec<i64> = ids.into_iter().filter(|id| !gone.contains(id) || ready.contains(id)).collect();
        self.store.tracks(&visible)
    }

    pub fn likes_total(&self) -> CacheResult<usize> {
        Ok(self.store.like_order()?.len())
    }

    /// Unix seconds of the last full likes sync.
    pub fn likes_synced_at(&self) -> CacheResult<Option<f64>> {
        self.store.likes_synced_at()
    }

    /// The sidebar's playlists: own, in the app's order, albums left out.
    pub fn playlists(&self) -> CacheResult<Vec<LibraryPlaylist>> {
        Ok(self.own_playlists()?.into_iter().filter(|p| !p.is_album).collect())
    }

    /// Every own playlist and album (`PlaylistLibrary.playlists`).
    pub fn own_playlists(&self) -> CacheResult<Vec<LibraryPlaylist>> {
        let Some(a) = self.account else { return Ok(Vec::new()) };
        self.summaries(&self.store.own_playlist_ids(a)?)
    }

    /// Playlists and albums the account liked (`PlaylistLibrary.liked`).
    pub fn liked_playlists(&self) -> CacheResult<Vec<LibraryPlaylist>> {
        let Some(a) = self.account else { return Ok(Vec::new()) };
        self.summaries(&self.store.liked_playlist_ids(a)?)
    }

    fn summaries(&self, ids: &[i64]) -> CacheResult<Vec<LibraryPlaylist>> {
        let mut out = Vec::with_capacity(ids.len());
        for &id in ids {
            let Some(p) = self.store.playlist(id)? else { continue };
            let artwork_url = p
                .artwork_url
                .clone()
                .or_else(|| p.tracks.first().and_then(|t| t.display_artwork_url().map(str::to_string)));
            out.push(LibraryPlaylist {
                id: p.id,
                title: p.title,
                artwork_url,
                track_count: p.track_count,
                is_album: p.is_album,
            });
        }
        Ok(out)
    }

    /// The Unavailable page (newest first).
    pub fn unavailable(&self) -> CacheResult<Vec<UnavailableTrack>> {
        match self.account {
            Some(a) => self.store.unavailable_tracks(a),
            None => Ok(Vec::new()),
        }
    }

    pub fn counts(&self) -> CacheResult<LibraryCounts> {
        let offline = self.store.offline_rows()?;
        let local =
            self.store.with_conn(|c| c.query_row("SELECT COUNT(*) FROM local_tracks", [], |r| r.get::<_, i64>(0)))?;
        let history =
            self.store.with_conn(|c| c.query_row("SELECT COUNT(*) FROM history", [], |r| r.get::<_, i64>(0)))?;
        let (own, liked) = match self.account {
            Some(a) => (self.store.own_playlist_ids(a)?.len(), self.store.liked_playlist_ids(a)?.len()),
            None => (0, 0),
        };
        Ok(LibraryCounts {
            likes: self.likes_total()?,
            likes_listed: self.liked_cached_tracks()?.len(),
            unavailable: self.unavailable()?.iter().filter(|u| u.restored_at.is_none()).count(),
            own_playlists: own,
            liked_playlists: liked,
            downloads_ready: offline.iter().filter(|r| r.state == OfflineState::Ready).count(),
            downloads_active: offline.iter().filter(|r| r.state.is_unfinished()).count(),
            local_tracks: local as usize,
            history: history as usize,
        })
    }
}

/// Where the Mac app keeps its database; on other systems the XDG data directory
/// (`$XDG_DATA_HOME` or `~/.local/share`) or, on Windows, `%APPDATA%`, with the same
/// `NativeCloud/db.sqlite` name.
pub fn default_database_path() -> Option<PathBuf> {
    default_database_path_in(&PlatformDirs::from_env())
}

/// The environment `default_database_path` reads (a struct so tests don't touch the
/// process environment).
#[derive(Clone, Debug, Default)]
pub struct PlatformDirs {
    pub home: Option<PathBuf>,
    pub xdg_data_home: Option<PathBuf>,
    pub appdata: Option<PathBuf>,
}

impl PlatformDirs {
    pub fn from_env() -> Self {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        Self {
            home: var("HOME").or_else(|| var("USERPROFILE")),
            xdg_data_home: var("XDG_DATA_HOME"),
            appdata: var("APPDATA"),
        }
    }
}

/// The app's folder name, and the one the library lived in before the rename (the classic
/// SwiftUI app, which shares the library, still uses it: on the Mac the old name is left as a
/// symlink to the new folder).
pub const APP_DIR: &str = "SwiftCloud";
pub const LEGACY_APP_DIR: &str = "NativeCloud";

/// The folder that holds the app's folder on this platform (Application Support, %APPDATA%,
/// $XDG_DATA_HOME or ~/.local/share).
fn data_parent(dirs: &PlatformDirs) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        return dirs.home.as_ref().map(|h| h.join("Library/Application Support"));
    }
    if cfg!(windows) {
        return dirs.appdata.clone();
    }
    dirs.xdg_data_home
        .clone()
        .filter(|p| p.is_absolute())
        .or_else(|| dirs.home.as_ref().map(|h| h.join(".local/share")))
}

/// `default_database_path` for a given environment, on the platform this was built for: the
/// SwiftCloud folder, or the old NativeCloud one while the library hasn't been moved yet (a
/// test copy can run before the first real launch does the move).
pub fn default_database_path_in(dirs: &PlatformDirs) -> Option<PathBuf> {
    let parent = data_parent(dirs)?;
    let new = parent.join(APP_DIR);
    let legacy = parent.join(LEGACY_APP_DIR);
    let dir = if !new.exists() && legacy.join("db.sqlite").exists() { legacy } else { new };
    Some(dir.join("db.sqlite"))
}

/// The app's data folder (`…/SwiftCloud`) and its pre-rename one (`…/NativeCloud`).
pub fn data_dirs_in(dirs: &PlatformDirs) -> Option<(PathBuf, PathBuf)> {
    let parent = data_parent(dirs)?;
    Some((parent.join(APP_DIR), parent.join(LEGACY_APP_DIR)))
}

/// What `move_legacy_folder` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderMove {
    /// Nothing to move: the new folder exists, or there never was an old one.
    Nothing,
    /// The old folder was renamed to the new name (and, with `linked`, the old name now
    /// points at it).
    Moved { linked: bool },
}

/// Moves a pre-rename folder to its new name, once: a rename, so it's instant on the same
/// volume however many downloads it holds. `link_back` leaves a symlink at the old path so
/// the classic SwiftUI app keeps finding the shared library (macOS). An old path that is
/// already a symlink, or a new folder that already exists, is left alone.
pub fn move_legacy_folder(new: &Path, legacy: &Path, link_back: bool) -> std::io::Result<FolderMove> {
    let legacy_meta = match std::fs::symlink_metadata(legacy) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(FolderMove::Nothing),
        Err(e) => return Err(e),
    };
    if new.exists() || !legacy_meta.is_dir() {
        return Ok(FolderMove::Nothing);
    }
    std::fs::rename(legacy, new)?;
    #[cfg(unix)]
    let linked = link_back && std::os::unix::fs::symlink(new, legacy).is_ok();
    #[cfg(not(unix))]
    let linked = {
        let _ = link_back;
        false
    };
    Ok(FolderMove::Moved { linked })
}

/// Swift's `OfflineManager.defaultRoot` (`Application Support/NativeCloud/Offline`): the
/// `Offline` folder next to the database, so a database somewhere else (a test copy)
/// keeps its downloads beside it.
pub fn default_downloads_root(database: &Path) -> PathBuf {
    database.parent().map(Path::to_path_buf).unwrap_or_default().join("Offline")
}

/// How `AppDatabase::open_mode` treats the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenMode {
    /// The file itself: writes reach the app's database.
    InPlace,
    /// A scratch copy: deleted when the last handle to it closes (`ScratchDir`).
    Scratch,
}

/// The app database as a harness or a test instance should open it: a scratch copy
/// (deleted when the last handle to it closes) unless `SWIFTCLOUD_DB_INPLACE=1`.
pub struct AppDatabase {
    store: Arc<CacheStore>,
    source: PathBuf,
}

impl AppDatabase {
    /// `source`, else `SWIFTCLOUD_DB`, else `default_database_path()`. `read_only`
    /// opens without creating tables and refuses writes (in place: SQLite read-only
    /// mode, so nothing about the original file changes).
    pub fn open(source: Option<&Path>, read_only: bool) -> CacheResult<Self> {
        let source = match source {
            Some(p) => p.to_path_buf(),
            None => std::env::var_os("SWIFTCLOUD_DB")
                .map(PathBuf::from)
                .or_else(default_database_path)
                .ok_or_else(|| CacheError("no database path (set SWIFTCLOUD_DB)".into()))?,
        };
        let in_place = std::env::var("SWIFTCLOUD_DB_INPLACE").as_deref() == Ok("1");
        let mode = if in_place { OpenMode::InPlace } else { OpenMode::Scratch };
        Self::open_mode(&source, mode, read_only, false)
    }

    /// The app's own database, as the installed app opens it: `default_database_path()`
    /// in place and writable, created (with its folder) on a first run.
    pub fn open_default() -> CacheResult<Self> {
        let path = default_database_path().ok_or_else(|| CacheError("no home folder for the app database".into()))?;
        Self::open_mode(&path, OpenMode::InPlace, false, true)
    }

    /// `source` in `mode`, whatever the environment says. `create`: a missing file is
    /// made (an empty database; a scratch "copy" of nothing is an empty scratch
    /// database) instead of an error.
    pub fn open_mode(source: &Path, mode: OpenMode, read_only: bool, create: bool) -> CacheResult<Self> {
        let source = source.to_path_buf();
        let exists = source.is_file();
        if !exists && !create {
            return Err(CacheError(format!("no database at {}", source.display())));
        }
        // A database that doesn't exist yet has nothing to protect from writes.
        let read_only = read_only && exists;
        if mode == OpenMode::InPlace {
            if !exists {
                if let Some(dir) = source.parent() {
                    std::fs::create_dir_all(dir)?;
                }
            }
            let store = if read_only { CacheStore::open_read_only(&source)? } else { CacheStore::open(&source)? };
            return Ok(Self { store: Arc::new(store), source });
        }
        let dir = scratch_dir()?;
        let copy = dir.join("db.sqlite");
        let result = if exists { copy_database(&source, &copy) } else { Ok(()) }.and_then(|()| {
            if read_only {
                CacheStore::open_read_only(&copy)
            } else {
                CacheStore::open(&copy)
            }
        });
        match result {
            Ok(mut store) => {
                store.scratch = Some(ScratchDir(dir));
                Ok(Self { store: Arc::new(store), source })
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                Err(e)
            }
        }
    }

    pub fn store(&self) -> &CacheStore {
        &self.store
    }

    /// The store for the engine's seams (`SyncStore`, `OfflineStore`, hooks). The scratch
    /// copy is deleted when the last handle to the store closes (usually `AppDatabase`).
    pub fn shared_store(&self) -> Arc<CacheStore> {
        self.store.clone()
    }

    pub fn library(&self) -> CacheResult<Library<'_>> {
        Library::new(&self.store)
    }

    /// The database that was opened or copied.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// Working on a scratch copy (writes don't reach the source).
    pub fn is_copy(&self) -> bool {
        self.store.scratch.is_some()
    }
}

fn scratch_dir() -> CacheResult<PathBuf> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("swiftcloud-db-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Copies the file and its WAL (committed pages not yet checkpointed live there), then
/// folds the WAL into the copy so it opens read-only without a `-shm`. The source is
/// only read.
fn copy_database(source: &Path, dest: &Path) -> CacheResult<()> {
    std::fs::copy(source, dest)?;
    let wal = sidecar(source, "-wal");
    if wal.is_file() {
        std::fs::copy(&wal, sidecar(dest, "-wal"))?;
    }
    let conn = rusqlite::Connection::open(dest)?;
    conn.busy_timeout(std::time::Duration::from_millis(5000))?;
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    drop(conn);
    Ok(())
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// The premium-delivery signing profile: `clearaudio/profile.bin` next to the
/// app database (shared with the standalone relay when one is installed).
pub fn default_relay_profile() -> Option<std::sync::Arc<Vec<u8>>> {
    let dir = default_database_path()?.parent()?.join("clearaudio");
    let bytes = std::fs::read(dir.join("profile.bin")).ok()?;
    (!bytes.is_empty()).then(|| std::sync::Arc::new(bytes))
}
