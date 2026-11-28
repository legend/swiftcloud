//! Keyboard focus for the window's shortcuts (the `keys` FocusScope in app.slint).
//!
//! Slint leaves a text field focused until something else takes the focus, and list
//! rows, buttons and the background never do: once the sidebar search (or the filter)
//! had been clicked, Space typed into it and the other shortcuts went nowhere until the
//! window lost and regained focus. Escape now hands the focus back, and so does every
//! mouse press: it is reset before Slint sees the press, so a press on a text field
//! focuses that field again, anywhere else the shortcuts keep it.

use slint::winit_030::winit::event::{ElementState, WindowEvent};
use slint::winit_030::winit::keyboard::{Key, NamedKey};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::ComponentHandle;

use crate::AppWindow;

pub fn install(ui: &AppWindow) {
    let weak = ui.as_weak();
    ui.window().on_winit_window_event(move |_, event| {
        crate::dropfiles::handle(event);
        let release = match event {
            WindowEvent::MouseInput { state: ElementState::Pressed, .. } => true,
            WindowEvent::KeyboardInput { event, .. } => {
                event.state == ElementState::Pressed && event.logical_key == Key::Named(NamedKey::Escape)
            }
            _ => false,
        };
        if release {
            if let Some(ui) = weak.upgrade() {
                ui.invoke_focus_shortcuts();
            }
        }
        EventResult::Propagate
    });
}
