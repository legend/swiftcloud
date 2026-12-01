//! The edit sheets' work off the UI thread: the profile (the soundcloud.com session), tracks
//! (the official connection), and the pictures and files they take.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use image::codecs::jpeg::JpegEncoder;
use image::{imageops, RgbImage};
use swiftcloud_core::dto::TrackInfo;
use swiftcloud_core::error::Error;
use swiftcloud_core::local_tracks::{self, FileTags};
use swiftcloud_core::profile_edit::{Profile, ProfileEditor, BANNER_BYTES, BANNER_SIZE, NOT_SHOWN};
use swiftcloud_core::track_edit::{Processing, TrackEditor, TrackForm};

use super::{notice, post, toast, ServiceEvent, Services};
use crate::system::{self, Picked};

/// What soundcloud.com's own form sends for a profile picture.
const AVATAR_SIDE: u32 = 500;
const ARTWORK_SIDE: u32 = 1400;
const AVATAR_QUALITY: u8 = 92;
/// How long an upload's processing is watched for.
const PROCESSING_MAX: Duration = Duration::from_secs(20 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Avatar,
    Banner,
    Artwork,
}

/// A picture ready to be sent, and the same one to show.
#[derive(Clone)]
pub struct Picture {
    pub jpeg: Vec<u8>,
    pub pixels: RgbImage,
}

/// What becomes of a picture.
#[derive(Clone, Default)]
pub enum Change {
    #[default]
    Keep,
    Set(Picture),
    Remove,
}

impl Change {
    pub fn is_keep(&self) -> bool {
        matches!(self, Change::Keep)
    }
}

/// Why something didn't work; `elsewhere`: soundcloud.com itself would do it.
#[derive(Clone, Debug)]
pub struct Failure {
    pub text: String,
    pub elsewhere: bool,
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        let elsewhere = match &e {
            Error::BlockedByBotProtection => true,
            Error::Message(m) => m == NOT_SHOWN,
            _ => false,
        };
        Failure { text: e.describe(), elsewhere }
    }
}

/// How far a profile's saving came.
#[derive(Clone, Debug, Default)]
pub struct Saved {
    pub details: bool,
    /// Accepted, but they don't show: they may still come, so the form keeps them.
    pub pending: bool,
    /// Nothing was saved: these were changed somewhere else too, and the person decides.
    pub conflicts: Vec<&'static str>,
    /// The profile as it was saved: with what had changed elsewhere.
    pub merged: Option<Box<Profile>>,
    pub avatar: bool,
    pub banner: bool,
    pub error: Option<Failure>,
}

pub enum EditEvent {
    Profile(Result<Box<Profile>, Failure>),
    ProfileSaved(Saved),
    /// A picture was chosen: to be positioned.
    Picture(Shape, Result<Box<RgbImage>, String>),
    /// The part of it to use.
    Cropped(Shape, Result<Box<Picture>, String>),
    File(PathBuf),
    /// What the chosen file says about itself, with its cover.
    Tags(PathBuf, Box<(FileTags, Option<Picture>)>),
    Track(i64, Result<Box<(TrackForm, Option<String>)>, Failure>),
    TrackSaved(i64, Result<(), Failure>),
    PlaylistSaved(i64, Result<(), Failure>),
    TrackGone(i64),
    Progress(u64, u64),
    /// The upload ended: the track's id, None when it was stopped.
    Uploaded(Result<Option<i64>, Failure>),
    /// The own tracks' list is another one now.
    TracksChanged,
}

fn send(e: EditEvent) {
    post(ServiceEvent::Edit(Box::new(e)));
}

/// Which part of a picture: the frame's middle (0…1 of the picture) and how far it is zoomed in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crop {
    pub x: f32,
    pub y: f32,
    pub zoom: f32,
}

impl Crop {
    pub const MIDDLE: Crop = Crop { x: 0.5, y: 0.5, zoom: 1.0 };
}

