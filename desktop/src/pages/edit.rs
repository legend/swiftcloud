//! Edit Profile, Upload, Edit Track and Delete Track (ui/edit-sheets.slint): what the forms
//! hold and what their buttons do. The work is `services::edit` (the engine's
//! `ProfileEditor` and `TrackEditor`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use slint::{Rgb8Pixel, SharedPixelBuffer};
use swiftcloud_core::countries::{self, COUNTRIES};
use swiftcloud_core::local_tracks::FileTags;
use swiftcloud_core::profile_edit::{Field, Link, Profile};
use swiftcloud_core::track_edit::{self, TrackForm};

use super::*;
use crate::services::edit::{self, Change, Crop, EditEvent, Failure, Picture, Saved, Shape};
use crate::{Edit, EditLink};

pub(super) const PROFILE_SHEET: i32 = 7;
pub(super) const TRACK_SHEET: i32 = 8;
pub(super) const PLAYLIST_SHEET: i32 = 9;

/// SoundCloud's names of `Edit.list-type`.
const SET_TYPES: [&str; 5] = ["playlist", "album", "ep", "single", "compilation"];

/// How long SoundCloud may go on showing the profile from before a save.
const SAVE_SHOWS_WITHIN: std::time::Duration = std::time::Duration::from_secs(2 * 60 * 60);

/// What the open form is for.
#[derive(Default)]
enum Form {
    #[default]
    None,
    Profile,
    Track(i64),
    Upload,
    Playlist(i64),
}

/// A playlist's details, as its form has them.
#[derive(Clone, Default, PartialEq)]
struct ListForm {
    title: String,
    description: String,
    private: bool,
    kind: i32,
}

#[derive(Default)]
pub(super) struct Editing {
    form: Form,
    /// As it was loaded.
    profile: Profile,
    links: Vec<Link>,
    avatar: Change,
    banner: Change,
    track: TrackForm,
    list: ListForm,
    artwork: Option<Picture>,
    file: Option<PathBuf>,
    /// What the chosen file filled in, and whether its cover is the artwork: another file
    /// replaces these, never what was typed.
    auto: TrackForm,
    auto_art: bool,
    /// Being positioned.
    cropping: Option<(Shape, Arc<image::RgbImage>)>,
    /// Being uploaded; set to stop it.
    upload: Option<Arc<AtomicBool>>,
    /// Save was pressed again after being told what it undoes.
    over: bool,
    /// A save is under way: the form waits for its answer.
    saving: bool,
}

fn slint_image(p: &image::RgbImage) -> Image {
    let (w, h) = p.dimensions();
    Image::from_rgb8(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(p.as_raw(), w, h))
}

/// The country typed: its code, "" for none, None when there is no such one.
pub(super) fn country_code(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return Some(String::new());
    }
    let found = COUNTRIES.iter().find(|(_, name)| name.to_lowercase() == text.to_lowercase());
    found.map(|(code, _)| code.to_string())
}

/// The countries a text could become, those that begin with it first.
pub(super) fn country_matches(text: &str) -> Vec<&'static str> {
    let t = text.trim().to_lowercase();
    if t.is_empty() || country_code(text).is_some() {
        return Vec::new();
    }
    let starts = COUNTRIES.iter().filter(|(_, n)| n.to_lowercase().starts_with(&t));
    let within = COUNTRIES.iter().filter(|(_, n)| {
        let n = n.to_lowercase();
        !n.starts_with(&t) && n.contains(&t)
    });
    starts.chain(within).map(|(_, n)| *n).take(5).collect()
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

impl Navigator {
    fn edit_ui(&self, f: impl FnOnce(&Edit)) {
        if let Some(ui) = self.0.ui.upgrade() {
            f(&ui.global::<Edit>());
        }
    }

    pub(super) fn bind_edit(&self, ui: &AppWindow) {
        let g = ui.global::<Edit>();
        let nav = self.clone();
        g.on_edited(move || nav.edited());
        let nav = self.clone();
        g.on_link_edited(move |i, title, url| nav.link_edited(i as usize, &title, &url));
        let nav = self.clone();
        g.on_act(move |what| nav.edit_act(&what));
    }

    fn editing<R>(&self, f: impl FnOnce(&mut Editing) -> R) -> R {
        f(&mut self.0.inner.borrow_mut().edit)
    }

    // ------------------------------------------------------------ opening

    /// Resets the window's side of the form. An upload that is under way keeps the form.
    fn begin(&self, form: Form, sheet: i32) -> bool {
        if self.editing(|e| e.saving) {
            self.toast("Wait until the last change is saved.");
            return false;
        }
        let phase = i32::from(!matches!(form, Form::Upload));
        self.editing(|e| {
            *e = Editing { form, ..Default::default() };
        });
        self.edit_ui(|g| {
            g.set_phase(phase);
            g.set_uploading(false);
            g.set_error(s(""));
            g.set_elsewhere(false);
            g.set_pending(false);
            g.set_conflict(false);
            g.set_late(false);
            g.set_crop(0);
            g.set_dirty(false);
            g.set_can_save(false);
        });
        self.sheet(sheet);
        true
    }

    pub(super) fn edit_profile(&self) {
        if self.uploading() {
            return self.toast("A track is being uploaded: edit your profile when it is done.");
        }
        if self.0.inner.borrow().services.is_none() {
            return self.edit_profile_sample();
        }
        let Some(services) = self.writes("edit your profile") else { return };
        if self.begin(Form::Profile, PROFILE_SHEET) {
            services.edit_profile();
        }
    }

