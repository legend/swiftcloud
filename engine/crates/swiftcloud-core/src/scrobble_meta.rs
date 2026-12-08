//! Who made a SoundCloud upload and what it is called, for Last.fm.
//!
//! A SoundCloud track has a title and an uploader, and on the underground side neither is
//! reliable: the uploader is often a reupload channel ("xyz archive", "~ some radio ~", a DJ,
//! a name made of invisible characters), and the title carries the real artist ("Artist -
//! Song"), producers ("(prod. x)", "prod x" at the end), collaborators ("(me n x)"), tags
//! ("[LEAK]", "CDQ", "snippet", "#hashtag", "@handle"), versions ("(slowed + reverb)") and
//! decoration ("››»", "“…”", "*…*", trailing " ."). [`parse`] takes all of that apart:
//!
//! - "Artist - Song" (any dash, or "››»") names the artist; collaborators after the first
//!   ("A x B", "A, B", "A & B") are dropped like a streaming service's scrobble does, while
//!   "feat."/"ft." guests stay with the title as "(feat. …)".
//! - Without one, the uploader is the artist, once cleaned of handles and decoration; an
//!   archive's name keeps its artist ("Official X Archive" is X); a channel that only
//!   reposts (radio, audios, records…) names nobody, and the track isn't scrobbled.
//! - "Song - Artist" (reversed) is told by `known_artist`: the caller's list of real
//!   accounts. MusicBrainz gets a second chance later (`musicbrainz`) with the halves swapped.
//!
//! Remixes, flips, freestyles, parts and the like stay in the title: they are other songs.

use crate::unicode::fold;

/// A song as Last.fm should hear of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Song {
    pub artist: String,
    /// The title without guests.
    pub title: String,
    /// "feat." guests, in order.
    pub featured: Vec<String>,
    /// The title came before the dash ("Song - Artist" turned around).
    pub swapped: bool,
}

impl Song {
    /// The track name scrobbled: the title, with its guests as "(feat. A & B)".
    pub fn scrobble_title(&self) -> String {
        if self.featured.is_empty() {
            self.title.clone()
        } else {
            format!("{} (feat. {})", self.title, self.featured.join(" & "))
        }
    }

    /// The same song read the other way round ("Song - Artist"), for a second lookup.
    pub fn reversed(&self) -> Option<Song> {
        (!self.title.is_empty() && !self.artist.is_empty()).then(|| Song {
            artist: self.title.clone(),
            title: self.artist.clone(),
            featured: self.featured.clone(),
            swapped: !self.swapped,
        })
    }
}

/// What a SoundCloud track says of itself. `known_artist` answers whether a name (as written)
/// is a real account's (the caller's library knows the uploaders it has seen).
pub fn parse(title: &str, uploader: &str, known_artist: &dyn Fn(&str) -> bool) -> Option<Song> {
    let title = tidy(title);
    let title = strip_leading_index(&title);
    let uploader = uploader_name(uploader);
    for (left, right) in splits(title, known_artist) {
        if let Some(song) = from_split(left, right, uploader.as_deref(), known_artist) {
            return Some(song);
        }
    }
    // No usable "Artist - Song": the uploader, or a known artist the title starts with
    // ("artist song name" from a channel that names nobody).
    let (artist, rest) = match leading_artist(title, known_artist) {
        Some((a, rest)) if uploader.as_deref().is_none_or(|u| same(u, &a)) => (a, rest),
        _ => (uploader?, title),
    };
    let (t, guests) = clean_title(without_leading_name(rest, &artist));
    finish(artist, t, guests, false)
}

/// "Left - Right" read as artist and song, or turned around when the right side is the
/// known name and the left one isn't.
fn from_split(left: &str, right: &str, uploader: Option<&str>, known: &dyn Fn(&str) -> bool) -> Option<Song> {
    let (left_artist, left_guests, left_names) = artist_part(left);
    let (right_title, right_guests) = clean_title(right);
    if left_artist.is_empty() || right_title.is_empty() {
        return None;
    }
    let left_is_uploader = uploader.is_some_and(|u| same(u, &left_artist));
    let right_first = split_names(&right_title).into_iter().next().unwrap_or_default();
    let right_is_name = [&right_title, &right_first].iter().any(|n| known(n) || uploader.is_some_and(|u| same(u, n)));
    // The left side reads as a song when none of its names is a known artist ("in & out -
    // name" is a title; "A x B - name" with A known is a list of artists).
    if !left_is_uploader && !left_names.iter().any(|n| known(n)) && right_is_name {
        let (t, mut guests) = clean_title(left);
        guests.extend(right_guests);
        let (artist, _, _) = artist_part(right);
        return finish(artist, t, guests, true);
    }
    let mut guests = right_guests;
    guests.extend(left_guests);
    finish(left_artist, right_title, guests, false)
}

