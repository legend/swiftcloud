//! Player controller: runs the `Transport` against a backend and pushes the result into
//! the player bar. Lives on the UI thread; the engine talks back over a channel.
//!
//!   swiftcloud_core::Player ── PlayerEvent ──▶ channel ──invoke_from_event_loop──▶ pump()
//!   UI timer (4 Hz while playing) ── Player::state() ──▶ elapsed / waveform
//!
//! Without an engine (fixture mode, parity screenshots) `SimBackend` answers the same
//! effects with the events an engine would send and a wall clock, so the bar behaves the
//! same and nothing touches the network or an audio device.
//!
//! A media session (`media.rs`: MPRIS on Linux) sees every render as a `MediaState`, and
//! its commands (media keys, the desktop's player controls) arrive as `media_command`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::ComponentHandle;
use swiftcloud_core::eq::EqPreset;
use swiftcloud_core::model::Track;
use swiftcloud_core::stream::StreamResolver;
use swiftcloud_core::{Output, Player, PlayerEvent};

use crate::media::{MediaCommand, MediaRepeat, MediaSession, MediaState, MediaStatus, MediaTrack};
use crate::model;
use crate::pages::sound::Sound;
use crate::persist::Persist;
use crate::playback::{Effect, Repeat, Status, Transport};
use crate::AppWindow;

/// Position updates while playing. A waveform bar changes colour about once a second on a
/// three-minute track and the time once a second, so four a second keeps both on time (at
/// most a quarter second late) for a third of the wakeups and redraws of 80 ms.
const TICK: Duration = Duration::from_millis(250);
/// How long a toast stays (ToastCenter.show: errors linger a little longer, and one with a
/// button stays long enough to reach it).
const TOAST_INFO_FOR: Duration = Duration::from_millis(2500);
const TOAST_ERROR_FOR: Duration = Duration::from_millis(4500);
const TOAST_ACTION_FOR: Duration = Duration::from_secs(7);

fn toast_stay(error: bool, has_button: bool) -> Duration {
    if has_button {
        TOAST_ACTION_FOR
    } else if error {
        TOAST_ERROR_FOR
    } else {
        TOAST_INFO_FOR
    }
}
/// While playing, the saved position is refreshed this often (also on pause and exit).
const SAVE_EVERY: Duration = Duration::from_secs(15);

pub trait Backend {
    fn apply(&mut self, effect: &Effect, events: &mut Vec<PlayerEvent>);
    /// Events that arrived since the last call.
    fn poll(&mut self, events: &mut Vec<PlayerEvent>);
    /// Seconds into the loaded track.
    fn position(&self) -> f64;
    /// The track expected after the current one changed (None: no follower). Also
    /// called again after every load, since a load clears the engine's queued track.
    fn preload(&mut self, _next: Option<i64>) {}
    /// The equalizer (None: off). Takes effect on what's playing.
    fn set_eq(&mut self, preset: Option<EqPreset>);
    /// Whether anyone can hear it (the engine on an audio device).
    fn audible(&self) -> bool {
        false
    }
    /// Skip the leading silence of a newly loaded track.
    fn set_skip_silence(&mut self, on: bool);
    /// Speed, tuning and crossfade. Nothing to do without audio.
    fn set_sound(&mut self, _sound: Sound) {}
    /// Something the person must hear about (no device, no sound), once, as an error toast.
    fn take_notice(&mut self) -> Option<String> {
        None
    }
}

// ---------------------------------------------------------------- engine

pub struct EngineBackend {
    player: Player,
    /// Knows the imported local files and the downloads (neither needs an api-v2 page).
    resolver: Arc<StreamResolver>,
    events: Receiver<PlayerEvent>,
    audible: bool,
    /// The follower the queue wants now, and tracks already fetched for it. The engine's
    /// `set_next` takes a whole `Track`, fetched off the UI thread; every `set_next` is
    /// sent while holding this lock, so a slow fetch can't replace a newer choice.
    next: Arc<Mutex<Next>>,
}

#[derive(Default)]
struct Next {
    wanted: Option<i64>,
    fetched: HashMap<i64, Track>,
}

