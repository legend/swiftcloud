//! Home, Feed and a track's comments from the engine (HomeView, FeedView and TrackPage's
//! CommentsSection). The pages ask for their rows while building (`ask`), the services
//! fetch them off the UI thread, and the events land here: rows go into the `Library`
//! next to the fixture's, the page is built again.
//!
//! Home keeps its rows for 15 minutes (HomeMemo); the feed does too. A track's comments
//! are fetched on every visit older than 5 minutes (Swift makes a new loader per visit)
//! and again after a post or a delete. Feed and comments page by `next_href`: the feed
//! loads the next page when the scroll nears the end (the Slint timer sends
//! `feed-more`), comments through a button.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::*;
use crate::services::{CommentsPage, FeedPage, HomeData, PlaylistFetch};

const HOME_FRESH: Duration = Duration::from_secs(15 * 60);
const FEED_FRESH: Duration = Duration::from_secs(15 * 60);
const COMMENTS_FRESH: Duration = Duration::from_secs(5 * 60);

/// PagedLoader's state for one list.
#[derive(Default)]
pub(super) struct Paging {
    /// The cursor of the next page; None when there is none.
    pub(super) next: Option<String>,
    /// When the first page last landed (or failed): rows younger than this are reused.
    pub(super) at: Option<Instant>,
    pub(super) loading_first: bool,
    pub(super) failed_first: bool,
    loading_more: bool,
    failed_more: bool,
    /// Why the first page failed (the error state's text).
    pub(super) error: Option<String>,
}

impl Paging {
    /// The footer: 0 nothing more, 1 more (idle), 2 loading, 3 failed (Pages.feed-more).
    pub(super) fn more(&self) -> i32 {
        match (self.loading_more, self.failed_more, self.next.is_some()) {
            (true, ..) => 2,
            (_, true, _) => 3,
            (_, _, true) => 1,
            _ => 0,
        }
    }

    /// Back to "never loaded": the next build asks again (Refresh, Try Again).
    pub(super) fn forget(&mut self) {
        *self = Self::default();
    }

    /// Time for the first page: asks once, and again when `fresh` has passed.
    pub(super) fn due(&mut self, fresh: Duration) -> bool {
        if self.loading_first || self.at.is_some_and(|t| t.elapsed() < fresh) {
            return false;
        }
        self.loading_first = true;
        self.failed_first = false;
        true
    }

    pub(super) fn first_landed(&mut self, ok: bool, next: Option<String>) {
        self.loading_first = false;
        self.failed_first = !ok;
        self.at = Some(Instant::now());
        self.failed_more = false;
        self.loading_more = false;
        self.next = next;
    }

    pub(super) fn more_landed(&mut self, next: Result<Option<String>, ()>) {
        self.loading_more = false;
        match next {
            Ok(next) => {
                self.next = next;
                self.failed_more = false;
            }
            Err(()) => self.failed_more = true,
        }
    }

    /// Starts the next page; its cursor.
    pub(super) fn start_more(&mut self) -> Option<String> {
        if self.loading_more || self.loading_first {
            return None;
        }
        let next = self.next.clone()?;
        self.loading_more = true;
        self.failed_more = false;
        Some(next)
    }
}

