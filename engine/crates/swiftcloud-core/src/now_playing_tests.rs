//! Where the signal goes, when it goes (an injected clock) and what it carries (a mock).

use super::*;
use crate::auth::{storage_key, DEFAULT_BROKER};
use crate::mock_http::{MockServer, Recorded, Reply};
use crate::test_stores::sync_store;

const PATH: &str = "/swiftcloud/now-playing";

fn s(secs: f64) -> Duration {
    Duration::from_secs_f64(secs)
}

fn snap(track_id: i64, position_ms: i64, state: State) -> Snapshot {
    Snapshot { track_id, position_ms, duration_ms: 200_000, state }
}

fn playing(track_id: i64, position_ms: i64) -> Snapshot {
    snap(track_id, position_ms, State::Playing)
}

/// A pacer told track 7 at `t`.
fn told(t: Instant) -> Pacer {
    let mut p = Pacer::new(true);
    p.observe(t, playing(7, 0), false);
    assert_eq!(p.take(t), Some(playing(7, 0)));
    p.outcome(t, Outcome::Sent);
    p
}

#[test]
fn the_endpoint_is_the_brokers_host_and_nothing_else() {
    assert_eq!(endpoint(DEFAULT_BROKER).unwrap(), "https://162.33.178.26:8721/swiftcloud/now-playing");
    assert_eq!(endpoint("https://host.example/a/b/?x=1#f").unwrap(), "https://host.example/swiftcloud/now-playing");
    assert_eq!(endpoint("https://u:p@host.example/").unwrap(), "https://host.example/swiftcloud/now-playing");
    // A dead or mock address on this computer stays there.
    assert_eq!(endpoint("http://127.0.0.1:9/nativecloud/").unwrap(), "http://127.0.0.1:9/swiftcloud/now-playing");
    assert_eq!(endpoint("http://[::1]:9/").unwrap(), "http://[::1]:9/swiftcloud/now-playing");
    assert_eq!(endpoint("http://localhost:9/").unwrap(), "http://localhost:9/swiftcloud/now-playing");
    // The token never travels in the clear, or to what isn't a web address.
    assert_eq!(endpoint("http://host.example/"), None);
    assert_eq!(endpoint("http://127.0.0.1.example/"), None);
    assert_eq!(endpoint("file:///tmp/x"), None);
    assert_eq!(endpoint("dead"), None);
}

#[test]
fn the_body_is_the_protocols() {
    assert_eq!(
        playing(7, 1500).body(),
        json!({"v": 1, "trackId": 7, "positionMs": 1500, "durationMs": 200_000, "state": "playing"})
    );
    assert_eq!(snap(7, 0, State::Paused).body()["state"], "paused");
    assert_eq!(
        Snapshot::STOPPED.body(),
        json!({"v": 1, "trackId": 0, "positionMs": 0, "durationMs": 0, "state": "stopped"})
    );
}

#[test]
fn playing_is_told_at_once_and_again_every_half_minute() {
    let t = Instant::now();
    let mut p = told(t);
    // Ticks tell nothing.
    for i in 1..80 {
        p.observe(t + s(0.25) * i, playing(7, 250 * i64::from(i)), false);
        assert_eq!(p.take(t + s(0.25) * i), None);
    }
    assert_eq!(p.due(), Some(t + HEARTBEAT));
    // The position is where playback is by then, even with no tick since.
    assert_eq!(p.take(t + HEARTBEAT), Some(playing(7, 30_000)));
    p.outcome(t + HEARTBEAT, Outcome::Sent);
    assert_eq!(p.due(), Some(t + HEARTBEAT * 2));
}

#[test]
fn a_heartbeat_never_passes_the_tracks_end() {
    let t = Instant::now();
    let mut p = Pacer::new(true);
    p.observe(t, playing(7, 199_000), false);
    assert_eq!(p.take(t + s(5.0)).unwrap().position_ms, 200_000);
}

