//! Made-up uploads in the shapes SoundCloud's are found in (the patterns come from a real
//! library of ~4,000 likes; the names here are invented).

use super::*;

/// Accounts the library knows (two or more uploads).
const KNOWN: &[&str] = &["Velvet Ghost", "kiro", "Nightmint", "dax9", "slimeboy"];

fn known(name: &str) -> bool {
    KNOWN.iter().any(|k| same(k, name))
}

/// "artist — title (feat. …)", or "-" when it isn't scrobbled.
fn read(title: &str, uploader: &str) -> String {
    match parse(title, uploader, &known) {
        Some(s) => format!("{} — {}", s.artist, s.scrobble_title()),
        None => "-".into(),
    }
}

#[test]
fn the_dash_names_the_artist() {
    assert_eq!(read("Velvet Ghost - Glass Heart", "some reuploader"), "Velvet Ghost — Glass Heart");
    assert_eq!(read("Velvet Ghost- Glass Heart", "x"), "Velvet Ghost — Glass Heart");
    assert_eq!(read("Velvet Ghost – Glass Heart", "x"), "Velvet Ghost — Glass Heart");
    assert_eq!(read("VELVET GHOST  ››»  “GLASS HEART“  •*somebody*•", "x"), "VELVET GHOST — GLASS HEART");
    assert_eq!(read("velvet ghost ~ glass heart", "x"), "velvet ghost — glass heart");
    assert_eq!(read("Velvet Ghost | Glass Heart", "x"), "Velvet Ghost — Glass Heart");
    // A hyphen inside a word isn't one.
    assert_eq!(read("Spider-Web", "Nightmint"), "Nightmint — Spider-Web");
    // A bare dash after a known artist is.
    assert_eq!(read("nightmint-cold hands (prod. someone)", "x"), "nightmint — cold hands");
}

