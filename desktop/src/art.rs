//! Covers, avatars and banners from the network (`Artwork.swift`'s `ArtworkLoader` and
//! `Artwork`, over the engine's `ImageCache`).
//!
//! A track, playlist or user holds its image URL (`model::Track.artwork`); a path in the
//! fixture's folder still works for the fixture and for Local Files. A page asks for the
//! image at the size it draws (`cover`): the URL is swapped for the SoundCloud size that
//! fits (120 / 300 / 500 px, bucketed like Swift's `Artwork.request`) and the image comes
//! from the memory cache, else the answer is a placeholder while a worker thread reads the
//! file from the cache folder (shared with the Mac app when the database is the app's own)
//! or fetches it, decodes it and shrinks it to the size asked for. Nothing here blocks the
//! UI thread. Landed images are collected and the window is told in bursts (`on_landed`),
//! so a page that shows a hundred covers is rebuilt a few times, not a hundred.
//!
//! Failures are remembered for the run (a dead URL isn't asked for on every rebuild);
//! `retry_failed` forgets them (Refresh, Try Again).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use swiftcloud_core::artwork::ImageCache;
use swiftcloud_core::model_util::{soundcloud_artwork, ArtworkSize};

/// Decoded images kept for the UI (`ArtworkLoader.memory.totalCostLimit` is 192 MB; the rows in view
/// hold their own, so this only has to cover going back over a page, and the process stays
/// flat however long the list scrolled). Half of what it was: a page of covers is a few MB,
/// and the app is meant to sit beside a game.
const MEMORY_BYTES: usize = 32 * 1024 * 1024;
/// Threads reading and fetching images.
const WORKERS: usize = 6;
/// Landed images reach the window at most this often.
const REFRESH_EVERY: Duration = Duration::from_millis(150);
const RETRY_AFTER: Duration = Duration::from_secs(20);
/// The key of a smaller copy shown until the image itself is here.
const STAND_IN: char = '~';

/// Where the Mac app keeps its image files (`~/Library/Caches/NativeCloud/artwork`; on
/// Linux `$XDG_CACHE_HOME` or `~/.cache`, on Windows `%LOCALAPPDATA%`: `storage::caches_root`).
pub fn cache_dir() -> PathBuf {
    crate::storage::caches_root().join("artwork")
}

/// The image folder of this run; a scratch one goes when the run does.
pub struct Folder {
    scratch: Option<PathBuf>,
}

