//! Row menus. A track row's "⋯" button and its right-click open the same
//! `TrackMenuPopup` (ui/pages/parts.slint); `TrackMenu::entries` is that popup's entry list
//! in Rust, so a picked index is turned into an action by the one place that knows the
//! order (the Slint list must stay in step: `track_menu_matches_the_popup` reads it).
//!
//! Playlist and user cards, sidebar playlists and Up Next rows are built here, when the
//! menu opens (`Navigator::context_prepare`): what they offer depends on the item, and
//! the picked index maps to an `Act` stored with the entries. The entries are the Mac
//! app's (`TrackMenu`, `PlaylistMenu`, the user card's menu, the Up Next row's menu).

use super::*;

/// What a track menu entry does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackAction {
    Play,
    PlayNext,
    AddToQueue,
    /// Start Station: the track, then tracks related to it.
    StartStation,
    ToggleLike,
    /// Repost, or Remove Repost for a reposted track.
    ToggleRepost,
    AddToPlaylist,
    GoToTrack,
    GoToArtist,
    CopyLink,
    OpenOnSoundCloud,
    /// Open in Files: reveal a downloaded track's file (an empty entry when it isn't).
    OpenInFiles,
    /// Download, or Remove Download for a downloaded track.
    Download,
    RemoveFromPlaylist,
    /// An own track: its edit sheet, and deleting it from SoundCloud.
    Edit,
    Delete,
    /// A local file: reveal it in the file manager.
    ShowInFolder,
}

/// A menu entry; `None` is a separator (drawn from "-").
pub type Entry<A> = (String, Option<A>);

pub(super) fn item<A>(label: impl Into<String>, act: A) -> Entry<A> {
    (label.into(), Some(act))
}

pub(super) fn sep<A>() -> Entry<A> {
    ("-".into(), None)
}

/// What decides a track menu's entries.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackMenu {
    /// A file from Local Files: it can only be played and queued.
    pub local: bool,
    pub liked: bool,
    pub reposted: bool,
    pub downloaded: bool,
    /// The engine can download (the offline store exists).
    pub downloads: bool,
    /// The own playlist the list is: adds "Remove from “…”".
    pub remove_from: Option<String>,
    /// The signed-in account's track: adds Edit Track… and Delete Track….
    pub own: bool,
}

impl TrackMenu {
    /// The entries in TrackMenuPopup's order. `play` leads with "Play" (the Up Next row
    /// has its own "Play Now").
    pub fn entries(&self, play: bool) -> Vec<Entry<TrackAction>> {
        use TrackAction::*;
        let mut v = Vec::new();
        if play {
            v.push(item("Play", Play));
        }
        v.push(item("Play Next", PlayNext));
        v.push(item("Add to Queue", AddToQueue));
        if self.local {
            // `TrackMenu` for a local file: play and queue, then "Show in Finder".
            // It can't go to SoundCloud: a playlist keeps it on this computer (`local_rows`).
            v.extend([sep(), item("Add to Playlist…", AddToPlaylist)]);
            if let Some(playlist) = &self.remove_from {
                v.push(item(format!("Remove from “{playlist}”"), RemoveFromPlaylist));
            }
            v.extend([sep(), item(crate::storage::reveal_label(), ShowInFolder)]);
            return v;
        }
        v.push(item("Start Station", StartStation));
        v.extend([
            sep(),
            item(if self.liked { "Unlike" } else { "Like" }, ToggleLike),
            item(if self.reposted { "Remove Repost" } else { "Repost" }, ToggleRepost),
            item("Add to Playlist…", AddToPlaylist),
            sep(),
            item("Go to Track", GoToTrack),
            item("Go to Artist", GoToArtist),
            sep(),
            item("Copy Link", CopyLink),
            item("Open on SoundCloud", OpenOnSoundCloud),
        ]);
        if self.downloads {
            // The entry keeps its slot even when there is no file (MenuCard skips empty
            // entries): the popup builds the same list and passes the index back.
            v.push(item(if self.downloaded { crate::storage::reveal_label() } else { "" }, OpenInFiles));
            v.push(sep());
            v.push(item(if self.downloaded { "Remove Download" } else { "Download" }, Download));
        }
        if let Some(playlist) = &self.remove_from {
            v.push(sep());
            v.push(item(format!("Remove from “{playlist}”"), RemoveFromPlaylist));
        }
        if self.own {
            v.extend([sep(), item("Edit Track…", Edit), item("Delete Track…", Delete)]);
        }
        v
    }

    /// The action of entry `index` (row menus: "Play" leads).
    pub fn action(&self, index: usize, play: bool) -> Option<TrackAction> {
        self.entries(play).get(index).and_then(|(_, a)| *a)
    }
}

