//! The edit sheets in a headless window, with the answers the services would post.

use std::cell::RefCell;
use std::rc::Rc;

use i_slint_backend_testing::ElementHandle;
use slint::{ComponentHandle, Model, ModelRc, SharedString};
use swiftcloud_core::profile_edit::{Link, Profile};

use crate::model::{Account, Library, Track, User};
use crate::pages::Navigator;
use crate::services::edit::{EditEvent, Failure, Saved};
use crate::services::ServiceEvent;
use crate::{AppWindow, Edit, Pages, State};

const ME: i64 = 10;

fn window() -> (AppWindow, Navigator, Rc<RefCell<State>>) {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.set_menu_bar_visible(false);
    ui.window().set_size(slint::LogicalSize::new(1200.0, 1000.0));
    let mut lib = Library::empty();
    lib.account = Some(Account { user_id: Some(ME), ..Default::default() });
    lib.users = vec![User {
        id: ME,
        username: "me".into(),
        handle: "@me".into(),
        full_name: Some("First Last".into()),
        location: Some("Lyon, France".into()),
        ..Default::default()
    }];
    let track = |id, user| Track { id, title: format!("T{id}"), user_id: Some(user), ..Default::default() };
    lib.tracks = vec![track(1, ME), track(2, 99)];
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
        lib: lib.prepare(),
        view: vec![0, 1],
        sort: 0,
        filter: String::new(),
        likes: Default::default(),
    }));
    let nav = Navigator::new(&ui, state.clone(), Rc::new(|_| {}), None, true);
    ui.show().unwrap();
    nav.install();
    (ui, nav, state)
}

fn settle() {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(200));
}

fn post(nav: &Navigator, e: EditEvent) {
    nav.service_event(ServiceEvent::Edit(Box::new(e)));
    settle();
}

fn press(ui: &AppWindow, label: &str) {
    let el = ElementHandle::find_by_accessible_label(ui, label).next().unwrap_or_else(|| panic!("no {label}"));
    el.invoke_accessible_default_action();
    settle();
}

fn escape(ui: &AppWindow) {
    let text = SharedString::from(slint::platform::Key::Escape);
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
    settle();
}

#[test]
fn the_profile_form_says_what_is_wrong_and_keeps_what_was_typed() {
    let (ui, nav, _state) = window();
    nav.open_launch("edit-profile");
    settle();
    let (g, pages) = (ui.global::<Edit>(), ui.global::<Pages>());
    assert_eq!(pages.get_sheet(), 7);
    assert_eq!((g.get_first_name().as_str(), g.get_country().as_str()), ("First", "France"));
    assert!(!g.get_dirty() && !g.get_can_save(), "nothing changed yet");

    g.set_first_name("Other".into());
    g.invoke_edited();
    assert!(g.get_dirty() && g.get_can_save());

    g.set_permalink("No Good".into());
    g.invoke_edited();
    assert!(!g.get_can_save() && !g.get_permalink_problem().is_empty());
    settle();
    assert!(ElementHandle::find_by_accessible_label(&ui, &g.get_permalink_problem()).next().is_some());
    g.set_permalink("me".into());

    // A country is one of the list's.
    g.set_country("germ".into());
    g.invoke_edited();
    assert!(!g.get_can_save());
    assert_eq!(g.get_country_matches().row_data(0).as_deref(), Some("Germany"));
    g.invoke_act("country:Germany".into());
    assert!(g.get_can_save() && g.get_country_matches().row_count() == 0);

    // A link needs an address that is one.
    g.invoke_act("link-add".into());
    assert!(g.get_can_save(), "an empty row is nothing");
    g.invoke_link_edited(1, "".into(), "not an address".into());
    assert!(!g.get_can_save());
    assert!(!g.get_links().row_data(1).unwrap().problem.is_empty());
    g.invoke_act("link-remove:1".into());
    assert!(g.get_can_save());

    // Escape doesn't throw it away; Cancel does.
    escape(&ui);
    assert_eq!(pages.get_sheet(), 7);
    assert!(!g.get_error().is_empty());
    press(&ui, "Cancel");
    assert_eq!(pages.get_sheet(), 0);

    nav.open_launch("edit-profile");
    settle();
    escape(&ui);
    assert_eq!(pages.get_sheet(), 0, "nothing to lose: Escape closes it");
}

