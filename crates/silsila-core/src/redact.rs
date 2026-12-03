//! Ticketed redaction (spec 03 §4.8): request types and the planner. The engine never sees the sensitive value:
//! the host names versions and nodes, and the engine replaces the whole content of the selected fields.

use std::collections::{BTreeMap, BTreeSet};

use crate::arena::Arena;
use crate::error::{OpError, SilsilaError};
use crate::hash::IdSet;
use crate::limits::{
    MAX_MARKER_BYTES, MAX_REASON_BYTES, MAX_REDACT_EXPANDED, MAX_REDACT_TARGETS,
    MAX_TICKET_ID_BYTES,
};
use crate::model::{
    FactObject, FactVersionBody, FactVersionId, NodeId, NodeKey, NodeRecord, RedactionMark, Rev,
    RevisionInfo, RevisionKind, valid_label,
};
use crate::plan::{batch_time, check_labels};
use crate::store::RevisionBatch;

/// Host reference for one redaction, recorded on the redaction revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactTicket {
    /// `^[A-Za-z0-9_.:-]{1,128}$`, e.g. a host audit event id; also the PostgreSQL session guard.
    pub id: String,
    /// 1..=256 bytes, no control characters; must not contain the redacted value (host duty).
    pub reason: String,
    /// 1..=64 bytes of UTF-8, no control characters; the replacement text, e.g. [`DEFAULT_MARKER`].
    pub marker: String,
}

/// The default marker.
pub const DEFAULT_MARKER: &str = "[redacted]";

/// Which provenance attribute values to replace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttrSelector {
    /// None.
    None,
    /// Every attribute.
    All,
    /// Only these keys.
    Only(BTreeSet<String>),
    /// Every key except these.
    AllExcept(BTreeSet<String>),
}

impl AttrSelector {
    fn selects(&self, key: &str) -> bool {
        match self {
            AttrSelector::None => false,
            AttrSelector::All => true,
            AttrSelector::Only(keys) => keys.contains(key),
            AttrSelector::AllExcept(keys) => !keys.contains(key),
        }
    }
}

/// Which content fields of a version to replace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactFields {
    /// The literal object (a node object is never replaced).
    pub object: bool,
    /// `provenance.source_id`.
    pub source_id: bool,
    /// Provenance attribute values.
    pub attributes: AttrSelector,
}

impl RedactFields {
    /// Object, source id and every attribute.
    pub const ALL: RedactFields = RedactFields {
        object: true,
        source_id: true,
        attributes: AttrSelector::All,
    };
}

/// How listed versions expand into targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Expand {
    /// Only the listed versions.
    Exact,
    /// Default: every version of the listed versions' (subject, predicate) with the same stored object, in any tx
    /// state; this covers the copies made by `Trimmed` / `Ended` / `Reaffirmed` / `Merged` (D-03-18).
    #[default]
    SameObject,
}

/// A redaction request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactRequest {
    /// The ticket.
    pub ticket: RedactTicket,
    /// Stored on the redaction revision.
    pub source_id: String,
    /// Same dedupe as `WriteBatch`.
    pub idempotency_key: Option<String>,
    /// At most 1,024.
    pub versions: Vec<FactVersionId>,
    /// Expansion of `versions`.
    pub expand: Expand,
    /// Fields to replace on every version target.
    pub fields: RedactFields,
    /// Nodes whose key is replaced, at most 1,024.
    pub nodes: Vec<NodeId>,
}

/// The result of a redaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactResult {
    /// The redaction revision, or the head if nothing changed, or the original revision on dedupe.
    pub rev: Rev,
    /// Content was replaced.
    pub changed: bool,
    /// The idempotency key was already committed.
    pub deduplicated: bool,
    /// Versions redacted by this call, sorted.
    pub redacted_versions: Vec<FactVersionId>,
    /// Nodes redacted by this call, sorted.
    pub redacted_nodes: Vec<NodeId>,
    /// Version targets that carried a mark already (left unchanged), sorted.
    pub already_redacted: Vec<FactVersionId>,
    /// Node targets redacted already (left unchanged), sorted.
    pub already_redacted_nodes: Vec<NodeId>,
}

