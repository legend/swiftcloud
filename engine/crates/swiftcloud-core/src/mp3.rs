//! MPEG audio framing for MP3 streams (HLS packed audio or progressive chunks):
//! splits bytes into frames for the decoder, skips ID3 tags and reads the HLS
//! packed-audio timestamp (`com.apple.streaming.transportStreamTimestamp`).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    pub sample_rate: u32,
    pub channels: u16,
    /// PCM frames per MPEG frame (1152 for MPEG-1 Layer III).
    pub samples: u32,
    /// Frame length in bytes, header included.
    pub length: usize,
    pub bitrate: u32,
}

impl FrameHeader {
    /// Average frame length of a constant-bitrate stream (padding included), bytes.
    pub fn average_length(&self) -> f64 {
        f64::from(self.samples) * f64::from(self.bitrate) / 8.0 / f64::from(self.sample_rate)
    }
}

pub fn parse_header(h: [u8; 4]) -> Option<FrameHeader> {
    if h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
        return None;
    }
    let version = (h[1] >> 3) & 0b11; // 0: 2.5, 2: 2, 3: 1
    let layer = (h[1] >> 1) & 0b11; // 1: III, 2: II, 3: I
    let bitrate_index = (h[2] >> 4) as usize;
    let rate_index = ((h[2] >> 2) & 0b11) as usize;
    if version == 1 || layer == 0 || bitrate_index == 0 || bitrate_index == 15 || rate_index == 3 {
        return None;
    }
    let padding = u32::from((h[2] >> 1) & 1);
    let mono = (h[3] >> 6) == 0b11;
    const V1: [[u32; 15]; 3] = [
        [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
        [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
        [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
    ];
    const V2: [[u32; 15]; 2] = [
        [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    ];
    let layer_i = 3 - layer as usize; // 0: I, 1: II, 2: III
    let kbps = if version == 3 { V1[layer_i][bitrate_index] } else { V2[(layer_i > 0) as usize][bitrate_index] };
    let base_rate = [44_100, 48_000, 32_000][rate_index];
    let sample_rate = match version {
        3 => base_rate,
        2 => base_rate / 2,
        _ => base_rate / 4,
    };
    let bitrate = kbps * 1000;
    let (samples, length) = match layer_i {
        0 => (384, (12 * bitrate / sample_rate + padding) * 4),
        1 => (1152, 144 * bitrate / sample_rate + padding),
        _ if version == 3 => (1152, 144 * bitrate / sample_rate + padding),
        _ => (576, 72 * bitrate / sample_rate + padding),
    };
    Some(FrameHeader { sample_rate, channels: if mono { 1 } else { 2 }, samples, length: length as usize, bitrate })
}

/// Size of an ID3v2 tag at `b[0..]` (header + body + footer), or None.
pub fn id3_len(b: &[u8]) -> Option<usize> {
    if b.len() < 10 || &b[..3] != b"ID3" {
        return None;
    }
    let size = b[6..10].iter().fold(0usize, |acc, &x| acc << 7 | usize::from(x & 0x7f));
    let footer = if b[5] & 0x10 != 0 { 10 } else { 0 };
    Some(10 + size + footer)
}

/// The 33-bit 90 kHz timestamp HLS packed audio carries in an ID3 PRIV frame.
pub fn id3_transport_timestamp(tag: &[u8]) -> Option<u64> {
    let owner = b"com.apple.streaming.transportStreamTimestamp\0";
    let i = tag.windows(owner.len()).position(|w| w == owner)?;
    let ts = tag.get(i + owner.len()..i + owner.len() + 8)?;
    Some(u64::from_be_bytes(ts.try_into().ok()?) & 0x1_FFFF_FFFF)
}

/// Incremental frame splitter: bytes in (any chunking), whole frames out, each with
/// its byte offset in the stream.
#[derive(Default)]
pub struct FrameSplitter {
    buf: Vec<u8>,
    /// Stream offset of `buf[0]`.
    base: u64,
    /// A frame was emitted since the last reset (later junk resyncs silently).
    synced: bool,
}

impl FrameSplitter {
    /// Start over; the next byte pushed sits at stream offset `offset`.
    pub fn reset(&mut self, offset: u64) {
        self.buf.clear();
        self.base = offset;
        self.synced = false;
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Next complete frame. With `at_end`, a trailing frame without a following header is
    /// still accepted.
    pub fn next_frame(&mut self, at_end: bool) -> Option<(FrameHeader, Vec<u8>, u64)> {
        let mut o = 0;
        let found = loop {
            if o + 4 > self.buf.len() {
                break None;
            }
            if let Some(len) = id3_len(&self.buf[o..]) {
                if o + len > self.buf.len() {
                    break None; // wait for the rest of the tag
                }
                o += len;
                continue;
            }
            if let Some(h) = parse_header([self.buf[o], self.buf[o + 1], self.buf[o + 2], self.buf[o + 3]]) {
                let next = o + h.length;
                if next + 4 <= self.buf.len() {
                    // Confirm with the next header (avoids false syncs in junk), unless an
                    // ID3 tag (next segment) follows.
                    let n = &self.buf[next..next + 4];
                    if &n[..3] == b"ID3"
                        || parse_header([n[0], n[1], n[2], n[3]]).is_some_and(|nh| nh.sample_rate == h.sample_rate)
                    {
                        break Some((o, h));
                    }
                } else if next <= self.buf.len() && (at_end || self.synced) {
                    break Some((o, h));
                } else {
                    break None; // need more bytes
                }
            }
            o += 1;
        };
        match found {
            Some((start, h)) => {
                let frame = self.buf[start..start + h.length].to_vec();
                let offset = self.base + start as u64;
                self.buf.drain(..start + h.length);
                self.base += (start + h.length) as u64;
                self.synced = true;
                Some((h, frame, offset))
            }
            None => {
                // Keep a possible partial header/tag; drop scanned junk.
                if o > 0 {
                    self.buf.drain(..o);
                    self.base += o as u64;
                }
                None
            }
        }
    }
}

/// A Xing/Info (or VBRI) metadata frame: decodes to silence, carries no audio.
/// The stream's timeline starts after it.
pub fn is_info_frame(frame: &[u8]) -> bool {
    let head = &frame[..frame.len().min(64)];
    head.windows(4).any(|w| w == b"Xing" || w == b"Info" || w == b"VBRI")
}

/// What every MPEG Layer III decoder adds before the first encoded sample (the
/// synthesis filterbank's group delay, 528 + 1): the LAME tag's delay doesn't count it.
pub const DECODER_DELAY: u32 = 529;

/// Gapless trim from a LAME tag (the extension of a Xing/Info frame; ffmpeg's
/// libmp3lame writes it too, as "Lavc"/"Lavf").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncoderTrim {
    /// Encoder delay: priming before the first source sample, frames.
    pub delay: u32,
    /// Padding after the last source sample (to fill the last MPEG frame), frames.
    pub padding: u32,
    /// MPEG frames of audio (the Info frame not included), when the tag counts them.
    pub frames: Option<u32>,
}

impl EncoderTrim {
    /// Decoded frames to drop at the start.
    pub fn priming(&self) -> u32 {
        self.delay + DECODER_DELAY
    }

    /// The source length, frames: what's left of the audio frames without delay and padding.
    pub fn length(&self, samples_per_frame: u32) -> Option<u64> {
        let total = u64::from(self.frames?) * u64::from(samples_per_frame);
        Some(total.saturating_sub(u64::from(self.delay) + u64::from(self.padding)))
    }
}

/// The encoder delay and padding of a Xing/Info frame's LAME extension, or None (no
/// tag, an encoder that doesn't write the fields, or a damaged tag).
pub fn lame_trim(frame: &[u8]) -> Option<EncoderTrim> {
    let head = &frame[..frame.len().min(64)];
    let at = head.windows(4).position(|w| w == b"Xing" || w == b"Info")?;
    let be32 = |o: usize| frame.get(o..o + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let flags = be32(at + 4)?;
    let mut o = at + 8;
    let frames = if flags & 0x1 != 0 {
        o += 4;
        Some(be32(o - 4)?)
    } else {
        None
    };
    // Byte count, table of contents, quality.
    o += [(0x2, 4), (0x4, 100), (0x8, 4)].iter().filter(|(f, _)| flags & f != 0).map(|(_, n)| n).sum::<usize>();
    // LAME extension: encoder (9), revision (1), lowpass (1), peak (4), radio and
    // audiophile gain (2 + 2), flags (1), bitrate (1), then delay|padding (12 + 12 bits).
    let ext = frame.get(o..o + 24)?;
    if !matches!(&ext[..4], b"LAME" | b"Lavc" | b"Lavf") {
        return None;
    }
    let trim = u32::from(ext[21]) << 16 | u32::from(ext[22]) << 8 | u32::from(ext[23]);
    Some(EncoderTrim { delay: trim >> 12, padding: trim & 0xFFF, frames: frames.filter(|&n| n > 0) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(fill: u8) -> Vec<u8> {
        // MPEG-1 Layer III, 128 kbps, 44.1 kHz, no padding, stereo: 417 bytes.
        let mut f = vec![0xFF, 0xFB, 0x90, 0x00];
        f.resize(417, fill);
        f
    }

    #[test]
    fn header_lengths() {
        let h = parse_header([0xFF, 0xFB, 0x90, 0x00]).unwrap();
        assert_eq!((h.sample_rate, h.channels, h.samples, h.length), (44_100, 2, 1152, 417));
        let padded = parse_header([0xFF, 0xFB, 0x92, 0xC0]).unwrap();
        assert_eq!((padded.length, padded.channels), (418, 1));
        assert!(parse_header([0xFF, 0xFB, 0xF0, 0x00]).is_none());
    }

    #[test]
    fn splits_across_chunks_and_skips_id3() {
        let mut id3 = b"ID3\x04\x00\x00\x00\x00\x00\x3f".to_vec();
        id3.extend_from_slice(b"PRIV\x00\x00\x00\x35\x00\x00com.apple.streaming.transportStreamTimestamp\x00");
        id3.extend_from_slice(&900_000u64.to_be_bytes());
        assert_eq!(id3_len(&id3), Some(id3.len()));
        assert_eq!(id3_transport_timestamp(&id3), Some(900_000));
        let stream: Vec<u8> = [id3.clone(), frame(1), frame(2), id3, frame(3)].concat();
        let mut s = FrameSplitter::default();
        let mut got = Vec::new();
        for chunk in stream.chunks(100) {
            s.push(chunk);
            while let Some((_, f, o)) = s.next_frame(false) {
                got.push((f[4], o));
            }
        }
        while let Some((_, f, o)) = s.next_frame(true) {
            got.push((f[4], o));
        }
        let tag = id3_len(&stream).unwrap() as u64;
        assert_eq!(got, vec![(1, tag), (2, tag + 417), (3, 2 * tag + 834)]);
    }

    /// An Info frame as libmp3lame writes it (layout of ffmpeg 6's output): frames,
    /// bytes, TOC and quality, then the LAME extension with delay 576 / padding 1152.
    fn info_frame(encoder: &[u8; 4], flags: u32) -> Vec<u8> {
        let mut f = vec![0xFF, 0xFB, 0x94, 0x00];
        f.resize(36, 0); // side info (MPEG-1 stereo)
        f.extend_from_slice(b"Info");
        f.extend_from_slice(&flags.to_be_bytes());
        for (bit, field) in
            [(0x1, 64u32.to_be_bytes().to_vec()), (0x2, vec![0; 4]), (0x4, vec![0; 100]), (0x8, vec![0; 4])]
        {
            if flags & bit != 0 {
                f.extend_from_slice(&field);
            }
        }
        f.extend_from_slice(encoder);
        f.extend_from_slice(b"60.31");
        f.extend_from_slice(&[0; 12]); // revision … bitrate
        f.extend_from_slice(&[0x24, 0x04, 0x80]); // 0x240 | 0x480
        f.resize(417, 0);
        f
    }

    #[test]
    fn lame_tag_delay_and_padding() {
        let t = lame_trim(&info_frame(b"Lavc", 0x0F)).unwrap();
        assert_eq!(t, EncoderTrim { delay: 576, padding: 1152, frames: Some(64) });
        assert_eq!((t.priming(), t.length(1152)), (1105, Some(64 * 1152 - 1728)));
        // Optional fields shift the extension; no frame count, no length.
        let t = lame_trim(&info_frame(b"LAME", 0x00)).unwrap();
        assert_eq!((t.delay, t.padding, t.length(1152)), (576, 1152, None));
        // Another encoder's extension isn't trusted; a plain audio frame has no tag.
        assert_eq!(lame_trim(&info_frame(b"FhG ", 0x0F)), None);
        assert_eq!(lame_trim(&frame(0)), None);
    }
}
