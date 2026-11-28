//! Track waveforms (CoreKit `WaveformStore`): `track.waveform_url` is a small JSON on
//! `wave.sndcdn.com` (`{"width":1800,"height":140,"samples":[ints]}`); the samples are
//! divided by their maximum and kept 0…1.
//!
//! Cached like the Mac app: one file per URL, named `SHA256(url).json` in the waveform
//! cache folder and holding the normalised samples as a JSON array of floats (what
//! `JSONEncoder` writes for `[Float]`), registered in the `waveforms` table so either app
//! finds the other's files. A file that went missing is fetched again. Samples also stay
//! in memory for the session. The request carries neither the session token nor the
//! client id: the waveform host is a plain CDN.
//!
//! A cache file is found by its name alone too (`SHA256(url).json`), even when the table row
//! that points at it is missing: a waveform the Mac app cached for a track SoundCloud has
//! since taken down must still show.
//!
//! Tracks with no waveform to fetch (a local file, a download whose track has no waveform
//! URL, or one the CDN no longer serves) get one computed from their audio instead:
//! [`from_audio`] decodes the file and keeps the loudness of each stretch of it, 1,800
//! samples like SoundCloud's own. Those are cached too, one file per audio file (path, size
//! and modification time), in the same folder and format.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::api::{read_json, ApiClient};
use crate::cache::CacheStore;
use crate::error::{Error, Result};
use crate::hash::sha256_hex;
use crate::source::HlsSource;

/// `Samples / max`, 0…1 (None when there is nothing to draw).
pub fn normalise(raw: &[f64]) -> Option<Vec<f32>> {
    let max = raw.iter().copied().fold(0.0, f64::max);
    (!raw.is_empty() && max > 0.0).then(|| raw.iter().map(|v| (v.max(0.0) / max) as f32).collect())
}

/// Where the samples are: `waveform_url` is the JSON, but some SoundCloud responses (older
/// clients, some embeds) give the picture next to it, `…_m.png`, with the JSON at the same
/// name. The cache stays keyed by the URL as the track holds it, like the Mac app.
pub fn data_url(url: &str) -> String {
    let (base, query) = url.split_once('?').map_or((url, ""), |(b, q)| (b, q));
    match base.strip_suffix(".png") {
        Some(stem) if base.contains("wave.sndcdn.com") || base.contains("/wave/") => {
            let query = if query.is_empty() { String::new() } else { format!("?{query}") };
            format!("{stem}.json{query}")
        }
        _ => url.to_string(),
    }
}

/// The samples of a waveform JSON body.
pub fn parse(body: &Value) -> Result<Vec<f32>> {
    let raw: Vec<f64> =
        body["samples"].as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
    normalise(&raw).ok_or_else(|| Error::Decoding("empty waveform".into()))
}

/// Samples in a waveform computed from audio (SoundCloud's are 1,800 wide).
pub const AUDIO_SAMPLES: usize = 1800;

/// How the loudness is measured: one value per 20 ms of audio (the RMS of its frames).
const WINDOW_SECONDS: f64 = 0.02;

/// Loudness over time, folded to at most [`AUDIO_SAMPLES`] samples and divided by the
/// loudest: `window_rms` is one value per fixed stretch of audio. A sample is the loudest
/// stretch it covers, so a short loud hit isn't averaged away. None when it is silent.
pub fn fold_loudness(window_rms: &[f32]) -> Option<Vec<f32>> {
    let n = window_rms.len().min(AUDIO_SAMPLES);
    if n == 0 {
        return None;
    }
    let raw: Vec<f64> = (0..n)
        .map(|i| {
            let (lo, hi) =
                (i * window_rms.len() / n, ((i + 1) * window_rms.len() / n).max(i * window_rms.len() / n + 1));
            window_rms[lo..hi.min(window_rms.len())].iter().copied().fold(0.0f32, f32::max) as f64
        })
        .collect();
    normalise(&raw)
}

