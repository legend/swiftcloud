//! Speed, tuning and crossfade in the player, against the offline fixtures (null output).

use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use super::*;
use crate::fixture::tests::server;
use crate::fixture::{FixtureServer, FixtureSpec};

const OUT_RATE: u32 = 48_000;

fn fixtures() -> Option<FixtureServer> {
    server(vec![
        FixtureSpec::aac("a44", 44_100, 2, 440.0, 220_160),
        FixtureSpec::aac("b48", 48_000, 2, 880.0, 196_608).segments(0.5),
        FixtureSpec::aac("short48", 48_000, 2, 660.0, 38_912).segments(0.25),
    ])
}

fn player(server: &FixtureServer) -> (Player, Receiver<PlayerEvent>) {
    let p = Player::new(server.resolver(), Output::Null { sample_rate: OUT_RATE, realtime: false }).unwrap();
    let (tx, rx) = channel();
    p.set_event_handler(move |e| {
        let _ = tx.send(e);
    });
    (p, rx)
}

fn until(rx: &Receiver<PlayerEvent>, done: impl Fn(&PlayerEvent) -> bool) -> Vec<PlayerEvent> {
    let mut all = Vec::new();
    loop {
        let e = rx.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| panic!("timed out after {all:?}"));
        let last = done(&e);
        all.push(e);
        if last {
            return all;
        }
    }
}

fn ended(e: &PlayerEvent) -> bool {
    matches!(e, PlayerEvent::Ended { .. })
}

/// Loads `names` (the second queued), plays to the end: what was delivered, and the events.
fn play(server: &FixtureServer, names: &[&str], set: impl Fn(&Player)) -> (Vec<f32>, Vec<PlayerEvent>, PlayerState) {
    let (p, rx) = player(server);
    set(&p);
    p.load(server.track(names[0]), false);
    if let Some(next) = names.get(1) {
        p.set_next(Some(server.track(next)));
        until(&rx, |e| matches!(e, PlayerEvent::NextReady { .. }));
    } else {
        until(&rx, |e| matches!(e, PlayerEvent::Ready { .. }));
    }
    assert!(p.start_capture());
    p.play();
    let events = until(&rx, ended);
    let cap = p.take_capture().unwrap();
    assert_eq!(cap.underruns, []);
    let latency = p.output_latency_frames() as usize;
    let out = cap.samples[latency * 2..(latency + cap.delivered as usize) * 2].to_vec();
    (out, events, p.state())
}

/// How much of `hz` is in `stereo`'s left channel, 0…1.
fn level(stereo: &[f32], hz: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    let n = stereo.len() / 2;
    for (i, f) in stereo.chunks_exact(2).enumerate() {
        let a = i as f64 * hz / f64::from(OUT_RATE) * std::f64::consts::TAU;
        re += f64::from(f[0]) * a.cos();
        im += f64::from(f[0]) * a.sin();
    }
    (re * re + im * im).sqrt() * 2.0 / n as f64
}

fn part(out: &[f32], from: f64, to: f64) -> &[f32] {
    let at = |t: f64| (t * f64::from(OUT_RATE)) as usize * 2;
    &out[at(from)..at(to)]
}

#[test]
fn a_tuned_track_is_heard_at_432_to_its_end() {
    let Some(server) = fixtures() else { return };
    let (plain, ..) = play(&server, &["a44"], |_| {});
    let (out, _, state) = play(&server, &["a44"], |p| p.set_tuning(Tuning { a: 432.0, ..Default::default() }));
    let (from, to) = (part(&plain, 1.0, 4.0), part(&out, 1.0, 4.0));
    let tuned = level(to, 432.0);
    assert!(tuned > 0.8 * level(from, 440.0) && level(to, 440.0) < 0.1 * tuned, "{tuned}");
    let seconds = out.len() as f64 / 2.0 / f64::from(OUT_RATE);
    assert!((seconds - state.duration).abs() < 0.15, "{seconds} of {}", state.duration);
    assert!((state.position - state.duration).abs() < 0.1, "{} of {}", state.position, state.duration);
}

#[test]
fn speed_changes_how_long_it_takes_and_positions_stay_the_tracks() {
    let Some(server) = fixtures() else { return };
    for (speed, keep_pitch) in [(2.0, true), (2.0, false), (0.5, true), (0.8, false)] {
        let (out, _, state) = play(&server, &["a44"], |p| {
            p.set_tuning(Tuning { speed, keep_pitch, ..Default::default() });
        });
        let seconds = out.len() as f64 / 2.0 / f64::from(OUT_RATE);
        assert!((seconds - state.duration / speed).abs() < 0.2, "{speed}: {seconds} of {}", state.duration);
        assert!((state.position - state.duration).abs() < 0.1, "{speed}: {}", state.position);
        let hz = if keep_pitch { 440.0 } else { 440.0 * speed };
        let mid = part(&out, seconds * 0.3, seconds * 0.7);
        assert!(level(mid, hz) > 0.5 * level(part(&out, 0.2, 0.4), hz).max(0.1), "{speed} {keep_pitch}");
    }
    // A gapless pair joins the same way, in the same order.
    let (_, events, _) = play(&server, &["a44", "b48"], |p| {
        p.set_tuning(Tuning { speed: 1.5, a: 432.0, keep_pitch: true });
    });
    let changed = events.iter().filter(|e| matches!(e, PlayerEvent::TrackChanged { gapless: true, .. })).count();
    assert_eq!(changed, 1);
}

