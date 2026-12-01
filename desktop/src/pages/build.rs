//! Page builders: one per page, each filling the `Pages` global from the Library with
//! the SwiftUI page's wording, empty states and ordering.

use std::rc::Rc;

use slint::{Color, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use super::{eq, s, track_item, Inner, List, Want};
use crate::model::{self, Playlist, Track, User};
use crate::nav::{Page, Route, Section};
use crate::{
    AccountRow, Card, Chip, CommentItem, DownloadRow, EmptyInfo, EqBandItem, EqGridLine, EqView, FeedItem, GenreTile,
    HeroData, LikerItem, PageKind, PageTrack, ShelfData, StatItem, State, UnavailableRow, WaveComment,
};

/// What the hero's play button and "current" reflect.
#[derive(Clone, Debug, PartialEq)]
pub enum HeroKey {
    None,
    /// Plays from this page's list (queue context).
    Context(String),
    /// The track page's track.
    Track(i64),
}

use crate::track_view::{sorted_filtered, SORTS};

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// `rows` as the model a repeater already shows, when it has as many rows: the rows that
/// differ are set in place, so the repeater keeps its items (and the control being dragged
/// in one). A new model, which rebuilds the items, only when the length changes.
fn reuse<T: Clone + PartialEq + 'static>(old: ModelRc<T>, rows: Vec<T>) -> ModelRc<T> {
    use slint::Model;
    if let Some(shown) = old.as_any().downcast_ref::<VecModel<T>>() {
        if shown.row_count() == rows.len() {
            for (i, row) in rows.into_iter().enumerate() {
                if shown.row_data(i).as_ref() != Some(&row) {
                    shown.set_row_data(i, row);
                }
            }
            return old;
        }
    }
    model(rows)
}

fn chips(labels: &[&str], on: usize) -> ModelRc<Chip> {
    model(labels.iter().enumerate().map(|(i, l)| Chip { label: s(*l), on: i == on, ..Default::default() }).collect())
}

fn empty(symbol: &str, title: &str, message: &str, action: &str) -> EmptyInfo {
    EmptyInfo { show: true, symbol: s(symbol), title: s(title), message: s(message), action: s(action) }
}

/// The points an image is drawn at (`Artwork(size:)` in the SwiftUI pages): the size
/// decides which SoundCloud size is fetched.
pub mod side {
    pub const ROW: f32 = 38.0;
    pub const QUEUE: f32 = 34.0;
    pub const CARD: f32 = 160.0;
    pub const HERO: f32 = 220.0;
    pub const FEED: f32 = 120.0;
    pub const SMALL_AVATAR: f32 = 20.0;
    pub const COMMENT: f32 = 32.0;
    /// The avatars on the waveform (at 1x and 2x the same 64 px bucket as COMMENT, so one
    /// fetch serves both).
    pub const MARKER: f32 = 14.0;
    pub const DOWNLOAD: f32 = 36.0;
    pub const ACCOUNT: f32 = 32.0;
}

/// Artwork for a view `side` points wide: an image URL (`art.rs`: the placeholder until
/// it has loaded) or a path in the fixture's folder, loaded once.
pub fn art(inner: &mut Inner, st: &State, rel: &Option<String>, side: f32) -> (Image, bool) {
    let Some(r) = rel else { return (Image::default(), false) };
    if crate::art::is_remote(r) {
        return crate::art::cover(r, side);
    }
    if let Some(hit) = inner.art.get(r) {
        return hit.clone();
    }
    let v = crate::image_at(&st.lib, rel);
    inner.art.insert(r.clone(), v.clone());
    v
}

/// The avatars on a track's waveform (`WaveformScrubber.commentMarkers`): its timed
/// comments, with the avatar of whoever wrote each.
pub fn wave_comments(inner: &mut Inner, st: &State, track: i64) -> Vec<WaveComment> {
    let lib = &st.lib;
    super::waves::timed(lib.comments.iter().filter(|c| c.track_id == track))
        .into_iter()
        .map(|c| {
            let user = lib.user(c.user_id);
            let (image, has_image) = art(inner, st, &user.and_then(|u| u.avatar.clone()), side::MARKER);
            let at_ms = c.at_ms.unwrap_or(0);
            WaveComment {
                at_ms: i32::try_from(at_ms).unwrap_or(i32::MAX),
                image,
                has_image,
                user: s(user.map(|u| u.username.clone()).unwrap_or("Someone".into())),
                at: s(model::time(at_ms)),
                body: s(c.body.clone()),
            }
        })
        .collect()
}

/// ArtworkBackdrop without a blur filter: a 6 x 6 average of the cover that smooth
/// upscaling turns into a soft colour field.
fn backdrop(img: &Image) -> Image {
    let Some(px) = img.to_rgba8() else { return Image::default() };
    let (w, h) = (px.width() as usize, px.height() as usize);
    if w == 0 || h == 0 {
        return Image::default();
    }
    const N: usize = 6;
    let src = px.as_slice();
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(N as u32, N as u32);
    let dst = out.make_mut_slice();
    for by in 0..N {
        for bx in 0..N {
            let (x0, x1) = (bx * w / N, ((bx + 1) * w / N).max(bx * w / N + 1));
            let (y0, y1) = (by * h / N, ((by + 1) * h / N).max(by * h / N + 1));
            let mut acc = [0u64; 4];
            let mut n = 0u64;
            for y in (y0..y1.min(h)).step_by(2) {
                for x in (x0..x1.min(w)).step_by(2) {
                    let p = src[y * w + x];
                    acc[0] += u64::from(p.r);
                    acc[1] += u64::from(p.g);
                    acc[2] += u64::from(p.b);
                    acc[3] += u64::from(p.a);
                    n += 1;
                }
            }
            let n = n.max(1);
            dst[by * N + bx] = Rgba8Pixel {
                r: (acc[0] / n) as u8,
                g: (acc[1] / n) as u8,
                b: (acc[2] / n) as u8,
                a: (acc[3] / n) as u8,
            };
        }
    }
    Image::from_rgba8(out)
}

fn page_track(inner: &mut Inner, st: &State, t: &Track, number: Option<usize>, peaks: bool, lazy: bool) -> PageTrack {
    let wave = if peaks {
        let samples = match &st.lib.now_playing {
            Some(n) if n.track.id == t.id && !n.waveform.is_empty() => model::peaks(&n.waveform, 120),
            _ => inner.waves.peaks(t, 120, st.lib.remote),
        };
        model(samples)
    } else {
        ModelRc::default()
    };
    PageTrack {
        item: track_item(inner, st, t, number, (!lazy).then_some(if peaks { side::FEED } else { side::ROW })),
        key: if t.local { SharedString::new() } else { s(format!("track:{}", t.id)) },
        artist_key: t.user_id.map(|u| s(format!("user:{u}"))).unwrap_or_default(),
        genre: s(t.genre.clone().unwrap_or_default()),
        comments: s(t.comments.filter(|c| *c > 0).map(model::compact).unwrap_or_default()),
        peaks: wave,
        wave_ms: i32::try_from(t.duration_ms).unwrap_or(0),
    }
}

/// Lists longer than this don't put an image in every row's model (`covers.rs`).
const LAZY_COVERS_OVER: usize = 60;

/// How a page list's rows look: an index column, waveform peaks (Feed).
#[derive(Clone, Copy)]
struct Rows {
    numbered: bool,
    peaks: bool,
}

/// Put a track list on the page ("main" / "side" / "extra"); `queue` is its play
/// context and Up Next title.
fn set_list(
    inner: &mut Inner,
    st: &State,
    g: &crate::Pages,
    name: &'static str,
    tracks: Vec<Track>,
    (context, title): (&str, &str),
    Rows { numbered, peaks }: Rows,
) {
    // A long list's rows look their covers up as they scroll into view; a short one (and
    // the Feed's big cards) carries them.
    let lazy = name == "main" && !peaks && tracks.len() > LAZY_COVERS_OVER;
    let mut rows: Vec<PageTrack> = tracks
        .iter()
        .enumerate()
        .map(|(i, t)| page_track(inner, st, t, numbered.then_some(i + 1), peaks, lazy))
        .collect();
    // The selection survives a rebuild of the same list (new rows drop it).
    if inner.selection_list == name {
        inner.selection.fit(tracks.len());
        for &r in &inner.selection.rows {
            if let Some(row) = rows.get_mut(r) {
                row.item.selected = true;
            }
        }
    }
    crate::covers::set(name, tracks.iter().map(|t| t.artwork.clone()).collect());
    let m = Rc::new(VecModel::from(rows));
    match name {
        "main" => {
            g.set_main_tracks(ModelRc::from(m.clone()));
            // TrackList: the index column fits the longest number.
            let digits = tracks.len().to_string().len().max(2);
            g.set_number_width(digits as f32 * 8.0 + 10.0);
            g.set_numbered(numbered);
        }
        "side" => g.set_side_tracks(ModelRc::from(m.clone())),
        _ => g.set_extra_tracks(ModelRc::from(m.clone())),
    }
    inner.lists.insert(name, List { tracks, context: context.into(), title: title.into(), model: m });
}

/// A track's description or a profile's bio, as the Markdown it is (TrackPage / ProfileView
/// show `Text(LocalizedStringKey(d))`). None or only blanks: nothing.
fn set_description(g: &crate::Pages, text: Option<&str>) {
    let text = text.filter(|t| !t.trim().is_empty());
    g.set_has_description(text.is_some());
    g.set_description(text.map(crate::markdown::styled).unwrap_or_default());
}

