//! Transport state behind the player bar: the play queue (the current list), shuffle /
//! repeat, and how engine `PlayerEvent`s map onto what the bar shows. Pure (no Slint,
//! no threads), so it is unit-tested with fake events; `controller` runs it against the
//! engine or, without one, a simulated clock.
//!
//! Shuffle is the Mac app's SmartShuffle (`swiftcloud_core::shuffle`): recent likes weigh
//! more, and a track by the previous track's artist swaps with a later one by someone
//! else.
//!
//! Every user action returns the `Effect`s for the backend. State that only the engine
//! knows (loading finished, playing, ended, errors) changes when its event arrives, so
//! the bar never shows a state the engine didn't reach.

use std::collections::HashMap;

use swiftcloud_core::cache::SavedSession;
use swiftcloud_core::playback_queue::RepeatMode;
use swiftcloud_core::shuffle::{self, ShuffleRng, Shuffleable};
use swiftcloud_core::PlayerEvent;

/// Restart the track instead of going back when "previous" comes later than this, counted
/// from where its audio begins (so a second press right after a restart goes back).
const RESTART_AFTER: f64 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
    Off,
    All,
    One,
}

impl Repeat {
    /// The player bar's `repeat-mode`: 0 off, 1 all, 2 one.
    pub fn index(self) -> i32 {
        match self {
            Repeat::Off => 0,
            Repeat::All => 1,
            Repeat::One => 2,
        }
    }

    /// The engine's persisted mode (`player.session`'s repeatMode).
    pub fn mode(self) -> RepeatMode {
        match self {
            Repeat::Off => RepeatMode::Off,
            Repeat::All => RepeatMode::All,
            Repeat::One => RepeatMode::One,
        }
    }

    pub fn from_mode(mode: RepeatMode) -> Self {
        match mode {
            RepeatMode::Off => Repeat::Off,
            RepeatMode::All => Repeat::All,
            RepeatMode::One => Repeat::One,
        }
    }

    fn cycled(self) -> Self {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Loading,
    Playing,
    Paused,
    Ended,
    Failed,
}

/// What the transport asks the backend to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Load {
        id: i64,
        autoplay: bool,
    },
    Play,
    Pause,
    /// Absolute seconds.
    Seek(f64),
    /// The track again from where its audio begins (past a skipped leading silence).
    Restart,
    /// Effective gain (0 while muted).
    Volume(f32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueueItem {
    pub id: i64,
    /// Seconds (list metadata; the engine's `Ready` replaces it).
    pub duration: f64,
    /// Who the shuffle keeps apart: the uploader's id, else the track's own
    /// (CoreKit's `user?.id ?? userID ?? id`).
    pub artist: i64,
    /// A file on this computer: it has no related tracks to continue with.
    pub local: bool,
}

/// Why a track didn't play, for the toast (the controller finds the title).
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub id: Option<i64>,
    pub message: String,
    /// The player moved on by itself (`Skipped “…”`) instead of stopping (`Couldn't play`).
    pub skipped: bool,
}

/// A track that can't play is skipped; after this many in a row the player stops
/// instead of churning (`Player.handleFailure`).
const MAX_FAILURES: u8 = 3;

/// A queue row as the shuffle sees it (its index into `items`).
#[derive(Clone)]
struct Slot {
    index: usize,
    id: i64,
    artist: i64,
}

impl Shuffleable for Slot {
    fn id(&self) -> i64 {
        self.id
    }
    fn artist_key(&self) -> i64 {
        self.artist
    }
}

pub struct Transport {
    items: Vec<QueueItem>,
    /// Play order: indices into `items`, identity or shuffled (current first).
    order: Vec<usize>,
    /// Position of the current track in `order`.
    cursor: Option<usize>,
    /// Shown in the bar at launch but not part of the list (the restored track).
    restored: Option<QueueItem>,
    /// The backend has the current track (a launch-restored one isn't loaded yet).
    loaded: bool,
    /// Play was asked for: the button shows pause while loading.
    want_play: bool,
    pub status: Status,
    pub position: f64,
    /// Where the current track's audio begins (past a skipped leading silence).
    start: f64,
    pub duration: f64,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub volume: f32,
    pub muted: bool,
    /// Latest failure, until taken for display.
    error: Option<Failure>,
    /// Plays in a row that failed (reset when one plays).
    failures: u8,
    /// Keep playing similar tracks when the queue ends (`Player.autoplay`).
    pub autoplay: bool,
    /// The queue ended: the controller should fetch tracks related to this one.
    related_wanted: Option<i64>,
    /// Waiting for related tracks of this one (Up Next shows "Finding similar tracks…").
    finding: Option<i64>,
    /// A station's related tracks of this one are on their way (`Player.isLoadingRadio`):
    /// they only join the queue, the track keeps playing.
    station: Option<i64>,
    rng: ShuffleRng,
    /// Track id → position in Liked Tracks (newest 0): the shuffle's recency weights.
    like_positions: HashMap<i64, usize>,
    /// Bumped whenever the play order changes (Up Next re-reads it).
    generation: u64,
    /// Where the queue came from ("likes", a playlist key…) and its Up Next title:
    /// saved with the queue.
    pub context: String,
    pub context_title: String,
}

impl Transport {
    pub fn new(items: Vec<QueueItem>, restored: Option<QueueItem>) -> Self {
        let n = items.len();
        let mut t = Self {
            items,
            order: (0..n).collect(),
            cursor: None,
            restored: None,
            loaded: false,
            want_play: false,
            status: Status::Idle,
            position: 0.0,
            start: 0.0,
            duration: 0.0,
            shuffle: false,
            repeat: Repeat::Off,
            volume: 1.0,
            muted: false,
            error: None,
            failures: 0,
            autoplay: true,
            related_wanted: None,
            finding: None,
            station: None,
            rng: ShuffleRng::from_entropy(),
            like_positions: HashMap::new(),
            generation: 0,
            context: "likes".into(),
            context_title: "Liked Tracks".into(),
        };
        if let Some(r) = restored {
            t.duration = r.duration;
            match t.items.iter().position(|it| it.id == r.id) {
                Some(i) => t.cursor = Some(i),
                None => t.restored = Some(r),
            }
        }
        t
    }

