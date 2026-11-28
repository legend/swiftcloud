//! A decoded stream: segments (fetched ahead on a worker thread, re-signed when the
//! links expire) → codec packets → symphonia decoder → interleaved f32 PCM with exact
//! presentation positions, and sample-accurate seeking.
//!
//! Why raw packets instead of symphonia's MP4 demuxer: SoundCloud's AAC HLS is
//! fragmented MP4 (`init.mp4` + ~10 s `moof`/`mdat` segments). A demuxer would want the
//! whole file as one seekable stream (or a rebuilt `moov`, which is what the Mac app
//! does for AVPlayer). Reading each `moof`'s sample table ourselves (the same parsing
//! as HLSRemux.swift) and handing the AAC access units straight to the decoder streams
//! segment by segment, seeks by fetching one segment, and uses `tfdt` for exact times.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::{Arc, Mutex};

use symphonia::core::audio::{Channels, SampleBuffer, SignalSpec};
use symphonia::core::codecs::{CodecParameters, Decoder, DecoderOptions, CODEC_TYPE_AAC, CODEC_TYPE_MP3};
use symphonia::core::formats::Packet;

use crate::aac_ext::{self, AacExtDecoder};
use crate::decoded::DecodedFile;
use crate::downmix::Downmix;
use crate::error::{Error, Result};
use crate::hls::{self, MediaPlaylist};
use crate::model::{ProtocolKind, StreamCodec};
use crate::mp3::{self, FrameSplitter};
use crate::mp4::{self, InitSegment};
use crate::stream::ResolvedStream;

/// Interleaved PCM starting at presentation frame `start` (frames at `sample_rate`).
#[derive(Clone, Debug)]
pub struct PcmBlock {
    pub start: i64,
    pub channels: usize,
    pub samples: Vec<f32>,
}

impl PcmBlock {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1)
    }
}

#[derive(Clone, Debug)]
pub struct StreamInfo {
    pub codec: StreamCodec,
    pub sample_rate: u32,
    pub channels: usize,
    /// Playlist duration (sum of `#EXTINF`s; the progressive "playlist" uses the API's).
    pub duration: f64,
    pub segments: usize,
    /// Encoder priming skipped at the start (frames).
    pub priming: u64,
}

/// Result of a non-blocking read.
#[derive(Debug)]
pub enum Poll {
    Block(PcmBlock),
    /// Waiting for the network.
    Pending,
    End,
}

/// Peak that counts as silence when skipping a track's leading silence: |x| > 3.2e-3
/// (about -50 dBFS) is treated as sound. Comfortably above what AAC leaves in an
/// encoded digital-zero lead (measured: exact 0.0, dithers stay under 1e-4) and mp3's
/// decoder ring-out, so a real quiet intro (a fade-in from -40 dBFS) is still kept.
const SILENCE_PEAK: f32 = 3.2e-3;
/// Kept before the first sounding frame so the attack isn't clipped (the threshold
/// crossing sits inside an attack the codec has already smeared).
const SILENCE_MARGIN_SECS: f64 = 0.02;
/// Scanning stops after this much audio: a track silent for longer (or throughout)
/// plays from 0 as it is. Five minutes covers the long leads uploads carry (two
/// minutes of nothing before a track is seen) and bounds the work for any input.
const SILENCE_SCAN_CAP_SECS: f64 = 300.0;
/// A lead shorter than this is played: every encode starts with a few ms of priming
/// near zero, and a beat of silence before the first note is the track's own. The
/// artifact this is for is seconds to minutes long.
const SILENCE_MIN_SKIP_SECS: f64 = 1.0;

impl HlsSource {
    /// Skips the track's leading silence: decodes from the start until a sample exceeds
    /// [`SILENCE_PEAK`] and answers where the audio starts (seconds, a little before the
    /// first sounding frame) with the decoded audio from there — the caller plays that
    /// block first and the source continues after it, so nothing is fetched or decoded
    /// twice (the common case, sound in the first block, costs nothing). A lead under
    /// [`SILENCE_MIN_SKIP_SECS`] isn't skipped (`0.0`, with everything decoded so far).
    /// No sound within [`SILENCE_SCAN_CAP_SECS`]: rewound to 0, `(0.0, None)`. Must be
    /// called before anything else is read.
    pub fn skip_leading_silence(&mut self) -> Result<(f64, Option<PcmBlock>)> {
        let rate = f64::from(self.info.sample_rate);
        let cap = (SILENCE_SCAN_CAP_SECS * rate).round() as i64;
        let margin = (SILENCE_MARGIN_SECS * rate).round() as i64;
        let min_skip = (SILENCE_MIN_SKIP_SECS * rate).round() as i64;
        let mut decoded_to = 0i64;
        // Everything decoded while a skip couldn't be long enough yet (played as it is
        // when the sound comes that soon), and the block just before the current one.
        let mut opening: Vec<PcmBlock> = Vec::new();
        let mut previous: Option<PcmBlock> = None;
        while decoded_to < cap {
            let Some(block) = self.next_block()? else { break };
            decoded_to = block.start + block.frames() as i64;
            // One sounding channel is sound.
            let sounding =
                block.samples.chunks(block.channels.max(1)).position(|f| f.iter().any(|&x| x.abs() > SILENCE_PEAK));
            let Some(rel) = sounding else {
                if block.start < min_skip {
                    opening.push(block.clone());
                }
                previous = Some(block);
                continue;
            };
            let target = (block.start + rel as i64 - margin).max(0);
            // (`opening` holds every block before this one only while this one starts
            // under the minimum too.)
            if target < min_skip && block.start < min_skip {
                let start = opening.first().map_or(block.start, |b| b.start);
                let mut first = PcmBlock { start, channels: block.channels, samples: Vec::new() };
                for b in opening.iter().chain(std::iter::once(&block)) {
                    first.samples.extend_from_slice(&b.samples);
                }
                return Ok((0.0, Some(first)));
            }
            // The margin may reach back into the previous block: its tail goes first.
            let mut first = PcmBlock { start: target, channels: block.channels, samples: Vec::new() };
            for b in previous.iter().chain(std::iter::once(&block)) {
                let skip = (target - b.start).clamp(0, b.frames() as i64) as usize;
                first.samples.extend_from_slice(&b.samples[skip * b.channels..]);
            }
            return Ok((target as f64 / rate, Some(first)));
        }
        // Nothing sounded within the cap (or at all): played from the start as it is.
        if decoded_to > 0 {
            self.seek(0.0)?;
        }
        Ok((0.0, None))
    }
}

