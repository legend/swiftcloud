//! Editing the account's own profile: what soundcloud.com's "Edit your Profile" and header
//! image menus do (its bundle, 2026-11; docs/ENDPOINTS.md). The official API has none of it,
//! so these are api-v2 writes with the session. When SoundCloud's bot protection answers one
//! it is left at that (`Error::BlockedByBotProtection`): nothing is retried around it.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{json, Value};

use crate::api::{ApiClient, Method};
use crate::dto::urn;
use crate::error::{Error, Result};
use crate::upload::{Body, Part, Uploader};

/// The site's limits (characters).
pub const USERNAME_MAX: usize = 50;
pub const NAME_MAX: usize = 35;
pub const CITY_MAX: usize = 35;
/// The header image: at least this, at most 2 MB.
pub const BANNER_SIZE: (u32, u32) = (2480, 520);
pub const BANNER_BYTES: usize = 2 * 1024 * 1024;

/// What can be edited, as `/me` has it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    pub id: i64,
    pub username: String,
    pub permalink: String,
    pub first_name: String,
    pub last_name: String,
    pub city: String,
    /// ISO code; empty: none.
    pub country_code: String,
    pub description: String,
    pub avatar_url: Option<String>,
    pub banner_url: Option<String>,
    /// Another display name can cost it.
    pub verified: bool,
    pub links: Vec<Link>,
    /// When SoundCloud last changed it (its own text, which sorts).
    pub modified: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Link {
    pub title: String,
    pub url: String,
    /// As SoundCloud filed it; worked out again when the address changes.
    pub network: String,
}

