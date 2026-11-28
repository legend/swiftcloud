//! Download commands. Both use a scratch downloads folder and an in-memory index,
//! never the app's database or downloads folder (AGENTS.md: a scratch folder against
//! the real index would mark the user's downloads missing).
//!
//!   offline-fixture [--chaos] [--progressive]   offline: fixture tracks downloaded
//!       through the real manager (optionally behind a flaky proxy, links expired
//!       mid-download, a restart halfway), each file checked against the Mac app's
//!       layout, decoded back and compared with the stream, then played gaplessly
//!       with the network gone
//!   offline [id] [--progressive] [--keep DIR]   live: download one track (default:
//!       the first liked one), check and decode the file; removed unless --keep

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use swiftcloud_core::api::ApiClient;
use swiftcloud_core::fixture::{decode_stereo, generate, FixtureCodec, FixtureServer, FixtureSpec};
use swiftcloud_core::fixture_chaos::{ChaosProxy, ChaosRules};
use swiftcloud_core::local::LocalPackets;
use swiftcloud_core::model::Track;
use swiftcloud_core::offline::{
    Container, MemoryOfflineStore, OfflineConfig, OfflineEvent, OfflineHooks, OfflineManager, OfflineState,
};
use swiftcloud_core::player::{Output, Player, PlayerEvent};
use swiftcloud_core::source::HlsSource;
use swiftcloud_core::stream::{Signer, StreamResolver};

fn check(ok: bool, what: &str, failures: &mut u32) {
    println!("  [{}] {what}", if ok { "ok" } else { "FAIL" });
    if !ok {
        *failures += 1;
    }
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ubc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn manager(
    root: &Path,
    store: &Arc<MemoryOfflineStore>,
    resolver: Arc<StreamResolver>,
    config: OfflineConfig,
    hooks: OfflineHooks,
) -> (OfflineManager, Receiver<OfflineEvent>) {
    let m = OfflineManager::new(root.to_path_buf(), store.clone(), resolver, config, hooks);
    let (tx, rx) = channel();
    m.set_event_handler(move |e| {
        let _ = tx.send(e);
    });
    (m, rx)
}

/// Prints events until every id is ready or failed; returns the Downloaded ones as
/// (id, resumed_from, resigned).
fn wait_done(
    rx: &Receiver<OfflineEvent>,
    ids: &[i64],
    until: Option<(i64, f64)>,
) -> Result<Vec<(i64, u64, u32)>, String> {
    let mut left: Vec<i64> = ids.to_vec();
    let mut done = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(300);
    while !left.is_empty() {
        let e = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| "timed out waiting for downloads".to_string())?;
        match e {
            OfflineEvent::Status(s) => {
                if let Some((id, fraction)) = until {
                    if s.track_id == id && s.state == OfflineState::Downloading && s.progress >= fraction {
                        return Ok(done);
                    }
                }
                match s.state {
                    OfflineState::Ready => left.retain(|&i| i != s.track_id),
                    OfflineState::Failed => {
                        return Err(format!("{} failed: {}", s.track_id, s.message.unwrap_or_default()))
                    }
                    OfflineState::Queued if s.message.is_some() => {
                        println!("    {}: {}", s.track_id, s.message.unwrap_or_default())
                    }
                    _ => {}
                }
            }
            OfflineEvent::Downloaded { track_id, bytes, resumed_from, resigned, .. } => {
                println!("    {track_id}: {bytes} bytes (resumed from {resumed_from}, re-signed {resigned}×)");
                done.push((track_id, resumed_from, resigned));
            }
            _ => {}
        }
    }
    Ok(done)
}

