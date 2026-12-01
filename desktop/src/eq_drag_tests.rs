//! Dragging on the Equalizer page: the preamp slider, the selected band's sliders, the
//! per-band gain faders and the points on the response curve.
//!
//! A headless window with the real page and the real `Navigator` behind it (so a drag
//! goes pointer -> Slint -> `Pages.eq-*` callback -> `EqState` -> `Pages.eq` -> back into
//! the bindings, exactly as in the app) and a recording backend where the engine would
//! be. Pointer events are dispatched to the window; nothing touches the real pointer.
//! Controls are found by their accessible labels (the sliders and the curve points have
//! them), so the tests don't hard-code a layout.

use i_slint_backend_testing::ElementHandle;
use std::cell::RefCell;
use std::ops::ControlFlow;
use std::rc::Rc;

use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::items::{AccessibleRole, ItemRc};
use i_slint_core::window::WindowInner;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, SharedString};
use swiftcloud_core::eq::EqPreset;
use swiftcloud_core::PlayerEvent;

use crate::controller::{Backend, Controller, View};
use crate::nav::Section;
use crate::pages::eq::EqState;
use crate::pages::Navigator;
use crate::playback::{Effect, Transport};
use crate::{AppWindow, Pages, State};

/// What the engine was told, in order (`None`: the equalizer switched off).
type Heard = Rc<RefCell<Vec<Option<EqPreset>>>>;

struct Engine(Heard);

impl Backend for Engine {
    fn apply(&mut self, _: &Effect, _: &mut Vec<PlayerEvent>) {}
    fn poll(&mut self, _: &mut Vec<PlayerEvent>) {}
    fn position(&self) -> f64 {
        0.0
    }
    fn set_eq(&mut self, preset: Option<EqPreset>) {
        self.0.borrow_mut().push(preset);
    }
    fn set_skip_silence(&mut self, _: bool) {}
}

struct NoView;

impl View for NoView {
    fn track_changed(&self, _: &AppWindow, _: Option<usize>) {}
    fn row_state(&self, _: Option<usize>, _: bool) {}
}

struct Rig {
    ui: AppWindow,
    heard: Heard,
    _nav: Navigator,
}

/// The Equalizer page on the "Warm" preset, in a 1200 x 1400 window (tall enough that
/// the whole page is in view).
fn rig() -> Rig {
    use crate::model::{EmbeddedSample, LibrarySource};
    i_slint_backend_testing::init_no_event_loop();
    // Deterministic metrics: the app's SF Pro isn't installed here, and shaping every
    // changed string through the system fonts costs more than a drag step is allowed to.
    i_slint_backend_testing::configure_test_fonts();
    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1200.0, 1400.0));
    let lib = EmbeddedSample.load().unwrap();
    let n = lib.tracks.len();
    let state = Rc::new(RefCell::new(State {
        picked: vec![false; n],
        selected: Default::default(),
        liked: Default::default(),
        reposted: Default::default(),
        current: None,
        playing: false,
        audio: Default::default(),
        queue: Vec::new(),
        np_liked: false,
        wave: Vec::new(),
        lib,
        view: Vec::new(),
        sort: 0,
        filter: String::new(),
        likes: Default::default(),
    }));
    state.borrow_mut().rebuild_view();
    let nav = Navigator::new(&ui, state, Rc::new(|_| {}), None, true);
    nav.restore(None, Some(&EqState::new(Some("warm"), true).to_saved()));
    let heard = Heard::default();
    let controller =
        Controller::new(Transport::new(Vec::new(), None), Box::new(Engine(heard.clone())), Box::new(NoView), &ui);
    nav.attach(controller, |_| {});
    nav.install();
    nav.start_on(Section::Equalizer);
    nav.show();
    ui.show().unwrap();
    heard.borrow_mut().clear();
    wait(100);
    Rig { ui, heard, _nav: nav }
}

fn wait(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(ms));
}