/// The links of a profile, anybody's (`/users/ID/web-profiles`).
pub fn links_from(j: &Value) -> Option<Vec<Link>> {
    let text = |l: &Value, k: &str| l[k].as_str().unwrap_or("").to_string();
    let link =
        |l: &Value| Some(Link { url: l["url"].as_str()?.into(), title: text(l, "title"), network: text(l, "network") });
    j.as_array().map(|a| a.iter().filter_map(link).collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Username,
    Permalink,
    FirstName,
    LastName,
    City,
    Country,
    Link(usize),
}

impl Profile {
    fn from_json(j: &Value, links: Vec<Link>) -> Option<Profile> {
        let s = |k: &str| j[k].as_str().unwrap_or("").to_string();
        let avatar = j["avatar_url"].as_str().filter(|u| !u.contains("default_avatar"));
        Some(Profile {
            id: crate::api::int_coerced(&j["id"])?,
            username: s("username"),
            permalink: s("permalink"),
            first_name: s("first_name"),
            last_name: s("last_name"),
            city: s("city"),
            country_code: s("country_code"),
            description: s("description"),
            avatar_url: avatar.map(str::to_string),
            banner_url: j["visuals"]["visuals"][0]["visual_url"].as_str().map(str::to_string),
            verified: j["verified"].as_bool().unwrap_or(false),
            links,
            modified: s("last_modified"),
        })
    }

    /// The fields the site saves, all seven of them. No city is null: with an empty one
    /// SoundCloud answers 200 and drops the whole request.
    fn attributes(&self) -> Value {
        let city = Some(self.city.trim()).filter(|c| !c.is_empty());
        let country = Some(&self.country_code).filter(|c| !c.is_empty());
        json!({
            "city": city,
            "country_code": country,
            "first_name": self.first_name.trim(),
            "last_name": self.last_name.trim(),
            "description": self.description.trim_end(),
            "permalink": self.permalink.trim(),
            "username": self.username.trim(),
        })
    }

    /// The texts are the same (not the links or pictures, saved on their own).
    pub fn same_details(&self, other: &Profile) -> bool {
        self.attributes() == other.attributes()
    }

    /// What is wrong with it, as the site says it.
    pub fn problems(&self) -> Vec<(Field, String)> {
        let mut v = Vec::new();
        let long = |s: &str, max: usize| s.trim().chars().count() > max;
        if self.username.trim().is_empty() {
            v.push((Field::Username, "Enter your display name.".into()));
        } else if long(&self.username, USERNAME_MAX) {
            v.push((Field::Username, format!("Enter a display name that is up to {USERNAME_MAX} characters.")));
        }
        if let Some(why) = permalink_problem(self.permalink.trim()) {
            v.push((Field::Permalink, why.into()));
        }
        for (field, value) in [(Field::FirstName, &self.first_name), (Field::LastName, &self.last_name)] {
            if long(value, NAME_MAX) {
                v.push((field, format!("Enter a name that is up to {NAME_MAX} characters.")));
            }
        }
        if long(&self.city, CITY_MAX) {
            v.push((Field::City, format!("Enter a city that is up to {CITY_MAX} characters.")));
        }
        if !self.country_code.is_empty() && crate::countries::name_of(&self.country_code).is_none() {
            v.push((Field::Country, "Choose a country from the list.".into()));
        }
        for (i, l) in self.links.iter().enumerate() {
            if l.url.trim().is_empty() && l.title.trim().is_empty() {
                continue;
            }
            if normal_link(&l.url).is_none() {
                v.push((Field::Link(i), "This URL or email is invalid.".into()));
            } else if l.title.trim().is_empty() {
                v.push((Field::Link(i), "Give the link a title.".into()));
            }
        }
        v
    }
}

/// The site's rules for a profile URL, in its order and words.
impl Profile {
    /// What is wrong with what was changed since `before`: an old address or link that
    /// today's rules wouldn't take doesn't keep the rest from being saved.
    pub fn new_problems(&self, before: &Profile) -> Vec<(Field, String)> {
        let mut v = self.problems();
        v.retain(|(field, _)| match field {
            Field::Username => self.username != before.username,
            Field::Permalink => self.permalink != before.permalink,
            Field::FirstName => self.first_name != before.first_name,
            Field::LastName => self.last_name != before.last_name,
            Field::City => self.city != before.city,
            Field::Country => self.country_code != before.country_code,
            Field::Link(i) => !before.links.contains(&self.links[*i]),
        });
        v
    }
}

pub fn permalink_problem(p: &str) -> Option<&'static str> {
    let edge = |c: Option<char>| matches!(c, Some('_' | '-'));
    if p.is_empty() {
        Some("Enter a profile URL.")
    } else if edge(p.chars().next()) {
        Some("Profile URLs must not start with an underscore or hyphen.")
    } else if edge(p.chars().last()) {
        Some("Profile URLs must not end with an underscore or hyphen.")
    } else if p.as_bytes().windows(2).any(|w| w.iter().all(|c| b"_-".contains(c))) {
        Some("Profile URLs must not have two consecutive underscores or hyphens.")
    } else if !p.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c)) {
        Some("Use only numbers, lowercase letters, underscores, or hyphens.")
    } else if !(3..=25).contains(&p.len()) {
        Some("Profile URLs must be between 3 and 25 characters.")
    } else if RESERVED.contains(&p) {
        Some("This permalink is reserved. Enter another one.")
    } else {
        None
    }
}

#[rustfmt::skip]
const RESERVED: &[&str] = &[
    "101",
    "accessibility-statement",
    "accounts",
    "activate",
    "activity",
    "admin",
    "android",
    "announcements",
    "api",
    "apple-app-site-association",
    "apps",
    "artists",
    "artworks",
    "assets",
    "blog",
    "callbacks",
    "charts",
    "checkout",
    "comments",
    "commerce-dashboard",
    "community-guidelines",
    "connect",
    "creativecommons",
    "creator",
    "creators",
    "customize",
    "dashboard",
    "download",
    "dropbox",
    "email-preferences",
    "emails",
    "errors",
    "events",
    "explore",
    "facebook",
    "faqs",
    "favorites",
    "feed",
    "feedbacks",
    "feeds",
    "for",
    "forums",
    "genres",
    "getstarted",
    "gifts",
    "go",
    "go-terms-of-use",
    "google_plus",
    "groups",
    "guestlist",
    "help",
    "hot",
    "imprint",
    "invite",
    "ipad",
    "iphone",
    "ipod",
    "jobs",
    "latest",
    "law-enforcement-guidelines",
    "login",
    "logout",
    "mac",
    "manage",
    "me",
    "messages",
    "mobile",
    "moderation-and-enforcement-policies",
    "music",
    "newsletters",
    "notifications",
    "oauth",
    "oauth2",
    "oembed",
    "orders",
    "pages",
    "partners",
    "people",
    "player",
    "playlists",
    "popular",
    "posts",
    "press",
    "press_release",
    "pro",
    "recommended",
    "referidos",
    "referidos-gracias",
    "revshare",
    "search",
    "session",
    "sets",
    "settings",
    "sign-in",
    "sign-up",
    "signin",
    "signup",
    "sitemap",
    "sound",
    "sounds",
    "stations",
    "stats",
    "stories",
    "stream",
    "student",
    "subscription",
    "support",
    "tags",
    "terms-of-use",
    "terms-of-use-pro",
    "tour",
    "track-manager",
    "tracks",
    "transparency-reports",
    "turn_off_notifications",
    "upload",
    "users",
    "videos",
    "waveform",
    "welcome",
    "widgets",
    "you",
];

