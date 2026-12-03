//! Write batches and operations (spec 03 §4.1).

use std::collections::BTreeMap;

use crate::model::{
    Cardinality, Confidence, EpochMs, FactVersionId, Interval, Literal, NodeId, NodeKey, NodeKind,
    PredicateName, Provenance, Rev, ValueType,
};

/// One atomic write: all ops commit as one revision, or nothing is written.
#[derive(Debug, Clone, PartialEq)]
pub struct WriteBatch {
    /// Who or what is writing (stored on the revision), 1..=256 bytes.
    pub source_id: String,
    /// Batch-level dedupe, unique per namespace, 1..=256 bytes.
    pub idempotency_key: Option<String>,
    /// Stored on the revision.
    pub attributes: BTreeMap<String, String>,
    /// The ops, in order.
    pub ops: Vec<Op>,
}

impl WriteBatch {
    /// A batch with no key and no attributes.
    #[must_use]
    pub fn new(source_id: impl Into<String>, ops: Vec<Op>) -> Self {
        Self {
            source_id: source_id.into(),
            idempotency_key: None,
            attributes: BTreeMap::new(),
            ops,
        }
    }

    /// The same batch with an idempotency key.
    #[must_use]
    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }
}

/// A reference to a node of the namespace.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NodeRef {
    /// By id (must be a node of this namespace).
    Id(NodeId),
    /// By kind and key; must exist (or be created earlier in this batch).
    Key {
        /// Kind.
        kind: NodeKind,
        /// Key.
        key: NodeKey,
    },
    /// Created if missing (same as an `EnsureNode` op).
    Ensure {
        /// Kind.
        kind: NodeKind,
        /// Key.
        key: NodeKey,
    },
}

/// Which values an op applies to.
#[derive(Debug, Clone, PartialEq)]
pub enum ObjectSelector {
    /// Every value.
    Any,
    /// Only this value (redacted versions never match it, §4.3).
    Exactly(FactObjectRef),
}

/// An object as written in an op.
#[derive(Debug, Clone, PartialEq)]
pub enum FactObjectRef {
    /// A node.
    Node(NodeRef),
    /// A literal.
    Literal(Literal),
}

/// A new value with its confidence and provenance.
#[derive(Debug, Clone, PartialEq)]
pub struct NewValue {
    /// The object.
    pub object: FactObjectRef,
    /// Confidence.
    pub confidence: Confidence,
    /// Provenance.
    pub provenance: Provenance,
}

impl NewValue {
    /// A value with full confidence.
    #[must_use]
    pub fn new(object: FactObjectRef, provenance: Provenance) -> Self {
        Self {
            object,
            confidence: Confidence::ONE,
            provenance,
        }
    }
}

/// One operation (spec 03 §4.4 gives the rules).
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Registers a predicate (immutable once defined).
    DefinePredicate {
        /// Name.
        name: PredicateName,
        /// Cardinality.
        cardinality: Cardinality,
        /// Value type.
        value_type: ValueType,
        /// At most 1,024 bytes.
        description: String,
    },
    /// Creates a node if missing.
    EnsureNode {
        /// Kind.
        kind: NodeKind,
        /// Key.
        key: NodeKey,
    },
    /// "subject predicate object holds over `valid`" (belief added).
    Assert {
        /// Subject.
        subject: NodeRef,
        /// Predicate.
        predicate: PredicateName,
        /// The value.
        value: NewValue,
        /// Valid interval.
        valid: Interval,
    },
    /// Bounded correction: over `valid`, the matching values are replaced by `with` (or removed if `None`).
    Correct {
        /// Subject.
        subject: NodeRef,
        /// Predicate.
        predicate: PredicateName,
        /// Which values are replaced (`Any` only for a functional predicate with a value).
        replace: ObjectSelector,
        /// The replacement, or `None` to remove.
        with: Option<NewValue>,
        /// Valid interval.
        valid: Interval,
    },
    /// Validity ended: the matching value(s) stopped being true at `at` (history before `at` is kept).
    End {
        /// Subject.
        subject: NodeRef,
        /// Predicate.
        predicate: PredicateName,
        /// Which values.
        object: ObjectSelector,
        /// End instant.
        at: EpochMs,
    },
    /// Belief withdrawn: these versions should never have been believed. Closes them with no remainder.
    Retract {
        /// Version ids of this namespace.
        versions: Vec<FactVersionId>,
    },
    /// Belief withdrawn for every current version of (subject, predicate[, object]) over all valid time.
    RetractMatching {
        /// Subject.
        subject: NodeRef,
        /// Predicate.
        predicate: PredicateName,
        /// Which values.
        object: ObjectSelector,
    },
}

/// The result of [`Space::write`](crate::Space::write).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteResult {
    /// New revision, or the existing head if nothing changed, or the original revision on dedupe.
    pub rev: Rev,
    /// A revision with at least one row change was appended.
    pub changed: bool,
    /// The idempotency key was already committed; no planning was done.
    pub deduplicated: bool,
    /// One outcome per op; empty when deduplicated.
    pub ops: Vec<OpOutcome>,
}

/// What one op did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpOutcome {
    /// `EnsureNode`: the node; ops with a subject: the resolved subject.
    pub node: Option<NodeId>,
    /// Versions this op closed (sorted). Versions inserted and closed within the same batch are left out.
    pub closed: Vec<FactVersionId>,
    /// Versions this op inserted (sorted), minus those a later op of the batch closed again.
    pub inserted: Vec<FactVersionId>,
    /// The op planned no row change.
    pub no_op: bool,
}
