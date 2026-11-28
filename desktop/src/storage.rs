//! What Settings > Storage measures and clears (`SettingsView.swift`'s StorageSettings):
//! the artwork / waveform cache and the played-streams cache under the platform's cache
//! folder (`~/Library/Caches/SwiftCloud` on the Mac), the library database, and the
//! folders the buttons reveal. Pure file work, unit-tested on temp folders.

use std::path::{Path, PathBuf};

/// The platform's cache folder for the app (`~/Library/Caches/SwiftCloud`;
/// `$XDG_CACHE_HOME` or `~/.cache` on Linux; `%LOCALAPPDATA%` on Windows).
///
/// `SWIFTCLOUD_CACHES_DIR` names another folder (a test run on a copy of the library, so it can't
/// write into the real caches; `scripts/real-copy.sh` sets it).
pub fn caches_root() -> PathBuf {
    named_caches().unwrap_or_else(|| platform_caches().join(swiftcloud_core::cache::APP_DIR))
}

/// The cache folder's pre-rename name (`~/Library/Caches/NativeCloud`), which the classic
/// SwiftUI app still uses: moved and linked back at the first launch (`main.rs`). None when a
/// cache folder is named.
pub fn legacy_caches_root() -> Option<PathBuf> {
    named_caches().is_none().then(|| platform_caches().join(swiftcloud_core::cache::LEGACY_APP_DIR))
}

fn named_caches() -> Option<PathBuf> {
    std::env::var_os("SWIFTCLOUD_CACHES_DIR").filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The platform's cache folder (it holds the app's).
fn platform_caches() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = var("HOME").or_else(|| var("USERPROFILE")).unwrap_or_else(std::env::temp_dir);
    if cfg!(target_os = "macos") {
        home.join("Library/Caches")
    } else if cfg!(windows) {
        var("LOCALAPPDATA").unwrap_or_else(|| home.join("AppData/Local"))
    } else {
        var("XDG_CACHE_HOME").unwrap_or_else(|| home.join(".cache"))
    }
}

/// Bytes of the files under `dir` (symlinks aren't followed); 0 when it isn't there.
pub fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

/// What the Storage rows show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sizes {
    /// Artwork and waveforms: everything in the cache folder but the played streams.
    pub images: u64,
    pub streams: u64,
    /// `db.sqlite` and its write-ahead log.
    pub database: u64,
}

pub const STREAMS: &str = "streams";

pub fn measure(caches: &Path, database: &Path) -> Sizes {
    let streams = dir_size(&caches.join(STREAMS));
    let wal = {
        let mut s = database.as_os_str().to_os_string();
        s.push("-wal");
        PathBuf::from(s)
    };
    let file = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
    Sizes { images: dir_size(caches).saturating_sub(streams), streams, database: file(database) + file(&wal) }
}

/// "Clear Image Cache": artwork and waveforms only (the stream cache has its own
/// button); the folders are made again, empty.
pub fn clear_images(caches: &Path) {
    for sub in ["artwork", "waveforms"] {
        let dir = caches.join(sub);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
    }
}

/// "Clear Stream Cache": the files of played streams.
pub fn clear_streams(caches: &Path) {
    let dir = caches.join(STREAMS);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
}

/// The path with the home folder as "~" (the Location row).
pub fn tilde(path: &Path, home: Option<&Path>) -> String {
    // Windows has no `~`: the whole path reads better than a shell shorthand.
    if cfg!(windows) {
        return path.display().to_string();
    }
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// `~` or `~/…` in a typed path, expanded.
pub fn expand_tilde(text: &str, home: Option<&Path>) -> PathBuf {
    let text = text.trim();
    match (text.strip_prefix("~/"), text, home) {
        (Some(rest), _, Some(h)) => h.join(rest),
        (None, "~", Some(h)) => h.to_path_buf(),
        _ => PathBuf::from(text),
    }
}

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The button's name for the platform's file manager.
pub fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Show in Finder"
    } else {
        "Show in Folder"
    }
}

/// The same folder, spelled two ways (symlinks resolved when the folders exist).
pub fn same_folder(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canon(a) == canon(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("swiftcloud-storage-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(path: &Path, bytes: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![7u8; bytes]).unwrap();
    }

    #[test]
    fn sizes_split_streams_from_images_and_count_the_database_with_its_wal() {
        let dir = temp("sizes");
        let caches = dir.join("Caches/NativeCloud");
        put(&caches.join("artwork/a.jpg"), 1000);
        put(&caches.join("waveforms/w.json"), 500);
        put(&caches.join("streams/1.m4a"), 4000);
        put(&dir.join("db.sqlite"), 300);
        put(&dir.join("db.sqlite-wal"), 20);
        let s = measure(&caches, &dir.join("db.sqlite"));
        assert_eq!(s, Sizes { images: 1500, streams: 4000, database: 320 });
        // Nothing there: zeros, not an error.
        assert_eq!(measure(&dir.join("none"), &dir.join("none.sqlite")), Sizes::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clearing_images_leaves_the_streams_and_clearing_streams_leaves_the_images() {
        let dir = temp("clear");
        put(&dir.join("artwork/a.jpg"), 10);
        put(&dir.join("waveforms/w.json"), 10);
        put(&dir.join("streams/1.m4a"), 10);
        clear_images(&dir);
        assert!(dir.join("artwork").is_dir() && dir.join("waveforms").is_dir(), "made again, empty");
        assert_eq!(dir_size(&dir.join("artwork")) + dir_size(&dir.join("waveforms")), 0);
        assert_eq!(dir_size(&dir.join("streams")), 10);
        put(&dir.join("artwork/a.jpg"), 10);
        clear_streams(&dir);
        assert_eq!(dir_size(&dir.join("streams")), 0);
        assert_eq!(dir_size(&dir.join("artwork")), 10);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paths_read_with_the_home_folder_as_a_tilde() {
        let home = Path::new("/Users/me");
        if cfg!(windows) {
            assert_eq!(tilde(Path::new(r"C:\Users\me\Music"), Some(Path::new(r"C:\Users\me"))), r"C:\Users\me\Music");
        } else {
            assert_eq!(tilde(Path::new("/Users/me/Music/UBC"), Some(home)), "~/Music/UBC");
            assert_eq!(tilde(Path::new("/Users/me"), Some(home)), "~");
            assert_eq!(tilde(Path::new("/Volumes/Music"), Some(home)), "/Volumes/Music");
        }
        assert_eq!(tilde(Path::new("/Users/me/x"), None), "/Users/me/x");
        assert_eq!(expand_tilde(" ~/Music ", Some(home)), home.join("Music"));
        assert_eq!(expand_tilde("~", Some(home)), PathBuf::from("/Users/me"));
        assert_eq!(expand_tilde("/a/b", Some(home)), PathBuf::from("/a/b"));
        assert_eq!(expand_tilde("~x", Some(home)), PathBuf::from("~x"));
    }
}