fn playlist_card(inner: &mut Inner, st: &State, p: &Playlist) -> Card {
    // No cover of its own: the first track's (PlaylistCard's fallbackCover), else the one
    // the engine fetches for it.
    let cover = inner
        .playlist_covers
        .cover(p, st.lib.remote, || p.track_ids.iter().find_map(|id| st.lib.track(*id)?.artwork.clone()));
    let (image, has_image) = art(inner, st, &cover, side::CARD);
    let owner = p.owner.and_then(|o| st.lib.user(o)).map(|u| u.username.clone());
    let subtitle = if p.system {
        p.description.clone().unwrap_or_default()
    } else {
        let mut parts = Vec::new();
        if p.album {
            parts.push("Album".to_string());
        }
        parts.extend(owner);
        if parts.is_empty() || !p.album {
            parts.push(model::plural(p.count(), "track"));
        }
        parts.join(" · ")
    };
    let key = format!("playlist:{}", p.id);
    let (current, playing) = card_playing(inner, st, &key);
    Card {
        key: s(key),
        title: s(p.title.clone()),
        subtitle: s(subtitle),
        image,
        has_image,
        round: false,
        symbol: s(if p.album { "square.stack" } else { "music.note.list" }),
        verified: false,
        current,
        playing,
    }
}

fn user_card(inner: &mut Inner, st: &State, u: &User) -> Card {
    let (image, has_image) = art(inner, st, &u.avatar, side::CARD);
    Card {
        key: s(format!("user:{}", u.id)),
        title: s(u.username.clone()),
        subtitle: s(u.followers.map(|f| format!("{} followers", model::compact(f))).unwrap_or_default()),
        image,
        has_image,
        round: true,
        symbol: s("person.fill"),
        verified: u.verified,
        ..Default::default()
    }
}

fn track_card(inner: &mut Inner, st: &State, t: &Track) -> Card {
    let (image, has_image) = art(inner, st, &t.artwork, side::CARD);
    let key = format!("track:{}", t.id);
    let (current, playing) = card_playing(inner, st, &key);
    Card {
        key: s(key),
        title: s(t.title.clone()),
        subtitle: s(t.artist.clone()),
        image,
        has_image,
        symbol: s("music.note"),
        current,
        playing,
        ..Default::default()
    }
}

fn shelf(title: &str, subtitle: &str, see_all: &str, cards: Vec<Card>, users: bool) -> ShelfData {
    ShelfData { title: s(title), subtitle: s(subtitle), see_all: s(see_all), cards: model(cards), users }
}

fn hue_color(h: f32, sat: f32, val: f32) -> Color {
    let h = (h.fract() + 1.0).fract() * 6.0;
    let c = val * sat;
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = val - c;
    let u = |v: f32| ((v + m) * 255.0).round() as u8;
    Color::from_rgb_u8(u(r), u(g), u(b))
}

/// The order of Unavailable's All: the newest change of status first. (The fixture says only
/// the day.)
pub fn unavailable_newest(entries: &[model::Unavailable]) -> Vec<usize> {
    let day = |e: &model::Unavailable| e.restored_at.clone().unwrap_or_else(|| e.first_seen.clone());
    let mut order: Vec<usize> = (0..entries.len()).collect();
    // Stable: what changed together stays as it was listed.
    order.sort_by(|&a, &b| {
        let (a, b) = (&entries[a], &entries[b]);
        b.updated.cmp(&a.updated).then_with(|| day(b).cmp(&day(a)))
    });
    order
}

/// Indices into `entries` per Unavailable group: Liked Tracks, then each playlist by
/// title (UnavailableView.groups).
pub fn unavailable_groups(entries: &[model::Unavailable]) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    let likes: Vec<usize> = (0..entries.len()).filter(|&i| entries[i].playlist.is_none()).collect();
    if !likes.is_empty() {
        out.push(likes);
    }
    let mut lists: Vec<(String, i64)> =
        entries.iter().filter_map(|e| Some((e.playlist_title.clone().unwrap_or_default(), e.playlist?))).collect();
    lists.sort_by_key(|(t, id)| (t.to_lowercase(), *id));
    lists.dedup();
    for (_, id) in lists {
        out.push((0..entries.len()).filter(|&i| entries[i].playlist == Some(id)).collect());
    }
    out
}

fn greeting(name: Option<&str>) -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let hour = (secs / 3600) % 24;
    let part = match hour {
        0..=4 => "Good night",
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        _ => "Good evening",
    };
    match name {
        Some(n) => format!("{part}, {n}"),
        None => part.to_string(),
    }
}

// ---------------------------------------------------------------- pages

/// Build `page` into the global; returns its kind and the toolbar title.
pub fn page(inner: &mut Inner, st: &State, g: &crate::Pages, page: &Page) -> (PageKind, String) {
    // Filter, sort and picks belong to one page (SwiftUI @State).
    if inner.last_page.as_ref() != Some(page) {
        inner.filter.clear();
        inner.picks.clear();
        inner.selection.clear();
        inner.selection_list.clear();
        inner.sort = if *page == Page::Root(Section::LocalFiles) { 2 } else { 0 };
        inner.last_page = Some(page.clone());
    }
    inner.lists.clear();
    let held = (g.get_cards(), g.get_shelves());
    g.set_selected_count(inner.selection.rows.len() as i32);
    crate::covers::clear_pages();
    inner.hero_key = HeroKey::None;
    g.set_main_tracks(ModelRc::default());
    g.set_side_tracks(ModelRc::default());
    g.set_extra_tracks(ModelRc::default());
    g.set_chips(ModelRc::default());
    g.set_loading_label(SharedString::new());
    g.set_cards(ModelRc::default());
    g.set_shelves(ModelRc::default());
    g.set_hero(HeroData::default());
    g.set_backdrop(Image::default());
    g.set_empty(EmptyInfo::default());
    g.set_title(SharedString::new());
    g.set_subtitle(SharedString::new());
    g.set_note(SharedString::new());
    set_description(g, None);
    g.set_picked_count(0);
    g.set_remove_from(SharedString::new());
    g.set_sort_title(s(SORTS[inner.sort.min(SORTS.len() - 1)]));
    g.set_phase(0);
    g.set_paged(0);
    g.set_grid_min(140.0);
    g.set_related_loading(false);
    super::feed::reset(g);
    g.set_settings(model(super::settings::rows(inner, st)));
    super::show_rows(&g.get_accounts(), account_rows(inner, st), |m| g.set_accounts(m));
    let (kind, title) = match page {
        Page::Root(section) => match section {
            Section::Home => home(inner, st, g),
            Section::Feed => feed(inner, st, g),
            Section::Charts => charts(inner, st, g),
            Section::Search => search(inner, st, g),
            Section::Profile => profile(inner, st, g, None),
            Section::Likes => likes(inner, st, g),
            Section::Playlists => playlists(inner, st, g, false),
            Section::Albums => playlists(inner, st, g, true),
            Section::Following => following(inner, st, g),
            Section::History => history(inner, st, g),
            Section::Unavailable => unavailable(inner, st, g),
            Section::Downloads => downloads(inner, st, g),
            Section::LocalFiles => local_files(inner, st, g),
            Section::Equalizer => {
                eq_view(inner, g, st.audio);
                (PageKind::Equalizer, "Equalizer".into())
            }
            Section::Playlist(id) => playlist(inner, st, g, *id),
        },
        Page::Pushed(Route::Playlist(id)) => playlist(inner, st, g, *id),
        Page::Pushed(Route::Track(id)) => track(inner, st, g, *id),
        Page::Pushed(Route::User(id)) => profile(inner, st, g, Some(*id)),
        Page::Pushed(Route::Followers(id)) => user_list(inner, st, g, *id, true),
        Page::Pushed(Route::Followings(id)) => user_list(inner, st, g, *id, false),
    };
    hold_cards(g, held);
    // The select-all bar and the hero's "Add N to Playlist" reflect the list as built now
    // (a new page's picks were just cleared).
    let n = inner.lists.get("main").map_or(0, |l| l.tracks.len());
    let picked = inner.lists.get("main").map_or(0, |l| l.tracks.iter().filter(|t| inner.picks.contains(&t.id)).count());
    g.set_picked_count(picked as i32);
    g.set_select_all_state(if picked == 0 {
        0
    } else if picked == n {
        1
    } else {
        2
    });
    g.set_select_all_label(format!("Select all {}", model::grouped(n)).into());
    (kind, title)
}

/// Liked Tracks: its list lives in the window (parity-tuned layout); here only the states
/// that replace it (`LikesView.body`): signed out, the first sync, nothing liked yet.
fn likes(inner: &mut Inner, st: &State, g: &crate::Pages) -> (PageKind, String) {
    use crate::likes_state::{self, LikesView};
    // --state / --signed-out show a state over the fixture's likes.
    let mut status = st.likes.clone();
    let mut tracks = st.lib.tracks.len();
    match inner.phase {
        1 => status.syncing = true,
        2 => status.error = Some("Couldn't reach SoundCloud. Check your connection and try again.".into()),
        _ => {}
    }
    if inner.phase != 0 || inner.demo_signed_out {
        tracks = 0;
    }
    match likes_state::view(inner.signed_in && !inner.demo_signed_out, tracks, &status) {
        LikesView::List => {}
        LikesView::SignedOut => g.set_empty(empty(
            "heart",
            "Your likes live here",
            "Sign in to sync the tracks you've liked on SoundCloud.",
            "Sign In",
        )),
        LikesView::Loading => {
            g.set_phase(1);
            g.set_loading_label(s(likes_state::LOADING_LABEL));
        }
        LikesView::Empty { message } => g.set_empty(empty("heart", "No liked tracks yet", &message, "")),
    }
    (PageKind::Likes, "Liked Tracks".into())
}

