//! Cards' play buttons and the playlist menu's Delete, on the real pages with a simulated
//! player behind them. Headless: pointer events go to the Slint window only.

use i_slint_backend_testing::ElementHandle;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::LogicalPosition;

use super::*;
use crate::controller::SimBackend;
use crate::playback::Status;
use crate::Card;

struct Rig {
    ui: AppWindow,
    nav: Navigator,
    player: Controller,
}

const A: i64 = 100;
const B: i64 = 101;

/// The sample library on the Playlists page. A and B start with the same track.
fn rig(edit: impl FnOnce(&mut model::Library)) -> Rig {
    use crate::model::{EmbeddedSample, LibrarySource};
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.set_menu_bar_visible(false);
    ui.window().set_size(slint::LogicalSize::new(1200.0, 800.0));
    let mut lib = EmbeddedSample.load().unwrap();
    let a = lib.playlists.iter().find(|p| p.id == A).unwrap().track_ids.clone();
    lib.playlists.iter_mut().find(|p| p.id == B).unwrap().track_ids = a;
    edit(&mut lib);
    let lib = lib.prepare();
    let durations = lib.all_tracks().map(|t| (t.id, t.duration_ms as f64 / 1000.0)).collect();
    let state = Rc::new(RefCell::new(State {
        picked: Vec::new(),
        selected: Default::default(),
        liked: Default::default(),
        reposted: Default::default(),
        current: None,
        playing: false,
        audio: Default::default(),
        queue: Vec::new(),
        np_liked: false,
        wave: Vec::new(),
        lib,
        view: Vec::new(),
        sort: 0,
        filter: String::new(),
        likes: Default::default(),
    }));
    state.borrow_mut().rebuild_view();
    let refresh: Rc<dyn Fn(usize)> = Rc::new(|_| {});
    let nav = Navigator::new(&ui, state.clone(), refresh.clone(), None, true);
    let view = crate::BarView { state, refresh_row: refresh, pages: nav.clone() };
    let player =
        Controller::new(Transport::new(Vec::new(), None), Box::new(SimBackend::new(durations)), Box::new(view), &ui);
    nav.attach(player.clone(), |_| {});
    nav.install();
    nav.start_on(Section::Playlists);
    nav.show();
    ui.show().unwrap();
    settle();
    Rig { ui, nav, player }
}

fn settle() {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(100));
}

impl Rig {
    /// (current, playing) of the card with this key.
    fn card(&self, key: &str) -> (bool, bool) {
        let g = self.ui.global::<crate::Pages>();
        let shelves = g.get_shelves();
        let mut cards: Vec<Card> = shelves.iter().flat_map(|s| s.cards.iter().collect::<Vec<_>>()).collect();
        cards.extend(g.get_cards().iter());
        let c = cards.into_iter().find(|c| c.key == key).unwrap_or_else(|| panic!("no card {key}"));
        (c.current, c.playing)
    }

    fn list(&self, id: i64) -> (bool, bool) {
        self.card(&format!("playlist:{id}"))
    }

    fn press(&self, id: i64) {
        self.nav.play_card(&format!("playlist:{id}"));
    }

    fn go(&self, section: Section) {
        self.nav.0.inner.borrow_mut().router.select(section);
        self.nav.show();
    }

    fn track(&self) -> Option<i64> {
        self.nav.0.state.borrow().current
    }

    fn act(&self, f: impl FnOnce(&mut Transport) -> Vec<crate::playback::Effect>) {
        self.player.act(f);
    }
}

const OFF: (bool, bool) = (false, false);
const PAUSED: (bool, bool) = (true, false);
const PLAYING: (bool, bool) = (true, true);

#[test]
fn a_cards_button_toggles_its_own_queue_and_starts_another() {
    let r = rig(|_| {});
    assert_eq!((r.list(A), r.list(B)), (OFF, OFF));
    r.press(A);
    assert_eq!((r.list(A), r.list(B)), (PLAYING, OFF));

    // Later in the queue: pause and resume keep the song and the place in it.
    r.act(|t| t.next());
    r.act(|t| t.seek_by(5.0));
    let song = r.track();
    r.press(A);
    assert_eq!((r.list(A), r.track()), (PAUSED, song));
    r.press(A);
    assert_eq!((r.list(A), r.track()), (PLAYING, song));
    r.act(|t| {
        assert!(t.position >= 5.0, "resumed where it was, not restarted");
        vec![]
    });
    // The bar's pause reaches the card too.
    r.act(|t| t.toggle_play());
    assert_eq!(r.list(A), PAUSED);
    r.act(|t| t.toggle_play());

    // Play Next leaves the queue's source alone, also while that track plays.
    let t = r.nav.0.state.borrow().lib.tracks[5].clone();
    let queued = t.id;
    r.nav.enqueue(vec![t], true);
    r.act(|t| t.next());
    assert_eq!((r.list(A), r.track()), (PLAYING, Some(queued)));

    // Another list replaces it.
    r.press(B);
    assert_eq!((r.list(A), r.list(B)), (OFF, PLAYING));
    r.nav.play_likes(Some(0), None);
    assert_eq!((r.list(A), r.list(B)), (OFF, OFF));
}

