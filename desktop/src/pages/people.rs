//! Profiles and user lists from the engine (ProfileView, UserListView, FollowingView):
//! the profile's user, popular tracks and "Fans Also Like", its paged tabs (Tracks,
//! Albums, Playlists, Reposts, Likes), and the Followers / Following pages with the
//! Following page's server paging.
//!
//! The pages ask while they are built (`profile_load`, `tab_view`, `list_view`), the
//! services fetch off the UI thread, and the events land here: rows go into the
//! `Library` (so cards, rows and the player resolve them) and the ids into the page's
//! state, the page is built again. Each list pages by `next_href` (PagedLoader): the next
//! page is asked for when the scroll nears the end (the Slint timer sends `page-more`).

use std::time::Duration;

use super::feed::{phase, Paging};
use super::*;
use swiftcloud_core::profile_edit::Link;

use crate::services::{IdsPage, ProfileData};

/// `catalog.user(id:maxAge: 60)`.
const PROFILE_FRESH: Duration = Duration::from_secs(60);
/// A tab keeps its rows while its page is revisited within this (Swift makes a new loader
/// per visit; the cache makes the repeat cheap).
const LIST_FRESH: Duration = Duration::from_secs(5 * 60);

/// The profile tabs that page (chip indices 1 Tracks … 5 Likes).
pub(super) const TABS: usize = 5;

/// One tab's PagedLoader: its ids (tracks, or playlists for Albums and Playlists).
#[derive(Default)]
pub(super) struct Tab {
    paging: Paging,
    ids: Vec<i64>,
}

/// What ProfileView holds for a user.
#[derive(Default)]
pub(super) struct Profile {
    load: Paging,
    popular: Vec<i64>,
    related: Vec<i64>,
    links: Vec<Link>,
    tabs: [Tab; TABS],
}

impl Profile {
    pub(super) fn forget_load(&mut self) {
        self.load.forget();
    }

    /// The Popular and Tracks lists are asked for again (what they show stays until then).
    pub(super) fn forget_tracks(&mut self) {
        self.load.forget();
        self.tabs[0].paging.forget();
    }

    pub(super) fn set_links(&mut self, links: Vec<Link>) {
        self.links = links;
    }

    pub(super) fn drop_track(&mut self, id: i64) {
        self.popular.retain(|t| *t != id);
        self.tabs[0].ids.retain(|t| *t != id);
    }
}

/// Followers or followings of a user.
#[derive(Default)]
pub(super) struct UserList {
    paging: Paging,
    ids: Vec<i64>,
}

/// What a page shows of one of its lists.
#[derive(Default)]
pub(super) struct ListView {
    pub ids: Vec<i64>,
    /// The first page is on its way.
    pub loading: bool,
    /// The first page failed: why.
    pub error: Option<String>,
    /// The list has been asked for and answered (rows or none).
    pub loaded: bool,
    /// The footer (`Paging::more`): 0 nothing more, 1 more, 2 loading, 3 failed.
    pub more: i32,
    /// Why a later page failed (the footer's text).
    pub more_error: Option<String>,
}

impl ListView {
    pub(super) fn of(paging: &Paging, ids: &[i64]) -> Self {
        ListView {
            ids: ids.to_vec(),
            loading: paging.loading_first,
            error: paging.failed_first.then(|| paging.error.clone().unwrap_or_default()),
            loaded: paging.at.is_some() && !paging.loading_first,
            more: paging.more(),
            more_error: (paging.more() == 3).then(|| paging.error.clone().unwrap_or_default()),
        }
    }

    /// The footer to show: the first page's spinner counts too.
    pub fn footer(&self) -> i32 {
        if self.loading && self.ids.is_empty() {
            2
        } else {
            self.more
        }
    }
}

