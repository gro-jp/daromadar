//! Vault events (spec 04 §3). No secret material, no URL path or query: origins only.

use crate::error::IntegrityWhat;
use crate::ids::{Handle, ScopeId, SlotId};
use crate::slots::SlotKind;

/// Why an unseal attempt on one slot failed.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum UnsealFailReason {
    /// The slot tag did not verify, or the keychain item is absent.
    BadCredential,
    /// The stored KDF parameters are outside the policy (checked before the KDF ran).
    KdfParamsOutOfBounds,
    /// The slot row does not decode (`Integrity(SlotBinding)`).
    SlotCorrupt,
    /// Any keychain error.
    KeychainUnavailable,
    /// The age identity did not decrypt the slot.
    AgeDecrypt,
}

/// The kind of a committed mutation.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommitOp {
    /// Vault creation.
    Init,
    /// New handle.
    Put,
    /// New material, same pins.
    Rotate,
    /// New pins or label.
    Repin,
    /// Compare-and-swap replace.
    CasReplace,
    /// OAuth2 refresh commit.
    OAuth2Refresh,
    /// Tombstone.
    Delete,
    /// Slot added.
    SlotAdd,
    /// Slot removed.
    SlotRemove,
    /// Passphrase changed (slot add + remove).
    ChangePassphrase,
    /// New master key.
    Rekey,
    /// age import.
    Import,
    /// Owner-accepted rollback or missing checkpoint.
    Rebaseline,
}

/// Why a use was denied.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum UseDenyReason {
    /// The vault is sealed.
    Sealed,
    /// The vault is quarantined.
    Quarantined,
    /// No such handle.
    NotFound,
    /// The handle was deleted.
    Tombstoned,
    /// The kind cannot be used with the sink.
    KindMismatch,
    /// The target was refused before pin matching.
    TargetRejected,
    /// No pin matched.
    PinViolation,
    /// A browser fill check failed.
    FieldRejected,
    /// An integrity check failed.
    Integrity,
    /// `UseGate::before_use` returned `Err`.
    AuditUnavailable,
}

/// How a vault was sealed.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum SealMode {
    /// Keep the current global scrub set armed (default).
    #[default]
    KeepScrubber,
    /// Also clear the global scrub set's vault values.
    Full,
}

/// One vault event.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum VaultEvent {
    /// The vault was unsealed through a slot.
    Unsealed {
        /// The slot that opened.
        slot_id: SlotId,
        /// Its kind.
        slot_kind: SlotKind,
    },
    /// A slot did not open.
    UnsealFailed {
        /// The slot tried.
        slot_id: SlotId,
        /// Its kind.
        slot_kind: SlotKind,
        /// Why.
        reason: UnsealFailReason,
    },
    /// The vault was sealed.
    Sealed {
        /// The seal mode.
        mode: SealMode,
    },
    /// A mutation committed.
    Committed {
        /// The new vault counter.
        counter: u64,
        /// What was done.
        op: CommitOp,
        /// Scope of the secret, for secret operations.
        scope: Option<ScopeId>,
        /// Handle of the secret, for secret operations.
        handle: Option<Handle>,
        /// The new current version.
        version: Option<u32>,
        /// The version before.
        previous_version: Option<u32>,
    },
    /// Plaintext was released to a sink (or a leak matcher).
    SecretUsed {
        /// Scope.
        scope: ScopeId,
        /// Handle.
        handle: Handle,
        /// Delivered version.
        version: u32,
        /// `Sink::NAME` or `"leak_scan"`.
        sink: &'static str,
        /// Target origin.
        target_origin: String,
        /// Host correlation string.
        correlation: Option<String>,
    },
    /// A use was refused.
    UseDenied {
        /// Scope.
        scope: ScopeId,
        /// Handle.
        handle: Handle,
        /// `Sink::NAME` or `"leak_scan"`.
        sink: &'static str,
        /// Why.
        reason: UseDenyReason,
        /// Target origin (`""` when it did not parse).
        target_origin: String,
        /// Host correlation string.
        correlation: Option<String>,
    },
    /// An integrity check failed.
    IntegrityAlarm {
        /// Scope, for a secret.
        scope: Option<ScopeId>,
        /// Handle, for a secret.
        handle: Option<Handle>,
        /// What failed.
        what: IntegrityWhat,
    },
    /// The vault was quarantined for a rollback.
    RollbackDetected {
        /// Counter of the database vault row.
        db_counter: u64,
        /// Counter of the checkpoint.
        checkpoint_counter: u64,
    },
    /// The owner accepted a rollback (re-baseline commit).
    RollbackAccepted {
        /// The new counter.
        counter: u64,
    },
    /// A checkpoint was written.
    CheckpointWritten {
        /// Its counter.
        counter: u64,
    },
    /// A checkpoint write failed.
    CheckpointWriteFailed {
        /// The counter it was for.
        counter: u64,
    },
    /// The global scrub set was rebuilt.
    ScrubberRebuilt {
        /// The new generation.
        generation: u64,
        /// Patterns in the set.
        patterns: usize,
        /// Values skipped because they are shorter than the 8-byte minimum.
        skipped: usize,
    },
}
