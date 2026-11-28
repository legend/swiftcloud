//! `SWIFTCLOUD_CAPTURE=path` records how a page moves, for the one run the user does
//! (`AGENTS.md`: verify with a capture): the scroll offset and row count sampled every
//! 4 ms, plus the frame count from the renderer's notifier, into a tab-separated file
//! that is rewritten every 2 s and when the app exits (a hard kill still leaves what
//! was captured). The pointer's own path isn't recorded — the scroll offset is the
//! drag, and the gaps between its changes are the lag.
//!
//! Read it with awk: the sample lines are `t<TAB>scroll-y<TAB>live-rows`; the last line
//! `# frames N of Wms elapsed` is the real frame clock (the sampler's own cadence
//! says how busy the UI thread was).

use std::cell::RefCell;
use std::time::Instant;

use slint::ComponentHandle;

use crate::{AppWindow, Pages};

struct Sample {
    /// Milliseconds since the capture started.
    t: f64,
    /// The page's scroll offset (points, negative while scrolled down).
    scroll_y: f64,
    /// Rows the list has instantiated (`Pages.live-rows`).
    live_rows: i32,
}

struct Capture {
    started: Instant,
    samples: Vec<Sample>,
    /// How many frames the notifier saw (the real frame count, gaps included).
    frames: std::cell::Cell<usize>,
}

thread_local! {
    static CAPTURE: RefCell<Option<Capture>> = const { RefCell::new(None) };
}

/// Starts capturing when `SWIFTCLOUD_CAPTURE` names a file. The returned timer must stay
/// alive; the trace is appended on a 2 s timer so a quit or a kill both leave it.
pub fn start(ui: &AppWindow) -> slint::Timer {
    let Some(path) = std::env::var_os("SWIFTCLOUD_CAPTURE") else {
        return slint::Timer::default();
    };
    let _ = std::fs::remove_file(&path);
    let capture = Capture { started: Instant::now(), samples: Vec::new(), frames: std::cell::Cell::new(0) };
    CAPTURE.with(|c| *c.borrow_mut() = Some(capture));
    // The renderer's clock: one callback per rendered frame, including the ones the
    // compositor asks for without input. Only the time matters here.
    let _ = ui.window().set_rendering_notifier(|state, _| {
        if matches!(state, slint::RenderingState::BeforeRendering) {
            CAPTURE.with(|c| {
                if let Some(cap) = c.borrow().as_ref() {
                    cap.frames.set(cap.frames.get() + 1);
                }
            });
        }
    });
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(4), move || {
        let Some(ui) = weak.upgrade() else { return };
        let g = ui.global::<Pages>();
        CAPTURE.with(|c| {
            if let Some(cap) = c.borrow_mut().as_mut() {
                let t = cap.started.elapsed().as_secs_f64() * 1000.0;
                cap.samples.push(Sample { t, scroll_y: f64::from(g.get_scroll_y()), live_rows: g.get_live_rows() });
            }
        });
    });
    // The flusher: every 2 s the trace so far lands on disk (atomic: write + rename), so
    // even `kill -9` leaves what was captured. Also flushed when the app exits.
    let path: std::path::PathBuf = path.into();
    let flush_timer = slint::Timer::default();
    flush_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(2000), move || flush(&path));
    // Leak the flush timer's handle into the same lifetime: the app keeps running after
    // `start` returns, so the timer must too (a dropped timer stops).
    std::mem::forget(flush_timer);
    timer
}

/// Writes the trace: one line per sample plus the frame summary. Called by the flusher
/// and by `flush_now` (the signal path).
fn flush(path: &std::path::Path) {
    CAPTURE.with(|c| {
        let cap = c.borrow();
        let Some(cap) = cap.as_ref() else { return };
        let mut out = String::new();
        for s in &cap.samples {
            out.push_str(&format!("{:.1}\t{:.1}\t{}\n", s.t, s.scroll_y, s.live_rows));
        }
        let frames = cap.frames.get();
        let wall = cap.started.elapsed().as_secs_f64() * 1000.0;
        out.push_str(&format!("# frames {frames} of {wall:.0}ms elapsed\n"));
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, out).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    });
}

/// Flushes immediately: the app calls this when its event loop ends.
pub fn flush_now() {
    let Some(path) = std::env::var_os("SWIFTCLOUD_CAPTURE") else { return };
    let path = std::path::PathBuf::from(path);
    flush(&path);
}
