//! One download, start to finish, on the calling (worker) thread: CoreKit
//! `Offline/OfflineFetch.swift` plus the parts of `OfflineManager.runDownload` that
//! pick and sign the stream.
//!
//! The file is the Mac app's: HLS is the init section followed by every segment
//! (`audio.m4a`, fragmented MP4; MP3 HLS → `audio.mp3` with each segment's ID3
//! timestamp tag kept), progressive streams are copied as they are. Optionally the
//! fragmented file is rewritten progressive at the end (`Container::Progressive`,
//! `remux`), the layout of the Mac's stream cache.
//!
//! Differences from Swift, all about not losing work:
//! - bytes go to `audio.<ext>.part` and are renamed into place only once complete and
//!   parsed back (`local::LocalPackets`), so a folder never holds a half file under
//!   the real name, and an existing file is never removed before its replacement is
//!   whole;
//! - progress is checkpointed in `audio.<ext>.part.json` after every segment (or
//!   512 KB chunk of a progressive file), so a pause, a retry or an app restart
//!   continues where it stopped instead of from zero;
//! - an expired signed link (403) is re-signed and the download continues (Swift
//!   fails the attempt and the manager starts over).

use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::hls;
use crate::local::{LocalLayout, LocalPackets};
use crate::model::{ProtocolKind, Track, Transcoding};
use crate::remux;
use crate::stream::StreamResolver;

/// How a finished HLS AAC download is laid out on disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Container {
    /// Init section + segments as delivered (fragmented MP4): byte for byte what the
    /// Mac app's downloads are.
    #[default]
    Fragmented,
    /// One `moov` + `mdat` (`remux`): what the Mac app's stream cache holds; any MP4
    /// reader plays it without scanning fragments.
    Progressive,
}

/// The download's stream, in the Mac app's order (`OfflineManager.pickForDownload`):
/// AAC HLS HQ, AAC HLS, progressive MP3, MP3 HLS, any progressive. Plain streams
/// only: encrypted (DRM) ones are never downloaded here.
pub fn pick_for_download(all: &[Transcoding]) -> Option<&Transcoding> {
    let plain: Vec<&Transcoding> = all.iter().filter(|t| t.is_plain()).collect();
    let hls_mp4 = |t: &&&Transcoding| t.kind == ProtocolKind::Hls && t.mime_type.starts_with("audio/mp4");
    plain
        .iter()
        .find(|t| hls_mp4(t) && t.quality.as_deref() == Some("hq"))
        .or_else(|| plain.iter().find(hls_mp4))
        .or_else(|| plain.iter().find(|t| t.kind == ProtocolKind::Progressive && t.mime_type.starts_with("audio/mpeg")))
        .or_else(|| plain.iter().find(|t| t.kind == ProtocolKind::Hls && t.mime_type.starts_with("audio/mpeg")))
        .or_else(|| plain.iter().find(|t| t.kind == ProtocolKind::Progressive))
        .copied()
}

/// Why a track has nothing to download, in words for the UI.
pub fn not_downloadable(track: &Track) -> Error {
    if track.transcodings.is_empty() {
        Error::NotPlayable("Not available".into())
    } else if track.transcodings.iter().any(|t| !t.is_plain()) {
        Error::NotPlayable(DRM_MESSAGE.into())
    } else {
        Error::NotPlayable("no stream format to download".into())
    }
}

/// Encrypted (premium/DRM) delivery: out of scope for this engine. The Mac app gets
/// these in-process via the `clearaudio` module (grant + per-sample CENC).
pub const DRM_MESSAGE: &str = "Premium track: the signing profile (clearaudio/profile.bin) is missing";

/// File extension for a transcoding (Swift: mpeg → mp3, ogg → ogg, else m4a).
pub fn extension(t: &Transcoding) -> &'static str {
    if t.mime_type.starts_with("audio/mpeg") {
        "mp3"
    } else if t.mime_type.contains("ogg") {
        "ogg"
    } else {
        "m4a"
    }
}

/// Reports at most every `interval` (and always the final value).
pub(crate) struct Throttle {
    last: Option<Instant>,
    interval: Duration,
}

impl Throttle {
    pub fn new(interval: Duration) -> Self {
        Self { last: None, interval }
    }

    pub fn due(&mut self, last: bool) -> bool {
        let now = Instant::now();
        if last || self.last.is_none_or(|t| now.duration_since(t) >= self.interval) {
            self.last = Some(now);
            true
        } else {
            false
        }
    }
}

/// Checkpoint next to the partial file.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Checkpoint {
    /// The (unsigned) transcoding link: a different stream can't continue the file.
    transcoding: String,
    parts: usize,
    done: usize,
    bytes: u64,
}

pub(crate) struct Job<'a> {
    pub resolver: &'a StreamResolver,
    pub track: &'a Track,
    pub transcoding: &'a Transcoding,
    /// Set for premium-delivery tracks: the payload is standardized in-process
    /// (grant + decrypt) instead of signed. Re-signing is a no-op.
    pub relay_url: Option<String>,
    pub dir: &'a Path,
    pub container: Container,
    pub cancel: &'a AtomicBool,
    pub progress_interval: Duration,
}