impl Shape {
    /// Its width and height, or the proportions of them.
    pub fn size(self) -> (u32, u32) {
        match self {
            Shape::Banner => BANNER_SIZE,
            Shape::Avatar => (AVATAR_SIDE, AVATAR_SIDE),
            Shape::Artwork => (ARTWORK_SIDE, ARTWORK_SIDE),
        }
    }

    /// How much of a picture's width and height fits at zoom 1.
    pub fn fit(self, (w, h): (u32, u32)) -> (f32, f32) {
        let (tw, th) = self.size();
        let wide = (w as f32 / h as f32) / (tw as f32 / th as f32);
        if wide > 1.0 {
            (1.0 / wide, 1.0)
        } else {
            (1.0, wide)
        }
    }
}

/// The part of `image` that `crop` shows, off the UI thread.
pub fn crop_picture(shape: Shape, image: Arc<RgbImage>, crop: Crop) {
    let _ = std::thread::Builder::new()
        .name("swiftcloud-crop".into())
        .spawn(move || send(EditEvent::Cropped(shape, shaped(&image, shape, crop).map(Box::new))));
}

/// Reads what a file says about itself.
pub fn read_tags(path: PathBuf) {
    let _ = std::thread::Builder::new().name("swiftcloud-tags".into()).spawn(move || {
        let tags = local_tracks::file_tags(&path);
        let cover = tags.picture.clone().and_then(|b| crate::appearance::picture::read(b).ok());
        let cover = cover.and_then(|i| shaped(&i, Shape::Artwork, Crop::MIDDLE).ok());
        send(EditEvent::Tags(path, Box::new((tags, cover))));
    });
}

/// `image` cut to `shape` where `crop` has it.
fn shaped(image: &RgbImage, shape: Shape, crop: Crop) -> Result<Picture, String> {
    let (iw, ih) = image.dimensions();
    let (fw, fh) = shape.fit((iw, ih));
    let zoom = crop.zoom.max(1.0);
    let part = |share: f32, len: u32| ((share / zoom * len as f32).round() as u32).clamp(1, len);
    let (cw, ch) = (part(fw, iw), part(fh, ih));
    let start = |middle: f32, len: u32, part: u32| {
        ((middle * len as f32 - part as f32 / 2.0).round().max(0.0) as u32).min(len - part)
    };
    // Squares aren't blown up; a header has the one size SoundCloud takes.
    let (w, h) = match shape {
        Shape::Banner => BANNER_SIZE,
        _ => (cw.min(ch).min(shape.size().0), cw.min(ch).min(shape.size().0)),
    };
    let part = imageops::crop_imm(image, start(crop.x, iw, cw), start(crop.y, ih, ch), cw, ch);
    let pixels = imageops::resize(&*part, w, h, imageops::FilterType::Triangle);
    let limit = if shape == Shape::Banner { BANNER_BYTES } else { usize::MAX };
    for quality in [AVATAR_QUALITY, 85, 75, 60, 40] {
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(Cursor::new(&mut jpeg), quality)
            .encode_image(&pixels)
            .map_err(|e| e.to_string())?;
        if jpeg.len() <= limit {
            return Ok(Picture { jpeg, pixels });
        }
    }
    Err("The picture is too big.".into())
}

pub fn picture(path: &Path) -> Result<RgbImage, String> {
    crate::appearance::picture::load(path).map_err(|e| format!("The picture can't be used: {e}."))
}

fn pick(
    name: &str,
    folder: &'static str,
    ask: impl FnOnce(&Path) -> Picked + Send + 'static,
    done: fn(PathBuf, Shape),
    shape: Shape,
) {
    let _ = std::thread::Builder::new().name(format!("swiftcloud-{name}")).spawn(move || {
        let home = crate::storage::home().unwrap_or_default();
        let start = Some(home.join(folder)).filter(|d| d.is_dir()).unwrap_or(home);
        match ask(&start) {
            Picked::Folder(path) => done(path, shape),
            Picked::Cancelled => {}
            Picked::Unavailable => toast("There is no file chooser here (on Linux: install zenity or kdialog)."),
        }
    });
}

