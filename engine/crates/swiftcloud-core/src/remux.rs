//! Fragmented MP4 (SoundCloud's AAC HLS: `init.mp4` + `moof`/`mdat` segments) →
//! one ordinary, non-fragmented MP4. A port of CoreKit `Audio/HLSRemux.swift`
//! (`assemble`, `Box`, `fixEditList`), producing the same bytes.
//!
//! Why it exists here: the Mac app plays HLS through this layout (its `StreamLoader`
//! serves `[ftyp][moov][mdat header][payload 0][payload 1]…`, and `StreamCache` keeps
//! those files as `<id>.m4a`), and a stream-cache copy can become a download
//! (`OfflineManager.adopt`). Downloads themselves are *not* remuxed by the Mac app:
//! `OfflineFetch.hls` appends the init section and every segment to `audio.m4a`, a
//! fragmented file, which is also this engine's default (`offline::Container`). This
//! module turns such a file into the progressive layout when that is wanted
//! ([`defragment_file`]), and gives `local` the box walking for both layouts.
//!
//! Each segment's payload stays one chunk, so the sample tables are small and the
//! payloads are copied as they are: the audio is bit-identical to the fragments'.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::error::{Error, Result};
use crate::mp4::{self, Fragment};

fn malformed(s: &str) -> Error {
    Error::Malformed(s.into())
}

pub(crate) fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
pub(crate) fn be64(b: &[u8], o: usize) -> u64 {
    u64::from(be32(b, o)) << 32 | u64::from(be32(b, o + 4))
}

/// An ISO BMFF box, parsed into an editable tree (containers hold children, every
/// other box its raw payload). Written back with 32-bit sizes, like Swift's `Box`.
#[derive(Clone, Debug)]
pub(crate) struct Mp4Box {
    pub kind: [u8; 4],
    pub payload: Vec<u8>,
    pub children: Vec<Mp4Box>,
    pub container: bool,
}

/// The boxes whose payload is a list of boxes (as in HLSRemux.swift).
const CONTAINERS: [&[u8; 4]; 8] = [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"edts", b"dinf", b"mvex"];

impl Mp4Box {
    fn leaf(kind: &[u8; 4], payload: Vec<u8>) -> Self {
        Self { kind: *kind, payload, children: Vec::new(), container: false }
    }

    /// A full box (version 0, no flags) with `body`.
    fn table(kind: &[u8; 4], body: &[u8]) -> Self {
        let mut payload = vec![0, 0, 0, 0];
        payload.extend_from_slice(body);
        Self::leaf(kind, payload)
    }

    pub fn size(&self) -> usize {
        8 + if self.container { self.children.iter().map(Mp4Box::size).sum() } else { self.payload.len() }
    }

    pub fn child(&self, kind: &[u8; 4]) -> Option<&Mp4Box> {
        self.children.iter().find(|c| &c.kind == kind)
    }

    pub fn child_mut(&mut self, kind: &[u8; 4]) -> Option<&mut Mp4Box> {
        self.children.iter_mut().find(|c| &c.kind == kind)
    }

    pub fn find(&self, path: &[&[u8; 4]]) -> Option<&Mp4Box> {
        path.iter().try_fold(self, |b, k| b.child(k))
    }

    pub fn find_mut(&mut self, path: &[&[u8; 4]]) -> Option<&mut Mp4Box> {
        path.iter().try_fold(self, |b, k| b.child_mut(k))
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&(self.size() as u32).to_be_bytes());
        out.extend_from_slice(&self.kind);
        if self.container {
            self.children.iter().for_each(|c| c.write(out));
        } else {
            out.extend_from_slice(&self.payload);
        }
    }

    /// A `trak` whose handler is `soun`.
    pub fn is_audio_track(&self) -> bool {
        &self.kind == b"trak"
            && self.find(&[b"mdia", b"hdlr"]).is_some_and(|h| h.payload.len() >= 12 && &h.payload[8..12] == b"soun")
    }
}

