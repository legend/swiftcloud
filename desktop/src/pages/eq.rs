//! The Equalizer page's model (CoreKit EqualizerStore + EqualizerView's geometry): the
//! presets, the working copy being edited, on/off, the selected band, and the graph
//! math. The sound itself is `swiftcloud_core::eq`; `active()` is what the player gets.

use swiftcloud_core::cache::{new_preset_id, SavedEqualizer};
use swiftcloud_core::eq::{log_frequencies, response_db, BandKind, BiquadCascade, EqBand, EqPreset};

/// ±dB the graph shows (EQCurveEditor.range).
pub const RANGE_DB: f64 = 18.0;
/// The Slint path's viewbox (CurveEditor draws it stretched to its frame).
pub const VIEW_W: f64 = 1000.0;
pub const VIEW_H: f64 = 300.0;
const PREAMP_RANGE: (f64, f64) = (-15.0, 6.0);
const SAMPLE_RATE: f64 = 48_000.0;

pub struct EqState {
    pub presets: Vec<EqPreset>,
    pub selected: usize,
    /// The sound being edited (starts as a copy of the selected preset).
    pub current: EqPreset,
    pub enabled: bool,
    pub band: Option<usize>,
}

impl EqState {
    /// `preset`: a built-in by name (fixture `eq_preset`), Base otherwise.
    pub fn new(preset: Option<&str>, enabled: bool) -> Self {
        let presets = EqPreset::built_ins();
        let selected = preset
            .and_then(EqPreset::built_in_named)
            .and_then(|p| presets.iter().position(|x| x.id == p.id))
            .unwrap_or(0);
        let current = presets[selected].clone();
        EqState { presets, selected, current, enabled, band: None }
    }

    /// The state the last run left (`EqualizerStore.init`): built-ins, then the user's
    /// presets; an unknown selection falls back to Base with the edited copy kept.
    pub fn from_saved(saved: &SavedEqualizer) -> Self {
        let mut presets = EqPreset::built_ins();
        presets.extend(saved.custom.iter().cloned().map(|p| EqPreset { is_built_in: false, ..p }));
        let selected = presets.iter().position(|p| p.id == saved.selected_id).unwrap_or(0);
        EqState { presets, selected, current: saved.current.clone(), enabled: saved.enabled, band: None }
    }

    /// What to write (`EqualizerStore.persist`).
    pub fn to_saved(&self) -> SavedEqualizer {
        SavedEqualizer {
            enabled: self.enabled,
            custom: self.presets.iter().filter(|p| !p.is_built_in).cloned().collect(),
            selected_id: self.presets[self.selected].id.clone(),
            current: self.current.clone(),
        }
    }

    /// What the player applies: the working copy, or nothing while off.
    pub fn active(&self) -> Option<EqPreset> {
        self.enabled.then(|| self.current.clone())
    }

    /// On and actually changing the sound (the player bar's EQ button lights up).
    pub fn is_processing(&self) -> bool {
        self.enabled && !self.current.is_flat()
    }

    /// The player bar button's tooltip (PlayerBar.swift): the preset in use, or off.
    pub fn tip(&self) -> String {
        if self.enabled {
            format!("Equalizer: {}", self.current.name)
        } else {
            "Equalizer: off".to_string()
        }
    }

    pub fn edited(&self) -> bool {
        !self.current.sounds_like(&self.presets[self.selected])
    }

    pub fn select(&mut self, i: usize) {
        if let Some(p) = self.presets.get(i) {
            self.selected = i;
            self.current = p.clone();
            self.band = None;
        }
    }

    /// A preset picked from the chips (`EqualizerStore.select`): a sound that changes
    /// something also switches the equalizer on.
    pub fn pick(&mut self, i: usize) {
        self.select(i);
        if !self.current.is_flat() {
            self.enabled = true;
        }
    }

    pub fn revert(&mut self) {
        self.select(self.selected);
    }

    pub fn flatten(&mut self) {
        self.current.bands.clear();
        self.current.preamp_db = 0.0;
        self.band = None;
    }

    pub fn auto_preamp(&mut self) {
        self.current.preamp_db = self.current.auto_preamp_db();
    }

    pub fn can_add(&self) -> bool {
        self.current.bands.len() < BiquadCascade::MAX_BANDS
    }

    /// A bell at `frequency` (Add Band: 1 kHz +3 dB), selected.
    pub fn add_band(&mut self, frequency: f64, gain_db: f64) {
        if !self.can_add() {
            return;
        }
        self.current.bands.push(EqBand::new(BandKind::Peaking, frequency, gain_db, 1.0).clamped());
        self.band = Some(self.current.bands.len() - 1);
    }

