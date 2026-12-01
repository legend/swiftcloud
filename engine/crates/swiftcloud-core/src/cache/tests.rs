//! Compatibility tests against databases built the way the Swift app builds them: the
//! DDL below is copied verbatim from CoreKit (not from `schema.rs`), and rows are
//! inserted with CoreKit's statements and `JSONEncoder` output (escaped slashes,
//! camelCase keys, reference-date numbers, `"rawJSON":""`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rusqlite::{params, Connection};
use serde_json::Value;

use super::*;

/// `CacheStore.createSchema` (CacheStore.swift), each literal as Swift sees it.
const SWIFT_SCHEMA: &[&str] = &[
    r#"CREATE TABLE IF NOT EXISTS kv(
    key TEXT PRIMARY KEY,
    value BLOB
)"#,
    r#"CREATE TABLE IF NOT EXISTS tracks(
    id INTEGER PRIMARY KEY, json BLOB, title TEXT, user_id INTEGER,
    duration_ms INTEGER, artwork_url TEXT, waveform_url TEXT, permalink TEXT,
    playable INTEGER, fetched_at INTEGER
)"#,
    "CREATE INDEX IF NOT EXISTS idx_tracks_user ON tracks(user_id)",
    r#"CREATE TABLE IF NOT EXISTS users(
    id INTEGER PRIMARY KEY, json BLOB, username TEXT, avatar_url TEXT, fetched_at INTEGER
)"#,
    r#"CREATE TABLE IF NOT EXISTS playlists(
    id INTEGER PRIMARY KEY, json BLOB, title TEXT, owner_id INTEGER,
    track_count INTEGER, fetched_at INTEGER
)"#,
    r#"CREATE TABLE IF NOT EXISTS like_index(
    track_id INTEGER PRIMARY KEY, position INTEGER, liked_at TEXT, deleted INTEGER DEFAULT 0
)"#,
    r#"CREATE TABLE IF NOT EXISTS playlist_tracks(
    playlist_id INTEGER, position INTEGER, track_id INTEGER,
    PRIMARY KEY(playlist_id, position)
)"#,
    r#"CREATE TABLE IF NOT EXISTS history(
    played_at INTEGER PRIMARY KEY, track_id INTEGER, context TEXT
)"#,
    r#"CREATE TABLE IF NOT EXISTS artwork_cache(
    url_hash TEXT PRIMARY KEY, path TEXT, size INTEGER, last_used INTEGER
)"#,
    r#"CREATE TABLE IF NOT EXISTS waveforms(
    url_hash TEXT PRIMARY KEY, path TEXT, last_used INTEGER
)"#,
    r#"CREATE TABLE IF NOT EXISTS offline_tracks(
    track_id INTEGER PRIMARY KEY, path TEXT, bytes INTEGER, state TEXT,
    progress REAL, added_at INTEGER
)"#,
    r#"CREATE TABLE IF NOT EXISTS local_tracks(
    id TEXT PRIMARY KEY, path TEXT, title TEXT, artist TEXT, album TEXT,
    duration_ms INTEGER, artwork_path TEXT, added_at INTEGER
)"#,
    // CacheStore.unavailableSchema (Unavailable.swift)
    r#"CREATE TABLE IF NOT EXISTS unavailable_tracks(
    account_id INTEGER, track_id INTEGER, source TEXT, source_title TEXT,
    reason TEXT, first_seen INTEGER, last_seen INTEGER,
    PRIMARY KEY(account_id, track_id, source)
)"#,
    r#"CREATE TABLE IF NOT EXISTS playlist_drops(
    playlist_id INTEGER, track_id INTEGER, playlist_title TEXT, dropped_at INTEGER,
    PRIMARY KEY(playlist_id, track_id)
)"#,
];

/// OfflineManager.init (Offline.swift).
const SWIFT_MESSAGE_COLUMN: &str = "ALTER TABLE offline_tracks ADD COLUMN message TEXT";

const ACCOUNT: i64 = 42;

/// id, typeof(json), user_id, duration_ms, artwork_url, permalink, playable, fetched_at
type TrackColumns = (i64, String, Option<i64>, i64, Option<String>, Option<String>, i64, i64);

/// A scratch directory removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("swiftcloud-cache-test-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn db(&self) -> PathBuf {
        self.0.join("db.sqlite")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A database exactly as SQLiteDatabase.init + CacheStore + OfflineManager leave it.
fn swift_db(path: &Path, with_message: bool) -> Connection {
    let c = Connection::open(path).unwrap();
    c.busy_timeout(std::time::Duration::from_millis(5000)).unwrap();
    c.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).unwrap();
    c.execute_batch("PRAGMA synchronous=NORMAL").unwrap();
    for sql in SWIFT_SCHEMA {
        c.execute_batch(sql).unwrap();
    }
    if with_message {
        c.execute_batch(SWIFT_MESSAGE_COLUMN).unwrap();
    }
    c
}

fn master(path: &Path) -> Vec<(String, String, String, Option<String>)> {
    let c = Connection::open(path).unwrap();
    let mut stmt = c.prepare("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name").unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
}

// ------------------------------------------------------- JSONEncoder output samples

/// `JSONEncoder().encode(track)` for a fully populated track (Swift escapes `/`).
const SWIFT_TRACK_101: &str = r#"{"id":101,"title":"Minute (feat. Someone)","user":{"id":7,"username":"Artist A","fullName":"Artist Aye","avatarURL":"https:\/\/i1.sndcdn.com\/avatars-000-large.jpg","permalinkURL":"https:\/\/soundcloud.com\/artist-a","followersCount":1200,"verified":true,"city":"Berlin","rawJSON":""},"userID":7,"durationMS":265404,"artworkURL":"https:\/\/i1.sndcdn.com\/artworks-101-large.jpg","waveformURL":"https:\/\/wave.sndcdn.com\/abc_m.json","permalinkURL":"https:\/\/soundcloud.com\/artist-a\/minute","playCount":37390010,"likesCount":5300,"repostsCount":12,"commentCount":3,"genre":"Hip-hop","createdAt":716000000.25,"isStreamable":true,"policy":"ALLOW","transcodings":[{"url":"https:\/\/api-v2.soundcloud.com\/media\/soundcloud:tracks:101\/aa\/stream\/hls","kind":"hls","mimeType":"audio\/mp4; codecs=\"mp4a.40.2\"","quality":"hq","preset":"aac_256k"},{"url":"https:\/\/api-v2.soundcloud.com\/media\/soundcloud:tracks:101\/bb\/stream\/progressive","kind":"progressive","mimeType":"audio\/mpeg","quality":"sq","preset":"mp3_1_0"},{"url":"https:\/\/api-v2.soundcloud.com\/media\/soundcloud:tracks:101\/cc\/stream\/hls","kind":"hls","mimeType":"audio\/mp4","quality":"hq","preset":"aac_256k","encryption":"ctr-encrypted-hls"}],"descriptionText":"line one\nline two","tags":["rap","hip hop"],"rawJSON":""}"#;

