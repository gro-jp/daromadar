//! The in-memory index arena of one namespace (spec 03 §6): applying revisions (§6.3), loading (§6.4) and the
//! SIL-4 / SIL-5 checks. Queries are in `query.rs`, PPR in `ppr.rs`.
//!
//! Every output is sorted as spec 03 §5.3 and §7 specify; `HashMap` iteration order is never observable.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crate::error::SilsilaError;
use crate::hash::{IdMap, IdSet};
use crate::model::{
    Cardinality, EpochMs, FactObject, FactVersion, FactVersionBody, FactVersionId, NamespaceRecord,
    NodeId, NodeKey, NodeKind, NodeRecord, PredicateDef, PredicateName, Rev, RevisionInfo,
    RevisionKind,
};
use crate::store::{NamespaceSnapshot, RevisionBatch, check_redacted_body, check_redacted_node};
use crate::view::TxView;

/// Arena of one namespace. Indexes are positions: a node's position (`NodeIx`) follows `(created_rev, id)`, a
/// version's position (`VerIx`) follows `(tx_from, id)`, whether the arena was built live or loaded (SIL-8).
#[derive(Debug, Clone)]
pub(crate) struct Arena {
    pub(crate) record: NamespaceRecord,
    /// Index = rev - 1.
    pub(crate) revisions: Vec<RevisionInfo>,
    /// Parallel to `revisions`: the versions each revision closed, sorted by id.
    pub(crate) closed_at: Vec<Vec<usize>>,
    pub(crate) idem: HashMap<String, Rev>,
    pub(crate) predicates: BTreeMap<PredicateName, (usize, PredicateDef)>,
    pub(crate) nodes: Vec<NodeRecord>,
    pub(crate) node_by_id: IdMap<NodeId, usize>,
    pub(crate) node_by_key: HashMap<(NodeKind, NodeKey), usize>,
    /// An `Arc` is swapped only by a redaction (SIL-1 b).
    pub(crate) bodies: Vec<Arc<FactVersionBody>>,
    /// Parallel to `bodies`; closed once (SIL-1 a).
    pub(crate) tx_to: Vec<Option<Rev>>,
    pub(crate) ver_by_id: IdMap<FactVersionId, usize>,
    /// Per node: every version with this subject, in position order.
    pub(crate) by_subject: Vec<Vec<usize>>,
    /// Per node: every version with object `Node(n)`, in position order.
    pub(crate) by_object: Vec<Vec<usize>>,
    /// Current versions per (subject, predicate position), sorted by (valid.from, id).
    pub(crate) current_sp: IdMap<(usize, usize), Vec<usize>>,
    /// Per node: current node-object versions as subject, sorted by id.
    pub(crate) cur_out: Vec<Vec<usize>>,
    /// Per node: current node-object versions as object, sorted by id.
    pub(crate) cur_in: Vec<Vec<usize>>,
    pub(crate) current_count: u64,
}

/// Per redacted version and node of a batch: the arena position to replace, or `None` when already equal.
type RedactionPlan = (Vec<Option<usize>>, Vec<Option<usize>>);

/// The query order of spec 03 §5.3: (predicate, valid.from, object, id).
pub(crate) fn fact_order(a: &FactVersionBody, b: &FactVersionBody) -> Ordering {
    a.predicate
        .cmp(&b.predicate)
        .then(a.valid.from.cmp(&b.valid.from))
        .then_with(|| a.object.cmp(&b.object))
        .then(a.id.cmp(&b.id))
}

/// SIL-4 (functional disjointness) and SIL-5 (same-object separation) over one (subject, predicate)'s visible
/// versions. Returns the violated invariant.
pub(crate) fn check_separation(
    card: Cardinality,
    versions: &[&FactVersionBody],
) -> Result<(), &'static str> {
    let mut sorted: Vec<&FactVersionBody> = versions.to_vec();
    sorted.sort_by(|a, b| a.valid.from.cmp(&b.valid.from).then(a.id.cmp(&b.id)));
    if card == Cardinality::Functional
        && sorted.windows(2).any(|w| w[0].valid.overlaps(&w[1].valid))
    {
        return Err("SIL-4");
    }
    let mut groups: BTreeMap<&FactObject, Vec<&FactVersionBody>> = BTreeMap::new();
    for v in sorted.iter().filter(|v| !v.object_redacted()) {
        groups.entry(&v.object).or_default().push(v);
    }
    if groups
        .values()
        .any(|g| g.windows(2).any(|w| w[0].valid.touches(&w[1].valid)))
    {
        return Err("SIL-5");
    }
    Ok(())
}

