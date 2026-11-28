//! FLAC, WAV, AIFF, ALAC, Ogg Vorbis and Ogg Opus, made by ffmpeg and decoded by the engine:
//! every format must give the samples ffmpeg's own decoder gives (bit for bit for the lossless
//! ones, a high signal-to-noise ratio for the lossy), the same length and rate, sample-accurate
//! seeks, tags and durations for the library, and the equalizer must work on them like on
//! any stream. Skipped without ffmpeg.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::source::HlsSource;

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("swiftcloud-decoded-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// What to make: a name, the file extension, the encoder's arguments, the channel count, and
/// whether decoding must reproduce ffmpeg's samples exactly.
struct Case {
    name: &'static str,
    ext: &'static str,
    args: &'static [&'static str],
    channels: usize,
    exact: bool,
}

const CASES: &[Case] = &[
    Case { name: "flac16", ext: "flac", args: &["-c:a", "flac"], channels: 2, exact: true },
    Case {
        name: "flac24",
        ext: "flac",
        args: &["-c:a", "flac", "-sample_fmt", "s32", "-bits_per_raw_sample", "24"],
        channels: 2,
        exact: true,
    },
    Case { name: "flacmono", ext: "flac", args: &["-c:a", "flac", "-ac", "1"], channels: 1, exact: true },
    Case { name: "wav16", ext: "wav", args: &["-c:a", "pcm_s16le"], channels: 2, exact: true },
    Case { name: "wav24", ext: "wav", args: &["-c:a", "pcm_s24le"], channels: 2, exact: true },
    Case { name: "wavf32", ext: "wav", args: &["-c:a", "pcm_f32le"], channels: 2, exact: true },
    Case { name: "wavmono", ext: "wav", args: &["-c:a", "pcm_s16le", "-ac", "1"], channels: 1, exact: true },
    Case { name: "aiff16", ext: "aiff", args: &["-c:a", "pcm_s16be", "-write_id3v2", "1"], channels: 2, exact: true },
    Case { name: "aiff24", ext: "aif", args: &["-c:a", "pcm_s24be", "-write_id3v2", "1"], channels: 2, exact: true },
    Case { name: "alac", ext: "m4a", args: &["-c:a", "alac"], channels: 2, exact: true },
    Case { name: "vorbis", ext: "ogg", args: &["-c:a", "libvorbis", "-q:a", "4"], channels: 2, exact: false },
    Case {
        name: "vorbismono",
        ext: "ogg",
        args: &["-c:a", "libvorbis", "-q:a", "4", "-ac", "1"],
        channels: 1,
        exact: false,
    },
    Case { name: "opus", ext: "opus", args: &["-c:a", "libopus", "-b:a", "96k"], channels: 2, exact: false },
    Case {
        name: "opusogg",
        ext: "ogg",
        args: &["-c:a", "libopus", "-b:a", "128k", "-application", "audio"],
        channels: 2,
        exact: false,
    },
    Case {
        name: "opusmono",
        ext: "opus",
        args: &["-c:a", "libopus", "-b:a", "48k", "-ac", "1"],
        channels: 1,
        exact: false,
    },
];

/// A made-up stereo signal: two tones on the left, one on the right, 44.1 kHz.
const SIGNAL: &str = "aevalsrc=0.45*sin(2*PI*440*t)+0.2*sin(2*PI*3100*t)|0.45*sin(2*PI*660*t):d=3:s=44100";

/// This ffmpeg has the encoder (Homebrew's build has no libvorbis, for one).
fn has_encoder(name: &str) -> bool {
    static LIST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let list = LIST.get_or_init(|| {
        Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    });
    list.lines().any(|l| l.split_whitespace().nth(1) == Some(name))
}

/// The case's encoder arguments, or None when this machine's ffmpeg can't make it. Without
/// libvorbis the Vorbis cases are skipped: ffmpeg's own (experimental) Vorbis encoder writes
/// a right channel that no decoder recovers (ffmpeg's own decode included), so it's no
/// reference. CI's ffmpeg has libvorbis.
fn encoder_args(case: &Case) -> Option<Vec<&'static str>> {
    case.args.iter().all(|a| *a != "libvorbis" || has_encoder("libvorbis")).then(|| case.args.to_vec())
}

/// The cases this machine's ffmpeg can make (says which it skips).
fn usable(case: &&Case) -> bool {
    let ok = encoder_args(case).is_some();
    if !ok {
        eprintln!("  skip {}: this ffmpeg can't encode it", case.name);
    }
    ok
}

