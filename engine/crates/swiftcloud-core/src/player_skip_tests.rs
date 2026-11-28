//! Skipping the leading silence of a track (the common upload artifact): the engine
//! starts where the audio starts, against the offline fixtures (null output).

use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use super::*;
use crate::fixture::tests::server;
use crate::fixture::{FixtureServer, FixtureSpec};

const OUT_RATE: u32 = 48_000;

/// A 2 s silent lead before a 4 s 480 Hz tone.
fn fixtures() -> Option<FixtureServer> {
    server(vec![FixtureSpec::aac("quiet", 48_000, 2, 480.0, 294_912).lead_silence(2.0).segments(1.0)])
}

fn player(server: &FixtureServer) -> (Player, Receiver<PlayerEvent>) {
    let p = Player::new(server.resolver(), Output::Null { sample_rate: OUT_RATE, realtime: false }).unwrap();
    let (tx, rx) = channel();
    p.set_event_handler(move |e| {
        let _ = tx.send(e);
    });
    (p, rx)
}

/// Where the fixture's tone starts (seconds): the end of its encoded silence.
fn tone_start(server: &FixtureServer, name: &str) -> f64 {
    server.spec(name).lead_silence
}

/// Loads `quiet` and plays it out. Returns (first sounding output frame, the position
/// reported while the first samples were heard, events' names).
fn play(server: &FixtureServer, skip: Option<bool>, pending_seek: Option<f64>) -> (usize, f64, Vec<String>) {
    let (p, rx) = player(server);
    if let Some(on) = skip {
        p.set_skip_silence(on);
    }
    p.load(server.track("quiet"), false);
    // While it loads: a pending seek, what a restored position at launch is.
    if let Some(t) = pending_seek {
        p.seek(t);
    }
    let mut events = Vec::new();
    loop {
        let e = rx.recv_timeout(Duration::from_secs(20)).expect("event");
        let done = matches!(e, PlayerEvent::Ready { .. });
        events.push(e);
        if done {
            break;
        }
    }
    // Where the timeline starts: a skip (or the pending seek) reports itself as
    // `Seeked` right after `Ready`; without one the position stays at 0.
    let mut position = 0.0;
    while let Ok(e) = rx.recv_timeout(Duration::from_millis(300)) {
        if let PlayerEvent::Seeked { position: at } = e {
            position = at;
        }
        events.push(e);
    }
    assert!(p.start_capture());
    p.play();
    loop {
        let e = rx.recv_timeout(Duration::from_secs(30)).expect("event");
        let done = matches!(e, PlayerEvent::Ended { .. });
        events.push(e);
        if done {
            break;
        }
    }
    let cap = p.take_capture().unwrap();
    let latency = p.output_latency_frames() as usize;
    let start = (0..cap.delivered as usize).find(|&f| cap.samples[(latency + f) * 2].abs() > 0.1).expect("tone heard");
    let names = events
        .iter()
        .map(|e| match e {
            PlayerEvent::Loading { .. } => "Loading".into(),
            PlayerEvent::Ready { .. } => "Ready".into(),
            PlayerEvent::Seeked { position } => format!("Seeked {position:.3}"),
            PlayerEvent::Playing => "Playing".into(),
            PlayerEvent::Ended { .. } => "Ended".into(),
            e => format!("{e:?}"),
        })
        .collect();
    (start, position, names)
}

/// The skip lands on the tone (not the encode's smearing of it): the first seconds
/// heard are the tone, and the position starts at the tone's time.
#[test]
fn starts_at_the_tone() {
    let Some(server) = fixtures() else { return };
    let lead = tone_start(&server, "quiet");
    let (start, position, events) = play(&server, None, None);
    eprintln!(
        "silence {lead} s: first sample at output frame {start} ({:.3} s), position {position:.3}, {events:?}",
        start as f64 / f64::from(OUT_RATE)
    );
    // The skip reported its position: within the margin (+ a callback) of the tone.
    assert!((position - lead).abs() < 0.1, "position {position} vs tone at {lead}");
    assert!((start as f64) < (lead + 0.25) * f64::from(OUT_RATE), "the tone is heard at once, not after the silence");
}

