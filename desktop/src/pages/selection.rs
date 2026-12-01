//! Row selection on the page's track list (TrackList's `List(selection:)`): click,
//! Shift-click, ⌘/Ctrl-click, ↑ / ↓ and Return, and the menu of several selected rows
//! (`TrackMenu` with more than one track: Like All, Download…). The logic is
//! `crate::selection`; here it meets the window's lists.

use std::collections::BTreeSet;

use super::menus::{item, sep, Act, Entry, TracksAction};
use super::*;

impl Navigator {
    /// The list the keyboard and the selection work on, and its length: Liked Tracks, or the
    /// page's main list when the page shows it as a track list.
    fn selectable(&self) -> Option<(&'static str, usize)> {
        let ui = self.0.ui.upgrade()?;
        let kind = ui.global::<crate::Pages>().get_kind();
        if kind == PageKind::Likes {
            return Some(("likes", self.0.state.borrow().view.len()));
        }
        let inner = self.0.inner.borrow();
        let listed = match kind {
            PageKind::History
            | PageKind::Charts
            | PageKind::Playlist
            | PageKind::Downloads
            | PageKind::LocalFiles
            | PageKind::Profile
            | PageKind::User => true,
            PageKind::Search => inner.search_scope == 1,
            _ => false,
        };
        let n = inner.lists.get("main").map_or(0, |l| l.tracks.len());
        (listed && n > 0).then_some(("main", n))
    }

    /// The window's lists show `rows` as selected (and nothing else).
    fn show_selection(&self, list: &str, rows: &BTreeSet<usize>) {
        if list == "likes" {
            let changed: Vec<usize> = {
                let mut st = self.0.state.borrow_mut();
                let before = std::mem::replace(&mut st.selected, rows.clone());
                before.symmetric_difference(rows).filter_map(|&r| st.lib_index(r)).collect()
            };
            for i in changed {
                (self.0.refresh_like_row)(i);
            }
        } else if let Some(l) = self.0.inner.borrow().lists.get(list) {
            for i in 0..l.model.row_count() {
                if let Some(mut row) = l.model.row_data(i) {
                    let on = rows.contains(&i);
                    if row.item.selected != on {
                        row.item.selected = on;
                        l.model.set_row_data(i, row);
                    }
                }
            }
        }
        if let Some(ui) = self.0.ui.upgrade() {
            ui.global::<crate::Pages>().set_selected_count(rows.len() as i32);
        }
    }

    /// Drop the selection (another page, a re-sorted list, a new library).
    pub fn clear_selection(&self) {
        let (list, had) = {
            let mut inner = self.0.inner.borrow_mut();
            let had = !inner.selection.rows.is_empty();
            inner.selection.clear();
            (std::mem::take(&mut inner.selection_list), had)
        };
        if had {
            self.show_selection(&list, &BTreeSet::new());
        } else if let Some(ui) = self.0.ui.upgrade() {
            ui.global::<crate::Pages>().set_selected_count(0);
        }
    }

    /// Run `f` on the selection of `list` (a selection on another list starts over) and show
    /// what it became.
    fn change_selection(&self, list: &str, len: usize, f: impl FnOnce(&mut crate::selection::Selection)) {
        let (rows, previous) = {
            let mut inner = self.0.inner.borrow_mut();
            let previous = (inner.selection_list != list).then(|| std::mem::take(&mut inner.selection_list));
            if previous.is_some() {
                inner.selection.clear();
                inner.selection_list = list.to_string();
            }
            inner.selection.fit(len);
            f(&mut inner.selection);
            (inner.selection.rows.clone(), previous)
        };
        if let Some(old) = previous.filter(|o| !o.is_empty()) {
            self.show_selection(&old, &BTreeSet::new());
        }
        self.show_selection(list, &rows);
    }

    /// A click on a row.
    pub(super) fn select_row(&self, list: &str, row: usize, shift: bool, ctrl: bool) {
        let len = self.list_len(list);
        self.change_selection(list, len, |s| s.click(row, shift, ctrl));
    }

    /// A right-click: the row joins the selection only by being selected already.
    pub(super) fn select_for_menu(&self, list: &str, row: usize) {
        let len = self.list_len(list);
        self.change_selection(list, len, |s| s.for_menu(row));
    }

    fn list_len(&self, list: &str) -> usize {
        match list {
            "likes" => self.0.state.borrow().view.len(),
            name => self.0.inner.borrow().lists.get(name).map_or(0, |l| l.tracks.len()),
        }
    }

