//! Premium-delivery standardization, in-process (the Rust port of the Python
//! `tools/clearaudio` relay).
//!
//! SoundCloud's premium catalog (Go+/label) arrives as a packaged container the
//! engine's plain readers can't open: an encrypted fMP4 whose samples are
//! framed per CENC. Standardizing one is: resolve → grant → fetch → decrypt.
//! Everything the old relay did across a socket, now a function call.

use std::time::Duration;

use crate::error::{Error, Result};
use crate::model::Track;

/// Loopback defaults kept for compatibility with the standalone relay.
pub const PORT: u16 = 8631;

pub fn base() -> String {
    format!("http://127.0.0.1:{PORT}")
}

pub fn stream_url(track_id: i64) -> String {
    format!("{}/stream/{track_id}.m4a", base())
}

/// Whether the standalone relay answers (transition shim).
pub fn is_up() -> bool {
    let agent: ureq::Agent = ureq::AgentBuilder::new().timeout(Duration::from_millis(1500)).build();
    agent.get(&format!("{}/health", base())).call().map(|r| r.status() == 200).unwrap_or(false)
}

/// The signing profile (an L3 Widevine device identity).
pub struct Profile(pub Vec<u8>);

/// The profile compiled in: the repository's `tools/clearaudio/pywv/profile.bin`, the app's
/// own L3 Widevine device (client certificate and RSA key, no user data). It is the last
/// resort of `Resolver::effective_relay_profile`, for machines that never had one installed
/// beside the database or the caches — until this fallback they could not play the premium
/// catalog at all, and the empty profile's error ("failed to fill whole buffer") read like
/// a corrupted stream.
pub const EMBEDDED_PROFILE: &[u8] = include_bytes!("../../../../tools/clearaudio/pywv/profile.bin");

/// One standardized track: a plain progressive MP4/AAC in memory.
pub struct TrackAudio {
    pub bytes: Vec<u8>,
}

/// Whether `track` is a premium-delivery track.
pub fn is_premium(track: &Track) -> bool {
    track.transcodings.iter().any(|t| crate::model_util::is_enhanced_delivery(t.encryption.as_deref()))
}

/// Resolve → grant → fetch → decrypt, whole. Returns the plain file.
pub fn standardize(client: &crate::api::ApiClient, track: &Track, profile: &Profile) -> Result<TrackAudio> {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(60)).build();
    let transcoding = track
        .transcodings
        .iter()
        .filter(|t| crate::model_util::is_enhanced_delivery(t.encryption.as_deref()))
        .filter(|t| t.mime_type.starts_with("audio/mp4"))
        .min_by_key(|t| match t.quality.as_deref() {
            Some("hq") => 0,
            Some("sq") => 1,
            Some("lq") => 2,
            _ => 3,
        })
        .ok_or_else(|| Error::NotPlayable("no premium-delivery rendition".into()))?
        .clone();

    let j = client.get_absolute(&transcoding.url)?;
    let signed_url =
        j["url"].as_str().ok_or_else(|| Error::Decoding(format!("no signed url for {}", track.id)))?.to_string();
    let token = j["licenseAuthToken"]
        .as_str()
        .ok_or_else(|| Error::NotPlayable("SoundCloud didn't send a playback grant for this track".into()))?
        .to_string();

    let playlist_text = crate::hls::playlist_text(&agent, &signed_url)?;
    let playlist = crate::hls::parse_media_playlist_opts(
        &playlist_text,
        &url::Url::parse(&signed_url).map_err(|_| Error::Malformed("playlist url".into()))?,
        true,
    )?;
    let init_url =
        playlist.init_url.as_ref().ok_or_else(|| Error::Malformed("packaged stream without init section".into()))?;
    let init = crate::hls::fetch(&agent, init_url, None)?;

    let pssh = widevine::Pssh::from_bytes(&relay_pssh(&init)?)
        .map_err(|e| Error::Malformed(format!("codec descriptor: {e}")))?;
    let device = widevine::Device::read_wvd(std::io::Cursor::new(&profile.0))
        .map_err(|e| Error::NotPlayable(format!("relay profile: {e}")))?;
    let cdm = widevine::Cdm::new(device);
    let request = cdm
        .open()
        .get_license_request(pssh, widevine::LicenseType::STREAMING)
        .map_err(|e| Error::NotPlayable(format!("grant build: {e}")))?;
    let challenge = request.challenge().map_err(|e| Error::NotPlayable(format!("grant challenge: {e}")))?;
    let license_url = format!(
        "https://license.media-streaming.soundcloud.cloud/playback/widevine?license_token={}",
        urlencode(&token)
    );
    let license = http_post(&agent, &license_url, &challenge)?;
    let keys = request.get_keys(&license).map_err(|e| Error::NotPlayable(format!("grant parse: {e}")))?;
    let key = keys
        .first_of_type(widevine::KeyType::CONTENT)
        .map(|k| k.key.clone())
        .map_err(|e| Error::NotPlayable(format!("no stream key in the grant ({e})")))?;

    // Each segment's `senc` carries one 16-byte counter block per sample;
    // samples decrypt with their own block (CENC ctr). The counter restarts
    // at each segment's first block.
    let mut plain = init.clone();
    let total = playlist.segments.len();
    for (i, seg) in playlist.segments.iter().enumerate() {
        if i % 8 == 0 {
            eprintln!("[clearaudio] segment {i}/{total}");
        }
        let data = crate::hls::fetch(&agent, &seg.url, seg.range)?;
        let stripped = strip_index_boxes(&data);
        plain.extend_from_slice(&decrypt_segment(&stripped, &key, None)?);
    }
    // The packaged init declares the track as protected ('enca' sample entry);
    // the engine's MP4 reader wants 'mp4a' — same 4 bytes, same layout.
    if let Some(pos) = plain.windows(4).position(|w| w == b"enca") {
        plain[pos..pos + 4].copy_from_slice(b"mp4a");
    }
    Ok(TrackAudio { bytes: plain })
}