    /// Without the engine (made-up data) the form shows what the library knows.
    fn edit_profile_sample(&self) {
        let me = {
            let st = self.0.state.borrow();
            st.lib.account.as_ref().and_then(|a| a.user_id).and_then(|id| st.lib.user(id).cloned())
        };
        let Some(u) = me else { return };
        if !self.begin(Form::Profile, PROFILE_SHEET) {
            return;
        }
        let full = u.full_name.unwrap_or_default();
        let (first, last) = full.split_once(' ').unwrap_or((&full, ""));
        let place = u.location.unwrap_or_default();
        let (city, country) = place.split_once(", ").unwrap_or((&place, ""));
        self.profile_loaded(Ok(Box::new(Profile {
            id: u.id,
            modified: String::new(),
            username: u.username,
            permalink: u.handle.trim_start_matches('@').into(),
            first_name: first.into(),
            last_name: last.into(),
            city: city.into(),
            country_code: country_code(country).unwrap_or_default(),
            description: u.description.unwrap_or_default(),
            avatar_url: u.avatar,
            banner_url: u.banner,
            verified: u.verified,
            links: vec![Link {
                title: "Website".into(),
                url: "https://example.com".into(),
                network: "personal".into(),
            }],
        })));
    }

    pub(super) fn edit_track(&self, id: i64) {
        if self.uploading() {
            return self.toast("A track is being uploaded: edit this one when it is done.");
        }
        if self.0.inner.borrow().services.is_none() {
            let t = self.0.state.borrow().lib.track(id).cloned();
            if let (Some(t), true) = (t, self.begin(Form::Track(id), TRACK_SHEET)) {
                let form = TrackForm { title: t.title, private: false, ..Default::default() };
                self.track_form_loaded(id, Ok(Box::new((form, t.artwork))));
            }
            return;
        }
        let Some(services) = self.writes("edit tracks") else { return };
        if self.begin(Form::Track(id), TRACK_SHEET) {
            services.edit_track(id);
        }
    }

    fn uploading(&self) -> bool {
        self.editing(|e| e.upload.is_some())
    }

    /// Upload: the form, or the upload that is under way.
    pub(super) fn upload(&self) {
        if self.uploading() {
            return self.sheet(TRACK_SHEET);
        }
        if self.0.inner.borrow().services.is_some() && self.writes("upload tracks").is_none() {
            return;
        }
        // A failed one's form is still there.
        if self.editing(|e| matches!(e.form, Form::Upload) && e.file.is_some()) {
            return self.sheet(TRACK_SHEET);
        }
        if self.begin(Form::Upload, TRACK_SHEET) {
            self.edit_ui(|g| {
                g.set_uploading(true);
                g.set_file(s(""));
                g.set_has_artwork(false);
            });
            self.show_track(&TrackForm::default());
            self.edited();
        }
    }

    /// Edit… on an own playlist's or album's page.
    pub(super) fn edit_playlist(&self) {
        if self.uploading() {
            return self.toast("A track is being uploaded: edit this when it is done.");
        }
        let Some(p) = self.current_playlist() else { return };
        let allowed = self.0.inner.borrow().services.is_none() || self.writes("edit playlists").is_some();
        if !allowed || !self.0.state.borrow().lib.owns(&p) || !self.begin(Form::Playlist(p.id), PLAYLIST_SHEET) {
            return;
        }
        // What kind of album isn't known here: it is sent only when another is chosen.
        let form = ListForm {
            title: p.title,
            description: p.description.filter(|d| !d.contains("[ubc:main=")).unwrap_or_default(),
            private: !p.public,
            kind: i32::from(p.album),
        };
        self.edit_ui(|g| {
            g.set_list_heading(s(if p.album { "Edit Album" } else { "Edit Playlist" }));
            g.set_title(s(form.title.clone()));
            g.set_description(s(form.description.clone()));
            g.set_private(form.private);
            g.set_list_type(form.kind);
            g.set_phase(0);
        });
        self.editing(|e| e.list = form);
        self.edited();
    }

    fn form_list(&self) -> ListForm {
        let mut f = ListForm::default();
        self.edit_ui(|g| {
            f = ListForm {
                title: g.get_title().into(),
                description: g.get_description().into(),
                private: g.get_private(),
                kind: g.get_list_type(),
            }
        });
        f
    }

    fn list_edited(&self) {
        let (now, before) = (self.form_list(), self.editing(|e| e.list.clone()));
        let problem = if now.title.trim().is_empty() { "Enter a title." } else { "" };
        self.edit_ui(|g| {
            g.set_list_problem(s(problem));
            g.set_dirty(now != before);
            g.set_can_save(now != before && problem.is_empty());
        });
    }

    fn list_saved(&self, id: i64, result: Result<(), Failure>) {
        if !self.editing(|e| matches!(e.form, Form::Playlist(p) if p == id)) {
            return;
        }
        self.editing(|e| e.saving = false);
        let wanted = self.form_list().kind != 0;
        let changed = self.editing(|e| e.list.kind) != self.form_list().kind;
        match result {
            Ok(()) => {
                self.editing(|e| *e = Editing::default());
                if self.sheet_open(PLAYLIST_SHEET) {
                    self.sheet(0);
                }
                // What SoundCloud made of it (the library was read again before this).
                let is = self.0.state.borrow().lib.playlist(id).is_some_and(|p| p.album);
                self.toast(match changed && is != wanted {
                    true => "Saved, but SoundCloud kept its type",
                    false => "Saved",
                });
            }
            Err(f) => self.failed(0, f),
        }
    }

