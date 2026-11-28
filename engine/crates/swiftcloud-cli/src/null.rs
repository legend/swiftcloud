//! `play <id> --null`: the whole pipeline (fetch, decode, EQ) into a null sink, as
//! fast as possible, with stats. With `--seek S` it also checks seek accuracy: the
//! seeked output is compared sample by sample with the same instant of a linear decode.

use std::sync::Arc;
use std::time::Instant;

use swiftcloud_core::eq::{BiquadCascade, EqPreset};
use swiftcloud_core::model::{Track, Transcoding};
use swiftcloud_core::source::{open_track_with, HlsSource};
use swiftcloud_core::stream::StreamResolver;

/// Frames compared around the seek target.
const WINDOW: usize = 8192;
/// Largest offset searched when the seeked audio doesn't line up exactly.
const MAX_LAG: i64 = 4096;

#[derive(Default)]
struct Level {
    peak: f32,
    sum_sq: f64,
    n: u64,
}

impl Level {
    fn add(&mut self, s: &[f32]) {
        for &x in s {
            self.peak = self.peak.max(x.abs());
            self.sum_sq += f64::from(x) * f64::from(x);
        }
        self.n += s.len() as u64;
    }
    fn db(v: f64) -> String {
        if v <= 0.0 {
            "-inf".into()
        } else {
            format!("{:+.2}", 20.0 * v.log10())
        }
    }
    fn describe(&self) -> String {
        let rms = (self.sum_sq / self.n.max(1) as f64).sqrt();
        format!("peak {} dBFS, RMS {} dBFS", Self::db(f64::from(self.peak)), Self::db(rms))
    }
}

#[derive(Default)]
pub struct Options {
    /// Use the transcoding whose preset contains this (e.g. `aac_160k`, `mp3`), or the
    /// first `hls`/`progressive` one.
    pub prefer: Option<String>,
    /// Sleep this long after the first block (lets signed links expire: re-sign test).
    pub stall: Option<f64>,
}

pub fn run(
    resolver: &Arc<StreamResolver>,
    id: i64,
    eq: Option<EqPreset>,
    seek: Option<f64>,
    opts: Options,
) -> Result<(), String> {
    let t0 = Instant::now();
    let track = resolver.client().track(id).map_err(|e| e.to_string())?;
    let transcoding: Option<Transcoding> = match &opts.prefer {
        Some(p) => Some(
            track
                .transcodings
                .iter()
                .find(|t| {
                    let protocol =
                        if t.kind == swiftcloud_core::model::ProtocolKind::Progressive { "progressive" } else { "hls" };
                    (t.preset.as_deref().unwrap_or("").contains(p.as_str()) || protocol == p) && t.is_plain()
                })
                .cloned()
                .ok_or(format!("no plain transcoding matching {p}"))?,
        ),
        None => None,
    };
    let expected = track.stream_duration_ms as f64 / 1000.0;
    println!(
        "{} — {} ({:.3} s{})",
        track.title,
        track.artist.as_deref().unwrap_or("?"),
        expected,
        if track.is_snippet() { ", SNIPPET" } else { "" }
    );
    let mut source = open_track_with(resolver, &track, transcoding.clone()).map_err(|e| e.to_string())?;
    let open_time = t0.elapsed();
    let info = source.info().clone();
    let picked = match &transcoding {
        Some(t) => t.label(),
        None => resolver.stream(&track).map_err(|e| e.to_string())?.transcoding.label(),
    };
    println!(
        "  stream: {picked}, {} Hz, {} ch, {} segments, playlist {:.3} s, priming {} frames (opened in {:.0} ms)",
        info.sample_rate,
        info.channels,
        info.segments,
        info.duration,
        info.priming,
        open_time.as_secs_f64() * 1000.0
    );

    let rate = f64::from(info.sample_rate);
    let mut cascade = eq.as_ref().map(|p| {
        let mut c = BiquadCascade::new(rate);
        c.configure(p);
        c
    });
    let target = seek.map(|s| (s * rate).round() as i64);
    // Linear decode window [target - MAX_LAG, target + WINDOW + MAX_LAG) for the seek check.
    let mut reference: Vec<f32> = Vec::new();
    let (mut before, mut after) = (Level::default(), Level::default());
    let mut frames: u64 = 0;
    let mut first_start = None;
    let mut last_end = 0i64;
    let mut eq_time = std::time::Duration::ZERO;
    let t_decode = Instant::now();
    while let Some(block) = source.next_block().map_err(|e| e.to_string())? {
        let ch = block.channels;
        first_start.get_or_insert(block.start);
        if block.start != last_end && frames > 0 {
            println!("  ! discontinuity at frame {} (expected {last_end})", block.start);
        }
        last_end = block.start + block.frames() as i64;
        if frames == 0 {
            if let Some(s) = opts.stall {
                println!("  stalling {s:.0} s after the first block (signed links expire)…");
                std::thread::sleep(std::time::Duration::from_secs_f64(s));
            }
        }
        frames += block.frames() as u64;
        if let Some(t) = target {
            let (lo, hi) = (t - MAX_LAG, t + WINDOW as i64 + MAX_LAG);
            for f in 0..block.frames() as i64 {
                let pos = block.start + f;
                if pos >= lo && pos < hi {
                    reference.push(block.samples[f as usize * ch]);
                }
            }
        }
        before.add(&block.samples);
        if let Some(c) = cascade.as_mut() {
            let mut samples = block.samples;
            let e0 = Instant::now();
            c.process_interleaved(&mut samples, ch);
            eq_time += e0.elapsed();
            after.add(&samples);
        }
    }
    let decode_time = t_decode.elapsed().saturating_sub(std::time::Duration::from_secs_f64(opts.stall.unwrap_or(0.0)));
    let decoded = frames as f64 / rate;
    let diff = decoded - expected;
    println!(
        "  decoded {decoded:.3} s vs track {expected:.3} s: {diff:+.3} s {}",
        if diff.abs() <= 1.0 { "OK" } else { "MISMATCH" }
    );
    println!(
        "  first frame {}, decode errors {}, links re-signed {}x",
        first_start.unwrap_or(0),
        source.decode_errors,
        source.resign_count()
    );
    println!("  before EQ: {}", before.describe());
    if let Some(p) = &eq {
        println!("  after  EQ ({}, preamp {:+.1} dB): {}", p.name, p.preamp_db, after.describe());
        println!(
            "    EQ cost {:.1} ms ({:.0}x realtime)",
            eq_time.as_secs_f64() * 1000.0,
            decoded / eq_time.as_secs_f64().max(1e-9)
        );
    }
    println!(
        "  time: {:.2} s total, {:.2} s waiting on network, {:.0}x realtime overall, {:.0}x excluding network",
        t0.elapsed().as_secs_f64() - opts.stall.unwrap_or(0.0),
        source.fetch_wait.as_secs_f64(),
        decoded / decode_time.as_secs_f64(),
        decoded / (decode_time - source.fetch_wait.min(decode_time)).as_secs_f64().max(1e-9)
    );
    let ok_duration = diff.abs() <= 1.0;

    let ok_seek = match seek {
        Some(s) => check_seek(resolver, &track, transcoding, s, rate, &reference)?,
        None => true,
    };
    if ok_duration && ok_seek {
        println!("PASS");
        Ok(())
    } else {
        Err("FAIL".into())
    }
}