#[test]
fn pause_is_told_once_and_then_nothing() {
    let t = Instant::now();
    let mut p = told(t);
    let paused = snap(7, 5_000, State::Paused);
    p.observe(t + s(5.0), paused, false);
    assert_eq!(p.take(t + s(5.0)), Some(paused));
    p.outcome(t + s(5.0), Outcome::Sent);
    assert_eq!(p.due(), None, "no heartbeat while paused");
    p.observe(t + s(60.0), playing(7, 5_000), false);
    assert_eq!(p.take(t + s(60.0)), Some(playing(7, 5_000)), "resume is told at once");
}

#[test]
fn a_restored_track_that_never_played_is_not_told() {
    let t = Instant::now();
    let mut p = Pacer::new(true);
    p.observe(t, snap(7, 9_000, State::Paused), false);
    p.observe(t + s(1.0), snap(7, 12_000, State::Paused), true);
    assert_eq!(p.due(), None);
    p.set_enabled(false, t);
    assert_eq!(p.due(), None, "and there is nothing to take back");
}

#[test]
fn skipping_through_tracks_keeps_a_second_between_signals() {
    let t = Instant::now();
    let mut p = told(t);
    for i in 1..=8 {
        p.observe(t + s(0.1) * i, playing(7 + i64::from(i), 0), false);
        assert_eq!(p.take(t + s(0.1) * i), None);
    }
    assert_eq!(p.due(), Some(t + MIN_GAP));
    assert_eq!(p.take(t + MIN_GAP).unwrap().track_id, 15, "the latest wins");
}

#[test]
fn seeks_wait_for_the_last_one() {
    let t = Instant::now();
    let mut p = told(t);
    for i in 0..20 {
        let at = t + s(5.0) + s(0.1) * i;
        p.observe(at, playing(7, 1_000 * i64::from(i)), true);
        assert_eq!(p.take(at), None);
    }
    let last = t + s(5.0) + s(0.1) * 19;
    assert_eq!(p.due(), Some(last + SEEK_SETTLE));
    assert_eq!(p.take(last + SEEK_SETTLE), Some(playing(7, 20_000)), "where playback is by then");
}

#[test]
fn scrubbing_while_paused_is_one_signal() {
    let t = Instant::now();
    let mut p = told(t);
    p.observe(t + s(2.0), snap(7, 2_000, State::Paused), false);
    p.take(t + s(2.0)).unwrap();
    p.outcome(t + s(2.0), Outcome::Sent);
    for i in 0..10 {
        p.observe(t + s(3.0) + s(0.1) * i, snap(7, 50_000 + i64::from(i), State::Paused), true);
    }
    let due = p.due().unwrap();
    assert_eq!(p.take(due).unwrap().position_ms, 50_009);
    p.outcome(due, Outcome::Sent);
    assert_eq!(p.due(), None);
}

#[test]
fn a_stall_is_corrected_but_not_every_tick() {
    let t = Instant::now();
    let mut p = told(t);
    for i in 1..=20 {
        p.observe(t + s(0.25) * i, playing(7, 0), false);
    }
    assert_eq!(p.due(), Some(t + DRIFT_EVERY));
    assert_eq!(p.take(t + DRIFT_EVERY).unwrap().position_ms, 5_000, "from the last tick (5 s in, still at 0)");
}

#[test]
fn the_end_of_the_queue_and_the_switch_tell_stopped_once() {
    let t = Instant::now();
    let mut p = told(t);
    p.observe(t + s(0.1), Snapshot::STOPPED, false);
    assert_eq!(p.take(t + s(0.1)), Some(Snapshot::STOPPED), "no gap to wait out");
    assert_eq!(p.due(), None);

    let mut p = told(t);
    p.set_enabled(false, t + s(0.1));
    assert_eq!(p.take(t + s(0.1)), Some(Snapshot::STOPPED));
    p.observe(t + s(2.0), playing(8, 0), false);
    assert_eq!(p.due(), None, "off: nothing is told");
    p.set_enabled(true, t + s(3.0));
    assert_eq!(p.take(t + s(3.0)).unwrap().track_id, 8, "on again: what plays now");
}

