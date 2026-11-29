//! The now-playing signal: what this app is playing and where in the track, told to scbot
//! (the project's Discord bot), whose `/sc` shows a person's latest play. The protocol is in
//! docs/ENDPOINTS.md: a small POST to the auth broker's host, which looks the track up
//! itself and forgets the entry 90 s after its last signal.
//!
//! [`Pacer`] decides when to tell what (pure: the clock is passed in); [`Reporter`] runs it
//! on a thread of its own. Callers only post the latest state: nothing here waits on the
//! network while holding what they need. The connection's access token goes in the header of
//! that one request, never in its address, never after a redirect and never into the log.

use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::auth::OfficialSession;

/// While playing, the position is told again this often.
pub const HEARTBEAT: Duration = Duration::from_secs(30);
/// A seek waits this long for the next one (dragging the waveform sends many).
pub const SEEK_SETTLE: Duration = Duration::from_secs(1);
/// Between two signals (skipping through a list): the latest wins.
pub const MIN_GAP: Duration = Duration::from_secs(1);
/// The server forgets an entry this long after its last signal.
pub const SERVER_KEEPS: Duration = Duration::from_secs(90);
/// The first wait after a failure; each further one doubles it.
pub const BACKOFF: Duration = Duration::from_secs(30);
pub const BACKOFF_CAP: Duration = Duration::from_secs(300);
/// A position this far (ms) from what the server extrapolates is told again, at most this
/// often (playback that stalled to buffer).
const DRIFT_MS: i64 = 3_000;
const DRIFT_EVERY: Duration = Duration::from_secs(10);
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Playing,
    Paused,
    Stopped,
}

/// What is playing, at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub track_id: i64,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub state: State,
}

impl Snapshot {
    pub const STOPPED: Snapshot = Snapshot { track_id: 0, position_ms: 0, duration_ms: 0, state: State::Stopped };

    /// The request's body.
    pub fn body(&self) -> Value {
        let state = match self.state {
            State::Playing => "playing",
            State::Paused => "paused",
            State::Stopped => "stopped",
        };
        json!({
            "v": 1,
            "trackId": self.track_id,
            "positionMs": self.position_ms,
            "durationMs": self.duration_ms,
            "state": state,
        })
    }

    /// The same, `by` later.
    fn after(mut self, by: Duration) -> Self {
        if self.state == State::Playing {
            self.position_ms += by.as_millis() as i64;
            if self.duration_ms > 0 {
                self.position_ms = self.position_ms.min(self.duration_ms);
            }
        }
        self
    }
}

/// Where the signal goes: the broker's host (never its path). None unless it is https, or
/// this computer (a mock, a dead address): the token doesn't travel in the clear.
pub fn endpoint(broker: &str) -> Option<String> {
    let url = url::Url::parse(broker).ok()?;
    let local = match url.host()? {
        url::Host::Domain(d) => d == "localhost",
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    (url.scheme() == "https" || (url.scheme() == "http" && local))
        .then(|| format!("{}/swiftcloud/now-playing", url.origin().ascii_serialization()))
}

/// How a signal went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// 401 / 403: this token isn't offered again.
    Refused(u16),
    /// Nobody to speak for: not connected, or only with a token that was refused.
    NoToken,
    /// No answer, or one that isn't a yes. `status` 0: none came.
    Failed {
        status: u16,
        retry_after: Option<Duration>,
    },
}

/// Decides what is told when. Fed with every state the player publishes (`observe`), asked
/// when the next signal is due (`due`) and for it (`take`), told how it went (`outcome`).
pub struct Pacer {
    enabled: bool,
    seen: Option<(Snapshot, Instant)>,
    /// What the server was last told, and when.
    told: Option<(Snapshot, Instant)>,
    /// The server may be holding an entry since then (a signal that landed, or might have).
    live: Option<Instant>,
    /// A track, play or pause change to tell, and when it came.
    change: Option<Instant>,
    /// A seek (or drift) to tell, not before then.
    jump: Option<Instant>,
    blocked_until: Option<Instant>,
    failures: u32,
}