impl EngineBackend {
    /// `resolver` is built on the signed-in client; the download manager attaches to it to
    /// play downloads from disk.
    pub fn new(resolver: Arc<StreamResolver>, output: Output) -> Result<Self, String> {
        let audible = matches!(output, Output::Device);
        let player = Player::new(resolver.clone(), output).map_err(|e| e.to_string())?;
        let (tx, rx) = channel();
        // On the engine thread: queue the event and wake the UI thread. The closure
        // holds a channel, never the Player (that would keep the engine alive).
        player.set_event_handler(move |e| {
            if tx.send(e).is_ok() {
                let _ = slint::invoke_from_event_loop(wake);
            }
        });
        Ok(Self { player, resolver, events: rx, audible, next: Arc::default() })
    }
}

impl Backend for EngineBackend {
    fn audible(&self) -> bool {
        self.audible
    }

    fn apply(&mut self, effect: &Effect, _: &mut Vec<PlayerEvent>) {
        match *effect {
            // Fetches the track from api-v2 on the engine's loader thread.
            Effect::Load { id, autoplay } => self.player.load_id(id, autoplay),
            Effect::Play => self.player.play(),
            Effect::Pause => self.player.pause(),
            Effect::Seek(s) => self.player.seek(s),
            Effect::Restart => self.player.restart(),
            Effect::Volume(v) => self.player.set_volume(v),
        }
    }

    fn poll(&mut self, events: &mut Vec<PlayerEvent>) {
        events.extend(self.events.try_iter());
    }

    fn position(&self) -> f64 {
        self.player.state().position
    }

    fn set_eq(&mut self, preset: Option<EqPreset>) {
        self.player.set_eq(preset);
    }

    fn set_sound(&mut self, sound: Sound) {
        self.player.set_tuning(sound.tuning);
        self.player.set_crossfade(sound.crossfade);
    }

    fn set_skip_silence(&mut self, on: bool) {
        self.player.set_skip_silence(on);
    }

    fn preload(&mut self, next: Option<i64>) {
        let mut n = self.next.lock().unwrap();
        n.wanted = next;
        let Some(id) = next else {
            self.player.set_next(None);
            return;
        };
        if let Some(track) = n.fetched.get(&id) {
            self.player.set_next(Some(track.clone()));
            return;
        }
        // Until the fetch lands nothing is queued; a failure just means no gapless
        // switch (the end of the track then loads it normally).
        self.player.set_next(None);
        let (player, shared, resolver) = (self.player.clone(), self.next.clone(), self.resolver.clone());
        // A download needs no page from SoundCloud (a taken-down track has none).
        std::thread::spawn(move || match resolver.track_for_playback(id) {
            Ok(track) => {
                let mut n = shared.lock().unwrap();
                if n.wanted == Some(id) {
                    player.set_next(Some(track.clone()));
                }
                n.fetched.insert(id, track);
            }
            Err(e) => swiftcloud_core::diag!("[player] next track {id}: {e}"),
        });
    }
}

// ---------------------------------------------------------------- simulated

/// The engine's event sequence without audio: loads open at once with the list's
/// duration and time runs on the wall clock.
pub struct SimBackend {
    durations: HashMap<i64, f64>,
    loaded: Option<(i64, f64)>,
    base: f64,
    since: Option<Instant>,
    /// The equalizer the engine would apply (nothing to process without audio).
    pub eq: Option<EqPreset>,
    /// Playing says there is no sound (a run that didn't ask for the simulation).
    pub warn: bool,
    notice: Option<String>,
}

impl SimBackend {
    pub fn new(durations: HashMap<i64, f64>) -> Self {
        Self { durations, loaded: None, base: 0.0, since: None, eq: None, warn: false, notice: None }
    }

    fn now(&self) -> f64 {
        let d = self.loaded.map_or(0.0, |l| l.1);
        let t = self.base + self.since.map_or(0.0, |s| s.elapsed().as_secs_f64());
        if d > 0.0 {
            t.min(d)
        } else {
            t
        }
    }
}

