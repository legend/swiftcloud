//! Liked or playlisted tracks SoundCloud no longer serves (the pure half of CoreKit
//! `Library/Unavailable.swift`; storage and lookups live with the cache and sync code).
//!
//! What the API exposes: removed tracks (deleted, made private, taken down for copyright:
//! all a plain 404, indistinguishable) keep their id in the account's like ids but vanish
//! from every track lookup. Playlists drop them silently, so those are caught by diffing
//! each playlist against its cached copy, then checking the dropped ids: gone from
//! SoundCloud means unavailable, still there means the user removed it on purpose.

use std::collections::{HashMap, HashSet};

use crate::sync_store::UnavailableRecord;

/// Where an unavailable track was found.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Likes,
    Playlist { id: i64, title: String },
}

impl Source {
    /// The stored `source` column: "likes" or "playlist:<id>".
    pub fn key(&self) -> String {
        match self {
            Source::Likes => "likes".to_string(),
            Source::Playlist { id, .. } => format!("playlist:{id}"),
        }
    }

    /// Back from the stored columns. Anything that isn't a valid "playlist:<id>" reads as
    /// likes, as in Swift.
    pub fn from_stored(source: &str, title: Option<&str>) -> Self {
        match source.strip_prefix("playlist:").and_then(|id| id.parse::<i64>().ok()) {
            Some(id) => Source::Playlist { id, title: title.unwrap_or("").to_string() },
            None => Source::Likes,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reason {
    /// 404: deleted, made private, or taken down (copyright).
    Removed,
    /// Still listed but blocked (policy BLOCK: rights holder or region).
    Blocked,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Removed => "removed",
            Reason::Blocked => "blocked",
        }
    }

    /// The stored value; unknown or missing reads as `Removed` (Swift's default).
    pub fn from_stored(raw: Option<&str>) -> Self {
        match raw {
            Some("blocked") => Reason::Blocked,
            _ => Reason::Removed,
        }
    }
}

/// An entry's identity in lists: `"<track id>|<source key>"`.
pub fn entry_id(track_id: i64, source: &Source) -> String {
    format!("{track_id}|{}", source.key())
}

/// The outcome of a likes check (`recordLikes`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LikesCheck {
    /// Liked ids SoundCloud answered 404/403 for, in `missing` order.
    pub removed: Vec<i64>,
    /// Liked tracks still listed with policy BLOCK, in `available` order.
    pub blocked: Vec<i64>,
}

impl LikesCheck {
    /// Every id now unavailable from likes: stored entries outside this set are forgotten
    /// (restored or unliked), and these are what the app tries to keep a copy of.
    pub fn found(&self) -> Vec<i64> {
        self.removed.iter().chain(&self.blocked).copied().collect()
    }
}

/// Classifies a likes sync: `liked` is every liked id, `available` what SoundCloud
/// returned as `(id, is_blocked)`, `missing` the ids confirmed gone. Ids that aren't liked
/// any more are ignored.
pub fn classify_likes(liked: &[i64], available: impl IntoIterator<Item = (i64, bool)>, missing: &[i64]) -> LikesCheck {
    let liked: HashSet<i64> = liked.iter().copied().collect();
    LikesCheck {
        blocked: available
            .into_iter()
            .filter(|&(id, blocked)| blocked && liked.contains(&id))
            .map(|(id, _)| id)
            .collect(),
        removed: missing.iter().copied().filter(|id| liked.contains(id)).collect(),
    }
}

/// Only these statuses mean a track is gone; anything else (timeouts, 5xx, 429) proves
/// nothing, so a flaky lookup never reports tracks as removed.
pub fn status_means_missing(status: u16) -> bool {
    status == 404 || status == 403
}

/// Ids that dropped out of a playlist since its cached copy (sorted). Ids still in it clear
/// any pending drop for this playlist.
pub fn playlist_drops(previous: &[i64], current: &[i64]) -> Vec<i64> {
    let now: HashSet<i64> = current.iter().copied().collect();
    let mut dropped: Vec<i64> = previous.iter().copied().filter(|id| !now.contains(id)).collect();
    dropped.sort_unstable();
    dropped.dedup();
    dropped
}

/// What to do with one pending playlist drop after an availability check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropOutcome {
    /// Gone from SoundCloud: record it as removed from that playlist, clear the drop.
    Record,
    /// Still on SoundCloud: the user removed it on purpose; clear the drop.
    Forget,
    /// The check didn't settle it: keep the drop for the next check.
    Keep,
}

pub fn resolve_drop(track_id: i64, missing: &HashSet<i64>, alive: &HashSet<i64>) -> DropOutcome {
    if missing.contains(&track_id) {
        DropOutcome::Record
    } else if alive.contains(&track_id) {
        DropOutcome::Forget
    } else {
        DropOutcome::Keep
    }
}

/// The main playlist a hidden "(k of n - UBC)" part belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MainRef {
    pub id: i64,
    pub title: String,
}

