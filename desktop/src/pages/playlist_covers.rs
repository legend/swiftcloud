//! Covers for playlists whose payload carried no artwork (PlaylistCard's `fallbackCover`,
//! Cards.swift): soundcloud.com shows the first track's artwork, and when that track isn't
//! in the library the engine fetches the playlist once (`Catalog::playlist_cover`).
//!
//! Cards ask while a page is built; the answers are kept for every place that draws the
//! playlist (cards, the hero, the sidebar row). Each playlist is asked for once per run: a
//! playlist with no cover to find stays on its placeholder rather than being fetched again
//! on every rebuild.

use std::collections::{HashMap, HashSet};

use crate::model::Playlist;

#[derive(Default)]
pub(super) struct PlaylistCovers {
    /// Cover URLs the engine found, by playlist id.
    have: HashMap<i64, String>,
    /// Playlists already asked for (landed, found nothing or on their way).
    asked: HashSet<i64>,
    /// Asked for since the last `take_wanted`.
    wanted: Vec<i64>,
    /// A rebuild is already scheduled for the covers that landed.
    pub(super) refresh_pending: bool,
}

impl PlaylistCovers {
    /// The cover to draw for `p`: its own artwork, else the first track in the library that
    /// has one (`first_track_cover`), else what the engine found. When none of those exists,
    /// the first call asks the engine, for a library playlist that has tracks (Swift's guard:
    /// not a system mix, `trackCount > 0`; `remote`: the engine can fetch at all).
    pub(super) fn cover(
        &mut self,
        p: &Playlist,
        remote: bool,
        first_track_cover: impl FnOnce() -> Option<String>,
    ) -> Option<String> {
        if let Some(own) = p.artwork.clone().or_else(first_track_cover) {
            return Some(own);
        }
        if let Some(found) = self.have.get(&p.id) {
            return Some(found.clone());
        }
        // Fixture playlists are numbered with negative ids: nothing to ask the server about.
        if remote && !p.system && p.count() > 0 && p.id > 0 && self.asked.insert(p.id) {
            self.wanted.push(p.id);
        }
        None
    }

    /// What an earlier answer found, without asking (sidebar rows, which Swift draws from
    /// the cached playlist alone).
    pub(super) fn found(&self, id: i64) -> Option<String> {
        self.have.get(&id).cloned()
    }

    pub(super) fn take_wanted(&mut self) -> Vec<i64> {
        std::mem::take(&mut self.wanted)
    }

    /// The engine couldn't be asked: these may be asked for again.
    pub(super) fn forget(&mut self, ids: &[i64]) {
        for id in ids {
            self.asked.remove(id);
        }
    }

    /// The engine's answer; true when it changes what is drawn (None: nothing to find).
    pub(super) fn landed(&mut self, id: i64, url: Option<String>) -> bool {
        match url.filter(|u| !u.is_empty()) {
            Some(u) => self.have.insert(id, u.clone()).as_ref() != Some(&u),
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playlist(id: i64, artwork: Option<&str>, tracks: usize) -> Playlist {
        Playlist {
            id,
            title: format!("List {id}"),
            artwork: artwork.map(str::to_string),
            track_count: Some(tracks),
            ..Default::default()
        }
    }

    #[test]
    fn a_cover_of_its_own_or_a_known_first_track_is_never_asked_for() {
        let mut c = PlaylistCovers::default();
        assert_eq!(c.cover(&playlist(1, Some("own.jpg"), 3), true, || panic!("not needed")), Some("own.jpg".into()));
        assert_eq!(c.cover(&playlist(2, None, 3), true, || Some("first.jpg".into())), Some("first.jpg".into()));
        assert!(c.take_wanted().is_empty());
    }

    #[test]
    fn a_playlist_without_any_cover_asks_once_then_shows_the_answer() {
        let mut c = PlaylistCovers::default();
        let p = playlist(7, None, 12);
        assert_eq!(c.cover(&p, true, || None), None);
        assert_eq!(c.cover(&p, true, || None), None); // rebuild while it loads
        assert_eq!(c.take_wanted(), [7]);
        assert!(c.landed(7, Some("https://i1.sndcdn.com/artworks-7.jpg".into())));
        assert_eq!(c.cover(&p, true, || None), Some("https://i1.sndcdn.com/artworks-7.jpg".into()));
        assert_eq!(c.found(7).as_deref(), Some("https://i1.sndcdn.com/artworks-7.jpg"));
        assert!(c.take_wanted().is_empty());
        // The same answer again changes nothing to redraw.
        assert!(!c.landed(7, Some("https://i1.sndcdn.com/artworks-7.jpg".into())));
    }

    #[test]
    fn covers_the_engine_could_not_be_asked_for_are_asked_again_later() {
        let mut c = PlaylistCovers::default();
        let p = playlist(5, None, 3);
        assert_eq!(c.cover(&p, true, || None), None);
        let wanted = c.take_wanted();
        c.forget(&wanted);
        assert_eq!(c.cover(&p, true, || None), None);
        assert_eq!(c.take_wanted(), [5]);
    }

    #[test]
    fn nothing_found_stays_a_placeholder_and_is_not_asked_again() {
        let mut c = PlaylistCovers::default();
        let p = playlist(8, None, 2);
        assert_eq!(c.cover(&p, true, || None), None);
        assert_eq!(c.take_wanted(), [8]);
        assert!(!c.landed(8, None));
        assert_eq!(c.cover(&p, true, || None), None);
        assert!(c.take_wanted().is_empty());
    }

    #[test]
    fn mixes_empty_playlists_and_offline_libraries_are_left_alone() {
        let mut c = PlaylistCovers::default();
        let mix = Playlist { system: true, ..playlist(9, None, 5) };
        assert_eq!(c.cover(&mix, true, || None), None);
        assert_eq!(c.cover(&playlist(10, None, 0), true, || None), None);
        assert_eq!(c.cover(&playlist(11, None, 4), false, || None), None);
        assert_eq!(c.cover(&playlist(-3, None, 4), true, || None), None);
        assert!(c.take_wanted().is_empty());
    }
}
