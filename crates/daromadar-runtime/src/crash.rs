//! The crash-injection seam (spec 12 §17.5, spec 11 §3.4, spec 00 §3.4).
//!
//! The runtime calls [`CrashPoints::hit`] at each named point and stops the current operation when it returns
//! `Err(Crashed)`. Production wires [`NoCrashPoints`]. The fast tier uses [`ScriptedCrashPoints`] (feature
//! `test-util`): an armed point returns `Err(Crashed)` once, so the test drops its in-memory worker and replays
//! against `MemJournal` and the mem store; a hooked point runs the test's hook (for interleavings such as crash row
//! C23) and returns `Ok`. `AbortingCrashPoints`, which calls `std::process::abort()`, is the daemon's (feature
//! `dev-tools` only). No other crash variable exists.

string_enum! {
    /// Every named crash point (spec 12 §17.5). The string is the `[dev] crashpoint` / `DAROMADAR_CRASHPOINT` value
    /// of spec 11 §3.4. A point whose code arrives in a later milestone exists already, so the list is complete
    /// from M2 (`InCompaction`, `InStartScheduledRun`, `AfterBudgetApprovalCommit`, `InTribunalReview`).
    #[non_exhaustive]
    pub enum CrashPoint {
        /// Inside a turn, after a call's `done` commit (C3).
        TurnAfterToolDone => "turn_after_tool_done",
        /// In `exec:{id}`, after the ledger `executing` commit, before the effect (C11).
        ExecAfterMarker => "exec_after_marker",
        /// In `exec:{id}`, after the handler returned, before the result commit (C11).
        ExecAfterEffect => "exec_after_effect",
        /// After the approval promise resolve, before the workflow resumes (C9b).
        ApprovalAfterResolve => "approval_after_resolve",
        /// Before `begin_turn` (C1).
        BeforeBeginAttempt => "before_begin_attempt",
        /// After `begin_turn`, before the spawn (C2).
        AfterBeginAttempt => "after_begin_attempt",
        /// On the dispatcher path, after the `executing` commit, before the handler (C4, C5).
        DispatchAfterMarker => "dispatch_after_marker",
        /// On the dispatcher path, after the handler returned, before the terminal commit.
        DispatchAfterEffect => "dispatch_after_effect",
        /// Inside the inline approval wait (C6).
        InInlineWait => "in_inline_wait",
        /// After the attempt's pause commit, before `turn:{n}` committed (C7).
        AfterPauseCommit => "after_pause_commit",
        /// In `decide`, after the commit, before the promise resolve (C9).
        AfterDecisionCommit => "after_decision_commit",
        /// In `exec:{id}`, after the zaamin start marker, before the ledger CAS (C10).
        AfterExecStepMarker => "after_exec_step_marker",
        /// In `exec:{id}`, after the ledger `done`, before the step result commit (C12).
        AfterExecDoneBeforeStepCommit => "after_exec_done_before_step_commit",
        /// In `QuestionService::answer`, after the commit, before the promise resolve (C14).
        AfterAnswerCommit => "after_answer_commit",
        /// Inside `compact:{n}`, after its auxiliary reservation (C15; from `m4-runtime`).
        InCompaction => "in_compaction",
        /// In `scheduled_task`'s `admit:{tick}`, after the admission commit (C16; from `m4-vault-wiring`).
        InStartScheduledRun => "in_start_scheduled_run",
        /// After the turn-start budget approval commit (C19; from `m4-policy`).
        AfterBudgetApprovalCommit => "after_budget_approval_commit",
        /// After `end_turn` commits, before the `turn:{n}` step result is recorded (C22).
        AfterEndTurnCommit => "after_end_turn_commit",
        /// After a call's `allowed` commit, before its `Executing` CAS; a hook point (C23, fast tier only).
        DispatchBeforeMarker => "dispatch_before_marker",
        /// After `request_cancel` commits, before `RunAdmin::cancel` (C24).
        AfterCancelCommit => "after_cancel_commit",
        /// Inside a tribunal review's `reviews` step, after the reviewer reservations (C26; from `m6-router`).
        InTribunalReview => "in_tribunal_review",
    }
}