fn finish(artist: String, title: String, guests: Vec<String>, swapped: bool) -> Option<Song> {
    if artist.is_empty() || title.is_empty() || same(&artist, &title) {
        return None;
    }
    let mut featured: Vec<String> = Vec::new();
    for g in guests {
        if !same(&g, &artist) && !featured.iter().any(|x| same(x, &g)) {
            featured.push(g);
        }
    }
    Some(Song { artist, title, featured, swapped })
}

/// A known artist's name at the start of `title` (up to three words), and what follows.
fn leading_artist<'a>(title: &'a str, known: &dyn Fn(&str) -> bool) -> Option<(String, &'a str)> {
    let words: Vec<(usize, &str)> =
        title.split_whitespace().map(|w| (w.as_ptr() as usize - title.as_ptr() as usize, w)).collect();
    (1..=3.min(words.len().saturating_sub(1))).rev().find_map(|n| {
        let end = words[n - 1].0 + words[n - 1].1.len();
        let name = trim_symbols(&title[..end]).trim_start_matches(['@', '#']);
        (has_letter(name) && known(name)).then(|| (name.to_string(), title[end..].trim_start()))
    })
}

/// `title` without `artist` in front of it ("Artist song" from the artist's archive).
fn without_leading_name<'a>(title: &'a str, artist: &str) -> &'a str {
    let n = artist.split_whitespace().count();
    let words: Vec<&str> = title.split_whitespace().collect();
    if words.len() <= n || !same(&words[..n].join(" "), artist) {
        return title;
    }
    let last = words[n - 1];
    let end = last.as_ptr() as usize - title.as_ptr() as usize + last.len();
    title[end..].trim_start()
}

/// The artist an uploader's name gives, or None for a channel that names nobody.
pub fn uploader_name(uploader: &str) -> Option<String> {
    let mut s = tidy(uploader);
    // "*name*" decoration keeps its name.
    s = drop_groups(&s, |_| false, false);
    // A name that is only a handle is the handle.
    s = if has_letter(&drop_handles(&s, false)) { drop_handles(&s, false) } else { unhandle(&s) };
    // "Lil Yachty, RD, Lil Boat", "MexikoDro | MOD", "x snippets/unreleased": the first name.
    let first = s.split([',', '|', '/']).map(str::trim).find(|p| has_letter(p)).unwrap_or_default().to_string();
    let words: Vec<&str> = first.split_whitespace().collect();
    if words.iter().any(|w| CHANNEL_WORDS.contains(&fold(trim_symbols(w)).as_str())) {
        return None;
    }
    let kept: Vec<&str> = words
        .iter()
        .copied()
        .filter(|w| {
            let f = fold(trim_symbols(w));
            !(REUPLOAD_WORDS.contains(&f.as_str()) || f == "official" && words.len() > 1)
        })
        .map(|w| {
            // "CartiLeaks", "xavarchive": the word glued to the artist.
            let t = trim_symbols(w);
            let f = fold(t);
            REUPLOAD_WORDS
                .iter()
                .find(|r| f.len() > r.len() + 2 && f.ends_with(**r) && t.is_char_boundary(t.len() - r.len()))
                .map_or(t, |r| &t[..t.len() - r.len()])
        })
        .collect();
    let name = trim_symbols(&kept.join(" ")).to_string();
    has_letter(&name).then_some(name)
}

/// Channels that repost others: their name is nobody's.
const CHANNEL_WORDS: &[&str] = &[
    "radio",
    "audios",
    "records",
    "recordings",
    "promotions",
    "promo",
    "network",
    "tv",
    "media",
    "exclusives",
    "reposts",
    "repost",
    "uploads",
    "reuploads",
    "collective",
    "music",
];

