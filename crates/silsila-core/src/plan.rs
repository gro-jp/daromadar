//! The write planner (spec 03 §4.2–§4.4): ops run in order against an overlay of the arena (base state plus the
//! changes planned so far), and the result is one canonical `RevisionBatch`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use crate::arena::Arena;
use crate::config::SilsilaConfig;
use crate::error::{OpError, SilsilaError};
use crate::inject::IdGen;
use crate::limits::{MAX_DESCRIPTION_BYTES, MAX_IDEMPOTENCY_KEY_BYTES, MAX_SOURCE_ID_BYTES};
use crate::model::{
    Cardinality, Confidence, EpochMs, FactObject, FactVersionBody, FactVersionId, Interval,
    Literal, NodeId, NodeKey, NodeKind, NodeRecord, PredicateDef, PredicateName, Provenance, Rev,
    RevisionInfo, RevisionKind, ValueType, VersionCause,
};
use crate::ops::{
    FactObjectRef, NewValue, NodeRef, ObjectSelector, Op, OpOutcome, WriteBatch, WriteResult,
};
use crate::store::RevisionBatch;

/// What planning produced.
#[derive(Debug)]
pub(crate) enum Planned {
    /// The key was already committed at this revision.
    Dedup(Rev),
    /// Nothing to append (no row change and no key).
    NoChange(WriteResult),
    /// A batch to append, and the result to return once it is committed.
    Batch(Box<RevisionBatch>, WriteResult),
}

/// `WriteResult` of a deduplicated batch.
pub(crate) fn dedup_result(rev: Rev) -> WriteResult {
    WriteResult {
        rev,
        changed: false,
        deduplicated: true,
        ops: Vec::new(),
    }
}

/// Checks the batch-level labels shared by writes and redactions.
pub(crate) fn check_labels(source_id: &str, key: Option<&String>) -> Result<(), SilsilaError> {
    if !(1..=MAX_SOURCE_ID_BYTES).contains(&source_id.len()) {
        return Err(SilsilaError::InvalidName { field: "source_id" });
    }
    if key.is_some_and(|k| !(1..=MAX_IDEMPOTENCY_KEY_BYTES).contains(&k.len())) {
        return Err(SilsilaError::InvalidName {
            field: "idempotency_key",
        });
    }
    Ok(())
}

/// The batch time of §4.2 step 2: `max(now, committed_at_ms(head))`.
pub(crate) fn batch_time(a: &Arena, now_ms: i64) -> EpochMs {
    EpochMs(now_ms).max(a.time_of_rev(a.head()))
}

/// Plans one write batch (§4.2 steps 1–6).
pub(crate) fn plan_write(
    a: &Arena,
    batch: &WriteBatch,
    now_ms: i64,
    ids: &dyn IdGen,
    cfg: &SilsilaConfig,
) -> Result<Planned, SilsilaError> {
    if let Some(rev) = batch.idempotency_key.as_ref().and_then(|k| a.idem.get(k)) {
        return Ok(Planned::Dedup(*rev));
    }
    if batch.ops.len() > cfg.max_ops_per_batch {
        return Err(SilsilaError::BatchTooLarge(batch.ops.len()));
    }
    check_labels(&batch.source_id, batch.idempotency_key.as_ref())?;
    let rev = a.head().next();
    let t = batch_time(a, now_ms);
    let mut p = Planner::new(a, rev, t, ids, cfg);
    for (index, op) in batch.ops.iter().enumerate() {
        p.outcome = OpOutcome::default();
        p.changed_in_op = false;
        p.op(op).map_err(|e| match e {
            Fail::Op(error) => SilsilaError::Op { index, error },
            Fail::Engine(e) => e,
        })?;
        let mut outcome = std::mem::take(&mut p.outcome);
        outcome.no_op = !p.changed_in_op;
        p.outcomes.push(outcome);
    }
    Ok(p.finish(batch, a.head()))
}

/// Why an op failed.
enum Fail {
    Op(OpError),
    Engine(SilsilaError),
}

impl From<OpError> for Fail {
    fn from(e: OpError) -> Self {
        Fail::Op(e)
    }
}

/// A resolved selector.
enum Sel {
    Any,
    Exactly(FactObject),
}