/// A profile page asks for its user, popular tracks and related artists: the phase to show
/// while there is no user to show (1 loading, 2 failed, 0 not waiting) and the error's
/// text.
pub(super) fn profile_load(inner: &mut Inner, id: i64) -> (i32, String) {
    let p = inner.remote.profiles.entry(id).or_default();
    if p.load.due(PROFILE_FRESH) {
        inner.wanted.push(Want::Profile(id));
    }
    let p = &inner.remote.profiles[&id];
    (phase(&p.load, false), p.load.error.clone().unwrap_or_else(|| "SoundCloud didn't respond.".into()))
}

/// The popular tracks, the related artists and whether the profile has loaded.
pub(super) fn profile_parts(inner: &Inner, id: i64) -> (Vec<i64>, Vec<i64>, bool) {
    match inner.remote.profiles.get(&id) {
        Some(p) => (p.popular.clone(), p.related.clone(), p.load.at.is_some() && !p.load.failed_first),
        None => (Vec::new(), Vec::new(), false),
    }
}

/// The profile's links as its header shows them: a title, the address, whether it is a mail
/// one. Only those that can be opened, and no more than fit the header.
pub(super) fn profile_links(inner: &Inner, id: i64) -> Vec<(String, String, bool)> {
    const MOST: usize = 12;
    let Some(p) = inner.remote.profiles.get(&id) else { return Vec::new() };
    p.links
        .iter()
        .filter_map(|l| {
            let mail = !l.url.contains("://") && l.url.contains('@');
            let url = match mail && !l.url.starts_with("mailto:") {
                true => format!("mailto:{}", l.url.trim()),
                false => l.url.trim().to_string(),
            };
            let url = crate::markdown::safe_link(&url)?;
            let host = url.split("://").last().and_then(|r| r.split('/').next()).unwrap_or("");
            let host = host.trim_start_matches("www.").trim_start_matches("mailto:");
            let title = Some(l.title.trim()).filter(|t| !t.is_empty()).unwrap_or(host).to_string();
            Some((title, url, mail))
        })
        .take(MOST)
        .collect()
}

/// A paged tab (1…5): asks for its first page.
pub(super) fn tab_view(inner: &mut Inner, id: i64, tab: usize) -> ListView {
    let Some(i) = tab.checked_sub(1).filter(|i| *i < TABS) else { return ListView::default() };
    let p = inner.remote.profiles.entry(id).or_default();
    if p.tabs[i].paging.due(LIST_FRESH) {
        inner.wanted.push(Want::ProfileTab(id, tab));
    }
    let t = &inner.remote.profiles[&id].tabs[i];
    ListView::of(&t.paging, &t.ids)
}

/// Followers or followings of `id`: asks for the first page.
pub(super) fn list_view(inner: &mut Inner, id: i64, followers: bool) -> ListView {
    let l = inner.remote.lists.entry((id, followers)).or_default();
    if l.paging.due(LIST_FRESH) {
        inner.wanted.push(Want::Users(id, followers));
    }
    let l = &inner.remote.lists[&(id, followers)];
    ListView::of(&l.paging, &l.ids)
}

/// Refresh / Try Again: what failed is asked for again.
pub(super) fn forget_failed(inner: &mut Inner) {
    for p in inner.remote.profiles.values_mut() {
        if p.load.failed_first {
            p.load.forget();
        }
        for t in p.tabs.iter_mut().filter(|t| t.paging.failed_first) {
            t.paging.forget();
        }
    }
    for l in inner.remote.lists.values_mut().filter(|l| l.paging.failed_first) {
        l.paging.forget();
    }
}

/// Signed out: the request can't be made, the page stops waiting.
pub(super) fn skip(remote: &mut super::feed::RemotePages, want: &Want) {
    match want {
        Want::Profile(id) => remote.profiles.entry(*id).or_default().load.first_landed(true, None),
        Want::ProfileTab(id, tab) => {
            let tabs = &mut remote.profiles.entry(*id).or_default().tabs;
            if let Some(t) = tab.checked_sub(1).and_then(|i| tabs.get_mut(i)) {
                t.paging.first_landed(true, None);
            }
        }
        Want::Users(id, followers) => {
            remote.lists.entry((*id, *followers)).or_default().paging.first_landed(true, None)
        }
        _ => {}
    }
}

