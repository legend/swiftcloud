//! Database commands: the app cache through `swiftcloud_core::cache`.
//!
//!   db-summary [path]   row counts, library counts and how the JSON rows decode
//!   db-fake <path> [--art DIR] [--media-base URL]   a new database holding the fake library (fake.rs)
//!   scrobble-meta <tracks.json>   how each `{title, user}` would be scrobbled (prints them: keep
//!                 the file and the output out of the repository; SCROBBLE_META_MB=N also
//!                 looks the first N up on MusicBrainz)
//!
//! The database is `path`, else `SWIFTCLOUD_DB`, else the app's default location. It
//! is opened read-only on a scratch copy (with `SWIFTCLOUD_DB_INPLACE=1`: read-only in
//! place). Prints counts only: no titles, names or ids, and kv values are never read
//! (the kv table holds tokens).

use std::path::{Path, PathBuf};

use swiftcloud_core::cache::AppDatabase;

pub fn summary(path: Option<PathBuf>) -> Result<(), String> {
    let db = AppDatabase::open(path.as_deref(), true).map_err(|e| e.to_string())?;
    let store = db.store();
    println!("database: {}", db.source().display());
    println!("  opened: {} (read-only)", if db.is_copy() { "scratch copy" } else { "in place" });
    println!("  journal_mode: {}", store.journal_mode().map_err(|e| e.to_string())?);

    println!("tables:");
    for (table, n) in store.table_counts().map_err(|e| e.to_string())? {
        match n {
            Some(n) => println!("  {table:<20} {n:>8}"),
            None => println!("  {table:<20}  missing"),
        }
    }

    println!("json rows (mirror / api-v2 legacy / undecodable):");
    for h in store.json_health().map_err(|e| e.to_string())? {
        println!("  {:<20} {:>8} / {} / {}", h.table, h.mirror, h.legacy, h.undecodable);
    }

    let lib = db.library().map_err(|e| e.to_string())?;
    println!("account: {}", if lib.account_id().is_some() { "signed in (cached identity)" } else { "none" });
    let c = match lib.counts() {
        Ok(c) => c,
        Err(e) => {
            // A partial database (tables missing): the table counts above still stand.
            println!("library: not computed ({e})");
            return Ok(());
        }
    };
    println!("library:");
    println!("  liked tracks         {:>8}  ({} listed: cached, not removed)", c.likes, c.likes_listed);
    println!("  unavailable          {:>8}", c.unavailable);
    println!(
        "  own playlists        {:>8}  ({} in the sidebar)",
        c.own_playlists,
        lib.playlists().map_err(|e| e.to_string())?.len()
    );
    println!("  liked playlists      {:>8}", c.liked_playlists);
    println!("  downloads ready      {:>8}  ({} active)", c.downloads_ready, c.downloads_active);
    println!("  local files          {:>8}", c.local_tracks);
    println!("  history              {:>8}", c.history);
    if let Some(ts) = lib.likes_synced_at().map_err(|e| e.to_string())? {
        let now =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        println!("  likes synced         {:>7.1} h ago", (now - ts) / 3600.0);
    }
    Ok(())
}

