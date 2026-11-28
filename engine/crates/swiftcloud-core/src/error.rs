use std::fmt;

/// Engine errors. Messages never contain tokens or signed URLs.
#[derive(Debug, Clone)]
pub enum Error {
    /// Non-2xx from api-v2 (body truncated).
    Http {
        status: u16,
        body: String,
    },
    /// SoundCloud's bot protection (DataDome) answered instead of the API. Never retried
    /// or worked around: callers stop and tell the user.
    BlockedByBotProtection,
    RateLimited {
        retry_after: Option<f64>,
    },
    Transport(String),
    Decoding(String),
    /// The track exists but has no stream this engine can play (encrypted-only
    /// delivery, unsupported codec, blocked/unstreamable).
    NotPlayable(String),
    /// Media stream layout this engine doesn't handle.
    Unsupported(String),
    Malformed(String),
    /// A signed media URL was refused (401/403/410): the stream must be re-resolved.
    Expired,
    /// Media CDN error other than expiry.
    MediaHttp(u16),
    Audio(String),
    /// The operation was superseded (seek, stop, new track).
    Cancelled,
    /// The action needs a signed-in SoundCloud session.
    NotAuthenticated,
    /// Writes need the official API authorization (broker sign-in), which this account
    /// doesn't have (or whose refresh token was used up elsewhere).
    OfficialNotConnected,
    /// A ready-made message for the user (shown as is).
    Message(String),
    /// macOS refused access to another app's data (a browser's profile): the message says
    /// how to allow it, and the UI offers to open the right System Settings pane.
    PrivacyBlocked(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Http { status, body } => write!(f, "HTTP {status}: {body}"),
            Error::BlockedByBotProtection => write!(f, "blocked by SoundCloud's bot protection"),
            Error::RateLimited { retry_after } => match retry_after {
                Some(s) => write!(f, "rate limited (retry after {s:.0} s)"),
                None => write!(f, "rate limited"),
            },
            Error::Transport(s) => write!(f, "network error: {s}"),
            Error::Decoding(s) => write!(f, "unexpected response: {s}"),
            Error::NotPlayable(s) => write!(f, "not playable on this platform: {s}"),
            Error::Unsupported(s) => write!(f, "unsupported stream: {s}"),
            Error::Malformed(s) => write!(f, "malformed stream: {s}"),
            Error::Expired => write!(f, "stream link expired"),
            Error::MediaHttp(code) => write!(f, "media HTTP {code}"),
            Error::Audio(s) => write!(f, "audio: {s}"),
            Error::Cancelled => write!(f, "cancelled"),
            Error::NotAuthenticated => write!(f, "sign in to SoundCloud first"),
            Error::OfficialNotConnected => {
                write!(f, "connect SwiftCloud to SoundCloud (official API) to make changes")
            }
            Error::Message(s) | Error::PrivacyBlocked(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    /// The sentence a toast shows (CoreKit `describeError` / `SCError.errorDescription`).
    /// Unlike `Display`, which is for logs, this speaks to the person using the app.
    pub fn describe(&self) -> String {
        match self {
            Error::OfficialNotConnected => {
                "Connect your SoundCloud account to like, repost, follow, comment and edit playlists.".into()
            }
            Error::BlockedByBotProtection => {
                "SoundCloud's bot protection blocked this action from the app. You can do it on soundcloud.com.".into()
            }
            Error::Http { status: 401, .. } => "Your session expired. Sign in again.".into(),
            Error::Http { status: 403, .. } => "SoundCloud refused that request (403).".into(),
            Error::Http { status: 404, .. } => "Not found on SoundCloud.".into(),
            Error::Http { status: 429, .. } => "SoundCloud is rate limiting requests. Try again in a minute.".into(),
            Error::RateLimited { .. } => {
                "SoundCloud is rate limiting requests. The app will slow down and retry.".into()
            }
            Error::Http { status, .. } if *status >= 500 => format!("SoundCloud is having trouble ({status})."),
            Error::Http { status, .. } => format!("Request failed (HTTP {status})."),
            Error::Decoding(m) => format!("Unexpected response: {m}"),
            Error::NotAuthenticated => "Sign in to do that.".into(),
            Error::Transport(m) | Error::Message(m) | Error::PrivacyBlocked(m) => m.clone(),
            other => other.to_string(),
        }
    }
}
