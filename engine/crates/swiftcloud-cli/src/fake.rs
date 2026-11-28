//! A made-up SoundCloud library: users, tracks and playlists as api-v2 JSON, the same
//! every run. `db-fake` writes it into an app database (through the engine's cache, so
//! the rows are the Mac app's), `mock-api` serves it over HTTP. No real user data: the
//! names are invented and the artwork URLs point nowhere.
//!
//! The two disagree on purpose, the way a database and the server do after a few days:
//! the server has six newer likes, two likes the database knows are gone (404), and one
//! like was removed on another device.

use std::collections::HashSet;
use std::sync::OnceLock;

use serde_json::{json, Value};

/// Where `waveform_url`s point: the mock api's `/wave/…` once it is serving (else the
/// real, unreachable waveform host).
static WAVE_BASE: OnceLock<String> = OnceLock::new();

pub fn set_wave_base(base: &str) {
    let _ = WAVE_BASE.set(base.trim_end_matches('/').to_string());
}

/// Where covers, avatars and banners point: the mock api's `/img/…` once it is serving
/// (else the CDN's host, unreachable for fake names).
static IMG_BASE: OnceLock<String> = OnceLock::new();

pub fn set_image_base(base: &str) {
    let _ = IMG_BASE.set(base.trim_end_matches('/').to_string());
}

/// The URL of an image file name (`artworks-fake-70001-large.jpg`).
fn image_url(file: &str) -> String {
    match IMG_BASE.get() {
        Some(base) => format!("{base}/img/{file}"),
        None => format!("https://i1.sndcdn.com/{file}"),
    }
}

