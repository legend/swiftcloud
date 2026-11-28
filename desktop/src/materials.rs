//! macOS native materials: the window's surfaces are NSVisualEffectViews, as in the
//! SwiftUI app, so they follow the wallpaper ("wallpaper tinting"), the active state and
//! the appearance like it does. The fixed colours in look.slint were measured on one
//! wallpaper; these are whatever the system draws now.
//!
//! How: Slint renders with a transparent window background (`Look.native-materials`), so
//! the winit window is non-opaque and the (patched) software renderer presents the
//! scene's alpha. The material views are siblings of winit's content view in the
//! window's frame view, ordered below it: the Slint scene composites over them, hit
//! testing still reaches the content view first, and winit's view is left alone (it
//! must stay the window's content view). AppKit resizes the views with the window
//! (autoresizing masks: resize, full screen); Slint reports its layout (sidebar width,
//! toolbar and player bar heights) through `materials-changed`.
//!
//! The surfaces of NativeCloud and their materials (`SWIFTCLOUD_MATERIALS` overrides them, e.g.
//! `toolbar=headerView:within,bar=titlebar` for comparing on the Mac):
//!  - page: the window background (`.windowBackground`, behind the window): the detail
//!    column's List hides its own background (`.scrollContentBackground(.hidden)`).
//!  - sidebar: NavigationSplitView's sidebar column (`.sidebar`, behind the window).
//!  - toolbar: the unified toolbar over the detail column (`.titlebar`, within the
//!    window, as NSTitlebarView uses it).
//!  - player bar: `.fill(.bar)` (`.headerView`, within the window: SwiftUI's bar
//!    material blurs what is under it in the window).

use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState,
    NSVisualEffectView, NSWindow, NSWindowOrderingMode,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;

use crate::AppWindow;

/// Slint's layout of the material regions, in points.
#[derive(Clone, Copy, Debug)]
struct Regions {
    sidebar_width: f64,
    toolbar_height: f64,
    bar_height: f64,
}

#[derive(Clone, Copy, Debug)]
struct Spec {
    material: NSVisualEffectMaterial,
    blending: NSVisualEffectBlendingMode,
}

const fn spec(material: NSVisualEffectMaterial, blending: NSVisualEffectBlendingMode) -> Spec {
    Spec { material, blending }
}

const REGIONS: [&str; 4] = ["page", "sidebar", "toolbar", "bar"];
const DEFAULTS: [Spec; 4] = [
    spec(NSVisualEffectMaterial::WindowBackground, NSVisualEffectBlendingMode::BehindWindow),
    spec(NSVisualEffectMaterial::Sidebar, NSVisualEffectBlendingMode::BehindWindow),
    spec(NSVisualEffectMaterial::Titlebar, NSVisualEffectBlendingMode::WithinWindow),
    spec(NSVisualEffectMaterial::HeaderView, NSVisualEffectBlendingMode::WithinWindow),
];

fn material_named(name: &str) -> Option<NSVisualEffectMaterial> {
    Some(match name {
        "titlebar" => NSVisualEffectMaterial::Titlebar,
        "selection" => NSVisualEffectMaterial::Selection,
        "menu" => NSVisualEffectMaterial::Menu,
        "popover" => NSVisualEffectMaterial::Popover,
        "sidebar" => NSVisualEffectMaterial::Sidebar,
        "headerView" => NSVisualEffectMaterial::HeaderView,
        "sheet" => NSVisualEffectMaterial::Sheet,
        "windowBackground" => NSVisualEffectMaterial::WindowBackground,
        "hudWindow" => NSVisualEffectMaterial::HUDWindow,
        "fullScreenUI" => NSVisualEffectMaterial::FullScreenUI,
        "toolTip" => NSVisualEffectMaterial::ToolTip,
        "contentBackground" => NSVisualEffectMaterial::ContentBackground,
        "underWindowBackground" => NSVisualEffectMaterial::UnderWindowBackground,
        "underPageBackground" => NSVisualEffectMaterial::UnderPageBackground,
        _ => return None,
    })
}

/// The defaults with `SWIFTCLOUD_MATERIALS` applied: comma-separated `region=material[:within|:behind]`.
fn specs() -> [Spec; 4] {
    let mut specs = DEFAULTS;
    let Ok(overrides) = std::env::var("SWIFTCLOUD_MATERIALS") else { return specs };
    for item in overrides.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = item.split_once('=').and_then(|(region, value)| {
            let i = REGIONS.iter().position(|r| *r == region.trim())?;
            let (name, blending) = value.trim().split_once(':').unwrap_or((value.trim(), ""));
            let blending = match blending {
                "" => specs[i].blending,
                "within" => NSVisualEffectBlendingMode::WithinWindow,
                "behind" => NSVisualEffectBlendingMode::BehindWindow,
                _ => return None,
            };
            Some((i, spec(material_named(name)?, blending)))
        });
        match parsed {
            Some((i, s)) => specs[i] = s,
            None => {
                swiftcloud_core::diag!(
                    "[materials] ignoring SWIFTCLOUD_MATERIALS entry {item:?} (region=material[:within|:behind])"
                )
            }
        }
    }
    specs
}

