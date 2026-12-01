//! Library sync against the mock: like ids paging + availability hydration, the
//! incremental head check, unavailable detection (likes and playlist drops),
//! optimistic writes, reposts, follows, history.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use super::*;
use crate::api::ApiClient;
use crate::catalog::tests::{fixture, serve_tracks, Fixture};
use crate::dto::Playlist;
use crate::mock_http::{shapes, MockServer, Reply};
use crate::sync_store::UnavailableReason;
use crate::test_stores;

const ME: i64 = crate::auth::tests::ME;

/// `me/track_likes/ids` serving `ids` 200 per page with offset cursors, ending with
/// an empty page (like api-v2).
fn serve_like_ids(s: &MockServer, ids: Vec<i64>) {
    let base = s.url("me/track_likes/ids");
    s.on("GET", "me/track_likes/ids", move |r| {
        let limit: usize = r.q("limit").and_then(|l| l.parse().ok()).unwrap_or(200);
        let offset: usize = r.q("offset").and_then(|o| o.parse().ok()).unwrap_or(0);
        let page: Vec<i64> = ids.iter().skip(offset).take(limit).copied().collect();
        let next = (!page.is_empty()).then(|| format!("{base}?offset={}&limit={limit}", offset + page.len()));
        Reply::json(json!({"collection": page, "next_href": next}))
    });
}

fn likes(f: &Fixture) -> (Arc<UnavailableLibrary>, LikesLibrary) {
    let account = fixed_account(Some(ME));
    let found = Arc::new(Mutex::new(Vec::new()));
    let fd = found.clone();
    let un = Arc::new(
        UnavailableLibrary::new(f.catalog.clone(), account.clone())
            .with_on_found(move |ids| fd.lock().unwrap().extend_from_slice(ids)),
    );
    let lib = LikesLibrary::new(f.catalog.clone(), account).with_unavailable(un.clone());
    (un, lib)
}

#[test]
fn first_load_runs_a_full_sync_and_records_removed_likes() {
    let f = fixture(false);
    let ids: Vec<i64> = (1..=450).rev().collect(); // newest first
    serve_like_ids(&f.s, ids.clone());
    // 13 and 77 are gone (404 on the single lookup); 5 is blocked; 99 flakes (500).
    let known: Vec<i64> = ids.iter().copied().filter(|id| ![13, 77, 99].contains(id)).collect();
    let mut tracks: std::collections::HashMap<i64, Value> = known.iter().map(|&id| (id, shapes::track(id))).collect();
    tracks.get_mut(&5).unwrap()["policy"] = json!("BLOCK");
    f.s.on("GET", "tracks", move |r| crate::mock_http::tracks_by_ids(r, &tracks));
    for id in [13, 77] {
        f.s.on("GET", &format!("tracks/{id}"), |_| Reply::status_json(404, json!({})));
    }
    f.s.on("GET", "tracks/99", |_| Reply::status_json(500, json!({})));

    let (un, lib) = likes(&f);
    assert_eq!(lib.load(), LikesRefresh::FullSync);

    // Ids paged 200 at a time: 200 + 200 + 50, then the empty page ends it.
    let id_pages: Vec<_> = f.s.requests().into_iter().filter(|r| r.path == "/me/track_likes/ids").collect();
    assert_eq!(id_pages.len(), 4);
    assert!(id_pages.iter().all(|r| r.q("limit") == Some("200")));
    // Every like looked up fresh, 50 per batch.
    let batches: Vec<usize> =
        f.s.requests().iter().filter(|r| r.path == "/tracks").map(|r| r.q("ids").unwrap().split(',').count()).collect();
    assert_eq!(batches.iter().sum::<usize>(), 450);
    assert!(batches.iter().all(|&n| n <= 50) && batches.len() == 9);

    // Removed likes are hidden from Liked Tracks but stay liked; blocked ones still list.
    assert_eq!(lib.total_count(), 450);
    let listed: Vec<i64> = lib.tracks().iter().map(TrackInfo::id).collect();
    assert!(!listed.contains(&13) && !listed.contains(&77) && listed.contains(&5));
    assert_eq!(listed[0], 450, "newest first");
    // 99 is unknown (flaky), so it isn't claimed either way.
    assert!(!listed.contains(&99) && lib.is_liked(99));

    let entries = un.entries();
    let mut gone: Vec<(i64, UnavailableReason)> =
        entries.iter().map(|e| (e.record.track_id, e.record.reason)).collect();
    gone.sort_unstable_by_key(|g| g.0);
    assert_eq!(
        gone,
        vec![(5, UnavailableReason::Blocked), (13, UnavailableReason::Removed), (77, UnavailableReason::Removed)]
    );
    assert!(entries.iter().all(|e| e.record.source == "likes" && e.record.first_seen > 0));
    assert!(un.ids().contains(&13));
    assert!(lib.last_synced_at().is_some() && lib.last_error().is_none());
}

