//! Catalog against the mock: hydration batching, playlist hydration from the raw id
//! array, charts (trending-by-genre / Buzzing, legacy genres), search, feed, profile
//! tabs, comments, availability.

use std::collections::HashMap;

use serde_json::json;

use super::*;
use crate::dto::FeedKind;
use crate::mock_http::{shapes, tracks_by_ids, MockServer, Reply};
use crate::test_stores;

pub(crate) struct Fixture {
    pub s: MockServer,
    /// MemoryStore, or the SQLite cache under `test_stores::with_cache`.
    pub store: Arc<dyn SyncStore>,
    pub catalog: Arc<Catalog>,
}

/// api-v2 at `/`, broker at `/nativecloud/`, official API at `/api/`. The official
/// session is connected when `connected`.
pub(crate) fn fixture(connected: bool) -> Fixture {
    let s = MockServer::start();
    let store = test_stores::sync_store();
    let client = Arc::new(
        ApiClient::new(Some("tok".into()))
            .with_base_url(s.base())
            .with_web_base(s.base())
            .with_graphql_url(&s.url("graphql"))
            .with_client_id("cid")
            .with_retry_delay_scale(0.0),
    );
    crate::auth::tests::mock_broker(&s);
    let official = if connected {
        crate::auth::tests::connect(&s, store.clone())
    } else {
        crate::auth::tests::session(&s, store.clone())
    };
    s.clear_log();
    let catalog = Arc::new(Catalog::new(client, store.clone(), Arc::new(official)));
    Fixture { s, store, catalog }
}

/// `GET /tracks?ids=` answering from `known` (others left out, like removed tracks).
pub(crate) fn serve_tracks(s: &MockServer, known: impl IntoIterator<Item = i64>) {
    let known: HashMap<i64, Value> = known.into_iter().map(|id| (id, shapes::track(id))).collect();
    s.on("GET", "tracks", move |r| tracks_by_ids(r, &known));
}

fn batch_sizes(s: &MockServer) -> Vec<usize> {
    s.requests()
        .iter()
        .filter(|r| r.path == "/tracks")
        .map(|r| r.q("ids").unwrap_or("").split(',').filter(|x| !x.is_empty()).count())
        .collect()
}

#[test]
fn hydration_batches_50_ids_and_serves_the_cache() {
    let f = fixture(false);
    let ids: Vec<i64> = (1..=130).collect();
    serve_tracks(&f.s, (1..=128).filter(|id| *id != 64));
    let cached: Vec<TrackInfo> = (1..=7).map(|id| TrackInfo::from_json(&shapes::track(id)).unwrap()).collect();
    f.store.upsert_tracks(&cached);

    let got = f.catalog.tracks(&ids).unwrap();
    // 123 uncached ids → 50 + 50 + 23.
    let mut sizes = batch_sizes(&f.s);
    sizes.sort_unstable();
    assert_eq!(sizes, vec![23, 50, 50]);
    // Input order; ids SoundCloud didn't return are dropped.
    let want: Vec<i64> = ids.iter().copied().filter(|id| *id != 64 && *id <= 128).collect();
    assert_eq!(got.iter().map(TrackInfo::id).collect::<Vec<_>>(), want);
    // Cached ids were never requested.
    assert!(f.s.requests().iter().all(|r| r
        .q("ids")
        .unwrap_or("")
        .split(',')
        .all(|x| x.parse::<i64>().unwrap_or(99) > 7)));

    // Second call: everything known is cached; only the two missing ids are retried.
    f.s.clear_log();
    f.catalog.tracks(&ids).unwrap();
    assert_eq!(batch_sizes(&f.s), vec![3]);
}

#[test]
fn a_failed_batch_fails_the_hydration() {
    let f = fixture(false);
    f.s.on("GET", "tracks", |_| Reply::status_json(500, json!({})));
    assert!(matches!(f.catalog.tracks(&(1..=60).collect::<Vec<_>>()), Err(Error::Http { status: 500, .. })));
}

