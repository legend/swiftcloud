//! What plays, when scbot asks. scbot is the project's Discord bot; its `/sc` shows a
//! person's latest play. While something plays, and only if the account is linked to scbot,
//! the app holds one WebSocket to the auth broker's host open. Nothing is said on it but the
//! bot's question and our answer (docs/ENDPOINTS.md): what someone plays leaves the computer
//! when their `/sc` needs it, and otherwise not.
//!
//! [`Policy`] decides when to be connected (pure: the clock is passed in); [`Reporter`] runs
//! it on a thread of its own, with a second one blocked in the connection's read. The
//! connection's access token goes in the header of the request that opens it, never in its
//! address, never anywhere else and never into the log.

use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{HandshakeError, Message, WebSocket};

use crate::auth::OfficialSession;

const PROTOCOL: &str = "swiftcloud-rpc.1";
/// A pause this long ends the connection (it answers "paused" until then).
pub const PAUSE_KEEPS: Duration = Duration::from_secs(600);
/// So does a stop, or a track that isn't told (a local file between two others).
pub const STOP_KEEPS: Duration = Duration::from_secs(60);
/// An account that isn't linked to scbot is looked up again this often, while playing: the
/// link is made on Discord (`/connect`), which nobody tells the app about.
pub const RECHECK: Duration = Duration::from_secs(120);
/// After "Add to Discord" was clicked, for a while: this often, playing or not.
pub const NUDGED_RECHECK: Duration = Duration::from_secs(15);
pub const NUDGE: Duration = Duration::from_secs(600);
/// A bot that doesn't know the connection, or has enough others of the account's.
pub const NOT_HERE: Duration = Duration::from_secs(600);
/// Someone looking at the settings has it checked, but not more often than this.
pub const CHECK_SPACING: Duration = Duration::from_secs(10);
/// Nobody to speak for, or only with a token that was refused.
pub const NO_TOKEN: Duration = Duration::from_secs(300);
/// The first wait after a failure; each further one doubles it.
pub const BACKOFF: Duration = Duration::from_secs(30);
pub const BACKOFF_CAP: Duration = Duration::from_secs(600);
/// A lost connection comes back within this (spread out: a restarted bot loses them all).
pub const RECONNECT: Duration = Duration::from_secs(30);
/// One that held this long wasn't a failure.
const HELD: Duration = Duration::from_secs(60);
/// The bot pings every 60 s: silence this long means it's gone.
const SILENCE: Duration = Duration::from_secs(200);
const TIMEOUT: Duration = Duration::from_secs(5);

const CLOSE_UNLINKED: u16 = 4003;
const CLOSE_REPLACED: u16 = 4008;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Playing,
    Paused,
    Stopped,
}

/// What the bot can't look up on SoundCloud: a local file, a track that was taken down.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub title: String,
    pub artist: String,
    /// The cover on the web, when it has one.
    pub artwork: Option<String>,
}

/// What is playing, at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub track_id: i64,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub state: State,
    /// Thousandths of the track's own speed: what the position is counted on with. The bot
    /// isn't told; it asks when it wants to know.
    pub speed: u32,
    pub metadata: Option<Arc<Metadata>>,
}

impl Snapshot {
    pub const STOPPED: Snapshot =
        Snapshot { track_id: 0, position_ms: 0, duration_ms: 0, state: State::Stopped, speed: 1000, metadata: None };

    fn body(&self) -> Value {
        let state = match self.state {
            State::Playing => "playing",
            State::Paused => "paused",
            State::Stopped => "stopped",
        };
        let Some(m) = &self.metadata else {
            return json!({
                "trackId": self.track_id,
                "positionMs": self.position_ms,
                "durationMs": self.duration_ms,
                "state": state,
            });
        };
        // A bot from before this reads the outer part alone: nothing it could show.
        let cut = |s: &str| s.chars().take(200).collect::<String>();
        json!({
            "trackId": 0, "positionMs": 0, "durationMs": 0, "state": "stopped",
            "metadata": {
                "title": cut(&m.title),
                "artist": cut(&m.artist),
                "artworkUrl": m.artwork,
                "positionMs": self.position_ms,
                "durationMs": self.duration_ms,
                "state": state,
            },
        })
    }