/// What the right-click menu of a saved equalizer preset does (EqualizerView.presetChips).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetAct {
    Rename,
    UpdateWithCurrent,
    Delete,
}

/// The entries of a saved preset's menu: Rename…, Update with Current Sound, Delete.
pub fn preset_entries(id: &str) -> Vec<Entry<Act>> {
    vec![
        item("Rename…", Act::Preset(PresetAct::Rename, id.to_string())),
        item("Update with Current Sound", Act::Preset(PresetAct::UpdateWithCurrent, id.to_string())),
        sep(),
        item("Delete", Act::Preset(PresetAct::Delete, id.to_string())),
    ]
}

/// What an entry of the menu of several selected tracks does (`selection.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TracksAction {
    PlayNext,
    AddToQueue,
    LikeAll,
    AddToPlaylist,
    Download,
    RemoveDownload,
}

/// What a context-menu entry does (stored with the open menu).
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Track(TrackAction, i64),
    /// Several selected tracks (their ids).
    Tracks(TracksAction, Vec<i64>),
    /// Play a list from a row (the first selected).
    PlayRow(String, usize),
    /// Play a playlist (shuffled or not).
    PlaylistPlay(i64, bool),
    /// Play Next (true) / Add to Queue (false) with the playlist's tracks.
    PlaylistQueue(i64, bool),
    PlaylistLibrary(i64),
    /// Repost, or remove the repost of, a playlist.
    PlaylistRepost(i64),
    /// Download the tracks of a playlist.
    PlaylistDownload(i64),
    /// Delete an own playlist (asks first).
    PlaylistDelete(i64),
    /// Open a page (`user:<id>`).
    Open(String),
    /// Copy Link / Open on SoundCloud with the page's address (none: nothing to do).
    CopyLink(Option<String>),
    OpenLink(Option<String>),
    /// A saved equalizer preset's menu (its id).
    Preset(PresetAct, String),
    /// A comment's context menu (its id).
    CopyComment(i64),
    DeleteComment(i64),
    Follow(i64),
    QueuePlayNow(usize),
    QueueRemove(usize),
    /// The account footer's right-click menu.
    Account(AccountAct),
}

impl Act {
    /// Shown red in the menu.
    fn destructive(&self) -> bool {
        matches!(self, Act::PlaylistDelete(_) | Act::Preset(PresetAct::Delete, _) | Act::Track(TrackAction::Delete, _))
    }
}

/// The index of the entry shown red, -1 for none.
fn destructive_entry(entries: &[Entry<Act>]) -> i32 {
    entries.iter().position(|(_, a)| a.as_ref().is_some_and(Act::destructive)).map_or(-1, |i| i as i32)
}

/// What the account footer's menu does (Sidebar.swift's AccountFooter context menu).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountAct {
    Profile,
    Account,
    AddAccount,
    OpenOnSoundCloud,
    Settings,
    AddScbot,
    Reconnect,
    SignOut,
}

/// What decides a playlist menu's entries (`PlaylistMenu`).
#[derive(Clone, Debug, PartialEq)]
pub struct PlaylistMenu {
    pub id: i64,
    pub album: bool,
    pub own: bool,
    /// Own, and not a continuation part of another playlist.
    pub deletable: bool,
    pub system: bool,
    /// In the library (liked), for Add to / Remove from Library.
    pub in_library: bool,
    pub reposted: bool,
    pub downloads: bool,
    /// The owner to "Go to": (user id, name); none for system playlists.
    pub owner: Option<(i64, String)>,
    /// The playlist's page on soundcloud.com.
    pub permalink: Option<String>,
}

/// Groups separated by dividers, empty ones dropped.
fn grouped<A>(groups: Vec<Vec<Entry<A>>>) -> Vec<Entry<A>> {
    let mut v = Vec::new();
    for g in groups.into_iter().filter(|g| !g.is_empty()) {
        if !v.is_empty() {
            v.push(sep());
        }
        v.extend(g);
    }
    v
}