    /// Double-click on the graph at (x, y), 0…1 of its frame.
    pub fn add_band_at(&mut self, x01: f64, y01: f64) {
        self.add_band(freq_at(x01), (gain_at(y01) * 2.0).round() / 2.0);
    }

    pub fn remove_band(&mut self) {
        if let Some(i) = self.band.take() {
            if i < self.current.bands.len() {
                self.current.bands.remove(i);
            }
        }
    }

    pub fn set_kind(&mut self, kind: usize) {
        let kind = [BandKind::Peaking, BandKind::LowShelf, BandKind::HighShelf].get(kind).copied();
        if let (Some(i), Some(kind)) = (self.band, kind) {
            if let Some(b) = self.current.bands.get_mut(i) {
                b.kind = kind;
            }
        }
    }

    /// A slider or a drag: 0 frequency, 1 gain, 2 Q (sliders, 0…1); 3 / 4 the point's
    /// x / y on the graph (0…1 of the frame).
    pub fn set_param(&mut self, band: usize, param: i32, v: f64) {
        let v = v.clamp(0.0, 1.0);
        let Some(b) = self.current.bands.get_mut(band) else { return };
        match param {
            0 => b.frequency = from_log01(v, EqBand::FREQUENCY_RANGE),
            1 => {
                let (lo, hi) = EqBand::GAIN_RANGE;
                b.gain_db = ((lo + v * (hi - lo)) * 10.0).round() / 10.0;
            }
            2 => b.q = from_log01(v, EqBand::Q_RANGE),
            3 => b.frequency = freq_at(v),
            4 => b.gain_db = (gain_at(v) * 10.0).round() / 10.0,
            _ => {}
        }
        *b = b.clamped();
    }

    /// A band's point dragged to (x, y), 0…1 of the graph's frame (EQCurveEditor's drag).
    pub fn set_point(&mut self, band: usize, x01: f64, y01: f64) {
        self.set_param(band, 3, x01);
        self.set_param(band, 4, y01);
    }

    pub fn set_preamp01(&mut self, v: f64) {
        let (lo, hi) = PREAMP_RANGE;
        self.current.preamp_db = ((lo + v.clamp(0.0, 1.0) * (hi - lo)) * 10.0).round() / 10.0;
    }

    pub fn preamp01(&self) -> f64 {
        let (lo, hi) = PREAMP_RANGE;
        (self.current.preamp_db - lo) / (hi - lo)
    }

    /// Keep the edit as a new preset (selected).
    pub fn save(&mut self, name: &str) {
        let mut p = self.current.clone();
        p.id = new_preset_id();
        p.name = name.to_string();
        p.is_built_in = false;
        self.presets.push(p.clone());
        self.selected = self.presets.len() - 1;
        self.current = p;
    }

    fn custom_index(&self, id: &str) -> Option<usize> {
        self.presets.iter().position(|p| p.id == id && !p.is_built_in)
    }

    /// The selected preset, when it is one of the user's (the "Update “name”" button).
    pub fn selected_custom(&self) -> Option<&EqPreset> {
        self.presets.get(self.selected).filter(|p| !p.is_built_in)
    }

    /// Overwrite a custom preset with the current sound and select it
    /// (`EqualizerStore.overwrite`).
    pub fn overwrite(&mut self, id: &str) {
        let Some(i) = self.custom_index(id) else { return };
        self.presets[i].preamp_db = self.current.preamp_db;
        self.presets[i].bands = self.current.bands.clone();
        self.selected = i;
        self.current = self.presets[i].clone();
    }

    /// `EqualizerStore.rename`; the working copy follows when it is the selected preset.
    pub fn rename(&mut self, id: &str, name: &str) {
        let Some(i) = self.custom_index(id) else { return };
        self.presets[i].name = name.to_string();
        if self.selected == i {
            self.current.name = name.to_string();
        }
    }

    /// `EqualizerStore.delete`: the selected one's loss selects Base.
    pub fn delete(&mut self, id: &str) {
        let Some(i) = self.custom_index(id) else { return };
        let selected_id = self.presets[self.selected].id.clone();
        self.presets.remove(i);
        match self.presets.iter().position(|p| p.id == selected_id) {
            Some(at) => self.selected = at,
            None => self.pick(0),
        }
    }

