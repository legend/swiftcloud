//! The system's view of the player: media keys and the desktop's Now Playing. The
//! controller publishes a `MediaState` after every change and gets `MediaCommand`s back
//! on the UI thread; a platform session (Linux: MPRIS, `mpris.rs`; macOS: `macos_media.rs`;
//! Windows: `smtc.rs`) talks to the system
//! on its own thread, so nothing here ever blocks the UI.

/// The track as the system shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaTrack {
    pub id: i64,
    /// A file on this computer (its id is a hash of the file: it names no SoundCloud track).
    pub local: bool,
    pub title: String,
    pub artist: String,
    /// The genre, which the Mac app's Now Playing shows as the album.
    pub album: Option<String>,
    /// Artwork as a URL (`file://` for local files).
    pub art_url: Option<String>,
    /// The artwork on the web (https), for those that can't read a local file: Discord.
    pub art_web: Option<String>,
    /// SoundCloud took it down (its download plays).
    pub gone: bool,
    /// The track's page on soundcloud.com (None for a local file).
    pub link: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaStatus {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaRepeat {
    #[default]
    Off,
    One,
    All,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaState {
    pub status: MediaStatus,
    pub track: Option<MediaTrack>,
    /// Seconds.
    pub duration: f64,
    /// Seconds, when published (sessions extrapolate while playing).
    pub position: f64,
    /// 0…1.
    pub volume: f64,
    pub shuffle: bool,
    pub repeat: MediaRepeat,
    /// It really plays (the engine on an audio device, not the simulated transport).
    pub audible: bool,
    /// Seconds of the track per second; 0 (nobody said) is 1.
    pub speed: f64,
}

impl MediaState {
    pub fn rate(&self) -> f64 {
        if self.speed > 0.0 {
            self.speed
        } else {
            1.0
        }
    }
}

/// What the system asks for (media keys, the desktop's player controls): sent by Linux's MPRIS
/// session, macOS's MPRemoteCommandCenter (`macos_media.rs`) and Windows's SMTC (`smtc.rs`).
#[derive(Clone, Debug, PartialEq)]
// macOS sends only some commands; Stop, SeekBy, Volume, Shuffle and Repeat come from MPRIS / SMTC.
// Windows's SMTC has no PlayPause (its Play and Pause are separate buttons) and no
// SeekBy/Volume/Shuffle/Repeat either; every command is still handled for the hosts that send it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum MediaCommand {
    PlayPause,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    /// Seconds relative to the position.
    SeekBy(f64),
    /// Absolute seconds in the current track.
    SeekTo(f64),
    Volume(f64),
    Shuffle(bool),
    Repeat(MediaRepeat),
}

pub trait MediaSession {
    /// The player's state after a change (called on the UI thread; must not block).
    /// `seeked`: the position jumped (a seek, not playback).
    fn publish(&self, state: &MediaState, seeked: bool);
}

/// The platform's media session, or None (disabled, or the platform has none yet).
pub fn open(enabled: bool) -> Option<Box<dyn MediaSession>> {
    if !enabled {
        return None;
    }
    #[cfg(target_os = "linux")]
    return crate::mpris::Mpris::start(deliver).map(|m| Box::new(m) as Box<dyn MediaSession>);
    // MPNowPlayingInfoCenter + MPRemoteCommandCenter (and the Dock menu).
    #[cfg(target_os = "macos")]
    return crate::macos_media::MacMedia::start(deliver).map(|m| Box::new(m) as Box<dyn MediaSession>);
    // SystemMediaTransportControls (media keys and the volume flyout's overlay).
    #[cfg(windows)]
    return crate::smtc::Smtc::start(deliver).map(|m| Box::new(m) as Box<dyn MediaSession>);
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    None
}

/// Runs a command on the UI thread (callable from any thread; never waits).
#[cfg_attr(not(any(target_os = "linux", target_os = "macos", windows)), allow(dead_code))]
fn deliver(command: MediaCommand) {
    let _ = slint::invoke_from_event_loop(move || crate::controller::media_command(command));
}
