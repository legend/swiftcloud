//! The cache behind the engine's storage seams: [`SyncStore`] (catalog, library sync
//! and edits, official-API tokens) and [`OfflineStore`] (the download index). With
//! these the network layer and the download manager write the same rows, through the
//! same statements, as the Mac app — `MemoryStore` / `MemoryOfflineStore` stay for
//! tests and one-off CLI runs.
//!
//! The network layer speaks the api-v2 DTOs (`dto::TrackInfo`, `User`, `Playlist`);
//! the database holds CoreKit's Codable models (`CachedTrack`, …). The conversions
//! below map field for field: what an api-v2 object decodes to through either path is
//! the same row. Two things don't survive the trip: `TrackInfo::raw` (the cache never
//! kept api-v2 JSON; it reads back as `Null`) and sub-second upload times (Swift's
//! `ISO8601DateFormatter` writes whole seconds too).
//!
//! Both traits are infallible (`try?` in Swift): a failed statement is logged with
//! SQLite's message (never a bound value) and the caller sees an empty result.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::Value;

use super::rows::{CachedPlaylist, CachedTrack, CachedTranscoding, CachedUser, TranscodingKind};
use super::{swift, CacheResult, CacheStore};
use crate::download_folders;
use crate::dto::{Playlist, TrackInfo, User};
use crate::model::{ProtocolKind, Transcoding};
use crate::offline::OfflineHooks;
use crate::offline_store::{OfflineRecord, OfflineState, OfflineStore};
use crate::sync::AccountProvider;
use crate::sync_store::{PlaylistDrop, SyncStore, UnavailableReason, UnavailableRecord};

// ---------------------------------------------------------------- conversions

impl CachedUser {
    pub fn from_dto(u: &User) -> Self {
        Self {
            full_name: u.full_name.clone(),
            avatar_url: u.avatar_url.clone(),
            permalink_url: u.permalink_url.clone(),
            followers_count: u.followers_count,
            followings_count: u.followings_count,
            track_count: u.track_count,
            playlist_count: u.playlist_count,
            likes_count: u.likes_count,
            verified: u.verified,
            city: u.city.clone(),
            country: u.country.clone(),
            description_text: u.description.clone(),
            banner_url: u.banner_url.clone(),
            ..Self::new(u.id, u.username.clone())
        }
    }

    pub fn to_dto(&self) -> User {
        User {
            id: self.id,
            username: self.username.clone(),
            full_name: self.full_name.clone(),
            avatar_url: self.avatar_url.clone(),
            permalink_url: self.permalink_url.clone(),
            followers_count: self.followers_count,
            followings_count: self.followings_count,
            track_count: self.track_count,
            playlist_count: self.playlist_count,
            likes_count: self.likes_count,
            verified: self.verified,
            city: self.city.clone(),
            country: self.country.clone(),
            description: self.description_text.clone(),
            banner_url: self.banner_url.clone(),
        }
    }
}

/// An api-v2 date (`display_date` / `created_at` text) as Swift's `Date` encoding.
fn reference_date(iso: Option<&str>) -> Option<f64> {
    iso.and_then(swift::parse_iso8601).map(swift::reference_from_unix)
}

/// A reference date back as the ISO text the DTOs carry (whole seconds, UTC).
fn iso_date(reference: Option<f64>) -> Option<String> {
    reference.map(|r| swift::iso8601(swift::unix_from_reference(r).floor() as i64))
}

impl CachedTranscoding {
    pub fn from_model(t: &Transcoding) -> Self {
        Self {
            url: t.url.clone(),
            kind: match t.kind {
                ProtocolKind::Hls => TranscodingKind::Hls,
                ProtocolKind::Progressive => TranscodingKind::Progressive,
            },
            mime_type: t.mime_type.clone(),
            quality: t.quality.clone(),
            preset: t.preset.clone(),
            encryption: t.encryption.clone(),
        }
    }
}

