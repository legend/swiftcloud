//! Live probes for the premium (Go+) delivery: they talk to SoundCloud with this
//! machine's session, so they run only on request —
//! `cargo test -p swiftcloud-core --release -- --ignored --nocapture`. The session is
//! the app's own store: a refresh through it writes the rotated token back where the
//! app reads it, exactly as the app's start-up would.

use crate::api::ApiClient;
use crate::clearaudio::{self, Profile};
use rusqlite::OpenFlags;

/// The app's cache, where the app keeps it.
fn app_db() -> std::path::PathBuf {
    let base = std::env::var("APPDATA").expect("APPDATA");
    std::path::Path::new(&base).join("SwiftCloud").join("db.sqlite")
}

/// The app's api-v2 client: its session (the web `oauth_token`), as the resolver's does.
fn client() -> ApiClient {
    let db = crate::cache::CacheStore::open(app_db()).expect("the app's db");
    let token = crate::session::stored_token(&db).expect("the app has no api-v2 session");
    ApiClient::new(Some(token))
}

/// A premium-delivery track from the cache: its details carry the encrypted-HLS transcode.
fn a_premium_track_id(db: &rusqlite::Connection) -> i64 {
    db.query_row("SELECT id FROM tracks WHERE json LIKE '%ctr-encrypted-hls%' ORDER BY id LIMIT 1", [], |r| r.get(0))
        .expect("no premium-delivery track in the app's cache")
}

/// `standardize` has to turn one real Go+ stream into a plain MP4: the Widevine grant,
/// the per-sample decrypt and the `enca` → `mp4a` patch against the real servers.
#[test]
#[ignore]
fn the_real_go_plus_track_standardizes() {
    let client = client();
    let db = rusqlite::Connection::open_with_flags(app_db(), OpenFlags::SQLITE_OPEN_READ_ONLY).expect("the app's db");
    let id = std::env::var("SWIFTCLOUD_PROBE_TRACK")
        .ok()
        .map(|v| v.parse::<i64>().expect("track id"))
        .unwrap_or_else(|| a_premium_track_id(&db));
    let track = client.track(id).expect("track details");
    assert!(clearaudio::is_premium(&track), "track {id} is not premium-delivery");
    // The profile this machine plays with: the installed one, else the embedded stand-in.
    let installed = app_db().parent().unwrap().join("clearaudio").join("profile.bin");
    let profile = Profile(std::fs::read(&installed).unwrap_or_else(|_| clearaudio::EMBEDDED_PROFILE.to_vec()));
    let audio = clearaudio::standardize(&client, &track, &profile).expect("the premium stream didn't standardize");
    assert!(audio.bytes.len() > 10_000, "the standardized file is {} bytes", audio.bytes.len());
    assert_eq!(&audio.bytes[4..8], b"ftyp", "not an MP4");
    let head = &audio.bytes[..audio.bytes.len().min(4096)];
    assert!(head.windows(4).any(|w| w == b"mp4a"), "no mp4a track in the head");
    println!("track {id}: {} bytes of plain mp4", audio.bytes.len());
}

/// The player's actual route for the cached track: the library hands over the json the
/// app stored (a search's or a like's), the resolver picks the stream. A cached copy from
/// before the sign-in may not know the track is premium-delivery — then the engine never
/// reaches clearaudio and the track plays as a snippet or not at all.
#[test]
#[ignore]
fn the_real_go_plus_track_routes_from_the_cache() {
    let client = std::sync::Arc::new(client());
    let db = rusqlite::Connection::open_with_flags(app_db(), OpenFlags::SQLITE_OPEN_READ_ONLY).expect("the app's db");
    let id = std::env::var("SWIFTCLOUD_PROBE_TRACK")
        .ok()
        .map(|v| v.parse::<i64>().expect("track id"))
        .unwrap_or_else(|| a_premium_track_id(&db));
    let raw: Vec<u8> = db
        .query_row("SELECT json FROM tracks WHERE id = ?", [id], |r| r.get(0))
        .unwrap_or_else(|_| panic!("track {id} isn't in the app's cache"));
    let json: serde_json::Value = serde_json::from_slice(&raw).expect("cached json");
    let track = crate::model::Track::from_json(&json).expect("cached track parses");
    let enhanced = track.transcodings.iter().any(|t| crate::model_util::is_enhanced_delivery(t.encryption.as_deref()));
    println!(
        "track {id}: cached transcodings = {:?}",
        track.transcodings.iter().map(|t| (t.kind, t.encryption.clone(), t.quality.clone())).collect::<Vec<_>>()
    );
    assert!(enhanced, "the cached copy of track {id} does not know it is premium-delivery");
    let resolver = crate::stream::StreamResolver::new(client);
    let stream = resolver.stream(&track).expect("the resolver didn't resolve");
    assert!(stream.url.starts_with(&crate::media_gate::base()), "expected the premium marker, got {}", stream.url);
    println!("track {id}: routed to the premium marker");
}