/// A web or email address as the site would file it: `https://` where nothing is said.
pub fn normal_link(text: &str) -> Option<String> {
    let t = text.trim();
    if is_email(t) {
        return Some(t.into());
    }
    let full = match t.split_once("://") {
        Some(("http" | "https", _)) => t.to_string(),
        Some(_) => return None,
        None => format!("https://{t}"),
    };
    // No name or password in an address.
    if full.split(['/', '?', '#']).nth(2).is_none_or(|host| host.contains('@')) {
        return None;
    }
    let url = url::Url::parse(&full).ok()?;
    let host = url.host_str()?;
    (host.contains('.') && !host.starts_with('.') && !host.ends_with('.') && !t.contains(char::is_whitespace))
        .then_some(full)
}

fn is_email(t: &str) -> bool {
    let Some((name, host)) = t.split_once('@') else { return false };
    !name.is_empty()
        && !t.contains(|c: char| c.is_whitespace() || c == '/' || c == ':')
        && !host.contains('@')
        && host.split('.').count() > 1
        && host.split('.').all(|p| !p.is_empty())
}

/// The network an address is filed under (its icon): the site's table, the ones in use.
pub fn network_of(url: &str) -> &'static str {
    if is_email(url) {
        return "email";
    }
    let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_lowercase)).unwrap_or_default();
    let on = |d: &str| host == d || host.ends_with(&format!(".{d}"));
    let known = [
        ("bandcamp", "bandcamp.com"),
        ("bandsintown", "bandsintown.com"),
        ("beatport", "beatport.com"),
        ("discogs", "discogs.com"),
        ("facebook", "facebook.com"),
        ("instagram", "instagram.com"),
        ("itunes_podcast", "itunes.apple.com"),
        ("lastfm", "last.fm"),
        ("linktree", "linktr.ee"),
        ("mixcloud", "mixcloud.com"),
        ("pinterest", "pinterest.com"),
        ("residentadvisor", "residentadvisor.net"),
        ("reverbnation", "reverbnation.com"),
        ("snapchat", "snapchat.com"),
        ("songkick", "songkick.com"),
        ("soundcloud", "soundcloud.com"),
        ("spotify", "spotify.com"),
        ("tumblr", "tumblr.com"),
        ("twitter", "twitter.com"),
        ("vimeo", "vimeo.com"),
        ("vkontakte", "vk.com"),
        ("youtube", "youtube.com"),
        ("youtube", "youtu.be"),
    ];
    known.iter().find(|(_, d)| on(d)).map_or("personal", |(n, _)| *n)
}

/// SoundCloud said yes and shows nothing of it: it may be dropped, or appear much later.
pub const NOT_SHOWN: &str = "SoundCloud accepted the changes but doesn't show them yet. They may still appear later.";

/// How often a save is looked for before it counts as dropped.
const CHECKS: usize = 6;

/// An edit put onto the profile as it is now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merge {
    pub before: Profile,
    pub after: Profile,
    /// What was changed here and, differently, somewhere else: saving undoes the latter.
    pub conflicts: Vec<&'static str>,
}

