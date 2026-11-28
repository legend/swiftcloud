//! Small pure helpers from CoreKit's models (`Models/Models.swift`, `Networking/DTO.swift`)
//! that take plain fields, shared by the api-v2 decoders (`dto`, `model`) and the cache's
//! row types (`cache::rows`) so both read a field the same way.

use serde_json::Value;

use crate::hash::stable_hash64;

/// `JSONValue.intCoerced`: an integer, a float (truncated) or a numeric string (ids and
/// counts sometimes arrive as strings).
pub fn int_coerced(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// `TrackDTO.parseTagList`: space separated, "quoted multi word" tags.
pub fn parse_tag_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in s.chars() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch == ' ' && !quoted {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// `Track.formattedDuration()`: whole seconds as m:ss (minutes are not wrapped into hours).
pub fn format_duration(duration_ms: i64) -> String {
    let s = duration_ms / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

/// SoundCloud artwork sizes (the size token in sndcdn.com image URLs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtworkSize {
    Small,
    Medium,
    Large,
    Original,
}

impl ArtworkSize {
    pub fn token(self) -> &'static str {
        match self {
            ArtworkSize::Small => "t120x120",
            ArtworkSize::Medium => "t300x300",
            ArtworkSize::Large => "t500x500",
            ArtworkSize::Original => "original",
        }
    }
}

/// `URL.soundcloudArtwork(_:)`: SoundCloud serves `…-large.jpg` (100×100) by default; swap
/// the size token for a sharper variant. Non-sndcdn and file URLs pass through unchanged.
pub fn soundcloud_artwork(url: &str, size: ArtworkSize) -> String {
    let Some(host) = url_host(url) else { return url.to_string() };
    if url.starts_with("file:") || !host.ends_with("sndcdn.com") {
        return url.to_string();
    }
    for token in ["-large.", "-t500x500.", "-t300x300.", "-t120x120.", "-crop.", "-badge.", "-t67x67.", "-original."] {
        if let Some(at) = url.find(token) {
            let ext = if size == ArtworkSize::Original { ".".to_string() } else { format!("-{}.", size.token()) };
            return format!("{}{ext}{}", &url[..at], &url[at + token.len()..]);
        }
    }
    url.to_string()
}

/// The host of an absolute URL, as written.
fn url_host(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme.is_empty() {
        return None;
    }
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match host_port.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host_port.split(':').next().unwrap_or(""),
    };
    (!host.is_empty()).then_some(host)
}

/// `User.handle`: the last path component of the profile permalink
/// (https://soundcloud.com/bbb → "bbb"), else the username.
pub fn user_handle(permalink_url: Option<&str>, username: &str) -> String {
    let slug = permalink_url.and_then(|u| {
        let after_scheme = u.split_once("://").map_or(u, |(_, r)| r);
        let path_start = after_scheme.find('/')?;
        let path = &after_scheme[path_start..];
        let path = &path[..path.find(['?', '#']).unwrap_or(path.len())];
        path.split('/').rfind(|c| !c.is_empty()).map(percent_decode)
    });
    match slug {
        Some(s) if !s.is_empty() => s,
        _ => username.to_string(),
    }
}