impl Navigator {
    pub(super) fn profile_event(&self, id: i64, result: Result<Box<ProfileData>, String>) {
        {
            let mut inner = self.0.inner.borrow_mut();
            let p = inner.remote.profiles.entry(id).or_default();
            p.load.first_landed(result.is_ok(), None);
            p.load.error = result.as_ref().err().cloned();
            if let Ok(data) = &result {
                p.popular = data.popular.clone();
                p.related = data.related.clone();
            }
        }
        match result {
            Ok(data) => {
                let mut st = self.0.state.borrow_mut();
                let r = &data.referenced;
                st.lib.absorb(&r.tracks, &[], &r.playlists);
                // Embedded users are partial; the profile itself is the full copy.
                for u in &r.users {
                    st.lib.merge_user(u);
                }
                st.lib.refresh_user(&data.user);
            }
            Err(e) => swiftcloud_core::diag!("[profile] {id}: {e}"),
        }
        self.show_if_profile(id);
    }

    pub(super) fn profile_links_event(&self, id: i64, links: Vec<Link>) {
        self.0.inner.borrow_mut().remote.profiles.entry(id).or_default().links = links;
        self.show_if_profile(id);
    }

    pub(super) fn profile_tab_event(&self, id: i64, tab: usize, first: bool, result: Result<Box<IdsPage>, String>) {
        let Some(i) = tab.checked_sub(1).filter(|i| *i < TABS) else { return };
        {
            let mut inner = self.0.inner.borrow_mut();
            let t = &mut inner.remote.profiles.entry(id).or_default().tabs[i];
            let next = result.as_ref().map(|p| p.next.clone());
            match first {
                true => t.paging.first_landed(next.is_ok(), next.ok().flatten()),
                false => t.paging.more_landed(next.map_err(|_| ())),
            }
            t.paging.error = result.as_ref().err().cloned();
            if let Ok(page) = &result {
                if first {
                    t.ids.clear();
                }
                t.ids.extend(page.ids.iter().copied());
            }
        }
        match result {
            Ok(page) => self.absorb_page(&page),
            Err(e) => swiftcloud_core::diag!("[profile tab] {id}/{tab}: {e}"),
        }
        self.show_if_profile(id);
    }

    pub(super) fn users_event(&self, id: i64, followers: bool, first: bool, result: Result<Box<IdsPage>, String>) {
        {
            let mut inner = self.0.inner.borrow_mut();
            let l = inner.remote.lists.entry((id, followers)).or_default();
            let next = result.as_ref().map(|p| p.next.clone());
            match first {
                true => l.paging.first_landed(next.is_ok(), next.ok().flatten()),
                false => l.paging.more_landed(next.map_err(|_| ())),
            }
            l.paging.error = result.as_ref().err().cloned();
            if let Ok(page) = &result {
                if first {
                    l.ids.clear();
                }
                l.ids.extend(page.ids.iter().copied());
            }
        }
        match result {
            Ok(page) => self.absorb_page(&page),
            Err(e) => swiftcloud_core::diag!("[users] {id}: {e}"),
        }
        if self.showing(PageKind::Following) {
            self.show();
        }
    }

    fn absorb_page(&self, page: &IdsPage) {
        let r = &page.referenced;
        let mut st = self.0.state.borrow_mut();
        st.lib.absorb(&r.tracks, &[], &r.playlists);
        for u in &r.users {
            st.lib.merge_user(u);
        }
    }

    /// The profile of `id` is what the window shows: build it again.
    fn show_if_profile(&self, id: i64) {
        let (page, me) = {
            let inner = self.0.inner.borrow();
            (inner.router.page(), self.0.state.borrow().lib.account.as_ref().and_then(|a| a.user_id))
        };
        let on = match page {
            Page::Pushed(Route::User(u)) => u == id,
            Page::Root(Section::Profile) => Some(id) == me,
            _ => false,
        };
        if on {
            self.show();
        }
    }

