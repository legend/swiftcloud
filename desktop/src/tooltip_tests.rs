//! Hover tooltips (ui/tooltip.slint): when they appear, what they say, when they go.
//!
//! A headless window with a mocked clock and pointer events dispatched to the window
//! (nothing touches the real pointer): the player bar's play button stands in for every
//! `TipTouch`, which all share the one component.

use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition};

use crate::{AppWindow, Tip};

/// The play button of the bar in a 1200 x 800 window (measured in the parity capture).
const PLAY: (f32, f32) = (625.0, 750.0);
/// The mute button's neighbour with another text, further right.
const NEXT: (f32, f32) = (675.0, 750.0);

/// Time passes (the mocked clock moves; timers and animations follow).
fn wait(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(ms));
}

fn at(ui: &AppWindow, (x, y): (f32, f32)) {
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
}

#[test]
fn a_tip_waits_for_the_pointer_to_rest_and_goes_when_it_leaves_or_presses() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1200.0, 800.0));
    ui.show().unwrap();
    let tip = ui.global::<Tip>();
    let nexts = std::rc::Rc::new(std::cell::Cell::new(0));
    ui.on_player_next({
        let nexts = nexts.clone();
        move || nexts.set(nexts.get() + 1)
    });
    wait(100);

    // Resting on the button: nothing before the delay, the tip after it, next to the pointer.
    at(&ui, PLAY);
    wait(500);
    assert!(!tip.get_shown(), "0.5 s: too early");
    wait(300);
    assert!(tip.get_shown(), "0.8 s: shown");
    assert_eq!(tip.get_text(), "Play (Space)");
    assert_eq!((tip.get_at_x(), tip.get_at_y()), (PLAY.0, PLAY.1));

    // Leaving hides it.
    at(&ui, (300.0, 400.0));
    assert!(!tip.get_shown());
    assert!(tip.get_warm(), "the next tip comes quicker");

    // Warm: the neighbouring button's tip comes after a short delay, with its own text.
    at(&ui, NEXT);
    wait(60);
    assert!(!tip.get_shown());
    wait(100);
    assert!(tip.get_shown());
    assert!(tip.get_text().starts_with("Next ("), "{}", tip.get_text());

    // A press hides it, and it stays away until the pointer leaves and comes back.
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: LogicalPosition::new(NEXT.0, NEXT.1),
        button: PointerEventButton::Left,
    });
    assert!(!tip.get_shown());
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: LogicalPosition::new(NEXT.0, NEXT.1),
        button: PointerEventButton::Left,
    });
    assert_eq!(nexts.get(), 1, "the click still reaches the control");
    wait(2000);
    assert!(!tip.get_shown(), "a pressed control keeps quiet while the pointer stays");
    at(&ui, (300.0, 400.0));
    at(&ui, NEXT);
    wait(800); // the warm time ran out while it was quiet: the full delay
    assert!(tip.get_shown());

    // Cold again after a pause with no tip.
    at(&ui, (300.0, 400.0));
    wait(2000);
    assert!(!tip.get_warm());
    at(&ui, PLAY);
    wait(300);
    assert!(!tip.get_shown(), "a cold tip waits the full delay");
    wait(500);
    assert!(tip.get_shown());
}
