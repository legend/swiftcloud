//! Gapless preload against the offline fixtures (null output, no network, no device).
//! Each case renders a reference the way the engine should, from separate linear
//! decodes, and compares the captured output with it sample for sample.

use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use super::*;
use crate::fixture::tests::{alignment, leading_quiet, server, stereo};
use crate::fixture::{decode_stereo, FixtureServer, FixtureSpec};

const OUT_RATE: u32 = 48_000;

fn fixtures() -> Option<FixtureServer> {
    server(vec![
        FixtureSpec::aac("a44", 44_100, 2, 441.0, 131_072),
        FixtureSpec::aac("b48", 48_000, 2, 480.0, 98_304).segments(0.25),
        FixtureSpec::aac("c44", 44_100, 1, 882.0, 65_536).segments(0.5),
        FixtureSpec::mp3_hls("m48", 48_000, 2, 600.0, 72_000).segments(0.5),
        FixtureSpec::aac("short44", 44_100, 2, 441.0, 22_528).segments(0.25),
        FixtureSpec::mp3_hls("l48", 48_000, 2, 600.0, 72_000).segments(0.5).lame_tag(),
        FixtureSpec::mp3_progressive("lp48", 48_000, 2, 480.0, 60_000).lame_tag(),
    ])
}

fn player(server: &FixtureServer, realtime: bool) -> (Player, Receiver<PlayerEvent>) {
    let p = Player::new(server.resolver(), Output::Null { sample_rate: OUT_RATE, realtime }).unwrap();
    let (tx, rx) = channel();
    p.set_event_handler(move |e| {
        let _ = tx.send(e);
    });
    (p, rx)
}

/// Events until (and including) the first one matching `until`.
fn events_until(
    rx: &Receiver<PlayerEvent>,
    timeout: Duration,
    until: impl Fn(&PlayerEvent) -> bool,
) -> Vec<PlayerEvent> {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let e = rx.recv_timeout(left).unwrap_or_else(|_| panic!("timed out; events so far {out:?}"));
        let done = until(&e);
        out.push(e);
        if done {
            return out;
        }
    }
}

/// Compact event names for order checks.
fn names(events: &[PlayerEvent], server: &FixtureServer) -> Vec<String> {
    let name = |id: i64| server.tracks().iter().find(|t| t.id == id).map_or("?".into(), |t| t.title.clone());
    events
        .iter()
        .map(|e| match e {
            PlayerEvent::Loading { track_id } => format!("Loading {}", name(*track_id)),
            PlayerEvent::Ready { track_id, .. } => format!("Ready {}", name(*track_id)),
            PlayerEvent::Playing => "Playing".into(),
            PlayerEvent::Paused => "Paused".into(),
            PlayerEvent::Seeked { .. } => "Seeked".into(),
            PlayerEvent::Ended { track_id } => format!("Ended {}", name(*track_id)),
            PlayerEvent::Error { track_id, .. } => format!("Error {}", track_id.map_or("-".into(), name)),
            PlayerEvent::NextReady { track_id } => format!("NextReady {}", name(*track_id)),
            PlayerEvent::PreloadFailed { track_id, .. } => format!("PreloadFailed {}", name(*track_id)),
            PlayerEvent::TrackChanged { previous, track_id, gapless, .. } => {
                format!("TrackChanged {}->{}{}", name(*previous), name(*track_id), if *gapless { "" } else { " (gap)" })
            }
        })
        .collect()
}

/// The engine's rendering rule, from separate decodes: tracks at the same source rate
/// share one resampler, otherwise each gets its own (the previous one flushed).
/// Returns the output and each track's first output frame. `skip` drops that many
/// source frames from the first track (a seek).
fn reference(server: &FixtureServer, names: &[&str], skip: usize) -> (Vec<f32>, Vec<u64>) {
    let resolver = server.resolver();
    let decoded = names.iter().map(|name| {
        let (info, pcm) = decode_stereo(&resolver, &server.track(name)).unwrap();
        (info.sample_rate, pcm)
    });
    render(decoded.collect(), skip)
}

/// [`reference`] from what the fixtures were encoded from: what a perfect codec and
/// a gapless player would give.
fn source_reference(server: &FixtureServer, names: &[&str]) -> (Vec<f32>, Vec<u64>) {
    let sources = names.iter().map(|name| {
        let spec = server.spec(name);
        (spec.sample_rate, stereo(&server.source_pcm(name).unwrap(), spec.channels))
    });
    render(sources.collect(), 0)
}

