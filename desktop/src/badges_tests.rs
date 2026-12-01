//! The Badges view of Liked Tracks, headless: pointer and key events dispatched to the window
//! only. What a list row does, a card does; thousands of tracks make a screenful of cards.

use std::cell::RefCell;
use std::rc::Rc;

use i_slint_backend_testing::ElementHandle;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, ModelRc, VecModel};

use crate::{AppWindow, Pages, TrackItem};

type Log = Rc<RefCell<Vec<String>>>;

fn wait(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(ms));
}

thread_local! {
    /// The test platform is set up once a thread; a test may have several windows.
    static READY: () = i_slint_backend_testing::init_no_event_loop();
}

fn window(tracks: usize, width: f32) -> (AppWindow, Log) {
    READY.with(|()| ());
    let ui = AppWindow::new().unwrap();
    let g = ui.global::<Pages>();
    crate::virtual_rows::install(&ui);
    ui.window().set_size(slint::LogicalSize::new(width, 800.0));
    g.set_window_height(800.0);
    let items =
        (0..tracks).map(|i| TrackItem { title: format!("T{i}").into(), artist: "Artist".into(), ..Default::default() });
    ui.set_tracks(ModelRc::new(VecModel::from(items.collect::<Vec<_>>())));
    ui.set_likes_view(1);
    let log = Log::default();
    macro_rules! tell {
        ($to:expr, $on:ident, $fmt:literal $(, $arg:ident)*) => {{
            let log = log.clone();
            $to.$on(move |$($arg),*| log.borrow_mut().push(format!($fmt $(, $arg)*)));
        }};
    }
    tell!(ui, on_play_track, "play {}", i);
    tell!(ui, on_toggle_like, "like {}", i);
    tell!(ui, on_toggle_pick, "pick {}", i);
    tell!(ui, on_likes_view_picked, "view {}", v);
    tell!(g, on_select, "select {} {} {} {}", list, i, shift, ctrl);
    tell!(g, on_select_for_menu, "menu {} {}", list, i);
    tell!(g, on_select_move, "move {} {}", by, extend);
    tell!(g, on_drop_track, "drop {} {} {}", list, from, to);
    ui.show().unwrap();
    wait(100);
    (ui, log)
}

fn taken(log: &Log) -> Vec<String> {
    std::mem::take(&mut *log.borrow_mut())
}

/// The visible cards' top-left corners and sizes, in reading order.
fn cards(ui: &AppWindow) -> Vec<(f32, f32, f32, f32)> {
    let mut v: Vec<_> = ElementHandle::find_by_element_type_name(ui, "BadgeCard")
        .filter(|e| e.accessible_label().is_some_and(|l| l.starts_with('T')))
        .map(|e| (e.absolute_position(), e.size()))
        .map(|(p, s)| (p.x, p.y, s.width, s.height))
        .collect();
    v.sort_by(|a, b| (a.1, a.0).partial_cmp(&(b.1, b.0)).unwrap());
    v
}

fn at(ui: &AppWindow, x: f32, y: f32) {
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
    wait(20);
}

fn press(ui: &AppWindow, x: f32, y: f32, button: PointerEventButton) {
    at(ui, x, y);
    ui.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(x, y), button });
}

fn release(ui: &AppWindow, x: f32, y: f32, button: PointerEventButton) {
    ui.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(x, y), button });
    wait(20);
}

fn click(ui: &AppWindow, x: f32, y: f32) {
    press(ui, x, y, PointerEventButton::Left);
    release(ui, x, y, PointerEventButton::Left);
    // No double click with the next.
    wait(800);
}

#[test]
fn a_card_does_what_a_row_does() {
    let (ui, log) = window(30, 1200.0);
    let all = cards(&ui);
    let (x, y, w, h) = all[1];
    assert!(w >= 146.0 && h > w, "{w} x {h}");
    // Off the play button, which is in the middle of the cover.
    let middle = (x + w / 2.0, y + w * 0.12);
    click(&ui, middle.0, middle.1);
    assert_eq!(taken(&log), ["select likes 1 false false"]);
    // Twice: plays.
    for _ in 0..2 {
        press(&ui, middle.0, middle.1, PointerEventButton::Left);
        release(&ui, middle.0, middle.1, PointerEventButton::Left);
    }
    assert!(taken(&log).contains(&"play 1".to_string()));
    wait(800);
    // Its buttons, shown by the hover, are their own.
    click(&ui, x + w / 2.0, y + w / 2.0);
    assert_eq!(taken(&log), ["play 1"], "the circle");
    click(&ui, x + w / 2.0 + w * 0.17, y + w / 2.0);
    assert_eq!(taken(&log), ["play 1"], "all of it");
    click(&ui, x + w - 28.0, y + w - 28.0);
    assert_eq!(taken(&log), ["select likes 1 false false"], "a corner isn't it");
    let d = ElementHandle::find_by_element_type_name(&ui, "PlayCircle").map(|e| e.size().width).fold(0.0, f32::max);
    assert!(d >= 48.0 && d <= w * 0.4, "{d} on {w}");
    click(&ui, x + 18.0, y + 18.0);
    assert_eq!(taken(&log), ["pick 1"], "the box");
    click(&ui, x + 7.0, y + w + 16.0);
    assert_eq!(taken(&log), ["like 1"], "the heart");
    // The text is the card's.
    click(&ui, x + w / 2.0, y + w + 34.0);
    assert_eq!(taken(&log), ["select likes 1 false false"]);
    press(&ui, middle.0, middle.1, PointerEventButton::Right);
    assert_eq!(taken(&log), ["menu likes 1"]);
}

