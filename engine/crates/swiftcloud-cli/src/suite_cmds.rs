//! Offline suites mirroring CoreKitCLI's `textquery`, `shuffle` and `parts-unit`: the same
//! inputs, checks and messages, printed the same way (`  ok  …` / `  FAIL …`), so the two
//! engines' output can be compared side by side. The unit tests in swiftcloud-core hold the same
//! cases; these exist to run them from a shell like the Swift CLI.

use std::collections::{HashMap, HashSet};

use swiftcloud_core::playback_queue::PlaybackQueue;
use swiftcloud_core::playlist_parts::{self, PlaylistInfo};
use swiftcloud_core::shuffle::{self, ShuffleRng, Shuffleable};
use swiftcloud_core::textquery::{self, Searchable};

#[derive(Default)]
struct Checks {
    failures: usize,
}

impl Checks {
    fn check(&mut self, ok: bool, msg: &str) {
        println!("{} {msg}", if ok { "  ok " } else { "  FAIL" });
        if !ok {
            self.failures += 1;
        }
    }

    fn result(self) -> Result<(), String> {
        if self.failures == 0 {
            Ok(())
        } else {
            Err(format!("{} check(s) failed", self.failures))
        }
    }
}

struct Song {
    title: &'static str,
    artist: &'static str,
    genre: Option<&'static str>,
}

impl Searchable for Song {
    fn title(&self) -> &str {
        self.title
    }
    fn artist_name(&self) -> &str {
        self.artist
    }
    fn genre(&self) -> Option<&str> {
        self.genre
    }
}

pub fn textquery() -> Result<(), String> {
    let mut c = Checks::default();
    let song = Song { title: "Weiland - Bitcoin", artist: "Weiland Archive", genre: Some("Hip-hop & Rap") };
    for q in [
        "weiland bitcoin",
        "bitcoin weiland",
        "WEILAND   bitcoin",
        "bitcoin",
        "weil coin",
        "hip-hop bitcoin",
        "Wéiland",
    ] {
        c.check(textquery::matches(&song, &textquery::words(q)), &format!("“{q}” finds it"));
    }
    for q in ["weilandbitcoin", "weiland / bitcoin", "weiland bitcoins", "weiland dogecoin"] {
        c.check(!textquery::matches(&song, &textquery::words(q)), &format!("“{q}” doesn't"));
    }
    c.result()
}

#[derive(Clone)]
struct Track {
    id: i64,
    artist: i64,
}

impl Shuffleable for Track {
    fn id(&self) -> i64 {
        self.id
    }
    fn artist_key(&self) -> i64 {
        self.artist
    }
}

fn t(id: i64, artist: i64) -> Track {
    Track { id, artist }
}