#[test]
fn a_profile_is_saved_whole_or_says_what_is_missing() {
    let (ui, nav, state) = window();
    nav.open_launch("edit-profile");
    settle();
    let (g, pages) = (ui.global::<Edit>(), ui.global::<Pages>());
    g.set_username("renamed".into());
    g.set_city("".into());
    g.invoke_edited();

    let failure = Failure { text: "Blocked.".into(), elsewhere: true };
    post(&nav, EditEvent::ProfileSaved(Saved { error: Some(failure.clone()), ..Default::default() }));
    assert_eq!((pages.get_sheet(), g.get_phase()), (7, 0));
    assert_eq!(g.get_error(), "Blocked.");
    assert!(g.get_elsewhere() && g.get_can_save() && g.get_username() == "renamed", "nothing is lost");
    assert!(ElementHandle::find_by_accessible_label(&ui, "Open SoundCloud").next().is_some());
    assert_eq!(state.borrow().lib.user(ME).unwrap().username, "me");

    post(
        &nav,
        EditEvent::ProfileSaved(Saved {
            details: true,
            avatar: true,
            banner: false,
            error: Some(failure.clone()),
            ..Default::default()
        }),
    );
    assert!(g.get_error().starts_with("The header image wasn't saved"));
    let user = state.borrow().lib.user(ME).cloned().unwrap();
    assert_eq!((user.username.as_str(), user.location.as_deref()), ("renamed", Some("France")));

    g.set_city("Nice".into());
    g.invoke_edited();
    assert!(g.get_can_save());
    post(&nav, EditEvent::ProfileSaved(Saved { details: true, avatar: true, banner: true, ..Default::default() }));
    assert_eq!(pages.get_sheet(), 0);
    assert_eq!(state.borrow().lib.user(ME).unwrap().location.as_deref(), Some("Nice, France"));
}

#[test]
fn a_save_that_does_not_show_yet_is_a_note_that_keeps_the_form() {
    let (ui, nav, state) = window();
    nav.open_launch("edit-profile");
    settle();
    let (g, pages) = (ui.global::<Edit>(), ui.global::<Pages>());
    g.set_city("Nice".into());
    g.invoke_edited();
    let note = Failure { text: "Not yet.".into(), elsewhere: true };
    let saved = Saved { pending: true, avatar: true, banner: true, error: Some(note), ..Default::default() };
    post(&nav, EditEvent::ProfileSaved(saved));
    assert!(g.get_pending() && g.get_elsewhere() && g.get_dirty());
    assert_eq!((pages.get_sheet(), g.get_error().as_str(), g.get_city().as_str()), (7, "Not yet.", "Nice"));
    assert_eq!(state.borrow().lib.user(ME).unwrap().location.as_deref(), Some("Lyon, France"));
    g.invoke_edited();
    assert!(!g.get_pending() && !g.get_elsewhere(), "typing on clears it");
    post(
        &nav,
        EditEvent::ProfileSaved(Saved {
            pending: true,
            error: Some(Failure { text: "x".into(), elsewhere: true }),
            ..Default::default()
        }),
    );
    press(&ui, "Close");
    assert_eq!(pages.get_sheet(), 0);
}

#[test]
fn the_buttons_stay_in_a_short_window_and_the_pictures_are_buttons() {
    let (ui, nav, _state) = window();
    ui.window().set_size(slint::LogicalSize::new(900.0, 500.0));
    nav.open_launch("edit-profile");
    settle();
    let save = ElementHandle::find_by_accessible_label(&ui, "Save").next().unwrap();
    assert!(save.absolute_position().y + save.size().height < 500.0, "{:?}", save.absolute_position());
    for what in ["Add header image", "Add profile picture"] {
        assert!(ElementHandle::find_by_accessible_label(&ui, what).next().is_some());
    }
    // Nothing is taken out of a form that is being saved.
    let g = ui.global::<Edit>();
    let links = g.get_links().row_count();
    g.set_phase(3);
    g.invoke_act("link-remove:0".into());
    assert_eq!(g.get_links().row_count(), links);
}

#[test]
fn a_picture_is_removed_by_its_hover_button() {
    let (ui, nav, _state) = window();
    nav.open_launch("edit-profile");
    settle();
    let g = ui.global::<Edit>();
    let find = |label: &str| ElementHandle::find_by_accessible_label(&ui, label).next();
    assert!(find("Remove profile picture").is_none(), "nothing to remove");
    g.set_has_avatar(true);
    settle();
    let bin = find("Remove profile picture").unwrap();
    let (at, size) = (bin.absolute_position(), bin.size());
    let position = slint::LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
    let button = slint::platform::PointerEventButton::Left;
    let w = ui.window();
    // The bin's click isn't the picture's behind it, which would open a file chooser.
    w.dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
    settle();
    assert_eq!(find("Remove profile picture").unwrap().computed_opacity(), 1.0, "shown under the pointer");
    w.dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
    w.dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
    settle();
    assert!(!g.get_has_avatar() && find("Remove profile picture").is_none());
    assert!(find("Add profile picture").is_some());
}

