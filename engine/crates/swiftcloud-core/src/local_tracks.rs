//! Local audio files imported from folders: CoreKit `LocalTracksLibrary` (scan +
//! probe) and `LocalTrack.asTrack`, without the storage. The `local_tracks` table and
//! the `local.folders` setting belong to the cache layer; this module produces the
//! rows (`LocalTrack`) and the player-facing `Track`s.
//!
//! Ids match the Mac app's: the first 16 hex digits of SHA-256 of the file's path,
//! and as a track id those digits read as a 64-bit number. Playback goes through
//! `StreamResolver::set_local_lookup` (the id → path map). AAC (`.m4a`/`.mp4`) and MP3
//! use the same packet path as downloads (`local`), so a download decodes exactly like
//! its stream; FLAC, WAV, AIFF, ALAC, Ogg Vorbis and Opus are decoded by `decoded`
//! (their durations and tags are read there, and the files play, seek and equalize like
//! the others). A file that is none of these fails to open with `Error::Unsupported`.

use std::path::{Path, PathBuf};

use crate::cache::{CacheResult, CacheStore, LocalTrackRow};
use crate::decoded::DecodedFile;
use crate::hash::{sha256_hex, stable_hash64};
use crate::local::LocalPackets;
use crate::model::Track;

/// File extensions the Mac app imports (`LocalTracksLibrary.extensions`).
pub const EXTENSIONS: [&str; 10] = ["mp3", "m4a", "aac", "flac", "wav", "aiff", "aif", "alac", "ogg", "opus"];

/// One imported file (a `local_tracks` row).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalTrack {
    /// Stable hash of the path (16 hex digits).
    pub id: String,
    pub path: PathBuf,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: i64,
}

impl LocalTrack {
    /// The numeric track id (`LocalTrack.asTrack`'s).
    pub fn track_id(&self) -> i64 {
        match u64::from_str_radix(&self.id[..self.id.len().min(16)], 16) {
            Ok(n) => n as i64,
            Err(_) => stable_hash64(&self.path.to_string_lossy()) as i64,
        }
    }

    /// The player's view: no transcodings, so it only ever plays from the file.
    pub fn as_track(&self) -> Track {
        Track {
            id: self.track_id(),
            title: self.title.clone(),
            artist: self.artist.clone(),
            duration_ms: self.duration_ms,
            stream_duration_ms: self.duration_ms,
            policy: None,
            streamable: true,
            transcodings: Vec::new(),
        }
    }
}

/// `URL(fileURLWithPath:).absoluteString`: `file://` and the path with everything a URL
/// path can't carry as `%XX` (Foundation keeps letters, digits, `-._~` and `!$&'()*+,;=:@/`).
pub fn file_url(path: &str) -> String {
    format!("file://{}", percent_encode_path(path))
}