#[test]
fn a_crossfade_overlaps_the_two_and_nothing_else() {
    let Some(server) = fixtures() else { return };
    let (a, ..) = play(&server, &["a44"], |_| {});
    let (b, ..) = play(&server, &["b48"], |_| {});
    let (out, events, state) = play(&server, &["a44", "b48"], |p| p.set_crossfade(1.5));
    let overlap = (a.len() + b.len()) as f64 - out.len() as f64;
    let overlap = overlap / 2.0 / f64::from(OUT_RATE);
    assert!((1.2..1.6).contains(&overlap), "{overlap}");
    let changes: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            PlayerEvent::TrackChanged { track_id, gapless, .. } => Some((*track_id, *gapless)),
            _ => None,
        })
        .collect();
    assert_eq!(changes, [(server.track("b48").id, true)]);
    assert!((state.position - state.duration).abs() < 0.05, "{} of {}", state.position, state.duration);
    // Before it, the first track untouched; after it, the second.
    let start = (a.len() as f64 / 2.0 / f64::from(OUT_RATE)) - overlap;
    let before = part(&out, 0.0, start - 0.05);
    assert!(before == &a[..before.len()]);
    let after = &out[out.len() - b.len() + (overlap * f64::from(OUT_RATE)) as usize * 2 + 4800..];
    assert!(after == &b[b.len() - after.len()..]);
    // In the middle both, as loud as each other.
    let mid = part(&out, start + overlap / 2.0 - 0.05, start + overlap / 2.0 + 0.05);
    let (la, lb) = (level(mid, 440.0), level(mid, 880.0));
    assert!(la > 0.05 && lb > 0.05 && (0.5..2.0).contains(&(la / lb)), "{la} {lb}");
}

#[test]
fn a_fade_is_never_most_of_a_short_track_and_off_is_gapless() {
    let Some(server) = fixtures() else { return };
    let (a, ..) = play(&server, &["a44"], |_| {});
    let (b, ..) = play(&server, &["short48"], |_| {});
    let (out, ..) = play(&server, &["a44", "short48"], |p| p.set_crossfade(12.0));
    let overlap = (a.len() + b.len() - out.len()) as f64 / b.len() as f64;
    assert!((0.3..0.51).contains(&overlap), "{overlap}");
    let (out, ..) = play(&server, &["a44", "short48"], |p| p.set_crossfade(f64::NAN));
    assert_eq!(out.len(), a.len() + b.len());
    // A fade at a speed and a tuning.
    let (_, events, state) = play(&server, &["a44", "b48"], |p| {
        p.set_crossfade(1.0);
        p.set_tuning(Tuning { speed: 1.25, a: 432.0, keep_pitch: true });
    });
    assert!(events.iter().any(|e| matches!(e, PlayerEvent::TrackChanged { gapless: true, .. })));
    assert!((state.position - state.duration).abs() < 0.1);
}

#[test]
fn a_seek_before_the_fade_is_heard_goes_back_to_the_first_track() {
    let Some(server) = fixtures() else { return };
    let (p, rx) = player(&server);
    p.set_crossfade(1.0);
    p.load(server.track("short48"), false);
    p.set_next(Some(server.track("b48")));
    until(&rx, |e| matches!(e, PlayerEvent::NextReady { .. }));
    // Paused: the ring takes the whole short track, so the fade has begun in it.
    std::thread::sleep(Duration::from_millis(300));
    p.seek(0.1);
    until(&rx, |e| matches!(e, PlayerEvent::Seeked { .. }));
    let s = p.state();
    assert_eq!(s.track.map(|t| t.title), Some("short48".to_string()));
    assert!((s.position - 0.1).abs() < 0.05, "{}", s.position);
    p.play();
    let events = until(&rx, ended);
    assert_eq!(events.iter().filter(|e| matches!(e, PlayerEvent::TrackChanged { .. })).count(), 1);
    // Seeking once the second track is the one playing: the fade is left.
    let (p, rx) = player(&server);
    p.set_crossfade(1.0);
    p.load(server.track("short48"), true);
    p.set_next(Some(server.track("b48")));
    until(&rx, |e| matches!(e, PlayerEvent::TrackChanged { .. }));
    p.seek(1.0);
    let events = until(&rx, ended);
    assert!(events.iter().all(|e| !matches!(e, PlayerEvent::Error { .. })));
    assert!((p.state().position - p.state().duration).abs() < 0.05);
}