/// Words that make a channel one artist's archive: the rest of the name is the artist.
const REUPLOAD_WORDS: &[&str] =
    &["archive", "archives", "vault", "snippets", "snips", "leaks", "unreleased", "fanpage", "updates", "backup"];

/// The artist side of "Artist - Song": the first credited name, any "feat." guests, and
/// every credited name.
fn artist_part(s: &str) -> (String, Vec<String>, Vec<String>) {
    let (s, guests) = take_featured(s);
    let s = drop_groups(&s, |_| false, true);
    let s = unhandle(&s);
    let s = drop_prod_tail(&s);
    let names: Vec<String> = split_names(&s)
        .iter()
        .map(|n| collapse(trim_symbols(n).trim_end_matches(['!', '?'])))
        .filter(|n| has_letter(n))
        .collect();
    (names.first().cloned().unwrap_or_default(), guests, names)
}

/// A title without its tags: the cleaned text and its "feat." guests. When the tags were
/// all there was ("#walking", "*+ name +*"), they are kept, undecorated.
fn clean_title(s: &str) -> (String, Vec<String>) {
    let strict = clean_title_with(s, true);
    if !strict.0.is_empty() {
        return strict;
    }
    clean_title_with(s, false)
}

fn clean_title_with(s: &str, strict: bool) -> (String, Vec<String>) {
    let (s, guests) = take_featured(s);
    let s = drop_groups(&s, keeps, strict);
    let s = drop_handles(&s, strict);
    let s = drop_prod_tail(&s);
    let s = drop_noise_tail(&s);
    let t = trim_symbols(&s).to_string();
    (collapse(&t), guests)
}

/// A bracketed part worth keeping: it names another version of the song.
fn keeps(inner: &str) -> bool {
    let f = fold(inner);
    if f.contains("prod") || f.contains("leak") || f.contains("snip") {
        return false;
    }
    f.split(|c: char| !c.is_alphanumeric()).any(|w| KEEP_WORDS.contains(&w))
}

const KEEP_WORDS: &[&str] = &[
    "remix",
    "rmx",
    "flip",
    "vip",
    "bootleg",
    "mashup",
    "cover",
    "live",
    "acoustic",
    "freestyle",
    "intro",
    "outro",
    "interlude",
    "pt",
    "part",
    "skit",
    "reprise",
    "instrumental",
    "acapella",
];

/// Tags found at the end of a title, outside brackets (several may follow each other).
const NOISE_TAIL: &[&str] = &[
    "snip",
    "snippet",
    "leak",
    "leaked",
    "unreleased",
    "cdq",
    "hq",
    "lq",
    "hd",
    "og",
    "exclusive",
    "extended",
    "full",
    "full song",
    "full version",
    "best version",
    "og version",
    "slowed",
    "reverb",
    "slowed reverb",
    "slowed + reverb",
    "sped up",
    "sped",
    "nightcore",
    "bass boosted",
    "remastered",
    "mastered",
    "unmastered",
    "free dl",
    "free download",
    "out now",
    "music video",
    "official audio",
    "official video",
    "official music video",
    "lyrics",
    "visualizer",
    "video in desc",
    "video in description",
];

/// "feat. X" / "ft X" / "featuring X" (bracketed or not) out of `s`: what is left, and the guests.
fn take_featured(s: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(s.len());
    let mut guests = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(close) = closing(c).filter(|_| c != '*') {
            if let Some(end) = find_close(&chars, i, c, close) {
                let inner: String = chars[i + 1..end].iter().collect();
                if let Some(names) = featured_names(&inner) {
                    guests.extend(names);
                    i = end + 1;
                    continue;
                }
            }
        }
        if i > 0 && chars[i - 1].is_whitespace() {
            let rest: String = chars[i..].iter().collect();
            if let Some(names) = featured_names(&rest) {
                // Unbracketed: the guests run to the next bracket or producer credit.
                let stop = rest.find(['(', '[', '{']).unwrap_or(rest.len());
                let (names_part, after) = rest.split_at(stop);
                let names_part = drop_prod_tail(names_part);
                if let Some(n) = featured_names(&names_part) {
                    guests.extend(n);
                } else {
                    guests.extend(names);
                }
                out.push_str(after);
                break;
            }
        }
        out.push(c);
        i += 1;
    }
    (out, guests)
}