#[derive(Debug)]
pub(crate) struct Outcome {
    pub file: PathBuf,
    pub bytes: u64,
    /// Bytes already on disk from an earlier attempt (0: started fresh).
    pub resumed_from: u64,
    pub resigned: u32,
}

#[derive(Clone)]
struct Part {
    url: String,
    range: Option<(u64, u64)>,
}

pub(crate) fn partial_paths(dir: &Path, ext: &str) -> (PathBuf, PathBuf) {
    (dir.join(format!("audio.{ext}.part")), dir.join(format!("audio.{ext}.part.json")))
}

/// Removes an unfinished download's files (never the finished audio).
pub(crate) fn discard_partial(dir: &Path) {
    for ext in ["m4a", "mp3", "ogg"] {
        let (part, checkpoint) = partial_paths(dir, ext);
        let _ = std::fs::remove_file(part);
        let _ = std::fs::remove_file(checkpoint);
    }
    // An empty folder is all that's left of a download that never finished.
    let _ = std::fs::remove_dir(dir);
}

fn io(e: std::io::Error) -> Error {
    Error::Audio(format!("downloads folder: {e}"))
}

fn parts_for(agent: &ureq::Agent, kind: ProtocolKind, url: &str, duration: f64) -> Result<Vec<Part>> {
    let playlist = match kind {
        ProtocolKind::Hls => hls::media_playlist(agent, url)?,
        ProtocolKind::Progressive => hls::progressive_playlist(agent, url, duration.max(1.0))?,
    };
    let init = playlist.init_url.map(|url| Part { url, range: None });
    Ok(init.into_iter().chain(playlist.segments.into_iter().map(|s| Part { url: s.url, range: s.range })).collect())
}