#[test]
fn playlists_hydrate_every_track_from_the_raw_id_array() {
    let f = fixture(false);
    let ids: Vec<i64> = (100..112).collect();
    f.s.json("GET", "playlists/40", shapes::playlist(40, "Mix", 9, &ids));
    serve_tracks(&f.s, ids.clone());
    let p = f.catalog.playlist(40, TTL_SECS).unwrap();
    assert_eq!(p.track_ids, ids);
    assert_eq!(p.tracks.len(), 12);
    assert!(p.is_fully_hydrated());
    assert_eq!(f.s.requests()[0].q("representation"), Some("full"));
    // Only the 7 stubs were fetched.
    assert_eq!(batch_sizes(&f.s), vec![7]);
    // Fresh and fully hydrated: the next read comes from the store.
    f.s.clear_log();
    assert_eq!(f.catalog.playlist(40, TTL_SECS).unwrap().tracks.len(), 12);
    assert!(f.s.requests().is_empty());
    // max_age 0 always refetches.
    f.catalog.playlist(40, 0).unwrap();
    assert_eq!(f.s.count("GET", "playlists/40"), 1);
    assert_eq!(f.store.user(9).unwrap().username, "Me");
}

#[test]
fn trending_charts_read_the_trending_by_genre_playlist() {
    let f = fixture(false);
    let urn = "soundcloud:system-playlists:trending-by-genre:house";
    let ids: Vec<i64> = (1..=60).collect();
    let mut sp = shapes::playlist(0, "Trending: House", 1, &ids);
    sp["kind"] = json!("system-playlist");
    sp["urn"] = json!(urn);
    sp["id"] = json!(urn);
    f.s.json("GET", &format!("system-playlists/{urn}"), sp);
    serve_tracks(&f.s, ids.clone());
    // A genre stored by an old build (the retired /charts picker) maps to the live slug.
    let tracks = f.catalog.charts("trending", "soundcloud:genres:deephouse", 50).unwrap();
    assert_eq!(tracks.len(), 50);
    assert_eq!(tracks[0].id(), 1);
    assert!(tracks.iter().all(|t| t.user.is_some()));
    // The retired endpoint is never called.
    assert_eq!(f.s.count("GET", "charts"), 0);
    // The system playlist is cached under its stable id.
    assert!(f.catalog.cached_playlist(urn).is_some());
}

#[test]
fn buzzing_charts_resolve_the_editorial_playlist() {
    let f = fixture(false);
    let ids: Vec<i64> = (1..=8).collect();
    f.s.on("GET", "resolve", |r| {
        if r.q("url") == Some("https://soundcloud.com/buzzing-playlists/sets/buzzing-r-b") {
            Reply::json(shapes::playlist(555, "Buzzing R&B", 3, &[1, 2, 3, 4, 5, 6, 7, 8]))
        } else {
            Reply::status_json(404, json!({}))
        }
    });
    f.s.json("GET", "playlists/555", shapes::playlist(555, "Buzzing R&B", 3, &ids));
    serve_tracks(&f.s, ids);
    // "soul" has no Buzzing playlist: R&B stands in (Swift's mapping).
    let t = f.catalog.charts("buzzing", "soul", 5).unwrap();
    assert_eq!(t.iter().map(TrackInfo::id).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5]);
}

#[test]
fn chart_genre_mapping() {
    assert_eq!(chart_genre("soundcloud:genres:hiphoprap", "trending"), "hip-hop");
    assert_eq!(chart_genre("all-genres", "buzzing"), "hip-hop");
    assert_eq!(chart_genre("soundcloud:genres:all-music", "trending"), "all-genres");
    assert_eq!(chart_genre("nonsense", "trending"), "all-genres");
    assert_eq!(chart_genre("techno", "trending"), "techno");
    assert_eq!(chart_genre("soul", "buzzing"), "r-b");
    assert_eq!((TRENDING_GENRES.len(), BUZZING_GENRES.len()), (29, 5));
}