/// "feat. A & B" → [A, B]; None when `s` doesn't start with a guest marker.
fn featured_names(s: &str) -> Option<Vec<String>> {
    let t = s.trim_start();
    let lower = t.to_lowercase();
    let after = ["featuring ", "feat. ", "feat ", "ft. ", "ft ", "w/ ", "w/"]
        .iter()
        .find(|m| lower.starts_with(**m))
        .map(|m| &t[m.len()..])?;
    let names: Vec<String> = split_names(&drop_prod_tail(&unhandle(after)))
        .into_iter()
        .map(|n| trim_symbols(&n).to_string())
        .filter(|n| has_letter(n) && !fold(n).starts_with("prod"))
        .collect();
    (!names.is_empty()).then_some(names)
}

/// "A x B, C & D and E + F" → each name.
fn split_names(s: &str) -> Vec<String> {
    let mut parts = vec![s.to_string()];
    for sep in [",", "/", " & ", " + ", " x ", " X ", " and ", " AND ", " And ", " w/ ", " with "] {
        parts = parts.iter().flat_map(|p| p.split(sep).map(str::to_string).collect::<Vec<_>>()).collect();
    }
    parts.into_iter().map(|p| collapse(p.trim())).filter(|p| has_letter(p)).collect()
}

/// Where the artist may end and the song begin, in order: a dash with a space on at least
/// one side, "›»", or a spaced "~" or "|", outside brackets; then a bare dash right after a
/// known artist ("artist-song").
fn splits<'a>(s: &'a str, known: &dyn Fn(&str) -> bool) -> Vec<(&'a str, &'a str)> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let is_dash = |c: char| matches!(c, '-' | '–' | '—');
    let mut spaced = Vec::new();
    let mut bare = Vec::new();
    let mut depth = 0i32;
    let mut i = 0;
    while i < chars.len() {
        let (at, c) = chars[i];
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = (depth - 1).max(0),
            c if depth == 0 && (is_dash(c) || matches!(c, '›' | '»' | '~' | '|')) => {
                let mut j = i;
                while j + 1 < chars.len() && chars[j + 1].1 == c
                    || j + 1 < chars.len() && matches!((c, chars[j + 1].1), ('›' | '»', '›' | '»'))
                {
                    j += 1;
                }
                let before = i.checked_sub(1).map(|k| chars[k].1).is_some_and(char::is_whitespace);
                let after = chars.get(j + 1).map(|x| x.1).is_some_and(char::is_whitespace);
                let end = chars.get(j + 1).map_or(s.len(), |x| x.0);
                let (left, right) = (s[..at].trim(), s[end..].trim());
                if i > 0 && has_letter(left) && has_letter(right) {
                    let arrows = matches!(c, '›' | '»');
                    let fence = matches!(c, '~' | '|');
                    if arrows || (fence && before && after) || (is_dash(c) && (before || after)) {
                        spaced.push((left, right));
                    } else if is_dash(c) && known(trim_symbols(left).trim_start_matches(['@', '#'])) {
                        bare.push((left, right));
                    }
                }
                i = j;
            }
            _ => {}
        }
        i += 1;
    }
    spaced.extend(bare);
    spaced
}

/// Brackets whose inside `keep` refuses are dropped, and `*…*` too (`strict`; otherwise
/// the stars go and their inside stays).
fn drop_groups(s: &str, keep: impl Fn(&str) -> bool, strict: bool) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(close) = closing(c) {
            if let Some(end) = find_close(&chars, i, c, close) {
                let inner: String = chars[i + 1..end].iter().collect();
                if c != '*' && keep(&inner) {
                    out.push(c);
                    out.push_str(inner.trim());
                    out.push(close);
                } else if c == '*' && !strict {
                    out.push(' ');
                    out.push_str(inner.trim());
                    out.push(' ');
                } else {
                    out.push(' ');
                }
                i = end + 1;
                continue;
            }
            if c != '*' {
                // An unclosed bracket: what follows is a tag that lost its end.
                let inner: String = chars[i + 1..].iter().collect();
                if !keep(&inner) {
                    break;
                }
            }
        }
        out.push(c);
        i += 1;
    }
    collapse(&out)
}

fn closing(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '*' => Some('*'),
        _ => None,
    }
}