    /// The page's list nears its end: the next page (the Slint timer's `page-more`, and
    /// the footer's Retry).
    pub(super) fn page_more(&self) {
        let Some(services) = self.services() else { return };
        let page = self.0.inner.borrow().router.page();
        if page == Page::Root(Section::Search) {
            return self.search_more(&services);
        }
        let me = self.0.state.borrow().lib.account.as_ref().and_then(|a| a.user_id);
        // Which list: a profile's shown tab, or a user list (followers / followings).
        enum Which {
            Tab(i64),
            Users(i64, bool),
        }
        let which = match page {
            Page::Pushed(Route::User(id)) => Some(Which::Tab(id)),
            Page::Root(Section::Profile) => me.map(Which::Tab),
            Page::Pushed(Route::Followers(id)) => Some(Which::Users(id, true)),
            Page::Pushed(Route::Followings(id)) => Some(Which::Users(id, false)),
            Page::Root(Section::Following) => me.map(|id| Which::Users(id, false)),
            _ => None,
        };
        let mut inner = self.0.inner.borrow_mut();
        match which {
            Some(Which::Tab(id)) => {
                let tab = inner.remote.profile_shown;
                let next = tab
                    .checked_sub(1)
                    .and_then(|i| inner.remote.profiles.get_mut(&id)?.tabs.get_mut(i))
                    .and_then(|t| t.paging.start_more());
                drop(inner);
                if let Some(next) = next {
                    services.profile_tab(id, tab, Some(next));
                    self.show();
                }
            }
            Some(Which::Users(id, followers)) => {
                let next = inner.remote.lists.get_mut(&(id, followers)).and_then(|l| l.paging.start_more());
                drop(inner);
                if let Some(next) = next {
                    services.users(id, followers, Some(next));
                    self.show();
                }
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_shows_its_first_page_then_pages_by_cursor() {
        let mut p = Paging::default();
        assert!(p.due(LIST_FRESH));
        let v = ListView::of(&p, &[]);
        assert!(v.loading && !v.loaded && v.error.is_none());
        assert_eq!(v.footer(), 2, "the first page's spinner");
        p.first_landed(true, Some("c1".into()));
        let v = ListView::of(&p, &[1, 2]);
        assert!(!v.loading && v.loaded);
        assert_eq!((v.footer(), v.more), (1, 1), "more to come, idle");
        assert_eq!(p.start_more().as_deref(), Some("c1"));
        assert_eq!(ListView::of(&p, &[1, 2]).footer(), 2);
        p.more_landed(Err(()));
        p.error = Some("SoundCloud is having trouble (503).".into());
        let v = ListView::of(&p, &[1, 2]);
        assert_eq!((v.footer(), v.more_error.as_deref()), (3, Some("SoundCloud is having trouble (503).")));
        assert!(v.error.is_none(), "rows stay: only the footer failed");
    }

    #[test]
    fn a_failed_first_page_is_the_error_state_until_try_again() {
        let mut p = Paging::default();
        p.due(LIST_FRESH);
        p.first_landed(false, None);
        p.error = Some("Not found on SoundCloud.".into());
        let v = ListView::of(&p, &[]);
        assert_eq!(v.error.as_deref(), Some("Not found on SoundCloud."));
        assert!(!p.due(LIST_FRESH), "not asked again by itself");
        p.forget();
        assert!(p.due(LIST_FRESH), "Try Again asks again");
    }

    #[test]
    fn signed_out_requests_stop_waiting() {
        let mut remote = super::super::feed::RemotePages::default();
        for want in [Want::Profile(1), Want::ProfileTab(1, 2), Want::Users(1, true)] {
            skip(&mut remote, &want);
        }
        assert!(remote.profiles[&1].load.at.is_some() && !remote.profiles[&1].load.loading_first);
        assert!(remote.profiles[&1].tabs[1].paging.at.is_some());
        assert!(remote.lists[&(1, true)].paging.at.is_some());
    }
}
