//! A profile page always draws the banner header and keeps the banner it was given.
//!
//! The page used to pick its header from whether the user had a banner, and the user is
//! replaced by every fetch that mentions them: a tab's first page (its tracks embed their
//! uploader without the banner), a refetched profile answered from a cached stub, a follow
//! toggle. Each of those flipped the header from the banner layout to the plain one while
//! the page was open. A headless window drives the same events the services post.

use std::cell::RefCell;
use std::rc::Rc;

use i_slint_backend_testing::ElementHandle;
use slint::ComponentHandle;

use crate::model::{Library, User};
use crate::pages::Navigator;
use crate::services::{IdsPage, ProfileData, Referenced, ServiceEvent, Social};
use crate::{AppWindow, State};

const BANNER: &str = "https://i1.sndcdn.com/visuals-3-original.jpg";
const ARTIST: i64 = 3;

fn stub() -> User {
    // What a track's embedded uploader carries: counts and a name, no banner or bio.
    User { id: ARTIST, username: "Artist".into(), followers: Some(50), verified: true, ..Default::default() }
}

fn full(banner: Option<&str>) -> User {
    User {
        banner: banner.map(str::to_string),
        description: Some("bio".into()),
        followings: Some(7),
        followers: Some(51),
        ..stub()
    }
}

fn page(user: User) -> (AppWindow, Navigator, Rc<RefCell<State>>) {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.set_menu_bar_visible(false);
    ui.window().set_size(slint::LogicalSize::new(1200.0, 800.0));
    let mut lib = Library::empty();
    lib.remote = true;
    lib.users = vec![user];
    let lib = lib.prepare();
    let state = Rc::new(RefCell::new(State {
        picked: Vec::new(),
        selected: Default::default(),
        liked: Default::default(),
        reposted: Default::default(),
        current: None,
        playing: false,
        audio: Default::default(),
        queue: Vec::new(),
        np_liked: false,
        wave: Vec::new(),
        lib,
        view: Vec::new(),
        sort: 0,
        filter: String::new(),
        likes: Default::default(),
    }));
    let nav = Navigator::new(&ui, state.clone(), Rc::new(|_| {}), None, true);
    ui.show().unwrap();
    nav.open_launch(&format!("user:{ARTIST}"));
    settle();
    (ui, nav, state)
}

fn settle() {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(100));
}

fn count(ui: &AppWindow, type_name: &str) -> usize {
    ElementHandle::find_by_element_type_name(ui, type_name).count()
}

/// The page shows the banner header and not the plain one; the held user keeps its banner.
fn banner_stays(ui: &AppWindow, state: &Rc<RefCell<State>>, what: &str) {
    settle();
    assert_eq!(count(ui, "BannerHeroHeader"), 1, "{what}: the banner header");
    assert_eq!(count(ui, "HeroHeader"), 0, "{what}: no plain header");
    let st = state.borrow();
    assert_eq!(st.lib.user(ARTIST).unwrap().banner.as_deref(), Some(BANNER), "{what}: the banner is held");
}

fn profile_data(user: User) -> ServiceEvent {
    ServiceEvent::Profile {
        id: ARTIST,
        result: Ok(Box::new(ProfileData {
            user,
            popular: Vec::new(),
            related: Vec::new(),
            links: None,
            referenced: Referenced { users: vec![stub()], ..Default::default() },
        })),
    }
}

#[test]
fn the_banner_header_survives_every_update_of_the_profile() {
    let (ui, nav, state) = page(stub());
    // The profile arrives in full.
    nav.service_event(profile_data(full(Some(BANNER))));
    banner_stays(&ui, &state, "the profile loaded");

    // A tab's first page: its tracks embed the uploader as a stub.
    nav.service_event(ServiceEvent::ProfileTab {
        id: ARTIST,
        tab: 1,
        first: true,
        result: Ok(Box::new(IdsPage {
            ids: Vec::new(),
            next: None,
            referenced: Referenced { users: vec![stub()], ..Default::default() },
        })),
    });
    banner_stays(&ui, &state, "a tab's page landed");

    // A refresh answered by a stub (a cached copy without the banner).
    nav.service_event(profile_data(stub()));
    banner_stays(&ui, &state, "the profile was fetched again without a banner");

    // Following and unfollowing.
    for following in [true, false] {
        let social = Social { following: following.then_some(ARTIST).into_iter().collect(), ..Default::default() };
        nav.service_event(ServiceEvent::Social(Box::new(social)));
        banner_stays(&ui, &state, "a follow toggle");
    }
}

#[test]
fn a_profile_without_a_banner_uses_the_same_header() {
    let (ui, nav, state) = page(stub());
    nav.service_event(profile_data(full(None)));
    settle();
    assert_eq!(count(&ui, "BannerHeroHeader"), 1);
    assert_eq!(count(&ui, "HeroHeader"), 0);
    assert!(state.borrow().lib.user(ARTIST).unwrap().banner.is_none());
}

#[test]
fn the_header_is_the_banner_one_before_the_profile_has_loaded_too() {
    // The cached stub shows at once, while the fetch is on its way.
    let (ui, _nav, _state) = page(stub());
    assert_eq!(count(&ui, "BannerHeroHeader"), 1);
    assert_eq!(count(&ui, "HeroHeader"), 0);
}

#[test]
fn a_profiles_links_show_and_only_open_what_is_safe() {
    use slint::Model;
    use swiftcloud_core::profile_edit::Link;
    let (ui, nav, _state) = page(stub());
    let link = |title: &str, url: &str| Link { title: title.into(), url: url.into(), network: String::new() };
    let load = |links| {
        nav.service_event(ServiceEvent::Profile {
            id: ARTIST,
            result: Ok(Box::new(ProfileData {
                user: full(None),
                popular: Vec::new(),
                related: Vec::new(),
                links,
                referenced: Default::default(),
            })),
        });
        settle();
        let rows = ui.global::<crate::Pages>().get_links();
        rows.iter()
            .flat_map(|r| r.links.iter().collect::<Vec<_>>())
            .map(|l| (l.title.to_string(), l.url.to_string()))
            .collect::<Vec<_>>()
    };
    let all = vec![
        link("Site", "https://example.com/a"),
        link("", "https://www.example.org/x"),
        link("Mail", "a@example.com"),
        link("Bad", "javascript:alert(1)"),
        link("File", "file:///etc/passwd"),
        link("Fifth", "http://example.net"),
        link("Sixth", "https://example.net/6"),
    ];
    let shown = load(Some(all));
    let pair = |t: &str, u: &str| (t.to_string(), u.to_string());
    assert_eq!(
        shown,
        [
            pair("Site", "https://example.com/a"),
            pair("example.org", "https://www.example.org/x"),
            pair("Mail", "mailto:a@example.com"),
            pair("Fifth", "http://example.net"),
            pair("Sixth", "https://example.net/6"),
        ]
    );
    assert_eq!(count(&ui, "LinkPill"), 5);
    assert_eq!(load(None).len(), 5, "unread links keep the last ones");
    assert!(load(Some(Vec::new())).is_empty());
}
