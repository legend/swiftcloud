//! The app's small settings: the Autoplay switch, Liked Tracks' sort, the downloads
//! folder (what the Mac app keeps in UserDefaults: `player.autoplay`, `likes.sort`,
//! `offline.root`).
//!
//! They live in the database's `kv` table under `pref.<name>` (UserDefaults is a macOS
//! thing, and the database is already where the player keeps its queue and volume). A
//! scratch copy keeps them in the copy, so a test run never changes the real settings;
//! without a database (the fixture) they only live for the run.
//!
//! On macOS, a setting the Rust app hasn't written yet is read once from the Mac app's
//! own defaults domain (`app.nativecloud.NativeCloud`, read-only), so the two apps start
//! out agreeing about e.g. where the downloads are.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use swiftcloud_core::cache::CacheStore;

const AUTOPLAY: &str = "player.autoplay";
const AUTOPLAY_RESET: &str = "player.autoplayOn14";
/// The Equalizer page's tuning, speed and crossfade (`pages::sound`).
const SOUND: &str = "player.sound";
const SKIP_SILENCE: &str = "player.skipSilence";
const AUTO_UPDATES: &str = "updates.automatic";
const DISCORD: &str = "discord.presence";
const SCBOT_SHARE: &str = "scbot.share";
const LASTFM: &str = "lastfm.scrobble";
const APP_LINKS: &str = "links.openInApp";
const LIKES_SORT: &str = "likes.sort";
const LIKES_VIEW: &str = "likes.view";
const DOWNLOADS_ROOT: &str = "offline.root";
const SEARCH_RECENT: &str = "search.recent";
const SHOW_PLAYLISTS: &str = "sidebar.showPlaylists";
const CHARTS_KIND: &str = "charts.kind";
const CHARTS_GENRE: &str = "charts.genre";
const WINDOW_FRAME: &str = "window.frame";
const SIDEBAR_WIDTH: &str = "sidebar.width";
const WELCOME_DONE: &str = "welcome.done";

/// Settings the Mac app's defaults may seed.
const SWIFT_KEYS: [&str; 6] = [AUTOPLAY, LIKES_SORT, DOWNLOADS_ROOT, SHOW_PLAYLISTS, CHARTS_KIND, CHARTS_GENRE];

pub struct Prefs {
    store: Option<Arc<CacheStore>>,
    /// Values read or written this run (None: known to be unset).
    seen: Mutex<HashMap<String, Option<String>>>,
    /// Look in the Mac app's defaults for a setting nobody has written.
    mac_defaults: bool,
}

#[allow(dead_code)] // the Settings and Liked Tracks commits that follow use the rest
impl Prefs {
    /// `store`: the database to keep them in (None: only in memory). `mac_defaults`: seed
    /// from the Mac app's settings (only for the app's own database).
    pub fn new(store: Option<Arc<CacheStore>>, mac_defaults: bool) -> Arc<Self> {
        Arc::new(Self { store, seen: Mutex::default(), mac_defaults })
    }

    fn kv_key(key: &str) -> String {
        format!("pref.{key}")
    }

    fn get(&self, key: &str) -> Option<String> {
        if let Some(v) = self.seen.lock().ok()?.get(key) {
            return v.clone();
        }
        let stored = self
            .store
            .as_ref()
            .and_then(|s| s.value(&Self::kv_key(key)).ok().flatten())
            .and_then(|v| String::from_utf8(v.into_bytes()).ok());
        let found =
            stored.or_else(|| (self.mac_defaults && SWIFT_KEYS.contains(&key)).then(|| mac_default(key)).flatten());
        self.seen.lock().ok()?.insert(key.to_string(), found.clone());
        found
    }

    fn set(&self, key: &str, value: Option<&str>) {
        if let Ok(mut seen) = self.seen.lock() {
            seen.insert(key.to_string(), value.map(str::to_string));
        }
        let Some(store) = &self.store else { return };
        let kv = Self::kv_key(key);
        let result = match value {
            Some(v) => store.set_value(&kv, v.as_bytes()),
            None => store.delete_value(&kv),
        };
        // Errors say what SQLite said, never a value.
        if let Err(e) = result {
            swiftcloud_core::diag!("[prefs] {key}: {e}");
        }
    }

