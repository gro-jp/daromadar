//! Engine control flow out of a workflow body (spec 01 §5).

use serde::{Deserialize, Serialize};

use crate::error::{StoreError, ZaaminError};
use crate::ids::RunId;
use crate::state::EntryKind;

/// Why a context operation stopped the workflow body. Workflow code propagates it with `?` and must not swallow it;
/// after the first interrupt the context is poisoned and every later operation returns the same value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Interrupt {
    /// The store already parked the run; the worker drops the future.
    #[error("suspended")]
    Suspended(SuspendReason),
    /// A cancel was requested; the worker finalizes the run as cancelled.
    #[error("cancelled")]
    Cancelled,
    /// A fenced write was rejected; the worker stops touching this run.
    #[error("lease lost")]
    LeaseLost,
    /// The run is parked as nondeterministic.
    #[error("blocked")]
    Blocked(BlockReason),
    /// Programming error (lock misuse, reserved name, …): the run fails with `ZaaminError::code`.
    #[error("fatal: {0}")]
    Fatal(ZaaminError),
    /// Backend unavailable or ambiguous; the worker abandons the run and lease expiry reclaims it.
    #[error("store: {0}")]
    Store(StoreError),
}

impl From<ZaaminError> for Interrupt {
    /// Maps a store error to the interrupt the worker acts on: `LeaseLost` → [`Interrupt::LeaseLost`],
    /// `Store` → [`Interrupt::Store`], anything else → [`Interrupt::Fatal`].
    fn from(e: ZaaminError) -> Self {
        match e {
            ZaaminError::LeaseLost { .. } => Self::LeaseLost,
            ZaaminError::Store(s) => Self::Store(s),
            other => Self::Fatal(other),
        }
    }
}

/// What a suspended run is parked on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SuspendReason {
    /// Durable timer.
    Timer {
        /// Journaled wake time.
        wake_at_ms: i64,
    },
    /// Named promise.
    Promise {
        /// Promise name.
        name: String,
    },
    /// Keyed lock held by another run.
    Lock {
        /// Lock key.
        key: String,
    },
    /// Step retry backoff.
    Retry {
        /// Journal position of the step.
        seq: u32,
        /// When the next attempt is due.
        retry_at_ms: i64,
    },
}

/// Why a run is parked as `nondeterministic`; stored as `block_detail` (spec 01 §5.8).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum BlockReason {
    /// The code requested a different operation than the journal recorded.
    DeterminismViolation(Box<DeterminismViolation>),
}

/// A mismatch between the journal and the code at one position (G10).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeterminismViolation {
    /// The run.
    pub run_id: RunId,
    /// Journal position.
    pub seq: u32,
    /// What the journal holds at `seq` (`None`: nothing, although it holds later entries — an interior hole.
    /// Requesting operations beyond the last recorded entry is live execution, not a violation).
    pub recorded: Option<EntryFingerprint>,
    /// What the code requested at `seq` (`None`: trailing recorded entries after `run` returned `Ok`).
    pub requested: Option<EntryFingerprint>,
}

/// The identity of a journal entry compared by the determinism check: (kind, name, input hash).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EntryFingerprint {
    /// Entry kind.
    pub kind: EntryKind,
    /// Operation name (`""` for now/random/new_id).
    pub name: String,
    /// `canon::digest(kind, name, input)`.
    pub input_hash: [u8; 32],
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::LeaseLostReason;

    #[test]
    fn from_zaamin_error() {
        assert_eq!(
            Interrupt::from(ZaaminError::LeaseLost {
                reason: LeaseLostReason::Expired
            }),
            Interrupt::LeaseLost
        );
        let s = StoreError {
            transient: true,
            message: "x".into(),
        };
        assert_eq!(
            Interrupt::from(ZaaminError::Store(s.clone())),
            Interrupt::Store(s)
        );
        assert_eq!(
            Interrupt::from(ZaaminError::LockReentry),
            Interrupt::Fatal(ZaaminError::LockReentry)
        );
        assert_eq!(Interrupt::Cancelled.to_string(), "cancelled");
    }

    #[test]
    fn block_detail_shape() {
        let v = BlockReason::DeterminismViolation(Box::new(DeterminismViolation {
            run_id: RunId(uuid::Uuid::from_u128(1)),
            seq: 2,
            recorded: Some(EntryFingerprint {
                kind: EntryKind::Step,
                name: "a".into(),
                input_hash: [0; 32],
            }),
            requested: None,
        }));
        let j = serde_json::to_value(&v).unwrap();
        assert_eq!(j["reason"], "determinism_violation");
        assert_eq!(j["seq"], 2);
        assert_eq!(j["recorded"]["kind"], "step");
        assert_eq!(serde_json::from_value::<BlockReason>(j).unwrap(), v);
        let s = SuspendReason::Retry {
            seq: 1,
            retry_at_ms: 5,
        };
        assert_eq!(serde_json::to_value(&s).unwrap()["kind"], "retry");
    }
}
