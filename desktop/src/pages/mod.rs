//! Every page but Liked Tracks: the router's current page is built from the `Library`
//! into the Slint `Pages` global (ui/pages/data.slint), and the page callbacks (open,
//! play, like, tabs, EQ…) land here. Playing from a page makes its list the player's
//! queue; the controller tells us back which track plays so rows, heroes and Up Next
//! follow it.
//!
//! Borrow rule: nothing here holds `inner` or the shared `State` while calling into the
//! controller (`act` renders, and rendering calls back into `playback_changed`).

mod build;
mod detail;
mod dialogs;
mod edit;
pub mod eq;
mod feed;
mod library;
mod links;
mod listening;
mod menus;
mod people;
mod playlist_covers;
mod search;
mod selection;
mod settings;
pub(crate) mod sound;
pub(crate) use settings::platform;
mod social;
mod waves;

pub use search::{category as search_category, decode_recent};

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use swiftcloud_core::offline_store::OfflineState;

use crate::controller::Controller;
use crate::model::{self, Track};
use crate::nav::{Page, Route, Router, Section};
use crate::persist::Persist;
use crate::playback::{QueueItem, Transport};
use crate::prefs::Prefs;
use crate::services::{ServiceEvent, Services};
use crate::{AppWindow, PageKind, PageTrack, QueueRow, SidebarEntry, State, TrackItem};

/// A track list on the current page ("main", "side", "extra" in the UI callbacks).
struct List {
    tracks: Vec<Track>,
    /// Queue context (TrackList's PlayContext id) and its title for Up Next.
    context: String,
    title: String,
    model: Rc<VecModel<PageTrack>>,
}

pub(crate) struct Inner {
    router: Router,
    lists: HashMap<&'static str, List>,
    art: HashMap<String, (Image, bool)>,
    /// The profile banner last drawn (see `build::held_banner`).
    banner: Option<(String, Image)>,
    sidebar_map: Vec<Option<Section>>,
    /// --state: 1 loading, 2 error (for the pages that load asynchronously).
    phase: i32,
    signed_in: bool,
    /// --signed-out: Liked Tracks' signed-out state whatever the library holds.
    demo_signed_out: bool,
    queue_context: String,
    queue_title: String,
    // Page state that outlives a visit (AppStorage / @State in the SwiftUI pages).
    profile_tab: Option<usize>,
    playlists_filter: usize,
    search_scope: usize,
    charts_kind: usize,
    charts_genre: usize,
    filter: String,
    sort: usize,
    picks: HashSet<i64>,
    recent: Vec<String>,
    following: HashSet<i64>,
    liked_playlists: HashSet<i64>,
    reposted_playlists: HashSet<i64>,
    history: Vec<i64>,
    downloads: Vec<model::DownloadStatus>,
    unavailable: Vec<model::Unavailable>,
    /// Unavailable shows everything, newest change first (else by list).
    unavailable_all: bool,
    eq: eq::EqState,
    sound: sound::Sound,
    /// It changed since it was last written.
    sound_unsaved: bool,
    /// The last profile saved here, and when.
    edit_sent: Option<(std::time::Instant, swiftcloud_core::profile_edit::Profile)>,
    /// The open confirmation dialog.
    confirm: Option<Confirm>,
    /// What the hero's play button reflects.
    hero_key: build::HeroKey,
    /// The page that filter, sort and picks belong to (reset on another page).
    last_page: Option<Page>,
    /// The page's scroll offset at the last landed-images batch (`art_landed`): a batch
    /// arriving while the page scrolled (the cover requests newly visible rows made) is
    /// deferred — rebuilding the model mid-scroll costs a frame and the covers it
    /// brings are for rows that may already be off again. The next batch after the
    /// scroll settles rebuilds with everything.
    scroll_at_landed: Option<f64>,
    /// Covers landed while the page moved: it is looked at again.
    art_waits: bool,
    /// The engine (a database, signed in or not): Search, Charts and Downloads need a
    /// token (`services()`), the sign-in sheets and account writes only the engine.
    services: Option<Arc<Services>>,
    /// The playlist dialog open on sheets 4-6.
    dialog: Option<dialogs::Dialog>,
    edit: edit::Editing,
    /// What the entries of the open context menu do (None: a separator).
    context: Vec<Option<menus::Act>>,
    /// The track ids of the Up Next rows (a queue row's menu is built from them).
    queue_next: Vec<i64>,
    /// Engine fetches by key (`Want::key`), and the ones a page build asked for.
    fetches: HashMap<String, Fetch>,
    wanted: Vec<Want>,
    /// Home, Feed and comment paging (`feed.rs`).
    remote: feed::RemotePages,
    /// Waveform samples from the engine (`waves.rs`).
    waves: waves::Waves,
    /// The player bar's track, whose waveform the bar and Now Playing draw.
    bar_track: Option<Track>,
    /// Covers of playlists that had none (`playlist_covers.rs`).
    playlist_covers: playlist_covers::PlaylistCovers,
    /// The Settings sheet's folder state and sizes (`settings.rs`) and the saved settings.
    settings: settings::SettingsState,
    prefs: Option<Arc<Prefs>>,
    /// The selected rows of one list ("likes" or "main", `selection.rs`).
    selection: crate::selection::Selection,
    selection_list: String,
    /// Sidebar's Playlists section is open (`sidebar.showPlaylists`).
    show_playlists: bool,
    /// The soundcloud.com session was refused (401) and a refresh didn't help: the footer
    /// says "Session expired" and Settings offers Reconnect.
    session_expired: bool,
    /// When History last merged the server's plays (it does so when opened, at most every
    /// half minute).
    history_synced: Option<std::time::Instant>,
    /// What the toast's button does.
    toast_do: Option<ToastDo>,
    /// Local Files and Unavailable: what is running (`library.rs`).
    flags: library::Flags,
}