pub fn choose_picture(shape: Shape) {
    let prompt = match shape {
        Shape::Avatar => "Choose a profile picture.",
        Shape::Banner => "Choose a header image.",
        Shape::Artwork => "Choose the artwork.",
    };
    let done = |path: PathBuf, shape| send(EditEvent::Picture(shape, picture(&path).map(Box::new)));
    pick("picture", "Pictures", move |dir| system::pick_picture(prompt, dir), done, shape);
}

pub fn choose_audio() {
    let done = |path, _| send(EditEvent::File(path));
    pick("file", "Music", |dir| system::pick_audio("Choose a track to upload.", dir), done, Shape::Artwork);
}

impl Services {
    fn profiles(&self) -> ProfileEditor {
        ProfileEditor::new(self.client.clone())
    }

    fn own_tracks(&self) -> TrackEditor {
        TrackEditor::new(self.official.clone())
    }

    fn mine(&self, id: i64) -> bool {
        *self.account.read().unwrap() == Some(id)
    }

    pub fn edit_profile(self: &Arc<Self>) {
        self.spawn("edit-profile", |s| {
            let result = s.profiles().load().and_then(|p| match s.mine(p.id) {
                true => Ok(Box::new(p)),
                false => Err(Error::Message("The soundcloud.com session is another account's. Sign in again.".into())),
            });
            send(EditEvent::Profile(result.map_err(Failure::from)));
        });
    }

    /// Writes the profile: the details, then the pictures. What worked before something
    /// didn't stays, and is said.
    /// `over`: also over what was changed somewhere else meanwhile.
    pub fn save_profile(self: &Arc<Self>, before: Profile, after: Profile, avatar: Change, banner: Change, over: bool) {
        self.spawn("save-profile", move |s| {
            let editor = s.profiles();
            // The account may have been switched since the form was filled.
            if !s.mine(before.id) {
                let e = Failure { text: "Another account is signed in now.".into(), elsewhere: false };
                return send(EditEvent::ProfileSaved(Saved { error: Some(e), ..Default::default() }));
            }
            let mut saved = Saved::default();
            let merge = match editor.merge(&before, &after) {
                Ok(m) => m,
                Err(e) => return send(EditEvent::ProfileSaved(Saved { error: Some(e.into()), ..saved })),
            };
            if !over && !merge.conflicts.is_empty() {
                return send(EditEvent::ProfileSaved(Saved { conflicts: merge.conflicts, ..saved }));
            }
            let (before, after) = (merge.before, merge.after);
            saved.merged = Some(Box::new(after.clone()));
            let result = (|| -> swiftcloud_core::error::Result<()> {
                match editor.save(&before, &after) {
                    Ok(()) => saved.details = true,
                    // The pictures are saves of their own.
                    Err(Error::Message(m)) if m == NOT_SHOWN => saved.pending = true,
                    Err(e) => return Err(e),
                }
                match &avatar {
                    Change::Keep => {}
                    Change::Set(p) => {
                        editor.set_avatar(&p.jpeg)?;
                    }
                    Change::Remove => editor.remove_avatar()?,
                }
                saved.avatar = true;
                match &banner {
                    Change::Keep => {}
                    Change::Set(p) => editor.set_banner(&p.jpeg)?,
                    Change::Remove => editor.remove_banner()?,
                }
                saved.banner = true;
                Ok(())
            })();
            // Only a note when nothing went wrong besides.
            saved.error = match (result, saved.pending) {
                (Ok(()), false) => None,
                (Ok(()), true) => Some(Error::Message(NOT_SHOWN.into()).into()),
                (Err(e), false) => Some(e.into()),
                (Err(e), true) => {
                    saved.pending = false;
                    let f = Failure::from(e);
                    let picture = if saved.avatar { "header image" } else { "profile picture" };
                    let text = format!("The {picture} wasn't saved: {} The details don't show yet.", f.text);
                    Some(Failure { text, elsewhere: true })
                }
            };
            // The profile as SoundCloud has it now, for the page, the sidebar and the switcher.
            if saved.details || saved.avatar || saved.banner {
                if let Ok(user) = s.catalog.user(before.id, 0) {
                    if s.mine(user.id) {
                        s.adopt(&user);
                        s.reload();
                    }
                }
            }
            send(EditEvent::ProfileSaved(saved));
        });
    }

