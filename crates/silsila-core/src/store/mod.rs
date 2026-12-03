//! The `GraphStore` trait and its batch types (spec 03 §8).

use crate::error::StoreError;
use crate::model::{
    FactObject, FactVersionBody, NamespaceId, NamespaceName, NamespaceRecord, NodeRecord,
    PredicateDef, Rev, RevisionInfo, RevisionKind,
};

pub(crate) mod mem;

#[cfg(any(test, feature = "testkit"))]
pub use mem::Fault;
pub use mem::MemGraphStore;

/// One atomic append; also what `revisions_since` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct RevisionBatch {
    /// The namespace.
    pub namespace: NamespaceId,
    /// rev, committed_at_ms, kind, source_id, idempotency_key, attributes.
    pub info: RevisionInfo,
    /// `kind = Write` only: `defined_rev == info.rev`, sorted by name.
    pub predicates: Vec<PredicateDef>,
    /// `kind = Write` only: `created_rev == info.rev`, sorted by id.
    pub nodes: Vec<NodeRecord>,
    /// `kind = Write` only: sorted.
    pub closes: Vec<crate::model::FactVersionId>,
    /// `kind = Write` only: `tx_from == info.rev`, sorted by id (stored with `tx_to = None`).
    pub inserts: Vec<FactVersionBody>,
    /// `kind = Redaction` only: full redacted bodies, `redaction.rev == info.rev`, `tx_from < info.rev`, sorted by
    /// id.
    pub redacted: Vec<FactVersionBody>,
    /// `kind = Redaction` only: full records with the new key, `redacted_rev == info.rev`, sorted by id.
    pub redacted_nodes: Vec<NodeRecord>,
}

impl RevisionBatch {
    /// A batch with only revision info.
    #[must_use]
    pub fn empty(namespace: NamespaceId, info: RevisionInfo) -> Self {
        Self {
            namespace,
            info,
            predicates: Vec::new(),
            nodes: Vec::new(),
            closes: Vec::new(),
            inserts: Vec::new(),
            redacted: Vec::new(),
            redacted_nodes: Vec::new(),
        }
    }

    /// True when the batch has row changes besides the revision row.
    #[must_use]
    pub fn has_rows(&self) -> bool {
        !(self.predicates.is_empty()
            && self.nodes.is_empty()
            && self.closes.is_empty()
            && self.inserts.is_empty()
            && self.redacted.is_empty()
            && self.redacted_nodes.is_empty())
    }

    /// True for a `Redaction` revision.
    #[must_use]
    pub fn is_redaction(&self) -> bool {
        matches!(self.info.kind, RevisionKind::Redaction { .. })
    }
}

/// A consistent snapshot of one namespace at its head.
#[derive(Debug, Clone, PartialEq)]
pub struct NamespaceSnapshot {
    /// The namespace.
    pub record: NamespaceRecord,
    /// Its head.
    pub head: Rev,
    /// Every revision (any order).
    pub revisions: Vec<RevisionInfo>,
    /// Every predicate (any order).
    pub predicates: Vec<PredicateDef>,
    /// Every node (any order).
    pub nodes: Vec<NodeRecord>,
    /// Every version: body + `tx_to` (any order).
    pub versions: Vec<(FactVersionBody, Option<Rev>)>,
}

/// Outcome of an append.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendOutcome {
    /// The revision was written.
    Appended,
    /// The idempotency key was already committed at `rev`; nothing was written.
    Duplicate {
        /// The original revision.
        rev: Rev,
    },
}

/// Outcome of `create_namespace`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateOutcome {
    /// Inserted.
    Created,
    /// A namespace with the same name exists (the caller compares attributes).
    Existing(NamespaceRecord),
}

