//! When the app is connected (an injected clock) and what is said (a WebSocket server here).

use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver, Sender};

use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::CloseFrame;

use super::*;
use crate::auth::{storage_key, DEFAULT_BROKER};
use crate::test_stores::sync_store;

fn s(secs: f64) -> Duration {
    Duration::from_secs_f64(secs)
}

fn snap(track_id: i64, position_ms: i64, state: State) -> Snapshot {
    Snapshot { track_id, position_ms, duration_ms: 200_000, state, speed: 1000, metadata: None }
}

fn playing(track_id: i64, position_ms: i64) -> Snapshot {
    snap(track_id, position_ms, State::Playing)
}

#[test]
fn the_endpoint_is_the_brokers_host_and_nothing_else() {
    assert_eq!(endpoint(DEFAULT_BROKER).unwrap(), "wss://162.33.178.26:8721/swiftcloud/rpc");
    assert_eq!(endpoint("https://u:p@host.example/a/?x=1#f").unwrap(), "wss://host.example/swiftcloud/rpc");
    // A dead or mock address on this computer stays there.
    assert_eq!(endpoint("http://127.0.0.1:9/nativecloud/").unwrap(), "ws://127.0.0.1:9/swiftcloud/rpc");
    assert_eq!(endpoint("http://[::1]:9/").unwrap(), "ws://[::1]:9/swiftcloud/rpc");
    assert_eq!(endpoint("http://localhost:9/").unwrap(), "ws://localhost:9/swiftcloud/rpc");
    // The token never travels in the clear, or to what isn't a web address.
    for bad in ["http://host.example/", "http://127.0.0.1.example/", "file:///tmp/x", "dead"] {
        assert_eq!(endpoint(bad), None, "{bad}");
    }
}

/// A policy with a track playing since `t`, connected.
fn connected(t: Instant) -> Policy {
    let mut p = Policy::new(true, t);
    p.observe(t, playing(7, 0));
    assert!(p.should_open(t));
    p.opening(t);
    p.opened();
    p
}

#[test]
fn only_playing_opens_a_connection() {
    let t = Instant::now();
    let mut p = Policy::new(true, t);
    for state in [State::Stopped, State::Paused] {
        p.observe(t, snap(7, 0, state));
        assert!(!p.should_open(t + s(9e3)), "{state:?}");
        assert_eq!(p.due(), None);
    }
    p.observe(t, playing(7, 0));
    assert!(p.should_open(t));
    p.opening(t);
    assert!(!p.should_open(t), "one at a time");
    let mut off = Policy::new(false, t);
    off.observe(t, playing(7, 0));
    assert!(!off.should_open(t));
    assert_eq!(off.due(), None);
}

#[test]
fn a_playing_connection_stays_without_anything_to_do() {
    let t = Instant::now();
    let mut p = connected(t);
    for i in 1..10_000 {
        assert!(!p.observe(t + s(0.25) * i, playing(7, 250)), "a tick wakes nobody");
    }
    assert!(!p.observe(t + s(2500.0), playing(8, 0)), "nor does the next track");
    assert!(!p.should_close(t + s(1e6)));
    assert_eq!(p.due(), None);
}

#[test]
fn a_long_pause_and_a_stop_end_it() {
    let t = Instant::now();
    for (state, keeps) in [(State::Paused, PAUSE_KEEPS), (State::Stopped, STOP_KEEPS)] {
        let mut p = connected(t);
        assert!(p.observe(t + s(5.0), snap(7, 0, state)));
        // Further publishes of the same state don't put it off.
        p.observe(t + s(30.0), snap(7, 0, state));
        let end = t + s(5.0) + keeps;
        assert_eq!(p.due(), Some(end));
        assert!(!p.should_close(end - s(0.1)));
        assert!(p.should_close(end));
        // Playing again in time keeps it.
        p.observe(end - s(1.0), playing(7, 0));
        assert!(!p.should_close(end));
    }
}