/// Tracks (source rate, stereo PCM) through the engine's resampling rule.
fn render(tracks: Vec<(u32, Vec<f32>)>, skip: usize) -> (Vec<f32>, Vec<u64>) {
    let mut out = Vec::new();
    let mut starts = Vec::new();
    let mut stretch: Option<(Stretch, u64)> = None;
    for (i, (rate, mut pcm)) in tracks.into_iter().enumerate() {
        if i == 0 {
            pcm.drain(..skip * 2);
        }
        match stretch.take() {
            Some((s, base)) if s.from == rate => {
                starts.push(base + s.output_position());
                stretch = Some((s, base));
            }
            other => {
                if let Some((mut s, _)) = other {
                    s.finish(&mut out);
                }
                let base = out.len() as u64 / 2;
                starts.push(base);
                stretch = (rate != OUT_RATE).then(|| (Stretch::new(rate, OUT_RATE), base));
            }
        }
        match stretch.as_mut() {
            Some((s, _)) => s.process(&pcm, &mut out),
            None => out.extend_from_slice(&pcm),
        }
    }
    if let Some((mut s, _)) = stretch {
        s.finish(&mut out);
    }
    (out, starts)
}

/// Longest run of exactly silent frames (both channels 0.0) in `frames` around `at`.
/// What the sink rendered of the delivered frames, aligned with the reference (the
/// limiter's look-ahead dropped). All of it: the track ends only once the look-ahead
/// has played out.
fn heard_output(p: &Player, cap: &Capture) -> Vec<f32> {
    let latency = p.output_latency_frames() as usize;
    let end = (latency + cap.delivered as usize) * 2;
    assert!(cap.samples.len() >= end, "output cut short: {} of {} frames", cap.samples.len() / 2, end / 2);
    cap.samples[latency * 2..end].to_vec()
}

fn zero_run(stereo: &[f32], at: u64, radius: u64) -> u64 {
    let n = stereo.len() as u64 / 2;
    let (lo, hi) = (at.saturating_sub(radius), (at + radius).min(n));
    let (mut best, mut run) = (0, 0);
    for f in lo..hi {
        let i = f as usize * 2;
        if stereo[i] == 0.0 && stereo[i + 1] == 0.0 {
            run += 1;
            best = best.max(run);
        } else {
            run = 0;
        }
    }
    best
}

/// Plays `first` then `second` (preloaded) into a fast null sink and checks the
/// output against the reference: frame count, samples, boundary, events. Returns the
/// captured output (stereo, aligned with the reference).
fn gapless_pair(server: &FixtureServer, first: &str, second: &str) -> Vec<f32> {
    let (a, b) = (server.track(first), server.track(second));
    let (p, rx) = player(server, false);
    p.load(a.clone(), false);
    p.set_next(Some(b.clone()));
    let pre = events_until(&rx, Duration::from_secs(20), |e| matches!(e, PlayerEvent::NextReady { .. }));
    assert!(p.state().next_ready);
    assert!(p.start_capture());
    p.play();
    let events = events_until(&rx, Duration::from_secs(30), |e| matches!(e, PlayerEvent::Ended { .. }));
    let cap = p.take_capture().unwrap();
    let all = [pre, events.clone()].concat();
    assert_eq!(
        names(&all, server),
        [
            format!("Loading {first}"),
            format!("Ready {first}"),
            format!("NextReady {second}"),
            "Playing".into(),
            format!("TrackChanged {first}->{second}"),
            format!("Ended {second}"),
        ]
    );
    let (want, starts) = reference(server, &[first, second], 0);
    let (_, alone_a) = decode_stereo(&server.resolver(), &a).unwrap();
    let (info_b, alone_b) = decode_stereo(&server.resolver(), &b).unwrap();
    let ratio = |rate: u32| f64::from(OUT_RATE) / f64::from(rate);
    let separate = (alone_a.len() as f64 / 2.0 * ratio(server.spec(first).sample_rate)).round() as u64
        + (alone_b.len() as f64 / 2.0 * ratio(info_b.sample_rate)).round() as u64;
    let heard = heard_output(&p, &cap);
    let got = &heard[..];
    let max_diff = got.iter().zip(&want).map(|(x, y)| (x - y).abs()).fold(0f32, f32::max);
    let (gap_got, gap_want) = (zero_run(got, starts[1], 2048), zero_run(&want, starts[1], 2048));
    eprintln!(
        "{first} -> {second}: delivered {} frames, reference {}, tracks rendered separately {separate}; \
         boundary at frame {}; max |diff| {max_diff:e}; zero run at boundary {gap_got} (reference {gap_want})",
        cap.delivered,
        want.len() / 2,
        starts[1]
    );
    assert_eq!(cap.delivered, want.len() as u64 / 2, "frame count");
    // One shared resampler rounds the pair once instead of twice.
    assert!(cap.delivered.abs_diff(separate) <= 1, "{} vs {separate}", cap.delivered);
    assert_eq!(max_diff, 0.0, "output differs from the reference");
    assert!(gap_got <= gap_want, "silence inserted at the boundary");
    assert_eq!(cap.underruns, []);
    let s = p.state();
    assert_eq!(s.track.as_ref().map(|t| t.id), Some(b.id));
    assert!((s.position - s.duration).abs() < 0.05, "end position {} of {}", s.position, s.duration);
    assert_eq!(s.next_track_id, None);
    got.to_vec()
}

