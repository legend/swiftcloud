//! Files dragged from the file manager onto the window (winit's hovered / dropped file
//! events: macOS, Windows and X11; winit has none on Wayland, where the page's Add
//! Folder button stays the way in). `focus.rs` owns the window's single winit event filter
//! and passes every event here; the pages decide what a drop means (`pages/library.rs`:
//! a folder dropped on Local Files is imported, `LocalFilesView.dropDestination`).

use std::cell::RefCell;
use std::path::PathBuf;

use slint::winit_030::winit::event::WindowEvent;

/// One step of a drag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Drop {
    /// A file or folder is over the window.
    Hover(PathBuf),
    /// It left again, or the drag was cancelled.
    Cancel,
    Dropped(PathBuf),
}

type Handler = Box<dyn Fn(Drop)>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
}

/// The UI thread's receiver of drops.
pub fn install(handler: impl Fn(Drop) + 'static) {
    HANDLER.with(|h| *h.borrow_mut() = Some(Box::new(handler)));
}

/// What a window event means to a drag, if anything.
pub fn classify(event: &WindowEvent) -> Option<Drop> {
    match event {
        WindowEvent::HoveredFile(p) => Some(Drop::Hover(p.clone())),
        WindowEvent::HoveredFileCancelled => Some(Drop::Cancel),
        WindowEvent::DroppedFile(p) => Some(Drop::Dropped(p.clone())),
        _ => None,
    }
}

/// Called with every window event; the event itself still goes on to Slint.
pub fn handle(event: &WindowEvent) {
    if let Some(drop) = classify(event) {
        HANDLER.with(|h| {
            if let Some(f) = &*h.borrow() {
                f(drop);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn drag_events_reach_the_handler_in_order() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let log = seen.clone();
        install(move |d| log.borrow_mut().push(d));
        let dir = PathBuf::from("/music");
        handle(&WindowEvent::HoveredFile(dir.clone()));
        handle(&WindowEvent::Focused(true)); // not a drag
        handle(&WindowEvent::HoveredFileCancelled);
        handle(&WindowEvent::DroppedFile(dir.clone()));
        assert_eq!(*seen.borrow(), [Drop::Hover(dir.clone()), Drop::Cancel, Drop::Dropped(dir)]);
    }
}
