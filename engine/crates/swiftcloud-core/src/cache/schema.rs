//! The database schema, statement for statement as CoreKit creates it
//! (`CacheStore.createSchema` + `CacheStore.unavailableSchema`, then OfflineManager's
//! `message` column). The Swift app has no schema version (`PRAGMA user_version`
//! stays 0): every table is `CREATE … IF NOT EXISTS` on open and the one later column
//! is an `ALTER TABLE` whose "duplicate column" failure is ignored. Keep it that way —
//! anything added here must be something the Mac app can open, and anything the Mac
//! app adds must be added here in the same form.

use rusqlite::Connection;

/// `CacheStore.createSchema`, in order. The text is Swift's (multi-line literals with
/// the closing-delimiter indentation stripped) so `sqlite_master` reads the same
/// whichever app created the file.
pub const TABLES: [&str; 12] = [
    "CREATE TABLE IF NOT EXISTS kv(\n    key TEXT PRIMARY KEY,\n    value BLOB\n)",
    "CREATE TABLE IF NOT EXISTS tracks(\n    id INTEGER PRIMARY KEY, json BLOB, title TEXT, user_id INTEGER,\n    \
     duration_ms INTEGER, artwork_url TEXT, waveform_url TEXT, permalink TEXT,\n    \
     playable INTEGER, fetched_at INTEGER\n)",
    "CREATE INDEX IF NOT EXISTS idx_tracks_user ON tracks(user_id)",
    "CREATE TABLE IF NOT EXISTS users(\n    id INTEGER PRIMARY KEY, json BLOB, username TEXT, avatar_url TEXT, \
     fetched_at INTEGER\n)",
    "CREATE TABLE IF NOT EXISTS playlists(\n    id INTEGER PRIMARY KEY, json BLOB, title TEXT, owner_id INTEGER,\n    \
     track_count INTEGER, fetched_at INTEGER\n)",
    "CREATE TABLE IF NOT EXISTS like_index(\n    track_id INTEGER PRIMARY KEY, position INTEGER, liked_at TEXT, \
     deleted INTEGER DEFAULT 0\n)",
    "CREATE TABLE IF NOT EXISTS playlist_tracks(\n    playlist_id INTEGER, position INTEGER, track_id INTEGER,\n    \
     PRIMARY KEY(playlist_id, position)\n)",
    "CREATE TABLE IF NOT EXISTS history(\n    played_at INTEGER PRIMARY KEY, track_id INTEGER, context TEXT\n)",
    "CREATE TABLE IF NOT EXISTS artwork_cache(\n    url_hash TEXT PRIMARY KEY, path TEXT, size INTEGER, last_used INTEGER\n)",
    "CREATE TABLE IF NOT EXISTS waveforms(\n    url_hash TEXT PRIMARY KEY, path TEXT, last_used INTEGER\n)",
    "CREATE TABLE IF NOT EXISTS offline_tracks(\n    track_id INTEGER PRIMARY KEY, path TEXT, bytes INTEGER, state TEXT,\n    \
     progress REAL, added_at INTEGER\n)",
    "CREATE TABLE IF NOT EXISTS local_tracks(\n    id TEXT PRIMARY KEY, path TEXT, title TEXT, artist TEXT, album TEXT,\n    \
     duration_ms INTEGER, artwork_path TEXT, added_at INTEGER\n)",
];

/// `CacheStore.unavailableSchema` (`Library/Unavailable.swift`), run right after `TABLES`.
pub const UNAVAILABLE_TABLES: [&str; 2] = [
    "CREATE TABLE IF NOT EXISTS unavailable_tracks(\n    account_id INTEGER, track_id INTEGER, source TEXT, \
     source_title TEXT,\n    reason TEXT, first_seen INTEGER, last_seen INTEGER,\n    \
     PRIMARY KEY(account_id, track_id, source)\n)",
    "CREATE TABLE IF NOT EXISTS playlist_drops(\n    playlist_id INTEGER, track_id INTEGER, playlist_title TEXT, \
     dropped_at INTEGER,\n    PRIMARY KEY(playlist_id, track_id)\n)",
];

/// OfflineManager.init: failure reasons survive relaunches (older databases lack the
/// column; on newer ones this fails with "duplicate column" and is ignored).
pub const OFFLINE_MESSAGE_COLUMN: &str = "ALTER TABLE offline_tracks ADD COLUMN message TEXT";

/// When a track that was gone came back. Nothing is deleted for it: the row says both.
pub const RESTORED_COLUMN: &str = "ALTER TABLE unavailable_tracks ADD COLUMN restored_at INTEGER";

/// Every table and index, created if missing; then the `message` column.
pub fn create(conn: &Connection) -> rusqlite::Result<()> {
    for sql in TABLES.iter().chain(UNAVAILABLE_TABLES.iter()) {
        conn.execute_batch(sql)?;
    }
    if !has_column(conn, "offline_tracks", "message")? {
        conn.execute_batch(OFFLINE_MESSAGE_COLUMN)?;
    }
    if !has_column(conn, "unavailable_tracks", "restored_at")? {
        conn.execute_batch(RESTORED_COLUMN)?;
    }
    Ok(())
}

pub(crate) fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2")?;
    stmt.exists((table, column))
}

/// The tables `db-summary` counts, in schema order (kv is counted, never read).
pub const TABLE_NAMES: [&str; 13] = [
    "kv",
    "tracks",
    "users",
    "playlists",
    "like_index",
    "playlist_tracks",
    "history",
    "artwork_cache",
    "waveforms",
    "offline_tracks",
    "local_tracks",
    "unavailable_tracks",
    "playlist_drops",
];