impl PlaylistMenu {
    pub fn entries(&self) -> Vec<Entry<Act>> {
        let id = self.id;
        let mut library = Vec::new();
        if !self.own {
            library.push(item(
                if self.in_library { "Remove from Library" } else { "Add to Library" },
                Act::PlaylistLibrary(id),
            ));
        }
        if !self.system {
            library.push(item(if self.reposted { "Remove Repost" } else { "Repost" }, Act::PlaylistRepost(id)));
        }
        if self.downloads {
            library.push(item("Download", Act::PlaylistDownload(id)));
        }
        let mut links = Vec::new();
        if let Some((user, name)) = &self.owner {
            links.push(item(format!("Go to {name}"), Act::Open(format!("user:{user}"))));
        }
        links.push(item("Copy Link", Act::CopyLink(self.permalink.clone())));
        links.push(item("Open on SoundCloud", Act::OpenLink(self.permalink.clone())));
        grouped(vec![
            vec![
                item("Play", Act::PlaylistPlay(id, false)),
                item("Shuffle", Act::PlaylistPlay(id, true)),
                item("Play Next", Act::PlaylistQueue(id, true)),
                item("Add to Queue", Act::PlaylistQueue(id, false)),
            ],
            library,
            links,
            if self.deletable {
                vec![item(if self.album { "Delete Album…" } else { "Delete Playlist…" }, Act::PlaylistDelete(id))]
            } else {
                Vec::new()
            },
        ])
    }
}

/// The user card's menu: Follow / Unfollow, Copy Link, Open on SoundCloud.
pub fn user_entries(id: i64, following: bool, permalink: Option<String>) -> Vec<Entry<Act>> {
    vec![
        item(if following { "Unfollow" } else { "Follow" }, Act::Follow(id)),
        item("Copy Link", Act::CopyLink(permalink.clone())),
        item("Open on SoundCloud", Act::OpenLink(permalink)),
    ]
}

/// A comment's right-click menu: Copy Text, and Delete Comment for your own.
pub fn comment_entries(id: i64, mine: bool) -> Vec<Entry<Act>> {
    let mut v = vec![item("Copy Text", Act::CopyComment(id))];
    if mine {
        v.push(item("Delete Comment", Act::DeleteComment(id)));
    }
    v
}

/// The account footer's right-click menu: Your Profile, Account…, Add Account…, Open on
/// SoundCloud, Settings… (and Reconnect… once the session expired), Add scbot to Discord…,
/// Sign Out.
pub fn account_entries(expired: bool) -> Vec<Entry<Act>> {
    use AccountAct::*;
    let mut settings = vec![item("Settings…", Act::Account(Settings))];
    if expired {
        settings.push(item("Reconnect…", Act::Account(Reconnect)));
    }
    settings.push(item("Add scbot to Discord…", Act::Account(AddScbot)));
    grouped(vec![
        vec![
            item("Your Profile", Act::Account(Profile)),
            item("Account…", Act::Account(Account)),
            item("Add Account…", Act::Account(AddAccount)),
            item("Open on SoundCloud", Act::Account(OpenOnSoundCloud)),
        ],
        settings,
        vec![item("Sign Out", Act::Account(SignOut))],
    ])
}

/// An Up Next row: Play Now, Remove from Queue, then the track menu without its "Play".
pub fn queue_entries(position: usize, id: i64, menu: &TrackMenu) -> Vec<Entry<Act>> {
    let mut v = vec![
        item("Play Now", Act::QueuePlayNow(position)),
        item("Remove from Queue", Act::QueueRemove(position)),
        sep(),
    ];
    v.extend(menu.entries(false).into_iter().map(|(label, a)| (label, a.map(|a| Act::Track(a, id)))));
    v
}

/// The ⋯ menu of the full-screen player: the track menu for the playing track (it is
/// playing: no "Play").
pub fn now_entries(id: i64, menu: &TrackMenu) -> Vec<Entry<Act>> {
    menu.entries(false).into_iter().map(|(label, a)| (label, a.map(|a| Act::Track(a, id)))).collect()
}

/// The ⋯ menu of a track page: the track menu without "Play" (the page has its own button).
pub fn page_entries(id: i64, menu: &TrackMenu) -> Vec<Entry<Act>> {
    now_entries(id, menu)
}

/// The same entries of a track card (Home's cards): "Play" plays the card.
pub fn track_card_entries(id: i64, menu: &TrackMenu) -> Vec<Entry<Act>> {
    menu.entries(true).into_iter().map(|(label, a)| (label, a.map(|a| Act::Track(a, id)))).collect()
}

impl Navigator {
    fn track_menu_for(&self, list: &str, t: &Track) -> TrackMenu {
        let ui = self.0.ui.upgrade();
        let pages = ui.as_ref().map(|ui| ui.global::<crate::Pages>());
        let downloads = pages.as_ref().is_some_and(|g| g.get_downloads_enabled());
        // Only the page's main list is the own playlist's (TrackListView).
        let remove_from = pages
            .as_ref()
            .filter(|_| list == "main")
            .map(|g| g.get_remove_from().to_string())
            .filter(|p| !p.is_empty());
        TrackMenu {
            local: t.local,
            liked: self.0.state.borrow().liked.contains(&t.id),
            reposted: self.0.state.borrow().reposted.contains(&t.id),
            downloaded: t.downloaded,
            downloads,
            remove_from,
            own: self.own_track(t),
        }
    }

