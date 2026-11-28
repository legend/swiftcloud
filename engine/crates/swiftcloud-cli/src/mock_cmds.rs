//! `mock-api`: the fake library (`fake.rs`) served as api-v2 on loopback, so a front
//! end can run its real network code without SoundCloud (`swiftcloud --api-base`).
//!
//!   swiftcloud-cli mock-api [--latency MS] [--no-media] [--url-file PATH] [--log-file PATH] [--port N]
//!
//! Serves `me`, the like ids (paged), track batches and lookups (removed tracks 404),
//! the account's playlists and liked playlists, playlists by id, search (+ suggestions),
//! trending-by-genre and Buzzing charts, the feed (40 entries, 12 per page through
//! `next_href`), the home rows (`mixed-selections`), comments (paged by 50, threaded;
//! comment likes through `/graphql`), waveforms (`/wave/…`, every ninth track has none), related
//! tracks (the next eight of the catalog), a short server-side play history, and the image host
//! (`/img/…`: covers, avatars and banners as generated gradients; `SWIFTCLOUD_MOCK_IMAGE_LATENCY_MS`
//! slows them). With ffmpeg,
//! every track's stream resolves to an offline HLS fixture (a minute of tone, 1 s
//! segments, `--latency` ms per media response) so downloads and playback run end to
//! end; `--no-media` (or no ffmpeg) answers 404 there. Prints the base URL (and writes
//! it to `--url-file`), then serves until killed. `--log-file` appends one `METHOD /path` line
//! per request (no headers or bodies), so a run can show what the client asked for.
//!
//! The account's writes are served too, so the desktop's like / playlist / sign-in code
//! runs end to end: the official API under `<base>/official/` (likes, playlist create /
//! edit / delete, `me`) and the auth broker under `<base>/broker/` (config, the callback
//! page, code and refresh exchange; the code is `mock-code`). They change one in-memory
//! world that api-v2 reads from, so a like, a new playlist or a new comment shows up in
//! the next read (api-v2 `DELETE /comments/<id>` removes the account's own comments).
//! api-v2 `me` answers 401 to the token `bad-token` (a sign-in the server refuses) and a third
//! artist to `other-token` (a second account to switch to); a comment
//! containing `#fail` is answered 503, and so is liking playlist 9302. `SWIFTCLOUD_MOCK_PLAYLIST_LATENCY_MS` delays playlist reads.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use swiftcloud_core::catalog::{BUZZING_GENRES, TRENDING_GENRES};
use swiftcloud_core::dto::urn;
use swiftcloud_core::fixture::{FixtureServer, FixtureSpec};
use swiftcloud_core::mock_http::{MockServer, Recorded, Reply};

use crate::fake::{self, FakePlaylist, ME};

mod profiles;

fn slug(genre: &str) -> String {
    genre.to_lowercase().replace(' ', "-")
}

fn catalog(media: Option<&str>) -> Vec<Value> {
    (fake::FIRST_TRACK..fake::FIRST_TRACK + fake::TRACKS).filter_map(|id| fake::track(id, media)).collect()
}

fn page(items: Vec<Value>) -> Reply {
    let total = items.len();
    Reply::json(json!({"collection": items, "next_href": null, "total_results": total}))
}

fn id_after(r: &Recorded, prefix: &str) -> Option<i64> {
    r.path.strip_prefix(prefix)?.split('/').next()?.parse().ok()
}

fn words_match(q: &str, hay: &str) -> bool {
    let hay = hay.to_lowercase();
    let words: Vec<String> = q.split_whitespace().map(str::to_lowercase).collect();
    !words.is_empty() && words.iter().all(|w| hay.contains(w.as_str()))
}

/// Charts: trending by play count, Buzzing newest first, filtered by genre slug.
fn chart(kind: &str, genre: &str, media: Option<&str>) -> Vec<Value> {
    let mut tracks: Vec<Value> = catalog(media)
        .into_iter()
        .filter(|t| genre == "all-genres" || slug(t["genre"].as_str().unwrap_or("")) == genre)
        .filter(|t| t["policy"] != "BLOCK")
        .collect();
    if kind == "buzzing" {
        tracks.sort_by(|a, b| b["created_at"].as_str().cmp(&a["created_at"].as_str()));
    } else {
        tracks.sort_by_key(|t| std::cmp::Reverse(t["playback_count"].as_i64().unwrap_or(0)));
    }
    tracks
}

