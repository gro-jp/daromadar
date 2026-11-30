//! Deterministic clock, ids and entropy for tests (spec 01 §13.1).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::oneshot;

use crate::error::ZaaminError;
use crate::inject::{Clock, Entropy, IdGen, Sleeper};

/// A manually advanced clock that is also a [`Sleeper`]: `sleep_ms` completes when the clock is advanced past the
/// sleeper's deadline. No real time passes.
#[derive(Debug)]
pub struct SimulatedClock {
    now: AtomicI64,
    /// Sleepers by (deadline, registration order). The mutex also serializes advancing with registering, so a
    /// sleeper registered concurrently with an advance is never missed.
    sleepers: Mutex<BTreeMap<(i64, u64), oneshot::Sender<()>>>,
    next_sleeper: AtomicU64,
}

impl SimulatedClock {
    /// A clock at `start_ms`.
    #[must_use]
    pub fn new(start_ms: i64) -> Arc<Self> {
        Arc::new(Self {
            now: AtomicI64::new(start_ms),
            sleepers: Mutex::new(BTreeMap::new()),
            next_sleeper: AtomicU64::new(0),
        })
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<(i64, u64), oneshot::Sender<()>>> {
        self.sleepers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Moves the clock forward by `ms` and wakes sleepers whose deadline is `<=` the new time.
    pub fn advance_ms(&self, ms: u64) {
        let mut sleepers = self.lock();
        let delta = i64::try_from(ms).unwrap_or(i64::MAX);
        let now = self.now.load(Ordering::SeqCst).saturating_add(delta);
        self.now.store(now, Ordering::SeqCst);
        Self::wake_due(&mut sleepers, now);
    }

    /// Sets the clock to `ms` (`ClockBackwards` if earlier than now) and wakes due sleepers.
    pub fn set_ms(&self, ms: i64) -> Result<(), ZaaminError> {
        let mut sleepers = self.lock();
        if ms < self.now.load(Ordering::SeqCst) {
            return Err(ZaaminError::ClockBackwards);
        }
        self.now.store(ms, Ordering::SeqCst);
        Self::wake_due(&mut sleepers, ms);
        Ok(())
    }

    /// Number of sleepers not yet woken (including ones whose future was dropped).
    #[must_use]
    pub fn pending_sleepers(&self) -> usize {
        self.lock().len()
    }

    /// Earliest deadline of a pending sleeper.
    #[must_use]
    pub fn next_sleeper_deadline(&self) -> Option<i64> {
        self.lock().keys().next().map(|(d, _)| *d)
    }

    fn wake_due(sleepers: &mut BTreeMap<(i64, u64), oneshot::Sender<()>>, now: i64) {
        let later = sleepers.split_off(&(now.saturating_add(1), 0));
        for (_, tx) in std::mem::replace(sleepers, later) {
            let _ = tx.send(()); // a dropped sleeper is fine
        }
    }
}

impl Clock for SimulatedClock {
    fn now_ms(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl Sleeper for SimulatedClock {
    async fn sleep_ms(&self, ms: u64) {
        let rx = {
            let mut sleepers = self.lock();
            let now = self.now.load(Ordering::SeqCst);
            let deadline = now.saturating_add(i64::try_from(ms).unwrap_or(i64::MAX));
            if deadline <= now {
                return;
            }
            let (tx, rx) = oneshot::channel();
            sleepers.insert(
                (deadline, self.next_sleeper.fetch_add(1, Ordering::SeqCst)),
                tx,
            );
            rx
        };
        let _ = rx.await;
    }
}

/// Sequential ids `00000000-0000-7000-8000-<n as 12 hex digits>`, n = 1, 2, … (version 7 and RFC 9562 variant
/// bits set, never nil, increasing).
#[derive(Debug, Default)]
pub struct SeqIdGen {
    next: AtomicU64,
}

impl SeqIdGen {
    /// A generator whose first id ends in 1.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The id the `n`-th call returns (1-based).
    #[must_use]
    pub fn id(n: u64) -> uuid::Uuid {
        const V7_VARIANT: u128 = 0x0000_0000_0000_7000_8000_0000_0000_0000;
        uuid::Uuid::from_u128(V7_VARIANT | u128::from(n & 0x0000_FFFF_FFFF_FFFF))
    }
}

impl IdGen for SeqIdGen {
    fn new_uuid(&self) -> uuid::Uuid {
        Self::id(self.next.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

/// Deterministic entropy: SplitMix64 over `seed + n`.
#[derive(Debug, Default)]
pub struct SeqEntropy {
    seed: u64,
    n: AtomicU64,
}

impl SeqEntropy {
    /// A source with the given seed.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self {
            seed,
            n: AtomicU64::new(0),
        }
    }
}

impl Entropy for SeqEntropy {
    fn next_u64(&self) -> u64 {
        let n = self.n.fetch_add(1, Ordering::SeqCst);
        let mut z = self
            .seed
            .wrapping_add(n.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_moves_forward_only() {
        let c = SimulatedClock::new(1_000);
        assert_eq!(c.now_ms(), 1_000);
        c.advance_ms(5);
        assert_eq!(c.now_ms(), 1_005);
        assert_eq!(c.set_ms(1_004), Err(ZaaminError::ClockBackwards));
        c.set_ms(2_000).unwrap();
        assert_eq!(c.now_ms(), 2_000);
        c.advance_ms(u64::MAX);
        assert_eq!(c.now_ms(), i64::MAX);
    }

    #[tokio::test]
    async fn sleepers_wake_on_advance() {
        let c = SimulatedClock::new(0);
        c.sleep_ms(0).await; // immediate
        let a = tokio::spawn({
            let c = Arc::clone(&c);
            async move { c.sleep_ms(10).await }
        });
        let b = tokio::spawn({
            let c = Arc::clone(&c);
            async move { c.sleep_ms(20).await }
        });
        while c.pending_sleepers() < 2 {
            tokio::task::yield_now().await;
        }
        assert_eq!(c.next_sleeper_deadline(), Some(10));
        c.advance_ms(9);
        assert_eq!(c.pending_sleepers(), 2);
        c.advance_ms(1);
        a.await.unwrap();
        assert_eq!(c.pending_sleepers(), 1);
        c.set_ms(25).unwrap();
        b.await.unwrap();
        assert_eq!(c.pending_sleepers(), 0);
        assert_eq!(c.next_sleeper_deadline(), None);
    }

    #[test]
    fn seq_ids_and_entropy() {
        let g = SeqIdGen::new();
        let a = g.new_uuid();
        let b = g.new_uuid();
        assert_eq!(a.to_string(), "00000000-0000-7000-8000-000000000001");
        assert_eq!(b, SeqIdGen::id(2));
        assert!(a < b);
        assert_eq!(a.get_version_num(), 7);
        let e1 = SeqEntropy::new(7);
        let e2 = SeqEntropy::new(7);
        let xs: Vec<u64> = (0..4).map(|_| e1.next_u64()).collect();
        let ys: Vec<u64> = (0..4).map(|_| e2.next_u64()).collect();
        assert_eq!(xs, ys);
        assert_ne!(xs[0], xs[1]);
        assert_ne!(SeqEntropy::new(8).next_u64(), xs[0]);
    }
}