impl Backend for SimBackend {
    fn apply(&mut self, effect: &Effect, events: &mut Vec<PlayerEvent>) {
        match *effect {
            Effect::Load { id, autoplay } => {
                let duration = self.durations.get(&id).copied().unwrap_or(0.0);
                self.loaded = Some((id, duration));
                self.base = 0.0;
                self.since = None;
                events.push(PlayerEvent::Loading { track_id: id });
                events.push(PlayerEvent::Ready { track_id: id, duration, start: 0.0 });
                if autoplay {
                    if std::mem::take(&mut self.warn) {
                        self.notice = Some("Playback is simulated in this window: there is no sound.".into());
                    }
                    self.since = Some(Instant::now());
                    events.push(PlayerEvent::Playing);
                }
            }
            Effect::Play if self.loaded.is_some() && self.since.is_none() => {
                if self.loaded.is_some_and(|(_, d)| d > 0.0 && self.base >= d) {
                    self.base = 0.0;
                    events.push(PlayerEvent::Seeked { position: 0.0 });
                }
                self.since = Some(Instant::now());
                events.push(PlayerEvent::Playing);
            }
            Effect::Pause if self.since.is_some() => {
                self.base = self.now();
                self.since = None;
                events.push(PlayerEvent::Paused);
            }
            // The simulation has no silence to skip: the start is 0.
            Effect::Restart if self.loaded.is_some() => {
                self.base = 0.0;
                if self.since.is_some() {
                    self.since = Some(Instant::now());
                }
                events.push(PlayerEvent::Seeked { position: 0.0 });
            }
            Effect::Seek(s) if self.loaded.is_some() => {
                self.base = s;
                if self.since.is_some() {
                    self.since = Some(Instant::now());
                }
                events.push(PlayerEvent::Seeked { position: s });
            }
            _ => {}
        }
    }

    fn poll(&mut self, events: &mut Vec<PlayerEvent>) {
        if let (Some((id, d)), Some(_)) = (self.loaded, self.since) {
            if d > 0.0 && self.now() >= d {
                self.base = d;
                self.since = None;
                events.push(PlayerEvent::Ended { track_id: id });
            }
        }
    }

    fn position(&self) -> f64 {
        self.now()
    }

    fn set_eq(&mut self, preset: Option<EqPreset>) {
        self.eq = preset;
    }

    fn set_skip_silence(&mut self, _on: bool) {}

    fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }
}

// ---------------------------------------------------------------- controller

static LOG_EVENTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Print every engine event as `[play] …` (`--play`).
pub fn log_events(on: bool) {
    LOG_EVENTS.store(on, std::sync::atomic::Ordering::Relaxed);
}

thread_local! {
    /// The UI thread's controller, for `wake` (invoke_from_event_loop closures must be
    /// Send, so they can't carry the Rc themselves).
    static ACTIVE: RefCell<Weak<RefCell<Inner>>> = const { RefCell::new(Weak::new()) };
}

fn wake() {
    if let Some(inner) = ACTIVE.with(|a| a.borrow().upgrade()) {
        Controller(inner).pump();
    }
}

/// A media session's command, on the UI thread: the same transport actions as the bar.
pub fn media_command(command: MediaCommand) {
    let Some(inner) = ACTIVE.with(|a| a.borrow().upgrade()) else { return };
    Controller(inner).act(|t| match command {
        MediaCommand::PlayPause => t.toggle_play(),
        MediaCommand::Play if !t.playing() => t.toggle_play(),
        MediaCommand::Pause | MediaCommand::Stop if t.playing() => t.toggle_play(),
        MediaCommand::Play | MediaCommand::Pause | MediaCommand::Stop => vec![],
        MediaCommand::Next => t.next(),
        MediaCommand::Previous => t.previous(),
        MediaCommand::SeekBy(s) => t.seek_by(s),
        MediaCommand::SeekTo(s) if t.duration > 0.0 => t.seek_fraction((s / t.duration) as f32),
        MediaCommand::SeekTo(_) => vec![],
        MediaCommand::Volume(v) => t.set_volume(v as f32),
        MediaCommand::Shuffle(on) if on != t.shuffle => t.toggle_shuffle(),
        MediaCommand::Shuffle(_) => vec![],
        MediaCommand::Repeat(r) => {
            let want = match r {
                MediaRepeat::Off => Repeat::Off,
                MediaRepeat::One => Repeat::One,
                MediaRepeat::All => Repeat::All,
            };
            let mut fx = vec![];
            for _ in 0..3 {
                if t.repeat == want {
                    break;
                }
                fx.extend(t.cycle_repeat());
            }
            fx
        }
    });
}