    /// A saved queue put back as it was: `items` in play order with `cursor` current,
    /// paused at `position` (nothing is loaded until Play). Shuffle only sets the mode:
    /// the order stays the saved one.
    pub fn from_session(items: Vec<QueueItem>, cursor: usize, position: f64, saved: &SavedSession) -> Self {
        let mut t = Self::new(items, None);
        t.cursor = (cursor < t.items.len()).then_some(cursor);
        if let Some(i) = t.current() {
            t.duration = t.items[i].duration;
            t.position = if t.duration > 0.0 { position.clamp(0.0, t.duration) } else { position.max(0.0) };
        }
        t.shuffle = saved.shuffle();
        t.repeat = Repeat::from_mode(saved.repeat());
        t.context = saved.context.clone();
        t.context_title = saved.title.clone();
        t
    }

    /// The queue for `player.session`: the play order with the current track and the
    /// position. None while nothing from the list is current.
    pub fn session(&self) -> Option<SavedSession> {
        let cursor = self.cursor?;
        let order: Vec<i64> = self.order.iter().map(|&i| self.items[i].id).collect();
        SavedSession::around(
            &order,
            cursor,
            self.position,
            &self.context,
            &self.context_title,
            self.shuffle,
            self.repeat.mode(),
        )
    }

    /// Deterministic shuffles (tests).
    #[cfg(test)]
    fn with_seed(mut self, seed: u64) -> Self {
        self.rng = ShuffleRng::seeded(seed);
        self
    }

    /// Liked Tracks' order (newest first), for the shuffle's weights.
    pub fn set_like_positions(&mut self, liked: impl IntoIterator<Item = i64>) {
        self.like_positions = liked.into_iter().enumerate().map(|(i, id)| (id, i)).collect();
    }

    /// Index into the list of the current track (None: nothing, or the restored track).
    pub fn current(&self) -> Option<usize> {
        self.cursor.map(|c| self.order[c])
    }

    pub fn current_id(&self) -> Option<i64> {
        match self.current() {
            Some(i) => Some(self.items[i].id),
            None => self.restored.as_ref().map(|r| r.id),
        }
    }

    /// The play button's state: playing, or loading with play asked for.
    pub fn playing(&self) -> bool {
        self.status == Status::Playing || (self.status == Status::Loading && self.want_play)
    }

    /// For the equalizer's status line: (the backend was given the current track, opening
    /// it failed). A launch-restored track is not open until it first plays.
    pub fn engine_track(&self) -> (bool, bool) {
        (self.loaded && self.current().is_some(), self.status == Status::Failed)
    }

    pub fn progress(&self) -> f32 {
        if self.duration > 0.0 {
            (self.position / self.duration).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }

    pub fn effective_volume(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.volume
        }
    }

    pub fn take_error(&mut self) -> Option<Failure> {
        self.error.take()
    }

    /// The track whose related tracks the controller should fetch now (once).
    pub fn take_related_request(&mut self) -> Option<i64> {
        self.related_wanted.take()
    }

    /// The lookup for similar tracks is running.
    pub fn finding_similar(&self) -> bool {
        self.finding.is_some() || self.station.is_some()
    }

    /// Start Station: the queue holds the one track and its related tracks are being looked up.
    pub fn begin_station(&mut self, for_id: i64) {
        self.station = Some(for_id);
    }

    /// Whether a station still waits for the related tracks of `for_id` (starting
    /// something else drops it).
    pub fn station_pending(&self, for_id: i64) -> bool {
        self.station == Some(for_id)
    }

    /// The station's related tracks arrived: the new ones go to the end of the queue
    /// (`PlaybackQueue.extend`); what plays is left alone.
    pub fn finish_station(&mut self, for_id: i64, items: Vec<QueueItem>) {
        if self.station != Some(for_id) {
            return;
        }
        self.station = None;
        let mut seen: std::collections::HashSet<i64> = self.items.iter().map(|it| it.id).collect();
        self.append(items.into_iter().filter(|it| seen.insert(it.id)).collect());
    }

    /// The station's lookup failed: the queue stays as it is.
    pub fn cancel_station(&mut self, for_id: i64) {
        if self.station == Some(for_id) {
            self.station = None;
        }
    }

    /// The queue has run out: with Autoplay on (and not on a local file) ask for tracks
    /// related to the last one and carry on with them (`Player.reachedEnd`); otherwise
    /// the player stops where it is.
    fn reached_end(&mut self, ended: bool) -> Vec<Effect> {
        // A launch-restored track isn't in the list (its queue isn't rebuilt at launch):
        // it still counts for Autoplay's lookup, or the end would just stop.
        let last =
            self.current().map(|i| &self.items[i]).or(self.restored.as_ref()).filter(|it| !it.local).map(|it| it.id);
        if let (true, Some(id)) = (self.autoplay, last) {
            self.related_wanted = Some(id);
            self.finding = Some(id);
        }
        if ended {
            self.status = Status::Ended;
            self.want_play = false;
            self.position = self.duration;
            vec![]
        } else if self.status == Status::Playing && self.finding.is_none() {
            vec![Effect::Pause]
        } else {
            vec![]
        }
    }

    /// Related tracks arrived for `for_id`: add the new ones to the end of the queue
    /// (`PlaybackQueue.extend`: the context stays) and play on with the first of them.
    pub fn finish_related(&mut self, for_id: i64, items: Vec<QueueItem>) -> Vec<Effect> {
        if self.finding != Some(for_id) {
            return vec![];
        }
        self.finding = None;
        let have: std::collections::HashSet<i64> = self.items.iter().map(|it| it.id).collect();
        let mut seen = have;
        self.append(items.into_iter().filter(|it| seen.insert(it.id)).collect());
        match self.upcoming(false) {
            Some(i) => self.go_to(i, true),
            None => self.stop_waiting(),
        }
    }

    /// The lookup failed or found nothing playable: the queue stays at its end.
    pub fn cancel_related(&mut self) -> Vec<Effect> {
        self.related_wanted = None;
        if self.finding.take().is_none() {
            return vec![];
        }
        self.stop_waiting()
    }

    fn stop_waiting(&mut self) -> Vec<Effect> {
        if self.status == Status::Playing {
            vec![Effect::Pause]
        } else {
            vec![]
        }
    }

    // ------------------------------------------------------------ queue

    /// The track that follows the current one (`wrap`: past the end of the list).
    /// The one place that decides "next" (the button, `Ended`, `preload_candidate`).
    pub fn upcoming(&self, wrap: bool) -> Option<usize> {
        if self.order.is_empty() {
            return None;
        }
        let next = match self.cursor {
            Some(c) if c + 1 < self.order.len() => c + 1,
            Some(_) if wrap => 0,
            Some(_) => return None,
            None => 0,
        };
        Some(self.order[next])
    }