/// `db-fake <path> [--art DIR] [--media-base URL]`: a new database in the Mac app's format holding the
/// fake library (`fake.rs`), written through the engine's cache and its `SyncStore` /
/// `OfflineStore` seams like a synced app would leave it: likes (two since removed),
/// own playlists with a 620-track one split into a hidden part, liked playlists,
/// unavailable tracks, downloads in every state, history, local files and the
/// cached identity. With `--art`, the images in DIR (cycled) become the cached
/// artwork files (`artwork_cache`, files named like the Mac app's image cache).
/// `--media-base` points the stream links at `swiftcloud-cli mock-api`'s `<base>/media` (else
/// SoundCloud's host, unreachable for fake ids). Refuses to overwrite an existing file.
pub fn fake(path: &Path, art: Option<&Path>, media: Option<&str>) -> Result<(), String> {
    use swiftcloud_core::cache::{CacheStore, CachedUser, LocalTrackRow, UnavailableReason};
    use swiftcloud_core::dto::{Playlist, TrackInfo, User};
    use swiftcloud_core::offline_store::{OfflineRecord, OfflineState, OfflineStore};
    use swiftcloud_core::sync_store::SyncStore;

    use crate::fake::{self, ME};

    if path.exists() {
        return Err(format!("{} exists; db-fake only creates new databases", path.display()));
    }
    let e = |e: swiftcloud_core::cache::CacheError| e.to_string();
    let store = CacheStore::open(path).map_err(e)?;
    let now = swiftcloud_core::sync_store::now_secs();

    // Users, the identity SessionStore restores, tracks.
    let users: Vec<User> =
        fake::artist_ids().into_iter().chain([ME]).filter_map(fake::user).filter_map(|j| User::from_json(&j)).collect();
    SyncStore::upsert_users(&store, &users);
    let me = users.iter().find(|u| u.id == ME).ok_or("no account user")?;
    SyncStore::set_value(&store, "session.lastAccount", &ME.to_string());
    let me_json = serde_json::to_string(&CachedUser::from_dto(me)).map_err(|e| e.to_string())?;
    SyncStore::set_value(&store, &format!("session.me.{ME}"), &me_json);
    let ids: Vec<i64> = (fake::FIRST_TRACK..fake::FIRST_TRACK + fake::TRACKS)
        .chain(fake::ARCHIVE_FIRST..fake::ARCHIVE_FIRST + fake::ARCHIVE_LEN)
        .collect();
    let tracks: Vec<TrackInfo> =
        ids.iter().filter_map(|&id| fake::track(id, media)).filter_map(|j| TrackInfo::from_json(&j)).collect();
    SyncStore::upsert_tracks(&store, &tracks);

    // Likes, synced 7 h ago (an app launch on it runs a full sync).
    SyncStore::set_like_order(&store, &fake::db_likes());
    SyncStore::set_value(&store, "likes.last_synced_at", &((now - 7 * 3600) as f64).to_string());
    SyncStore::set_value(&store, "likes.availability_checked", "1");

    // Playlists as PlaylistLibrary.refresh stores them: parts raw, mains merged.
    let (own, liked) = fake::playlists();
    let dto = |p: &fake::FakePlaylist| Playlist::from_json(&fake::playlist_json(p, media)).ok_or("fake playlist");
    let own: Vec<Playlist> = own.iter().map(dto).collect::<Result<_, _>>()?;
    let liked: Vec<Playlist> = liked.iter().map(dto).collect::<Result<_, _>>()?;
    let groups = swiftcloud_core::library_edit::group_parts(&own);
    let parts: Vec<Playlist> = groups.values().flatten().cloned().collect();
    SyncStore::upsert_playlists(&store, &parts);
    let mains: Vec<Playlist> = own
        .iter()
        .filter(|p| !swiftcloud_core::library_edit::is_part(p))
        .map(|p| swiftcloud_core::library_edit::merge_parts(p, groups.get(&p.id).map(Vec::as_slice).unwrap_or(&[])))
        .collect();
    SyncStore::upsert_playlists(&store, &mains);
    SyncStore::upsert_playlists(&store, &liked);
    let id_list = |v: &[Playlist]| serde_json::to_string(&v.iter().map(|p| p.id).collect::<Vec<_>>()).unwrap();
    SyncStore::set_value(&store, &format!("playlists.own.{ME}"), &id_list(&mains));
    SyncStore::set_value(&store, &format!("playlists.liked.{ME}"), &id_list(&liked));
    let parts_map: std::collections::HashMap<String, Vec<i64>> =
        groups.iter().map(|(k, v)| (k.to_string(), v.iter().map(|p| p.id).collect())).collect();
    SyncStore::set_value(&store, &format!("playlists.parts.{ME}"), &serde_json::to_string(&parts_map).unwrap());

    // Unavailable: the two removed likes (one of them also left a liked playlist) and a
    // blocked one, noticed on different days.
    let day = 86_400;
    let note = |ids: &[i64], source: &str, title: Option<&str>, reason, at| {
        store.note_unavailable_at(ME, ids, source, title, reason, at).map_err(|e| e.to_string())
    };
    note(&[70_060], "likes", None, UnavailableReason::Removed, now - 2 * day)?;
    note(&[70_061], "likes", None, UnavailableReason::Removed, now - 9 * day)?;
    note(&[70_040], "likes", None, UnavailableReason::Blocked, now - 30 * day)?;
    note(&[70_061], "playlist:9201", Some("Warehouse Classics"), UnavailableReason::Removed, now - 9 * day)?;

    // Downloads: six finished (the removed 70060 among them: its file is the only copy),
    // one running, two queued, one paused, one failed.
    let row = |track_id, state, progress: f64, bytes, added_at, message: Option<&str>| OfflineRecord {
        track_id,
        bytes,
        state,
        progress,
        added_at,
        message: message.map(str::to_string),
    };
    for (i, id) in [70_008, 70_009, 70_012, 70_015, 70_022, 70_060].into_iter().enumerate() {
        OfflineStore::insert(
            &store,
            &row(id, OfflineState::Ready, 1.0, 6_100_000 + 37_000 * id % 900_000, now - day - i as i64, None),
        );
    }
    OfflineStore::insert(&store, &row(70_030, OfflineState::Downloading, 0.42, 2_600_000, now - 60, None));
    OfflineStore::insert(&store, &row(70_031, OfflineState::Queued, 0.0, 0, now - 50, None));
    OfflineStore::insert(&store, &row(70_033, OfflineState::Queued, 0.0, 0, now - 40, None));
    OfflineStore::insert(&store, &row(70_034, OfflineState::Paused, 0.18, 1_100_000, now - 30, None));
    let preview = Some("Only a 30-second preview is available");
    OfflineStore::insert(&store, &row(70_027, OfflineState::Failed, 0.0, 0, now - 20, preview));

    // History (milliseconds), newest first, and local files.
    for (i, id) in (70_007..70_022).enumerate() {
        SyncStore::record_play(&store, id, if i % 3 == 0 { "server" } else { "likes" }, (now - 600 * i as i64) * 1000);
    }
    let local = |id: &str, title: &str, artist: &str, album: Option<&str>, ms| LocalTrackRow {
        id: id.into(),
        path: format!("/Users/mock/Music/Field Recordings/{title}.m4a"),
        title: title.into(),
        artist: Some(artist.into()),
        album: album.map(str::to_string),
        duration_ms: ms,
        artwork_path: None,
        added_at: now,
    };
    store
        .upsert_local_tracks(&[
            local("0f1e2d3c4b5a6978", "Rain on the Skylight", "Home Tapes", Some("Field Recordings"), 184_000),
            local("1a2b3c4d5e6f7081", "Kitchen Radio", "Home Tapes", Some("Field Recordings"), 221_000),
            local("2b3c4d5e6f708192", "Night Bus", "Tape Club", None, 263_000),
        ])
        .map_err(e)?;
    store.set_local_folders(&["/Users/mock/Music/Field Recordings".to_string()]).map_err(e)?;

    // Artwork files, named and registered like the Mac app's image cache.
    let mut art_count = 0;
    if let Some(dir) = art {
        let mut images: Vec<PathBuf> = std::fs::read_dir(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "jpg" || x == "png"))
            .collect();
        images.sort();
        if images.is_empty() {
            return Err(format!("no .jpg or .png in {}", dir.display()));
        }
        let cache_dir = std::path::absolute(path).map_err(|e| e.to_string())?.with_file_name("artwork");
        std::fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;
        for (i, url) in fake::artwork_urls().iter().enumerate() {
            let src = &images[i % images.len()];
            let ext = src.extension().and_then(|x| x.to_str()).unwrap_or("jpg");
            let file = cache_dir.join(format!("{}.{ext}", swiftcloud_core::hash::sha256_hex(url.as_bytes())));
            std::fs::copy(src, &file).map_err(|e| e.to_string())?;
            store.set_artwork_path(Some(&file.to_string_lossy()), url).map_err(e)?;
            art_count += 1;
        }
    }

    println!("fake database: {}", path.display());
    for (table, n) in store.table_counts().map_err(e)? {
        if let Some(n) = n.filter(|n| *n > 0) {
            println!("  {table:<20} {n:>6}");
        }
    }
    if art_count > 0 {
        println!("  artwork files        {art_count:>6}");
    }
    Ok(())
}

