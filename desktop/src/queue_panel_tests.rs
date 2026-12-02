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

/// Up Next's covers are asked for by the rows that are drawn, never by laying out the
/// panel: a queue of 500 that asked for all its covers whenever one landed filled the
/// image cache on its own, and the page's covers and the queue's flickered for ever.
#[test]
fn laying_out_up_next_asks_for_no_cover() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1200.0, 800.0));
    let pages = ui.global::<Pages>();
    let asked = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = asked.clone();
    pages.on_cover(move |_, _, _| {
        count.set(count.get() + 1);
        slint::Image::default()
    });
    let row = |n: usize| QueueRow { title: format!("Track {n}").into(), has_image: true, ..Default::default() };
    pages.set_queue_now(ModelRc::new(VecModel::from(vec![QueueRow { current: true, ..row(0) }])));
    pages.set_queue_next(ModelRc::new(VecModel::from((1..=500).map(row).collect::<Vec<_>>())));
    pages.set_show_queue(true);
    ui.show().unwrap();
    let rows = ElementHandle::find_by_element_type_name(&ui, "QueueRowView").count();
    assert!(rows > 1, "the panel shows its rows ({rows})");
    assert_eq!(asked.get(), 0, "and none of them asked for its cover");
}