    /// The track an `Ended` will load (None for repeat-one: that restarts in place).
    pub fn preload_candidate(&self) -> Option<i64> {
        if self.repeat == Repeat::One || !self.loaded {
            return None;
        }
        self.upcoming(self.repeat == Repeat::All).map(|i| self.items[i].id)
    }

    fn preceding(&self, wrap: bool) -> Option<usize> {
        match self.cursor {
            Some(c) if c > 0 => Some(self.order[c - 1]),
            Some(_) if wrap => self.order.last().copied(),
            _ => None,
        }
    }

    /// Make list index `i` current and load it.
    fn go_to(&mut self, i: usize, autoplay: bool) -> Vec<Effect> {
        self.cursor = self.order.iter().position(|&o| o == i);
        self.restored = None;
        self.finding = None;
        self.related_wanted = None;
        self.loaded = true;
        self.want_play = autoplay;
        self.status = Status::Loading;
        self.position = 0.0;
        self.start = 0.0;
        self.duration = self.items[i].duration;
        vec![Effect::Load { id: self.items[i].id, autoplay }]
    }

    fn slot(&self, index: usize) -> Slot {
        let it = &self.items[index];
        Slot { index, id: it.id, artist: it.artist }
    }

    /// A new play order: `first` (the track playing) leads, the rest is SmartShuffled
    /// after it (so the first pick avoids its artist too).
    fn reshuffle(&mut self, first: Option<usize>) {
        self.generation += 1;
        let rest: Vec<Slot> = (0..self.items.len()).filter(|&i| Some(i) != first).map(|i| self.slot(i)).collect();
        let after = first.map(|i| self.slot(i));
        let weights = (!self.like_positions.is_empty()).then_some(&self.like_positions);
        let shuffled = shuffle::shuffled(&rest, weights, after.as_ref(), &mut self.rng);
        self.order = first.into_iter().chain(shuffled.into_iter().map(|s| s.index)).collect();
        self.cursor = first.map(|_| 0);
    }

    // ------------------------------------------------------------ queue edits

    /// Changes when the order or the queued items change (not on a plain track change).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(test)]
    fn items(&self) -> &[QueueItem] {
        &self.items
    }

    /// List indices after the current track, in play order (Up Next).
    pub fn up_next(&self) -> Vec<usize> {
        let from = self.cursor.map_or(0, |c| c + 1);
        self.order.get(from..).map(<[usize]>::to_vec).unwrap_or_default()
    }

    /// Play another list (a page's tracks) from `start`, or from its first track in play
    /// order when None; `shuffle` switches shuffle on/off for it (None keeps the mode).
    pub fn replace(&mut self, items: Vec<QueueItem>, start: Option<usize>, shuffle: Option<bool>) -> Vec<Effect> {
        self.items = items;
        self.order = (0..self.items.len()).collect();
        self.cursor = None;
        self.finding = None;
        self.station = None;
        self.related_wanted = None;
        self.generation += 1;
        if let Some(s) = shuffle {
            self.shuffle = s;
        }
        let start = start.filter(|&i| i < self.items.len());
        if self.shuffle {
            self.reshuffle(start);
        }
        match start.or_else(|| self.order.first().copied()) {
            Some(i) => self.go_to(i, true),
            None => vec![],
        }
    }

    /// "Play Next": the tracks right after the current one.
    pub fn insert_next(&mut self, items: Vec<QueueItem>) {
        let at = self.cursor.map_or(0, |c| c + 1);
        let first = self.items.len();
        self.items.extend(items);
        let added: Vec<usize> = (first..self.items.len()).collect();
        self.order.splice(at..at, added);
        self.generation += 1;
    }

    /// "Add to Queue": the tracks at the end of the play order.
    pub fn append(&mut self, items: Vec<QueueItem>) {
        let first = self.items.len();
        self.items.extend(items);
        self.order.extend(first..self.items.len());
        self.generation += 1;
    }

    /// Up Next row `pos` (0 = the next track) becomes current and plays.
    pub fn jump(&mut self, pos: usize) -> Vec<Effect> {
        let at = self.cursor.map_or(0, |c| c + 1) + pos;
        match self.order.get(at) {
            Some(&i) => self.go_to(i, true),
            None => vec![],
        }
    }

    /// Up Next's "Remove from Queue": row `pos` leaves the play order.
    pub fn remove_up_next(&mut self, pos: usize) {
        let at = self.cursor.map_or(0, |c| c + 1) + pos;
        if at < self.order.len() {
            self.order.remove(at);
            self.generation += 1;
        }
    }

    /// Drag to reorder Up Next: row `from` (0 = the next track) moves to `gap`, counted
    /// among the upcoming rows (0 before the first, n after the last). The current track
    /// and what played before it stay where they are. False when nothing moved.
    pub fn move_up_next(&mut self, from: usize, gap: usize) -> bool {
        let base = self.cursor.map_or(0, |c| c + 1).min(self.order.len());
        let moved = crate::reorder::move_within(&mut self.order[base..], from, gap);
        if moved {
            self.generation += 1;
        }
        moved
    }

    /// Up Next's "Clear": nothing follows the current track.
    pub fn clear_up_next(&mut self) {
        let keep = self.cursor.map_or(0, |c| c + 1);
        self.order.truncate(keep);
        self.generation += 1;
    }

    // ------------------------------------------------------------ actions

    /// Double-click / play button on row `i` of the current queue: the current row
    /// toggles instead. (The pages play through `replace`; kept for the queue itself.)
    #[allow(dead_code)]
    pub fn play_index(&mut self, i: usize) -> Vec<Effect> {
        if i >= self.items.len() {
            return vec![];
        }
        if self.current() == Some(i) && self.loaded && self.status != Status::Failed {
            return self.toggle_play();
        }
        if self.shuffle {
            self.reshuffle(Some(i));
        }
        self.go_to(i, true)
    }

    /// Play / Shuffle of the whole queue: from its start, or in a new order.
    #[allow(dead_code)]
    pub fn play_all(&mut self, shuffled: bool) -> Vec<Effect> {
        self.shuffle = shuffled;
        if shuffled {
            self.reshuffle(None);
        } else {
            self.order = (0..self.items.len()).collect();
            self.generation += 1;
        }
        match self.order.first() {
            Some(&i) => self.go_to(i, true),
            None => vec![],
        }
    }