/// Downloads `job.track` into `job.dir`, calling `progress(fraction, bytes)` (already
/// throttled). Returns `Error::Cancelled` as soon as `job.cancel` is set (between
/// segments), keeping the partial file for a later resume.
pub(crate) fn download(job: &Job, progress: &mut dyn FnMut(f64, u64)) -> Result<Outcome> {
    let t = job.transcoding;
    // Premium-delivery tracks: standardize in-process (grant + decrypt → plain
    // MP4), then the normal read-back/rename dance below applies unchanged.
    if let Some(relay) = &job.relay_url {
        let _ = relay; // (the URL form is unused; the resolver's profile drives it)
        let profile = job.resolver.effective_relay_profile();
        let audio = crate::clearaudio::standardize(
            job.resolver.client(),
            job.track,
            &crate::clearaudio::Profile((*profile).clone()),
        )?;
        std::fs::create_dir_all(job.dir).map_err(io)?;
        let ext = extension(t);
        let (part_path, checkpoint_path) = partial_paths(job.dir, ext);
        let mut file = File::create(&part_path).map_err(io)?;
        file.write_all(&audio.bytes).map_err(io)?;
        file.sync_all().map_err(io)?;
        drop(file);
        let packets = LocalPackets::open(&part_path)
            .map_err(|e| Error::Malformed(format!("downloaded file doesn't read back: {e}")))?;
        let layout = Some(packets.layout);
        let file_path = job.dir.join(format!("audio.{ext}"));
        if job.container == Container::Progressive && layout == Some(LocalLayout::FragmentedMp4) {
            remux::defragment_file(&part_path, &file_path)?;
            let _ = std::fs::remove_file(&part_path);
        } else {
            std::fs::rename(&part_path, &file_path).map_err(io)?;
        }
        let _ = std::fs::remove_file(&checkpoint_path);
        let bytes = std::fs::metadata(&file_path).map_err(io)?.len();
        return Ok(Outcome { file: file_path, bytes, resumed_from: 0, resigned: 0 });
    }
    let ext = extension(t);
    let (part_path, checkpoint_path) = partial_paths(job.dir, ext);
    let agent = job.resolver.client().agent().clone();
    let duration = job.track.stream_duration_ms as f64 / 1000.0;
    let mut resigned = 0;
    // Premium-delivery tracks arrive as one plain file from the in-process
    // standardize; the URL is stable (no signing, no expiry), so re-sign is a no-op.
    let (signed, relay) = match &job.relay_url {
        Some(url) => (url.clone(), true),
        None => (job.resolver.sign(job.track, t.clone())?.url, false),
    };
    let mut parts = parts_for(&agent, if relay { ProtocolKind::Progressive } else { t.kind }, &signed, duration)?;
    if job.cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    std::fs::create_dir_all(job.dir).map_err(io)?;

    // Continue an earlier attempt when its checkpoint matches this stream.
    let previous: Option<Checkpoint> =
        std::fs::read(&checkpoint_path).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let on_disk = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    let (mut done, mut bytes) = match previous {
        Some(c) if c.transcoding == t.url && c.parts == parts.len() && c.done <= c.parts && on_disk >= c.bytes => {
            (c.done, c.bytes)
        }
        _ => (0, 0),
    };
    let resumed_from = bytes;
    let mut file: File = OpenOptions::new().create(true).write(true).truncate(false).open(&part_path).map_err(io)?;
    file.set_len(bytes).map_err(io)?;
    file.seek(SeekFrom::Start(bytes)).map_err(io)?;

    let mut throttle = Throttle::new(job.progress_interval);
    let total = parts.len();
    while done < total {
        if job.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let data = match hls::fetch(&agent, &parts[done].url, parts[done].range) {
            Err(Error::Expired) if !relay => {
                // Signed links last about the track's length + 2 min: renew and go on.
                let url = job.resolver.sign(job.track, t.clone())?.url;
                resigned += 1;
                let fresh = parts_for(&agent, t.kind, &url, duration)?;
                if fresh.len() != parts.len() {
                    return Err(Error::Malformed("re-signed playlist changed".into()));
                }
                parts = fresh;
                hls::fetch(&agent, &parts[done].url, parts[done].range)?
            }
            other => other?,
        };
        if let Some((start, end)) = parts[done].range {
            if data.len() as u64 != end - start {
                return Err(Error::Transport(format!("short read ({} of {} bytes)", data.len(), end - start)));
            }
        }
        file.write_all(&data).map_err(io)?;
        bytes += data.len() as u64;
        done += 1;
        let checkpoint = Checkpoint { transcoding: t.url.clone(), parts: total, done, bytes };
        std::fs::write(&checkpoint_path, serde_json::to_vec(&checkpoint).unwrap_or_default()).map_err(io)?;
        if throttle.due(done == total) {
            progress(done as f64 / total as f64, bytes);
        }
    }
    file.sync_all().map_err(io)?;
    drop(file);
    if job.cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }

    // Parse it back before it gets the real name (Ogg is stored without a check:
    // this engine can't read it, the Mac app can).
    let layout = if ext == "ogg" {
        None
    } else {
        let packets = LocalPackets::open(&part_path)
            .map_err(|e| Error::Malformed(format!("downloaded file doesn't read back: {e}")))?;
        Some(packets.layout)
    };
    let file_path = job.dir.join(format!("audio.{ext}"));
    if job.container == Container::Progressive && layout == Some(LocalLayout::FragmentedMp4) {
        remux::defragment_file(&part_path, &file_path)?;
        let _ = std::fs::remove_file(&part_path);
    } else {
        std::fs::rename(&part_path, &file_path).map_err(io)?;
    }
    let _ = std::fs::remove_file(&checkpoint_path);
    let bytes = std::fs::metadata(&file_path).map_err(io)?.len();
    Ok(Outcome { file: file_path, bytes, resumed_from, resigned })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(proto: &str, mime: &str, quality: &str) -> Transcoding {
        Transcoding::from_json(&serde_json::json!({
            "url": format!("https://api-v2.soundcloud.com/media/x/{proto}/{mime}/{quality}"),
            "format": {"protocol": proto, "mime_type": mime},
            "quality": quality, "preset": "p",
        }))
        .unwrap()
    }

    #[test]
    fn download_order_is_the_mac_apps() {
        let opus = t("hls", "audio/ogg; codecs=\"opus\"", "sq");
        let mp3 = t("hls", "audio/mpeg", "sq");
        let aac_sq = t("hls", "audio/mp4; codecs=\"mp4a.40.2\"", "sq");
        let aac_hq = t("hls", "audio/mp4; codecs=\"mp4a.40.2\"", "hq");
        let prog = t("progressive", "audio/mpeg", "sq");
        let drm = t("ctr-encrypted-hls", "audio/mp4; codecs=\"mp4a.40.2\"", "hq");
        let all = [drm.clone(), opus.clone(), mp3.clone(), aac_sq.clone(), aac_hq.clone(), prog.clone()];
        assert_eq!(pick_for_download(&all), Some(&aac_hq));
        assert_eq!(pick_for_download(&[mp3.clone(), aac_sq.clone()]), Some(&aac_sq));
        // Unlike playback, progressive MP3 beats MP3 HLS (one file, no tags between).
        assert_eq!(pick_for_download(&[mp3.clone(), prog.clone()]), Some(&prog));
        assert_eq!(pick_for_download(&[opus.clone(), mp3.clone()]), Some(&mp3));
        assert_eq!(pick_for_download(std::slice::from_ref(&opus)), None);
        assert_eq!(pick_for_download(std::slice::from_ref(&drm)), None);
        assert_eq!((extension(&aac_hq), extension(&prog), extension(&opus)), ("m4a", "mp3", "ogg"));
        let track = Track {
            id: 1,
            title: "x".into(),
            artist: None,
            duration_ms: 1,
            stream_duration_ms: 1,
            policy: None,
            streamable: true,
            transcodings: vec![drm],
        };
        assert!(matches!(not_downloadable(&track), Error::NotPlayable(m) if m == DRM_MESSAGE));
    }

    #[test]
    fn throttle_reports_first_and_last() {
        let mut th = Throttle::new(Duration::from_secs(60));
        assert!(th.due(false));
        assert!(!th.due(false));
        assert!(th.due(true));
    }
}