fn check_seek(
    resolver: &Arc<StreamResolver>,
    track: &Track,
    transcoding: Option<Transcoding>,
    seconds: f64,
    rate: f64,
    reference: &[f32],
) -> Result<bool, String> {
    let mut source: HlsSource = open_track_with(resolver, track, transcoding).map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    let landed = source.seek(seconds).map_err(|e| e.to_string())?;
    let mut got: Vec<f32> = Vec::new();
    let mut first_block_start = None;
    let mut first_latency = None;
    while got.len() < WINDOW {
        let Some(block) = source.next_block().map_err(|e| e.to_string())? else { break };
        first_latency.get_or_insert(t0.elapsed());
        first_block_start.get_or_insert(block.start);
        got.extend(block.samples.iter().step_by(block.channels).take(WINDOW - got.len()));
    }
    let start = first_block_start.unwrap_or(0) as f64 / rate;
    println!(
        "  seek {seconds:.3} s: landed {landed:.6} s, first output frame at {start:.6} s, first audio after {:.0} ms",
        first_latency.unwrap_or_default().as_secs_f64() * 1000.0
    );
    // Best alignment of the seeked audio inside the linear decode (lag 0 = exact).
    if reference.len() < WINDOW + MAX_LAG as usize || got.len() < WINDOW {
        println!("  seek check: not enough audio to compare (near the end?)");
        return Ok(got.len() == WINDOW || (seconds * rate) as usize >= reference.len());
    }
    let center = MAX_LAG as usize;
    let max_diff_at = |lag: i64| {
        let o = (center as i64 + lag) as usize;
        got.iter().zip(&reference[o..o + WINDOW]).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max)
    };
    let exact = max_diff_at(0);
    let energy = got.iter().map(|x| x.abs()).fold(0f32, f32::max);
    let (best_lag, best) =
        (-MAX_LAG..=MAX_LAG).map(|l| (l, max_diff_at(l))).min_by(|a, b| a.1.total_cmp(&b.1)).unwrap_or((0, f32::MAX));
    println!(
        "  seek accuracy: max |seeked - linear| at lag 0 = {exact:.2e} (signal peak {energy:.3}); best lag {best_lag} frames ({:.2} ms) diff {best:.2e}",
        best_lag as f64 / rate * 1000.0
    );
    let ok = best_lag == 0 && exact < 1e-3 && (start - seconds).abs() < 1.0 / rate * 2.0;
    println!("  seek {}", if ok { "sample-exact OK" } else { "INEXACT" });
    Ok(ok)
}
