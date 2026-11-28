//! Loopback HTTP server standing in for api-v2, api.soundcloud.com, the auth broker
//! and soundcloud.com in tests (the container can't reach SoundCloud, and the tests
//! must not touch a real account anyway). Routes answer with JSON shaped like
//! `docs/ENDPOINTS.md` / CoreKit's DTOs; every request is recorded so tests can assert
//! the exact method, path, query and body the engine sent.
//!
//! HTTP/1.1 with `Connection: close` only: enough for ureq, nothing more.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use serde_json::Value;

/// A request as the server saw it.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    /// Path without the query, still percent-encoded.
    pub path: String,
    pub query: Vec<(String, String)>,
    /// Header names lowercased.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Recorded {
    pub fn q(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    /// `"PUT /playlists/x"`: compact form for sequence assertions.
    pub fn line(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

#[derive(Clone, Debug)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(v: Value) -> Self {
        Self::status_json(200, v)
    }

    pub fn status_json(status: u16, v: Value) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: serde_json::to_vec(&v).unwrap(),
        }
    }

    pub fn text(status: u16, body: &str) -> Self {
        Self { status, headers: vec![("Content-Type".into(), "text/html".into())], body: body.as_bytes().to_vec() }
    }

    pub fn empty(status: u16) -> Self {
        Self { status, headers: Vec::new(), body: Vec::new() }
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

type Handler = Box<dyn FnMut(&Recorded) -> Reply + Send>;

struct Route {
    method: String,
    path: String,
    prefix: bool,
    handler: Handler,
}

type Guard = Box<dyn FnMut(&Recorded) -> Option<Reply> + Send>;

#[derive(Default)]
struct State {
    routes: Vec<Route>,
    /// Asked first, in order: the first `Some` is the answer (a request the route table never
    /// sees, e.g. "this token is expired").
    guards: Vec<Guard>,
    log: Vec<Recorded>,
}

pub struct MockServer {
    base: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MockServer {
    pub fn start() -> Self {
        Self::start_at(0)
    }

    /// On a fixed loopback port (0: any), so a restarted server is found again at the same
    /// address.
    pub fn start_at(port: u16) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let state = state.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                for conn in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(conn) = conn else { continue };
                    let state = state.clone();
                    std::thread::spawn(move || serve(conn, &state));
                }
            })
        };
        Self { base: format!("http://{addr}/"), state, stop, thread: Some(thread) }
    }

    /// `http://127.0.0.1:<port>/`
    pub fn base(&self) -> &str {
        &self.base
    }

    /// Absolute URL for a path on this server.
    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path.trim_start_matches('/'))
    }

    /// Answer `method path` (exact path match, query ignored). Routes registered later
    /// win, so a test can override a default.
    pub fn on(&self, method: &str, path: &str, handler: impl FnMut(&Recorded) -> Reply + Send + 'static) {
        self.add(method, path, false, Box::new(handler));
    }

    /// Answer every path starting with `prefix` (stateful fakes keyed by id).
    pub fn on_prefix(&self, method: &str, prefix: &str, handler: impl FnMut(&Recorded) -> Reply + Send + 'static) {
        self.add(method, prefix, true, Box::new(handler));
    }

    fn add(&self, method: &str, path: &str, prefix: bool, handler: Handler) {
        self.state.lock().unwrap().routes.push(Route {
            method: method.to_string(),
            path: format!("/{}", path.trim_start_matches('/')),
            prefix,
            handler,
        });
    }

    /// Answer some requests before the routes do: `f` returns the reply, or None to let
    /// the route table answer.
    pub fn guard(&self, f: impl FnMut(&Recorded) -> Option<Reply> + Send + 'static) {
        self.state.lock().unwrap().guards.push(Box::new(f));
    }

    /// Always the same JSON.
    pub fn json(&self, method: &str, path: &str, v: Value) {
        self.on(method, path, move |_| Reply::json(v.clone()));
    }

    /// Answers in turn, repeating the last one.
    pub fn sequence(&self, method: &str, path: &str, replies: Vec<Reply>) {
        let mut i = 0;
        self.on(method, path, move |_| {
            let r = replies[i.min(replies.len() - 1)].clone();
            i += 1;
            r
        });
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.state.lock().unwrap().log.clone()
    }

    /// Requests other than GETs (the writes), in order.
    pub fn writes(&self) -> Vec<Recorded> {
        self.requests().into_iter().filter(|r| r.method != "GET").collect()
    }

    pub fn count(&self, method: &str, path: &str) -> usize {
        let path = format!("/{}", path.trim_start_matches('/'));
        self.requests().iter().filter(|r| r.method == method && r.path == path).count()
    }

    pub fn clear_log(&self) {
        self.state.lock().unwrap().log.clear();
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop.
        let _ = TcpStream::connect(self.base.trim_start_matches("http://").trim_end_matches('/'));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn serve(conn: TcpStream, state: &Mutex<State>) {
    let Ok(read_half) = conn.try_clone() else { return };
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let len: usize = headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0; len];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let rec = Recorded {
        method,
        path: path.to_string(),
        query: url::form_urlencoded::parse(query.as_bytes()).into_owned().collect(),
        headers,
        body,
    };
    let reply = {
        let mut st = state.lock().unwrap();
        st.log.push(rec.clone());
        let guarded = st.guards.iter_mut().find_map(|g| g(&rec));
        match guarded {
            Some(reply) => reply,
            None => {
                let found = st.routes.iter_mut().rev().find(|r| {
                    r.method == rec.method && if r.prefix { rec.path.starts_with(&r.path) } else { r.path == rec.path }
                });
                match found {
                    Some(route) => (route.handler)(&rec),
                    None => Reply::status_json(404, serde_json::json!({"error": "no mock route", "path": rec.path})),
                }
            }
        }
    };
    let mut out = conn;
    let reason = match reply.status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        _ => "Status",
    };
    let mut head =
        format!("HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n", reply.status, reply.body.len());
    for (k, v) in &reply.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = out.write_all(head.as_bytes());
    let _ = out.write_all(&reply.body);
    let _ = out.flush();
}

