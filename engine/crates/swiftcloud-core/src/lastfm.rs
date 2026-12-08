//! Last.fm scrobbling: the client (`Client`), when a play counts (`Tracker`, pure) and the
//! thread that ties them together (`Scrobbler`).
//!
//! Signing in is Last.fm's desktop flow: a token, the person approves it on last.fm in their
//! browser, then the token is traded for a session key, which never expires. The key is kept
//! in the database's kv table (`SESSION_KEY`) like the app's other secrets and never logged.
//! A play is announced as "now playing" when it starts, and scrobbled once it has played for
//! half its length or four minutes, whichever comes first (Last.fm's rule; tracks of 30
//! seconds or less never count). Scrobbles wait in a queue (`QUEUE_KEY`) until Last.fm takes
//! them, so a play offline is sent later.
//!
//! What is sent is read from the SoundCloud title and uploader by `scrobble_meta`, then
//! checked against MusicBrainz (`musicbrainz`): a confident match gives the canonical names
//! and the recording's MBID; otherwise the parsed names go without one. Local files send their
//! own tags.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::musicbrainz::{self, Lookup};
use crate::scrobble_meta;

pub const API: &str = "https://ws.audioscrobbler.com/2.0/";
pub const AUTH_PAGE: &str = "https://www.last.fm/api/auth/";
/// The session (`{"name", "key"}`) in the kv table.
pub const SESSION_KEY: &str = "lastfm.session";
/// Scrobbles not yet taken by Last.fm.
pub const QUEUE_KEY: &str = "lastfm.queue";
/// Scrobbles kept at most while Last.fm can't be reached (the oldest go first).
const QUEUE_MAX: usize = 2000;
/// Last.fm takes 50 scrobbles per call.
const BATCH: usize = 50;
/// How long an approval in the browser is waited for, and how often it is asked about.
const APPROVAL_WAIT: Duration = Duration::from_secs(600);
const APPROVAL_POLL: Duration = Duration::from_secs(3);
/// A failed send is tried again after this, doubling up to `RETRY_MAX`.
const RETRY: Duration = Duration::from_secs(30);
const RETRY_MAX: Duration = Duration::from_secs(1800);

/// The API account's key and secret: built in (`SWIFTCLOUD_LASTFM_KEY` and
/// `SWIFTCLOUD_LASTFM_SECRET` at build time, from the release's secrets), else the same
/// variables at run time (development). None: this build can't scrobble.
#[derive(Clone)]
pub struct Credentials {
    pub key: String,
    secret: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credentials { .. }")
    }
}

impl Credentials {
    pub fn built_in() -> Option<Self> {
        let pick = |built: Option<&'static str>, name: &str| {
            built.map(str::to_string).or_else(|| std::env::var(name).ok()).filter(|v| !v.trim().is_empty())
        };
        Some(Self {
            key: pick(option_env!("SWIFTCLOUD_LASTFM_KEY"), "SWIFTCLOUD_LASTFM_KEY")?.trim().to_string(),
            secret: pick(option_env!("SWIFTCLOUD_LASTFM_SECRET"), "SWIFTCLOUD_LASTFM_SECRET")?.trim().to_string(),
        })
    }

    #[cfg(test)]
    pub fn new(key: &str, secret: &str) -> Self {
        Self { key: key.into(), secret: secret.into() }
    }
}

/// `api_sig`: every parameter but `format` and `callback`, sorted by name, names and values
/// run together, the secret after them, MD5 in hex.
pub fn sign(params: &[(String, String)], secret: &str) -> String {
    let mut sorted: Vec<&(String, String)> = params.iter().filter(|(k, _)| k != "format" && k != "callback").collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut text = String::new();
    for (k, v) in sorted {
        text.push_str(k);
        text.push_str(v);
    }
    text.push_str(secret);
    crate::hash::md5_hex(text.as_bytes())
}

/// A signed-in Last.fm account.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Session {
    pub name: String,
    key: String,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Session {{ name: {:?}, .. }}", self.name)
    }
}

