//! Downloads: CoreKit `Offline/Offline.swift` (`OfflineManager`) on threads instead
//! of the main actor.
//!
//! Tracks queue up, at most `max_concurrent` download at once, starts are paced
//! (`inter_track_delay`) so a 500-track playlist doesn't trip SoundCloud's rate
//! limiter, and errors worth waiting out (rate limits, bot protection, connection
//! problems, 5xx) put the track back at the front of the queue after a growing
//! cooldown instead of failing it. Progress is reported at most every
//! `progress_interval` per track and written to the store at most once a second.
//!
//! State is the Mac app's: rows in an [`OfflineStore`] (the `offline_tracks` table),
//! files in the downloads folder (`download_folders`), so a database and folder can
//! move between the apps. Restarting resumes interrupted downloads (from their
//! checkpoint, see `offline_fetch`), and the startup check marks finished downloads
//! whose files are gone as failed — unless most of them are gone at once, which
//! means a wrong folder rather than lost files, and nothing is marked (AGENTS.md: a
//! test instance pointed at a scratch folder must not flag the user's downloads).
//!
//! Protected ids (tracks SoundCloud took down: the download is the only copy left)
//! are never deleted by bulk actions; [`OfflineManager::remove`] needs `force` for
//! them, which a UI passes only after the user confirms. No code path deletes a
//! finished file to replace it: new bytes land in a partial file first.
//!
//! Encrypted (DRM) streams are not downloaded: such tracks fail at once with
//! premium-delivery tracks standardize in-process (`clearaudio`); without the signing
//! profile they fail at once with [`DRM_MESSAGE`], no request made.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::download_folders::{self, Entry, Folder, AUDIO_NAMES, FILES};
use crate::error::{Error, Result};
use crate::model::Track;
use crate::offline_fetch::{self as fetch, Job};
pub use crate::offline_fetch::{extension, not_downloadable, pick_for_download, Container, DRM_MESSAGE};
pub use crate::offline_store::{MemoryOfflineStore, OfflineRecord, OfflineState, OfflineStore};
use crate::stream::StreamResolver;
use crate::sync_store::now_secs as now_unix;

#[derive(Clone, Debug, PartialEq)]
pub struct OfflineStatus {
    pub track_id: i64,
    pub state: OfflineState,
    pub progress: f64,
    pub bytes_on_disk: i64,
    pub message: Option<String>,
}

#[derive(Clone, Debug)]
pub enum OfflineEvent {
    /// A download's status changed (state changes at once, progress throttled).
    Status(OfflineStatus),
    /// A download was deleted (or cancelled).
    Removed { track_id: i64 },
    /// A download finished: its file, size, the bytes an earlier attempt had
    /// already left (0: done in one go) and how often its links were re-signed.
    Downloaded { track_id: i64, file: PathBuf, bytes: u64, resumed_from: u64, resigned: u32 },
    /// Most finished downloads weren't found at startup: probably the wrong folder
    /// (or drive), so nothing was marked missing.
    FolderLooksWrong { missing: usize, of: usize },
    /// The Liked Tracks / Playlists folders were rebuilt.
    FoldersRebuilt,
    /// 0…1 while the downloads folder moves.
    Relocating(f64),
}

/// Track details for an id (restored downloads, folder names). The host should
/// answer from its cache; the default asks api-v2.
pub type TrackLookup = Arc<dyn Fn(i64) -> Option<Track> + Send + Sync>;
/// Saves a queued track's details (CoreKit's `cache.upsertTracks([track])` in
/// `download`), so a restored download, its folder name and the Downloads page still
/// know it when SoundCloud no longer does.
pub type TrackSaver = Arc<dyn Fn(&Track) + Send + Sync>;
/// Ids of tracks taken down from SoundCloud (their download is the only copy).
pub type ProtectedIds = Arc<dyn Fn() -> HashSet<i64> + Send + Sync>;
/// Browsable folders, in order: `("Liked Tracks", ids)`, `("Playlists/<name>", ids)`.
pub type FolderSources = Arc<dyn Fn() -> Vec<(String, Vec<i64>)> + Send + Sync>;
pub type EventHandler = Arc<dyn Fn(OfflineEvent) + Send + Sync>;

/// The host's side, wired at construction so downloads restored at startup already
/// see them (each can be replaced later with its setter). Unset: track details come
/// from api-v2 and aren't saved, nothing is protected, no browsable folders. The app
/// cache provides all of them (`CacheStore::offline_hooks`).
#[derive(Clone, Default)]
pub struct OfflineHooks {
    pub track_lookup: Option<TrackLookup>,
    pub save_track: Option<TrackSaver>,
    pub protected_ids: Option<ProtectedIds>,
    pub folder_sources: Option<FolderSources>,
}

#[derive(Clone, Debug)]
pub struct OfflineConfig {
    pub max_concurrent: usize,
    /// Space between track starts.
    pub inter_track_delay: Duration,
    /// First cooldown after a retryable error; doubles with each one in a row.
    pub retry_base: Duration,
    /// Retries of one track before it fails.
    pub max_retries: u32,
    pub progress_interval: Duration,
    /// Least time between progress writes to the store, per track.
    pub store_interval: Duration,
    /// Delay before the browsable folders are rebuilt after a change.
    pub folder_debounce: Duration,
    pub container: Container,
    /// Run the startup file check (off for a scratch folder against a real store).
    pub verify_files: bool,
}

