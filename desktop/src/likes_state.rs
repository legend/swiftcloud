//! What Liked Tracks shows besides its list (`LikesView.body`): signed out, the first sync,
//! nothing liked yet (with the last sync's error), and the header's "Syncing…". The words
//! are the Mac app's; the sync's running state comes from the engine's
//! `LikesLibrary::with_sync_observer` (`isRefreshing`, `lastError`, `isLoaded`).

use swiftcloud_core::sync::LikesSync;

/// `LikesLibrary.isRefreshing` / `lastError` / `isLoaded`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LikesStatus {
    /// A full sync is running.
    pub syncing: bool,
    /// How the last sync failed (cleared by the next one that works).
    pub error: Option<String>,
    /// The first sync (or the cache read) has finished: before that an empty list means
    /// "not here yet", not "nothing liked".
    pub loaded: bool,
}

impl Default for LikesStatus {
    fn default() -> Self {
        LikesStatus { syncing: false, error: None, loaded: true }
    }
}

impl LikesStatus {
    /// The launch sync (or a sign-in's) hasn't started yet.
    pub fn pending() -> Self {
        LikesStatus { loaded: false, ..Self::default() }
    }

    pub fn apply(&mut self, event: &LikesSync) {
        match event {
            LikesSync::Started => self.syncing = true,
            LikesSync::Finished(error) => {
                self.syncing = false;
                self.loaded = true;
                self.error = error.clone();
            }
        }
    }

    /// `LikesLibrary.reset`: another account's likes are on their way.
    pub fn reset(&mut self) {
        *self = Self::pending();
    }
}

/// The page body of Liked Tracks.
#[derive(Debug, PartialEq, Eq)]
pub enum LikesView {
    /// The list, with its header.
    List,
    /// `EmptyStateView` "Your likes live here" with the Sign In button.
    SignedOut,
    /// `LoadingView` while the first sync runs.
    Loading,
    /// `EmptyStateView` "No liked tracks yet"; the message is the last error when there is one.
    Empty { message: String },
}

pub const LOADING_LABEL: &str = "Syncing your likes… this only takes a while the first time.";
pub const NO_LIKES_MESSAGE: &str = "Tap ♥ on anything you hear and it shows up here.";

/// The body for a list of `tracks` likes, in the order `LikesView.body` asks.
pub fn view(signed_in: bool, tracks: usize, status: &LikesStatus) -> LikesView {
    if !signed_in && tracks == 0 {
        LikesView::SignedOut
    } else if tracks == 0 && (status.syncing || !status.loaded) {
        LikesView::Loading
    } else if tracks == 0 {
        LikesView::Empty { message: status.error.clone().unwrap_or_else(|| NO_LIKES_MESSAGE.to_string()) }
    } else {
        LikesView::List
    }
}

/// The header's subtitle: "1,284 tracks · Synced 5 min. ago", or "… · Syncing…" while a
/// sync runs (`synced` is the age text; empty when never).
pub fn subtitle(count: &str, synced: &str, status: &LikesStatus) -> String {
    let mut parts = vec![count];
    if status.syncing {
        parts.push("Syncing…");
    } else if !synced.is_empty() {
        parts.push(synced);
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(syncing: bool, loaded: bool, error: Option<&str>) -> LikesStatus {
        LikesStatus { syncing, loaded, error: error.map(str::to_string) }
    }

    #[test]
    fn signed_out_with_no_likes_asks_to_sign_in_before_anything_else() {
        assert_eq!(view(false, 0, &status(true, false, Some("boom"))), LikesView::SignedOut);
        // Cached likes of a signed-out app still list.
        assert_eq!(view(false, 3, &LikesStatus::default()), LikesView::List);
    }

    #[test]
    fn the_first_sync_shows_the_loading_view_until_it_ends() {
        assert_eq!(view(true, 0, &status(false, false, None)), LikesView::Loading, "nothing read yet");
        assert_eq!(view(true, 0, &status(true, true, None)), LikesView::Loading, "syncing");
        assert_eq!(view(true, 5, &status(true, false, None)), LikesView::List, "cached likes show while syncing");
    }

    #[test]
    fn nothing_liked_says_so_or_says_why_the_sync_failed() {
        assert_eq!(
            view(true, 0, &LikesStatus::default()),
            LikesView::Empty { message: "Tap ♥ on anything you hear and it shows up here.".into() }
        );
        assert_eq!(
            view(true, 0, &status(false, true, Some("Couldn't reach SoundCloud."))),
            LikesView::Empty { message: "Couldn't reach SoundCloud.".into() }
        );
    }

    #[test]
    fn engine_events_drive_the_status() {
        let mut s = LikesStatus::pending();
        s.apply(&LikesSync::Started);
        assert_eq!((s.syncing, s.loaded), (true, false));
        s.apply(&LikesSync::Finished(Some("HTTP 401".into())));
        assert_eq!(s, status(false, true, Some("HTTP 401")));
        s.apply(&LikesSync::Started);
        s.apply(&LikesSync::Finished(None));
        assert_eq!(s, LikesStatus::default(), "a sync that works clears the error");
        s.reset();
        assert_eq!(s, LikesStatus::pending());
    }

    #[test]
    fn the_subtitle_says_syncing_instead_of_the_age() {
        let idle = LikesStatus::default();
        assert_eq!(subtitle("12 tracks", "Synced 5 min. ago", &idle), "12 tracks · Synced 5 min. ago");
        assert_eq!(subtitle("12 tracks", "", &idle), "12 tracks");
        assert_eq!(subtitle("12 tracks", "Synced 5 min. ago", &status(true, true, None)), "12 tracks · Syncing…");
        assert_eq!(subtitle("0 tracks", "", &status(true, false, None)), "0 tracks · Syncing…");
    }
}
