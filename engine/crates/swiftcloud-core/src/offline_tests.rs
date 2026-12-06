//! Downloads end to end against the offline fixtures: the files (byte for byte what
//! the Mac app writes, checked with ffprobe/ffmpeg and decoded back), resilience
//! through a flaky proxy, restart/resume, the queue, protected ids, the startup
//! check, and playing downloads with the network gone.

use std::collections::HashMap;
use std::process::Command;
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::{channel, Receiver};

use super::*;
use crate::api::ApiClient;
use crate::fixture::tests::server;
use crate::fixture::{decode_stereo, generate, FixtureCodec, FixtureSpec};
use crate::fixture_chaos::{ChaosProxy, ChaosRules};
use crate::local::{LocalLayout, LocalPackets};
use crate::player::{Output, Player, PlayerEvent};
use crate::source::HlsSource;
use crate::stream::Signer;
use crate::test_stores::offline_store;

const WAIT: Duration = Duration::from_secs(90);

fn scratch(name: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let d = std::env::temp_dir().join("swiftcloud-offline-tests").join(format!(
        "{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn fast() -> OfflineConfig {
    OfflineConfig {
        inter_track_delay: Duration::ZERO,
        retry_base: Duration::from_millis(50),
        folder_debounce: Duration::from_millis(50),
        ..OfflineConfig::default()
    }
}

fn manager(
    root: &Path,
    store: &Arc<dyn OfflineStore>,
    resolver: Arc<StreamResolver>,
    config: OfflineConfig,
) -> (OfflineManager, Receiver<OfflineEvent>) {
    manager_with(root, store, resolver, config, OfflineHooks::default())
}

fn manager_with(
    root: &Path,
    store: &Arc<dyn OfflineStore>,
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

/// Events until every id in `ids` is ready (panics on a failure or timeout).
fn wait_ready(rx: &Receiver<OfflineEvent>, ids: &[i64]) -> Vec<OfflineEvent> {
    let mut left: HashSet<i64> = ids.iter().copied().collect();
    let mut out = Vec::new();
    let deadline = Instant::now() + WAIT;
    while !left.is_empty() {
        let e = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|_| panic!("timed out waiting for {left:?}; events {out:?}"));
        if let OfflineEvent::Status(s) = &e {
            assert_ne!(s.state, OfflineState::Failed, "{} failed: {:?}", s.track_id, s.message);
            if s.state == OfflineState::Ready {
                left.remove(&s.track_id);
            }
        }
        out.push(e);
    }
    out
}

/// Waits for the first event matching `f`.
fn wait_for(rx: &Receiver<OfflineEvent>, f: impl Fn(&OfflineEvent) -> bool) -> OfflineEvent {
    let deadline = Instant::now() + WAIT;
    loop {
        let e = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("timed out");
        if f(&e) {
            return e;
        }
    }
}

fn downloading_past(id: i64, fraction: f64) -> impl Fn(&OfflineEvent) -> bool {
    move |e| matches!(e, OfflineEvent::Status(s) if s.track_id == id && s.state == OfflineState::Downloading && s.progress >= fraction)
}

fn downloaded(events: &[OfflineEvent], id: i64) -> (PathBuf, u64, u32) {
    events
        .iter()
        .find_map(|e| match e {
            OfflineEvent::Downloaded { track_id, file, resumed_from, resigned, .. } if *track_id == id => {
                Some((file.clone(), *resumed_from, *resigned))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no Downloaded event for {id}"))
}

/// The Mac app's download of a fixture (`OfflineFetch`): the init section and every
/// segment, in playlist order; a progressive file as it is.
fn swift_download_bytes(spec: &FixtureSpec) -> Vec<u8> {
    let dir = generate(spec).unwrap();
    if spec.codec == FixtureCodec::Mp3Progressive {
        return std::fs::read(dir.join("audio.mp3")).unwrap();
    }
    let playlist = std::fs::read_to_string(dir.join("playlist.m3u8")).unwrap();
    let mut out = Vec::new();
    for line in playlist.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let uri = rest.split('"').nth(1).unwrap();
            let mut init = std::fs::read(dir.join(uri)).unwrap();
            init.extend_from_slice(&out);
            out = init;
        } else if !line.is_empty() && !line.starts_with('#') {
            out.extend_from_slice(&std::fs::read(dir.join(line)).unwrap());
        }
    }
    out
}

fn stereo(block: &crate::source::PcmBlock, out: &mut Vec<f32>) {
    match block.channels {
        1 => out.extend(block.samples.iter().flat_map(|&s| [s, s])),
        n => out.extend(block.samples.chunks_exact(n).flat_map(|f| [f[0], f[1]])),
    }
}

fn decode_local(path: &Path) -> (u32, Vec<f32>) {
    let mut source = HlsSource::open_local(path).unwrap();
    let rate = source.info().sample_rate;
    let mut out = Vec::new();
    while let Some(b) = source.next_block().unwrap() {
        stereo(&b, &mut out);
    }
    (rate, out)
}

fn tools_available() -> bool {
    let ok = |tool: &str| Command::new(tool).arg("-version").output().is_ok_and(|o| o.status.success());
    ok("ffprobe") && ok("ffmpeg")
}

fn ffprobe(path: &Path) -> serde_json::Value {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams"])
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success(), "ffprobe {}: {}", path.display(), String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

/// ffmpeg's decode (f32 at the file's rate, mono doubled like ours: ffmpeg's own
/// upmix is 3 dB down): an independent reader and decoder.
fn ffmpeg_decode(path: &Path, channels: u16) -> Vec<f32> {
    let out = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(path).args(["-f", "f32le", "-"]).output().unwrap();
    assert!(out.status.success(), "ffmpeg: {}", String::from_utf8_lossy(&out.stderr));
    let samples = out.stdout.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if channels == 1 {
        samples.flat_map(|s| [s, s]).collect()
    } else {
        samples.collect()
    }
}

/// SNR in dB of `b` against `a` (both stereo interleaved, sample aligned).
fn snr(a: &[f32], b: &[f32]) -> f64 {
    let n = a.len().min(b.len());
    let signal: f64 = a[..n].iter().map(|&x| f64::from(x).powi(2)).sum();
    let noise: f64 = a[..n].iter().zip(&b[..n]).map(|(&x, &y)| f64::from(x - y).powi(2)).sum();
    10.0 * (signal / noise.max(1e-30)).log10()
}

fn specs() -> Vec<FixtureSpec> {
    vec![
        FixtureSpec::aac("aac", 44_100, 2, 441.0, 131_072).segments(0.5),
        FixtureSpec::mp3_hls("mp3hls", 48_000, 2, 480.0, 96_000).segments(0.5),
        FixtureSpec::mp3_progressive("mp3prog", 44_100, 2, 441.0, 88_200),
        FixtureSpec::aac("long", 48_000, 2, 600.0, 294_912).segments(0.25),
        FixtureSpec::aac("mono", 48_000, 1, 300.0, 49_152).segments(0.25),
    ]
}

#[test]
fn downloads_are_the_mac_apps_files_and_decode_like_the_stream() {
    let Some(server) = server(specs()) else { return };
    let tools = tools_available();
    let (root, store) = (scratch("files"), offline_store());
    let (m, rx) = manager(&root, &store, server.resolver(), fast());
    let names = ["aac", "mp3hls", "mp3prog", "mono"];
    let tracks: Vec<Track> = names.iter().map(|n| server.track(n)).collect();
    m.download_all(&tracks);
    let events = wait_ready(&rx, &tracks.iter().map(|t| t.id).collect::<Vec<_>>());
    for (name, track) in names.iter().zip(&tracks) {
        let spec = server.spec(name).clone();
        let ext = if spec.codec == FixtureCodec::AacHls { "m4a" } else { "mp3" };
        let file = root.join(FILES).join(track.id.to_string()).join(format!("audio.{ext}"));
        assert_eq!(downloaded(&events, track.id).0, file);
        assert_eq!(m.local_file(track.id), Some(file.clone()));
        let bytes = std::fs::read(&file).unwrap();
        assert!(bytes == swift_download_bytes(&spec), "{name}: not the Mac app's bytes");
        assert_eq!(store.get(track.id).unwrap().bytes, bytes.len() as i64);
        assert!(!file.with_extension(format!("{ext}.part")).exists());

        // Decoded from disk == decoded from the stream, sample for sample.
        let (rate, local) = decode_local(&file);
        let (info, streamed) = decode_stereo(&server.resolver(), track).unwrap();
        assert_eq!(rate, info.sample_rate);
        assert!(local == streamed, "{name}: {} vs {} samples", local.len(), streamed.len());
        if spec.codec == FixtureCodec::AacHls {
            assert_eq!(local.len() as u64 / 2, spec.frames, "{name}: priming dropped, no tail");
        }
        eprintln!("{name}: {} bytes, {} frames, == stream", bytes.len(), local.len() / 2);

        if tools {
            let probe = ffprobe(&file);
            let stream = &probe["streams"][0];
            let codec = if ext == "m4a" { "aac" } else { "mp3" };
            assert_eq!(stream["codec_name"], codec, "{name}");
            assert_eq!(stream["sample_rate"].as_str().unwrap(), spec.sample_rate.to_string(), "{name}");
            assert_eq!(stream["channels"].as_u64(), Some(u64::from(spec.channels)), "{name}");
            let format = probe["format"]["format_name"].as_str().unwrap();
            assert!(format.contains(if ext == "m4a" { "mp4" } else { "mp3" }), "{name}: {format}");
            let duration: f64 = probe["format"]["duration"].as_str().unwrap().parse().unwrap();
            assert!((duration - spec.seconds()).abs() < 0.1, "{name}: ffprobe {duration} s, spec {}", spec.seconds());
            let theirs = ffmpeg_decode(&file, spec.channels);
            let snr = if spec.codec == FixtureCodec::Mp3Hls {
                // ffmpeg drops one frame at each ID3 tag after the first (the HLS
                // timestamp tags between segments): compare up to the second segment.
                let tags = std::fs::read_to_string(generate(&spec).unwrap().join("playlist.m3u8"))
                    .unwrap()
                    .lines()
                    .filter(|l| l.starts_with("#EXTINF"))
                    .count();
                assert_eq!(local.len() - theirs.len(), (tags - 1) * 1152 * 2, "{name}");
                let first = (spec.segment_seconds * f64::from(spec.sample_rate)) as usize;
                snr(&local[..first * 2], &theirs[..first * 2])
            } else {
                // Same length: ffmpeg drops the same priming (edit list) and no more.
                assert_eq!(local.len(), theirs.len(), "{name}");
                snr(&local, &theirs)
            };
            eprintln!(
                "  ffprobe {format}/{codec} {duration:.3} s; ffmpeg decodes {} frames, SNR {snr:.1} dB against ours",
                theirs.len() / 2
            );
            assert!(snr > 40.0, "{name}: ffmpeg's decode differs ({snr:.1} dB)");
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn progressive_container_remuxes_like_the_mac_stream_cache() {
    let Some(server) = server(specs()) else { return };
    let (root, store) = (scratch("progressive"), offline_store());
    let config = OfflineConfig { container: Container::Progressive, ..fast() };
    let (m, rx) = manager(&root, &store, server.resolver(), config);
    let track = server.track("aac");
    m.download(&track);
    let events = wait_ready(&rx, &[track.id]);
    let file = downloaded(&events, track.id).0;
    let packets = LocalPackets::open(&file).unwrap();
    assert_eq!(packets.layout, LocalLayout::ProgressiveMp4);
    let mut f = std::fs::File::open(&file).unwrap();
    let kinds: Vec<[u8; 4]> = crate::remux::top_level_boxes(&mut f).unwrap().iter().map(|b| b.kind).collect();
    assert_eq!(kinds, [*b"ftyp", *b"moov", *b"mdat"]);
    // Same audio bytes as the fragmented download, in one mdat.
    let fragmented = swift_download_bytes(server.spec("aac"));
    let tmp = scratch("frag").join("audio.m4a");
    std::fs::write(&tmp, &fragmented).unwrap();
    let (_, frag_pcm) = decode_local(&tmp);
    let (_, prog_pcm) = decode_local(&file);
    assert!(frag_pcm == prog_pcm);
    assert_eq!(prog_pcm.len() / 2, 131_072);
    if tools_available() {
        let probe = ffprobe(&file);
        assert_eq!(probe["streams"][0]["codec_name"], "aac");
        let theirs = ffmpeg_decode(&file, 2);
        let snr = snr(&prog_pcm, &theirs);
        eprintln!("progressive: ffmpeg decodes {} frames, SNR {snr:.1} dB against ours", theirs.len() / 2);
        assert!(theirs.len() == prog_pcm.len() && snr > 40.0);
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn local_files_seek_sample_accurately() {
    let Some(server) = server(specs()) else { return };
    let (root, store) = (scratch("seek"), offline_store());
    let (m, rx) = manager(&root, &store, server.resolver(), fast());
    let names = ["aac", "mp3hls", "mp3prog"];
    let tracks: Vec<Track> = names.iter().map(|n| server.track(n)).collect();
    m.download_all(&tracks);
    wait_ready(&rx, &tracks.iter().map(|t| t.id).collect::<Vec<_>>());
    let remuxed = scratch("seek-remux").join("audio.m4a");
    let aac = m.local_file(tracks[0].id).unwrap();
    crate::remux::defragment_file(&aac, &remuxed).unwrap();
    let mut files: Vec<PathBuf> = tracks.iter().map(|t| m.local_file(t.id).unwrap()).collect();
    files.push(remuxed);
    for file in files {
        let (rate, linear) = decode_local(&file);
        for seconds in [0.0, 0.5, 1.234, 1.9] {
            let mut source = HlsSource::open_local(&file).unwrap();
            let landed = source.seek(seconds).unwrap();
            let frame = (landed * f64::from(rate)).round() as usize;
            let mut rest = Vec::new();
            let first = source.next_block().unwrap().unwrap();
            assert_eq!(first.start as usize, frame);
            stereo(&first, &mut rest);
            while let Some(b) = source.next_block().unwrap() {
                stereo(&b, &mut rest);
            }
            assert!(rest == linear[frame * 2..], "{} @ {seconds}: seeked decode differs", file.display());
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn downloads_survive_a_flaky_network_and_expired_links() {
    let mut specs = specs();
    specs.push(FixtureSpec::aac("outage", 48_000, 2, 800.0, 294_912).segments(0.25));
    let Some(server) = server(specs) else { return };
    let proxy = ChaosProxy::start().unwrap();
    let (root, store) = (scratch("chaos"), offline_store());
    let (m, rx) = manager(&root, &store, proxy.resolver(&server), fast());

    // Every 5th request a 503, every 7th cut short: hls::fetch's own retries absorb them.
    proxy.set_rules(ChaosRules { fail_every: 5, truncate_every: 7, ..ChaosRules::default() });
    let tracks: Vec<Track> = ["aac", "mp3hls", "mp3prog"].iter().map(|n| server.track(n)).collect();
    m.download_all(&tracks);
    wait_ready(&rx, &tracks.iter().map(|t| t.id).collect::<Vec<_>>());
    for (t, name) in tracks.iter().zip(["aac", "mp3hls", "mp3prog"]) {
        assert!(std::fs::read(m.local_file(t.id).unwrap()).unwrap() == swift_download_bytes(server.spec(name)));
    }
    let stats = proxy.stats();
    eprintln!("flaky: {stats:?}");
    assert!(stats.failed > 0 && stats.truncated > 0);
    proxy.set_rules(ChaosRules::default());

    // Links revoked mid-download (an expired CloudFront policy): re-signed, continued.
    server.set_latency(Duration::from_millis(25));
    let long = server.track("long");
    m.download(&long);
    wait_for(&rx, downloading_past(long.id, 0.2));
    server.expire(long.id);
    let events = wait_ready(&rx, &[long.id]);
    let (file, resumed_from, resigned) = downloaded(&events, long.id);
    eprintln!("expired mid-download: re-signed {resigned}×, fixture {:?}", server.stats().expired);
    assert!(resigned >= 1 && server.stats().expired >= 1 && resumed_from == 0);
    assert!(std::fs::read(&file).unwrap() == swift_download_bytes(server.spec("long")));

    // An outage longer than a request's retries: the manager backs off, requeues and
    // continues from the checkpoint.
    let mono = server.track("outage");
    m.download(&mono);
    wait_for(&rx, downloading_past(mono.id, 0.2));
    proxy.outage(3, 503);
    let events = wait_ready(&rx, &[mono.id]);
    let retry = events.iter().find_map(|e| match e {
        OfflineEvent::Status(s) if s.track_id == mono.id && s.state == OfflineState::Queued => s.message.clone(),
        _ => None,
    });
    let (file, resumed_from, _) = downloaded(&events, mono.id);
    eprintln!("outage: {retry:?}, resumed from byte {resumed_from}");
    assert!(retry.is_some_and(|m| m.starts_with("SoundCloud had a hiccup. Retrying in")));
    assert!(resumed_from > 0);
    assert!(std::fs::read(&file).unwrap() == swift_download_bytes(server.spec("outage")));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn restart_resumes_from_the_checkpoint() {
    let Some(server) = server(specs()) else { return };
    let (root, store) = (scratch("restart"), offline_store());
    server.set_latency(Duration::from_millis(25));
    let long = server.track("long");
    let lookup_track = long.clone();
    {
        let (m, rx) = manager(&root, &store, server.resolver(), fast());
        m.download(&long);
        wait_for(&rx, downloading_past(long.id, 0.3));
        // Quit mid-download (drop stops and joins the worker).
    }
    let row = store.get(long.id).unwrap();
    assert_eq!(row.state, OfflineState::Downloading);
    let part = root.join(FILES).join(long.id.to_string()).join("audio.m4a.part");
    let on_disk = std::fs::metadata(&part).unwrap().len();
    assert!(on_disk > 0);

    // The restored row has no track details in memory: the host's lookup has them.
    let hooks = OfflineHooks {
        track_lookup: Some(Arc::new(move |id| (id == lookup_track.id).then(|| lookup_track.clone()))),
        ..OfflineHooks::default()
    };
    let (_m, rx) = manager_with(&root, &store, server.resolver(), fast(), hooks);
    let events = wait_ready(&rx, &[long.id]);
    let (file, resumed_from, _) = downloaded(&events, long.id);
    eprintln!("restart: {on_disk} bytes on disk, resumed from {resumed_from}");
    assert!(resumed_from > 0 && resumed_from <= on_disk);
    assert!(std::fs::read(&file).unwrap() == swift_download_bytes(server.spec("long")));
    assert!(!part.exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn queue_respects_the_limit_and_throttles_progress() {
    let names: Vec<String> = (0..6).map(|i| format!("q{i}")).collect();
    let mut specs: Vec<FixtureSpec> =
        names.iter().map(|n| FixtureSpec::aac(n, 44_100, 2, 441.0, 22_528).segments(0.1)).collect();
    specs.push(FixtureSpec::aac("long", 48_000, 2, 600.0, 294_912).segments(0.25));
    let Some(server) = server(specs) else { return };
    server.set_latency(Duration::from_millis(15));
    // Counts store writes: the in-memory store only.
    let (root, memory) = (scratch("queue"), Arc::new(MemoryOfflineStore::new()));
    let store: Arc<dyn OfflineStore> = memory.clone();
    let config = OfflineConfig { max_concurrent: 2, ..fast() };
    let (m, rx) = manager(&root, &store, server.resolver(), config);
    let tracks: Vec<Track> = names.iter().map(|n| server.track(n)).collect();
    m.download_all(&tracks);
    let events = wait_ready(&rx, &tracks.iter().map(|t| t.id).collect::<Vec<_>>());
    let mut states: HashMap<i64, OfflineState> = HashMap::new();
    let mut most = 0;
    for e in &events {
        if let OfflineEvent::Status(s) = e {
            states.insert(s.track_id, s.state);
            most = most.max(states.values().filter(|&&st| st == OfflineState::Downloading).count());
        }
    }
    eprintln!("queue: at most {most} downloading at once");
    assert_eq!(most, 2);

    // ~1 s of segments: progress events at most every 250 ms, store writes ≤ 1/s.
    let long = server.track("long");
    let writes = memory.writes();
    let started = Instant::now();
    m.download(&long);
    let events = wait_ready(&rx, &[long.id]);
    let took = started.elapsed().as_secs_f64();
    let progress =
        events.iter().filter(|e| matches!(e, OfflineEvent::Status(s) if s.state == OfflineState::Downloading)).count();
    let writes = memory.writes() - writes;
    eprintln!("throttle: {progress} progress events, {writes} store writes over {took:.2} s (26 segments)");
    assert!(progress as f64 <= took / 0.25 + 3.0, "{progress} events");
    assert!(writes as f64 <= took + 4.0, "{writes} writes");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pause_resume_and_remove() {
    let mut specs = specs();
    specs.push(FixtureSpec::aac("long2", 48_000, 2, 700.0, 294_912).segments(0.25));
    let Some(server) = server(specs) else { return };
    server.set_latency(Duration::from_millis(25));
    let (root, store) = (scratch("pause"), offline_store());
    let (m, rx) = manager(&root, &store, server.resolver(), fast());
    let long = server.track("long");
    m.download(&long);
    wait_for(&rx, downloading_past(long.id, 0.2));
    m.pause(long.id);
    wait_for(&rx, |e| matches!(e, OfflineEvent::Status(s) if s.state == OfflineState::Paused));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(store.get(long.id).unwrap().state, OfflineState::Paused);
    assert_eq!(m.status(long.id).unwrap().state, OfflineState::Paused);
    // Downloading a paused track resumes it.
    m.download(&long);
    let events = wait_ready(&rx, &[long.id]);
    let (file, resumed_from, _) = downloaded(&events, long.id);
    eprintln!("pause: resumed from byte {resumed_from}");
    assert!(resumed_from > 0);
    assert!(std::fs::read(&file).unwrap() == swift_download_bytes(server.spec("long")));

    // Removing a running download stops it and deletes its folder and row.
    let other = server.track("long2");
    m.download(&other);
    wait_for(&rx, downloading_past(other.id, 0.2));
    assert!(m.remove(other.id, false));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!root.join(FILES).join(other.id.to_string()).exists());
    assert!(store.get(other.id).is_none() && m.status(other.id).is_none());
    // Downloading it again starts from zero.
    m.download(&other);
    let events = wait_ready(&rx, &[other.id]);
    assert_eq!(downloaded(&events, other.id).1, 0);
    // cancel_all leaves finished downloads alone.
    m.cancel_all();
    assert!(m.is_ready(long.id) && m.is_ready(other.id));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn protected_downloads_survive_bulk_actions() {
    let Some(server) = server(specs()) else { return };
    let (root, store) = (scratch("protected"), offline_store());
    let (m, rx) = manager(&root, &store, server.resolver(), fast());
    let (a, b) = (server.track("aac"), server.track("mono"));
    m.download_all(&[a.clone(), b.clone()]);
    wait_ready(&rx, &[a.id, b.id]);
    let taken_down = a.id;
    m.set_protected_ids(Arc::new(move || HashSet::from([taken_down])));
    assert!(m.is_protected(a.id) && !m.is_protected(b.id));
    assert_eq!(m.evict_all(), 1);
    assert!(m.local_file(a.id).is_some_and(|f| f.exists()));
    assert!(m.local_file(b.id).is_none() && !root.join(FILES).join(b.id.to_string()).exists());
    assert!(!m.remove(a.id, false), "needs the user's confirmation");
    m.cancel_all();
    assert!(m.is_ready(a.id));
    // Downloading it again (e.g. a "retry" in the UI) never touches the file.
    let before = std::fs::read(m.local_file(a.id).unwrap()).unwrap();
    m.download(&a);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(std::fs::read(m.local_file(a.id).unwrap()).unwrap(), before);
    assert!(m.remove(a.id, true));
    assert!(!root.join(FILES).join(a.id.to_string()).exists());
    let _ = std::fs::remove_dir_all(&root);
}

fn ready_row(id: i64) -> OfflineRecord {
    OfflineRecord { track_id: id, bytes: 10, state: OfflineState::Ready, progress: 1.0, added_at: id, message: None }
}

fn offline_resolver() -> Arc<StreamResolver> {
    let signer: Signer = Arc::new(|_, _| Err(Error::Transport("offline".into())));
    Arc::new(StreamResolver::with_signer(Arc::new(ApiClient::new(None)), signer))
}

#[test]
fn startup_check_marks_missing_files_but_not_a_wrong_folder() {
    // Three finished downloads, one file gone: that one is marked, rows stay.
    let root = scratch("verify");
    for (id, name) in [(1, "audio.m4a"), (2, "audio.mp3")] {
        let dir = root.join(FILES).join(id.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    let store = offline_store();
    (1..=3).for_each(|id| store.insert(&ready_row(id)));
    let (m, _rx) = manager(&root, &store, offline_resolver(), fast());
    assert!(m.is_ready(1) && m.is_ready(2) && !m.is_ready(3));
    let failed = m.status(3).unwrap();
    assert_eq!(
        (failed.state, failed.message.as_deref()),
        (OfflineState::Failed, Some("Missing from the downloads folder"))
    );
    assert_eq!(store.get(3).unwrap().state, OfflineState::Failed);
    assert!(!m.folder_looks_wrong());
    assert_eq!(m.ready_track_ids(), vec![2, 1]);
    drop(m);

    // A scratch folder against the user's index (AGENTS.md): nothing is marked.
    for count in [2, 25] {
        let scratch_root = scratch("verify-scratch");
        let store = offline_store();
        (1..=count).for_each(|id| store.insert(&ready_row(id)));
        // (The event fires before a handler can be set: hosts read the flag.)
        let (m, rx) = manager(&scratch_root, &store, offline_resolver(), fast());
        assert!(m.folder_looks_wrong(), "{count}");
        assert!((1..=count).all(|id| m.is_ready(id) && store.get(id).unwrap().state == OfflineState::Ready));
        assert!(m.local_file(1).is_none(), "no file: the player streams instead");
        drop((m, rx));
    }

    // An unplugged drive: the folder isn't created, nothing is marked or started.
    let gone = scratch("verify-gone").join("Volume").join("Offline");
    let store = offline_store();
    store.insert(&ready_row(1));
    let (m, _rx) = manager(&gone, &store, offline_resolver(), fast());
    assert!(!gone.exists() && !m.is_root_available());
    assert!(m.is_ready(1) && !m.folder_looks_wrong());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn clear_failed_removes_only_failed_items() {
    // Track 3's file is gone (marked failed at startup), 4 is a taken-down track in the
    // same state, 1 and 2 are fine.
    let root = scratch("clear-failed");
    for (id, name) in [(1, "audio.m4a"), (2, "audio.mp3")] {
        let dir = root.join(FILES).join(id.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    let store = offline_store();
    (1..=4).for_each(|id| store.insert(&ready_row(id)));
    let (m, _rx) = manager(&root, &store, offline_resolver(), fast());
    m.set_protected_ids(Arc::new(|| HashSet::from([4])));
    assert_eq!(m.statuses().iter().filter(|s| s.state == OfflineState::Failed).count(), 2);
    assert_eq!(m.clear_failed(), 1);
    assert!(m.status(3).is_none() && store.get(3).is_none(), "the failed row is gone");
    assert!(m.status(4).is_some() && store.get(4).is_some(), "a taken-down track's row is never dropped");
    assert!(m.is_ready(1) && m.is_ready(2) && store.get(1).is_some());
    assert_eq!(m.clear_failed(), 0);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn drm_tracks_fail_cleanly_without_a_request() {
    let Some(server) = server(specs()) else { return };
    let (root, store) = (scratch("drm"), offline_store());
    let (m, rx) = manager(&root, &store, server.resolver(), fast());
    let mut track = server.track("aac");
    for t in &mut track.transcodings {
        t.encryption = Some("ctr-encrypted-hls".into());
    }
    let before = server.stats().requests;
    m.download(&track);
    let e = wait_for(&rx, |e| matches!(e, OfflineEvent::Status(s) if s.state == OfflineState::Failed));
    let OfflineEvent::Status(_) = e else { unreachable!() };
    // The relay (not running here) would deliver the file; without it the
    // download fails without ever asking api-v2 for a signed URL, and retry
    // re-queues it (a retryable download, unlike the old "stays failed").
    assert_eq!(server.stats().requests, before);
    m.retry_failed();
    std::thread::sleep(Duration::from_millis(100));
    assert!(!root.join(FILES).join(track.id.to_string()).exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn player_plays_downloads_gaplessly_with_the_network_gone() {
    let Some(server) = server(vec![
        FixtureSpec::aac("p48aac", 48_000, 2, 480.0, 98_304).segments(0.25),
        FixtureSpec::mp3_hls("p48mp3", 48_000, 2, 600.0, 72_000).segments(0.5),
    ]) else {
        return;
    };
    let (root, store) = (scratch("player"), offline_store());
    let (m, rx) = manager(&root, &store, server.resolver(), fast());
    let (a, b) = (server.track("p48aac"), server.track("p48mp3"));
    m.download_all(&[a.clone(), b.clone()]);
    wait_ready(&rx, &[a.id, b.id]);
    let frames: u64 = [&a, &b].iter().map(|t| decode_local(&m.local_file(t.id).unwrap()).1.len() as u64 / 2).sum();
    drop(server); // no media server any more, and the resolver can't sign

    let resolver = offline_resolver();
    m.attach(&resolver);
    let player = Player::new(resolver, Output::Null { sample_rate: 48_000, realtime: false }).unwrap();
    let (tx, prx) = channel();
    player.set_event_handler(move |e| {
        let _ = tx.send(e);
    });
    let next = |want: &dyn Fn(&PlayerEvent) -> bool| loop {
        match prx.recv_timeout(WAIT).expect("player event") {
            PlayerEvent::Error { message, .. } => panic!("player error: {message}"),
            e if want(&e) => return e,
            _ => {}
        }
    };
    player.load(a.clone(), false);
    next(&|e| matches!(e, PlayerEvent::Ready { .. }));
    player.set_next(Some(b.clone()));
    next(&|e| matches!(e, PlayerEvent::NextReady { .. }));
    player.start_capture();
    player.play();
    let changed = next(&|e| matches!(e, PlayerEvent::TrackChanged { .. }));
    next(&|e| matches!(e, PlayerEvent::Ended { .. }));
    let cap = player.take_capture().unwrap();
    eprintln!("player: {} frames delivered, {frames} decoded from the two files", cap.delivered);
    assert!(matches!(changed, PlayerEvent::TrackChanged { gapless: true, .. }));
    assert_eq!(cap.delivered, frames);
    let _ = std::fs::remove_dir_all(&root);
}

/// A resolver that can neither sign a stream nor find a track page: api-v2 is a loopback
/// server answering 404 to everything (what SoundCloud says about a track it took down).
/// Downloads attached to it play from disk.
fn taken_down_world(m: &OfflineManager) -> (Arc<StreamResolver>, crate::mock_http::MockServer) {
    let api = crate::mock_http::MockServer::start();
    let signer: Signer = Arc::new(|_, _| Err(Error::Transport("no stream".into())));
    let client = Arc::new(ApiClient::new(None).with_base_url(api.base()).with_retry_delay_scale(0.0));
    let resolver = Arc::new(StreamResolver::with_signer(client, signer));
    m.attach(&resolver);
    (resolver, api)
}

/// The Rust app's bug: a taken-down track that is downloaded failed with "HTTP 404". The
/// player got only the track's id, fetched its api-v2 page first (gone) and never looked
/// at the download. Downloaded, it must play from the file without a single request: as
/// the first track, as the preloaded next track, and from a restored session. A track
/// that is neither downloaded nor streamable fails with a plain message.
#[test]
fn a_taken_down_download_plays_from_the_file_without_asking_soundcloud() {
    let Some(server) = server(vec![
        FixtureSpec::aac("gone-a", 48_000, 2, 480.0, 98_304).segments(0.25),
        FixtureSpec::mp3_hls("gone-b", 48_000, 2, 600.0, 72_000).segments(0.5),
    ]) else {
        return;
    };
    let (root, store) = (scratch("taken-down"), offline_store());
    let (m, rx) = manager(&root, &store, server.resolver(), fast());
    let (a, b) = (server.track("gone-a"), server.track("gone-b"));
    m.download_all(&[a.clone(), b.clone()]);
    wait_ready(&rx, &[a.id, b.id]);
    let frames_a = decode_local(&m.local_file(a.id).unwrap()).1.len() as u64 / 2;
    let frames_b = decode_local(&m.local_file(b.id).unwrap()).1.len() as u64 / 2;
    drop(server);

    let (resolver, api) = taken_down_world(&m);
    // Nothing needs the page of a downloaded track.
    assert_eq!(resolver.track_for_playback(a.id).unwrap().id, a.id);
    assert!(api.requests().is_empty());

    let player = Player::new(resolver.clone(), Output::Null { sample_rate: 48_000, realtime: false }).unwrap();
    let (tx, prx) = channel();
    player.set_event_handler(move |e| {
        let _ = tx.send(e);
    });
    let next = |want: &dyn Fn(&PlayerEvent) -> bool| loop {
        match prx.recv_timeout(WAIT).expect("player event") {
            PlayerEvent::Error { message, .. } => panic!("player error: {message}"),
            e if want(&e) => return e,
            _ => {}
        }
    };
    // Loaded by id, like the app's queue, "Downloaded · Play" and a restored session do.
    player.start_capture();
    player.load_id(a.id, false);
    let ready = next(&|e| matches!(e, PlayerEvent::Ready { .. }));
    assert!(matches!(ready, PlayerEvent::Ready { track_id, duration, .. } if track_id == a.id && duration > 1.0));
    // The next track the way the app preloads it (id → track → set_next), for a gapless join.
    player.set_next(Some(resolver.track_for_playback(b.id).unwrap()));
    next(&|e| matches!(e, PlayerEvent::NextReady { .. }));
    player.play();
    let changed = next(&|e| matches!(e, PlayerEvent::TrackChanged { .. }));
    next(&|e| matches!(e, PlayerEvent::Ended { .. }));
    let cap = player.take_capture().unwrap();
    assert!(matches!(changed, PlayerEvent::TrackChanged { gapless: true, .. }));
    assert_eq!(cap.delivered, frames_a + frames_b);
    assert!(api.requests().is_empty(), "played from disk: {:?}", api.requests());

    // Neither downloaded nor streamable: the player says so (the app skips it) after one
    // look at its page, which is gone.
    player.load_id(4242, true);
    let failed = loop {
        match prx.recv_timeout(WAIT).expect("player event") {
            PlayerEvent::Error { track_id, message } => break (track_id, message),
            PlayerEvent::Playing => panic!("nothing to play"),
            _ => {}
        }
    };
    assert_eq!(failed, (Some(4242), "SoundCloud no longer has this track".to_string()));
    assert_eq!(api.requests().iter().map(|r| r.line()).collect::<Vec<_>>(), ["GET /tracks/4242"]);

    // A finished download whose file is gone is no better than no download.
    let _ = std::fs::remove_dir_all(root.join(FILES).join(a.id.to_string()));
    assert!(resolver.track_for_playback(a.id).is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn folders_relocation_and_adoption() {
    let Some(server) = server(specs()) else { return };
    let (root, store) = (scratch("folders"), offline_store());
    // No debounced rebuilds in the way: the checks below see one rebuild at a time.
    let config = OfflineConfig { folder_debounce: Duration::from_secs(3600), ..fast() };
    let (m, rx) = manager(&root, &store, server.resolver(), config);
    let (a, b) = (server.track("aac"), server.track("mp3prog"));
    let ids = vec![b.id, a.id];
    m.set_folder_sources(Arc::new(move || {
        vec![(download_folders::LIKES.to_string(), ids.clone()), ("Playlists/mix".to_string(), ids.clone())]
    }));
    m.download_all(&[a.clone(), b.clone()]);
    wait_ready(&rx, &[a.id, b.id]);
    m.rebuild_folders_now();
    wait_for(&rx, |e| matches!(e, OfflineEvent::FoldersRebuilt));
    {
        let likes = root.join(download_folders::LIKES);
        assert_eq!(
            std::fs::read(likes.join("0001 fixture - mp3prog.mp3")).unwrap(),
            std::fs::read(m.local_file(b.id).unwrap()).unwrap()
        );
        assert!(likes.join("0002 fixture - aac.m4a").exists());
        assert!(root.join("Playlists/mix/0002 fixture - aac.m4a").exists());
    }

    // Move the folder: files follow, the symlink folders are rebuilt at the new place.
    let new_root = scratch("folders-new").join("Downloads");
    m.relocate(&new_root).unwrap();
    assert_eq!(m.root(), new_root);
    assert!(m.local_file(a.id).unwrap().starts_with(&new_root));
    assert!(!root.join(FILES).join(a.id.to_string()).exists());
    // A move rebuilds the folders right away (no debounce).
    wait_for(&rx, |e| matches!(e, OfflineEvent::FoldersRebuilt));
    assert!(new_root.join(download_folders::LIKES).join("0002 fixture - aac.m4a").exists());
    assert!(m.relocate(&new_root.join(FILES).join("x")).is_err());

    // A stream-cache style file kept as a download.
    let cached = scratch("adopt").join("123.m4a");
    crate::remux::defragment_file(&m.local_file(a.id).unwrap(), &cached).unwrap();
    m.adopt(123, &cached, "Kept from the stream cache").unwrap();
    assert!(m.is_ready(123));
    assert_eq!(m.status(123).unwrap().message.as_deref(), Some("Kept from the stream cache"));
    assert_eq!(decode_local(&m.local_file(123).unwrap()).1, decode_local(&m.local_file(a.id).unwrap()).1);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(new_root.parent().unwrap());
}

#[test]
fn local_tracks_scan_probe_and_play() {
    let Some(server) = server(specs()) else { return };
    let dir = scratch("local-tracks");
    let mp3 = generate(server.spec("mp3prog")).unwrap().join("audio.mp3");
    std::fs::copy(&mp3, dir.join("a.mp3")).unwrap();
    std::fs::write(dir.join("b.m4a"), swift_download_bytes(server.spec("aac"))).unwrap();
    std::fs::write(dir.join("c.flac"), b"fLaC").unwrap();
    std::fs::write(dir.join(".hidden.mp3"), b"").unwrap();
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::copy(&mp3, dir.join("sub").join("d.mp3")).unwrap();
    let found = crate::local_tracks::scan(&dir);
    let sub_d = std::path::Path::new("sub").join("d.mp3").to_string_lossy().into_owned();
    let names: Vec<String> =
        found.iter().map(|p| p.strip_prefix(&dir).unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(names, ["a.mp3".to_string(), "b.m4a".to_string(), "c.flac".to_string(), sub_d]);
    let tracks: Vec<_> = found.iter().map(|p| crate::local_tracks::probe(p)).collect();
    assert_eq!(tracks[0].title, "a");
    assert!((tracks[0].duration_ms - 2000).abs() < 80, "{}", tracks[0].duration_ms);
    assert_eq!(tracks[1].duration_ms, (131_072.0f64 / 44.1) as i64);
    assert_eq!(tracks[2].duration_ms, 0);
    // Played through the resolver's local lookup, like downloads.
    let resolver = offline_resolver();
    let paths: HashMap<i64, PathBuf> = tracks.iter().map(|t| (t.track_id(), t.path.clone())).collect();
    resolver.set_local_lookup(Some(Arc::new(move |id| paths.get(&id).cloned())));
    let (info, pcm) = decode_stereo(&resolver, &tracks[1].as_track()).unwrap();
    assert_eq!((info.sample_rate, pcm.len() / 2), (44_100, 131_072));
    let flac = crate::source::open_track(&resolver, &tracks[2].as_track()).err().unwrap();
    assert!(matches!(flac, Error::Unsupported(_)), "{flac}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lame_tagged_mp3_downloads_trim_like_the_stream() {
    let specs = vec![
        FixtureSpec::mp3_progressive("lameprog", 44_100, 2, 441.0, 88_200).lame_tag(),
        FixtureSpec::mp3_hls("lamehls", 48_000, 2, 600.0, 72_000).segments(0.5).lame_tag(),
    ];
    let Some(server) = server(specs) else { return };
    let (root, store) = (scratch("lame"), offline_store());
    let (m, rx) = manager(&root, &store, server.resolver(), fast());
    let tracks: Vec<Track> = ["lameprog", "lamehls"].iter().map(|n| server.track(n)).collect();
    m.download_all(&tracks);
    let events = wait_ready(&rx, &tracks.iter().map(|t| t.id).collect::<Vec<_>>());
    for track in &tracks {
        let (file, _, _) = downloaded(&events, track.id);
        // The encoder delay and padding come off a download as they do off the stream:
        // exactly the source's frames, so downloaded MP3s stay gapless too.
        let (_, local) = decode_local(&file);
        let (_, streamed) = decode_stereo(&server.resolver(), track).unwrap();
        assert!(local == streamed, "{}: {} vs {} samples", track.id, local.len(), streamed.len());
        let spec = server.spec(if track.id == tracks[0].id { "lameprog" } else { "lamehls" });
        assert_eq!(local.len() as u64 / 2, spec.frames);
        let packets = LocalPackets::open(&file).unwrap();
        assert!(packets.priming > 0 && packets.end == Some(spec.frames as i64));
        assert!((packets.duration() - spec.seconds()).abs() < 1e-9);
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// The download index in the SQLite cache (`offline_tracks`): restarts, state changes,
/// removal and the startup check read back what the manager wrote.
mod on_cache {
    crate::test_stores::cache_backed!(
        restart_resumes_from_the_checkpoint,
        pause_resume_and_remove,
        protected_downloads_survive_bulk_actions,
        startup_check_marks_missing_files_but_not_a_wrong_folder,
        drm_tracks_fail_cleanly_without_a_request,
        folders_relocation_and_adoption,
    );
}

/// `CacheStore::offline_hooks`: queued tracks are saved (over a fuller cached copy),
/// taken-down tracks are protected, the folders follow the cached library, and after a
/// restart the restored downloads' details come from the cache.
#[test]
fn the_cache_answers_the_download_hooks() {
    use crate::cache::{CacheStore, CachedPlaylist, CachedTrack, UnavailableReason};
    let Some(server) = server(specs()) else { return };
    let root = scratch("hooks");
    let cache = Arc::new(CacheStore::open_in_memory().unwrap());
    let (a, b) = (server.track("aac"), server.track("mp3prog"));
    let mut known = CachedTrack::new(a.id, "old title");
    known.artwork_url = Some("https://i1.sndcdn.com/artworks-a-large.jpg".into());
    cache.upsert_tracks(&[known]).unwrap();
    cache.set_like_order(&[b.id, a.id]).unwrap();
    cache.set_value("playlists.own.42", b"[700]").unwrap();
    let mut mix = CachedPlaylist::new(700, "Mix");
    mix.track_ids = vec![a.id];
    mix.track_count = 1;
    cache.upsert_playlists(&[mix]).unwrap();
    cache.note_unavailable(42, &[a.id], "likes", None, UnavailableReason::Removed).unwrap();

    let store: Arc<dyn OfflineStore> = cache.clone();
    let config = OfflineConfig { folder_debounce: Duration::from_secs(3600), ..fast() };
    let hooks = || cache.offline_hooks(crate::sync::fixed_account(Some(42)));
    let (m, rx) = manager_with(&root, &store, server.resolver(), config.clone(), hooks());
    m.download_all(&[a.clone(), b.clone()]);
    wait_ready(&rx, &[a.id, b.id]);
    let saved = cache.track(a.id).unwrap().unwrap();
    assert_eq!(saved.title, a.title, "the queued details win");
    assert!(saved.artwork_url.is_some(), "but the cached artwork stays");
    assert_eq!(saved.transcodings.len(), a.transcodings.len());
    assert_eq!(cache.track(b.id).unwrap().unwrap().artist_name(), b.artist.as_deref().unwrap());
    assert!(m.is_protected(a.id) && !m.is_protected(b.id), "taken down: the only copy");
    m.rebuild_folders_now();
    wait_for(&rx, |e| matches!(e, OfflineEvent::FoldersRebuilt));
    {
        assert!(root.join(download_folders::LIKES).join("0001 fixture - mp3prog.mp3").exists());
        assert!(root.join("Playlists/Mix/0001 fixture - aac.m4a").exists());
    }
    drop(m);

    // A restart: the index and the track details both come back from the cache.
    let (m, rx) = manager_with(&root, &store, server.resolver(), config, hooks());
    assert!(m.is_ready(a.id) && m.is_ready(b.id));
    std::fs::remove_dir_all(root.join(download_folders::LIKES)).unwrap();
    m.rebuild_folders_now();
    wait_for(&rx, |e| matches!(e, OfflineEvent::FoldersRebuilt));
    assert!(root.join(download_folders::LIKES).join("0002 fixture - aac.m4a").exists());
    let _ = std::fs::remove_dir_all(&root);
}