impl Sel {
    fn matches(&self, v: &FactVersionBody) -> bool {
        match self {
            Sel::Any => true,
            Sel::Exactly(o) => v.same_object(o),
        }
    }
}

/// A resolved new value.
struct NewVal {
    object: FactObject,
    confidence: Confidence,
    provenance: Provenance,
}

type SpKey = (NodeId, PredicateName);

struct Planner<'a> {
    a: &'a Arena,
    rev: Rev,
    t: EpochMs,
    ids: &'a dyn IdGen,
    cfg: &'a SilsilaConfig,
    new_preds: BTreeMap<PredicateName, PredicateDef>,
    new_nodes: BTreeMap<NodeId, NodeRecord>,
    new_node_by_key: HashMap<(NodeKind, NodeKey), NodeId>,
    inserts: BTreeMap<FactVersionId, Arc<FactVersionBody>>,
    closes: BTreeSet<FactVersionId>,
    /// Inserts of this batch that a later op closed again: removed id → its prior (§4.2 step 4).
    cancelled: HashMap<FactVersionId, Option<FactVersionId>>,
    /// Current versions per (subject, predicate) in the overlay, filled from the arena on first use.
    cur: HashMap<SpKey, Vec<Arc<FactVersionBody>>>,
    outcome: OpOutcome,
    changed_in_op: bool,
    outcomes: Vec<OpOutcome>,
}

impl<'a> Planner<'a> {
    fn new(a: &'a Arena, rev: Rev, t: EpochMs, ids: &'a dyn IdGen, cfg: &'a SilsilaConfig) -> Self {
        Self {
            a,
            rev,
            t,
            ids,
            cfg,
            new_preds: BTreeMap::new(),
            new_nodes: BTreeMap::new(),
            new_node_by_key: HashMap::new(),
            inserts: BTreeMap::new(),
            closes: BTreeSet::new(),
            cancelled: HashMap::new(),
            cur: HashMap::new(),
            outcome: OpOutcome::default(),
            changed_in_op: false,
            outcomes: Vec::new(),
        }
    }

    fn op(&mut self, op: &Op) -> Result<(), Fail> {
        match op {
            Op::DefinePredicate {
                name,
                cardinality,
                value_type,
                description,
            } => self.define(name, *cardinality, value_type, description),
            Op::EnsureNode { kind, key } => {
                let id = self.ensure(kind, key);
                self.outcome.node = Some(id);
                Ok(())
            }
            Op::Assert {
                subject,
                predicate,
                value,
                valid,
            } => {
                let s = self.subject(subject)?;
                let def = self.pred(predicate)?;
                check_interval(valid)?;
                let n = self.new_value(value, &def)?;
                let sel = match def.cardinality {
                    Cardinality::Functional => Sel::Any,
                    Cardinality::Multi => Sel::Exactly(n.object.clone()),
                };
                self.overwrite(s, predicate, &sel, valid, Some(n), VersionCause::Asserted);
                Ok(())
            }
            Op::Correct {
                subject,
                predicate,
                replace,
                with,
                valid,
            } => {
                let s = self.subject(subject)?;
                let def = self.pred(predicate)?;
                check_interval(valid)?;
                let sel = self.selector(replace, &def)?;
                let n = with.as_ref().map(|w| self.new_value(w, &def)).transpose()?;
                let sel = match (def.cardinality, &n, sel) {
                    (Cardinality::Functional, Some(_), Sel::Exactly(_)) => {
                        return Err(OpError::SelectorNotAllowed(predicate.to_string()).into());
                    }
                    (_, _, sel) => sel,
                };
                self.overwrite(s, predicate, &sel, valid, n, VersionCause::Corrected);
                Ok(())
            }
            Op::End {
                subject,
                predicate,
                object,
                at,
            } => {
                let s = self.subject(subject)?;
                let def = self.pred(predicate)?;
                let sel = self.selector(object, &def)?;
                let mut hits: Vec<Arc<FactVersionBody>> = self
                    .cur(s, predicate)
                    .iter()
                    .filter(|v| sel.matches(v) && v.valid.contains(*at))
                    .cloned()
                    .collect();
                hits.sort_by_key(|v| v.id);
                for v in hits {
                    self.close(&v);
                    if v.valid.from < *at {
                        let valid = Interval {
                            from: v.valid.from,
                            to: Some(*at),
                        };
                        self.insert_copy(&v, valid, VersionCause::Ended);
                    }
                }
                Ok(())
            }
            Op::Retract { versions } => {
                for id in versions {
                    self.retract(*id)?;
                }
                Ok(())
            }
            Op::RetractMatching {
                subject,
                predicate,
                object,
            } => {
                let s = self.subject(subject)?;
                let def = self.pred(predicate)?;
                let sel = self.selector(object, &def)?;
                let mut hits: Vec<Arc<FactVersionBody>> = self
                    .cur(s, predicate)
                    .iter()
                    .filter(|v| sel.matches(v))
                    .cloned()
                    .collect();
                hits.sort_by_key(|v| v.id);
                for v in hits {
                    self.close(&v);
                }
                Ok(())
            }
        }
    }