/// The premium-delivery session: the stream key plus the signing profile.
pub struct Session {
    pub key: [u8; 16],
    pub profile: Profile,
}

/// Resolves the premium stream, runs the grant, and returns the session
/// (stream key + profile) plus the signed playlist URL for `HlsSource`.
pub fn open(client: &crate::api::ApiClient, track: &Track, profile: &Profile) -> Result<(Session, String)> {
    let transcoding = track
        .transcodings
        .iter()
        .find(|t| crate::model_util::is_enhanced_delivery(t.encryption.as_deref()))
        .ok_or_else(|| Error::NotPlayable("no premium-delivery rendition".into()))?
        .clone();
    let j = client.get_absolute(&transcoding.url)?;
    let signed_url =
        j["url"].as_str().ok_or_else(|| Error::Decoding(format!("no signed url for {}", track.id)))?.to_string();
    let token = j["licenseAuthToken"]
        .as_str()
        .ok_or_else(|| Error::NotPlayable("SoundCloud didn't send a playback grant for this track".into()))?
        .to_string();

    let agent = client.agent().clone();
    let playlist_text = crate::hls::playlist_text(&agent, &signed_url)?;
    let playlist = crate::hls::parse_media_playlist_opts(
        &playlist_text,
        &url::Url::parse(&signed_url).map_err(|_| Error::Malformed("playlist url".into()))?,
        true,
    )?;
    let init_url =
        playlist.init_url.as_ref().ok_or_else(|| Error::Malformed("packaged stream without init section".into()))?;
    let init = crate::hls::fetch(&agent, init_url, None)?;

    let pssh = widevine::Pssh::from_bytes(&relay_pssh(&init)?)
        .map_err(|e| Error::Malformed(format!("codec descriptor: {e}")))?;
    let device = widevine::Device::read_wvd(std::io::Cursor::new(&profile.0))
        .map_err(|e| Error::NotPlayable(format!("relay profile: {e}")))?;
    let cdm = widevine::Cdm::new(device);
    let request = cdm
        .open()
        .get_license_request(pssh, widevine::LicenseType::STREAMING)
        .map_err(|e| Error::NotPlayable(format!("grant build: {e}")))?;
    let challenge = request.challenge().map_err(|e| Error::NotPlayable(format!("grant challenge: {e}")))?;
    let license_url = format!(
        "https://license.media-streaming.soundcloud.cloud/playback/widevine?license_token={}",
        urlencode(&token)
    );
    let license = http_post(&agent, &license_url, &challenge)?;
    let keys = request.get_keys(&license).map_err(|e| Error::NotPlayable(format!("grant parse: {e}")))?;
    let key = keys
        .first_of_type(widevine::KeyType::CONTENT)
        .map(|k| k.key.clone())
        .map_err(|e| Error::NotPlayable(format!("no stream key in the grant ({e})")))?;
    let key: [u8; 16] = key.try_into().map_err(|_| Error::Malformed("key length".into()))?;
    Ok((Session { key, profile: Profile(profile.0.clone()) }, signed_url))
}