/// One play as Last.fm takes it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Scrobble {
    pub artist: String,
    pub track: String,
    /// When the play started (Unix seconds).
    pub timestamp: u64,
    /// Seconds.
    pub duration: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mbid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Last.fm answered with an error code.
    Api { code: i64, message: String },
    /// Nobody answered, or not in a form Last.fm speaks.
    Network(String),
}

impl Error {
    /// Worth trying again later (offline, Last.fm busy or down, rate limited).
    pub fn retry_later(&self) -> bool {
        match self {
            Error::Network(_) => true,
            Error::Api { code, .. } => matches!(code, 8 | 11 | 16 | 29),
        }
    }

    /// The session is no good any more (revoked on last.fm, or the app's key changed).
    pub fn signed_out(&self) -> bool {
        matches!(self, Error::Api { code: 4 | 9 | 10 | 26, .. })
    }

    /// The token hasn't been approved in the browser yet.
    fn not_yet_approved(&self) -> bool {
        matches!(self, Error::Api { code: 14, .. })
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Api { code, message } => write!(f, "Last.fm error {code}: {message}"),
            Error::Network(e) => write!(f, "{e}"),
        }
    }
}

pub struct Client {
    agent: ureq::Agent,
    creds: Credentials,
    base: String,
}

impl Client {
    pub fn new(creds: Credentials) -> Self {
        Self::with_base(creds, API)
    }

    pub fn with_base(creds: Credentials, base: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(20))
            .user_agent(&format!("SwiftCloud/{}", env!("CARGO_PKG_VERSION")))
            .build();
        Self { agent, creds, base: base.to_string() }
    }

    /// The page where the person approves `token`.
    pub fn approval_url(&self, token: &str) -> String {
        format!("{AUTH_PAGE}?api_key={}&token={}", self.creds.key, token)
    }

    /// `auth.getToken`.
    pub fn token(&self) -> Result<String, Error> {
        let v = self.call("auth.getToken", vec![], false)?;
        v["token"].as_str().map(str::to_string).ok_or_else(|| Error::Network("no token in Last.fm's answer".into()))
    }

    /// `auth.getSession`: the session once `token` was approved.
    pub fn session(&self, token: &str) -> Result<Session, Error> {
        let v = self.call("auth.getSession", vec![("token".into(), token.into())], false)?;
        let s = &v["session"];
        match (s["name"].as_str(), s["key"].as_str()) {
            (Some(name), Some(key)) => Ok(Session { name: name.into(), key: key.into() }),
            _ => Err(Error::Network("no session in Last.fm's answer".into())),
        }
    }

    /// `track.updateNowPlaying`.
    pub fn now_playing(&self, session: &Session, s: &Scrobble) -> Result<(), Error> {
        let mut p = vec![("artist".to_string(), s.artist.clone()), ("track".into(), s.track.clone())];
        if s.duration > 0 {
            p.push(("duration".into(), s.duration.to_string()));
        }
        if let Some(m) = &s.mbid {
            p.push(("mbid".into(), m.clone()));
        }
        if let Some(a) = &s.album {
            p.push(("album".into(), a.clone()));
        }
        p.push(("sk".into(), session.key.clone()));
        self.call("track.updateNowPlaying", p, true).map(drop)
    }

    /// `track.scrobble` for up to 50 plays: how many Last.fm accepted.
    pub fn scrobble(&self, session: &Session, plays: &[Scrobble]) -> Result<usize, Error> {
        let mut p = Vec::new();
        for (i, s) in plays.iter().take(BATCH).enumerate() {
            p.push((format!("artist[{i}]"), s.artist.clone()));
            p.push((format!("track[{i}]"), s.track.clone()));
            p.push((format!("timestamp[{i}]"), s.timestamp.to_string()));
            if s.duration > 0 {
                p.push((format!("duration[{i}]"), s.duration.to_string()));
            }
            if let Some(m) = &s.mbid {
                p.push((format!("mbid[{i}]"), m.clone()));
            }
            if let Some(a) = &s.album {
                p.push((format!("album[{i}]"), a.clone()));
            }
        }
        p.push(("sk".into(), session.key.clone()));
        let v = self.call("track.scrobble", p, true)?;
        let accepted = &v["scrobbles"]["@attr"]["accepted"];
        Ok(accepted.as_u64().or_else(|| accepted.as_str().and_then(|s| s.parse().ok())).unwrap_or(0) as usize)
    }

    fn call(&self, method: &str, mut params: Vec<(String, String)>, post: bool) -> Result<Value, Error> {
        params.push(("method".into(), method.into()));
        params.push(("api_key".into(), self.creds.key.clone()));
        let sig = sign(&params, &self.creds.secret);
        params.push(("api_sig".into(), sig));
        params.push(("format".into(), "json".into()));
        let pairs: Vec<(&str, &str)> = params.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let result = if post {
            self.agent.post(&self.base).send_form(&pairs)
        } else {
            let mut req = self.agent.get(&self.base);
            for (k, v) in &pairs {
                req = req.query(k, v);
            }
            req.call()
        };
        let response = match result {
            Ok(r) => r,
            // Last.fm's errors come with 4xx/5xx and a JSON body that says which.
            Err(ureq::Error::Status(_, r)) => r,
            Err(e) => return Err(Error::Network(e.kind().to_string())),
        };
        let v = json_body(response).ok_or_else(|| Error::Network("Last.fm's answer wasn't JSON".into()))?;
        if let Some(code) = v["error"].as_i64() {
            return Err(Error::Api { code, message: v["message"].as_str().unwrap_or_default().to_string() });
        }
        Ok(v)
    }
}