/// What the controller tells main.rs (which owns the list and its rows).
pub trait View {
    /// The current track changed (list index, or None for the restored track): rebuild
    /// the bar's title / artwork / waveform.
    fn track_changed(&self, ui: &AppWindow, current: Option<usize>);
    /// Mark the playing row.
    fn row_state(&self, current: Option<usize>, playing: bool);
    /// The current track as a media session shows it.
    fn media_track(&self, _current: Option<usize>) -> Option<MediaTrack> {
        None
    }
    /// The play order or the current track changed (Up Next).
    fn queue_changed(&self, _transport: &Transport) {}
    /// A track started loading to play (the listening history records it).
    fn played(&self, _id: i64) {}
    /// A queue track's title, for the failure toasts.
    fn title_of(&self, _id: i64) -> Option<String> {
        None
    }
    /// Whether the current track runs through the equalizer changed: `open` (the engine
    /// has it) and `failed` (opening it failed) for the track at `current`.
    fn audio_changed(&self, _current: Option<usize>, _open: bool, _failed: bool) {}
    /// The lookup for similar tracks started or ended (Up Next's "Finding similar tracks…").
    fn finding_similar(&self, _on: bool) {}
}

pub struct Inner {
    pub transport: Transport,
    backend: Box<dyn Backend>,
    /// What the system's players count on with.
    speed: f64,
    view: Box<dyn View>,
    ui: slint::Weak<AppWindow>,
    timer: slint::Timer,
    toast_timer: slint::Timer,
    /// What the bar and rows last showed: (current row, playing).
    shown: (Option<usize>, Option<bool>),
    /// The track id the bar last showed.
    shown_id: Option<i64>,
    /// Saves the queue, position, modes and volume for the next launch (None: not saved).
    persist: Option<Persist>,
    saved: Option<SavedMark>,
    /// Last follower handed to `Backend::preload`.
    preloaded: Option<i64>,
    media: Option<Box<dyn MediaSession>>,
    /// The position jumped since the last publish (a seek).
    media_seeked: bool,
    /// The media session's track info, for this row.
    media_track: Option<(Option<usize>, Option<MediaTrack>)>,
    /// What Up Next last showed: (current row, order generation).
    shown_queue: Option<(Option<usize>, u64)>,
    shown_finding: bool,
    /// What the equalizer's status last showed: (track id, open, failed).
    shown_audio: Option<(Option<i64>, bool, bool)>,
    /// Fetches the tracks related to one (Autoplay at the queue's end); the answer comes
    /// back through `related_loaded` / `related_failed`.
    related: Option<Rc<dyn Fn(i64)>>,
}

/// What the saved queue was last written for.
#[derive(Clone, Debug, PartialEq)]
struct SavedMark {
    current: Option<i64>,
    generation: u64,
    shuffle: bool,
    repeat: Repeat,
    volume: f32,
    playing: bool,
    at: Option<Instant>,
}

impl SavedMark {
    fn of(t: &Transport, at: Option<Instant>) -> Self {
        Self {
            current: t.current_id(),
            generation: t.generation(),
            shuffle: t.shuffle,
            repeat: t.repeat,
            volume: t.volume,
            playing: t.playing(),
            at,
        }
    }

    /// Everything but the clock: a change here is saved right away.
    fn same_state(&self, other: &Self) -> bool {
        Self { at: None, ..self.clone() } == Self { at: None, ..other.clone() }
    }
}

#[derive(Clone)]
pub struct Controller(Rc<RefCell<Inner>>);

