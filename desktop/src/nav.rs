//! Navigation (NativeCloud/Navigation/Router.swift): a sidebar selection is the root of
//! a stack of pushed routes (track, user, playlist). Choosing another sidebar item
//! clears the stack; choosing the current one pops to its root. Back pops; forward
//! re-pushes what back popped, until something new is opened. Pure, so it's tested
//! here; `pages` renders whatever `Router::page` is.

/// Sidebar destinations (stack roots).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Section {
    Home,
    Feed,
    Charts,
    Search,
    Profile,
    Likes,
    Playlists,
    Albums,
    Following,
    History,
    Unavailable,
    Downloads,
    LocalFiles,
    Equalizer,
    /// A sidebar playlist (id).
    Playlist(i64),
}

impl Section {
    pub fn title(&self) -> &'static str {
        match self {
            Section::Home => "Home",
            Section::Feed => "Feed",
            Section::Charts => "Charts",
            Section::Search => "Search",
            Section::Profile => "Your Profile",
            Section::Likes => "Liked Tracks",
            Section::Playlists => "Playlists",
            Section::Albums => "Albums",
            Section::Following => "Following",
            Section::History => "History",
            Section::Unavailable => "Unavailable",
            Section::Downloads => "Downloads",
            Section::LocalFiles => "Local Files",
            Section::Equalizer => "Equalizer",
            Section::Playlist(_) => "Playlist",
        }
    }

    /// `--open` names (AppModel.applyLaunchArguments).
    pub fn named(name: &str) -> Option<Section> {
        Some(match name {
            "home" => Section::Home,
            "feed" => Section::Feed,
            "charts" => Section::Charts,
            "search" => Section::Search,
            "profile" => Section::Profile,
            "likes" => Section::Likes,
            "playlists" => Section::Playlists,
            "albums" => Section::Albums,
            "following" => Section::Following,
            "history" => Section::History,
            "unavailable" => Section::Unavailable,
            "downloads" => Section::Downloads,
            "local" => Section::LocalFiles,
            "equalizer" => Section::Equalizer,
            _ => return None,
        })
    }
}

/// Pushed destinations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Track(i64),
    User(i64),
    Playlist(i64),
    /// A user's followers / followings (UserListView).
    Followers(i64),
    Followings(i64),
}

/// What the detail column shows: a section root or the top pushed route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Root(Section),
    Pushed(Route),
}

impl Page {
    /// "track:12" / "user:3" / "playlist:7" / "followers:3" / "followings:3" / a section name: the keys the UI's
    /// `open` callback and `--open` use.
    pub fn parse(key: &str) -> Option<Page> {
        let (kind, rest) = key.split_once(':').unwrap_or((key, ""));
        let id = rest.parse::<i64>().ok();
        Some(match (kind, id) {
            ("track", Some(id)) => Page::Pushed(Route::Track(id)),
            ("user", Some(id)) => Page::Pushed(Route::User(id)),
            ("playlist", Some(id)) => Page::Pushed(Route::Playlist(id)),
            ("followers", Some(id)) => Page::Pushed(Route::Followers(id)),
            ("followings", Some(id)) => Page::Pushed(Route::Followings(id)),
            _ if rest.is_empty() => Page::Root(Section::named(kind)?),
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Router {
    pub selection: Section,
    path: Vec<Route>,
    /// Routes popped by `back`, most recent last.
    forward: Vec<Route>,
    /// Last submitted query (drives the Search page).
    pub search_query: String,
}

impl Router {
    pub fn new(selection: Section) -> Self {
        Router { selection, path: vec![], forward: vec![], search_query: String::new() }
    }

    pub fn page(&self) -> Page {
        match self.path.last() {
            Some(r) => Page::Pushed(r.clone()),
            None => Page::Root(self.selection.clone()),
        }
    }

    pub fn can_back(&self) -> bool {
        !self.path.is_empty()
    }

    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Sidebar click: another item clears the stack; the current one pops to its root.
    pub fn select(&mut self, item: Section) {
        self.selection = item;
        self.path.clear();
        self.forward.clear();
    }

    pub fn open(&mut self, route: Route) {
        if self.path.last() != Some(&route) {
            self.path.push(route);
            self.forward.clear();
        }
    }

    /// A key from the UI: sections select, routes push.
    pub fn go(&mut self, page: Page) {
        match page {
            Page::Root(s) => self.select(s),
            Page::Pushed(r) => self.open(r),
        }
    }

    pub fn back(&mut self) -> bool {
        match self.path.pop() {
            Some(r) => {
                self.forward.push(r);
                true
            }
            None => false,
        }
    }

    pub fn forward(&mut self) -> bool {
        match self.forward.pop() {
            Some(r) => {
                self.path.push(r);
                true
            }
            None => false,
        }
    }

    /// Submitting the sidebar field: Search page with the query (empty: ignored).
    pub fn search(&mut self, query: &str) -> bool {
        let q = query.trim();
        if q.is_empty() {
            return false;
        }
        self.search_query = q.to_string();
        self.select(Section::Search);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_per_selection() {
        let mut r = Router::new(Section::Home);
        assert_eq!(r.page(), Page::Root(Section::Home));
        r.open(Route::Track(1));
        r.open(Route::Track(1));
        r.open(Route::User(2));
        assert_eq!(r.page(), Page::Pushed(Route::User(2)));
        assert!(r.back());
        assert_eq!(r.page(), Page::Pushed(Route::Track(1)));
        assert!(r.can_forward());
        assert!(r.forward());
        assert_eq!(r.page(), Page::Pushed(Route::User(2)));
        assert!(!r.forward());
        r.back();
        r.back();
        assert!(!r.back() && !r.can_back());
        assert_eq!(r.page(), Page::Root(Section::Home));
        // Opening something new drops the forward history.
        r.open(Route::Playlist(5));
        assert!(!r.can_forward());
        // Another sidebar item clears the stack.
        r.select(Section::Likes);
        assert_eq!(r.page(), Page::Root(Section::Likes));
        assert!(!r.can_back());
    }

    #[test]
    fn keys_and_search() {
        assert_eq!(Page::parse("track:42"), Some(Page::Pushed(Route::Track(42))));
        assert_eq!(Page::parse("playlist:-3"), Some(Page::Pushed(Route::Playlist(-3))));
        assert_eq!(Page::parse("followers:9"), Some(Page::Pushed(Route::Followers(9))));
        assert_eq!(Page::parse("followings:9"), Some(Page::Pushed(Route::Followings(9))));
        assert_eq!(Page::parse("local"), Some(Page::Root(Section::LocalFiles)));
        assert_eq!(Page::parse("track:x"), None);
        assert_eq!(Page::parse("nowhere"), None);
        let mut r = Router::new(Section::Likes);
        r.open(Route::Track(1));
        assert!(!r.search("   "));
        assert!(r.search(" night drive "));
        assert_eq!((r.page(), r.search_query.as_str()), (Page::Root(Section::Search), "night drive"));
    }
}
