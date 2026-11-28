//! Windows's backdrop: DWM's acrylic lies behind the whole window, as macOS's window
//! background material lies behind the scene (`src/materials.rs`). The window is
//! transparent where nothing paints it — the sidebar column, whose wash in `look.slint`
//! tints the blur the way the Mac's sidebar material is tinted — and the detail column
//! paints the page colour itself (`ui/app.slint`). The backdrop is Windows 11 22H2's
//! system backdrop (`DwmSetWindowAttribute`); on older Windows, in parity runs and with
//! `SWIFTCLOUD_NO_BACKDROP` set, the measured colours stay (as on Linux).

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::WinitWindowAccessor;
use slint::ComponentHandle;
use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWM_SYSTEMBACKDROP_TYPE,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows::Win32::UI::Controls::MARGINS;

use crate::{AppWindow, Look};

/// The first Windows whose DWM draws the system backdrop (22H2).
const FIRST_BACKDROP_BUILD: u32 = 22621;

/// Turns the backdrop on (the scene then leaves the sidebar clear for it) when this
/// Windows can draw one and nothing says not to. Called before the window exists: the
/// root's transparency is decided at its creation.
pub fn prepare(ui: &AppWindow, parity: bool) {
    if parity || std::env::var_os("SWIFTCLOUD_NO_BACKDROP").is_some() || !build_supports_backdrop() {
        return;
    }
    ui.global::<Look>().set_backdrop(true);
}

/// Puts the backdrop behind the window, once the native window exists (right after
/// `show` it may not): `Some` when DWM answered, `None` while the window is still coming.
fn install_once(window: &slint::Window) -> Option<bool> {
    let hwnd = hwnd(window)?;
    unsafe {
        // Sheet of glass: the backdrop composites over the whole client area.
        let _ = DwmExtendFrameIntoClientArea(
            hwnd,
            &MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 },
        );
        Some(
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &DWMSBT_TRANSIENTWINDOW as *const DWM_SYSTEMBACKDROP_TYPE as *const _,
                std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
            )
            .is_ok(),
        )
    }
}

/// Installs the backdrop as soon as the window is up (macOS's `setup_window` retry), and
/// reverts to the measured colours if this Windows turns out not to draw one. The timer
/// must be kept alive; it stops itself once that is settled (a timer left running wakes
/// the process 60 times a second for its whole life).
pub fn install(ui: &AppWindow) -> std::rc::Rc<slint::Timer> {
    let weak = ui.as_weak();
    let t = std::rc::Rc::new(slint::Timer::default());
    let this = std::rc::Rc::downgrade(&t);
    let tries = std::cell::Cell::new(0);
    t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(16), move || {
        let Some(ui) = weak.upgrade() else { return };
        let done = match install_once(ui.window()) {
            Some(true) => true,
            Some(false) => {
                ui.global::<Look>().set_backdrop(false);
                true
            }
            None => {
                tries.set(tries.get() + 1);
                // Two seconds without a window: give up, the wash would show nothing.
                let give_up = tries.get() > 125;
                if give_up {
                    ui.global::<Look>().set_backdrop(false);
                }
                give_up
            }
        };
        if done {
            if let Some(t) = this.upgrade() {
                t.stop();
            }
        }
    });
    t
}

fn hwnd(window: &slint::Window) -> Option<HWND> {
    window
        .with_winit_window(|w| {
            let handle = w.window_handle().ok()?;
            match handle.as_raw() {
                RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *const core::ffi::c_void as *mut _)),
                _ => None,
            }
        })
        .flatten()
}

/// Windows 11 22H2 and later: the registry's build number. Unknown (the read failed):
/// keep the measured colours.
fn build_supports_backdrop() -> bool {
    unsafe {
        let mut buf = [0u16; 16];
        let mut len = (buf.len() * 2) as u32;
        if RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
        .is_err()
        {
            return false;
        }
        let n = (len as usize / 2).saturating_sub(1).min(buf.len());
        String::from_utf16_lossy(&buf[..n]).trim().parse::<u32>().is_ok_and(|build| build >= FIRST_BACKDROP_BUILD)
    }
}