impl Drop for Folder {
    fn drop(&mut self) {
        if let Some(dir) = self.scratch.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Start the image workers on the database `store`. The Mac app's own folder when the
/// database is the app's (`own_db`: the files are shared, nothing is fetched twice), else
/// a scratch folder; `network` false reads only what is on disk.
pub fn start(
    store: Arc<swiftcloud_core::cache::CacheStore>,
    client: Arc<swiftcloud_core::api::ApiClient>,
    own_db: bool,
    network: bool,
) -> Folder {
    let (dir, scratch) = match own_db {
        true => (cache_dir(), None),
        false => {
            let dir = std::env::temp_dir().join(format!("swiftcloud-artwork-{}", std::process::id()));
            (dir.clone(), Some(dir))
        }
    };
    install(Arc::new(ImageCache::new(client, store, dir).with_network(network)));
    Folder { scratch }
}

/// An image URL (as opposed to a file in the fixture's folder).
pub fn is_remote(s: &str) -> bool {
    s.starts_with("https://") || s.starts_with("http://")
}

/// `Artwork.request`: the URL to ask for and the pixel size to decode to for a view `side`
/// points wide on a display of `scale` pixels per point. Sizes are bucketed to steps of 64
/// (at least 64) so small layout changes don't refetch; up to 120 px is SoundCloud's small
/// size, up to 300 the medium one, anything bigger the large (500 px).
pub fn request_for(url: &str, side: f32, scale: f32) -> (String, u32) {
    let raw = (side * scale.max(1.0)) as u32;
    let px = (raw.div_ceil(64) * 64).max(64);
    let size = match px {
        ..=120 => ArtworkSize::Small,
        121..=300 => ArtworkSize::Medium,
        _ => ArtworkSize::Large,
    };
    (soundcloud_artwork(url, size), px)
}

fn key_of(url: &str, px: u32) -> String {
    format!("{px}|{url}")
}

// ---------------------------------------------------------------- workers

struct Request {
    key: String,
    url: String,
    /// Other copies of the same image (the URL as given, the other sizes): read from the
    /// cache folder when `url` itself can't be had (offline, or the host refuses it).
    alts: Vec<String>,
    px: u32,
    card: bool,
    /// The page build that asked: the newest page is served first.
    batch: u64,
    seq: u64,
}

#[derive(Default)]
struct Queue {
    items: Vec<Request>,
    /// Keys queued or being worked on.
    pending: HashSet<String>,
    /// When it failed: asked for again after `RETRY_AFTER` (the network was away).
    failed: HashMap<String, std::time::Instant>,
    batch: u64,
    seq: u64,
}

impl Queue {
    /// The newest batch first, within it in the order asked.
    fn pop(&mut self) -> Option<Request> {
        let best = self.items.iter().enumerate().max_by_key(|(_, r)| (r.batch, std::cmp::Reverse(r.seq)))?.0;
        Some(self.items.swap_remove(best))
    }
}

struct Landed {
    key: String,
    /// None: it couldn't be read, fetched or decoded.
    pixels: Option<SharedPixelBuffer<Rgba8Pixel>>,
}

struct Shared {
    cache: Arc<ImageCache>,
    queue: Mutex<Queue>,
    wake: Condvar,
    done: Mutex<Vec<Landed>>,
}

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

/// Start the workers on `cache` (once per process). Without it, only local files show.
pub fn install(cache: Arc<ImageCache>) {
    let shared = Arc::new(Shared {
        cache,
        queue: Mutex::new(Queue::default()),
        wake: Condvar::new(),
        done: Mutex::new(Vec::new()),
    });
    if SHARED.set(shared.clone()).is_err() {
        return;
    }
    for n in 0..WORKERS {
        let shared = shared.clone();
        let _ = std::thread::Builder::new().name(format!("swiftcloud-art-{n}")).spawn(move || work(&shared));
    }
}

fn work(shared: &Shared) {
    loop {
        let req = {
            let mut q = shared.queue.lock().unwrap();
            loop {
                if let Some(r) = q.pop() {
                    break r;
                }
                q = shared.wake.wait(q).unwrap();
            }
        };
        // It has to be fetched, and a smaller copy is at hand: that one first.
        if !req.card && shared.cache.cached_path(&req.url).is_none() {
            let small = req.alts.iter().find_map(|alt| shared.cache.cached(alt));
            if let Some(img) = small.and_then(|b| image::load_from_memory(&b).ok()) {
                let (w, h) = (img.width().min(req.px), img.height().min(req.px));
                let rgba = img.thumbnail(w, h).to_rgba8();
                let pixels =
                    SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height());
                shared
                    .done
                    .lock()
                    .unwrap()
                    .push(Landed { key: format!("{STAND_IN}{}", req.key), pixels: Some(pixels) });
                let _ = slint::invoke_from_event_loop(drain);
            }
        }
        let pixels = match req.card {
            true => source(&shared.cache, &req.url, &req.alts).map(|img| card(&img, req.px, scale_of(&req.key))),
            false => load(&shared.cache, &req.url, &req.alts, req.px),
        };
        // A decoded image stays "pending" until the UI thread has it in `MEMORY` (`drain`):
        // rows ask for their cover on every evaluation, and an image that is decoded but not
        // yet taken would otherwise be fetched and decoded again for each ask.
        if pixels.is_none() {
            let mut q = shared.queue.lock().unwrap();
            q.pending.remove(&req.key);
            q.failed.insert(req.key.clone(), std::time::Instant::now());
        }
        shared.done.lock().unwrap().push(Landed { key: req.key, pixels });
        let _ = slint::invoke_from_event_loop(drain);
    }
}

/// `ArtworkLoader.downsample` over `ImageCache.data`: the image of `url` decoded and
/// shrunk to fit `px` (never enlarged), as RGBA.
fn load(cache: &ImageCache, url: &str, alts: &[String], px: u32) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let mut img = source(cache, url, alts)?;
    if img.width().max(img.height()) > px {
        img = img.thumbnail(px, px);
    }
    let rgba = img.to_rgba8();
    Some(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height()))
}

fn source(cache: &ImageCache, url: &str, alts: &[String]) -> Option<image::DynamicImage> {
    let bytes = cache.data(url).or_else(|| alts.iter().find_map(|alt| cache.cached(alt)))?;
    image::load_from_memory(&bytes).ok()
}

