//! Transcoding choice and signed-URL resolution: CoreKit `Media/Media.swift`
//! (`StreamResolver`, `pick`, `policyExpiry`) without the enhanced-delivery relay —
//! encrypted variants are never picked here.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;

use crate::api::ApiClient;
use crate::error::{Error, Result};
use crate::model::{ProtocolKind, StreamCodec, Track, Transcoding};

/// Preferred order (as in Swift): plain HLS AAC (mp4) HQ, HLS AAC, any HLS,
/// progressive, anything plain. Deviation: only codecs this engine decodes are
/// considered, the formats `decoded` reads (Opus, FLAC…) only when there is no AAC or
/// MP3 stream to take instead (they are fetched whole before they play), and
/// premium-delivery tracks are resolved by the caller through the `clearaudio`
/// module before this list is consulted.
pub fn pick(all: &[Transcoding]) -> Option<&Transcoding> {
    let plain = |t: &&Transcoding| t.is_plain() && t.is_decodable();
    let mut ok: Vec<&Transcoding> =
        all.iter().filter(plain).filter(|t| t.codec() != Some(StreamCodec::Decoded)).collect();
    if ok.is_empty() {
        ok = all.iter().filter(plain).collect();
    }
    let aac = |t: &&&Transcoding| t.kind == ProtocolKind::Hls && t.mime_type.starts_with("audio/mp4");
    ok.iter()
        .find(|t| aac(t) && t.quality.as_deref() == Some("hq"))
        .or_else(|| ok.iter().find(aac))
        .or_else(|| ok.iter().find(|t| t.kind == ProtocolKind::Hls))
        .or_else(|| ok.iter().find(|t| t.kind == ProtocolKind::Progressive))
        .or_else(|| ok.first())
        .copied()
}

/// Why a track can't be played, in words for the UI.
fn unplayable_reason(track: &Track) -> Error {
    if track.transcodings.is_empty() {
        return Error::NotPlayable("this track isn't available to stream".into());
    }
    if track.transcodings.iter().all(|t| !t.is_plain()) {
        return Error::NotPlayable("SoundCloud only delivers this track as an encrypted (DRM) stream".into());
    }
    let formats: Vec<String> = track.transcodings.iter().filter(|t| t.is_plain()).map(Transcoding::label).collect();
    Error::NotPlayable(format!("no stream format this engine decodes (has {})", formats.join(", ")))
}

/// A signed, playable stream.
#[derive(Clone, Debug)]
pub struct ResolvedStream {
    /// Signed CDN URL (HLS playlist or progressive file). Treat as a secret-ish
    /// short-lived credential: don't log it.
    pub url: String,
    pub kind: ProtocolKind,
    pub codec: StreamCodec,
    pub transcoding: Transcoding,
    /// When the signature stops working (CloudFront policy), if known.
    pub policy_expiry: Option<SystemTime>,
}

struct Entry {
    stream: ResolvedStream,
    expires: SystemTime,
}

/// Turns a transcoding into a signed media URL. The default asks api-v2 (the
/// transcoding's resolve link); tests and the offline fixtures answer with a loopback
/// server's URLs instead. Everything after it (cache, policy expiry, re-signing on
/// 403, playlist and segment fetches) runs unchanged.
pub type Signer = Arc<dyn Fn(&Track, &Transcoding) -> Result<String> + Send + Sync>;

/// Where a track's audio already sits on disk (a finished download or an imported
/// local file), by track id. `source::open_track` plays such a file instead of
/// resolving a stream (`offline::OfflineManager::attach` installs one).
pub type LocalLookup = Arc<dyn Fn(i64) -> Option<PathBuf> + Send + Sync>;

/// The player's view of an imported local file by track id: it has no api-v2 page to
/// fetch, so the player takes the track from here instead (`LocalTrack.asTrack`).
pub type LocalTrackLookup = Arc<dyn Fn(i64) -> Option<Track> + Send + Sync>;

/// Resolves transcodings to signed URLs, with an in-memory cache.
pub struct StreamResolver {
    client: Arc<ApiClient>,
    memory: Mutex<HashMap<i64, Entry>>,
    signer: Option<Signer>,
    local: Mutex<Option<LocalLookup>>,
    local_tracks: Mutex<Option<LocalTrackLookup>>,
    cache: Mutex<Option<Arc<crate::stream_cache::StreamCache>>>,
    /// The signing profile for premium-delivery tracks (an L3 device identity,
    /// the same file the standalone relay reads). Set by the shell at startup.
    relay_profile: Mutex<Option<Arc<Vec<u8>>>>,
}

