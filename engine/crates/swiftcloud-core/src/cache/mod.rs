//! The app cache: the same SQLite file the Mac app keeps
//! (`~/Library/Application Support/NativeCloud/db.sqlite`), read and written with the
//! same schema, row encodings and statements as CoreKit (`Cache/CacheStore.swift`,
//! `Cache/SQLiteDatabase.swift`, `Library/Unavailable.swift`, `Offline/Offline.swift`).
//! A copy of the Mac database opens here and a database written here opens in the Mac
//! app.
//!
//! - `schema`: the DDL, verbatim; no versioning beyond what Swift does.
//! - `rows`: the Codable JSON in the `json` columns (`CachedTrack`, `CachedUser`,
//!   `CachedPlaylist`), with the api-v2 fallback for rows from early builds.
//! - `tables`: one method per CacheStore operation (likes, playlists, users, history,
//!   artwork/waveform index, unavailable tracks, playlist drops, downloads, local
//!   files, kv).
//! - `session`: the player's saved queue, equalizer and volume (`player.session`,
//!   `equalizer.state`) in Swift's JSON.
//! - `library`: the read model the desktop UI binds to (Liked Tracks in app order,
//!   sidebar playlists, Unavailable, counts) and `SWIFTCLOUD_DB` handling.
//!
//! Connections behave like Swift's: busy timeout 5 s, `journal_mode=WAL`,
//! `synchronous=NORMAL`, write groups in `BEGIN IMMEDIATE` transactions. One
//! `CacheStore` is one connection behind a mutex; open a second store on the same file
//! for a reader that runs alongside a writer (WAL keeps both going).
//!
//! The `kv` table holds tokens and cookies. Values come back as `KvValue`, whose
//! `Debug` shows only the length; nothing here logs or prints a value.

mod library;
mod rows;
pub mod schema;
mod session;
mod stores;
pub mod swift;
mod tables;
#[cfg(test)]
mod tests;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, TransactionBehavior};

pub use library::{
    data_dirs_in, default_database_path, default_database_path_in, default_downloads_root, default_relay_profile,
    move_legacy_folder, AppDatabase, FolderMove, Library, LibraryAccount, LibraryCounts, LibraryPlaylist, LibraryTrack,
    OpenMode, PlatformDirs, APP_DIR, LEGACY_APP_DIR,
};
pub use rows::{parse_tag_list, CachedPlaylist, CachedTrack, CachedTranscoding, CachedUser, TranscodingKind};
pub use session::{new_preset_id, SavedEqualizer, SavedSession, EQUALIZER_KEY, SESSION_KEY, VOLUME_KEY};
pub use tables::{
    JsonHealth, LocalTrackRow, OfflineRecord, OfflineRow, OfflineState, Play, PlaylistDrop, UnavailableReason,
    UnavailableRecord, UnavailableSource, UnavailableTrack,
};

/// `CacheStore.ttl` and the clock (Unix seconds) are shared with the sync layer.
pub use crate::sync_store::{now_secs as now_unix, TTL_SECS};

/// A database error (SQLite's message; never contains bound values).
#[derive(Debug, Clone)]
pub struct CacheError(pub String);

impl fmt::Display for CacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cache: {}", self.0)
    }
}

impl std::error::Error for CacheError {}

impl From<rusqlite::Error> for CacheError {
    fn from(e: rusqlite::Error) -> Self {
        CacheError(e.to_string())
    }
}

impl From<std::io::Error> for CacheError {
    fn from(e: std::io::Error) -> Self {
        CacheError(e.to_string())
    }
}

pub type CacheResult<T> = std::result::Result<T, CacheError>;

/// A kv value. Tokens, cookies and client ids live in kv, so `Debug` never shows the
/// bytes; read them with `expose`.
#[derive(Clone, PartialEq, Eq)]
pub struct KvValue(Vec<u8>);

impl KvValue {
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for KvValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KvValue(<{} bytes>)", self.0.len())
    }
}

/// A scratch copy's folder, deleted when it goes out of scope. Lives in a `CacheStore`
/// as its last field, so the folder goes away just after that store's connection has
/// closed: Windows cannot delete a file another handle still has open (SQLite opens
/// without `FILE_SHARE_DELETE`), so the delete has to wait for the close.
pub(crate) struct ScratchDir(PathBuf);

