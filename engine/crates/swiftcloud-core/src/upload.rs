//! Multipart uploads: pictures and tracks. A track can be gigabytes, so files are streamed,
//! with their progress told and a way to stop.

use std::fs::File;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::api::read_json;
use crate::error::{Error, Result};

pub enum Body<'a> {
    Text(String),
    Bytes(&'a [u8]),
    File(PathBuf),
}

pub struct Part<'a> {
    pub name: String,
    /// A file's name and type.
    pub file: Option<(String, &'static str)>,
    pub body: Body<'a>,
}

impl Part<'_> {
    pub fn text(name: &str, value: &str) -> Part<'static> {
        Part { name: name.into(), file: None, body: Body::Text(value.into()) }
    }
}

/// (sent, total) → keep going.
pub type Progress<'a> = dyn FnMut(u64, u64) -> bool + 'a;

pub struct Uploader {
    agent: ureq::Agent,
}

impl Default for Uploader {
    fn default() -> Self {
        Self::new()
    }
}

impl Uploader {
    pub fn new() -> Self {
        // No overall timeout: a large file on a slow line takes what it takes. A redirect is
        // an answer, not somewhere to send the file (or a login) again.
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(300))
            .timeout_write(Duration::from_secs(60))
            .redirects(0)
            .user_agent(crate::api::USER_AGENT)
            .build();
        Self { agent }
    }

    /// Sends the form; the answer's JSON (Null when it has none).
    pub fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        parts: Vec<Part>,
        progress: &mut Progress,
    ) -> Result<Value> {
        let parsed = url::Url::parse(url).map_err(|_| Error::Decoding("an upload address".into()))?;
        let local = matches!(parsed.host_str(), Some("127.0.0.1" | "localhost"));
        if parsed.scheme() != "https" && !local {
            return Err(Error::Message("The upload address isn't secure.".into()));
        }
        let boundary =
            format!("swiftcloud-{}", crate::auth::base64url(&crate::auth::Pkce::new().verifier.into_bytes()[..18]));
        let mut reader = Form::new(parts, &boundary, progress)?;
        let mut req = self.agent.request(method, url).set("Accept", "application/json; charset=utf-8");
        for (k, v) in headers {
            req = req.set(k, v);
        }
        let sent = req
            .set("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
            .set("Content-Length", &reader.total.to_string())
            .send(&mut reader);
        if reader.stopped {
            return Err(Error::Cancelled);
        }
        if let Some(e) = reader.failed {
            return Err(e);
        }
        let redirected = matches!(&sent, Ok(r) if (300..400).contains(&r.status()));
        if redirected {
            return Err(Error::Message("SoundCloud sent the upload elsewhere; it was stopped.".into()));
        }
        match read_json(sent) {
            // The store answers in XML, and some writes with a word: a yes is a yes.
            Err(Error::Decoding(_)) => Ok(Value::Null),
            other => other,
        }
    }
}

/// A quoted parameter of a part's header: no quote, no line break gets out of it.
fn quoted(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c == '"' {
                '\''
            } else if c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect()
}

struct Form<'a, 'p, 'f> {
    pieces: std::vec::IntoIter<Piece<'a>>,
    now: Option<Piece<'a>>,
    total: u64,
    sent: u64,
    progress: &'p mut Progress<'f>,
    stopped: bool,
    failed: Option<Error>,
}

enum Piece<'a> {
    Text(Cursor<Vec<u8>>),
    Bytes(&'a [u8]),
    /// What is left of it: a file that grows or shrinks meanwhile isn't what was announced.
    File(File, u64),
}

impl<'a, 'p, 'f> Form<'a, 'p, 'f> {
    fn new(parts: Vec<Part<'a>>, boundary: &str, progress: &'p mut Progress<'f>) -> Result<Self> {
        let mut pieces = Vec::new();
        let mut total = 0;
        let text = |pieces: &mut Vec<Piece<'a>>, total: &mut u64, s: String| {
            *total += s.len() as u64;
            pieces.push(Piece::Text(Cursor::new(s.into_bytes())));
        };
        for p in parts {
            let mut head = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"", quoted(&p.name));
            if let Some((name, kind)) = &p.file {
                head += &format!("; filename=\"{}\"\r\nContent-Type: {kind}", quoted(name));
            }
            text(&mut pieces, &mut total, head + "\r\n\r\n");
            match p.body {
                Body::Text(s) => text(&mut pieces, &mut total, s),
                Body::Bytes(b) => {
                    total += b.len() as u64;
                    pieces.push(Piece::Bytes(b));
                }
                Body::File(path) => {
                    let (f, len) = open(&path)?;
                    total += len;
                    pieces.push(Piece::File(f, len));
                }
            }
            text(&mut pieces, &mut total, "\r\n".into());
        }
        text(&mut pieces, &mut total, format!("--{boundary}--\r\n"));
        Ok(Self { pieces: pieces.into_iter(), now: None, total, sent: 0, progress, stopped: false, failed: None })
    }
}

fn open(path: &Path) -> Result<(File, u64)> {
    let why = |e: std::io::Error| Error::Message(format!("The file can't be read: {e}."));
    let f = File::open(path).map_err(why)?;
    let meta = f.metadata().map_err(why)?;
    if !meta.is_file() {
        return Err(Error::Message("That isn't a file.".into()));
    }
    Ok((f, meta.len()))
}

impl Read for Form<'_, '_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.stopped || !(self.progress)(self.sent, self.total) {
            self.stopped = true;
            return Err(std::io::Error::other("stopped"));
        }
        loop {
            if self.now.is_none() {
                self.now = self.pieces.next();
            }
            let Some(piece) = &mut self.now else { return Ok(0) };
            let n = match piece {
                Piece::Text(c) => c.read(buf)?,
                Piece::Bytes(b) => {
                    let n = b.len().min(buf.len());
                    buf[..n].copy_from_slice(&b[..n]);
                    *b = &b[n..];
                    n
                }
                Piece::File(f, left) => {
                    let want = (*left).min(buf.len() as u64) as usize;
                    let n = f.read(&mut buf[..want])?;
                    if n == 0 && *left > 0 {
                        self.failed = Some(Error::Message("The file changed while it was being uploaded.".into()));
                        return Err(std::io::Error::other("the file changed"));
                    }
                    *left -= n as u64;
                    n
                }
            };
            if n > 0 {
                self.sent += n as u64;
                return Ok(n);
            }
            if buf.is_empty() {
                return Ok(0);
            }
            self.now = None;
        }
    }
}
