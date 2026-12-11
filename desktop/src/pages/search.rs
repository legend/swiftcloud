//! Search (SearchView, and the sidebar field of RootView): a pasted soundcloud.com link
//! opens what it points to, each scope but Top Results pages by its own category with a
//! "load more" footer, the sidebar field suggests as you type, and recent searches are
//! remembered between launches (`search.recent`).
//!
//! Top Results is one request for everything (`Want::Search`, `lib.remote_search`); the
//! four scopes (Tracks, People, Playlists, Albums) are PagedLoaders keyed by query and
//! scope (`ScopeList`): the first page when the scope is shown, the next when the scroll
//! nears the end (the Slint timer sends `page-more`). Like Swift's loaders they are
//! made again on each visit; the cache makes a repeat within five minutes cheap.

use std::time::Duration;

use super::feed::Paging;
use super::people::ListView;
use super::*;
use crate::services::{IdsPage, Resolved, ResolvedLink};

/// A scope keeps its rows while it is revisited within this.
const SCOPE_FRESH: Duration = Duration::from_secs(5 * 60);
/// `remember(_:)`: the twelve latest.
pub(super) const RECENT_KEPT: usize = 12;
/// `loadSuggestions`: nothing is asked for under two characters, and the typing settles
/// for this long first.
const SUGGEST_MIN_CHARS: usize = 2;
pub(super) const SUGGEST_DELAY: Duration = Duration::from_millis(220);

/// The api-v2 category of a scope (SearchView.Scope.category): 1 Tracks, 2 People, 3
/// Playlists (without albums), 4 Albums. Top Results (0) asks for everything at once.
pub fn category(scope: usize) -> Option<&'static str> {
    match scope {
        1 => Some("tracks"),
        2 => Some("users"),
        3 => Some("playlists_without_albums"),
        4 => Some("albums"),
        _ => None,
    }
}

/// One scope's PagedLoader: the ids of what it has loaded (tracks, users or playlists).
#[derive(Default)]
pub(super) struct ScopeList {
    paging: Paging,
    ids: Vec<i64>,
}

/// The scope's rows for `query`; asks for its first page the first time (and when it is
/// older than `SCOPE_FRESH`).
pub(super) fn scope_view(inner: &mut Inner, query: &str, scope: usize) -> ListView {
    let key = (query.to_string(), scope);
    let list = inner.remote.searches.entry(key.clone()).or_default();
    if list.paging.due(SCOPE_FRESH) {
        inner.wanted.push(Want::SearchScope(query.to_string(), scope));
    }
    let list = &inner.remote.searches[&key];
    ListView::of(&list.paging, &list.ids)
}

/// Refresh / Try Again: scopes whose first page failed are asked for again.
pub(super) fn forget_failed(inner: &mut Inner) {
    for l in inner.remote.searches.values_mut().filter(|l| l.paging.failed_first) {
        l.paging.forget();
    }
}

/// Signed out: the request can't be made, the scope stops waiting (and shows nothing).
pub(super) fn skip(remote: &mut super::feed::RemotePages, query: &str, scope: usize) {
    remote.searches.entry((query.to_string(), scope)).or_default().paging.first_landed(true, None);
}

/// A soundcloud.com link: the URL to resolve (SearchView.run: a URL whose host ends in
/// soundcloud.com; a pasted "soundcloud.com/…" without the scheme counts too). SwiftCloud's
/// own share links (listen.sc) stand for theirs.
pub fn link(query: &str) -> Option<String> {
    let q = query.trim();
    if q.is_empty() || q.contains(char::is_whitespace) {
        return None;
    }
    if let Some(sc) = crate::applinks::from_share_link(q) {
        return Some(sc);
    }
    let rest = ["https://", "http://"].iter().find_map(|p| q.strip_prefix(p)).unwrap_or(q);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // user:pass@host:port
    let host = authority.rsplit('@').next().unwrap_or("").split(':').next().unwrap_or("").to_ascii_lowercase();
    let is_soundcloud = host == "soundcloud.com" || host.ends_with(".soundcloud.com");
    is_soundcloud.then(|| if rest.len() == q.len() { format!("https://{q}") } else { q.to_string() })
}

/// `remember(_:)`: the query goes first, an earlier copy (any case) goes, twelve are kept.
pub(super) fn remember(recent: &mut Vec<String>, query: &str) {
    recent.retain(|r| !r.eq_ignore_ascii_case(query));
    recent.insert(0, query.to_string());
    recent.truncate(RECENT_KEPT);
}

/// `search.recent` is the queries joined by newlines (`@AppStorage` keeps one string).
pub fn encode_recent(recent: &[String]) -> String {
    recent.join("\n")
}

pub fn decode_recent(raw: &str) -> Vec<String> {
    raw.split('\n').map(str::trim).filter(|q| !q.is_empty()).map(str::to_string).collect()
}