/// What is playing, as the app shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Playing {
    pub id: i64,
    /// The SoundCloud title (or a local file's own).
    pub title: String,
    /// The uploader's name (or a local file's artist).
    pub artist: String,
    pub local: bool,
    /// Seconds (0: unknown).
    pub duration: f64,
}

/// The player's state, as the tracker is told it.
#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub track: Option<Playing>,
    pub playing: bool,
    /// Seconds into the track.
    pub position: f64,
}

/// What the tracker says is due.
#[derive(Clone, Debug, PartialEq)]
pub enum Due {
    NowPlaying(Playing),
    /// Scrobble `Playing`, whose play started at this Unix time.
    Scrobble(Playing, u64),
}

/// When a play counts. Pure: the clocks are passed in.
#[derive(Default)]
pub struct Tracker {
    play: Option<Play>,
}

struct Play {
    track: Playing,
    started: u64,
    /// Listened before `since`.
    listened: Duration,
    /// Playing since then (None: paused).
    since: Option<Instant>,
    position: f64,
    announced: bool,
    scrobbled: bool,
}

impl Play {
    fn listened(&self, now: Instant) -> Duration {
        self.listened + self.since.map_or(Duration::ZERO, |s| now.saturating_duration_since(s))
    }
}

/// How long a track has to play to count (None: never; 30 seconds or less).
pub fn threshold(duration: f64) -> Option<Duration> {
    (duration > 30.0).then(|| Duration::from_secs_f64((duration / 2.0).min(240.0)))
}

impl Tracker {
    pub fn observe(&mut self, obs: &Observation, now: Instant, unix: u64) -> Vec<Due> {
        let mut due = Vec::new();
        let same = match (&self.play, &obs.track) {
            (Some(p), Some(t)) => p.track.id == t.id,
            _ => false,
        };
        // The same track from its start again (repeat, or a restart after it counted).
        let again = same
            && self.play.as_ref().is_some_and(|p| {
                // Where it had got to: the last position told, plus the time played since.
                let reached = p.position + p.since.map_or(0.0, |s| now.saturating_duration_since(s).as_secs_f64());
                p.scrobbled && obs.position < 3.0 && reached > obs.position + 10.0
            });
        if !same || again {
            self.play = obs.track.clone().map(|track| Play {
                track,
                started: unix,
                listened: Duration::ZERO,
                since: None,
                position: obs.position,
                announced: false,
                scrobbled: false,
            });
        }
        let Some(p) = self.play.as_mut() else { return due };
        if let Some(t) = &obs.track {
            // The duration may come late (a stream's length is known once it opens).
            if t.duration > 0.0 {
                p.track.duration = t.duration;
            }
        }
        p.position = obs.position;
        // Listening time so far moves into `listened`; `since` restarts now while playing.
        if let Some(s) = p.since.take() {
            p.listened += now.saturating_duration_since(s);
        }
        if obs.playing {
            p.since = Some(now);
        }
        if obs.playing && !p.announced {
            p.announced = true;
            due.push(Due::NowPlaying(p.track.clone()));
        }
        due.extend(self.tick(now));
        due
    }

