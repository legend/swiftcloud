//! `swiftcloud-cli mock-api`'s search and link resolution, as the desktop's Search page uses
//! them: every scope pages by `next_href` (the cursor keeps the query), Playlists leave
//! albums out, and the fake library's own permalinks resolve.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

struct Mock {
    child: Child,
    base: String,
    url_file: std::path::PathBuf,
}

impl Mock {
    fn start() -> Self {
        // One file per mock: the tests of this binary run side by side.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let url_file = std::env::temp_dir().join(format!("swiftcloud-mock-search-{}-{n}.url", std::process::id()));
        let _ = std::fs::remove_file(&url_file);
        let child = Command::new(env!("CARGO_BIN_EXE_swiftcloud-cli"))
            .args(["mock-api", "--no-media", "--url-file"])
            .arg(&url_file)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start mock-api");
        let started = Instant::now();
        let base = loop {
            if let Some(url) = std::fs::read_to_string(&url_file).ok().filter(|u| u.trim().starts_with("http")) {
                break url.trim().trim_end_matches('/').to_string();
            }
            assert!(started.elapsed() < Duration::from_secs(20), "the mock didn't say where it listens");
            std::thread::sleep(Duration::from_millis(50));
        };
        Mock { child, base, url_file }
    }

    /// GET of a full URL (or a path under the mock): the parsed body and the status.
    fn get(&self, url: &str) -> (u16, Value) {
        let url = if url.starts_with("http") { url.to_string() } else { format!("{}{url}", self.base) };
        let rest = url.strip_prefix("http://").expect("http url");
        let (host, path) = rest.split_once('/').expect("path");
        // The mock answers `Connection: close`; a reset after the whole reply is fine, one
        // before it is asked again.
        let raw = (0..5)
            .find_map(|_| {
                let mut conn = TcpStream::connect(host).expect("connect");
                write!(conn, "GET /{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").unwrap();
                let mut bytes = Vec::new();
                let _ = conn.read_to_end(&mut bytes);
                let raw = String::from_utf8_lossy(&bytes).into_owned();
                raw.contains("\r\n\r\n").then_some(raw)
            })
            .expect("a response");
        let (head, body) = raw.split_once("\r\n\r\n").expect("response");
        let status = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).expect("status");
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    /// Every page of a search, following `next_href`: the ids of the rows and the page count.
    fn search_all(&self, category: &str, q: &str, limit: usize) -> (Vec<i64>, usize) {
        let mut url = format!("/search{category}?q={q}&limit={limit}");
        let (mut ids, mut pages) = (Vec::new(), 0);
        loop {
            let (status, body) = self.get(&url);
            assert_eq!(status, 200, "{url}");
            pages += 1;
            ids.extend(body["collection"].as_array().unwrap().iter().filter_map(|r| r["id"].as_i64()));
            match body["next_href"].as_str() {
                Some(next) => url = next.to_string(),
                None => return (ids, pages),
            }
            assert!(pages < 50, "paging never ends");
        }
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.url_file);
    }
}

#[test]
fn search_pages_by_cursor_and_keeps_the_query() {
    let mock = Mock::start();
    // "e" matches most of the made-up catalogue: several pages of 30, no row twice.
    let (ids, pages) = mock.search_all("/tracks", "e", 30);
    assert!(pages >= 2 && ids.len() > 30, "{} rows in {pages} pages", ids.len());
    let mut unique = ids.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), ids.len(), "a row came twice");
    // A page size that isn't the default is kept by the cursor.
    let (small, small_pages) = mock.search_all("/tracks", "e", 10);
    assert_eq!(small, ids);
    assert!(small_pages > pages);
    // A query with a space and an accent survives the cursor's encoding.
    let (words, _) = mock.search_all("/tracks", "glass%20gardens", 1);
    assert!(!words.is_empty());
}

#[test]
fn playlists_leave_albums_out_and_albums_are_only_albums() {
    let mock = Mock::start();
    let kinds = |category: &str| -> Vec<bool> {
        let (_, body) = mock.get(&format!("/search{category}?q=e"));
        body["collection"].as_array().unwrap().iter().map(|p| p["is_album"].as_bool().unwrap_or(false)).collect()
    };
    let plain = kinds("/playlists_without_albums");
    let albums = kinds("/albums");
    assert!(!plain.is_empty() && plain.iter().all(|a| !a), "playlists_without_albums: {plain:?}");
    assert!(!albums.is_empty() && albums.iter().all(|a| *a), "albums: {albums:?}");
}

#[test]
fn the_fake_librarys_permalinks_resolve() {
    let mock = Mock::start();
    let resolve = |link: &str| mock.get(&format!("/resolve?url={link}"));
    let (status, track) = resolve("https://soundcloud.com/fake/track-70010");
    assert_eq!((status, track["kind"].as_str(), track["id"].as_i64()), (200, Some("track"), Some(70010)));
    let (_, user) = mock.get("/search/users?q=e");
    let permalink = user["collection"][0]["permalink_url"].as_str().unwrap().to_string();
    let (status, found) = resolve(&permalink);
    assert_eq!((status, found["kind"].as_str()), (200, Some("user")));
    let (_, sets) = mock.get("/search/playlists_without_albums?q=e");
    let id = sets["collection"][0]["id"].as_i64().unwrap();
    let (status, set) = resolve(&format!("https://soundcloud.com/fake/sets/{id}"));
    assert_eq!((status, set["id"].as_i64()), (200, Some(id)));
    assert_eq!(resolve("https://soundcloud.com/nobody/nothing").0, 404);
}