#[test]
fn a_missing_chart_is_an_error_not_an_empty_list() {
    let f = fixture(false);
    f.s.json("GET", "resolve", json!({"kind": "user", "id": 1, "username": "x"}));
    assert!(matches!(f.catalog.charts("buzzing", "pop", 50), Err(Error::Decoding(_))));
    assert!(matches!(f.catalog.charts("trending", "pop", 50), Err(Error::Http { status: 404, .. })));
}

#[test]
fn search_sorts_kinds_and_hides_playlist_parts() {
    let f = fixture(false);
    let next = f.s.url("search?q=x&offset=30");
    f.s.json(
        "GET",
        "search",
        json!({
            "collection": [
                shapes::track(1),
                shapes::user(2, "Someone"),
                shapes::playlist(3, "Hits", 2, &[1]),
                shapes::playlist(4, "Hits (1 of 2 - UBC)", 2, &[1]),
                {"kind": "station", "id": 5},
            ],
            "next_href": next, "total_results": 42
        }),
    );
    let r = f.catalog.search("deep house", "", None, 30).unwrap();
    assert_eq!((r.tracks.len(), r.users.len(), r.playlists.len()), (1, 1, 1));
    assert_eq!(r.playlists[0].id, 3);
    assert_eq!((r.total, r.next_href.as_deref()), (Some(42), Some(next.as_str())));
    let req = &f.s.requests()[0];
    assert_eq!((req.q("q"), req.q("limit")), (Some("deep house"), Some("30")));
    assert!(f.store.track(1).is_some() && f.store.user(2).is_some());

    f.s.json("GET", "search/users", json!({"collection": [shapes::user(8, "U")]}));
    assert_eq!(f.catalog.search("u", "users", None, 30).unwrap().users[0].id, 8);
    f.s.json("GET", "search/queries", json!({"collection": [{"output": "deep house"}, {"query": "deep"}]}));
    assert_eq!(f.catalog.search_suggestions("dee").unwrap(), vec!["deep house", "deep"]);
}

#[test]
fn feed_and_profile_tabs() {
    let f = fixture(false);
    let next = f.s.url("stream?cursor=abc");
    f.s.json(
        "GET",
        "stream",
        json!({"collection": [
            {"type": "track", "user": shapes::user(1, "A"), "track": shapes::track(10), "uuid": "a"},
            {"type": "playlist-repost", "user": shapes::user(2, "B"), "playlist": shapes::playlist(20, "P", 2, &[10])},
            {"type": "promoted-thing", "track": shapes::track(11)},
        ], "next_href": next}),
    );
    let page = f.catalog.stream(None).unwrap();
    assert_eq!(page.items.len(), 2);
    assert!(page.items[1].is_repost());
    assert_eq!(page.next.as_deref(), Some(next.as_str()));
    assert_eq!(f.s.requests()[0].q("promoted_playlist"), Some("true"));
    assert!(f.store.user(2).is_some());

    f.s.json("GET", "users/5", shapes::user(5, "Five"));
    assert_eq!(f.catalog.user(5, TTL_SECS).unwrap().username, "Five");
    f.catalog.user(5, TTL_SECS).unwrap();
    assert_eq!(f.s.count("GET", "users/5"), 1, "fresh profile served from cache");
    f.catalog.user(5, 0).unwrap();
    assert_eq!(f.s.count("GET", "users/5"), 2);

    f.s.json(
        "GET",
        "users/5/playlists_without_albums",
        json!({"collection": [shapes::playlist(30, "Long", 5, &[1]), shapes::playlist(31, "Long (1 of 1 - UBC)", 5, &[2])]}),
    );
    let pl = f.catalog.user_playlists(5, false, None).unwrap();
    assert_eq!(pl.items.iter().map(|p| p.id).collect::<Vec<_>>(), vec![30]);
    assert!(f.store.playlist(31).is_some(), "parts are cached for merging later");

    f.s.json(
        "GET",
        "users/5/track_likes",
        json!({"collection": [{"created_at": "x", "kind": "like", "track": shapes::track(40)}]}),
    );
    assert_eq!(f.catalog.user_likes(5, None).unwrap().items[0].id(), 40);
    f.s.json(
        "GET",
        "stream/users/5/reposts",
        json!({"collection": [{"type": "track-repost", "track": shapes::track(41)}]}),
    );
    assert_eq!(f.catalog.user_reposts(5, None).unwrap().items[0].track.as_ref().unwrap().id(), 41);
    f.s.json("GET", "users/5/toptracks", json!({"collection": [shapes::track(42)]}));
    assert_eq!(f.catalog.user_top_tracks(5).unwrap().len(), 1);
    f.s.json("GET", "users/5/followers", json!({"collection": [shapes::user(6, "F")]}));
    assert_eq!(f.catalog.followers(5, None).unwrap().items[0].id, 6);
    f.s.json("GET", "tracks/42/related", json!({"collection": [shapes::track(43)]}));
    assert_eq!(f.catalog.related(42, 30).unwrap()[0].id(), 43);
}

