//! MPRIS on the session bus (`org.mpris.MediaPlayer2` + `.Player`): media keys, the
//! desktop's Now Playing and `playerctl` drive the player bar.
//!
//!   UI thread ── publish(MediaState) ──▶ channel ──▶ swiftcloud-mpris thread ── PropertiesChanged / Seeked ──▶ bus
//!   bus ── PlayPause, Seek, Volume … ──▶ zbus executor ── deliver ──▶ invoke_from_event_loop ──▶ controller
//!
//! The UI thread only ever sends on a channel. Property reads are answered from the last
//! published state (the position extrapolated while playing); bus calls are handed to
//! the UI thread and never wait for it.

use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

use crate::media::{MediaCommand, MediaRepeat, MediaSession, MediaState, MediaStatus};

const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const NAME: &str = "org.mpris.MediaPlayer2.swiftcloud";
const NO_TRACK: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

type Deliver = fn(MediaCommand);

pub struct Mpris {
    tx: Sender<(MediaState, bool)>,
}

impl MediaSession for Mpris {
    fn publish(&self, state: &MediaState, seeked: bool) {
        let _ = self.tx.send((state.clone(), seeked));
    }
}

impl Mpris {
    /// Starts serving on its own thread (connecting to the bus happens there too). A
    /// missing session bus is logged once; publishing then goes nowhere.
    pub fn start(deliver: Deliver) -> Option<Self> {
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("swiftcloud-mpris".into())
            .spawn(move || {
                if let Err(e) = serve(rx, deliver) {
                    swiftcloud_core::diag!("[mpris] not available: {e}");
                }
            })
            .ok()?;
        Some(Self { tx })
    }
}

/// The last published state and when it arrived.
struct Shared {
    state: MediaState,
    at: Instant,
}

impl Shared {
    fn position(&self) -> f64 {
        let s = &self.state;
        match s.status {
            MediaStatus::Playing => {
                (s.position + self.at.elapsed().as_secs_f64() * s.rate()).min(s.duration.max(s.position))
            }
            _ => s.position,
        }
    }
}

fn serve(rx: Receiver<(MediaState, bool)>, deliver: Deliver) -> zbus::Result<()> {
    let shared = Arc::new(Mutex::new(Shared { state: MediaState::default(), at: Instant::now() }));
    let conn = zbus::blocking::connection::Builder::session()?
        .serve_at(PATH, Root)?
        .serve_at(PATH, Player { shared: shared.clone(), deliver })?
        .build()?;
    // A second instance takes a unique name, as the spec suggests.
    let mut name = NAME.to_string();
    if conn.request_name_with_flags(NAME, RequestNameFlags::DoNotQueue.into())? != RequestNameReply::PrimaryOwner {
        name = format!("{NAME}.instance{}", std::process::id());
        conn.request_name(name.as_str())?;
    }
    swiftcloud_core::diag!("[mpris] serving as {name}");
    let mut last: Option<MediaState> = None;
    // Ends when the controller (the sender) is gone.
    for (state, seeked) in rx {
        let changed = changes(last.as_ref(), &state);
        {
            let mut s = shared.lock().unwrap();
            s.state = state.clone();
            s.at = Instant::now();
        }
        if !changed.is_empty() {
            let body = (PLAYER, changed, Vec::<&str>::new());
            let _ = conn.emit_signal(None::<&str>, PATH, "org.freedesktop.DBus.Properties", "PropertiesChanged", &body);
        }
        if seeked {
            let _ = conn.emit_signal(None::<&str>, PATH, PLAYER, "Seeked", &(micros(state.position),));
        }
        last = Some(state);
    }
    Ok(())
}

fn micros(seconds: f64) -> i64 {
    (seconds.max(0.0) * 1e6).round() as i64
}

fn track_path(id: i64) -> String {
    format!("/app/swiftcloud/track/{}{}", if id < 0 { "n" } else { "" }, id.unsigned_abs())
}

fn status_name(s: MediaStatus) -> &'static str {
    match s {
        MediaStatus::Playing => "Playing",
        MediaStatus::Paused => "Paused",
        MediaStatus::Stopped => "Stopped",
    }
}

fn loop_name(r: MediaRepeat) -> &'static str {
    match r {
        MediaRepeat::Off => "None",
        MediaRepeat::One => "Track",
        MediaRepeat::All => "Playlist",
    }
}

fn metadata(s: &MediaState) -> HashMap<String, Value<'static>> {
    let mut m = HashMap::new();
    let Some(t) = &s.track else {
        m.insert("mpris:trackid".into(), Value::from(ObjectPath::from_static_str_unchecked(NO_TRACK)));
        return m;
    };
    let path = ObjectPath::try_from(track_path(t.id)).expect("valid object path");
    m.insert("mpris:trackid".into(), Value::from(path));
    m.insert("mpris:length".into(), Value::from(micros(s.duration)));
    m.insert("xesam:title".into(), Value::from(t.title.clone()));
    if !t.artist.is_empty() {
        m.insert("xesam:artist".into(), Value::from(vec![t.artist.clone()]));
    }
    if let Some(url) = &t.art_url {
        m.insert("mpris:artUrl".into(), Value::from(url.clone()));
    }
    m
}