/// A check never forgets a track: not one that was unliked elsewhere, not one a list can't
/// carry. Only the person dismisses it.
#[test]
fn a_check_never_forgets_a_removed_track() {
    let f = fixture(false);
    let (un, _lib) = likes(&f);
    f.store.note_unavailable(ME, &[2], "likes", None, UnavailableReason::Removed);
    let none = Availability { available: Vec::new(), missing: Vec::new() };
    un.record_likes(&[1, 3], &none);
    assert_eq!(un.entries().iter().map(|e| e.record.track_id).collect::<Vec<_>>(), [2]);
    assert!(un.entries()[0].record.restored_at.is_none(), "nothing was said of it");
}

/// 404 is all the api says: the embed service tells what is withheld from what is gone, and
/// its details are kept.
#[test]
fn the_embed_service_tells_withheld_from_gone() {
    let f = fixture(false);
    serve_like_ids(&f.s, vec![4, 3, 2, 1]);
    serve_tracks(&f.s, [1]);
    for id in [2, 3, 4] {
        f.s.on("GET", &format!("tracks/{id}"), |_| Reply::status_json(404, json!({})));
    }
    f.s.on("GET", "oembed", |r| {
        assert!(r.header("authorization").is_none(), "no login goes there");
        match r.query.iter().find(|q| q.0 == "url").map(|q| q.1.as_str()).unwrap_or_default() {
            u if u.ends_with("/2") => Reply::json(json!({"title": "Song by X by Band", "author_name": "Band",
                "thumbnail_url": "https://i1.sndcdn.com/artworks-9-t500x500.jpg"})),
            u if u.ends_with("/3") => Reply::status_json(404, json!({})),
            _ => Reply::status_json(503, json!({})),
        }
    });
    let (un, lib) = likes(&f);
    lib.sync();
    let reason = |id: i64| un.entries().iter().find(|e| e.record.track_id == id).map(|e| e.record.reason);
    assert_eq!(reason(2), Some(UnavailableReason::Withheld));
    assert_eq!(reason(3), Some(UnavailableReason::Removed));
    assert_eq!(reason(4), Some(UnavailableReason::Removed), "no answer proves nothing");
    let t = f.store.track(2).unwrap();
    assert_eq!((t.track.title.as_str(), t.user.unwrap().username.as_str()), ("Song by X", "Band"));
    assert_eq!(lib.tracks().len(), 1, "neither can be listed");
    let asked = f.s.count("GET", "/oembed");
    lib.sync();
    assert_eq!(f.s.count("GET", "/oembed"), asked + 1, "only the one that didn't answer is asked again");
}

#[test]
fn a_playlists_track_that_returns_is_marked() {
    let f = fixture(false);
    f.store.note_unavailable(ME, &[2, 3], "playlist:30", Some("Road"), UnavailableReason::Removed);
    serve_tracks(&f.s, [2]);
    f.s.on("GET", "tracks/3", |_| Reply::status_json(404, json!({})));
    let un = UnavailableLibrary::new(f.catalog.clone(), fixed_account(Some(ME)));
    un.check_playlist_drops().unwrap();
    let back = |id: i64| un.entries().iter().find(|e| e.record.track_id == id).unwrap().record.restored_at.is_some();
    assert!(back(2) && !back(3) && un.entries().len() == 2);
}