#[test]
fn tags_producers_and_versions_go() {
    let cases = [
        ("Velvet Ghost - Glass Heart (prod. Dax9 & Kiro)", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart [prod by kiro]", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart prod kiro", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart prod.kiro", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart *+prod. kiro", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart [LEAK]", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart (unreleased/leak)", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart (slowed + reverb)", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart sped up", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart CDQ (Blue Jacket)", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart (full song hq/lq)", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart snip", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart [FULL CDQ] (Unreleased 2019)", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart @someone EXCLUSIVE #summer", "Velvet Ghost — Glass Heart"),
        ("Velvet Ghost - Glass Heart (me n kiro) *ty for 10k*", "Velvet Ghost — Glass Heart"),
        ("16. Velvet Ghost - Glass Heart", "Velvet Ghost — Glass Heart"),
        ("* Velvet Ghost, Kiro - Glass Heart", "Velvet Ghost — Glass Heart"),
        ("Glass Heart .", "Nightmint — Glass Heart"),
    ];
    for (title, want) in cases {
        let uploader = if title.contains(" - ") { "a reuploader" } else { "Nightmint" };
        assert_eq!(read(title, uploader), want, "{title}");
    }
}

#[test]
fn other_versions_stay() {
    assert_eq!(read("Velvet Ghost - Glass Heart (Kiro Remix)", "x"), "Velvet Ghost — Glass Heart (Kiro Remix)");
    assert_eq!(read("Velvet Ghost - Glass Heart (Freestyle)", "x"), "Velvet Ghost — Glass Heart (Freestyle)");
    assert_eq!(read("Velvet Ghost - Glass Heart, Part 2 (Extended)", "x"), "Velvet Ghost — Glass Heart, Part 2");
}

#[test]
fn guests_and_collaborators() {
    assert_eq!(read("Velvet Ghost - Glass Heart ft. Kiro", "x"), "Velvet Ghost — Glass Heart (feat. Kiro)");
    assert_eq!(read("Glass Heart (feat. Kiro & Dax9)", "Nightmint"), "Nightmint — Glass Heart (feat. Kiro & Dax9)");
    assert_eq!(read("Glass Heart w/ kiro (prod. dax9)", "Nightmint"), "Nightmint — Glass Heart (feat. kiro)");
    assert_eq!(
        read("velvet ghost [ft. kiro & dax9] - glass heart", "x"),
        "velvet ghost — glass heart (feat. kiro & dax9)"
    );
    // Co-artists before the dash: the first one, like a streaming scrobble.
    assert_eq!(read("Velvet Ghost x Kiro - Glass Heart", "x"), "Velvet Ghost — Glass Heart");
    assert_eq!(read("VELVET GHOST AND KIRO - 40", "x"), "VELVET GHOST — 40");
    assert_eq!(read("Velvet Ghost + Kiro - Glass Heart", "x"), "Velvet Ghost — Glass Heart");
    // An artist written as a handle is the artist.
    assert_eq!(read("@velvetghost - glass heart", "x"), "velvetghost — glass heart");
    // The artist isn't their own guest.
    assert_eq!(read("Glass Heart (feat. Nightmint)", "Nightmint"), "Nightmint — Glass Heart");
}

#[test]
fn song_then_artist_is_turned_around() {
    assert_eq!(read("Glass Heart - Velvet Ghost", "a fan"), "Velvet Ghost — Glass Heart");
    assert_eq!(read("Cold Hands - Nightmint (sped up)", "a fan"), "Nightmint — Cold Hands");
    assert_eq!(read("in & out- kiro (p. someone)", "a fan"), "kiro — in & out");
    // The uploader's own name on the left stays the artist.
    assert_eq!(read("Nightmint - kiro", "Nightmint"), "Nightmint — kiro");
    // A known artist on the left: nothing to turn.
    assert_eq!(read("Velvet Ghost x Kiro - Nightmint", "x"), "Velvet Ghost — Nightmint");
    let s = parse("Glass Heart - Velvet Ghost", "a fan", &known).unwrap();
    assert!(s.swapped);
    let back = s.reversed().unwrap();
    assert_eq!((back.artist.as_str(), back.title.as_str(), back.swapped), ("Glass Heart", "Velvet Ghost", false));
}

#[test]
fn the_uploader_when_the_title_names_nobody() {
    assert_eq!(read("Glass Heart", "Nightmint"), "Nightmint — Glass Heart");
    // An artist's archive is the artist.
    assert_eq!(read("Glass Heart", "nightmint archive"), "nightmint — Glass Heart");
    assert_eq!(read("Glass Heart", "Official Nightmint Archive"), "Nightmint — Glass Heart");
    assert_eq!(read("Glass Heart", "NIGHTMINT ARCHIVE [NTR]"), "NIGHTMINT — Glass Heart");
    assert_eq!(read("Glass Heart", "nightmint snippets/unreleased"), "nightmint — Glass Heart");
    assert_eq!(read("Glass Heart", "*++NightmintLeaks++*"), "Nightmint — Glass Heart");
    // The archive's titles often repeat the name.
    assert_eq!(read("Nightmint Glass Heart (unreleased)", "nightmint archive"), "Nightmint — Glass Heart");
    // Handles and aliases come off.
    assert_eq!(read("Glass Heart", "Nightmint (@mint_official)"), "Nightmint — Glass Heart");
    assert_eq!(read("Glass Heart", "Nightmint, NM, Mint"), "Nightmint — Glass Heart");
    assert_eq!(read("Glass Heart", "@nightmint"), "nightmint — Glass Heart");
    // A repost channel, or a name of decoration only: nobody.
    assert_eq!(read("Glass Heart", "~ Midnight Audios Radio ~"), "-");
    assert_eq!(read("Glass Heart", "\u{200e}\u{3164}"), "-");
    assert_eq!(read("Glass Heart", "---+__+---"), "-");
    // ...unless a known artist leads the title.
    assert_eq!(read("nightmint glass heart prod dax9", "\u{3164}"), "nightmint — glass heart");
}

#[test]
fn tags_that_were_the_whole_title_stay() {
    assert_eq!(read("Velvet Ghost - #walking (prod. kiro)", "x"), "Velvet Ghost — walking");
    assert_eq!(read("++* GLASS HEART ** +", "Nightmint"), "Nightmint — GLASS HEART");
    assert_eq!(read("Velvet Ghost ~ prod kiro", "Nightmint"), "Nightmint — Velvet Ghost");
    assert_eq!(read("\u{3164}", "Nightmint"), "-");
}

#[test]
fn names_compare_loosely() {
    assert!(same("Nightmint", "NIGHTMINT"));
    assert!(same("Beyoncé", "beyonce"));
    assert!(same("Velvet Ghost!", "velvet ghost"));
    assert!(!same("", ""));
    assert!(!same("Nightmint", "Nightmints"));
}