/// `scrobble-meta`: every `{title, user}` of a JSON array, read as Last.fm would get it. An
/// uploader of two or more of the tracks counts as a known artist, as the app's library does.
pub fn scrobble_meta(path: &Path) -> Result<(), String> {
    use std::collections::HashMap;
    use swiftcloud_core::scrobble_meta;
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let rows: Vec<serde_json::Value> = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let field = |v: &serde_json::Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
    let mut uploads: HashMap<String, usize> = HashMap::new();
    for r in &rows {
        *uploads.entry(swiftcloud_core::unicode::fold(&field(r, "user"))).or_default() += 1;
    }
    let known = |name: &str| uploads.get(&swiftcloud_core::unicode::fold(name)).is_some_and(|&n| n >= 2);
    // --musicbrainz N: also look the first N readings up (spaced as MusicBrainz asks).
    let mb_limit: usize = std::env::var("SCROBBLE_META_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut lookup =
        (mb_limit > 0).then(|| swiftcloud_core::musicbrainz::Lookup::load(std::sync::Arc::new(MemStore::default())));
    let mut looked = 0;
    let (mut told, mut skipped) = (0, 0);
    for r in &rows {
        let (title, user) = (field(r, "title"), field(r, "user"));
        match scrobble_meta::parse(&title, &user, &known) {
            Some(s) => {
                told += 1;
                let flip = if s.swapped { " (swapped)" } else { "" };
                let mut mb = String::new();
                if let Some(l) = lookup.as_mut().filter(|_| looked < mb_limit) {
                    looked += 1;
                    let hit =
                        l.find(&s.artist, &s.title).or_else(|| s.reversed().and_then(|o| l.find(&o.artist, &o.title)));
                    mb = match hit {
                        Some(m) => format!("\tMB: {} — {} ({})", m.artist, m.title, m.mbid),
                        None => "\tMB: none".into(),
                    };
                }
                println!("{title}\t{user}\t=> {} — {}{flip}{mb}", s.artist, s.scrobble_title());
            }
            None => {
                skipped += 1;
                println!("{title}\t{user}\t=> (not scrobbled)");
            }
        }
    }
    eprintln!("{told} scrobbled, {skipped} not");
    Ok(())
}

#[cfg(test)]
mod tests {
    use swiftcloud_core::cache::{CacheStore, Library};

    /// The fake database reads back the way the app's library reads a synced one.
    #[test]
    fn fake_database_reads_like_a_synced_one() {
        let dir = std::env::temp_dir().join(format!("swiftcloud-db-fake-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db.sqlite");
        super::fake(&path, None, None).unwrap();
        assert!(super::fake(&path, None, None).is_err(), "never overwrites");
        let store = CacheStore::open_read_only(&path).unwrap();
        let lib = Library::new(&store).unwrap();
        assert_eq!(lib.account().unwrap().unwrap().username, crate::fake::ME_NAME);
        let c = lib.counts().unwrap();
        assert_eq!((c.likes, c.likes_listed, c.unavailable), (50, 49, 4));
        assert_eq!((c.own_playlists, c.liked_playlists, c.downloads_ready, c.downloads_active), (5, 2, 6, 4));
        let archive = lib.own_playlists().unwrap().into_iter().find(|p| p.title == "Everything Archive").unwrap();
        assert_eq!(archive.track_count, 620, "main merged with its hidden part");
        assert!(store.json_health().unwrap().iter().all(|h| h.undecodable == 0 && h.legacy == 0));
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The scrobbler's store, in memory (nothing is kept).
#[derive(Default)]
struct MemStore(std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>);

impl swiftcloud_core::lastfm::Store for MemStore {
    fn load(&self, key: &str) -> Option<Vec<u8>> {
        self.0.lock().unwrap().get(key).cloned()
    }
    fn save(&self, key: &str, value: &[u8]) {
        self.0.lock().unwrap().insert(key.into(), value.to_vec());
    }
    fn delete(&self, key: &str) {
        self.0.lock().unwrap().remove(key);
    }
    fn known_artists(&self) -> std::collections::HashSet<String> {
        Default::default()
    }
}
