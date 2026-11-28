//! The play order (CoreKit `PlaybackQueue`): the platform player asks it for the current
//! track and advances it; the UI reads it for the queue view.
//!
//! Shuffle keeps what already played and reorders only what's ahead (`shuffle`), and
//! turning it off returns to the context's order at the current track, keeping tracks the
//! user queued by hand. Generic over the track type so any front end's rows can be queued.

use std::collections::{HashMap, HashSet};

use crate::shuffle::{self, ShuffleRng, Shuffleable};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

impl RepeatMode {
    /// The persisted raw value ("off", "all", "one"), as in Swift.
    pub fn as_str(self) -> &'static str {
        match self {
            RepeatMode::Off => "off",
            RepeatMode::All => "all",
            RepeatMode::One => "one",
        }
    }

    pub fn from_raw(raw: &str) -> Option<Self> {
        match raw {
            "off" => Some(RepeatMode::Off),
            "all" => Some(RepeatMode::All),
            "one" => Some(RepeatMode::One),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlaybackQueue<T> {
    /// Play order as it will actually play (shuffled when shuffle is on).
    tracks: Vec<T>,
    index: Option<usize>,
    is_shuffled: bool,
    pub repeat_mode: RepeatMode,
    /// Context order (unshuffled), for turning shuffle off again.
    base_tracks: Vec<T>,
    /// Where the queue came from: "likes", a playlist urn, "search:<q>"…
    context: String,
    /// Human label for the source ("Likes", playlist title…).
    context_title: String,
    rng: ShuffleRng,
}

impl<T: Shuffleable + Clone> Default for PlaybackQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Shuffleable + Clone> PlaybackQueue<T> {
    pub fn new() -> Self {
        Self::with_rng(ShuffleRng::from_entropy())
    }

    /// A queue whose shuffles come from `rng` (tests, reproducible orders).
    pub fn with_rng(rng: ShuffleRng) -> Self {
        Self {
            tracks: Vec::new(),
            index: None,
            is_shuffled: false,
            repeat_mode: RepeatMode::Off,
            base_tracks: Vec::new(),
            context: String::new(),
            context_title: String::new(),
            rng,
        }
    }

    pub fn tracks(&self) -> &[T] {
        &self.tracks
    }

    pub fn index(&self) -> Option<usize> {
        self.index
    }

    pub fn is_shuffled(&self) -> bool {
        self.is_shuffled
    }

    pub fn context(&self) -> &str {
        &self.context
    }

    pub fn context_title(&self) -> &str {
        &self.context_title
    }

    pub fn current(&self) -> Option<&T> {
        self.index.and_then(|i| self.tracks.get(i))
    }

    /// Tracks after the current one, in play order.
    pub fn up_next(&self) -> &[T] {
        match self.index {
            Some(i) if i + 1 < self.tracks.len() => &self.tracks[i + 1..],
            _ => &[],
        }
    }

    pub fn history(&self) -> &[T] {
        match self.index {
            Some(i) if i > 0 => &self.tracks[..i.min(self.tracks.len())],
            _ => &[],
        }
    }

    /// Start a new context. With shuffle on, `start` plays first and the rest is shuffled.
    /// `shuffle: None` keeps the current shuffle setting.
    pub fn play(
        &mut self,
        tracks: Vec<T>,
        start: usize,
        context: &str,
        title: &str,
        shuffle: Option<bool>,
        like_positions: Option<&HashMap<i64, usize>>,
    ) {
        self.base_tracks = tracks.clone();
        self.context = context.to_string();
        self.context_title = title.to_string();
        if let Some(on) = shuffle {
            self.is_shuffled = on;
        }
        if tracks.is_empty() {
            self.tracks.clear();
            self.index = None;
            return;
        }
        let start = if start < tracks.len() { start } else { 0 };
        if self.is_shuffled {
            let mut rest = tracks;
            let first = rest.remove(start);
            let mut order = vec![first.clone()];
            order.extend(shuffle::shuffled(&rest, like_positions, Some(&first), &mut self.rng));
            self.tracks = order;
            self.index = Some(0);
        } else {
            self.tracks = tracks;
            self.index = Some(start);
        }
    }

    /// Put back a saved queue exactly as it was (play order, shuffle flag, repeat).
    pub fn restore(
        &mut self,
        tracks: Vec<T>,
        index: usize,
        context: &str,
        title: &str,
        shuffled: bool,
        repeat_mode: RepeatMode,
    ) {
        self.index = (index < tracks.len()).then_some(index);
        self.base_tracks = tracks.clone();
        self.tracks = tracks;
        self.context = context.to_string();
        self.context_title = title.to_string();
        self.is_shuffled = shuffled;
        self.repeat_mode = repeat_mode;
    }

    pub fn set_shuffle(&mut self, on: bool, like_positions: Option<&HashMap<i64, usize>>) {
        if on == self.is_shuffled {
            return;
        }
        self.is_shuffled = on;
        let Some(cur) = self.current().cloned() else { return };
        let i = self.index.unwrap_or(0);
        if on {
            // Keep what already played; shuffle only what's ahead.
            let ahead = self.tracks.split_off(i + 1);
            let order = shuffle::shuffled(&ahead, like_positions, Some(&cur), &mut self.rng);
            self.tracks.extend(order);
        } else {
            // Back to context order, continuing after the current track.
            let base: HashSet<i64> = self.base_tracks.iter().map(Shuffleable::id).collect();
            let manual: Vec<T> = self.up_next().iter().filter(|t| !base.contains(&t.id())).cloned().collect();
            self.tracks = self.base_tracks.clone();
            if let Some(j) = self.tracks.iter().position(|t| t.id() == cur.id()) {
                self.index = Some(j);
                self.tracks.splice(j + 1..j + 1, manual);
            } else {
                self.tracks.insert(0, cur);
                self.index = Some(0);
            }
        }
    }

    /// Insert right after the current track (or start a "Queue" context).
    pub fn play_next(&mut self, new: Vec<T>) {
        match self.index {
            Some(i) => {
                let at = (i + 1).min(self.tracks.len());
                self.tracks.splice(at..at, new);
            }
            None => self.play(new, 0, "queue", "Queue", None, None),
        }
    }

    /// Append to the end of the queue (or start a "Queue" context).
    pub fn add_last(&mut self, new: Vec<T>) {
        if self.index.is_none() {
            self.play(new, 0, "queue", "Queue", None, None);
            return;
        }
        self.tracks.extend(new);
    }

    pub fn jump(&mut self, i: usize) {
        if i < self.tracks.len() {
            self.index = Some(i);
        }
    }

    /// Remove one entry (never the current one); it also leaves the context order.
    pub fn remove(&mut self, i: usize) {
        if i >= self.tracks.len() || Some(i) == self.index {
            return;
        }
        let removed = self.tracks.remove(i);
        self.base_tracks.retain(|t| t.id() != removed.id());
        if let Some(cur) = self.index {
            if i < cur {
                self.index = Some(cur - 1);
            }
        }
    }

    /// Drag-reorder within up-next: `source` are absolute indices in `tracks`, `destination`
    /// the insertion point before the move (SwiftUI's `move(fromOffsets:toOffset:)`).
    /// Out-of-range indices are ignored (Swift would trap).
    pub fn move_items(&mut self, source: &[usize], destination: usize) {
        let Some(cur) = self.index else { return };
        let current_id = self.tracks[cur].id();
        let mut src: Vec<usize> = source.iter().copied().filter(|&i| i < self.tracks.len()).collect();
        src.sort_unstable();
        src.dedup();
        let moving: Vec<T> = src.iter().map(|&i| self.tracks[i].clone()).collect();
        for &i in src.iter().rev() {
            self.tracks.remove(i);
        }
        let removed_before = src.iter().filter(|&&i| i < destination).count();
        let at = destination.saturating_sub(removed_before).min(self.tracks.len());
        self.tracks.splice(at..at, moving);
        self.index = self.tracks.iter().position(|t| t.id() == current_id);
    }

    /// Drop everything after the current track.
    pub fn clear_up_next(&mut self) {
        match self.index {
            Some(i) => self.tracks.truncate(i + 1),
            None => self.tracks.clear(),
        }
    }

    pub fn clear(&mut self) {
        self.tracks.clear();
        self.base_tracks.clear();
        self.index = None;
        self.context.clear();
        self.context_title.clear();
    }

    /// Advance honoring repeat. `None` at the end when repeat is off. Repeat One replays
    /// the track unless the user pressed Next, which then wraps like Repeat All.
    pub fn advance(&mut self, user_initiated: bool) -> Option<&T> {
        let i = self.index?;
        if self.tracks.is_empty() {
            return None;
        }
        if self.repeat_mode == RepeatMode::One && !user_initiated {
            return self.current();
        }
        if i + 1 < self.tracks.len() {
            self.index = Some(i + 1);
            return self.current();
        }
        if self.repeat_mode == RepeatMode::All || (self.repeat_mode == RepeatMode::One && user_initiated) {
            self.index = Some(0);
            return self.current();
        }
        None
    }

    pub fn back(&mut self) -> Option<&T> {
        if let Some(i) = self.index.filter(|&i| i > 0) {
            self.index = Some(i - 1);
        }
        self.current()
    }

    /// The track `advance(false)` would move to (for preloading).
    pub fn peek_next(&self) -> Option<&T> {
        let i = self.index?;
        if self.repeat_mode == RepeatMode::One {
            return None;
        }
        if i + 1 < self.tracks.len() {
            return self.tracks.get(i + 1);
        }
        if self.repeat_mode == RepeatMode::All {
            self.tracks.first()
        } else {
            None
        }
    }

    /// Append (radio/autoplay) without changing the context; skips tracks already queued.
    pub fn extend(&mut self, more: Vec<T>) {
        let have: HashSet<i64> = self.tracks.iter().map(Shuffleable::id).collect();
        self.tracks.extend(more.into_iter().filter(|t| !have.contains(&t.id())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shuffle::tests::{t, T};

    fn ids(v: &[T]) -> Vec<i64> {
        v.iter().map(|t| t.id).collect()
    }

    fn queue() -> PlaybackQueue<T> {
        PlaybackQueue::with_rng(ShuffleRng::seeded(7))
    }

    fn list(n: i64) -> Vec<T> {
        (0..n).map(|i| t(i, i % 20)).collect()
    }

    /// CoreKitCLI `shuffle`, queue half: shuffle on/off keeps the current track and the
    /// context order.
    #[test]
    fn swift_suite_queue() {
        let tracks = list(200);
        for seed in 0..20 {
            let mut q = PlaybackQueue::with_rng(ShuffleRng::seeded(seed));
            q.play(tracks.clone(), 10, "test", "", Some(true), None);
            assert_eq!(q.current().map(|t| t.id), Some(10), "shuffled play starts on the chosen track");
            q.advance(false);
            q.advance(false);
            let cur = q.current().unwrap().id;
            q.set_shuffle(false, None);
            assert!(
                q.current().map(|t| t.id) == Some(cur) && ids(q.tracks()) == ids(&tracks),
                "unshuffle restores context order at current"
            );
            q.play_next(vec![t(999, 1)]);
            assert_eq!(q.peek_next().map(|t| t.id), Some(999), "play next");
        }
    }

    #[test]
    fn shuffle_on_keeps_history() {
        let mut q = queue();
        q.play(list(30), 0, "c", "C", Some(false), None);
        q.jump(5);
        q.set_shuffle(true, None);
        assert_eq!(ids(q.history()), [0, 1, 2, 3, 4]);
        assert_eq!(q.current().unwrap().id, 5);
        let mut ahead = ids(q.up_next());
        ahead.sort();
        assert_eq!(ahead, (6..30).collect::<Vec<_>>());
        assert_ne!(ids(q.up_next()), (6..30).collect::<Vec<_>>());
    }

    #[test]
    fn unshuffle_keeps_manually_queued_tracks() {
        let mut q = queue();
        q.play(list(10), 3, "c", "C", Some(true), None);
        q.play_next(vec![t(500, 1)]);
        q.set_shuffle(false, None);
        assert_eq!(q.index(), Some(3));
        assert_eq!(ids(&q.tracks()[3..6]), [3, 500, 4]);
    }

    #[test]
    fn unshuffle_with_a_track_outside_the_context() {
        let mut q = queue();
        q.play(list(5), 0, "c", "C", Some(true), None);
        q.add_last(vec![t(77, 3)]);
        let n = q.tracks().len();
        q.jump(n - 1);
        q.set_shuffle(false, None);
        // Swift puts the current track first and drops the rest of the manual queue.
        assert_eq!(ids(q.tracks()), [77, 0, 1, 2, 3, 4]);
        assert_eq!(q.index(), Some(0));
    }

    #[test]
    fn play_handles_bad_start_and_empty() {
        let mut q = queue();
        q.play(list(3), 9, "c", "C", None, None);
        assert_eq!(q.index(), Some(0));
        q.play(vec![], 0, "e", "E", None, None);
        assert!(q.current().is_none() && q.tracks().is_empty());
        assert_eq!(q.context(), "e");
    }

    #[test]
    fn play_next_and_add_last_start_a_queue_context() {
        let mut q = queue();
        q.play_next(vec![t(1, 1), t(2, 2)]);
        assert_eq!((q.context(), q.context_title(), q.index()), ("queue", "Queue", Some(0)));
        let mut q = queue();
        q.add_last(vec![t(1, 1)]);
        assert_eq!(q.context(), "queue");
        q.add_last(vec![t(2, 2)]);
        assert_eq!(ids(q.tracks()), [1, 2]);
    }

    #[test]
    fn repeat_modes() {
        let mut q = queue();
        q.play(list(3), 2, "c", "C", Some(false), None);
        assert!(q.peek_next().is_none());
        assert!(q.advance(false).is_none(), "end of the list");
        q.repeat_mode = RepeatMode::All;
        assert_eq!(q.peek_next().unwrap().id, 0);
        assert_eq!(q.advance(false).unwrap().id, 0);
        q.repeat_mode = RepeatMode::One;
        assert!(q.peek_next().is_none());
        assert_eq!(q.advance(false).unwrap().id, 0, "repeat one replays");
        assert_eq!(q.advance(true).unwrap().id, 1, "next moves on");
        q.jump(2);
        assert_eq!(q.advance(true).unwrap().id, 0, "and wraps");
        assert_eq!(RepeatMode::from_raw("all"), Some(RepeatMode::All));
        assert_eq!(RepeatMode::One.as_str(), "one");
        assert_eq!(RepeatMode::from_raw("x"), None);
    }

    #[test]
    fn back_stops_at_the_start() {
        let mut q = queue();
        q.play(list(3), 1, "c", "C", Some(false), None);
        assert_eq!(q.back().unwrap().id, 0);
        assert_eq!(q.back().unwrap().id, 0);
        let mut empty = queue();
        assert!(empty.back().is_none() && empty.advance(true).is_none());
    }

    #[test]
    fn remove_never_the_current_and_shifts_the_index() {
        let mut q = queue();
        q.play(list(5), 2, "c", "C", Some(false), None);
        q.remove(2);
        assert_eq!(q.tracks().len(), 5);
        q.remove(0);
        assert_eq!((q.index(), q.current().unwrap().id), (Some(1), 2));
        q.remove(3);
        assert_eq!(ids(q.tracks()), [1, 2, 3]);
        // Removed tracks leave the context order too.
        q.set_shuffle(true, None);
        q.set_shuffle(false, None);
        assert_eq!(ids(q.tracks()), [1, 2, 3]);
    }

    #[test]
    fn move_items_like_swiftui() {
        let mut q = queue();
        q.play(list(6), 1, "c", "C", Some(false), None);
        q.move_items(&[4], 2); // 0 1 4 2 3 5
        assert_eq!(ids(q.tracks()), [0, 1, 4, 2, 3, 5]);
        q.move_items(&[2, 3], 6); // to the end
        assert_eq!(ids(q.tracks()), [0, 1, 3, 5, 4, 2]);
        q.move_items(&[1], 0); // moving the current track follows it
        assert_eq!((ids(q.tracks()), q.index()), (vec![1, 0, 3, 5, 4, 2], Some(0)));
        q.move_items(&[99], 0);
        assert_eq!(q.tracks().len(), 6);
    }

    #[test]
    fn clear_up_next_extend_and_clear() {
        let mut q = queue();
        q.play(list(5), 1, "c", "C", Some(false), None);
        q.clear_up_next();
        assert_eq!(ids(q.tracks()), [0, 1]);
        q.extend(vec![t(1, 1), t(7, 7), t(8, 8)]);
        assert_eq!(ids(q.tracks()), [0, 1, 7, 8]);
        q.clear();
        assert!(q.tracks().is_empty() && q.index().is_none() && q.context().is_empty());
        q.clear_up_next();
        assert!(q.tracks().is_empty());
    }

    #[test]
    fn restore_round_trip() {
        let mut q = queue();
        q.restore(list(4), 2, "likes", "Likes", true, RepeatMode::All);
        assert_eq!((q.current().unwrap().id, q.is_shuffled(), q.repeat_mode), (2, true, RepeatMode::All));
        q.restore(list(4), 9, "likes", "Likes", false, RepeatMode::Off);
        assert!(q.current().is_none());
    }
}