fn percent_encode_path(path: &str) -> String {
    let mut out = String::new();
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => out.push(b as char),
            b'-' | b'.' | b'_' | b'~' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'='
            | b':' | b'@' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A Windows path as a file URL: `C:\Music\a b.mp3` is `file:///C:/Music/a%20b.mp3`, a network path
/// `\\host\share\a.mp3` is `file://host/share/a.mp3` (RFC 8089, what browsers and Explorer use).
pub fn file_url_windows(path: &str) -> String {
    let p = path.replace('\\', "/");
    match p.strip_prefix("//") {
        Some(unc) => format!("file://{}", percent_encode_path(unc)),
        None if p.as_bytes().get(1) == Some(&b':') => format!("file:///{}", percent_encode_path(&p)),
        None => file_url(&p),
    }
}

/// [`file_url_windows`] back: `file:///C:/Music/a%20b.mp3` is `C:\Music\a b.mp3`.
pub fn path_from_file_url_windows(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    let decoded = path_from_file_url(&format!(
        "file://{}",
        if rest.starts_with('/') { rest.to_string() } else { format!("/{rest}") }
    ))?;
    // `/C:/Music/a.mp3` → `C:\Music\a.mp3`; `/host/share/a.mp3` (a URL with a host) → `\\host\share\a.mp3`.
    let b = decoded.as_bytes();
    if b.get(2) == Some(&b':') {
        Some(decoded[1..].replace('/', "\\"))
    } else if rest.starts_with('/') {
        Some(decoded.replace('/', "\\"))
    } else {
        Some(format!("\\\\{}", decoded[1..].replace('/', "\\")))
    }
}

/// The file URL of a path on this system (the Mac app's for macOS and Linux paths).
pub fn file_url_native(path: &str) -> String {
    if cfg!(windows) {
        file_url_windows(path)
    } else {
        file_url(path)
    }
}

/// The path of a file URL on this system.
pub fn path_from_file_url_native(url: &str) -> Option<String> {
    if cfg!(windows) {
        path_from_file_url_windows(url)
    } else {
        path_from_file_url(url)
    }
}

/// The path of a `file://` URL (what Swift's `URL.path` gives back); None for other URLs.
pub fn path_from_file_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let mut bytes = Vec::with_capacity(rest.len());
    let raw = rest.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            b'%' if i + 2 < raw.len() && raw[i + 1].is_ascii_hexdigit() && raw[i + 2].is_ascii_hexdigit() => {
                bytes.push(u8::from_str_radix(std::str::from_utf8(&raw[i + 1..i + 3]).ok()?, 16).ok()?);
                i += 3;
            }
            b => {
                bytes.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(bytes).ok()
}

/// `LocalTrack.id` for a path.
pub fn local_id(path: &Path) -> String {
    sha256_hex(path.to_string_lossy().as_bytes())[..16].to_string()
}

/// Audio files under `root`, recursively, hidden entries skipped.
pub fn scan(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let path = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(path),
                Ok(t) if t.is_file() => {
                    let ext = path.extension().and_then(|x| x.to_str()).map(str::to_ascii_lowercase);
                    if ext.is_some_and(|x| EXTENSIONS.contains(&x.as_str())) {
                        out.push(path);
                    }
                }
                _ => {}
            }
        }
    }
    out.sort();
    out
}

/// Title, artist, album and duration of a file. The title falls back to the file
/// name; the duration is 0 for formats this engine can't open.
pub fn probe(path: &Path) -> LocalTrack {
    let mut title = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let (mut artist, mut album) = (None, None);
    // FLAC, WAV, AIFF and Ogg read through symphonia (their own tags too); AAC and MP3 through the
    // packet readers, with the file's ID3 / `ilst` tags read here. What those refuse (ALAC) is
    // opened by symphonia as well.
    let decoded = if crate::decoded::sniff(path) || LocalPackets::open(path).is_err() {
        DecodedFile::open(path).ok()
    } else {
        None
    };
    let duration_ms = match &decoded {
        Some(d) => (d.duration() * 1000.0) as i64,
        None => LocalPackets::open(path).map(|p| (p.duration() * 1000.0) as i64).unwrap_or(0),
    };
    // Tags sit at the start (ID3v2, a `moov` written first); 8 MB covers them.
    let head = std::fs::File::open(path).ok().and_then(|f| {
        let mut b = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(f, 8 << 20), &mut b).ok().map(|_| b)
    });
    let own = head.and_then(|b| read_tags(&b));
    let found = own
        .map(|t| (t.title, t.artist, t.album))
        .or_else(|| decoded.as_ref().map(|d| (d.tags.title.clone(), d.tags.artist.clone(), d.tags.album.clone())));
    if let Some((t, a, al)) = found {
        if let Some(t) = t.filter(|t| !t.is_empty()) {
            title = t;
        }
        artist = a;
        album = al;
    }
    LocalTrack { id: local_id(path), path: path.to_path_buf(), title, artist, album, duration_ms }
}

// ---------------------------------------------------------------- the library
//
// `LocalTracksLibrary` (CoreKit/Offline/Offline.swift): the same `local_tracks` rows and
// `local.folders` list as the Mac app, so both apps see the same folders.

