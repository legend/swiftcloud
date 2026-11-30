//! Self-update, the app's side (the engine does the work: `swiftcloud_core::update`; the
//! release side is docs/UPDATES.md).
//!
//! A release build looks at the feed 8 s after launch and every hour. A newer version is
//! downloaded, checked (the manifest's signature, the file's checksum, on macOS the bundle's
//! code signature) and unpacked in the background; then a capsule says it is ready, with
//! Restart. Whatever the user does, it is put in place when the app quits, so the next launch
//! is the new version. An install that can't replace itself (a package manager's, a folder
//! the user can't write) gets the capsule with Download instead, which opens the release page.
//!
//! An update that was put in place but isn't what runs next time (the installer was blocked,
//! the file was in use…) isn't tried again silently: the capsule says so and offers Download.
//!
//! Development builds (no `SWIFTCLOUD_RELEASE` at compile time) never look, so a checkout's
//! own bundle is never replaced by a release; `SWIFTCLOUD_UPDATE_FEED=<url>` turns the
//! updater on for a test against another feed, `=off` turns it off.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::ComponentHandle;
use swiftcloud_core::update::install::{Install, Ready};
use swiftcloud_core::update::{self, Feed, Offer, Version};

use crate::controller::Controller;
use crate::AppWindow;

/// A toast (`true`: the error look).
type Toast = Box<dyn Fn(&str, bool)>;

const FIRST_CHECK: Duration = Duration::from_secs(8);
const EVERY: Duration = Duration::from_secs(60 * 60);

/// Set by the release pipeline (`.github/workflows/release.yml`).
const RELEASE_BUILD: bool = option_env!("SWIFTCLOUD_RELEASE").is_some();

/// The feed this build follows, if it updates at all.
fn feed() -> Option<Feed> {
    let keys = update::TRUSTED_KEYS.iter().map(|k| k.to_string()).collect();
    match std::env::var("SWIFTCLOUD_UPDATE_FEED").ok().filter(|v| !v.is_empty()) {
        Some(v) if v == "off" => None,
        Some(url) => Some(Feed { url, keys }),
        None => RELEASE_BUILD.then(|| Feed { url: update::FEED_URL.into(), keys }),
    }
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    /// Looking, downloading or unpacking (`manual`: the menu asked, so the outcome is told).
    Busy { manual: bool },
    /// Downloaded and checked: goes in at quit.
    Ready { version: Version, ready: Ready },
    /// Newer, but this install can't take it: the release page.
    /// (`failed`: it was tried, and the old version is still the one that runs).
    Manual { version: Version, page: Option<String>, failed: bool },
}

struct Inner {
    ui: slint::Weak<AppWindow>,
    toast: Toast,
    feed: Option<Feed>,
    install: Install,
    current: Version,
    work: PathBuf,
    phase: RefCell<Phase>,
    /// Restart was chosen: start the new version after quitting.
    relaunch: std::cell::Cell<bool>,
    /// The person's Settings › About switch: the timed looks run only while it is on.
    enabled: std::cell::Cell<bool>,
    timer: slint::Timer,
    /// The version the last run tried to put in place, when this run isn't it.
    failed: Option<Version>,
}

#[derive(Clone)]
pub struct Updater(Rc<Inner>);

thread_local! {
    /// The UI thread's updater, for the worker's results (`invoke_from_event_loop` closures
    /// must be Send, the updater isn't).
    static CURRENT: RefCell<Option<Updater>> = const { RefCell::new(None) };
}

/// What the worker found.
pub(crate) enum Outcome {
    UpToDate,
    Ready(Version, Ready),
    Manual(Version, Option<String>),
    Failed(String),
}

impl Updater {
    /// `automatic`: this is the app's ordinary launch (not a test window), so it may look on
    /// its own. The menu item works either way.
    pub fn install(ui: &AppWindow, player: Controller, automatic: bool) -> Updater {
        let toast: Toast =
            Box::new(move |text, error| if error { player.show_error_toast(text) } else { player.show_toast(text) });
        let current = Version::parse(env!("CARGO_PKG_VERSION")).expect("the crate's version");
        let work = crate::storage::caches_root().join("Updates");
        Self::with(ui, toast, feed(), Install::detect(), current, work, automatic)
    }