impl Pacer {
    pub fn new(enabled: bool) -> Self {
        Self { enabled, seen: None, told: None, live: None, change: None, jump: None, blocked_until: None, failures: 0 }
    }

    pub fn set_enabled(&mut self, on: bool, now: Instant) {
        if on != self.enabled {
            self.enabled = on;
            self.change = on.then_some(now);
        }
    }

    /// The player's state now. `seeked`: the position jumped.
    pub fn observe(&mut self, now: Instant, snap: Snapshot, seeked: bool) {
        let before = self.seen.replace((snap, now));
        if before.is_none_or(|(b, _)| (b.track_id, b.state) != (snap.track_id, snap.state)) {
            self.change = Some(now);
            self.jump = None;
        } else if seeked {
            self.jump = Some(now + SEEK_SETTLE);
        } else if let (None, Some((told, at))) = (self.jump, self.told) {
            let expected = told.after(now.saturating_duration_since(at));
            let off = (expected.position_ms - snap.position_ms).abs() > DRIFT_MS
                || (told.duration_ms - snap.duration_ms).abs() > DRIFT_MS;
            if off && (told.track_id, told.state) == (snap.track_id, snap.state) {
                self.jump = Some((now + SEEK_SETTLE).max(at + DRIFT_EVERY));
            }
        }
    }

    fn wanted(&self) -> Snapshot {
        self.seen.filter(|_| self.enabled).map_or(Snapshot::STOPPED, |(s, _)| s)
    }

    /// When the next signal goes out (None: nothing to tell until something changes).
    pub fn due(&self) -> Option<Instant> {
        let at = match self.wanted().state {
            // Something was told: take it back now, whatever the waits say (one request).
            State::Stopped => return self.live,
            // A track that never played here isn't told (the launch's restored one).
            State::Paused if self.live.is_none() => return None,
            State::Paused => [self.change, self.jump].into_iter().flatten().min(),
            State::Playing => {
                let beat = self.told.map(|(_, at)| at + HEARTBEAT).or(self.seen.map(|(_, at)| at));
                [self.change, self.jump, beat].into_iter().flatten().min()
            }
        }?;
        let gap = self.told.map(|(_, at)| at + MIN_GAP);
        Some([gap, self.blocked_until].into_iter().flatten().fold(at, Instant::max))
    }

    /// The signal to send now, if one is due.
    pub fn take(&mut self, now: Instant) -> Option<Snapshot> {
        if self.due()? > now {
            return None;
        }
        self.change = None;
        self.jump = None;
        if self.wanted().state == State::Stopped {
            let kept = self.live.take().is_some_and(|at| now.saturating_duration_since(at) < SERVER_KEEPS);
            self.told = None;
            return kept.then_some(Snapshot::STOPPED);
        }
        let snap = self.seen.map(|(s, at)| s.after(now.saturating_duration_since(at)))?;
        self.told = Some((snap, now));
        Some(snap)
    }

    /// How a playing or paused signal went (a stop is tried once: the server forgets by
    /// itself).
    pub fn outcome(&mut self, now: Instant, outcome: Outcome) {
        match outcome {
            Outcome::Sent => {
                self.live = Some(now);
                self.blocked_until = None;
                self.failures = 0;
            }
            Outcome::NoToken | Outcome::Refused(_) => {
                self.forget(now);
                self.blocked_until = Some(now + HEARTBEAT);
            }
            Outcome::Failed { status, retry_after } => {
                if status == 0 {
                    // It may have arrived all the same.
                    self.live = Some(now);
                }
                self.failures += 1;
                let backoff = BACKOFF * (1 << (self.failures - 1).min(8));
                let wait = backoff.max(retry_after.unwrap_or_default()).min(BACKOFF_CAP);
                self.blocked_until = Some(now + wait);
                self.change = Some(now);
            }
        }
    }