/// A waveform from the audio of a file on disk (a download or a local track): decoded
/// like playback does, so any format the player plays works. Errors when the file can't be
/// opened or holds no sound.
pub fn from_audio(path: &Path) -> Result<Vec<f32>> {
    let mut source = HlsSource::open_local(path)?;
    let rate = source.info().sample_rate.max(1) as f64;
    let window = ((rate * WINDOW_SECONDS) as i64).max(1);
    // (sum of squares, frames) per window, grown as the audio goes by.
    let mut windows: Vec<(f64, u32)> = Vec::new();
    let mut failed = None;
    loop {
        let block = match source.next_block() {
            Ok(Some(b)) => b,
            Ok(None) => break,
            // A damaged tail still gives a picture of what was read.
            Err(e) => {
                failed = Some(e);
                break;
            }
        };
        let channels = block.channels.max(1);
        for (i, frame) in block.samples.chunks_exact(channels).enumerate() {
            let at = block.start + i as i64;
            if at < 0 {
                continue; // encoder priming, before the first sample
            }
            let w = (at / window) as usize;
            if w >= windows.len() {
                // A corrupt timestamp must not allocate the world.
                if w > 4 * 3600 * 50 {
                    continue;
                }
                windows.resize(w + 1, (0.0, 0));
            }
            let mono = frame.iter().map(|&v| v as f64).sum::<f64>() / channels as f64;
            windows[w].0 += mono * mono;
            windows[w].1 += 1;
        }
    }
    let rms: Vec<f32> =
        windows.iter().map(|&(sum, n)| if n == 0 { 0.0 } else { (sum / n as f64).sqrt() as f32 }).collect();
    fold_loudness(&rms).ok_or_else(|| match failed {
        Some(e) => e,
        None => Error::Decoding("no sound to draw".into()),
    })
}

pub struct WaveformStore {
    client: Arc<ApiClient>,
    store: Arc<CacheStore>,
    dir: PathBuf,
    memory: Mutex<HashMap<String, Arc<Vec<f32>>>>,
}

impl WaveformStore {
    /// `dir`: where the sample files go (the Mac app's is `~/Library/Caches/NativeCloud/waveforms`).
    pub fn new(client: Arc<ApiClient>, store: Arc<CacheStore>, dir: PathBuf) -> Self {
        Self { client, store, dir, memory: Mutex::new(HashMap::new()) }
    }

    /// What is already at hand (memory, then the cache file), without the network.
    pub fn cached(&self, url: &str) -> Option<Vec<f32>> {
        if let Some(m) = self.memory.lock().unwrap().get(url) {
            return Some(m.as_ref().clone());
        }
        // The table row first (it may point anywhere), then the file's own name.
        let registered = self.store.waveform_path(url).ok().flatten();
        let named = self.dir.join(format!("{}.json", sha256_hex(url.as_bytes())));
        let (path, samples) = [registered.map(PathBuf::from), Some(named)]
            .into_iter()
            .flatten()
            .find_map(|p| Some((p.clone(), read_samples(&p)?)))?;
        if self.store.waveform_path(url).ok().flatten().is_none() {
            let _ = self.store.set_waveform_path(path.to_str(), url);
        }
        self.memory.lock().unwrap().insert(url.to_string(), Arc::new(samples.clone()));
        Some(samples)
    }

    /// The waveform of a file's audio: cached, else computed ([`from_audio`]) and cached.
    /// The cache entry belongs to this exact file (path, size and modification time), so a
    /// replaced file is drawn again. Slow the first time (the whole file is decoded): call
    /// it off the UI thread.
    pub fn samples_for_file(&self, path: &Path) -> Result<Vec<f32>> {
        let meta = std::fs::metadata(path).map_err(|e| Error::Decoding(format!("{}: {e}", path.display())))?;
        let modified =
            meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        let key = format!("swiftcloud-audio:{}:{}:{modified}", path.display(), meta.len());
        if let Some(m) = self.memory.lock().unwrap().get(&key) {
            return Ok(m.as_ref().clone());
        }
        let file = self.dir.join(format!("{}.json", sha256_hex(key.as_bytes())));
        let samples = match read_samples(&file) {
            Some(s) => s,
            None => {
                let s = from_audio(path)?;
                if std::fs::create_dir_all(&self.dir).is_ok() {
                    let _ = std::fs::write(&file, serde_json::to_vec(&s).unwrap_or_default());
                }
                s
            }
        };
        self.memory.lock().unwrap().insert(key, Arc::new(samples.clone()));
        Ok(samples)
    }

