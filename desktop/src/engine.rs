//! Which player a run gets, and the real engine's start.
//!
//! An ordinary launch always plays for real, signed in or not: a sign-in can come at any
//! time after launch, and downloads, local files and public tracks need none. Only runs on
//! made-up data, copies and captures simulate (`SimBackend`).

use swiftcloud_core::eq::EqPreset;
use swiftcloud_core::PlayerEvent;

use crate::controller::Backend;
use crate::pages::sound::Sound;
use crate::playback::Effect;

/// What the choice depends on (a struct so tests don't touch the process).
#[derive(Clone, Copy, Debug)]
pub struct Facts {
    /// --engine / --no-engine.
    pub engine: Option<bool>,
    pub null_audio: bool,
    /// The environment, --token-file or the database had a session token at launch.
    pub token: bool,
    pub services: bool,
    /// The installed app's own run: the real library, in place.
    pub ordinary: bool,
    /// A screenshot run (fixture, --parity, --state, --signed-out): no toasts.
    pub capture: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// The engine on the output device, opened at launch or (`at_launch` false) by the first
    /// play: a signed-out window shouldn't hold the sound device for nothing.
    Real { at_launch: bool },
    /// The engine into nowhere (--null-audio).
    Null,
    /// The simulated clock. `warn`: nobody asked for it, so playing says there is no sound.
    Sim { warn: bool },
}

pub fn choose(f: Facts) -> Choice {
    match f.engine {
        Some(false) => Choice::Sim { warn: false },
        _ if f.null_audio => Choice::Null,
        Some(true) => Choice::Real { at_launch: true },
        None if f.token => Choice::Real { at_launch: true },
        None if f.ordinary && f.services => Choice::Real { at_launch: false },
        None => Choice::Sim { warn: !f.capture },
    }
}

type Open = Box<dyn Fn() -> Result<Box<dyn Backend>, String>>;

/// The engine, opened when something is first played. When the device can't be opened the
/// track stays paused where it was and a toast says why; the next play tries again. (An
/// `Error` event would skip through the queue as if each track were at fault.)
pub struct LazyEngine {
    open: Open,
    inner: Option<Box<dyn Backend>>,
    /// Set before the engine was there.
    volume: Option<f32>,
    eq: Option<EqPreset>,
    skip_silence: Option<bool>,
    sound: Sound,
    next: Option<i64>,
    /// The track a failed open left waiting, and where it starts.
    waiting: Option<(i64, f64)>,
    notice: Option<String>,
}

impl LazyEngine {
    pub fn new(open: impl Fn() -> Result<Box<dyn Backend>, String> + 'static) -> Self {
        Self {
            open: Box::new(open),
            inner: None,
            volume: None,
            eq: None,
            skip_silence: None,
            sound: Sound::default(),
            next: None,
            waiting: None,
            notice: None,
        }
    }

    /// Open the engine if it isn't; false (with a notice) when that fails.
    pub fn start(&mut self) -> bool {
        if self.inner.is_some() {
            return true;
        }
        match (self.open)() {
            Ok(mut b) => {
                swiftcloud_core::diag!("[player] engine started");
                if let Some(v) = self.volume {
                    b.apply(&Effect::Volume(v), &mut Vec::new());
                }
                b.set_eq(self.eq.clone());
                b.set_sound(self.sound);
                if let Some(on) = self.skip_silence {
                    b.set_skip_silence(on);
                }
                self.inner = Some(b);
                true
            }
            Err(e) => {
                swiftcloud_core::diag!("[player] engine unavailable ({e}); the next play tries again");
                self.notice = Some(format!("Audio unavailable: {e}"));
                false
            }
        }
    }
}

impl Backend for LazyEngine {
    /// Real sound only once the engine is open (scbot is told of nothing else).
    fn audible(&self) -> bool {
        self.inner.as_ref().is_some_and(|b| b.audible())
    }

