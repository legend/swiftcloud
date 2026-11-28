//! The JSON in the `json` columns of `tracks`, `users` and `playlists`, and in a few kv
//! values (`session.me.<id>`).
//!
//! CoreKit stores its own Codable models there (`Models/Models.swift`) through a default
//! `JSONEncoder`: property names as keys (`durationMS`, `artworkURL`, `rawJSON`, …), nil
//! optionals left out, URLs as strings, `Date` as seconds since 2001-01-01, `Data` as
//! base64 (`rawJSON` is always empty: `""`). Decoding mirrors Swift exactly, including
//! what it treats as an error: a `User` needs `id`, `username`, `verified` and `rawJSON`,
//! so an api-v2 user nested in a mirror row fails the mirror decode — and then, like
//! `CacheStore.decodeTrack`, the row is read as raw api-v2 JSON (snake_case, written
//! by early builds) through the `TrackDTO`/`UserDTO`/`PlaylistDTO` rules.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::swift;
use crate::model;
pub use crate::model_util::parse_tag_list;
use crate::model_util::{int_coerced, is_system_playlist, system_playlist_id, user_handle};

/// `Transcoding.ProtocolKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TranscodingKind {
    Hls,
    Progressive,
}

/// `Transcoding` (`url` is the api-v2 resolve link, not a media URL).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CachedTranscoding {
    pub url: String,
    pub kind: TranscodingKind,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption: Option<String>,
}

/// `User` (synthesized Codable: `verified` and `rawJSON` are required keys).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CachedUser {
    pub id: i64,
    pub username: String,
    #[serde(rename = "fullName", default, skip_serializing_if = "Option::is_none")]
    pub full_name: Option<String>,
    #[serde(rename = "avatarURL", default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    #[serde(rename = "permalinkURL", default, skip_serializing_if = "Option::is_none")]
    pub permalink_url: Option<String>,
    #[serde(rename = "followersCount", default, skip_serializing_if = "Option::is_none")]
    pub followers_count: Option<i64>,
    #[serde(rename = "followingsCount", default, skip_serializing_if = "Option::is_none")]
    pub followings_count: Option<i64>,
    #[serde(rename = "trackCount", default, skip_serializing_if = "Option::is_none")]
    pub track_count: Option<i64>,
    #[serde(rename = "playlistCount", default, skip_serializing_if = "Option::is_none")]
    pub playlist_count: Option<i64>,
    #[serde(rename = "likesCount", default, skip_serializing_if = "Option::is_none")]
    pub likes_count: Option<i64>,
    pub verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(rename = "descriptionText", default, skip_serializing_if = "Option::is_none")]
    pub description_text: Option<String>,
    #[serde(rename = "bannerURL", default, skip_serializing_if = "Option::is_none")]
    pub banner_url: Option<String>,
    /// base64 `Data`; CoreKit never fills it (`""`).
    #[serde(rename = "rawJSON")]
    pub raw_json: String,
}

impl CachedUser {
    pub fn new(id: i64, username: impl Into<String>) -> Self {
        Self {
            id,
            username: username.into(),
            full_name: None,
            avatar_url: None,
            permalink_url: None,
            followers_count: None,
            followings_count: None,
            track_count: None,
            playlist_count: None,
            likes_count: None,
            verified: false,
            city: None,
            country: None,
            description_text: None,
            banner_url: None,
            raw_json: String::new(),
        }
    }

    /// This copy with what it leaves out taken from `old`. Users embedded in other objects
    /// (a playlist's owner, a feed actor, a search hit) come without the banner, bio or
    /// counts of the profile itself, and storing one as it is would strip them.
    pub fn filled_from(mut self, old: &CachedUser) -> Self {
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
        keep(&mut self.description_text, &old.description_text);
        keep(&mut self.banner_url, &old.banner_url);
        self
    }

    /// `User.handle`: the permalink's last path component, else the username.
    pub fn handle(&self) -> String {
        user_handle(self.permalink_url.as_deref(), &self.username)
    }

