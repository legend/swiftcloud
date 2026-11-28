//! Windows media keys and the system media overlay (the volume flyout, the lock screen,
//! Bluetooth headsets): the System Media Transport Controls, WinRT's
//! `SystemMediaTransportControls`. The Windows counterpart of MPRIS (`mpris.rs`) and of the
//! Mac's Now Playing (`macos_media.rs`): the same `MediaSession` shape, and the same
//! metadata mapping and push rules (`nowinfo.rs`).
//!
//!   UI thread ── publish(MediaState) ──▶ DisplayUpdater + timeline + playback status
//!   media key ── ButtonPressed / PlaybackPositionChangeRequested (WinRT thread) ── deliver ──▶ controller
//!
//! Why the `windows` crate and not `souvlaki`: souvlaki's Windows backend is created from the
//! window's HWND, which Slint's winit backend makes only once the event loop runs (after
//! `media::open`), so it would need a hook into window creation, and everything this session
//! needs (metadata, a seekable timeline, the five buttons, the position request) is a few
//! WinRT calls. The `windows` crate is already in the lock file (through Slint), and here the
//! control comes from a `MediaPlayer` that never plays (its own command manager switched off),
//! which needs no window at all.
//!
//! The overlay's app name and icon come from the process's AppUserModelID (`nowinfo::APP_ID`);
//! the installer registers the same ID's display name and icon
//! (packaging/windows/installer.nsi; a test keeps the two equal).
//!
//! A failure to create the session (no WinRT media stack, e.g. Windows N without the Media
//! Feature Pack) is logged once and publishing then goes nowhere.

use std::cell::RefCell;
use std::time::Instant;

use windows::core::HSTRING;
use windows::Foundation::{TimeSpan, TypedEventHandler, Uri};
use windows::Media::Playback::MediaPlayer;
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs, SystemMediaTransportControls,
    SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
    SystemMediaTransportControlsTimelineProperties,
};
use windows::Storage::Streams::RandomAccessStreamReference;
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

use crate::media::{MediaCommand, MediaSession, MediaState, MediaStatus};
use crate::nowinfo::{self, Info, Pushed};

type Deliver = fn(MediaCommand);

pub struct Smtc {
    /// Kept alive: the transport controls belong to this player.
    _player: MediaPlayer,
    controls: SystemMediaTransportControls,
    last: RefCell<Option<Pushed>>,
    /// The cover shown now: (track id, URL).
    art: RefCell<Option<(i64, String)>>,
    art_generation: RefCell<u32>,
}

impl Smtc {
    /// Creates the controls and starts listening to the keys.
    pub fn start(deliver: Deliver) -> Option<Self> {
        match Self::create(deliver) {
            Ok(s) => Some(s),
            Err(e) => {
                swiftcloud_core::diag!("[smtc] not available: {e}");
                None
            }
        }
    }