#[derive(Clone, Copy, Debug)]
struct Frame {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Frame {
    fn centre(self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

/// The frames (window coordinates) of the visible items with this accessible label.
fn frames(ui: &AppWindow, role: AccessibleRole, label: &str) -> Vec<Frame> {
    let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
    let mut found = Vec::new();
    root.visit_descendants::<()>(|item| {
        if !item.is_visible() {
            return ControlFlow::Continue(());
        }
        let name: Option<SharedString> = item.accessible_string_property(AccessibleStringProperty::Label);
        if item.accessible_role() == role && name.is_some_and(|n| n == label) {
            let g = item.geometry();
            let o = item.map_to_window(g.origin);
            found.push(Frame { x: o.x, y: o.y, w: g.size.width, h: g.size.height });
        }
        ControlFlow::Continue(())
    });
    found
}

fn slider(ui: &AppWindow, label: &str) -> Frame {
    let all = frames(ui, AccessibleRole::Slider, label);
    assert_eq!(all.len(), 1, "exactly one control named {label:?}, found {}", all.len());
    all[0]
}

fn pos(x: f32, y: f32) -> LogicalPosition {
    LogicalPosition::new(x, y)
}

fn press(ui: &AppWindow, x: f32, y: f32) {
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: pos(x, y) });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position: pos(x, y), button: PointerEventButton::Left });
}

fn drag_to(ui: &AppWindow, x: f32, y: f32) {
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: pos(x, y) });
}

fn release(ui: &AppWindow, x: f32, y: f32) {
    ui.window().dispatch_event(WindowEvent::PointerReleased { position: pos(x, y), button: PointerEventButton::Left });
}

fn eq(ui: &AppWindow) -> crate::EqView {
    ui.global::<Pages>().get_eq()
}

/// Where the knob of the slider sits, 0...1 of its travel (the knob is 18 px wide).
const KNOB: f32 = 18.0;

fn x_for(f: Frame, v: f32) -> f32 {
    f.x + KNOB / 2.0 + v * (f.w - KNOB)
}

#[test]
fn the_preamp_slider_follows_the_pointer_step_by_step_and_commits_on_release() {
    let rig = rig();
    let ui = &rig.ui;
    let slider = slider(ui, "Preamp");
    let (_, y) = slider.centre();
    let before = eq(ui).preamp01;

    press(ui, x_for(slider, 0.5), y);
    let mut last = f32::NAN;
    let mut seen = Vec::new();
    for step in 0..=20 {
        let v = 0.5 + step as f32 * 0.02;
        drag_to(ui, x_for(slider, v), y);
        let now = eq(ui).preamp01;
        assert!((now - v).abs() < 0.02, "step {step}: the pointer is at {v:.2}, the slider shows {now:.3}");
        assert_ne!(now, last, "step {step}: the value did not move");
        last = now;
        seen.push(now);
    }
    assert!(seen.windows(2).all(|w| w[1] > w[0]), "monotonic: {seen:?}");
    release(ui, x_for(slider, 0.9), y);
    assert!((eq(ui).preamp01 - 0.9).abs() < 0.02, "released at 0.9: {}", eq(ui).preamp01);
    assert_ne!(eq(ui).preamp01, before);

    // The engine heard the sound change while dragging, and the last word is the final value.
    let heard = rig.heard.borrow();
    assert!(heard.len() >= 20, "the audio follows every step ({} updates)", heard.len());
    let last = heard.last().unwrap().as_ref().expect("on");
    assert!((last.preamp_db - (-15.0 + 0.9 * 21.0)).abs() < 0.6, "{}", last.preamp_db);
}

/// Every labelled control of this role: (label, frame).
fn labelled(ui: &AppWindow, role: AccessibleRole) -> Vec<(String, Frame)> {
    let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
    let mut found = Vec::new();
    root.visit_descendants::<()>(|item| {
        if item.is_visible() && item.accessible_role() == role {
            if let Some(name) = item.accessible_string_property(AccessibleStringProperty::Label) {
                let g = item.geometry();
                let o = item.map_to_window(g.origin);
                found.push((name.to_string(), Frame { x: o.x, y: o.y, w: g.size.width, h: g.size.height }));
            }
        }
        ControlFlow::Continue(())
    });
    found
}

