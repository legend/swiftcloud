//! Companion relay for premium-delivery tracks.
//!
//! SoundCloud's premium catalog (Go+/label) arrives as a packaged container the
//! engine can't read directly. The companion service (`tools/clearaudio/`, see
//! its README) takes a track id, exchanges a playback grant with SoundCloud's
//! delivery service, and hands back an ordinary audio file on loopback. The
//! engine resolves such tracks to that URL: from here on they are streams like
//! any other — playback, seek, downloads and the equalizer need no special
//! handling.

use std::time::Duration;

/// Loopback port the relay listens on (matches `tools/clearaudio`).
pub const PORT: u16 = 8631;

/// Base URL of the relay.
pub fn base() -> String {
    format!("http://127.0.0.1:{PORT}")
}

/// The relay's stream URL for a track. Always valid to hand to the player: the
/// relay resolves on demand (first byte ≈2 s for a 4-minute track).
pub fn stream_url(track_id: i64) -> String {
    format!("{}/stream/{track_id}.m4a", base())
}

/// Whether the relay answers (also warms it: the desktop spawns it when this
/// reports false; see `desktop/src/media_gate.rs`).
pub fn is_up() -> bool {
    let agent: ureq::Agent = ureq::AgentBuilder::new().timeout(Duration::from_millis(1500)).build();
    agent.get(&format!("{}/health", base())).call().map(|r| r.status() == 200).unwrap_or(false)
}

// The equivalent Swift-side module is `CoreKit/Media/MediaGate.swift`.