    /// The same, `by` later.
    fn after(mut self, by: Duration) -> Self {
        if self.state == State::Playing {
            self.position_ms += by.as_millis() as i64 * i64::from(self.speed) / 1000;
            if self.duration_ms > 0 {
                self.position_ms = self.position_ms.min(self.duration_ms);
            }
        }
        self
    }
}

/// Where the connection goes: the broker's host (never its path). None unless it is https, or
/// this computer (a mock, a dead address): the token doesn't travel in the clear.
pub fn endpoint(broker: &str) -> Option<String> {
    let url = url::Url::parse(broker).ok()?;
    let local = match url.host()? {
        url::Host::Domain(d) => d == "localhost",
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    let origin = url.origin().ascii_serialization();
    match url.scheme() {
        "https" => Some(format!("wss{}/swiftcloud/rpc", origin.strip_prefix("https")?)),
        "http" if local => Some(format!("ws{}/swiftcloud/rpc", origin.strip_prefix("http")?)),
        _ => None,
    }
}

/// Why there is no connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The account isn't linked to scbot (403, or the link ended).
    NotLinked,
    /// 401: this token isn't offered again.
    BadToken,
    /// Nobody to speak for, or only with a token that was refused.
    NoToken,
    /// This bot doesn't know the connection (404), or enough others have the account's places.
    NotHere,
    /// No answer, or one that isn't a yes. `status` 0: none came.
    Failed { status: u16 },
    /// It was there and went away.
    Lost,
}

/// What is known of the account's link to scbot, for the settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Link {
    /// Not asked yet, or switched off.
    #[default]
    Unknown,
    /// scbot took the connection the last time.
    Linked,
    NotLinked,
    /// Nobody is signed in to the official API, or SoundCloud refuses the login.
    NoLogin,
    /// No answer from the bot, or not a yes or no.
    Unreachable,
}

/// Decides when to be connected. Fed with every state the player publishes.
pub struct Policy {
    enabled: bool,
    seen: (Snapshot, Instant),
    /// When `seen`'s state began.
    since: Instant,
    /// When the connection (or the attempt at one) began.
    open: Option<Instant>,
    next_try: Instant,
    /// The last word on the link.
    link: Link,
    nudged_until: Option<Instant>,
    /// The link is to be looked up once, even with nothing playing.
    look: bool,
    last_try: Option<Instant>,
    failures: u32,
}

impl Policy {
    pub fn new(enabled: bool, now: Instant) -> Self {
        Self {
            enabled,
            seen: (Snapshot::STOPPED, now),
            since: now,
            open: None,
            next_try: now,
            link: Link::Unknown,
            nudged_until: None,
            look: false,
            last_try: None,
            failures: 0,
        }
    }

    /// The player's state now. Says whether anything but the position changed.
    pub fn observe(&mut self, now: Instant, snap: Snapshot) -> bool {
        let changed = self.seen.0.state != snap.state;
        if changed {
            self.since = now;
        }
        self.seen = (snap, now);
        changed
    }

    pub fn set_enabled(&mut self, on: bool, now: Instant) {
        if on && !self.enabled {
            self.fresh(now);
        }
        self.enabled = on;
    }

    /// "Add to Discord": the account may be linked in a moment.
    pub fn nudge(&mut self, now: Instant) {
        self.nudged_until = Some(now + NUDGE);
        match self.link {
            Link::NotLinked => self.next_try = self.next_try.min(now + NUDGED_RECHECK),
            _ => self.look = true,
        }
    }

    /// Someone looks at the link's state: it is looked up now, playing or not.
    pub fn check(&mut self, now: Instant) {
        if self.open.is_none() {
            self.look = true;
            let soonest = self.last_try.map_or(now, |at| (at + CHECK_SPACING).max(now));
            self.next_try = self.next_try.min(soonest);
        }
    }

    /// The account signed in again: a login that was refused may be good now.
    pub fn login_renewed(&mut self, now: Instant) {
        if self.link == Link::NoLogin {
            self.check(now);
        }
    }

    /// What the settings say of the link.
    pub fn link(&self) -> Link {
        if self.enabled {
            self.link
        } else {
            Link::Unknown
        }
    }

    /// Another account (or none) is in: what was found out about the last one is void.
    pub fn account_changed(&mut self, now: Instant) {
        self.open = None;
        self.fresh(now);
    }

