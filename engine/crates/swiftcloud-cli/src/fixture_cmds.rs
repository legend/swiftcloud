//! Offline commands: the Player against ffmpeg-generated fixtures on a loopback
//! server (no SoundCloud, no token, no audio device; needs ffmpeg).
//!
//!   fixture-gapless [--latency MS]   track boundaries before/after the preload
//!   fixture-limiter [--volume V]     Bass Boost peaks with the limiter off/on

use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use swiftcloud_core::eq::EqPreset;
use swiftcloud_core::fixture::{decode_stereo, FixtureServer, FixtureSpec};
use swiftcloud_core::player::{Capture, Output, Player, PlayerEvent};

const RATE: u32 = 48_000;

fn server(specs: Vec<FixtureSpec>) -> Result<FixtureServer, String> {
    let t = Instant::now();
    let s = FixtureServer::start(specs).map_err(|e| e.to_string())?;
    println!("fixtures ready in {:.0} ms (cached under the temp dir)", t.elapsed().as_secs_f64() * 1000.0);
    Ok(s)
}

fn player(server: &FixtureServer, realtime: bool) -> Result<(Player, Receiver<PlayerEvent>), String> {
    let p = Player::new(server.resolver(), Output::Null { sample_rate: RATE, realtime }).map_err(|e| e.to_string())?;
    let (tx, rx) = channel();
    p.set_event_handler(move |e| {
        let _ = tx.send(e);
    });
    Ok((p, rx))
}

fn wait(rx: &Receiver<PlayerEvent>, want: impl Fn(&PlayerEvent) -> bool) -> Result<PlayerEvent, String> {
    loop {
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(PlayerEvent::Error { message, .. }) => return Err(message),
            Ok(e) if want(&e) => return Ok(e),
            Ok(_) => {}
            Err(_) => return Err("timed out waiting for an event".into()),
        }
    }
}

/// Longest run of silent frames between the first and the last audible one.
fn longest_silence(cap: &Capture) -> u64 {
    let frames: Vec<bool> = cap.samples.chunks_exact(2).map(|f| f[0] == 0.0 && f[1] == 0.0).collect();
    let (Some(first), Some(last)) = (frames.iter().position(|s| !s), frames.iter().rposition(|s| !s)) else {
        return 0;
    };
    let (mut best, mut run) = (0, 0);
    for &silent in &frames[first..=last] {
        run = if silent { run + 1 } else { 0 };
        best = best.max(run);
    }
    best
}

fn ms(frames: u64) -> f64 {
    frames as f64 * 1000.0 / f64::from(RATE)
}

fn check(ok: bool, what: &str, failures: &mut u32) {
    println!("  [{}] {what}", if ok { "ok" } else { "FAIL" });
    if !ok {
        *failures += 1;
    }
}