    fn apply(&mut self, effect: &Effect, events: &mut Vec<PlayerEvent>) {
        if let Some(b) = &mut self.inner {
            return b.apply(effect, events);
        }
        match *effect {
            Effect::Volume(v) => self.volume = Some(v),
            Effect::Load { id, .. } => {
                if self.start() {
                    self.waiting = None;
                    self.apply(effect, events);
                } else {
                    self.waiting = Some((id, 0.0));
                    events.push(PlayerEvent::Paused);
                }
            }
            Effect::Play => {
                let Some((id, at)) = self.waiting else { return };
                if !self.start() {
                    events.push(PlayerEvent::Paused);
                    return;
                }
                self.waiting = None;
                self.apply(&Effect::Load { id, autoplay: true }, events);
                if at > 0.0 {
                    self.apply(&Effect::Seek(at), events);
                }
                self.preload(self.next);
            }
            Effect::Seek(_) | Effect::Restart => {
                let to = if let Effect::Seek(s) = *effect { s } else { 0.0 };
                if let Some((_, at)) = &mut self.waiting {
                    *at = to;
                    events.push(PlayerEvent::Seeked { position: to });
                }
            }
            Effect::Pause => {}
        }
    }

    fn poll(&mut self, events: &mut Vec<PlayerEvent>) {
        if let Some(b) = &mut self.inner {
            b.poll(events);
        }
    }

    fn position(&self) -> f64 {
        match &self.inner {
            Some(b) => b.position(),
            None => self.waiting.map_or(0.0, |w| w.1),
        }
    }

    fn preload(&mut self, next: Option<i64>) {
        match &mut self.inner {
            Some(b) => b.preload(next),
            None => self.next = next,
        }
    }

    fn set_eq(&mut self, preset: Option<EqPreset>) {
        match &mut self.inner {
            Some(b) => b.set_eq(preset),
            None => self.eq = preset,
        }
    }

    fn set_sound(&mut self, sound: Sound) {
        self.sound = sound;
        if let Some(b) = &mut self.inner {
            b.set_sound(sound);
        }
    }

    fn set_skip_silence(&mut self, on: bool) {
        match &mut self.inner {
            Some(b) => b.set_skip_silence(on),
            None => self.skip_silence = Some(on),
        }
    }