impl Controller {
    pub fn new(transport: Transport, backend: Box<dyn Backend>, view: Box<dyn View>, ui: &AppWindow) -> Self {
        let c = Controller(Rc::new(RefCell::new(Inner {
            transport,
            backend,
            speed: 1.0,
            view,
            ui: ui.as_weak(),
            timer: slint::Timer::default(),
            toast_timer: slint::Timer::default(),
            shown: (None, None),
            shown_id: None,
            persist: None,
            saved: None,
            preloaded: None,
            media: None,
            media_seeked: false,
            media_track: None,
            shown_queue: None,
            shown_finding: false,
            shown_audio: None,
            related: None,
        })));
        ACTIVE.with(|a| *a.borrow_mut() = Rc::downgrade(&c.0));
        // The engine starts at full gain: give it the restored volume.
        let v = c.0.borrow().transport.effective_volume();
        c.run(vec![Effect::Volume(v)]);
        c
    }

    /// Run a transport action (`|t| t.next()` …) and show the result.
    pub fn act(&self, f: impl FnOnce(&mut Transport) -> Vec<Effect>) {
        let fx = f(&mut self.0.borrow_mut().transport);
        self.run(fx);
    }

    /// Show the bar and the rows again from the current state (artwork landed; Up Next's
    /// covers follow `art-generation` on their own).
    pub fn redraw(&self) {
        {
            let mut inner = self.0.borrow_mut();
            inner.shown.1 = None;
        }
        self.render();
    }

    /// Publish to the system's media session (media keys, Now Playing) from now on.
    pub fn attach_media(&self, session: Box<dyn MediaSession>) {
        self.0.borrow_mut().media = Some(session);
        self.render();
    }

    /// Autoplay (the switch in Up Next / Now Playing / Settings): what the queue does at
    /// its end.
    pub fn set_autoplay(&self, on: bool) {
        self.0.borrow_mut().transport.autoplay = on;
    }

    /// Where the queue's end asks for related tracks. Without one (no engine) the queue
    /// simply stops.
    pub fn set_related_hook(&self, hook: impl Fn(i64) + 'static) {
        self.0.borrow_mut().related = Some(Rc::new(hook));
    }

    /// Related tracks of `for_id` arrived: they join the queue and play on.
    pub fn related_loaded(&self, for_id: i64, items: Vec<crate::playback::QueueItem>) {
        self.act(|t| t.finish_related(for_id, items));
    }

    /// The lookup failed: the queue stays at its end.
    pub fn related_failed(&self) {
        self.act(|t| t.cancel_related());
    }

    /// Start Station: the queue holds `for_id` alone and its related tracks are looked up
    /// ("Finding similar tracks…" in Up Next meanwhile).
    pub fn station_begun(&self, for_id: i64) {
        self.act(|t| {
            t.begin_station(for_id);
            vec![]
        });
    }

    /// Whether the station started from `for_id` still waits for its tracks.
    pub fn station_pending(&self, for_id: i64) -> bool {
        self.0.borrow().transport.station_pending(for_id)
    }

    /// The station's tracks arrived: they join the end of the queue; the track plays on.
    pub fn station_loaded(&self, for_id: i64, items: Vec<crate::playback::QueueItem>) {
        self.act(|t| {
            t.finish_station(for_id, items);
            vec![]
        });
    }

    /// The station's lookup failed or found nothing.
    pub fn station_failed(&self, for_id: i64) {
        self.act(|t| {
            t.cancel_station(for_id);
            vec![]
        });
    }

    /// The equalizer for the backend (the page's preset, None when off).
    pub fn set_eq(&self, preset: Option<EqPreset>) {
        self.0.borrow_mut().backend.set_eq(preset);
    }

    /// The Equalizer page's tuning, speed and crossfade.
    pub fn set_sound(&self, sound: Sound) {
        let inner = &mut *self.0.borrow_mut();
        // The system's players count from here on at the new speed.
        inner.media_seeked |= inner.speed != sound.tuning.speed;
        inner.speed = sound.tuning.speed;
        inner.backend.set_sound(sound);
    }