    /// TrackMenuPopup's whole list for a row with an own track or a local file; empty for
    /// other rows.
    pub(super) fn own_entries(&self, list: &str, i: i32) -> ModelRc<SharedString> {
        let t = usize::try_from(i).ok().and_then(|i| self.menu_track(list, i)).filter(|t| t.local || self.own_track(t));
        let entries = t.map(|t| self.track_menu_for(list, &t).entries(true)).unwrap_or_default();
        ModelRc::new(VecModel::from(entries.into_iter().map(|(label, _)| s(label)).collect::<Vec<_>>()))
    }

    /// A track of the page's lists, or of Liked Tracks ("likes").
    fn menu_track(&self, list: &str, i: usize) -> Option<Track> {
        if list == "likes" {
            let st = self.0.state.borrow();
            return st.lib_index(i).and_then(|k| st.lib.tracks.get(k)).cloned();
        }
        self.list_track(list, i)
    }

    /// Row ⋯ / right-click menu entry `entry` of `list`'s row `i` (TrackMenuPopup).
    pub(super) fn track_menu(&self, list: &str, i: usize, entry: i32) {
        let Some(t) = self.menu_track(list, i) else { return };
        let menu = self.track_menu_for(list, &t);
        let Some(action) = usize::try_from(entry).ok().and_then(|e| menu.action(e, true)) else { return };
        if action == TrackAction::Play {
            return if list == "likes" { self.play_likes(Some(i), None) } else { self.play_list(list, Some(i), None) };
        }
        self.track_action(action, t);
    }

    /// What a track menu entry does to `t` (everything but Play, which depends on where
    /// the track is listed).
    fn track_action(&self, action: TrackAction, t: Track) {
        match action {
            TrackAction::Play => {}
            TrackAction::PlayNext => self.enqueue(vec![t], true),
            TrackAction::AddToQueue => self.enqueue(vec![t], false),
            TrackAction::StartStation => self.start_station(t),
            TrackAction::ToggleLike => self.toggle_like(t.id),
            TrackAction::ToggleRepost => self.repost_track(t.id),
            TrackAction::AddToPlaylist => self.add_to_playlist(vec![t.id]),
            TrackAction::GoToTrack => self.open(&format!("track:{}", t.id)),
            TrackAction::GoToArtist => {
                if let Some(u) = t.user_id {
                    self.open(&format!("user:{u}"));
                }
            }
            TrackAction::CopyLink => self.copy_link(t.permalink.clone()),
            TrackAction::OpenOnSoundCloud => self.open_link(t.permalink.clone()),
            TrackAction::OpenInFiles => self.show_downloaded_file(t.id),
            TrackAction::Download => match self.services().filter(|s| s.has_downloads()) {
                Some(services) if t.downloaded => self.remove_downloads(&services, vec![t.id]),
                Some(_) => self.download_ids(vec![t.id]),
                None => self.toast_error("Sign in to download."),
            },
            TrackAction::RemoveFromPlaylist => self.remove_from_playlist(t.id),
            TrackAction::Edit => self.edit_track(t.id),
            TrackAction::Delete => self.delete_track_dialog(t.id),
            TrackAction::ShowInFolder => self.show_local_file(&t),
        }
    }

    /// Reveal a local file (its `permalink` is the file's URL, as `permalinkURL` is in Swift).
    fn show_local_file(&self, t: &Track) {
        let Some(path) = t.permalink.as_deref().and_then(swiftcloud_core::local_tracks::path_from_file_url_native)
        else {
            return;
        };
        if let Err(e) = crate::system::show_in_folder(std::path::Path::new(&path)) {
            self.toast_error(&format!("Couldn't open the folder: {e}"));
        }
    }

    /// Reveal a downloaded track's file under the downloads root.
    fn show_downloaded_file(&self, id: i64) {
        let Some(path) = self.services().and_then(|s| s.resolver.local_file(id)) else { return };
        if let Err(e) = crate::system::show_in_folder(&path) {
            self.toast_error(&format!("Couldn't open the folder: {e}"));
        }
    }

    pub(super) fn downloads_enabled(&self) -> bool {
        self.0.ui.upgrade().is_some_and(|ui| ui.global::<crate::Pages>().get_downloads_enabled())
    }

