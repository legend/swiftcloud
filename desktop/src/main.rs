// A release build on Windows is a GUI program: no console window opens behind it.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! SwiftCloud desktop (Slint): the sidebar's pages, their detail routes, the player
//! bar, Up Next and the sheets.
//!
//!   swiftcloud [--window 1200x800] [--dark] [--parity] [--sidebar medium|large]
//!               [--focused|--unfocused] [--native-materials|--no-native-materials]
//!               [--fixture PATH | --db PATH]
//!               [--engine|--no-engine] [--null-audio] [--token-file PATH] [--mpris|--no-mpris]
//!               [--api-base URL] [--downloads DIR] [--second-instance]
//!               [--open PAGE] [--play track:ID] [--state loading|empty|error] [--signed-out]
//!               [--handle-url swiftcloud://oauth/callback?…]
//!
//! --open (like the Mac app's -NCOpen): likes, home, feed, charts, search[:query], profile,
//! playlists, albums, following, history, unavailable, downloads, local, equalizer,
//! playlist:<i> (the i-th sidebar playlist, or a playlist id), track:<id>, user:<id>,
//! queue, nowplaying, signin, account, settings, welcome (the first launch's card). --state shows every page's loading / empty / error
//! state for screenshots.
//!
//! Data (`source.rs`): launched with nothing, the app opens the platform's own database
//! (Mac: ~/Library/Application Support/NativeCloud/db.sqlite, Linux: the XDG data
//! directory, Windows: %APPDATA%) in place, like the Mac app, and saves its queue,
//! equalizer, volume and settings there. Test and screenshot runs name their data:
//! --db PATH or SWIFTCLOUD_DB (`db.rs`: a scratch copy unless SWIFTCLOUD_DB_INPLACE=1)
//! or --fixture / --parity / --state / --signed-out (the JSON export / fake
//! sample, for parity screenshots); --second-instance works on a scratch copy of the
//! app database. A database plus a token turns on the engine's services (`services.rs`):
//! likes sync at launch, Search, Charts, Home, Feed and track comments from api-v2,
//! downloads (into --downloads DIR, a scratch folder for a scratch copy, else the folder
//! chosen in Settings or `Offline` next to the database, as the Mac app does).
//! --api-base URL points api-v2 at a mock (`swiftcloud-cli mock-api`).
//!
//! Account writes (`services.rs`, `pages/dialogs.rs`): likes, playlists, comments, and the
//! sign-in sheet (broker flow + pasted token; the token is kept in the database's kv
//! like the Mac app does). The browser comes back through `swiftcloud://` links:
//! `swiftcloud swiftcloud://oauth/callback?…` (also `--handle-url`) forwards one to
//! the running window (`signin.rs`).
//!
//! The look is the Mac app's: SF Pro text and the SF Symbol renders (the font is
//! embedded; the renders live in the repository's build/sf-symbols). A screenshot run
//! (--parity or SWIFTCLOUD_PARITY=1) is the same look on fixture data with the measured
//! colours, so the window can be compared pixel for pixel with the SwiftUI app.
//!
//! Playback: the player bar drives the Rust engine (swiftcloud-core) when it is enabled: by
//! --engine, --null-audio (a silent sink paced like a device, for machines without
//! audio) or a token (env SWIFTCLOUD_TOKEN or --token-file; never logged). Otherwise
//! the transport runs on a simulated clock, which keeps fixture mode and parity
//! screenshots free of network and audio.
//!
//! Native materials (macOS, `materials.rs`): the sidebar, toolbar, page and player bar are
//! the system's materials, as in the SwiftUI app, so they follow the wallpaper tint. On
//! unless parity mode (whose screenshots compare against the fixed measured colours) or
//! --no-native-materials; --native-materials forces them on. Elsewhere the measured colours.
//!
//! Media keys / Now Playing (`media.rs`; MPRIS on Linux): on by default, off in parity
//! mode (screenshot runs mustn't take the media keys from the user's player) unless
//! --mpris asks for it.

mod accent;
#[cfg(target_os = "macos")]
mod airplay;
mod appearance;
mod applinks;
mod art;
#[cfg(windows)]
mod backdrop;
#[cfg(test)]
mod badges_tests;
mod bench;
mod capture;
mod clearaudio_profile;
mod controller;
mod covers;
mod db;
mod discord;
#[cfg(target_os = "macos")]
mod dockmenu;
mod dropfiles;
#[cfg(test)]
mod edit_tests;
mod engine;
#[cfg(test)]
mod eq_drag_tests;
mod focus;
mod icons;
mod lastfm;
mod likes_state;
mod local_rows;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_media;
mod markdown;
#[cfg(target_os = "macos")]
mod materials;
mod media;
#[cfg(test)]
mod menu_tests;
mod model;
#[cfg(target_os = "linux")]
mod mpris;
mod nav;
mod nowinfo;
#[cfg(test)]
mod packaging_tests;
mod pages;
mod persist;
mod playback;
mod prefs;
#[cfg(test)]
mod profile_header_tests;
#[cfg(test)]
mod queue_panel_tests;
mod reachability;
mod reorder;
#[cfg(test)]
mod row_hover_tests;
mod scbot;
#[cfg(test)]
mod scrollbar_tests;
mod selection;
mod services;
mod signin;
#[cfg(test)]
mod signin_sheet_tests;
#[cfg(windows)]
mod smtc;
mod source;
mod storage;
mod system;
#[cfg(test)]
mod tooltip_tests;
mod track_view;
#[cfg(test)]
mod unavailable_tests;
mod updater;
#[cfg(test)]
mod updater_tests;
#[cfg(target_os = "macos")]
mod url_scheme;
mod virtual_rows;
#[cfg(test)]
mod welcome_tests;
mod window_keeper;
mod window_state;

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};

use model::{EmbeddedSample, FixtureSource, Library, LibrarySource};
use playback::{Repeat, Transport};
use swiftcloud_core::Output;

slint::include_modules!();

struct Options {
    width: f32,
    height: f32,
    /// --window WxH was given: it wins over the remembered frame (and a run with it leaves
    /// that frame alone).
    window_given: bool,
    /// --sidebar-width W: open with that sidebar width (200 to 320), for layout checks.
    sidebar_width: Option<f64>,
    /// Some(true): --dark, Some(false): --light, None: dark (the default; screenshot runs
    /// stay light, see `appearance`).
    dark: Option<bool>,
    parity: bool,
    sidebar_large: bool,
    focused: Option<bool>,
    /// Some(true): --native-materials, Some(false): --no-native-materials, None: on unless parity.
    native_materials: Option<bool>,
    fixture: Option<PathBuf>,
    /// --db: the app database (else SWIFTCLOUD_DB).
    db: Option<PathBuf>,
    calibrate: Option<PathBuf>,
    /// Some(true): --engine, Some(false): --no-engine, None: `engine::choose`.
    engine: Option<bool>,
    null_audio: bool,
    token_file: Option<PathBuf>,
    /// Some(true): --mpris, Some(false): --no-mpris, None: on unless parity.
    mpris: Option<bool>,
    open: Option<String>,
    /// --play track:ID (the Mac app's -NCDebugPlay): play that track as a row click would,
    /// and log the player's events as `[play] …` (checks a download plays from disk).
    play: Option<i64>,
    /// --show-tooltip X,Y,TEXT: a tooltip forced visible at a point of the window (hover
    /// can't be driven from a script, so this is how screenshots check its look).
    show_tooltip: Option<(f32, f32, String)>,
    state: Option<String>,
    signed_out: bool,
    /// --api-base: api-v2 on another host (a mock).
    api_base: Option<String>,
    /// --downloads: the downloads folder for the engine's download manager.
    downloads: Option<PathBuf>,
    /// --second-instance (the Mac app's -NCDebugSecondInstance): a test window next to
    /// the real app. It saves nothing and leaves the media keys alone.
    second_instance: bool,
    /// --bench-scroll SECS: scroll the open page by itself for that long and report the cost.
    bench_scroll: Option<f32>,
    /// --handle-url / a swiftcloud:// argument: hand it to the running window and exit.
    handle_url: Option<String>,
    /// Some(false): --no-menu-bar, Some(true): --menu-bar, None: shown where Slint draws it
    /// in the window, except in screenshot runs.
    menu_bar: Option<bool>,
    /// --hide-sidebar: open with the sidebar collapsed (for layout checks).
    hide_sidebar: bool,
}

/// Where the SF Symbol renders come from: the repository's `build/sf-symbols` (a run
/// from a checkout), else next to the executable (a bundle's `Contents/Resources/` on
/// macOS, the install directory on Windows; `SWIFTCLOUD_APPLE_GLYPHS=1
/// packaging/macos/bundle.sh`, the installers). Committed; Apple-only licence, private
/// repo only. The font is the embedded SF Pro (`desktop/assets/fonts`, same licence).
/// None only when neither exists: every icon falls to its Lucide stand-in.
fn apple_look(root: &std::path::Path) -> Option<PathBuf> {
    let repo = root.join("build/sf-symbols");
    if repo.join("manifest.json").is_file() {
        return Some(repo);
    }
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    [exe_dir.parent()?.join("Resources/sf-symbols"), exe_dir.join("sf-symbols")]
        .into_iter()
        .find(|dir| dir.join("manifest.json").is_file())
}

fn move_legacy_folders() {
    use swiftcloud_core::cache::{data_dirs_in, move_legacy_folder, FolderMove, PlatformDirs};
    let link_back = cfg!(target_os = "macos");
    let mut pairs: Vec<(PathBuf, PathBuf)> = data_dirs_in(&PlatformDirs::from_env()).into_iter().collect();
    if let Some(legacy) = storage::legacy_caches_root() {
        pairs.push((storage::caches_root(), legacy));
    }
    for (new, legacy) in pairs {
        match move_legacy_folder(&new, &legacy, link_back) {
            Ok(FolderMove::Moved { linked }) => {
                swiftcloud_core::diag!(
                    "[rename] moved {} to {}{}",
                    legacy.display(),
                    new.display(),
                    if linked { " (old path linked)" } else { "" }
                )
            }
            Ok(FolderMove::Nothing) => {}
            Err(e) => swiftcloud_core::diag!("[rename] couldn't move {} to {}: {e}", legacy.display(), new.display()),
        }
    }
}