/// (size, header length) of the box at `b[o..]`; size 0 runs to `end`.
fn box_header(b: &[u8], o: usize, end: usize) -> Option<(usize, usize)> {
    if o + 8 > end {
        return None;
    }
    let size = be32(b, o) as usize;
    match size {
        1 if o + 16 <= end => Some((be64(b, o + 8) as usize, 16)),
        1 => None,
        0 => Some((end - o, 8)),
        s => Some((s, 8)),
    }
}

/// Boxes of `b[start..end]`; stops at the first one that doesn't fit.
pub(crate) fn parse_boxes(b: &[u8], start: usize, end: usize) -> Vec<Mp4Box> {
    let mut out = Vec::new();
    let mut o = start;
    while let Some((size, header)) = box_header(b, o, end) {
        if size < header || o.checked_add(size).is_none_or(|e| e > end) {
            break;
        }
        let kind = [b[o + 4], b[o + 5], b[o + 6], b[o + 7]];
        if CONTAINERS.contains(&&kind) {
            out.push(Mp4Box {
                kind,
                payload: Vec::new(),
                children: parse_boxes(b, o + header, o + size),
                container: true,
            });
        } else {
            out.push(Mp4Box::leaf(&kind, b[o + header..o + size].to_vec()));
        }
        o += size;
    }
    out
}

/// A top-level box of a file: type, offset and total size.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TopBox {
    pub kind: [u8; 4],
    pub offset: u64,
    pub size: u64,
}

/// The file's top-level boxes, read header by header (nothing else is read). A
/// truncated last box (an interrupted write) ends the list.
pub(crate) fn top_level_boxes(file: &mut File) -> Result<Vec<TopBox>> {
    let len = file.metadata().map_err(io)?.len();
    let mut out = Vec::new();
    let mut offset = 0u64;
    while offset + 8 <= len {
        let mut h = [0u8; 16];
        file.seek(SeekFrom::Start(offset)).map_err(io)?;
        let n = if offset + 16 <= len { 16 } else { 8 };
        file.read_exact(&mut h[..n]).map_err(io)?;
        let kind = [h[4], h[5], h[6], h[7]];
        let size = match be32(&h, 0) {
            1 if n == 16 => be64(&h, 8),
            1 => break,
            0 => len - offset,
            s => u64::from(s),
        };
        if size < 8 || offset + size > len {
            break;
        }
        out.push(TopBox { kind, offset, size });
        offset += size;
    }
    Ok(out)
}

pub(crate) fn read_at(file: &mut File, offset: u64, len: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    file.seek(SeekFrom::Start(offset)).map_err(io)?;
    file.read_exact(&mut buf).map_err(io)?;
    Ok(buf)
}

pub(crate) fn io(e: std::io::Error) -> Error {
    Error::Audio(format!("file: {e}"))
}

/// A fragmented file's layout: its init section (everything before the first `moof`:
/// `ftyp` + `moov`) and each fragment's sample table, with payload ranges absolute
/// in the file.
#[derive(Clone, Debug)]
pub struct FragmentedFile {
    pub init: Vec<u8>,
    pub fragments: Vec<Fragment>,
}

/// Indexes a fragmented MP4 file (an `audio.m4a` download): reads the init section
/// and every `moof`, not the audio. None when the file has no fragments.
pub fn index_fragmented(file: &mut File) -> Result<Option<FragmentedFile>> {
    let boxes = top_level_boxes(file)?;
    let Some(first) = boxes.iter().position(|b| &b.kind == b"moof") else { return Ok(None) };
    let init_len = boxes[first].offset as usize;
    let init = read_at(file, 0, init_len)?;
    let mut fragments = Vec::new();
    for b in boxes[first..].iter().filter(|b| &b.kind == b"moof") {
        let moof = read_at(file, b.offset, b.size as usize)?;
        let mut f = mp4::parse_moof(&moof)?;
        let at = b.offset as usize;
        f.payload = at + f.payload.start..at + f.payload.end;
        if f.payload.end as u64 > file.metadata().map_err(io)?.len() {
            return Err(malformed("truncated fragment"));
        }
        fragments.push(f);
    }
    Ok(Some(FragmentedFile { init, fragments }))
}