    /// The scrobble, once the play has lasted long enough.
    pub fn tick(&mut self, now: Instant) -> Option<Due> {
        let p = self.play.as_mut()?;
        let need = threshold(p.track.duration)?;
        if p.scrobbled || p.listened(now) < need {
            return None;
        }
        p.scrobbled = true;
        Some(Due::Scrobble(p.track.clone(), p.started))
    }

    /// When `tick` may next have something (None: nothing is playing towards a scrobble).
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        let p = self.play.as_ref()?;
        let need = threshold(p.track.duration)?;
        (!p.scrobbled && p.since.is_some()).then(|| now + need.saturating_sub(p.listened(now)))
    }
}

/// Where the scrobbler keeps its session, queue and MusicBrainz answers, and which names
/// are real accounts (the app's database).
pub trait Store: Send + Sync {
    fn load(&self, key: &str) -> Option<Vec<u8>>;
    fn save(&self, key: &str, value: &[u8]);
    fn delete(&self, key: &str);
    /// Folded names of accounts with at least two uploads in the library.
    fn known_artists(&self) -> HashSet<String>;
}

impl Store for crate::cache::CacheStore {
    fn load(&self, key: &str) -> Option<Vec<u8>> {
        self.value(key).ok().flatten().map(|v| v.into_bytes())
    }

    fn save(&self, key: &str, value: &[u8]) {
        if let Err(e) = self.set_value(key, value) {
            crate::diag!("[lastfm] couldn't save {key}: {e}");
        }
    }

    fn delete(&self, key: &str) {
        let _ = self.delete_value(key);
    }

    fn known_artists(&self) -> HashSet<String> {
        self.uploader_names(2).unwrap_or_default().iter().map(|n| crate::unicode::fold(n)).collect()
    }
}

/// What the Settings card shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// The signed-in account.
    pub account: Option<String>,
    /// Waiting for the approval in the browser.
    pub connecting: bool,
    pub enabled: bool,
    /// Scrobbles waiting to be sent.
    pub pending: usize,
    /// The last scrobble sent ("Artist — Title").
    pub last: Option<String>,
    /// The latest problem, in a sentence.
    pub problem: Option<String>,
}

enum Command {
    Observe(Observation),
    Connect,
    Disconnect,
    Enabled(bool),
    Quit,
}

struct Shared {
    commands: VecDeque<Command>,
}

/// The scrobbling thread. Everything it does with the network happens there; the UI only
/// sends it what plays and reads its `Status` through `on_status`.
pub struct Scrobbler {
    shared: Arc<(Mutex<Shared>, Condvar)>,
}

impl Scrobbler {
    /// `open_url` opens Last.fm's approval page in the browser; `on_status` gets every change
    /// of the status (both from the scrobbler's thread).
    pub fn start(
        creds: Credentials,
        store: Arc<dyn Store>,
        enabled: bool,
        open_url: impl Fn(String) + Send + 'static,
        on_status: impl Fn(Status) + Send + 'static,
    ) -> Self {
        let shared = Arc::new((Mutex::new(Shared { commands: VecDeque::new() }), Condvar::new()));
        let theirs = shared.clone();
        let spawned = std::thread::Builder::new().name("swiftcloud-lastfm".into()).spawn(move || {
            Worker::new(creds, store, enabled, Box::new(open_url), Box::new(on_status)).run(&theirs);
        });
        if let Err(e) = spawned {
            crate::diag!("[lastfm] no thread: {e}");
        }
        Self { shared }
    }