/// `%XX` decoding of a path component (Foundation decodes `pathComponents`); left as is
/// if the result isn't UTF-8.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// `User.location`: "City, Country" from whichever is set and non-empty.
pub fn user_location(city: Option<&str>, country: Option<&str>) -> Option<String> {
    let parts: Vec<&str> = [city, country].into_iter().flatten().filter(|s| !s.is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// Station / mix playlists (`soundcloud:system-playlists:…`): not editable, never parted.
pub fn is_system_playlist(urn: &str) -> bool {
    urn.starts_with("soundcloud:system-playlists:")
}

/// The numeric id CoreKit gives a system playlist: the FNV-1a hash of its urn, as Int64.
pub fn system_playlist_id(urn: &str) -> i64 {
    stable_hash64(urn) as i64
}

/// `Playlist.isFullyHydrated`: every track id known and every track loaded. Liked
/// playlists arrive with no track list at all (0 ids but a count): not hydrated.
pub fn is_fully_hydrated(track_ids_len: usize, tracks_len: usize, track_count: i64) -> bool {
    track_ids_len as i64 >= track_count && tracks_len >= track_ids_len
}

/// `Transcoding.isEnhancedDelivery`: the premium packaging the `clearaudio`
/// module standardizes.
pub fn is_enhanced_delivery(encryption: Option<&str>) -> bool {
    encryption == Some("ctr-encrypted-hls")
}

/// A top-level comment with its replies (`CommentThread`).
#[derive(Clone, Debug, PartialEq)]
pub struct Thread<C> {
    pub root: C,
    pub replies: Vec<C>,
}

/// `CommentThread.group`: SoundCloud threads by timestamp. A reply is a later comment at
/// the same position (posted as "@handle …"), and `threaded=1` returns each thread
/// contiguously, so consecutive comments with the root's timestamp join it. Comments
/// without a timestamp always start a thread.
pub fn group_comments<C>(comments: Vec<C>, timestamp_ms: impl Fn(&C) -> Option<i64>) -> Vec<Thread<C>> {
    let mut out: Vec<Thread<C>> = Vec::new();
    for c in comments {
        if let Some(last) = out.last_mut() {
            if let Some(ts) = timestamp_ms(&c) {
                if Some(ts) == timestamp_ms(&last.root) {
                    last.replies.push(c);
                    continue;
                }
            }
        }
        out.push(Thread { root: c, replies: Vec::new() });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(format_duration(265_404), "4:25");
        assert_eq!(format_duration(3_725_000), "62:05"); // no hours, unlike the UI's time()
        assert_eq!(format_duration(999), "0:00");
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(-61_000), "-1:-1"); // %d:%02d of Swift's truncating division
    }

    #[test]
    fn artwork_sizes() {
        let u = "https://i1.sndcdn.com/artworks-000123-abc-large.jpg";
        assert_eq!(soundcloud_artwork(u, ArtworkSize::Large), "https://i1.sndcdn.com/artworks-000123-abc-t500x500.jpg");
        assert_eq!(soundcloud_artwork(u, ArtworkSize::Small), "https://i1.sndcdn.com/artworks-000123-abc-t120x120.jpg");
        assert_eq!(soundcloud_artwork(u, ArtworkSize::Original), "https://i1.sndcdn.com/artworks-000123-abc.jpg");
        let t = "https://i1.sndcdn.com/avatars-000-t500x500.png";
        assert_eq!(soundcloud_artwork(t, ArtworkSize::Medium), "https://i1.sndcdn.com/avatars-000-t300x300.png");
        // Tokens are tried in order, each at its first occurrence.
        let both = "https://i1.sndcdn.com/a-crop.b-large.jpg";
        assert_eq!(soundcloud_artwork(both, ArtworkSize::Small), "https://i1.sndcdn.com/a-crop.b-t120x120.jpg");
        for same in [
            "https://example.com/x-large.jpg",
            "file:///Users/me/Music/x-large.jpg",
            "https://i1.sndcdn.com/artworks-000123.jpg",
            "not a url",
        ] {
            assert_eq!(soundcloud_artwork(same, ArtworkSize::Large), same);
        }
        assert_eq!(
            soundcloud_artwork("https://user@i1.sndcdn.com:443/x-large.jpg", ArtworkSize::Large),
            "https://user@i1.sndcdn.com:443/x-t500x500.jpg"
        );
    }

    #[test]
    fn handles_and_locations() {
        assert_eq!(user_handle(Some("https://soundcloud.com/bbb"), "Big Buck"), "bbb");
        assert_eq!(user_handle(Some("https://soundcloud.com/bbb/"), "Big Buck"), "bbb");
        assert_eq!(user_handle(Some("https://soundcloud.com/a/b?x=1"), "u"), "b");
        assert_eq!(user_handle(Some("https://soundcloud.com/caf%C3%A9"), "u"), "café");
        assert_eq!(user_handle(Some("https://soundcloud.com"), "Big Buck"), "Big Buck");
        assert_eq!(user_handle(Some("https://soundcloud.com/"), "Big Buck"), "Big Buck");
        assert_eq!(user_handle(None, "Big Buck"), "Big Buck");
        assert_eq!(user_location(Some("Berlin"), Some("Germany")).as_deref(), Some("Berlin, Germany"));
        assert_eq!(user_location(Some(""), Some("Germany")).as_deref(), Some("Germany"));
        assert_eq!(user_location(None, Some("")), None);
    }

    #[test]
    fn urns_and_flags() {
        assert!(is_system_playlist("soundcloud:system-playlists:weekly:123"));
        assert!(!is_system_playlist("soundcloud:playlists:1"));
        assert_eq!(system_playlist_id("a"), 0xaf63dc4c8601ec8c_u64 as i64);
        assert!(is_fully_hydrated(3, 3, 3));
        assert!(!is_fully_hydrated(0, 0, 12), "liked playlist without ids");
        assert!(!is_fully_hydrated(12, 5, 12), "stubs not loaded");
        assert!(is_enhanced_delivery(Some("ctr-encrypted-hls")));
        assert!(!is_enhanced_delivery(Some("cbc-encrypted-hls")) && !is_enhanced_delivery(None));
    }

    #[test]
    fn comment_threads() {
        let comments = vec![(1, Some(1000)), (2, Some(1000)), (3, Some(5000)), (4, None), (5, None), (6, Some(5000))];
        let threads = group_comments(comments, |c| c.1);
        let shape: Vec<(i32, Vec<i32>)> =
            threads.iter().map(|t| (t.root.0, t.replies.iter().map(|r| r.0).collect())).collect();
        assert_eq!(shape, [(1, vec![2]), (3, vec![]), (4, vec![]), (5, vec![]), (6, vec![])]);
    }
}
