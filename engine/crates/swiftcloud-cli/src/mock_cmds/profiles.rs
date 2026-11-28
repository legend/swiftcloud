//! The mock's profiles and social writes: what a user's page shows (top tracks, the paged
//! Tracks / Reposts / Likes / Albums / Playlists tabs, followers, followings, "Fans Also
//! Like"), a track's related tracks, and the account's follows and reposts (the id lists
//! api-v2 serves, the writes the official API takes). Pages hold five rows so the
//! desktop's paging shows with a handful of made-up rows.
//!
//! The server refuses to follow `fake::FOLLOW_REFUSED` and to repost track
//! `fake::REPOST_REFUSED` (503), which is how the window's rollback and toast are seen.

use super::*;

/// Rows per page of the profile lists.
const PAGE: usize = 5;

fn users_json(ids: &[i64]) -> Vec<Value> {
    ids.iter().filter_map(|&id| fake::user(id)).collect()
}

fn tracks_json(ids: &[i64], media: Option<&str>) -> Vec<Value> {
    ids.iter().filter_map(|&id| fake::track(id, media)).collect()
}

/// What `GET /users/<id>/<what>` answers for a user the fake library knows.
pub(super) fn user_page(id: i64, what: &str, r: &Recorded, base: &str, w: &World, media: Option<&str>) -> Reply {
    let url = format!("{base}/users/{id}/{what}");
    let me = id == ME;
    match what {
        "toptracks" => page(tracks_json(&fake::top_tracks(id), media)),
        "tracks" => paged(&url, &tracks_json(&fake::tracks_by(id), media), r, PAGE),
        "track_likes" => {
            let ids = if me { w.likes.iter().take(40).copied().collect() } else { fake::likes_of(id) };
            let rows: Vec<Value> = tracks_json(&ids, media).into_iter().map(|t| json!({"track": t})).collect();
            paged(&url, &rows, r, PAGE)
        }
        "playlists_without_albums" | "albums" => {
            let albums = what == "albums";
            let sets: Vec<Value> = w
                .own
                .iter()
                .chain(&w.liked)
                .chain(&w.other)
                .filter(|p| p.owner == id && p.album == albums && (me || p.public))
                .map(|p| fake::playlist_json(p, media))
                .collect();
            paged(&url, &sets, r, PAGE)
        }
        "followers" => {
            let ids = if me { fake::neighbours(fake::artist_ids()[0], 0, 3) } else { fake::neighbours(id, 0, 9) };
            paged(&url, &users_json(&ids), r, PAGE)
        }
        "followings" => {
            let ids = if me { w.following.clone() } else { fake::neighbours(id, 2, 9) };
            paged(&url, &users_json(&ids), r, PAGE)
        }
        "relatedartists" => page(users_json(&fake::neighbours(id, 4, 5))),
        _ => page(vec![]),
    }
}

/// `GET /stream/users/<id>/reposts`: the track reposts of a profile.
pub(super) fn user_reposts(id: i64, r: &Recorded, base: &str, w: &World, media: Option<&str>) -> Reply {
    let ids = if id == ME { w.reposted_tracks.clone() } else { fake::reposts_of(id) };
    let actor = fake::user(id);
    let rows: Vec<Value> = ids
        .iter()
        .enumerate()
        .filter_map(|(i, &t)| {
            Some(json!({
                "type": "track-repost", "uuid": format!("mock-repost-{id}-{i}"),
                "created_at": fake::stream_time(i), "user": actor, "track": fake::track(t, media)?,
            }))
        })
        .collect();
    paged(&format!("{base}/stream/users/{id}/reposts"), &rows, r, PAGE)
}

/// `GET /tracks/<id>/related`: other tracks of the genre, then the artist's.
pub(super) fn related(id: i64, r: &Recorded, media: Option<&str>) -> Reply {
    let limit: usize = r.q("limit").and_then(|l| l.parse().ok()).unwrap_or(10);
    let mut ids: Vec<i64> = (fake::FIRST_TRACK..fake::FIRST_TRACK + fake::TRACKS)
        .filter(|&t| t != id && fake::genre_of(t) == fake::genre_of(id))
        .collect();
    let same_artist: Vec<i64> =
        fake::tracks_by(fake::artist_of(id)).into_iter().filter(|&t| t != id && !ids.contains(&t)).collect();
    ids.extend(same_artist);
    ids.truncate(limit);
    page(tracks_json(&ids, media))
}

fn urn_of(r: &Recorded, prefix: &str) -> Option<i64> {
    urn_id(r, prefix)
}

/// The account's follow and repost ids (api-v2) and writes (the official API).
pub(super) fn serve(s: &MockServer, w: &Shared) {
    {
        let w = w.clone();
        s.on("GET", "me/track_reposts/ids", move |_| {
            Reply::json(json!({"collection": w.lock().unwrap().reposted_tracks.clone(), "next_href": null}))
        });
    }
    {
        let w = w.clone();
        s.on("GET", "me/playlist_reposts/ids", move |_| {
            Reply::json(json!({"collection": w.lock().unwrap().reposted_playlists.clone(), "next_href": null}))
        });
    }
    {
        let w = w.clone();
        s.on("GET", &format!("users/{ME}/followings/ids"), move |_| {
            Reply::json(json!({"collection": w.lock().unwrap().following.clone(), "next_href": null}))
        });
    }
    {
        let w = w.clone();
        s.on_prefix("PUT", "official/me/followings/", move |r| {
            let id = urn_of(r, "/official/me/followings/");
            if id == Some(fake::FOLLOW_REFUSED) {
                return Reply::status_json(503, json!({"error": "mock: refused"}));
            }
            if let Some(id) = id.filter(|&id| fake::user(id).is_some()) {
                let mut w = w.lock().unwrap();
                w.following.retain(|&x| x != id);
                w.following.insert(0, id);
            }
            Reply::status_json(201, json!({}))
        });
    }
    {
        let w = w.clone();
        s.on_prefix("DELETE", "official/me/followings/", move |r| {
            let id = urn_of(r, "/official/me/followings/");
            w.lock().unwrap().following.retain(|&x| Some(x) != id);
            Reply::status_json(200, json!({}))
        });
    }
    for (kind, tracks) in [("tracks", true), ("playlists", false)] {
        let prefix = format!("/official/reposts/{kind}/");
        let route = format!("official/reposts/{kind}/");
        {
            let (w, prefix) = (w.clone(), prefix.clone());
            s.on_prefix("POST", &route, move |r| {
                let id = urn_of(r, &prefix);
                if tracks && id == Some(fake::REPOST_REFUSED) {
                    return Reply::status_json(503, json!({"error": "mock: refused"}));
                }
                if let Some(id) = id {
                    let mut w = w.lock().unwrap();
                    let list = if tracks { &mut w.reposted_tracks } else { &mut w.reposted_playlists };
                    list.retain(|&x| x != id);
                    list.insert(0, id);
                }
                Reply::status_json(201, json!({}))
            });
        }
        let w = w.clone();
        s.on_prefix("DELETE", &route, move |r| {
            let id = urn_of(r, &prefix);
            let mut w = w.lock().unwrap();
            let list = if tracks { &mut w.reposted_tracks } else { &mut w.reposted_playlists };
            list.retain(|&x| Some(x) != id);
            Reply::status_json(200, json!({}))
        });
    }
}
