//! Settings › Appearance: the theme colour and the page's background (a colour or a
//! picture), chosen in `ui/appearance.slint`, kept under `pref.appearance.*`.
//!
//!  - The theme colour is `Theme.accent-base`, which every accent derives from, and the
//!    system accent's stand-in while one is chosen (`accent::set_override`: the watcher of
//!    the system's colour remembers what it reads but shows ours). Nothing chosen: both are
//!    exactly what they were.
//!  - The background is painted behind the detail column, the toolbar and the player bar,
//!    never the sidebar. Text follows the look, so the background gives way to it
//!    (`color.rs`); a picture gets a dim it can't be slid below (`picture.rs`).
//!
//! Screenshot and parity runs are handed no settings at all, so nothing here shows in them.

mod color;
pub mod picture;
mod scene;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use slint::{ComponentHandle, Image, ModelRc, Timer, TimerMode, VecModel};

use crate::prefs::Prefs;
use crate::system::{self, Picked};
use crate::{accent, AppWindow, Look, Theme, ThemeSwatch};
use color::{on_accent, readable_page, visible_on, Rgb, WHITE};
pub use picture::Folders;
use picture::{Recipe, Rendered, Renderer};

/// The theme colours offered; the first is the app's own (no colour chosen).
const ACCENTS: [(&str, Rgb); 10] = [
    ("SwiftCloud", Rgb(0xff, 0x55, 0x00)),
    ("Red", Rgb(0xe5, 0x38, 0x3b)),
    ("Pink", Rgb(0xf0, 0x46, 0x8a)),
    ("Purple", Rgb(0xa8, 0x55, 0xf7)),
    ("Blue", Rgb(0x0a, 0x84, 0xff)),
    ("Teal", Rgb(0x14, 0xa3, 0xa8)),
    ("Green", Rgb(0x30, 0xb4, 0x5a)),
    ("Mint", Rgb(0x4f, 0xd1, 0xb0)),
    ("Amber", Rgb(0xff, 0xb0, 0x20)),
    ("Graphite", Rgb(0x8e, 0x8e, 0x93)),
];

/// Whole themes: a theme colour and the page that goes with it.
const THEMES: [(&str, Option<(Rgb, Rgb)>); 7] = [
    ("Default", None),
    ("Midnight", Some((Rgb(0x5b, 0x8c, 0xff), Rgb(0x10, 0x18, 0x34)))),
    ("Forest", Some((Rgb(0x4c, 0xb8, 0x73), Rgb(0x12, 0x26, 0x1b)))),
    ("Ocean", Some((Rgb(0x22, 0xb8, 0xcf), Rgb(0x0b, 0x28, 0x35)))),
    ("Sunset", Some((Rgb(0xff, 0x7a, 0x59), Rgb(0x35, 0x16, 0x24)))),
    ("Grape", Some((Rgb(0xb0, 0x7c, 0xff), Rgb(0x22, 0x16, 0x3a)))),
    ("Mono", Some((Rgb(0xa8, 0xad, 0xb4), Rgb(0x14, 0x15, 0x17)))),
];

/// Page colours offered.
const COLORS: [(&str, Rgb); 10] = [
    ("Black", Rgb(0x0b, 0x0b, 0x0c)),
    ("Charcoal", Rgb(0x1f, 0x22, 0x26)),
    ("Slate", Rgb(0x2d, 0x3a, 0x4a)),
    ("Navy", Rgb(0x10, 0x1f, 0x45)),
    ("Petrol", Rgb(0x0d, 0x35, 0x40)),
    ("Pine", Rgb(0x14, 0x36, 0x26)),
    ("Plum", Rgb(0x35, 0x1c, 0x45)),
    ("Wine", Rgb(0x45, 0x16, 0x26)),
    ("Cocoa", Rgb(0x3a, 0x28, 0x1e)),
    ("Sand", Rgb(0xe9, 0xdf, 0xcd)),
];

/// The page without a background chosen (`Theme.content-background`), which the accent
/// has to stand out from.
const PAGE: [Rgb; 2] = [WHITE, Rgb(0x27, 0x2c, 0x30)];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Default,
    Color,
    Picture,
    /// One of the pictures the app draws itself (`scene.rs`).
    Scene,
}

#[derive(Clone, Debug, PartialEq)]
struct Settings {
    /// None: SwiftCloud's orange, and the system accent where the Mac app uses that.
    accent: Option<Rgb>,
    mode: Mode,
    color: Rgb,
    /// The picture's file name in our folder.
    picture: Option<String>,
    /// The drawn picture's id (kept beside `picture`: choosing one doesn't lose the other).
    scene: Option<String>,
    /// Its average colour as last shown: the page until it is ready.
    average: Rgb,
    dim: f32,
    blur: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            accent: None,
            mode: Mode::Default,
            color: COLORS[3].1,
            picture: None,
            scene: None,
            average: PAGE[1],
            dim: 0.35,
            blur: 0.0,
        }
    }
}

