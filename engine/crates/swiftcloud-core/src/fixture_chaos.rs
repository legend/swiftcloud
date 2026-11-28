//! A misbehaving network between the engine and a [`FixtureServer`]: a loopback
//! proxy that answers some requests with an error status or cuts responses short,
//! by rule. Downloads are tested through it (retries, resume, re-signing) without
//! touching the fixture server itself.
//!
//! Signed URLs are rewritten to `http://<proxy>/<upstream host:port>/<path>`, so
//! playlists' relative segment links stay behind the proxy, and the upstream is
//! whatever server signed the link.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::api::ApiClient;
use crate::error::{Error, Result};
use crate::fixture::FixtureServer;
use crate::model::{Track, Transcoding};
use crate::stream::{Signer, StreamResolver};

/// What to break. Counters run over every request through the proxy.
#[derive(Clone, Debug, Default)]
pub struct ChaosRules {
    /// Every n-th request answers 503 (0: never).
    pub fail_every: u64,
    /// Every n-th request gets half its body, then the connection closes (0: never).
    pub truncate_every: u64,
    /// The next n requests answer `burst_status` (a longer outage).
    pub burst: u64,
    pub burst_status: u16,
}

#[derive(Clone, Debug, Default)]
pub struct ChaosStats {
    pub requests: u64,
    pub failed: u64,
    pub truncated: u64,
}

struct Shared {
    stop: AtomicBool,
    rules: Mutex<ChaosRules>,
    stats: Mutex<ChaosStats>,
}

pub struct ChaosProxy {
    addr: SocketAddr,
    shared: Arc<Shared>,
}

impl ChaosProxy {
    pub fn start() -> Result<Self> {
        let err = |e: std::io::Error| Error::Transport(format!("chaos proxy: {e}"));
        let listener = TcpListener::bind("127.0.0.1:0").map_err(err)?;
        let addr = listener.local_addr().map_err(err)?;
        let shared =
            Arc::new(Shared { stop: AtomicBool::new(false), rules: Mutex::default(), stats: Mutex::default() });
        let accept = shared.clone();
        std::thread::Builder::new()
            .name("swiftcloud-chaos".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    if accept.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(conn) = conn else { continue };
                    let s = accept.clone();
                    let _ = std::thread::Builder::new().name("swiftcloud-chaos-conn".into()).spawn(move || {
                        let _ = relay(&s, conn);
                    });
                }
            })
            .map_err(err)?;
        Ok(Self { addr, shared })
    }

    pub fn set_rules(&self, rules: ChaosRules) {
        *self.shared.rules.lock().unwrap() = rules;
    }

    /// The next `count` requests answer `status`.
    pub fn outage(&self, count: u64, status: u16) {
        let mut r = self.shared.rules.lock().unwrap();
        r.burst = count;
        r.burst_status = status;
    }

    pub fn stats(&self) -> ChaosStats {
        self.shared.stats.lock().unwrap().clone()
    }

    /// `url` (on some loopback server) routed through the proxy.
    pub fn route(&self, url: &str) -> String {
        match url.strip_prefix("http://") {
            Some(rest) => format!("http://{}/{rest}", self.addr),
            None => url.to_string(),
        }
    }

    /// A resolver signing like `server`'s, with every link routed through the proxy.
    pub fn resolver(&self, server: &FixtureServer) -> Arc<StreamResolver> {
        let upstream = server.resolver();
        let addr = self.addr;
        let signer: Signer = Arc::new(move |track: &Track, t: &Transcoding| {
            let url = upstream.sign(track, t.clone())?.url;
            Ok(match url.strip_prefix("http://") {
                Some(rest) => format!("http://{addr}/{rest}"),
                None => url,
            })
        });
        Arc::new(StreamResolver::with_signer(Arc::new(ApiClient::new(None)), signer))
    }
}

impl Drop for ChaosProxy {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
    }
}

enum Fate {
    Pass,
    Fail(u16),
    Truncate,
}

fn relay(shared: &Shared, conn: TcpStream) -> std::io::Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(conn.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut range = None;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 || h.trim().is_empty() {
            break;
        }
        if h.to_ascii_lowercase().starts_with("range:") {
            range = Some(h.trim().to_string());
        }
    }
    let target = line.split_whitespace().nth(1).unwrap_or("/").trim_start_matches('/').to_string();
    let (host, path) = target.split_once('/').unwrap_or((&target, ""));
    let fate = {
        let mut stats = shared.stats.lock().unwrap();
        stats.requests += 1;
        let n = stats.requests;
        let mut rules = shared.rules.lock().unwrap();
        let fate = if rules.burst > 0 {
            rules.burst -= 1;
            Fate::Fail(rules.burst_status)
        } else if rules.fail_every > 0 && n % rules.fail_every == 0 {
            Fate::Fail(503)
        } else if rules.truncate_every > 0 && n % rules.truncate_every == 0 {
            Fate::Truncate
        } else {
            Fate::Pass
        };
        match fate {
            Fate::Fail(_) => stats.failed += 1,
            Fate::Truncate => stats.truncated += 1,
            Fate::Pass => {}
        }
        fate
    };
    let mut out = conn;
    if let Fate::Fail(status) = fate {
        let head = format!("HTTP/1.1 {status} Chaos\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        out.write_all(head.as_bytes())?;
        return out.flush();
    }
    let mut upstream = TcpStream::connect(host)?;
    let mut request = format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    if let Some(r) = range {
        request.push_str(&r);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    upstream.write_all(request.as_bytes())?;
    let mut response = Vec::new();
    upstream.read_to_end(&mut response)?;
    match fate {
        Fate::Truncate => {
            let body_at = response.windows(4).position(|w| w == b"\r\n\r\n").map_or(response.len(), |p| p + 4);
            let keep = body_at + (response.len() - body_at) / 2;
            out.write_all(&response[..keep])?;
        }
        _ => out.write_all(&response)?,
    }
    out.flush()
}
