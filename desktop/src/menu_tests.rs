//! Window chrome logic that needs no real window: the sidebar's collapse (toolbar button,
//! View menu item) and the menu bar's inputs.
//!
//! Headless window with a mocked clock; pointer events are dispatched to the Slint window, so
//! nothing touches the real pointer. What AppKit does with a click is a separate question
//! (see the report: `SWIFTCLOUD_DEBUG_HIT=1` asks the real window which view a point reaches).

use i_slint_core::properties::PropertyTracker;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition};

use crate::{AppWindow, Pages};

fn wait(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(ms));
}

fn click(ui: &AppWindow, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
}

fn window() -> AppWindow {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    // The window's chrome follows the platform (main.rs): it decides where the toolbar
    // puts the sidebar toggle once it is hidden (traffic lights' side vs the left edge).
    ui.global::<crate::Look>().set_macos_chrome(cfg!(target_os = "macos"));
    // Slint draws the menu bar itself without a native one, shifting the window down by a row.
    ui.set_menu_bar_visible(false);
    ui.window().set_size(slint::LogicalSize::new(1200.0, 800.0));
    ui.show().unwrap();
    wait(100);
    ui
}

/// The sidebar toggle's centre with the sidebar open (236 pt wide): the glass circle is
/// 37 pt, 24 pt from the edge.
const TOGGLE_OPEN: (f32, f32) = (212.0, 26.0);
/// And with the sidebar away. macOS keeps it beside the traffic lights; elsewhere (the
/// headless tests run on Linux/Windows) it hugs the window's left edge (toolbar.slint).
#[cfg(target_os = "macos")]
const TOGGLE_AWAY: (f32, f32) = (110.5, 26.0);
#[cfg(not(target_os = "macos"))]
const TOGGLE_AWAY: (f32, f32) = (26.5, 26.0);

#[test]
fn the_toolbar_toggle_collapses_and_restores_the_sidebar_with_a_slide() {
    let ui = window();
    let open = ui.get_material_sidebar_width();
    assert_eq!(open, 236.0, "starts open at the default width");
    assert!(!ui.get_sidebar_hidden());

    click(&ui, TOGGLE_OPEN.0, TOGGLE_OPEN.1);
    assert!(ui.get_sidebar_hidden(), "the click reaches the toggle");
    // The column slides: part-way after a part of the animation, gone at the end.
    wait(100);
    let mid = ui.get_material_sidebar_width();
    assert!(mid > 0.0 && mid < open, "mid-slide: {mid}");
    wait(400);
    assert_eq!(ui.get_material_sidebar_width(), 0.0, "the detail has the whole width");

    // The toggle is beside the traffic lights now, and brings the column back.
    click(&ui, TOGGLE_AWAY.0, TOGGLE_AWAY.1);
    assert!(!ui.get_sidebar_hidden());
    wait(500);
    assert_eq!(ui.get_material_sidebar_width(), open, "back at the width it had");
}

#[test]
fn the_view_menu_item_and_the_search_shortcut_use_the_same_toggle() {
    let ui = window();
    ui.invoke_toggle_sidebar();
    wait(500);
    assert_eq!(ui.get_material_sidebar_width(), 0.0);
    // ⌘F lands in the sidebar's field: it has to be there.
    ui.invoke_focus_search();
    assert!(!ui.get_sidebar_hidden());
    wait(500);
    assert_eq!(ui.get_material_sidebar_width(), 236.0);
}

#[test]
fn a_dragged_width_is_kept_across_a_collapse() {
    let ui = window();
    ui.set_sidebar_w(300.0);
    wait(50);
    ui.invoke_toggle_sidebar();
    wait(500);
    ui.invoke_toggle_sidebar();
    wait(500);
    assert_eq!(ui.get_material_sidebar_width(), 300.0);
}

/// The account sheet's centre (the card is centred, a little above the middle).
const CARD: (f32, f32) = (600.0, 370.0);

#[test]
fn the_account_sheet_pops_in_and_out_quickly() {
    use crate::Pages;
    let ui = window();
    let pages = ui.global::<Pages>();

    // The card is in place from the start (it grows from 96 % and fades, it doesn't travel):
    // a click on it is its own, not the dimming's, and a click beside it closes the sheet.
    pages.set_sheet(2);
    wait(1);
    wait(200);
    click(&ui, CARD.0, CARD.1);
    assert_eq!(pages.get_sheet(), 2, "the card is where it should be");

    // Closing: the sheet stays a moment while it fades (and still takes the clicks), then goes.
    pages.set_sheet(0);
    wait(1);
    wait(60);
    click(&ui, TOGGLE_OPEN.0, TOGGLE_OPEN.1);
    assert!(!ui.get_sidebar_hidden(), "the leaving sheet still covers the window");
    wait(250);
    click(&ui, TOGGLE_OPEN.0, TOGGLE_OPEN.1);
    assert!(ui.get_sidebar_hidden(), "and is gone after its 150 ms");
}

