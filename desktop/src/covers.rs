//! Covers of track rows, asked for one visible row at a time.
//!
//! A long list (Liked Tracks, a 500-track playlist) instantiates only the rows near the
//! window (`RowWindow` in ui/pages/parts.slint), and each of those asks `Pages.cover(list,
//! row, generation)` for its image. This registry maps a list's rows to their image URLs
//! (a few dozen bytes per track; the images themselves live in `art.rs`'s bounded memory
//! cache), so the models carry no `Image` per track and an off-screen row holds none.
//! `art-generation` moves when covers land, which makes the visible rows ask again.
//!
//! Plain thread-local state that nothing else borrows while a callback runs: the UI
//! evaluates these bindings lazily, possibly in the middle of other work.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use slint::Image;

use crate::art;

/// The points a row's cover is drawn at (`pages::build::side::ROW`).
const ROW_SIDE: f32 = 38.0;
/// A card's (the Badges view) is asked for as `<list>@card:<its side>:<how many there are>`.
const CARD: &str = "@card:";
/// Up Next's upcoming rows (`pages::queue_changed`).
pub const QUEUE: &str = "queue";

thread_local! {
    static LISTS: RefCell<HashMap<String, Rc<Vec<Option<String>>>>> = RefCell::new(HashMap::new());
    /// Directory the fixture's local cover paths are relative to.
    static BASE: RefCell<PathBuf> = const { RefCell::new(PathBuf::new()) };
}

/// The cards' side now, and before the window last made it another.
fn card_sides(now: f32) -> (f32, f32) {
    thread_local! {
        static SIDES: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((0.0, 0.0)) };
    }
    SIDES.with(|s| {
        if s.get().0 != now {
            s.set((now, s.get().0));
        }
        s.get()
    })
}

/// The folder local cover paths (the fixture, Local Files) are relative to.
pub fn set_base(base: PathBuf) {
    BASE.with(|b| *b.borrow_mut() = base);
}

/// The image URLs (or paths) of `list`'s rows, in row order.
pub fn set(list: &str, covers: Vec<Option<String>>) {
    LISTS.with(|l| l.borrow_mut().insert(list.to_string(), Rc::new(covers)));
}

/// A page is rebuilt: its lists go (Liked Tracks' own and Up Next's stay).
pub fn clear_pages() {
    LISTS.with(|l| l.borrow_mut().retain(|name, _| name == "likes" || name == QUEUE));
}

/// The cover of row `row` of `list`: the decoded image once `art.rs` has it, else an empty
/// image (the row draws its placeholder; the request is on its way).
pub fn lookup(list: &str, row: usize) -> Image {
    let (list, card) = match list.split_once(CARD) {
        Some((list, card)) => {
            let (side, shown) = card.split_once(':').unwrap_or((card, "0"));
            (list, side.parse().ok().map(|side| (card_sides(side), shown.parse().unwrap_or(0))))
        }
        None => (list, None),
    };
    let url = LISTS.with(|l| l.borrow().get(list).and_then(|v| v.get(row).cloned().flatten()));
    match url {
        Some(u) if art::is_remote(&u) => match card {
            Some(((side, before), shown)) => art::card_cover(&u, side, before, shown),
            None => art::cover(&u, ROW_SIDE).0,
        },
        Some(u) => BASE.with(|b| art::local(&b.borrow(), &u).0),
        None => Image::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_without_a_cover_or_outside_the_list_have_no_image() {
        set("main", vec![None, Some("art/missing.png".into())]);
        for row in [0, 1, 2, 9999] {
            assert_eq!(lookup("main", row).size().width, 0, "row {row}");
        }
        assert_eq!(lookup("nothing", 0).size().width, 0);
    }

    #[test]
    fn a_cards_cover_is_its_lists() {
        set("likes", vec![None, Some("https://i1.sndcdn.com/artworks-1-large.jpg".into())]);
        for list in ["likes@card:165:48", "likes@card:165", "likes@card:nonsense", "nothing@card:165:x"] {
            assert_eq!(lookup(list, 1).size().width, 0, "{list}");
        }
        assert_eq!(card_sides(165.0).0, 165.0);
        assert_eq!(card_sides(170.0), (170.0, 165.0));
        assert_eq!(card_sides(170.0), (170.0, 165.0));
    }

    #[test]
    fn a_page_rebuild_drops_its_lists_but_not_liked_tracks() {
        set("likes", vec![None]);
        set("main", vec![None]);
        set("side", vec![None]);
        set(QUEUE, vec![None]);
        clear_pages();
        LISTS.with(|l| {
            let l = l.borrow();
            assert!(l.contains_key("likes") && l.contains_key(QUEUE));
            assert!(!l.contains_key("main") && !l.contains_key("side"));
        });
    }

    #[test]
    fn remote_covers_are_asked_for_and_a_placeholder_comes_back() {
        // No workers in tests: the request stays queued, the row shows its placeholder.
        set("likes", vec![Some("https://i1.sndcdn.com/artworks-1-large.jpg".into())]);
        assert_eq!(lookup("likes", 0).size().width, 0);
    }
}