    /// The samples of `url`: cached, else fetched, normalised and cached.
    pub fn samples(&self, url: &str) -> Result<Vec<f32>> {
        if let Some(s) = self.cached(url) {
            return Ok(s);
        }
        let body = read_json(self.client.agent().get(&data_url(url)).call())?;
        let samples = parse(&body)?;
        // Failing to write the cache only costs the next fetch.
        if std::fs::create_dir_all(&self.dir).is_ok() {
            let path = self.dir.join(format!("{}.json", sha256_hex(url.as_bytes())));
            if std::fs::write(&path, serde_json::to_vec(&samples).unwrap_or_default()).is_ok() {
                let _ = self.store.set_waveform_path(path.to_str(), url);
            }
        }
        self.memory.lock().unwrap().insert(url.to_string(), Arc::new(samples.clone()));
        Ok(samples)
    }
}

/// A cache file: a JSON array of floats, None when missing, unreadable or empty.
fn read_samples(path: &Path) -> Option<Vec<f32>> {
    let samples: Vec<f32> = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (!samples.is_empty()).then_some(samples)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;
    use crate::mock_http::{MockServer, Reply};

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("swiftcloud-wave-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn store(server: &MockServer, dir: &Path) -> (WaveformStore, Arc<CacheStore>) {
        let client = Arc::new(ApiClient::new(Some("secret-token".into())).with_base_url(server.base()));
        let cache = Arc::new(CacheStore::open_in_memory().unwrap());
        (WaveformStore::new(client, cache.clone(), dir.to_path_buf()), cache)
    }

    #[test]
    fn samples_are_divided_by_their_maximum() {
        let s = parse(&json!({"width": 4, "height": 140, "samples": [10, 20, 40, 0]})).unwrap();
        assert_eq!(s, [0.25, 0.5, 1.0, 0.0]);
        assert!(parse(&json!({"samples": []})).is_err());
        assert!(parse(&json!({"samples": [0, 0]})).is_err(), "all-zero is nothing to draw");
        assert!(parse(&json!({})).is_err());
    }

    #[test]
    fn fetched_once_then_cached_on_disk_like_swift() {
        let server = MockServer::start();
        server.json("GET", "wave/a.json", json!({"samples": [5, 10, 2]}));
        let dir = temp_dir("fetch");
        let (waves, cache) = store(&server, &dir);
        let url = server.url("wave/a.json");
        assert_eq!(waves.cached(&url), None);
        assert_eq!(waves.samples(&url).unwrap(), [0.5, 1.0, 0.2]);
        assert_eq!(server.count("GET", "wave/a.json"), 1);
        // The token never goes to the waveform host, and no client id is added.
        let req = &server.requests()[0];
        assert_eq!(req.header("authorization"), None);
        assert_eq!(req.q("client_id"), None);

        // The file is Swift's: `SHA256(url).json`, a plain array of floats, in the table.
        let path = cache.waveform_path(&url).unwrap().expect("registered");
        assert_eq!(PathBuf::from(&path), dir.join(format!("{}.json", sha256_hex(url.as_bytes()))));
        let on_disk: Vec<f32> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(on_disk, [0.5, 1.0, 0.2]);

        // Second ask: memory. A fresh store on the same cache and folder: the file.
        assert_eq!(waves.samples(&url).unwrap(), [0.5, 1.0, 0.2]);
        let (again, _) = store(&server, &dir);
        again.store.set_waveform_path(Some(&path), &url).unwrap();
        assert_eq!(again.samples(&url).unwrap(), [0.5, 1.0, 0.2]);
        assert_eq!(server.count("GET", "wave/a.json"), 1, "never fetched twice");

        // A file the Mac app wrote (Float array, maybe long digits) reads too.
        let theirs = server.url("wave/b.json");
        let file = dir.join("theirs.json");
        std::fs::write(&file, "[0.123456789,1,0.5]").unwrap();
        again.store.set_waveform_path(file.to_str(), &theirs).unwrap();
        assert_eq!(again.samples(&theirs).unwrap().len(), 3);
        assert_eq!(server.count("GET", "wave/b.json"), 0);

        // A cached file that was deleted is fetched again.
        std::fs::remove_file(&path).unwrap();
        let (third, _) = store(&server, &dir);
        third.store.set_waveform_path(Some(&path), &url).unwrap();
        assert_eq!(third.samples(&url).unwrap(), [0.5, 1.0, 0.2]);
        assert_eq!(server.count("GET", "wave/a.json"), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_png_url_is_read_from_its_json() {
        assert_eq!(data_url("https://wave.sndcdn.com/abc_m.png"), "https://wave.sndcdn.com/abc_m.json");
        assert_eq!(data_url("https://wave.sndcdn.com/abc_m.png?x=1"), "https://wave.sndcdn.com/abc_m.json?x=1");
        assert_eq!(data_url("https://wave.sndcdn.com/abc_m.json"), "https://wave.sndcdn.com/abc_m.json");
        assert_eq!(data_url("https://i1.sndcdn.com/art.png"), "https://i1.sndcdn.com/art.png", "only waveforms");

        let server = MockServer::start();
        server.json("GET", "wave/p_m.json", json!({"samples": [1, 2]}));
        let dir = temp_dir("png");
        let (waves, cache) = store(&server, &dir);
        let url = server.url("wave/p_m.png");
        assert_eq!(waves.samples(&url).unwrap(), [0.5, 1.0]);
        assert!(cache.waveform_path(&url).unwrap().is_some(), "cached under the URL the track holds");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn failures_are_errors_and_cache_nothing() {
        let server = MockServer::start();
        server.on("GET", "wave/gone.json", |_| Reply::status_json(404, json!({})));
        server.json("GET", "wave/empty.json", json!({"samples": []}));
        let dir = temp_dir("fail");
        let (waves, cache) = store(&server, &dir);
        for name in ["gone", "empty"] {
            let url = server.url(&format!("wave/{name}.json"));
            assert!(waves.samples(&url).is_err(), "{name}");
            assert_eq!(cache.waveform_path(&url).unwrap(), None);
            assert_eq!(waves.cached(&url), None);
        }
        assert!(!dir.exists(), "no folder for nothing");
    }

    /// A mono 16-bit WAV: `seconds` of a sine at `rate`, `amplitude(t)` loud at second t.
    fn wav(rate: u32, seconds: u32, amplitude: impl Fn(u32) -> f64) -> Vec<u8> {
        let frames = rate * seconds;
        let mut out = Vec::new();
        out.extend(b"RIFF");
        out.extend((36 + frames * 2).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend(1u16.to_le_bytes()); // PCM
        out.extend(1u16.to_le_bytes()); // mono
        out.extend(rate.to_le_bytes());
        out.extend((rate * 2).to_le_bytes());
        out.extend(2u16.to_le_bytes());
        out.extend(16u16.to_le_bytes());
        out.extend(b"data");
        out.extend((frames * 2).to_le_bytes());
        for i in 0..frames {
            let t = i as f64 / rate as f64;
            let v = (t * 440.0 * std::f64::consts::TAU).sin() * amplitude(i / rate);
            out.extend(((v * 32767.0) as i16).to_le_bytes());
        }
        out
    }

    #[test]
    fn loudness_is_folded_to_at_most_1800_samples_and_normalised() {
        assert_eq!(fold_loudness(&[]), None);
        assert_eq!(fold_loudness(&[0.0, 0.0]), None, "silence has nothing to draw");
        assert_eq!(fold_loudness(&[0.1, 0.2, 0.4]).unwrap(), [0.25, 0.5, 1.0], "short ones keep every window");
        let long: Vec<f32> = (0..9000).map(|i| if i == 4500 { 1.0 } else { 0.1 }).collect();
        let folded = fold_loudness(&long).unwrap();
        assert_eq!(folded.len(), AUDIO_SAMPLES);
        assert_eq!(folded.iter().filter(|&&v| v == 1.0).count(), 1, "one loud hit stays one sample");
        assert!((folded[900] - 1.0).abs() < 1e-6, "…at its place");
    }

    #[test]
    fn a_file_with_no_waveform_url_is_drawn_from_its_audio_and_cached() {
        let dir = temp_dir("audio");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("quiet-then-loud.wav");
        std::fs::write(&file, wav(8000, 10, |s| if s < 5 { 0.1 } else { 0.8 })).unwrap();

        let drawn = from_audio(&file).unwrap();
        assert_eq!(drawn.len(), 500, "one sample per 20 ms window of 10 s");
        assert!((drawn.iter().copied().fold(0.0, f32::max) - 1.0).abs() < 1e-6);
        let (first, second) = (&drawn[..240], &drawn[260..]);
        assert!(first.iter().all(|&v| (0.08..0.18).contains(&v)), "the quiet half is low: {:?}", &first[..3]);
        assert!(second.iter().all(|&v| v > 0.9), "the loud half is high");
        assert!(from_audio(&dir.join("missing.wav")).is_err());
        let silent = dir.join("silent.wav");
        std::fs::write(&silent, wav(8000, 1, |_| 0.0)).unwrap();
        assert!(from_audio(&silent).is_err(), "silence is an error, not a flat line");

        // Cached beside the fetched ones, in the same format, by file identity.
        let server = MockServer::start();
        let cache_dir = dir.join("cache");
        let (waves, _) = store(&server, &cache_dir);
        assert_eq!(waves.samples_for_file(&file).unwrap(), drawn);
        let files: Vec<PathBuf> = std::fs::read_dir(&cache_dir).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(files.len(), 1);
        let on_disk: Vec<f32> = serde_json::from_slice(&std::fs::read(&files[0]).unwrap()).unwrap();
        assert_eq!(on_disk, drawn);
        // A second store reads the file rather than decoding again (proved by a marked file).
        std::fs::write(&files[0], "[0.5,1.0]").unwrap();
        let (again, _) = store(&server, &cache_dir);
        assert_eq!(again.samples_for_file(&file).unwrap(), [0.5, 1.0]);
        // A replaced file is a different entry.
        std::fs::write(&file, wav(8000, 2, |_| 0.5)).unwrap();
        assert_eq!(again.samples_for_file(&file).unwrap().len(), 100);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `SWIFTCLOUD_WAVE_AUDIO=/path/to/audio cargo test real_audio -- --ignored --nocapture`: draws
    /// a real file (a download, a local track) and prints its shape.
    #[test]
    #[ignore = "needs SWIFTCLOUD_WAVE_AUDIO"]
    fn real_audio_is_drawn() {
        let path = std::env::var("SWIFTCLOUD_WAVE_AUDIO").expect("SWIFTCLOUD_WAVE_AUDIO");
        let started = std::time::Instant::now();
        let w = from_audio(Path::new(&path)).unwrap();
        let mean = w.iter().sum::<f32>() / w.len() as f32;
        let line: String = w
            .chunks(w.len() / 100 + 1)
            .map(|c| c.iter().sum::<f32>() / c.len() as f32)
            .map(|v| char::from(b" .:-=+*#%@"[((v * 9.0) as usize).min(9)]))
            .collect();
        eprintln!("{} samples, mean {mean:.2}, {:?}\n|{line}|", w.len(), started.elapsed());
    }

    #[test]
    fn a_cache_file_is_found_by_its_name_when_its_row_is_missing() {
        // The Mac app's cache of a track SoundCloud took down: the file is there, the
        // `waveforms` row may not be, and the CDN may not be asked.
        let server = MockServer::start();
        let dir = temp_dir("named");
        let (waves, cache) = store(&server, &dir);
        let url = "https://wave.sndcdn.com/removed_m.json";
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("{}.json", sha256_hex(url.as_bytes())));
        std::fs::write(&file, "[0.25,1,0.5]").unwrap();
        assert_eq!(cache.waveform_path(url).unwrap(), None);
        assert_eq!(waves.samples(url).unwrap(), [0.25, 1.0, 0.5]);
        assert!(server.requests().is_empty(), "no request");
        assert_eq!(cache.waveform_path(url).unwrap().as_deref(), file.to_str(), "and the row is made");
        let _ = std::fs::remove_dir_all(dir);
    }
}
