//! Follow and repost (`AppModel.toggleFollow`, `toggleRepost`): the button changes at
//! once, the engine writes through its `FollowLibrary` / `RepostLibrary` on the official
//! API, and a failure puts the state back with the toast. Swift's words: "Following X",
//! "Unfollowed X", "Reposted “title”", "Removed repost", and "Sign in to follow artists."
//! / "Sign in to repost." without a session.
//!
//! The sets the pages read are the engine's (`ServiceEvent::Social` after the launch
//! sync, seeded from the cache so the buttons are right before the network answers).
//! Without the engine (the fixture build) the buttons only change the window.

use super::*;
use crate::services::Social;

impl Navigator {
    /// Follow / unfollow `id` (the profile button, a user card's menu).
    pub(super) fn follow_user(&self, id: i64) {
        let follow = !self.0.inner.borrow().following.contains(&id);
        if self.0.inner.borrow().services.is_some() {
            let Some(services) = self.writes("follow artists") else { return };
            let name = self.0.state.borrow().lib.user(id).map(|u| u.username.clone()).unwrap_or_default();
            self.set_following(id, follow);
            services.set_follow(id, name, follow);
        } else {
            self.set_following(id, follow);
        }
    }

    /// The window's idea of "following": the profile button, the Following page.
    pub(super) fn set_following(&self, id: i64, following: bool) {
        {
            let mut inner = self.0.inner.borrow_mut();
            if following {
                inner.following.insert(id);
            } else {
                inner.following.remove(&id);
            }
        }
        self.show();
    }

    /// Repost / remove the repost of a track (the track page, a row menu, a feed card,
    /// Now Playing). Local files can't be reposted.
    pub(super) fn repost_track(&self, id: i64) {
        let Some(track) = self.0.state.borrow().lib.track(id).cloned().filter(|t| !t.local) else { return };
        let reposted = !self.0.state.borrow().reposted.contains(&id);
        if self.0.inner.borrow().services.is_some() {
            let Some(services) = self.writes("repost") else { return };
            self.set_reposted(id, reposted);
            services.set_repost(id, false, track.title, reposted);
        } else {
            self.set_reposted(id, reposted);
            self.toast(&repost_words(reposted, &track.title));
        }
    }

    /// The same for a playlist or album (its menu, its page's ⋯ menu).
    pub(super) fn repost_playlist(&self, id: i64) {
        let Some(title) = self.0.state.borrow().lib.playlist(id).map(|p| p.title.clone()) else { return };
        let reposted = !self.0.inner.borrow().reposted_playlists.contains(&id);
        if self.0.inner.borrow().services.is_some() {
            let Some(services) = self.writes("repost") else { return };
            self.set_playlist_reposted(id, reposted);
            services.set_repost(id, true, title, reposted);
        } else {
            self.set_playlist_reposted(id, reposted);
            self.toast(&repost_words(reposted, &title));
        }
    }

    /// The window's idea of "reposted" for a track: menus, the page's button, the feed
    /// card, Now Playing and Liked Tracks' row menu.
    pub(super) fn set_reposted(&self, id: i64, reposted: bool) {
        let now_playing = {
            let mut st = self.0.state.borrow_mut();
            if reposted {
                st.reposted.insert(id);
            } else {
                st.reposted.remove(&id);
            }
            st.current == Some(id)
        };
        self.refresh_like_rows(id);
        if now_playing {
            if let Some(ui) = self.0.ui.upgrade() {
                let mut now = ui.get_now();
                now.reposted = reposted;
                ui.set_now(now);
            }
        }
        self.show();
    }

    pub(super) fn set_playlist_reposted(&self, id: i64, reposted: bool) {
        {
            let mut inner = self.0.inner.borrow_mut();
            if reposted {
                inner.reposted_playlists.insert(id);
            } else {
                inner.reposted_playlists.remove(&id);
            }
        }
        self.show();
    }

    /// Now Playing's button: the playing track (or the restored one).
    pub(super) fn repost_now(&self) {
        let id = {
            let st = self.0.state.borrow();
            st.current.or(st.lib.now_playing.as_ref().map(|n| n.track.id))
        };
        if let Some(id) = id {
            self.repost_track(id);
        }
    }

    /// The engine's follow and repost sets (the launch sync, a sign-in, a sign-out).
    pub(super) fn social_changed(&self, social: Social) {
        {
            let mut inner = self.0.inner.borrow_mut();
            inner.following = social.following;
            inner.reposted_playlists = social.playlist_reposts;
        }
        let tracks = social.track_reposts;
        let changed: Vec<i64> = {
            let mut st = self.0.state.borrow_mut();
            let diff = st.reposted.symmetric_difference(&tracks).copied().collect();
            st.reposted = tracks;
            diff
        };
        for id in changed {
            self.refresh_like_rows(id);
        }
        self.show();
    }

    /// A follow the engine refused: back to what it was.
    pub(super) fn follow_failed(&self, id: i64, following: bool) {
        self.set_following(id, following);
    }

    /// A repost the engine refused.
    pub(super) fn repost_failed(&self, id: i64, playlist: bool, reposted: bool) {
        if playlist {
            self.set_playlist_reposted(id, reposted);
        } else {
            self.set_reposted(id, reposted);
        }
    }
}

/// `AppModel.toggleRepost`'s toast.
pub(super) fn repost_words(reposted: bool, title: &str) -> String {
    if reposted {
        format!("Reposted “{title}”")
    } else {
        "Removed repost".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_toasts_use_the_mac_apps_words() {
        assert_eq!(repost_words(true, "Night Drive"), "Reposted “Night Drive”");
        assert_eq!(repost_words(false, "Night Drive"), "Removed repost");
    }
}