/// The Player properties that differ from `last` (all of them at first). Position is
/// left out: MPRIS clients poll it, and jumps go out as `Seeked`.
fn changes(last: Option<&MediaState>, s: &MediaState) -> HashMap<&'static str, Value<'static>> {
    let mut c = HashMap::new();
    if last.is_none_or(|l| l.status != s.status) {
        c.insert("PlaybackStatus", Value::from(status_name(s.status)));
    }
    if last.is_none_or(|l| l.repeat != s.repeat) {
        c.insert("LoopStatus", Value::from(loop_name(s.repeat)));
    }
    if last.is_none_or(|l| l.shuffle != s.shuffle) {
        c.insert("Shuffle", Value::from(s.shuffle));
    }
    if last.is_none_or(|l| l.volume != s.volume) {
        c.insert("Volume", Value::from(s.volume));
    }
    if last.is_none_or(|l| l.track != s.track || micros(l.duration) != micros(s.duration)) {
        c.insert("Metadata", Value::from(metadata(s)));
    }
    if last.is_none_or(|l| l.track.is_some() != s.track.is_some()) {
        let has = s.track.is_some();
        for p in ["CanGoNext", "CanGoPrevious", "CanPlay", "CanPause", "CanSeek"] {
            c.insert(p, Value::from(has));
        }
    }
    c
}

struct Root;

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {}

    fn quit(&self) {}

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn identity(&self) -> String {
        "SwiftCloud".into()
    }

    /// packaging/linux/swiftcloud.desktop
    #[zbus(property)]
    fn desktop_entry(&self) -> String {
        "swiftcloud".into()
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Player {
    shared: Arc<Mutex<Shared>>,
    deliver: Deliver,
}

impl Player {
    fn state(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap()
    }
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    fn next(&self) {
        (self.deliver)(MediaCommand::Next);
    }

    fn previous(&self) {
        (self.deliver)(MediaCommand::Previous);
    }

    fn pause(&self) {
        (self.deliver)(MediaCommand::Pause);
    }

    fn play_pause(&self) {
        (self.deliver)(MediaCommand::PlayPause);
    }

    fn stop(&self) {
        (self.deliver)(MediaCommand::Stop);
    }

    fn play(&self) {
        (self.deliver)(MediaCommand::Play);
    }

    /// Microseconds relative to the position.
    fn seek(&self, offset: i64) {
        (self.deliver)(MediaCommand::SeekBy(offset as f64 / 1e6));
    }

    /// Ignored unless `track_id` is the current track and the position is inside it.
    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        let s = self.state();
        let current = s.state.track.as_ref().is_some_and(|t| track_path(t.id) == track_id.as_str());
        if current && (0..=micros(s.state.duration)).contains(&position) {
            (self.deliver)(MediaCommand::SeekTo(position as f64 / 1e6));
        }
    }

    fn open_uri(&self, _uri: &str) -> zbus::fdo::Result<()> {
        Err(zbus::fdo::Error::NotSupported("opening URIs isn't supported".into()))
    }

    #[zbus(signal)]
    async fn seeked(emitter: &zbus::object_server::SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> String {
        status_name(self.state().state.status).into()
    }

    #[zbus(property)]
    fn loop_status(&self) -> String {
        loop_name(self.state().state.repeat).into()
    }

    // Setters update the shown state at once (the property's change signal carries it);
    // the controller's next publish confirms it.
    #[zbus(property)]
    fn set_loop_status(&mut self, value: String) -> zbus::fdo::Result<()> {
        let repeat = match value.as_str() {
            "None" => MediaRepeat::Off,
            "Track" => MediaRepeat::One,
            "Playlist" => MediaRepeat::All,
            _ => return Err(zbus::fdo::Error::InvalidArgs(format!("LoopStatus {value}"))),
        };
        self.state().state.repeat = repeat;
        (self.deliver)(MediaCommand::Repeat(repeat));
        Ok(())
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        self.state().state.rate()
    }

    #[zbus(property)]
    fn set_rate(&mut self, _rate: f64) {}

    #[zbus(property)]
    fn shuffle(&self) -> bool {
        self.state().state.shuffle
    }

    #[zbus(property)]
    fn set_shuffle(&mut self, on: bool) {
        self.state().state.shuffle = on;
        (self.deliver)(MediaCommand::Shuffle(on));
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        let m = metadata(&self.state().state);
        m.into_iter().filter_map(|(k, v)| Some((k, v.try_to_owned().ok()?))).collect()
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.state().state.volume
    }

    #[zbus(property)]
    fn set_volume(&mut self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0);
        self.state().state.volume = volume;
        (self.deliver)(MediaCommand::Volume(volume));
    }

    /// Microseconds.
    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        micros(self.state().position())
    }

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        self.state().state.rate()
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        self.state().state.rate()
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.state().state.track.is_some()
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.state().state.track.is_some()
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.state().state.track.is_some()
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.state().state.track.is_some()
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.state().state.track.is_some()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaTrack;

    #[test]
    fn only_changed_properties_are_signalled() {
        let mut s = MediaState { volume: 1.0, ..Default::default() };
        let all = changes(None, &s);
        assert!(all.contains_key("PlaybackStatus") && all.contains_key("Metadata") && all.contains_key("CanPlay"));
        assert!(changes(Some(&s.clone()), &s).is_empty());
        let before = s.clone();
        s.track = Some(MediaTrack {
            local: false,
            id: 42,
            gone: false,
            title: "T".into(),
            artist: "A".into(),
            album: None,
            art_url: None,
            art_web: None,
            link: None,
        });
        s.duration = 61.5;
        s.status = MediaStatus::Playing;
        s.position = 3.0; // never signalled
        let mut keys: Vec<_> = changes(Some(&before), &s).into_keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            ["CanGoNext", "CanGoPrevious", "CanPause", "CanPlay", "CanSeek", "Metadata", "PlaybackStatus"]
        );
        let m = metadata(&s);
        assert_eq!(m["mpris:length"], Value::from(61_500_000i64));
        assert_eq!(m["mpris:trackid"], Value::from(ObjectPath::try_from("/app/swiftcloud/track/42").unwrap()));
        assert_eq!(track_path(-7), "/app/swiftcloud/track/n7");
    }
}
