//! Local Files and Unavailable: the actions behind their buttons. The words are the Mac
//! app's (`AppModel.chooseFolderToImport`, `LocalFilesView`, `UnavailableView`,
//! `AppModel.removeAllUnavailable`); the work is `Services` (the engine's local-files
//! library and `LikesLibrary` / `UnavailableLibrary`).

use std::path::PathBuf;

use super::*;
use crate::dropfiles::Drop;
use crate::services::ServiceEvent;
use crate::storage;

/// What is running on these two pages, and whether a folder hovers over Local Files.
#[derive(Default)]
pub(super) struct Flags {
    pub(super) importing: bool,
    pub(super) checking: bool,
    pub(super) removing: bool,
    pub(super) drop_hover: bool,
    /// The files being dragged that aren't dropped yet, and whether they were several.
    pub(super) dragged: usize,
    pub(super) several: bool,
    /// When the playlist-drop check last ran for the page being opened.
    pub(super) drops_checked: Option<std::time::Instant>,
}

impl Navigator {
    /// "Add Music Folder" (the Local Files page's buttons, and ⌘O / Ctrl+O): the system's
    /// folder chooser, then the import.
    pub fn add_music_folder(&self) {
        match self.0.inner.borrow().services.clone() {
            Some(services) => services.add_music_folder(),
            None => self.toast_error("Needs the app database (--db) to add music folders."),
        }
    }

    /// Re-scan every imported folder.
    pub(super) fn rescan_local(&self) {
        match self.0.inner.borrow().services.clone() {
            Some(services) => services.rescan_local(),
            None => self.toast_error("Needs the app database (--db) to rescan folders."),
        }
    }

    /// The typed path of the fallback dialog (no folder chooser on this machine).
    pub(super) fn music_folder_typed(&self, text: &str) {
        let path = storage::expand_tilde(text, storage::home().as_deref());
        if !path.is_absolute() || !path.is_dir() {
            return self.toast_error("Enter the full path of a folder.");
        }
        if let Some(services) = self.0.inner.borrow().services.clone() {
            services.import_folders(vec![path], true);
        }
    }

    /// A folder (or a file) hovers over the window or is dropped on it. Only the Local
    /// Files page takes folders (`LocalFilesView.dropDestination`); a drop imports without
    /// a toast, as in the Mac app.
    pub(crate) fn file_drop(&self, event: Drop) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let g = ui.global::<crate::Pages>();
        let on_page = g.get_kind() == PageKind::LocalFiles;
        match event {
            Drop::Hover(path) => {
                if on_page && path.is_dir() {
                    self.set_drop_hover(&g, true);
                }
                let song = swiftcloud_core::track_edit::is_audio(&path);
                let mut inner = self.0.inner.borrow_mut();
                inner.flags.dragged += 1;
                // One at a time: several say nothing but that.
                let one = song && inner.flags.dragged == 1;
                drop(inner);
                g.set_drop_upload(one && self.takes_upload());
            }
            Drop::Cancel => {
                self.0.inner.borrow_mut().flags.dragged = 0;
                g.set_drop_upload(false);
                self.set_drop_hover(&g, false);
            }
            Drop::Dropped(path) => {
                self.set_drop_hover(&g, false);
                g.set_drop_upload(false);
                let (several, first) = {
                    let flags = &mut self.0.inner.borrow_mut().flags;
                    let several = flags.several || flags.dragged > 1;
                    flags.dragged = flags.dragged.saturating_sub(1);
                    let first = several && !flags.several;
                    flags.several = several && flags.dragged > 0;
                    (several, first)
                };
                if on_page && path.is_dir() {
                    self.import_folders(vec![path]);
                } else if self.takes_upload() {
                    if !several {
                        self.drop_upload(path);
                    } else if first {
                        self.toast("Drop one track at a time.");
                    }
                }
            }
        }
    }

    fn set_drop_hover(&self, g: &crate::Pages<'_>, on: bool) {
        if std::mem::replace(&mut self.0.inner.borrow_mut().flags.drop_hover, on) != on {
            g.set_drop_targeted(on);
        }
    }

    fn import_folders(&self, folders: Vec<PathBuf>) {
        match self.0.inner.borrow().services.clone() {
            Some(services) => services.import_folders(folders, false),
            None => self.toast_error("Needs the app database (--db) to add music folders."),
        }
    }

    /// The engine's progress events for these pages.
    pub(super) fn library_event(&self, event: ServiceEvent) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let g = ui.global::<crate::Pages>();
        match event {
            ServiceEvent::Importing(on) => {
                self.0.inner.borrow_mut().flags.importing = on;
                g.set_importing(on);
            }
            ServiceEvent::UnavailableBusy { checking, removing } => {
                {
                    let mut inner = self.0.inner.borrow_mut();
                    inner.flags.checking = checking;
                    inner.flags.removing = removing;
                }
                g.set_unavailable_checking(checking);
                g.set_unavailable_removing(removing);
            }
            ServiceEvent::MusicFolderUnavailable => self.music_folder_dialog(),
            _ => {}
        }
    }

    // ------------------------------------------------------------ Unavailable

    /// What Remove All touches: everything except downloaded tracks (the download is the
    /// only copy left, and it's protected only while it's listed here) and those that are back.
    fn removable_unavailable(&self) -> Vec<(i64, Option<i64>)> {
        let inner = self.0.inner.borrow();
        inner
            .unavailable
            .iter()
            .filter(|e| !e.downloaded && e.restored_at.is_none())
            .map(|e| (e.track_id, e.playlist))
            .collect()
    }

    /// "Remove All…": asks first (`UnavailableView.confirmRemoveAll`).
    pub(super) fn remove_all_unavailable(&self) {
        if self.0.inner.borrow().flags.removing {
            return;
        }
        let removable = self.removable_unavailable();
        let (likes, total) = (removable.iter().filter(|e| e.1.is_none()).count(), removable.len());
        if total == 0 {
            return;
        }
        let kept = {
            let inner = self.0.inner.borrow();
            inner.unavailable.iter().filter(|e| e.restored_at.is_none()).count() - total
        };
        self.ask(Confirm::RemoveAllUnavailable { likes, playlists: total - likes, kept });
    }

    /// The confirmation was accepted.
    pub(super) fn remove_all_unavailable_confirmed(&self) {
        let Some(services) = self.0.inner.borrow().services.clone() else { return };
        services.remove_all_unavailable(self.removable_unavailable());
    }

    /// Opening Unavailable checks the playlists for dropped tracks (`UnavailableView.task`),
    /// at most every half minute.
    pub(super) fn unavailable_opened(&self) {
        const EVERY: std::time::Duration = std::time::Duration::from_secs(30);
        let due = {
            let mut inner = self.0.inner.borrow_mut();
            let due = inner.flags.drops_checked.is_none_or(|at| at.elapsed() >= EVERY);
            if due {
                inner.flags.drops_checked = Some(std::time::Instant::now());
            }
            due
        };
        if let Some(services) = self.services().filter(|_| due) {
            services.check_playlist_drops();
        }
    }

    /// "Check Now": a likes sync and the playlist-drop check.
    pub(super) fn check_unavailable(&self) {
        match self.0.inner.borrow().services.clone() {
            Some(services) => services.check_unavailable_now(),
            None => self.toast_error("Needs the app database (--db) to check."),
        }
    }

    /// The row menu's "Remove from Likes…" (asks) and "Dismiss" (a playlist notice).
    pub(super) fn remove_unavailable_entry(&self, index: usize) {
        let (track, playlist) = {
            let inner = self.0.inner.borrow();
            let Some(e) = inner.unavailable.get(index) else { return };
            // One that is back is liked and plays: only its notice goes.
            if e.restored_at.is_some() {
                if let Some(services) = inner.services.clone() {
                    services.dismiss_unavailable(e.track_id, e.playlist);
                }
                return;
            }
            (e.track_id, e.playlist)
        };
        match playlist {
            None => self.ask(Confirm::UnlikeUnavailable(track)),
            Some(_) => {
                if let Some(services) = self.0.inner.borrow().services.clone() {
                    services.dismiss_unavailable(track, playlist);
                } else {
                    self.0.inner.borrow_mut().unavailable.remove(index);
                    self.show();
                }
            }
        }
    }

    /// "Remove from Likes" confirmed.
    pub(super) fn unlike_unavailable_confirmed(&self, track: i64) {
        if let Some(services) = self.0.inner.borrow().services.clone() {
            services.unlike_unavailable(track);
        }
    }
}