/// With the preference off the silence plays: the first samples are quiet, the
/// position starts at 0.
#[test]
fn off_plays_the_silence() {
    let Some(server) = fixtures() else { return };
    let lead = tone_start(&server, "quiet");
    let (start, position, _) = play(&server, Some(false), None);
    eprintln!(
        "off: first sample at frame {start} ({:.3} s), position {position:.3}",
        start as f64 / f64::from(OUT_RATE)
    );
    assert!(position < 0.05, "position starts at 0, got {position}");
    // The tone is only heard after the whole lead (a couple of segments of margin).
    assert!((start as f64) > (lead - 0.25) * f64::from(OUT_RATE), "the lead should be played");
}

/// A pending seek (a position restored at launch, or a user's during loading) wins:
/// the player starts exactly there, silence or not.
#[test]
fn pending_seek_wins() {
    let Some(server) = fixtures() else { return };
    let lead = tone_start(&server, "quiet");
    // Into the silence: it plays from there (nothing to skip past).
    let (start, position, events) = play(&server, None, Some(1.0));
    eprintln!(
        "seek into the silence: first sample at frame {start} ({:.3} s), position {position:.3}, {events:?}",
        start as f64 / f64::from(OUT_RATE)
    );
    assert!((position - 1.0).abs() < 0.05, "position {position}");
    assert!((start as f64) < (lead - 1.0 + 0.25) * f64::from(OUT_RATE), "the silence after the seek is played");
    // Into the tone: the usual behaviour.
    let (_, position, _) = play(&server, None, Some(3.0));
    assert!((position - 3.0).abs() < 0.05, "position {position}");
}

/// The preloaded next track's leading silence is skipped too: the queue joins at the
/// next track's audio, and the timeline shows its tone's position after the switch.
#[test]
fn gapless_next_skips_its_silence() {
    let Some(server) = server(vec![
        FixtureSpec::aac("a", 48_000, 2, 480.0, 196_608),
        FixtureSpec::aac("b", 48_000, 2, 600.0, 294_912).lead_silence(2.0),
    ]) else {
        return;
    };
    let lead = tone_start(&server, "b");
    let (p, rx) = player(&server);
    p.load(server.track("a"), false);
    p.set_next(Some(server.track("b")));
    loop {
        if let PlayerEvent::NextReady { .. } = rx.recv_timeout(Duration::from_secs(20)).expect("event") {
            break;
        }
    }
    assert!(p.start_capture());
    p.play();
    let switched = loop {
        if let PlayerEvent::TrackChanged { gapless, .. } = rx.recv_timeout(Duration::from_secs(30)).expect("event") {
            break gapless;
        }
    };
    loop {
        if let PlayerEvent::Ended { .. } = rx.recv_timeout(Duration::from_secs(30)).expect("event") {
            break;
        }
    }
    assert!(switched, "the join should stay sample to sample");
    // All of a, then b from its tone: b's lead is never heard (the output ran faster than
    // real time, so the frames delivered say it, not a position read mid-play).
    let delivered = p.take_capture().unwrap().delivered as f64 / f64::from(OUT_RATE);
    let (a, b) = (196_608.0 / 48_000.0, 294_912.0 / 48_000.0);
    assert!((delivered - (a + b - lead)).abs() < 0.25, "heard {delivered:.3} s, expected {:.3}", a + b - lead);
}

/// Repeat One and Previous restart the track at its audio, not in its silence: a seek
/// to 0 (the person's own, dragging the bar there) still plays the lead.
#[test]
fn a_restart_goes_back_to_the_audio_not_the_silence() {
    let Some(server) = fixtures() else { return };
    let lead = tone_start(&server, "quiet");
    let (p, rx) = player(&server);
    p.load(server.track("quiet"), true);
    let seeked = |rx: &Receiver<PlayerEvent>| loop {
        match rx.recv_timeout(Duration::from_secs(20)).expect("event") {
            PlayerEvent::Seeked { position } => break position,
            _ => continue,
        }
    };
    assert!((seeked(&rx) - lead).abs() < 0.1, "the load skips the lead");
    p.restart();
    let at = seeked(&rx);
    assert!((at - lead).abs() < 0.1, "restart lands on the tone at {lead}, got {at}");
    p.seek(0.0);
    assert!(seeked(&rx) < 0.05, "an explicit seek to 0 is honoured");
}