    /// Autoplay similar tracks: on unless switched off. An "off" from before 1.4 is let go
    /// once: it was often never chosen.
    pub fn autoplay(&self) -> bool {
        if self.store.is_some() && self.get(AUTOPLAY_RESET).is_none() {
            self.set(AUTOPLAY_RESET, Some("1"));
            self.set(AUTOPLAY, Some("1"));
        }
        self.get(AUTOPLAY).is_none_or(|v| matches!(v.as_str(), "1" | "true" | "YES"))
    }

    pub fn set_autoplay(&self, on: bool) {
        self.set(AUTOPLAY_RESET, Some("1"));
        self.set(AUTOPLAY, Some(if on { "1" } else { "0" }));
    }

    pub fn sound(&self) -> Option<String> {
        self.get(SOUND)
    }

    pub fn set_sound(&self, text: &str) {
        self.set(SOUND, Some(text));
    }

    /// `Player.skipSilence`: on unless switched off.
    pub fn skip_silence(&self) -> bool {
        self.get(SKIP_SILENCE).is_none_or(|v| matches!(v.as_str(), "1" | "true" | "YES"))
    }

    pub fn set_skip_silence(&self, on: bool) {
        self.set(SKIP_SILENCE, Some(if on { "1" } else { "0" }));
    }

    /// Settings › About: look for updates on its own (on unless switched off). The menu's
    /// Check for Updates works either way.
    pub fn auto_updates(&self) -> bool {
        self.get(AUTO_UPDATES).is_none_or(|v| matches!(v.as_str(), "1" | "true" | "YES"))
    }

    pub fn set_auto_updates(&self, on: bool) {
        self.set(AUTO_UPDATES, Some(if on { "1" } else { "0" }));
    }

    /// Settings › Playback: show what's playing in Discord (on unless switched off;
    /// Discord's own "Display current activity" setting is the other switch).
    pub fn discord_presence(&self) -> bool {
        self.get(DISCORD).is_none_or(|v| matches!(v.as_str(), "1" | "true" | "YES"))
    }

    pub fn set_discord_presence(&self, on: bool) {
        self.set(DISCORD, Some(if on { "1" } else { "0" }));
    }

    /// Settings › Playback: tell scbot what's playing (on unless switched off).
    pub fn scbot_share(&self) -> bool {
        self.get(SCBOT_SHARE).is_none_or(|v| matches!(v.as_str(), "1" | "true" | "YES"))
    }

    pub fn set_scbot_share(&self, on: bool) {
        self.set(SCBOT_SHARE, Some(if on { "1" } else { "0" }));
    }

    /// Settings › Playback: scrobble to the connected Last.fm account (on unless switched off).
    pub fn lastfm(&self) -> bool {
        self.get(LASTFM).is_none_or(|v| matches!(v.as_str(), "1" | "true" | "YES"))
    }

    pub fn set_lastfm(&self, on: bool) {
        self.set(LASTFM, Some(if on { "1" } else { "0" }));
    }

    /// Settings › Playback: Copy Link gives a link that opens in SwiftCloud (off unless
    /// switched on).
    pub fn app_links(&self) -> bool {
        self.get(APP_LINKS).is_some_and(|v| matches!(v.as_str(), "1" | "true" | "YES"))
    }

    pub fn set_app_links(&self, on: bool) {
        self.set(APP_LINKS, Some(if on { "1" } else { "0" }));
    }

    /// LikesView's `@AppStorage("likes.sort")`: the sort menu's index. The Mac app stores
    /// the order's name ("Title"), which is read as well.
    pub fn likes_sort(&self) -> usize {
        let v = self.get(LIKES_SORT);
        v.as_deref()
            .and_then(|v| v.parse().ok())
            .or_else(|| v.as_deref().and_then(|name| crate::track_view::SORTS.iter().position(|s| *s == name)))
            .unwrap_or(0)
    }

    pub fn set_likes_sort(&self, sort: usize) {
        self.set(LIKES_SORT, Some(&sort.to_string()));
    }

    /// How Liked Tracks is shown: 0 a list, 1 badges.
    pub fn likes_view(&self) -> i32 {
        i32::from(self.get(LIKES_VIEW).as_deref() == Some("badges"))
    }