/// Inserts `ix` into `list`, which is sorted by the unique `key`. Appending (the common case: ids grow) is O(1).
fn insert_sorted_by<F>(list: &mut Vec<usize>, ix: usize, key: F)
where
    F: Fn(usize) -> (EpochMs, FactVersionId),
{
    let k = key(ix);
    if list.last().is_none_or(|&j| key(j) < k) {
        list.push(ix);
        return;
    }
    let pos = list.partition_point(|&j| key(j) < k);
    list.insert(pos, ix);
}

/// Removes `ix` from `list`, which is sorted by the unique `key`.
fn remove_sorted_by<F>(list: &mut Vec<usize>, ix: usize, key: F)
where
    F: Fn(usize) -> (EpochMs, FactVersionId),
{
    let k = key(ix);
    let pos = list.partition_point(|&j| key(j) < k);
    if list.get(pos) == Some(&ix) {
        list.remove(pos);
    }
}

impl Arena {
    /// An empty arena (revision 0).
    pub(crate) fn new(record: NamespaceRecord) -> Self {
        Self {
            record,
            revisions: Vec::new(),
            closed_at: Vec::new(),
            idem: HashMap::new(),
            predicates: BTreeMap::new(),
            nodes: Vec::new(),
            node_by_id: IdMap::default(),
            node_by_key: HashMap::new(),
            bodies: Vec::new(),
            tx_to: Vec::new(),
            ver_by_id: IdMap::default(),
            by_subject: Vec::new(),
            by_object: Vec::new(),
            current_sp: IdMap::default(),
            cur_out: Vec::new(),
            cur_in: Vec::new(),
            current_count: 0,
        }
    }

    pub(crate) fn corrupt(&self, detail: impl Into<String>) -> SilsilaError {
        SilsilaError::Corrupt {
            namespace: self.record.id,
            detail: detail.into(),
        }
    }

    pub(crate) fn head(&self) -> Rev {
        Rev(self.revisions.len() as u64)
    }

    /// `committed_at_ms(r)`; revision 0 has the namespace's `created_at_ms` (§5.2).
    pub(crate) fn time_of_rev(&self, r: Rev) -> EpochMs {
        if r.0 == 0 {
            return self.record.created_at_ms;
        }
        usize::try_from(r.0 - 1)
            .ok()
            .and_then(|i| self.revisions.get(i))
            .map_or(self.record.created_at_ms, |info| info.committed_at_ms)
    }

    /// `max { r : committed_at_ms(r) <= t }`, or 0 (§5.2).
    pub(crate) fn rev_at_time(&self, t: EpochMs) -> Rev {
        Rev(self
            .revisions
            .partition_point(|info| info.committed_at_ms <= t) as u64)
    }

    /// Resolves the transaction axis of a view.
    pub(crate) fn resolve(&self, tx: TxView) -> Result<Rev, SilsilaError> {
        match tx {
            TxView::Current => Ok(self.head()),
            TxView::AsOfRev(r) if r > self.head() => Err(SilsilaError::RevisionInFuture(r)),
            TxView::AsOfRev(r) => Ok(r),
            TxView::AsOfTime(t) => Ok(self.rev_at_time(t)),
        }
    }

    pub(crate) fn pred_ix(&self, name: &PredicateName) -> Option<usize> {
        self.predicates.get(name).map(|(ix, _)| *ix)
    }

    pub(crate) fn def(&self, name: &PredicateName) -> Option<&PredicateDef> {
        self.predicates.get(name).map(|(_, d)| d)
    }

    pub(crate) fn node_ix(&self, id: NodeId) -> Option<usize> {
        self.node_by_id.get(&id).copied()
    }

    /// The stored version (with its stored `tx_to`).
    pub(crate) fn stored(&self, ix: usize) -> FactVersion {
        FactVersion {
            body: self.bodies[ix].clone(),
            tx_to: self.tx_to[ix],
        }
    }

    /// The version as a view-scoped read returns it (`tx_to` projected to `None`, SIL-6).
    pub(crate) fn projected(&self, ix: usize) -> FactVersion {
        FactVersion {
            body: self.bodies[ix].clone(),
            tx_to: None,
        }
    }

