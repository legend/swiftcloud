//! AAC beyond what symphonia decodes: HE-AAC (SBR, and PS for v2), more than two channels, and
//! the Main / LTP profiles. symphonia's AAC decoder is AAC-LC mono/stereo only: it reads an
//! HE-AAC stream's LC core and drops the SBR data, so a file plays at half its rate and without
//! the top octave, and it refuses surround outright. This module wraps the `rusty_aac` crate
//! (pure Rust, SBR and PS reconstructed in full) behind symphonia's `Decoder` trait so the
//! sources treat it like any other decoder.
//!
//! Only streams that need it come here ([`inspect`] says which). Plain AAC-LC stereo keeps
//! symphonia's decoder, so a download still decodes bit for bit like its stream.
//!
//! What's not covered: HE-AAC whose ASC doesn't announce SBR (implicit signalling: the ASC
//! says AAC-LC at the half rate and only the fill elements carry the SBR data). Nothing in
//! the file says the output rate is double, so those play as AAC-LC core at the half rate, the
//! reduced-bandwidth fallback symphonia gives. Apple's and Nero's encoders announce SBR.

use rusty_aac::config::{self, StreamConfig};
use rusty_aac::decode::layout::{self, OutputConfig};
use rusty_aac::decode::Decoder as Aac;
use symphonia::core::audio::{AsAudioBufferRef, AudioBuffer, AudioBufferRef, Channels, Signal, SignalSpec};
use symphonia::core::codecs::{CodecDescriptor, CodecParameters, Decoder, DecoderOptions, FinalizeResult};
use symphonia::core::errors::{decode_error, unsupported_error, Result as SymResult};
use symphonia::core::formats::Packet;

use crate::downmix::default_mask;
use crate::error::{Error, Result};

/// Most channels `Channels` can hold (one bit each).
const MAX_CHANNELS: usize = 25;

/// What a stream needing this decoder looks like once decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtInfo {
    /// Output rate: twice the coded rate for dual-rate SBR.
    pub sample_rate: u32,
    /// Output channels (HE-AAC v2 turns a mono core into stereo).
    pub channels: usize,
    /// Output frames per access unit (2048 with SBR, else 1024 or 960).
    pub frame_samples: usize,
    pub sbr: bool,
    pub ps: bool,
}

fn configure(asc: &[u8]) -> Option<(StreamConfig, Aac)> {
    let cfg = config::parse(asc).ok()?;
    let decoder = Aac::with_stream_config(cfg.clone()).ok()?;
    Some((cfg, decoder))
}

/// Some when `asc` (an AudioSpecificConfig) describes a stream only this decoder handles:
/// SBR or PS announced, more than two channels, or a profile other than AAC-LC. None for what
/// symphonia decodes (and for what neither can: it will report that).
pub fn inspect(asc: &[u8]) -> Option<ExtInfo> {
    let (cfg, decoder) = configure(asc)?;
    let channels = decoder.channels();
    let plain = cfg.object_type == 2 && !cfg.sbr && !cfg.ps && channels <= 2;
    if plain || channels == 0 || channels > MAX_CHANNELS {
        return None;
    }
    let dual_rate = cfg.sbr && cfg.ext_sample_rate > cfg.sample_rate;
    let scale = if dual_rate { 2 } else { 1 };
    Some(ExtInfo {
        sample_rate: if cfg.sbr { cfg.ext_sample_rate } else { cfg.sample_rate },
        channels,
        frame_samples: cfg.frame_length * scale,
        sbr: cfg.sbr,
        ps: cfg.ps,
    })
}

/// Symphonia channel mask for the decoder's output order: rusty_aac sorts channels by the
/// WAVE / FFmpeg mask (FL FR FC LFE BL BR …), and symphonia's bits are in that order too.
fn output_mask(cfg: &StreamConfig, channels: usize) -> Channels {
    let rows = match &cfg.pce {
        Some(pce) if cfg.channel_config == 0 => Some(layout::pce_layout(pce)),
        _ => layout::default_layout(cfg.channel_config, false),
    };
    let from_layout = rows.map(|r| OutputConfig::configure(r, cfg.ps).mask).filter(|&m| m != 0 && m >> 32 == 0);
    from_layout
        .map(|m| Channels::from_bits_truncate(m as u32))
        .filter(|m| m.count() == channels)
        .or_else(|| default_mask(channels))
        .unwrap_or_else(|| Channels::from_bits_truncate(((1u64 << channels) - 1) as u32))
}

/// An AAC stream decoded by `rusty_aac`, presented as a symphonia decoder.
pub struct AacExtDecoder {
    asc: Vec<u8>,
    /// The stream's first access unit: it carries the SBR header (later ones may not repeat it).
    first: Option<Vec<u8>>,
    inner: Aac,
    mask: Channels,
    params: CodecParameters,
    buf: AudioBuffer<f32>,
}

impl AacExtDecoder {
    /// `first`: the stream's first access unit when known (see [`reset`](Decoder::reset)).
    pub fn with_first_unit(asc: &[u8], first: Option<Vec<u8>>) -> Result<Self> {
        let mut decoder = Self::new(asc)?;
        decoder.first = first;
        Ok(decoder)
    }