    pub fn set_likes_view(&self, view: i32) {
        self.set(LIKES_VIEW, (view == 1).then_some("badges"));
    }

    /// SearchView's `@AppStorage("search.recent")`: the raw string (queries joined by
    /// newlines), None when nothing was saved. The Mac app's own isn't read (`defaults`
    /// prints a multi-line string escaped).
    pub fn search_recent(&self) -> Option<Vec<String>> {
        self.get(SEARCH_RECENT).map(|raw| crate::pages::decode_recent(&raw))
    }

    pub fn set_search_recent(&self, raw: &str) {
        self.set(SEARCH_RECENT, Some(raw));
    }

    /// Sidebar's `@AppStorage("sidebar.showPlaylists")`: the Playlists section is open
    /// unless collapsed.
    pub fn show_playlists(&self) -> bool {
        self.get(SHOW_PLAYLISTS).is_none_or(|v| matches!(v.as_str(), "1" | "true" | "YES"))
    }

    pub fn set_show_playlists(&self, show: bool) {
        self.set(SHOW_PLAYLISTS, Some(if show { "1" } else { "0" }));
    }

    /// The window's frame at the last quit (AppKit's autosaved frame in the Mac app, which
    /// this can't read): None until one was saved or when it doesn't parse.
    pub fn window_frame(&self) -> Option<crate::window_state::Frame> {
        self.get(WINDOW_FRAME).and_then(|v| crate::window_state::Frame::parse(&v))
    }

    pub fn set_window_frame(&self, frame: crate::window_state::Frame) {
        self.set(WINDOW_FRAME, Some(&frame.encode()));
    }

    /// The welcome card was closed with "Don't show this again".
    pub fn welcome_done(&self) -> bool {
        self.get(WELCOME_DONE).is_some_and(|v| v == "1")
    }

    pub fn set_welcome_done(&self) {
        self.set(WELCOME_DONE, Some("1"));
    }

    /// The sidebar's dragged width, kept within what the drag allows; None: the default.
    pub fn sidebar_width(&self) -> Option<f64> {
        self.get(SIDEBAR_WIDTH).and_then(|v| v.trim().parse().ok()).map(crate::window_state::clamp_sidebar)
    }

    pub fn set_sidebar_width(&self, width: f64) {
        self.set(SIDEBAR_WIDTH, Some(&crate::window_state::clamp_sidebar(width).round().to_string()));
    }

    /// ChartsView's `charts.kind` ("trending" / "buzzing") and `charts.genre` (the genre's
    /// slug); None when nothing was saved.
    pub fn charts(&self) -> (Option<String>, Option<String>) {
        (self.get(CHARTS_KIND), self.get(CHARTS_GENRE))
    }

    pub fn set_charts(&self, kind: &str, genre: &str) {
        self.set(CHARTS_KIND, Some(kind));
        self.set(CHARTS_GENRE, Some(genre));
    }

    /// Settings › Appearance (`appearance.rs` reads and writes the values).
    pub fn appearance(&self, name: &str) -> Option<String> {
        self.get(&format!("appearance.{name}"))
    }

    pub fn set_appearance(&self, name: &str, value: Option<&str>) {
        self.set(&format!("appearance.{name}"), value);
    }

    /// The folder the user chose for downloads (None: the default).
    pub fn downloads_root(&self) -> Option<PathBuf> {
        self.get(DOWNLOADS_ROOT).filter(|p| !p.is_empty()).map(PathBuf::from)
    }

    /// `OfflineManager.relocate` remembers the folder; moving back to the default
    /// forgets it.
    pub fn set_downloads_root(&self, root: Option<&std::path::Path>) {
        self.set(DOWNLOADS_ROOT, root.map(|p| p.to_string_lossy()).as_deref());
    }
}

/// `defaults read app.nativecloud.NativeCloud <key>` (the Mac app's UserDefaults).
#[cfg(target_os = "macos")]
fn mac_default(key: &str) -> Option<String> {
    let out = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "app.nativecloud.NativeCloud", key])
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|v| !v.is_empty())
}