    /// `install` with everything given (tests).
    pub(crate) fn with(
        ui: &AppWindow,
        toast: Toast,
        feed: Option<Feed>,
        install: Install,
        current: Version,
        work: PathBuf,
        automatic: bool,
    ) -> Updater {
        let failed = take_pending(&work).filter(|v| *v > current);
        if let Some(v) = &failed {
            swiftcloud_core::diag!("[update] {v} was to be installed at the last quit; this is still {current}");
        }
        let updater = Updater(Rc::new(Inner {
            ui: ui.as_weak(),
            toast,
            feed,
            install,
            current,
            work,
            phase: RefCell::default(),
            relaunch: std::cell::Cell::new(false),
            enabled: std::cell::Cell::new(true),
            timer: slint::Timer::default(),
            failed,
        }));
        updater.set_status(if updater.0.feed.is_some() {
            "Not checked yet this session.".to_string()
        } else {
            "This is a development build: updates come with the released app.".to_string()
        });
        CURRENT.with(|c| *c.borrow_mut() = Some(updater.clone()));
        {
            let u = updater.clone();
            ui.on_check_updates(move || u.check_now());
        }
        {
            let u = updater.clone();
            ui.on_update_action(move || u.banner_action());
        }
        {
            let weak = ui.as_weak();
            ui.on_update_dismissed(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_update_text("".into());
                }
            });
        }
        if automatic && updater.0.feed.is_some() {
            swiftcloud_core::diag!("[update] {} {}, {:?}", update::platform(), updater.0.current, updater.0.install);
            let u = updater.clone();
            slint::Timer::single_shot(FIRST_CHECK, move || {
                // Leftovers of an update that is now running.
                let _ = std::fs::remove_dir_all(&u.0.work);
                u.look(false);
                let again = u.clone();
                u.0.timer.start(slint::TimerMode::Repeated, EVERY, move || again.look(false));
            });
        }
        updater
    }

    #[cfg(test)]
    pub(crate) fn failed_version(&self) -> Option<Version> {
        self.0.failed.clone()
    }

    /// File › Check for Updates….
    pub(crate) fn check_now(&self) {
        let toast = |s: &str| (self.0.toast)(s, false);
        match &*self.0.phase.borrow() {
            Phase::Busy { .. } => return toast("Checking for updates…"),
            Phase::Ready { .. } | Phase::Manual { .. } => return self.show_banner(),
            Phase::Idle => {}
        }
        if self.0.feed.is_none() {
            return toast("This is a development build: updates come with the released app.");
        }
        self.look(true);
    }

    /// Settings › About's switch: the timed looks stop while it is off (the menu's Check for
    /// Updates still works).
    pub(crate) fn set_automatic(&self, on: bool) {
        self.0.enabled.set(on);
    }

    /// What Settings › About says about updates.
    fn set_status(&self, text: String) {
        if let Some(ui) = self.0.ui.upgrade() {
            ui.global::<crate::Pages>().set_update_status(text.into());
        }
    }

    fn look(&self, manual: bool) {
        let Some(feed) = self.0.feed.clone() else { return };
        if !manual && !self.0.enabled.get() {
            return;
        }
        if !matches!(*self.0.phase.borrow(), Phase::Idle) {
            return;
        }
        *self.0.phase.borrow_mut() = Phase::Busy { manual };
        self.set_status("Checking for updates…".into());
        let (install, current, work) = (self.0.install.clone(), self.0.current.clone(), self.0.work.clone());
        std::thread::Builder::new()
            .name("update".into())
            .spawn(move || {
                let outcome = fetch(&feed, &install, &current, &work);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(u) = CURRENT.with(|c| c.borrow().clone()) {
                        u.finished(outcome);
                    }
                });
            })
            .map(drop)
            .unwrap_or_else(|e| {
                swiftcloud_core::diag!("[update] no worker thread: {e}");
                *self.0.phase.borrow_mut() = Phase::Idle;
            });
    }

    pub(crate) fn finished(&self, outcome: Outcome) {
        let manual = matches!(*self.0.phase.borrow(), Phase::Busy { manual: true });
        let phase = match outcome {
            Outcome::UpToDate => {
                self.set_status(format!("SwiftCloud {} is up to date.", self.0.current));
                if manual {
                    (self.0.toast)(&format!("SwiftCloud {} is up to date.", self.0.current), false);
                }
                Phase::Idle
            }
            Outcome::Failed(e) => {
                swiftcloud_core::diag!("[update] {e}");
                self.set_status(format!("Couldn't check for updates: {e}"));
                if manual {
                    (self.0.toast)(&format!("Couldn't check for updates: {e}"), true);
                }
                Phase::Idle
            }
            Outcome::Ready(version, ready) => {
                swiftcloud_core::diag!("[update] {version} is ready ({ready:?})");
                self.set_status(format!("SwiftCloud {version} is ready: it installs when you quit (or Restart now)."));
                if self.0.failed.as_ref() == Some(&version) {
                    self.set_status(format!("SwiftCloud {version} couldn't install itself: download it instead."));
                    Phase::Manual { version, page: None, failed: true }
                } else {
                    Phase::Ready { version, ready }
                }
            }
            Outcome::Manual(version, page) => {
                self.set_status(format!("SwiftCloud {version} is available: this install updates by download."));
                Phase::Manual { version, page, failed: false }
            }
        };
        let tell = !matches!(phase, Phase::Idle);
        *self.0.phase.borrow_mut() = phase;
        if tell {
            self.0.timer.stop();
            self.show_banner();
        }
    }

    fn show_banner(&self) {
        let Some(ui) = self.0.ui.upgrade() else { return };
        let (text, button) = match &*self.0.phase.borrow() {
            Phase::Ready { version, .. } => (format!("SwiftCloud {version} is ready to install."), "Restart"),
            Phase::Manual { version, failed: true, .. } => {
                (format!("SwiftCloud {version} couldn't install itself."), "Download")
            }
            Phase::Manual { version, .. } => (format!("SwiftCloud {version} is available."), "Download"),
            _ => return,
        };
        // The same button in Settings › About, where Check Now was.
        ui.global::<crate::Pages>().set_update_action(button.into());
        ui.set_update_button(button.into());
        ui.set_update_text(text.into());
    }

    pub(crate) fn banner_action(&self) {
        if let Some(ui) = self.0.ui.upgrade() {
            ui.set_update_text("".into());
        }
        match &*self.0.phase.borrow() {
            Phase::Ready { .. } => {
                self.0.relaunch.set(true);
                let _ = slint::quit_event_loop();
            }
            Phase::Manual { page, .. } => {
                let page = page.clone().unwrap_or_else(|| "https://github.com/legend/swiftcloud/releases".into());
                if let Err(e) = crate::signin::open_browser(&page) {
                    (self.0.toast)(&format!("Couldn't open the browser: {e}"), true);
                }
            }
            _ => {}
        }
    }

    /// After the event loop: a ready update goes in (and starts, after Restart).
    pub fn at_quit(&self) {
        let phase = std::mem::take(&mut *self.0.phase.borrow_mut());
        let Phase::Ready { version, ready } = phase else { return };
        let relaunch = self.0.relaunch.get();
        // The next run finds out whether it is this version.
        if let Err(e) = std::fs::write(pending_file(&self.0.work), version.to_string()) {
            swiftcloud_core::diag!("[update] couldn't note the update: {e}");
        }
        match self.0.install.apply(&ready, relaunch, std::process::id()) {
            Ok(()) => {
                swiftcloud_core::diag!("[update] {version} installed{}", if relaunch { ", restarting" } else { "" })
            }
            Err(e) => swiftcloud_core::diag!("[update] couldn't install {version}: {e}"),
        }
    }
}