impl Settings {
    /// What was saved. Each value that isn't one counts as never saved.
    fn read(get: impl Fn(&str) -> Option<String>) -> Self {
        let base = Self::default();
        let color = |key: &str| get(key).and_then(|v| Rgb::parse(&v, false));
        let unit = |key: &str, or: f32| {
            let v = get(key).and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite());
            v.map_or(or, |v| v.clamp(0.0, 1.0))
        };
        let picture = get("image").filter(|n| picture::is_name(n));
        let scene = get("scene").filter(|id| scene::find(id).is_some());
        let mode = match get("background").as_deref() {
            Some("scene") if scene.is_some() => Mode::Scene,
            Some("color") => Mode::Color,
            Some("image") if picture.is_some() => Mode::Picture,
            _ => Mode::Default,
        };
        Self {
            accent: color("accent"),
            mode,
            color: color("color").unwrap_or(base.color),
            picture,
            scene,
            average: color("average").unwrap_or(base.average),
            dim: unit("dim", base.dim),
            blur: unit("blur", base.blur),
        }
    }

    /// The values to save; None: the default, nothing to keep.
    fn write(&self) -> [(&'static str, Option<String>); 8] {
        let base = Self::default();
        let unit = |v: f32, or: f32| (v != or).then(|| format!("{v:.3}"));
        [
            ("accent", self.accent.map(Rgb::hex)),
            (
                "background",
                match self.mode {
                    Mode::Default => None,
                    Mode::Color => Some("color".into()),
                    Mode::Picture => Some("image".into()),
                    Mode::Scene => Some("scene".into()),
                },
            ),
            ("color", (self.color != base.color).then(|| self.color.hex())),
            ("image", self.picture.clone()),
            ("scene", self.scene.clone()),
            ("average", (self.average != base.average).then(|| self.average.hex())),
            ("dim", unit(self.dim, base.dim)),
            ("blur", unit(self.blur, base.blur)),
        ]
    }

    /// The page the text and the accent stand on (None: the app's own).
    fn page(&self, dark: bool) -> Option<Rgb> {
        match self.mode {
            Mode::Default => None,
            Mode::Color => Some(readable_page(self.color, dark)),
            Mode::Picture => self.picture.is_some().then(|| readable_page(self.average, dark)),
            Mode::Scene => Some(readable_page(self.average, dark)),
        }
    }

    /// The theme colour as drawn in this look.
    fn shown_accent(&self, dark: bool) -> Option<Rgb> {
        let page = self.page(dark).unwrap_or(PAGE[usize::from(dark)]);
        self.accent.map(|a| visible_on(a, page))
    }
}

// ---------------------------------------------------------------- the worker

enum Job {
    /// Take the picture in.
    Import(PathBuf, PathBuf),
    /// Make the bitmap. The sender is the launch waiting for it (a moment).
    Render(Box<Recipe>, Option<Sender<(Recipe, Rendered)>>),
}

enum Done {
    Imported(Result<String, String>),
    Rendered(Recipe, Result<Rendered, String>),
}

/// Runs jobs until the app ends. Of several bitmaps asked for while one was being made
/// only the last is (a slider being dragged).
fn work(jobs: Receiver<Job>, post: impl Fn(Done)) {
    let mut renderer = Renderer::default();
    let mut next: Option<Job> = None;
    loop {
        let job = match next.take() {
            Some(job) => job,
            None => match jobs.recv_timeout(Duration::from_secs(8)) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => {
                    // The window keeps its bitmap; the stages it was made from can go.
                    renderer.rest();
                    match jobs.recv() {
                        Ok(job) => job,
                        Err(_) => return,
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            },
        };
        match job {
            Job::Import(from, dir) => {
                renderer.rest();
                post(Done::Imported(picture::import(&from, &dir)));
            }
            Job::Render(recipe, waiting) => {
                if let Ok(newer) = jobs.try_recv() {
                    if matches!(newer, Job::Render(..)) {
                        next = Some(newer);
                        continue;
                    }
                    next = Some(newer);
                }
                let result = renderer.render(&recipe);
                if let (Some(tx), Ok(r)) = (waiting, &result) {
                    let _ = tx.send((*recipe.clone(), Rendered { pixels: r.pixels.clone(), average: r.average }));
                }
                post(Done::Rendered(*recipe, result));
            }
        }
    }
}

// ---------------------------------------------------------------- the app's side

thread_local! {
    /// The app's one instance, for what comes back from the worker.
    static CURRENT: RefCell<Option<Appearance>> = const { RefCell::new(None) };
}

fn post(done: Done) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(a) = current() {
            a.done(done);
        }
    });
}

