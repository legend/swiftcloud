//! Discord Rich Presence: "Listening to SwiftCloud" with the track, its artist, the
//! artwork, a progress bar and a "Listen on SoundCloud" button, in the profile of a person
//! running the Discord desktop app on this computer.
//!
//! Discord's local RPC is a socket the desktop app opens (`discord-ipc-N` in the runtime
//! or temp folder on macOS and Linux, a named pipe of that name on Windows). Each message
//! is a little-endian `(opcode, length)` header and JSON: a handshake (opcode 0) naming the
//! application, then `SET_ACTIVITY` commands (opcode 1), each answered once. Nothing is
//! sent anywhere else, and with Discord closed nothing happens (the presence connects when
//! it opens). A dedicated thread does all of it: the UI only posts the latest state, and
//! Discord's own rate limit (about five updates in twenty seconds) is respected by sending
//! only what changed, at most once a second, the latest state winning.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::media::{MediaSession, MediaState, MediaStatus};

/// The Discord application the presence speaks as (SwiftCloud's, in the Discord Developer
/// Portal: its name is the "Listening to …" line). Not a secret: every presence names it.
/// `SWIFTCLOUD_DISCORD_APP_ID` overrides it, at build time or at launch.
const APP_ID: &str = match option_env!("SWIFTCLOUD_DISCORD_APP_ID") {
    Some(id) => id,
    None => "1576102345459114134",
};

/// Between connection attempts while Discord is closed.
const RETRY: Duration = Duration::from_secs(15);
/// Between two updates (Discord drops the excess beyond about 5 per 20 s).
const MIN_GAP: Duration = Duration::from_secs(1);

/// The application id this run uses, if any.
pub fn app_id() -> Option<String> {
    std::env::var("SWIFTCLOUD_DISCORD_APP_ID")
        .ok()
        .filter(|id| !id.trim().is_empty())
        .or_else(|| (!APP_ID.is_empty()).then(|| APP_ID.to_string()))
        .map(|id| id.trim().to_string())
}

/// What Discord is shown: the activity's JSON, or None to clear it.
type Wanted = Option<Value>;

/// The presence: a `MediaSession` that hands each meaningful change to its thread.
pub struct Presence {
    tx: Sender<Wanted>,
    enabled: Arc<AtomicBool>,
    /// The last activity's identity (track, status), so a playback tick sends nothing.
    last: std::cell::RefCell<Option<(i64, MediaStatus)>>,
}

impl Presence {
    /// The presence for `app_id`, on (`enabled`) or off (Settings › Playback).
    pub fn start(app_id: String, enabled: bool) -> Self {
        Self::start_at(app_id, enabled, candidates())
    }

    /// `start` looking for Discord at `paths` only (tests: a stand-in's socket).
    fn start_at(app_id: String, enabled: bool, paths: Vec<std::path::PathBuf>) -> Self {
        let (tx, rx) = channel::<Wanted>();
        let enabled = Arc::new(AtomicBool::new(enabled));
        let _ = std::thread::Builder::new().name("swiftcloud-discord".into()).spawn(move || {
            let mut conn: Option<Conn> = None;
            let mut wanted: Wanted = None;
            // What Discord shows now: None = nothing sent yet (or the connection is new).
            let mut shown: Option<Wanted> = None;
            let mut last_try: Option<Instant> = None;
            let mut last_send: Option<Instant> = None;
            loop {
                let wait = if shown.as_ref() == Some(&wanted) { Duration::from_secs(3600) } else { MIN_GAP };
                match rx.recv_timeout(wait) {
                    Ok(w) => wanted = w,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                // The latest wins.
                while let Ok(w) = rx.try_recv() {
                    wanted = w;
                }
                if shown.as_ref() == Some(&wanted) {
                    continue;
                }
                if last_send.is_some_and(|at| at.elapsed() < MIN_GAP) {
                    continue;
                }
                if conn.is_none() {
                    // Nothing to show and nothing shown: no reason to look for Discord.
                    if wanted.is_none() {
                        shown = Some(None);
                        continue;
                    }
                    if last_try.is_some_and(|at| at.elapsed() < RETRY) {
                        continue;
                    }
                    last_try = Some(Instant::now());
                    conn = Conn::open(&app_id, &paths);
                    shown = None;
                    if conn.is_none() {
                        continue;
                    }
                }
                let Some(c) = conn.as_mut() else { continue };
                last_send = Some(Instant::now());
                match c.set_activity(wanted.as_ref()) {
                    Ok(()) => shown = Some(wanted.clone()),
                    Err(e) => {
                        swiftcloud_core::diag!("[discord] lost the connection: {e}");
                        conn = None;
                        shown = None;
                    }
                }
            }
        });
        Self { tx, enabled, last: std::cell::RefCell::new(None) }
    }

    /// Settings › Playback's switch: off clears what Discord shows.
    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::SeqCst);
        *self.last.borrow_mut() = None;
        if !on {
            let _ = self.tx.send(None);
        }
    }
}

