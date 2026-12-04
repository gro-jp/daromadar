//! The `after` queue (spec 08 §3.2, §6.3): best-effort appends retried from a bounded in-memory queue.
//!
//! [`AfterQueue`] is a pure structure with no task and no clock of its own. The daemon owns the one instance and
//! drives it with its injected `Clock`: it [`push`](AfterQueue::push)es each `after`-class event, takes the entries
//! that are due with [`take_due`](AfterQueue::take_due), appends each through `AuditLog::append`, publishes
//! `AuditChanged` after each commit, and hands a failed entry back with [`retry`](AfterQueue::retry). Retries back
//! off from 1 s to 30 s, and none falls due later than 5 minutes after the entry was queued; an entry still failing
//! then is dropped and counted, and so is an entry pushed while the queue is full. `daromadar doctor` shows the
//! count ([`AfterQueue::dropped`]).

use std::collections::VecDeque;

use crate::{AuditTarget, NewAuditEvent};

/// The first retry delay (spec 08 §6.3).
pub const RETRY_FIRST_MS: i64 = 1_000;
/// The longest retry delay (spec 08 §6.3).
pub const RETRY_MAX_MS: i64 = 30_000;
/// How long an entry is retried after it was queued (spec 08 §3.2, §6.3).
pub const MAX_AGE_MS: i64 = 5 * 60 * 1_000;

/// One queued `after` append.
#[derive(Clone, Debug, PartialEq)]
pub struct AfterEntry {
    pub target: AuditTarget,
    pub event: NewAuditEvent,
    /// When it was first queued.
    pub queued_at_ms: i64,
    /// Failed attempts so far.
    pub attempts: u32,
}

/// The bounded queue of `after` appends (spec 08 §3.2).
#[derive(Clone, Debug)]
pub struct AfterQueue {
    capacity: usize,
    /// `(due_at_ms, entry)` in the order the entries were pushed or handed back.
    waiting: VecDeque<(i64, AfterEntry)>,
    dropped: u64,
}

impl AfterQueue {
    /// An empty queue holding at most `capacity` entries (`audit.after_queue_max`, default 1,000).
    pub fn new(capacity: usize) -> AfterQueue {
        AfterQueue {
            capacity,
            waiting: VecDeque::new(),
            dropped: 0,
        }
    }

    /// Queues an append, due at once. Returns `false` and counts it as dropped when the queue is full.
    pub fn push(&mut self, target: AuditTarget, event: NewAuditEvent, now_ms: i64) -> bool {
        let entry = AfterEntry {
            target,
            event,
            queued_at_ms: now_ms,
            attempts: 0,
        };
        self.enqueue(now_ms, entry)
    }

