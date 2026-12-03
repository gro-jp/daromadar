//! Errors (spec 03 §8, §11). Messages carry ids, predicate names and op indexes only, never literal values, node
//! keys, provenance values or redaction reasons (a host may store sensitive text there).

use crate::model::{FactVersionId, NamespaceId, Rev};

/// Engine error.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SilsilaError {
    /// No namespace with this id.
    #[error("namespace {0:?} not found")]
    NamespaceNotFound(NamespaceId),
    /// `create_namespace` with an existing name and different attributes.
    #[error("namespace name exists with different attributes")]
    NamespaceConflict,
    /// A name, key, kind, source id or idempotency key failed its rule.
    #[error("invalid name for {field}")]
    InvalidName {
        /// Which value.
        field: &'static str,
    },
    /// An empty valid-time interval.
    #[error("invalid interval")]
    InvalidInterval,
    /// Op `index` of a batch failed; nothing was written.
    #[error("op {index}: {error}")]
    Op {
        /// Position of the op in the batch (for a redaction: `versions` first, then `nodes`).
        index: usize,
        /// The reason.
        error: OpError,
    },
    /// Too many ops (or redaction targets after expansion).
    #[error("batch has {0} ops, over the limit")]
    BatchTooLarge(usize),
    /// `AsOfRev(r)` with `r` after the head.
    #[error("revision {0:?} is after the head")]
    RevisionInFuture(Rev),
    /// `facts` without a subject or a node object.
    #[error("query needs a subject or a node object")]
    QueryTooBroad,
    /// A PPR parameter out of range.
    #[error("invalid PPR parameter {field}")]
    InvalidPprParams {
        /// The parameter.
        field: &'static str,
    },
    /// Every write attempt met a revision conflict.
    #[error("write contention after retries")]
    Contention,
    /// A redaction request failed validation (ticket, marker, reason, limits, source id).
    #[error("invalid redaction request: {field}")]
    InvalidRedaction {
        /// The field.
        field: &'static str,
    },
    /// Stored or applied data violates an invariant.
    #[error("corrupt namespace {namespace:?}: {detail}")]
    Corrupt {
        /// The namespace.
        namespace: NamespaceId,
        /// What is wrong (ids only).
        detail: String,
    },
    /// A store error.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Why one op of a batch failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum OpError {
    /// The predicate is not defined in this namespace.
    #[error("unknown predicate {0}")]
    UnknownPredicate(String),
    /// `DefinePredicate` with an existing name and a different definition.
    #[error("predicate {0} already defined differently")]
    PredicateConflict(String),
    /// A node reference that does not resolve in this namespace.
    #[error("unknown node")]
    UnknownNode,
    /// A fact version id that does not exist in this namespace.
    #[error("unknown fact version {0:?}")]
    UnknownVersion(FactVersionId),
    /// The object does not match the predicate's value type.
    #[error("object does not match the value type of {0}")]
    ValueTypeMismatch(String),
    /// `Correct` with a value and an `Exactly` selector on a functional predicate.
    #[error("selector not allowed for functional predicate {0}")]
    SelectorNotAllowed(String),
    /// A non-finite float.
    #[error("invalid literal")]
    InvalidLiteral,
    /// A confidence outside `[0, 1]`.
    #[error("invalid confidence")]
    InvalidConfidence,
    /// A value over its limit.
    #[error("value too large: {field}")]
    TooLarge {
        /// The value.
        field: &'static str,
    },
}

/// Store error (spec 03 §8).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// No namespace with this id.
    #[error("namespace {0:?} not found")]
    NamespaceNotFound(NamespaceId),
    /// The compare-and-set on the head failed: `expected` is the head the writer assumed (`rev - 1`), `actual`
    /// the stored head.
    #[error("revision conflict: expected head {expected:?}, found {actual:?}")]
    RevisionConflict {
        /// The head the batch was planned on.
        expected: Rev,
        /// The stored head.
        actual: Rev,
    },
    /// A batch violates a store rule (ids only, never values).
    #[error("integrity violation: {0}")]
    Integrity(String),
    /// A storage format this build cannot read.
    #[error("unsupported storage format version {0}")]
    UnsupportedFormat(u32),
    /// A record that cannot be decoded.
    #[error("corrupt record: {0}")]
    Corrupt(String),
    /// Driver or backend failure (sanitised to exclude bind values).
    #[error("backend error: {0}")]
    Backend(String),
}
