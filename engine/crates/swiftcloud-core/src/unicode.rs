//! Foundation's string folding, reproduced for library search (`textquery`) and the bits of
//! ICU regex behaviour `playlist_parts` relies on.
//!
//! CoreKit folds with `String.folding(options: [.caseInsensitive, .diacriticInsensitive,
//! .widthInsensitive], locale: nil)`, which is CoreFoundation's `CFStringFold`. That is not
//! "NFD and strip every mark": CF decomposes a character only when the decomposition starts
//! below U+0510 (Latin, Greek, Cyrillic), drops the marks that follow such a base, and leaves
//! everything else (kana voicing marks, Hangul, Indic and Arabic marks, CJK compatibility
//! ideographs) as it was, so "が" stays distinct from "か" while "é", "ệ" and "ἄ" lose their
//! accents. The cluster walk below follows `__CFStringFoldCharacterClusterAtIndex` with no
//! locale (no Turkic dotless-i rules); the property tables come from the Unicode database
//! via `engine/tools/fold-tables/gen.py`.

#[allow(clippy::all)]
mod tables;

/// Below this, a decomposed base has its diacritics stripped (CF's "Roman, Greek, Cyrillic").
const DIACRITIC_LIMIT: char = '\u{0510}';

/// Case-, diacritic- and width-insensitive form of `s`, as `CFStringFold` produces it.
pub fn fold(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let original = chars[i];
        i += 1;
        if original == '\0' {
            // CF leaves NUL alone and doesn't treat what follows as part of its cluster.
            out.push(original);
            continue;
        }
        // `last` is what CF calls `character` after each step: it decides whether the
        // marks after the cluster are dropped.
        let mut last;
        if original.is_ascii() {
            last = original.to_ascii_lowercase();
            out.push(last);
        } else {
            let mut c = width_mapped(original);
            if let Some(base) = diacritic_base(c) {
                c = base;
            }
            last = c;
            match case_fold(c) {
                Some(folded) => {
                    let filter = c < DIACRITIC_LIMIT;
                    for f in folded.chars() {
                        last = f;
                        if !(filter && is_grapheme_extend(f)) {
                            out.push(f);
                        }
                    }
                }
                None => out.push(c),
            }
        }
        let keep_marks = last >= DIACRITIC_LIMIT;
        while i < chars.len() && is_grapheme_extend(chars[i]) {
            if keep_marks {
                out.push(chars[i]);
            }
            i += 1;
        }
    }
    out
}

/// Fullwidth/halfwidth forms (U+FF00..U+FFEF) to their ordinary character.
fn width_mapped(c: char) -> char {
    if !('\u{FF00}'..='\u{FFEF}').contains(&c) {
        return c;
    }
    tables::WIDTH.binary_search_by_key(&c, |&(k, _)| k).map(|i| tables::WIDTH[i].1).unwrap_or(c)
}

/// The base of a canonically decomposable character whose decomposition starts below
/// U+0510 (`É` → `E`, `Ω` (ohm sign) → `Ω`). `None` for everything CF leaves composed.
fn diacritic_base(c: char) -> Option<char> {
    tables::DIACRITIC_BASE.binary_search_by_key(&c, |&(k, _)| k).ok().map(|i| tables::DIACRITIC_BASE[i].1)
}

/// CF's case step: the case folding when Unicode has one, else the lowercase mapping
/// (so Cherokee capitals, which fold to themselves, still become lowercase as in CF).
/// `None` when the character maps to itself.
fn case_fold(c: char) -> Option<String> {
    if let Ok(i) = tables::CASE_FOLD.binary_search_by_key(&c, |&(k, _)| k) {
        return Some(tables::CASE_FOLD[i].1.to_string());
    }
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(only), None) if only == c => None,
        _ => Some(c.to_lowercase().collect()),
    }
}

/// Unicode Grapheme_Extend (nonspacing and enclosing marks, variation selectors, ZWNJ…).
pub fn is_grapheme_extend(c: char) -> bool {
    in_ranges(tables::GRAPHEME_EXTEND, c)
}

/// General_Category Nd: what ICU's `\d` (and so `NSRegularExpression`) matches.
pub fn is_decimal_digit(c: char) -> bool {
    c.is_ascii_digit() || (!c.is_ascii() && in_ranges(tables::DECIMAL_DIGIT, c))
}

/// Continues the grapheme cluster before it (Swift `Character` boundaries): the marks
/// above, plus the zero-width joiner and emoji skin-tone modifiers.
pub fn extends_cluster(c: char) -> bool {
    c == '\u{200D}' || ('\u{1F3FB}'..='\u{1F3FF}').contains(&c) || is_grapheme_extend(c)
}