    pub(super) fn delete_track_dialog(&self, id: i64) {
        if self.0.inner.borrow().services.is_some() && self.writes("delete tracks").is_none() {
            return;
        }
        let Some(t) = self.0.state.borrow().lib.track(id).cloned() else { return };
        let question = format!("Delete “{}”?", t.title);
        let note = "This deletes the track from SoundCloud, with its plays, likes and comments. It can't be undone.";
        self.set_dialog(dialogs::Dialog::DeleteTrack { id, title: t.title }, &question, note);
    }

    /// The track is the signed-in account's.
    pub(super) fn own_track(&self, t: &Track) -> bool {
        let me = self.0.state.borrow().lib.account.as_ref().and_then(|a| a.user_id);
        !t.local && me.is_some() && t.user_id == me
    }

    // ------------------------------------------------------------ the form

    fn form_profile(&self) -> Option<Profile> {
        let ui = self.0.ui.upgrade()?;
        let g = ui.global::<Edit>();
        let inner = self.0.inner.borrow();
        let e = &inner.edit;
        // A country that isn't one is refused by `edited`.
        let code = match country_code(&g.get_country()) {
            Some(code) => code,
            // One the list doesn't have, as it came.
            None if g.get_country() == e.profile.country_code.as_str() => e.profile.country_code.clone(),
            None => "?".into(),
        };
        Some(Profile {
            username: g.get_username().into(),
            permalink: g.get_permalink().into(),
            first_name: g.get_first_name().into(),
            last_name: g.get_last_name().into(),
            city: g.get_city().into(),
            country_code: code,
            description: g.get_bio().into(),
            links: e
                .links
                .iter()
                .filter(|l| !(l.url.trim().is_empty() && l.title.trim().is_empty()))
                .cloned()
                .collect(),
            ..e.profile.clone()
        })
    }

    fn form_track(&self) -> TrackForm {
        let mut f = TrackForm::default();
        self.edit_ui(|g| {
            f = TrackForm {
                title: g.get_title().into(),
                artist: g.get_artist().into(),
                genre: g.get_genre().into(),
                tags: track_edit::typed_tags(&g.get_tags()),
                description: g.get_description().into(),
                permalink: g.get_link().into(),
                private: g.get_private(),
                downloadable: g.get_downloads(),
                commentable: g.get_comments(),
            }
        });
        f
    }

    fn show_track(&self, f: &TrackForm) {
        self.edit_ui(|g| {
            g.set_title(s(f.title.clone()));
            g.set_artist(s(f.artist.clone()));
            g.set_genre(s(f.genre.clone()));
            g.set_tags(s(f.tags.join(", ")));
            g.set_description(s(f.description.clone()));
            g.set_link(s(f.permalink.clone()));
            g.set_private(f.private);
            g.set_downloads(f.downloadable);
            g.set_comments(f.commentable);
        });
    }

    /// Something was typed, switched or chosen: what is wrong, and whether there is
    /// anything to save.
    pub(super) fn edited(&self) {
        self.edit_ui(|g| {
            g.set_error(s(""));
            g.set_elsewhere(false);
            g.set_pending(false);
            g.set_conflict(false);
        });
        let profile = self.editing(|e| matches!(e.form, Form::Profile));
        if self.editing(|e| matches!(e.form, Form::Playlist(_))) {
            self.list_edited();
        } else if profile {
            self.profile_edited();
        } else {
            self.track_edited();
        }
    }

    fn profile_edited(&self) {
        let Some(after) = self.form_profile() else { return };
        // Told per row, so with the empty ones.
        let links = self.editing(|e| e.links.clone());
        let shown = Profile { links, ..after.clone() };
        let (before, pictures) = self.editing(|e| (e.profile.clone(), !e.avatar.is_keep() || !e.banner.is_keep()));
        let problems = shown.new_problems(&before);
        let problem = |f: Field| s(problems.iter().find(|(p, _)| *p == f).map(|(_, t)| t.clone()).unwrap_or_default());
        let changed = pictures || after != before;
        self.edit_ui(|g| {
            g.set_username_problem(problem(Field::Username));
            g.set_permalink_problem(problem(Field::Permalink));
            g.set_first_problem(problem(Field::FirstName));
            g.set_last_problem(problem(Field::LastName));
            g.set_city_problem(problem(Field::City));
            g.set_country_problem(problem(Field::Country));
            let matches: Vec<SharedString> = country_matches(&g.get_country()).into_iter().map(s).collect();
            g.set_country_matches(ModelRc::new(VecModel::from(matches)));
            let model = g.get_links();
            for i in 0..model.row_count() {
                if let Some(row) = model.row_data(i) {
                    let now = problem(Field::Link(i));
                    // Only the rows it differs for: the row being typed in stays as it is.
                    if row.problem != now {
                        model.set_row_data(i, EditLink { problem: now, ..row });
                    }
                }
            }
            g.set_verified_risk(before.verified && after.username.trim() != before.username);
            g.set_dirty(changed);
            g.set_can_save(changed && problems.is_empty());
        });
    }