impl Drop for ScratchDir {
    fn drop(&mut self) {
        // A scanner or indexer may hold a file for a moment after the close: one delete
        // can fail and leave the scratch behind. The promise is "gone when the store is",
        // so retry for a moment before giving up.
        for _ in 0..20 {
            match std::fs::remove_dir_all(&self.0) {
                Ok(()) => break,
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
    }
}

/// One connection to the cache database (CoreKit `CacheStore` + `SQLiteDatabase`).
pub struct CacheStore {
    conn: Mutex<Connection>,
    path: PathBuf,
    read_only: bool,
    /// The scratch copy this store is (`AppDatabase::open_mode` sets it): dropped after
    /// `conn` above, deleting the folder once nothing holds the database open.
    scratch: Option<ScratchDir>,
}

impl fmt::Debug for CacheStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CacheStore").field("path", &self.path).field("read_only", &self.read_only).finish()
    }
}

impl CacheStore {
    /// Opens (creating if needed) like `CacheStore(databasePath:)`: busy timeout, WAL,
    /// synchronous NORMAL, then every table `IF NOT EXISTS` and the `message` column.
    pub fn open(path: impl AsRef<Path>) -> CacheResult<Self> {
        let path = path.as_ref().to_path_buf();
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_FULL_MUTEX,
        )?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        // Swift ignores failures of both pragmas (e.g. WAL on a read-only volume).
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        schema::create(&conn)?;
        Ok(Self { conn: Mutex::new(conn), path, read_only: false, scratch: None })
    }

    /// A private in-memory database with the full schema (tests, throwaway CLI runs):
    /// the same SQL as a file, without WAL.
    pub fn open_in_memory() -> CacheResult<Self> {
        let conn = Connection::open_in_memory()?;
        schema::create(&conn)?;
        Ok(Self { conn: Mutex::new(conn), path: PathBuf::from(":memory:"), read_only: false, scratch: None })
    }

    /// Opens an existing database strictly read-only (`query_only`, no schema
    /// creation): for looking at a database in place without changing it.
    pub fn open_read_only(path: impl AsRef<Path>) -> CacheResult<Self> {
        let path = path.as_ref().to_path_buf();
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_FULL_MUTEX | OpenFlags::SQLITE_OPEN_URI,
        )?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        conn.pragma_update(None, "query_only", "ON")?;
        Ok(Self { conn: Mutex::new(conn), path, read_only: true, scratch: None })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // A panic mid-statement leaves SQLite consistent; keep using the connection.
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `f` on the connection (one statement or several, not atomic).
    pub fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> CacheResult<T> {
        Ok(f(&self.lock())?)
    }

    /// `SQLiteDatabase.transaction`: `BEGIN IMMEDIATE`, commit, rollback on error.
    pub fn transaction<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> CacheResult<T> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    /// `PRAGMA journal_mode` as the connection sees it (`wal` after `open`).
    pub fn journal_mode(&self) -> CacheResult<String> {
        self.with_conn(|c| c.query_row("PRAGMA journal_mode", [], |r| r.get(0)))
    }

    /// Row count of each table in `schema::TABLE_NAMES` (a missing table counts as
    /// None: an older database). kv is counted, its values are never read.
    pub fn table_counts(&self) -> CacheResult<Vec<(&'static str, Option<i64>)>> {
        self.with_conn(|c| {
            schema::TABLE_NAMES
                .iter()
                .map(|&t| {
                    let exists: bool = c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                        [t],
                        |r| r.get(0),
                    )?;
                    let n = if exists {
                        Some(c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))?)
                    } else {
                        None
                    };
                    Ok((t, n))
                })
                .collect()
        })
    }

    /// `vacuumIfLarge`: VACUUM only when more than 10 000 pages are free.
    pub fn vacuum_if_large(&self) -> CacheResult<bool> {
        self.with_conn(|c| {
            let free: i64 = c.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
            if free > 10_000 {
                c.execute_batch("VACUUM")?;
                return Ok(true);
            }
            Ok(false)
        })
    }
}
