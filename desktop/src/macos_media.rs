//! macOS Now Playing and media keys: `MPNowPlayingInfoCenter` (title, artist, artwork, elapsed
//! time, rate) and `MPRemoteCommandCenter` (play, pause, toggle, next, previous, seek, like),
//! the Mac app's `PlayerEngine.updateNowPlayingInfo` / `installRemoteCommands` / `showIdle`.
//! The metadata mapping and the push rules are plain data in `nowinfo.rs`; this file only
//! applies them. Everything runs on the main thread (the UI thread on macOS), except the
//! artwork download, which has its own short-lived thread.
//!
//!   UI thread ── publish(MediaState) ──▶ MPNowPlayingInfoCenter / playbackState
//!   media key ── MPRemoteCommand handler ── deliver ──▶ invoke_from_event_loop ──▶ controller
//!
//! Media keys go to the app that last reported `.playing`; a paused report alone doesn't
//! register. For a restored track (paused at launch) the session therefore reports
//! `.playing` for a second, once, like `PlayerEngine.showIdle` (no audio is involved).
//!
//! `--second-instance` and parity runs never get here: `media::open(false)` returns None, so
//! nothing is registered with the command center and the user's player keeps the keys.

use std::cell::RefCell;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker, Message};
use objc2_app_kit::NSImage;
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
use objc2_media_player::{
    MPChangePlaybackPositionCommandEvent, MPMediaItemArtwork, MPMediaItemPropertyAlbumTitle, MPMediaItemPropertyArtist,
    MPMediaItemPropertyArtwork, MPMediaItemPropertyPlaybackDuration, MPMediaItemPropertyTitle, MPNowPlayingInfoCenter,
    MPNowPlayingInfoPropertyElapsedPlaybackTime, MPNowPlayingInfoPropertyPlaybackRate, MPNowPlayingPlaybackState,
    MPRemoteCommand, MPRemoteCommandCenter, MPRemoteCommandEvent, MPRemoteCommandHandlerStatus,
};

use crate::media::{MediaCommand, MediaSession, MediaState, MediaStatus};
use crate::nowinfo::{self, Info, Pushed};

type Deliver = fn(MediaCommand);

/// The command delivery and the Like hooks, for the remote commands and the Dock menu.
static DELIVER: OnceLock<Deliver> = OnceLock::new();

/// What the Like command needs from the pages (the bar's heart): set from main.rs.
pub struct LikeHooks {
    /// Toggle the current track's like.
    pub toggle: Box<dyn Fn()>,
    /// Whether the current track is liked; None when it can't be (a local file, no track).
    pub liked: Box<dyn Fn() -> Option<bool>>,
}

struct Art {
    id: i64,
    url: String,
    /// None while it is still loading (or failed).
    artwork: Option<Retained<MPMediaItemArtwork>>,
    generation: u32,
}

#[derive(Default)]
struct State {
    published: MediaState,
    last: Option<Pushed>,
    art: Option<Art>,
    art_generation: u32,
    claimed: bool,
    claim_timer: slint::Timer,
    like: Option<LikeHooks>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Hand the pages' like action to the Like command and the Dock menu (UI thread, once).
pub fn set_like_hooks(hooks: LikeHooks) {
    STATE.with(|s| s.borrow_mut().like = Some(hooks));
}

/// Send a command to the controller (from the Dock menu).
pub fn send(command: MediaCommand) {
    if let Some(deliver) = DELIVER.get() {
        deliver(command);
    }
}

/// Toggle the current track's like, on the UI thread, if it can be liked.
pub fn toggle_like() {
    let hooks = STATE.with(|s| s.borrow_mut().like.take());
    if let Some(h) = &hooks {
        if (h.liked)().is_some() {
            (h.toggle)();
        }
    }
    STATE.with(|s| s.borrow_mut().like = hooks);
}

/// Whether the current track is liked (None: it can't be).
pub fn liked() -> Option<bool> {
    let hooks = STATE.with(|s| s.borrow_mut().like.take());
    let liked = hooks.as_ref().and_then(|h| (h.liked)());
    STATE.with(|s| s.borrow_mut().like = hooks);
    liked
}

/// The last state the controller published (for the Dock menu).
pub fn published() -> MediaState {
    STATE.with(|s| s.borrow().published.clone())
}

pub struct MacMedia;

impl MacMedia {
    /// Registers the remote commands. None off the main thread or when already started.
    pub fn start(deliver: Deliver) -> Option<Self> {
        MainThreadMarker::new()?;
        DELIVER.set(deliver).ok()?;
        install_remote_commands(deliver);
        Some(Self)
    }
}

impl MediaSession for MacMedia {
    fn publish(&self, state: &MediaState, seeked: bool) {
        // The Dock menu needs the NSApplication delegate, which winit creates with its event
        // loop: the first publishes after that install it.
        crate::dockmenu::install();
        STATE.with(|s| s.borrow_mut().published = state.clone());
        let Some(info) = nowinfo::info(state) else {
            clear();
            return;
        };
        let id = state.track.as_ref().map_or(0, |t| t.id);
        track_artwork(state);
        let art = STATE.with(|s| s.borrow().art.as_ref().map_or(0, |a| a.generation));
        let now = Instant::now();
        let push = STATE.with(|s| nowinfo::should_push(s.borrow().last.as_ref(), id, &info, art, seeked, now));
        if push {
            apply(state, id, info, art, now);
        }
        let claim = STATE.with(|s| {
            let mut s = s.borrow_mut();
            let due = nowinfo::needs_idle_claim(s.claimed, state);
            s.claimed |= state.track.is_some();
            due
        });
        if claim {
            claim_media_keys();
        }
    }
}

/// Nothing is playing and nothing is restored: the widget goes empty (`MPNowPlayingInfoCenter
/// .nowPlayingInfo = nil`, `.stopped`).
fn clear() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.last = None;
        s.art = None;
    });
    // SAFETY: MPNowPlayingInfoCenter is used from the main thread, like the Mac app does.
    unsafe {
        let center = MPNowPlayingInfoCenter::defaultCenter();
        center.setNowPlayingInfo(None);
        center.setPlaybackState(MPNowPlayingPlaybackState::Stopped);
    }
}