#[test]
fn first_seen_survives_later_syncs_and_restored_tracks_drop_out() {
    let f = fixture(false);
    serve_like_ids(&f.s, vec![3, 2, 1]);
    serve_tracks(&f.s, [1, 3]);
    f.s.on("GET", "tracks/2", |_| Reply::status_json(404, json!({})));
    let (un, lib) = likes(&f);
    lib.sync();
    let first = un.entries()[0].record.first_seen;
    // Pretend it was noticed long ago; a re-confirmation keeps that date.
    f.store.note_unavailable(ME, &[2], "likes", None, UnavailableReason::Removed);
    lib.sync();
    assert_eq!(un.entries()[0].record.first_seen, first);
    // Back on SoundCloud: the track lists again, and the entry keeps both dates.
    serve_tracks(&f.s, [1, 2, 3]);
    lib.sync();
    let e = un.entries();
    assert_eq!((e.len(), e[0].record.first_seen), (1, first));
    assert!(e[0].record.restored_at.is_some());
    assert_eq!(lib.tracks().len(), 3);
}

#[test]
fn downloaded_removed_tracks_stay_visible() {
    let f = fixture(false);
    serve_like_ids(&f.s, vec![2, 1]);
    serve_tracks(&f.s, [1]);
    f.s.on("GET", "tracks/2", |_| Reply::status_json(404, json!({})));
    f.store.upsert_tracks(&[TrackInfo::from_json(&shapes::track(2)).unwrap()]);
    let (_un, lib) = likes(&f);
    let lib = lib.with_keep_visible(|| HashSet::from([2]));
    lib.sync();
    assert_eq!(lib.tracks().iter().map(TrackInfo::id).collect::<Vec<_>>(), vec![2, 1]);
}

#[test]
fn fresh_cache_only_checks_the_head() {
    let f = fixture(false);
    serve_like_ids(&f.s, vec![3, 2, 1]);
    serve_tracks(&f.s, [1, 2, 3]);
    let (_un, lib) = likes(&f);
    assert_eq!(lib.load(), LikesRefresh::FullSync);

    // Same newest likes: one request, nothing else.
    f.s.clear_log();
    let (_un2, lib2) = likes(&f);
    assert_eq!(lib2.load(), LikesRefresh::HeadUnchanged);
    let reqs = f.s.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!((reqs[0].path.as_str(), reqs[0].q("limit")), ("/me/track_likes/ids", Some("50")));
    assert_eq!(lib2.tracks().len(), 3, "painted from cache");

    // A new like on SoundCloud's side: the head differs, a full sync follows.
    serve_like_ids(&f.s, vec![4, 3, 2, 1]);
    serve_tracks(&f.s, [1, 2, 3, 4]);
    f.s.clear_log();
    let (_un3, lib3) = likes(&f);
    assert_eq!(lib3.load(), LikesRefresh::FullSync);
    assert_eq!(lib3.tracks()[0].id(), 4);

    // Older than 6 h: full sync without a head check.
    f.store.set_value("likes.last_synced_at", &((now_secs() - 7 * 3600) as f64).to_string());
    f.s.clear_log();
    let (_un4, lib4) = likes(&f);
    assert_eq!(lib4.load(), LikesRefresh::FullSync);
    assert!(f.s.requests().iter().all(|r| r.q("limit") != Some("50")));

    // Head check failing (offline): the cache stays.
    f.s.on("GET", "me/track_likes/ids", |_| Reply::status_json(503, json!({})));
    let (_un5, lib5) = likes(&f);
    assert_eq!(lib5.load(), LikesRefresh::HeadCheckFailed);
    assert_eq!(lib5.tracks().len(), 4);
}

