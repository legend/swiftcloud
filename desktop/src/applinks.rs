//! Links that open in SwiftCloud.
//!
//! A plain soundcloud.com link always opens SoundCloud's site: browsers never ask an app
//! about https links. So SwiftCloud hands out its own (Settings › Playback › Links, for Copy
//! Link): `listen.sc/artist/track` for `soundcloud.com/artist/track`, a page (the Worker in
//! `listen/`) that hands the browser `swiftcloud://open?url=https%3A%2F%2Fsoundcloud.com%2F…`,
//! which the browser offers to open in the app, and goes on to soundcloud.com for anyone
//! without it. It also gives chat apps the track's title and artwork, so the link previews
//! like SoundCloud's own. 1.5.0 handed out `LEGACY_PAGE#artist/track` (GitHub Pages), which
//! now forwards to listen.sc.
//!
//! The `swiftcloud://open` link reaches the app the way the sign-in callback does: on the Mac
//! as an Apple event (`url_scheme.rs`), elsewhere as the launch argument, passed to the
//! running window over the callback socket (`signin.rs`), or kept for the window this launch
//! opens. Either way it ends in `deliver`, and the window opens what the link points to as
//! if it had been pasted into Search.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};

/// The share links' site (`listen/`): `SHARE_SITE` + the soundcloud.com path.
pub const SHARE_SITE: &str = "https://listen.sc/";
const SHARE_HOST: &str = "listen.sc";
/// 1.5.0's share page (`site/open/`): `LEGACY_PAGE#` + the soundcloud.com path.
const LEGACY_PAGE: &str = "https://legend.github.io/swiftcloud/open/";
pub const SCHEME_OPEN: &str = "swiftcloud://open";

/// Copy Link hands out share links (Settings › Playback › Links).
static SHARE: AtomicBool = AtomicBool::new(false);

pub fn set_sharing(on: bool) {
    SHARE.store(on, Ordering::Relaxed);
}

/// What Copy Link puts on the clipboard for `soundcloud_url`.
pub fn copied(soundcloud_url: &str) -> String {
    if SHARE.load(Ordering::Relaxed) {
        share_url(soundcloud_url).unwrap_or_else(|| soundcloud_url.to_string())
    } else {
        soundcloud_url.to_string()
    }
}

/// `listen.sc/path` for a soundcloud.com address (its query, tracking mostly, left out).
/// Only soundcloud.com itself: m.soundcloud.com's paths are the same, on.soundcloud.com's
/// short links aren't.
pub fn share_url(soundcloud_url: &str) -> Option<String> {
    let u = url::Url::parse(soundcloud_url).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    if u.scheme() != "https"
        || !(host == "soundcloud.com" || host == "www.soundcloud.com" || host == "m.soundcloud.com")
    {
        return None;
    }
    let path = u.path().trim_matches('/');
    (!path.is_empty()).then(|| format!("{SHARE_SITE}{path}"))
}

/// The soundcloud.com address a share link (listen.sc, or 1.5.0's page) stands for, pasted
/// with or without its scheme.
pub fn from_share_link(text: &str) -> Option<String> {
    let t = text.trim();
    let with_scheme = if t.contains("://") { t.to_string() } else { format!("https://{t}") };
    let u = url::Url::parse(&with_scheme).ok()?;
    if !matches!(u.scheme(), "https" | "http") {
        return None;
    }
    let path = if u.host_str()?.eq_ignore_ascii_case(SHARE_HOST) {
        u.path().trim_matches('/').to_string()
    } else if u.as_str().split('#').next() == Some(LEGACY_PAGE) {
        u.fragment()?.trim_matches('/').to_string()
    } else {
        return None;
    };
    let ok = !path.is_empty()
        && !path.contains("..")
        && path.chars().all(|c| c.is_ascii_alphanumeric() || "._~-/%".contains(c));
    ok.then(|| format!("https://soundcloud.com/{path}"))
}

fn is_soundcloud(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "soundcloud.com" || host.ends_with(".soundcloud.com")
}

/// A `swiftcloud://open?url=…` link.
pub fn is_open_link(url: &str) -> bool {
    url.strip_prefix(SCHEME_OPEN).is_some_and(|rest| rest.is_empty() || rest.starts_with(['?', '/']))
}

/// The soundcloud.com address a `swiftcloud://open` link carries (https, SoundCloud's own
/// hosts only: anything else is ignored).
pub fn soundcloud_url(open_link: &str) -> Option<String> {
    if !is_open_link(open_link) {
        return None;
    }
    let u = url::Url::parse(open_link).ok()?;
    let target = u.query_pairs().find(|(k, _)| k == "url").map(|(_, v)| v.into_owned())?;
    let t = url::Url::parse(&target).ok()?;
    (t.scheme() == "https" && t.host_str().is_some_and(is_soundcloud)).then(|| t.to_string())
}

