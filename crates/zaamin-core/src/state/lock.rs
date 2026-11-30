//! Per-key lock state machine (spec 01 §7.3, rules of §5.5, SQL form in §10.7).

use std::collections::VecDeque;

use crate::error::ZaaminError;
use crate::ids::RunId;

/// Decision for a fenced `lock_acquire` by run `me` at journal position `seq`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcquireDecision {
    /// Free key: insert the lock row, entry `completed`; `LockOutcome::Granted`.
    Grant,
    /// The key is already held by `me` with `acquire_seq == seq`: the hand-off happened while the run was parked,
    /// so the replayed acquire records the entry `completed`; `LockOutcome::Granted`.
    AlreadyGranted,
    /// Held by `me` from another seq: `ZaaminError::LockReentry` (the run fails).
    Reentry,
    /// Held by another run: append a FIFO waiter row, entry `waiting`, park; `LockOutcome::Parked`.
    Wait,
    /// Held by another run and the run's cancel was requested: entry `waiting`, no waiter row, no park;
    /// `LockOutcome::Cancelled` (spec 01 §5.6).
    CancelFenced,
}

/// Decides an acquire. `holder` is `(holder_run_id, acquire_seq)` of the lock row, if any.
#[must_use]
pub fn decide_acquire(
    holder: Option<(RunId, u32)>,
    me: RunId,
    seq: u32,
    cancel_requested: bool,
) -> AcquireDecision {
    match holder {
        None => AcquireDecision::Grant,
        Some((h, s)) if h == me && s == seq => AcquireDecision::AlreadyGranted,
        Some((h, _)) if h == me => AcquireDecision::Reentry,
        Some(_) if cancel_requested => AcquireDecision::CancelFenced,
        Some(_) => AcquireDecision::Wait,
    }
}

/// Decision for a release by the holder (or the holder reaching a terminal state).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseDecision {
    /// No waiters: delete the lock row.
    Free,
    /// Hand the key to the oldest waiter: lock row `(key, to, acquire_seq)`, delete its waiter row, requeue it
    /// (`RunEvent::LockGranted`).
    HandOff {
        /// The new holder.
        to: RunId,
        /// The journal position of its pending `lock_acquire`.
        acquire_seq: u32,
    },
}

/// Decides a release by `me`. `first_waiter` is the oldest waiter `(run_id, acquire_seq)`.
pub fn decide_release(
    holder: Option<RunId>,
    me: RunId,
    first_waiter: Option<(RunId, u32)>,
) -> Result<ReleaseDecision, ZaaminError> {
    if holder != Some(me) {
        return Err(ZaaminError::LockNotHeld);
    }
    Ok(match first_waiter {
        None => ReleaseDecision::Free,
        Some((to, acquire_seq)) => ReleaseDecision::HandOff { to, acquire_seq },
    })
}

/// Context-side check before acquiring `key` while holding `held` (spec 01 §5.5): re-entry is
/// [`ZaaminError::LockReentry`]; a key that does not sort strictly after every held key (byte order) is
/// [`ZaaminError::LockOrderViolation`].
pub fn check_lock_order(held: &[String], key: &str) -> Result<(), ZaaminError> {
    if held.iter().any(|h| h == key) {
        return Err(ZaaminError::LockReentry);
    }
    match held.iter().max_by(|a, b| a.as_bytes().cmp(b.as_bytes())) {
        Some(max) if key.as_bytes() <= max.as_bytes() => Err(ZaaminError::LockOrderViolation),
        _ => Ok(()),
    }
}

/// In-memory model of one key: holder and FIFO waiters. `MemJournal` and the crash fuzzer use it directly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyLock {
    holder: Option<(RunId, u32)>,
    waiters: VecDeque<(RunId, u32)>,
}

impl KeyLock {
    /// A free key with no waiters.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Current holder and its `acquire_seq`.
    #[must_use]
    pub fn holder(&self) -> Option<(RunId, u32)> {
        self.holder
    }

