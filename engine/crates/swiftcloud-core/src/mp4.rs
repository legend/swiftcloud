//! Just enough ISO BMFF to turn SoundCloud's fMP4 HLS (`init.mp4` + segments of
//! `moof`+`mdat`) into raw AAC access units. The box walking and `moof` parsing follow
//! CoreKit `Audio/HLSRemux.swift` (`Fragment`, `assemble`); instead of building a
//! regular `moov` for a demuxer, the samples go straight to the AAC decoder.

use crate::error::{Error, Result};

fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}
fn be24(b: &[u8], o: usize) -> u32 {
    u32::from(b[o]) << 16 | u32::from(b[o + 1]) << 8 | u32::from(b[o + 2])
}
fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn be64(b: &[u8], o: usize) -> u64 {
    u64::from(be32(b, o)) << 32 | u64::from(be32(b, o + 4))
}

fn malformed(s: &str) -> Error {
    Error::Malformed(s.into())
}

/// One box: type, body range (after the header) inside the parent buffer.
#[derive(Clone, Copy, Debug)]
struct BoxRef {
    kind: [u8; 4],
    start: usize,
    body: usize,
    end: usize,
}

/// Child boxes of `b[start..end]`. Stops at the first box that doesn't fit.
fn children(b: &[u8], start: usize, end: usize) -> Vec<BoxRef> {
    let mut out = Vec::new();
    let mut o = start;
    while o + 8 <= end {
        let mut size = be32(b, o) as usize;
        let mut header = 8;
        if size == 1 {
            if o + 16 > end {
                break;
            }
            size = be64(b, o + 8) as usize;
            header = 16;
        } else if size == 0 {
            size = end - o;
        }
        if size < header || o.checked_add(size).is_none_or(|e| e > end) {
            break;
        }
        out.push(BoxRef { kind: [b[o + 4], b[o + 5], b[o + 6], b[o + 7]], start: o, body: o + header, end: o + size });
        o += size;
    }
    out
}

fn child(b: &[u8], parent: BoxRef, kind: &[u8; 4]) -> Option<BoxRef> {
    children(b, parent.body, parent.end).into_iter().find(|c| &c.kind == kind)
}

fn find(b: &[u8], parent: BoxRef, path: &[&[u8; 4]]) -> Option<BoxRef> {
    path.iter().try_fold(parent, |p, k| child(b, p, k))
}

/// What the decoder needs from `init.mp4`.
#[derive(Clone, Debug)]
pub struct InitSegment {
    /// AudioSpecificConfig (the esds DecoderSpecificInfo).
    pub audio_specific_config: Vec<u8>,
    /// Media timescale (mdhd): units of sample durations and `tfdt`.
    pub timescale: u32,
    pub sample_rate: u32,
    pub channels: u16,
    /// Leading media time to skip (single-edit `elst` media_time: encoder priming).
    pub priming: u64,
    /// AAC audio object type from the ASC (2 = LC, 5/29 = HE-AAC).
    pub object_type: u8,
}