fn find_close(chars: &[char], open_at: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0;
    for (k, &c) in chars.iter().enumerate().skip(open_at) {
        if c == open && open != close {
            depth += 1;
        } else if c == close {
            if open == close && k == open_at {
                continue;
            }
            depth -= 1;
            if depth <= 0 {
                return Some(k);
            }
        }
    }
    None
}

/// "@someone" goes, and "#tag" too (`strict`; otherwise it stays without its "#").
fn drop_handles(s: &str, strict: bool) -> String {
    let kept: Vec<&str> = s
        .split_whitespace()
        .filter(|w| !(w.starts_with('@') || strict && w.starts_with('#')))
        .map(|w| w.trim_start_matches('#'))
        .collect();
    // A handle glued to a word ("prod@someone") goes from the "@".
    kept.iter().map(|w| w.split('@').next().unwrap_or(w)).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// "@someone" read as the name "someone" (an artist written as a handle).
fn unhandle(s: &str) -> String {
    s.split_whitespace()
        .map(|w| w.trim_start_matches(['@', '#']))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// "prod x", "prod. x", "prod by x", "produced by x" to the end.
fn drop_prod_tail(s: &str) -> String {
    let lower = s.to_lowercase();
    let mut cut = None;
    for (at, _) in lower.match_indices("prod") {
        let before = lower[..at].chars().next_back();
        let rest = &lower[at + 4..];
        let word_end = rest.chars().next().is_none_or(|c| !c.is_alphanumeric() || rest.starts_with("uced"));
        if before.is_none_or(|c| !c.is_alphanumeric()) && word_end {
            cut = Some(at);
            break;
        }
    }
    match cut {
        Some(at) => s[..at].trim_end().to_string(),
        None => s.to_string(),
    }
}

/// Tag words at the end ("snippet", "CDQ", "sped up"), repeatedly.
fn drop_noise_tail(s: &str) -> String {
    let mut t = s.trim().to_string();
    loop {
        let trimmed = trim_symbols(&t).to_string();
        let lower = fold(&trimmed);
        let hit = NOISE_TAIL
            .iter()
            .filter(|n| {
                lower.ends_with(**n)
                    && lower.len() > n.len()
                    && lower[..lower.len() - n.len()].chars().next_back().is_some_and(|c| !c.is_alphanumeric())
            })
            .max_by_key(|n| n.len());
        let Some(n) = hit else { return trimmed };
        // `fold` keeps the length of these ASCII tags, so the cut lines up.
        let keep = trimmed.len().saturating_sub(n.len());
        if !trimmed.is_char_boundary(keep) {
            return trimmed;
        }
        t = trimmed[..keep].to_string();
    }
}

/// "16. Song", "* Song", "#3 Song": the list number goes.
fn strip_leading_index(s: &str) -> &str {
    let t = s.trim_start_matches(['*', '•', '#', ' ']);
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    if (1..=3).contains(&digits) {
        let rest = &t[digits..];
        if let Some(r) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return r.trim_start();
        }
    }
    t
}

/// Invisible characters out, curly quotes straight, whitespace single.
fn tidy(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .filter(|&c| !is_invisible(c))
        .map(|c| match c {
            '“' | '”' | '„' | '«' => '"',
            '‘' | '’' => '\'',
            c if c.is_whitespace() => ' ',
            c => c,
        })
        .collect();
    collapse(&cleaned)
}

fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
        | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}'
        | '\u{206A}'..='\u{206F}' | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}')
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Decoration off both ends: anything but letters, digits and a closing `)`/`]`/`!`/`?`/`'`
/// at the end (or an opening bracket at the start).
fn trim_symbols(s: &str) -> &str {
    s.trim_start_matches(|c: char| !(c.is_alphanumeric() || matches!(c, '(' | '[' | '\'' | '$')))
        .trim_end_matches(|c: char| !(c.is_alphanumeric() || matches!(c, ')' | ']' | '!' | '?' | '\'' | '$')))
}

fn has_letter(s: &str) -> bool {
    s.chars().any(char::is_alphanumeric)
}

/// Equal once case, accents and decoration are ignored.
pub fn same(a: &str, b: &str) -> bool {
    let key = |s: &str| fold(s).chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let (a, b) = (key(a), key(b));
    !a.is_empty() && a == b
}

#[cfg(test)]
#[path = "scrobble_meta_tests.rs"]
mod tests;
