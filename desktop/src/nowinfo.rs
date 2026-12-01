//! What a system Now Playing widget is told, as plain data: the metadata mapping of the
//! Mac app's `PlayerEngine.updateNowPlayingInfo` and the rules for when to push it again.
//! The macOS (`macos_media.rs`) and Windows (`smtc.rs`) sessions apply it to their APIs;
//! this module has no platform code, so the mapping is unit-tested on every host.

#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]

use std::time::Instant;

use crate::media::{MediaState, MediaStatus};

/// Windows' AppUserModelID for the app: the process's, and the installer's registry entry that
/// gives the media overlay its name and icon.
#[cfg_attr(not(windows), allow(dead_code))] // Windows (SMTC) only
pub const APP_ID: &str = "app.swiftcloud.SwiftCloud";

/// `MPNowPlayingInfoCenter`'s title / artist / album / duration / elapsed / rate.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub title: String,
    pub artist: String,
    /// The track's genre: the Mac app shows it as the album.
    pub album: Option<String>,
    pub duration: f64,
    pub elapsed: f64,
    /// The speed while playing, else 0.0: the widget extrapolates the elapsed time from it.
    pub rate: f64,
}

/// The artist line for a track with no uploader name.
pub const UNKNOWN_ARTIST: &str = "Unknown artist";

/// The info for a state, or None with no track (the widget is then cleared).
pub fn info(state: &MediaState) -> Option<Info> {
    let track = state.track.as_ref()?;
    let artist = track.artist.trim();
    Some(Info {
        title: track.title.clone(),
        artist: if artist.is_empty() { UNKNOWN_ARTIST.into() } else { artist.into() },
        album: track.album.clone().filter(|a| !a.trim().is_empty()),
        duration: finite_or_zero(state.duration),
        elapsed: finite_or_zero(state.position),
        rate: if state.status == MediaStatus::Playing { state.rate() } else { 0.0 },
    })
}

fn finite_or_zero(v: f64) -> f64 {
    if v.is_finite() {
        v.max(0.0)
    } else {
        0.0
    }
}

/// What the widget last got: the fields it shows, and the elapsed time it extrapolates from.
#[derive(Clone, Debug)]
pub struct Pushed {
    pub id: i64,
    pub info: Info,
    /// Bumped whenever new artwork was attached.
    pub art: u32,
    pub at: Instant,
}

/// How far the widget's extrapolated elapsed time may drift from the player's before it is
/// told again (the Mac app pushes on state changes only and trusts the extrapolation).
const DRIFT: f64 = 1.5;

/// Whether to push `now` (the track `id` with its artwork generation `art`). Position
/// ticks alone don't: the widget counts on its own while playing.
pub fn should_push(last: Option<&Pushed>, id: i64, now: &Info, art: u32, seeked: bool, at: Instant) -> bool {
    let Some(last) = last else { return true };
    if last.id != id || last.art != art || seeked {
        return true;
    }
    let (a, b) = (&last.info, now);
    if a.title != b.title || a.artist != b.artist || a.album != b.album || a.rate != b.rate {
        return true;
    }
    // The duration is learned while a stream opens: a second's change is worth a push.
    if (a.duration - b.duration).abs() >= 1.0 {
        return true;
    }
    let expected = a.elapsed + a.rate * at.saturating_duration_since(last.at).as_secs_f64();
    (expected - b.elapsed).abs() > DRIFT
}

/// `PlayerEngine.showIdle`: macOS sends the media keys to the app that last reported
/// "playing", and a paused report alone doesn't register. A restored (not yet playing) track is
/// therefore reported as playing for a moment, once, with no audio. True when that is due.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // macOS (media keys) only
pub fn needs_idle_claim(claimed: bool, state: &MediaState) -> bool {
    !claimed && state.track.is_some() && state.status != MediaStatus::Playing
}

/// How long the idle claim says "playing" before the real state is reported again.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // macOS (media keys) only
pub const IDLE_CLAIM_SECS: u64 = 1;

/// Seconds as a WinRT `TimeSpan` (100 ns ticks).
#[cfg_attr(not(windows), allow(dead_code))] // Windows (SMTC) only
pub fn ticks(seconds: f64) -> i64 {
    (finite_or_zero(seconds) * 10_000_000.0).round() as i64
}