#[test]
fn comments_read_threaded_and_post_through_the_official_api() {
    let f = fixture(true);
    f.s.json(
        "GET",
        "tracks/9/comments",
        json!({"collection": [
            {"id": 1, "body": "first", "timestamp": 1000, "user": shapes::user(3, "Bob")},
            {"id": 2, "body": "@bob yes", "timestamp": 1000},
        ]}),
    );
    let page = f.catalog.comments(9, None).unwrap();
    assert_eq!(crate::dto::CommentThread::group(page.items.clone()).len(), 1);
    let req = &f.s.requests()[0];
    assert_eq!((req.q("threaded"), req.q("sort"), req.q("limit")), (Some("1"), Some("newest"), Some("50")));

    f.s.json(
        "POST",
        "api/tracks/soundcloud:tracks:9/comments",
        json!({"urn": "soundcloud:comments:77", "body": "@bob hi", "timestamp": 1000}),
    );
    let c = f.catalog.reply(&page.items[0], 9, "  hi ").unwrap();
    assert_eq!(c.id, 77);
    let w = f.s.writes();
    assert_eq!(w[0].line(), "POST /api/tracks/soundcloud:tracks:9/comments");
    assert_eq!(w[0].json(), json!({"comment": {"body": "@bob hi", "timestamp": 1000}}));
    assert_eq!(w[0].header("authorization"), Some("OAuth A1"));
}

#[test]
fn feed_and_comments_page_through_next_href() {
    let f = fixture(false);
    let next = f.s.url("stream?cursor=2");
    f.s.on("GET", "stream", {
        let next = next.clone();
        move |r| match r.q("cursor") {
            None => Reply::json(json!({"collection": [
                {"type": "track", "user": shapes::user(1, "A"), "track": shapes::track(10), "uuid": "a"},
                {"type": "track-like", "user": shapes::user(1, "A"), "track": shapes::track(11), "uuid": "b"},
            ], "next_href": next})),
            Some(_) => Reply::json(json!({"collection": [
                {"type": "track-repost", "user": shapes::user(2, "B"), "track": shapes::track(12), "uuid": "c"},
            ], "next_href": null})),
        }
    });
    let first = f.catalog.stream(None).unwrap();
    let second = f.catalog.stream(first.next.as_deref()).unwrap();
    assert_eq!(first.items.iter().map(|e| e.kind).collect::<Vec<_>>(), [FeedKind::Track, FeedKind::TrackLike]);
    assert_eq!(second.items.len(), 1);
    assert!(second.items[0].is_repost() && second.next.is_none());
    assert_eq!(f.s.requests()[1].q("cursor"), Some("2"));
    assert_eq!(f.s.requests()[1].q("client_id"), Some("cid"), "a cursor URL carries the current client_id");
    assert!(f.store.track(12).is_some(), "later pages are cached too");

    let more = f.s.url("tracks/9/comments?offset=50");
    f.s.on("GET", "tracks/9/comments", move |r| match r.q("offset") {
        None => Reply::json(json!({"collection": [{"id": 1, "body": "a", "timestamp": 5}], "next_href": more})),
        Some(_) => Reply::json(json!({"collection": [{"id": 2, "body": "b", "timestamp": 9}]})),
    });
    let p1 = f.catalog.comments(9, None).unwrap();
    let p2 = f.catalog.comments(9, p1.next.as_deref()).unwrap();
    assert_eq!((p1.items[0].id, p2.items[0].id, p2.next), (1, 2, None));
}