    /// "Bass Boost · applied to what's playing" (EqualizerView.statusLine).
    pub fn status(&self, audio: Audio) -> String {
        if !self.enabled {
            return "Off: everything plays untouched".into();
        }
        let name = if self.edited() {
            format!("{} (edited)", self.presets[self.selected].name)
        } else {
            self.current.name.clone()
        };
        if self.current.is_flat() {
            return format!("{name} · flat");
        }
        let tail = match audio {
            Audio::None => "applies to the next track",
            Audio::Processed => "applied to what's playing",
            Audio::File => "this file's format can't be processed",
            Audio::Stream => "this stream can't be processed",
        };
        format!("{name} · {tail}")
    }
}

/// Whether what the bar shows runs through the equalizer (Swift's `isCurrentProcessable`
/// plus the track facts `statusLine` looks at). The Rust engine decodes everything it
/// plays itself and applies the EQ to the samples, so the only audio that misses it is a
/// track that failed to open: a file in a format it cannot decode. Premium-delivery
/// tracks arrive as plain files from the engine's clearaudio module, so they are
/// equalized like everything else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Audio {
    /// Nothing is open in the engine (nothing queued, or the restored track before it
    /// is first played).
    #[default]
    None,
    /// Loading, playing or paused: the EQ is in the signal path.
    Processed,
    /// A local file the engine could not open.
    File,
    /// A stream the engine could not open.
    Stream,
}

impl Audio {
    /// `open`: the engine was given the current track; `failed`: opening it failed;
    /// `local`: it is a local file.
    pub fn of(open: bool, failed: bool, local: bool) -> Self {
        match (open, failed, local) {
            (false, _, _) => Audio::None,
            (true, false, _) => Audio::Processed,
            (true, true, true) => Audio::File,
            (true, true, false) => Audio::Stream,
        }
    }
}

// ---------------------------------------------------------------- geometry

fn log_range() -> (f64, f64) {
    (EqBand::FREQUENCY_RANGE.0.log10(), EqBand::FREQUENCY_RANGE.1.log10())
}

/// Frequency → 0…1 across the graph.
pub fn x01(f: f64) -> f64 {
    let (lo, hi) = log_range();
    (f.log10() - lo) / (hi - lo)
}

/// dB → 0…1 down the graph (14 pt kept clear at the edges).
pub fn y01(db: f64) -> f64 {
    let h = VIEW_H;
    (h / 2.0 - db / RANGE_DB * (h / 2.0 - 14.0)) / h
}

pub fn freq_at(x01: f64) -> f64 {
    let (lo, hi) = log_range();
    // The ends are exact (10^log10(20) is 20.000000000000004).
    let (min, max) = EqBand::FREQUENCY_RANGE;
    match x01 {
        x if x <= 0.0 => min,
        x if x >= 1.0 => max,
        x => 10f64.powf(lo + x * (hi - lo)).clamp(min, max),
    }
}

pub fn gain_at(y01: f64) -> f64 {
    let h = VIEW_H;
    let v = (h / 2.0 - y01 * h) / (h / 2.0 - 14.0) * RANGE_DB;
    v.clamp(EqBand::GAIN_RANGE.0, EqBand::GAIN_RANGE.1)
}

pub fn to_log01(v: f64, (lo, hi): (f64, f64)) -> f64 {
    (v / lo).ln() / (hi / lo).ln()
}

fn from_log01(t: f64, (lo, hi): (f64, f64)) -> f64 {
    lo * (hi / lo).powf(t)
}

/// The bands' response (preamp left out, so the points sit on it) as path commands in
/// the VIEW_W x VIEW_H viewbox; `fill` closes it down to the 0 dB line.
pub fn curve_path(preset: &EqPreset, fill: bool) -> String {
    let mut shape = preset.clone();
    shape.preamp_db = 0.0;
    let n = 334;
    let mut out = String::new();
    for (i, f) in log_frequencies(n, EqBand::FREQUENCY_RANGE).into_iter().enumerate() {
        let db = response_db(&shape, f, SAMPLE_RATE).clamp(-RANGE_DB, RANGE_DB);
        let (x, y) = (x01(f) * VIEW_W, y01(db) * VIEW_H);
        out.push_str(&format!("{}{x:.1} {y:.1} ", if i == 0 { "M " } else { "L " }));
    }
    if fill {
        let y0 = y01(0.0) * VIEW_H;
        out.push_str(&format!("L {VIEW_W:.1} {y0:.1} L 0 {y0:.1} Z"));
    }
    out.trim_end().to_string()
}

