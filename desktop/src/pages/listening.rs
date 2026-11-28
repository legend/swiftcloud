//! What listening leaves behind and what keeps it going: the history (a play is logged
//! when a track starts, SoundCloud's own is merged in, "Clear…" empties it) and Autoplay,
//! which continues with related tracks when the queue runs out (`Player.swift`,
//! `HistoryStore`, `LibraryViews.swift`'s HistoryView). The logic is `Services`'s and the
//! transport's; this connects them to the window.

use super::*;
use crate::db::HISTORY_PLAYS;

impl Navigator {
    /// A track started loading to play: the log, and History / Home's "Recently Played"
    /// at once (`Player.recordPlay`).
    pub fn record_play(&self, id: i64) {
        {
            let Ok(mut inner) = self.0.inner.try_borrow_mut() else { return };
            let context =
                if inner.queue_context.is_empty() { "unknown".to_string() } else { inner.queue_context.clone() };
            inner.history.retain(|&h| h != id);
            inner.history.insert(0, id);
            inner.history.truncate(HISTORY_PLAYS);
            if let Some(services) = &inner.services {
                services.record_play(id, &context);
            }
        }
        self.history_shown_changed();
    }

    /// Rebuild the pages that list the history, after the call that changed it returns
    /// (it may come from inside a player action).
    fn history_shown_changed(&self) {
        let shown = matches!(self.0.inner.borrow().router.page(), Page::Root(Section::Home | Section::History));
        if shown {
            let nav = self.clone();
            slint::Timer::single_shot(std::time::Duration::ZERO, move || nav.show());
        }
    }

    /// SoundCloud's plays merged into the log: the list now, and the rows it names.
    pub(super) fn history_event(&self, ids: Vec<i64>, tracks: Vec<Track>) {
        {
            let mut st = self.0.state.borrow_mut();
            let known: Vec<Track> = tracks.into_iter().filter(|t| st.lib.track(t.id).is_none()).collect();
            st.lib.absorb(&known, &[], &[]);
        }
        let changed = {
            let mut inner = self.0.inner.borrow_mut();
            let changed = inner.history != ids;
            inner.history = ids;
            changed
        };
        if changed {
            self.history_shown_changed();
        }
    }

    /// Opening History merges the server's plays first (`HistoryView.task`).
    pub(super) fn sync_history(&self) {
        const EVERY: std::time::Duration = std::time::Duration::from_secs(30);
        let due = {
            let mut inner = self.0.inner.borrow_mut();
            let due = inner.history_synced.is_none_or(|at| at.elapsed() >= EVERY);
            if due {
                inner.history_synced = Some(std::time::Instant::now());
            }
            due
        };
        if let Some(services) = self.services().filter(|_| due) {
            services.sync_history();
        }
    }

    /// "Clear…" asks first (`confirmationDialog`).
    pub(super) fn ask_clear_history(&self) {
        self.ask(Confirm::ClearHistory);
    }

    pub(super) fn clear_history(&self) {
        self.0.inner.borrow_mut().history.clear();
        let services = self.0.inner.borrow().services.clone();
        if let Some(services) = services {
            services.clear_history();
        }
        self.show();
    }

    /// Up Next's "Finding similar tracks…" while Autoplay's lookup runs.
    pub fn finding_similar(&self, on: bool) {
        if let Some(ui) = self.0.ui.upgrade() {
            ui.global::<crate::Pages>().set_finding_similar(on);
        }
    }

    /// The queue ended with Autoplay on: look for what plays next.
    pub(super) fn find_related(&self, track_id: i64) {
        match self.0.inner.borrow().services.clone() {
            Some(services) => services.autoplay_related(track_id),
            None => {
                if let Some(p) = self.player() {
                    p.related_failed();
                }
            }
        }
    }

    /// Start Station (`Player.playRadio`): `t` alone becomes the queue ("radio:<id>",
    /// "Station: <title>") and plays; its related tracks follow when the lookup answers.
    pub(super) fn start_station(&self, t: Track) {
        let (id, title) = (t.id, format!("Station: {}", t.title));
        self.play_tracks(vec![t], None, None, &format!("radio:{id}"), &title);
        // Without the engine there is nothing to look up: the track just plays.
        if let (Some(services), Some(player)) = (self.services(), self.player()) {
            player.station_begun(id);
            services.station_related(id);
        }
    }

    /// The station's related tracks arrived (or not): they join the end of the queue, the
    /// track keeps playing. A station replaced by another queue meanwhile ignores them.
    pub(super) fn station_event(&self, track_id: i64, result: Result<Vec<Track>, String>) {
        let Some(player) = self.player() else { return };
        if !player.station_pending(track_id) {
            return;
        }
        let fresh: Vec<Track> = match result {
            Ok(tracks) => {
                let mut st = self.0.state.borrow_mut();
                st.lib.absorb(&tracks, &[], &[]);
                let mut seen: std::collections::HashSet<i64> = st.queue.iter().map(|t| t.id).collect();
                tracks.into_iter().filter(|t| seen.insert(t.id)).collect()
            }
            Err(e) => {
                // Swift ignores the failure (`try?`): the station is just the one track.
                swiftcloud_core::diag!("[station] {e}");
                Vec::new()
            }
        };
        if fresh.is_empty() {
            return player.station_failed(track_id);
        }
        // The queue's rows and the transport's items grow together.
        let items = queue_items(&fresh);
        self.0.state.borrow_mut().queue.extend(fresh);
        player.station_loaded(track_id, items);
    }

    /// The related tracks arrived (or not): they join the queue after what it holds and
    /// the player goes on with the first one.
    pub(super) fn autoplay_event(&self, track_id: i64, result: Result<Vec<Track>, String>) {
        let Some(player) = self.player() else { return };
        let tracks = match result {
            Ok(tracks) => tracks,
            Err(e) => {
                // Swift ignores the failure (`try?`): the queue just stays at its end.
                swiftcloud_core::diag!("[autoplay] {e}");
                return player.related_failed();
            }
        };
        let fresh: Vec<Track> = {
            let mut st = self.0.state.borrow_mut();
            st.lib.absorb(&tracks, &[], &[]);
            let have: std::collections::HashSet<i64> = st.queue.iter().map(|t| t.id).collect();
            tracks.into_iter().filter(|t| !have.contains(&t.id)).collect()
        };
        if fresh.is_empty() {
            return player.related_failed();
        }
        // The queue's rows and the transport's items grow together.
        let items = queue_items(&fresh);
        self.0.state.borrow_mut().queue.extend(fresh);
        player.related_loaded(track_id, items);
    }
}
