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
    pub avatar: bool,
    pub banner: bool,
    pub error: Option<Failure>,
}

pub enum EditEvent {
    Profile(Result<Box<Profile>, Failure>),
    ProfileSaved(Saved),
    Picture(Shape, Result<Box<Picture>, String>),
    File(PathBuf),
    Track(i64, Result<Box<(TrackForm, Option<String>)>, Failure>),
    TrackSaved(i64, Result<(), Failure>),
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

/// `image` cut to `shape`, around its middle.
fn shaped(image: &RgbImage, shape: Shape) -> Result<Picture, String> {
    let (w, h) = match shape {
        Shape::Banner => BANNER_SIZE,
        Shape::Avatar | Shape::Artwork => {
            let max = if shape == Shape::Avatar { AVATAR_SIDE } else { ARTWORK_SIDE };
            let side = image.width().min(image.height()).min(max);
            (side, side)
        }
    };
    let (iw, ih) = (u64::from(image.width()), u64::from(image.height()));
    // The largest part of the picture with the target's proportions.
    let (cw, ch) = if iw * u64::from(h) > ih * u64::from(w) {
        ((ih * u64::from(w) / u64::from(h)).max(1), ih)
    } else {
        (iw, (iw * u64::from(h) / u64::from(w)).max(1))
    };
    let (cw, ch) = (cw as u32, ch as u32);
    let part = imageops::crop_imm(image, (image.width() - cw) / 2, (image.height() - ch) / 2, cw, ch);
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

pub fn picture(path: &Path, shape: Shape) -> Result<Picture, String> {
    let image = crate::appearance::picture::load(path).map_err(|e| format!("The picture can't be used: {e}."))?;
    shaped(&image, shape)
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
    let done = |path: PathBuf, shape| send(EditEvent::Picture(shape, picture(&path, shape).map(Box::new)));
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
    pub fn save_profile(self: &Arc<Self>, before: Profile, after: Profile, avatar: Change, banner: Change) {
        self.spawn("save-profile", move |s| {
            let editor = s.profiles();
            // The account may have been switched since the form was filled.
            if !s.mine(before.id) {
                let e = Failure { text: "Another account is signed in now.".into(), elsewhere: false };
                return send(EditEvent::ProfileSaved(Saved { error: Some(e), ..Default::default() }));
            }
            let mut saved = Saved::default();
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
        let p = shaped(&wide, Shape::Avatar).unwrap();
        assert_eq!(p.pixels.dimensions(), (200, 200), "never blown up");
        assert_eq!(p.pixels.get_pixel(0, 100).0, [255, 0, 0]);
        assert_eq!(p.pixels.get_pixel(199, 100).0, [255, 0, 0]);
        assert_eq!(image::load_from_memory(&p.jpeg).unwrap().to_rgb8().dimensions(), (200, 200));

        let big = RgbImage::new(2400, 1800);
        assert_eq!(shaped(&big, Shape::Avatar).unwrap().pixels.dimensions(), (500, 500));
        assert_eq!(shaped(&big, Shape::Artwork).unwrap().pixels.dimensions(), (1400, 1400));
    }

    #[test]
    fn a_header_fits_whatever_the_picture() {
        let mut seed = 1u32;
        let noise = RgbImage::from_fn(700, 900, |_, _| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            image::Rgb([(seed >> 24) as u8, (seed >> 16) as u8, (seed >> 8) as u8])
        });
        for image in [noise, RgbImage::new(16, 16), RgbImage::new(2560, 16)] {
            let p = shaped(&image, Shape::Banner).unwrap();
            assert_eq!(p.pixels.dimensions(), BANNER_SIZE);
            assert!(p.jpeg.len() <= BANNER_BYTES);
        }
    }
}
