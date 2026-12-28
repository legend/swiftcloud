//! The Settings sheet (SettingsView.swift): Account, Playback and Storage. Opened from the
//! account footer's right-click menu (Sidebar.swift) and ⌘,. The Autoplay switch, the
//! downloads folder (Change… / Use Default / Show in Finder, with the progress of a move
//! and Swift's warnings), the cache sizes and their Clear buttons, and Show Library Folder
//! all do their work here and in `Services` / `storage.rs`; Slint only draws.

use super::*;
use crate::prefs::Prefs;
use crate::services::StorageInfo;
use crate::storage;
use crate::system::{self, Picked};

/// What the open sheet knows beyond the library.
#[derive(Default)]
pub(super) struct SettingsState {
    /// The downloads folder, its state and the last measured sizes.
    storage: Option<StorageInfo>,
    /// Progress of a move (0…1) while one runs.
    moving: Option<f64>,
    /// "Couldn't move downloads: …" until the next try.
    error: String,
}

/// The Account tab's second line (`AccountSettings.statusText`).
pub(super) fn account_status(signed_in: bool, expired: bool) -> &'static str {
    match (signed_in, expired) {
        (_, true) => "Session expired, reconnect to keep syncing",
        (true, false) => "Signed in",
        (false, false) => "Signed out",
    }
}

/// The rows of the three tabs (`Pages.settings`): the account's numbers, the keyboard
/// shortcuts and the sizes. An unmeasured size shows a dash.
pub(super) fn rows(inner: &Inner, st: &State) -> Vec<crate::LabeledValue> {
    let lib = &st.lib;
    let row = |tab: i32, label: &str, value: String| crate::LabeledValue {
        tab,
        label: s(label),
        value: s(value),
        mono: tab == 1,
    };
    let mut v = vec![
        row(0, "Liked tracks", model::grouped(lib.likes_total)),
        row(0, "Playlists", model::grouped(lib.playlists.len())),
        row(0, "Following", model::grouped(lib.following.len())),
    ];
    if !lib.likes_synced.is_empty() {
        v.push(row(0, "Likes synced", lib.likes_synced.trim_start_matches("Synced ").to_string()));
    }
    for (name, keys) in [
        ("Play / Pause", "Space"),
        ("Next / Previous", "Ctrl→  Ctrl←"),
        ("Skip ±10 seconds", "⇧Ctrl→  ⇧Ctrl←"),
        ("Like current track", "Ctrl L"),
        ("Shuffle / Repeat", "Ctrl S  Ctrl R"),
        ("Volume", "Ctrl↑  Ctrl↓"),
        ("Settings", "Ctrl ,"),
        ("Back / Forward", "Ctrl [  Ctrl ]"),
    ] {
        v.push(row(1, name, keys.to_string()));
    }
    let storage = inner.settings.storage.as_ref();
    let size = |measured: bool, bytes: u64| if measured { model::bytes(bytes) } else { "–".to_string() };
    let measured = storage.is_some_and(|i| i.measured);
    let sizes = storage.map(|i| i.sizes).unwrap_or_default();
    let downloads = storage.map_or(lib.downloads.total_bytes, |i| i.downloads_bytes);
    v.push(row(2, "Downloads", model::bytes(downloads)));
    v.push(row(2, "Artwork & waveform cache", size(measured, sizes.images)));
    v.push(row(2, "Played streams", size(measured, sizes.streams)));
    v.push(row(2, "Library database", size(measured, sizes.database)));
    v
}

/// `Pages.storage` for the folder state, the move in progress and the last error.
fn storage_view(state: &SettingsState, available: bool, ready_fallback: usize) -> crate::StorageView {
    let info = state.storage.clone().unwrap_or_default();
    crate::StorageView {
        location: s(if available { storage::tilde(&info.root, storage::home().as_deref()) } else { "–".into() }),
        reveal: s(storage::reveal_label()),
        moving: state.moving.is_some(),
        progress: state.moving.unwrap_or(0.0) as f32,
        can_default: available && !info.is_default,
        looks_wrong: available && info.looks_wrong,
        unavailable: available && !info.root_available,
        error: s(state.error.clone()),
        can_remove: if state.storage.is_some() { info.ready > 0 } else { ready_fallback > 0 },
        available,
    }
}