impl Default for OfflineConfig {
    fn default() -> Self {
        Self {
            max_concurrent: 3,
            inter_track_delay: Duration::from_millis(800),
            retry_base: Duration::from_secs(3),
            max_retries: 8,
            progress_interval: Duration::from_millis(250),
            store_interval: Duration::from_secs(1),
            folder_debounce: Duration::from_secs(3),
            container: Container::Fragmented,
            verify_files: true,
        }
    }
}

/// Errors worth waiting out, with the reason shown and the longest cooldown (None:
/// the track itself can't be downloaded). `OfflineManager.retryPause`.
pub fn retry_pause(e: &Error) -> Option<(&'static str, Duration)> {
    let s = Duration::from_secs;
    match e {
        Error::RateLimited { .. } | Error::Http { status: 429, .. } => Some(("Rate limited", s(45))),
        // SoundCloud's bot protection blocks bursts for a while; wait it out, slower.
        Error::BlockedByBotProtection => Some(("SoundCloud is pausing downloads", s(300))),
        Error::Transport(_) => Some(("Connection problem", s(60))),
        Error::Http { status, .. } if *status >= 500 || *status == 408 => Some(("SoundCloud had a hiccup", s(60))),
        Error::MediaHttp(status) if *status >= 500 || *status == 408 => Some(("SoundCloud had a hiccup", s(60))),
        // A link refused right after re-signing: sign again from scratch later.
        Error::Expired => Some(("Stream link expired", s(60))),
        _ => None,
    }
}

struct Task {
    token: u64,
    cancel: Arc<AtomicBool>,
    /// Pause/remove/shutdown asked it to stop; it's finishing its current request.
    stopping: bool,
    /// Delete the track's folder once the worker has stopped (a remove).
    remove_on_stop: bool,
    handle: Option<JoinHandle<()>>,
}

struct State {
    root: PathBuf,
    statuses: HashMap<i64, OfflineStatus>,
    ready: HashSet<i64>,
    tracks: HashMap<i64, Track>,
    pending: VecDeque<i64>,
    tasks: HashMap<i64, Task>,
    next_token: u64,
    retry_counts: HashMap<i64, u32>,
    rate_streak: u32,
    cooldown_until: Option<Instant>,
    last_start: Option<Instant>,
    rate_log: HashMap<i64, VecDeque<(Instant, f64)>>,
    last_store_write: HashMap<i64, Instant>,
    online: bool,
    relocating: bool,
    folder_looks_wrong: bool,
    folders_due: Option<Instant>,
    shutdown: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    store: Arc<dyn OfflineStore>,
    resolver: Arc<StreamResolver>,
    config: OfflineConfig,
    lookup: Mutex<TrackLookup>,
    save_track: Mutex<Option<TrackSaver>>,
    protected: Mutex<ProtectedIds>,
    folder_sources: Mutex<FolderSources>,
    /// Events, queued under the state lock (so in the order things happened) and
    /// delivered by their own thread: a handler never runs on a worker and may call
    /// back into the manager.
    outbox: Sender<Outgoing>,
    handler: Arc<Mutex<Option<EventHandler>>>,
    /// One folder rebuild (or move) at a time: they share `.<name>.building` folders.
    folders: Mutex<()>,
}

enum Outgoing {
    Event(OfflineEvent),
    /// A handler was installed: deliver what waited for one.
    Flush,
}

/// Delivers events in order; holds them back until a handler is set (the startup
/// check reports before the host can install one).
fn deliver(rx: Receiver<Outgoing>, handler: Arc<Mutex<Option<EventHandler>>>) {
    let mut backlog: Vec<OfflineEvent> = Vec::new();
    for msg in rx {
        if let Outgoing::Event(e) = msg {
            if backlog.len() < 10_000 {
                backlog.push(e);
            }
        }
        let current = handler.lock().unwrap().clone();
        if let Some(h) = current {
            backlog.drain(..).for_each(|e| h(e));
        }
    }
}

/// How long [`OfflineManager::shutdown`] waits for running downloads to stop.
pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);

/// The download manager. Dropping it stops the workers (their rows stay
/// `downloading` and resume on the next start).
pub struct OfflineManager {
    shared: Arc<Shared>,
    coordinator: Option<JoinHandle<()>>,
}