#[test]
fn deleting_a_comment_goes_through_api_v2() {
    let f = fixture(true);
    f.s.on("DELETE", "comments/12", |_| Reply::empty(204));
    f.catalog.delete_comment(12).unwrap();
    let w = f.s.writes();
    assert_eq!(w[0].line(), "DELETE /comments/12");
    assert_eq!(w[0].header("authorization"), Some("Bearer tok"));
    f.s.on("DELETE", "comments/13", |_| Reply::status_json(403, json!({})));
    assert!(matches!(f.catalog.delete_comment(13), Err(Error::Http { status: 403, .. })));
}

#[test]
fn replies_keep_the_parents_position_and_one_mention() {
    let f = fixture(true);
    f.s.json("POST", "api/tracks/soundcloud:tracks:9/comments", json!({"id": 5, "body": "x"}));
    f.catalog.reply_to(Some("bob"), Some(4000), 9, "@bob already there").unwrap();
    f.catalog.reply_to(None, None, 9, "  plain ").unwrap();
    let w = f.s.writes();
    assert_eq!(w[0].json(), json!({"comment": {"body": "@bob already there", "timestamp": 4000}}));
    assert_eq!(w[1].json(), json!({"comment": {"body": "plain"}}));
}

#[test]
fn comment_reactions_read_counts_and_my_like() {
    let f = fixture(false);
    f.s.on("POST", "graphql", |r| {
        let v = r.json();
        assert_eq!(v["operationName"], "UserInteractions");
        assert_eq!(v["variables"]["parentUrn"], "soundcloud:tracks:9");
        assert_eq!(r.header("apollographql-client-name"), Some("v2"));
        let targets = v["variables"]["targetUrns"].as_array().unwrap().clone();
        if targets.len() > 50 {
            return Reply::status_json(400, json!({}));
        }
        let items: Vec<_> = targets
            .iter()
            .map(|t| {
                let id = t.as_str().unwrap().rsplit(':').next().unwrap().to_string();
                let liked = id == "2";
                json!({
                    "targetUrn": t,
                    "userInteraction": if liked { json!("sc:interactiontypevalue:like") } else { json!(null) },
                    "interactionCounts": if id == "3" { json!([]) } else { json!([
                        {"count": 7, "interactionTypeValueUrn": "sc:interactiontypevalue:like"},
                        {"count": 1, "interactionTypeValueUrn": "sc:interactiontypevalue:other"},
                    ]) },
                })
            })
            .collect();
        Reply::json(json!({"data": {"user": items}}))
    });
    let ids: Vec<i64> = (1..=120).collect();
    let got = f.catalog.comment_reactions(9, &ids).unwrap();
    assert_eq!(got.len(), 120);
    assert_eq!(got[&2], CommentReaction { likes: 7, liked_by_me: true });
    assert_eq!(got[&3], CommentReaction::default());
    assert_eq!(f.s.count("POST", "graphql"), 3, "120 comments = 50 + 50 + 20");

    f.s.json("POST", "graphql", json!({"errors": [{"message": "nope"}]}));
    let err = f.catalog.comment_reactions(9, &[1]).unwrap_err();
    assert!(err.to_string().contains("UserInteractions") && err.to_string().contains("nope"), "{err}");
    assert!(f.catalog.comment_reactions(9, &[]).unwrap().is_empty());
}