/// Both lists start with the track that plays, so nothing but the queue's source changes.
#[test]
fn two_playlists_with_the_playing_track_dont_both_show_it() {
    let r = rig(|_| {});
    r.press(A);
    let song = r.track();
    r.press(B);
    assert_eq!(r.track(), song);
    assert_eq!((r.list(A), r.list(B)), (OFF, PLAYING));
}

#[test]
fn the_end_of_the_queue_shows_play_and_starts_over() {
    let r = rig(|_| {});
    r.press(A);
    let first = r.track();
    r.act(|t| t.next());
    r.act(|t| {
        t.autoplay = false;
        t.clear_up_next();
        let id = t.current_id().unwrap();
        t.on_event(&swiftcloud_core::PlayerEvent::Ended { track_id: id })
    });
    assert_eq!(r.list(A), PAUSED);
    r.press(A);
    assert_eq!((r.list(A), r.track()), (PLAYING, first));
}

/// Autoplay's similar tracks join the queue that ended: it is still that list's queue.
#[test]
fn autoplay_continues_the_lists_queue() {
    let r = rig(|_| {});
    r.press(A);
    let more = r.nav.0.state.borrow().lib.tracks[5].clone();
    let items = queue_items(std::slice::from_ref(&more));
    let next = more.id;
    r.nav.0.state.borrow_mut().queue.push(more);
    r.act(|t| {
        t.clear_up_next();
        let id = t.current_id().unwrap();
        t.on_event(&swiftcloud_core::PlayerEvent::Ended { track_id: id });
        t.finish_related(id, items)
    });
    assert_eq!((r.list(A), r.track()), (PLAYING, Some(next)));
}

#[test]
fn a_failed_track_is_retried_not_started_over() {
    let r = rig(|_| {});
    r.press(A);
    r.act(|t| t.next());
    r.act(|t| {
        t.status = Status::Failed;
        vec![]
    });
    let song = r.track();
    r.press(A);
    assert_eq!((r.list(A), r.track()), (PLAYING, song));
}

#[test]
fn rows_shuffle_and_the_header_of_the_page_belong_to_the_card() {
    let r = rig(|_| {});
    r.nav.open(&format!("playlist:{A}"));
    r.nav.play_list("main", Some(2), None);
    let song = r.track();
    let hero = || r.ui.global::<crate::Pages>().get_hero();
    assert!(hero().playing);
    // The header's Play pauses and resumes; Shuffle starts again.
    r.nav.action("play-all");
    assert!(hero().current && !hero().playing && r.track() == song);
    r.nav.action("play-all");
    assert!(hero().playing && r.track() == song);
    r.nav.action("shuffle");
    assert!(hero().playing);
    r.go(Section::Playlists);
    assert_eq!((r.list(A), r.list(B)), (PLAYING, OFF));
}

fn restored(context: &str) {
    let r = rig(|_| {});
    r.press(A);
    r.act(|t| t.next());
    r.act(|t| t.toggle_play());
    r.nav.restore(Some((context, "Road Trip")), None);
    r.nav.show();
    let song = r.track();
    assert_eq!((r.list(A), r.list(B)), (PAUSED, OFF));
    r.press(A);
    assert_eq!((r.list(A), r.track()), (PLAYING, song));
}

#[test]
fn a_restored_queue_marks_its_card_and_resumes() {
    restored("playlist:100");
}

#[test]
fn so_does_one_the_mac_app_saved() {
    restored("soundcloud:playlists:100");
}

#[test]
fn a_system_mix_is_found_by_its_urn() {
    let urn = "soundcloud:system-playlists:weekly:1";
    let r = rig(|lib| lib.catalog_playlists.iter_mut().find(|p| p.id == 300).unwrap().urn = Some(urn.into()));
    let st = r.nav.0.state.borrow();
    assert!(build::plays_from(urn, &st, "playlist:300"));
    assert!(!build::plays_from(urn, &st, "playlist:301"));
    assert!(!build::plays_from("", &st, "playlist:300"));
}

/// Starting a card on Home rebuilds it (Jump Back In): the card under the pointer stays, so
/// a second press without moving the pointer arrives.
#[test]
fn pressing_twice_on_home_without_moving_pauses() {
    let r = rig(|lib| {
        lib.home = Default::default();
        lib.history.clear();
        lib.playlists.truncate(2);
    });
    r.go(Section::Home);
    settle();
    let el = ElementHandle::find_by_element_id(&r.ui, "CardView::art").next().expect("a card");
    let (p, size) = (el.absolute_position(), el.size());
    let position = LogicalPosition::new(p.x + size.width - 28.0, p.y + size.width - 28.0);
    let press = || {
        r.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        r.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    };
    r.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    settle();
    press();
    assert_eq!(r.list(A), PLAYING);
    let song = r.track();
    let model = || r.ui.global::<crate::Pages>().get_shelves().row_data(0).unwrap().cards;
    let before = model();
    // What the play's history entry does, without Jump Back In's tiles appearing above.
    r.nav.0.inner.borrow_mut().history.clear();
    r.nav.show();
    assert!(model() == before, "the rebuild keeps the cards' model");
    settle();
    assert!(ElementHandle::find_by_element_id(&r.ui, "CardView::art").count() > 0);
    press();
    assert_eq!((r.list(A), r.track()), (PAUSED, song));
}