/// Durable storage of namespaces and revisions. Implementations: [`MemGraphStore`] here, `PgGraphStore`
/// (silsila-pg) and `RedbGraphStore` (silsila-redb). `assert_graph_store_contract!` (feature `testkit`) checks them.
#[async_trait::async_trait]
pub trait GraphStore: Send + Sync {
    /// Inserts the namespace, or returns the existing record with the same name (caller compares attributes).
    async fn create_namespace(&self, ns: &NamespaceRecord) -> Result<CreateOutcome, StoreError>;
    /// The namespace with this name.
    async fn namespace_by_name(
        &self,
        name: &NamespaceName,
    ) -> Result<Option<NamespaceRecord>, StoreError>;
    /// Every namespace, sorted by name.
    async fn list_namespaces(&self) -> Result<Vec<NamespaceRecord>, StoreError>;
    /// The head revision.
    async fn head(&self, ns: NamespaceId) -> Result<Rev, StoreError>;
    /// Atomically: dedupe by idempotency key → `Duplicate`; require `info.rev == head + 1` and `committed_at_ms`
    /// ≥ the head's (else `RevisionConflict`); require every close to be a current version of this namespace and
    /// every reference closed under SIL-7 (else `Integrity`); write everything or nothing. Rejects
    /// `info.kind = Redaction` or non-empty redacted fields (`Integrity`).
    async fn append_revision(&self, batch: &RevisionBatch) -> Result<AppendOutcome, StoreError>;
    /// Atomically appends a `Redaction` revision (§4.8): same dedupe, CAS and time rules; requires
    /// `info.kind = Redaction`, only the redacted fields non-empty, every target present in this namespace and not
    /// yet redacted, and each new body / record equal to the stored one except in content fields and the mark
    /// (else `Integrity`); writes everything or nothing.
    async fn redact(&self, batch: &RevisionBatch) -> Result<AppendOutcome, StoreError>;
    /// Consistent snapshot of the whole namespace at its head.
    async fn load_namespace(&self, ns: NamespaceId) -> Result<NamespaceSnapshot, StoreError>;
    /// Batches for revisions `(after, after + limit]`, each reconstructed as appended, except that content
    /// redacted by a later revision is returned redacted (SIL-9).
    async fn revisions_since(
        &self,
        ns: NamespaceId,
        after: Rev,
        limit: u32,
    ) -> Result<Vec<RevisionBatch>, StoreError>;
}

/// Checks that `new` is `old` with only content fields replaced by redaction revision `rev` (spec 03 §4.8): same
/// id, subject, predicate, object kind (a node object unchanged), interval, `tx_from`, confidence, evidence,
/// cause, prior and attribute keys; `old` unredacted; `new` marked with `rev` and fields that the mark does not
/// list unchanged. Returns what differs (field names only).
pub fn check_redacted_body(
    old: &FactVersionBody,
    new: &FactVersionBody,
    rev: Rev,
) -> Result<(), &'static str> {
    if old.redaction.is_some() {
        return Err("already redacted");
    }
    let Some(mark) = &new.redaction else {
        return Err("mark missing");
    };
    if mark.rev != rev {
        return Err("mark revision");
    }
    if old.tx_from >= rev {
        return Err("tx_from");
    }
    let same_identity = old.id == new.id
        && old.subject == new.subject
        && old.predicate == new.predicate
        && old.valid == new.valid
        && old.tx_from == new.tx_from
        && old.confidence == new.confidence
        && old.evidence_count == new.evidence_count
        && old.evidence_at_ms == new.evidence_at_ms
        && old.cause == new.cause
        && old.prior == new.prior;
    if !same_identity {
        return Err("non-content field");
    }
    let object_ok = match (&old.object, &new.object) {
        (FactObject::Node(a), FactObject::Node(b)) => a == b && !mark.object,
        (FactObject::Literal(a), FactObject::Literal(b)) => {
            a.same_kind(b) && (mark.object || a == b)
        }
        _ => false,
    };
    if !object_ok {
        return Err("object");
    }
    if !mark.source_id && old.provenance.source_id != new.provenance.source_id {
        return Err("source_id");
    }
    let keys_same = old.provenance.attributes.len() == new.provenance.attributes.len()
        && old
            .provenance
            .attributes
            .iter()
            .zip(new.provenance.attributes.iter())
            .all(|((ka, va), (kb, vb))| {
                ka == kb && (va == vb || mark.attribute_keys.binary_search(ka).is_ok())
            });
    if !keys_same {
        return Err("attributes");
    }
    let marked_keys_exist = mark.attribute_keys.windows(2).all(|w| w[0] < w[1])
        && mark
            .attribute_keys
            .iter()
            .all(|k| old.provenance.attributes.contains_key(k));
    if !marked_keys_exist || !(mark.object || mark.source_id || !mark.attribute_keys.is_empty()) {
        return Err("mark");
    }
    Ok(())
}

/// Checks that `new` is `old` with only the key replaced by redaction revision `rev`.
pub fn check_redacted_node(
    old: &NodeRecord,
    new: &NodeRecord,
    rev: Rev,
) -> Result<(), &'static str> {
    if old.redacted_rev.is_some() {
        return Err("already redacted");
    }
    if new.redacted_rev != Some(rev) || old.created_rev >= rev {
        return Err("redacted_rev");
    }
    if old.id != new.id || old.kind != new.kind || old.created_rev != new.created_rev {
        return Err("non-content field");
    }
    Ok(())
}