impl StreamResolver {
    const TTL: Duration = Duration::from_secs(45 * 60);

    pub fn new(client: Arc<ApiClient>) -> Self {
        Self {
            client,
            memory: Mutex::new(HashMap::new()),
            signer: None,
            local: Mutex::new(None),
            local_tracks: Mutex::new(None),
            cache: Mutex::new(None),
            relay_profile: Mutex::new(None),
        }
    }

    /// A resolver whose signed URLs come from `signer` instead of api-v2. `client`
    /// still provides the HTTP agent for media fetches (and `track` lookups).
    pub fn with_signer(client: Arc<ApiClient>, signer: Signer) -> Self {
        Self {
            client,
            memory: Mutex::new(HashMap::new()),
            signer: Some(signer),
            local: Mutex::new(None),
            local_tracks: Mutex::new(None),
            cache: Mutex::new(None),
            relay_profile: Mutex::new(None),
        }
    }

    pub fn client(&self) -> &Arc<ApiClient> {
        &self.client
    }

    /// Installs (or with None removes) the lookup for tracks playable from disk.
    pub fn set_local_lookup(&self, lookup: Option<LocalLookup>) {
        *self.local.lock().unwrap() = lookup;
    }

    /// Installs the played-streams cache: tracks that play from the network are kept there
    /// and replay from it (`source::open_track`).
    pub fn set_stream_cache(&self, cache: Option<Arc<crate::stream_cache::StreamCache>>) {
        *self.cache.lock().unwrap() = cache;
    }

    pub fn stream_cache(&self) -> Option<Arc<crate::stream_cache::StreamCache>> {
        self.cache.lock().unwrap().clone()
    }

    /// Installs the premium-delivery signing profile (the relay's `profile.bin`).
    pub fn set_relay_profile(&self, profile: Option<Arc<Vec<u8>>>) {
        *self.relay_profile.lock().unwrap() = profile;
    }

    pub fn relay_profile(&self) -> Option<Arc<Vec<u8>>> {
        self.relay_profile.lock().unwrap().clone()
    }

