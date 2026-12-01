//! Speed and tuning: a stage between the ring and the equalizer, on the audio thread (it
//! allocates nothing once made).
//!
//! Two steps. WSOLA changes the tempo and leaves the pitch: stretches of the input are laid
//! over each other where they match best, so most joins are the input going on as it was.
//! Then a windowed sinc reads the result faster or slower, which moves pitch and tempo
//! together. Speed `s` at pitch `p` is a tempo of `s / p` read at `p`; when the two are the
//! same (a tape's speed) there is nothing to stretch and only the reading is left.

/// A song is taken to be tuned to this.
pub const CONCERT_A: f64 = 440.0;
pub const SPEED: (f64, f64) = (0.5, 2.0);
pub const TUNING: (f64, f64) = (415.0, 466.0);

/// How playback is changed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    pub speed: f64,
    /// What A is, Hz.
    pub a: f64,
    /// Another speed leaves the pitch.
    pub keep_pitch: bool,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning { speed: 1.0, a: CONCERT_A, keep_pitch: true }
    }
}

impl Tuning {
    pub fn clamped(self) -> Self {
        let within = |v: f64, (lo, hi): (f64, f64), or: f64| if v.is_finite() { v.clamp(lo, hi) } else { or };
        Tuning { speed: within(self.speed, SPEED, 1.0), a: within(self.a, TUNING, CONCERT_A), ..self }
    }

    /// The speed is this much the original's, the pitch that much.
    pub fn ratios(self) -> (f64, f64) {
        let t = self.clamped();
        let pitch = t.a / CONCERT_A;
        (t.speed, if t.keep_pitch { pitch } else { pitch * t.speed })
    }

    pub fn is_neutral(self) -> bool {
        self.ratios() == (1.0, 1.0)
    }
}

const TAPS: usize = 32;
const HALF: usize = TAPS / 2;
const PHASES: usize = 256;
/// Reading faster than 1 folds what is above the new limit back down: each table stops short
/// of it. The smallest that covers the pitch is used.
const CUTOFFS: [f64; 7] = [1.0, 1.03, 1.07, 1.15, 1.3, 1.6, 2.2];

fn sinc_table(cutoff: f64) -> Vec<f32> {
    let mut table = Vec::with_capacity((PHASES + 1) * TAPS);
    for phase in 0..=PHASES {
        let frac = phase as f64 / PHASES as f64;
        let row: Vec<f64> = (0..TAPS)
            .map(|i| {
                // Tap HALF - 1 is the frame at or before the place read.
                let x = i as f64 - (HALF as f64 - 1.0) - frac;
                let w = x / HALF as f64;
                let window = if w.abs() >= 1.0 { 0.0 } else { bessel(8.0 * (1.0 - w * w).sqrt()) / bessel(8.0) };
                let s = std::f64::consts::PI * x / cutoff;
                (if s.abs() < 1e-9 { 1.0 } else { s.sin() / s }) * window
            })
            .collect();
        let sum: f64 = row.iter().sum();
        table.extend(row.iter().map(|v| (v / sum) as f32));
    }
    table
}

/// The modified Bessel function I₀ (the Kaiser window's).
fn bessel(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..40 {
        term *= (x / (2.0 * f64::from(k))).powi(2);
        sum += term;
    }
    sum
}

/// Stereo interleaved throughout; counts are frames.
pub struct Tempo {
    rate: f64,
    speed: f64,
    pitch: f64,
    tables: Vec<Vec<f32>>,
    input: Vec<f32>,
    /// Where in `input` the next stretch nominally begins: the end of what was put out.
    at: f64,
    /// What follows the last stretch, to be faded into the next one.
    tail: Vec<f32>,
    /// Stretched, not read yet (HALF - 1 frames before the reading place are kept).
    out: Vec<f32>,
    read: f64,
    /// Silence pushed behind the end of the stream.
    padding: usize,
}

impl Tempo {
    pub fn new(rate: u32) -> Self {
        let rate = f64::from(rate.max(8_000));
        let room = (rate * 0.8) as usize * 2;
        let mut t = Tempo {
            rate,
            speed: 1.0,
            pitch: 1.0,
            tables: CUTOFFS.iter().map(|c| sinc_table(*c)).collect(),
            input: Vec::with_capacity(room),
            at: 0.0,
            tail: Vec::with_capacity(room / 4),
            out: Vec::with_capacity(room),
            read: 0.0,
            padding: 0,
        };
        t.reset();
        t
    }