impl RedactResult {
    pub(crate) fn dedup(rev: Rev) -> Self {
        Self {
            rev,
            changed: false,
            deduplicated: true,
            redacted_versions: Vec::new(),
            redacted_nodes: Vec::new(),
            already_redacted: Vec::new(),
            already_redacted_nodes: Vec::new(),
        }
    }
}

/// What planning a redaction produced.
#[derive(Debug)]
pub(crate) enum PlannedRedaction {
    Dedup(Rev),
    NoChange(RedactResult),
    Batch(Box<RevisionBatch>, RedactResult),
}

fn valid_ticket_id(s: &str) -> bool {
    (1..=MAX_TICKET_ID_BYTES).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

fn validate(req: &RedactRequest) -> Result<(), SilsilaError> {
    let bad = |field| Err(SilsilaError::InvalidRedaction { field });
    if !valid_ticket_id(&req.ticket.id) {
        return bad("ticket");
    }
    if !valid_label(&req.ticket.reason, MAX_REASON_BYTES) {
        return bad("reason");
    }
    if !valid_label(&req.ticket.marker, MAX_MARKER_BYTES) {
        return bad("marker");
    }
    if req.versions.len() > MAX_REDACT_TARGETS || req.nodes.len() > MAX_REDACT_TARGETS {
        return bad("limits");
    }
    check_labels(&req.source_id, req.idempotency_key.as_ref()).map_err(|e| match e {
        SilsilaError::InvalidName { field } => SilsilaError::InvalidRedaction { field },
        other => other,
    })
}

/// The redacted body of `v`, or `None` when no field would change.
fn redacted_body(
    v: &FactVersionBody,
    fields: &RedactFields,
    marker: &str,
    rev: Rev,
) -> Option<FactVersionBody> {
    let mut b = v.clone();
    let mut mark = RedactionMark {
        rev,
        object: false,
        source_id: false,
        attribute_keys: Vec::new(),
    };
    if fields.object
        && let FactObject::Literal(l) = &v.object
    {
        b.object = FactObject::Literal(l.placeholder(marker));
        mark.object = true;
    }
    if fields.source_id {
        marker.clone_into(&mut b.provenance.source_id);
        mark.source_id = true;
    }
    for (k, val) in &mut b.provenance.attributes {
        if fields.attributes.selects(k) {
            marker.clone_into(val);
            mark.attribute_keys.push(k.clone());
        }
    }
    if !(mark.object || mark.source_id || !mark.attribute_keys.is_empty()) {
        return None;
    }
    b.redaction = Some(mark);
    Some(b)
}

/// Plans a redaction (§4.8 execution steps 1–4).
pub(crate) fn plan_redaction(
    a: &Arena,
    req: &RedactRequest,
    now_ms: i64,
) -> Result<PlannedRedaction, SilsilaError> {
    validate(req)?;
    if let Some(rev) = req.idempotency_key.as_ref().and_then(|k| a.idem.get(k)) {
        return Ok(PlannedRedaction::Dedup(*rev));
    }
    let rev = a.head().next();
    // Targets by position; sorted by id below (id order is the processing order of step 3).
    let mut targets: IdSet<usize> = IdSet::default();
    for (index, id) in req.versions.iter().enumerate() {
        let Some(&ix) = a.ver_by_id.get(id) else {
            return Err(SilsilaError::Op {
                index,
                error: OpError::UnknownVersion(*id),
            });
        };
        targets.insert(ix);
    }
    let mut nodes: BTreeMap<NodeId, usize> = BTreeMap::new();
    for (j, id) in req.nodes.iter().enumerate() {
        let Some(ix) = a.node_ix(*id) else {
            return Err(SilsilaError::Op {
                index: req.versions.len() + j,
                error: OpError::UnknownNode,
            });
        };
        nodes.insert(*id, ix);
    }
    if req.expand == Expand::SameObject {
        let mut listed: Vec<usize> = targets.iter().copied().collect();
        listed.sort_unstable();
        for ix in listed {
            let v = &a.bodies[ix];
            if v.redaction.is_some() {
                continue;
            }
            let si = a.node_by_id[&v.subject];
            for &j in &a.by_subject[si] {
                let w = &a.bodies[j];
                if w.predicate == v.predicate && w.object == v.object && w.redaction.is_none() {
                    targets.insert(j);
                }
            }
        }
    }
    let count = targets.len() + nodes.len();
    if count > MAX_REDACT_EXPANDED {
        return Err(SilsilaError::BatchTooLarge(count));
    }
    let mut targets: Vec<(FactVersionId, usize)> = targets
        .into_iter()
        .map(|ix| (a.bodies[ix].id, ix))
        .collect();
    targets.sort_unstable();
    let marker = req.ticket.marker.as_str();
    let mut result = RedactResult {
        rev,
        changed: false,
        deduplicated: false,
        redacted_versions: Vec::new(),
        redacted_nodes: Vec::new(),
        already_redacted: Vec::new(),
        already_redacted_nodes: Vec::new(),
    };
    let mut redacted = Vec::new();
    for (id, ix) in targets {
        let v = &a.bodies[ix];
        if v.redaction.is_some() {
            result.already_redacted.push(id);
        } else if let Some(b) = redacted_body(v, &req.fields, marker, rev) {
            result.redacted_versions.push(id);
            redacted.push(b);
        }
    }
    let mut redacted_nodes = Vec::new();
    for (id, ix) in nodes {
        let n = &a.nodes[ix];
        if n.redacted_rev.is_some() {
            result.already_redacted_nodes.push(id);
            continue;
        }
        let key = NodeKey::new(format!("{marker}:{id}"))
            .map_err(|_| SilsilaError::InvalidRedaction { field: "marker" })?;
        if a.node_by_key.contains_key(&(n.kind.clone(), key.clone())) {
            return Err(SilsilaError::InvalidRedaction { field: "marker" });
        }
        result.redacted_nodes.push(id);
        redacted_nodes.push(NodeRecord {
            key,
            redacted_rev: Some(rev),
            ..n.clone()
        });
    }
    result.changed = !(redacted.is_empty() && redacted_nodes.is_empty());
    if !result.changed && req.idempotency_key.is_none() {
        result.rev = a.head();
        return Ok(PlannedRedaction::NoChange(result));
    }
    let info = RevisionInfo {
        rev,
        committed_at_ms: batch_time(a, now_ms),
        kind: RevisionKind::Redaction {
            ticket_id: req.ticket.id.clone(),
            reason: req.ticket.reason.clone(),
        },
        source_id: req.source_id.clone(),
        idempotency_key: req.idempotency_key.clone(),
        attributes: BTreeMap::new(),
    };
    let batch = RevisionBatch {
        redacted,
        redacted_nodes,
        ..RevisionBatch::empty(a.record.id, info)
    };
    Ok(PlannedRedaction::Batch(Box::new(batch), result))
}

/// The request `Space::redact_version` stands for: one version, `Expand::SameObject`, `RedactFields::ALL`, no
/// nodes, `source_id = ticket.id`, `idempotency_key = "redact:<ticket id>:<version>"`.
pub(crate) fn version_request(version: FactVersionId, ticket: RedactTicket) -> RedactRequest {
    RedactRequest {
        source_id: ticket.id.clone(),
        idempotency_key: Some(format!("redact:{}:{}", ticket.id, version)),
        ticket,
        versions: vec![version],
        expand: Expand::SameObject,
        fields: RedactFields::ALL,
        nodes: Vec::new(),
    }
}