    fn define(
        &mut self,
        name: &PredicateName,
        cardinality: Cardinality,
        value_type: &ValueType,
        description: &str,
    ) -> Result<(), Fail> {
        if description.len() > MAX_DESCRIPTION_BYTES {
            return Err(OpError::TooLarge {
                field: "description",
            }
            .into());
        }
        let existing = self.a.def(name).or_else(|| self.new_preds.get(name));
        match existing {
            Some(d)
                if d.cardinality == cardinality
                    && d.value_type == *value_type
                    && d.description == description =>
            {
                Ok(())
            }
            Some(_) => Err(OpError::PredicateConflict(name.to_string()).into()),
            None => {
                self.new_preds.insert(
                    name.clone(),
                    PredicateDef {
                        name: name.clone(),
                        cardinality,
                        value_type: value_type.clone(),
                        description: description.to_owned(),
                        defined_rev: self.rev,
                    },
                );
                self.changed_in_op = true;
                Ok(())
            }
        }
    }

    fn pred(&self, name: &PredicateName) -> Result<PredicateDef, OpError> {
        self.a
            .def(name)
            .or_else(|| self.new_preds.get(name))
            .cloned()
            .ok_or_else(|| OpError::UnknownPredicate(name.to_string()))
    }

    /// The kind of a node of this namespace (base or created in this batch).
    fn node_kind(&self, id: NodeId) -> Option<&NodeKind> {
        match self.a.node_ix(id) {
            Some(ix) => Some(&self.a.nodes[ix].kind),
            None => self.new_nodes.get(&id).map(|n| &n.kind),
        }
    }

    fn ensure(&mut self, kind: &NodeKind, key: &NodeKey) -> NodeId {
        let k = (kind.clone(), key.clone());
        if let Some(&ix) = self.a.node_by_key.get(&k) {
            return self.a.nodes[ix].id;
        }
        if let Some(id) = self.new_node_by_key.get(&k) {
            return *id;
        }
        let id = NodeId(self.ids.new_uuid());
        self.new_nodes.insert(
            id,
            NodeRecord {
                id,
                kind: kind.clone(),
                key: key.clone(),
                created_rev: self.rev,
                redacted_rev: None,
            },
        );
        self.new_node_by_key.insert(k, id);
        self.changed_in_op = true;
        id
    }

    fn resolve_node(&mut self, r: &NodeRef) -> Result<NodeId, OpError> {
        match r {
            NodeRef::Id(id) => self.node_kind(*id).map(|_| *id).ok_or(OpError::UnknownNode),
            NodeRef::Key { kind, key } => {
                let k = (kind.clone(), key.clone());
                self.a
                    .node_by_key
                    .get(&k)
                    .map(|&ix| self.a.nodes[ix].id)
                    .or_else(|| self.new_node_by_key.get(&k).copied())
                    .ok_or(OpError::UnknownNode)
            }
            NodeRef::Ensure { kind, key } => Ok(self.ensure(kind, key)),
        }
    }

    fn subject(&mut self, r: &NodeRef) -> Result<NodeId, OpError> {
        let s = self.resolve_node(r)?;
        self.outcome.node = Some(s);
        Ok(s)
    }

