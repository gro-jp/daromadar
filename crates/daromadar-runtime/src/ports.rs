//! Ports that `daromadar-daemon` implements, so this crate keeps its dependency set (spec 12 §17.2, §17.3, §17.6,
//! §17.7, §10.3; D-38).
//!
//! | port | implemented by | over |
//! |---|---|---|
//! | [`RunLifecycle`] | the daemon | spec 06's `SandboxManager` (the runtime never names a sandbox type, spec 00 R6) |
//! | [`CommitObserver`] | the daemon | spec 09's console bus |
//! | [`ScratchSweeper`] | the daemon | spec 05's per-turn directories (this crate has no `fs` access) |
//! | [`AuditIntegrity`] | `daromadar_audit::HeadTracker` (implemented here: `effects_suspended` is `hold`) | spec 08 §6.4's hold |
//! | [`VaultStatus`] | the daemon | tijori's vault state (a constant "sealed" until `m4-vault-wiring`) |

use daromadar_types::{ApprovalId, CallId, NotificationId, RunId, TurnId, WorkspaceId};

/// One turn attempt, as the sandbox layer needs it (spec 12 §17.3). The daemon maps it to spec 06's
/// `RunHolder { run_id, op: HolderOp::Turn { turn_id, attempt } }`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct AttemptRef {
    /// The run's workspace.
    pub workspace_id: WorkspaceId,
    /// The run.
    pub run_id: RunId,
    /// The attempt row.
    pub turn_id: TurnId,
    /// Its 1-based attempt number (auxiliary calls use 0 and their own `turn_id`, spec 05 §4.1).
    pub attempt: u32,
}

/// Sandbox hooks of a run (spec 12 §17.3; spec 06 §12.1). Each call is idempotent.
#[async_trait::async_trait]
pub trait RunLifecycle: Send + Sync {
    /// Revoke the attempt's holder, close its tunnels, drain or terminate its handlers, then release the sandbox
    /// locks it holds (4.2 step 10, 4.3, 10.1 steps 3 and 4a).
    async fn on_turn_end(&self, attempt: &AttemptRef);
    /// The same sequence for the holder of a post-turn execution (`exec:{id}`, 7.5).
    async fn on_exec_end(&self, run: RunId, call_id: CallId);
    /// The run parked on a waiting status: start the sandbox idle-stop timers.
    async fn on_run_parked(&self, run: RunId);
    /// The run became terminal: the same sequence for every holder of the run, then remove run-scoped resources.
    async fn on_run_terminal(&self, run: RunId);
}

/// What changed, by id only (spec 12 §17.2). The daemon maps each hint onto spec 09's `BusEvent`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum CommitHint {
    /// A transcript row was appended (`messages.seq`).
    Transcript {
        /// The workspace.
        ws: WorkspaceId,
        /// The run.
        run: RunId,
        /// The new row's `seq`.
        seq: u64,
    },
    /// The run row changed.
    Run {
        /// The workspace.
        ws: WorkspaceId,
        /// The run.
        run: RunId,
    },
    /// A ledger row changed.
    ToolCall {
        /// The workspace.
        ws: WorkspaceId,
        /// The run.
        run: RunId,
        /// The call.
        call: CallId,
    },
    /// An approval row changed.
    Approval {
        /// The workspace.
        ws: WorkspaceId,
        /// The run.
        run: RunId,
        /// The approval.
        approval: ApprovalId,
    },
    /// The run's usage counters changed.
    Usage {
        /// The workspace.
        ws: WorkspaceId,
        /// The run.
        run: RunId,
    },
    /// A notification was inserted or changed.
    Notification {
        /// The workspace.
        ws: WorkspaceId,
        /// The notification.
        id: NotificationId,
    },
}

/// Told after every committed store change, never before (spec 12 §17.2). Non-blocking: a dropped hint only delays
/// the console, which re-reads state from the store.
pub trait CommitObserver: Send + Sync {
    /// One committed change.
    fn committed(&self, hint: CommitHint);
}

/// A [`CommitObserver`] that drops every hint (tests and tools without a console).
#[derive(Copy, Clone, Debug, Default)]
pub struct NoCommitObserver;

impl CommitObserver for NoCommitObserver {
    fn committed(&self, _hint: CommitHint) {}
}

/// What one scratch sweep removed (spec 12 §10.3).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Per-turn directories emptied (their `stream.jsonl` and `stderr.log` kept).
    pub attempt_dirs_emptied: u32,
    /// Whole `<data>/run/<run>/` directories removed for runs past `retention.run_scratch`.
    pub run_dirs_removed: u32,
}

