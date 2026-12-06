//! Playback transport: one engine thread owns the stream, the decoder and the
//! resampler and fills a lock-free ring; the audio callback (cpal, or a null sink for
//! tests) drains it, applying the EQ and volume. UIs drive a cheap, cloneable
//! [`Player`] handle from any thread: commands go over a channel, state is read with
//! [`Player::state`] and changes arrive as [`PlayerEvent`]s.
//!
//! ```text
//! UI ── Command ──▶ engine thread ── PCM (output rate, stereo) ──▶ ring ──▶ callback
//!        ◀── PlayerEvent / state ──┘  (HlsSource, resampler)   (EQ, volume, limiter)
//! ```
//!
//! The device is opened at its own default rate and format, so playing never
//! reconfigures it (the user's other audio apps keep their settings); sources at
//! another rate are resampled (rubato, FFT).
//!
//! Speed and tuning ([`Player::set_tuning`]) are the callback's first step: the ring holds
//! the tracks as they are, so positions stay seconds of the track at any speed.
//!
//! Crossfade ([`Player::set_crossfade`]): the preloaded track begins that long before the
//! current one's end, mixed as they go into the ring. The state follows where it begins.
//!
//! Gapless: with a next track queued ([`Player::set_next`]) the engine opens it (and
//! decodes its first block) while the current one still has [`PRELOAD_LEAD`] seconds
//! to decode, and when the current stream ends it keeps filling the ring from the
//! next one: the two meet at a sample boundary, nothing is inserted. The output
//! reaches that boundary up to a ring's length later; only then does the state switch
//! tracks and [`PlayerEvent::TrackChanged`] fire, so a UI follows what is heard.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rubato::{FftFixedInOut, Resampler};

use crate::eq::{BiquadCascade, EqPreset};
use crate::error::{Error, Result};
use crate::limiter::{self, Limiter};
use crate::model::Track;
use crate::source::{open_by_id, open_track, HlsSource, PcmBlock, Poll};
use crate::stream::StreamResolver;
use crate::tempo::{Tempo, Tuning};

