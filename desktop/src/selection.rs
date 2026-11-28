//! Row selection of a track list (SwiftUI `List(selection:)`): click selects one row,
//! ⌘/Ctrl-click toggles, Shift-click extends from the anchor, ↑/↓ move (Shift extends).
//! Pure, so it's unit-tested; `pages/selection.rs` applies it to the window's lists.

use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub rows: BTreeSet<usize>,
    /// Where a Shift range starts, and the row the keyboard moves from.
    anchor: Option<usize>,
    cursor: Option<usize>,
}

fn range(a: usize, b: usize) -> impl Iterator<Item = usize> {
    a.min(b)..=a.max(b)
}

impl Selection {
    /// A click on `row`.
    pub fn click(&mut self, row: usize, shift: bool, ctrl: bool) {
        match (shift, ctrl) {
            (true, extend) => {
                let from = *self.anchor.get_or_insert(row);
                if !extend {
                    self.rows.clear();
                }
                self.rows.extend(range(from, row));
                self.cursor = Some(row);
            }
            (false, true) => {
                if !self.rows.remove(&row) {
                    self.rows.insert(row);
                }
                self.anchor = Some(row);
                self.cursor = Some(row);
            }
            (false, false) => {
                self.rows.clear();
                self.rows.insert(row);
                self.anchor = Some(row);
                self.cursor = Some(row);
            }
        }
    }

    /// ↑ / ↓ over a list of `len` rows: the row the cursor lands on (None: no rows).
    pub fn step(&mut self, delta: i32, extend: bool, len: usize) -> Option<usize> {
        if len == 0 {
            return None;
        }
        let last = len - 1;
        let to = match self.cursor {
            Some(c) => (c as i64 + i64::from(delta)).clamp(0, last as i64) as usize,
            None if delta > 0 => 0,
            None => last,
        };
        if extend {
            let from = *self.anchor.get_or_insert(self.cursor.unwrap_or(to));
            self.rows.clear();
            self.rows.extend(range(from, to));
        } else {
            self.rows.clear();
            self.rows.insert(to);
            self.anchor = Some(to);
        }
        self.cursor = Some(to);
        Some(to)
    }

    /// A right-click: a row outside the selection becomes the selection.
    pub fn for_menu(&mut self, row: usize) {
        if !self.rows.contains(&row) {
            self.click(row, false, false);
        }
    }

    /// The first selected row (Return plays it).
    pub fn first(&self) -> Option<usize> {
        self.rows.first().copied()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// A list that changed length drops its selection (`onChange(of: tracks.count)`).
    pub fn fit(&mut self, len: usize) {
        if self.rows.last().is_some_and(|&r| r >= len) {
            self.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(s: &Selection) -> Vec<usize> {
        s.rows.iter().copied().collect()
    }

    #[test]
    fn a_click_selects_one_row_and_ctrl_toggles() {
        let mut s = Selection::default();
        s.click(3, false, false);
        s.click(5, false, true);
        assert_eq!(rows(&s), [3, 5]);
        s.click(3, false, true);
        assert_eq!(rows(&s), [5]);
        s.click(7, false, false);
        assert_eq!(rows(&s), [7], "a plain click replaces");
    }

    #[test]
    fn shift_extends_from_the_anchor_either_way() {
        let mut s = Selection::default();
        s.click(4, false, false);
        s.click(7, true, false);
        assert_eq!(rows(&s), [4, 5, 6, 7]);
        s.click(2, true, false);
        assert_eq!(rows(&s), [2, 3, 4], "the anchor stays at 4");
        // Ctrl+Shift adds the range to what is there.
        s.click(10, false, true);
        s.click(12, true, true);
        assert_eq!(rows(&s), [2, 3, 4, 10, 11, 12]);
    }

    #[test]
    fn the_arrows_start_at_the_ends_and_stay_inside() {
        let mut s = Selection::default();
        assert_eq!(s.step(1, false, 5), Some(0), "down from nothing: the first row");
        let mut t = Selection::default();
        assert_eq!(t.step(-1, false, 5), Some(4), "up from nothing: the last");
        assert_eq!(s.step(-1, false, 5), Some(0), "not above the first");
        for _ in 0..9 {
            s.step(1, false, 5);
        }
        assert_eq!(rows(&s), [4], "not below the last");
        assert_eq!(Selection::default().step(1, false, 0), None);
    }

    #[test]
    fn shift_arrows_grow_and_shrink_the_range() {
        let mut s = Selection::default();
        s.click(2, false, false);
        s.step(1, true, 10);
        s.step(1, true, 10);
        assert_eq!(rows(&s), [2, 3, 4]);
        s.step(-1, true, 10);
        assert_eq!(rows(&s), [2, 3]);
        s.step(1, false, 10);
        assert_eq!(rows(&s), [4], "a plain arrow moves one row from the cursor");
    }

    #[test]
    fn a_right_click_keeps_a_selection_it_lands_in() {
        let mut s = Selection::default();
        s.click(1, false, false);
        s.click(3, false, true);
        s.for_menu(3);
        assert_eq!(rows(&s), [1, 3]);
        s.for_menu(8);
        assert_eq!(rows(&s), [8]);
        assert_eq!(s.first(), Some(8));
    }

    #[test]
    fn a_shorter_list_drops_the_selection() {
        let mut s = Selection::default();
        s.click(6, false, false);
        s.fit(10);
        assert_eq!(rows(&s), [6]);
        s.fit(6);
        assert!(s.rows.is_empty());
    }
}
