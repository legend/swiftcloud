//! The stream cache end to end against the offline fixtures: a played AAC HLS stream is
//! kept as the Mac app's progressive MP4, replays from disk with no request, survives the
//! track being taken down, is filled in even when playback skipped past most of it, and
//! stays out for mixes, MP3 and encrypted streams.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::StreamCache;
use crate::api::ApiClient;
use crate::error::Error;
use crate::fixture::tests::server;
use crate::fixture::{decode_stereo, FixtureSpec};
use crate::local::{LocalLayout, LocalPackets};
use crate::source::open_track;
use crate::stream::StreamResolver;

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("swiftcloud-stream-cache-it-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(30), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn specs() -> Vec<FixtureSpec> {
    vec![
        FixtureSpec::aac("aac", 44_100, 2, 441.0, 262_144).segments(0.5),
        FixtureSpec::mp3_hls("mp3hls", 48_000, 2, 480.0, 96_000).segments(0.5),
    ]
}

#[test]
fn a_played_stream_is_kept_and_replays_with_no_network() {
    let Some(server) = server(specs()) else { return };
    let dir = scratch("replay");
    let cache = Arc::new(StreamCache::new(&dir));
    let resolver = server.resolver();
    resolver.set_stream_cache(Some(cache.clone()));
    let mut track = server.track("aac");
    track.duration_ms = 5_944;
    let (_, played) = decode_stereo(&resolver, &track).unwrap();
    wait_for("the track to be kept", || cache.contains(track.id));
    assert_eq!(played.len() / 2, 262_144);

    // The Mac app's layout: ftyp, moov, mdat in one progressive file.
    let file = cache.cached_file(track.id).unwrap();
    assert_eq!(file.file_name().unwrap().to_string_lossy(), format!("{}.m4a", track.id));
    assert_eq!(LocalPackets::open(&file).unwrap().layout, LocalLayout::ProgressiveMp4);
    let mut f = std::fs::File::open(&file).unwrap();
    let kinds: Vec<[u8; 4]> = crate::remux::top_level_boxes(&mut f).unwrap().iter().map(|b| b.kind).collect();
    assert_eq!(kinds, [*b"ftyp", *b"moov", *b"mdat"]);
    assert!(cache.total_bytes() > 0);

    // Replay: same samples, and the server hears nothing.
    let before = server.stats().requests;
    let (_, replayed) = decode_stereo(&resolver, &track).unwrap();
    assert!(played == replayed, "the cached copy decodes like the stream");
    assert_eq!(server.stats().requests, before, "instant replay, zero network");

    // The track is taken down (nothing signs any more): the copy still plays.
    let gone: crate::stream::Signer = Arc::new(|_, _| Err(Error::NotPlayable("taken down".into())));
    let offline = Arc::new(StreamResolver::with_signer(Arc::new(ApiClient::new(None)), gone));
    offline.set_stream_cache(Some(cache.clone()));
    let (_, from_cache) = decode_stereo(&offline, &track).unwrap();
    assert!(from_cache == played);
    // …and without the cache it doesn't.
    let bare = Arc::new(StreamResolver::with_signer(
        Arc::new(ApiClient::new(None)),
        Arc::new(|_, _| Err(Error::NotPlayable("taken down".into()))),
    ));
    assert!(decode_stereo(&bare, &track).is_err());

    // Clear Stream Cache.
    cache.clear();
    assert!(!cache.contains(track.id) && cache.total_bytes() == 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_whole_track_is_fetched_once_while_it_plays() {
    let Some(server) = server(specs()) else { return };
    let dir = scratch("while-playing");
    let cache = Arc::new(StreamCache::new(&dir));
    let resolver = server.resolver();
    resolver.set_stream_cache(Some(cache.clone()));
    let mut track = server.track("aac");
    track.duration_ms = 5_944;
    let before = server.stats().requests;
    // Playback is stalled after the first block (nothing reads on), yet the copy appears.
    let mut source = open_track(&resolver, &track).unwrap();
    assert!(source.next_block().unwrap().is_some());
    wait_for("the track to be kept while it plays", || cache.contains(track.id));
    let requests = server.stats().requests - before;
    // The playlist, the init section and 12 segments; playback and the background fetch meet in
    // the middle, so at most a segment or two is fetched twice.
    assert!((14..=17).contains(&requests), "{requests} requests");
    // The rest of the playback is still right.
    let mut frames = 0;
    while let Some(block) = source.next_block().unwrap() {
        frames += block.frames();
    }
    assert!(frames > 200_000);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn skipping_most_of_a_track_still_keeps_all_of_it() {
    let Some(server) = server(specs()) else { return };
    let dir = scratch("skip");
    let cache = Arc::new(StreamCache::new(&dir));
    let resolver = server.resolver();
    let mut track = server.track("aac");
    track.duration_ms = 5_944;
    let (_, full) = decode_stereo(&resolver, &track).unwrap();
    // Listen to the last second only, then move on.
    resolver.set_stream_cache(Some(cache.clone()));
    let mut source = open_track(&resolver, &track).unwrap();
    source.seek(5.0).unwrap();
    assert!(source.next_block().unwrap().is_some());
    drop(source);
    wait_for("the rest to be fetched and kept", || cache.contains(track.id));
    let (_, kept) = decode_stereo(&resolver, &track).unwrap();
    assert!(kept == full, "every segment is in the copy, not only the ones that played");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mixes_mp3_and_encrypted_streams_are_not_kept() {
    let Some(server) = server(specs()) else { return };
    let dir = scratch("never");
    let cache = Arc::new(StreamCache::new(&dir));
    let resolver = server.resolver();
    resolver.set_stream_cache(Some(cache.clone()));

    // A mix (over 20 minutes) streams without being kept.
    let mut mix = server.track("aac");
    mix.duration_ms = 20 * 60 * 1000 + 1;
    decode_stereo(&resolver, &mix).unwrap();
    // MP3 plays as before, uncached (the Mac app only keeps what its StreamLoader remuxes).
    let mut mp3 = server.track("mp3hls");
    mp3.duration_ms = 2_000;
    decode_stereo(&resolver, &mp3).unwrap();
    // An encrypted stream never opens, so nothing of it can land in the cache.
    let mut drm = server.track("aac");
    drm.duration_ms = 5_944;
    for t in &mut drm.transcodings {
        t.encryption = Some("ctr-encrypted-hls".into());
    }
    drm.id = 987_654; // (the resolver remembers signed streams by id)
    assert!(open_track(&resolver, &drm).is_err());
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(cache.total_bytes(), 0);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "no partial files either");
    let _ = std::fs::remove_dir_all(&dir);
}