/// How the window opens a soundcloud.com address.
type Opener = Box<dyn Fn(String)>;

thread_local! {
    /// Opens a soundcloud.com address in the window (set by `main` on the UI thread), and a
    /// link that came before it was set.
    static OPEN: RefCell<Option<Opener>> = const { RefCell::new(None) };
    static WAITING: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The window's way of opening an address; links that arrived first are opened now.
pub fn set_handler(open: impl Fn(String) + 'static) {
    let waiting: Vec<String> = WAITING.with(|w| w.borrow_mut().drain(..).collect());
    for url in waiting {
        open(url);
    }
    OPEN.with(|o| *o.borrow_mut() = Some(Box::new(open)));
}

/// A `swiftcloud://open` link arrived (any thread): its address opens in the window.
pub fn deliver(open_link: String) {
    let Some(target) = soundcloud_url(&open_link) else {
        swiftcloud_core::diag!("[links] not a SoundCloud link; ignored");
        return;
    };
    let _ = slint::invoke_from_event_loop(move || {
        OPEN.with(|o| match &*o.borrow() {
            Some(open) => open(target),
            None => WAITING.with(|w| w.borrow_mut().push(target)),
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_links_carry_the_path_in_the_fragment() {
        assert_eq!(
            share_url("https://soundcloud.com/some-artist/glass-heart?utm_source=x").as_deref(),
            Some("https://listen.sc/some-artist/glass-heart")
        );
        assert_eq!(
            share_url("https://soundcloud.com/someone/sets/mix/s-AbC123").as_deref(),
            Some("https://listen.sc/someone/sets/mix/s-AbC123"),
            "a private link keeps its secret, or it wouldn't open"
        );
        assert_eq!(share_url("https://example.com/a/b"), None);
        assert_eq!(share_url("http://soundcloud.com/a/b"), None);
        assert_eq!(share_url("https://soundcloud.com/"), None);
        assert_eq!(share_url("https://on.soundcloud.com/AbCd1"), None, "a short link's path isn't one");
        assert_eq!(share_url("https://m.soundcloud.com/a/b").as_deref(), Some("https://listen.sc/a/b"));
    }

    #[test]
    fn share_links_stand_for_soundcloud_addresses() {
        for (link, sc) in [
            ("https://listen.sc/a/b", "https://soundcloud.com/a/b"),
            ("listen.sc/a/sets/mix/s-AbC123/", "https://soundcloud.com/a/sets/mix/s-AbC123"),
            ("https://LISTEN.sc/a/b?si=x", "https://soundcloud.com/a/b"),
            ("https://legend.github.io/swiftcloud/open/#a/b", "https://soundcloud.com/a/b"),
        ] {
            assert_eq!(from_share_link(link).as_deref(), Some(sc), "{link}");
        }
        for bad in [
            "https://listen.sc/",
            "https://listen.sc/a/%2e%2e/b/..",
            "https://listen.sc.evil.example/a/b",
            "https://evil.example/listen.sc/a",
            "https://legend.github.io/swiftcloud/open/",
            "https://legend.github.io/other/#a/b",
            "javascript:listen.sc/a",
        ] {
            assert_eq!(from_share_link(bad), None, "{bad}");
        }
    }

    #[test]
    fn copy_link_follows_the_setting() {
        let sc = "https://soundcloud.com/a/b";
        set_sharing(false);
        assert_eq!(copied(sc), sc);
        set_sharing(true);
        assert_eq!(copied(sc), "https://listen.sc/a/b");
        assert_eq!(copied("https://example.com/x"), "https://example.com/x");
        set_sharing(false);
    }

    #[test]
    fn open_links_only_reach_soundcloud() {
        let link = "swiftcloud://open?url=https%3A%2F%2Fsoundcloud.com%2Fa%2Fb";
        assert!(is_open_link(link));
        assert_eq!(soundcloud_url(link).as_deref(), Some("https://soundcloud.com/a/b"));
        assert_eq!(
            soundcloud_url("swiftcloud://open/?url=https://on.soundcloud.com/xyz").as_deref(),
            Some("https://on.soundcloud.com/xyz")
        );
        for bad in [
            "swiftcloud://open?url=https%3A%2F%2Fevil.example%2Fsoundcloud.com",
            "swiftcloud://open?url=http%3A%2F%2Fsoundcloud.com%2Fa",
            "swiftcloud://open?url=javascript%3Aalert(1)",
            "swiftcloud://open",
            "swiftcloud://opened?url=https%3A%2F%2Fsoundcloud.com%2Fa",
            "swiftcloud://oauth/callback?code=x",
        ] {
            assert_eq!(soundcloud_url(bad), None, "{bad}");
        }
        assert!(!is_open_link("swiftcloud://oauth/callback?code=x"));
    }
}
