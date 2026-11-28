//! Real waveforms for the rows and pages that draw one (the Feed's cards, the track page,
//! the player bar): the engine services fetch `track.waveform_url` (cached on disk like the
//! Mac app, `swiftcloud_core::waveform`), and the page is built again when samples land. A track
//! with no URL to fetch, or one that can't be fetched (a taken-down one), is drawn from its
//! audio when it is a local file or a download: the services compute it from the decoded file.
//!
//! Until a track's samples are here (or when they can't be fetched) the page draws the
//! deterministic placeholder. A track is asked for once; a failed one is asked for again
//! only after `RETRY_AFTER` (a page rebuilds often, and a CDN that said no shouldn't hear
//! from us on every one), and a request that never left (the engine isn't up yet) is
//! forgotten, so the next build asks again.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::model::{self, Comment, Track};

/// `WaveformScrubber.commentMarkers` draws at most this many avatars.
pub(super) const MAX_MARKERS: usize = 120;

/// The comments that get an avatar on the waveform: those pinned to a moment of the
/// track, in the order they are held (the server's threaded order), the first 120.
pub(super) fn timed<'a>(comments: impl IntoIterator<Item = &'a Comment>) -> Vec<&'a Comment> {
    comments.into_iter().filter(|c| c.at_ms.is_some()).take(MAX_MARKERS).collect()
}

/// How long a failed fetch stays a placeholder before the next build asks again.
const RETRY_AFTER: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Waves {
    /// Normalised samples by track id.
    have: HashMap<i64, Vec<f32>>,
    /// Tracks already asked for (landed, failed or on their way).
    asked: HashSet<i64>,
    /// When each failed fetch ended.
    failed: HashMap<i64, Instant>,
    /// Asked for since the last `take_wanted`: (track id, its waveform URL when it has one;
    /// without, or when that fails, the file's audio is drawn).
    wanted: Vec<(i64, Option<String>)>,
    /// A rebuild is already scheduled for the samples that landed.
    pub(super) refresh_pending: bool,
}

impl Waves {
    /// Peaks for a bar row of `count` bars: the real samples, else the placeholder (and
    /// the samples are asked for when the engine can fetch them).
    pub(super) fn peaks(&mut self, t: &Track, count: usize, remote: bool) -> Vec<f32> {
        match self.samples(t, remote) {
            Some(s) => model::peaks(&s, count),
            None => model::synthetic_waveform(t.id, count),
        }
    }

    /// The samples of `t`, asking for them the first time they are missing.
    pub(super) fn samples(&mut self, t: &Track, remote: bool) -> Option<Vec<f32>> {
        self.samples_at(t, remote, Instant::now())
    }

    fn samples_at(&mut self, t: &Track, remote: bool, now: Instant) -> Option<Vec<f32>> {
        if let Some(s) = self.have.get(&t.id) {
            return Some(s.clone());
        }
        // A URL to fetch (not for a local file: it has none), or audio on this machine to draw.
        let url = if remote && !t.local { t.waveform_url.clone() } else { None };
        let on_disk = remote && (t.local || t.downloaded);
        if url.is_some() || on_disk {
            if self.failed.get(&t.id).is_some_and(|at| now.saturating_duration_since(*at) >= RETRY_AFTER) {
                self.failed.remove(&t.id);
                self.asked.remove(&t.id);
            }
            if self.asked.insert(t.id) {
                self.wanted.push((t.id, url));
            }
        }
        None
    }

    pub(super) fn take_wanted(&mut self) -> Vec<(i64, Option<String>)> {
        std::mem::take(&mut self.wanted)
    }

    /// These weren't sent (no engine yet): ask again at the next build.
    pub(super) fn forget(&mut self, wanted: &[(i64, Option<String>)]) {
        for (id, _) in wanted {
            self.asked.remove(id);
        }
    }

    /// Samples arrived (None: the fetch failed, the placeholder stays for a while).
    pub(super) fn landed(&mut self, id: i64, samples: Option<Vec<f32>>) {
        self.landed_at(id, samples, Instant::now());
    }

    fn landed_at(&mut self, id: i64, samples: Option<Vec<f32>>, now: Instant) {
        match samples.filter(|s| !s.is_empty()) {
            Some(s) => {
                self.failed.remove(&id);
                self.have.insert(id, s);
            }
            None => {
                self.failed.insert(id, now);
            }
        }
    }