/// Where audio goes.
#[derive(Clone, Copy, Debug)]
pub enum Output {
    /// The system's default output device (its default rate and format).
    Device,
    /// Discard audio, for tests: `realtime` paces it like a device, otherwise it
    /// consumes as fast as the engine produces. `sample_rate` exercises resampling.
    Null { sample_rate: u32, realtime: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackStatus {
    Idle,
    Loading,
    Playing,
    Paused,
    Ended,
    Failed,
}

/// Snapshot of the player, cheap to poll from a UI timer.
#[derive(Clone, Debug)]
pub struct PlayerState {
    pub status: PlaybackStatus,
    pub track: Option<Track>,
    /// Seconds into the track: what is heard now, i.e. what the callback has taken
    /// from the ring less [`output_latency`](Self::output_latency).
    pub position: f64,
    /// Seconds; the API duration of the loaded track.
    pub duration: f64,
    pub volume: f32,
    /// Active EQ (None: off).
    pub eq: Option<EqPreset>,
    /// Playing but starved (waiting for the network).
    pub buffering: bool,
    pub error: Option<String>,
    pub source_sample_rate: u32,
    pub output_sample_rate: u32,
    /// Times the output ran dry while playing.
    pub underruns: u64,
    /// Output limiter on ([`Player::set_limiter`]; on by default).
    pub limiter: bool,
    /// How far the limiter turned the output down in the last callback, dB (0: not).
    pub limiter_reduction_db: f32,
    /// Skip the leading silence of a newly opened track ([`Player::set_skip_silence`]; on by default).
    pub skip_silence: bool,
    /// Speed and tuning ([`Player::set_tuning`]).
    pub tuning: Tuning,
    /// Seconds ([`Player::set_crossfade`]); 0: off.
    pub crossfade: f64,
    /// Queued with [`Player::set_next`].
    pub next_track_id: Option<i64>,
    /// …and opened, ready to follow on without a gap.
    pub next_ready: bool,
    /// Seconds between the callback taking audio from the ring and it being heard: the
    /// limiter's look-ahead plus what the device reports for its own buffering.
    pub output_latency: f64,
}

#[derive(Clone, Debug)]
pub enum PlayerEvent {
    Loading {
        track_id: i64,
    },
    /// Stream opened; `duration` in seconds, `start` where its audio begins (past a
    /// skipped leading silence; what a restart goes back to).
    Ready {
        track_id: i64,
        duration: f64,
        start: f64,
    },
    Playing,
    Paused,
    Seeked {
        position: f64,
    },
    /// The track finished and nothing was queued after it (with a next track set,
    /// [`TrackChanged`](Self::TrackChanged) fires instead).
    Ended {
        track_id: i64,
    },
    Error {
        track_id: Option<i64>,
        message: String,
    },
    /// The queued next track is open and will follow without a gap.
    NextReady {
        track_id: i64,
    },
    /// Opening the queued next track failed. Nothing changes now: at the end of the
    /// current one the player still loads it normally (and that load reports its own
    /// error if it fails again).
    PreloadFailed {
        track_id: i64,
        message: String,
    },
    /// The output moved on to the queued track: `gapless` when it followed sample to
    /// sample; otherwise a normal load (with its own Loading/Ready/Playing events)
    /// follows. State and position now describe the new track; `start` is where its
    /// audio begins, as in [`Ready`](Self::Ready) (0 for a normal load: its `Ready` says).
    TrackChanged {
        previous: i64,
        track_id: i64,
        duration: f64,
        start: f64,
        gapless: bool,
    },
}

pub type EventHandler = Arc<dyn Fn(PlayerEvent) + Send + Sync>;

enum Command {
    Load {
        track: Option<Track>,
        id: i64,
        autoplay: bool,
    },
    /// The opened source (see [`Opened`]).
    Opened {
        generation: u64,
        opened: Box<(Track, Result<Opened>)>,
    },
    SetNext(Option<Track>),
    NextOpened {
        generation: u64,
        opened: Box<(Track, Result<Preloaded>)>,
    },
    Play,
    Pause,
    Seek(f64),
    /// Back to where the track's audio begins ([`Player::restart`]).
    Restart,
    Volume(f32),
    Eq(Option<EqPreset>),
    Limiter(bool),
    SkipSilence(bool),
    Tuning(Tuning),
    Crossfade(f64),
    Stop,
}

/// Cloneable handle; the engine stops when the last handle is dropped.
#[derive(Clone)]
pub struct Player {
    tx: Sender<Command>,
    shared: Arc<Shared>,
    _alive: Arc<Alive>,
}

struct Alive(Sender<Command>);

impl Drop for Alive {
    fn drop(&mut self) {
        let _ = self.0.send(Command::Stop);
    }
}

struct Shared {
    state: Mutex<StateInner>,
    render: Arc<RenderShared>,
    handler: Mutex<Option<EventHandler>>,
}

struct StateInner {
    public: PlayerState,
    /// Position of the first frame in the ring after the last flush.
    base_position: f64,
    /// Output frames (since the flush) that belong to tracks before this one: the
    /// gapless switch's boundary.
    played_offset: u64,
}

/// What the engine and the audio callback share (atomics; the callback never blocks).
struct RenderShared {
    consumer: Mutex<rtrb::Consumer<f32>>,
    playing: AtomicBool,
    volume: AtomicU32,
    /// Output frames played since the last flush.
    played: AtomicU64,
    /// The engine pushed the stream's last frame.
    source_done: AtomicBool,
    /// …and the callback played it.
    drained: AtomicBool,
    underruns: AtomicU64,
    starved: AtomicBool,
    eq: Mutex<Option<Option<EqPreset>>>,
    /// Speed and pitch, as ratios.
    tempo: Mutex<Option<(f64, f64)>>,
    /// The speed being played (f32 bits), and the frames taken from the ring that are still
    /// in the tempo stage.
    speed: AtomicU32,
    held: AtomicU64,
    limiter_on: AtomicBool,
    /// Lowest limiter gain in the last callback (f32 bits).
    limiter_gain: AtomicU32,
    /// Bumped by every flush: the callback drops the limiter's look-ahead with the ring.
    flushes: AtomicU64,
    /// Frames from the start of the last callback's buffer to the moment the device plays
    /// it (its timestamps), plus that buffer: 0 for null outputs.
    device_latency: AtomicU64,
    rate: u32,
    /// Null outputs only: what the sink renders is recorded here while Some.
    capture: Mutex<Option<Capture>>,
    null_output: bool,
}

/// What a null output rendered since [`Player::start_capture`] (stereo, output rate).
#[derive(Clone, Debug, Default)]
pub struct Capture {
    /// Every frame the sink rendered. Realtime: silence included, like a device's
    /// timeline. Otherwise the sink only renders while there's audio to play (it waits
    /// for the engine instead of running dry), so this is the stream itself, plus the
    /// silence rendered after the end until playback stops.
    pub samples: Vec<f32>,
    /// Frames that came from the engine (the rest is silence filled in by the sink).
    pub delivered: u64,
    /// Silence filled in mid-stream because the ring ran dry: (frame in `samples`
    /// where it starts, frames).
    pub underruns: Vec<(u64, u64)>,
}

impl Capture {
    /// Total silence filled in by underruns, frames.
    pub fn underrun_frames(&self) -> u64 {
        self.underruns.iter().map(|u| u.1).sum()
    }
}

impl Player {
    /// Starts the engine and opens the output. Fails if the device can't be opened.
    pub fn new(resolver: Arc<StreamResolver>, output: Output) -> Result<Self> {
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel::<Result<Arc<Shared>>>();
        let engine_tx = tx.clone();
        std::thread::Builder::new()
            .name("swiftcloud-engine".into())
            .spawn(move || {
                // The output stream is created and kept on this thread (cpal streams
                // aren't Send on every platform).
                let (render, producer, sink) = match open_output(output) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let shared = Arc::new(Shared {
                    state: Mutex::new(StateInner {
                        public: PlayerState {
                            status: PlaybackStatus::Idle,
                            track: None,
                            position: 0.0,
                            duration: 0.0,
                            volume: 1.0,
                            eq: None,
                            buffering: false,
                            error: None,
                            source_sample_rate: 0,
                            output_sample_rate: render.rate,
                            underruns: 0,
                            limiter: true,
                            limiter_reduction_db: 0.0,
                            skip_silence: true,
                            tuning: Tuning::default(),
                            crossfade: 0.0,
                            next_track_id: None,
                            next_ready: false,
                            output_latency: 0.0,
                        },
                        base_position: 0.0,
                        played_offset: 0,
                    }),
                    render: render.clone(),
                    handler: Mutex::new(None),
                });
                let _ = ready_tx.send(Ok(shared.clone()));
                Engine::new(rx, engine_tx, shared, resolver, producer, sink).run();
            })
            .map_err(|e| Error::Audio(e.to_string()))?;
        let shared = ready_rx.recv().map_err(|_| Error::Audio("engine thread died".into()))??;
        Ok(Self { tx: tx.clone(), shared, _alive: Arc::new(Alive(tx)) })
    }

    /// Called on the engine thread for every event; keep it short (hand off to the
    /// UI thread, e.g. `slint::invoke_from_event_loop`). Don't capture a `Player` in
    /// it: the handle would keep the engine alive (capture a channel instead).
    pub fn set_event_handler(&self, handler: impl Fn(PlayerEvent) + Send + Sync + 'static) {
        *self.shared.handler.lock().unwrap() = Some(Arc::new(handler));
    }

    /// Load a track (fetched with its stream details already) and optionally start.
    pub fn load(&self, track: Track, autoplay: bool) {
        let id = track.id;
        self.send(Command::Load { track: Some(track), id, autoplay });
    }

    /// Load by id: the track is fetched from api-v2 first.
    pub fn load_id(&self, id: i64, autoplay: bool) {
        self.send(Command::Load { track: None, id, autoplay });
    }

    pub fn play(&self) {
        self.send(Command::Play);
    }

    pub fn pause(&self) {
        self.send(Command::Pause);
    }

    pub fn toggle(&self) {
        if self.state().status == PlaybackStatus::Playing {
            self.pause()
        } else {
            self.play()
        }
    }

    /// Absolute position in seconds.
    pub fn seek(&self, seconds: f64) {
        self.send(Command::Seek(seconds));
    }

    /// Play the track again from where its audio begins: Repeat One and Previous's
    /// restart. With a skipped leading silence that is past it (a seek to 0 is the
    /// person's own and plays the silence); otherwise it is 0.
    pub fn restart(&self) {
        self.send(Command::Restart);
    }

    /// 0…1 linear gain (values above 1 amplify).
    pub fn set_volume(&self, volume: f32) {
        self.send(Command::Volume(volume.max(0.0)));
    }

    /// Apply an EQ preset (None turns it off). Takes effect within one audio callback.
    pub fn set_eq(&self, preset: Option<EqPreset>) {
        self.send(Command::Eq(preset));
    }

    /// The output limiter, after EQ and volume: peaks above -1 dBFS are turned down
    /// ahead of time instead of clipping; quieter audio passes untouched. On by
    /// default. Switching is seamless and takes effect within one audio callback.
    pub fn set_limiter(&self, enabled: bool) {
        self.send(Command::Limiter(enabled));
    }

    /// Skip the leading silence of a newly opened track (a common upload artifact:
    /// minutes of near-silence before the music starts). On by default. Applies to the
    /// next open (normal load or gapless preload); a requested start position
    /// (`pending_seek`) still wins, and seeking back into the silence plays it.
    pub fn set_skip_silence(&self, enabled: bool) {
        self.send(Command::SkipSilence(enabled));
    }

    /// Unload the track (and forget the queued next one).
    pub fn stop(&self) {
        self.send(Command::Stop);
    }

    /// Queue the track that follows the current one (None clears it). It is opened
    /// ahead of time and joined without a gap; [`PlayerEvent::TrackChanged`] fires
    /// when the output reaches it, instead of `Ended`. Call it after `load` (a load or
    /// stop clears it) and again after each `TrackChanged` for the track after that.
    /// Setting the same track again is a no-op; a different one replaces the preload
    /// (also when the switch is already queued in the last second: the current track
    /// then continues from where it is, re-buffered).
    pub fn set_next(&self, track: Option<Track>) {
        self.send(Command::SetNext(track));
    }

    /// Null outputs: start recording what the sink renders (see [`Capture`]). False
    /// for a device output.
    pub fn start_capture(&self) -> bool {
        let r = &self.shared.render;
        if !r.null_output {
            return false;
        }
        *r.capture.lock().unwrap() = Some(Capture::default());
        true
    }

    /// Stop recording and return what was captured.
    pub fn take_capture(&self) -> Option<Capture> {
        self.shared.render.capture.lock().unwrap().take()
    }

    /// Speed and tuning, from the next audio callback on (what is queued included).
    pub fn set_tuning(&self, tuning: Tuning) {
        self.send(Command::Tuning(tuning.clamped()));
    }

    /// How long a track that follows by itself overlaps the one before, seconds (0: off,
    /// they meet gaplessly). A track that is chosen starts at once, as ever.
    pub fn set_crossfade(&self, seconds: f64) {
        let seconds = if seconds.is_finite() { seconds.clamp(0.0, CROSSFADE_MAX) } else { 0.0 };
        self.send(Command::Crossfade(seconds));
    }

    /// Frames the output path delays audio by after the ring: the limiter's
    /// look-ahead (~2 ms, also while it's off, so switching never skips audio).
    pub fn output_latency_frames(&self) -> u64 {
        limiter::latency_frames(self.shared.render.rate) as u64
    }

    pub fn state(&self) -> PlayerState {
        let inner = self.shared.state.lock().unwrap();
        let mut s = inner.public.clone();
        let r = &self.shared.render;
        if s.track.is_some() && r.rate > 0 {
            s.position = position(&inner, r);
        }
        s.underruns = r.underruns.load(Ordering::Relaxed);
        let gain = f32::from_bits(r.limiter_gain.load(Ordering::Relaxed));
        s.limiter_reduction_db = if gain < 1.0 { -20.0 * gain.max(1e-6).log10() } else { 0.0 };
        s.buffering = s.status == PlaybackStatus::Playing && r.starved.load(Ordering::Relaxed);
        s.output_latency = output_latency(r) as f64 / f64::from(r.rate.max(1));
        s
    }

    fn send(&self, c: Command) {
        let _ = self.tx.send(c);
    }
}

/// The output frames on their way to the listener: the limiter's look-ahead (also while
/// it's off, see `Limiter::set_enabled`) and the device's buffering.
fn output_latency(r: &RenderShared) -> u64 {
    limiter::latency_frames(r.rate) as u64 + r.device_latency.load(Ordering::Relaxed)
}

fn speed(r: &RenderShared) -> f64 {
    f64::from(f32::from_bits(r.speed.load(Ordering::Relaxed)))
}

/// Frames of the ring that were taken and aren't heard yet: those, at the speed they are
/// played at, and what the tempo stage holds.
fn latency_frames(r: &RenderShared) -> u64 {
    (output_latency(r) as f64 * speed(r)).round() as u64 + r.held.load(Ordering::Acquire)
}

/// What is heard of the state's track, seconds: frames taken from the ring less those
/// still on their way out. After the end, everything has been played out.
fn position(inner: &StateInner, r: &RenderShared) -> f64 {
    let latency = if inner.public.status == PlaybackStatus::Ended { 0 } else { latency_frames(r) };
    let played = r.played.load(Ordering::Acquire).saturating_sub(inner.played_offset).saturating_sub(latency);
    let played = played as f64 / f64::from(r.rate);
    (inner.base_position + played).min(inner.public.duration.max(inner.base_position))
}

// MARK: - Engine

/// Preload the next track when this much of the current one is left to decode,
/// seconds. Early enough to absorb a slow network, late enough that the next track's
/// signed links (~its length + 2 min) are usually still fresh at the switch (they're
/// re-signed if not).
pub const PRELOAD_LEAD: f64 = 30.0;

/// A preload that lands after the current stream finished decoding still joins
/// gaplessly while this many frames are queued for output; closer to the end the
/// callback could run dry before the switch, and it falls back to a normal load.
const LATE_SWITCH_MARGIN: usize = 8192;

/// The longest crossfade, seconds (well within `PRELOAD_LEAD`).
pub const CROSSFADE_MAX: f64 = 12.0;

/// With less of the track left than this, seconds, a fade would be a bump: they meet instead.
const CROSSFADE_MIN: f64 = 0.25;

/// The end of a track under the beginning of the next.
struct Fade {
    prev: Current,
    /// Output frames: of the whole fade, and mixed so far.
    total: u64,
    at: u64,
}

impl Fade {
    /// Mixes the next of it into `head` (the new track's samples, from 0 up to full).
    fn mix(&mut self, head: &mut [f32]) {
        let tail = &self.prev.pending[self.prev.pending_at..];
        let mut tail = tail.chunks_exact(2);
        for f in head.chunks_exact_mut(2) {
            // Equal power: two different songs add up as loud as one.
            let (out, inn) = match self.at < self.total {
                true => {
                    let k = (self.at as f32 + 0.5) / self.total as f32 * std::f32::consts::FRAC_PI_2;
                    (k.cos(), k.sin())
                }
                false => (0.0, 1.0),
            };
            let t = tail.next().unwrap_or(&[0.0, 0.0]);
            f[0] = f[0] * inn + t[0] * out;
            f[1] = f[1] * inn + t[1] * out;
            self.at += 1;
        }
        self.prev.pending_at = self.prev.pending.len().min(self.prev.pending_at + head.len());
    }
}

/// What decoding a block came to.
enum Filled {
    More,
    /// The network isn't there yet.
    Wait,
    End,
}

struct Current {
    track: Track,
    source: HlsSource,
    resampler: Option<Stretch>,
    /// Stereo samples at the output rate not yet in the ring.
    pending: Vec<f32>,
    pending_at: usize,
    done: bool,
    /// Decoded ahead by the preload (the next track's first block).
    primed: Option<PcmBlock>,
    /// Output frame (since the flush) at which `resampler`'s input began.
    stretch_base: u64,
    /// Seconds decoded so far (drives the preload).
    decoded_to: f64,
    /// Where the track's audio begins (seconds): past a skipped leading silence, else 0.
    /// [`Player::restart`] goes back here, not into the silence.
    audio_start: f64,
}

impl Current {
    fn new(track: Track, source: HlsSource, out_rate: u32, primed: Option<PcmBlock>) -> Self {
        let rate = source.info().sample_rate;
        Self {
            track,
            source,
            resampler: (rate != out_rate).then(|| Stretch::new(rate, out_rate)),
            pending: Vec::new(),
            pending_at: 0,
            done: false,
            primed,
            stretch_base: 0,
            decoded_to: 0.0,
            audio_start: 0.0,
        }
    }

    fn duration(&self) -> f64 {
        track_duration(&self.track, self.source.info().duration)
    }

    /// Seconds not decoded yet.
    fn left(&self) -> f64 {
        self.duration() - self.decoded_to
    }

    /// Decodes a block to the end of `pending`.
    fn fill(&mut self) -> Result<Filled> {
        if self.pending_at >= self.pending.len() {
            self.pending.clear();
            self.pending_at = 0;
        }
        let polled = match self.primed.take() {
            Some(block) => Poll::Block(block),
            None => self.source.poll_block()?,
        };
        Ok(match polled {
            Poll::Block(block) => {
                let rate = f64::from(self.source.info().sample_rate);
                self.decoded_to = (block.start + block.frames() as i64) as f64 / rate;
                let stereo = to_stereo(&block.samples, block.channels);
                match self.resampler.as_mut() {
                    Some(r) => r.process(&stereo, &mut self.pending),
                    None => self.pending.extend_from_slice(&stereo),
                }
                Filled::More
            }
            Poll::Pending => Filled::Wait,
            Poll::End => Filled::End,
        })
    }

    /// End of the stream: what the resampler still has.
    fn finish(&mut self) {
        if let Some(r) = self.resampler.as_mut() {
            r.finish(&mut self.pending);
        }
        self.done = true;
    }
}

/// An opened source, where it starts (seconds: past a skipped silence, else 0) and the
/// audio the silence scan already decoded from there (played first).
type Opened = (HlsSource, f64, Option<PcmBlock>);

/// The opened `source` past its leading silence when `skip` asks. The scan decodes — on
/// a stream, fetches — up to its cap, so it runs on the loader and preload threads, never
/// the engine thread (which keeps answering Pause and Next meanwhile). A failed scan
/// rewinds and plays from 0: a skip is never the reason a track (and with it the queue)
/// stops.
fn past_leading_silence(mut source: HlsSource, skip: bool, id: i64) -> Result<Opened> {
    if !skip {
        return Ok((source, 0.0, None));
    }
    match source.skip_leading_silence() {
        Ok((start, first)) => Ok((source, start, first)),
        Err(e) => {
            crate::diag!("[player] skip silence {id}: {e}");
            source.seek(0.0)?;
            Ok((source, 0.0, None))
        }
    }
}

fn track_duration(track: &Track, stream: f64) -> f64 {
    if track.stream_duration_ms > 0 {
        track.stream_duration_ms as f64 / 1000.0
    } else {
        stream
    }
}

/// An opened next track: its stream and first decoded block.
struct Preloaded {
    source: HlsSource,
    first: Option<PcmBlock>,
    /// Seconds into the track where `first` starts (leading silence already skipped):
    /// the position its audio is heard from.
    trim: f64,
}

enum NextState {
    /// Waiting for the current track to get within `PRELOAD_LEAD` of its end.
    Queued,
    Opening,
    Ready(Box<Preloaded>),
    /// Reported with `PreloadFailed`; loaded normally at the end.
    Failed,
}

struct Next {
    track: Track,
    state: NextState,
}

/// Decoding moved on to the next track; the output gets there at `boundary`.
struct Switch {
    /// Output frame (since the flush) of the next track's first sample.
    boundary: u64,
    previous: i64,
    track: Track,
    duration: f64,
    sample_rate: u32,
    /// Seconds into the next track where its audio begins (leading silence skipped).
    trim: f64,
}

enum Sink {
    Device(cpal::Stream),
    Null { _guard: NullSink },
}

struct NullSink {
    stop: Arc<AtomicBool>,
}

impl Drop for NullSink {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

struct Engine {
    rx: Receiver<Command>,
    tx: Sender<Command>,
    shared: Arc<Shared>,
    render: Arc<RenderShared>,
    resolver: Arc<StreamResolver>,
    producer: rtrb::Producer<f32>,
    sink: Sink,
    current: Option<Current>,
    generation: u64,
    autoplay: bool,
    /// A seek that arrived while loading, applied once the stream is open.
    pending_seek: Option<f64>,
    stream_running: bool,
    /// The last pump had to wait for the network.
    starved: bool,
    next: Option<Next>,
    /// Invalidates in-flight preloads (like `generation` for loads).
    next_generation: u64,
    /// Samples pushed into the ring since the last flush.
    pushed_samples: u64,
    switch: Option<Switch>,
    /// The track still playing out of the ring during a switch: a seek before the
    /// boundary is heard goes back to it.
    outgoing: Option<Current>,
    fade: Option<Fade>,
}

impl Engine {
    fn new(
        rx: Receiver<Command>,
        tx: Sender<Command>,
        shared: Arc<Shared>,
        resolver: Arc<StreamResolver>,
        producer: rtrb::Producer<f32>,
        sink: Sink,
    ) -> Self {
        let render = shared.render.clone();
        Self {
            rx,
            tx,
            shared,
            render,
            resolver,
            producer,
            sink,
            current: None,
            generation: 0,
            autoplay: false,
            pending_seek: None,
            stream_running: false,
            starved: false,
            next: None,
            next_generation: 0,
            pushed_samples: 0,
            switch: None,
            outgoing: None,
            fade: None,
        }
    }

    fn run(mut self) {
        loop {
            // Spin only while there's decoding to do; otherwise sleep until there is (a
            // command wakes the loop at once).
            let busy = self.wants_data() && !self.starved;
            let wait = if busy {
                Duration::ZERO
            } else if self.starved {
                Duration::from_millis(3)
            } else {
                self.idle_wait()
            };
            match self.rx.recv_timeout(wait) {
                Ok(Command::Stop) if Arc::strong_count(&self.shared) == 1 => break,
                Ok(cmd) => {
                    self.handle(cmd);
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if Arc::strong_count(&self.shared) == 1 {
                break; // every handle is gone
            }
            self.pump();
            self.maybe_preload();
            self.check_switch(false);
            self.check_ended();
        }
    }

    fn emit(&self, event: PlayerEvent) {
        let handler = self.shared.handler.lock().unwrap().clone();
        if let Some(h) = handler {
            h(event);
        }
    }

    fn set_state(&self, f: impl FnOnce(&mut StateInner)) {
        f(&mut self.shared.state.lock().unwrap());
    }

    fn handle(&mut self, cmd: Command) {
        match cmd {
            Command::Load { track, id, autoplay } => {
                self.generation += 1;
                self.autoplay = autoplay;
                self.pending_seek = None;
                self.unload();
                self.set_state(|s| {
                    s.public.status = PlaybackStatus::Loading;
                    s.public.error = None;
                    s.public.track = track.clone();
                    s.public.duration = track.as_ref().map_or(0.0, |t| t.stream_duration_ms as f64 / 1000.0);
                    s.base_position = 0.0;
                });
                self.emit(PlayerEvent::Loading { track_id: id });
                let (tx, resolver, generation, skip) =
                    (self.tx.clone(), self.resolver.clone(), self.generation, self.skip_silence());
                std::thread::Builder::new()
                    .name("swiftcloud-load".into())
                    .spawn(move || {
                        // With only the id, anything on disk plays without asking SoundCloud
                        // (a taken-down track has no page to fetch).
                        let (track, result) = match track {
                            Some(t) => {
                                let r = open_track(&resolver, &t);
                                (t, r)
                            }
                            None => open_by_id(&resolver, id),
                        };
                        let result = result.and_then(|source| past_leading_silence(source, skip, track.id));
                        let _ = tx.send(Command::Opened { generation, opened: Box::new((track, result)) });
                    })
                    .expect("spawn loader");
            }
            Command::Opened { generation, opened } => {
                if generation != self.generation {
                    return; // superseded by a newer load
                }
                match *opened {
                    (track, Ok((source, start, first))) => self.opened(track, source, start, first),
                    (track, Err(e)) => self.fail(Some(track.id), e),
                }
            }
            Command::SetNext(track) => self.set_next(track),
            Command::NextOpened { generation, opened } => {
                if generation != self.next_generation {
                    return; // cancelled or replaced
                }
                let (track, result) = *opened;
                let Some(next) = self.next.as_mut().filter(|n| n.track.id == track.id) else { return };
                match result {
                    Ok(pre) => {
                        next.state = NextState::Ready(Box::new(pre));
                        self.publish_next();
                        self.emit(PlayerEvent::NextReady { track_id: track.id });
                        if self.current.as_ref().is_some_and(|c| c.done) {
                            self.pump(); // late: join now, before more of the ring drains
                        }
                    }
                    Err(e) => {
                        next.state = NextState::Failed;
                        self.publish_next();
                        self.emit(PlayerEvent::PreloadFailed { track_id: track.id, message: e.to_string() });
                    }
                }
            }
            Command::Play => {
                let status = self.shared.state.lock().unwrap().public.status;
                match status {
                    PlaybackStatus::Ended => {
                        self.seek(0.0);
                        self.start();
                    }
                    PlaybackStatus::Paused => self.start(),
                    PlaybackStatus::Loading => self.autoplay = true,
                    _ => {}
                }
            }
            Command::Pause => {
                let status = self.shared.state.lock().unwrap().public.status;
                match status {
                    PlaybackStatus::Playing => {
                        self.render.playing.store(false, Ordering::Release);
                        self.pause_stream();
                        self.set_state(|s| s.public.status = PlaybackStatus::Paused);
                        self.emit(PlayerEvent::Paused);
                    }
                    PlaybackStatus::Loading => self.autoplay = false,
                    _ => {}
                }
            }
            Command::Seek(t) => {
                let status = self.shared.state.lock().unwrap().public.status;
                if status == PlaybackStatus::Loading {
                    self.pending_seek = Some(t);
                    return;
                }
                // The seek is in the track being heard: undo a switch the output
                // hasn't reached (the preload is redone).
                self.rollback_switch();
                if self.seek(t) && status == PlaybackStatus::Ended {
                    self.set_state(|s| s.public.status = PlaybackStatus::Paused);
                }
            }
            Command::Restart => {
                let status = self.shared.state.lock().unwrap().public.status;
                if status == PlaybackStatus::Loading {
                    // Still opening: it starts at its audio anyway (and no older seek wins).
                    self.pending_seek = None;
                    return;
                }
                self.rollback_switch();
                let start = self.current.as_ref().map_or(0.0, |c| c.audio_start);
                if self.seek(start) && status == PlaybackStatus::Ended {
                    self.set_state(|s| s.public.status = PlaybackStatus::Paused);
                }
            }
            Command::Volume(v) => {
                self.render.volume.store(v.to_bits(), Ordering::Relaxed);
                self.set_state(|s| s.public.volume = v);
            }
            Command::Eq(preset) => {
                self.set_state(|s| s.public.eq = preset.clone());
                *self.render.eq.lock().unwrap() = Some(preset);
            }
            Command::Limiter(on) => {
                self.render.limiter_on.store(on, Ordering::Relaxed);
                self.set_state(|s| s.public.limiter = on);
            }
            Command::Tuning(t) => {
                *self.render.tempo.lock().unwrap() = Some(t.ratios());
                self.set_state(|s| s.public.tuning = t);
            }
            Command::Crossfade(seconds) => self.set_state(|s| s.public.crossfade = seconds),
            Command::SkipSilence(on) => self.set_state(|s| s.public.skip_silence = on),
            Command::Stop => {
                self.generation += 1;
                self.unload();
                self.set_state(|s| {
                    s.public.status = PlaybackStatus::Idle;
                    s.public.track = None;
                    s.public.duration = 0.0;
                    s.public.position = 0.0;
                    s.base_position = 0.0;
                });
            }
        }
    }

    /// `start`: where the source was opened at (seconds; past a skipped silence, else 0),
    /// `first`: the audio the silence scan decoded from there.
    fn opened(&mut self, track: Track, source: HlsSource, start: f64, first: Option<PcmBlock>) {
        let info = source.info().clone();
        let duration = track_duration(&track, info.duration);
        let id = track.id;
        self.flush();
        self.set_state(|s| {
            s.public.track = Some(track.clone());
            s.public.duration = duration;
            s.public.source_sample_rate = info.sample_rate;
            s.public.status = PlaybackStatus::Paused;
            s.base_position = start;
        });
        let mut current = Current::new(track, source, self.render.rate, first);
        current.decoded_to = start;
        current.audio_start = start;
        self.current = Some(current);
        self.emit(PlayerEvent::Ready { track_id: id, duration, start });
        if let Some(t) = self.pending_seek.take() {
            // An asked-for position wins over the skipped silence.
            if !self.seek(t) {
                return;
            }
        } else if start > 0.0 {
            // The start moved without a seek of the user's: said like one, so a UI's
            // timeline shows the track from its audio.
            self.emit(PlayerEvent::Seeked { position: start });
        }
        if self.autoplay {
            self.start();
        }
    }

    fn start(&mut self) {
        if self.current.is_none() {
            return;
        }
        self.render.playing.store(true, Ordering::Release);
        if let Sink::Device(stream) = &self.sink {
            if !self.stream_running {
                use cpal::traits::StreamTrait;
                if let Err(e) = stream.play() {
                    self.fail(None, Error::Audio(e.to_string()));
                    return;
                }
                self.stream_running = true;
            }
        }
        self.set_state(|s| s.public.status = PlaybackStatus::Playing);
        self.emit(PlayerEvent::Playing);
    }

    fn pause_stream(&mut self) {
        if let Sink::Device(stream) = &self.sink {
            use cpal::traits::StreamTrait;
            if self.stream_running && stream.pause().is_ok() {
                self.stream_running = false;
            }
        }
    }

    /// Returns false when nothing is loaded or the seek failed.
    fn seek(&mut self, seconds: f64) -> bool {
        let Some(cur) = self.current.as_mut() else { return false };
        let duration = cur.track.stream_duration_ms as f64 / 1000.0;
        let target = if duration > 0.0 { seconds.clamp(0.0, (duration - 0.05).max(0.0)) } else { seconds.max(0.0) };
        // A fade is left where it was: the seek is in the track that is playing.
        self.fade = None;
        match cur.source.seek(target) {
            Ok(landed) => {
                cur.pending.clear();
                cur.pending_at = 0;
                cur.done = false;
                cur.primed = None;
                cur.stretch_base = 0;
                cur.decoded_to = landed;
                if let Some(r) = cur.resampler.as_mut() {
                    r.reset();
                }
                self.flush();
                self.set_state(|s| s.base_position = landed);
                self.emit(PlayerEvent::Seeked { position: landed });
                true
            }
            Err(e) => {
                let id = cur.track.id;
                self.fail(Some(id), e);
                false
            }
        }
    }

    /// Drop everything queued for output; position restarts at `base_position`.
    fn flush(&mut self) {
        let mut consumer = self.render.consumer.lock().unwrap();
        let n = consumer.slots();
        if let Ok(chunk) = consumer.read_chunk(n) {
            chunk.commit_all();
        }
        self.render.played.store(0, Ordering::Release);
        self.render.held.store(0, Ordering::Release);
        self.render.source_done.store(false, Ordering::Release);
        self.render.drained.store(false, Ordering::Release);
        self.render.starved.store(false, Ordering::Relaxed);
        self.render.flushes.fetch_add(1, Ordering::Release);
        drop(consumer);
        self.pushed_samples = 0;
        self.set_state(|s| s.played_offset = 0);
    }

    /// Drops the track, the queued next one and any switch in progress.
    fn unload(&mut self) {
        self.render.playing.store(false, Ordering::Release);
        self.current = None;
        self.outgoing = None;
        self.fade = None;
        self.switch = None;
        self.next = None;
        self.next_generation += 1;
        self.publish_next();
        self.flush();
    }

    fn fail(&mut self, track_id: Option<i64>, e: Error) {
        self.unload();
        let message = e.to_string();
        self.set_state(|s| {
            s.public.status = PlaybackStatus::Failed;
            s.public.error = Some(message.clone());
        });
        self.emit(PlayerEvent::Error { track_id, message });
    }

    /// How long the loop may sleep with nothing to decode. Playing: until a quarter of the
    /// ring has played (it then refills in one go), or, the track fully decoded, until what
    /// is queued has played (the end, a gapless switch). Paused or idle: until a command.
    /// The loop used to wake every 10 ms whatever the state: 100 wakeups a second, also
    /// with nothing loaded, on a machine that should be running a game.
    fn idle_wait(&self) -> Duration {
        if !self.render.playing.load(Ordering::Acquire) {
            return Duration::from_secs(1);
        }
        let free = self.producer.slots();
        let decoded = self.current.as_ref().is_none_or(|c| c.done && c.pending_at >= c.pending.len());
        let samples = if decoded {
            self.producer.buffer().capacity() - free
        } else {
            (self.producer.buffer().capacity() / 4).saturating_sub(free)
        };
        let per_second = f64::from(self.render.rate.max(1)) * 2.0 * speed(&self.render);
        Duration::from_secs_f64(samples as f64 / per_second).clamp(Duration::from_millis(5), Duration::from_millis(250))
    }

    fn wants_data(&self) -> bool {
        self.current.as_ref().is_some_and(|c| !c.done || c.pending_at < c.pending.len())
            && self.producer.slots() >= 4096
    }

    /// Fill the ring: decode, convert to stereo, resample. Never waits on the network.
    fn pump(&mut self) {
        self.starved = false;
        let crossfade = self.shared.state.lock().unwrap().public.crossfade;
        loop {
            let next_ready = matches!(self.next, Some(Next { state: NextState::Ready(_), .. }));
            let margin = (LATE_SWITCH_MARGIN as f64 * speed(&self.render).max(1.0)) as usize;
            let Some(cur) = self.current.as_mut() else { return };
            if cur.pending_at < cur.pending.len() {
                let n = self.producer.slots().min(cur.pending.len() - cur.pending_at);
                if n == 0 {
                    return;
                }
                if let Some(fade) = &mut self.fade {
                    // As much of the old track as is mixed now.
                    while !fade.prev.done && fade.prev.pending.len() - fade.prev.pending_at < n {
                        match fade.prev.fill() {
                            Ok(Filled::More) => {}
                            Ok(Filled::Wait) => {
                                self.starved = true;
                                return;
                            }
                            Ok(Filled::End) => fade.prev.finish(),
                            Err(e) => {
                                // Its last seconds aren't worth stopping the new one for.
                                crate::diag!("[player] crossfade {}: {e}", fade.prev.track.id);
                                fade.prev.done = true;
                            }
                        }
                    }
                }
                let Ok(chunk) = self.producer.write_chunk_uninit(n) else { return };
                let part = &mut cur.pending[cur.pending_at..cur.pending_at + n];
                if let Some(fade) = &mut self.fade {
                    fade.mix(part);
                }
                let written = chunk.fill_from_iter(part.iter().copied());
                cur.pending_at += written;
                self.pushed_samples += written as u64;
                // Kept until the listener is past its beginning: a seek may go back to it.
                if self.switch.is_none() && self.fade.as_ref().is_some_and(|f| f.at >= f.total) {
                    self.fade = None;
                }
                continue;
            }
            if cur.done {
                // A preload that landed after the end was decoded can still follow on
                // while enough is queued that the callback can't have run dry.
                if next_ready && self.queued_frames() >= margin {
                    self.switch_to_next();
                    continue;
                }
                self.render.source_done.store(true, Ordering::Release);
                return;
            }
            if self.producer.slots() < 4096 {
                return;
            }
            if next_ready
                && crossfade > 0.0
                && self.fade.is_none()
                && self.switch.is_none()
                && self.begin_fade(crossfade)
            {
                continue;
            }
            let Some(cur) = self.current.as_mut() else { return };
            match cur.fill() {
                Ok(Filled::More) => {}
                Ok(Filled::Wait) => {
                    self.starved = true;
                    return;
                }
                Ok(Filled::End) if next_ready => self.switch_to_next(),
                Ok(Filled::End) => cur.finish(),
                Err(e) => {
                    let id = cur.track.id;
                    self.fail(Some(id), e);
                    return;
                }
            }
        }
    }

    /// Begins the crossfade into the preloaded track when the current one is that close to
    /// its end. Nothing of it waits in `pending`.
    fn begin_fade(&mut self, seconds: f64) -> bool {
        let Some(cur) = self.current.as_ref() else { return false };
        let Some(Next { state: NextState::Ready(pre), track }) = self.next.as_ref() else { return false };
        // The listener's seconds, so more of the track at a higher speed. At most half of
        // either track: a short one isn't all fade.
        let new = track_duration(track, pre.source.info().duration) - pre.trim;
        let longest = (cur.duration() / 2.0).min(new / 2.0);
        let length = (seconds * speed(&self.render)).min(longest);
        let left = cur.left();
        if left > length || left < CROSSFADE_MIN {
            return false;
        }
        let Some(Next { track, state: NextState::Ready(pre) }) = self.next.take() else { return false };
        let Some(prev) = self.current.take() else { return false };
        let Preloaded { source, first, trim } = *pre;
        let sample_rate = source.info().sample_rate;
        let boundary = self.pushed_samples / 2;
        let mut next = Current::new(track.clone(), source, self.render.rate, first);
        next.audio_start = trim;
        next.decoded_to = trim;
        next.stretch_base = boundary;
        let duration = next.duration();
        self.switch = Some(Switch { boundary, previous: prev.track.id, track, duration, sample_rate, trim });
        self.current = Some(next);
        let total = (left * f64::from(self.render.rate)) as u64;
        self.fade = Some(Fade { prev, total, at: 0 });
        self.publish_next();
        true
    }

    /// Frames in the ring, not yet played.
    fn queued_frames(&self) -> usize {
        (self.producer.buffer().capacity() - self.producer.slots()) / 2
    }

    /// The current stream ended (or ended a moment ago, see `LATE_SWITCH_MARGIN`):
    /// carry on decoding the preloaded next track into the same ring.
    fn switch_to_next(&mut self) {
        let Some(Next { track, state: NextState::Ready(pre) }) = self.next.take() else { return };
        let Some(mut prev) = self.current.take() else { return };
        let Preloaded { source, first, trim } = *pre;
        let rate = source.info().sample_rate;
        let mut next = Current::new(track.clone(), source, self.render.rate, first);
        next.audio_start = trim;
        let boundary = match prev.resampler.take() {
            // Same source rate, mid-stream: keep feeding the same resampler, so the
            // junction is filtered as one continuous signal. The boundary is where
            // the next track's first input frame lands in its output.
            Some(r) if !prev.done && r.from == rate => {
                let boundary = prev.stretch_base + r.output_position();
                next.stretch_base = prev.stretch_base;
                next.resampler = Some(r);
                boundary
            }
            // Otherwise flush the old resampler's tail (to the exact length of its
            // input) and give the next track its own, delay-compensated one: the
            // output is the two tracks rendered on their own, back to back.
            other => {
                if let (Some(mut r), false) = (other, prev.done) {
                    r.finish(&mut prev.pending);
                }
                let boundary = (self.pushed_samples + (prev.pending.len() - prev.pending_at) as u64) / 2;
                next.stretch_base = boundary;
                boundary
            }
        };
        // The old track's last output still goes into the ring first.
        next.pending = std::mem::take(&mut prev.pending);
        next.pending_at = std::mem::replace(&mut prev.pending_at, 0);
        prev.done = true;
        let duration = next.duration();
        self.render.source_done.store(false, Ordering::Release);
        self.switch = Some(Switch { boundary, previous: prev.track.id, track, duration, sample_rate: rate, trim });
        self.current = Some(next);
        self.outgoing = Some(prev);
        self.publish_next();
    }

    /// The listener reached a switch's boundary: the state follows to the next track.
    /// `drained`: the output ran out, so whatever was in flight has been heard too.
    fn check_switch(&mut self, drained: bool) {
        let Some(sw) = &self.switch else { return };
        let latency = if drained { 0 } else { latency_frames(&self.render) };
        if self.render.played.load(Ordering::Acquire) < sw.boundary + latency {
            return;
        }
        let Some(sw) = self.switch.take() else { return };
        self.outgoing = None;
        self.set_state(|s| {
            s.public.track = Some(sw.track.clone());
            s.public.duration = sw.duration;
            s.public.source_sample_rate = sw.sample_rate;
            s.public.error = None;
            s.base_position = sw.trim;
            s.played_offset = sw.boundary;
        });
        self.emit(PlayerEvent::TrackChanged {
            previous: sw.previous,
            track_id: sw.track.id,
            duration: sw.duration,
            start: sw.trim,
            gapless: true,
        });
    }

    /// Back out of a switch the output hasn't reached: the outgoing track becomes
    /// current again (to be seeked: the ring holds the next track's start) and the
    /// next one is queued to preload again (its stream was already read from).
    fn rollback_switch(&mut self) {
        if self.switch.take().is_none() {
            return;
        }
        let Some(mut prev) = self.outgoing.take().or_else(|| self.fade.take().map(|f| f.prev)) else { return };
        self.fade = None;
        let rate = prev.source.info().sample_rate;
        if prev.resampler.is_none() && rate != self.render.rate {
            prev.resampler = Some(Stretch::new(rate, self.render.rate)); // it went on with the next track
        }
        if let Some(next) = self.current.replace(prev) {
            self.next_generation += 1;
            self.next = Some(Next { track: next.track, state: NextState::Queued });
        }
        self.publish_next();
    }

    fn set_next(&mut self, track: Option<Track>) {
        let same = |id: i64| track.as_ref().is_some_and(|t| t.id == id);
        if let Some(sw) = &self.switch {
            if same(sw.track.id) {
                return;
            }
            // Already joined in the ring: restart the current track where it's heard.
            let at = position(&self.shared.state.lock().unwrap(), &self.render);
            self.rollback_switch();
            self.seek(at);
        } else if self.next.as_ref().is_some_and(|n| same(n.track.id)) {
            return;
        }
        self.next_generation += 1;
        self.next = track.map(|track| Next { track, state: NextState::Queued });
        self.publish_next();
    }

    /// Opens the queued next track once the current one is near its end.
    fn maybe_preload(&mut self) {
        let Some(cur) = self.current.as_ref() else { return };
        let Some(next) = self.next.as_mut() else { return };
        if !matches!(next.state, NextState::Queued) || (!cur.done && cur.duration() - cur.decoded_to > PRELOAD_LEAD) {
            return;
        }
        next.state = NextState::Opening;
        let (tx, resolver, generation, track, skip_silence) =
            (self.tx.clone(), self.resolver.clone(), self.next_generation, next.track.clone(), self.skip_silence());
        std::thread::Builder::new()
            .name("swiftcloud-preload".into())
            .spawn(move || {
                let result = open_track(&resolver, &track).and_then(|source| {
                    let (mut source, trim, scanned) = past_leading_silence(source, skip_silence, track.id)?;
                    let first = match scanned {
                        Some(block) => Some(block),
                        None => source.next_block()?,
                    };
                    Ok(Preloaded { source, first, trim })
                });
                let _ = tx.send(Command::NextOpened { generation, opened: Box::new((track, result)) });
            })
            .expect("spawn preloader");
    }

    fn publish_next(&self) {
        let (id, ready) = match &self.next {
            Some(n) => (Some(n.track.id), matches!(n.state, NextState::Ready(_))),
            None => (None, false),
        };
        self.set_state(|s| {
            s.public.next_track_id = id;
            s.public.next_ready = ready;
        });
    }

    /// The skip-silence preference, read under the state lock.
    fn skip_silence(&self) -> bool {
        self.shared.state.lock().unwrap().public.skip_silence
    }

    fn check_ended(&mut self) {
        if self.render.drained.swap(false, Ordering::AcqRel) {
            self.check_switch(true);
            let Some(cur) = self.current.as_ref() else { return };
            let id = cur.track.id;
            if let Some(next) = self.next.take() {
                // The preload wasn't ready in time (or failed): load it normally.
                let duration = track_duration(&next.track, 0.0);
                self.emit(PlayerEvent::TrackChanged {
                    previous: id,
                    track_id: next.track.id,
                    duration,
                    start: 0.0,
                    gapless: false,
                });
                self.handle(Command::Load { id: next.track.id, track: Some(next.track), autoplay: true });
                return;
            }
            self.render.playing.store(false, Ordering::Release);
            self.pause_stream();
            self.set_state(|s| s.public.status = PlaybackStatus::Ended);
            self.emit(PlayerEvent::Ended { track_id: id });
        }
    }
}

fn to_stereo(samples: &[f32], channels: usize) -> Vec<f32> {
    match channels {
        2 => samples.to_vec(),
        1 => samples.iter().flat_map(|&s| [s, s]).collect(),
        n => samples.chunks_exact(n).flat_map(|f| [f[0], f[1]]).collect(),
    }
}

// MARK: - Resampling

/// Stereo resampler with a streaming interface (fixed FFT chunks inside), trimmed so
/// output time lines up with input time (its delay is dropped, the tail flushed).
struct Stretch {
    inner: FftFixedInOut<f32>,
    input: [Vec<f32>; 2],
    delay_left: usize,
    in_frames: u64,
    out_frames: u64,
    ratio: f64,
    from: u32,
}

impl Stretch {
    fn new(from: u32, to: u32) -> Self {
        let inner = FftFixedInOut::<f32>::new(from as usize, to as usize, 1024, 2).expect("valid rates");
        let delay_left = inner.output_delay();
        Self {
            inner,
            input: [Vec::new(), Vec::new()],
            delay_left,
            in_frames: 0,
            out_frames: 0,
            ratio: f64::from(to) / f64::from(from),
            from,
        }
    }

    /// Output frame (since the reset) where the next input frame will land.
    fn output_position(&self) -> u64 {
        (self.in_frames as f64 * self.ratio).round() as u64
    }

    fn reset(&mut self) {
        self.inner.reset();
        self.input.iter_mut().for_each(Vec::clear);
        self.delay_left = self.inner.output_delay();
        self.in_frames = 0;
        self.out_frames = 0;
    }

    fn process(&mut self, stereo: &[f32], out: &mut Vec<f32>) {
        for f in stereo.chunks_exact(2) {
            self.input[0].push(f[0]);
            self.input[1].push(f[1]);
        }
        self.in_frames += (stereo.len() / 2) as u64;
        loop {
            let need = self.inner.input_frames_next();
            if self.input[0].len() < need {
                break;
            }
            let chunk = [&self.input[0][..need], &self.input[1][..need]];
            if let Ok(res) = self.inner.process(&chunk, None) {
                self.emit(&res, out, u64::MAX);
            }
            self.input.iter_mut().for_each(|c| {
                c.drain(..need);
            });
        }
    }

    /// End of stream: push out what's buffered, up to the input's length.
    fn finish(&mut self, out: &mut Vec<f32>) {
        let total = (self.in_frames as f64 * self.ratio).round() as u64;
        let mut guard = 0;
        while self.out_frames < total && guard < 8 {
            guard += 1;
            let res = if self.input[0].is_empty() {
                self.inner.process_partial::<Vec<f32>>(None, None)
            } else {
                let chunk = [&self.input[0][..], &self.input[1][..]];
                let r = self.inner.process_partial(Some(&chunk), None);
                self.input.iter_mut().for_each(Vec::clear);
                r
            };
            match res {
                Ok(res) => self.emit(&res, out, total),
                Err(_) => break,
            }
        }
    }

    fn emit(&mut self, planar: &[Vec<f32>], out: &mut Vec<f32>, limit: u64) {
        let frames = planar[0].len();
        let skip = self.delay_left.min(frames);
        self.delay_left -= skip;
        for (&l, &r) in planar[0][skip..].iter().zip(&planar[1][skip..]) {
            if self.out_frames >= limit {
                break;
            }
            out.push(l);
            out.push(r);
            self.out_frames += 1;
        }
    }
}

// MARK: - Output

/// Ring capacity: about one second of stereo audio at the output rate.
fn ring_for(rate: u32) -> (rtrb::Producer<f32>, rtrb::Consumer<f32>) {
    rtrb::RingBuffer::new(rate as usize * 2)
}

/// Fills `to` from the ring through the tempo stage, as far as it goes; the frames
/// written and those taken.
fn stretched(tempo: &mut Tempo, consumer: &mut rtrb::Consumer<f32>, ended: bool, to: &mut [f32]) -> (usize, usize) {
    let (mut done, mut taken) = (0, 0);
    loop {
        done += tempo.pull(&mut to[done * 2..]);
        if done * 2 == to.len() {
            break;
        }
        let n = (consumer.slots() / 2).min(512);
        if n > 0 {
            let Ok(chunk) = consumer.read_chunk(n * 2) else { break };
            let (a, b) = chunk.as_slices();
            tempo.push(a);
            tempo.push(b);
            chunk.commit_all();
            taken += n;
        } else if ended && tempo.held() > 0 {
            tempo.pad(512); // the last of it comes out
        } else {
            break;
        }
    }
    (done, taken)
}

/// The audio-thread side: pulls stereo from the ring, EQ, volume, limiter, channel
/// mapping.
struct Renderer {
    shared: Arc<RenderShared>,
    cascade: BiquadCascade,
    eq_on: bool,
    tempo: Tempo,
    /// The tempo stage is in use: from the first change until a flush finds it neutral.
    stretching: bool,
    limiter: Limiter,
    flushes: u64,
    scratch: Vec<f32>,
}

impl Renderer {
    fn new(shared: Arc<RenderShared>) -> Self {
        let rate = shared.rate;
        Self {
            shared,
            cascade: BiquadCascade::new(f64::from(rate)),
            eq_on: false,
            tempo: Tempo::new(rate),
            stretching: false,
            limiter: Limiter::new(rate),
            flushes: 0,
            scratch: vec![0.0; 16_384],
        }
    }

    /// Frames the ring holds for the callback (0 while the engine flushes it).
    fn available_frames(&self) -> usize {
        self.shared.consumer.try_lock().map_or(0, |c| c.slots() / 2)
    }

    /// Frames of the ring a callback of `frames` may take.
    fn needs(&self, frames: usize) -> usize {
        match self.stretching || self.shared.tempo.try_lock().is_ok_and(|t| t.is_some()) {
            true => (frames * 3 + self.shared.rate as usize / 5).min(self.shared.rate as usize / 2),
            false => frames,
        }
    }

    /// Fill `out` (interleaved, `channels` per frame) with f32 samples.
    fn render(&mut self, out: &mut [f32], channels: usize) -> RenderStats {
        if let Ok(mut pending) = self.shared.eq.try_lock() {
            if let Some(update) = pending.take() {
                match update {
                    Some(p) => {
                        self.cascade.configure(&p);
                        self.eq_on = !self.cascade.is_passthrough();
                    }
                    None => self.eq_on = false,
                }
            }
        }
        let frames = out.len() / channels.max(1);
        let idle = RenderStats { playing: false, delivered: 0, underrun: 0 };
        if !self.shared.playing.load(Ordering::Acquire) {
            out.fill(0.0);
            return idle;
        }
        // The engine holds the lock only while flushing (seek/load): output silence then.
        let Ok(mut consumer) = self.shared.consumer.try_lock() else {
            out.fill(0.0);
            return RenderStats { playing: true, ..idle };
        };
        let volume = f32::from_bits(self.shared.volume.load(Ordering::Relaxed));
        let limiter_on = self.shared.limiter_on.load(Ordering::Relaxed);
        if limiter_on != self.limiter.is_enabled() {
            self.limiter.set_enabled(limiter_on);
        }
        let flushes = self.shared.flushes.load(Ordering::Acquire);
        if flushes != self.flushes {
            self.flushes = flushes;
            self.limiter.clear(); // its look-ahead is queued audio too
            self.tempo.reset();
            self.stretching = !self.tempo.is_neutral();
        }
        if let Ok(mut change) = self.shared.tempo.try_lock() {
            if let Some((speed, pitch)) = change.take() {
                self.tempo.set(speed, pitch);
                self.stretching |= !self.tempo.is_neutral();
                self.shared.speed.store((speed as f32).to_bits(), Ordering::Relaxed);
            }
        }
        // `done`: frames from the ring; `written`: frames of `out` filled.
        let ended = self.shared.source_done.load(Ordering::Acquire);
        let (mut done, mut written, mut taken) = (0, 0, 0);
        while written < frames {
            let want = (frames - written).min(self.scratch.len() / 2);
            let n = match done == written {
                true if self.stretching => {
                    let (n, from) = stretched(&mut self.tempo, &mut consumer, ended, &mut self.scratch[..want * 2]);
                    taken += from;
                    n
                }
                true => {
                    let n = want.min(consumer.slots() / 2);
                    let Ok(chunk) = consumer.read_chunk(n * 2) else { break };
                    let (a, b) = chunk.as_slices();
                    self.scratch[..a.len()].copy_from_slice(a);
                    self.scratch[a.len()..a.len() + b.len()].copy_from_slice(b);
                    chunk.commit_all();
                    taken += n;
                    n
                }
                false => 0,
            };
            let len = if n > 0 {
                let block = &mut self.scratch[..n * 2];
                if self.eq_on {
                    self.cascade.process_interleaved(block, 2);
                }
                if volume != 1.0 {
                    block.iter_mut().for_each(|s| *s *= volume);
                }
                done += n;
                n
            } else if !self.limiter.is_idle() {
                // The ring ran dry: silence pushes the look-ahead's last ~2 ms out.
                self.scratch[..want * 2].fill(0.0);
                want
            } else {
                break;
            };
            let block = &mut self.scratch[..len * 2];
            self.limiter.process(block);
            let dst = &mut out[written * channels..(written + len) * channels];
            for (frame, src) in dst.chunks_exact_mut(channels).zip(block.chunks_exact(2)) {
                match channels {
                    1 => frame[0] = (src[0] + src[1]) * 0.5,
                    _ => {
                        frame[0] = src[0];
                        frame[1] = src[1];
                        frame[2..].fill(0.0);
                    }
                }
            }
            written += len;
        }
        out[written * channels..].fill(0.0);
        self.shared.limiter_gain.store(self.limiter.take_min_gain().to_bits(), Ordering::Relaxed);
        // Held first: between the two the position may be a moment early, never ahead.
        let held = if self.stretching { self.tempo.held() } else { 0 };
        self.shared.held.store(held as u64, Ordering::Release);
        self.shared.played.fetch_add(taken as u64, Ordering::AcqRel);
        let mut stats = RenderStats { playing: true, delivered: done, underrun: 0 };
        if done < frames {
            if self.shared.source_done.load(Ordering::Acquire) {
                // Over once the look-ahead has played out too (stopping at the last ring
                // frame would cut the track's last ~2 ms when it falls near a buffer's end).
                if consumer.slots() == 0 && held == 0 && self.limiter.is_drained() {
                    self.shared.drained.store(true, Ordering::Release);
                }
            } else {
                // Before the first audio after a load/seek it's buffering, not a dropout.
                if self.shared.played.load(Ordering::Relaxed) > 0 {
                    self.shared.underruns.fetch_add(1, Ordering::Relaxed);
                    stats.underrun = frames - done;
                }
                self.shared.starved.store(true, Ordering::Relaxed);
            }
        } else {
            self.shared.starved.store(false, Ordering::Relaxed);
        }
        stats
    }
}

/// One callback's worth, for the null sink's capture.
struct RenderStats {
    playing: bool,
    /// Frames from the ring.
    delivered: usize,
    /// Frames of silence filled in because the ring ran dry mid-stream.
    underrun: usize,
}

fn open_output(output: Output) -> Result<(Arc<RenderShared>, rtrb::Producer<f32>, Sink)> {
    let make_shared = |rate: u32| {
        let (producer, consumer) = ring_for(rate);
        let shared = Arc::new(RenderShared {
            consumer: Mutex::new(consumer),
            playing: AtomicBool::new(false),
            volume: AtomicU32::new(1f32.to_bits()),
            played: AtomicU64::new(0),
            source_done: AtomicBool::new(false),
            drained: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
            starved: AtomicBool::new(false),
            eq: Mutex::new(None),
            tempo: Mutex::new(None),
            speed: AtomicU32::new(1f32.to_bits()),
            held: AtomicU64::new(0),
            limiter_on: AtomicBool::new(true),
            limiter_gain: AtomicU32::new(1f32.to_bits()),
            flushes: AtomicU64::new(0),
            device_latency: AtomicU64::new(0),
            rate,
            capture: Mutex::new(None),
            null_output: matches!(output, Output::Null { .. }),
        });
        (shared, producer)
    };
    match output {
        Output::Null { sample_rate, realtime } => {
            let (shared, producer) = make_shared(sample_rate);
            let stop = Arc::new(AtomicBool::new(false));
            let (stop2, render_shared) = (stop.clone(), shared.clone());
            std::thread::Builder::new()
                .name("swiftcloud-null-sink".into())
                .spawn(move || {
                    let mut renderer = Renderer::new(render_shared);
                    let mut buf = vec![0f32; 1024 * 2];
                    let period = Duration::from_secs_f64(1024.0 / f64::from(sample_rate));
                    // Paced by absolute deadlines (sleep overshoots, especially with
                    // timer coalescing), like a device clock.
                    let mut deadline = std::time::Instant::now();
                    while !stop2.load(Ordering::Relaxed) {
                        // As fast as possible, but never running dry mid-stream: wait for
                        // the engine instead (a full buffer, or the end of the stream).
                        if !realtime
                            && !(renderer.shared.playing.load(Ordering::Acquire)
                                && (renderer.available_frames() >= renderer.needs(1024)
                                    || renderer.shared.source_done.load(Ordering::Acquire)))
                        {
                            std::thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        let stats = renderer.render(&mut buf, 2);
                        if let Some(c) = renderer.shared.capture.lock().unwrap().as_mut() {
                            if realtime || stats.playing {
                                if stats.underrun > 0 {
                                    let at = (c.samples.len() / 2 + stats.delivered) as u64;
                                    c.underruns.push((at, stats.underrun as u64));
                                }
                                c.samples.extend_from_slice(&buf);
                                c.delivered += stats.delivered as u64;
                            }
                        }
                        if realtime {
                            deadline += period;
                            let now = std::time::Instant::now();
                            if deadline > now {
                                std::thread::sleep(deadline - now);
                            } else if now - deadline > Duration::from_millis(200) {
                                deadline = now; // stalled (e.g. suspended): don't race to catch up
                            }
                        } else if stats.delivered == 0 {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }
                })
                .map_err(|e| Error::Audio(e.to_string()))?;
            Ok((shared, producer, Sink::Null { _guard: NullSink { stop } }))
        }
        Output::Device => {
            let mut first = None;
            for (name, device) in output_devices() {
                match open_device(&device, make_shared) {
                    Ok((shared, producer, stream)) => {
                        if first.is_some() {
                            crate::diag!("[ubc] output: \"{name}\" instead of the default");
                        }
                        return Ok((shared, producer, Sink::Device(stream)));
                    }
                    Err(e) => {
                        crate::diag!("[ubc] output \"{name}\": {e}");
                        first.get_or_insert(e);
                    }
                }
            }
            let e = first.unwrap_or_else(|| Error::Audio("no output device".into()));
            // ALSA's default is the card itself when its PipeWire / PulseAudio plugin is missing,
            // and the sound server has the card.
            #[cfg(target_os = "linux")]
            let e = match e {
                Error::Audio(why) => Error::Audio(format!("install pipewire-alsa or pulseaudio-alsa ({why})")),
                other => other,
            };
            Err(e)
        }
    }
}

/// The outputs to try, in order: the default, and on Linux the sound servers' own PCMs (a
/// system whose ALSA default isn't routed to PipeWire or PulseAudio).
fn output_devices() -> Vec<(String, cpal::Device)> {
    use cpal::traits::HostTrait;
    let host = cpal::default_host();
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut devices: Vec<_> = host.default_output_device().map(|d| ("default".to_string(), d)).into_iter().collect();
    #[cfg(target_os = "linux")]
    {
        use cpal::traits::DeviceTrait;
        // Listing opens every PCM, so only when the default can't be used.
        let usable = devices.first().is_some_and(|(_, d)| d.default_output_config().is_ok());
        if !usable {
            let mut named: Vec<(usize, String, cpal::Device)> = host
                .output_devices()
                .into_iter()
                .flatten()
                .filter_map(|d| d.name().ok().map(|n| (n, d)))
                .filter_map(|(n, d)| fallback_rank(&n).map(|r| (r, n, d)))
                .collect();
            named.sort_by_key(|(rank, ..)| *rank);
            devices.extend(named.into_iter().map(|(_, n, d)| (n, d)));
        }
    }
    devices
}

/// Where an ALSA PCM comes among the stand-ins for a default that can't be opened.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn fallback_rank(name: &str) -> Option<usize> {
    ["pipewire", "pulse", "sysdefault:", "plughw:"].iter().position(|p| match p.strip_suffix(':') {
        Some(_) => name.starts_with(p),
        None => name == *p,
    })
}

/// Of a device's ranges, the one for 48 kHz float in as many channels as its default has.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn session_rate(
    ranges: impl Iterator<Item = cpal::SupportedStreamConfigRange>,
    channels: u16,
) -> Option<cpal::SupportedStreamConfig> {
    ranges
        .filter(|r| r.sample_format() == cpal::SampleFormat::F32 && r.channels() == channels)
        .find_map(|r| r.try_with_sample_rate(cpal::SampleRate(48_000)))
}

type OpenedOutput = (Arc<RenderShared>, rtrb::Producer<f32>, cpal::Stream);

fn open_device(
    device: &cpal::Device,
    make_shared: impl Fn(u32) -> (Arc<RenderShared>, rtrb::Producer<f32>),
) -> Result<OpenedOutput> {
    use cpal::traits::DeviceTrait;
    let supported = device.default_output_config().map_err(|e| Error::Audio(e.to_string()))?;
    // Linux's cpal host is ALSA: against PipeWire its default answer is 44100,
    // so every 44.1 kHz master gets resampled by ALSA's plug layer AND again at
    // the 48 kHz server (easyeffects, the USB headset). Prefer the session rate:
    // 48 kHz when the device offers it, so the engine's own resampler (rubato,
    // bit-faithful to the master's rate) is the only conversion.
    #[cfg(target_os = "linux")]
    let supported = device
        .supported_output_configs()
        .ok()
        .and_then(|ranges| session_rate(ranges, supported.channels()))
        .unwrap_or(supported);
    // The device's own default rate/format: opening the stream never changes the
    // device's configuration.
    let config: cpal::StreamConfig = supported.config();
    let channels = usize::from(config.channels);
    let (shared, producer) = make_shared(config.sample_rate.0);
    let mut renderer = Renderer::new(shared.clone());
    let err = |e: cpal::StreamError| crate::diag!("[ubc] output error: {e}");
    // When this buffer's first frame will be heard (the device's timestamps), plus
    // the buffer: the position read between callbacks never runs ahead of the sound.
    let rate = f64::from(config.sample_rate.0);
    let timing = shared.clone();
    let note_latency = move |info: &cpal::OutputCallbackInfo, frames: usize| {
        let ts = info.timestamp();
        let ahead = ts.playback.duration_since(&ts.callback).map_or(0.0, |d| d.as_secs_f64());
        timing.device_latency.store((ahead * rate).round() as u64 + frames as u64, Ordering::Relaxed);
    };
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => device.build_output_stream(
            &config,
            move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                note_latency(info, data.len() / channels.max(1));
                renderer.render(data, channels);
            },
            err,
            None,
        ),
        cpal::SampleFormat::I16 => {
            let mut tmp: Vec<f32> = Vec::new();
            device.build_output_stream(
                &config,
                move |data: &mut [i16], info: &cpal::OutputCallbackInfo| {
                    note_latency(info, data.len() / channels.max(1));
                    tmp.resize(data.len(), 0.0);
                    renderer.render(&mut tmp, channels);
                    for (d, s) in data.iter_mut().zip(&tmp) {
                        *d = (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
                    }
                },
                err,
                None,
            )
        }
        other => return Err(Error::Audio(format!("unsupported output format {other:?}"))),
    }
    .map_err(|e| Error::Audio(e.to_string()))?;
    Ok((shared, producer, stream))
}

/// The default output device's name and configuration (opens nothing).
pub fn default_output_description() -> Result<String> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or_else(|| Error::Audio("no output device".into()))?;
    let config = device.default_output_config().map_err(|e| Error::Audio(e.to_string()))?;
    Ok(format!(
        "{} ({:?}): {} Hz, {} ch, {:?}",
        device.name().unwrap_or_default(),
        host.id(),
        config.sample_rate().0,
        config.channels(),
        config.sample_format()
    ))
}

/// Opens the default output with a silent callback for `seconds` and reports how many
/// callbacks ran (init check without making a sound).
pub fn probe_output_silently(seconds: f64) -> Result<u64> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or_else(|| Error::Audio("no output device".into()))?;
    let supported = device.default_output_config().map_err(|e| Error::Audio(e.to_string()))?;
    if supported.sample_format() != cpal::SampleFormat::F32 {
        return Err(Error::Audio(format!("probe expects f32, device is {:?}", supported.sample_format())));
    }
    let calls = Arc::new(AtomicU64::new(0));
    let counter = calls.clone();
    let stream = device
        .build_output_stream(
            &supported.config(),
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                data.fill(0.0);
                counter.fetch_add(1, Ordering::Relaxed);
            },
            |e| crate::diag!("[ubc] output error: {e}"),
            None,
        )
        .map_err(|e| Error::Audio(e.to_string()))?;
    stream.play().map_err(|e| Error::Audio(e.to_string()))?;
    std::thread::sleep(Duration::from_secs_f64(seconds));
    drop(stream);
    Ok(calls.load(Ordering::Relaxed))
}

#[cfg(test)]
#[path = "player_gapless_tests.rs"]
mod gapless_tests;

#[cfg(test)]
#[path = "player_tempo_tests.rs"]
mod tempo_tests;

#[cfg(test)]
#[path = "player_skip_tests.rs"]
mod skip_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_keeps_length_and_timing() {
        let mut r = Stretch::new(44_100, 48_000);
        // An impulse at 0.5 s, fed in odd-sized blocks.
        let n = 44_100;
        let mut input = vec![0f32; n * 2];
        input[2 * 22_050] = 1.0;
        input[2 * 22_050 + 1] = 1.0;
        let mut out = Vec::new();
        for block in input.chunks(2 * 997) {
            r.process(block, &mut out);
        }
        r.finish(&mut out);
        assert_eq!(out.len() / 2, 48_000, "output length follows the rate ratio");
        let peak = out.chunks_exact(2).enumerate().max_by(|a, b| a.1[0].total_cmp(&b.1[0])).unwrap().0;
        assert!((peak as i64 - 24_000).abs() <= 1, "impulse at frame {peak}, expected 24000 (delay compensated)");
        // After a reset (seek) the delay is compensated again.
        r.reset();
        let mut out2 = Vec::new();
        r.process(&input, &mut out2);
        r.finish(&mut out2);
        assert_eq!(out2.len(), out.len());
    }