    /// Current versions of (subject, predicate), sorted by (valid.from, id).
    pub(crate) fn current_of(&self, s: NodeId, p: &PredicateName) -> &[usize] {
        match (self.node_ix(s), self.pred_ix(p)) {
            (Some(si), Some(pi)) => self.current_sp.get(&(si, pi)).map_or(&[], Vec::as_slice),
            _ => &[],
        }
    }

    /// Applies one committed revision (§6.3). Every check runs before anything changes, so an error leaves the
    /// arena as it was.
    pub(crate) fn apply(&mut self, b: RevisionBatch) -> Result<(), SilsilaError> {
        if b.namespace != self.record.id {
            return Err(self.corrupt(format!("batch of namespace {}", b.namespace)));
        }
        let head = self.head();
        if b.info.rev != head.next() || b.info.committed_at_ms < self.time_of_rev(head) {
            return Err(self.corrupt(format!(
                "revision {} does not follow head {} in order and time",
                b.info.rev.0, head.0
            )));
        }
        if b.is_redaction() {
            if !(b.predicates.is_empty()
                && b.nodes.is_empty()
                && b.closes.is_empty()
                && b.inserts.is_empty())
            {
                return Err(self.corrupt(format!(
                    "redaction revision {} carries writes",
                    b.info.rev.0
                )));
            }
            let plan = self.check_redaction(&b).map_err(|d| self.corrupt(d))?;
            self.mutate_redaction(b, plan);
        } else {
            if !(b.redacted.is_empty() && b.redacted_nodes.is_empty()) {
                return Err(self.corrupt(format!(
                    "write revision {} carries redactions",
                    b.info.rev.0
                )));
            }
            self.check_write(&b).map_err(|d| self.corrupt(d))?;
            self.mutate_write(b);
        }
        Ok(())
    }

    fn push_revision(&mut self, info: RevisionInfo, closed: Vec<usize>) {
        if let Some(k) = &info.idempotency_key {
            self.idem.insert(k.clone(), info.rev);
        }
        self.revisions.push(info);
        self.closed_at.push(closed);
    }

    fn check_write(&self, b: &RevisionBatch) -> Result<(), String> {
        let rev = b.info.rev;
        let mut new_preds: HashMap<&PredicateName, &PredicateDef> = HashMap::new();
        for p in &b.predicates {
            if p.defined_rev != rev
                || self.predicates.contains_key(&p.name)
                || new_preds.insert(&p.name, p).is_some()
            {
                return Err(format!("predicate {} at revision {}", p.name, rev.0));
            }
        }
        let mut new_nodes = IdSet::default();
        let mut new_keys = HashSet::new();
        for n in &b.nodes {
            if n.created_rev != rev
                || self.node_by_id.contains_key(&n.id)
                || self
                    .node_by_key
                    .contains_key(&(n.kind.clone(), n.key.clone()))
                || !new_nodes.insert(n.id)
                || !new_keys.insert((&n.kind, &n.key))
            {
                return Err(format!("node {} at revision {}", n.id, rev.0));
            }
        }
        let mut closes = IdSet::default();
        for id in &b.closes {
            let current = self
                .ver_by_id
                .get(id)
                .is_some_and(|&ix| self.tx_to[ix].is_none());
            if !current || !closes.insert(*id) {
                return Err(format!("close of {id} at revision {} (not current)", rev.0));
            }
        }
        let node_ok = |n: &NodeId| self.node_by_id.contains_key(n) || new_nodes.contains(n);
        let mut ids = IdSet::default();
        for v in &b.inserts {
            let refs = node_ok(&v.subject)
                && (self.predicates.contains_key(&v.predicate)
                    || new_preds.contains_key(&v.predicate))
                && v.object.as_node().is_none_or(|n| node_ok(&n));
            if v.tx_from != rev
                || self.ver_by_id.contains_key(&v.id)
                || !ids.insert(v.id)
                || !refs
                || !v.valid.is_valid()
                || v.evidence_count == 0
            {
                return Err(format!("insert of {} at revision {}", v.id, rev.0));
            }
        }
        // SIL-4 / SIL-5 on every touched (subject, predicate) after the revision.
        let mut touched: BTreeMap<(NodeId, &PredicateName), Vec<&FactVersionBody>> =
            BTreeMap::new();
        for id in &b.closes {
            if let Some(&ix) = self.ver_by_id.get(id) {
                let v = &self.bodies[ix];
                touched.entry((v.subject, &v.predicate)).or_default();
            }
        }
        for v in &b.inserts {
            touched
                .entry((v.subject, &v.predicate))
                .or_default()
                .push(v);
        }
        for ((s, p), list) in &mut touched {
            for &ix in self.current_of(*s, p) {
                if !closes.contains(&self.bodies[ix].id) {
                    list.push(&self.bodies[ix]);
                }
            }
            let card = self
                .def(p)
                .or_else(|| new_preds.get(p).copied())
                .map_or(Cardinality::Multi, |d| d.cardinality);
            check_separation(card, list).map_err(|inv| {
                format!(
                    "{inv} violated for subject {s} predicate {p} at revision {}",
                    rev.0
                )
            })?;
        }
        Ok(())
    }

