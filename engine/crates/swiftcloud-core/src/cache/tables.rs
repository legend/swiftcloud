//! CacheStore's operations, one method per Swift method and with the same SQL, so both
//! apps leave identical rows behind. Reads are as tolerant as Swift's (rows of the
//! wrong type are skipped, undecodable JSON drops the row); times are Unix seconds
//! except `history.played_at` (milliseconds) and `like_index.liked_at` (ISO 8601 text).

use std::collections::{HashMap, HashSet};

use rusqlite::types::ValueRef;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row};

use super::rows::{CachedPlaylist, CachedTrack, CachedUser};
use super::{now_unix, swift, CacheResult, CacheStore, KvValue, TTL_SECS};
pub use crate::offline_store::{OfflineRecord, OfflineState};
pub use crate::sync_store::{PlaylistDrop, UnavailableReason, UnavailableRecord};
use crate::unavailable::MainRef;

/// `CacheStore.chunks(_, of: 500)`: one `IN (…)` query per 500 ids.
const CHUNK: usize = 500;

fn int(v: ValueRef<'_>) -> Option<i64> {
    match v {
        ValueRef::Integer(i) => Some(i),
        _ => None,
    }
}

fn text(v: ValueRef<'_>) -> Option<String> {
    match v {
        ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
        _ => None,
    }
}

/// JSON columns are BLOBs; TEXT is accepted too (hand-made databases).
fn json_bytes(v: ValueRef<'_>) -> Option<&[u8]> {
    match v {
        ValueRef::Blob(b) | ValueRef::Text(b) => Some(b),
        _ => None,
    }
}

fn col<'a>(r: &'a Row<'_>, i: usize) -> rusqlite::Result<ValueRef<'a>> {
    r.get_ref(i)
}

/// The distinct playlists the entries came from: (id, title stored with the notice).
fn playlist_sources(records: &[UnavailableRecord]) -> Vec<(i64, String)> {
    let mut seen = HashSet::new();
    records
        .iter()
        .filter_map(|r| {
            let id: i64 = r.source.strip_prefix("playlist:")?.parse().ok()?;
            seen.insert(id).then(|| (id, r.source_title.clone().unwrap_or_default()))
        })
        .collect()
}

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(",")
}

/// A history entry (`recentPlays`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Play {
    pub track_id: i64,
    /// Unix milliseconds (the primary key: ms keeps consecutive plays apart).
    pub played_at_ms: i64,
    pub context: String,
}

/// Where an unavailable track was found (`source` column: `likes` or `playlist:<id>`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum UnavailableSource {
    Likes,
    Playlist { id: i64, title: String },
}

impl UnavailableSource {
    /// The `source` column value (`sourceKey`).
    pub fn key(&self) -> String {
        match self {
            Self::Likes => "likes".to_string(),
            Self::Playlist { id, .. } => format!("playlist:{id}"),
        }
    }
}

/// A liked or playlisted track SoundCloud no longer serves.
#[derive(Clone, Debug, PartialEq)]
pub struct UnavailableTrack {
    pub track_id: i64,
    pub source: UnavailableSource,
    pub reason: UnavailableReason,
    /// When it was first noticed gone (Unix seconds; kept across re-checks).
    pub first_seen: i64,
    /// When it was noticed back on SoundCloud.
    pub restored_at: Option<i64>,
    /// Cached details from before it disappeared (None when never cached).
    pub track: Option<CachedTrack>,
}

/// An `offline_tracks` row. `path` is always empty in rows CoreKit writes (files live
/// at `<downloads>/Files/<track id>/audio.*`).
#[derive(Clone, Debug, PartialEq)]
pub struct OfflineRow {
    pub track_id: i64,
    pub path: String,
    pub bytes: i64,
    pub state: OfflineState,
    pub progress: f64,
    pub added_at: i64,
    pub message: Option<String>,
}

/// A `local_tracks` row (`LocalTrack`; `id` is CoreKit's hash of the path).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalTrackRow {
    pub id: String,
    pub path: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: i64,
    pub artwork_path: Option<String>,
    pub added_at: i64,
}

impl CacheStore {
    // ------------------------------------------------------------------ tracks

    pub fn upsert_tracks(&self, tracks: &[CachedTrack]) -> CacheResult<()> {
        self.upsert_tracks_at(tracks, now_unix())
    }

    /// `upsertTracks` with an explicit `fetched_at`.
    pub fn upsert_tracks_at(&self, tracks: &[CachedTrack], now: i64) -> CacheResult<()> {
        if tracks.is_empty() {
            return Ok(());
        }
        self.transaction(|c| insert_tracks(c, tracks, now))
    }

    pub fn track(&self, id: i64) -> CacheResult<Option<CachedTrack>> {
        Ok(self.tracks(&[id])?.into_iter().next())
    }

    /// Bulk read in input order; ids not cached (or undecodable) are skipped.
    pub fn tracks(&self, ids: &[i64]) -> CacheResult<Vec<CachedTrack>> {
        self.with_conn(|c| read_tracks(c, ids))
    }

    /// Which of `ids` are cached (no JSON decode).
    pub fn cached_track_ids(&self, ids: &[i64]) -> CacheResult<HashSet<i64>> {
        self.with_conn(|c| {
            let mut out = HashSet::new();
            for chunk in ids.chunks(CHUNK) {
                let sql = format!("SELECT id FROM tracks WHERE id IN ({})", placeholders(chunk.len()));
                let mut stmt = c.prepare(&sql)?;
                let mut rows = stmt.query(params_from_iter(chunk))?;
                while let Some(r) = rows.next()? {
                    out.extend(int(col(r, 0)?));
                }
            }
            Ok(out)
        })
    }

    pub fn track_fetched_at(&self, id: i64) -> CacheResult<Option<i64>> {
        self.fetched_at("tracks", id)
    }