fn home(inner: &mut Inner, st: &State, g: &crate::Pages) -> (PageKind, String) {
    let lib = &st.lib;
    g.set_title(s(greeting(lib.account.as_ref().map(|a| a.username.as_str()))));
    // The engine's rows (loading / failed while there are none; Swift's HomeMemo keeps
    // them 15 minutes).
    let mut phase = inner.phase;
    if lib.remote {
        let has_rows = !lib.home.selections.is_empty() || !lib.home.trending.is_empty();
        let waiting = super::feed::home_phase(inner, has_rows);
        phase = if waiting != 0 { waiting } else { phase };
    }
    g.set_phase(phase);
    let recent: Vec<Track> = lib.tracks_for(&inner.history).into_iter().take(8).collect();
    let all_history = lib.tracks_for(&inner.history);
    set_list(inner, st, g, "side", recent, ("history", "Recently Played"), Rows { numbered: false, peaks: false });
    if let Some(l) = inner.lists.get_mut("side") {
        l.tracks = all_history; // a tile plays the whole history from there
    }
    let mut shelves = Vec::new();
    for sel in &lib.home.selections {
        let playlists: Vec<Card> =
            lib.playlists_for(&sel.playlists).into_iter().map(|p| playlist_card(inner, st, p)).collect();
        let users: Vec<Card> =
            sel.users.iter().filter_map(|id| lib.user(*id)).map(|u| user_card(inner, st, u)).collect();
        let sub = sel.description.clone().unwrap_or_default();
        if !playlists.is_empty() {
            shelves.push(shelf(&sel.title, &sub, "", playlists, false));
        } else if !users.is_empty() {
            shelves.push(shelf(&sel.title, &sub, "", users, true));
        }
    }
    let trending: Vec<Card> = lib.tracks_for(&lib.home.trending).iter().map(|t| track_card(inner, st, t)).collect();
    if !trending.is_empty() {
        shelves.push(shelf("Trending on SoundCloud", "What everyone's playing right now", "charts", trending, false));
    }
    let own: Vec<Card> = lib.playlists.iter().filter(|p| !p.album).map(|p| playlist_card(inner, st, p)).collect();
    if !own.is_empty() {
        shelves.push(shelf("Your Playlists", "", "playlists", own, false));
    }
    if phase != 0 {
        shelves.clear();
    }
    g.set_shelves(model(shelves));
    (PageKind::Home, "Home".into())
}

fn feed(inner: &mut Inner, st: &State, g: &crate::Pages) -> (PageKind, String) {
    let lib = &st.lib;
    if !inner.signed_in {
        g.set_empty(empty(
            "rectangle.stack",
            "Your feed",
            "Sign in to see new tracks and reposts from people you follow.",
            "Sign In",
        ));
        return (PageKind::Feed, "Feed".into());
    }
    let mut phase = inner.phase;
    if lib.remote {
        let waiting = super::feed::feed_phase(inner, !lib.feed.is_empty());
        phase = if waiting != 0 { waiting } else { phase };
    }
    g.set_phase(phase);
    if lib.feed.is_empty() && !(lib.remote && phase != 0) {
        g.set_empty(empty("rectangle.stack", "Nothing new", "Follow more artists to fill your feed.", ""));
    }
    let mut tracks = Vec::new();
    let mut items = Vec::new();
    for e in &lib.feed {
        let Some(actor) = lib.user(e.actor) else { continue };
        let (actor_image, actor_has_image) = art(inner, st, &actor.avatar, side::SMALL_AVATAR);
        let playlist = e.playlist.and_then(|id| lib.playlist(id));
        let verb = match e.kind.as_str() {
            "track" => "posted a track",
            "track_repost" => "reposted a track",
            "playlist" if playlist.is_some_and(|p| p.album) => "released an album",
            "playlist" => "posted a playlist",
            "playlist_repost" => "reposted a playlist",
            "track_like" => "liked a track",
            "playlist_like" => "liked a playlist",
            _ => "shared",
        };
        let mut item = FeedItem {
            actor: s(actor.username.clone()),
            actor_key: s(format!("user:{}", actor.id)),
            actor_image,
            actor_has_image,
            actor_verified: actor.verified,
            verb: s(verb),
            ago: s(e.ago.clone()),
            repost: e.kind.ends_with("repost"),
            caption: s(e.caption.clone().unwrap_or_default()),
            track: -1,
            ..Default::default()
        };
        if let Some(t) = e.track.and_then(|id| lib.track(id)) {
            item.track = tracks.len() as i32;
            tracks.push(t.clone());
        } else if let Some(p) = playlist {
            item.playlist = playlist_card(inner, st, p);
            item.playlist_kind = s(if p.album { "ALBUM" } else { "PLAYLIST" });
            item.playlist_owner = s(p.owner.and_then(|o| lib.user(o)).map(|u| u.username.clone()).unwrap_or_default());
            item.playlist_count = s(model::plural(p.count(), "track"));
        } else {
            continue;
        }
        items.push(item);
    }
    set_list(inner, st, g, "main", tracks, ("feed", "Feed"), Rows { numbered: false, peaks: true });
    g.set_feed(model(items));
    super::feed::props(inner, st, g, None);
    (PageKind::Feed, "Feed".into())
}

/// The genres the Charts picker offers for `kind`: Buzzing has its own short list with
/// the engine (`Catalog.chartGenres(kind:)`); the fixture and a signed-out database keep
/// the library's.
pub fn chart_genres(lib: &model::Library, kind: &str) -> Vec<model::Genre> {
    if lib.remote && kind == "buzzing" {
        return swiftcloud_core::catalog::chart_genres(kind)
            .iter()
            .map(|g| model::Genre { id: g.id.to_string(), name: g.name.to_string() })
            .collect();
    }
    let mut genres = lib.charts.genres.clone();
    if genres.is_empty() {
        genres.push(model::Genre { id: "all-music".into(), name: "All music genres".into() });
    }
    genres
}

/// The picker's index for `genre` (a slug of the other kind) under `kind`:
/// `Catalog.chartGenre(_:kind:)`, so Soul stays R&B and anything else falls back to the
/// first genre.
pub fn chart_genre_index(lib: &model::Library, genre: &str, kind: &str) -> usize {
    let genres = chart_genres(lib, kind);
    let slug = if lib.remote { swiftcloud_core::catalog::chart_genre(genre, kind) } else { genre };
    genres.iter().position(|g| g.id == slug).unwrap_or(0)
}

fn charts(inner: &mut Inner, st: &State, g: &crate::Pages) -> (PageKind, String) {
    let lib = &st.lib;
    let kind = if inner.charts_kind == 1 { "buzzing" } else { "trending" };
    let genres = chart_genres(lib, kind);
    let gi = inner.charts_genre.min(genres.len() - 1);
    g.set_chips(chips(&["Trending", "Buzzing"], inner.charts_kind.min(1)));
    g.set_genres(model(genres.iter().map(|x| s(x.name.clone())).collect()));
    g.set_genre(gi as i32);
    g.set_subtitle(s(if kind == "buzzing" {
        "New artists picking up speed, picked by SoundCloud"
    } else {
        "Rising fast this week"
    }));
    g.set_phase(inner.phase);
    let tracks = lib.chart(kind, &genres[gi].id);
    if lib.remote && tracks.is_empty() {
        let want = Want::Chart(kind.to_string(), genres[gi].id.clone());
        g.set_phase(inner.fetch_phase(want));
    }
    if tracks.is_empty() {
        g.set_empty(empty(
            "chart.line.uptrend.xyaxis",
            "Nothing charting",
            "SoundCloud has no chart for this genre right now.",
            "",
        ));
    }
    let title = format!("{} · {}", if kind == "buzzing" { "Buzzing" } else { "Trending" }, genres[gi].name);
    set_list(
        inner,
        st,
        g,
        "main",
        tracks,
        (&format!("charts:{kind}:{}", genres[gi].id), &title),
        Rows { numbered: true, peaks: false },
    );
    (PageKind::Charts, "Charts".into())
}