impl Navigator {
    /// The Autoplay setting and the sheets' reading of the settings (call once, after
    /// `new`).
    pub fn attach_prefs(&self, prefs: Arc<Prefs>) {
        let autoplay = prefs.autoplay();
        {
            let mut inner = self.0.inner.borrow_mut();
            // The searches of earlier runs (the fixture's own list stays when nothing is saved).
            if let Some(recent) = prefs.search_recent() {
                inner.recent = recent;
            }
            inner.show_playlists = prefs.show_playlists();
            // Charts reopen on the kind and genre last chosen (ChartsView's @AppStorage).
            let (kind, genre) = prefs.charts();
            if let Some(kind) = kind.as_deref().filter(|k| matches!(*k, "trending" | "buzzing")) {
                inner.charts_kind = usize::from(kind == "buzzing");
                if let Some(genre) = genre {
                    inner.charts_genre = super::build::chart_genre_index(&self.0.state.borrow().lib, &genre, kind);
                }
            }
            inner.prefs = Some(prefs.clone());
        }
        if let Some(ui) = self.0.ui.upgrade() {
            let g = ui.global::<crate::Pages>();
            g.set_autoplay(autoplay);
            g.set_skip_silence(prefs.skip_silence());
        }
    }

    /// The switch in Up Next, the full-screen player or Settings: remembered like
    /// `Player.autoplay`'s `didSet` does (`UserDefaults`).
    pub(super) fn autoplay_toggled(&self, on: bool) {
        if let Some(p) = self.0.inner.borrow().prefs.clone() {
            p.set_autoplay(on);
        }
        if let Some(player) = self.player() {
            player.set_autoplay(on);
        }
    }

    /// The Settings switch: remembered in the database, applied to the engine at once.
    pub(super) fn skip_silence_toggled(&self, on: bool) {
        if let Some(p) = self.0.inner.borrow().prefs.clone() {
            p.set_skip_silence(on);
        }
        if let Some(player) = self.player() {
            player.set_skip_silence(on);
        }
    }

    pub(super) fn session_expired(&self) -> bool {
        self.0.inner.borrow().session_expired
    }

    /// Settings… (the footer's menu, ⌘,).
    pub(super) fn open_settings(&self) {
        self.sheet(3);
        crate::scbot::check();
        self.settings_refresh();
    }

    /// Read the folder state at once, measure the sizes in the background.
    fn settings_refresh(&self) {
        let services = self.0.inner.borrow().services.clone();
        if let Some(services) = &services {
            let mut info = services.storage_state();
            // Keep the numbers of the last measurement until the new ones land.
            let old = self.0.inner.borrow().settings.storage.clone();
            if let Some(old) = old.filter(|o| o.measured) {
                info.sizes = old.sizes;
                info.measured = true;
            }
            self.0.inner.borrow_mut().settings.storage = Some(info);
            services.measure_storage();
        }
        self.show_settings();
    }