    /// Applies a checked write revision, moving its rows into the arena (no copy of the bodies).
    fn mutate_write(&mut self, b: RevisionBatch) {
        let RevisionBatch {
            info,
            predicates,
            mut nodes,
            closes,
            mut inserts,
            ..
        } = b;
        let rev = info.rev;
        for p in predicates {
            let ix = self.predicates.len();
            self.predicates.insert(p.name.clone(), (ix, p));
        }
        nodes.sort_by_key(|n| n.id);
        for n in nodes {
            let ix = self.nodes.len();
            self.node_by_id.insert(n.id, ix);
            self.node_by_key.insert((n.kind.clone(), n.key.clone()), ix);
            self.nodes.push(n);
            self.by_subject.push(Vec::new());
            self.by_object.push(Vec::new());
            self.cur_out.push(Vec::new());
            self.cur_in.push(Vec::new());
        }
        let mut closed: Vec<usize> = closes
            .iter()
            .filter_map(|id| self.ver_by_id.get(id).copied())
            .collect();
        closed.sort_by_key(|&ix| self.bodies[ix].id);
        for &ix in &closed {
            self.tx_to[ix] = Some(rev);
            self.unindex_current(ix);
        }
        self.push_revision(info, closed);
        inserts.sort_by_key(|v| v.id);
        // Inserts of one batch mostly share a few predicates: remember the last lookup.
        let mut last_pred: Option<(PredicateName, usize)> = None;
        for v in inserts {
            let ix = self.bodies.len();
            self.ver_by_id.insert(v.id, ix);
            let si = self.node_by_id[&v.subject];
            self.by_subject[si].push(ix);
            if let FactObject::Node(o) = &v.object {
                let oi = self.node_by_id[o];
                self.by_object[oi].push(ix);
            }
            let pi = match &last_pred {
                Some((name, pi)) if *name == v.predicate => *pi,
                _ => {
                    let pi = self.predicates[&v.predicate].0;
                    last_pred = Some((v.predicate.clone(), pi));
                    pi
                }
            };
            self.bodies.push(Arc::new(v));
            self.tx_to.push(None);
            self.index_current(ix, si, pi);
        }
    }

    fn index_current(&mut self, ix: usize, si: usize, pi: usize) {
        let body = self.bodies[ix].clone();
        let bodies = &self.bodies;
        let list = self.current_sp.entry((si, pi)).or_default();
        insert_sorted_by(list, ix, |j| (bodies[j].valid.from, bodies[j].id));
        if let FactObject::Node(o) = &body.object {
            let oi = self.node_by_id[o];
            let by_id = |j: usize| (EpochMs(0), bodies[j].id);
            insert_sorted_by(&mut self.cur_out[si], ix, by_id);
            insert_sorted_by(&mut self.cur_in[oi], ix, by_id);
        }
        self.current_count += 1;
    }

    fn unindex_current(&mut self, ix: usize) {
        let body = self.bodies[ix].clone();
        let si = self.node_by_id[&body.subject];
        let pi = self.predicates[&body.predicate].0;
        let bodies = &self.bodies;
        if let Some(list) = self.current_sp.get_mut(&(si, pi)) {
            remove_sorted_by(list, ix, |j| (bodies[j].valid.from, bodies[j].id));
            if list.is_empty() {
                self.current_sp.remove(&(si, pi));
            }
        }
        if let FactObject::Node(o) = &body.object {
            let oi = self.node_by_id[o];
            let by_id = |j: usize| (EpochMs(0), bodies[j].id);
            remove_sorted_by(&mut self.cur_out[si], ix, by_id);
            remove_sorted_by(&mut self.cur_in[oi], ix, by_id);
        }
        self.current_count = self.current_count.saturating_sub(1);
    }

