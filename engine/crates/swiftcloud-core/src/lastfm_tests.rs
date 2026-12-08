use std::time::{Duration, Instant};

use serde_json::json;

use super::*;
use crate::mock_http::{MockServer, Reply};

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter().map(|(k, val)| (k.to_string(), val.to_string())).collect()
}

#[test]
fn signatures_sort_and_leave_out_format() {
    let p = pairs(&[("method", "auth.getSession"), ("token", "T"), ("api_key", "K"), ("format", "json")]);
    // api_keyK + methodauth.getSession + tokenT + secret
    assert_eq!(sign(&p, "S"), crate::hash::md5_hex(b"api_keyKmethodauth.getSessiontokenTS"));
    // Array parameters sort as strings ("artist[0]" before "duration[0]").
    let q = pairs(&[("track[0]", "b"), ("artist[0]", "a")]);
    assert_eq!(sign(&q, "x"), crate::hash::md5_hex(b"artist[0]atrack[0]bx"));
}

fn song(id: i64, duration: f64) -> Playing {
    Playing { id, title: format!("Song {id}"), artist: "Someone".into(), local: false, duration }
}

fn obs(track: Option<Playing>, playing: bool, position: f64) -> Observation {
    Observation { track, playing, position }
}

#[test]
fn a_play_counts_at_half_or_four_minutes() {
    let t0 = Instant::now();
    let mut t = Tracker::default();
    let due = t.observe(&obs(Some(song(1, 200.0)), true, 0.0), t0, 1000);
    assert_eq!(due, vec![Due::NowPlaying(song(1, 200.0))]);
    assert_eq!(t.deadline(t0), Some(t0 + Duration::from_secs(100)));
    assert_eq!(t.tick(t0 + Duration::from_secs(99)), None);
    assert_eq!(t.tick(t0 + Duration::from_secs(100)), Some(Due::Scrobble(song(1, 200.0), 1000)));
    assert_eq!(t.tick(t0 + Duration::from_secs(150)), None, "once");
    // A long track counts at four minutes.
    let mut t = Tracker::default();
    t.observe(&obs(Some(song(2, 3600.0)), true, 0.0), t0, 0);
    assert_eq!(t.deadline(t0), Some(t0 + Duration::from_secs(240)));
    // 30 seconds or less never counts.
    let mut t = Tracker::default();
    t.observe(&obs(Some(song(3, 30.0)), true, 0.0), t0, 0);
    assert_eq!(t.deadline(t0), None);
    assert_eq!(t.tick(t0 + Duration::from_secs(3600)), None);
}

#[test]
fn pauses_and_seeks_count_listening_time_only() {
    let t0 = Instant::now();
    let s = |n| t0 + Duration::from_secs(n);
    let mut t = Tracker::default();
    t.observe(&obs(Some(song(1, 200.0)), true, 0.0), s(0), 0);
    t.observe(&obs(Some(song(1, 200.0)), false, 60.0), s(60), 0);
    assert_eq!(t.deadline(s(500)), None, "paused: no deadline");
    assert_eq!(t.tick(s(500)), None);
    // Resumed: 40 more seconds; a seek forward doesn't add any.
    let due = t.observe(&obs(Some(song(1, 200.0)), true, 150.0), s(500), 0);
    assert!(due.is_empty(), "now playing isn't repeated");
    assert_eq!(t.deadline(s(500)), Some(s(540)));
    assert!(matches!(t.tick(s(540)), Some(Due::Scrobble(..))));
}