    pub fn new(asc: &[u8]) -> Result<Self> {
        let (cfg, inner) = configure(asc).ok_or_else(|| Error::Unsupported("AAC configuration".into()))?;
        let channels = inner.channels();
        if channels == 0 || channels > MAX_CHANNELS {
            return Err(Error::Unsupported(format!("{channels}-channel AAC")));
        }
        let mask = output_mask(&cfg, channels);
        let rate = if cfg.sbr { cfg.ext_sample_rate } else { cfg.sample_rate };
        let mut params = CodecParameters::new();
        params.for_codec(symphonia::core::codecs::CODEC_TYPE_AAC).with_sample_rate(rate).with_channels(mask);
        Ok(Self {
            asc: asc.to_vec(),
            first: None,
            inner,
            mask,
            params,
            buf: AudioBuffer::new(0, SignalSpec::new(rate, mask)),
        })
    }
}

impl Decoder for AacExtDecoder {
    fn try_new(params: &CodecParameters, _: &DecoderOptions) -> SymResult<Self> {
        let asc = params.extra_data.as_deref().ok_or(symphonia::core::errors::Error::Unsupported("aac: no config"))?;
        Self::new(asc).or_else(|_| unsupported_error("aac: configuration"))
    }

    fn supported_codecs() -> &'static [CodecDescriptor] {
        &[]
    }

    fn reset(&mut self) {
        // The decoder has no reset: a new one starts with clean overlap state. HE-AAC streams
        // may announce their SBR parameters once, in the first access unit, and a decoder that
        // never saw them only upsamples the core; so the first unit is replayed (its output
        // discarded) before decoding resumes. The seek preroll then settles the rest.
        if let Ok(mut fresh) = Self::new(&self.asc) {
            if let Some(first) = &self.first {
                let _ = fresh.inner.decode(first, None);
            }
            self.inner = fresh.inner;
        }
    }

    fn codec_params(&self) -> &CodecParameters {
        &self.params
    }

    fn decode(&mut self, packet: &Packet) -> SymResult<AudioBufferRef<'_>> {
        self.buf.clear();
        if self.first.is_none() {
            self.first = Some(packet.buf().to_vec());
        }
        let audio = match self.inner.decode(packet.buf(), None) {
            Ok(a) => a,
            Err(_) => return decode_error("aac: bad access unit"),
        };
        let channels = usize::from(audio.channels);
        let frames = audio.frames();
        if channels == 0 || frames == 0 || channels > MAX_CHANNELS {
            return decode_error("aac: empty access unit");
        }
        let mask = if channels == self.mask.count() {
            self.mask
        } else {
            default_mask(channels).unwrap_or_else(|| Channels::from_bits_truncate(((1u64 << channels) - 1) as u32))
        };
        let spec = SignalSpec::new(audio.sample_rate, mask);
        if *self.buf.spec() != spec || self.buf.capacity() < frames {
            self.buf = AudioBuffer::new(frames.max(2048) as u64, spec);
        }
        self.buf.render_reserved(Some(frames));
        for c in 0..channels {
            let plane = self.buf.chan_mut(c);
            for (dst, src) in plane.iter_mut().zip(audio.samples[c..].iter().step_by(channels)) {
                *dst = *src;
            }
        }
        Ok(self.buf.as_audio_buffer_ref())
    }

    fn finalize(&mut self) -> FinalizeResult {
        FinalizeResult::default()
    }

    fn last_decoded(&self) -> AudioBufferRef<'_> {
        self.buf.as_audio_buffer_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_lc_is_left_to_symphonia() {
        // AAC-LC, 44.1 kHz, stereo / mono.
        assert_eq!(inspect(&[0x12, 0x10]), None);
        assert_eq!(inspect(&[0x12, 0x08]), None);
        assert_eq!(inspect(&[]), None);
    }

    #[test]
    fn he_aac_announces_double_rate() {
        // Apple's HE-AAC v1 (afconvert -d aach): AOT 2 at 22.05 kHz, stereo, then the 0x2B7
        // extension: SBR present, 44.1 kHz.
        let he = inspect(&[0x13, 0x90, 0x56, 0xe5, 0xa0]).expect("HE-AAC");
        assert_eq!((he.sample_rate, he.channels, he.frame_samples, he.sbr, he.ps), (44_100, 2, 2048, true, false));
        // HE-AAC v2 (afconvert -d aacp): mono core at 22.05 kHz, SBR and PS: stereo out.
        let v2 = inspect(&[0x13, 0x88, 0x56, 0xe5, 0xa5, 0x48, 0x80]).expect("HE-AAC v2");
        assert_eq!((v2.sample_rate, v2.channels, v2.frame_samples, v2.sbr, v2.ps), (44_100, 2, 2048, true, true));
    }

    #[test]
    fn surround_asc_is_ours() {
        // AAC-LC, 48 kHz, channel configuration 6 (5.1).
        let info = inspect(&[0x11, 0xb0]).expect("5.1");
        assert_eq!((info.sample_rate, info.channels, info.frame_samples), (48_000, 6, 1024));
        // …in the WAVE order a downmix expects.
        let (cfg, _) = configure(&[0x11, 0xb0]).unwrap();
        assert_eq!(
            output_mask(&cfg, 6),
            Channels::FRONT_LEFT
                | Channels::FRONT_RIGHT
                | Channels::FRONT_CENTRE
                | Channels::LFE1
                | Channels::REAR_LEFT
                | Channels::REAR_RIGHT
        );
    }
}
