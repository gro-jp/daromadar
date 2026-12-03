//! Read API types and their implementation on the arena (spec 03 §5.3).

use crate::arena::{Arena, fact_order};
use crate::error::SilsilaError;
use crate::hash::IdSet;
use crate::model::{
    FactObject, FactVersion, FactVersionId, Interval, NodeId, NodeKey, NodeKind, NodeRecord,
    PredicateDef, PredicateName, Rev, RevisionInfo,
};
use crate::view::{Direction, TemporalView, TxView, ValidView, tx_visible, valid_visible};

/// A fact query. Needs `subject` or an `object` of kind `Node` (else `QueryTooBroad`).
#[derive(Debug, Clone, PartialEq)]
pub struct FactQuery {
    /// Subject filter.
    pub subject: Option<NodeId>,
    /// Predicate filter.
    pub predicate: Option<PredicateName>,
    /// Object filter (`same_object`: a redacted object matches nothing).
    pub object: Option<FactObject>,
    /// The view.
    pub view: TemporalView,
    /// 1..=10,000 (larger values are clamped to the configured maximum).
    pub limit: usize,
}

/// A page of facts.
#[derive(Debug, Clone, PartialEq)]
pub struct FactPage {
    /// Facts, `tx_to` projected to `None`, ordered by (predicate, valid.from, object, id).
    pub facts: Vec<FactVersion>,
    /// More facts matched than `limit`.
    pub truncated: bool,
    /// The resolved revision; pass `TxView::AsOfRev(rev)` for consistent follow-up reads.
    pub rev: Rev,
}

/// A neighbour query.
#[derive(Debug, Clone, PartialEq)]
pub struct NeighbourQuery {
    /// The node.
    pub node: NodeId,
    /// Out (node is subject), In (node is object) or Both.
    pub direction: Direction,
    /// Predicate filter.
    pub predicates: Option<Vec<PredicateName>>,
    /// The view.
    pub view: TemporalView,
    /// Max edges.
    pub limit: usize,
}

/// One edge seen from a node.
#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    /// The fact (`tx_to` projected to `None`).
    pub fact: FactVersion,
    /// The node at the other end.
    pub other: NodeId,
    /// `Out` or `In`.
    pub direction: Direction,
}

/// A page of edges.
#[derive(Debug, Clone, PartialEq)]
pub struct EdgePage {
    /// Edges ordered by (Out before In, predicate, other, id).
    pub edges: Vec<Edge>,
    /// More edges matched than `limit`.
    pub truncated: bool,
    /// The resolved revision.
    pub rev: Rev,
}

/// How to find a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeLookup {
    /// By id.
    Id(NodeId),
    /// By kind and its current key (a redacted node's old key no longer resolves).
    Key {
        /// Kind.
        kind: NodeKind,
        /// Key.
        key: NodeKey,
    },
}

/// Position after which `scan_versions` continues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct VersionCursor {
    /// `tx_from` of the last version seen.
    pub tx_from: Rev,
    /// Its id.
    pub id: FactVersionId,
}

/// Position after which `scan_nodes` continues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct NodeCursor {
    /// `created_rev` of the last node seen.
    pub created_rev: Rev,
    /// Its id.
    pub id: NodeId,
}

/// Everything one revision changed, as appended (content redacted later reads redacted).
#[derive(Debug, Clone, PartialEq)]
pub struct RevisionChanges {
    /// The revision.
    pub info: RevisionInfo,
    /// Nodes it created, sorted by id.
    pub nodes: Vec<NodeRecord>,
    /// Predicates it defined, sorted by name.
    pub predicates: Vec<PredicateDef>,
    /// Versions it closed, sorted.
    pub closed: Vec<FactVersionId>,
    /// Versions it inserted (stored `tx_to`), sorted by id.
    pub inserted: Vec<FactVersion>,
    /// Redaction revisions only: the bodies it redacted in place (stored `tx_to`), sorted by id.
    pub redacted: Vec<FactVersion>,
    /// Redaction revisions only: the nodes whose key it replaced, sorted by id.
    pub redacted_nodes: Vec<NodeRecord>,
}

/// Counts of one namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpaceStats {
    /// Head revision.
    pub head: Rev,
    /// Nodes.
    pub nodes: u64,
    /// Predicates.
    pub predicates: u64,
    /// Fact versions (any tx state).
    pub versions: u64,
    /// Current fact versions.
    pub current_versions: u64,
}

impl Arena {
    fn vis(&self, ix: usize, r: Rev, valid: &ValidView) -> bool {
        tx_visible(self.bodies[ix].tx_from, self.tx_to[ix], r)
            && valid_visible(&self.bodies[ix].valid, valid)
    }

    fn sort_facts(&self, ixs: &mut [usize]) {
        if ixs.len() > 1 {
            ixs.sort_by(|&a, &b| fact_order(&self.bodies[a], &self.bodies[b]));
        }
    }