/// The folder as the list stores it (`URL.path`: no trailing slash).
fn folder_key(root: &Path) -> String {
    let s = root.to_string_lossy();
    if s.len() > 1 {
        s.trim_end_matches(['/', '\\']).to_string()
    } else {
        s.into_owned()
    }
}

/// Probes `files` on a few threads (each probe opens the file and reads its tags).
fn probe_all(files: &[PathBuf]) -> Vec<LocalTrack> {
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).min(4).min(files.len().max(1));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut out: Vec<(usize, LocalTrack)> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                s.spawn(|| {
                    let mut mine = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(f) = files.get(i) else { break };
                        mine.push((i, probe(f)));
                    }
                    mine
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    out.sort_by_key(|(i, _)| *i);
    out.into_iter().map(|(_, t)| t).collect()
}

/// `importFolder`: scans `root` recursively, probes every audio file, upserts the rows
/// and remembers the folder. Returns how many files the folder held.
pub fn import_folder(store: &CacheStore, root: &Path) -> CacheResult<usize> {
    // `URL.path` has no trailing separator, and the ids are hashes of the files' paths: the
    // same folder must give the same paths whichever way it was spelled.
    let key = folder_key(root);
    let root = Path::new(&key);
    let tracks = probe_all(&scan(root));
    let rows: Vec<LocalTrackRow> = tracks
        .iter()
        .map(|t| LocalTrackRow {
            id: t.id.clone(),
            path: t.path.to_string_lossy().into_owned(),
            title: t.title.clone(),
            artist: t.artist.clone(),
            album: t.album.clone(),
            duration_ms: t.duration_ms,
            artwork_path: None,
            added_at: 0,
        })
        .collect();
    store.upsert_local_tracks(&rows)?;
    let mut folders = store.local_folders()?;
    if !folders.contains(&key) {
        folders.push(key);
        store.set_local_folders(&folders)?;
    }
    Ok(tracks.len())
}

/// `rescan`: drops the rows whose file is gone, then imports every folder again (new
/// files appear). Returns how many tracks the library holds afterwards.
pub fn rescan(store: &CacheStore) -> CacheResult<usize> {
    for row in store.local_tracks()? {
        if !Path::new(&row.path).exists() {
            store.remove_local_track(&row.id)?;
        }
    }
    for folder in store.local_folders()? {
        import_folder(store, Path::new(&folder))?;
    }
    Ok(store.local_tracks()?.len())
}

/// `remove(id:)`: one track leaves the library (the file stays).
pub fn remove(store: &CacheStore, id: &str) -> CacheResult<()> {
    store.remove_local_track(id)
}

/// `removeAll`: every track and the folder list.
pub fn remove_all(store: &CacheStore) -> CacheResult<()> {
    store.remove_all_local_tracks()
}

/// The imported row behind a local track's numeric id (what the player's resolver asks).
fn row_for_track_id(store: &CacheStore, track_id: i64) -> Option<LocalTrackRow> {
    // `LocalTrack.track_id` reads the 16 hex digits of the row id as a 64-bit number.
    store.local_track(&format!("{:016x}", track_id as u64)).ok().flatten()
}

/// The file behind a local track's numeric id.
pub fn path_for_track_id(store: &CacheStore, track_id: i64) -> Option<PathBuf> {
    row_for_track_id(store, track_id).map(|r| PathBuf::from(r.path))
}

/// The player's `Track` for a local track's numeric id (`LocalTrack.asTrack`).
pub fn track_for_id(store: &CacheStore, track_id: i64) -> Option<Track> {
    let r = row_for_track_id(store, track_id)?;
    Some(
        LocalTrack {
            id: r.id,
            path: r.path.into(),
            title: r.title,
            artist: r.artist,
            album: r.album,
            duration_ms: r.duration_ms,
        }
        .as_track(),
    )
}

#[derive(Default)]
struct Tags {
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    genre: Option<String>,
    /// The cover, as the JPEG or PNG it is in the file.
    picture: Option<Vec<u8>>,
}

/// What a file says about itself, for the upload form.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileTags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub genre: Option<String>,
    pub picture: Option<Vec<u8>>,
}

