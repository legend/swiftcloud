//! The premium-delivery signing profile (`clearaudio/profile.bin`): an L3
//! Widevine device identity (client certificate + RSA key, no user data). The
//! engine's `clearaudio` module uses it to sign playback grants.
//!
//! Looked up next to the database first (so one profile serves every app on
//! the machine), then in the caches folder. Never synced or committed with
//! the library.

use std::path::PathBuf;

/// Loads the profile bytes, if one is installed.
pub fn load(db: &crate::db::Database) -> Option<Vec<u8>> {
    for dir in candidate_dirs(db) {
        let path = dir.join("profile.bin");
        if let Ok(bytes) = std::fs::read(&path) {
            if !bytes.is_empty() {
                return Some(bytes);
            }
        }
    }
    None
}

/// Where a profile is looked for: the database's folder (the classic app's
/// `Application Support`/XDG data dir) and the caches root.
fn candidate_dirs(db: &crate::db::Database) -> Vec<PathBuf> {
    let data_dir = db.default_downloads_root().parent().map(PathBuf::from).unwrap_or_default();
    vec![data_dir.join("clearaudio"), crate::storage::caches_root().join("clearaudio")]
}
