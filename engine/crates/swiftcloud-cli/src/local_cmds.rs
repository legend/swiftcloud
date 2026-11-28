//! `local-null <file>`: a local audio file through the engine's decoder into a null sink (no
//! audio device, nothing audible): the format, the length, the level, and with `--tones` the
//! strength of given frequencies in each output channel (to see what a surround mix-down kept).

use std::path::Path;

use swiftcloud_core::source::HlsSource;

/// Level of `freq` in `x` (a mono signal at `rate`): the amplitude of a sine that strong,
/// by the Goertzel recurrence over the whole signal.
fn tone(x: &[f32], freq: f64, rate: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq / rate;
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    let k = 2.0 * w.cos();
    for &v in x {
        let s = f64::from(v) + k * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let power = s1 * s1 + s2 * s2 - k * s1 * s2;
    2.0 * power.max(0.0).sqrt() / x.len().max(1) as f64
}

fn db(v: f64) -> String {
    if v <= 1e-9 {
        "-inf".into()
    } else {
        format!("{:+.1}", 20.0 * v.log10())
    }
}

pub fn run(path: &Path, tones: &[f64], dump: Option<&Path>) -> Result<(), String> {
    let mut source = HlsSource::open_local(path).map_err(|e| e.to_string())?;
    let info = source.info().clone();
    println!(
        "{}: {:?}, {} Hz, {} ch in the file, {:.3} s, priming {} frames",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("?"),
        info.codec,
        info.sample_rate,
        info.channels,
        info.duration,
        info.priming
    );
    let started = std::time::Instant::now();
    let mut planes: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
    let (mut frames, mut blocks, mut next, mut gaps) = (0u64, 0u64, None::<i64>, 0u64);
    let mut out_channels = 0;
    while let Some(block) = source.next_block().map_err(|e| e.to_string())? {
        out_channels = block.channels;
        if next.is_some_and(|n| n != block.start) {
            gaps += 1;
        }
        next = Some(block.start + block.frames() as i64);
        blocks += 1;
        frames += block.frames() as u64;
        for frame in block.samples.chunks_exact(block.channels) {
            planes[0].push(frame[0]);
            planes[1].push(*frame.get(1).unwrap_or(&frame[0]));
        }
    }
    let secs = frames as f64 / f64::from(info.sample_rate);
    println!(
        "  decoded {frames} frames in {blocks} blocks ({secs:.3} s) as {out_channels} ch in {:.0} ms, {} decode errors, {gaps} gaps",
        started.elapsed().as_secs_f64() * 1000.0,
        source.decode_errors
    );
    if let Some(out) = dump {
        // Raw f32le, interleaved stereo (to compare with `ffmpeg -f f32le`).
        let bytes: Vec<u8> =
            planes[0].iter().zip(&planes[1]).flat_map(|(l, r)| [l.to_le_bytes(), r.to_le_bytes()]).flatten().collect();
        std::fs::write(out, bytes).map_err(|e| e.to_string())?;
    }
    for (name, plane) in ["left", "right"].iter().zip(&planes) {
        let peak = plane.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let rms = (plane.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / plane.len().max(1) as f64).sqrt();
        let mut line = format!("  {name:<5} peak {} dBFS, RMS {} dBFS", db(f64::from(peak)), db(rms));
        for &f in tones {
            line += &format!(", {f:.0} Hz {:.4}", tone(plane, f, f64::from(info.sample_rate)));
        }
        println!("{line}");
    }
    Ok(())
}