pub fn parse_init(b: &[u8]) -> Result<InitSegment> {
    let root = BoxRef { kind: *b"root", start: 0, body: 0, end: b.len() };
    let moov = child(b, root, b"moov").ok_or_else(|| malformed("no moov"))?;
    let trak = children(b, moov.body, moov.end)
        .into_iter()
        .filter(|t| &t.kind == b"trak")
        .find(|t| {
            find(b, *t, &[b"mdia", b"hdlr"])
                .is_some_and(|h| h.body + 12 <= h.end && &b[h.body + 8..h.body + 12] == b"soun")
        })
        .ok_or_else(|| malformed("no audio track"))?;
    let mdhd = find(b, trak, &[b"mdia", b"mdhd"]).ok_or_else(|| malformed("no mdhd"))?;
    let timescale = be32(b, mdhd.body + if b[mdhd.body] == 1 { 20 } else { 12 });
    if timescale == 0 {
        return Err(malformed("zero timescale"));
    }
    let stsd = find(b, trak, &[b"mdia", b"minf", b"stbl", b"stsd"]).ok_or_else(|| malformed("no stsd"))?;
    // stsd: full box header + entry count, then sample entries.
    let entry = children(b, stsd.body + 8, stsd.end).into_iter().next().ok_or_else(|| malformed("empty stsd"))?;
    // 'enca': the protected variant of the same entry — the ASC sits in its
    // esds exactly like 'mp4a' (the premium-delivery streams arrive this way;
    // the caller decrypts the samples).
    if &entry.kind != b"mp4a" && &entry.kind != b"enca" {
        return Err(Error::Unsupported(format!("codec {}", String::from_utf8_lossy(&entry.kind))));
    }
    // AudioSampleEntry: 8 bytes SampleEntry, then version-dependent audio fields.
    let version = be16(b, entry.body + 8);
    let channels = be16(b, entry.body + 16);
    let entry_rate = be32(b, entry.body + 24) >> 16;
    let fields = 28
        + match version {
            1 => 16,
            2 => 36,
            _ => 0,
        };
    let mut esds = children(b, entry.body + fields, entry.end).into_iter().find(|c| &c.kind == b"esds");
    if esds.is_none() {
        // QuickTime-style entries nest esds in a `wave` box.
        esds = children(b, entry.body + fields, entry.end)
            .into_iter()
            .find(|c| &c.kind == b"wave")
            .and_then(|w| child(b, w, b"esds"));
    }
    let esds = esds.ok_or_else(|| malformed("no esds"))?;
    let asc = decoder_specific_info(&b[esds.body + 4..esds.end]).ok_or_else(|| malformed("no AudioSpecificConfig"))?;
    let (object_type, asc_rate, asc_channels) = parse_asc(&asc).ok_or_else(|| malformed("bad AudioSpecificConfig"))?;

    let mut priming = 0;
    if let Some(elst) = find(b, trak, &[b"edts", b"elst"]) {
        let e = elst.body;
        if be32(b, e + 4) == 1 {
            let media_time = if b[e] == 1 { be64(b, e + 16) as i64 } else { i64::from(be32(b, e + 12) as i32) };
            priming = media_time.max(0) as u64;
        }
    }
    Ok(InitSegment {
        audio_specific_config: asc,
        timescale,
        sample_rate: if asc_rate > 0 { asc_rate } else { entry_rate },
        channels: if asc_channels > 0 { u16::from(asc_channels) } else { channels },
        priming,
        object_type,
    })
}

/// ES_Descriptor → DecoderConfigDescriptor → DecoderSpecificInfo payload.
fn decoder_specific_info(d: &[u8]) -> Option<Vec<u8>> {
    fn descriptor(d: &[u8], mut o: usize) -> Option<(u8, usize, usize)> {
        let tag = *d.get(o)?;
        o += 1;
        let mut len = 0usize;
        for _ in 0..4 {
            let byte = *d.get(o)?;
            o += 1;
            len = len << 7 | usize::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                break;
            }
        }
        (o + len <= d.len()).then_some((tag, o, o + len))
    }
    let (tag, mut o, end) = descriptor(d, 0)?;
    if tag != 0x03 {
        return None;
    }
    let flags = *d.get(o + 2)?;
    o += 3;
    if flags & 0x80 != 0 {
        o += 2;
    }
    if flags & 0x40 != 0 {
        o += 1 + usize::from(*d.get(o)?);
    }
    if flags & 0x20 != 0 {
        o += 2;
    }
    let (tag, body, config_end) = descriptor(&d[..end], o)?;
    if tag != 0x04 {
        return None;
    }
    let (tag, s, e) = descriptor(&d[..config_end], body + 13)?;
    (tag == 0x05).then(|| d[s..e].to_vec())
}