fn make(dir: &Path, case: &Case) -> PathBuf {
    let file = dir.join(format!("{}.{}", case.name, case.ext));
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", SIGNAL])
        .args(["-metadata", "title=Neon Tunnel", "-metadata", "artist=Kite Runner", "-metadata", "album=Night Drive"])
        .args(encoder_args(case).expect("a usable case"))
        .arg(&file)
        .output()
        .expect("ffmpeg");
    assert!(out.status.success(), "{}: {}", case.name, String::from_utf8_lossy(&out.stderr));
    file
}

/// ffmpeg's own decode, interleaved f32 at the file's rate.
fn reference(file: &Path, channels: usize) -> Vec<f32> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(file)
        .args(["-f", "f32le", "-ac", &channels.to_string(), "-"])
        .output()
        .expect("ffmpeg");
    assert!(out.status.success());
    out.stdout.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
}

fn decode_all(source: &mut HlsSource) -> Vec<f32> {
    let mut out = Vec::new();
    while let Some(block) = source.next_block().unwrap() {
        out.extend_from_slice(&block.samples);
    }
    out
}

fn snr(reference: &[f32], ours: &[f32]) -> f64 {
    let n = reference.len().min(ours.len());
    let signal: f64 = reference[..n].iter().map(|&x| f64::from(x).powi(2)).sum();
    let noise: f64 = reference[..n].iter().zip(&ours[..n]).map(|(&x, &y)| f64::from(x - y).powi(2)).sum();
    10.0 * (signal / noise.max(1e-30)).log10()
}