/// The liked-by line's own source: soundcloud.com's `TrackLikersClient` query, verbatim —
/// `allTracks { relatedLikers }` — read with the session, `want` of them, their order.
#[test]
fn related_likers_is_the_sites_query() {
    let f = fixture(false);
    f.s.on("POST", "graphql", |r| {
        let v = r.json();
        assert_eq!(v["operationName"], "RelatedTrackLikers");
        assert_eq!(v["variables"]["allTracksInput"]["trackKeys"][0]["urn"], "soundcloud:tracks:9");
        Reply::json(json!({"data": {"allTracks": [{"relatedLikers": {"users": [
            {"urn": "soundcloud:users:224744437", "username": "wildkarduno",
             "avatarUrl": "https://i1.sndcdn.com/a-large.jpg", "permalinkUrl": "https://soundcloud.com/wildkarduno"},
            {"urn": "soundcloud:users:905786572", "username": "clay10",
             "avatarUrl": null, "permalinkUrl": "https://soundcloud.com/clay10"},
            {"urn": "soundcloud:users:1307490075", "username": "Remilia Bandxz (@remiliajuggzz)",
             "avatarUrl": "https://i1.sndcdn.com/b-large.jpg", "permalinkUrl": "https://soundcloud.com/skarletbandxz/"},
            {"urn": "soundcloud:users:1686898853", "username": "Mookyni",
             "avatarUrl": null, "permalinkUrl": "https://soundcloud.com/mookyni"},
        ]}}]}}))
    });
    let got = f.catalog.related_likers(9, 3).unwrap();
    assert_eq!(got.len(), 3, "only what the line names is asked for");
    assert_eq!(got[0].username, "wildkarduno");
    assert_eq!(got[0].handle, "wildkarduno", "the profile's last path segment");
    assert_eq!(got[1].avatar_url, None);
    assert_eq!(got[2].handle, "skarletbandxz", "a trailing slash and a name that isn't the handle");
    assert_eq!(f.s.count("POST", "graphql"), 1, "one call");

    // Nobody followed liked it (or signed out): no line.
    f.s.json("POST", "graphql", json!({"data": {"allTracks": [{"relatedLikers": {"users": []}}]}}));
    assert!(f.catalog.related_likers(9, 3).unwrap().is_empty());
}

/// The account's own history gets the plays — the site's `POST me/play-history`, body
/// just the track's urn, sent as the browser's site session (its `OAuth <JWT>` and
/// User-Agent): on the app's own token the same POST is answered 204 and dropped.
#[test]
fn a_play_is_pushed_to_soundclouds_history() {
    let f = fixture(true);
    f.s.on("POST", "me/play-history", |r| {
        assert_eq!(r.json(), json!({"track_urn": "soundcloud:tracks:9"}));
        assert_eq!(r.header("authorization"), Some("OAuth site-jwt"));
        assert_eq!(r.header("origin"), Some("https://soundcloud.com"));
        assert!(r.header("user-agent").is_some_and(|u| u.starts_with("Mozilla/5.0")));
        Reply::status_json(204, json!(null))
    });
    let site = crate::browser::SiteSession { jwt: "site-jwt".into(), user_agent: "Mozilla/5.0 Firefox/160.0".into() };
    f.catalog.record_play_as(9, &site).unwrap();
    assert_eq!(f.s.count("POST", "me/play-history"), 1);
}

#[test]
fn home_checked_fails_only_when_both_loads_fail() {
    let f = fixture(false);
    // Both 404.
    assert!(f.catalog.home_checked().is_err());
    f.s.json(
        "GET",
        "mixed-selections",
        json!({"collection": [
            {"urn": "soundcloud:selections:recently-played", "title": "Recently Played",
             "items": {"collection": [shapes::playlist(1, "P", 2, &[])]}},
            {"urn": "soundcloud:selections:mixes", "title": "Mixed for you",
             "items": {"collection": [shapes::playlist(2, "Mix", 2, &[])]}},
        ]}),
    );
    // Selections alone are enough; the recently-played row is left out.
    let home = f.catalog.home_checked().unwrap();
    assert_eq!(home.selections.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["Mixed for you"]);
    assert!(home.trending.is_empty());
}

#[test]
fn writes_need_the_official_connection() {
    let f = fixture(false);
    assert!(matches!(f.catalog.post_comment(1, "x", None), Err(Error::OfficialNotConnected)));
    assert!(f.s.writes().is_empty());
}