    /// The row exists and is younger than `ttl_secs` (`trackIsFresh`).
    pub fn track_is_fresh(&self, id: i64, ttl_secs: Option<i64>) -> CacheResult<bool> {
        Ok(self.track_fetched_at(id)?.is_some_and(|ts| now_unix() - ts < ttl_secs.unwrap_or(TTL_SECS)))
    }

    fn fetched_at(&self, table: &str, id: i64) -> CacheResult<Option<i64>> {
        self.with_conn(|c| {
            let v = c
                .query_row(&format!("SELECT fetched_at FROM {table} WHERE id = ?"), [id], |r| Ok(int(col(r, 0)?)))
                .optional()?;
            Ok(v.flatten())
        })
    }

    // ------------------------------------------------------------------- users

    /// Users seen embedded in other objects: what a copy leaves out (banner, bio, counts)
    /// stays as the row had it. [`Self::replace_users`] is for a user fetched in full.
    pub fn upsert_users(&self, users: &[CachedUser]) -> CacheResult<()> {
        self.write_users(users, true)
    }

    /// Users fetched in full (a profile): the row is exactly this copy.
    pub fn replace_users(&self, users: &[CachedUser]) -> CacheResult<()> {
        self.write_users(users, false)
    }

    fn write_users(&self, users: &[CachedUser], keep_missing: bool) -> CacheResult<()> {
        if users.is_empty() {
            return Ok(());
        }
        let now = now_unix();
        self.transaction(|c| {
            let mut stmt = c.prepare(
                "INSERT OR REPLACE INTO users (id, json, username, avatar_url, fetched_at) VALUES (?,?,?,?,?)",
            )?;
            for u in users {
                let old = if keep_missing { read_user(c, u.id)? } else { None };
                let u = &match old {
                    Some(old) => u.clone().filled_from(&old),
                    None => u.clone(),
                };
                let json = serde_json::to_vec(u).unwrap_or_default();
                stmt.execute(params![u.id, json, u.username, u.avatar_url, now])?;
            }
            Ok(())
        })
    }

    pub fn user(&self, id: i64) -> CacheResult<Option<CachedUser>> {
        self.with_conn(|c| read_user(c, id))
    }

    pub fn user_fetched_at(&self, id: i64) -> CacheResult<Option<i64>> {
        self.fetched_at("users", id)
    }

    // --------------------------------------------------------------- playlists

    /// `upsertPlaylists`: the row (without track objects) plus the full ordered id
    /// list; ids that left a playlist are remembered in `playlist_drops`. The embedded
    /// tracks go to `tracks` afterwards.
    pub fn upsert_playlists(&self, playlists: &[CachedPlaylist]) -> CacheResult<()> {
        if playlists.is_empty() {
            return Ok(());
        }
        let now = now_unix();
        self.transaction(|c| {
            for p in playlists {
                c.execute(
                    "INSERT OR REPLACE INTO playlists (id, json, title, owner_id, track_count, fetched_at) \
                     VALUES (?,?,?,?,?,?)",
                    params![p.id, p.encode_slim(), p.title, p.owner.as_ref().map(|o| o.id), p.track_count, now],
                )?;
                if p.track_ids.is_empty() && p.track_count != 0 {
                    continue;
                }
                let previous = playlist_track_ids(c, p.id)?;
                if !previous.is_empty() {
                    note_playlist_drops(c, p, &previous, now)?;
                }
                c.execute("DELETE FROM playlist_tracks WHERE playlist_id = ?", [p.id])?;
                let mut stmt = c.prepare(
                    "INSERT OR REPLACE INTO playlist_tracks (playlist_id, position, track_id) VALUES (?,?,?)",
                )?;
                for (i, tid) in p.track_ids.iter().enumerate() {
                    stmt.execute(params![p.id, i as i64, tid])?;
                }
            }
            Ok(())
        })?;
        let tracks: Vec<CachedTrack> = playlists.iter().flat_map(|p| p.tracks.iter().cloned()).collect();
        self.upsert_tracks_at(&tracks, now)
    }

    /// Cached playlist with its ids from the index (else the row's own) and whatever
    /// of its tracks are cached.
    pub fn playlist(&self, id: i64) -> CacheResult<Option<CachedPlaylist>> {
        self.with_conn(|c| {
            let base = c
                .query_row("SELECT json FROM playlists WHERE id = ?", [id], |r| {
                    Ok(json_bytes(col(r, 0)?).and_then(CachedPlaylist::decode))
                })
                .optional()?
                .flatten();
            let Some(mut p) = base else { return Ok(None) };
            let indexed = playlist_track_ids(c, id)?;
            if !indexed.is_empty() {
                p.track_ids = indexed;
            }
            p.tracks = read_tracks(c, &p.track_ids)?;
            Ok(Some(p))
        })
    }

    pub fn playlist_track_ids(&self, id: i64) -> CacheResult<Vec<i64>> {
        self.with_conn(|c| playlist_track_ids(c, id))
    }

    pub fn playlist_fetched_at(&self, id: i64) -> CacheResult<Option<i64>> {
        self.fetched_at("playlists", id)
    }

    pub fn delete_playlist(&self, id: i64) -> CacheResult<()> {
        self.transaction(|c| {
            c.execute("DELETE FROM playlist_tracks WHERE playlist_id = ?", [id])?;
            c.execute("DELETE FROM playlists WHERE id = ?", [id])?;
            Ok(())
        })
    }

    // -------------------------------------------------------------- like index