fn editor(ui: &AppWindow) -> Frame {
    let all = frames(ui, AccessibleRole::Groupbox, "Equalizer curve");
    assert_eq!(all.len(), 1);
    all[0]
}

/// The window position of band `i`'s point, from its own 0...1 position on the graph.
fn point_of(ui: &AppWindow, i: usize) -> (f32, f32) {
    let e = editor(ui);
    let b = band(ui, i);
    (e.x + b.x01 * e.w, e.y + b.y01 * e.h)
}

fn band(ui: &AppWindow, i: usize) -> crate::EqBandItem {
    use slint::Model;
    eq(ui).bands.row_data(i).unwrap()
}

fn sound(rig: &Rig) -> EqPreset {
    rig.heard.borrow().last().cloned().expect("the engine was told").expect("on")
}

#[test]
fn a_point_on_the_curve_follows_the_pointer_from_the_press_to_the_release() {
    use slint::Model;
    let rig = rig();
    let ui = &rig.ui;
    let e = editor(ui);
    let (px, py) = point_of(ui, 0);
    assert!(eq(ui).bands.row_count() >= 2, "Warm has bands");

    press(ui, px, py);
    assert_eq!(eq(ui).selected, 0, "the press selects the point");
    // Wander along a path inside the graph: the point is under the pointer at every step.
    let path = [(0.30, 0.30), (0.35, 0.40), (0.42, 0.50), (0.50, 0.62), (0.58, 0.55), (0.66, 0.45), (0.70, 0.35)];
    for (i, (fx, fy)) in path.iter().enumerate() {
        drag_to(ui, e.x + fx * e.w, e.y + fy * e.h);
        let b = band(ui, 0);
        assert!((b.x01 - fx).abs() < 0.01, "step {i}: x {} vs pointer {fx}", b.x01);
        assert!((b.y01 - fy).abs() < 0.03, "step {i}: y {} vs pointer {fy}", b.y01);
    }
    release(ui, e.x + 0.7 * e.w, e.y + 0.35 * e.h);
    // Released: the band stays where it was dropped and the engine has it.
    assert!((band(ui, 0).x01 - 0.7).abs() < 0.01);
    let heard = sound(&rig);
    let f = crate::pages::eq::freq_at(0.7);
    assert!((heard.bands[0].frequency - f).abs() < 0.01 * f, "{} vs {f}", heard.bands[0].frequency);
    assert!(rig.heard.borrow().len() >= path.len(), "the audio follows the drag");

    // A second drag grabs the point again (it still exists after the first).
    let (px, py) = point_of(ui, 0);
    press(ui, px, py);
    drag_to(ui, px - 100.0, py);
    assert!(band(ui, 0).x01 < 0.7, "a second drag works");
    release(ui, px - 100.0, py);
}

#[test]
fn dragging_a_point_past_the_edges_clamps_and_keeps_it_in_reach() {
    let rig = rig();
    let ui = &rig.ui;
    let e = editor(ui);
    let (px, py) = point_of(ui, 0);
    press(ui, px, py);
    drag_to(ui, e.x - 400.0, e.y - 300.0);
    assert_eq!(band(ui, 0).x01, 0.0, "left of the graph: 20 Hz");
    assert_eq!(sound(&rig).bands[0].frequency, 20.0);
    assert_eq!(sound(&rig).bands[0].gain_db, 15.0, "above the graph: +15 dB");
    drag_to(ui, e.x + e.w + 400.0, e.y + e.h + 300.0);
    assert_eq!(band(ui, 0).x01, 1.0);
    assert_eq!(sound(&rig).bands[0].frequency, 20_000.0);
    assert_eq!(sound(&rig).bands[0].gain_db, -15.0);
    // Back inside: still following.
    drag_to(ui, e.x + 0.5 * e.w, e.y + 0.5 * e.h);
    assert!((band(ui, 0).x01 - 0.5).abs() < 0.01);
    release(ui, e.x + 0.5 * e.w, e.y + 0.5 * e.h);
}