    /// Fill `Pages` from the state: Storage's section, the rows, the Account tab's status.
    pub(super) fn show_settings(&self) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let g = ui.global::<crate::Pages>();
        let inner = self.0.inner.borrow();
        let st = self.0.state.borrow();
        let available = inner.services.as_ref().is_some_and(|s| s.has_downloads());
        g.set_storage(storage_view(&inner.settings, available, st.lib.downloaded_ids().len()));
        g.set_settings(ModelRc::new(VecModel::from(rows(&inner, &st))));
        g.set_session_expired(inner.session_expired);
        g.set_account_status(s(account_status(inner.signed_in, inner.session_expired)));
    }

    /// The sheet's buttons for the folder and the caches. False: not one of these.
    pub(super) fn settings_action(&self, what: &str) -> bool {
        if what == "open-profile" {
            self.open_profile_link();
            return true;
        }
        let services = || self.0.inner.borrow().services.clone().filter(|s| s.has_downloads());
        match what {
            "change-folder" => match services() {
                Some(services) => services.pick_downloads_folder(),
                None => self.toast_error("Downloads aren't available."),
            },
            "use-default" => {
                if let Some(services) = services() {
                    let default = services.default_downloads_root();
                    self.start_move(&services, default);
                }
            }
            "show-downloads" => {
                if let Some(root) = services().and_then(|s| s.downloads_root()) {
                    self.reveal(&root);
                }
            }
            "show-library" => {
                let dir = self.0.inner.borrow().settings.storage.as_ref().map(|i| i.library_dir.clone());
                if let Some(dir) = dir.filter(|d| !d.as_os_str().is_empty()) {
                    self.reveal(&dir);
                }
            }
            "clear-images" | "clear-streams" => match self.0.inner.borrow().services.clone() {
                Some(services) if what == "clear-images" => services.clear_image_cache(),
                Some(services) => services.clear_stream_cache(),
                None => self.toast_error("Needs the app database (--db)."),
            },
            _ => return false,
        }
        true
    }

    fn reveal(&self, path: &std::path::Path) {
        if let Err(e) = system::show_in_folder(path) {
            self.toast_error(&format!("Couldn't open the folder: {e}"));
        }
    }

    fn start_move(&self, services: &Arc<Services>, to: std::path::PathBuf) {
        {
            let mut inner = self.0.inner.borrow_mut();
            inner.settings.moving = Some(0.0);
            inner.settings.error.clear();
        }
        self.show_settings();
        services.relocate_downloads(to);
    }

    /// The chooser answered (or wasn't there: the window asks for the path itself).
    pub(super) fn folder_picked(&self, picked: Picked) {
        let Some(services) = self.0.inner.borrow().services.clone().filter(|s| s.has_downloads()) else { return };
        match picked {
            Picked::Folder(path) => self.start_move(&services, path),
            Picked::Cancelled => {}
            Picked::Unavailable => {
                let root = services.downloads_root().map(|r| r.display().to_string()).unwrap_or_default();
                self.folder_dialog(&root);
            }
        }
    }

    /// The typed path of the fallback dialog.
    pub(super) fn folder_typed(&self, text: &str) {
        let path = storage::expand_tilde(text, storage::home().as_deref());
        if !path.is_absolute() {
            return self.toast_error("Enter the folder's full path.");
        }
        self.open_settings();
        let Some(services) = self.0.inner.borrow().services.clone().filter(|s| s.has_downloads()) else { return };
        self.start_move(&services, path);
    }

    pub(super) fn storage_event(&self, info: StorageInfo) {
        self.0.inner.borrow_mut().settings.storage = Some(info);
        self.show_settings();
    }

    pub(super) fn relocating_event(&self, progress: f64) {
        self.0.inner.borrow_mut().settings.moving = Some(progress);
        self.show_settings();
    }

    pub(super) fn relocated_event(&self, result: Result<std::path::PathBuf, String>) {
        {
            let mut inner = self.0.inner.borrow_mut();
            inner.settings.moving = None;
            inner.settings.error = result.err().unwrap_or_default();
        }
        self.show_settings();
    }

    /// The signed-in profile on soundcloud.com (`model.openInBrowser(me.permalinkURL)`).
    pub(super) fn open_profile_link(&self) {
        let handle = self.0.state.borrow().lib.account.as_ref().map(|a| a.handle.clone());
        self.open_link(handle.map(|h| format!("https://soundcloud.com/{h}")));
    }

    /// An entry of the account footer's menu.
    pub(super) fn account_menu_action(&self, act: menus::AccountAct) {
        use menus::AccountAct::*;
        match act {
            Profile => {
                self.0.inner.borrow_mut().router.select(Section::Profile);
                self.show();
            }
            Account => self.sheet(2),
            AddAccount => self.sheet_action("add-account"),
            OpenOnSoundCloud => self.open_profile_link(),
            Settings => self.open_settings(),
            AddScbot => {
                crate::scbot::adding();
                self.open_link(Some(crate::scbot::ADD_URL.to_string()))
            }
            Reconnect => self.sheet(1),
            SignOut => self.sheet_action("sign-out"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_account_tabs_status_line() {
        assert_eq!(account_status(true, false), "Signed in");
        assert_eq!(account_status(false, false), "Signed out");
        assert_eq!(account_status(true, true), "Session expired, reconnect to keep syncing");
    }

    #[test]
    fn the_storage_section_follows_the_folder_state() {
        let state = SettingsState {
            storage: Some(StorageInfo {
                root: "/Volumes/Music/UBC".into(),
                is_default: false,
                root_available: false,
                looks_wrong: true,
                ready: 3,
                ..Default::default()
            }),
            moving: Some(0.25),
            error: "Couldn't move downloads: boom".into(),
        };
        let v = storage_view(&state, true, 0);
        assert_eq!(v.location.as_str(), "/Volumes/Music/UBC");
        assert!(v.moving && v.can_default && v.looks_wrong && v.unavailable && v.can_remove && v.available);
        assert_eq!((v.progress, v.error.as_str()), (0.25, "Couldn't move downloads: boom"));
        // The default folder offers no "Use Default"; nothing downloaded disables Remove All.
        let state = SettingsState {
            storage: Some(StorageInfo { is_default: true, root_available: true, ..Default::default() }),
            ..Default::default()
        };
        let v = storage_view(&state, true, 5);
        assert!(!v.can_default && !v.looks_wrong && !v.unavailable && !v.can_remove && !v.moving);
        // Without the engine nothing about the folder applies.
        let v = storage_view(&SettingsState::default(), false, 0);
        assert!(!v.available && !v.can_default && v.location.as_str() == "–");
    }
}

/// Where releases (and their notes) are published.
const RELEASES: &str = "https://github.com/legend/swiftcloud/releases";
/// Where problems are reported.
const NEW_ISSUE: &str = "https://github.com/legend/swiftcloud/issues/new";

/// "macOS · Apple Silicon": where this build runs, for About and a problem report.
pub(crate) fn platform() -> String {
    let os = if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(windows) {
        "Windows"
    } else {
        "Linux"
    };
    let chip = match std::env::consts::ARCH {
        "aarch64" if cfg!(target_os = "macos") => "Apple Silicon",
        "aarch64" => "ARM64",
        "x86_64" if cfg!(target_os = "macos") => "Intel",
        "x86_64" => "x64",
        other => other,
    };
    format!("{os} · {chip}")
}

/// A query value, percent-encoded (unreserved characters stay).
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The new-issue page, its body holding the version and platform (nothing else: what
/// happened is the person's to write, and the log is theirs to attach after a look).
pub(crate) fn report_url() -> String {
    let body = format!(
        "SwiftCloud {} on {}\n\n**What happened?**\n\n\n**What did you expect?**\n\n\n\
         (If you can, attach swiftcloud.log from Help › Show Log File. It holds no passwords, \
         tokens or cookies, but it does name tracks and your account: have a look first.)",
        env!("CARGO_PKG_VERSION"),
        platform()
    );
    format!("{NEW_ISSUE}?body={}", encode(&body))
}

impl Navigator {
    /// The Settings sheet on one of its tabs.
    pub(super) fn open_settings_tab(&self, tab: i32) {
        if let Some(ui) = self.0.ui.upgrade() {
            ui.global::<crate::Pages>().set_settings_tab(tab);
        }
        self.open_settings();
    }

    /// The Account and Help menus (both menu bars) and Settings › About's buttons.
    pub(super) fn menu_action(&self, name: &str) -> bool {
        match name {
            "sync-now" => match self.services() {
                Some(s) if s.has_token() => {
                    s.sync_library();
                    self.toast("Syncing your library…");
                }
                Some(_) => self.sheet(1),
                None => self.toast("The sample library doesn't sync."),
            },
            // The person asked: the browser read runs now (it closes the browser for a
            // moment). With no Chromium browser to read, signing in again is the way.
            "renew-session" => {
                if let Some(s) = self.services() {
                    if !s.renew_session_now() {
                        self.toast_error(
                            "There's no Chrome, Brave or Edge here to renew the session from: sign in again.",
                        );
                        self.sheet(1);
                    }
                }
            }
            "switch-account" => self.sheet(2),
            "account-settings" => self.open_settings_tab(0),
            "sign-out-ask" => self.ask(Confirm::SignOut),
            "shortcuts" => self.open_settings_tab(1),
            "about" => self.open_settings_tab(3),
            "check-updates" => {
                if let Some(ui) = self.0.ui.upgrade() {
                    ui.invoke_check_updates();
                }
            }
            "apply-update" => {
                if let Some(ui) = self.0.ui.upgrade() {
                    ui.invoke_update_action();
                }
            }
            "whats-new" => self.open_link(Some(RELEASES.to_string())),
            "add-scbot" => {
                crate::scbot::adding();
                self.open_link(Some(crate::scbot::ADD_URL.to_string()))
            }
            // scbot knows someone by the official connection (a browser's session isn't one).
            "connect-official" => self.connect_official(),
            "report-problem" => self.open_link(Some(report_url())),
            "show-log" => match swiftcloud_core::applog::path() {
                Some(path) => {
                    if let Err(e) = crate::system::show_in_folder(&path) {
                        self.toast_error(&format!("Couldn't open the folder: {e}"));
                    }
                }
                None => self.toast("This window keeps no log file (only the installed app does)."),
            },
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod about_tests {
    use super::*;

    /// The report link carries the version and platform, encoded, and nothing personal.
    #[test]
    fn the_report_link_names_the_version_and_platform() {
        let url = report_url();
        assert!(url.starts_with("https://github.com/legend/swiftcloud/issues/new?body=SwiftCloud%20"), "{url}");
        assert!(url.contains(&encode(env!("CARGO_PKG_VERSION"))));
        assert!(!url.contains(' ') && !url.contains('\n'));
        assert_eq!(encode("a b/ç"), "a%20b%2F%C3%A7");
    }
}