fn current() -> Option<Appearance> {
    CURRENT.with(|c| c.borrow().clone())
}

struct Inner {
    ui: slint::Weak<AppWindow>,
    /// None: nothing is kept (parity and screenshot runs).
    prefs: Option<Arc<Prefs>>,
    folders: Folders,
    settings: RefCell<Settings>,
    /// What was made last (or is being made).
    asked: RefCell<Option<Recipe>>,
    has_picture: Cell<bool>,
    /// A picture is being chosen or taken in.
    importing: Cell<bool>,
    jobs: RefCell<Option<Sender<Job>>>,
    own_accent: slint::Color,
    toast: Box<dyn Fn(&str)>,
    /// The scenes' tiles, light and dark, made when first shown.
    previews: RefCell<[Vec<(Image, Rgb)>; 2]>,
    /// The tab was open this run (its tiles cost a moment nobody else should pay).
    tab_seen: Cell<bool>,
    save_timer: Timer,
    size_timer: Timer,
}

#[derive(Clone)]
pub struct Appearance(Rc<Inner>);

/// Puts the saved appearance on the window and answers the Settings tab. Call before the
/// window shows, once it has its size. `toast`: how a failure is told.
/// `SWIFTCLOUD_APPEARANCE="accent=#0A84FF;background=color;color=#102030"` (or
/// `picture=/some/file.png`) dresses a run without settings of its own, for screenshots.
pub fn install(
    ui: &AppWindow,
    prefs: Option<Arc<Prefs>>,
    folders: Folders,
    toast: impl Fn(&str) + 'static,
) -> Appearance {
    let saved = prefs.as_ref().map(|p| Settings::read(|key| p.appearance(key))).unwrap_or_default();
    let a = Appearance(Rc::new(Inner {
        ui: ui.as_weak(),
        prefs,
        folders,
        settings: RefCell::new(saved),
        asked: RefCell::default(),
        has_picture: Cell::new(false),
        importing: Cell::new(false),
        jobs: RefCell::default(),
        own_accent: ui.global::<Theme>().get_accent_base(),
        toast: Box::new(toast),
        previews: RefCell::default(),
        tab_seen: Cell::new(false),
        save_timer: Timer::default(),
        size_timer: Timer::default(),
    }));
    CURRENT.with(|c| *c.borrow_mut() = Some(a.clone()));
    a.wire(ui);
    a.show();
    a.first_picture();
    a
}

/// The end of the run: a change still waiting to be saved is, and a scratch folder goes.
pub fn finish() {
    if let Some(a) = CURRENT.with(|c| c.borrow_mut().take()) {
        if a.0.save_timer.running() {
            a.save();
        }
        if a.0.folders.scratch {
            let _ = std::fs::remove_dir_all(&a.0.folders.write);
        }
    }
}

impl Appearance {
    /// Values given for this run only (`SWIFTCLOUD_APPEARANCE`).
    pub fn dress(&self, spec: &str) {
        let values: Vec<(&str, &str)> = spec.split(';').filter_map(|kv| kv.split_once('=')).collect();
        let get = |key: &str| values.iter().find(|(k, _)| k.trim() == key).map(|(_, v)| v.trim().to_string());
        *self.0.settings.borrow_mut() = Settings::read(get);
        self.show();
        if let Some(path) = get("picture") {
            self.import(PathBuf::from(path));
        }
    }

    fn wire(&self, ui: &AppWindow) {
        let g = ui.global::<crate::Appearance>();
        macro_rules! on {
            ($setter:ident, |$a:ident $(, $arg:ident)*| $body:expr) => {{
                let $a = self.clone();
                g.$setter(move |$($arg),*| $body);
            }};
        }
        on!(on_pick_theme, |a, i| a.pick_theme(i as usize));
        on!(on_tab_opened, |a| {
            if !a.0.tab_seen.replace(true) {
                // Not while the tab is still being made.
                let a = a.clone();
                Timer::single_shot(Duration::ZERO, move || a.show());
            }
        });
        on!(on_pick_scene, |a, i| a.pick_scene(i as usize));
        on!(on_pick_accent, |a, i| a.change(|s| s.accent = ACCENTS.get(i as usize).filter(|_| i > 0).map(|(_, c)| *c)));
        on!(on_pick_color, |a, i| a.change(|s| s.color = COLORS.get(i as usize).map_or(s.color, |(_, c)| *c)));
        on!(on_type_accent, |a, text, done| match Rgb::parse(&text, done) {
            Some(c) => {
                // The app's own orange typed in is the app's own orange.
                a.change(|s| s.accent = Some(c).filter(|c| *c != ACCENTS[0].1));
                true
            }
            None => false,
        });
        on!(on_type_color, |a, text, done| match Rgb::parse(&text, done) {
            Some(c) => {
                a.change(|s| s.color = c);
                true
            }
            None => false,
        });
        // (A drawn picture is a picture: its chip is already on.)
        on!(on_set_mode, |a, m| a.change(|s| match (m, s.mode) {
            (2, Mode::Scene) => {}
            (m, _) => s.mode = [Mode::Default, Mode::Color, Mode::Picture][(m as usize).min(2)],
        }));
        on!(on_choose_picture, |a| a.choose());
        on!(on_set_dim, |a, v| a.change(|s| s.dim = v.clamp(0.0, 1.0)));
        on!(on_set_blur, |a, v| a.change(|s| s.blur = v.clamp(0.0, 1.0)));
        on!(on_reset, |a| a.reset());
        on!(on_look_changed, |a| a.show());
        on!(on_resized, |a| {
            if let Some(ui) = a.0.ui.upgrade() {
                crate::art::set_scale(ui.window().scale_factor());
            }
            let again = a.clone();
            // Once the drag rests; meanwhile the last bitmap is stretched to cover.
            a.0.size_timer.start(TimerMode::SingleShot, Duration::from_millis(200), move || again.draw_picture());
        });
    }

