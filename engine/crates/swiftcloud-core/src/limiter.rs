//! Output limiter: a look-ahead peak limiter after the EQ and volume, so boosts don't
//! clip the converter (Bass Boost has no preamp cut: +9 dB at 65 Hz takes loud
//! masters to about +6 dBFS; volume above 1 amplifies too). Built to be inaudible
//! until it's needed:
//!
//! - The gain is exactly 1.0 unless a peak above the ceiling is coming, so everything
//!   quieter passes bit-identical, only delayed by the look-ahead (~2 ms).
//! - Peaks are seen ahead of time. Each frame's required gain (ceiling / peak) uses
//!   the sample peak and inter-sample estimates (4x Catmull-Rom between samples, a
//!   cheap "true peak"); a sliding minimum holds it, and a moving average as long as
//!   the look-ahead turns it into a ramp that has reached the target by the time the
//!   peak leaves the delay line. No hard clipping is needed for that guarantee (a
//!   final clamp only catches float rounding).
//! - Release is exponential (100 ms) after a short hold, so steady loud bass is
//!   turned down evenly instead of pumping per cycle.
//! - One gain for both channels: the stereo image doesn't shift.
//! - Allocation-free per call: every buffer is sized for the rate at construction.
//!   Non-finite input is replaced by silence; the release snaps to exactly 1.0, so
//!   nothing lingers as a denormal.

/// Default ceiling, dBFS (headroom for the converter's own reconstruction).
pub const DEFAULT_CEILING_DB: f32 = -1.0;
/// Look-ahead (the gain's attack ramp), seconds.
const LOOKAHEAD: f64 = 0.002;
/// The required gain is held this long beyond the look-ahead, seconds.
const HOLD: f64 = 0.005;
/// Release time constant, seconds.
const RELEASE: f64 = 0.1;

fn ramp_frames(rate: u32) -> usize {
    ((f64::from(rate) * LOOKAHEAD).round() as usize).max(1)
}

/// Frames the limiter delays audio by at `rate` (look-ahead + 1: inter-sample peaks
/// between two samples are seen one frame after the second one).
pub fn latency_frames(rate: u32) -> usize {
    ramp_frames(rate) + 1
}

/// Catmull-Rom between `b` and `c` at `t` in 0…1.
fn catmull(a: f32, b: f32, c: f32, d: f32, t: f32) -> f32 {
    let t2 = t * t;
    0.5 * (2.0 * b + (c - a) * t + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2 + (3.0 * (b - c) + d - a) * t2 * t)
}

/// Stereo look-ahead limiter. One per output stream (it keeps the look-ahead).
pub struct Limiter {
    enabled: bool,
    ceiling: f32,
    /// Interleaved stereo delay line, `latency_frames` long.
    delay: Vec<f32>,
    delay_at: usize,
    /// Last three input frames per channel (inter-sample estimate).
    history: [[f32; 3]; 2],
    /// Sliding minimum of the required gain over `hold` frames: a monotonic deque
    /// (ring buffer) of (frame, gain).
    wedge: Vec<(u64, f32)>,
    wedge_head: usize,
    wedge_len: usize,
    hold: usize,
    /// Moving average of the held gain (the ramp).
    ramp: Vec<f32>,
    ramp_at: usize,
    ramp_sum: f64,
    /// Entries of `ramp` below 1.0: at 0 the average is exactly 1.0.
    ramp_below: usize,
    /// f64: near 1.0 a release step is below f32's resolution and would stall.
    gain: f64,
    release: f64,
    frame: u64,
    /// Consecutive silent input frames (idle detection).
    quiet: usize,
    min_gain: f32,
}

impl Limiter {
    pub fn new(rate: u32) -> Self {
        Self::with_ceiling(rate, DEFAULT_CEILING_DB)
    }