    fn send(&self, c: Command) {
        let (lock, cv) = &*self.shared;
        let mut s = lock.lock().unwrap();
        // Only the latest observation matters when several wait.
        if matches!(c, Command::Observe(_)) {
            s.commands.retain(|x| !matches!(x, Command::Observe(_)));
        }
        s.commands.push_back(c);
        cv.notify_one();
    }

    pub fn observe(&self, obs: Observation) {
        self.send(Command::Observe(obs));
    }

    /// Start the browser approval.
    pub fn connect(&self) {
        self.send(Command::Connect);
    }

    pub fn disconnect(&self) {
        self.send(Command::Disconnect);
    }

    pub fn set_enabled(&self, on: bool) {
        self.send(Command::Enabled(on));
    }

    pub fn quit(&self) {
        self.send(Command::Quit);
    }
}

struct Worker {
    client: Client,
    store: Arc<dyn Store>,
    session: Option<Session>,
    enabled: bool,
    tracker: Tracker,
    queue: Vec<Scrobble>,
    lookup: Lookup,
    known: HashSet<String>,
    known_at: Option<Instant>,
    status: Status,
    open_url: Box<dyn Fn(String) + Send>,
    on_status: Box<dyn Fn(Status) + Send>,
    /// The approval being waited for: the token and when to give up.
    pending_token: Option<(String, Instant)>,
    next_poll: Option<Instant>,
    /// When to try sending the queue again.
    retry_at: Option<Instant>,
    backoff: Duration,
}

impl Worker {
    fn new(
        creds: Credentials,
        store: Arc<dyn Store>,
        enabled: bool,
        open_url: Box<dyn Fn(String) + Send>,
        on_status: Box<dyn Fn(Status) + Send>,
    ) -> Self {
        let session = store.load(SESSION_KEY).and_then(|b| serde_json::from_slice::<Session>(&b).ok());
        let queue: Vec<Scrobble> =
            store.load(QUEUE_KEY).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let lookup = Lookup::load(store.clone());
        let status = Status {
            account: session.as_ref().map(|s| s.name.clone()),
            enabled,
            pending: queue.len(),
            ..Status::default()
        };
        Self {
            client: Client::new(creds),
            store,
            session,
            enabled,
            tracker: Tracker::default(),
            retry_at: (!queue.is_empty()).then(Instant::now),
            queue,
            lookup,
            known: HashSet::new(),
            known_at: None,
            status,
            open_url,
            on_status,
            pending_token: None,
            next_poll: None,
            backoff: RETRY,
        }
    }

    fn run(mut self, shared: &(Mutex<Shared>, Condvar)) {
        (self.on_status)(self.status.clone());
        loop {
            let now = Instant::now();
            let wake = [self.tracker.deadline(now), self.next_poll, self.retry_at.filter(|_| self.can_send())]
                .into_iter()
                .flatten()
                .min();
            let command = {
                let (lock, cv) = shared;
                let mut s = lock.lock().unwrap();
                loop {
                    if let Some(c) = s.commands.pop_front() {
                        break Some(c);
                    }
                    let now = Instant::now();
                    match wake {
                        Some(w) if w <= now => break None,
                        Some(w) => s = cv.wait_timeout(s, w - now).unwrap().0,
                        None => s = cv.wait(s).unwrap(),
                    }
                }
            };
            match command {
                Some(Command::Quit) => return,
                Some(Command::Observe(obs)) => {
                    let dues = self.tracker.observe(&obs, Instant::now(), unix_now());
                    for d in dues {
                        self.handle(d);
                    }
                }
                Some(Command::Connect) => self.connect(),
                Some(Command::Disconnect) => self.disconnect(),
                Some(Command::Enabled(on)) => {
                    self.enabled = on;
                    self.status.enabled = on;
                    self.publish();
                }
                None => {}
            }
            if let Some(d) = self.tracker.tick(Instant::now()) {
                self.handle(d);
            }
            self.poll_approval();
            if self.retry_at.is_some_and(|t| t <= Instant::now()) {
                self.flush();
            }
        }
    }