#[test]
fn the_switch_ends_it_at_once_and_silences_it() {
    let t = Instant::now();
    let mut p = connected(t);
    p.set_enabled(false, t);
    assert!(p.should_close(t));
    assert_eq!(p.answer(t), Snapshot::STOPPED);
    p.closed();
    p.set_enabled(true, t);
    assert!(p.should_open(t));
}

#[test]
fn an_unlinked_account_is_asked_about_every_other_minute() {
    let t = Instant::now();
    let mut p = connected(t);
    p.refused(t, Refusal::NotLinked, 0.5);
    assert_eq!(p.due(), Some(t + RECHECK));
    assert!(!p.should_open(t + RECHECK - s(0.1)));
    assert!(p.should_open(t + RECHECK));
    // Not while nothing plays.
    p.observe(t, snap(7, 0, State::Paused));
    assert!(!p.should_open(t + RECHECK));
    assert_eq!(p.due(), None);
}

#[test]
fn add_to_discord_looks_sooner_for_a_while() {
    let t = Instant::now();
    let mut p = connected(t);
    p.refused(t, Refusal::NotLinked, 0.5);
    p.nudge(t + s(10.0));
    assert_eq!(p.due(), Some(t + s(10.0) + NUDGED_RECHECK));
    p.opening(t + s(130.0));
    p.refused(t + s(130.0), Refusal::NotLinked, 0.5);
    assert_eq!(p.due(), Some(t + s(130.0) + NUDGED_RECHECK));
    p.refused(t + s(10.0) + NUDGE, Refusal::NotLinked, 0.5);
    assert_eq!(p.due(), Some(t + s(10.0) + NUDGE + RECHECK));
    // A failing server isn't asked sooner for it.
    let mut p = connected(t);
    p.refused(t, Refusal::Failed { status: 503 }, 0.0);
    p.nudge(t);
    assert_eq!(p.due(), Some(t + BACKOFF));
}

/// The bot is added, then `/connect` is run on Discord: noticed though nothing plays.
#[test]
fn a_link_being_made_is_noticed_with_nothing_playing() {
    let t = Instant::now();
    let mut p = Policy::new(true, t);
    assert_eq!((p.due(), p.link()), (None, Link::Unknown));
    p.nudge(t);
    assert!(p.should_open(t));
    p.opening(t);
    p.refused(t, Refusal::NotLinked, 0.0);
    assert_eq!((p.link(), p.due()), (Link::NotLinked, Some(t + NUDGED_RECHECK)));
    p.opening(t + NUDGED_RECHECK);
    p.opened();
    assert_eq!(p.link(), Link::Linked);
    // Nothing plays: it was only a look.
    assert!(p.should_close(t + STOP_KEEPS));
    p.closed();
    assert_eq!((p.link(), p.due()), (Link::Linked, None));
    // Not linked in the end: no more looking once the while is over.
    let mut p = Policy::new(true, t);
    p.nudge(t);
    p.opening(t + NUDGE - s(1.0));
    p.refused(t + NUDGE - s(1.0), Refusal::NotLinked, 0.0);
    assert_eq!(p.due(), None);
}

#[test]
fn looking_at_the_settings_checks_the_link_but_not_too_often() {
    let t = Instant::now();
    let mut p = connected(t);
    p.refused(t, Refusal::NotLinked, 0.0);
    p.observe(t, snap(7, 0, State::Paused));
    assert_eq!(p.due(), None);
    p.check(t + s(1.0));
    assert_eq!(p.due(), Some(t + CHECK_SPACING));
    p.opening(t + CHECK_SPACING);
    p.refused(t + CHECK_SPACING, Refusal::NotLinked, 0.0);
    assert_eq!(p.due(), None, "once");
    // An open connection knows already; switched off, nothing is asked or said.
    let mut p = connected(t);
    p.check(t);
    assert_eq!(p.due(), None);
    p.set_enabled(false, t);
    p.closed();
    p.check(t);
    assert_eq!((p.due(), p.link()), (None, Link::Unknown));
}