    pub fn with_ceiling(rate: u32, ceiling_db: f32) -> Self {
        let ramp = ramp_frames(rate);
        // The hold must cover the delay plus one frame (see the module docs' guarantee).
        let hold = ramp + 2 + (f64::from(rate) * HOLD).round() as usize;
        Self {
            enabled: true,
            ceiling: 10f32.powf(ceiling_db / 20.0),
            delay: vec![0.0; latency_frames(rate) * 2],
            delay_at: 0,
            history: [[0.0; 3]; 2],
            wedge: vec![(0, 1.0); hold + 1],
            wedge_head: 0,
            wedge_len: 0,
            hold,
            ramp: vec![1.0; ramp],
            ramp_at: 0,
            ramp_sum: ramp as f64,
            ramp_below: 0,
            gain: 1.0,
            release: 1.0 - (-1.0 / (RELEASE * f64::from(rate))).exp(),
            frame: 0,
            quiet: usize::MAX / 2,
            min_gain: 1.0,
        }
    }

    pub fn ceiling(&self) -> f32 {
        self.ceiling
    }

    pub fn latency_frames(&self) -> usize {
        self.delay.len() / 2
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Off, audio still runs through the delay line (gain fixed at 1), so switching
    /// never skips or repeats anything.
    pub fn set_enabled(&mut self, on: bool) {
        if on && !self.enabled {
            self.reset_detector();
        }
        self.enabled = on;
    }

    /// Nothing in the delay line and no gain reduction: processing silence would
    /// output silence (callers can skip it).
    pub fn is_idle(&self) -> bool {
        self.quiet >= self.latency_frames() && self.gain == 1.0 && self.ramp_below == 0
    }

    /// The delay line holds only silence: everything put in has come out (the gain may
    /// still be recovering).
    pub fn is_drained(&self) -> bool {
        self.quiet >= self.latency_frames()
    }

    /// Drops the look-ahead (the audio it holds is discarded, like a flushed queue).
    pub fn clear(&mut self) {
        self.delay.fill(0.0);
        self.quiet = usize::MAX / 2;
        self.reset_detector();
    }

    /// Lowest gain applied since the last call (1.0: no reduction).
    pub fn take_min_gain(&mut self) -> f32 {
        std::mem::replace(&mut self.min_gain, self.gain as f32)
    }

    fn reset_detector(&mut self) {
        self.history = [[0.0; 3]; 2];
        self.wedge_len = 0;
        self.ramp.fill(1.0);
        self.ramp_sum = self.ramp.len() as f64;
        self.ramp_below = 0;
        self.gain = 1.0;
    }

    /// Limits interleaved stereo in place (output delayed by `latency_frames`).
    pub fn process(&mut self, stereo: &mut [f32]) {
        for frame in stereo.chunks_exact_mut(2) {
            let (l, r) = self.step(frame[0], frame[1]);
            frame[0] = l;
            frame[1] = r;
        }
    }

    fn step(&mut self, l: f32, r: f32) -> (f32, f32) {
        let l = if l.is_finite() { l } else { 0.0 };
        let r = if r.is_finite() { r } else { 0.0 };
        if l == 0.0 && r == 0.0 {
            self.quiet = self.quiet.saturating_add(1);
        } else {
            self.quiet = 0;
        }
        if self.enabled {
            self.detect(l, r);
        }
        let i = self.delay_at;
        let (out_l, out_r) = (self.delay[i], self.delay[i + 1]);
        self.delay[i] = l;
        self.delay[i + 1] = r;
        self.delay_at = (i + 2) % self.delay.len();
        if !self.enabled || self.gain == 1.0 {
            return (out_l, out_r);
        }
        let (c, g) = (self.ceiling, self.gain as f32);
        ((out_l * g).clamp(-c, c), (out_r * g).clamp(-c, c))
    }

    /// Updates the gain for the frame now entering the delay line.
    fn detect(&mut self, l: f32, r: f32) {
        let mut peak = l.abs().max(r.abs());
        for (ch, x) in [l, r].into_iter().enumerate() {
            let [a, b, c] = self.history[ch];
            // Between the previous two samples (needs the current one as the 4th point).
            for t in [0.25, 0.5, 0.75] {
                peak = peak.max(catmull(a, b, c, x, t).abs());
            }
            self.history[ch] = [b, c, x];
        }
        let need = if peak > self.ceiling { self.ceiling / peak } else { 1.0 };
        // Sliding minimum over `hold` frames.
        let cap = self.wedge.len();
        while self.wedge_len > 0 && self.wedge[(self.wedge_head + self.wedge_len - 1) % cap].1 >= need {
            self.wedge_len -= 1;
        }
        self.wedge[(self.wedge_head + self.wedge_len) % cap] = (self.frame, need);
        self.wedge_len += 1;
        while self.wedge[self.wedge_head].0 + self.hold as u64 <= self.frame {
            self.wedge_head = (self.wedge_head + 1) % cap;
            self.wedge_len -= 1;
        }
        self.frame += 1;
        let held = self.wedge[self.wedge_head].1;
        // Moving average: a linear ramp down to `held` over the look-ahead.
        let old = std::mem::replace(&mut self.ramp[self.ramp_at], held);
        self.ramp_at = (self.ramp_at + 1) % self.ramp.len();
        self.ramp_below = self.ramp_below + usize::from(held < 1.0) - usize::from(old < 1.0);
        let target = if self.ramp_below == 0 {
            self.ramp_sum = self.ramp.len() as f64; // exact again (no drift)
            1.0
        } else {
            self.ramp_sum += f64::from(held) - f64::from(old);
            self.ramp_sum / self.ramp.len() as f64
        };
        self.gain = if target <= self.gain {
            target
        } else if target == 1.0 && self.gain > 1.0 - 1e-6 {
            1.0
        } else {
            self.gain + (target - self.gain) * self.release
        };
        self.min_gain = self.min_gain.min(self.gain as f32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn sine(freq: f64, amplitude: f64, frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let x = (amplitude * (2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(RATE)).sin()) as f32;
                [x, x * 0.8]
            })
            .collect()
    }

    /// Peak of the band-limited reconstruction (8x, windowed sinc): the "true peak".
    fn true_peak(stereo: &[f32]) -> f32 {
        let left: Vec<f32> = stereo.iter().step_by(2).copied().collect();
        let taps = 32i64;
        let mut peak = 0f32;
        for i in taps as usize..left.len() - taps as usize {
            for k in 0..8 {
                let t = i as f64 + f64::from(k) / 8.0;
                let mut acc = 0.0;
                for j in -taps..=taps {
                    let n = i as i64 + j;
                    let x = t - n as f64;
                    let sinc =
                        if x == 0.0 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
                    let w = 0.5 + 0.5 * (std::f64::consts::PI * x / (taps as f64 + 1.0)).cos();
                    acc += f64::from(left[n as usize]) * sinc * w;
                }
                peak = peak.max(acc.abs() as f32);
            }
        }
        peak
    }

    fn db(x: f32) -> f32 {
        20.0 * x.log10()
    }

    #[test]
    fn loud_signals_stay_under_the_ceiling() {
        for freq in [65.0, 1000.0, 9000.0] {
            let mut lim = Limiter::new(RATE);
            let input = sine(freq, 2.0, RATE as usize); // +6 dBFS
            let mut out = input.clone();
            // Odd-sized calls, like callbacks.
            for chunk in out.chunks_mut(2 * 333) {
                lim.process(chunk);
            }
            let settle = lim.latency_frames() * 2;
            let peak = out[settle..].iter().fold(0f32, |m, x| m.max(x.abs()));
            let tp = true_peak(&out[RATE as usize..]); // second half: steady state
            let reduction = -db(lim.take_min_gain());
            eprintln!(
                "{freq} Hz at +6 dBFS: sample peak {:.3} dBFS, true peak {:.3} dBFS, gain reduction {reduction:.2} dB",
                db(peak),
                db(tp)
            );
            assert!(peak <= lim.ceiling() * (1.0 + 1e-6), "{freq} Hz: peak {peak}");
            assert!(db(tp) < DEFAULT_CEILING_DB + 0.5, "{freq} Hz: true peak {} dBFS", db(tp));
            // Not over-limited: the steady level sits close to the ceiling.
            assert!(db(peak) > DEFAULT_CEILING_DB - 1.0, "{freq} Hz: {}", db(peak));
        }
    }

    #[test]
    fn sudden_peaks_are_caught_ahead() {
        // -20 dBFS, then a jump to +6 dBFS at a non-zero phase, then a lone +12 dBFS
        // sample: the look-ahead has the gain down before each arrives.
        let mut input = sine(1000.0, 0.1, 10_000);
        input.extend(sine(1000.0, 2.0, 10_000).iter().skip(2 * 12));
        input.extend(vec![0.0; 2 * 5_000]);
        let at = input.len() / 2 - 2_500;
        input[at * 2] = 4.0;
        input[at * 2 + 1] = -4.0;
        let mut lim = Limiter::new(RATE);
        let mut out = input.clone();
        lim.process(&mut out);
        let peak = out.iter().fold(0f32, |m, x| m.max(x.abs()));
        let d = lim.latency_frames();
        eprintln!("step and impulse: output peak {:.3} dBFS (ceiling {DEFAULT_CEILING_DB})", db(peak));
        assert!(peak <= lim.ceiling() * (1.0 + 1e-6), "{peak}");
        // The gain starts down when the jump enters the look-ahead: everything before
        // it comes out untouched.
        let before = &input[..(10_000 - d) * 2];
        assert!(out[d * 2..10_000 * 2].iter().zip(before).all(|(a, b)| a.to_bits() == b.to_bits()));
    }

    #[test]
    fn quiet_signals_pass_bit_identical() {
        let mut lim = Limiter::new(RATE);
        let d = lim.latency_frames();
        // -6 dBFS tones plus a deterministic noise burst, all below the ceiling.
        let mut input = sine(441.0, 0.5, 30_000);
        input.extend(sine(15_000.0, 0.5, 10_000));
        let mut seed = 0x1234_5678u32;
        input.extend((0..20_000).map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (f64::from(seed) / f64::from(u32::MAX) - 0.5) as f32 * 0.6
        }));
        let mut out = input.clone();
        lim.process(&mut out);
        assert!(out[..d * 2].iter().all(|&x| x == 0.0));
        assert!(out[d * 2..].iter().zip(&input).all(|(a, b)| a.to_bits() == b.to_bits()), "not bit-identical");
        assert_eq!(lim.take_min_gain(), 1.0);
        // Off, even loud audio is only delayed.
        let mut off = Limiter::new(RATE);
        off.set_enabled(false);
        let loud = sine(65.0, 2.0, 10_000);
        let mut out = loud.clone();
        off.process(&mut out);
        assert!(out[d * 2..].iter().zip(&loud).all(|(a, b)| a.to_bits() == b.to_bits()));
    }

    #[test]
    fn silence_and_garbage_stay_clean() {
        let mut lim = Limiter::new(RATE);
        let mut out = vec![0f32; 96_000];
        lim.process(&mut out);
        assert!(out.iter().all(|&x| x == 0.0) && lim.is_idle());
        // A loud burst, then a long silence: the gain recovers to exactly 1.0, with no
        // denormals on the way.
        let mut burst = sine(65.0, 4.0, 4_800);
        burst.extend(vec![0f32; 2 * 4 * RATE as usize]);
        let mut seen_subnormal = false;
        for chunk in burst.chunks_mut(512) {
            lim.process(chunk);
            seen_subnormal |= chunk.iter().any(|x| x.is_subnormal()) || lim.gain.is_subnormal();
        }
        assert!(!seen_subnormal);
        assert_eq!(lim.gain, 1.0);
        assert!(lim.is_idle());
        // NaN/inf in, finite out.
        let mut bad = vec![f32::NAN, 1.0, f32::INFINITY, -0.5, 0.25, f32::NEG_INFINITY];
        bad.extend(vec![0.0; 1000]);
        lim.process(&mut bad);
        assert!(bad.iter().all(|x| x.is_finite()));
    }

    #[test]
    fn switching_on_mid_stream_is_seamless() {
        let mut lim = Limiter::new(RATE);
        lim.set_enabled(false);
        let input = sine(441.0, 0.5, 20_000);
        let mut out = input.clone();
        let (a, b) = out.split_at_mut(10_000);
        lim.process(a);
        lim.set_enabled(true);
        lim.process(b);
        let d = lim.latency_frames() * 2;
        assert!(out[d..].iter().zip(&input).all(|(x, y)| x.to_bits() == y.to_bits()));
    }
}