/// Beside the work folder, which is emptied at launch.
fn pending_file(work: &std::path::Path) -> PathBuf {
    work.with_extension("pending")
}

fn take_pending(work: &std::path::Path) -> Option<Version> {
    let file = pending_file(work);
    let version = std::fs::read_to_string(&file).ok()?;
    let _ = std::fs::remove_file(file);
    Version::parse(version.trim())
}

/// The worker: look, and when there is something for this install, download and unpack it.
pub(crate) fn fetch(feed: &Feed, install: &Install, current: &Version, work: &std::path::Path) -> Outcome {
    let agent = update::agent();
    let format = install.format();
    let offer = match update::check(&agent, feed, current, format) {
        Ok(None) => return Outcome::UpToDate,
        Ok(Some(o)) => o,
        Err(e) => return Outcome::Failed(e.to_string()),
    };
    let Offer { manifest, version, asset } = offer;
    let Some(asset) = asset else {
        if let Install::Manual { reason } = install {
            swiftcloud_core::diag!("[update] {version} is out; {reason}");
        }
        return Outcome::Manual(version, manifest.page);
    };
    let downloads = work.join("download");
    let file = match update::download(&agent, &asset, &downloads, &mut |_, _| {}) {
        Ok(f) => f,
        Err(e) => return Outcome::Failed(format!("downloading {version}: {e}")),
    };
    match install.prepare(&file, &work.join("unpacked")) {
        Ok(ready) => Outcome::Ready(version, ready),
        // Refused (a bad signature, a broken archive): never retried with the same file.
        Err(e) => {
            let _ = std::fs::remove_file(&file);
            Outcome::Failed(format!("{version}: {e}"))
        }
    }
}