    fn pick_theme(&self, i: usize) {
        let Some((_, theme)) = THEMES.get(i) else { return };
        self.change(|s| match theme {
            Some((accent, page)) => {
                s.accent = Some(*accent);
                s.mode = Mode::Color;
                s.color = *page;
            }
            None => {
                s.accent = None;
                s.mode = Mode::Default;
            }
        });
    }

    fn pick_scene(&self, i: usize) {
        let Some(scene) = scene::SCENES.get(i) else { return };
        self.change(|s| {
            s.accent = Some(scene.accent);
            s.mode = Mode::Scene;
            s.scene = Some(scene.id.into());
            // Drawn for this: only as much dim as the text needs, and a little.
            s.dim = 0.12;
            s.blur = 0.0;
        });
    }

    fn change(&self, how: impl FnOnce(&mut Settings)) {
        how(&mut self.0.settings.borrow_mut());
        self.show();
        let a = self.clone();
        // A slider changes many times a second; the database hears about where it rests.
        self.0.save_timer.start(TimerMode::SingleShot, Duration::from_millis(250), move || a.save());
    }

    fn save(&self) {
        let Some(prefs) = &self.0.prefs else { return };
        for (key, value) in self.0.settings.borrow().write() {
            if prefs.appearance(key) != value {
                prefs.set_appearance(key, value.as_deref());
            }
        }
    }

    fn reset(&self) {
        *self.0.settings.borrow_mut() = Settings::default();
        *self.0.asked.borrow_mut() = None;
        self.0.has_picture.set(false);
        self.show();
        self.save();
        self.0.folders.clean("");
    }

    fn dark(&self) -> bool {
        self.0.ui.upgrade().is_some_and(|ui| ui.global::<Theme>().get_dark())
    }