/// A cover as a card shows it: `px` a side, its corners round (premultiplied). The renderer
/// then only copies it; scaling and clipping each cover in each frame is what a page of them
/// can't afford.
fn card(img: &image::DynamicImage, px: u32, scale: f32) -> SharedPixelBuffer<Rgba8Pixel> {
    use image::imageops::FilterType;
    // Well over the size, an average first: a filter alone would pick single pixels.
    let small = if img.width().min(img.height()) > px * 2 { img.thumbnail_exact(px * 2, px * 2) } else { img.clone() };
    let mut rgba = small.resize_to_fill(px, px, FilterType::Triangle).to_rgba8();
    let r = (CARD_RADIUS * scale).min(px as f32 / 2.0);
    let n = r.ceil() as u32;
    for (x, y) in (0..n).flat_map(|y| (0..n).map(move |x| (x, y))) {
        let (dx, dy) = (r - x as f32 - 0.5, r - y as f32 - 0.5);
        let inside = (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
        if inside < 1.0 {
            for (cx, cy) in [(x, y), (px - 1 - x, y), (x, px - 1 - y), (px - 1 - x, px - 1 - y)] {
                let p = rgba.get_pixel_mut(cx, cy);
                p.0[3] = (f32::from(p.0[3]) * inside).round() as u8;
            }
        }
    }
    for p in rgba.pixels_mut() {
        let [r, g, b, a] = p.0;
        if a < 255 {
            let k = |v: u8| ((u16::from(v) * u16::from(a) + 127) / 255) as u8;
            p.0 = [k(r), k(g), k(b), a];
        }
    }
    SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), px, px)
}

/// `Theme.radius-m`.
const CARD_RADIUS: f32 = 10.0;

fn card_key(url: &str, px: u32, scale: f32) -> String {
    format!("card|{scale}|{}", key_of(url, px))
}

fn scale_of(key: &str) -> f32 {
    key.split('|').nth(1).and_then(|s| s.parse().ok()).unwrap_or(1.0)
}

/// Ask for an image unless it is on its way or already failed.
fn request(key: &str, url: &str, alts: Vec<String>, px: u32, card: bool) {
    let Some(shared) = SHARED.get() else { return };
    let mut q = shared.queue.lock().unwrap();
    if q.pending.contains(key) || q.failed.get(key).is_some_and(|at| at.elapsed() < RETRY_AFTER) {
        return;
    }
    q.pending.insert(key.to_string());
    q.seq += 1;
    let (batch, seq) = (q.batch, q.seq);
    q.items.push(Request { key: key.to_string(), url: url.to_string(), alts, px, card, batch, seq });
    shared.wake.notify_one();
}

/// A page build begins: what it asks for goes before older requests, and is remembered
/// (until `end_page`) as what the page shows.
pub fn begin_page() {
    if let Some(shared) = SHARED.get() {
        shared.queue.lock().unwrap().batch += 1;
    }
    MEMORY.with(|m| m.borrow_mut().page.clear());
    RECORDING.with(|r| r.set(true));
}

/// The page is built: images asked for from now on (the Liked Tracks rows, the player
/// bar) belong to their own refresh, not to the page's.
pub fn end_page() {
    RECORDING.with(|r| r.set(false));
}

/// Refresh / Try Again: images that failed are asked for again.
pub fn retry_failed() {
    if let Some(shared) = SHARED.get() {
        shared.queue.lock().unwrap().failed.clear();
    }
}

/// What the system's Now Playing is told for a cover: the 300 pt file when it is on disk,
/// else the image's URL at that size (the system fetches it itself).
/// The artwork's sized address on the web (never a cached file): for Discord, which
/// fetches it itself.
pub fn web_url(url: &str) -> String {
    request_for(url, 300.0, 1.0).0
}

pub fn media_url(url: &str) -> String {
    let (sized, _) = request_for(url, 300.0, scale());
    match SHARED.get().and_then(|s| s.cache.cached_path(&sized)).and_then(|p| std::path::absolute(p).ok()) {
        Some(path) => format!("file://{}", path.display()),
        None => sized,
    }
}

// ---------------------------------------------------------------- UI thread