#[test]
fn gapless_resampled_to_native_rate() {
    let Some(server) = fixtures() else { return };
    gapless_pair(&server, "a44", "b48"); // resampler flushed, next passes through
    gapless_pair(&server, "m48", "a44"); // MP3 → AAC, passthrough → resampled
}

#[test]
fn gapless_same_rate_shares_the_resampler() {
    let Some(server) = fixtures() else { return };
    gapless_pair(&server, "a44", "c44"); // 44.1 kHz stereo → mono, one resampler
    gapless_pair(&server, "b48", "m48"); // no resampling at all
}

/// MP3s with a LAME tag join without the encoder's delay and padding: against the PCM
/// the fixtures were encoded from, played back to back, the boundary sits at the
/// first track's exact length and both sides line up to the sample.
#[test]
fn gapless_mp3_trims_encoder_delay_and_padding() {
    let Some(server) = fixtures() else { return };
    for (first, second) in [("l48", "lp48"), ("lp48", "l48"), ("l48", "a44")] {
        let got = gapless_pair(&server, first, second);
        let (want, starts) = source_reference(&server, &[first, second]);
        let boundary = starts[1] as i64;
        assert_eq!(boundary as u64, server.spec(first).frames, "{first}: boundary");
        assert_eq!(got.len(), want.len(), "{first} -> {second}: length");
        // Each side of the boundary on its own (the other one as silence), then both.
        let (a, b) = want.split_at(boundary as usize * 2);
        let (got_a, got_b) = got.split_at(boundary as usize * 2);
        let before = alignment(got_a, a, boundary, 1152, 2048);
        let after = alignment(got_b, b, 0, 1152, 2048);
        let across = alignment(&got, &want, boundary, 1152, 0);
        let quiet = leading_quiet(&got[boundary as usize * 2..]);
        eprintln!(
            "{first} -> {second} vs source: boundary at frame {boundary}; end of {first} {before:.4?}; \
             start of {second} {after:.4?}; across {across:.4?}; quiet frames after the boundary {quiet}"
        );
        for (side, name) in [(&before, first), (&after, second)] {
            assert_eq!(side.lag, 0, "{first} -> {second}: {side:?}");
            // AAC smears the fixture's hard onset (pre-echo), which blurs the sub-frame
            // estimate; MP3 is within a few hundredths of a frame.
            let mp3 = server.spec(name).codec != crate::fixture::FixtureCodec::AacHls;
            assert!(side.fraction.abs() < if mp3 { 0.02 } else { 0.25 }, "{first} -> {second}: {side:?}");
            assert!(side.residual < if mp3 { 2e-3 } else { 1e-2 }, "{first} -> {second}: {side:?}");
        }
        // One gain for both codecs: what's left is their level difference.
        assert!(across.residual < 0.02 && (0.9..1.05).contains(&across.gain), "{across:?}");
        assert!(quiet < 4, "{quiet} quiet frames after the boundary");
    }
}

#[test]
fn expired_link_before_the_switch_is_resigned() {
    let Some(server) = fixtures() else { return };
    let (a, b) = (server.track("a44"), server.track("b48"));
    let (p, rx) = player(&server, false);
    p.load(a.clone(), false);
    p.set_next(Some(b.clone()));
    events_until(&rx, Duration::from_secs(20), |e| matches!(e, PlayerEvent::NextReady { .. }));
    let before = server.stats();
    // The preload holds the playlist and its first segments; the rest now answer 403.
    server.expire(b.id);
    p.start_capture();
    p.play();
    let events = events_until(&rx, Duration::from_secs(30), |e| matches!(e, PlayerEvent::Ended { .. }));
    let after = server.stats();
    let cap = p.take_capture().unwrap();
    let (want, _) = reference(&server, &["a44", "b48"], 0);
    let heard = heard_output(&p, &cap);
    let got = &heard[..];
    eprintln!(
        "expired: 403s {}, re-signs {}, delivered {} of {}",
        after.expired - before.expired,
        after.signs[&b.id] - before.signs.get(&b.id).copied().unwrap_or(0),
        cap.delivered,
        want.len() / 2
    );
    assert!(names(&events, &server).contains(&"TrackChanged a44->b48".to_string()));
    assert!(after.expired > before.expired, "no request hit the expired signature");
    assert!(after.signs[&b.id] > before.signs.get(&b.id).copied().unwrap_or(0), "not re-signed");
    assert_eq!(got, &want[..], "re-signed stream differs");
}