    fn take_notice(&mut self) -> Option<String> {
        self.notice.take().or_else(|| self.inner.as_mut()?.take_notice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::{QueueItem, Status, Transport};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    const LAUNCH: Facts =
        Facts { engine: None, null_audio: false, token: false, services: true, ordinary: true, capture: false };

    #[test]
    fn the_lazy_engine_is_as_audible_as_the_engine_it_opened() {
        struct Heard;
        impl Backend for Heard {
            fn audible(&self) -> bool {
                true
            }
            fn apply(&mut self, _: &Effect, _: &mut Vec<PlayerEvent>) {}
            fn poll(&mut self, _: &mut Vec<PlayerEvent>) {}
            fn position(&self) -> f64 {
                0.0
            }
            fn set_eq(&mut self, _: Option<EqPreset>) {}
            fn set_skip_silence(&mut self, _: bool) {}
        }
        let mut e = LazyEngine::new(|| Ok(Box::new(Heard) as Box<dyn Backend>));
        assert!(!e.audible(), "not open yet");
        e.start();
        assert!(e.audible());
    }

    #[test]
    fn an_ordinary_launch_without_a_token_plays_for_real() {
        // The report: no --engine, no token yet, the sign-in comes later in the window.
        assert_eq!(choose(LAUNCH), Choice::Real { at_launch: false });
        assert_eq!(choose(Facts { token: true, ..LAUNCH }), Choice::Real { at_launch: true });
        // Copies, second instances and captures stay silent; only a capture never warns.
        assert_eq!(choose(Facts { ordinary: false, ..LAUNCH }), Choice::Sim { warn: true });
        assert_eq!(
            choose(Facts { ordinary: false, services: false, capture: true, ..LAUNCH }),
            Choice::Sim { warn: false }
        );
        // An ordinary run that can't have the engine says so.
        assert_eq!(choose(Facts { services: false, ..LAUNCH }), Choice::Sim { warn: true });
    }

    #[test]
    fn every_combination() {
        for bits in 0..32u32 {
            let on = |b: u32| (bits >> b) & 1 == 1;
            for engine in [None, Some(true), Some(false)] {
                let f =
                    Facts { engine, null_audio: on(0), token: on(1), services: on(2), ordinary: on(3), capture: on(4) };
                let got = choose(f);
                // What the old rule ran on the engine still does, on the same output; what
                // it simulated still is, except an ordinary run with services.
                let old = engine.unwrap_or(f.null_audio || f.token);
                let want = match (old, f.null_audio) {
                    (true, true) => Choice::Null,
                    (true, false) => Choice::Real { at_launch: true },
                    (false, _) if engine.is_none() && f.ordinary && f.services => Choice::Real { at_launch: false },
                    (false, _) => Choice::Sim { warn: engine.is_none() && !f.capture },
                };
                assert_eq!(got, want, "{f:?}");
            }
        }
    }

    /// Records what the engine is told.
    struct Told(Rc<RefCell<Vec<String>>>);

    impl Backend for Told {
        fn apply(&mut self, effect: &Effect, events: &mut Vec<PlayerEvent>) {
            self.0.borrow_mut().push(format!("{effect:?}"));
            if let Effect::Load { .. } = effect {
                events.push(PlayerEvent::Playing);
            }
        }
        fn poll(&mut self, _: &mut Vec<PlayerEvent>) {}
        fn position(&self) -> f64 {
            0.0
        }
        fn preload(&mut self, next: Option<i64>) {
            self.0.borrow_mut().push(format!("preload {next:?}"));
        }
        fn set_eq(&mut self, preset: Option<EqPreset>) {
            self.0.borrow_mut().push(format!("eq {}", preset.is_some()));
        }
        fn set_skip_silence(&mut self, on: bool) {
            self.0.borrow_mut().push(format!("skip {on}"));
        }
    }

    fn run(t: &mut Transport, b: &mut LazyEngine, mut fx: Vec<Effect>) {
        while !fx.is_empty() {
            let mut events = Vec::new();
            fx.drain(..).for_each(|e| b.apply(&e, &mut events));
            fx = events.iter().flat_map(|e| t.on_event(e)).collect();
        }
    }

    fn queue() -> Transport {
        let item = |id| QueueItem { id, duration: 100.0, artist: 1, local: false };
        Transport::new(vec![item(5), item(6), item(7)], None)
    }

    #[test]
    fn the_device_opens_at_the_first_play_with_the_settings_made_before() {
        let (told, opened) = (Rc::new(RefCell::new(Vec::new())), Rc::new(Cell::new(0)));
        let (log, count) = (told.clone(), opened.clone());
        let mut b = LazyEngine::new(move || {
            count.set(count.get() + 1);
            Ok(Box::new(Told(log.clone())))
        });
        let mut t = queue();
        b.apply(&Effect::Volume(0.5), &mut Vec::new());
        b.set_eq(Some(EqPreset::bass_boost()));
        b.set_skip_silence(false);
        b.preload(Some(5));
        assert_eq!(opened.get(), 0, "nothing holds the device before a play");
        let fx = t.play_index(0);
        run(&mut t, &mut b, fx);
        assert_eq!(t.status, Status::Playing);
        let fx = t.next();
        run(&mut t, &mut b, fx);
        assert_eq!(opened.get(), 1);
        let want = [
            "Volume(0.5)",
            "eq true",
            "skip false",
            "Load { id: 5, autoplay: true }",
            "Load { id: 6, autoplay: true }",
        ];
        assert_eq!(*told.borrow(), want);
    }

    #[test]
    fn a_missing_device_keeps_the_track_paused_and_the_next_play_tries_again() {
        let (told, there) = (Rc::new(RefCell::new(Vec::new())), Rc::new(Cell::new(false)));
        let (log, works) = (told.clone(), there.clone());
        let mut b = LazyEngine::new(move || match works.get() {
            true => Ok(Box::new(Told(log.clone()))),
            false => Err("audio: no output device".into()),
        });
        let mut t = queue();
        let fx = t.play_index(0);
        run(&mut t, &mut b, fx);
        assert_eq!((t.status, t.current_id()), (Status::Paused, Some(5)), "not playing, nothing skipped");
        assert_eq!(b.take_notice().as_deref(), Some("Audio unavailable: audio: no output device"));
        assert_eq!(b.take_notice(), None);
        let fx = t.seek_fraction(0.5);
        run(&mut t, &mut b, fx);
        b.preload(Some(6));
        // Still none: said again.
        let fx = t.toggle_play();
        run(&mut t, &mut b, fx);
        assert_eq!(t.status, Status::Paused);
        assert!(b.take_notice().is_some());
        // Plugged in.
        there.set(true);
        let fx = t.toggle_play();
        run(&mut t, &mut b, fx);
        assert_eq!(t.status, Status::Playing);
        assert_eq!(b.take_notice(), None);
        assert_eq!(told.borrow()[1..], ["Load { id: 5, autoplay: true }", "Seek(50.0)", "preload Some(6)"]);
    }
}
