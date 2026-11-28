//! `--bench-scroll SECS`: scrolls the open page by itself and reports what it cost.
//!
//! A scroll check that needs no pointer (the user's is theirs): after a few seconds for the
//! page and its covers to load, a 16 ms timer scrolls the page down and up at a brisk
//! trackpad speed through the same `scroll-token` / `scroll-delta` the keyboard selection
//! uses. When the time is up it prints the process's CPU time, how many ticks ran and how
//! late they were (a tick is late when the event loop was busy drawing the last frame), and
//! quits. Nothing is saved or written.

use std::time::{Duration, Instant};

use slint::ComponentHandle;

use crate::{AppWindow, Pages};

const TICK: Duration = Duration::from_millis(16);
/// Time for the page and its images to settle before measuring.
const SETTLE: Duration = Duration::from_secs(10);

#[cfg(unix)]
fn cpu_seconds() -> f64 {
    #[repr(C)]
    struct Timeval {
        sec: i64,
        usec: i64,
    }
    #[repr(C)]
    struct Rusage {
        user: Timeval,
        system: Timeval,
        rest: [i64; 14],
    }
    extern "C" {
        fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    }
    let mut r = Rusage { user: Timeval { sec: 0, usec: 0 }, system: Timeval { sec: 0, usec: 0 }, rest: [0; 14] };
    // SAFETY: RUSAGE_SELF (0) fills the struct the C library defines: two timevals and
    // fourteen longs (a few more than it needs, so the write stays inside).
    if unsafe { getrusage(0, &mut r) } != 0 {
        return 0.0;
    }
    let t = |v: &Timeval| v.sec as f64 + v.usec as f64 / 1e6;
    t(&r.user) + t(&r.system)
}

#[cfg(not(unix))]
fn cpu_seconds() -> f64 {
    0.0
}

struct Run {
    begin: Instant,
    cpu: f64,
    last: Instant,
    gaps: Vec<f32>,
    /// The scroll direction when the page clamped at an end (the sweep reverses).
    flip: bool,
    /// The sweep time the last per-second progress line was printed at.
    reported: f32,
    /// The largest tick gap since the last per-second line (which rows the slow frames
    /// are at).
    max_gap: f32,
}

impl Run {
    fn report(&mut self, wall: f32, live_rows: i32) {
        let cpu = cpu_seconds() - self.cpu;
        // The first gap runs from the start of the run, not from a tick.
        self.gaps.remove(0);
        let n = self.gaps.len();
        let mut sorted = self.gaps.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let at = |p: f32| sorted.get(((n as f32 * p) as usize).min(n.saturating_sub(1))).copied().unwrap_or(0.0);
        let mean = sorted.iter().sum::<f32>() / n.max(1) as f32;
        swiftcloud_core::diag!(
            "[bench] {n} ticks in {wall:.1}s ({:.1}/s, 62.5 is the target); cpu {cpu:.2}s = {:.0}% of one core; tick gap ms: mean {mean:.1}, p50 {:.1}, p95 {:.1}, max {:.1}; Unavailable rows instantiated: {live_rows}",
            n as f32 / wall,
            cpu / f64::from(wall) * 100.0,
            at(0.5),
            at(0.95),
            sorted.last().copied().unwrap_or(0.0),
        );
    }
}

/// Starts the run; the returned timer must stay alive.
pub fn start(ui: &AppWindow, seconds: f32) -> slint::Timer {
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    let started = Instant::now();
    let mut run: Option<Run> = None;
    timer.start(slint::TimerMode::Repeated, TICK, move || {
        let Some(ui) = weak.upgrade() else { return };
        if started.elapsed() < SETTLE {
            return;
        }
        let now = Instant::now();
        let r = run.get_or_insert_with(|| Run {
            begin: now,
            cpu: cpu_seconds(),
            last: now,
            gaps: Vec::new(),
            flip: false,
            reported: 0.0,
            max_gap: 0.0,
        });
        let gap = now.duration_since(r.last).as_secs_f32() * 1000.0;
        r.max_gap = r.max_gap.max(gap);
        r.gaps.push(gap);
        r.last = now;
        let t = now.duration_since(r.begin).as_secs_f32();
        if t >= seconds {
            r.report(t, ui.global::<Pages>().get_live_rows());
            let _ = slint::quit_event_loop();
            return;
        }
        // A full sweep: down through the whole page for half the run, then back up — not
        // a wiggle around the top, which never reaches the expensive bottom of a long
        // list (deep rows, their covers). The step rides the scroll channel like the
        // scrollbar's jumps do; 96 px ≈ two rows per tick, so 529 tracks (25 776 px)
        // cross either way even when frames come slow, and the direction reverses by
        // time, not by watching the page: the channel's echo lags a frame, so an
        // equality check flips spuriously and the sweep never left the top.
        let pages = ui.global::<Pages>();
        // Where the page is, once a second: a stall (the step not moving the page) shows
        // here as a flat run of offsets.
        if t - r.reported >= 1.0 {
            r.reported = t;
            swiftcloud_core::diag!(
                "[bench] t={t:.0}s scroll-y={} content={} flip={} slowest-gap={:.0}ms",
                pages.get_scroll_y(),
                ui.global::<Pages>().get_page_content_height(),
                r.flip,
                r.max_gap
            );
            r.max_gap = 0.0;
        }
        let step = 96.0 * (if r.flip { 1.0 } else { -1.0 });
        pages.set_scroll_delta(step);
        pages.set_scroll_token(pages.get_scroll_token() + 1);
        if !r.flip && t >= seconds / 2.0 {
            r.flip = true;
        }
    });
    timer
}