impl OfflineManager {
    /// Opens the downloads folder `root` and restores the index from `store`. The
    /// folder is created only when its parent exists: on an unplugged drive nothing
    /// is made on the startup disk instead (downloads wait for it).
    pub fn new(
        root: PathBuf,
        store: Arc<dyn OfflineStore>,
        resolver: Arc<StreamResolver>,
        config: OfflineConfig,
        hooks: OfflineHooks,
    ) -> Self {
        if root.exists() || root.parent().is_some_and(Path::exists) {
            let _ = std::fs::create_dir_all(&root);
            download_folders::migrate_legacy_layout(&root);
        }
        let (outbox, inbox) = channel();
        let handler: Arc<Mutex<Option<EventHandler>>> = Arc::default();
        {
            let handler = handler.clone();
            std::thread::Builder::new()
                .name("swiftcloud-offline-events".into())
                .spawn(move || deliver(inbox, handler))
                .expect("spawn offline events");
        }
        let client = resolver.client().clone();
        let lookup: TrackLookup = hooks.track_lookup.unwrap_or_else(|| Arc::new(move |id| client.track(id).ok()));
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                root,
                statuses: HashMap::new(),
                ready: HashSet::new(),
                tracks: HashMap::new(),
                pending: VecDeque::new(),
                tasks: HashMap::new(),
                next_token: 1,
                retry_counts: HashMap::new(),
                rate_streak: 0,
                cooldown_until: None,
                last_start: None,
                rate_log: HashMap::new(),
                last_store_write: HashMap::new(),
                online: true,
                relocating: false,
                folder_looks_wrong: false,
                folders_due: None,
                shutdown: false,
            }),
            wake: Condvar::new(),
            store,
            resolver,
            config,
            lookup: Mutex::new(lookup),
            save_track: Mutex::new(hooks.save_track),
            protected: Mutex::new(hooks.protected_ids.unwrap_or_else(|| Arc::new(HashSet::new))),
            folder_sources: Mutex::new(hooks.folder_sources.unwrap_or_else(|| Arc::new(Vec::new))),
            outbox,
            handler: handler.clone(),
            folders: Mutex::new(()),
        });
        let mut events = Vec::new();
        shared.restore(&mut events);
        shared.emit(events);
        let coordinator = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("swiftcloud-offline".into())
                .spawn(move || shared.coordinate())
                .expect("spawn offline coordinator")
        };
        Self { shared, coordinator: Some(coordinator) }
    }

    pub fn set_event_handler(&self, handler: impl Fn(OfflineEvent) + Send + Sync + 'static) {
        *self.shared.handler.lock().unwrap() = Some(Arc::new(handler));
        let _ = self.shared.outbox.send(Outgoing::Flush);
    }

    pub fn set_track_lookup(&self, lookup: TrackLookup) {
        *self.shared.lookup.lock().unwrap() = lookup;
    }

    pub fn set_track_saver(&self, saver: Option<TrackSaver>) {
        *self.shared.save_track.lock().unwrap() = saver;
    }

    pub fn set_protected_ids(&self, ids: ProtectedIds) {
        *self.shared.protected.lock().unwrap() = ids;
    }

    pub fn set_folder_sources(&self, sources: FolderSources) {
        *self.shared.folder_sources.lock().unwrap() = sources;
    }

    /// Makes `resolver` (normally the player's) play finished downloads from disk.
    pub fn attach(&self, resolver: &StreamResolver) {
        let weak: Weak<Shared> = Arc::downgrade(&self.shared);
        resolver.set_local_lookup(Some(Arc::new(move |id| weak.upgrade().and_then(|s| s.local_file(id)))));
    }

    // MARK: Queue

    /// Queues `track`. A paused download resumes, a failed one starts over, a queued,
    /// running or finished one is left alone.
    pub fn download(&self, track: &Track) {
        self.shared.with(|s, ev| s.download(&self.shared, track, ev));
    }

    pub fn download_all(&self, tracks: &[Track]) {
        self.shared.with(|s, ev| tracks.iter().for_each(|t| s.download(&self.shared, t, ev)));
    }

    /// Retries failed downloads that can succeed (no downloadable stream: stay failed).
    pub fn retry_failed(&self) {
        let failed: Vec<i64> = self.shared.with(|s, _| {
            s.statuses.values().filter(|st| st.state == OfflineState::Failed).map(|st| st.track_id).collect()
        });
        let lookup = self.shared.lookup.lock().unwrap().clone();
        for id in failed {
            let known = self.shared.with(|s, _| s.tracks.get(&id).cloned());
            let Some(track) = known.or_else(|| lookup(id)) else { continue };
            let enhanced =
                track.transcodings.iter().any(|t| crate::model_util::is_enhanced_delivery(t.encryption.as_deref()));
            if pick_for_download(&track.transcodings).is_none() && !enhanced {
                continue;
            }
            self.shared.with(|s, ev| {
                s.retry_counts.remove(&id);
                s.download(&self.shared, &track, ev);
            });
        }
    }

    /// Stops a queued or running download, keeping its row and partial file.
    pub fn pause(&self, track_id: i64) {
        self.shared.with(|s, ev| s.pause(&self.shared, track_id, ev));
    }

    pub fn pause_all(&self) {
        self.shared.with(|s, ev| {
            let ids: Vec<i64> = s.statuses.values().filter(|st| st.state.is_active()).map(|st| st.track_id).collect();
            ids.into_iter().for_each(|id| s.pause(&self.shared, id, ev));
        });
    }

    pub fn resume(&self, track_id: i64) {
        self.shared.with(|s, ev| s.resume(&self.shared, track_id, ev));
    }

    pub fn resume_all(&self) {
        self.shared.with(|s, ev| {
            let ids: Vec<i64> =
                s.statuses.values().filter(|st| st.state == OfflineState::Paused).map(|st| st.track_id).collect();
            ids.into_iter().for_each(|id| s.resume(&self.shared, id, ev));
        });
    }

    /// Deletes a download. A protected one (taken down from SoundCloud) needs
    /// `force`. Returns false when refused.
    pub fn remove(&self, track_id: i64, force: bool) -> bool {
        let protected = self.protected_ids();
        self.shared.with(|s, ev| {
            if !force && s.ready.contains(&track_id) && protected.contains(&track_id) {
                return false;
            }
            s.remove(&self.shared, track_id, ev);
            true
        })
    }

    /// Cancels every queued, running or paused download; finished ones stay.
    pub fn cancel_all(&self) {
        self.shared.with(|s, ev| {
            let ids: Vec<i64> = s
                .statuses
                .values()
                .filter(|st| !matches!(st.state, OfflineState::Ready | OfflineState::Failed))
                .map(|st| st.track_id)
                .collect();
            ids.into_iter().for_each(|id| s.remove(&self.shared, id, ev));
        });
    }

    /// The Downloads page's "Clear All" on failed items (`for s in failed { offline.remove }`):
    /// drops the failed rows and their leftovers. A failed item has no finished file, but an id
    /// SoundCloud took down (`protected_ids`) is left alone anyway: code paths never delete those.
    /// Returns how many were removed.
    pub fn clear_failed(&self) -> usize {
        let protected = self.protected_ids();
        self.shared.with(|s, ev| {
            let ids: Vec<i64> = s
                .statuses
                .values()
                .filter(|st| st.state == OfflineState::Failed && !protected.contains(&st.track_id))
                .map(|st| st.track_id)
                .collect();
            let n = ids.len();
            ids.into_iter().for_each(|id| s.remove(&self.shared, id, ev));
            n
        })
    }

    /// Removes every download except protected ones. Returns how many were kept.
    pub fn evict_all(&self) -> usize {
        let protected = self.protected_ids();
        self.shared.with(|s, ev| {
            let keep: HashSet<i64> = protected.intersection(&s.ready).copied().collect();
            let ids: Vec<i64> = s.statuses.keys().filter(|id| !keep.contains(id)).copied().collect();
            ids.into_iter().for_each(|id| s.remove(&self.shared, id, ev));
            keep.len()
        })
    }

    /// Keeps a file the player already has (e.g. a stream-cache copy of a track that
    /// was then taken down) as a finished download.
    pub fn adopt(&self, track_id: i64, file: &Path, note: &str) -> Result<()> {
        let dir = self
            .shared
            .with(|s, _| (!s.ready.contains(&track_id) && s.root_available()).then(|| s.track_dir(track_id)));
        let Some(dir) = dir else {
            return Err(Error::Unsupported("already downloaded, or no downloads folder".into()));
        };
        let ext = file.extension().and_then(|e| e.to_str()).filter(|e| !e.is_empty()).unwrap_or("m4a");
        std::fs::create_dir_all(&dir).map_err(|e| Error::Audio(e.to_string()))?;
        let dest = dir.join(format!("audio.{ext}"));
        std::fs::copy(file, &dest).map_err(|e| Error::Audio(e.to_string()))?;
        let bytes = std::fs::metadata(&dest).map(|m| m.len() as i64).unwrap_or(0);
        self.shared.with(|s, ev| {
            self.shared.store.insert(&OfflineRecord {
                track_id,
                bytes,
                state: OfflineState::Ready,
                progress: 1.0,
                added_at: now_unix(),
                message: Some(note.to_string()),
            });
            let status = OfflineStatus {
                track_id,
                state: OfflineState::Ready,
                progress: 1.0,
                bytes_on_disk: bytes,
                message: Some(note.to_string()),
            };
            s.statuses.insert(track_id, status.clone());
            s.ready.insert(track_id);
            s.schedule_folders(&self.shared.config);
            ev.push(OfflineEvent::Status(status));
        });
        Ok(())
    }

    // MARK: Environment

    /// Downloads wait while offline and pick up again when the connection returns.
    pub fn set_online(&self, online: bool) {
        self.shared.with(|s, _| s.online = online);
    }

    /// Moves every download to `new_root` (downloads pause meanwhile). Blocks until
    /// done; the host remembers [`root`](Self::root) afterwards.
    pub fn relocate(&self, new_root: &Path) -> Result<()> {
        let old = self.root();
        if old == new_root {
            return Ok(());
        }
        if new_root.starts_with(old.join(FILES)) {
            return Err(Error::Unsupported("Pick a folder outside the current downloads' Files folder.".into()));
        }
        let was_running: Vec<i64> = self.shared.with(|s, ev| {
            let ids: Vec<i64> = s.statuses.values().filter(|st| st.state.is_active()).map(|st| st.track_id).collect();
            ids.iter().for_each(|&id| s.pause(&self.shared, id, ev));
            s.relocating = true;
            ids
        });
        // Workers still finishing a request write into the old folder: let them stop.
        {
            let mut s = self.shared.state.lock().unwrap();
            while !s.tasks.is_empty() {
                s = self.shared.wake.wait_timeout(s, Duration::from_millis(50)).unwrap().0;
            }
        }
        let shared = self.shared.clone();
        let result = {
            let _folders = self.shared.folders.lock().unwrap();
            download_folders::relocate(&old, new_root, &|p| shared.emit(vec![OfflineEvent::Relocating(p)]))
        };
        self.shared.with(|s, ev| {
            s.relocating = false;
            if result.is_ok() {
                s.root = new_root.to_path_buf();
                s.folders_due = Some(Instant::now());
            }
            was_running.iter().for_each(|&id| s.resume(&self.shared, id, ev));
        });
        result.map_err(|e| Error::Audio(format!("moving downloads: {e}")))
    }

    /// Rebuilds the Liked Tracks / Playlists folders soon (debounced).
    pub fn schedule_folder_rebuild(&self) {
        self.shared.with(|s, _| s.schedule_folders(&self.shared.config));
    }

    /// Rebuilds the browsable folders now, on the calling thread.
    pub fn rebuild_folders_now(&self) {
        self.shared.rebuild_folders();
    }

    // MARK: Queries

    pub fn root(&self) -> PathBuf {
        self.shared.with(|s, _| s.root.clone())
    }

    /// The downloads folder exists (an external drive may be unplugged).
    pub fn is_root_available(&self) -> bool {
        self.shared.with(|s, _| s.root_available())
    }

    pub fn folder_looks_wrong(&self) -> bool {
        self.shared.with(|s, _| s.folder_looks_wrong)
    }

    pub fn status(&self, track_id: i64) -> Option<OfflineStatus> {
        self.shared.with(|s, _| s.statuses.get(&track_id).cloned())
    }

    pub fn statuses(&self) -> Vec<OfflineStatus> {
        self.shared.with(|s, _| {
            let mut v: Vec<OfflineStatus> = s.statuses.values().cloned().collect();
            v.sort_by_key(|st| st.track_id);
            v
        })
    }

    /// Queued, downloading and paused downloads, newest (highest id) first.
    pub fn active_statuses(&self) -> Vec<OfflineStatus> {
        let mut v: Vec<OfflineStatus> = self.statuses().into_iter().filter(|s| s.state.is_unfinished()).collect();
        v.sort_by_key(|s| std::cmp::Reverse(s.track_id));
        v
    }

    pub fn is_ready(&self, track_id: i64) -> bool {
        self.shared.with(|s, _| s.ready.contains(&track_id))
    }

    pub fn ready_ids(&self) -> HashSet<i64> {
        self.shared.with(|s, _| s.ready.clone())
    }

    /// Ids of every finished download, newest first.
    pub fn ready_track_ids(&self) -> Vec<i64> {
        let mut rows: Vec<OfflineRecord> =
            self.shared.store.all().into_iter().filter(|r| r.state == OfflineState::Ready).collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.added_at));
        rows.into_iter().map(|r| r.track_id).collect()
    }

    pub fn total_bytes(&self) -> i64 {
        self.shared.with(|s, _| s.statuses.values().map(|st| st.bytes_on_disk).sum())
    }

    /// Taken down from SoundCloud and downloaded: the only copy left.
    pub fn is_protected(&self, track_id: i64) -> bool {
        self.is_ready(track_id) && self.protected_ids().contains(&track_id)
    }

    /// The finished download's audio file.
    pub fn local_file(&self, track_id: i64) -> Option<PathBuf> {
        self.shared.local_file(track_id)
    }

    /// Estimated seconds left for a running download, from recent progress.
    pub fn eta(&self, track_id: i64) -> Option<f64> {
        self.shared.with(|s, _| {
            if s.statuses.get(&track_id)?.state != OfflineState::Downloading {
                return None;
            }
            let now = Instant::now();
            let log: Vec<&(Instant, f64)> = s
                .rate_log
                .get(&track_id)?
                .iter()
                .filter(|(t, _)| now.duration_since(*t).as_secs_f64() < 10.0)
                .collect();
            let (first, last) = (log.first()?, log.last()?);
            let dt = last.0.duration_since(first.0).as_secs_f64();
            if log.len() < 2 || dt <= 0.4 {
                return None;
            }
            let rate = (last.1 - first.1) / dt;
            (rate > 0.000_05).then_some((1.0 - last.1) / rate)
        })
    }

    fn protected_ids(&self) -> HashSet<i64> {
        let f = self.shared.protected.lock().unwrap().clone();
        f()
    }

    /// Stops the workers (rows keep their state for the next start). Waits up to
    /// [`SHUTDOWN_WAIT`] for them to finish their current request; one stuck on the
    /// network is left behind (it changes nothing once it returns).
    pub fn shutdown(&mut self) {
        let handles: Vec<JoinHandle<()>> = self.shared.with(|s, _| {
            s.shutdown = true;
            s.tasks
                .values_mut()
                .filter_map(|t| {
                    t.cancel.store(true, Ordering::Relaxed);
                    t.handle.take()
                })
                .collect()
        });
        let deadline = Instant::now() + SHUTDOWN_WAIT;
        for h in handles {
            while !h.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
        if let Some(c) = self.coordinator.take() {
            self.shared.wake.notify_all();
            let _ = c.join();
        }
    }
}