    fn can_send(&self) -> bool {
        self.session.is_some() && self.enabled
    }

    fn publish(&self) {
        (self.on_status)(self.status.clone());
    }

    fn connect(&mut self) {
        self.status.problem = None;
        match self.client.token() {
            Ok(token) => {
                (self.open_url)(self.client.approval_url(&token));
                self.pending_token = Some((token, Instant::now() + APPROVAL_WAIT));
                self.next_poll = Some(Instant::now() + APPROVAL_POLL);
                self.status.connecting = true;
            }
            Err(e) => self.status.problem = Some(format!("Couldn't reach Last.fm: {e}")),
        }
        self.publish();
    }

    fn poll_approval(&mut self) {
        let Some((token, until)) = self.pending_token.clone() else { return };
        if self.next_poll.is_some_and(|t| t > Instant::now()) {
            return;
        }
        match self.client.session(&token) {
            Ok(session) => {
                self.store.save(SESSION_KEY, &serde_json::to_vec(&session).unwrap_or_default());
                crate::diag!("[lastfm] connected");
                self.status.account = Some(session.name.clone());
                self.session = Some(session);
                self.pending_token = None;
                self.next_poll = None;
                self.status.connecting = false;
                self.retry_at = (!self.queue.is_empty()).then(Instant::now);
                self.publish();
            }
            Err(e) if (e.not_yet_approved() || e.retry_later()) && Instant::now() < until => {
                self.next_poll = Some(Instant::now() + APPROVAL_POLL);
            }
            Err(e) => {
                self.pending_token = None;
                self.next_poll = None;
                self.status.connecting = false;
                self.status.problem = Some(if e.not_yet_approved() {
                    "Last.fm wasn't approved in time.".into()
                } else {
                    format!("Couldn't connect to Last.fm: {e}")
                });
                self.publish();
            }
        }
    }

    fn disconnect(&mut self) {
        self.store.delete(SESSION_KEY);
        self.session = None;
        self.pending_token = None;
        self.next_poll = None;
        self.status.account = None;
        self.status.connecting = false;
        self.status.problem = None;
        self.status.last = None;
        crate::diag!("[lastfm] disconnected");
        self.publish();
    }

    /// A due now-playing or scrobble: read the track, then announce or queue it.
    fn handle(&mut self, due: Due) {
        if !self.can_send() {
            return;
        }
        let (track, started) = match &due {
            Due::NowPlaying(t) => (t, None),
            Due::Scrobble(t, at) => (t, Some(*at)),
        };
        let Some(play) = self.describe(track, started.unwrap_or_else(unix_now)) else {
            if started.is_some() {
                crate::diag!("[lastfm] not scrobbled: no artist could be read");
            }
            return;
        };
        match started {
            None => {
                if let Some(s) = &self.session {
                    if let Err(e) = self.client.now_playing(s, &play) {
                        self.failed(&e);
                    }
                }
            }
            Some(_) => {
                self.queue.push(play);
                if self.queue.len() > QUEUE_MAX {
                    let extra = self.queue.len() - QUEUE_MAX;
                    self.queue.drain(..extra);
                }
                self.save_queue();
                self.flush();
            }
        }
    }

