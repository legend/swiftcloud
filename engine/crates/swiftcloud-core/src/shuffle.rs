//! Weighted shuffle with artist spread (CoreKit `SmartShuffle`, in `Queue/PlaybackQueue.swift`).
//!
//! 1. Weighted random order (Efraimidis–Spirakis: key = u^(1/w)); tracks liked recently get
//!    up to 5× weight, decaying over the first ~500 likes.
//! 2. Spread pass: when a track repeats the previous track's artist, swap in the nearest
//!    later track by someone else. Only clusters that can't be broken (one artist dominates
//!    the tail) remain.
//!
//! The random source is a trait so tests (and a Mac parity check) can drive it with a fixed
//! sequence; `u` is drawn exactly as Swift's `Double.random(in: .ulpOfOne...1, using:)`
//! does, so the same 64-bit stream gives the same order as the Swift code.

use std::collections::HashMap;

/// What the shuffle needs from a track. `artist_key` is CoreKit's
/// `user?.id ?? userID ?? id`: the uploader's id, else the track's own id (so tracks of
/// unknown artists never count as neighbours).
pub trait Shuffleable {
    fn id(&self) -> i64;
    fn artist_key(&self) -> i64;
}

/// A source of uniformly random 64-bit values (Swift's `RandomNumberGenerator`).
pub trait RandomSource {
    fn next_u64(&mut self) -> u64;
}

/// xoshiro256** seeded through SplitMix64: the default generator here.
#[derive(Clone, Debug)]
pub struct ShuffleRng {
    s: [u64; 4],
}

impl ShuffleRng {
    pub fn seeded(seed: u64) -> Self {
        let mut x = seed;
        let mut split = || {
            x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = x;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        Self { s: [split(), split(), split(), split()] }
    }

    /// Seeded from the process's hash randomness and the clock (std has no OS RNG API;
    /// a play order needs nothing stronger).
    pub fn from_entropy() -> Self {
        use std::hash::{BuildHasher, Hasher};
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        if let Ok(t) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            h.write_u128(t.as_nanos());
        }
        Self::seeded(h.finish())
    }
}

impl RandomSource for ShuffleRng {
    fn next_u64(&mut self) -> u64 {
        let s = &mut self.s;
        let result = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        result
    }
}

/// Swift's `RandomNumberGenerator.next(upperBound:)` (Lemire's multiply-and-reject).
fn next_below<R: RandomSource + ?Sized>(rng: &mut R, upper: u64) -> u64 {
    let mut m = u128::from(rng.next_u64()) * u128::from(upper);
    if (m as u64) < upper {
        let t = upper.wrapping_neg() % upper;
        while (m as u64) < t {
            m = u128::from(rng.next_u64()) * u128::from(upper);
        }
    }
    (m >> 64) as u64
}

/// `Double.random(in: Double.ulpOfOne...1, using: &rng)`, step for step.
fn unit_closed<R: RandomSource + ?Sized>(rng: &mut R) -> f64 {
    let (lo, hi) = (f64::EPSILON, 1.0);
    let max_significand = 1u64 << 53;
    let rand = next_below(rng, max_significand + 1);
    if rand == max_significand {
        return hi;
    }
    (hi - lo) * (rand as f64 * (f64::EPSILON / 2.0)) + lo
}

/// Selection weight: 1, plus up to 4 more for the most recent likes (position 0 is the
/// newest), halving roughly every 173 likes.
pub fn weight(like_position: Option<usize>) -> f64 {
    match like_position {
        Some(pos) => 1.0 + 4.0 * (-(pos as f64) / 250.0).exp(),
        None => 1.0,
    }
}