    /// Failures in a row.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// Another account (or none) is in: a wait for a token is over, a failing server's isn't.
    pub fn account_changed(&mut self, now: Instant) {
        self.forget(now);
        if self.failures == 0 {
            self.blocked_until = None;
        }
    }

    /// The server holds nothing of ours: what plays is told again from scratch.
    fn forget(&mut self, now: Instant) {
        self.live = None;
        self.told = None;
        self.jump = None;
        self.change = Some(now);
    }
}

/// Whom the signal speaks for (`OfficialSession`; tests: a stand-in).
pub trait Login: Send + Sync {
    /// The connected account, without any request.
    fn account(&self) -> Option<i64>;
    /// It and a live access token.
    fn token(&self) -> Option<(i64, String)>;
}

impl Login for OfficialSession {
    fn account(&self) -> Option<i64> {
        self.connected_account()
    }

    fn token(&self) -> Option<(i64, String)> {
        self.connected_token()
    }
}

struct Inbox {
    pacer: Pacer,
    account_event: bool,
    quitting: bool,
}

type Shared = (Mutex<Inbox>, Condvar);

/// The worker: tells the server what the pacer says, on its own thread.
pub struct Reporter {
    shared: Arc<Shared>,
    done: Receiver<()>,
    quit_at: std::cell::Cell<Option<Instant>>,
}

impl Reporter {
    /// `url`: `endpoint`'s.
    pub fn start(url: String, login: Arc<dyn Login>, enabled: bool) -> Self {
        let inbox = Inbox { pacer: Pacer::new(enabled), account_event: false, quitting: false };
        let shared: Arc<Shared> = Arc::new((Mutex::new(inbox), Condvar::new()));
        let (tx, done) = channel();
        let theirs = shared.clone();
        let _ = std::thread::Builder::new().name("swiftcloud-scbot".into()).spawn(move || {
            run(&theirs, &Sender::new(url, login));
            let _ = tx.send(());
        });
        Self { shared, done, quit_at: std::cell::Cell::new(None) }
    }

    fn post(&self, f: impl FnOnce(&mut Inbox, Instant)) {
        let (lock, wake) = &*self.shared;
        let mut s = lock.lock().unwrap();
        let before = s.pacer.due();
        f(&mut s, Instant::now());
        // A playback tick changes nothing: the worker sleeps on.
        if s.pacer.due() != before || s.account_event || s.quitting {
            wake.notify_one();
        }
    }

    pub fn publish(&self, snap: Snapshot, seeked: bool) {
        self.post(|s, now| s.pacer.observe(now, snap, seeked));
    }

    /// Off: the server is told to forget.
    pub fn set_enabled(&self, on: bool) {
        self.post(|s, now| s.pacer.set_enabled(on, now));
    }

    /// A sign-in, sign-out or switch may have happened: the one who was spoken for is told
    /// stopped, with their own token.
    pub fn account_changed(&self) {
        self.post(|s, _| s.account_event = true);
    }

    /// The app is closing: the stop goes out while the rest of the exit runs.
    pub fn begin_quit(&self) {
        if self.quit_at.get().is_none() {
            self.quit_at.set(Some(Instant::now()));
            self.post(|s, now| {
                s.pacer.set_enabled(false, now);
                s.quitting = true;
            });
        }
    }

    /// Waits for `begin_quit`'s stop, until at most `within` after it.
    pub fn finish_quit(&self, within: Duration) {
        self.begin_quit();
        let spent = self.quit_at.get().map_or(Duration::ZERO, |at| at.elapsed());
        let _ = self.done.recv_timeout(within.saturating_sub(spent));
    }
}

impl Drop for Reporter {
    fn drop(&mut self) {
        self.begin_quit();
    }
}