    fn fresh(&mut self, now: Instant) {
        self.next_try = now;
        self.link = Link::Unknown;
        self.look = true;
        self.failures = 0;
    }

    /// Until when a connection that is open stays (None: while this lasts).
    fn ends(&self) -> Option<Instant> {
        match self.seen.0.state {
            State::Playing => None,
            State::Paused => Some(self.since + PAUSE_KEEPS),
            State::Stopped => Some(self.since + STOP_KEEPS),
        }
    }

    /// Whether there is a reason to connect at `next_try`: something plays (a track that never
    /// played here isn't one: the launch's restored one), the link is to be looked up, or it is
    /// about to be made ("Add to Discord").
    fn wanted(&self) -> bool {
        let linking = self.link == Link::NotLinked && self.nudged_until.is_some_and(|t| self.next_try < t);
        self.enabled && (self.seen.0.state == State::Playing || self.look || linking)
    }

    pub fn should_open(&self, now: Instant) -> bool {
        self.open.is_none() && self.wanted() && now >= self.next_try
    }

    pub fn should_close(&self, now: Instant) -> bool {
        self.open.is_some() && (!self.enabled || self.ends().is_some_and(|at| now >= at))
    }

    /// When to look again (None: when something changes).
    pub fn due(&self) -> Option<Instant> {
        match self.open {
            Some(_) => self.ends(),
            None => self.wanted().then_some(self.next_try),
        }
    }

    pub fn opening(&mut self, now: Instant) {
        self.open = Some(now);
        self.last_try = Some(now);
        self.look = false;
    }

    pub fn opened(&mut self) {
        self.link = Link::Linked;
    }

    /// We ended it.
    pub fn closed(&mut self) {
        self.open = None;
    }

    /// It couldn't be opened, or ended. `spread` (0…1) keeps everyone from coming back at once.
    pub fn refused(&mut self, now: Instant, why: Refusal, spread: f64) {
        let held = self.open.take().is_some_and(|at| now.saturating_duration_since(at) >= HELD);
        self.link = match why {
            Refusal::NotLinked => Link::NotLinked,
            Refusal::BadToken | Refusal::NoToken => Link::NoLogin,
            Refusal::Failed { .. } => Link::Unreachable,
            // It was there: nothing new is known.
            Refusal::Lost | Refusal::NotHere => self.link,
        };
        let failed = matches!(why, Refusal::Failed { .. }) || (why == Refusal::Lost && !held);
        self.failures = if failed { self.failures + 1 } else { 0 };
        let wait = match why {
            Refusal::NotLinked if self.nudged_until.is_some_and(|t| now < t) => NUDGED_RECHECK,
            Refusal::NotLinked => RECHECK,
            Refusal::NotHere => NOT_HERE,
            Refusal::BadToken | Refusal::NoToken => NO_TOKEN,
            Refusal::Lost if held => RECONNECT.mul_f64(spread),
            Refusal::Lost | Refusal::Failed { .. } => {
                (BACKOFF * (1 << (self.failures - 1).min(8))).min(BACKOFF_CAP).mul_f64(1.0 + spread / 4.0)
            }
        };
        self.next_try = now + wait;
    }

    /// Failures in a row.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// The answer to "what's playing?".
    pub fn answer(&self, now: Instant) -> Snapshot {
        match (self.enabled, self.seen.0.state) {
            (false, _) | (_, State::Stopped) => Snapshot::STOPPED,
            _ => self.seen.0.clone().after(now.saturating_duration_since(self.seen.1)),
        }
    }
}

/// Whom the connection speaks for (`OfficialSession`; tests: a stand-in).
pub trait Login: Send + Sync {
    /// The connected account, without any request.
    fn account(&self) -> Option<i64>;
    /// It and a live access token.
    fn token(&self) -> Option<(i64, String)>;
    /// The same after `refused`, which SoundCloud no longer takes though it hasn't expired.
    fn renewed(&self, refused: &str) -> Option<(i64, String)>;
}

impl Login for OfficialSession {
    fn account(&self) -> Option<i64> {
        self.connected_account()
    }

    fn token(&self) -> Option<(i64, String)> {
        self.connected_token()
    }