/// SoundCloud may show a profile as it was long ago: only a later one is gone by.
fn merged(before: &Profile, after: &Profile, now: Profile) -> Merge {
    let newer = now.modified > before.modified;
    let mut base = before.clone();
    let mut to = after.clone();
    let mut conflicts = Vec::new();
    if newer {
        type Get = fn(&mut Profile) -> &mut String;
        let fields: [(&str, Get); 7] = [
            ("display name", |p| &mut p.username),
            ("profile URL", |p| &mut p.permalink),
            ("first name", |p| &mut p.first_name),
            ("last name", |p| &mut p.last_name),
            ("city", |p| &mut p.city),
            ("country", |p| &mut p.country_code),
            ("bio", |p| &mut p.description),
        ];
        let mut now = now.clone();
        for (name, get) in fields {
            let theirs = get(&mut now).clone();
            let (was, mine) = (get(&mut base).clone(), get(&mut to).clone());
            if mine.trim() == was.trim() {
                *get(&mut to) = theirs.clone();
            } else if theirs != was && theirs.trim() != mine.trim() {
                conflicts.push(name);
            }
            *get(&mut base) = theirs;
        }
        base.modified = now.modified.clone();
        to.modified = now.modified;
    }
    // Links are a write of their own, and say nothing of when: another list is another list.
    let pairs = |p: &Profile| p.links.iter().map(|l| (l.url.clone(), l.title.trim().to_string())).collect::<Vec<_>>();
    if pairs(after) == pairs(before) {
        base.links = now.links.clone();
        to.links = now.links;
    } else {
        if pairs(&now) != pairs(before) && pairs(&now) != pairs(after) {
            conflicts.push("links");
        }
        base.links = now.links;
    }
    Merge { before: base, after: to, conflicts }
}

pub struct ProfileEditor {
    client: Arc<ApiClient>,
    uploader: Uploader,
    check_every: Duration,
}

impl ProfileEditor {
    pub fn new(client: Arc<ApiClient>) -> Self {
        Self { client, uploader: Uploader::new(), check_every: Duration::from_secs(2) }
    }

    fn signed_in(&self) -> Result<()> {
        if self.client.is_signed_in() {
            Ok(())
        } else {
            Err(Error::NotAuthenticated)
        }
    }

    /// The account's profile as it is now (never a cached one: it is written back whole).
    pub fn load(&self) -> Result<Profile> {
        self.signed_in()?;
        let me = self.client.get("me", &[])?;
        let id = crate::api::int_coerced(&me["id"]).ok_or_else(|| Error::Decoding("me".into()))?;
        let links = self.client.get(&format!("users/{}/web-profiles", urn::user(id)), &[])?;
        let links = links_from(&links).ok_or_else(|| Error::Decoding("web profiles".into()))?;
        Profile::from_json(&me, links).ok_or_else(|| Error::Decoding("me".into()))
    }

    /// Nobody else has this address.
    pub fn permalink_free(&self, permalink: &str) -> Result<bool> {
        let url = format!("https://soundcloud.com/{permalink}");
        match self.client.get("resolve", &[("url", &url)]) {
            Ok(_) => Ok(false),
            Err(Error::Http { status: 404, .. }) => Ok(true),
            Err(e) => Err(e),
        }
    }

    /// What would be saved now, and what that would undo: the profile is read again, since
    /// a save writes every field and it may have been changed elsewhere meanwhile.
    pub fn merge(&self, before: &Profile, after: &Profile) -> Result<Merge> {
        let now = self.load()?;
        if now.id != before.id {
            return Err(Error::Message("Another account is signed in now.".into()));
        }
        Ok(merged(before, after, now))
    }