    fn playlist_menu(&self, id: i64) -> Option<PlaylistMenu> {
        let st = self.0.state.borrow();
        let p = st.lib.playlist(id)?;
        let owner = p.owner.filter(|_| !p.system).and_then(|u| st.lib.user(u)).map(|u| (u.id, u.username.clone()));
        Some(PlaylistMenu {
            id,
            album: p.album,
            own: st.lib.owns(p),
            deletable: st.lib.can_delete(p),
            system: p.system,
            in_library: self.0.inner.borrow().liked_playlists.contains(&id),
            reposted: self.0.inner.borrow().reposted_playlists.contains(&id),
            downloads: self.downloads_enabled(),
            owner,
            permalink: p.permalink.clone(),
        })
    }

    /// The entries of the menu being opened (ContextMenu in context-menu.slint): `kind`
    /// "card" (key `playlist:<id>`, `user:<id>`, `track:<id>`), "sidebar" (the sidebar
    /// row's index) or "queue" (the Up Next row's position).
    fn context_entries(&self, kind: &str, key: &str, index: i32) -> Vec<Entry<Act>> {
        let index = usize::try_from(index).unwrap_or(usize::MAX);
        match kind {
            "card" => match Page::parse(key) {
                Some(Page::Pushed(Route::Playlist(id))) => {
                    self.playlist_menu(id).map(|m| m.entries()).unwrap_or_default()
                }
                Some(Page::Pushed(Route::User(id))) => {
                    let permalink = self.0.state.borrow().lib.user(id).and_then(|u| u.permalink.clone());
                    user_entries(id, self.0.inner.borrow().following.contains(&id), permalink)
                }
                Some(Page::Pushed(Route::Track(id))) => match self.0.state.borrow().lib.track(id).cloned() {
                    Some(t) => track_card_entries(id, &self.track_menu_for("card", &t)),
                    None => Vec::new(),
                },
                _ => Vec::new(),
            },
            "sidebar" => {
                let section = self.0.inner.borrow().sidebar_map.get(index).cloned().flatten();
                match section {
                    Some(Section::Playlist(id)) => self.playlist_menu(id).map(|m| m.entries()).unwrap_or_default(),
                    _ => Vec::new(),
                }
            }
            "tracks" => self.tracks_entries(key),
            "preset" => {
                let inner = self.0.inner.borrow();
                match inner.eq.presets.get(index) {
                    Some(p) if !p.is_built_in => preset_entries(&p.id),
                    _ => Vec::new(),
                }
            }
            "account" => account_entries(self.session_expired()),
            "comment" => match key.parse::<i64>() {
                Ok(id) => comment_entries(id, self.comment_is_mine(id)),
                Err(_) => Vec::new(),
            },
            "now" => {
                let t = {
                    let st = self.0.state.borrow();
                    let restored = st.lib.now_playing.as_ref().map(|n| n.track.clone());
                    let id = st.current.or(restored.as_ref().map(|t| t.id));
                    id.and_then(|id| st.lib.track(id).cloned().or(restored.filter(|t| t.id == id)))
                };
                match t {
                    Some(t) => now_entries(t.id, &self.track_menu_for("now", &t)),
                    None => Vec::new(),
                }
            }
            // The track page's ⋯: the track menu of the page's track (`TrackPage`'s MoreMenu).
            "page" => {
                let t = self.current_track().and_then(|id| self.0.state.borrow().lib.track(id).cloned());
                match t {
                    Some(t) => page_entries(t.id, &self.track_menu_for("page", &t)),
                    None => Vec::new(),
                }
            }
            "queue" => {
                let id = self.0.inner.borrow().queue_next.get(index).copied();
                let t = id.and_then(|id| self.0.state.borrow().lib.track(id).cloned());
                match (id, t) {
                    (Some(id), Some(t)) => queue_entries(index, id, &self.track_menu_for("queue", &t)),
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    /// Fill `Pages.context-entries` for the menu that is about to open.
    pub(super) fn context_prepare(&self, kind: &str, key: &str, index: i32) {
        let entries = self.context_entries(kind, key, index);
        let Some(ui) = self.0.ui.upgrade() else { return };
        let g = ui.global::<crate::Pages>();
        g.set_context_entries(ModelRc::new(VecModel::from(
            entries.iter().map(|(l, _)| s(l.clone())).collect::<Vec<_>>(),
        )));
        g.set_context_destructive(destructive_entry(&entries));
        self.0.inner.borrow_mut().context = entries.into_iter().map(|(_, a)| a).collect();
    }

    /// An entry of the open context menu was picked.
    pub(super) fn context_activated(&self, i: usize) {
        let Some(act) = self.0.inner.borrow().context.get(i).cloned().flatten() else { return };
        match act {
            Act::Track(TrackAction::Play, id) => self.start_card(&format!("track:{id}")),
            Act::Track(action, id) => {
                let t = self.0.state.borrow().lib.track(id).cloned();
                if let Some(t) = t {
                    self.track_action(action, t);
                }
            }
            Act::Tracks(action, ids) => self.tracks_action(action, ids),
            Act::Preset(action, id) => self.preset_action(action, &id),
            Act::PlayRow(list, row) if list == "likes" => self.play_likes(Some(row), None),
            Act::PlayRow(list, row) => self.play_list(&list, Some(row), None),
            Act::PlaylistPlay(id, shuffle) => self.play_playlist(id, shuffle),
            Act::PlaylistQueue(id, next) => {
                let tracks = self.playlist_tracks(id);
                self.enqueue(tracks, next);
            }
            Act::PlaylistLibrary(id) => self.toggle_playlist_like(id),
            Act::PlaylistRepost(id) => self.repost_playlist(id),
            Act::PlaylistDownload(id) => {
                let ids = self.playlist_tracks(id).into_iter().filter(|t| !t.local).map(|t| t.id).collect();
                self.download_ids(ids);
            }
            Act::PlaylistDelete(id) => self.delete_dialog(id),
            Act::Open(key) => self.open(&key),
            Act::CopyLink(url) => self.copy_link(url),
            Act::OpenLink(url) => self.open_link(url),
            Act::CopyComment(id) => {
                if let Some(body) = self.comment_body(id) {
                    self.copy_plain(&body);
                }
            }
            Act::DeleteComment(id) => self.action(&format!("delete-comment:{id}")),
            Act::Follow(id) => self.follow_user(id),
            Act::Account(a) => self.account_menu_action(a),
            Act::QueuePlayNow(pos) => self.act(|t| t.jump(pos)),
            Act::QueueRemove(pos) => self.act(|t| {
                t.remove_up_next(pos);
                vec![]
            }),
        }
    }

    fn preset_action(&self, action: PresetAct, id: &str) {
        match action {
            PresetAct::Rename => {
                let name = self.0.inner.borrow().eq.presets.iter().find(|p| p.id == id).map(|p| p.name.clone());
                if let Some(name) = name {
                    self.set_dialog(dialogs::Dialog::RenamePreset { id: id.to_string(), name }, "Rename Preset", "");
                }
            }
            PresetAct::UpdateWithCurrent => {
                self.eq(|e| e.overwrite(id));
                self.show();
            }
            PresetAct::Delete => {
                self.eq(|e| e.delete(id));
                self.show();
            }
        }
    }

    fn playlist_tracks(&self, id: i64) -> Vec<Track> {
        let st = self.0.state.borrow();
        st.lib.playlist(id).map(|p| st.lib.playlist_tracks(p)).unwrap_or_default()
    }

    /// Play (or shuffle) a playlist from a card or the sidebar.
    fn play_playlist(&self, id: i64, shuffle: bool) {
        let found = {
            let st = self.0.state.borrow();
            st.lib.playlist(id).map(|p| (st.lib.playlist_tracks(p), p.title.clone()))
        };
        if let Some((tracks, title)) = found {
            self.play_tracks(tracks, None, shuffle.then_some(true), &format!("playlist:{id}"), &title);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels<A>(v: &[Entry<A>]) -> Vec<&str> {
        v.iter().map(|(l, _)| l.as_str()).collect()
    }

    /// The lists TrackMenuPopup (ui/pages/parts.slint) builds, spelled out.
    #[test]
    fn track_menu_entries_follow_the_popup() {
        let base = [
            "Play",
            "Play Next",
            "Add to Queue",
            "Start Station",
            "-",
            "Like",
            "Repost",
            "Add to Playlist…",
            "-",
            "Go to Track",
            "Go to Artist",
            "-",
            "Copy Link",
            "Open on SoundCloud",
        ];
        let m = TrackMenu::default();
        assert_eq!(labels(&m.entries(true)), base);
        let m = TrackMenu { liked: true, reposted: true, downloads: true, ..Default::default() };
        let mut want = base.to_vec();
        want[5] = "Unlike";
        want[6] = "Remove Repost";
        // The slot stays (an empty entry when the track isn't downloaded); MenuCard skips it.
        want.extend(["", "-", "Download"]);
        assert_eq!(labels(&m.entries(true)), want);
        let m = TrackMenu { downloads: true, downloaded: true, remove_from: Some("Mix".into()), ..Default::default() };
        let mut want = base.to_vec();
        want.extend([crate::storage::reveal_label(), "-", "Remove Download", "-", "Remove from “Mix”"]);
        assert_eq!(labels(&m.entries(true)), want);
        let m = TrackMenu { remove_from: Some("Mix".into()), ..Default::default() };
        let mut want = base.to_vec();
        want.extend(["-", "Remove from “Mix”"]);
        assert_eq!(labels(&m.entries(true)), want);
        let m = TrackMenu { local: true, liked: true, downloads: true, ..Default::default() };
        assert_eq!(
            labels(&m.entries(true)),
            ["Play", "Play Next", "Add to Queue", "-", "Add to Playlist…", "-", crate::storage::reveal_label()]
        );
        assert_eq!(m.action(6, true), Some(TrackAction::ShowInFolder));
        assert_eq!(m.action(3, true), None);
    }

    /// The indices the menu code relied on before the entries were data: Play 0, Play Next
    /// 1, Add to Queue 2, Start Station 3, Like 5, Repost 6, Add to Playlist 7, Go to Track 9,
    /// Go to Artist 10, Copy Link 12, Open on SoundCloud 13, Open in Files 14 (the slot, an
    /// empty entry when the track isn't downloaded), Download 16 (downloads on), Remove from
    /// 15 or 18.
    #[test]
    fn track_menu_indices_are_stable() {
        use TrackAction::*;
        let m = TrackMenu { downloads: true, remove_from: Some("P".into()), ..Default::default() };
        let got: Vec<_> = (0..21).map(|i| m.action(i, true)).collect();
        assert_eq!(
            got,
            [
                Some(Play),
                Some(PlayNext),
                Some(AddToQueue),
                Some(StartStation),
                None,
                Some(ToggleLike),
                Some(ToggleRepost),
                Some(AddToPlaylist),
                None,
                Some(GoToTrack),
                Some(GoToArtist),
                None,
                Some(CopyLink),
                Some(OpenOnSoundCloud),
                Some(OpenInFiles),
                None,
                Some(Download),
                None,
                Some(RemoveFromPlaylist),
                None,
                None
            ]
        );
        let m = TrackMenu { remove_from: Some("P".into()), ..Default::default() };
        assert_eq!(m.action(15, true), Some(RemoveFromPlaylist));
        let m = TrackMenu { downloads: true, downloaded: true, ..Default::default() };
        assert_eq!(m.action(14, true), Some(OpenInFiles));
        // Separators and out-of-range picks do nothing.
        assert_eq!(m.action(4, true), None);
        assert_eq!(m.action(99, true), None);
    }

    /// The track page's ⋯ is the row menu without "Play", Add to Playlist included.
    #[test]
    fn track_page_menu_is_the_track_menu_without_play() {
        let m = TrackMenu { downloads: true, ..Default::default() };
        let page: Vec<_> = page_entries(9, &m).into_iter().map(|(l, _)| l).collect();
        let row: Vec<_> = m.entries(true).into_iter().map(|(l, _)| l).collect();
        assert_eq!(page, row[1..]);
        for label in ["Start Station", "Add to Playlist…", "Go to Artist", "Copy Link", "Download"] {
            assert!(page.iter().any(|l| l == label), "{label}");
        }
        let acts: Vec<_> = page_entries(9, &m).into_iter().filter_map(|(_, a)| a).collect();
        assert!(acts.contains(&Act::Track(TrackAction::AddToPlaylist, 9)));
        assert!(acts.contains(&Act::Track(TrackAction::StartStation, 9)));
    }

    /// Every label of the Rust lists is in the popup's source: a renamed entry on one side
    /// shows up here.
    #[test]
    fn track_menu_matches_the_popup() {
        let source = include_str!("../../ui/pages/parts.slint");
        let start = source.find("component TrackMenuPopup").expect("popup");
        let popup = &source[start..start + source[start..].find("/// TrackList:").unwrap()];
        let m = TrackMenu {
            downloads: true,
            downloaded: true,
            liked: true,
            remove_from: Some("P".into()),
            ..Default::default()
        };
        assert!(popup.contains("Pages.own-entries(root.list, root.index)"));
        for label in ["Like", "Repost", "Remove Repost", "Download"] {
            assert!(popup.contains(&format!("\"{label}\"")), "{label}");
        }
        for (label, _) in m.entries(true) {
            let quoted = if label.starts_with("Remove from “") {
                "\"Remove from “\"".to_string()
            } else if label == crate::storage::reveal_label() {
                "Pages.reveal-label".to_string()
            } else {
                format!("\"{label}\"")
            };
            assert!(popup.contains(&quoted), "{label} is not in TrackMenuPopup");
        }
    }

    #[test]
    fn playlist_menu_drops_what_does_not_apply() {
        let own = PlaylistMenu {
            id: 7,
            album: false,
            own: true,
            deletable: true,
            system: false,
            in_library: false,
            reposted: false,
            downloads: false,
            owner: Some((1, "me".into())),
            permalink: None,
        };
        assert_eq!(
            labels(&own.entries()),
            [
                "Play",
                "Shuffle",
                "Play Next",
                "Add to Queue",
                "-",
                "Repost",
                "-",
                "Go to me",
                "Copy Link",
                "Open on SoundCloud",
                "-",
                "Delete Playlist…"
            ]
        );
        // Delete is the red entry, and the only one; a saved preset keeps its red Delete.
        assert_eq!(destructive_entry(&own.entries()), 11);
        assert_eq!(own.entries()[11].1, Some(Act::PlaylistDelete(7)));
        assert_eq!(destructive_entry(&preset_entries("x")), 3);
        assert_eq!(destructive_entry(&account_entries(false)), -1);
        let theirs = PlaylistMenu {
            own: false,
            deletable: false,
            in_library: true,
            downloads: true,
            owner: Some((2, "dj".into())),
            permalink: None,
            ..own.clone()
        };
        assert_eq!(
            labels(&theirs.entries()),
            [
                "Play",
                "Shuffle",
                "Play Next",
                "Add to Queue",
                "-",
                "Remove from Library",
                "Repost",
                "Download",
                "-",
                "Go to dj",
                "Copy Link",
                "Open on SoundCloud"
            ]
        );
        assert_eq!(destructive_entry(&theirs.entries()), -1);
        let mix = PlaylistMenu {
            system: true,
            own: false,
            deletable: false,
            owner: None,
            in_library: false,
            downloads: false,
            ..own
        };
        assert_eq!(
            labels(&mix.entries()),
            [
                "Play",
                "Shuffle",
                "Play Next",
                "Add to Queue",
                "-",
                "Add to Library",
                "-",
                "Copy Link",
                "Open on SoundCloud"
            ]
        );
        assert_eq!(theirs.entries()[0].1, Some(Act::PlaylistPlay(7, false)));
        assert_eq!(theirs.entries()[1].1, Some(Act::PlaylistPlay(7, true)));
    }

    #[test]
    fn account_menu_follows_the_footers_context_menu() {
        assert_eq!(
            labels(&account_entries(false)),
            [
                "Your Profile",
                "Account…",
                "Add Account…",
                "Open on SoundCloud",
                "-",
                "Settings…",
                "Add scbot to Discord…",
                "-",
                "Sign Out"
            ]
        );
        // An expired session adds Reconnect… next to Settings….
        let e = account_entries(true);
        assert_eq!(labels(&e)[4..8], ["-", "Settings…", "Reconnect…", "Add scbot to Discord…"]);
        assert_eq!(e[6].1, Some(Act::Account(AccountAct::Reconnect)));
        assert_eq!(e[7].1, Some(Act::Account(AccountAct::AddScbot)));
    }

    #[test]
    fn link_entries_carry_the_pages_address() {
        let url = Some("https://soundcloud.com/dj".to_string());
        let e = user_entries(9, false, url.clone());
        assert_eq!(e[1], ("Copy Link".into(), Some(Act::CopyLink(url.clone()))));
        assert_eq!(e[2], ("Open on SoundCloud".into(), Some(Act::OpenLink(url))));
        // A comment offers Copy Text, and Delete Comment only on your own.
        assert_eq!(labels(&comment_entries(5, false)), ["Copy Text"]);
        let mine = comment_entries(5, true);
        assert_eq!(labels(&mine), ["Copy Text", "Delete Comment"]);
        assert_eq!(mine[1].1, Some(Act::DeleteComment(5)));
    }

    #[test]
    fn queue_menu_leads_with_play_now_and_remove() {
        let e = queue_entries(3, 55, &TrackMenu::default());
        assert_eq!(
            labels(&e),
            [
                "Play Now",
                "Remove from Queue",
                "-",
                "Play Next",
                "Add to Queue",
                // Up Next embeds TrackMenu (NowPlayingView), Start Station included.
                "Start Station",
                "-",
                "Like",
                "Repost",
                "Add to Playlist…",
                "-",
                "Go to Track",
                "Go to Artist",
                "-",
                "Copy Link",
                "Open on SoundCloud"
            ]
        );
        assert_eq!(e[0].1, Some(Act::QueuePlayNow(3)));
        assert_eq!(e[1].1, Some(Act::QueueRemove(3)));
        assert_eq!(e[3].1, Some(Act::Track(TrackAction::PlayNext, 55)));
        assert_eq!(user_entries(9, false, None)[0], ("Follow".into(), Some(Act::Follow(9))));
        assert_eq!(labels(&user_entries(9, true, None)), ["Unfollow", "Copy Link", "Open on SoundCloud"]);
    }
}