#[test]
fn the_faders_of_every_band_move_with_the_pointer() {
    use slint::Model;
    let rig = rig();
    let ui = &rig.ui;
    for i in 0..eq(ui).bands.row_count() {
        let b = band(ui, i);
        let name = format!("{} {}", b.kind, b.frequency);
        let all: Vec<_> = labelled(ui, AccessibleRole::Slider).into_iter().filter(|(n, _)| *n == name).collect();
        assert!(!all.is_empty(), "a fader named {name:?}");
        let (_, f) = *all.last().unwrap();
        let y = f.centre().1;
        press(ui, x_for(f, b.g01), y);
        for step in 1..=10 {
            let v = (b.g01 + step as f32 * 0.04).min(1.0);
            drag_to(ui, x_for(f, v), y);
            let now = band(ui, i).g01;
            assert!((now - v).abs() < 0.02, "{name} step {step}: pointer {v:.2}, band {now:.3}");
        }
        release(ui, x_for(f, 0.9), y);
    }
}

#[test]
fn the_inspector_sliders_move_the_selected_band() {
    let rig = rig();
    let ui = &rig.ui;
    // Select band 0 with a click on its point.
    let (px, py) = point_of(ui, 0);
    press(ui, px, py);
    release(ui, px, py);
    assert_eq!(eq(ui).selected, 0);
    let b0 = band(ui, 0);
    for (title, read) in [
        ("Frequency", (|b: &crate::EqBandItem| b.f01) as fn(&crate::EqBandItem) -> f32),
        ("Gain", |b| b.g01),
        ("Width (Q)", |b| b.q01),
    ] {
        let f = slider(ui, title);
        let y = f.centre().1;
        let start = read(&band(ui, 0));
        press(ui, x_for(f, start), y);
        for step in 1..=8 {
            let v = (0.2 + step as f32 * 0.07).min(1.0);
            drag_to(ui, x_for(f, v), y);
            let now = read(&band(ui, 0));
            assert!((now - v).abs() < 0.02, "{title} step {step}: pointer {v:.2}, value {now:.3}");
        }
        release(ui, x_for(f, 0.76), y);
    }
    assert_ne!(band(ui, 0).frequency, b0.frequency);
}

#[test]
fn a_slider_keeps_its_drag_when_the_pointer_leaves_it_sideways_or_vertically() {
    let rig = rig();
    let ui = &rig.ui;
    let f = slider(ui, "Preamp");
    let y = f.centre().1;
    press(ui, x_for(f, 0.3), y);
    drag_to(ui, x_for(f, 0.5), y + 150.0);
    assert!((eq(ui).preamp01 - 0.5).abs() < 0.02, "far below the slider: {}", eq(ui).preamp01);
    drag_to(ui, f.x - 500.0, y - 150.0);
    assert_eq!(eq(ui).preamp01, 0.0, "left of the slider: the minimum");
    drag_to(ui, f.x + f.w + 500.0, y);
    assert_eq!(eq(ui).preamp01, 1.0, "right of it: the maximum");
    assert_eq!(sound(&rig).preamp_db, 6.0);
    release(ui, f.x + f.w + 500.0, y);
    // A click without a drag sets the value where it lands.
    press(ui, x_for(f, 0.25), y);
    release(ui, x_for(f, 0.25), y);
    assert!((eq(ui).preamp01 - 0.25).abs() < 0.02);
}

/// The first visible item with this role and label.
fn item(ui: &AppWindow, role: AccessibleRole, label: &str) -> ItemRc {
    let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
    let mut found = None;
    root.visit_descendants::<()>(|it| {
        if it.is_visible()
            && it.accessible_role() == role
            && it.accessible_string_property(AccessibleStringProperty::Label).is_some_and(|n| n == label)
        {
            found = Some(it.clone());
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    });
    found.unwrap_or_else(|| panic!("no {role:?} named {label:?}"))
}

fn key(ui: &AppWindow, key: slint::platform::Key) {
    let text: SharedString = key.into();
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text });
}

