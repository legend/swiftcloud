//! The account's own tracks: editing, deleting and uploading, all through the official API
//! (its OpenAPI document, 2026-11).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Map, Value};

use crate::api::Method;
use crate::auth::OfficialSession;
use crate::dto::urn;
use crate::error::{Error, Result};
use crate::upload::{Body, Part, Progress, Uploader};

/// What the site takes at most.
pub const MAX_FILE: u64 = 5 * 1024 * 1024 * 1024;
pub const TITLE_MAX: usize = 100;
/// The sound files SoundCloud reads.
pub const AUDIO: [&str; 13] =
    ["aiff", "aif", "wav", "flac", "alac", "ogg", "mp2", "mp3", "aac", "amr", "wma", "m4a", "opus"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackForm {
    pub title: String,
    /// Who it is by, when that isn't the account's name.
    pub artist: String,
    pub genre: String,
    pub tags: Vec<String>,
    pub description: String,
    /// The end of its address; empty when uploading: made from the title.
    pub permalink: String,
    pub private: bool,
    pub downloadable: bool,
    pub commentable: bool,
}

impl Default for TrackForm {
    fn default() -> Self {
        Self {
            title: String::new(),
            artist: String::new(),
            genre: String::new(),
            tags: Vec::new(),
            description: String::new(),
            permalink: String::new(),
            // Nothing goes public that nobody said should.
            private: true,
            downloadable: false,
            commentable: true,
        }
    }
}

impl TrackForm {
    fn from_json(j: &Value) -> Self {
        let s = |k: &str| j[k].as_str().unwrap_or("").to_string();
        Self {
            title: s("title"),
            artist: s("metadata_artist"),
            genre: s("genre"),
            tags: crate::model_util::parse_tag_list(&s("tag_list")),
            description: s("description"),
            permalink: match s("permalink") {
                p if !p.is_empty() => p,
                _ => permalink_of(&s("permalink_url")),
            },
            private: j["sharing"].as_str() == Some("private"),
            downloadable: j["downloadable"].as_bool().unwrap_or(false),
            commentable: j["commentable"].as_bool().unwrap_or(true),
        }
    }

    pub fn problem(&self) -> Option<String> {
        let title = self.title.trim();
        let link = self.permalink.trim();
        if title.is_empty() {
            Some("Enter a title.".into())
        } else if title.chars().count() > TITLE_MAX {
            Some(format!("Enter a title that is up to {TITLE_MAX} characters."))
        } else if !link.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"-_".contains(&c)) {
            Some("Use only numbers, lowercase letters, underscores, or hyphens in the link.".into())
        } else {
            None
        }
    }

    fn sharing(&self) -> &'static str {
        crate::playlist_parts::sharing(self.private)
    }

    /// Only what differs from `before`: a field this form doesn't know the truth about (one
    /// the API left out) is never written.
    fn changes(&self, before: &Self) -> Map<String, Value> {
        let mut m = Map::new();
        let mut put = |k: &str, new: Value, old: Value| {
            if new != old {
                m.insert(k.into(), new);
            }
        };
        put("title", json!(self.title.trim()), json!(before.title));
        put("metadata_artist", json!(self.artist.trim()), json!(before.artist));
        put("genre", json!(self.genre.trim()), json!(before.genre));
        put("tag_list", json!(tag_list(&self.tags)), json!(tag_list(&before.tags)));
        put("description", json!(self.description.trim_end()), json!(before.description.trim_end()));
        if !self.permalink.trim().is_empty() {
            put("permalink", json!(self.permalink.trim()), json!(before.permalink));
        }
        put("sharing", json!(self.sharing()), json!(before.sharing()));
        put("downloadable", json!(self.downloadable), json!(before.downloadable));
        put("commentable", json!(self.commentable), json!(before.commentable));
        m
    }
}

/// `rap "lo fi" beat`: tags separated by spaces, those with spaces in quotes.
pub fn tag_list(tags: &[String]) -> String {
    let one = |t: &String| {
        let t = t.trim().replace('"', "");
        if t.contains(char::is_whitespace) {
            format!("\"{t}\"")
        } else {
            t
        }
    };
    tags.iter().map(one).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The tags someone typed, commas (or #) between them.
pub fn typed_tags(text: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    text.split([',', '#', '\n'])
        .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|t| !t.is_empty() && seen.insert(t.to_lowercase()))
        .collect()
}

fn permalink_of(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or("").trim_end_matches('/');
    let mut parts = path.split('/').skip(4);
    parts.next().unwrap_or("").to_string()
}

/// A sound file SoundCloud reads, by its name.
pub fn is_audio(path: &Path) -> bool {
    AUDIO.contains(&extension(path).as_str())
}

fn extension(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase()
}

/// A sound file that may be uploaded: what it is called without its ending.
pub fn check_audio(path: &Path) -> Result<String> {
    let ext = extension(path);
    if !is_audio(path) {
        return Err(Error::Message(format!("SoundCloud doesn't read this kind of file ({ext}).")));
    }
    let len = std::fs::metadata(path).map_err(|e| Error::Message(format!("The file can't be read: {e}.")))?.len();
    if len == 0 {
        return Err(Error::Message("The file is empty.".into()));
    }
    if len > MAX_FILE {
        return Err(Error::Message("The file is over 5 GB.".into()));
    }
    Ok(path.file_stem().and_then(|s| s.to_str()).unwrap_or("Untitled").to_string())
}

/// A track's state while SoundCloud works on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Processing {
    Working,
    Finished,
    Failed,
}

