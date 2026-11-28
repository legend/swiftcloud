//! What the player remembers between launches, in the same `kv` rows and JSON as the Mac
//! app, so a database written by one app restores in the other.
//!
//! - `player.session` (`Player.Session`, `Player/Player.swift`): the queue's track ids in
//!   play order (50 before the current track, 500 after), the current index, the position,
//!   the queue's context and title, and the shuffle / repeat modes. Swift also keeps the
//!   local files' `Track` objects in a `local` list; `save_session` writes it the same way
//!   (from the `local_tracks` table, `CachedTrack::local_file`) so the Mac app restores a
//!   queue with local files. Restoring resolves local ids from `local_tracks`; `session_local`
//!   exposes the list a Mac-written session carries.
//! - `equalizer.state` (`EqualizerStore.Saved`, `Audio/Equalizer.swift`): on/off, the custom
//!   presets, the selected preset's id and the working copy. Every band carries a UUID in
//!   Swift's JSON; here they are derived from the preset id and the band's place, so saving
//!   the same sound twice writes the same bytes.
//! - `player.volume` is Rust-only: Swift keeps volume in `UserDefaults`, which a database
//!   copy doesn't carry. Nothing reads it back on the Mac.
//!
//! Values are written as BLOBs like `setValue(_:forKey:)`. Nothing here is a secret, and
//! nothing here logs a value.

use serde::{Deserialize, Serialize};

use super::{CacheResult, CacheStore, CachedTrack, CachedUser, LocalTrackRow};
use crate::eq::{BandKind, EqBand, EqPreset};
use crate::hash::{sha256, stable_hash64};
use crate::playback_queue::RepeatMode;

pub const SESSION_KEY: &str = "player.session";
pub const EQUALIZER_KEY: &str = "equalizer.state";
pub const VOLUME_KEY: &str = "player.volume";

/// Tracks kept before / after the current one (`Player.saveSession`).
const KEEP_BEFORE: usize = 50;
const KEEP_AFTER: usize = 500;

/// The saved queue (`Player.Session`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSession {
    pub ids: Vec<i64>,
    /// Index of the current track in `ids`.
    pub index: usize,
    /// Seconds into the current track.
    pub elapsed: f64,
    pub context: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shuffled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_mode: Option<String>,
}

impl SavedSession {
    /// The slice of `order` (the play order, current track at `cursor`) worth keeping.
    pub fn around(
        order: &[i64],
        cursor: usize,
        elapsed: f64,
        context: &str,
        title: &str,
        shuffled: bool,
        repeat: RepeatMode,
    ) -> Option<Self> {
        if cursor >= order.len() {
            return None;
        }
        let lo = cursor.saturating_sub(KEEP_BEFORE);
        let hi = order.len().min(cursor + KEEP_AFTER);
        Some(Self {
            ids: order[lo..hi].to_vec(),
            index: cursor - lo,
            elapsed: if elapsed.is_finite() { elapsed.max(0.0) } else { 0.0 },
            context: context.to_string(),
            title: title.to_string(),
            shuffled: Some(shuffled),
            repeat_mode: Some(repeat.as_str().to_string()),
        })
    }

    pub fn shuffle(&self) -> bool {
        self.shuffled.unwrap_or(false)
    }

    pub fn repeat(&self) -> RepeatMode {
        self.repeat_mode.as_deref().and_then(RepeatMode::from_raw).unwrap_or_default()
    }

    /// `Player.restoreSession`'s matching: the ids `have` knows, in order, and where the
    /// saved current track sits among them. None when nothing is left or the current
    /// track is gone.
    pub fn resolve(&self, have: impl Fn(i64) -> bool) -> Option<(Vec<i64>, usize)> {
        let current = *self.ids.get(self.index)?;
        let kept: Vec<i64> = self.ids.iter().copied().filter(|&id| have(id)).collect();
        let start = kept.iter().position(|&id| id == current)?;
        Some((kept, start))
    }
}

