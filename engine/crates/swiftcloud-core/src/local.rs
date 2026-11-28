//! Audio files on disk as a packet stream for `source::HlsSource`: finished downloads
//! and local tracks. Covers what the Mac app writes into the downloads folder:
//!
//! - `audio.m4a` from HLS: the init section followed by every `moof`/`mdat` segment
//!   (CoreKit `OfflineFetch.hls`), i.e. a fragmented MP4;
//! - `audio.m4a` in the progressive layout (`remux`, the Mac's stream-cache copies
//!   kept through `OfflineManager.adopt`, ordinary iTunes-style files);
//! - `audio.mp3`: HLS MP3 segments appended (ID3 timestamp tags between them) or a
//!   progressive file.
//!
//! Why not symphonia's demuxers: the streaming path already reads the same boxes and
//! frames itself (`mp4`, `mp3`) and hands raw access units to the decoder with exact
//! timestamps and the `elst` priming dropped. Reusing that keeps a download decoding
//! bit for bit like its stream (tested), seeks sample-accurately, and needs no extra
//! format crates. Everything is indexed at open (sample offsets only, no audio read
//! for MP4; one pass over the frame headers for MP3), then read packet by packet.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::aac_ext;
use crate::error::{Error, Result};
use crate::model::StreamCodec;
use crate::mp3::{self, FrameSplitter};
use crate::mp4;
use crate::remux::{self, be32, be64, io, Mp4Box};

/// Seconds an HE-AAC seek decodes ahead of its target (about 5 ms of work per second of audio).
const SBR_PREROLL_SECONDS: i64 = 10;

/// One access unit: presentation frame of its first sample, length in frames, bytes.
#[derive(Clone, Debug)]
pub struct LocalPacket {
    pub ts: i64,
    pub dur: u32,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
struct SampleRef {
    offset: u64,
    size: u32,
    /// Presentation frame (priming already subtracted: negative ones are dropped).
    ts: i64,
    dur: u32,
}

/// Container layout of a local file (for diagnostics and tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalLayout {
    FragmentedMp4,
    ProgressiveMp4,
    Mp3,
}

pub struct LocalPackets {
    file: File,
    /// File offset the next plain read starts at.
    pos: u64,
    samples: Vec<SampleRef>,
    next: usize,
    pub layout: LocalLayout,
    pub codec: StreamCodec,
    /// AAC only.
    pub audio_specific_config: Option<Vec<u8>>,
    pub sample_rate: u32,
    pub channels: usize,
    /// Leading frames dropped (MP4 edit list, or an MP3's LAME-tag delay).
    pub priming: u64,
    /// Output stops here (an MP3's LAME-tag padding cut off), when known.
    pub end: Option<i64>,
    packet_frames: i64,
    /// The first access unit of a stream `aac_ext` decodes (HE-AAC announces its SBR parameters
    /// there), so a decoder restarted for a seek can learn them again.
    pub header_packet: Option<Vec<u8>>,
    /// Frames a seek decodes (and drops) before its target, when the stream needs more than the
    /// usual couple of packets: SBR envelopes are coded against the previous frames.
    pub preroll_frames: Option<i64>,
}

