//! scbot, the project's Discord bot: its card in Settings › Playback ("Add to Discord") and
//! the answer to its "what's playing?" (`swiftcloud_core::now_playing` holds the connection
//! it asks on, only while the account is linked to scbot and something plays).
//!
//! The answer follows the same published states as Discord Rich Presence and the system's
//! media session. It speaks for the person only from their own window: the app on its own
//! library, signed in to the official API, playing aloud. Of a local file or a track that was
//! taken down, title, artist and cover address are told (the bot can't look them up); a
//! private track reads as stopped.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use slint::ComponentHandle;
use swiftcloud_core::now_playing::{self, Link, Metadata, Reporter, Snapshot, State};

use crate::media::{MediaSession, MediaState, MediaStatus, MediaTrack};
use crate::prefs::Prefs;
use crate::services::{ServiceEvent, Services};

/// Where a person adds the bot (for themselves or to a server: Discord's page asks). The
/// application id is public.
pub const ADD_URL: &str = "https://discord.com/oauth2/authorize?client_id=1526099169440301178";

/// What decides whether a run may speak for the person at all.
#[derive(Clone, Copy, Debug)]
pub struct Run {
    /// The app on its own library, the only one running (never a copy, a named database, the
    /// fixture or a second instance).
    pub own_library: bool,
    /// This run saves to that library.
    pub saves: bool,
    pub parity: bool,
    /// `--state`.
    pub staged: bool,
    pub null_audio: bool,
    /// `--api-base`: a mock's account.
    pub mock: bool,
}

impl Run {
    pub fn may_share(self) -> bool {
        self.own_library && self.saves && !(self.parity || self.staged || self.null_audio || self.mock)
    }
}

/// What the bot is told of `state`, if it asks.
fn snapshot(state: &MediaState) -> Snapshot {
    let Some(track) = state.track.as_ref().filter(|t| state.audible && shareable(t)) else {
        return Snapshot::STOPPED;
    };
    let ended = state.duration > 0.0 && state.position >= state.duration;
    let told = match state.status {
        MediaStatus::Playing => State::Playing,
        MediaStatus::Paused if !ended => State::Paused,
        // The queue's end leaves the last track in the bar, at its end.
        MediaStatus::Paused | MediaStatus::Stopped => return Snapshot::STOPPED,
    };
    // Nothing the bot could look up: it is told what it is.
    let unknown = track.local || track.gone;
    let metadata = unknown.then(|| {
        Arc::new(Metadata { title: track.title.clone(), artist: track.artist.clone(), artwork: track.art_web.clone() })
    });
    Snapshot {
        metadata,
        track_id: track.id,
        position_ms: (state.position.max(0.0) * 1000.0) as i64,
        duration_ms: (state.duration.max(0.0) * 1000.0) as i64,
        state: told,
        speed: (state.rate() * 1000.0).round() as u32,
    }
}

/// The model doesn't keep a track's `sharing`, but a private one's address ends in its secret ("/s-…").
fn shareable(track: &MediaTrack) -> bool {
    let private = track.link.as_deref().is_some_and(|link| {
        let path = link.split(['?', '#']).next().unwrap_or_default();
        path.trim_end_matches('/').rsplit('/').next().is_some_and(|last| last.starts_with("s-"))
            && path.trim_end_matches('/').split('/').count() > 5
    });
    track.local || (track.id > 0 && !private)
}

#[derive(Clone)]
pub struct Scbot(Option<Rc<Reporter>>);

impl Scbot {
    /// The Settings switch, and the connection when this run may have it.
    pub fn install(ui: &crate::AppWindow, prefs: &Arc<Prefs>, services: Option<&Arc<Services>>, run: Run) -> Self {
        let reporter = services.filter(|_| run.may_share()).and_then(|s| {
            let login = s.official();
            let url = now_playing::endpoint(login.broker())?;
            let weak = ui.as_weak();
            let on_link = move |link| {
                let weak = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        show(&ui, link);
                    }
                });
            };
            Some(Rc::new(Reporter::start(url, login, prefs.scbot_share(), on_link)))
        });
        let g = ui.global::<crate::Pages>();
        g.set_scbot_share(prefs.scbot_share());
        let (prefs, theirs) = (prefs.clone(), reporter.clone());
        g.on_scbot_share_toggled(move |on| {
            prefs.set_scbot_share(on);
            if let Some(r) = &theirs {
                r.set_enabled(on);
            }
        });
        ACTIVE.with(|a| *a.borrow_mut() = reporter.as_ref().map(Rc::downgrade).unwrap_or_default());
        Self(reporter)
    }

    /// What the controller publishes to.
    pub fn session(&self) -> Option<Box<dyn MediaSession>> {
        self.0.clone().map(|r| Box::new(Session(r)) as Box<dyn MediaSession>)
    }

    pub fn service_event(&self, event: &ServiceEvent) {
        if let (Some(r), ServiceEvent::Account | ServiceEvent::AccountSwitched) = (&self.0, event) {
            r.account_changed();
        }
    }

    /// The event loop ended.
    pub fn quit(&self) {
        if let Some(r) = &self.0 {
            r.quit();
        }
    }
}