    pub fn edit_track(self: &Arc<Self>, id: i64) {
        self.spawn("edit-track", move |s| {
            let result = s.own_tracks().load(id).map(Box::new).map_err(Failure::from);
            send(EditEvent::Track(id, result));
        });
    }

    pub fn save_track(self: &Arc<Self>, id: i64, before: TrackForm, after: TrackForm, artwork: Option<Picture>) {
        self.spawn("save-track", move |s| {
            let result = s.own_tracks().save(id, &before, &after, artwork.as_ref().map(|p| p.jpeg.as_slice()));
            if result.is_ok() {
                s.track_again(id);
            }
            send(EditEvent::TrackSaved(id, result.map_err(Failure::from)));
        });
    }

    /// The track as SoundCloud has it now, past the cache.
    fn track_again(&self, id: i64) {
        let Ok(j) = self.client.get(&format!("tracks/{id}"), &[]) else { return };
        let Some(t) = TrackInfo::from_json(&j) else { return };
        use swiftcloud_core::sync_store::SyncStore;
        SyncStore::upsert_tracks(&*self.store, std::slice::from_ref(&t));
        let track = super::Converter::new(&self.store).track(&t, self.ready_ids().contains(&id));
        post(ServiceEvent::Track {
            id,
            result: Ok(Box::new(super::TrackFetch { track, referenced: Default::default() })),
        });
    }

    pub fn delete_track(self: &Arc<Self>, id: i64, title: String) {
        self.spawn("delete-track", move |s| {
            let editor = s.own_tracks();
            // Read first: it refuses another account's track.
            match editor.load(id).and_then(|_| editor.delete(id)) {
                Ok(()) => {
                    notice(format!("Deleted “{title}”"));
                    send(EditEvent::TrackGone(id));
                }
                Err(e) => s.fail(e),
            }
        });
    }