    /// Replaces the whole ordering atomically (newest like = position 0). Every row
    /// gets the same `liked_at`: the time of this sync, not of the like.
    pub fn set_like_order(&self, ordered: &[i64]) -> CacheResult<()> {
        let now = swift::iso8601(now_unix());
        self.transaction(|c| {
            c.execute("DELETE FROM like_index", [])?;
            let mut stmt = c.prepare(
                "INSERT OR REPLACE INTO like_index (track_id, position, liked_at, deleted) VALUES (?,?,?,0)",
            )?;
            for (i, id) in ordered.iter().enumerate() {
                stmt.execute(params![id, i as i64, now])?;
            }
            Ok(())
        })
    }

    /// Liked ids in Liked Tracks order (`deleted = 0`, by position).
    pub fn like_order(&self) -> CacheResult<Vec<i64>> {
        self.with_conn(|c| ids_query(c, "SELECT track_id FROM like_index WHERE deleted = 0 ORDER BY position", []))
    }

    pub fn set_like(&self, track_id: i64, position: i64) -> CacheResult<()> {
        let now = swift::iso8601(now_unix());
        self.with_conn(|c| {
            c.execute(
                "INSERT OR REPLACE INTO like_index (track_id, position, liked_at, deleted) VALUES (?,?,?,0)",
                params![track_id, position, now],
            )
            .map(drop)
        })
    }

    pub fn remove_like(&self, track_id: i64) -> CacheResult<()> {
        self.with_conn(|c| c.execute("DELETE FROM like_index WHERE track_id = ?", [track_id]).map(drop))
    }

    pub fn like_count(&self) -> CacheResult<i64> {
        self.with_conn(|c| c.query_row("SELECT COUNT(*) FROM like_index WHERE deleted = 0", [], |r| r.get(0)))
    }

    /// trackID → like position (SmartShuffle recency weighting).
    pub fn like_positions(&self) -> CacheResult<HashMap<i64, i64>> {
        self.with_conn(|c| {
            let mut stmt = c.prepare("SELECT track_id, position FROM like_index WHERE deleted = 0")?;
            let mut rows = stmt.query([])?;
            let mut out = HashMap::new();
            while let Some(r) = rows.next()? {
                if let (Some(id), Some(pos)) = (int(col(r, 0)?), int(col(r, 1)?)) {
                    out.insert(id, pos);
                }
            }
            Ok(out)
        })
    }

    // ---------------------------------------------------------------------- kv

    /// Stored as a BLOB, like `setValue(_:forKey:)`.
    pub fn set_value(&self, key: &str, value: &[u8]) -> CacheResult<()> {
        self.with_conn(|c| {
            c.execute("INSERT OR REPLACE INTO kv (key, value) VALUES (?,?)", params![key, value]).map(drop)
        })
    }

    /// BLOB values as stored, TEXT as its UTF-8 bytes, anything else None.
    pub fn value(&self, key: &str) -> CacheResult<Option<KvValue>> {
        self.with_conn(|c| {
            let v = c
                .query_row("SELECT value FROM kv WHERE key = ?", [key], |r| {
                    Ok(match col(r, 0)? {
                        ValueRef::Blob(b) | ValueRef::Text(b) => Some(KvValue(b.to_vec())),
                        _ => None,
                    })
                })
                .optional()?;
            Ok(v.flatten())
        })
    }

    /// Names of accounts with at least `min` tracks in the cache: the artists the library
    /// knows (Last.fm reads "Song - Artist" against them).
    pub fn uploader_names(&self, min: i64) -> CacheResult<Vec<String>> {
        self.with_conn(|c| {
            let mut stmt = c.prepare(
                "SELECT u.username FROM users u JOIN tracks t ON t.user_id = u.id \
                 GROUP BY u.id HAVING count(*) >= ?",
            )?;
            let rows = stmt.query_map([min], |r| r.get::<_, Option<String>>(0))?;
            Ok(rows.filter_map(|r| r.ok().flatten()).collect())
        })
    }

    pub fn delete_value(&self, key: &str) -> CacheResult<()> {
        self.with_conn(|c| c.execute("DELETE FROM kv WHERE key = ?", [key]).map(drop))
    }

    /// `setIDs`: a JSON array of integers.
    pub fn set_ids(&self, key: &str, ids: &[i64]) -> CacheResult<()> {
        self.set_value(key, &serde_json::to_vec(ids).unwrap_or_default())
    }

    pub fn ids(&self, key: &str) -> CacheResult<Option<Vec<i64>>> {
        Ok(self.value(key)?.and_then(|v| serde_json::from_slice(v.expose()).ok()))
    }

    /// A kv value that is a UTF-8 number (`session.lastAccount`, `likes.last_synced_at`).
    fn number<T: std::str::FromStr>(&self, key: &str) -> CacheResult<Option<T>> {
        Ok(self.value(key)?.and_then(|v| std::str::from_utf8(v.expose()).ok()?.trim().parse().ok()))
    }

    // ----------------------------------------------------------------- account

    /// The signed-in account's id: `session.lastAccount`, else the id in `session.me`
    /// (SessionStore restores its cached identity from those two keys).
    pub fn account_id(&self) -> CacheResult<Option<i64>> {
        if let Some(id) = self.number("session.lastAccount")? {
            return Ok(Some(id));
        }
        Ok(self.value("session.me")?.and_then(|v| serde_json::from_slice::<CachedUser>(v.expose()).ok()).map(|u| u.id))
    }

    /// The cached identity (`session.me.<id>`, or `session.me` without a last account).
    pub fn account(&self) -> CacheResult<Option<CachedUser>> {
        let key = match self.number::<i64>("session.lastAccount")? {
            Some(id) => format!("session.me.{id}"),
            None => "session.me".to_string(),
        };
        Ok(self.value(&key)?.and_then(|v| serde_json::from_slice(v.expose()).ok()))
    }

    /// `PlaylistLibrary`'s list of the account's own playlists (`playlists.own.<id>`):
    /// mains only, long ones already merged with their parts.
    pub fn own_playlist_ids(&self, account: i64) -> CacheResult<Vec<i64>> {
        Ok(self.ids(&format!("playlists.own.{account}"))?.unwrap_or_default())
    }