impl Drop for OfflineManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl OfflineState {
    /// Queued or downloading.
    fn is_active(self) -> bool {
        matches!(self, OfflineState::Queued | OfflineState::Downloading)
    }
}

impl Shared {
    /// Runs `f` under the lock, queues its events (still locked: in order) and wakes
    /// the coordinator.
    fn with<R>(self: &Arc<Self>, f: impl FnOnce(&mut State, &mut Vec<OfflineEvent>) -> R) -> R {
        let mut events = Vec::new();
        let r = {
            let mut s = self.state.lock().unwrap();
            let r = f(&mut s, &mut events);
            self.emit(events);
            r
        };
        self.wake.notify_all();
        r
    }

    fn emit(&self, events: Vec<OfflineEvent>) {
        for e in events {
            let _ = self.outbox.send(Outgoing::Event(e));
        }
    }

    fn local_file(&self, track_id: i64) -> Option<PathBuf> {
        let dir = {
            let s = self.state.lock().unwrap();
            if !s.ready.contains(&track_id) {
                return None;
            }
            s.track_dir(track_id)
        };
        download_folders::audio_file(&dir)
    }

    fn restore(self: &Arc<Self>, events: &mut Vec<OfflineEvent>) {
        let mut s = self.state.lock().unwrap();
        for r in self.store.all() {
            let id = r.track_id;
            let status = |state, progress, bytes, message| OfflineStatus {
                track_id: id,
                state,
                progress,
                bytes_on_disk: bytes,
                message,
            };
            match r.state {
                OfflineState::Ready => {
                    s.statuses.insert(id, status(OfflineState::Ready, 1.0, r.bytes, r.message.clone()));
                    s.ready.insert(id);
                }
                OfflineState::Queued | OfflineState::Downloading => {
                    // Interrupted: requeue (the checkpoint makes it continue).
                    s.statuses.insert(id, status(OfflineState::Queued, r.progress, 0, None));
                    s.pending.push_back(id);
                }
                OfflineState::Failed => {
                    s.statuses.insert(id, status(OfflineState::Failed, r.progress, 0, r.message.clone()));
                }
                // Paused downloads keep their row (and progress) until resumed.
                OfflineState::Paused => {
                    s.statuses.insert(id, status(OfflineState::Paused, r.progress, 0, None));
                }
            }
        }
        if self.config.verify_files {
            let ids: Vec<i64> = s.ready.iter().copied().collect();
            self.verify_files(&mut s, &ids, events);
        }
    }

