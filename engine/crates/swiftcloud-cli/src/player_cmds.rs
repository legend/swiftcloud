//! Commands that drive the `Player` API.

use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use swiftcloud_core::api::ApiClient;
use swiftcloud_core::eq::EqPreset;
use swiftcloud_core::player::{self, Output, PlaybackStatus, Player, PlayerEvent};
use swiftcloud_core::stream::StreamResolver;

fn player(client: Arc<ApiClient>, output: Output) -> Result<(Player, Receiver<PlayerEvent>), String> {
    let resolver = StreamResolver::new(client);
    resolver.set_relay_profile(swiftcloud_core::cache::default_relay_profile());
    let p = Player::new(Arc::new(resolver), output).map_err(|e| e.to_string())?;
    let (tx, rx) = channel();
    p.set_event_handler(move |e| {
        let _ = tx.send(e);
    });
    Ok((p, rx))
}

/// Wait for an event matching `want` (other events are printed).
fn wait_for(
    rx: &Receiver<PlayerEvent>,
    timeout: Duration,
    want: impl Fn(&PlayerEvent) -> bool,
) -> Result<PlayerEvent, String> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(PlayerEvent::Error { message, .. }) => return Err(message),
            Ok(e) if want(&e) => return Ok(e),
            Ok(e) => println!("    event {e:?}"),
            Err(_) => return Err("timed out waiting for an event".into()),
        }
    }
}

/// Playback through the Player: on the default output device (quit with Ctrl-C), or
/// with `realtime_null` into a null sink paced like a 48 kHz device (silent). `limit`
/// stops after that many seconds.
pub fn play(
    client: Arc<ApiClient>,
    id: i64,
    eq: Option<EqPreset>,
    seek: Option<f64>,
    volume: f32,
    realtime_null: bool,
    limit: Option<f64>,
) -> Result<(), String> {
    let output = if realtime_null {
        println!("output: null sink, 48000 Hz, realtime");
        Output::Null { sample_rate: 48_000, realtime: true }
    } else {
        println!("output: {}", player::default_output_description().map_err(|e| e.to_string())?);
        Output::Device
    };
    let started = Instant::now();
    let (p, rx) = player(client, output)?;
    p.set_volume(volume);
    p.set_eq(eq);
    p.load_id(id, seek.is_none());
    wait_for(&rx, Duration::from_secs(30), |e| matches!(e, PlayerEvent::Ready { .. }))?;
    if let Some(s) = seek {
        p.seek(s);
        p.play();
    }
    loop {
        if limit.is_some_and(|l| started.elapsed().as_secs_f64() >= l) {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(PlayerEvent::Ended { .. }) => break,
            Ok(PlayerEvent::Error { message, .. }) => return Err(message),
            Ok(e) => println!("event {e:?}"),
            Err(_) => {}
        }
        let s = p.state();
        print!(
            "\r{:>8.1} / {:.1} s {:?}{} underruns {}   ",
            s.position,
            s.duration,
            s.status,
            if s.buffering { " (buffering)" } else { "" },
            s.underruns
        );
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }
    println!();
    Ok(())
}

/// Opens the default output with a silent callback (no sound) to check it initialises.
/// With a track id, also builds a device-backed Player and loads + seeks the track
/// paused: the output stream is created but never started.
pub fn device(client: Arc<ApiClient>, id: Option<i64>) -> Result<(), String> {
    println!("default output: {}", player::default_output_description().map_err(|e| e.to_string())?);
    let calls = player::probe_output_silently(0.5).map_err(|e| e.to_string())?;
    println!("stream ran {calls} silent callbacks in 0.5 s");
    if calls == 0 {
        return Err("output callback never ran".into());
    }
    if let Some(id) = id {
        let (p, rx) = player(client, Output::Device)?;
        p.load_id(id, false);
        wait_for(&rx, Duration::from_secs(30), |e| matches!(e, PlayerEvent::Ready { .. }))?;
        p.seek(10.0);
        wait_for(&rx, Duration::from_secs(10), |e| matches!(e, PlayerEvent::Seeked { .. }))?;
        let s = p.state();
        println!(
            "device player: {:?} at {:.3} s, source {} Hz → output {} Hz (stream never started)",
            s.status, s.position, s.source_sample_rate, s.output_sample_rate
        );
        if s.status != PlaybackStatus::Paused || (s.position - 10.0).abs() > 0.01 {
            return Err("unexpected device player state".into());
        }
    }
    println!("PASS");
    Ok(())
}

fn check(ok: bool, what: &str, failures: &mut u32) {
    println!("  [{}] {what}", if ok { "ok" } else { "FAIL" });
    if !ok {
        *failures += 1;
    }
}