/// The simulated death at `0` (spec 12 §17.5): the caller stops the current operation at once.
#[derive(Copy, Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("crash point {0} hit")]
pub struct Crashed(pub CrashPoint);

/// The one crash seam (spec 12 §17.5). Synchronous and cheap; called at every named point.
pub trait CrashPoints: Send + Sync {
    /// [`NoCrashPoints`]: always `Ok`. The fast-tier fake: `Err(Crashed)` for the armed point, or runs a registered
    /// hook and returns `Ok`. `AbortingCrashPoints` (daemon, `dev-tools`): `std::process::abort()`.
    fn hit(&self, point: CrashPoint) -> Result<(), Crashed>;
}

/// Production: no point ever fires.
#[derive(Copy, Clone, Debug, Default)]
pub struct NoCrashPoints;

impl CrashPoints for NoCrashPoints {
    fn hit(&self, _point: CrashPoint) -> Result<(), Crashed> {
        Ok(())
    }
}

#[cfg(any(test, feature = "test-util"))]
pub use fake::ScriptedCrashPoints;

#[cfg(any(test, feature = "test-util"))]
mod fake {
    use std::collections::BTreeMap;
    use std::fmt;
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use super::{CrashPoint, CrashPoints, Crashed};

    type Hook = Box<dyn FnOnce() + Send>;

    enum Action {
        Crash,
        Hook(Hook),
    }

    #[derive(Default)]
    struct State {
        armed: BTreeMap<CrashPoint, Action>,
        hits: Vec<CrashPoint>,
    }

    /// The fast-tier crash fake (spec 12 §17.5, spec 11 §3.4).
    ///
    /// Each armed point or hook fires on its first hit and is then removed, like the daemon's `AbortingCrashPoints`,
    /// so the replay after a simulated crash runs past the point. Every hit is recorded in order.
    #[derive(Default)]
    pub struct ScriptedCrashPoints {
        state: Mutex<State>,
    }