/// The window's materials: installed once the native window exists, then laid out
/// again whenever Slint's layout of the regions changes.
#[derive(Clone, Default)]
pub struct Surfaces(Rc<RefCell<Option<Materials>>>);

impl Surfaces {
    pub fn new(ui: &AppWindow) -> Self {
        let surfaces = Self::default();
        let (weak, views) = (ui.as_weak(), surfaces.0.clone());
        ui.on_materials_changed(move || {
            if let (Some(ui), Some(m)) = (weak.upgrade(), views.borrow().as_ref()) {
                m.layout(regions(&ui));
            }
        });
        surfaces
    }

    /// Call once the native window exists (after `macos::setup_window`).
    pub fn install(&self, ui: &AppWindow) {
        *self.0.borrow_mut() = install(ui.window(), regions(ui));
    }
}

fn regions(ui: &AppWindow) -> Regions {
    Regions {
        sidebar_width: ui.get_material_sidebar_width().into(),
        toolbar_height: ui.get_material_toolbar_height().into(),
        bar_height: ui.get_material_bar_height().into(),
    }
}

/// The window's material views (page, sidebar, toolbar, player bar).
struct Materials {
    window: Retained<NSWindow>,
    views: [Retained<NSVisualEffectView>; 4],
}

/// Puts the material views behind the Slint scene. None while the window or its frame
/// view doesn't exist yet, or off the main thread.
fn install(window: &slint::Window, regions: Regions) -> Option<Materials> {
    let mtm = MainThreadMarker::new()?;
    let ns_window = crate::macos::ns_window(window)?;
    let content = ns_window.contentView()?;
    // SAFETY: main thread; the frame view is AppKit's and outlives this call.
    let frame_view = unsafe { content.superview() }?;
    if std::env::var_os("SWIFTCLOUD_DEBUG").is_some() {
        swiftcloud_core::diag!("[materials] window opaque: {} (expected false)", ns_window.isOpaque());
    }
    let views = specs().map(|s| {
        let view = NSVisualEffectView::new(mtm);
        view.setMaterial(s.material);
        view.setBlendingMode(s.blending);
        view.setState(NSVisualEffectState::FollowsWindowActiveState);
        // Each one directly below the content view: later regions lie above earlier ones.
        frame_view.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Below, Some(&*content));
        view
    });
    let materials = Materials { window: ns_window, views };
    materials.layout(regions);
    materials.window.invalidateShadow();
    Some(materials)
}

impl Materials {
    /// Places the views over the content view's frame: the page fills it, the sidebar is
    /// the left column, the toolbar the band at the top right of it, the player bar the
    /// band across the bottom (over the sidebar, as in the SwiftUI app).
    fn layout(&self, regions: Regions) {
        let Some(content) = self.window.contentView() else { return };
        // SAFETY: main thread (Slint's callbacks and timers run on it).
        let Some(frame_view) = (unsafe { content.superview() }) else { return };
        let flipped = frame_view.isFlipped();
        let f = content.frame();
        let (x, y, w, h) = (f.origin.x, f.origin.y, f.size.width, f.size.height);
        let sidebar = regions.sidebar_width.clamp(0.0, w);
        let toolbar = regions.toolbar_height.clamp(0.0, h);
        let bar = regions.bar_height.clamp(0.0, h);
        // Bands at the top / bottom edge in the frame view's coordinates, and the
        // autoresizing margin that keeps them there.
        let top = |height: f64| if flipped { y } else { y + h - height };
        let bottom = |height: f64| if flipped { y + h - height } else { y };
        let (pin_top, pin_bottom) = if flipped {
            (NSAutoresizingMaskOptions::ViewMaxYMargin, NSAutoresizingMaskOptions::ViewMinYMargin)
        } else {
            (NSAutoresizingMaskOptions::ViewMinYMargin, NSAutoresizingMaskOptions::ViewMaxYMargin)
        };
        let width = NSAutoresizingMaskOptions::ViewWidthSizable;
        let height = NSAutoresizingMaskOptions::ViewHeightSizable;
        let frames = [
            (rect(x, y, w, h), width | height),
            (rect(x, y, sidebar, h), height | NSAutoresizingMaskOptions::ViewMaxXMargin),
            (rect(x + sidebar, top(toolbar), w - sidebar, toolbar), width | pin_top),
            (rect(x, bottom(bar), w, bar), width | pin_bottom),
        ];
        for (view, (frame, mask)) in self.views.iter().zip(frames) {
            place(view, frame, mask);
        }
    }
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w.max(0.0), h.max(0.0)))
}

fn place(view: &NSView, frame: NSRect, mask: NSAutoresizingMaskOptions) {
    view.setAutoresizingMask(mask);
    view.setFrame(frame);
    view.setHidden(frame.size.width <= 0.0 || frame.size.height <= 0.0);
}