/// The Player API against a null output: load, play, pause, seek, volume, EQ, ended.
/// The null sink runs at 48 kHz, so 44.1 kHz streams go through the resampler.
pub fn player_test(client: Arc<ApiClient>, id: i64) -> Result<(), String> {
    let mut failures = 0;
    let t0 = Instant::now();

    // 1. Realtime: position follows the wall clock, pause holds it.
    let (p, rx) = player(client.clone(), Output::Null { sample_rate: 48_000, realtime: true })?;
    p.load_id(id, true);
    let ready = wait_for(&rx, Duration::from_secs(30), |e| matches!(e, PlayerEvent::Ready { .. }))?;
    println!("  {ready:?} after {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0);
    wait_for(&rx, Duration::from_secs(5), |e| matches!(e, PlayerEvent::Playing))?;
    let s = p.state();
    println!(
        "  {} — source {} Hz → output {} Hz",
        s.track.as_ref().map_or("", |t| t.title.as_str()),
        s.source_sample_rate,
        s.output_sample_rate
    );
    // Time to first audio (the first segment is still downloading at Ready).
    while p.state().position == 0.0 && t0.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(5));
    }
    println!(
        "  first audio {:.0} ms after load (underruns so far {})",
        t0.elapsed().as_secs_f64() * 1000.0,
        p.state().underruns
    );
    let start = Instant::now();
    let p0 = p.state().position;
    std::thread::sleep(Duration::from_millis(2000));
    let advanced = p.state().position - p0;
    let wall = start.elapsed().as_secs_f64();
    check(
        (advanced - wall).abs() < 0.15,
        &format!("realtime: position advanced {advanced:.3} s in {wall:.3} s"),
        &mut failures,
    );
    println!("  underruns after 2 s: {}", p.state().underruns);
    p.pause();
    wait_for(&rx, Duration::from_secs(2), |e| matches!(e, PlayerEvent::Paused))?;
    let held = p.state().position;
    std::thread::sleep(Duration::from_millis(500));
    check((p.state().position - held).abs() < 1e-9, &format!("paused: position holds at {held:.3} s"), &mut failures);
    let t = Instant::now();
    p.seek(30.0);
    let seeked = wait_for(&rx, Duration::from_secs(10), |e| matches!(e, PlayerEvent::Seeked { .. }))?;
    let lat = t.elapsed().as_secs_f64() * 1000.0;
    let pos = p.state().position;
    check(
        (pos - 30.0).abs() < 0.01,
        &format!("seek while paused → {seeked:?}, position {pos:.3} s ({lat:.0} ms)"),
        &mut failures,
    );
    check(p.state().status == PlaybackStatus::Paused, "still paused after seek", &mut failures);
    p.set_volume(0.5);
    p.set_eq(EqPreset::built_in_named("bass-boost"));
    p.play();
    wait_for(&rx, Duration::from_secs(2), |e| matches!(e, PlayerEvent::Playing))?;
    std::thread::sleep(Duration::from_millis(1000));
    let s = p.state();
    check(
        s.position > 30.8 && s.position < 31.3 && s.volume == 0.5 && s.eq.is_some(),
        &format!(
            "playing after seek: {:.3} s, volume {}, eq {:?}",
            s.position,
            s.volume,
            s.eq.as_ref().map(|e| &e.name)
        ),
        &mut failures,
    );
    check(s.underruns == 0 || s.underruns < 3, &format!("underruns {}", s.underruns), &mut failures);
    drop(p);

    // 2. As fast as possible: play to the end, then replay from the end.
    let (p, rx) = player(client, Output::Null { sample_rate: 48_000, realtime: false })?;
    p.load_id(id, false);
    let Ok(PlayerEvent::Ready { duration, .. }) =
        wait_for(&rx, Duration::from_secs(30), |e| matches!(e, PlayerEvent::Ready { .. }))
    else {
        return Err("no ready".into());
    };
    check(p.state().status == PlaybackStatus::Paused, "load without autoplay stays paused", &mut failures);
    p.seek((duration - 20.0).max(0.0));
    p.play();
    let t = Instant::now();
    wait_for(&rx, Duration::from_secs(120), |e| matches!(e, PlayerEvent::Ended { .. }))?;
    let s = p.state();
    check(
        s.status == PlaybackStatus::Ended,
        &format!("ended after {:.2} s (fast)", t.elapsed().as_secs_f64()),
        &mut failures,
    );
    check(
        (s.position - duration).abs() < 0.1,
        &format!("end position {:.3} s vs duration {duration:.3} s", s.position),
        &mut failures,
    );
    p.play(); // replay from the start
    wait_for(&rx, Duration::from_secs(10), |e| matches!(e, PlayerEvent::Seeked { position } if *position == 0.0))?;
    wait_for(&rx, Duration::from_secs(10), |e| matches!(e, PlayerEvent::Playing))?;
    check(p.state().status == PlaybackStatus::Playing, "play after end restarts", &mut failures);
    p.stop();
    std::thread::sleep(Duration::from_millis(100));
    check(p.state().status == PlaybackStatus::Idle, "stop unloads", &mut failures);
    p.load_id(1_441_375_894, true); // encrypted-only track
    let err = wait_for(&rx, Duration::from_secs(30), |e| matches!(e, PlayerEvent::Ready { .. }));
    check(
        matches!(&err, Err(m) if m.contains("not playable")),
        &format!("DRM-only track fails clearly: {}", err.as_ref().err().map_or("(played?)", |s| s.as_str())),
        &mut failures,
    );
    check(p.state().status == PlaybackStatus::Failed, "status Failed", &mut failures);
    println!("{} in {:.1} s", if failures == 0 { "PASS" } else { "FAIL" }, t0.elapsed().as_secs_f64());
    if failures > 0 {
        return Err(format!("{failures} failure(s)"));
    }
    Ok(())
}