fn apply(state: &MediaState, id: i64, info: Info, art: u32, at: Instant) {
    let artwork = STATE.with(|s| s.borrow().art.as_ref().and_then(|a| a.artwork.clone()));
    set_now_playing(&info, artwork.as_deref());
    // macOS routes the media keys and Control Center to the app reporting .playing.
    let playback = if state.status == MediaStatus::Playing {
        MPNowPlayingPlaybackState::Playing
    } else {
        MPNowPlayingPlaybackState::Paused
    };
    // SAFETY: main thread; a plain property set.
    unsafe { MPNowPlayingInfoCenter::defaultCenter().setPlaybackState(playback) };
    STATE.with(|s| s.borrow_mut().last = Some(Pushed { id, info, art, at }));
}

fn set_now_playing(info: &Info, artwork: Option<&MPMediaItemArtwork>) {
    let number = |v: f64| -> Retained<AnyObject> {
        // SAFETY: NSNumber is an NSObject.
        unsafe { Retained::cast_unchecked(NSNumber::new_f64(v)) }
    };
    let string = |v: &str| -> Retained<AnyObject> {
        // SAFETY: NSString is an NSObject.
        unsafe { Retained::cast_unchecked(NSString::from_str(v)) }
    };
    // SAFETY: the keys are the framework's own constants.
    let (title, artist, album, duration, elapsed, rate, artwork_key) = unsafe {
        (
            MPMediaItemPropertyTitle,
            MPMediaItemPropertyArtist,
            MPMediaItemPropertyAlbumTitle,
            MPMediaItemPropertyPlaybackDuration,
            MPNowPlayingInfoPropertyElapsedPlaybackTime,
            MPNowPlayingInfoPropertyPlaybackRate,
            MPMediaItemPropertyArtwork,
        )
    };
    let mut keys: Vec<&NSString> = vec![title, artist, duration, elapsed, rate];
    let mut values =
        vec![string(&info.title), string(&info.artist), number(info.duration), number(info.elapsed), number(info.rate)];
    if let Some(album_title) = &info.album {
        keys.push(album);
        values.push(string(album_title));
    }
    if let Some(art) = artwork {
        keys.push(artwork_key);
        // SAFETY: MPMediaItemArtwork is an NSObject.
        values.push(unsafe { Retained::cast_unchecked(art.retain()) });
    }
    let dict = NSDictionary::from_retained_objects(&keys, &values);
    // SAFETY: a dictionary of the documented key types (NSString keys; NSString, NSNumber and
    // MPMediaItemArtwork values).
    unsafe { MPNowPlayingInfoCenter::defaultCenter().setNowPlayingInfo(Some(&dict)) };
}

/// `showIdle`: report `.playing` for a moment so the media keys come to this app, then the
/// real state again (a track played in the meantime has already reported its own).
fn claim_media_keys() {
    // SAFETY: main thread; a plain property set.
    unsafe { MPNowPlayingInfoCenter::defaultCenter().setPlaybackState(MPNowPlayingPlaybackState::Playing) };
    STATE.with(|s| {
        s.borrow().claim_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(nowinfo::IDLE_CLAIM_SECS),
            || {
                let (state, id, info, art) = STATE.with(|s| {
                    let s = s.borrow();
                    let id = s.published.track.as_ref().map_or(0, |t| t.id);
                    (s.published.clone(), id, nowinfo::info(&s.published), s.art.as_ref().map_or(0, |a| a.generation))
                });
                if let Some(info) = info {
                    apply(&state, id, info, art, Instant::now());
                }
            },
        );
    });
}

// ---------------------------------------------------------------- remote commands