    fn object(&mut self, o: &FactObjectRef, def: &PredicateDef) -> Result<FactObject, OpError> {
        let mismatch = || OpError::ValueTypeMismatch(def.name.to_string());
        match o {
            FactObjectRef::Node(r) => {
                let ValueType::Node { kind } = &def.value_type else {
                    return Err(mismatch());
                };
                let id = self.resolve_node(r)?;
                if kind.as_ref().is_some_and(|k| self.node_kind(id) != Some(k)) {
                    return Err(mismatch());
                }
                Ok(FactObject::Node(id))
            }
            FactObjectRef::Literal(l) => {
                if !def.value_type.accepts_literal(l) {
                    return Err(mismatch());
                }
                if let Literal::Text(s) = l
                    && s.len() > self.cfg.max_text_literal_bytes
                {
                    return Err(OpError::TooLarge { field: "literal" });
                }
                Ok(FactObject::Literal(l.clone()))
            }
        }
    }

    fn selector(&mut self, s: &ObjectSelector, def: &PredicateDef) -> Result<Sel, OpError> {
        match s {
            ObjectSelector::Any => Ok(Sel::Any),
            ObjectSelector::Exactly(o) => Ok(Sel::Exactly(self.object(o, def)?)),
        }
    }

    fn new_value(&mut self, v: &NewValue, def: &PredicateDef) -> Result<NewVal, OpError> {
        let object = self.object(&v.object, def)?;
        v.provenance.validate()?;
        Ok(NewVal {
            object,
            confidence: v.confidence,
            provenance: v.provenance.clone(),
        })
    }

    /// The overlay's current versions of (s, p).
    fn cur(&mut self, s: NodeId, p: &PredicateName) -> &mut Vec<Arc<FactVersionBody>> {
        let a = self.a;
        self.cur.entry((s, p.clone())).or_insert_with(|| {
            a.current_of(s, p)
                .iter()
                .map(|&ix| a.bodies[ix].clone())
                .collect()
        })
    }

    fn close(&mut self, v: &Arc<FactVersionBody>) {
        let id = v.id;
        self.cur(v.subject, &v.predicate).retain(|x| x.id != id);
        if self.inserts.remove(&id).is_some() {
            // §4.2 step 4: an insert of this batch closed again is removed instead of being closed.
            self.cancelled.insert(id, v.prior);
        } else {
            self.closes.insert(id);
        }
        self.outcome.closed.push(id);
        self.changed_in_op = true;
    }

    fn insert(&mut self, mut body: FactVersionBody) {
        if let Some(p) = body.prior
            && let Some(rewired) = self.cancelled.get(&p)
        {
            body.prior = *rewired;
        }
        let body = Arc::new(body);
        self.cur(body.subject, &body.predicate).push(body.clone());
        self.outcome.inserted.push(body.id);
        self.inserts.insert(body.id, body);
        self.changed_in_op = true;
    }

    fn new_id(&self) -> FactVersionId {
        FactVersionId(self.ids.new_uuid())
    }

    /// A copy of `v` over `valid` (a `Trimmed` or `Ended` remainder): confidence, evidence, provenance and
    /// redaction mark kept.
    fn insert_copy(&mut self, v: &FactVersionBody, valid: Interval, cause: VersionCause) {
        let body = FactVersionBody {
            id: self.new_id(),
            valid,
            tx_from: self.rev,
            cause,
            prior: Some(v.id),
            ..v.clone()
        };
        self.insert(body);
    }