    /// Finished downloads whose files are gone become failed (so they can be fetched
    /// again). Rows are never deleted, and nothing happens while the folder itself is
    /// missing (an unplugged drive) or when most files are missing at once (a wrong
    /// folder). Folders holding the Mac app's old packaged copies (`main.m3u8`, DRM)
    /// are left alone: this engine can't refresh them.
    fn verify_files(&self, s: &mut MutexGuard<State>, ids: &[i64], events: &mut Vec<OfflineEvent>) {
        let files = s.root.join(FILES);
        if !files.is_dir() || ids.is_empty() {
            return;
        }
        let missing: Vec<i64> = ids
            .iter()
            .copied()
            .filter(|id| {
                let dir = files.join(id.to_string());
                !AUDIO_NAMES.iter().any(|n| dir.join(n).is_file()) && !dir.join("main.m3u8").is_file()
            })
            .collect();
        // The Mac app's rule (more than 20, over half) plus: none at all found
        // among several, e.g. a fresh scratch folder against the user's index.
        let wrong =
            (missing.len() > 20 && missing.len() * 2 > ids.len()) || (missing.len() == ids.len() && ids.len() > 1);
        if wrong {
            s.folder_looks_wrong = true;
            events.push(OfflineEvent::FolderLooksWrong { missing: missing.len(), of: ids.len() });
            return;
        }
        for id in missing {
            s.set_state(self, id, OfflineState::Failed, 0.0, 0, Some("Missing from the downloads folder"), events);
        }
    }