#[test]
fn a_card_can_be_dragged_to_a_playlist() {
    let (ui, log) = window(30, 1200.0);
    let (x, y, w, _) = cards(&ui)[2];
    let g = ui.global::<Pages>();
    press(&ui, x + w / 2.0, y + w / 2.0, PointerEventButton::Left);
    at(&ui, x + w / 2.0 + 20.0, y + w / 2.0);
    assert!(g.get_drag_out());
    assert_eq!(g.get_drag_label(), "T2");
    g.set_drop_target(4);
    release(&ui, 60.0, 500.0, PointerEventButton::Left);
    assert!(!g.get_drag_out());
    assert_eq!(taken(&log), ["drop likes 2 4"], "dropped, not selected");
}

#[test]
fn thousands_of_tracks_make_a_screenful_of_cards() {
    for (n, width) in [(5_000, 1200.0), (5_000, 1900.0), (500, 900.0)] {
        let (ui, _) = window(n, width);
        let columns = ui.global::<Pages>().get_badge_columns() as usize;
        let seen = cards(&ui);
        assert!(
            columns >= 3 && seen.len() >= 2 * columns && seen.len() < 100,
            "{columns} columns, {} cards",
            seen.len()
        );
        // Side by side, none over another, all inside the page.
        assert!(seen.iter().take(columns).all(|c| c.1 == seen[0].1), "one line");
        assert!(seen.windows(2).take(columns - 1).all(|p| p[1].0 >= p[0].0 + p[0].2 + 20.0));
        assert!(seen.iter().all(|c| c.0 + c.2 <= width));
        // Scrolled a long way down, as many, further on.
        let g = ui.global::<Pages>();
        g.set_scroll_delta(-20_000.0);
        g.set_scroll_token(g.get_scroll_token() + 1);
        wait(50);
        let later = cards(&ui);
        assert!(later.len() >= 2 * columns && later.len() < 100);
        assert!(later.iter().any(|c| c.1 > 0.0 && c.1 < 800.0), "in view");
    }
}

#[test]
fn the_last_line_is_only_as_long_as_the_tracks() {
    let (ui, log) = window(7, 1200.0);
    let columns = ui.global::<Pages>().get_badge_columns() as usize;
    let seen = cards(&ui);
    assert_eq!(seen.len(), 7);
    // Where an eighth would be, nothing answers.
    let (first, last) = (seen[0], seen[6]);
    assert!(7 % columns != 0, "{columns}");
    let step = seen[1].0 - seen[0].0;
    click(&ui, last.0 + step + first.2 / 2.0, last.1 + first.2 / 2.0);
    assert_eq!(taken(&log), Vec::<String>::new());
    // No tracks (a filter that matches nothing): no cards, no division by zero.
    ui.set_tracks(ModelRc::default());
    wait(50);
    assert!(cards(&ui).is_empty());
}

#[test]
fn the_arrows_move_by_cards() {
    let (ui, log) = window(30, 1200.0);
    let columns = ui.global::<Pages>().get_badge_columns();
    let key = |k: Key| {
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: k.into() });
        ui.window().dispatch_event(WindowEvent::KeyReleased { text: k.into() });
        taken(&log)
    };
    assert_eq!(key(Key::DownArrow), [format!("move {columns} false")]);
    assert_eq!(key(Key::UpArrow), [format!("move {} false", -columns)]);
    assert_eq!(key(Key::RightArrow), ["move 1 false"]);
    assert_eq!(key(Key::LeftArrow), ["move -1 false"]);
    // As a list again: one row.
    ui.set_likes_view(0);
    wait(50);
    assert_eq!(key(Key::DownArrow), ["move 1 false"]);
    assert_eq!(key(Key::RightArrow), Vec::<String>::new());
}

/// The card the arrows reached is scrolled into view, and no further than needed.
#[test]
fn the_selected_card_stays_in_view() {
    let (ui, _) = window(400, 1200.0);
    let g = ui.global::<Pages>();
    for row in [300, 12, 399, 0] {
        g.set_reveal_list("likes".into());
        g.set_reveal_row(row);
        g.set_reveal_token(g.get_reveal_token() + 1);
        wait(50);
        let card = ElementHandle::find_by_accessible_label(&ui, &format!("T{row}, Artist")).next().unwrap();
        let (p, s) = (card.absolute_position(), card.size());
        assert!(p.y >= 40.0 && p.y + s.height <= 800.0, "{row}: {} to {}", p.y, p.y + s.height);
    }
}

#[test]
fn the_selector_switches_and_goes_back_to_the_top() {
    let (ui, log) = window(400, 1200.0);
    let g = ui.global::<Pages>();
    let pick = |name: &str| {
        // The sidebar's own rows have other names.
        let b = ElementHandle::find_by_accessible_label(&ui, name).next().unwrap();
        let (p, s) = (b.absolute_position(), b.size());
        click(&ui, p.x + s.width / 2.0, p.y + s.height / 2.0);
        taken(&log)
    };
    assert_eq!(pick("Badges"), Vec::<String>::new(), "it is on already");
    assert_eq!(pick("List"), ["view 0"]);
    assert!(cards(&ui).is_empty());
    assert!(ElementHandle::find_by_element_type_name(&ui, "TrackRow").next().is_some());
    g.set_scroll_delta(-300.0);
    assert_eq!(pick("Badges"), ["view 1"]);
    assert!(ElementHandle::find_by_element_type_name(&ui, "TrackRow").next().is_none());
    assert_eq!((g.get_scroll_y(), cards(&ui).is_empty()), (0.0, false));
    // Parity pictures are of the classic app, which has one view.
    ui.global::<crate::Look>().set_screenshot(true);
    wait(50);
    assert!(cards(&ui).is_empty());
}
