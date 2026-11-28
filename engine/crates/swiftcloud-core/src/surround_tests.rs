//! Local files with more than two channels (mixed down to stereo, `downmix`) and HE-AAC
//! (`aac_ext`). Tones are put on known channels and the tone strengths in the stereo output
//! checked against the mix-down's specification, so a wrong channel order, a missing channel
//! or a wrong gain fails. WAV files are written here (no tools needed); AAC ones come from
//! `testdata/` (an Apple HE-AAC encode, ffmpeg's 5.1 AAC-LC) and from ffmpeg when it's present.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::source::HlsSource;

const R: f64 = std::f64::consts::FRAC_1_SQRT_2;

fn testdata(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata").join(name)
}

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("swiftcloud-surround-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Amplitude of the sine at `freq` in channel `ch` of interleaved `samples` (Goertzel).
fn tone(samples: &[f32], channels: usize, ch: usize, freq: f64, rate: u32) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq / f64::from(rate);
    let k = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    let mut n = 0usize;
    for frame in samples.chunks_exact(channels) {
        let s = f64::from(frame[ch]) + k * s1 - s2;
        s2 = s1;
        s1 = s;
        n += 1;
    }
    2.0 * (s1 * s1 + s2 * s2 - k * s1 * s2).max(0.0).sqrt() / n as f64
}