fn search(inner: &mut Inner, st: &State, g: &crate::Pages) -> (PageKind, String) {
    let lib = &st.lib;
    let q = inner.router.search_query.clone();
    g.set_query(s(q.clone()));
    if q.is_empty() {
        g.set_recent(model(inner.recent.iter().map(|r| s(r.clone())).collect()));
        let genres: Vec<&model::Genre> = lib.charts.genres.iter().skip(1).collect();
        let n = lib.charts.genres.len().max(1) as f32;
        let tiles = genres
            .iter()
            .enumerate()
            .map(|(i, x)| {
                let hue = i as f32 / n;
                GenreTile {
                    name: s(x.name.clone()),
                    top: hue_color(hue, 0.65, 0.75),
                    bottom: hue_color(hue + 0.08, 0.7, 0.45),
                }
            })
            .collect();
        g.set_genre_tiles(model(tiles));
        return (PageKind::Search, "Search".into());
    }
    g.set_phase(inner.phase);
    // A pasted link opens what it points to (`search.rs` resolves it): "Opening link…"
    // until then, and the empty state when it points at nothing.
    if let Some(url) = super::search::link(&q) {
        g.set_loading_label(s("Opening link…"));
        let failed = || {
            empty(
                "link",
                "That link didn't resolve to anything.",
                "Links open the track, user or playlist they point to.",
                "",
            )
        };
        if !lib.remote || inner.fetches.get(&Want::Resolve(url.clone()).key()) == Some(&super::Fetch::Failed) {
            g.set_empty(failed());
        } else {
            g.set_phase(inner.fetch_phase(Want::Resolve(url)));
        }
        return (PageKind::Search, q);
    }
    let scope = inner.search_scope.min(4);
    g.set_chips(chips(&["Top Results", "Tracks", "People", "Playlists", "Albums"], scope));
    let context = format!("search:{q}");
    let title = format!("Search: {q}");
    // With the engine each scope but Top Results pages by its own category.
    if lib.remote && scope > 0 {
        let view = super::search::scope_view(inner, &q, scope);
        let waiting = |g: &crate::Pages, empty_state: EmptyInfo, none: bool| match (&view.error, view.loading, none) {
            (Some(e), _, true) => {
                g.set_phase(2);
                g.set_error_text(s(e.clone()));
            }
            (None, true, true) => g.set_phase(1),
            (None, false, true) if view.loaded => g.set_empty(empty_state),
            _ => {}
        };
        match scope {
            1 => {
                let tracks = lib.tracks_for(&view.ids);
                waiting(g, empty("magnifyingglass", &format!("No tracks for “{q}”"), "", ""), tracks.is_empty());
                set_list(inner, st, g, "main", tracks, (&context, &title), Rows { numbered: true, peaks: false });
            }
            2 => {
                let cards: Vec<Card> =
                    view.ids.iter().filter_map(|id| lib.user(*id)).map(|u| user_card(inner, st, u)).collect();
                waiting(g, empty("person", "No people found", "", ""), cards.is_empty());
                g.set_cards(model(cards));
            }
            _ => {
                let cards: Vec<Card> =
                    lib.playlists_for(&view.ids).into_iter().map(|p| playlist_card(inner, st, p)).collect();
                waiting(g, empty("music.note.list", "Nothing found", "", ""), cards.is_empty());
                g.set_cards(model(cards));
            }
        }
        set_footer(g, &view);
        return (PageKind::Search, q);
    }
    if lib.remote && !lib.remote_search.contains_key(&q) {
        g.set_phase(inner.fetch_phase(Want::Search(q.clone())));
    }
    let r = lib.search(&q);
    match scope {
        0 => {
            if r.tracks.is_empty() && r.users.is_empty() && r.playlists.is_empty() {
                g.set_empty(empty(
                    "magnifyingglass",
                    &format!("No results for “{q}”"),
                    "Check the spelling or try fewer words.",
                    "",
                ));
            }
            set_list(
                inner,
                st,
                g,
                "side",
                r.library.into_iter().take(5).collect(),
                (&context, &title),
                Rows { numbered: false, peaks: false },
            );
            set_list(
                inner,
                st,
                g,
                "main",
                r.tracks.into_iter().take(8).collect(),
                (&context, &title),
                Rows { numbered: false, peaks: false },
            );
            let mut shelves = Vec::new();
            let users: Vec<Card> = r.users.iter().map(|u| user_card(inner, st, u)).collect();
            if !users.is_empty() {
                shelves.push(shelf("People", "", "scope:2", users, true));
            }
            let lists: Vec<Card> = r.playlists.iter().map(|p| playlist_card(inner, st, p)).collect();
            if !lists.is_empty() {
                shelves.push(shelf("Playlists & Albums", "", "scope:3", lists, false));
            }
            g.set_shelves(model(shelves));
        }
        1 => {
            if r.tracks.is_empty() {
                g.set_empty(empty("magnifyingglass", &format!("No tracks for “{q}”"), "", ""));
            }
            set_list(inner, st, g, "main", r.tracks, (&context, &title), Rows { numbered: true, peaks: false });
        }
        2 => {
            if r.users.is_empty() {
                g.set_empty(empty("person", "No people found", "", ""));
            }
            let cards = r.users.iter().map(|u| user_card(inner, st, u)).collect();
            g.set_cards(model(cards));
        }
        _ => {
            let albums = scope == 4;
            let cards: Vec<Card> =
                r.playlists.iter().filter(|p| p.album == albums).map(|p| playlist_card(inner, st, p)).collect();
            if cards.is_empty() {
                g.set_empty(empty("music.note.list", "Nothing found", "", ""));
            }
            g.set_cards(model(cards));
        }
    }
    (PageKind::Search, q)
}

/// The banner at `url`, and once it has been drawn, always: the decoded-image memory evicts
/// the oldest images while others land, and a banner that fell out of it would blink back
/// to the gradient until it was decoded again.
pub(super) fn held_banner(inner: &mut Inner, url: &str) -> (Image, bool) {
    let (image, ready) = crate::art::banner(url);
    if ready {
        inner.banner = Some((url.to_string(), image.clone()));
        return (image, true);
    }
    match &inner.banner {
        Some((held, kept)) if held == url => (kept.clone(), true),
        _ => (image, false),
    }
}

const PROFILE_TABS: [&str; 6] = ["Popular", "Tracks", "Albums", "Playlists", "Reposts", "Likes"];

/// The ids a profile tab shows, from the fixture's user.
fn fixture_tab(user: &User, tab: usize) -> Vec<i64> {
    match tab {
        0 => &user.popular,
        1 => &user.tracks,
        2 => &user.albums,
        3 => &user.playlists,
        4 => &user.reposts,
        _ => &user.likes,
    }
    .clone()
}

fn profile(inner: &mut Inner, st: &State, g: &crate::Pages, id: Option<i64>) -> (PageKind, String) {
    let lib = &st.lib;
    let kind = if id.is_some() { PageKind::User } else { PageKind::Profile };
    let me_id = lib.account.as_ref().and_then(|a| a.user_id);
    let target = id.or(me_id).filter(|_| inner.signed_in || id.is_some());
    // With the engine the profile loads from the network (ProfileView.load): the cached user
    // shows at once, an unknown one waits for the fetch.
    let engine = lib.remote;
    let (load_phase, load_error) = match target.filter(|_| engine) {
        Some(t) => super::people::profile_load(inner, t),
        None => (0, String::new()),
    };
    let Some(user) = target.and_then(|id| lib.user(id)) else {
        if load_phase != 0 {
            g.set_phase(load_phase);
            g.set_error_text(s(load_error));
        } else if id.is_none() && !inner.signed_in {
            g.set_empty(empty(
                "person.crop.circle",
                "Your profile",
                "Sign in to see your SoundCloud profile.",
                "Sign In",
            ));
        } else {
            g.set_empty(empty(
                "exclamationmark.triangle",
                "Couldn't load this",
                "This profile isn't in the library.",
                "",
            ));
        }
        return (kind, "Profile".into());
    };
    g.set_phase(inner.phase);
    let own = Some(user.id) == me_id;
    let (popular, related, loaded) = if engine {
        super::people::profile_parts(inner, user.id)
    } else {
        (user.popular.clone(), user.related.clone(), true)
    };
    // No popular tracks (a listener account): the first tab with content (tracks, then
    // playlists, then likes), once the profile has loaded.
    let tab = inner.profile_tab.unwrap_or(if !loaded || !popular.is_empty() {
        0
    } else if engine {
        match (user.track_count.unwrap_or(0) > 0, user.playlist_count.unwrap_or(0) > 0) {
            (true, _) => 1,
            (_, true) => 3,
            _ => 5,
        }
    } else if !user.tracks.is_empty() {
        1
    } else if !user.playlists.is_empty() {
        3
    } else {
        5
    });
    inner.remote.profile_shown = tab;
    // The tab's rows: the fixture's ids, or the engine's pages (Popular is the load's).
    let view = if !engine {
        super::people::ListView { ids: fixture_tab(user, tab), loaded: true, ..Default::default() }
    } else if tab == 0 {
        super::people::ListView { ids: popular.clone(), loaded, ..Default::default() }
    } else {
        super::people::tab_view(inner, user.id, tab)
    };
    let (image, has_image) = art(inner, st, &user.avatar, side::HERO);
    let line: Vec<String> =
        [user.full_name.clone().filter(|n| *n != user.username), user.location.clone()].into_iter().flatten().collect();
    // Followers and following open their lists (UserListView).
    let link = |what: &str| if engine { format!("{what}:{}", user.id) } else { String::new() };
    let mut counts = vec![
        StatItem {
            text: s(user.followers.map(model::compact).unwrap_or("–".into())),
            symbol: s("followers"),
            key: s(link("followers")),
        },
        StatItem {
            text: s(user.followings.map(model::compact).unwrap_or("–".into())),
            symbol: s("following"),
            key: s(link("followings")),
        },
    ];
    if let Some(t) = user.track_count {
        counts.push(StatItem { text: s(model::compact(t)), symbol: s("tracks"), ..Default::default() });
    }
    let track_tab = matches!(tab, 0 | 1 | 4 | 5);
    let context = format!("user:{}:{}", user.id, PROFILE_TABS[tab]);
    // Without a banner (or until it is here) the header draws its gradient; it is the same
    // header either way, so nothing here may depend on the banner existing.
    let (banner, banner_ready) = match &user.banner {
        Some(url) if crate::art::is_remote(url) => held_banner(inner, url),
        _ => (Image::default(), false),
    };
    let hero = HeroData {
        kind: s(if own { "YOUR PROFILE" } else { "PROFILE" }),
        title: s(user.username.clone()),
        verified: user.verified,
        image: image.clone(),
        has_image,
        round: true,
        line: s(line.join(" · ")),
        // The bio is Markdown, drawn from `Pages.description`.
        markdown: true,
        counts: model(counts),
        own,
        following: inner.following.contains(&user.id),
        can_play: !popular.is_empty() || (track_tab && !view.ids.is_empty()),
        banner_ready,
        banner,
        ..Default::default()
    };
    let links = super::people::profile_links(inner, user.id);
    let rows: Vec<crate::LinkRow> = links
        .chunks(4)
        .map(|row| crate::LinkRow {
            links: model(
                row.iter()
                    .map(|(title, url, mail)| crate::LinkChip {
                        title: s(title.clone()),
                        url: s(url.clone()),
                        mail: *mail,
                    })
                    .collect(),
            ),
        })
        .collect();
    g.set_links(model(rows));
    inner.hero_key = HeroKey::Context(context.clone());
    g.set_hero(hero);
    set_description(g, user.description.as_deref());
    // The banner header has no backdrop (Swift's `withBanner`).
    g.set_backdrop(Image::default());
    g.set_chips(chips(&PROFILE_TABS, tab));
    if track_tab {
        let tracks = lib.tracks_for(&view.ids);
        let waiting = engine && !view.loaded;
        if tracks.is_empty() && !waiting {
            let (symbol, title) = match tab {
                4 => ("arrow.2.squarepath", "No reposts yet"),
                5 => ("heart", "No likes yet"),
                _ => ("waveform", "No tracks yet"),
            };
            match &view.error {
                // A failed tab says why (PagedLoader.error) instead of nothing.
                Some(e) => g.set_empty(empty("exclamationmark.triangle", title, e, "")),
                None => g.set_empty(empty(symbol, title, "", "")),
            }
        }
        let title = format!("{} · {}", user.username, PROFILE_TABS[tab]);
        set_list(inner, st, g, "main", tracks, (&context, &title), Rows { numbered: true, peaks: false });
    } else {
        let cards: Vec<Card> = lib.playlists_for(&view.ids).into_iter().map(|p| playlist_card(inner, st, p)).collect();
        let waiting = engine && !view.loaded;
        if cards.is_empty() && !waiting {
            let (symbol, title) =
                if tab == 2 { ("square.stack", "No albums yet") } else { ("music.note.list", "No playlists yet") };
            match &view.error {
                Some(e) => g.set_empty(empty("exclamationmark.triangle", title, e, "")),
                None => g.set_empty(empty(symbol, title, "", "")),
            }
        }
        g.set_cards(model(cards));
    }
    set_footer(g, &view);
    if tab == 0 {
        let related: Vec<Card> =
            related.iter().filter_map(|id| lib.user(*id)).map(|u| user_card(inner, st, u)).collect();
        if !related.is_empty() {
            g.set_shelves(model(vec![shelf("Fans Also Like", "", "", related, true)]));
        }
    }
    refresh_hero_playing(inner, st, g);
    (kind, user.username.clone())
}