/// What the three pages remember between builds.
#[derive(Default)]
pub(super) struct RemotePages {
    home: Paging,
    feed: Paging,
    comments: HashMap<i64, Paging>,
    /// The comment the composer replies to.
    replying: Option<i64>,
    /// Moves the focus to the composer (Pages.comment-focus).
    focus: i32,
    /// The text of the comment being posted, until it went through (CommentComposer's
    /// `draft`), and the track whose post is on its way.
    drafts: HashMap<i64, String>,
    posting: Option<i64>,
    /// Moves when the field must show its draft again (cleared, or kept after a failure).
    draft_token: i32,
    /// Playlists fetched in full this session (what is still missing then is unavailable).
    hydrated: HashSet<i64>,
    /// A card's play button waits for this playlist to arrive, then plays it.
    pub(super) play_when_loaded: Option<i64>,
    /// Track pages: the track itself (fetched by id, refreshed) and its related tracks
    /// (`detail.rs`).
    pub(super) tracks: HashMap<i64, Paging>,
    pub(super) related: HashMap<i64, Paging>,
    pub(super) related_ids: HashMap<i64, Vec<i64>>,
    /// The followings who liked a track (`detail.rs`), as the walk found them so far.
    pub(super) likers: HashMap<i64, Paging>,
    pub(super) liker_ids: HashMap<i64, Vec<i64>>,
    /// Profiles (`people.rs`), the followers / followings lists keyed by (user, followers),
    /// and the tab the profile page shows (what a `page-more` pages).
    pub(super) profiles: HashMap<i64, super::people::Profile>,
    pub(super) lists: HashMap<(i64, bool), super::people::UserList>,
    pub(super) profile_shown: usize,
    /// Search scopes by (query, scope) (`search.rs`).
    pub(super) searches: HashMap<(String, usize), super::search::ScopeList>,
}

impl RemotePages {
    /// A post starts (false: another is still on its way). The text stays as the draft
    /// until the post went through; so does the reply target.
    fn begin_post(&mut self, track: i64, text: &str) -> bool {
        if self.posting.is_some() {
            return false;
        }
        self.posting = Some(track);
        self.drafts.insert(track, text.to_string());
        true
    }

    /// The post ended. Posted: the draft and the reply target go. Failed: they stay, and
    /// the field shows the draft again.
    fn end_post(&mut self, track: i64, posted: bool) {
        self.posting = None;
        if posted {
            self.drafts.remove(&track);
            self.replying = None;
        }
        self.draft_token += 1;
    }

    /// A request that can't be made (no session): what asked for it stops waiting.
    pub(super) fn skip(&mut self, want: &Want) {
        match want {
            Want::Home => self.home.first_landed(true, None),
            Want::Feed => self.feed.first_landed(true, None),
            Want::Comments(id) => self.comments.entry(*id).or_default().first_landed(true, None),
            Want::Track(id, _) => self.tracks.entry(*id).or_default().first_landed(true, None),
            Want::Related(id) => self.related.entry(*id).or_default().first_landed(true, None),
            Want::Likers(id) => self.likers.entry(*id).or_default().first_landed(true, None),
            Want::Profile(_) | Want::ProfileTab(..) | Want::Users(..) => super::people::skip(self, want),
            Want::SearchScope(q, scope) => super::search::skip(self, q, *scope),
            Want::Search(_) | Want::Resolve(_) | Want::Chart(..) | Want::Playlist(..) => {}
        }
    }
}

/// The page is leaving its properties for the next one.
pub(super) fn reset(g: &crate::Pages) {
    g.set_feed_more(0);
    g.set_comments_more(0);
    g.set_comments_loading(false);
    g.set_comment_replying(SharedString::new());
    g.set_comment_at(false);
}

/// Home asks for its rows: the phase to show (1 loading, 2 failed, 0 rows or nothing to
/// wait for).
pub(super) fn home_phase(inner: &mut Inner, has_rows: bool) -> i32 {
    if inner.remote.home.due(HOME_FRESH) {
        inner.wanted.push(Want::Home);
    }
    phase(&inner.remote.home, has_rows)
}

/// The same for the feed.
pub(super) fn feed_phase(inner: &mut Inner, has_rows: bool) -> i32 {
    if inner.remote.feed.due(FEED_FRESH) {
        inner.wanted.push(Want::Feed);
    }
    phase(&inner.remote.feed, has_rows)
}

/// How many of a playlist's tracks the library doesn't hold: the ones its ids name that
/// aren't resolved, and the ones its count promises beyond the ids (a liked playlist comes
/// with none).
fn missing_tracks(lib: &model::Library, p: &model::Playlist) -> usize {
    let resolved = p.track_ids.iter().filter(|id| lib.track(**id).is_some()).count();
    p.count().saturating_sub(resolved)
}

