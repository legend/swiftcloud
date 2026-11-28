//! The queue panel's "Clear" sits at the header's trailing edge (the classic app's
//! `Spacer()` before it), not halfway along the row where a stretching link left it.

use i_slint_backend_testing::ElementHandle;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{AppWindow, Pages, QueueRow};

#[test]
fn clear_sits_at_the_trailing_edge() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1200.0, 800.0));
    let pages = ui.global::<Pages>();
    let row = |title: &str| QueueRow { title: title.into(), duration: "1:27".into(), ..Default::default() };
    pages.set_queue_now(ModelRc::new(VecModel::from(vec![QueueRow { current: true, ..row("Now") }])));
    pages.set_queue_next(ModelRc::new(VecModel::from(vec![row("Next")])));
    pages.set_queue_title("Liked Tracks".into());
    pages.set_show_queue(true);
    ui.show().unwrap();

    let find = |label: &str| {
        let el = ElementHandle::find_by_accessible_label(&ui, label).next().unwrap_or_else(|| panic!("no {label}"));
        let (p, s) = (el.absolute_position(), el.size());
        (p.x, p.x + s.width)
    };
    // The word is drawn from the link's left edge, so the link must be just as wide as it.
    let (clear_left, clear_right) = find("Clear");
    assert!(clear_right - clear_left < 40.0, "Clear spans {clear_left}…{clear_right}");
    let panel = ElementHandle::find_by_element_type_name(&ui, "QueuePanel").next().expect("the panel");
    let panel_right = panel.absolute_position().x + panel.size().width;
    // The list's 6 px inset, the column's 4 px padding, then the header's 8 px (the durations').
    assert!((panel_right - 18.0 - clear_right).abs() < 1.0, "Clear ends at {clear_right}, panel at {panel_right}");
}