/// The footer of a paged list: loading, or why the next page failed (`Pages.paged`).
fn set_footer(g: &crate::Pages, view: &super::people::ListView) {
    g.set_paged(view.footer());
    g.set_paged_error(s(view.more_error.clone().unwrap_or_default()));
}

fn playlists(inner: &mut Inner, st: &State, g: &crate::Pages, albums: bool) -> (PageKind, String) {
    let lib = &st.lib;
    let filter = inner.playlists_filter.min(2);
    g.set_chips(chips(&["All", "Created by You", "Liked"], filter));
    let own: Vec<&Playlist> = lib.playlists.iter().filter(|p| p.album == albums).collect();
    let liked: Vec<&Playlist> = lib
        .liked_playlists
        .iter()
        .chain(&lib.catalog_playlists)
        .filter(|p| p.album == albums && inner.liked_playlists.contains(&p.id))
        .collect();
    let items: Vec<&Playlist> = match filter {
        1 => own,
        2 => liked,
        _ => own.iter().copied().chain(liked.into_iter().filter(|l| !own.iter().any(|o| o.id == l.id))).collect(),
    };
    let noun = if albums { "album" } else { "playlist" };
    let title = if albums { "Albums" } else { "Playlists" };
    g.set_title(s(title));
    g.set_subtitle(s(model::plural(items.len(), noun)));
    g.set_phase(inner.phase);
    if items.is_empty() {
        g.set_empty(if albums {
            empty("square.stack", "No albums yet", "Create one, or like albums on SoundCloud.", "")
        } else {
            empty("music.note.list", "No playlists yet", "Create one, or like playlists on SoundCloud.", "")
        });
    }
    let cards = items.into_iter().map(|p| playlist_card(inner, st, p)).collect();
    g.set_cards(model(cards));
    (if albums { PageKind::Albums } else { PageKind::Playlists }, title.into())
}

fn following(inner: &mut Inner, st: &State, g: &crate::Pages) -> (PageKind, String) {
    let lib = &st.lib;
    g.set_title(s("Following"));
    g.set_subtitle(s(model::plural(inner.following.len(), "artist")));
    if !inner.signed_in {
        g.set_empty(empty("person.2", "Artists you follow", "Sign in to see who you follow.", "Sign In"));
        return (PageKind::Following, "Following".into());
    }
    if lib.remote {
        // FollowingView: the account's followings, paged from the server.
        if let Some(me) = lib.account.as_ref().and_then(|a| a.user_id) {
            let view = super::people::list_view(inner, me, false);
            // Unfollowed in this session drop out at once.
            let ids: Vec<i64> = view
                .ids
                .iter()
                .copied()
                .filter(|id| inner.following.contains(id) || inner.following.is_empty())
                .collect();
            user_list_cards(inner, st, g, ids, &view, "Nobody yet", "Artists you follow on SoundCloud appear here.");
            g.set_grid_min(140.0);
        }
        return (PageKind::Following, "Following".into());
    }
    g.set_phase(inner.phase);
    let followed: Vec<&User> =
        lib.following.iter().filter(|id| inner.following.contains(id)).filter_map(|id| lib.user(*id)).collect();
    let users: Vec<Card> = followed.into_iter().map(|u| user_card(inner, st, u)).collect();
    if users.is_empty() {
        g.set_empty(empty("person.2", "Nobody yet", "Artists you follow on SoundCloud appear here.", ""));
    }
    g.set_cards(model(users));
    (PageKind::Following, "Following".into())
}

/// The cards of a paged user list with its loading, error and empty states.
fn user_list_cards(
    inner: &mut Inner,
    st: &State,
    g: &crate::Pages,
    ids: Vec<i64>,
    view: &super::people::ListView,
    empty_title: &str,
    empty_message: &str,
) {
    let cards: Vec<Card> = ids.iter().filter_map(|id| st.lib.user(*id)).map(|u| user_card(inner, st, u)).collect();
    match (&view.error, view.loading, cards.is_empty()) {
        // The first page failed: the error state (ErrorStateView) with Try Again.
        (Some(e), _, true) => {
            g.set_phase(2);
            g.set_error_text(s(e.clone()));
        }
        (None, true, true) => g.set_phase(1),
        (None, false, true) if view.loaded => g.set_empty(empty("person.2", empty_title, empty_message, "")),
        _ => {}
    }
    g.set_cards(model(cards));
    set_footer(g, view);
}

/// Followers / Following of a user (UserListView).
fn user_list(inner: &mut Inner, st: &State, g: &crate::Pages, id: i64, followers: bool) -> (PageKind, String) {
    let title = if followers { "Followers" } else { "Following" };
    g.set_title(s(title));
    g.set_subtitle(s(st.lib.user(id).map(|u| u.username.clone()).unwrap_or_default()));
    g.set_grid_min(130.0);
    if st.lib.remote {
        let view = super::people::list_view(inner, id, followers);
        let ids = view.ids.clone();
        user_list_cards(inner, st, g, ids, &view, "Nobody yet", "");
    } else {
        g.set_empty(empty("person.2", "Nobody yet", "", ""));
    }
    (PageKind::Following, title.into())
}

fn history(inner: &mut Inner, st: &State, g: &crate::Pages) -> (PageKind, String) {
    let tracks = st.lib.tracks_for(&inner.history);
    g.set_title(s("History"));
    g.set_subtitle(s(model::plural(tracks.len(), "track")));
    if tracks.is_empty() {
        g.set_empty(empty("clock.arrow.circlepath", "Nothing played yet", "Tracks you play show up here.", ""));
    }
    set_list(inner, st, g, "main", tracks, ("history", "Recently Played"), Rows { numbered: false, peaks: false });
    (PageKind::History, "History".into())
}

fn unavailable(inner: &mut Inner, st: &State, g: &crate::Pages) -> (PageKind, String) {
    let entries = inner.unavailable.clone();
    let gone = |list: bool| entries.iter().filter(|e| e.restored_at.is_none() && e.playlist.is_some() == list).count();
    let (likes, lists) = (gone(false), gone(true));
    let back = entries.len() - likes - lists;
    let mut parts = Vec::new();
    if likes > 0 {
        parts.push(model::plural(likes, "liked track"));
    }
    if lists > 0 {
        parts.push(model::plural(lists, "playlist track"));
    }
    if back > 0 {
        parts.push(format!("{back} restored"));
    }
    g.set_title(s("Unavailable"));
    g.set_subtitle(s(if parts.is_empty() {
        "Tracks SoundCloud stopped serving".to_string()
    } else {
        parts.join(" · ")
    }));
    if entries.is_empty() {
        g.set_empty(empty(
            "checkmark.circle",
            "Everything's available",
            "Liked or playlisted tracks that get deleted, made private or taken down show up here.",
            "",
        ));
    }
    // Downloaded ones still play (their download is the only copy). One flat list of
    // lines, a title before each group's tracks: the page instantiates the ones in view
    // and looks their covers up per line (`covers.rs`).
    let mut playable = Vec::new();
    let mut lines = Vec::new();
    let mut covers = Vec::new();
    let all = inner.unavailable_all;
    g.set_chips(chips(&["By List", "All"], usize::from(all)));
    let groups = match all {
        true if !entries.is_empty() => vec![unavailable_newest(&entries)],
        true => Vec::new(),
        false => unavailable_groups(&entries),
    };
    for (group, rows) in groups.into_iter().enumerate() {
        let title = match entries[rows[0]].playlist {
            _ if all => "All".to_string(),
            None => "Liked Tracks".to_string(),
            Some(_) => entries[rows[0]].playlist_title.clone().filter(|t| !t.is_empty()).unwrap_or("Playlist".into()),
        };
        lines.push(UnavailableRow {
            header: true,
            title: s(format!("{title} · {}", rows.len())),
            ..Default::default()
        });
        covers.push(None);
        let end = rows.len() - 1;
        for (index, i) in rows.into_iter().enumerate() {
            let e = &entries[i];
            let mut playable_at = -1;
            if e.downloaded && e.title.is_some() {
                playable_at = playable.len() as i32;
                playable.push(Track {
                    id: e.track_id,
                    title: e.title.clone().unwrap_or_default(),
                    artist: e.artist.clone().unwrap_or_default(),
                    artwork: e.artwork.clone(),
                    downloaded: true,
                    duration_ms: e.duration_ms,
                    waveform_url: e.waveform_url.clone(),
                    ..Default::default()
                });
            }
            covers.push(e.artwork.clone());
            lines.push(UnavailableRow {
                title: s(e.title.clone().unwrap_or("Unknown track".into())),
                subtitle: s({
                    let who = e.artist.as_deref().unwrap_or("No details saved");
                    // Without the groups' titles, each says where it was.
                    let list = match e.playlist {
                        None => "Liked Tracks",
                        Some(_) => e.playlist_title.as_deref().filter(|t| !t.is_empty()).unwrap_or("Playlist"),
                    };
                    match all {
                        true => format!("{who} · {list} · id {}", e.track_id),
                        false => format!("{who} · id {}", e.track_id),
                    }
                }),
                withheld: e.reason == "withheld",
                restored: s(e.restored_at.as_deref().map(model::short_date).unwrap_or_default()),
                known: e.title.is_some(),
                blocked: matches!(e.reason.as_str(), "blocked" | "withheld"),
                noticed: s(model::short_date(&e.first_seen)),
                downloaded: e.downloaded,
                playable: playable_at,
                group: group as i32,
                index: index as i32,
                playlist: e.playlist.is_some(),
                last: index == end,
                ..Default::default()
            });
        }
    }
    crate::covers::set("unavail", covers);
    set_list(inner, st, g, "main", playable, ("unavailable", "Unavailable"), Rows { numbered: false, peaks: false });
    g.set_unavailable(model(lines));
    g.set_unavailable_removable(entries.iter().any(|e| !e.downloaded && e.restored_at.is_none()));
    (PageKind::Unavailable, "Unavailable".into())
}