/// The progressive movie for a set of fragments: `header` (`ftyp`, `moov`, `mdat`
/// header) followed by every fragment's payload, in order, at `offsets`.
#[derive(Clone, Debug)]
pub struct Assembled {
    pub header: Vec<u8>,
    /// Where each fragment's payload starts in the output.
    pub offsets: Vec<u64>,
    pub content_length: u64,
    /// Seconds (media timescale).
    pub duration: f64,
}

/// HLSRemux.assemble: merges the fragments' sample tables into the init's `moov`.
pub fn assemble(init: &[u8], fragments: &[Fragment]) -> Result<Assembled> {
    if fragments.is_empty() {
        return Err(malformed("empty playlist"));
    }
    let roots = parse_boxes(init, 0, init.len());
    let mut moov = roots.into_iter().find(|b| &b.kind == b"moov").ok_or_else(|| malformed("no moov"))?;
    let trak_index =
        moov.children.iter().position(Mp4Box::is_audio_track).ok_or_else(|| malformed("no audio track"))?;
    let scale = |b: &Mp4Box| -> Option<u32> {
        let v1 = *b.payload.first()? == 1;
        let o = if v1 { 20 } else { 12 };
        (b.payload.len() >= o + 4).then(|| be32(&b.payload, o))
    };
    let movie_scale = moov.child(b"mvhd").and_then(scale).ok_or_else(|| malformed("no audio track"))?;
    let media_scale = {
        let trak = &moov.children[trak_index];
        let mdhd = trak.find(&[b"mdia", b"mdhd"]).ok_or_else(|| malformed("no audio track"))?;
        trak.find(&[b"mdia", b"minf", b"stbl", b"stsd"]).ok_or_else(|| malformed("no audio track"))?;
        scale(mdhd).ok_or_else(|| malformed("no audio track"))?
    };
    if movie_scale == 0 || media_scale == 0 {
        return Err(malformed("zero timescale"));
    }
    let (movie_scale, media_scale) = (f64::from(movie_scale), f64::from(media_scale));

    // Sample tables across all fragments.
    let sample_count: usize = fragments.iter().map(|f| f.sizes.len()).sum();
    let mut sizes = Vec::with_capacity(sample_count * 4);
    let mut stts: Vec<(u32, u32)> = Vec::new();
    let mut stsc: Vec<(u32, u32)> = Vec::new();
    let mut media_duration = 0u64;
    for (i, f) in fragments.iter().enumerate() {
        for (&size, &duration) in f.sizes.iter().zip(&f.durations) {
            sizes.extend_from_slice(&size.to_be_bytes());
            match stts.last_mut() {
                Some(last) if last.1 == duration => last.0 += 1,
                _ => stts.push((1, duration)),
            }
            media_duration += u64::from(duration);
        }
        let per_chunk = f.sizes.len() as u32;
        if stsc.last().is_none_or(|e| e.1 != per_chunk) {
            stsc.push((i as u32 + 1, per_chunk));
        }
    }
    let payload_total: u64 = fragments.iter().map(|f| f.payload.len() as u64).sum();
    let wide = payload_total > 0xF000_0000;
    let movie_duration = (media_duration as f64 / media_scale * movie_scale).round() as u64;

    let mut stts_body = (stts.len() as u32).to_be_bytes().to_vec();
    for (count, delta) in &stts {
        stts_body.extend_from_slice(&count.to_be_bytes());
        stts_body.extend_from_slice(&delta.to_be_bytes());
    }
    let mut stsc_body = (stsc.len() as u32).to_be_bytes().to_vec();
    for (first, per_chunk) in &stsc {
        stsc_body.extend_from_slice(&first.to_be_bytes());
        stsc_body.extend_from_slice(&per_chunk.to_be_bytes());
        stsc_body.extend_from_slice(&1u32.to_be_bytes());
    }
    let mut stsz_body = 0u32.to_be_bytes().to_vec();
    stsz_body.extend_from_slice(&(sample_count as u32).to_be_bytes());
    stsz_body.extend_from_slice(&sizes);
    let offsets_kind = if wide { b"co64" } else { b"stco" };
    // Placeholder of the final size: the offsets depend on the header's length.
    let placeholder = Mp4Box::table(offsets_kind, &vec![0u8; 4 + fragments.len() * if wide { 8 } else { 4 }]);

    {
        let trak = &mut moov.children[trak_index];
        let stbl = trak.find_mut(&[b"mdia", b"minf", b"stbl"]).expect("checked above");
        let stsd = stbl.child(b"stsd").cloned().expect("checked above");
        stbl.children = vec![
            stsd,
            Mp4Box::table(b"stts", &stts_body),
            Mp4Box::table(b"stsc", &stsc_body),
            Mp4Box::table(b"stsz", &stsz_body),
            placeholder,
        ];
        set_duration(trak.find_mut(&[b"mdia", b"mdhd"]).expect("checked above"), media_duration, 16, 24);
        if let Some(tkhd) = trak.child_mut(b"tkhd") {
            set_duration(tkhd, movie_duration, 20, 28);
        }
        fix_edit_list(trak, media_duration, movie_scale / media_scale);
    }
    set_duration(moov.child_mut(b"mvhd").expect("checked above"), movie_duration, 16, 24);
    // Only the audio track stays; fragment defaults (`mvex`) go.
    let mut index = 0;
    moov.children.retain(|c| {
        let keep = &c.kind != b"mvex" && (&c.kind != b"trak" || index == trak_index);
        index += 1;
        keep
    });
    let mut ftyp_payload = b"M4A ".to_vec();
    ftyp_payload.extend_from_slice(&[0, 0, 0, 0]);
    ftyp_payload.extend_from_slice(b"M4A mp42isom");
    let ftyp = Mp4Box::leaf(b"ftyp", ftyp_payload);
    let mut mdat_header = Vec::new();
    if wide {
        mdat_header.extend_from_slice(&1u32.to_be_bytes());
        mdat_header.extend_from_slice(b"mdat");
        mdat_header.extend_from_slice(&(payload_total + 16).to_be_bytes());
    } else {
        mdat_header.extend_from_slice(&((payload_total + 8) as u32).to_be_bytes());
        mdat_header.extend_from_slice(b"mdat");
    }
    let header_length = (ftyp.size() + moov.size() + mdat_header.len()) as u64;

    // Each fragment's payload is one chunk.
    let mut offsets = Vec::with_capacity(fragments.len());
    let mut table = (fragments.len() as u32).to_be_bytes().to_vec();
    let mut offset = header_length;
    for f in fragments {
        if wide {
            table.extend_from_slice(&offset.to_be_bytes());
        } else {
            table.extend_from_slice(&(offset as u32).to_be_bytes());
        }
        offsets.push(offset);
        offset += f.payload.len() as u64;
    }
    let trak = moov.children.iter_mut().find(|c| c.is_audio_track()).expect("kept");
    let chunk_offsets = trak.find_mut(&[b"mdia", b"minf", b"stbl", offsets_kind]).expect("placeholder written above");
    chunk_offsets.payload = [vec![0, 0, 0, 0], table].concat();

    let mut header = Vec::with_capacity(header_length as usize);
    ftyp.write(&mut header);
    moov.write(&mut header);
    header.extend_from_slice(&mdat_header);
    debug_assert_eq!(header.len() as u64, header_length);
    Ok(Assembled { header, offsets, content_length: offset, duration: media_duration as f64 / media_scale })
}