    pub fn set(&mut self, speed: f64, pitch: f64) {
        (self.speed, self.pitch) = (speed, pitch);
    }

    pub fn is_neutral(&self) -> bool {
        self.speed == 1.0 && self.pitch == 1.0
    }

    /// Forgets the audio in it.
    pub fn reset(&mut self) {
        self.input.clear();
        self.tail.clear();
        self.out.clear();
        self.out.resize((HALF - 1) * 2, 0.0);
        self.read = (HALF - 1) as f64;
        self.at = 0.0;
        self.padding = 0;
    }

    /// Input frames that were pushed and aren't heard yet.
    pub fn held(&self) -> usize {
        let stretched = (self.out.len() / 2) as f64 - self.read;
        let held = (self.input.len() / 2) as f64 - self.at + stretched * self.tempo();
        (held.round().max(0.0) as usize).saturating_sub(self.padding)
    }

    fn tempo(&self) -> f64 {
        self.speed / self.pitch
    }

    pub fn push(&mut self, stereo: &[f32]) {
        self.input.extend_from_slice(stereo);
    }

    /// Silence behind the last audio, so the rest of it comes out.
    pub fn pad(&mut self, frames: usize) {
        self.input.resize(self.input.len() + frames * 2, 0.0);
        self.padding += frames;
    }

    /// Fills `to` as far as the input goes; the frames written.
    pub fn pull(&mut self, to: &mut [f32]) -> usize {
        let mut done = 0;
        loop {
            done += self.read_out(&mut to[done * 2..]);
            if done * 2 >= to.len() || !self.stretch() {
                return done;
            }
        }
    }

    fn read_out(&mut self, to: &mut [f32]) -> usize {
        let have = self.out.len() / 2;
        let table = CUTOFFS.iter().position(|c| *c >= self.pitch).unwrap_or(CUTOFFS.len() - 1);
        let table = &self.tables[table];
        let mut done = 0;
        for frame in to.chunks_exact_mut(2) {
            let i = self.read as usize;
            if i + HALF >= have {
                break;
            }
            let frac = self.read - i as f64;
            if self.pitch == 1.0 && frac == 0.0 {
                frame.copy_from_slice(&self.out[i * 2..i * 2 + 2]);
            } else {
                let phase = frac * PHASES as f64;
                let (row, mix) = (phase as usize, phase.fract() as f32);
                let (a, b) = (&table[row * TAPS..(row + 1) * TAPS], &table[(row + 1) * TAPS..(row + 2) * TAPS]);
                let from = &self.out[(i + 1 - HALF) * 2..(i + 1 + HALF) * 2];
                let (mut l, mut r) = (0.0f32, 0.0f32);
                for ((s, a), b) in from.chunks_exact(2).zip(a).zip(b) {
                    let k = a + (b - a) * mix;
                    l += s[0] * k;
                    r += s[1] * k;
                }
                frame.copy_from_slice(&[l, r]);
            }
            self.read += self.pitch;
            done += 1;
        }
        // What was read goes, except what the next frames still look back on.
        let gone = (self.read as usize).min(have).saturating_sub(HALF - 1);
        self.out.drain(..gone * 2);
        self.read -= gone as f64;
        done
    }

    /// One more stretch of the input goes out; false when there isn't enough of it.
    fn stretch(&mut self) -> bool {
        let tempo = self.tempo();
        if self.tail.is_empty() && (tempo - 1.0).abs() < 1e-9 {
            // Nothing to stretch, and nothing begun.
            let from = self.at as usize * 2;
            let n = (self.input.len() - from).min(4096);
            self.out.extend_from_slice(&self.input[from..from + n]);
            self.input.drain(..from + n);
            self.at = 0.0;
            return n > 0;
        }
        let frames = |ms: f64| (self.rate * ms / 1000.0) as usize;
        // Shorter at high speeds, where each stretch skips more.
        let window = frames(if tempo > 1.25 { 45.0 } else { 70.0 });
        let overlap = frames(10.0);
        let reach = frames(12.0);
        let nominal = self.at.round() as usize;
        if nominal + reach + window > self.input.len() / 2 {
            return false;
        }
        let begin = if self.tail.is_empty() { nominal } else { self.best(nominal, reach, overlap) };
        let part = &self.input[begin * 2..(begin + window) * 2];
        let len = self.tail.len() / 2;
        for (i, (f, t)) in part.chunks_exact(2).zip(self.tail.chunks_exact(2)).enumerate() {
            let k = (i as f32 + 0.5) / len as f32;
            self.out.push(t[0] + (f[0] - t[0]) * k);
            self.out.push(t[1] + (f[1] - t[1]) * k);
        }
        self.out.extend_from_slice(&part[len * 2..(window - overlap) * 2]);
        self.tail.clear();
        self.tail.extend_from_slice(&part[(window - overlap) * 2..]);
        self.at += tempo * (window - overlap) as f64;
        // Kept as far back as the next one may look.
        let gone = (self.at.round() as usize).saturating_sub(reach + 1).min(self.input.len() / 2);
        self.input.drain(..gone * 2);
        self.at -= gone as f64;
        true
    }

