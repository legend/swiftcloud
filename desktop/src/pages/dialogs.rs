//! Account writes from the pages: likes, the playlist dialogs (New Playlist, Rename,
//! Delete, Add to Playlist) and the sign-in sheet's actions. The words are the SwiftUI
//! app's (`NewPlaylistSheet`, the rename alert, the delete confirmation,
//! `AddToPlaylistButton`, `AppModel.toggleLike` / `connectSoundCloud`); the work is
//! `Services` (the engine's `LikesLibrary`, `PlaylistLibrary`, `OfficialSession`).
//!
//! Likes are optimistic: the heart changes at once and `ServiceEvent::LikeFailed` puts
//! it back with the failure's toast. Playlist edits wait for the engine and then the
//! sidebar and pages read the cache again (`ServiceEvent::Library`).

use swiftcloud_core::browser;

use super::*;
use crate::services::AccountState;

/// What the open dialog (sheets 4-6) will do.
pub(super) enum Dialog {
    New {
        ids: Vec<i64>,
        album: bool,
    },
    Delete {
        id: i64,
        title: String,
    },
    /// An own track, from SoundCloud.
    DeleteTrack {
        id: i64,
        title: String,
    },
    /// Settings > Downloads folder > Change… on a machine without a folder chooser: the
    /// path is typed. `root` is the current folder.
    Folder {
        root: String,
    },
    /// Add Music Folder on a machine without a folder chooser: the path is typed.
    MusicFolder,
    /// Equalizer > Save as Preset… (EqualizerView's "Save Preset" alert).
    SavePreset,
    /// Rename… on a saved preset.
    RenamePreset {
        id: String,
        name: String,
    },
    /// Row 0 of the sheet is New Playlist…, then these.
    Pick {
        ids: Vec<i64>,
        targets: Vec<(i64, String)>,
    },
}

impl Navigator {
    /// The services for a write that needs a signed-in account, or a toast saying why
    /// not (Swift's `requireSignIn`: "Sign in to like tracks." and the sign-in sheet).
    pub(super) fn writes(&self, what: &str) -> Option<Arc<Services>> {
        let Some(services) = self.0.inner.borrow().services.clone() else {
            self.toast_error(&format!("Needs a token and the app database to {what} (--db, --token-file)."));
            return None;
        };
        if !services.has_token() {
            self.toast_error(&format!("Sign in to {what}."));
            self.sheet(1);
            return None;
        }
        Some(services)
    }

    // ------------------------------------------------------------ likes

    /// The user's like / unlike: shown at once, written by the engine, put back on a
    /// failure. Without the engine (fixture mode) it only changes the window.
    pub(super) fn user_like(&self, id: i64, liked: bool) {
        if self.0.inner.borrow().services.is_some() {
            let Some(services) = self.writes("like tracks") else { return };
            self.set_liked(id, liked);
            services.set_like(id, liked);
        } else {
            self.set_liked(id, liked);
        }
    }

    /// Like / unlike a whole playlist or album (the page's Like button; also what a card's
    /// "Add to Library" / "Remove from Library" does): shown at once, written by the engine
    /// (`PlaylistLibrary::toggle_like`, official API), put back with a toast on a failure.
    /// Swift's `AppModel.toggleLike(_ playlist:)`. Without the engine it only changes the window.
    pub fn toggle_playlist_like(&self, id: i64) {
        let liked = !self.0.inner.borrow().liked_playlists.contains(&id);
        if self.0.inner.borrow().services.is_none() {
            return self.set_playlist_liked(id, liked);
        }
        let Some(services) = self.writes("like playlists") else { return };
        let urn = self.0.state.borrow().lib.playlist(id).and_then(|p| p.urn.clone());
        self.set_playlist_liked(id, liked);
        services.set_playlist_like(id, urn, liked);
    }

    /// The window's idea of "liked": the heart, and the Playlists / Albums pages' Liked chip.
    pub(super) fn set_playlist_liked(&self, id: i64, liked: bool) {
        {
            let mut inner = self.0.inner.borrow_mut();
            if liked {
                inner.liked_playlists.insert(id);
            } else {
                inner.liked_playlists.remove(&id);
            }
        }
        self.show();
    }