fn chart_playlist(id: i64, title: String, tracks: Vec<Value>, system_urn: Option<String>) -> Value {
    let mut j = json!({
        "kind": "playlist", "id": id, "title": title, "track_count": tracks.len(), "tracks": tracks,
        "user": fake::user(fake::artist_ids()[0]), "sharing": "public",
    });
    if let Some(urn) = system_urn {
        j["kind"] = json!("system-playlist");
        j["urn"] = json!(urn);
        j["id"] = json!(urn);
    }
    j
}

const BUZZING_FIRST: i64 = 9_300;

fn buzzing(i: usize, media: Option<&str>) -> Option<Value> {
    let g = BUZZING_GENRES.get(i)?;
    let mut tracks = chart("buzzing", g.id, media);
    if tracks.is_empty() {
        tracks = chart("buzzing", "all-genres", media);
    }
    Some(chart_playlist(BUZZING_FIRST + i as i64, format!("Buzzing {}", g.name), tracks, None))
}

/// What the server holds, changed by the writes.
struct World {
    likes: Vec<i64>,
    own: Vec<FakePlaylist>,
    liked: Vec<FakePlaylist>,
    /// Public playlists that are in nobody's library here (`fake::other_playlists`).
    other: Vec<FakePlaylist>,
    next_playlist: i64,
    /// Comments the account posted: (id, track, body, position, posted at).
    posted: Vec<(i64, i64, String, Option<i64>, i64)>,
    deleted: HashSet<i64>,
    next_comment: i64,
    /// Who the account follows and what it reposted, newest first.
    following: Vec<i64>,
    reposted_tracks: Vec<i64>,
    reposted_playlists: Vec<i64>,
    /// What SoundCloud's own play history holds (plays from other devices): (track, played
    /// at in ms), newest first.
    history: Vec<(i64, i64)>,
}

type Shared = Arc<Mutex<World>>;

fn world() -> Shared {
    let (own, liked) = fake::playlists();
    Arc::new(Mutex::new(World {
        likes: fake::server_likes(),
        own,
        liked,
        other: fake::other_playlists(),
        next_playlist: 9_500,
        posted: Vec::new(),
        deleted: HashSet::new(),
        next_comment: 5_000_000,
        following: fake::server_followings(),
        reposted_tracks: fake::server_track_reposts(),
        reposted_playlists: fake::server_playlist_reposts(),
        history: vec![
            (fake::FIRST_TRACK + 40, fake::now() * 1000 - 3_600_000),
            (fake::FIRST_TRACK + 41, fake::now() * 1000 - 7_200_000),
        ],
    }))
}

/// A track's comments as the server lists them: the generated thread list minus deleted
/// ones, with the account's own posts placed after the last comment at their position
/// (or first, when pinned to none).
fn comments_of(w: &World, track: i64) -> Vec<Value> {
    let mut list: Vec<Value> = (0..fake::comment_total(track))
        .map(|i| fake::comment(track, i))
        .filter(|c| !w.deleted.contains(&c["id"].as_i64().unwrap_or(0)))
        .collect();
    for (id, t, body, at, when) in w.posted.iter().filter(|p| p.1 == track && !w.deleted.contains(&p.0)) {
        let pos = at.and_then(|at| list.iter().rposition(|c| c["timestamp"].as_i64() == Some(at))).map_or(0, |j| j + 1);
        list.insert(pos, fake::posted_comment(*id, *t, body, *at, *when));
    }
    list
}

/// `items[offset..offset + limit]` with the `next_href` for the rest, the offset cursor
/// riding in the URL like SoundCloud's. `cap` is the most a page holds.
fn paged(url: &str, items: &[Value], r: &Recorded, cap: usize) -> Reply {
    let limit = r.q("limit").and_then(|l| l.parse().ok()).unwrap_or(cap).clamp(1, cap);
    let offset: usize = r.q("offset").and_then(|o| o.parse().ok()).unwrap_or(0);
    let chunk: Vec<Value> = items.iter().skip(offset).take(limit).cloned().collect();
    let end = offset + chunk.len();
    let next = (end < items.len()).then(|| format!("{url}?offset={end}&limit={limit}"));
    Reply::json(json!({"collection": chunk, "next_href": next, "total_results": items.len()}))
}