    /// Out-list of a node at `r`: the current index at the head, the full subject index otherwise.
    pub(crate) fn out_list(&self, ni: usize, r: Rev) -> &[usize] {
        if r == self.head() {
            &self.cur_out[ni]
        } else {
            &self.by_subject[ni]
        }
    }

    /// In-list of a node at `r`.
    pub(crate) fn in_list(&self, ni: usize, r: Rev) -> &[usize] {
        if r == self.head() {
            &self.cur_in[ni]
        } else {
            &self.by_object[ni]
        }
    }

    pub(crate) fn facts(&self, q: &FactQuery, max_limit: usize) -> Result<FactPage, SilsilaError> {
        let r = self.resolve(q.view.tx)?;
        let object_node = q.object.as_ref().and_then(FactObject::as_node);
        let candidates: &[usize] = match (q.subject, object_node) {
            (Some(s), _) => match self.node_ix(s) {
                None => &[],
                Some(si) => match &q.predicate {
                    Some(p) if r == self.head() => self
                        .pred_ix(p)
                        .and_then(|pi| self.current_sp.get(&(si, pi)))
                        .map_or(&[], Vec::as_slice),
                    _ => &self.by_subject[si],
                },
            },
            (None, Some(o)) => self
                .node_ix(o)
                .map_or(&[], |oi| self.by_object[oi].as_slice()),
            (None, None) => return Err(SilsilaError::QueryTooBroad),
        };
        let mut ixs: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|&ix| {
                // The cheap integer checks of the view first: a historical read scans every version of the
                // subject, and most fail on tx or valid time before a name or object comparison is needed.
                let v = &self.bodies[ix];
                self.vis(ix, r, &q.view.valid)
                    && q.subject.is_none_or(|s| v.subject == s)
                    && q.predicate.as_ref().is_none_or(|p| v.predicate == *p)
                    && q.object.as_ref().is_none_or(|o| v.same_object(o))
            })
            .collect();
        self.sort_facts(&mut ixs);
        let limit = q.limit.min(max_limit);
        let truncated = ixs.len() > limit;
        ixs.truncate(limit);
        Ok(FactPage {
            facts: ixs.into_iter().map(|ix| self.projected(ix)).collect(),
            truncated,
            rev: r,
        })
    }

    pub(crate) fn history(
        &self,
        subject: NodeId,
        predicate: Option<&PredicateName>,
    ) -> Vec<FactVersion> {
        let Some(si) = self.node_ix(subject) else {
            return Vec::new();
        };
        self.by_subject[si]
            .iter()
            .filter(|&&ix| predicate.is_none_or(|p| self.bodies[ix].predicate == *p))
            .map(|&ix| self.stored(ix))
            .collect()
    }

    pub(crate) fn timeline(
        &self,
        subject: NodeId,
        tx: TxView,
        window: Option<Interval>,
    ) -> Result<Vec<FactVersion>, SilsilaError> {
        let r = self.resolve(tx)?;
        let Some(si) = self.node_ix(subject) else {
            return Ok(Vec::new());
        };
        let valid = window.map_or(ValidView::All, ValidView::Overlapping);
        let mut ixs: Vec<usize> = self.by_subject[si]
            .iter()
            .copied()
            .filter(|&ix| self.vis(ix, r, &valid))
            .collect();
        self.sort_facts(&mut ixs);
        Ok(ixs.into_iter().map(|ix| self.projected(ix)).collect())
    }

    pub(crate) fn neighbours(
        &self,
        q: &NeighbourQuery,
        max_limit: usize,
    ) -> Result<EdgePage, SilsilaError> {
        let r = self.resolve(q.view.tx)?;
        let Some(ni) = self.node_ix(q.node) else {
            return Ok(EdgePage {
                edges: Vec::new(),
                truncated: false,
                rev: r,
            });
        };
        let pred_ok = |p: &PredicateName| q.predicates.as_ref().is_none_or(|ps| ps.contains(p));
        let mut edges: Vec<(Direction, usize, NodeId)> = Vec::new();
        if matches!(q.direction, Direction::Out | Direction::Both) {
            for &ix in self.out_list(ni, r) {
                if let FactObject::Node(o) = self.bodies[ix].object
                    && pred_ok(&self.bodies[ix].predicate)
                    && self.vis(ix, r, &q.view.valid)
                {
                    edges.push((Direction::Out, ix, o));
                }
            }
        }
        if matches!(q.direction, Direction::In | Direction::Both) {
            for &ix in self.in_list(ni, r) {
                if pred_ok(&self.bodies[ix].predicate) && self.vis(ix, r, &q.view.valid) {
                    edges.push((Direction::In, ix, self.bodies[ix].subject));
                }
            }
        }
        edges.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| self.bodies[a.1].predicate.cmp(&self.bodies[b.1].predicate))
                .then(a.2.cmp(&b.2))
                .then(self.bodies[a.1].id.cmp(&self.bodies[b.1].id))
        });
        let limit = q.limit.min(max_limit);
        let truncated = edges.len() > limit;
        edges.truncate(limit);
        Ok(EdgePage {
            edges: edges
                .into_iter()
                .map(|(direction, ix, other)| Edge {
                    fact: self.projected(ix),
                    other,
                    direction,
                })
                .collect(),
            truncated,
            rev: r,
        })
    }

    pub(crate) fn induced_facts(
        &self,
        nodes: &[NodeId],
        view: TemporalView,
        limit: usize,
        max_limit: usize,
    ) -> Result<FactPage, SilsilaError> {
        let r = self.resolve(view.tx)?;
        let set: IdSet<NodeId> = nodes.iter().copied().collect();
        let mut subjects: Vec<usize> = set.iter().filter_map(|n| self.node_ix(*n)).collect();
        subjects.sort_unstable();
        let mut ixs = Vec::new();
        for si in subjects {
            for &ix in self.out_list(si, r) {
                let inside = self.bodies[ix]
                    .object
                    .as_node()
                    .is_some_and(|o| set.contains(&o));
                if inside && self.vis(ix, r, &view.valid) {
                    ixs.push(ix);
                }
            }
        }
        self.sort_facts(&mut ixs);
        let limit = limit.min(max_limit);
        let truncated = ixs.len() > limit;
        ixs.truncate(limit);
        Ok(FactPage {
            facts: ixs.into_iter().map(|ix| self.projected(ix)).collect(),
            truncated,
            rev: r,
        })
    }

    pub(crate) fn revision_changes(&self, rev: Rev) -> Result<RevisionChanges, SilsilaError> {
        if rev.0 == 0 || rev > self.head() {
            return Err(SilsilaError::RevisionInFuture(rev));
        }
        let i = usize::try_from(rev.0 - 1).map_err(|_| SilsilaError::RevisionInFuture(rev))?;
        let nodes_from = self.nodes.partition_point(|n| n.created_rev < rev);
        let nodes_to = self.nodes.partition_point(|n| n.created_rev <= rev);
        let from = self.bodies.partition_point(|b| b.tx_from < rev);
        let to = self.bodies.partition_point(|b| b.tx_from <= rev);
        let mut closed: Vec<FactVersionId> = self.closed_at[i]
            .iter()
            .map(|&ix| self.bodies[ix].id)
            .collect();
        closed.sort();
        Ok(RevisionChanges {
            info: self.revisions[i].clone(),
            nodes: self.nodes[nodes_from..nodes_to].to_vec(),
            predicates: self
                .predicates
                .values()
                .filter(|(_, d)| d.defined_rev == rev)
                .map(|(_, d)| d.clone())
                .collect(),
            closed,
            inserted: (from..to).map(|ix| self.stored(ix)).collect(),
            redacted: (0..self.bodies.len())
                .filter(|&ix| {
                    let b = &self.bodies[ix];
                    b.redaction.as_ref().is_some_and(|m| m.rev == rev) && b.tx_from < rev
                })
                .map(|ix| self.stored(ix))
                .collect(),
            redacted_nodes: self
                .nodes
                .iter()
                .filter(|n| n.redacted_rev == Some(rev))
                .cloned()
                .collect(),
        })
    }

    pub(crate) fn scan_versions(
        &self,
        after: Option<VersionCursor>,
        limit: usize,
    ) -> Vec<FactVersion> {
        let start = after.map_or(0, |c| {
            self.bodies
                .partition_point(|b| (b.tx_from, b.id) <= (c.tx_from, c.id))
        });
        (start..self.bodies.len())
            .take(limit)
            .map(|ix| self.stored(ix))
            .collect()
    }

    pub(crate) fn scan_nodes(&self, after: Option<NodeCursor>, limit: usize) -> Vec<NodeRecord> {
        let start = after.map_or(0, |c| {
            self.nodes
                .partition_point(|n| (n.created_rev, n.id) <= (c.created_rev, c.id))
        });
        self.nodes[start..].iter().take(limit).cloned().collect()
    }

    pub(crate) fn node(
        &self,
        lookup: &NodeLookup,
        tx: TxView,
    ) -> Result<Option<NodeRecord>, SilsilaError> {
        let r = self.resolve(tx)?;
        let ix = match lookup {
            NodeLookup::Id(id) => self.node_ix(*id),
            NodeLookup::Key { kind, key } => {
                self.node_by_key.get(&(kind.clone(), key.clone())).copied()
            }
        };
        Ok(ix
            .map(|ix| &self.nodes[ix])
            .filter(|n| n.created_rev <= r)
            .cloned())
    }

    pub(crate) fn stats(&self) -> SpaceStats {
        SpaceStats {
            head: self.head(),
            nodes: self.nodes.len() as u64,
            predicates: self.predicates.len() as u64,
            versions: self.bodies.len() as u64,
            current_versions: self.current_count,
        }
    }
}
