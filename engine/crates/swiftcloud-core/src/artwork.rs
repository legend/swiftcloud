//! Cover and avatar images (CoreKit `ImageCache`): the bytes of an image URL, from memory,
//! from the cache folder, or fetched once and kept.
//!
//! Cached like the Mac app: one file per URL, named `SHA256(url).<ext>` (the URL's own
//! extension, `jpg` when it has none) in the artwork cache folder
//! (`~/Library/Caches/NativeCloud/artwork`) and registered in the `artwork_cache` table, so
//! either app finds the other's files. Up to 300 images stay in memory (least recently used
//! out first). The request carries neither the session token nor the client id: image
//! hosts are plain CDNs. Decoding and resizing belong to the front end (the Mac app's
//! `ArtworkLoader`); this is only the bytes.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::api::ApiClient;
use crate::cache::CacheStore;
use crate::hash::sha256_hex;

/// Images kept in memory (`ImageCache.memoryLimit`).
pub const MEMORY_LIMIT: usize = 300;

/// The most one image may weigh (a banner is a few MB; anything bigger is not an image
/// worth keeping).
const MAX_BYTES: u64 = 32 << 20;

#[derive(Default)]
struct Memory {
    images: HashMap<String, Arc<Vec<u8>>>,
    /// Least recently used first.
    order: Vec<String>,
}

impl Memory {
    fn get(&mut self, url: &str) -> Option<Arc<Vec<u8>>> {
        let hit = self.images.get(url)?.clone();
        self.order.retain(|u| u != url);
        self.order.push(url.to_string());
        Some(hit)
    }

    fn put(&mut self, url: &str, data: Arc<Vec<u8>>) {
        if self.images.insert(url.to_string(), data).is_some() {
            self.order.retain(|u| u != url);
        }
        self.order.push(url.to_string());
        while self.order.len() > MEMORY_LIMIT {
            let evicted = self.order.remove(0);
            self.images.remove(&evicted);
        }
    }
}

pub struct ImageCache {
    client: Arc<ApiClient>,
    store: Arc<CacheStore>,
    dir: PathBuf,
    network: bool,
    memory: Mutex<Memory>,
}

impl ImageCache {
    /// `dir`: where the image files go (the Mac app's is `~/Library/Caches/NativeCloud/artwork`).
    pub fn new(client: Arc<ApiClient>, store: Arc<CacheStore>, dir: PathBuf) -> Self {
        Self { client, store, dir, network: true, memory: Mutex::new(Memory::default()) }
    }