    pub fn toggle_play(&mut self) -> Vec<Effect> {
        if !self.loaded || matches!(self.status, Status::Idle | Status::Failed) {
            let Some(id) = self.current_id() else {
                return match self.upcoming(false) {
                    Some(i) => self.go_to(i, true),
                    None => vec![],
                };
            };
            // First play of the restored track (or a retry): load it where the bar is.
            let resume = self.position;
            self.loaded = true;
            self.want_play = true;
            self.status = Status::Loading;
            self.error = None;
            let mut fx = vec![Effect::Load { id, autoplay: true }];
            if resume > 0.0 {
                fx.push(Effect::Seek(resume)); // the engine applies it once open
            }
            return fx;
        }
        match self.status {
            Status::Playing => vec![Effect::Pause],
            Status::Loading => {
                self.want_play = !self.want_play;
                vec![if self.want_play { Effect::Play } else { Effect::Pause }]
            }
            _ => vec![Effect::Play],
        }
    }

    pub fn next(&mut self) -> Vec<Effect> {
        let autoplay = self.want_play || self.status == Status::Playing;
        match self.upcoming(self.repeat == Repeat::All) {
            Some(i) => self.go_to(i, autoplay),
            None if self.cursor.is_some() => self.reached_end(false),
            None => vec![],
        }
    }

    pub fn previous(&mut self) -> Vec<Effect> {
        if self.position - self.start > RESTART_AFTER || self.cursor.is_none() {
            return self.restart();
        }
        let autoplay = self.want_play || self.status == Status::Playing;
        match self.preceding(self.repeat == Repeat::All) {
            Some(i) => self.go_to(i, autoplay),
            None => self.restart(),
        }
    }

    /// Previous's restart and Repeat One: the track from its start — where its audio
    /// begins, so a skipped leading silence isn't played again (the engine knows where;
    /// its `Seeked` brings the position).
    fn restart(&mut self) -> Vec<Effect> {
        self.position = 0.0;
        if !self.loaded || self.status == Status::Failed {
            return vec![];
        }
        vec![Effect::Restart]
    }

    /// Waveform click / drag release: 0…1 of the track.
    pub fn seek_fraction(&mut self, f: f32) -> Vec<Effect> {
        self.seek_to(f64::from(f.clamp(0.0, 1.0)) * self.duration)
    }

    pub fn seek_by(&mut self, delta: f64) -> Vec<Effect> {
        self.seek_to(self.position + delta)
    }

    fn seek_to(&mut self, seconds: f64) -> Vec<Effect> {
        let max = if self.duration > 0.0 { self.duration } else { f64::MAX };
        self.position = seconds.clamp(0.0, max);
        // Not loaded yet: the position is kept and handed to the load (toggle_play).
        if !self.loaded || self.status == Status::Failed {
            return vec![];
        }
        vec![Effect::Seek(self.position)]
    }

    pub fn toggle_shuffle(&mut self) -> Vec<Effect> {
        self.shuffle = !self.shuffle;
        let current = self.current();
        if self.shuffle {
            self.reshuffle(current);
        } else {
            self.order = (0..self.items.len()).collect();
            self.cursor = current;
            self.generation += 1;
        }
        vec![]
    }

    pub fn set_shuffle(&mut self, on: bool) {
        if self.shuffle != on {
            self.toggle_shuffle();
        }
    }

    pub fn cycle_repeat(&mut self) -> Vec<Effect> {
        self.repeat = self.repeat.cycled();
        vec![]
    }

    /// The slider unmutes, like the Mac app.
    pub fn set_volume(&mut self, v: f32) -> Vec<Effect> {
        self.volume = v.clamp(0.0, 1.0);
        self.muted = false;
        vec![Effect::Volume(self.volume)]
    }

    pub fn step_volume(&mut self, delta: f32) -> Vec<Effect> {
        self.set_volume(self.volume + delta)
    }

    pub fn toggle_mute(&mut self) -> Vec<Effect> {
        self.muted = !self.muted;
        vec![Effect::Volume(self.effective_volume())]
    }

    // ------------------------------------------------------------ engine → bar

    /// Events about another track (a load that was superseded) are ignored.
    fn is_current(&self, id: i64) -> bool {
        self.current_id() == Some(id)
    }

    pub fn on_event(&mut self, event: &PlayerEvent) -> Vec<Effect> {
        match *event {
            PlayerEvent::Loading { track_id } if self.is_current(track_id) => {
                self.status = Status::Loading;
                self.error = None;
            }
            PlayerEvent::Ready { track_id, duration, start } if self.is_current(track_id) => {
                self.start = start;
                if duration > 0.0 {
                    self.duration = duration;
                }
                // The engine opens paused; `Playing` follows when autoplaying.
                self.status = Status::Paused;
            }
            PlayerEvent::Playing => {
                self.status = Status::Playing;
                self.want_play = true;
                self.failures = 0;
            }
            PlayerEvent::Paused => {
                self.status = Status::Paused;
                self.want_play = false;
            }
            PlayerEvent::Seeked { position } => self.position = position,
            PlayerEvent::Ended { track_id } if self.is_current(track_id) => {
                if self.repeat == Repeat::One {
                    let mut fx = self.restart();
                    fx.push(Effect::Play);
                    return fx;
                }
                return match self.upcoming(self.repeat == Repeat::All) {
                    Some(i) => self.go_to(i, true),
                    None => self.reached_end(true),
                };
            }
            // The engine moved on to the preloaded track by itself (no `Ended`): follow it
            // without loading. Not gapless means its own Loading/Ready/Playing follow.
            PlayerEvent::TrackChanged { previous, track_id, duration, start, gapless } if self.is_current(previous) => {
                let Some(i) = self.items.iter().position(|it| it.id == track_id) else { return vec![] };
                self.cursor = self.order.iter().position(|&o| o == i);
                self.position = start;
                self.start = start;
                self.duration = if duration > 0.0 { duration } else { self.items[i].duration };
                if gapless {
                    self.status = Status::Playing;
                    self.want_play = true;
                } else {
                    self.status = Status::Loading;
                }
            }
            PlayerEvent::Error { track_id, ref message } if track_id.is_none_or(|id| self.is_current(id)) => {
                self.status = Status::Failed;
                self.want_play = false;
                self.failures = self.failures.saturating_add(1);
                // Skip on (a track that can't play: DRM, removed, network) unless this is
                // the third in a row; at the end of the queue Autoplay may still continue.
                let more = self.upcoming(self.repeat == Repeat::All).is_some() || self.autoplay;
                let skip = self.failures < MAX_FAILURES && more && self.cursor.is_some();
                self.error = Some(Failure { id: self.current_id(), message: message.clone(), skipped: skip });
                if skip {
                    return match self.upcoming(self.repeat == Repeat::All) {
                        Some(i) => self.go_to(i, true),
                        None => self.reached_end(false),
                    };
                }
            }
            _ => {}
        }
        vec![]
    }

