//! The system's accent and text-highlight colours, which the Mac app inherits wherever it
//! draws a stock control: the sidebar's selection and icons in a key window, menu and
//! suggestion highlights, default buttons, switches and progress bars, text selection.
//! (SoundCloud orange stays for what Theme.accent marks: playing, liked, primary.)
//!
//! macOS: `NSColor.controlAccentColor` / `selectedTextBackgroundColor` in the window's
//! appearance. Windows: `UISettings`' accent. Linux: the desktop portal's
//! `org.freedesktop.appearance accent-color`. Without an answer: the Mac app's Graphite
//! (the SoundCloud look): gray #8C8C8C/#989898; the selected-text highlight follows it.

/// 8-bit sRGB, alpha last.
pub type Rgba = [u8; 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Accent {
    /// `controlAccentColor`: the key sidebar's selection pill and icons, menu highlights,
    /// default buttons, switches.
    pub accent: Rgba,
    /// `selectedTextBackgroundColor`: selected text in a field.
    pub highlight: Rgba,
}

/// No system answer (Linux desktops without `accent-color`, Windows's WinRT missing):
/// the Mac app with the Graphite accent (the SoundCloud look): gray, per appearance.
/// (macOS never calls this: it always reads AppKit.)
pub fn fallback(dark: bool) -> Accent {
    Accent {
        accent: [0x8c, 0x8c, 0x8c, 0xff],
        highlight: if dark { [0x5a, 0x5a, 0x5a, 0xff] } else { [0xb8, 0xb8, 0xb8, 0xff] },
    }
}

/// Where no platform highlight is known: the accent, light enough to keep text readable
/// (Windows and GNOME select text in the accent colour).
fn highlight_from(accent: Rgba) -> Rgba {
    [accent[0], accent[1], accent[2], 0x66]
}

/// The system's colours for the given look, or None when the platform doesn't say.
pub fn system(dark: bool) -> Option<Accent> {
    platform::read(dark)
}

thread_local! {
    /// The last answer of the system, and the theme colour shown instead of it
    /// (Settings > Appearance). UI thread only, like everything that sets them.
    static SYSTEM: std::cell::Cell<Option<Accent>> = const { std::cell::Cell::new(None) };
    static OVERRIDE: std::cell::Cell<Option<Rgba>> = const { std::cell::Cell::new(None) };
}

/// Show `accent` wherever the system's is inherited, whatever the system says meanwhile;
/// None: the system's again (in a run that follows none, what the window had before).
pub fn set_override(ui: &crate::AppWindow, accent: Option<Rgba>) {
    use slint::ComponentHandle;
    if accent.is_none() && OVERRIDE.get().is_none() {
        return; // Nothing shown, nothing to take back: the window's own bindings stay.
    }
    let look = ui.global::<crate::Look>();
    if SYSTEM.get().is_none() {
        let rgba = |c: slint::Color| [c.red(), c.green(), c.blue(), c.alpha()];
        let now = (look.get_system_accent(), look.get_system_highlight());
        SYSTEM.set(Some(Accent { accent: rgba(now.0), highlight: rgba(now.1) }));
    }
    OVERRIDE.set(accent);
    show(ui);
}

pub fn to_slint(c: Rgba) -> slint::Color {
    slint::Color::from_argb_u8(c[3], c[0], c[1], c[2])
}

/// The system's colours, as just read.
pub fn apply(ui: &crate::AppWindow, a: Accent) {
    SYSTEM.set(Some(a));
    show(ui);
}

fn show(ui: &crate::AppWindow) {
    use slint::ComponentHandle;
    let chosen = OVERRIDE.get().map(|accent| Accent { accent, highlight: highlight_from(accent) });
    let Some(a) = chosen.or(SYSTEM.get()) else { return };
    let look = ui.global::<crate::Look>();
    let (accent, highlight) = (to_slint(a.accent), to_slint(a.highlight));
    if look.get_system_accent() != accent {
        look.set_system_accent(accent);
    }
    if look.get_system_highlight() != highlight {
        look.set_system_highlight(highlight);
    }
}

/// Keeps `Look.system-accent` / `system-highlight` on the system's while the app runs,
/// checked every 2 s (no change notification is portable, and reading is cheap). macOS
/// reads AppKit's colours on the UI thread, in the look the window shows; Windows and
/// Linux can block on WinRT / D-Bus, so they read on a thread of their own.
pub fn follow(ui: &crate::AppWindow, timer: &slint::Timer) {
    use slint::ComponentHandle;
    use std::time::Duration;
    #[cfg(target_os = "macos")]
    {
        let weak = ui.as_weak();
        let tick = move || {
            let Some(ui) = weak.upgrade() else { return };
            let dark = ui.global::<crate::Theme>().get_dark();
            apply(&ui, system(dark).unwrap_or_else(|| fallback(dark)));
        };
        tick.clone()();
        timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), tick);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = timer;
        let weak = ui.as_weak();
        let spawned = std::thread::Builder::new().name("swiftcloud-accent".into()).spawn(move || {
            let mut last: Option<Option<Accent>> = None;
            loop {
                let read = system(false);
                if last != Some(read) {
                    last = Some(read);
                    let weak = weak.clone();
                    let posted = slint::invoke_from_event_loop(move || {
                        let Some(ui) = weak.upgrade() else { return };
                        let dark = ui.global::<crate::Theme>().get_dark();
                        apply(&ui, read.unwrap_or_else(|| fallback(dark)));
                    });
                    if posted.is_err() {
                        return; // The event loop is gone.
                    }
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        });
        if let Err(e) = spawned {
            swiftcloud_core::diag!("[accent] not following the system accent: {e}");
        }
    }
}

/// A portal / WinRT channel in 0…1 to 8 bits (None outside the range: "unset").
#[cfg_attr(all(not(target_os = "macos"), not(test)), allow(dead_code))] // macOS reads it
fn unit_to_u8(v: f64) -> Option<u8> {
    (0.0..=1.0).contains(&v).then(|| (v * 255.0).round() as u8)
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{Accent, Rgba};
    use objc2_app_kit::{NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSColor, NSColorSpace};
    use std::cell::Cell;

    fn rgba(c: &NSColor) -> Option<Rgba> {
        let c = c.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
        let ch = |v: f64| super::unit_to_u8(v.clamp(0.0, 1.0));
        Some([ch(c.redComponent())?, ch(c.greenComponent())?, ch(c.blueComponent())?, ch(c.alphaComponent())?])
    }

    /// Dynamic system colours resolve against the current drawing appearance, so they're
    /// read inside the look the window shows (Graphite is #8C8C8C dark, #989898 light).
    pub fn read(dark: bool) -> Option<Accent> {
        let name = unsafe {
            if dark {
                NSAppearanceNameDarkAqua
            } else {
                NSAppearanceNameAqua
            }
        };
        let appearance = NSAppearance::appearanceNamed(name)?;
        let out = Cell::new(None);
        let block = block2::RcBlock::new(|| {
            out.set(
                rgba(&NSColor::controlAccentColor())
                    .zip(rgba(&NSColor::selectedTextBackgroundColor()))
                    .map(|(accent, highlight)| Accent { accent, highlight }),
            );
        });
        appearance.performAsCurrentDrawingAppearance(&block);
        out.get()
    }
}

#[cfg(windows)]
mod platform {
    use super::Accent;
    use windows::UI::ViewManagement::{UIColorType, UISettings};

    pub fn read(_dark: bool) -> Option<Accent> {
        let c = UISettings::new().ok()?.GetColorValue(UIColorType::Accent).ok()?;
        let accent = [c.R, c.G, c.B, 0xff];
        Some(Accent { accent, highlight: super::highlight_from(accent) })
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::Accent;
    use zbus::zvariant::{OwnedValue, Value};

    /// The settings portal's `accent-color` (ReadOne, falling back to the older Read):
    /// three doubles in 0…1, anything outside meaning the user set none.
    pub fn read(_dark: bool) -> Option<Accent> {
        let conn = zbus::blocking::Connection::session().ok()?;
        let key = ("org.freedesktop.appearance", "accent-color");
        let call = |method: &str| {
            conn.call_method(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.portal.Settings"),
                method,
                &key,
            )
            .ok()
            .and_then(|reply| reply.body().deserialize::<OwnedValue>().ok())
        };
        let value = call("ReadOne").or_else(|| call("Read"))?;
        rgb(value).map(|accent| Accent { accent, highlight: super::highlight_from(accent) })
    }

    /// `(ddd)`, or `Read`'s variant wrapped once more around it.
    fn rgb(value: OwnedValue) -> Option<super::Rgba> {
        let mut v: &Value = &value;
        while let Value::Value(inner) = v {
            v = inner;
        }
        let Value::Structure(s) = v else { return None };
        let f = s.fields();
        let ch = |i: usize| f.get(i).and_then(|v| f64::try_from(v).ok()).and_then(super::unit_to_u8);
        Some([ch(0)?, ch(1)?, ch(2)?, 0xff])
    }
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
mod platform {
    pub fn read(_dark: bool) -> Option<super::Accent> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_channels_outside_zero_to_one_mean_unset() {
        assert_eq!(unit_to_u8(0.0), Some(0));
        assert_eq!(unit_to_u8(1.0), Some(255));
        assert_eq!(unit_to_u8(0.5), Some(128));
        assert_eq!(unit_to_u8(-1.0), None);
        assert_eq!(unit_to_u8(1.5), None);
    }

    #[test]
    fn the_fallback_is_the_soundcloud_graphite() {
        assert_eq!(fallback(true).accent, [0x8c, 0x8c, 0x8c, 0xff]);
        assert_eq!(fallback(false).highlight, [0xb8, 0xb8, 0xb8, 0xff]);
        assert_eq!(to_slint(fallback(false).accent), slint::Color::from_rgb_u8(0x8c, 0x8c, 0x8c));
    }

    /// On the Mac the system answers in both looks (whatever the accent is set to).
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_reports_an_opaque_accent_in_both_looks() {
        for dark in [false, true] {
            let a = system(dark).expect("AppKit answers");
            assert_eq!(a.accent[3], 0xff);
        }
    }
}