thread_local! {
    /// The app's one, for the Add to Discord actions.
    static ACTIVE: RefCell<Weak<Reporter>> = const { RefCell::new(Weak::new()) };
}

/// The card's line on the link, and whether something is to be done about it.
fn link_line(link: Link) -> (&'static str, bool) {
    match link {
        Link::Unknown => ("", false),
        Link::Linked => ("Connected to scbot.", false),
        Link::NotLinked => (
            "The SoundCloud account signed in here isn't connected to scbot. Use /connect on Discord and pick this account; SwiftCloud notices by itself.",
            true,
        ),
        Link::NoLogin => ("scbot can't recognise you until you connect SwiftCloud to your SoundCloud account.", true),
        Link::Unreachable => ("scbot can't be reached right now. SwiftCloud keeps trying while something plays.", true),
    }
}

fn show(ui: &crate::AppWindow, link: Link) {
    let g = ui.global::<crate::Pages>();
    let (line, problem) = link_line(link);
    g.set_scbot_status(line.into());
    g.set_scbot_problem(problem);
    g.set_scbot_connect(link == Link::NoLogin);
}

/// The settings are being opened: they say whether the account is linked.
pub fn check() {
    if let Some(r) = ACTIVE.with(|a| a.borrow().upgrade()) {
        r.check();
    }
}

/// Discord's page is being opened: the account may be linked in a moment.
pub fn adding() {
    if let Some(r) = ACTIVE.with(|a| a.borrow().upgrade()) {
        r.nudge();
    }
}

struct Session(Rc<Reporter>);

impl MediaSession for Session {
    fn publish(&self, state: &MediaState, _seeked: bool) {
        self.0.publish(snapshot(state));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(id: i64, link: Option<&str>) -> MediaState {
        MediaState {
            status: MediaStatus::Playing,
            track: Some(MediaTrack {
                id,
                local: false,
                gone: false,
                title: "A".into(),
                artist: "B".into(),
                album: None,
                art_url: None,
                art_web: None,
                link: link.map(str::to_string),
            }),
            duration: 200.0,
            position: 12.345,
            audible: true,
            ..MediaState::default()
        }
    }

    const OWN: Run =
        Run { own_library: true, saves: true, parity: false, staged: false, null_audio: false, mock: false };

    #[test]
    fn only_the_persons_own_window_speaks_for_them() {
        assert!(OWN.may_share());
        for run in [
            Run { own_library: false, ..OWN },
            Run { saves: false, ..OWN },
            Run { parity: true, ..OWN },
            Run { staged: true, ..OWN },
            Run { null_audio: true, ..OWN },
            Run { mock: true, ..OWN },
        ] {
            assert!(!run.may_share(), "{run:?}");
        }
    }

    #[test]
    fn a_state_becomes_what_is_told() {
        let mut s = state(7, Some("https://soundcloud.com/a/b"));
        let told = Snapshot {
            track_id: 7,
            position_ms: 12_345,
            duration_ms: 200_000,
            state: State::Playing,
            speed: 1000,
            metadata: None,
        };
        assert_eq!(snapshot(&s), told);
        s.status = MediaStatus::Paused;
        assert_eq!(snapshot(&s), Snapshot { state: State::Paused, ..told.clone() });
        s.position = 200.0;
        assert_eq!(snapshot(&s), Snapshot::STOPPED, "the queue's end");
        s.status = MediaStatus::Playing;
        assert_eq!(snapshot(&s).state, State::Playing, "the last moment of a track that plays");
        s.status = MediaStatus::Stopped;
        assert_eq!(snapshot(&s), Snapshot::STOPPED);
        assert_eq!(snapshot(&MediaState::default()), Snapshot::STOPPED);
    }

    #[test]
    fn private_and_simulated_plays_are_not_told_and_local_ones_by_name() {
        // A local file is told by what it is called, whatever its id; so is one taken down.
        for (id, local, gone) in [(-7, true, false), (7, true, false), (7, false, true)] {
            let mut s = state(id, None);
            (s.track.as_mut().unwrap().local, s.track.as_mut().unwrap().gone) = (local, gone);
            let m = snapshot(&s).metadata.expect("metadata");
            assert_eq!((m.title.as_str(), m.artist.as_str(), &m.artwork), ("A", "B", &None));
        }
        assert!(snapshot(&state(7, None)).metadata.is_none(), "what SoundCloud has, the bot looks up");
        // A taken-down private track stays untold.
        let mut s = state(7, Some("https://soundcloud.com/a/b/s-Ab12Cd"));
        s.track.as_mut().unwrap().gone = true;
        assert_eq!(snapshot(&s), Snapshot::STOPPED);
        for private in ["https://soundcloud.com/a/b/s-Ab12Cd", "https://soundcloud.com/a/b/s-Ab12Cd?si=x"] {
            assert_eq!(snapshot(&state(7, Some(private))), Snapshot::STOPPED, "{private}");
        }
        // A public track's own name may start the same way, and a taken-down one has no link.
        assert_eq!(snapshot(&state(7, Some("https://soundcloud.com/a/s-class"))).track_id, 7);
        assert_eq!(snapshot(&state(7, None)).track_id, 7);
        // The simulated transport (no engine) plays nothing.
        assert_eq!(snapshot(&MediaState { audible: false, ..state(7, None) }), Snapshot::STOPPED);
    }

    /// The link that is opened, exactly: https, Discord, only the public id.
    #[test]
    fn the_add_link_is_discords_authorize_page() {
        assert_eq!(ADD_URL, "https://discord.com/oauth2/authorize?client_id=1526099169440301178");
    }

    /// Settings say why /sc doesn't show SwiftCloud, and nothing before anything is known.
    #[test]
    fn the_card_says_how_the_link_stands() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::AppWindow::new().unwrap();
        let g = ui.global::<crate::Pages>();
        for (link, has, problem) in [
            (Link::NotLinked, "/connect", true),
            (Link::NoLogin, "connect SwiftCloud", true),
            (Link::Unreachable, "reached", true),
            (Link::Linked, "Connected", false),
        ] {
            show(&ui, link);
            assert!(g.get_scbot_status().contains(has), "{link:?}");
            assert_eq!(g.get_scbot_problem(), problem, "{link:?}");
            assert_eq!(g.get_scbot_connect(), link == Link::NoLogin, "{link:?}");
        }
        show(&ui, Link::Unknown);
        assert_eq!((g.get_scbot_status().as_str(), g.get_scbot_problem()), ("", false));
    }