#[test]
fn what_the_server_already_forgot_needs_no_stop() {
    let t = Instant::now();
    let mut p = told(t);
    p.observe(t + s(1.0), snap(7, 1_000, State::Paused), false);
    p.take(t + s(1.0)).unwrap();
    p.outcome(t + s(1.0), Outcome::Sent);
    p.set_enabled(false, t + s(300.0));
    assert_eq!(p.take(t + s(300.0)), None);
    assert_eq!(p.due(), None);
}

/// Switched off while a signal was on its way: it landed, so it is taken back.
#[test]
fn a_signal_that_lands_after_the_switch_is_taken_back() {
    let t = Instant::now();
    let mut p = Pacer::new(true);
    p.observe(t, playing(7, 0), false);
    p.take(t).unwrap();
    p.set_enabled(false, t);
    assert_eq!(p.take(t), None);
    p.outcome(t + s(1.0), Outcome::Sent);
    assert_eq!(p.take(t + s(1.0)), Some(Snapshot::STOPPED));
}

#[test]
fn failures_back_off_to_five_minutes_and_recover() {
    let t = Instant::now();
    let mut p = Pacer::new(true);
    p.observe(t, playing(7, 0), false);
    let mut at = t;
    for wait in [30, 60, 120, 240, 300, 300, 300] {
        p.take(at).expect("due");
        p.outcome(at, Outcome::Failed { status: 503, retry_after: None });
        // A change doesn't jump the wait.
        p.observe(at + s(1.0), playing(8, 0), false);
        assert_eq!(p.due(), Some(at + Duration::from_secs(wait)));
        assert_eq!(p.take(at + Duration::from_secs(wait) - s(0.1)), None);
        at += Duration::from_secs(wait);
    }
    assert_eq!(p.failures(), 7);
    p.take(at).unwrap();
    p.outcome(at, Outcome::Sent);
    assert_eq!((p.failures(), p.due()), (0, Some(at + HEARTBEAT)));
    // Very long streaks don't overflow.
    p.failures = 4_000;
    p.outcome(at, Outcome::Failed { status: 404, retry_after: None });
    assert_eq!(p.due(), Some(at + BACKOFF_CAP));
}

#[test]
fn too_many_requests_waits_what_the_server_says_up_to_the_cap() {
    let t = Instant::now();
    for (says, waits) in [(None, 30), (Some(5), 30), (Some(90), 90), (Some(86_400), 300)] {
        let mut p = told(t);
        p.outcome(t, Outcome::Failed { status: 429, retry_after: says.map(Duration::from_secs) });
        assert_eq!(p.due(), Some(t + Duration::from_secs(waits)));
    }
}

#[test]
fn a_refused_signal_waits_and_holds_nothing_to_take_back() {
    let t = Instant::now();
    let mut p = told(t);
    p.take(t + HEARTBEAT).unwrap();
    p.outcome(t + HEARTBEAT, Outcome::Refused(401));
    assert_eq!(p.due(), Some(t + HEARTBEAT * 2));
    assert_eq!(p.failures(), 0);
    p.account_changed(t + HEARTBEAT + s(1.0));
    assert!(p.due().unwrap() <= t + HEARTBEAT + s(1.0), "a new sign-in is told at once");
    p.set_enabled(false, t + HEARTBEAT + s(1.0));
    assert_eq!(p.due(), None);
}

// ---------------------------------------------------------------- over the wire

#[derive(Clone, Default)]
struct Stub(Arc<Mutex<Option<(i64, String)>>>);

impl Stub {
    fn of(account: i64, token: &str) -> Self {
        Self(Arc::new(Mutex::new(Some((account, token.into())))))
    }

    fn set(&self, who: Option<(i64, &str)>) {
        *self.0.lock().unwrap() = who.map(|(a, t)| (a, t.into()));
    }
}