    /// Skip the leading silence of newly loaded tracks (Settings > Playback).
    pub fn set_skip_silence(&self, on: bool) {
        self.0.borrow_mut().backend.set_skip_silence(on);
    }

    /// Remember the player between launches from now on (what is restored now is not
    /// written back until something changes).
    pub fn set_persist(&self, persist: Persist) {
        let mut inner = self.0.borrow_mut();
        inner.saved = Some(SavedMark::of(&inner.transport, Some(Instant::now())));
        inner.persist = Some(persist);
    }

    /// Write the queue and position now and wait for the writer (the exit path).
    pub fn save_now(&self) {
        let inner = self.0.borrow();
        if let Some(p) = &inner.persist {
            if let Some(s) = inner.transport.session() {
                p.session(s);
            }
            p.volume(inner.transport.volume);
            p.flush();
        }
    }

    /// A confirmation (`ToastOverlay`: check mark, accent).
    pub fn show_toast(&self, text: &str) {
        self.show_toast_kind(text, false, "");
    }

    /// A failure (`isError: true`: red exclamation mark).
    pub fn show_error_toast(&self, text: &str) {
        self.show_toast_kind(text, true, "");
    }

    /// A failure with one button (Swift's toast action); `toast-action` is its click.
    pub fn show_toast_action(&self, text: &str, button: &str) {
        self.show_toast_kind(text, true, button);
    }

    /// The same with the confirmation look (a hand-off, not a failure).
    pub fn show_info_toast_action(&self, text: &str, button: &str) {
        self.show_toast_kind(text, false, button);
    }