/// A playlist page's tracks that aren't here yet: (footer state, how many). The footer is 0
/// when there is nothing to wait for, 2 while the full playlist loads, 3 when that failed
/// (Retry asks again). A playlist from Home, Search or a card carries only its first few
/// tracks (and a liked one none): the page asks for the rest once.
pub(super) fn playlist_more(inner: &mut Inner, lib: &model::Library, p: &model::Playlist) -> (i32, usize) {
    if !lib.remote || inner.remote.hydrated.contains(&p.id) {
        return (0, 0);
    }
    let missing = missing_tracks(lib, p);
    if missing == 0 {
        return (0, 0);
    }
    let want = Want::Playlist(p.id, p.urn.clone());
    match inner.fetches.get(&want.key()) {
        Some(Fetch::Failed) => (3, missing),
        Some(Fetch::Pending) => (2, missing),
        None => {
            inner.fetches.insert(want.key(), Fetch::Pending);
            inner.wanted.push(want);
            (2, missing)
        }
    }
}

/// A track page asks for its comments (no phase: the page shows without them).
pub(super) fn want_comments(inner: &mut Inner, track: i64) {
    if inner.remote.comments.entry(track).or_default().due(COMMENTS_FRESH) {
        inner.wanted.push(Want::Comments(track));
    }
}

pub(super) fn phase(p: &Paging, has_rows: bool) -> i32 {
    match (has_rows, p.loading_first, p.failed_first) {
        (true, ..) => 0,
        (_, true, _) => 1,
        (_, _, true) => 2,
        _ => 0,
    }
}

/// The paging footers, the composer's reply bar and prompt (`track`: the track page).
pub(super) fn props(inner: &Inner, st: &State, g: &crate::Pages, track: Option<i64>) {
    g.set_feed_more(inner.remote.feed.more());
    let Some(track) = track else { return };
    let p = inner.remote.comments.get(&track);
    g.set_comments_more(p.map_or(0, Paging::more));
    let has_rows = st.lib.comments.iter().any(|c| c.track_id == track);
    g.set_comments_loading(p.is_some_and(|p| p.loading_first) && !has_rows);
    let replying = inner.remote.replying.and_then(|id| st.lib.comments.iter().find(|c| c.id == id));
    g.set_comment_replying(s(replying
        .map_or(String::new(), |c| st.lib.user(c.user_id).map_or("comment".to_string(), |u| u.username.clone()))));
    g.set_comment_focus(inner.remote.focus);
    g.set_comment_draft(s(inner.remote.drafts.get(&track).cloned().unwrap_or_default()));
    g.set_comment_draft_token(inner.remote.draft_token);
    g.set_comment_posting(inner.remote.posting == Some(track));
    g.set_comment_at(st.lib.remote && replying.is_none() && st.current == Some(track));
}

impl Navigator {
    pub(super) fn showing(&self, kind: PageKind) -> bool {
        self.0.ui.upgrade().is_some_and(|ui| ui.global::<crate::Pages>().get_kind() == kind)
    }