#[test]
fn picking_a_point_changes_what_is_shown_but_not_what_the_engine_plays() {
    let rig = rig();
    let ui = &rig.ui;
    ui.global::<Pages>().invoke_eq_select(1);
    assert_eq!(eq(ui).selected, 1);
    ui.global::<Pages>().invoke_eq_select(-1);
    assert_eq!(eq(ui).selected, -1);
    assert!(rig.heard.borrow().is_empty(), "no sound change, no engine call");
    ui.global::<Pages>().invoke_eq_point(0, 0.5, 0.5);
    assert_eq!(rig.heard.borrow().len(), 1);
}

#[test]
fn a_drag_edits_the_rows_in_place_instead_of_replacing_the_page_models() {
    use slint::Model;
    let rig = rig();
    let ui = &rig.ui;
    let before = eq(ui);
    ui.global::<Pages>().invoke_eq_point(0, 0.5, 0.5);
    ui.global::<Pages>().invoke_eq_preamp(0.3);
    let after = eq(ui);
    assert!(before.bands == after.bands, "the bands model is the same one, edited");
    assert!(before.presets == after.presets && before.hz_lines == after.hz_lines && before.kinds == after.kinds);
    assert!((after.bands.row_data(0).unwrap().x01 - 0.5).abs() < 0.01);
    // A band added or removed changes the row count: that one is a new model.
    ui.global::<Pages>().invoke_action("eq-add".into());
    assert_eq!(eq(ui).bands.row_count(), before.bands.row_count() + 1);
}

#[test]
fn a_drag_costs_little_per_step() {
    let rig = rig();
    let ui = &rig.ui;
    // A step is one change wave, nothing more. Writing the equalizer back to the UI
    // re-evaluates the page's bindings, and the wave flushes (with the item tree walk)
    // during the next dispatch: a drag step always pays the previous step's wave, so
    // the floor is the wave itself, measured here on this machine (a slow single core
    // or a debug build puts it in the tens of ms; it is not a step's fault). The budget
    // is the floor twice, plus the empty dispatch's own cost, and never less than half
    // a frame: a step that does the wave's work twice over is a regression either way.
    let g = ui.global::<Pages>();
    let f = slider(ui, "Preamp");
    let y = f.centre().1;
    press(ui, x_for(f, 0.0), y);
    let mut waves = Vec::new();
    for i in 0..30 {
        g.invoke_eq_preamp(if i % 2 == 0 { 0.1 } else { 0.9 });
        let t = std::time::Instant::now();
        drag_to(ui, x_for(f, 0.5), y);
        waves.push(t.elapsed());
    }
    waves.sort_unstable();
    let wave = waves[waves.len() / 2];
    let idle = {
        let t = std::time::Instant::now();
        for _ in 0..200 {
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(16));
            slint::platform::update_timers_and_animations();
        }
        t.elapsed() / 200
    };
    let t = std::time::Instant::now();
    let steps = 200;
    for i in 1..=steps {
        drag_to(ui, x_for(f, i as f32 / steps as f32), y);
    }
    let per_step = t.elapsed() / steps;
    release(ui, x_for(f, 1.0), y);
    eprintln!("preamp drag: {per_step:?} per step; the wave alone {wave:?}; the idle loop {idle:?}");
    let budget = wave * 2 + idle * 2 + std::time::Duration::from_millis(8);
    assert!(per_step < budget, "{per_step:?} per step is more than the wave's own {budget:?}");
}