    fn enqueue(&mut self, due_at_ms: i64, entry: AfterEntry) -> bool {
        if self.waiting.len() >= self.capacity {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        self.waiting.push_back((due_at_ms, entry));
        true
    }

    /// Takes every entry due at `now_ms`, in queue order. The caller appends each and hands a failure back with
    /// [`retry`](Self::retry).
    pub fn take_due(&mut self, now_ms: i64) -> Vec<AfterEntry> {
        let (due, waiting): (VecDeque<_>, VecDeque<_>) = std::mem::take(&mut self.waiting)
            .into_iter()
            .partition(|(at, _)| *at <= now_ms);
        self.waiting = waiting;
        due.into_iter().map(|(_, e)| e).collect()
    }

    /// Hands back an entry whose append failed at `now_ms`: it is due again after 1 s, 2 s, 4 s, … up to 30 s per
    /// failed attempt, but never later than 5 minutes after it was queued, so the last attempt falls inside the
    /// retry window (spec 08 §6.3). Returns `false` and counts it as dropped when it was queued 5 minutes ago or
    /// more, or when the queue is full.
    pub fn retry(&mut self, mut entry: AfterEntry, now_ms: i64) -> bool {
        entry.attempts = entry.attempts.saturating_add(1);
        if now_ms.saturating_sub(entry.queued_at_ms) >= MAX_AGE_MS {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        let due = now_ms
            .saturating_add(backoff_ms(entry.attempts))
            .min(entry.queued_at_ms.saturating_add(MAX_AGE_MS));
        self.enqueue(due, entry)
    }

    /// Entries dropped so far (full queue or retries over), for the log line and `daromadar doctor`.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// The number of waiting entries.
    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    /// `true` when nothing waits.
    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    /// When the next entry falls due, if any waits.
    pub fn next_due_ms(&self) -> Option<i64> {
        self.waiting.iter().map(|(at, _)| *at).min()
    }
}

/// The delay after the `attempts`-th failure: 1 s doubled per further failure, at most 30 s.
fn backoff_ms(attempts: u32) -> i64 {
    let doublings = attempts.saturating_sub(1).min(15);
    (RETRY_FIRST_MS << doublings).min(RETRY_MAX_MS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AuditEvent;
    use crate::payloads::{DaemonStopReason, DaemonStopped};

    fn event() -> NewAuditEvent {
        NewAuditEvent {
            event: AuditEvent::from(DaemonStopped {
                reason: DaemonStopReason::Sigterm,
            }),
            run_id: None,
            actor_id: None,
        }
    }

    #[test]
    fn a_pushed_entry_is_due_at_once() {
        let mut q = AfterQueue::new(10);
        assert!(q.is_empty());
        assert!(q.push(AuditTarget::AllWorkspaces, event(), 1_000));
        assert_eq!((q.len(), q.next_due_ms()), (1, Some(1_000)));
        assert!(q.take_due(999).is_empty());
        let due = q.take_due(1_000);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].target, AuditTarget::AllWorkspaces);
        assert_eq!((due[0].queued_at_ms, due[0].attempts), (1_000, 0));
        assert!(q.is_empty());
        assert_eq!(q.next_due_ms(), None);
    }

    #[test]
    fn retries_back_off_from_1s_to_30s() {
        let mut q = AfterQueue::new(10);
        q.push(AuditTarget::AllWorkspaces, event(), 0);
        let mut now = 0;
        let mut delays = Vec::new();
        for _ in 0..8 {
            let entry = q.take_due(now).pop().unwrap();
            assert!(q.retry(entry, now));
            let due = q.next_due_ms().unwrap();
            delays.push(due - now);
            now = due;
        }
        assert_eq!(
            delays,
            [1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000]
        );
        assert_eq!(q.take_due(now)[0].attempts, 8);
        assert_eq!(backoff_ms(u32::MAX), RETRY_MAX_MS);
    }

    #[test]
    fn an_entry_failing_for_5_minutes_is_dropped() {
        let mut q = AfterQueue::new(10);
        q.push(AuditTarget::AllWorkspaces, event(), 0);
        let entry = q.take_due(0).pop().unwrap();
        assert!(q.retry(entry, MAX_AGE_MS - 1));
        let entry = q.take_due(i64::MAX).pop().unwrap();
        assert!(!q.retry(entry, MAX_AGE_MS));
        assert!(q.is_empty());
        assert_eq!(q.dropped(), 1);
    }

    #[test]
    fn no_retry_falls_due_after_the_5_minutes() {
        let mut q = AfterQueue::new(10);
        q.push(AuditTarget::AllWorkspaces, event(), 0);
        let mut attempts_at = Vec::new();
        let mut now = 0;
        loop {
            attempts_at.push(now);
            let entry = q.take_due(now).pop().unwrap();
            if !q.retry(entry, now) {
                break;
            }
            now = q.next_due_ms().unwrap();
            assert!(now <= MAX_AGE_MS, "due at {now} ms, after the 5 minutes");
        }
        // The attempt after 271 s would be due at 301 s; it is cut to the 5-minute mark, and its failure drops it.
        assert_eq!(attempts_at[attempts_at.len() - 2..], [271_000, MAX_AGE_MS]);
        assert_eq!((q.len(), q.dropped()), (0, 1));
    }

    #[test]
    fn a_full_queue_drops_and_counts() {
        let mut q = AfterQueue::new(2);
        assert!(q.push(AuditTarget::AllWorkspaces, event(), 0));
        assert!(q.push(AuditTarget::AllWorkspaces, event(), 1));
        assert!(!q.push(AuditTarget::AllWorkspaces, event(), 2));
        assert_eq!((q.len(), q.dropped()), (2, 1));
        // A retry into a full queue is dropped too.
        let first = q.take_due(0).pop().unwrap();
        assert!(q.push(AuditTarget::AllWorkspaces, event(), 3));
        assert!(!q.retry(first, 3));
        assert_eq!(q.dropped(), 2);
    }

    #[test]
    fn due_entries_come_in_queue_order_and_later_ones_wait() {
        let mut q = AfterQueue::new(10);
        q.push(AuditTarget::AllWorkspaces, event(), 5);
        q.push(AuditTarget::AllWorkspaces, event(), 1);
        q.push(AuditTarget::AllWorkspaces, event(), 9);
        let due = q.take_due(5);
        assert_eq!(
            due.iter().map(|e| e.queued_at_ms).collect::<Vec<_>>(),
            [5, 1]
        );
        assert_eq!((q.len(), q.next_due_ms()), (1, Some(9)));
    }
}