    fn track_edited(&self) {
        let form = self.form_track();
        let (before, upload, file, artwork) =
            self.editing(|e| (e.track.clone(), matches!(e.form, Form::Upload), e.file.is_some(), e.artwork.is_some()));
        let changed = if upload { file } else { artwork || form != before };
        let problem = form.problem();
        self.edit_ui(|g| {
            // An empty new form isn't a mistake yet.
            let tell = !upload || !form.title.trim().is_empty();
            g.set_track_problem(s(problem.clone().filter(|_| tell).unwrap_or_default()));
            g.set_dirty(changed);
            g.set_can_save(changed && problem.is_none());
        });
    }

    fn link_edited(&self, i: usize, title: &str, url: &str) {
        self.editing(|e| {
            if let Some(l) = e.links.get_mut(i) {
                l.title = title.into();
                l.url = url.into();
            }
        });
        self.edit_ui(|g| {
            let model = g.get_links();
            if let Some(row) = model.row_data(i) {
                model.set_row_data(i, EditLink { title: s(title), url: s(url), ..row });
            }
        });
        self.edited();
    }

    fn show_links(&self) {
        let rows: Vec<EditLink> = self.editing(|e| {
            e.links
                .iter()
                .map(|l| EditLink { title: s(l.title.clone()), url: s(l.url.clone()), problem: s("") })
                .collect()
        });
        self.edit_ui(|g| g.set_links(ModelRc::new(VecModel::from(rows))));
    }

    // ------------------------------------------------------------ buttons

    fn edit_act(&self, what: &str) {
        let (what, arg) = what.split_once(':').unwrap_or((what, ""));
        // What is being saved stays as it is.
        let mut phase = 0;
        self.edit_ui(|g| phase = g.get_phase());
        let changes = matches!(what, "avatar" | "banner" | "artwork" | "file")
            || what.starts_with("avatar-")
            || what.starts_with("banner-")
            || what.starts_with("country")
            || what.starts_with("link-");
        if changes && phase != 0 {
            return;
        }
        match what {
            // Cancel, or Escape: not while it is being saved.
            "cancel" => {
                if self.uploading() {
                    self.sheet(0);
                } else if !self.editing(|e| e.saving) {
                    self.editing(|e| *e = Editing::default());
                    self.sheet(0);
                }
            }
            "escape" if self.editing(|e| e.cropping.is_some()) => self.end_crop(),
            "crop-cancel" => self.end_crop(),
            "crop-done" => {
                let mut crop = Crop::MIDDLE;
                self.edit_ui(|g| crop = Crop { x: g.get_crop_x(), y: g.get_crop_y(), zoom: g.get_crop_zoom() });
                let chosen = self.editing(|e| e.cropping.clone());
                self.end_crop();
                if let Some((shape, image)) = chosen {
                    edit::crop_picture(shape, image, crop);
                }
            }
            "escape" => {
                let mut dirty = false;
                self.edit_ui(|g| dirty = g.get_dirty() && g.get_phase() == 0);
                match dirty {
                    true => {
                        self.edit_ui(|g| g.set_error(s("There are changes that aren't saved. Cancel discards them.")))
                    }
                    false => self.edit_act("cancel"),
                }
            }
            "hide" => {
                self.sheet(0);
                self.toast("The upload goes on. Upload on your profile shows it again.");
            }
            "stop" => {
                let stop = self.editing(|e| e.upload.clone());
                if let Some(stop) = stop {
                    stop.store(true, Ordering::SeqCst);
                    self.edit_ui(|g| g.set_progress_text(s("Stopping…")));
                }
            }
            "save" => self.edit_save(),
            "save-over" => {
                self.editing(|e| e.over = true);
                self.edit_save();
            }
            // What was typed is given up for what is there now.
            "newest" => {
                self.editing(|e| *e = Editing { form: Form::Profile, ..Default::default() });
                self.edit_reload();
            }
            "last-save" => self.use_last_save(),
            "reload" => self.edit_reload(),
            "website" => self.edit_website(),
            "avatar" => edit::choose_picture(Shape::Avatar),
            "banner" => edit::choose_picture(Shape::Banner),
            "artwork" => edit::choose_picture(Shape::Artwork),
            "file" => edit::choose_audio(),
            "avatar-remove" => {
                self.editing(|e| {
                    let had = e.profile.avatar_url.is_some();
                    e.avatar = if had { Change::Remove } else { Change::Keep };
                });
                self.edit_ui(|g| g.set_has_avatar(false));
                self.edited();
            }
            "banner-remove" => {
                self.editing(|e| {
                    let had = e.profile.banner_url.is_some();
                    e.banner = if had { Change::Remove } else { Change::Keep };
                });
                self.edit_ui(|g| g.set_has_banner(false));
                self.edited();
            }
            "country" => {
                self.edit_ui(|g| g.set_country(s(arg)));
                self.edited();
            }
            "country-close" => self.edit_ui(|g| g.set_country_matches(ModelRc::default())),
            "link-add" => {
                self.editing(|e| e.links.push(Link::default()));
                self.show_links();
                self.edited();
            }
            "link-remove" => {
                if let Ok(i) = arg.parse::<usize>() {
                    self.editing(|e| {
                        if i < e.links.len() {
                            e.links.remove(i);
                        }
                    });
                    self.show_links();
                    self.edited();
                }
            }
            _ => {}
        }
    }