#[test]
fn every_format_decodes_like_ffmpeg() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg not found");
        return;
    }
    let dir = scratch("decode");
    for case in CASES.iter().filter(usable) {
        let file = make(&dir, case);
        let theirs = reference(&file, case.channels);
        let mut source = HlsSource::open_local(&file).unwrap_or_else(|e| panic!("{}: {e}", case.name));
        let info = source.info().clone();
        assert_eq!(info.channels, case.channels, "{}", case.name);
        assert_eq!(info.codec, crate::model::StreamCodec::Decoded, "{}", case.name);
        let rate = if case.name.starts_with("opus") { 48_000 } else { 44_100 };
        assert_eq!(info.sample_rate, rate, "{}", case.name);
        let ours = decode_all(&mut source);
        assert_eq!(
            ours.len(),
            theirs.len(),
            "{}: {} frames, ffmpeg {}",
            case.name,
            ours.len() / case.channels,
            theirs.len() / case.channels
        );
        let ratio = snr(&theirs, &ours);
        let worst = theirs.iter().zip(&ours).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        eprintln!("{}: {} frames, SNR {ratio:.1} dB, worst sample {worst:.2e}", case.name, ours.len() / case.channels);
        if case.exact {
            assert!(worst < 1e-6, "{}: not the same samples ({worst})", case.name);
        } else {
            assert!(ratio > 45.0, "{}: SNR {ratio:.1} dB", case.name);
        }
        let seconds = (ours.len() / case.channels) as f64 / f64::from(rate);
        assert!((info.duration - seconds).abs() < 0.03, "{}: duration {} vs {seconds}", case.name, info.duration);
        assert!(source.next_block().unwrap().is_none(), "{}: the end stays the end", case.name);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn seeks_land_on_the_requested_frame() {
    if !ffmpeg_available() {
        return;
    }
    let dir = scratch("seek");
    for case in CASES.iter().filter(usable) {
        let file = make(&dir, case);
        let theirs = reference(&file, case.channels);
        let mut source = HlsSource::open_local(&file).unwrap();
        let rate = f64::from(source.info().sample_rate);
        for seconds in [1.25, 0.0, 2.9, 0.4] {
            let landed = source.seek(seconds).unwrap();
            let target = (seconds * rate).round() as i64;
            assert!((landed - seconds).abs() < 1e-3, "{}: landed {landed} for {seconds}", case.name);
            let mut got = Vec::new();
            let mut first = None;
            while got.len() < 4_000 * case.channels {
                let Some(block) = source.next_block().unwrap() else { break };
                first.get_or_insert(block.start);
                got.extend_from_slice(&block.samples);
            }
            assert_eq!(first, Some(target), "{}: first block at {first:?}, wanted {target}", case.name);
            let from = target as usize * case.channels;
            let want = &theirs[from..(from + got.len()).min(theirs.len())];
            let n = want.len().min(got.len());
            let ratio = snr(&want[..n], &got[..n]);
            let tolerance = if case.exact { 90.0 } else { 40.0 };
            assert!(ratio > tolerance, "{} at {seconds} s: SNR {ratio:.1} dB", case.name);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Plays `track` through the whole player (null output at 48 kHz, limiter off) with `eq`, and
/// returns what the sink rendered.
fn play(
    resolver: &std::sync::Arc<crate::stream::StreamResolver>,
    track: &crate::model::Track,
    eq: Option<crate::eq::EqPreset>,
) -> Vec<f32> {
    use crate::player::{Output, Player, PlayerEvent};
    let p = Player::new(resolver.clone(), Output::Null { sample_rate: 48_000, realtime: false }).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    p.set_event_handler(move |e| {
        let _ = tx.send(e);
    });
    p.set_eq(eq);
    p.set_limiter(false);
    p.start_capture();
    p.load(track.clone(), true);
    loop {
        match rx.recv_timeout(std::time::Duration::from_secs(30)).expect("the track ends") {
            PlayerEvent::Ended { .. } => break,
            PlayerEvent::Error { message, .. } => panic!("{message}"),
            _ => {}
        }
    }
    p.take_capture().unwrap().samples
}

fn rms_db(samples: &[f32]) -> f64 {
    let mean: f64 = samples.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / samples.len() as f64;
    10.0 * mean.log10()
}

#[test]
fn the_player_and_the_equalizer_work_on_every_format() {
    use crate::eq::{response_db, EqPreset};
    if !ffmpeg_available() {
        return;
    }
    let dir = scratch("eq");
    let preset = EqPreset::bass_boost();
    let expected = response_db(&preset, 100.0, 48_000.0);
    assert!(expected > 3.0, "Bass Boost lifts 100 Hz ({expected} dB)");
    for case in CASES
        .iter()
        .filter(|c| ["flac16", "wav24", "aiff16", "alac", "vorbis", "opus", "opusmono"].contains(&c.name))
        .filter(usable)
    {
        let file = dir.join(format!("{}.{}", case.name, case.ext));
        let out = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "aevalsrc=0.2*sin(2*PI*100*t)|0.2*sin(2*PI*100*t):d=2:s=44100",
            ])
            .args(case.args)
            .arg(&file)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", case.name);
        // A local track, found by id the way the app's library does it.
        let track = crate::local_tracks::probe(&file).as_track();
        let (id, path) = (track.id, file.clone());
        let resolver = std::sync::Arc::new(crate::stream::StreamResolver::with_signer(
            std::sync::Arc::new(crate::api::ApiClient::new(None)),
            std::sync::Arc::new(|_, _| Err(crate::error::Error::Transport("offline".into()))),
        ));
        resolver.set_local_lookup(Some(std::sync::Arc::new(move |i| (i == id).then(|| path.clone()))));
        let plain = play(&resolver, &track, None);
        let boosted = play(&resolver, &track, Some(preset.clone()));
        // The settled middle of the second (the filters have a moment to start up).
        let middle = |s: &[f32]| s[48_000..96_000].to_vec();
        let (off, on) = (rms_db(&middle(&plain)), rms_db(&middle(&boosted)));
        eprintln!(
            "{}: {off:.2} dBFS plain, {on:.2} dBFS with Bass Boost ({:+.2} dB, expected {expected:+.2})",
            case.name,
            on - off
        );
        if case.channels == 2 {
            assert!((off - (-16.99)).abs() < 0.4, "{}: a 0.2 sine is -17 dBFS RMS, got {off}", case.name);
        }
        assert!(
            (on - off - expected).abs() < 0.4,
            "{}: Bass Boost should add {expected:.2} dB at 100 Hz, got {:.2}",
            case.name,
            on - off
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A plain stream in one of these formats plays like the file does: a progressive file, and HLS
/// segments that are pieces of one file, both fetched whole and decoded from memory. Resolved
/// through the same path a SoundCloud track takes (`open_track`, a signer, a transcoding).
#[test]
fn plain_streams_in_these_formats_play() {
    use crate::mock_http::{MockServer, Reply};
    use crate::model::{ProtocolKind, Track, Transcoding};
    use std::sync::Arc;

    if !ffmpeg_available() {
        return;
    }
    let dir = scratch("streams");
    let server = MockServer::start();
    let mut checked = 0;
    // Formats this ffmpeg can't make (no libvorbis) are skipped, each over both kinds.
    let mut skipped = 0;
    for (case, mime) in [
        ("flac16", "audio/flac"),
        ("wav16", "audio/x-wav"),
        ("aiff16", "audio/aiff"),
        ("vorbis", "audio/ogg; codecs=\"vorbis\""),
        ("opus", "audio/ogg; codecs=\"opus\""),
        ("opusmono", "audio/ogg; codecs=\"opus\""),
    ] {
        let case = CASES.iter().find(|c| c.name == case).unwrap();
        if !usable(&case) {
            skipped += 2;
            continue;
        }
        let file = make(&dir, case);
        let bytes = std::fs::read(&file).unwrap();
        let mut local = HlsSource::open_local(&file).unwrap();
        let want = decode_all(&mut local);

        // One progressive file.
        let whole = bytes.clone();
        server.on("GET", &format!("/p/{}", case.name), move |_| Reply {
            status: 200,
            headers: vec![("Content-Type".into(), "application/octet-stream".into())],
            body: whole.clone(),
        });
        // The same bytes as an HLS playlist of three segments.
        let third = bytes.len() / 3;
        let pieces = [bytes[..third].to_vec(), bytes[third..2 * third].to_vec(), bytes[2 * third..].to_vec()];
        for (i, piece) in pieces.into_iter().enumerate() {
            server.on("GET", &format!("/h/{}/{i}", case.name), move |_| Reply {
                status: 200,
                headers: Vec::new(),
                body: piece.clone(),
            });
        }
        let playlist: String = ["#EXTM3U", "#EXT-X-TARGETDURATION:1"]
            .iter()
            .map(|s| s.to_string())
            .chain((0..3).map(|i| format!("#EXTINF:1.0,\n{}", server.url(&format!("/h/{}/{i}", case.name)))))
            .chain(["#EXT-X-ENDLIST".to_string()])
            .collect::<Vec<_>>()
            .join("\n");
        server.on("GET", &format!("/h/{}/playlist.m3u8", case.name), move |_| Reply::text(200, &playlist));

        for (kind, url) in [
            (ProtocolKind::Progressive, server.url(&format!("/p/{}", case.name))),
            (ProtocolKind::Hls, server.url(&format!("/h/{}/playlist.m3u8", case.name))),
        ] {
            let transcoding = Transcoding {
                url: "https://api.example.test/resolve".into(),
                kind,
                mime_type: mime.into(),
                quality: Some("sq".into()),
                preset: Some("test".into()),
                encryption: None,
            };
            assert_eq!(transcoding.codec(), Some(crate::model::StreamCodec::Decoded), "{mime}");
            let track = Track {
                id: 1000 + checked,
                title: case.name.into(),
                artist: None,
                duration_ms: 3000,
                stream_duration_ms: 3000,
                policy: None,
                streamable: true,
                transcodings: vec![transcoding],
            };
            let served = url.clone();
            let resolver = Arc::new(crate::stream::StreamResolver::with_signer(
                Arc::new(crate::api::ApiClient::new(None)),
                Arc::new(move |_, _| Ok(served.clone())),
            ));
            let mut source =
                crate::source::open_track(&resolver, &track).unwrap_or_else(|e| panic!("{} {kind:?}: {e}", case.name));
            assert_eq!(source.info().codec, crate::model::StreamCodec::Decoded);
            let got = decode_all(&mut source);
            assert!(got == want, "{} over {kind:?}: {} vs {} samples", case.name, got.len(), want.len());
            // Seeking works on a fetched stream too.
            let at = source.seek(1.0).unwrap();
            assert!((at - 1.0).abs() < 1e-3);
            assert_eq!(source.next_block().unwrap().map(|b| b.start), Some(source.info().sample_rate as i64));
            checked += 1;
        }
    }
    assert_eq!(checked + skipped, 12);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_library_reads_durations_and_tags_of_every_format() {
    if !ffmpeg_available() {
        return;
    }
    let dir = scratch("tags");
    for case in CASES.iter().filter(usable) {
        let file = make(&dir, case);
        let t = crate::local_tracks::probe(&file);
        assert!((t.duration_ms - 3000).abs() < 60, "{}: {} ms", case.name, t.duration_ms);
        assert_eq!(t.title, "Neon Tunnel", "{}", case.name);
        assert_eq!(
            (t.artist.as_deref(), t.album.as_deref()),
            (Some("Kite Runner"), Some("Night Drive")),
            "{}",
            case.name
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
