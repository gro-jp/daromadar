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
//! | [`chain`] | [`ChainHead`] (§5.3) |
//! | [`log`] | the [`AuditLog`] trait and its records (§10) |
//! | [`error`] | [`AuditError`] |

#[macro_use]
mod macros;

pub mod chain;
pub mod checkpoint_types;
pub mod error;
pub mod event;
mod hex;
pub mod log;
pub mod payload;
pub mod payloads;

pub use chain::ChainHead;
pub use checkpoint_types::{CHECKPOINT_DOMAIN, Checkpoint, CheckpointSig};
pub use error::AuditError;
pub use event::{
    AuditEvent, AuditTarget, EVENT_TYPES, NewAuditEvent, PAYLOAD_VERSION_V1, Scope,
    TYPED_EVENT_TYPES, WriteClass, is_valid_event_type,
};
pub use hex::{HexDigest, HexKeyId, ParseHexError};
pub use log::{AuditLog, AuditReceipt, ChainInfo, SealedEntryHeader, StoredEntry};
pub use payloads::PurgeReason;

#[cfg(test)]
mod tests;