fn repo_root() -> PathBuf {
    std::env::var_os("SWIFTCLOUD_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".."))
}

fn parse_args() -> Result<Options, String> {
    let mut o = Options {
        width: window_state::DEFAULT_SIZE.0 as f32,
        height: window_state::DEFAULT_SIZE.1 as f32,
        window_given: false,
        sidebar_width: None,
        dark: None,
        parity: std::env::var("SWIFTCLOUD_PARITY").is_ok_and(|v| v == "1"),
        sidebar_large: false,
        focused: None,
        native_materials: None,
        fixture: None,
        db: None,
        calibrate: None,
        engine: None,
        null_audio: false,
        token_file: None,
        mpris: None,
        open: None,
        play: None,
        show_tooltip: None,
        state: None,
        signed_out: false,
        api_base: None,
        downloads: None,
        second_instance: false,
        bench_scroll: None,
        handle_url: None,
        menu_bar: None,
        hide_sidebar: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--window" => {
                let v = args.next().ok_or("--window WxH")?;
                let (w, h) = v.split_once('x').ok_or("--window WxH")?;
                o.width = w.parse().map_err(|_| "--window WxH")?;
                o.height = h.parse().map_err(|_| "--window WxH")?;
                o.window_given = true;
            }
            "--sidebar-width" => {
                let v = args.next().ok_or("--sidebar-width POINTS")?;
                o.sidebar_width = Some(window_state::clamp_sidebar(v.parse().map_err(|_| "--sidebar-width POINTS")?));
            }
            "--dark" => o.dark = Some(true),
            "--light" => o.dark = Some(false),
            "--parity" => o.parity = true,
            "--sidebar" => {
                o.sidebar_large = match args.next().as_deref() {
                    Some("large") => true,
                    Some("medium") => false,
                    _ => return Err("--sidebar medium|large".into()),
                }
            }
            "--focused" => o.focused = Some(true),
            "--unfocused" => o.focused = Some(false),
            "--native-materials" => o.native_materials = Some(true),
            "--no-native-materials" => o.native_materials = Some(false),
            "--fixture" => o.fixture = Some(args.next().ok_or("--fixture PATH")?.into()),
            "--db" => o.db = Some(args.next().ok_or("--db PATH")?.into()),
            "--calibrate" => o.calibrate = Some(args.next().ok_or("--calibrate ROWS.json")?.into()),
            "--engine" => o.engine = Some(true),
            "--no-engine" => o.engine = Some(false),
            "--null-audio" => o.null_audio = true,
            "--token-file" => o.token_file = Some(args.next().ok_or("--token-file PATH")?.into()),
            "--mpris" => o.mpris = Some(true),
            "--no-mpris" => o.mpris = Some(false),
            "--open" => o.open = Some(args.next().ok_or("--open PAGE")?),
            "--play" => {
                let v = args.next().ok_or("--play track:ID")?;
                o.play = Some(v.strip_prefix("track:").and_then(|i| i.parse().ok()).ok_or("--play track:ID")?);
            }
            "--show-tooltip" => {
                let v = args.next().ok_or("--show-tooltip X,Y,TEXT")?;
                let mut parts = v.splitn(3, ',');
                let mut num = || parts.next().and_then(|n| n.trim().parse::<f32>().ok());
                match (num(), num(), parts.next()) {
                    (Some(x), Some(y), Some(text)) => o.show_tooltip = Some((x, y, text.to_string())),
                    _ => return Err("--show-tooltip X,Y,TEXT".into()),
                }
            }
            "--state" => {
                o.state = match args.next().as_deref() {
                    Some(s @ ("loading" | "empty" | "error")) => Some(s.to_string()),
                    _ => return Err("--state loading|empty|error".into()),
                }
            }
            "--signed-out" => o.signed_out = true,
            "--api-base" => o.api_base = Some(args.next().ok_or("--api-base URL")?),
            "--downloads" => o.downloads = Some(args.next().ok_or("--downloads DIR")?.into()),
            "--second-instance" => o.second_instance = true,
            "--bench-scroll" => {
                o.bench_scroll = Some(args.next().and_then(|v| v.parse().ok()).ok_or("--bench-scroll SECONDS")?)
            }
            "--menu-bar" => o.menu_bar = Some(true),
            "--no-menu-bar" => o.menu_bar = Some(false),
            "--hide-sidebar" => o.hide_sidebar = true,
            "--handle-url" => o.handle_url = Some(args.next().ok_or("--handle-url URL")?),
            url if signin::is_callback(url) || applinks::is_open_link(url) => o.handle_url = Some(url.to_string()),
            "-h" | "--help" => {
                println!("swiftcloud [--window WxH] [--sidebar-width 200..320] [--dark] [--parity] [--sidebar medium|large] [--focused|--unfocused] [--fixture PATH | --db PATH]");
                println!("            [--native-materials|--no-native-materials]");
                println!("            [--engine|--no-engine] [--null-audio] [--token-file PATH] [--mpris|--no-mpris]");
                println!("            [--open PAGE] [--play track:ID] [--state loading|empty|error] [--signed-out] [--api-base URL] [--downloads DIR]");
                println!("            [--second-instance] [--menu-bar|--no-menu-bar] [--hide-sidebar] [--bench-scroll SECONDS]");
                println!("            [--handle-url swiftcloud://oauth/callback?…]");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(o)
}

fn image_at(lib: &Library, rel: &Option<String>) -> (Image, bool) {
    image_sized(lib, rel, 38.0)
}

/// The image of `rel` for a view `side` points wide: a file in the fixture's folder, or
/// an image URL (`art.rs`: a placeholder while it is being read or fetched).
fn image_sized(lib: &Library, rel: &Option<String>, side: f32) -> (Image, bool) {
    match rel {
        Some(r) if art::is_remote(r) => art::cover(r, side),
        Some(r) => art::local(&lib.base, r),
        None => (Image::default(), false),
    }
}

struct State {
    lib: Library,
    picked: Vec<bool>,
    /// The selected rows of Liked Tracks as shown (`pages/selection.rs` owns them).
    selected: std::collections::BTreeSet<usize>,
    /// Liked track ids (every list's hearts, the bar's).
    liked: HashSet<i64>,
    /// Reposted track ids (the menus' Repost / Remove Repost, Now Playing's button).
    reposted: HashSet<i64>,
    /// The player's current track and whether it plays (the transport owns the rest).
    current: Option<i64>,
    playing: bool,
    /// Whether that track runs through the equalizer (the Equalizer page's status line).
    audio: pages::eq::Audio,
    /// The tracks of the transport's queue, in its item order (Liked Tracks at launch;
    /// a page's list once played from there).
    queue: Vec<model::Track>,
    np_liked: bool,
    /// Waveform samples of the bar's track (only the fixture's now-playing has them).
    wave: Vec<f32>,
    /// Liked Tracks as shown (`LikesView.shown`): the rows' indices into `lib.tracks`,
    /// sorted by `sort` (an index of `track_view::SORTS`, saved as `likes.sort`) and
    /// filtered by `filter`.
    view: Vec<usize>,
    sort: usize,
    filter: String,
    /// The likes sync (`LikesLibrary.isRefreshing` / `lastError` / `isLoaded`).
    likes: likes_state::LikesStatus,
}

impl State {
    /// Work out `view` again (the library, the sort or the filter changed).
    fn rebuild_view(&mut self) {
        self.view = track_view::view_indices(&self.lib.tracks, self.sort, &self.filter);
        self.selected.clear();
    }

    /// The rows of Liked Tracks, in the order they are shown.
    fn shown(&self) -> Vec<model::Track> {
        self.view.iter().filter_map(|&i| self.lib.tracks.get(i)).cloned().collect()
    }

    /// The `lib.tracks` index of row `row` of Liked Tracks.
    fn lib_index(&self, row: usize) -> Option<usize> {
        self.view.get(row).copied()
    }

    /// Where `lib.tracks[i]` is shown (None: filtered out).
    fn row_of(&self, i: usize) -> Option<usize> {
        self.view.iter().position(|&v| v == i)
    }
}

/// One row of Liked Tracks: `i` indexes `lib.tracks`, `row` is where it is shown (the
/// number column counts rows, and only the library's own order is numbered).
///
/// The cover isn't here: the rows ask for it as they scroll into view (`covers.rs`).
fn track_item(st: &State, i: usize, row: usize) -> TrackItem {
    let t = &st.lib.tracks[i];
    TrackItem {
        number: if st.sort == 0 { SharedString::from((row + 1).to_string()) } else { SharedString::default() },
        title: t.title.clone().into(),
        artist: t.artist.clone().into(),
        verified: t.verified,
        plays: t.plays_text.clone().or(t.plays.map(model::compact)).unwrap_or_default().into(),
        duration: model::time(t.duration_ms).into(),
        liked: st.liked.contains(&t.id),
        reposted: st.reposted.contains(&t.id),
        downloaded: t.downloaded,
        picked: st.picked[i],
        current: st.current == Some(t.id),
        playing: st.current == Some(t.id) && st.playing,
        snippet: t.snippet,
        unavailable: t.unavailable,
        selected: st.selected.contains(&row),
        ..Default::default()
    }
}

fn track_items(st: &State) -> Vec<TrackItem> {
    st.view.iter().enumerate().map(|(row, &i)| track_item(st, i, row)).collect()
}

/// Where each shown row of Liked Tracks finds its cover (`covers.rs`).
fn register_covers(st: &State) {
    covers::set("likes", st.view.iter().map(|&i| st.lib.tracks[i].artwork.clone()).collect());
}

/// Liked Tracks' header: "1,284 tracks · Synced 5 min. ago", the index column's width
/// (the longest number of the whole list; none when the list isn't in its own order) and
/// the select-all label over the rows shown.
fn likes_header(ui: &AppWindow, st: &State) {
    let lib = &st.lib;
    let subtitle = likes_state::subtitle(&model::plural(lib.likes_total, "track"), &lib.likes_synced, &st.likes);
    ui.set_page_subtitle(subtitle.into());
    // LikesView.header's orange line: the last sync failed (the list still shows).
    ui.set_likes_error(st.likes.error.clone().unwrap_or_default().into());
    let n = lib.likes_total.max(lib.tracks.len());
    let digits = n.to_string().len().max(2);
    ui.set_number_width(if st.sort == 0 { digits as f32 * 8.0 + 10.0 } else { 0.0 });
    // The fixture's header counts more likes than it holds rows: unfiltered, say so.
    let rows = if st.filter.trim().is_empty() { n } else { st.view.len() };
    ui.set_select_all_label(format!("Select all {}", model::grouped(rows)).into());
    ui.set_sort_title(track_view::SORTS[st.sort.min(track_view::SORTS.len() - 1)].into());
}

/// The select-all box over the rows shown: 0 none, 1 all, 2 some.
fn select_all_state(st: &State) -> i32 {
    let k = st.view.iter().filter(|&&i| st.picked[i]).count();
    if k == 0 {
        0
    } else if k == st.view.len() {
        1
    } else {
        2
    }
}

/// Liked Tracks again from the library, the sort and the filter: the rows, the header and
/// the select-all box.
fn show_likes(ui: &AppWindow, st: &mut State, rows: &VecModel<TrackItem>) {
    st.rebuild_view();
    register_covers(st);
    rows.set_vec(track_items(st));
    likes_header(ui, st);
    ui.set_select_all_state(select_all_state(st));
    set_likes_actions(ui, st);
}

/// Liked Tracks' header buttons for the ticked rows and the sync's state.
fn set_likes_actions(ui: &AppWindow, st: &State) {
    let k = st.picked.iter().filter(|p| **p).count();
    ui.set_header_actions(ModelRc::new(VecModel::from(likes_actions(k, st.view.len(), st.likes.syncing))));
}

/// Liked Tracks' header buttons: sync, download, Play, Shuffle, and (like LikesView's
/// AddToPlaylistButton) "Add N to Playlist" while rows are ticked.
fn likes_actions(picked: usize, shown: usize, syncing: bool) -> Vec<HeaderAction> {
    // The sync button turns into a spinner and waits while a sync runs.
    let mut v = vec![
        HeaderAction {
            icon: "arrow.clockwise".into(),
            tooltip: "Sync likes".into(),
            busy: syncing,
            disabled: syncing,
            ..Default::default()
        },
        HeaderAction {
            icon: "arrow.down.circle".into(),
            tooltip: format!("Download {}", model::plural(shown, "track")).into(),
            ..Default::default()
        },
        HeaderAction { icon: "play.fill".into(), label: "Play".into(), ..Default::default() },
        HeaderAction { icon: "shuffle".into(), label: "Shuffle".into(), prominent: true, ..Default::default() },
    ];
    if picked > 0 {
        v.push(HeaderAction {
            icon: "text.badge.plus".into(),
            label: format!("Add {picked} to Playlist").into(),
            prominent: true,
            tooltip: format!("Add {} to a playlist", model::plural(picked, "track")).into(),
            ..Default::default()
        });
    }
    v
}

/// Tail truncation with "…" to `room` points, as CoreText truncates a one-line Text.
fn truncate(ui: &AppWindow, text: &str, room: f32) -> String {
    let width = |s: &str| {
        ui.set_measure_text(s.into());
        ui.get_measure_width()
    };
    if width(text) <= room {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let candidate: String = chars[..mid].iter().collect::<String>().trim_end().to_string() + "…";
        // CoreText keeps the truncated line strictly inside the box.
        if width(&candidate) < room {
            lo = mid
        } else {
            hi = mid - 1
        }
    }
    let out = chars[..lo].iter().collect::<String>().trim_end().to_string() + "…";
    if std::env::var_os("SWIFTCLOUD_DEBUG").is_some() {
        swiftcloud_core::diag!("[truncate] {room}: {out:?} = {}", width(&out));
    }
    out
}

/// The bar's track info: list row `current`, or the fixture's now-playing (the track
/// restored at launch). The transport fields are the controller's.
/// The cover reduced to 6 x 6 pixels (drawn smooth: ArtworkBackdrop's blur). Read from the
/// file: an Image Slint has already drawn can't give its pixels back.
fn backdrop_of(lib: &Library, rel: &Option<String>) -> Image {
    art::backdrop(&lib.base, rel)
}

fn now_playing(st: &State, ui: &AppWindow, current: Option<usize>) -> NowPlaying {
    let track = match current.and_then(|i| st.queue.get(i)) {
        Some(t) => t,
        None => match &st.lib.now_playing {
            Some(np) => &np.track,
            None => return NowPlaying { present: false, ..Default::default() },
        },
    };
    // The bar's 48 pt cover, and the full-screen player's 500 px one (NowPlayingView).
    let held = |place, side| match &track.artwork {
        Some(r) if art::is_remote(r) => art::held_cover(place, r, side),
        _ => image_sized(&st.lib, &track.artwork, side),
    };
    let (artwork, has_artwork) = held("bar", 48.0);
    let (artwork_large, has_artwork_large) = held("player", 500.0);
    NowPlaying {
        backdrop: backdrop_of(&st.lib, &track.artwork),
        artist_key: track.user_id.filter(|_| !track.local).map(|u| format!("user:{u}")).unwrap_or_default().into(),
        track_key: if track.local { String::new() } else { format!("track:{}", track.id) }.into(),
        snippet: track.snippet,
        title: track.title.clone().into(),
        // Info column 280 (200 below 860): artwork 48 + 12 + text + 12 + heart 28.
        title_wide: truncate(ui, &track.title, 280.0 - 48.0 - 12.0 - 12.0 - 28.0).into(),
        title_narrow: truncate(ui, &track.title, 200.0 - 48.0 - 12.0 - 12.0 - 28.0).into(),
        artist: track.artist.clone().into(),
        verified: track.verified,
        artwork,
        has_artwork,
        artwork_large,
        has_artwork_large,
        liked: st.np_liked,
        reposted: st.reposted.contains(&track.id),
        duration: model::time(track.duration_ms).into(),
        duration_ms: i32::try_from(track.duration_ms).unwrap_or(0),
        present: true,
        local: track.local,
        ..Default::default()
    }
}

/// The controller's view of the window: the bar's track info and the playing row.
struct BarView {
    state: Rc<RefCell<State>>,
    refresh_row: Rc<dyn Fn(usize)>,
    pages: pages::Navigator,
}

impl controller::View for BarView {
    fn track_changed(&self, ui: &AppWindow, current: Option<usize>) {
        let (now, id, track) = {
            let mut st = self.state.borrow_mut();
            let np = st.lib.now_playing.as_ref();
            // The queue's own copy: a track played from a page that the library never held
            // (a search result, a feed card) still carries its waveform URL.
            let track = current.and_then(|i| st.queue.get(i)).cloned().or(np.map(|n| n.track.clone()));
            let id = track.as_ref().map(|t| t.id);
            let wave = match np {
                Some(n) if Some(n.track.id) == id => n.waveform.clone(),
                _ => Vec::new(),
            };
            let liked = match id {
                Some(id) if current.is_some() || st.liked.contains(&id) => st.liked.contains(&id),
                _ => np.is_none_or(|n| n.liked),
            };
            st.wave = wave;
            st.np_liked = liked;
            (now_playing(&st, ui, current), id, track)
        };
        ui.set_now(now);
        // A SoundCloud track's own waveform once the engine has it (the placeholder until
        // then; `Navigator::waveform_event` swaps it in). Until there is one to ask for or
        // the ask is still out, the bar draws the track's stand-in — the same one the pages
        // draw — so bar and page show the same wave.
        match track {
            Some(t) if self.state.borrow().wave.is_empty() => {
                let wave = self.pages.bar_waveform(&t);
                let wave = if wave.is_empty() { model::synthetic_waveform(t.id, 512) } else { wave };
                self.state.borrow_mut().wave = wave;
            }
            other => self.pages.set_bar_track(other),
        }
        ui.set_waveform_generation(ui.get_waveform_generation() + 1);
        // Now Playing's avatars follow the track (when that view is up).
        self.pages.refresh_now_comments(id);
    }

    fn row_state(&self, current: Option<usize>, playing: bool) {
        let (before, now, rows) = {
            let mut st = self.state.borrow_mut();
            let before = st.current;
            st.current = current.and_then(|i| st.queue.get(i)).map(|t| t.id);
            st.playing = playing;
            let now = st.current;
            // Liked Tracks rows showing either track.
            let rows: Vec<usize> = st
                .lib
                .tracks
                .iter()
                .enumerate()
                .filter(|(_, t)| Some(t.id) == before || Some(t.id) == now)
                .map(|(i, _)| i)
                .collect();
            (before, now, rows)
        };
        for i in rows {
            (self.refresh_row)(i);
        }
        self.pages.playback_changed(before, now);
    }

    fn queue_changed(&self, transport: &Transport) {
        self.pages.queue_changed(transport);
    }

    fn audio_changed(&self, current: Option<usize>, open: bool, failed: bool) {
        {
            let mut st = self.state.borrow_mut();
            let local = current.and_then(|i| st.queue.get(i)).is_some_and(|t| t.local);
            st.audio = pages::eq::Audio::of(open, failed, local);
        }
        self.pages.audio_changed();
    }

    fn played(&self, id: i64) {
        self.pages.record_play(id);
    }

    fn title_of(&self, id: i64) -> Option<String> {
        let st = self.state.borrow();
        st.queue.iter().find(|t| t.id == id).or_else(|| st.lib.track(id)).map(|t| t.title.clone())
    }

    fn finding_similar(&self, on: bool) {
        self.pages.finding_similar(on);
    }

    fn media_track(&self, current: Option<usize>) -> Option<media::MediaTrack> {
        let st = self.state.borrow();
        let track = match current {
            // The transport's rows are the current page's queue, not Liked Tracks.
            Some(i) => st.queue.get(i)?,
            None => &st.lib.now_playing.as_ref()?.track,
        };
        let art_url = track.artwork.as_ref().and_then(|r| match art::is_remote(r) {
            true => Some(art::media_url(r)),
            false => std::path::absolute(st.lib.base.join(r)).ok().map(|p| format!("file://{}", p.display())),
        });
        let art_web = track.artwork.as_ref().filter(|r| art::is_remote(r)).map(|r| art::web_url(r));
        Some(media::MediaTrack {
            id: track.id,
            local: track.local,
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.genre.clone(),
            art_url,
            art_web,
            gone: st.lib.unavailable.iter().any(|u| u.track_id == track.id && u.restored_at.is_none()),
            link: track.permalink.clone().filter(|p| p.starts_with("https://")),
        })
    }
}

/// The session token for the engine: env SWIFTCLOUD_TOKEN, else --token-file. Never
/// printed or logged.
fn token(opts: &Options) -> Result<Option<String>, String> {
    if let Some(t) = std::env::var("SWIFTCLOUD_TOKEN").ok().filter(|t| !t.trim().is_empty()) {
        return Ok(Some(t.trim().to_string()));
    }
    match &opts.token_file {
        Some(p) => {
            let t = std::fs::read_to_string(p).map_err(|e| format!("--token-file {}: {e}", p.display()))?;
            Ok(Some(t.trim().to_string()).filter(|t| !t.is_empty()))
        }
        None => Ok(None),
    }
}

/// The player this run gets (`engine::choose`).
fn backend(
    opts: &Options,
    source: &source::Source,
    lib: &Library,
    services: Option<&services::Services>,
    token: Option<String>,
) -> Box<dyn controller::Backend> {
    let choice = engine::choose(engine::Facts {
        engine: opts.engine,
        null_audio: opts.null_audio,
        token: token.is_some(),
        services: services.is_some(),
        ordinary: matches!(source, source::Source::Default { scratch: false }),
        capture: matches!(source, source::Source::Fixture) || opts.parity || opts.state.is_some() || opts.signed_out,
    });
    let (output, at_launch) = match choice {
        engine::Choice::Real { at_launch } => (Output::Device, at_launch),
        engine::Choice::Null => (Output::Null { sample_rate: 48_000, realtime: true }, true),
        engine::Choice::Sim { warn } => {
            swiftcloud_core::diag!("[player] simulated playback (no engine)");
            let mut sim = sim(lib);
            sim.warn = warn;
            return Box::new(sim);
        }
    };
    // With the services the player shares their client (same host, and the session a later
    // sign-in puts on it) and resolver (finished downloads play from disk).
    let resolver = match services {
        Some(s) => s.resolver.clone(),
        None => {
            let client = std::sync::Arc::new(swiftcloud_core::api::ApiClient::new(token));
            std::sync::Arc::new(swiftcloud_core::stream::StreamResolver::new(client))
        }
    };
    let mut engine = engine::LazyEngine::new(move || {
        controller::EngineBackend::new(resolver.clone(), output).map(|b| Box::new(b) as Box<dyn controller::Backend>)
    });
    if at_launch {
        engine.start();
    } else {
        swiftcloud_core::diag!("[player] the engine starts with the first play");
    }
    Box::new(engine)
}

fn sim(lib: &Library) -> controller::SimBackend {
    let durations = lib
        .all_tracks()
        .chain(lib.now_playing.as_ref().map(|n| &n.track))
        .map(|t| (t.id, t.duration_ms as f64 / 1000.0))
        .collect();
    controller::SimBackend::new(durations)
}

/// The sidebar rows and the section each one selects (None: headers). `found_cover`: the
/// cover the engine found for a playlist that had none (`pages/playlist_covers.rs`).
fn sidebar_entries(
    lib: &Library,
    selected: &nav::Section,
    show_playlists: bool,
    found_cover: &dyn Fn(i64) -> Option<String>,
) -> (Vec<SidebarEntry>, Vec<Option<nav::Section>>) {
    use nav::Section;
    let mut map = Vec::new();
    let header = |label: &str, first: bool| SidebarEntry {
        kind: SidebarKind::Header,
        label: label.into(),
        first,
        ..Default::default()
    };
    let item = |label: &str, symbol: &str, badge: usize, section: &Section| SidebarEntry {
        kind: SidebarKind::Item,
        label: label.into(),
        symbol: symbol.into(),
        badge: if badge > 0 { model::grouped(badge).into() } else { SharedString::new() },
        selected: section == selected,
        ..Default::default()
    };
    let mut v = Vec::new();
    let mut push = |e: SidebarEntry, s: Option<Section>| {
        v.push(e);
        map.push(s);
    };
    push(header("Discover", true), None);
    for (s, symbol) in [
        (Section::Home, "house"),
        (Section::Feed, "rectangle.stack"),
        (Section::Charts, "chart.line.uptrend.xyaxis"),
        (Section::Search, "magnifyingglass"),
    ] {
        push(item(s.title(), symbol, 0, &s), Some(s));
    }
    push(header("Library", false), None);
    if let Some(a) = &lib.account {
        let (image, has_image) = image_sized(lib, &a.avatar, 28.0);
        let entry = SidebarEntry {
            kind: SidebarKind::Avatar,
            label: "Your Profile".into(),
            image,
            has_image,
            selected: *selected == Section::Profile,
            ..Default::default()
        };
        push(entry, Some(Section::Profile));
    }
    for (s, symbol, badge) in [
        (Section::Likes, "heart", lib.likes_total),
        (Section::Playlists, "music.note.list", 0),
        (Section::Albums, "square.stack", 0),
        (Section::Following, "person.2", 0),
        (Section::History, "clock.arrow.circlepath", 0),
        (Section::Unavailable, "exclamationmark.triangle", lib.unavailable_count.max(lib.unavailable.len())),
    ] {
        push(item(s.title(), symbol, badge, &s), Some(s));
    }
    // The Mac app says where it runs; elsewhere say the honest thing.
    push(header(if cfg!(target_os = "macos") { "On This Mac" } else { "On This Computer" }, false), None);
    for (s, symbol, badge) in [
        (Section::Downloads, "arrow.down.circle", lib.downloads_active),
        (Section::LocalFiles, "internaldrive", 0),
        (Section::Equalizer, "slider.vertical.3", 0),
    ] {
        push(item(s.title(), symbol, badge, &s), Some(s));
    }
    let playlists: Vec<&model::Playlist> = lib.playlists.iter().filter(|p| !p.album).collect();
    if !playlists.is_empty() {
        push(SidebarEntry { disclosure: true, collapsed: !show_playlists, ..header("Playlists", false) }, None);
        for p in playlists.into_iter().filter(|_| show_playlists) {
            let (image, has_image) = image_sized(lib, &p.artwork.clone().or_else(|| found_cover(p.id)), 18.0);
            let entry = SidebarEntry {
                kind: SidebarKind::Playlist,
                label: p.title.clone().into(),
                image,
                has_image,
                selected: *selected == Section::Playlist(p.id),
                ..Default::default()
            };
            push(entry, Some(Section::Playlist(p.id)));
        }
    }
    (v, map)
}

/// The newest `Look.airplay-placed` call, so a retry never lays the picker at an old spot.
#[cfg(target_os = "macos")]
static AIRPLAY_PLACED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(target_os = "macos")]
fn place_airplay(weak: slint::Weak<AppWindow>, frame: airplay::Frame, tries: u32, generation: u32) {
    let Some(ui) = weak.upgrade() else { return };
    if AIRPLAY_PLACED.load(std::sync::atomic::Ordering::Relaxed) != generation
        || macos::place_airplay(ui.window(), frame)
        || tries == 0
    {
        return;
    }
    slint::Timer::single_shot(std::time::Duration::from_millis(250), move || {
        place_airplay(weak, frame, tries - 1, generation)
    });
}

/// Text calibration window (desktop/tools/calibrate.sh).
fn calibrate(rows: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    #[derive(serde::Deserialize)]
    struct Row {
        text: String,
        slint_size: f32,
        slint_weight: i32,
        #[serde(default)]
        slint_tracking: f32,
    }
    let rows: Vec<Row> = serde_json::from_str(&std::fs::read_to_string(rows)?)?;
    let w = CalibrationWindow::new()?;
    w.global::<Look>().set_calibrating(true);
    let n = rows.len();
    w.set_rows(ModelRc::new(VecModel::from(
        rows.into_iter()
            .map(|r| CalibRow {
                text: r.text.into(),
                size: r.slint_size,
                weight: r.slint_weight,
                tracking: r.slint_tracking,
            })
            .collect::<Vec<_>>(),
    )));
    w.window().set_size(slint::LogicalSize::new(900.0, n as f32 * 30.0 + 60.0));
    w.run()?;
    Ok(())
}

/// What the run says about where its data comes from (`source::resolve`).
fn source_flags(opts: &Options) -> source::Flags {
    source::Flags {
        db: opts.db.clone(),
        env_db: std::env::var_os("SWIFTCLOUD_DB").is_some(),
        env_in_place: std::env::var("SWIFTCLOUD_DB_INPLACE").as_deref() == Ok("1"),
        fixture: opts.fixture.is_some(),
        parity: opts.parity,
        state: opts.state.is_some(),
        signed_out: opts.signed_out,
        second_instance: opts.second_instance,
    }
}

fn renderer(opts: &Options) -> &'static str {
    let checked = opts.parity || opts.fixture.is_some();
    match cfg!(target_os = "macos") && !checked {
        true => "skia",
        false => "skia-software",
    }
}