    /// The coordinator: starts queued downloads when allowed, rebuilds folders when
    /// due, sleeps until the next thing can happen (or a change wakes it).
    fn coordinate(self: Arc<Self>) {
        let mut s = self.state.lock().unwrap();
        loop {
            if s.shutdown {
                return;
            }
            let mut events = Vec::new();
            let wait = s.pump(&self, &mut events);
            let now = Instant::now();
            let rebuild = s.folders_due.is_some_and(|t| t <= now) && s.root_available();
            if rebuild {
                s.folders_due = None;
            }
            if rebuild || !events.is_empty() {
                self.emit(events);
                drop(s);
                if rebuild {
                    self.rebuild_folders();
                }
                s = self.state.lock().unwrap();
                continue;
            }
            // Every change wakes the coordinator (`Shared::with`), so with nothing timed it
            // only needs a slow heartbeat. A rebuild that is due but waits for its drive
            // looks again every second (it used to spin, the overdue time clamped to 1 ms).
            let mut timeout = wait.unwrap_or(Duration::from_secs(60));
            if let Some(due) = s.folders_due {
                let until = due.saturating_duration_since(now);
                timeout = timeout.min(if until.is_zero() { Duration::from_secs(1) } else { until });
            }
            s = self.wake.wait_timeout(s, timeout.max(Duration::from_millis(1))).unwrap().0;
        }
    }

    fn rebuild_folders(&self) {
        let _folders = self.folders.lock().unwrap();
        let (root, ready, known) = {
            let s = self.state.lock().unwrap();
            (s.root.clone(), s.ready.clone(), s.tracks.clone())
        };
        let sources = self.folder_sources.lock().unwrap().clone()();
        let lookup = self.lookup.lock().unwrap().clone();
        let mut meta: HashMap<i64, Track> = HashMap::new();
        for id in sources.iter().flat_map(|(_, ids)| ids).filter(|id| ready.contains(id)) {
            if !meta.contains_key(id) {
                if let Some(t) = known.get(id).cloned().or_else(|| lookup(*id)) {
                    meta.insert(*id, t);
                }
            }
        }
        let folders: Vec<Folder> = sources
            .into_iter()
            .map(|(path, ids)| Folder {
                path,
                entries: ids
                    .into_iter()
                    .filter_map(|id| {
                        let t = meta.get(&id)?;
                        Some(Entry {
                            track_id: id,
                            artist: t.artist.clone().unwrap_or_default(),
                            title: t.title.clone(),
                        })
                    })
                    .collect(),
            })
            .collect();
        download_folders::rebuild(&root, &folders);
        self.emit(vec![OfflineEvent::FoldersRebuilt]);
    }

    /// A worker's progress (ignored once it was paused, removed or replaced).
    fn progress(self: &Arc<Self>, id: i64, token: u64, fraction: f64, bytes: u64) {
        self.with(|s, ev| {
            if s.tasks.get(&id).is_none_or(|t| t.token != token || t.stopping) {
                return;
            }
            s.set_state(self, id, OfflineState::Downloading, fraction.max(0.01), bytes as i64, None, ev);
        });
    }