/// The saved equalizer (`EqualizerStore.Saved`, plus its migration of old Bass Boosts).
#[derive(Clone, Debug, PartialEq)]
pub struct SavedEqualizer {
    pub enabled: bool,
    /// The user's presets (not the built-ins).
    pub custom: Vec<EqPreset>,
    pub selected_id: String,
    /// What plays: the selected preset, possibly edited.
    pub current: EqPreset,
}

// ---- Swift's JSON for the equalizer ------------------------------------------------

#[derive(Serialize, Deserialize)]
struct WireBand {
    id: String,
    kind: String,
    frequency: f64,
    #[serde(rename = "gainDB")]
    gain_db: f64,
    q: f64,
}

#[derive(Serialize, Deserialize)]
struct WirePreset {
    id: String,
    name: String,
    #[serde(rename = "preampDB")]
    preamp_db: f64,
    bands: Vec<WireBand>,
    #[serde(rename = "isBuiltIn")]
    is_built_in: bool,
}

#[derive(Serialize, Deserialize)]
struct WireEqualizer {
    enabled: bool,
    custom: Vec<WirePreset>,
    #[serde(rename = "selectedID")]
    selected_id: String,
    current: WirePreset,
}

fn kind_raw(kind: BandKind) -> &'static str {
    match kind {
        BandKind::Peaking => "peaking",
        BandKind::LowShelf => "lowShelf",
        BandKind::HighShelf => "highShelf",
    }
}

fn kind_from_raw(raw: &str) -> Option<BandKind> {
    match raw {
        "peaking" => Some(BandKind::Peaking),
        "lowShelf" => Some(BandKind::LowShelf),
        "highShelf" => Some(BandKind::HighShelf),
        _ => None,
    }
}

/// A UUID string from 16 bytes (version 4 and variant bits set), upper case like
/// `UUID().uuidString`.
fn uuid_from(mut b: [u8; 16]) -> String {
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02X}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// A fresh id for a custom preset (`UUID().uuidString`).
pub fn new_preset_id() -> String {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut b = [0u8; 16];
    if SystemRandom::new().fill(&mut b).is_err() {
        // Without system randomness fall back to the clock: still unique per call site.
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        b = sha256(&nanos.to_le_bytes())[..16].try_into().unwrap_or([0; 16]);
    }
    uuid_from(b)
}

fn to_wire(p: &EqPreset) -> WirePreset {
    WirePreset {
        id: p.id.clone(),
        name: p.name.clone(),
        preamp_db: p.preamp_db,
        bands: p
            .bands
            .iter()
            .enumerate()
            .map(|(i, b)| WireBand {
                id: uuid_from(sha256(format!("{}/{i}", p.id).as_bytes())[..16].try_into().unwrap_or([0; 16])),
                kind: kind_raw(b.kind).to_string(),
                frequency: b.frequency,
                gain_db: b.gain_db,
                q: b.q,
            })
            .collect(),
        is_built_in: p.is_built_in,
    }
}

fn from_wire(w: WirePreset) -> Option<EqPreset> {
    let bands = w
        .bands
        .iter()
        .map(|b| Some(EqBand::new(kind_from_raw(&b.kind)?, b.frequency, b.gain_db, b.q)))
        .collect::<Option<Vec<_>>>()?;
    Some(EqPreset { id: w.id, name: w.name, preamp_db: w.preamp_db, bands, is_built_in: w.is_built_in })
}

impl SavedEqualizer {
    pub fn to_json(&self) -> Vec<u8> {
        let wire = WireEqualizer {
            enabled: self.enabled,
            custom: self.custom.iter().map(to_wire).collect(),
            selected_id: self.selected_id.clone(),
            current: to_wire(&self.current),
        };
        serde_json::to_vec(&wire).unwrap_or_default()
    }