/// The button of a toast.
#[derive(Clone, Debug, PartialEq)]
pub enum ToastDo {
    /// "Connect": the official API's sign-in.
    Connect,
    /// "Open on SoundCloud": this page in the browser.
    Open(String),
    /// "Renew": read the session from the browsers (they close for a moment); the text
    /// is said if nothing is found.
    ReadBrowser(&'static str),
}

/// A question the user answers before something destructive happens (the Mac app's
/// confirmationDialogs; wording from RootView and SettingsView).
#[derive(Clone, Debug, PartialEq)]
enum Confirm {
    /// Downloads of tracks SoundCloud took down: the only copies left.
    ProtectedRemoval(Vec<i64>),
    /// Settings > Storage > Remove All Downloads… (how many are finished).
    RemoveAllDownloads(usize),
    /// History's "Clear…".
    ClearHistory,
    /// Unavailable > Remove All…: the liked and playlist entries it touches, and how many
    /// downloaded ones stay.
    RemoveAllUnavailable { likes: usize, playlists: usize, kept: usize },
    /// An unavailable liked track's "Remove from Likes…".
    UnlikeUnavailable(i64),
    /// Account › Sign Out….
    SignOut,
}

/// "1 download", "3 downloads".
fn download_count(n: usize) -> String {
    model::plural(n, "download")
}

impl Confirm {
    fn info(&self) -> crate::ConfirmInfo {
        match self {
            Confirm::ProtectedRemoval(ids) => {
                let one = ids.len() == 1;
                crate::ConfirmInfo {
                    title: s(if one {
                        "Delete the only copy of this track?"
                    } else {
                        "Delete the only copies of these tracks?"
                    }),
                    message: s(format!(
                        "SoundCloud no longer has {}. The download can't be fetched again once it's gone.",
                        if one { "this track" } else { "these tracks" }
                    )),
                    confirm: s("Delete Download"),
                    cancel: s("Keep"),
                }
            }
            Confirm::SignOut => crate::ConfirmInfo {
                title: s("Sign out of SoundCloud?"),
                message: s(
                    "Your downloads, removed tracks and settings stay on this computer. Sign in again to sync your library.",
                ),
                confirm: s("Sign Out"),
                cancel: s("Cancel"),
            },
            Confirm::ClearHistory => crate::ConfirmInfo {
                title: s("Clear listening history?"),
                message: s("This clears SwiftCloud's history on this Mac."),
                confirm: s("Clear History"),
                cancel: s("Cancel"),
            },
            Confirm::RemoveAllDownloads(n) => crate::ConfirmInfo {
                title: s(format!("Remove all {n} downloads?")),
                message: s("Downloads of tracks SoundCloud took down are kept: they're the only copies left."),
                confirm: s("Remove Downloads"),
                cancel: s("Cancel"),
            },
            Confirm::RemoveAllUnavailable { .. } | Confirm::UnlikeUnavailable(_) => {
                self.unavailable_info().unwrap_or_default()
            }
        }
    }
}

/// Something a page needs from the engine.
#[derive(Clone, Debug, PartialEq)]
pub enum Want {
    Search(String),
    /// A Search scope's first page (1 Tracks … 4 Albums, `search.rs`).
    SearchScope(String, usize),
    /// A pasted soundcloud.com link to open.
    Resolve(String),
    Chart(String, String),
    /// Home, the feed's first page, a track's first page of comments (`feed.rs` keeps
    /// their state).
    Home,
    Feed,
    Comments(i64),
    /// A playlist page whose tracks aren't all here: the id and urn to fetch it by.
    Playlist(i64, Option<String>),
    /// A track page's track: the cached copy will do (`true`: the page has nothing yet), or
    /// a copy past the cache's TTL is fetched again.
    Track(i64, bool),
    /// A track page's related tracks.
    Related(i64),
    /// A track page's "people you follow who liked it".
    Likers(i64),
    /// A profile's user, popular tracks and related artists.
    Profile(i64),
    /// The first page of a profile tab (the chip's index, 1 Tracks … 5 Likes).
    ProfileTab(i64, usize),
    /// The first page of a user's followers (`true`) or followings.
    Users(i64, bool),
}

impl Want {
    fn key(&self) -> String {
        match self {
            Want::Search(q) => format!("search:{q}"),
            Want::SearchScope(q, scope) => format!("search:{scope}:{q}"),
            Want::Resolve(url) => format!("resolve:{url}"),
            Want::Chart(kind, genre) => format!("chart:{kind}:{genre}"),
            Want::Home => "home".into(),
            Want::Feed => "feed".into(),
            Want::Comments(id) => format!("comments:{id}"),
            Want::Playlist(id, _) => format!("playlist:{id}"),
            Want::Track(id, _) => format!("track:{id}"),
            Want::Related(id) => format!("related:{id}"),
            Want::Likers(id) => format!("likers:{id}"),
            Want::Profile(id) => format!("profile:{id}"),
            Want::ProfileTab(id, tab) => format!("profile:{id}:{tab}"),
            Want::Users(id, followers) => format!("users:{id}:{followers}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fetch {
    Pending,
    Failed,
}

impl Inner {
    /// The page's phase while it waits for `want` (1 loading, 2 failed), asking for it
    /// the first time.
    fn fetch_phase(&mut self, want: Want) -> i32 {
        match self.fetches.get(&want.key()) {
            Some(Fetch::Failed) => 2,
            Some(Fetch::Pending) => 1,
            None => {
                self.fetches.insert(want.key(), Fetch::Pending);
                self.wanted.push(want);
                1
            }
        }
    }
}

/// Shows the bar's heart (the like of the current track changed elsewhere).
type ShowBarLike = Rc<dyn Fn(bool)>;

struct Shared {
    ui: slint::Weak<AppWindow>,
    state: Rc<RefCell<State>>,
    /// Redraws a Liked Tracks row (main.rs owns that list).
    refresh_like_row: Rc<dyn Fn(usize)>,
    player: RefCell<Option<Controller>>,
    show_bar_like: RefCell<Option<ShowBarLike>>,
    /// Waits for the typing in the sidebar field to settle before asking for suggestions.
    suggest_timer: slint::Timer,
    /// Saves the equalizer for the next launch (None: not saved).
    persist: RefCell<Option<Persist>>,
    inner: RefCell<Inner>,
}

#[derive(Clone)]
pub struct Navigator(Rc<Shared>);

fn s(v: impl Into<SharedString>) -> SharedString {
    v.into()
}

/// Puts `rows` on screen through the model already there when only rows changed (the
/// same count): those rows are updated in place and the others left alone. A new model
/// rebuilds every row, and a rebuilt row under a resting pointer takes no click until
/// the pointer moves — a comment's heart clicked twice to undo, or an account row
/// clicked again after a switch, would do nothing the second time. A different count
/// (or another kind of model) gets a new one through `set`.
pub(crate) fn show_rows<T: Clone + PartialEq + 'static>(
    current: &ModelRc<T>,
    rows: Vec<T>,
    set: impl FnOnce(ModelRc<T>),
) {
    if let Some(vec) = current.as_any().downcast_ref::<VecModel<T>>().filter(|v| v.row_count() == rows.len()) {
        for (i, row) in rows.into_iter().enumerate() {
            if vec.row_data(i).as_ref() != Some(&row) {
                vec.set_row_data(i, row);
            }
        }
        return;
    }
    set(ModelRc::new(VecModel::from(rows)));
}

/// TrackList.play: clicking the row that is playing in the same list toggles pause.
fn is_playing_row(
    queue_context: &str,
    context: &str,
    shuffle: Option<bool>,
    row: Option<&Track>,
    current: Option<i64>,
) -> bool {
    queue_context == context && shuffle.is_none() && row.is_some_and(|t| current == Some(t.id))
}

fn queue_items(tracks: &[Track]) -> Vec<QueueItem> {
    tracks.iter().map(Track::queue_item).collect()
}

impl Navigator {
    pub fn new(
        ui: &AppWindow,
        state: Rc<RefCell<State>>,
        refresh_like_row: Rc<dyn Fn(usize)>,
        debug_state: Option<&str>,
        signed_in: bool,
    ) -> Self {
        let inner = {
            let st = state.borrow();
            let lib = &st.lib;
            Inner {
                router: Router::new(Section::Likes),
                lists: HashMap::new(),
                art: HashMap::new(),
                sidebar_map: Vec::new(),
                phase: match debug_state {
                    Some("loading") => 1,
                    Some("error") => 2,
                    _ => 0,
                },
                signed_in,
                demo_signed_out: false,
                queue_context: "likes".into(),
                queue_title: "Liked Tracks".into(),
                profile_tab: None,
                playlists_filter: 0,
                search_scope: 0,
                charts_kind: 0,
                charts_genre: 0,
                filter: String::new(),
                sort: 0,
                picks: HashSet::new(),
                recent: lib.recent_searches.clone(),
                following: lib.following.iter().copied().collect(),
                liked_playlists: lib.liked_playlists.iter().map(|p| p.id).collect(),
                reposted_playlists: HashSet::new(),
                history: lib.history.clone(),
                downloads: lib.downloads.active.clone(),
                unavailable: lib.unavailable.clone(),
                unavailable_all: false,
                sound: Default::default(),
                sound_unsaved: false,
                edit_sent: None,
                eq: eq::EqState::new(lib.eq_preset.as_deref(), lib.eq_enabled),
                confirm: None,
                banner: None,
                hero_key: build::HeroKey::None,
                last_page: None,
                scroll_at_landed: None,
                art_waits: false,
                services: None,
                dialog: None,
                edit: edit::Editing::default(),
                context: Vec::new(),
                queue_next: Vec::new(),
                fetches: HashMap::new(),
                wanted: Vec::new(),
                remote: Default::default(),
                waves: Default::default(),
                bar_track: None,
                playlist_covers: Default::default(),
                settings: Default::default(),
                prefs: None,
                selection: Default::default(),
                selection_list: String::new(),
                show_playlists: true,
                session_expired: false,
                history_synced: None,
                toast_do: None,
                flags: Default::default(),
            }
        };
        Navigator(Rc::new(Shared {
            ui: ui.as_weak(),
            state,
            refresh_like_row,
            player: RefCell::new(None),
            show_bar_like: RefCell::new(None),
            suggest_timer: slint::Timer::default(),
            persist: RefCell::new(None),
            inner: RefCell::new(inner),
        }))
    }

    /// The controller exists after the view that holds us; it arrives here.
    pub fn attach(&self, player: Controller, show_bar_like: impl Fn(bool) + 'static) {
        *self.0.show_bar_like.borrow_mut() = Some(Rc::new(show_bar_like));
        let eq = self.0.inner.borrow().eq.active();
        player.set_eq(eq);
        let prefs = self.0.inner.borrow().prefs.clone();
        if let Some(prefs) = prefs {
            player.set_autoplay(prefs.autoplay());
            player.set_skip_silence(prefs.skip_silence());
            let sound = prefs.sound().and_then(|t| sound::Sound::from_text(&t)).unwrap_or_default();
            self.0.inner.borrow_mut().sound = sound;
            player.set_sound(sound);
        }
        *self.0.player.borrow_mut() = Some(player);
    }

    /// The queue and equalizer the last run left; call before `attach` and `install`.
    pub fn restore(&self, queue_context: Option<(&str, &str)>, eq: Option<&swiftcloud_core::cache::SavedEqualizer>) {
        let mut inner = self.0.inner.borrow_mut();
        if let Some((context, title)) = queue_context {
            inner.queue_context = context.to_string();
            inner.queue_title = title.to_string();
        }
        if let Some(saved) = eq {
            inner.eq = eq::EqState::from_saved(saved);
        }
    }

    /// Write equalizer changes for the next launch from now on.
    pub fn attach_persist(&self, persist: Persist) {
        *self.0.persist.borrow_mut() = Some(persist);
    }

    /// The engine's services (a database; a token once signed in).
    pub fn attach_services(&self, services: Arc<Services>) {
        let state = services.account_state();
        let downloads = services.has_downloads();
        if services.has_token() {
            // The last run's follows and reposts, until the sync answers.
            let social = services.social();
            let mut inner = self.0.inner.borrow_mut();
            inner.following = social.following;
            inner.reposted_playlists = social.playlist_reposts;
            self.0.state.borrow_mut().reposted = social.track_reposts;
        }
        self.0.inner.borrow_mut().services = Some(services);
        // The track the bar restored at launch asked for its waveform before this.
        self.refresh_bar_waveform();
        // Autoplay: the end of the queue looks for related tracks.
        if let Some(player) = self.player() {
            let nav = self.clone();
            player.set_related_hook(move |id| nav.find_related(id));
        }
        if let Some(ui) = self.0.ui.upgrade() {
            let pages = ui.global::<crate::Pages>();
            pages.set_downloads_enabled(downloads);
            self.set_account_state(&pages, &state);
            self.set_browsers(&pages);
        }
    }

    /// The engine for what needs the account's session (Search, Charts, Downloads).
    fn services(&self) -> Option<Arc<Services>> {
        self.0.inner.borrow().services.clone().filter(|s| s.has_token())
    }

    /// The library was read again (after a sync): page state that mirrors it follows.
    pub fn library_changed(&self) {
        {
            let mut inner = self.0.inner.borrow_mut();
            let st = self.0.state.borrow();
            let lib = &st.lib;
            // With the engine the follow set is its own (FollowLibrary), not the library's.
            if inner.services.is_none() {
                inner.following = lib.following.iter().copied().collect();
            }
            inner.liked_playlists = lib.liked_playlists.iter().map(|p| p.id).collect();
            inner.history = lib.history.clone();
            inner.downloads = lib.downloads.active.clone();
            inner.unavailable = lib.unavailable.clone();
            inner.art.clear();
        }
        self.clear_selection();
        self.show();
    }

    /// Search / chart results and download progress from the engine.
    pub fn service_event(&self, event: ServiceEvent) {
        match event {
            // main.rs swaps the library (then library_changed) and keeps the likes sync's status.
            ServiceEvent::Library(_) | ServiceEvent::LikesSync(_) | ServiceEvent::LikesReset => {}
            // Toast: a failure; Notice: a done action.
            ServiceEvent::Edit(e) => self.edit_event(*e),
            ServiceEvent::Toast(text) => self.toast_error(&text),
            ServiceEvent::Notice(text) => self.toast(&text),
            e @ (ServiceEvent::Importing(_)
            | ServiceEvent::UnavailableBusy { .. }
            | ServiceEvent::MusicFolderUnavailable) => self.library_event(e),
            ServiceEvent::ToastAction { text, action, url } => {
                let what = match url {
                    Some(url) => ToastDo::Open(url),
                    None => ToastDo::Connect,
                };
                self.toast_with_action(&text, action, what);
            }
            ServiceEvent::BrowserReadOffer { text, fallback } => {
                self.toast_with_action(&text, "Renew", ToastDo::ReadBrowser(fallback))
            }
            ServiceEvent::LikeFailed { id, liked } => self.set_liked(id, liked),
            ServiceEvent::PlaylistLikeFailed { id, liked } => self.set_playlist_liked(id, liked),
            ServiceEvent::Account => self.account_changed(),
            ServiceEvent::SessionExpired => {
                self.account_changed();
                // An imported session dies with the site's own token; the site keeps the
                // account signed in, so the browser can usually lend a fresh one — offered
                // with a button, since the read closes the browser for a moment.
                if let Some(services) = self.services() {
                    services.renew_from_browsers();
                }
            }
            ServiceEvent::Online(online) => {
                if let Some(ui) = self.0.ui.upgrade() {
                    ui.global::<crate::Pages>().set_offline(!online);
                }
            }
            ServiceEvent::SignedIn => {
                if let Some(ui) = self.0.ui.upgrade() {
                    let g = ui.global::<crate::Pages>();
                    if g.get_sheet() == 1 {
                        g.set_sheet(0);
                    }
                }
            }
            ServiceEvent::AccountSwitched => {
                self.forget_remote();
                self.show();
            }
            ServiceEvent::AccountRemoved { signed_out, others_left } => self.account_removed(signed_out, others_left),
            ServiceEvent::PlaylistGone(id) => self.playlist_gone(id),
            ServiceEvent::Social(social) => self.social_changed(*social),
            ServiceEvent::FollowFailed { id, following } => self.follow_failed(id, following),
            ServiceEvent::RepostFailed { id, playlist, reposted } => self.repost_failed(id, playlist, reposted),
            ServiceEvent::Search { query, result } => {
                let failed = result.is_err();
                match result {
                    Ok(r) => {
                        let mut st = self.0.state.borrow_mut();
                        st.lib.absorb(&r.tracks, &r.users, &r.playlists);
                        st.lib.remote_search.insert(query.clone(), r);
                    }
                    Err(e) => self.toast_error(&format!("Search failed: {e}")),
                }
                self.fetched(Want::Search(query), failed);
            }
            ServiceEvent::SearchScope { query, scope, first, result } => {
                self.search_scope_event(query, scope, first, result)
            }
            ServiceEvent::Resolved { url, result } => self.resolved_event(url, result),
            ServiceEvent::Suggestions { query, items } => self.suggestions_event(query, items),
            ServiceEvent::Chart { kind, genre, result } => {
                let failed = result.is_err();
                match result {
                    Ok(tracks) => {
                        let mut st = self.0.state.borrow_mut();
                        st.lib.absorb(&tracks, &[], &[]);
                        let ids = tracks.iter().map(|t| t.id).collect();
                        st.lib.charts.lists.push(model::ChartList {
                            kind: kind.clone(),
                            genre: genre.clone(),
                            tracks: ids,
                        });
                    }
                    Err(e) => self.toast_error(&format!("Couldn't load the chart: {e}")),
                }
                self.fetched(Want::Chart(kind, genre), failed);
            }
            ServiceEvent::Home(result) => self.home_event(result),
            ServiceEvent::Feed { first, result } => self.feed_event(first, result),
            ServiceEvent::CommentDone { track, posted } => self.comment_done(track, posted),
            ServiceEvent::Playlist { id, result } => self.playlist_event(id, result),
            ServiceEvent::PlaylistCover { id, url } => self.playlist_cover_event(id, url),
            ServiceEvent::Comments { track, first, result } => self.comments_event(track, first, result),
            ServiceEvent::Track { id, result } => self.track_event(id, result),
            ServiceEvent::Related { id, result } => self.related_event(id, result),
            ServiceEvent::Likers { track, users } => self.likers_event(track, users),
            ServiceEvent::Profile { id, result } => self.profile_event(id, result),
            ServiceEvent::ProfileLinks(id, links) => self.profile_links_event(id, links),
            ServiceEvent::ProfileTab { id, tab, first, result } => self.profile_tab_event(id, tab, first, result),
            ServiceEvent::Users { id, followers, first, result } => self.users_event(id, followers, first, result),
            ServiceEvent::Waveform { id, samples } => self.waveform_event(id, samples),
            ServiceEvent::History { ids, tracks } => self.history_event(ids, tracks),
            ServiceEvent::AutoplayRelated { track_id, result } => self.autoplay_event(track_id, result),
            ServiceEvent::StationRelated { track_id, result } => self.station_event(track_id, result),
            ServiceEvent::Storage(info) => self.storage_event(*info),
            ServiceEvent::Relocating(p) => self.relocating_event(p),
            ServiceEvent::Relocated(result) => self.relocated_event(result),
            ServiceEvent::FolderPicked(picked) => self.folder_picked(picked),
            ServiceEvent::Downloads(statuses) => self.downloads_changed(statuses),
            ServiceEvent::Downloaded(id) => {
                {
                    let mut st = self.0.state.borrow_mut();
                    let lib = &mut st.lib;
                    lib.downloads.ready.retain(|&r| r != id);
                    lib.downloads.ready.insert(0, id);
                    for t in lib.tracks.iter_mut().chain(lib.catalog.iter_mut()).filter(|t| t.id == id) {
                        t.downloaded = true;
                    }
                }
                self.0.inner.borrow_mut().downloads.retain(|d| d.track_id != id);
                self.refresh_like_rows(id);
                self.downloads_shown();
            }
            ServiceEvent::Removed(id) => {
                {
                    let mut st = self.0.state.borrow_mut();
                    let lib = &mut st.lib;
                    lib.downloads.ready.retain(|&r| r != id);
                    for t in lib.tracks.iter_mut().chain(lib.catalog.iter_mut()).filter(|t| t.id == id) {
                        t.downloaded = false;
                    }
                }
                {
                    // The sidebar's badge counts what is still unfinished (Cancel All, Clear All).
                    let mut inner = self.0.inner.borrow_mut();
                    inner.downloads.retain(|d| d.track_id != id);
                    let active = inner.downloads.iter().filter(|d| d.state != "failed").count();
                    self.0.state.borrow_mut().lib.downloads_active = active;
                }
                self.refresh_like_rows(id);
                self.downloads_shown();
            }
        }
    }

    /// A fetch landed: the page that asked shows it (or its error state).
    fn fetched(&self, want: Want, failed: bool) {
        {
            let mut inner = self.0.inner.borrow_mut();
            if failed {
                inner.fetches.insert(want.key(), Fetch::Failed);
            } else {
                inner.fetches.remove(&want.key());
            }
        }
        let showing = match (&want, self.0.ui.upgrade().map(|ui| ui.global::<crate::Pages>().get_kind())) {
            (Want::Search(q), Some(PageKind::Search)) => self.0.inner.borrow().router.search_query == *q,
            (Want::Chart(..), Some(PageKind::Charts)) => true,
            // Home, Feed and comments land through their own events.
            _ => false,
        };
        if showing {
            self.show();
        }
    }

    fn downloads_changed(&self, statuses: Vec<swiftcloud_core::offline::OfflineStatus>) {
        {
            let mut inner = self.0.inner.borrow_mut();
            for s in statuses {
                inner.downloads.retain(|d| d.track_id != s.track_id || s.state != OfflineState::Ready);
                if s.state == OfflineState::Ready {
                    continue;
                }
                let row = model::DownloadStatus {
                    track_id: s.track_id,
                    state: s.state.as_str().to_string(),
                    progress: s.progress as f32,
                    bytes: s.bytes_on_disk.max(0) as u64,
                    eta_s: None,
                    message: s.message.clone(),
                };
                match inner.downloads.iter_mut().find(|d| d.track_id == s.track_id) {
                    Some(d) => *d = row,
                    None => inner.downloads.push(row),
                }
            }
            // OfflineManager.activeStatuses' order: newest track id first.
            inner.downloads.sort_by_key(|d| std::cmp::Reverse(d.track_id));
            let active = inner.downloads.iter().filter(|d| d.state != "failed").count();
            self.0.state.borrow_mut().lib.downloads_active = active;
        }
        self.downloads_shown();
    }

    /// Downloads changed: its page (when it's the one showing) and the sidebar badge.
    fn downloads_shown(&self) {
        let on_page =
            self.0.ui.upgrade().is_some_and(|ui| ui.global::<crate::Pages>().get_kind() == PageKind::Downloads);
        if on_page {
            self.show();
        } else if let Some(ui) = self.0.ui.upgrade() {
            let selection = self.0.inner.borrow().router.selection.clone();
            self.sidebar_entries(&ui, &selection);
        }
    }

    fn refresh_like_rows(&self, id: i64) {
        let rows: Vec<usize> = {
            let st = self.0.state.borrow();
            st.lib.tracks.iter().enumerate().filter(|(_, t)| t.id == id).map(|(i, _)| i).collect()
        };
        for i in rows {
            (self.0.refresh_like_row)(i);
        }
    }

    fn player(&self) -> Option<Controller> {
        self.0.player.borrow().clone()
    }

    /// A confirmation (check mark).
    pub fn toast(&self, text: &str) {
        if let Some(p) = self.player() {
            p.show_toast(text);
        }
    }

    /// A failure with one button (`ToastCenter.show(…, actionTitle:)`).
    pub fn toast_with_action(&self, text: &str, label: &'static str, what: ToastDo) {
        self.0.inner.borrow_mut().toast_do = Some(what);
        if let Some(p) = self.player() {
            p.show_toast_action(text, label);
        }
    }

    /// A failure or a refusal (red exclamation mark).
    pub fn toast_error(&self, text: &str) {
        if let Some(p) = self.player() {
            p.show_error_toast(text);
        }
    }

    /// Hook up the UI's callbacks and show the start page (Liked Tracks).
    pub fn install(&self) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let g = ui.global::<crate::Pages>();
        g.set_signed_in(self.0.inner.borrow().signed_in);
        g.set_downloads_enabled(self.services().is_some_and(|s| s.has_downloads()));
        g.set_reveal_label(crate::storage::reveal_label().into());
        crate::dropfiles::install({
            let nav = self.clone();
            move |drop| nav.file_drop(drop)
        });
        ui.set_eq_active(self.0.inner.borrow().eq.is_processing());
        ui.set_eq_enabled(self.0.inner.borrow().eq.enabled);
        ui.set_eq_tip(self.0.inner.borrow().eq.tip().into());
        macro_rules! on {
            ($setter:ident, |$nav:ident $(, $arg:ident)*| $body:expr) => {{
                let $nav = self.clone();
                g.$setter(move |$($arg),*| $body);
            }};
            (ui $setter:ident, |$nav:ident $(, $arg:ident)*| $body:expr) => {{
                let $nav = self.clone();
                ui.$setter(move |$($arg),*| $body);
            }};
        }
        on!(on_open, |nav, key| nav.open(&key));
        on!(on_now_playing_opened, |nav| nav.refresh_now_comments(None));
        on!(on_play, |nav, list, i| nav.play_list(&list, Some(i as usize), None));
        on!(on_like, |nav, list, i| nav.like_in_list(&list, i as usize));
        on!(on_pick, |nav, list, i| nav.pick(&list, i as usize));
        on!(on_toggle_select_all, |nav| nav.toggle_select_all());
        on!(on_select, |nav, list, i, shift, ctrl| nav.select_row(&list, i.max(0) as usize, shift, ctrl));
        on!(on_select_for_menu, |nav, list, i| nav.select_for_menu(&list, i.max(0) as usize));
        on!(on_select_move, |nav, delta, extend| nav.select_move(delta, extend));
        on!(on_select_activate, |nav| nav.select_activate());
        on!(on_menu, |nav, list, i, entry| nav.track_menu(&list, i as usize, entry));
        on!(on_reorder, |nav, list, from, gap| nav.reorder_list(&list, from as usize, gap as usize));
        on!(on_queue_reorder, |nav, from, gap| nav.act(|t| {
            t.move_up_next(from as usize, gap as usize);
            vec![]
        }));
        g.on_drop_gap(|y, row_h, n| crate::reorder::drop_gap(y, row_h, n.max(0) as usize) as i32);
        g.on_edge_scroll(crate::reorder::edge_scroll);
        on!(on_context_prepare, |nav, kind, key, index| nav.context_prepare(&kind, &key, index));
        on!(on_context_activated, |nav, i| nav.context_activated(i as usize));
        on!(on_play_card, |nav, key| nav.play_card(&key));
        on!(on_play_tile, |nav, list, i| nav.play_tile(&list, i as usize));
        on!(on_chip, |nav, i| nav.chip(i as usize));
        on!(on_genre_picked, |nav, i| nav.genre(i as usize));
        on!(on_action, |nav, a| nav.action(&a));
        on!(on_eq_band, |nav, band, param, v| nav.eq(|e| e.set_param(band as usize, param, f64::from(v))));
        on!(on_eq_point, |nav, band, x, y| nav.eq(|e| e.set_point(band as usize, f64::from(x), f64::from(y))));
        on!(on_eq_select, |nav, band| nav.eq(|e| e.band = usize::try_from(band).ok()));
        on!(on_eq_kind, |nav, kind| nav.eq(|e| e.set_kind(kind as usize)));
        on!(on_eq_preamp, |nav, v| nav.eq(|e| e.set_preamp01(f64::from(v))));
        on!(on_queue_jump, |nav, pos| nav.act(|t| t.jump(pos as usize)));
        on!(on_download, |nav, row, what| nav.download(row as usize, &what));
        self.bind_edit(&ui);
        g.on_own_entries({
            let nav = self.clone();
            move |list, i| nav.own_entries(&list, i)
        });
        on!(on_sheet_action, |nav, what| nav.sheet_action(&what));
        on!(on_confirm_answered, |nav, yes| nav.confirm_answered(yes));
        on!(on_dialog_submit, |nav, text, private| nav.dialog_submit(&text, private));
        on!(on_dialog_pick, |nav, i| nav.dialog_pick(i as usize));
        on!(on_autoplay_toggled, |nav, on| nav.autoplay_toggled(on));
        on!(on_skip_silence_toggled, |nav, on| nav.skip_silence_toggled(on));
        on!(on_sound_slid, |nav, what, v, dragged| nav.sound_slid(what, v, dragged));
        on!(on_sound_act, |nav, what| nav.sound_act(&what));
        self.show_sound();
        on!(ui on_toast_action, |nav| nav.toast_action());
        on!(ui on_sidebar_select, |nav, i| nav.sidebar(i as usize));
        on!(ui on_search, |nav, text| nav.search(&text));
        on!(ui on_search_edited, |nav, text| nav.search_edited(&text));
        on!(ui on_nav_back, |nav| nav.back_forward(true));
        on!(ui on_nav_forward, |nav| nav.back_forward(false));
        on!(ui on_account_clicked, |nav| nav.sheet(2));
        self.show();
    }

    /// `--open`: a page key, `playlist:<i>` (i-th sidebar playlist), `search:<q>`,
    /// or one of the overlays; `signin-do:<sheet action>` opens the sign-in sheet and presses
    /// one of its buttons (`browser:0`, `token:<value>`: to look at the busy and error states).
    /// `--play track:ID`: what a click on that track's row does (the track from the library when
    /// it has it, else just its id, which is all a download needs).
    pub fn debug_play(&self, id: i64) {
        let track = self.0.state.borrow().lib.track(id).cloned().unwrap_or_else(|| Track { id, ..Default::default() });
        self.play_tracks(vec![track], Some(0), None, "debug", "Debug");
    }

    pub fn open_launch(&self, key: &str) {
        match key {
            "signin" => return self.sheet(1),
            "account" => return self.sheet(2),
            "settings" => return self.open_settings(),
            "playback" => return self.open_settings_tab(1),
            "about" => return self.open_settings_tab(3),
            "appearance" => return self.open_settings_tab(4),
            // Liked Tracks' other view (captures).
            // The edit sheets (captures).
            "edit-profile" => {
                self.open("profile");
                return self.edit_profile();
            }
            "upload" => {
                self.open("profile");
                return self.upload();
            }
            edit if edit.starts_with("edit-track:") => {
                if let Ok(id) = edit["edit-track:".len()..].parse() {
                    self.edit_track(id);
                }
                return;
            }
            "badges" => {
                if let Some(ui) = self.0.ui.upgrade() {
                    ui.set_likes_view(1);
                }
                return self.open("likes");
            }
            "queue" => {
                if let Some(ui) = self.0.ui.upgrade() {
                    ui.global::<crate::Pages>().set_show_queue(true);
                }
                return;
            }
            "nowplaying" => {
                if let Some(ui) = self.0.ui.upgrade() {
                    ui.global::<crate::Pages>().set_show_now_playing(ui.get_now().present);
                }
                return;
            }
            _ => {}
        }
        if let Some(action) = key.strip_prefix("signin-do:") {
            self.sheet(1);
            // The sheet clears the last attempt's error when it opens (on its first frame):
            // press the button after that, or a fast failure would be wiped.
            let (nav, action) = (self.clone(), action.to_string());
            slint::Timer::single_shot(std::time::Duration::from_millis(600), move || nav.sheet_action(&action));
            return;
        }
        if let Some(q) = key.strip_prefix("search:") {
            return self.search(q);
        }
        if let Some(i) = key.strip_prefix("playlist:").and_then(|i| i.parse::<usize>().ok()) {
            let id = {
                let st = self.0.state.borrow();
                st.lib.playlists.iter().filter(|p| !p.album).nth(i).map(|p| p.id)
            };
            if let Some(id) = id {
                self.0.inner.borrow_mut().router.select(Section::Playlist(id));
                return self.show();
            }
        }
        match Page::parse(key) {
            Some(page) => {
                self.0.inner.borrow_mut().router.go(page);
                self.show();
            }
            None => swiftcloud_core::diag!("[open] unknown page {key}"),
        }
    }

    /// Playback > Go to Current Track (⌘J): the track page of what the bar shows, unless it is
    /// a local file.
    fn go_to_current_track(&self) {
        let id = {
            let st = self.0.state.borrow();
            let id = st.current.or(st.lib.now_playing.as_ref().map(|n| n.track.id));
            id.filter(|id| {
                st.queue
                    .iter()
                    .chain(st.lib.now_playing.iter().map(|n| &n.track))
                    .find(|t| t.id == *id)
                    .is_some_and(|t| !t.local)
            })
        };
        if let Some(id) = id {
            self.open(&format!("track:{id}"));
        }
    }

    fn sheet(&self, n: i32) {
        if let Some(ui) = self.0.ui.upgrade() {
            ui.global::<crate::Pages>().set_sheet(n);
        }
    }

    // ------------------------------------------------------------ navigation

    fn open(&self, key: &str) {
        if let Some(scope) = key.strip_prefix("scope:").and_then(|s| s.parse().ok()) {
            self.0.inner.borrow_mut().search_scope = scope;
            return self.show();
        }
        let Some(page) = Page::parse(key) else { return };
        {
            let mut inner = self.0.inner.borrow_mut();
            if let Page::Pushed(Route::User(_)) = page {
                inner.profile_tab = None;
            }
            inner.router.go(page);
        }
        self.show();
    }

    fn sidebar(&self, i: usize) {
        let section = self.0.inner.borrow().sidebar_map.get(i).cloned().flatten();
        if let Some(s) = section {
            {
                let mut inner = self.0.inner.borrow_mut();
                if s == Section::Profile {
                    inner.profile_tab = None;
                }
                inner.router.select(s);
            }
            self.show();
        }
    }

    fn search(&self, text: &str) {
        {
            let mut inner = self.0.inner.borrow_mut();
            if !inner.router.search(text) {
                return;
            }
            let q = inner.router.search_query.clone();
            search::remember(&mut inner.recent, &q);
            inner.search_scope = 0;
        }
        self.save_recent();
        self.show_suggestions(Vec::new());
        if let Some(ui) = self.0.ui.upgrade() {
            ui.set_search_text(self.0.inner.borrow().router.search_query.clone().into());
        }
        self.show();
    }

    fn back_forward(&self, back: bool) {
        let moved = {
            let mut inner = self.0.inner.borrow_mut();
            if back {
                inner.router.back()
            } else {
                inner.router.forward()
            }
        };
        if moved {
            self.show();
        }
    }

    /// Rebuild the current page.
    pub fn show(&self) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let g = ui.global::<crate::Pages>();
        crate::art::begin_page();
        let (title, kind, can_back, can_forward, selection) = {
            let mut inner = self.0.inner.borrow_mut();
            let st = self.0.state.borrow();
            let page = inner.router.page();
            let (kind, title) = build::page(&mut inner, &st, &g, &page);
            (title, kind, inner.router.can_back(), inner.router.can_forward(), inner.router.selection.clone())
        };
        if matches!(self.0.inner.borrow().router.page(), Page::Root(Section::History)) {
            self.sync_history();
        }
        if matches!(self.0.inner.borrow().router.page(), Page::Root(Section::Unavailable)) {
            self.unavailable_opened();
        }
        // What the page asked the engine for (outside the borrows: results come back
        // through the event loop).
        let wanted = std::mem::take(&mut self.0.inner.borrow_mut().wanted);
        let services = self.services();
        if services.is_none() {
            // Signed out: Home, Feed and comments have nothing to wait for.
            for w in &wanted {
                self.0.inner.borrow_mut().remote.skip(w);
            }
        }
        self.fetch_waves();
        self.fetch_playlist_covers();
        if let Some(services) = services {
            for w in wanted {
                match w {
                    Want::Search(q) => services.search(q),
                    Want::SearchScope(q, scope) => services.search_scope(q, scope, None),
                    Want::Resolve(url) => services.resolve(url),
                    Want::Chart(kind, genre) => services.chart(kind, genre),
                    Want::Home => services.home(),
                    Want::Feed => services.feed(None),
                    Want::Comments(id) => services.comments(id, None),
                    Want::Playlist(id, urn) => services.playlist(id, urn),
                    Want::Track(id, stale_ok) => services.track(id, stale_ok),
                    Want::Related(id) => services.related(id),
                    Want::Likers(id) => services.likers(id),
                    Want::Profile(id) => services.profile(id),
                    Want::ProfileTab(id, tab) => services.profile_tab(id, tab, None),
                    Want::Users(id, followers) => services.users(id, followers, None),
                }
            }
        }
        g.set_nav_title(s(title));
        // Rows of an own playlist drag to reorder: only in the playlist's own order
        // (not sorted or filtered), and when there is something to reorder.
        let reorderable = kind == PageKind::Playlist && g.get_hero().own && {
            let inner = self.0.inner.borrow();
            inner.sort == 0 && inner.filter.is_empty() && inner.lists.get("main").is_some_and(|l| l.tracks.len() > 1)
        };
        g.set_reorderable(reorderable);
        ui.set_can_back(can_back);
        ui.set_can_forward(can_forward);
        self.sidebar_entries(&ui, &selection);
        crate::art::end_page();
        self.refresh_props(&g, kind);
        g.set_kind(kind);
    }

