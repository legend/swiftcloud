//! The window's size, place and sidebar width, and what to do with them when the next
//! launch finds a different set of screens (RootView's `navigationSplitViewColumnWidth`
//! and the frame AppKit's autosave keeps for the Mac app).
//!
//! Everything is in logical points, so a frame survives a change of scale. Pure
//! arithmetic only: `main.rs` reads and applies the window.

/// A new install opens at this size (the Mac app's default window).
pub const DEFAULT_SIZE: (f64, f64) = (1320.0, 860.0);
/// `RootView`: `.frame(minWidth: 820, minHeight: 560)`; the same numbers as the Slint
/// window's `min-width` / `min-height`.
pub const MIN_SIZE: (f64, f64) = (820.0, 560.0);
/// `navigationSplitViewColumnWidth(min: 200, ideal: 236, max: 320)`.
pub const SIDEBAR_MIN: f64 = 200.0;
pub const SIDEBAR_IDEAL: f64 = 236.0;
pub const SIDEBAR_MAX: f64 = 320.0;

/// The part of the top edge that has to be on a screen for the window to be reachable
/// (its toolbar is the drag handle), and how much of it.
const GRAB_HEIGHT: f64 = 52.0;
const GRAB_VISIBLE: (f64, f64) = (120.0, 28.0);

/// A saved sidebar width, brought back into the range the drag allows. Garbage (NaN, a
/// stray string parsed as 0) is the default width.
pub fn clamp_sidebar(w: f64) -> f64 {
    if !w.is_finite() || w <= 0.0 {
        return SIDEBAR_IDEAL;
    }
    w.clamp(SIDEBAR_MIN, SIDEBAR_MAX)
}

/// A rectangle in logical points: a window frame or a screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Frame {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    /// "x,y,w,h", whole points.
    pub fn encode(&self) -> String {
        format!("{},{},{},{}", self.x.round(), self.y.round(), self.w.round(), self.h.round())
    }

    /// What `encode` wrote; anything else (wrong count, not numbers, no area) is None.
    pub fn parse(text: &str) -> Option<Self> {
        let v: Vec<f64> = text.split(',').map(|p| p.trim().parse::<f64>()).collect::<Result<_, _>>().ok()?;
        let [x, y, w, h] = v[..] else { return None };
        (v.iter().all(|n| n.is_finite()) && w > 0.0 && h > 0.0).then_some(Self { x, y, w, h })
    }

    /// The same numbers whole (two frames within a point of each other are the same).
    pub fn same_as(&self, other: &Frame) -> bool {
        self.encode() == other.encode()
    }

    fn overlap(&self, other: &Frame) -> Option<Frame> {
        let (x0, y0) = (self.x.max(other.x), self.y.max(other.y));
        let (x1, y1) = ((self.x + self.w).min(other.x + other.w), (self.y + self.h).min(other.y + other.h));
        (x1 > x0 && y1 > y0).then(|| Frame::new(x0, y0, x1 - x0, y1 - y0))
    }
}

/// Where to open: the size always; the position only when the saved window can still be
/// reached on a screen (None: let the system place it).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub size: (f64, f64),
    pub position: Option<(f64, f64)>,
}

/// Fit a saved frame to the screens that exist now: no smaller than the window's
/// minimum, no bigger than the largest screen, and in place only if enough of its title
/// bar is on one screen to grab (a frame saved on a monitor that is gone is not).
/// Without screen information the position is dropped.
pub fn place(saved: Frame, screens: &[Frame]) -> Placement {
    let (max_w, max_h) = screens.iter().fold((0.0_f64, 0.0_f64), |(w, h), s| (w.max(s.w), h.max(s.h)));
    let fit = |v: f64, min: f64, max: f64| v.max(min).min(if max > 0.0 { max.max(min) } else { f64::MAX });
    let size = (fit(saved.w, MIN_SIZE.0, max_w), fit(saved.h, MIN_SIZE.1, max_h));
    let grab = Frame::new(saved.x, saved.y, size.0, GRAB_HEIGHT);
    let reachable =
        screens.iter().filter_map(|s| grab.overlap(s)).any(|o| o.w >= GRAB_VISIBLE.0 && o.h >= GRAB_VISIBLE.1);
    Placement { size, position: reachable.then_some((saved.x, saved.y)) }
}

