//! The Equalizer page's Tuning, Speed and Crossfade: kept between launches, applied at once.

use swiftcloud_core::player::CROSSFADE_MAX;
use swiftcloud_core::tempo::{Tuning, CONCERT_A, SPEED, TUNING};

use super::*;
use crate::SoundView;

const SAVE_AFTER: std::time::Duration = std::time::Duration::from_millis(400);

/// What the page sets.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sound {
    pub tuning: Tuning,
    /// Seconds; 0: off.
    pub crossfade: f64,
}

/// The two ends of the speed slider are as far from 1 as each other.
fn speed_at(v: f64) -> f64 {
    SPEED.0 * (SPEED.1 / SPEED.0).powf(v)
}

fn speed01(speed: f64) -> f64 {
    (speed / SPEED.0).ln() / (SPEED.1 / SPEED.0).ln()
}

fn to_step(v: f64, step: f64) -> f64 {
    let n = (v / step).round();
    // 0.05 steps as 1.15, not 1.1500000000000001.
    (n * step * 1e6).round() / 1e6
}

/// Where a slider's `v` (0…1) puts a value now at `now`: on the nearest step. A key always
/// moves one, also when its own step is smaller; under the pointer that would push the value
/// back and forth.
fn stepped(now: f64, wanted: f64, step: f64, (low, high): (f64, f64), dragged: bool) -> f64 {
    let to = to_step(wanted, step);
    let to = match !dragged && (to - now).abs() < step / 2.0 && (wanted - now).abs() > 1e-4 {
        true if wanted > now => now + step,
        true => now - step,
        false => to,
    };
    to_step(to, step).clamp(low, high)
}

impl Sound {
    /// `what`: 0 the tuning, 1 the speed, 2 the crossfade; `v` the slider's 0…1.
    pub fn slide(self, what: i32, v: f64, dragged: bool) -> Sound {
        let mut s = self;
        match what {
            0 => s.tuning.a = stepped(s.tuning.a, TUNING.0 + v * (TUNING.1 - TUNING.0), 1.0, TUNING, dragged),
            1 => {
                let speed = stepped(s.tuning.speed, speed_at(v), 0.05, SPEED, dragged);
                s.tuning.speed = speed;
            }
            _ => s.crossfade = stepped(s.crossfade, v * CROSSFADE_MAX, 0.5, (0.0, CROSSFADE_MAX), dragged),
        }
        s
    }

    /// As it is kept: `speed a keep crossfade`.
    pub fn to_text(self) -> String {
        let t = self.tuning;
        format!("{} {} {} {}", t.speed, t.a, i32::from(t.keep_pitch), self.crossfade)
    }

    pub fn from_text(text: &str) -> Option<Sound> {
        let v: Vec<f64> = text.split_whitespace().map(|t| t.parse().ok()).collect::<Option<_>>()?;
        let [speed, a, keep, crossfade] = v[..] else { return None };
        let fade = if crossfade.is_finite() { crossfade.clamp(0.0, CROSSFADE_MAX) } else { 0.0 };
        Some(Sound { tuning: Tuning { speed, a, keep_pitch: keep != 0.0 }.clamped(), crossfade: fade })
    }

    /// What makes songs sound other than they are, for the player; empty when nothing does.
    pub fn short(self) -> String {
        let (t, as_is) = (self.tuning, Tuning::default());
        let hz = (t.a != as_is.a).then(|| format!("{} Hz", t.a));
        let speed = (t.speed != as_is.speed).then(|| format!("{}×", t.speed));
        hz.into_iter().chain(speed).collect::<Vec<_>>().join(" · ")
    }

    pub fn view(self) -> SoundView {
        let t = self.tuning;
        let cents = 1200.0 * (t.a / CONCERT_A).log2();
        SoundView {
            hz: s(format!("{} Hz", t.a)),
            hz01: ((t.a - TUNING.0) / (TUNING.1 - TUNING.0)) as f32,
            cents: s(match cents.round() as i32 {
                0 => "Standard pitch".to_string(),
                c if c < 0 => format!("{} cents lower", -c),
                c => format!("{c} cents higher"),
            }),
            speed: s(format!("{}×", t.speed)),
            speed01: speed01(t.speed) as f32,
            crossfade: s(match self.crossfade {
                0.0 => "Off".to_string(),
                c => format!("{c} s"),
            }),
            crossfade01: (self.crossfade / CROSSFADE_MAX) as f32,
            short: s(self.short()),
            changed: self != Sound::default(),
        }
    }
}