#[test]
fn the_last_word_on_the_link_is_kept() {
    let t = Instant::now();
    for (why, link) in [
        (Refusal::NotLinked, Link::NotLinked),
        (Refusal::NoToken, Link::NoLogin),
        (Refusal::BadToken, Link::NoLogin),
        (Refusal::Failed { status: 502 }, Link::Unreachable),
        (Refusal::Lost, Link::Linked),
        (Refusal::NotHere, Link::Linked),
    ] {
        let mut p = connected(t);
        p.refused(t, why, 0.0);
        assert_eq!(p.link(), link, "{why:?}");
        p.login_renewed(t + s(20.0));
        assert_eq!(p.should_open(t + s(20.0)), link == Link::NoLogin, "{why:?}");
    }
}

#[test]
fn failures_wait_longer_each_time_up_to_the_cap() {
    let t = Instant::now();
    let mut p = connected(t);
    for want in [30, 60, 120, 240, 480, 600, 600] {
        p.opening(t);
        p.refused(t, Refusal::Failed { status: 503 }, 0.0);
        assert_eq!(p.due(), Some(t + Duration::from_secs(want)));
    }
    for _ in 0..100 {
        p.refused(t, Refusal::Failed { status: 0 }, 1.0);
    }
    assert!(p.due().unwrap() <= t + BACKOFF_CAP.mul_f64(1.25));
    p.opening(t);
    p.refused(t, Refusal::NotHere, 0.0);
    assert_eq!((p.failures(), p.due()), (0, Some(t + NOT_HERE)));
}

#[test]
fn a_lost_connection_comes_back_spread_out_and_a_flapping_one_backs_off() {
    let t = Instant::now();
    let mut p = connected(t);
    p.refused(t + s(100.0), Refusal::Lost, 0.5);
    assert_eq!((p.due(), p.failures()), (Some(t + s(100.0) + RECONNECT / 2), 0));
    for n in 1..4 {
        p.opening(t);
        p.refused(t + s(1.0), Refusal::Lost, 0.0);
        assert_eq!(p.failures(), n);
    }
    assert_eq!(p.due(), Some(t + s(1.0) + BACKOFF * 4));
    assert!((0..50).map(|_| spread()).all(|v| (0.0..=1.0).contains(&v)));
}

#[test]
fn another_account_starts_afresh() {
    let t = Instant::now();
    let mut p = connected(t);
    p.refused(t, Refusal::NotLinked, 0.0);
    p.account_changed(t);
    assert!(p.should_open(t));
    let mut p = connected(t);
    p.account_changed(t);
    assert!(p.should_open(t), "an open one too");
}

#[test]
fn the_answer_is_where_playback_is_now() {
    let t = Instant::now();
    let mut p = connected(t);
    p.observe(t, playing(7, 1_000));
    assert_eq!(p.answer(t + s(2.5)), playing(7, 3_500));
    assert_eq!(p.answer(t + s(1e4)), playing(7, 200_000));
    p.observe(t, snap(7, 4_000, State::Paused));
    assert_eq!(p.answer(t + s(60.0)), snap(7, 4_000, State::Paused));
    p.observe(t, snap(7, 4_000, State::Stopped));
    assert_eq!(p.answer(t), Snapshot::STOPPED);
    assert_eq!(
        playing(7, 1500).body(),
        json!({"trackId": 7, "positionMs": 1500, "durationMs": 200_000, "state": "playing"})
    );
}

// ---------------------------------------------------------------- over a socket

#[derive(Default)]
struct Stub(Mutex<Option<(i64, String)>>, Mutex<Option<String>>);

impl Stub {
    fn of(account: i64, token: &str) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Some((account, token.into()))), Mutex::default()))
    }

    /// What renewing a refused token gives, once.
    fn renews_to(&self, token: &str) {
        *self.1.lock().unwrap() = Some(token.into());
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

    fn renewed(&self, _refused: &str) -> Option<(i64, String)> {
        let new = self.1.lock().unwrap().take()?;
        let mut who = self.0.lock().unwrap();
        who.as_mut()?.1 = new;
        who.clone()
    }
}