    /// Where around `nominal` the input is most like the tail.
    fn best(&self, nominal: usize, reach: usize, overlap: usize) -> usize {
        // Coarse first, on every few frames, then frame by frame around the best.
        let step = ((self.rate / 12_000.0) as usize).max(1);
        let score = |at: usize, skip: usize| -> f32 {
            let part = &self.input[at * 2..(at + overlap) * 2];
            let (mut dot, mut energy) = (0.0f32, 1e-9f32);
            for (a, b) in part.chunks_exact(2 * skip).zip(self.tail.chunks_exact(2 * skip)) {
                dot += a[0] * b[0] + a[1] * b[1];
                energy += a[0] * a[0] + a[1] * a[1];
            }
            dot / energy.sqrt()
        };
        let pick = |range: std::ops::RangeInclusive<usize>, by: usize, skip: usize, or: usize| {
            let mut best = (or, f32::MIN);
            for at in range.step_by(by) {
                let s = score(at, skip);
                if s > best.1 {
                    best = (at, s);
                }
            }
            best.0
        };
        let low = nominal.saturating_sub(reach);
        let rough = pick(low..=nominal + reach, step, step, nominal);
        pick(rough.saturating_sub(step).max(low)..=(rough + step).min(nominal + reach), 1, 1, rough)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// `input` through a stage, in callback-sized pieces, with the tail pushed out.
    fn run(input: &[f32], speed: f64, pitch: f64) -> Vec<f32> {
        let mut t = Tempo::new(RATE);
        t.set(speed, pitch);
        let caps = (t.input.capacity(), t.out.capacity(), t.tail.capacity());
        let (mut out, mut fed) = (Vec::new(), 0);
        let mut buf = [0.0; 512 * 2];
        loop {
            let n = t.pull(&mut buf);
            out.extend_from_slice(&buf[..n * 2]);
            if n == 512 {
                continue;
            }
            if fed < input.len() {
                let len = (input.len() - fed).min(1024 * 2);
                t.push(&input[fed..fed + len]);
                fed += len;
            } else if t.held() > 0 {
                t.pad(512);
            } else {
                break;
            }
        }
        assert_eq!(caps, (t.input.capacity(), t.out.capacity(), t.tail.capacity()), "nothing is allocated");
        out
    }

    fn tone(hz: f64, seconds: f64) -> Vec<f32> {
        (0..(seconds * f64::from(RATE)) as usize)
            .flat_map(|i| {
                let v = ((i as f64 * hz / f64::from(RATE) * std::f64::consts::TAU).sin() * 0.5) as f32;
                [v, -v]
            })
            .collect()
    }

    /// The frequency in the middle of it, by its rising zero crossings.
    fn pitch_of(stereo: &[f32]) -> f64 {
        let left: Vec<f32> = stereo.chunks_exact(2).map(|f| f[0]).collect();
        let mid = &left[left.len() / 4..left.len() * 3 / 4];
        let ups: Vec<f64> = mid
            .windows(2)
            .enumerate()
            .filter(|(_, w)| w[0] < 0.0 && w[1] >= 0.0)
            .map(|(i, w)| i as f64 + f64::from(-w[0] / (w[1] - w[0])))
            .collect();
        (ups.len() - 1) as f64 / (ups[ups.len() - 1] - ups[0]) * f64::from(RATE)
    }

    #[test]
    fn a_440_tuned_to_432_is_432_and_as_long() {
        let input = tone(440.0, 6.0);
        let (speed, pitch) = Tuning { a: 432.0, ..Default::default() }.ratios();
        let out = run(&input, speed, pitch);
        assert!((pitch_of(&out) - 432.0).abs() < 0.15, "{}", pitch_of(&out));
        let off = out.len() as f64 / input.len() as f64 - 1.0;
        assert!(off.abs() < 0.02, "{off}");
        // No clicks: nothing steeper than the tone itself.
        let steepest = 0.5 * 432.0 / f64::from(RATE) * std::f64::consts::TAU;
        let body = &out[2000..out.len() - 12_000];
        for w in body.chunks_exact(2).map(|f| f[0]).collect::<Vec<_>>().windows(2) {
            assert!(f64::from((w[1] - w[0]).abs()) < steepest * 1.5);
        }
        let rms = (body.iter().map(|s| f64::from(s * s)).sum::<f64>() / body.len() as f64).sqrt();
        assert!((rms - 0.5 / 2f64.sqrt()).abs() < 0.01, "as loud: {rms}");
    }

    #[test]
    fn speed_keeps_the_pitch_or_takes_it_along() {
        let input = tone(500.0, 6.0);
        for speed in [0.5, 0.75, 1.25, 2.0] {
            for keep_pitch in [true, false] {
                let (s, p) = Tuning { speed, keep_pitch, ..Default::default() }.ratios();
                let out = run(&input, s, p);
                let want = if keep_pitch { 500.0 } else { 500.0 * speed };
                assert!((pitch_of(&out) - want).abs() < want * 0.004, "{speed} {keep_pitch}: {}", pitch_of(&out));
                let length = out.len() as f64 / input.len() as f64 * speed;
                assert!((length - 1.0).abs() < 0.03, "{speed} {keep_pitch}: {length}");
            }
        }
    }

    #[test]
    fn neutral_is_the_input_itself_even_after_a_change() {
        let mut seed = 1u32;
        let noise: Vec<f32> = (0..96_000)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as f32 / u32::MAX as f32 - 0.5) * 0.8
            })
            .collect();
        let out = run(&noise, 1.0, 1.0);
        assert!(out.len() >= noise.len() && out[..noise.len()] == noise[..]);
        // Stretching at a tempo of 1 only lays the input over itself.
        let mut t = Tempo::new(RATE);
        t.set(1.0, 1.0);
        t.tail.push(0.0);
        t.tail.push(0.0);
        t.push(&noise[..40_000]);
        let mut first = vec![0.0; 30_000];
        assert_eq!(t.pull(&mut first), 15_000);
        assert!(first[2..20_000] == noise[2..20_000]);
    }

    #[test]
    fn what_is_held_is_what_was_pushed_and_not_heard() {
        let input = tone(300.0, 3.0);
        for (speed, pitch) in [(1.0, 432.0 / 440.0), (1.5, 1.0), (0.5, 0.5)] {
            let mut t = Tempo::new(RATE);
            t.set(speed, pitch);
            let (mut pushed, mut heard) = (0usize, 0usize);
            let mut buf = [0.0; 1024];
            for chunk in input.chunks(2048) {
                t.push(chunk);
                pushed += chunk.len() / 2;
                loop {
                    let n = t.pull(&mut buf);
                    heard += n;
                    if n == 0 {
                        break;
                    }
                }
                let at = pushed as f64 - t.held() as f64;
                assert!((at - heard as f64 * speed).abs() < 60.0, "{speed}: {at} against {}", heard as f64 * speed);
            }
        }
    }

    #[test]
    fn any_setting_at_any_rate_is_safe() {
        for rate in [8_000, 44_100, 96_000, 192_000] {
            let mut t = Tempo::new(rate);
            let mut buf = vec![0.0; 2048];
            let mut k = 0u32;
            for (speed, a, keep_pitch) in
                [(f64::NAN, 0.0, true), (9.0, 999.0, false), (0.0, 1.0, false), (2.0, 466.0, true), (0.5, 415.0, true)]
            {
                let (s, p) = Tuning { speed, a, keep_pitch }.ratios();
                t.set(s, p);
                for _ in 0..200 {
                    if t.pull(&mut buf) < 1024 {
                        let block: Vec<f32> = (0..2048)
                            .map(|_| {
                                k = k.wrapping_mul(1664525).wrapping_add(1013904223);
                                k as f32 / u32::MAX as f32 - 0.5
                            })
                            .collect();
                        t.push(&block);
                    }
                    assert!(buf.iter().all(|s| s.is_finite() && s.abs() < 2.0));
                }
            }
            t.reset();
            assert_eq!(t.held(), 0);
        }
    }
}
