//! Parametric EQ: a port of CoreKit `Audio/Equalizer.swift` (model, RBJ biquad math,
//! real-time cascade). Numbers must match the Swift implementation exactly so presets
//! sound the same on every platform; the tests compare against values from CoreKit.

use std::f64::consts::PI;

/// Filter shape of one band.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BandKind {
    Peaking,
    LowShelf,
    HighShelf,
}

impl BandKind {
    pub fn title(self) -> &'static str {
        match self {
            BandKind::Peaking => "Bell",
            BandKind::LowShelf => "Low Shelf",
            BandKind::HighShelf => "High Shelf",
        }
    }
}

/// One parametric EQ band (RBJ "Audio EQ Cookbook" biquad).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqBand {
    pub kind: BandKind,
    /// Center (bell) or corner (shelf) frequency, Hz.
    pub frequency: f64,
    pub gain_db: f64,
    /// Bandwidth: higher is narrower. Shelves use it as slope (0.707 = no bump).
    pub q: f64,
}

impl EqBand {
    pub const FREQUENCY_RANGE: (f64, f64) = (20.0, 20_000.0);
    pub const GAIN_RANGE: (f64, f64) = (-15.0, 15.0);
    pub const Q_RANGE: (f64, f64) = (0.3, 8.0);

    pub const fn new(kind: BandKind, frequency: f64, gain_db: f64, q: f64) -> Self {
        Self { kind, frequency, gain_db, q }
    }