fn downloads(inner: &mut Inner, st: &State, g: &crate::Pages) -> (PageKind, String) {
    let lib = &st.lib;
    let ready = lib.tracks_for(&lib.downloaded_ids());
    let active: Vec<model::DownloadStatus> = inner.downloads.iter().filter(|d| d.state != "failed").cloned().collect();
    let mut failed: Vec<model::DownloadStatus> =
        inner.downloads.iter().filter(|d| d.state == "failed").cloned().collect();
    failed.sort_by_key(|d| std::cmp::Reverse(d.track_id));
    g.set_title(s("Downloads"));
    g.set_subtitle(s(format!("{} · {}", model::plural(ready.len(), "track"), model::bytes(lib.downloads.total_bytes))));
    g.set_phase(if inner.phase == 1 { 1 } else { 0 });
    if ready.is_empty() && active.is_empty() && failed.is_empty() {
        g.set_empty(empty(
            "arrow.down.circle",
            "No downloads",
            "Download tracks or whole playlists from their … menu to listen offline.",
            "",
        ));
    }
    let running = active.iter().filter(|d| d.state != "paused").count();
    let (header, symbol) = if active.is_empty() {
        (format!("Failed · {}", model::plural(failed.len(), "track")), "exclamationmark.triangle.fill")
    } else if running > 0 {
        (format!("Downloading · {} left", model::plural(active.len(), "song")), "arrow.down.circle.fill")
    } else {
        (format!("Paused · {} left", model::plural(active.len(), "song")), "pause.circle.fill")
    };
    g.set_downloads_header(s(header));
    g.set_downloads_symbol(s(symbol));
    g.set_downloads_running(running > 0);
    g.set_note(s(if failed.is_empty() { "" } else { "failed" }));
    // Rows in the order of `inner.downloads` indices (the callbacks address them).
    let mut order: Vec<usize> = (0..inner.downloads.len()).filter(|&i| inner.downloads[i].state != "failed").collect();
    let mut failed_ix: Vec<usize> =
        (0..inner.downloads.len()).filter(|&i| inner.downloads[i].state == "failed").collect();
    failed_ix.sort_by_key(|&i| std::cmp::Reverse(inner.downloads[i].track_id));
    order.extend(failed_ix);
    // The page addresses rows by position; keep `inner.downloads` in shown order.
    let shown: Vec<model::DownloadStatus> = order.iter().map(|&i| inner.downloads[i].clone()).collect();
    inner.downloads = shown.clone();
    let rows = shown
        .iter()
        .map(|d| {
            let t = lib.track(d.track_id);
            let (image, has_image) = art(inner, st, &t.and_then(|t| t.artwork.clone()), side::DOWNLOAD);
            let pct = (d.progress * 100.0).round() as i32;
            let status = match d.state.as_str() {
                "queued" => d.message.clone().unwrap_or("Waiting…".into()),
                "paused" => "Paused".into(),
                "failed" => d.message.clone().unwrap_or("Failed".into()),
                _ if d.progress <= 0.02 && d.bytes == 0 => "Starting…".into(),
                _ => match d.eta_s.or_else(|| inner.services.as_ref().and_then(|s| s.eta(d.track_id))) {
                    Some(eta) if eta < 60.0 => format!("{pct}% · {} s left", eta.ceil() as i64),
                    Some(eta) => format!("{pct}% · {} min left", (eta / 60.0).ceil() as i64),
                    None => format!("{pct}% · {}", model::bytes(d.bytes)),
                },
            };
            DownloadRow {
                title: s(t.map(|t| t.title.clone()).unwrap_or(format!("Track {}", d.track_id))),
                image,
                has_image,
                state: s(d.state.clone()),
                status: s(status),
                progress: d.progress,
            }
        })
        .collect();
    g.set_downloads(model(rows));
    set_list(inner, st, g, "main", ready, ("downloads", "Downloads"), Rows { numbered: false, peaks: false });
    (PageKind::Downloads, "Downloads".into())
}

fn local_files(inner: &mut Inner, st: &State, g: &crate::Pages) -> (PageKind, String) {
    let lib = &st.lib;
    let all = lib.local_files.tracks.clone();
    g.set_title(s("Local Files"));
    g.set_subtitle(s(format!(
        "{} from {}",
        model::plural(all.len(), "track"),
        model::plural(lib.local_files.folders.len(), "folder")
    )));
    if all.is_empty() {
        g.set_empty(empty(
            "internaldrive",
            "Your own music",
            "Add a folder of MP3, AAC, FLAC, WAV or AIFF files, or drop one here.",
            "Add Folder…",
        ));
    }
    let shown = sorted_filtered(all, inner.sort, &inner.filter);
    set_list(inner, st, g, "main", shown, ("local", "Local Files"), Rows { numbered: false, peaks: false });
    (PageKind::LocalFiles, "Local Files".into())
}

fn playlist(inner: &mut Inner, st: &State, g: &crate::Pages, id: i64) -> (PageKind, String) {
    let lib = &st.lib;
    let Some(p) = lib.playlist(id).cloned() else {
        g.set_phase(2);
        g.set_error_text(s("This playlist isn't in the library."));
        return (PageKind::Playlist, "Playlist".into());
    };
    g.set_phase(inner.phase);
    let own = lib.owns(&p);
    let tracks = lib.playlist_tracks(&p);
    let local = tracks.iter().filter(|t| t.local).count();
    let owner = p.owner.and_then(|o| lib.user(o)).filter(|_| !p.system);
    let total: i64 = tracks.iter().map(|t| t.duration_ms).sum();
    let mut meta = vec![model::plural(p.count() + local, "track")];
    if total > 0 {
        meta.push(model::long_duration(total));
    }
    let cover = inner.playlist_covers.cover(&p, st.lib.remote, || tracks.iter().find_map(|t| t.artwork.clone()));
    let (image, has_image) = art(inner, st, &cover, side::HERO);
    let key = format!("playlist:{}", p.id);
    let stats = match p.likes.filter(|l| *l > 0) {
        Some(l) => vec![StatItem { symbol: s("heart.fill"), text: s(model::compact(l)), ..Default::default() }],
        None => vec![],
    };
    let hero = HeroData {
        kind: s(if p.system {
            "MIX"
        } else if p.album {
            "ALBUM"
        } else {
            "PLAYLIST"
        }),
        title: s(p.title.clone()),
        image: image.clone(),
        has_image,
        owner: s(owner.map(|u| u.username.clone()).unwrap_or_default()),
        owner_key: s(owner.map(|u| format!("user:{}", u.id)).unwrap_or_default()),
        meta: s(meta.join(" · ")),
        pill: s(if p.public { "" } else { "PRIVATE" }),
        pill_symbol: s("lock.fill"),
        description: s(p.description.clone().filter(|d| !d.contains("[ubc:main=")).unwrap_or_default()),
        stats: model(stats),
        own,
        liked: inner.liked_playlists.contains(&p.id),
        reposted: inner.reposted_playlists.contains(&p.id),
        can_play: !tracks.is_empty(),
        ..Default::default()
    };
    g.set_hero(hero);
    g.set_backdrop(backdrop(&image));
    if own {
        g.set_remove_from(s(p.title.clone()));
    }
    inner.hero_key = HeroKey::Context(key.clone());
    // Tracks the card didn't carry load in (a footer below the rows); once the playlist
    // is whole, what is still missing is unavailable (PlaylistView's note).
    let (more, more_count) = super::feed::playlist_more(inner, lib, &p);
    g.set_playlist_more(more);
    g.set_playlist_more_count(s(model::plural(more_count, "track")));
    if more == 0 && p.track_ids.len() > tracks.len() - local {
        g.set_note(s(format!(
            "{} tracks are unavailable (removed or private).",
            p.track_ids.len() - (tracks.len() - local)
        )));
    }
    let shown = sorted_filtered(tracks, inner.sort, &inner.filter);
    if shown.is_empty() && more == 0 {
        g.set_empty(empty("music.note.list", "No tracks", "This playlist is empty.", ""));
    }
    set_list(inner, st, g, "main", shown, (&key, &p.title), Rows { numbered: inner.sort == 0, peaks: false });
    refresh_hero_playing(inner, st, g);
    (PageKind::Playlist, p.title.clone())
}