    fn create(deliver: Deliver) -> windows::core::Result<Self> {
        // SAFETY: a plain call with a wide string that outlives it.
        unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(nowinfo::APP_ID))? };
        let player = MediaPlayer::new()?;
        // The player must not drive the controls itself: it has nothing to play.
        player.CommandManager()?.SetIsEnabled(false)?;
        let controls = player.SystemMediaTransportControls()?;
        controls.SetIsEnabled(true)?;
        controls.SetIsPlayEnabled(true)?;
        controls.SetIsPauseEnabled(true)?;
        controls.SetIsStopEnabled(true)?;
        controls.SetIsNextEnabled(true)?;
        controls.SetIsPreviousEnabled(true)?;
        controls.SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
        controls.ButtonPressed(&TypedEventHandler::new(
            move |_: windows::core::Ref<SystemMediaTransportControls>,
                  args: windows::core::Ref<SystemMediaTransportControlsButtonPressedEventArgs>| {
                if let Some(command) = args.as_ref().and_then(|a| a.Button().ok()).and_then(command_for) {
                    deliver(command);
                }
                Ok(())
            },
        ))?;
        controls.PlaybackPositionChangeRequested(&TypedEventHandler::<
            SystemMediaTransportControls,
            PlaybackPositionChangeRequestedEventArgs,
        >::new(move |_, args| {
            if let Some(position) = args.as_ref().and_then(|a| a.RequestedPlaybackPosition().ok()) {
                deliver(MediaCommand::SeekTo(position.Duration as f64 / 10_000_000.0));
            }
            Ok(())
        }))?;
        Ok(Self {
            _player: player,
            controls,
            last: RefCell::new(None),
            art: RefCell::new(None),
            art_generation: RefCell::new(0),
        })
    }

    /// `meta`: the title, artist, album or cover changed (the timeline and status go out always).
    fn apply(
        &self,
        state: &MediaState,
        id: i64,
        info: Info,
        art: u32,
        meta: bool,
        at: Instant,
    ) -> windows::core::Result<()> {
        let updater = self.controls.DisplayUpdater()?;
        if meta {
            updater.SetType(MediaPlaybackType::Music)?;
            let music = updater.MusicProperties()?;
            music.SetTitle(&HSTRING::from(info.title.as_str()))?;
            music.SetArtist(&HSTRING::from(info.artist.as_str()))?;
            music.SetAlbumTitle(&HSTRING::from(info.album.as_deref().unwrap_or("")))?;
            match self.art.borrow().as_ref() {
                Some((_, url)) => {
                    let uri = Uri::CreateUri(&HSTRING::from(nowinfo::art_uri(url)))?;
                    updater.SetThumbnail(&RandomAccessStreamReference::CreateFromUri(&uri)?)?;
                }
                None => updater.SetThumbnail(None::<&RandomAccessStreamReference>)?,
            }
            updater.Update()?;
        }
        let timeline = SystemMediaTransportControlsTimelineProperties::new()?;
        let span = |secs: f64| TimeSpan { Duration: nowinfo::ticks(secs) };
        timeline.SetStartTime(span(0.0))?;
        timeline.SetMinSeekTime(span(0.0))?;
        timeline.SetEndTime(span(info.duration))?;
        timeline.SetMaxSeekTime(span(info.duration))?;
        timeline.SetPosition(span(info.elapsed.min(info.duration.max(info.elapsed))))?;
        self.controls.UpdateTimelineProperties(&timeline)?;
        self.controls.SetPlaybackStatus(match state.status {
            MediaStatus::Playing => MediaPlaybackStatus::Playing,
            MediaStatus::Paused => MediaPlaybackStatus::Paused,
            MediaStatus::Stopped => MediaPlaybackStatus::Stopped,
        })?;
        *self.last.borrow_mut() = Some(Pushed { id, info, art, at });
        Ok(())
    }

    fn clear(&self) -> windows::core::Result<()> {
        if self.last.borrow_mut().take().is_some() {
            let updater = self.controls.DisplayUpdater()?;
            updater.ClearAll()?;
            updater.Update()?;
            self.controls.SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
        }
        *self.art.borrow_mut() = None;
        Ok(())
    }
}

/// The overlay's buttons as player commands.
fn command_for(button: SystemMediaTransportControlsButton) -> Option<MediaCommand> {
    Some(match button {
        SystemMediaTransportControlsButton::Play => MediaCommand::Play,
        SystemMediaTransportControlsButton::Pause => MediaCommand::Pause,
        SystemMediaTransportControlsButton::Stop => MediaCommand::Stop,
        SystemMediaTransportControlsButton::Next => MediaCommand::Next,
        SystemMediaTransportControlsButton::Previous => MediaCommand::Previous,
        _ => return None,
    })
}

impl MediaSession for Smtc {
    fn publish(&self, state: &MediaState, seeked: bool) {
        let Some(info) = nowinfo::info(state) else {
            if let Err(e) = self.clear() {
                swiftcloud_core::diag!("[smtc] {e}");
            }
            return;
        };
        let track = state.track.as_ref();
        let id = track.map_or(0, |t| t.id);
        // The cover is a URL the system fetches itself; a changed one counts as new artwork.
        let url = track.and_then(|t| t.art_url.clone());
        let changed = self.art.borrow().as_ref().map(|(i, u)| (*i, u.clone())) != url.clone().map(|u| (id, u));
        if changed {
            *self.art.borrow_mut() = url.map(|u| (id, u));
            *self.art_generation.borrow_mut() += 1;
        }
        let art = *self.art_generation.borrow();
        let now = Instant::now();
        if nowinfo::should_push(self.last.borrow().as_ref(), id, &info, art, seeked, now) {
            let meta = changed
                || self.last.borrow().as_ref().is_none_or(|l| {
                    l.id != id
                        || l.info.title != info.title
                        || l.info.artist != info.artist
                        || l.info.album != info.album
                });
            if let Err(e) = self.apply(state, id, info, art, meta, now) {
                swiftcloud_core::diag!("[smtc] {e}");
            }
        }
    }
}
