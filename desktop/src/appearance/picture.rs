//! The background picture: taken into the app's own folder once (`import`), and turned
//! into the window-sized bitmap the page shows (`Renderer::render`: cover-fit, blurred,
//! dimmed) on a worker thread. The effects are baked in, so a frame costs one plain image
//! draw however strong they are, and a slider step only redoes the stage it changes.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::{imageops, DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage};
use slint::{Rgba8Pixel, SharedPixelBuffer};

use super::color::{needed_dim, Rgb, BLACK, WHITE};
use super::scene;

/// The longest side kept (and drawn): a 2x window of 1280 points.
const MAX_SIDE: u32 = 2560;
/// The bitmap is as big as the window (a 5K one at most): one that has to be scaled is scaled
/// again for every frame, which the CPU renderer feels.
const MAX_BITMAP: u32 = 5120;
/// What is refused before anything is decoded.
const MAX_FILE: u64 = 80 * 1024 * 1024;
const MAX_INPUT_SIDE: u32 = 16_384;
const MAX_INPUT_PIXELS: u64 = 120_000_000;
const MIN_INPUT_SIDE: u32 = 16;
/// Dim 100 %: how much of the picture is left is never nothing.
const MAX_DIM: f32 = 0.94;
/// Blur 100 %, as a part of the bitmap's longer side.
const MAX_BLUR: f32 = 0.02;

/// Where pictures are kept: written to `write`, found there or in `read` (a scratch copy
/// of the library shows the real one's picture but never touches its folder).
#[derive(Clone, Debug, Default)]
pub struct Folders {
    pub write: PathBuf,
    pub read: Option<PathBuf>,
    /// `write` is this run's own and goes with it.
    pub scratch: bool,
}

impl Folders {
    /// Next to the app's own database; a scratch folder when the run works on a copy, can't
    /// write, or has no database (the fixture, parity).
    pub fn for_run(library: Option<&Path>, own_database: bool) -> Self {
        let real = library.map(|l| l.join("Appearance"));
        match real {
            Some(dir) if own_database => Self { write: dir, read: None, scratch: false },
            read => {
                let write = std::env::temp_dir().join(format!("swiftcloud-appearance-{}", std::process::id()));
                Self { write, read, scratch: true }
            }
        }
    }

    pub fn find(&self, name: &str) -> PathBuf {
        let mine = self.write.join(name);
        match &self.read {
            Some(dir) if !mine.exists() => dir.join(name),
            _ => mine,
        }
    }

    /// Our own pictures other than `keep` (the ones it replaced).
    pub fn clean(&self, keep: &str) {
        let Ok(entries) = std::fs::read_dir(&self.write) else { return };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if is_name(name.strip_suffix(".part").unwrap_or(&name)) && name != keep {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// A file name `import` makes. Anything else in the settings is not a picture of ours (and
/// never becomes a path).
pub fn is_name(name: &str) -> bool {
    name.strip_prefix("background-")
        .and_then(|n| n.strip_suffix(".jpg"))
        .is_some_and(|n| !n.is_empty() && n.len() <= 20 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Reads a PNG, JPEG or WebP, upright (EXIF), without alpha, at most `MAX_SIDE` long.
pub fn load(path: &Path) -> Result<RgbImage, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX_FILE {
        return Err("the file is too big".into());
    }
    read(std::fs::read(path).map_err(|e| e.to_string())?)
}

/// The same from a file's bytes.
pub fn read(bytes: Vec<u8>) -> Result<RgbImage, String> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|e| e.to_string())?;
    if !matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)) {
        return Err("it isn't a PNG, JPEG or WebP picture".into());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_INPUT_SIDE);
    limits.max_image_height = Some(MAX_INPUT_SIDE);
    limits.max_alloc = Some(768 * 1024 * 1024);
    reader.limits(limits);
    let unreadable = |_| "the picture is damaged or too large".to_string();
    let mut decoder = reader.into_decoder().map_err(unreadable)?;
    let (w, h) = decoder.dimensions();
    if w.min(h) < MIN_INPUT_SIDE {
        return Err("the picture is too small".into());
    }
    if w.max(h) > MAX_INPUT_SIDE || u64::from(w) * u64::from(h) > MAX_INPUT_PIXELS {
        return Err("the picture's dimensions are too large".into());
    }
    let turn = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(unreadable)?;
    img.apply_orientation(turn);
    if img.width().max(img.height()) > MAX_SIDE {
        img = img.thumbnail(MAX_SIDE, MAX_SIDE);
    }
    if !img.color().has_alpha() {
        return Ok(img.into_rgb8());
    }
    // See-through parts show a neutral grey (either look's dim reads over it).
    let rgba = img.into_rgba8();
    Ok(RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let c = Rgb(0x40, 0x44, 0x48).mix(Rgb(r, g, b), f32::from(a) / 255.0);
        image::Rgb([c.0, c.1, c.2])
    }))
}