    pub fn clamped(self) -> Self {
        let c = |v: f64, r: (f64, f64)| v.max(r.0).min(r.1);
        Self {
            frequency: c(self.frequency, Self::FREQUENCY_RANGE),
            gain_db: c(self.gain_db, Self::GAIN_RANGE),
            q: c(self.q, Self::Q_RANGE),
            ..self
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct EqPreset {
    pub id: String,
    pub name: String,
    /// Gain applied before the bands; negative values leave headroom for boosts.
    pub preamp_db: f64,
    pub bands: Vec<EqBand>,
    pub is_built_in: bool,
}

impl EqPreset {
    pub fn new(id: &str, name: &str, preamp_db: f64, bands: Vec<EqBand>) -> Self {
        Self { id: id.into(), name: name.into(), preamp_db, bands, is_built_in: false }
    }

    pub fn is_flat(&self) -> bool {
        self.preamp_db.abs() < 0.01 && self.bands.iter().all(|b| b.gain_db.abs() < 0.01)
    }

    /// Same sound (ignores ids and name).
    pub fn sounds_like(&self, other: &EqPreset) -> bool {
        if (self.preamp_db - other.preamp_db).abs() >= 0.01 || self.bands.len() != other.bands.len() {
            return false;
        }
        self.bands.iter().zip(&other.bands).all(|(a, b)| {
            a.kind == b.kind
                && (a.frequency - b.frequency).abs() < 0.5
                && (a.gain_db - b.gain_db).abs() < 0.01
                && (a.q - b.q).abs() < 0.001
        })
    }

    /// "Auto" preamp (the app's Equalizer page): just enough headroom that the
    /// bands' peak boost can't clip, rounded up to 0.1 dB.
    pub fn auto_preamp_db(&self) -> f64 {
        let mut flat = self.clone();
        flat.preamp_db = 0.0;
        let peak = log_frequencies(400, EqBand::FREQUENCY_RANGE)
            .into_iter()
            .map(|f| response_db(&flat, f, 48_000.0))
            .fold(f64::NEG_INFINITY, f64::max);
        let peak = if peak.is_finite() { peak } else { 0.0 };
        // `+ 0.0` turns -0.0 (flat preset) into 0.0, like Swift's printout.
        -(peak.max(0.0) * 10.0).ceil() / 10.0 + 0.0
    }

    /// Copy with `preamp_db` set by [`auto_preamp_db`](Self::auto_preamp_db).
    pub fn with_auto_headroom(&self) -> Self {
        Self { preamp_db: self.auto_preamp_db(), ..self.clone() }
    }

    // MARK: Built-ins

    pub fn base() -> Self {
        Self { is_built_in: true, ..Self::new("builtin.base", "Base", 0.0, vec![]) }
    }

    /// A single bell at 65 Hz, +9 dB, moderate width (Q 0.9 ≈ 1.5 octaves), no preamp cut.
    pub fn bass_boost() -> Self {
        Self {
            is_built_in: true,
            ..Self::new("builtin.bass", "Bass Boost", 0.0, vec![EqBand::new(BandKind::Peaking, 65.0, 9.0, 0.9)])
        }
    }

    /// Between Bass Boost and Ambient: softer low lift, a little less mud, a touch of air.
    pub fn warm() -> Self {
        Self {
            is_built_in: true,
            ..Self::new(
                "builtin.warm",
                "Warm",
                -3.0,
                vec![
                    EqBand::new(BandKind::Peaking, 80.0, 3.5, 0.8),
                    EqBand::new(BandKind::Peaking, 350.0, -1.5, 1.0),
                    EqBand::new(BandKind::HighShelf, 10_000.0, 1.5, 0.707),
                ],
            )
        }
    }

    /// Open and airy: gentle low shelf, cleared mud and harshness, lifted top end.
    pub fn ambient() -> Self {
        Self {
            is_built_in: true,
            ..Self::new(
                "builtin.ambient",
                "Ambient",
                -3.5,
                vec![
                    EqBand::new(BandKind::LowShelf, 110.0, 2.0, 0.707),
                    EqBand::new(BandKind::Peaking, 400.0, -2.0, 1.0),
                    EqBand::new(BandKind::Peaking, 3_000.0, -2.5, 0.9),
                    EqBand::new(BandKind::HighShelf, 9_000.0, 3.5, 0.707),
                ],
            )
        }
    }

    pub fn built_ins() -> Vec<Self> {
        vec![Self::base(), Self::bass_boost(), Self::warm(), Self::ambient()]
    }

    /// Built-in by CLI-style name: `base`, `bass-boost`/`bass`, `warm`, `ambient`.
    pub fn built_in_named(name: &str) -> Option<Self> {
        let key: String = name.to_ascii_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        Self::built_ins().into_iter().find(|p| {
            let id = p.id.trim_start_matches("builtin.");
            let title: String = p.name.to_ascii_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
            key == id || key == title
        })
    }
}

// MARK: - Math

/// Normalized biquad coefficients (a0 == 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BiquadCoefficients {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl BiquadCoefficients {
    pub const IDENTITY: Self = Self { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };
}

/// RBJ cookbook coefficients for a band at `sample_rate`.
pub fn coefficients(band: &EqBand, sample_rate: f64) -> BiquadCoefficients {
    let f = band.frequency.min(sample_rate * 0.49);
    let a = 10f64.powf(band.gain_db / 40.0);
    let w0 = 2.0 * PI * f / sample_rate;
    let (cosw, sinw) = (w0.cos(), w0.sin());
    let alpha = sinw / (2.0 * band.q.max(0.05));
    let (b0, b1, b2, a0, a1, a2);
    match band.kind {
        BandKind::Peaking => {
            b0 = 1.0 + alpha * a;
            b1 = -2.0 * cosw;
            b2 = 1.0 - alpha * a;
            a0 = 1.0 + alpha / a;
            a1 = -2.0 * cosw;
            a2 = 1.0 - alpha / a;
        }
        BandKind::LowShelf => {
            let s = 2.0 * a.sqrt() * alpha;
            b0 = a * ((a + 1.0) - (a - 1.0) * cosw + s);
            b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cosw);
            b2 = a * ((a + 1.0) - (a - 1.0) * cosw - s);
            a0 = (a + 1.0) + (a - 1.0) * cosw + s;
            a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cosw);
            a2 = (a + 1.0) + (a - 1.0) * cosw - s;
        }
        BandKind::HighShelf => {
            let s = 2.0 * a.sqrt() * alpha;
            b0 = a * ((a + 1.0) + (a - 1.0) * cosw + s);
            b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cosw);
            b2 = a * ((a + 1.0) + (a - 1.0) * cosw - s);
            a0 = (a + 1.0) - (a - 1.0) * cosw + s;
            a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cosw);
            a2 = (a + 1.0) - (a - 1.0) * cosw - s;
        }
    }
    BiquadCoefficients { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: a1 / a0, a2: a2 / a0 }
}

/// Magnitude response of the whole preset (dB) at `frequency`.
pub fn response_db(preset: &EqPreset, frequency: f64, sample_rate: f64) -> f64 {
    let mut db = preset.preamp_db;
    let w = 2.0 * PI * frequency / sample_rate;
    let (c1, s1, c2, s2) = (w.cos(), w.sin(), (2.0 * w).cos(), (2.0 * w).sin());
    for band in &preset.bands {
        let k = coefficients(band, sample_rate);
        let (nr, ni) = (k.b0 + k.b1 * c1 + k.b2 * c2, -(k.b1 * s1 + k.b2 * s2));
        let (dr, di) = (1.0 + k.a1 * c1 + k.a2 * c2, -(k.a1 * s1 + k.a2 * s2));
        db += 10.0 * ((nr * nr + ni * ni) / (dr * dr + di * di).max(1e-30)).log10();
    }
    db
}

