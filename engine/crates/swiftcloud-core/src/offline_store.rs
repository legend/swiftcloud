//! The download index's storage: one row per download, the Mac app's
//! `offline_tracks` table. The SQL lives with the cache layer (it owns the schema);
//! the download manager only needs these few operations, so it takes any
//! [`OfflineStore`] and tests use [`MemoryOfflineStore`].
//!
//! Mapping to `offline_tracks` (CoreKit `OfflineManager`):
//!
//! | field       | column     | notes                                               |
//! |-------------|------------|-----------------------------------------------------|
//! | `track_id`  | `track_id` | INTEGER, primary key                                |
//! | —           | `path`     | TEXT, always written `''` (files live at `Files/<id>/audio.<ext>`) |
//! | `bytes`     | `bytes`    | INTEGER, size on disk (0 until ready)               |
//! | `state`     | `state`    | TEXT: `queued` `downloading` `ready` `failed` `paused` |
//! | `progress`  | `progress` | REAL 0…1                                            |
//! | `added_at`  | `added_at` | INTEGER, Unix seconds (newest first in listings)    |
//! | `message`   | `message`  | TEXT NULL: failure reason / note (added by `ALTER TABLE`) |
//!
//! [`OfflineStore::insert`] is `INSERT OR REPLACE INTO offline_tracks (track_id, path,
//! bytes, state, progress, added_at, message)`, [`OfflineStore::update`] is `UPDATE
//! offline_tracks SET state, progress, bytes, message WHERE track_id = ?`,
//! [`OfflineStore::delete`] is `DELETE … WHERE track_id = ?` and
//! [`OfflineStore::all`] is `SELECT track_id, bytes, state, progress, added_at,
//! message FROM offline_tracks`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// A download's state (`OfflineState`; the raw values are the stored text).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OfflineState {
    Queued,
    Downloading,
    Ready,
    Failed,
    Paused,
}

impl OfflineState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Ready => "ready",
            Self::Failed => "failed",
            Self::Paused => "paused",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "queued" => Self::Queued,
            "downloading" => Self::Downloading,
            "ready" => Self::Ready,
            "failed" => Self::Failed,
            "paused" => Self::Paused,
            _ => return None,
        })
    }

    /// Not finished and not failed: queued, downloading or paused (the downloads UI's
    /// `activeCount`).
    pub fn is_unfinished(self) -> bool {
        !matches!(self, Self::Ready | Self::Failed)
    }
}

/// One `offline_tracks` row.
#[derive(Clone, Debug, PartialEq)]
pub struct OfflineRecord {
    pub track_id: i64,
    pub bytes: i64,
    pub state: OfflineState,
    pub progress: f64,
    pub added_at: i64,
    pub message: Option<String>,
}

/// Persistence for the download index. Calls are made with the manager's lock
/// held, so they should be quick (one statement each); failures are the store's to
/// log, the manager carries on from its in-memory state like the Mac app (`try?`).
pub trait OfflineStore: Send + Sync {
    fn all(&self) -> Vec<OfflineRecord>;
    fn insert(&self, record: &OfflineRecord);
    fn update(&self, track_id: i64, state: OfflineState, progress: f64, bytes: i64, message: Option<&str>);
    fn delete(&self, track_id: i64);
    /// One row (tests, diagnostics; the manager keeps its own index).
    fn get(&self, track_id: i64) -> Option<OfflineRecord> {
        self.all().into_iter().find(|r| r.track_id == track_id)
    }
}

/// In-memory store (tests, the CLI). Shared by reference, it survives a manager
/// being dropped and recreated: a "restart".
#[derive(Default)]
pub struct MemoryOfflineStore {
    rows: Mutex<BTreeMap<i64, OfflineRecord>>,
    writes: AtomicU64,
}

impl MemoryOfflineStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert/update/delete calls so far (the manager throttles progress writes).
    pub fn writes(&self) -> u64 {
        self.writes.load(Ordering::Relaxed)
    }
}

impl OfflineStore for MemoryOfflineStore {
    fn all(&self) -> Vec<OfflineRecord> {
        self.rows.lock().unwrap().values().cloned().collect()
    }

    fn insert(&self, record: &OfflineRecord) {
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.rows.lock().unwrap().insert(record.track_id, record.clone());
    }

    fn update(&self, track_id: i64, state: OfflineState, progress: f64, bytes: i64, message: Option<&str>) {
        self.writes.fetch_add(1, Ordering::Relaxed);
        if let Some(r) = self.rows.lock().unwrap().get_mut(&track_id) {
            r.state = state;
            r.progress = progress;
            r.bytes = bytes;
            r.message = message.map(str::to_string);
        }
    }

    fn delete(&self, track_id: i64) {
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.rows.lock().unwrap().remove(&track_id);
    }

    fn get(&self, track_id: i64) -> Option<OfflineRecord> {
        self.rows.lock().unwrap().get(&track_id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_round_trip_as_stored_text() {
        for s in [
            OfflineState::Queued,
            OfflineState::Downloading,
            OfflineState::Ready,
            OfflineState::Failed,
            OfflineState::Paused,
        ] {
            assert_eq!(OfflineState::parse(s.as_str()), Some(s));
        }
        assert_eq!(OfflineState::parse("done"), None);
    }

    #[test]
    fn updates_only_existing_rows() {
        let store = crate::test_stores::offline_store();
        store.update(1, OfflineState::Ready, 1.0, 5, None);
        assert!(store.all().is_empty());
        let row = OfflineRecord {
            track_id: 1,
            bytes: 0,
            state: OfflineState::Queued,
            progress: 0.0,
            added_at: 7,
            message: None,
        };
        store.insert(&row);
        store.update(1, OfflineState::Failed, 0.0, 0, Some("why"));
        assert_eq!(store.get(1).unwrap().message.as_deref(), Some("why"));
        store.delete(1);
        assert!(store.get(1).is_none());
    }

    #[test]
    fn memory_store_counts_writes() {
        let store = MemoryOfflineStore::new();
        store.update(1, OfflineState::Ready, 1.0, 5, None);
        store.delete(1);
        assert_eq!(store.writes(), 2);
    }

    mod on_cache {
        crate::test_stores::cache_backed!(updates_only_existing_rows);
    }
}
