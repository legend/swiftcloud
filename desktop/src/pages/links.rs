//! Copy and open: the clipboard (Copy Link, Copy Track ID, a comment's Copy Text) and the
//! browser (Open on SoundCloud), `AppModel.copyLink` / `openInBrowser` and the menus that
//! call them. Copy Link says "Link copied" and does nothing for a page without an address;
//! Copy Track ID and Copy Text are silent, like the Mac app.

use super::*;
use crate::system;

impl Navigator {
    /// `AppModel.copyLink`.
    pub(super) fn copy_link(&self, url: Option<String>) {
        let Some(url) = url else { return };
        // A link that opens in SwiftCloud, when Settings says so (`applinks`).
        let url = crate::applinks::copied(&url);
        if self.copy_plain(&url) {
            self.toast("Link copied");
        }
    }

    /// Put `text` on the clipboard; a refusal is a red toast. True: it is there.
    pub(super) fn copy_plain(&self, text: &str) -> bool {
        match system::copy_text(text) {
            Ok(()) => true,
            Err(e) => {
                self.toast_error(&format!("Couldn't copy: {e}"));
                false
            }
        }
    }

    /// A soundcloud.com address from a `swiftcloud://open` link: opened as a pasted one.
    pub fn open_soundcloud_link(&self, url: &str) {
        self.search(url);
        if let Some(ui) = self.0.ui.upgrade() {
            crate::raise(&ui);
        }
    }

    /// `AppModel.openInBrowser`.
    pub(super) fn open_link(&self, url: Option<String>) {
        let Some(url) = url else { return };
        if let Err(e) = crate::signin::open_browser(&url) {
            self.toast_error(&format!("Couldn't open the browser: {e}"));
        }
    }

    pub(super) fn track_link(&self, id: i64) -> Option<String> {
        self.0.state.borrow().lib.track(id).and_then(|t| t.permalink.clone())
    }

    pub(super) fn user_link(&self, id: i64) -> Option<String> {
        self.0.state.borrow().lib.user(id).and_then(|u| u.permalink.clone())
    }

    pub(super) fn playlist_link(&self, id: i64) -> Option<String> {
        self.0.state.borrow().lib.playlist(id).and_then(|p| p.permalink.clone())
    }

    /// The comment `id` of the open track page.
    fn comment(&self, id: i64) -> Option<model::Comment> {
        self.0.state.borrow().lib.comments.iter().find(|c| c.id == id).cloned()
    }

    pub(super) fn comment_body(&self, id: i64) -> Option<String> {
        self.comment(id).map(|c| c.body)
    }

    /// Only your own comments offer Delete (`isMine`).
    pub(super) fn comment_is_mine(&self, id: i64) -> bool {
        let me = self.0.state.borrow().lib.account.as_ref().and_then(|a| a.user_id);
        me.is_some() && self.comment(id).is_some_and(|c| Some(c.user_id) == me)
    }

    /// A comment's heart (TrackPage.toggleLike). Liking needs a browser's DataDome
    /// cookie (see `Services::set_comment_like`), so in isolated mode the click says so
    /// and nothing flips — the heart keeps showing the account's real state and count.
    pub(super) fn like_comment(&self, id: i64) {
        let Some(_services) = self.services() else { return };
        let Some(_track) = self.current_track() else { return };
        let _ = id;
        if let Some(p) = self.player() {
            p.show_info_toast_action("Liking comments only works on soundcloud.com right now.", "Open on SoundCloud");
        }
    }

    /// Carry out a header menu's link entry for the page being shown.
    pub(super) fn page_link_act(&self, what: LinkAct) {
        let page = self.0.inner.borrow().router.page();
        let url = match page {
            Page::Pushed(Route::Track(id)) => self.track_link(id),
            Page::Pushed(Route::User(id)) => self.user_link(id),
            Page::Root(Section::Profile) => {
                let me = self.0.state.borrow().lib.account.as_ref().and_then(|a| a.user_id);
                me.and_then(|id| self.user_link(id))
            }
            Page::Pushed(Route::Playlist(id)) | Page::Root(Section::Playlist(id)) => self.playlist_link(id),
            _ => None,
        };
        match what {
            LinkAct::Copy => self.copy_link(url),
            LinkAct::Open => self.open_link(url),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LinkAct {
    Copy,
    Open,
}

/// What entry `entry` of a page header's "⋯" menu is, when it is one of the link entries
/// (the menus are in detail.slint: the user's, a playlist's, an own playlist's without Open on
/// SoundCloud; a track page's is the full track menu, built in Rust).
pub(super) fn link_entry(kind: PageKind, entry: i32, own_playlist: bool) -> Option<LinkAct> {
    let (copy, open) = match kind {
        PageKind::User | PageKind::Profile => (0, Some(1)),
        PageKind::Playlist if own_playlist => (4, None),
        PageKind::Playlist => (3, Some(4)),
        _ => return None,
    };
    if entry == copy {
        Some(LinkAct::Copy)
    } else if Some(entry) == open {
        Some(LinkAct::Open)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_menus_name_their_link_entries() {
        use LinkAct::*;
        assert_eq!(link_entry(PageKind::Track, 4, false), None, "the track page has the track menu");
        assert_eq!(link_entry(PageKind::User, 0, false), Some(Copy));
        assert_eq!(link_entry(PageKind::User, 1, false), Some(Open));
        assert_eq!(link_entry(PageKind::Playlist, 3, false), Some(Copy));
        assert_eq!(link_entry(PageKind::Playlist, 4, false), Some(Open));
        assert_eq!(link_entry(PageKind::Playlist, 4, true), Some(Copy));
        assert_eq!(link_entry(PageKind::Playlist, 5, true), None, "Delete Playlist…");
        assert_eq!(link_entry(PageKind::Likes, 0, false), None);
        // The entries these indices count are the ones detail.slint draws.
        let src = include_str!("../../ui/pages/detail.slint");
        for entries in [
            r#"["Copy Link", "Open on SoundCloud"]"#,
            r#""Play Next", "Add to Queue", Pages.hero.reposted ? "Remove Repost" : "Repost", "Copy Link", "Open on SoundCloud"]"#,
            r#""Play Next", "Add to Queue", "Copy Link", Pages.hero.kind == "ALBUM" ? "Delete Album…" : "Delete Playlist…"]"#,
        ] {
            assert!(src.contains(entries), "{entries}");
        }
    }
}