fn run(shared: &Shared, sender: &Sender) {
    let (lock, wake) = shared;
    // Whose entry the server holds, and the token that put it there (it takes it back).
    let mut carrier: Option<(i64, String)> = None;
    let mut refused: Option<String> = None;
    let mut s = lock.lock().unwrap();
    loop {
        let now = Instant::now();
        if std::mem::take(&mut s.account_event) {
            let current = sender.login.account();
            if carrier.as_ref().map(|(a, _)| *a) != current {
                s.pacer.account_changed(now);
                if let Some((_, token)) = carrier.take() {
                    drop(s);
                    sender.send(&token, &Snapshot::STOPPED);
                    s = lock.lock().unwrap();
                    continue;
                }
            }
        }
        if let Some(snap) = s.pacer.take(now) {
            drop(s);
            let outcome = if snap.state == State::Stopped {
                if let Some((_, token)) = carrier.take() {
                    sender.send(&token, &snap);
                }
                None
            } else {
                Some(sender.tell(&snap, &mut carrier, &mut refused))
            };
            s = lock.lock().unwrap();
            if let Some(o) = outcome {
                s.pacer.outcome(Instant::now(), o);
                // One line per streak, saying only what came back.
                match o {
                    Outcome::Failed { status, .. } if s.pacer.failures() == 1 => {
                        crate::diag!("[scbot] now playing didn't get through (status {status}): trying less often");
                    }
                    Outcome::Refused(status) => crate::diag!("[scbot] now playing was refused ({status})"),
                    _ => {}
                }
            }
            continue;
        }
        if s.quitting {
            return;
        }
        s = match s.pacer.due() {
            Some(at) => wake.wait_timeout(s, at.saturating_duration_since(Instant::now())).unwrap().0,
            None => wake.wait(s).unwrap(),
        };
    }
}

struct Sender {
    agent: ureq::Agent,
    url: String,
    login: Arc<dyn Login>,
}

impl Sender {
    fn new(url: String, login: Arc<dyn Login>) -> Self {
        // Redirects aren't followed: the token is for this host alone.
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(TIMEOUT)
            .timeout(TIMEOUT)
            .redirects(0)
            .user_agent(crate::api::USER_AGENT)
            .build();
        Self { agent, url, login }
    }

    fn tell(&self, snap: &Snapshot, carrier: &mut Option<(i64, String)>, refused: &mut Option<String>) -> Outcome {
        let login = self.login.token();
        // Someone else (or nobody) is in now: the entry of the one before goes first.
        if let Some((_, token)) = carrier.take_if(|(a, _)| Some(*a) != login.as_ref().map(|(b, _)| *b)) {
            self.send(&token, &Snapshot::STOPPED);
        }
        let Some((account, token)) = login else { return Outcome::NoToken };
        if refused.as_ref() == Some(&token) {
            return Outcome::NoToken;
        }
        let outcome = self.send(&token, snap);
        match outcome {
            Outcome::Refused(_) => {
                *carrier = None;
                *refused = Some(token);
            }
            Outcome::Sent | Outcome::Failed { status: 0, .. } => *carrier = Some((account, token)),
            _ => {}
        }
        outcome
    }

    fn send(&self, token: &str, snap: &Snapshot) -> Outcome {
        let result = self
            .agent
            .post(&self.url)
            .set("Authorization", &format!("OAuth {token}"))
            .set("Content-Type", "application/json")
            .send_bytes(&serde_json::to_vec(&snap.body()).expect("json"));
        let (status, retry_after) = match &result {
            Ok(r) => (r.status(), None),
            Err(ureq::Error::Status(code, r)) => {
                (*code, r.header("Retry-After").and_then(|v| v.trim().parse().ok()).map(Duration::from_secs))
            }
            Err(ureq::Error::Transport(_)) => (0, None),
        };
        match status {
            200..=299 => Outcome::Sent,
            401 | 403 => Outcome::Refused(status),
            _ => Outcome::Failed { status, retry_after },
        }
    }
}

#[cfg(test)]
#[path = "now_playing_tests.rs"]
mod tests;