    fn show_toast_kind(&self, text: &str, error: bool, button: &str) {
        let Some(ui) = self.0.borrow().ui.upgrade() else { return };
        ui.set_toast_error(error);
        ui.set_toast_button(button.into());
        ui.set_toast_text(text.into());
        let weak = ui.as_weak();
        let stay = toast_stay(error, !button.is_empty());
        self.0.borrow().toast_timer.start(slint::TimerMode::SingleShot, stay, move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_toast_text("".into());
                ui.set_toast_button("".into());
            }
        });
    }

    /// Apply effects, then feed whatever the backend answered back into the transport
    /// until it settles (an `Ended` can load the next track).
    fn run(&self, mut fx: Vec<Effect>) {
        let mut events = Vec::new();
        let mut played = Vec::new();
        for _ in 0..8 {
            {
                let mut inner = self.0.borrow_mut();
                let inner = &mut *inner;
                for e in &fx {
                    inner.backend.apply(e, &mut events);
                    if let Effect::Load { id, .. } = e {
                        inner.preloaded = None; // the engine dropped its queued track
                        played.push(*id);
                    }
                }
                inner.backend.poll(&mut events);
                fx.clear();
                for ev in events.drain(..) {
                    if LOG_EVENTS.load(std::sync::atomic::Ordering::Relaxed) {
                        swiftcloud_core::diag!("[play] {ev:?}");
                    }
                    inner.media_seeked |= matches!(ev, PlayerEvent::Seeked { .. });
                    // The engine went on to the queued track by itself.
                    if let PlayerEvent::TrackChanged { track_id, .. } = ev {
                        played.push(track_id);
                    }
                    fx.extend(inner.transport.on_event(&ev));
                }
            }
            if fx.is_empty() {
                break;
            }
        }
        {
            let mut inner = self.0.borrow_mut();
            let next = inner.transport.preload_candidate();
            if inner.preloaded != next {
                inner.preloaded = next;
                inner.backend.preload(next);
            }
        }
        // The views and the lookup run with nothing borrowed: they may call back in.
        if !played.is_empty() {
            let inner = self.0.borrow();
            played.iter().for_each(|&id| inner.view.played(id));
        }
        let (wanted, hook) = {
            let mut inner = self.0.borrow_mut();
            (inner.transport.take_related_request(), inner.related.clone())
        };
        match (wanted, hook) {
            (Some(id), Some(hook)) => hook(id),
            (Some(_), None) => self.act(|t| t.cancel_related()),
            _ => {}
        }
        self.render();
    }

    /// New engine events (woken from the engine thread) or a timer tick.
    fn pump(&self) {
        {
            let mut inner = self.0.borrow_mut();
            let inner = &mut *inner;
            let p = inner.backend.position();
            inner.transport.tick(p);
        }
        self.run(vec![]);
    }

    fn render(&self) {
        let (error, ui) = {
            let mut inner = self.0.borrow_mut();
            let e = inner.transport.take_error();
            (e, inner.ui.upgrade())
        };
        let Some(ui) = ui else { return };
        if let Some(f) = error {
            // Engine messages never carry tokens or signed URLs (swiftcloud_core::Error).
            swiftcloud_core::diag!("[player] {}", f.message);
            let title = f.id.and_then(|id| self.0.borrow().view.title_of(id)).unwrap_or_else(|| "Track".into());
            let what = if f.skipped { "Skipped" } else { "Couldn't play" };
            self.show_error_toast(&format!("{what} “{title}”: {}", f.message));
        }
        let notice = self.0.borrow_mut().backend.take_notice();
        if let Some(notice) = notice {
            self.show_error_toast(&notice);
        }
        let mut inner = self.0.borrow_mut();
        let inner = &mut *inner;
        let t = &inner.transport;
        let current = t.current();
        // A new queue can put another track at the same row index: compare ids too.
        let moved = inner.shown.0 != current || inner.shown_id != t.current_id();
        if moved || inner.shown.1.is_none() {
            inner.view.track_changed(&ui, current);
        }
        if moved || inner.shown != (current, Some(t.playing())) {
            inner.view.row_state(current, t.playing());
            inner.shown = (current, Some(t.playing()));
        }
        inner.shown_id = t.current_id();
        let queue = Some((current, t.generation()));
        if inner.shown_queue != queue {
            inner.view.queue_changed(t);
            inner.shown_queue = queue;
        }
        let (open, failed) = t.engine_track();
        if inner.shown_audio != Some((t.current_id(), open, failed)) {
            inner.shown_audio = Some((t.current_id(), open, failed));
            inner.view.audio_changed(current, open, failed);
        }
        let finding = t.finding_similar();
        if inner.shown_finding != finding {
            inner.shown_finding = finding;
            inner.view.finding_similar(finding);
        }
        let mut now = ui.get_now();
        let before = now.clone();
        now.playing = t.playing();
        now.shuffle = t.shuffle;
        now.repeat_mode = t.repeat.index();
        now.muted = t.muted;
        now.volume = t.volume;
        // The position goes apart from `now`: a tick changes only these two.
        let progress = t.progress();
        if ui.get_now_progress() != progress {
            ui.set_now_progress(progress);
        }
        let elapsed: slint::SharedString = model::time((t.position * 1000.0) as i64).into();
        if ui.get_now_elapsed() != elapsed {
            ui.set_now_elapsed(elapsed);
        }
        if t.duration > 0.0 {
            now.duration = model::time((t.duration * 1000.0).round() as i64).into();
            now.duration_ms = (t.duration * 1000.0).round() as i32;
        }
        if now != before {
            ui.set_now(now);
        }
        if let Some(media) = &inner.media {
            // Another queue can put another track at the same row: compare ids too.
            let id = t.current_id();
            let stale = |(row, track): &(Option<usize>, Option<MediaTrack>)| {
                *row != current || track.as_ref().is_some_and(|t| Some(t.id) != id)
            };
            if inner.media_track.as_ref().is_none_or(stale) {
                inner.media_track = Some((current, inner.view.media_track(current)));
            }
            let track = inner.media_track.as_ref().and_then(|(_, t)| t.clone());
            let state = MediaState {
                status: if t.playing() {
                    MediaStatus::Playing
                } else if track.is_some() {
                    MediaStatus::Paused
                } else {
                    MediaStatus::Stopped
                },
                track,
                duration: t.duration,
                position: t.position,
                volume: f64::from(t.volume),
                shuffle: t.shuffle,
                repeat: match t.repeat {
                    Repeat::Off => MediaRepeat::Off,
                    Repeat::One => MediaRepeat::One,
                    Repeat::All => MediaRepeat::All,
                },
                audible: inner.backend.audible(),
                speed: if inner.backend.audible() { inner.speed } else { 1.0 },
            };
            media.publish(&state, std::mem::take(&mut inner.media_seeked));
        }
        if let (Some(persist), Some(saved)) = (&inner.persist, &mut inner.saved) {
            let now = SavedMark::of(t, saved.at);
            let changed = !now.same_state(saved);
            // The position moves without a state change: refresh it now and then while
            // playing (a stop is a state change, so it is written too).
            let stale = now.playing && saved.at.is_none_or(|at| at.elapsed() >= SAVE_EVERY);
            if changed || stale {
                if let Some(s) = t.session() {
                    persist.session(s);
                }
                if now.volume != saved.volume {
                    persist.volume(now.volume);
                }
                *saved = SavedMark::of(t, Some(Instant::now()));
            }
        }
        // Tick only while time moves (or a load is outstanding).
        let running = matches!(t.status, Status::Playing | Status::Loading);
        if running && !inner.timer.running() {
            inner.timer.start(slint::TimerMode::Repeated, TICK, wake);
        } else if !running && inner.timer.running() {
            inner.timer.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_toast_with_a_button_stays_long_enough_to_reach_it() {
        assert_eq!(super::toast_stay(true, true), std::time::Duration::from_secs(7));
        assert_eq!(super::toast_stay(false, true), std::time::Duration::from_secs(7));
        assert_eq!(super::toast_stay(true, false), std::time::Duration::from_millis(4500));
        assert_eq!(super::toast_stay(false, false), std::time::Duration::from_millis(2500));
    }

    use super::*;
    use crate::playback::QueueItem;

    #[test]
    fn sim_answers_like_the_engine() {
        let mut sim = SimBackend::new(HashMap::from([(5, 2.0)]));
        let mut t = Transport::new(vec![QueueItem { id: 5, duration: 2.0, artist: 5, local: false }], None);
        let mut ev = Vec::new();
        for e in t.play_index(0) {
            sim.apply(&e, &mut ev);
        }
        for e in ev.drain(..) {
            assert!(t.on_event(&e).is_empty());
        }
        assert_eq!(t.status, Status::Playing);
        for e in t.toggle_play() {
            sim.apply(&e, &mut ev);
        }
        assert!(matches!(ev[..], [PlayerEvent::Paused]));
        t.on_event(&ev.remove(0));
        assert!(!t.playing());
        // Seek near the end and play through: Ended, then (repeat off) stopped.
        for e in t.seek_fraction(0.99).into_iter().chain(t.toggle_play()) {
            sim.apply(&e, &mut ev);
        }
        std::thread::sleep(Duration::from_millis(60));
        sim.poll(&mut ev);
        assert!(matches!(ev.last(), Some(PlayerEvent::Ended { track_id: 5 })), "{ev:?}");
        for e in ev.drain(..) {
            t.on_event(&e);
        }
        assert_eq!(t.status, Status::Ended);
    }

    #[test]
    fn a_simulation_nobody_asked_for_says_so_once_when_played() {
        let play = Effect::Load { id: 5, autoplay: true };
        for warn in [true, false] {
            let mut sim = SimBackend::new(HashMap::new());
            sim.warn = warn;
            assert_eq!(sim.take_notice(), None, "nothing before a play");
            sim.apply(&play, &mut Vec::new());
            assert_eq!(sim.take_notice().is_some(), warn);
            sim.apply(&play, &mut Vec::new());
            assert_eq!(sim.take_notice(), None);
        }
    }

    #[test]
    fn sim_keeps_the_equalizer() {
        let mut sim = SimBackend::new(HashMap::new());
        let bass = EqPreset::bass_boost();
        sim.set_eq(Some(bass.clone()));
        assert_eq!(sim.eq.as_ref(), Some(&bass));
        assert_eq!((bass.bands[0].frequency, bass.bands[0].gain_db, bass.preamp_db), (65.0, 9.0, 0.0));
        sim.set_eq(None);
        assert!(sim.eq.is_none());
    }
}