/// Parts never show on their own: a part's entries are the main playlist's, listed under
/// its id and title. `mains` maps part id → main. A track in both the main and a part (or
/// in two parts) is one entry: the earliest `first_seen`, the latest `last_seen`, and the
/// reason the main itself recorded (else the first one met). Order is that of the first
/// occurrence, so the page's order (newest first, then likes order) survives.
pub fn fold_parts(records: Vec<UnavailableRecord>, mains: &HashMap<i64, MainRef>) -> Vec<UnavailableRecord> {
    let mut out: Vec<UnavailableRecord> = Vec::with_capacity(records.len());
    let mut at: HashMap<(i64, String), usize> = HashMap::new();
    for mut r in records {
        let part = r.source.strip_prefix("playlist:").and_then(|s| s.parse::<i64>().ok());
        let folded = part.and_then(|id| mains.get(&id));
        if let Some(m) = folded {
            r.source = format!("playlist:{}", m.id);
            r.source_title = Some(m.title.clone());
        }
        let from_main = folded.is_none();
        match at.get(&(r.track_id, r.source.clone())) {
            Some(&i) => {
                let e = &mut out[i];
                e.first_seen = e.first_seen.min(r.first_seen);
                e.last_seen = e.last_seen.max(r.last_seen);
                // Gone from one of them is gone.
                e.restored_at = e.restored_at.zip(r.restored_at).map(|(a, b)| a.max(b));
                if from_main {
                    e.reason = r.reason;
                }
            }
            None => {
                at.insert((r.track_id, r.source.clone()), out.len());
                out.push(r);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_keys_round_trip() {
        let p = Source::Playlist { id: 999_999_001, title: "CLI Test Mix".into() };
        assert_eq!(p.key(), "playlist:999999001");
        assert_eq!(Source::from_stored(&p.key(), Some("CLI Test Mix")), p);
        assert_eq!(Source::Likes.key(), "likes");
        assert_eq!(Source::from_stored("likes", None), Source::Likes);
        assert_eq!(Source::from_stored("playlist:x", Some("t")), Source::Likes);
        assert_eq!(Source::from_stored("playlist:5", None), Source::Playlist { id: 5, title: String::new() });
        assert_eq!(entry_id(7, &p), "7|playlist:999999001");
        assert_eq!(entry_id(7, &Source::Likes), "7|likes");
    }

    fn rec(track_id: i64, source: &str, title: &str, first_seen: i64) -> UnavailableRecord {
        UnavailableRecord {
            track_id,
            source: source.into(),
            source_title: Some(title.into()),
            reason: crate::sync_store::UnavailableReason::Removed,
            first_seen,
            last_seen: first_seen + 1,
            restored_at: None,
        }
    }

    #[test]
    fn a_parts_entries_are_its_mains_without_duplicates() {
        let mains = HashMap::from([(20, MainRef { id: 2, title: "hits".into() })]);
        let rows = vec![
            rec(1, "playlist:2", "hits", 50),
            rec(1, "playlist:20", "hits (1 of 1 - UBC)", 40),
            rec(3, "playlist:20", "hits (1 of 1 - UBC)", 30),
            rec(1, "likes", "", 10),
            rec(4, "playlist:9", "hits 2", 5),
        ];
        let out = fold_parts(rows, &mains);
        let keys: Vec<(i64, &str)> = out.iter().map(|r| (r.track_id, r.source.as_str())).collect();
        assert_eq!(keys, [(1, "playlist:2"), (3, "playlist:2"), (1, "likes"), (4, "playlist:9")]);
        assert_eq!(out[0].first_seen, 40, "the earliest sighting");
        assert_eq!(out[0].last_seen, 51);
        assert_eq!(out[1].source_title.as_deref(), Some("hits"), "named by the main");
        assert_eq!(out[3].source_title.as_deref(), Some("hits 2"), "another playlist is left alone");
        let same = vec![rec(1, "playlist:2", "hits", 5)];
        assert_eq!(fold_parts(same.clone(), &HashMap::new()), same);
    }

    #[test]
    fn reasons() {
        assert_eq!(Reason::from_stored(Some("blocked")), Reason::Blocked);
        assert_eq!(Reason::from_stored(Some("removed")), Reason::Removed);
        assert_eq!(Reason::from_stored(Some("??")), Reason::Removed);
        assert_eq!(Reason::from_stored(None), Reason::Removed);
        assert_eq!(Reason::Blocked.as_str(), "blocked");
    }

    /// CoreKitCLI `unavailable` checks "listed + removed = all like ids" and that removed
    /// tracks aren't listed; the classification is what guarantees it.
    #[test]
    fn likes_classification() {
        let liked = [1, 2, 3, 4, 5];
        // 1, 2, 4 came back (4 blocked), 3 and 5 confirmed gone, 9 gone but no longer liked.
        let check = classify_likes(&liked, [(1, false), (2, false), (4, true), (8, true)], &[5, 3, 9]);
        assert_eq!(check.removed, [5, 3]);
        assert_eq!(check.blocked, [4]);
        assert_eq!(check.found(), [5, 3, 4]);
        let listed = 3; // 1, 2 and the blocked 4 still list
        assert_eq!(listed + check.removed.len(), liked.len());
        assert!(status_means_missing(404) && status_means_missing(403));
        assert!(!status_means_missing(500) && !status_means_missing(429) && !status_means_missing(200));
    }

    /// The playlist half of CoreKitCLI `unavailable`: a live track and a removed one both
    /// leave the playlist; only the removed one is recorded, the live one forgotten.
    #[test]
    fn playlist_drop_resolution() {
        let (alive, gone, third) = (11, 22, 33);
        let dropped = playlist_drops(&[alive, gone], &[third]);
        assert_eq!(dropped, [alive, gone]);
        let missing = HashSet::from([gone]);
        let found = HashSet::from([alive, third]);
        assert_eq!(resolve_drop(gone, &missing, &found), DropOutcome::Record);
        assert_eq!(resolve_drop(alive, &missing, &found), DropOutcome::Forget);
        assert_eq!(resolve_drop(44, &missing, &found), DropOutcome::Keep);
        assert!(playlist_drops(&[1, 2], &[2, 1, 3]).is_empty());
        assert_eq!(playlist_drops(&[3, 1, 3, 2], &[]), [1, 2, 3]);
    }
}