    /// The scrobble a track makes: its names read and, when MusicBrainz is sure, corrected.
    fn describe(&mut self, track: &Playing, timestamp: u64) -> Option<Scrobble> {
        let duration = track.duration.max(0.0).round() as u32;
        if track.local {
            let artist = track.artist.trim();
            let title = track.title.trim();
            if artist.is_empty() || title.is_empty() {
                return None;
            }
            let found = self.lookup.find(artist, title);
            return Some(Scrobble {
                artist: found.as_ref().map_or(artist.to_string(), |m| m.artist.clone()),
                track: found.as_ref().map_or(title.to_string(), |m| m.title.clone()),
                timestamp,
                duration,
                mbid: found.map(|m| m.mbid),
                album: None,
            });
        }
        if self.known_at.is_none_or(|t| t.elapsed() > Duration::from_secs(3600)) {
            self.known = self.store.known_artists();
            self.known_at = Some(Instant::now());
        }
        let known = |name: &str| self.known.contains(&crate::unicode::fold(name));
        let song = scrobble_meta::parse(&track.title, &track.artist, &known)?;
        // MusicBrainz knows the song as read, or (for "Song - Artist") the other way round.
        let found = self.lookup.find(&song.artist, &song.title).map(|m| (m, song.clone())).or_else(|| {
            let other = song.reversed()?;
            self.lookup.find(&other.artist, &other.title).map(|m| (m, other))
        });
        Some(match found {
            Some((m, s)) => {
                let mut t = m.title.clone();
                if !s.featured.is_empty() && !t.to_lowercase().contains("feat") {
                    t = format!("{t} (feat. {})", s.featured.join(" & "));
                }
                Scrobble { artist: m.artist, track: t, timestamp, duration, mbid: Some(m.mbid), album: None }
            }
            None => Scrobble {
                artist: song.artist.clone(),
                track: song.scrobble_title(),
                timestamp,
                duration,
                mbid: None,
                album: None,
            },
        })
    }

    fn save_queue(&mut self) {
        self.store.save(QUEUE_KEY, &serde_json::to_vec(&self.queue).unwrap_or_default());
        self.status.pending = self.queue.len();
    }

    /// Send what waits, 50 at a time.
    fn flush(&mut self) {
        self.retry_at = None;
        let Some(session) = self.session.clone().filter(|_| self.enabled) else { return };
        while !self.queue.is_empty() {
            let n = self.queue.len().min(BATCH);
            match self.client.scrobble(&session, &self.queue[..n]) {
                Ok(_) => {
                    let last = &self.queue[n - 1];
                    self.status.last = Some(format!("{} — {}", last.artist, last.track));
                    self.status.problem = None;
                    self.queue.drain(..n);
                    self.save_queue();
                    self.backoff = RETRY;
                }
                Err(e) => {
                    self.failed(&e);
                    if e.retry_later() {
                        self.retry_at = Some(Instant::now() + self.backoff);
                        self.backoff = (self.backoff * 2).min(RETRY_MAX);
                    } else if !e.signed_out() {
                        // Refused for good (bad data): drop the batch, keep the rest going.
                        crate::diag!("[lastfm] {n} scrobbles refused: {e}");
                        self.queue.drain(..n);
                        self.save_queue();
                        continue;
                    }
                    break;
                }
            }
        }
        self.publish();
    }

    fn failed(&mut self, e: &Error) {
        if e.signed_out() {
            crate::diag!("[lastfm] the session was refused; signed out");
            self.store.delete(SESSION_KEY);
            self.session = None;
            self.status.account = None;
            self.status.problem = Some("Last.fm signed you out. Connect again to keep scrobbling.".into());
        } else if e.retry_later() {
            self.status.problem = Some("Last.fm can't be reached right now; scrobbles will be sent later.".into());
        } else {
            self.status.problem = Some(e.to_string());
        }
        self.publish();
    }
}

/// A response's body as JSON (at most a few megabytes).
pub(crate) fn json_body(response: ureq::Response) -> Option<Value> {
    use std::io::Read;
    let mut body = Vec::new();
    response.into_reader().take(8 << 20).read_to_end(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// MusicBrainz lookups through the app's store (exposed for `swiftcloud-cli`).
pub fn lookup(store: Arc<dyn Store>) -> Lookup {
    Lookup::load(store)
}

pub use musicbrainz::Match;

#[cfg(test)]
#[path = "lastfm_tests.rs"]
mod tests;