    /// Images landed (`art.rs`): the page that shows one is built again.
    pub fn art_landed(&self, on_page: bool) {
        let scroll = self.0.ui.upgrade().map(|ui| f64::from(ui.global::<crate::Pages>().get_scroll_y()));
        let defer = {
            let mut inner = self.0.inner.borrow_mut();
            // A batch whose covers are for the page AND that arrived while the page was
            // moving (the cover requests newly visible rows made) waits for the scroll
            // to settle: rebuilding the model mid-scroll costs a frame, and the covers
            // it brings are for rows that may already be off again. The first batch
            // that finds the page still rebuilds with everything. Looked at again in a
            // moment: no other batch may come, and a page just opened has "moved" too.
            let moved = inner.scroll_at_landed != scroll;
            inner.scroll_at_landed = scroll;
            on_page && moved
        };
        if on_page && !defer {
            self.show();
        }
        if defer && !std::mem::replace(&mut self.0.inner.borrow_mut().art_waits, true) {
            let nav = self.clone();
            slint::Timer::single_shot(std::time::Duration::from_millis(200), move || {
                nav.0.inner.borrow_mut().art_waits = false;
                nav.art_landed(true);
            });
        }
        // The avatars on Now Playing's waveform aren't part of a page build.
        self.refresh_now_comments(None);
    }