/// Takes `from` into `dir` as a file of our own and says what it is called there. The
/// name is new each time: a failed or interrupted import leaves the old picture in use.
pub fn import(from: &Path, dir: &Path) -> Result<String, String> {
    let img = load(from)?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let name = format!("background-{stamp}.jpg");
    let part = dir.join(format!("{name}.part"));
    let mut out = Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(&img).map_err(|e| e.to_string())?;
    std::fs::write(&part, out.into_inner()).map_err(|e| e.to_string())?;
    std::fs::rename(&part, dir.join(&name)).map_err(|e| e.to_string())?;
    Ok(name)
}

/// A drawn picture where a file's path goes: a relative path no real one has.
pub fn scene_path(id: &str) -> PathBuf {
    Path::new("scene:").join(id)
}

fn scene_of(path: &Path) -> Option<&'static scene::Scene> {
    path.strip_prefix("scene:").ok().and_then(Path::to_str).and_then(scene::find)
}

/// What one bitmap is made from.
#[derive(Clone, Debug, PartialEq)]
pub struct Recipe {
    pub path: PathBuf,
    /// The window, in pixels.
    pub size: (u32, u32),
    /// 0…1 each (the sliders).
    pub dim: f32,
    pub blur: f32,
    pub dark: bool,
}

pub struct Rendered {
    pub pixels: SharedPixelBuffer<Rgba8Pixel>,
    pub average: Rgb,
}

/// What a fitted stage was made from: the file, the size and the blur.
type Fit = (PathBuf, (u32, u32), u32);

/// Keeps the stages between one slider step and the next.
#[derive(Default)]
pub struct Renderer {
    source: Option<(PathBuf, RgbImage)>,
    fitted: Option<(Fit, RgbImage)>,
}