impl CachedTrack {
    /// What CoreKit's `upsertTracks` stores for this api-v2 track.
    pub fn from_info(t: &TrackInfo) -> Self {
        Self {
            user: t.user.as_ref().map(CachedUser::from_dto),
            user_id: t.user_id,
            duration_ms: t.track.duration_ms,
            artwork_url: t.artwork_url.clone(),
            waveform_url: t.waveform_url.clone(),
            permalink_url: t.permalink_url.clone(),
            play_count: t.play_count,
            likes_count: t.likes_count,
            reposts_count: t.reposts_count,
            comment_count: t.comment_count,
            genre: t.genre.clone(),
            created_at: reference_date(t.created_at.as_deref()),
            is_streamable: t.track.streamable,
            policy: t.track.policy.clone(),
            transcodings: t.track.transcodings.iter().map(CachedTranscoding::from_model).collect(),
            description_text: t.description.clone(),
            tags: t.tags.clone(),
            ..Self::new(t.id(), t.track.title.clone())
        }
    }

    /// A cached track wherever the network layer expects one from api-v2.
    pub fn to_info(&self) -> TrackInfo {
        TrackInfo {
            track: self.to_model(),
            user: self.user.as_ref().map(CachedUser::to_dto),
            user_id: self.user_id,
            artwork_url: self.artwork_url.clone(),
            waveform_url: self.waveform_url.clone(),
            permalink_url: self.permalink_url.clone(),
            play_count: self.play_count,
            likes_count: self.likes_count,
            reposts_count: self.reposts_count,
            comment_count: self.comment_count,
            genre: self.genre.clone(),
            created_at: iso_date(self.created_at),
            description: self.description_text.clone(),
            tags: self.tags.clone(),
            raw: Value::Null,
        }
    }

    /// A playback model saved before a download (the download manager only has these):
    /// its fields over what the cache already knows of the track, so a download never
    /// strips the artwork or counts a fuller copy has.
    pub fn merged_with_model(existing: Option<CachedTrack>, t: &crate::model::Track) -> Self {
        let mut c = existing.unwrap_or_else(|| Self::new(t.id, t.title.clone()));
        c.title = t.title.clone();
        if c.user.is_none() {
            c.user = t.artist.as_ref().map(|a| CachedUser::new(0, a.clone()));
        }
        c.duration_ms = t.duration_ms;
        c.policy = t.policy.clone();
        c.is_streamable = t.streamable;
        if !t.transcodings.is_empty() {
            c.transcodings = t.transcodings.iter().map(CachedTranscoding::from_model).collect();
        }
        c
    }
}

impl CachedPlaylist {
    pub fn from_dto(p: &Playlist) -> Self {
        Self {
            urn: p.urn.clone(),
            owner: p.owner.as_ref().map(CachedUser::from_dto),
            track_count: p.track_count,
            likes_count: p.likes_count,
            artwork_url: p.artwork_url.clone(),
            permalink_url: p.permalink_url.clone(),
            is_album: p.is_album,
            tracks: p.tracks.iter().map(CachedTrack::from_info).collect(),
            track_ids: p.track_ids.clone(),
            description_text: p.description.clone(),
            is_public: p.is_public,
            created_at: reference_date(p.created_at.as_deref()),
            ..Self::new(p.id, p.title.clone())
        }
    }

    pub fn to_dto(&self) -> Playlist {
        Playlist {
            id: self.id,
            urn: self.urn.clone(),
            title: self.title.clone(),
            owner: self.owner.as_ref().map(CachedUser::to_dto),
            track_count: self.track_count,
            likes_count: self.likes_count,
            artwork_url: self.artwork_url.clone(),
            permalink_url: self.permalink_url.clone(),
            is_album: self.is_album,
            tracks: self.tracks.iter().map(CachedTrack::to_info).collect(),
            track_ids: self.track_ids.clone(),
            description: self.description_text.clone(),
            is_public: self.is_public,
            created_at: iso_date(self.created_at),
        }
    }
}

// ---------------------------------------------------------------- SyncStore

/// The value, or the type's empty value after logging the failure.
fn logged<T: Default>(op: &str, r: CacheResult<T>) -> T {
    r.unwrap_or_else(|e| {
        eprintln!("[cache] {op}: {e}");
        T::default()
    })
}

impl SyncStore for CacheStore {
    fn upsert_tracks(&self, tracks: &[TrackInfo]) {
        let rows: Vec<CachedTrack> = tracks.iter().map(CachedTrack::from_info).collect();
        logged("upsert tracks", CacheStore::upsert_tracks(self, &rows));
    }