    /// The footers and the composer after a state change that needs no new rows.
    fn paging_props(&self) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let (Ok(inner), Ok(st)) = (self.0.inner.try_borrow(), self.0.state.try_borrow()) else { return };
        props(&inner, &st, &ui.global::<crate::Pages>(), self.current_track());
    }

    pub(super) fn home_event(&self, result: Result<Box<HomeData>, String>) {
        let ok = result.is_ok();
        self.0.inner.borrow_mut().remote.home.first_landed(ok, None);
        match result {
            Ok(h) => {
                let mut st = self.0.state.borrow_mut();
                let r = &h.referenced;
                st.lib.absorb(&r.tracks, &r.users, &r.playlists);
                st.lib.home = model::Home { selections: h.selections, trending: h.trending };
            }
            Err(e) => log_failure("home", &e),
        }
        if self.showing(PageKind::Home) {
            self.show();
        }
    }

    pub(super) fn feed_event(&self, first: bool, result: Result<Box<FeedPage>, String>) {
        {
            let mut inner = self.0.inner.borrow_mut();
            let next = result.as_ref().map(|p| p.next.clone());
            match first {
                true => inner.remote.feed.first_landed(next.is_ok(), next.ok().flatten()),
                false => inner.remote.feed.more_landed(next.map_err(|_| ())),
            }
        }
        match result {
            Ok(page) => {
                let mut st = self.0.state.borrow_mut();
                let r = &page.referenced;
                st.lib.absorb(&r.tracks, &r.users, &r.playlists);
                if first {
                    st.lib.feed.clear();
                }
                st.lib.feed.extend(page.entries);
            }
            // The first page's failure is the page's error state; later ones the footer's.
            Err(e) => log_failure("feed", &e),
        }
        if self.showing(PageKind::Feed) {
            self.show();
        }
    }

    /// The play button of a playlist whose tracks aren't all here: fetch it, play it when
    /// it lands (`playlist_event`). False: nothing to wait for, play what is here.
    pub(super) fn load_before_playing(&self, id: i64) -> bool {
        let Some(services) = self.services() else { return false };
        let urn = {
            let mut inner = self.0.inner.borrow_mut();
            let st = self.0.state.borrow();
            let Some(p) = st.lib.playlist(id) else { return false };
            if inner.remote.hydrated.contains(&id) || missing_tracks(&st.lib, p) == 0 {
                return false;
            }
            inner.remote.play_when_loaded = Some(id);
            p.urn.clone()
        };
        services.playlist(id, urn);
        true
    }

    /// A playlist arrived in full (or didn't): the page shows its rows, a waiting play
    /// button plays.
    pub(super) fn playlist_event(&self, id: i64, result: Result<Box<PlaylistFetch>, String>) {
        let failed = result.is_err();
        let play = {
            let mut inner = self.0.inner.borrow_mut();
            let key = Want::Playlist(id, None).key();
            inner.fetches.remove(&key);
            if failed {
                inner.fetches.insert(key, Fetch::Failed);
            } else {
                inner.remote.hydrated.insert(id);
            }
            inner.remote.play_when_loaded.take_if(|p| *p == id)
        };
        match result {
            Ok(full) => {
                let mut st = self.0.state.borrow_mut();
                let r = &full.referenced;
                st.lib.absorb(&r.tracks, &r.users, &r.playlists);
                st.lib.refresh_playlist(&full.playlist);
            }
            Err(e) => {
                log_failure("playlist", &e);
                if play.is_some() {
                    self.toast_error(&format!("Couldn't load the playlist: {e}"));
                }
            }
        }
        let on_page = matches!(
            self.0.inner.borrow().router.page(),
            Page::Pushed(Route::Playlist(p)) | Page::Root(Section::Playlist(p)) if p == id
        );
        if on_page {
            self.show();
        }
        if let (Some(id), false) = (play, failed) {
            self.start_card(&format!("playlist:{id}"));
        }
    }

    /// Now Playing's waveform shows the playing track's timed comments (NowPlayingView
    /// loads them when it opens and when the track changes). `id`: the track the player
    /// just moved to, else the one it is on. Nothing happens while the view is closed.
    pub fn refresh_now_comments(&self, id: Option<i64>) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let g = ui.global::<crate::Pages>();
        if !g.get_show_now_playing() {
            return;
        }
        let (track, remote) = {
            let st = self.0.state.borrow();
            let id = id.or(st.current).or(st.lib.now_playing.as_ref().map(|n| n.track.id));
            (id.and_then(|id| st.lib.track(id)).cloned().filter(|t| !t.local), st.lib.remote)
        };
        let Some(track) = track else {
            g.set_np_comments(ModelRc::default());
            return;
        };
        // Skipped when SoundCloud says there are none (`commentCount ?? 1 > 0`).
        if remote && track.comments != Some(0) {
            let due = self.0.inner.borrow_mut().remote.comments.entry(track.id).or_default().due(COMMENTS_FRESH);
            if due {
                match self.services() {
                    Some(services) => services.comments(track.id, None),
                    None => self.0.inner.borrow_mut().remote.skip(&Want::Comments(track.id)),
                }
            }
        }
        let rows = {
            let mut inner = self.0.inner.borrow_mut();
            let st = self.0.state.borrow();
            build::wave_comments(&mut inner, &st, track.id)
        };
        g.set_np_comments(ModelRc::new(VecModel::from(rows)));
    }

    pub(super) fn comments_event(&self, track: i64, first: bool, result: Result<Box<CommentsPage>, String>) {
        {
            let mut inner = self.0.inner.borrow_mut();
            let p = inner.remote.comments.entry(track).or_default();
            let next = result.as_ref().map(|c| c.next.clone());
            match first {
                true => p.first_landed(next.is_ok(), next.ok().flatten()),
                false => p.more_landed(next.map_err(|_| ())),
            }
        }
        match result {
            Ok(page) => {
                let mut st = self.0.state.borrow_mut();
                let r = &page.referenced;
                st.lib.absorb(&r.tracks, &r.users, &r.playlists);
                if first {
                    st.lib.comments.retain(|c| c.track_id != track);
                }
                st.lib.comments.extend(page.comments);
                st.lib.thread_comments(track);
            }
            Err(e) if first => self.toast_error(&format!("Couldn't load comments: {e}")),
            Err(e) => log_failure("comments", &e),
        }
        if self.current_track() == Some(track) {
            self.show();
        }
        self.refresh_now_comments(None);
    }

    /// The toolbar's Refresh button: on Home and the feed when the engine can fetch them,
    /// and greyed while the first page is on its way (HomeView disables it while loading).
    pub(super) fn refresh_props(&self, g: &crate::Pages, kind: PageKind) {
        let engine = self.services().is_some();
        let inner = self.0.inner.borrow();
        let (shown, busy) = match kind {
            PageKind::Home => (true, inner.remote.home.loading_first),
            PageKind::Feed => (true, inner.remote.feed.loading_first),
            _ => (false, false),
        };
        g.set_refresh_shown(shown && engine);
        g.set_refresh_busy(busy);
    }

    /// Refresh / Try Again on Home or the feed: the next build fetches again, keeping
    /// the rows on screen until the new ones land.
    pub(super) fn retry_remote(&self) {
        let mut inner = self.0.inner.borrow_mut();
        // A failed Search or Chart asks again too.
        inner.fetches.retain(|_, f| *f != Fetch::Failed);
        super::detail::forget_failed(&mut inner);
        super::people::forget_failed(&mut inner);
        super::search::forget_failed(&mut inner);
        if self.showing(PageKind::Home) {
            inner.remote.home.forget();
        } else if self.showing(PageKind::Feed) {
            inner.remote.feed.forget();
        }
    }

    /// A different account (or none): what the pages held belonged to the other one.
    pub(super) fn forget_remote(&self) {
        self.0.inner.borrow_mut().remote = RemotePages::default();
        let mut st = self.0.state.borrow_mut();
        st.lib.home = model::Home::default();
        st.lib.feed.clear();
        st.lib.comments.clear();
    }

    /// The page buttons that are the engine's. False: not one of these (or nothing to
    /// talk to: the fixture build says "not in this build yet").
    pub(super) fn remote_action(&self, name: &str, arg: &str) -> bool {
        if !matches!(
            name,
            "feed-more" | "comments-more" | "comment" | "reply" | "reply-cancel" | "delete-comment" | "seek-comment"
        ) {
            return false;
        }
        let Some(services) = self.services() else { return false };
        match name {
            "feed-more" => {
                let next = self.0.inner.borrow_mut().remote.feed.start_more();
                if let Some(next) = next {
                    services.feed(Some(next));
                    self.paging_props();
                }
            }
            "comments-more" => {
                let Some(track) = self.current_track() else { return true };
                let next = self.0.inner.borrow_mut().remote.comments.entry(track).or_default().start_more();
                if let Some(next) = next {
                    services.comments(track, Some(next));
                    self.paging_props();
                }
            }
            "comment" => self.post_comment(&services, arg),
            "reply" => {
                if let Ok(id) = arg.parse() {
                    let mut inner = self.0.inner.borrow_mut();
                    inner.remote.replying = Some(id);
                    inner.remote.focus += 1;
                    drop(inner);
                    self.paging_props();
                }
            }
            "reply-cancel" => {
                self.0.inner.borrow_mut().remote.replying = None;
                self.paging_props();
            }
            "delete-comment" => {
                if let (Some(track), Ok(id)) = (self.current_track(), arg.parse()) {
                    services.delete_comment(track, id);
                }
            }
            _ => {
                if let Ok(ms) = arg.parse() {
                    self.seek_comment(ms);
                }
            }
        }
        true
    }

    /// The player's position in the track, when this track is the one playing (ms).
    fn playhead_ms(&self, track: i64) -> Option<i64> {
        if self.0.state.borrow().current != Some(track) {
            return None;
        }
        let mut ms = None;
        self.act(|t| {
            ms = Some((t.position * 1000.0) as i64);
            vec![]
        });
        ms
    }

    /// CommentComposer.post: a reply goes to the parent's position with its @handle; a
    /// new comment is pinned to the playhead when this track is playing.
    fn post_comment(&self, services: &Arc<Services>, text: &str) {
        let body = text.trim();
        let Some(track) = self.current_track().filter(|_| !body.is_empty()) else { return };
        let reply = {
            let inner = self.0.inner.borrow();
            let st = self.0.state.borrow();
            inner.remote.replying.and_then(|id| st.lib.comments.iter().find(|c| c.id == id)).map(|parent| {
                let handle = st.lib.user(parent.user_id).map(|u| u.handle.trim_start_matches('@').to_string());
                (handle.unwrap_or_default(), parent.at_ms)
            })
        };
        let at_ms = if reply.is_none() { self.playhead_ms(track) } else { None };
        // One post at a time (the send button waits).
        if !self.0.inner.borrow_mut().remote.begin_post(track, text) {
            return;
        }
        services.post_comment(track, body.to_string(), at_ms, reply);
        self.paging_props();
    }

    /// The post ended. Posted: the composer is empty again and the reply bar goes away.
    /// Failed: the text stays (put back into the field) so it can be sent again.
    pub(super) fn comment_done(&self, track: i64, posted: bool) {
        self.0.inner.borrow_mut().remote.end_post(track, posted);
        self.paging_props();
    }

    /// A timestamp link: seek there when this track is playing, else play it and seek
    /// once it has started (Swift waits half a second).
    fn seek_comment(&self, ms: i64) {
        let Some(track) = self.current_track() else { return };
        let target = ms as f64 / 1000.0;
        let seek = {
            let this = self.clone();
            move || this.act(|t| t.seek_by(target - t.position))
        };
        if self.0.state.borrow().current == Some(track) {
            return seek();
        }
        let Some(t) = self.0.state.borrow().lib.track(track).cloned() else { return };
        self.play_tracks(vec![t.clone()], Some(0), None, &format!("track:{track}"), &t.title);
        slint::Timer::single_shot(Duration::from_millis(500), seek);
    }
}