impl LocalPackets {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path).map_err(io)?;
        let mut head = [0u8; 12];
        let n = file.read(&mut head).map_err(io)?;
        if n >= 8 && matches!(&head[4..8], b"ftyp" | b"moov" | b"styp" | b"free") {
            Self::open_mp4(file)
        } else {
            Self::open_mp3(file).map_err(|e| match e {
                Error::Malformed(_) => Error::Unsupported(format!(
                    "{}: not an MP4 (AAC) or MP3 file",
                    path.extension().and_then(|e| e.to_str()).unwrap_or("file")
                )),
                e => e,
            })
        }
    }

    fn open_mp4(mut file: File) -> Result<Self> {
        let boxes = remux::top_level_boxes(&mut file)?;
        let moov = boxes.iter().find(|b| &b.kind == b"moov").ok_or_else(|| Error::Malformed("no moov".into()))?;
        let moov_bytes = remux::read_at(&mut file, moov.offset, moov.size as usize)?;
        let init = mp4::parse_init(&moov_bytes)?;
        // HE-AAC, surround and the Main/LTP profiles need `aac_ext`'s decoder; its output rate
        // (doubled by SBR), channel count and frame size replace what the ASC's core says.
        let ext = aac_ext::inspect(&init.audio_specific_config);
        if ext.is_none() && init.object_type != 2 {
            return Err(Error::Unsupported(format!("AAC object type {}", init.object_type)));
        }
        let (out_rate, out_channels, packet_frames) = ext
            .map_or((init.sample_rate, usize::from(init.channels), 1024), |e| {
                (e.sample_rate, e.channels, e.frame_samples)
            });
        let (rate, timescale) = (i128::from(out_rate), i128::from(init.timescale));
        // Media time → output frames (one tick per sample in SoundCloud's files).
        let frames = |t: i128| if rate == timescale { t as i64 } else { (t * rate / timescale) as i64 };
        // Encoder delay: the edit list's, else the iTunes tag's (Apple's encoders write only
        // that one, with the valid length). Both count in media time.
        let smpb = if init.priming == 0 { itunes_smpb(&moov_bytes) } else { None };
        let priming = smpb.map_or(i128::from(init.priming), |t| i128::from(t.priming));
        let end = smpb.map(|t| frames(i128::from(t.length)));
        let mut samples = Vec::new();
        let layout = if boxes.iter().any(|b| &b.kind == b"moof") {
            let index = remux::index_fragmented(&mut file)?.expect("has moof");
            let mut t: i128 = 0;
            for f in &index.fragments {
                if let Some(base) = f.base_decode_time {
                    t = i128::from(base);
                }
                let mut offset = f.payload.start as u64;
                for (&size, &dur) in f.sizes.iter().zip(&f.durations) {
                    let ts = frames(t - priming);
                    let end = frames(t + i128::from(dur) - priming);
                    samples.push(SampleRef { offset, size, ts, dur: (end - ts) as u32 });
                    offset += u64::from(size);
                    t += i128::from(dur);
                }
            }
            LocalLayout::FragmentedMp4
        } else {
            let tree = remux::parse_boxes(&moov_bytes, 0, moov_bytes.len());
            let trak = tree
                .first()
                .and_then(|m| m.children.iter().find(|c| c.is_audio_track()))
                .ok_or_else(|| Error::Malformed("no audio track".into()))?;
            let stbl = trak.find(&[b"mdia", b"minf", b"stbl"]).ok_or_else(|| Error::Malformed("no stbl".into()))?;
            for (offset, size, t, dur) in sample_table(stbl)? {
                let ts = frames(t - priming);
                let end = frames(t + i128::from(dur) - priming);
                samples.push(SampleRef { offset, size, ts, dur: (end - ts) as u32 });
            }
            LocalLayout::ProgressiveMp4
        };
        if samples.is_empty() {
            return Err(Error::Malformed("no audio samples".into()));
        }
        let mut me = Self {
            file,
            pos: u64::MAX,
            samples,
            next: 0,
            layout,
            codec: StreamCodec::AacFmp4,
            audio_specific_config: Some(init.audio_specific_config),
            sample_rate: out_rate,
            channels: out_channels,
            priming: frames(priming).max(0) as u64,
            end,
            packet_frames: packet_frames as i64,
            header_packet: None,
            preroll_frames: None,
        };
        if let Some(ext) = ext {
            me.header_packet = me.next_packet()?.map(|p| p.data);
            me.next = 0;
            // A decoder joining an SBR stream mid-way needs to see seconds of it (the encoder
            // refreshes the envelopes about that often) before its output matches a linear decode.
            if ext.sbr {
                me.preroll_frames = Some(SBR_PREROLL_SECONDS * i64::from(out_rate));
            }
        }
        Ok(me)
    }

    fn open_mp3(mut file: File) -> Result<Self> {
        file.seek(SeekFrom::Start(0)).map_err(io)?;
        let mut splitter = FrameSplitter::default();
        let mut chunk = vec![0u8; 1 << 20];
        let mut frames: Vec<(mp3::FrameHeader, u64, bool)> = Vec::new();
        let mut trim = None;
        loop {
            let n = file.read(&mut chunk).map_err(io)?;
            if n > 0 {
                splitter.push(&chunk[..n]);
            }
            while let Some((h, frame, offset)) = splitter.next_frame(n == 0) {
                let info = frames.is_empty() && mp3::is_info_frame(&frame);
                if info {
                    trim = mp3::lame_trim(&frame);
                }
                frames.push((h, offset, info));
            }
            if n == 0 {
                break;
            }
        }
        let first = frames.first().map(|f| f.0).ok_or_else(|| Error::Malformed("no MPEG audio frame".into()))?;
        // A leading Xing/Info frame decodes to silence: the timeline starts after it,
        // as in the streaming path, and with a LAME tag also after the encoder and
        // decoder delay, ending before the padding (gapless, like the stream).
        let priming = trim.map_or(0, |t| t.priming());
        let mut ts = if frames[0].2 { -i64::from(first.samples) } else { 0 } - i64::from(priming);
        let audio_frames = (frames.len() - usize::from(frames[0].2)) as u32;
        let end = trim
            .and_then(|t| mp3::EncoderTrim { frames: t.frames.or(Some(audio_frames)), ..t }.length(first.samples))
            .map(|l| l as i64);
        let samples = frames
            .iter()
            .map(|(h, offset, _)| {
                let s = SampleRef { offset: *offset, size: h.length as u32, ts, dur: h.samples };
                ts += i64::from(h.samples);
                s
            })
            .collect();
        Ok(Self {
            file,
            pos: u64::MAX,
            samples,
            next: 0,
            layout: LocalLayout::Mp3,
            codec: StreamCodec::Mp3,
            audio_specific_config: None,
            sample_rate: first.sample_rate,
            channels: usize::from(first.channels),
            priming: u64::from(priming),
            end,
            packet_frames: i64::from(first.samples),
            header_packet: None,
            preroll_frames: None,
        })
    }

    /// Seconds of audio after the dropped priming.
    pub fn duration(&self) -> f64 {
        let last = self.samples.last().map_or(0, |s| s.ts + i64::from(s.dur));
        let end = self.end.map_or(last, |e| e.min(last));
        end.max(0) as f64 / f64::from(self.sample_rate)
    }

    pub fn packet_frames(&self) -> i64 {
        self.packet_frames
    }

    pub fn packet_count(&self) -> usize {
        self.samples.len()
    }

    /// Next packets start with the last one beginning at or before `frame`.
    pub fn seek_frame(&mut self, frame: i64) {
        self.next = self.samples.partition_point(|s| s.ts <= frame).saturating_sub(1);
    }

    pub fn next_packet(&mut self) -> Result<Option<LocalPacket>> {
        let Some(&s) = self.samples.get(self.next) else { return Ok(None) };
        if self.pos != s.offset {
            self.file.seek(SeekFrom::Start(s.offset)).map_err(io)?;
        }
        let mut data = vec![0u8; s.size as usize];
        self.file.read_exact(&mut data).map_err(io)?;
        self.pos = s.offset + u64::from(s.size);
        self.next += 1;
        Ok(Some(LocalPacket { ts: s.ts, dur: s.dur, data }))
    }
}