/// Switching accounts and back must not re-sync every like: each account's cache is put
/// aside and brought back, so the load after a switch back is the one-request head check.
/// An account never seen starts empty (its first load is the full sync).
#[test]
fn a_switch_back_paints_from_the_accounts_own_cache() {
    let f = fixture(false);
    serve_like_ids(&f.s, vec![3, 2, 1]);
    serve_tracks(&f.s, [1, 2, 3]);
    let (_un, lib) = likes(&f);
    assert_eq!(lib.load(), LikesRefresh::FullSync);

    // Away to another account (88): nothing of ME's shows, its sync time goes too.
    swap_like_cache(&*f.store, Some(ME), Some(88));
    assert!(f.store.like_order().is_empty());
    assert!(f.store.value("likes.last_synced_at").is_none());

    // Back: ME's likes and sync time return; the load is the head check.
    swap_like_cache(&*f.store, Some(88), Some(ME));
    assert_eq!(f.store.like_order(), [3, 2, 1]);
    f.s.clear_log();
    let (_un2, lib2) = likes(&f);
    assert_eq!(lib2.load(), LikesRefresh::HeadUnchanged);
    assert_eq!(f.s.requests().len(), 1);

    // Signing out empties the cache and keeps ME's aside; a removed account's goes.
    swap_like_cache(&*f.store, Some(ME), None);
    assert!(f.store.like_order().is_empty());
    forget_like_cache(&*f.store, ME);
    swap_like_cache(&*f.store, None, Some(ME));
    assert!(f.store.like_order().is_empty(), "forgotten: starts over");
}

#[test]
fn signed_out_loads_from_cache_only() {
    let f = fixture(false);
    f.store.set_like_order(&[1]);
    f.store.upsert_tracks(&[TrackInfo::from_json(&shapes::track(1)).unwrap()]);
    let lib = LikesLibrary::new(f.catalog.clone(), fixed_account(None));
    assert_eq!(lib.load(), LikesRefresh::CacheOnly);
    assert_eq!(lib.tracks().len(), 1);
    assert!(f.s.requests().is_empty());
}

#[test]
fn a_failed_availability_check_falls_back_to_hydrating_the_cache_gaps() {
    let f = fixture(false);
    serve_like_ids(&f.s, vec![2, 1]);
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    f.s.on("GET", "tracks", move |r| {
        // The availability pass fails; the fallback hydration works.
        if c.fetch_add(1, Ordering::SeqCst) < 3 {
            Reply::status_json(500, json!({}))
        } else {
            crate::mock_http::tracks_by_ids(r, &[(1, shapes::track(1)), (2, shapes::track(2))].into())
        }
    });
    let (un, lib) = likes(&f);
    lib.sync();
    assert_eq!(lib.tracks().len(), 2);
    assert!(un.entries().is_empty());
    assert!(f.store.value("likes.availability_checked").is_none(), "retried at next load");
}

#[test]
fn ids_failure_reports_the_error_and_keeps_the_cache() {
    let f = fixture(false);
    f.store.set_like_order(&[1]);
    f.store.upsert_tracks(&[TrackInfo::from_json(&shapes::track(1)).unwrap()]);
    f.s.on("GET", "me/track_likes/ids", |_| Reply::status_json(401, json!({})));
    let (_un, lib) = likes(&f);
    lib.sync();
    assert_eq!(
        lib.last_error().as_deref(),
        Some("Your session expired. Sign in again."),
        "Swift's describeError wording"
    );
    assert!(lib.tracks().is_empty(), "cache not painted by sync alone");
    lib.load();
    assert_eq!(lib.tracks().len(), 1);
}

#[test]
fn the_sync_observer_sees_a_sync_start_and_end_with_its_error() {
    let f = fixture(false);
    serve_like_ids(&f.s, vec![2, 1]);
    f.s.on("GET", "tracks", |r| {
        crate::mock_http::tracks_by_ids(r, &[(1, shapes::track(1)), (2, shapes::track(2))].into())
    });
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let lib = LikesLibrary::new(f.catalog.clone(), fixed_account(Some(ME)))
        .with_sync_observer(move |e| log.lock().unwrap().push(e));
    lib.sync();
    assert_eq!(*seen.lock().unwrap(), vec![LikesSync::Started, LikesSync::Finished(None)]);
    // The state is final by the time the end is announced.
    assert_eq!(lib.tracks().len(), 2);

    seen.lock().unwrap().clear();
    f.s.on("GET", "me/track_likes/ids", |_| Reply::status_json(401, json!({})));
    lib.sync();
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0], LikesSync::Started);
    assert!(
        matches!(&seen[1], LikesSync::Finished(Some(e)) if e == "Your session expired. Sign in again."),
        "{seen:?}"
    );
    assert_eq!(lib.last_error().as_deref(), Some("Your session expired. Sign in again."));
}