/// Log-spaced frequencies for drawing.
pub fn log_frequencies(count: usize, range: (f64, f64)) -> Vec<f64> {
    let (lo, hi) = (range.0.log10(), range.1.log10());
    let steps = count.saturating_sub(1).max(1) as f64;
    (0..count).map(|i| 10f64.powf(lo + (hi - lo) * i as f64 / steps)).collect()
}

// MARK: - Real-time filter

/// Cascade of biquads (transposed direct form II, double precision state) over
/// float channels. Allocation-free after `new`: safe for audio threads.
pub struct BiquadCascade {
    coeffs: [BiquadCoefficients; Self::MAX_BANDS],
    z1: [f64; Self::MAX_BANDS * Self::MAX_CHANNELS],
    z2: [f64; Self::MAX_BANDS * Self::MAX_CHANNELS],
    band_count: usize,
    gain: f32,
    sample_rate: f64,
}

impl BiquadCascade {
    pub const MAX_BANDS: usize = 12;
    pub const MAX_CHANNELS: usize = 8;

    pub fn new(sample_rate: f64) -> Self {
        Self {
            coeffs: [BiquadCoefficients::IDENTITY; Self::MAX_BANDS],
            z1: [0.0; Self::MAX_BANDS * Self::MAX_CHANNELS],
            z2: [0.0; Self::MAX_BANDS * Self::MAX_CHANNELS],
            band_count: 0,
            gain: 1.0,
            sample_rate,
        }
    }

    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    /// Recompute coefficients (cheap math, no allocation). Filter state is kept so
    /// preset changes don't click.
    pub fn configure(&mut self, preset: &EqPreset) {
        let bands = &preset.bands[..preset.bands.len().min(Self::MAX_BANDS)];
        self.band_count = bands.len();
        for (i, b) in bands.iter().enumerate() {
            self.coeffs[i] = coefficients(b, self.sample_rate);
        }
        self.gain = 10f64.powf(preset.preamp_db / 20.0) as f32;
    }

    /// True when processing would change nothing (no bands, unity gain).
    pub fn is_passthrough(&self) -> bool {
        self.band_count == 0 && self.gain == 1.0
    }

    pub fn reset(&mut self) {
        self.z1.fill(0.0);
        self.z2.fill(0.0);
    }

    /// Filter one channel's samples in place (non-interleaved, like the Swift tap).
    pub fn process(&mut self, samples: &mut [f32], channel: usize) {
        self.process_strided(samples, 0, 1, channel);
    }

    /// Filter channel `channel` of an interleaved buffer with `channels` channels.
    pub fn process_interleaved(&mut self, samples: &mut [f32], channels: usize) {
        for ch in 0..channels.min(Self::MAX_CHANNELS) {
            self.process_strided(samples, ch, channels, ch);
        }
    }

