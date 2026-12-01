//! Audio decoded through symphonia's own readers: FLAC, WAV, AIFF, ALAC (in MP4), Ogg Vorbis
//! and Ogg Opus, from a file on disk (a local track) or from bytes a plain stream delivered.
//! AAC and MP3 keep the engine's own packet paths (`local`, `source`): they are what
//! SoundCloud streams, and the gapless handling there is exact. Everything here is
//! interleaved `f32` out, with exact presentation positions and sample-accurate seeking, the
//! same contract as the packet paths, so the player, the equalizer and the output treat a
//! FLAC like any other stream.
//!
//! - Gapless: symphonia's `enable_gapless` trims Ogg Vorbis' start and end from the packets
//!   (the Vorbis decoder applies the trim to its output). Opus' pre-skip it leaves to the
//!   player: the Opus path below drops those frames and shifts the timeline.
//! - Opus has no decoder in symphonia 0.5. It is decoded by the `opus-decoder` crate: pure Rust
//!   (no libopus, so no C toolchain to build or ship, on Windows and Mac alike), no unsafe code,
//!   and it passes all twelve RFC 8251 conformance vectors. The alternatives were libopus
//!   bindings (`opus`, `audiopus`, `symphonia-adapter-libopus`: a C library and cmake or
//!   pkg-config at build time) and `oporus` (LGPL). The crate is young (0.1), so the tests
//!   decode libopus-made files and compare them with ffmpeg's libopus decode.
//! - The output path carries mono and stereo. Files with more channels (5.1, 7.1, quad…) are
//!   mixed down to stereo as they are decoded (`downmix`), so everything after this sees two
//!   channels; `channels` stays the file's own count. (symphonia puts every format's channels
//!   in the order its reported mask lists them, which the mix-down follows.) Not Opus: more
//!   than two channels are refused, see `OpusStream`.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{
    CodecParameters, Decoder, DecoderOptions, CODEC_TYPE_ALAC, CODEC_TYPE_NULL, CODEC_TYPE_OPUS,
};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader, Packet, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::{MetadataOptions, MetadataRevision, StandardTagKey};
use symphonia::core::probe::Hint;

use crate::downmix::Downmix;
use crate::error::{Error, Result};
use crate::source::PcmBlock;

/// Title, artist and album as the file's own tags give them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

/// Frames decoded before a seek target so the decoder's overlap (Vorbis windows) is primed:
/// 80 ms at 48 kHz, which is also what RFC 7845 recommends for Opus.
const PREROLL_FRAMES_48K: i64 = 3840;
/// …and Opus, whose state converges more slowly: 500 ms (a few milliseconds to decode).
const PREROLL_OPUS_48K: i64 = 24_000;

/// Where the audio came from, so a seek to the very start can read it again from the top.
enum Origin {
    File(PathBuf),
    Bytes(Arc<Vec<u8>>, Option<String>),
}

/// Bytes shared between a [`DecodedFile`] and its re-reads.
struct SharedBytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Origin {
    /// The first bytes (enough for a container's headers).
    fn head(&self) -> Vec<u8> {
        use std::io::Read;
        match self {
            Origin::File(p) => {
                let mut b = Vec::new();
                let _ = std::fs::File::open(p).and_then(|f| f.take(64 << 10).read_to_end(&mut b));
                b
            }
            Origin::Bytes(b, _) => b[..b.len().min(64 << 10)].to_vec(),
        }
    }
}

/// The frame count in an AIFF's common chunk (`numSampleFrames`), if `head` is an AIFF.
fn aiff_frames(head: &[u8]) -> Option<u64> {
    if head.len() < 12 || &head[..4] != b"FORM" || !matches!(&head[8..12], b"AIFF" | b"AIFC") {
        return None;
    }
    let mut o = 12;
    while o + 8 <= head.len() {
        let size = u32::from_be_bytes([head[o + 4], head[o + 5], head[o + 6], head[o + 7]]) as usize;
        if &head[o..o + 4] == b"COMM" {
            // channels (i16), numSampleFrames (u32), …
            let b = head.get(o + 10..o + 14)?;
            return Some(u64::from(u32::from_be_bytes([b[0], b[1], b[2], b[3]])));
        }
        o += 8 + size + (size & 1);
    }
    None
}

enum Codec {
    Symphonia(Box<dyn Decoder>),
    Opus(Box<OpusStream>),
}

/// Whether the file starts like one of the formats this module reads and the packet paths
/// don't (FLAC, Ogg, WAV, AIFF): those go straight here. MP4 and MP3 files try the engine's own
/// reader first, so an AAC download decodes exactly like its stream (`DecodedFile` is the
/// fallback for what that reader refuses, e.g. ALAC).
pub fn sniff(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 12];
    let Ok(n) = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)) else { return false };
    let head = &head[..n];
    head.starts_with(b"fLaC")
        || head.starts_with(b"OggS")
        || (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WAVE"))
        || (head.starts_with(b"FORM") && matches!(head.get(8..12), Some(b"AIFF" | b"AIFC")))
}