/// What the engine's client sees on the endpoints the sync and the downloads use: the
/// batch that fills the cache and the single fetch that refreshes a track.
#[test]
#[ignore]
fn what_the_endpoints_return_for_transcodings() {
    let client = client();
    let single = client.get("tracks/23907786", &[]).expect("single fetch");
    println!(
        "single: {} transcodings",
        single.get("transcodings").map(|t| t.as_array().map(Vec::len).unwrap_or(0)).unwrap_or(0)
    );
    let batch = client.get("tracks", &[("ids", "23907786,66520196")]).expect("batch fetch");
    let list = batch.as_array().cloned().unwrap_or_default();
    for t in &list {
        println!(
            "batch {}: {} transcodings",
            t.get("id").map(|i| i.to_string()).unwrap_or_else(|| "?".into()),
            t.get("transcodings").map(|t| t.as_array().map(Vec::len).unwrap_or(0)).unwrap_or(0)
        );
    }
}

/// Where the fresh response keeps its renditions: the top level, or `media`?
#[test]
#[ignore]
fn where_do_the_renditions_live() {
    let client = client();
    for _ in 0..3 {
        let j = client.get("tracks/23907786", &[]).expect("fetch");
        let top = j.get("transcodings").and_then(|t| t.as_array()).map(Vec::len);
        let media = j.get("media").map(|m| m.get("transcodings").and_then(|t| t.as_array()).map(Vec::len));
        println!("top={top:?} media={media:?} keys={}", {
            let mut k: Vec<String> = j.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
            k.sort();
            k.join(",")
        });
    }
}

/// Which sources carry the renditions: the likes listing that fills the cache, the batch
/// that refreshes it, and the single fetch. (They live under `media.transcodings`.)
#[test]
#[ignore]
fn which_sources_carry_the_renditions() {
    let client = client();
    let count = |j: &serde_json::Value| {
        j.get("media").and_then(|m| m.get("transcodings")).and_then(|t| t.as_array()).map(Vec::len)
    };
    let likes = client.get("users/990173761/likes", &[("limit", "3"), ("offset", "0")]).expect("likes listing");
    for item in likes["collection"].as_array().expect("collection") {
        let t = &item["track"];
        println!("likes {}: {:?}", t["id"], count(t));
    }
    let batch = client.get("tracks", &[("ids", "23907786,66520196")]).expect("batch");
    for t in batch.as_array().unwrap_or(&Vec::new()) {
        println!("batch {}: {:?}", t["id"], count(t));
    }
    let single = client.get("tracks/23907786", &[]).expect("single");
    println!("single {}: {:?}", single["id"], count(&single));
}

/// What the app's Connect does on this machine, step by step, with the answers printed:
/// the quiet mint's verdict, then the authorize URL the visible flow would open.
#[test]
#[ignore]
fn what_does_connect_do_here() {
    let s = crate::auth::OfficialSession::new(crate::test_stores::sync_store());
    match crate::browser::mint_from_system(&s) {
        Ok(c) => println!("mint: ok ({} cookies)", c.len()),
        Err(e) => println!("mint: needs the browser — {:?}", e),
    }
    match s.authorize_url() {
        Ok(url) => println!("authorize: ok, {} chars, starts {}", url.len(), &url[..40.min(url.len())]),
        Err(e) => println!("authorize: FAILED — {e}"),
    }
}