#[test]
fn a_new_track_or_a_replay_is_a_new_play() {
    let t0 = Instant::now();
    let s = |n| t0 + Duration::from_secs(n);
    let mut t = Tracker::default();
    t.observe(&obs(Some(song(1, 100.0)), true, 0.0), s(0), 0);
    t.observe(&obs(Some(song(1, 100.0)), true, 40.0), s(40), 0);
    // Skipped before it counted: nothing for track 1.
    let due = t.observe(&obs(Some(song(2, 100.0)), true, 0.0), s(45), 45);
    assert_eq!(due, vec![Due::NowPlaying(song(2, 100.0))]);
    assert_eq!(t.tick(s(95)), Some(Due::Scrobble(song(2, 100.0), 45)));
    // Played again from the start after it counted (repeat one).
    let due = t.observe(&obs(Some(song(2, 100.0)), true, 0.5), s(150), 150);
    assert_eq!(due, vec![Due::NowPlaying(song(2, 100.0))]);
    assert_eq!(t.tick(s(200)), Some(Due::Scrobble(song(2, 100.0), 150)));
    // The length that arrives late is used.
    let mut t = Tracker::default();
    t.observe(&obs(Some(song(3, 0.0)), true, 0.0), s(0), 0);
    assert_eq!(t.deadline(s(0)), None);
    t.observe(&obs(Some(song(3, 120.0)), true, 1.0), s(1), 0);
    assert_eq!(t.deadline(s(1)), Some(s(60)));
    // Stopped: nothing plays.
    assert!(t.observe(&obs(None, false, 0.0), s(2), 0).is_empty());
    assert_eq!(t.deadline(s(2)), None);
}

#[test]
fn the_client_signs_posts_and_reads_errors() {
    let server = MockServer::start();
    let creds = Credentials::new("KEY", "SECRET");
    let client = Client::with_base(creds.clone(), &server.url("/2.0/"));
    server.json("GET", "/2.0/", json!({"token": "TOK"}));
    assert_eq!(client.token().unwrap(), "TOK");
    let r = &server.requests()[0];
    assert_eq!(r.q("method"), Some("auth.getToken"));
    assert_eq!(r.q("api_key"), Some("KEY"));
    assert_eq!(r.q("format"), Some("json"));
    let signed = pairs(&[("method", "auth.getToken"), ("api_key", "KEY")]);
    assert_eq!(r.q("api_sig").map(str::to_string), Some(sign(&signed, "SECRET")));
    assert!(client.approval_url("TOK").ends_with("?api_key=KEY&token=TOK"));

    // Not approved yet: error 14, with an HTTP error status.
    server.clear_log();
    server.on("GET", "/2.0/", |_| Reply::status_json(403, json!({"error": 14, "message": "Unauthorized Token"})));
    let e = client.session("TOK").unwrap_err();
    assert!(e.not_yet_approved() && !e.retry_later() && !e.signed_out());

    server.json("GET", "/2.0/", json!({"session": {"name": "someone", "key": "SK", "subscriber": 0}}));
    let session = client.session("TOK").unwrap();
    assert_eq!(session.name, "someone");
    assert!(!format!("{session:?}").contains("SK"), "the key never prints");

    server.clear_log();
    server.json("POST", "/2.0/", json!({"scrobbles": {"@attr": {"accepted": 2, "ignored": 0}}}));
    let plays = [
        Scrobble {
            artist: "A".into(),
            track: "One".into(),
            timestamp: 10,
            duration: 200,
            mbid: Some("m-1".into()),
            album: None,
        },
        Scrobble { artist: "B".into(), track: "Two".into(), timestamp: 20, duration: 0, mbid: None, album: None },
    ];
    assert_eq!(client.scrobble(&session, &plays).unwrap(), 2);
    let w = &server.writes()[0];
    let body = String::from_utf8(w.body.clone()).unwrap();
    let form: Vec<(String, String)> = url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
    let get = |k: &str| form.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    assert_eq!(get("method"), Some("track.scrobble"));
    assert_eq!((get("artist[0]"), get("track[1]"), get("timestamp[1]")), (Some("A"), Some("Two"), Some("20")));
    assert_eq!((get("mbid[0]"), get("mbid[1]"), get("duration[1]")), (Some("m-1"), None, None));
    assert_eq!(get("sk"), Some("SK"));
    let signed: Vec<(String, String)> = form.iter().filter(|(k, _)| k != "api_sig" && k != "format").cloned().collect();
    assert_eq!(get("api_sig").map(str::to_string), Some(sign(&signed, "SECRET")));

    // A revoked session, and Last.fm being down.
    server.on("POST", "/2.0/", |_| Reply::status_json(403, json!({"error": 9, "message": "Invalid session key"})));
    assert!(client.scrobble(&session, &plays).unwrap_err().signed_out());
    server.on("POST", "/2.0/", |_| Reply::status_json(503, json!({"error": 16, "message": "Try again later"})));
    assert!(client.now_playing(&session, &plays[0]).unwrap_err().retry_later());
}
