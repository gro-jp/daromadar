//! Deterministic clock and ids for tests.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use crate::inject::{Clock, IdGen};

/// A manually set clock.
#[derive(Debug, Default)]
pub struct SimulatedClock {
    now: AtomicI64,
}

impl SimulatedClock {
    /// A clock at `start_ms`.
    #[must_use]
    pub fn new(start_ms: i64) -> Self {
        Self {
            now: AtomicI64::new(start_ms),
        }
    }

    /// Moves the clock by `ms` (saturating).
    pub fn advance_ms(&self, ms: i64) {
        let now = self.now.load(Ordering::SeqCst).saturating_add(ms);
        self.now.store(now, Ordering::SeqCst);
    }

    /// Sets the clock (it may go backwards: the engine clamps revision times, D-03-5).
    pub fn set_ms(&self, ms: i64) {
        self.now.store(ms, Ordering::SeqCst);
    }
}

impl Clock for SimulatedClock {
    fn now_ms(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_and_ids_are_deterministic() {
        let c = SimulatedClock::new(10);
        c.advance_ms(5);
        assert_eq!(c.now_ms(), 15);
        c.set_ms(3);
        assert_eq!(c.now_ms(), 3);
        let ids = SeqIdGen::new();
        assert_eq!(ids.new_uuid(), SeqIdGen::id(1));
        assert_eq!(ids.new_uuid(), SeqIdGen::id(2));
        assert_eq!(SeqIdGen::id(1).get_version_num(), 7);
        assert!(SeqIdGen::id(1) < SeqIdGen::id(2));
    }
}
