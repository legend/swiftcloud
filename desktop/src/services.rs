//! The engine's network services behind the pages, when the window has a token and an
//! app database (`--db` / SWIFTCLOUD_DB): the same wiring as CoreKit's `AppCore`.
//!
//! - At launch: identity (`me`, cached like SessionStore), then likes (`LikesLibrary`,
//!   with unavailable detection and the playlists drop check) and the playlist library,
//!   all into the cache; the window then reloads its `Library` from the database.
//! - Search, Charts, Home, Feed and a track's comments ask `Catalog` for what they show
//!   (`pages/feed.rs` keeps the paging); posting and deleting comments are writes.
//! - Downloads: `OfflineManager` on the cache's download index (`CacheStore` hooks),
//!   playing finished downloads from disk through the player's resolver.
//!
//! Account writes (likes, playlists, comments) go through the engine's `LikesLibrary` and
//! `PlaylistLibrary` (the 500-track parts rules) on the official API; sign-in is the
//! broker flow of `OfficialSession` (`signin.rs` brings the browser's callback back)
//! plus a pasted session token (`swiftcloud_core::session`). Failures roll the UI back and
//! show Swift's wording (`Error::describe`).
//!
//! Everything runs on worker threads; results come back to the UI thread through
//! `ServiceEvent`s (`install_ui`). Download progress is coalesced per track and
//! delivered at most every 200 ms, so a big queue can't flood the event loop.
//! Failures arrive as `Toast`s. Nothing here logs a token: the engine's errors carry
//! status codes and messages only.
//!
//! `--api-base URL` points api-v2 at another host (`swiftcloud-cli mock-api`): the client id
//! is then pinned (no scrape of soundcloud.com), so the whole network path runs
//! against the local mock.

pub mod edit;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::Duration;

use swiftcloud_core::api::ApiClient;
use swiftcloud_core::auth::{OfficialSession, SessionRefresher};
use swiftcloud_core::browser::{self, BrowserKind};
use swiftcloud_core::cache::CacheStore;
use swiftcloud_core::catalog::Catalog;
use swiftcloud_core::dto::{FeedKind, SelectionItem, TrackInfo};
use swiftcloud_core::error::Error;
use swiftcloud_core::library_edit::PlaylistLibrary;
use swiftcloud_core::model::Track;
use swiftcloud_core::offline::{OfflineConfig, OfflineEvent, OfflineManager, OfflineStatus};
use swiftcloud_core::offline_store::OfflineStore;
use swiftcloud_core::stream::StreamResolver;
use swiftcloud_core::stream_cache::StreamCache;
use swiftcloud_core::sync::{
    AccountProvider, FollowLibrary, LikesLibrary, LikesSync, RepostLibrary, UnavailableLibrary,
};
use swiftcloud_core::sync_store::SyncStore;
use swiftcloud_core::waveform::WaveformStore;

use crate::db::{Converter, Database};
use crate::model::{self, LibrarySource};

/// What the workers tell the window.
pub enum ServiceEvent {
    /// The edit sheets' (pages/edit.rs).
    Edit(Box<edit::EditEvent>),
    /// The library after a sync, read back from the database.
    Library(Box<model::Library>),
    Search {
        query: String,
        result: Result<model::SearchResults, String>,
    },
    /// A page of a Search scope (1 Tracks … 4 Albums); the first replaces what the scope
    /// holds, later ones append.
    SearchScope {
        query: String,
        scope: usize,
        first: bool,
        result: Result<Box<IdsPage>, String>,
    },
    /// A pasted link resolved (None: it points at nothing the app shows).
    Resolved {
        url: String,
        result: Result<Option<Box<ResolvedLink>>, String>,
    },
    /// Autocomplete for what the sidebar field says.
    Suggestions {
        query: String,
        items: Vec<String>,
    },
    Chart {
        kind: String,
        genre: String,
        result: Result<Vec<model::Track>, String>,
    },
    /// The Home rows (selections and trending).
    Home(Result<Box<HomeData>, String>),
    /// A page of the feed: the first replaces what the page holds, later ones append.
    Feed {
        first: bool,
        result: Result<Box<FeedPage>, String>,
    },
    /// A comment or reply went through (the composer clears) or didn't (it keeps the text).
    CommentDone {
        track: i64,
        posted: bool,
    },
    /// A page of a track's comments (the first also after a post or a delete).
    Comments {
        track: i64,
        first: bool,
        result: Result<Box<CommentsPage>, String>,
    },
    /// The people the account follows who liked `track` (TrackPage's liked-by line).
    Likers {
        track: i64,
        users: Vec<model::User>,
    },
    /// The cover found for a playlist that had none (None: there is none to find).
    PlaylistCover {
        id: i64,
        url: Option<String>,
    },
    /// A playlist fetched in full (opened from a card that carried a few tracks).
    Playlist {
        id: i64,
        result: Result<Box<PlaylistFetch>, String>,
    },
    /// The listening history changed on the server side's merge: the track ids newest
    /// first (each once) and the rows the window may not know yet.
    History {
        ids: Vec<i64>,
        tracks: Vec<model::Track>,
    },
    /// Tracks related to one (Autoplay at the queue's end): the playable ones.
    AutoplayRelated {
        track_id: i64,
        result: Result<Vec<model::Track>, String>,
    },
    /// Tracks related to the one a station started from (Start Station): the playable ones.
    StationRelated {
        track_id: i64,
        result: Result<Vec<model::Track>, String>,
    },
    /// A track's waveform (None: it couldn't be fetched; the row keeps its placeholder).
    Waveform {
        id: i64,
        samples: Option<Vec<f32>>,
    },
    /// Latest status per download (coalesced).
    Downloads(Vec<OfflineStatus>),
    Downloaded(i64),
    Removed(i64),
    /// A full likes sync started or ended (`LikesLibrary.isRefreshing` / `lastError`). The
    /// library it produced is posted before the end.
    LikesSync(LikesSync),
    /// The likes were forgotten (a sign-out or another account): the next sync starts over.
    LikesReset,
    Toast(String),
    /// A confirmation (non-error look).
    Notice(String),
    /// Local Files: an import or rescan is running (the page shows a spinner).
    Importing(bool),
    /// Unavailable: "Check Now" / "Remove All" are running (their buttons wait).
    UnavailableBusy {
        checking: bool,
        removing: bool,
    },
    /// Add Music Folder on a machine without a folder chooser: ask for the path.
    MusicFolderUnavailable,
    /// Settings > Storage: the sizes, measured off the UI thread.
    Storage(Box<StorageInfo>),
    /// The downloads folder is moving: 0…1.
    Relocating(f64),
    /// The move ended: the new folder, or Swift's "Couldn't move downloads: …".
    Relocated(Result<PathBuf, String>),
    /// The folder chooser answered (Settings > Change…).
    FolderPicked(crate::system::Picked),
    /// A toast offering to read the session from the browsers (it closes them for a
    /// moment, so never without the click); `fallback` is said if nothing is found.
    BrowserReadOffer {
        text: String,
        fallback: &'static str,
    },
    /// A toast with a button (Swift's "Connect" on a write the official API refused).
    ToastAction {
        text: String,
        action: &'static str,
        /// "Open on SoundCloud": the page to open.
        url: Option<String>,
    },
    /// An optimistic like didn't go through: show `liked` again for this track.
    LikeFailed {
        id: i64,
        liked: bool,
    },
    /// The same for a playlist or album.
    PlaylistLikeFailed {
        id: i64,
        liked: bool,
    },
    /// The api-v2 session was refused and couldn't be renewed (`SessionStore.state =
    /// .expired`): "Session expired" in the footer, Reconnect in the account sheet.
    SessionExpired,
    /// The network came back or went away (`OfflineManager.isOnline`).
    Online(bool),
    /// Sign-in / official connection changed: the sheets read `Services::account_state`.
    Account,
    /// Another account is active now (a switch, or a second sign-in): what the pages held
    /// belonged to the other one.
    AccountSwitched,
    /// A session was installed: the sign-in sheet is done (AppModel.didSignIn).
    SignedIn,
    /// A remembered account was removed. `signed_out`: it was the signed-in one and no
    /// other account could take over; `others_left`: accounts remain in the switcher.
    AccountRemoved {
        signed_out: bool,
        others_left: bool,
    },
    /// The playlist was deleted: leave its page.
    PlaylistGone(i64),
    /// A track page's track (TrackPage.load): fetched by id when the cache hasn't it, or
    /// refreshed.
    Track {
        id: i64,
        result: Result<Box<TrackFetch>, String>,
    },
    /// The links a profile shows.
    ProfileLinks(i64, Vec<swiftcloud_core::profile_edit::Link>),
    /// A profile's user, popular tracks and "Fans Also Like" (ProfileView.load).
    Profile {
        id: i64,
        result: Result<Box<ProfileData>, String>,
    },
    /// A page of a profile tab (`tab` is the chip's index: 1 Tracks … 5 Likes); the first
    /// replaces what the tab holds, later ones append.
    ProfileTab {
        id: i64,
        tab: usize,
        first: bool,
        result: Result<Box<IdsPage>, String>,
    },
    /// A page of a user's followers or followings (also the Following page).
    Users {
        id: i64,
        followers: bool,
        first: bool,
        result: Result<Box<IdsPage>, String>,
    },
    /// A track's related tracks (`Catalog.related`, 20).
    Related {
        id: i64,
        result: Result<Box<RelatedFetch>, String>,
    },
    /// Who the account follows and what it reposted, after the launch sync (or emptied by
    /// a sign-out).
    Social(Box<Social>),
    /// An optimistic follow didn't go through: show `following` again for this user.
    FollowFailed {
        id: i64,
        following: bool,
    },
    /// The same for a repost of a track or a playlist.
    RepostFailed {
        id: i64,
        playlist: bool,
        reposted: bool,
    },
}

/// The account's follows and reposts (FollowLibrary, RepostLibrary).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Social {
    pub following: std::collections::HashSet<i64>,
    pub track_reposts: std::collections::HashSet<i64>,
    pub playlist_reposts: std::collections::HashSet<i64>,
}

/// What a fetch brings besides its own rows: everything the rows refer to, so the
/// window can resolve them without the cache.
#[derive(Default)]
pub struct Referenced {
    pub tracks: Vec<model::Track>,
    pub users: Vec<model::User>,
    pub playlists: Vec<model::Playlist>,
}

/// HomeView's two loads.
pub struct HomeData {
    pub selections: Vec<model::Selection>,
    pub trending: Vec<i64>,
    pub referenced: Referenced,
}

pub struct FeedPage {
    pub entries: Vec<model::FeedEntry>,
    pub referenced: Referenced,
    /// The cursor of the next page (None: that was the last).
    pub next: Option<String>,
}

/// A whole playlist: its rows' referents, and the playlist itself with every id.
pub struct PlaylistFetch {
    pub playlist: model::Playlist,
    pub referenced: Referenced,
}

/// A track fetched by id, and its uploader.
pub struct TrackFetch {
    pub track: model::Track,
    pub referenced: Referenced,
}

/// ProfileView.load's three requests. A failed user is the page's error (without a cached
/// copy); a failed top-tracks or related request only leaves its part empty.
pub struct ProfileData {
    pub user: model::User,
    pub popular: Vec<i64>,
    pub related: Vec<i64>,
    pub referenced: Referenced,
}

/// A page of ids (tracks, playlists or users, by what asked), what they refer to, and the
/// cursor of the next page.
pub struct IdsPage {
    pub ids: Vec<i64>,
    pub next: Option<String>,
    pub referenced: Referenced,
}

/// What a pasted link points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolved {
    Track(i64),
    User(i64),
    Playlist(i64),
}

/// A resolved link and what its page needs to show at once.
pub struct ResolvedLink {
    pub to: Resolved,
    pub referenced: Referenced,
}

/// Related tracks in order (their rows are in `referenced`).
pub struct RelatedFetch {
    pub ids: Vec<i64>,
    pub referenced: Referenced,
}

pub struct CommentsPage {
    pub comments: Vec<model::Comment>,
    pub referenced: Referenced,
    pub next: Option<String>,
}

/// The `kind` strings of `model::FeedEntry`.
fn feed_kind(kind: FeedKind) -> &'static str {
    match kind {
        FeedKind::Track => "track",
        FeedKind::TrackRepost => "track_repost",
        FeedKind::TrackLike => "track_like",
        FeedKind::Playlist => "playlist",
        FeedKind::PlaylistRepost => "playlist_repost",
        FeedKind::PlaylistLike => "playlist_like",
        FeedKind::UserFollow => "user_follow",
    }
}

/// An ISO timestamp as Theme.relative shows it ("2 hr. ago").
fn ago(created_at: Option<&str>) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    created_at
        .and_then(swiftcloud_core::cache::swift::parse_iso8601)
        .map(|at| crate::db::relative(now - at as i64))
        .unwrap_or_default()
}

/// What Settings > Storage shows. The folder state is read at once; `sizes` comes with
/// `Services::measure_storage`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StorageInfo {
    pub root: PathBuf,
    pub is_default: bool,
    pub root_available: bool,
    /// Most downloads weren't found at launch (`OfflineManager.folderLooksWrong`).
    pub looks_wrong: bool,
    pub downloads_bytes: u64,
    pub ready: usize,
    pub sizes: crate::storage::Sizes,
    /// The folder "Show Library Folder" reveals (the database's).
    pub library_dir: PathBuf,
    pub measured: bool,
}

/// What the sign-in and account sheets show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AccountState {
    pub signed_in: bool,
    pub official_connected: bool,
    pub official_name: String,
    /// Waiting for the browser to come back.
    pub connecting: bool,
    /// The quiet pass is reading the browsers for a session it can take.
    pub reading: bool,
    /// The browser whose session is being read ("Continue with …" shows a spinner).
    pub importing: Option<BrowserKind>,
    /// An account switch is under way: the switcher's rows wait for it.
    pub switching: bool,
    /// A pasted token is being checked (the spinner beside Cancel).
    pub token_busy: bool,
    /// Why the last "Continue with <browser>" or pasted token failed: the sheet's inline
    /// red line (SignInView.error), cleared by the next attempt or by reopening the sheet.
    pub error: Option<String>,
    /// The error is macOS refusing access to the browser's data: the sheet offers to open
    /// Files & Folders (`privacy-settings`).
    pub error_privacy: bool,
    /// Why the broker's callback failed (`OfficialSession.lastError`): under the Continue
    /// button until the next attempt.
    pub official_error: Option<String>,
    /// The connect worked but left something for the user to do (the library session
    /// couldn't be read from the browsers): said quietly, not as an error — the sheet's
    /// rows are the next step.
    pub official_note: Option<String>,
    /// The session expired and couldn't be renewed: sign in again to keep syncing.
    pub expired: bool,
}

/// What the sign-in sheet shows beyond `AccountState`'s connection flags.
#[derive(Default)]
struct SignInUi {
    token_busy: bool,
    error: Option<String>,
    error_privacy: bool,
    official_error: Option<String>,
    official_note: Option<String>,
}

#[derive(Default)]
struct Outbox {
    events: Vec<ServiceEvent>,
    statuses: HashMap<i64, OfflineStatus>,
}

/// One outbox per process (one window): workers fill it, the UI thread drains it.
fn outbox() -> &'static (Mutex<Outbox>, Condvar) {
    static OUTBOX: OnceLock<(Mutex<Outbox>, Condvar)> = OnceLock::new();
    OUTBOX.get_or_init(Default::default)
}

/// The window's handler for service events (UI thread only).
type UiHandler = Box<dyn Fn(ServiceEvent)>;

thread_local! {
    static UI: RefCell<Option<UiHandler>> = const { RefCell::new(None) };
}

/// The UI thread's handler for service events.
pub fn install_ui(handler: impl Fn(ServiceEvent) + 'static) {
    UI.with(|u| *u.borrow_mut() = Some(Box::new(handler)));
}

fn drain() {
    let (events, statuses) = {
        let mut o = outbox().0.lock().unwrap();
        (std::mem::take(&mut o.events), std::mem::take(&mut o.statuses))
    };
    UI.with(|u| {
        let Some(handler) = &*u.borrow() else { return };
        if !statuses.is_empty() {
            handler(ServiceEvent::Downloads(statuses.into_values().collect()));
        }
        for e in events {
            handler(e);
        }
    });
}

fn post(event: ServiceEvent) {
    outbox().0.lock().unwrap().events.push(event);
    let _ = slint::invoke_from_event_loop(drain);
}

fn toast(text: impl Into<String>) {
    post(ServiceEvent::Toast(text.into()));
}

/// A done action ("Created “Road Trip”"): the checkmark toast.
fn notice(text: impl Into<String>) {
    post(ServiceEvent::Notice(text.into()));
}

/// What the personal pages say when the account is signed in through the connection
/// alone: no soundcloud.com session, so nothing for Home and Feed to read.
const NO_SESSION_NOTE: &str = "Home and Feed read your soundcloud.com session — pick Continue with your browser in the sign-in sheet and the app reads it from there. Your library, search, charts and player work without it.";

/// The expired session's toast, whose button reads the session back from the browser.
const RENEW_OFFER: &str =
    "Your SoundCloud session expired. Renew it from your browser? It closes for a moment and comes back.";

/// Account › Renew Session from Browser… found no session for the account in.
const RENEW_NOT_FOUND: &str = "No browser here is signed in to SoundCloud as this account. Sign in to soundcloud.com in your browser and try again, or sign in from the Account menu.";

/// The connected-only account's toast: the browser's session would add Home and Feed.
const READ_OFFER: &str =
    "Home and Feed need your soundcloud.com session. Read it from your browser? It closes for a moment and comes back.";

/// What the window says when the session expired and no browser holds a SoundCloud
/// session to renew it from.
const EXPIRED_NOTE: &str = "Your SoundCloud session expired, and no browser here is signed in to SoundCloud to renew it. Sign in again to sync your library.";

/// Just signed in: the session reads the library, but likes, reposts, follows, comments
/// and playlist edits need the official API's authorization (the browser round-trip).
/// Ask now, at the moment it matters, instead of at the first failed write later.
fn authorize_prompt(official: &swiftcloud_core::auth::OfficialSession) {
    if !official.is_connected() {
        post(ServiceEvent::ToastAction {
            text: "Authorize SwiftCloud to like, repost and comment".into(),
            action: "Authorize",
            url: None,
        });
    }
}