impl Navigator {
    pub(super) fn show_sound(&self) {
        let sound = self.0.inner.borrow().sound;
        if let Some(ui) = self.0.ui.upgrade() {
            let g = ui.global::<crate::Pages>();
            g.set_sound(sound.view());
            g.set_sound_keep_pitch(sound.tuning.keep_pitch);
        }
    }

    fn set_sound(&self, sound: Sound) {
        if std::mem::replace(&mut self.0.inner.borrow_mut().sound, sound) == sound {
            return self.show_sound();
        }
        self.save_sound_soon();
        if let Some(player) = self.player() {
            player.set_sound(sound);
        }
        self.show_sound();
    }

    /// Written once a drag rests: a write to the disk at every step would hold it up.
    fn save_sound_soon(&self) {
        if std::mem::replace(&mut self.0.inner.borrow_mut().sound_unsaved, true) {
            return;
        }
        let nav = self.clone();
        slint::Timer::single_shot(SAVE_AFTER, move || nav.save_sound());
    }

    pub(crate) fn save_sound(&self) {
        let (due, text, prefs) = {
            let inner = &mut *self.0.inner.borrow_mut();
            (std::mem::take(&mut inner.sound_unsaved), inner.sound.to_text(), inner.prefs.clone())
        };
        if let (true, Some(p)) = (due, prefs) {
            p.set_sound(&text);
        }
    }

    pub(super) fn sound_slid(&self, what: i32, v: f32, dragged: bool) {
        let sound = self.0.inner.borrow().sound;
        self.set_sound(sound.slide(what, f64::from(v), dragged));
    }

    /// A button: "hz:432", "speed:1.25", "pitch" (the switch), "reset".
    pub(super) fn sound_act(&self, what: &str) {
        let mut sound = self.0.inner.borrow().sound;
        let (what, arg) = what.split_once(':').unwrap_or((what, ""));
        match (what, arg.parse::<f64>()) {
            ("hz", Ok(a)) => sound.tuning.a = a,
            ("speed", Ok(v)) => sound.tuning.speed = v,
            ("pitch", _) => sound.tuning.keep_pitch = !sound.tuning.keep_pitch,
            ("reset", _) => sound = Sound::default(),
            _ => return,
        }
        sound.tuning = sound.tuning.clamped();
        self.set_sound(sound);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliders_land_on_steps_and_every_key_moves_one() {
        let mut s = Sound::default();
        assert_eq!(s.slide(0, 1.0, true).tuning.a, 466.0);
        assert_eq!(s.slide(1, 0.5, true).tuning.speed, 1.0);
        for what in 0..3 {
            for by in [0.02, -0.02] {
                let at = |s: Sound| [s.view().hz01, s.view().speed01, s.view().crossfade01][what as usize];
                for _ in 0..200 {
                    let before = at(s);
                    let v = f64::from(before) + by;
                    s = s.slide(what, v.clamp(0.0, 1.0), false);
                    let end = if by > 0.0 { before > 0.999 } else { before < 0.001 };
                    assert!(end || (f64::from(at(s)) - f64::from(before)) * by > 0.0, "{what} stuck at {before}");
                }
                let end = if by > 0.0 { 1.0 } else { 0.0 };
                assert!((at(s) - end).abs() < 0.001);
            }
        }
    }

    #[test]
    fn it_is_kept_as_it_was_and_nonsense_is_refused() {
        let s = Sound { tuning: Tuning { speed: 1.15, a: 432.0, keep_pitch: false }, crossfade: 3.5 };
        assert_eq!(Sound::from_text(&s.to_text()), Some(s));
        for bad in ["", "1", "a b c d", "1 440 1", "1 440 1 0 5"] {
            assert_eq!(Sound::from_text(bad), None, "{bad}");
        }
        let wild = Sound::from_text("NaN 9000 1 inf").unwrap();
        assert_eq!((wild.tuning.speed, wild.tuning.a, wild.crossfade), (1.0, 466.0, 0.0));
        let v = Sound { tuning: Tuning { a: 432.0, ..Default::default() }, crossfade: 0.0 }.view();
        assert_eq!((v.hz.as_str(), v.cents.as_str(), v.crossfade.as_str()), ("432 Hz", "32 cents lower", "Off"));
        assert_eq!(v.short, "432 Hz");
        let both = Sound { tuning: Tuning { a: 432.0, speed: 0.8, keep_pitch: true }, crossfade: 5.0 };
        assert_eq!(both.short(), "432 Hz · 0.8×");
        assert_eq!(Sound { tuning: Tuning::default(), crossfade: 5.0 }.short(), "", "a crossfade is heard as one");
        assert!(v.changed && !Sound::default().view().changed);
    }
}