/// The artwork as a URI Windows accepts: the media layer's `file://<path>` (the path as the OS
/// prints it, backslashes and all) becomes `file:///C:/dir/with%20space/cover.jpg`; other URLs
/// are passed through.
#[cfg_attr(not(windows), allow(dead_code))] // Windows (SMTC) only
pub fn art_uri(url: &str) -> String {
    let Some(path) = url.strip_prefix("file://") else { return url.to_string() };
    let path = path.replace('\\', "/");
    let mut out = String::from("file://");
    if !path.starts_with('/') {
        out.push('/');
    }
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // macOS (Dock menu) only
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockAction {
    PlayPause,
    Next,
    Previous,
    Like,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // macOS (Dock menu) only
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DockItem {
    /// The current track, greyed out.
    Info(String),
    Separator,
    /// A title, its SF Symbol name and what it does.
    Action(&'static str, &'static str, DockAction),
}

/// The Dock icon's menu (`AppDelegate.applicationDockMenu`): the track, transport, and Like /
/// Unlike for a SoundCloud track. `liked`: whether the current track is liked, None when it
/// can't be (a local file, or nothing playing).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // macOS (Dock menu) only
pub fn dock_items(state: &MediaState, liked: Option<bool>) -> Vec<DockItem> {
    let mut items = vec![];
    if let Some(track) = &state.track {
        items.push(DockItem::Info(format!("{} \u{b7} {}", track.title, track.artist)));
        items.push(DockItem::Separator);
    }
    let playing = state.status == MediaStatus::Playing;
    items.push(DockItem::Action(
        if playing { "Pause" } else { "Play" },
        if playing { "pause.fill" } else { "play.fill" },
        DockAction::PlayPause,
    ));
    items.push(DockItem::Action("Next", "forward.fill", DockAction::Next));
    items.push(DockItem::Action("Previous", "backward.fill", DockAction::Previous));
    if let (Some(_), Some(liked)) = (&state.track, liked) {
        items.push(DockItem::Separator);
        items.push(match liked {
            true => DockItem::Action("Unlike", "heart.slash", DockAction::Like),
            false => DockItem::Action("Like", "heart", DockAction::Like),
        });
    }
    items
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::media::MediaTrack;

    fn state(status: MediaStatus, position: f64) -> MediaState {
        MediaState {
            status,
            track: Some(MediaTrack {
                local: false,
                id: 7,
                gone: false,
                title: "Song".into(),
                artist: "Someone".into(),
                album: Some("House".into()),
                art_url: None,
                art_web: None,
                link: None,
            }),
            duration: 200.0,
            position,
            ..MediaState::default()
        }
    }

    #[test]
    fn maps_the_macs_fields() {
        let i = info(&state(MediaStatus::Playing, 12.5)).unwrap();
        assert_eq!(
            i,
            Info {
                title: "Song".into(),
                artist: "Someone".into(),
                album: Some("House".into()),
                duration: 200.0,
                elapsed: 12.5,
                rate: 1.0
            }
        );
        assert_eq!(info(&state(MediaStatus::Paused, 3.0)).unwrap().rate, 0.0);
    }

    #[test]
    fn missing_artist_and_album_and_bad_numbers() {
        let mut s = state(MediaStatus::Paused, f64::NAN);
        s.duration = -4.0;
        let t = s.track.as_mut().unwrap();
        t.artist = "  ".into();
        t.album = Some(String::new());
        let i = info(&s).unwrap();
        assert_eq!(i.artist, "Unknown artist");
        assert_eq!(i.album, None);
        assert_eq!((i.duration, i.elapsed), (0.0, 0.0));
    }

    #[test]
    fn no_track_no_info() {
        assert!(info(&MediaState::default()).is_none());
    }

    fn pushed(s: &MediaState, at: Instant) -> Pushed {
        Pushed { id: 7, info: info(s).unwrap(), art: 0, at }
    }

    #[test]
    fn pushes_on_change_not_on_ticks() {
        let t0 = Instant::now();
        let playing = state(MediaStatus::Playing, 10.0);
        assert!(should_push(None, 7, &info(&playing).unwrap(), 0, false, t0));
        let last = pushed(&playing, t0);
        // Two seconds later the player is at 12: exactly what the widget extrapolates.
        let later = t0 + Duration::from_secs(2);
        let tick = info(&state(MediaStatus::Playing, 12.0)).unwrap();
        assert!(!should_push(Some(&last), 7, &tick, 0, false, later));
        // Paused, a seek, new artwork and another track each push.
        let paused = info(&state(MediaStatus::Paused, 12.0)).unwrap();
        assert!(should_push(Some(&last), 7, &paused, 0, false, later));
        assert!(should_push(Some(&last), 7, &tick, 0, true, later));
        assert!(should_push(Some(&last), 7, &tick, 1, false, later));
        assert!(should_push(Some(&last), 8, &tick, 0, false, later));
    }

    #[test]
    fn pushes_when_the_position_drifts() {
        let t0 = Instant::now();
        let last = pushed(&state(MediaStatus::Playing, 10.0), t0);
        // A stall: three seconds passed, the player only moved half a second.
        let now = info(&state(MediaStatus::Playing, 10.5)).unwrap();
        assert!(should_push(Some(&last), 7, &now, 0, false, t0 + Duration::from_secs(3)));
        // A paused widget doesn't extrapolate.
        let paused = pushed(&state(MediaStatus::Paused, 10.0), t0);
        let same = info(&state(MediaStatus::Paused, 10.0)).unwrap();
        assert!(!should_push(Some(&paused), 7, &same, 0, false, t0 + Duration::from_secs(60)));
    }

    #[test]
    fn learning_the_duration_pushes() {
        let t0 = Instant::now();
        let mut s = state(MediaStatus::Paused, 0.0);
        s.duration = 0.0;
        let last = pushed(&s, t0);
        let now = info(&state(MediaStatus::Paused, 0.0)).unwrap();
        assert!(should_push(Some(&last), 7, &now, 0, false, t0));
    }

    #[test]
    fn idle_claim_is_for_a_restored_track_once() {
        assert!(needs_idle_claim(false, &state(MediaStatus::Paused, 5.0)));
        assert!(!needs_idle_claim(true, &state(MediaStatus::Paused, 5.0)));
        assert!(!needs_idle_claim(false, &state(MediaStatus::Playing, 5.0)));
        assert!(!needs_idle_claim(false, &MediaState::default()));
    }

    #[test]
    fn ticks_are_hundred_nanoseconds() {
        assert_eq!(ticks(1.5), 15_000_000);
        assert_eq!(ticks(-3.0), 0);
        assert_eq!(ticks(f64::INFINITY), 0);
    }

    #[test]
    fn art_uris_for_windows() {
        assert_eq!(art_uri(r"file://C:\Users\me\AppData\cover 1.jpg"), "file:///C:/Users/me/AppData/cover%201.jpg");
        assert_eq!(art_uri("file:///home/me/\u{e9}.png"), "file:///home/me/%C3%A9.png");
        assert_eq!(art_uri("https://i1.sndcdn.com/a-t300x300.jpg"), "https://i1.sndcdn.com/a-t300x300.jpg");
    }

    #[test]
    fn dock_menu_mirrors_the_macs() {
        use DockAction::*;
        use DockItem::*;
        let playing = dock_items(&state(MediaStatus::Playing, 1.0), Some(false));
        assert_eq!(
            playing,
            vec![
                Info("Song \u{b7} Someone".into()),
                Separator,
                Action("Pause", "pause.fill", PlayPause),
                Action("Next", "forward.fill", Next),
                Action("Previous", "backward.fill", Previous),
                Separator,
                Action("Like", "heart", Like),
            ]
        );
        let paused = dock_items(&state(MediaStatus::Paused, 1.0), Some(true));
        assert_eq!(paused[2], Action("Play", "play.fill", PlayPause));
        assert_eq!(paused[6], Action("Unlike", "heart.slash", Like));
        // A local file has no Like; no track has no header and no Like.
        assert_eq!(dock_items(&state(MediaStatus::Paused, 1.0), None).len(), 5);
        assert_eq!(dock_items(&MediaState::default(), Some(true)).len(), 3);
    }
}