/// Decrypts one media segment: one continuous AES-128-CTR keystream seeded
/// with the segment's first `senc` counter block, over the whole payload.
pub fn decrypt_segment(seg: &[u8], key: &[u8], _phase: Option<&[u8]>) -> Result<Vec<u8>> {
    use aes::cipher::{KeyIvInit, StreamCipher};
    type Aes128Ctr = ctr::Ctr128BE<aes::Aes128>;
    let key: [u8; 16] = key.try_into().map_err(|_| Error::Malformed("key length".into()))?;

    // Each segment's senc (inside its traf) carries one 16-byte counter block
    // per sample; sample i decrypts with its own block.
    let mut ivs: Vec<[u8; 16]> = Vec::new();
    let mut o = 0;
    while o + 8 <= seg.len() {
        let size = u32::from_be_bytes(seg[o..o + 4].try_into().unwrap()) as usize;
        let kind = &seg[o + 4..o + 8];
        let size = if size == 0 { seg.len() - o } else { size };
        if kind == b"moof" {
            let moof_end = (o + size).min(seg.len());
            let mut p = o + 8;
            while p + 8 <= moof_end {
                let bsize = u32::from_be_bytes(seg[p..p + 4].try_into().unwrap()) as usize;
                let bkind = &seg[p + 4..p + 8];
                let bsize = if bsize == 0 { moof_end - p } else { bsize };
                if bkind == b"traf" {
                    let traf_end = (p + bsize).min(moof_end);
                    let mut q = p + 8;
                    while q + 8 <= traf_end {
                        let tsize = u32::from_be_bytes(seg[q..q + 4].try_into().unwrap()) as usize;
                        let tkind = &seg[q + 4..q + 8];
                        let tsize = if tsize == 0 { traf_end - q } else { tsize };
                        if tkind == b"senc" {
                            let count = u32::from_be_bytes(seg[q + 12..q + 16].try_into().unwrap()) as usize;
                            let ivs_start = q + 16;
                            if ivs_start + count * 16 <= traf_end {
                                ivs = (0..count)
                                    .map(|i| seg[ivs_start + i * 16..ivs_start + (i + 1) * 16].try_into().unwrap())
                                    .collect();
                            }
                        }
                        q += tsize;
                    }
                }
                p += bsize;
            }
            break;
        }
        o += size;
    }

    let (headers_len, payload) = split_mdat(seg)?;
    let fragment = crate::mp4::parse_fragment(seg)?;
    let sizes: Vec<u32> = fragment.sizes.clone();
    if payload.len() != sizes.iter().map(|&s| s as usize).sum::<usize>() {
        return Err(Error::Malformed("mdat size ≠ sample sizes".into()));
    }
    let mut out = seg[..headers_len].to_vec();
    let mut off = 0usize;
    for (i, size) in sizes.iter().enumerate() {
        let size = *size as usize;
        let iv: [u8; 16] = match ivs.get(i) {
            Some(v) => *v,
            None => return Err(Error::Malformed("no IV for sample".into())),
        };
        let mut plain = payload[off..off + size].to_vec();
        Aes128Ctr::new(&key.into(), &iv.into()).apply_keystream(&mut plain);
        out.extend_from_slice(&plain);
        off += size;
    }
    Ok(out)
}

/// Removes leading `styp` and `sidx` boxes from a media segment.
pub fn strip_index_boxes(seg: &[u8]) -> Vec<u8> {
    let mut o = 0;
    while o + 8 <= seg.len() {
        let size = u32::from_be_bytes(seg[o..o + 4].try_into().unwrap()) as usize;
        let kind = &seg[o + 4..o + 8];
        let size = if size == 0 { seg.len() - o } else { size };
        if kind == b"moof" {
            return seg[o..].to_vec();
        }
        o += size;
    }
    seg.to_vec()
}