    /// Mirror JSON, else api-v2 (`UserDTO.decode`).
    pub fn decode(json: &[u8]) -> Option<Self> {
        serde_json::from_slice(json).ok().or_else(|| Self::from_api_v2(&serde_json::from_slice(json).ok()?))
    }

    /// `UserDTO.decode`.
    pub fn from_api_v2(j: &Value) -> Option<Self> {
        let id = int_coerced(&j["id"])?;
        let username = j["username"].as_str().or_else(|| j["full_name"].as_str())?.to_string();
        Some(Self {
            full_name: non_empty(&j["full_name"]),
            avatar_url: url(&j["avatar_url"]),
            permalink_url: url(&j["permalink_url"]),
            followers_count: int_coerced(&j["followers_count"]),
            followings_count: int_coerced(&j["followings_count"]),
            track_count: int_coerced(&j["track_count"]),
            playlist_count: int_coerced(&j["playlist_count"]),
            likes_count: int_coerced(&j["likes_count"]),
            verified: j["verified"].as_bool().unwrap_or(false),
            city: non_empty(&j["city"]),
            country: non_empty(&j["country_code"]).or_else(|| non_empty(&j["country"])),
            description_text: non_empty(&j["description"]),
            banner_url: url(&j["visuals"]["visuals"][0]["visual_url"]),
            ..Self::new(id, username)
        })
    }
}

fn yes() -> bool {
    true
}

/// `Track` as CoreKit caches it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CachedTrack {
    pub id: i64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<CachedUser>,
    #[serde(rename = "userID", default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<i64>,
    /// Full length (`full_duration`, else `duration`).
    #[serde(rename = "durationMS", default)]
    pub duration_ms: i64,
    #[serde(rename = "artworkURL", default, skip_serializing_if = "Option::is_none")]
    pub artwork_url: Option<String>,
    #[serde(rename = "waveformURL", default, skip_serializing_if = "Option::is_none")]
    pub waveform_url: Option<String>,
    /// soundcloud.com page; a `file://` URL for local-library tracks.
    #[serde(rename = "permalinkURL", default, skip_serializing_if = "Option::is_none")]
    pub permalink_url: Option<String>,
    #[serde(rename = "playCount", default, skip_serializing_if = "Option::is_none")]
    pub play_count: Option<i64>,
    #[serde(rename = "likesCount", default, skip_serializing_if = "Option::is_none")]
    pub likes_count: Option<i64>,
    #[serde(rename = "repostsCount", default, skip_serializing_if = "Option::is_none")]
    pub reposts_count: Option<i64>,
    #[serde(rename = "commentCount", default, skip_serializing_if = "Option::is_none")]
    pub comment_count: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    /// Swift `Date` encoding: seconds since 2001-01-01 (see `created_at_unix`).
    #[serde(rename = "createdAt", default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<f64>,
    #[serde(rename = "isStreamable", default = "yes")]
    pub is_streamable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
    #[serde(default)]
    pub transcodings: Vec<CachedTranscoding>,
    #[serde(rename = "descriptionText", default, skip_serializing_if = "Option::is_none")]
    pub description_text: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Always written as `""` (Swift's encoder writes the empty `Data`); ignored on read.
    #[serde(rename = "rawJSON", default)]
    pub raw_json: String,
}

