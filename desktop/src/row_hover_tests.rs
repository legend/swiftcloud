//! Track rows keep their hover state (heart, ⋯, cover play overlay) while the pointer
//! is over those very controls.
//!
//! A headless window with pointer events dispatched to the window only (nothing touches
//! the real pointer). A control with its own `TouchArea` on top of the row's area takes the
//! hover from it, so a row that decides "hovered" from its own area alone would hide the
//! heart the moment the pointer reached it.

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

/// Centre (window coordinates) and computed opacity of the first element with this id.
fn find(ui: &AppWindow, id: &str) -> ((f32, f32), f32) {
    let el = ElementHandle::find_by_element_id(ui, id).next().unwrap_or_else(|| panic!("no element {id}"));
    let (p, s) = (el.absolute_position(), el.size());
    ((p.x + s.width / 2.0, p.y + s.height / 2.0), el.computed_opacity())
}

fn window() -> AppWindow {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    // The lists draw only the rows near the window; the arithmetic is Rust's.
    ui.global::<Pages>().on_row_span(|count, row_height, list_top, view_top, view_height, overscan| {
        let s = crate::virtual_rows::span(count, row_height, list_top, view_top, view_height, overscan);
        crate::RowSpan { first: s.first, slots: s.slots }
    });
    ui.global::<Pages>().on_row_of(crate::virtual_rows::row_of);
    ui.window().set_size(slint::LogicalSize::new(1200.0, 800.0));
    ui.show().unwrap();
    ui
}

fn heart_stays(ui: &AppWindow, row: &str) {
    let (heart, hidden) = find(ui, &format!("{row}::heart"));
    assert_eq!(hidden, 0.0, "{row}: the heart of an unliked row is hidden until hover");
    // On the row, away from the controls: the heart shows.
    at(ui, (heart.0 - 200.0, heart.1));
    assert_eq!(find(ui, &format!("{row}::heart")).1, 1.0, "{row}: shown while the row is hovered");
    // Onto the heart itself: still shown (and the pointer is over it).
    at(ui, heart);
    assert_eq!(find(ui, &format!("{row}::heart")).1, 1.0, "{row}: shown while the pointer is on the heart");
    // Off the row again: gone.
    at(ui, (5.0, 790.0));
    assert_eq!(find(ui, &format!("{row}::heart")).1, 0.0, "{row}: hidden once the pointer leaves");
}

#[test]
fn liked_tracks_row_keeps_its_heart_under_the_pointer() {
    let ui = window();
    ui.set_tracks(ModelRc::new(VecModel::from(vec![item("One"), item("Two")])));
    wait(100);
    heart_stays(&ui, "TrackRow");
    // The ⋯ on the row shows on hover and stays under the pointer too.
    let (more, _) = find(&ui, "TrackRow::more");
    at(&ui, more);
    assert_eq!(find(&ui, "TrackRow::more").1, 1.0, "shown while the pointer is on it");
    assert_eq!(find(&ui, "TrackRow::heart").1, 1.0, "and the heart with it");
}

#[test]
fn compact_row_keeps_its_heart_under_the_pointer() {
    let ui = window();
    let pages = ui.global::<Pages>();
    pages.set_kind(PageKind::Track);
    pages.set_side_tracks(ModelRc::new(VecModel::from(vec![
        PageTrack { item: item("One"), ..Default::default() },
        PageTrack { item: item("Two"), ..Default::default() },
    ])));
    wait(100);
    heart_stays(&ui, "CompactTrackRow");
}