    /// None when the JSON isn't Swift's `Saved` (the store then starts from Base).
    pub fn from_json(bytes: &[u8]) -> Option<Self> {
        let w: WireEqualizer = serde_json::from_slice(bytes).ok()?;
        let custom = w.custom.into_iter().map(from_wire).collect::<Option<Vec<_>>>()?;
        let mut current = from_wire(w.current)?;
        // An untouched copy of an earlier Bass Boost (+6 dB bell, -4.5 or 0 dB preamp)
        // follows the current default instead of showing as edited.
        if w.selected_id == EqPreset::bass_boost().id {
            let legacy = [-4.5, 0.0].map(|preamp| {
                let mut p = EqPreset::bass_boost();
                p.preamp_db = preamp;
                p.bands[0].gain_db = 6.0;
                p
            });
            if legacy.iter().any(|p| current.sounds_like(p)) {
                current = EqPreset::bass_boost();
            }
        }
        Some(Self { enabled: w.enabled, custom, selected_id: w.selected_id, current })
    }
}

/// What `player.session` holds on disk: Swift's `Player.Session`, which carries the local
/// files' whole `Track` objects next to the ids (`[]` when the queue has none).
#[derive(Serialize)]
struct WireSession<'a> {
    #[serde(flatten)]
    session: &'a SavedSession,
    local: Vec<CachedTrack>,
}

impl CachedTrack {
    /// `LocalTrack.asTrack` as Swift's `JSONEncoder` writes it into `Player.Session.local`:
    /// the file URL is both the artwork (its embedded picture, unless a sidecar image was
    /// found) and the permalink, the artist becomes a `User` whose id is the hash of its
    /// name, and there are no transcodings.
    pub fn local_file(row: &LocalTrackRow) -> Self {
        let file = crate::local_tracks::file_url(&row.path);
        let artist = row.artist.as_deref().map(|name| {
            let mut u = CachedUser::new(stable_hash64(name) as i64, name);
            u.verified = false;
            u
        });
        let local = crate::local_tracks::LocalTrack {
            id: row.id.clone(),
            path: row.path.clone().into(),
            title: row.title.clone(),
            artist: row.artist.clone(),
            album: row.album.clone(),
            duration_ms: row.duration_ms,
        };
        Self {
            user: artist,
            duration_ms: row.duration_ms,
            artwork_url: Some(crate::local_tracks::file_url(row.artwork_path.as_deref().unwrap_or(&row.path))),
            permalink_url: Some(file),
            genre: row.album.clone(),
            ..Self::new(local.track_id(), row.title.clone())
        }
    }
}

impl CacheStore {
    /// The saved queue, if there is one and it reads.
    pub fn session(&self) -> CacheResult<Option<SavedSession>> {
        Ok(self.value(SESSION_KEY)?.and_then(|v| serde_json::from_slice(v.expose()).ok()))
    }

    /// Writes the queue in Swift's layout, including the `local` list for the local files
    /// among its ids (looked up in `local_tracks`; a file that was removed from there can't
    /// be put back by the Mac app either, so it is left out).
    pub fn save_session(&self, session: &SavedSession) -> CacheResult<()> {
        let wanted: std::collections::HashSet<i64> = session.ids.iter().copied().collect();
        let mut local = Vec::new();
        for row in self.local_tracks()? {
            let track = CachedTrack::local_file(&row);
            if wanted.contains(&track.id) && !local.iter().any(|t: &CachedTrack| t.id == track.id) {
                local.push(track);
            }
        }
        // Queue order, like `slice.filter(\.isLocalFile)`.
        local.sort_by_key(|t| session.ids.iter().position(|&id| id == t.id));
        self.set_value(SESSION_KEY, &serde_json::to_vec(&WireSession { session, local }).unwrap_or_default())
    }

    /// The local files' tracks the saved queue carries (`Player.Session.local`): the Mac
    /// app writes the whole `Track`, so a queue can name files that `local_tracks` lost.
    pub fn session_local(&self) -> CacheResult<Vec<CachedTrack>> {
        #[derive(Deserialize)]
        struct Local {
            #[serde(default)]
            local: Vec<CachedTrack>,
        }
        Ok(self
            .value(SESSION_KEY)?
            .and_then(|v| serde_json::from_slice::<Local>(v.expose()).ok())
            .map(|l| l.local)
            .unwrap_or_default())
    }

    pub fn equalizer(&self) -> CacheResult<Option<SavedEqualizer>> {
        Ok(self.value(EQUALIZER_KEY)?.and_then(|v| SavedEqualizer::from_json(v.expose())))
    }

