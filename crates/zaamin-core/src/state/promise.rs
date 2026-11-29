//! Promise state machine (spec 01 §7.2, SQL form in §10.5–§10.6).

use super::PromiseState;

/// Whether the promise's run exists and is terminal, read under the run row lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPresence {
    /// No run row (never enqueued or deleted by retention).
    Absent,
    /// The run is `completed`, `failed` or `cancelled`.
    Terminal,
    /// Any other status.
    NonTerminal,
}

/// The parts of a promise row the state machine reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromiseView {
    /// Current state.
    pub state: PromiseState,
    /// `PromiseSettlement::digest()` of the stored settlement; `None` while pending.
    pub value_digest: Option<[u8; 32]>,
    /// Effective deadline (min of all given).
    pub deadline_at_ms: Option<i64>,
}

/// Decision for an external `resolve_promise` / `reject_promise`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveDecision {
    /// `ZaaminError::RunNotFound`.
    RunNotFound,
    /// `ZaaminError::RunTerminal`: the run is terminal and no settled row matches.
    RunTerminal,
    /// No row yet: insert it settled with `created_by_run = false`; `ResolveOutcome::Settled`.
    Insert,
    /// Pending before its deadline: settle; `ResolveOutcome::Settled`.
    Settle,
    /// Pending with its deadline passed by the store clock: settle `timed_out` (`settled_by = "zaamin:deadline"`)
    /// and answer `ResolveOutcome::Conflict(TimedOut)`.
    TimeOut,
    /// Already settled with the same state and value digest: `ResolveOutcome::Duplicate`.
    Duplicate,
    /// Already settled differently: `ResolveOutcome::Conflict(existing)`.
    Conflict,
}

impl ResolveDecision {
    /// True when the decision writes a settlement (so a run parked on the promise is requeued).
    #[must_use]
    pub fn settles(&self) -> bool {
        matches!(self, Self::Insert | Self::Settle | Self::TimeOut)
    }
}

/// True for a pending promise whose deadline is at or before `now_ms`.
#[must_use]
pub fn promise_expired(view: &PromiseView, now_ms: i64) -> bool {
    view.state == PromiseState::Pending && view.deadline_at_ms.is_some_and(|d| d <= now_ms)
}

/// Decides a resolve or reject (first write wins, G4). `new_digest` is the digest of the attempted settlement.
#[must_use]
pub fn decide_resolve(
    run: RunPresence,
    existing: Option<&PromiseView>,
    new_digest: &[u8; 32],
    now_ms: i64,
) -> ResolveDecision {
    if run == RunPresence::Absent {
        return ResolveDecision::RunNotFound;
    }
    match existing {
        None if run == RunPresence::Terminal => ResolveDecision::RunTerminal,
        None => ResolveDecision::Insert,
        Some(p) if p.state == PromiseState::Pending => {
            if run == RunPresence::Terminal {
                ResolveDecision::RunTerminal
            } else if promise_expired(p, now_ms) {
                ResolveDecision::TimeOut
            } else {
                ResolveDecision::Settle
            }
        }
        Some(p) if p.value_digest.as_ref() == Some(new_digest) => ResolveDecision::Duplicate,
        Some(_) => ResolveDecision::Conflict,
    }
}

