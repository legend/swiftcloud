//! The Unavailable page keeps only the lines near the window (a headless window).
//!
//! 172 lines (the user's library has 172 removed tracks) used to be 172 rows, each with a
//! cover, a menu and a tip, and the page scrolled at four frames a second. The lines now
//! come from `RowWindow`: the count of live rows stays a screenful whatever the length, and
//! follows the scroll.

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{AppWindow, PageKind, Pages, UnavailableRow};

/// A title, then `n` tracks, ten in each group.
fn lines(n: usize) -> Vec<UnavailableRow> {
    let mut out = Vec::new();
    for g in 0..n.div_ceil(10) {
        out.push(UnavailableRow { header: true, title: format!("Group {g}").into(), ..Default::default() });
        let size = (n - g * 10).min(10);
        for i in 0..size {
            out.push(UnavailableRow {
                title: format!("Track {g}.{i}").into(),
                subtitle: "Artist".into(),
                known: true,
                noticed: "Oct 1".into(),
                group: g as i32,
                index: i as i32,
                last: i + 1 == size,
                ..Default::default()
            });
        }
    }
    out
}

fn window(n: usize) -> (AppWindow, usize) {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    crate::virtual_rows::install(&ui);
    ui.window().set_size(slint::LogicalSize::new(1200.0, 800.0));
    let pages = ui.global::<Pages>();
    let rows = lines(n);
    let total = rows.len();
    pages.set_unavailable(ModelRc::new(VecModel::from(rows)));
    pages.set_kind(PageKind::Unavailable);
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(100));
    (ui, total)
}

#[test]
fn a_long_list_instantiates_a_screenful_and_follows_the_scroll() {
    let (ui, total) = window(172);
    let pages = ui.global::<Pages>();
    assert_eq!(total, 190, "172 tracks and 18 group titles");
    let live = pages.get_live_rows();
    assert!((10..40).contains(&live), "{live} rows of {total} instantiated");
    assert_eq!(pages.get_first_row(), 0, "the top of the list");

    // Scrolled to the end through the same token the keyboard uses: the last lines exist.
    pages.set_scroll_delta(-1_000_000.0);
    pages.set_scroll_token(pages.get_scroll_token() + 1);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(100));
    assert_eq!(pages.get_live_rows(), live, "a screenful at the end too");
    assert_eq!(pages.get_first_row() + pages.get_live_rows(), total as i32, "the window ends with the list");
    assert!(pages.get_scroll_y() < -3000.0, "it did scroll ({})", pages.get_scroll_y());
}

#[test]
fn a_short_list_exists_in_full() {
    let (ui, total) = window(3);
    assert_eq!(total, 4, "a title and three tracks");
    let pages = ui.global::<Pages>();
    assert_eq!((pages.get_live_rows(), pages.get_first_row()), (4, 0));
}
