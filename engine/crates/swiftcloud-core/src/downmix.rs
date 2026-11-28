//! Surround to stereo, for local files with more than two channels (5.1 FLAC/WAV/ALAC/AAC,
//! 7.1, quad…). The output path carries two channels, so every source with more is mixed down
//! as soon as it is decoded, before the resampler, the equalizer and the limiter see it.
//!
//! The mix is the usual ITU-R BS.775 one (also what ffmpeg and most players do):
//!
//! ```text
//! Lo = L + 0.7071·C + 0.7071·Ls          Ro = R + 0.7071·C + 0.7071·Rs
//! ```
//!
//! - Centre goes to both sides at -3 dB; surrounds (side or back pair) to their own side at -3 dB.
//! - The LFE channel is dropped (BS.775 does the same: it is a bass-management feed, and
//!   adding it would only muddy the stereo bass).
//! - A single rear centre (6.1, 4.0) goes to both sides at -6 dB, so it keeps the power one
//!   surround channel has. Left/right-of-centre and wide pairs (7.1 "wide") count as front
//!   left/right; height channels are folded in like surrounds (left to left, centre to both).
//! - Normalised: all coefficients are scaled by one common factor so the loudest output is the
//!   sum of the absolute coefficients of the busiest row (5.1: 1 / 2.414 = 0.414, -7.7 dB). That
//!   is the worst case (every channel at full scale with the same phase), so the result can
//!   never clip when the source didn't; the price is that a downmix is quieter than the
//!   channel it came from. The same factor on both sides keeps the balance. (The output
//!   limiter is for the equalizer's boosts, not for this.)
//! - Layouts come from the channel mask the decoder reports (symphonia's bit order is the
//!   WAVE order: FL FR FC LFE BL BR … SL SR). Without a mask the common layout of that channel
//!   count is assumed ([`default_mask`]); anything unknown is split evenly (even channels
//!   left, odd right) with the same normalisation: nothing is lost, positions aren't known.
//!
//! One caveat on conventions: ITU-R BS.775 gives its mix for 3/2 (5.0/5.1). Applying the same
//! coefficients to the other layouts is this module's own extension of it.

use symphonia::core::audio::Channels;

/// -3 dB.
const MINUS_3_DB: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Coefficients of one input channel: (to left, to right).
type Gain = (f32, f32);

/// What a single speaker position contributes, before normalisation.
fn gain_of(speaker: Channels) -> Gain {
    use Channels as C;
    match speaker {
        C::FRONT_LEFT | C::FRONT_LEFT_CENTRE | C::FRONT_LEFT_WIDE => (1.0, 0.0),
        C::FRONT_RIGHT | C::FRONT_RIGHT_CENTRE | C::FRONT_RIGHT_WIDE => (0.0, 1.0),
        C::FRONT_CENTRE => (MINUS_3_DB, MINUS_3_DB),
        C::LFE1 | C::LFE2 => (0.0, 0.0),
        C::REAR_LEFT
        | C::SIDE_LEFT
        | C::REAR_LEFT_CENTRE
        | C::TOP_FRONT_LEFT
        | C::TOP_REAR_LEFT
        | C::FRONT_LEFT_HIGH => (MINUS_3_DB, 0.0),
        C::REAR_RIGHT
        | C::SIDE_RIGHT
        | C::REAR_RIGHT_CENTRE
        | C::TOP_FRONT_RIGHT
        | C::TOP_REAR_RIGHT
        | C::FRONT_RIGHT_HIGH => (0.0, MINUS_3_DB),
        // REAR_CENTRE, TOP_*_CENTRE, FRONT_CENTRE_HIGH: one channel for both ears.
        _ => (0.5, 0.5),
    }
}

/// The layout a file of `channels` channels most likely has when it doesn't say (the WAVE
/// defaults, which FLAC and WAV use): 3 = 3.0, 4 = quad, 5 = 5.0, 6 = 5.1, 7 = 6.1, 8 = 7.1.
pub fn default_mask(channels: usize) -> Option<Channels> {
    use Channels as C;
    Some(match channels {
        1 => C::FRONT_CENTRE,
        2 => C::FRONT_LEFT | C::FRONT_RIGHT,
        3 => C::FRONT_LEFT | C::FRONT_RIGHT | C::FRONT_CENTRE,
        4 => C::FRONT_LEFT | C::FRONT_RIGHT | C::REAR_LEFT | C::REAR_RIGHT,
        5 => C::FRONT_LEFT | C::FRONT_RIGHT | C::FRONT_CENTRE | C::REAR_LEFT | C::REAR_RIGHT,
        6 => C::FRONT_LEFT | C::FRONT_RIGHT | C::FRONT_CENTRE | C::LFE1 | C::REAR_LEFT | C::REAR_RIGHT,
        7 => C::FRONT_LEFT | C::FRONT_RIGHT | C::FRONT_CENTRE | C::LFE1 | C::REAR_CENTRE | C::SIDE_LEFT | C::SIDE_RIGHT,
        8 => {
            C::FRONT_LEFT
                | C::FRONT_RIGHT
                | C::FRONT_CENTRE
                | C::LFE1
                | C::REAR_LEFT
                | C::REAR_RIGHT
                | C::SIDE_LEFT
                | C::SIDE_RIGHT
        }
        _ => return None,
    })
}

/// A stereo mix-down for one channel layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Downmix {
    /// Per input channel (interleaved order): its share of the left and the right output.
    gains: Vec<Gain>,
}

