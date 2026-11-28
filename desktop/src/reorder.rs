//! Drag-to-reorder arithmetic, shared by Up Next and own playlists. A drop lands in a
//! *gap*: 0 is before the first row, n after the last. Pure, so it is tested here; the
//! lists (ui/pages/parts.slint, ui/overlays.slint) ask `drop_gap` and `edge_scroll`
//! through the `Pages` global, so the insertion line and the move agree by construction.

use std::collections::HashSet;

/// The row's index after it moves from `from` to `gap` (the gap counted in the list as it
/// was before the move, so a later gap shifts by one once the row has left).
pub fn target_index(from: usize, gap: usize) -> usize {
    if gap > from {
        gap - 1
    } else {
        gap
    }
}

/// Move `v[from]` to the gap `gap`. False (nothing moved) for an out-of-range row or gap,
/// and when the row would land where it already is (the gaps just above and below it).
pub fn move_within<T>(v: &mut [T], from: usize, gap: usize) -> bool {
    if from >= v.len() || gap > v.len() {
        return false;
    }
    let to = target_index(from, gap);
    if to == from {
        return false;
    }
    if to > from {
        v[from..=to].rotate_left(1);
    } else {
        v[to..=from].rotate_right(1);
    }
    true
}

/// The gap nearest to a pointer `y` below the list's top, for rows `row_h` tall and `n`
/// rows: the insertion line sits between rows, so the pointer snaps to the closest one.
pub fn drop_gap(y: f32, row_h: f32, n: usize) -> usize {
    if n == 0 || row_h <= 0.0 || y.is_nan() {
        return 0;
    }
    ((y / row_h).round().max(0.0) as usize).min(n)
}

/// How far a scroller moves per 16 ms tick (negative: up) while a row is dragged at window
/// `y` over a scroller spanning `top..bottom`: nothing in the middle, faster the nearer
/// the pointer is to an edge (or past it).
pub fn edge_scroll(y: f32, top: f32, bottom: f32) -> f32 {
    const ZONE: f32 = 48.0;
    const MAX: f32 = 16.0;
    if y.is_nan() || bottom <= top {
        return 0.0;
    }
    if y < top + ZONE {
        -MAX * ((top + ZONE - y) / ZONE).clamp(0.0, 1.0)
    } else if y > bottom - ZONE {
        MAX * ((y - (bottom - ZONE)) / ZONE).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// A playlist's full id list after the visible row `from` moved to `gap` of the visible
/// list. `shown` is the visible rows' ids (the tracks the app could resolve), a
/// subsequence of `full`; ids that are not shown (removed or private tracks) keep their
/// slots, so nothing the page cannot show is lost from the account's playlist.
pub fn reorder_visible(full: &[i64], shown: &[i64], from: usize, gap: usize) -> Option<Vec<i64>> {
    let mut moved = shown.to_vec();
    if !move_within(&mut moved, from, gap) {
        return None;
    }
    let visible: HashSet<i64> = shown.iter().copied().collect();
    let mut order = moved.into_iter();
    let merged: Vec<i64> =
        full.iter().map(|id| if visible.contains(id) { order.next().unwrap_or(*id) } else { *id }).collect();
    (merged.len() == full.len() && order.next().is_none()).then_some(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_later_gap_shifts_by_one() {
        assert_eq!(target_index(2, 0), 0);
        assert_eq!(target_index(2, 2), 2);
        assert_eq!(target_index(2, 3), 2);
        assert_eq!(target_index(2, 4), 3);
        assert_eq!(target_index(0, 5), 4);
    }

    #[test]
    fn rows_move_to_gaps() {
        let moved = |from, gap| {
            let mut v = vec!['a', 'b', 'c', 'd', 'e'];
            let did = move_within(&mut v, from, gap);
            (did, v.into_iter().collect::<String>())
        };
        assert_eq!(moved(0, 3), (true, "bcade".into()));
        assert_eq!(moved(3, 1), (true, "adbce".into()));
        assert_eq!(moved(1, 5), (true, "acdeb".into()));
        assert_eq!(moved(4, 0), (true, "eabcd".into()));
        // Dropping beside its own slot changes nothing.
        assert_eq!(moved(2, 2), (false, "abcde".into()));
        assert_eq!(moved(2, 3), (false, "abcde".into()));
        // Out of range.
        assert_eq!(moved(5, 0), (false, "abcde".into()));
        assert_eq!(moved(0, 6), (false, "abcde".into()));
    }

    #[test]
    fn moving_back_undoes_a_move() {
        let mut v: Vec<u32> = (0..8).collect();
        let original = v.clone();
        assert!(move_within(&mut v, 2, 6));
        assert_eq!(v[5], 2);
        // The row now sits at 5; its old gap is 2.
        assert!(move_within(&mut v, 5, 2));
        assert_eq!(v, original);
    }

    #[test]
    fn the_pointer_snaps_to_the_nearest_gap() {
        assert_eq!(drop_gap(0.0, 48.0, 6), 0);
        assert_eq!(drop_gap(23.9, 48.0, 6), 0);
        assert_eq!(drop_gap(24.0, 48.0, 6), 1);
        assert_eq!(drop_gap(100.0, 48.0, 6), 2);
        assert_eq!(drop_gap(-300.0, 48.0, 6), 0);
        assert_eq!(drop_gap(9000.0, 48.0, 6), 6);
        assert_eq!(drop_gap(10.0, 48.0, 0), 0);
        assert_eq!(drop_gap(f32::NAN, 48.0, 3), 0);
    }

    #[test]
    fn auto_scroll_runs_only_near_the_edges() {
        let (top, bottom) = (100.0, 700.0);
        assert_eq!(edge_scroll(400.0, top, bottom), 0.0);
        assert_eq!(edge_scroll(top + 48.0, top, bottom), 0.0);
        assert_eq!(edge_scroll(bottom - 48.0, top, bottom), 0.0);
        let slow = edge_scroll(top + 40.0, top, bottom);
        let fast = edge_scroll(top + 5.0, top, bottom);
        assert!(slow < 0.0 && fast < slow, "{slow} {fast}");
        assert_eq!(edge_scroll(top - 200.0, top, bottom), -16.0);
        assert!(edge_scroll(bottom - 10.0, top, bottom) > 0.0);
        assert_eq!(edge_scroll(bottom + 200.0, top, bottom), 16.0);
        assert_eq!(edge_scroll(50.0, 100.0, 100.0), 0.0);
    }

    #[test]
    fn hidden_ids_keep_their_slots() {
        // 9 and 8 are not shown (removed tracks); the visible 1 2 3 4 reorder around them.
        let full = [1, 9, 2, 3, 8, 4];
        let shown = [1, 2, 3, 4];
        assert_eq!(reorder_visible(&full, &shown, 3, 0), Some(vec![4, 9, 1, 2, 8, 3]));
        assert_eq!(reorder_visible(&full, &shown, 0, 4), Some(vec![2, 9, 3, 4, 8, 1]));
        assert_eq!(reorder_visible(&full, &shown, 1, 2), None);
        assert_eq!(reorder_visible(&full, &shown, 9, 0), None);
        // Everything visible: a plain move.
        assert_eq!(reorder_visible(&[5, 6, 7], &[5, 6, 7], 0, 3), Some(vec![6, 7, 5]));
    }

    #[test]
    fn duplicates_stay_as_many_as_they_were() {
        let full = [1, 2, 1, 3];
        let out = reorder_visible(&full, &full, 3, 0).unwrap();
        assert_eq!(out, vec![3, 1, 2, 1]);
    }
}