fn track(inner: &mut Inner, st: &State, g: &crate::Pages, id: i64) -> (PageKind, String) {
    let lib = &st.lib;
    let Some(t) = lib.track(id).cloned() else {
        if lib.remote {
            // Not held: fetch it by id (loading, then the page or the error).
            let (phase, error) = super::detail::missing_track(inner, id);
            g.set_phase(phase);
            g.set_error_text(s(error));
        } else {
            g.set_phase(2);
            g.set_error_text(s("This track isn't in the library."));
        }
        return (PageKind::Track, "Track".into());
    };
    g.set_phase(inner.phase);
    if lib.remote {
        super::feed::want_comments(inner, t.id);
        super::detail::refresh_track(inner, t.id);
    }
    let user = t.user_id.and_then(|u| lib.user(u));
    let (image, has_image) = art(inner, st, &t.artwork, side::HERO);
    let (owner_image, owner_has_image) = art(inner, st, &user.and_then(|u| u.avatar.clone()), side::SMALL_AVATAR);
    let mut stats = Vec::new();
    for (symbol, v) in [
        ("play.fill", t.plays),
        ("heart.fill", t.likes),
        ("arrow.2.squarepath", t.reposts),
        ("text.bubble.fill", t.comments),
    ] {
        if let Some(v) = v {
            stats.push(StatItem { symbol: s(symbol), text: s(model::compact(v)), ..Default::default() });
        }
    }
    stats.push(StatItem { symbol: SharedString::new(), text: s(model::time(t.duration_ms)), ..Default::default() });
    let hero = HeroData {
        kind: s(if t.snippet { "TRACK · PREVIEW" } else { "TRACK" }),
        title: s(t.title.clone()),
        image: image.clone(),
        has_image,
        owner: s(user.map(|u| u.username.clone()).unwrap_or(t.artist.clone())),
        owner_key: s(user.map(|u| format!("user:{}", u.id)).unwrap_or_default()),
        owner_image,
        owner_has_image,
        meta: s(t.created.as_deref().map(model::short_date).unwrap_or_default()),
        pill: s(t.genre.clone().unwrap_or_default()),
        // The description goes in the main column (note), not the hero.
        stats: model(stats),
        liked: st.liked.contains(&t.id),
        reposted: st.reposted.contains(&t.id),
        can_play: !t.unavailable,
        duration: s(model::time(t.duration_ms)),
        ..Default::default()
    };
    g.set_hero(hero);
    g.set_backdrop(backdrop(&image));
    inner.hero_key = HeroKey::Track(t.id);
    set_description(g, t.description.as_deref());
    let samples = match &lib.now_playing {
        Some(n) if n.track.id == t.id && !n.waveform.is_empty() => model::peaks(&n.waveform, 160),
        _ => inner.waves.peaks(&t, 160, lib.remote),
    };
    g.set_peaks(model(samples));
    g.set_wave_ms(i32::try_from(t.duration_ms).unwrap_or(0));
    g.set_wave_comments(model(wave_comments(inner, st, t.id)));
    g.set_tags(model(t.tags.iter().map(|x| s(x.clone())).collect()));
    // "X, Y and 27.5K others like this track": the people the account follows among the
    // likers (signed in only: whom you follow is the account's).
    let likers = if lib.remote && inner.signed_in { super::detail::likers_of(inner, t.id) } else { Vec::new() };
    let likers: Vec<&model::User> = likers.iter().filter_map(|&u| lib.user(u)).collect();
    let mut faces = Vec::new();
    for u in &likers {
        let (image, has_image) = art(inner, st, &u.avatar, side::SMALL_AVATAR);
        faces.push(LikerItem { image, has_image, key: s(format!("user:{}", u.id)), name: s(u.username.clone()) });
    }
    super::show_rows(&g.get_liked_by(), faces, |m| g.set_liked_by(m));
    let names: Vec<&str> = likers.iter().map(|u| u.username.as_str()).collect();
    g.set_liked_by_line(liked_by_line(&names, t.likes.unwrap_or(0)));
    // Threads: each comment, then its replies.
    let me = lib.account.as_ref().and_then(|a| a.user_id);
    let all: Vec<&model::Comment> = lib.comments.iter().filter(|c| c.track_id == t.id).collect();
    let mut rows = Vec::new();
    for root in all.iter().filter(|c| c.parent.is_none()) {
        for c in std::iter::once(root).chain(all.iter().filter(|c| c.parent == Some(root.id))) {
            let u = lib.user(c.user_id);
            let (image, has_image) = art(inner, st, &u.and_then(|u| u.avatar.clone()), side::COMMENT);
            rows.push(CommentItem {
                user: s(u.map(|u| u.username.clone()).unwrap_or("Someone".into())),
                user_key: s(format!("user:{}", c.user_id)),
                image,
                has_image,
                verified: u.is_some_and(|u| u.verified),
                at: s(if c.parent.is_none() { c.at_ms.map(model::time).unwrap_or_default() } else { String::new() }),
                ago: s(c.ago.clone()),
                body: s(c.body.clone()),
                likes: s(if c.likes > 0 { c.likes.to_string() } else { String::new() }),
                liked: c.liked_by_me,
                reply: c.parent.is_some(),
                mine: Some(c.user_id) == me,
                key: s(c.id.to_string()),
                at_ms: s(c.at_ms.map(|ms| ms.to_string()).unwrap_or_default()),
            });
        }
    }
    let count = t.comments.unwrap_or(rows.len() as i64);
    g.set_comments_title(s(if count > 0 { format!("{} Comments", model::compact(count)) } else { "Comments".into() }));
    super::show_rows(&g.get_comments(), rows, |m| g.set_comments(m));
    super::feed::props(inner, st, g, Some(t.id));
    // Related: the engine's (`Catalog.related`: 20 of them, 12 listed, the queue holds all
    // 20); without it, the same artist or genre, most played first.
    let (related, all_related) = if lib.remote {
        let (ids, loading) = super::detail::related_of(inner, t.id);
        g.set_related_loading(loading && ids.is_empty());
        let all = lib.tracks_for(&ids);
        (all.iter().take(super::detail::RELATED_SHOWN).cloned().collect(), all)
    } else {
        let mut related: Vec<Track> = lib
            .tracks
            .iter()
            .chain(&lib.catalog)
            .filter(|r| {
                r.id != t.id && !r.unavailable && (r.user_id == t.user_id || (r.genre.is_some() && r.genre == t.genre))
            })
            .cloned()
            .collect();
        related.sort_by_key(|r| std::cmp::Reverse(r.plays.unwrap_or(0)));
        related.truncate(12);
        (related.clone(), related)
    };
    set_list(
        inner,
        st,
        g,
        "side",
        related,
        (&format!("related:{}", t.id), &format!("Related to {}", t.title)),
        Rows { numbered: false, peaks: false },
    );
    if let Some(l) = inner.lists.get_mut("side") {
        l.tracks = all_related; // a row plays the whole list from there
    }
    refresh_hero_playing(inner, st, g);
    (PageKind::Track, t.title.clone())
}

/// The liked-by sentence as one text that wraps like prose: the names bold, then the
/// words after them. Not links — Slint underlines every link, which reads as clutter in a
/// sentence; the faces beside it open the profiles. The names go through the Markdown
/// writer, which escapes whatever they contain.
fn liked_by_line(names: &[&str], likes: i64) -> slint::StyledText {
    use crate::markdown::{to_markdown, Span};
    let mut spans = Vec::new();
    for (i, name) in names.iter().enumerate() {
        if i > 0 {
            spans.push(Span { text: ", ".into(), ..Default::default() });
        }
        spans.push(Span { text: (*name).into(), bold: true, ..Default::default() });
    }
    spans.push(Span { text: format!(" {}", liked_by_rest(names.len(), likes)), ..Default::default() });
    let (md, plain) = to_markdown(&spans);
    slint::StyledText::from_markdown(&md).unwrap_or_else(|_| slint::StyledText::from_plain_text(&plain))
}

/// The words after the names: "and 27.5K others like this track", or for the names
/// alone "like(s) this track".
fn liked_by_rest(named: usize, likes: i64) -> String {
    let others = likes - named as i64;
    match (named, others) {
        (0, _) => String::new(),
        (_, 1) => "and 1 other like this track.".into(),
        (_, n) if n > 1 => format!("and {} others like this track.", model::compact(n)),
        (1, _) => "likes this track.".into(),
        _ => "like this track.".into(),
    }
}

/// Whether the queue `queue_context` is the list `context` (`playlist:<id>`…). A queue saved
/// by the Mac app names a playlist by its urn.
pub fn plays_from(queue_context: &str, st: &State, context: &str) -> bool {
    if queue_context == context {
        return true;
    }
    match Page::parse(context) {
        Some(Page::Pushed(Route::Playlist(id))) => {
            queue_context.strip_prefix("soundcloud:playlists:").is_some_and(|n| n.parse() == Ok(id))
                || (queue_context.starts_with("soundcloud:")
                    && st.lib.playlist(id).is_some_and(|p| p.urn.as_deref() == Some(queue_context)))
        }
        _ => false,
    }
}

/// A card's (current, playing): a playlist's while the queue was started from it (not
/// merely while it holds the playing track), a track's while it is the player's track.
pub fn card_playing(inner: &Inner, st: &State, key: &str) -> (bool, bool) {
    let current = match Page::parse(key) {
        Some(Page::Pushed(Route::Track(id))) => st.current == Some(id),
        Some(Page::Pushed(Route::Playlist(_))) => st.current.is_some() && plays_from(&inner.queue_context, st, key),
        _ => false,
    };
    (current, current && st.playing)
}

/// The cards on screen after the player changed queue, track or state: rows set in place.
pub fn refresh_cards_playing(inner: &Inner, st: &State, g: &crate::Pages) {
    use slint::Model;
    let refresh = |cards: ModelRc<Card>| {
        for (i, mut card) in cards.iter().enumerate() {
            let (current, playing) = card_playing(inner, st, &card.key);
            if (card.current, card.playing) != (current, playing) {
                (card.current, card.playing) = (current, playing);
                cards.set_row_data(i, card);
            }
        }
    };
    refresh(g.get_cards());
    g.get_shelves().iter().for_each(|shelf| refresh(shelf.cards));
}