/// The made-up home rows: playlists the account follows, a mix of public sets, artists,
/// and a "Recently Played" row the app leaves out.
fn selections(w: &World, media: Option<&str>) -> Vec<Value> {
    let sets = |ids: &[i64]| -> Vec<Value> {
        w.own
            .iter()
            .chain(&w.liked)
            .chain(&w.other)
            .filter(|p| p.public && ids.contains(&p.id))
            .map(|p| fake::playlist_json(p, media))
            .collect()
    };
    let row = |urn: &str, title: &str, description: Option<&str>, items: Vec<Value>| json!({"urn": urn, "title": title, "description": description, "items": {"collection": items}});
    vec![
        row("soundcloud:selections:recently-played", "Recently Played", None, sets(&[9_001])),
        row(
            "soundcloud:selections:made-for-you",
            "Made for you",
            Some("Mixes built around your likes"),
            sets(&[9_201, 9_202, 9_001, 9_003]),
        ),
        row(
            "soundcloud:selections:more-of-what-you-like",
            "More of what you like",
            Some("Sets picked from your listening"),
            sets(&[9_003, 9_004, 9_201]),
        ),
        row(
            "soundcloud:selections:staff-picks",
            "Staff picks",
            Some("Sets nobody in your library has yet"),
            sets(&[9_301, 9_302]),
        ),
        row(
            "soundcloud:selections:artists-to-follow",
            "Artists to follow",
            Some("People your favorites listen to"),
            fake::artist_ids().into_iter().take(8).filter_map(fake::user).collect(),
        ),
    ]
}

/// The official API names things by urn: `<prefix>soundcloud:<kind>:<id>` → id.
fn urn_id(r: &Recorded, prefix: &str) -> Option<i64> {
    urn::numeric(r.path.strip_prefix(prefix)?)
}

/// The api-v2 session as the desktop's expiry handling meets it. `OAuth expired-token` is
/// refused on every api-v2 read (401) and nothing renews it; `OAuth stale-token` is refused
/// too, but `POST /oauth/token` swaps the refresh token `mock-refresh` for `fresh-token`
/// (and that one for `fresh-token-2`): each refresh token works once, like SoundCloud's, so
/// a client that refreshes twice for one expiry ends up "expired".
fn serve_session(s: &MockServer) {
    s.guard(|r| {
        let outside = ["/official/", "/broker/", "/oauth/", "/wave/", "/media/"].iter().any(|p| r.path.starts_with(p));
        match r.header("authorization") {
            Some("Bearer expired-token" | "Bearer stale-token") if !outside => Some(Reply::status_json(401, json!({}))),
            _ => None,
        }
    });
    let spent = Arc::new(Mutex::new(HashSet::<String>::new()));
    s.on("POST", "oauth/token", move |r| {
        let body = String::from_utf8_lossy(&r.body).into_owned();
        let given = body.split('&').find_map(|kv| kv.strip_prefix("refresh_token=")).unwrap_or("").to_string();
        let next = match given.as_str() {
            "mock-refresh" => Some(("fresh-token", "mock-refresh-2")),
            "mock-refresh-2" => Some(("fresh-token-2", "mock-refresh-3")),
            _ => None,
        };
        match next {
            Some((access, refresh)) if spent.lock().unwrap().insert(given) => {
                Reply::json(json!({"access_token": access, "refresh_token": refresh, "expires_in": 3600}))
            }
            _ => Reply::status_json(400, json!({"error": "invalid_grant"})),
        }
    });
}

fn tracks_in(body: &Value) -> Option<Vec<i64>> {
    body["tracks"].as_array().map(|a| a.iter().filter_map(|t| t["urn"].as_str().and_then(urn::numeric)).collect())
}