impl Downmix {
    /// For a decoder's channel mask, whose channels are interleaved in bit order. None when the
    /// audio already is mono or stereo.
    pub fn for_mask(mask: Channels) -> Option<Self> {
        (mask.count() > 2).then(|| Self::normalised(mask.iter().map(gain_of).collect()))
    }

    /// For `channels` channels and no layout information.
    pub fn for_count(channels: usize) -> Option<Self> {
        if channels <= 2 {
            return None;
        }
        Some(match default_mask(channels) {
            Some(mask) => Self::normalised(mask.iter().map(gain_of).collect()),
            // Unknown layout: spread the channels over the two sides.
            None => Self::normalised((0..channels).map(|c| if c % 2 == 0 { (1.0, 0.0) } else { (0.0, 1.0) }).collect()),
        })
    }

    /// For a decoder that reports `mask` when it has one that fits `channels`, else by count.
    pub fn for_layout(mask: Option<Channels>, channels: usize) -> Option<Self> {
        match mask {
            Some(m) if m.count() == channels => Self::for_mask(m),
            _ => Self::for_count(channels),
        }
    }

    fn normalised(mut gains: Vec<Gain>) -> Self {
        let (left, right) = gains.iter().fold((0.0f32, 0.0f32), |(l, r), g| (l + g.0, r + g.1));
        let scale = 1.0 / left.max(right).max(f32::MIN_POSITIVE);
        for g in &mut gains {
            *g = (g.0 * scale, g.1 * scale);
        }
        Self { gains }
    }

    /// Channels the input has.
    pub fn channels(&self) -> usize {
        self.gains.len()
    }

    /// Mixes interleaved `input` down to interleaved stereo.
    pub fn apply(&self, input: &[f32]) -> Vec<f32> {
        let n = self.gains.len();
        let mut out = Vec::with_capacity(input.len() / n * 2);
        for frame in input.chunks_exact(n) {
            let (mut l, mut r) = (0.0, 0.0);
            for (&s, &(gl, gr)) in frame.iter().zip(&self.gains) {
                l += s * gl;
                r += s * gr;
            }
            out.push(l);
            out.push(r);
        }
        out
    }

    /// The coefficients (left, right) per input channel, for tests and diagnostics.
    pub fn gains(&self) -> &[(f32, f32)] {
        &self.gains
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn five_one_is_bs775_normalised() {
        let d = Downmix::for_mask(default_mask(6).unwrap()).unwrap();
        // FL FR FC LFE BL BR, scaled by 1 / (1 + 2 · 0.7071).
        let k = 1.0 / (1.0 + 2.0 * MINUS_3_DB);
        let g = d.gains();
        assert!(close(g[0].0, k) && close(g[0].1, 0.0));
        assert!(close(g[1].0, 0.0) && close(g[1].1, k));
        assert!(close(g[2].0, MINUS_3_DB * k) && close(g[2].1, MINUS_3_DB * k));
        assert_eq!(g[3], (0.0, 0.0), "LFE is dropped");
        assert!(close(g[4].0, MINUS_3_DB * k) && close(g[4].1, 0.0));
        assert!(close(g[5].0, 0.0) && close(g[5].1, MINUS_3_DB * k));
    }

    #[test]
    fn the_worst_case_never_exceeds_full_scale() {
        for channels in 3..=12 {
            let d = Downmix::for_count(channels).unwrap();
            for sign in [1.0f32, -1.0] {
                // Every channel at full scale, all the same phase (or all inverted).
                let out = d.apply(&vec![sign; channels]);
                assert!(out.iter().all(|s| s.abs() <= 1.0 + 1e-6), "{channels} channels: {out:?}");
            }
            // And the busier side reaches exactly full scale (nothing is wasted).
            let peak = d.apply(&vec![1.0; channels]).into_iter().fold(0.0f32, f32::max);
            assert!(close(peak, 1.0), "{channels} channels peak {peak}");
        }
    }

    #[test]
    fn stereo_and_mono_are_left_alone() {
        assert!(Downmix::for_count(1).is_none());
        assert!(Downmix::for_count(2).is_none());
        assert!(Downmix::for_mask(Channels::FRONT_LEFT | Channels::FRONT_RIGHT).is_none());
    }

    #[test]
    fn a_mask_decides_over_the_count() {
        // Four channels as 4.0 (L R C BC) instead of quad.
        let mask = Channels::FRONT_LEFT | Channels::FRONT_RIGHT | Channels::FRONT_CENTRE | Channels::REAR_CENTRE;
        let d = Downmix::for_layout(Some(mask), 4).unwrap();
        assert_ne!(d, Downmix::for_count(4).unwrap());
        // A mask that doesn't fit the channel count is ignored.
        assert_eq!(Downmix::for_layout(Some(mask), 6), Downmix::for_count(6));
    }

    #[test]
    fn unknown_layouts_are_spread_over_both_sides() {
        let d = Downmix::for_count(10).unwrap();
        let out = d.apply(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert!(out[0] > 0.0 && out[1] == 0.0);
        let out = d.apply(&[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
        assert!(out[0] == 0.0 && out[1] > 0.0);
    }

    #[test]
    fn apply_mixes_whole_frames() {
        let d = Downmix::for_count(3).unwrap(); // FL FR FC
        let k = 1.0 / (1.0 + MINUS_3_DB);
        let out = d.apply(&[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        assert_eq!(out.len(), 6);
        assert!(close(out[0], k) && close(out[1], 0.0));
        assert!(close(out[2], 0.0) && close(out[3], k));
        assert!(close(out[4], MINUS_3_DB * k) && close(out[5], MINUS_3_DB * k));
    }
}