/// One opened file or stream.
pub struct DecodedFile {
    origin: Origin,
    reader: Box<dyn FormatReader>,
    codec: Codec,
    track_id: u32,
    pub sample_rate: u32,
    /// Channels in the file; the blocks are stereo at most (see the module docs).
    pub channels: usize,
    /// Length in frames after the encoder delay and padding were trimmed, when known.
    pub frames: Option<u64>,
    pub tags: Tags,
    /// Frames at the start of the packets' timeline that aren't part of the audio (Opus'
    /// pre-skip): presentation frame = packet time - `offset`.
    offset: i64,
    sample_buf: Option<SampleBuffer<f32>>,
    /// The channel order the decoder reported (None: WAVE order for the channel count).
    layout: Option<symphonia::core::audio::Channels>,
    /// Mix-down for files with more than two channels, built when the layout is known.
    downmix: Option<Downmix>,
    /// Output starts here (a seek target, or 0).
    discard_before: i64,
    /// Corrupt packets skipped.
    pub decode_errors: u64,
}

impl DecodedFile {
    /// A file on disk.
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_origin(Origin::File(path.to_path_buf()))
    }

    /// Bytes a stream delivered (`extension`: a hint for the container, e.g. from the mime type).
    pub fn from_bytes(bytes: Vec<u8>, extension: Option<&str>) -> Result<Self> {
        Self::from_origin(Origin::Bytes(Arc::new(bytes), extension.map(str::to_string)))
    }

    fn from_origin(origin: Origin) -> Result<Self> {
        let (source, extension): (Box<dyn MediaSource>, Option<String>) = match &origin {
            Origin::File(path) => (
                Box::new(std::fs::File::open(path).map_err(|e| Error::Audio(e.to_string()))?),
                path.extension().and_then(|e| e.to_str()).map(str::to_string),
            ),
            Origin::Bytes(bytes, ext) => (Box::new(Cursor::new(SharedBytes(bytes.clone()))), ext.clone()),
        };
        let mss = MediaSourceStream::new(source, MediaSourceStreamOptions::default());
        let mut hint = Hint::new();
        if let Some(e) = &extension {
            hint.with_extension(e);
        }
        let options = FormatOptions { enable_gapless: true, ..FormatOptions::default() };
        let mut probed = symphonia::default::get_probe()
            .format(&hint, mss, &options, &MetadataOptions::default())
            .map_err(|e| Error::Unsupported(format!("not a file this engine can play ({e})")))?;
        let mut tags = Tags::default();
        if let Some(rev) = probed.metadata.get().as_ref().and_then(|m| m.current()) {
            merge_tags(&mut tags, rev);
        }
        if let Some(rev) = probed.format.metadata().current() {
            merge_tags(&mut tags, rev);
        }
        let reader = probed.format;
        let track = reader
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| Error::Unsupported("no audio track".into()))?;
        let params = track.codec_params.clone();
        let track_id = track.id;
        let mut sample_rate = params.sample_rate.unwrap_or(0);
        let mut channels = params.channels.map_or(0, |c| c.count());
        // ALAC in an MP4 carries both only in its "magic cookie" (ALACSpecificConfig: the
        // channel count at byte 9, the sample rate at 20).
        if params.codec == CODEC_TYPE_ALAC && (sample_rate == 0 || channels == 0) {
            if let Some(c) = params.extra_data.as_deref().filter(|c| c.len() >= 24) {
                sample_rate = u32::from_be_bytes([c[20], c[21], c[22], c[23]]);
                channels = usize::from(c[9]);
            }
        }
        if channels == 0 || sample_rate == 0 {
            return Err(Error::Unsupported("no sample rate or channel layout".into()));
        }
        let (codec, offset) = if params.codec == CODEC_TYPE_OPUS {
            let opus = OpusStream::new(&params)?;
            channels = opus.channels;
            (Codec::Opus(Box::new(opus)), i64::from(params.delay.unwrap_or(0)))
        } else {
            let decoder = symphonia::default::get_codecs()
                .make(&params, &DecoderOptions::default())
                .map_err(|e| Error::Unsupported(format!("decoder: {e}")))?;
            (Codec::Symphonia(decoder), 0)
        };
        // symphonia counts an AIFF's frames from its sound chunk's size, which includes the
        // chunk's 8-byte header: the length that counts is the common chunk's.
        let head = origin.head();
        let frames = aiff_frames(&head).or_else(|| params.n_frames.map(|n| n.saturating_sub(offset as u64)));
        Ok(Self {
            origin,
            reader,
            codec,
            track_id,
            sample_rate,
            channels,
            frames,
            tags,
            offset,
            sample_buf: None,
            layout: None,
            downmix: None,
            discard_before: 0,
            decode_errors: 0,
        })
    }

    pub fn duration(&self) -> f64 {
        self.frames.map_or(0.0, |f| f as f64 / f64::from(self.sample_rate))
    }

    /// Frames of decoder history a seek replays: Vorbis overlaps its windows (80 ms), Opus'
    /// filters settle over about half a second (the error after a shorter preroll is small but
    /// decays slowly: 20 dB below the signal 80 ms in); the others decode every frame alone.
    fn preroll(&self) -> i64 {
        let frames = match self.codec {
            Codec::Opus(_) => PREROLL_OPUS_48K,
            Codec::Symphonia(_) => PREROLL_FRAMES_48K,
        };
        frames * i64::from(self.sample_rate) / 48_000
    }

    /// The next decoded block; None at the end of the file.
    pub fn next_block(&mut self) -> Result<Option<PcmBlock>> {
        loop {
            let packet = match self.reader.next_packet() {
                Ok(p) => p,
                // The end of a file or stream surfaces as an unexpected EOF.
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(SymError::ResetRequired) => return Ok(None),
                Err(e) => return Err(Error::Audio(e.to_string())),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let at = packet.ts() as i64 - self.offset;
            let channels = self.channels;
            let samples: Vec<f32> = match &mut self.codec {
                Codec::Opus(opus) => match opus.decode(&packet) {
                    Ok(s) => s,
                    Err(_) => {
                        self.decode_errors += 1;
                        continue;
                    }
                },
                Codec::Symphonia(decoder) => match decoder.decode(&packet) {
                    Ok(decoded) => {
                        let spec = *decoded.spec();
                        self.layout = Some(spec.channels);
                        let n = decoded.frames();
                        if n == 0 {
                            continue;
                        }
                        if self.sample_buf.as_ref().is_none_or(|b| b.capacity() < n * spec.channels.count()) {
                            self.sample_buf = Some(SampleBuffer::new(n as u64, spec));
                        }
                        let buf = self.sample_buf.as_mut().expect("sample buffer");
                        buf.copy_interleaved_ref(decoded);
                        buf.samples().to_vec()
                    }
                    Err(SymError::DecodeError(_)) => {
                        self.decode_errors += 1;
                        continue;
                    }
                    Err(SymError::ResetRequired) => {
                        decoder.reset();
                        continue;
                    }
                    Err(e) => return Err(Error::Audio(e.to_string())),
                },
            };
            let frames = (samples.len() / channels) as i64;
            // The frames before presentation 0 (Opus' pre-skip) and before the seek target.
            let skip = (self.discard_before.max(0) - at).clamp(0, frames);
            if skip == frames {
                continue;
            }
            let start = at + skip;
            // Nothing past the stated length: a chunk after an AIFF's sound data (an ID3 tag)
            // would otherwise be read as audio.
            let mut take = frames - skip;
            if let Some(total) = self.frames {
                if start >= total as i64 {
                    return Ok(None);
                }
                take = take.min(total as i64 - start);
            }
            let from = skip as usize * channels;
            let samples = &samples[from..from + take as usize * channels];
            if channels > 2 && self.downmix.is_none() {
                self.downmix = Downmix::for_layout(self.layout, channels);
            }
            return Ok(Some(match &self.downmix {
                Some(mix) => PcmBlock { start, channels: 2, samples: mix.apply(samples) },
                None => PcmBlock { start, channels, samples: samples.to_vec() },
            }));
        }
    }

    /// Seeks; returns the position (seconds) output resumes at (sample-accurate).
    pub fn seek(&mut self, seconds: f64) -> Result<f64> {
        let rate = f64::from(self.sample_rate);
        let mut target = (seconds.max(0.0) * rate).round() as i64;
        if let Some(total) = self.frames {
            target = target.min(total as i64);
        }
        let from = (target - self.preroll()).max(0);
        if from == 0 {
            // The start: read it again from the top (an Ogg seek to 0 lands after the first
            // packets, which Vorbis needs).
            let reopened = Self::from_origin(match &self.origin {
                Origin::File(p) => Origin::File(p.clone()),
                Origin::Bytes(b, e) => Origin::Bytes(b.clone(), e.clone()),
            })?;
            *self = reopened;
        } else {
            self.reader
                .seek(
                    SeekMode::Accurate,
                    SeekTo::TimeStamp { ts: (from + self.offset) as u64, track_id: self.track_id },
                )
                .map_err(|e| Error::Audio(e.to_string()))?;
            match &mut self.codec {
                Codec::Symphonia(d) => d.reset(),
                Codec::Opus(o) => o.reset(),
            }
        }
        self.discard_before = target;
        Ok(target as f64 / rate)
    }
}