/// Gapless info of the `iTunSMPB` tag, in media time (the media timescale's units, so core-rate
/// samples for HE-AAC).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Smpb {
    /// Encoder delay to drop at the start.
    priming: u64,
    /// Samples of real audio after it.
    length: u64,
}

/// Reads `iTunSMPB` out of a `moov`: the tag is a `----` item whose `data` box holds text like
/// ` 00000000 00000840 0000028D 0000000000008133 …` (flags, delay, padding, length, …).
fn itunes_smpb(moov: &[u8]) -> Option<Smpb> {
    let name = moov.windows(8).position(|w| w == b"iTunSMPB")?;
    let data = name + moov[name..].windows(4).position(|w| w == b"data")?;
    // data box: "data", type/flags (4), locale (4), then the text up to the item's end.
    let text = moov.get(data + 12..)?;
    let text = &text[..text.iter().position(|&b| b == 0 || !b.is_ascii()).unwrap_or(text.len()).min(160)];
    let mut fields = std::str::from_utf8(text).ok()?.split_whitespace().map(|f| u64::from_str_radix(f, 16).ok());
    let (_, priming, _padding, length) = (fields.next()??, fields.next()??, fields.next()??, fields.next()??);
    (length > 0).then_some(Smpb { priming, length })
}

/// (file offset, size, media time, duration) of every sample of a progressive `stbl`.
fn sample_table(stbl: &Mp4Box) -> Result<Vec<(u64, u32, i128, u32)>> {
    let bad = |what: &str| Error::Malformed(format!("bad {what}"));
    let body = |kind: &[u8; 4]| stbl.child(kind).map(|b| &b.payload[..]).filter(|p| p.len() >= 8);
    let stsz = body(b"stsz").ok_or_else(|| bad("stsz"))?;
    let (fixed, count) = (be32(stsz, 4), be32(stsz, 8) as usize);
    if stsz.len() < 12 || (fixed == 0 && stsz.len() < 12 + count * 4) {
        return Err(bad("stsz"));
    }
    let size = |i: usize| if fixed != 0 { fixed } else { be32(stsz, 12 + i * 4) };
    let chunks: Vec<u64> = if let Some(stco) = body(b"stco") {
        let n = be32(stco, 4) as usize;
        if stco.len() < 8 + n * 4 {
            return Err(bad("stco"));
        }
        (0..n).map(|i| u64::from(be32(stco, 8 + i * 4))).collect()
    } else {
        let co64 = body(b"co64").ok_or_else(|| bad("chunk offsets"))?;
        let n = be32(co64, 4) as usize;
        if co64.len() < 8 + n * 8 {
            return Err(bad("co64"));
        }
        (0..n).map(|i| be64(co64, 8 + i * 8)).collect()
    };
    let stsc = body(b"stsc").ok_or_else(|| bad("stsc"))?;
    let entries = be32(stsc, 4) as usize;
    if stsc.len() < 8 + entries * 12 || entries == 0 {
        return Err(bad("stsc"));
    }
    let stsc_entry = |i: usize| (be32(stsc, 8 + i * 12) as usize, be32(stsc, 12 + i * 12) as usize);
    let stts = body(b"stts").ok_or_else(|| bad("stts"))?;
    let runs = be32(stts, 4) as usize;
    if stts.len() < 8 + runs * 8 {
        return Err(bad("stts"));
    }
    let mut durations = (0..runs).flat_map(|i| {
        let (n, d) = (be32(stts, 8 + i * 8), be32(stts, 12 + i * 8));
        std::iter::repeat_n(d, n as usize)
    });

    let mut out = Vec::with_capacity(count);
    let (mut sample, mut t) = (0usize, 0i128);
    for e in 0..entries {
        let (first, per_chunk) = stsc_entry(e);
        let last = if e + 1 < entries { stsc_entry(e + 1).0 } else { chunks.len() + 1 };
        for chunk in first..last {
            let mut offset = *chunks.get(chunk.wrapping_sub(1)).ok_or_else(|| bad("stsc chunk"))?;
            for _ in 0..per_chunk {
                if sample >= count {
                    return Ok(out);
                }
                let (s, d) = (size(sample), durations.next().unwrap_or(1024));
                out.push((offset, s, t, d));
                offset += u64::from(s);
                t += i128::from(d);
                sample += 1;
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_itunes_gapless_tag() {
        let mut moov = b"....mean....com.apple.iTunes....name....iTunSMPB....data".to_vec();
        moov.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0]);
        moov.extend_from_slice(b" 00000000 00000840 0000028D 0000000000008133 00000000 00000000");
        assert_eq!(itunes_smpb(&moov), Some(Smpb { priming: 0x840, length: 0x8133 }));
        assert_eq!(itunes_smpb(b"nothing here"), None);
        assert_eq!(itunes_smpb(b"iTunSMPB data....... 00000000 00000840"), None);
    }

    #[test]
    fn rejects_other_formats_cleanly() {
        let dir = std::env::temp_dir().join(format!("swiftcloud-local-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let flac = dir.join("x.flac");
        std::fs::write(&flac, b"fLaC\0\0\0\x22 not really a flac file, just bytes").unwrap();
        let e = LocalPackets::open(&flac).err().expect("unsupported");
        assert!(matches!(&e, Error::Unsupported(m) if m.contains("flac")), "{e}");
        assert!(LocalPackets::open(&dir.join("missing.m4a")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
