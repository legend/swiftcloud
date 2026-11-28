//! Offline stand-in for SoundCloud's media delivery, so `HlsSource` and `Player` can be
//! driven without the network (unit tests, `swiftcloud-cli fixture-*`; built with
//! `cfg(test)` or the `fixture` feature). Tracks are sines of a known frequency,
//! encoded by ffmpeg at test time into a cache under the temp dir, laid out the way
//! SoundCloud delivers them:
//!
//! - AAC: fMP4 HLS (`init.mp4` + one `moof`/`mdat` per segment). ffmpeg's HLS muxer
//!   writes a zero edit, so the init's `elst` is patched to the encoder's 1024-frame
//!   priming (SoundCloud's streams carry it). With a length that's a multiple of 1024
//!   the encoder adds no tail either, and the decoded stream is exactly the source
//!   length. No PNS, so decoding is deterministic (seeked == linear, bit for bit).
//! - MP3 HLS: packed audio, each segment led by an ID3 `transportStreamTimestamp` tag,
//!   with `#EXTINF`s exact to the frame (ffmpeg's segmenter rounds the last one).
//! - Progressive MP3: one CBR file, served with byte ranges.
//! - Either MP3 kind optionally ([`FixtureSpec::lame_tag`]) led by the Xing/Info frame
//!   with the LAME tag (encoder delay and padding) that libmp3lame writes, for gapless.
//!   HLS then splits one encode into segments, so only the first segment has it.
//!
//! Next to each encode, `source.f32` holds the PCM ffmpeg encoded from (interleaved
//! f32, [`FixtureServer::source_pcm`]): the reference for what decoding should give.
//!
//! A loopback HTTP server serves them under per-signature paths
//! (`/<sig>/<name>/playlist.m3u8`). [`FixtureServer::resolver`] is a real
//! `StreamResolver` whose signer hands out such URLs (the one seam: everything after
//! signing is the production path), and [`FixtureServer::expire`] revokes a track's
//! signatures so its next request answers 403, like an expired CloudFront policy.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::api::ApiClient;
use crate::error::{Error, Result};
use crate::model::{ProtocolKind, Track, Transcoding};
use crate::mp3::FrameSplitter;
use crate::source::{open_track, StreamInfo};
use crate::stream::{Signer, StreamResolver};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FixtureCodec {
    AacHls,
    Mp3Hls,
    Mp3Progressive,
}

/// One synthetic track: `amplitude * sin(2π f t)` on every channel.
#[derive(Clone, Debug)]
pub struct FixtureSpec {
    pub name: String,
    pub codec: FixtureCodec,
    pub sample_rate: u32,
    pub channels: u16,
    pub frequency: f64,
    /// Linear peak (0.5 = -6 dBFS).
    pub amplitude: f64,
    /// Source length in frames (AAC: a multiple of 1024 decodes to exactly this).
    pub frames: u64,
    /// Target segment length (HLS), seconds.
    pub segment_seconds: f64,
    /// MP3: lead with a Xing/Info frame carrying the LAME tag.
    pub lame_tag: bool,
    /// Seconds of digital silence encoded at the start (the upload artifact the
    /// player's skip-silence is for).
    pub lead_silence: f64,
}

impl FixtureSpec {
    fn new(name: &str, codec: FixtureCodec, sample_rate: u32, channels: u16, frequency: f64, frames: u64) -> Self {
        Self {
            name: name.into(),
            codec,
            sample_rate,
            channels,
            frequency,
            amplitude: 0.5,
            frames,
            segment_seconds: 1.0,
            lame_tag: false,
            lead_silence: 0.0,
        }
    }

    pub fn aac(name: &str, sample_rate: u32, channels: u16, frequency: f64, frames: u64) -> Self {
        Self::new(name, FixtureCodec::AacHls, sample_rate, channels, frequency, frames)
    }

    pub fn mp3_hls(name: &str, sample_rate: u32, channels: u16, frequency: f64, frames: u64) -> Self {
        Self::new(name, FixtureCodec::Mp3Hls, sample_rate, channels, frequency, frames)
    }

    pub fn mp3_progressive(name: &str, sample_rate: u32, channels: u16, frequency: f64, frames: u64) -> Self {
        Self::new(name, FixtureCodec::Mp3Progressive, sample_rate, channels, frequency, frames)
    }

    pub fn amplitude(mut self, amplitude: f64) -> Self {
        self.amplitude = amplitude;
        self
    }