    fn finish(self: &Arc<Self>, id: i64, token: u64, result: Result<fetch::Outcome>) {
        self.with(|s, ev| {
            let Some(task) = s.tasks.get(&id).filter(|t| t.token == token) else { return };
            let stopped = task.stopping || s.shutdown;
            if task.remove_on_stop {
                // Before the task goes: a new download of the same track can't
                // start (and write into the folder) until it has.
                let _ = std::fs::remove_dir_all(s.track_dir(id));
            }
            s.tasks.remove(&id);
            if stopped {
                return; // the pause/remove/shutdown already set the state
            }
            match result {
                Ok(out) => {
                    ev.push(OfflineEvent::Downloaded {
                        track_id: id,
                        file: out.file,
                        bytes: out.bytes,
                        resumed_from: out.resumed_from,
                        resigned: out.resigned,
                    });
                    s.rate_streak = s.rate_streak.saturating_sub(1);
                    s.retry_counts.remove(&id);
                    s.set_state(self, id, OfflineState::Ready, 1.0, out.bytes as i64, None, ev);
                }
                Err(Error::Cancelled) => {}
                Err(e) => {
                    let retries = s.retry_counts.get(&id).copied().unwrap_or(0);
                    match retry_pause(&e) {
                        Some((reason, cap)) if retries < self.config.max_retries => {
                            // Throttled, blocked for a while, offline or a server
                            // hiccup: back off and retry the same track (its
                            // checkpoint kept) instead of failing it.
                            s.retry_counts.insert(id, retries + 1);
                            s.rate_streak += 1;
                            let factor = 2u32.saturating_pow(s.rate_streak - 1);
                            let wait = self.config.retry_base.saturating_mul(factor).min(cap);
                            s.cooldown_until = Some(Instant::now() + wait);
                            s.rate_log.remove(&id);
                            let message = format!("{reason}. Retrying in {} s…", wait.as_secs_f64().ceil() as u64);
                            s.set_state(self, id, OfflineState::Queued, 0.0, 0, Some(&message), ev);
                            s.pending.push_front(id);
                        }
                        _ => {
                            fetch::discard_partial(&s.track_dir(id));
                            s.set_state(self, id, OfflineState::Failed, 0.0, 0, Some(&e.to_string()), ev);
                        }
                    }
                }
            }
        });
    }
}

impl State {
    fn track_dir(&self, id: i64) -> PathBuf {
        self.root.join(FILES).join(id.to_string())
    }

    fn root_available(&self) -> bool {
        self.root.join(FILES).is_dir()
    }

    fn schedule_folders(&mut self, config: &OfflineConfig) {
        self.folders_due = Some(Instant::now() + config.folder_debounce);
    }

    fn download(&mut self, shared: &Arc<Shared>, track: &Track, ev: &mut Vec<OfflineEvent>) {
        if let Some(st) = self.statuses.get(&track.id) {
            match st.state {
                OfflineState::Paused => return self.resume(shared, track.id, ev),
                OfflineState::Failed => {
                    self.statuses.remove(&track.id); // retry from scratch
                }
                _ => return,
            }
        }
        self.tracks.insert(track.id, track.clone());
        let saver = shared.save_track.lock().unwrap().clone();
        if let Some(save) = saver {
            save(track);
        }
        shared.store.insert(&OfflineRecord {
            track_id: track.id,
            bytes: 0,
            state: OfflineState::Queued,
            progress: 0.0,
            added_at: now_unix(),
            message: None,
        });
        let status = OfflineStatus {
            track_id: track.id,
            state: OfflineState::Queued,
            progress: 0.0,
            bytes_on_disk: 0,
            message: None,
        };
        self.statuses.insert(track.id, status.clone());
        ev.push(OfflineEvent::Status(status));
        self.pending.push_back(track.id);
    }

    fn pause(&mut self, shared: &Arc<Shared>, id: i64, ev: &mut Vec<OfflineEvent>) {
        let Some(st) = self.statuses.get(&id).cloned().filter(|st| st.state.is_active()) else { return };
        self.stop_task(id, false);
        self.pending.retain(|&p| p != id);
        self.rate_log.remove(&id);
        self.retry_counts.remove(&id);
        self.set_state(shared, id, OfflineState::Paused, st.progress, st.bytes_on_disk, None, ev);
    }

    fn resume(&mut self, shared: &Arc<Shared>, id: i64, ev: &mut Vec<OfflineEvent>) {
        let Some(st) = self.statuses.get(&id).cloned().filter(|st| st.state == OfflineState::Paused) else { return };
        self.set_state(shared, id, OfflineState::Queued, st.progress, 0, None, ev);
        self.pending.push_back(id);
    }

    fn remove(&mut self, shared: &Arc<Shared>, id: i64, ev: &mut Vec<OfflineEvent>) {
        let running = self.stop_task(id, true);
        self.pending.retain(|&p| p != id);
        self.rate_log.remove(&id);
        self.last_store_write.remove(&id);
        self.retry_counts.remove(&id);
        if !running {
            let _ = std::fs::remove_dir_all(self.track_dir(id));
        }
        shared.store.delete(id);
        self.statuses.remove(&id);
        self.tracks.remove(&id);
        if self.ready.remove(&id) {
            self.schedule_folders(&shared.config);
        }
        ev.push(OfflineEvent::Removed { track_id: id });
    }

    /// Asks a running worker to stop; true when one was running (it then removes the
    /// folder itself once stopped, if `remove`).
    fn stop_task(&mut self, id: i64, remove: bool) -> bool {
        match self.tasks.get_mut(&id) {
            Some(t) => {
                t.cancel.store(true, Ordering::Relaxed);
                t.stopping = true;
                t.remove_on_stop |= remove;
                true
            }
            None => false,
        }
    }