    fn track(&self, id: i64) -> Option<TrackInfo> {
        logged("track", CacheStore::track(self, id)).map(|t| t.to_info())
    }

    fn track_fetched_at(&self, id: i64) -> Option<i64> {
        logged("track fetched_at", CacheStore::track_fetched_at(self, id))
    }

    fn cached_track_ids(&self, ids: &[i64]) -> HashSet<i64> {
        logged("cached track ids", CacheStore::cached_track_ids(self, ids))
    }

    fn tracks(&self, ids: &[i64]) -> Vec<TrackInfo> {
        logged("tracks", CacheStore::tracks(self, ids)).iter().map(CachedTrack::to_info).collect()
    }

    fn upsert_users(&self, users: &[User]) {
        let rows: Vec<CachedUser> = users.iter().map(CachedUser::from_dto).collect();
        logged("upsert users", CacheStore::upsert_users(self, &rows));
    }

    fn replace_user(&self, user: &User) {
        logged("replace user", CacheStore::replace_users(self, &[CachedUser::from_dto(user)]));
    }

    fn user(&self, id: i64) -> Option<User> {
        logged("user", CacheStore::user(self, id)).map(|u| u.to_dto())
    }

    fn user_fetched_at(&self, id: i64) -> Option<i64> {
        logged("user fetched_at", CacheStore::user_fetched_at(self, id))
    }

    fn upsert_playlists(&self, playlists: &[Playlist]) {
        let rows: Vec<CachedPlaylist> = playlists.iter().map(CachedPlaylist::from_dto).collect();
        logged("upsert playlists", CacheStore::upsert_playlists(self, &rows));
    }

    fn playlist(&self, id: i64) -> Option<Playlist> {
        logged("playlist", CacheStore::playlist(self, id)).map(|p| p.to_dto())
    }

    fn playlist_fetched_at(&self, id: i64) -> Option<i64> {
        logged("playlist fetched_at", CacheStore::playlist_fetched_at(self, id))
    }

    fn delete_playlist(&self, id: i64) {
        logged("delete playlist", CacheStore::delete_playlist(self, id));
    }

    fn pending_playlist_drops(&self) -> Vec<PlaylistDrop> {
        logged("playlist drops", CacheStore::pending_playlist_drops(self))
    }

    fn clear_playlist_drop(&self, playlist_id: i64, track_id: i64) {
        logged("clear playlist drop", CacheStore::clear_playlist_drop(self, playlist_id, track_id));
    }

    /// kv values are BLOBs; the network layer's are UTF-8 text (JSON, numbers, tokens).
    fn value(&self, key: &str) -> Option<String> {
        logged("value", CacheStore::value(self, key)).and_then(|v| String::from_utf8(v.into_bytes()).ok())
    }

    fn set_value(&self, key: &str, value: &str) {
        logged("set value", CacheStore::set_value(self, key, value.as_bytes()));
    }

    fn delete_value(&self, key: &str) {
        logged("delete value", CacheStore::delete_value(self, key));
    }

    fn like_order(&self) -> Vec<i64> {
        logged("like order", CacheStore::like_order(self))
    }

    fn set_like_order(&self, ids: &[i64]) {
        logged("set like order", CacheStore::set_like_order(self, ids));
    }

    fn remove_like(&self, track_id: i64) {
        logged("remove like", CacheStore::remove_like(self, track_id));
    }

    fn note_unavailable(
        &self,
        account: i64,
        ids: &[i64],
        source: &str,
        source_title: Option<&str>,
        reason: UnavailableReason,
    ) {
        logged("note unavailable", CacheStore::note_unavailable(self, account, ids, source, source_title, reason));
    }

    fn keep_unavailable_likes(&self, account: i64, only: &HashSet<i64>) {
        logged("keep unavailable likes", CacheStore::keep_unavailable_likes(self, account, only));
    }

    fn unavailable_ids(&self, account: i64, source: &str, reason: Option<UnavailableReason>) -> HashSet<i64> {
        logged("unavailable ids", CacheStore::unavailable_ids(self, account, source, reason))
    }