/// Produces a freshly signed URL for the same transcoding (signed links last about
/// the track length + 2 min). Called from the fetch thread.
pub type Resign = Arc<dyn Fn() -> Result<String> + Send + Sync>;

enum Format {
    Aac(InitSegment),
    Mp3(Mp3Timeline),
    /// A file on disk (a download or a local track): packets come straight from it.
    Local(crate::local::LocalPackets),
    /// FLAC, WAV, AIFF, ALAC, Ogg Vorbis or Opus (a file, or a stream fetched whole): symphonia's
    /// reader and decoder do all of it, see `decoded`.
    Decoded(Box<DecodedFile>),
}

/// MP3 has no timestamps: positions are counted in frames from the start of the
/// stream. HLS segments hold whole frames, so each segment's frame count is its
/// `#EXTINF` rounded to frames (exact, unlike summing the rounded durations);
/// progressive files are constant bitrate, so a frame's index follows from its byte
/// offset.
struct Mp3Timeline {
    splitter: FrameSplitter,
    samples_per_frame: u32,
    /// Raw frames before presentation time 0 (a leading Xing/Info frame), in samples.
    leading: i64,
    /// Progressive: (offset of the first frame, average frame length).
    cbr: Option<(u64, f64)>,
    /// The LAME tag's delay and padding (in `leading` and the source's `end`).
    trim: Option<mp3::EncoderTrim>,
}

struct RawPacket {
    /// Presentation frame of the first sample.
    ts: i64,
    dur: u32,
    data: Vec<u8>,
}

/// Packets decoded before a seek target so the decoder's overlap/bit reservoir is
/// primed: the target's first frame then decodes exactly as in linear playback.
const PREROLL_PACKETS: i64 = 2;

/// The segments of a stream being kept in the stream cache. Playback puts what it fetches
/// here and takes what is already here instead of fetching it again; a background fetch
/// works from the last segment backwards, so the two meet in the middle and the whole track
/// is in hand soon after it starts (the Mac app's StreamLoader fetches a short track
/// completely as soon as it plays).
struct Capture {
    segments: Mutex<Vec<Option<Arc<Vec<u8>>>>>,
    /// Playback is over (the source was dropped).
    closed: AtomicBool,
}

/// Cache fills running at once: skipping through a queue shouldn't fetch every track in
/// full all at the same time.
static FILLS: AtomicUsize = AtomicUsize::new(0);
const MAX_FILLS: usize = 2;

impl Capture {
    fn new(count: usize) -> Self {
        Self { segments: Mutex::new(vec![None; count]), closed: AtomicBool::new(false) }
    }

    fn put(&self, index: usize, bytes: &[u8]) {
        if let Some(slot) = self.segments.lock().unwrap().get_mut(index) {
            slot.get_or_insert_with(|| Arc::new(bytes.to_vec()));
        }
    }

    fn get(&self, index: usize) -> Option<Arc<Vec<u8>>> {
        self.segments.lock().unwrap().get(index).cloned().flatten()
    }

    /// The last segment still missing (None: the track is complete).
    fn next_wanted(&self) -> Option<usize> {
        self.segments.lock().unwrap().iter().rposition(Option::is_none)
    }

    fn all(&self) -> Vec<Arc<Vec<u8>>> {
        self.segments.lock().unwrap().iter().flatten().cloned().collect()
    }
}

/// What the background fetch needs: the stream's own fetch state, shared with its source.
struct CacheJob {
    cache: Arc<crate::stream_cache::StreamCache>,
    track_id: i64,
    capture: Arc<Capture>,
    init: Arc<Vec<u8>>,
    agent: ureq::Agent,
    playlist: Arc<Mutex<MediaPlaylist>>,
    kind: ProtocolKind,
    resign: Option<Resign>,
    resigned: Arc<AtomicU64>,
}