    fn renewed(&self, refused: &str) -> Option<(i64, String)> {
        self.renewed_token(refused)
    }
}

/// The connection now open: whose, and the socket to end it by.
struct Live {
    id: u64,
    account: i64,
    tcp: TcpStream,
}

struct Inbox {
    policy: Policy,
    live: Option<Live>,
    /// How connection `id` ended, from its reader.
    ended: Option<(u64, Refusal)>,
    account_event: bool,
    quitting: bool,
}

impl Inbox {
    fn hang_up(&mut self) {
        if let Some(live) = self.live.take() {
            let _ = live.tcp.shutdown(Shutdown::Both);
        }
    }
}

type Shared = (Mutex<Inbox>, Condvar);

/// The worker: holds the connection the policy wants, on its own thread.
pub struct Reporter {
    shared: Arc<Shared>,
}

impl Reporter {
    /// `url`: `endpoint`'s. `on_link` hears every change of what is known of the link, on the
    /// worker's thread; it must not wait for anything.
    pub fn start(url: String, login: Arc<dyn Login>, enabled: bool, on_link: impl Fn(Link) + Send + 'static) -> Self {
        let inbox = Inbox {
            policy: Policy::new(enabled, Instant::now()),
            live: None,
            ended: None,
            account_event: false,
            quitting: false,
        };
        let shared: Arc<Shared> = Arc::new((Mutex::new(inbox), Condvar::new()));
        let theirs = shared.clone();
        let _ = std::thread::Builder::new()
            .name("swiftcloud-scbot".into())
            .spawn(move || run(&theirs, &url, &*login, &on_link));
        Self { shared }
    }

    /// `f` says whether the worker needs to hear of it.
    fn post(&self, f: impl FnOnce(&mut Inbox, Instant) -> bool) {
        let (lock, wake) = &*self.shared;
        if f(&mut lock.lock().unwrap(), Instant::now()) {
            wake.notify_one();
        }
    }

    pub fn publish(&self, snap: Snapshot) {
        // A playback tick changes nothing: the worker sleeps on.
        self.post(|s, now| s.policy.observe(now, snap));
    }

    /// Off: the connection ends, and nothing is answered from here on.
    pub fn set_enabled(&self, on: bool) {
        self.post(|s, now| {
            s.policy.set_enabled(on, now);
            true
        });
    }

    /// A sign-in, sign-out or switch may have happened.
    pub fn account_changed(&self) {
        self.post(|s, _| {
            s.account_event = true;
            true
        });
    }

    /// "Add to Discord" was clicked.
    pub fn nudge(&self) {
        self.post(|s, now| {
            s.policy.nudge(now);
            true
        });
    }

    /// The settings are being looked at: the link is looked up.
    pub fn check(&self) {
        self.post(|s, now| {
            s.policy.check(now);
            true
        });
    }

    /// The app is closing (the system would end the connection anyway).
    pub fn quit(&self) {
        self.post(|s, _| {
            s.quitting = true;
            s.hang_up();
            true
        });
    }
}

impl Drop for Reporter {
    fn drop(&mut self) {
        self.quit();
    }
}