/// A scratch sweep failed; it is logged and retried at the next interval (spec 12 §10.3). The text is an I/O error
/// kind and a directory name relative to `<data>/run/`, never file content.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("scratch sweep failed: {0}")]
pub struct SweepError(pub String);

/// Empties the per-turn directories of attempts that are not live and removes the scratch of expired runs (spec
/// 12 §10.3). This crate has no `fs` access; the daemon implements it over spec 05's turn-dir layout.
#[async_trait::async_trait]
pub trait ScratchSweeper: Send + Sync {
    /// `live`: every attempt in the `AttemptRegistry` and every auxiliary call in flight; `expired_runs`: terminal
    /// runs finished before `now − retention.run_scratch`.
    async fn sweep(
        &self,
        live: &[AttemptRef],
        expired_runs: &[RunId],
    ) -> Result<SweepReport, SweepError>;
}

/// A read-only view of spec 08's `HeadTracker` hold (spec 12 §17.6). Read before every policy evaluation of a tool
/// call (dispatcher step 4c, 7.5 step 0): while it is true, `Effect` calls are refused without evaluating policy.
pub trait AuditIntegrity: Send + Sync {
    /// `true` from an `audit.head_mismatch` detection on this workspace's chain until the owner's committed
    /// acknowledgement event (spec 08 §6.4).
    fn effects_suspended(&self, ws: WorkspaceId) -> bool;
}

/// The view over spec 08's tracker (spec 12 §17.6): the daemon hands the `HeadTracker` that its audit log appends
/// through (`MemAuditLog::head_tracker`, or the PostgreSQL store's) to the runtime as `Arc<dyn AuditIntegrity>`.
impl AuditIntegrity for daromadar_audit::HeadTracker {
    fn effects_suspended(&self, ws: WorkspaceId) -> bool {
        self.hold(ws)
    }
}

/// The vault's state as the runtime may read it without depending on `tijori-core` (spec 12 §17.7, spec 00 R6).
pub trait VaultStatus: Send + Sync {
    /// `true` unless the vault is unsealed now. Read at route time (4.2 step 3) and never cached.
    fn sealed(&self) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use uuid::Uuid;

    struct Sealed;
    impl VaultStatus for Sealed {
        fn sealed(&self) -> bool {
            true
        }
    }

    struct NoHold;
    impl AuditIntegrity for NoHold {
        fn effects_suspended(&self, _ws: WorkspaceId) -> bool {
            false
        }
    }

    #[test]
    fn ports_are_object_safe() {
        let vault: Arc<dyn VaultStatus> = Arc::new(Sealed);
        assert!(vault.sealed());
        let audit: Arc<dyn AuditIntegrity> = Arc::new(NoHold);
        assert!(!audit.effects_suspended(WorkspaceId::from_uuid(Uuid::from_u128(1))));
        let observer: Arc<dyn CommitObserver> = Arc::new(NoCommitObserver);
        observer.committed(CommitHint::Run {
            ws: WorkspaceId::from_uuid(Uuid::from_u128(1)),
            run: RunId::from_uuid(Uuid::from_u128(2)),
        });
    }

    #[test]
    fn head_tracker_is_the_audit_integrity_port() {
        use daromadar_audit::{ChainHead, HeadTracker, Mismatch};
        let (held, clean) = (
            WorkspaceId::from_uuid(Uuid::from_u128(1)),
            WorkspaceId::from_uuid(Uuid::from_u128(2)),
        );
        let head = |ws| ChainHead {
            chain_id: Uuid::from_u128(10),
            workspace_id: ws,
            seq: 5,
            hash: [5; 32],
            recorded_at_ms: 1,
        };
        let tracker = HeadTracker::new();
        let port: Arc<dyn AuditIntegrity> = Arc::new(tracker.clone());
        assert!(!port.effects_suspended(held) && !port.effects_suspended(clean));
        // A restart that reads a detection from the chain holds that workspace only (spec 08 §6.4 rule 2).
        let detection = Mismatch {
            expected_seq: 3,
            expected_hash: [3; 32],
            found_seq: 4,
            found_hash: [4; 32],
        };
        tracker.seed(&head(held), Some(&detection));
        tracker.seed(&head(clean), None);
        assert!(port.effects_suspended(held));
        assert!(!port.effects_suspended(clean));
    }

    #[test]
    fn sweep_error_and_report() {
        assert_eq!(
            SweepError("permission denied".into()).to_string(),
            "scratch sweep failed: permission denied"
        );
        assert_eq!(SweepReport::default().attempt_dirs_emptied, 0);
    }
}
