//! Journal entry state machine (spec 01 §7.4).

use super::{EntryKind, EntryState};
use crate::error::ZaaminError;

/// Whether an entry of `kind` may move from `from` (`None` = no row yet) to `to`.
///
/// Rewriting a row with its current state is allowed only where the table lists it (`retry_wait → retry_wait`);
/// idempotent re-inserts of a byte-identical row are handled by the stores' conflict rule, not here.
#[must_use]
pub fn entry_transition_allowed(kind: EntryKind, from: Option<EntryState>, to: EntryState) -> bool {
    use EntryKind as K;
    use EntryState as S;
    match kind {
        K::Step => matches!(
            (from, to),
            (
                None | Some(S::RetryWait),
                S::Completed | S::Failed | S::RetryWait
            )
        ),
        K::StepAmo => matches!(
            (from, to),
            (None, S::Started)
                | (
                    Some(S::Started),
                    S::Completed | S::Failed | S::Indeterminate
                )
        ),
        K::Timer => matches!(
            (from, to),
            (None, S::Waiting | S::Fired) | (Some(S::Waiting), S::Fired)
        ),
        K::PromiseAwait | K::LockAcquire => {
            matches!(
                (from, to),
                (None, S::Waiting | S::Completed) | (Some(S::Waiting), S::Completed)
            )
        }
        K::Now
        | K::Random
        | K::NewId
        | K::PromiseCreate
        | K::PromisePeek
        | K::LockRelease
        | K::Child => {
            matches!((from, to), (None, S::Completed))
        }
    }
}

/// [`entry_transition_allowed`] as a `Result` ([`ZaaminError::InvalidEntryTransition`]).
pub fn validate_entry_transition(
    kind: EntryKind,
    from: Option<EntryState>,
    to: EntryState,
) -> Result<(), ZaaminError> {
    if entry_transition_allowed(kind, from, to) {
        Ok(())
    } else {
        Err(ZaaminError::InvalidEntryTransition)
    }
}

/// The entry argument of a kind-specific `LeaseToken` method (spec 01 §8): its kind must be `want` and, when
/// `states` is not empty, its state one of `states`. Otherwise [`ZaaminError::InvalidEntryTransition`], in every
/// store, checked after the fence.
pub fn require_entry(
    kind: EntryKind,
    state: EntryState,
    want: EntryKind,
    states: &[EntryState],
) -> Result<(), ZaaminError> {
    if kind == want && (states.is_empty() || states.contains(&state)) {
        Ok(())
    } else {
        Err(ZaaminError::InvalidEntryTransition)
    }
}

/// The entry argument of `record_step_result`: a `step` or `step_amo` entry that is `completed` (without a
/// failure) or `failed` (with one); otherwise [`ZaaminError::InvalidEntryTransition`].
pub fn require_step_result(
    kind: EntryKind,
    state: EntryState,
    has_failure: bool,
) -> Result<(), ZaaminError> {
    let ok = matches!(kind, EntryKind::Step | EntryKind::StepAmo)
        && matches!(state, EntryState::Completed | EntryState::Failed)
        && (state == EntryState::Failed) == has_failure;
    if ok {
        Ok(())
    } else {
        Err(ZaaminError::InvalidEntryTransition)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_arguments() {
        use EntryKind as K;
        use EntryState as S;
        let iet = Err(ZaaminError::InvalidEntryTransition);
        assert_eq!(require_entry(K::Timer, S::Waiting, K::Timer, &[]), Ok(()));
        assert_eq!(require_entry(K::Step, S::Waiting, K::Timer, &[]), iet);
        assert_eq!(
            require_entry(K::StepAmo, S::Started, K::StepAmo, &[S::Started]),
            Ok(())
        );
        assert_eq!(
            require_entry(K::StepAmo, S::Completed, K::StepAmo, &[S::Started]),
            iet
        );
        assert_eq!(require_step_result(K::Step, S::Completed, false), Ok(()));
        assert_eq!(require_step_result(K::StepAmo, S::Failed, true), Ok(()));
        assert_eq!(require_step_result(K::Step, S::Failed, false), iet);
        assert_eq!(require_step_result(K::Step, S::Completed, true), iet);
        assert_eq!(require_step_result(K::Step, S::RetryWait, false), iet);
        assert_eq!(require_step_result(K::Timer, S::Completed, false), iet);
    }

    /// Every allowed (kind, from, to) triple of spec 01 §7.4; everything else must be rejected.
    fn allowed() -> Vec<(EntryKind, Option<EntryState>, EntryState)> {
        use EntryKind as K;
        use EntryState as S;
        let mut v = vec![];
        for from in [None, Some(S::RetryWait)] {
            for to in [S::Completed, S::Failed, S::RetryWait] {
                v.push((K::Step, from, to));
            }
        }
        v.push((K::StepAmo, None, S::Started));
        for to in [S::Completed, S::Failed, S::Indeterminate] {
            v.push((K::StepAmo, Some(S::Started), to));
        }
        v.extend([
            (K::Timer, None, S::Waiting),
            (K::Timer, None, S::Fired),
            (K::Timer, Some(S::Waiting), S::Fired),
        ]);
        for k in [K::PromiseAwait, K::LockAcquire] {
            v.extend([
                (k, None, S::Waiting),
                (k, None, S::Completed),
                (k, Some(S::Waiting), S::Completed),
            ]);
        }
        for k in [
            K::Now,
            K::Random,
            K::NewId,
            K::PromiseCreate,
            K::PromisePeek,
            K::LockRelease,
            K::Child,
        ] {
            v.push((k, None, S::Completed));
        }
        v
    }

    #[test]
    fn exhaustive_table() {
        let allowed = allowed();
        let froms = std::iter::once(None)
            .chain(EntryState::ALL.iter().copied().map(Some))
            .collect::<Vec<_>>();
        let mut n = 0;
        for &kind in EntryKind::ALL {
            for &from in &froms {
                for &to in EntryState::ALL {
                    let expect = allowed.contains(&(kind, from, to));
                    assert_eq!(
                        entry_transition_allowed(kind, from, to),
                        expect,
                        "{kind:?} {from:?} -> {to:?}"
                    );
                    assert_eq!(validate_entry_transition(kind, from, to).is_ok(), expect);
                    n += usize::from(expect);
                }
            }
        }
        assert_eq!(n, allowed.len());
    }
}