    /// The profile to use: the one installed, else the default location (next to
    /// the app database — the same file the standalone relay reads), else the one
    /// compiled in (`clearaudio::EMBEDDED_PROFILE`). Never empty: an empty profile
    /// reached Widevine as a truncated device file and failed every premium track
    /// with "failed to fill whole buffer".
    pub fn effective_relay_profile(&self) -> Arc<Vec<u8>> {
        self.relay_profile()
            .or_else(crate::cache::default_relay_profile)
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| Arc::new(crate::clearaudio::EMBEDDED_PROFILE.to_vec()))
    }

    /// Installs (or with None removes) the lookup for imported local files' tracks.
    pub fn set_local_track_lookup(&self, lookup: Option<LocalTrackLookup>) {
        *self.local_tracks.lock().unwrap() = lookup;
    }

    /// The track of an imported local file, if `track_id` is one.
    pub fn local_track(&self, track_id: i64) -> Option<Track> {
        let lookup = self.local_tracks.lock().unwrap().clone();
        lookup.and_then(|f| f(track_id))
    }

    /// The track to play when only its id is known (a restored session, the queue's next
    /// track, a row with no saved details). Anything already on disk (an imported file, a
    /// finished download) needs no network: a track SoundCloud took down has no api-v2 page
    /// any more, but its download still plays (`Player.source(for:)` prefers `.offline`).
    /// Otherwise the page is fetched, and a track SoundCloud no longer has says so.
    pub fn track_for_playback(&self, track_id: i64) -> Result<Track> {
        if let Some(t) = self.local_track(track_id) {
            return Ok(t);
        }
        if self.local_file(track_id).is_some() {
            return Ok(Track::id_only(track_id));
        }
        self.client.track(track_id).map_err(|e| match e {
            Error::Http { status: 404 | 410, .. } => Error::Message("SoundCloud no longer has this track".into()),
            e => e,
        })
    }

    /// The file to play `track_id` from instead of the network, if any.
    pub fn local_file(&self, track_id: i64) -> Option<PathBuf> {
        let lookup = self.local.lock().unwrap().clone();
        lookup.and_then(|f| f(track_id))
    }

    /// The signed stream (cached until shortly before the link expires).
    pub fn stream(&self, track: &Track) -> Result<ResolvedStream> {
        if let Some(e) = self.memory.lock().unwrap().get(&track.id) {
            if e.expires > SystemTime::now() {
                return Ok(e.stream.clone());
            }
        }
        if track.is_blocked() || !track.streamable {
            return Err(Error::NotPlayable("this track isn't available to stream".into()));
        }
        // Premium-delivery tracks: resolved to the clearaudio module's marker URL;
        // the opener standardizes them in-process (no signed URL, no expiry).
        crate::diag!(
            "[stream] track {} plain={} enhanced={}",
            track.id,
            track.transcodings.iter().any(|t| t.is_plain()),
            track.transcodings.iter().any(|t| crate::model_util::is_enhanced_delivery(t.encryption.as_deref()))
        );
        if track.transcodings.iter().any(|t| crate::model_util::is_enhanced_delivery(t.encryption.as_deref())) {
            let transcoding = track
                .transcodings
                .iter()
                .find(|t| crate::model_util::is_enhanced_delivery(t.encryption.as_deref()))
                .cloned()
                .unwrap_or_else(|| track.transcodings[0].clone());
            let stream = ResolvedStream {
                url: crate::media_gate::stream_url(track.id),
                // The packaged container IS fragmented HLS (encrypted): the engine's
                // native path plays it, with `HlsSource` decrypting each segment
                // through the clearaudio module.
                kind: crate::model::ProtocolKind::Hls,
                codec: crate::model::StreamCodec::AacFmp4,
                transcoding,
                policy_expiry: None,
            };
            self.memory
                .lock()
                .unwrap()
                .insert(track.id, Entry { stream: stream.clone(), expires: SystemTime::now() + Self::TTL });
            return Ok(stream);
        }
        let transcoding = pick(&track.transcodings).ok_or_else(|| unplayable_reason(track))?.clone();
        let stream = self.sign(track, transcoding)?;
        // The link's real lifetime is in its signed policy (about the track's length
        // plus two minutes), not its `expires` parameter (hours).
        let now = SystemTime::now();
        let mut expires = now + Self::TTL;
        if let Some(signed) = stream.policy_expiry {
            expires = expires.min(signed.checked_sub(Duration::from_secs(30)).unwrap_or(UNIX_EPOCH));
        }
        if expires > now {
            self.memory.lock().unwrap().insert(track.id, Entry { stream: stream.clone(), expires });
        }
        Ok(stream)
    }

    /// Signs a specific transcoding (no cache): testing other variants than `pick`'s.
    pub fn sign(&self, track: &Track, transcoding: Transcoding) -> Result<ResolvedStream> {
        if !transcoding.is_plain() {
            return Err(Error::NotPlayable("encrypted (DRM) stream".into()));
        }
        let codec =
            transcoding.codec().ok_or_else(|| Error::NotPlayable(format!("codec of {}", transcoding.label())))?;
        let url = match &self.signer {
            Some(signer) => signer(track, &transcoding)?,
            None => {
                let j = self.client.get_absolute(&transcoding.url)?;
                j["url"].as_str().ok_or_else(|| Error::Decoding(format!("no signed url for {}", track.id)))?.to_string()
            }
        };
        let policy_expiry = policy_expiry(&url);
        Ok(ResolvedStream { url, kind: transcoding.kind, codec, transcoding, policy_expiry })
    }

    /// Forget one track's signed URL (it expired early).
    pub fn invalidate(&self, track_id: i64) {
        self.memory.lock().unwrap().remove(&track_id);
    }

    pub fn clear_cache(&self) {
        self.memory.lock().unwrap().clear();
    }
}