#[test]
fn failed_preload_falls_back_to_a_normal_load() {
    let Some(server) = fixtures() else { return };
    let (a, b) = (server.track("short44"), server.track("b48"));
    let run = |failures: u32| {
        let (p, rx) = player(&server, false);
        server.fail_opens(b.id, failures);
        p.load(a.clone(), false);
        p.set_next(Some(b.clone()));
        let mut events = events_until(&rx, Duration::from_secs(20), |e| matches!(e, PlayerEvent::PreloadFailed { .. }));
        assert!(!p.state().next_ready);
        assert_eq!(p.state().next_track_id, Some(b.id));
        p.play();
        events.extend(events_until(&rx, Duration::from_secs(30), |e| {
            matches!(e, PlayerEvent::Ended { .. } | PlayerEvent::Error { .. })
        }));
        (names(&events, &server), p.state())
    };
    // The retry at the end succeeds: a normal load, with a gap.
    let (events, state) = run(1);
    assert_eq!(
        events,
        [
            "Loading short44",
            "Ready short44",
            "PreloadFailed b48",
            "Playing",
            "TrackChanged short44->b48 (gap)",
            "Loading b48",
            "Ready b48",
            "Playing",
            "Ended b48"
        ]
    );
    assert_eq!(state.status, PlaybackStatus::Ended);
    // It fails again: reported like any failed load.
    let (events, state) = run(2);
    assert_eq!(&events[4..], ["TrackChanged short44->b48 (gap)", "Loading b48", "Error b48"]);
    assert_eq!(state.status, PlaybackStatus::Failed);
}