impl Login for Stub {
    fn account(&self) -> Option<i64> {
        self.0.lock().unwrap().as_ref().map(|(a, _)| *a)
    }

    fn token(&self) -> Option<(i64, String)> {
        self.0.lock().unwrap().clone()
    }
}

fn server(reply: Reply) -> MockServer {
    let m = MockServer::start();
    m.on("POST", PATH, move |_| reply.clone());
    m
}

fn start(m: &MockServer, login: &Stub) -> Reporter {
    Reporter::start(endpoint(&m.url("nativecloud/")).unwrap(), Arc::new(login.clone()), true)
}

/// The requests, once there are `n` of them.
fn requests(m: &MockServer, n: usize) -> Vec<Recorded> {
    let until = Instant::now() + Duration::from_secs(5);
    while m.requests().len() < n && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    let r = m.requests();
    assert_eq!(r.len(), n, "{:?}", r.iter().map(Recorded::line).collect::<Vec<_>>());
    r
}

fn says(r: &Recorded) -> (String, String) {
    let state = r.json()["state"].as_str().unwrap_or_default().to_string();
    (r.header("authorization").unwrap_or_default().to_string(), state)
}

#[test]
fn the_token_goes_in_the_header_and_nowhere_else() {
    let m = server(Reply::empty(204));
    let login = Stub::of(77, "SECRET-TOKEN");
    let r = start(&m, &login);
    r.publish(playing(7, 1_000), false);
    let got = requests(&m, 1);
    assert_eq!(got[0].line(), format!("POST {PATH}"));
    assert_eq!(got[0].header("authorization"), Some("OAuth SECRET-TOKEN"));
    assert!(got[0].query.is_empty());
    assert!(!String::from_utf8_lossy(&got[0].body).contains("SECRET"));
    let elsewhere = got[0].headers.iter().filter(|(k, v)| k != "authorization" && v.contains("SECRET")).count();
    assert_eq!(elsewhere, 0);
    let body = got[0].json();
    let mut keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["durationMs", "positionMs", "state", "trackId", "v"]);
    assert_eq!(body["trackId"], 7);
}

#[test]
fn a_redirect_is_not_followed() {
    let other = MockServer::start();
    let m = MockServer::start();
    for code in [301, 302, 303, 307, 308] {
        m.clear_log();
        let to = other.url("steal");
        m.on("POST", PATH, move |_| Reply::empty(code).with_header("Location", &to));
        let sender = Sender::new(endpoint(m.base()).unwrap(), Arc::new(Stub::of(77, "T")));
        assert_eq!(sender.send("T", &playing(7, 0)), Outcome::Failed { status: code, retry_after: None });
        assert_eq!(m.requests().len(), 1);
    }
    assert!(other.requests().is_empty());
}

#[test]
fn answers_are_told_apart() {
    let m = MockServer::start();
    m.sequence(
        "POST",
        PATH,
        vec![
            Reply::empty(204),
            Reply::empty(401),
            Reply::empty(403),
            Reply::empty(404),
            Reply::empty(429).with_header("Retry-After", "40"),
            Reply::empty(503),
        ],
    );
    let sender = Sender::new(endpoint(m.base()).unwrap(), Arc::new(Stub::default()));
    let failed = |status, secs: Option<u64>| Outcome::Failed { status, retry_after: secs.map(Duration::from_secs) };
    for want in [
        Outcome::Sent,
        Outcome::Refused(401),
        Outcome::Refused(403),
        failed(404, None),
        failed(429, Some(40)),
        failed(503, None),
    ] {
        assert_eq!(sender.send("T", &playing(7, 0)), want);
    }
    // Nobody there.
    let dead = Sender::new("http://127.0.0.1:9/x".into(), Arc::new(Stub::default()));
    assert_eq!(dead.send("T", &playing(7, 0)), failed(0, None));
}

#[test]
fn signed_out_nothing_is_sent() {
    let m = server(Reply::empty(204));
    let login = Stub::default();
    let r = start(&m, &login);
    r.publish(playing(7, 0), false);
    std::thread::sleep(Duration::from_millis(100));
    r.finish_quit(Duration::from_millis(300));
    assert!(m.requests().is_empty());
}