    /// The overwrite primitive of §4.3.
    fn overwrite(
        &mut self,
        s: NodeId,
        p: &PredicateName,
        sel: &Sel,
        i: &Interval,
        new: Option<NewVal>,
        cause_new: VersionCause,
    ) {
        let o = new.as_ref().map(|n| n.object.clone());
        // 1. victims: other values inside I
        let mut victims: Vec<Arc<FactVersionBody>> = self
            .cur(s, p)
            .iter()
            .filter(|v| {
                sel.matches(v)
                    && v.valid.overlaps(i)
                    && !o.as_ref().is_some_and(|o| v.same_object(o))
            })
            .cloned()
            .collect();
        victims.sort_by_key(|v| v.id);
        for v in victims {
            self.close(&v);
            let (left, right) = v.valid.minus(i);
            for part in [left, right].into_iter().flatten() {
                self.insert_copy(&v, part, VersionCause::Trimmed);
            }
        }
        // 2. the new value
        let (Some(n), Some(o)) = (new, o) else {
            return;
        };
        let mut same: Vec<Arc<FactVersionBody>> = self
            .cur(s, p)
            .iter()
            .filter(|v| v.same_object(&o) && v.valid.touches(i))
            .cloned()
            .collect();
        same.sort_by_key(|v| v.id);
        let (rev, t) = (self.rev, self.t);
        let fresh = |id, valid, cause, prior, evidence_count| FactVersionBody {
            id,
            subject: s,
            predicate: p.clone(),
            object: o.clone(),
            valid,
            tx_from: rev,
            confidence: n.confidence,
            evidence_count,
            evidence_at_ms: t,
            cause,
            prior,
            provenance: n.provenance.clone(),
            redaction: None,
        };
        match same.as_slice() {
            [v] if v.valid.contains_interval(i) => {
                let same_source = n.provenance.source_id == v.provenance.source_id;
                if same_source && n.confidence == v.confidence {
                    return; // contained re-assertion: no-op (D-03-8)
                }
                let v = v.clone();
                self.close(&v);
                let count = v.evidence_count.saturating_add(u32::from(!same_source));
                let body = fresh(
                    self.new_id(),
                    v.valid,
                    VersionCause::Reaffirmed,
                    Some(v.id),
                    count,
                );
                self.insert(body);
            }
            [] => {
                let body = fresh(self.new_id(), *i, cause_new, None, 1);
                self.insert(body);
            }
            _ => {
                let hull = same.iter().fold(*i, |u, v| u.hull(&v.valid));
                let prior = same.iter().min_by_key(|v| v.valid.from).map(|v| v.id);
                let count = same
                    .iter()
                    .fold(1u32, |c, v| c.saturating_add(v.evidence_count));
                for v in &same {
                    self.close(v);
                }
                let body = fresh(self.new_id(), hull, VersionCause::Merged, prior, count);
                self.insert(body);
            }
        }
    }

    fn retract(&mut self, id: FactVersionId) -> Result<(), Fail> {
        if let Some(v) = self.inserts.get(&id).cloned() {
            self.close(&v);
            return Ok(());
        }
        if self.cancelled.contains_key(&id) || self.closes.contains(&id) {
            return Ok(()); // already closed in this batch
        }
        let Some(&ix) = self.a.ver_by_id.get(&id) else {
            return Err(OpError::UnknownVersion(id).into());
        };
        if self.a.tx_to[ix].is_none() {
            let v = self.a.bodies[ix].clone();
            self.close(&v);
        }
        Ok(())
    }

    fn finish(mut self, batch: &WriteBatch, head: Rev) -> Planned {
        let cancelled = &self.cancelled;
        for o in &mut self.outcomes {
            o.inserted.retain(|id| !cancelled.contains_key(id));
            o.closed.retain(|id| !cancelled.contains_key(id));
            o.inserted.sort();
            o.closed.sort();
        }
        let info = RevisionInfo {
            rev: self.rev,
            committed_at_ms: self.t,
            kind: RevisionKind::Write,
            source_id: batch.source_id.clone(),
            idempotency_key: batch.idempotency_key.clone(),
            attributes: batch.attributes.clone(),
        };
        let rb = RevisionBatch {
            predicates: self.new_preds.into_values().collect(),
            nodes: self.new_nodes.into_values().collect(),
            closes: self.closes.into_iter().collect(),
            inserts: self
                .inserts
                .into_values()
                .map(|b| Arc::try_unwrap(b).unwrap_or_else(|b| (*b).clone()))
                .collect(),
            ..RevisionBatch::empty(self.a.record.id, info)
        };
        let changed = rb.has_rows();
        if !changed && batch.idempotency_key.is_none() {
            return Planned::NoChange(WriteResult {
                rev: head,
                changed: false,
                deduplicated: false,
                ops: self.outcomes,
            });
        }
        let result = WriteResult {
            rev: self.rev,
            changed,
            deduplicated: false,
            ops: self.outcomes,
        };
        Planned::Batch(Box::new(rb), result)
    }
}

fn check_interval(i: &Interval) -> Result<(), Fail> {
    if i.is_valid() {
        Ok(())
    } else {
        Err(Fail::Engine(SilsilaError::InvalidInterval))
    }
}
