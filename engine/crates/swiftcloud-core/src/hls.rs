//! HLS media playlists and CDN fetches (the transport half of CoreKit
//! `Audio/HLSRemux.swift`). Media requests carry no auth: the URLs are signed.

use std::io::Read;
use std::time::Duration;

use crate::error::{Error, Result};

#[derive(Clone, Debug)]
pub struct SegmentRef {
    pub url: String,
    /// `#EXTINF` duration, seconds (approximate: exact times come from the media).
    pub duration: f64,
    /// Byte range inside `url` (progressive streams split into virtual segments).
    pub range: Option<(u64, u64)>,
}

#[derive(Clone, Debug)]
pub struct MediaPlaylist {
    /// `#EXT-X-MAP` init section: present for fMP4 streams, absent for packed audio (MP3).
    pub init_url: Option<String>,
    pub segments: Vec<SegmentRef>,
}

impl MediaPlaylist {
    pub fn total_duration(&self) -> f64 {
        self.segments.iter().map(|s| s.duration).sum()
    }

    /// Estimated start time of each segment (sum of `#EXTINF`s before it).
    pub fn estimated_starts(&self) -> Vec<f64> {
        let mut t = 0.0;
        self.segments
            .iter()
            .map(|s| {
                let start = t;
                t += s.duration;
                start
            })
            .collect()
    }
}

/// Reads a media playlist; a master playlist is followed to its first variant.
pub fn media_playlist(agent: &ureq::Agent, url: &str) -> Result<MediaPlaylist> {
    let text = playlist_text(agent, url)?;
    parse_playlist_text(agent, url, &text)
}

/// The (followed) media playlist text, for callers that need it as well as the
/// parsed form.
pub fn playlist_text(agent: &ureq::Agent, url: &str) -> Result<String> {
    let mut base = url::Url::parse(url).map_err(|_| Error::Malformed("playlist url".into()))?;
    let mut text = String::from_utf8_lossy(&fetch(agent, base.as_str(), None)?).into_owned();
    if text.contains("#EXT-X-STREAM-INF") {
        let line = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .ok_or_else(|| Error::Malformed("master playlist without variants".into()))?;
        base = base.join(line).map_err(|_| Error::Malformed("variant url".into()))?;
        text = String::from_utf8_lossy(&fetch(agent, base.as_str(), None)?).into_owned();
    }
    Ok(text)
}

/// Parses text previously fetched with [`playlist_text`] (`base` is the fetched URL).
pub fn parse_playlist_text(_agent: &ureq::Agent, url: &str, text: &str) -> Result<MediaPlaylist> {
    let base = url::Url::parse(url).map_err(|_| Error::Malformed("playlist url".into()))?;
    parse_media_playlist(text, &base)
}

pub fn parse_media_playlist(text: &str, base: &url::Url) -> Result<MediaPlaylist> {
    parse_media_playlist_opts(text, base, false)
}

/// Like [`parse_media_playlist`], but `allow_keys` keeps `#EXT-X-KEY` lines
/// (the packaged premium streams carry them; their segments are fetched and
/// framed by the clearaudio module, which knows the phase).
pub fn parse_media_playlist_opts(text: &str, base: &url::Url, allow_keys: bool) -> Result<MediaPlaylist> {
    if text.contains("#EXT-X-KEY") && !text.contains("METHOD=NONE") && !allow_keys {
        return Err(Error::Unsupported("encrypted".into()));
    }
    if text.contains("#EXT-X-BYTERANGE") {
        return Err(Error::Unsupported("byte-range segments".into()));
    }
    let join = |s: &str| base.join(s).map(String::from).map_err(|_| Error::Malformed("segment url".into()));
    let mut init_url = None;
    let mut segments = Vec::new();
    let mut pending: Option<f64> = None;
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let uri = rest.split('"').nth(1).ok_or_else(|| Error::Malformed("EXT-X-MAP".into()))?;
            init_url = Some(join(uri)?);
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            pending = rest.split(',').next().and_then(|d| d.trim().parse().ok());
        } else if !line.is_empty() && !line.starts_with('#') {
            let duration = pending.take().ok_or_else(|| Error::Malformed("segment without duration".into()))?;
            segments.push(SegmentRef { url: join(line)?, duration, range: None });
        }
    }
    if segments.is_empty() {
        return Err(Error::Malformed("empty playlist".into()));
    }
    Ok(MediaPlaylist { init_url, segments })
}