/// Whether the sidebar field's text gets suggestions (`loadSuggestions`).
pub(super) fn wants_suggestions(text: &str) -> Option<String> {
    let q = text.trim();
    (q.chars().count() >= SUGGEST_MIN_CHARS && !q.starts_with("http")).then(|| q.to_string())
}

impl Navigator {
    /// A page of a scope landed.
    pub(super) fn search_scope_event(
        &self,
        query: String,
        scope: usize,
        first: bool,
        result: Result<Box<IdsPage>, String>,
    ) {
        {
            let mut inner = self.0.inner.borrow_mut();
            let l = inner.remote.searches.entry((query.clone(), scope)).or_default();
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
                // A page can repeat a row of the one before (the list moved while paging).
                let seen: std::collections::HashSet<i64> = l.ids.iter().copied().collect();
                l.ids.extend(page.ids.iter().copied().filter(|id| !seen.contains(id)));
            }
        }
        match result {
            Ok(page) => {
                let r = &page.referenced;
                let mut st = self.0.state.borrow_mut();
                st.lib.absorb(&r.tracks, &r.users, &r.playlists);
            }
            Err(e) => swiftcloud_core::diag!("[search] {query}/{scope}: {e}"),
        }
        if self.showing(PageKind::Search)
            && self.0.inner.borrow().router.search_query == query
            && self.0.inner.borrow().search_scope == scope
        {
            self.show();
        }
    }

    /// The scope's next page (the footer's Retry, the scroll nearing the end).
    pub(super) fn search_more(&self, services: &Arc<Services>) {
        let (query, scope, next) = {
            let mut inner = self.0.inner.borrow_mut();
            let (query, scope) = (inner.router.search_query.clone(), inner.search_scope);
            let next = inner.remote.searches.get_mut(&(query.clone(), scope)).and_then(|l| l.paging.start_more());
            (query, scope, next)
        };
        if let Some(next) = next {
            services.search_scope(query, scope, Some(next));
            self.show();
        }
    }

    /// A pasted link resolved: open what it points to above the Search page (Back returns
    /// to the empty Search), or say why not (`SearchView.run`'s toasts).
    pub(super) fn resolved_event(&self, url: String, result: Result<Option<Box<ResolvedLink>>, String>) {
        let current = {
            let inner = self.0.inner.borrow();
            inner.router.page() == Page::Root(Section::Search)
                && link(&inner.router.search_query).as_deref() == Some(&url)
        };
        let failed = !matches!(result, Ok(Some(_)));
        // The page that waited either goes away (below) or shows the empty state.
        if failed {
            self.0.inner.borrow_mut().fetches.insert(format!("resolve:{url}"), Fetch::Failed);
        } else {
            self.0.inner.borrow_mut().fetches.remove(&format!("resolve:{url}"));
        }
        match result {
            Ok(Some(found)) => {
                let r = &found.referenced;
                self.0.state.borrow_mut().lib.absorb(&r.tracks, &r.users, &r.playlists);
                if !current {
                    return;
                }
                let route = match found.to {
                    Resolved::Track(id) => Route::Track(id),
                    Resolved::User(id) => Route::User(id),
                    Resolved::Playlist(id) => Route::Playlist(id),
                };
                {
                    let mut inner = self.0.inner.borrow_mut();
                    // Back lands on the Search page, empty, not on a spinner.
                    inner.router.search_query.clear();
                    if let Route::User(_) = route {
                        inner.profile_tab = None;
                    }
                    inner.router.open(route);
                }
                if let Some(ui) = self.0.ui.upgrade() {
                    ui.set_search_text(SharedString::new());
                }
                self.show();
            }
            Ok(None) => {
                if current {
                    self.toast_error("That link didn't resolve to anything.");
                    self.show();
                }
            }
            Err(e) => {
                if current {
                    self.toast_error(&e);
                    self.show();
                }
            }
        }
    }

    /// The sidebar field changed: suggestions for it once typing settles.
    pub fn search_edited(&self, text: &str) {
        let Some(query) = wants_suggestions(text) else {
            self.0.suggest_timer.stop();
            return self.show_suggestions(Vec::new());
        };
        let nav = self.clone();
        self.0.suggest_timer.start(slint::TimerMode::SingleShot, SUGGEST_DELAY, move || {
            if let Some(services) = nav.services() {
                services.suggestions(query.clone());
            }
        });
    }

    /// Suggestions arrived: shown when they are for what the field still says.
    pub(super) fn suggestions_event(&self, query: String, items: Vec<String>) {
        let current = self.0.ui.upgrade().and_then(|ui| wants_suggestions(&ui.get_search_text()));
        if current.as_deref() == Some(query.as_str()) {
            self.show_suggestions(items);
        }
    }

    pub(super) fn show_suggestions(&self, items: Vec<String>) {
        if let Some(ui) = self.0.ui.upgrade() {
            if ui.get_search_suggestions().row_count() == 0 && items.is_empty() {
                return;
            }
            ui.set_search_suggestions(ModelRc::new(VecModel::from(
                items.into_iter().map(SharedString::from).collect::<Vec<_>>(),
            )));
        }
    }

    /// Remember the recent searches for the next launch (`search.recent`).
    pub(super) fn save_recent(&self) {
        let inner = self.0.inner.borrow();
        if let Some(p) = &inner.prefs {
            p.set_search_recent(&encode_recent(&inner.recent));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soundcloud_links_are_recognised_by_their_host() {
        for q in [
            "https://soundcloud.com/artist/track",
            "http://soundcloud.com/artist",
            "https://m.soundcloud.com/artist/sets/mix",
            "https://on.soundcloud.com/AbCd1",
            "  https://soundcloud.com/artist/track?si=abc#t=1  ",
            "https://SoundCloud.com/artist",
            "https://user@soundcloud.com:443/artist",
        ] {
            assert_eq!(link(q).as_deref(), Some(q.trim()), "{q}");
        }
        // Pasted without the scheme: resolved with one.
        assert_eq!(link("soundcloud.com/artist/track").as_deref(), Some("https://soundcloud.com/artist/track"));
        // SwiftCloud's share links, new and old.
        assert_eq!(link("https://listen.sc/artist/track").as_deref(), Some("https://soundcloud.com/artist/track"));
        assert_eq!(link("listen.sc/artist/track").as_deref(), Some("https://soundcloud.com/artist/track"));
        assert_eq!(
            link("https://legend.github.io/swiftcloud/open/#artist/sets/mix").as_deref(),
            Some("https://soundcloud.com/artist/sets/mix")
        );
    }

    #[test]
    fn other_text_is_a_search() {
        for q in [
            "",
            "night drive",
            "soundcloud",
            "https://example.com/soundcloud.com/x",
            "https://notsoundcloud.com/x",
            "https://soundcloud.com.evil.example/x",
            "https://soundcloud.com/a b",
            "soundcloud.com is great",
        ] {
            assert_eq!(link(q), None, "{q}");
        }
    }

    #[test]
    fn scopes_page_by_their_own_category() {
        let cats: Vec<_> = (0..6).map(category).collect();
        assert_eq!(cats, [None, Some("tracks"), Some("users"), Some("playlists_without_albums"), Some("albums"), None]);
    }

    #[test]
    fn recent_searches_keep_the_twelve_latest_without_repeats() {
        let mut recent: Vec<String> = Vec::new();
        for i in 0..14 {
            remember(&mut recent, &format!("q{i}"));
        }
        assert_eq!(recent.len(), RECENT_KEPT);
        assert_eq!(recent[0], "q13");
        remember(&mut recent, "Q5");
        assert_eq!(recent[0], "Q5");
        assert_eq!(recent.iter().filter(|r| r.eq_ignore_ascii_case("q5")).count(), 1, "any case");
        assert_eq!(recent.len(), RECENT_KEPT);
    }

    #[test]
    fn recent_searches_round_trip_as_swifts_newline_string() {
        let recent = vec!["deep house".to_string(), "https://soundcloud.com/a/b".to_string()];
        let raw = encode_recent(&recent);
        assert_eq!(raw, "deep house\nhttps://soundcloud.com/a/b");
        assert_eq!(decode_recent(&raw), recent);
        assert_eq!(decode_recent(""), Vec::<String>::new());
        assert_eq!(decode_recent("a\n\n  \nb\n"), ["a", "b"]);
    }

    #[test]
    fn suggestions_wait_for_two_characters_and_skip_links() {
        assert_eq!(wants_suggestions("d"), None);
        assert_eq!(wants_suggestions(" d "), None);
        assert_eq!(wants_suggestions(" de ").as_deref(), Some("de"));
        assert_eq!(wants_suggestions("https://soundcloud.com/x"), None);
        assert_eq!(wants_suggestions("httpd config").as_deref(), None, "anything starting with http, like Swift");
        assert_eq!(wants_suggestions("é"), None, "one character, not one byte");
        assert_eq!(wants_suggestions("éé").as_deref(), Some("éé"));
    }

    #[test]
    fn a_scope_asks_once_then_follows_its_cursor() {
        let mut list = ScopeList::default();
        assert!(list.paging.due(SCOPE_FRESH));
        assert!(!list.paging.due(SCOPE_FRESH), "already on its way");
        list.paging.first_landed(true, Some("https://api/next".into()));
        assert_eq!(ListView::of(&list.paging, &[1, 2]).footer(), 1);
        assert_eq!(list.paging.start_more().as_deref(), Some("https://api/next"));
        list.paging.more_landed(Ok(None));
        assert_eq!(ListView::of(&list.paging, &[1, 2, 3]).footer(), 0, "the last page");
    }

    #[test]
    fn signed_out_scopes_stop_waiting() {
        let mut remote = super::super::feed::RemotePages::default();
        skip(&mut remote, "x", 2);
        let v = ListView::of(&remote.searches[&("x".to_string(), 2)].paging, &[]);
        assert!(v.loaded && !v.loading);
    }
}