/// A shuffled copy of `tracks`. `like_positions` (track id → position in Likes, newest 0)
/// weights recent likes; `after` is the track playing before the result, so the first
/// pick avoids its artist too.
pub fn shuffled<T: Shuffleable + Clone, R: RandomSource + ?Sized>(
    tracks: &[T],
    like_positions: Option<&HashMap<i64, usize>>,
    after: Option<&T>,
    rng: &mut R,
) -> Vec<T> {
    if tracks.len() <= 1 {
        return tracks.to_vec();
    }
    let mut keyed: Vec<(f64, &T)> = tracks
        .iter()
        .map(|t| {
            let w = weight(like_positions.and_then(|p| p.get(&t.id()).copied()));
            let u = unit_closed(rng);
            (u.powf(1.0 / w), t)
        })
        .collect();
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut out: Vec<T> = keyed.into_iter().map(|(_, t)| t.clone()).collect();

    let mut prev = after.map(Shuffleable::artist_key);
    for i in 0..out.len() {
        if let Some(p) = prev {
            if out[i].artist_key() == p {
                if let Some(j) = (i + 1..out.len()).find(|&j| out[j].artist_key() != p) {
                    out.swap(i, j);
                }
            }
        }
        prev = Some(out[i].artist_key());
    }
    out
}