impl CachedTrack {
    pub fn new(id: i64, title: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            user: None,
            user_id: None,
            duration_ms: 0,
            artwork_url: None,
            waveform_url: None,
            permalink_url: None,
            play_count: None,
            likes_count: None,
            reposts_count: None,
            comment_count: None,
            genre: None,
            created_at: None,
            is_streamable: true,
            policy: None,
            transcodings: Vec::new(),
            description_text: None,
            tags: Vec::new(),
            raw_json: String::new(),
        }
    }

    /// `CacheStore.decodeTrack`: mirror JSON, else api-v2.
    pub fn decode(json: &[u8]) -> Option<Self> {
        serde_json::from_slice(json).ok().or_else(|| Self::from_api_v2(&serde_json::from_slice(json).ok()?))
    }

    /// The bytes CoreKit's `upsertTracks` would store.
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// `TrackDTO.decode`: nil without an id and title (playlist stubs).
    pub fn from_api_v2(j: &Value) -> Option<Self> {
        let id = int_coerced(&j["id"])?;
        let title = j["title"].as_str()?.to_string();
        let user = CachedUser::from_api_v2(&j["user"]);
        let date = j["display_date"].as_str().or_else(|| j["created_at"].as_str()).and_then(swift::parse_iso8601);
        Some(Self {
            user_id: int_coerced(&j["user_id"]).or(user.as_ref().map(|u| u.id)),
            user,
            duration_ms: int_coerced(&j["full_duration"]).or_else(|| int_coerced(&j["duration"])).unwrap_or(0),
            artwork_url: url(&j["artwork_url"]),
            waveform_url: url(&j["waveform_url"]),
            permalink_url: url(&j["permalink_url"]),
            play_count: int_coerced(&j["playback_count"]),
            likes_count: int_coerced(&j["likes_count"]),
            reposts_count: int_coerced(&j["reposts_count"]),
            comment_count: int_coerced(&j["comment_count"]),
            genre: non_empty(&j["genre"]),
            created_at: date.map(swift::reference_from_unix),
            is_streamable: j["streamable"].as_bool().unwrap_or(true),
            policy: j["policy"].as_str().map(str::to_string),
            transcodings: j["media"]["transcodings"]
                .as_array()
                .map(|a| a.iter().filter_map(transcoding_from_api_v2).collect())
                .unwrap_or_default(),
            description_text: non_empty(&j["description"]),
            tags: parse_tag_list(j["tag_list"].as_str().unwrap_or("")),
            ..Self::new(id, title)
        })
    }

    pub fn created_at_unix(&self) -> Option<f64> {
        self.created_at.map(swift::unix_from_reference)
    }

    pub fn artist_name(&self) -> &str {
        self.user.as_ref().map_or("Unknown artist", |u| u.username.as_str())
    }

    /// Go+ preview (30 s).
    pub fn is_snippet(&self) -> bool {
        self.policy.as_deref() == Some("SNIPPET")
    }

    pub fn is_blocked(&self) -> bool {
        self.policy.as_deref() == Some("BLOCK")
    }

    /// The `playable` column.
    pub fn is_playable(&self) -> bool {
        self.is_streamable && !self.is_blocked()
    }

    /// Track artwork, else the uploader's avatar (`displayArtworkURL`).
    pub fn display_artwork_url(&self) -> Option<&str> {
        self.artwork_url.as_deref().or_else(|| self.user.as_ref().and_then(|u| u.avatar_url.as_deref()))
    }

    /// The engine's playback model. The cache keeps only the full length, so the stream
    /// length is the 30 s preview for snippets and the full length otherwise.
    pub fn to_model(&self) -> model::Track {
        model::Track {
            id: self.id,
            title: self.title.clone(),
            artist: self.user.as_ref().map(|u| u.username.clone()),
            duration_ms: self.duration_ms,
            stream_duration_ms: if self.is_snippet() { self.duration_ms.min(30_000) } else { self.duration_ms },
            policy: self.policy.clone(),
            streamable: self.is_streamable,
            transcodings: self
                .transcodings
                .iter()
                .map(|t| model::Transcoding {
                    url: t.url.clone(),
                    kind: match t.kind {
                        TranscodingKind::Hls => model::ProtocolKind::Hls,
                        TranscodingKind::Progressive => model::ProtocolKind::Progressive,
                    },
                    mime_type: t.mime_type.clone(),
                    quality: t.quality.clone(),
                    preset: t.preset.clone(),
                    encryption: t.encryption.clone(),
                })
                .collect(),
        }
    }
}