    fn edit_save(&self) {
        let (mut can, mut phase) = (false, 0);
        self.edit_ui(|g| (can, phase) = (g.get_can_save(), g.get_phase()));
        if !can || phase != 0 || self.editing(|e| e.cropping.is_some()) {
            return;
        }
        let Some(services) = self.writes("save this") else { return };
        self.edit_ui(|g| {
            g.set_error(s(""));
            g.set_elsewhere(false);
            g.set_pending(false);
            g.set_conflict(false);
            g.set_phase(3);
        });
        let track = self.form_track();
        match self.editing(|e| std::mem::take(&mut e.form)) {
            Form::Profile => {
                self.editing(|e| e.form = Form::Profile);
                let Some(after) = self.form_profile() else { return };
                let (before, avatar, banner) = self.editing(|e| {
                    e.saving = true;
                    (e.profile.clone(), e.avatar.clone(), e.banner.clone())
                });
                let over = self.editing(|e| std::mem::take(&mut e.over));
                services.save_profile(before, after, avatar, banner, over);
            }
            Form::Track(id) => {
                let (before, artwork) = self.editing(|e| {
                    e.form = Form::Track(id);
                    e.saving = true;
                    (e.track.clone(), e.artwork.clone())
                });
                services.save_track(id, before, track, artwork);
            }
            Form::Upload => {
                let stop = Arc::new(AtomicBool::new(false));
                let (file, artwork) = self.editing(|e| {
                    e.form = Form::Upload;
                    e.upload = Some(stop.clone());
                    (e.file.clone(), e.artwork.clone())
                });
                self.edit_ui(|g| {
                    g.set_progress(0.0);
                    g.set_progress_text(s("Connecting…"));
                });
                if let Some(file) = file {
                    services.upload_track(file, track, artwork, stop);
                }
            }
            Form::Playlist(id) => {
                let now = self.form_list();
                let before = self.editing(|e| {
                    e.form = Form::Playlist(id);
                    e.saving = true;
                    e.list.clone()
                });
                let text = |a: &str, b: &str| (a.trim() != b.trim()).then(|| a.trim().to_string());
                services.save_playlist(
                    id,
                    swiftcloud_core::playlist_parts::PlaylistEdit {
                        title: text(&now.title, &before.title),
                        description: text(&now.description, &before.description),
                        sharing: (now.private != before.private)
                            .then(|| swiftcloud_core::playlist_parts::sharing(now.private).to_string()),
                        set_type: (now.kind != before.kind)
                            .then(|| SET_TYPES.get(now.kind as usize).unwrap_or(&"playlist").to_string()),
                        tracks: None,
                    },
                );
            }
            Form::None => {}
        }
    }

    fn edit_reload(&self) {
        let Some(services) = self.services() else { return };
        self.edit_ui(|g| g.set_phase(1));
        match self.editing(|e| std::mem::take(&mut e.form)) {
            Form::Profile => {
                self.editing(|e| e.form = Form::Profile);
                services.edit_profile();
            }
            Form::Track(id) => {
                self.editing(|e| e.form = Form::Track(id));
                services.edit_track(id);
            }
            other => self.editing(|e| e.form = other),
        }
    }

    /// The page on soundcloud.com where the same can be done.
    fn edit_website(&self) {
        let track = self.editing(|e| if let Form::Track(id) = e.form { Some(id) } else { None });
        let url = {
            let st = self.0.state.borrow();
            match track {
                Some(id) => st.lib.track(id).and_then(|t| t.permalink.clone()),
                None => {
                    let me = st.lib.account.as_ref().and_then(|a| a.user_id);
                    me.and_then(|id| st.lib.user(id)).and_then(|u| u.permalink.clone())
                }
            }
        };
        self.open_link(url.or_else(|| Some("https://soundcloud.com/you".into())));
    }

    // ------------------------------------------------------------ answers

    pub(super) fn edit_event(&self, event: EditEvent) {
        match event {
            EditEvent::Profile(result) => self.profile_loaded(result),
            EditEvent::ProfileSaved(saved) => self.profile_saved(saved),
            EditEvent::Picture(shape, result) => self.picture_picked(shape, result),
            EditEvent::Cropped(shape, result) => self.picture_cropped(shape, result),
            EditEvent::Tags(path, found) => self.tags_read(&path, found.0, found.1),
            EditEvent::File(path) => self.file_picked(path),
            EditEvent::Track(id, result) => self.track_form_loaded(id, result),
            EditEvent::TrackSaved(id, result) => self.track_saved(id, result),
            EditEvent::PlaylistSaved(id, result) => self.list_saved(id, result),
            EditEvent::TrackGone(id) => self.track_gone(id),
            EditEvent::Progress(sent, total) => self.upload_progress(sent, total),
            EditEvent::Uploaded(result) => self.upload_ended(result),
            EditEvent::TracksChanged => self.own_tracks_changed(),
        }
    }

    fn failed(&self, phase: i32, f: Failure) {
        self.edit_ui(|g| {
            g.set_error(s(f.text));
            g.set_elsewhere(f.elsewhere);
            g.set_phase(phase);
        });
    }