    impl fmt::Debug for ScriptedCrashPoints {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            let state = self.lock();
            f.debug_struct("ScriptedCrashPoints")
                .field("armed", &state.armed.keys().collect::<Vec<_>>())
                .field("hits", &state.hits)
                .finish()
        }
    }

    impl ScriptedCrashPoints {
        /// A fake with nothing armed.
        pub fn new() -> Self {
            Self::default()
        }

        /// The next hit of `point` returns `Err(Crashed(point))` (the caller drops its in-memory worker).
        pub fn arm(&self, point: CrashPoint) {
            self.lock().armed.insert(point, Action::Crash);
        }

        /// The next hit of `point` runs `hook` and returns `Ok` (interleaving cases such as C23, where the owner's
        /// cancel commits between two dispatcher transactions). The hook runs while no lock of this fake is held.
        pub fn hook(&self, point: CrashPoint, hook: impl FnOnce() + Send + 'static) {
            self.lock()
                .armed
                .insert(point, Action::Hook(Box::new(hook)));
        }

        /// Removes whatever is armed at `point`.
        pub fn disarm(&self, point: CrashPoint) {
            self.lock().armed.remove(&point);
        }

        /// `true` while something is armed at `point`.
        pub fn is_armed(&self, point: CrashPoint) -> bool {
            self.lock().armed.contains_key(&point)
        }

        /// Every point hit so far, in order.
        pub fn hits(&self) -> Vec<CrashPoint> {
            self.lock().hits.clone()
        }

        fn lock(&self) -> MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(PoisonError::into_inner)
        }
    }

    impl CrashPoints for ScriptedCrashPoints {
        fn hit(&self, point: CrashPoint) -> Result<(), Crashed> {
            let action = {
                let mut state = self.lock();
                state.hits.push(point);
                state.armed.remove(&point)
            };
            match action {
                None => Ok(()),
                Some(Action::Crash) => Err(Crashed(point)),
                Some(Action::Hook(hook)) => {
                    hook();
                    Ok(())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn all_21_points_with_spec_11_config_values() {
        assert_eq!(CrashPoint::ALL.len(), 21);
        assert_string_enums!(CrashPoint);
        let config_values = [
            (CrashPoint::TurnAfterToolDone, "turn_after_tool_done"),
            (CrashPoint::ExecAfterMarker, "exec_after_marker"),
            (CrashPoint::ExecAfterEffect, "exec_after_effect"),
            (CrashPoint::ApprovalAfterResolve, "approval_after_resolve"),
            (CrashPoint::AfterEndTurnCommit, "after_end_turn_commit"),
            (CrashPoint::DispatchBeforeMarker, "dispatch_before_marker"),
            (CrashPoint::AfterCancelCommit, "after_cancel_commit"),
            (CrashPoint::InCompaction, "in_compaction"),
            (CrashPoint::InTribunalReview, "in_tribunal_review"),
        ];
        for (point, value) in config_values {
            assert_eq!(point.as_str(), value);
        }
    }

    #[test]
    fn no_crash_points_never_fire() {
        for &point in CrashPoint::ALL {
            assert_eq!(NoCrashPoints.hit(point), Ok(()));
        }
    }

    #[test]
    fn armed_point_crashes_once_then_passes() {
        let fake = ScriptedCrashPoints::new();
        fake.arm(CrashPoint::DispatchAfterMarker);
        assert!(fake.is_armed(CrashPoint::DispatchAfterMarker));
        assert_eq!(fake.hit(CrashPoint::DispatchBeforeMarker), Ok(()));
        assert_eq!(
            fake.hit(CrashPoint::DispatchAfterMarker),
            Err(Crashed(CrashPoint::DispatchAfterMarker))
        );
        assert!(!fake.is_armed(CrashPoint::DispatchAfterMarker));
        assert_eq!(fake.hit(CrashPoint::DispatchAfterMarker), Ok(()));
        assert_eq!(
            fake.hits(),
            [
                CrashPoint::DispatchBeforeMarker,
                CrashPoint::DispatchAfterMarker,
                CrashPoint::DispatchAfterMarker
            ]
        );
        assert_eq!(
            Crashed(CrashPoint::DispatchAfterMarker).to_string(),
            "crash point dispatch_after_marker hit"
        );
    }

    #[test]
    fn hook_point_runs_hook_once_and_returns_ok() {
        let fake = Arc::new(ScriptedCrashPoints::new());
        let runs = Arc::new(AtomicU32::new(0));
        let seen = runs.clone();
        let inner = fake.clone();
        fake.hook(CrashPoint::DispatchBeforeMarker, move || {
            // The hook may call back into the fake: no lock is held while it runs.
            assert!(!inner.is_armed(CrashPoint::DispatchBeforeMarker));
            seen.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(fake.hit(CrashPoint::DispatchBeforeMarker), Ok(()));
        assert_eq!(fake.hit(CrashPoint::DispatchBeforeMarker), Ok(()));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn disarm_and_debug() {
        let fake = ScriptedCrashPoints::new();
        fake.arm(CrashPoint::AfterCancelCommit);
        assert!(format!("{fake:?}").contains("AfterCancelCommit"));
        fake.disarm(CrashPoint::AfterCancelCommit);
        assert_eq!(fake.hit(CrashPoint::AfterCancelCommit), Ok(()));
    }

    #[test]
    fn usable_as_trait_object() {
        let seam: Arc<dyn CrashPoints> = Arc::new(NoCrashPoints);
        assert_eq!(seam.hit(CrashPoint::InInlineWait), Ok(()));
    }
}