/// `Playlist` as CoreKit caches it (`upsertPlaylists` stores it with `tracks: []`; the
/// ordered ids live in `playlist_tracks`). Deserializing applies the Swift defaults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "PlaylistIn")]
pub struct CachedPlaylist {
    pub id: i64,
    pub urn: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<CachedUser>,
    #[serde(rename = "trackCount")]
    pub track_count: i64,
    #[serde(rename = "likesCount", skip_serializing_if = "Option::is_none")]
    pub likes_count: Option<i64>,
    #[serde(rename = "artworkURL", skip_serializing_if = "Option::is_none")]
    pub artwork_url: Option<String>,
    #[serde(rename = "permalinkURL", skip_serializing_if = "Option::is_none")]
    pub permalink_url: Option<String>,
    #[serde(rename = "isAlbum")]
    pub is_album: bool,
    #[serde(rename = "isLocal")]
    pub is_local: bool,
    pub tracks: Vec<CachedTrack>,
    #[serde(rename = "trackIDs")]
    pub track_ids: Vec<i64>,
    #[serde(rename = "descriptionText", skip_serializing_if = "Option::is_none")]
    pub description_text: Option<String>,
    #[serde(rename = "isPublic")]
    pub is_public: bool,
    /// Seconds since 2001-01-01.
    #[serde(rename = "createdAt", skip_serializing_if = "Option::is_none")]
    pub created_at: Option<f64>,
    #[serde(rename = "rawJSON")]
    pub raw_json: String,
}

#[derive(Deserialize)]
struct PlaylistIn {
    id: i64,
    #[serde(default)]
    urn: Option<String>,
    title: String,
    #[serde(default)]
    owner: Option<CachedUser>,
    #[serde(rename = "trackCount", default)]
    track_count: Option<i64>,
    #[serde(rename = "likesCount", default)]
    likes_count: Option<i64>,
    #[serde(rename = "artworkURL", default)]
    artwork_url: Option<String>,
    #[serde(rename = "permalinkURL", default)]
    permalink_url: Option<String>,
    #[serde(rename = "isAlbum", default)]
    is_album: Option<bool>,
    #[serde(rename = "isLocal", default)]
    is_local: Option<bool>,
    #[serde(default)]
    tracks: Option<Vec<CachedTrack>>,
    #[serde(rename = "trackIDs", default)]
    track_ids: Option<Vec<i64>>,
    #[serde(rename = "descriptionText", default)]
    description_text: Option<String>,
    #[serde(rename = "isPublic", default)]
    is_public: Option<bool>,
    #[serde(rename = "createdAt", default)]
    created_at: Option<f64>,
}

impl From<PlaylistIn> for CachedPlaylist {
    fn from(p: PlaylistIn) -> Self {
        let tracks = p.tracks.unwrap_or_default();
        Self {
            urn: p.urn.unwrap_or_else(|| format!("soundcloud:playlists:{}", p.id)),
            track_count: p.track_count.unwrap_or(tracks.len() as i64),
            track_ids: p.track_ids.unwrap_or_else(|| tracks.iter().map(|t| t.id).collect()),
            id: p.id,
            title: p.title,
            owner: p.owner,
            likes_count: p.likes_count,
            artwork_url: p.artwork_url,
            permalink_url: p.permalink_url,
            is_album: p.is_album.unwrap_or(false),
            is_local: p.is_local.unwrap_or(false),
            tracks,
            description_text: p.description_text,
            is_public: p.is_public.unwrap_or(true),
            created_at: p.created_at,
            raw_json: String::new(),
        }
    }
}

impl CachedPlaylist {
    pub fn new(id: i64, title: impl Into<String>) -> Self {
        Self {
            id,
            urn: format!("soundcloud:playlists:{id}"),
            title: title.into(),
            owner: None,
            track_count: 0,
            likes_count: None,
            artwork_url: None,
            permalink_url: None,
            is_album: false,
            is_local: false,
            tracks: Vec::new(),
            track_ids: Vec::new(),
            description_text: None,
            is_public: true,
            created_at: None,
            raw_json: String::new(),
        }
    }