    /// The waveforms the page build asked for go to the engine.
    fn fetch_waves(&self) {
        let wanted = self.0.inner.borrow_mut().waves.take_wanted();
        match self.services() {
            Some(services) => services.waveforms(wanted),
            // The engine isn't up yet (the track restored at launch is asked for before
            // it is attached): ask again at the next build.
            None => self.0.inner.borrow_mut().waves.forget(&wanted),
        }
    }

    /// The playlist covers the page build asked for go to the engine.
    fn fetch_playlist_covers(&self) {
        let wanted = self.0.inner.borrow_mut().playlist_covers.take_wanted();
        match self.services() {
            Some(services) => services.playlist_covers(wanted),
            // Not signed in yet (or the engine isn't up): ask again at the next build.
            None => self.0.inner.borrow_mut().playlist_covers.forget(&wanted),
        }
    }

    /// A playlist's cover was found: every page and sidebar row that draws it (a burst of
    /// arrivals is one rebuild).
    fn playlist_cover_event(&self, id: i64, url: Option<String>) {
        if !self.0.inner.borrow_mut().playlist_covers.landed(id, url) {
            return;
        }
        let first = !std::mem::replace(&mut self.0.inner.borrow_mut().playlist_covers.refresh_pending, true);
        if first {
            let nav = self.clone();
            slint::Timer::single_shot(std::time::Duration::from_millis(80), move || {
                nav.0.inner.borrow_mut().playlist_covers.refresh_pending = false;
                nav.show(); // the page and the sidebar
            });
        }
    }

