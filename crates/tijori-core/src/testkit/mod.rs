//! Test support (feature `testkit`, spec 04 §1). Only dev-dependency edges enable the feature (spec 00 R8);
//! inside this crate it is also compiled for `cfg(test)`.
//!
//! - [`FixedClock`], [`SeededEntropy`], [`SeqIdGen`]: deterministic time, randomness and ids (never for
//!   production).
//! - [`RecordingObserver`]: keeps every [`VaultEvent`].
//! - [`contract`] and [`assert_vault_store_contract!`](crate::assert_vault_store_contract): the `VaultStore`
//!   contract of spec 04 §14.

pub mod contract;

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use sha2::{Digest, Sha256};

use crate::error::TijoriError;
use crate::events::VaultEvent;
use crate::inject::{Clock, EntropySource, IdGen, VaultObserver};

/// A settable clock.
#[derive(Debug, Default)]
pub struct FixedClock(AtomicI64);

impl FixedClock {
    /// A clock at `ms`.
    pub fn new(ms: i64) -> Self {
        FixedClock(AtomicI64::new(ms))
    }

    /// Sets the time.
    pub fn set_ms(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
    }

    /// Moves the time forward.
    pub fn advance_ms(&self, delta: i64) {
        self.0.fetch_add(delta, Ordering::SeqCst);
    }
}

impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// `SHA-256(seed ‖ u64 counter)` stream. Deterministic; never for production.
#[derive(Debug)]
pub struct SeededEntropy {
    seed: [u8; 32],
    counter: Mutex<u64>,
    fail: std::sync::atomic::AtomicBool,
}

impl SeededEntropy {
    /// A stream from `seed`.
    pub fn new(seed: u64) -> Self {
        let mut s = [0u8; 32];
        s[..8].copy_from_slice(&seed.to_be_bytes());
        SeededEntropy {
            seed: s,
            counter: Mutex::new(0),
            fail: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Makes every later `fill` fail (or succeed again).
    pub fn set_failing(&self, fail: bool) {
        self.fail.store(fail, Ordering::SeqCst);
    }
}

impl EntropySource for SeededEntropy {
    fn fill(&self, buf: &mut [u8]) -> Result<(), TijoriError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(TijoriError::Entropy);
        }
        let mut c = self.counter.lock().unwrap_or_else(PoisonError::into_inner);
        for chunk in buf.chunks_mut(32) {
            let mut h = Sha256::new();
            h.update(self.seed);
            h.update(c.to_be_bytes());
            *c += 1;
            let d = h.finalize();
            chunk.copy_from_slice(&d[..chunk.len()]);
        }
        Ok(())
    }
}

/// Sequential UUIDs with the version-7 bits set, starting from `prefix`.
#[derive(Debug)]
pub struct SeqIdGen {
    prefix: u64,
    next: AtomicU64,
}

impl SeqIdGen {
    /// A generator whose ids start with `prefix`.
    pub fn new(prefix: u64) -> Self {
        SeqIdGen {
            prefix,
            next: AtomicU64::new(1),
        }
    }
}

impl IdGen for SeqIdGen {
    fn new_id(&self) -> uuid::Uuid {
        let n = self.next.fetch_add(1, Ordering::SeqCst);
        let hi = (self.prefix & 0xffff_ffff_ffff_0fff) | 0x7000;
        let lo = (n & 0x3fff_ffff_ffff_ffff) | 0x8000_0000_0000_0000;
        uuid::Uuid::from_u64_pair(hi, lo)
    }
}

/// Keeps every event.
#[derive(Debug, Default)]
pub struct RecordingObserver(Mutex<Vec<VaultEvent>>);

impl RecordingObserver {
    /// An empty recorder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Every event so far.
    pub fn events(&self) -> Vec<VaultEvent> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Drops the recorded events.
    pub fn clear(&self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

impl VaultObserver for RecordingObserver {
    fn on_event(&self, ev: &VaultEvent) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(ev.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_entropy_is_deterministic() {
        let a = SeededEntropy::new(1);
        let b = SeededEntropy::new(1);
        let mut x = [0u8; 40];
        let mut y = [0u8; 40];
        a.fill(&mut x).unwrap();
        b.fill(&mut y).unwrap();
        assert_eq!(x, y);
        a.fill(&mut x).unwrap();
        assert_ne!(x, y);
        a.set_failing(true);
        assert_eq!(a.fill(&mut x), Err(TijoriError::Entropy));
    }

    #[test]
    fn seq_ids_and_clock() {
        let g = SeqIdGen::new(0x0190_f3c2_0000_0000);
        let a = g.new_id();
        let b = g.new_id();
        assert_ne!(a, b);
        assert_eq!(a.get_version_num(), 7);
        let c = FixedClock::new(5);
        c.advance_ms(5);
        assert_eq!(c.now_ms(), 10);
        c.set_ms(1);
        assert_eq!(c.now_ms(), 1);
        let o = RecordingObserver::new();
        o.on_event(&VaultEvent::CheckpointWritten { counter: 1 });
        assert_eq!(o.events().len(), 1);
        o.clear();
        assert!(o.events().is_empty());
    }
}
