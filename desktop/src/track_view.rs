//! Sorting and filtering a list of tracks the way the Mac app's lists do (`TrackSort`,
//! `filterTracks` / `TextQuery`): the sort menu's five orders and a filter box where every
//! word must appear in the title, artist or genre. Pure, so the Liked Tracks page and
//! every other list share it and it is tested without a window.

use std::cmp::{Ordering, Reverse};

use swiftcloud_core::textquery;
use swiftcloud_core::unicode::fold;

use crate::model::Track;

/// The sort menu (`TrackSort`), in the order of its raw values.
pub const SORTS: [&str; 5] = ["Recently Added", "Title", "Artist", "Duration", "Most Played"];

/// `localizedStandardCompare`: case-, accent- and width-insensitive, runs of digits
/// compared as numbers ("Track 2" before "Track 10").
pub fn standard_cmp(a: &str, b: &str) -> Ordering {
    let (a, b) = (fold(a), fold(b));
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(p), Some(q)) if p.is_ascii_digit() && q.is_ascii_digit() => {
                let run = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut n = String::new();
                    while let Some(c) = it.next_if(char::is_ascii_digit) {
                        n.push(c);
                    }
                    n
                };
                let (m, n) = (run(&mut x), run(&mut y));
                let (m, n) = (m.trim_start_matches('0'), n.trim_start_matches('0'));
                // More digits is a bigger number; the same length compares as text.
                match m.len().cmp(&n.len()).then_with(|| m.cmp(n)) {
                    Ordering::Equal => {}
                    other => return other,
                }
            }
            (Some(p), Some(q)) => {
                x.next();
                y.next();
                match p.cmp(&q) {
                    Ordering::Equal => {}
                    other => return other,
                }
            }
        }
    }
}

/// The rows to show: indices into `tracks`, sorted by `sort` (an index of `SORTS`; ties
/// keep the list's own order) and then filtered by `filter`.
pub fn view_indices(tracks: &[Track], sort: usize, filter: &str) -> Vec<usize> {
    let mut rows: Vec<usize> = (0..tracks.len()).collect();
    match sort {
        1 => rows.sort_by(|&a, &b| standard_cmp(&tracks[a].title, &tracks[b].title)),
        2 => rows.sort_by(|&a, &b| standard_cmp(&tracks[a].artist, &tracks[b].artist)),
        3 => rows.sort_by_key(|&i| Reverse(tracks[i].duration_ms)),
        4 => rows.sort_by_key(|&i| Reverse(tracks[i].plays.unwrap_or(0))),
        _ => {}
    }
    let words = textquery::words(filter);
    if !words.is_empty() {
        rows.retain(|&i| {
            let t = &tracks[i];
            textquery::matches_folded(&textquery::haystack(&t.title, &t.artist, t.genre.as_deref()), &words)
        });
    }
    rows
}

/// `view_indices`' tracks.
pub fn sorted_filtered(tracks: Vec<Track>, sort: usize, filter: &str) -> Vec<Track> {
    let rows = view_indices(&tracks, sort, filter);
    rows.into_iter().map(|i| tracks[i].clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: i64, title: &str, artist: &str, genre: Option<&str>, ms: i64, plays: i64) -> Track {
        Track {
            id,
            title: title.into(),
            artist: artist.into(),
            genre: genre.map(str::to_string),
            duration_ms: ms,
            plays: Some(plays),
            ..Default::default()
        }
    }

    fn list() -> Vec<Track> {
        vec![
            t(1, "b side", "Zed", Some("House"), 100, 5),
            t(2, "A Side", "amy", None, 300, 9),
            t(3, "Track 10", "Bob", Some("Disco"), 200, 1),
            t(4, "Track 2", "Édith", None, 200, 7),
        ]
    }

    fn ids(tracks: &[Track], rows: &[usize]) -> Vec<i64> {
        rows.iter().map(|&i| tracks[i].id).collect()
    }

    #[test]
    fn the_five_orders() {
        let v = list();
        assert_eq!(ids(&v, &view_indices(&v, 0, "")), [1, 2, 3, 4], "Recently Added is the list's own order");
        assert_eq!(ids(&v, &view_indices(&v, 1, "")), [2, 1, 4, 3], "titles, numbers as numbers");
        assert_eq!(ids(&v, &view_indices(&v, 2, "")), [2, 3, 4, 1], "artists ignore case and accents");
        assert_eq!(ids(&v, &view_indices(&v, 3, "")), [2, 3, 4, 1], "longest first, ties keep their order");
        assert_eq!(ids(&v, &view_indices(&v, 4, "")), [2, 4, 1, 3], "most played first");
        assert_eq!(ids(&v, &view_indices(&v, 9, "")), [1, 2, 3, 4], "an unknown order is the list's own");
    }

    #[test]
    fn filtering_needs_every_word_in_title_artist_or_genre() {
        let v = list();
        assert_eq!(ids(&v, &view_indices(&v, 0, "SIDE z")), [1]);
        assert_eq!(ids(&v, &view_indices(&v, 0, "disco bob")), [3]);
        assert_eq!(ids(&v, &view_indices(&v, 0, "edith")), [4], "accents fold");
        assert_eq!(ids(&v, &view_indices(&v, 0, "   ")), [1, 2, 3, 4], "blank shows everything");
        assert!(view_indices(&v, 0, "side track").is_empty());
        // Sorted, then filtered: the order of the sort survives the filter.
        assert_eq!(ids(&v, &view_indices(&v, 1, "side")), [2, 1]);
        assert_eq!(sorted_filtered(v.clone(), 3, "track").iter().map(|t| t.id).collect::<Vec<_>>(), [3, 4]);
    }

    #[test]
    fn standard_compare_reads_numbers() {
        assert_eq!(standard_cmp("Track 2", "Track 10"), Ordering::Less);
        assert_eq!(standard_cmp("track 02", "Track 2"), Ordering::Equal);
        assert_eq!(standard_cmp("Ärger", "arger"), Ordering::Equal);
        assert_eq!(standard_cmp("a", "ab"), Ordering::Less);
        assert_eq!(standard_cmp("", ""), Ordering::Equal);
    }
}