fn set_duration(b: &mut Mp4Box, value: u64, v0: usize, v1: usize) {
    if b.payload.first() == Some(&1) {
        if b.payload.len() >= v1 + 8 {
            b.payload[v1..v1 + 8].copy_from_slice(&value.to_be_bytes());
        }
    } else if b.payload.len() >= v0 + 4 {
        b.payload[v0..v0 + 4].copy_from_slice(&(value.min(u64::from(u32::MAX)) as u32).to_be_bytes());
    }
}

/// Fragmented files leave the edit's duration at 0 ("everything"); a regular movie
/// needs it spelled out. Anything but a single edit is dropped.
fn fix_edit_list(trak: &mut Mp4Box, media_duration: u64, ratio: f64) {
    let Some(edts_at) = trak.children.iter().position(|c| &c.kind == b"edts") else { return };
    let elst = trak.children[edts_at].child_mut(b"elst");
    let Some(elst) = elst.filter(|e| e.payload.len() >= 16 && be32(&e.payload, 4) == 1) else {
        trak.children.remove(edts_at);
        return;
    };
    let v1 = elst.payload[0] == 1;
    if v1 && elst.payload.len() < 24 {
        trak.children.remove(edts_at);
        return;
    }
    let media_time = if v1 { be64(&elst.payload, 16) as i64 } else { i64::from(be32(&elst.payload, 12) as i32) };
    if media_time < 0 || media_time as u64 >= media_duration {
        trak.children.remove(edts_at);
        return;
    }
    let duration = ((media_duration - media_time as u64) as f64 * ratio).round() as u64;
    if v1 {
        elst.payload[8..16].copy_from_slice(&duration.to_be_bytes());
    } else {
        elst.payload[8..12].copy_from_slice(&(duration.min(u64::from(u32::MAX)) as u32).to_be_bytes());
    }
}