/// Everything the source delivers, plus what it says about itself.
fn decode(path: &Path) -> (crate::source::StreamInfo, Vec<f32>, usize) {
    let mut source = HlsSource::open_local(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let info = source.info().clone();
    let (mut out, mut channels) = (Vec::new(), 0);
    while let Some(block) = source.next_block().unwrap() {
        assert!(channels == 0 || channels == block.channels, "channel count changed mid-stream");
        channels = block.channels;
        out.extend_from_slice(&block.samples);
    }
    (info, out, channels)
}

/// A 16-bit WAVE_FORMAT_EXTENSIBLE file with a sine of `freqs[c]` (amplitude 0.25) on channel `c`.
fn wav(channels: u16, mask: u32, freqs: &[f64], rate: u32, seconds: f64) -> Vec<u8> {
    assert_eq!(freqs.len(), usize::from(channels));
    let frames = (f64::from(rate) * seconds) as usize;
    let mut data = Vec::with_capacity(frames * usize::from(channels) * 2);
    for i in 0..frames {
        for f in freqs {
            let s = 0.25 * (2.0 * std::f64::consts::PI * f * i as f64 / f64::from(rate)).sin();
            data.extend_from_slice(&((s * 32767.0).round() as i16).to_le_bytes());
        }
    }
    let block = channels * 2;
    let mut fmt = Vec::new();
    fmt.extend_from_slice(&0xFFFEu16.to_le_bytes());
    fmt.extend_from_slice(&channels.to_le_bytes());
    fmt.extend_from_slice(&rate.to_le_bytes());
    fmt.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
    fmt.extend_from_slice(&block.to_le_bytes());
    fmt.extend_from_slice(&16u16.to_le_bytes());
    fmt.extend_from_slice(&22u16.to_le_bytes()); // extension size
    fmt.extend_from_slice(&16u16.to_le_bytes()); // valid bits
    fmt.extend_from_slice(&mask.to_le_bytes());
    // KSDATAFORMAT_SUBTYPE_PCM
    fmt.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&((4 + 8 + fmt.len() + 8 + data.len()) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
    out.extend_from_slice(&fmt);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

/// What each tone should measure in (left, right), in units of the tone's own amplitude.
type Expect = &'static [(f64, f64)];

/// What a mix-down of tones on known channels must measure.
struct Want<'a> {
    freqs: &'a [f64],
    /// Per tone: its share of (left, right).
    expect: Expect,
    /// The mix's normalisation.
    scale: f64,
    /// The tones' amplitude in the source.
    amplitude: f64,
    /// Allowed error, as a fraction of the amplitude (absolute, so silent expectations check
    /// for leakage).
    tolerance: f64,
}

/// Checks `got` (stereo) against `want`, tone by tone.
fn check(got: &[f32], rate: u32, want: &Want, what: &str) {
    assert_eq!(want.freqs.len(), want.expect.len());
    for (f, (l, r)) in want.freqs.iter().zip(want.expect) {
        for (side, share) in [(0, l), (1, r)] {
            let have = tone(got, 2, side, *f, rate);
            let want_level = share * want.scale * want.amplitude;
            assert!(
                (have - want_level).abs() <= want.tolerance * want.amplitude,
                "{what}: {f} Hz in the {} channel is {have:.4}, expected {want_level:.4}",
                if side == 0 { "left" } else { "right" }
            );
        }
    }
}

const FREQS_51: [f64; 6] = [220.0, 330.0, 440.0, 60.0, 550.0, 660.0];
/// FL FR FC LFE BL BR → (to left, to right) before normalisation.
const MIX_51: Expect = &[(1.0, 0.0), (0.0, 1.0), (R, R), (0.0, 0.0), (R, 0.0), (0.0, R)];

#[test]
fn wav_layouts_are_mixed_down_per_bs775() {
    let dir = scratch("wav");
    let want = |freqs, expect, scale| Want { freqs, expect, scale, amplitude: 0.25, tolerance: 0.004 };
    // (name, channels, WAVE channel mask, what the mix must give)
    let sets: Vec<(&str, u16, u32, Want)> = vec![
        ("5.1", 6, 0x3F, want(&FREQS_51, MIX_51, 1.0 / (1.0 + 2.0 * R))),
        (
            // FL FR FC LFE BL BR SL SR
            "7.1",
            8,
            0x63F,
            want(
                &[220.0, 330.0, 440.0, 60.0, 550.0, 660.0, 770.0, 880.0],
                &[(1.0, 0.0), (0.0, 1.0), (R, R), (0.0, 0.0), (R, 0.0), (0.0, R), (R, 0.0), (0.0, R)],
                1.0 / (1.0 + 3.0 * R),
            ),
        ),
        // FL FR BL BR
        (
            "quad",
            4,
            0x33,
            want(&[220.0, 330.0, 550.0, 660.0], &[(1.0, 0.0), (0.0, 1.0), (R, 0.0), (0.0, R)], 1.0 / (1.0 + R)),
        ),
        // FL FR FC
        ("3.0", 3, 0x7, want(&[220.0, 330.0, 440.0], &[(1.0, 0.0), (0.0, 1.0), (R, R)], 1.0 / (1.0 + R))),
        (
            // FL FR FC LFE BC SL SR: the single rear centre feeds both sides at -6 dB
            "6.1",
            7,
            0x70F,
            want(
                &[220.0, 330.0, 440.0, 60.0, 550.0, 660.0, 770.0],
                &[(1.0, 0.0), (0.0, 1.0), (R, R), (0.0, 0.0), (0.5, 0.5), (R, 0.0), (0.0, R)],
                1.0 / (1.5 + 2.0 * R),
            ),
        ),
    ];
    for (name, channels, mask, want) in &sets {
        let file = dir.join(format!("{name}.wav"));
        std::fs::write(&file, wav(*channels, *mask, want.freqs, 44_100, 1.0)).unwrap();
        let (info, got, out_channels) = decode(&file);
        assert_eq!((info.channels, out_channels), (usize::from(*channels), 2), "{name}");
        assert_eq!(got.len(), 2 * 44_100, "{name}: length");
        check(&got, 44_100, want, name);
        // Nothing clips: even all channels at their peak stay inside full scale.
        assert!(got.iter().all(|s| s.abs() <= 1.0), "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_stereo_wav_is_left_alone() {
    let dir = scratch("stereo");
    let file = dir.join("st.wav");
    std::fs::write(&file, wav(2, 0x3, &[220.0, 330.0], 44_100, 0.5)).unwrap();
    let (info, got, channels) = decode(&file);
    assert_eq!((info.channels, channels), (2, 2));
    let want = Want {
        freqs: &[220.0, 330.0],
        expect: &[(1.0, 0.0), (0.0, 1.0)],
        scale: 1.0,
        amplitude: 0.25,
        tolerance: 0.002,
    };
    check(&got, 44_100, &want, "stereo");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn surround_aac_is_decoded_and_mixed_down() {
    // The committed 5.1 AAC-LC (ffmpeg, 48 kHz, 0.6 s): symphonia can't decode it, `aac_ext` does.
    let (info, got, channels) = decode(&testdata("surround51_aac.m4a"));
    assert_eq!((info.sample_rate, info.channels, channels), (48_000, 6, 2));
    assert_eq!(got.len() / 2, 28_800, "0.6 s, the encoder delay dropped");
    // Lossy: a little leakage and a few percent of level.
    let want =
        Want { freqs: &FREQS_51, expect: MIX_51, scale: 1.0 / (1.0 + 2.0 * R), amplitude: 0.125, tolerance: 0.08 };
    check(&got, 48_000, &want, "5.1 AAC");
}

#[test]
fn ffmpeg_made_surround_files_mix_down_in_every_container() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available: skipped");
        return;
    }
    let dir = scratch("ffmpeg");
    let sine = |f: u32| format!("sine=f={f}:r=44100:d=1");
    let inputs: Vec<String> = [220, 330, 440, 60, 550, 660].iter().map(|&f| sine(f)).collect();
    let mut args: Vec<String> = vec!["-v".into(), "error".into(), "-y".into()];
    for i in &inputs {
        args.extend(["-f".into(), "lavfi".into(), "-i".into(), i.clone()]);
    }
    args.extend([
        "-filter_complex".into(),
        "join=inputs=6:channel_layout=5.1:map=0.0-FL|1.0-FR|2.0-FC|3.0-LFE|4.0-BL|5.0-BR".into(),
    ]);
    // (file, encoder arguments, tolerance)
    let cases: &[(&str, &[&str], f64)] = &[
        ("six.flac", &["-c:a", "flac"], 0.004),
        ("six24.wav", &["-c:a", "pcm_s24le"], 0.004),
        ("six.aiff", &["-c:a", "pcm_s16be"], 0.004),
        ("six_alac.m4a", &["-c:a", "alac"], 0.004),
        ("six_aac.m4a", &["-c:a", "aac", "-b:a", "320k"], 0.08),
    ];
    for (name, encoder, tolerance) in cases {
        let file = dir.join(name);
        let out = Command::new("ffmpeg").args(&args).args(*encoder).arg(&file).output().expect("ffmpeg");
        assert!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        let (info, got, channels) = decode(&file);
        assert_eq!((info.channels, channels), (6, 2), "{name}");
        // (lavfi's sine source delivers whole 1024-frame chunks, so a little short of a second.)
        assert!(got.len() / 2 > 40_000, "{name}: {} frames", got.len() / 2);
        let want = Want {
            freqs: &FREQS_51,
            expect: MIX_51,
            scale: 1.0 / (1.0 + 2.0 * R),
            amplitude: 0.125,
            tolerance: *tolerance,
        };
        check(&got, 44_100, &want, name);
    }
    // 7.1 AAC: the config-7 layout (FL FR FC LFE BL BR SL SR in the WAVE order).
    let freqs = [220.0, 330.0, 440.0, 60.0, 550.0, 660.0, 770.0, 880.0];
    let mut args: Vec<String> = vec!["-v".into(), "error".into(), "-y".into()];
    for f in freqs {
        args.extend(["-f".into(), "lavfi".into(), "-i".into(), sine(f as u32)]);
    }
    args.extend([
        "-filter_complex".into(),
        "join=inputs=8:channel_layout=7.1:map=0.0-FL|1.0-FR|2.0-FC|3.0-LFE|4.0-BL|5.0-BR|6.0-SL|7.0-SR".into(),
    ]);
    let file = dir.join("eight.m4a");
    let out = Command::new("ffmpeg").args(&args).args(["-c:a", "aac", "-b:a", "512k"]).arg(&file).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let (info, got, _) = decode(&file);
    assert_eq!(info.channels, 8);
    let expect: Expect = &[(1.0, 0.0), (0.0, 1.0), (R, R), (0.0, 0.0), (R, 0.0), (0.0, R), (R, 0.0), (0.0, R)];
    let want = Want { freqs: &freqs, expect, scale: 1.0 / (1.0 + 3.0 * R), amplitude: 0.125, tolerance: 0.08 };
    check(&got, 44_100, &want, "7.1 AAC");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn surround_opus_is_refused_not_played_wrongly() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available: skipped");
        return;
    }
    let dir = scratch("opus");
    let file = dir.join("six.opus");
    let out = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:d=0.5",
            "-af",
            "pan=5.1|c0=c0|c1=c0|c2=c0|c3=c0|c4=c0|c5=c0",
        ])
        .args(["-c:a", "libopus"])
        .arg(&file)
        .output()
        .unwrap();
    if !out.status.success() {
        eprintln!("ffmpeg has no libopus: skipped");
        return;
    }
    let err = HlsSource::open_local(&file).err().expect("refused");
    assert!(err.to_string().contains("6-channel Opus"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// ffmpeg's own decode of `file` (HE-AAC with SBR, its start trimmed like ours), stereo f32.
fn ffmpeg_reference(file: &Path) -> Option<Vec<f32>> {
    if !ffmpeg_available() {
        return None;
    }
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(file)
        .args(["-f", "f32le", "-ac", "2", "-"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| out.stdout.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
}

fn snr(reference: &[f32], ours: &[f32]) -> f64 {
    let n = reference.len().min(ours.len());
    let signal: f64 = reference[..n].iter().map(|&x| f64::from(x).powi(2)).sum();
    let noise: f64 = reference[..n].iter().zip(&ours[..n]).map(|(&x, &y)| f64::from(x - y).powi(2)).sum();
    10.0 * (signal / noise.max(1e-30)).log10()
}

#[test]
fn he_aac_plays_at_full_bandwidth_and_length() {
    // Apple's HE-AAC v1 (afconvert -d aach, 48 kbps): the core is coded at 22.05 kHz, SBR
    // restores the top; the file's gapless tag says 1.5 s of audio.
    let file = testdata("he_aac_v1.m4a");
    let (info, got, channels) = decode(&file);
    assert_eq!((info.sample_rate, info.channels, channels), (44_100, 2, 2));
    assert_eq!(got.len() / 2, 66_150, "1.5 s at 44.1 kHz: delay and padding dropped by the iTunes tag");
    assert!((info.duration - 1.5).abs() < 1e-3, "{}", info.duration);
    if let Some(reference) = ffmpeg_reference(&file) {
        // ffmpeg hands back the raw stream, the encoder delay and padding included (older
        // builds), while ours is trimmed to the file's gapless tag: the tag's delay sits at
        // `priming` interleaved samples of the output (measured: the match there is 96.9 dB,
        // and every other offset in the first second is under 13 dB). ffmpeg 9 reads the
        // tag itself and returns the trimmed audio, same as ours.
        let head = if reference.len() >= info.priming as usize + got.len() { info.priming as usize } else { 0 };
        assert!(reference.len() >= head + got.len(), "ffmpeg decoded less than the tag's audio");
        let snr = snr(&reference[head..head + got.len()], &got);
        assert!(snr > 60.0, "differs from ffmpeg's decode: SNR {snr:.1} dB");
    }
    // The 440 Hz and 660 Hz tones are in the core (SBR only rebuilds what's above ~10 kHz).
    let (l440, r660) = (tone(&got, 2, 0, 440.0, 44_100), tone(&got, 2, 1, 660.0, 44_100));
    assert!(l440 > 0.15 && r660 > 0.15, "{l440} {r660}");
    // The right channel has a 12 kHz tone, above the ~10 kHz the core carries; SBR rebuilds it
    // as band energy. The second difference weights the top octave: its RMS is 0.16 for the
    // original's channel, 0.145 here, and 0.025 for the same decode low-passed at the core's
    // limit (what a core-only decode gives).
    let x: Vec<f64> = got.iter().skip(1).step_by(2).map(|&s| f64::from(s)).collect();
    let rms = (x.windows(3).map(|w| (w[2] - 2.0 * w[1] + w[0]).powi(2)).sum::<f64>() / x.len() as f64).sqrt();
    assert!(rms > 0.08, "no energy above the core's bandwidth ({rms:.4})");
}

#[test]
fn he_aac_v2_gives_stereo_from_a_mono_core() {
    // HE-AAC v2 (afconvert -d aacp): a mono core plus parametric-stereo data.
    let file = testdata("he_aac_v2.m4a");
    let (info, got, channels) = decode(&file);
    assert_eq!((info.sample_rate, info.channels, channels), (44_100, 2, 2));
    assert_eq!(got.len() / 2, 66_150);
    // PS rebuilds the stereo image: the tones stay on their sides.
    let (ll, lr) = (tone(&got, 2, 0, 440.0, 44_100), tone(&got, 2, 1, 440.0, 44_100));
    let (rl, rr) = (tone(&got, 2, 0, 660.0, 44_100), tone(&got, 2, 1, 660.0, 44_100));
    assert!(ll > 5.0 * lr && rr > 5.0 * rl, "image lost: {ll:.3} {lr:.3} {rl:.3} {rr:.3}");
    if let Some(reference) = ffmpeg_reference(&file) {
        // As in v1: older ffmpeg returns the raw stream, ours the tag-trimmed audio; ffmpeg 9
        // trims itself.
        let head = if reference.len() >= info.priming as usize + got.len() { info.priming as usize } else { 0 };
        assert!(reference.len() >= head + got.len(), "ffmpeg decoded less than the tag's audio");
        let snr = snr(&reference[head..head + got.len()], &got);
        assert!(snr > 40.0, "differs from ffmpeg's decode: SNR {snr:.1} dB");
    }
}

#[test]
fn seeking_in_he_aac_matches_a_linear_decode() {
    let file = testdata("he_aac_v1.m4a");
    let (_, linear, _) = decode(&file);
    let mut source = HlsSource::open_local(&file).unwrap();
    let at = source.seek(0.8).unwrap();
    let from = (at * 44_100.0).round() as usize;
    let mut got = Vec::new();
    while got.len() < 2 * 8192 {
        match source.next_block().unwrap() {
            Some(b) => got.extend_from_slice(&b.samples),
            None => break,
        }
    }
    let n = got.len().min(2 * 8192);
    assert!(n >= 2 * 4096, "decoded {n}");
    let reference = &linear[2 * from..2 * from + n];
    let snr = snr(reference, &got[..n]);
    assert!(snr > 40.0, "the seeked HE-AAC differs from the linear decode: SNR {snr:.1} dB at {at:.3} s");
}