#[test]
fn like_and_unlike_are_optimistic() {
    let f = fixture(true);
    let (_un, lib) = likes(&f);
    let t = TrackInfo::from_json(&shapes::track(5)).unwrap();
    f.s.on("POST", "api/likes/tracks/soundcloud:tracks:5", |_| Reply::status_json(201, json!({})));
    lib.toggle_like(&t).unwrap();
    assert!(lib.is_liked(5));
    assert_eq!(f.store.like_order(), vec![5]);
    assert_eq!(f.s.writes()[0].line(), "POST /api/likes/tracks/soundcloud:tracks:5");

    f.s.on("DELETE", "api/likes/tracks/soundcloud:tracks:5", |_| Reply::status_json(500, json!({})));
    assert!(lib.toggle_like(&t).is_err());
    assert!(lib.is_liked(5), "rolled back");
    assert_eq!(f.store.like_order(), vec![5]);

    // Unliking something already gone on SoundCloud's side is fine.
    f.s.on("DELETE", "api/likes/tracks/soundcloud:tracks:5", |_| Reply::status_json(404, json!({})));
    lib.unlike(5).unwrap();
    assert!(!lib.is_liked(5) && f.store.like_order().is_empty());
    // Other failures restore it.
    lib.toggle_like(&t).unwrap();
    f.s.on("DELETE", "api/likes/tracks/soundcloud:tracks:5", |_| Reply::status_json(503, json!({})));
    assert!(lib.unlike(5).is_err());
    assert!(lib.is_liked(5) && f.store.like_order() == vec![5]);
}