    /// Everything on the window and in the tab, from the settings.
    fn show(&self) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let dark = self.dark();
        let s = self.0.settings.borrow().clone();
        // The theme colour.
        let theme = ui.global::<Theme>();
        let shown = s.shown_accent(dark);
        theme.set_accent_base(shown.map_or(self.0.own_accent, Rgb::slint));
        theme.set_on_accent(shown.map_or(WHITE, on_accent).slint());
        accent::set_override(&ui, shown.map(|c| [c.0, c.1, c.2, 0xff]));
        // The page.
        let g = ui.global::<crate::Appearance>();
        if !(s.mode == Mode::Scene || s.mode == Mode::Picture && s.picture.is_some()) {
            g.set_has_picture(false);
            g.set_picture(Image::default());
            self.0.has_picture.set(false);
            *self.0.asked.borrow_mut() = None;
        }
        let page = s.page(dark);
        if let Some(page) = page {
            g.set_page_color(page.slint());
        }
        ui.global::<Look>().set_custom_background(page.is_some());
        // The tab.
        g.set_mode(if s.mode == Mode::Scene { 2 } else { s.mode as i32 });
        g.set_drawn(s.mode == Mode::Scene);
        let dot = |(name, c): &(&str, Rgb), on: bool| ThemeSwatch {
            name: (*name).into(),
            accent: c.slint(),
            page: c.slint(),
            on,
            ..Default::default()
        };
        g.set_themes(ModelRc::new(VecModel::from(
            THEMES
                .iter()
                .map(|(name, theme)| {
                    let page = theme.map_or(PAGE[usize::from(dark)], |(_, page)| readable_page(page, dark));
                    let accent = theme.map_or(ACCENTS[0].1, |(accent, _)| visible_on(accent, page));
                    let on = match theme {
                        Some((accent, page)) => s.accent == Some(*accent) && s.mode == Mode::Color && s.color == *page,
                        None => s.accent.is_none() && s.mode == Mode::Default,
                    };
                    ThemeSwatch {
                        name: (*name).into(),
                        accent: accent.slint(),
                        page: page.slint(),
                        on,
                        ..Default::default()
                    }
                })
                .collect::<Vec<_>>(),
        )));
        let tiles = if self.0.tab_seen.get() { self.previews(dark) } else { Vec::new() };
        g.set_scenes(ModelRc::new(VecModel::from(
            scene::SCENES
                .iter()
                .zip(tiles)
                .map(|(scene, (preview, page))| ThemeSwatch {
                    name: scene.name.into(),
                    accent: visible_on(scene.accent, page).slint(),
                    page: page.slint(),
                    on: s.mode == Mode::Scene && s.scene.as_deref() == Some(scene.id) && s.accent == Some(scene.accent),
                    preview,
                    has_preview: true,
                })
                .collect::<Vec<_>>(),
        )));
        let accents = ACCENTS.iter().enumerate();
        g.set_accents(ModelRc::new(VecModel::from(
            accents.map(|(i, a)| dot(a, s.accent == (i > 0).then_some(a.1))).collect::<Vec<_>>(),
        )));
        g.set_colors(ModelRc::new(VecModel::from(
            COLORS.iter().map(|c| dot(c, s.mode == Mode::Color && s.color == c.1)).collect::<Vec<_>>(),
        )));
        g.set_accent_hex(s.accent.unwrap_or(ACCENTS[0].1).hex().into());
        g.set_color_hex(s.color.hex().into());
        let moved = s.mode == Mode::Color && page != Some(s.color);
        g.set_color_note(
            match (moved, dark) {
                (false, _) => "",
                (true, true) => "Shown darker than chosen, so the text stays readable.",
                (true, false) => "Shown lighter than chosen, so the text stays readable.",
            }
            .into(),
        );
        g.set_dim(s.dim);
        g.set_blur(s.blur);
        g.set_changed_from_default(s != Settings::default());
        self.draw_picture();
    }

    /// The scenes' tiles as the page would show them, with their averages.
    fn previews(&self, dark: bool) -> Vec<(Image, Rgb)> {
        let mut made = self.0.previews.borrow_mut();
        let made = &mut made[usize::from(dark)];
        if made.is_empty() {
            *made = scene::SCENES
                .iter()
                .map(|s| {
                    let shown = picture::dim(&scene::draw(s, (212, 152)), 0.12, dark);
                    (Image::from_rgba8(shown.pixels), shown.average)
                })
                .collect();
        }
        made.clone()
    }

    // ------------------------------------------------------------ the picture

    fn job(&self, job: Job) {
        let mut jobs = self.0.jobs.borrow_mut();
        let tx = jobs.get_or_insert_with(|| {
            let (tx, rx) = channel();
            let spawned = std::thread::Builder::new().name("swiftcloud-appearance".into()).spawn(|| work(rx, post));
            if let Err(e) = spawned {
                swiftcloud_core::diag!("[appearance] no worker: {e}");
            }
            tx
        });
        let _ = tx.send(job);
    }

    /// The bitmap the window needs now; None: no picture is chosen.
    fn recipe(&self) -> Option<Recipe> {
        let ui = self.0.ui.upgrade()?;
        let s = self.0.settings.borrow();
        let path = match s.mode {
            Mode::Picture => self.0.folders.find(s.picture.as_ref()?),
            Mode::Scene => picture::scene_path(s.scene.as_ref()?),
            Mode::Default | Mode::Color => return None,
        };
        let size = ui.window().size();
        Some(Recipe { path, size: (size.width, size.height), dim: s.dim, blur: s.blur, dark: self.dark() })
    }

    fn draw_picture(&self) {
        self.ask(None);
        self.show_busy();
    }

    fn ask(&self, waiting: Option<Sender<(Recipe, Rendered)>>) -> bool {
        let Some(recipe) = self.recipe().filter(|r| r.size.0 > 0 && r.size.1 > 0) else { return false };
        if self.0.asked.borrow().as_ref() == Some(&recipe) {
            return false;
        }
        *self.0.asked.borrow_mut() = Some(recipe.clone());
        self.job(Job::Render(Box::new(recipe), waiting));
        true
    }

    /// At launch the picture gets a moment to be there with the first frame; a slow one
    /// follows over its average colour (the page never flashes in its default).
    fn first_picture(&self) {
        // `show` asked already: the same again, with the launch waiting for it.
        *self.0.asked.borrow_mut() = None;
        let (tx, rx) = channel();
        if self.ask(Some(tx)) {
            if let Ok((recipe, bitmap)) = rx.recv_timeout(Duration::from_millis(350)) {
                self.put(&recipe, bitmap);
            }
        }
        self.show_busy();
    }

    fn show_busy(&self) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let waiting = self.recipe().is_some() && !self.0.has_picture.get();
        ui.global::<crate::Appearance>().set_busy(self.0.importing.get() || waiting);
    }

    fn put(&self, recipe: &Recipe, bitmap: Rendered) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let g = ui.global::<crate::Appearance>();
        g.set_picture(Image::from_rgba8(bitmap.pixels));
        g.set_has_picture(true);
        self.0.has_picture.set(true);
        let changed = {
            let mut s = self.0.settings.borrow_mut();
            let changed = s.average != bitmap.average && self.0.asked.borrow().as_ref() == Some(recipe);
            if changed {
                s.average = bitmap.average;
            }
            changed
        };
        if changed {
            // The theme colour may need more or less to stand out from it.
            self.change(|_| {});
        }
        self.show_busy();
    }

    fn done(&self, done: Done) {
        match done {
            Done::Imported(result) => {
                self.0.importing.set(false);
                match result {
                    Ok(name) => {
                        self.change(|s| {
                            s.picture = Some(name.clone());
                            s.mode = Mode::Picture;
                        });
                        self.save();
                        self.0.folders.clean(&name);
                    }
                    Err(e) => (self.0.toast)(&format!("Couldn't use that picture: {e}.")),
                }
                self.show_busy();
            }
            Done::Rendered(recipe, result) => {
                // Not what is wanted any more (another picture, another background).
                if self.recipe().is_none_or(|r| r.path != recipe.path) {
                    return;
                }
                match result {
                    Ok(bitmap) => self.put(&recipe, bitmap),
                    Err(e) => {
                        swiftcloud_core::diag!("[appearance] the background picture: {e}");
                        self.change(|s| {
                            match s.mode {
                                Mode::Scene => s.scene = None,
                                _ => s.picture = None,
                            }
                            s.mode = Mode::Default;
                        });
                        self.save();
                        (self.0.toast)("The background picture couldn't be read. The default background is back.");
                    }
                }
            }
        }
    }

    fn import(&self, path: PathBuf) {
        self.0.importing.set(true);
        self.show_busy();
        self.job(Job::Import(path, self.0.folders.write.clone()));
    }

    fn choose(&self) {
        if self.0.importing.replace(true) {
            return;
        }
        self.show_busy();
        let spawned = std::thread::Builder::new().name("swiftcloud-picture".into()).spawn(|| {
            let start = crate::storage::home()
                .map(|h| if h.join("Pictures").is_dir() { h.join("Pictures") } else { h })
                .unwrap_or_default();
            let picked = system::pick_picture("Choose a picture for the background.", &start);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(a) = current() {
                    a.picked(picked);
                }
            });
        });
        if spawned.is_err() {
            self.0.importing.set(false);
            self.show_busy();
        }
    }

    fn picked(&self, picked: Picked) {
        self.0.importing.set(false);
        match picked {
            Picked::Folder(path) => self.import(path),
            Picked::Cancelled => {}
            Picked::Unavailable => {
                (self.0.toast)("There is no file chooser here (on Linux: install zenity or kdialog).")
            }
        }
        self.show_busy();
    }
}