    /// `OfflineManager.setState`: in memory, events, and the store (progress at most
    /// every `store_interval`).
    #[allow(clippy::too_many_arguments)]
    fn set_state(
        &mut self,
        shared: &Shared,
        id: i64,
        state: OfflineState,
        progress: f64,
        bytes: i64,
        message: Option<&str>,
        ev: &mut Vec<OfflineEvent>,
    ) {
        if !self.statuses.contains_key(&id) && state != OfflineState::Queued {
            return; // removed mid-flight
        }
        let status =
            OfflineStatus { track_id: id, state, progress, bytes_on_disk: bytes, message: message.map(str::to_string) };
        if self.statuses.get(&id) == Some(&status) {
            return;
        }
        self.statuses.insert(id, status.clone());
        if state == OfflineState::Ready && self.ready.insert(id) {
            self.schedule_folders(&shared.config);
        }
        if state != OfflineState::Ready {
            self.ready.remove(&id);
        }
        ev.push(OfflineEvent::Status(status));
        if state == OfflineState::Downloading {
            let log = self.rate_log.entry(id).or_default();
            log.push_back((Instant::now(), progress));
            if log.len() > 8 {
                log.pop_front();
            }
            // The UI reads the in-memory value; go easy on the store while streaming.
            let now = Instant::now();
            if self.last_store_write.get(&id).is_some_and(|t| now.duration_since(*t) < shared.config.store_interval) {
                return;
            }
            self.last_store_write.insert(id, now);
        } else {
            self.rate_log.remove(&id);
            self.last_store_write.remove(&id);
        }
        shared.store.update(id, state, progress, bytes, message);
    }

    /// Starts queued downloads up to the limit. Returns how long until the next start
    /// is allowed when pacing or a cooldown holds it back.
    fn pump(&mut self, shared: &Arc<Shared>, ev: &mut Vec<OfflineEvent>) -> Option<Duration> {
        if self.pending.is_empty() || !self.online || self.relocating || self.shutdown || !self.root_available() {
            return None;
        }
        let now = Instant::now();
        let mut wait = self.cooldown_until.map_or(Duration::ZERO, |t| t.saturating_duration_since(now));
        if let Some(last) = self.last_start {
            wait = wait.max(shared.config.inter_track_delay.saturating_sub(now.duration_since(last)));
        }
        if wait > Duration::from_millis(50) {
            return Some(wait);
        }
        self.cooldown_until = None;
        loop {
            let active = self.tasks.values().filter(|t| !t.stopping).count();
            if active >= shared.config.max_concurrent {
                return None;
            }
            // A track whose previous worker is still stopping waits its turn.
            let Some(at) = self.pending.iter().position(|id| !self.tasks.contains_key(id)) else {
                return Some(Duration::from_millis(20));
            };
            let id = self.pending.remove(at).expect("position");
            self.last_start = Some(Instant::now());
            let token = self.next_token;
            self.next_token += 1;
            let cancel = Arc::new(AtomicBool::new(false));
            let progress = self.statuses.get(&id).map_or(0.0, |s| s.progress).max(0.01);
            self.tasks.insert(
                id,
                Task { token, cancel: cancel.clone(), stopping: false, remove_on_stop: false, handle: None },
            );
            self.set_state(shared, id, OfflineState::Downloading, progress, 0, None, ev);
            let job = WorkerJob { id, token, track: self.tracks.get(&id).cloned(), dir: self.track_dir(id), cancel };
            let worker = shared.clone();
            let handle = std::thread::Builder::new()
                .name(format!("swiftcloud-download-{id}"))
                .spawn(move || worker.run(job))
                .expect("spawn download worker");
            if let Some(t) = self.tasks.get_mut(&id) {
                t.handle = Some(handle);
            }
        }
    }
}

struct WorkerJob {
    id: i64,
    token: u64,
    track: Option<Track>,
    dir: PathBuf,
    cancel: Arc<AtomicBool>,
}

impl Shared {
    fn run(self: Arc<Self>, job: WorkerJob) {
        let lookup = self.lookup.lock().unwrap().clone();
        let result = (|| {
            let track = match job.track {
                Some(t) => t,
                None => lookup(job.id).ok_or_else(|| Error::NotPlayable("Track details missing".into()))?,
            };
            self.with(|s, _| {
                s.tracks.entry(job.id).or_insert_with(|| track.clone());
            });
            // A copy without transcodings came from a listing stub (playlists embed them
            // past the first few tracks): its own details carry them — and may reveal
            // premium delivery — so fetch the real ones once before giving up.
            let mut track = track;
            if track.transcodings.is_empty() {
                if let Some(fresh) = lookup(job.id) {
                    self.with(|s, _| s.tracks.insert(track.id, fresh.clone()));
                    track = fresh;
                }
            }
            // Premium-delivery tracks: standardize in-process (the Rust port of the
            // relay); the download is one plain file, no re-sign.
            let enhanced =
                track.transcodings.iter().any(|t| crate::model_util::is_enhanced_delivery(t.encryption.as_deref()));
            let transcoding = pick_for_download(&track.transcodings);
            let (fetch_job, transcoding) = if enhanced {
                let relay = crate::media_gate::stream_url(track.id);
                let t = track
                    .transcodings
                    .iter()
                    .find(|t| crate::model_util::is_enhanced_delivery(t.encryption.as_deref()))
                    .cloned()
                    .unwrap_or_else(|| track.transcodings[0].clone());
                (Some(relay), Some(t))
            } else {
                (None, transcoding.cloned())
            };
            let Some(transcoding) = transcoding else {
                return Err(not_downloadable(&track));
            };
            let fetch_job = Job {
                resolver: &self.resolver,
                track: &track,
                transcoding: &transcoding,
                relay_url: fetch_job,
                dir: &job.dir,
                container: self.config.container,
                cancel: &job.cancel,
                progress_interval: self.config.progress_interval,
            };
            fetch::download(&fetch_job, &mut |fraction, bytes| self.progress(job.id, job.token, fraction, bytes))
        })();
        self.finish(job.id, job.token, result);
    }
}

#[cfg(test)]
#[path = "offline_tests.rs"]
mod tests;