/// `shuffled` with a freshly seeded generator (Swift's `SystemRandomNumberGenerator` overload).
pub fn shuffled_random<T: Shuffleable + Clone>(
    tracks: &[T],
    like_positions: Option<&HashMap<i64, usize>>,
    after: Option<&T>,
) -> Vec<T> {
    shuffled(tracks, like_positions, after, &mut ShuffleRng::from_entropy())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashSet;

    #[derive(Clone, Debug, PartialEq)]
    pub(crate) struct T {
        pub id: i64,
        pub artist: i64,
    }

    impl Shuffleable for T {
        fn id(&self) -> i64 {
            self.id
        }
        fn artist_key(&self) -> i64 {
            self.artist
        }
    }

    pub(crate) fn t(id: i64, artist: i64) -> T {
        T { id, artist }
    }

    fn ids(v: &[T]) -> Vec<i64> {
        v.iter().map(|t| t.id).collect()
    }

    /// Indices `i` where track `i` repeats the artist of track `i - 1`.
    fn neighbours(v: &[T]) -> Vec<usize> {
        (1..v.len()).filter(|&i| v[i - 1].artist == v[i].artist).collect()
    }

    /// CoreKitCLI `shuffle`, first half: 200 tracks by 20 artists. Swift runs each check
    /// once on system randomness. Its "no same-artist neighbours" is not always true: in
    /// ~4.6% of shuffles (929 of 20,000 seeds) the spread pass runs out of other artists in
    /// the last three slots and leaves a pair there, so the Swift suite fails about one run
    /// in 22. Here: never a pair before the tail, and clean in the large majority of seeds.
    #[test]
    fn swift_suite_spread_and_permutation() {
        let tracks: Vec<T> = (0..200).map(|i| t(i, i % 20)).collect();
        let mut clean = 0;
        for seed in 0..50 {
            let mut rng = ShuffleRng::seeded(seed);
            let a = shuffled(&tracks, None, None, &mut rng);
            let b = shuffled(&tracks, None, None, &mut rng);
            let set: HashSet<i64> = a.iter().map(|t| t.id).collect();
            assert!(set == (0..200).collect() && a.len() == tracks.len(), "permutation preserved");
            let adjacent = neighbours(&a);
            assert!(adjacent.iter().all(|&i| i >= 197), "same-artist neighbours only in the tail: {adjacent:?}");
            clean += usize::from(adjacent.is_empty());
            let fixed = a.iter().zip(&tracks).filter(|(x, y)| x.id == y.id).count();
            assert!(fixed < 10, "actually shuffled ({fixed} tracks kept their slot)");
            assert_ne!(ids(&a), ids(&b), "two runs differ");
        }
        assert!(clean >= 45, "no same-artist neighbours in {clean} of 50 shuffles");
        // And on fresh entropy, like Swift.
        let a = shuffled_random(&tracks, None, None);
        assert!(neighbours(&a).iter().all(|&i| i >= 197));
        assert_ne!(ids(&a), ids(&shuffled_random(&tracks, None, None)));
    }

    /// CoreKitCLI `shuffle`: the newest 50 of 2,000 likes land in the first half far more
    /// often than the 50% an unweighted shuffle gives (> 75% over 40 runs).
    #[test]
    fn swift_suite_recency_weighting() {
        let library: Vec<T> = (0..2000).map(|i| t(i, i % 150)).collect();
        let positions: HashMap<i64, usize> = library.iter().enumerate().map(|(i, t)| (t.id, i)).collect();
        for seed in [1, 2, 3] {
            let mut rng = ShuffleRng::seeded(seed);
            let mut early = 0;
            for _ in 0..40 {
                let s = shuffled(&library, Some(&positions), None, &mut rng);
                early += s[..1000].iter().filter(|t| t.id < 50).count();
            }
            let share = early as f64 / (40.0 * 50.0);
            assert!(share > 0.75, "recent likes in first half {:.0}% of the time", share * 100.0);
        }
    }

    #[test]
    fn first_pick_avoids_the_previous_artist() {
        let tracks: Vec<T> = (0..10).map(|i| t(i, i % 2)).collect();
        for seed in 0..20 {
            let prev = t(99, 0);
            let s = shuffled(&tracks, None, Some(&prev), &mut ShuffleRng::seeded(seed));
            assert_eq!(s[0].artist, 1);
            assert!(neighbours(&s).is_empty());
        }
    }

    #[test]
    fn unbreakable_cluster_stays_at_the_end() {
        let mut tracks: Vec<T> = (0..8).map(|i| t(i, 7)).collect();
        tracks.push(t(100, 1));
        let s = shuffled(&tracks, None, None, &mut ShuffleRng::seeded(5));
        assert_eq!(s.len(), 9);
        // The lone other artist breaks one pair; the rest of artist 7 stays together.
        assert_eq!(neighbours(&s).len(), 6);
    }

    #[test]
    fn short_lists_are_returned_as_is() {
        let mut rng = ShuffleRng::seeded(1);
        assert!(shuffled::<T, _>(&[], None, None, &mut rng).is_empty());
        assert_eq!(shuffled(&[t(1, 1)], None, None, &mut rng), vec![t(1, 1)]);
    }

    #[test]
    fn weights() {
        assert_eq!(weight(None), 1.0);
        assert_eq!(weight(Some(0)), 5.0);
        assert!((weight(Some(250)) - (1.0 + 4.0 / std::f64::consts::E)).abs() < 1e-12);
        assert!(weight(Some(2000)) < 1.002);
    }

    /// A fixed stream, to pin the Swift `Double.random(in:)` arithmetic.
    struct Fixed(Vec<u64>, usize);
    impl RandomSource for Fixed {
        fn next_u64(&mut self) -> u64 {
            let v = self.0[self.1 % self.0.len()];
            self.1 += 1;
            v
        }
    }

    #[test]
    fn unit_draw_matches_swift_arithmetic() {
        // next(upperBound: 2^53 + 1) is the high word of v * (2^53 + 1).
        assert_eq!(unit_closed(&mut Fixed(vec![1], 0)), f64::EPSILON); // rand == 0
        assert_eq!(unit_closed(&mut Fixed(vec![u64::MAX], 0)), 1.0); // rand == 2^53
        let half = unit_closed(&mut Fixed(vec![1 << 63], 0));
        assert!((half - 0.5).abs() < 1e-15, "{half}");
        // Reject branch: low word below (2^64 - (2^53+1)) % (2^53+1) draws again.
        let mut f = Fixed(vec![2048, 1 << 63], 0);
        let v = unit_closed(&mut f);
        assert_eq!(f.1, 2, "rejected the first draw");
        assert!((v - 0.5).abs() < 1e-15);
        for _ in 0..1000 {
            let u = unit_closed(&mut ShuffleRng::from_entropy());
            assert!((f64::EPSILON..=1.0).contains(&u));
        }
    }
}