/// Decoded images by `px|url`, the least recently used out first when over the budget.
#[derive(Default)]
struct Memory {
    images: HashMap<String, (Image, usize, u64)>,
    bytes: usize,
    stamp: u64,
    /// What the cards on screen take, on top of the budget: a cache smaller than the window
    /// would drop what it shows, and fetch it again, for ever.
    cards: usize,
    /// Keys asked for since the last `begin_page`: what the page shows. They are never let
    /// go, whatever the budget (the page holds them anyway, so dropping one frees nothing):
    /// a page with more covers than the budget would otherwise drop one for each that
    /// lands, show its placeholder on the next build and ask for it again, for ever.
    page: HashSet<String>,
}

impl Memory {
    fn get(&mut self, key: &str) -> Option<Image> {
        self.stamp += 1;
        let stamp = self.stamp;
        let entry = self.images.get_mut(key)?;
        entry.2 = stamp;
        Some(entry.0.clone())
    }

    fn put(&mut self, key: &str, image: Image, bytes: usize) {
        self.stamp += 1;
        if let Some((_, old, _)) = self.images.insert(key.to_string(), (image, bytes, self.stamp)) {
            self.bytes -= old;
        }
        self.bytes += bytes;
        while self.bytes > MEMORY_BYTES + self.cards && self.images.len() > 1 {
            // A stand-in of a shown image stays too, until the image itself is here.
            let shown = |k: &str| self.page.contains(k.strip_prefix(STAND_IN).unwrap_or(k));
            let oldest = self.images.iter().filter(|(k, _)| !shown(k)).min_by_key(|(_, v)| v.2).map(|(k, _)| k.clone());
            let Some(oldest) = oldest else { break };
            if let Some((_, b, _)) = self.images.remove(&oldest) {
                self.bytes -= b;
            }
        }
    }
}

/// What the window does when images landed: `true` when one of them is on the page
/// that was built last (it needs a rebuild).
type LandedHandler = Rc<dyn Fn(bool)>;

thread_local! {
    static MEMORY: RefCell<Memory> = RefCell::new(Memory::default());
    /// What `held_cover` keeps, by place.
    static HELD: RefCell<HashMap<&'static str, (String, Image)>> = RefCell::new(HashMap::new());
    static LANDED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    static HANDLER: RefCell<Option<LandedHandler>> = const { RefCell::new(None) };
    static TIMER: slint::Timer = slint::Timer::default();
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
    static RECORDING: Cell<bool> = const { Cell::new(false) };
}

/// The window's pixels per point (images are asked for at the sharpness it shows).
pub fn set_scale(scale: f32) {
    let scale = scale.max(1.0);
    // Known only once the window is up (it says 1 before), and another on another screen:
    // what was made for the old one is asked for again.
    if SCALE.with(|s| s.replace(scale)) != scale {
        if let Some(handler) = HANDLER.with(|h| h.borrow().clone()) {
            slint::Timer::single_shot(Duration::ZERO, move || handler(true));
        }
    }
}

fn scale() -> f32 {
    SCALE.with(Cell::get)
}

/// What to do when images landed (UI thread): redraw what shows them.
pub fn on_landed(handler: impl Fn(bool) + 'static) {
    HANDLER.with(|h| *h.borrow_mut() = Some(Rc::new(handler)));
}

fn drain() {
    let Some(shared) = SHARED.get() else { return };
    let done = std::mem::take(&mut *shared.done.lock().unwrap());
    let mut any = false;
    for l in done {
        let Some(buf) = l.pixels else { continue };
        let bytes = buf.width() as usize * buf.height() as usize * 4;
        // (A card's corners are premultiplied already.)
        let image = match l.key.starts_with("card|") {
            true => Image::from_rgba8_premultiplied(buf),
            false => Image::from_rgba8(buf),
        };
        MEMORY.with(|m| m.borrow_mut().put(&l.key, image, bytes));
        // A stand-in: the image itself is still on its way.
        let key = match l.key.strip_prefix(STAND_IN) {
            Some(of) => of.to_string(),
            None => {
                shared.queue.lock().unwrap().pending.remove(&l.key);
                l.key
            }
        };
        LANDED.with(|s| s.borrow_mut().insert(key));
        any = true;
    }
    if !any {
        return;
    }
    TIMER.with(|t| {
        if !t.running() {
            t.start(slint::TimerMode::SingleShot, REFRESH_EVERY, refresh);
        }
    });
}

