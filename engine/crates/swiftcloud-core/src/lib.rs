//! SwiftCloud engine core: the Rust port of CoreKit's playback path.
//!
//! `api` (api-v2 client) → `stream` (transcoding pick + signed URL) → `hls` (playlist and
//! segments) → `mp4`/`mp3` (packets) → `decode` (PCM) → `eq` → `player` (cpal output,
//! transport). Everything below `player` is synchronous and UI-free so it can be driven
//! from any thread or reused by other front ends.

/// Diagnostics to stderr — and, once [`applog::to_file`] opened one, to the app's log file —
/// that never take the app down: `eprintln!` panics when the stream is broken (a closed
/// terminal, a detached launch whose pipe went away — the Linux "opened it and it
/// crashed"), so these writes ignore errors instead. Never log a token or a cookie.
#[macro_export]
macro_rules! diag {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let line = format!($($arg)*);
        let _ = writeln!(std::io::stderr(), "{line}");
        $crate::applog::line(&line);
    }};
}

pub mod applog;

pub mod aac_ext;
pub mod aes;
pub mod api;
pub mod artwork;
pub mod auth;
pub mod browser;
pub mod cache;
pub mod catalog;
pub mod cdp;
pub mod clearaudio;
#[cfg(test)]
mod clearaudio_probe;
pub mod countries;
pub mod decoded;
pub mod download_folders;
pub mod downmix;
pub mod dto;
pub mod eq;
pub mod error;
/// Offline HLS fixtures (loopback server + ffmpeg-generated tones) for tests and the CLI.
#[cfg(any(test, feature = "fixture"))]
pub mod fixture;
/// A flaky loopback proxy in front of the fixtures (download resilience tests).
#[cfg(any(test, feature = "fixture"))]
pub mod fixture_chaos;
pub mod hash;
pub mod hls;
pub mod lastfm;
pub mod library_edit;
pub mod limiter;
pub mod local;
pub mod local_tracks;
pub mod media_gate;
/// A loopback stand-in for api-v2 (tests, `swiftcloud-cli mock-api`).
#[cfg(any(test, feature = "fixture"))]
pub mod mock_http;
pub mod model;
pub mod model_util;
pub mod mp3;
pub mod mp4;
pub mod musicbrainz;
pub mod now_playing;
pub mod offline;
pub mod offline_fetch;
pub mod offline_store;
pub mod playback_queue;
pub mod player;
pub mod playlist_parts;
pub mod profile_edit;
pub mod remux;
pub mod scrobble_meta;
pub mod session;
pub mod shuffle;
pub mod source;
pub mod stream;
pub mod stream_cache;
#[cfg(test)]
mod surround_tests;
pub mod sync;
pub mod sync_store;
pub mod tempo;
#[cfg(test)]
pub(crate) mod test_stores;
pub mod textquery;
pub mod track_edit;
pub mod unavailable;
pub mod unicode;
pub mod update;
pub mod upload;
pub mod waveform;

pub use error::{Error, Result};
pub use player::{Capture, Output, PlaybackStatus, Player, PlayerEvent, PlayerState};