    /// The samples for the player bar's track (empty until they are here); asks for them.
    pub fn bar_waveform(&self, track: &Track) -> Vec<f32> {
        self.0.inner.borrow_mut().bar_track = Some(track.clone());
        let remote = self.0.state.borrow().lib.remote;
        let found = self.0.inner.borrow_mut().waves.samples(track, remote);
        self.fetch_waves();
        found.unwrap_or_default()
    }

    /// The bar's track has no waveform to ask for (none, or one that came with it).
    pub fn set_bar_track(&self, track: Option<Track>) {
        self.0.inner.borrow_mut().bar_track = track;
    }

    /// The bar's waveform again, to the bar and Now Playing when it is here.
    fn refresh_bar_waveform(&self) {
        let Some(track) = self.0.inner.borrow().bar_track.clone() else { return };
        let wave = self.bar_waveform(&track);
        if wave.is_empty() {
            return;
        }
        if let Some(ui) = self.0.ui.upgrade() {
            self.0.state.borrow_mut().wave = wave;
            ui.set_waveform_generation(ui.get_waveform_generation() + 1);
        }
    }

    /// A waveform landed: the bar when it is that track's, the pages that draw one (a
    /// burst of arrivals is one rebuild).
    fn waveform_event(&self, id: i64, samples: Option<Vec<f32>>) {
        let ok = samples.is_some();
        self.0.inner.borrow_mut().waves.landed(id, samples);
        if !ok {
            return;
        }
        if self.0.inner.borrow().bar_track.as_ref().is_some_and(|t| t.id == id) {
            self.refresh_bar_waveform();
        }
        let first = !std::mem::replace(&mut self.0.inner.borrow_mut().waves.refresh_pending, true);
        if first {
            let nav = self.clone();
            slint::Timer::single_shot(std::time::Duration::from_millis(80), move || {
                nav.0.inner.borrow_mut().waves.refresh_pending = false;
                if nav.showing(PageKind::Feed) || nav.showing(PageKind::Track) {
                    nav.show();
                }
            });
        }
    }

    fn sidebar_entries(&self, ui: &AppWindow, selection: &Section) {
        let st = self.0.state.borrow();
        let show_playlists = self.0.inner.borrow().show_playlists;
        let covers = |id| self.0.inner.borrow().playlist_covers.found(id);
        let (mut entries, mut map) = crate::sidebar_entries(&st.lib, selection, show_playlists, &covers);
        // Signed out: no "Your Profile" row (Sidebar.swift shows it for `session.me`).
        if !self.0.inner.borrow().signed_in {
            if let Some(i) = map.iter().position(|s| *s == Some(Section::Profile)) {
                entries.remove(i);
                map.remove(i);
            }
        }
        self.0.inner.borrow_mut().sidebar_map = map;
        let model = ui.get_sidebar_entries();
        // Same shape: update in place (keeps the sidebar's scroll position).
        if model.row_count() == entries.len() {
            for (i, e) in entries.into_iter().enumerate() {
                if model.row_data(i).as_ref() != Some(&e) {
                    model.set_row_data(i, e);
                }
            }
        } else {
            ui.set_sidebar_entries(ModelRc::new(VecModel::<SidebarEntry>::from(entries)));
        }
    }

    // ------------------------------------------------------------ playback

    fn act(&self, f: impl FnOnce(&mut Transport) -> Vec<crate::playback::Effect>) {
        if let Some(p) = self.player() {
            p.act(f);
        }
    }

    /// Liked Tracks' rows / Play / Shuffle.
    pub fn play_likes(&self, index: Option<usize>, shuffle: Option<bool>) {
        // What the filter and sort show (`model.player.play(shown, …)`).
        let tracks = self.0.state.borrow().shown();
        self.play_tracks(tracks, index, shuffle, "likes", "Liked Tracks");
    }

    fn play_list(&self, name: &str, index: Option<usize>, shuffle: Option<bool>) {
        let found = {
            let inner = self.0.inner.borrow();
            inner.lists.get(name).map(|l| (l.tracks.clone(), l.context.clone(), l.title.clone()))
        };
        if let Some((tracks, context, title)) = found {
            self.play_tracks(tracks, index, shuffle, &context, &title);
        }
    }

    /// Make `tracks` the queue and play from `index` (TrackList.play: the playing row of
    /// the same list toggles instead).
    fn play_tracks(&self, tracks: Vec<Track>, index: Option<usize>, shuffle: Option<bool>, context: &str, title: &str) {
        // Blocked tracks stay in the queue like TrackList.play does: the row index then
        // still points at the clicked track, and the player skips what it can't play
        // ("Skipped “…”") instead of the list shifting under the index.
        if tracks.is_empty() {
            return;
        }
        let same = {
            let st = self.0.state.borrow();
            let inner = self.0.inner.borrow();
            let queue =
                if build::plays_from(&inner.queue_context, &st, context) { context } else { &inner.queue_context };
            is_playing_row(queue, context, shuffle, index.and_then(|i| tracks.get(i)), st.current)
        };
        // Whatever plays now, a playlist still loading to play no longer should.
        self.0.inner.borrow_mut().remote.play_when_loaded = None;
        if same {
            return self.act(|t| t.toggle_play());
        }
        let items = queue_items(&tracks);
        self.0.state.borrow_mut().queue = tracks;
        {
            let mut inner = self.0.inner.borrow_mut();
            inner.queue_context = context.to_string();
            inner.queue_title = title.to_string();
        }
        let (context, title) = (context.to_string(), title.to_string());
        self.act(|t| {
            t.context = context;
            t.context_title = title;
            t.replace(items, index, shuffle)
        });
        // Another list starting with the track that already plays looks unchanged to the
        // controller, but the cards and the hero follow the list.
        let current = self.0.state.borrow().current;
        self.playback_changed(current, current);
    }

    fn enqueue(&self, tracks: Vec<Track>, next: bool) {
        if tracks.is_empty() {
            return;
        }
        let items = queue_items(&tracks);
        let n = tracks.len();
        self.0.state.borrow_mut().queue.extend(tracks);
        self.act(|t| {
            if next {
                t.insert_next(items);
            } else {
                t.append(items);
            }
            vec![]
        });
        self.toast(&if next {
            format!("{} plays next", model::plural(n, "track"))
        } else {
            format!("Added {} to the queue", model::plural(n, "track"))
        });
    }

    /// The controller moved to another track or started / stopped: mark rows and heroes.
    pub fn playback_changed(&self, before: Option<i64>, now: Option<i64>) {
        let Ok(mut inner) = self.0.inner.try_borrow_mut() else { return };
        let Ok(st) = self.0.state.try_borrow() else { return };
        let ids = [before, now];
        for list in inner.lists.values() {
            for (i, t) in list.tracks.iter().enumerate() {
                if ids.contains(&Some(t.id)) {
                    if let Some(mut row) = list.model.row_data(i) {
                        row.item.current = st.current == Some(t.id);
                        row.item.playing = row.item.current && st.playing;
                        list.model.set_row_data(i, row);
                    }
                }
            }
        }
        let Some(ui) = self.0.ui.upgrade() else { return };
        let g = ui.global::<crate::Pages>();
        build::refresh_hero_playing(&mut inner, &st, &g);
        build::refresh_cards_playing(&inner, &st, &g);
    }

    /// The current track went through or missed the equalizer: the Equalizer page's status
    /// line follows (the rest of the page is untouched).
    pub fn audio_changed(&self) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let Ok(inner) = self.0.inner.try_borrow() else { return };
        let Ok(st) = self.0.state.try_borrow() else { return };
        let g = ui.global::<crate::Pages>();
        let mut view = g.get_eq();
        let status = inner.eq.status(st.audio);
        if view.status != status.as_str() {
            view.status = status.into();
            g.set_eq(view);
        }
    }

