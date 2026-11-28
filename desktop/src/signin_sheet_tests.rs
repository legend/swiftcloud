//! The sign-in and account sheets' small interactions: the token help popover, the sheet
//! pop, and the account rows' trailing icons.
//!
//! A headless window with a mocked clock and pointer / key events dispatched to the Slint
//! window, so nothing touches the real pointer or keyboard.

use i_slint_backend_testing::ElementHandle;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, ModelRc, SharedString, VecModel};

use crate::{AccountRow, AppWindow, Pages};

fn wait(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(ms));
}

fn window() -> AppWindow {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.set_menu_bar_visible(false);
    ui.window().set_size(slint::LogicalSize::new(1200.0, 800.0));
    ui.show().unwrap();
    wait(100);
    ui
}

fn move_to(ui: &AppWindow, (x, y): (f32, f32)) {
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
}

fn click(ui: &AppWindow, (x, y): (f32, f32)) {
    let position = LogicalPosition::new(x, y);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
}

fn press(ui: &AppWindow, key: Key) {
    let text = SharedString::from(key);
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text });
}

/// Centre of the first element with this accessible label, in window coordinates.
fn centre(ui: &AppWindow, label: &str) -> (f32, f32) {
    let el = ElementHandle::find_by_accessible_label(ui, label).next().unwrap_or_else(|| panic!("no {label}"));
    let (p, s) = (el.absolute_position(), el.size());
    (p.x + s.width / 2.0, p.y + s.height / 2.0)
}

fn has(ui: &AppWindow, label: &str) -> bool {
    ElementHandle::find_by_accessible_label(ui, label).next().is_some()
}

#[test]
fn the_token_help_opens_under_its_question_mark_and_closes_on_escape_or_a_click_outside() {
    let ui = window();
    let pages = ui.global::<Pages>();
    pages.set_sheet(1);
    wait(200);
    let help = centre(&ui, "Where to find the token");
    assert!(!pages.get_menu_open());

    // Opens, and the sheet stays.
    click(&ui, help);
    wait(50);
    assert!(pages.get_menu_open(), "the popover is open");
    assert_eq!(pages.get_sheet(), 1);

    // Escape closes the popover only.
    press(&ui, Key::Escape);
    wait(50);
    assert!(!pages.get_menu_open(), "Escape closes the popover");
    assert_eq!(pages.get_sheet(), 1, "and not the sheet under it");

    // Again; a click outside it (on the sheet's own text) closes it and leaves the sheet.
    click(&ui, help);
    wait(50);
    assert!(pages.get_menu_open());
    click(&ui, (help.0, help.1 - 120.0));
    wait(50);
    assert!(!pages.get_menu_open(), "a click outside closes it");
    assert_eq!(pages.get_sheet(), 1, "the sheet stays");

    // A second Escape, with nothing open, closes the sheet as before.
    press(&ui, Key::Escape);
    wait(50);
    assert_eq!(pages.get_sheet(), 0);
}

fn row(name: &str, active: bool) -> AccountRow {
    AccountRow { username: name.into(), handle: name.into(), image: Default::default(), has_image: false, active }
}

#[test]
fn a_sheet_pops_in_quickly_and_goes_quickly() {
    let ui = window();
    let pages = ui.global::<Pages>();
    pages.set_accounts(ModelRc::new(VecModel::from(vec![row("b", true)])));
    assert!(!has(&ui, "Remove account"), "no sheet yet");
    pages.set_sheet(2);
    wait(20);
    assert!(has(&ui, "Remove account"), "the sheet is there from the first frames");
    wait(180);
    pages.set_sheet(0);
    wait(60);
    assert!(has(&ui, "Remove account"), "it is still leaving after 60 ms");
    wait(160);
    assert!(!has(&ui, "Remove account"), "gone within about 200 ms of the close");
}