/// More than any tag holds.
const TAGS_MAX: u64 = 16 << 20;

pub fn file_tags(path: &Path) -> FileTags {
    let t = packed_tags(path).unwrap_or_default();
    let mut tags = FileTags { title: t.title, artist: t.artist, genre: t.genre, picture: t.picture };
    if crate::decoded::sniff(path) {
        crate::decoded::own_tags(path, &mut tags);
    }
    tags
}

/// The tags of the kinds `read_tags` knows, wherever an MP4's `moov` is.
fn packed_tags(path: &Path) -> Option<Tags> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let boxes = crate::remux::top_level_boxes(&mut f).unwrap_or_default();
    let moov = boxes.iter().find(|b| &b.kind == b"moov");
    let (from, len) = moov.map_or((0, TAGS_MAX), |m| (m.offset, m.size.min(TAGS_MAX)));
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut b = Vec::new();
    f.take(len).read_to_end(&mut b).ok()?;
    if moov.is_some() {
        mp4_tags(&b)
    } else {
        read_tags(&b)
    }
}

/// The JPEG or PNG in a picture frame, past its description.
fn picture_in(b: &[u8]) -> Option<Vec<u8>> {
    let at = b.windows(8).position(|w| w[..3] == [0xFF, 0xD8, 0xFF] || w == b"\x89PNG\r\n\x1a\n")?;
    Some(b[at..].to_vec())
}

/// "(17)Rock" is Rock; a bare number of ID3's old list says nothing.
fn genre_name(text: &str) -> Option<String> {
    let t = text.trim();
    let t = match t.strip_prefix('(').and_then(|r| r.split_once(')')) {
        Some((n, rest)) if n.bytes().all(|b| b.is_ascii_digit()) => rest.trim(),
        _ => t,
    };
    (!t.is_empty() && !t.bytes().all(|b| b.is_ascii_digit())).then(|| t.to_string())
}

fn read_tags(b: &[u8]) -> Option<Tags> {
    if b.len() >= 10 && &b[..3] == b"ID3" {
        return Some(id3_tags(b));
    }
    if b.len() >= 8 && &b[4..8] == b"ftyp" {
        return mp4_tags(b);
    }
    if b.len() >= 12 && &b[..4] == b"FORM" && matches!(&b[8..12], b"AIFF" | b"AIFC") {
        return Some(aiff_tags(b));
    }
    None
}

/// AIFF's own text chunks (`NAME` title, `AUTH` author), or an `ID3 ` chunk's frames.
fn aiff_tags(b: &[u8]) -> Tags {
    let mut tags = Tags::default();
    let text = |body: &[u8]| {
        let s = String::from_utf8_lossy(body).trim_matches(|c: char| c.is_whitespace() || c == '\0').to_string();
        (!s.is_empty()).then_some(s)
    };
    let mut o = 12;
    while o + 8 <= b.len() {
        let size = u32::from_be_bytes([b[o + 4], b[o + 5], b[o + 6], b[o + 7]]) as usize;
        let body = &b[o + 8..(o + 8 + size).min(b.len())];
        match &b[o..o + 4] {
            b"NAME" => tags.title = text(body),
            b"AUTH" => tags.artist = text(body),
            b"ID3 " if body.starts_with(b"ID3") => {
                let id3 = id3_tags(body);
                tags.title = id3.title.or(tags.title);
                tags.artist = id3.artist.or(tags.artist);
                tags.album = id3.album;
                tags.genre = id3.genre;
                tags.picture = id3.picture;
            }
            _ => {}
        }
        o += 8 + size + (size & 1); // chunks are padded to an even length
    }
    tags
}