    /// Saves what differs between `before` (as loaded) and `after`. The links are a write of
    /// their own, first, as on the site.
    pub fn save(&self, before: &Profile, after: &Profile) -> Result<()> {
        self.signed_in()?;
        if let Some((_, why)) = after.new_problems(before).into_iter().next() {
            return Err(Error::Message(why));
        }
        if after.permalink.trim() != before.permalink && !self.permalink_free(after.permalink.trim())? {
            return Err(Error::Message("This profile URL is already in use. Try a different one.".into()));
        }
        let links = self.links_json(before, after);
        if links != self.links_json(before, before) {
            let path = format!("users/{}/web-profiles", urn::user(before.id));
            self.client.request(Method::Post, &path, &[], Some(&links))?;
        }
        if after.attributes() != before.attributes() {
            self.client.put("me", Some(&after.attributes()))?;
            return self.took(before);
        }
        Ok(())
    }

    /// Waits until the profile isn't `before` any more: the answer to a save says nothing
    /// (200 and `{}` also when it was dropped), and it shows a few seconds later.
    fn took(&self, before: &Profile) -> Result<()> {
        for _ in 0..CHECKS {
            std::thread::sleep(self.check_every);
            // Not being able to look doesn't mean it wasn't saved.
            let Ok(me) = self.client.get("me", &[]) else { continue };
            if Profile::from_json(&me, Vec::new()).is_some_and(|p| p.attributes() != before.attributes()) {
                return Ok(());
            }
        }
        Err(Error::Message(NOT_SHOWN.into()))
    }

    fn links_json(&self, before: &Profile, p: &Profile) -> Value {
        p.links
            .iter()
            .filter_map(|l| {
                let url = match before.links.iter().find(|b| b.url == l.url) {
                    // Untouched ones go back as they came.
                    Some(b) => b.url.clone(),
                    None => normal_link(&l.url)?,
                };
                let known = before.links.iter().find(|b| b.url == url).map(|b| b.network.clone());
                let network = known.filter(|n| !n.is_empty()).unwrap_or_else(|| network_of(&url).into());
                Some(json!({"url": url, "title": l.title.trim(), "network": network}))
            })
            .collect()
    }

    /// A new profile picture (a JPEG or PNG file's bytes); its address.
    pub fn set_avatar(&self, image: &[u8]) -> Result<Option<String>> {
        self.signed_in()?;
        let data = base64::engine::general_purpose::STANDARD.encode(image);
        let j = self.client.put("me/profile/avatar", Some(&json!({"image_data": data})))?;
        Ok(j["avatar_url"].as_str().map(str::to_string))
    }

    pub fn remove_avatar(&self) -> Result<()> {
        self.signed_in()?;
        self.client.delete("me/profile/avatar")
    }

    /// A new header image (JPEG, `BANNER_SIZE`): the file goes to the store SoundCloud names
    /// for it, then the profile is told where it is.
    pub fn set_banner(&self, jpeg: &[u8]) -> Result<()> {
        self.signed_in()?;
        if jpeg.len() > BANNER_BYTES {
            return Err(Error::Message("The header image is over 2 MB.".into()));
        }
        let permit = self.client.get("presign/visuals", &[("contentType", "image/jpeg")])?;
        let bad = || Error::Decoding("the upload permit".into());
        let (url, fields) = (permit["url"].as_str().ok_or_else(bad)?, permit["fields"].as_object().ok_or_else(bad)?);
        let key = fields.get("key").and_then(Value::as_str).ok_or_else(bad)?;
        let mut parts: Vec<Part> = Vec::new();
        for (k, v) in fields {
            parts.push(Part::text(k, v.as_str().ok_or_else(bad)?));
        }
        // Last: the store ignores what comes after the file.
        parts.push(Part {
            name: "file".into(),
            file: Some(("header.jpg".into(), "image/jpeg")),
            body: Body::Bytes(jpeg),
        });
        // Another host: it gets the permit's fields and never the session.
        self.uploader.send("POST", url, &[], parts, &mut |_, _| true)?;
        self.client.request(Method::Post, "visuals", &[], Some(&json!({"image_url": format!("{url}{key}")})))?;
        Ok(())
    }

    pub fn remove_banner(&self) -> Result<()> {
        self.signed_in()?;
        self.client.delete("visuals")
    }
}

#[cfg(test)]
#[path = "profile_edit_tests.rs"]
mod tests;