    fn profile_loaded(&self, result: Result<Box<Profile>, Failure>) {
        if !self.editing(|e| matches!(e.form, Form::Profile)) {
            return; // closed meanwhile
        }
        let p = match result {
            Ok(p) => *p,
            Err(f) => return self.failed(2, f),
        };
        // The pictures the app already shows for this user.
        let (avatar, banner) = {
            let st = self.0.state.borrow();
            let mut inner = self.0.inner.borrow_mut();
            let user = st.lib.user(p.id);
            let url = user.and_then(|u| u.avatar.clone()).or(p.avatar_url.clone());
            let avatar = build::art(&mut inner, &st, &url, build::side::HERO);
            let banner = user.and_then(|u| u.banner.clone()).or(p.banner_url.clone());
            let banner = match banner {
                Some(url) if crate::art::is_remote(&url) => build::held_banner(&mut inner, &url),
                _ => (Image::default(), false),
            };
            (avatar, banner)
        };
        self.show_details(&p);
        let late = self.unseen_save(&p).is_some();
        self.edit_ui(|g| g.set_late(late));
        self.edit_ui(|g| {
            g.set_has_avatar(p.avatar_url.is_some() && avatar.1);
            g.set_avatar(avatar.0);
            g.set_has_banner(p.banner_url.is_some() && banner.1);
            g.set_banner(banner.0);
            g.set_phase(0);
        });
        self.editing(|e| {
            e.links = p.links.clone();
            e.profile = p;
        });
        self.show_links();
        self.edited();
    }

    fn show_details(&self, p: &Profile) {
        self.edit_ui(|g| {
            g.set_username(s(p.username.clone()));
            g.set_permalink(s(p.permalink.clone()));
            g.set_first_name(s(p.first_name.clone()));
            g.set_last_name(s(p.last_name.clone()));
            g.set_city(s(p.city.clone()));
            g.set_country(s(countries::name_of(&p.country_code).unwrap_or(&p.country_code)));
            g.set_bio(s(p.description.clone()));
        });
    }

    /// The last profile this window sent, when the one shown hasn't got it: SoundCloud may
    /// show an old one for a long time, and saving that would undo it.
    fn unseen_save(&self, shown: &Profile) -> Option<Profile> {
        let inner = self.0.inner.borrow();
        let (at, sent) = inner.edit_sent.as_ref()?;
        let unseen = sent.id == shown.id && at.elapsed() < SAVE_SHOWS_WITHIN && !sent.same_details(shown);
        unseen.then(|| sent.clone())
    }

    /// Fills the form with the last save.
    fn use_last_save(&self) {
        let shown = self.editing(|e| e.profile.clone());
        let Some(sent) = self.unseen_save(&shown) else { return };
        self.show_details(&sent);
        self.edit_ui(|g| g.set_late(false));
        self.edited();
    }

    fn profile_saved(&self, saved: Saved) {
        let Some(form) = self.form_profile() else { return };
        // What was sent, with what had changed elsewhere.
        let sent = saved.merged.as_deref().cloned();
        let after = sent.clone().unwrap_or(form);
        if !saved.conflicts.is_empty() {
            self.editing(|e| e.saving = false);
            self.edited();
            let what = saved.conflicts.join(", ");
            let text = format!("Changed somewhere else since you opened this: {what}. Saving replaces it with yours.");
            self.failed(0, Failure { text, elsewhere: false });
            return self.edit_ui(|g| g.set_conflict(true));
        }
        // The last one sent, while SoundCloud may still show the one before.
        if let Some(p) = sent.filter(|_| saved.details || saved.pending) {
            self.0.inner.borrow_mut().edit_sent = Some((std::time::Instant::now(), p));
        }
        {
            // The library first, so the page doesn't show the old until it is read again.
            let mut inner = self.0.inner.borrow_mut();
            let id = inner.edit.profile.id;
            let mut st = self.0.state.borrow_mut();
            if let Some(u) = st.lib.user_mut(id) {
                if saved.details {
                    u.username = after.username.trim().into();
                    let full = format!("{} {}", after.first_name.trim(), after.last_name.trim());
                    u.full_name = Some(full.trim().to_string()).filter(|n| !n.is_empty());
                    let country = countries::name_of(&after.country_code);
                    u.location = swiftcloud_core::model_util::user_location(
                        Some(after.city.trim()).filter(|c| !c.is_empty()),
                        country,
                    );
                    u.description = Some(after.description.clone()).filter(|d| !d.trim().is_empty());
                }
                // A copy without one keeps the last picture (`refresh_user`): this one is gone.
                if saved.avatar && !inner.edit.avatar.is_keep() {
                    u.avatar = None;
                }
                if saved.banner && !inner.edit.banner.is_keep() {
                    u.banner = None;
                }
            }
            if let Some(p) = inner.remote.profiles.get_mut(&id) {
                if saved.details {
                    p.set_links(after.links.clone());
                }
                p.forget_load();
            }
            let e = &mut inner.edit;
            e.saving = false;
            if saved.details {
                // As saved, with the links as they are in the rows.
                e.profile = Profile { links: e.links.clone(), ..after };
            }
            if saved.avatar {
                match std::mem::take(&mut e.avatar) {
                    Change::Remove => e.profile.avatar_url = None,
                    Change::Set(_) => e.profile.avatar_url = Some(String::new()),
                    Change::Keep => {}
                }
            }
            if saved.banner {
                match std::mem::take(&mut e.banner) {
                    Change::Remove => e.profile.banner_url = None,
                    Change::Set(_) => e.profile.banner_url = Some(String::new()),
                    Change::Keep => {}
                }
            }
        }
        match saved.error {
            None => {
                self.editing(|e| *e = Editing::default());
                if self.sheet_open(PROFILE_SHEET) {
                    self.sheet(0);
                }
                self.toast("Profile saved");
            }
            Some(f) => {
                let text = if saved.pending {
                    f.text
                } else if saved.details && saved.avatar {
                    format!("The header image wasn't saved: {} Everything else was.", f.text)
                } else if saved.details {
                    format!("Your details were saved, the pictures weren't: {}", f.text)
                } else {
                    f.text
                };
                // `edited` clears them.
                self.edited();
                self.failed(0, Failure { text, elsewhere: f.elsewhere });
                self.edit_ui(|g| g.set_pending(saved.pending));
            }
        }
        self.show();
    }

