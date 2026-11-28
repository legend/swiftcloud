//! macOS AirPlay / output picker: the player bar's AirPlay button is the system's
//! `AVRoutePickerView`, as in the SwiftUI app (`RoutePicker` in `PlayerBar.swift`: a borderless
//! route picker, 22 pt).
//!
//! Slint draws the glyph (`AirPlayGlyph` in player-bar.slint, matched to the system control)
//! and reports its frame through `Look.airplay-placed`; the real picker is laid over that
//! frame as an invisible subview of the window's content view, so a click lands on the
//! system control and opens the system's own route popover, anchored where the button is.
//! No Slint here: the module takes the `NSWindow` and can be type-checked on its own.
//!
//! What the picker changes, and what follows it: the Swift app plays through AVPlayer, which
//! the route picker re-routes by itself. The Rust engine writes to one CoreAudio stream that
//! cpal opens once, on the default output device as it was at launch, at that device's rate
//! (`player::open_output`); it does not follow a later change of the default device, nor a
//! per-app AirPlay route. What routing the picker does for an app with no AVPlayer is
//! unverified (docs/MAC_TESTING.md, "AirPlay"). If the sound stays on the old device, the
//! engine needs to reopen its output when the route changes: listen for
//! `kAudioHardwarePropertyDefaultOutputDevice` (or poll `default_output_device()` when the
//! picker closes), rebuild the stream and the resampler for the new device's rate, and resume
//! at the current position. That is engine work, deliberately not part of this view.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSView, NSWindow};
use objc2_av_kit::AVRoutePickerView;
use objc2_foundation::{ns_string, NSPoint, NSRect, NSSize};

thread_local! {
    static PICKER: RefCell<Option<Retained<AVRoutePickerView>>> = const { RefCell::new(None) };
}

/// A rectangle in points from the content view's top-left corner (Slint's coordinates).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The AppKit frame for `frame` in a content view `content_height` tall: AppKit's y axis points
/// up unless the view is flipped.
pub fn appkit_frame(frame: Frame, content_height: f64, flipped: bool) -> Frame {
    let y = if flipped { frame.y } else { content_height - frame.y - frame.height };
    Frame { y, ..frame }
}

/// Puts the route picker over `frame`, creating it on first use. False while the window has
/// no content view yet.
pub fn place(window: &NSWindow, frame: Frame) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let Some(content) = window.contentView() else { return false };
    let target = appkit_frame(frame, content.frame().size.height, content.isFlipped());
    let rect = NSRect::new(NSPoint::new(target.x, target.y), NSSize::new(target.width, target.height));
    PICKER.with(|picker| {
        let mut picker = picker.borrow_mut();
        let view = picker.get_or_insert_with(|| {
            // SAFETY: a plain init, then property sets, on a view we own.
            let view = unsafe { AVRoutePickerView::new(mtm) };
            unsafe { view.setRoutePickerButtonBordered(false) };
            // Invisible, but still hit-tested: the drawn glyph stays the picture.
            view.setAlphaValue(0.0);
            // The view covers the glyph, so Slint never sees the pointer there: AppKit shows
            // the tooltip (`.help("AirPlay & output")` on the SwiftUI side).
            view.setToolTip(Some(ns_string!("AirPlay & output")));
            view
        });
        // Re-parent when the window's content view changed; add on first use.
        // SAFETY: a plain getter.
        let parent: Option<Retained<NSView>> = unsafe { view.superview() };
        if parent.as_ref() != Some(&content) {
            content.addSubview(view);
        }
        view.setFrame(rect);
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flips_for_appkit() {
        let f = Frame { x: 900.0, y: 20.0, width: 22.0, height: 22.0 };
        assert_eq!(appkit_frame(f, 800.0, true), f);
        assert_eq!(appkit_frame(f, 800.0, false), Frame { y: 758.0, ..f });
    }
}