    /// Playlists and albums the account liked (`playlists.liked.<id>`).
    pub fn liked_playlist_ids(&self, account: i64) -> CacheResult<Vec<i64>> {
        Ok(self.ids(&format!("playlists.liked.{account}"))?.unwrap_or_default())
    }

    /// Hidden "(k of n - SC)" parts by main playlist id (`playlists.parts.<id>`).
    pub fn playlist_parts(&self, account: i64) -> CacheResult<HashMap<i64, Vec<i64>>> {
        let raw: Option<HashMap<String, Vec<i64>>> =
            self.value(&format!("playlists.parts.{account}"))?.and_then(|v| serde_json::from_slice(v.expose()).ok());
        Ok(raw.unwrap_or_default().into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v))).collect())
    }

    /// Last full likes sync (`likes.last_synced_at`, Unix seconds as text).
    pub fn likes_synced_at(&self) -> CacheResult<Option<f64>> {
        self.number("likes.last_synced_at")
    }

    // ----------------------------------------------------------------- history

    /// `recordPlay`: millisecond key, replacing a play at the same instant.
    pub fn record_play(&self, track_id: i64, context: &str, played_at_ms: i64) -> CacheResult<()> {
        self.with_conn(|c| {
            c.execute(
                "INSERT OR REPLACE INTO history (played_at, track_id, context) VALUES (?,?,?)",
                params![played_at_ms, track_id, context],
            )
            .map(drop)
        })
    }

    /// Newest first.
    pub fn recent_plays(&self, limit: usize) -> CacheResult<Vec<Play>> {
        self.with_conn(|c| {
            let mut stmt =
                c.prepare("SELECT track_id, played_at, context FROM history ORDER BY played_at DESC LIMIT ?")?;
            let mut rows = stmt.query([limit as i64])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                if let (Some(track_id), Some(played_at_ms)) = (int(col(r, 0)?), int(col(r, 1)?)) {
                    out.push(Play { track_id, played_at_ms, context: text(col(r, 2)?).unwrap_or_default() });
                }
            }
            Ok(out)
        })
    }

    pub fn clear_history(&self) -> CacheResult<()> {
        self.with_conn(|c| c.execute("DELETE FROM history", []).map(drop))
    }

    // ------------------------------------------------- artwork / waveform files

    /// The cached image file for an artwork URL (rows keyed by `SHA256.hex(url)`).
    pub fn artwork_path(&self, url: &str) -> CacheResult<Option<String>> {
        self.lookup_path("artwork_cache", url)
    }

    /// Registers (Some) or forgets (None) the file; `size` stays NULL like in CoreKit.
    pub fn set_artwork_path(&self, path: Option<&str>, url: &str) -> CacheResult<()> {
        self.set_path("artwork_cache", path, url)
    }

    /// The cached waveform JSON (normalised 0…1 samples) for a waveform URL.
    pub fn waveform_path(&self, url: &str) -> CacheResult<Option<String>> {
        self.lookup_path("waveforms", url)
    }

    pub fn set_waveform_path(&self, path: Option<&str>, url: &str) -> CacheResult<()> {
        self.set_path("waveforms", path, url)
    }

    fn lookup_path(&self, table: &str, url: &str) -> CacheResult<Option<String>> {
        let hash = crate::hash::sha256_hex(url.as_bytes());
        self.with_conn(|c| {
            let v = c
                .query_row(&format!("SELECT path FROM {table} WHERE url_hash = ?"), [hash], |r| Ok(text(col(r, 0)?)))
                .optional()?;
            Ok(v.flatten())
        })
    }

    fn set_path(&self, table: &str, path: Option<&str>, url: &str) -> CacheResult<()> {
        let hash = crate::hash::sha256_hex(url.as_bytes());
        self.with_conn(|c| {
            match path {
                Some(p) => c.execute(
                    &format!("INSERT OR REPLACE INTO {table} (url_hash, path, last_used) VALUES (?,?,?)"),
                    params![hash, p, now_unix()],
                )?,
                None => c.execute(&format!("DELETE FROM {table} WHERE url_hash = ?"), [hash])?,
            };
            Ok(())
        })
    }

    // ------------------------------------------------- unavailable / playlist drops

    pub fn pending_playlist_drops(&self) -> CacheResult<Vec<PlaylistDrop>> {
        self.with_conn(|c| {
            let mut stmt = c.prepare("SELECT playlist_id, track_id, playlist_title FROM playlist_drops")?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                if let (Some(playlist_id), Some(track_id)) = (int(col(r, 0)?), int(col(r, 1)?)) {
                    out.push(PlaylistDrop {
                        playlist_id,
                        track_id,
                        playlist_title: text(col(r, 2)?).unwrap_or_default(),
                    });
                }
            }
            Ok(out)
        })
    }

    pub fn clear_playlist_drop(&self, playlist_id: i64, track_id: i64) -> CacheResult<()> {
        self.with_conn(|c| {
            c.execute("DELETE FROM playlist_drops WHERE playlist_id = ? AND track_id = ?", [playlist_id, track_id])
                .map(drop)
        })
    }

    /// Records (or re-confirms) unavailable tracks; `first_seen` keeps the first time.
    /// `source` is `likes` or `playlist:<id>` (`UnavailableSource::key`).
    pub fn note_unavailable(
        &self,
        account: i64,
        ids: &[i64],
        source: &str,
        source_title: Option<&str>,
        reason: UnavailableReason,
    ) -> CacheResult<()> {
        self.note_unavailable_at(account, ids, source, source_title, reason, now_unix())
    }

    pub fn note_unavailable_at(
        &self,
        account: i64,
        ids: &[i64],
        source: &str,
        source_title: Option<&str>,
        reason: UnavailableReason,
        now: i64,
    ) -> CacheResult<()> {
        self.transaction(|c| {
            let mut stmt = c.prepare(
                "INSERT INTO unavailable_tracks (account_id, track_id, source, source_title, reason, first_seen, last_seen)
                VALUES (?,?,?,?,?,?,?)
                ON CONFLICT(account_id, track_id, source) DO UPDATE SET
                    reason = excluded.reason, source_title = excluded.source_title,
                    last_seen = excluded.last_seen, restored_at = NULL",
            )?;
            for id in ids {
                stmt.execute(params![account, id, source, source_title, reason.as_str(), now, now])?;
            }
            Ok(())
        })
    }

    /// The tracks are back: their entries stay, with when that was noticed. A main playlist's
    /// entry comes back with its hidden parts' ones (else the folded one stays gone). Returns
    /// the tracks that weren't known to be back.
    pub fn mark_restored(&self, account: i64, ids: &[i64], source: &str) -> CacheResult<Vec<i64>> {
        let now = now_unix();
        let sources: Vec<Vec<String>> =
            ids.iter().map(|id| self.folded_sources(account, *id, source)).collect::<CacheResult<_>>()?;
        self.transaction(|c| {
            let mut back = Vec::new();
            for (id, sources) in ids.iter().zip(&sources) {
                let mut changed = 0;
                for source in sources {
                    changed += c.execute(
                        "UPDATE unavailable_tracks SET restored_at = ? \
                         WHERE account_id = ? AND track_id = ? AND source = ? AND restored_at IS NULL",
                        params![now, account, id, source],
                    )?;
                }
                if changed > 0 {
                    back.push(*id);
                }
            }
            Ok(back)
        })
    }

    /// The sources of a track's rows that are listed as `source`'s entry: itself, and for a
    /// main playlist its hidden parts (`part_mains`).
    fn folded_sources(&self, account: i64, track_id: i64, source: &str) -> CacheResult<Vec<String>> {
        let mut sources = vec![source.to_string()];
        if let Some(main) = source.strip_prefix("playlist:").and_then(|s| s.parse::<i64>().ok()) {
            let own: Vec<UnavailableRecord> =
                self.raw_unavailable_records(account)?.into_iter().filter(|r| r.track_id == track_id).collect();
            let mains = self.part_mains(account, &playlist_sources(&own))?;
            sources.extend(own.iter().filter_map(|r| {
                let part: i64 = r.source.strip_prefix("playlist:")?.parse().ok()?;
                (mains.get(&part)?.id == main).then(|| r.source.clone())
            }));
        }
        Ok(sources)
    }

    /// The tracks that are gone now (a restored one isn't). `Removed` takes those SoundCloud
    /// withholds too: neither can be listed or played.
    pub fn unavailable_ids(
        &self,
        account: i64,
        source: &str,
        reason: Option<UnavailableReason>,
    ) -> CacheResult<HashSet<i64>> {
        self.with_conn(|c| {
            let has = super::schema::has_column(c, "unavailable_tracks", "restored_at")?;
            let here = if has { "AND restored_at IS NULL" } else { "" };
            let ids = match reason {
                None => ids_query(
                    c,
                    &format!("SELECT track_id FROM unavailable_tracks WHERE account_id = ? AND source = ? {here}"),
                    params![account, source],
                )?,
                Some(r) => ids_query(
                    c,
                    &format!(
                        "SELECT track_id FROM unavailable_tracks WHERE account_id = ?1 AND source = ?2 {here} \
                         AND (reason = ?3 OR (?3 = 'removed' AND reason = 'withheld'))"
                    ),
                    params![account, source, r.as_str()],
                )?,
            };
            Ok(ids.into_iter().collect())
        })
    }

    /// Forgets one entry. The entry of a main playlist also takes its hidden parts' notices
    /// of the track (they are listed as the main's, `part_mains`).
    pub fn delete_unavailable(&self, account: i64, track_id: i64, source: &str) -> CacheResult<()> {
        let sources = self.folded_sources(account, track_id, source)?;
        self.with_conn(|c| {
            for source in &sources {
                c.execute(
                    "DELETE FROM unavailable_tracks WHERE account_id = ? AND track_id = ? AND source = ?",
                    params![account, track_id, source],
                )?;
            }
            Ok(())
        })
    }

    /// The Unavailable page: newest first, then in likes order, then by id. Hidden
    /// "(k of n - SC)" parts are folded into their main playlist (`unavailable_records`).
    pub fn unavailable_tracks(&self, account: i64) -> CacheResult<Vec<UnavailableTrack>> {
        let records = self.unavailable_records(account)?;
        let ids: Vec<i64> = records.iter().map(|r| r.track_id).collect();
        let cached: HashMap<i64, CachedTrack> = self.with_conn(|c| {
            let mut cached = HashMap::new();
            for t in read_tracks(c, &ids)? {
                cached.entry(t.id).or_insert(t);
            }
            Ok(cached)
        })?;
        Ok(records
            .into_iter()
            .map(|r| {
                let source = match r.source.strip_prefix("playlist:").and_then(|s| s.parse().ok()) {
                    Some(id) => UnavailableSource::Playlist { id, title: r.source_title.unwrap_or_default() },
                    None => UnavailableSource::Likes,
                };
                UnavailableTrack {
                    track_id: r.track_id,
                    source,
                    reason: r.reason,
                    first_seen: r.first_seen,
                    restored_at: r.restored_at,
                    track: cached.get(&r.track_id).cloned(),
                }
            })
            .collect())
    }

    /// The hidden part playlists among `playlists` ((id, title as stored with the notice)),
    /// each with the main playlist it continues. Known from the library's own record of its
    /// parts (`playlists.parts.<account>`, which the Mac app writes too); else from the title
    /// and the description marker, against the account's own playlists.
    pub fn part_mains(&self, account: i64, playlists: &[(i64, String)]) -> CacheResult<HashMap<i64, MainRef>> {
        use crate::playlist_parts::{self as parts, PlaylistInfo};
        let known = self.playlist_parts(account)?;
        let mut out = HashMap::new();
        let mut loose = Vec::new();
        for (id, stored) in playlists {
            let main = known.iter().find(|(_, list)| list.contains(id)).map(|(main, _)| *main);
            match main {
                Some(main) => {
                    let title = match self.playlist_head(main)? {
                        Some(m) => m.title,
                        None => parts::parse(stored).map(|t| t.base).unwrap_or_default(),
                    };
                    out.insert(*id, MainRef { id: main, title });
                }
                None if parts::is_part_title(stored) => loose.push((*id, stored.clone())),
                None => {}
            }
        }
        if loose.is_empty() {
            return Ok(out);
        }
        let info = |p: CachedPlaylist| PlaylistInfo {
            id: p.id,
            title: p.title,
            owner_id: p.owner.map(|o| o.id),
            description: p.description_text,
            ..Default::default()
        };
        let mut all: Vec<PlaylistInfo> = Vec::new();
        for id in self.own_playlist_ids(account)? {
            all.extend(self.playlist_head(id)?.map(info));
        }
        for (id, stored) in &loose {
            if !all.iter().any(|p| p.id == *id) {
                all.push(match self.playlist_head(*id)? {
                    Some(p) => info(p),
                    None => PlaylistInfo { id: *id, title: stored.clone(), ..Default::default() },
                });
            }
        }
        for (main, list) in parts::group(&all) {
            let title = all.iter().find(|p| p.id == main).map(|p| p.title.clone()).unwrap_or_default();
            for part in list {
                if loose.iter().any(|(id, _)| *id == part.id) {
                    out.insert(part.id, MainRef { id: main, title: title.clone() });
                }
            }
        }
        Ok(out)
    }

    /// A playlist's row without its tracks (title, owner, description).
    fn playlist_head(&self, id: i64) -> CacheResult<Option<CachedPlaylist>> {
        self.with_conn(|c| {
            Ok(c.query_row("SELECT json FROM playlists WHERE id = ?", [id], |r| {
                Ok(json_bytes(col(r, 0)?).and_then(CachedPlaylist::decode))
            })
            .optional()?
            .flatten())
        })
    }

    /// Every unavailable row of the account (the sync layer's view), in the Unavailable
    /// page's order, with hidden parts' rows folded into their main playlist's.
    pub fn unavailable_records(&self, account: i64) -> CacheResult<Vec<UnavailableRecord>> {
        let raw = self.raw_unavailable_records(account)?;
        let mains = self.part_mains(account, &playlist_sources(&raw))?;
        Ok(crate::unavailable::fold_parts(raw, &mains))
    }

    /// The rows exactly as stored.
    fn raw_unavailable_records(&self, account: i64) -> CacheResult<Vec<UnavailableRecord>> {
        self.with_conn(|c| {
            // A library that is only read may be from before the column.
            let has = super::schema::has_column(c, "unavailable_tracks", "restored_at")?;
            let restored = if has { "u.restored_at" } else { "NULL" };
            let mut stmt = c.prepare(&format!(
                "SELECT u.track_id, u.source, u.source_title, u.reason, u.first_seen, u.last_seen, {restored}
                 FROM unavailable_tracks u LEFT JOIN like_index l ON l.track_id = u.track_id
                 WHERE u.account_id = ? ORDER BY u.first_seen DESC, COALESCE(l.position, 1e9), u.track_id",
            ))?;
            let mut rows = stmt.query([account])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let (Some(track_id), Some(source), Some(first_seen)) =
                    (int(col(r, 0)?), text(col(r, 1)?), int(col(r, 4)?))
                else {
                    continue;
                };
                out.push(UnavailableRecord {
                    track_id,
                    source,
                    source_title: text(col(r, 2)?),
                    reason: text(col(r, 3)?)
                        .and_then(|s| UnavailableReason::parse(&s))
                        .unwrap_or(UnavailableReason::Removed),
                    first_seen,
                    last_seen: int(col(r, 5)?).unwrap_or(first_seen),
                    restored_at: int(col(r, 6)?),
                });
            }
            Ok(out)
        })
    }

    // ---------------------------------------------------------------- downloads

    /// Every `offline_tracks` row (databases from before the `message` column too).
    pub fn offline_rows(&self) -> CacheResult<Vec<OfflineRow>> {
        self.with_conn(|c| {
            let has_message = super::schema::has_column(c, "offline_tracks", "message")?;
            let sql = if has_message {
                "SELECT track_id, path, bytes, state, progress, added_at, message FROM offline_tracks"
            } else {
                "SELECT track_id, path, bytes, state, progress, added_at, NULL FROM offline_tracks"
            };
            let mut stmt = c.prepare(sql)?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let (Some(track_id), Some(state)) =
                    (int(col(r, 0)?), text(col(r, 3)?).and_then(|s| OfflineState::parse(&s)))
                else {
                    continue;
                };
                let progress = match col(r, 4)? {
                    ValueRef::Real(f) => f,
                    ValueRef::Integer(i) => i as f64,
                    _ => 0.0,
                };
                out.push(OfflineRow {
                    track_id,
                    path: text(col(r, 1)?).unwrap_or_default(),
                    bytes: int(col(r, 2)?).unwrap_or(0),
                    state,
                    progress,
                    added_at: int(col(r, 5)?).unwrap_or(0),
                    message: text(col(r, 6)?),
                });
            }
            Ok(out)
        })
    }

    /// Finished downloads, newest first (`readyTrackIDs`).
    pub fn ready_track_ids(&self) -> CacheResult<Vec<i64>> {
        self.with_conn(|c| {
            ids_query(c, "SELECT track_id FROM offline_tracks WHERE state = 'ready' ORDER BY added_at DESC", [])
        })
    }

    /// `OfflineManager.download`: a fresh queued row (replacing any old one).
    pub fn queue_offline(&self, track_id: i64) -> CacheResult<()> {
        self.with_conn(|c| {
            c.execute(
                "INSERT OR REPLACE INTO offline_tracks (track_id, path, bytes, state, progress, added_at) \
                 VALUES (?,?,?,?,?,?)",
                params![track_id, "", 0i64, OfflineState::Queued.as_str(), 0.0f64, now_unix()],
            )
            .map(drop)
        })
    }

    /// A whole row as the download manager keeps it (`path` stays `''`, like CoreKit's).
    pub fn put_offline(&self, r: &OfflineRecord) -> CacheResult<()> {
        self.with_conn(|c| {
            c.execute(
                "INSERT OR REPLACE INTO offline_tracks (track_id, path, bytes, state, progress, added_at, message) \
                 VALUES (?,?,?,?,?,?,?)",
                params![r.track_id, "", r.bytes, r.state.as_str(), r.progress, r.added_at, r.message],
            )
            .map(drop)
        })
    }

    /// `OfflineManager.setState`'s write.
    pub fn set_offline_state(
        &self,
        track_id: i64,
        state: OfflineState,
        progress: f64,
        bytes: i64,
        message: Option<&str>,
    ) -> CacheResult<()> {
        self.with_conn(|c| {
            c.execute(
                "UPDATE offline_tracks SET state = ?, progress = ?, bytes = ?, message = ? WHERE track_id = ?",
                params![state.as_str(), progress, bytes, message, track_id],
            )
            .map(drop)
        })
    }

    /// `OfflineManager.adopt`: an existing file kept as a finished download.
    pub fn adopt_offline(&self, track_id: i64, bytes: i64, note: &str) -> CacheResult<()> {
        self.with_conn(|c| {
            c.execute(
                "INSERT OR REPLACE INTO offline_tracks (track_id, path, bytes, state, progress, added_at, message) \
                 VALUES (?,?,?,?,?,?,?)",
                params![track_id, "", bytes, OfflineState::Ready.as_str(), 1.0f64, now_unix(), note],
            )
            .map(drop)
        })
    }

    /// Deletes the row only. Never call this for a protected download (a track
    /// SoundCloud took down) without the user's confirmation: the file is its only copy.
    pub fn remove_offline(&self, track_id: i64) -> CacheResult<()> {
        self.with_conn(|c| c.execute("DELETE FROM offline_tracks WHERE track_id = ?", [track_id]).map(drop))
    }

    // -------------------------------------------------------------- local files

    /// `LocalTracksLibrary.load` order: artist, album, title (NULLs first).
    pub fn local_tracks(&self) -> CacheResult<Vec<LocalTrackRow>> {
        self.with_conn(|c| {
            let mut stmt = c.prepare(
                "SELECT id, path, title, artist, album, duration_ms, artwork_path, added_at FROM local_tracks \
                 ORDER BY artist, album, title",
            )?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let (Some(id), Some(path), Some(title)) = (text(col(r, 0)?), text(col(r, 1)?), text(col(r, 2)?)) else {
                    continue;
                };
                out.push(LocalTrackRow {
                    id,
                    path,
                    title,
                    artist: text(col(r, 3)?),
                    album: text(col(r, 4)?),
                    duration_ms: int(col(r, 5)?).unwrap_or(0),
                    artwork_path: text(col(r, 6)?),
                    added_at: int(col(r, 7)?).unwrap_or(0),
                });
            }
            Ok(out)
        })
    }

    /// `importFolder`'s upsert; `added_at` is set to now for every row.
    pub fn upsert_local_tracks(&self, rows: &[LocalTrackRow]) -> CacheResult<()> {
        let now = now_unix();
        self.transaction(|c| {
            let mut stmt = c.prepare(
                "INSERT OR REPLACE INTO local_tracks (id, path, title, artist, album, duration_ms, artwork_path, \
                 added_at) VALUES (?,?,?,?,?,?,?,?)",
            )?;
            for t in rows {
                stmt.execute(params![t.id, t.path, t.title, t.artist, t.album, t.duration_ms, t.artwork_path, now])?;
            }
            Ok(())
        })
    }

    /// One imported track by `LocalTrack.id` (the player's lookups).
    pub fn local_track(&self, id: &str) -> CacheResult<Option<LocalTrackRow>> {
        self.with_conn(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT id, path, title, artist, album, duration_ms, artwork_path, added_at FROM local_tracks \
                 WHERE id = ?",
            )?;
            let mut rows = stmt.query([id])?;
            let Some(r) = rows.next()? else { return Ok(None) };
            let (Some(id), Some(path), Some(title)) = (text(col(r, 0)?), text(col(r, 1)?), text(col(r, 2)?)) else {
                return Ok(None);
            };
            Ok(Some(LocalTrackRow {
                id,
                path,
                title,
                artist: text(col(r, 3)?),
                album: text(col(r, 4)?),
                duration_ms: int(col(r, 5)?).unwrap_or(0),
                artwork_path: text(col(r, 6)?),
                added_at: int(col(r, 7)?).unwrap_or(0),
            }))
        })
    }

    pub fn remove_local_track(&self, id: &str) -> CacheResult<()> {
        self.with_conn(|c| c.execute("DELETE FROM local_tracks WHERE id = ?", [id]).map(drop))
    }

    /// `removeAll`: every row and the imported folder list.
    pub fn remove_all_local_tracks(&self) -> CacheResult<()> {
        self.with_conn(|c| c.execute("DELETE FROM local_tracks", []).map(drop))?;
        self.delete_value("local.folders")
    }

    /// Imported folders (`local.folders`: a JSON array of paths).
    pub fn local_folders(&self) -> CacheResult<Vec<String>> {
        Ok(self.value("local.folders")?.and_then(|v| serde_json::from_slice(v.expose()).ok()).unwrap_or_default())
    }

    pub fn set_local_folders(&self, paths: &[String]) -> CacheResult<()> {
        self.set_value("local.folders", &serde_json::to_vec(paths).unwrap_or_default())
    }
}