#[cfg(test)]
mod tests {
    use super::color::BLACK;
    use super::*;
    use std::collections::HashMap;

    fn read(values: &[(&str, &str)]) -> Settings {
        let map: HashMap<String, String> = values.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Settings::read(|key| map.get(key).cloned())
    }

    #[test]
    fn bad_values_count_as_never_saved() {
        assert_eq!(read(&[]), Settings::default());
        let bad = read(&[
            ("accent", "orange"),
            ("background", "plaid"),
            ("color", "#12"),
            ("image", "../../etc/passwd"),
            ("average", ""),
            ("dim", "NaN"),
            ("blur", "lots"),
        ]);
        assert_eq!(bad, Settings::default());
        let out = read(&[("dim", "7"), ("blur", "-1")]);
        assert_eq!((out.dim, out.blur), (1.0, 0.0));
        // A picture background without a picture is no background.
        assert_eq!(read(&[("background", "image")]).mode, Mode::Default);
    }

    #[test]
    fn what_is_chosen_round_trips_through_the_preferences() {
        use swiftcloud_core::cache::CacheStore;
        let store = Arc::new(CacheStore::open_in_memory().unwrap());
        let chosen = Settings {
            accent: Some(Rgb(1, 2, 3)),
            mode: Mode::Picture,
            color: Rgb(9, 8, 7),
            picture: Some("background-17.jpg".into()),
            scene: Some("aurora".into()),
            average: Rgb(4, 5, 6),
            dim: 0.5,
            blur: 0.25,
        };
        let p = Prefs::new(Some(store.clone()), false);
        for (k, v) in chosen.write() {
            p.set_appearance(k, v.as_deref());
        }
        let q = Prefs::new(Some(store.clone()), false);
        assert_eq!(Settings::read(|k| q.appearance(k)), chosen);
        let kept = store.value("pref.appearance.accent").unwrap().map(|v| v.into_bytes());
        assert_eq!(kept.as_deref(), Some(&b"#010203"[..]));
        // The defaults leave nothing behind.
        for (k, v) in Settings::default().write() {
            assert_eq!(v, None, "{k}");
            q.set_appearance(k, None);
        }
        assert!(store.value("pref.appearance.accent").unwrap().is_none());
    }

