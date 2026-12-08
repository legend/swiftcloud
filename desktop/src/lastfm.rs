//! Last.fm in the app: the Settings › Playback group and the player's states handed to the
//! engine's scrobbler (`swiftcloud_core::lastfm`), which does everything else on its own
//! thread (signing in, reading the names, MusicBrainz, the queue).
//!
//! Like scbot, it speaks for the person only from their own window: the app on its own
//! library, saving, playing aloud.

use std::rc::Rc;
use std::sync::Arc;

use slint::ComponentHandle;
use swiftcloud_core::lastfm::{Credentials, Observation, Playing, Scrobbler, Status};

use crate::media::{MediaSession, MediaState, MediaStatus};
use crate::prefs::Prefs;
use crate::scbot::Run;
use crate::services::Services;

#[derive(Clone)]
pub struct Lastfm(Option<Rc<Scrobbler>>);

impl Lastfm {
    pub fn install(ui: &crate::AppWindow, prefs: &Arc<Prefs>, services: Option<&Arc<Services>>, run: Run) -> Self {
        let g = ui.global::<crate::Pages>();
        let creds = Credentials::built_in();
        g.set_lastfm_available(creds.is_some());
        g.set_lastfm_enabled(prefs.lastfm());
        let scrobbler = creds.zip(services.filter(|_| run.may_share())).map(|(creds, s)| {
            let weak = ui.as_weak();
            Rc::new(Scrobbler::start(
                creds,
                s.store(),
                prefs.lastfm(),
                |url| {
                    if let Err(e) = crate::signin::open_browser(&url) {
                        swiftcloud_core::diag!("[lastfm] couldn't open the browser: {e}");
                    }
                },
                move |status| {
                    let weak = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            show(&ui, &status);
                        }
                    });
                },
            ))
        });
        if scrobbler.is_none() && g.get_lastfm_available() && !run.may_share() {
            // A test window or a copy: the card says why nothing happens.
            g.set_lastfm_status("Last.fm scrobbles only from the app on your own library.".into());
        }
        let (theirs, saved) = (scrobbler.clone(), prefs.clone());
        g.on_lastfm_toggled(move |on| {
            saved.set_lastfm(on);
            if let Some(s) = &theirs {
                s.set_enabled(on);
            }
        });
        let theirs = scrobbler.clone();
        g.on_lastfm_connect(move || {
            if let Some(s) = &theirs {
                s.connect();
            }
        });
        let theirs = scrobbler.clone();
        g.on_lastfm_disconnect(move || {
            if let Some(s) = &theirs {
                s.disconnect();
            }
        });
        Self(scrobbler)
    }

    /// What the controller publishes to.
    pub fn session(&self) -> Option<Box<dyn MediaSession>> {
        self.0.clone().map(|s| Box::new(Session(s)) as Box<dyn MediaSession>)
    }

    /// The event loop ended.
    pub fn quit(&self) {
        if let Some(s) = &self.0 {
            s.quit();
        }
    }
}

fn show(ui: &crate::AppWindow, status: &Status) {
    let g = ui.global::<crate::Pages>();
    g.set_lastfm_account(status.account.clone().unwrap_or_default().into());
    g.set_lastfm_connecting(status.connecting);
    g.set_lastfm_problem(status.problem.is_some());
    g.set_lastfm_status(status_line(status).into());
}

/// The card's line: the problem, else what was scrobbled last and what waits.
fn status_line(status: &Status) -> String {
    if let Some(p) = &status.problem {
        return p.clone();
    }
    if status.account.is_none() {
        return String::new();
    }
    let waiting = match status.pending {
        0 => String::new(),
        1 => "1 scrobble waiting to be sent.".into(),
        n => format!("{n} scrobbles waiting to be sent."),
    };
    match &status.last {
        Some(last) if waiting.is_empty() => format!("Last scrobbled: {last}"),
        Some(last) => format!("Last scrobbled: {last}. {waiting}"),
        None => waiting,
    }
}

/// What the scrobbler is told of `state`: a track only while it really plays aloud.
fn observation(state: &MediaState) -> Observation {
    let track = state.track.as_ref().filter(|_| state.audible).map(|t| Playing {
        id: t.id,
        title: t.title.clone(),
        artist: t.artist.clone(),
        local: t.local,
        duration: state.duration,
    });
    Observation {
        playing: track.is_some() && state.status == MediaStatus::Playing,
        track,
        position: state.position.max(0.0),
    }
}

struct Session(Rc<Scrobbler>);

impl MediaSession for Session {
    fn publish(&self, state: &MediaState, _seeked: bool) {
        self.0.observe(observation(state));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaTrack;

    #[test]
    fn only_what_plays_aloud_is_told() {
        let track = MediaTrack {
            id: 7,
            local: false,
            gone: false,
            title: "Artist - Song (prod. x)".into(),
            artist: "uploader".into(),
            album: None,
            art_url: None,
            art_web: None,
            link: None,
        };
        let mut state = MediaState {
            status: MediaStatus::Playing,
            track: Some(track),
            duration: 180.0,
            position: 3.5,
            audible: true,
            ..MediaState::default()
        };
        let o = observation(&state);
        assert!(o.playing);
        let t = o.track.unwrap();
        assert_eq!(
            (t.id, t.title.as_str(), t.artist.as_str(), t.duration),
            (7, "Artist - Song (prod. x)", "uploader", 180.0)
        );
        state.status = MediaStatus::Paused;
        assert!(!observation(&state).playing);
        // The simulated player (a test window) is nobody's listening.
        state.status = MediaStatus::Playing;
        state.audible = false;
        assert_eq!(observation(&state), Observation { track: None, playing: false, position: 3.5 });
    }

    #[test]
    fn the_card_says_what_happened() {
        let mut s = Status { account: Some("someone".into()), enabled: true, ..Status::default() };
        assert_eq!(status_line(&s), "");
        s.last = Some("Artist — Song".into());
        assert_eq!(status_line(&s), "Last scrobbled: Artist — Song");
        s.pending = 3;
        assert_eq!(status_line(&s), "Last scrobbled: Artist — Song. 3 scrobbles waiting to be sent.");
        s.problem = Some("Last.fm can't be reached right now; scrobbles will be sent later.".into());
        assert!(status_line(&s).starts_with("Last.fm can't"));
        assert_eq!(status_line(&Status::default()), "");
    }
}