/// How the `json` column of one table decodes (`CacheStore::json_health`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JsonHealth {
    pub table: &'static str,
    /// CoreKit's Codable mirror.
    pub mirror: usize,
    /// Raw api-v2 JSON (early builds), read through the DTO rules.
    pub legacy: usize,
    /// Neither: the row is invisible to both apps.
    pub undecodable: usize,
}

impl CacheStore {
    /// Decodes every `json` in tracks, users and playlists and counts the outcomes: a
    /// check that this port reads a real database the way the Swift app does. Missing
    /// tables are left out.
    pub fn json_health(&self) -> CacheResult<Vec<JsonHealth>> {
        fn tally<T: serde::de::DeserializeOwned>(
            c: &Connection,
            table: &'static str,
            legacy: fn(&serde_json::Value) -> bool,
        ) -> rusqlite::Result<Option<JsonHealth>> {
            let exists: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [table],
                |r| r.get(0),
            )?;
            if !exists {
                return Ok(None);
            }
            let mut h = JsonHealth { table, ..Default::default() };
            let mut stmt = c.prepare(&format!("SELECT json FROM {table}"))?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let Some(json) = json_bytes(col(r, 0)?) else {
                    h.undecodable += 1;
                    continue;
                };
                if serde_json::from_slice::<T>(json).is_ok() {
                    h.mirror += 1;
                } else if serde_json::from_slice(json).is_ok_and(|v| legacy(&v)) {
                    h.legacy += 1;
                } else {
                    h.undecodable += 1;
                }
            }
            Ok(Some(h))
        }
        self.with_conn(|c| {
            Ok([
                tally::<CachedTrack>(c, "tracks", |v| CachedTrack::from_api_v2(v).is_some())?,
                tally::<CachedUser>(c, "users", |v| CachedUser::from_api_v2(v).is_some())?,
                tally::<CachedPlaylist>(c, "playlists", |v| CachedPlaylist::from_api_v2(v).is_some())?,
            ]
            .into_iter()
            .flatten()
            .collect())
        })
    }
}

