//! A track page from the engine (TrackPage.load): the track fetched by id when the cache
//! hasn't it (a link, a search hit, a chart row, a feed card), refreshed when it has, and
//! its related tracks (`Catalog.related`, 20 of them, 12 shown). The page asks while it is
//! built (`missing_track`, `refresh_track`, `related_of`), the services fetch off the UI
//! thread, and the events land here.

use std::time::Duration;

use super::feed::phase;
use super::*;
use crate::services::{RelatedFetch, TrackFetch};

/// A track's details are asked for again after this (Swift: the cache's TTL does it).
const TRACK_FRESH: Duration = Duration::from_secs(5 * 60);
const RELATED_FRESH: Duration = Duration::from_secs(15 * 60);
/// The followings who liked a track are walked for again after this (a walk is many
/// requests; who liked it barely changes within a session).
const LIKERS_FRESH: Duration = Duration::from_secs(60 * 60);

/// Related tracks the page lists.
pub(super) const RELATED_SHOWN: usize = 12;

/// A track page whose track isn't held: its phase (1 loading, 2 failed) and the error's
/// text. Asks for it the first time.
pub(super) fn missing_track(inner: &mut Inner, id: i64) -> (i32, String) {
    let p = inner.remote.tracks.entry(id).or_default();
    if p.due(TRACK_FRESH) {
        inner.wanted.push(Want::Track(id, true));
    }
    let p = &inner.remote.tracks[&id];
    (phase(p, false), p.error.clone().unwrap_or_else(|| "SoundCloud didn't respond.".into()))
}

/// A track page that shows a held track: a copy past its freshness is fetched again in the
/// background (counts, description).
pub(super) fn refresh_track(inner: &mut Inner, id: i64) {
    if inner.remote.tracks.entry(id).or_default().due(TRACK_FRESH) {
        inner.wanted.push(Want::Track(id, false));
    }
}

/// The related tracks of `id` the page may list so far (all that came) and whether they
/// are still on their way. Asks for them the first time.
pub(super) fn related_of(inner: &mut Inner, id: i64) -> (Vec<i64>, bool) {
    if inner.remote.related.entry(id).or_default().due(RELATED_FRESH) {
        inner.wanted.push(Want::Related(id));
    }
    let loading = inner.remote.related[&id].loading_first;
    (inner.remote.related_ids.get(&id).cloned().unwrap_or_default(), loading)
}

/// The people the account follows who liked `id`, as far as the walk has found them.
/// Asks for them the first time.
pub(super) fn likers_of(inner: &mut Inner, id: i64) -> Vec<i64> {
    if inner.remote.likers.entry(id).or_default().due(LIKERS_FRESH) {
        inner.wanted.push(Want::Likers(id));
    }
    inner.remote.liker_ids.get(&id).cloned().unwrap_or_default()
}

/// Refresh / Try Again: a track that failed is asked for again.
pub(super) fn forget_failed(inner: &mut Inner) {
    inner.remote.tracks.retain(|_, p| !p.failed_first);
    inner.remote.related.retain(|_, p| !p.failed_first);
    inner.remote.likers.retain(|_, p| !p.failed_first);
}

impl Navigator {
    pub(super) fn track_event(&self, id: i64, result: Result<Box<TrackFetch>, String>) {
        {
            let mut inner = self.0.inner.borrow_mut();
            let p = inner.remote.tracks.entry(id).or_default();
            p.first_landed(result.is_ok(), None);
            p.error = result.as_ref().err().cloned();
        }
        match result {
            Ok(fetched) => {
                let mut st = self.0.state.borrow_mut();
                let r = &fetched.referenced;
                st.lib.absorb(&r.tracks, &[], &r.playlists);
                for u in &r.users {
                    st.lib.merge_user(u);
                }
                st.lib.refresh_track(&fetched.track);
            }
            Err(e) => swiftcloud_core::diag!("[track] {id}: {e}"),
        }
        if self.current_track() == Some(id) {
            self.show();
        }
    }

    pub(super) fn related_event(&self, id: i64, result: Result<Box<RelatedFetch>, String>) {
        {
            let mut inner = self.0.inner.borrow_mut();
            inner.remote.related.entry(id).or_default().first_landed(result.is_ok(), None);
        }
        match result {
            Ok(fetched) => {
                let r = &fetched.referenced;
                self.0.state.borrow_mut().lib.absorb(&r.tracks, &r.users, &r.playlists);
                self.0.inner.borrow_mut().remote.related_ids.insert(id, fetched.ids);
            }
            Err(e) => swiftcloud_core::diag!("[related] {id}: {e}"),
        }
        if self.current_track() == Some(id) {
            self.show();
        }
    }

    /// The site's answer for who the account follows among the likers: the line under
    /// the waveform follows.
    pub(super) fn likers_event(&self, track: i64, users: Vec<model::User>) {
        {
            let mut inner = self.0.inner.borrow_mut();
            inner.remote.likers.entry(track).or_default().first_landed(true, None);
            inner.remote.liker_ids.insert(track, users.iter().map(|u| u.id).collect());
        }
        for u in &users {
            self.0.state.borrow_mut().lib.merge_user(u);
        }
        if self.current_track() == Some(track) {
            self.show();
        }
    }
}