    #[test]
    fn a_scene_is_kept_by_name_and_an_unknown_one_is_no_background() {
        let s = read(&[("background", "scene"), ("scene", "aurora"), ("image", "background-1.jpg")]);
        assert_eq!((s.mode, s.scene.as_deref()), (Mode::Scene, Some("aurora")));
        assert_eq!(s.picture.as_deref(), Some("background-1.jpg"), "the person's own is kept for later");
        assert_eq!(s.write()[1], ("background", Some("scene".into())));
        for bad in ["", "plaid", "../x"] {
            assert_eq!(read(&[("background", "scene"), ("scene", bad)]).mode, Mode::Default, "{bad}");
        }
        assert_eq!(read(&[("background", "scene")]).mode, Mode::Default);
    }

    /// Each scene as shown leaves its text readable and its theme colour visible.
    #[test]
    fn the_scenes_hold_up_in_both_looks() {
        for scene in &scene::SCENES {
            for dark in [true, false] {
                let shown = picture::dim(&scene::draw(scene, (320, 200)), 0.12, dark);
                let page = shown.average;
                let text = if dark { WHITE } else { BLACK };
                assert!(page.contrast(text) >= 4.5, "{} {dark}: {}", scene.name, page.contrast(text));
                let accent = visible_on(scene.accent, page);
                assert!(accent.contrast(page) >= 1.65, "{} {dark}", scene.name);
                assert!(accent.contrast(on_accent(accent)) >= 2.3, "{} {dark}: text on the accent", scene.name);
            }
        }
    }

    /// Nothing chosen changes nothing; every preset is readable in both looks.
    #[test]
    fn the_presets_hold_up_in_both_looks() {
        let s = Settings::default();
        assert_eq!((s.shown_accent(true), s.page(true), s.page(false)), (None, None, None));
        for dark in [true, false] {
            for (name, theme) in THEMES {
                let Some((accent, page)) = theme else { continue };
                let s = Settings { accent: Some(accent), mode: Mode::Color, color: page, ..Settings::default() };
                let (page, accent) = (s.page(dark).unwrap(), s.shown_accent(dark).unwrap());
                assert!(accent.contrast(page) >= 1.65, "{name} {dark}");
                assert!(accent.contrast(on_accent(accent)) >= 2.3, "{name} {dark}: text on the accent");
                assert!((if dark { WHITE } else { BLACK }).contrast(page) >= 7.0, "{name} {dark}");
            }
            for (name, accent) in &ACCENTS[1..] {
                let s = Settings { accent: Some(*accent), ..Settings::default() };
                let shown = s.shown_accent(dark).unwrap();
                assert!(shown.contrast(on_accent(shown)) >= 2.3, "{name} {dark}");
            }
        }
    }

    fn window() -> AppWindow {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        ui.set_appearance(2);
        ui.global::<Theme>().set_dark(true);
        ui
    }

    fn scratch(tag: &str) -> Folders {
        let write = std::env::temp_dir().join(format!("swiftcloud-appearance-test-{tag}-{}", std::process::id()));
        Folders { write, read: None, scratch: true }
    }

    #[test]
    fn a_theme_colour_outlives_the_systems_changes_and_goes_with_reset() {
        let ui = window();
        let (theme, look) = (ui.global::<Theme>(), ui.global::<Look>());
        let orange = theme.get_accent();
        let os = |v: u8| accent::Accent { accent: [v, v, v, 0xff], highlight: [v, 0, 0, 0xff] };
        accent::apply(&ui, os(40));
        let a = install(&ui, None, scratch("accent"), |_| {});
        assert_eq!((theme.get_accent(), look.get_system_accent()), (orange, accent::to_slint([40, 40, 40, 0xff])));

        a.change(|s| s.accent = Some(Rgb(0x0a, 0x84, 0xff)));
        let blue = Rgb(0x0a, 0x84, 0xff).slint();
        assert_eq!((theme.get_accent(), look.get_system_accent()), (blue, blue));
        assert_eq!(theme.get_accent_soft(), slint::Color::from_argb_u8(0x24, 0x0a, 0x84, 0xff));
        accent::apply(&ui, os(90));
        assert_eq!(look.get_system_accent(), blue, "the watcher doesn't stomp it");
        a.change(|s| s.accent = Some(Rgb(0xff, 0xb0, 0x20)));
        assert_eq!(theme.get_on_accent(), color::INK.slint());

        a.reset();
        assert_eq!((theme.get_accent(), theme.get_on_accent()), (orange, WHITE.slint()));
        assert_eq!(look.get_system_accent(), accent::to_slint([90, 90, 90, 0xff]), "what the system said meanwhile");
        assert_eq!(theme.get_accent_soft(), slint::Color::from_argb_u8(0x24, 0xff, 0x55, 0));
        finish();
    }