fn insert_tracks(c: &Connection, tracks: &[CachedTrack], now: i64) -> rusqlite::Result<()> {
    let mut stmt = c.prepare(
        "INSERT OR REPLACE INTO tracks
    (id, json, title, user_id, duration_ms, artwork_url, waveform_url, permalink, playable, fetched_at)
VALUES (?,?,?,?,?,?,?,?,?,?)",
    )?;
    for t in tracks {
        stmt.execute(params![
            t.id,
            t.encode(),
            t.title,
            t.user_id,
            t.duration_ms,
            t.artwork_url,
            t.waveform_url,
            t.permalink_url,
            i64::from(t.is_playable()),
            now
        ])?;
    }
    Ok(())
}

fn read_user(c: &Connection, id: i64) -> rusqlite::Result<Option<CachedUser>> {
    let v = c
        .query_row("SELECT json FROM users WHERE id = ?", [id], |r| {
            Ok(json_bytes(col(r, 0)?).and_then(CachedUser::decode))
        })
        .optional()?;
    Ok(v.flatten())
}

fn read_tracks(c: &Connection, ids: &[i64]) -> rusqlite::Result<Vec<CachedTrack>> {
    let mut by_id: HashMap<i64, CachedTrack> = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(CHUNK) {
        let sql = format!("SELECT id, json FROM tracks WHERE id IN ({})", placeholders(chunk.len()));
        let mut stmt = c.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(chunk))?;
        while let Some(r) = rows.next()? {
            if let (Some(id), Some(json)) = (int(col(r, 0)?), json_bytes(col(r, 1)?)) {
                if let Some(t) = CachedTrack::decode(json) {
                    by_id.insert(id, t);
                }
            }
        }
    }
    // Input order; a repeated id repeats (Swift maps the id list).
    Ok(ids.iter().filter_map(|id| by_id.get(id).cloned()).collect())
}