    #[cfg(test)]
    fn has(&self, id: i64) -> bool {
        self.have.contains_key(&id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: i64, url: Option<&str>) -> Track {
        Track { id, waveform_url: url.map(str::to_string), ..Default::default() }
    }

    #[test]
    fn rows_ask_once_draw_the_placeholder_and_then_the_samples() {
        let mut w = Waves::default();
        let t = track(7, Some("https://wave.example/7.json"));
        let placeholder = w.peaks(&t, 20, true);
        assert_eq!(placeholder, model::synthetic_waveform(7, 20));
        assert_eq!(w.take_wanted(), [(7, Some("https://wave.example/7.json".to_string()))]);
        // Rebuilds while it loads (or after it failed) don't ask again.
        w.peaks(&t, 20, true);
        assert!(w.take_wanted().is_empty());
        w.landed(7, None);
        assert_eq!(w.peaks(&t, 20, true), placeholder, "failed: placeholder stays");
        assert!(w.take_wanted().is_empty());
        w.landed(7, Some(vec![0.0, 1.0, 0.5, 0.25]));
        assert!(w.has(7));
        assert_eq!(w.peaks(&t, 2, true), model::peaks(&[0.0, 1.0, 0.5, 0.25], 2));
        assert_ne!(w.peaks(&t, 2, true), model::synthetic_waveform(7, 2));
    }

    #[test]
    fn a_request_that_never_left_is_asked_again() {
        let mut w = Waves::default();
        let t = track(5, Some("https://wave.example/5.json"));
        w.peaks(&t, 8, true);
        let wanted = w.take_wanted();
        assert_eq!(wanted.len(), 1);
        // The engine wasn't up (the restored track at launch): nothing was sent.
        w.forget(&wanted);
        w.peaks(&t, 8, true);
        assert_eq!(w.take_wanted(), wanted, "asked again");
    }

    #[test]
    fn a_failed_fetch_is_retried_after_a_pause_not_on_every_build() {
        let mut w = Waves::default();
        let t = track(6, Some("https://wave.example/6.json"));
        let start = Instant::now();
        w.samples_at(&t, true, start);
        assert_eq!(w.take_wanted().len(), 1);
        w.landed_at(6, None, start);
        w.samples_at(&t, true, start + Duration::from_secs(5));
        assert!(w.take_wanted().is_empty(), "too soon");
        w.samples_at(&t, true, start + RETRY_AFTER);
        assert_eq!(w.take_wanted().len(), 1, "the pause is over");
        // It lands this time: no more asking.
        w.landed_at(6, Some(vec![0.5, 1.0]), start + RETRY_AFTER);
        assert!(w.samples_at(&t, true, start + RETRY_AFTER * 3).is_some());
        assert!(w.take_wanted().is_empty());
    }

    #[test]
    fn avatars_go_to_timed_comments_only_and_stop_at_120() {
        let c = |id, at_ms| Comment { id, at_ms, ..Default::default() };
        let held = [c(1, Some(5_000)), c(2, None), c(3, Some(0)), c(4, None), c(5, Some(90_000))];
        let ids: Vec<i64> = timed(&held).iter().map(|c| c.id).collect();
        assert_eq!(ids, [1, 3, 5], "untimed comments get no avatar; order is kept");
        let many: Vec<Comment> = (0..200).map(|i| c(i, Some(i * 100))).collect();
        let shown = timed(&many);
        assert_eq!(shown.len(), MAX_MARKERS);
        assert_eq!(shown[0].id, 0, "the first 120, not the last");
        assert_eq!(shown[119].id, 119);
        assert!(timed(&[]).is_empty());
    }

    #[test]
    fn only_engine_tracks_with_something_to_draw_from_are_asked_for() {
        let mut w = Waves::default();
        w.peaks(&track(1, Some("u")), 8, false);
        w.peaks(&track(2, None), 8, true);
        assert!(w.take_wanted().is_empty(), "fixture mode; a streamed track with no URL");
        w.landed(4, Some(vec![]));
        assert!(!w.has(4), "an empty waveform is no waveform");
    }

    #[test]
    fn local_files_and_downloads_are_drawn_from_their_audio() {
        let mut w = Waves::default();
        // A local file has no waveform URL, whatever the track says.
        w.peaks(&Track { local: true, ..track(3, Some("file:///x.mp3")) }, 8, true);
        // A download with no URL, and one with a URL (fetched first, the audio as the fallback).
        w.peaks(&Track { downloaded: true, ..track(5, None) }, 8, true);
        w.peaks(&Track { downloaded: true, ..track(6, Some("https://wave.example/6.json")) }, 8, true);
        let mut wanted = w.take_wanted();
        wanted.sort();
        assert_eq!(wanted, [(3, None), (5, None), (6, Some("https://wave.example/6.json".to_string()))]);
        // Not in fixture mode.
        w.peaks(&Track { local: true, ..track(7, None) }, 8, false);
        assert!(w.take_wanted().is_empty());
    }
}