/// A rebuild that lists the same cards goes into the models `held` from before it: starting
/// a card rebuilds Home (Jump Back In), and a new model would replace the card under the
/// pointer, whose button then takes no click until the pointer moves.
fn hold_cards(g: &crate::Pages, held: (ModelRc<Card>, ModelRc<ShelfData>)) {
    use slint::Model;
    let hold = |old: ModelRc<Card>, new: ModelRc<Card>| {
        let same = old.row_count() == new.row_count() && old.iter().zip(new.iter()).all(|(a, b)| a.key == b.key);
        if same {
            reuse(old, new.iter().collect())
        } else {
            new
        }
    };
    let (cards, shelves) = held;
    g.set_cards(hold(cards, g.get_cards()));
    let built: Vec<ShelfData> = g
        .get_shelves()
        .iter()
        .enumerate()
        .map(|(i, mut shelf)| {
            if let Some(old) = shelves.row_data(i).filter(|old| old.title == shelf.title && old.users == shelf.users) {
                shelf.cards = hold(old.cards, shelf.cards);
            }
            shelf
        })
        .collect();
    g.set_shelves(reuse(shelves, built));
}

/// Hero play button / waveform after the player changed track or state.
pub fn refresh_hero_playing(inner: &mut Inner, st: &State, g: &crate::Pages) {
    let current = match &inner.hero_key {
        HeroKey::None => return,
        HeroKey::Context(c) => plays_from(&inner.queue_context, st, c),
        HeroKey::Track(id) => st.current == Some(*id),
    };
    // The composer pins a new comment to the playhead while this track plays.
    if st.lib.remote && matches!(inner.hero_key, HeroKey::Track(_)) {
        g.set_comment_at(current && g.get_comment_replying().is_empty());
    }
    let mut hero = g.get_hero();
    let playing = current && st.playing;
    if hero.current != current || hero.playing != playing {
        hero.current = current;
        hero.playing = playing;
        g.set_hero(hero);
    }
}

pub fn eq_view(inner: &Inner, g: &crate::Pages, audio: eq::Audio) {
    let e = &inner.eq;
    let presets = e
        .presets
        .iter()
        .enumerate()
        .map(|(i, p)| Chip {
            label: s(p.name.clone()),
            on: i == e.selected,
            mark: i == e.selected && e.edited(),
            custom: !p.is_built_in,
        })
        .collect();
    let bands: Vec<EqBandItem> = e
        .current
        .bands
        .iter()
        .map(|b| {
            let (glo, ghi) = swiftcloud_core::eq::EqBand::GAIN_RANGE;
            EqBandItem {
                kind: s(b.kind.title()),
                frequency: s(eq::hz(b.frequency)),
                gain: s(eq::db(b.gain_db)),
                q: s(format!("{:.2}", b.q)),
                q_label: s(if b.kind == swiftcloud_core::eq::BandKind::Peaking { "Width (Q)" } else { "Slope (Q)" }),
                f01: eq::to_log01(b.frequency, swiftcloud_core::eq::EqBand::FREQUENCY_RANGE) as f32,
                g01: ((b.gain_db - glo) / (ghi - glo)) as f32,
                q01: eq::to_log01(b.q, swiftcloud_core::eq::EqBand::Q_RANGE) as f32,
                x01: eq::x01(b.frequency) as f32,
                y01: eq::y01(b.gain_db.clamp(-eq::RANGE_DB, eq::RANGE_DB)) as f32,
            }
        })
        .collect();
    let selected = e.band.filter(|&i| i < e.current.bands.len());
    let solo = selected
        .map(|i| {
            let p = swiftcloud_core::eq::EqPreset::new("", "", 0.0, vec![e.current.bands[i]]);
            eq::curve_path(&p, false)
        })
        .unwrap_or_default();
    let hz_lines = [20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10_000.0, 20_000.0]
        .into_iter()
        .map(|f: f64| EqGridLine {
            at: eq::x01(f) as f32,
            label: s(if f >= 1000.0 { format!("{}k", (f / 1000.0) as i64) } else { format!("{}", f as i64) }),
            zero: false,
        })
        .collect();
    let db_lines = [-12.0, -6.0, 0.0, 6.0, 12.0]
        .into_iter()
        .map(|d: f64| EqGridLine {
            at: eq::y01(d) as f32,
            label: s(if d == 0.0 { "0 dB".to_string() } else { format!("{d:+.0}") }),
            zero: d == 0.0,
        })
        .collect();
    let pre = e.current.preamp_db;
    let kinds = ["Bell", "Low Shelf", "High Shelf"];
    let kind_on = selected.map(|i| match e.current.bands[i].kind {
        swiftcloud_core::eq::BandKind::Peaking => 0,
        swiftcloud_core::eq::BandKind::LowShelf => 1,
        swiftcloud_core::eq::BandKind::HighShelf => 2,
    });
    let shown = g.get_eq();
    g.set_eq(EqView {
        enabled: e.enabled,
        status: s(e.status(audio)),
        presets: reuse(shown.presets, presets),
        bands: reuse(shown.bands, bands),
        selected: selected.map_or(-1, |i| i as i32),
        curve: s(eq::curve_path(&e.current, false)),
        fill: s(eq::curve_path(&e.current, true)),
        solo: s(solo),
        hz_lines: reuse(shown.hz_lines, hz_lines),
        db_lines: reuse(shown.db_lines, db_lines),
        preamp: s(eq::db(pre)),
        preamp01: e.preamp01() as f32,
        preamp_y: if pre.abs() >= 0.05 { eq::y01(pre) as f32 } else { -1.0 },
        edited: e.edited(),
        update_name: s(e.selected_custom().filter(|_| e.edited()).map(|p| p.name.clone()).unwrap_or_default()),
        can_add: e.can_add(),
        kinds: reuse(
            shown.kinds,
            kinds
                .iter()
                .enumerate()
                .map(|(i, k)| Chip { label: s(*k), on: Some(i) == kind_on, ..Default::default() })
                .collect(),
        ),
    });
}

fn account_rows(inner: &mut Inner, st: &State) -> Vec<AccountRow> {
    let lib = &st.lib;
    let active = lib.account.as_ref().map(|a| a.handle.clone());
    lib.accounts
        .iter()
        .map(|a| {
            let (image, has_image) = art(inner, st, &a.avatar, side::ACCOUNT);
            AccountRow {
                username: s(a.username.clone()),
                handle: s(a.handle.clone()),
                image,
                has_image,
                active: inner.signed_in && Some(&a.handle) == active.as_ref(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// soundcloud.com's sentence: the others counted without the named, the verb agreeing.
    #[test]
    fn the_liked_by_line_reads_like_the_site() {
        assert_eq!(liked_by_rest(3, 27_510), "and 27.5K others like this track.");
        assert_eq!(liked_by_rest(2, 3), "and 1 other like this track.");
        assert_eq!(liked_by_rest(1, 1), "likes this track.");
        assert_eq!(liked_by_rest(2, 2), "like this track.");
        // A like count older than the walk (it found more than it said): no "others".
        assert_eq!(liked_by_rest(3, 2), "like this track.");
        assert_eq!(liked_by_rest(0, 500), "");
    }

    #[test]
    fn all_of_unavailable_is_newest_change_first() {
        let e = |id, seen: &str, back: Option<&str>, updated| model::Unavailable {
            track_id: id,
            first_seen: seen.into(),
            restored_at: back.map(Into::into),
            updated,
            ..Default::default()
        };
        // Gone long ago and back today is the newest of them.
        let v =
            [e(1, "2026-03-01", None, 100), e(2, "2026-01-01", Some("2026-05-01"), 900), e(3, "2026-04-01", None, 400)];
        assert_eq!(unavailable_newest(&v), [1, 2, 0]);
        // Two of the same moment keep their order; without moments the days decide.
        let v = [e(1, "", None, 5), e(2, "", None, 5), e(3, "", None, 9)];
        assert_eq!(unavailable_newest(&v), [2, 0, 1]);
        let v = [e(1, "2026-03-01", None, 0), e(2, "2026-04-01", None, 0), e(3, "2026-01-01", Some("2026-05-01"), 0)];
        assert_eq!(unavailable_newest(&v), [2, 1, 0]);
        assert!(unavailable_newest(&[]).is_empty());
    }

    #[test]
    fn unavailable_groups_likes_first_then_playlists_by_title() {
        let e = |id, playlist: Option<i64>, title: &str| model::Unavailable {
            track_id: id,
            playlist,
            playlist_title: Some(title.into()),
            first_seen: "2026-01-01".into(),
            ..Default::default()
        };
        let v = vec![e(1, Some(7), "Zeta"), e(2, None, ""), e(3, Some(5), "alpha"), e(4, Some(7), "Zeta")];
        assert_eq!(unavailable_groups(&v), vec![vec![1], vec![2], vec![0, 3]]);
    }

    /// Buzzing has its own five genres with the engine; the picker keeps the genre when the
    /// other kind has it (Soul is R&B for Buzzing), else starts again at the first.
    #[test]
    fn buzzing_has_its_own_genres() {
        let mut lib = model::Library::empty();
        lib.charts.genres = swiftcloud_core::catalog::TRENDING_GENRES
            .iter()
            .map(|g| model::Genre { id: g.id.to_string(), name: g.name.to_string() })
            .collect();
        let names = |lib: &model::Library, kind| -> Vec<String> {
            chart_genres(lib, kind).into_iter().map(|g| g.name).collect()
        };
        // Without the engine the library's list serves both kinds.
        assert_eq!(names(&lib, "buzzing").len(), 29);
        lib.remote = true;
        assert_eq!(names(&lib, "buzzing"), ["Hip Hop & Rap", "Electronic", "Pop", "R&B", "Mexico"]);
        assert_eq!(names(&lib, "trending").len(), 29);
        assert_eq!(chart_genre_index(&lib, "soul", "buzzing"), 3, "Soul is R&B");
        assert_eq!(chart_genre_index(&lib, "pop", "buzzing"), 2);
        assert_eq!(chart_genre_index(&lib, "techno", "buzzing"), 0, "no such Buzzing genre: the first");
        assert_eq!(chart_genre_index(&lib, "r-b", "trending"), 0, "and back: trending has no R&B (Swift too)");
        assert_eq!(chart_genre_index(&lib, "hip-hop", "trending"), 1);
    }
}