#[test]
fn the_country_list_is_worked_by_keys() {
    let (ui, nav, _state) = window();
    nav.open_launch("edit-profile");
    settle();
    let g = ui.global::<Edit>();
    let key = |k: SharedString| {
        ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: k.clone() });
        ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text: k });
        settle();
    };
    g.set_country("".into());
    // The caption has the same label.
    let field = ElementHandle::find_by_accessible_label(&ui, "Country")
        .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::TextInput))
        .unwrap();
    let at = field.absolute_position();
    let at = slint::LogicalPosition::new(at.x + 10.0, at.y + 8.0);
    let button = slint::platform::PointerEventButton::Left;
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerPressed { position: at, button });
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerReleased { position: at, button });
    settle();
    for c in ["i", "r"] {
        key(c.into());
    }
    let second = g.get_country_matches().row_data(1).expect("several");
    assert!(ElementHandle::find_by_accessible_label(&ui, &second).next().is_some(), "the list shows");
    key(slint::platform::Key::DownArrow.into());
    key(slint::platform::Key::Return.into());
    assert_eq!(g.get_country(), second);
    assert!(g.get_can_save() && g.get_country_matches().row_count() == 0);

    g.set_country("germ".into());
    g.invoke_edited();
    settle();
    key(slint::platform::Key::Escape.into());
    assert_eq!(g.get_country_matches().row_count(), 0);
    assert!(g.get_error().is_empty() && ui.global::<Pages>().get_sheet() == 7, "Escape only closed the list");
}

#[test]
fn an_answer_for_a_closed_form_changes_nothing() {
    let (ui, nav, _state) = window();
    nav.open_launch("edit-profile");
    settle();
    press(&ui, "Cancel");
    let p = Profile { id: ME, links: vec![Link::default()], ..Default::default() };
    post(&nav, EditEvent::Profile(Ok(Box::new(p))));
    post(&nav, EditEvent::Track(1, Ok(Box::default())));
    assert_eq!(ui.global::<Pages>().get_sheet(), 0);
    assert_eq!(ui.global::<Edit>().get_username(), "me");
}

#[test]
fn an_upload_needs_a_sound_file_and_a_title() {
    let (ui, nav, _state) = window();
    nav.open_launch("upload");
    settle();
    let (g, pages) = (ui.global::<Edit>(), ui.global::<Pages>());
    assert_eq!(pages.get_sheet(), 8);
    assert!(g.get_private(), "nothing goes public by itself");
    assert!(!g.get_can_save() && g.get_track_problem().is_empty());

    let dir = std::env::temp_dir().join(format!("swiftcloud-edit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (text, song) = (dir.join("a.txt"), dir.join("My Song.wav"));
    std::fs::write(&text, "x").unwrap();
    std::fs::write(&song, "RIFF").unwrap();
    post(&nav, EditEvent::File(text));
    assert!(!g.get_error().is_empty() && !g.get_can_save());
    post(&nav, EditEvent::File(song));
    assert_eq!(g.get_title(), "My Song");
    assert!(g.get_can_save() && g.get_error().is_empty());

    g.set_title(" ".into());
    g.invoke_edited();
    assert!(!g.get_can_save());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn only_own_tracks_can_be_edited_and_deleted() {
    let (ui, nav, _state) = window();
    let pages = ui.global::<Pages>();
    let entries = |i| -> Vec<String> {
        let m: ModelRc<SharedString> = pages.invoke_own_entries("likes".into(), i);
        m.iter().map(String::from).collect()
    };
    let own = entries(0);
    assert_eq!(own[own.len() - 3..], ["-", "Edit Track…", "Delete Track…"]);
    assert!(entries(1).is_empty() && entries(7).is_empty());

    pages.invoke_context_prepare("card".into(), "track:1".into(), 0);
    assert_eq!(pages.get_context_destructive(), pages.get_context_entries().row_count() as i32 - 1);
    pages.invoke_context_prepare("card".into(), "track:2".into(), 0);
    assert_eq!(pages.get_context_destructive(), -1);

    // Delete only asks.
    pages.invoke_menu("likes".into(), 0, own.len() as i32 - 1);
    settle();
    assert_eq!((pages.get_sheet(), pages.get_dialog_title().as_str()), (5, "Delete “T1”?"));
    pages.set_sheet(0);

    pages.invoke_menu("likes".into(), 0, own.len() as i32 - 2);
    settle();
    let g = ui.global::<Edit>();
    assert_eq!((pages.get_sheet(), g.get_title().as_str()), (8, "T1"));
    assert!(!g.get_dirty() && !g.get_uploading());
    post(&nav, EditEvent::TrackSaved(1, Err(Failure { text: "No.".into(), elsewhere: false })));
    assert_eq!((pages.get_sheet(), g.get_error().as_str()), (8, "No."));
    post(&nav, EditEvent::TrackSaved(1, Ok(())));
    assert_eq!(pages.get_sheet(), 0);
}