#[test]
fn assistive_technology_and_the_keyboard_can_step_a_slider() {
    use i_slint_core::accessibility::AccessibilityAction;
    let rig = rig();
    let ui = &rig.ui;
    let before = eq(ui).preamp01;
    item(ui, AccessibleRole::Slider, "Preamp").accessible_action(&AccessibilityAction::Increment);
    let up = eq(ui).preamp01;
    assert!((up - before - 0.02).abs() < 0.005, "{before} -> {up}");
    item(ui, AccessibleRole::Slider, "Preamp").accessible_action(&AccessibilityAction::Decrement);
    assert!((eq(ui).preamp01 - before).abs() < 0.005);
    assert_eq!(sound(&rig).preamp_db, EqState::new(Some("warm"), true).current.preamp_db, "the engine heard it");

    // Tab brings the focus to a slider, whose arrows then step it.
    ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    let mut stepped = false;
    for _ in 0..60 {
        key(ui, slint::platform::Key::Tab);
        let (p, g) = (eq(ui).preamp01, band_g01s(ui));
        key(ui, slint::platform::Key::RightArrow);
        if eq(ui).preamp01 > p || band_g01s(ui) != g {
            stepped = true;
            break;
        }
    }
    assert!(stepped, "some slider takes the focus from Tab and steps with the arrow key");
}

fn band_g01s(ui: &AppWindow) -> Vec<f32> {
    use slint::Model;
    eq(ui).bands.iter().map(|b| b.g01).collect()
}

#[test]
fn the_volume_slider_follows_the_pointer_and_the_player_after_a_drag() {
    let rig = rig();
    let ui = &rig.ui;
    let heard = Rc::new(RefCell::new(Vec::<f32>::new()));
    // The controller's part: the volume the bar shows is the one the player took.
    ui.on_player_volume({
        let heard = heard.clone();
        let weak = ui.as_weak();
        move |v| {
            heard.borrow_mut().push(v);
            let ui = weak.upgrade().unwrap();
            let mut now = ui.get_now();
            now.volume = v;
            ui.set_now(now);
        }
    });
    let value = |ui: &AppWindow| -> String {
        item(ui, AccessibleRole::Slider, "Volume")
            .accessible_string_property(AccessibleStringProperty::Value)
            .unwrap()
            .to_string()
    };
    let bar = frames(ui, AccessibleRole::Slider, "Volume");
    assert_eq!(bar.len(), 1, "the player bar's volume slider");
    let f = bar[0];
    let y = f.centre().1;
    // A click sets the volume where it lands (NSSlider / SwiftUI Slider).
    let at = |v: f32| f.x + 8.0 + v * (f.w - 16.0); // the knob is 16 pt wide
    press(ui, at(0.25), y);
    release(ui, at(0.25), y);
    assert_eq!(value(ui), "25 %");
    press(ui, at(0.5), y);
    drag_to(ui, at(0.75), y);
    assert_eq!(value(ui), "75 %", "the knob is under the pointer");
    drag_to(ui, f.x + 5000.0, y + 90.0);
    assert_eq!(value(ui), "100 %", "clamped at the ends");
    drag_to(ui, f.x - 500.0, y);
    release(ui, f.x - 500.0, y);
    assert_eq!(value(ui), "0 %");
    assert_eq!(heard.borrow().last(), Some(&0.0));
    // After a drag the slider still shows what the player says (mute, volume keys).
    let mut now = ui.get_now();
    now.volume = 0.8;
    ui.set_now(now);
    assert_eq!(value(ui), "80 %", "the parent's value reaches the slider after it has been dragged");
}

#[test]
fn tuning_speed_and_crossfade_are_set_on_the_page_and_reset() {
    let r = rig();
    let g = r.ui.global::<crate::Pages>();
    let press = |label: &str| {
        let el = ElementHandle::find_by_accessible_label(&r.ui, label).next().unwrap_or_else(|| panic!("no {label}"));
        el.invoke_accessible_default_action();
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(200));
    };
    assert_eq!((g.get_sound().hz.as_str(), g.get_sound().changed), ("440 Hz", false));
    assert!(ElementHandle::find_by_accessible_label(&r.ui, "Reset").next().is_none());
    press("432 Hz");
    press("1.25×");
    g.invoke_sound_slid(2, 0.5, true);
    g.invoke_sound_act("pitch".into());
    let s = g.get_sound();
    assert_eq!((s.hz.as_str(), s.cents.as_str()), ("432 Hz", "32 cents lower"));
    // The player says why songs sound like this.
    assert!(ElementHandle::find_by_accessible_label(&r.ui, "432 Hz · 1.25×").next().is_some());
    assert_eq!((s.speed.as_str(), s.crossfade.as_str(), g.get_sound_keep_pitch()), ("1.25×", "6 s", false));
    for bad in ["hz:x", "speed:", "nonsense"] {
        g.invoke_sound_act(bad.into());
    }
    assert_eq!(g.get_sound().hz, "432 Hz");
    press("Reset");
    assert!(!g.get_sound().changed && g.get_sound_keep_pitch());
    assert_eq!(ElementHandle::find_by_element_type_name(&r.ui, "SoundChip").count(), 0);
}