    fn process_strided(&mut self, samples: &mut [f32], start: usize, stride: usize, ch: usize) {
        if ch >= Self::MAX_CHANNELS {
            return;
        }
        let g = self.gain;
        if g != 1.0 {
            samples.iter_mut().skip(start).step_by(stride).for_each(|s| *s *= g);
        }
        for b in 0..self.band_count {
            let k = self.coeffs[b];
            let s = ch * Self::MAX_BANDS + b;
            let (mut s1, mut s2) = (self.z1[s], self.z2[s]);
            for sample in samples.iter_mut().skip(start).step_by(stride) {
                let x = f64::from(*sample);
                let y = k.b0 * x + s1;
                s1 = k.b1 * x - k.a1 * y + s2;
                s2 = k.b2 * x - k.a2 * y;
                *sample = y as f32;
            }
            // Flush denormals that creep in during silence.
            self.z1[s] = if s1.abs() < 1e-20 { 0.0 } else { s1 };
            self.z2[s] = if s2.abs() < 1e-20 { 0.0 } else { s2 };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol
    }

    // The Swift `eq` suite (CoreKitCLI runEQ), check for check.

    #[test]
    fn bass_boost_response() {
        let bass = EqPreset::bass_boost();
        let at65 = response_db(&bass, 65.0, 48_000.0) - bass.preamp_db;
        assert!(near(at65, 9.0, 0.05), "Bass Boost: +{at65:.2} dB at 65 Hz");
        let at1k = response_db(&bass, 1_000.0, 48_000.0) - bass.preamp_db;
        assert!(near(at1k, 0.0, 0.3), "Bass Boost: {at1k:.2} dB at 1 kHz (bell stays local)");
        let halfway = response_db(&bass, 65.0 * 2f64.powf(0.75), 48_000.0) - bass.preamp_db;
        assert!(halfway > 3.0 && halfway < 6.5, "Bass Boost: {halfway:.2} dB 3/4 octave up");
    }

    #[test]
    fn base_is_flat() {
        let base = EqPreset::base();
        assert!(log_frequencies(50, EqBand::FREQUENCY_RANGE).into_iter().all(|f| near(
            response_db(&base, f, 48_000.0),
            0.0,
            1e-9
        )));
    }

    #[test]
    fn ambient_and_warm_shapes() {
        let amb = EqPreset::ambient();
        assert!(response_db(&amb, 15_000.0, 48_000.0) > response_db(&amb, 3_000.0, 48_000.0) + 4.0);
        let bass = EqPreset::bass_boost();
        let at65 = response_db(&bass, 65.0, 48_000.0) - bass.preamp_db;
        let warm = EqPreset::warm();
        let warm_low = response_db(&warm, 70.0, 48_000.0) - warm.preamp_db;
        assert!(warm_low > 2.0 && warm_low < at65, "Warm low lift {warm_low:.1} dB");
    }

    /// Filter a sine through the real-time cascade in 512-frame blocks; gain in dB.
    fn dsp_gain_db(freq: f64, preset: &EqPreset) -> f64 {
        let (sr, n) = (48_000.0, 48_000usize);
        let mut f = BiquadCascade::new(sr);
        f.configure(preset);
        let mut buf: Vec<f32> = (0..n).map(|i| (2.0 * PI * freq * i as f64 / sr).sin() as f32).collect();
        for block in buf.chunks_mut(512) {
            f.process(block, 0);
        }
        let tail = &buf[n / 2..];
        let rms = (tail.iter().map(|&s| f64::from(s * s)).sum::<f64>() / tail.len() as f64).sqrt();
        20.0 * (rms / (1.0 / 2f64.sqrt())).log10()
    }

    #[test]
    fn dsp_gains() {
        let bass = EqPreset::bass_boost();
        let g65 = dsp_gain_db(65.0, &bass);
        assert!(near(g65, 9.0 + bass.preamp_db, 0.15), "DSP: 65 Hz sine {g65:+.2} dB");
        let g1k = dsp_gain_db(1_000.0, &bass);
        assert!(near(g1k, bass.preamp_db, 0.3), "DSP: 1 kHz sine {g1k:+.2} dB");
        assert!(near(dsp_gain_db(440.0, &EqPreset::base()), 0.0, 0.01), "DSP: Base passes audio untouched");
    }

    #[test]
    fn interleaved_matches_planar() {
        let preset = EqPreset::ambient();
        let n = 4096;
        let left: Vec<f32> = (0..n).map(|i| ((i * 7919) % 2000) as f32 / 1000.0 - 1.0).collect();
        let right: Vec<f32> = (0..n).map(|i| ((i * 104_729) % 2000) as f32 / 1000.0 - 1.0).collect();
        let mut planar = BiquadCascade::new(44_100.0);
        planar.configure(&preset);
        let (mut l, mut r) = (left.clone(), right.clone());
        for (bl, br) in l.chunks_mut(300).zip(r.chunks_mut(300)) {
            planar.process(bl, 0);
            planar.process(br, 1);
        }
        let mut inter: Vec<f32> = left.iter().zip(&right).flat_map(|(&a, &b)| [a, b]).collect();
        let mut cascade = BiquadCascade::new(44_100.0);
        cascade.configure(&preset);
        for block in inter.chunks_mut(600) {
            cascade.process_interleaved(block, 2);
        }
        for i in 0..n {
            assert_eq!(inter[2 * i], l[i]);
            assert_eq!(inter[2 * i + 1], r[i]);
        }
    }

    #[test]
    fn preset_helpers() {
        assert!(EqPreset::base().is_flat());
        assert!(!EqPreset::bass_boost().is_flat());
        let mut edited = EqPreset::bass_boost();
        edited.name = "Mine".into();
        assert!(edited.sounds_like(&EqPreset::bass_boost()));
        edited.bands[0].gain_db = 8.0;
        assert!(!edited.sounds_like(&EqPreset::bass_boost()));
        assert_eq!(EqPreset::built_in_named("bass-boost").unwrap().id, "builtin.bass");
        assert_eq!(EqPreset::built_in_named("Ambient").unwrap().id, "builtin.ambient");
        let wild = EqBand::new(BandKind::Peaking, 5.0, 40.0, 100.0).clamped();
        assert_eq!((wild.frequency, wild.gain_db, wild.q), (20.0, 15.0, 8.0));
        assert_eq!(EqPreset::base().auto_preamp_db(), 0.0);
    }

    // Reference values printed by CoreKit (EQMath.coefficients / responseDB /
    // the app's autoPreamp) with Swift's "%.17g", see `swift_reference` below.
    include!("eq_swift_reference.rs");
}