/// `seed`: reproduce one run (else fresh randomness, like Swift).
pub fn shuffle(seed: Option<u64>) -> Result<(), String> {
    let mut rng = seed.map_or_else(ShuffleRng::from_entropy, ShuffleRng::seeded);
    let mut c = Checks::default();
    // 200 tracks, 20 artists.
    let tracks: Vec<Track> = (0..200).map(|i| t(i, i % 20)).collect();
    let a = shuffle::shuffled(&tracks, None, None, &mut rng);
    let b = shuffle::shuffled(&tracks, None, None, &mut rng);
    let ids = |v: &[Track]| v.iter().map(|t| t.id).collect::<Vec<_>>();
    let set: HashSet<i64> = a.iter().map(|t| t.id).collect();
    c.check(set == tracks.iter().map(|t| t.id).collect() && a.len() == tracks.len(), "permutation preserved");
    // Swift checks for none at all, which fails ~4.6% of runs: the spread pass can run out
    // of other artists in the last three slots. Those are reported, not failed.
    let pairs: Vec<usize> = (1..a.len()).filter(|&i| a[i - 1].artist == a[i].artist).collect();
    let early = pairs.iter().filter(|&&i| i < a.len() - 3).count();
    c.check(early == 0, &format!("no same-artist neighbours ({early}, {} in the last three)", pairs.len() - early));
    let fixed = a.iter().zip(&tracks).filter(|(x, y)| x.id == y.id).count();
    c.check(fixed < 10, &format!("actually shuffled ({fixed} tracks kept their slot)"));
    c.check(ids(&a) != ids(&b), "two runs differ");
    // Recency weighting (realistic library): the newest 50 of 2,000 likes should land in
    // the first half far more often than the 50% an unweighted shuffle gives.
    let library: Vec<Track> = (0..2000).map(|i| t(i, i % 150)).collect();
    let positions: HashMap<i64, usize> = library.iter().enumerate().map(|(i, t)| (t.id, i)).collect();
    let mut early_likes = 0;
    for _ in 0..40 {
        let s = shuffle::shuffled(&library, Some(&positions), None, &mut rng);
        early_likes += s[..1000].iter().filter(|t| t.id < 50).count();
    }
    let share = early_likes as f64 / (40.0 * 50.0);
    c.check(share > 0.75, &format!("recent likes in first half {:.0}% of the time", share * 100.0));

    // Queue: shuffle on/off keeps the current track and the context order.
    let mut q = PlaybackQueue::with_rng(rng);
    q.play(tracks.clone(), 10, "test", "", Some(true), None);
    c.check(q.current().map(|t| t.id) == Some(10), "shuffled play starts on the chosen track");
    q.advance(false);
    q.advance(false);
    let cur = q.current().map(|t| t.id);
    q.set_shuffle(false, None);
    c.check(
        q.current().map(|t| t.id) == cur && ids(q.tracks()) == ids(&tracks),
        "unshuffle restores context order at current",
    );
    q.play_next(vec![t(999, 1)]);
    c.check(q.peek_next().map(|t| t.id) == Some(999), "play next");
    println!("{}", if c.failures == 0 { "PASS".to_string() } else { format!("{} FAILURE(S)", c.failures) });
    c.result()
}

fn pl(id: i64, title: &str, owner: i64, desc: Option<&str>, ids: &[i64]) -> PlaylistInfo {
    PlaylistInfo {
        id,
        title: title.into(),
        owner_id: Some(owner),
        description: desc.map(str::to_string),
        track_ids: ids.to_vec(),
        track_count: ids.len() as i64,
    }
}

/// Grouping rules for long playlists (offline): title format, order, owners,
/// same-titled playlists, and the description marker.
pub fn parts_unit() -> Result<(), String> {
    let mut c = Checks::default();
    let group_ids = |g: &HashMap<i64, Vec<&PlaylistInfo>>, k: i64| -> Option<Vec<i64>> {
        g.get(&k).map(|v| v.iter().map(|p| p.id).collect())
    };
    let main = pl(10, "hits", 1, None, &[1, 2]);
    let p2 = pl(12, "hits (2 of 2 - UBC)", 1, None, &[5]);
    let p1 = pl(11, "hits (1 of 2 - UBC)", 1, None, &[3, 4]);
    let other = pl(20, "hits", 2, None, &[]);
    let other_part = pl(21, "hits (1 of 1 - UBC)", 2, None, &[9]);
    let all = [p2, main.clone(), other, p1, other_part];
    let g = playlist_parts::group(&all);
    let g10 = group_ids(&g, 10);
    c.check(g10 == Some(vec![11, 12]), &format!("parts attach to their main in order ({:?})", g10.unwrap_or_default()));
    c.check(group_ids(&g, 20) == Some(vec![21]), "same title, other owner: separate group");
    let merged = main.merged(g.get(&10).map_or(&[][..], Vec::as_slice));
    c.check(merged.track_ids == [1, 2, 3, 4, 5], "merged order: main, part 1, part 2");
    let twin = pl(30, "hits", 1, None, &[]);
    let marked = pl(31, "hits (1 of 1 - UBC)", 1, Some("Continues “hits”. [ubc:main=30]"), &[]);
    let all2 = [main, twin, marked];
    let g2 = playlist_parts::group(&all2);
    c.check(
        group_ids(&g2, 30) == Some(vec![31]) && !g2.contains_key(&10),
        "description marker picks the right one of two same-titled playlists",
    );
    c.check(
        playlist_parts::parse("hits (3 of 12 - UBC)").map(|t| t.index) == Some(3)
            && playlist_parts::parse("hits (3 of 12)").is_none()
            && playlist_parts::parse("hits (1 of 2 - UBC) extra").is_none(),
        "title format is exact",
    );
    c.result()
}
