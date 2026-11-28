//! Catalog models decoded from api-v2 JSON (CoreKit `Networking/DTO.swift` decoders,
//! `Models/Models.swift` shapes) for everything beyond playback: users, playlists,
//! feed entries, comments, home selections, search results.
//!
//! `model::Track` stays the playback engine's slim view; [`TrackInfo`] wraps it with the
//! metadata pages show (artist, artwork, counts, tags) instead of growing it, so the
//! player and stream code keep their types. Decoders are decode-if-present like the
//! Swift ones: an odd or missing field never fails a whole page, and objects without
//! their essentials (id/title) are skipped.

use serde_json::Value;

use crate::model::Track;
pub use crate::model_util::{int_coerced, parse_tag_list};
use crate::model_util::{is_system_playlist, system_playlist_id, user_handle};

fn opt_str(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

/// URN helpers (the official API's paths take `soundcloud:<kind>:<id>`).
pub mod urn {
    use super::*;

    pub fn track(id: i64) -> String {
        format!("soundcloud:tracks:{id}")
    }

    pub fn user(id: i64) -> String {
        format!("soundcloud:users:{id}")
    }

    pub fn playlist(id: i64) -> String {
        format!("soundcloud:playlists:{id}")
    }

    /// Trailing numeric id of a urn.
    pub fn numeric(urn: &str) -> Option<i64> {
        urn.rsplit(':').next()?.parse().ok()
    }

    /// Numeric id from an object's `id` or `urn` field (official API objects carry both).
    pub fn id_of(j: &Value) -> Option<i64> {
        int_coerced(&j["id"]).or_else(|| j["urn"].as_str().and_then(numeric))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub full_name: Option<String>,
    pub avatar_url: Option<String>,
    pub permalink_url: Option<String>,
    pub followers_count: Option<i64>,
    pub followings_count: Option<i64>,
    pub track_count: Option<i64>,
    pub playlist_count: Option<i64>,
    pub likes_count: Option<i64>,
    pub verified: bool,
    pub city: Option<String>,
    pub country: Option<String>,
    pub description: Option<String>,
    pub banner_url: Option<String>,
}

impl User {
    pub fn from_json(j: &Value) -> Option<Self> {
        let id = int_coerced(&j["id"])?;
        let username = j["username"].as_str().or_else(|| j["full_name"].as_str())?.to_string();
        Some(Self {
            id,
            username,
            full_name: opt_str(&j["full_name"]),
            avatar_url: opt_str(&j["avatar_url"]),
            permalink_url: opt_str(&j["permalink_url"]),
            followers_count: int_coerced(&j["followers_count"]),
            followings_count: int_coerced(&j["followings_count"]),
            track_count: int_coerced(&j["track_count"]),
            playlist_count: int_coerced(&j["playlist_count"]),
            likes_count: int_coerced(&j["likes_count"]),
            verified: j["verified"].as_bool().unwrap_or(false),
            city: opt_str(&j["city"]),
            country: opt_str(&j["country_code"]).or_else(|| opt_str(&j["country"])),
            description: opt_str(&j["description"]),
            banner_url: opt_str(&j["visuals"]["visuals"][0]["visual_url"]),
        })
    }

    /// This copy with what it leaves out taken from `old` (a user embedded in another
    /// object has no banner, bio or counts; storing it as it is would strip the profile's).
    pub fn filled_from(mut self, old: &User) -> Self {
        fn keep<T: Clone>(new: &mut Option<T>, old: &Option<T>) {
            if new.is_none() {
                new.clone_from(old);
            }
        }
        keep(&mut self.full_name, &old.full_name);
        keep(&mut self.avatar_url, &old.avatar_url);
        keep(&mut self.permalink_url, &old.permalink_url);
        keep(&mut self.followers_count, &old.followers_count);
        keep(&mut self.followings_count, &old.followings_count);
        keep(&mut self.track_count, &old.track_count);
        keep(&mut self.playlist_count, &old.playlist_count);
        keep(&mut self.likes_count, &old.likes_count);
        keep(&mut self.city, &old.city);
        keep(&mut self.country, &old.country);
        keep(&mut self.description, &old.description);
        keep(&mut self.banner_url, &old.banner_url);
        self
    }

    /// Handle from the permalink (`bbb` for https://soundcloud.com/bbb), else the username.
    pub fn handle(&self) -> String {
        user_handle(self.permalink_url.as_deref(), &self.username)
    }
}

/// A track with page metadata. `track` is what the player needs.
#[derive(Clone, Debug)]
pub struct TrackInfo {
    pub track: Track,
    pub user: Option<User>,
    pub user_id: Option<i64>,
    pub artwork_url: Option<String>,
    pub waveform_url: Option<String>,
    pub permalink_url: Option<String>,
    pub play_count: Option<i64>,
    pub likes_count: Option<i64>,
    pub reposts_count: Option<i64>,
    pub comment_count: Option<i64>,
    pub genre: Option<String>,
    /// `display_date`, else `created_at` (ISO-8601 UTC as sent).
    pub created_at: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    /// The object as api-v2 sent it; `Null` for a track read back from the SQLite cache
    /// (which stores CoreKit's model, not the api-v2 JSON).
    pub raw: Value,
}

impl TrackInfo {
    /// None only without the essentials (id/title): e.g. the `{id, kind, policy}`
    /// stubs api-v2 embeds in playlists past the first few tracks.
    pub fn from_json(j: &Value) -> Option<Self> {
        let track = Track::from_json(j)?;
        let user = User::from_json(&j["user"]);
        Some(Self {
            user_id: int_coerced(&j["user_id"]).or(user.as_ref().map(|u| u.id)),
            user,
            artwork_url: opt_str(&j["artwork_url"]),
            waveform_url: opt_str(&j["waveform_url"]),
            permalink_url: opt_str(&j["permalink_url"]),
            play_count: int_coerced(&j["playback_count"]),
            likes_count: int_coerced(&j["likes_count"]),
            reposts_count: int_coerced(&j["reposts_count"]),
            comment_count: int_coerced(&j["comment_count"]),
            genre: opt_str(&j["genre"]),
            created_at: opt_str(&j["display_date"]).or_else(|| opt_str(&j["created_at"])),
            description: opt_str(&j["description"]),
            tags: parse_tag_list(j["tag_list"].as_str().unwrap_or("")),
            raw: j.clone(),
            track,
        })
    }

    pub fn id(&self) -> i64 {
        self.track.id
    }

    pub fn urn(&self) -> String {
        urn::track(self.track.id)
    }

    /// What soundcloud.com shows: the track's artwork, else the uploader's avatar.
    pub fn display_artwork_url(&self) -> Option<&str> {
        self.artwork_url.as_deref().or(self.user.as_ref().and_then(|u| u.avatar_url.as_deref()))
    }

    pub fn artist_name(&self) -> &str {
        self.user.as_ref().map(|u| u.username.as_str()).unwrap_or("Unknown artist")
    }

    pub fn is_blocked(&self) -> bool {
        self.track.is_blocked()
    }
}

#[derive(Clone, Debug)]
pub struct Playlist {
    /// Numeric id for regular playlists; a stable hash of the urn for system playlists.
    pub id: i64,
    /// `soundcloud:playlists:<id>` or `soundcloud:system-playlists:<…>`.
    pub urn: String,
    pub title: String,
    pub owner: Option<User>,
    pub track_count: i64,
    pub likes_count: Option<i64>,
    pub artwork_url: Option<String>,
    pub permalink_url: Option<String>,
    pub is_album: bool,
    /// Hydrated tracks (may be a prefix of `track_ids` until fully hydrated).
    pub tracks: Vec<TrackInfo>,
    /// Every track id in order, including the stubs api-v2 doesn't hydrate.
    pub track_ids: Vec<i64>,
    pub description: Option<String>,
    pub is_public: bool,
    pub created_at: Option<String>,
}

impl Playlist {
    /// Regular playlists (`id` numeric) and system playlists (`id`/`urn` strings).
    pub fn from_json(j: &Value) -> Option<Self> {
        let title = j["title"].as_str()?.to_string();
        let (id, urn) = if j["kind"].as_str() == Some("system-playlist") {
            let u = j["urn"].as_str().or_else(|| j["id"].as_str())?.to_string();
            (system_playlist_id(&u), u)
        } else {
            let n = int_coerced(&j["id"])?;
            (n, j["urn"].as_str().map(str::to_string).unwrap_or_else(|| urn::playlist(n)))
        };
        let embedded = j["tracks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        // The raw array holds every id; only the first ~5 entries are full objects.
        let track_ids: Vec<i64> = embedded.iter().filter_map(|t| int_coerced(&t["id"])).collect();
        let tracks: Vec<TrackInfo> = embedded.iter().filter_map(TrackInfo::from_json).collect();
        let is_album = j["is_album"].as_bool().unwrap_or_else(|| {
            j["set_type"].as_str().is_some_and(|s| ["album", "ep", "single", "compilation"].contains(&s))
        });
        let is_public = j["sharing"]
            .as_str()
            .map(|s| s == "public")
            .or_else(|| j["public"].as_bool())
            .or_else(|| j["is_public"].as_bool())
            .unwrap_or(true);
        Some(Self {
            id,
            urn,
            title,
            owner: User::from_json(&j["user"]),
            track_count: int_coerced(&j["track_count"]).unwrap_or(track_ids.len() as i64),
            likes_count: int_coerced(&j["likes_count"]),
            artwork_url: opt_str(&j["artwork_url"]).or_else(|| opt_str(&j["calculated_artwork_url"])),
            permalink_url: opt_str(&j["permalink_url"]),
            is_album,
            tracks,
            track_ids,
            description: opt_str(&j["short_description"]).or_else(|| opt_str(&j["description"])),
            is_public,
            created_at: opt_str(&j["display_date"]).or_else(|| opt_str(&j["created_at"])),
        })
    }

    pub fn is_system(&self) -> bool {
        is_system_playlist(&self.urn)
    }

    /// Every id known and every track loaded. Liked playlists arrive from
    /// `playlist_likes` with no track list at all (0 ids, track_count > 0): not hydrated.
    pub fn is_fully_hydrated(&self) -> bool {
        self.track_ids.len() as i64 >= self.track_count && self.tracks.len() >= self.track_ids.len()
    }

    /// Cover: own artwork, else the first track's (what soundcloud.com does).
    pub fn display_artwork_url(&self) -> Option<&str> {
        self.artwork_url.as_deref().or_else(|| self.tracks.first().and_then(TrackInfo::display_artwork_url))
    }

    /// Same playlist with these hydrated tracks; `track_ids` stays the authoritative
    /// order (Swift `with(tracks:)`), so ids SoundCloud no longer returns stay listed.
    pub fn with_tracks(&self, tracks: Vec<TrackInfo>) -> Self {
        Self { tracks, ..self.clone() }
    }
}

/// `/stream` entry kinds (FeedEntry.Kind).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedKind {
    Track,
    TrackRepost,
    TrackLike,
    Playlist,
    PlaylistRepost,
    PlaylistLike,
    UserFollow,
}

impl FeedKind {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "track" => Self::Track,
            "track-repost" => Self::TrackRepost,
            "track-like" => Self::TrackLike,
            "playlist" => Self::Playlist,
            "playlist-repost" => Self::PlaylistRepost,
            "playlist-like" => Self::PlaylistLike,
            "user-follow" => Self::UserFollow,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct FeedEntry {
    /// Server uuid when present (unique per entry, unlike the track id).
    pub id: String,
    pub kind: FeedKind,
    pub actor: Option<User>,
    pub track: Option<TrackInfo>,
    pub playlist: Option<Playlist>,
    pub caption: Option<String>,
    pub created_at: Option<String>,
}

impl FeedEntry {
    /// `/stream` entries: `{type, user (actor), track|playlist, uuid, caption, created_at}`.
    pub fn from_json(j: &Value, index: usize) -> Option<Self> {
        let raw_type = j["type"].as_str().or_else(|| j["kind"].as_str())?;
        let kind = FeedKind::parse(raw_type)?;
        let actor = User::from_json(&j["user"]).or_else(|| User::from_json(&j["origin"]));
        let track = TrackInfo::from_json(&j["track"]);
        let playlist = Playlist::from_json(&j["playlist"]);
        if track.is_none() && playlist.is_none() {
            return None;
        }
        let object = track
            .as_ref()
            .map(|t| format!("t{}", t.id()))
            .or_else(|| playlist.as_ref().map(|p| format!("p{}", p.id)))
            .unwrap_or_else(|| "x".into());
        let id = j["uuid"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| format!("{raw_type}-{object}-{}-{index}", actor.as_ref().map(|a| a.id).unwrap_or(0)));
        Some(Self {
            id,
            kind,
            actor,
            track,
            playlist,
            caption: j["caption"].as_str().map(str::to_string),
            created_at: opt_str(&j["created_at"]),
        })
    }

    pub fn is_repost(&self) -> bool {
        matches!(self.kind, FeedKind::TrackRepost | FeedKind::PlaylistRepost)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Comment {
    pub id: i64,
    pub body: String,
    /// Position in the track (ms); None for comments not pinned to a time.
    pub timestamp_ms: Option<i64>,
    pub created_at: Option<String>,
    pub user: Option<User>,
}

impl Comment {
    pub fn from_json(j: &Value) -> Option<Self> {
        Some(Self {
            id: urn::id_of(j)?,
            body: j["body"].as_str()?.to_string(),
            timestamp_ms: int_coerced(&j["timestamp"]),
            created_at: opt_str(&j["created_at"]),
            user: User::from_json(&j["user"]),
        })
    }
}

/// A top-level comment with its replies. SoundCloud threads by timestamp: a reply is a
/// later comment at the same position; `threaded=1` returns each thread contiguously.
#[derive(Clone, Debug)]
pub struct CommentThread {
    pub root: Comment,
    pub replies: Vec<Comment>,
}

impl CommentThread {
    pub fn group(comments: Vec<Comment>) -> Vec<Self> {
        let mut out: Vec<Self> = Vec::new();
        for c in comments {
            match out.last_mut() {
                Some(last) if c.timestamp_ms.is_some() && c.timestamp_ms == last.root.timestamp_ms => {
                    last.replies.push(c)
                }
                _ => out.push(Self { root: c, replies: Vec::new() }),
            }
        }
        out
    }
}

#[derive(Clone, Debug)]
pub enum SelectionItem {
    Playlist(Box<Playlist>),
    User(Box<User>),
}

/// A home row from `GET /mixed-selections`.
#[derive(Clone, Debug)]
pub struct Selection {
    /// Selection urn.
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub items: Vec<SelectionItem>,
}

impl Selection {
    pub fn from_json(j: &Value) -> Option<Self> {
        let title = j["title"].as_str()?.to_string();
        let id = j["urn"].as_str().or_else(|| j["id"].as_str()).map(str::to_string).unwrap_or_else(|| title.clone());
        let items: Vec<SelectionItem> = j["items"]["collection"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[])
            .iter()
            .filter_map(|item| match item["kind"].as_str() {
                Some("playlist" | "system-playlist") => {
                    Playlist::from_json(item).map(|p| SelectionItem::Playlist(Box::new(p)))
                }
                Some("user") => User::from_json(item).map(|u| SelectionItem::User(Box::new(u))),
                _ => None,
            })
            .collect();
        if items.is_empty() {
            return None;
        }
        Some(Self { id, title, description: j["description"].as_str().map(str::to_string), items })
    }
}

/// A page of results plus the cursor (`next_href`) for the next one.
#[derive(Clone, Debug)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SearchResult {
    pub tracks: Vec<TrackInfo>,
    pub users: Vec<User>,
    pub playlists: Vec<Playlist>,
    pub next_href: Option<String>,
    pub total: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::stable_hash64;
    use crate::mock_http::shapes;
    use serde_json::json;

    #[test]
    fn decodes_tracks_and_skips_stubs() {
        let t = TrackInfo::from_json(&shapes::track(5)).unwrap();
        assert_eq!((t.id(), t.artist_name(), t.genre.as_deref()), (5, "Artist", Some("House")));
        assert_eq!(t.tags, vec!["deep", "late night", "house"]);
        assert!(TrackInfo::from_json(&shapes::stub(6)).is_none());
        // ids may come as strings
        assert_eq!(TrackInfo::from_json(&json!({"id": "7", "title": "x"})).unwrap().id(), 7);
    }

    #[test]
    fn playlist_reads_ids_from_the_raw_array() {
        let ids: Vec<i64> = (1..=12).collect();
        let p = Playlist::from_json(&shapes::playlist(40, "Mix", 1, &ids)).unwrap();
        assert_eq!(p.track_ids, ids);
        assert_eq!(p.tracks.len(), 5);
        assert!(!p.is_fully_hydrated());
        assert!(p.is_public && !p.is_album);
    }

    #[test]
    fn system_playlists_get_a_stable_id() {
        let urn = "soundcloud:system-playlists:trending-by-genre:house";
        let p =
            Playlist::from_json(&json!({"kind": "system-playlist", "urn": urn, "title": "T", "tracks": []})).unwrap();
        assert_eq!(p.id, stable_hash64(urn) as i64);
        assert!(p.is_system());
        // FNV-1a reference value ("a").
        assert_eq!(stable_hash64("a"), 0xaf63dc4c8601ec8c);
    }

    #[test]
    fn feed_entries_and_threads() {
        let e = FeedEntry::from_json(
            &json!({"type": "track-repost", "user": shapes::user(3, "R"), "track": shapes::track(9), "uuid": "u1"}),
            0,
        )
        .unwrap();
        assert!(e.is_repost() && e.id == "u1" && e.actor.unwrap().id == 3);
        assert!(FeedEntry::from_json(&json!({"type": "user-follow"}), 0).is_none());
        let c = |id: i64, ts: i64| Comment {
            id,
            body: String::new(),
            timestamp_ms: Some(ts),
            created_at: None,
            user: None,
        };
        let threads = CommentThread::group(vec![c(1, 10), c(2, 10), c(3, 20)]);
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0].replies.len(), 1);
    }

    #[test]
    fn user_handle_from_permalink() {
        let u = User::from_json(&shapes::user(1, "Bbb")).unwrap();
        assert_eq!(u.handle(), "bbb");
        assert_eq!(u.country.as_deref(), Some("DE"));
        assert_eq!(u.city, None);
    }
}