    /// Waiters in FIFO order with their `acquire_seq`.
    pub fn waiters(&self) -> impl Iterator<Item = (RunId, u32)> + '_ {
        self.waiters.iter().copied()
    }

    /// No holder and no waiters (the entry can be dropped).
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.holder.is_none() && self.waiters.is_empty()
    }

    /// Applies [`decide_acquire`]: `Grant` sets the holder, `Wait` appends `me` unless it already waits
    /// (idempotent like `ON CONFLICT DO NOTHING`); the other decisions change nothing.
    pub fn acquire(&mut self, me: RunId, seq: u32, cancel_requested: bool) -> AcquireDecision {
        let d = decide_acquire(self.holder, me, seq, cancel_requested);
        match d {
            AcquireDecision::Grant => self.holder = Some((me, seq)),
            AcquireDecision::Wait if !self.waiters.iter().any(|(r, _)| *r == me) => {
                self.waiters.push_back((me, seq))
            }
            _ => {}
        }
        d
    }

    /// Applies [`decide_release`]: frees the key or hands it to the oldest waiter.
    pub fn release(&mut self, me: RunId) -> Result<ReleaseDecision, ZaaminError> {
        let d = decide_release(
            self.holder.map(|(h, _)| h),
            me,
            self.waiters.front().copied(),
        )?;
        match d {
            ReleaseDecision::Free => self.holder = None,
            ReleaseDecision::HandOff { to, acquire_seq } => {
                self.waiters.pop_front();
                self.holder = Some((to, acquire_seq));
            }
        }
        Ok(d)
    }

    /// Removes `run` from the waiters (the waiter was cancelled or reached a terminal state). Returns whether it
    /// was waiting.
    pub fn remove_waiter(&mut self, run: RunId) -> bool {
        let before = self.waiters.len();
        self.waiters.retain(|(r, _)| *r != run);
        self.waiters.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(n: u128) -> RunId {
        RunId(uuid::Uuid::from_u128(n))
    }

    #[test]
    fn acquire_decisions() {
        assert_eq!(decide_acquire(None, r(1), 0, false), AcquireDecision::Grant);
        assert_eq!(decide_acquire(None, r(1), 0, true), AcquireDecision::Grant);
        assert_eq!(
            decide_acquire(Some((r(1), 4)), r(1), 4, false),
            AcquireDecision::AlreadyGranted
        );
        assert_eq!(
            decide_acquire(Some((r(1), 4)), r(1), 9, false),
            AcquireDecision::Reentry
        );
        assert_eq!(
            decide_acquire(Some((r(2), 4)), r(1), 9, false),
            AcquireDecision::Wait
        );
        assert_eq!(
            decide_acquire(Some((r(2), 4)), r(1), 9, true),
            AcquireDecision::CancelFenced
        );
    }

    #[test]
    fn release_decisions() {
        assert_eq!(
            decide_release(None, r(1), None),
            Err(ZaaminError::LockNotHeld)
        );
        assert_eq!(
            decide_release(Some(r(2)), r(1), None),
            Err(ZaaminError::LockNotHeld)
        );
        assert_eq!(
            decide_release(Some(r(1)), r(1), None),
            Ok(ReleaseDecision::Free)
        );
        assert_eq!(
            decide_release(Some(r(1)), r(1), Some((r(3), 7))),
            Ok(ReleaseDecision::HandOff {
                to: r(3),
                acquire_seq: 7
            })
        );
    }

    #[test]
    fn lock_order() {
        let held = vec!["a".to_owned(), "c".to_owned()];
        assert_eq!(check_lock_order(&held, "c"), Err(ZaaminError::LockReentry));
        assert_eq!(
            check_lock_order(&held, "b"),
            Err(ZaaminError::LockOrderViolation)
        );
        assert_eq!(check_lock_order(&held, "ca"), Ok(()));
        assert_eq!(check_lock_order(&[], "a"), Ok(()));
    }

    #[test]
    fn fifo_three_waiters() {
        let mut k = KeyLock::new();
        assert!(k.is_idle());
        assert_eq!(k.acquire(r(1), 0, false), AcquireDecision::Grant);
        assert_eq!(k.acquire(r(2), 1, false), AcquireDecision::Wait);
        assert_eq!(k.acquire(r(3), 2, false), AcquireDecision::Wait);
        assert_eq!(k.acquire(r(4), 3, false), AcquireDecision::Wait);
        assert_eq!(k.acquire(r(2), 1, false), AcquireDecision::Wait); // idempotent
        assert_eq!(k.acquire(r(5), 1, true), AcquireDecision::CancelFenced);
        assert_eq!(
            k.waiters().map(|w| w.0).collect::<Vec<_>>(),
            [r(2), r(3), r(4)]
        );
        assert_eq!(
            k.release(r(1)),
            Ok(ReleaseDecision::HandOff {
                to: r(2),
                acquire_seq: 1
            })
        );
        assert_eq!(k.holder(), Some((r(2), 1)));
        // The handed-off run replays its acquire at the same seq.
        assert_eq!(k.acquire(r(2), 1, false), AcquireDecision::AlreadyGranted);
        assert!(k.remove_waiter(r(3)));
        assert!(!k.remove_waiter(r(3)));
        assert_eq!(k.release(r(1)), Err(ZaaminError::LockNotHeld));
        assert_eq!(
            k.release(r(2)),
            Ok(ReleaseDecision::HandOff {
                to: r(4),
                acquire_seq: 3
            })
        );
        assert_eq!(k.release(r(4)), Ok(ReleaseDecision::Free));
        assert!(k.is_idle());
    }
}