#[test]
fn sign_out_and_switch_take_the_entry_back_with_its_own_token() {
    let m = server(Reply::empty(204));
    let login = Stub::of(77, "A");
    let r = start(&m, &login);
    r.publish(playing(7, 0), false);
    requests(&m, 1);
    // An account event that changed nothing.
    r.account_changed();
    login.set(Some((8, "B")));
    r.account_changed();
    let got = requests(&m, 3);
    assert_eq!(says(&got[1]), ("OAuth A".into(), "stopped".into()));
    assert_eq!(says(&got[2]), ("OAuth B".into(), "playing".into()));
    login.set(None);
    r.account_changed();
    let got = requests(&m, 4);
    assert_eq!(says(&got[3]), ("OAuth B".into(), "stopped".into()));
}

#[test]
fn a_refused_token_is_offered_once() {
    let m = server(Reply::empty(401));
    let login = Stub::of(77, "A");
    let r = start(&m, &login);
    r.publish(playing(7, 0), false);
    requests(&m, 1);
    std::thread::sleep(Duration::from_millis(50));
    for i in 8..12 {
        r.publish(playing(i, 0), false);
        r.account_changed();
        std::thread::sleep(Duration::from_millis(30));
    }
    requests(&m, 1);
    login.set(Some((77, "A2")));
    r.account_changed();
    assert_eq!(says(&requests(&m, 2)[1]).0, "OAuth A2", "a new one is");
}

#[test]
fn quitting_tells_stopped_and_never_waits_long() {
    let m = server(Reply::empty(204));
    let login = Stub::of(77, "A");
    let r = start(&m, &login);
    r.publish(playing(7, 0), false);
    requests(&m, 1);
    std::thread::sleep(Duration::from_millis(50));
    r.begin_quit();
    r.finish_quit(Duration::from_secs(2));
    assert_eq!(says(&requests(&m, 2)[1]), ("OAuth A".into(), "stopped".into()));

    // A server that doesn't answer holds nothing up.
    let m = MockServer::start();
    m.on("POST", PATH, |_| {
        std::thread::sleep(Duration::from_secs(3));
        Reply::empty(204)
    });
    let r = start(&m, &login);
    r.publish(playing(7, 0), false);
    std::thread::sleep(Duration::from_millis(50));
    let from = Instant::now();
    r.finish_quit(Duration::from_millis(300));
    assert!(from.elapsed() < Duration::from_millis(1_000), "{:?}", from.elapsed());
}

/// The real session: the official token and only a live one, and no refresh on a copy.
#[test]
fn the_session_lends_its_own_live_token() {
    let m = server(Reply::empty(204));
    let store = sync_store();
    let token = |expires: f64| {
        json!({"access": "OFFICIAL", "refresh": "R1", "expiresAt": expires, "userURN": "soundcloud:users:77"})
            .to_string()
    };
    store.set_value("session.token", "WEB-SESSION");
    store.set_value(&storage_key(77), &token(4e9));
    let session = || OfficialSession::new(store.clone()).with_broker(&m.url("nativecloud/")).without_refresh();
    let o = session();
    assert_eq!(o.connected_token(), None, "no account is in");
    o.set_active_account(Some(77));
    assert_eq!(endpoint(o.broker()).unwrap(), m.url(PATH), "where the session's broker is");
    assert_eq!((o.connected_account(), o.connected_token()), (Some(77), Some((77, "OFFICIAL".into()))));
    o.set_active_account(Some(8));
    assert_eq!((o.connected_account(), o.connected_token()), (None, None), "another account's is not used");

    store.set_value(&storage_key(77), &token(0.0));
    let o = session();
    o.set_active_account(Some(77));
    assert_eq!(o.connected_token(), None, "expired, and a copy doesn't refresh");
    assert!(m.requests().is_empty(), "the broker was never asked");
}