    #[test]
    fn a_colour_background_shows_readable_and_the_sidebar_is_left_alone() {
        let ui = window();
        let look = ui.global::<Look>();
        let sidebar = (look.get_sidebar_background(), look.get_toggle_fill(), look.get_search_fill());
        let a = install(&ui, None, scratch("color"), |_| {});
        assert!(!look.get_custom_background());
        a.change(|s| {
            s.mode = Mode::Color;
            s.color = WHITE;
        });
        let g = ui.global::<crate::Appearance>();
        assert!(look.get_custom_background() && !g.get_color_note().is_empty());
        let page = g.get_page_color();
        assert!(Rgb(page.red(), page.green(), page.blue()).luminance() <= color::DARK_PAGE_MAX);
        assert_eq!(sidebar, (look.get_sidebar_background(), look.get_toggle_fill(), look.get_search_fill()));
        finish();
    }

    /// A picture that is gone (or damaged) puts the default back, says so once, and isn't
    /// asked for again at the next launch.
    #[test]
    fn a_missing_picture_falls_back_to_the_default_with_a_toast() {
        use swiftcloud_core::cache::CacheStore;
        let ui = window();
        let prefs = Prefs::new(Some(Arc::new(CacheStore::open_in_memory().unwrap())), false);
        prefs.set_appearance("background", Some("image"));
        prefs.set_appearance("image", Some("background-1.jpg"));
        let told = Rc::new(RefCell::new(Vec::new()));
        let heard = told.clone();
        let a = install(&ui, Some(prefs.clone()), scratch("gone"), move |t| heard.borrow_mut().push(t.to_string()));
        let recipe = a.recipe().unwrap();
        let result = Renderer::default().render(&recipe);
        assert!(result.is_err());
        a.done(Done::Rendered(recipe, result));
        assert_eq!(told.borrow().len(), 1);
        assert!(!ui.global::<Look>().get_custom_background());
        assert_eq!((prefs.appearance("background"), prefs.appearance("image")), (None, None));
        finish();
    }

    #[test]
    fn a_chosen_picture_is_taken_in_and_shown() {
        let ui = window();
        let folders = scratch("shown");
        std::fs::create_dir_all(&folders.write).unwrap();
        let from = folders.write.join("from.png");
        image::RgbImage::from_pixel(64, 64, image::Rgb([30, 60, 200])).save(&from).unwrap();
        let a = install(&ui, None, folders.clone(), |t| panic!("{t}"));
        a.done(Done::Imported(picture::import(&from, &folders.write)));
        let recipe = a.recipe().unwrap();
        let result = Renderer::default().render(&recipe);
        a.done(Done::Rendered(recipe, result));
        assert!(ui.global::<crate::Appearance>().get_has_picture());
        assert!(ui.global::<Look>().get_custom_background());
        a.reset();
        assert!(!ui.global::<crate::Appearance>().get_has_picture());
        finish();
    }

    /// Of the bitmaps asked for while one was made only the last is made.
    #[test]
    fn the_worker_skips_to_the_newest_slider_step() {
        let folders = scratch("worker");
        std::fs::create_dir_all(&folders.write).unwrap();
        let path = folders.write.join("a.png");
        image::RgbImage::from_pixel(64, 64, image::Rgb([30, 60, 200])).save(&path).unwrap();
        let (tx, rx) = channel();
        for dim in [0.1, 0.2, 0.3] {
            let recipe = Recipe { path: path.clone(), size: (80, 60), dim, blur: 0.0, dark: true };
            tx.send(Job::Render(Box::new(recipe), None)).unwrap();
        }
        drop(tx);
        let made = RefCell::new(Vec::new());
        work(rx, |d| {
            if let Done::Rendered(r, Ok(_)) = d {
                made.borrow_mut().push(r.dim);
            }
        });
        assert_eq!(made.into_inner(), [0.3]);
        let _ = std::fs::remove_dir_all(folders.write);
    }
}