#[test]
fn track_cards_and_tiles_toggle_whichever_list_their_track_plays_from() {
    let r = rig(|lib| lib.history = vec![2010]);
    r.go(Section::Home);
    r.press(A);
    assert_eq!(r.track(), Some(2010));
    let key = "track:2010";
    assert_eq!(r.card(key), PLAYING);
    r.nav.play_card(key);
    assert_eq!((r.card(key), r.list(A), r.track()), (PAUSED, PAUSED, Some(2010)));
    r.nav.play_tile("side", 0);
    assert_eq!((r.card(key), r.list(A)), (PLAYING, PLAYING), "the playlist is still the queue's source");
}

// ------------------------------------------------------------------ Delete Playlist…

const DELETE: &str = "Delete Playlist…";

/// The entries of the menu and the index of the red one.
fn menu(r: &Rig, kind: &str, key: &str, index: i32) -> (Vec<String>, i32) {
    r.nav.context_prepare(kind, key, index);
    let g = r.ui.global::<crate::Pages>();
    (g.get_context_entries().iter().map(|s| s.to_string()).collect(), g.get_context_destructive())
}

#[test]
fn delete_is_offered_for_own_playlists_only_and_shown_red() {
    let r = rig(|lib| {
        // A row that names no owner and isn't in the library, and a stray part of an own one.
        let stray = model::Playlist { owner: None, system: false, ..lib.catalog_playlists[0].clone() };
        lib.catalog_playlists.push(model::Playlist { id: 900, ..stray.clone() });
        let title = "Road Trip (2 of 2 - UBC)".to_string();
        lib.catalog_playlists.push(model::Playlist { id: 901, owner: Some(10), title, ..stray });
    });
    for p in [A, B, 112] {
        let (entries, red) = menu(&r, "card", &format!("playlist:{p}"), 0);
        // 112 is an album.
        let label = if p == 112 { "Delete Album…" } else { DELETE };
        assert_eq!(entries[entries.len() - 2..], ["-", label], "{p}");
        assert_eq!(red as usize, entries.len() - 1);
    }
    for p in [200, 300, 303, 900, 901] {
        let (entries, red) = menu(&r, "card", &format!("playlist:{p}"), 0);
        assert!(!entries.is_empty() && entries.iter().all(|e| !e.starts_with("Delete")), "{p}");
        assert_eq!(red, -1);
    }
    let row = r.nav.0.inner.borrow().sidebar_map.iter().position(|s| *s == Some(Section::Playlist(A))).unwrap();
    let (entries, red) = menu(&r, "sidebar", "", row as i32);
    assert_eq!((entries.last().unwrap().as_str(), red as usize), (DELETE, entries.len() - 1));
}

#[test]
fn delete_asks_and_leaves_other_pages_alone() {
    let r = rig(|_| {});
    let g = r.ui.global::<crate::Pages>();
    let page = || r.nav.0.inner.borrow().router.page();
    // Without an account the pick only says so: no dialog.
    let (entries, _) = menu(&r, "card", &format!("playlist:{A}"), 0);
    r.nav.context_activated(entries.len() - 1);
    assert!(r.nav.0.inner.borrow().dialog.is_none());

    // What it does with one: the confirmation of that playlist, whatever page is open.
    r.nav.ask_delete(B);
    assert_eq!(g.get_sheet(), 5);
    assert_eq!(g.get_dialog_title(), "Delete “Focus”?");
    assert!(g.get_dialog_destructive());
    assert!(matches!(r.nav.0.inner.borrow().dialog, Some(dialogs::Dialog::Delete { id: B, .. })));
    assert_eq!(page(), Page::Root(Section::Playlists));
    // Someone else's playlist is never asked about.
    r.nav.sheet(0);
    r.nav.0.inner.borrow_mut().dialog = None;
    r.nav.ask_delete(200);
    assert!(r.nav.0.inner.borrow().dialog.is_none() && g.get_sheet() == 0);

    // Deleted from a card: this page stays. Deleted while open: its page is left.
    r.nav.open(&format!("playlist:{A}"));
    r.nav.playlist_gone(B);
    assert_eq!(page(), Page::Pushed(Route::Playlist(A)));
    r.nav.playlist_gone(A);
    assert_eq!(page(), Page::Root(Section::Playlists));
}
