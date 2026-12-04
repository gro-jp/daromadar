//! Tamper-evident audit log for daromadar: event model, hash chain, Ed25519 checkpoints, verifier.
#![forbid(unsafe_code)]
//!
//! Spec 08 owns this crate. It is pure (spec 00 §2 row 18): no network, database, process or file I/O.
//!
//! What lives where:
//!
//! | module | contents |
//! |---|---|
//! | [`event`] | [`NewAuditEvent`], [`AuditEvent`], [`AuditTarget`], [`Scope`], [`WriteClass`], [`EVENT_TYPES`] (§3.4) |
//! | [`payloads`] | one typed payload struct per event type that M2 emits, and the common objects of §4 |
//! | [`payload`] | the payload rules of §3.3 that apply to any payload JSON |
//! | [`checkpoint_types`] | [`Checkpoint`], [`CheckpointSig`] and the checkpoint `digest` encoding (§7.1) |
//! | [`checkpoint`] | [`CheckpointWriter`] (cadence, write order, startup reconciliation), [`CheckpointFileStore`], [`CheckpointLine`], [`MemCheckpointStore`] (§7.3, §7.4) |
//! | [`verify`] | [`Verifier`], [`verify_workspace`], [`verify_all`]: the offline verifier of `daromadar audit verify` (§8.2) |
//! | [`report`] | [`VerifyReport`], [`Finding`], [`FindingCode`], the text and `--json` forms, [`VerifyExit`] (§8.3) |
//! | [`chain`] | [`ChainHead`], [`SealedEntry`], [`payload_hash`], [`genesis_hash`], [`entry_hash`], [`seal`], [`advance`] (§5.2–§5.3) |
//! | [`head`] | [`HeadTracker`], [`PendingHead`], [`Mismatch`], [`HeadCheck`]: foreign-append detection and the audit integrity hold (§6.4) |
//! | [`mem`] | [`MemAuditLog`] and its transaction API [`MemAuditTx`] (§6.2, §10) |
//! | [`after`] | [`AfterQueue`], the bounded queue of `after` appends (§3.2, §6.3) |
//! | [`config`] | [`AuditConfig`], the `[audit]` table (§19) |
//! | [`log`] | the [`AuditLog`] trait and its records (§10) |
//! | [`error`] | [`AuditError`] |
//! | `contract` | `assert_audit_log_contract!` (feature `test-util`, §10) |

#[macro_use]
mod macros;

pub mod after;
pub mod chain;
pub mod checkpoint;
pub mod checkpoint_types;
pub mod config;
#[cfg(any(test, feature = "test-util"))]
pub mod contract;
pub mod error;
pub mod event;
pub mod head;
mod hex;
pub mod log;
pub mod mem;
pub mod payload;
pub mod payloads;
pub mod report;
pub mod verify;

/// The path the M2 interface sheet gives the head-tracking types; spec 08 §6.4 names the module [`head`].
pub mod heads {
    pub use crate::head::{HeadCheck, HeadTracker, Mismatch, PendingHead};
}

pub use after::{AfterEntry, AfterQueue};
pub use chain::{
    ChainHead, EntryHeader, SealedEntry, advance, entry_hash, genesis_hash, payload_hash, seal,
};
pub use checkpoint::{
    Cadence, CheckpointError, CheckpointFileStore, CheckpointLine, CheckpointWriter,
    MemCheckpointStore, ReconcileReport, Trigger, WriteReport,
};
pub use checkpoint_types::{CHECKPOINT_DOMAIN, Checkpoint, CheckpointSig};
pub use config::{AuditConfig, AuditConfigError};
pub use error::AuditError;
pub use event::{
    AuditEvent, AuditTarget, EVENT_TYPES, NewAuditEvent, PAYLOAD_VERSION_V1, Scope,
    TYPED_EVENT_TYPES, WriteClass, is_valid_event_type,
};
pub use head::{AppendOptions, HeadCheck, HeadTracker, Mismatch, PendingHead, PreparedAppend};
pub use hex::{HexDigest, HexKeyId, ParseHexError};
pub use log::{AuditLog, AuditReceipt, ChainInfo, SealedEntryHeader, StoredEntry};
#[cfg(any(test, feature = "test-util"))]
pub use mem::MemTamper;
pub use mem::{MemAuditLog, MemAuditTx};
pub use payloads::PurgeReason;
pub use report::{
    AnchorInfo, Finding, FindingCode, KeyTrust, MAX_FINDINGS, Severity, VerifyExit, VerifyReport,
};
pub use verify::{Verifier, VerifyError, VerifyOptions, verify_all, verify_workspace};

#[cfg(test)]
mod redteam;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