pub struct TrackEditor {
    official: Arc<OfficialSession>,
    uploader: Uploader,
}

impl TrackEditor {
    pub fn new(official: Arc<OfficialSession>) -> Self {
        Self { official, uploader: Uploader::new() }
    }

    fn path(id: i64) -> String {
        format!("tracks/{}", urn::track(id))
    }

    /// The track's fields, if it is the connected account's.
    pub fn load(&self, id: i64) -> Result<(TrackForm, Option<String>)> {
        let j = self.official.request(Method::Get, &Self::path(id), None)?;
        let owner = urn::id_of(&j["user"]);
        if owner.is_none() || owner != self.official.connected_account() {
            return Err(Error::Message("Only your own tracks can be edited.".into()));
        }
        Ok((TrackForm::from_json(&j), j["artwork_url"].as_str().map(str::to_string)))
    }

    /// Writes what changed; a new picture goes with its own request.
    pub fn save(&self, id: i64, before: &TrackForm, after: &TrackForm, artwork: Option<&[u8]>) -> Result<()> {
        if let Some(why) = after.problem() {
            return Err(Error::Message(why));
        }
        let changes = after.changes(before);
        if !changes.is_empty() {
            self.official.request(Method::Put, &Self::path(id), Some(&json!({"track": changes})))?;
        }
        if let Some(image) = artwork {
            let parts = || vec![picture(image)];
            self.form("PUT", &Self::path(id), &parts, &mut |_, _| true)?;
        }
        Ok(())
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        self.official.request(Method::Delete, &Self::path(id), None).map(|_| ())
    }

    /// Uploads a sound file; the new track's id. Never tried twice by itself: an answer that
    /// didn't arrive may have made the track.
    pub fn upload(
        &self,
        file: &Path,
        form: &TrackForm,
        artwork: Option<&[u8]>,
        progress: &mut Progress,
    ) -> Result<i64> {
        if let Some(why) = form.problem() {
            return Err(Error::Message(why));
        }
        check_audio(file)?;
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("track").to_string();
        let file: PathBuf = file.into();
        let parts = || {
            let mut v = vec![
                Part::text("track[title]", form.title.trim()),
                Part::text("track[sharing]", form.sharing()),
                Part::text("track[downloadable]", if form.downloadable { "true" } else { "false" }),
                Part::text("track[commentable]", if form.commentable { "true" } else { "false" }),
            ];
            let tags = tag_list(&form.tags);
            for (k, value) in [
                ("artist", form.artist.trim()),
                ("genre", form.genre.trim()),
                ("tag_list", tags.as_str()),
                ("description", form.description.trim_end()),
                ("permalink", form.permalink.trim()),
            ] {
                if !value.is_empty() {
                    v.push(Part::text(&format!("track[{k}]"), value));
                }
            }
            if let Some(image) = artwork {
                v.push(picture(image));
            }
            v.push(Part {
                name: "track[asset_data]".into(),
                file: Some((name.clone(), "application/octet-stream")),
                body: Body::File(file.clone()),
            });
            v
        };
        let j = self.form("POST", "tracks", &parts, progress)?;
        urn::id_of(&j).ok_or_else(|| Error::Decoding("the uploaded track".into()))
    }

    pub fn processing(&self, id: i64) -> Result<Processing> {
        let j = self.official.request(Method::Get, &Self::path(id), None)?;
        Ok(match j["state"].as_str() {
            Some("finished") => Processing::Finished,
            Some("failed") => Processing::Failed,
            // Not said any more: it can be read, so it is there.
            None if j["streamable"].as_bool() == Some(true) => Processing::Finished,
            _ => Processing::Working,
        })
    }

    /// A form with the connection's token, once more with a fresh one when it has run out
    /// (a 401 comes before anything is made of the form).
    fn form<'a>(
        &self,
        method: &str,
        path: &str,
        parts: &dyn Fn() -> Vec<Part<'a>>,
        progress: &mut Progress,
    ) -> Result<Value> {
        let url = format!("{}{path}", self.official.api_base());
        let account = self.official.connected_account();
        for attempt in 0..2 {
            // Another account was switched to meanwhile: nothing of this goes there.
            if self.official.connected_account() != account {
                return Err(Error::OfficialNotConnected);
            }
            let access = self.official.access_token(attempt > 0)?;
            let auth = format!("OAuth {access}");
            match self.uploader.send(method, &url, &[("Authorization", &auth)], parts(), progress) {
                Err(Error::Http { status: 401, .. }) if attempt == 0 => continue,
                Err(Error::Http { status: 401, .. }) => return Err(Error::OfficialNotConnected),
                other => return other,
            }
        }
        Err(Error::OfficialNotConnected)
    }
}

fn picture(image: &[u8]) -> Part<'_> {
    Part {
        name: "track[artwork_data]".into(),
        file: Some(("artwork.jpg".into(), "image/jpeg")),
        body: Body::Bytes(image),
    }
}

#[cfg(test)]
#[path = "track_edit_tests.rs"]
mod tests;