fn refresh() {
    let landed = LANDED.with(|s| std::mem::take(&mut *s.borrow_mut()));
    let on_page = MEMORY.with(|m| landed.iter().any(|k| m.borrow().page.contains(k)));
    if let Some(handler) = HANDLER.with(|h| h.borrow().clone()) {
        handler(on_page);
    }
}

/// The image at `url` for a view `side` points wide: the decoded image once it is here, a
/// placeholder (`false`) while a worker gets it.
pub fn cover(url: &str, side: f32) -> (Image, bool) {
    let (sized, px) = request_for(url, side, scale());
    let alts = alternatives(url, &sized);
    keyed(&sized, alts, px)
}

/// `cover` for one of the places that always show one (the bar's, the big player's): what it
/// shows stays until there is another, however many pictures pass through the cache. A page
/// scrolled fast would drop it, and the bar go blank until it was fetched again.
pub fn held_cover(place: &'static str, url: &str, side: f32) -> (Image, bool) {
    let now = cover(url, side);
    HELD.with(|h| {
        let mut h = h.borrow_mut();
        if now.1 {
            h.insert(place, (url.to_string(), now.0.clone()));
            return now;
        }
        match h.get(place) {
            Some((of, image)) if of == url => (image.clone(), true),
            _ => now,
        }
    })
}

fn alternatives(url: &str, sized: &str) -> Vec<String> {
    let others = [ArtworkSize::Large, ArtworkSize::Medium, ArtworkSize::Small, ArtworkSize::Original];
    std::iter::once(url.to_string())
        .chain(others.map(|s| soundcloud_artwork(url, s)))
        .filter(|alt| alt != sized)
        .collect()
}

/// The cover at `url` made for a card `side` points wide. Until it is here, the one for a
/// card `before` points wide if there is one (the window is being resized).
/// `shown`: how many cards there are now.
pub fn card_cover(url: &str, side: f32, before: f32, shown: usize) -> Image {
    let scale = scale();
    let px = |side: f32| ((side * scale).round() as u32).max(1);
    // Twice: a flick's worth behind the one on screen.
    MEMORY.with(|m| m.borrow_mut().cards = 2 * shown.min(2_000) * (px(side) as usize).pow(2) * 4);
    let (sized, _) = request_for(url, side, scale);
    let key = card_key(&sized, px(side), scale);
    let have = |key: &str| MEMORY.with(|m| m.borrow_mut().get(key));
    if let Some(img) = have(&key) {
        return img;
    }
    request(&key, &sized, alternatives(url, &sized), px(side), true);
    let (sized, _) = request_for(url, before, scale);
    have(&card_key(&sized, px(before), scale)).unwrap_or_default()
}

/// A profile banner (`ProfileBanner`): SoundCloud serves visuals as `…-original.jpg` and
/// the site shows the 2480 x 520 size, decoded up to 2480 px wide.
pub fn banner(url: &str) -> (Image, bool) {
    keyed(&banner_url(url), vec![url.to_string()], BANNER_PX)
}

const BANNER_PX: u32 = 2480;

fn banner_url(url: &str) -> String {
    url.replace("-original.", "-t2480x520.")
}

fn keyed(url: &str, alts: Vec<String>, px: u32) -> (Image, bool) {
    let key = key_of(url, px);
    if RECORDING.with(Cell::get) {
        MEMORY.with(|m| m.borrow_mut().page.insert(key.clone()));
    }
    if let Some(img) = MEMORY.with(|m| m.borrow_mut().get(&key)) {
        return (img, true);
    }
    request(&key, url, alts, px, false);
    let other = MEMORY.with(|m| {
        let mut m = m.borrow_mut();
        m.get(&format!("{STAND_IN}{key}")).or_else(|| same_at(&key).find_map(|k| m.get(&k)))
    });
    match other {
        Some(img) => (img, true),
        None => (Image::default(), false),
    }
}

/// The keys the same image has at the other sizes it may be held at, sharpest first.
fn same_at(key: &str) -> impl Iterator<Item = String> + use<> {
    let (px, url) = key.split_once('|').map_or((0, ""), |(p, u)| (p.parse().unwrap_or(0), u));
    let url = url.to_string();
    (1..=8u32).rev().map(|n| n * 64).filter(move |p| *p != px).map(move |p| {
        let (u, p) = request_for(&url, p as f32, 1.0);
        key_of(&u, p)
    })
}