/// What a test tells the server's end of a connection to do.
enum Do {
    Ask(i64),
    Say(String),
    Close(u16),
}

enum Seen {
    /// A request: its path, query and all, and its headers.
    Opened(String, Vec<(String, String)>),
    Text(Value),
    Ended,
}

struct Bot {
    url: String,
    seen: Receiver<Seen>,
    tell: Sender<Do>,
}

impl Bot {
    /// Answers each attempt with `statuses` in turn (101: accepted), the last one for good.
    fn start(statuses: &'static [u16]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = endpoint(&format!("http://{}/nativecloud/", listener.local_addr().unwrap())).unwrap();
        let (tx, seen) = channel();
        let (tell, told) = channel();
        std::thread::spawn(move || {
            for (i, conn) in listener.incoming().flatten().enumerate() {
                let status = statuses[i.min(statuses.len() - 1)];
                let tx2 = tx.clone();
                #[allow(clippy::result_large_err)] // the library's signature
                let callback = move |req: &Request, mut res: Response| {
                    let headers = req
                        .headers()
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
                        .collect();
                    let _ = tx2.send(Seen::Opened(req.uri().to_string(), headers));
                    if status == 101 {
                        res.headers_mut().insert("Sec-WebSocket-Protocol", HeaderValue::from_static(PROTOCOL));
                        return Ok(res);
                    }
                    let mut no = ErrorResponse::new(None);
                    *no.status_mut() = status.try_into().unwrap();
                    no.headers_mut().insert("Location", HeaderValue::from_static("http://127.0.0.1:9/elsewhere"));
                    Err(no)
                };
                let Ok(mut socket) = tungstenite::accept_hdr(conn, callback) else { continue };
                socket.get_ref().set_read_timeout(Some(Duration::from_millis(10))).unwrap();
                loop {
                    match told.try_recv() {
                        Ok(Do::Ask(id)) => {
                            let ask = json!({"v": 1, "id": id, "method": "now-playing"}).to_string();
                            let _ = socket.send(Message::text(ask));
                        }
                        Ok(Do::Say(text)) => {
                            let _ = socket.send(Message::text(text));
                        }
                        Ok(Do::Close(code)) => {
                            let _ = socket.close(Some(CloseFrame { code: CloseCode::from(code), reason: "".into() }));
                        }
                        Err(_) => {}
                    }
                    match socket.read() {
                        Ok(Message::Text(t)) => {
                            let _ = tx.send(Seen::Text(serde_json::from_str(&t).unwrap()));
                        }
                        Err(tungstenite::Error::Io(e))
                            if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
                let _ = tx.send(Seen::Ended);
            }
        });
        Self { url, seen, tell }
    }

    fn next(&self) -> Seen {
        self.seen.recv_timeout(Duration::from_secs(5)).expect("the app did something")
    }

    fn opened(&self) -> (String, Vec<(String, String)>) {
        match self.next() {
            Seen::Opened(uri, headers) => (uri, headers),
            Seen::Text(t) => panic!("said {t}"),
            Seen::Ended => panic!("ended"),
        }
    }

    fn token(&self) -> String {
        let (_, headers) = self.opened();
        headers.into_iter().find(|(k, _)| k == "authorization").unwrap().1
    }

    fn ask(&self, id: i64) -> Value {
        self.tell.send(Do::Ask(id)).unwrap();
        match self.next() {
            Seen::Text(t) => t,
            _ => panic!("no answer"),
        }
    }

    fn ended(&self) {
        assert!(matches!(self.next(), Seen::Ended));
    }

    fn quiet(&self) {
        assert!(self.seen.recv_timeout(Duration::from_millis(250)).is_err(), "nothing more was heard");
    }

    fn reporter(&self, login: &Arc<Stub>) -> Reporter {
        Reporter::start(self.url.clone(), login.clone(), true, |_| {})
    }

    /// And what it says of the link.
    fn reporter_telling(&self, login: &Arc<Stub>) -> (Reporter, Receiver<Link>) {
        let (tx, links) = channel();
        let r = Reporter::start(self.url.clone(), login.clone(), true, move |l| {
            let _ = tx.send(l);
        });
        (r, links)
    }
}

/// Until the worker has it: an answer is only given on a connection it knows.
fn settled() {
    std::thread::sleep(Duration::from_millis(60));
}

#[test]
fn the_bot_asks_and_the_app_answers_and_says_nothing_else() {
    let bot = Bot::start(&[101]);
    let r = bot.reporter(&Stub::of(77, "SECRET"));
    bot.quiet();
    r.publish(playing(7, 1_000));
    let (uri, headers) = bot.opened();
    assert_eq!(uri, "/swiftcloud/rpc", "no token in the address");
    let has = |k: &str, v: &str| headers.iter().any(|(a, b)| a == k && b == v);
    assert!(has("authorization", "OAuth SECRET") && has("sec-websocket-protocol", PROTOCOL));
    assert_eq!(headers.iter().filter(|(_, v)| v.contains("SECRET")).count(), 1);
    settled();
    // Ticks, tracks, seeks and pauses are nobody's business until someone asks.
    for i in 0..40 {
        r.publish(playing(i % 3 + 1, i * 250));
    }
    r.publish(snap(9, 5_000, State::Paused));
    bot.quiet();
    assert_eq!(
        bot.ask(41),
        json!({"v": 1, "id": 41,
            "result": {"trackId": 9, "positionMs": 5_000, "durationMs": 200_000, "state": "paused"}})
    );
    r.publish(Snapshot::STOPPED);
    assert_eq!(bot.ask(42)["result"]["state"], "stopped");
    // Questions it doesn't know get no answer and no hang-up.
    for odd in ["{}", "nonsense", r#"{"v":2,"id":1,"method":"now-playing"}"#, r#"{"v":1,"id":1,"method":"token"}"#] {
        bot.tell.send(Do::Say(odd.into())).unwrap();
    }
    bot.quiet();
    assert_eq!(bot.ask(43)["id"], 43);
}

/// The time allowed for opening the connection isn't the time a question may take to come.
#[test]
fn the_connection_outlasts_a_silence_longer_than_its_opening_may_take() {
    let bot = Bot::start(&[101]);
    let r = bot.reporter(&Stub::of(77, "SECRET"));
    r.publish(playing(7, 0));
    bot.opened();
    settled();
    assert_eq!(bot.ask(1)["result"]["trackId"], 7);
    assert!(bot.seen.recv_timeout(TIMEOUT + s(1.5)).is_err(), "still there, with nothing said");
    r.publish(playing(8, 0));
    assert_eq!(bot.ask(2)["result"]["trackId"], 8);
}

#[test]
fn an_unlinked_account_is_left_alone() {
    let bot = Bot::start(&[403, 101]);
    let r = bot.reporter(&Stub::of(77, "A"));
    r.publish(playing(7, 0));
    bot.opened();
    for i in 8..12 {
        r.publish(snap(i, 0, State::Paused));
        r.publish(playing(i, 0));
        r.account_changed();
    }
    bot.quiet();
    // Switching it off and on looks again.
    r.set_enabled(false);
    r.set_enabled(true);
    bot.opened();
    settled();
    assert_eq!(bot.ask(1)["result"]["trackId"], 11);
    // And a link that ends, ends it.
    bot.tell.send(Do::Close(CLOSE_UNLINKED)).unwrap();
    bot.ended();
    bot.quiet();
}

#[test]
fn a_refused_token_is_offered_once_and_a_redirect_is_not_followed() {
    let bot = Bot::start(&[401]);
    let login = Stub::of(77, "A");
    let r = bot.reporter(&login);
    r.publish(playing(7, 0));
    assert_eq!(bot.token(), "OAuth A");
    settled();
    r.set_enabled(false);
    r.set_enabled(true);
    bot.quiet();
    login.set(Some((77, "A2")));
    r.set_enabled(false);
    settled();
    r.set_enabled(true);
    assert_eq!(bot.token(), "OAuth A2", "a new one is");

    for (status, want) in [
        (302, Refusal::Failed { status: 302 }),
        (429, Refusal::Failed { status: 429 }),
        (503, Refusal::Failed { status: 503 }),
        (404, Refusal::NotHere),
        (403, Refusal::NotLinked),
    ] {
        let bot = Bot::start(Box::leak(Box::new([status])));
        assert_eq!(connect(&bot.url, "T").err(), Some(want));
        bot.opened();
        bot.quiet();
    }
    assert_eq!(connect("ws://127.0.0.1:9/x", "T").err(), Some(Refusal::Failed { status: 0 }));
}

#[test]
fn a_token_refused_before_its_time_is_renewed_and_tried_once() {
    let bot = Bot::start(&[401, 101]);
    let login = Stub::of(77, "OLD");
    login.renews_to("NEW");
    let (r, links) = bot.reporter_telling(&login);
    r.publish(playing(7, 0));
    assert_eq!(bot.token(), "OAuth OLD");
    assert_eq!(bot.token(), "OAuth NEW");
    settled();
    assert_eq!(bot.ask(1)["result"]["trackId"], 7);
    assert_eq!(links.try_iter().collect::<Vec<_>>(), [Link::Linked]);

    // The renewed one refused as well: that was all.
    let bot = Bot::start(&[401]);
    let login = Stub::of(77, "OLD");
    login.renews_to("NEW");
    let (r, links) = bot.reporter_telling(&login);
    r.publish(playing(7, 0));
    assert_eq!((bot.token(), bot.token()), ("OAuth OLD".into(), "OAuth NEW".into()));
    bot.quiet();
    assert_eq!(links.try_iter().collect::<Vec<_>>(), [Link::NoLogin]);
}

/// Settings with nothing playing: the link is looked up, said, and let go of again.
#[test]
fn a_look_says_whether_the_account_is_linked() {
    for (status, link) in [(101, Link::Linked), (403, Link::NotLinked), (502, Link::Unreachable)] {
        let bot = Bot::start(Box::leak(Box::new([status])));
        let (r, links) = bot.reporter_telling(&Stub::of(77, "A"));
        bot.quiet();
        r.check();
        bot.opened();
        assert_eq!(links.recv_timeout(Duration::from_secs(5)), Ok(link));
        r.set_enabled(false);
        assert_eq!(links.recv_timeout(Duration::from_secs(5)), Ok(Link::Unknown));
    }
    let bot = Bot::start(&[101]);
    let (r, links) = bot.reporter_telling(&Arc::new(Stub::default()));
    r.check();
    assert_eq!(links.recv_timeout(Duration::from_secs(5)), Ok(Link::NoLogin));
    bot.quiet();
}

#[test]
fn signed_out_nothing_is_opened_and_a_sign_in_is_noticed() {
    let bot = Bot::start(&[101]);
    let login = Arc::new(Stub::default());
    let r = bot.reporter(&login);
    r.publish(playing(7, 0));
    bot.quiet();
    login.set(Some((77, "A")));
    r.account_changed();
    assert_eq!(bot.token(), "OAuth A");
}

#[test]
fn a_switch_and_a_sign_out_hang_up() {
    let bot = Bot::start(&[101]);
    let login = Stub::of(77, "A");
    let r = bot.reporter(&login);
    r.publish(playing(7, 0));
    assert_eq!(bot.token(), "OAuth A");
    settled();
    // An account event that changed nothing.
    r.account_changed();
    bot.quiet();
    login.set(Some((8, "B")));
    r.account_changed();
    bot.ended();
    assert_eq!(bot.token(), "OAuth B");
    settled();
    login.set(None);
    r.account_changed();
    bot.ended();
    bot.quiet();
}

#[test]
fn the_switch_and_quitting_hang_up() {
    let bot = Bot::start(&[101]);
    let r = bot.reporter(&Stub::of(77, "A"));
    r.publish(playing(7, 0));
    bot.opened();
    settled();
    r.set_enabled(false);
    bot.ended();
    r.set_enabled(true);
    bot.opened();
    settled();
    let from = Instant::now();
    r.quit();
    assert!(from.elapsed() < Duration::from_millis(100));
    bot.ended();
    r.publish(playing(8, 0));
    bot.quiet();
}

/// The real session: the official token and only a live one, and no refresh on a copy.
#[test]
fn the_session_lends_its_own_live_token() {
    let store = sync_store();
    let token = |expires: f64| {
        json!({"access": "OFFICIAL", "refresh": "R1", "expiresAt": expires, "userURN": "soundcloud:users:77"})
            .to_string()
    };
    store.set_value("session.token", "WEB-SESSION");
    store.set_value(&storage_key(77), &token(4e9));
    let dead = "http://127.0.0.1:9/nativecloud/";
    let session = || OfficialSession::new(store.clone()).with_broker(dead).without_refresh();
    let o = session();
    assert_eq!(o.connected_token(), None, "no account is in");
    o.set_active_account(Some(77));
    assert_eq!((o.connected_account(), o.connected_token()), (Some(77), Some((77, "OFFICIAL".into()))));
    o.set_active_account(Some(8));
    assert_eq!((o.connected_account(), o.connected_token()), (None, None), "another account's is not used");

    store.set_value(&storage_key(77), &token(0.0));
    let o = session();
    o.set_active_account(Some(77));
    assert_eq!(o.connected_token(), None, "expired, and a copy doesn't refresh");
}

/// Against a bot running elsewhere (its own code, or the real host with a token that isn't
/// one): `SWIFTCLOUD_RPC_URL`, `SWIFTCLOUD_RPC_TOKEN`, `SWIFTCLOUD_RPC_SECS`.
#[test]
#[ignore = "needs a bot to talk to"]
fn live() {
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    let (url, token) = (var("SWIFTCLOUD_RPC_URL"), var("SWIFTCLOUD_RPC_TOKEN"));
    if let Err(why) = connect(&url, &token) {
        println!("refused: {why:?}");
        return;
    }
    let r = Reporter::start(url, Stub::of(42, &token), true, |l| println!("{l:?}"));
    for i in 0..var("SWIFTCLOUD_RPC_SECS").parse().unwrap_or(5) * 4 {
        r.publish(playing(7, 60_000 + i * 250));
        std::thread::sleep(Duration::from_millis(250));
    }
    r.quit();
    settled();
}

#[test]
fn a_position_is_counted_on_at_the_speed_it_plays_at() {
    let start = Instant::now();
    let mut p = Policy::new(true, start);
    for (speed, want) in [(1000, 14_000), (800, 13_200), (1500, 16_000), (2000, 18_000)] {
        p.observe(start, Snapshot { speed, ..playing(7, 10_000) });
        let told = p.answer(start + Duration::from_secs(4));
        assert_eq!(told.position_ms, want);
        assert!(told.body().get("speed").is_none(), "the protocol stays what it is");
    }
}

#[test]
fn what_soundcloud_cannot_say_goes_as_metadata_an_older_bot_passes_over() {
    let m = Metadata { title: "x".repeat(300), artist: "Me".into(), artwork: None };
    let snap = Snapshot { metadata: Some(Arc::new(m)), ..playing(-7, 10_000) };
    let body = snap.body();
    assert_eq!((body["trackId"].as_i64(), body["state"].as_str()), (Some(0), Some("stopped")));
    let told = &body["metadata"];
    assert_eq!((told["state"].as_str(), told["positionMs"].as_i64()), (Some("playing"), Some(10_000)));
    assert_eq!(told["title"].as_str().map(str::len), Some(200));
    assert!(told["artworkUrl"].is_null() && told.as_object().unwrap().len() == 6);
    assert!(playing(7, 0).body().get("metadata").is_none());
}