/// `installRemoteCommands`. The handlers are kept by the command center for the life of
/// the process; each only hands the command to the UI thread.
fn install_remote_commands(deliver: Deliver) {
    // SAFETY: MediaPlayer's documented API, on the main thread. The handler blocks are copied by
    // the command center; the returned tokens are dropped (the targets stay registered).
    unsafe {
        let center = MPRemoteCommandCenter::sharedCommandCenter();
        let simple = |command: &MPRemoteCommand, what: MediaCommand| {
            let block = RcBlock::new(move |_event: NonNull<MPRemoteCommandEvent>| {
                deliver(what.clone());
                MPRemoteCommandHandlerStatus::Success
            });
            let _ = command.addTargetWithHandler(&block);
        };
        simple(&center.playCommand(), MediaCommand::Play);
        simple(&center.pauseCommand(), MediaCommand::Pause);
        simple(&center.togglePlayPauseCommand(), MediaCommand::PlayPause);
        simple(&center.nextTrackCommand(), MediaCommand::Next);
        simple(&center.previousTrackCommand(), MediaCommand::Previous);
        let seek = RcBlock::new(move |event: NonNull<MPRemoteCommandEvent>| {
            // The center sends this command's own event class.
            let event = event.cast::<MPChangePlaybackPositionCommandEvent>();
            deliver(MediaCommand::SeekTo(event.as_ref().positionTime()));
            MPRemoteCommandHandlerStatus::Success
        });
        let _ = center.changePlaybackPositionCommand().addTargetWithHandler(&seek);
        // changeVolumeCommand doesn't exist on macOS: the volume lives in the app.
        let like = RcBlock::new(|_event: NonNull<MPRemoteCommandEvent>| {
            let _ = slint::invoke_from_event_loop(toggle_like);
            MPRemoteCommandHandlerStatus::Success
        });
        let _ = center.likeCommand().addTargetWithHandler(&like);
    }
}

// ---------------------------------------------------------------- artwork

/// Starts fetching the artwork of a new track (`loadArtwork`); a track change drops the old one
/// at once so it is never shown for the wrong song.
fn track_artwork(state: &MediaState) {
    let Some(track) = &state.track else { return };
    let Some(url) = track.art_url.clone() else {
        STATE.with(|s| s.borrow_mut().art = None);
        return;
    };
    let id = track.id;
    let fresh = STATE.with(|s| {
        let mut s = s.borrow_mut();
        // A cover that was a remote URL and is now the cached file (same track): load again.
        if s.art.as_ref().is_some_and(|a| a.id == id && a.url == url) {
            return false;
        }
        s.art_generation += 1;
        let generation = s.art_generation;
        s.art = Some(Art { id, url: url.clone(), artwork: None, generation });
        true
    });
    if !fresh {
        return;
    }
    let spawned = std::thread::Builder::new().name("swiftcloud-nowplaying-art".into()).spawn(move || {
        let Some(artwork) = load_artwork(&url) else { return };
        let artwork = SendArtwork(artwork);
        let _ = slint::invoke_from_event_loop(move || {
            let artwork = artwork.into_inner();
            let again = STATE.with(|s| {
                let mut s = s.borrow_mut();
                if !s.art.as_ref().is_some_and(|a| a.id == id && a.url == url) {
                    return None;
                }
                s.art_generation += 1;
                let generation = s.art_generation;
                let a = s.art.as_mut()?;
                a.artwork = Some(artwork);
                a.generation = generation;
                Some(s.published.clone())
            });
            // The new artwork goes out with the current state (the generation changed).
            if let Some(state) = again {
                MacMedia.publish(&state, false);
            }
        });
    });
    if spawned.is_err() {
        STATE.with(|s| s.borrow_mut().art = None);
    }
}

/// The artwork object is created on the loader thread and used on the main thread; it is
/// immutable after creation (the framework calls its image handler from any thread).
struct SendArtwork(Retained<MPMediaItemArtwork>);

// SAFETY: see above; the wrapper is moved, never shared.
unsafe impl Send for SendArtwork {}

impl SendArtwork {
    fn into_inner(self) -> Retained<MPMediaItemArtwork> {
        self.0
    }
}

fn load_artwork(url: &str) -> Option<Retained<MPMediaItemArtwork>> {
    let image = match url.strip_prefix("file://") {
        Some(path) => NSImage::initWithContentsOfFile(NSImage::alloc(), &NSString::from_str(path)),
        None => {
            let url = NSURL::URLWithString(&NSString::from_str(url))?;
            NSImage::initWithContentsOfURL(NSImage::alloc(), &url)
        }
    }?;
    let size = image.size();
    if size.width <= 0.0 || size.height <= 0.0 {
        return None;
    }
    let bounds = CGSize { width: size.width, height: size.height };
    let handler = RcBlock::new(move |_wanted: CGSize| NonNull::from(&*image));
    // SAFETY: the handler returns a valid NSImage that the block keeps alive.
    Some(unsafe {
        MPMediaItemArtwork::initWithBoundsSize_requestHandler(MPMediaItemArtwork::alloc(), bounds, &handler)
    })
}