    // ------------------------------------------------------------ dialogs

    pub(super) fn set_dialog(&self, dialog: Dialog, title: &str, note: &str) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let g = ui.global::<crate::Pages>();
        let (field, ok, placeholder, private, destructive) = match &dialog {
            Dialog::New { album: true, .. } => ("", "Create", "Album title", true, false),
            Dialog::New { .. } => ("", "Create", "Playlist title", true, false),
            Dialog::Delete { id, .. } if self.is_album(*id) => ("", "Delete Album", "", false, true),
            Dialog::Delete { .. } => ("", "Delete Playlist", "", false, true),
            Dialog::DeleteTrack { .. } => ("", "Delete Track", "", false, true),
            Dialog::Folder { root } => (root.as_str(), "Move Downloads Here", "/path/to/folder", false, false),
            Dialog::MusicFolder => ("", "Add Folder", "/path/to/music", false, false),
            Dialog::SavePreset => ("", "Save", "Name", false, false),
            Dialog::RenamePreset { name, .. } => (name.as_str(), "Rename", "Name", false, false),
            Dialog::Pick { .. } => ("", "", "", false, false),
        };
        g.set_dialog_title(s(title));
        g.set_dialog_note(s(note));
        g.set_dialog_field(s(field));
        g.set_dialog_ok(s(ok));
        g.set_dialog_placeholder(s(placeholder));
        g.set_dialog_private_option(private);
        g.set_dialog_destructive(destructive);
        let choices: Vec<SharedString> = match &dialog {
            Dialog::Pick { targets, .. } => {
                let st = self.0.state.borrow();
                std::iter::once(s("New Playlist…"))
                    .chain(targets.iter().map(|(id, title)| {
                        let n = st.lib.playlist(*id).map_or(0, |p| p.count());
                        s(format!("{title} · {}", model::plural(n, "track")))
                    }))
                    .collect()
            }
            _ => Vec::new(),
        };
        g.set_dialog_choices(ModelRc::new(VecModel::from(choices)));
        self.0.inner.borrow_mut().dialog = Some(dialog);
        g.set_sheet(match self.0.inner.borrow().dialog {
            Some(
                Dialog::New { .. }
                | Dialog::Folder { .. }
                | Dialog::MusicFolder
                | Dialog::SavePreset
                | Dialog::RenamePreset { .. },
            ) => 4,
            Some(Dialog::Delete { .. } | Dialog::DeleteTrack { .. }) => 5,
            _ => 6,
        });
    }

    fn track_title(&self, id: i64) -> String {
        self.0.state.borrow().lib.track(id).map(|t| t.title.clone()).unwrap_or_default()
    }

    /// "With “Song”" / "With 3 tracks" under the New Playlist title.
    fn seed_note(&self, ids: &[i64]) -> String {
        match ids {
            [] => String::new(),
            [one] => format!("With “{}”", self.track_title(*one)),
            many => format!("With {} tracks", many.len()),
        }
    }

    /// New Playlist…, optionally seeded with tracks (the sidebar plus, the Playlists page,
    /// "Add to Playlist" → New Playlist…).
    pub(super) fn new_playlist(&self, ids: Vec<i64>) {
        if self.writes("create playlists").is_none() {
            return;
        }
        let note = self.seed_note(&ids);
        self.set_dialog(Dialog::New { ids, album: false }, "New Playlist", &note);
    }

    /// New Album… (the Albums page). Empty: tracks are added to it as to a playlist.
    pub(super) fn new_album(&self) {
        if self.writes("create albums").is_some() {
            let note = "Add your tracks to it afterwards, as to a playlist.";
            self.set_dialog(Dialog::New { ids: Vec::new(), album: true }, "New Album", note);
        }
    }

    fn is_album(&self, id: i64) -> bool {
        self.0.state.borrow().lib.playlist(id).is_some_and(|p| p.album)
    }

    /// Change… without a system chooser: ask for the folder's path.
    pub(super) fn folder_dialog(&self, root: &str) {
        self.set_dialog(
            Dialog::Folder { root: root.to_string() },
            "Downloads Folder",
            "Choose where SwiftCloud keeps downloads. Everything already downloaded moves there.",
        );
    }

    /// Add Folder without a system chooser: ask for the folder's path.
    pub(super) fn music_folder_dialog(&self) {
        self.set_dialog(Dialog::MusicFolder, "Add Music Folder", "Choose a folder of music to add to SwiftCloud.");
    }

    /// Add to Playlist: your playlists, or a new one.
    pub fn add_to_playlist(&self, ids: Vec<i64>) {
        if ids.is_empty() {
            return;
        }
        if self.writes("add to playlists").is_none() {
            return;
        }
        let targets: Vec<(i64, String)> = {
            let st = self.0.state.borrow();
            st.lib.playlists.iter().filter(|p| !p.system).map(|p| (p.id, p.title.clone())).collect()
        };
        let note = match ids.len() {
            1 => format!("“{}”", self.track_title(ids[0])),
            n => model::plural(n, "track"),
        };
        self.set_dialog(Dialog::Pick { ids, targets }, "Add to Playlist", &note);
    }

    /// The tracks ticked on the page, in list order; with local files where they can go too.
    pub(super) fn picked(&self, local: bool) -> Vec<i64> {
        let inner = self.0.inner.borrow();
        let mut seen = HashSet::new();
        ["main", "side", "extra"]
            .iter()
            .filter_map(|name| inner.lists.get(name))
            .flat_map(|l| l.tracks.iter())
            .filter(|t| (local || !t.local) && inner.picks.contains(&t.id) && seen.insert(t.id))
            .map(|t| t.id)
            .collect()
    }

    pub(super) fn current_playlist(&self) -> Option<model::Playlist> {
        let id = match self.0.inner.borrow().router.page() {
            Page::Pushed(Route::Playlist(id)) | Page::Root(Section::Playlist(id)) => id,
            _ => return None,
        };
        self.0.state.borrow().lib.playlist(id).cloned()
    }

    /// Delete Playlist… (the page's ⋯, a card's or sidebar row's menu): only asks; the
    /// dialog's button deletes.
    pub(super) fn delete_dialog(&self, id: i64) {
        if self.writes("edit playlists").is_some() {
            self.ask_delete(id);
        }
    }

    pub(super) fn ask_delete(&self, id: i64) {
        let title = {
            let st = self.0.state.borrow();
            let Some(p) = st.lib.playlist(id).filter(|p| st.lib.owns(p)) else { return };
            p.title.clone()
        };
        let question = format!("Delete “{title}”?");
        self.set_dialog(Dialog::Delete { id, title }, &question, "This deletes it from your SoundCloud account.");
    }

    pub(super) fn toggle_privacy(&self) {
        let Some(p) = self.current_playlist() else { return };
        if let Some(services) = self.writes("edit playlists") {
            services.set_playlist_private(p.id, p.public);
        }
    }

    pub(super) fn remove_from_playlist(&self, track: i64) {
        let Some(p) = self.current_playlist() else { return };
        if let Some(services) = self.writes("edit playlists") {
            services.remove_from_playlist(track, p.id);
        }
    }

    /// A row of the own playlist's page was dragged to `gap` (counted before the move). The
    /// page shows the new order at once; the engine writes it (through `PlaylistLibrary`,
    /// which keeps the 500-track parts straight) and the library is read back, which also
    /// puts the old order back, with the failure's toast, when the write fails.
    pub(super) fn reorder_list(&self, list: &str, from: usize, gap: usize) {
        let Some(p) = self.current_playlist().filter(|_| list == "main") else { return };
        let shown: Vec<i64> = {
            let inner = self.0.inner.borrow();
            match inner.lists.get("main") {
                Some(l) if inner.sort == 0 && inner.filter.is_empty() => l.tracks.iter().map(|t| t.id).collect(),
                _ => return,
            }
        };
        // Local files stay after SoundCloud's tracks, and among themselves as they were added.
        let remote: Vec<i64> = shown.iter().copied().filter(|id| p.track_ids.contains(id)).collect();
        if from >= remote.len() {
            return;
        }
        let gap = gap.min(remote.len());
        let Some(order) = crate::reorder::reorder_visible(&p.track_ids, &remote, from, gap) else { return };
        // Fixture mode (no engine) only changes the window; otherwise it needs the account.
        let services = if self.0.inner.borrow().services.is_some() {
            match self.writes("edit playlists") {
                Some(services) => Some(services),
                None => return,
            }
        } else {
            None
        };
        {
            let mut st = self.0.state.borrow_mut();
            if let Some(own) = st.lib.playlists.iter_mut().find(|q| q.id == p.id) {
                own.track_ids = order.clone();
            }
        }
        self.show();
        if let Some(services) = services {
            services.reorder_playlist(p.id, order);
        }
    }

    fn close_dialog(&self) -> Option<Dialog> {
        self.sheet(0);
        self.0.inner.borrow_mut().dialog.take()
    }

    fn clear_picks(&self) {
        self.0.inner.borrow_mut().picks.clear();
        self.0.state.borrow_mut().picked.iter_mut().for_each(|p| *p = false);
        if let Some(ui) = self.0.ui.upgrade() {
            ui.global::<crate::Pages>().set_picked_count(0);
        }
        self.show();
    }

    /// Create / Rename / Delete pressed (or Return in the field).
    pub fn dialog_submit(&self, text: &str, private: bool) {
        let title = text.trim();
        let confirming =
            matches!(self.0.inner.borrow().dialog, Some(Dialog::Delete { .. } | Dialog::DeleteTrack { .. }));
        // Swift disables Create / ignores an empty title; the sheet stays open.
        if title.is_empty() && !confirming {
            return;
        }
        let Some(dialog) = self.close_dialog() else { return };
        if let Dialog::Folder { .. } = dialog {
            return self.folder_typed(title);
        }
        match dialog {
            // The equalizer's own presets: no account involved.
            Dialog::SavePreset => {
                self.eq(|e| e.save(title));
                self.show();
                self.toast(&format!("Saved “{title}”"));
            }
            Dialog::RenamePreset { id, .. } => {
                self.eq(|e| e.rename(&id, title));
                self.show();
            }
            Dialog::MusicFolder => self.music_folder_typed(title),
            Dialog::DeleteTrack { id, title } => {
                if let Some(services) = self.writes("delete tracks") {
                    services.delete_track(id, title);
                }
            }
            other => self.playlist_dialog_submit(other, title, private),
        }
    }

    fn playlist_dialog_submit(&self, dialog: Dialog, title: &str, private: bool) {
        let Some(services) = self.writes("edit playlists") else { return };
        match dialog {
            Dialog::New { ids, album } => {
                services.create_playlist(title.to_string(), private, ids, album);
                self.clear_picks();
            }
            Dialog::Delete { id, title } => services.delete_playlist(id, title),
            Dialog::Pick { .. }
            | Dialog::DeleteTrack { .. }
            | Dialog::Folder { .. }
            | Dialog::MusicFolder
            | Dialog::SavePreset
            | Dialog::RenamePreset { .. } => {}
        }
    }

    /// A row of the Add to Playlist sheet.
    pub fn dialog_pick(&self, i: usize) {
        let Some(Dialog::Pick { ids, targets }) = self.close_dialog() else { return };
        if i == 0 {
            return self.new_playlist(ids);
        }
        let Some((id, title)) = targets.get(i - 1).cloned() else { return };
        if let Some(services) = self.writes("add to playlists") {
            services.add_to_playlist(ids, id, title);
            self.clear_picks();
        }
    }

    // ------------------------------------------------------------ account

    /// Sign-in / connection changed: the sheets and the sidebar follow.
    pub(super) fn account_changed(&self) {
        let Some(services) = self.0.inner.borrow().services.clone() else { return };
        let state = services.account_state();
        let Some(ui) = self.0.ui.upgrade() else { return };
        let g = ui.global::<crate::Pages>();
        let was_signed_in = self.0.inner.borrow().signed_in;
        self.set_account_state(&g, &state);
        // Swift closes the sign-in sheet once the session is in (didSignIn).
        if state.signed_in && !was_signed_in && g.get_sheet() == 1 {
            g.set_sheet(0);
        }
        if state.signed_in != was_signed_in {
            if state.signed_in {
                // The account's first sync follows: Liked Tracks waits for it.
                self.0.state.borrow_mut().likes.reset();
            }
            self.forget_remote();
            self.show();
        }
    }

    pub(super) fn set_account_state(&self, g: &crate::Pages, state: &AccountState) {
        g.set_official_connected(state.official_connected);
        g.set_official_name(s(state.official_name.clone()));
        g.set_official_connecting(state.connecting);
        g.set_official_reading(state.reading);
        g.set_signed_in(state.signed_in);
        g.set_session_expired(state.expired);
        g.set_account_status(s(super::settings::account_status(state.signed_in, state.expired)));
        self.0.inner.borrow_mut().session_expired = state.expired;
        let busy = state
            .importing
            .and_then(|k| browser::installed(&browser::Locations::system()).iter().position(|b| *b == k));
        g.set_browser_busy(busy.map_or(-1, |i| i as i32));
        g.set_token_busy(state.token_busy);
        g.set_switching(state.switching);
        g.set_signin_error(s(state.error.clone().unwrap_or_default()));
        g.set_signin_error_privacy(state.error_privacy);
        g.set_official_error(s(state.official_error.clone().unwrap_or_default()));
        g.set_official_note(s(state.official_note.clone().unwrap_or_default()));
        self.0.inner.borrow_mut().signed_in = state.signed_in;
    }

    /// The sign-in sheet's rows: the browsers installed here (Swift shows only those).
    pub(super) fn set_browsers(&self, g: &crate::Pages) {
        let names: Vec<SharedString> =
            browser::installed(&browser::Locations::system()).iter().map(|b| s(b.display_name())).collect();
        g.set_browsers(ModelRc::new(VecModel::from(names)));
        g.set_browser_note(s(browser_note()));
    }

    /// A remembered account was removed. A sign-out (the signed-in one, and no other could
    /// take over) lands on Home with the account sheet when other accounts remain (one
    /// click to switch to them), else the sign-in sheet. Otherwise the open sheet stays.
    pub(super) fn account_removed(&self, signed_out: bool, others_left: bool) {
        if signed_out {
            self.0.inner.borrow_mut().router.select(Section::Home);
            self.sheet(if others_left { 2 } else { 1 });
        }
        self.show();
    }

    /// The sheets' buttons that touch the account. False: not one of these.
    pub(super) fn account_action(&self, what: &str) -> bool {
        let (name, arg) = what.split_once(':').unwrap_or((what, ""));
        if !matches!(
            name,
            "connect"
                | "disconnect"
                | "token"
                | "callback"
                | "sign-out"
                | "browser"
                | "sync"
                | "switch"
                | "forget"
                | "signin-opened"
                | "signin-cancel"
                | "privacy-settings"
        ) {
            return false;
        }
        if name == "privacy-settings" {
            // The pane macOS keeps for what no prompt covers (see `swiftcloud_core::browser`).
            if let Err(e) = crate::signin::open_privacy_settings() {
                self.toast_error(&format!("Couldn't open System Settings: {e}"));
            }
            return true;
        }
        let Some(services) = self.0.inner.borrow().services.clone() else {
            // Fixture mode: signing out only changes the window (the caller does).
            if name == "sign-out" {
                return false;
            }
            if name == "signin-opened" || name == "signin-cancel" {
                return true;
            }
            self.toast_error("Signing in needs the app database (--db).");
            return true;
        };
        match name {
            "signin-opened" => {
                services.clear_signin_error();
                if let Some(ui) = self.0.ui.upgrade() {
                    self.set_account_state(&ui.global::<crate::Pages>(), &services.account_state());
                }
            }
            "signin-cancel" => services.cancel_signin(),
            // "connect:add": the sign-in sheet adding an account — authorize another one.
            "connect" => services.connect(arg == "add"),
            "disconnect" => services.disconnect(),
            "token" => {
                if !arg.trim().is_empty() {
                    services.sign_in_with_token(arg.to_string());
                }
            }
            "callback" => {
                if crate::signin::is_callback(arg.trim()) {
                    services.handle_callback(arg.trim().to_string());
                } else {
                    self.toast_error("That isn't the swiftcloud:// link from the SoundCloud page.");
                }
            }
            "sign-out" => {
                self.sheet(0);
                services.sign_out();
            }
            "browser" => {
                let kinds = browser::installed(&browser::Locations::system());
                if let Some(kind) = arg.parse::<usize>().ok().and_then(|i| kinds.get(i)) {
                    services.import_browser(*kind);
                }
            }
            "switch" | "forget" => {
                let (id, active) = {
                    let st = self.0.state.borrow();
                    let id = arg.parse::<usize>().ok().and_then(|i| st.lib.accounts.get(i)).and_then(|a| a.user_id);
                    (id, st.lib.account.as_ref().and_then(|a| a.user_id))
                };
                match (name, id) {
                    // Clicking the account you're on does nothing (AccountRow).
                    ("switch", Some(id)) if Some(id) != active => services.switch_account(id),
                    ("forget", Some(id)) => services.forget_account(id),
                    _ => {}
                }
            }
            _ => {
                self.toast("Syncing likes…");
                services.resync_likes();
            }
        }
        true
    }

    /// The official API's sign-in, in the browser.
    pub(super) fn connect_official(&self) {
        let services = self.0.inner.borrow().services.clone();
        if let Some(services) = services {
            services.connect(false);
            // Where the connection's progress shows: the account sheet's button
            // for the signed-in account, the sign-in sheet otherwise.
            let state = services.account_state();
            self.sheet(if state.signed_in && !state.expired { 2 } else { 1 });
        }
    }

    /// The toast's button ("Connect", "Open on SoundCloud").
    pub fn toast_action(&self) {
        if let Some(ui) = self.0.ui.upgrade() {
            ui.set_toast_text("".into());
            ui.set_toast_button("".into());
        }
        let what = self.0.inner.borrow_mut().toast_do.take().unwrap_or(ToastDo::Connect);
        match what {
            ToastDo::Connect => self.connect_official(),
            ToastDo::Open(url) => self.open_link(Some(url)),
            ToastDo::ReadBrowser(fallback) => {
                if let Some(services) = self.0.inner.borrow().services.clone() {
                    services.read_browser_session(fallback);
                }
            }
        }
    }

    /// The playlist is gone: leave its page (Swift: back, or the Playlists list).
    pub(super) fn playlist_gone(&self, id: i64) {
        let moved = {
            let mut inner = self.0.inner.borrow_mut();
            match inner.router.page() {
                Page::Pushed(Route::Playlist(p)) if p == id => inner.router.back(),
                Page::Root(Section::Playlist(p)) if p == id => {
                    inner.router.select(Section::Playlists);
                    true
                }
                _ => false,
            }
        };
        if moved {
            self.show();
        }
    }
}

/// The sign-in sheet's line under the browser rows (SignInView's caption on the Mac).
fn browser_note() -> &'static str {
    if cfg!(target_os = "macos") {
        "Only soundcloud.com cookies are read. For Chrome, Brave, Edge, Arc and Vivaldi, macOS asks once to let \
         SwiftCloud use the browser's “Safe Storage” key. Choose Allow."
    } else if cfg!(windows) {
        "Only soundcloud.com cookies are read. Chromium browsers keep them encrypted with a key Windows stores \
         for your user account."
    } else {
        "Only soundcloud.com cookies are read. Chromium browsers keep them encrypted with a key from your system \
         keyring; you may be asked to unlock it once."
    }
}