/// A file in the fixture's folder.
pub fn local(base: &Path, rel: &str) -> (Image, bool) {
    match Image::load_from_path(&base.join(rel)) {
        Ok(img) => (img, true),
        Err(_) => (Image::default(), false),
    }
}

/// The cover reduced to 6 x 6 pixels (drawn smooth: ArtworkBackdrop's blur).
fn backdrop_of_pixels(cover: &image::DynamicImage) -> Image {
    let small = cover.resize_exact(6, 6, image::imageops::FilterType::Triangle).to_rgba8();
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(small.as_raw().as_slice(), 6, 6))
}

/// The backdrop of a cover: read from the file (an Image Slint has drawn can't give its
/// pixels back), or taken from the decoded image once it is here.
pub fn backdrop(base: &Path, rel: &Option<String>) -> Image {
    let Some(rel) = rel else { return Image::default() };
    if !is_remote(rel) {
        return image::open(base.join(rel)).map(|c| backdrop_of_pixels(&c)).unwrap_or_default();
    }
    // The bar's size: it is there whenever the bar's cover is.
    let (img, has) = cover(rel, 48.0);
    let Some(px) = img.to_rgba8().filter(|_| has) else { return Image::default() };
    match image::RgbaImage::from_raw(px.width(), px.height(), px.as_bytes().to_vec()) {
        Some(raw) => backdrop_of_pixels(&image::DynamicImage::ImageRgba8(raw)),
        None => Image::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn until_it_is_here_a_smaller_copy_shows() {
        let url = "https://i1.sndcdn.com/avatars-z-large.jpg";
        assert!(!cover(url, 220.0).1, "nothing of it");
        // A row's copy of it, as on the page before.
        let (u, px) = request_for(url, 38.0, scale());
        MEMORY.with(|m| m.borrow_mut().put(&key_of(&u, px), Image::from_rgba8(SharedPixelBuffer::new(3, 3)), 9));
        let (img, has) = cover(url, 220.0);
        assert!(has && img.size().width == 3);
        // The image itself, once it lands, is what shows.
        let (u, px) = request_for(url, 220.0, scale());
        let full = Image::from_rgba8(SharedPixelBuffer::new(9, 9));
        MEMORY.with(|m| m.borrow_mut().put(&key_of(&u, px), full, 9));
        assert_eq!(cover(url, 220.0).0.size().width, 9);
        assert!(!cover("https://i1.sndcdn.com/avatars-y-large.jpg", 220.0).1, "not another's");
    }

    #[test]
    fn the_playing_songs_cover_outlives_the_cache() {
        let (a, b) = ("https://i1.sndcdn.com/artworks-a-large.jpg", "https://i1.sndcdn.com/artworks-b-large.jpg");
        let key = |url: &str| {
            let (u, px) = request_for(url, 48.0, scale());
            key_of(&u, px)
        };
        let img = || Image::from_rgba8(SharedPixelBuffer::new(2, 2));
        let put = |k: &str, bytes| MEMORY.with(|m| m.borrow_mut().put(k, img(), bytes));
        assert!(!held_cover("t-bar", a, 48.0).1, "not here yet");
        put(&key(a), 1);
        assert!(held_cover("t-bar", a, 48.0).1);
        // A page's pictures go by.
        for n in 0..3 {
            put(&format!("page-{n}"), MEMORY_BYTES);
        }
        assert!(!cover(a, 48.0).1, "the cache let it go");
        assert!(held_cover("t-bar", a, 48.0).1, "the bar didn't");
        // Another song's isn't it, and no other place's.
        assert!(!held_cover("t-bar", b, 48.0).1 && !held_cover("t-big", a, 48.0).1);
        put(&key(b), 1);
        assert!(held_cover("t-bar", b, 48.0).1);
        for n in 0..3 {
            put(&format!("page-{n}"), MEMORY_BYTES);
        }
        assert!(!held_cover("t-bar", a, 48.0).1 && held_cover("t-bar", b, 48.0).1, "only the last one is kept");
    }

    #[test]
    fn the_budget_grows_with_the_cards_on_screen() {
        let img = || Image::from_rgba8(SharedPixelBuffer::new(1, 1));
        let mut m = Memory { cards: 2 * MEMORY_BYTES, ..Default::default() };
        for k in ["a", "b", "c"] {
            m.put(k, img(), MEMORY_BYTES);
        }
        assert!(["a", "b", "c"].iter().all(|k| m.get(k).is_some()), "all of them are on screen");
        m.cards = 0;
        m.put("d", img(), MEMORY_BYTES);
        assert_eq!((m.images.len(), m.bytes), (1, MEMORY_BYTES), "and shrinks again");
    }

    #[test]
    fn a_cards_cover_is_its_size_with_round_corners() {
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(500, 400, image::Rgb([200, 100, 50])));
        for (px, scale) in [(330, 2.0), (165, 1.0), (1200, 2.0), (12, 2.0)] {
            let c = card(&img, px, scale);
            assert_eq!((c.width(), c.height()), (px, px));
            let at = |x: u32, y: u32| c.as_slice()[(y * px + x) as usize];
            let mid = at(px / 2, px / 2);
            assert_eq!((mid.r, mid.g, mid.b, mid.a), (200, 100, 50, 255), "{px}");
            for (x, y) in [(0, 0), (px - 1, 0), (0, px - 1), (px - 1, px - 1)] {
                assert!(at(x, y).a < 120, "{px}: corner {}", at(x, y).a);
            }
            assert!(c.as_slice().iter().all(|p| p.r <= p.a && p.g <= p.a && p.b <= p.a), "premultiplied");
        }
        assert_eq!(scale_of(&card_key("https://x/a|b.jpg", 330, 1.25)), 1.25);
    }

    #[test]
    fn sizes_follow_swifts_buckets() {
        let url = "https://i1.sndcdn.com/artworks-1-large.jpg";
        let at = |token: &str, px| (format!("https://i1.sndcdn.com/artworks-1-{token}.jpg"), px);
        // A 38 pt row: 64 px at 1x (small), 128 px at 2x (medium).
        assert_eq!(request_for(url, 38.0, 1.0), at("t120x120", 64));
        assert_eq!(request_for(url, 38.0, 2.0), at("t300x300", 128));
        // 120 px of view buckets up to 128 px: the medium size, not the small.
        assert_eq!(request_for(url, 120.0, 1.0), at("t300x300", 128));
        // Past 300 px: the large size. A hero cover (220 pt) is 256 px at 1x, 448 at 2x.
        assert_eq!(request_for(url, 220.0, 1.0), at("t300x300", 256));
        assert_eq!(request_for(url, 220.0, 2.0), at("t500x500", 448));
        // Now Playing's cover is the big one even on a plain display.
        assert_eq!(request_for(url, 500.0, 1.0), at("t500x500", 512));
        // A tiny avatar never asks below 64 px; scales below 1 count as 1.
        assert_eq!(request_for(url, 14.0, 1.0), at("t120x120", 64));
        assert_eq!(request_for(url, 38.0, 0.5), request_for(url, 38.0, 1.0));
        // Not SoundCloud's CDN (the mock): the URL stays as it is.
        let mock = "http://127.0.0.1:9/img/a-large.jpg";
        assert_eq!(request_for(mock, 38.0, 1.0).0, mock);
    }

    /// Without workers (the fixture) an image URL is a placeholder, not an error; the
    /// page remembers what it asked for, the rest of the window doesn't.
    #[test]
    fn a_page_remembers_the_covers_it_asked_for() {
        let url = "https://i1.sndcdn.com/artworks-7-large.jpg";
        assert!(!cover(url, 38.0).1, "nothing loaded: the placeholder");
        assert!(MEMORY.with(|m| m.borrow().page.is_empty()), "not building a page");
        begin_page();
        cover(url, 38.0);
        cover(url, 220.0);
        end_page();
        cover("https://i1.sndcdn.com/artworks-8-large.jpg", 38.0);
        let shown = MEMORY.with(|m| m.borrow().page.clone());
        assert_eq!(shown.len(), 2, "the page's two sizes, not what was asked after it");
        assert!(shown.contains(&key_of("https://i1.sndcdn.com/artworks-7-t120x120.jpg", 64)));
    }

    #[test]
    fn a_banner_is_asked_for_at_the_sites_size() {
        assert_eq!(
            banner_url("https://i1.sndcdn.com/visuals-000-original.jpg"),
            "https://i1.sndcdn.com/visuals-000-t2480x520.jpg"
        );
        // Anything else stays as it is.
        assert_eq!(banner_url("http://127.0.0.1:9/img/v.jpg"), "http://127.0.0.1:9/img/v.jpg");
    }

    #[test]
    fn urls_and_files_are_told_apart() {
        assert!(is_remote("https://i1.sndcdn.com/a.jpg") && is_remote("http://127.0.0.1:1/a.png"));
        assert!(!is_remote("art/12.jpg") && !is_remote("/Users/me/Library/Caches/x.jpg"));
    }

    #[test]
    fn the_newest_page_is_served_first_and_each_in_order() {
        let mut q = Queue::default();
        let mut push = |key: &str, batch| {
            q.seq += 1;
            let seq = q.seq;
            q.items.push(Request {
                key: key.into(),
                url: String::new(),
                alts: vec![],
                px: 64,
                card: false,
                batch,
                seq,
            });
        };
        push("old-1", 1);
        push("old-2", 1);
        push("new-1", 2);
        push("new-2", 2);
        let order: Vec<String> = std::iter::from_fn(|| q.pop()).map(|r| r.key).collect();
        assert_eq!(order, ["new-1", "new-2", "old-1", "old-2"]);
    }

    #[test]
    fn memory_drops_the_least_recently_used_over_budget() {
        let mut m = Memory::default();
        let img = Image::default;
        m.put("a", img(), MEMORY_BYTES / 2);
        m.put("b", img(), MEMORY_BYTES / 2);
        assert!(m.get("a").is_some(), "a is now newer than b");
        m.put("c", img(), MEMORY_BYTES / 2);
        assert!(m.get("b").is_none() && m.get("a").is_some() && m.get("c").is_some());
        assert_eq!(m.bytes, MEMORY_BYTES);
    }

    /// A page with more covers than the budget keeps them all: dropping one would show its
    /// placeholder on the next build and fetch it again, which drops another, for ever.
    #[test]
    fn what_the_page_shows_is_never_dropped() {
        let img = Image::default;
        let mut m = Memory::default();
        let shown: Vec<String> = (0..6).map(|n| format!("cover-{n}")).collect();
        m.page.extend(shown.iter().cloned());
        m.put("old", img(), MEMORY_BYTES / 4);
        m.put(&format!("{STAND_IN}cover-0"), img(), MEMORY_BYTES / 4);
        for k in &shown {
            m.put(k, img(), MEMORY_BYTES / 4);
        }
        assert!(shown.iter().all(|k| m.get(k).is_some()), "every cover on the page");
        assert!(m.get(&format!("{STAND_IN}cover-0")).is_some(), "and the stand-in of one");
        assert!(m.get("old").is_none(), "what isn't on it goes");
        // Another page: the old one's covers go as usual.
        m.page.clear();
        m.put("next", img(), MEMORY_BYTES / 4);
        assert!(m.bytes <= MEMORY_BYTES && m.get("next").is_some());
    }

    /// The decode path on a file already in the cache folder: shrunk to the size asked,
    /// never enlarged, aspect kept, and no network needed.
    #[test]
    fn decoding_shrinks_but_never_enlarges() {
        use swiftcloud_core::api::ApiClient;
        use swiftcloud_core::cache::CacheStore;
        let dir = std::env::temp_dir().join(format!("swiftcloud-art-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let png = |w, h| {
            let mut bytes = Vec::new();
            image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 30, 255])))
                .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
                .unwrap();
            bytes
        };
        let (big, small, wide) =
            ("https://x.example/big.png", "https://x.example/small.png", "https://x.example/wide.png");
        for (url, w, h) in [(big, 400, 400), (small, 40, 40), (wide, 400, 200)] {
            std::fs::write(ImageCache::disk_path(url, &dir), png(w, h)).unwrap();
        }
        let cache = ImageCache::new(
            Arc::new(ApiClient::new(None)),
            Arc::new(CacheStore::open_in_memory().unwrap()),
            dir.clone(),
        )
        .with_network(false);
        let dims = |url, px| load(&cache, url, &[], px).map(|b| (b.width(), b.height()));
        assert_eq!(dims(big, 128), Some((128, 128)));
        assert_eq!(dims(small, 128), Some((40, 40)));
        assert_eq!(dims(wide, 128), Some((128, 64)));
        assert_eq!(dims("https://x.example/missing.png", 128), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