    /// Uploads a track; `stop` ends it. Then SoundCloud's processing is watched.
    pub fn upload_track(
        self: &Arc<Self>,
        file: PathBuf,
        form: TrackForm,
        artwork: Option<Picture>,
        stop: Arc<AtomicBool>,
    ) {
        self.spawn("upload", move |s| {
            let editor = s.own_tracks();
            let account = *s.account.read().unwrap();
            if account.is_none() || s.official.connected_account() != account {
                return send(EditEvent::Uploaded(Err(Error::OfficialNotConnected.into())));
            }
            let mut sent_all = false;
            let mut told: Option<(Instant, u64)> = None;
            let mut progress = |sent: u64, total: u64| {
                let due = told.is_none_or(|(at, _)| at.elapsed() > Duration::from_millis(150)) || sent == total;
                if due && told.is_none_or(|(_, n)| n != sent) {
                    told = Some((Instant::now(), sent));
                    send(EditEvent::Progress(sent, total));
                }
                sent_all = sent >= total;
                // Once all of it is there the track is made: too late to stop.
                sent_all || !stop.load(Ordering::SeqCst)
            };
            let result = editor.upload(&file, &form, artwork.as_ref().map(|p| p.jpeg.as_slice()), &mut progress);
            let id = match result {
                Ok(id) => id,
                // What was stopped in time made no track.
                Err(_) if !sent_all && stop.load(Ordering::SeqCst) => return send(EditEvent::Uploaded(Ok(None))),
                Err(e) => return send(EditEvent::Uploaded(Err(e.into()))),
            };
            send(EditEvent::Uploaded(Ok(Some(id))));
            let title = form.title.trim().to_string();
            notice(format!("Uploaded “{title}”. SoundCloud is processing it."));
            let start = Instant::now();
            let mut wait = 3;
            while start.elapsed() < PROCESSING_MAX && *s.account.read().unwrap() == account {
                std::thread::sleep(Duration::from_secs(wait));
                wait = (wait + 2).min(15);
                match editor.processing(id) {
                    Ok(Processing::Finished) => {
                        notice(format!("“{title}” is ready"));
                        return send(EditEvent::TracksChanged);
                    }
                    Ok(Processing::Failed) => return toast(format!("SoundCloud couldn't process “{title}”.")),
                    _ => {}
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_cut_around_the_middle() {
        // Left half black, right half white, with a red middle column of 200.
        let wide = RgbImage::from_fn(1000, 200, |x, _| match x {
            0..400 => image::Rgb([0, 0, 0]),
            400..600 => image::Rgb([255, 0, 0]),
            _ => image::Rgb([255, 255, 255]),
        });
        let p = shaped(&wide, Shape::Avatar, Crop::MIDDLE).unwrap();
        assert_eq!(p.pixels.dimensions(), (200, 200), "never blown up");
        assert_eq!(p.pixels.get_pixel(0, 100).0, [255, 0, 0]);
        assert_eq!(p.pixels.get_pixel(199, 100).0, [255, 0, 0]);
        assert_eq!(image::load_from_memory(&p.jpeg).unwrap().to_rgb8().dimensions(), (200, 200));

        let big = RgbImage::new(2400, 1800);
        assert_eq!(shaped(&big, Shape::Avatar, Crop::MIDDLE).unwrap().pixels.dimensions(), (500, 500));
        assert_eq!(shaped(&big, Shape::Artwork, Crop::MIDDLE).unwrap().pixels.dimensions(), (1400, 1400));
    }

    #[test]
    fn a_crop_is_the_part_the_frame_shows() {
        // Every pixel says where it is.
        let image = RgbImage::from_fn(1000, 500, |x, y| image::Rgb([(x / 4) as u8, (y / 2) as u8, 0]));
        let crop = Crop { x: 0.75, y: 0.25, zoom: 2.0 };
        let p = shaped(&image, Shape::Avatar, crop).unwrap();
        // 250 × 250 around (750, 125).
        assert_eq!(p.pixels.dimensions(), (250, 250));
        assert_eq!(p.pixels.get_pixel(0, 0).0[..2], [156, 0]);
        assert_eq!(p.pixels.get_pixel(249, 249).0[..2], [218, 124]);
        // Out of the picture it stops at the edge.
        let p = shaped(&image, Shape::Avatar, Crop { x: 2.0, y: -1.0, zoom: 4.0 }).unwrap();
        assert_eq!(p.pixels.get_pixel(124, 0).0[..2], [249, 0]);
        for size in [(1, 1), (2560, 16), (16, 2560), (2480, 520)] {
            for shape in [Shape::Avatar, Shape::Banner, Shape::Artwork] {
                let (w, h) = shape.fit(size);
                assert!(w <= 1.0 && h <= 1.0 && (w == 1.0 || h == 1.0), "{size:?}");
                shaped(&RgbImage::new(size.0, size.1), shape, Crop { x: 0.0, y: 1.0, zoom: 4.0 }).unwrap();
            }
        }
    }

    #[test]
    fn a_header_fits_whatever_the_picture() {
        let mut seed = 1u32;
        let noise = RgbImage::from_fn(700, 900, |_, _| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            image::Rgb([(seed >> 24) as u8, (seed >> 16) as u8, (seed >> 8) as u8])
        });
        for image in [noise, RgbImage::new(16, 16), RgbImage::new(2560, 16)] {
            let p = shaped(&image, Shape::Banner, Crop::MIDDLE).unwrap();
            assert_eq!(p.pixels.dimensions(), BANNER_SIZE);
            assert!(p.jpeg.len() <= BANNER_BYTES);
        }
    }
}