    /// Up Next: the controller's play order from the current track on.
    pub fn queue_changed(&self, transport: &Transport) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let Ok(mut inner) = self.0.inner.try_borrow_mut() else { return };
        let Ok(st) = self.0.state.try_borrow() else { return };
        let g = ui.global::<crate::Pages>();
        // A long queue (thousands of likes) shows its first 500 rows.
        const SHOWN: usize = 500;
        // The rows look their covers up as they are drawn (`covers.rs`, the current track's
        // first): up to 500 covers asked for at each rebuild filled the image cache on their
        // own, so a page's covers and the queue's pushed each other out and were fetched
        // again, for ever. Nor is the queue rebuilt when a cover lands.
        let row = |t: &Track, current: bool| QueueRow {
            title: s(t.title.clone()),
            artist: s(t.artist.clone()),
            duration: s(model::time(t.duration_ms)),
            image: Image::default(),
            has_image: t.artwork.is_some(),
            current,
        };
        let now = transport.current().and_then(|i| st.queue.get(i));
        let upcoming: Vec<&Track> =
            transport.up_next().into_iter().take(SHOWN).filter_map(|i| st.queue.get(i)).collect();
        let covers = std::iter::once(now.and_then(|t| t.artwork.clone()));
        crate::covers::set(crate::covers::QUEUE, covers.chain(upcoming.iter().map(|t| t.artwork.clone())).collect());
        let now: Vec<QueueRow> = now.map(|t| row(t, true)).into_iter().collect();
        let next: Vec<QueueRow> = upcoming.iter().map(|t| row(t, false)).collect();
        inner.queue_next =
            transport.up_next().into_iter().take(SHOWN).filter_map(|i| st.queue.get(i)).map(|t| t.id).collect();
        g.set_queue_now(ModelRc::new(VecModel::from(now)));
        g.set_queue_next(ModelRc::new(VecModel::from(next)));
        g.set_queue_title(s(inner.queue_title.clone()));
    }

    // ------------------------------------------------------------ likes

    fn set_liked(&self, id: i64, liked: bool) {
        let (likes_rows, is_current) = {
            let mut st = self.0.state.borrow_mut();
            if liked {
                st.liked.insert(id);
            } else {
                st.liked.remove(&id);
            }
            let current = st.current == Some(id)
                || (st.current.is_none() && st.lib.now_playing.as_ref().is_some_and(|n| n.track.id == id));
            if current {
                st.np_liked = liked;
            }
            let rows: Vec<usize> =
                st.lib.tracks.iter().enumerate().filter(|(_, t)| t.id == id).map(|(i, _)| i).collect();
            (rows, current)
        };
        for i in likes_rows {
            (self.0.refresh_like_row)(i);
        }
        if let Ok(inner) = self.0.inner.try_borrow() {
            for list in inner.lists.values() {
                for (i, t) in list.tracks.iter().enumerate() {
                    if t.id == id {
                        if let Some(mut row) = list.model.row_data(i) {
                            row.item.liked = liked;
                            list.model.set_row_data(i, row);
                        }
                    }
                }
            }
        }
        if is_current {
            let show = self.0.show_bar_like.borrow().clone();
            if let Some(show) = show {
                show(liked);
            }
        }
    }

    fn toggle_like(&self, id: i64) {
        let liked = self.0.state.borrow().liked.contains(&id);
        self.user_like(id, !liked);
    }

    pub fn toggle_like_of_likes(&self, i: usize) {
        let id = {
            let st = self.0.state.borrow();
            st.lib_index(i).and_then(|k| st.lib.tracks.get(k)).map(|t| t.id)
        };
        if let Some(id) = id {
            self.toggle_like(id);
        }
    }

    /// The bar's heart: the current track, or the restored one.
    pub fn toggle_like_of_bar(&self) {
        let (id, liked) = {
            let st = self.0.state.borrow();
            let id = st.current.or(st.lib.now_playing.as_ref().map(|n| n.track.id));
            (id, st.np_liked)
        };
        if let Some(id) = id {
            self.user_like(id, !liked);
        }
    }

    /// Whether the bar's track is liked; None when it can't be liked (a local file, or no
    /// track): what the Like remote command and the Dock menu offer.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn bar_like_state(&self) -> Option<bool> {
        let st = self.0.state.borrow();
        let id = st.current.or(st.lib.now_playing.as_ref().map(|n| n.track.id))?;
        let track = st.queue.iter().find(|t| t.id == id).or_else(|| st.lib.track(id))?;
        (!track.local).then_some(st.np_liked)
    }

    fn list_track(&self, list: &str, i: usize) -> Option<Track> {
        self.0.inner.borrow().lists.get(list).and_then(|l| l.tracks.get(i).cloned())
    }

    fn like_in_list(&self, list: &str, i: usize) {
        if let Some(t) = self.list_track(list, i).filter(|t| !t.local) {
            self.toggle_like(t.id);
        }
    }

    fn pick(&self, list: &str, i: usize) {
        let Some(t) = self.list_track(list, i) else { return };
        {
            let mut inner = self.0.inner.borrow_mut();
            if !inner.picks.remove(&t.id) {
                inner.picks.insert(t.id);
            }
            let picked = inner.picks.contains(&t.id);
            if let Some(l) = inner.lists.get(list) {
                if let Some(mut row) = l.model.row_data(i) {
                    row.item.picked = picked;
                    l.model.set_row_data(i, row);
                }
            }
        }
        self.refresh_picks();
    }

    /// The page's select-all bar and the hero's "Add N to Playlist": the picked share of
    /// the main list as it shows now (0 none, 1 all, 2 some) and the bar's label.
    fn refresh_picks(&self) {
        let (picked, total) = {
            let inner = self.0.inner.borrow();
            let n = inner.lists.get("main").map_or(0, |l| l.tracks.len());
            let k =
                inner.lists.get("main").map_or(0, |l| l.tracks.iter().filter(|t| inner.picks.contains(&t.id)).count());
            (k, n)
        };
        if let Some(ui) = self.0.ui.upgrade() {
            let g = ui.global::<crate::Pages>();
            g.set_picked_count(picked as i32);
            g.set_select_all_state(if picked == 0 {
                0
            } else if picked == total {
                1
            } else {
                2
            });
            g.set_select_all_label(format!("Select all {}", model::grouped(total)).into());
        }
    }

    /// The select-all bar: everything shown is picked unless it already all is (the Liked
    /// Tracks page's rule), the rows follow and the bar recounts.
    fn toggle_select_all(&self) {
        let all = {
            let inner = self.0.inner.borrow();
            let tracks = inner.lists.get("main").map(|l| &l.tracks);
            let all = tracks.is_some_and(|t| !t.is_empty() && t.iter().all(|t| inner.picks.contains(&t.id)));
            if let Some(l) = inner.lists.get("main") {
                for i in 0..l.model.row_count() {
                    if let Some(mut row) = l.model.row_data(i) {
                        if row.item.picked == all {
                            row.item.picked = !all;
                            l.model.set_row_data(i, row);
                        }
                    }
                }
            }
            all
        };
        {
            let mut inner = self.0.inner.borrow_mut();
            let ids: Vec<i64> =
                inner.lists.get("main").map(|l| l.tracks.iter().map(|t| t.id).collect()).unwrap_or_default();
            for id in ids {
                if all {
                    inner.picks.remove(&id);
                } else {
                    inner.picks.insert(id);
                }
            }
        }
        self.refresh_picks();
    }

    /// Pause or resume what plays. False: there is nothing to resume (no player, nothing
    /// current, or the queue played to its end, where a play button starts over).
    fn toggle_current(&self) -> bool {
        let mut done = false;
        self.act(|t| {
            if t.current().is_none() || t.status == crate::playback::Status::Ended {
                return vec![];
            }
            done = true;
            t.toggle_play()
        });
        if done {
            self.0.inner.borrow_mut().remote.play_when_loaded = None;
        }
        done
    }

    /// A card's play button: what is playing pauses and resumes, anything else starts.
    fn play_card(&self, key: &str) {
        let current = build::card_playing(&self.0.inner.borrow(), &self.0.state.borrow(), key).0;
        if !(current && self.toggle_current()) {
            self.start_card(key);
        }
    }

    /// The play circle of a track tile (Jump Back In, Feed): it shows pause for the player's
    /// track whichever list that came from, so it pauses it.
    fn play_tile(&self, list: &str, i: usize) {
        let current = {
            let playing = self.0.state.borrow().current;
            playing.is_some() && self.list_track(list, i).map(|t| t.id) == playing
        };
        if !(current && self.toggle_current()) {
            self.play_list(list, Some(i), None);
        }
    }

    fn start_card(&self, key: &str) {
        // A playlist card carries a few tracks: play from the full playlist (PlaylistCard.playAll).
        if let Some(Page::Pushed(Route::Playlist(id))) = Page::parse(key) {
            if self.load_before_playing(id) {
                return;
            }
        }
        let tracks = {
            let st = self.0.state.borrow();
            match Page::parse(key) {
                Some(Page::Pushed(Route::Playlist(id))) => {
                    st.lib.playlist(id).map(|p| (st.lib.playlist_tracks(p), key.to_string(), p.title.clone(), None))
                }
                Some(Page::Pushed(Route::Track(id))) => {
                    // Track cards play their shelf (Trending) from that track.
                    let shelf = st.lib.tracks_for(&st.lib.home.trending);
                    let i = shelf.iter().position(|t| t.id == id);
                    Some((shelf, "charts:trending".to_string(), "Trending".to_string(), i))
                }
                _ => None,
            }
        };
        if let Some((tracks, context, title, i)) = tracks {
            self.play_tracks(tracks, i, None, &context, &title);
        }
    }

    // ------------------------------------------------------------ page controls

    /// Start on `section` (Router.selection's default), before the first page is built.
    pub fn start_on(&self, section: Section) {
        self.0.inner.borrow_mut().router.select(section);
    }

    /// The Playlists title: hide or show the section (`sidebar.showPlaylists`).
    fn toggle_playlists(&self) {
        {
            let mut inner = self.0.inner.borrow_mut();
            inner.show_playlists = !inner.show_playlists;
            if let Some(p) = &inner.prefs {
                p.set_show_playlists(inner.show_playlists);
            }
        }
        if let Some(ui) = self.0.ui.upgrade() {
            let selection = self.0.inner.borrow().router.selection.clone();
            self.sidebar_entries(&ui, &selection);
        }
    }

    /// A track dragged onto a sidebar playlist (Sidebar.swift's dropDestination): added
    /// through the playlist library like "Add to Playlist". `row` is the row of `list`
    /// ("likes": Liked Tracks as shown), `entry` the sidebar entry it landed on.
    pub fn drop_track(&self, list: &str, row: usize, entry: usize) {
        let Some(Some(Section::Playlist(playlist))) = self.0.inner.borrow().sidebar_map.get(entry).cloned() else {
            return;
        };
        let track = if list == "likes" {
            let st = self.0.state.borrow();
            st.lib_index(row).and_then(|k| st.lib.tracks.get(k)).cloned()
        } else {
            self.list_track(list, row)
        };
        let Some(track) = track else { return };
        let title = self.0.state.borrow().lib.playlist(playlist).map(|p| p.title.clone()).unwrap_or_default();
        if let Some(services) = self.writes("add to playlists") {
            services.add_to_playlist(vec![track.id], playlist, title);
        }
    }

    /// ChartsView's `charts.kind` / `charts.genre`: what the page shows is remembered.
    fn save_charts(&self) {
        let inner = self.0.inner.borrow();
        let Some(prefs) = &inner.prefs else { return };
        let kind = if inner.charts_kind == 1 { "buzzing" } else { "trending" };
        let st = self.0.state.borrow();
        let genres = build::chart_genres(&st.lib, kind);
        if let Some(g) = genres.get(inner.charts_genre.min(genres.len().saturating_sub(1))) {
            prefs.set_charts(kind, &g.id);
        }
    }

    fn chip(&self, i: usize) {
        let kind = self.0.ui.upgrade().map(|ui| ui.global::<crate::Pages>().get_kind());
        {
            let mut inner = self.0.inner.borrow_mut();
            match kind {
                Some(PageKind::Profile | PageKind::User) => inner.profile_tab = Some(i),
                Some(PageKind::Playlists | PageKind::Albums) => inner.playlists_filter = i,
                Some(PageKind::Unavailable) => inner.unavailable_all = i == 1,
                Some(PageKind::Search) => inner.search_scope = i,
                Some(PageKind::Charts) => {
                    let st = self.0.state.borrow();
                    let kind = |i| if i == 1 { "buzzing" } else { "trending" };
                    inner.charts_genre = if st.lib.remote && inner.charts_kind != i {
                        // The genre carries over when the other kind has it (Soul is R&B).
                        let genres = build::chart_genres(&st.lib, kind(inner.charts_kind));
                        let id = genres.get(inner.charts_genre).map(|g| g.id.clone()).unwrap_or_default();
                        build::chart_genre_index(&st.lib, &id, kind(i))
                    } else if st.lib.remote {
                        inner.charts_genre
                    } else {
                        0
                    };
                    inner.charts_kind = i;
                }
                Some(PageKind::Equalizer) => inner.eq.pick(i),
                _ => {}
            }
        }
        if kind == Some(PageKind::Equalizer) {
            return self.eq(|_| {});
        }
        if kind == Some(PageKind::Charts) {
            self.save_charts();
        }
        self.show();
    }

    fn genre(&self, i: usize) {
        self.0.inner.borrow_mut().charts_genre = i;
        self.save_charts();
        self.show();
    }

    fn eq(&self, f: impl FnOnce(&mut eq::EqState)) {
        let (active, sound_changed, processing, enabled, tip) = {
            let mut inner = self.0.inner.borrow_mut();
            let before = inner.eq.active();
            f(&mut inner.eq);
            if let Some(p) = &*self.0.persist.borrow() {
                p.equalizer(inner.eq.to_saved());
            }
            let active = inner.eq.active();
            (active.clone(), active != before, inner.eq.is_processing(), inner.eq.enabled, inner.eq.tip())
        };
        // Picking a point or switching the band shown changes nothing the engine plays.
        if sound_changed {
            if let Some(p) = self.player() {
                p.set_eq(active);
            }
        }
        let Some(ui) = self.0.ui.upgrade() else { return };
        ui.set_eq_active(processing);
        ui.set_eq_enabled(enabled);
        ui.set_eq_tip(tip.into());
        let g = ui.global::<crate::Pages>();
        let audio = self.0.state.borrow().audio;
        build::eq_view(&self.0.inner.borrow(), &g, audio);
    }

    fn download(&self, row: usize, what: &str) {
        if let Some(entry) = what.strip_prefix("unavailable:") {
            return self.unavailable_menu(row / 1000, row % 1000, entry.parse().unwrap_or(-1));
        }
        if let Some(services) = self.services().filter(|s| s.has_downloads()) {
            // The manager's events update the rows.
            let Some(id) = self.0.inner.borrow().downloads.get(row).map(|d| d.track_id) else { return };
            match what {
                "pause" => services.pause(id),
                "resume" => services.resume(id),
                "retry" => services.retry(id),
                "cancel" => self.remove_downloads(&services, vec![id]),
                _ => {}
            }
            return;
        }
        {
            let mut inner = self.0.inner.borrow_mut();
            let Some(d) = inner.downloads.get_mut(row) else { return };
            match what {
                "pause" => d.state = "paused".into(),
                "resume" => d.state = "downloading".into(),
                "retry" => {
                    d.state = "queued".into();
                    d.message = None;
                }
                "cancel" => {
                    inner.downloads.remove(row);
                }
                _ => {}
            }
        }
        self.show();
    }

    #[cfg(test)]
    pub(crate) fn set_unavailable(&self, entries: Vec<model::Unavailable>) {
        self.0.inner.borrow_mut().unavailable = entries;
    }

    /// The track of a line's menu (its numbers as the page sends them).
    #[cfg(test)]
    pub(crate) fn unavailable_at(&self, group: usize, index: usize) -> Option<i64> {
        let sent = group * 1000 + index;
        let i = self.unavailable_index(sent / 1000, sent % 1000)?;
        Some(self.0.inner.borrow().unavailable[i].track_id)
    }

    /// The entry of a line, by its group and place.
    fn unavailable_index(&self, group: usize, row: usize) -> Option<usize> {
        let inner = self.0.inner.borrow();
        match inner.unavailable_all {
            // One group, however long: the number is the place in it.
            true => build::unavailable_newest(&inner.unavailable).get(group * 1000 + row).copied(),
            false => build::unavailable_groups(&inner.unavailable).get(group).and_then(|g| g.get(row).copied()),
        }
    }

    fn unavailable_menu(&self, group: usize, row: usize, entry: i32) {
        let Some(index) = self.unavailable_index(group, row) else { return };
        let (known, playlist, title) = {
            let inner = self.0.inner.borrow();
            let e = &inner.unavailable[index];
            (
                e.title.is_some(),
                e.playlist,
                [e.artist.clone(), e.title.clone()].into_iter().flatten().collect::<Vec<_>>().join(" "),
            )
        };
        let (back, track) = {
            let e = &self.0.inner.borrow().unavailable[index];
            (e.restored_at.is_some(), e.track_id)
        };
        if back {
            match entry {
                0 => self.open(&format!("track:{track}")),
                1 => {
                    self.copy_plain(&track.to_string());
                }
                3 => self.remove_unavailable_entry(index),
                _ => {}
            }
            return;
        }
        // Entries per UnavailableRowView: [Find Re-uploads,] [Open Playlist,] Copy Track ID, -, Remove / Dismiss.
        let mut names: Vec<&str> = Vec::new();
        if known {
            names.push("find");
        }
        if playlist.is_some() {
            names.push("playlist");
        }
        names.extend(["copy", "-", "remove"]);
        match names.get(entry as usize).copied() {
            Some("find") => self.search(&title),
            Some("playlist") => self.open(&format!("playlist:{}", playlist.unwrap_or_default())),
            Some("copy") => {
                let id = self.0.inner.borrow().unavailable[index].track_id;
                self.copy_plain(&id.to_string());
            }
            Some("remove") => self.remove_unavailable_entry(index),
            _ => {}
        }
    }

    fn action(&self, a: &str) {
        let (name, arg) = a.split_once(':').unwrap_or((a, ""));
        if self.remote_action(name, arg) || self.menu_action(name) {
            return;
        }
        match name {
            "play-all" => self.play_page(Some(false)),
            "shuffle" => self.play_page(Some(true)),
            "search" => self.search(arg),
            // A link in a description or bio: only web and mail addresses open.
            "link" => self.open_link(crate::markdown::safe_link(arg)),
            "clear-recent" => {
                self.0.inner.borrow_mut().recent.clear();
                self.save_recent();
                self.show();
            }
            "genre" => {
                // Browse Genres → Charts (trending) of that genre.
                {
                    let mut inner = self.0.inner.borrow_mut();
                    inner.charts_kind = 0;
                    inner.charts_genre = arg.parse::<usize>().map_or(0, |i| i + 1);
                    inner.router.select(Section::Charts);
                }
                self.save_charts();
                self.show();
            }
            "clear-history" => self.ask_clear_history(),
            "like-comment" => {
                if let Ok(id) = arg.parse() {
                    self.like_comment(id);
                }
            }
            "edit-profile" => self.edit_profile(),
            "upload" => self.upload(),
            "follow" => {
                if let Some(id) = self.current_user() {
                    self.follow_user(id);
                }
            }
            "like" => self.like_page(),
            // The page's list nears its end (or its footer's Retry).
            "page-more" => self.page_more(),
            "repost" if arg.is_empty() => {
                if let Some(id) = self.current_track() {
                    self.repost_track(id);
                }
            }
            // A feed card's repost button (its row in the main list).
            "repost" => {
                if let Some(t) = arg.parse().ok().and_then(|i| self.list_track("main", i)) {
                    self.repost_track(t.id);
                }
            }
            "repost-now" => self.repost_now(),
            "filter" => {
                self.0.inner.borrow_mut().filter = arg.to_string();
                self.show();
            }
            "sort" => {
                self.0.inner.borrow_mut().sort = arg.parse().unwrap_or(0);
                self.show();
            }
            "eq-toggle" => self.eq(|e| e.enabled = !e.enabled),
            "eq-add" => self.eq(|e| e.add_band(1000.0, 3.0)),
            "eq-add-at" => {
                let mut it = arg.split(':').map(|v| v.parse::<f64>().unwrap_or(0.5));
                let (x, y) = (it.next().unwrap_or(0.5), it.next().unwrap_or(0.5));
                self.eq(|e| e.add_band_at(x, y));
            }
            "eq-remove-band" => self.eq(|e| e.remove_band()),
            "eq-flatten" => self.eq(|e| e.flatten()),
            "eq-revert" => self.eq(|e| e.revert()),
            "eq-auto" => self.eq(|e| e.auto_preamp()),
            // Save as Preset… asks for a name (EqualizerView's "Save Preset" alert).
            "eq-save" => self.set_dialog(dialogs::Dialog::SavePreset, "Save Preset", ""),
            // "Update “name”": the sound being edited goes into the selected saved preset.
            "eq-update" => {
                let id = self.0.inner.borrow().eq.selected_custom().map(|p| p.id.clone());
                if let Some(id) = id {
                    self.eq(|e| e.overwrite(&id));
                    self.show();
                }
            }
            "queue-clear" => self.act(|t| {
                t.clear_up_next();
                vec![]
            }),
            "pause-all" | "resume-all" | "cancel-all" | "retry-failed" | "clear-failed"
                if self.services().is_some_and(|s| s.has_downloads()) =>
            {
                let services = self.services().expect("checked");
                match name {
                    "pause-all" => services.pause_all(),
                    "resume-all" => services.resume_all(),
                    "cancel-all" => services.cancel_all(),
                    "clear-failed" => services.clear_failed(),
                    _ => services.retry_failed(),
                }
            }
            "station" => {
                let t = self.current_track().and_then(|id| self.0.state.borrow().lib.track(id).cloned());
                if let Some(t) = t {
                    self.start_station(t);
                }
            }
            "download" if self.services().is_some() => self.download_page(),
            "pause-all" | "resume-all" | "cancel-all" | "retry-failed" | "clear-failed" => {
                {
                    let mut inner = self.0.inner.borrow_mut();
                    match name {
                        "cancel-all" => inner.downloads.clear(),
                        "clear-failed" => inner.downloads.retain(|d| d.state != "failed"),
                        _ => {
                            for d in inner.downloads.iter_mut() {
                                match (name, d.state.as_str()) {
                                    ("pause-all", "downloading" | "queued") => d.state = "paused".into(),
                                    ("resume-all", "paused") => d.state = "downloading".into(),
                                    ("retry-failed", "failed") => {
                                        d.state = "queued".into();
                                        d.message = None;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
                self.show();
            }
            "sign-in" => self.sheet(1),
            "toggle-playlists" => self.toggle_playlists(),
            "go-current" => self.go_to_current_track(),
            "settings" => self.open_settings(),
            "new-playlist" => self.new_playlist(Vec::new()),
            "new-album" => self.new_album(),
            "edit-playlist" => self.edit_playlist(),
            "add-picked" => {
                let ids = self.picked(true);
                self.add_to_playlist(ids);
            }
            "add-folder" => self.add_music_folder(),
            "rescan" => self.rescan_local(),
            "check-now" => self.check_unavailable(),
            "remove-all-unavailable" => self.remove_all_unavailable(),
            "retry" | "refresh" => {
                crate::art::retry_failed();
                self.0.inner.borrow_mut().phase = 0;
                self.retry_remote();
                self.show();
            }
            "seek" => {
                let f: f32 = arg.parse().unwrap_or(0.0);
                let current = self.current_track().is_some() && self.0.state.borrow().current == self.current_track();
                if current {
                    self.act(|t| t.seek_fraction(f));
                } else if let Some(id) = self.current_track() {
                    // WaveformScrubber.seek: the track alone, from where it was clicked (the
                    // engine keeps a seek that arrives while it loads).
                    let Some(track) = self.0.state.borrow().lib.track(id).cloned() else { return };
                    let title = track.title.clone();
                    self.play_tracks(vec![track], Some(0), None, &format!("track:{id}"), &title);
                    self.act(|t| t.seek_fraction(f));
                }
            }
            "more" => self.more_menu(arg.parse().unwrap_or(-1)),
            _ => self.toast_error(match name {
                "download" => "Downloads need the engine's offline store (not in this build yet).",
                "comment" | "reply" | "delete-comment" => "Comments need the official login (not in this build yet).",
                "seek-comment" => "Play the track to jump to a comment.",
                _ => "Not in this build yet.",
            }),
        }
    }

    fn more_menu(&self, entry: i32) {
        let kind = self.0.ui.upgrade().map(|ui| ui.global::<crate::Pages>().get_kind());
        let tracks = self.0.inner.borrow().lists.get("main").map(|l| l.tracks.clone()).unwrap_or_default();
        let own = self.0.ui.upgrade().is_some_and(|ui| ui.global::<crate::Pages>().get_hero().own);
        if let Some(act) = kind.and_then(|k| links::link_entry(k, entry, own)) {
            return self.page_link_act(act);
        }
        if kind == Some(PageKind::Playlist) {
            match (own, entry) {
                (true, 0) => self.edit_playlist(),
                (true, 1) => self.toggle_privacy(),
                (true, 5) => {
                    if let Some(p) = self.current_playlist() {
                        self.delete_dialog(p.id);
                    }
                }
                (true, 2) | (false, 0) => self.enqueue(tracks, true),
                (true, 3) | (false, 1) => self.enqueue(tracks, false),
                (false, 2) => {
                    if let Some(p) = self.current_playlist() {
                        self.repost_playlist(p.id);
                    }
                }
                _ => self.toast_error("Not in this build yet."),
            }
        }
    }

    /// Downloads of tracks SoundCloud took down are the only copies left: they are never
    /// removed silently (`OfflineManager::remove` refuses), the user is asked first.
    fn remove_downloads(&self, services: &Arc<Services>, ids: Vec<i64>) {
        let protected: Vec<i64> = ids.into_iter().filter(|&id| !services.remove(id)).collect();
        if !protected.is_empty() {
            self.ask(Confirm::ProtectedRemoval(protected));
        }
    }

    /// Download `ids` (the track menu, the page button, Liked Tracks' header).
    fn download_ids(&self, ids: Vec<i64>) {
        let Some(services) = self.services() else { return };
        if ids.is_empty() {
            return;
        }
        let title = match ids[..] {
            [id] => self.0.state.borrow().lib.track(id).map(|t| t.title.clone()),
            _ => None,
        };
        // AppModel.download's wording.
        self.toast(&match title {
            Some(title) => format!("Downloading “{title}”"),
            None => format!("Downloading {}", model::plural(ids.len(), "track")),
        });
        services.download(ids);
    }

    /// Show a confirmation; `confirm_answered` carries it out.
    fn ask(&self, what: Confirm) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let info = what.info();
        self.0.inner.borrow_mut().confirm = Some(what);
        ui.global::<crate::Pages>().set_confirm(info);
    }

    fn confirm_answered(&self, yes: bool) {
        let Some(what) = self.0.inner.borrow_mut().confirm.take() else { return };
        if let Some(ui) = self.0.ui.upgrade() {
            ui.global::<crate::Pages>().set_confirm(crate::ConfirmInfo::default());
        }
        if !yes {
            return;
        }
        if what == Confirm::ClearHistory {
            return self.clear_history();
        }
        if what == Confirm::SignOut {
            return self.sheet_action("sign-out");
        }
        let Some(services) = self.services() else { return };
        match what {
            Confirm::ProtectedRemoval(ids) => ids.into_iter().for_each(|id| services.remove_confirmed(id)),
            Confirm::ClearHistory | Confirm::SignOut => {}
            Confirm::RemoveAllUnavailable { .. } => self.remove_all_unavailable_confirmed(),
            Confirm::UnlikeUnavailable(track) => self.unlike_unavailable_confirmed(track),
            Confirm::RemoveAllDownloads(_) => {
                let kept = services.remove_all_downloads();
                if kept > 0 {
                    self.toast(&format!("Kept {} of tracks SoundCloud took down", download_count(kept)));
                }
            }
        }
    }

    /// The page's download button: its main list (or the track).
    fn download_page(&self) {
        let ids: Vec<i64> = match self.current_track() {
            Some(id) => vec![id],
            None => {
                let inner = self.0.inner.borrow();
                inner
                    .lists
                    .get("main")
                    .map(|l| l.tracks.iter().filter(|t| !t.local).map(|t| t.id).collect())
                    .unwrap_or_default()
            }
        };
        self.download_ids(ids);
    }

    /// Liked Tracks' header: sync (0) and download (1) through the engine.
    pub fn likes_header(&self, action: i32) -> bool {
        let Some(services) = self.services() else { return false };
        match action {
            0 => {
                // The header's spinner and "Syncing…" say it; a click while one runs waits.
                if !self.0.state.borrow().likes.syncing {
                    services.resync_likes();
                }
            }
            _ => {
                let ids: Vec<i64> =
                    self.0.state.borrow().shown().iter().filter(|t| !t.unavailable).map(|t| t.id).collect();
                self.download_ids(ids);
            }
        }
        true
    }

    /// The likes sync started, ended or was forgotten: Liked Tracks' body follows
    /// (the header is main.rs's).
    pub fn likes_status_changed(&self) {
        if matches!(self.0.inner.borrow().router.page(), Page::Root(Section::Likes)) {
            self.show();
        }
    }

    /// `--signed-out`: Liked Tracks shows its signed-out state even with the fixture's likes.
    pub fn demo_signed_out(&self) {
        self.0.inner.borrow_mut().demo_signed_out = true;
    }

    /// The page's Play / Shuffle: its main list from the start.
    fn play_page(&self, shuffle: Option<bool>) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let g = ui.global::<crate::Pages>();
        // Play on the page that is playing pauses and resumes, like its card.
        if shuffle == Some(false) && g.get_hero().current && self.toggle_current() {
            return;
        }
        let kind = g.get_kind();
        if kind == PageKind::Profile || kind == PageKind::User {
            // A profile's play button plays the shown tab, or its popular tracks.
            return self.play_list("main", None, shuffle);
        }
        if kind == PageKind::Track {
            // The track, then its related tracks (TrackPage's play).
            let (tracks, id) = {
                let inner = self.0.inner.borrow();
                let st = self.0.state.borrow();
                let id = self.current_track();
                let mut v: Vec<Track> = id.and_then(|id| st.lib.track(id).cloned()).into_iter().collect();
                v.extend(inner.lists.get("side").map(|l| l.tracks.clone()).unwrap_or_default());
                (v, id)
            };
            let Some(id) = id else { return };
            return self.play_tracks(tracks, Some(0), None, &format!("track:{id}"), "Track");
        }
        self.play_list("main", None, shuffle);
    }

    fn like_page(&self) {
        let page = self.0.inner.borrow().router.page();
        match page {
            Page::Pushed(Route::Track(id)) => self.toggle_like(id),
            Page::Pushed(Route::Playlist(id)) | Page::Root(Section::Playlist(id)) => self.toggle_playlist_like(id),
            _ => self.show(),
        }
    }

    fn current_track(&self) -> Option<i64> {
        match self.0.inner.borrow().router.page() {
            Page::Pushed(Route::Track(id)) => Some(id),
            _ => None,
        }
    }

    fn current_user(&self) -> Option<i64> {
        match self.0.inner.borrow().router.page() {
            Page::Pushed(Route::User(id)) => Some(id),
            _ => None,
        }
    }

    fn sheet_action(&self, what: &str) {
        if self.account_action(what) || self.settings_action(what) {
            return;
        }
        match what {
            "profile" => {
                self.sheet(0);
                self.0.inner.borrow_mut().router.select(Section::Profile);
                self.show();
            }
            "sign-in" | "add-account" => self.sheet(1),
            "remove-downloads" => match self.services().filter(|s| s.has_downloads()) {
                Some(_) => {
                    let ready = self.0.state.borrow().lib.downloaded_ids().len();
                    if ready == 0 {
                        self.toast("No downloads to remove");
                    } else {
                        self.ask(Confirm::RemoveAllDownloads(ready));
                    }
                }
                None => self.toast_error("Downloads need the engine's offline store (not in this build yet)."),
            },
            "sign-out" => {
                self.0.inner.borrow_mut().signed_in = false;
                if let Some(ui) = self.0.ui.upgrade() {
                    ui.global::<crate::Pages>().set_signed_in(false);
                }
                self.sheet(0);
                self.show();
            }
            _ => self.toast_error("Signing in needs the engine's session support (not in this build yet)."),
        }
    }
}

/// The TrackItem for a page row (the Liked Tracks row's struct, filled from any list).
/// `side`: the points the cover is drawn at; None leaves it out (a long list's rows look
/// their cover up as they scroll into view, `covers.rs`).
fn track_item(inner: &mut Inner, st: &State, t: &Track, number: Option<usize>, side: Option<f32>) -> TrackItem {
    let (artwork, has_artwork) = match side {
        Some(side) => build::art(inner, st, &t.artwork, side),
        None => (Image::default(), false),
    };
    TrackItem {
        number: number.map(|n| s(n.to_string())).unwrap_or_default(),
        title: s(t.title.clone()),
        artist: s(t.artist.clone()),
        verified: t.verified,
        plays: s(t.plays_text.clone().or(t.plays.map(model::compact)).unwrap_or_default()),
        duration: s(model::time(t.duration_ms)),
        artwork,
        has_artwork,
        liked: st.liked.contains(&t.id),
        reposted: st.reposted.contains(&t.id),
        downloaded: t.downloaded,
        picked: inner.picks.contains(&t.id),
        current: st.current == Some(t.id),
        playing: st.current == Some(t.id) && st.playing,
        snippet: t.snippet,
        unavailable: t.unavailable,
        selected: false,
    }
}

#[cfg(test)]
mod card_tests;

#[cfg(test)]
mod play_tests {
    use super::*;

    fn list() -> Vec<Track> {
        vec![
            Track { id: 1, unavailable: true, ..Default::default() },
            Track { id: 2, ..Default::default() },
            Track { id: 3, ..Default::default() },
        ]
    }

    /// A blocked liked track above the clicked row used to shift the filtered list, so
    /// the row index started the wrong track and the pause toggle never matched.
    #[test]
    fn a_blocked_track_above_the_row_does_not_shift_its_index() {
        let tracks = list();
        // The queue keeps every row, so index 2 is still track 3.
        let ids: Vec<i64> = queue_items(&tracks).iter().map(|q| q.id).collect();
        assert_eq!(ids, [1, 2, 3]);
        // Clicking the playing row of the same list toggles pause.
        assert!(is_playing_row("likes", "likes", None, tracks.get(2), Some(3)));
        // Another row, another list, or an explicit shuffle starts a new queue.
        assert!(!is_playing_row("likes", "likes", None, tracks.get(1), Some(3)));
        assert!(!is_playing_row("playlist:1", "likes", None, tracks.get(2), Some(3)));
        assert!(!is_playing_row("likes", "likes", Some(true), tracks.get(2), Some(3)));
        assert!(!is_playing_row("likes", "likes", None, None, Some(3)));
    }
}
