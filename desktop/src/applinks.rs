//! Links that open in SwiftCloud.
//!
//! A plain soundcloud.com link always opens SoundCloud's site: browsers never ask an app
//! about https links. So SwiftCloud hands out its own (Settings › Playback › Links, for Copy
//! Link): `PAGE#artist/track`, a static page (`site/open/` in the repository, on GitHub
//! Pages) that hands the browser `swiftcloud://open?url=https%3A%2F%2Fsoundcloud.com%2F…`,
//! which the browser offers to open in the app, and goes on to soundcloud.com for anyone
//! without it. The soundcloud.com path rides in the fragment, which browsers never send to a
//! server.
//!
//! The `swiftcloud://open` link reaches the app the way the sign-in callback does: on the Mac
//! as an Apple event (`url_scheme.rs`), elsewhere as the launch argument, passed to the
//! running window over the callback socket (`signin.rs`), or kept for the window this launch
//! opens. Either way it ends in `deliver`, and the window opens what the link points to as
//! if it had been pasted into Search.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};

/// The page that hands a link to the app (`site/open/index.html`).
pub const PAGE: &str = "https://legend.github.io/swiftcloud/open/";
pub const SCHEME_OPEN: &str = "swiftcloud://open";

/// Copy Link hands out `PAGE` links (Settings › Playback › Links).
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

/// `PAGE#path` for a soundcloud.com address (its query, tracking mostly, left out).
pub fn share_url(soundcloud_url: &str) -> Option<String> {
    let u = url::Url::parse(soundcloud_url).ok()?;
    if u.scheme() != "https" || !is_soundcloud(u.host_str()?) {
        return None;
    }
    let path = u.path().trim_matches('/');
    (!path.is_empty()).then(|| format!("{PAGE}#{path}"))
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
            Some("https://legend.github.io/swiftcloud/open/#some-artist/glass-heart")
        );
        assert_eq!(
            share_url("https://soundcloud.com/someone/sets/mix/s-AbC123").as_deref(),
            Some("https://legend.github.io/swiftcloud/open/#someone/sets/mix/s-AbC123"),
            "a private link keeps its secret, or it wouldn't open"
        );
        assert_eq!(share_url("https://example.com/a/b"), None);
        assert_eq!(share_url("http://soundcloud.com/a/b"), None);
        assert_eq!(share_url("https://soundcloud.com/"), None);
    }

    #[test]
    fn copy_link_follows_the_setting() {
        let sc = "https://soundcloud.com/a/b";
        set_sharing(false);
        assert_eq!(copied(sc), sc);
        set_sharing(true);
        assert_eq!(copied(sc), "https://legend.github.io/swiftcloud/open/#a/b");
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