/// What the Mac app writes for a fixture: init + segments in order (or the file).
fn mac_bytes(spec: &FixtureSpec) -> Result<Vec<u8>, String> {
    let dir = generate(spec).map_err(|e| e.to_string())?;
    if spec.codec == FixtureCodec::Mp3Progressive {
        return std::fs::read(dir.join("audio.mp3")).map_err(|e| e.to_string());
    }
    let playlist = std::fs::read_to_string(dir.join("playlist.m3u8")).map_err(|e| e.to_string())?;
    let (mut init, mut body) = (Vec::new(), Vec::new());
    for line in playlist.lines().map(str::trim) {
        if let Some(uri) = line.strip_prefix("#EXT-X-MAP:").and_then(|r| r.split('"').nth(1)) {
            init = std::fs::read(dir.join(uri)).map_err(|e| e.to_string())?;
        } else if !line.is_empty() && !line.starts_with('#') {
            body.extend(std::fs::read(dir.join(line)).map_err(|e| e.to_string())?);
        }
    }
    init.extend(body);
    Ok(init)
}

fn decode_file(path: &Path) -> Result<(u32, Vec<f32>), String> {
    let mut s = HlsSource::open_local(path).map_err(|e| e.to_string())?;
    let rate = s.info().sample_rate;
    let mut out = Vec::new();
    while let Some(b) = s.next_block().map_err(|e| e.to_string())? {
        match b.channels {
            1 => out.extend(b.samples.iter().flat_map(|&x| [x, x])),
            n => out.extend(b.samples.chunks_exact(n).flat_map(|f| [f[0], f[1]])),
        }
    }
    Ok((rate, out))
}

/// `codec_name sample_rate channels duration` from ffprobe, if it's installed.
fn ffprobe(path: &Path) -> Option<String> {
    let out = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=codec_name,sample_rate,channels:format=format_name,duration"])
        .args(["-of", "compact=p=0:nk=1"])
        .arg(path)
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).split_whitespace().collect::<Vec<_>>().join(" "))
}

fn offline_resolver() -> Arc<StreamResolver> {
    let signer: Signer = Arc::new(|_, _| Err(swiftcloud_core::Error::Transport("offline".into())));
    Arc::new(StreamResolver::with_signer(Arc::new(ApiClient::new(None)), signer))
}