/// What a file symphonia reads says about itself, where `into` has nothing yet.
pub fn own_tags(path: &std::path::Path, into: &mut crate::local_tracks::FileTags) {
    let Ok(file) = std::fs::File::open(path) else { return };
    let stream = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let (fmt, meta) = (FormatOptions::default(), MetadataOptions::default());
    let Ok(mut probed) = symphonia::default::get_probe().format(&Hint::new(), stream, &fmt, &meta) else { return };
    let mut take = |rev: &MetadataRevision| {
        for tag in rev.tags() {
            let value = tag.value.to_string().trim_matches(|c: char| c.is_whitespace() || c == '\0').to_string();
            let slot = match tag.std_key {
                Some(StandardTagKey::TrackTitle) => &mut into.title,
                Some(StandardTagKey::Artist) => &mut into.artist,
                Some(StandardTagKey::Genre) => &mut into.genre,
                _ => continue,
            };
            if !value.is_empty() {
                slot.get_or_insert(value);
            }
        }
        if into.picture.is_none() {
            into.picture = rev.visuals().first().map(|v| v.data.to_vec());
        }
    };
    if let Some(rev) = probed.metadata.get().as_ref().and_then(|m| m.current()) {
        take(rev);
    }
    if let Some(rev) = probed.format.metadata().current() {
        take(rev);
    }
}