#[test]
fn failed_unlikes_put_each_like_back_in_place_even_when_they_overlap() {
    let f = fixture(true);
    let (_un, lib) = likes(&f);
    f.store.set_like_order(&[9, 8, 7, 6, 5, 4, 3, 2, 1]);
    // Everything fails, except track 6 once `works` is set.
    let works = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = works.clone();
    f.s.on_prefix("DELETE", "api/likes/tracks/", move |r| {
        let ok = flag.load(std::sync::atomic::Ordering::SeqCst) && r.path.ends_with(":6");
        Reply::status_json(if ok { 200 } else { 503 }, json!({}))
    });
    assert!(lib.unlike(5).is_err());
    assert_eq!(f.store.like_order(), vec![9, 8, 7, 6, 5, 4, 3, 2, 1], "not at the front");
    // Remove All runs four at a time: every like comes back (the order among overlapping
    // failures may differ, but no like is lost).
    let lib = Arc::new(lib);
    for _ in 0..10 {
        let threads: Vec<_> = [9, 7, 5, 3, 2, 1]
            .into_iter()
            .map(|id| {
                let lib = lib.clone();
                std::thread::spawn(move || assert!(lib.unlike(id).is_err()))
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        let mut order = f.store.like_order();
        order.sort_unstable();
        assert_eq!(order, vec![1, 2, 3, 4, 5, 6, 7, 8, 9]);
        f.store.set_like_order(&[9, 8, 7, 6, 5, 4, 3, 2, 1]);
    }
    // One that works leaves the others where they were.
    works.store(true, std::sync::atomic::Ordering::SeqCst);
    lib.unlike(6).unwrap();
    assert_eq!(f.store.like_order(), vec![9, 8, 7, 5, 4, 3, 2, 1]);
}

#[test]
fn writes_without_the_official_connection_fail_and_roll_back() {
    let f = fixture(false);
    let (_un, lib) = likes(&f);
    let t = TrackInfo::from_json(&shapes::track(5)).unwrap();
    assert!(matches!(lib.toggle_like(&t), Err(Error::OfficialNotConnected)));
    assert!(!lib.is_liked(5));
}

#[test]
fn reposts_and_follows() {
    let f = fixture(true);
    let account = fixed_account(Some(ME));
    f.s.json("GET", "me/track_reposts/ids", json!({"collection": [1, 2]}));
    f.s.json("GET", "me/playlist_reposts/ids", json!({"collection": [9]}));
    let r = RepostLibrary::new(f.catalog.clone(), account.clone());
    r.load();
    assert!(r.is_reposted_track(2) && r.is_reposted_playlist(9));
    f.s.on("DELETE", "api/reposts/tracks/soundcloud:tracks:2", |_| Reply::empty(200));
    f.s.on("POST", "api/reposts/playlists/soundcloud:playlists:7", |_| Reply::status_json(201, json!({})));
    r.toggle_track(2).unwrap();
    r.toggle_playlist(7).unwrap();
    assert!(!r.is_reposted_track(2) && r.is_reposted_playlist(7));
    f.s.on("POST", "api/reposts/tracks/soundcloud:tracks:3", |_| Reply::status_json(500, json!({})));
    assert!(r.toggle_track(3).is_err());
    assert!(!r.is_reposted_track(3));

    f.s.json("GET", &format!("users/{ME}/followings/ids"), json!({"collection": [4]}));
    let fl = FollowLibrary::new(f.catalog.clone(), account);
    fl.load();
    assert!(fl.is_following(4));
    f.s.on("PUT", "api/me/followings/soundcloud:users:8", |_| Reply::empty(200));
    fl.toggle(8).unwrap();
    assert!(fl.is_following(8));
    let lines: Vec<String> = f.s.writes().iter().map(|w| w.line()).collect();
    assert_eq!(
        lines,
        vec![
            "DELETE /api/reposts/tracks/soundcloud:tracks:2",
            "POST /api/reposts/playlists/soundcloud:playlists:7",
            "POST /api/reposts/tracks/soundcloud:tracks:3",
            "PUT /api/me/followings/soundcloud:users:8",
        ]
    );
    let signed_out = RepostLibrary::new(f.catalog.clone(), fixed_account(None));
    assert!(matches!(signed_out.toggle_track(1), Err(Error::NotAuthenticated)));
}

#[test]
fn follows_and_reposts_are_kept_for_the_next_launch() {
    let f = fixture(true);
    let account = fixed_account(Some(ME));
    f.s.json("GET", "me/track_reposts/ids", json!({"collection": [1, 2]}));
    f.s.json("GET", "me/playlist_reposts/ids", json!({"collection": [9]}));
    f.s.json("GET", &format!("users/{ME}/followings/ids"), json!({"collection": [4]}));
    f.s.on("PUT", "api/me/followings/soundcloud:users:8", |_| Reply::empty(200));
    f.s.on("DELETE", "api/reposts/tracks/soundcloud:tracks:2", |_| Reply::empty(200));
    f.s.on("POST", "api/reposts/tracks/soundcloud:tracks:3", |_| Reply::status_json(500, json!({})));
    let (r, fl) = (
        RepostLibrary::new(f.catalog.clone(), account.clone()),
        FollowLibrary::new(f.catalog.clone(), account.clone()),
    );
    r.load();
    fl.load();
    fl.toggle(8).unwrap();
    r.toggle_track(2).unwrap();
    assert!(r.toggle_track(3).is_err(), "a failed write is neither shown nor kept");

    // A new launch: nothing from the network yet, the states are the saved ones.
    let (r2, fl2) = (
        RepostLibrary::new(f.catalog.clone(), account),
        FollowLibrary::new(f.catalog.clone(), fixed_account(Some(ME))),
    );
    assert!(!r2.is_reposted_track(1) && !fl2.is_following(4));
    r2.load_cached();
    fl2.load_cached();
    assert_eq!(r2.track_ids(), HashSet::from([1]));
    assert_eq!(r2.playlist_ids(), HashSet::from([9]));
    assert_eq!(fl2.following_ids(), HashSet::from([4, 8]));
    // Another account has its own; signed out has none.
    let other = FollowLibrary::new(f.catalog.clone(), fixed_account(Some(ME + 1)));
    other.load_cached();
    assert!(other.following_ids().is_empty());
    let none = FollowLibrary::new(f.catalog.clone(), fixed_account(None));
    none.load_cached();
    assert!(none.following_ids().is_empty());
}

#[test]
fn server_history_merges_into_the_local_log() {
    let f = fixture(false);
    f.s.json(
        "GET",
        "me/play-history/tracks",
        json!({"collection": [
            {"played_at": 1_700_000_000_000i64, "track": shapes::track(1)},
            {"played_at": 1_700_000_100_000i64, "track": shapes::track(2)},
            {"played_at": 1, "track": {"id": 3}},
        ]}),
    );
    let h = HistorySync::new(f.catalog.clone());
    let got = h.sync_from_server().unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(f.s.requests()[0].q("limit"), Some("100"));
    let plays = f.store.recent_plays(10);
    assert_eq!(plays[0], (1_700_000_100_000, 2, "server".into()));
    assert!(f.store.track(1).is_some());
}

#[test]
fn playlist_drops_are_confirmed_before_recording() {
    let f = fixture(false);
    let p = |ids: &[i64]| Playlist::from_json(&shapes::playlist(30, "Road", ME, ids)).unwrap();
    f.store.upsert_playlists(&[p(&[1, 2, 3, 4])]);
    f.store.upsert_playlists(&[p(&[1, 4])]); // 2 and 3 dropped silently
    assert_eq!(f.store.pending_playlist_drops().len(), 2);
    serve_tracks(&f.s, [3]); // 3 still exists: removed on purpose
    f.s.on("GET", "tracks/2", |_| Reply::status_json(404, json!({})));
    let un = UnavailableLibrary::new(f.catalog.clone(), fixed_account(Some(ME)));
    un.check_playlist_drops().unwrap();
    let e = un.entries();
    assert_eq!(e.len(), 1);
    assert_eq!((e[0].record.track_id, e[0].playlist_id()), (2, Some(30)));
    assert_eq!(e[0].record.source_title.as_deref(), Some("Road"));
    assert!(e[0].track.is_some(), "details cached before it vanished");
    assert!(f.store.pending_playlist_drops().is_empty());
    un.dismiss(&e[0]);
    assert!(un.entries().is_empty() && f.store.unavailable(ME).is_empty());
}

#[test]
fn what_is_back_is_said_once_for_all_its_lists() {
    let f = fixture(false);
    for (ids, source) in [(&[1, 2][..], "playlist:30"), (&[2, 3], "playlist:31"), (&[4], "playlist:31")] {
        f.store.note_unavailable(ME, ids, source, Some("P"), UnavailableReason::Removed);
    }
    serve_tracks(&f.s, [1, 2, 3]);
    f.s.on("GET", "tracks/4", |_| Reply::status_json(404, json!({})));
    let said = Arc::new(Mutex::new(Vec::new()));
    let s = said.clone();
    let un = UnavailableLibrary::new(f.catalog.clone(), fixed_account(Some(ME)))
        .with_on_restored(move |ids| s.lock().unwrap().push(ids.to_vec()));
    for _ in 0..3 {
        un.check_playlist_drops().unwrap();
        assert_eq!(*said.lock().unwrap(), [[1, 2, 3]]);
    }
}

/// The official api's likes, read page by page (the items are the tracks themselves);
/// the head takes one page.
#[test]
fn the_official_likes_are_read_page_by_page_and_the_head_takes_one() {
    let s = MockServer::start();
    let c = ApiClient::new(Some("t".into())).with_base_url(s.base()).with_retry_delay_scale(0.0);
    let next = format!("{}?offset=2&limit=200", s.url("me/likes/tracks"));
    s.on("GET", "me/likes/tracks", move |r| match r.q("offset") {
        None => Reply::json(json!({"collection": [{"id": 1}, {"id": 2}], "next_href": next})),
        _ => Reply::json(json!({"collection": [{"track": {"id": 3}}], "next_href": null})),
    });
    assert_eq!(official_like_ids(&c, false).unwrap(), vec![1, 2, 3]);
    assert_eq!(official_like_ids(&c, true).unwrap(), vec![1, 2]);
    assert_eq!(s.count("GET", "me/likes/tracks"), 3);
}

/// A connected-only account (no site session): the official api reads the account and
/// its likes and sends no client_id there (it would void the Bearer); the reads the
/// official api doesn't keep — reposts, history — stay quiet instead of failing.
#[test]
fn a_connected_only_account_reads_its_account_and_likes_through_the_official_api() {
    let s = MockServer::start();
    let store = test_stores::sync_store();
    let client =
        Arc::new(ApiClient::new(None).with_base_url(s.base()).with_client_id("cid").with_retry_delay_scale(0.0));
    crate::auth::tests::mock_broker(&s);
    let official = crate::auth::tests::connect(&s, store.clone());
    let catalog = Arc::new(Catalog::new(client, store.clone(), Arc::new(official)));
    s.clear_log();
    let next = format!("{}?offset=2&limit=200", s.url("api/me/likes/tracks"));
    s.on("GET", "api/me/likes/tracks", move |r| match r.q("offset") {
        None => Reply::json(json!({"collection": [{"id": 5}, {"id": 6}], "next_href": next})),
        Some("2") => Reply::json(json!({"collection": [{"track": {"id": 7}}], "next_href": null})),
        _ => Reply::json(json!({"collection": [], "next_href": null})),
    });

    assert_eq!(me(&catalog).unwrap().id, ME);
    assert_eq!(liked_ids(&catalog).unwrap(), (vec![5, 6, 7], false), "the official list can't carry taken-down tracks");
    assert_eq!(liked_head(&catalog).unwrap(), vec![5, 6]);
    // Nothing but the two reads went to the official api, and none carried a client_id.
    let requests = s.requests();
    let official_reqs: Vec<_> = requests.iter().filter(|r| r.path.starts_with("/api/")).collect();
    let paths: Vec<_> = official_reqs.iter().map(|r| r.path.clone()).collect();
    assert!(
        official_reqs.iter().all(|r| matches!(r.path.as_str(), "/api/me" | "/api/me/likes/tracks")),
        "the official api saw {paths:?}"
    );
    assert!(official_reqs.iter().all(|r| r.q("client_id").is_none()), "a client_id voids the Bearer");

    // The official api keeps no reposts or history: quiet skips, no requests, no error.
    let account = fixed_account(Some(ME));
    let reposts = RepostLibrary::new(catalog.clone(), account);
    reposts.load();
    assert!(reposts.track_ids().is_empty());
    assert!(HistorySync::new(catalog.clone()).sync_from_server().unwrap().is_empty());
    assert_eq!(requests.iter().filter(|r| r.path.starts_with("/api/")).count(), official_reqs.len());
}

/// A connected-only account's own playlists come from the official api; the liked ones
/// (public) stay on the session api, which reads them without a token too.
#[test]
fn a_connected_only_accounts_own_playlists_come_from_the_official_api() {
    let s = MockServer::start();
    let store = test_stores::sync_store();
    let client =
        Arc::new(ApiClient::new(None).with_base_url(s.base()).with_client_id("cid").with_retry_delay_scale(0.0));
    crate::auth::tests::mock_broker(&s);
    let official = crate::auth::tests::connect(&s, store.clone());
    let catalog = Arc::new(Catalog::new(client, store.clone(), Arc::new(official)));
    let own = shapes::playlist(9, "Mine", ME, &[1]);
    // `me/playlists`: the connection's own account's, secret ones included (the
    // `users/<uid>` route keeps those to itself).
    s.json("GET", "api/me/playlists", json!({"collection": [own], "next_href": null}));
    let liked = shapes::playlist(10, "Liked", 5, &[2]);
    s.json("GET", "users/77/playlist_likes", json!({"collection": [{"playlist": liked}], "next_href": null}));

    use crate::library_edit::PlaylistLibrary;
    let lib = PlaylistLibrary::new(catalog.clone(), fixed_account(Some(ME)));
    lib.load();
    assert_eq!(lib.playlists().iter().map(|p| p.id).collect::<Vec<_>>(), vec![9]);
    assert_eq!(lib.liked().iter().map(|p| p.id).collect::<Vec<_>>(), vec![10]);
}

/// Library sync writing the SQLite cache.
mod on_cache {
    crate::test_stores::cache_backed!(
        first_load_runs_a_full_sync_and_records_removed_likes,
        first_seen_survives_later_syncs_and_restored_tracks_drop_out,
        downloaded_removed_tracks_stay_visible,
        fresh_cache_only_checks_the_head,
        signed_out_loads_from_cache_only,
        a_failed_availability_check_falls_back_to_hydrating_the_cache_gaps,
        ids_failure_reports_the_error_and_keeps_the_cache,
        like_and_unlike_are_optimistic,
        failed_unlikes_put_each_like_back_in_place_even_when_they_overlap,
        writes_without_the_official_connection_fail_and_roll_back,
        reposts_and_follows,
        follows_and_reposts_are_kept_for_the_next_launch,
        server_history_merges_into_the_local_log,
        playlist_drops_are_confirmed_before_recording,
    );
}