fn log_failure(what: &str, e: &str) {
    swiftcloud_core::diag!("[{what}] {e}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_page_is_asked_once_until_it_is_stale() {
        let mut p = Paging::default();
        assert!(p.due(FEED_FRESH), "never loaded");
        assert!(!p.due(FEED_FRESH), "already on its way");
        assert_eq!(phase(&p, false), 1);
        assert_eq!(phase(&p, true), 0, "rows on screen: no loading state");
        p.first_landed(true, Some("cursor".into()));
        assert!(!p.due(FEED_FRESH), "fresh");
        assert!(p.due(Duration::ZERO), "stale");
        p.first_landed(false, None);
        assert_eq!((phase(&p, false), phase(&p, true)), (2, 0), "failed: the error state only without rows");
        assert!(!p.due(FEED_FRESH), "a failure isn't retried until Try Again or it goes stale");
        p.forget();
        assert!(p.due(FEED_FRESH), "Try Again asks again");
    }

    #[test]
    fn later_pages_follow_the_cursor_and_report_failures_in_the_footer() {
        let mut p = Paging::default();
        assert!(p.start_more().is_none(), "no cursor, no page");
        p.first_landed(true, Some("c1".into()));
        assert_eq!(p.more(), 1);
        assert_eq!(p.start_more().as_deref(), Some("c1"));
        assert_eq!(p.more(), 2);
        assert!(p.start_more().is_none(), "one page at a time");
        p.more_landed(Err(()));
        assert_eq!(p.more(), 3, "failed: Retry in the footer");
        assert_eq!(p.start_more().as_deref(), Some("c1"), "Retry asks for the same page");
        p.more_landed(Ok(None));
        assert_eq!(p.more(), 0, "the last page");
    }

    #[test]
    fn a_failed_post_keeps_the_text_and_the_reply_target() {
        let mut r = RemotePages { replying: Some(7), ..Default::default() };
        assert!(r.begin_post(1, "  hello "));
        assert!(!r.begin_post(2, "other"), "one post at a time");
        let token = r.draft_token;
        r.end_post(1, false);
        assert_eq!(r.drafts.get(&1).map(String::as_str), Some("  hello "), "raw text, as typed");
        assert_eq!((r.replying, r.posting), (Some(7), None));
        assert!(r.draft_token > token, "the field shows the draft again");
        assert!(r.begin_post(1, "hello"), "can be sent again");
        r.end_post(1, true);
        assert!(r.drafts.is_empty());
        assert_eq!(r.replying, None);
    }

    #[test]
    fn a_playlist_is_missing_what_its_ids_and_count_promise() {
        let track = |id| model::Track { id, title: format!("T{id}"), ..Default::default() };
        let playlist = |ids: &[i64], count| model::Playlist {
            id: 9,
            title: "P".into(),
            track_ids: ids.to_vec(),
            track_count: Some(count),
            ..Default::default()
        };
        let mut lib = model::Library::empty();
        lib.catalog = vec![track(1), track(2)];
        let lib = lib.prepare();
        // Five ids, two of them here: three missing.
        assert_eq!(missing_tracks(&lib, &playlist(&[1, 2, 3, 4, 5], 5)), 3);
        // A liked playlist: a count and no ids at all.
        assert_eq!(missing_tracks(&lib, &playlist(&[], 12)), 12);
        // Everything here, or the count has nothing more to promise.
        assert_eq!(missing_tracks(&lib, &playlist(&[1, 2], 2)), 0);
        assert_eq!(missing_tracks(&lib, &playlist(&[], 0)), 0);
    }

    #[test]
    fn a_whole_playlist_replaces_the_partial_copy_wherever_it_is_held() {
        let partial = model::Playlist {
            id: 7,
            title: "Mix".into(),
            track_ids: vec![1, 2, 3],
            track_count: Some(3),
            ..Default::default()
        };
        let mut lib = model::Library::empty();
        lib.catalog_playlists = vec![partial];
        let mut lib = lib.prepare();
        let whole = model::Playlist {
            id: 7,
            title: "Mix".into(),
            track_ids: (1..=40).collect(),
            track_count: Some(40),
            likes: Some(12),
            urn: Some("soundcloud:playlists:7".into()),
            ..Default::default()
        };
        lib.refresh_playlist(&whole);
        let held = lib.playlist(7).unwrap();
        assert_eq!((held.track_ids.len(), held.count(), held.likes), (40, 40, Some(12)));
        assert_eq!(held.urn.as_deref(), Some("soundcloud:playlists:7"));
        // One it didn't know is added.
        lib.refresh_playlist(&model::Playlist { id: 8, title: "New".into(), ..Default::default() });
        assert!(lib.playlist(8).is_some());
    }

    #[test]
    fn signed_out_requests_stop_waiting() {
        let mut r = RemotePages::default();
        assert!(r.home.due(HOME_FRESH) && r.comments.entry(9).or_default().due(COMMENTS_FRESH));
        r.skip(&Want::Home);
        r.skip(&Want::Comments(9));
        assert_eq!(phase(&r.home, false), 0);
        assert!(!r.comments[&9].loading_first);
    }
}