impl Confirm {
    /// The Unavailable page's two questions (`UnavailableView`'s confirmation dialogs).
    pub(super) fn unavailable_info(&self) -> Option<crate::ConfirmInfo> {
        match self {
            Confirm::UnlikeUnavailable(_) => Some(crate::ConfirmInfo {
                title: s("Remove from your likes?"),
                message: s("It can't be played anymore, so this only tidies up your likes."),
                confirm: s("Remove from Likes"),
                cancel: s("Cancel"),
            }),
            Confirm::RemoveAllUnavailable { likes, playlists, kept } => {
                let (likes, playlists, kept) = (*likes, *playlists, *kept);
                let title = if likes > 0 {
                    format!("Unlike {}?", model::plural(likes, "unavailable track"))
                } else {
                    format!("Clear {}?", model::plural(playlists, "playlist notice"))
                };
                let mut message = String::new();
                if likes > 0 {
                    message.push_str(
                        "They're removed from your SoundCloud likes. This can't be undone, and SoundCloud no longer has them to like again. ",
                    );
                }
                if playlists > 0 {
                    message.push_str("Notices for tracks that left your playlists are cleared. ");
                }
                if kept > 0 {
                    message.push_str(&format!(
                        "{} stay{}: the download is the only copy left.",
                        model::plural(kept, "downloaded track"),
                        if kept == 1 { "s" } else { "" }
                    ));
                }
                Some(crate::ConfirmInfo {
                    title: s(title),
                    message: s(message.trim_end()),
                    confirm: s(if likes > 0 { "Unlike and Remove" } else { "Clear" }),
                    cancel: s("Cancel"),
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_all_asks_with_the_mac_apps_words() {
        let info = Confirm::RemoveAllUnavailable { likes: 3, playlists: 1, kept: 2 }.unavailable_info().unwrap();
        assert_eq!(info.title, "Unlike 3 unavailable tracks?");
        assert_eq!(info.confirm, "Unlike and Remove");
        assert_eq!(
            info.message,
            "They're removed from your SoundCloud likes. This can't be undone, and SoundCloud no longer has them to like again. Notices for tracks that left your playlists are cleared. 2 downloaded tracks stay: the download is the only copy left."
        );
        let info = Confirm::RemoveAllUnavailable { likes: 0, playlists: 1, kept: 1 }.unavailable_info().unwrap();
        assert_eq!((info.title.as_str(), info.confirm.as_str()), ("Clear 1 playlist notice?", "Clear"));
        assert_eq!(
            info.message,
            "Notices for tracks that left your playlists are cleared. 1 downloaded track stays: the download is the only copy left."
        );
        let info = Confirm::UnlikeUnavailable(5).unavailable_info().unwrap();
        assert_eq!(info.title, "Remove from your likes?");
        assert_eq!(info.confirm, "Remove from Likes");
    }
}