#[cfg(not(target_os = "macos"))]
fn mac_default(_key: &str) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_round_trips() {
        let store = Arc::new(CacheStore::open_in_memory().unwrap());
        let p = Prefs::new(Some(store.clone()), false);
        assert!(p.autoplay(), "autoplay is on until switched off");
        assert_eq!((p.likes_sort(), p.downloads_root()), (0, None));
        p.set_autoplay(false);
        p.set_likes_sort(3);
        p.set_downloads_root(Some(std::path::Path::new("/Volumes/Music/UBC")));
        // A new handle on the same database sees what was written.
        let q = Prefs::new(Some(store), false);
        assert!(!q.autoplay());
        assert_eq!(q.likes_sort(), 3);
        assert_eq!(q.downloads_root(), Some(PathBuf::from("/Volumes/Music/UBC")));
        q.set_downloads_root(None);
        assert_eq!(q.downloads_root(), None);
        assert_eq!(Prefs::new(q.store.clone(), false).downloads_root(), None);
    }

    #[test]
    fn the_sidebar_and_the_charts_are_remembered() {
        let store = Arc::new(CacheStore::open_in_memory().unwrap());
        let p = Prefs::new(Some(store.clone()), false);
        assert!(p.show_playlists(), "open until collapsed");
        assert_eq!(p.charts(), (None, None));
        p.set_show_playlists(false);
        p.set_charts("buzzing", "house");
        let q = Prefs::new(Some(store), false);
        assert!(!q.show_playlists());
        assert_eq!(q.charts(), (Some("buzzing".into()), Some("house".into())));
        // The Mac app's own bool is read as "1" / "true" / "YES".
        let store = Arc::new(CacheStore::open_in_memory().unwrap());
        store.set_value("pref.sidebar.showPlaylists", b"true").unwrap();
        assert!(Prefs::new(Some(store), false).show_playlists());
    }

    #[test]
    fn the_window_and_the_sidebar_width_are_remembered() {
        use crate::window_state::Frame;
        let store = Arc::new(CacheStore::open_in_memory().unwrap());
        let p = Prefs::new(Some(store.clone()), false);
        assert_eq!((p.window_frame(), p.sidebar_width()), (None, None));
        p.set_window_frame(Frame::new(-12.0, 30.0, 1100.0, 700.0));
        p.set_sidebar_width(287.4);
        let q = Prefs::new(Some(store.clone()), false);
        assert_eq!(q.window_frame(), Some(Frame::new(-12.0, 30.0, 1100.0, 700.0)));
        assert_eq!(q.sidebar_width(), Some(287.0));
        // What was left behind by something else is made safe, not trusted.
        store.set_value("pref.window.frame", b"nonsense").unwrap();
        store.set_value("pref.sidebar.width", b"9000").unwrap();
        let r = Prefs::new(Some(store), false);
        assert_eq!((r.window_frame(), r.sidebar_width()), (None, Some(320.0)));
        // Without a database they last for the run.
        let m = Prefs::new(None, false);
        m.set_sidebar_width(10.0);
        assert_eq!(m.sidebar_width(), Some(200.0));
    }

    #[test]
    fn the_likes_view_is_a_list_until_badges_are_chosen() {
        let store = Arc::new(CacheStore::open_in_memory().unwrap());
        let p = Prefs::new(Some(store.clone()), false);
        assert_eq!(p.likes_view(), 0);
        p.set_likes_view(1);
        assert_eq!(Prefs::new(Some(store.clone()), false).likes_view(), 1);
        p.set_likes_view(0);
        assert_eq!(Prefs::new(Some(store.clone()), false).likes_view(), 0);
        store.set_value("pref.likes.view", b"plaid").unwrap();
        assert_eq!(Prefs::new(Some(store), false).likes_view(), 0);
    }

    #[test]
    fn the_sort_reads_the_mac_apps_name_too() {
        let store = Arc::new(CacheStore::open_in_memory().unwrap());
        store.set_value("pref.likes.sort", b"Duration").unwrap();
        assert_eq!(Prefs::new(Some(store.clone()), false).likes_sort(), 3);
        store.set_value("pref.likes.sort", b"Nonsense").unwrap();
        assert_eq!(Prefs::new(Some(store), false).likes_sort(), 0);
    }

    #[test]
    fn without_a_database_they_last_for_the_run() {
        let p = Prefs::new(None, false);
        p.set_likes_sort(2);
        p.set_autoplay(false);
        assert_eq!((p.likes_sort(), p.autoplay()), (2, false));
    }
}
