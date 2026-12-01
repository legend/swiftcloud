//! The cache seam between the networking layer (catalog, library sync and edits,
//! official-API tokens) and storage.
//!
//! CoreKit's `Catalog` and libraries read and write `CacheStore` (SQLite) directly.
//! The Rust SQLite cache is built separately, so everything here talks to this trait
//! instead; the cache implements it, and [`MemoryStore`] stands in for tests, the CLI
//! (a fresh store per run, like CoreKitCLI's temporary database) and anonymous
//! sessions. Methods mirror the `CacheStore` calls the Swift code makes, and are
//! infallible like its `try?` uses: a cache that can't write just serves less.
//!
//! Timestamps are Unix seconds unless the name says otherwise.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::dto::{Playlist, TrackInfo, User};

/// How long cached tracks/users/playlists count as fresh (CacheStore.ttl, 6 h).
pub const TTL_SECS: i64 = 6 * 3600;

/// Unix seconds now (CoreKit's `Int64(Date().timeIntervalSince1970)`).
pub fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Why a liked or playlisted track is unavailable (UnavailableTrack.Reason).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnavailableReason {
    /// 404: deleted, made private, or taken down (copyright). Indistinguishable.
    Removed,
    /// Still listed but `policy: BLOCK` (rights holder or region).
    Blocked,
    /// A 404 too, but soundcloud.com's embed service still knows it: blocked, not deleted.
    /// (The classic app reads it as removed.)
    Withheld,
}

impl UnavailableReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Removed => "removed",
            Self::Blocked => "blocked",
            Self::Withheld => "withheld",
        }
    }

    /// The stored text (`reason` column) back.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "removed" => Some(Self::Removed),
            "blocked" => Some(Self::Blocked),
            "withheld" => Some(Self::Withheld),
            _ => None,
        }
    }
}

/// One stored unavailable entry. `source` is `"likes"` or `"playlist:<id>"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnavailableRecord {
    pub track_id: i64,
    pub source: String,
    pub source_title: Option<String>,
    pub reason: UnavailableReason,
    /// When it was first noticed gone (kept across re-confirmations).
    pub first_seen: i64,
    pub last_seen: i64,
    /// When it was noticed back on SoundCloud; gone again, it is none.
    pub restored_at: Option<i64>,
}

/// An id that dropped out of a playlist's cached track list, waiting for a check.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PlaylistDrop {
    pub playlist_id: i64,
    pub track_id: i64,
    pub playlist_title: String,
}

pub trait SyncStore: Send + Sync {
    // Tracks
    fn upsert_tracks(&self, tracks: &[TrackInfo]);
    fn track(&self, id: i64) -> Option<TrackInfo>;
    fn track_fetched_at(&self, id: i64) -> Option<i64>;
    /// Which of `ids` are cached.
    fn cached_track_ids(&self, ids: &[i64]) -> HashSet<i64> {
        ids.iter().copied().filter(|&id| self.track(id).is_some()).collect()
    }
    /// Cached tracks in input order; unknown ids are left out.
    fn tracks(&self, ids: &[i64]) -> Vec<TrackInfo> {
        ids.iter().filter_map(|&id| self.track(id)).collect()
    }

    // Users
    /// Users seen embedded in other objects: what a copy leaves out stays as cached.
    fn upsert_users(&self, users: &[User]);
    /// A user fetched in full (a profile): the cached copy becomes exactly this one.
    fn replace_user(&self, user: &User) {
        self.upsert_users(std::slice::from_ref(user));
    }
    fn user(&self, id: i64) -> Option<User>;
    fn user_fetched_at(&self, id: i64) -> Option<i64>;

    // Playlists
    /// Stores metadata + track ids (tracks go to the track table). For a playlist with
    /// a known id list, ids that left since the previous copy become pending
    /// [`PlaylistDrop`]s and ids present again clear theirs (CacheStore.upsertPlaylists:
    /// SoundCloud drops removed tracks from playlists silently).
    fn upsert_playlists(&self, playlists: &[Playlist]);
    /// Cached playlist with its ids and whichever of its tracks are cached.
    fn playlist(&self, id: i64) -> Option<Playlist>;
    fn playlist_fetched_at(&self, id: i64) -> Option<i64>;
    fn delete_playlist(&self, id: i64);
    fn pending_playlist_drops(&self) -> Vec<PlaylistDrop>;
    fn clear_playlist_drop(&self, playlist_id: i64, track_id: i64);