    /// Checks a redaction batch. Returns, aligned with `b.redacted` and `b.redacted_nodes`, the arena position to
    /// replace, or `None` for a target whose arena row already equals the batch row (a batch reconstructed after
    /// the redaction, §6.3 step 7).
    fn check_redaction(&self, b: &RevisionBatch) -> Result<RedactionPlan, String> {
        let rev = b.info.rev;
        let mut versions = Vec::with_capacity(b.redacted.len());
        let mut seen = IdSet::default();
        for v in &b.redacted {
            let Some(&ix) = self.ver_by_id.get(&v.id) else {
                return Err(format!("redaction of unknown version {}", v.id));
            };
            if !seen.insert(v.id) {
                return Err(format!("version {} redacted twice", v.id));
            }
            if *self.bodies[ix] == *v {
                versions.push(None);
                continue;
            }
            check_redacted_body(&self.bodies[ix], v, rev)
                .map_err(|what| format!("redaction of version {}: {what}", v.id))?;
            versions.push(Some(ix));
        }
        let mut nodes = Vec::with_capacity(b.redacted_nodes.len());
        let mut keys = HashSet::new();
        for n in &b.redacted_nodes {
            let Some(&ix) = self.node_by_id.get(&n.id) else {
                return Err(format!("redaction of unknown node {}", n.id));
            };
            if self.nodes[ix] == *n {
                nodes.push(None);
                continue;
            }
            check_redacted_node(&self.nodes[ix], n, rev)
                .map_err(|what| format!("redaction of node {}: {what}", n.id))?;
            let key = (n.kind.clone(), n.key.clone());
            if self.node_by_key.get(&key).is_some_and(|&j| j != ix) || !keys.insert(key) {
                return Err(format!("redacted key of node {} is not unique", n.id));
            }
            nodes.push(Some(ix));
        }
        Ok((versions, nodes))
    }

    /// Applies a checked redaction revision: swaps the redacted bodies and node keys in place (SIL-1 b).
    fn mutate_redaction(&mut self, b: RevisionBatch, plan: RedactionPlan) {
        for (v, ix) in b.redacted.into_iter().zip(plan.0) {
            if let Some(ix) = ix {
                self.bodies[ix] = Arc::new(v);
            }
        }
        for (n, ix) in b.redacted_nodes.into_iter().zip(plan.1) {
            if let Some(ix) = ix {
                let key = (n.kind.clone(), n.key.clone());
                let old = std::mem::replace(&mut self.nodes[ix], n);
                self.node_by_key.remove(&(old.kind, old.key));
                self.node_by_key.insert(key, ix);
            }
        }
        self.push_revision(b.info, Vec::new());
    }