/// Rewrites a fragmented MP4 file (`src`) as a progressive one (`dst`, written next
/// to it and renamed into place). Returns the new file's size.
pub fn defragment_file(src: &Path, dst: &Path) -> Result<u64> {
    let mut input = File::open(src).map_err(io)?;
    let layout = index_fragmented(&mut input)?.ok_or_else(|| Error::Unsupported("not a fragmented MP4".into()))?;
    let movie = assemble(&layout.init, &layout.fragments)?;
    let tmp = dst.with_extension("remux.tmp");
    let result = (|| {
        let mut out = BufWriter::new(File::create(&tmp).map_err(io)?);
        out.write_all(&movie.header).map_err(io)?;
        let mut buf = Vec::new();
        for f in &layout.fragments {
            buf.resize(f.payload.len(), 0);
            input.seek(SeekFrom::Start(f.payload.start as u64)).map_err(io)?;
            input.read_exact(&mut buf).map_err(io)?;
            out.write_all(&buf).map_err(io)?;
        }
        out.into_inner().map_err(|e| io(e.into_error()))?.sync_all().map_err(io)?;
        std::fs::rename(&tmp, dst).map_err(io)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map(|()| movie.content_length)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    /// A minimal fragmented init: moov(mvhd, trak(tkhd, edts(elst), mdia(mdhd, hdlr soun,
    /// minf(stbl(stsd)))), mvex).
    pub(crate) fn init(movie_scale: u32, media_scale: u32, priming: u32) -> Vec<u8> {
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&movie_scale.to_be_bytes());
        let tkhd = vec![0u8; 84];
        let mut elst = vec![0, 0, 0, 0, 0, 0, 0, 1];
        elst.extend_from_slice(&0u32.to_be_bytes());
        elst.extend_from_slice(&priming.to_be_bytes());
        elst.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        let mut mdhd = vec![0u8; 24];
        mdhd[12..16].copy_from_slice(&media_scale.to_be_bytes());
        let mut hdlr = vec![0u8; 24];
        hdlr[8..12].copy_from_slice(b"soun");
        let stbl = bx(b"stbl", &bx(b"stsd", &[0, 0, 0, 0, 0, 0, 0, 0]));
        let mdia = bx(b"mdia", &[bx(b"mdhd", &mdhd), bx(b"hdlr", &hdlr), bx(b"minf", &stbl)].concat());
        let trak = bx(b"trak", &[bx(b"tkhd", &tkhd), bx(b"edts", &bx(b"elst", &elst)), mdia].concat());
        let moov = bx(b"moov", &[bx(b"mvhd", &mvhd), trak, bx(b"mvex", &bx(b"trex", &[0; 24]))].concat());
        [bx(b"ftyp", b"iso5\0\0\0\x01iso5"), moov].concat()
    }

    #[test]
    fn assembles_one_chunk_per_fragment() {
        let init = init(1000, 44_100, 1024);
        let segs = [
            mp4::tests::segment(0, &[(1024, b"aaaa"), (1024, b"bb")]),
            mp4::tests::segment(2048, &[(1024, b"ccc"), (1024, b"d"), (1024, b"eeeee")]),
        ];
        let frags: Vec<Fragment> = segs.iter().map(|s| mp4::parse_fragment(s).unwrap()).collect();
        let movie = assemble(&init, &frags).unwrap();
        let mut file = movie.header.clone();
        for (i, (s, f)) in segs.iter().zip(&frags).enumerate() {
            assert_eq!(file.len() as u64, movie.offsets[i]);
            file.extend_from_slice(&s[f.payload.clone()]);
        }
        assert_eq!(file.len() as u64, movie.content_length);
        assert!((movie.duration - 5.0 * 1024.0 / 44_100.0).abs() < 1e-12);
        let roots = parse_boxes(&file, 0, file.len());
        let kinds: Vec<&[u8; 4]> = roots.iter().map(|b| &b.kind).collect();
        assert_eq!(kinds, [b"ftyp", b"moov", b"mdat"]);
        assert_eq!(&roots[0].payload[..4], b"M4A ");
        let moov = &roots[1];
        assert!(moov.child(b"mvex").is_none());
        let stbl = moov.find(&[b"trak", b"mdia", b"minf", b"stbl"]).unwrap();
        let kinds: Vec<&[u8; 4]> = stbl.children.iter().map(|b| &b.kind).collect();
        assert_eq!(kinds, [b"stsd", b"stts", b"stsc", b"stsz", b"stco"]);
        // stts: one run of 5 × 1024; stsc: 2 per chunk from 1, 3 from 2.
        assert_eq!(&stbl.child(b"stts").unwrap().payload[4..], &[0, 0, 0, 1, 0, 0, 0, 5, 0, 0, 4, 0]);
        let stsc = &stbl.child(b"stsc").unwrap().payload[4..];
        assert_eq!(be32(stsc, 0), 2);
        assert_eq!((be32(stsc, 4), be32(stsc, 8), be32(stsc, 16), be32(stsc, 20)), (1, 2, 2, 3));
        // mdhd 5120 ticks; mvhd and elst in movie time (1000/s), the edit minus priming.
        let mdhd = moov.find(&[b"trak", b"mdia", b"mdhd"]).unwrap();
        assert_eq!(be32(&mdhd.payload, 16), 5120);
        assert_eq!(be32(&moov.child(b"mvhd").unwrap().payload, 16), (5120.0f64 / 44.1).round() as u32);
        let elst = moov.find(&[b"trak", b"edts", b"elst"]).unwrap();
        assert_eq!(be32(&elst.payload, 8), (4096.0f64 / 44.1).round() as u32);
        assert_eq!(be32(&elst.payload, 12), 1024);
        // Payloads land where stco says, in order.
        let stco = &stbl.child(b"stco").unwrap().payload[4..];
        let first = be32(stco, 4) as usize;
        assert_eq!(&file[first..first + 6], b"aaaabb");
        let second = be32(stco, 8) as usize;
        assert_eq!(&file[second..], b"cccdeeeee");
    }
}