    // Key/value (`kv` table)
    fn value(&self, key: &str) -> Option<String>;
    fn set_value(&self, key: &str, value: &str);
    fn delete_value(&self, key: &str);

    // Likes order (`like_index`), newest first
    fn like_order(&self) -> Vec<i64>;
    fn set_like_order(&self, ids: &[i64]);
    fn remove_like(&self, track_id: i64);

    // Unavailable tracks (Library/Unavailable.swift)
    /// Record or re-confirm; `first_seen` is kept from the first time.
    fn note_unavailable(
        &self,
        account: i64,
        ids: &[i64],
        source: &str,
        source_title: Option<&str>,
        reason: UnavailableReason,
    );
    /// The tracks are back: their entries stay, with when that was noticed. Returns those
    /// that weren't known to be back.
    fn mark_restored(&self, account: i64, ids: &[i64], source: &str) -> Vec<i64>;
    /// Those gone now (not the restored). `Removed` takes the withheld ones too.
    fn unavailable_ids(&self, account: i64, source: &str, reason: Option<UnavailableReason>) -> HashSet<i64>;
    /// Newest first.
    fn unavailable(&self, account: i64) -> Vec<UnavailableRecord>;
    fn delete_unavailable(&self, account: i64, track_id: i64, source: &str);

    // History
    fn record_play(&self, track_id: i64, context: &str, at_ms: i64);
    /// `(played_at_ms, track_id, context)`, newest first.
    fn recent_plays(&self, limit: usize) -> Vec<(i64, i64, String)>;
}

#[derive(Default)]
struct Inner {
    tracks: HashMap<i64, (TrackInfo, i64)>,
    users: HashMap<i64, (User, i64)>,
    playlists: HashMap<i64, (Playlist, i64)>,
    drops: Vec<PlaylistDrop>,
    kv: HashMap<String, String>,
    likes: Vec<i64>,
    unavailable: HashMap<(i64, i64, String), UnavailableRecord>,
    history: Vec<(i64, i64, String)>,
}

/// In-memory [`SyncStore`].
#[derive(Default)]
pub struct MemoryStore {
    inner: Mutex<Inner>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Test hook: age a cached track/playlist/user.
    pub fn set_fetched_at(&self, id: i64, at: i64) {
        let mut st = self.inner.lock().unwrap();
        if let Some(t) = st.tracks.get_mut(&id) {
            t.1 = at;
        }
        if let Some(p) = st.playlists.get_mut(&id) {
            p.1 = at;
        }
        if let Some(u) = st.users.get_mut(&id) {
            u.1 = at;
        }
    }
}

impl SyncStore for MemoryStore {
    fn upsert_tracks(&self, tracks: &[TrackInfo]) {
        let now = now_secs();
        let mut st = self.inner.lock().unwrap();
        for t in tracks {
            st.tracks.insert(t.id(), (t.clone(), now));
        }
    }

    fn track(&self, id: i64) -> Option<TrackInfo> {
        self.inner.lock().unwrap().tracks.get(&id).map(|t| t.0.clone())
    }

    fn track_fetched_at(&self, id: i64) -> Option<i64> {
        self.inner.lock().unwrap().tracks.get(&id).map(|t| t.1)
    }

    fn upsert_users(&self, users: &[User]) {
        let now = now_secs();
        let mut st = self.inner.lock().unwrap();
        for u in users {
            let u = match st.users.get(&u.id) {
                Some((old, _)) => u.clone().filled_from(old),
                None => u.clone(),
            };
            st.users.insert(u.id, (u, now));
        }
    }

    fn replace_user(&self, user: &User) {
        self.inner.lock().unwrap().users.insert(user.id, (user.clone(), now_secs()));
    }

    fn user(&self, id: i64) -> Option<User> {
        self.inner.lock().unwrap().users.get(&id).map(|u| u.0.clone())
    }

    fn user_fetched_at(&self, id: i64) -> Option<i64> {
        self.inner.lock().unwrap().users.get(&id).map(|u| u.1)
    }

