//! Test support (feature `testkit`, spec 02 §21–§22): a manual clock and the clustered data generator of the recall
//! protocol. Only dev edges enable the feature (spec 00 R8).

use std::sync::atomic::{AtomicI64, Ordering};

use crate::clock::Clock;
use crate::rng::SplitMix64;
use crate::types::PointId;

/// A clock that only moves when told to.
#[derive(Debug, Default)]
pub struct ManualClock {
    now: AtomicI64,
}

impl ManualClock {
    /// A clock at `start_ms`.
    #[must_use]
    pub fn new(start_ms: i64) -> Self {
        Self {
            now: AtomicI64::new(start_ms),
        }
    }

    /// Moves the clock by `delta_ms`.
    pub fn advance_ms(&self, delta_ms: i64) {
        self.now.fetch_add(delta_ms, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }
}

/// Clustered test vectors (§22 protocol step 1): `centres` cluster centres uniform on the unit sphere, each point a
/// centre plus N(0, sigma²) per component; with `dot_scale`, each point is scaled by a factor uniform in [0.5, 1.5].
/// Ids are UUIDs from the same stream. Returns `(id, vector, cluster)`.
#[must_use]
pub fn clustered(
    seed: u64,
    n: usize,
    dim: usize,
    centres: usize,
    sigma: f64,
    dot_scale: bool,
) -> Vec<(PointId, Vec<f32>, usize)> {
    let mut g = SplitMix64::new(seed);
    let centres = centres.max(1);
    let cs: Vec<Vec<f64>> = (0..centres)
        .map(|_| {
            let mut c: Vec<f64> = (0..dim).map(|_| g.next_normal()).collect();
            let norm = c
                .iter()
                .map(|x| x * x)
                .sum::<f64>()
                .sqrt()
                .max(f64::MIN_POSITIVE);
            for x in &mut c {
                *x /= norm;
            }
            c
        })
        .collect();
    (0..n)
        .map(|_| {
            let k = usize::try_from(g.below(u64::try_from(centres).unwrap_or(1))).unwrap_or(0);
            let scale = if dot_scale { 0.5 + g.next_f64() } else { 1.0 };
            let v: Vec<f32> = cs[k]
                .iter()
                .map(|c| crate::quant::f64_to_f32((c + sigma * g.next_normal()) * scale))
                .collect();
            let id = PointId::from_u128(u128::from(g.next_u64()) << 64 | u128::from(g.next_u64()));
            (id, v, k)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_clock_moves_only_when_told() {
        let c = ManualClock::new(5);
        assert_eq!(c.now_ms(), 5);
        c.advance_ms(10);
        assert_eq!(c.now_ms(), 15);
        assert_eq!(ManualClock::default().now_ms(), 0);
    }

    #[test]
    fn clustered_is_deterministic_and_shaped() {
        let a = clustered(1, 50, 8, 4, 0.15, true);
        let b = clustered(1, 50, 8, 4, 0.15, true);
        assert_eq!(a, b);
        assert_eq!(a.len(), 50);
        assert!(
            a.iter()
                .all(|(_, v, k)| v.len() == 8 && *k < 4 && v.iter().all(|x| x.is_finite()))
        );
        assert_ne!(a, clustered(2, 50, 8, 4, 0.15, false));
    }
}