    fn unavailable(&self, account: i64) -> Vec<UnavailableRecord> {
        logged("unavailable", self.unavailable_records(account))
    }

    fn delete_unavailable(&self, account: i64, track_id: i64, source: &str) {
        logged("delete unavailable", CacheStore::delete_unavailable(self, account, track_id, source));
    }

    fn record_play(&self, track_id: i64, context: &str, at_ms: i64) {
        logged("record play", CacheStore::record_play(self, track_id, context, at_ms));
    }

    fn recent_plays(&self, limit: usize) -> Vec<(i64, i64, String)> {
        logged("recent plays", CacheStore::recent_plays(self, limit))
            .into_iter()
            .map(|p| (p.played_at_ms, p.track_id, p.context))
            .collect()
    }
}

// ---------------------------------------------------------------- OfflineStore

impl CacheStore {
    /// The download manager's host side, answered from this cache the way `AppCore`
    /// wires `OfflineManager` (`wireDownloads`):
    ///
    /// - track details for restored downloads and folder names: the cached track;
    /// - a queued track is saved first (`download` → `upsertTracks`), merged over the
    ///   cached copy so it keeps its artwork and counts;
    /// - protected ids: every unavailable track of the signed-in account (taken down:
    ///   the download is the only copy left);
    /// - browsable folders: Liked Tracks in likes order, then each own and liked
    ///   playlist with tracks (`Playlists/<name>`, a repeated name gets ` (<id>)`).
    pub fn offline_hooks(self: &Arc<Self>, account: AccountProvider) -> OfflineHooks {
        let lookup = {
            let store = self.clone();
            Arc::new(move |id: i64| logged("track", CacheStore::track(&store, id)).map(|t| t.to_model()))
        };
        let save = {
            let store = self.clone();
            Arc::new(move |t: &crate::model::Track| {
                let existing = logged("track", CacheStore::track(&store, t.id));
                let row = CachedTrack::merged_with_model(existing, t);
                logged("save track", CacheStore::upsert_tracks(&store, &[row]));
            })
        };
        let protected = {
            let (store, account) = (self.clone(), account.clone());
            Arc::new(move || match account() {
                Some(a) => {
                    logged("unavailable", store.unavailable_records(a)).into_iter().map(|r| r.track_id).collect()
                }
                None => HashSet::new(),
            })
        };
        let folders = {
            let store = self.clone();
            Arc::new(move || {
                let mut out = vec![(download_folders::LIKES.to_string(), logged("like order", store.like_order()))];
                let Some(a) = account() else { return out };
                let ids =
                    [logged("own playlists", store.own_playlist_ids(a)), logged("liked", store.liked_playlist_ids(a))];
                let mut used = HashSet::new();
                for id in ids.concat() {
                    let Some(p) = logged("playlist", CacheStore::playlist(&store, id)) else { continue };
                    if p.track_ids.is_empty() {
                        continue;
                    }
                    let mut name = download_folders::sanitize(&p.title);
                    if used.contains(&name.to_lowercase()) {
                        name = format!("{name} ({})", p.id);
                    }
                    used.insert(name.to_lowercase());
                    out.push((format!("{}/{name}", download_folders::PLAYLISTS), p.track_ids));
                }
                out
            })
        };
        OfflineHooks {
            track_lookup: Some(lookup),
            save_track: Some(save),
            protected_ids: Some(protected),
            folder_sources: Some(folders),
        }
    }
}

impl OfflineStore for CacheStore {
    fn all(&self) -> Vec<OfflineRecord> {
        logged("offline rows", self.offline_rows())
            .into_iter()
            .map(|r| OfflineRecord {
                track_id: r.track_id,
                bytes: r.bytes,
                state: r.state,
                progress: r.progress,
                added_at: r.added_at,
                message: r.message,
            })
            .collect()
    }

    fn insert(&self, record: &OfflineRecord) {
        logged("insert offline row", self.put_offline(record));
    }

    fn update(&self, track_id: i64, state: OfflineState, progress: f64, bytes: i64, message: Option<&str>) {
        logged("update offline row", self.set_offline_state(track_id, state, progress, bytes, message));
    }

    fn delete(&self, track_id: i64) {
        logged("delete offline row", self.remove_offline(track_id));
    }
}