    pub fn segments(mut self, seconds: f64) -> Self {
        self.segment_seconds = seconds;
        self
    }

    /// `seconds` of digital silence at the start.
    pub fn lead_silence(mut self, seconds: f64) -> Self {
        self.lead_silence = seconds;
        self
    }

    /// MP3: write the LAME tag (encoder delay and padding) in a leading Info frame.
    pub fn lame_tag(mut self) -> Self {
        self.lame_tag = true;
        self
    }

    pub fn seconds(&self) -> f64 {
        self.frames as f64 / f64::from(self.sample_rate)
    }

    /// Cache directory name: every parameter, so a changed spec re-encodes.
    fn key(&self) -> String {
        let raw = format!(
            "{}-{:?}-{}-{}-{}-{}-{}-{}-{}{}",
            self.name,
            self.codec,
            self.sample_rate,
            self.channels,
            self.frequency,
            self.amplitude,
            self.frames,
            self.segment_seconds,
            self.lead_silence,
            if self.lame_tag { "-lame" } else { "" },
        );
        raw.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
    }
}

/// ffmpeg is on the PATH (fixtures can be generated).
pub fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn fixture_error(what: impl std::fmt::Display) -> Error {
    Error::Audio(format!("fixture: {what}"))
}

/// Encodes `spec` (once per machine: reused from the temp-dir cache) and returns its
/// directory.
pub fn generate(spec: &FixtureSpec) -> Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join("swiftcloud-fixtures-v3");
    let dir = root.join(spec.key());
    if dir.join(".complete").exists() {
        return Ok(dir);
    }
    std::fs::create_dir_all(&root).map_err(fixture_error)?;
    // Encode next to the cache and rename into place: concurrent test processes
    // never see a half-written fixture.
    let tmp = root.join(format!(".{}-{}-{}", spec.key(), std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(fixture_error)?;
    let result = encode(spec, &tmp).and_then(|()| std::fs::write(tmp.join(".complete"), b"").map_err(fixture_error));
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if std::fs::rename(&tmp, &dir).is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
        if !dir.join(".complete").exists() {
            return Err(fixture_error("could not move the fixture into the cache"));
        }
    }
    Ok(dir)
}

fn encode(spec: &FixtureSpec, dir: &Path) -> Result<()> {
    let tone = match spec.lead_silence {
        0.0 => format!("{}*sin(2*PI*{}*t)", spec.amplitude, spec.frequency),
        // Digital zeros until the music starts (the codec still sees one stream: the
        // decoded lead is exact silence, what skip-silence looks for).
        s => format!(r"if(lt(t\,{s}),0\,{}*sin(2*PI*{}*t))", spec.amplitude, spec.frequency),
    };
    let layout = if spec.channels == 1 { "mono" } else { "stereo" };
    // The expression's commas need `\,` (ffmpeg's filter syntax), so the whole
    // expression is quoted: an unquoted comma would end it where the options start.
    let source = format!("aevalsrc='{tone}':s={}:c={layout}", spec.sample_rate);
    let mut input: Vec<String> =
        ["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"].iter().map(|s| s.to_string()).collect();
    input.push(source);
    input.extend(["-af".into(), format!("atrim=end_sample={}", spec.frames)]);
    let seg = format!("{}", spec.segment_seconds);
    let mp3 = |file: &'static str, xing: bool| -> Vec<&str> {
        let xing = if xing { "1" } else { "0" };
        vec!["-c:a", "libmp3lame", "-b:a", "128k", "-write_xing", xing, "-id3v2_version", "0", "-f", "mp3", file]
    };
    let tail: Vec<&str> = match spec.codec {
        FixtureCodec::AacHls => vec![
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            // No perceptual noise substitution: symphonia's PNS generator isn't reset
            // with the decoder, so noise bands would decode differently after a seek.
            "-aac_pns",
            "0",
            "-f",
            "hls",
            "-hls_time",
            &seg,
            "-hls_segment_type",
            "fmp4",
            "-hls_fmp4_init_filename",
            "init.mp4",
            "-hls_playlist_type",
            "vod",
            "-hls_segment_filename",
            "seg%d.m4s",
            "playlist.m3u8",
        ],
        // One encode (its Info frame then leads the first segment), split below.
        FixtureCodec::Mp3Hls if spec.lame_tag => mp3("full.mp3", true),
        FixtureCodec::Mp3Hls => vec![
            "-c:a",
            "libmp3lame",
            "-b:a",
            "128k",
            "-f",
            "segment",
            "-segment_time",
            &seg,
            "-segment_format",
            "mp3",
            "-segment_format_options",
            "write_xing=0:id3v2_version=0",
            "-segment_list",
            "raw.m3u8",
            "-segment_list_type",
            "m3u8",
            "raw%d.mp3",
        ],
        FixtureCodec::Mp3Progressive => mp3("audio.mp3", spec.lame_tag),
    };
    let pcm = ["-c:a", "pcm_f32le", "-f", "f32le", "source.f32"];
    for output in [&tail[..], &pcm[..]] {
        let out = Command::new("ffmpeg")
            .args(input.iter().map(String::as_str).chain(output.iter().copied()))
            .current_dir(dir)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| fixture_error(format!("ffmpeg: {e}")))?;
        if !out.status.success() {
            return Err(fixture_error(format!("ffmpeg failed: {}", String::from_utf8_lossy(&out.stderr).trim())));
        }
    }
    match spec.codec {
        FixtureCodec::AacHls => patch_priming(&dir.join("init.mp4"), 1024),
        FixtureCodec::Mp3Hls if spec.lame_tag => split_mp3(dir, spec),
        FixtureCodec::Mp3Hls => repack_mp3_segments(dir, spec.sample_rate),
        FixtureCodec::Mp3Progressive => Ok(()),
    }
}