    /// The switch in Settings saves, and is on until someone switches it off.
    #[test]
    fn sharing_is_on_until_switched_off() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::AppWindow::new().unwrap();
        let prefs = Prefs::new(None, false);
        let scbot = Scbot::install(&ui, &prefs, None, OWN);
        assert!(scbot.session().is_none(), "no services, nobody to speak for");
        let g = ui.global::<crate::Pages>();
        assert!(g.get_scbot_share());
        g.invoke_scbot_share_toggled(false);
        assert!(!prefs.scbot_share());
        Scbot::install(&ui, &prefs, None, OWN);
        assert!(!g.get_scbot_share());
    }
}

/// Settings in a headless window: the card's button, and a sheet too tall for the window.
#[cfg(test)]
mod settings_tests {
    use super::*;
    use std::time::Duration;

    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::LogicalPosition;

    /// What clicks down the sheet's right part (through the card's button) ask for, in a
    /// window `height` tall, after a wheel turn of `wheel`.
    fn actions(height: f32, wheel: f32) -> Vec<String> {
        let ui = crate::AppWindow::new().unwrap();
        ui.set_menu_bar_visible(false);
        ui.window().set_size(slint::LogicalSize::new(1000.0, height));
        ui.show().unwrap();
        let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
        let g = ui.global::<crate::Pages>();
        let log = seen.clone();
        g.on_action(move |a| log.borrow_mut().push(a.to_string()));
        g.set_settings_tab(1);
        g.set_sheet(3);
        let wait = || i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(400));
        wait();
        wait();
        let position = LogicalPosition::new(500.0, height / 2.0);
        ui.window().dispatch_event(WindowEvent::PointerMoved { position });
        ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: wheel });
        wait();
        for y in (70..height as i32 - 70).step_by(12) {
            // The button's right end, clear of the tab chips above it (they would switch tabs).
            let position = LogicalPosition::new(712.0, y as f32);
            ui.window().dispatch_event(WindowEvent::PointerMoved { position });
            ui.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
            ui.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        }
        let seen = seen.borrow().clone();
        seen
    }

    #[test]
    fn the_cards_button_asks_for_the_link() {
        i_slint_backend_testing::init_no_event_loop();
        let seen = actions(900.0, 0.0);
        assert!(!seen.is_empty() && seen.iter().all(|a| a == "add-scbot"), "{seen:?}");
    }

    #[test]
    fn a_sheet_taller_than_the_window_scrolls() {
        i_slint_backend_testing::init_no_event_loop();
        assert!(actions(280.0, 0.0).is_empty(), "the card is below the fold");
        assert!(!actions(280.0, -120.0).is_empty(), "the wheel reaches it");
    }
}
