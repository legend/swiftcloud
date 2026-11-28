//! Putting the remembered window frame back and keeping it up to date: the glue between
//! the Slint window and `window_state`'s arithmetic.
//!
//! The frame is applied twice. Before the window is shown the saved size and position are
//! set as they were (no flash at the default place); once winit has created the window,
//! the screens are known and `window_state::place` checks them: a frame that is off every
//! screen (the monitor it was on is gone) is moved to the middle of the main one, and a
//! window bigger than the screens is shrunk to fit.
//!
//! While it runs the frame is read twice a second and saved when it changed, and again
//! when the window is asked to close; minimised, full-screen and maximised windows don't
//! count (their frame isn't the one to come back to).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, LogicalPosition, LogicalSize};

use crate::prefs::Prefs;
use crate::window_state::{self, Frame};
use crate::AppWindow;

/// The window's frame in logical points (size is the content size, position the outer
/// top-left: the pair `set_size` / `set_position` take back).
fn frame_of(window: &slint::Window) -> Frame {
    let scale = f64::from(window.scale_factor()).max(0.1);
    let (p, s) = (window.position(), window.size());
    Frame::new(f64::from(p.x) / scale, f64::from(p.y) / scale, f64::from(s.width) / scale, f64::from(s.height) / scale)
}

/// Every screen and the main one, in logical points. A monitor is divided by its own
/// scale, the window by its own: exact on macOS, close enough where screens of different
/// scales sit in one pixel space, and only used to decide whether the window can be reached.
fn monitors(window: &slint::winit_030::winit::window::Window) -> (Vec<Frame>, Option<Frame>) {
    let logical = |m: slint::winit_030::winit::monitor::MonitorHandle| {
        let scale = m.scale_factor().max(0.1);
        let (p, s) = (m.position(), m.size());
        Frame::new(
            f64::from(p.x) / scale,
            f64::from(p.y) / scale,
            f64::from(s.width) / scale,
            f64::from(s.height) / scale,
        )
    };
    (window.available_monitors().map(logical).collect(), window.primary_monitor().map(logical))
}

/// Set the saved frame on a window that is not shown yet (its size is at least the
/// window's minimum; the position is whatever was saved, checked once the screens are known).
pub fn apply(ui: &AppWindow, saved: Frame) {
    let size = window_state::place(saved, &[]).size;
    ui.window().set_size(LogicalSize::new(size.0 as f32, size.1 as f32));
    ui.window().set_position(LogicalPosition::new(saved.x as f32, saved.y as f32));
}

struct Keeper {
    ui: slint::Weak<AppWindow>,
    prefs: Arc<Prefs>,
    /// The frame to check against the screens once they are known (None: nothing restored).
    restored: Cell<Option<Frame>>,
    /// The window exists and the restore check has run.
    started: Cell<bool>,
    /// What was last saved or found at the start.
    last: RefCell<Option<Frame>>,
}

impl Keeper {
    /// Once the window exists: check a restored frame, then note where it stands.
    fn start(&self, ui: &AppWindow) -> bool {
        let Some((screens, primary)) = ui.window().with_winit_window(monitors) else { return false };
        let restored = self.restored.take();
        if let Some(saved) = restored {
            let placed = window_state::place(saved, &screens);
            let now = frame_of(ui.window());
            if (now.w.round(), now.h.round()) != (placed.size.0.round(), placed.size.1.round()) {
                ui.window().set_size(LogicalSize::new(placed.size.0 as f32, placed.size.1 as f32));
            }
            if placed.position.is_none() {
                if let Some(main) = primary.or_else(|| screens.first().copied()) {
                    let (x, y) = window_state::centered(placed.size, main);
                    ui.window().set_position(LogicalPosition::new(x as f32, y as f32));
                }
            }
        }
        // Compared with what was saved, so a frame that had to be corrected is saved
        // corrected at the next look.
        *self.last.borrow_mut() = Some(restored.unwrap_or_else(|| frame_of(ui.window())));
        self.started.set(true);
        true
    }

    /// Save the frame if it moved since the last look.
    fn save(&self, ui: &AppWindow) {
        let w = ui.window();
        if !self.started.get() || w.is_minimized() || w.is_fullscreen() || w.is_maximized() {
            return;
        }
        let now = frame_of(w);
        if self.last.borrow().is_some_and(|l| l.same_as(&now)) {
            return;
        }
        self.prefs.set_window_frame(now);
        *self.last.borrow_mut() = Some(now);
    }
}

/// Start keeping the frame; the timer must stay alive as long as the window runs. `restored`
/// is the frame `apply` put on the window; `save` is off for runs that must not write.
pub fn keep(ui: &AppWindow, prefs: Arc<Prefs>, restored: Option<Frame>, save: bool) -> slint::Timer {
    let keeper = Rc::new(Keeper {
        ui: ui.as_weak(),
        prefs,
        restored: Cell::new(restored),
        started: Cell::new(false),
        last: RefCell::new(None),
    });
    if save {
        let k = keeper.clone();
        ui.window().on_close_requested(move || {
            if let Some(ui) = k.ui.upgrade() {
                k.save(&ui);
            }
            slint::CloseRequestResponse::HideWindow
        });
    }
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
        let Some(ui) = keeper.ui.upgrade() else { return };
        if !keeper.started.get() {
            if keeper.restored.get().is_none() && !save {
                return;
            }
            keeper.start(&ui);
        } else if save {
            keeper.save(&ui);
        }
    });
    timer
}
