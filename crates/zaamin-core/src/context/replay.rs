//! The replay cursor and determinism check (spec 01 §5.8, G10).

use std::collections::BTreeMap;

use crate::ids::RunId;
use crate::interrupt::{DeterminismViolation, EntryFingerprint};
use crate::store::JournalEntry;

/// The journal loaded at claim, consumed position by position as the body requests operations.
#[derive(Debug, Default)]
pub(crate) struct Replay {
    /// Recorded entries not yet requested, by `seq`.
    recorded: BTreeMap<u32, JournalEntry>,
    /// The `seq` the next operation gets.
    next_seq: u32,
}

impl Replay {
    /// A cursor at seq 0 over `entries`.
    pub(crate) fn new(entries: Vec<JournalEntry>) -> Self {
        Self {
            recorded: entries.into_iter().map(|e| (e.seq, e)).collect(),
            next_seq: 0,
        }
    }

    /// The determinism check of the operation `offset` positions after the next one, without consuming anything: a
    /// recorded entry whose (kind, name, input hash) differs is a violation, and so is a missing entry when later
    /// ones are recorded (a hole: new code would run before recorded operations). No entry at the true end of the
    /// history is live execution.
    pub(crate) fn check(
        &self,
        run_id: RunId,
        offset: u32,
        requested: &EntryFingerprint,
    ) -> Result<(), Box<DeterminismViolation>> {
        let seq = self.next_seq.saturating_add(offset);
        let recorded = self.recorded.get(&seq).map(JournalEntry::fingerprint);
        let ok = match &recorded {
            Some(f) => f == requested,
            None => self.recorded.range(seq..).next().is_none(),
        };
        if ok {
            return Ok(());
        }
        Err(Box::new(DeterminismViolation {
            run_id,
            seq,
            recorded,
            requested: Some(requested.clone()),
        }))
    }

    /// Allocates the next seq for an operation with fingerprint `requested` and returns the recorded entry at that
    /// seq, if any. Violations: see [`Replay::check`].
    pub(crate) fn next(
        &mut self,
        run_id: RunId,
        requested: &EntryFingerprint,
    ) -> Result<(u32, Option<JournalEntry>), Box<DeterminismViolation>> {
        self.check(run_id, 0, requested)?;
        let seq = self.next_seq;
        self.next_seq = seq.saturating_add(1);
        Ok((seq, self.recorded.remove(&seq)))
    }

    /// After the body returned `Ok`: the first recorded entry the body never requested, as a violation.
    pub(crate) fn trailing(&self, run_id: RunId) -> Option<Box<DeterminismViolation>> {
        self.recorded.values().next().map(|e| {
            Box::new(DeterminismViolation {
                run_id,
                seq: e.seq,
                recorded: Some(e.fingerprint()),
                requested: None,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canon;
    use crate::state::{EntryKind, EntryState};

    fn rec(seq: u32, kind: EntryKind, name: &str) -> JournalEntry {
        JournalEntry {
            seq,
            kind,
            name: name.into(),
            input_hash: canon::digest(kind.as_str(), name, &serde_json::Value::Null),
            state: EntryState::Completed,
            output: None,
            attempt: 0,
            failure: None,
            retry_at_ms: None,
            wake_at_ms: None,
            started_at_ms: None,
            recorded_at_ms: 0,
            lease_epoch: 1,
        }
    }

    fn fp(kind: EntryKind, name: &str) -> EntryFingerprint {
        rec(0, kind, name).fingerprint()
    }

    #[test]
    fn cursor_matches_then_goes_live() {
        let run = RunId(uuid::Uuid::from_u128(1));
        let mut r = Replay::new(vec![
            rec(0, EntryKind::Now, ""),
            rec(1, EntryKind::Timer, "t"),
        ]);
        let (s0, e0) = r.next(run, &fp(EntryKind::Now, "")).unwrap();
        assert_eq!((s0, e0.map(|e| e.seq)), (0, Some(0)));
        assert!(
            r.trailing(run)
                .is_some_and(|v| v.seq == 1 && v.requested.is_none())
        );
        let (s1, e1) = r.next(run, &fp(EntryKind::Timer, "t")).unwrap();
        assert_eq!((s1, e1.is_some()), (1, true));
        let (s2, e2) = r.next(run, &fp(EntryKind::Step, "a")).unwrap();
        assert_eq!((s2, e2), (2, None));
        assert!(r.trailing(run).is_none());
    }

    #[test]
    fn mismatch_by_kind_name_or_hash() {
        let run = RunId(uuid::Uuid::from_u128(1));
        for requested in [
            fp(EntryKind::Random, ""),
            fp(EntryKind::Now, "x"),
            EntryFingerprint {
                input_hash: [9; 32],
                ..fp(EntryKind::Now, "")
            },
        ] {
            let mut r = Replay::new(vec![rec(0, EntryKind::Now, "")]);
            let v = r.next(run, &requested).unwrap_err();
            assert_eq!(v.seq, 0);
            assert_eq!(v.recorded, Some(fp(EntryKind::Now, "")));
            assert_eq!(v.requested, Some(requested));
        }
    }

    #[test]
    fn interior_hole_is_a_violation() {
        let run = RunId(uuid::Uuid::from_u128(1));
        let mut r = Replay::new(vec![
            rec(0, EntryKind::Now, ""),
            rec(2, EntryKind::Timer, "t"),
        ]);
        assert!(r.check(run, 0, &fp(EntryKind::Now, "")).is_ok());
        let step = fp(EntryKind::Step, "a");
        assert_eq!(r.check(run, 1, &step).unwrap_err().seq, 1);
        assert!(r.check(run, 3, &step).is_ok(), "beyond the end: live");
        r.next(run, &fp(EntryKind::Now, "")).unwrap();
        for _ in 0..2 {
            let v = r.next(run, &step).unwrap_err();
            assert_eq!(
                (v.seq, v.recorded, v.requested),
                (1, None, Some(step.clone()))
            );
        }
    }
}