/// ID3v2.2–2.4 text frames (title, artist, album).
fn id3_tags(b: &[u8]) -> Tags {
    let mut tags = Tags::default();
    let version = b[3];
    let end = crate::mp3::id3_len(b).unwrap_or(0).min(b.len());
    let (id_len, header) = if version == 2 { (3, 6) } else { (4, 10) };
    let mut o = 10;
    if version >= 3 && b[5] & 0x40 != 0 && o + 4 <= end {
        // Extended header: skip it.
        let size = u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as usize;
        o += if version == 4 { syncsafe(&b[o..o + 4]) } else { size + 4 };
    }
    while o + header <= end {
        let id = &b[o..o + id_len];
        if id[0] == 0 {
            break;
        }
        let size = match version {
            2 => (usize::from(b[o + 3]) << 16) | (usize::from(b[o + 4]) << 8) | usize::from(b[o + 5]),
            4 => syncsafe(&b[o + 4..o + 8]),
            _ => u32::from_be_bytes([b[o + 4], b[o + 5], b[o + 6], b[o + 7]]) as usize,
        };
        let body = o + header;
        if body + size > end {
            break;
        }
        let text = || decode_id3_text(&b[body..body + size]);
        match id {
            b"TIT2" | b"TT2" => tags.title = text(),
            b"TPE1" | b"TP1" => tags.artist = text(),
            b"TALB" | b"TAL" => tags.album = text(),
            b"TCON" | b"TCO" => tags.genre = text().as_deref().and_then(genre_name),
            b"APIC" | b"PIC" if tags.picture.is_none() => tags.picture = picture_in(&b[body..body + size]),
            _ => {}
        }
        o = body + size;
    }
    tags
}

fn syncsafe(b: &[u8]) -> usize {
    b.iter().take(4).fold(0usize, |acc, &x| acc << 7 | usize::from(x & 0x7f))
}

fn decode_id3_text(f: &[u8]) -> Option<String> {
    let (&encoding, text) = f.split_first()?;
    let s = match encoding {
        0 => text.iter().map(|&c| char::from(c)).collect(),
        1 | 2 => {
            let (mut big, mut body) = (encoding == 2, text);
            if body.len() >= 2 && (body[..2] == [0xFF, 0xFE] || body[..2] == [0xFE, 0xFF]) {
                big = body[0] == 0xFE;
                body = &body[2..];
            }
            let units: Vec<u16> = body
                .chunks_exact(2)
                .map(|c| if big { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) })
                .collect();
            String::from_utf16_lossy(&units)
        }
        _ => String::from_utf8_lossy(text).into_owned(),
    };
    let s = s.trim_end_matches('\0').split('\0').next().unwrap_or("").trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// iTunes-style `moov/udta/meta/ilst` items (©nam, ©ART, ©alb).