/// The bitmap's size for a window: the window's, shrunk into `MAX_BITMAP`.
fn bitmap_size((w, h): (u32, u32)) -> (u32, u32) {
    let (w, h) = (w.max(1), h.max(1));
    let k = (MAX_BITMAP as f32 / w.max(h) as f32).min(1.0);
    (((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1))
}

/// The centred part of a `w` x `h` picture that has the shape of `to`.
fn cover((w, h): (u32, u32), to: (u32, u32)) -> (u32, u32, u32, u32) {
    let k = (w as f32 / to.0 as f32).min(h as f32 / to.1 as f32);
    let (cw, ch) = (((to.0 as f32 * k) as u32).clamp(1, w), ((to.1 as f32 * k) as u32).clamp(1, h));
    ((w - cw) / 2, (h - ch) / 2, cw, ch)
}

impl Renderer {
    pub fn render(&mut self, r: &Recipe) -> Result<Rendered, String> {
        let size = bitmap_size(r.size);
        let blur = (r.blur.clamp(0.0, 1.0) * MAX_BLUR * size.0.max(size.1) as f32).round() as u32;
        let key = (r.path.clone(), size, blur);
        if self.fitted.as_ref().is_none_or(|(k, _)| *k != key) {
            if self.source.as_ref().is_none_or(|(p, _)| *p != r.path) {
                self.source = None;
                let picture = match scene_of(&r.path) {
                    Some(scene) => scene::draw(scene, scene::SIZE),
                    None => load(&r.path)?,
                };
                self.source = Some((r.path.clone(), picture));
            }
            let source = &self.source.as_ref().ok_or("no picture")?.1;
            self.fitted = Some((key, fit(source, size, blur)));
        }
        let fitted = &self.fitted.as_ref().ok_or("no picture")?.1;
        Ok(dim(fitted, r.dim, r.dark))
    }

    /// Give the memory back (nothing was asked for in a while).
    pub fn rest(&mut self) {
        *self = Self::default();
    }
}

fn fit(source: &RgbImage, size: (u32, u32), blur: u32) -> RgbImage {
    let (x, y, w, h) = cover(source.dimensions(), size);
    let part = imageops::crop_imm(source, x, y, w, h);
    if blur == 0 {
        return imageops::resize(&*part, size.0, size.1, imageops::FilterType::Triangle);
    }
    // A blur has no detail to lose: it is made small (the radius becomes a few pixels) and
    // smoothly enlarged, which costs a fraction of blurring every pixel.
    let k = (blur / 4).clamp(1, 12);
    let small = imageops::thumbnail(&*part, (size.0 / k).max(1), (size.1 / k).max(1));
    let soft = imageops::fast_blur(&small, (blur as f32 / k as f32).max(0.5));
    imageops::resize(&soft, size.0, size.1, imageops::FilterType::Triangle)
}

/// The least dim this picture needs in this look: its brightest parts (darkest, in the
/// light look) decide, less the outermost few percent.
fn floor_of(img: &RgbImage, dark: bool) -> (f32, Rgb) {
    let mut seen: Vec<(u32, Rgb)> = Vec::new();
    let mut sum = [0u64; 3];
    let step = ((img.width() * img.height()) / 20_000).max(1) as usize;
    for p in img.pixels().step_by(step) {
        let c = Rgb(p[0], p[1], p[2]);
        seen.push(((c.luminance() * 10_000.0) as u32, c));
        for (s, v) in sum.iter_mut().zip(p.0) {
            *s += u64::from(v);
        }
    }
    seen.sort_unstable_by_key(|(l, _)| *l);
    let n = seen.len().max(1);
    let at = if dark { n * 96 / 100 } else { n * 4 / 100 };
    let worst = seen.get(at.min(n - 1)).map_or(BLACK, |(_, c)| *c);
    let avg = |i: usize| (sum[i] / n as u64) as u8;
    (needed_dim(worst, dark).min(MAX_DIM), Rgb(avg(0), avg(1), avg(2)))
}

pub fn dim(img: &RgbImage, amount: f32, dark: bool) -> Rendered {
    let (floor, average) = floor_of(img, dark);
    let amount = floor + (MAX_DIM - floor) * amount.clamp(0.0, 1.0);
    let over = if dark { BLACK } else { WHITE };
    let end = f32::from(over.0);
    let lut: Vec<u8> = (0..=255u32).map(|v| (v as f32 + (end - v as f32) * amount).round() as u8).collect();
    let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(img.width(), img.height());
    for (o, p) in pixels.make_mut_slice().iter_mut().zip(img.pixels()) {
        *o = Rgba8Pixel { r: lut[p[0] as usize], g: lut[p[1] as usize], b: lut[p[2] as usize], a: 255 };
    }
    Rendered { pixels, average: average.mix(over, amount) }
}

#[cfg(test)]
mod tests {
    use super::super::color::DARK_PAGE_MAX;
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("swiftcloud-picture-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn recipe(path: PathBuf) -> Recipe {
        Recipe { path, size: (200, 100), dim: 0.0, blur: 0.0, dark: true }
    }

    #[test]
    fn a_picture_is_copied_in_shrunk_and_survives_the_original() {
        let d = dir("import");
        let from = d.join("from.png");
        RgbImage::from_pixel(3000, 300, image::Rgb([200, 40, 40])).save(&from).unwrap();
        let name = import(&from, &d.join("Appearance")).unwrap();
        assert!(is_name(&name));
        std::fs::remove_file(&from).unwrap();
        let kept = load(&d.join("Appearance").join(&name)).unwrap();
        assert_eq!(kept.dimensions(), (2560, 256));
        let out = Renderer::default().render(&recipe(d.join("Appearance").join(&name))).unwrap();
        assert_eq!((out.pixels.width(), out.pixels.height()), (200, 100));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn missing_damaged_and_absurd_files_are_refused() {
        let d = dir("bad");
        let file = |name: &str, bytes: &[u8]| {
            std::fs::write(d.join(name), bytes).unwrap();
            d.join(name)
        };
        assert!(import(&d.join("gone.png"), &d).is_err());
        assert!(import(&file("a.png", b"not a picture"), &d).is_err());
        assert!(import(&file("a.gif", b"GIF89a\x01\x00\x01\x00\x00\x00\x00;"), &d).is_err());
        // A PNG header that claims 60000 x 60000 and holds nothing.
        let mut huge = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        huge.extend([0, 0, 0xea, 0x60, 0, 0, 0xea, 0x60, 8, 2, 0, 0, 0, 0x1c, 0x9d, 0x2f, 0x3b]);
        assert!(import(&file("huge.png", &huge), &d).is_err());
        // Cut off in the middle.
        let whole = d.join("whole.png");
        RgbImage::from_fn(300, 300, |x, y| image::Rgb([x as u8, y as u8, (x * y) as u8])).save(&whole).unwrap();
        let bytes = std::fs::read(&whole).unwrap();
        assert!(import(&file("half.png", &bytes[..bytes.len() / 2]), &d).is_err());
        let tiny = d.join("tiny.png");
        RgbImage::new(2, 2).save(&tiny).unwrap();
        assert!(import(&tiny, &d).is_err());
        assert!(Renderer::default().render(&recipe(d.join("gone.jpg"))).is_err());
        let left = std::fs::read_dir(&d).unwrap().flatten();
        assert!(!left.into_iter().any(|e| is_name(&e.file_name().to_string_lossy())), "nothing half-made is kept");
        let _ = std::fs::remove_dir_all(d);
    }

    /// Even with the slider at 0 a white picture leaves white text readable, and a dark one
    /// isn't dimmed for nothing.
    #[test]
    fn the_dim_never_goes_below_what_the_text_needs() {
        let white = dim(&RgbImage::from_pixel(64, 64, image::Rgb([255, 255, 255])), 0.0, true);
        assert!(white.average.luminance() <= DARK_PAGE_MAX + 0.01);
        let night = RgbImage::from_pixel(64, 64, image::Rgb([20, 24, 40]));
        assert_eq!(dim(&night, 0.0, true).average, Rgb(20, 24, 40));
        assert!(dim(&night, 0.0, false).average.luminance() >= 0.6, "the light look lightens it");
        assert!(dim(&night, 1.0, true).average.luminance() < dim(&night, 0.2, true).average.luminance());
    }

    #[test]
    fn a_blur_softens_an_edge_and_keeps_the_size() {
        let img = RgbImage::from_fn(400, 200, |x, _| image::Rgb(if x < 200 { [0; 3] } else { [255; 3] }));
        let (sharp, soft) = (fit(&img, (400, 200), 0), fit(&img, (400, 200), 8));
        assert_eq!(soft.dimensions(), (400, 200));
        let at = |i: &RgbImage| i.get_pixel(194, 100)[0];
        assert!(at(&sharp) < 10 && at(&soft) > 20, "{} {}", at(&sharp), at(&soft));
    }

    #[test]
    fn cover_fits_and_the_bitmap_stays_within_bounds() {
        assert_eq!(cover((1000, 500), (100, 100)), (250, 0, 500, 500));
        assert_eq!(cover((500, 1000), (200, 100)), (0, 375, 500, 250));
        assert_eq!(bitmap_size((2800, 1800)), (2800, 1800), "drawn as it is");
        assert_eq!(bitmap_size((6400, 3200)), (5120, 2560));
        assert_eq!(bitmap_size((800, 600)), (800, 600));
        assert_eq!(bitmap_size((0, 0)), (1, 1));
    }

    #[test]
    fn only_our_own_names_become_paths() {
        assert!(is_name("background-1732800000000.jpg"));
        for bad in ["", "background-.jpg", "../background-1.jpg", "background-1/2.jpg", "/etc/passwd", "x.jpg"] {
            assert!(!is_name(bad), "{bad}");
        }
    }

    /// The real folder is written only by the app's own run; a copy reads it and writes
    /// into a scratch folder, and a run without a library touches nothing.
    #[test]
    fn a_test_run_never_writes_to_the_real_folder() {
        let lib = Path::new("/library");
        let own = Folders::for_run(Some(lib), true);
        assert_eq!((own.write.as_path(), own.scratch), (Path::new("/library/Appearance"), false));
        let copy = Folders::for_run(Some(lib), false);
        assert!(copy.scratch && copy.write.starts_with(std::env::temp_dir()));
        assert_eq!(copy.find("background-1.jpg"), Path::new("/library/Appearance/background-1.jpg"));
        let fixture = Folders::for_run(None, false);
        assert!(fixture.scratch && fixture.read.is_none());
    }
}