#[test]
fn availability_only_counts_404_and_403_as_gone() {
    let f = fixture(false);
    let mut blocked = shapes::track(3);
    blocked["policy"] = json!("BLOCK");
    let known: HashMap<i64, Value> = [(1, shapes::track(1)), (2, shapes::track(2)), (3, blocked)].into();
    f.s.on("GET", "tracks", move |r| tracks_by_ids(r, &known));
    f.s.on("GET", "tracks/4", |_| Reply::status_json(404, json!({})));
    f.s.on("GET", "tracks/5", |_| Reply::status_json(500, json!({})));
    f.s.on("GET", "tracks/6", |_| Reply::status_json(403, json!({})));
    f.s.json("GET", "tracks/7", shapes::track(7));
    let a = f.catalog.availability(&[1, 2, 3, 4, 5, 6, 7]).unwrap();
    let mut missing = a.missing.clone();
    missing.sort_unstable();
    assert_eq!(missing, vec![4, 6]);
    let mut avail: Vec<i64> = a.available.iter().map(TrackInfo::id).collect();
    avail.sort_unstable();
    assert_eq!(avail, vec![1, 2, 3, 7]);
    // 500 retried (3 attempts) and then counted as unknown.
    assert_eq!(f.s.count("GET", "tracks/5"), 3);
    assert!(f.store.track(7).is_some());
}

#[test]
fn home_fails_soft() {
    let f = fixture(false);
    f.s.json(
        "GET",
        "mixed-selections",
        json!({"collection": [
            {"urn": "soundcloud:selections:1", "title": "More of what you like",
             "items": {"collection": [shapes::playlist(1, "P", 2, &[]), shapes::user(3, "U"), {"kind": "track", "id": 1}]}},
            {"title": "Empty", "items": {"collection": []}},
        ]}),
    );
    let home = f.catalog.home();
    assert_eq!(home.selections.len(), 1);
    assert_eq!(home.selections[0].items.len(), 2);
    assert!(home.trending.is_empty(), "the chart 404s; the row is just empty");
}

#[test]
fn resolve_and_errors() {
    let f = fixture(false);
    f.s.json("GET", "resolve", shapes::track(5));
    assert_eq!(f.catalog.resolve("https://soundcloud.com/a/b").unwrap().tracks[0].id(), 5);
    f.s.json("GET", "tracks/8", json!({"id": 8}));
    assert!(matches!(f.catalog.track(8, false), Err(Error::Decoding(_))));
    f.s.json("GET", "playlists/9", json!({"kind": "playlist"}));
    assert!(matches!(f.catalog.playlist(9, 0), Err(Error::Decoding(_))));
}

#[test]
fn parallel_keeps_order_and_stops_on_error() {
    let items: Vec<i64> = (0..40).collect();
    let out = parallel(&items, 3, |&i| Ok(i * 2)).unwrap();
    assert_eq!(out, items.iter().map(|i| i * 2).collect::<Vec<_>>());
    let err = parallel(&items, 3, |&i| if i == 5 { Err(Error::Cancelled) } else { Ok(i) });
    assert!(matches!(err, Err(Error::Cancelled)));
}