    /// Mirror JSON, else api-v2 (`PlaylistDTO.decode`).
    pub fn decode(json: &[u8]) -> Option<Self> {
        serde_json::from_slice(json).ok().or_else(|| Self::from_api_v2(&serde_json::from_slice(json).ok()?))
    }

    /// `PlaylistDTO.decode`: regular (numeric id) and system playlists (string urn,
    /// id = `stableHash64(urn)`).
    pub fn from_api_v2(j: &Value) -> Option<Self> {
        let title = j["title"].as_str()?.to_string();
        let (id, urn) = if j["kind"].as_str() == Some("system-playlist") {
            let u = j["urn"].as_str().or_else(|| j["id"].as_str())?.to_string();
            (system_playlist_id(&u), u)
        } else {
            let id = int_coerced(&j["id"])?;
            (id, j["urn"].as_str().map_or_else(|| format!("soundcloud:playlists:{id}"), str::to_string))
        };
        let embedded = j["tracks"].as_array().map(Vec::as_slice).unwrap_or_default();
        let ids: Vec<i64> = embedded.iter().filter_map(|t| int_coerced(&t["id"])).collect();
        let is_album = j["is_album"].as_bool().unwrap_or_else(|| {
            j["set_type"].as_str().is_some_and(|s| ["album", "ep", "single", "compilation"].contains(&s))
        });
        let date = j["display_date"].as_str().or_else(|| j["created_at"].as_str()).and_then(swift::parse_iso8601);
        Some(Self {
            owner: CachedUser::from_api_v2(&j["user"]),
            track_count: int_coerced(&j["track_count"]).unwrap_or(ids.len() as i64),
            likes_count: int_coerced(&j["likes_count"]),
            artwork_url: url(&j["artwork_url"]).or_else(|| url(&j["calculated_artwork_url"])),
            permalink_url: url(&j["permalink_url"]),
            is_album,
            tracks: embedded.iter().filter_map(CachedTrack::from_api_v2).collect(),
            track_ids: ids,
            description_text: non_empty(&j["short_description"]).or_else(|| {
                // Swift: `short_description ?? description`, then empty → nil.
                if j["short_description"].is_string() {
                    None
                } else {
                    non_empty(&j["description"])
                }
            }),
            is_public: j["sharing"]
                .as_str()
                .map(|s| s == "public")
                .or_else(|| j["public"].as_bool())
                .or_else(|| j["is_public"].as_bool())
                .unwrap_or(true),
            created_at: date.map(swift::reference_from_unix),
            urn,
            ..Self::new(id, title)
        })
    }

    pub fn is_system(&self) -> bool {
        is_system_playlist(&self.urn)
    }

    /// The bytes CoreKit's `upsertPlaylists` would store (without the track objects).
    pub fn encode_slim(&self) -> Vec<u8> {
        let slim = Self { tracks: Vec::new(), ..self.clone() };
        serde_json::to_vec(&slim).unwrap_or_default()
    }
}

fn transcoding_from_api_v2(j: &Value) -> Option<CachedTranscoding> {
    let url = url(&j["url"])?;
    let proto = j["format"]["protocol"].as_str().unwrap_or("hls");
    Some(CachedTranscoding {
        url,
        kind: if proto == "progressive" { TranscodingKind::Progressive } else { TranscodingKind::Hls },
        mime_type: j["format"]["mime_type"].as_str().unwrap_or("audio/mp4").to_string(),
        quality: j["quality"].as_str().map(str::to_string),
        preset: j["preset"].as_str().map(str::to_string),
        encryption: proto.contains("encrypted").then(|| proto.to_string()),
    })
}

/// `JSONValue.url`: a string `URL(string:)` accepts (empty strings don't parse).
fn url(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty() && !s.contains(' ')).map(str::to_string)
}

fn non_empty(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}