    /// Builds an arena from a snapshot (§6.4): sorts everything itself, replays it revision by revision through
    /// [`Arena::apply`] (gapless revisions, monotone time, SIL-1 shape, SIL-3, SIL-7, SIL-4 / SIL-5 per revision),
    /// then validates the redaction marks.
    pub(crate) fn load(snap: NamespaceSnapshot) -> Result<Arena, SilsilaError> {
        let mut arena = Arena::new(snap.record.clone());
        let corrupt = |d: String| SilsilaError::Corrupt {
            namespace: snap.record.id,
            detail: d,
        };
        let head = snap.head;
        let n = usize::try_from(head.0).map_err(|_| corrupt("head out of range".into()))?;
        let mut revisions = snap.revisions;
        revisions.sort_by_key(|r| r.rev);
        if revisions.len() != n
            || revisions
                .iter()
                .enumerate()
                .any(|(i, r)| r.rev.0 != i as u64 + 1)
        {
            return Err(corrupt("revisions are not gapless 1..=head".into()));
        }
        let slot =
            |r: Rev, what: &str, id: &dyn std::fmt::Display| -> Result<usize, SilsilaError> {
                if r.0 == 0 || r > head {
                    return Err(corrupt(format!(
                        "{what} {id} names revision {} outside 1..={}",
                        r.0, head.0
                    )));
                }
                usize::try_from(r.0 - 1).map_err(|_| corrupt("revision out of range".into()))
            };
        let mut batches: Vec<RevisionBatch> = revisions
            .into_iter()
            .map(|info| RevisionBatch::empty(snap.record.id, info))
            .collect();
        for p in snap.predicates {
            let i = slot(p.defined_rev, "predicate", &p.name)?;
            batches[i].predicates.push(p);
        }
        for node in snap.nodes {
            let i = slot(node.created_rev, "node", &node.id)?;
            if let Some(k) = node.redacted_rev {
                let j = slot(k, "node", &node.id)?;
                batches[j].redacted_nodes.push(node.clone());
            }
            batches[i].nodes.push(node);
        }
        for (body, tx_to) in snap.versions {
            let i = slot(body.tx_from, "version", &body.id)?;
            if let Some(to) = tx_to {
                let j = slot(to, "version", &body.id)?;
                batches[j].closes.push(body.id);
            }
            if let Some(m) = &body.redaction {
                let j = slot(m.rev, "version", &body.id)?;
                if m.rev == body.tx_from {
                    return Err(corrupt(format!(
                        "version {} has a mark of its own revision",
                        body.id
                    )));
                }
                if m.object && matches!(body.object, FactObject::Node(_)) {
                    return Err(corrupt(format!(
                        "version {} has a node object marked redacted",
                        body.id
                    )));
                }
                if m.rev > body.tx_from {
                    batches[j].redacted.push(body.clone());
                }
            }
            batches[i].inserts.push(body);
        }
        for b in &mut batches {
            b.predicates.sort_by(|x, y| x.name.cmp(&y.name));
            b.nodes.sort_by_key(|x| x.id);
            b.closes.sort();
            b.inserts.sort_by_key(|x| x.id);
            b.redacted.sort_by_key(|x| x.id);
            b.redacted_nodes.sort_by_key(|x| x.id);
        }
        for b in batches {
            arena.apply(b)?;
        }
        // Every mark names a Redaction revision (marks are checked against kinds only now that all are known).
        let is_redaction = |r: Rev| {
            usize::try_from(r.0.saturating_sub(1))
                .ok()
                .and_then(|i| arena.revisions.get(i))
                .is_some_and(|info| matches!(info.kind, RevisionKind::Redaction { .. }))
        };
        for v in &arena.bodies {
            if let Some(m) = &v.redaction
                && !is_redaction(m.rev)
            {
                return Err(arena.corrupt(format!("version {} marked by a write revision", v.id)));
            }
        }
        for node in &arena.nodes {
            if let Some(k) = node.redacted_rev
                && (k <= node.created_rev || !is_redaction(k))
            {
                return Err(arena.corrupt(format!(
                    "node {} has an invalid redaction revision",
                    node.id
                )));
            }
        }
        Ok(arena)
    }

    /// SIL-3, SIL-4 and SIL-5 at every revision (the slow-tier `verify` routine of §6.4).
    pub(crate) fn verify_history(&self) -> Result<(), SilsilaError> {
        for (ix, v) in self.bodies.iter().enumerate() {
            let tx_ok = self.tx_to[ix].is_none_or(|to| to > v.tx_from && to <= self.head());
            if !v.valid.is_valid() || !tx_ok {
                return Err(self.corrupt(format!("SIL-3 violated by version {}", v.id)));
            }
        }
        for list in &self.by_subject {
            let mut groups: BTreeMap<&PredicateName, Vec<usize>> = BTreeMap::new();
            for &ix in list {
                groups
                    .entry(&self.bodies[ix].predicate)
                    .or_default()
                    .push(ix);
            }
            for (p, members) in groups {
                let card = self.def(p).map_or(Cardinality::Multi, |d| d.cardinality);
                let breakpoints: BTreeSet<Rev> = members
                    .iter()
                    .flat_map(|&ix| [Some(self.bodies[ix].tx_from), self.tx_to[ix]])
                    .flatten()
                    .collect();
                for r in breakpoints {
                    let visible: Vec<&FactVersionBody> = members
                        .iter()
                        .filter(|&&ix| {
                            crate::view::tx_visible(self.bodies[ix].tx_from, self.tx_to[ix], r)
                        })
                        .map(|&ix| self.bodies[ix].as_ref())
                        .collect();
                    check_separation(card, &visible).map_err(|inv| {
                        self.corrupt(format!(
                            "{inv} violated for predicate {p} at revision {}",
                            r.0
                        ))
                    })?;
                }
            }
        }
        Ok(())
    }
}