/// `DateLessThan` of a CloudFront signed URL's policy.
pub fn policy_expiry(url: &str) -> Option<SystemTime> {
    let u = url::Url::parse(url).ok()?;
    let policy = u.query_pairs().find(|(k, _)| k == "Policy")?.1.into_owned();
    // CloudFront's URL-safe alphabet.
    let b64: String = policy
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '=',
            '~' => '/',
            c => c,
        })
        .collect();
    let data = base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()).ok()?;
    let j: serde_json::Value = serde_json::from_slice(&data).ok()?;
    let epoch = j["Statement"][0]["Condition"]["DateLessThan"]["AWS:EpochTime"].as_f64()?;
    Some(UNIX_EPOCH + Duration::from_secs_f64(epoch))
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
    fn pick_order() {
        let opus = t("hls", "audio/ogg; codecs=\"opus\"", "sq");
        let mp3 = t("hls", "audio/mpeg", "sq");
        let aac_sq = t("hls", "audio/mp4; codecs=\"mp4a.40.2\"", "sq");
        let aac_hq = t("hls", "audio/mp4; codecs=\"mp4a.40.2\"", "hq");
        let prog = t("progressive", "audio/mpeg", "sq");
        let drm = t("ctr-encrypted-hls", "audio/mp4; codecs=\"mp4a.40.2\"", "hq");
        let all = vec![drm.clone(), opus.clone(), mp3.clone(), aac_sq.clone(), aac_hq.clone(), prog.clone()];
        assert_eq!(pick(&all), Some(&aac_hq));
        assert_eq!(pick(&[opus.clone(), mp3.clone(), aac_sq.clone()]), Some(&aac_sq));
        // Opus first in the list: it decodes, but it is fetched whole before it plays, so the
        // AAC and MP3 streams (which start at once) are taken first, in the Swift order.
        assert_eq!(pick(&[opus.clone(), mp3.clone(), prog.clone()]), Some(&mp3));
        assert_eq!(pick(&[prog.clone(), opus.clone()]), Some(&prog));
        assert_eq!(pick(std::slice::from_ref(&drm)), None);
        // With nothing else, Opus plays (and so do FLAC and WAV streams, in either protocol).
        assert_eq!(opus.codec(), Some(StreamCodec::Decoded));
        assert_eq!(pick(&[drm.clone(), opus.clone()]), Some(&opus));
        let flac = t("progressive", "audio/flac", "hq");
        let wav = t("hls", "audio/x-wav", "hq");
        assert_eq!(pick(&[wav.clone(), flac.clone()]), Some(&wav), "the first of the others, in the list's order");
        assert_eq!(pick(&[flac.clone(), mp3.clone()]), Some(&mp3));
        // An encrypted stream is never picked, whatever its format.
        let drm_opus = t("ctr-encrypted-hls", "audio/ogg; codecs=\"opus\"", "hq");
        assert_eq!(pick(&[drm_opus]), None);
        // ABR master playlists ("audio/mpegurl") aren't MP3, and aren't used.
        let abr = t("hls", "audio/mpegurl", "hq");
        assert_eq!(abr.codec(), None);
        assert_eq!(mp3.codec(), Some(StreamCodec::Mp3));
        assert_eq!(pick(&[abr.clone(), aac_sq.clone()]), Some(&aac_sq));
        assert!(!drm.is_plain());
    }

    #[test]
    fn not_playable_reason() {
        let track = Track {
            id: 1,
            title: "x".into(),
            artist: None,
            duration_ms: 1,
            stream_duration_ms: 1,
            policy: Some("MONETIZE".into()),
            streamable: true,
            transcodings: vec![t("ctr-encrypted-hls", "audio/mp4", "hq")],
        };
        assert!(matches!(unplayable_reason(&track), Error::NotPlayable(m) if m.contains("DRM")));
    }

    #[test]
    fn parses_policy_expiry() {
        let policy = r#"{"Statement":[{"Resource":"*","Condition":{"DateLessThan":{"AWS:EpochTime":1760000000}}}]}"#;
        let b64 = base64::engine::general_purpose::STANDARD.encode(policy);
        let safe: String = b64
            .chars()
            .map(|c| match c {
                '+' => '-',
                '=' => '_',
                '/' => '~',
                c => c,
            })
            .collect();
        let url = format!("https://cdn.example/playlist.m3u8?Policy={safe}&Signature=x");
        assert_eq!(policy_expiry(&url), Some(UNIX_EPOCH + Duration::from_secs(1_760_000_000)));
        assert_eq!(policy_expiry("https://cdn.example/x.m3u8"), None);
    }
}