fn in_ranges(ranges: &[(char, char)], c: char) -> bool {
    match ranges.binary_search_by(|&(lo, _)| lo.cmp(&c)) {
        Ok(_) => true,
        Err(0) => false,
        Err(i) => c <= ranges[i - 1].1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_lowercases_only() {
        assert_eq!(fold("Weiland - Bitcoin / HIP-HOP & Rap 123"), "weiland - bitcoin / hip-hop & rap 123");
    }

    #[test]
    fn latin_greek_cyrillic_lose_diacritics() {
        assert_eq!(fold("Wéiland"), "weiland");
        assert_eq!(fold("Ångström Café Noël"), "angstrom cafe noel");
        assert_eq!(fold("Tiếng Việt"), "tieng viet"); // U+1EBF, U+1EC7: above U+0510, base below
        assert_eq!(fold("ἄλφα ΐ"), "αλφα ι");
        assert_eq!(fold("Йод Ёж"), "иод еж");
        // Decomposed input folds the same as precomposed.
        assert_eq!(fold("We\u{0301}iland"), "weiland");
        assert_eq!(fold("A\u{030A}\u{0301}"), "a");
        // Signs that canonically decompose to letters.
        assert_eq!(fold("\u{212B}"), "a"); // ANGSTROM SIGN
        assert_eq!(fold("\u{2126}"), "ω"); // OHM SIGN
    }

    #[test]
    fn letters_without_decomposition_stay() {
        // CF has no decomposition for these, so they keep their stroke/slash.
        assert_eq!(fold("Øl Łódź Đorđe"), "øl łodz đorđe");
    }

    #[test]
    fn full_case_folding() {
        assert_eq!(fold("Straße STRASSE ẞ"), "strasse strasse ss");
        assert_eq!(fold("ﬁne ﬀ"), "fine ff");
        assert_eq!(fold("ΣΊΣΥΦΟΣ σίσυφος"), "σισυφοσ σισυφοσ"); // final sigma folds to σ
        assert_eq!(fold("İstanbul"), "istanbul"); // no locale: İ → i + dot, dot dropped
        assert_eq!(fold("µ"), "μ"); // MICRO SIGN
        assert_eq!(fold("ǰ"), "j");
    }

    #[test]
    fn cherokee_follows_cf_not_unicode_folding() {
        // Unicode folds Cherokee to the capitals; CF lowercases capitals (no fold entry)
        // and folds small letters to capitals, exactly as below.
        assert_eq!(fold("\u{13A0}"), "\u{AB70}");
        assert_eq!(fold("\u{AB70}"), "\u{13A0}");
    }

    #[test]
    fn width_insensitive() {
        assert_eq!(fold("ＷＥＩＬＡＮＤ １２３"), "weiland 123");
        assert_eq!(fold("ｶﾀｶﾅ"), "カタカナ");
    }

    #[test]
    fn other_scripts_keep_their_marks() {
        assert_eq!(fold("が"), "が"); // precomposed, base above U+0510: unchanged
        assert_eq!(fold("か\u{3099}"), "か\u{3099}");
        assert_eq!(fold("한국어"), "한국어");
        assert_eq!(fold("हिंदी"), "हिंदी");
        assert_eq!(fold("\u{F900}"), "\u{F900}"); // CJK compatibility ideograph
        assert_eq!(fold("日本語"), "日本語");
    }

    #[test]
    fn marks_after_ascii_and_punctuation_are_dropped() {
        assert_eq!(fold("a\u{FE0F}b"), "ab");
        assert_eq!(fold("- \u{0301}x"), "- x");
        // A mark with nothing before it is its own base and stays.
        assert_eq!(fold("\u{0301}a"), "\u{0301}a");
        assert_eq!(fold("\0\u{0301}"), "\0\u{0301}");
    }

    #[test]
    fn emoji_pass_through() {
        assert_eq!(fold("🔥 Mix 👍🏽"), "🔥 mix 👍🏽");
    }

    /// Compares against Foundation's own output when `engine/tools/fold-reference/run.sh`
    /// has been run on a Mac (writes engine/target/swift-fold.tsv); skipped otherwise.
    #[test]
    fn swift_reference() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/swift-fold.tsv");
        let Ok(text) = std::fs::read_to_string(path) else {
            eprintln!("no {path}: run engine/tools/fold-reference/run.sh on a Mac to compare with Foundation");
            return;
        };
        let scalars = |hex: &str| -> String {
            hex.split_whitespace().filter_map(|h| u32::from_str_radix(h, 16).ok().and_then(char::from_u32)).collect()
        };
        let (mut total, mut wrong) = (0, Vec::new());
        for line in text.lines() {
            let Some((input, expected)) = line.split_once('\t') else { continue };
            total += 1;
            let got = fold(&scalars(input));
            if got != scalars(expected) {
                let hex = |s: &str| s.chars().map(|c| format!("{:04X}", c as u32)).collect::<Vec<_>>().join(" ");
                wrong.push(format!("{input} → swift {expected} | rust {}", hex(&got)));
            }
        }
        assert!(
            wrong.is_empty(),
            "{} of {total} differ from Foundation:\n{}",
            wrong.len(),
            wrong[..wrong.len().min(60)].join("\n")
        );
    }

    #[test]
    fn digit_and_mark_classes() {
        assert!(is_decimal_digit('7') && is_decimal_digit('٣') && is_decimal_digit('７'));
        assert!(!is_decimal_digit('²') && !is_decimal_digit('a') && !is_decimal_digit('Ⅳ'));
        assert!(is_grapheme_extend('\u{0301}') && is_grapheme_extend('\u{3099}') && !is_grapheme_extend('a'));
        assert!(extends_cluster('\u{200D}') && extends_cluster('\u{1F3FD}'));
    }
}