fn run(shared: &Arc<Shared>, url: &str, login: &dyn Login, on_link: &dyn Fn(Link)) {
    let (lock, wake) = &**shared;
    let mut refused: Option<String> = None;
    let mut account = login.account();
    let mut id = 0;
    let mut told = Link::Unknown;
    let mut s = lock.lock().unwrap();
    while !s.quitting {
        if std::mem::take(&mut s.account_event) {
            // Never under the lock: the session may be busy renewing a token, and the UI
            // thread publishes through this one.
            drop(s);
            let current = login.account();
            s = lock.lock().unwrap();
            if current != account || s.live.as_ref().is_some_and(|l| Some(l.account) != current) {
                account = current;
                s.hang_up();
                s.policy.account_changed(Instant::now());
            } else {
                s.policy.login_renewed(Instant::now());
            }
        }
        if let Some((ended, why)) = s.ended.take() {
            // One we hung up on says so too; that was no failure.
            if s.live.as_ref().is_some_and(|l| l.id == ended) {
                s.live = None;
                settle(&mut s, why);
            }
        }
        let now = Instant::now();
        if s.policy.should_close(now) {
            s.hang_up();
            s.policy.closed();
        }
        if s.policy.should_open(now) {
            s.policy.opening(now);
            drop(s);
            let result = open(url, login, &mut refused);
            let current = login.account();
            s = lock.lock().unwrap();
            match result {
                // A switch during the attempt: the event that says so is in the inbox.
                Ok((who, (socket, tcp))) if current == Some(who) && !s.quitting => {
                    id += 1;
                    s.policy.opened();
                    s.live = Some(Live { id, account: who, tcp });
                    let theirs = shared.clone();
                    let reader = std::thread::Builder::new().name("swiftcloud-scbot-read".into());
                    if reader.spawn(move || read(&theirs, id, socket)).is_err() {
                        s.hang_up();
                        settle(&mut s, Refusal::Failed { status: 0 });
                    }
                }
                Ok(_) => settle(&mut s, Refusal::NoToken),
                Err(why) => settle(&mut s, why),
            }
            continue;
        }
        let link = s.policy.link();
        if link != told {
            told = link;
            on_link(link);
        }
        // Whatever was posted since the checks above was posted before this wait.
        s = match s.policy.due() {
            Some(at) => wake.wait_timeout(s, at.saturating_duration_since(Instant::now())).unwrap().0,
            None => wake.wait(s).unwrap(),
        };
    }
    s.hang_up();
}

/// Connects as whoever is signed in. A token the bot refuses (SoundCloud ended it before its
/// time) is renewed once and tried again; one refused already isn't offered a second time.
fn open(url: &str, login: &dyn Login, refused: &mut Option<String>) -> Result<(i64, Connection), Refusal> {
    let Some((who, token)) = login.token() else {
        // Signed in, but the token couldn't be renewed just now: no word on the login.
        return Err(if login.account().is_some() { Refusal::Failed { status: 0 } } else { Refusal::NoToken });
    };
    if refused.as_ref() == Some(&token) {
        return Err(Refusal::NoToken);
    }
    match connect(url, &token) {
        Err(Refusal::BadToken) => {}
        other => return other.map(|c| (who, c)),
    }
    let renewed = login.renewed(&token).filter(|(_, new)| *new != token);
    *refused = Some(token);
    let Some((who, token)) = renewed else { return Err(Refusal::BadToken) };
    let result = connect(url, &token);
    if matches!(result, Err(Refusal::BadToken)) {
        *refused = Some(token);
    }
    result.map(|c| (who, c))
}

fn settle(s: &mut Inbox, why: Refusal) {
    s.policy.refused(Instant::now(), why, spread());
    // One line per streak, saying only what came back.
    match why {
        Refusal::Failed { status } if s.policy.failures() == 1 => {
            crate::diag!("[scbot] no connection (status {status}): trying less often");
        }
        Refusal::Lost if s.policy.failures() == 1 => {
            crate::diag!("[scbot] the connection ended early: trying less often");
        }
        Refusal::NotLinked => crate::diag!("[scbot] the account isn't linked to scbot"),
        Refusal::BadToken => crate::diag!("[scbot] the login was refused"),
        _ => {}
    }
}

/// 0…1, different each time.
fn spread() -> f64 {
    let n = std::collections::hash_map::RandomState::new().build_hasher().finish();
    n as f64 / u64::MAX as f64
}

/// The reader's thread: answers what the bot asks until the connection ends.
fn read(shared: &Shared, id: u64, mut socket: WebSocket<Box<dyn Stream>>) {
    #[derive(Deserialize)]
    struct Ask {
        v: u32,
        id: i64,
        method: String,
    }
    let (lock, wake) = shared;
    let why = loop {
        match socket.read() {
            Ok(Message::Text(text)) => {
                let Ok(ask) = serde_json::from_str::<Ask>(&text) else { continue };
                if (ask.v, ask.method.as_str()) != (1, "now-playing") {
                    continue;
                }
                let answer = {
                    let s = lock.lock().unwrap();
                    // Hung up on: nothing more is said on it.
                    if s.quitting || s.live.as_ref().is_none_or(|l| l.id != id) {
                        break Refusal::Lost;
                    }
                    // Maybe another account by now; the worker is about to find out.
                    if s.account_event {
                        continue;
                    }
                    s.policy.answer(Instant::now())
                };
                let body = json!({"v": 1, "id": ask.id, "result": answer.body()}).to_string();
                if socket.send(Message::text(body)).is_err() {
                    break Refusal::Lost;
                }
            }
            Ok(Message::Close(frame)) => {
                let _ = socket.flush();
                break match frame.map(|f| u16::from(f.code)) {
                    Some(CLOSE_UNLINKED) => Refusal::NotLinked,
                    Some(CLOSE_REPLACED) => Refusal::NotHere,
                    _ => Refusal::Lost,
                };
            }
            // Pings are answered by the next read.
            Ok(_) => {}
            Err(_) => break Refusal::Lost,
        }
    };
    let mut s = lock.lock().unwrap();
    // A later connection's end isn't overwritten by an earlier one's.
    if s.live.as_ref().is_some_and(|l| l.id == id) {
        s.ended = Some((id, why));
        wake.notify_one();
    }
}