/// Where a window of `size` sits centred on `screen`.
pub fn centered(size: (f64, f64), screen: Frame) -> (f64, f64) {
    (screen.x + ((screen.w - size.0) / 2.0).max(0.0), screen.y + ((screen.h - size.1) / 2.0).max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: Frame = Frame { x: 0.0, y: 0.0, w: 1512.0, h: 982.0 };
    const SIDE: Frame = Frame { x: 1512.0, y: -200.0, w: 2560.0, h: 1440.0 };

    #[test]
    fn the_sidebar_stays_between_200_and_320() {
        assert_eq!(clamp_sidebar(236.0), 236.0);
        assert_eq!(clamp_sidebar(120.0), 200.0);
        assert_eq!(clamp_sidebar(200.0), 200.0);
        assert_eq!(clamp_sidebar(320.0), 320.0);
        assert_eq!(clamp_sidebar(999.0), 320.0);
        assert_eq!(clamp_sidebar(f64::NAN), 236.0, "garbage is the default");
        assert_eq!(clamp_sidebar(0.0), 236.0);
        assert_eq!(clamp_sidebar(-5.0), 236.0);
    }

    #[test]
    fn frames_round_trip_and_garbage_is_refused() {
        let f = Frame::new(-40.0, 25.0, 1320.0, 860.0);
        assert_eq!(Frame::parse(&f.encode()), Some(f));
        assert_eq!(Frame::parse(" 10, 20 ,900,600 "), Some(Frame::new(10.0, 20.0, 900.0, 600.0)));
        for bad in ["", "1,2,3", "1,2,3,4,5", "a,b,c,d", "0,0,0,600", "0,0,900,-1", "0,0,NaN,600", "0,0,inf,600"] {
            assert_eq!(Frame::parse(bad), None, "{bad:?}");
        }
        assert!(Frame::new(1.2, 2.0, 3.0, 4.0).same_as(&Frame::new(0.8, 2.4, 3.2, 3.6)), "within a point");
    }

    #[test]
    fn a_frame_on_a_present_screen_comes_back_as_it_was() {
        let saved = Frame::new(120.0, 60.0, 1320.0, 860.0);
        assert_eq!(place(saved, &[LAPTOP]), Placement { size: (1320.0, 860.0), position: Some((120.0, 60.0)) });
        // On the second screen, whose origin is not 0,0 (and negative y).
        let saved = Frame::new(1700.0, -100.0, 1000.0, 700.0);
        assert_eq!(place(saved, &[LAPTOP, SIDE]).position, Some((1700.0, -100.0)));
    }

    #[test]
    fn a_frame_from_a_missing_screen_is_left_to_the_system() {
        let saved = Frame::new(1700.0, -100.0, 1000.0, 700.0);
        let p = place(saved, &[LAPTOP]);
        assert_eq!(p.position, None, "the second screen is unplugged");
        assert_eq!(p.size, (1000.0, 700.0), "the size is still wanted");
        // Mostly off the edge: the grab area is not there any more.
        assert_eq!(place(Frame::new(1450.0, 40.0, 1000.0, 700.0), &[LAPTOP]).position, None);
        // Far below the screen: its title bar is out of reach even if its body once was.
        assert_eq!(place(Frame::new(100.0, 960.0, 1000.0, 700.0), &[LAPTOP]).position, None);
        // Enough of the title bar still shows at the left edge.
        assert_eq!(place(Frame::new(-900.0, 40.0, 1320.0, 860.0), &[LAPTOP]).position, Some((-900.0, 40.0)));
        // No screen information: don't guess.
        assert_eq!(place(Frame::new(10.0, 10.0, 900.0, 600.0), &[]).position, None);
    }

    #[test]
    fn the_size_fits_the_window_minimum_and_the_biggest_screen() {
        let tiny = place(Frame::new(0.0, 0.0, 100.0, 100.0), &[LAPTOP]);
        assert_eq!(tiny.size, MIN_SIZE);
        let huge = place(Frame::new(0.0, 0.0, 5000.0, 3000.0), &[LAPTOP]);
        assert_eq!(huge.size, (1512.0, 982.0));
        let huge_with_two = place(Frame::new(0.0, 0.0, 5000.0, 3000.0), &[LAPTOP, SIDE]);
        assert_eq!(huge_with_two.size, (2560.0, 1440.0));
        // A screen smaller than the minimum doesn't shrink the window below it.
        let small = Frame::new(0.0, 0.0, 800.0, 500.0);
        assert_eq!(place(Frame::new(0.0, 0.0, 1320.0, 860.0), &[small]).size, MIN_SIZE);
    }

    #[test]
    fn centering_stays_on_the_screen() {
        assert_eq!(centered((1000.0, 700.0), LAPTOP), (256.0, 141.0));
        assert_eq!(centered((1000.0, 700.0), SIDE), (1512.0 + 780.0, -200.0 + 370.0));
        assert_eq!(centered((2000.0, 1200.0), LAPTOP), (0.0, 0.0), "never past the origin");
    }
}