/// A minimal one: nil optionals left out, no user (local or stub-hydrated rows).
fn swift_track(id: i64, title: &str, policy: Option<&str>, streamable: bool) -> String {
    let policy = policy.map(|p| format!(r#","policy":"{p}""#)).unwrap_or_default();
    format!(
        r#"{{"id":{id},"title":"{title}","user":{{"id":{uid},"username":"Uploader {id}","verified":false,"rawJSON":""}},"userID":{uid},"durationMS":{d},"artworkURL":"https:\/\/i1.sndcdn.com\/artworks-{id}-large.jpg","isStreamable":{streamable}{policy},"transcodings":[],"tags":[],"rawJSON":""}}"#,
        uid = id + 1000,
        d = id * 1000,
    )
}

/// What early builds stored: the raw api-v2 object (snake_case).
const LEGACY_TRACK_301: &str = r#"{"id":301,"kind":"track","title":"Old Row","user_id":9,"duration":30000,"full_duration":201000,"artwork_url":null,"waveform_url":"https://wave.sndcdn.com/old_m.json","permalink_url":"https://soundcloud.com/old/row","playback_count":"77","genre":"","created_at":"2019-05-01T10:00:00Z","streamable":true,"policy":"SNIPPET","tag_list":"one \"two words\" three","user":{"id":9,"username":"Old User","avatar_url":"https://i1.sndcdn.com/avatars-old-large.jpg","permalink_url":"https://soundcloud.com/old","verified":false},"media":{"transcodings":[{"url":"https://api-v2.soundcloud.com/media/soundcloud:tracks:301/x/preview/hls","preset":"aac_160k","quality":"sq","format":{"protocol":"hls","mime_type":"audio/mp4; codecs=\"mp4a.40.2\""}}]}}"#;

fn swift_user(id: i64, username: &str, permalink: &str) -> String {
    format!(
        r#"{{"id":{id},"username":"{username}","avatarURL":"https:\/\/i1.sndcdn.com\/avatars-{id}-large.jpg","permalinkURL":"{permalink}","verified":false,"rawJSON":""}}"#
    )
}

/// `upsertPlaylists` stores `p.with(tracks: [])`.
fn swift_playlist(id: i64, title: &str, ids: &[i64], album: bool, artwork: Option<&str>) -> String {
    let artwork = artwork.map(|a| format!(r#","artworkURL":"{a}""#)).unwrap_or_default();
    format!(
        r#"{{"id":{id},"urn":"soundcloud:playlists:{id}","title":"{title}","owner":{owner},"trackCount":{n},"likesCount":2{artwork},"permalinkURL":"https:\/\/soundcloud.com\/me\/sets\/p{id}","isAlbum":{album},"isLocal":false,"tracks":[],"trackIDs":{ids:?},"isPublic":false,"createdAt":700000000,"rawJSON":""}}"#,
        owner = swift_user(ACCOUNT, "Me", "https:\\/\\/soundcloud.com\\/me-handle"),
        n = ids.len(),
    )
}

fn insert_track(c: &Connection, json: &str, fetched_at: i64) {
    let t: Value = serde_json::from_str(json).unwrap();
    let playable = t["isStreamable"].as_bool().unwrap_or(true) && t["policy"].as_str() != Some("BLOCK");
    c.execute(
        "INSERT OR REPLACE INTO tracks
    (id, json, title, user_id, duration_ms, artwork_url, waveform_url, permalink, playable, fetched_at)
VALUES (?,?,?,?,?,?,?,?,?,?)",
        params![
            t["id"].as_i64(),
            json.as_bytes(),
            t["title"].as_str(),
            t["userID"].as_i64().or(t["user_id"].as_i64()),
            t["durationMS"].as_i64().unwrap_or(0),
            t["artworkURL"].as_str(),
            t["waveformURL"].as_str(),
            t["permalinkURL"].as_str(),
            i64::from(playable),
            fetched_at
        ],
    )
    .unwrap();
}

fn kv(c: &Connection, key: &str, value: &[u8]) {
    c.execute("INSERT OR REPLACE INTO kv (key, value) VALUES (?,?)", params![key, value]).unwrap();
}

/// A signed-in account with likes, playlists, downloads, unavailable tracks, history,
/// local files and cache index rows, written with Swift's statements.
fn populate(c: &Connection) {
    insert_track(c, SWIFT_TRACK_101, 1_792_000_000);
    insert_track(c, &swift_track(102, "Second", None, true), 1_792_000_000);
    insert_track(c, &swift_track(103, "Blocked One", Some("BLOCK"), true), 1_792_000_000);
    insert_track(c, &swift_track(104, "Removed But Downloaded", None, true), 1_792_000_000);
    insert_track(c, &swift_track(105, "Removed", None, true), 1_792_000_000);
    insert_track(c, &swift_track(106, "Preview", Some("SNIPPET"), true), 1_792_000_000);
    c.execute(
        "INSERT OR REPLACE INTO tracks (id, json, title, user_id, duration_ms, artwork_url, waveform_url, permalink, \
         playable, fetched_at) VALUES (301, ?, 'Old Row', 9, 201000, NULL, NULL, NULL, 1, 1500000000)",
        [LEGACY_TRACK_301.as_bytes()],
    )
    .unwrap();

    // Like order (setLikeOrder): newest first by position, inserted out of order.
    // 999 is liked but not cached; 105 was removed; 104 removed but downloaded.
    for (id, pos) in [(102, 1), (101, 0), (103, 2), (999, 3), (104, 4), (105, 5), (106, 6), (301, 7)] {
        c.execute(
            "INSERT OR REPLACE INTO like_index (track_id, position, liked_at, deleted) VALUES (?,?,?,0)",
            params![id, pos, "2026-10-22T09:30:00Z"],
        )
        .unwrap();
    }

    c.execute(
        "INSERT OR REPLACE INTO users (id, json, username, avatar_url, fetched_at) VALUES (?,?,?,?,?)",
        params![ACCOUNT, swift_user(ACCOUNT, "Me", "https:\\/\\/soundcloud.com\\/me-handle").as_bytes(), "Me", "x", 1],
    )
    .unwrap();
    kv(c, "session.lastAccount", b"42");
    kv(c, "session.me.42", swift_user(ACCOUNT, "Me", "https:\\/\\/soundcloud.com\\/me-handle").as_bytes());
    kv(c, "session.token", br#"{"accessToken":"SECRET-DO-NOT-PRINT"}"#);
    kv(c, "likes.last_synced_at", b"1792661400.5");
    kv(c, "playlists.own.42", b"[901,900,902]");
    kv(c, "playlists.liked.42", b"[950]");
    kv(c, "playlists.parts.42", br#"{"900":[910]}"#);
    kv(c, "local.folders", br#"["\/Users\/me\/Music"]"#);

    for (id, title, ids, album, art) in [
        (900, "Long Mix", vec![101, 102], false, None),
        (901, "Road Trip", vec![104, 101], false, Some("https:\\/\\/i1.sndcdn.com\\/artworks-pl901-large.jpg")),
        (902, "My EP", vec![102], true, None),
        (950, "Liked Album", vec![], true, None),
    ] {
        c.execute(
            "INSERT OR REPLACE INTO playlists (id, json, title, owner_id, track_count, fetched_at) VALUES (?,?,?,?,?,?)",
            params![id, swift_playlist(id, title, &ids, album, art).as_bytes(), title, ACCOUNT, ids.len() as i64, 1],
        )
        .unwrap();
        for (i, tid) in ids.iter().enumerate() {
            c.execute(
                "INSERT OR REPLACE INTO playlist_tracks (playlist_id, position, track_id) VALUES (?,?,?)",
                params![id, i as i64, tid],
            )
            .unwrap();
        }
    }

    let note =
        "INSERT INTO unavailable_tracks (account_id, track_id, source, source_title, reason, first_seen, last_seen)
                    VALUES (?,?,?,?,?,?,?)";
    c.execute(note, params![ACCOUNT, 105, "likes", None::<String>, "removed", 1_792_000_100, 1_792_000_100]).unwrap();
    c.execute(note, params![ACCOUNT, 104, "likes", None::<String>, "removed", 1_792_000_100, 1_792_000_100]).unwrap();
    c.execute(note, params![ACCOUNT, 103, "likes", None::<String>, "blocked", 1_792_000_050, 1_792_000_050]).unwrap();
    c.execute(note, params![ACCOUNT, 777, "playlist:901", "Road Trip", "removed", 1_792_000_200, 1_792_000_200])
        .unwrap();
    // Another account's entry: not ours.
    c.execute(note, params![7, 101, "likes", None::<String>, "removed", 1, 1]).unwrap();
    c.execute(
        "INSERT OR IGNORE INTO playlist_drops (playlist_id, track_id, playlist_title, dropped_at) VALUES (?,?,?,?)",
        params![901, 778, "Road Trip", 1_792_000_300],
    )
    .unwrap();

    let offline = "INSERT OR REPLACE INTO offline_tracks (track_id, path, bytes, state, progress, added_at, message) \
                   VALUES (?,?,?,?,?,?,?)";
    c.execute(offline, params![104, "", 4_000_000, "ready", 1.0, 1_792_000_010, None::<String>]).unwrap();
    c.execute(offline, params![101, "", 5_000_000, "ready", 1.0, 1_792_000_020, "Kept from your listening cache"])
        .unwrap();
    c.execute(offline, params![102, "", 0, "queued", 0.0, 1_792_000_030, None::<String>]).unwrap();
    c.execute(offline, params![106, "", 0, "failed", 0, 1_792_000_040, "Not available"]).unwrap();

    c.execute(
        "INSERT OR REPLACE INTO local_tracks (id, path, title, artist, album, duration_ms, artwork_path, added_at) \
         VALUES (?,?,?,?,?,?,?,?)",
        params!["bbbb", "/Users/me/Music/b.mp3", "B Song", "Zed", None::<String>, 1000, None::<String>, 5],
    )
    .unwrap();
    c.execute(
        "INSERT OR REPLACE INTO local_tracks (id, path, title, artist, album, duration_ms, artwork_path, added_at) \
         VALUES (?,?,?,?,?,?,?,?)",
        params!["aaaa", "/Users/me/Music/a.flac", "A Song", "Abe", "LP", 2000, "/Users/me/Music/a.jpg", 5],
    )
    .unwrap();

    for (ms, id, ctx) in [(1_792_000_000_123i64, 101, "likes"), (1_792_000_100_000, 102, "server")] {
        c.execute("INSERT OR REPLACE INTO history (played_at, track_id, context) VALUES (?,?,?)", params![ms, id, ctx])
            .unwrap();
    }
    let art = "https://i1.sndcdn.com/artworks-101-t300x300.jpg";
    c.execute(
        "INSERT OR REPLACE INTO artwork_cache (url_hash, path, last_used) VALUES (?,?,?)",
        params![crate::hash::sha256_hex(art.as_bytes()), "/Users/me/Library/Caches/NativeCloud/artwork/x.jpg", 1],
    )
    .unwrap();
}

// ---------------------------------------------------------------------- tests

#[test]
fn schema_is_swifts() {
    let s = Scratch::new("schema");
    let swift_path = s.0.join("swift.sqlite");
    // The one column of our own (the classic app names its columns, so it doesn't mind).
    let swift = swift_db(&swift_path, true);
    swift.execute_batch(super::schema::RESTORED_COLUMN).unwrap();
    drop(swift);
    let rust_path = s.db();
    let store = CacheStore::open(&rust_path).unwrap();
    assert_eq!(master(&rust_path), master(&swift_path), "sqlite_master differs from a Swift-created file");
    let version: i64 = store.with_conn(|c| c.query_row("PRAGMA user_version", [], |r| r.get(0))).unwrap();
    assert_eq!(version, 0, "the Swift app keeps user_version at 0");
    drop(store);

    // Opening a Swift database changes nothing about its schema (and twice is fine).
    let before = master(&swift_path);
    drop(CacheStore::open(&swift_path).unwrap());
    drop(CacheStore::open(&swift_path).unwrap());
    assert_eq!(master(&swift_path), before);

    // An older Swift database without the offline message column gets it, like
    // OfflineManager adds it.
    let old = s.0.join("old.sqlite");
    drop(swift_db(&old, false));
    drop(CacheStore::open(&old).unwrap());
    assert_eq!(master(&old), master(&swift_path));
}

#[test]
fn connection_settings_match_swift() {
    let s = Scratch::new("pragmas");
    let store = CacheStore::open(s.db()).unwrap();
    assert_eq!(store.journal_mode().unwrap(), "wal");
    let (busy, sync): (i64, i64) = store
        .with_conn(|c| {
            Ok((
                c.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?,
                c.query_row("PRAGMA synchronous", [], |r| r.get(0))?,
            ))
        })
        .unwrap();
    assert_eq!(busy, 5000);
    assert_eq!(sync, 1, "synchronous=NORMAL");
}

#[test]
fn reads_swift_rows() {
    let s = Scratch::new("read");
    let c = swift_db(&s.db(), true);
    populate(&c);
    drop(c);
    let store = CacheStore::open(s.db()).unwrap();

    // Full mirror row.
    let t = store.track(101).unwrap().unwrap();
    assert_eq!(t.title, "Minute (feat. Someone)");
    assert_eq!(t.duration_ms, 265_404);
    assert_eq!(t.artwork_url.as_deref(), Some("https://i1.sndcdn.com/artworks-101-large.jpg"));
    assert_eq!(t.play_count, Some(37_390_010));
    assert_eq!(t.created_at, Some(716_000_000.25));
    assert_eq!(t.created_at_unix(), Some(716_000_000.25 + 978_307_200.0));
    assert_eq!(t.description_text.as_deref(), Some("line one\nline two"));
    assert_eq!(t.tags, ["rap", "hip hop"]);
    let u = t.user.as_ref().unwrap();
    assert_eq!((u.id, u.username.as_str(), u.verified, u.handle()), (7, "Artist A", true, "artist-a".to_string()));
    assert_eq!(t.transcodings.len(), 3);
    assert_eq!(t.transcodings[0].mime_type, r#"audio/mp4; codecs="mp4a.40.2""#);
    assert_eq!(t.transcodings[1].kind, TranscodingKind::Progressive);
    assert_eq!(t.transcodings[2].encryption.as_deref(), Some("ctr-encrypted-hls"));
    let m = t.to_model();
    assert_eq!((m.id, m.artist.as_deref(), m.duration_ms), (101, Some("Artist A"), 265_404));
    assert!(m.transcodings[0].is_decodable() && !m.transcodings[2].is_plain());

    // Legacy api-v2 row → TrackDTO rules.
    let old = store.track(301).unwrap().unwrap();
    assert_eq!(old.title, "Old Row");
    assert_eq!(old.duration_ms, 201_000, "full_duration first");
    assert_eq!(old.user_id, Some(9));
    assert_eq!(old.play_count, Some(77), "numeric strings are coerced");
    assert_eq!(old.genre, None, "empty genre is nil");
    assert_eq!(old.tags, ["one", "two words", "three"]);
    assert_eq!(old.created_at_unix(), Some(1_556_704_800.0));
    assert!(old.is_snippet());
    assert_eq!(old.user.as_ref().unwrap().avatar_url.as_deref(), Some("https://i1.sndcdn.com/avatars-old-large.jpg"));
    assert_eq!(old.transcodings[0].preset.as_deref(), Some("aac_160k"));

    // Bulk read: input order, uncached skipped, duplicates kept.
    let ids: Vec<i64> = store.tracks(&[102, 999, 101, 102]).unwrap().iter().map(|t| t.id).collect();
    assert_eq!(ids, [102, 101, 102]);
    assert_eq!(store.cached_track_ids(&[101, 999, 301]).unwrap(), HashSet::from([101, 301]));
    assert!(!store.track_is_fresh(101, None).unwrap(), "fetched in the past");

    // Likes: position order, not insertion order.
    assert_eq!(store.like_order().unwrap(), [101, 102, 103, 999, 104, 105, 106, 301]);
    assert_eq!(store.like_count().unwrap(), 8);
    assert_eq!(store.like_positions().unwrap()[&999], 3);

    // kv: account, numbers, ids, secrets stay redacted in Debug.
    assert_eq!(store.account_id().unwrap(), Some(ACCOUNT));
    assert_eq!(store.account().unwrap().unwrap().handle(), "me-handle");
    assert_eq!(store.likes_synced_at().unwrap(), Some(1_792_661_400.5));
    assert_eq!(store.own_playlist_ids(ACCOUNT).unwrap(), [901, 900, 902]);
    assert_eq!(store.playlist_parts(ACCOUNT).unwrap()[&900], [910]);
    assert_eq!(store.local_folders().unwrap(), ["/Users/me/Music"]);
    let secret = store.value("session.token").unwrap().unwrap();
    assert!(!format!("{secret:?}").contains("SECRET"));
    assert!(secret.expose().starts_with(b"{\"accessToken\""));

    // Playlists: index ids + cached tracks; Swift defaults.
    let p = store.playlist(901).unwrap().unwrap();
    assert_eq!((p.title.as_str(), p.track_ids.as_slice(), p.is_public), ("Road Trip", &[104, 101][..], false));
    assert_eq!(p.tracks.iter().map(|t| t.id).collect::<Vec<_>>(), [104, 101]);
    assert_eq!(p.owner.as_ref().unwrap().id, ACCOUNT);
    assert_eq!(p.created_at, Some(700_000_000.0));
    assert_eq!(store.playlist_track_ids(950).unwrap(), Vec::<i64>::new());

    // Unavailable: account-scoped, newest first, then like position.
    let un = store.unavailable_tracks(ACCOUNT).unwrap();
    let order: Vec<(i64, String)> = un.iter().map(|u| (u.track_id, u.source.key())).collect();
    assert_eq!(
        order,
        [(777, "playlist:901".into()), (104, "likes".into()), (105, "likes".into()), (103, "likes".into())],
        "first_seen DESC, then like position (104 before 105)"
    );
    assert_eq!(un[0].source, UnavailableSource::Playlist { id: 901, title: "Road Trip".into() });
    assert!(un[0].track.is_none());
    assert_eq!(un[3].reason, UnavailableReason::Blocked);
    assert_eq!(un[1].first_seen, 1_792_000_100);
    assert_eq!(un[1].track.as_ref().unwrap().title, "Removed But Downloaded");
    assert_eq!(
        store.unavailable_ids(ACCOUNT, "likes", Some(UnavailableReason::Removed)).unwrap(),
        HashSet::from([104, 105])
    );
    assert_eq!(store.pending_playlist_drops().unwrap()[0].track_id, 778);

    // Downloads (REAL and INTEGER progress both read), local files, history, index.
    let off = store.offline_rows().unwrap();
    assert_eq!(off.len(), 4);
    let failed = off.iter().find(|r| r.track_id == 106).unwrap();
    assert_eq!(
        (failed.state, failed.progress, failed.message.as_deref()),
        (OfflineState::Failed, 0.0, Some("Not available"))
    );
    assert_eq!(store.ready_track_ids().unwrap(), [101, 104], "newest first");
    let local = store.local_tracks().unwrap();
    assert_eq!(local.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(), ["aaaa", "bbbb"], "by artist");
    assert_eq!(local[0].album.as_deref(), Some("LP"));
    let plays = store.recent_plays(10).unwrap();
    assert_eq!(plays[0], Play { track_id: 102, played_at_ms: 1_792_000_100_000, context: "server".into() });
    assert_eq!(
        store.artwork_path("https://i1.sndcdn.com/artworks-101-t300x300.jpg").unwrap().as_deref(),
        Some("/Users/me/Library/Caches/NativeCloud/artwork/x.jpg")
    );
    assert_eq!(store.waveform_path("https://wave.sndcdn.com/abc_m.json").unwrap(), None);
}

#[test]
fn library_matches_the_app() {
    let s = Scratch::new("library");
    let c = swift_db(&s.db(), true);
    populate(&c);
    drop(c);
    let store = CacheStore::open(s.db()).unwrap();
    let lib = Library::new(&store).unwrap();

    let likes = lib.likes().unwrap();
    let ids: Vec<i64> = likes.iter().map(|t| t.id).collect();
    // 999 uncached, 105 removed; 104 removed but downloaded stays; 103 blocked stays.
    assert_eq!(ids, [101, 102, 103, 104, 106, 301]);
    let first = &likes[0];
    assert_eq!(first.artist, "Artist A");
    assert!(first.verified && first.downloaded && !first.unavailable && !first.snippet);
    assert_eq!(first.plays, Some(37_390_010));
    assert!(likes[2].unavailable, "BLOCK policy");
    assert!(likes[4].snippet);
    assert!(!likes[1].downloaded, "queued is not downloaded");
    assert_eq!(lib.likes_total().unwrap(), 8);

    let acct = lib.account().unwrap().unwrap();
    assert_eq!((acct.id, acct.username.as_str(), acct.handle.as_str()), (ACCOUNT, "Me", "me-handle"));

    let pls = lib.playlists().unwrap();
    let titles: Vec<&str> = pls.iter().map(|p| p.title.as_str()).collect();
    assert_eq!(titles, ["Road Trip", "Long Mix"], "kv order, albums left out");
    assert_eq!(pls[0].artwork_url.as_deref(), Some("https://i1.sndcdn.com/artworks-pl901-large.jpg"));
    assert_eq!(pls[1].artwork_url.as_deref(), Some("https://i1.sndcdn.com/artworks-101-large.jpg"), "first track's");
    assert_eq!(lib.liked_playlists().unwrap()[0].title, "Liked Album");

    let counts = lib.counts().unwrap();
    assert_eq!(
        counts,
        LibraryCounts {
            likes: 8,
            likes_listed: 6,
            unavailable: 4,
            own_playlists: 3,
            liked_playlists: 1,
            downloads_ready: 2,
            downloads_active: 1,
            local_tracks: 2,
            history: 2,
        }
    );

    // No account: nothing account-scoped, likes still listed (nothing hidden).
    let anon = Library::for_account(&store, None);
    assert_eq!(anon.likes().unwrap().len(), 7);
    assert!(anon.playlists().unwrap().is_empty() && anon.unavailable().unwrap().is_empty());
}

/// Keys `JSONEncoder` writes for these values (nil optionals omitted).
fn keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

#[test]
fn writes_rows_swift_can_decode() {
    let s = Scratch::new("write");
    let store = CacheStore::open(s.db()).unwrap();

    // A Swift row decoded and re-encoded keeps every key and value.
    let swift: Value = serde_json::from_str(SWIFT_TRACK_101).unwrap();
    let t = CachedTrack::decode(SWIFT_TRACK_101.as_bytes()).unwrap();
    let ours: Value = serde_json::from_slice(&t.encode()).unwrap();
    assert_eq!(ours, swift, "re-encoded track differs from JSONEncoder output");

    // A sparse track: exactly the keys Swift's synthesized encoder emits for it.
    let mut sparse = CachedTrack::new(5, "Sparse");
    sparse.user = Some(CachedUser::new(6, "U"));
    let v: Value = serde_json::from_slice(&sparse.encode()).unwrap();
    assert_eq!(keys(&v), ["durationMS", "id", "isStreamable", "rawJSON", "tags", "title", "transcodings", "user"]);
    assert_eq!(keys(&v["user"]), ["id", "rawJSON", "username", "verified"]);
    assert_eq!(v["rawJSON"], "");

    store.upsert_tracks_at(&[t.clone(), sparse.clone()], 1_792_000_000).unwrap();
    let row: TrackColumns = store
        .with_conn(|c| {
            c.query_row(
                "SELECT id, typeof(json), user_id, duration_ms, artwork_url, permalink, playable, fetched_at \
                 FROM tracks WHERE id = 101",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
            )
        })
        .unwrap();
    assert_eq!(
        row,
        (
            101,
            "blob".into(),
            Some(7),
            265_404,
            Some("https://i1.sndcdn.com/artworks-101-large.jpg".into()),
            Some("https://soundcloud.com/artist-a/minute".into()),
            1,
            1_792_000_000
        )
    );
    assert_eq!(store.track(101).unwrap().unwrap(), t);
    assert_eq!(store.track(5).unwrap().unwrap(), sparse);

    // Playlists: slim JSON with Swift's always-present keys; drops recorded and cleared.
    let mut p = CachedPlaylist::new(800, "Mix");
    p.owner = Some(CachedUser::new(ACCOUNT, "Me"));
    p.track_ids = vec![101, 5, 77];
    p.track_count = 3;
    p.tracks = vec![t.clone()];
    store.upsert_playlists(&[p.clone()]).unwrap();
    let json: Vec<u8> =
        store.with_conn(|c| c.query_row("SELECT json FROM playlists WHERE id = 800", [], |r| r.get(0))).unwrap();
    let pv: Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(
        keys(&pv),
        [
            "id",
            "isAlbum",
            "isLocal",
            "isPublic",
            "owner",
            "rawJSON",
            "title",
            "trackCount",
            "trackIDs",
            "tracks",
            "urn"
        ]
    );
    assert_eq!(pv["tracks"], Value::Array(vec![]));
    assert_eq!(store.playlist_track_ids(800).unwrap(), [101, 5, 77]);
    p.track_ids = vec![101, 77];
    store.upsert_playlists(&[p.clone()]).unwrap();
    assert_eq!(
        store.pending_playlist_drops().unwrap(),
        [PlaylistDrop { playlist_id: 800, track_id: 5, playlist_title: "Mix".into() }]
    );
    p.track_ids = vec![5, 101, 77];
    store.upsert_playlists(&[p.clone()]).unwrap();
    assert!(store.pending_playlist_drops().unwrap().is_empty(), "back in the playlist");
    // Liked playlists arrive without ids: the index is left alone.
    let mut stub = p.clone();
    stub.track_ids.clear();
    store.upsert_playlists(&[stub]).unwrap();
    assert_eq!(store.playlist_track_ids(800).unwrap(), [5, 101, 77]);
    store.delete_playlist(800).unwrap();
    assert!(store.playlist(800).unwrap().is_none());

    // Likes: liked_at is ISO 8601 like ISO8601DateFormatter.
    store.set_like_order(&[3, 1, 2]).unwrap();
    store.set_like(9, 3).unwrap();
    store.remove_like(1).unwrap();
    assert_eq!(store.like_order().unwrap(), [3, 2, 9]);
    let liked_at: String =
        store.with_conn(|c| c.query_row("SELECT liked_at FROM like_index LIMIT 1", [], |r| r.get(0))).unwrap();
    assert!(swift::parse_iso8601(&liked_at).is_some() && liked_at.ends_with('Z') && liked_at.len() == 20);

    // Unavailable: first_seen survives a re-check, last_seen and reason update.
    store.note_unavailable_at(ACCOUNT, &[3], "likes", None, UnavailableReason::Removed, 100).unwrap();
    store.note_unavailable_at(ACCOUNT, &[3], "likes", None, UnavailableReason::Blocked, 200).unwrap();
    let (first, last, reason): (i64, i64, String) = store
        .with_conn(|c| {
            c.query_row("SELECT first_seen, last_seen, reason FROM unavailable_tracks", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
        })
        .unwrap();
    assert_eq!((first, last, reason.as_str()), (100, 200, "blocked"));
    store.note_unavailable_at(ACCOUNT, &[2], "likes", None, UnavailableReason::Removed, 300).unwrap();
    store.mark_restored(ACCOUNT, &[3], "likes").unwrap();
    assert_eq!(store.unavailable_ids(ACCOUNT, "likes", None).unwrap(), HashSet::from([2]));

    // Downloads lifecycle as OfflineManager writes it.
    store.queue_offline(5).unwrap();
    store.set_offline_state(5, OfflineState::Downloading, 0.5, 1000, None).unwrap();
    store.set_offline_state(5, OfflineState::Ready, 1.0, 2000, None).unwrap();
    store.adopt_offline(6, 3000, "Kept").unwrap();
    let rows = store.offline_rows().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.state == OfflineState::Ready && r.path.is_empty()));
    store.remove_offline(6).unwrap();
    assert_eq!(store.ready_track_ids().unwrap(), [5]);

    // kv, history, local files, artwork/waveform index.
    store.set_ids("playlists.own.42", &[3, 2, 1]).unwrap();
    assert_eq!(store.value("playlists.own.42").unwrap().unwrap().expose(), b"[3,2,1]");
    store.delete_value("playlists.own.42").unwrap();
    assert_eq!(store.ids("playlists.own.42").unwrap(), None);
    store.record_play(5, "likes", 1_000).unwrap();
    store.record_play(6, "likes", 1_000).unwrap();
    assert_eq!(store.recent_plays(5).unwrap().len(), 1, "same millisecond replaces");
    store.clear_history().unwrap();
    store
        .upsert_local_tracks(&[LocalTrackRow {
            id: "id1".into(),
            path: "/m/a.mp3".into(),
            title: "A".into(),
            artist: None,
            album: None,
            duration_ms: 1,
            artwork_path: None,
            added_at: 0,
        }])
        .unwrap();
    store.set_local_folders(&["/m".into()]).unwrap();
    assert_eq!(store.local_tracks().unwrap().len(), 1);
    store.remove_all_local_tracks().unwrap();
    assert!(store.local_tracks().unwrap().is_empty() && store.local_folders().unwrap().is_empty());
    let wave = "https://wave.sndcdn.com/abc_m.json";
    store.set_waveform_path(Some("/tmp/w.json"), wave).unwrap();
    assert_eq!(store.waveform_path(wave).unwrap().as_deref(), Some("/tmp/w.json"));
    let hash: String = store.with_conn(|c| c.query_row("SELECT url_hash FROM waveforms", [], |r| r.get(0))).unwrap();
    assert_eq!(hash, crate::hash::sha256_hex(wave.as_bytes()));
    store.set_waveform_path(None, wave).unwrap();
    assert_eq!(store.waveform_path(wave).unwrap(), None);
}

#[test]
fn rust_written_database_reads_back_like_a_swift_one() {
    // Build the populate() data through the Rust API and compare the Library views.
    let s = Scratch::new("parity");
    let c = swift_db(&s.0.join("swift.sqlite"), true);
    populate(&c);
    drop(c);
    let swift_store = CacheStore::open(s.0.join("swift.sqlite")).unwrap();
    let rust_store = CacheStore::open(s.db()).unwrap();

    let ids = [101, 102, 103, 104, 105, 106, 301];
    rust_store.upsert_tracks(&swift_store.tracks(&ids).unwrap()).unwrap();
    rust_store.set_like_order(&swift_store.like_order().unwrap()).unwrap();
    for key in ["session.lastAccount", "session.me.42", "playlists.own.42", "playlists.liked.42"] {
        rust_store.set_value(key, swift_store.value(key).unwrap().unwrap().expose()).unwrap();
    }
    let pls: Vec<CachedPlaylist> =
        [900, 901, 902, 950].iter().map(|&id| swift_store.playlist(id).unwrap().unwrap()).collect();
    rust_store.upsert_playlists(&pls).unwrap();
    for u in swift_store.unavailable_tracks(ACCOUNT).unwrap() {
        let title = match &u.source {
            UnavailableSource::Playlist { title, .. } => Some(title.as_str()),
            UnavailableSource::Likes => None,
        };
        rust_store.note_unavailable_at(ACCOUNT, &[u.track_id], &u.source.key(), title, u.reason, u.first_seen).unwrap();
    }
    for r in swift_store.offline_rows().unwrap() {
        rust_store.queue_offline(r.track_id).unwrap();
        rust_store.set_offline_state(r.track_id, r.state, r.progress, r.bytes, r.message.as_deref()).unwrap();
    }

    let a = Library::new(&swift_store).unwrap();
    let b = Library::new(&rust_store).unwrap();
    assert_eq!(a.likes().unwrap(), b.likes().unwrap());
    assert_eq!(a.playlists().unwrap(), b.playlists().unwrap());
    assert_eq!(a.liked_playlists().unwrap(), b.liked_playlists().unwrap());
    let strip = |v: Vec<UnavailableTrack>| v.into_iter().map(|u| (u.track_id, u.source, u.reason)).collect::<Vec<_>>();
    assert_eq!(strip(a.unavailable().unwrap()), strip(b.unavailable().unwrap()));
    for &id in &ids {
        assert_eq!(swift_store.track(id).unwrap(), rust_store.track(id).unwrap(), "track {id}");
    }
}

#[test]
fn reader_alongside_writer_in_wal() {
    let s = Scratch::new("wal");
    let writer = Arc::new(CacheStore::open(s.db()).unwrap());
    let reader = CacheStore::open(s.db()).unwrap();
    let tracks: Vec<CachedTrack> = (0..200).map(|i| CachedTrack::new(i, format!("T{i}"))).collect();
    writer.upsert_tracks(&tracks).unwrap();
    writer.set_like_order(&(0..100).collect::<Vec<_>>()).unwrap();

    let done = Arc::new(AtomicBool::new(false));
    let w = {
        let (writer, done) = (writer.clone(), done.clone());
        std::thread::spawn(move || {
            for round in 0..60 {
                let n = if round % 2 == 0 { 200 } else { 100 };
                writer.set_like_order(&(0..n).collect::<Vec<_>>()).unwrap();
                writer.upsert_tracks(&[CachedTrack::new(10_000 + round, "new")]).unwrap();
            }
            done.store(true, Ordering::SeqCst);
        })
    };
    let mut reads = 0;
    while !done.load(Ordering::SeqCst) || reads < 50 {
        // Each read sees a whole like order, never a half-replaced one.
        let order = reader.like_order().unwrap();
        assert!(order.len() == 100 || order.len() == 200, "torn read: {}", order.len());
        assert_eq!(order, (0..order.len() as i64).collect::<Vec<_>>());
        assert!(Library::new(&reader).unwrap().likes().unwrap().len() >= 100);
        reads += 1;
    }
    w.join().unwrap();
    assert_eq!(reader.track(10_059).unwrap().unwrap().title, "new");
}

#[test]
fn app_database_copies_and_reads_the_wal() {
    let s = Scratch::new("copy");
    let source = s.db();
    // The "app": still running, its last writes only in the WAL.
    let app = swift_db(&source, true);
    app.execute_batch("PRAGMA wal_autocheckpoint=0").unwrap();
    populate(&app);
    assert!(PathBuf::from(format!("{}-wal", source.display())).is_file());
    let before = std::fs::read(&source).unwrap();

    let db = AppDatabase::open(Some(&source), true).unwrap();
    assert!(db.is_copy() && db.store().is_read_only());
    let lib = db.library().unwrap();
    assert_eq!(lib.likes_total().unwrap(), 8, "rows from the WAL are in the copy");
    assert!(db.store().set_value("x", b"y").is_err(), "read-only refuses writes");
    let counts = db.store().table_counts().unwrap();
    assert_eq!(counts.iter().find(|(t, _)| *t == "like_index").unwrap().1, Some(8));
    let scratch = db.store().path().parent().unwrap().to_path_buf();
    drop(db);
    assert!(!scratch.exists(), "scratch copy removed");
    assert_eq!(std::fs::read(&source).unwrap(), before, "source untouched");

    // A writable copy: writes stay in the copy.
    let db = AppDatabase::open(Some(&source), false).unwrap();
    db.store().set_like_order(&[]).unwrap();
    assert_eq!(db.store().like_count().unwrap(), 0);
    let n: i64 = app.query_row("SELECT COUNT(*) FROM like_index", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 8);
}

#[test]
fn default_paths_follow_the_platform() {
    let dirs = PlatformDirs {
        home: Some("/home/u".into()),
        xdg_data_home: Some("/data".into()),
        appdata: Some("C:/Users/u/AppData/Roaming".into()),
    };
    let got = default_database_path_in(&dirs).unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(got, PathBuf::from("/home/u/Library/Application Support/SwiftCloud/db.sqlite"));
    } else if cfg!(windows) {
        assert_eq!(got, PathBuf::from("C:/Users/u/AppData/Roaming/SwiftCloud/db.sqlite"));
    } else {
        assert_eq!(got, PathBuf::from("/data/SwiftCloud/db.sqlite"));
        // A relative XDG_DATA_HOME is ignored (the spec says so), HOME is the fallback.
        let relative = PlatformDirs { xdg_data_home: Some("data".into()), ..dirs.clone() };
        assert_eq!(
            default_database_path_in(&relative).unwrap(),
            PathBuf::from("/home/u/.local/share/SwiftCloud/db.sqlite")
        );
    }
    assert!(default_database_path_in(&PlatformDirs::default()).is_none());
    // Swift's defaultRoot sits next to the database.
    assert_eq!(default_downloads_root(&got), got.parent().unwrap().join("Offline"));
}

/// The rename: the library moves from NativeCloud to SwiftCloud once, the old name is left
/// pointing at it, and until the move a default run reads the old folder.
#[test]
fn the_legacy_folder_moves_once_and_points_at_the_new_one() {
    let s = Scratch::new("rename");
    let home = s.0.join("home");
    let dirs = PlatformDirs {
        home: Some(home.clone()),
        xdg_data_home: Some(home.join("data")),
        appdata: Some(home.join("appdata")),
    };
    let (new, legacy) = data_dirs_in(&dirs).unwrap();
    std::fs::create_dir_all(legacy.join("Offline/Files/7")).unwrap();
    std::fs::write(legacy.join("db.sqlite"), b"db").unwrap();
    std::fs::write(legacy.join("Offline/Files/7/audio.m4a"), b"audio").unwrap();
    // Before the move, the default database is the old one.
    assert_eq!(default_database_path_in(&dirs).unwrap(), legacy.join("db.sqlite"));

    assert_eq!(move_legacy_folder(&new, &legacy, true).unwrap(), FolderMove::Moved { linked: cfg!(unix) });
    assert_eq!(std::fs::read(new.join("Offline/Files/7/audio.m4a")).unwrap(), b"audio");
    assert_eq!(default_database_path_in(&dirs).unwrap(), new.join("db.sqlite"));
    if cfg!(unix) {
        // The classic app's path still reaches the same files.
        assert!(std::fs::symlink_metadata(&legacy).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(legacy.join("db.sqlite")).unwrap(), b"db");
    }
    // Once is enough: a second run, or a new folder that already exists, changes nothing.
    assert_eq!(move_legacy_folder(&new, &legacy, true).unwrap(), FolderMove::Nothing);
    let other = s.0.join("other-legacy");
    std::fs::create_dir_all(&other).unwrap();
    assert_eq!(move_legacy_folder(&new, &other, true).unwrap(), FolderMove::Nothing);
    assert!(other.is_dir(), "a real folder is never moved onto an existing one");
    // Nothing to move at all.
    assert_eq!(move_legacy_folder(&s.0.join("a"), &s.0.join("b"), true).unwrap(), FolderMove::Nothing);
}

#[test]
fn open_mode_creates_in_place_and_never_touches_a_source_when_scratch() {
    let s = Scratch::new("mode");
    // A first run: the folder and the database are made, writable, in place.
    let path = s.0.join("fresh/NativeCloud/db.sqlite");
    assert!(AppDatabase::open_mode(&path, OpenMode::InPlace, false, false).is_err(), "no create, no file");
    let db = AppDatabase::open_mode(&path, OpenMode::InPlace, false, true).unwrap();
    assert!(!db.is_copy());
    db.store().set_value("k", b"v").unwrap();
    drop(db);
    assert!(path.is_file());
    // A scratch copy of it ignores SWIFTCLOUD_DB_INPLACE and leaves the source alone.
    let before = std::fs::read(&path).unwrap();
    let copy = AppDatabase::open_mode(&path, OpenMode::Scratch, false, true).unwrap();
    assert!(copy.is_copy());
    copy.store().set_value("k", b"changed").unwrap();
    let scratch = copy.store().path().parent().unwrap().to_path_buf();
    drop(copy);
    assert!(!scratch.exists());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    // A scratch copy of a database that doesn't exist yet is an empty scratch database.
    let none = s.0.join("nothing.sqlite");
    let copy = AppDatabase::open_mode(&none, OpenMode::Scratch, true, true).unwrap();
    assert!(copy.is_copy() && !none.exists());
}

#[test]
fn read_only_in_place_on_an_older_database() {
    // A database from before the message column / without some tables still opens
    // read-only and reports what it has.
    let s = Scratch::new("ro");
    let c = Connection::open(s.db()).unwrap();
    c.execute_batch(SWIFT_SCHEMA[0]).unwrap();
    c.execute_batch(SWIFT_SCHEMA[10]).unwrap();
    c.execute(
        "INSERT INTO offline_tracks (track_id, path, bytes, state, progress, added_at) VALUES (1,'',0,'ready',1,0)",
        [],
    )
    .unwrap();
    drop(c);
    let store = CacheStore::open_read_only(s.db()).unwrap();
    let counts = store.table_counts().unwrap();
    assert_eq!(counts[0], ("kv", Some(0)));
    assert_eq!(counts.iter().find(|(t, _)| *t == "tracks").unwrap().1, None);
    assert_eq!(store.offline_rows().unwrap()[0].message, None);
}

/// The engine's storage seams on a database the Swift app wrote: the network layer and
/// the download manager read Swift's rows through `SyncStore` / `OfflineStore`, and
/// what they write back is the Codable JSON and the rows Swift reads.
#[test]
fn sync_and_offline_stores_round_trip_a_swift_database() {
    use crate::dto::{Playlist, TrackInfo};
    use crate::mock_http::shapes;
    use crate::offline_store::OfflineStore;
    use crate::sync_store::SyncStore;

    let s = Scratch::new("seams");
    populate(&swift_db(&s.db(), true));
    let store = CacheStore::open(s.db()).unwrap();

    // Swift's rows, as the network layer sees them.
    let t = SyncStore::track(&store, 101).unwrap();
    assert_eq!(
        (t.track.title.as_str(), t.artist_name(), t.track.duration_ms),
        ("Minute (feat. Someone)", "Artist A", 265_404)
    );
    assert_eq!(t.track.transcodings.len(), 3);
    assert_eq!(t.track.transcodings[2].encryption.as_deref(), Some("ctr-encrypted-hls"));
    assert_eq!(t.user.as_ref().unwrap().handle(), "artist-a");
    assert_eq!(t.created_at.as_deref(), Some("2023-09-10T00:53:20Z"), "reference date 716000000.25, whole seconds");
    assert_eq!((t.tags.clone(), t.play_count), (vec!["rap".to_string(), "hip hop".into()], Some(37_390_010)));
    let legacy = SyncStore::track(&store, 301).unwrap();
    assert_eq!((legacy.track.duration_ms, legacy.track.stream_duration_ms), (201_000, 30_000), "snippet");
    let p = SyncStore::playlist(&store, 901).unwrap();
    assert_eq!((p.track_ids.clone(), p.tracks.len(), p.is_public), (vec![104, 101], 2, false));
    assert_eq!(SyncStore::like_order(&store), vec![101, 102, 103, 999, 104, 105, 106, 301]);
    assert_eq!(SyncStore::value(&store, "session.lastAccount").as_deref(), Some("42"));
    assert_eq!(SyncStore::value(&store, "playlists.parts.42").as_deref(), Some(r#"{"900":[910]}"#));
    let un = SyncStore::unavailable(&store, ACCOUNT);
    assert_eq!(un.iter().map(|r| r.track_id).collect::<Vec<_>>(), vec![777, 104, 105, 103], "newest, then likes order");
    assert_eq!((un[0].source.as_str(), un[0].source_title.as_deref()), ("playlist:901", Some("Road Trip")));
    let drops = SyncStore::pending_playlist_drops(&store);
    assert_eq!((drops[0].track_id, drops[0].playlist_title.as_str()), (778, "Road Trip"));
    assert_eq!(SyncStore::recent_plays(&store, 1), vec![(1_792_000_100_000, 102, "server".to_string())]);
    assert_eq!(OfflineStore::all(&store).len(), 4);
    assert_eq!(store.get(101).unwrap().message.as_deref(), Some("Kept from your listening cache"));

    // An api-v2 track through the seam and back: the same fields, a mirror row.
    let fresh = TrackInfo::from_json(&shapes::track(5)).unwrap();
    SyncStore::upsert_tracks(&store, std::slice::from_ref(&fresh));
    let back = SyncStore::track(&store, 5).unwrap();
    assert_eq!(
        (back.track.title.as_str(), back.artist_name(), back.genre.as_deref(), back.created_at.as_deref()),
        ("Track 5", "Artist", Some("House"), Some("2024-01-02T03:04:05Z"))
    );
    assert_eq!((back.tags.clone(), back.user_id), (fresh.tags.clone(), Some(900)));
    assert_eq!(back.track.transcodings, fresh.track.transcodings);
    let json: Vec<u8> =
        store.with_conn(|c| c.query_row("SELECT json FROM tracks WHERE id = 5", [], |r| r.get(0))).unwrap();
    let mirror: CachedTrack = serde_json::from_slice(&json).expect("Swift's Codable shape");
    assert_eq!((mirror.created_at, mirror.user.unwrap().username), (Some(725_857_445.0), "Artist".to_string()));

    // A playlist with stubs: every id stored, the hydrated tracks cached.
    let pl = Playlist::from_json(&shapes::playlist(60, "Seam", ACCOUNT, &[5, 6, 7, 8, 9, 10, 11])).unwrap();
    SyncStore::upsert_playlists(&store, &[pl]);
    assert_eq!(store.playlist_track_ids(60).unwrap(), vec![5, 6, 7, 8, 9, 10, 11]);
    assert_eq!(SyncStore::playlist(&store, 60).unwrap().tracks.len(), 5);

    // The download index: the manager's row is Swift's (`path` empty, message kept).
    let rec = OfflineRecord {
        track_id: 5,
        bytes: 0,
        state: OfflineState::Queued,
        progress: 0.0,
        added_at: 1_792_000_500,
        message: None,
    };
    OfflineStore::insert(&store, &rec);
    OfflineStore::update(&store, 5, OfflineState::Failed, 0.25, 10, Some("why"));
    let row = store.offline_rows().unwrap().into_iter().find(|r| r.track_id == 5).unwrap();
    assert_eq!(
        (row.path.as_str(), row.state, row.progress, row.bytes, row.message.as_deref()),
        ("", OfflineState::Failed, 0.25, 10, Some("why"))
    );
    OfflineStore::delete(&store, 5);
    assert!(store.get(5).is_none());

    // Reopened by a fresh connection (another process): the writes are there.
    drop(store);
    let again = CacheStore::open_read_only(s.db()).unwrap();
    assert_eq!(SyncStore::track(&again, 5).unwrap().track.title, "Track 5");
}

fn playlist_json(id: i64, title: &str, description: Option<&str>) -> CachedPlaylist {
    let body = serde_json::json!({"id": id, "title": title, "descriptionText": description, "owner": {"id": ACCOUNT, "username": "me"}});
    CachedPlaylist::decode(body.to_string().as_bytes()).unwrap()
}

/// The Unavailable page lists a playlist once: its hidden "(k of n - UBC)" parts' notices
/// are the main's (the user's "hits" and "hits (1 of 1 - UBC)" were two groups).
#[test]
fn unavailable_notices_of_hidden_parts_belong_to_the_main_playlist() {
    let store = CacheStore::open_in_memory().unwrap();
    store
        .upsert_playlists(&[
            playlist_json(10, "hits", None),
            playlist_json(11, "hits (1 of 1 - UBC)", Some("Continues “hits”. [ubc:main=10]")),
            playlist_json(20, "mix", None),
            playlist_json(21, "mix (1 of 2 - UBC)", None),
            playlist_json(30, "other", None),
        ])
        .unwrap();
    // The library's record of its parts knows only hits'; mix's part is recognised by its
    // title (and its main by the base title and owner).
    store.set_ids("playlists.own.42", &[10, 20, 30]).unwrap();
    store.set_value("playlists.parts.42", br#"{"10":[11]}"#).unwrap();
    let note = |ids: &[i64], source: &str, title: &str, at: i64| {
        store.note_unavailable_at(ACCOUNT, ids, source, Some(title), UnavailableReason::Removed, at).unwrap();
    };
    note(&[1, 2], "playlist:10", "hits", 500);
    note(&[1], "playlist:11", "hits (1 of 1 - UBC)", 400);
    note(&[3], "playlist:21", "mix (1 of 2 - UBC)", 300);
    note(&[4], "playlist:30", "other", 200);
    note(&[1], "likes", "", 100);

    let list: Vec<(i64, String)> = store
        .unavailable_tracks(ACCOUNT)
        .unwrap()
        .iter()
        .map(|u| {
            let title = match &u.source {
                UnavailableSource::Playlist { title, .. } => title.clone(),
                UnavailableSource::Likes => "Liked".into(),
            };
            (u.track_id, format!("{} {title}", u.source.key()))
        })
        .collect();
    assert_eq!(
        list,
        [
            (1, "playlist:10 hits".into()),
            (2, "playlist:10 hits".into()),
            (3, "playlist:20 mix".into()),
            (4, "playlist:30 other".into()),
            (1, "likes Liked".into())
        ]
    );
    let first = store.unavailable_records(ACCOUNT).unwrap().into_iter().find(|r| r.source == "playlist:10").unwrap();
    assert_eq!((first.track_id, first.first_seen), (1, 400), "the earlier sighting, once");

    // Back: the part's row with the main's, or the entry would stay gone and be found back at
    // every check. A main row marked before that was so doesn't hold the part's up.
    store
        .with_conn(|c| c.execute("UPDATE unavailable_tracks SET restored_at = 600 WHERE source = 'playlist:10'", []))
        .unwrap();
    let back = |id: i64| {
        let all = store.unavailable_records(ACCOUNT).unwrap();
        all.into_iter().find(|r| r.track_id == id && r.source == "playlist:10").unwrap().restored_at
    };
    assert_eq!(back(1), None);
    assert_eq!(store.mark_restored(ACCOUNT, &[1, 2], "playlist:10").unwrap(), [1], "2 was known");
    assert!(back(1).is_some());
    assert!(store.mark_restored(ACCOUNT, &[1, 2], "playlist:10").unwrap().is_empty(), "said once");

    // Dismissing the main's entry clears the part's notice too, and nothing else.
    store.delete_unavailable(ACCOUNT, 1, "playlist:10").unwrap();
    let left: Vec<(i64, String)> =
        store.unavailable_records(ACCOUNT).unwrap().into_iter().map(|r| (r.track_id, r.source)).collect();
    assert_eq!(
        left,
        [
            (2, "playlist:10".to_string()),
            (3, "playlist:20".to_string()),
            (4, "playlist:30".to_string()),
            (1, "likes".to_string())
        ]
    );
    assert_eq!(store.part_mains(ACCOUNT, &[(11, "hits (1 of 1 - UBC)".into())]).unwrap()[&11].id, 10);
}