/// The native menu bar is rebuilt (and an open menu closed) when anything its entries read
/// turns dirty. Playback ticks move `now` constantly; the menus must not hear them.
#[test]
fn playback_ticks_do_not_dirty_what_the_menu_bar_reads() {
    let ui = window();
    let mut now = ui.get_now();
    now.present = true;
    now.playing = true;
    ui.set_now(now.clone());
    wait(50);

    let read = || {
        (ui.get_menu_playing(), ui.get_menu_present(), ui.get_menu_shuffle(), ui.get_menu_muted(), ui.get_menu_repeat())
    };
    let tracker: std::pin::Pin<Box<PropertyTracker<false>>> = Box::pin(PropertyTracker::default());
    assert_eq!(tracker.as_ref().evaluate(read), (true, true, false, false, 0));
    assert!(!tracker.is_dirty());

    for i in 1..20 {
        ui.set_now_progress(i as f32 / 20.0);
        ui.set_now_elapsed(format!("0:{i:02}").into());
        wait(100);
    }
    assert!(!tracker.is_dirty(), "ticks leave the menu bar alone");

    // A real change still reaches it (the Play / Pause title).
    now.playing = false;
    ui.set_now(now);
    wait(50);
    assert!(tracker.is_dirty());
    assert!(!tracker.as_ref().evaluate(read).0);
}

/// The Account menu follows the sign-in through its own plain property: the account
/// refreshes (which set the same value again) leave the menu bar alone, a sign-out reaches it.
#[test]
fn the_account_menu_hears_a_sign_out_and_not_a_refresh() {
    let ui = window();
    let pages = ui.global::<Pages>();
    pages.set_signed_in(true);
    wait(50);
    let tracker: std::pin::Pin<Box<PropertyTracker<false>>> = Box::pin(PropertyTracker::default());
    assert!(tracker.as_ref().evaluate(|| ui.get_menu_signed_in()));
    for _ in 0..5 {
        pages.set_signed_in(true);
        wait(50);
    }
    assert!(!tracker.is_dirty(), "a refresh with the same answer leaves the menus alone");
    pages.set_signed_in(false);
    wait(50);
    assert!(!tracker.as_ref().evaluate(|| ui.get_menu_signed_in()), "the sign-out reaches the menu");
    // The entries read the mirror, never the global itself.
    let source = include_str!("../ui/app.slint");
    let menu = &source[source.find("    MenuBar {").expect("the menu bar")..];
    assert!(!menu.contains("Pages.signed-in"), "the menu bar reads Pages.signed-in directly");
}

/// The entries themselves may only read those plain properties (and what changes by hand):
/// reading `now` directly in a title or `enabled` would bring the ticks back.
#[test]
fn the_menu_bar_entries_do_not_read_the_player_state_directly() {
    let source = include_str!("../ui/app.slint");
    let menu = &source[source.find("    MenuBar {").expect("the menu bar")..];
    for line in menu.lines().filter(|l| !l.contains("activated")) {
        assert!(!line.contains("root.now"), "reads `now` in the menu bar: {line}");
    }
}

/// The toolbar is the title bar: a press on its empty space asks to move the window (and a
/// double-click runs the title-bar action), but a press on one of its items doesn't.
#[test]
fn the_empty_toolbar_drags_the_window_and_its_items_dont() {
    use std::cell::Cell;
    use std::rc::Rc;
    let ui = window();
    let drags = Rc::new(Cell::new(0));
    let doubles = Rc::new(Cell::new(0));
    let d = drags.clone();
    ui.on_window_drag(move || d.set(d.get() + 1));
    let d = doubles.clone();
    ui.on_window_double_clicked(move || d.set(d.get() + 1));

    // Empty space right of the title (the detail's toolbar) and above the sidebar's search.
    click(&ui, 700.0, 26.0);
    assert_eq!(drags.get(), 1, "empty toolbar space starts a window drag");
    click(&ui, 140.0, 40.0);
    assert_eq!(drags.get(), 2, "the strip over the sidebar too");

    // The sidebar toggle takes its own click.
    click(&ui, TOGGLE_OPEN.0, TOGGLE_OPEN.1);
    assert_eq!(drags.get(), 2, "a toolbar item isn't a drag");
    assert!(ui.get_sidebar_hidden());

    // Two quick clicks on empty space: the title-bar action.
    click(&ui, 700.0, 26.0);
    wait(50);
    click(&ui, 700.0, 26.0);
    assert_eq!(doubles.get(), 1, "a double-click runs the title-bar action");
}

/// The drawn bar answers to Alt and Ctrl and to its own menus — to nothing else. A track's
/// … menu (any popup: `Pages.menu-open`) must not summon File/View/Playback/Go over the page.
#[test]
fn a_popup_never_reveals_the_menu_bar_only_the_bars_own_menus_do() {
    let ui = window();
    let pages = ui.global::<Pages>();
    ui.set_menu_in_window(true);
    wait(400);
    assert_eq!(ui.get_menu_row_height(), 0.0, "the bar is away without Alt or Ctrl");

    // What any popup does (ContextMenu, the token help): marks `menu-open` and nothing else.
    pages.set_menu_open(true);
    wait(400);
    assert_eq!(ui.get_menu_row_height(), 0.0, "a track's … menu doesn't spring the bar");
    pages.set_menu_open(false);

    // What the bar's own AppMenu does: `app-menu-open` holds the row up.
    pages.set_app_menu_open(true);
    wait(400);
    assert_eq!(ui.get_menu_row_height(), 40.0, "an open app menu holds the bar up");
    pages.set_app_menu_open(false);
    wait(400);
    assert_eq!(ui.get_menu_row_height(), 0.0, "it goes again when the menu closes");
}