/// Sets a single-entry `elst`'s media_time (the priming the engine skips).
fn patch_priming(init: &Path, frames: u32) -> Result<()> {
    let mut b = std::fs::read(init).map_err(fixture_error)?;
    let at = b.windows(4).position(|w| w == b"elst").ok_or_else(|| fixture_error("init without elst"))?;
    // [type] version/flags(4) entry_count(4) segment_duration(4) media_time(4) (version 0)
    let body = at + 4;
    if b.len() < body + 16 || b[body] != 0 || b[body + 4..body + 8] != 1u32.to_be_bytes() {
        return Err(fixture_error("unexpected elst layout"));
    }
    b[body + 12..body + 16].copy_from_slice(&frames.to_be_bytes());
    std::fs::write(init, b).map_err(fixture_error)
}

/// ID3v2.4 tag with the HLS packed-audio timestamp (90 kHz) in a PRIV frame.
fn id3_timestamp(ts90k: u64) -> Vec<u8> {
    let mut priv_body = b"com.apple.streaming.transportStreamTimestamp\0".to_vec();
    priv_body.extend_from_slice(&(ts90k & 0x1_FFFF_FFFF).to_be_bytes());
    let syncsafe = |n: usize| [(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f];
    let mut frame = b"PRIV".to_vec();
    frame.extend_from_slice(&syncsafe(priv_body.len()));
    frame.extend_from_slice(&[0, 0]);
    frame.extend_from_slice(&priv_body);
    let mut tag = b"ID3\x04\x00\x00".to_vec();
    tag.extend_from_slice(&syncsafe(frame.len()));
    tag.extend_from_slice(&frame);
    tag
}

/// Rewrites ffmpeg's raw MP3 segments the way SoundCloud's look (timestamp tag first)
/// and the playlist with exact per-segment frame durations.
fn repack_mp3_segments(dir: &Path, rate: u32) -> Result<()> {
    let raw = std::fs::read_to_string(dir.join("raw.m3u8")).map_err(fixture_error)?;
    let names: Vec<&str> = raw.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
    let mut segments = Vec::new();
    for name in names {
        segments.push(std::fs::read(dir.join(name)).map_err(fixture_error)?);
        let _ = std::fs::remove_file(dir.join(name));
    }
    let _ = std::fs::remove_file(dir.join("raw.m3u8"));
    write_mp3_hls(dir, rate, &segments)
}

/// Splits one MP3 encode (`full.mp3`) into segments of whole frames, about
/// `segment_seconds` each.
fn split_mp3(dir: &Path, spec: &FixtureSpec) -> Result<()> {
    let bytes = std::fs::read(dir.join("full.mp3")).map_err(fixture_error)?;
    let mut splitter = FrameSplitter::default();
    splitter.push(&bytes);
    let per_segment = (spec.segment_seconds * f64::from(spec.sample_rate)).round() as u64;
    let (mut segments, mut samples) = (vec![Vec::new()], 0u64);
    while let Some((h, frame, _)) = splitter.next_frame(true) {
        if samples >= per_segment {
            segments.push(Vec::new());
            samples = 0;
        }
        segments.last_mut().expect("segment").extend_from_slice(&frame);
        samples += u64::from(h.samples);
    }
    let _ = std::fs::remove_file(dir.join("full.mp3"));
    write_mp3_hls(dir, spec.sample_rate, &segments)
}

/// Writes `seg<i>.mp3` (each led by its timestamp tag) and `playlist.m3u8`.
fn write_mp3_hls(dir: &Path, rate: u32, segments: &[Vec<u8>]) -> Result<()> {
    let mut playlist = String::from("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-PLAYLIST-TYPE:VOD\n");
    let mut entries = String::new();
    let (mut samples, mut longest) = (0u64, 0f64);
    for (i, bytes) in segments.iter().enumerate() {
        let mut splitter = FrameSplitter::default();
        splitter.push(bytes);
        let mut count = 0u64;
        while let Some((h, _, _)) = splitter.next_frame(true) {
            count += u64::from(h.samples);
        }
        if count == 0 {
            continue;
        }
        let mut out = id3_timestamp(samples * 90_000 / u64::from(rate));
        out.extend_from_slice(bytes);
        std::fs::write(dir.join(format!("seg{i}.mp3")), out).map_err(fixture_error)?;
        let seconds = count as f64 / f64::from(rate);
        longest = longest.max(seconds);
        entries.push_str(&format!("#EXTINF:{seconds:.6},\nseg{i}.mp3\n"));
        samples += count;
    }
    playlist.push_str(&format!("#EXT-X-TARGETDURATION:{}\n{entries}#EXT-X-ENDLIST\n", longest.ceil() as u64));
    std::fs::write(dir.join("playlist.m3u8"), playlist).map_err(fixture_error)
}

/// Requests served and refused, per [`FixtureServer`].
#[derive(Clone, Debug, Default)]
pub struct FixtureStats {
    pub requests: u64,
    /// Answered 403 (revoked signature).
    pub expired: u64,
    /// Answered 404 (injected failure).
    pub failed: u64,
    /// Signed URLs handed out, per track id.
    pub signs: HashMap<i64, u64>,
}

struct ServerShared {
    dirs: HashMap<String, PathBuf>,
    ids: HashMap<String, i64>,
    stop: AtomicBool,
    next_sig: AtomicU64,
    issued: Mutex<HashMap<String, Vec<String>>>,
    revoked: Mutex<HashSet<String>>,
    /// Entry-file (playlist / progressive file) requests to answer 404, per name.
    failures: Mutex<HashMap<String, u32>>,
    latency_ms: AtomicU64,
    stats: Mutex<FixtureStats>,
}

/// Loopback media server + a `StreamResolver` signing to it.
pub struct FixtureServer {
    addr: SocketAddr,
    shared: Arc<ServerShared>,
    specs: Vec<FixtureSpec>,
    tracks: Vec<Track>,
    resolver: Arc<StreamResolver>,
}

impl FixtureServer {
    /// Encodes (or reuses) the fixtures and starts serving them. Fails when ffmpeg is
    /// missing (see [`ffmpeg_available`]).
    pub fn start(specs: Vec<FixtureSpec>) -> Result<Self> {
        if !ffmpeg_available() {
            return Err(Error::Unsupported("ffmpeg not found (needed to generate fixtures)".into()));
        }
        let mut dirs = HashMap::new();
        let mut ids = HashMap::new();
        let mut tracks = Vec::new();
        for (i, spec) in specs.iter().enumerate() {
            dirs.insert(spec.name.clone(), generate(spec)?);
            let id = 9_000_001 + i as i64;
            ids.insert(spec.name.clone(), id);
            tracks.push(track_for(spec, id));
        }
        let listener = TcpListener::bind("127.0.0.1:0").map_err(fixture_error)?;
        let addr = listener.local_addr().map_err(fixture_error)?;
        let shared = Arc::new(ServerShared {
            dirs,
            ids,
            stop: AtomicBool::new(false),
            next_sig: AtomicU64::new(1),
            issued: Mutex::default(),
            revoked: Mutex::default(),
            failures: Mutex::default(),
            latency_ms: AtomicU64::new(0),
            stats: Mutex::default(),
        });
        let accept = shared.clone();
        std::thread::Builder::new()
            .name("swiftcloud-fixture-http".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    if accept.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(conn) = conn else { continue };
                    let s = accept.clone();
                    let _ = std::thread::Builder::new().name("swiftcloud-fixture-conn".into()).spawn(move || {
                        let _ = serve(&s, conn);
                    });
                }
            })
            .map_err(fixture_error)?;
        let base = format!("http://{addr}");
        let sign = shared.clone();
        let signer: Signer = Arc::new(move |track: &Track, t: &Transcoding| {
            let name = t.url.strip_prefix("fixture:").ok_or_else(|| Error::NotPlayable("not a fixture".into()))?;
            let sig = format!("s{}", sign.next_sig.fetch_add(1, Ordering::Relaxed));
            sign.issued.lock().unwrap().entry(name.to_string()).or_default().push(sig.clone());
            *sign.stats.lock().unwrap().signs.entry(track.id).or_default() += 1;
            let file = if t.kind == ProtocolKind::Progressive { "audio.mp3" } else { "playlist.m3u8" };
            Ok(format!("{base}/{sig}/{name}/{file}"))
        });
        let resolver = Arc::new(StreamResolver::with_signer(Arc::new(ApiClient::new(None)), signer));
        Ok(Self { addr, shared, specs, tracks, resolver })
    }

    pub fn resolver(&self) -> Arc<StreamResolver> {
        self.resolver.clone()
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// The track for a fixture name (panics on an unknown name: test setup error).
    pub fn track(&self, name: &str) -> Track {
        let i = self.specs.iter().position(|s| s.name == name).unwrap_or_else(|| panic!("no fixture {name}"));
        self.tracks[i].clone()
    }

    pub fn spec(&self, name: &str) -> &FixtureSpec {
        self.specs.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("no fixture {name}"))
    }

    /// The PCM a fixture was encoded from (interleaved f32, its own channel count):
    /// what an ideal decode gives back.
    pub fn source_pcm(&self, name: &str) -> Result<Vec<f32>> {
        let dir = self.shared.dirs.get(name).ok_or_else(|| fixture_error(format!("no fixture {name}")))?;
        let bytes = std::fs::read(dir.join("source.f32")).map_err(fixture_error)?;
        Ok(bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
    }

    /// Revokes every signature handed out for `track_id` so far: its next request
    /// answers 403 and the engine has to re-sign.
    pub fn expire(&self, track_id: i64) {
        let Some(name) = self.name_of(track_id) else { return };
        let sigs = self.shared.issued.lock().unwrap().get(&name).cloned().unwrap_or_default();
        self.shared.revoked.lock().unwrap().extend(sigs);
    }

    /// The next `count` opens of `track_id` (its playlist or progressive file) answer 404.
    pub fn fail_opens(&self, track_id: i64, count: u32) {
        if let Some(name) = self.name_of(track_id) {
            self.shared.failures.lock().unwrap().insert(name, count);
        }
    }

    /// Delay before every response (a slow network).
    pub fn set_latency(&self, latency: Duration) {
        self.shared.latency_ms.store(latency.as_millis() as u64, Ordering::Relaxed);
    }

    pub fn stats(&self) -> FixtureStats {
        self.shared.stats.lock().unwrap().clone()
    }

    fn name_of(&self, track_id: i64) -> Option<String> {
        self.shared.ids.iter().find(|(_, &id)| id == track_id).map(|(n, _)| n.clone())
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        // wake accept()
    }
}