/// The official API (`api.soundcloud.com`) and the auth broker, both writing `w`.
fn serve_writes(s: &MockServer, base: &str, w: &Shared) {
    s.json("GET", "official/me", json!({"id": ME, "urn": urn::user(ME), "username": fake::ME_NAME}));
    {
        let w = w.clone();
        s.on_prefix("POST", "official/likes/tracks/", move |r| {
            if let Some(id) = urn_id(r, "/official/likes/tracks/") {
                let mut w = w.lock().unwrap();
                w.likes.retain(|&x| x != id);
                w.likes.insert(0, id);
            }
            Reply::status_json(201, json!({}))
        });
    }
    {
        let w = w.clone();
        s.on_prefix("DELETE", "official/likes/tracks/", move |r| {
            let id = urn_id(r, "/official/likes/tracks/");
            let mut w = w.lock().unwrap();
            let before = w.likes.len();
            w.likes.retain(|&x| Some(x) != id);
            Reply::status_json(if w.likes.len() < before { 200 } else { 404 }, json!({}))
        });
    }
    {
        // Playlist likes: the liked list takes any playlist the world has.
        let wp = w.clone();
        s.on_prefix("POST", "official/likes/playlists/", move |r| {
            let id = urn_id(r, "/official/likes/playlists/");
            if id == Some(9_302) {
                // The deluxe album can't be liked (the desktop puts its heart back).
                return Reply::status_json(503, json!({"error": "mock: refused"}));
            }
            let mut w = wp.lock().unwrap();
            let found = w.own.iter().chain(&w.liked).chain(&w.other).find(|p| Some(p.id) == id).cloned();
            if let Some(p) = found.filter(|p| !w.liked.iter().any(|l| l.id == p.id)) {
                w.liked.insert(0, p);
            }
            Reply::status_json(201, json!({}))
        });
        let w = w.clone();
        s.on_prefix("DELETE", "official/likes/playlists/", move |r| {
            let id = urn_id(r, "/official/likes/playlists/");
            w.lock().unwrap().liked.retain(|p| Some(p.id) != id);
            Reply::status_json(200, json!({}))
        });
    }
    {
        // POST /tracks/soundcloud:tracks:<id>/comments {"comment": {body, timestamp}}
        let w = w.clone();
        s.on_prefix("POST", "official/tracks/", move |r| {
            let track =
                r.path.strip_prefix("/official/tracks/").and_then(|p| p.split('/').next()).and_then(urn::numeric);
            let (Some(track), true) = (track, r.path.ends_with("/comments")) else {
                return Reply::status_json(404, json!({}));
            };
            let c = r.json()["comment"].clone();
            let Some(body) = c["body"].as_str().filter(|b| !b.trim().is_empty()) else {
                return Reply::status_json(422, json!({"error": "empty comment"}));
            };
            if body.contains("#fail") {
                // A comment the server refuses (the desktop keeps the text in its field).
                return Reply::status_json(503, json!({"error": "mock: refused"}));
            }
            let mut w = w.lock().unwrap();
            w.next_comment += 1;
            let (id, now, at) = (w.next_comment, fake::now(), c["timestamp"].as_i64());
            w.posted.push((id, track, body.to_string(), at, now));
            Reply::status_json(201, fake::posted_comment(id, track, body, at, now))
        });
    }
    {
        let w = w.clone();
        s.on("POST", "official/playlists", move |r| {
            let b = r.json()["playlist"].clone();
            let mut w = w.lock().unwrap();
            w.next_playlist += 1;
            let id = w.next_playlist;
            w.own.insert(
                0,
                FakePlaylist {
                    id,
                    title: b["title"].as_str().unwrap_or("").to_string(),
                    owner: ME,
                    ids: tracks_in(&b).unwrap_or_default(),
                    album: false,
                    public: b["sharing"].as_str() != Some("private"),
                    description: b["description"].as_str().map(str::to_string),
                },
            );
            Reply::status_json(201, json!({"id": id, "urn": urn::playlist(id), "title": b["title"]}))
        });
    }
    {
        let w = w.clone();
        s.on_prefix("PUT", "official/playlists/", move |r| {
            let b = r.json()["playlist"].clone();
            let mut w = w.lock().unwrap();
            let id = urn_id(r, "/official/playlists/");
            let Some(p) = w.own.iter_mut().find(|p| Some(p.id) == id) else {
                return Reply::status_json(404, json!({}));
            };
            if let Some(t) = b["title"].as_str() {
                p.title = t.to_string();
            }
            if let Some(sharing) = b["sharing"].as_str() {
                p.public = sharing != "private";
            }
            if let Some(d) = b["description"].as_str() {
                p.description = Some(d.to_string());
            }
            if let Some(ids) = tracks_in(&b) {
                p.ids = ids;
            }
            Reply::json(json!({}))
        });
    }
    {
        let w = w.clone();
        s.on_prefix("DELETE", "official/playlists/", move |r| {
            let id = urn_id(r, "/official/playlists/");
            let mut w = w.lock().unwrap();
            let before = w.own.len();
            w.own.retain(|p| Some(p.id) != id);
            Reply::status_json(if w.own.len() < before { 200 } else { 404 }, json!({}))
        });
    }

    // The broker (server/nativecloud-auth/server.py): public config, the page the browser
    // lands on (hands the code to the app through swiftcloud://), code and refresh grants.
    let redirect = format!("{base}/broker/callback");
    s.on("GET", "broker/config", move |_| Reply::json(json!({"client_id": "mock-app-id", "redirect_uri": redirect})));
    s.on("GET", "broker/callback", |r| {
        let enc = |v: &str| -> String {
            v.bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
                    _ => format!("%{b:02X}"),
                })
                .collect()
        };
        let query = format!("state={}&code={}", enc(r.q("state").unwrap_or("")), enc(r.q("code").unwrap_or("")));
        let url = format!("{}?{query}", swiftcloud_core::auth::APP_CALLBACK);
        Reply::text(
            200,
            &format!("<meta http-equiv=\"refresh\" content=\"0; url={url}\"><a href=\"{url}\">Open SwiftCloud</a>"),
        )
    });
    s.on("POST", "broker/token", |r| {
        let b = r.json();
        let verifier = b["code_verifier"].as_str().unwrap_or("");
        if b["code"] == "mock-code" && verifier.len() >= 43 {
            Reply::json(
                json!({"access_token": "mock-official-1", "refresh_token": "mock-refresh-1", "expires_in": 3600}),
            )
        } else {
            Reply::status_json(400, json!({"error": "invalid_grant"}))
        }
    });
    s.on("POST", "broker/refresh", |_| {
        Reply::json(json!({"access_token": "mock-official-2", "refresh_token": "mock-refresh-2", "expires_in": 3600}))
    });
}

