//! The scrollbars drag the page (a Linux ask: every GTK/Qt app has one): track clicks
//! jump, the thumb drags proportionally. Headless, like row_hover_tests: pointer events
//! dispatched to the window only.

use i_slint_backend_testing::ElementHandle;
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition, ModelRc, VecModel};

use crate::{AppWindow, PageKind, PageTrack, Pages, TrackItem};

fn wait(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(ms));
}

fn at(ui: &AppWindow, (x, y): (f32, f32)) {
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
    wait(50);
}

fn item(title: &str) -> TrackItem {
    TrackItem {
        title: title.into(),
        artist: "Artist".into(),
        plays: "3.8M".into(),
        duration: "3:21".into(),
        number: "1".into(),
        ..Default::default()
    }
}

/// Centre (window coordinates) of the first element with this id.
fn centre(ui: &AppWindow, id: &str) -> (f32, f32) {
    let el = ElementHandle::find_by_element_id(ui, id).next().unwrap_or_else(|| panic!("no element {id}"));
    let (p, s) = (el.absolute_position(), el.size());
    (p.x + s.width / 2.0, p.y + s.height / 2.0)
}

fn window() -> AppWindow {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.global::<Pages>().on_row_span(|count, row_height, list_top, view_top, view_height, overscan| {
        let s = crate::virtual_rows::span(count, row_height, list_top, view_top, view_height, overscan);
        crate::RowSpan { first: s.first, slots: s.slots }
    });
    ui.global::<Pages>().on_row_of(crate::virtual_rows::row_of);
    ui.window().set_size(slint::LogicalSize::new(1200.0, 800.0));
    // RowWindow's span math reads Pages.window-height (app.slint keeps it in sync with
    // the window's height; the headless window doesn't run that binding by itself).
    ui.global::<Pages>().set_window_height(800.0);
    ui.show().unwrap();
    ui
}

fn drag(ui: &AppWindow, from: (f32, f32), to: (f32, f32)) {
    let button = slint::platform::PointerEventButton::Left;
    let pos = |p: (f32, f32)| LogicalPosition::new(p.0, p.1);
    at(ui, from);
    ui.window().dispatch_event(WindowEvent::PointerPressed { position: pos(from), button });
    wait(16);
    eprintln!("  pressed at {from:?} scroll-y now {}", ui.global::<Pages>().get_scroll_y());
    let steps = 12;
    for i in 1..=steps {
        let x = from.0 + (to.0 - from.0) * i as f32 / steps as f32;
        let y = from.1 + (to.1 - from.1) * i as f32 / steps as f32;
        ui.window().dispatch_event(WindowEvent::PointerMoved { position: pos((x, y)) });
        wait(8);
    }
    ui.window().dispatch_event(WindowEvent::PointerReleased { position: pos(to), button });
    wait(50);
}

fn page_track(title: &str) -> PageTrack {
    PageTrack { item: item(title), ..Default::default() }
}

/// The likes page's own scrollbar (app.slint, `bar`): 200 rows make it show.
#[test]
fn likes_scrollbar_track_click_jumps_and_thumb_drags() {
    let ui = window();
    ui.set_tracks(ModelRc::new(VecModel::from((0..200).map(|i| item(&format!("T{i}"))).collect::<Vec<_>>())));
    wait(100);
    let pages = ui.global::<Pages>();
    pages.set_kind(PageKind::Likes);
    wait(100);
    let bar = centre(&ui, "AppWindow::bar");
    eprintln!("bar at {bar:?}");
    // 1) A pure track click (press+release, no move) below the grip: jumps.
    let track_y = bar.1 + 120.0;
    drag(&ui, (bar.0, track_y), (bar.0, track_y));
    wait(100);
    let y1: f64 = pages.get_scroll_y().into();
    eprintln!("after track click y1={y1}");
    assert!(y1 < -300.0, "track click must scroll, got {y1}");
    // 2) Grab the grip (wherever it now is) and drag it up: the page follows.
    let bar_el = i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "AppWindow::bar").next().expect("bar");
    let (bp, bs) = (bar_el.absolute_position(), bar_el.size());
    // The grip sits at the visible share of the content: |y1| / content-height.
    let content_h = 200.0 * 46.0; // 200 rows at the row height the theme uses
    let frac = ((-y1) as f32) / content_h;
    let thumb = (bp.x + bs.width / 2.0, bp.y + frac * bs.height + 14.0);
    eprintln!("thumb at {thumb:?} y1 {y1}");
    drag(&ui, thumb, (thumb.0, thumb.1 - 150.0));
    wait(100);
    let y2: f64 = pages.get_scroll_y().into();
    assert!(y2 > y1, "thumb drag must scroll back up: {y1} -> {y2}");
}

/// A PageScroll page (the playlist page, with a TrackListView and hero): the page's
/// scrollbar lives in PageHost (a Slint 1.18 inheritance bug leaves a conditional child
/// of PageScroll without an item-tree slot — it instantiates but is never rendered or
/// found), so the bar is PageHost::bar and drives the page through the scroll channel.
#[test]
fn playlist_page_scrollbar_shows_and_track_click_jumps() {
    let ui = window();
    let pages = ui.global::<Pages>();
    // 268 tracks like the user's "table of contents"; the hero makes the page render
    // its real layout (the header is part of the scrolled column).
    let tracks: Vec<PageTrack> = (0..268).map(|i| page_track(&format!("T{i}"))).collect();
    pages.set_main_tracks(ModelRc::new(VecModel::from(tracks)));
    pages.set_hero(crate::HeroData { title: "Test Playlist".into(), ..Default::default() });
    pages.set_kind(PageKind::Playlist);
    pages.set_phase(0);
    wait(100);
    // The page scrollbar (PageHost's `bar`; the likes page's own is AppWindow::bar).
    let bar = centre(&ui, "PageHost::bar");
    let track_y = bar.1 + 120.0;
    drag(&ui, (bar.0, track_y), (bar.0, track_y));
    wait(100);
    let y: f64 = pages.get_scroll_y().into();
    assert!(y < -300.0, "track click must scroll the playlist page, got {y}");
    // The grip followed the scroll: it sits at the scrolled share of the track.
    let bar_el =
        i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "PageHost::bar").next().expect("PageHost::bar");
    let (bp, bs) = (bar_el.absolute_position(), bar_el.size());
    let grip = i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "PageHost::grip")
        .next()
        .expect("PageHost::grip");
    let (gp, gs) = (grip.absolute_position(), grip.size());
    assert!(gp.y > bp.y, "grip must sit below the track's top after scrolling, at {}", gp.y - bp.y);
    let travel = bs.height - gs.height;
    assert!(travel > 0.0, "268 tracks must overflow the page");
    let pch: f64 = pages.get_page_content_height().into();
    let expected = bp.y + ((-y as f32) / pch as f32) * bs.height;
    assert!((gp.y - expected).abs() < 20.0, "grip at {}, expected near {}", gp.y, expected);
    // 2) Grab the grip and drag it up: the page follows.
    let thumb = (bp.x + bs.width / 2.0, gp.y + gs.height / 2.0);
    drag(&ui, thumb, (thumb.0, thumb.1 - 150.0));
    wait(100);
    let y2: f64 = pages.get_scroll_y().into();
    assert!(y2 > y, "thumb drag must scroll back up: {y} -> {y2}");
}