    #[test]
    fn stereo_conversion() {
        assert_eq!(to_stereo(&[1.0, 2.0], 1), vec![1.0, 1.0, 2.0, 2.0]);
        assert_eq!(to_stereo(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 3), vec![1.0, 2.0, 4.0, 5.0]);
    }

    /// The position is what's heard: the frames the sink took from the ring less the
    /// limiter's look-ahead still in flight, never before the seek target, and all of
    /// it once the track has ended.
    #[test]
    fn the_stand_ins_for_a_default_output_are_the_sound_servers_then_the_cards() {
        let mut names = vec![
            "hw:CARD=PCH",
            "plughw:CARD=PCH,DEV=0",
            "pulse",
            "surround51:CARD=PCH",
            "sysdefault:CARD=PCH",
            "pipewire",
        ];
        names.retain(|n| fallback_rank(n).is_some());
        names.sort_by_key(|n| fallback_rank(n));
        assert_eq!(names, ["pipewire", "pulse", "sysdefault:CARD=PCH", "plughw:CARD=PCH,DEV=0"]);
        assert_eq!((fallback_rank("sysdefault"), fallback_rank("pulseaudio")), (None, None));
    }

    /// ALSA lists mono first; the stream stays stereo.
    #[test]
    fn the_session_rate_keeps_the_default_channels() {
        use cpal::{SampleFormat, SampleRate, SupportedBufferSize, SupportedStreamConfigRange};
        let range = |channels, format| {
            let buffer = SupportedBufferSize::Range { min: 64, max: 8192 };
            SupportedStreamConfigRange::new(channels, SampleRate(4000), SampleRate(192_000), buffer, format)
        };
        let ranges = [range(1, SampleFormat::F32), range(2, SampleFormat::I16), range(2, SampleFormat::F32)];
        let got = session_rate(ranges.into_iter(), 2).unwrap();
        assert_eq!((got.channels(), got.sample_rate().0, got.sample_format()), (2, 48_000, SampleFormat::F32));
        assert!(session_rate(ranges.into_iter(), 6).is_none());
    }