    fn upsert_playlists(&self, playlists: &[Playlist]) {
        let now = now_secs();
        let tracks: Vec<TrackInfo> = playlists.iter().flat_map(|p| p.tracks.clone()).collect();
        {
            let mut st = self.inner.lock().unwrap();
            for p in playlists {
                let has_ids = !p.track_ids.is_empty() || p.track_count == 0;
                let previous = st.playlists.get(&p.id).map(|(old, _)| old.track_ids.clone()).unwrap_or_default();
                // A listing without ids (liked playlists) must not erase the known list.
                let mut slim = Playlist { tracks: Vec::new(), ..p.clone() };
                if !has_ids {
                    slim.track_ids = previous.clone();
                } else if !previous.is_empty() {
                    let current: HashSet<i64> = p.track_ids.iter().copied().collect();
                    for &id in previous.iter().filter(|id| !current.contains(id)) {
                        if !st.drops.iter().any(|d| d.playlist_id == p.id && d.track_id == id) {
                            st.drops.push(PlaylistDrop {
                                playlist_id: p.id,
                                track_id: id,
                                playlist_title: p.title.clone(),
                            });
                        }
                    }
                    st.drops.retain(|d| d.playlist_id != p.id || !current.contains(&d.track_id));
                }
                st.playlists.insert(p.id, (slim, now));
            }
        }
        self.upsert_tracks(&tracks);
    }

    fn playlist(&self, id: i64) -> Option<Playlist> {
        let base = self.inner.lock().unwrap().playlists.get(&id).map(|p| p.0.clone())?;
        let tracks = self.tracks(&base.track_ids);
        Some(Playlist { tracks, ..base })
    }

    fn playlist_fetched_at(&self, id: i64) -> Option<i64> {
        self.inner.lock().unwrap().playlists.get(&id).map(|p| p.1)
    }

    fn delete_playlist(&self, id: i64) {
        let mut st = self.inner.lock().unwrap();
        st.playlists.remove(&id);
        st.drops.retain(|d| d.playlist_id != id);
    }

    fn pending_playlist_drops(&self) -> Vec<PlaylistDrop> {
        self.inner.lock().unwrap().drops.clone()
    }

    fn clear_playlist_drop(&self, playlist_id: i64, track_id: i64) {
        self.inner.lock().unwrap().drops.retain(|d| d.playlist_id != playlist_id || d.track_id != track_id);
    }

    fn value(&self, key: &str) -> Option<String> {
        self.inner.lock().unwrap().kv.get(key).cloned()
    }

    fn set_value(&self, key: &str, value: &str) {
        self.inner.lock().unwrap().kv.insert(key.to_string(), value.to_string());
    }

    fn delete_value(&self, key: &str) {
        self.inner.lock().unwrap().kv.remove(key);
    }

    fn like_order(&self) -> Vec<i64> {
        self.inner.lock().unwrap().likes.clone()
    }

    fn set_like_order(&self, ids: &[i64]) {
        self.inner.lock().unwrap().likes = ids.to_vec();
    }

    fn remove_like(&self, track_id: i64) {
        self.inner.lock().unwrap().likes.retain(|&id| id != track_id);
    }

    fn note_unavailable(
        &self,
        account: i64,
        ids: &[i64],
        source: &str,
        source_title: Option<&str>,
        reason: UnavailableReason,
    ) {
        let now = now_secs();
        let mut st = self.inner.lock().unwrap();
        for &id in ids {
            let e = st.unavailable.entry((account, id, source.to_string())).or_insert_with(|| UnavailableRecord {
                track_id: id,
                source: source.to_string(),
                source_title: None,
                reason,
                first_seen: now,
                last_seen: now,
                restored_at: None,
            });
            e.reason = reason;
            e.source_title = source_title.map(str::to_string);
            e.last_seen = now;
            e.restored_at = None;
        }
    }

    fn mark_restored(&self, account: i64, ids: &[i64], source: &str) -> Vec<i64> {
        let now = now_secs();
        let mut st = self.inner.lock().unwrap();
        let mut back = Vec::new();
        for &id in ids {
            let row = st.unavailable.get_mut(&(account, id, source.to_string()));
            if let Some(r) = row.filter(|r| r.restored_at.is_none()) {
                r.restored_at = Some(now);
                back.push(id);
            }
        }
        back
    }

