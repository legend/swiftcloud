//! macOS window chrome: a unified (empty) NSToolbar so the title bar is the 52 pt
//! toolbar with the traffic lights where SwiftUI's NavigationSplitView puts them, a
//! full-size content view so Slint draws under it, the requested appearance (so the
//! native traffic lights match light/dark), and the window's key state for the
//! active/inactive look.

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSColorSpace, NSToolbar,
    NSView, NSWindow, NSWindowTitleVisibility, NSWindowToolbarStyle,
};
use objc2_foundation::NSString;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::WinitWindowAccessor;

pub fn ns_window(window: &slint::Window) -> Option<Retained<NSWindow>> {
    window
        .with_winit_window(|w| {
            let handle = w.window_handle();
            if std::env::var_os("SWIFTCLOUD_DEBUG").is_some() {
                swiftcloud_core::diag!("[macos] handle {:?}", handle.as_ref().map(|h| h.as_raw()));
            }
            let handle = handle.ok()?;
            let RawWindowHandle::AppKit(h) = handle.as_raw() else { return None };
            // SAFETY: winit hands out its live NSView; we only use it on the main thread.
            let view: &NSView = unsafe { h.ns_view.cast::<NSView>().as_ref() };
            view.window()
        })
        .flatten()
}

/// Returns false while the native window doesn't exist yet (winit creates it once the
/// event loop runs).
/// `dark`: Some forces the window's appearance; None leaves it to the system (it then follows
/// the system's light / dark itself).
pub fn setup_window(window: &slint::Window, dark: Option<bool>) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return true };
    let Some(win) = ns_window(window) else { return false };
    unsafe {
        let toolbar = NSToolbar::initWithIdentifier(NSToolbar::alloc(mtm), &NSString::from_str("ubc.main"));
        win.setToolbar(Some(&toolbar));
        win.setToolbarStyle(NSWindowToolbarStyle::Unified);
        win.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        win.setTitlebarAppearsTransparent(true);
        if let Some(dark) = dark {
            let name = if dark { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua };
            if let Some(appearance) = NSAppearance::appearanceNamed(name) {
                win.setAppearance(Some(&appearance));
            }
        }
        // Slint's colours are sRGB: let the window server colour-match them.
        win.setColorSpace(Some(&NSColorSpace::sRGBColorSpace()));
    }
    true
}

/// A double-click on the title bar: what System Settings → Desktop & Dock says
/// ("AppleActionOnDoubleClick": Maximize / Fill zoom, Minimize, None; zoom when unset).
pub fn title_bar_double_click(window: &slint::Window) {
    let Some(win) = ns_window(window) else { return };
    let action = objc2_foundation::NSUserDefaults::standardUserDefaults()
        .stringForKey(&NSString::from_str("AppleActionOnDoubleClick"))
        .map(|s| s.to_string());
    match action.as_deref() {
        Some("None") => {}
        Some("Minimize") => win.performMiniaturize(None),
        _ => win.performZoom(None),
    }
}

pub fn is_key(window: &slint::Window) -> Option<bool> {
    ns_window(window).map(|w| w.isKeyWindow())
}

/// Lays the system AirPlay picker over the player bar's glyph (src/airplay.rs). False while
/// the native window doesn't exist yet.
pub fn place_airplay(window: &slint::Window, frame: crate::airplay::Frame) -> bool {
    ns_window(window).is_some_and(|w| crate::airplay::place(&w, frame))
}

/// SWIFTCLOUD_DEBUG_HIT only: which AppKit view a click at each point (in points from the window's top
/// left) would reach. Real routing, no event is sent.
pub fn debug_hit_test(window: &slint::Window) {
    let Some(win) = ns_window(window) else { return };
    let Some(content) = win.contentView() else { return };
    let Some(frame_view) = (unsafe { content.superview() }) else { return };
    let h = frame_view.frame().size.height;
    for (x, y) in
        [(212.0, 26.0), (600.0, 26.0), (1170.0, 26.0), (110.0, 26.0), (30.0, 26.0), (212.0, 60.0), (600.0, 300.0)]
    {
        // The frame view isn't flipped: y counts up from the bottom.
        let p = objc2_foundation::NSPoint::new(x, h - y);
        let hit = frame_view.hitTest(p);
        swiftcloud_core::diag!(
            "[hit] ({x},{y}) -> {}",
            hit.map(|v| format!("{:?}", v.class())).unwrap_or_else(|| "none".into())
        );
    }
}