    fn sheet_open(&self, n: i32) -> bool {
        self.0.ui.upgrade().is_some_and(|ui| ui.global::<crate::Pages>().get_sheet() == n)
    }

    /// The open form takes this picture now (it isn't gone, or being saved).
    fn takes_picture(&self, shape: Shape) -> bool {
        let mut phase = 0;
        self.edit_ui(|g| phase = g.get_phase());
        let fits = self.editing(|e| {
            matches!(
                (&e.form, shape),
                (Form::Profile, Shape::Avatar | Shape::Banner) | (Form::Track(_) | Form::Upload, Shape::Artwork)
            )
        });
        fits && phase == 0
    }

    /// A picture was chosen: it is positioned first.
    fn picture_picked(&self, shape: Shape, result: Result<Box<image::RgbImage>, String>) {
        if !self.takes_picture(shape) {
            return;
        }
        let image = match result {
            Ok(p) => Arc::new(*p),
            Err(text) => return self.failed(0, Failure { text, elsewhere: false }),
        };
        let (w, h) = shape.fit(image.dimensions());
        let shown = slint_image(&image);
        self.editing(|e| e.cropping = Some((shape, image)));
        self.edit_ui(|g| {
            g.set_crop_image(shown);
            g.set_crop_w(w);
            g.set_crop_h(h);
            g.set_crop_zoom(1.0);
            g.set_crop_x(0.5);
            g.set_crop_y(0.5);
            g.set_crop(match shape {
                Shape::Avatar => 1,
                Shape::Banner => 2,
                Shape::Artwork => 3,
            });
        });
    }

    fn end_crop(&self) {
        self.editing(|e| e.cropping = None);
        self.edit_ui(|g| {
            g.set_crop(0);
            g.set_crop_image(Image::default());
        });
        // The positioning had the keyboard.
        if let Some(ui) = self.0.ui.upgrade() {
            ui.invoke_focus_shortcuts();
        }
    }

    fn picture_cropped(&self, shape: Shape, result: Result<Box<Picture>, String>) {
        if !self.takes_picture(shape) {
            return;
        }
        match result {
            Ok(p) => {
                self.editing(|e| e.auto_art = false);
                self.use_picture(shape, *p);
            }
            Err(text) => self.failed(0, Failure { text, elsewhere: false }),
        }
    }

    fn use_picture(&self, shape: Shape, p: Picture) {
        let shown = slint_image(&p.pixels);
        self.edit_ui(|g| match shape {
            Shape::Avatar => {
                g.set_avatar(shown);
                g.set_has_avatar(true);
            }
            Shape::Banner => {
                g.set_banner(shown);
                g.set_has_banner(true);
            }
            Shape::Artwork => {
                g.set_artwork(shown);
                g.set_has_artwork(true);
            }
        });
        self.editing(|e| match shape {
            Shape::Avatar => e.avatar = Change::Set(p),
            Shape::Banner => e.banner = Change::Set(p),
            Shape::Artwork => e.artwork = Some(p),
        });
        self.edited();
    }

    /// Whether a file dropped now would be uploaded: on the own profile, or on the open
    /// upload form.
    pub(super) fn takes_upload(&self) -> bool {
        let Some(ui) = self.0.ui.upgrade() else { return false };
        let g = ui.global::<crate::Pages>();
        match g.get_sheet() {
            TRACK_SHEET => {
                ui.global::<Edit>().get_phase() == 0
                    && self.editing(|e| matches!(e.form, Form::Upload) && e.cropping.is_none())
            }
            0 => {
                let profile = matches!(g.get_kind(), PageKind::Profile | PageKind::User);
                profile && g.get_hero().own && !g.get_show_now_playing()
            }
            _ => false,
        }
    }

    pub(super) fn drop_upload(&self, path: PathBuf) {
        if self.uploading() {
            return self.toast("A track is being uploaded: drop this one when it is done.");
        }
        if !self.sheet_open(TRACK_SHEET) {
            self.upload();
        }
        if self.sheet_open(TRACK_SHEET) {
            self.file_picked(path);
        }
    }

    fn file_picked(&self, path: PathBuf) {
        let mut phase = 0;
        self.edit_ui(|g| phase = g.get_phase());
        if phase != 0 || !self.editing(|e| matches!(e.form, Form::Upload)) {
            return;
        }
        let name = match track_edit::check_audio(&path) {
            Ok(name) => name,
            Err(e) => return self.failed(0, e.into()),
        };
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        self.edit_ui(|g| {
            let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            g.set_file(s(format!("{file} · {}", megabytes(size))));
        });
        let title = name.chars().take(track_edit::TITLE_MAX).collect::<String>();
        self.editing(|e| e.file = Some(path.clone()));
        self.autofill(TrackForm { title, ..Default::default() });
        // The last file's cover isn't this one's.
        if self.editing(|e| std::mem::take(&mut e.auto_art)) {
            self.editing(|e| e.artwork = None);
            self.edit_ui(|g| g.set_has_artwork(false));
        }
        self.edited();
        edit::read_tags(path);
    }

