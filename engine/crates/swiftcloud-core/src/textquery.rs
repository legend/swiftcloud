//! Library text matching (CoreKit `Library/TextQuery.swift`): every space-separated word of
//! the query must appear in the track's title, artist or genre, in any order ("weiland
//! bitcoin" and "bitcoin weiland" both find "Weiland - Bitcoin"; "weilandbitcoin" and
//! "weiland / bitcoin" don't, since neither "weilandbitcoin" nor "/" appears). Case-,
//! accent- and width-insensitive, folded exactly like Foundation (see `unicode::fold`).
//!
//! Swift compares the folded strings by `Character`, so a word never matches the front of a
//! grapheme cluster (a kana without its voicing mark, an emoji without its skin tone); the
//! match here refuses to end before a mark or joiner for the same reason.

use crate::unicode::{extends_cluster, fold};

/// What a library search looks at. `artist_name` is the display name (CoreKit's
/// `artistName`: the uploader, or "Unknown artist").
pub trait Searchable {
    fn title(&self) -> &str;
    fn artist_name(&self) -> &str;
    fn genre(&self) -> Option<&str>;
}

impl Searchable for crate::model::Track {
    fn title(&self) -> &str {
        &self.title
    }
    fn artist_name(&self) -> &str {
        self.artist.as_deref().unwrap_or(UNKNOWN_ARTIST)
    }
    fn genre(&self) -> Option<&str> {
        None
    }
}

/// CoreKit's `Track.artistName` when the track has no user.
pub const UNKNOWN_ARTIST: &str = "Unknown artist";

/// The query's words, folded. Whitespace (any Unicode White_Space, with the marks a Swift
/// `Character` would carry along) separates them; empty words are dropped.
pub fn words(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_space = false;
    for c in query.chars() {
        if c.is_whitespace() || (in_space && extends_cluster(c)) {
            in_space = true;
            if !word.is_empty() {
                out.push(fold(&word));
                word.clear();
            }
        } else {
            in_space = false;
            word.push(c);
        }
    }
    if !word.is_empty() {
        out.push(fold(&word));
    }
    out
}

/// The folded text a track is searched in: `"<title> <artist> <genre>"`.
pub fn haystack(title: &str, artist_name: &str, genre: Option<&str>) -> String {
    fold(&format!("{title} {artist_name} {}", genre.unwrap_or("")))
}

/// Whether every (folded) word occurs in an already folded haystack.
pub fn matches_folded(haystack: &str, words: &[String]) -> bool {
    words.iter().all(|w| contains(haystack, w))
}

pub fn matches<T: Searchable + ?Sized>(item: &T, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    matches_folded(&haystack(item.title(), item.artist_name(), item.genre()), words)
}

/// The items matching `query`, in their order (all of them for a blank query).
pub fn filter<'a, T: Searchable>(items: &'a [T], query: &str) -> Vec<&'a T> {
    let w = words(query);
    items.iter().filter(|t| w.is_empty() || matches(*t, &w)).collect()
}

/// Substring search that, like `Character` comparison, rejects a match that would split a
/// grapheme cluster at its end or start right after a joiner.
fn contains(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let mut from = 0;
    while let Some(at) = haystack[from..].find(needle) {
        let start = from + at;
        let end = start + needle.len();
        let splits_after = haystack[end..].chars().next().is_some_and(extends_cluster);
        let joined_before = haystack[..start].ends_with('\u{200D}');
        if !splits_after && !joined_before {
            return true;
        }
        from = start + haystack[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    struct T {
        title: &'static str,
        artist: &'static str,
        genre: Option<&'static str>,
    }

    impl Searchable for T {
        fn title(&self) -> &str {
            self.title
        }
        fn artist_name(&self) -> &str {
            self.artist
        }
        fn genre(&self) -> Option<&str> {
            self.genre
        }
    }

    /// CoreKitCLI `textquery`: the track and both query lists, same expectations.
    #[test]
    fn swift_suite() {
        let song = T { title: "Weiland - Bitcoin", artist: "Weiland Archive", genre: Some("Hip-hop & Rap") };
        for q in [
            "weiland bitcoin",
            "bitcoin weiland",
            "WEILAND   bitcoin",
            "bitcoin",
            "weil coin",
            "hip-hop bitcoin",
            "Wéiland",
        ] {
            assert!(matches(&song, &words(q)), "“{q}” finds it");
        }
        for q in ["weilandbitcoin", "weiland / bitcoin", "weiland bitcoins", "weiland dogecoin"] {
            assert!(!matches(&song, &words(q)), "“{q}” doesn't");
        }
    }

    #[test]
    fn words_split_on_any_whitespace() {
        assert_eq!(words("  WEILAND \t bitcoin\n"), ["weiland", "bitcoin"]);
        assert_eq!(words("a\u{00A0}b\u{3000}c"), ["a", "b", "c"]); // no-break and ideographic spaces
        assert_eq!(words(" \u{0301}x"), ["x"]); // the mark belongs to the space's Character
        assert!(words("   ").is_empty());
    }

    #[test]
    fn empty_query_matches_everything() {
        let items = [T { title: "a", artist: "b", genre: None }, T { title: "c", artist: "d", genre: None }];
        assert_eq!(filter(&items, "  ").len(), 2);
        assert_eq!(filter(&items, "C").len(), 1);
        assert!(matches(&items[0], &[]));
    }

    #[test]
    fn genre_none_and_unknown_artist() {
        let t = T { title: "Song", artist: UNKNOWN_ARTIST, genre: None };
        assert!(matches(&t, &words("unknown song")));
        assert!(!matches(&t, &words("rap")));
    }

    #[test]
    fn accents_width_and_case_both_ways() {
        let t = T { title: "Café del Mar", artist: "ＤＪ Ｓｔｒａßｅ", genre: Some("Électronique") };
        for q in ["cafe", "CAFÉ", "dj strasse", "electronique", "ÉLECTRO", "cafe\u{0301}"] {
            assert!(matches(&t, &words(q)), "{q}");
        }
    }

    #[test]
    fn grapheme_clusters_are_not_split() {
        let kana = T { title: "か\u{3099}きく", artist: "x", genre: None };
        assert!(!matches(&kana, &words("か")), "voiced kana is another character");
        assert!(matches(&kana, &words("か\u{3099}")));
        assert!(matches(&kana, &words("きく")));
        let emoji = T { title: "👍🏽 vibes", artist: "x", genre: None };
        assert!(!matches(&emoji, &words("👍")));
        assert!(matches(&emoji, &words("👍🏽")));
        let family = T { title: "👨\u{200D}👩", artist: "x", genre: None };
        assert!(!matches(&family, &words("👩")));
        // A later, unsplit occurrence still counts.
        let twice = T { title: "か\u{3099} か", artist: "x", genre: None };
        assert!(matches(&twice, &words("か")));
    }

    #[test]
    fn model_track_is_searchable() {
        let j = serde_json::json!({"id": 1, "title": "Weiland - Bitcoin", "user": {"username": "Weiland Archive"}});
        let t = crate::model::Track::from_json(&j).unwrap();
        assert!(matches(&t, &words("archive bitcoin")));
        let anon = crate::model::Track::from_json(&serde_json::json!({"id": 2, "title": "x"})).unwrap();
        assert!(matches(&anon, &words("unknown")));
    }
}
