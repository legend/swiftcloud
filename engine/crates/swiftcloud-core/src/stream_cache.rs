//! Played streams kept as local files, so a replay starts instantly with no network:
//! CoreKit `Audio/StreamCache.swift`, in the same folder (`Caches/NativeCloud/streams`)
//! and the same files (`<track id>.m4a`, the progressive MP4 `remux::assemble` builds), so
//! the Mac app and this engine read each other's copies.
//!
//! - Only tracks up to 20 minutes are kept (`MAX_DURATION_MS`; longer mixes just stream) and
//!   only plain AAC HLS: encrypted (DRM) streams are never fetched here, so they never land
//!   in the cache, and MP3 / progressive streams play as they are, as in the Mac app.
//! - The budget is 600 MB (`BYTE_BUDGET`); when a store goes over it the least recently played
//!   files go first (a file's modification time is its last play: reading a copy touches it).
//! - A track SoundCloud takes down keeps playing from its copy, and the downloads can adopt it
//!   (`OfflineManager::adopt`, wired by the host).
//!
//! Filling the cache while a track plays is `source::HlsSource`'s job (it taps the segments it
//! fetches and fetches the rest in the background); this module is the folder.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::model::Track;

/// Longer tracks (DJ mixes) stream without being kept.
pub const MAX_DURATION_MS: i64 = 20 * 60 * 1000;
/// `StreamCache.byteBudget`.
pub const BYTE_BUDGET: u64 = 600 * 1024 * 1024;

const EXTENSION: &str = "m4a";

pub struct StreamCache {
    dir: PathBuf,
    budget: u64,
}

impl StreamCache {
    /// The cache in `dir`, made if it isn't there.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_budget(dir, BYTE_BUDGET)
    }

    /// A cache with another byte budget (tests).
    pub fn with_budget(dir: impl Into<PathBuf>, budget: u64) -> Self {
        let dir = dir.into();
        let _ = fs::create_dir_all(&dir);
        Self { dir, budget }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `StreamCache.canCache`: a streamed track of known length that isn't a mix.
    pub fn can_cache(track: &Track) -> bool {
        !track.transcodings.is_empty() && track.duration_ms > 0 && track.duration_ms <= MAX_DURATION_MS
    }

    pub fn path(&self, track_id: i64) -> PathBuf {
        self.dir.join(format!("{track_id}.{EXTENSION}"))
    }

    /// The cached file, if there is one; counts as a play (the file's time moves to now).
    pub fn cached_file(&self, track_id: i64) -> Option<PathBuf> {
        let path = self.path(track_id);
        let file = File::options().write(true).open(&path).ok()?;
        let _ = file.set_modified(SystemTime::now());
        Some(path)
    }

    /// Whether a copy exists, without counting it as a play.
    pub fn contains(&self, track_id: i64) -> bool {
        self.path(track_id).is_file()
    }

    /// Keeps a track: `write` produces the file's bytes. The file appears whole or not at all
    /// (written beside it and renamed), then the cache is brought back under its budget.
    pub fn store(&self, track_id: i64, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
        let dest = self.path(track_id);
        let part = dest.with_extension(format!("{EXTENSION}.part"));
        let result = (|| {
            let mut file = File::create(&part)?;
            write(&mut file)?;
            file.flush()?;
            file.sync_all()?;
            fs::rename(&part, &dest)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&part);
            return result;
        }
        self.prune();
        Ok(())
    }

    /// Forgets one copy (an unreadable one).
    pub fn remove(&self, track_id: i64) {
        let _ = fs::remove_file(self.path(track_id));
    }

    pub fn total_bytes(&self) -> u64 {
        self.files().iter().map(|f| f.size).sum()
    }

    /// "Clear Stream Cache": every copy goes.
    pub fn clear(&self) {
        for f in self.files() {
            let _ = fs::remove_file(f.path);
        }
    }

    /// Drops the least recently played files until the cache fits its budget.
    pub fn prune(&self) {
        let mut all = self.files();
        all.sort_by_key(|f| std::cmp::Reverse(f.used));
        let mut total: u64 = all.iter().map(|f| f.size).sum();
        while total > self.budget {
            let Some(oldest) = all.pop() else { break };
            let _ = fs::remove_file(&oldest.path);
            total -= oldest.size;
        }
    }

    fn files(&self) -> Vec<Entry> {
        let Ok(entries) = fs::read_dir(&self.dir) else { return Vec::new() };
        entries
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some(EXTENSION))
            .filter_map(|e| {
                let meta = e.metadata().ok().filter(|m| m.is_file())?;
                Some(Entry {
                    path: e.path(),
                    size: meta.len(),
                    used: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                })
            })
            .collect()
    }
}

struct Entry {
    path: PathBuf,
    size: u64,
    used: SystemTime,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("swiftcloud-stream-cache-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn put(cache: &StreamCache, id: i64, bytes: usize) {
        cache.store(id, |f| f.write_all(&vec![7u8; bytes])).unwrap();
    }

    fn age(cache: &StreamCache, id: i64, secs_ago: u64) {
        let file = File::options().write(true).open(cache.path(id)).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(secs_ago)).unwrap();
    }

    #[test]
    fn only_streams_of_known_length_up_to_twenty_minutes_are_kept() {
        let mut t = Track {
            id: 1,
            title: "x".into(),
            artist: None,
            duration_ms: 20 * 60 * 1000,
            stream_duration_ms: 0,
            policy: None,
            streamable: true,
            transcodings: vec![crate::model::Transcoding {
                url: "https://example.test/t".into(),
                kind: crate::model::ProtocolKind::Hls,
                mime_type: "audio/mp4".into(),
                quality: None,
                preset: None,
                encryption: None,
            }],
        };
        assert!(StreamCache::can_cache(&t));
        t.duration_ms += 1;
        assert!(!StreamCache::can_cache(&t), "a mix streams without being kept");
        t.duration_ms = 0;
        assert!(!StreamCache::can_cache(&t));
        t.duration_ms = 1000;
        t.transcodings.clear();
        assert!(!StreamCache::can_cache(&t), "a local file isn't cached");
    }

    #[test]
    fn the_least_recently_played_go_first_when_over_budget() {
        let dir = temp("lru");
        let cache = StreamCache::with_budget(&dir, 300);
        put(&cache, 1, 100);
        put(&cache, 2, 100);
        put(&cache, 3, 100);
        age(&cache, 1, 300);
        age(&cache, 2, 200);
        age(&cache, 3, 100);
        assert_eq!(cache.total_bytes(), 300);
        // Playing 1 again makes 2 the oldest; the next store evicts it, not 1.
        assert!(cache.cached_file(1).is_some());
        put(&cache, 4, 100);
        assert!(cache.contains(1) && !cache.contains(2) && cache.contains(3) && cache.contains(4));
        assert_eq!(cache.total_bytes(), 300);
        // A copy bigger than the budget still goes in (the others make room, then it stays
        // alone only if it fits: Swift prunes the same way).
        put(&cache, 5, 250);
        assert!(cache.contains(5) && cache.total_bytes() <= 300);
        assert!(cache.cached_file(99).is_none());
        cache.clear();
        assert_eq!(cache.total_bytes(), 0);
        assert!(dir.is_dir(), "the folder stays");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_write_leaves_nothing_behind() {
        let dir = temp("part");
        let cache = StreamCache::new(&dir);
        let err = cache.store(9, |f| {
            f.write_all(b"half")?;
            Err(io::Error::other("disk full"))
        });
        assert!(err.is_err());
        assert!(!cache.contains(9));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "no .part file either");
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "stream_cache_tests.rs"]
mod integration;