/// Hovering a row is what reveals its buttons — the switch hint and Remove — and only
/// that row's (the current one has nothing to switch to). A row whose hover never lands
/// reads as "the buttons don't work", so this pins the hover itself.
#[test]
fn hovering_an_account_row_reveals_its_remove_button() {
    let ui = window();
    let pages = ui.global::<Pages>();
    pages.set_accounts(ModelRc::new(VecModel::from(vec![row("b", true), row("c", false)])));
    pages.set_sheet(2);
    wait(300);
    let remove = ElementHandle::find_by_accessible_label(&ui, "Remove account").collect::<Vec<_>>();
    assert_eq!(remove.len(), 2);
    let (p, s) = (remove[1].absolute_position(), remove[1].size());
    let centre = (p.x + s.width / 2.0, p.y + s.height / 2.0);
    assert_eq!(remove[1].computed_opacity(), 0.0, "hidden before the hover");
    move_to(&ui, centre);
    wait(200);
    assert_eq!(remove[1].computed_opacity(), 1.0, "the hover reveals Remove");
    // A switch attempt in flight takes the row's click (enabled: false; the headless
    // backend still delivers hover to it, the real one doesn't — so no opacity assert
    // here); when the attempt ends — failed, the toast said so — the hover has to land
    // again, which the window only hears through the account state.
    pages.set_switching(true);
    wait(50);
    pages.set_switching(false);
    move_to(&ui, (centre.0, centre.1 - 10.0));
    wait(50);
    move_to(&ui, centre);
    wait(200);
    assert_eq!(remove[1].computed_opacity(), 1.0, "the hover lands again once switching ends");
    // Moving off the row (onto the sheet's own text) hides them again.
    move_to(&ui, (centre.0, centre.1 - 120.0));
    wait(50);
    assert_eq!(remove[1].computed_opacity(), 0.0, "gone once the pointer leaves");
}
#[test]
fn an_account_rows_check_is_at_the_trailing_edge_with_the_remove_button_close_to_its_left() {
    let ui = window();
    let pages = ui.global::<Pages>();
    pages.set_accounts(ModelRc::new(VecModel::from(vec![row("b", true), row("c", false)])));
    pages.set_sheet(2);
    wait(300);
    let remove = ElementHandle::find_by_accessible_label(&ui, "Remove account").collect::<Vec<_>>();
    let check = ElementHandle::find_by_accessible_label(&ui, "Connected").next().expect("the check");
    assert_eq!(remove.len(), 2, "one remove slot per row");
    let (cp, cs) = (check.absolute_position(), check.size());
    let (rp, rs) = (remove[0].absolute_position(), remove[0].size());
    assert!(rp.x + rs.width <= cp.x, "Remove sits left of the check: {rp:?} {cp:?}");
    let gap = cp.x - (rp.x + rs.width);
    assert!((0.0..=8.0).contains(&gap), "the gap is small: {gap}");
    // The inactive row has no check: its remove button is at the trailing edge, where the
    // other row's check is.
    let (op, os) = (remove[1].absolute_position(), remove[1].size());
    assert!((op.x + os.width - (cp.x + cs.width)).abs() <= 4.0, "inactive row's button at the edge");
}

/// Where the help card is, in window coordinates: 300 wide, centred on the question mark's
/// centre `help`, a little below it (Slint puts a popup a few points lower than the
/// `y` asked for, so the tests keep clear of the top edge), as tall as its text plus the
/// padding. (An element's own position inside a popup is relative to the popup, so only
/// the size is read from it.)
fn help_card(ui: &AppWindow, help: (f32, f32)) -> (f32, f32, f32, f32) {
    let text = ElementHandle::find_by_element_type_name(ui, "StyledText").next().expect("the help text");
    let s = text.size();
    (help.0 - 150.0, help.1 + 16.0, 300.0, s.height + 32.0)
}

type Spot = Box<dyn Fn((f32, f32, f32, f32), (f32, f32)) -> (f32, f32)>;

/// Every press is tested against the popup's own rectangle, so that must be the card: a
/// popup left at 0x0 (a lone Rectangle child gives it no size) took clicks on the card for
/// clicks outside it, and closed the popover from the inside.
#[test]
fn the_token_help_stays_for_a_click_on_itself_and_closes_for_a_click_anywhere_else() {
    let ui = window();
    let pages = ui.global::<Pages>();
    let spots: Vec<(&str, Spot)> = vec![
        ("card centre", Box::new(|c, _| (c.0 + c.2 / 2.0, c.1 + c.3 / 2.0))),
        ("card top-left", Box::new(|c, _| (c.0 + 20.0, c.1 + 24.0))),
        ("card bottom-right", Box::new(|c, _| (c.0 + c.2 - 20.0, c.1 + c.3 - 4.0))),
        ("between the question mark and the card", Box::new(|c, _| (c.0 + c.2 / 2.0, c.1 - 6.0))),
        ("sheet text above", Box::new(|_, h| (h.0, h.1 - 120.0))),
        ("dimmed backdrop", Box::new(|_, _| (30.0, 400.0))),
        ("just right of the card", Box::new(|c, _| (c.0 + c.2 + 8.0, c.1 + c.3 / 2.0))),
        ("just left of the card", Box::new(|c, _| (c.0 - 8.0, c.1 + c.3 / 2.0))),
        ("just below the card", Box::new(|c, _| (c.0 + c.2 / 2.0, c.1 + c.3 + 16.0))),
    ];
    for (n, (name, at)) in spots.into_iter().enumerate() {
        if pages.get_menu_open() {
            press(&ui, Key::Escape);
            wait(50);
        }
        pages.set_sheet(0);
        wait(400);
        pages.set_sheet(1);
        wait(300);
        let help = centre(&ui, "Where to find the token");
        click(&ui, help);
        wait(50);
        assert!(pages.get_menu_open(), "{name}: opens");
        let card = help_card(&ui, help);
        // The pointer travels there first, as a real one does.
        let to = at(card, help);
        ui.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(to.0, to.1) });
        wait(30);
        click(&ui, to);
        wait(50);
        let inside = n < 3;
        assert_eq!(pages.get_menu_open(), inside, "{name} at {to:?}, card {card:?}");
        assert_eq!(pages.get_sheet(), 1, "{name}: the sheet stays");
    }
}