/// A progressive file as a "playlist" of byte-range chunks, so the HLS machinery
/// (prefetch, re-signing, segment seek) applies. Chunk times assume a constant
/// bitrate (SoundCloud's progressive streams are CBR MP3).
pub fn progressive_playlist(agent: &ureq::Agent, url: &str, duration: f64) -> Result<MediaPlaylist> {
    const CHUNK: u64 = 512 * 1024;
    let total = content_length(agent, url)?;
    let mut segments = Vec::new();
    let mut offset = 0;
    while offset < total {
        let end = (offset + CHUNK).min(total);
        segments.push(SegmentRef {
            url: url.to_string(),
            duration: duration * (end - offset) as f64 / total as f64,
            range: Some((offset, end)),
        });
        offset = end;
    }
    if segments.is_empty() {
        return Err(Error::Malformed("empty file".into()));
    }
    Ok(MediaPlaylist { init_url: None, segments })
}

fn content_length(agent: &ureq::Agent, url: &str) -> Result<u64> {
    let resp = request(agent, url, Some((0, 1)))?;
    let total = resp
        .header("Content-Range")
        .and_then(|r| r.rsplit('/').next())
        .and_then(|t| t.parse().ok())
        .or_else(|| resp.header("Content-Length").and_then(|l| l.parse().ok()));
    total.ok_or_else(|| Error::Malformed("no content length".into()))
}

/// GET with up to 3 attempts. 401/403/410 → `Error::Expired` (re-resolve the stream);
/// other 4xx fail at once. A server that ignores `range` is sliced locally.
pub fn fetch(agent: &ureq::Agent, url: &str, range: Option<(u64, u64)>) -> Result<Vec<u8>> {
    let mut last = Error::MediaHttp(0);
    for attempt in 0..3u32 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(400 << attempt));
        }
        match request(agent, url, range) {
            Ok(resp) => {
                let partial = resp.status() == 206;
                let mut data = Vec::with_capacity(
                    resp.header("Content-Length").and_then(|l| l.parse().ok()).unwrap_or(256 * 1024),
                );
                match resp.into_reader().take(256 << 20).read_to_end(&mut data) {
                    Ok(_) => {}
                    Err(e) => {
                        last = Error::Transport(e.to_string());
                        continue;
                    }
                }
                if let (Some((start, end)), false) = (range, partial) {
                    let (s, e) = ((start as usize).min(data.len()), (end as usize).min(data.len()));
                    data = data[s..e].to_vec();
                }
                return Ok(data);
            }
            Err(e @ (Error::Expired | Error::MediaHttp(400..=499))) => return Err(e),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn request(agent: &ureq::Agent, url: &str, range: Option<(u64, u64)>) -> Result<ureq::Response> {
    let mut req = agent.get(url).timeout(Duration::from_secs(30));
    if let Some((start, end)) = range {
        req = req.set("Range", &format!("bytes={}-{}", start, end - 1));
    }
    match req.call() {
        Ok(r) => Ok(r),
        Err(ureq::Error::Status(401 | 403 | 410, _)) => Err(Error::Expired),
        Err(ureq::Error::Status(code, _)) => Err(Error::MediaHttp(code)),
        Err(ureq::Error::Transport(t)) => Err(Error::Transport(t.kind().to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fmp4_playlist() {
        let text = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:10\n#EXT-X-MAP:URI=\"init.mp4?sig=1\"\n\
                    #EXTINF:9.98,\nseg/0.m4s?sig=1\n#EXTINF:10.005,\nseg/1.m4s?sig=1\n#EXT-X-ENDLIST\n";
        let base = url::Url::parse("https://cdn.example/a/b/playlist.m3u8?sig=1").unwrap();
        let p = parse_media_playlist(text, &base).unwrap();
        assert_eq!(p.init_url.as_deref(), Some("https://cdn.example/a/b/init.mp4?sig=1"));
        assert_eq!(p.segments.len(), 2);
        assert_eq!(p.segments[1].url, "https://cdn.example/a/b/seg/1.m4s?sig=1");
        assert!((p.total_duration() - 19.985).abs() < 1e-9);
        assert_eq!(p.estimated_starts(), vec![0.0, 9.98]);
    }

    #[test]
    fn rejects_encrypted() {
        let base = url::Url::parse("https://cdn.example/p.m3u8").unwrap();
        let text = "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\"\n#EXTINF:10,\n0.m4s\n";
        assert!(matches!(parse_media_playlist(text, &base), Err(Error::Unsupported(_))));
    }
}