    /// Opens the output without playing (nothing is heard).
    #[test]
    #[ignore = "needs an audio device"]
    fn opens_the_real_output() {
        match open_output(Output::Device) {
            Ok((shared, ..)) => println!("opened at {} Hz", shared.rate),
            Err(e) => println!("refused: {e}"),
        }
    }

    #[test]
    fn position_subtracts_the_output_latency() {
        use crate::fixture::FixtureSpec;
        let Some(server) = crate::fixture::tests::server(vec![FixtureSpec::aac("tone", 48_000, 2, 480.0, 98_304)])
        else {
            return;
        };
        let p = Player::new(server.resolver(), Output::Null { sample_rate: 48_000, realtime: true }).unwrap();
        let (tx, rx) = channel();
        p.set_event_handler(move |e| {
            let _ = tx.send(e);
        });
        let wait = |want: fn(&PlayerEvent) -> bool| loop {
            match rx.recv_timeout(Duration::from_secs(20)).expect("event") {
                PlayerEvent::Error { message, .. } => panic!("{message}"),
                e if want(&e) => break,
                _ => {}
            }
        };
        let latency = p.output_latency_frames();
        let rate = 48_000.0;
        p.load(server.track("tone"), false);
        wait(|e| matches!(e, PlayerEvent::Ready { .. }));
        std::thread::sleep(Duration::from_millis(200)); // the ring fills
        let s = p.state();
        assert_eq!((s.position, s.output_latency), (0.0, latency as f64 / rate), "before playing");
        // Play a moment and pause: the sink took `delivered` frames, `latency` of them
        // are still in the limiter (and are heard first when playback resumes).
        let run = |p: &Player| {
            p.start_capture();
            p.play();
            wait(|e| matches!(e, PlayerEvent::Playing));
            std::thread::sleep(Duration::from_millis(300));
            p.pause();
            wait(|e| matches!(e, PlayerEvent::Paused));
            std::thread::sleep(Duration::from_millis(50));
            p.take_capture().unwrap().delivered
        };
        let delivered = run(&p);
        let heard = p.state().position;
        eprintln!(
            "paused after {delivered} frames taken from the ring: position {heard:.6} s = {:.1} frames \
             (latency {latency} frames, {:.2} ms)",
            heard * rate,
            latency as f64 / rate * 1000.0
        );
        assert!(delivered > latency + 4800, "{delivered}");
        assert_eq!(heard, (delivered - latency) as f64 / rate);
        // After a seek the position starts at the target (not 2 ms before it).
        p.seek(1.0);
        wait(|e| matches!(e, PlayerEvent::Seeked { .. }));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(p.state().position, 1.0);
        let delivered = run(&p);
        assert_eq!(p.state().position, 1.0 + (delivered - latency) as f64 / rate);
        // Played to the end, nothing is left in flight.
        p.play();
        wait(|e| matches!(e, PlayerEvent::Ended { .. }));
        let s = p.state();
        assert!((s.position - 98_304.0 / rate).abs() < 1e-9, "{} at the end", s.position);
    }