    fn unavailable_ids(&self, account: i64, source: &str, reason: Option<UnavailableReason>) -> HashSet<i64> {
        self.inner
            .lock()
            .unwrap()
            .unavailable
            .iter()
            .filter(|((a, _, s), r)| *a == account && s == source && r.restored_at.is_none())
            .filter(|(_, r)| {
                let withheld = r.reason == UnavailableReason::Withheld;
                reason.is_none_or(|x| x == r.reason || (x == UnavailableReason::Removed && withheld))
            })
            .map(|((_, id, _), _)| *id)
            .collect()
    }

    fn unavailable(&self, account: i64) -> Vec<UnavailableRecord> {
        let mut out: Vec<UnavailableRecord> = self
            .inner
            .lock()
            .unwrap()
            .unavailable
            .iter()
            .filter(|((a, _, _), _)| *a == account)
            .map(|(_, r)| r.clone())
            .collect();
        out.sort_by(|a, b| b.first_seen.cmp(&a.first_seen).then(a.track_id.cmp(&b.track_id)));
        out
    }

    fn delete_unavailable(&self, account: i64, track_id: i64, source: &str) {
        self.inner.lock().unwrap().unavailable.remove(&(account, track_id, source.to_string()));
    }

    fn record_play(&self, track_id: i64, context: &str, at_ms: i64) {
        let mut st = self.inner.lock().unwrap();
        // (played_at) is the primary key in the SQLite table: a replay at the same ms replaces.
        st.history.retain(|h| h.0 != at_ms);
        st.history.push((at_ms, track_id, context.to_string()));
    }

    fn recent_plays(&self, limit: usize) -> Vec<(i64, i64, String)> {
        let mut h = self.inner.lock().unwrap().history.clone();
        h.sort_by_key(|p| std::cmp::Reverse(p.0));
        h.truncate(limit);
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http::shapes;

    #[test]
    fn playlist_upserts_record_drops() {
        let s = crate::test_stores::sync_store();
        let p = |ids: &[i64]| Playlist::from_json(&shapes::playlist(1, "P", 2, ids)).unwrap();
        s.upsert_playlists(&[p(&[1, 2, 3])]);
        assert!(s.pending_playlist_drops().is_empty());
        s.upsert_playlists(&[p(&[1, 3])]);
        assert_eq!(s.pending_playlist_drops().iter().map(|d| d.track_id).collect::<Vec<_>>(), vec![2]);
        s.upsert_playlists(&[p(&[1, 2, 3])]);
        assert!(s.pending_playlist_drops().is_empty());
        // A listing without ids keeps the known list.
        let mut bare = p(&[]);
        bare.track_count = 3;
        s.upsert_playlists(&[bare]);
        assert_eq!(s.playlist(1).unwrap().track_ids, vec![1, 2, 3]);
    }

    #[test]
    fn unavailable_keeps_first_seen() {
        let s = crate::test_stores::sync_store();
        s.note_unavailable(1, &[5, 6], "likes", None, UnavailableReason::Removed);
        let first = s.unavailable(1)[0].first_seen;
        s.note_unavailable(1, &[5], "likes", None, UnavailableReason::Blocked);
        let r = s.unavailable(1).into_iter().find(|r| r.track_id == 5).unwrap();
        assert_eq!((r.first_seen, r.reason), (first, UnavailableReason::Blocked));
        // Back: nothing is forgotten, it only isn't gone.
        assert_eq!(s.mark_restored(1, &[6], "likes"), [6]);
        assert_eq!(s.unavailable_ids(1, "likes", None), HashSet::from([5]));
        let back = |s: &dyn SyncStore| s.unavailable(1).into_iter().find(|r| r.track_id == 6).unwrap();
        let r = back(&*s);
        assert!(r.restored_at.is_some() && r.first_seen == first);
        assert!(s.mark_restored(1, &[6], "likes").is_empty(), "known");
        assert_eq!(back(&*s), r, "the first time it was noticed");
        // Gone again.
        s.note_unavailable(1, &[6], "likes", None, UnavailableReason::Withheld);
        let r = back(&*s);
        assert!(r.restored_at.is_none() && r.first_seen == first && r.reason == UnavailableReason::Withheld);
        assert!(s.unavailable_ids(1, "likes", Some(UnavailableReason::Removed)).contains(&6));
    }

    mod on_cache {
        crate::test_stores::cache_backed!(playlist_upserts_record_drops, unavailable_keeps_first_seen);
    }
}