/// A profile is fetched in full once; users embedded in other objects (a playlist's owner,
/// a feed actor, a search hit) then come without its banner, bio or counts. Neither the
/// cached row nor the next profile read may lose them (the page switched from the banner
/// header to the plain one), but a profile fetched in full again is what it says.
#[test]
fn embedded_users_do_not_strip_a_cached_profile() {
    let f = fixture(false);
    let mut full = shapes::user(5, "Five");
    full["visuals"] = json!({"visuals": [{"visual_url": "https://i1.sndcdn.com/visuals-5-original.jpg"}]});
    full["description"] = json!("bio");
    f.s.json("GET", "users/5", full);
    let banner = Some("https://i1.sndcdn.com/visuals-5-original.jpg");
    assert_eq!(f.catalog.user(5, TTL_SECS).unwrap().banner_url.as_deref(), banner);

    // An owner stub: counts and a name, no visuals, no bio.
    let stub = User::from_json(&shapes::user(5, "Five")).unwrap();
    assert!(stub.banner_url.is_none());
    f.store.upsert_users(std::slice::from_ref(&stub));
    let cached = f.store.user(5).unwrap();
    assert_eq!((cached.banner_url.as_deref(), cached.description.as_deref()), (banner, Some("bio")));
    assert_eq!(f.catalog.user(5, TTL_SECS).unwrap().banner_url.as_deref(), banner);
    assert_eq!(f.s.count("GET", "users/5"), 1, "still the fresh profile");

    // A stub alone is no profile: the next read fetches it.
    f.store.upsert_users(&[User::from_json(&shapes::user(6, "Six")).unwrap()]);
    f.s.json("GET", "users/6", shapes::user(6, "Six"));
    f.catalog.user(6, TTL_SECS).unwrap();
    assert_eq!(f.s.count("GET", "users/6"), 1, "a cached stub isn't served as the profile");

    // The user removed the banner: a full fetch clears it.
    f.s.json("GET", "users/5", shapes::user(5, "Five"));
    assert!(f.catalog.user(5, 0).unwrap().banner_url.is_none());
    assert!(f.store.user(5).unwrap().banner_url.is_none());
}

/// A copy cached from a listing stub (playlists embed them past the first few tracks)
/// carries no transcodings, so it can't be played or downloaded: the catalog refreshes it
/// like a miss.
fn a_stub_cached_track_refreshes_on_a_single_read() {
    let f = fixture(false);
    serve_tracks(&f.s, [5]);
    f.s.json("GET", "tracks/5", shapes::track(5));
    let mut stub = shapes::track(5);
    stub.as_object_mut().unwrap().remove("media");
    f.store.upsert_tracks(&[TrackInfo::from_json(&stub).unwrap()]);
    // An explicitly stale read keeps the stub (its caller wants what is there).
    assert!(f.catalog.track(5, true).unwrap().track.transcodings.is_empty());
    let t = f.catalog.track(5, false).unwrap();
    assert!(!t.track.transcodings.is_empty(), "the stub was not refreshed");
    // And the refreshed copy took the stub's place.
    assert!(!f.store.track(5).unwrap().track.transcodings.is_empty());
}

fn a_stub_cached_track_refreshes_in_a_batch() {
    let f = fixture(false);
    serve_tracks(&f.s, [5, 6]);
    let mut stub = shapes::track(5);
    stub.as_object_mut().unwrap().remove("media");
    f.store.upsert_tracks(&[TrackInfo::from_json(&stub).unwrap()]);
    let got = f.catalog.tracks(&[5, 6]).unwrap();
    assert_eq!(got.iter().map(TrackInfo::id).collect::<Vec<_>>(), vec![5, 6]);
    assert!(got.iter().all(|t| !t.track.transcodings.is_empty()), "a stub stayed stub");
}

/// The catalog with the SQLite cache as its store.
mod on_cache {
    crate::test_stores::cache_backed!(
        hydration_batches_50_ids_and_serves_the_cache,
        a_stub_cached_track_refreshes_on_a_single_read,
        a_stub_cached_track_refreshes_in_a_batch,
        a_failed_batch_fails_the_hydration,
        playlists_hydrate_every_track_from_the_raw_id_array,
        trending_charts_read_the_trending_by_genre_playlist,
        buzzing_charts_resolve_the_editorial_playlist,
        a_missing_chart_is_an_error_not_an_empty_list,
        search_sorts_kinds_and_hides_playlist_parts,
        feed_and_profile_tabs,
        feed_and_comments_page_through_next_href,
        deleting_a_comment_goes_through_api_v2,
        replies_keep_the_parents_position_and_one_mention,
        comment_reactions_read_counts_and_my_like,
        home_checked_fails_only_when_both_loads_fail,
        comments_read_threaded_and_post_through_the_official_api,
        writes_need_the_official_connection,
        availability_only_counts_404_and_403_as_gone,
        home_fails_soft,
        resolve_and_errors,
        parallel_keeps_order_and_stops_on_error,
        embedded_users_do_not_strip_a_cached_profile,
    );
}