    /// Bass Boost (no preamp cut) on a loud 65 Hz track, through the whole player:
    /// the limiter holds the output at the ceiling; off, it goes over full scale.
    #[test]
    fn limiter_holds_boosted_output_under_the_ceiling() {
        use crate::fixture::FixtureSpec;
        let Some(server) =
            crate::fixture::tests::server(vec![FixtureSpec::aac("bass", 48_000, 2, 65.0, 98_304).amplitude(0.7)])
        else {
            return;
        };
        let run = |limiter: bool| {
            let p = Player::new(server.resolver(), Output::Null { sample_rate: 48_000, realtime: false }).unwrap();
            let (tx, rx) = channel();
            p.set_event_handler(move |e| {
                let _ = tx.send(e);
            });
            p.set_eq(Some(EqPreset::bass_boost()));
            p.set_limiter(limiter);
            p.start_capture();
            p.load(server.track("bass"), true);
            let mut reduction = 0f32;
            loop {
                match rx.recv_timeout(Duration::from_millis(1)) {
                    Ok(PlayerEvent::Ended { .. }) => break,
                    Ok(PlayerEvent::Error { message, .. }) => panic!("{message}"),
                    _ => reduction = reduction.max(p.state().limiter_reduction_db),
                }
            }
            let cap = p.take_capture().unwrap();
            let peak = cap.samples.iter().fold(0f32, |m, x| m.max(x.abs()));
            (20.0 * peak.log10(), reduction, p.state().limiter)
        };
        let (on, reduction, state_on) = run(true);
        let (off, _, state_off) = run(false);
        eprintln!("65 Hz at -3 dBFS + Bass Boost: peak {off:+.2} dBFS unlimited, {on:+.2} dBFS limited (reduction up to {reduction:.2} dB)");
        assert!((state_on, state_off) == (true, false));
        assert!(off > 3.0, "the boost should go over full scale: {off}");
        assert!(on <= limiter::DEFAULT_CEILING_DB + 1e-4, "limited peak {on}");
        assert!(reduction > 3.0, "{reduction}");
    }
}