fn merge_tags(into: &mut Tags, rev: &MetadataRevision) {
    for tag in rev.tags() {
        // (RIFF INFO strings end in a NUL.)
        let value = tag.value.to_string().trim_matches(|c: char| c.is_whitespace() || c == '\0').to_string();
        if value.is_empty() {
            continue;
        }
        let slot = match tag.std_key {
            Some(StandardTagKey::TrackTitle) => &mut into.title,
            Some(StandardTagKey::Artist) => &mut into.artist,
            Some(StandardTagKey::Album) => &mut into.album,
            _ => continue,
        };
        slot.get_or_insert(value);
    }
}

/// Ogg Opus: packets from symphonia's Ogg reader, PCM from `opus-decoder`.
///
/// Mono and stereo only. Surround Opus (mapping family 1) packs several streams into one packet
/// with RFC 6716 Appendix B's self-delimiting framing; `opus-decoder` 0.1's multistream decoder
/// reads that framing as a plain length prefix and rejects every real packet (checked against
/// ffmpeg/libopus 5.1 files), so those files are refused rather than played wrongly.
struct OpusStream {
    decoder: opus_decoder::OpusDecoder,
    channels: usize,
    /// The header's output gain as a factor (RFC 7845 §5.1, Q7.8 dB).
    gain: f32,
    pcm: Vec<f32>,
}

impl OpusStream {
    fn new(params: &CodecParameters) -> Result<Self> {
        // `OpusHead`: "OpusHead", version, channels (9), pre-skip (u16), input rate (u32), gain
        // (i16, 16), mapping family (18).
        let head = params.extra_data.as_deref().unwrap_or(&[]);
        let channels = usize::from(head.get(9).copied().unwrap_or(0));
        if !(1..=2).contains(&channels) || head.get(18).is_some_and(|&family| family != 0) {
            return Err(Error::Unsupported(format!("{channels}-channel Opus (mono and stereo only)")));
        }
        let gain_q8 = head.get(16..18).map_or(0, |g| i16::from_le_bytes([g[0], g[1]]));
        let gain = 10f32.powf(f32::from(gain_q8) / (20.0 * 256.0));
        let decoder = opus_decoder::OpusDecoder::new(48_000, channels)
            .map_err(|e| Error::Unsupported(format!("Opus decoder: {e}")))?;
        let pcm = vec![0.0; decoder.max_frame_size_per_channel() * channels];
        Ok(Self { decoder, channels, gain, pcm })
    }

    fn reset(&mut self) {
        self.decoder.reset();
    }

    /// One packet's PCM, with the packet's trim at the end of the stream applied.
    fn decode(&mut self, packet: &Packet) -> Result<Vec<f32>> {
        let n = self
            .decoder
            .decode_float(packet.buf(), &mut self.pcm, false)
            .map_err(|e| Error::Audio(format!("Opus: {e}")))?;
        let ch = self.channels;
        let start = (packet.trim_start() as usize).min(n);
        let end = n.saturating_sub(packet.trim_end() as usize).max(start);
        let mut out = self.pcm[start * ch..end * ch].to_vec();
        if (self.gain - 1.0).abs() > f32::EPSILON {
            out.iter_mut().for_each(|s| *s *= self.gain);
        }
        Ok(out)
    }
}

#[cfg(test)]
#[path = "decoded_tests.rs"]
mod tests;