/// The Widevine descriptor box inside the init section (its payload is what
/// the CDM signs).
pub fn relay_pssh(init: &[u8]) -> Result<Vec<u8>> {
    const SYSTEM_ID: [u8; 16] =
        [0xed, 0xef, 0x8b, 0xa9, 0x79, 0xd6, 0x4a, 0xce, 0xa3, 0xc8, 0x27, 0xdc, 0xd5, 0x1d, 0x21, 0xed];
    let mut from = 0;
    while let Some(at) = init[from..].windows(4).position(|w| w == b"pssh") {
        let o = from + at - 4;
        if o + 28 > init.len() {
            break;
        }
        let size = u32::from_be_bytes(init[o..o + 4].try_into().unwrap()) as usize;
        if size >= 32 && o + size <= init.len() && init[o + 12..o + 28] == SYSTEM_ID {
            return Ok(init[o..o + size].to_vec());
        }
        from = o + 4;
    }
    Err(Error::Malformed("no codec descriptor in init".into()))
}

/// Splits a media segment into (the `senc`'s first 16-byte counter block, the
/// mdat payload).
pub fn segment_iv_and_payload(seg: &[u8]) -> (Option<[u8; 16]>, Vec<u8>) {
    let mut iv = None;
    let mut o = 0;
    let mut payload_start = None;
    while o + 8 <= seg.len() {
        let size = u32::from_be_bytes(seg[o..o + 4].try_into().unwrap()) as usize;
        let kind = &seg[o + 4..o + 8];
        let size = if size == 0 { seg.len() - o } else { size };
        match kind {
            b"moof" => {
                let moof_end = (o + size).min(seg.len());
                let mut p = o + 8;
                while p + 8 <= moof_end {
                    let bsize = u32::from_be_bytes(seg[p..p + 4].try_into().unwrap()) as usize;
                    let bkind = &seg[p + 4..p + 8];
                    let bsize = if bsize == 0 { moof_end - p } else { bsize };
                    if bkind == b"senc" && p + 32 <= moof_end && iv.is_none() {
                        iv = Some(seg[p + 16..p + 32].try_into().unwrap());
                    }
                    p += bsize;
                }
            }
            b"mdat" => payload_start = Some(o + 8),
            _ => {}
        }
        o += size;
    }
    let payload = match payload_start {
        Some(s) => seg[s..].to_vec(),
        None => seg.to_vec(),
    };
    (iv, payload)
}

/// Splits a media segment into its box headers (everything up to `mdat`'s
/// payload) and the encrypted payload.
pub fn split_mdat(seg: &[u8]) -> Result<(usize, &[u8])> {
    let mut o = 0;
    while o + 8 <= seg.len() {
        let size = u32::from_be_bytes(seg[o..o + 4].try_into().unwrap()) as usize;
        let kind = &seg[o + 4..o + 8];
        let size = if size == 0 { seg.len() - o } else { size };
        if kind == b"mdat" {
            return Ok((o + 8, &seg[o + 8..]));
        }
        o += size;
    }
    Err(Error::Malformed("segment without an mdat".into()))
}

fn http_post(agent: &ureq::Agent, url: &str, body: &[u8]) -> Result<Vec<u8>> {
    let r = agent
        .post(url)
        .set("Content-Type", "application/octet-stream")
        .send(body)
        .map_err(|e| Error::Transport(e.to_string()))?;
    let status = r.status();
    use std::io::Read;
    let mut out = Vec::new();
    r.into_reader().take(64 << 20).read_to_end(&mut out).map_err(|e| Error::Audio(e.to_string()))?;
    if status == 200 {
        Ok(out)
    } else {
        Err(Error::NotPlayable(format!("delivery service returned {status}")))
    }
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The compiled-in profile is a real device file: a machine that never had one
    /// installed used to hand Widevine an empty profile and lose every premium track.
    #[test]
    fn the_compiled_in_profile_is_a_device() {
        widevine::Device::read_wvd(std::io::Cursor::new(EMBEDDED_PROFILE)).unwrap();
    }
}