    /// Fills the title, artist and genre a file gives, where nothing else was typed.
    fn autofill(&self, new: TrackForm) {
        let last = self.editing(|e| std::mem::replace(&mut e.auto, new.clone()));
        self.edit_ui(|g| {
            let free = |now: SharedString, last: &str| now.trim().is_empty() || now == last;
            if free(g.get_title(), &last.title) {
                g.set_title(s(new.title.clone()));
            }
            if free(g.get_artist(), &last.artist) {
                g.set_artist(s(new.artist.clone()));
            }
            if free(g.get_genre(), &last.genre) {
                g.set_genre(s(new.genre.clone()));
            }
        });
    }

    fn tags_read(&self, path: &std::path::Path, tags: FileTags, cover: Option<Picture>) {
        let mut phase = 0;
        self.edit_ui(|g| phase = g.get_phase());
        if phase != 0 || !self.editing(|e| matches!(e.form, Form::Upload) && e.file.as_deref() == Some(path)) {
            return;
        }
        let name = self.editing(|e| e.auto.title.clone());
        // "Artist" is for somebody else's track.
        let me = {
            let st = self.0.state.borrow();
            st.lib.account.as_ref().and_then(|a| a.user_id).and_then(|id| st.lib.user(id)).map(|u| u.username.clone())
        };
        let artist = tags.artist.filter(|a| Some(a.to_lowercase()) != me.as_ref().map(|m| m.to_lowercase()));
        let title = tags.title.filter(|t| !t.trim().is_empty()).unwrap_or(name);
        self.autofill(TrackForm {
            title: title.chars().take(track_edit::TITLE_MAX).collect(),
            artist: artist.unwrap_or_default(),
            genre: tags.genre.unwrap_or_default(),
            ..Default::default()
        });
        if let Some(p) = cover.filter(|_| self.editing(|e| e.artwork.is_none() && e.cropping.is_none())) {
            self.editing(|e| e.auto_art = true);
            self.use_picture(Shape::Artwork, p);
        }
        self.edited();
    }

    fn track_form_loaded(&self, id: i64, result: Result<Box<(TrackForm, Option<String>)>, Failure>) {
        if !self.editing(|e| matches!(e.form, Form::Track(t) if t == id)) {
            return;
        }
        let (form, artwork) = match result {
            Ok(b) => *b,
            Err(f) => return self.failed(2, f),
        };
        let (image, has) = {
            let st = self.0.state.borrow();
            let url = st.lib.track(id).and_then(|t| t.artwork.clone()).or(artwork);
            build::art(&mut self.0.inner.borrow_mut(), &st, &url, build::side::HERO)
        };
        self.show_track(&form);
        self.edit_ui(|g| {
            g.set_uploading(false);
            g.set_artwork(image);
            g.set_has_artwork(has);
            g.set_phase(0);
        });
        self.editing(|e| e.track = self_trimmed(form));
        self.edited();
    }

    fn track_saved(&self, id: i64, result: Result<(), Failure>) {
        self.editing(|e| e.saving = false);
        match result {
            Ok(()) => {
                self.editing(|e| *e = Editing::default());
                if self.sheet_open(TRACK_SHEET) {
                    self.sheet(0);
                }
                self.toast("Track saved");
                self.own_tracks_changed();
            }
            Err(f) => {
                swiftcloud_core::diag!("[edit] track {id}: {}", f.text);
                self.failed(0, f);
            }
        }
    }

    fn track_gone(&self, id: i64) {
        {
            let mut inner = self.0.inner.borrow_mut();
            for p in inner.remote.profiles.values_mut() {
                p.drop_track(id);
            }
            if inner.router.page() == Page::Pushed(Route::Track(id)) {
                inner.router.back();
            }
        }
        self.show();
    }

    fn upload_progress(&self, sent: u64, total: u64) {
        let stopping = self.editing(|e| e.upload.as_ref().is_some_and(|s| s.load(Ordering::SeqCst)));
        self.edit_ui(|g| {
            g.set_progress(if total > 0 { sent as f32 / total as f32 } else { 0.0 });
            if !stopping {
                g.set_progress_text(s(if sent >= total {
                    "Sent. Waiting for SoundCloud…".to_string()
                } else {
                    format!("{} of {} ({} %)", megabytes(sent), megabytes(total), sent * 100 / total.max(1))
                }));
            }
        });
    }

    fn upload_ended(&self, result: Result<Option<i64>, Failure>) {
        self.editing(|e| e.upload = None);
        match result {
            Ok(Some(_)) => {
                self.editing(|e| *e = Editing::default());
                if self.sheet_open(TRACK_SHEET) {
                    self.sheet(0);
                }
                self.own_tracks_changed();
            }
            Ok(None) => {
                self.edit_ui(|g| g.set_phase(0));
                self.toast("Upload stopped");
                self.edited();
            }
            Err(f) => {
                if !self.sheet_open(TRACK_SHEET) {
                    self.toast_error(&format!("The upload failed: {}", f.text));
                }
                self.failed(0, f);
            }
        }
    }

    /// The own profile's lists are asked for again.
    fn own_tracks_changed(&self) {
        {
            let st = self.0.state.borrow();
            let me = st.lib.account.as_ref().and_then(|a| a.user_id);
            let mut inner = self.0.inner.borrow_mut();
            if let Some(p) = me.and_then(|id| inner.remote.profiles.get_mut(&id)) {
                p.forget_tracks();
            }
        }
        self.show();
    }
}

/// As the form gives it back untouched (its tags are typed ones), so nothing looks changed.
fn self_trimmed(f: TrackForm) -> TrackForm {
    let tags = track_edit::typed_tags(&f.tags.join(", "));
    TrackForm { tags, ..f }
}