    /// Without the network, only images already on disk are found.
    pub fn with_network(mut self, network: bool) -> Self {
        self.network = network;
        self
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `ImageCache.diskPath(for:in:)`: `SHA256(url)` plus the URL's extension (`jpg` when
    /// it has none), lowercased.
    pub fn disk_path(url: &str, dir: &Path) -> PathBuf {
        let ext = url::Url::parse(url)
            .ok()
            .and_then(|u| {
                let last = u.path_segments()?.next_back()?.to_string();
                let (_, ext) = last.rsplit_once('.')?;
                (!ext.is_empty()).then(|| ext.to_lowercase())
            })
            .unwrap_or_else(|| "jpg".to_string());
        dir.join(format!("{}.{ext}", sha256_hex(url.as_bytes())))
    }

    /// The file holding `url` when it is on disk: the one this cache would write, else the
    /// one the table says (another machine's folder, an older layout).
    pub fn cached_path(&self, url: &str) -> Option<PathBuf> {
        let own = Self::disk_path(url, &self.dir);
        if own.is_file() {
            return Some(own);
        }
        let registered = PathBuf::from(self.store.artwork_path(url).ok()??);
        registered.is_file().then_some(registered)
    }

    /// What is at hand (memory, then the disk), without the network.
    pub fn cached(&self, url: &str) -> Option<Arc<Vec<u8>>> {
        if let Some(hit) = self.memory.lock().unwrap().get(url) {
            return Some(hit);
        }
        let bytes = Arc::new(std::fs::read(self.cached_path(url)?).ok()?);
        self.memory.lock().unwrap().put(url, bytes.clone());
        Some(bytes)
    }

    /// The image's bytes: cached, else fetched and written to the cache folder (None when
    /// the fetch fails, or the network is off).
    pub fn data(&self, url: &str) -> Option<Arc<Vec<u8>>> {
        if let Some(hit) = self.cached(url) {
            return Some(hit);
        }
        if !self.network {
            return None;
        }
        let resp = self.client.agent().get(url).call().ok()?;
        let mut body = Vec::new();
        resp.into_reader().take(MAX_BYTES).read_to_end(&mut body).ok()?;
        if body.is_empty() {
            return None;
        }
        // Failing to write the cache only costs the next fetch.
        if std::fs::create_dir_all(&self.dir).is_ok() {
            let path = Self::disk_path(url, &self.dir);
            if std::fs::write(&path, &body).is_ok() {
                let _ = self.store.set_artwork_path(path.to_str(), url);
            }
        }
        let bytes = Arc::new(body);
        self.memory.lock().unwrap().put(url, bytes.clone());
        Some(bytes)
    }

    /// The image as a file on disk (fetched when it isn't there yet).
    pub fn local_path(&self, url: &str) -> Option<PathBuf> {
        self.cached_path(url).or_else(|| {
            self.data(url)?;
            self.cached_path(url)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http::{MockServer, Reply};

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("swiftcloud-art-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn cache(server: &MockServer, dir: &Path, store: Arc<CacheStore>) -> ImageCache {
        let client = Arc::new(ApiClient::new(Some("secret-token".into())).with_base_url(server.base()));
        ImageCache::new(client, store, dir.to_path_buf())
    }

    fn image_server() -> MockServer {
        let server = MockServer::start();
        server.on("GET", "img/a-large.jpg", |_| Reply {
            status: 200,
            headers: vec![("Content-Type".into(), "image/jpeg".into())],
            body: b"JPEGBYTES".to_vec(),
        });
        server.on("GET", "img/b", |_| Reply { status: 200, headers: vec![], body: b"NOEXT".to_vec() });
        server.on("GET", "img/gone.png", |_| Reply::status_json(404, serde_json::json!({})));
        server
    }

    #[test]
    fn files_are_named_like_the_mac_apps() {
        let dir = Path::new("/c/artwork");
        let sha = |u: &str| sha256_hex(u.as_bytes());
        let u = "https://i1.sndcdn.com/artworks-1-t300x300.JPG";
        assert_eq!(ImageCache::disk_path(u, dir), dir.join(format!("{}.jpg", sha(u))));
        let png = "https://i1.sndcdn.com/avatars-9-t120x120.png?x=1";
        assert_eq!(ImageCache::disk_path(png, dir), dir.join(format!("{}.png", sha(png))));
        // No extension (or not a URL): jpg.
        let none = "https://x.example/img/b";
        assert_eq!(ImageCache::disk_path(none, dir), dir.join(format!("{}.jpg", sha(none))));
        assert_eq!(ImageCache::disk_path("nonsense", dir), dir.join(format!("{}.jpg", sha("nonsense"))));
    }

    #[test]
    fn fetched_once_then_served_from_memory_and_disk() {
        let server = image_server();
        let dir = temp_dir("fetch");
        let store = Arc::new(CacheStore::open_in_memory().unwrap());
        let images = cache(&server, &dir, store.clone());
        let url = server.url("img/a-large.jpg");
        assert!(images.cached(&url).is_none());
        assert!(images.cached_path(&url).is_none());
        assert_eq!(images.data(&url).unwrap().as_slice(), b"JPEGBYTES");
        assert_eq!(images.data(&url).unwrap().as_slice(), b"JPEGBYTES");
        assert_eq!(server.count("GET", "img/a-large.jpg"), 1);
        // The token never goes to the image host, and no client id is added.
        let req = &server.requests()[0];
        assert_eq!(req.header("authorization"), None);
        assert_eq!(req.q("client_id"), None);

        // The Mac app's file name, registered in the table.
        let path = ImageCache::disk_path(&url, &dir);
        assert_eq!(std::fs::read(&path).unwrap(), b"JPEGBYTES");
        assert_eq!(store.artwork_path(&url).unwrap().as_deref(), path.to_str());
        assert_eq!(images.cached_path(&url), Some(path.clone()));

        // A new cache on the same folder (a restart): the file, no request.
        let again = cache(&server, &dir, store);
        assert_eq!(again.data(&url).unwrap().as_slice(), b"JPEGBYTES");
        assert_eq!(server.count("GET", "img/a-large.jpg"), 1);
        assert_eq!(again.local_path(&url), Some(path));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_the_table_names_in_another_folder_is_found() {
        let server = image_server();
        let (mine, theirs) = (temp_dir("mine"), temp_dir("theirs"));
        std::fs::create_dir_all(&theirs).unwrap();
        let store = Arc::new(CacheStore::open_in_memory().unwrap());
        let url = server.url("img/a-large.jpg");
        let file = theirs.join("old-name.jpg");
        std::fs::write(&file, b"THEIRS").unwrap();
        store.set_artwork_path(file.to_str(), &url).unwrap();
        let images = cache(&server, &mine, store);
        assert_eq!(images.data(&url).unwrap().as_slice(), b"THEIRS");
        assert_eq!(server.count("GET", "img/a-large.jpg"), 0);
        assert!(!mine.exists(), "nothing written");
        let _ = std::fs::remove_dir_all(theirs);
    }

    #[test]
    fn failures_and_the_network_switch() {
        let server = image_server();
        let dir = temp_dir("fail");
        let store = Arc::new(CacheStore::open_in_memory().unwrap());
        let images = cache(&server, &dir, store.clone());
        let gone = server.url("img/gone.png");
        assert!(images.data(&gone).is_none());
        assert!(images.cached_path(&gone).is_none());
        assert_eq!(store.artwork_path(&gone).unwrap(), None);
        assert!(!dir.exists(), "no folder for nothing");
        // Offline: only what is on disk.
        let offline = cache(&server, &dir, store.clone()).with_network(false);
        let url = server.url("img/a-large.jpg");
        assert!(offline.data(&url).is_none());
        assert_eq!(server.count("GET", "img/a-large.jpg"), 0);
        assert!(images.data(&url).is_some());
        assert!(offline.data(&url).is_some(), "now on disk");
        // An extensionless URL is a jpg file.
        let b = server.url("img/b");
        assert_eq!(images.data(&b).unwrap().as_slice(), b"NOEXT");
        assert_eq!(images.cached_path(&b).unwrap().extension().unwrap(), "jpg");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn memory_keeps_the_most_recent_300() {
        let mut m = Memory::default();
        for i in 0..MEMORY_LIMIT {
            m.put(&format!("u{i}"), Arc::new(vec![]));
        }
        assert!(m.get("u0").is_some(), "touched: now the newest");
        m.put("extra", Arc::new(vec![]));
        assert_eq!(m.images.len(), MEMORY_LIMIT);
        assert!(m.get("u1").is_none(), "the least recently used went");
        assert!(m.get("u0").is_some() && m.get("extra").is_some());
    }
}