pub fn serve(
    latency_ms: u64,
    media: bool,
    url_file: Option<std::path::PathBuf>,
    log_file: Option<std::path::PathBuf>,
    port: u16,
) -> Result<(), String> {
    let s = MockServer::start_at(port);
    serve_session(&s);
    let base = s.base().trim_end_matches('/').to_string();
    let fixtures = if media && swiftcloud_core::fixture::ffmpeg_available() {
        let specs = vec![
            FixtureSpec::aac("mock-a", 44_100, 2, 440.0, 2_646_016).segments(1.0),
            FixtureSpec::aac("mock-b", 48_000, 2, 523.25, 2_880_000).segments(1.0),
        ];
        let f = FixtureServer::start(specs).map_err(|e| e.to_string())?;
        f.set_latency(Duration::from_millis(latency_ms));
        Some(Arc::new(f))
    } else {
        if media {
            eprintln!("mock-api: ffmpeg not found, streams answer 404");
        }
        None
    };
    let media_base = format!("{base}/media");
    let media_base = fixtures.as_ref().map(|_| media_base.as_str());
    let m = media_base.map(str::to_string);
    let tracks_of = move |ids: &[i64]| -> Vec<Value> {
        let removed = fake::removed();
        ids.iter().filter(|id| !removed.contains(id)).filter_map(|&id| fake::track(id, m.as_deref())).collect()
    };

    fake::set_wave_base(&base);
    fake::set_image_base(&base);
    // The image host (i1.sndcdn.com): covers, avatars and banners point here. Any name
    // is an image (a gradient from the name), whatever size token it carries; the
    // `SWIFTCLOUD_MOCK_IMAGE_LATENCY_MS` delay shows the placeholders.
    {
        let delay: u64 =
            std::env::var("SWIFTCLOUD_MOCK_IMAGE_LATENCY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        s.on_prefix("GET", "img/", move |r| {
            std::thread::sleep(Duration::from_millis(delay));
            let name = r.path.trim_start_matches("/img/");
            Reply {
                status: 200,
                headers: vec![("Content-Type".into(), "image/png".into())],
                body: fake::image_png(name),
            }
        });
    }
    // The waveform host (wave.sndcdn.com): `waveform_url`s point here.
    s.on_prefix("GET", "wave/", |r| {
        let id =
            r.path.strip_prefix("/wave/fake-").and_then(|p| p.strip_suffix("_m.json")).and_then(|p| p.parse().ok());
        match id.and_then(fake::waveform) {
            Some(j) => Reply::json(j),
            None => Reply::status_json(404, json!({})),
        }
    });
    let w = world();
    serve_writes(&s, &base, &w);
    s.on("GET", "me", |r| match r.header("authorization") {
        Some("Bearer bad-token") => Reply::status_json(401, json!({})),
        // A second account for the switcher (the token the desktop's tests remember for it).
        Some("Bearer other-token") => Reply::json(fake::user(fake::artist_ids()[2]).unwrap_or_default()),
        _ => Reply::json(fake::user(ME).unwrap_or_default()),
    });
    let likes_url = format!("{base}/me/track_likes/ids");
    let wl = w.clone();
    s.on("GET", "me/track_likes/ids", move |r| {
        let ids = wl.lock().unwrap().likes.clone();
        let limit: usize = r.q("limit").and_then(|l| l.parse().ok()).unwrap_or(200);
        let offset: usize = r.q("offset").and_then(|o| o.parse().ok()).unwrap_or(0);
        let chunk: Vec<i64> = ids.iter().skip(offset).take(limit).copied().collect();
        let next = (!chunk.is_empty()).then(|| format!("{likes_url}?offset={}&limit={limit}", offset + chunk.len()));
        Reply::json(json!({"collection": chunk, "next_href": next}))
    });
    {
        let tracks_of = tracks_of.clone();
        s.on("GET", "tracks", move |r| {
            let ids: Vec<i64> = r.q("ids").unwrap_or("").split(',').filter_map(|x| x.parse().ok()).collect();
            Reply::json(Value::Array(tracks_of(&ids)))
        });
    }
    {
        let tracks_of = tracks_of.clone();
        let wc = w.clone();
        let base = base.clone();
        let m_related = media_base.map(str::to_string);
        s.on_prefix("GET", "tracks/", move |r| {
            let id = id_after(r, "/tracks/");
            if let (Some(id), true) = (id, r.path.ends_with("/related")) {
                return profiles::related(id, r, m_related.as_deref());
            }
            if let (Some(id), true) = (id, r.path.ends_with("/comments")) {
                let all = comments_of(&wc.lock().unwrap(), id);
                return paged(&format!("{base}/tracks/{id}/comments"), &all, r, 50);
            }
            if let (Some(id), true) = (id, r.path.ends_with("/related")) {
                // The next eight tracks of the catalog (some of them in any liked queue).
                let ids: Vec<i64> = (1..=8)
                    .map(|k| fake::FIRST_TRACK + (id - fake::FIRST_TRACK + k).rem_euclid(fake::TRACKS))
                    .collect();
                return page(tracks_of(&ids));
            }
            match id.map(|id| tracks_of(&[id])) {
                Some(mut v) if !v.is_empty() => Reply::json(v.remove(0)),
                _ => Reply::status_json(404, json!({})),
            }
        });
    }
    {
        // api-v2 comment delete: the account's own only.
        let w = w.clone();
        s.on_prefix("DELETE", "comments/", move |r| {
            let Some(id) = id_after(r, "/comments/") else { return Reply::status_json(404, json!({})) };
            let mut w = w.lock().unwrap();
            let mine = w.posted.iter().any(|p| p.0 == id) || fake::comment_author(id) == Some(ME);
            if !mine {
                return Reply::status_json(403, json!({"error": "not your comment"}));
            }
            w.deleted.insert(id);
            Reply::empty(204)
        });
    }
    // Comment likes (counts and mine) through the GraphQL gateway.
    s.on("POST", "graphql", |r| {
        let targets = r.json()["variables"]["targetUrns"].clone();
        let items: Vec<Value> = targets
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[])
            .iter()
            .filter_map(|t| {
                let target = t.as_str()?;
                let (likes, mine) = fake::comment_likes(urn::numeric(target)?);
                Some(json!({
                    "targetUrn": target,
                    "userInteraction": mine.then_some("sc:interactiontypevalue:like"),
                    "interactionCounts": [{"count": likes, "interactionTypeValueUrn": "sc:interactiontypevalue:like"}],
                }))
            })
            .collect();
        Reply::json(json!({"data": {"user": items}}))
    });
    {
        let wu = w.clone();
        let m = media_base.map(str::to_string);
        let base = base.clone();
        s.on_prefix("GET", "users/", move |r| {
            let Some(id) = id_after(r, "/users/") else { return Reply::status_json(404, json!({})) };
            let w = wu.lock().unwrap();
            if r.path.ends_with("/playlist_likes") && id == ME {
                let items: Vec<Value> =
                    w.liked.iter().map(|p| json!({"playlist": fake::playlist_json(p, None)})).collect();
                return page(items);
            }
            if r.path.ends_with("/playlists") && id == ME {
                return page(w.own.iter().map(|p| fake::playlist_json(p, None)).collect());
            }
            match fake::user(id) {
                Some(u) if r.path.trim_end_matches('/') == format!("/users/{id}") => Reply::json(u),
                Some(_) => {
                    let what = r.path.rsplit('/').next().unwrap_or("");
                    profiles::user_page(id, what, r, &base, &w, m.as_deref())
                }
                None => Reply::status_json(404, json!({})),
            }
        });
    }
    {
        let wu = w.clone();
        let m = media_base.map(str::to_string);
        let base = base.clone();
        s.on_prefix("GET", "stream/users/", move |r| {
            let Some(id) = id_after(r, "/stream/users/") else { return Reply::status_json(404, json!({})) };
            profiles::user_reposts(id, r, &base, &wu.lock().unwrap(), m.as_deref())
        });
    }
    profiles::serve(&s, &w);
    {
        let m = media_base.map(str::to_string);
        let wp = w.clone();
        // SWIFTCLOUD_MOCK_PLAYLIST_LATENCY_MS slows playlist reads, to see a page's loading state.
        let delay: u64 =
            std::env::var("SWIFTCLOUD_MOCK_PLAYLIST_LATENCY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        s.on_prefix("GET", "playlists/", move |r| {
            std::thread::sleep(Duration::from_millis(delay));
            let Some(id) = id_after(r, "/playlists/") else { return Reply::status_json(404, json!({})) };
            let (own, liked, other) = {
                let w = wp.lock().unwrap();
                (w.own.clone(), w.liked.clone(), w.other.clone())
            };
            if let Some(p) = own.iter().chain(&liked).chain(&other).find(|p| p.id == id) {
                return Reply::json(fake::playlist_json(p, m.as_deref()));
            }
            match usize::try_from(id - BUZZING_FIRST).ok().and_then(|i| buzzing(i, m.as_deref())) {
                Some(p) => Reply::json(p),
                None => Reply::status_json(404, json!({})),
            }
        });
    }
    {
        let m = media_base.map(str::to_string);
        s.on_prefix("GET", "system-playlists/", move |r| {
            let urn = r.path.trim_start_matches("/system-playlists/").to_string();
            let Some(genre) = urn.strip_prefix("soundcloud:system-playlists:trending-by-genre:") else {
                return Reply::status_json(404, json!({}));
            };
            let name = TRENDING_GENRES.iter().find(|g| g.id == genre).map_or(genre, |g| g.name);
            let mut tracks = chart("trending", genre, m.as_deref());
            if tracks.is_empty() {
                // Genres the fake library doesn't have: the overall chart, like a sparse real one.
                tracks = chart("trending", "all-genres", m.as_deref());
            }
            Reply::json(chart_playlist(0, format!("Trending: {name}"), tracks, Some(urn.clone())))
        });
    }
    {
        let m = media_base.map(str::to_string);
        let ws = w.clone();
        s.on("GET", "resolve", move |r| {
            let url = r.q("url").unwrap_or("");
            let buzz = url
                .strip_prefix("https://soundcloud.com/buzzing-playlists/sets/buzzing-")
                .and_then(|slug| BUZZING_GENRES.iter().position(|g| g.id == slug))
                .and_then(|i| buzzing(i, m.as_deref()));
            // The fake library's own permalinks (fake.rs): a track, a set, an artist.
            let rest = url.strip_prefix("https://soundcloud.com/").unwrap_or("");
            let track = rest
                .strip_prefix("fake/track-")
                .and_then(|id| id.parse().ok())
                .and_then(|id| fake::track(id, m.as_deref()));
            let set = rest.strip_prefix("fake/sets/").and_then(|id| id.parse::<i64>().ok()).and_then(|id| {
                let w = ws.lock().unwrap();
                w.own
                    .iter()
                    .chain(&w.liked)
                    .chain(&w.other)
                    .find(|p| p.id == id)
                    .map(|p| fake::playlist_json(p, m.as_deref()))
            });
            let user = fake::artist_ids()
                .into_iter()
                .filter_map(fake::user)
                .find(|u| u["permalink_url"].as_str() == Some(url.split(['?', '#']).next().unwrap_or(url)));
            match buzz.or(track).or(set).or(user) {
                Some(p) => Reply::json(p),
                None => Reply::status_json(404, json!({})),
            }
        });
    }
    for category in ["", "/tracks", "/users", "/playlists", "/playlists_without_albums", "/albums"] {
        let m = media_base.map(str::to_string);
        let ws = w.clone();
        let search_url = format!("{base}/search{category}");
        s.on("GET", &format!("search{category}"), move |r| {
            let q = r.q("q").unwrap_or("").to_string();
            let mut out = Vec::new();
            if matches!(category, "" | "/tracks") {
                out.extend(catalog(m.as_deref()).into_iter().filter(|t| {
                    let hay = format!("{} {} {}", t["title"], t["user"]["username"], t["genre"]);
                    words_match(&q, &hay)
                }));
            }
            if matches!(category, "" | "/users") {
                out.extend(
                    fake::artist_ids()
                        .into_iter()
                        .filter_map(fake::user)
                        .filter(|u| words_match(&q, u["username"].as_str().unwrap_or(""))),
                );
            }
            if matches!(category, "" | "/playlists" | "/playlists_without_albums" | "/albums") {
                let (own, liked, other) = {
                    let w = ws.lock().unwrap();
                    (w.own.clone(), w.liked.clone(), w.other.clone())
                };
                out.extend(
                    own.iter()
                        .chain(&liked)
                        .chain(&other)
                        .filter(|p| p.public && words_match(&q, &p.title))
                        .filter(|p| category != "/albums" || p.album)
                        .filter(|p| category != "/playlists_without_albums" || !p.album)
                        .map(|p| fake::playlist_json(p, m.as_deref())),
                );
            }
            // `limit` and `offset` page it (the cursor keeps the query), 30 a page by default.
            let encoded: String = q
                .bytes()
                .map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") })
                .collect();
            let limit = r.q("limit").and_then(|l| l.parse().ok()).unwrap_or(30usize).clamp(1, 200);
            let offset: usize = r.q("offset").and_then(|o| o.parse().ok()).unwrap_or(0);
            let chunk: Vec<Value> = out.iter().skip(offset).take(limit).cloned().collect();
            let end = offset + chunk.len();
            let next = (end < out.len()).then(|| format!("{search_url}?q={encoded}&offset={end}&limit={limit}"));
            Reply::json(json!({"collection": chunk, "next_href": next, "total_results": out.len()}))
        });
    }
    s.on("GET", "search/queries", |r| {
        let q = r.q("q").unwrap_or("").to_lowercase();
        let hits: Vec<Value> = (fake::FIRST_TRACK..fake::FIRST_TRACK + fake::TRACKS)
            .map(fake::title)
            .filter(|t| t.to_lowercase().starts_with(&q))
            .take(8)
            .map(|t| json!({"output": t.to_lowercase(), "query": t}))
            .collect();
        page(hits)
    });
    {
        let tracks_of = tracks_of.clone();
        let wh = w.clone();
        s.on("GET", "me/play-history/tracks", move |_| {
            let history = wh.lock().unwrap().history.clone();
            let entries: Vec<Value> = history
                .iter()
                .filter_map(|&(t, at)| Some(json!({"track": tracks_of(&[t]).into_iter().next()?, "played_at": at})))
                .collect();
            Reply::json(json!({"collection": entries, "next_href": null}))
        });
    }
    {
        let m = media_base.map(str::to_string);
        let ws = w.clone();
        s.on("GET", "mixed-selections", move |_| {
            let rows = selections(&ws.lock().unwrap(), m.as_deref());
            Reply::json(json!({"collection": rows, "next_href": null}))
        });
    }
    {
        // The feed: 12 entries a page whatever `limit` asks, newest first.
        let tracks_of = tracks_of.clone();
        let m = media_base.map(str::to_string);
        let ws = w.clone();
        let url = format!("{base}/stream");
        s.on("GET", "stream", move |r| {
            let sets: Vec<Value> = {
                let w = ws.lock().unwrap();
                w.liked.iter().map(|p| fake::playlist_json(p, m.as_deref())).collect()
            };
            let entries: Vec<Value> = (0..fake::STREAM_LEN)
                .filter_map(|i| {
                    let (kind, actor, track, set) = fake::stream_entry(i);
                    let mut e = json!({
                        "type": kind, "uuid": format!("mock-stream-{i}"), "created_at": fake::stream_time(i),
                        "user": fake::user(actor), "caption": fake::stream_caption(i),
                    });
                    match (track, set) {
                        (Some(t), _) => e["track"] = tracks_of(&[t]).into_iter().next()?,
                        (None, Some(k)) => e["playlist"] = sets.get(k)?.clone(),
                        _ => return None,
                    }
                    Some(e)
                })
                .collect();
            paged(&url, &entries, r, 12)
        });
    }
    if let Some(f) = fixtures.clone() {
        let tracks = f.tracks().to_vec();
        s.on_prefix("GET", "media/", move |r| {
            let Some(id) = id_after(r, "/media/") else { return Reply::status_json(404, json!({})) };
            let ft = &tracks[(id as usize) % tracks.len()];
            match f.resolver().sign(ft, ft.transcodings[0].clone()) {
                Ok(stream) => Reply::json(json!({"url": stream.url})),
                Err(e) => Reply::status_json(500, json!({"error": e.to_string()})),
            }
        });
    }

    let url = format!("{base}/");
    println!("mock api-v2 at {url}");
    println!(
        "  account {ME} ({}), {} likes, media {}",
        fake::ME_NAME,
        w.lock().unwrap().likes.len(),
        if fixtures.is_some() { "on (HLS fixtures)" } else { "off" }
    );
    if let Some(p) = url_file {
        std::fs::write(&p, &url).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    let mut logged = 0;
    loop {
        match &log_file {
            Some(path) => {
                let requests = s.requests();
                if requests.len() > logged {
                    use std::io::Write;
                    let mut f =
                        std::fs::OpenOptions::new().create(true).append(true).open(path).map_err(|e| e.to_string())?;
                    for r in &requests[logged..] {
                        writeln!(f, "{}", r.line()).map_err(|e| e.to_string())?;
                    }
                    logged = requests.len();
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            None => std::thread::sleep(Duration::from_secs(3600)),
        }
    }
}