fn mp4_tags(b: &[u8]) -> Option<Tags> {
    let roots = crate::remux::parse_boxes(b, 0, b.len());
    let udta = roots.iter().find(|r| &r.kind == b"moov")?.child(b"udta")?;
    let meta =
        crate::remux::parse_boxes(&udta.payload, 0, udta.payload.len()).into_iter().find(|m| &m.kind == b"meta")?;
    // `meta` is a full box: 4 bytes of version/flags before its children.
    let inner = meta.payload.get(4..)?;
    let ilst = crate::remux::parse_boxes(inner, 0, inner.len()).into_iter().find(|i| &i.kind == b"ilst")?;
    let mut tags = Tags::default();
    for item in crate::remux::parse_boxes(&ilst.payload, 0, ilst.payload.len()) {
        let data =
            crate::remux::parse_boxes(&item.payload, 0, item.payload.len()).into_iter().find(|d| &d.kind == b"data");
        if &item.kind == b"covr" {
            tags.picture = data.and_then(|d| picture_in(&d.payload));
            continue;
        }
        let Some(text) = data.and_then(|d| d.payload.get(8..).map(|t| String::from_utf8_lossy(t).trim().to_string()))
        else {
            continue;
        };
        let text = (!text.is_empty()).then_some(text);
        match &item.kind {
            b"\xa9nam" => tags.title = text,
            b"\xa9ART" => tags.artist = text,
            b"\xa9alb" => tags.album = text,
            b"\xa9gen" => tags.genre = text.as_deref().and_then(genre_name),
            _ => {}
        }
    }
    Some(tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_upload_reads_the_files_own_tags() {
        let frame = |id: &[u8; 4], body: &[u8]| [&id[..], &(body.len() as u32).to_be_bytes(), &[0, 0], body].concat();
        let cover = [0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 4, 5];
        let frames = [
            frame(b"TIT2", b"\x03Song"),
            frame(b"TPE1", b"\x03Someone"),
            frame(b"TCON", b"\x03(17)Rock"),
            frame(b"APIC", &[b"\x00image/jpeg\x00\x03\x00", &cover[..]].concat()),
        ]
        .concat();
        let mut file = b"ID3\x03\x00\x00\x00\x00".to_vec();
        file.extend([(frames.len() >> 7) as u8, (frames.len() & 0x7f) as u8]);
        file.extend(frames);
        let dir = scratch("tags");
        std::fs::write(dir.join("a.mp3"), &file).unwrap();
        let t = file_tags(&dir.join("a.mp3"));
        assert_eq!((t.title.as_deref(), t.artist.as_deref()), (Some("Song"), Some("Someone")));
        assert_eq!((t.genre.as_deref(), t.picture.as_deref()), (Some("Rock"), Some(&cover[..])));
        // Cut anywhere, it is never more than missing.
        for n in 0..file.len() {
            std::fs::write(dir.join("b.mp3"), &file[..n]).unwrap();
            file_tags(&dir.join("b.mp3"));
        }
        assert_eq!(file_tags(&dir.join("none.mp3")), FileTags::default());
        assert_eq!((genre_name("17"), genre_name("(5)"), genre_name("House")), (None, None, Some("House".into())));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ids_follow_the_mac_app() {
        let t = LocalTrack {
            id: local_id(Path::new("/Users/x/Music/a.mp3")),
            path: "/Users/x/Music/a.mp3".into(),
            title: "a".into(),
            artist: None,
            album: None,
            duration_ms: 0,
        };
        assert_eq!(t.id, sha256_hex(b"/Users/x/Music/a.mp3")[..16]);
        assert_eq!(t.track_id(), u64::from_str_radix(&t.id, 16).unwrap() as i64);
        assert!(t.as_track().transcodings.is_empty());
        assert_eq!(stable_hash64(""), 0xcbf29ce484222325);
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("swiftcloud-local-lib-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn folders_import_rescan_and_remove_like_the_mac_apps_library() {
        let store = CacheStore::open_in_memory().unwrap();
        let dir = scratch("import");
        std::fs::write(dir.join("a.mp3"), b"not really audio").unwrap();
        std::fs::write(dir.join("b.flac"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        std::fs::write(dir.join(".hidden.mp3"), b"x").unwrap();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("c.ogg"), b"x").unwrap();

        // A trailing slash is the same folder (`URL.path` has none).
        let slashed = PathBuf::from(format!("{}/", dir.display()));
        assert_eq!(import_folder(&store, &slashed).unwrap(), 3);
        assert_eq!(import_folder(&store, &dir).unwrap(), 3, "importing again replaces rows, not adds");
        let rows = store.local_tracks().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(store.local_folders().unwrap(), [dir.to_string_lossy().into_owned()]);
        let a = rows.iter().find(|r| r.title == "a").expect("title falls back to the file name");
        assert_eq!(a.id, local_id(&dir.join("a.mp3")));
        assert_eq!(a.path, dir.join("a.mp3").to_string_lossy());

        // The player's lookup by numeric id.
        let id = LocalTrack {
            id: a.id.clone(),
            path: a.path.clone().into(),
            title: "a".into(),
            artist: None,
            album: None,
            duration_ms: 0,
        }
        .track_id();
        assert_eq!(path_for_track_id(&store, id), Some(dir.join("a.mp3")));
        assert_eq!(path_for_track_id(&store, id ^ 1), None);
        let track = track_for_id(&store, id).unwrap();
        assert_eq!((track.id, track.title.as_str(), track.transcodings.len()), (id, "a", 0));
        assert!(track_for_id(&store, id ^ 1).is_none());

        // Rescan: a deleted file leaves, a new one (also in a new subfolder) arrives.
        std::fs::remove_file(dir.join("b.flac")).unwrap();
        std::fs::create_dir_all(dir.join("new")).unwrap();
        std::fs::write(dir.join("new").join("d.wav"), b"x").unwrap();
        assert_eq!(rescan(&store).unwrap(), 3);
        let mut titles: Vec<_> = store.local_tracks().unwrap().into_iter().map(|r| r.title).collect();
        titles.sort();
        assert_eq!(titles, ["a", "c", "d"]);

        // A second folder joins the list; remove drops one row, remove_all everything.
        let other = scratch("import-other");
        std::fs::write(other.join("z.m4a"), b"x").unwrap();
        import_folder(&store, &other).unwrap();
        assert_eq!(store.local_folders().unwrap().len(), 2);
        remove(&store, &a.id).unwrap();
        assert_eq!(store.local_tracks().unwrap().len(), 3);
        assert!(dir.join("a.mp3").exists(), "the file stays");
        remove_all(&store).unwrap();
        assert!(store.local_tracks().unwrap().is_empty() && store.local_folders().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn file_urls_match_foundations() {
        assert_eq!(file_url("/Users/me/Music/Night Drive.mp3"), "file:///Users/me/Music/Night%20Drive.mp3");
        assert_eq!(file_url("/a/é#?%b.m4a"), "file:///a/%C3%A9%23%3F%25b.m4a");
        assert_eq!(
            file_url("/a/it's (live) & more, v1+2=3; @home:x.mp3"),
            "file:///a/it's%20(live)%20&%20more,%20v1+2=3;%20@home:x.mp3"
        );
        for path in ["/Users/me/Music/Night Drive.mp3", "/a/é#?%b.m4a", "/x/日本語.flac", "/p/a%2Fb.mp3"] {
            assert_eq!(path_from_file_url(&file_url(path)).as_deref(), Some(path));
        }
        assert_eq!(path_from_file_url("https://example.com/a"), None);
        assert_eq!(path_from_file_url("file://localhost/tmp/a%20b").as_deref(), Some("/tmp/a b"));
    }

    #[test]
    fn windows_paths_make_rfc_8089_file_urls_and_come_back() {
        assert_eq!(
            file_url_windows(r"C:\Users\me\Music\Night Drive.mp3"),
            "file:///C:/Users/me/Music/Night%20Drive.mp3"
        );
        assert_eq!(file_url_windows(r"\\nas\music\a#b.flac"), "file://nas/music/a%23b.flac");
        assert_eq!(file_url_windows("/already/unix.mp3"), "file:///already/unix.mp3");
        for path in [r"C:\Users\me\Music\Night Drive.mp3", r"D:\日本語\a%b.flac", r"\\nas\music\x y.opus"] {
            assert_eq!(path_from_file_url_windows(&file_url_windows(path)).as_deref(), Some(path), "{path}");
        }
        assert_eq!(path_from_file_url_windows("https://example.com/a"), None);
        // The native pair is the Mac app's on every system but Windows.
        if !cfg!(windows) {
            assert_eq!(file_url_native("/a b"), "file:///a%20b");
            assert_eq!(path_from_file_url_native("file:///a%20b").as_deref(), Some("/a b"));
        }
    }

    #[test]
    fn reads_id3_text_frames() {
        let frame = |id: &[u8; 4], text: &[u8]| {
            let mut f = id.to_vec();
            f.extend_from_slice(&((text.len() + 1) as u32).to_be_bytes());
            f.extend_from_slice(&[0, 0, 3]);
            f.extend_from_slice(text);
            f
        };
        let body = [frame(b"TIT2", "Tïtle".as_bytes()), frame(b"TPE1", b"Artist"), frame(b"TALB", b"Album")].concat();
        let mut tag = b"ID3\x03\x00\x00".to_vec();
        let n = body.len();
        tag.extend_from_slice(&[(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f]);
        tag.extend_from_slice(&body);
        let t = read_tags(&tag).unwrap();
        assert_eq!(
            (t.title.as_deref(), t.artist.as_deref(), t.album.as_deref()),
            (Some("Tïtle"), Some("Artist"), Some("Album"))
        );
    }
}