/// (audio object type, sample rate, channel configuration) of an AudioSpecificConfig.
pub fn parse_asc(asc: &[u8]) -> Option<(u8, u32, u8)> {
    const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
    let mut bits = asc.iter().flat_map(|byte| (0..8).rev().map(move |i| (byte >> i) & 1));
    let mut read = |n: u32| -> Option<u32> { (0..n).try_fold(0u32, |acc, _| Some(acc << 1 | u32::from(bits.next()?))) };
    let mut object = read(5)?;
    if object == 31 {
        object = 32 + read(6)?;
    }
    let index = read(4)?;
    let rate = if index == 15 { read(24)? } else { *RATES.get(index as usize).unwrap_or(&0) };
    let channels = read(4)?;
    Some((object as u8, rate, channels as u8))
}

/// One segment's samples, parsed from the whole segment file.
#[derive(Clone, Debug, Default)]
pub struct Fragment {
    /// `tfdt` base media decode time (timescale units), if present.
    pub base_decode_time: Option<u64>,
    pub sizes: Vec<u32>,
    pub durations: Vec<u32>,
    /// Payload byte range inside the segment file (contiguous runs).
    pub payload: std::ops::Range<usize>,
}

impl Fragment {
    pub fn total_duration(&self) -> u64 {
        self.durations.iter().map(|&d| u64::from(d)).sum()
    }

    /// Sample payloads in order.
    pub fn samples<'a>(&'a self, segment: &'a [u8]) -> impl Iterator<Item = &'a [u8]> + 'a {
        let mut o = self.payload.start;
        self.sizes.iter().map(move |&s| {
            let start = o;
            o += s as usize;
            &segment[start..o]
        })
    }
}

/// Parses the first `moof` of a segment (one audio track, back-to-back runs).
pub fn parse_fragment(b: &[u8]) -> Result<Fragment> {
    let f = parse_moof(b)?;
    if f.payload.end > b.len() {
        return Err(malformed("truncated segment"));
    }
    Ok(f)
}

