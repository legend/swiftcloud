//! Remembering the player between launches (queue, position, shuffle / repeat, the
//! equalizer, volume): the same `kv` rows as the Mac app (`swiftcloud_core::cache::session`).
//!
//! The window sends snapshots; one background thread writes them. Snapshots that arrive
//! within `QUIET` of each other collapse into the newest of their kind, so a slider drag
//! or a burst of queue edits is one write and the UI thread never waits for SQLite.
//! `flush` (at exit) writes what is pending and returns.
//!
//! Only a database that is the app's own file and opened writable gets a `Persist`
//! (`SWIFTCLOUD_DB_INPLACE=1`); a scratch copy, the fixture, parity runs and second
//! instances never save (`main.rs`).

use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use swiftcloud_core::cache::{CacheStore, SavedEqualizer, SavedSession};

/// How long the writer waits for more snapshots before writing.
const QUIET: Duration = Duration::from_millis(400);

enum Job {
    Session(SavedSession),
    Equalizer(SavedEqualizer),
    Volume(f32),
    /// Write everything pending, then answer.
    Flush(Sender<()>),
}

#[derive(Default)]
struct Pending {
    session: Option<SavedSession>,
    equalizer: Option<SavedEqualizer>,
    volume: Option<f32>,
}

impl Pending {
    fn write(&mut self, store: &CacheStore) {
        // Errors say what SQLite said, never a value.
        if let Some(s) = self.session.take() {
            if let Err(e) = store.save_session(&s) {
                swiftcloud_core::diag!("[persist] queue: {e}");
            }
        }
        if let Some(e) = self.equalizer.take() {
            if let Err(err) = store.save_equalizer(&e) {
                swiftcloud_core::diag!("[persist] equalizer: {err}");
            }
        }
        if let Some(v) = self.volume.take() {
            if let Err(e) = store.save_volume(v) {
                swiftcloud_core::diag!("[persist] volume: {e}");
            }
        }
    }
}

/// A handle to the writer thread; clones share it.
#[derive(Clone)]
pub struct Persist {
    tx: Sender<Job>,
    thread: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl Persist {
    pub fn new(store: Arc<CacheStore>) -> Self {
        let (tx, rx) = channel::<Job>();
        let thread = std::thread::Builder::new()
            .name("persist".into())
            .spawn(move || {
                let mut pending = Pending::default();
                loop {
                    // Idle: block for the first job. Busy: wait out the quiet period.
                    let job = if pending.session.is_none() && pending.equalizer.is_none() && pending.volume.is_none() {
                        rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
                    } else {
                        rx.recv_timeout(QUIET)
                    };
                    match job {
                        Ok(Job::Session(s)) => pending.session = Some(s),
                        Ok(Job::Equalizer(e)) => pending.equalizer = Some(e),
                        Ok(Job::Volume(v)) => pending.volume = Some(v),
                        Ok(Job::Flush(ack)) => {
                            pending.write(&store);
                            let _ = ack.send(());
                        }
                        Err(RecvTimeoutError::Timeout) => pending.write(&store),
                        Err(RecvTimeoutError::Disconnected) => {
                            pending.write(&store);
                            return;
                        }
                    }
                }
            })
            .ok();
        Self { tx, thread: Arc::new(Mutex::new(thread)) }
    }

    pub fn session(&self, s: SavedSession) {
        let _ = self.tx.send(Job::Session(s));
    }

    pub fn equalizer(&self, e: SavedEqualizer) {
        let _ = self.tx.send(Job::Equalizer(e));
    }

    pub fn volume(&self, v: f32) {
        let _ = self.tx.send(Job::Volume(v));
    }

    /// Blocks until everything sent so far is on disk (the exit path).
    pub fn flush(&self) {
        let (ack, done) = channel();
        if self.tx.send(Job::Flush(ack)).is_ok() {
            let _ = done.recv_timeout(Duration::from_secs(5));
        }
    }
}

impl Drop for Persist {
    fn drop(&mut self) {
        // The last handle closes the channel, which makes the thread write and end.
        if Arc::strong_count(&self.thread) == 1 {
            if let Some(t) = self.thread.lock().ok().and_then(|mut t| t.take()) {
                drop(std::mem::replace(&mut self.tx, channel().0));
                let _ = t.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use swiftcloud_core::eq::EqPreset;
    use swiftcloud_core::playback_queue::RepeatMode;

    fn session(elapsed: f64) -> SavedSession {
        SavedSession::around(&[1, 2, 3], 1, elapsed, "likes", "Liked Tracks", false, RepeatMode::Off).unwrap()
    }

    #[test]
    fn bursts_collapse_into_the_newest_and_flush_waits() {
        let store = Arc::new(CacheStore::open_in_memory().unwrap());
        let p = Persist::new(store.clone());
        for i in 0..50 {
            p.session(session(f64::from(i)));
        }
        p.volume(0.25);
        p.equalizer(SavedEqualizer {
            enabled: true,
            custom: vec![],
            selected_id: "builtin.bass".into(),
            current: EqPreset::bass_boost(),
        });
        p.flush();
        assert_eq!(store.session().unwrap().map(|s| s.elapsed), Some(49.0));
        assert_eq!(store.volume().unwrap(), Some(0.25));
        assert_eq!(store.equalizer().unwrap().map(|e| e.selected_id), Some("builtin.bass".into()));
    }

    #[test]
    fn dropping_the_last_handle_writes_what_is_pending() {
        let store = Arc::new(CacheStore::open_in_memory().unwrap());
        let p = Persist::new(store.clone());
        let q = p.clone();
        p.session(session(7.0));
        drop(p);
        q.session(session(8.0));
        drop(q);
        assert_eq!(store.session().unwrap().map(|s| s.elapsed), Some(8.0));
    }
}