    /// ↑ / ↓ (Shift extends): the selection moves, the page scrolls to keep it in view.
    pub(super) fn select_move(&self, delta: i32, extend: bool) {
        let Some((list, len)) = self.selectable() else { return };
        let mut at = None;
        self.change_selection(list, len, |s| at = s.step(delta, extend, len));
        if let (Some(row), Some(ui)) = (at, self.0.ui.upgrade()) {
            let g = ui.global::<crate::Pages>();
            g.set_reveal_list(s(list));
            g.set_reveal_row(row as i32);
            g.set_reveal_token(g.get_reveal_token().wrapping_add(1));
        }
    }

    /// Return: play from the first selected row (TrackList.onKeyPress(.return)).
    pub(super) fn select_activate(&self) {
        let Some((list, _)) = self.selectable() else { return };
        let first = {
            let inner = self.0.inner.borrow();
            if inner.selection_list != list {
                return;
            }
            inner.selection.first()
        };
        let Some(row) = first else { return };
        match list {
            "likes" => self.play_likes(Some(row), None),
            name => self.play_list(name, Some(row), None),
        }
    }

    /// The tracks of the selected rows, in list order.
    fn selected_tracks(&self, list: &str) -> Vec<Track> {
        let rows: Vec<usize> = {
            let inner = self.0.inner.borrow();
            if inner.selection_list != list {
                return Vec::new();
            }
            inner.selection.rows.iter().copied().collect()
        };
        match list {
            "likes" => {
                let st = self.0.state.borrow();
                rows.iter().filter_map(|&r| st.lib_index(r).and_then(|k| st.lib.tracks.get(k)).cloned()).collect()
            }
            name => rows.iter().filter_map(|&r| self.list_track(name, r)).collect(),
        }
    }

    /// The menu of several selected rows (TrackMenu with more than one track): play, queue,
    /// and for what is on SoundCloud Like All, Add to Playlist, Download.
    pub(super) fn tracks_entries(&self, list: &str) -> Vec<Entry<Act>> {
        let tracks = self.selected_tracks(list);
        let first = self.0.inner.borrow().selection.first().unwrap_or(0);
        let remote: Vec<i64> = tracks.iter().filter(|t| !t.local).map(|t| t.id).collect();
        let all: Vec<i64> = tracks.iter().map(|t| t.id).collect();
        let mut v = vec![
            item("Play", Act::PlayRow(list.to_string(), first)),
            item("Play Next", Act::Tracks(TracksAction::PlayNext, all.clone())),
            item("Add to Queue", Act::Tracks(TracksAction::AddToQueue, all)),
        ];
        if remote.is_empty() {
            let all = tracks.iter().map(|t| t.id).collect();
            v.extend([sep(), item("Add to Playlist…", Act::Tracks(TracksAction::AddToPlaylist, all))]);
        } else {
            v.push(sep());
            v.push(item("Like All", Act::Tracks(TracksAction::LikeAll, remote.clone())));
            let all = tracks.iter().map(|t| t.id).collect();
            v.push(item("Add to Playlist…", Act::Tracks(TracksAction::AddToPlaylist, all)));
            if self.downloads_enabled() {
                let downloaded = tracks.iter().filter(|t| !t.local).all(|t| t.downloaded);
                let (label, action) = if downloaded {
                    ("Remove Download", TracksAction::RemoveDownload)
                } else {
                    ("Download", TracksAction::Download)
                };
                v.push(item(label, Act::Tracks(action, remote)));
            }
        }
        v
    }

    /// An entry of that menu.
    pub(super) fn tracks_action(&self, action: TracksAction, ids: Vec<i64>) {
        match action {
            TracksAction::PlayNext | TracksAction::AddToQueue => {
                let tracks = {
                    let st = self.0.state.borrow();
                    ids.iter().filter_map(|id| st.lib.track(*id).cloned()).collect()
                };
                self.enqueue(tracks, action == TracksAction::PlayNext);
            }
            TracksAction::LikeAll => {
                let todo: Vec<i64> = {
                    let st = self.0.state.borrow();
                    ids.into_iter().filter(|id| !st.liked.contains(id)).collect()
                };
                for id in todo {
                    self.toggle_like(id);
                }
            }
            TracksAction::AddToPlaylist => self.add_to_playlist(ids),
            TracksAction::Download => self.download_ids(ids),
            TracksAction::RemoveDownload => match self.services().filter(|s| s.has_downloads()) {
                Some(services) => self.remove_downloads(&services, ids),
                None => self.toast_error("Sign in to download."),
            },
        }
    }
}