#[test]
fn the_saved_sound_is_there_at_the_next_launch() {
    let r = rig();
    let store = std::sync::Arc::new(swiftcloud_core::cache::CacheStore::open_in_memory().unwrap());
    let prefs = || crate::prefs::Prefs::new(Some(store.clone()), false);
    // As the last run saved it; this one attaches its player only now.
    prefs().set_sound("1 432 1 3");
    let engine = Box::new(Engine(Heard::default()));
    let controller = Controller::new(Transport::new(Vec::new(), None), engine, Box::new(NoView), &r.ui);
    r._nav.attach_prefs(prefs());
    r._nav.attach(controller, |_| {});
    r._nav.install();
    let g = r.ui.global::<crate::Pages>();
    assert_eq!((g.get_sound().hz.as_str(), g.get_sound().crossfade.as_str()), ("432 Hz", "3 s"));
    g.invoke_sound_act("speed:1.5".into());
    wait(1000);
    assert_eq!(prefs().sound().as_deref(), Some("1.5 432 1 3"));
}

/// Drags slider `label` from its left end to its right in `n` small moves; what it was at each.
fn slow_drag(r: &Rig, label: &str, n: usize, read: impl Fn() -> f32) -> Vec<f32> {
    let el = ElementHandle::find_by_accessible_label(&r.ui, label)
        .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Slider))
        .unwrap_or_else(|| panic!("no {label}"));
    let (at, size) = (el.absolute_position(), el.size());
    let y = at.y + size.height / 2.0;
    let x = |i: usize| at.x + 9.0 + (size.width - 18.0) * i as f32 / n as f32;
    let p = |x: f32| slint::LogicalPosition::new(x, y);
    let button = slint::platform::PointerEventButton::Left;
    use slint::platform::WindowEvent as E;
    r.ui.window().dispatch_event(E::PointerMoved { position: p(x(0)) });
    r.ui.window().dispatch_event(E::PointerPressed { position: p(x(0)), button });
    let mut seen = vec![read()];
    for i in 1..=n {
        r.ui.window().dispatch_event(E::PointerMoved { position: p(x(i)) });
        seen.push(read());
    }
    r.ui.window().dispatch_event(E::PointerReleased { position: p(x(n)), button });
    seen
}

#[test]
fn the_playback_sliders_follow_the_pointer() {
    let r = rig();
    let g = r.ui.global::<crate::Pages>();
    type Read = fn(&crate::SoundView) -> f32;
    let sliders: [(&str, Read, f32); 3] = [
        ("Tuning", |s| s.hz01, 0.5 / 51.0),
        ("Speed", |s| s.speed01, 0.045),
        ("Crossfade", |s| s.crossfade01, 0.25 / 12.0),
    ];
    for (label, read, near) in sliders {
        let n = 700;
        let before = slider(&r.ui, label).y;
        let seen = slow_drag(&r, label, n, || read(&g.get_sound()));
        for (i, v) in seen.iter().enumerate() {
            let pointer = i as f32 / n as f32;
            assert!((v - pointer).abs() <= near + 0.003, "{label}: {v} with the pointer at {pointer}");
        }
        assert!(seen.windows(2).all(|w| w[1] >= w[0]), "{label} went back");
        // Nothing moved under the pointer (Reset came), and it rests where it was let go.
        assert_eq!(slider(&r.ui, label).y, before, "{label} moved");
        assert!((read(&g.get_sound()) - 1.0).abs() < 0.001, "{label}");
    }
}