    pub fn save_equalizer(&self, eq: &SavedEqualizer) -> CacheResult<()> {
        self.set_value(EQUALIZER_KEY, &eq.to_json())
    }

    /// 0…1, from the Rust-only `player.volume`.
    pub fn volume(&self) -> CacheResult<Option<f32>> {
        let v = self.value(VOLUME_KEY)?;
        let parsed = v.and_then(|v| std::str::from_utf8(v.expose()).ok()?.trim().parse::<f32>().ok());
        Ok(parsed.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0)))
    }

    pub fn save_volume(&self, volume: f32) -> CacheResult<()> {
        self.set_value(VOLUME_KEY, format!("{}", volume.clamp(0.0, 1.0)).as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Swift's `JSONEncoder` writes for a session with shuffle on (key order and the
    /// escaped slash are its habits).
    const SWIFT_SESSION: &str = r#"{"repeatMode":"all","title":"Night \/ Drive","elapsed":83.25,"shuffled":true,"index":2,"context":"soundcloud:playlists:77","ids":[11,12,13,14,15],"local":[]}"#;

    /// `Saved` as Swift encodes it: a custom preset, Warm selected and edited.
    const SWIFT_EQ: &str = r#"{"selectedID":"builtin.warm","enabled":true,"custom":[{"id":"6B1A2C3D-0000-4000-8000-00000000AAAA","name":"Mine","preampDB":-2,"isBuiltIn":false,"bands":[{"id":"0F0F0F0F-0000-4000-8000-000000000001","kind":"lowShelf","frequency":120,"gainDB":4.5,"q":0.707}]}],"current":{"id":"builtin.warm","name":"Warm","preampDB":-1.5,"isBuiltIn":true,"bands":[{"id":"AAAAAAAA-0000-4000-8000-000000000001","kind":"peaking","frequency":80,"gainDB":3.5,"q":0.8},{"id":"AAAAAAAA-0000-4000-8000-000000000002","kind":"highShelf","frequency":10000,"gainDB":1.5,"q":0.707}]}}"#;

    fn swift_store(rows: &[(&str, &str)]) -> CacheStore {
        let s = CacheStore::open_in_memory().unwrap();
        for (k, v) in rows {
            s.set_value(k, v.as_bytes()).unwrap();
        }
        s
    }

    #[test]
    fn reads_a_session_swift_wrote() {
        let s = swift_store(&[(SESSION_KEY, SWIFT_SESSION)]);
        let session = s.session().unwrap().expect("session");
        assert_eq!(session.ids, [11, 12, 13, 14, 15]);
        assert_eq!((session.index, session.elapsed), (2, 83.25));
        assert_eq!((session.context.as_str(), session.title.as_str()), ("soundcloud:playlists:77", "Night / Drive"));
        assert!(session.shuffle());
        assert_eq!(session.repeat(), RepeatMode::All);
        // 12 is gone from the cache: the rest keep their order, the current track moves up.
        assert_eq!(session.resolve(|id| id != 12), Some((vec![11, 13, 14, 15], 1)));
        // The current track itself gone: nothing to restore.
        assert_eq!(session.resolve(|id| id != 13), None);
    }

    #[test]
    fn old_sessions_without_modes_restore_unshuffled() {
        let s = swift_store(&[(SESSION_KEY, r#"{"ids":[5],"index":0,"elapsed":0,"context":"likes","title":"Likes"}"#)]);
        let session = s.session().unwrap().unwrap();
        assert!(!session.shuffle());
        assert_eq!(session.repeat(), RepeatMode::Off);
    }

    #[test]
    fn session_round_trips_and_keeps_swifts_shape() {
        let s = CacheStore::open_in_memory().unwrap();
        assert_eq!(s.session().unwrap(), None);
        let order: Vec<i64> = (0..1000).collect();
        let saved = SavedSession::around(&order, 100, 12.5, "likes", "Liked Tracks", true, RepeatMode::One).unwrap();
        // 50 before, 500 after (the current one counts in the 500).
        assert_eq!((saved.ids.len(), saved.index, saved.ids[saved.index]), (550, 50, 100));
        assert_eq!(saved.ids.first(), Some(&50));
        s.save_session(&saved).unwrap();
        assert_eq!(s.session().unwrap(), Some(saved.clone()));

        // The row Swift's decoder needs: all five required keys, modes as strings.
        let raw = s.value(SESSION_KEY).unwrap().unwrap();
        let json: serde_json::Value = serde_json::from_slice(raw.expose()).unwrap();
        for key in ["ids", "index", "elapsed", "context", "title"] {
            assert!(json.get(key).is_some(), "missing {key}");
        }
        assert_eq!((json["shuffled"].as_bool(), json["repeatMode"].as_str()), (Some(true), Some("one")));
        assert_eq!(
            json["local"],
            serde_json::json!([]),
            "Swift writes an empty list when the queue has no local files"
        );

        assert!(SavedSession::around(&order, 1000, 0.0, "", "", false, RepeatMode::Off).is_none());
        let start = SavedSession::around(&order[..3], 0, f64::NAN, "q", "Queue", false, RepeatMode::Off).unwrap();
        assert_eq!((start.ids.len(), start.elapsed), (3, 0.0));
    }

    fn local_row(path: &str, artist: Option<&str>) -> LocalTrackRow {
        LocalTrackRow {
            id: crate::local_tracks::local_id(std::path::Path::new(path)),
            path: path.into(),
            title: "Night Drive".into(),
            artist: artist.map(str::to_string),
            album: Some("Roads".into()),
            duration_ms: 215_500,
            artwork_path: None,
            added_at: 0,
        }
    }

    fn add_local(s: &CacheStore, row: &LocalTrackRow) {
        s.with_conn(|c| {
            c.execute(
                "INSERT INTO local_tracks (id, path, title, artist, album, duration_ms, artwork_path, added_at) \
                 VALUES (?,?,?,?,?,?,?,?)",
                rusqlite::params![
                    row.id,
                    row.path,
                    row.title,
                    row.artist,
                    row.album,
                    row.duration_ms,
                    row.artwork_path,
                    row.added_at
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    /// `Player.saveSession` writes `local: slice.filter(\.isLocalFile)`; the entry below is
    /// what Swift's `JSONEncoder` produces for `LocalTrack.asTrack` (nil optionals left out,
    /// URLs as strings with `/` escaped, `Data()` as `""`).
    const SWIFT_LOCAL: &str = r#"{"id":ID,"title":"Night Drive","user":{"id":USER,"username":"Some Artist","verified":false,"rawJSON":""},"durationMS":215500,"artworkURL":"file:\/\/\/Users\/me\/Music\/Night%20Drive.mp3","permalinkURL":"file:\/\/\/Users\/me\/Music\/Night%20Drive.mp3","genre":"Roads","isStreamable":true,"transcodings":[],"tags":[],"rawJSON":""}"#;

    /// The entry with the ids Swift derives: the path's SHA-256 prefix read as a signed
    /// 64-bit number, and FNV-1a of the artist's name.
    fn swift_local(path: &str) -> String {
        let id = u64::from_str_radix(&crate::local_tracks::local_id(std::path::Path::new(path)), 16).unwrap() as i64;
        SWIFT_LOCAL.replace("ID", &id.to_string()).replace("USER", &(stable_hash64("Some Artist") as i64).to_string())
    }

    #[test]
    fn local_files_in_the_queue_are_written_like_swift_and_read_back() {
        let s = CacheStore::open_in_memory().unwrap();
        let path = "/Users/me/Music/Night Drive.mp3";
        let row = local_row(path, Some("Some Artist"));
        let other = local_row("/Users/me/Music/b.mp3", None);
        add_local(&s, &row);
        add_local(&s, &other);
        let id = CachedTrack::local_file(&row).id;
        let other_id = CachedTrack::local_file(&other).id;
        // A queue of remote 5, the local file, remote 6 (the other local file isn't in it).
        let saved = SavedSession::around(&[5, id, 6], 1, 12.0, "local", "Local Files", false, RepeatMode::Off).unwrap();
        s.save_session(&saved).unwrap();

        let raw = s.value(SESSION_KEY).unwrap().unwrap();
        let json: serde_json::Value = serde_json::from_slice(raw.expose()).unwrap();
        let local = json["local"].as_array().expect("Swift's decoder reads local as [Track]");
        assert_eq!(local.len(), 1);
        assert_ne!(local[0]["id"], other_id);
        // Exactly the keys and values Swift's encoder writes for that Track.
        let swift: serde_json::Value = serde_json::from_str(&swift_local(path)).unwrap();
        assert_eq!(local[0], swift);
        // The ids and the other fields are untouched, and our own reader still restores it.
        assert_eq!(s.session().unwrap(), Some(saved));
        // Swift's entry reads as a track with the same file.
        let decoded: CachedTrack = serde_json::from_str(&swift_local(path)).unwrap();
        assert_eq!(decoded, CachedTrack::local_file(&row));
        assert_eq!(
            crate::local_tracks::path_from_file_url(decoded.permalink_url.as_deref().unwrap()).as_deref(),
            Some(path)
        );
        assert_eq!(s.session_local().unwrap(), vec![decoded]);
    }

    #[test]
    fn a_queue_without_local_files_writes_an_empty_list_like_swift() {
        let s = CacheStore::open_in_memory().unwrap();
        s.save_session(
            &SavedSession::around(&[1, 2], 0, 0.0, "likes", "Liked Tracks", false, RepeatMode::Off).unwrap(),
        )
        .unwrap();
        let raw = s.value(SESSION_KEY).unwrap().unwrap();
        let json: serde_json::Value = serde_json::from_slice(raw.expose()).unwrap();
        assert_eq!(json["local"], serde_json::json!([]));
        assert_eq!(s.session_local().unwrap(), vec![]);
        // And a session Swift wrote with local files keeps them readable.
        let swift = format!(
            r#"{{"ids":[7],"index":0,"elapsed":1,"context":"local","title":"Local","local":[{}]}}"#,
            swift_local("/Users/me/Music/Night Drive.mp3")
        );
        s.set_value(SESSION_KEY, swift.as_bytes()).unwrap();
        assert_eq!(s.session_local().unwrap().len(), 1);
        assert_eq!(s.session().unwrap().map(|x| x.ids), Some(vec![7]));
    }

    #[test]
    fn reads_an_equalizer_swift_wrote() {
        let s = swift_store(&[(EQUALIZER_KEY, SWIFT_EQ)]);
        let eq = s.equalizer().unwrap().expect("equalizer");
        assert!(eq.enabled);
        assert_eq!(eq.selected_id, "builtin.warm");
        assert_eq!(eq.custom.len(), 1);
        let mine = &eq.custom[0];
        assert_eq!((mine.name.as_str(), mine.preamp_db, mine.is_built_in), ("Mine", -2.0, false));
        assert_eq!(mine.bands, vec![EqBand::new(BandKind::LowShelf, 120.0, 4.5, 0.707)]);
        assert_eq!(eq.current.preamp_db, -1.5, "the edited copy, not the built-in");
        assert_eq!(eq.current.bands.len(), 2);
        assert_eq!(eq.current.bands[1], EqBand::new(BandKind::HighShelf, 10_000.0, 1.5, 0.707));
    }

    #[test]
    fn equalizer_round_trips_with_valid_uuids() {
        let s = CacheStore::open_in_memory().unwrap();
        assert_eq!(s.equalizer().unwrap(), None);
        let mut mine = EqPreset::ambient();
        mine.id = new_preset_id();
        mine.name = "Mine".into();
        mine.is_built_in = false;
        mine.bands[1].gain_db = -4.0;
        let eq = SavedEqualizer {
            enabled: true,
            custom: vec![mine.clone()],
            selected_id: mine.id.clone(),
            current: mine.clone(),
        };
        s.save_equalizer(&eq).unwrap();
        assert_eq!(s.equalizer().unwrap(), Some(eq.clone()));

        // Swift decodes `id` as UUID: 8-4-4-4-12 hex, and the same bytes for the same sound.
        let raw = s.value(EQUALIZER_KEY).unwrap().unwrap();
        let json: serde_json::Value = serde_json::from_slice(raw.expose()).unwrap();
        let band = &json["current"]["bands"][0];
        let id = band["id"].as_str().unwrap();
        let parts: Vec<usize> = id.split('-').map(str::len).collect();
        assert_eq!(parts, [8, 4, 4, 4, 12]);
        assert!(id.chars().all(|c| c == '-' || c.is_ascii_hexdigit()));
        assert_eq!(band["kind"], "lowShelf");
        assert_eq!(json["current"]["isBuiltIn"], false);
        assert_eq!(json["selectedID"], mine.id.as_str());
        assert_eq!(eq.to_json(), eq.to_json());
        s.save_equalizer(&eq).unwrap();
        assert_eq!(s.value(EQUALIZER_KEY).unwrap().unwrap(), raw);
    }

    #[test]
    fn an_old_bass_boost_follows_the_current_one() {
        let legacy = |preamp: f64, selected: &str| {
            let mut p = EqPreset::bass_boost();
            p.preamp_db = preamp;
            p.bands[0].gain_db = 6.0;
            SavedEqualizer { enabled: true, custom: vec![], selected_id: selected.into(), current: p }
        };
        for preamp in [-4.5, 0.0] {
            let back = SavedEqualizer::from_json(&legacy(preamp, "builtin.bass").to_json()).unwrap();
            assert_eq!(back.current, EqPreset::bass_boost());
        }
        // A different preset, or a different preamp, is left alone.
        let other = SavedEqualizer::from_json(&legacy(0.0, "builtin.warm").to_json()).unwrap();
        assert_eq!(other.current.bands[0].gain_db, 6.0);
        let edited = SavedEqualizer::from_json(&legacy(-2.0, "builtin.bass").to_json()).unwrap();
        assert_eq!(edited.current.preamp_db, -2.0);
    }

    /// A file written by one connection (the Mac app's) restores through another.
    #[test]
    fn restores_from_a_database_file() {
        let dir = std::env::temp_dir().join(format!("swiftcloud-session-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db.sqlite");
        {
            let swift = CacheStore::open(&path).unwrap();
            swift.set_value(SESSION_KEY, SWIFT_SESSION.as_bytes()).unwrap();
            swift.set_value(EQUALIZER_KEY, SWIFT_EQ.as_bytes()).unwrap();
        }
        let ours = CacheStore::open(&path).unwrap();
        let mut session = ours.session().unwrap().unwrap();
        let mut eq = ours.equalizer().unwrap().unwrap();
        assert_eq!((session.index, eq.custom.len()), (2, 1));
        // Saving what was read keeps it readable, with the edits.
        session.elapsed = 99.0;
        eq.enabled = false;
        ours.save_session(&session).unwrap();
        ours.save_equalizer(&eq).unwrap();
        drop(ours);
        let again = CacheStore::open_read_only(&path).unwrap();
        assert_eq!(again.session().unwrap().map(|s| s.elapsed), Some(99.0));
        assert_eq!(again.equalizer().unwrap().map(|e| e.enabled), Some(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn garbage_is_ignored_not_fatal() {
        let s = swift_store(&[(SESSION_KEY, "not json"), (EQUALIZER_KEY, r#"{"enabled":true}"#), (VOLUME_KEY, "abc")]);
        assert_eq!(s.session().unwrap(), None);
        assert_eq!(s.equalizer().unwrap(), None);
        assert_eq!(s.volume().unwrap(), None);
    }

    #[test]
    fn volume_is_kept_between_0_and_1() {
        let s = CacheStore::open_in_memory().unwrap();
        s.save_volume(0.35).unwrap();
        assert_eq!(s.volume().unwrap(), Some(0.35));
        s.save_volume(7.0).unwrap();
        assert_eq!(s.volume().unwrap(), Some(1.0));
    }

    #[test]
    fn ids_look_like_uuids() {
        let a = new_preset_id();
        assert_eq!(a.len(), 36);
        assert_ne!(a, new_preset_id());
    }
}