impl MediaSession for Presence {
    fn publish(&self, state: &MediaState, seeked: bool) {
        if !self.enabled.load(Ordering::SeqCst) {
            return;
        }
        let key = state.track.as_ref().map(|t| (t.id, state.status));
        if !seeked && *self.last.borrow() == key {
            return;
        }
        *self.last.borrow_mut() = key;
        let _ = self.tx.send(activity(state, now_ms()));
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Discord wants 2–128 characters in its text fields.
fn field(text: &str) -> String {
    let mut t: String = text.trim().chars().take(128).collect();
    while t.chars().count() < 2 {
        t.push(' ');
    }
    t
}

/// The activity for `state` at `now` (ms): playing shows the progress bar, paused says so
/// without one, stopped clears it.
fn activity(state: &MediaState, now: i64) -> Wanted {
    let track = state.track.as_ref()?;
    if state.status == MediaStatus::Stopped {
        return None;
    }
    let mut a = json!({
        // 2: "Listening to".
        "type": 2,
        "details": field(&track.title),
        "state": field(&if state.status == MediaStatus::Paused {
            format!("{} · Paused", track.artist)
        } else {
            track.artist.clone()
        }),
    });
    if state.status == MediaStatus::Playing && state.duration > 0.0 {
        let ms = |seconds: f64| (seconds / state.rate() * 1000.0) as i64;
        let start = now - ms(state.position);
        a["timestamps"] = json!({"start": start, "end": start + ms(state.duration)});
    }
    if let Some(art) = track.art_web.as_deref().filter(|u| u.starts_with("https://")) {
        a["assets"] = json!({"large_image": art, "large_text": field(&track.title)});
    }
    if let Some(link) = track.link.as_deref().filter(|u| u.starts_with("https://")) {
        a["buttons"] = json!([{"label": "Listen on SoundCloud", "url": link}]);
    }
    Some(a)
}

// ---------------------------------------------------------------- the socket

#[cfg(unix)]
type Stream = std::os::unix::net::UnixStream;
#[cfg(windows)]
type Stream = std::fs::File;

struct Conn {
    stream: Stream,
    nonce: u64,
}

impl Conn {
    /// Discord's socket, the handshake done; None when Discord isn't running (or refused).
    fn open(app_id: &str, paths: &[std::path::PathBuf]) -> Option<Self> {
        for path in paths {
            let Some(stream) = connect(path) else { continue };
            let mut c = Conn { stream, nonce: 0 };
            match c.handshake(app_id) {
                Ok(()) => {
                    swiftcloud_core::diag!("[discord] connected");
                    return Some(c);
                }
                Err(e) => swiftcloud_core::diag!("[discord] the handshake failed: {e}"),
            }
        }
        None
    }

    fn handshake(&mut self, app_id: &str) -> std::io::Result<()> {
        self.send(0, &json!({"v": 1, "client_id": app_id}))?;
        let (op, reply) = self.read()?;
        // 1: the READY dispatch; 2: Discord closed the door (an unknown application id).
        if op != 1 || reply["evt"] != "READY" {
            return Err(std::io::Error::other(format!("Discord said {}", reply["message"].as_str().unwrap_or("no"))));
        }
        Ok(())
    }

    fn set_activity(&mut self, activity: Option<&Value>) -> std::io::Result<()> {
        self.nonce += 1;
        let command = json!({
            "cmd": "SET_ACTIVITY",
            "args": {"pid": std::process::id(), "activity": activity},
            "nonce": self.nonce.to_string(),
        });
        self.send(1, &command)?;
        let (op, reply) = self.read()?;
        if op == 2 {
            return Err(std::io::Error::other("Discord closed the connection"));
        }
        if reply["evt"] == "ERROR" {
            // A refused activity (a field Discord didn't like) isn't a dead socket.
            swiftcloud_core::diag!("[discord] the activity was refused: {}", reply["data"]["message"]);
        }
        Ok(())
    }

    fn send(&mut self, op: u32, body: &Value) -> std::io::Result<()> {
        let body = body.to_string();
        let mut frame = Vec::with_capacity(8 + body.len());
        frame.extend_from_slice(&op.to_le_bytes());
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(body.as_bytes());
        self.stream.write_all(&frame)?;
        self.stream.flush()
    }

    fn read(&mut self) -> std::io::Result<(u32, Value)> {
        let mut head = [0u8; 8];
        self.stream.read_exact(&mut head)?;
        let op = u32::from_le_bytes(head[..4].try_into().expect("4 bytes"));
        let len = u32::from_le_bytes(head[4..].try_into().expect("4 bytes")) as usize;
        if len > 1 << 20 {
            return Err(std::io::Error::other("an oversized frame"));
        }
        let mut body = vec![0u8; len];
        self.stream.read_exact(&mut body)?;
        Ok((op, serde_json::from_slice(&body).unwrap_or(Value::Null)))
    }
}

/// Where Discord may have opened its socket: `discord-ipc-0` to `-9`, in the runtime or temp
/// folders (and the Flatpak and Snap app folders inside them on Linux).
#[cfg(unix)]
fn candidates() -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .iter()
        .filter_map(std::env::var_os)
        .map(std::path::PathBuf::from)
        .collect();
    dirs.push("/tmp".into());
    let mut out = Vec::new();
    for dir in dirs {
        for sub in ["", "app/com.discordapp.Discord", "snap.discord"] {
            for i in 0..10 {
                out.push(dir.join(sub).join(format!("discord-ipc-{i}")));
            }
        }
    }
    out
}

#[cfg(windows)]
fn candidates() -> Vec<std::path::PathBuf> {
    (0..10).map(|i| std::path::PathBuf::from(format!(r"\\.\pipe\discord-ipc-{i}"))).collect()
}

#[cfg(unix)]
fn connect(path: &std::path::Path) -> Option<Stream> {
    let s = std::os::unix::net::UnixStream::connect(path).ok()?;
    // A Discord that stops answering must not hold the thread (the next update reconnects).
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
    Some(s)
}

#[cfg(windows)]
fn connect(path: &std::path::Path) -> Option<Stream> {
    std::fs::OpenOptions::new().read(true).write(true).open(path).ok()
}

/// The platform's media session and the presence, both told every change.
pub struct Both(pub Vec<Box<dyn MediaSession>>);

impl MediaSession for Both {
    fn publish(&self, state: &MediaState, seeked: bool) {
        for s in &self.0 {
            s.publish(state, seeked);
        }
    }
}

/// The presence, shared between the controller (which publishes to it) and Settings (which
/// switches it): a `MediaSession` by reference.
pub struct Shared(pub std::rc::Rc<Presence>);

impl MediaSession for Shared {
    fn publish(&self, state: &MediaState, seeked: bool) {
        self.0.publish(state, seeked);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaTrack;

    fn playing(position: f64) -> MediaState {
        MediaState {
            status: MediaStatus::Playing,
            track: Some(MediaTrack {
                local: false,
                id: 7,
                gone: false,
                title: "A".into(),
                artist: "Someone".into(),
                album: None,
                art_url: Some("file:///tmp/a.jpg".into()),
                art_web: Some("https://i1.sndcdn.com/artworks-x-t300x300.jpg".into()),
                link: Some("https://soundcloud.com/someone/a".into()),
            }),
            duration: 200.0,
            position,
            ..MediaState::default()
        }
    }

    /// Playing: the track, its artist, the artwork on the web, the progress bar placed
    /// at the position, the button to the page. Short titles are padded to Discord's two.
    #[test]
    fn a_playing_track_is_a_listening_activity() {
        let a = activity(&playing(50.0), 1_000_000).unwrap();
        assert_eq!(a["type"], 2);
        assert_eq!(a["details"], "A ");
        assert_eq!(a["state"], "Someone");
        assert_eq!(a["timestamps"]["start"], 950_000);
        assert_eq!(a["timestamps"]["end"], 1_150_000);
        assert_eq!(a["assets"]["large_image"], "https://i1.sndcdn.com/artworks-x-t300x300.jpg");
        assert_eq!(a["buttons"][0]["url"], "https://soundcloud.com/someone/a");
    }

    /// Paused says so and has no running clock; stopped clears the activity; a local file
    /// has no page or web artwork, so neither is sent.
    #[test]
    fn paused_stopped_and_local() {
        let mut s = playing(10.0);
        s.status = MediaStatus::Paused;
        let a = activity(&s, 0).unwrap();
        assert_eq!(a["state"], "Someone · Paused");
        assert!(a.get("timestamps").is_none());
        s.status = MediaStatus::Stopped;
        assert!(activity(&s, 0).is_none());
        let mut local = playing(0.0);
        if let Some(t) = local.track.as_mut() {
            t.art_web = None;
            t.link = None;
        }
        let a = activity(&local, 0).unwrap();
        assert!(a.get("assets").is_none() && a.get("buttons").is_none());
    }

    /// The real conversation, against a stand-in Discord on a socket: the handshake names
    /// the application, and each change arrives as a SET_ACTIVITY (a tick doesn't).
    #[cfg(unix)]
    #[test]
    fn the_presence_speaks_discords_protocol() {
        use std::os::unix::net::UnixListener;
        let dir = std::env::temp_dir().join(format!("swiftcloud-discord-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let listener = UnixListener::bind(dir.join("discord-ipc-0")).unwrap();
        let (seen_tx, seen_rx) = channel::<(u32, Value)>();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut c = Conn { stream: s.try_clone().unwrap(), nonce: 0 };
            loop {
                let Ok((op, body)) = c.read() else { return };
                let _ = seen_tx.send((op, body.clone()));
                let reply = if op == 0 {
                    json!({"evt": "READY", "cmd": "DISPATCH"})
                } else {
                    json!({"cmd": "SET_ACTIVITY", "nonce": body["nonce"]})
                };
                let text = reply.to_string();
                let mut frame = 1u32.to_le_bytes().to_vec();
                frame.extend_from_slice(&(text.len() as u32).to_le_bytes());
                frame.extend_from_slice(text.as_bytes());
                if s.write_all(&frame).is_err() {
                    return;
                }
            }
        });
        // Only the stand-in is looked for (never this machine's real Discord).
        let p = Presence::start_at("1234".into(), true, vec![dir.join("discord-ipc-0")]);
        p.publish(&playing(0.0), false);
        let (op, hello) = seen_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((op, hello["client_id"].as_str()), (0, Some("1234")));
        let (op, set) = seen_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(op, 1);
        assert_eq!(set["cmd"], "SET_ACTIVITY");
        assert_eq!(set["args"]["activity"]["details"], "A ");
        // A tick of the same track playing sends nothing; switching off clears it.
        p.publish(&playing(1.0), false);
        p.set_enabled(false);
        let (_, cleared) = seen_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(cleared["args"]["activity"].is_null(), "{cleared}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