trait Stream: Read + Write + Send {
    /// The socket it reads from, itself: its timeouts are set here, never on a clone. On
    /// Windows a clone's timeout doesn't reach the original: the connection would still be read
    /// with the opening's few seconds, and be given up between two questions.
    fn tcp(&self) -> &TcpStream;
}

impl Stream for TcpStream {
    fn tcp(&self) -> &TcpStream {
        self
    }
}

impl Stream for rustls::StreamOwned<rustls::ClientConnection, TcpStream> {
    fn tcp(&self) -> &TcpStream {
        &self.sock
    }
}

type Connection = (WebSocket<Box<dyn Stream>>, TcpStream);

/// Opens the connection. A redirect is an answer that isn't a yes: the token is for this host
/// alone.
fn connect(url: &str, token: &str) -> Result<Connection, Refusal> {
    let failed = Refusal::Failed { status: 0 };
    let address = url::Url::parse(url).map_err(|_| failed)?;
    let host = address.host_str().ok_or(failed)?.trim_matches(['[', ']']).to_string();
    let port = address.port_or_known_default().ok_or(failed)?;
    let tcp = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|_| failed)?
        .find_map(|a| TcpStream::connect_timeout(&a, TIMEOUT).ok())
        .ok_or(failed)?;
    let _ = tcp.set_nodelay(true);
    tcp.set_read_timeout(Some(TIMEOUT)).map_err(|_| failed)?;
    tcp.set_write_timeout(Some(TIMEOUT)).map_err(|_| failed)?;
    let handle = tcp.try_clone().map_err(|_| failed)?;
    let stream: Box<dyn Stream> = match address.scheme() {
        "wss" => Box::new(tls(&host, tcp).ok_or(failed)?),
        _ => Box::new(tcp),
    };
    let mut request = url.into_client_request().map_err(|_| failed)?;
    let mut auth = HeaderValue::from_str(&format!("OAuth {token}")).map_err(|_| Refusal::BadToken)?;
    auth.set_sensitive(true);
    request.headers_mut().insert("Authorization", auth);
    request.headers_mut().insert("Sec-WebSocket-Protocol", HeaderValue::from_static(PROTOCOL));
    request.headers_mut().insert("User-Agent", HeaderValue::from_static(crate::api::USER_AGENT));
    let config = WebSocketConfig::default().max_message_size(Some(4096)).max_frame_size(Some(4096));
    match tungstenite::client::client_with_config(request, stream, Some(config)) {
        Ok((socket, _)) => {
            socket.get_ref().tcp().set_read_timeout(Some(SILENCE)).map_err(|_| failed)?;
            Ok((socket, handle))
        }
        Err(HandshakeError::Failure(tungstenite::Error::Http(r))) => Err(match r.status().as_u16() {
            401 => Refusal::BadToken,
            403 => Refusal::NotLinked,
            404 => Refusal::NotHere,
            status => Refusal::Failed { status },
        }),
        Err(_) => Err(failed),
    }
}

fn tls(host: &str, tcp: TcpStream) -> Option<rustls::StreamOwned<rustls::ClientConnection, TcpStream>> {
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_string()).ok()?;
    let session = rustls::ClientConnection::new(Arc::new(config), name).ok()?;
    Some(rustls::StreamOwned::new(session, tcp))
}

#[cfg(test)]
#[path = "now_playing_tests.rs"]
mod tests;