/// Every visible text: a `Text`'s accessible label defaults to its `text`; the Markdown
/// `StyledText` (the token help's) has none, so its value is read (the help sets it).
fn texts(ui: &AppWindow) -> Vec<String> {
    ElementHandle::find_by_element_type_name(ui, "Text")
        .chain(ElementHandle::find_by_element_type_name(ui, "StyledText"))
        .filter_map(|el| Some(el.accessible_label().or_else(|| el.accessible_value())?.to_string()))
        .collect()
}

/// While a way in is working (a browser import, a token check, the official connect's
/// wait), the sheet covers itself with the progress card: what would otherwise look like
/// nothing is happening. The wording follows the step.
#[test]
fn the_sign_in_sheet_says_what_it_is_doing_while_it_works() {
    let ui = window();
    let pages = ui.global::<Pages>();
    pages.set_sheet(1);
    wait(300);
    assert!(!has(&ui, "Signing-in progress"), "idle: no cover");
    let all = texts(&ui);
    assert!(!all.iter().any(|t| t.contains("Checking your SoundCloud")), "idle: no checking text");

    // A browser import: "checking", named as the step it is.
    pages.set_browser_busy(0);
    wait(100);
    assert!(has(&ui, "Signing-in progress"), "the cover is up");
    assert!(texts(&ui).iter().any(|t| t.contains("Checking your SoundCloud")), "named");
    assert!(texts(&ui).iter().any(|t| t.contains("takes a few seconds")), "with the reassurance");
    pages.set_browser_busy(-1);
    wait(100);
    assert!(!has(&ui, "Signing-in progress"), "gone when the step ends");

    // The official connect's browser wait: "waiting", and it says what to do.
    pages.set_official_connecting(true);
    wait(100);
    assert!(has(&ui, "Signing-in progress"), "up for the connect too");
    assert!(texts(&ui).iter().any(|t| t.contains("Waiting for SoundCloud")), "named");
    assert!(texts(&ui).iter().any(|t| t.contains("Authorize SwiftCloud there")), "with the instruction");
    pages.set_official_connecting(false);
    wait(100);
    assert!(!has(&ui, "Signing-in progress"), "gone again");

    // The quiet pass reads the browsers first: it gets its own line, or the click would
    // look dead for the seconds the reads take.
    pages.set_official_reading(true);
    wait(100);
    assert!(has(&ui, "Signing-in progress"), "the quiet pass covers too");
    assert!(texts(&ui).iter().any(|t| t.contains("Reading your browsers")), "named");
    assert!(texts(&ui).iter().any(|t| t.contains("Looking through your browsers")), "with what it does");
    pages.set_official_reading(false);
    wait(100);
    assert!(!has(&ui, "Signing-in progress"), "gone when the reads end");
}

/// A pasted token's check covers the sheet the same way (token-busy).
#[test]
fn a_token_check_covers_the_sign_in_sheet_too() {
    let ui = window();
    let pages = ui.global::<Pages>();
    pages.set_sheet(1);
    wait(300);
    pages.set_token_busy(true);
    wait(100);
    assert!(has(&ui, "Signing-in progress"), "the cover is up");
    assert!(texts(&ui).iter().any(|t| t.contains("Checking your SoundCloud")), "named");
    pages.set_token_busy(false);
    wait(100);
    assert!(!has(&ui, "Signing-in progress"));
}

/// The working step sits in the middle of the room the card leaves between its header
/// and Cancel — not pushed down onto the button (the card is taller than the step, and
/// the spare height went all above it).
#[test]
fn the_working_step_is_centred_between_the_header_and_cancel() {
    let ui = window();
    let pages = ui.global::<Pages>();
    pages.set_sheet(1);
    wait(300);
    pages.set_official_connecting(true);
    wait(300);
    let span = |label: &str| {
        let el = ElementHandle::find_by_accessible_label(&ui, label).next().unwrap_or_else(|| panic!("no {label}"));
        (el.absolute_position().y, el.absolute_position().y + el.size().height)
    };
    // The subtitle under the title: the sign-in one, or the add-an-account one.
    let header_bottom = [
        "Two parts: authorize SwiftCloud for likes, follows and comments, and sync your library.",
        "Sign in with the other account's session. Yours stays in the switcher.",
    ]
    .into_iter()
    .find(|t| has(&ui, t))
    .map(|t| span(t).1)
    .expect("the header's subtitle");
    let (step_top, step_bottom) = span("Signing-in progress");
    let (cancel_top, _) = span("Cancel");
    let (above, below) = (step_top - header_bottom, cancel_top - step_bottom);
    assert!(above > 40.0 && below > 40.0, "the step has room on both sides ({above} above, {below} below)");
    assert!((above - below).abs() <= 2.0, "centred: {above} above, {below} below");
}