impl CacheJob {
    /// Runs until the track is kept (or can't be: a segment that keeps failing once playback is
    /// over, or another copy appeared meanwhile).
    fn run(self) {
        // At most `MAX_FILLS` at a time; a track skipped while it waits isn't fetched at all.
        loop {
            if self.capture.closed.load(Ordering::Relaxed) && self.capture.get(0).is_none() {
                return;
            }
            let running = FILLS.load(Ordering::Acquire);
            if running < MAX_FILLS
                && FILLS.compare_exchange(running, running + 1, Ordering::AcqRel, Ordering::Acquire).is_ok()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        self.fill();
        FILLS.fetch_sub(1, Ordering::AcqRel);
    }

    fn fill(&self) {
        let mut failures = 0;
        while !self.cache.contains(self.track_id) {
            let Some(i) = self.capture.next_wanted() else { return self.store() };
            match fetch_with_resign(&self.agent, &self.playlist, self.kind, self.resign.as_ref(), &self.resigned, i) {
                Ok(bytes) => {
                    failures = 0;
                    self.capture.put(i, &bytes);
                }
                Err(_) => {
                    failures += 1;
                    if failures >= 3 && self.capture.closed.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
            }
        }
    }

    /// The file the Mac app's stream cache holds: `[ftyp][moov][mdat header][payloads…]`.
    fn store(&self) {
        let segments = self.capture.all();
        let _ = self.cache.store(self.track_id, |file| {
            use std::io::Write;
            let to_io = |e: Error| std::io::Error::other(e.to_string());
            let fragments: Vec<mp4::Fragment> =
                segments.iter().map(|s| mp4::parse_fragment(s)).collect::<Result<_>>().map_err(to_io)?;
            let movie = crate::remux::assemble(&self.init, &fragments).map_err(to_io)?;
            file.write_all(&movie.header)?;
            for (segment, fragment) in segments.iter().zip(&fragments) {
                file.write_all(&segment[fragment.payload.clone()])?;
            }
            Ok(())
        });
    }
}

pub struct HlsSource {
    agent: ureq::Agent,
    kind: ProtocolKind,
    info: StreamInfo,
    playlist: Arc<Mutex<MediaPlaylist>>,
    /// Presentation frame at which each segment starts (estimated where the media has
    /// no timestamps; `tfdt` corrects AAC ones when fetched).
    segment_starts: Vec<i64>,
    format: Format,
    /// The codec of the packet paths (None for `Format::Decoded`, which decodes itself).
    decoder: Option<Box<dyn Decoder>>,
    sample_buf: Option<SampleBuffer<f32>>,
    sample_spec: Option<SignalSpec>,
    /// Mixes surround down to stereo (set while the decoder outputs more than two channels).
    downmix: Option<Downmix>,
    fetcher: Option<Fetcher>,
    pending: VecDeque<RawPacket>,
    /// Timestamp of the next packet when the media carries none (MP3, fMP4 without tfdt).
    next_ts: Option<i64>,
    /// Output starts here (seek target, or 0 to drop priming).
    discard_before: i64,
    /// …and ends here (MP3 padding after the last source sample), when known.
    end: Option<i64>,
    /// Packets ending before this aren't even decoded.
    skip_before: i64,
    next_segment: usize,
    finished: bool,
    resign: Option<Resign>,
    /// Times the stream was re-signed after its links expired.
    resigned: Arc<AtomicU64>,
    /// Corrupt packets skipped (decoder errors).
    pub decode_errors: u64,
    /// Time spent waiting for the network (segment not fetched yet).
    pub fetch_wait: std::time::Duration,
    /// The stream is being kept in the stream cache.
    capture: Option<Arc<Capture>>,
    /// Premium-delivery streams: decrypts each fetched segment (None: plain).
    premium: Option<crate::clearaudio::Session>,
}

impl Drop for HlsSource {
    fn drop(&mut self) {
        if let Some(c) = &self.capture {
            c.closed.store(true, Ordering::Relaxed);
        }
    }
}

impl HlsSource {
    /// Opens a premium-delivery stream: the packaged container is normal
    /// fragmented HLS whose segments `decrypt_segment` unlocks with the
    /// grant's stream key.
    pub fn open_premium(
        agent: ureq::Agent,
        stream: &ResolvedStream,
        duration_hint: f64,
        session: crate::clearaudio::Session,
    ) -> Result<Self> {
        let mut source = Self::open_premium_opts(agent, stream, duration_hint, &session)?;
        source.premium = Some(session);
        source.force_ext_decoder();
        Ok(source)
    }

    /// Swaps the packet decoder for the engine's full AAC decoder (`aac_ext`):
    /// premium frames can carry elements symphonia's decoder doesn't support.
    fn force_ext_decoder(&mut self) {
        let asc = match &self.format {
            Format::Aac(init) => init.audio_specific_config.clone(),
            _ => return,
        };
        match aac_ext::AacExtDecoder::with_first_unit(&asc, None) {
            Ok(d) => self.decoder = Some(Box::new(d)),
            Err(e) => crate::diag!("[clearaudio] ext decoder unavailable ({e}); symphonia will decode"),
        }
    }

    /// Opens a resolved stream: reads the playlist (and init section) and starts
    /// fetching from the beginning. `duration_hint` (seconds, from the API) sizes the
    /// chunks of progressive streams.
    pub fn open(
        agent: ureq::Agent,
        stream: &ResolvedStream,
        duration_hint: f64,
        resign: Option<Resign>,
    ) -> Result<Self> {
        Self::open_cached_opts(agent, stream, duration_hint, resign, None, false)
    }

    /// [`open`](Self::open), keeping the track in the stream cache (`cache`: the folder and the
    /// track's id) when it is plain AAC HLS: what playback fetches is kept, and a background
    /// fetch brings in the rest, so the whole track is stored once it has been played (or
    /// skipped past).
    pub fn open_cached(
        agent: ureq::Agent,
        stream: &ResolvedStream,
        duration_hint: f64,
        resign: Option<Resign>,
        cache: Option<(Arc<crate::stream_cache::StreamCache>, i64)>,
    ) -> Result<Self> {
        Self::open_cached_opts(agent, stream, duration_hint, resign, cache, false)
    }

    /// [`open_cached`](Self::open_cached) with premium-delivery options: the
    /// playlist's `#EXT-X-KEY` lines are expected (segments arrive encrypted and
    /// the source decrypts them).
    pub fn open_premium_opts(
        agent: ureq::Agent,
        stream: &ResolvedStream,
        duration_hint: f64,
        _session: &crate::clearaudio::Session,
    ) -> Result<Self> {
        Self::open_cached_opts(agent, stream, duration_hint, None, None, true)
    }

    fn open_cached_opts(
        agent: ureq::Agent,
        stream: &ResolvedStream,
        duration_hint: f64,
        resign: Option<Resign>,
        cache: Option<(Arc<crate::stream_cache::StreamCache>, i64)>,
        allow_keys: bool,
    ) -> Result<Self> {
        if stream.codec == StreamCodec::Decoded {
            return Self::open_whole(&agent, stream, duration_hint, resign);
        }
        let mut init_raw: Option<Arc<Vec<u8>>> = None;
        let playlist = if allow_keys {
            let text = hls::playlist_text(&agent, &stream.url)?;
            hls::parse_media_playlist_opts(
                &text,
                &url::Url::parse(&stream.url).map_err(|_| Error::Malformed("playlist url".into()))?,
                true,
            )?
        } else {
            match stream.kind {
                ProtocolKind::Hls => hls::media_playlist(&agent, &stream.url)?,
                ProtocolKind::Progressive => hls::progressive_playlist(&agent, &stream.url, duration_hint)?,
            }
        };
        let (format, sample_rate, channels, priming) = match (stream.codec, &playlist.init_url) {
            (StreamCodec::AacFmp4, Some(init_url)) => {
                let raw = hls::fetch(&agent, init_url, None)?;
                let init = mp4::parse_init(&raw)?;
                init_raw = Some(Arc::new(raw));
                if init.object_type != 2 {
                    return Err(Error::Unsupported(format!("AAC object type {} (only AAC-LC)", init.object_type)));
                }
                // Media time → output frames assumes one tick per sample.
                if init.timescale != init.sample_rate {
                    return Err(Error::Unsupported(format!(
                        "timescale {} != sample rate {}",
                        init.timescale, init.sample_rate
                    )));
                }
                let (rate, ch, priming) = (init.sample_rate, usize::from(init.channels), init.priming);
                (Format::Aac(init), rate, ch, priming)
            }
            (StreamCodec::AacFmp4, None) => return Err(Error::Unsupported("AAC stream without init section".into())),
            // (Fetched whole above.)
            (StreamCodec::Decoded, _) => unreachable!("opened by open_whole"),
            (StreamCodec::Mp3, _) => {
                // Sample rate/channels (and a leading Info frame) from the first frame.
                let first = playlist.segments[0].clone();
                let head = hls::fetch(&agent, &first.url, first.range.map(|(s, e)| (s, e.min(s + 16 * 1024))))?;
                let mut probe = FrameSplitter::default();
                probe.reset(first.range.map_or(0, |r| r.0));
                probe.push(&head);
                let (h, frame, offset) =
                    probe.next_frame(true).ok_or_else(|| Error::Malformed("no MPEG audio frame".into()))?;
                let info = mp3::is_info_frame(&frame);
                // Gapless: with a LAME tag, time 0 is the first source sample (encoder
                // and decoder delay before it are dropped) and the padding is cut off.
                let trim = info.then(|| mp3::lame_trim(&frame)).flatten();
                let priming = trim.map_or(0, |t| t.priming());
                let timeline = Mp3Timeline {
                    splitter: FrameSplitter::default(),
                    samples_per_frame: h.samples,
                    leading: if info { i64::from(h.samples) } else { 0 } + i64::from(priming),
                    cbr: (stream.kind == ProtocolKind::Progressive).then(|| (offset, h.average_length())),
                    trim,
                };
                (Format::Mp3(timeline), h.sample_rate, usize::from(h.channels), u64::from(priming))
            }
        };
        let decoder = Some(make_decoder(&format, sample_rate, channels)?);
        let rate = f64::from(sample_rate);
        let mut segment_starts: Vec<i64> =
            playlist.estimated_starts().iter().map(|s| (s * rate).round() as i64).collect();
        let mut duration = playlist.total_duration();
        let mut end = None;
        match &format {
            Format::Aac(init) => segment_starts.iter_mut().for_each(|s| *s -= init.priming as i64),
            Format::Mp3(m) => {
                let spf = i64::from(m.samples_per_frame);
                let mut raw = 0i64;
                for (i, seg) in playlist.segments.iter().enumerate() {
                    segment_starts[i] = match (m.cbr, seg.range) {
                        (Some((first, len)), Some((start, _))) => {
                            ((start.saturating_sub(first)) as f64 / len).round() as i64 * spf
                        }
                        _ => raw,
                    } - m.leading;
                    raw += (seg.duration * rate / spf as f64).round() as i64 * spf;
                }
                if m.cbr.is_none() {
                    duration = (raw - m.leading) as f64 / rate;
                }
                if let Some(t) = m.trim {
                    // The tag's frame count, else (HLS) the playlist's less the Info frame.
                    let frames = t.frames.or_else(|| m.cbr.is_none().then(|| (raw / spf - 1).max(0) as u32));
                    if let Some(length) = (mp3::EncoderTrim { frames, ..t }).length(m.samples_per_frame) {
                        end = Some(length as i64);
                        duration = length as f64 / rate;
                    }
                }
            }
            Format::Local(_) | Format::Decoded(_) => unreachable!("packet streams only"),
        }
        let info = StreamInfo {
            codec: stream.codec,
            sample_rate,
            channels,
            duration,
            segments: playlist.segments.len(),
            priming,
        };
        let mut source = Self {
            agent,
            kind: stream.kind,
            info,
            playlist: Arc::new(Mutex::new(playlist)),
            segment_starts,
            format,
            decoder,
            sample_buf: None,
            sample_spec: None,
            premium: None,
            downmix: None,
            fetcher: None,
            pending: VecDeque::new(),
            next_ts: None,
            discard_before: 0,
            end,
            skip_before: i64::MIN,
            next_segment: 0,
            finished: false,
            resign,
            resigned: Arc::default(),
            decode_errors: 0,
            fetch_wait: std::time::Duration::ZERO,
            capture: None,
        };
        if let (Some((cache, track_id)), Some(init)) = (cache, init_raw) {
            let count = source.playlist.lock().unwrap().segments.len();
            if count > 0 && !cache.contains(track_id) {
                let capture = Arc::new(Capture::new(count));
                source.capture = Some(capture.clone());
                let job = CacheJob {
                    cache,
                    track_id,
                    capture,
                    init,
                    agent: source.agent.clone(),
                    playlist: source.playlist.clone(),
                    kind: source.kind,
                    resign: source.resign.clone(),
                    resigned: source.resigned.clone(),
                };
                let _ = std::thread::Builder::new().name("swiftcloud-stream-cache".into()).spawn(move || job.run());
            }
        }
        source.restart_at(0, Vec::new(), None);
        Ok(source)
    }

    /// A plain stream in a format `decoded` reads (FLAC, WAV, AIFF, Ogg Vorbis / Opus, a
    /// progressive MP4): fetched whole (its HLS segments, or its one file in ranges, joined in
    /// order), then decoded from memory. Playback starts when the last byte is in, so these are
    /// for streams with no AAC or MP3 alternative, and capped at 256 MB.
    fn open_whole(
        agent: &ureq::Agent,
        stream: &ResolvedStream,
        duration_hint: f64,
        resign: Option<Resign>,
    ) -> Result<Self> {
        const MAX_BYTES: usize = 256 << 20;
        let playlist = match stream.kind {
            ProtocolKind::Hls => hls::media_playlist(agent, &stream.url)?,
            ProtocolKind::Progressive => hls::progressive_playlist(agent, &stream.url, duration_hint)?,
        };
        let mut bytes = Vec::new();
        if let Some(init) = &playlist.init_url {
            bytes.extend(hls::fetch(agent, init, None)?);
        }
        let count = playlist.segments.len();
        let playlist = Mutex::new(playlist);
        let resigned = AtomicU64::new(0);
        for i in 0..count {
            bytes.extend(fetch_with_resign(agent, &playlist, stream.kind, resign.as_ref(), &resigned, i)?);
            if bytes.len() > MAX_BYTES {
                return Err(Error::Unsupported("a stream over 256 MB".into()));
            }
        }
        Self::from_decoded(DecodedFile::from_bytes(bytes, stream.transcoding.decoded_extension())?)
    }

    /// Plays a file on disk (a finished download, a local track): AAC in MP4
    /// (fragmented or not) or MP3. The decoding below the packets is the streaming
    /// path's, so a download decodes exactly like the stream it came from.
    pub fn open_local(path: &std::path::Path) -> Result<Self> {
        if crate::decoded::sniff(path) {
            return Self::from_decoded(DecodedFile::open(path)?);
        }
        match crate::local::LocalPackets::open(path) {
            Ok(file) => Self::from_packets(file),
            // What the packet reader refuses (ALAC in an MP4, an unusual MP3) may still play.
            Err(e) => DecodedFile::open(path).and_then(Self::from_decoded).map_err(|_| e),
        }
    }

    /// A file decoded by symphonia's own reader (FLAC, WAV, AIFF, ALAC, Ogg Vorbis / Opus).
    pub fn from_decoded(file: DecodedFile) -> Result<Self> {
        let info = StreamInfo {
            codec: StreamCodec::Decoded,
            sample_rate: file.sample_rate,
            channels: file.channels,
            duration: file.duration(),
            segments: 1,
            priming: 0,
        };
        let mut source = Self::local_shell(info, Format::Decoded(Box::new(file)), None, None);
        source.skip_before = i64::MIN;
        Ok(source)
    }

    fn from_packets(file: crate::local::LocalPackets) -> Result<Self> {
        let info = StreamInfo {
            codec: file.codec,
            sample_rate: file.sample_rate,
            channels: file.channels,
            duration: file.duration(),
            segments: 1,
            priming: file.priming,
        };
        let end = file.end;
        let format = Format::Local(file);
        let decoder = make_decoder(&format, info.sample_rate, info.channels)?;
        Ok(Self::local_shell(info, format, end, Some(decoder)))
    }

    /// A source with nothing to fetch: a file on disk.
    fn local_shell(info: StreamInfo, format: Format, end: Option<i64>, decoder: Option<Box<dyn Decoder>>) -> Self {
        Self {
            agent: ureq::AgentBuilder::new().build(),
            kind: ProtocolKind::Progressive,
            info,
            playlist: Arc::new(Mutex::new(MediaPlaylist { init_url: None, segments: Vec::new() })),
            segment_starts: Vec::new(),
            premium: None,
            format,
            decoder,
            sample_buf: None,
            sample_spec: None,
            downmix: None,
            fetcher: None,
            pending: VecDeque::new(),
            next_ts: None,
            discard_before: 0,
            end,
            skip_before: i64::MIN,
            next_segment: 0,
            finished: false,
            resign: None,
            resigned: Arc::default(),
            decode_errors: 0,
            fetch_wait: std::time::Duration::ZERO,
            capture: None,
        }
    }

    pub fn info(&self) -> &StreamInfo {
        &self.info
    }

    /// Times the signed links were renewed (they expired mid-stream).
    pub fn resign_count(&self) -> u64 {
        self.resigned.load(Ordering::Relaxed)
    }

    fn restart_at(&mut self, segment: usize, prefetched: Vec<(usize, Vec<u8>)>, ts: Option<i64>) {
        self.fetcher = Some(Fetcher::spawn(
            self.agent.clone(),
            self.playlist.clone(),
            self.kind,
            self.resign.clone(),
            self.resigned.clone(),
            (segment, prefetched),
            self.capture.clone(),
        ));
        if let Some(d) = &mut self.decoder {
            d.reset();
        }
        self.pending.clear();
        self.next_ts = ts;
        self.next_segment = segment;
        self.finished = false;
        if let Format::Mp3(m) = &mut self.format {
            let offset = self.playlist.lock().unwrap().segments[segment].range.map_or(0, |r| r.0);
            m.splitter.reset(offset);
        }
    }

    /// Next decoded block, or None at the end of the stream. Blocks on the network.
    pub fn next_block(&mut self) -> Result<Option<PcmBlock>> {
        match self.poll(true)? {
            Poll::Block(b) => Ok(Some(b)),
            Poll::End => Ok(None),
            Poll::Pending => unreachable!("blocking poll"),
        }
    }

    /// Like [`next_block`](Self::next_block) but returns `Poll::Pending` instead of
    /// waiting for a segment that hasn't arrived (for a control loop that must stay
    /// responsive).
    pub fn poll_block(&mut self) -> Result<Poll> {
        self.poll(false)
    }

    fn poll(&mut self, blocking: bool) -> Result<Poll> {
        if let Format::Decoded(file) = &mut self.format {
            return Ok(file.next_block()?.map_or(Poll::End, Poll::Block));
        }
        loop {
            let Some(packet) = self.pending.pop_front() else {
                if self.finished {
                    return Ok(Poll::End);
                }
                if !self.refill(blocking)? {
                    return Ok(Poll::Pending);
                }
                continue;
            };
            if packet.ts + i64::from(packet.dur) <= self.skip_before || self.end.is_some_and(|e| packet.ts >= e) {
                continue;
            }
            let Some(decoder) = self.decoder.as_mut() else { return Ok(Poll::End) };
            let decoded = match decoder.decode(&Packet::new_from_slice(
                0,
                packet.ts.max(0) as u64,
                u64::from(packet.dur),
                &packet.data,
            )) {
                Ok(buf) => buf,
                Err(symphonia::core::errors::Error::DecodeError(_)) => {
                    self.decode_errors += 1;
                    continue;
                }
                Err(symphonia::core::errors::Error::ResetRequired) => {
                    decoder.reset();
                    continue;
                }
                Err(e) => return Err(Error::Audio(e.to_string())),
            };
            let spec: SignalSpec = *decoded.spec();
            let channels = spec.channels.count().max(1);
            let frames_needed = decoded.capacity();
            if self.sample_spec != Some(spec)
                || self.sample_buf.as_ref().is_none_or(|b| b.capacity() < frames_needed * channels)
            {
                self.sample_buf = Some(SampleBuffer::new(frames_needed as u64, spec));
                self.sample_spec = Some(spec);
                self.downmix = Downmix::for_layout(Some(spec.channels), channels);
            }
            let sb = self.sample_buf.as_mut().expect("sample buffer");
            sb.copy_interleaved_ref(decoded);
            // The last sample of a stream may be shorter (end trim): keep `dur` frames.
            let mut frames = (sb.samples().len() / channels).min(packet.dur as usize);
            if let Some(end) = self.end {
                frames = frames.min((end - packet.ts) as usize);
            }
            let mut start = packet.ts;
            let mut skip = 0usize;
            if start < self.discard_before {
                skip = ((self.discard_before - start) as usize).min(frames);
                start += skip as i64;
            }
            if skip == frames {
                continue;
            }
            let samples = &sb.samples()[skip * channels..frames * channels];
            return Ok(Poll::Block(match &self.downmix {
                Some(mix) => PcmBlock { start, channels: 2, samples: mix.apply(samples) },
                None => PcmBlock { start, channels, samples: samples.to_vec() },
            }));
        }
    }

    /// Takes the next segment from the fetcher and splits it into packets. False when
    /// not blocking and the segment isn't there yet.
    fn refill(&mut self, blocking: bool) -> Result<bool> {
        if let Format::Local(file) = &mut self.format {
            for _ in 0..32 {
                match file.next_packet()? {
                    Some(p) => self.pending.push_back(RawPacket { ts: p.ts, dur: p.dur, data: p.data }),
                    None => {
                        self.finished = true;
                        break;
                    }
                }
            }
            return Ok(true);
        }
        let fetcher = self.fetcher.as_mut().expect("fetcher");
        let waited = std::time::Instant::now();
        let next = if blocking {
            fetcher.rx.recv().ok()
        } else {
            match fetcher.rx.try_recv() {
                Ok(v) => Some(v),
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(false),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
            }
        };
        self.fetch_wait += waited.elapsed();
        let Some((index, bytes)) = next else {
            self.finished = true;
            return Ok(true);
        };
        let bytes = bytes?;
        debug_assert_eq!(index, self.next_segment);
        self.next_segment = index + 1;
        let last = self.next_segment >= self.info.segments;
        match &mut self.format {
            Format::Aac(init) => {
                let frag = mp4::parse_fragment(&bytes)?;
                let mut ts = match (frag.base_decode_time, self.next_ts) {
                    (Some(t), _) => t as i64 - init.priming as i64,
                    (None, Some(t)) => t,
                    (None, None) => self.segment_starts[index],
                };
                for (data, &dur) in frag.samples(&bytes).zip(&frag.durations) {
                    self.pending.push_back(RawPacket { ts, dur, data: data.to_vec() });
                    ts += i64::from(dur);
                }
                self.next_ts = Some(ts);
            }
            Format::Mp3(m) => {
                m.splitter.push(&bytes);
                let mut ts = self.next_ts.unwrap_or(self.segment_starts[index]);
                while let Some((h, frame, offset)) = m.splitter.next_frame(last) {
                    if let Some((first, len)) = m.cbr {
                        ts = ((offset.saturating_sub(first)) as f64 / len).round() as i64 * i64::from(h.samples)
                            - m.leading;
                    }
                    // A leading Info frame lands before 0 and is dropped with the output.
                    self.pending.push_back(RawPacket { ts, dur: h.samples, data: frame });
                    ts += i64::from(h.samples);
                }
                self.next_ts = Some(ts);
            }
            Format::Local(_) | Format::Decoded(_) => unreachable!("handled above"),
        }
        Ok(true)
    }

    /// Seek; returns the position (seconds) output resumes at. Sample-accurate for
    /// AAC (`tfdt`) and MP3 HLS; progressive MP3 to the frame, assuming CBR.
    pub fn seek(&mut self, seconds: f64) -> Result<f64> {
        let rate = f64::from(self.info.sample_rate);
        let target = (seconds.max(0.0) * rate).round() as i64;
        if let Format::Decoded(file) = &mut self.format {
            return file.seek(seconds);
        }
        let preroll = match &self.format {
            Format::Local(f) if f.preroll_frames.is_some() => f.preroll_frames.unwrap_or_default(),
            _ => PREROLL_PACKETS * self.packet_frames(),
        };
        if let Format::Local(file) = &mut self.format {
            file.seek_frame(target - preroll);
            if let Some(d) = &mut self.decoder {
                d.reset();
            }
            self.pending.clear();
            self.finished = false;
            self.discard_before = target;
            self.skip_before = target - preroll;
            return Ok(target as f64 / rate);
        }
        let n = self.info.segments;
        let estimate = |t: i64| self.segment_starts.iter().rposition(|&s| s <= t).unwrap_or(0);
        let mut k = estimate(target);
        let mut start = self.segment_starts[k];
        let mut probed: Vec<(usize, Vec<u8>)> = Vec::new();
        if let Format::Aac(init) = &self.format {
            // Walk to the segment that really contains the target (tfdt is exact,
            // #EXTINF drifts).
            let priming = init.priming as i64;
            for _ in 0..8 {
                let bytes = match probed.iter().find(|(i, _)| *i == k) {
                    Some((_, b)) => b.clone(),
                    None => {
                        let b = self.fetch_segment(k)?;
                        probed.push((k, b.clone()));
                        b
                    }
                };
                let frag = mp4::parse_fragment(&bytes)?;
                let Some(base) = frag.base_decode_time else { break };
                let (s, e) = (base as i64 - priming, base as i64 - priming + frag.total_duration() as i64);
                start = s;
                if target < s && k > 0 {
                    k -= 1;
                } else if target >= e && k + 1 < n {
                    k += 1;
                } else {
                    break;
                }
            }
        }
        // Step back a segment when the decoder preroll reaches into it.
        let first = if target - start < preroll && k > 0 { k - 1 } else { k };
        probed.retain(|(i, _)| *i >= first);
        probed.sort_by_key(|(i, _)| *i);
        // Only a contiguous run from `first` can be handed to the fetcher.
        let mut run = Vec::new();
        for (i, b) in probed {
            if i == first + run.len() {
                run.push((i, b));
            }
        }
        self.restart_at(first, run, None);
        self.discard_before = target;
        self.skip_before = target - preroll;
        Ok(target as f64 / rate)
    }

    fn packet_frames(&self) -> i64 {
        match self.format {
            Format::Aac(_) => 1024,
            Format::Mp3(ref m) => i64::from(m.samples_per_frame),
            Format::Local(ref f) => f.packet_frames(),
            Format::Decoded(_) => 0,
        }
    }

    fn fetch_segment(&self, index: usize) -> Result<Vec<u8>> {
        let bytes =
            fetch_with_resign(&self.agent, &self.playlist, self.kind, self.resign.as_ref(), &self.resigned, index)?;
        let bytes = match &self.premium {
            Some(session) => crate::clearaudio::decrypt_segment(&bytes, &session.key, None)?,
            None => bytes,
        };
        if let Some(c) = &self.capture {
            c.put(index, &bytes);
        }
        Ok(bytes)
    }
}

fn make_decoder(format: &Format, sample_rate: u32, channels: usize) -> Result<Box<dyn Decoder>> {
    make_decoder_opts(format, sample_rate, channels, false)
}

/// `prefer_ext`: decode with the engine's full AAC decoder (`aac_ext`) even for
/// plain LC streams — premium-delivery frames can carry elements symphonia's
/// decoder doesn't (coupling channel elements).
fn make_decoder_opts(format: &Format, sample_rate: u32, channels: usize, prefer_ext: bool) -> Result<Box<dyn Decoder>> {
    let mut params = CodecParameters::new();
    let layout = if channels == 1 { Channels::FRONT_LEFT } else { Channels::FRONT_LEFT | Channels::FRONT_RIGHT };
    params.with_sample_rate(sample_rate).with_channels(layout);
    match format {
        Format::Aac(init) => {
            if prefer_ext {
                return Ok(Box::new(AacExtDecoder::with_first_unit(&init.audio_specific_config, None)?));
            }
            params.for_codec(CODEC_TYPE_AAC).with_extra_data(init.audio_specific_config.clone().into_boxed_slice());
        }
        Format::Mp3 { .. } => {
            params.for_codec(CODEC_TYPE_MP3);
        }
        Format::Decoded(_) => unreachable!("decodes itself"),
        Format::Local(f) => match &f.audio_specific_config {
            // HE-AAC, surround, Main/LTP: not symphonia's.
            Some(asc) if aac_ext::inspect(asc).is_some() => {
                return Ok(Box::new(AacExtDecoder::with_first_unit(asc, f.header_packet.clone())?));
            }
            Some(asc) => {
                params.for_codec(CODEC_TYPE_AAC).with_extra_data(asc.clone().into_boxed_slice());
            }
            None => {
                params.for_codec(CODEC_TYPE_MP3);
            }
        },
    }
    symphonia::default::get_codecs()
        .make(&params, &DecoderOptions::default())
        .map_err(|e| Error::Audio(format!("decoder: {e}")))
}

/// Fetch one segment; on an expired link re-sign the stream, refresh the segment
/// URLs and retry once.
fn fetch_with_resign(
    agent: &ureq::Agent,
    playlist: &Mutex<MediaPlaylist>,
    kind: ProtocolKind,
    resign: Option<&Resign>,
    resigned: &AtomicU64,
    index: usize,
) -> Result<Vec<u8>> {
    let seg = playlist.lock().unwrap().segments[index].clone();
    match hls::fetch(agent, &seg.url, seg.range) {
        Err(Error::Expired) if resign.is_some() => {
            let url = resign.expect("resign")()?;
            resigned.fetch_add(1, Ordering::Relaxed);
            let fresh = match kind {
                ProtocolKind::Hls => hls::media_playlist(agent, &url)?,
                ProtocolKind::Progressive => {
                    let mut p = playlist.lock().unwrap().clone();
                    p.segments.iter_mut().for_each(|s| s.url = url.clone());
                    p
                }
            };
            let seg = {
                let mut current = playlist.lock().unwrap();
                if fresh.segments.len() != current.segments.len() {
                    return Err(Error::Malformed("re-signed playlist changed".into()));
                }
                current.segments = fresh.segments;
                current.segments[index].clone()
            };
            hls::fetch(agent, &seg.url, seg.range)
        }
        other => other,
    }
}

/// Fetches segments in order on a worker thread, a few ahead of the decoder.
struct Fetcher {
    rx: Receiver<(usize, Result<Vec<u8>>)>,
    cancel: Arc<AtomicBool>,
}

impl Fetcher {
    /// Segments fetched ahead of the one being decoded (~10 s each for HLS).
    const AHEAD: usize = 2;

    /// `from`: the first segment to fetch, and consecutive ones already in hand.
    fn spawn(
        agent: ureq::Agent,
        playlist: Arc<Mutex<MediaPlaylist>>,
        kind: ProtocolKind,
        resign: Option<Resign>,
        resigned: Arc<AtomicU64>,
        from: (usize, Vec<(usize, Vec<u8>)>),
        capture: Option<Arc<Capture>>,
    ) -> Self {
        let (start, prefetched) = from;
        let (tx, rx) = sync_channel(Self::AHEAD);
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        std::thread::Builder::new()
            .name("swiftcloud-fetch".into())
            .spawn(move || {
                let count = playlist.lock().unwrap().segments.len();
                let mut ready = prefetched.into_iter().peekable();
                for i in start..count {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let result = match ready.next_if(|(j, _)| *j == i) {
                        Some((_, bytes)) => Ok(bytes),
                        // Already fetched for the stream cache.
                        None => match capture.as_ref().and_then(|c| c.get(i)) {
                            Some(bytes) => Ok(bytes.to_vec()),
                            None => fetch_with_resign(&agent, &playlist, kind, resign.as_ref(), &resigned, i),
                        },
                    };
                    let failed = result.is_err();
                    if let (Some(c), Ok(bytes)) = (&capture, &result) {
                        c.put(i, bytes);
                    }
                    // The receiver is gone after a seek/stop: just end.
                    if tx.send((i, result)).is_err() || failed {
                        return;
                    }
                }
            })
            .expect("spawn fetch thread");
        Self { rx, cancel }
    }
}

impl Drop for Fetcher {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Resolves `track` and opens its stream, wired to re-sign through `resolver` when the
/// signed links expire mid-play. A track the resolver knows on disk (a download, a
/// local file) plays from there instead.
pub fn open_track(resolver: &Arc<crate::stream::StreamResolver>, track: &crate::model::Track) -> Result<HlsSource> {
    open_track_with(resolver, track, None)
}

/// Opens a track known only by id ([`StreamResolver::track_for_playback`]). A download that
/// won't open (damaged file) still streams when SoundCloud has the track.
pub fn open_by_id(resolver: &Arc<crate::stream::StreamResolver>, id: i64) -> (crate::model::Track, Result<HlsSource>) {
    let on_disk = resolver.local_track(id).is_none() && resolver.local_file(id).is_some();
    let track = match resolver.track_for_playback(id) {
        Ok(t) => t,
        Err(e) => return (crate::model::Track::id_only(id), Err(e)),
    };
    let opened = open_track(resolver, &track);
    if on_disk && opened.is_err() {
        if let Ok(page) = resolver.client().track(id) {
            let streamed = open_track(resolver, &page);
            if streamed.is_ok() {
                return (page, streamed);
            }
        }
    }
    (track, opened)
}

/// [`open_track`] with a specific transcoding instead of the preferred one.
pub fn open_track_with(
    resolver: &Arc<crate::stream::StreamResolver>,
    track: &crate::model::Track,
    transcoding: Option<crate::model::Transcoding>,
) -> Result<HlsSource> {
    let cache = resolver.stream_cache().filter(|_| transcoding.is_none());
    if transcoding.is_none() {
        if let Some(path) = resolver.local_file(track.id) {
            match HlsSource::open_local(&path) {
                Ok(source) => return Ok(source),
                // An unreadable file falls back to the stream when there is one.
                Err(e) if !track.transcodings.iter().any(|t| t.is_plain()) => return Err(e),
                Err(_) => {}
            }
        }
        // Played before: from the stream cache, with no network (even when the track has
        // been taken down since). A copy that won't open is dropped and fetched again.
        if let Some(cache) = &cache {
            if let Some(path) = cache.cached_file(track.id) {
                match HlsSource::open_local(&path) {
                    Ok(source) => return Ok(source),
                    Err(_) => cache.remove(track.id),
                }
            }
        }
    }
    let stream = match &transcoding {
        Some(t) => resolver.sign(track, t.clone())?,
        None => resolver.stream(track)?,
    };
    // Premium-delivery tracks: standardize in-process (resolve → grant → fetch →
    // per-sample decrypt), keep the plain file in the stream cache, and play it
    // through the engine's own MP4 reader — like a local file.
    if stream.url.starts_with(&crate::media_gate::base()) {
        let profile = resolver.effective_relay_profile();
        let audio =
            crate::clearaudio::standardize(resolver.client(), track, &crate::clearaudio::Profile((*profile).clone()))?;
        if let Some(cache) = &cache {
            use std::io::Write;
            cache
                .store(track.id, |f| f.write_all(&audio.bytes))
                .map_err(|e| crate::error::Error::Audio(e.to_string()))?;
            let path = cache.path(track.id);
            return HlsSource::open_local(&path);
        }
        let dir = std::env::temp_dir().join(format!("swiftcloud-clearaudio-{}", track.id));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("audio.m4a");
        std::fs::write(&path, &audio.bytes).map_err(|e| crate::error::Error::Audio(e.to_string()))?;
        return HlsSource::open_local(&path);
    }
    let (r, t) = (resolver.clone(), track.clone());
    let resign: Resign = Arc::new(move || match &transcoding {
        Some(tc) => Ok(r.sign(&t, tc.clone())?.url),
        None => {
            r.invalidate(t.id);
            Ok(r.stream(&t)?.url)
        }
    });
    let agent = resolver.client().agent().clone();
    let keep = cache.filter(|_| crate::stream_cache::StreamCache::can_cache(track)).map(|c| (c, track.id));
    HlsSource::open_cached(agent, &stream, track.stream_duration_ms as f64 / 1000.0, Some(resign), keep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    /// Tiny HTTP server: `/old/*` answers 403 (expired signature), `/new/playlist.m3u8`
    /// a playlist of `/new/` segments, `/new/<n>` the segment bytes.
    fn serve() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                while let Ok(n) = reader.read_line(&mut String::new()) {
                    if n <= 2 {
                        break;
                    }
                }
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (status, body) = if path.starts_with("/old/") {
                    ("403 Forbidden", String::new())
                } else if path == "/new/playlist.m3u8" {
                    ("200 OK", "#EXTM3U\n#EXTINF:10,\n0\n#EXTINF:10,\n1\n#EXT-X-ENDLIST\n".to_string())
                } else {
                    ("200 OK", format!("segment {}", path.trim_start_matches("/new/")))
                };
                let mut out = stream;
                let _ = write!(
                    out,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        base
    }

    #[test]
    fn expired_links_are_resigned() {
        let base = serve();
        let agent = ureq::AgentBuilder::new().build();
        let seg = |p: &str| hls::SegmentRef { url: format!("{base}/old/{p}"), duration: 10.0, range: None };
        let playlist = Mutex::new(MediaPlaylist { init_url: None, segments: vec![seg("0"), seg("1")] });
        let calls = Arc::new(AtomicU64::new(0));
        let counter = calls.clone();
        let new_url = format!("{base}/new/playlist.m3u8");
        let resign: Resign = Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
            Ok(new_url.clone())
        });
        let resigned = AtomicU64::new(0);
        let bytes = fetch_with_resign(&agent, &playlist, ProtocolKind::Hls, Some(&resign), &resigned, 1).unwrap();
        assert_eq!(bytes, b"segment 1");
        assert_eq!((calls.load(Ordering::Relaxed), resigned.load(Ordering::Relaxed)), (1, 1));
        // The refreshed URLs stick: the next segment needs no new signature.
        let bytes = fetch_with_resign(&agent, &playlist, ProtocolKind::Hls, Some(&resign), &resigned, 0).unwrap();
        assert_eq!(bytes, b"segment 0");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        // Without a resigner an expired link is reported as such.
        let stale = Mutex::new(MediaPlaylist { init_url: None, segments: vec![seg("0")] });
        assert!(matches!(
            fetch_with_resign(&agent, &stale, ProtocolKind::Hls, None, &resigned, 0),
            Err(Error::Expired)
        ));
    }
}