/// 65 Hz / 1.2 kHz / 12 kHz (EqualizerView.hz).
pub fn hz(f: f64) -> String {
    if f >= 10_000.0 {
        format!("{:.0} kHz", f / 1000.0)
    } else if f >= 1000.0 {
        format!("{:.1} kHz", f / 1000.0)
    } else {
        format!("{f:.0} Hz")
    }
}

pub fn db(v: f64) -> String {
    format!("{v:+.1} dB")
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_bar_button_tip_names_the_preset_or_says_off() {
        let mut e = EqState::new(None, true);
        assert_eq!(e.tip(), format!("Equalizer: {}", e.current.name));
        e.enabled = false;
        assert_eq!(e.tip(), "Equalizer: off");
    }

    #[test]
    fn custom_presets_can_be_updated_renamed_and_deleted() {
        let mut e = EqState::new(None, true);
        let built_ins = e.presets.len();
        e.add_band(1000.0, 3.0);
        e.save("Mine");
        e.save("Other");
        let (mine, other) = (e.presets[built_ins].id.clone(), e.presets[built_ins + 1].id.clone());
        // Update with the current sound: the sound being edited goes into the preset.
        e.select(built_ins);
        e.add_band(200.0, -4.0);
        assert!(e.edited());
        e.overwrite(&mine);
        assert!(!e.edited());
        assert_eq!((e.presets[built_ins].bands.len(), e.selected), (2, built_ins));
        // Rename: the preset and, when selected, the working copy.
        e.rename(&mine, "Warm");
        assert_eq!((e.presets[built_ins].name.as_str(), e.current.name.as_str()), ("Warm", "Warm"));
        e.rename(&other, "Bright");
        assert_eq!(e.current.name, "Warm", "another preset's rename leaves the sound alone");
        // Built-ins are never touched.
        let base = e.presets[0].id.clone();
        e.rename(&base, "Nope");
        e.delete(&base);
        assert_eq!((e.presets.len(), e.presets[0].name.as_str()), (built_ins + 2, "Base"));
        // Deleting another one keeps the selection; deleting the selected one selects Base.
        e.delete(&other);
        assert_eq!((e.presets[e.selected].id.as_str(), e.presets.len()), (mine.as_str(), built_ins + 1));
        e.delete(&mine);
        assert_eq!((e.selected, e.presets.len()), (0, built_ins));
        assert!(e.current.bands.is_empty());
    }

    #[test]
    fn the_saved_state_keeps_renamed_and_updated_presets() {
        let mut e = EqState::new(None, true);
        e.add_band(1000.0, 3.0);
        e.save("Mine");
        let id = e.presets[e.selected].id.clone();
        e.add_band(80.0, 5.0);
        e.overwrite(&id);
        e.rename(&id, "Mine 2");
        let back = EqState::from_saved(&e.to_saved());
        assert_eq!(back.presets[back.selected].name, "Mine 2");
        assert_eq!(back.presets[back.selected].bands.len(), 2);
    }

    use super::*;

    #[test]
    fn bass_boost_is_one_bell_without_preamp() {
        let mut eq = EqState::new(Some("bass-boost"), true);
        let p = eq.active().expect("on");
        assert_eq!(p.name, "Bass Boost");
        assert_eq!(p.preamp_db, 0.0);
        assert_eq!(p.bands, vec![EqBand::new(BandKind::Peaking, 65.0, 9.0, 0.9)]);
        assert!(eq.is_processing() && !eq.edited());
        assert_eq!(eq.status(Audio::Processed), "Bass Boost · applied to what's playing");
        // Off: the player gets nothing.
        eq.enabled = false;
        assert!(eq.active().is_none());
        assert_eq!(eq.status(Audio::Processed), "Off: everything plays untouched");
    }

    #[test]
    fn the_status_says_what_the_audio_can_take() {
        let mut eq = EqState::new(Some("bass-boost"), true);
        for (audio, tail) in [
            (Audio::None, "applies to the next track"),
            (Audio::Processed, "applied to what's playing"),
            (Audio::File, "this file's format can't be processed"),
            (Audio::Stream, "this stream can't be processed"),
        ] {
            assert_eq!(eq.status(audio), format!("Bass Boost · {tail}"));
        }
        // Edited sounds say so; a flat one has nothing to apply, whatever plays; off wins.
        eq.set_param(0, 1, 1.0);
        assert_eq!(eq.status(Audio::Stream), "Bass Boost (edited) · this stream can't be processed");
        eq.flatten();
        assert_eq!(eq.status(Audio::File), "Bass Boost (edited) · flat");
        eq.enabled = false;
        assert_eq!(eq.status(Audio::File), "Off: everything plays untouched");
    }

    #[test]
    fn audio_is_processed_unless_the_engine_could_not_open_it() {
        assert_eq!(Audio::of(false, false, false), Audio::None, "nothing open");
        assert_eq!(Audio::of(false, true, true), Audio::None, "a failure with nothing open says nothing");
        assert_eq!(Audio::of(true, false, false), Audio::Processed);
        assert_eq!(Audio::of(true, false, true), Audio::Processed, "files decode like streams");
        assert_eq!(Audio::of(true, true, true), Audio::File);
        assert_eq!(Audio::of(true, true, false), Audio::Stream);
    }

    #[test]
    fn picking_a_sound_switches_the_equalizer_on() {
        let mut eq = EqState::new(None, false);
        eq.pick(0); // Base is flat: stays off
        assert!(!eq.enabled);
        eq.pick(3);
        assert!(eq.enabled && eq.current.name == "Ambient");
        eq.enabled = false;
        eq.revert(); // reverting an edit doesn't
        assert!(!eq.enabled);
    }

    #[test]
    fn edits_mark_the_preset_and_revert() {
        let mut eq = EqState::new(Some("bass"), true);
        eq.set_param(0, 1, 0.5); // gain slider to the middle: 0 dB
        assert_eq!(eq.current.bands[0].gain_db, 0.0);
        assert!(eq.edited());
        assert_eq!(eq.status(Audio::None), "Bass Boost (edited) · flat");
        eq.revert();
        assert!(!eq.edited());
        // A drag on the graph: x → frequency (log), y → gain.
        eq.set_param(0, 3, x01(1000.0));
        eq.set_param(0, 4, y01(6.0));
        assert!((eq.current.bands[0].frequency - 1000.0).abs() < 0.5);
        assert_eq!(eq.current.bands[0].gain_db, 6.0);
        eq.add_band_at(x01(100.0), y01(-3.2));
        assert_eq!((eq.band, eq.current.bands[1].gain_db), (Some(1), -3.0));
        eq.remove_band();
        assert_eq!(eq.current.bands.len(), 1);
        eq.flatten();
        assert!(eq.current.is_flat() && !eq.is_processing());
        eq.save("Mine");
        assert_eq!((eq.presets.last().unwrap().name.as_str(), eq.selected), ("Mine", 4));
        assert!(!eq.edited());
    }

    #[test]
    fn the_equalizer_comes_back_as_it_was_left() {
        let mut eq = EqState::new(Some("warm"), true);
        eq.set_preamp01(0.9);
        eq.save("Mine");
        eq.add_band_at(x01(250.0), y01(-2.0));
        eq.enabled = false;
        let saved = eq.to_saved();
        assert_eq!(saved.custom.len(), 1);
        assert_eq!((saved.selected_id.as_str(), saved.custom[0].name.as_str()), (saved.custom[0].id.as_str(), "Mine"));
        let back = EqState::from_saved(&saved);
        assert_eq!((back.enabled, back.selected, back.presets.len()), (false, 4, 5));
        assert_eq!(back.current, eq.current);
        assert!(back.edited(), "the extra band is still an edit of Mine");
        assert!(back.active().is_none());
        // A selection that no longer exists shows Base, edits kept.
        let lost = SavedEqualizer { selected_id: "gone".into(), ..saved };
        assert_eq!(EqState::from_saved(&lost).selected, 0);
    }

    #[test]
    fn geometry_round_trips() {
        for f in [20.0, 65.0, 1000.0, 20_000.0] {
            assert!((freq_at(x01(f)) - f).abs() < 1e-6 * f);
        }
        assert!((gain_at(y01(9.0)) - 9.0).abs() < 1e-9);
        assert_eq!(y01(0.0), 0.5);
        assert!((to_log01(from_log01(0.3, EqBand::Q_RANGE), EqBand::Q_RANGE) - 0.3).abs() < 1e-9);
        assert_eq!((hz(65.0), hz(1234.0), hz(12_000.0)), ("65 Hz".into(), "1.2 kHz".into(), "12 kHz".into()));
        let p = curve_path(&EqPreset::bass_boost(), true);
        assert!(p.starts_with("M 0.0 ") && p.ends_with('Z'));
    }
}