/// Download statuses: kept per track until the forwarder hands them over.
fn note_status(status: OfflineStatus) {
    let (lock, wake) = outbox();
    lock.lock().unwrap().statuses.insert(status.track_id, status);
    wake.notify_one();
}

/// Wakes the UI for pending statuses, at most every 200 ms.
fn forward_statuses() {
    let (lock, wake) = outbox();
    loop {
        {
            let mut o = lock.lock().unwrap();
            while o.statuses.is_empty() {
                o = wake.wait(o).unwrap();
            }
        }
        let _ = slint::invoke_from_event_loop(drain);
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub struct ServiceConfig {
    /// The soundcloud.com session token (None: signed out; sign in from the window).
    pub token: Option<String>,
    /// api-v2 elsewhere (a mock); pins the client id.
    pub api_base: Option<String>,
    /// --downloads: the downloads folder. None: a scratch folder when the database is a
    /// scratch copy, else the folder the user chose in Settings (`offline.root`), else
    /// Swift's default (`Offline` next to the database).
    pub downloads: Option<PathBuf>,
    pub prefs: Arc<crate::prefs::Prefs>,
}

pub struct Services {
    pub client: Arc<ApiClient>,
    /// The player's resolver (finished downloads play from disk through it).
    pub resolver: Arc<StreamResolver>,
    catalog: Arc<Catalog>,
    store: Arc<CacheStore>,
    db: Arc<Database>,
    account: Arc<RwLock<Option<i64>>>,
    official: Arc<OfficialSession>,
    has_token: AtomicBool,
    connecting: AtomicBool,
    reading: AtomicBool,
    /// An account switch is under way: the switcher's rows wait for it.
    switching: AtomicBool,
    /// The expired-session notice was given for this session's death: once, no loop.
    renew_tried: AtomicBool,
    /// A browser read (`read_browser_session`) is under way.
    site_capture_tried: AtomicBool,
    importing: Mutex<Option<BrowserKind>>,
    /// The sign-in sheet's own state beyond the browser being read.
    signin: Mutex<SignInUi>,
    like_queue: Mutex<()>,
    /// Follows and reposts go to SoundCloud in the order they were clicked.
    social_queue: Mutex<()>,
    follows: Arc<FollowLibrary>,
    reposts: Arc<RepostLibrary>,
    likes: Arc<LikesLibrary>,
    unavailable: Arc<UnavailableLibrary>,
    playlists: Arc<PlaylistLibrary>,
    offline: Option<Arc<OfflineManager>>,
    /// Waveform JSON, cached like the Mac app (`Caches/NativeCloud/waveforms`; a scratch
    /// folder on a scratch database, removed on exit).
    waves: Arc<WaveformStore>,
    /// Played streams, kept for instant replay (Settings > Clear Stream Cache).
    stream_cache: Arc<StreamCache>,
    /// A downloads folder made for this run (removed on exit).
    scratch_downloads: Option<PathBuf>,
    /// The cache folder (artwork, waveforms, streams): the platform's, or a scratch one
    /// (removed on exit) for a scratch database, so a test run can't clear the real caches.
    caches: PathBuf,
    scratch_caches: Option<PathBuf>,
    prefs: Arc<crate::prefs::Prefs>,
    /// Swift's default downloads folder for this database ("Use Default").
    default_root: PathBuf,
    /// Renews the api-v2 token on a 401 (one refresh for concurrent requests).
    refresher: Arc<SessionRefresher>,
    /// The session ended (a 401 the refresher couldn't fix); cleared by the next sign-in.
    expired: Arc<AtomicBool>,
    /// Where the reachability probe connects (see `reachability.rs`).
    probe_target: String,
    /// One folder import at a time (the others wait), and what is running.
    import_lock: Mutex<()>,
    busy: Mutex<Busy>,
}

/// What the Local Files and Unavailable pages show as running.
#[derive(Default)]
struct Busy {
    imports: usize,
    checking: bool,
    removing: bool,
}

impl Services {
    pub fn new(config: ServiceConfig, db: Arc<Database>) -> Result<Arc<Self>, String> {
        let has_token = config.token.is_some();
        let given = config.token.clone();
        let mut client = ApiClient::new(config.token);
        if let Some(base) = &config.api_base {
            let id = std::env::var("SWIFTCLOUD_CLIENT_ID").ok().filter(|s| !s.is_empty());
            client = client
                .with_base_url(base)
                .with_graphql_url(&format!("{}/graphql", base.trim_end_matches('/')))
                .with_client_id(id.as_deref().unwrap_or("mock-client-id"));
        }
        let client = Arc::new(client);
        let resolver = Arc::new(StreamResolver::new(client.clone()));
        let store = db.store();
        let sync_store: Arc<dyn SyncStore> = store.clone();
        // A 401 renews the session (its refresh token, when the login left one: the Mac app's
        // does, a browser import doesn't) or ends it. Never the real service in a test: with
        // --api-base the token endpoint is the mock's.
        let expired = Arc::new(AtomicBool::new(false));
        let refresher = {
            let session = swiftcloud_core::session::stored_token(&*sync_store);
            let ours = has_token && session.is_some() && session == given;
            let mut r = SessionRefresher::new(
                client.clone(),
                // A copy of the database never renews: the refresh token rotates, and the
                // real library would be left holding the spent one.
                if ours && !db.is_copy() { swiftcloud_core::session::stored_refresh_token(&*sync_store) } else { None },
            );
            if let Some(base) = &config.api_base {
                r = r.with_token_url(&format!("{}/oauth/token", base.trim_end_matches('/')));
            }
            let (save, flag, flag2) = (sync_store.clone(), expired.clone(), expired.clone());
            let r = r
                .on_refreshed(move |access, refresh| {
                    swiftcloud_core::session::store_refreshed(&*save, access, refresh);
                    if flag.swap(false, Ordering::SeqCst) {
                        post(ServiceEvent::Account);
                    }
                })
                .on_expired(move || {
                    if !flag2.swap(true, Ordering::SeqCst) {
                        post(ServiceEvent::SessionExpired);
                    }
                });
            let r = Arc::new(r);
            r.install();
            r
        };
        let mut official = OfficialSession::new(sync_store.clone());
        if db.is_copy() {
            official = official.without_refresh();
        }
        if let Some(base) = &config.api_base {
            // The mock serves the official API and the broker next to api-v2.
            let base = base.trim_end_matches('/');
            official = official
                .with_broker(&format!("{base}/broker/"))
                .with_api_base(&format!("{base}/official/"))
                .with_authorize_url(&format!("{base}/broker/authorize"));
        }
        let official = Arc::new(official);
        let catalog = Arc::new(Catalog::new(client.clone(), sync_store, official.clone()));
        // The page's reader of last resort: when bot protection serves its challenge to
        // the app's own scrape, a browser window opens, the person passes the check there,
        // and the app carries on. (Tests use the mock and never want a window.)
        if !cfg!(test) {
            client.set_client_id_scraper(Some(Arc::new(|| {
                toast("SoundCloud's check opened in a browser window — finish it there and the app carries on.");
                browser::scrape_client_id_via_browser()
            })));
        }
        let account = Arc::new(RwLock::new(store.account_id().ok().flatten()));
        official.set_active_account(*account.read().unwrap());
        // A connected account with no session of its own is still signed in: its library
        // reads through the official api (api-v2 refuses the connection's token).
        let has_token = has_token || (account.read().unwrap().is_some() && official.is_connected());
        let provider: AccountProvider = {
            let a = account.clone();
            Arc::new(move || *a.read().unwrap())
        };

        let default_root = db.default_downloads_root();
        let (root, scratch_downloads) = downloads_root(
            config.downloads,
            db.is_copy(),
            config.prefs.downloads_root(),
            default_root.clone(),
            &scratch_tag(),
        );
        let offline = Some(root).map(|root| {
            let offline_store: Arc<dyn OfflineStore> = store.clone();
            let m = OfflineManager::new(
                root,
                offline_store,
                resolver.clone(),
                OfflineConfig::default(),
                store.offline_hooks(provider.clone()),
            );
            m.attach(&resolver);
            // The progress of a move arrives per file: one update per percent is plenty.
            let last_percent = std::sync::atomic::AtomicI64::new(-1);
            m.set_event_handler(move |e| match e {
                OfflineEvent::Status(s) => note_status(s),
                OfflineEvent::Downloaded { track_id, .. } => post(ServiceEvent::Downloaded(track_id)),
                OfflineEvent::Removed { track_id } => post(ServiceEvent::Removed(track_id)),
                OfflineEvent::Relocating(p) => {
                    let percent = (p.clamp(0.0, 1.0) * 100.0) as i64;
                    if last_percent.swap(percent, Ordering::Relaxed) != percent {
                        post(ServiceEvent::Relocating(p));
                    }
                }
                // "Most downloads weren't found" is a warning in Settings > Storage (Swift's
                // `folderLooksWrong`), read from the manager when the sheet opens.
                _ => {}
            });
            Arc::new(m)
        });
        let (caches, scratch_caches) = if db.is_copy() {
            let dir = std::env::temp_dir().join(format!("swiftcloud-caches-{}", scratch_tag()));
            (dir.clone(), Some(dir))
        } else {
            (crate::storage::caches_root(), None)
        };
        // Played streams replay from disk (`StreamCache`: 600 MB, least recently played go first);
        // the player's resolver opens a track from its copy before asking the network.
        let stream_cache = Arc::new(StreamCache::new(caches.join(crate::storage::STREAMS)));
        resolver.set_stream_cache(Some(stream_cache.clone()));
        // Premium-delivery tracks: the signing profile lives beside the database
        // (`clearaudio/profile.bin`, shared with the standalone relay if present).
        let profile = crate::clearaudio_profile::load(&db);
        resolver.set_relay_profile(profile.map(Arc::new));
        // A track SoundCloud takes down keeps its streamed copy: it becomes a download
        // (AppCore.wireDownloads). Downloaded ones are left alone.
        let unavailable = {
            let (offline, cache) = (offline.clone(), stream_cache.clone());
            let titles = store.clone();
            let back = move |ids: &[i64]| {
                let title = match ids {
                    [one] => {
                        SyncStore::track(&*titles, *one).map(|t| format!("“{}” is back on SoundCloud", t.track.title))
                    }
                    _ => None,
                };
                let many = || format!("{} back on SoundCloud", model::plural(ids.len(), "track"));
                notice(title.unwrap_or_else(many));
            };
            Arc::new(UnavailableLibrary::new(catalog.clone(), provider.clone()).with_on_restored(back).with_on_found(
                move |ids| {
                    let Some(m) = &offline else { return };
                    for &id in ids.iter().filter(|&&id| !m.is_ready(id)) {
                        if let Some(file) = cache.cached_file(id) {
                            let _ = m.adopt(id, &file, "Kept from your listening cache after SoundCloud took it down");
                        }
                    }
                },
            ))
        };
        // The page learns when a sync runs. A sync that ends sends the library it made first
        // (Liked Tracks must not show "No liked tracks yet" in between), then the end.
        let synced = db.clone();
        let mut likes = LikesLibrary::new(catalog.clone(), provider.clone())
            .with_unavailable(unavailable.clone())
            .with_sync_observer(move |event| {
                if matches!(event, LikesSync::Finished(_)) {
                    if let Ok(lib) = synced.load() {
                        post(ServiceEvent::Library(Box::new(lib)));
                    }
                }
                post(ServiceEvent::LikesSync(event));
            });
        if let Some(m) = &offline {
            let m = m.clone();
            likes = likes.with_keep_visible(move || m.ready_ids());
        }
        let follows = Arc::new(FollowLibrary::new(catalog.clone(), provider.clone()));
        let reposts = Arc::new(RepostLibrary::new(catalog.clone(), provider.clone()));
        // The last run's states until the network answers.
        follows.load_cached();
        reposts.load_cached();
        let playlists = Arc::new(PlaylistLibrary::new(catalog.clone(), provider));
        let waves = Arc::new(WaveformStore::new(client.clone(), store.clone(), caches.join("waveforms")));
        std::thread::Builder::new()
            .name("swiftcloud-downloads-ui".into())
            .spawn(forward_statuses)
            .map_err(|e| e.to_string())?;
        let services = Arc::new(Self {
            client,
            resolver,
            catalog,
            store,
            db,
            account,
            official,
            like_queue: Mutex::new(()),
            social_queue: Mutex::new(()),
            follows,
            reposts,
            has_token: AtomicBool::new(has_token),
            connecting: AtomicBool::new(false),
            reading: AtomicBool::new(false),
            switching: AtomicBool::new(false),
            renew_tried: AtomicBool::new(false),
            site_capture_tried: AtomicBool::new(false),
            importing: Mutex::new(None),
            signin: Mutex::new(SignInUi::default()),
            likes: Arc::new(likes),
            unavailable,
            playlists,
            offline,
            waves,
            stream_cache,
            scratch_downloads,
            caches,
            scratch_caches,
            prefs: config.prefs,
            default_root,
            refresher,
            expired,
            probe_target: crate::reachability::target(config.api_base.as_deref()),
            import_lock: Mutex::new(()),
            busy: Mutex::new(Busy::default()),
        });
        services.install_local_lookup();
        services.watch_network();
        Ok(services)
    }

    /// `OfflineManager.startNetworkMonitor`: downloads wait while offline and the sidebar says
    /// so. The thread ends with the services.
    fn watch_network(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let target = self.probe_target.clone();
        let _ = std::thread::Builder::new().name("swiftcloud-network".into()).spawn(move || {
            let mut state = crate::reachability::Reachability::default();
            loop {
                let Some(s) = weak.upgrade() else { return };
                if let Some(online) = state.observe(crate::reachability::probe(&target)) {
                    if let Some(m) = &s.offline {
                        m.set_online(online);
                    }
                    post(ServiceEvent::Online(online));
                }
                drop(s);
                std::thread::sleep(state.next_in());
            }
        });
    }

    fn spawn(self: &Arc<Self>, name: &str, f: impl FnOnce(&Services) + Send + 'static) {
        let me = self.clone();
        let _ = std::thread::Builder::new().name(format!("swiftcloud-{name}")).spawn(move || f(&me));
    }

    /// The official connection (scbot.rs speaks with it).
    pub fn official(&self) -> Arc<OfficialSession> {
        self.official.clone()
    }

    /// AppCore.loadAccountData: identity, likes (+ unavailable), playlists, the drop
    /// check; then the window's library is read again. The session's api reads it — or,
    /// when only the official connection is live, that one does.
    pub fn sync_library(self: &Arc<Self>) {
        if self.has_token() || self.official.is_connected() {
            self.spawn("sync", |s| s.sync_now());
        }
    }

    fn sync_now(&self) {
        if self.account.read().unwrap().is_none() {
            match swiftcloud_core::sync::me(&self.catalog) {
                Ok(me) => self.adopt(&me),
                Err(e) => {
                    // Nothing syncs: Liked Tracks stops waiting for the first sync.
                    let text = format!("Couldn't sign in: {e}");
                    post(ServiceEvent::LikesSync(LikesSync::Finished(Some(text.clone()))));
                    return toast(text);
                }
            }
        }
        let changed = self.official.set_active_account(*self.account.read().unwrap());
        swiftcloud_core::diag!("sync: the account is set");
        if changed {
            self.official.load_identity();
            post(ServiceEvent::Account);
        }
        swiftcloud_core::diag!("sync: the identity is loaded");
        self.follows.load();
        swiftcloud_core::diag!("sync: follows read");
        self.reposts.load();
        swiftcloud_core::diag!("sync: reposts read");
        post(ServiceEvent::Social(Box::new(self.social())));
        self.unavailable.load();
        swiftcloud_core::diag!("sync: unavailable read");
        // A failed sync is Liked Tracks' to show (`lastError`), not a toast.
        self.likes.load();
        swiftcloud_core::diag!("sync: likes read");
        // A cached list that needed no sync still ends the wait for the first one.
        post(ServiceEvent::LikesSync(LikesSync::Finished(self.likes.last_error())));
        self.playlists.load();
        swiftcloud_core::diag!("sync: playlists read");
        if let Some(e) = self.playlists.last_error() {
            toast(format!("Couldn't load playlists: {e}"));
        }
        let _ = self.unavailable.check_playlist_drops();
        self.sync_history_now();
        self.reload();
    }

    /// `me` is the account: remembered like SessionStore does (so the Mac app and the
    /// next launch see it) and the official connection follows it.
    fn adopt(&self, me: &swiftcloud_core::dto::User) {
        swiftcloud_core::session::remember(&*self.store, me);
        *self.account.write().unwrap() = Some(me.id);
        if self.official.set_active_account(Some(me.id)) {
            self.official.load_identity();
        }
    }

    /// The window's library, read again from the cache.
    fn reload(&self) {
        match self.db.load() {
            Ok(lib) => post(ServiceEvent::Library(Box::new(lib))),
            Err(e) => toast(format!("Couldn't read the library: {e}")),
        }
    }

    /// A failed write: Swift's wording, and a way to fix "not connected" right there.
    fn fail(&self, e: Error) {
        self.fail_web(e, None);
    }

    /// `AppModel.reportFailure(_, webURL:)`: bot protection offers the same action on the
    /// page itself (`url`), when the write has one.
    fn fail_web(&self, e: Error, url: Option<String>) {
        match (e, url) {
            (Error::OfficialNotConnected, _) => {
                let text = Error::OfficialNotConnected.describe();
                post(ServiceEvent::ToastAction { text, action: "Connect", url: None });
            }
            (Error::BlockedByBotProtection, Some(url)) => {
                let text = Error::BlockedByBotProtection.describe();
                post(ServiceEvent::ToastAction { text, action: "Open on SoundCloud", url: Some(url) });
            }
            (e, _) => toast(e.describe()),
        }
    }

    /// Who the account follows and what it reposted (the cache's, until the sync).
    pub fn social(&self) -> Social {
        Social {
            following: self.follows.following_ids(),
            track_reposts: self.reposts.track_ids(),
            playlist_reposts: self.reposts.playlist_ids(),
        }
    }

    /// The soundcloud.com page of a track or playlist the cache knows.
    fn track_url(&self, id: i64) -> Option<String> {
        self.store.tracks(&[id]).ok()?.into_iter().next()?.permalink_url
    }

    fn playlist_url(&self, id: i64) -> Option<String> {
        SyncStore::playlist(&*self.store, id)?.permalink_url
    }

    /// The likes refresh button: a full sync.
    pub fn resync_likes(self: &Arc<Self>) {
        // The observer announces the sync and the library it made; a failure shows on the page.
        self.spawn("likes", |s| s.likes.sync());
    }

    pub fn search(self: &Arc<Self>, query: String) {
        self.spawn("search", move |s| {
            let result = s.catalog.search(&query, "", None, 30).map_err(|e| e.to_string()).map(|r| {
                let ready = s.ready_ids();
                let mut c = Converter::new(&s.store);
                model::SearchResults {
                    tracks: r.tracks.iter().map(|t| c.track(t, ready.contains(&t.id()))).collect(),
                    users: r.users.iter().map(|u| c.user(u)).collect(),
                    playlists: r.playlists.iter().map(|p| c.playlist(p)).collect(),
                    library: Vec::new(),
                }
            });
            post(ServiceEvent::Search { query, result });
        });
    }

    /// One page of a Search scope (SearchView's PagedLoader: `category` 1 Tracks, 2 People,
    /// 3 Playlists, 4 Albums): the first page (`next` None) or the one `next` points to.
    pub fn search_scope(self: &Arc<Self>, query: String, scope: usize, next: Option<String>) {
        let first = next.is_none();
        self.spawn("search-scope", move |s| {
            let Some(category) = crate::pages::search_category(scope) else { return };
            let result = s.catalog.search(&query, category, next.as_deref(), 30).map_err(|e| e.describe()).map(|r| {
                let ready = s.ready_ids();
                let mut c = Converter::new(&s.store);
                let mut referenced = Referenced::default();
                let ids = match scope {
                    1 => {
                        for t in &r.tracks {
                            referenced.users.extend(t.user.iter().map(|u| c.user(u)));
                            referenced.tracks.push(c.track(t, ready.contains(&t.id())));
                        }
                        referenced.tracks.iter().map(|t| t.id).collect()
                    }
                    2 => {
                        referenced.users = r.users.iter().map(|u| c.user(u)).collect();
                        referenced.users.iter().map(|u| u.id).collect()
                    }
                    _ => {
                        for p in &r.playlists {
                            referenced.users.extend(p.owner.iter().map(|u| c.user(u)));
                            referenced.playlists.push(c.playlist(p));
                        }
                        referenced.playlists.iter().map(|p| p.id).collect()
                    }
                };
                Box::new(IdsPage { ids, next: r.next_href, referenced })
            });
            post(ServiceEvent::SearchScope { query, scope, first, result });
        });
    }

    /// The app's database (Last.fm keeps its session and queue there).
    pub fn store(&self) -> Arc<CacheStore> {
        self.store.clone()
    }

    /// A pasted soundcloud.com link (`Catalog.resolve`): the object it points to.
    pub fn resolve(self: &Arc<Self>, url: String) {
        self.spawn("resolve", move |s| {
            let result = s.catalog.resolve(&url).map_err(|e| e.describe()).map(|r| {
                let ready = s.ready_ids();
                let mut c = Converter::new(&s.store);
                let mut referenced = Referenced::default();
                // SearchView: a track first, else a user, else a playlist.
                let to = if let Some(t) = r.tracks.first() {
                    referenced.users.extend(t.user.iter().map(|u| c.user(u)));
                    referenced.tracks.push(c.track(t, ready.contains(&t.id())));
                    Some(Resolved::Track(t.id()))
                } else if let Some(u) = r.users.first() {
                    let u = c.user(u);
                    let id = u.id;
                    referenced.users.push(u);
                    Some(Resolved::User(id))
                } else if let Some(p) = r.playlists.first() {
                    // A link to a hidden part is a link to its main playlist.
                    let main = s
                        .playlists
                        .main_of_part(p)
                        .and_then(|m| s.playlists.full(m, swiftcloud_core::sync_store::TTL_SECS).ok())
                        .map(|m| s.playlists.merged(&m));
                    let p = main.as_ref().unwrap_or(p);
                    referenced.users.extend(p.owner.iter().map(|u| c.user(u)));
                    referenced.tracks.extend(p.tracks.iter().map(|t| c.track(t, ready.contains(&t.id()))));
                    let p = c.playlist(p);
                    let id = p.id;
                    referenced.playlists.push(p);
                    Some(Resolved::Playlist(id))
                } else {
                    None
                };
                to.map(|to| Box::new(ResolvedLink { to, referenced }))
            });
            post(ServiceEvent::Resolved { url, result });
        });
    }

    /// The sidebar field's autocomplete (`Catalog.searchSuggestions`); a failure shows none.
    pub fn suggestions(self: &Arc<Self>, query: String) {
        self.spawn("suggestions", move |s| {
            let items = s.catalog.search_suggestions(&query).unwrap_or_default();
            post(ServiceEvent::Suggestions { query, items });
        });
    }

    pub fn chart(self: &Arc<Self>, kind: String, genre: String) {
        self.spawn("charts", move |s| {
            let result = s.catalog.charts(&kind, &genre, 50).map_err(|e| e.to_string()).map(|tracks| {
                let ready = s.ready_ids();
                let mut c = Converter::new(&s.store);
                tracks.iter().map(|t| c.track(t, ready.contains(&t.id()))).collect()
            });
            post(ServiceEvent::Chart { kind, genre, result });
        });
    }

    /// HomeView.load: the personalized rows and the trending chart.
    /// A page read's error, worded for where it will show. An account with no
    /// soundcloud.com session (signed in through the connection alone) has nothing for
    /// the personal pages — the note says what lights them up instead of an "expired"
    /// session that never was.
    fn page_error(&self, e: swiftcloud_core::error::Error) -> String {
        if swiftcloud_core::session::stored_token(&*self.store).is_none()
            && matches!(e, swiftcloud_core::error::Error::Http { status: 401, .. })
        {
            NO_SESSION_NOTE.to_string()
        } else {
            e.describe()
        }
    }

    pub fn home(self: &Arc<Self>) {
        self.spawn("home", |s| {
            let result = s.catalog.home_checked().map_err(|e| s.page_error(e)).map(|home| {
                let ready = s.ready_ids();
                let mut c = Converter::new(&s.store);
                let mut r = Referenced::default();
                let mut selections = Vec::new();
                for sel in &home.selections {
                    let mut row = model::Selection {
                        title: sel.title.clone(),
                        description: sel.description.clone(),
                        ..Default::default()
                    };
                    for item in &sel.items {
                        match item {
                            SelectionItem::Playlist(p) => {
                                r.tracks.extend(p.tracks.iter().map(|t| c.track(t, ready.contains(&t.id()))));
                                let mp = c.playlist(p);
                                row.playlists.push(mp.id);
                                r.playlists.push(mp);
                            }
                            SelectionItem::User(u) => {
                                let mu = c.user(u);
                                row.users.push(mu.id);
                                r.users.push(mu);
                            }
                        }
                    }
                    selections.push(row);
                }
                let trending: Vec<model::Track> =
                    home.trending.iter().map(|t| c.track(t, ready.contains(&t.id()))).collect();
                let ids = trending.iter().map(|t| t.id).collect();
                r.tracks.extend(trending);
                Box::new(HomeData { selections, trending: ids, referenced: r })
            });
            post(ServiceEvent::Home(result));
        });
    }

    /// FeedView's loader: the first page (`next` None) or the one `next` points to.
    pub fn feed(self: &Arc<Self>, next: Option<String>) {
        let first = next.is_none();
        self.spawn("feed", move |s| {
            let result = s.catalog.stream(next.as_deref()).map_err(|e| s.page_error(e)).map(|page| {
                let ready = s.ready_ids();
                let mut c = Converter::new(&s.store);
                let mut r = Referenced::default();
                let mut entries = Vec::new();
                for e in &page.items {
                    let mut entry = model::FeedEntry {
                        kind: feed_kind(e.kind).into(),
                        caption: e.caption.clone().filter(|t| !t.is_empty()),
                        ago: ago(e.created_at.as_deref()),
                        ..Default::default()
                    };
                    if let Some(actor) = &e.actor {
                        let u = c.user(actor);
                        entry.actor = u.id;
                        r.users.push(u);
                    }
                    if let Some(t) = &e.track {
                        entry.track = Some(t.id());
                        r.tracks.push(c.track(t, ready.contains(&t.id())));
                    } else if let Some(p) = &e.playlist {
                        r.tracks.extend(p.tracks.iter().map(|t| c.track(t, ready.contains(&t.id()))));
                        let mp = c.playlist(p);
                        entry.playlist = Some(mp.id);
                        r.playlists.push(mp);
                    }
                    entries.push(entry);
                }
                Box::new(FeedPage { entries, referenced: r, next: page.next })
            });
            post(ServiceEvent::Feed { first, result });
        });
    }

    /// TrackPage.load: the track by id (`stale_ok`: the cached copy will do, else a copy
    /// older than the cache's TTL is fetched again), with its uploader.
    pub fn track(self: &Arc<Self>, id: i64, stale_ok: bool) {
        self.spawn("track", move |s| {
            let result = s.catalog.track(id, stale_ok).map_err(|e| e.describe()).map(|t| {
                let mut c = Converter::new(&s.store);
                let referenced = Referenced { users: t.user.iter().map(|u| c.user(u)).collect(), ..Default::default() };
                Box::new(TrackFetch { track: c.track(&t, s.ready_ids().contains(&id)), referenced })
            });
            post(ServiceEvent::Track { id, result });
        });
    }

    /// ProfileView.load: the user (cached up to a minute), the popular tracks and the
    /// related artists, all at once.
    pub fn profile(self: &Arc<Self>, id: i64) {
        // On their own: the page doesn't wait for them.
        self.spawn("profile-links", move |s| {
            if let Ok(links) = s.catalog.user_links(id) {
                post(ServiceEvent::ProfileLinks(id, links));
            }
        });
        self.spawn("profile", move |s| {
            let (user, top, related) = std::thread::scope(|sc| {
                let top = sc.spawn(|| s.catalog.user_top_tracks(id));
                let related = sc.spawn(|| s.catalog.related_artists(id));
                (s.catalog.user(id, 60), top.join().ok().and_then(Result::ok), related.join().ok().and_then(Result::ok))
            });
            let result = user.map_err(|e| s.page_error(e)).map(|user| {
                let ready = s.ready_ids();
                let mut c = Converter::new(&s.store);
                let mut r = Referenced::default();
                let mut popular = Vec::new();
                for t in top.iter().flatten() {
                    popular.push(t.id());
                    r.tracks.push(c.track(t, ready.contains(&t.id())));
                    r.users.extend(t.user.iter().map(|u| c.user(u)));
                }
                // Twelve artists at most (`prefix(12)`).
                let artists: Vec<_> = related.unwrap_or_default().into_iter().take(12).collect();
                let related = artists.iter().map(|u| u.id).collect();
                r.users.extend(artists.iter().map(|u| c.user(u)));
                Box::new(ProfileData { user: c.user(&user), popular, related, referenced: r })
            });
            post(ServiceEvent::Profile { id, result });
        });
    }

    /// The related tracks of a track page (TrackPage asks for 20, shows 12).
    pub fn related(self: &Arc<Self>, id: i64) {
        self.spawn("related", move |s| {
            let result = s.catalog.related(id, 20).map_err(|e| e.describe()).map(|tracks| {
                let ready = s.ready_ids();
                let mut c = Converter::new(&s.store);
                let mut r = Referenced::default();
                for t in &tracks {
                    r.tracks.push(c.track(t, ready.contains(&t.id())));
                    r.users.extend(t.user.iter().map(|u| c.user(u)));
                }
                Box::new(RelatedFetch { ids: tracks.iter().map(TrackInfo::id).collect(), referenced: r })
            });
            post(ServiceEvent::Related { id, result });
        });
    }

    /// One page of a profile tab (`tab` as the chip's index: 1 Tracks, 2 Albums, 3 Playlists,
    /// 4 Reposts, 5 Likes), the first (`next` None) or the one `next` points to.
    pub fn profile_tab(self: &Arc<Self>, id: i64, tab: usize, next: Option<String>) {
        let first = next.is_none();
        self.spawn("profile-tab", move |s| {
            let ready = s.ready_ids();
            let mut c = Converter::new(&s.store);
            let mut r = Referenced::default();
            let tracks = |c: &mut Converter, page: swiftcloud_core::dto::Page<TrackInfo>, r: &mut Referenced| {
                for t in &page.items {
                    r.tracks.push(c.track(t, ready.contains(&t.id())));
                    r.users.extend(t.user.iter().map(|u| c.user(u)));
                }
                IdsPage {
                    ids: page.items.iter().map(TrackInfo::id).collect(),
                    next: page.next,
                    referenced: Default::default(),
                }
            };
            let result = match tab {
                1 => s.catalog.user_tracks(id, next.as_deref()).map(|p| tracks(&mut c, p, &mut r)),
                4 => s.catalog.user_reposts(id, next.as_deref()).map(|p| {
                    // Reposted playlists aren't listed (`reposts?.items.compactMap(\.track)`).
                    let page = swiftcloud_core::dto::Page {
                        items: p.items.into_iter().filter_map(|e| e.track).collect(),
                        next: p.next,
                    };
                    tracks(&mut c, page, &mut r)
                }),
                5 => s.catalog.user_likes(id, next.as_deref()).map(|p| tracks(&mut c, p, &mut r)),
                _ => s.catalog.user_playlists(id, tab == 2, next.as_deref()).map(|p| {
                    for pl in &p.items {
                        r.users.extend(pl.owner.iter().map(|u| c.user(u)));
                        r.playlists.push(c.playlist(pl));
                    }
                    IdsPage {
                        ids: r.playlists.iter().map(|pl| pl.id).collect(),
                        next: p.next,
                        referenced: Default::default(),
                    }
                }),
            };
            let result = result.map_err(|e| e.describe()).map(|mut page| {
                page.referenced = r;
                Box::new(page)
            });
            post(ServiceEvent::ProfileTab { id, tab, first, result });
        });
    }

    /// One page of a user's followers or followings (UserListView, FollowingView).
    pub fn users(self: &Arc<Self>, id: i64, followers: bool, next: Option<String>) {
        let first = next.is_none();
        self.spawn("users", move |s| {
            let page = match followers {
                true => s.catalog.followers(id, next.as_deref()),
                false => s.catalog.followings(id, next.as_deref()),
            };
            let result = page.map_err(|e| e.describe()).map(|p| {
                let mut c = Converter::new(&s.store);
                let users: Vec<model::User> = p.items.iter().map(|u| c.user(u)).collect();
                Box::new(IdsPage {
                    ids: users.iter().map(|u| u.id).collect(),
                    next: p.next,
                    referenced: Referenced { users, ..Default::default() },
                })
            });
            post(ServiceEvent::Users { id, followers, first, result });
        });
    }

    /// TrackPage's comment loader, with the like counts of the page (a failed reactions
    /// call only leaves them out).
    pub fn comments(self: &Arc<Self>, track: i64, next: Option<String>) {
        self.spawn("comments", move |s| post(s.comments_event(track, next.as_deref())));
    }

    fn comments_event(&self, track: i64, next: Option<&str>) -> ServiceEvent {
        let result = self.catalog.comments(track, next).map_err(|e| e.describe()).map(|page| {
            let mut c = Converter::new(&self.store);
            let mut r = Referenced::default();
            let mut comments: Vec<model::Comment> = page
                .items
                .iter()
                .map(|cm| {
                    let user = cm.user.as_ref().map(|u| c.user(u));
                    let user_id = user.as_ref().map_or(0, |u| u.id);
                    r.users.extend(user);
                    model::Comment {
                        id: cm.id,
                        track_id: track,
                        user_id,
                        body: cm.body.clone(),
                        at_ms: cm.timestamp_ms,
                        ago: ago(cm.created_at.as_deref()),
                        parent: None,
                        likes: 0,
                        liked_by_me: false,
                    }
                })
                .collect();
            let ids: Vec<i64> = comments.iter().map(|c| c.id).collect();
            if let Ok(reactions) = self.catalog.comment_reactions(track, &ids) {
                for c in comments.iter_mut() {
                    if let Some(r) = reactions.get(&c.id) {
                        c.likes = i64::from(r.likes);
                        c.liked_by_me = r.liked_by_me;
                    }
                }
            }
            Box::new(CommentsPage { comments, referenced: r, next: page.next })
        });
        ServiceEvent::Comments { track, first: next.is_none(), result }
    }

    /// Post a comment (pinned at `at_ms` when the track is playing) or a reply (`reply`:
    /// the parent's handle and position), then show the first page again. Official API;
    /// failures toast like the other writes.
    pub fn post_comment(
        self: &Arc<Self>,
        track: i64,
        body: String,
        at_ms: Option<i64>,
        reply: Option<(String, Option<i64>)>,
    ) {
        self.spawn("comment", move |s| {
            let posted = match &reply {
                Some((handle, at)) => s.catalog.reply_to(Some(handle), *at, track, &body),
                None => s.catalog.post_comment(track, &body, at_ms),
            };
            match posted {
                Ok(_) => {
                    post(ServiceEvent::CommentDone { track, posted: true });
                    notice(if reply.is_some() { "Reply posted" } else { "Comment posted" });
                    post(s.comments_event(track, None));
                }
                Err(e) => {
                    post(ServiceEvent::CommentDone { track, posted: false });
                    s.fail_web(e, s.track_url(track));
                }
            }
        });
    }

    /// Delete one of your own comments (api-v2, like Swift), then reload the list.
    pub fn delete_comment(self: &Arc<Self>, track: i64, id: i64) {
        self.spawn("comment", move |s| match s.catalog.delete_comment(id) {
            Ok(()) => {
                notice("Comment deleted");
                post(s.comments_event(track, None));
            }
            Err(e) => s.fail(e),
        });
    }

    /// The comment heart — disabled in isolated mode (see `pages::links::like_comment`);
    /// kept for the app-only door.
    #[allow(dead_code)]
    pub fn set_comment_like(self: &Arc<Self>, track: i64, id: i64, liked: bool) {
        self.spawn("comment-like", move |s| {
            if let Err(e) = s.catalog.set_comment_like(track, id, liked) {
                toast(e.describe());
                post(s.comments_event(track, None));
            }
        });
    }

    /// TrackPage's "X, Y and N others like this track": the people the account follows
    /// who liked the track, the site's own query and order, three of them (what the line
    /// names).
    pub fn likers(self: &Arc<Self>, track: i64) {
        self.spawn("likers", move |s| {
            let found = s.catalog.related_likers(track, 3).unwrap_or_else(|e| {
                swiftcloud_core::diag!("[likers] {track}: {}", e.describe());
                Vec::new()
            });
            let users: Vec<model::User> = found
                .into_iter()
                .map(|u| model::User {
                    id: u.id,
                    username: u.username,
                    handle: u.handle,
                    avatar: u.avatar_url,
                    ..Default::default()
                })
                .collect();
            swiftcloud_core::diag!("[likers] {track}: {} people you follow", users.len());
            post(ServiceEvent::Likers { track, users });
        });
    }

    /// PlaylistView.load: the playlist with every track hydrated (api-v2 hands out ids
    /// for all but the first few; the rest come in batches of 50), long ones merged with
    /// their hidden parts, all of it cached. `urn` finds system playlists, which have no
    /// numeric id.
    pub fn playlist(self: &Arc<Self>, id: i64, urn: Option<String>) {
        self.spawn("playlist-open", move |s| {
            let result = s.fetch_playlist(id, urn.as_deref()).map_err(|e| e.describe()).map(|full| {
                let ready = s.ready_ids();
                let mut c = Converter::new(&s.store);
                let r = Referenced {
                    tracks: full.tracks.iter().map(|t| c.track(t, ready.contains(&t.id()))).collect(),
                    users: full.owner.iter().map(|o| c.user(o)).collect(),
                    ..Default::default()
                };
                Box::new(PlaylistFetch { playlist: c.playlist(&full), referenced: r })
            });
            post(ServiceEvent::Playlist { id, result });
        });
    }

    fn fetch_playlist(
        &self,
        id: i64,
        urn: Option<&str>,
    ) -> swiftcloud_core::error::Result<swiftcloud_core::dto::Playlist> {
        let p = match urn {
            Some(urn) if swiftcloud_core::model_util::is_system_playlist(urn) => self.catalog.playlist_by_urn(urn)?,
            // (Also by urn: an ordinary playlist's is its number.)
            _ => self.playlists.full(id, swiftcloud_core::sync_store::TTL_SECS)?,
        };
        // A hidden "(k of n - SC)" part is never shown on its own: its link (a history
        // entry, a pasted address) opens the main playlist, parts merged in.
        if let Some(main) = self.playlists.main_of_part(&p) {
            if let Ok(m) = self.playlists.full(main, swiftcloud_core::sync_store::TTL_SECS) {
                return Ok(self.playlists.merged(&m));
            }
        }
        Ok(self.playlists.merged(&p))
    }

    /// The waveforms of these tracks (id, URL if it has one): cached ones at once, the rest
    /// fetched four at a time. Each arrives as its own event; a failure only leaves the
    /// placeholder.
    pub fn waveforms(self: &Arc<Self>, wanted: Vec<(i64, Option<String>)>) {
        if wanted.is_empty() {
            return;
        }
        let queue = Arc::new(Mutex::new(wanted));
        for n in 0..4 {
            let queue = queue.clone();
            self.spawn(&format!("waveform-{n}"), move |s| loop {
                let Some((id, url)) = queue.lock().unwrap().pop() else { return };
                let samples = s.wave_samples(id, url.as_deref());
                post(ServiceEvent::Waveform { id, samples });
            });
        }
    }

    /// One track's waveform: SoundCloud's (cached by the Mac app too, or fetched: the CDN
    /// still serves a taken-down track's), else drawn from the audio on this machine (a
    /// download, a local file, a track played from the stream cache). None leaves the
    /// placeholder; the next build after a pause asks again.
    fn wave_samples(&self, id: i64, url: Option<&str>) -> Option<Vec<f32>> {
        let mut failure = None;
        if let Some(url) = url {
            match self.waves.samples(url) {
                Ok(samples) => return Some(samples),
                Err(e) => failure = Some(e),
            }
        }
        let file = self.resolver.local_file(id).or_else(|| self.stream_cache.cached_file(id));
        if let Some(file) = file {
            match self.waves.samples_for_file(&file) {
                Ok(samples) => return Some(samples),
                Err(e) => failure = Some(e),
            }
        }
        if let Some(e) = failure {
            swiftcloud_core::diag!("[waveform] track {id}: {e}");
        }
        None
    }

    /// Covers for playlists that carried none (`Catalog::playlist_cover`: the first track's
    /// artwork, one request each). A few at a time, like the waveforms.
    pub fn playlist_covers(self: &Arc<Self>, wanted: Vec<i64>) {
        if wanted.is_empty() {
            return;
        }
        let queue = Arc::new(Mutex::new(wanted));
        for n in 0..3 {
            let queue = queue.clone();
            self.spawn(&format!("playlist-cover-{n}"), move |s| loop {
                let Some(id) = queue.lock().unwrap().pop() else { return };
                post(ServiceEvent::PlaylistCover { id, url: s.catalog.playlist_cover(id) });
            });
        }
    }

    fn ready_ids(&self) -> std::collections::HashSet<i64> {
        self.offline.as_ref().map(|m| m.ready_ids()).unwrap_or_default()
    }

    pub fn has_downloads(&self) -> bool {
        self.offline.is_some()
    }

    /// Queues `ids` (details from the cache, else api-v2).
    pub fn download(self: &Arc<Self>, ids: Vec<i64>) {
        let Some(m) = self.offline.clone() else {
            return toast("Downloads aren't available.");
        };
        self.spawn("download", move |s| {
            let cached: Vec<Track> = s.store.tracks(&ids).unwrap_or_default().iter().map(|t| t.to_model()).collect();
            let known: std::collections::HashSet<i64> = cached.iter().map(|t| t.id).collect();
            let missing: Vec<i64> = ids.iter().copied().filter(|id| !known.contains(id)).collect();
            let mut tracks = cached;
            if !missing.is_empty() {
                match s.catalog.tracks(&missing) {
                    Ok(more) => tracks.extend(more.into_iter().map(|t| t.track)),
                    Err(e) => toast(format!("Couldn't look up {} tracks: {e}", missing.len())),
                }
            }
            m.download_all(&tracks);
        });
    }

    pub fn pause(&self, id: i64) {
        if let Some(m) = &self.offline {
            m.pause(id);
        }
    }

    pub fn resume(&self, id: i64) {
        if let Some(m) = &self.offline {
            m.resume(id);
        }
    }

    /// Cancel / remove. False: the download is the only copy of a track SoundCloud took
    /// down and stays until the user confirms (`remove_confirmed`).
    pub fn remove(&self, id: i64) -> bool {
        self.offline.as_ref().is_none_or(|m| m.remove(id, false))
    }

    /// Remove a protected download after the user said so.
    pub fn remove_confirmed(&self, id: i64) {
        if let Some(m) = &self.offline {
            m.remove(id, true);
        }
    }

    /// Settings > Remove All Downloads: everything but the protected ones; how many stayed.
    pub fn remove_all_downloads(&self) -> usize {
        self.offline.as_ref().map_or(0, |m| m.evict_all())
    }

    pub fn retry(self: &Arc<Self>, id: i64) {
        self.download(vec![id]);
    }

    pub fn pause_all(&self) {
        if let Some(m) = &self.offline {
            m.pause_all();
        }
    }

    pub fn resume_all(&self) {
        if let Some(m) = &self.offline {
            m.resume_all();
        }
    }

    pub fn cancel_all(&self) {
        if let Some(m) = &self.offline {
            m.cancel_all();
        }
    }

    pub fn retry_failed(&self) {
        if let Some(m) = &self.offline {
            m.retry_failed();
        }
    }

    /// The failed section's "Clear All": the failed items go, nothing else.
    pub fn clear_failed(&self) {
        if let Some(m) = &self.offline {
            m.clear_failed();
        }
    }

    /// Seconds left for a running download (the Downloads row's "N s left").
    pub fn eta(&self, id: i64) -> Option<f64> {
        self.offline.as_ref().and_then(|m| m.eta(id))
    }

    // Local Files (`LocalTracksLibrary`): folders of audio files in the cache's own tables,
    // so the Mac app sees the same ones.

    /// Local tracks play from their files: the player's resolver asks this lookup, first
    /// for a finished download, then for an imported file that is still there.
    fn install_local_lookup(&self) {
        let store = self.store.clone();
        let downloads = self.offline.as_ref().map(Arc::downgrade);
        let tracks = store.clone();
        self.resolver.set_local_lookup(Some(Arc::new(move |id| {
            downloads
                .as_ref()
                .and_then(|m| m.upgrade())
                .and_then(|m| m.local_file(id))
                .or_else(|| swiftcloud_core::local_tracks::path_for_track_id(&store, id).filter(|p| p.is_file()))
        })));
        // …and the player takes their track from the library instead of fetching it.
        self.resolver
            .set_local_track_lookup(Some(Arc::new(move |id| swiftcloud_core::local_tracks::track_for_id(&tracks, id))));
    }

    fn importing(&self, delta: isize) {
        let mut b = self.busy.lock().unwrap();
        let before = b.imports > 0;
        b.imports = b.imports.saturating_add_signed(delta);
        let after = b.imports > 0;
        drop(b);
        if before != after {
            post(ServiceEvent::Importing(after));
        }
    }

    /// Runs `job` as an import: one at a time, with the page's spinner on.
    fn local_job(self: &Arc<Self>, name: &str, job: impl FnOnce(&Services) + Send + 'static) {
        self.importing(1);
        self.spawn(name, move |s| {
            {
                let _one = s.import_lock.lock().unwrap_or_else(|e| e.into_inner());
                job(s);
            }
            s.importing(-1);
        });
    }

    fn import_now(&self, folders: &[PathBuf]) {
        for folder in folders {
            if let Err(e) = swiftcloud_core::local_tracks::import_folder(&self.store, folder) {
                let name =
                    folder.file_name().map_or_else(|| folder.display().to_string(), |n| n.to_string_lossy().into());
                toast(format!("Couldn't import “{name}”: {e}"));
            }
        }
        self.reload();
    }

    /// Import folders (a drop on the page, or what the chooser answered): scan, probe, store.
    /// `announce`: say how many local tracks there are now (the chooser does, a drop doesn't,
    /// as in the Mac app).
    pub fn import_folders(self: &Arc<Self>, folders: Vec<PathBuf>, announce: bool) {
        self.local_job("import", move |s| {
            s.import_now(&folders);
            if announce {
                notice(format!("Imported {}", model::plural(s.local_count(), "local track")));
            }
        });
    }

    fn local_count(&self) -> usize {
        self.store.local_tracks().map_or(0, |t| t.len())
    }

    /// "Add Folder": the system's chooser, then the import. Without a chooser the window
    /// asks for the path (`MusicFolderUnavailable`).
    pub fn add_music_folder(self: &Arc<Self>) {
        let me = self.clone();
        let _ = std::thread::Builder::new().name("swiftcloud-music-folder".into()).spawn(move || {
            let start = crate::storage::home()
                .map(|h| if h.join("Music").is_dir() { h.join("Music") } else { h })
                .unwrap_or_default();
            match crate::system::pick_folder("Choose a folder of music to add to SwiftCloud.", &start) {
                crate::system::Picked::Folder(folder) => me.import_folders(vec![folder], true),
                crate::system::Picked::Cancelled => {}
                crate::system::Picked::Unavailable => post(ServiceEvent::MusicFolderUnavailable),
            }
        });
    }

    /// Re-scan every imported folder (new files appear, missing ones go).
    pub fn rescan_local(self: &Arc<Self>) {
        self.local_job("rescan", |s| {
            if let Err(e) = swiftcloud_core::local_tracks::rescan(&s.store) {
                toast(format!("Couldn't rescan: {e}"));
            }
            s.reload();
        });
    }

    // Unavailable (`UnavailableView`, `AppModel.removeAllUnavailable`).

    fn set_busy(&self, f: impl FnOnce(&mut Busy)) {
        let mut b = self.busy.lock().unwrap();
        f(&mut b);
        let event = ServiceEvent::UnavailableBusy { checking: b.checking, removing: b.removing };
        drop(b);
        post(event);
    }

    /// The entry of the unavailable list for a track and where it was found
    /// (`playlist`: the playlist it dropped out of; None: Liked Tracks).
    fn unavailable_entry(&self, track: i64, playlist: Option<i64>) -> Option<swiftcloud_core::sync::UnavailableEntry> {
        self.unavailable.load();
        self.unavailable.entries().into_iter().find(|e| e.record.track_id == track && e.playlist_id() == playlist)
    }

    /// "Remove from Likes…" confirmed: unlike, and take the entry off the list.
    pub fn unlike_unavailable(self: &Arc<Self>, track: i64) {
        self.spawn("unlike-unavailable", move |s| {
            let _one = s.like_queue.lock().unwrap_or_else(|e| e.into_inner());
            match s.likes.unlike(track) {
                Ok(()) => {
                    if let Some(entry) = s.unavailable_entry(track, None) {
                        s.unavailable.dismiss(&entry);
                    }
                    s.reload();
                }
                Err(e) => s.fail(e),
            }
        });
    }

    /// "Dismiss" on a playlist track's notice.
    pub fn dismiss_unavailable(self: &Arc<Self>, track: i64, playlist: Option<i64>) {
        self.spawn("dismiss-unavailable", move |s| {
            if let Some(entry) = s.unavailable_entry(track, playlist) {
                s.unavailable.dismiss(&entry);
            }
            s.reload();
        });
    }

    /// Remove All (confirmed): unlike the liked ones four at a time, clear the playlist
    /// notices, and say how it went. `entries`: (track, playlist it dropped out of).
    pub fn remove_all_unavailable(self: &Arc<Self>, entries: Vec<(i64, Option<i64>)>) {
        if self.busy.lock().unwrap().removing {
            return;
        }
        self.set_busy(|b| b.removing = true);
        self.spawn("unavailable-remove-all", move |s| {
            let liked: Vec<i64> = entries.iter().filter(|e| e.1.is_none()).map(|e| e.0).collect();
            let mut failed = 0usize;
            for batch in liked.chunks(4) {
                let results: Vec<(i64, bool)> = std::thread::scope(|sc| {
                    let handles: Vec<_> =
                        batch.iter().map(|&id| sc.spawn(move || (id, s.likes.unlike(id).is_ok()))).collect();
                    handles.into_iter().filter_map(|h| h.join().ok()).collect()
                });
                for (id, ok) in results {
                    if !ok {
                        failed += 1;
                    } else if let Some(entry) = s.unavailable_entry(id, None) {
                        s.unavailable.dismiss(&entry);
                    }
                }
            }
            for &(id, playlist) in entries.iter().filter(|e| e.1.is_some()) {
                if let Some(entry) = s.unavailable_entry(id, playlist) {
                    s.unavailable.dismiss(&entry);
                }
            }
            let removed = liked.len() - failed;
            if failed > 0 {
                toast(format!("Unliked {removed}, {failed} couldn't be removed. Try again in a moment."));
            } else if removed > 0 {
                notice(format!("Unliked {}", model::plural(removed, "unavailable track")));
            } else {
                notice("Cleared");
            }
            s.reload();
            s.set_busy(|b| b.removing = false);
        });
    }

    /// The playlist-drop check alone (opening the page); the list changes only when a track
    /// was found.
    pub fn check_playlist_drops(self: &Arc<Self>) {
        self.spawn("unavailable-drops", |s| {
            let state = |s: &Services| s.unavailable.entries().into_iter().map(|e| e.record).collect::<Vec<_>>();
            s.unavailable.load();
            let before = state(s);
            let _ = s.unavailable.check_playlist_drops();
            if state(s) != before {
                s.reload();
            }
        });
    }

    /// "Check Now": a full likes sync, then the playlist-drop check.
    pub fn check_unavailable_now(self: &Arc<Self>) {
        if !self.has_token() {
            return toast("Sign in to check for unavailable tracks.");
        }
        if self.busy.lock().unwrap().checking {
            return;
        }
        self.set_busy(|b| b.checking = true);
        self.spawn("unavailable-check", |s| {
            s.likes.sync();
            let _ = s.unavailable.check_playlist_drops();
            s.reload();
            s.set_busy(|b| b.checking = false);
        });
    }

    // Listening: history and Autoplay's related tracks.

    /// Putting a play into SoundCloud's own history only records when sent as the
    /// browser's site session (a JWT cookie); the app's own token is answered 204 and
    /// dropped. Isolated mode runs on app-stored credentials only, so the push is
    /// disabled — code kept — until an app-only door exists. The local log and reading
    /// the account's history are unaffected.
    const PUSH_PLAY_HISTORY: bool = false;

    /// Record a play in the local log (`HistoryStore.record`); while
    /// [`Self::PUSH_PLAY_HISTORY`] allows it, also in the account's own history
    /// (`POST me/play-history`, sent as the browser's site session — see the const).
    pub fn record_play(self: &Arc<Self>, id: i64, context: &str) {
        let context = context.to_string();
        self.spawn("history-record", move |s| {
            let ms =
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
            if let Err(e) = s.store.record_play(id, &context, ms) {
                swiftcloud_core::diag!("[history] {e}");
            }
            let account = *s.account.read().unwrap();
            if let Some(account) =
                account.filter(|_| Self::PUSH_PLAY_HISTORY && s.has_token() && s.store.track(id).is_ok())
            {
                match browser::site_session_of(&s.client, account) {
                    Some(site) => {
                        if let Err(e) = s.catalog.record_play_as(id, &site) {
                            swiftcloud_core::diag!("[history] push {id}: {}", e.describe());
                        }
                    }
                    None => swiftcloud_core::diag!("[history] push {id}: no browser signed in as this account"),
                }
            }
        });
    }

    /// Merge SoundCloud's own history (plays from other devices) into the local log, then
    /// tell the window (`HistoryStore.syncFromServer`; silent when it fails, like Swift).
    pub fn sync_history(self: &Arc<Self>) {
        if self.has_token() {
            self.spawn("history", |s| s.sync_history_now());
        }
    }

    fn sync_history_now(&self) {
        match swiftcloud_core::sync::HistorySync::new(self.catalog.clone()).sync_from_server() {
            Ok(_) => self.post_history(),
            Err(e) => swiftcloud_core::diag!("[history] {}", e.describe()),
        }
    }

    fn post_history(&self) {
        let mut seen = std::collections::HashSet::new();
        let ids: Vec<i64> = self
            .store
            .recent_plays(crate::db::HISTORY_PLAYS)
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.track_id)
            .filter(|id| seen.insert(*id))
            .collect();
        let ready = self.ready_ids();
        let mut c = Converter::new(&self.store);
        let tracks = self
            .store
            .tracks(&ids)
            .unwrap_or_default()
            .iter()
            .map(|t| c.cached_track(t, ready.contains(&t.id)))
            .collect();
        post(ServiceEvent::History { ids, tracks });
    }

    /// "Clear History": the local log (SoundCloud's own isn't touched).
    pub fn clear_history(self: &Arc<Self>) {
        self.spawn("history-clear", |s| {
            if let Err(e) = s.store.clear_history() {
                toast(format!("Couldn't clear the history: {e}"));
            }
        });
    }

    /// Autoplay: the playable, non-snippet tracks related to `track_id`
    /// (`Player.extendWithRelated`; the answer is a `ServiceEvent::AutoplayRelated`).
    pub fn autoplay_related(self: &Arc<Self>, track_id: i64) {
        self.spawn("related", move |s| {
            let result = s.playable_related(track_id);
            post(ServiceEvent::AutoplayRelated { track_id, result });
        });
    }

    /// Start Station: the same lookup as Autoplay's, answered as a
    /// `ServiceEvent::StationRelated` (the tracks join the queue without moving on).
    pub fn station_related(self: &Arc<Self>, track_id: i64) {
        self.spawn("station", move |s| {
            let result = s.playable_related(track_id);
            post(ServiceEvent::StationRelated { track_id, result });
        });
    }

    fn playable_related(&self, track_id: i64) -> Result<Vec<model::Track>, String> {
        self.catalog.related(track_id, 30).map_err(|e| e.describe()).map(|tracks| {
            let ready = self.ready_ids();
            let mut c = Converter::new(&self.store);
            let rows: Vec<model::Track> = tracks.iter().map(|t| c.track(t, ready.contains(&t.id()))).collect();
            rows.into_iter().filter(|t| !t.unavailable && !t.snippet).collect()
        })
    }

    // Settings > Storage (SettingsView.swift's StorageSettings).

    /// The downloads folder and its state, read at once (sizes not measured yet).
    pub fn storage_state(&self) -> StorageInfo {
        let Some(m) = &self.offline else { return StorageInfo::default() };
        let root = m.root();
        StorageInfo {
            is_default: crate::storage::same_folder(&root, &self.default_root),
            root_available: m.is_root_available(),
            looks_wrong: m.folder_looks_wrong(),
            downloads_bytes: m.total_bytes().max(0) as u64,
            ready: m.ready_ids().len(),
            library_dir: self.store.path().parent().map(std::path::Path::to_path_buf).unwrap_or_default(),
            root,
            ..Default::default()
        }
    }

    /// Measure the caches and the database off the UI thread; the answer is a
    /// `ServiceEvent::Storage`.
    pub fn measure_storage(self: &Arc<Self>) {
        self.spawn("storage", |s| s.post_storage());
    }

    fn post_storage(&self) {
        let mut info = self.storage_state();
        info.sizes = crate::storage::measure(&self.caches, self.store.path());
        info.measured = true;
        post(ServiceEvent::Storage(Box::new(info)));
    }

    /// "Clear Image Cache": artwork and waveforms (the stream cache has its own button).
    pub fn clear_image_cache(self: &Arc<Self>) {
        self.spawn("clear-images", |s| {
            crate::storage::clear_images(&s.caches);
            s.post_storage();
        });
    }

    /// "Clear Stream Cache".
    pub fn clear_stream_cache(self: &Arc<Self>) {
        self.spawn("clear-streams", |s| {
            s.stream_cache.clear();
            // …and anything half-written the cache left behind.
            crate::storage::clear_streams(&s.caches);
            s.post_storage();
        });
    }

    /// "Change…": the system's folder chooser (the answer is a `FolderPicked`).
    pub fn pick_downloads_folder(self: &Arc<Self>) {
        let start = self.offline.as_ref().map(|m| m.root()).unwrap_or_default();
        self.spawn("pick-folder", move |_| {
            let prompt = "Choose where SwiftCloud keeps downloads. Everything already downloaded moves there.";
            post(ServiceEvent::FolderPicked(crate::system::pick_folder(prompt, &start)));
        });
    }

    /// Move every download to `to` (`OfflineManager.relocate`; progress arrives as
    /// `Relocating`) and remember the folder; moving back to the default forgets the choice.
    pub fn relocate_downloads(self: &Arc<Self>, to: PathBuf) {
        let Some(m) = self.offline.clone() else { return };
        self.spawn("relocate", move |s| {
            let result =
                m.relocate(&to).map(|()| m.root()).map_err(|e| format!("Couldn't move downloads: {}", e.describe()));
            if result.is_ok() {
                let default = crate::storage::same_folder(&to, &s.default_root);
                s.prefs.set_downloads_root(if default { None } else { Some(&to) });
            }
            post(ServiceEvent::Relocated(result));
            s.post_storage();
        });
    }

    /// The default downloads folder ("Use Default").
    pub fn default_downloads_root(&self) -> PathBuf {
        self.default_root.clone()
    }

    /// The downloads folder now.
    pub fn downloads_root(&self) -> Option<PathBuf> {
        self.offline.as_ref().map(|m| m.root())
    }
}

// ---------------------------------------------------------------- account writes

impl Services {
    /// A soundcloud.com session is installed (else the window is signed out and only
    /// the sign-in actions work).
    pub fn has_token(&self) -> bool {
        self.has_token.load(Ordering::SeqCst)
    }

    pub fn account_state(&self) -> AccountState {
        // One lock for all three (a second `lock()` in the same expression would wait for the first).
        let ui = self.signin.lock().unwrap();
        AccountState {
            signed_in: self.has_token(),
            official_connected: self.official.is_connected(),
            official_name: self
                .official
                .connected_username()
                .or_else(|| self.official.stored_username())
                .unwrap_or_default(),
            connecting: self.connecting.load(Ordering::SeqCst),
            reading: self.reading.load(Ordering::SeqCst),
            switching: self.switching.load(Ordering::SeqCst),
            importing: *self.importing.lock().unwrap(),
            token_busy: ui.token_busy,
            error: ui.error.clone(),
            error_privacy: ui.error_privacy,
            official_error: ui.official_error.clone(),
            official_note: ui.official_note.clone(),
            expired: self.expired.load(Ordering::SeqCst),
        }
    }

    // Likes. The window has already shown the new state; a failure sends it back.

    pub fn set_like(self: &Arc<Self>, id: i64, liked: bool) {
        self.spawn("like", move |s| {
            // One at a time, so a quick like + unlike reaches SoundCloud in order.
            let _one = s.like_queue.lock().unwrap();
            let result = if liked {
                s.catalog.track(id, true).and_then(|t| match s.likes.is_liked(id) {
                    true => Ok(()),
                    false => s.likes.toggle_like(&t),
                })
            } else {
                s.likes.unlike(id)
            };
            match result {
                Ok(()) => s.reload(),
                Err(e) => {
                    post(ServiceEvent::LikeFailed { id, liked: !liked });
                    s.fail_web(e, s.track_url(id));
                }
            }
        });
    }

    /// Follow / unfollow a user (`AppModel.toggleFollow`): the window already shows the
    /// new state; a failure sends it back and says why.
    pub fn set_follow(self: &Arc<Self>, id: i64, name: String, follow: bool) {
        self.spawn("follow", move |s| {
            let _one = s.social_queue.lock().unwrap();
            // The engine may already agree (a click that raced the sync): nothing to send.
            if s.follows.is_following(id) == follow {
                return;
            }
            match s.follows.toggle(id) {
                Ok(()) => notice(match follow {
                    true => format!("Following {name}"),
                    false => format!("Unfollowed {name}"),
                }),
                Err(e) => {
                    post(ServiceEvent::FollowFailed { id, following: !follow });
                    s.fail(e);
                }
            }
        });
    }

    /// Repost / remove the repost of a track or playlist (`AppModel.toggleRepost`).
    pub fn set_repost(self: &Arc<Self>, id: i64, playlist: bool, title: String, repost: bool) {
        self.spawn("repost", move |s| {
            let _one = s.social_queue.lock().unwrap();
            let was = match playlist {
                true => s.reposts.is_reposted_playlist(id),
                false => s.reposts.is_reposted_track(id),
            };
            if was == repost {
                return;
            }
            let result = match playlist {
                true => s.reposts.toggle_playlist(id),
                false => s.reposts.toggle_track(id),
            };
            match result {
                Ok(()) => notice(match repost {
                    true => format!("Reposted “{title}”"),
                    false => "Removed repost".to_string(),
                }),
                Err(e) => {
                    post(ServiceEvent::RepostFailed { id, playlist, reposted: !repost });
                    s.fail(e);
                }
            }
        });
    }

    /// Like / unlike a whole playlist or album (`AppModel.toggleLike(_ playlist:)`): the
    /// engine's `PlaylistLibrary.toggle_like` on the official API keeps the liked list and
    /// the cache (`playlists.liked.<id>`), then the window reads it again so the Liked
    /// pages follow. A failure puts the heart back and toasts why.
    pub fn set_playlist_like(self: &Arc<Self>, id: i64, urn: Option<String>, liked: bool) {
        self.spawn("like", move |s| {
            let _one = s.like_queue.lock().unwrap();
            let result = s.playlist_to_like(id, urn.as_deref()).and_then(|p| match s.playlists.is_liked(&p) == liked {
                true => Ok(None),
                false => s.playlists.toggle_like(&p).map(|()| Some(p)),
            });
            match result {
                Ok(done) => {
                    if let Some(p) = done {
                        notice(match liked {
                            true => format!("Added “{}” to your library", p.title),
                            false => "Removed from your library".to_string(),
                        });
                    }
                    s.reload();
                }
                Err(e) => {
                    post(ServiceEvent::PlaylistLikeFailed { id, liked: !liked });
                    s.fail_web(e, s.playlist_url(id));
                }
            }
        });
    }

    /// The playlist to hand `toggle_like`: the library's or the cache's copy, else one
    /// request (no track hydration: a like only needs the playlist itself).
    fn playlist_to_like(
        &self,
        id: i64,
        urn: Option<&str>,
    ) -> swiftcloud_core::error::Result<swiftcloud_core::dto::Playlist> {
        if let Some(p) = self.playlists.playlist(id).or_else(|| SyncStore::playlist(&*self.store, id)) {
            return Ok(p);
        }
        match urn.filter(|u| swiftcloud_core::model_util::is_system_playlist(u)) {
            Some(urn) => self.catalog.system_playlist(urn),
            None => swiftcloud_core::dto::Playlist::from_json(&self.client.get(&format!("playlists/{id}"), &[])?)
                .ok_or_else(|| Error::Decoding(format!("playlist {id}"))),
        }
    }

    // Playlists: always through PlaylistLibrary (the 500-track parts), then the window
    // reads the cache again.

    /// The local files among `ids`, and the rest: SoundCloud's playlists take only its own.
    fn split_local(&self, ids: Vec<i64>) -> (Vec<i64>, Vec<i64>) {
        ids.into_iter().partition(|id| swiftcloud_core::local_tracks::path_for_track_id(&self.store, *id).is_some())
    }

    pub fn create_playlist(self: &Arc<Self>, title: String, private: bool, ids: Vec<i64>, album: bool) {
        let set_type = album.then_some("album");
        self.spawn("playlist", move |s| {
            let (local, ids) = s.split_local(ids);
            match s.playlists.create_as(&title, private, &ids, set_type) {
                Ok(p) => {
                    crate::local_rows::add(&s.store, p.id, &local);
                    // What SoundCloud made of it, not what was asked for.
                    notice(match album && !p.is_album {
                        true => format!("Created “{}”, but SoundCloud made it a playlist", p.title),
                        false => format!("Created “{}”", p.title),
                    });
                    s.reload();
                }
                Err(e) => s.fail(e),
            }
        });
    }

    /// Edits what is said about a playlist or album.
    pub fn save_playlist(self: &Arc<Self>, id: i64, edit: swiftcloud_core::playlist_parts::PlaylistEdit) {
        self.spawn("playlist", move |s| {
            let result = s.playlists.edit(id, &edit).map_err(edit::Failure::from);
            s.reload();
            post(ServiceEvent::Edit(Box::new(edit::EditEvent::PlaylistSaved(id, result))));
        });
    }

    pub fn set_playlist_private(self: &Arc<Self>, id: i64, private: bool) {
        self.spawn("playlist", move |s| match s.playlists.set_privacy(id, private) {
            Ok(()) => s.reload(),
            Err(e) => s.fail(e),
        });
    }

    pub fn delete_playlist(self: &Arc<Self>, id: i64, title: String) {
        self.spawn("playlist", move |s| match s.playlists.delete(id) {
            Ok(()) => {
                notice(format!("Deleted “{title}”"));
                crate::local_rows::change(&s.store, id, Vec::clear);
                post(ServiceEvent::PlaylistGone(id));
                s.reload();
            }
            Err(e) => s.fail(e),
        });
    }

    pub fn add_to_playlist(self: &Arc<Self>, ids: Vec<i64>, playlist: i64, title: String) {
        if ids.len() > 50 {
            notice(format!("Adding {} to “{title}”…", model::plural(ids.len(), "track")));
        }
        self.spawn("playlist", move |s| {
            let count = ids.len();
            let (local, ids) = s.split_local(ids);
            crate::local_rows::add(&s.store, playlist, &local);
            let sent = if ids.is_empty() { Ok(()) } else { s.playlists.add(&ids, playlist) };
            match sent {
                Ok(()) => {
                    notice(match count {
                        1 => format!("Added to “{title}”"),
                        n => format!("Added {n} tracks to “{title}”"),
                    });
                    s.reload();
                }
                Err(e) => s.fail(e),
            }
        });
    }

    pub fn remove_from_playlist(self: &Arc<Self>, track: i64, playlist: i64) {
        self.spawn("playlist", move |s| {
            let (local, _) = s.split_local(vec![track]);
            if !local.is_empty() {
                crate::local_rows::change(&s.store, playlist, |rows| rows.retain(|id| *id != track));
                return s.reload();
            }
            match s.playlists.remove(&std::iter::once(track).collect(), playlist) {
                Ok(()) => s.reload(),
                Err(e) => s.fail(e),
            }
        });
    }

    /// Drag to reorder: the whole new order (`ids` is a permutation of the playlist). The
    /// window already shows it; the library is read back either way, so a failed write
    /// (with its toast) puts the old order back.
    pub fn reorder_playlist(self: &Arc<Self>, playlist: i64, ids: Vec<i64>) {
        self.spawn("playlist", move |s| {
            if let Err(e) = s.playlists.reorder(playlist, &ids) {
                s.fail(e);
            }
            s.reload();
        });
    }

    // Sign-in. The official connection is the broker flow (write access); the session is
    // the soundcloud.com token that reads the library. Nothing here reads the browsers
    // on its own: the one-time ways in (a browser row, a pasted token) are the user's
    // click, and everything after runs on what the app itself stores.

    /// "Continue with SoundCloud": SoundCloud's authorize page opens in the browser, the
    /// user allows, and the callback finishes the official connection. (The quiet
    /// headless mint needs a browser's cookies, so an app running on its own stored
    /// credentials always goes through the page.)
    pub fn connect(self: &Arc<Self>, _adding: bool) {
        self.spawn("connect", move |s| {
            s.signin.lock().unwrap().official_error = None;
            if let Err(e) = s.open_the_page() {
                toast(e.describe());
            }
            post(ServiceEvent::Account);
        });
    }

    /// Make browser session `b` the app's session (already validated by its `/me`).
    fn install(&self, b: &browser::BrowserSession) {
        swiftcloud_core::session::install_session(&self.client, &*self.store, &b.token, Some(&b.cookies), &b.me);
    }

    /// The session died. Reading the browsers would renew it (the read "Continue with
    /// <browser>" makes), but that read closes a Chromium browser for a moment, so it is
    /// only ever offered: the toast's button runs it ([`Self::read_browser_session`]).
    /// Without a Chromium browser here there is nothing to offer, and the note says how to
    /// sign in again. Once a run.
    pub fn renew_from_browsers(self: &Arc<Self>) {
        if self.renew_tried.swap(true, Ordering::SeqCst) {
            return;
        }
        // No session of its own is not an expired one: the account is here through its
        // connection, and the personal pages' note says what lights them up.
        let own_session = swiftcloud_core::session::stored_token(&*self.store).is_some();
        let fallback = if own_session { EXPIRED_NOTE } else { NO_SESSION_NOTE };
        self.offer_browser_read(if own_session { RENEW_OFFER } else { READ_OFFER }, fallback);
        post(ServiceEvent::Account);
    }

    /// Account › Renew Session from Browser…: the person asked, so the read runs now.
    /// False when no Chromium browser is installed to read (the caller says how else).
    pub fn renew_session_now(self: &Arc<Self>) -> bool {
        if self.installed_chromium().is_empty() {
            return false;
        }
        self.read_browser_session(RENEW_NOT_FOUND);
        true
    }

    /// Offer the browser read with a toast button, or say `fallback` when no Chromium
    /// browser is installed to read.
    fn offer_browser_read(&self, text: &str, fallback: &'static str) {
        if self.installed_chromium().is_empty() {
            toast(fallback);
        } else {
            post(ServiceEvent::BrowserReadOffer { text: text.to_string(), fallback });
        }
    }

    /// The browsers' session, read when the person asked for it (the toast's button).
    /// Each installed Chromium browser in turn is asked for the session it holds, the way
    /// "Continue with <browser>" asks ([`Self::read_the_browser`]), and the first
    /// signed-in one that is the account in becomes the session. `fallback` is said when
    /// nothing came of it. One read at a time.
    pub fn read_browser_session(self: &Arc<Self>, fallback: &'static str) {
        if self.site_capture_tried.swap(true, Ordering::SeqCst) {
            return;
        }
        self.spawn("site-session", move |s| {
            toast("Reading your soundcloud.com session from your browser — it closes for a moment and comes back.");
            // A sign-in trip that just ran is still putting the browser back; give it a moment.
            std::thread::sleep(std::time::Duration::from_secs(3));
            let current = *s.account.read().unwrap();
            let mut found = None;
            for kind in s.installed_chromium() {
                match s.read_the_browser(kind) {
                    Ok(b) if current.is_none_or(|id| id == b.me.id) => {
                        found = Some(b);
                        break;
                    }
                    // Another account's session: never switched to behind the user's back.
                    Ok(b) => swiftcloud_core::diag!(
                        "sign-in: {} is signed in to SoundCloud as {}, not as the account in",
                        kind.display_name(),
                        b.me.username
                    ),
                    Err(e) => swiftcloud_core::diag!("sign-in: {}'s own read: {}", kind.display_name(), e.describe()),
                }
            }
            match found {
                Some(b) => {
                    let from = b.kind.display_name().to_string();
                    s.install(&b);
                    s.signed_in_as(&b.me, false);
                    notice(format!("Signed in with your soundcloud.com session from {from}."));
                }
                None => toast(fallback),
            }
            s.site_capture_tried.store(false, Ordering::SeqCst);
            post(ServiceEvent::Account);
        });
    }

    /// `swiftcloud://oauth/callback?state=…&code=…` from the broker's page.
    pub fn handle_callback(self: &Arc<Self>, url: String) {
        let app = self.clone();
        self.spawn("callback", move |s| {
            let result = s.official.handle_callback(&url);
            s.connecting.store(false, Ordering::SeqCst);
            match result {
                Ok(()) => {
                    {
                        let mut ui = s.signin.lock().unwrap();
                        ui.official_error = None;
                        ui.official_note = None;
                        ui.error = None;
                        ui.error_privacy = false;
                    }
                    let authorized = s.official.stored_username();
                    let official_user = s.official.stored_user_id();
                    let current = *s.account.read().unwrap();
                    // The mint's token is already the connection's. Only the account in
                    // takes its own back (a renewal of it); an added account keeps its
                    // token named and lands through it below.
                    if current == official_user {
                        s.official.set_active_account(current);
                    }
                    notice(format!("Connected to SoundCloud as {}", authorized.as_deref().unwrap_or("you")));
                    // A "Continue with <browser>" row was waiting for this allow: that
                    // browser's own read finishes the sign-in with the session it holds —
                    // the person signs in to soundcloud.com on the way (the account they
                    // are adding), so the read is made afresh, whatever it said before.
                    let pending = s.importing.lock().unwrap().as_ref().copied();
                    let landed = pending
                        .and_then(|kind| s.quiet_sign_in_of(kind))
                        .map(|b| {
                            s.install(&b);
                            b.me
                        });
                    match landed {
                        Some(me) => s.signin_finished(Ok(me)),
                        None => {
                            if pending.is_some() || current != official_user || s.expired.load(Ordering::SeqCst) {
                                // The connection alone signs the library in now: the
                                // account is read from the official api and everything
                                // of the account's own is read through it. The browser's
                                // session would add the personal pages and the writes the
                                // official api lacks — a browser below, or the paste field.
                                if let Some(me) = s.official_only_identity(official_user) {
                                    s.signin_finished(Ok(me));
                                    // No browser row was in this sign-in: the session the
                                    // person may have signed in with on the way is offered
                                    // (a row's own read already said).
                                    if pending.is_none() {
                                        app.offer_browser_read(READ_OFFER, NO_SESSION_NOTE);
                                    }
                                    return;
                                }
                                let mut ui = s.signin.lock().unwrap();
                                // The browser read's own diagnosis leads; the browser rows
                                // and the paste field below are the ways in.
                                ui.official_note = Some(match &ui.error {
                                    Some(why) => format!(
                                        "{why} Your library is read through this connection meanwhile; to finish, pick \
                                         Continue with your browser again, or paste the token below."
                                    ),
                                    None => "Your library is read through this connection. To like, repost and comment too, sign in \
                                             with your soundcloud.com session: a browser below, or the paste field."
                                        .into(),
                                });
                            }
                            s.signin_cleared();
                        }
                    }
                }
                Err(e) => {
                    // A stale answer (an old tab landing again, a code already spent —
                    // "invalid_grant") is noise from a flow that already finished: say it
                    // in the log, not to the user. Real failures keep both surfaces.
                    if matches!(e, swiftcloud_core::auth::CallbackError::Expired) {
                        swiftcloud_core::diag!("sign-in: a stale callback arrived ({e})");
                    } else {
                        s.signin.lock().unwrap().official_error = Some(e.to_string());
                        toast(e.to_string());
                        s.signin_cleared();
                    }
                }
            }
            post(ServiceEvent::Account);
        });
    }

    /// The sign-in sheet was closed (its Cancel, mid-wait): the window stops waiting and
    /// the attempt is over. A callback that still arrives finishes the sign-in as usual.
    pub fn cancel_signin(&self) {
        self.connecting.store(false, Ordering::SeqCst);
        self.signin_cleared();
        post(ServiceEvent::Account);
    }

    pub fn disconnect(&self) {
        self.official.disconnect();
        self.connecting.store(false, Ordering::SeqCst);
        post(ServiceEvent::Account);
    }

    /// Paste the `oauth_token` cookie: validated against `me`, kept in the database's kv
    /// (the Swift layout), then the library syncs.
    pub fn sign_in_with_token(self: &Arc<Self>, raw: String) {
        self.signin_started(None);
        self.spawn("sign-in", move |s| {
            let result = swiftcloud_core::session::sign_in(&s.client, &*s.store, &raw);
            // The pasted token is a browser session too: when SoundCloud's authorize page
            // accepts it, the official connection (refreshing, write-capable) is minted
            // from it. A refusal keeps the session as it is and the sheet says how to get
            // the official one.
            if result.is_ok() && !s.official.is_connected() {
                match s.official.mint(&format!("oauth_token={raw}")) {
                    Ok(()) => {}
                    Err(swiftcloud_core::auth::CallbackError::NeedsBrowser) => {}
                    Err(e) => {
                        s.signin.lock().unwrap().official_error = Some(e.to_string());
                    }
                }
            }
            s.signin_finished(result);
        });
    }

    /// An attempt starts: the sheet's old error goes, and `kind` (a browser) or the token
    /// field shows its spinner. The sheet disables every way in meanwhile (SignInView.busy).
    fn signin_started(&self, kind: Option<BrowserKind>) {
        {
            let mut ui = self.signin.lock().unwrap();
            ui.error = None;
            ui.error_privacy = false;
            ui.token_busy = kind.is_none();
        }
        *self.importing.lock().unwrap() = kind;
        post(ServiceEvent::Account);
    }

    /// The attempt ended: the session is in, or the sheet says why not, inline (SignInView).
    fn signin_finished(&self, result: Result<swiftcloud_core::dto::User, swiftcloud_core::error::Error>) {
        self.signin_cleared();
        {
            let mut ui = self.signin.lock().unwrap();
            ui.error = result.as_ref().err().map(|e| e.describe());
            ui.error_privacy = matches!(result, Err(swiftcloud_core::error::Error::PrivacyBlocked(_)));
        }
        match result {
            Ok(me) => self.signed_in_as(&me, true),
            Err(_) => post(ServiceEvent::Account),
        }
    }

    /// The wait is over however it ended: the sheet's spinners go and the form returns.
    fn signin_cleared(&self) {
        *self.importing.lock().unwrap() = None;
        self.signin.lock().unwrap().token_busy = false;
    }

    /// The sheet was opened: last time's error doesn't greet it.
    pub fn clear_signin_error(&self) {
        let mut ui = self.signin.lock().unwrap();
        ui.error = None;
        ui.error_privacy = false;
        ui.official_error = None;
        ui.official_note = None;
    }

    /// "Continue with Firefox / Chrome…" (`SessionStore.importSession`): that browser's
    /// signed-in sessions (every profile), one picked, installed, then the library syncs.
    /// Adding an account picks one that isn't the account already in; a reconnect prefers
    /// the expired account's own. Failures say what to do (Swift's wording): not
    /// installed, not signed in there, the keychain refused.
    pub fn import_browser(self: &Arc<Self>, kind: BrowserKind) {
        self.signin_started(Some(kind));
        self.spawn("sign-in-browser", move |s| {
            let current = *s.account.read().unwrap();
            let adding = s.has_token() && !s.expired.load(Ordering::SeqCst);
            let result = match browser::signed_in_sessions_on_system(&s.client, Some(kind)) {
                Ok(found) => {
                    let pick = if adding {
                        found.iter().find(|b| Some(b.me.id) != current)
                    } else {
                        found.iter().find(|b| Some(b.me.id) == current).or(found.first())
                    };
                    match pick {
                        Some(b) => {
                            s.install(b);
                            Some(Ok(b.me.clone()))
                        }
                        None => Some(Err(swiftcloud_core::Error::Message(format!(
                            "{name} is signed in to SoundCloud only as {who}, the account you're already using. Sign in as the other account in another {name} profile (or another browser), then try again.",
                            name = kind.display_name(),
                            who = found.first().map_or("you", |b| b.me.username.as_str()),
                        )))),
                    }
                }
                // The browser's refusal (macOS privacy, the keychain) or the network: the
                // sheet says it as it is — another way in wouldn't get past it either.
                Err(e @ (swiftcloud_core::Error::PrivacyBlocked(_) | swiftcloud_core::Error::Transport(_))) => {
                    Some(Err(e))
                }
                // Nothing readable there. A Chromium browser that locks its newest cookies
                // away is asked to read them itself (the user picked this browser); the
                // connection alone can be the sign-in (the library reads through it); else
                // SoundCloud's page opens and the callback finishes the sign-in — the
                // sheet keeps its waiting page until then (or a Cancel): not an error.
                Err(plain) => match s.quiet_sign_in_of(kind) {
                    Some(b) => {
                        s.install(&b);
                        Some(Ok(b.me))
                    }
                    None => match s.official_only_identity(current) {
                        // The connection's account lands — unless this was an add and it
                        // is the one already in: then the add has nothing to land and the
                        // sheet says so.
                        Some(me) if !adding || Some(me.id) != current => Some(Ok(me)),
                        Some(me) => Some(Err(swiftcloud_core::Error::Message(format!(
                            "{name} is signed in to SoundCloud only as {who}, the account you're already using. Sign in as the other account in another {name} profile (or another browser), then try again.",
                            name = kind.display_name(),
                            who = me.username.as_str(),
                        )))),
                        None => match s.open_the_page() {
                            // SoundCloud's page opens for the person, who may sign in to
                            // soundcloud.com on the way: the browser read's "no session"
                            // is withdrawn, and the landing reads the browser again.
                            Ok(()) => {
                                s.signin.lock().unwrap().error = None;
                                None
                            }
                            Err(_) => Some(Err(plain)),
                        },
                    },
                },
            };
            if let Some(result) = result {
                s.signin_finished(result);
            }
        });
    }

    /// A Chromium browser's own read of its SoundCloud session: the cookies it locks away
    /// are read through its own binary on the real profile, with the authorize trip (which
    /// connects the official side too), and `/me` names whose session the jar is. Firefox
    /// has nothing locked away: its session comes from the plain read.
    fn read_the_browser(&self, kind: BrowserKind) -> Result<browser::BrowserSession, swiftcloud_core::Error> {
        let cookies =
            browser::mint_from_one(&self.official, kind).map_err(|e| swiftcloud_core::Error::Message(e.to_string()))?;
        browser::identify(&self.client, kind, cookies)
    }

    /// [`Self::read_the_browser`] for the sign-in sheet: a jar the api refused is the
    /// sheet's own diagnosis, and None.
    fn quiet_sign_in_of(&self, kind: BrowserKind) -> Option<browser::BrowserSession> {
        if kind.is_firefox() {
            return None;
        }
        match self.read_the_browser(kind) {
            Ok(b) => Some(b),
            Err(why) => {
                self.signin.lock().unwrap().error = Some(why.describe());
                None
            }
        }
    }

    /// The Chromium browsers installed here, in the order the engine lists them.
    fn installed_chromium(&self) -> Vec<BrowserKind> {
        swiftcloud_core::browser::installed(&swiftcloud_core::browser::Locations::system())
            .into_iter()
            .filter(|k| !k.is_firefox())
            .collect()
    }

    /// The connected account's identity, when the connection is the sign-in: no site
    /// session anywhere, so the library reads through the official api. `want` names the
    /// account the connection last landed (an added one): the connection is pointed at it
    /// first, so the read names the account just allowed and not the one already in.
    /// `None` when a site session is in (it reads everything itself) or the connection
    /// can't say who it is.
    fn official_only_identity(&self, want: Option<i64>) -> Option<swiftcloud_core::dto::User> {
        if swiftcloud_core::session::stored_token(&*self.store).is_some() {
            return None;
        }
        if want != *self.account.read().unwrap() {
            let changed = self.official.set_active_account(want);
            if changed {
                self.official.load_identity();
            }
        }
        let me = swiftcloud_core::sync::me(&self.catalog);
        match &me {
            Ok(u) => swiftcloud_core::diag!("sign-in: the connection named its account: {}", u.username),
            Err(e) => swiftcloud_core::diag!("sign-in: the connection couldn't say who it is: {}", e.describe()),
        }
        me.ok()
    }

    /// Switch to a connected-only account (the site keeping its api-v2 token): its
    /// official connection answers `me`, and everything of the account's own reads
    /// through it. The session-less twin of `session::switch_account`.
    fn official_switch(&self, id: i64) -> Result<swiftcloud_core::dto::User, swiftcloud_core::error::Error> {
        use swiftcloud_core::session::TOKEN_KEY;
        use swiftcloud_core::sync_store::SyncStore;
        let shared: &dyn SyncStore = &*self.store;
        // The account in may have a site session of its own: still on the client (and in
        // `session.token`), it would answer `me` — and read the library — as that account.
        // It is taken off for the move (the switcher keeps it for the way back) and put
        // back if the move fails.
        let previous_raw = shared.value(TOKEN_KEY);
        let previous_token = swiftcloud_core::session::stored_token(&*self.store);
        let previous_account = *self.account.read().unwrap();
        self.client.set_token(None);
        shared.delete_value(TOKEN_KEY);
        if self.official.set_active_account(Some(id)) {
            self.official.load_identity();
        }
        let result = swiftcloud_core::sync::me(&self.catalog).and_then(|me| {
            if me.id == id {
                Ok(me)
            } else {
                Err(swiftcloud_core::error::Error::Message(
                    "That account's SoundCloud connection answered as another account. Sign in to it again.".into(),
                ))
            }
        });
        if result.is_err() {
            if let Some(raw) = previous_raw {
                shared.set_value(TOKEN_KEY, &raw);
            }
            self.client.set_token(previous_token);
            self.official.set_active_account(previous_account);
        }
        result
    }

    /// The visible sign-in: SoundCloud's page opens in the browser, the user signs in
    /// there and presses Allow, and the callback continues on its own. `Ok(())`: the page
    /// is open and the sheet waits (its waiting page) until the callback or a Cancel —
    /// a wait, never an error to paint red.
    fn open_the_page(&self) -> Result<(), swiftcloud_core::Error> {
        self.connecting.store(true, Ordering::SeqCst);
        post(ServiceEvent::Account);
        match self.official.authorize_url() {
            Ok(url) => match crate::signin::open_browser(&url) {
                Ok(()) => Ok(()),
                Err(e) => {
                    self.connecting.store(false, Ordering::SeqCst);
                    Err(swiftcloud_core::Error::Message(format!("Couldn't open the browser: {e}")))
                }
            },
            Err(e) => {
                self.connecting.store(false, Ordering::SeqCst);
                Err(e)
            }
        }
    }

    /// A session was just installed for `me`: the window is signed in as them, with the other
    /// account's stores dropped when this is a different one (adding an account).
    /// `announce`: false for the silent renewal (no toast, no authorize prompt).
    fn signed_in_as(&self, me: &swiftcloud_core::dto::User, announce: bool) {
        self.session_installed();
        self.renew_tried.store(false, Ordering::SeqCst);
        let other = self.account.read().unwrap().is_some_and(|id| id != me.id);
        self.has_token.store(true, Ordering::SeqCst);
        self.enter_account(me);
        if announce {
            notice(format!("Signed in as {}", me.username));
            // The session reads the library; likes, reposts, follows, comments and
            // playlist edits need the official API's authorization (the browser
            // round-trip). Ask now, at the moment it matters, instead of at the first
            // failed write later.
            authorize_prompt(&self.official);
        }
        post(ServiceEvent::SignedIn);
        if other {
            post(ServiceEvent::AccountSwitched);
        }
        post(ServiceEvent::Account);
        // The window shows the new account at once (its cache, the switcher's new order);
        // the sync's own reload follows. Until then the window would still name the old
        // account as the active one, and a click on its row would "switch" to the
        // account already in.
        self.reload();
        self.sync_now();
    }

    /// `me` becomes the window's account. Another account than the one in (or none):
    /// its likes cache is swapped in and the per-account stores start over; the same
    /// one (a renewal) keeps everything.
    fn enter_account(&self, me: &swiftcloud_core::dto::User) {
        let from = *self.account.read().unwrap();
        if from != Some(me.id) {
            // The account first: a sync of the old one still running sees it changed and
            // leaves the swapped-in cache alone.
            *self.account.write().unwrap() = Some(me.id);
            swiftcloud_core::sync::swap_like_cache(&*self.store, from, Some(me.id));
            self.reset_account_stores();
        }
        self.adopt(me);
    }

    fn reset_account_stores(&self) {
        self.follows.reset();
        self.reposts.reset();
        post(ServiceEvent::Social(Box::default()));
        self.likes.reset();
        post(ServiceEvent::LikesReset);
        self.playlists.reset();
        self.unavailable.reset();
    }

    /// The account switcher: install a remembered account's session (`SessionStore.switchAccount`
    /// re-validates it; a refusal keeps the current one), reset the account's stores and
    /// load the new one's. Toast "Switched to …". One switch at a time (a second click
    /// while the first is moving tokens would interleave their installs); the window
    /// repaints from the cache as soon as the session is in — the sync continues after.
    pub fn switch_account(self: &Arc<Self>, id: i64) {
        if self.switching.swap(true, Ordering::SeqCst) {
            return;
        }
        post(ServiceEvent::Account);
        self.spawn("switch", move |s| {
            // A connected-only account (the site keeping its api-v2 token) has no session
            // to re-validate: its official connection answers `me`, and everything of the
            // account's own reads through it.
            let result = s.switch_to_remembered(id);
            s.switching.store(false, Ordering::SeqCst);
            match result {
                Ok(me) => {
                    notice(format!("Switched to {}", me.username));
                    s.switched_to(&me);
                    s.sync_now();
                }
                // The window still shows the switching state (rows dimmed); without this
                // post it never hears the attempt is over.
                Err(e) => {
                    toast(e.describe());
                    post(ServiceEvent::Account);
                }
            }
        });
    }

    /// Move the session to remembered account `id`: a site session is re-validated
    /// (`session::switch_account`); a connected-only account (the site keeping its api-v2
    /// token) moves on its official connection instead.
    fn switch_to_remembered(&self, id: i64) -> Result<swiftcloud_core::dto::User, swiftcloud_core::error::Error> {
        let remembered = swiftcloud_core::session::accounts(&*self.store).into_iter().find(|a| a.id == id);
        match remembered.map(|a| a.has_site_token()) {
            Some(false) => self.official_switch(id),
            _ => swiftcloud_core::session::switch_account(&self.client, self.store.clone(), id),
        }
    }

    /// A remembered account's session was just installed: the window is on it, painted
    /// from its cache. The caller runs the sync after.
    fn switched_to(&self, me: &swiftcloud_core::dto::User) {
        self.session_installed();
        self.has_token.store(true, Ordering::SeqCst);
        self.enter_account(me);
        post(ServiceEvent::AccountSwitched);
        post(ServiceEvent::Account);
        // At once, not after the sync (see `signed_in_as`).
        self.reload();
    }

    /// Remove a remembered account. Removing the signed-in one moves the window to the
    /// next remembered account (most recently used first) — the others stay signed in;
    /// only when none of them can take over is it a sign-out.
    pub fn forget_account(self: &Arc<Self>, id: i64) {
        self.spawn("forget", move |s| {
            let was_active = *s.account.read().unwrap() == Some(id);
            swiftcloud_core::session::forget_account(&*s.store, id);
            let others = swiftcloud_core::session::accounts(&*s.store);
            let next = was_active
                .then(|| {
                    others
                        .iter()
                        // Connected-only accounts take over too (the switcher's own way).
                        .find_map(|a| s.switch_to_remembered(a.id).ok())
                })
                .flatten();
            match &next {
                Some(me) => {
                    notice(format!("Account removed. Switched to {}", me.username));
                    s.switched_to(me);
                }
                None => {
                    if was_active {
                        s.sign_out_now();
                    }
                    notice("Account removed");
                }
            }
            // After the swap above, which put the removed account's likes aside.
            swiftcloud_core::sync::forget_like_cache(&*s.store, id);
            post(ServiceEvent::AccountRemoved {
                signed_out: was_active && next.is_none(),
                others_left: !others.is_empty(),
            });
            s.reload();
            if next.is_some() {
                s.sync_now();
            }
        });
    }

    /// AppCore.signOut: the session and last account are forgotten, the official token
    /// deactivated (kept for the next sign-in of that account), account stores reset.
    pub fn sign_out(self: &Arc<Self>) {
        self.spawn("sign-out", |s| {
            s.sign_out_now();
            s.reload();
        });
    }

    /// A session was just installed (sign-in, switch): it is a fresh one, with the refresh
    /// token its login left (none for a pasted or imported token).
    fn session_installed(&self) {
        self.refresher.set_refresh_token(swiftcloud_core::session::stored_refresh_token(&*self.store));
        if self.expired.swap(false, Ordering::SeqCst) {
            post(ServiceEvent::Account);
        }
    }

    fn sign_out_now(&self) {
        self.renew_tried.store(false, Ordering::SeqCst);
        self.refresher.set_refresh_token(None);
        self.expired.store(false, Ordering::SeqCst);
        swiftcloud_core::session::sign_out(&self.client, &*self.store);
        self.official.set_active_account(None);
        let from = self.account.write().unwrap().take();
        // The account's likes go aside for its next sign-in; the cache is left empty.
        swiftcloud_core::sync::swap_like_cache(&*self.store, from, None);
        self.has_token.store(false, Ordering::SeqCst);
        self.connecting.store(false, Ordering::SeqCst);
        self.reset_account_stores();
        post(ServiceEvent::Account);
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        for dir in [self.scratch_downloads.take(), self.scratch_caches.take()].into_iter().flatten() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// The downloads folder and the scratch folder made for it (removed on exit), in order:
/// --downloads; a scratch copy of the database gets a scratch folder (a test run must
/// not move or mark the real downloads); else the folder chosen in Settings; else
/// Swift's default.
fn downloads_root(
    explicit: Option<PathBuf>,
    scratch_database: bool,
    chosen: Option<PathBuf>,
    default: PathBuf,
    tag: &str,
) -> (PathBuf, Option<PathBuf>) {
    match (explicit, scratch_database) {
        (Some(dir), _) => (dir, None),
        (None, true) => {
            let dir = std::env::temp_dir().join(format!("swiftcloud-downloads-{tag}"));
            (dir.clone(), Some(dir))
        }
        (None, false) => (chosen.unwrap_or(default), None),
    }
}

/// A scratch folder of this run's own: the tests of one suite share a process, and one
/// test's closing must not remove another's files (the pid alone isn't enough).
fn scratch_tag() -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    format!("{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_sign_in_asks_for_the_authorization_it_needs() {
        let (services, _store, dir) = local_services("authorize-prompt");
        // Nothing else listens: a collector for what the sign-in posts.
        let events: Arc<Mutex<Vec<ServiceEvent>>> = Arc::default();
        let got = events.clone();
        install_ui(move |e| got.lock().unwrap().push(e));
        let me = swiftcloud_core::dto::User {
            id: 7,
            username: "seven".into(),
            full_name: None,
            avatar_url: None,
            permalink_url: None,
            followers_count: None,
            followings_count: None,
            track_count: None,
            playlist_count: None,
            likes_count: None,
            verified: false,
            city: None,
            country: None,
            description: None,
            banner_url: None,
        };
        services.signed_in_as(&me, true);
        // The post queue drains through the event loop, which the headless test doesn't
        // run: drain it here (the same function the runtime's loop invokes).
        wait_for("authorize toast", || {
            drain();
            events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, ServiceEvent::ToastAction { action: "Authorize", url: None, .. }))
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn downloads_go_where_swift_puts_them() {
        let p = |s: &str| Some(PathBuf::from(s));
        let default = PathBuf::from("/data/NativeCloud/Offline");
        // Nothing chosen: the default, with downloads working without --downloads.
        assert_eq!(downloads_root(None, false, None, default.clone(), "7"), (default.clone(), None));
        // The folder from Settings.
        assert_eq!(downloads_root(None, false, p("/Volumes/x"), default.clone(), "7"), ("/Volumes/x".into(), None));
        // --downloads wins; a scratch copy never touches either.
        assert_eq!(downloads_root(p("/tmp/d"), false, p("/Volumes/x"), default.clone(), "7"), ("/tmp/d".into(), None));
        let (dir, scratch) = downloads_root(None, true, p("/Volumes/x"), default, "7");
        assert_eq!(scratch.as_ref(), Some(&dir));
        assert!(dir.ends_with("swiftcloud-downloads-7"));
    }

    #[test]
    fn feed_kinds_keep_the_pages_names() {
        for (kind, name) in [
            (FeedKind::Track, "track"),
            (FeedKind::TrackRepost, "track_repost"),
            (FeedKind::TrackLike, "track_like"),
            (FeedKind::Playlist, "playlist"),
            (FeedKind::PlaylistRepost, "playlist_repost"),
            (FeedKind::PlaylistLike, "playlist_like"),
        ] {
            assert_eq!(feed_kind(kind), name);
        }
    }

    #[test]
    fn timestamps_read_like_theme_relative() {
        let at = |secs_ago: i64| {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
            swiftcloud_core::cache::swift::iso8601(now - secs_ago)
        };
        assert_eq!(ago(Some(&at(2 * 3600 + 30))), "2 hr. ago");
        assert_eq!(ago(Some(&at(3 * 86_400))), "3 days ago");
        assert_eq!(ago(Some("not a date")), "");
        assert_eq!(ago(None), "");
    }

    /// The engine services over a scratch database: no token, nothing reaches the network.
    fn local_services(tag: &str) -> (Arc<Services>, Arc<swiftcloud_core::cache::CacheStore>, PathBuf) {
        local_services_at(tag, "http://127.0.0.1:9")
    }

    fn local_services_at(tag: &str, api: &str) -> (Arc<Services>, Arc<swiftcloud_core::cache::CacheStore>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("swiftcloud-services-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db.sqlite");
        {
            let store = swiftcloud_core::cache::CacheStore::open(&path).unwrap();
            store.set_value("session.lastAccount", b"7").unwrap();
        }
        let db = Arc::new(crate::db::Database::open(Some(&path), true).unwrap());
        let config = ServiceConfig {
            token: None,
            api_base: Some(api.into()),
            downloads: None,
            prefs: crate::prefs::Prefs::new(None, false),
        };
        let services = Services::new(config, db.clone()).unwrap();
        (services, db.store(), dir)
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        // A loaded CI runner (2 cores, the other tests live) can keep a step pending
        // for seconds; the answer itself is local and instant.
        for _ in 0..800 {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("timed out: {what}");
    }

    #[test]
    fn a_failed_token_sign_in_says_why_inline_and_a_reopened_sheet_forgets_it() {
        let (services, _store, dir) = local_services("signin-error");
        assert_eq!(services.account_state().error, None);
        services.sign_in_with_token("not-a-token".into());
        // Nothing listens on the API address: the attempt ends with a reason, not a toast.
        wait_for("sign-in error", || services.account_state().error.is_some());
        let state = services.account_state();
        assert!(!state.token_busy && state.importing.is_none() && !state.signed_in);
        assert!(!state.error.unwrap().is_empty());
        services.clear_signin_error();
        assert_eq!(services.account_state().error, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// api-v2's `me` names b (id 7) and the official api's `me` names lake (id 77): the
    /// two sides a connected-only sign-in walks. Everything else answers empty.
    fn two_apis() -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut conn in listener.incoming().flatten() {
                let mut buf = [0; 4096];
                let n = conn.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path =
                    req.split_whitespace().nth(1).unwrap_or_default().split('?').next().unwrap_or_default().to_string();
                let who = if path.contains("/official/") { (77, "lake") } else { (7, "b") };
                let body = format!(
                    r#"{{"kind":"user","id":{},"urn":"soundcloud:users:{}","username":"{}","permalink_url":"https://soundcloud.com/{}","avatar_url":"","followers_count":10,"followings_count":2,"track_count":3,"playlist_count":1,"verified":false,"city":"","country_code":"DE"}}"#,
                    who.0, who.0, who.1, who.1
                );
                let _ = conn.write_all(
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                        .as_bytes(),
                );
            }
        });
        base
    }

    fn lake() -> swiftcloud_core::dto::User {
        swiftcloud_core::dto::User::from_json(&serde_json::json!({
            "kind": "user", "id": 77, "urn": "soundcloud:users:77", "username": "lake",
            "permalink_url": "https://soundcloud.com/lake", "avatar_url": "",
            "followers_count": 10, "followings_count": 2, "track_count": 3, "playlist_count": 1,
            "verified": false, "city": "", "country_code": "DE"
        }))
        .unwrap()
    }

    /// The add-account landing when the browser holds no session: the connection (the
    /// mint put its fresh token under the account's key) is pointed at the account it
    /// just allowed, and that account's identity comes back through the official api —
    /// not the account already in.
    #[test]
    fn a_connected_only_add_reads_the_account_it_just_allowed() {
        let base = two_apis();
        let (services, store, dir) = local_services_at("add-connection", &base);
        store
            .set_value(
                &swiftcloud_core::auth::storage_key(77),
                r#"{"access":"lake-token","expiresAt":4000000000.0,"username":"lake","userURN":"soundcloud:users:77"}"#
                    .as_bytes(),
            )
            .unwrap();
        let me = services.official_only_identity(Some(77)).expect("the connection names its account");
        assert_eq!(me.id, 77);
        assert!(services.official.is_connected(), "the connection now reads lake");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The switcher carries a connected-only account (remembered through its connection)
    /// and moves to it on that connection: `me` names it and the library reads as it.
    #[test]
    fn the_switcher_moves_to_a_connected_only_account_on_its_connection() {
        let base = two_apis();
        let (services, store, dir) = local_services_at("switch-connection", &base);
        store
            .set_value(
                &swiftcloud_core::auth::storage_key(77),
                r#"{"access":"lake-token","expiresAt":4000000000.0,"username":"lake","userURN":"soundcloud:users:77"}"#
                    .as_bytes(),
            )
            .unwrap();
        swiftcloud_core::session::remember(&*store, &lake());
        assert_eq!(
            swiftcloud_core::session::accounts(&*store).iter().map(|a| (a.id, a.has_site_token())).collect::<Vec<_>>(),
            [(77, false)],
            "remembered without a site token"
        );
        services.switch_account(77);
        wait_for("the switch", || *services.account.read().unwrap() == Some(77));
        wait_for("the connection follows", || services.official.is_connected());
        std::thread::sleep(Duration::from_millis(400)); // the sync behind the switch drains
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Removing the account in hands the window to the next remembered one — a
    /// connected-only account too (it moves on its connection) — instead of signing out.
    #[test]
    fn removing_the_account_in_hands_over_to_a_connected_only_one() {
        let base = two_apis();
        let (services, store, dir) = local_services_at("forget-handover", &base);
        store
            .set_value(
                &swiftcloud_core::auth::storage_key(77),
                r#"{"access":"lake-token","expiresAt":4000000000.0,"username":"lake","userURN":"soundcloud:users:77"}"#
                    .as_bytes(),
            )
            .unwrap();
        // lake first, while no session is stored (connected-only), then b's own session.
        swiftcloud_core::session::remember(&*store, &lake());
        let b = swiftcloud_core::dto::User::from_json(&serde_json::json!({
            "kind": "user", "id": 7, "urn": "soundcloud:users:7", "username": "b",
            "permalink_url": "https://soundcloud.com/b", "avatar_url": "",
            "followers_count": 1, "followings_count": 1, "track_count": 0, "playlist_count": 0,
            "verified": false, "city": "", "country_code": "DE"
        }))
        .unwrap();
        swiftcloud_core::session::install_session(&services.client, &*store, "b-token", None, &b);
        *services.account.write().unwrap() = Some(7);
        services.has_token.store(true, Ordering::SeqCst);
        assert_eq!(
            swiftcloud_core::session::accounts(&*store).iter().map(|a| (a.id, a.has_site_token())).collect::<Vec<_>>(),
            [(7, true), (77, false)]
        );
        services.forget_account(7);
        wait_for("the hand-over", || *services.account.read().unwrap() == Some(77));
        assert!(services.has_token(), "still signed in, as lake");
        assert_eq!(swiftcloud_core::session::accounts(&*store).iter().map(|a| a.id).collect::<Vec<_>>(), [77]);
        std::thread::sleep(Duration::from_millis(400)); // the sync behind the switch drains
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// From an account with a site session to a connected-only one and back: the move
    /// takes the old site session off (it would answer `me` as the old account), and the
    /// way back re-validates the old account's remembered session.
    #[test]
    fn the_switcher_goes_to_a_connected_only_account_and_back() {
        let base = two_apis();
        let (services, store, dir) = local_services_at("switch-and-back", &base);
        store
            .set_value(
                &swiftcloud_core::auth::storage_key(77),
                r#"{"access":"lake-token","expiresAt":4000000000.0,"username":"lake","userURN":"soundcloud:users:77"}"#
                    .as_bytes(),
            )
            .unwrap();
        // lake first, while no session is stored (connected-only), then b's own session.
        swiftcloud_core::session::remember(&*store, &lake());
        let b = swiftcloud_core::dto::User::from_json(&serde_json::json!({
            "kind": "user", "id": 7, "urn": "soundcloud:users:7", "username": "b",
            "permalink_url": "https://soundcloud.com/b", "avatar_url": "",
            "followers_count": 1, "followings_count": 1, "track_count": 0, "playlist_count": 0,
            "verified": false, "city": "", "country_code": "DE"
        }))
        .unwrap();
        swiftcloud_core::session::install_session(&services.client, &*store, "b-token", None, &b);
        *services.account.write().unwrap() = Some(7);
        services.has_token.store(true, Ordering::SeqCst);
        assert_eq!(
            swiftcloud_core::session::accounts(&*store).iter().map(|a| (a.id, a.has_site_token())).collect::<Vec<_>>(),
            [(7, true), (77, false)]
        );
        services.switch_account(77);
        wait_for("the move to lake", || {
            *services.account.read().unwrap() == Some(77) && !services.switching.load(Ordering::SeqCst)
        });
        assert_eq!(swiftcloud_core::session::stored_token(&*store), None, "b's site session isn't lake's");
        std::thread::sleep(Duration::from_millis(400)); // the sync behind the switch drains
        services.switch_account(7);
        wait_for("the way back to b", || *services.account.read().unwrap() == Some(7));
        assert_eq!(swiftcloud_core::session::stored_token(&*store).as_deref(), Some("b-token"));
        std::thread::sleep(Duration::from_millis(400));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two seconds of mono 16-bit PCM at 8 kHz, quiet then loud.
    fn two_second_wav() -> Vec<u8> {
        let frames: u32 = 16_000;
        let mut out = Vec::new();
        out.extend(b"RIFF");
        out.extend((36 + frames * 2).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend([16, 0, 0, 0, 1, 0, 1, 0]);
        out.extend(8000u32.to_le_bytes());
        out.extend(16_000u32.to_le_bytes());
        out.extend([2, 0, 16, 0]);
        out.extend(b"data");
        out.extend((frames * 2).to_le_bytes());
        for i in 0..frames {
            let loud = if i < frames / 2 { 0.1 } else { 0.8 };
            let v = (i as f64 * 440.0 * std::f64::consts::TAU / 8000.0).sin() * loud;
            out.extend(((v * 32767.0) as i16).to_le_bytes());
        }
        out
    }

    #[test]
    fn a_local_file_and_a_track_whose_waveform_cant_be_fetched_are_drawn_from_their_audio() {
        use swiftcloud_core::local_tracks::{local_id, LocalTrack};
        let (services, store, dir) = local_services("wave-audio");
        let music = dir.join("music");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::write(music.join("a.wav"), two_second_wav()).unwrap();
        services.import_folders(vec![music.clone()], false);
        wait_for("import", || store.local_tracks().map_or(0, |t| t.len()) == 1);
        wait_for("importing flag cleared", || services.busy.lock().unwrap().imports == 0);
        let a = {
            let p = music.join("a.wav");
            LocalTrack { id: local_id(&p), path: p, title: String::new(), artist: None, album: None, duration_ms: 0 }
                .track_id()
        };
        // No URL (a local file): its audio. 100 windows of 20 ms, the loud second half high.
        let drawn = services.wave_samples(a, None).expect("drawn from the file");
        assert_eq!(drawn.len(), 100);
        assert!(drawn[10] < 0.2 && drawn[90] > 0.9, "{:?} {:?}", drawn[10], drawn[90]);
        // A URL nothing answers on (a download of a track the CDN lost, or no network): the
        // audio again.
        let again = services.wave_samples(a, Some("http://127.0.0.1:9/wave/gone.json")).expect("falls back");
        assert_eq!(again, drawn);
        // Nothing on disk and nothing to fetch: the placeholder stays.
        assert_eq!(services.wave_samples(a ^ 1, None), None);
        assert_eq!(services.wave_samples(a ^ 1, Some("http://127.0.0.1:9/wave/gone.json")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn music_folders_import_play_from_their_files_and_rescan() {
        use swiftcloud_core::local_tracks::{local_id, LocalTrack};
        let (services, store, dir) = local_services("local");
        let music = dir.join("music");
        std::fs::create_dir_all(music.join("sub")).unwrap();
        std::fs::write(music.join("a.mp3"), b"x").unwrap();
        std::fs::write(music.join("sub").join("b.flac"), b"x").unwrap();
        services.import_folders(vec![music.clone()], false);
        wait_for("import", || store.local_tracks().map_or(0, |t| t.len()) == 2);
        wait_for("importing flag cleared", || services.busy.lock().unwrap().imports == 0);
        assert_eq!(store.local_folders().unwrap(), [music.to_string_lossy().into_owned()]);

        // The player's resolver finds the file and the track, and nothing else.
        let id = |p: &std::path::Path| {
            let id = local_id(p);
            LocalTrack { id, path: p.into(), title: String::new(), artist: None, album: None, duration_ms: 0 }
                .track_id()
        };
        let a = id(&music.join("a.mp3"));
        assert_eq!(services.resolver.local_file(a), Some(music.join("a.mp3")));
        assert_eq!(services.resolver.local_track(a).map(|t| t.title), Some("a".to_string()));
        assert_eq!(services.resolver.local_file(a ^ 1), None);

        // A file that went away stops resolving at once; a rescan drops its row and finds new files.
        std::fs::remove_file(music.join("a.mp3")).unwrap();
        assert_eq!(services.resolver.local_file(a), None);
        std::fs::write(music.join("c.ogg"), b"x").unwrap();
        services.rescan_local();
        wait_for("rescan", || {
            let mut titles: Vec<String> = store.local_tracks().unwrap().into_iter().map(|t| t.title).collect();
            titles.sort();
            titles == ["b", "c"]
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_taken_down_track_keeps_its_streamed_copy_as_a_download() {
        use std::io::Write;
        use swiftcloud_core::catalog::Availability;
        let (services, _store, dir) = local_services("takedown");
        let cache = &services.stream_cache;
        cache.store(4242, |f| f.write_all(b"streamed audio")).unwrap();
        cache.store(4243, |f| f.write_all(b"streamed audio")).unwrap();
        // A likes sync finds 4242 gone from SoundCloud; 4243 is still there.
        services.unavailable.record_likes(&[4242, 4243], &Availability { available: Vec::new(), missing: vec![4242] });
        let m = services.offline.as_ref().unwrap();
        assert!(m.is_ready(4242), "adopted");
        assert_eq!(
            m.status(4242).and_then(|s| s.message).as_deref(),
            Some("Kept from your listening cache after SoundCloud took it down")
        );
        assert!(m.is_protected(4242) || m.local_file(4242).is_some_and(|f| f.is_file()));
        assert!(!m.is_ready(4243), "only the taken-down one");
        assert!(cache.contains(4242), "the cache keeps its copy");
        // Settings > Clear Stream Cache empties it.
        services.clear_stream_cache();
        wait_for("clear", || cache.total_bytes() == 0);
        assert!(m.is_ready(4242), "the download is its own copy");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unavailable_notices_are_dismissed_for_good() {
        use swiftcloud_core::cache::UnavailableReason;
        let (services, store, dir) = local_services("unavailable");
        store.note_unavailable(7, &[5], "playlist:50", Some("Mix"), UnavailableReason::Removed).unwrap();
        store.note_unavailable(7, &[6], "playlist:51", Some("Road"), UnavailableReason::Blocked).unwrap();
        store.note_unavailable(7, &[8], "likes", None, UnavailableReason::Removed).unwrap();
        services.dismiss_unavailable(5, Some(50));
        wait_for("dismiss", || store.unavailable(7).len() == 2);
        assert!(store.unavailable(7).iter().all(|r| r.track_id != 5), "gone from the database");
        // Remove All on playlist notices only clears them (no network: nothing to unlike).
        services.remove_all_unavailable(vec![(6, Some(51))]);
        wait_for("clear", || store.unavailable(7).len() == 1);
        wait_for("busy flag cleared", || !services.busy.lock().unwrap().removing);
        assert_eq!(store.unavailable(7)[0].track_id, 8, "the liked one needs the official API");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// api-v2 as SoundCloud answers for a track it took down: 404 to everything. Records the
    /// paths it is asked for.
    fn gone_api() -> (String, Arc<Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let paths = Arc::new(Mutex::new(Vec::new()));
        let seen = paths.clone();
        std::thread::spawn(move || {
            for mut conn in listener.incoming().flatten() {
                let mut buf = [0; 2048];
                let n = conn.read(&mut buf).unwrap_or(0);
                let line = String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or_default().to_string();
                seen.lock().unwrap().push(line.split('?').next().unwrap_or_default().to_string());
                let _ = conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
            }
        });
        (base, paths)
    }

    /// `seconds` of a 440 Hz tone as a 48 kHz 16-bit mono WAV (the player sniffs the
    /// content, whatever the extension says).
    fn wav(seconds: u32) -> Vec<u8> {
        let frames = 48_000 * seconds;
        let mut out = Vec::new();
        out.extend(b"RIFF");
        out.extend((36 + frames * 2).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend([1, 0, 1, 0]); // PCM, mono
        out.extend(48_000u32.to_le_bytes());
        out.extend(96_000u32.to_le_bytes());
        out.extend([2, 0, 16, 0]);
        out.extend(b"data");
        out.extend((frames * 2).to_le_bytes());
        for i in 0..frames {
            let v = (f64::from(i) * 440.0 * std::f64::consts::TAU / 48_000.0).sin() * 8000.0;
            out.extend((v as i16).to_le_bytes());
        }
        out
    }

    /// The user's bug: a track SoundCloud took down played from the Mac app's download but
    /// failed here with "HTTP 404", because the player asked api-v2 for the track's page
    /// before it looked at the download. Through the app's own backend, on the services'
    /// resolver: a downloaded track whose page and streams answer 404 loads and plays from
    /// the file, and the next one joins it, with no request at all.
    #[test]
    fn a_taken_down_download_plays_from_disk_through_the_apps_player() {
        use crate::controller::{Backend, EngineBackend};
        use crate::playback::Effect;
        use swiftcloud_core::player::{Output, PlayerEvent};
        let (api, asked) = gone_api();
        let (services, _store, dir) = local_services_at("gone-plays", &api);
        let m = services.offline.as_ref().unwrap();
        for id in [777, 778] {
            let file = dir.join(format!("{id}.m4a"));
            std::fs::write(&file, wav(1)).unwrap();
            m.adopt(id, &file, "test").unwrap();
        }
        assert!(m.local_file(777).is_some_and(|f| f.ends_with("Files/777/audio.m4a")));

        let output = Output::Null { sample_rate: 48_000, realtime: false };
        let mut backend = EngineBackend::new(services.resolver.clone(), output).unwrap();
        backend.apply(&Effect::Load { id: 777, autoplay: true }, &mut Vec::new());
        backend.preload(Some(778));
        let mut seen = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while std::time::Instant::now() < deadline
            && !seen.iter().any(|e| matches!(e, PlayerEvent::Ended { track_id: 778 }))
        {
            backend.poll(&mut seen);
            assert!(!seen.iter().any(|e| matches!(e, PlayerEvent::Error { .. })), "{seen:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        // Whether 778 gets its own Ready depends on a race the one-second 777 leaves to the
        // preload: win it and the switch is gapless (no reload), lose it and 778 loads again.
        // The milestones are the same either way.
        let names: Vec<String> = seen
            .iter()
            .filter_map(|e| match e {
                PlayerEvent::Ready { track_id: 777, .. } => Some("ready 777".into()),
                PlayerEvent::TrackChanged { track_id: 778, .. } => Some("now 778".into()),
                PlayerEvent::Ended { track_id: 778 } => Some("ended 778".into()),
                _ => None,
            })
            .collect();
        assert_eq!(names, ["ready 777", "now 778", "ended 778"], "{seen:?}");
        let about = |id: i64| asked.lock().unwrap().iter().filter(|p| p.contains(&format!("/{id}"))).count();
        assert_eq!((about(777), about(778)), (0, 0), "played without asking SoundCloud: {:?}", asked.lock().unwrap());

        // Neither downloaded nor streamable: one look at its page, then the usual error
        // (the queue skips it).
        backend.apply(&Effect::Load { id: 4242, autoplay: true }, &mut Vec::new());
        let mut failed = None;
        while failed.is_none() && std::time::Instant::now() < deadline {
            let mut events = Vec::new();
            backend.poll(&mut events);
            failed = events.into_iter().find_map(|e| match e {
                PlayerEvent::Error { track_id, message } => Some((track_id, message)),
                _ => None,
            });
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(failed, Some((Some(4242), "SoundCloud no longer has this track".to_string())));
        assert_eq!(about(4242), 1, "one look at its page");
        let _ = std::fs::remove_dir_all(&dir);
    }

    type Asked = Arc<Mutex<Vec<(String, String)>>>;

    /// api-v2 that answers `/me` by token ("first" is account 1, "second" account 2) and 404
    /// to the rest. Records each path with the Authorization it carried.
    fn account_api() -> (String, Asked) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        std::thread::spawn(move || {
            for mut conn in listener.incoming().flatten() {
                let (mut path, mut auth) = (String::new(), String::new());
                for (i, line) in BufReader::new(&conn).lines().map_while(Result::ok).enumerate() {
                    if line.is_empty() {
                        break;
                    } else if i == 0 {
                        path = line.split([' ', '?']).nth(1).unwrap_or_default().to_string();
                    } else if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("authorization") {
                            auth = value.trim().to_string();
                        }
                    }
                }
                let me = match (path.as_str(), auth.as_str()) {
                    ("/me", "Bearer first") => Some(1),
                    ("/me", "Bearer second") => Some(2),
                    _ => None,
                };
                seen.lock().unwrap().push((path, auth));
                let (status, body) = match me {
                    Some(id) => ("200 OK", format!(r#"{{"id":{id},"username":"u{id}","permalink":"u{id}"}}"#)),
                    None => ("404 Not Found", "{}".to_string()),
                };
                let length = body.len();
                let _ =
                    write!(conn, "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}");
            }
        });
        (base, asked)
    }

    /// A window opened signed out: the engine it plays with (through the app's own lazy
    /// backend, kept for the whole run) asks for each track with the session of that moment,
    /// across a sign-in, a sign-out and a sign-in to another account.
    #[test]
    fn a_session_that_arrives_after_launch_reaches_the_player() {
        use crate::controller::{Backend, EngineBackend};
        use crate::playback::Effect;
        use swiftcloud_core::player::Output;
        let (api, asked) = account_api();
        let (services, _store, dir) = local_services_at("late-session", &api);
        assert!(!services.has_token());
        assert!(Arc::ptr_eq(&services.client, services.resolver.client()));
        let resolver = services.resolver.clone();
        let mut backend = crate::engine::LazyEngine::new(move || {
            let output = Output::Null { sample_rate: 48_000, realtime: true };
            EngineBackend::new(resolver.clone(), output).map(|b| Box::new(b) as Box<dyn Backend>)
        });
        let mut auth_of = |id: i64| {
            backend.apply(&Effect::Load { id, autoplay: true }, &mut Vec::new());
            let find = || asked.lock().unwrap().iter().find(|(p, _)| *p == format!("/tracks/{id}")).cloned();
            wait_for("the track's request", || find().is_some());
            find().unwrap().1
        };
        let sign_in = |token: &str| {
            swiftcloud_core::session::sign_in(&services.client, &*services.store, token).unwrap();
        };
        assert_eq!(auth_of(101), "", "signed out: a public request");
        sign_in("first");
        assert_eq!(auth_of(102), "Bearer first");
        services.sign_out_now();
        assert_eq!(auth_of(103), "");
        sign_in("second");
        assert_eq!(auth_of(104), "Bearer second");
        sign_in("first");
        assert_eq!(auth_of(105), "Bearer first", "switched without a sign-out");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The real sign-in against the real browsers and this machine's app database — what
    /// "Continue with Brave" runs when the user clicks it, the sheet reading the result.
    /// The session and the cached likes are cleared first (a scratch copy of the database
    /// is used, so the app itself stays free to run), which makes the run prove the whole
    /// path: the browser's own read of the session its real profile holds, the full
    /// session installed from it, and then the personal pages read through it — Home's
    /// rows and Feed's first page — which is what the session is for. The browser closes
    /// for the read and comes back.
    /// `cargo test -p swiftcloud the_real_browser_import_lands -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn the_real_browser_import_lands() {
        let path = std::env::var_os("APPDATA")
            .map(|d| std::path::PathBuf::from(d).join("SwiftCloud").join("db.sqlite"))
            .expect("this probe is for the windows app database");
        let db = Arc::new(crate::db::Database::open(Some(&path), true).unwrap());
        {
            let store = db.store();
            let _ = store.delete_value(swiftcloud_core::session::TOKEN_KEY);
            let _ = store.delete_value(swiftcloud_core::session::ME_KEY);
            let _ = store.delete_value(swiftcloud_core::session::LAST_ACCOUNT_KEY);
            let _ = store.set_like_order(&[]);
        }
        let config = ServiceConfig {
            token: None,
            api_base: None,
            downloads: None,
            prefs: crate::prefs::Prefs::new(None, false),
        };
        let services = Services::new(config, db.clone()).unwrap();
        let kind = match std::env::var("SWIFTCLOUD_PROBE_BROWSER").as_deref() {
            Ok("chrome") => swiftcloud_core::browser::BrowserKind::Chrome,
            Ok("edge") => swiftcloud_core::browser::BrowserKind::Edge,
            _ => swiftcloud_core::browser::BrowserKind::Brave,
        };
        services.import_browser(kind);
        let store = db.store();
        // The browser read closes the browser, starts it on the real profile, reads the
        // jar and makes the authorize trip; bot protection may hold a hop. The landing is
        // the session's token — the connection alone is not a landing here.
        let mut token = None;
        for _ in 0..1920 {
            token = store.value(swiftcloud_core::session::TOKEN_KEY).ok().flatten();
            if token.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let state = services.account_state();
        if token.is_none() {
            let sheet = services.signin.lock().unwrap();
            panic!(
                "no session after 8 minutes: signed_in={} official={} error={:?} official_error={:?} note={:?}",
                state.signed_in, state.official_connected, sheet.error, sheet.official_error, sheet.official_note
            );
        }
        println!(
            "landed: signed_in={} official={} name={} session_token=true",
            state.signed_in, state.official_connected, state.official_name
        );

        // The personal pages, read through the session just installed — what the window
        // would show for Home and Feed.
        outbox().0.lock().unwrap().events.clear();
        services.home();
        services.feed(None);
        let (mut home, mut feed) = (None, None);
        for _ in 0..240 {
            for e in std::mem::take(&mut outbox().0.lock().unwrap().events) {
                match e {
                    ServiceEvent::Home(r) => home = Some(r.map(|h| (h.selections.len(), h.trending.len()))),
                    ServiceEvent::Feed { result, .. } => feed = Some(result.map(|p| p.entries.len())),
                    _ => {}
                }
            }
            if home.is_some() && feed.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        match &home {
            Some(Ok((rows, trending))) => println!("Home: {} rows, {} trending tracks", rows, trending),
            Some(Err(e)) => println!("Home: FAILED — {e}"),
            None => println!("Home: no answer in two minutes"),
        }
        match &feed {
            Some(Ok(n)) => println!("Feed: {} entries on the first page", n),
            Some(Err(e)) => println!("Feed: FAILED — {e}"),
            None => println!("Feed: no answer in two minutes"),
        }

        // The library is really there: the liked ids, and who the first is.
        let mut likes = Vec::new();
        for _ in 0..480 {
            likes = swiftcloud_core::sync_store::SyncStore::like_order(&*store);
            if !likes.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        println!("the library: {} liked ids", likes.len());
        if let Some(first) =
            swiftcloud_core::sync_store::SyncStore::tracks(&*store, &likes.iter().take(3).cloned().collect::<Vec<_>>())
                .first()
        {
            println!("first likes: “{}”", first.track.title);
        }
        assert!(matches!(home, Some(Ok((rows, _))) if rows > 0), "Home's rows didn't load through the session");
        assert!(matches!(feed, Some(Ok(n)) if n > 0), "Feed didn't load through the session");
    }
}
