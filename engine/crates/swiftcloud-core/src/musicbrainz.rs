//! MusicBrainz recording lookups for scrobbles: the canonical artist and title of a song,
//! and its recording MBID, when MusicBrainz is sure (the free web service, ws/2).
//!
//! MusicBrainz asks for at most one request a second and a User-Agent that names the app,
//! so lookups are spaced and every answer (a miss included) is remembered in the store
//! (`CACHE_KEY`); a miss is asked again after a month, when the database may know more.
//! A match has to be close: the search's score at least `MIN_SCORE`, and the recording's
//! title and one of its credited artists equal to what was asked once case, accents and
//! punctuation are set aside. Anything less, and the scrobble goes with the names as read.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::lastfm::Store;
use crate::scrobble_meta::same;

pub const API: &str = "https://musicbrainz.org/ws/2/recording/";
pub const CACHE_KEY: &str = "lastfm.musicbrainz";
const MIN_SCORE: i64 = 90;
const SPACING: Duration = Duration::from_millis(1100);
/// Answers kept (the oldest go first).
const CACHE_MAX: usize = 5000;
const MISS_AGAIN_SECS: u64 = 30 * 24 * 3600;

/// A recording MusicBrainz is sure of.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Match {
    pub mbid: String,
    pub artist: String,
    pub title: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    found: Option<Match>,
    at: u64,
}

pub struct Lookup {
    agent: ureq::Agent,
    base: String,
    store: Arc<dyn Store>,
    cache: HashMap<String, Entry>,
    last_request: Option<Instant>,
}

impl Lookup {
    pub fn load(store: Arc<dyn Store>) -> Self {
        Self::with_base(store, API)
    }

    pub fn with_base(store: Arc<dyn Store>, base: &str) -> Self {
        let cache = store.load(CACHE_KEY).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(10))
            .user_agent(&format!("SwiftCloud/{} ( https://github.com/legend/swiftcloud )", env!("CARGO_PKG_VERSION")))
            .build();
        Self { agent, base: base.to_string(), store, cache, last_request: None }
    }

    /// The recording `artist` – `title` is, if MusicBrainz is sure. Blocks for the request
    /// (and the spacing before it) when the answer isn't remembered.
    pub fn find(&mut self, artist: &str, title: &str) -> Option<Match> {
        let key = format!("{}\t{}", crate::unicode::fold(artist), crate::unicode::fold(title));
        let now = unix_now();
        if let Some(e) = self.cache.get(&key) {
            if e.found.is_some() || now.saturating_sub(e.at) < MISS_AGAIN_SECS {
                return e.found.clone();
            }
        }
        let found = match self.search(artist, title) {
            Ok(found) => found,
            // Not remembered: the next play asks again.
            Err(e) => {
                crate::diag!("[musicbrainz] {e}");
                return None;
            }
        };
        self.cache.insert(key, Entry { found: found.clone(), at: now });
        if self.cache.len() > CACHE_MAX {
            let mut by_age: Vec<(String, u64)> = self.cache.iter().map(|(k, e)| (k.clone(), e.at)).collect();
            by_age.sort_by_key(|(_, at)| *at);
            for (k, _) in by_age.into_iter().take(self.cache.len() - CACHE_MAX) {
                self.cache.remove(&k);
            }
        }
        self.store.save(CACHE_KEY, &serde_json::to_vec(&self.cache).unwrap_or_default());
        found
    }

    fn search(&mut self, artist: &str, title: &str) -> Result<Option<Match>, String> {
        match self.request(artist, title) {
            // Busy (its rate limit, often shared by a whole network): once more, later.
            Err(e) if e.contains("503") => {
                std::thread::sleep(Duration::from_secs(3));
                self.request(artist, title)
            }
            other => other,
        }
    }

    fn request(&mut self, artist: &str, title: &str) -> Result<Option<Match>, String> {
        if let Some(last) = self.last_request {
            let wait = SPACING.saturating_sub(last.elapsed());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
        self.last_request = Some(Instant::now());
        let query = format!("recording:\"{}\" AND artist:\"{}\"", escape(title), escape(artist));
        let response = self
            .agent
            .get(&self.base)
            .query("query", &query)
            .query("fmt", "json")
            .query("limit", "10")
            .call()
            .map_err(|e| match e {
                ureq::Error::Status(code, _) => format!("MusicBrainz answered {code}"),
                e => e.kind().to_string(),
            })?;
        let v = crate::lastfm::json_body(response).ok_or("MusicBrainz's answer wasn't JSON")?;
        Ok(best(&v, artist, title))
    }
}

/// The search's best recording that is really `artist` – `title`.
pub fn best(v: &Value, artist: &str, title: &str) -> Option<Match> {
    v["recordings"].as_array()?.iter().find_map(|r| {
        if r["score"].as_i64().unwrap_or(0) < MIN_SCORE {
            return None;
        }
        let rec_title = r["title"].as_str()?;
        if !same(rec_title, title) {
            return None;
        }
        let credits = r["artist-credit"].as_array()?;
        let credited = credits.iter().find(|c| {
            [c["name"].as_str(), c["artist"]["name"].as_str()].into_iter().flatten().any(|n| same(n, artist))
        })?;
        Some(Match {
            mbid: r["id"].as_str()?.to_string(),
            artist: credited["artist"]["name"].as_str().or(credited["name"].as_str())?.to_string(),
            title: rec_title.to_string(),
        })
    })
}

/// Lucene's special characters inside a quoted phrase.
fn escape(s: &str) -> String {
    s.chars().fold(String::with_capacity(s.len()), |mut out, c| {
        if matches!(c, '"' | '\\') {
            out.push('\\');
        }
        out.push(c);
        out
    })
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rec(id: &str, score: i64, title: &str, artist: &str) -> Value {
        json!({"id": id, "score": score, "title": title, "artist-credit": [{"name": artist, "artist": {"name": artist}}]})
    }

    #[test]
    fn only_a_close_match_counts() {
        let v = json!({"recordings": [
            rec("low", 80, "Glass Heart", "Velvet Ghost"),
            rec("other-title", 100, "Glass Hearts", "Velvet Ghost"),
            rec("other-artist", 100, "Glass Heart", "Velvet Ghosts"),
            rec("good", 95, "Glass Heart", "VELVET GHOST"),
        ]});
        let m = best(&v, "velvet ghost", "glass heart").unwrap();
        assert_eq!((m.mbid.as_str(), m.artist.as_str(), m.title.as_str()), ("good", "VELVET GHOST", "Glass Heart"));
        assert_eq!(
            best(
                &json!({"recordings": [rec("low", 80, "Glass Heart", "Velvet Ghost")]}),
                "Velvet Ghost",
                "Glass Heart"
            ),
            None
        );
        assert_eq!(best(&json!({}), "a", "b"), None);
    }

    #[test]
    fn any_credited_artist_matches() {
        let v = json!({"recordings": [{"id": "x", "score": 100, "title": "Glass Heart",
            "artist-credit": [{"name": "Kiro", "artist": {"name": "Kiro"}}, {"name": "Velvet Ghost", "artist": {"name": "Velvet Ghost"}}]}]});
        assert_eq!(best(&v, "Velvet Ghost", "Glass Heart").unwrap().artist, "Velvet Ghost");
    }

    #[test]
    fn quotes_are_escaped() {
        assert_eq!(escape(r#"say "hi" \ bye"#), r#"say \"hi\" \\ bye"#);
    }
}
