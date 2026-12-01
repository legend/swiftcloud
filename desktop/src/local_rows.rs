//! Local files in playlists. SoundCloud's playlists hold only its own tracks, so these are kept
//! here, on this computer: a playlist shows them after its own.

use std::collections::HashMap;

use swiftcloud_core::cache::CacheStore;

const KEY: &str = "playlists.local_rows";

/// Playlist id → local track ids, in the order they were added.
pub type Rows = HashMap<i64, Vec<i64>>;

pub fn load(store: &CacheStore) -> Rows {
    let text = store.value(KEY).ok().flatten().and_then(|v| String::from_utf8(v.into_bytes()).ok());
    let read: HashMap<String, Vec<i64>> = text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    read.into_iter().filter_map(|(id, rows)| Some((id.parse().ok()?, rows))).collect()
}

/// One change at a time: each reads what is there and writes it back.
static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn change(store: &CacheStore, playlist: i64, f: impl FnOnce(&mut Vec<i64>)) {
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let mut rows = load(store);
    f(rows.entry(playlist).or_default());
    rows.retain(|_, v| !v.is_empty());
    let text = serde_json::to_string(&rows.into_iter().map(|(k, v)| (k.to_string(), v)).collect::<HashMap<_, _>>());
    if let Err(e) = store.set_value(KEY, text.unwrap_or_default().as_bytes()) {
        swiftcloud_core::diag!("[playlists] local rows: {e}");
    }
}

pub fn add(store: &CacheStore, playlist: i64, ids: &[i64]) {
    change(store, playlist, |rows| {
        for id in ids {
            if !rows.contains(id) {
                rows.push(*id);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn they_are_kept_per_playlist_and_once() {
        let store = CacheStore::open_in_memory().unwrap();
        assert!(load(&store).is_empty());
        add(&store, 5, &[-1, 9]);
        add(&store, 5, &[9, 4]);
        add(&store, 6, &[1]);
        assert_eq!(load(&store)[&5], [-1, 9, 4]);
        change(&store, 5, |r| r.retain(|id| *id != 9));
        change(&store, 6, Vec::clear);
        assert_eq!(load(&store), HashMap::from([(5, vec![-1, 4])]));
        store.set_value(KEY, b"not json").unwrap();
        assert!(load(&store).is_empty());
    }
}