/// A made-up image for a file name: a diagonal gradient between two colours taken from
/// the name, as a PNG whatever the extension says (the decoder reads the bytes). Banners
/// (`visuals-…`) are wide, everything else square.
pub fn image_png(name: &str) -> Vec<u8> {
    let (w, h) = if name.starts_with("visuals") { (310usize, 65usize) } else { (96, 96) };
    let seed = swiftcloud_core::hash::stable_hash64(name);
    let colour = |shift: u32| -> [u8; 3] {
        let v = seed >> shift;
        [60 + (v & 0x7f) as u8, 60 + ((v >> 7) & 0x7f) as u8, 60 + ((v >> 14) & 0x7f) as u8]
    };
    let (a, b) = (colour(0), colour(21));
    let mut raw = Vec::with_capacity(h * (w * 3 + 1));
    for y in 0..h {
        raw.push(0); // filter: none
        for x in 0..w {
            let t = (x * 255 / w + y * 255 / h) / 2;
            for c in 0..3 {
                raw.push(((a[c] as usize * (255 - t) + b[c] as usize * t) / 255) as u8);
            }
        }
    }
    let mut z = vec![0x78, 0x01];
    for (i, chunk) in raw.chunks(65_535).enumerate() {
        let last = (i + 1) * 65_535 >= raw.len();
        z.push(u8::from(last));
        z.extend((chunk.len() as u16).to_le_bytes());
        z.extend((!(chunk.len() as u16)).to_le_bytes());
        z.extend_from_slice(chunk);
    }
    let (mut s1, mut s2) = (1u32, 0u32);
    for &byte in &raw {
        s1 = (s1 + u32::from(byte)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    z.extend(((s2 << 16) | s1).to_be_bytes());
    let crc = |bytes: &[u8]| -> u32 {
        let mut c = 0xffff_ffffu32;
        for &byte in bytes {
            c ^= u32::from(byte);
            for _ in 0..8 {
                c = if c & 1 == 1 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    };
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        png.extend((data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        png.extend_from_slice(&body);
        png.extend(crc(&body).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend((w as u32).to_be_bytes());
    ihdr.extend((h as u32).to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]); // 8-bit RGB
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    png
}

/// The signed-in account.
pub const ME: i64 = 4242;
pub const ME_NAME: &str = "Mock Listener";

const ARTISTS: [&str; 12] = [
    "Lumen Drift",
    "Kavya Rao",
    "Northbound Echo",
    "Mira Solis",
    "The Quiet Hours",
    "Oskar Venn",
    "Coral Static",
    "Juno Park",
    "Halcyon Bloom",
    "Rafael Ortiz",
    "Aria Kestrel",
    "Sable & Thread",
];
const FIRST_ARTIST: i64 = 5001;

const WORDS_A: [&str; 15] = [
    "Neon", "Paper", "Silver", "Midnight", "Velvet", "Hollow", "Golden", "Static", "Northern", "Quiet", "Electric",
    "Distant", "Glass", "Amber", "Low",
];
const WORDS_B: [&str; 14] = [
    "Harbor",
    "Lanterns",
    "Tides",
    "Satellites",
    "Gardens",
    "Signals",
    "Rooms",
    "Rivers",
    "Engines",
    "Coast",
    "Echoes",
    "Skyline",
    "Motel",
    "Weather",
];
const GENRES: [&str; 8] = ["House", "Electronic", "Ambient", "Hip Hop", "Indie", "Jazz", "Techno", "Pop"];

/// Catalog tracks: 70001…70072. Long playlists add 80001…80620.
pub const FIRST_TRACK: i64 = 70_001;
pub const TRACKS: i64 = 72;
pub const ARCHIVE_FIRST: i64 = 80_001;
pub const ARCHIVE_LEN: i64 = 620;

pub fn is_track(id: i64) -> bool {
    (FIRST_TRACK..FIRST_TRACK + TRACKS).contains(&id) || (ARCHIVE_FIRST..ARCHIVE_FIRST + ARCHIVE_LEN).contains(&id)
}

/// Deterministic per-id noise.
fn mix(id: i64, salt: u64) -> u64 {
    let mut x = (id as u64) ^ salt.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

pub fn artist_ids() -> Vec<i64> {
    (0..ARTISTS.len() as i64).map(|i| FIRST_ARTIST + i).collect()
}

pub fn user(id: i64) -> Option<Value> {
    let name =
        if id == ME { ME_NAME.to_string() } else { ARTISTS.get(usize::try_from(id - FIRST_ARTIST).ok()?)?.to_string() };
    let handle = name.to_lowercase().replace(" & ", "-and-").replace(' ', "-");
    // Every other artist has a profile banner (the account has none).
    let banner = if id != ME && mix(id, 6) % 2 == 0 {
        vec![json!({"visual_url": image_url(&format!("visuals-fake-{id}-original.jpg"))})]
    } else {
        Vec::new()
    };
    Some(json!({
        "kind": "user", "id": id, "urn": format!("soundcloud:users:{id}"), "username": name,
        "full_name": name, "permalink_url": format!("https://soundcloud.com/{handle}"),
        "avatar_url": image_url(&format!("avatars-fake-{id}-large.jpg")),
        "visuals": {"visuals": banner},
        "followers_count": 120 + mix(id, 1) % 90_000, "followings_count": 40 + mix(id, 2) % 400,
        "track_count": 3 + mix(id, 3) % 60, "playlist_count": 1 + mix(id, 4) % 9,
        "verified": id != ME && mix(id, 5) % 3 == 0, "city": "Berlin", "country_code": "DE",
    }))
}

/// Catalog tracks uploaded by `artist` (the profile's Tracks tab; the account has none).
pub fn tracks_by(artist: i64) -> Vec<i64> {
    (FIRST_TRACK..FIRST_TRACK + TRACKS).filter(|&id| artist_of(id) == artist).collect()
}

/// A profile's Popular tab: its most played tracks (at most four).
pub fn top_tracks(artist: i64) -> Vec<i64> {
    let mut ids = tracks_by(artist);
    ids.sort_by_key(|&id| std::cmp::Reverse(mix(id, 35) % 4_000_000));
    ids.truncate(4);
    ids
}

/// Another artist's likes: eight catalog tracks (two pages of five).
pub fn likes_of(artist: i64) -> Vec<i64> {
    (0..8).map(|k| FIRST_TRACK + (mix(artist, 700 + k) % TRACKS as u64) as i64).collect()
}

/// Tracks an artist reposted: six catalog tracks.
pub fn reposts_of(artist: i64) -> Vec<i64> {
    (0..6).map(|k| FIRST_TRACK + (mix(artist, 800 + k) % TRACKS as u64) as i64).collect()
}

/// The artists after `artist` in the ring (not the artist), `n` of them: followers,
/// followings and "Fans Also Like" of a profile.
pub fn neighbours(artist: i64, skip: usize, n: usize) -> Vec<i64> {
    let ids = artist_ids();
    let at = ids.iter().position(|&a| a == artist).unwrap_or(0);
    (1 + skip..1 + skip + n).map(|k| ids[(at + k) % ids.len()]).filter(|&a| a != artist).collect()
}

/// Artists the account follows at the start (newest first).
pub fn server_followings() -> Vec<i64> {
    [5001, 5002, 5003, 5004, 5006, 5007, 5009].into_iter().rev().collect()
}

/// Tracks the account reposted at the start, and the playlists.
pub fn server_track_reposts() -> Vec<i64> {
    vec![70_044, 70_031, 70_012]
}

pub fn server_playlist_reposts() -> Vec<i64> {
    vec![9_201]
}

/// The artist the server refuses to follow (the window puts the button back).
pub const FOLLOW_REFUSED: i64 = 5005;
/// The track the server refuses to repost.
pub const REPOST_REFUSED: i64 = 70_030;

pub fn title(id: i64) -> String {
    let a = WORDS_A[(mix(id, 10) % WORDS_A.len() as u64) as usize];
    let b = WORDS_B[(mix(id, 11) % WORDS_B.len() as u64) as usize];
    match mix(id, 12) % 6 {
        0 => format!("{a} {b} (Extended Mix)"),
        1 => format!("{b} at Dusk"),
        _ => format!("{a} {b}"),
    }
}

pub fn artist_of(id: i64) -> i64 {
    FIRST_ARTIST + (mix(id, 20) % ARTISTS.len() as u64) as i64
}

pub fn genre_of(id: i64) -> &'static str {
    GENRES[(mix(id, 21) % GENRES.len() as u64) as usize]
}

/// api-v2's track object. `media` is the base the transcoding links resolve against
/// (`<media>/<id>/hls`); None: SoundCloud's own host (never reachable from here).
pub fn track(id: i64, media: Option<&str>) -> Option<Value> {
    if !is_track(id) {
        return None;
    }
    let ms = 150_000 + (mix(id, 30) % 270_000) as i64;
    let policy = match id {
        70_011 | 70_027 => "SNIPPET",
        70_040 => "BLOCK",
        _ => "ALLOW",
    };
    let day = 1 + mix(id, 31) % 28;
    let month = 1 + mix(id, 32) % 12;
    let year = 2019 + mix(id, 33) % 7;
    let url = match media {
        Some(base) => format!("{}/{id}/hls", base.trim_end_matches('/')),
        None => format!("https://api-v2.soundcloud.com/media/soundcloud:tracks:{id}/fake/stream/hls"),
    };
    let artist = artist_of(id);
    Some(json!({
        "kind": "track", "id": id, "urn": format!("soundcloud:tracks:{id}"), "title": title(id),
        "duration": if policy == "SNIPPET" { 30_000 } else { ms }, "full_duration": ms,
        "policy": policy, "streamable": true, "genre": genre_of(id),
        "artwork_url": (mix(id, 34) % 9 != 0).then(|| image_url(&format!("artworks-fake-{id}-large.jpg"))),
        "waveform_url": match WAVE_BASE.get() {
            Some(base) => format!("{base}/wave/fake-{id}_m.json"),
            None => format!("https://wave.sndcdn.com/fake-{id}_m.json"),
        },
        "permalink_url": format!("https://soundcloud.com/fake/track-{id}"),
        "playback_count": 900 + mix(id, 35) % 4_000_000, "likes_count": 10 + mix(id, 36) % 90_000,
        "reposts_count": mix(id, 37) % 3_000, "comment_count": mix(id, 38) % 400,
        "tag_list": format!("{} \"late night\" fake", genre_of(id).to_lowercase().replace(' ', "")),
        "description": "Made-up track from the SwiftCloud test library.",
        "created_at": format!("{year}-{month:02}-{day:02}T12:00:00Z"),
        "user_id": artist, "user": user(artist),
        "media": {"transcodings": [{
            "url": url, "preset": "aac_160k", "quality": "sq",
            "format": {"protocol": "hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.2\""}
        }]}
    }))
}

/// A track's waveform JSON as wave.sndcdn.com serves it (1800 integer peaks, quiet intro,
/// a louder body and a fade, a different shape per track). Every ninth track has none
/// (404), like SoundCloud's tracks that were never analysed.
pub fn waveform(id: i64) -> Option<Value> {
    if !is_track(id) || id % 9 == 0 {
        return None;
    }
    let n = 1800;
    let samples: Vec<i64> = (0..n)
        .map(|i| {
            let t = i as f64 / n as f64;
            let envelope = (t * 12.0).min(1.0) * ((1.0 - t) * 14.0).min(1.0);
            let beat = 0.55 + 0.45 * ((t * (40.0 + (mix(id, 40) % 30) as f64) * std::f64::consts::TAU).sin()).abs();
            let noise = 0.5 + 0.5 * (mix(id, 41 + i as u64) % 1000) as f64 / 1000.0;
            (140.0 * envelope * beat * noise).round() as i64
        })
        .collect();
    Some(json!({"width": n, "height": 140, "samples": samples}))
}

/// Liked ids in the database, newest first.
pub fn db_likes() -> Vec<i64> {
    let mut ids: Vec<i64> = (FIRST_TRACK + 6..FIRST_TRACK + 54).rev().collect();
    // Two that SoundCloud has since removed (still liked; the Unavailable page lists them).
    ids.extend([70_060, 70_061]);
    ids
}

/// Liked ids on the server: six newer likes, one unliked elsewhere, the removed two
/// still in the list (api-v2 keeps returning ids of deleted tracks).
pub fn server_likes() -> Vec<i64> {
    let mut ids: Vec<i64> = (FIRST_TRACK..FIRST_TRACK + 6).rev().collect();
    ids.extend(db_likes().into_iter().filter(|&id| id != 70_020));
    ids
}

/// Tracks the server answers 404 for.
pub fn removed() -> HashSet<i64> {
    HashSet::from([70_060, 70_061])
}

#[derive(Clone)]
pub struct FakePlaylist {
    pub id: i64,
    pub title: String,
    pub owner: i64,
    pub ids: Vec<i64>,
    pub album: bool,
    pub public: bool,
    pub description: Option<String>,
}

/// The account's own playlists and albums, then the liked ones (others' sets). The
/// archive is 620 tracks: a main playlist plus one hidden "(1 of 1 - UBC)" part.
pub fn playlists() -> (Vec<FakePlaylist>, Vec<FakePlaylist>) {
    let p = |id, title: &str, owner, ids: Vec<i64>, album, public| FakePlaylist {
        id,
        title: title.to_string(),
        owner,
        ids,
        album,
        public,
        description: None,
    };
    let archive: Vec<i64> = (ARCHIVE_FIRST..ARCHIVE_FIRST + ARCHIVE_LEN).collect();
    let mut part = p(9_101, "Everything Archive (1 of 1 - UBC)", ME, archive[500..].to_vec(), false, false);
    part.description = Some(swiftcloud_core::playlist_parts::description("Everything Archive", 9_100));
    let own = vec![
        p(9_001, "Late Night Drive", ME, (70_010..70_022).collect(), false, true),
        p(
            9_002,
            "Focus Flow",
            ME,
            vec![70_030, 70_031, 70_033, 70_034, 70_036, 70_040, 70_042, 70_044, 70_045],
            false,
            false,
        ),
        p(9_003, "Sunday Morning", ME, (70_046..70_053).collect(), false, true),
        p(9_100, "Everything Archive", ME, archive[..500].to_vec(), false, false),
        part,
        p(9_004, "Glass Coast", ME, (70_062..70_068).collect(), true, true),
    ];
    let liked = vec![
        p(9_201, "Warehouse Classics", FIRST_ARTIST + 6, (70_054..70_064).collect(), false, true),
        p(9_202, "Halcyon Bloom — Tides EP", FIRST_ARTIST + 8, (70_066..70_072).collect(), true, true),
    ];
    (own, liked)
}

/// Playlists that aren't in the account (home picks, search results): only api-v2 knows
/// them, so a page that opens one has to fetch the tracks past the first five.
pub fn other_playlists() -> Vec<FakePlaylist> {
    let p = |id, title: &str, owner, ids: Vec<i64>, album| FakePlaylist {
        id,
        title: title.to_string(),
        owner,
        ids,
        album,
        public: true,
        description: Some("Picked by the made-up editors.".to_string()),
    };
    vec![
        p(
            9_301,
            "Fresh Finds",
            FIRST_ARTIST + 3,
            // Tracks the account hasn't liked (see `server_likes`), so the page has to fetch them.
            vec![70_055, 70_056, 70_057, 70_058, 70_059, 70_069, 70_070, 70_071, 70_072, 70_020, 70_062, 70_063],
            false,
        ),
        p(9_302, "Paper Skies — Deluxe", FIRST_ARTIST + 5, (70_020..70_031).collect(), true),
    ]
}

/// api-v2's playlist object (the first five tracks hydrated, the rest stubs).
pub fn playlist_json(p: &FakePlaylist, media: Option<&str>) -> Value {
    let tracks: Vec<Value> = p
        .ids
        .iter()
        .enumerate()
        .map(|(i, &id)| match i < 5 {
            true => track(id, media).unwrap_or_else(|| json!({"id": id, "kind": "track"})),
            false => json!({"id": id, "kind": "track", "policy": "ALLOW"}),
        })
        .collect();
    json!({
        "kind": "playlist", "id": p.id, "urn": format!("soundcloud:playlists:{}", p.id), "title": &p.title,
        "track_count": p.ids.len(), "sharing": if p.public { "public" } else { "private" },
        "is_album": p.album, "set_type": if p.album { "ep" } else { "" },
        "description": p.description, "user": user(p.owner), "tracks": tracks,
        "likes_count": 3 + p.id % 40,
        "artwork_url": image_url(&format!("artworks-fake-set-{}-large.jpg", p.id)),
        "permalink_url": format!("https://soundcloud.com/fake/sets/{}", p.id),
        "created_at": "2024-05-01T10:00:00Z",
    })
}

/// Every artwork / avatar URL the fake library uses (for `db-fake --art`).
pub fn artwork_urls() -> Vec<String> {
    let mut out: Vec<String> = (FIRST_TRACK..FIRST_TRACK + TRACKS)
        .filter_map(|id| track(id, None))
        .filter_map(|t| t["artwork_url"].as_str().map(str::to_string))
        .collect();
    let (own, liked) = playlists();
    out.extend(own.iter().chain(&liked).map(|p| format!("https://i1.sndcdn.com/artworks-fake-set-{}-large.jpg", p.id)));
    out.extend(
        artist_ids().into_iter().chain([ME]).map(|id| format!("https://i1.sndcdn.com/avatars-fake-{id}-large.jpg")),
    );
    out
}

// ---------------------------------------------------------------- feed, home, comments

const COMMENT_LINES: [&str; 12] = [
    "this one is on repeat",
    "the drop at the end, wow",
    "who else is listening at 3am",
    "that bassline",
    "perfect for a long drive",
    "needs a vinyl release",
    "first!",
    "the mix on this is so clean",
    "took me right back to 2016",
    "can you share the sample pack?",
    "the second half hits different",
    "saving this for my wedding playlist",
];

/// Seconds since the Unix epoch.
pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn iso(unix: i64) -> String {
    swiftcloud_core::cache::swift::iso8601(unix)
}

/// How many comments the fake server holds for a track (the track's own count, capped
/// so the busiest ones have a second page of 50 and no more).
pub fn comment_total(track: i64) -> usize {
    ((mix(track, 38) % 400) as usize).min(120)
}

/// The comment ids of a track are `COMMENT_BASE + track * 1000 + i`.
const COMMENT_BASE: i64 = 1_000_000;

pub fn comment_id(track: i64, i: usize) -> i64 {
    COMMENT_BASE + track * 1000 + i as i64
}

/// (track, index) of a generated comment id.
pub fn comment_parts(id: i64) -> Option<(i64, usize)> {
    let n = id.checked_sub(COMMENT_BASE).filter(|n| *n >= 0)?;
    let (track, i) = (n / 1000, (n % 1000) as usize);
    (is_track(track) && i < comment_total(track)).then_some((track, i))
}

/// Who wrote a generated comment.
pub fn comment_author(id: i64) -> Option<i64> {
    comment_parts(id).map(|(track, i)| commenter(track, i))
}

fn commenter(track: i64, i: usize) -> i64 {
    if mix(track, 200 + i as u64) % 7 == 5 {
        ME
    } else {
        artist_ids()[(mix(track, 300 + i as u64) % 12) as usize]
    }
}

fn handle_of(id: i64) -> String {
    user(id)
        .and_then(|u| u["permalink_url"].as_str().and_then(|p| p.rsplit('/').next()).map(str::to_string))
        .unwrap_or_default()
}

/// A comment as api-v2 serves it, newest first. Every third is a root; the two after
/// it are replies at the same position (how SoundCloud threads them).
pub fn comment(track: i64, i: usize) -> Value {
    let root = i - i % 3;
    let ms = 150_000 + (mix(track, 30) % 270_000) as i64;
    let at = (mix(track, 100 + root as u64) % ms as u64) as i64;
    let author = commenter(track, i);
    let mut body = COMMENT_LINES[(mix(track, 400 + i as u64) % COMMENT_LINES.len() as u64) as usize].to_string();
    if i != root {
        body = format!("@{} {body}", handle_of(commenter(track, root)));
    }
    json!({
        "kind": "comment", "id": comment_id(track, i), "body": body, "timestamp": at,
        "track_id": track, "created_at": iso(now() - 600 - (i as i64) * 2_700),
        "user_id": author, "user": user(author),
    })
}

/// A comment the signed-in account posted through the mock's official API.
pub fn posted_comment(id: i64, track: i64, body: &str, at: Option<i64>, created: i64) -> Value {
    json!({
        "kind": "comment", "id": id, "body": body, "timestamp": at, "track_id": track,
        "created_at": iso(created), "user_id": ME, "user": user(ME),
    })
}

/// Reactions the fake GraphQL gateway reports for a comment: (likes, liked by me).
pub fn comment_likes(id: i64) -> (u64, bool) {
    (mix(id, 500) % 40, mix(id, 501) % 11 == 0)
}

/// Feed length on the fake server.
pub const STREAM_LEN: usize = 40;

/// What the entry at `i` of the stream is: (type, actor, track, playlist index). Types
/// cycle through uploads, reposts, a playlist and a like, newest first.
pub fn stream_entry(i: usize) -> (&'static str, i64, Option<i64>, Option<usize>) {
    let actor = artist_ids()[i % 12];
    let track = FIRST_TRACK + (mix(i as i64, 600) % TRACKS as u64) as i64;
    match i % 7 {
        0 | 3 => ("track", actor, Some(track), None),
        1 | 5 => ("track-repost", actor, Some(track), None),
        2 => ("playlist", actor, None, Some(i % 2)),
        4 => ("playlist-repost", actor, None, Some(i % 2)),
        _ => ("track-like", actor, Some(track), None),
    }
}

pub fn stream_caption(i: usize) -> Option<&'static str> {
    (i % 7 == 1).then_some("Had to share this one with you all.")
}

pub fn stream_time(i: usize) -> String {
    iso(now() - 1_200 - (i as i64) * 5_400)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The made-up images are well-formed PNGs of the shape their name asks for, the same
    /// every time and different per name (the desktop decodes them in its own tests).
    #[test]
    fn images_are_pngs_per_name() {
        let dims = |png: &[u8]| {
            assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
            assert_eq!(&png[12..16], b"IHDR");
            assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
            (u32::from_be_bytes(png[16..20].try_into().unwrap()), u32::from_be_bytes(png[20..24].try_into().unwrap()))
        };
        let cover = image_png("artworks-fake-70001-large.jpg");
        assert_eq!(dims(&cover), (96, 96));
        assert_eq!(dims(&image_png("visuals-fake-5001-original.jpg")), (310, 65));
        assert_eq!(cover, image_png("artworks-fake-70001-large.jpg"));
        assert_ne!(cover, image_png("artworks-fake-70002-large.jpg"));
    }
}