fn playlist_track_ids(c: &Connection, id: i64) -> rusqlite::Result<Vec<i64>> {
    ids_query(c, "SELECT track_id FROM playlist_tracks WHERE playlist_id = ? ORDER BY position", [id])
}

fn ids_query(c: &Connection, sql: &str, p: impl rusqlite::Params) -> rusqlite::Result<Vec<i64>> {
    let mut stmt = c.prepare(sql)?;
    let mut rows = stmt.query(p)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.extend(int(col(r, 0)?));
    }
    Ok(out)
}

/// `notePlaylistDrops`: ids gone since the cached list wait in `playlist_drops`; ids
/// present again leave it.
fn note_playlist_drops(c: &Connection, p: &CachedPlaylist, previous: &[i64], now: i64) -> rusqlite::Result<()> {
    let current: HashSet<i64> = p.track_ids.iter().copied().collect();
    let gone: HashSet<i64> = previous.iter().copied().filter(|id| !current.contains(id)).collect();
    for id in gone {
        c.execute(
            "INSERT OR IGNORE INTO playlist_drops (playlist_id, track_id, playlist_title, dropped_at) VALUES (?,?,?,?)",
            params![p.id, id, p.title, now],
        )?;
    }
    for id in current {
        c.execute("DELETE FROM playlist_drops WHERE playlist_id = ? AND track_id = ?", [p.id, id])?;
    }
    Ok(())
}