/// [`parse_fragment`] from the leading bytes only: `b` must hold the whole `moof`, the
/// payload it describes may lie beyond (downloads index a file's fragments this way).
pub fn parse_moof(b: &[u8]) -> Result<Fragment> {
    let root = BoxRef { kind: *b"root", start: 0, body: 0, end: b.len() };
    let moof = child(b, root, b"moof").ok_or_else(|| malformed("no moof in segment"))?;
    let mut f = Fragment::default();
    let mut trafs = 0;
    for traf in children(b, moof.body, moof.end).into_iter().filter(|c| &c.kind == b"traf") {
        trafs += 1;
        if trafs > 1 {
            return Err(Error::Unsupported("multiple tracks".into()));
        }
        let mut base = moof.start;
        let (mut default_duration, mut default_size) = (1024u32, 0u32);
        let mut cursor: Option<usize> = None;
        for bx in children(b, traf.body, traf.end) {
            let p0 = bx.body;
            match &bx.kind {
                b"tfhd" => {
                    let flags = be24(b, p0 + 1);
                    let mut p = p0 + 8;
                    if flags & 0x01 != 0 {
                        base = be64(b, p) as usize;
                        p += 8;
                    }
                    if flags & 0x02 != 0 {
                        p += 4;
                    }
                    if flags & 0x08 != 0 {
                        default_duration = be32(b, p);
                        p += 4;
                    }
                    if flags & 0x10 != 0 {
                        default_size = be32(b, p);
                    }
                }
                b"tfdt" => {
                    f.base_decode_time = Some(if b[p0] == 1 { be64(b, p0 + 4) } else { u64::from(be32(b, p0 + 4)) });
                }
                b"trun" => {
                    let flags = be24(b, p0 + 1);
                    let count = be32(b, p0 + 4) as usize;
                    let mut p = p0 + 8;
                    if flags & 0x001 == 0 {
                        return Err(Error::Unsupported("trun without data offset".into()));
                    }
                    let start = (base as i64 + i64::from(be32(b, p) as i32)) as usize;
                    p += 4;
                    if flags & 0x004 != 0 {
                        p += 4;
                    }
                    let per_sample = [0x100, 0x200, 0x400, 0x800].iter().filter(|&&m| flags & m != 0).count() * 4;
                    if p + count * per_sample > bx.end {
                        return Err(malformed("short trun"));
                    }
                    let mut total = 0usize;
                    for _ in 0..count {
                        let duration = if flags & 0x100 != 0 {
                            p += 4;
                            be32(b, p - 4)
                        } else {
                            default_duration
                        };
                        let size = if flags & 0x200 != 0 {
                            p += 4;
                            be32(b, p - 4)
                        } else {
                            default_size
                        };
                        if flags & 0x400 != 0 {
                            p += 4;
                        }
                        if flags & 0x800 != 0 {
                            p += 4;
                        }
                        f.durations.push(duration);
                        f.sizes.push(size);
                        total += size as usize;
                    }
                    // Several runs are fine as long as they're back to back.
                    match cursor {
                        Some(c) if c != start => return Err(Error::Unsupported("non-contiguous runs".into())),
                        None => f.payload = start..start,
                        _ => {}
                    }
                    cursor = Some(start + total);
                    f.payload = f.payload.start..start + total;
                }
                _ => {}
            }
        }
    }
    if trafs != 1 || f.sizes.is_empty() || f.payload.start < moof.end {
        return Err(malformed("empty moof"));
    }
    Ok(f)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    /// A segment: moof(mfhd, traf(tfhd default-base-is-moof, tfdt, trun sizes+durations)) + mdat.
    pub(crate) fn segment(decode_time: u64, samples: &[(u32, &[u8])]) -> Vec<u8> {
        let tfhd = bx(b"tfhd", &[0, 0x02, 0, 0, 0, 0, 0, 1]);
        let mut tfdt_body = vec![1, 0, 0, 0];
        tfdt_body.extend_from_slice(&decode_time.to_be_bytes());
        let tfdt = bx(b"tfdt", &tfdt_body);
        let build = |offset: u32| {
            let mut trun = vec![0, 0, 0x03, 0x01];
            trun.extend_from_slice(&(samples.len() as u32).to_be_bytes());
            trun.extend_from_slice(&offset.to_be_bytes());
            for (d, data) in samples {
                trun.extend_from_slice(&d.to_be_bytes());
                trun.extend_from_slice(&(data.len() as u32).to_be_bytes());
            }
            let traf = bx(b"traf", &[tfhd.clone(), tfdt.clone(), bx(b"trun", &trun)].concat());
            bx(b"moof", &[bx(b"mfhd", &[0, 0, 0, 0, 0, 0, 0, 1]), traf].concat())
        };
        let moof_len = build(0).len() as u32;
        let mut out = build(moof_len + 8);
        let payload: Vec<u8> = samples.iter().flat_map(|(_, d)| d.iter().copied()).collect();
        out.extend(bx(b"mdat", &payload));
        out
    }

    #[test]
    fn parses_fragment_samples() {
        let seg = segment(441_000, &[(1024, b"abc"), (1024, b"de"), (512, b"f")]);
        let f = parse_fragment(&seg).unwrap();
        assert_eq!(f.base_decode_time, Some(441_000));
        assert_eq!(f.durations, vec![1024, 1024, 512]);
        assert_eq!(f.total_duration(), 2560);
        let samples: Vec<&[u8]> = f.samples(&seg).collect();
        assert_eq!(samples, vec![&b"abc"[..], b"de", b"f"]);
    }

    #[test]
    fn parses_asc_and_esds() {
        // AAC-LC, 44.1 kHz, stereo.
        assert_eq!(parse_asc(&[0x12, 0x10]), Some((2, 44_100, 2)));
        let esds = [
            0x03, 0x19, 0x00, 0x01, 0x00, // ES_Descriptor, ES_ID 1, flags 0
            0x04, 0x11, 0x40, 0x15, 0, 0, 0, 0, 0x03, 0xe8, 0, 0, 0, 0, 0, // DecoderConfig (13 bytes)
            0x05, 0x02, 0x12, 0x10, // DecoderSpecificInfo
            0x06, 0x01, 0x02,
        ];
        assert_eq!(decoder_specific_info(&esds), Some(vec![0x12, 0x10]));
    }
}