/// The look the run asks for: Some(dark), or None to follow the system.
fn appearance(opts: &Options) -> Option<bool> {
    let screenshot_run =
        opts.parity || opts.fixture.is_some() || opts.state.is_some() || opts.signed_out || opts.calibrate.is_some();
    look(opts.dark, screenshot_run)
}

/// Dark is the app's colour mode: `--light` leaves it; a screenshot run is light so the
/// captures stay comparable; `--dark` is the default spelled out.
fn look(flag: Option<bool>, screenshot_run: bool) -> Option<bool> {
    flag.or(Some(!screenshot_run))
}

/// A second launch asked for this window: out of the minimised state and to the front (the
/// window manager may only flash it).
pub(crate) fn raise(ui: &AppWindow) {
    use slint::winit_030::winit::window::UserAttentionType;
    use slint::winit_030::WinitWindowAccessor;
    let _ = ui.window().show();
    ui.window().with_winit_window(|w| {
        w.set_minimized(false);
        // Wayland's focus_window is a no-op (winit 0.30): the compositor is told to
        // focus through the xdg-activation token that request_user_attention mints.
        // The other platforms take focus_window.
        w.request_user_attention(Some(UserAttentionType::Informational));
        w.focus_window();
    });
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let opts = parse_args()?;
    // The OS's handler for swiftcloud:// links: pass the link on to the running window, no
    // window of our own. An "open" link with no window to take it starts the app and opens
    // there (`applinks`).
    let mut opening = None;
    if let Some(url) = &opts.handle_url {
        match signin::forward(url) {
            Ok(()) => return Ok(()),
            Err(_) if applinks::is_open_link(url) => opening = Some(url.clone()),
            Err(e) => {
                swiftcloud_core::diag!("sign-in link: {e}");
                std::process::exit(1)
            }
        }
    }
    // One library, one process (NativeCloudApp.init): a second launch of the app itself brings
    // the first window forward and leaves. Runs on their own data (--db, the fixture, parity,
    // --second-instance) are test windows and open next to it.
    let single_instance = matches!(source::resolve(&source_flags(&opts)), source::Source::Default { scratch: false });
    if single_instance && signin::activate().is_ok() {
        swiftcloud_core::diag!("SwiftCloud is already running.");
        return Ok(());
    }
    // The installed app's own run keeps a log file (Help › Show Log File): there is no
    // terminal behind an app opened from the Dock or the Start menu. Only after the
    // second-launch check, so a second launch never turns the running app's log over.
    if single_instance {
        match swiftcloud_core::applog::to_file(&storage::caches_root().join("Logs")) {
            Ok(path) => swiftcloud_core::diag!(
                "SwiftCloud {} ({}), log: {}",
                env!("CARGO_PKG_VERSION"),
                pages::platform(),
                path.display()
            ),
            Err(e) => swiftcloud_core::diag!("[log] no log file: {e}"),
        }
    }
    // The rename (NativeCloud → SwiftCloud): the real library and caches move to their new
    // folders once, at the first ordinary launch; on the Mac the old names are left as links
    // so the classic SwiftUI app keeps using the same library. Test runs never move anything.
    if single_instance {
        move_legacy_folders();
    }
    let root = repo_root();
    // The look: SF Pro (embedded) with the SF Symbol renders; a checkout without them
    // falls to the Lucide stand-ins (`apple_look`).
    let sf_dir = apple_look(&root);

    // macOS's own SF Pro is the system UI font; naming the family misses it (the tokens'
    // note), so point the default at SFNS.ttf: any miss falls through to the real thing.
    #[cfg(target_os = "macos")]
    if sf_dir.is_some() && std::env::var_os("SLINT_DEFAULT_FONT").is_none() {
        std::env::set_var("SLINT_DEFAULT_FONT", "/System/Library/Fonts/SFNS.ttf");
    }

    // macOS draws with Metal (Skia falls back to the CPU by itself where there is none): at
    // 2x a page of covers took the CPU 25 ms a frame. Metal skips frames while the window is
    // covered, which leaves captures of one empty: those runs stay on the CPU.
    //
    // Elsewhere Skia on the CPU, which repaints only what changed. Measured on
    // Linux (Ryzen 9950X3D, 1650x1140, the 1284-row likes fixture): skia-software holds
    // the 62.5 fps scroll target at 71% of one core, while the GPU paths don't — femtovg
    // (NVIDIA EGL → Hyprland) runs ~20 fps: the driver's submit cost dwarfs the raster.
    // A box where that flips (Intel/AMD iGPU) can override: SWIFTCLOUD_RENDERER=femtovg.
    let mut selector = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name(std::env::var("SWIFTCLOUD_RENDERER").unwrap_or_else(|_| renderer(&opts).into()));
    {
        use slint::winit_030::winit;
        #[allow(unused_mut)]
        let mut builder = winit::event_loop::EventLoop::with_user_event();
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::EventLoopBuilderExtMacOS;
            // Don't steal focus from the user's apps (and keep captures inactive, like
            // the reference screenshots).
            builder.with_activate_ignoring_other_apps(false);
        }
        selector = selector.with_winit_event_loop_builder(builder);
        selector = selector.with_winit_window_attributes_hook(move |attrs| {
            // Never activate on launch: --focused only forces the key-window look.
            #[allow(unused_mut)]
            let mut attrs = attrs.with_active(false);
            // A covered window isn't drawn: nothing would be measured.
            if std::env::args().any(|a| a == "--bench-scroll") {
                attrs = attrs.with_window_level(winit::window::WindowLevel::AlwaysOnTop);
            }
            #[cfg(target_os = "macos")]
            {
                use winit::platform::macos::WindowAttributesExtMacOS;
                attrs = attrs.with_titlebar_transparent(true).with_title_hidden(true).with_fullsize_content_view(true);
            }
            // WM_CLASS / app_id: matches StartupWMClass in packaging/linux/swiftcloud.desktop.
            #[cfg(target_os = "linux")]
            {
                use winit::platform::{wayland::WindowAttributesExtWayland, x11::WindowAttributesExtX11};
                attrs = WindowAttributesExtX11::with_name(attrs, "swiftcloud", "swiftcloud");
                attrs = WindowAttributesExtWayland::with_name(attrs, "swiftcloud", "swiftcloud");
            }
            attrs
        });
    }
    selector.select()?;

    if let Some(rows) = &opts.calibrate {
        return calibrate(rows);
    }

    let ui = AppWindow::new()?;
    art::set_scale(ui.window().scale_factor());
    let theme = ui.global::<Theme>();
    // The system's light / dark (and its changes while running) unless --dark / --light say
    // otherwise; parity, comparison and fixture runs are light so screenshots stay comparable.
    let appearance = appearance(&opts);
    ui.set_appearance(match appearance {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    });
    theme.set_dark(
        appearance.unwrap_or_else(|| ui.global::<Palette>().get_color_scheme() == slint::language::ColorScheme::Dark),
    );
    ui.global::<Look>().set_screenshot(opts.parity);
    // The system's accent and text highlight (src/accent.rs), followed while running.
    // Screenshot runs (a look forced without --dark / --light) keep macOS's default Blue.
    let accent_timer = slint::Timer::default();
    if !(appearance.is_some() && opts.dark.is_none()) {
        accent::follow(&ui, &accent_timer);
    }
    theme.set_sidebar_size_mode(if opts.sidebar_large { 3 } else { 2 });
    // The window's active state (Look.active drives the sidebar's colours): macOS dims an
    // inactive window and follows its key state; Windows draws no difference between a key
    // and an inactive window, so the app keeps the key look there (--focused/--unfocused
    // still force it).
    ui.global::<Look>().set_active(opts.focused.unwrap_or(cfg!(not(target_os = "macos"))));
    // Before the window exists: its transparency follows the Slint background at creation.
    let native_materials = cfg!(target_os = "macos") && opts.native_materials.unwrap_or(!opts.parity);
    if opts.native_materials == Some(true) && !native_materials {
        swiftcloud_core::diag!("[materials] --native-materials is macOS only: using the measured colours");
    }
    ui.global::<Look>().set_native_materials(native_materials);
    ui.global::<Look>().set_macos_chrome(cfg!(target_os = "macos"));
    // Same for Windows's backdrop: the scene must already leave the sidebar clear when the
    // window is created (src/backdrop.rs).
    #[cfg(windows)]
    backdrop::prepare(&ui, opts.parity);
    // Shortcuts in tooltips read as the platform writes them (the help texts use ⌘ glyphs).
    let tip = ui.global::<Tip>();
    if !cfg!(target_os = "macos") {
        tip.set_cmd("Ctrl+".into());
        tip.set_opt_cmd("Alt+Ctrl+".into());
        tip.set_cmd_shift("Ctrl+Shift+".into());
    }
    if let Some((x, y, text)) = opts.show_tooltip.clone() {
        // After the first page is up: a page change takes a tooltip away.
        let weak = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(700), move || {
            let Some(ui) = weak.upgrade() else { return };
            let tip = ui.global::<Tip>();
            tip.set_text(text.as_str().into());
            tip.set_at_x(x);
            tip.set_at_y(y);
            tip.set_shown(true);
        });
    }

    let icons = Rc::new(icons::IconProvider::new(sf_dir.as_deref()));
    if !icons.has_sf_symbols() {
        swiftcloud_core::diag!("[icons] the SF Symbol renders are missing (build/sf-symbols): the icons fall to their Lucide stand-ins (design/tools/refresh.sh on a Mac)");
    }
    {
        let icons = icons.clone();
        ui.global::<Icons>().on_lookup(move |name, size, weight, large| icons.lookup(&name, size, &weight, large));
    }

    // Data (`source.rs`): the app's own database when nothing is named, the one that is
    // named (a scratch copy unless SWIFTCLOUD_DB_INPLACE=1), or the fixture for the
    // parity / comparison runs. The session: the environment / --token-file first, else
    // the one a sign-in (or the Mac app) left in the database. A scratch copy is always
    // writable (sign-in and the account writes land in it); a named file in place only
    // when something will write.
    let mut token = token(&opts)?;
    let source = source::resolve(&source_flags(&opts));
    // The native MenuBar (muda) shows a real menu row on Windows (and on Linux, where it
    // never draws and fires nothing); the parity and screenshot runs (the fixture) want
    // the plain window: hidden there unless --menu-bar asks. macOS's bar is the system's.
    let in_window_menu = cfg!(not(any(target_os = "macos", target_os = "windows")));
    let screenshot = matches!(source, source::Source::Fixture) || opts.parity;
    ui.set_menu_bar_visible(opts.menu_bar.unwrap_or(!in_window_menu && !screenshot));
    // Windows and Linux draw their own menu bar (ui/menubar.slint): the native MenuBar
    // shows nothing there and fires no shortcuts. It stays hidden until Alt or Ctrl asks
    // for it; fixture and parity runs keep the plain captures; --menu-bar asks for it
    // anyway, --no-menu-bar takes it away.
    ui.set_menu_in_window(
        cfg!(not(target_os = "macos"))
            && opts.menu_bar.unwrap_or(!matches!(source, source::Source::Fixture) && !opts.parity),
    );
    // The player remembers its queue, equalizer, volume and settings in the app's own
    // database file and nowhere else: a scratch copy, the fixture, parity runs, --state
    // views and second instances never save.
    let in_place = matches!(source, source::Source::Database { in_place: true, .. });
    let may_save = source.saves() && !opts.parity && !opts.second_instance && opts.state.is_none();
    let database = match &source {
        source::Source::Fixture => None,
        source::Source::Database { path, .. } => {
            let path = path.as_deref();
            let mut d = db::Database::open(path, token.is_some() || may_save || !in_place)?;
            if token.is_none() {
                token = d.stored_token();
                if token.is_some() && d.is_read_only() {
                    d = db::Database::open(path, true)?;
                }
            }
            swiftcloud_core::diag!("[db] {}", d.describe());
            Some(std::sync::Arc::new(d))
        }
        source::Source::Default { scratch } => {
            let d = db::Database::open_default(*scratch)?;
            if token.is_none() {
                token = d.stored_token();
            }
            swiftcloud_core::diag!("[db] {}", d.describe());
            Some(std::sync::Arc::new(d))
        }
    };
    let prefs =
        prefs::Prefs::new(database.as_ref().map(|d| d.store()), matches!(source, source::Source::Default { .. }));
    let signed_in = token.is_some();
    let services = match &database {
        Some(d) if signed_in || !d.is_read_only() => {
            let config = services::ServiceConfig {
                token: token.clone(),
                api_base: opts.api_base.clone(),
                downloads: opts.downloads.clone(),
                prefs: prefs.clone(),
            };
            Some(services::Services::new(config, d.clone())?)
        }
        _ => None,
    };
    // Covers and avatars from the network or the Mac app's image folder (a database run).
    let _images = database.as_ref().map(|d| {
        let client = services
            .as_ref()
            .map_or_else(|| std::sync::Arc::new(swiftcloud_core::api::ApiClient::new(None)), |s| s.client.clone());
        art::start(d.store(), client, !d.is_copy(), services.is_some())
    });
    // Only a run without a database looks for a fixture in the repository.
    let fixture = opts.fixture.clone().or_else(|| {
        database.is_none().then_some(())?;
        [root.join("build/fixtures/likes.json"), root.join("desktop/fixtures/sample.json")]
            .into_iter()
            .find(|p| p.exists())
    });
    let mut lib = match (&database, fixture) {
        (Some(d), _) => d.load()?,
        (None, Some(path)) => FixtureSource { path }.load()?,
        (None, None) => EmbeddedSample.load()?, // installed: no repo next to the binary
    };
    lib.remote = services.is_some() && signed_in;
    let signed_out = opts.signed_out || (database.is_some() && lib.account.is_none() && !signed_in);
    // --state empty: every page with nothing in it.
    let mut lib = if opts.state.as_deref() == Some("empty") { lib.emptied() } else { lib };
    // What the last run left, put back paused (a copy of the Mac app's database restores
    // too; the fixture and parity runs start clean).
    let previous = database.as_ref().filter(|_| !opts.parity && opts.state.is_none());
    let saved_queue = previous.and_then(|d| d.saved_queue(&mut lib));
    let saved_eq = previous.and_then(|d| d.saved_equalizer());
    let saved_volume = previous.and_then(|d| d.saved_volume());
    let n = lib.tracks.len();
    covers::set_base(lib.base.clone());
    let backend = backend(&opts, &source, &lib, services.as_deref(), token.clone());
    let item = |t: &model::Track| t.queue_item();
    let mut transport = match &saved_queue {
        Some(q) => {
            Transport::from_session(q.tracks.iter().map(item).collect(), q.cursor, q.session.elapsed, &q.session)
        }
        None => {
            let mut t =
                Transport::new(lib.tracks.iter().map(item).collect(), lib.now_playing.as_ref().map(|n| item(&n.track)));
            t.set_shuffle(lib.shuffle);
            t.repeat = match lib.repeat.as_str() {
                "all" => Repeat::All,
                "one" => Repeat::One,
                _ => Repeat::Off,
            };
            t
        }
    };
    transport.set_like_positions(lib.tracks.iter().map(|t| t.id));
    transport.muted = lib.muted;
    transport.volume = saved_volume.unwrap_or(lib.volume);
    let state = Rc::new(RefCell::new(State {
        picked: vec![false; n],
        selected: Default::default(),
        liked: lib.tracks.iter().map(|t| t.id).collect(),
        reposted: lib.me().map(|u| u.reposts.iter().copied().collect()).unwrap_or_default(),
        current: None,
        playing: false,
        audio: Default::default(),
        queue: saved_queue.as_ref().map_or_else(|| lib.tracks.clone(), |q| q.tracks.clone()),
        np_liked: lib.now_playing.as_ref().is_none_or(|n| n.liked),
        wave: lib.now_playing.as_ref().map(|n| n.waveform.clone()).unwrap_or_default(),
        lib,
        view: Vec::new(),
        // LikesView's @AppStorage("likes.sort"); a value this build doesn't know is the default.
        sort: Some(prefs.likes_sort()).filter(|&i| i < track_view::SORTS.len()).unwrap_or(0),
        filter: String::new(),
        // The launch sync is on its way: an empty list is "not here yet" until it ends.
        likes: if services.as_ref().is_some_and(|s| s.has_token()) {
            likes_state::LikesStatus::pending()
        } else {
            likes_state::LikesStatus::default()
        },
    }));
    state.borrow_mut().rebuild_view();

    {
        let st = state.borrow();
        let lib = &st.lib;
        likes_header(&ui, &st);
        ui.set_sidebar_entries(ModelRc::new(VecModel::from(
            sidebar_entries(lib, &nav::Section::Likes, true, &|_| None).0,
        )));
        if let Some(a) = &lib.account {
            let (avatar, has_avatar) = image_at(lib, &a.avatar);
            ui.set_account(Account {
                username: a.username.clone().into(),
                handle: a.handle.clone().into(),
                avatar,
                has_avatar,
            });
        }
        ui.set_header_actions(ModelRc::new(VecModel::from(likes_actions(0, st.view.len(), st.likes.syncing))));
    }

    register_covers(&state.borrow());
    let tracks_model = Rc::new(VecModel::from(track_items(&state.borrow())));
    ui.set_tracks(ModelRc::from(tracks_model.clone()));
    ui.set_now(now_playing(&state.borrow(), &ui, None));
    {
        let st = state.clone();
        ui.global::<WaveData>().on_peaks(move |count| {
            ModelRc::new(VecModel::from(model::peaks(&st.borrow().wave, count.max(1) as usize)))
        });
    }
    ui.global::<WaveData>().on_time_at(|fraction, duration_ms| model::time_at(fraction, i64::from(duration_ms)).into());

    // Interactions (local state only in the fixture backend).
    // `i` indexes `lib.tracks`; the row shows where the sort and filter put it (none: hidden).
    let refresh_row: Rc<dyn Fn(usize)> = {
        let st = state.clone();
        let tm = tracks_model.clone();
        Rc::new(move |i: usize| {
            let st = st.borrow();
            if let Some(row) = st.row_of(i) {
                tm.set_row_data(row, track_item(&st, i, row));
            }
        })
    };
    // The bar's heart and the current row's heart are one like.
    let show_np_like = {
        let weak = ui.as_weak();
        move |liked: bool| {
            if let Some(ui) = weak.upgrade() {
                let mut now = ui.get_now();
                now.liked = liked;
                ui.set_now(now);
            }
        }
    };
    let pages = pages::Navigator::new(&ui, state.clone(), refresh_row.clone(), opts.state.as_deref(), !signed_out);
    pages.attach_prefs(prefs.clone());
    if opts.signed_out {
        pages.demo_signed_out();
    }
    // The Mac app starts on Home (Router.selection); the fixture and parity runs keep Liked Tracks.
    if !matches!(source, source::Source::Fixture) {
        pages.start_on(nav::Section::Home);
    }
    pages.restore(
        saved_queue.as_ref().map(|q| (q.session.context.as_str(), q.session.title.as_str())),
        saved_eq.as_ref(),
    );
    {
        let pages = pages.clone();
        ui.on_toggle_like(move |i| pages.toggle_like_of_likes(i as usize));
    }
    {
        let st = state.clone();
        let r = refresh_row.clone();
        let weak = ui.as_weak();
        ui.on_toggle_pick(move |row| {
            let (i, state, k, shown, syncing) = {
                let mut s = st.borrow_mut();
                let Some(i) = s.lib_index(row as usize) else { return };
                s.picked[i] = !s.picked[i];
                (i, select_all_state(&s), s.picked.iter().filter(|p| **p).count(), s.view.len(), s.likes.syncing)
            };
            r(i);
            if let Some(ui) = weak.upgrade() {
                ui.set_select_all_state(state);
                ui.set_header_actions(ModelRc::new(VecModel::from(likes_actions(k, shown, syncing))));
            }
        });
    }
    {
        // Select all picks the rows shown (the filter narrows it).
        let st = state.clone();
        let tm = tracks_model.clone();
        let weak = ui.as_weak();
        ui.on_toggle_select_all(move || {
            let mut s = st.borrow_mut();
            let all = s.view.iter().all(|&i| s.picked[i]);
            for i in s.view.clone() {
                s.picked[i] = !all;
            }
            tm.set_vec(track_items(&s));
            let (k, state, shown, syncing) =
                (s.picked.iter().filter(|p| **p).count(), select_all_state(&s), s.view.len(), s.likes.syncing);
            drop(s);
            if let Some(ui) = weak.upgrade() {
                ui.set_select_all_state(state);
                ui.set_header_actions(ModelRc::new(VecModel::from(likes_actions(k, shown, syncing))));
            }
        });
    }
    {
        // The view selector (remembered).
        let prefs = prefs.clone();
        ui.set_likes_view(prefs.likes_view());
        ui.on_likes_view_picked(move |v| prefs.set_likes_view(v));
    }
    {
        // The sort menu (remembered) and the filter box.
        let (st, tm, weak, prefs, nav) =
            (state.clone(), tracks_model.clone(), ui.as_weak(), prefs.clone(), pages.clone());
        ui.on_sort_picked(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let i = (i.max(0) as usize).min(track_view::SORTS.len() - 1);
            prefs.set_likes_sort(i);
            {
                let mut s = st.borrow_mut();
                s.sort = i;
                show_likes(&ui, &mut s, &tm);
            }
            nav.clear_selection();
        });
        let (st, tm, weak, nav) = (state.clone(), tracks_model.clone(), ui.as_weak(), pages.clone());
        ui.on_filter_edited(move |q| {
            let Some(ui) = weak.upgrade() else { return };
            {
                let mut s = st.borrow_mut();
                s.filter = q.to_string();
                show_likes(&ui, &mut s, &tm);
            }
            nav.clear_selection();
        });
    }
    {
        let pages = pages.clone();
        ui.on_player_toggle_like(move || pages.toggle_like_of_bar());
    }

    // Transport: every action goes through the controller (engine or simulated clock).
    let player = controller::Controller::new(
        transport,
        backend,
        Box::new(BarView { state: state.clone(), refresh_row: refresh_row.clone(), pages: pages.clone() }),
        &ui,
    );
    pages.attach(player.clone(), show_np_like);
    // Self-update (src/updater.rs): the ordinary launch looks on its own; test windows only
    // when the menu asks.
    let updater =
        updater::Updater::install(&ui, player.clone(), single_instance && !opts.parity && opts.state.is_none());
    // Settings › About: the version, where it runs, the update switch and the log.
    {
        let g = ui.global::<crate::Pages>();
        g.set_app_version(format!("SwiftCloud {}", env!("CARGO_PKG_VERSION")).into());
        g.set_app_platform(pages::platform().into());
        g.set_has_log(swiftcloud_core::applog::path().is_some());
        g.set_auto_updates(prefs.auto_updates());
        updater.set_automatic(prefs.auto_updates());
        let (prefs, updater) = (prefs.clone(), updater.clone());
        g.on_auto_updates_toggled(move |on| {
            prefs.set_auto_updates(on);
            updater.set_automatic(on);
        });
    }
    // From here on changes are written for the next launch.
    let persist = database.as_ref().filter(|d| may_save && d.can_save()).map(|d| persist::Persist::new(d.store()));
    if let Some(p) = &persist {
        player.set_persist(p.clone());
        pages.attach_persist(p.clone());
    }
    let mut sessions: Vec<Box<dyn media::MediaSession>> = Vec::new();
    if let Some(session) = media::open(opts.mpris.unwrap_or(!opts.parity && !opts.second_instance)) {
        sessions.push(session);
        // The Like remote command and the Dock menu's Like use the bar's heart.
        #[cfg(target_os = "macos")]
        macos_media::set_like_hooks(macos_media::LikeHooks {
            toggle: Box::new({
                let pages = pages.clone();
                move || pages.toggle_like_of_bar()
            }),
            liked: Box::new({
                let pages = pages.clone();
                move || pages.bar_like_state()
            }),
        });
    }
    // Discord Rich Presence (discord.rs): the person's own window only (test windows and
    // check runs never speak for them), when this build names a Discord application.
    let presence = discord::app_id()
        .filter(|_| !opts.parity && !opts.second_instance && opts.state.is_none())
        .map(|id| Rc::new(discord::Presence::start(id, prefs.discord_presence())));
    {
        let g = ui.global::<crate::Pages>();
        g.set_discord_available(presence.is_some());
        g.set_discord_presence(prefs.discord_presence());
        let (prefs, presence) = (prefs.clone(), presence.clone());
        g.on_discord_toggled(move |on| {
            prefs.set_discord_presence(on);
            if let Some(p) = &presence {
                p.set_enabled(on);
            }
        });
    }
    if let Some(p) = &presence {
        sessions.push(Box::new(discord::Shared(p.clone())));
    }
    let run = scbot::Run {
        own_library: single_instance,
        saves: may_save && database.as_ref().is_some_and(|d| d.can_save()),
        parity: opts.parity,
        staged: opts.state.is_some(),
        null_audio: opts.null_audio,
        mock: opts.api_base.is_some(),
    };
    let scbot = scbot::Scbot::install(&ui, &prefs, services.as_ref(), run);
    sessions.extend(scbot.session());
    let lastfm = lastfm::Lastfm::install(&ui, &prefs, services.as_ref(), run);
    sessions.extend(lastfm.session());
    // Settings › Playback › Links: Copy Link hands out links that open in SwiftCloud.
    {
        let g = ui.global::<Pages>();
        applinks::set_sharing(prefs.app_links());
        g.set_app_links(prefs.app_links());
        let prefs = prefs.clone();
        g.on_app_links_toggled(move |on| {
            prefs.set_app_links(on);
            applinks::set_sharing(on);
        });
    }
    match sessions.len() {
        0 => {}
        1 => player.attach_media(sessions.pop().expect("one")),
        _ => player.attach_media(Box::new(discord::Both(sessions))),
    }
    macro_rules! transport {
        ($setter:ident, |$t:ident $(, $arg:ident)*| $body:expr) => {{
            let p = player.clone();
            ui.$setter(move |$($arg),*| p.act(|$t| $body));
        }};
    }
    transport!(on_player_toggle_play, |t| t.toggle_play());
    transport!(on_player_next, |t| t.next());
    transport!(on_player_previous, |t| t.previous());
    transport!(on_player_toggle_shuffle, |t| t.toggle_shuffle());
    transport!(on_player_cycle_repeat, |t| t.cycle_repeat());
    transport!(on_player_toggle_mute, |t| t.toggle_mute());
    transport!(on_player_volume, |t, v| t.set_volume(v));
    transport!(on_player_volume_step, |t, d| t.step_volume(d));
    transport!(on_player_seek, |t, f| t.seek_fraction(f));
    transport!(on_player_skip, |t, s| t.seek_by(f64::from(s)));
    // Liked Tracks rows and header (0 sync, 1 download, 2 Play, 3 Shuffle) play the
    // likes as the queue (another page may have replaced it).
    {
        let pages = pages.clone();
        ui.on_play_track(move |i| pages.play_likes(Some(i as usize), None));
    }
    {
        let (pages, state) = (pages.clone(), state.clone());
        ui.on_header_action(move |i| match i {
            2 => pages.play_likes(None, Some(false)),
            3 => pages.play_likes(None, Some(true)),
            4 => {
                let ids: Vec<i64> = {
                    let s = state.borrow();
                    s.lib.tracks.iter().zip(&s.picked).filter(|(t, p)| **p && !t.local).map(|(t, _)| t.id).collect()
                };
                pages.add_to_playlist(ids);
            }
            i => {
                if !pages.likes_header(i) {
                    pages.toast_error("Syncing and downloads need a token and the app database (--db).");
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_toast_dismissed(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_toast_text("".into());
            }
        });
    }

    virtual_rows::install(&ui);
    {
        let pages = pages.clone();
        ui.global::<Pages>()
            .on_drop_track(move |list, row, entry| pages.drop_track(&list, row.max(0) as usize, entry.max(0) as usize));
    }
    pages.install();
    // Images that landed: the Liked Tracks rows that were waiting, the account card, the
    // bar and Up Next, and the page when it shows one.
    {
        let (st, weak, pages, player) = (state.clone(), ui.as_weak(), pages.clone(), player.clone());
        art::on_landed(move |on_page| {
            let Some(ui) = weak.upgrade() else { return };
            // The rows in view ask for their covers again (`covers.rs`).
            let g = ui.global::<Pages>();
            g.set_art_generation(g.get_art_generation().wrapping_add(1));
            {
                let s = st.borrow();
                if let Some(a) = &s.lib.account {
                    let (avatar, has_avatar) = image_at(&s.lib, &a.avatar);
                    if has_avatar && !ui.get_account().has_avatar {
                        ui.set_account(Account {
                            username: a.username.clone().into(),
                            handle: a.handle.clone().into(),
                            avatar,
                            has_avatar,
                        });
                    }
                }
            }
            player.redraw();
            pages.art_landed(on_page);
        });
    }
    if let Some(s) = &services {
        pages.attach_services(s.clone());
        // A sync's library replaces the window's: Liked Tracks here, the rest in pages.
        let reload = {
            let (st, tm, weak, pages, player) =
                (state.clone(), tracks_model.clone(), ui.as_weak(), pages.clone(), player.clone());
            move |mut lib: Library| {
                let Some(ui) = weak.upgrade() else { return };
                {
                    let mut s = st.borrow_mut();
                    lib.remote = true;
                    lib.remote_search = std::mem::take(&mut s.lib.remote_search);
                    lib.charts.lists = std::mem::take(&mut s.lib.charts.lists);
                    // Home, Feed and comments aren't in the database: what the engine
                    // fetched stays (the pages forget it when the account changes).
                    lib.home = std::mem::take(&mut s.lib.home);
                    lib.feed = std::mem::take(&mut s.lib.feed);
                    lib.comments = std::mem::take(&mut s.lib.comments);
                    // Search and chart rows fetched before the sync stay resolvable.
                    let fetched: Vec<model::Track> =
                        s.lib.catalog.iter().filter(|t| lib.track(t.id).is_none()).cloned().collect();
                    // A playlist the sync no longer lists (just unliked) stays resolvable while
                    // its page is open.
                    let carried: Vec<model::Playlist> =
                        s.lib.catalog_playlists.iter().chain(&s.lib.liked_playlists).cloned().collect();
                    lib.absorb(&fetched, &[], &carried);
                    lib.carry_users(&s.lib.users);
                    s.picked = vec![false; lib.tracks.len()];
                    s.liked = lib.tracks.iter().map(|t| t.id).collect();
                    // A sign-in, sign-out or switch changes the account card.
                    ui.set_account(match &lib.account {
                        Some(a) => {
                            let (avatar, has_avatar) = image_at(&lib, &a.avatar);
                            Account {
                                username: a.username.clone().into(),
                                handle: a.handle.clone().into(),
                                avatar,
                                has_avatar,
                            }
                        }
                        None => Account::default(),
                    });
                    s.lib = lib;
                    show_likes(&ui, &mut s, &tm);
                }
                let liked: Vec<i64> = st.borrow().lib.tracks.iter().map(|t| t.id).collect();
                player.act(|t| {
                    t.set_like_positions(liked);
                    vec![]
                });
                pages.library_changed();
            }
        };
        let pages = pages.clone();
        let likes_changed = {
            let (st, weak, pages) = (state.clone(), ui.as_weak(), pages.clone());
            move |change: &dyn Fn(&mut likes_state::LikesStatus)| {
                let Some(ui) = weak.upgrade() else { return };
                {
                    let mut s = st.borrow_mut();
                    change(&mut s.likes);
                    likes_header(&ui, &s);
                    set_likes_actions(&ui, &s);
                }
                pages.likes_status_changed();
            }
        };
        let scbot = scbot.clone();
        services::install_ui(move |event| match event {
            services::ServiceEvent::Library(lib) => reload(*lib),
            services::ServiceEvent::LikesSync(e) => likes_changed(&|l| l.apply(&e)),
            services::ServiceEvent::LikesReset => likes_changed(&|l| l.reset()),
            other => {
                scbot.service_event(&other);
                pages.service_event(other)
            }
        });
        let on_mac = s.clone();
        // macOS hands the link to the running app as an Apple event (url_scheme.rs).
        #[cfg(target_os = "macos")]
        if !url_scheme::install(move |url| {
            if signin::is_callback(&url) {
                on_mac.handle_callback(url);
            } else if applinks::is_open_link(&url) {
                applinks::deliver(url);
            }
        }) {
            swiftcloud_core::diag!("[signin] the URL handler was already installed");
        }
        #[cfg(not(target_os = "macos"))]
        drop(on_mac);
        s.sync_library();
    }
    // The browser sign-in comes back as a swiftcloud:// link, and a second launch asks for
    // this window, over one socket (see signin.rs).
    let mut listening = false;
    if services.is_some() || single_instance {
        let callbacks = services.clone();
        let url_weak = ui.as_weak();
        let activate_weak = ui.as_weak();
        let on_url = move |url: String| {
            if applinks::is_open_link(&url) {
                applinks::deliver(url);
            } else if let Some(s) = &callbacks {
                s.handle_callback(url);
            }
            // The user answered in the browser; the result (or the wait's end) belongs in
            // front, not behind the browser that still fills the screen.
            let weak = url_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    raise(&ui);
                }
            });
        };
        let on_activate = move || {
            let weak = activate_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    raise(&ui);
                }
            });
        };
        match signin::listen(on_url, on_activate) {
            Ok(()) => listening = true,
            Err(e) => swiftcloud_core::diag!("[signin] not listening for callbacks: {e}"),
        }
    }
    // The welcome card: every ordinary launch until it is closed with "Don't show this
    // again"; test windows only with `--open welcome`.
    let welcome_asked = opts.open.as_deref() == Some("welcome");
    ui.set_welcome_shown(
        welcome_asked || (single_instance && !opts.parity && opts.state.is_none() && !prefs.welcome_done()),
    );
    {
        let prefs = prefs.clone();
        ui.on_welcome_continue(move |dont_show| {
            if dont_show && !welcome_asked {
                prefs.set_welcome_done();
            }
        });
    }
    ui.on_welcome_profile(|| {
        if let Err(e) = signin::open_browser("https://github.com/legend") {
            swiftcloud_core::diag!("[welcome] couldn't open the browser: {e}");
        }
    });
    if let Some(key) = opts.open.as_deref().filter(|k| *k != "welcome") {
        pages.open_launch(key);
    }
    // swiftcloud://open links open what they point to, as if pasted into Search.
    {
        let pages = pages.clone();
        applinks::set_handler(move |url| pages.open_soundcloud_link(&url));
    }
    if let Some(url) = opening.take() {
        applinks::deliver(url);
    }
    // SWIFTCLOUD_LOG_PLAYER=1 logs the engine's events without playing anything (a restored session).
    controller::log_events(opts.play.is_some() || std::env::var_os("SWIFTCLOUD_LOG_PLAYER").is_some());
    if let Some(id) = opts.play {
        pages.debug_play(id);
    }

    // macOS chrome once the native window exists (winit creates it when the event loop
    // runs), then follow its key state.
    // The remembered window and sidebar come back only for a run that saves them (`may_save`
    // is false for second instances, screenshot runs and scratch databases); --window wins
    // over the remembered frame and leaves it alone.
    let remember_frame = may_save && !opts.window_given;
    let restored_frame = remember_frame.then(|| prefs.window_frame()).flatten();
    match restored_frame {
        Some(frame) => window_keeper::apply(&ui, frame),
        None => ui.window().set_size(slint::LogicalSize::new(opts.width, opts.height)),
    }
    if let Some(w) = opts.sidebar_width.or_else(|| may_save.then(|| prefs.sidebar_width()).flatten()) {
        ui.set_sidebar_w(w as f32);
    }
    ui.set_sidebar_hidden(opts.hide_sidebar);
    if may_save {
        let prefs = prefs.clone();
        ui.on_sidebar_resized(move |w| prefs.set_sidebar_width(f64::from(w)));
    }
    let _frame_timer = (restored_frame.is_some() || remember_frame)
        .then(|| window_keeper::keep(&ui, prefs.clone(), restored_frame, remember_frame));
    focus::install(&ui);
    let _bench = opts.bench_scroll.map(|seconds| bench::start(&ui, seconds));
    // SWIFTCLOUD_CAPTURE=path: record the frames and the scroll offset of this run (the
    // user's one drag through their library) for the page tooling.
    let _capture = std::env::var_os("SWIFTCLOUD_CAPTURE").map(|_| capture::start(&ui));
    // The system's AirPlay picker goes over the bar's glyph (the native window may not exist
    // yet: it is tried again for a few seconds).
    #[cfg(target_os = "macos")]
    {
        let weak = ui.as_weak();
        ui.global::<Look>().on_airplay_placed(move |x, y, width, height| {
            let frame = airplay::Frame { x: x.into(), y: y.into(), width: width.into(), height: height.into() };
            place_airplay(
                weak.clone(),
                frame,
                40,
                AIRPLAY_PLACED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
            );
        });
    }
    // The toolbar is the title bar: its empty space moves the window, and a double-click
    // runs the system's title-bar action (zoom on other platforms).
    {
        let weak = ui.as_weak();
        ui.on_window_drag(move || {
            use slint::winit_030::WinitWindowAccessor;
            let Some(ui) = weak.upgrade() else { return };
            ui.window().with_winit_window(|w| {
                let _ = w.drag_window();
            });
        });
        let weak = ui.as_weak();
        ui.on_window_double_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            #[cfg(target_os = "macos")]
            macos::title_bar_double_click(ui.window());
            #[cfg(not(target_os = "macos"))]
            {
                let zoomed = ui.window().is_maximized();
                ui.window().set_maximized(!zoomed);
            }
        });
    }
    // Settings › Appearance, before the first frame. Parity and forced-state captures are
    // handed no settings; the fixture has none saved (SWIFTCLOUD_APPEARANCE dresses it).
    {
        let plain = opts.parity || opts.state.is_some();
        let folders = appearance::Folders::for_run(
            database.as_ref().and_then(|d| d.default_downloads_root().parent().map(PathBuf::from)).as_deref(),
            database.as_ref().is_some_and(|d| !plain && d.can_save()),
        );
        let pages = pages.clone();
        let a = appearance::install(&ui, (!plain).then(|| prefs.clone()), folders, move |t| pages.toast_error(t));
        if let Ok(spec) = std::env::var("SWIFTCLOUD_APPEARANCE") {
            if !plain && database.is_none() {
                a.dress(&spec);
            }
        }
    }
    ui.show()?;
    // The backdrop goes behind the window as soon as it exists (and is dropped again if
    // this Windows doesn't draw one).
    #[cfg(windows)]
    let _backdrop_timer = backdrop::install(&ui);
    #[cfg(target_os = "macos")]
    let chrome_timer = {
        let weak = ui.as_weak();
        let dark = appearance;
        // Stops once the window is set up: left running, it woke the process 60 times a
        // second for nothing.
        let t = std::rc::Rc::new(slint::Timer::default());
        let this = std::rc::Rc::downgrade(&t);
        let tries = std::cell::Cell::new(0);
        let surfaces = native_materials.then(|| materials::Surfaces::new(&ui));
        t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(16), move || {
            let Some(ui) = weak.upgrade() else { return };
            if tries.get() >= 0 && macos::setup_window(ui.window(), dark) {
                tries.set(-1);
                if let Some(t) = this.upgrade() {
                    t.stop();
                }
                if let Some(s) = &surfaces {
                    s.install(&ui);
                }
                if std::env::var_os("SWIFTCLOUD_DEBUG_HIT").is_some() {
                    let weak = ui.as_weak();
                    slint::Timer::single_shot(std::time::Duration::from_millis(1500), move || {
                        if let Some(ui) = weak.upgrade() {
                            macos::debug_hit_test(ui.window());
                        }
                    });
                }
            } else if tries.get() >= 0 {
                tries.set(tries.get() + 1);
            }
        });
        t
    };
    // The window's active state: macOS follows the key state on a timer (its state isn't an
    // event here; --focused/--unfocused force it). Elsewhere Look.active never changes (see
    // its setup above), so there is nothing to follow.
    #[cfg(target_os = "macos")]
    let active_timer = {
        let t = slint::Timer::default();
        if opts.focused.is_none() {
            let weak = ui.as_weak();
            t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(250), move || {
                let Some(ui) = weak.upgrade() else { return };
                let Some(key) = macos::is_key(ui.window()) else { return };
                let look = ui.global::<Look>();
                if look.get_active() != key {
                    look.set_active(key);
                }
            });
        }
        t
    };
    slint::run_event_loop()?;
    #[cfg(target_os = "macos")]
    drop(active_timer);
    scbot.quit();
    lastfm.quit();
    pages.save_sound();
    capture::flush_now();
    appearance::finish();
    player.save_now();
    if listening {
        signin::cleanup();
    }
    // Last: a downloaded update replaces this install (and, after Restart, starts).
    updater.at_quit();
    #[cfg(target_os = "macos")]
    drop(chrome_timer);
    Ok(())
}

#[cfg(test)]
mod appearance_tests {
    use super::look;

    #[test]
    fn dark_unless_a_flag_or_a_screenshot_run_leaves_it() {
        assert_eq!(look(None, false), Some(true), "dark is the default");
        assert_eq!(look(Some(true), false), Some(true));
        assert_eq!(look(Some(false), false), Some(false), "--light leaves it");
        assert_eq!(look(None, true), Some(false), "parity and fixture runs stay light");
        assert_eq!(look(Some(true), true), Some(true), "--dark still darkens them");
    }
}