#[test]
fn seek_rolls_back_a_queued_switch() {
    let Some(server) = fixtures() else { return };
    let (a, b) = (server.track("short44"), server.track("b48"));
    let (p, rx) = player(&server, false);
    p.load(a.clone(), false);
    p.set_next(Some(b.clone()));
    // Paused, the engine still fills the ring (a second): all of the 0.5 s track and
    // the start of the next. The switch is queued but not heard.
    let mut events = events_until(&rx, Duration::from_secs(20), |e| matches!(e, PlayerEvent::NextReady { .. }));
    let t0 = Instant::now();
    while p.state().next_track_id.is_some() {
        assert!(t0.elapsed() < Duration::from_secs(20), "switch never queued");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(p.state().track.as_ref().map(|t| t.id), Some(a.id));
    p.seek(0.25);
    events.extend(events_until(&rx, Duration::from_secs(10), |e| matches!(e, PlayerEvent::Seeked { .. })));
    assert_eq!(p.state().next_track_id, Some(b.id), "next track queued again");
    events.extend(events_until(&rx, Duration::from_secs(20), |e| matches!(e, PlayerEvent::NextReady { .. })));
    p.start_capture();
    p.play();
    events.extend(events_until(&rx, Duration::from_secs(30), |e| matches!(e, PlayerEvent::Ended { .. })));
    let cap = p.take_capture().unwrap();
    assert_eq!(
        names(&events, &server),
        [
            "Loading short44",
            "Ready short44",
            "NextReady b48",
            "Seeked",
            "NextReady b48",
            "Playing",
            "TrackChanged short44->b48",
            "Ended b48"
        ]
    );
    let (want, _) = reference(&server, &["short44", "b48"], 11_025);
    let heard = heard_output(&p, &cap);
    let got = &heard[..];
    let max_diff = got.iter().zip(&want).map(|(x, y)| (x - y).abs()).fold(0f32, f32::max);
    eprintln!(
        "seek rollback: delivered {} frames, reference {}, max |diff| {max_diff:e}",
        cap.delivered,
        want.len() / 2
    );
    assert_eq!(cap.delivered, want.len() as u64 / 2);
    // The seek is sample-exact (decoder preroll), the switch redone from scratch.
    assert_eq!(max_diff, 0.0);
}

#[test]
fn load_and_stop_cancel_the_preload() {
    let Some(server) = fixtures() else { return };
    let (a, b, c) = (server.track("a44"), server.track("b48"), server.track("short44"));
    let (p, rx) = player(&server, false);
    // A new load drops a ready preload: the new track ends, nothing follows.
    p.load(a.clone(), false);
    p.set_next(Some(b.clone()));
    events_until(&rx, Duration::from_secs(20), |e| matches!(e, PlayerEvent::NextReady { .. }));
    p.load(c.clone(), true);
    let events =
        names(&events_until(&rx, Duration::from_secs(30), |e| matches!(e, PlayerEvent::Ended { .. })), &server);
    assert_eq!(events, ["Loading short44", "Ready short44", "Playing", "Ended short44"]);
    assert_eq!(p.state().next_track_id, None);
    // Stop while the preload is in flight (slow network): its result is dropped.
    server.set_latency(Duration::from_millis(150));
    p.load(a.clone(), false);
    events_until(&rx, Duration::from_secs(20), |e| matches!(e, PlayerEvent::Ready { .. }));
    p.set_next(Some(b.clone()));
    std::thread::sleep(Duration::from_millis(50)); // the preload has started
    p.stop();
    std::thread::sleep(Duration::from_millis(1500));
    server.set_latency(Duration::ZERO);
    let late: Vec<PlayerEvent> = rx.try_iter().collect();
    assert!(late.is_empty(), "{late:?}");
    let s = p.state();
    assert_eq!((s.status, s.next_track_id), (PlaybackStatus::Idle, None));
    // Clearing the next track also cancels.
    p.load(c.clone(), false);
    p.set_next(Some(b.clone()));
    p.set_next(None);
    p.play();
    let events =
        names(&events_until(&rx, Duration::from_secs(30), |e| matches!(e, PlayerEvent::Ended { .. })), &server);
    assert!(!events.iter().any(|e| e.contains("b48")), "{events:?}");
}

/// Realtime (paced like a device): a three-track chain, the UI queueing each next
/// track when told the previous one changed. The listener's timeline has no silence
/// between the first and the last sample, and the state follows within a callback.
#[test]
fn gapless_chain_in_realtime() {
    let Some(server) = fixtures() else { return };
    let (a, b, c) = (server.track("a44"), server.track("b48"), server.track("c44"));
    let (p, rx) = player(&server, true);
    // Start with a full ring: autoplay starts on the first block, and under load the
    // first second can underrun before the boundaries this is about.
    p.load(a.clone(), false);
    p.set_next(Some(b.clone()));
    let mut events = events_until(&rx, Duration::from_secs(20), |e| matches!(e, PlayerEvent::NextReady { .. }));
    std::thread::sleep(Duration::from_millis(300));
    p.start_capture();
    p.play();
    events.extend(events_until(&rx, Duration::from_secs(20), |e| matches!(e, PlayerEvent::TrackChanged { .. })));
    let at_change = p.state();
    p.set_next(Some(c.clone()));
    events.extend(events_until(&rx, Duration::from_secs(20), |e| matches!(e, PlayerEvent::TrackChanged { .. })));
    events.extend(events_until(&rx, Duration::from_secs(20), |e| matches!(e, PlayerEvent::Ended { .. })));
    let cap = p.take_capture().unwrap();
    assert_eq!(
        names(&events, &server),
        [
            "Loading a44",
            "Ready a44",
            "NextReady b48",
            "Playing",
            "TrackChanged a44->b48",
            "NextReady c44",
            "TrackChanged b48->c44",
            "Ended c44"
        ]
    );
    assert_eq!(at_change.track.as_ref().map(|t| t.id), Some(b.id));
    // One engine tick (10 ms) plus a callback when idle; scheduling under a loaded
    // test run can stretch that.
    assert!(at_change.position < 0.25, "state followed {:.3} s late", at_change.position);
    let frames = cap.samples.len() / 2;
    let first = (0..frames).find(|&f| cap.samples[f * 2] != 0.0).unwrap() as u64;
    let last = (0..frames).rev().find(|&f| cap.samples[f * 2] != 0.0).unwrap() as u64;
    let audio = &cap.samples[first as usize * 2..=last as usize * 2 + 1];
    let longest = zero_run(audio, 0, u64::MAX / 4);
    let (want, _) = reference(&server, &["a44", "b48", "c44"], 0);
    eprintln!(
        "realtime chain: {} frames of audio between first and last sample (reference {}), delivered {}, \
         longest exact-zero run {longest}, underruns {:?}; state followed the first switch {:.1} ms late",
        audio.len() / 2,
        want.len() / 2,
        cap.delivered,
        cap.underruns,
        at_change.position * 1000.0
    );
    assert_eq!(cap.delivered, want.len() as u64 / 2);
    assert!(longest <= 1, "silence of {longest} frames");
    assert_eq!(cap.underruns, []);
}
