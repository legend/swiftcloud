//! The welcome card (ui/welcome.slint): only Continue (or Return) closes it, it says whether
//! "Don't show this again" was ticked, and nothing behind it answers while it is up.
//!
//! A headless window with a mocked clock and pointer / key events dispatched to the Slint
//! window, so nothing touches the real pointer or keyboard.

use std::cell::RefCell;
use std::rc::Rc;

use i_slint_backend_testing::ElementHandle;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, SharedString};

use crate::AppWindow;

fn wait(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(ms));
}

/// The window with the card up; the returned list collects `welcome-continue`'s answers.
fn window() -> (AppWindow, Rc<RefCell<Vec<bool>>>) {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.set_menu_bar_visible(false);
    ui.window().set_size(slint::LogicalSize::new(1200.0, 800.0));
    let answers: Rc<RefCell<Vec<bool>>> = Rc::default();
    let sink = answers.clone();
    ui.on_welcome_continue(move |dont_show| sink.borrow_mut().push(dont_show));
    ui.set_welcome_shown(true);
    ui.show().unwrap();
    wait(200);
    (ui, answers)
}

fn click(ui: &AppWindow, (x, y): (f32, f32)) {
    let position = LogicalPosition::new(x, y);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
}

fn press(ui: &AppWindow, text: SharedString) {
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text });
}

fn centre(ui: &AppWindow, label: &str) -> (f32, f32) {
    let el = ElementHandle::find_by_accessible_label(ui, label).next().unwrap_or_else(|| panic!("no {label}"));
    let (p, s) = (el.absolute_position(), el.size());
    (p.x + s.width / 2.0, p.y + s.height / 2.0)
}

#[test]
fn continue_closes_it_and_says_whether_to_show_it_again() {
    let (ui, answers) = window();
    // A click outside and Escape leave it up; a key meant for the window behind doesn't get there.
    click(&ui, (40.0, 400.0));
    press(&ui, Key::Escape.into());
    let playing = Rc::new(RefCell::new(false));
    let p = playing.clone();
    ui.on_player_toggle_play(move || *p.borrow_mut() = true);
    press(&ui, " ".into());
    assert!(ui.get_welcome_shown());
    assert!(!*playing.borrow(), "Space doesn't reach the player behind the card");

    // Ticked by default; a click on the row unticks it.
    assert!(ui.get_welcome_dont_show());
    click(&ui, centre(&ui, "Don't show this again"));
    assert!(!ui.get_welcome_dont_show());
    click(&ui, centre(&ui, "Continue"));
    assert!(!ui.get_welcome_shown());
    assert_eq!(*answers.borrow(), vec![false]);
}

#[test]
fn return_is_continue() {
    let (ui, answers) = window();
    press(&ui, Key::Return.into());
    assert!(!ui.get_welcome_shown());
    assert_eq!(*answers.borrow(), vec![true]);
}

#[test]
fn the_alt_tip_is_only_where_the_menu_bar_is_drawn() {
    let (ui, _) = window();
    let tip = || {
        ElementHandle::find_by_element_type_name(&ui, "UText")
            .any(|e| e.accessible_label().is_some_and(|l| l.contains("Hold Alt")))
    };
    assert!(!tip());
    ui.set_menu_in_window(true);
    wait(50);
    assert!(tip());
}

#[test]
fn the_name_links_to_the_profile() {
    let (ui, _) = window();
    let opened = Rc::new(RefCell::new(0));
    let o = opened.clone();
    ui.on_welcome_profile(move || *o.borrow_mut() += 1);
    click(&ui, centre(&ui, "legend on GitHub"));
    assert_eq!(*opened.borrow(), 1);
    assert!(ui.get_welcome_shown());
}