/// The effective deadline after a `promise`/`await_promise` gives `new`: the minimum of all non-`None` deadlines.
#[must_use]
pub fn merge_deadline(old: Option<i64>, new: Option<i64>) -> Option<i64> {
    match (old, new) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Decision for the fenced `promise_create` / `promise_await` / `promise_peek` row update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwaitDecision {
    /// Already settled; return the stored settlement (deadline unchanged).
    Settled,
    /// Pending and due: settle `timed_out` now (same transaction), then return it.
    TimeOut {
        /// The effective deadline that passed.
        deadline_at_ms: i64,
    },
    /// Pending (or newly created pending) with this effective deadline. `promise_await` parks (or returns
    /// `Cancelled` under the fence); `promise_create` and `promise_peek` return `None`.
    Pending {
        /// Effective deadline to store.
        deadline_at_ms: Option<i64>,
    },
}

/// Decides the row update for a context promise operation. `requested` is the absolute deadline given by this call
/// (`None` for `peek_promise` and for `Deadline::None`); deadlines only shrink.
#[must_use]
pub fn decide_await(
    existing: Option<&PromiseView>,
    requested: Option<i64>,
    now_ms: i64,
) -> AwaitDecision {
    match existing {
        Some(p) if p.state.is_settled() => AwaitDecision::Settled,
        _ => {
            let deadline = merge_deadline(existing.and_then(|p| p.deadline_at_ms), requested);
            match deadline {
                Some(d) if d <= now_ms => AwaitDecision::TimeOut { deadline_at_ms: d },
                _ => AwaitDecision::Pending {
                    deadline_at_ms: deadline,
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(deadline: Option<i64>) -> PromiseView {
        PromiseView {
            state: PromiseState::Pending,
            value_digest: None,
            deadline_at_ms: deadline,
        }
    }

    fn settled(state: PromiseState, d: u8) -> PromiseView {
        PromiseView {
            state,
            value_digest: Some([d; 32]),
            deadline_at_ms: None,
        }
    }

    #[test]
    fn resolve_table() {
        let nd = [1u8; 32];
        use ResolveDecision as R;
        use RunPresence as P;
        assert_eq!(decide_resolve(P::Absent, None, &nd, 0), R::RunNotFound);
        assert_eq!(decide_resolve(P::Terminal, None, &nd, 0), R::RunTerminal);
        assert_eq!(decide_resolve(P::NonTerminal, None, &nd, 0), R::Insert);
        assert_eq!(
            decide_resolve(P::NonTerminal, Some(&pending(None)), &nd, 0),
            R::Settle
        );
        assert_eq!(
            decide_resolve(P::NonTerminal, Some(&pending(Some(10))), &nd, 9),
            R::Settle
        );
        assert_eq!(
            decide_resolve(P::NonTerminal, Some(&pending(Some(10))), &nd, 10),
            R::TimeOut
        );
        assert_eq!(
            decide_resolve(P::Terminal, Some(&pending(None)), &nd, 0),
            R::RunTerminal
        );
        assert_eq!(
            decide_resolve(
                P::NonTerminal,
                Some(&settled(PromiseState::Resolved, 1)),
                &nd,
                0
            ),
            R::Duplicate
        );
        assert_eq!(
            decide_resolve(
                P::Terminal,
                Some(&settled(PromiseState::Resolved, 1)),
                &nd,
                0
            ),
            R::Duplicate
        );
        assert_eq!(
            decide_resolve(
                P::NonTerminal,
                Some(&settled(PromiseState::Rejected, 2)),
                &nd,
                0
            ),
            R::Conflict
        );
        assert_eq!(
            decide_resolve(
                P::Terminal,
                Some(&settled(PromiseState::Cancelled, 3)),
                &nd,
                0
            ),
            R::Conflict
        );
        assert!(R::Insert.settles() && R::Settle.settles() && R::TimeOut.settles());
        assert!(!R::Duplicate.settles() && !R::Conflict.settles() && !R::RunTerminal.settles());
    }

    #[test]
    fn deadlines_only_shrink() {
        assert_eq!(merge_deadline(None, None), None);
        assert_eq!(merge_deadline(Some(5), None), Some(5));
        assert_eq!(merge_deadline(None, Some(7)), Some(7));
        assert_eq!(merge_deadline(Some(5), Some(7)), Some(5));
        assert_eq!(merge_deadline(Some(9), Some(7)), Some(7));
    }

    #[test]
    fn await_table() {
        assert_eq!(
            decide_await(None, None, 0),
            AwaitDecision::Pending {
                deadline_at_ms: None
            }
        );
        assert_eq!(
            decide_await(None, Some(10), 0),
            AwaitDecision::Pending {
                deadline_at_ms: Some(10)
            }
        );
        assert_eq!(
            decide_await(None, Some(10), 10),
            AwaitDecision::TimeOut { deadline_at_ms: 10 }
        );
        assert_eq!(
            decide_await(Some(&pending(Some(20))), Some(30), 0),
            AwaitDecision::Pending {
                deadline_at_ms: Some(20)
            }
        );
        assert_eq!(
            decide_await(Some(&pending(Some(20))), None, 25),
            AwaitDecision::TimeOut { deadline_at_ms: 20 }
        );
        assert_eq!(
            decide_await(Some(&settled(PromiseState::Resolved, 1)), Some(0), 99),
            AwaitDecision::Settled
        );
        assert!(promise_expired(&pending(Some(3)), 3));
        assert!(!promise_expired(&pending(Some(3)), 2));
        assert!(!promise_expired(&pending(None), i64::MAX));
        assert!(!promise_expired(
            &settled(PromiseState::Resolved, 1),
            i64::MAX
        ));
    }
}