pub fn fixture(chaos: bool, progressive: bool) -> Result<(), String> {
    let t = Instant::now();
    let server = FixtureServer::start(vec![
        FixtureSpec::aac("aac44", 44_100, 2, 441.0, 131_072).segments(0.5),
        FixtureSpec::aac("aac48", 48_000, 2, 480.0, 98_304).segments(0.25),
        FixtureSpec::mp3_hls("mp3hls48", 48_000, 2, 600.0, 72_000).segments(0.5),
        FixtureSpec::mp3_progressive("mp3prog", 44_100, 2, 441.0, 88_200),
        FixtureSpec::aac("long", 48_000, 2, 600.0, 294_912).segments(0.25),
    ])
    .map_err(|e| e.to_string())?;
    println!("fixtures ready in {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    let proxy = ChaosProxy::start().map_err(|e| e.to_string())?;
    if chaos {
        proxy.set_rules(ChaosRules { fail_every: 5, truncate_every: 7, ..ChaosRules::default() });
        println!("chaos: every 5th request 503, every 7th cut short");
    }
    let resolver = proxy.resolver(&server);
    let root = scratch("offline-fixture");
    let store = Arc::new(MemoryOfflineStore::new());
    let container = if progressive { Container::Progressive } else { Container::Fragmented };
    let config = OfflineConfig {
        inter_track_delay: Duration::ZERO,
        retry_base: Duration::from_millis(100),
        container,
        ..OfflineConfig::default()
    };
    let mut failures = 0;
    println!("downloads folder {} ({container:?})", root.display());

    let names = ["aac44", "aac48", "mp3hls48", "mp3prog"];
    let tracks: Vec<Track> = names.iter().map(|n| server.track(n)).collect();
    let ids: Vec<i64> = tracks.iter().map(|t| t.id).collect();
    {
        let (m, rx) = manager(&root, &store, resolver.clone(), config.clone(), OfflineHooks::default());
        m.download_all(&tracks);
        wait_done(&rx, &ids, None)?;
        for (name, track) in names.iter().zip(&tracks) {
            let spec = server.spec(name);
            let file = m.local_file(track.id).ok_or("no file")?;
            println!("  {name}: {}", file.strip_prefix(&root).unwrap_or(&file).display());
            let bytes = std::fs::read(&file).map_err(|e| e.to_string())?;
            let fragmented = !progressive || spec.codec != FixtureCodec::AacHls;
            if fragmented {
                check(bytes == mac_bytes(spec)?, "the Mac app's bytes (init + segments / file as is)", &mut failures);
            }
            let layout = LocalPackets::open(&file).map_err(|e| e.to_string())?.layout;
            let (rate, pcm) = decode_file(&file)?;
            let (_, streamed) = decode_stereo(&server.resolver(), track).map_err(|e| e.to_string())?;
            check(
                pcm == streamed,
                &format!("{layout:?}: {} frames at {rate} Hz, == the stream", pcm.len() / 2),
                &mut failures,
            );
            if let Some(probe) = ffprobe(&file) {
                println!("      ffprobe: {probe}");
            }
        }

        // Links revoked mid-download: re-signed, continued.
        server.set_latency(Duration::from_millis(20));
        let long = server.track("long");
        m.download(&long);
        wait_done(&rx, &[long.id], Some((long.id, 0.2)))?;
        server.expire(long.id);
        let done = wait_done(&rx, &[long.id], None)?;
        check(done.iter().any(|d| d.2 >= 1), "expired links re-signed mid-download", &mut failures);
        check(
            !std::fs::read(m.local_file(long.id).ok_or("no file")?).map_err(|e| e.to_string())?.is_empty(),
            "long track complete",
            &mut failures,
        );
        m.remove(long.id, true);

        // Restart halfway: the next manager continues from the checkpoint.
        m.download(&long);
        wait_done(&rx, &[long.id], Some((long.id, 0.3)))?;
    }
    let lookup = server.track("long");
    let hooks = OfflineHooks {
        track_lookup: Some(Arc::new(move |id| (id == lookup.id).then(|| lookup.clone()))),
        ..OfflineHooks::default()
    };
    let (m, rx) = manager(&root, &store, resolver, config, hooks);
    let done = wait_done(&rx, &[server.track("long").id], None)?;
    check(done.iter().any(|d| d.1 > 0), "restart resumed from the checkpoint", &mut failures);
    if !progressive {
        let bytes =
            std::fs::read(m.local_file(server.track("long").id).ok_or("no file")?).map_err(|e| e.to_string())?;
        check(bytes == mac_bytes(server.spec("long"))?, "resumed file == the Mac app's bytes", &mut failures);
    }
    if chaos {
        println!("  proxy: {:?}", proxy.stats());
    }

    // Network gone: the player plays two downloads back to back, gaplessly.
    let (a, b) = (server.track("aac48"), server.track("mp3hls48"));
    let expected: u64 = [&a, &b]
        .iter()
        .map(|t| decode_file(&m.local_file(t.id).unwrap()).map(|(_, p)| p.len() as u64 / 2))
        .sum::<Result<u64, String>>()?;
    drop(server);
    let offline = offline_resolver();
    m.attach(&offline);
    let p = Player::new(offline, Output::Null { sample_rate: 48_000, realtime: false }).map_err(|e| e.to_string())?;
    let (tx, prx) = channel();
    p.set_event_handler(move |e| {
        let _ = tx.send(e);
    });
    let next = |want: &dyn Fn(&PlayerEvent) -> bool| -> Result<PlayerEvent, String> {
        loop {
            match prx.recv_timeout(Duration::from_secs(30)) {
                Ok(PlayerEvent::Error { message, .. }) => return Err(message),
                Ok(e) if want(&e) => return Ok(e),
                Ok(_) => {}
                Err(_) => return Err("timed out waiting for the player".into()),
            }
        }
    };
    p.load(a, false);
    next(&|e| matches!(e, PlayerEvent::Ready { .. }))?;
    p.set_next(Some(b));
    next(&|e| matches!(e, PlayerEvent::NextReady { .. }))?;
    p.start_capture();
    p.play();
    let changed = next(&|e| matches!(e, PlayerEvent::TrackChanged { .. }))?;
    next(&|e| matches!(e, PlayerEvent::Ended { .. }))?;
    let cap = p.take_capture().unwrap_or_default();
    check(
        matches!(changed, PlayerEvent::TrackChanged { gapless: true, .. }),
        "downloads play gaplessly offline",
        &mut failures,
    );
    check(cap.delivered == expected, &format!("{} frames delivered of {expected}", cap.delivered), &mut failures);
    drop(m);
    let _ = std::fs::remove_dir_all(&root);
    println!("{}", if failures == 0 { "PASS" } else { "FAIL" });
    if failures > 0 {
        return Err(format!("{failures} failure(s)"));
    }
    Ok(())
}

/// Live: downloads one track into a scratch folder and checks the file.
pub fn live(client: Arc<ApiClient>, id: Option<i64>, progressive: bool, keep: Option<PathBuf>) -> Result<(), String> {
    let id = match id {
        Some(id) => id,
        None => {
            let likes = client.get("me/track_likes/ids", &[("limit", "5")]).map_err(|e| e.to_string())?;
            likes["collection"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .ok_or("no liked track (pass an id)")?
        }
    };
    let track = client.track(id).map_err(|e| e.to_string())?;
    println!("downloading {} ({:.1} s)", track.title, track.duration_ms as f64 / 1000.0);
    let resolver = Arc::new(StreamResolver::new(client));
    let root = keep.clone().unwrap_or_else(|| scratch("offline-live"));
    let store = Arc::new(MemoryOfflineStore::new());
    let container = if progressive { Container::Progressive } else { Container::Fragmented };
    let config = OfflineConfig { container, ..OfflineConfig::default() };
    let known = track.clone();
    let hooks = OfflineHooks {
        track_lookup: Some(Arc::new(move |i| (i == known.id).then(|| known.clone()))),
        ..OfflineHooks::default()
    };
    let (m, rx) = manager(&root, &store, resolver, config, hooks);
    m.download(&track);
    wait_done(&rx, &[id], None)?;
    let file = m.local_file(id).ok_or("no file")?;
    let mut failures = 0;
    let bytes = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
    println!("ready: {} KB → {}", bytes / 1024, file.display());
    let packets = LocalPackets::open(&file).map_err(|e| e.to_string())?;
    println!(
        "  {:?}, {:?}, {} Hz, {} ch, {} packets",
        packets.layout,
        packets.codec,
        packets.sample_rate,
        packets.channels,
        packets.packet_count()
    );
    let expected = track.stream_duration_ms as f64 / 1000.0;
    check(
        (packets.duration() - expected).abs() < 3.0,
        &format!("duration {:.1} s vs {expected:.1} s", packets.duration()),
        &mut failures,
    );
    let started = Instant::now();
    let mut source = HlsSource::open_local(&file).map_err(|e| e.to_string())?;
    let mut frames = 0u64;
    while let Some(b) = source.next_block().map_err(|e| e.to_string())? {
        frames += b.frames() as u64;
    }
    check(
        source.decode_errors == 0,
        &format!(
            "decoded {frames} frames in {:.2} s, {} decode errors",
            started.elapsed().as_secs_f64(),
            source.decode_errors
        ),
        &mut failures,
    );
    if let Some(probe) = ffprobe(&file) {
        println!("  ffprobe: {probe}");
    }
    if keep.is_none() {
        m.remove(id, true);
        drop(m);
        let _ = std::fs::remove_dir_all(&root);
    } else {
        println!("kept in {}", root.display());
    }
    if failures > 0 {
        return Err(format!("{failures} failure(s)"));
    }
    Ok(())
}