/// Two short tracks (44.1 kHz AAC → 48 kHz AAC) in a realtime null sink: first the
/// old way (load the next one on Ended), then preloaded; then a three-track chain
/// as fast as possible, checking the frame count against separate decodes.
pub fn gapless(latency_ms: u64) -> Result<(), String> {
    let server = server(vec![
        FixtureSpec::aac("a44", 44_100, 2, 441.0, 131_072),
        FixtureSpec::aac("b48", 48_000, 2, 480.0, 98_304).segments(0.25),
        FixtureSpec::aac("c44", 44_100, 1, 882.0, 65_536).segments(0.5),
    ])?;
    let (a, b, c) = (server.track("a44"), server.track("b48"), server.track("c44"));
    let mut failures = 0;
    server.set_latency(Duration::from_millis(latency_ms));
    println!("simulated network latency {latency_ms} ms per request; realtime null sink at {RATE} Hz");

    // 1. Without preload: Ended → load.
    let (p, rx) = player(&server, true)?;
    p.load(a.clone(), false);
    wait(&rx, |e| matches!(e, PlayerEvent::Ready { .. }))?;
    std::thread::sleep(Duration::from_millis(300)); // full ring
    p.start_capture();
    p.play();
    wait(&rx, |e| matches!(e, PlayerEvent::Ended { .. }))?;
    p.load(b.clone(), true);
    wait(&rx, |e| matches!(e, PlayerEvent::Ended { .. }))?;
    let cap = p.take_capture().unwrap_or_default();
    let before = longest_silence(&cap);
    println!("  load on Ended: {:.1} ms of silence at the boundary ({before} frames)", ms(before));
    drop(p);

    // 2. Preloaded.
    let (p, rx) = player(&server, true)?;
    p.load(a.clone(), false);
    p.set_next(Some(b.clone()));
    wait(&rx, |e| matches!(e, PlayerEvent::NextReady { .. }))?;
    std::thread::sleep(Duration::from_millis(300));
    p.start_capture();
    p.play();
    wait(&rx, |e| matches!(e, PlayerEvent::TrackChanged { .. }))?;
    let lag = p.state().position;
    wait(&rx, |e| matches!(e, PlayerEvent::Ended { .. }))?;
    let cap = p.take_capture().unwrap_or_default();
    let after = longest_silence(&cap);
    println!(
        "  preloaded: {:.1} ms of silence ({after} frames), {} underruns; TrackChanged {:.1} ms after the boundary was heard",
        ms(after),
        cap.underruns.len(),
        lag * 1000.0
    );
    check(after <= 1 && cap.underruns.is_empty(), "no silence between the tracks", &mut failures);
    drop(p);

    // 3. Chain, as fast as possible (each next queued while the previous plays).
    server.set_latency(Duration::ZERO);
    let (p, rx) = player(&server, false)?;
    p.load(a.clone(), false);
    p.set_next(Some(b.clone()));
    wait(&rx, |e| matches!(e, PlayerEvent::NextReady { .. }))?;
    p.start_capture();
    p.play();
    wait(&rx, |e| matches!(e, PlayerEvent::TrackChanged { .. }))?;
    p.pause(); // hold the output while the next one is queued (a UI would do it in time)
    p.set_next(Some(c.clone()));
    wait(&rx, |e| matches!(e, PlayerEvent::NextReady { .. }))?;
    p.play();
    let changed = wait(&rx, |e| matches!(e, PlayerEvent::TrackChanged { .. }))?;
    wait(&rx, |e| matches!(e, PlayerEvent::Ended { .. }))?;
    let cap = p.take_capture().unwrap_or_default();
    let resolver = server.resolver();
    let mut separate = 0u64;
    for t in [&a, &b, &c] {
        let (info, pcm) = decode_stereo(&resolver, t).map_err(|e| e.to_string())?;
        let out = (pcm.len() as f64 / 2.0 * f64::from(RATE) / f64::from(info.sample_rate)).round() as u64;
        println!("    {}: {} frames at {} Hz → {out} at {RATE} Hz", t.title, pcm.len() / 2, info.sample_rate);
        separate += out;
    }
    println!(
        "  chain a44 → b48 → c44: {} frames delivered, {separate} when rendered separately (each boundary changes rate: exact)",
        cap.delivered
    );
    check(cap.delivered == separate, "frame count", &mut failures);
    check(matches!(changed, PlayerEvent::TrackChanged { gapless: true, .. }), "second switch gapless", &mut failures);
    println!("{}", if failures == 0 { "PASS" } else { "FAIL" });
    if failures > 0 {
        return Err(format!("{failures} failure(s)"));
    }
    Ok(())
}

/// A loud 65 Hz track (-3 dBFS) with Bass Boost (+9 dB, no preamp cut) and the
/// given volume, limiter off and on.
pub fn limiter(volume: f32) -> Result<(), String> {
    let server = server(vec![FixtureSpec::aac("bass", 48_000, 2, 65.0, 98_304).amplitude(0.7)])?;
    let mut peaks = Vec::new();
    for on in [false, true] {
        let (p, rx) = player(&server, false)?;
        p.set_eq(Some(EqPreset::bass_boost()));
        p.set_volume(volume);
        p.set_limiter(on);
        p.start_capture();
        p.load(server.track("bass"), true);
        let mut reduction = 0f32;
        loop {
            match rx.recv_timeout(Duration::from_millis(1)) {
                Ok(PlayerEvent::Ended { .. }) => break,
                Ok(PlayerEvent::Error { message, .. }) => return Err(message),
                _ => reduction = reduction.max(p.state().limiter_reduction_db),
            }
        }
        let cap = p.take_capture().unwrap_or_default();
        let peak = cap.samples.iter().fold(0f32, |m, x| m.max(x.abs()));
        let over = cap.samples.iter().filter(|x| x.abs() > 1.0).count();
        println!(
            "  limiter {}: peak {:+.2} dBFS, {over} samples over full scale, reduction up to {reduction:.2} dB",
            if on { "on " } else { "off" },
            20.0 * peak.log10()
        );
        peaks.push(peak);
    }
    let ceiling = 10f32.powf(swiftcloud_core::limiter::DEFAULT_CEILING_DB / 20.0);
    let ok = peaks[1] <= ceiling * (1.0 + 1e-5);
    println!("{}", if ok { "PASS" } else { "FAIL" });
    if ok {
        Ok(())
    } else {
        Err("limited output over the ceiling".into())
    }
}