fn track_for(spec: &FixtureSpec, id: i64) -> Track {
    let (kind, mime, preset) = match spec.codec {
        FixtureCodec::AacHls => (ProtocolKind::Hls, "audio/mp4; codecs=\"mp4a.40.2\"", "aac_160k"),
        FixtureCodec::Mp3Hls => (ProtocolKind::Hls, "audio/mpeg", "mp3_1_0"),
        FixtureCodec::Mp3Progressive => (ProtocolKind::Progressive, "audio/mpeg", "mp3_1_0"),
    };
    let ms = (spec.seconds() * 1000.0).round() as i64;
    Track {
        id,
        title: spec.name.clone(),
        artist: Some("fixture".into()),
        duration_ms: ms,
        stream_duration_ms: ms,
        policy: None,
        streamable: true,
        transcodings: vec![Transcoding {
            url: format!("fixture:{}", spec.name),
            kind,
            mime_type: mime.into(),
            quality: Some("hq".into()),
            preset: Some(preset.into()),
            encryption: None,
        }],
    }
}

/// One request per connection (`Connection: close`), GET with an optional byte range.
fn serve(shared: &ServerShared, conn: TcpStream) -> std::io::Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(conn.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut range: Option<(u64, Option<u64>)> = None;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 || h.trim().is_empty() {
            break;
        }
        let lower = h.trim().to_ascii_lowercase();
        if let Some(spec) =
            lower.strip_prefix("range:").and_then(|v| v.trim().strip_prefix("bytes=").map(str::to_string))
        {
            let (a, b) = spec.split_once('-').unwrap_or((&spec, ""));
            if let Ok(a) = a.parse() {
                range = Some((a, b.parse().ok()));
            }
        }
    }
    let latency = shared.latency_ms.load(Ordering::Relaxed);
    if latency > 0 {
        std::thread::sleep(Duration::from_millis(latency));
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").split('?').next().unwrap_or("/").to_string();
    let parts: Vec<&str> = path.trim_start_matches('/').splitn(3, '/').collect();
    shared.stats.lock().unwrap().requests += 1;
    let mut out = conn;
    let [sig, name, file] = parts[..] else { return respond(&mut out, "404 Not Found", &[], b"") };
    if shared.revoked.lock().unwrap().contains(sig) {
        shared.stats.lock().unwrap().expired += 1;
        return respond(&mut out, "403 Forbidden", &[], b"expired");
    }
    if file == "playlist.m3u8" || file == "audio.mp3" {
        let mut failures = shared.failures.lock().unwrap();
        if let Some(n) = failures.get_mut(name).filter(|n| **n > 0) {
            *n -= 1;
            drop(failures);
            shared.stats.lock().unwrap().failed += 1;
            return respond(&mut out, "404 Not Found", &[], b"injected failure");
        }
    }
    let file_ok = !file.contains("..") && !file.contains('/');
    let Some(body) = shared.dirs.get(name).filter(|_| file_ok).and_then(|d| std::fs::read(d.join(file)).ok()) else {
        return respond(&mut out, "404 Not Found", &[], b"");
    };
    let total = body.len() as u64;
    match range {
        Some((start, end)) => {
            let end = end.unwrap_or(total.saturating_sub(1)).min(total.saturating_sub(1));
            if start >= total || end < start {
                return respond(
                    &mut out,
                    "416 Range Not Satisfiable",
                    &[format!("Content-Range: bytes */{total}")],
                    b"",
                );
            }
            let slice = &body[start as usize..=end as usize];
            respond(&mut out, "206 Partial Content", &[format!("Content-Range: bytes {start}-{end}/{total}")], slice)
        }
        None => respond(&mut out, "200 OK", &[], &body),
    }
}

