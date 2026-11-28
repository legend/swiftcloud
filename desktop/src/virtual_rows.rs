//! Which rows of a long list exist (`RowWindow` in ui/pages/parts.slint calls this).
//!
//! A list of thousands of rows instantiates only `slots` row elements: the ones that can
//! be seen through the page, plus `overscan` rows each side. Instance `k` shows the row
//! `row_of(first, slots, k)`, which keeps a row in the same instance for as long as it
//! stays in the window, so scrolling by one row rebinds one instance, and a row being
//! dragged keeps its element while the page autoscrolls. Pure, so it's unit-tested here.

use slint::ComponentHandle;

use crate::{covers, AppWindow, Pages, RowSpan};

/// The window's callbacks for long lists: which rows exist, which row an instance shows,
/// and a row's cover (`covers.rs`).
pub fn install(ui: &AppWindow) {
    let pages = ui.global::<Pages>();
    pages.on_cover(|list, row, _generation| covers::lookup(&list, row.max(0) as usize));
    pages.on_row_span(|count, row_height, list_top, view_top, view_height, overscan| {
        let s = span(count, row_height, list_top, view_top, view_height, overscan);
        RowSpan { first: s.first, slots: s.slots }
    });
    pages.on_row_of(row_of);
}

/// The window of rows to instantiate: `first` is the first row, `slots` the instances.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub first: i32,
    pub slots: i32,
}

/// The rows of a list of `count` rows `row_height` points tall whose top edge is at window y
/// `list_top`, shown through the page that runs from window y `view_top` for `view_height`.
pub fn span(count: i32, row_height: f32, list_top: f32, view_top: f32, view_height: f32, overscan: i32) -> Span {
    let count = count.max(0);
    if count == 0 || row_height <= 0.0 {
        return Span { first: 0, slots: 0 };
    }
    let overscan = overscan.max(0);
    let visible = (view_height / row_height).ceil().max(0.0) as i32;
    let slots = count.min(visible + 2 * overscan + 1);
    let scrolled_past = ((view_top - list_top) / row_height).floor() as i32;
    let first = (scrolled_past - overscan).clamp(0, count - slots);
    Span { first, slots }
}

/// The row instance `k` (0..slots) shows: the one row of the window whose index is `k`
/// modulo `slots`.
pub fn row_of(first: i32, slots: i32, k: i32) -> i32 {
    first + (k - first).rem_euclid(slots.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: f32 = 48.0;

    #[test]
    fn a_short_list_exists_in_full() {
        let s = span(12, ROW, 242.0, 52.0, 748.0, 6);
        assert_eq!(s, Span { first: 0, slots: 12 });
    }

    #[test]
    fn a_long_list_keeps_a_screenful_and_the_overscan_whatever_its_length() {
        // 748 pt of page = 16 rows (15.6 rounded up), 6 either side, one for the partial row.
        for count in [100, 5_000, 500_000] {
            let s = span(count, ROW, 242.0, 52.0, 748.0, 6);
            assert_eq!(s.slots, 16 + 12 + 1, "count {count}");
            assert_eq!(s.first, 0, "at the top");
        }
    }

    #[test]
    fn the_window_follows_the_scroll_and_stays_inside_the_list() {
        let at = |scrolled: f32| span(5_000, ROW, 242.0 - scrolled, 52.0, 748.0, 6);
        // Scrolled 960 pt: the list's top is at -718, so row 16 meets the page's top edge (52)
        // and row 31 its bottom edge: both are in, with the overscan around them.
        let s = at(20.0 * ROW);
        assert_eq!((s.first, s.slots), (10, 29));
        assert!(s.first <= 16 && 31 < s.first + s.slots, "{s:?}");
        // Past the end, the last rows stay in.
        let end = at(5_000.0 * ROW);
        assert_eq!(end.first + end.slots, 5_000);
        // Above the start (rubber band), the first rows.
        assert_eq!(at(-300.0).first, 0);
    }

    #[test]
    fn every_row_of_the_window_has_exactly_one_instance() {
        for first in [0, 1, 7, 4_971] {
            for slots in [1, 5, 29] {
                let mut rows: Vec<i32> = (0..slots).map(|k| row_of(first, slots, k)).collect();
                rows.sort_unstable();
                assert_eq!(rows, (first..first + slots).collect::<Vec<_>>(), "first {first}, slots {slots}");
            }
        }
    }

    #[test]
    fn scrolling_by_one_row_moves_one_instance() {
        let slots = 29;
        for first in 0..100 {
            let before: Vec<i32> = (0..slots).map(|k| row_of(first, slots, k)).collect();
            let after: Vec<i32> = (0..slots).map(|k| row_of(first + 1, slots, k)).collect();
            let moved = before.iter().zip(&after).filter(|(a, b)| a != b).count();
            assert_eq!(moved, 1, "first {first}");
        }
    }

    #[test]
    fn empty_and_degenerate_lists_make_no_rows() {
        assert_eq!(span(0, ROW, 0.0, 52.0, 748.0, 6).slots, 0);
        assert_eq!(span(-3, ROW, 0.0, 52.0, 748.0, 6).slots, 0);
        assert_eq!(span(10, 0.0, 0.0, 52.0, 748.0, 6).slots, 0);
        // A window not laid out yet (no height): the overscan alone, never more than the list.
        assert_eq!(span(100, ROW, 0.0, 0.0, 0.0, 6), Span { first: 0, slots: 13 });
        assert_eq!(row_of(0, 0, 0), 0, "no division by zero");
    }
}