    /// Position from the backend (polled while playing).
    pub fn tick(&mut self, position: f64) {
        if self.loaded && matches!(self.status, Status::Playing | Status::Paused) {
            self.position = position;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: i64, duration: f64) -> QueueItem {
        QueueItem { id, duration, artist: id, local: false }
    }

    fn list(n: i64) -> Vec<QueueItem> {
        (0..n).map(|i| item(100 + i, 200.0)).collect()
    }

    /// Feeds the events an engine sends for a successful autoplay load.
    fn opened(t: &mut Transport, id: i64, duration: f64) {
        opened_at(t, id, duration, 0.0);
    }

    /// Opened with its audio starting at `start` (a skipped leading silence).
    fn opened_at(t: &mut Transport, id: i64, duration: f64, start: f64) {
        for e in [
            PlayerEvent::Loading { track_id: id },
            PlayerEvent::Ready { track_id: id, duration, start },
            PlayerEvent::Playing,
        ] {
            assert!(t.on_event(&e).is_empty());
        }
    }

    /// A waveform click on a track that isn't playing: load it, then the seek goes straight
    /// to the engine (which holds it until the track has opened).
    #[test]
    fn a_seek_right_after_a_load_reaches_the_engine() {
        let mut t = Transport::new(list(3), None);
        assert_eq!(t.play_index(2), vec![Effect::Load { id: 102, autoplay: true }]);
        let d = t.duration;
        assert!(d > 0.0);
        assert_eq!(t.seek_fraction(0.25), vec![Effect::Seek(d * 0.25)]);
    }

    #[test]
    fn play_row_loads_and_follows_engine_events() {
        let mut t = Transport::new(list(3), None);
        assert_eq!(t.play_index(1), vec![Effect::Load { id: 101, autoplay: true }]);
        assert_eq!(t.status, Status::Loading);
        assert!(t.playing(), "shows pause while loading to play");
        opened(&mut t, 101, 180.5);
        assert_eq!((t.status, t.duration, t.current()), (Status::Playing, 180.5, Some(1)));
        t.tick(90.25);
        assert!((t.progress() - 0.5).abs() < 1e-6);
        // The playing row's button pauses instead of reloading.
        assert_eq!(t.play_index(1), vec![Effect::Pause]);
        t.on_event(&PlayerEvent::Paused);
        assert!(!t.playing());
        assert_eq!(t.toggle_play(), vec![Effect::Play]);
    }

    #[test]
    fn a_saved_queue_comes_back_paused_where_it_was() {
        let saved = SavedSession {
            ids: vec![102, 100, 101],
            index: 1,
            elapsed: 61.5,
            context: "soundcloud:playlists:9".into(),
            title: "Mix".into(),
            shuffled: Some(true),
            repeat_mode: Some("all".into()),
        };
        let items = vec![item(102, 200.0), item(100, 200.0), item(101, 200.0)];
        let mut t = Transport::from_session(items, 1, saved.elapsed, &saved);
        assert_eq!((t.current_id(), t.current(), t.status), (Some(100), Some(1), Status::Idle));
        assert_eq!((t.position, t.duration, t.shuffle, t.repeat), (61.5, 200.0, true, Repeat::All));
        assert_eq!(t.up_next(), vec![2], "the saved order is the play order");
        assert!(!t.playing());
        // Play loads the track and seeks to where it was left.
        assert_eq!(t.toggle_play(), vec![Effect::Load { id: 100, autoplay: true }, Effect::Seek(61.5)]);
        // And what comes back out is what went in.
        t.status = Status::Paused;
        assert_eq!(t.session(), Some(saved));
    }

    #[test]
    fn a_restored_queue_moves_on_when_its_only_track_ends() {
        // The launch restore puts the saved track back as `restored` when the queue no
        // longer holds it; playing it loads it into the queue (go_to). A later `Ended`
        // must still find a follower (Autoplay asks for related tracks) instead of
        // hitting the `restored` branch's `upcoming(false) == None`.
        let mut t = Transport::new(vec![], Some(item(100, 50.0)));
        assert_eq!(t.current_id(), Some(100));
        assert_eq!(t.toggle_play(), vec![Effect::Load { id: 100, autoplay: true }]);
        opened(&mut t, 100, 50.0);
        t.on_event(&PlayerEvent::Ended { track_id: 100 });
        assert!(t.finding_similar(), "the related lookup runs");
        assert_eq!(t.take_related_request(), Some(100));
    }
    #[test]
    fn nothing_is_saved_before_a_track_is_current() {
        let mut t = Transport::new(list(3), None);
        assert!(t.session().is_none());
        t.context = "search:x".into();
        t.play_index(2);
        let s = t.session().unwrap();
        assert_eq!((s.ids, s.index, s.context.as_str()), (vec![100, 101, 102], 2, "search:x"));
    }

    #[test]
    fn stale_events_are_ignored() {
        let mut t = Transport::new(list(3), None);
        t.play_index(0);
        t.play_index(2);
        t.on_event(&PlayerEvent::Ready { track_id: 100, duration: 9.0, start: 0.0 });
        t.on_event(&PlayerEvent::Error { track_id: Some(100), message: "old".into() });
        assert_eq!((t.status, t.duration), (Status::Loading, 200.0));
        assert!(t.on_event(&PlayerEvent::Ended { track_id: 100 }).is_empty());
        assert_eq!(t.current(), Some(2));
    }

    #[test]
    fn errors_fail_softly_and_play_retries() {
        // Nothing to move on to (the last track, Autoplay off): it just stops.
        let mut t = Transport::new(list(1), None);
        t.autoplay = false;
        t.play_index(0);
        t.on_event(&PlayerEvent::Loading { track_id: 100 });
        assert!(t
            .on_event(&PlayerEvent::Error { track_id: Some(100), message: "network error: dns".into() })
            .is_empty());
        assert_eq!(t.status, Status::Failed);
        assert!(!t.playing());
        let failure = Failure { id: Some(100), message: "network error: dns".into(), skipped: false };
        assert_eq!(t.take_error(), Some(failure));
        assert_eq!(t.take_error(), None, "shown once");
        // Seeking a failed track only moves the bar; play reloads there.
        assert!(t.seek_fraction(0.5).is_empty());
        assert_eq!(t.toggle_play(), vec![Effect::Load { id: 100, autoplay: true }, Effect::Seek(100.0)]);
    }

    #[test]
    fn restored_track_loads_on_first_play() {
        let mut t = Transport::new(list(2), Some(item(7, 60.0)));
        assert_eq!((t.current(), t.current_id(), t.duration), (None, Some(7), 60.0));
        assert!(t.seek_fraction(0.25).is_empty(), "nothing loaded yet");
        assert_eq!(t.position, 15.0);
        assert_eq!(t.toggle_play(), vec![Effect::Load { id: 7, autoplay: true }, Effect::Seek(15.0)]);
        opened(&mut t, 7, 60.0);
        assert_eq!(t.status, Status::Playing);
        // Next from the restored track starts the list.
        assert_eq!(t.next(), vec![Effect::Load { id: 100, autoplay: true }]);
        // A restored track that is in the list is that row.
        let t = Transport::new(list(3), Some(item(102, 1.0)));
        assert_eq!(t.current(), Some(2));
    }

    #[test]
    fn ended_follows_repeat() {
        let mut t = Transport::new(list(2), None);
        t.play_index(1);
        opened(&mut t, 101, 200.0);
        assert_eq!(t.preload_candidate(), None, "last track, repeat off");
        // A gapless switch moves the cursor without a Load; the next follower is queued.
        t.repeat = Repeat::All;
        let changed =
            PlayerEvent::TrackChanged { previous: 101, track_id: 100, duration: 180.0, start: 0.0, gapless: true };
        assert!(t.on_event(&changed).is_empty());
        assert_eq!((t.current(), t.status, t.duration, t.position), (Some(0), Status::Playing, 180.0, 0.0));
        assert_eq!(t.preload_candidate(), Some(101));
        // Stale: a switch away from a track that is no longer current is ignored.
        let stale =
            PlayerEvent::TrackChanged { previous: 101, track_id: 100, duration: 1.0, start: 0.0, gapless: true };
        assert!(t.on_event(&stale).is_empty());
        assert_eq!(t.duration, 180.0);
        t.play_index(1);
        opened(&mut t, 101, 200.0);
        t.repeat = Repeat::Off;
        assert_eq!(t.preload_candidate(), None);
        t.repeat = Repeat::All;
        assert_eq!(t.preload_candidate(), Some(100));
        t.repeat = Repeat::One;
        assert_eq!(t.preload_candidate(), None, "repeat one restarts in place");
        t.repeat = Repeat::Off;
        // Off: the end of the list stops.
        assert!(t.on_event(&PlayerEvent::Ended { track_id: 101 }).is_empty());
        assert_eq!((t.status, t.progress()), (Status::Ended, 1.0));
        assert_eq!(t.toggle_play(), vec![Effect::Play], "replays the ended track");
        // All: wraps.
        t.cycle_repeat();
        assert_eq!(t.repeat, Repeat::All);
        assert_eq!(t.on_event(&PlayerEvent::Ended { track_id: 101 }), vec![Effect::Load { id: 100, autoplay: true }]);
        // One: restarts the same track.
        opened(&mut t, 100, 200.0);
        t.cycle_repeat();
        assert_eq!(t.on_event(&PlayerEvent::Ended { track_id: 100 }), vec![Effect::Restart, Effect::Play]);
        assert_eq!(t.current(), Some(0));
        t.cycle_repeat();
        assert_eq!(t.repeat, Repeat::Off);
    }

    /// A track whose silence was skipped starts seconds in: "previous" counts from there,
    /// so pressing it twice goes back (it restarted every time).
    #[test]
    fn previous_counts_from_where_the_audio_begins() {
        let mut t = Transport::new(list(3), None);
        t.play_index(0);
        opened(&mut t, 100, 200.0);
        t.next();
        opened_at(&mut t, 101, 200.0, 6.5);
        t.on_event(&PlayerEvent::Seeked { position: 6.5 });
        t.tick(7.0);
        assert_eq!(t.previous(), vec![Effect::Load { id: 100, autoplay: true }], "early: goes back");
        opened(&mut t, 100, 200.0);
        t.next();
        opened_at(&mut t, 101, 200.0, 6.5);
        t.tick(30.0);
        assert_eq!(t.previous(), vec![Effect::Restart], "late: restarts");
        assert_eq!(t.previous(), vec![Effect::Load { id: 100, autoplay: true }], "a second press goes back");
        opened(&mut t, 100, 200.0);
        t.next();
        opened_at(&mut t, 101, 200.0, 6.5);
        t.tick(30.0);
        t.previous();
        t.on_event(&PlayerEvent::Seeked { position: 6.5 });
        t.tick(7.5);
        assert_eq!(t.previous(), vec![Effect::Load { id: 100, autoplay: true }], "also once the restart landed");
        // A gapless switch carries the next track's start too.
        t.on_event(&PlayerEvent::TrackChanged {
            previous: 100,
            track_id: 101,
            duration: 200.0,
            start: 4.0,
            gapless: true,
        });
        t.tick(5.0);
        assert_eq!(t.previous(), vec![Effect::Load { id: 100, autoplay: true }]);
    }

    #[test]
    fn next_and_previous() {
        let mut t = Transport::new(list(3), None);
        t.play_index(0);
        opened(&mut t, 100, 200.0);
        assert_eq!(t.next(), vec![Effect::Load { id: 101, autoplay: true }]);
        opened(&mut t, 101, 200.0);
        t.tick(10.0);
        assert_eq!(t.previous(), vec![Effect::Restart], "late: restarts");
        t.on_event(&PlayerEvent::Seeked { position: 0.0 });
        assert_eq!(t.previous(), vec![Effect::Load { id: 100, autoplay: true }]);
        opened(&mut t, 100, 200.0);
        assert_eq!(t.previous(), vec![Effect::Restart], "first track, repeat off");
        // Paused: moving keeps it paused.
        t.on_event(&PlayerEvent::Paused);
        assert_eq!(t.next(), vec![Effect::Load { id: 101, autoplay: false }]);
        t.play_index(2);
        assert!(t.next().is_empty(), "end of list, repeat off");
        t.cycle_repeat();
        assert_eq!(t.next(), vec![Effect::Load { id: 100, autoplay: true }]);
    }

    #[test]
    fn shuffle_plays_every_track_once() {
        let mut t = Transport::new(list(8), None).with_seed(42);
        t.play_index(3);
        t.toggle_shuffle();
        assert_eq!(t.current(), Some(3), "the current track stays current");
        let mut seen = vec![3];
        while let Some(i) = t.upcoming(false) {
            t.next();
            seen.push(i);
        }
        seen.sort_unstable();
        assert_eq!(seen, (0..8).collect::<Vec<_>>());
        t.toggle_shuffle();
        assert_eq!(t.upcoming(false), t.current().map(|c| c + 1).filter(|&n| n < 8));
        // Header Shuffle: a new order from its first track, shuffle on.
        let fx = t.play_all(true);
        assert!(t.shuffle && t.cursor == Some(0));
        assert_eq!(fx, vec![Effect::Load { id: 100 + t.current().unwrap() as i64, autoplay: true }]);
        assert_eq!(t.play_all(false), vec![Effect::Load { id: 100, autoplay: true }]);
        assert!(!t.shuffle);
    }

    /// Same seed, same order as the engine's SmartShuffle, recent likes weighted.
    #[test]
    fn shuffle_is_the_apps_smart_shuffle() {
        let items: Vec<QueueItem> =
            (0..40).map(|i| QueueItem { id: 100 + i, duration: 1.0, artist: i % 5, local: false }).collect();
        let liked: Vec<i64> = items.iter().rev().map(|it| it.id).collect();
        let mut t = Transport::new(items.clone(), None).with_seed(7);
        t.set_like_positions(liked.iter().copied());
        t.play_all(true);
        let order: Vec<i64> = t.order.iter().map(|&i| items[i].id).collect();
        let slots: Vec<Slot> = (0..items.len()).map(|i| t.slot(i)).collect();
        let positions: HashMap<i64, usize> = liked.iter().enumerate().map(|(i, &id)| (id, i)).collect();
        let expected = shuffle::shuffled(&slots, Some(&positions), None, &mut ShuffleRng::seeded(7));
        assert_eq!(order, expected.iter().map(|s| s.id).collect::<Vec<_>>());
        // Five artists, eight tracks each: the spread pass keeps neighbours apart (only
        // the last few slots can run out of other artists, as in the Mac app).
        let artists: Vec<i64> = t.order.iter().map(|&i| items[i].artist).collect();
        assert!(artists[..artists.len() - 3].windows(2).all(|w| w[0] != w[1]), "{artists:?}");
        // Shuffling from a row: it stays first, the next pick is by someone else.
        let mut t = Transport::new(items.clone(), None).with_seed(9);
        t.play_index(12);
        t.toggle_shuffle();
        assert_eq!(t.current(), Some(12));
        let next = t.upcoming(false).unwrap();
        assert_ne!(items[next].artist, items[12].artist);
    }

    #[test]
    fn queue_edits() {
        let mut t = Transport::new(list(3), None);
        // Another page's list replaces the queue and starts at its row.
        let other: Vec<QueueItem> = (0..4).map(|i| item(500 + i, 60.0)).collect();
        let g = t.generation();
        assert_eq!(t.replace(other, Some(2), None), vec![Effect::Load { id: 502, autoplay: true }]);
        assert!(t.generation() > g);
        assert_eq!((t.current(), t.up_next()), (Some(2), vec![3]));
        // Play Next goes right after the current track, Add to Queue at the end.
        t.insert_next(vec![item(9, 1.0)]);
        t.append(vec![item(8, 1.0)]);
        let ids: Vec<i64> = t.up_next().iter().map(|&i| t.items()[i].id).collect();
        assert_eq!(ids, [9, 503, 8]);
        // Jumping to an Up Next row plays it; Clear leaves nothing after it.
        assert_eq!(t.jump(1), vec![Effect::Load { id: 503, autoplay: true }]);
        assert_eq!(t.up_next().len(), 1);
        t.clear_up_next();
        assert!(t.up_next().is_empty() && t.next().is_empty());
        // Shuffled replace: the chosen row first, every row once.
        let fx = t.replace(list(6), Some(4), Some(true));
        assert_eq!(fx, vec![Effect::Load { id: 104, autoplay: true }]);
        let mut seen = t.up_next();
        seen.push(4);
        seen.sort_unstable();
        assert_eq!(seen, (0..6).collect::<Vec<_>>());
        // No start: the first track in play order.
        assert_eq!(t.replace(list(2), None, Some(false)), vec![Effect::Load { id: 100, autoplay: true }]);
    }

    #[test]
    fn up_next_rows_move_and_leave() {
        let mut t = Transport::new(list(6), None);
        t.play_index(1);
        let ids = |t: &Transport| -> Vec<i64> { t.up_next().iter().map(|&i| t.items()[i].id).collect() };
        assert_eq!(ids(&t), [102, 103, 104, 105]);
        // Drag the first upcoming row below the third: it lands at index 2.
        let g = t.generation();
        assert!(t.move_up_next(0, 3));
        assert!(t.generation() > g);
        assert_eq!(ids(&t), [103, 104, 102, 105]);
        // The playing track and its past stay put.
        assert_eq!(t.current(), Some(1));
        // Up to the top, then onto its own slot (nothing happens).
        assert!(t.move_up_next(3, 0));
        assert_eq!(ids(&t), [105, 103, 104, 102]);
        let g = t.generation();
        assert!(!t.move_up_next(1, 1) && !t.move_up_next(1, 2) && !t.move_up_next(9, 0) && !t.move_up_next(0, 9));
        assert_eq!(t.generation(), g);
        // Remove from Queue drops one row; next() follows the new order.
        t.remove_up_next(1);
        assert_eq!(ids(&t), [105, 104, 102]);
        t.remove_up_next(9);
        assert_eq!(ids(&t), [105, 104, 102]);
        assert_eq!(t.next(), vec![Effect::Load { id: 105, autoplay: true }]);
        // Nothing playing: the whole order is Up Next.
        let mut t = Transport::new(list(3), None);
        assert!(t.move_up_next(2, 0));
        assert_eq!(ids(&t), [102, 100, 101]);
    }

    #[test]
    fn volume_and_mute() {
        let mut t = Transport::new(list(1), None);
        assert_eq!(t.set_volume(0.4), vec![Effect::Volume(0.4)]);
        assert_eq!(t.toggle_mute(), vec![Effect::Volume(0.0)]);
        assert_eq!(t.step_volume(0.1), vec![Effect::Volume(0.5)], "the slider unmutes");
        assert!(!t.muted);
        assert_eq!(t.set_volume(3.0), vec![Effect::Volume(1.0)]);
    }

    fn fail(t: &mut Transport, id: i64) -> Vec<Effect> {
        t.on_event(&PlayerEvent::Error { track_id: Some(id), message: "drm".into() })
    }

    #[test]
    fn a_track_that_cannot_play_is_skipped_but_three_in_a_row_stop() {
        let mut t = Transport::new(list(6), None);
        t.autoplay = false;
        t.play_index(0);
        // Two failures skip ahead and say so.
        assert_eq!(fail(&mut t, 100), vec![Effect::Load { id: 101, autoplay: true }]);
        let f = t.take_error().unwrap();
        assert_eq!((f.id, f.skipped), (Some(100), true));
        assert_eq!(fail(&mut t, 101), vec![Effect::Load { id: 102, autoplay: true }]);
        assert!(t.take_error().unwrap().skipped);
        // The third stops: "Couldn't play".
        assert!(fail(&mut t, 102).is_empty());
        assert_eq!((t.status, t.current_id()), (Status::Failed, Some(102)));
        assert_eq!(t.engine_track(), (true, true), "the equalizer's status: opened, and failed");
        assert!(!t.take_error().unwrap().skipped);
        // A track that plays starts the count again.
        t.play_index(3);
        opened(&mut t, 103, 100.0);
        assert_eq!(fail(&mut t, 103), vec![Effect::Load { id: 104, autoplay: true }]);
    }

    #[test]
    fn a_failure_at_the_end_skips_only_with_autoplay() {
        let mut t = Transport::new(list(1), None);
        t.autoplay = false;
        t.play_index(0);
        assert!(fail(&mut t, 100).is_empty());
        assert!(!t.take_error().unwrap().skipped);
        let mut t = Transport::new(list(1), None);
        t.play_index(0);
        // Autoplay: the skip asks for related tracks to continue with.
        assert!(fail(&mut t, 100).is_empty());
        assert!(t.take_error().unwrap().skipped);
        assert_eq!(t.take_related_request(), Some(100));
        assert!(t.finding_similar());
    }

    #[test]
    fn autoplay_continues_with_related_tracks_when_the_queue_ends() {
        let mut t = Transport::new(list(2), None);
        t.play_index(1);
        opened(&mut t, 101, 50.0);
        assert!(t.on_event(&PlayerEvent::Ended { track_id: 101 }).is_empty());
        assert_eq!(t.status, Status::Ended);
        assert_eq!(t.take_related_request(), Some(101));
        assert_eq!(t.take_related_request(), None, "asked once");
        assert!(t.finding_similar());
        // What is already queued is not added again; the first new one plays.
        let g = t.generation();
        let fx = t.finish_related(101, vec![item(100, 9.0), item(300, 9.0), item(301, 9.0)]);
        assert_eq!(fx, vec![Effect::Load { id: 300, autoplay: true }]);
        assert!(!t.finding_similar() && t.generation() > g);
        assert_eq!(t.up_next(), vec![3]);
        assert_eq!(t.items().len(), 4);
        // An answer nobody waits for (the queue changed meanwhile) is dropped.
        assert!(t.finish_related(101, vec![item(400, 1.0)]).is_empty());
        assert_eq!(t.items().len(), 4);
    }

    #[test]
    fn a_station_appends_related_tracks_and_keeps_playing() {
        let mut t = Transport::new(list(1), None);
        t.play_index(0);
        opened(&mut t, 100, 50.0);
        t.begin_station(100);
        assert!(t.finding_similar() && t.station_pending(100));
        // Duplicates of the queue are dropped; nothing else starts: the track plays on.
        t.finish_station(100, vec![item(100, 9.0), item(300, 9.0), item(301, 9.0), item(300, 9.0)]);
        assert!(!t.finding_similar() && !t.station_pending(100));
        assert_eq!(t.items().len(), 3);
        assert_eq!(t.up_next(), vec![1, 2]);
        assert_eq!(t.current(), Some(0));
        assert!(t.take_related_request().is_none());
        // Another station's answer, a late answer after a new queue, and a failure change nothing.
        t.begin_station(100);
        t.finish_station(7, vec![item(400, 1.0)]);
        assert_eq!(t.items().len(), 3);
        t.replace(list(2), Some(0), None);
        assert!(!t.finding_similar());
        t.finish_station(100, vec![item(400, 1.0)]);
        assert_eq!(t.items().len(), 2);
        t.begin_station(100);
        t.cancel_station(100);
        assert!(!t.finding_similar());
    }

    #[test]
    fn autoplay_off_local_files_and_other_queues_just_stop() {
        let mut t = Transport::new(list(1), None);
        t.autoplay = false;
        t.play_index(0);
        opened(&mut t, 100, 50.0);
        assert!(t.on_event(&PlayerEvent::Ended { track_id: 100 }).is_empty());
        assert_eq!((t.status, t.take_related_request(), t.finding_similar()), (Status::Ended, None, false));
        // A local file has no related tracks.
        let mut local = item(7, 30.0);
        local.local = true;
        let mut t = Transport::new(vec![local], None);
        t.play_index(0);
        opened(&mut t, 7, 30.0);
        t.on_event(&PlayerEvent::Ended { track_id: 7 });
        assert_eq!(t.take_related_request(), None);
    }

    #[test]
    fn next_at_the_end_asks_for_related_or_pauses() {
        let mut t = Transport::new(list(1), None);
        t.play_index(0);
        opened(&mut t, 100, 50.0);
        assert!(t.next().is_empty(), "the lookup runs; the track keeps playing meanwhile");
        assert_eq!(t.take_related_request(), Some(100));
        // Nothing found: it pauses where it is.
        assert_eq!(t.cancel_related(), vec![Effect::Pause]);
        assert!(!t.finding_similar());
        // With Autoplay off the end pauses at once.
        t.autoplay = false;
        assert_eq!(t.next(), vec![Effect::Pause]);
        assert_eq!(t.take_related_request(), None);
        // Starting something else cancels a pending lookup.
        t.autoplay = true;
        t.next();
        assert!(t.finding_similar());
        t.replace(list(2), Some(0), None);
        assert!(!t.finding_similar());
    }
}