fn respond(out: &mut TcpStream, status: &str, headers: &[String], body: &[u8]) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    for h in headers {
        head.push_str(h);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    out.write_all(head.as_bytes())?;
    out.write_all(body)?;
    out.flush()
}

/// Decodes a whole track linearly (the reference a player's output is compared with):
/// stream info and stereo-interleaved PCM at the source rate.
pub fn decode_stereo(resolver: &Arc<StreamResolver>, track: &Track) -> Result<(StreamInfo, Vec<f32>)> {
    let mut source = open_track(resolver, track)?;
    let info = source.info().clone();
    let mut out = Vec::new();
    while let Some(block) = source.next_block()? {
        match block.channels {
            1 => out.extend(block.samples.iter().flat_map(|&s| [s, s])),
            n => out.extend(block.samples.chunks_exact(n).flat_map(|f| [f[0], f[1]])),
        }
    }
    Ok((info, out))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Starts a server, or None (test skipped) without ffmpeg.
    pub(crate) fn server(specs: Vec<FixtureSpec>) -> Option<FixtureServer> {
        if !ffmpeg_available() {
            eprintln!("skipping: ffmpeg not found");
            return None;
        }
        Some(FixtureServer::start(specs).expect("fixture server"))
    }

    /// Frequency from upward zero crossings of the left channel, middle 80% (MP3's
    /// encoder delay is near-silence with noise crossings).
    fn frequency(stereo: &[f32], rate: u32) -> f64 {
        let n = stereo.len() / 2;
        let left: Vec<f32> = stereo.iter().step_by(2).skip(n / 10).take(n * 8 / 10).copied().collect();
        let ups: Vec<usize> = (1..left.len()).filter(|&i| left[i - 1] < 0.0 && left[i] >= 0.0).collect();
        let (first, last) = (ups[0], *ups.last().unwrap());
        (ups.len() - 1) as f64 * f64::from(rate) / (last - first) as f64
    }

    #[test]
    fn fixtures_decode_to_their_spec() {
        let Some(server) = server(vec![
            FixtureSpec::aac("aac44", 44_100, 2, 441.0, 131_072),
            FixtureSpec::aac("aac48m", 48_000, 1, 600.0, 65_536).segments(0.5),
            FixtureSpec::mp3_hls("mp3hls", 48_000, 2, 480.0, 96_000).segments(0.25),
            FixtureSpec::mp3_progressive("mp3prog", 44_100, 2, 441.0, 88_200),
        ]) else {
            return;
        };
        let resolver = server.resolver();
        for spec in ["aac44", "aac48m", "mp3hls", "mp3prog"].map(|n| server.spec(n).clone()) {
            let (info, pcm) = decode_stereo(&resolver, &server.track(&spec.name)).unwrap();
            let frames = pcm.len() as u64 / 2;
            let f = frequency(&pcm, info.sample_rate);
            // RMS, not peak: the AAC encoder overshoots on the tone's hard onset.
            let mid = &pcm[pcm.len() / 10..pcm.len() * 9 / 10];
            let rms = (mid.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>() / mid.len() as f64).sqrt();
            eprintln!(
                "{}: {} Hz {} ch, {} segments, {frames} frames (spec {}), playlist {:.4} s, {f:.2} Hz, RMS {rms:.4}",
                spec.name, info.sample_rate, info.channels, info.segments, spec.frames, info.duration
            );
            assert_eq!(info.sample_rate, spec.sample_rate);
            assert_eq!(info.channels, usize::from(spec.channels));
            assert!((f - spec.frequency).abs() < 0.5, "{}: {f} Hz", spec.name);
            assert!((rms - 0.5 / 2f64.sqrt()).abs() < 0.02, "{}: RMS {rms}", spec.name);
            match spec.codec {
                // Priming dropped by the patched edit list, no tail padding.
                FixtureCodec::AacHls => assert_eq!(frames, spec.frames, "{}", spec.name),
                // MP3 keeps the encoder delay and pads to whole frames.
                _ => assert!(frames >= spec.frames && frames < spec.frames + 3 * 1152, "{}", spec.name),
            }
        }
        // Expired signatures are re-signed transparently.
        let track = server.track("mp3hls");
        let mut source = open_track(&resolver, &track).unwrap();
        let first = source.next_block().unwrap().unwrap();
        server.expire(track.id);
        let mut frames = first.frames() as u64;
        while let Some(b) = source.next_block().unwrap() {
            frames += b.frames() as u64;
        }
        let stats = server.stats();
        assert!(source.resign_count() >= 1 && stats.expired >= 1, "{stats:?}");
        assert!(frames >= 96_000, "{frames}");
    }

    /// Stereo-interleaved copy of `pcm` (`channels` per frame).
    pub(crate) fn stereo(pcm: &[f32], channels: u16) -> Vec<f32> {
        match channels {
            1 => pcm.iter().flat_map(|&s| [s, s]).collect(),
            n => pcm.chunks_exact(usize::from(n)).flat_map(|f| [f[0], f[1]]).collect(),
        }
    }

    /// How `got` lines up with `want` around frame `at` (±`radius`, left channel; frames
    /// outside either signal count as silence, so an onset or end pins the lag).
    #[derive(Debug)]
    pub(crate) struct Alignment {
        /// Whole-frame lag (within ±search) at which `want` fits best.
        pub lag: i64,
        /// Sub-frame offset around lag 0 (parabola through the errors at -1, 0, +1).
        pub fraction: f64,
        /// Least-squares gain of `got` against `want` (a lossy codec's level differs).
        pub gain: f64,
        /// RMS of what's left after that gain, at lag 0.
        pub residual: f64,
    }

    pub(crate) fn alignment(got: &[f32], want: &[f32], at: i64, radius: i64, search: i64) -> Alignment {
        let sample = |v: &[f32], f: i64| {
            if f < 0 || f as usize * 2 >= v.len() {
                0.0
            } else {
                f64::from(v[f as usize * 2])
            }
        };
        let frames = at - radius..at + radius;
        let err = |lag: i64| -> f64 { frames.clone().map(|f| (sample(got, f) - sample(want, f - lag)).powi(2)).sum() };
        let lag = (-search..=search).min_by(|&a, &b| err(a).total_cmp(&err(b))).expect("lags");
        let (em, e0, ep) = (err(-1), err(0), err(1));
        let fraction = (em - ep) / (2.0 * (em - 2.0 * e0 + ep));
        let dot: f64 = frames.clone().map(|f| sample(got, f) * sample(want, f)).sum();
        let power: f64 = frames.clone().map(|f| sample(want, f).powi(2)).sum();
        let gain = dot / power.max(1e-12);
        let left: f64 = frames.clone().map(|f| (sample(got, f) - gain * sample(want, f)).powi(2)).sum();
        Alignment { lag, fraction, gain, residual: (left / (2 * radius) as f64).sqrt() }
    }

    /// Frames at the start of `stereo` quieter than -60 dBFS on both channels.
    pub(crate) fn leading_quiet(stereo: &[f32]) -> usize {
        stereo.chunks_exact(2).take_while(|f| f[0].abs() < 1e-3 && f[1].abs() < 1e-3).count()
    }

    /// The LAME tag's delay and padding are trimmed: the decode is the source's length,
    /// sample-aligned with it at both ends, and seeks land on that same timeline.
    #[test]
    fn lame_tagged_mp3_decodes_to_the_source() {
        let Some(server) = server(vec![
            FixtureSpec::mp3_progressive("lame44", 44_100, 2, 441.0, 88_200).lame_tag(),
            FixtureSpec::mp3_hls("lame48", 48_000, 2, 600.0, 72_000).segments(0.5).lame_tag(),
            FixtureSpec::mp3_hls("plain48", 48_000, 2, 600.0, 72_000).segments(0.5),
        ]) else {
            return;
        };
        let resolver = server.resolver();
        for name in ["lame44", "lame48", "plain48"] {
            let spec = server.spec(name).clone();
            let (info, pcm) = decode_stereo(&resolver, &server.track(name)).unwrap();
            let src = stereo(&server.source_pcm(name).unwrap(), spec.channels);
            let n = pcm.len() as i64 / 2;
            let start = alignment(&pcm, &src, 0, 1152, 2048);
            let end = alignment(&pcm, &src, spec.frames as i64, 1152, 2048);
            eprintln!(
                "{name}: {n} frames (source {}), priming {}, duration {:.6} s, quiet lead {} frames; \
                 start {start:.4?}; end {end:.4?}",
                spec.frames,
                info.priming,
                info.duration,
                leading_quiet(&pcm)
            );
            if !spec.lame_tag {
                // No tag: the encoder delay stays (what the tag fixes).
                assert!(start.lag > 1000 && n as u64 > spec.frames, "{name}");
                continue;
            }
            assert_eq!((n as u64, info.priming), (spec.frames, 576 + 529), "{name}");
            assert!((info.duration - spec.seconds()).abs() < 1e-9, "{name}: {}", info.duration);
            for a in [&start, &end] {
                assert_eq!(a.lag, 0, "{name}: misaligned {a:?}");
                assert!(a.fraction.abs() < 0.02, "{name}: {a:?}");
                assert!((0.9..1.05).contains(&a.gain) && a.residual < 2e-3, "{name}: off the source {a:?}");
            }
            assert!(leading_quiet(&pcm) < 4, "{name}: silence left at the start");
            // Seeks land on the trimmed timeline, sample for sample.
            let mut source = open_track(&resolver, &server.track(name)).unwrap();
            for t in [0.0, 0.25, 0.7531, 1.2] {
                let landed = source.seek(t).unwrap();
                let at = (t * f64::from(info.sample_rate)).round() as usize;
                assert!((landed - at as f64 / f64::from(info.sample_rate)).abs() < 1e-9);
                let mut got = Vec::new();
                while got.len() < 4096 {
                    let Some(b) = source.next_block().unwrap() else { break };
                    if got.is_empty() {
                        assert_eq!(b.start, at as i64, "{name}: seek to {t}");
                    }
                    got.extend(stereo(&b.samples, b.channels as u16));
                }
                let want = &pcm[at * 2..(at * 2 + got.len()).min(pcm.len())];
                assert_eq!(&got[..want.len()], want, "{name}: seek to {t} differs from linear");
            }
        }
    }
}