/// Helpers that build api-v2 shaped objects (fields as in ENDPOINTS.md / DTO.swift).
pub mod shapes {
    use serde_json::{json, Value};

    pub fn user(id: i64, name: &str) -> Value {
        json!({
            "kind": "user", "id": id, "urn": format!("soundcloud:users:{id}"), "username": name,
            "permalink_url": format!("https://soundcloud.com/{}", name.to_lowercase()),
            "avatar_url": format!("https://i1.sndcdn.com/avatars-{id}-large.jpg"),
            "followers_count": 10, "followings_count": 2, "track_count": 3, "playlist_count": 1,
            "verified": false, "city": "", "country_code": "DE"
        })
    }

    pub fn track(id: i64) -> Value {
        json!({
            "kind": "track", "id": id, "urn": format!("soundcloud:tracks:{id}"),
            "title": format!("Track {id}"), "duration": 180000, "full_duration": 180000,
            "policy": "ALLOW", "streamable": true, "genre": "House",
            "artwork_url": format!("https://i1.sndcdn.com/artworks-{id}-large.jpg"),
            "permalink_url": format!("https://soundcloud.com/a/track-{id}"),
            "playback_count": 100, "likes_count": 5, "reposts_count": 1, "comment_count": 0,
            "tag_list": "deep \"late night\" house",
            "created_at": "2024-01-02T03:04:05Z",
            "user_id": 900, "user": user(900, "Artist"),
            "media": {"transcodings": [{
                "url": format!("https://api-v2.soundcloud.com/media/soundcloud:tracks:{id}/x/stream/hls"),
                "preset": "aac_160k", "quality": "sq",
                "format": {"protocol": "hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.2\""}
            }]}
        })
    }

    /// The `{id, kind, policy}` stub api-v2 embeds past the first ~5 playlist tracks.
    pub fn stub(id: i64) -> Value {
        json!({"id": id, "kind": "track", "policy": "ALLOW"})
    }

    /// A playlist with the first 5 tracks hydrated and the rest as stubs, like api-v2.
    pub fn playlist(id: i64, title: &str, owner: i64, ids: &[i64]) -> Value {
        let tracks: Vec<Value> = ids.iter().enumerate().map(|(i, &t)| if i < 5 { track(t) } else { stub(t) }).collect();
        json!({
            "kind": "playlist", "id": id, "urn": format!("soundcloud:playlists:{id}"), "title": title,
            "track_count": ids.len(), "sharing": "public", "is_album": false, "set_type": "",
            "description": null, "user": user(owner, "Me"), "tracks": tracks,
            "permalink_url": format!("https://soundcloud.com/me/sets/{id}"),
        })
    }
}

/// `{ids…}` → track objects for a mocked `GET /tracks?ids=` (unknown ids left out, as
/// api-v2 does for removed tracks).
pub fn tracks_by_ids(req: &Recorded, known: &HashMap<i64, Value>) -> Reply {
    let ids = req.q("ids").unwrap_or("");
    let items: Vec<Value> =
        ids.split(',').filter_map(|s| s.parse::<i64>().ok()).filter_map(|id| known.get(&id).cloned()).collect();
    Reply::json(Value::Array(items))
}
