//! Personalized PageRank (spec 03 §7): weighted forward push (the live algorithm) and power iteration (the
//! reference). Single-threaded f64 with a fixed seed order, a FIFO queue, canonical neighbour order and sums in
//! `NodeId` order, so results are bit-identical for the same store contents (SIL-8).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::arena::Arena;
use crate::config::PprDefaults;
use crate::error::SilsilaError;
use crate::hash::{IdMap, IdSet};
use crate::limits::{MAX_PPR_RESULTS, MAX_PPR_SEEDS};
use crate::model::{EpochMs, FactObject, NodeId, PredicateName, Rev};
use crate::view::{Direction, TemporalView, TxView, ValidView, tx_visible, valid_visible};

/// Recency weighting: `rec(e) = max(min_factor, 0.5^(age / half_life_ms))`, `age = max(0, now − evidence_at)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Recency {
    /// "Now", supplied by the caller.
    pub now_ms: EpochMs,
    /// Half-life, > 0.
    pub half_life_ms: u64,
    /// Floor in `[0, 1]`, default 0.1.
    pub min_factor: f64,
}

impl Recency {
    /// Recency with the default floor 0.1.
    #[must_use]
    pub fn new(now_ms: EpochMs, half_life_ms: u64) -> Self {
        Self {
            now_ms,
            half_life_ms,
            min_factor: 0.1,
        }
    }
}

/// A PPR request.
#[derive(Debug, Clone, PartialEq)]
pub struct PprRequest {
    /// Finite, >= 0; merged by id; normalised to sum 1. At most 1,024.
    pub seeds: Vec<(NodeId, f64)>,
    /// The view: visible nodes and visible node-object facts are the graph.
    pub view: TemporalView,
    /// Restart probability in `(0, 1)`; damping = 1 − alpha.
    pub alpha: f64,
    /// Push threshold in `(0, 1)`.
    pub epsilon: f64,
    /// Max adjacency entries examined.
    pub work_cap: u64,
    /// Out, In or Both.
    pub direction: Direction,
    /// Per-predicate weight (default 1.0; 0.0 excludes the predicate); finite, >= 0.
    pub predicate_weights: BTreeMap<PredicateName, f64>,
    /// Multiply weights by fact confidence.
    pub use_confidence: bool,
    /// Recency weighting, off when `None`.
    pub recency: Option<Recency>,
    /// At most 10,000.
    pub max_results: usize,
}

impl PprRequest {
    /// A request with the defaults of D-03-6.
    #[must_use]
    pub fn new(seeds: Vec<(NodeId, f64)>, view: TemporalView) -> Self {
        Self::with_defaults(&PprDefaults::default(), seeds, view)
    }

    /// A request with the given defaults.
    #[must_use]
    pub fn with_defaults(d: &PprDefaults, seeds: Vec<(NodeId, f64)>, view: TemporalView) -> Self {
        Self {
            seeds,
            view,
            alpha: d.alpha,
            epsilon: d.epsilon,
            work_cap: d.work_cap,
            direction: d.direction,
            predicate_weights: BTreeMap::new(),
            use_confidence: true,
            recency: None,
            max_results: d.max_results,
        }
    }
}

/// The result of forward push.
#[derive(Debug, Clone, PartialEq)]
pub struct PprResult {
    /// Sorted by score desc, then `NodeId` asc; at most `max_results`; only scores > 0.
    pub scores: Vec<(NodeId, f64)>,
    /// Sum of the remaining residual = the exact L1 error bound (§7.4).
    pub residual_total: f64,
    /// Sum of all settled scores (not only the returned top).
    pub mass_settled: f64,
    /// Pushes done.
    pub pushes: u64,
    /// Adjacency entries examined (<= `work_cap`).
    pub work: u64,
    /// Stopped by `work_cap` before the threshold condition held.
    pub truncated: bool,
    /// Seeds not in this namespace or not visible at the view's revision, sorted.
    pub unknown_seeds: Vec<NodeId>,
    /// The resolved revision.
    pub rev: Rev,
}

/// The result of power iteration.
#[derive(Debug, Clone, PartialEq)]
pub struct PprReference {
    /// Sorted by score desc, then `NodeId` asc; only scores > 0.
    pub scores: Vec<(NodeId, f64)>,
    /// Iterations run.
    pub iterations: u32,
    /// `‖x_{k+1} − x_k‖₁ < tol` was reached.
    pub converged: bool,
    /// The resolved revision.
    pub rev: Rev,
}

fn bad(field: &'static str) -> SilsilaError {
    SilsilaError::InvalidPprParams { field }
}

fn validate(req: &PprRequest) -> Result<(), SilsilaError> {
    let open_unit = |x: f64| x.is_finite() && x > 0.0 && x < 1.0;
    if !open_unit(req.alpha) {
        return Err(bad("alpha"));
    }
    if !open_unit(req.epsilon) {
        return Err(bad("epsilon"));
    }
    if req.max_results > MAX_PPR_RESULTS {
        return Err(bad("max_results"));
    }
    if req.seeds.len() > MAX_PPR_SEEDS || req.seeds.iter().any(|(_, w)| !w.is_finite() || *w < 0.0)
    {
        return Err(bad("seeds"));
    }
    if req
        .predicate_weights
        .values()
        .any(|w| !w.is_finite() || *w < 0.0)
    {
        return Err(bad("predicate_weights"));
    }
    if let Some(rc) = &req.recency
        && (rc.half_life_ms == 0 || !(0.0..=1.0).contains(&rc.min_factor))
    {
        return Err(bad("recency"));
    }
    Ok(())
}

fn sort_scores(scores: &mut [(NodeId, f64)]) {
    scores.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
}

/// The weighted graph view of one request, with a per-call neighbour cache.
struct PprGraph<'a> {
    a: &'a Arena,
    req: &'a PprRequest,
    r: Rev,
    /// `TxView::Current`: neighbour lists come from the current indexes.
    current: bool,
    /// Other views: the number of version positions with `tx_from <= r`. Positions follow `(tx_from, id)`, so
    /// these are exactly the versions that exist at `r` (D-03-26).
    end: usize,
    valid: ValidView,
    cache: IdMap<usize, (Vec<(usize, f64)>, f64)>,
}

impl<'a> PprGraph<'a> {
    fn new(a: &'a Arena, req: &'a PprRequest) -> Result<Self, SilsilaError> {
        let r = a.resolve(req.view.tx)?;
        Ok(Self {
            a,
            req,
            r,
            current: matches!(req.view.tx, TxView::Current),
            end: a.bodies.partition_point(|b| b.tx_from <= r),
            valid: req.view.valid,
            cache: IdMap::default(),
        })
    }

    /// The part of a position-ordered index that existed at `r`: a version inserted after `r` is neither scanned
    /// nor counted in `deg_hint`, so an as-of push does not change when later revisions arrive (SIL-6, D-03-26).
    fn as_of(&self, index: &'a [usize]) -> &'a [usize] {
        &index[..index.partition_point(|&ix| ix < self.end)]
    }

    fn out_index(&self, u: usize) -> &'a [usize] {
        if self.current {
            &self.a.cur_out[u]
        } else {
            self.as_of(&self.a.by_subject[u])
        }
    }

    fn in_index(&self, u: usize) -> &'a [usize] {
        if self.current {
            &self.a.cur_in[u]
        } else {
            self.as_of(&self.a.by_object[u])
        }
    }

    /// Index entries scanned to build `u`'s neighbour list (§7.3 `deg_hint`).
    fn deg_hint(&self, u: usize) -> u64 {
        let out = self.out_index(u).len() as u64;
        let inn = self.in_index(u).len() as u64;
        match self.req.direction {
            Direction::Out => out,
            Direction::In => inn,
            Direction::Both => out + inn,
        }
    }

    fn thresh(&self, u: usize) -> f64 {
        self.req.epsilon * (self.deg_hint(u).max(1) as f64)
    }

    fn weight(&self, ix: usize) -> f64 {
        let b = &self.a.bodies[ix];
        let pw = self
            .req
            .predicate_weights
            .get(&b.predicate)
            .copied()
            .unwrap_or(1.0);
        let c = if self.req.use_confidence {
            f64::from(b.confidence.get())
        } else {
            1.0
        };
        let rec = self.req.recency.as_ref().map_or(1.0, |rc| {
            let age = rc.now_ms.0.saturating_sub(b.evidence_at_ms.0).max(0) as f64;
            0.5f64.powf(age / rc.half_life_ms as f64).max(rc.min_factor)
        });
        pw * c * rec
    }

    fn visible(&self, ix: usize) -> bool {
        tx_visible(self.a.bodies[ix].tx_from, self.a.tx_to[ix], self.r)
            && valid_visible(&self.a.bodies[ix].valid, &self.valid)
    }

    /// Fills the cache with `u`'s kept edges `(v, w)` in canonical order (Out list by version id, then In list
    /// by version id) and their weight sum `W(u)`; read them as `self.cache[&u]`.
    fn cache_neighbours(&mut self, u: usize) {
        if !self.cache.contains_key(&u) {
            let a = self.a;
            let mut list = Vec::new();
            let collect = |index: &[usize], out: bool, list: &mut Vec<(usize, f64)>| {
                let mut ixs: Vec<usize> = index
                    .iter()
                    .copied()
                    .filter(|&ix| {
                        matches!(a.bodies[ix].object, FactObject::Node(_)) && self.visible(ix)
                    })
                    .collect();
                ixs.sort_by_key(|&ix| a.bodies[ix].id);
                for ix in ixs {
                    let w = self.weight(ix);
                    if w > 0.0 {
                        let b = &a.bodies[ix];
                        let other = if out {
                            b.object.as_node().and_then(|o| a.node_ix(o))
                        } else {
                            a.node_ix(b.subject)
                        };
                        if let Some(v) = other {
                            list.push((v, w));
                        }
                    }
                }
            };
            if matches!(self.req.direction, Direction::Out | Direction::Both) {
                collect(self.out_index(u), true, &mut list);
            }
            if matches!(self.req.direction, Direction::In | Direction::Both) {
                collect(self.in_index(u), false, &mut list);
            }
            let total = list.iter().map(|(_, w)| w).sum();
            self.cache.insert(u, (list, total));
        }
    }

    /// Seeds merged by id, visible at `r`, normalised: `(NodeIx, s)` in `NodeId` order, plus the unknown ones.
    fn seeds(&self) -> (Vec<(usize, f64)>, Vec<NodeId>) {
        let mut merged: BTreeMap<NodeId, f64> = BTreeMap::new();
        for (id, w) in &self.req.seeds {
            *merged.entry(*id).or_insert(0.0) += w;
        }
        let mut unknown = BTreeSet::new();
        let mut known = Vec::new();
        for (id, w) in merged {
            match self
                .a
                .node_ix(id)
                .filter(|&ix| self.a.nodes[ix].created_rev <= self.r)
            {
                None => {
                    unknown.insert(id);
                }
                Some(ix) if w > 0.0 => known.push((ix, w)),
                Some(_) => {}
            }
        }
        let total: f64 = known.iter().map(|(_, w)| w).sum();
        let seeds = if total > 0.0 {
            known.into_iter().map(|(ix, w)| (ix, w / total)).collect()
        } else {
            Vec::new()
        };
        (seeds, unknown.into_iter().collect())
    }

    fn id(&self, ix: usize) -> NodeId {
        self.a.nodes[ix].id
    }

    /// Sum of a sparse vector in `NodeId` order.
    fn ordered_sum(&self, m: &IdMap<usize, f64>) -> f64 {
        let mut entries: Vec<(NodeId, f64)> = m.iter().map(|(&ix, &x)| (self.id(ix), x)).collect();
        entries.sort_by_key(|e| e.0);
        entries.iter().map(|e| e.1).sum()
    }
}

/// `(node, r(v), thresh(v))` per node with a residual entry (tests).
#[cfg(test)]
pub(crate) type Residuals = Vec<(NodeId, f64, f64)>;

/// The state after the push loop of §7.3: the graph, the seeds and the sparse `p` and `r` vectors.
struct Pushed<'a> {
    g: PprGraph<'a>,
    p: IdMap<usize, f64>,
    r: IdMap<usize, f64>,
    result: PprResult,
}

impl Arena {
    /// Runs the push loop of §7.3 (everything but assembling the scores).
    fn push<'a>(&'a self, req: &'a PprRequest) -> Result<Pushed<'a>, SilsilaError> {
        validate(req)?;
        let mut g = PprGraph::new(self, req)?;
        let (seeds, unknown_seeds) = g.seeds();
        let mut result = PprResult {
            scores: Vec::new(),
            residual_total: 0.0,
            mass_settled: 0.0,
            pushes: 0,
            work: 0,
            truncated: false,
            unknown_seeds,
            rev: g.r,
        };
        let mut p: IdMap<usize, f64> = IdMap::default();
        let mut r: IdMap<usize, f64> = IdMap::default();
        let alpha = req.alpha;
        let mut queue: VecDeque<usize> = VecDeque::new();
        let mut in_queue: IdSet<usize> = IdSet::default();
        // Seeds are merged by id, so each is queued once.
        for &(u, s) in &seeds {
            r.insert(u, s);
            in_queue.insert(u);
            queue.push_back(u);
        }
        while let Some(u) = queue.pop_front() {
            in_queue.remove(&u);
            let ru = r.get(&u).copied().unwrap_or(0.0);
            if ru < g.thresh(u) {
                continue;
            }
            let deg = g.deg_hint(u);
            if result.work.saturating_add(deg) > req.work_cap {
                result.truncated = true;
                break;
            }
            result.work += deg;
            result.pushes += 1;
            r.insert(u, 0.0);
            *p.entry(u).or_insert(0.0) += alpha * ru;
            g.cache_neighbours(u);
            let (nbrs, total) = &g.cache[&u];
            let total = *total;
            let mut add = |g: &PprGraph<'_>, v: usize, x: f64| {
                let rv = r.entry(v).or_insert(0.0);
                *rv += x;
                if *rv >= g.thresh(v) && in_queue.insert(v) {
                    queue.push_back(v);
                }
            };
            if total == 0.0 {
                // Dangling: the outgoing mass returns to the seeds.
                for &(s, s_s) in &seeds {
                    add(&g, s, (1.0 - alpha) * ru * s_s);
                }
            } else {
                for &(v, w) in nbrs {
                    add(&g, v, (1.0 - alpha) * ru * w / total);
                }
            }
        }
        Ok(Pushed { g, p, r, result })
    }

    /// Forward push (§7.3).
    pub(crate) fn ppr(&self, req: &PprRequest) -> Result<PprResult, SilsilaError> {
        let Pushed {
            g,
            p,
            r,
            mut result,
        } = self.push(req)?;
        result.residual_total = g.ordered_sum(&r);
        result.mass_settled = g.ordered_sum(&p);
        let mut scores: Vec<(NodeId, f64)> = p
            .iter()
            .filter(|(_, x)| **x > 0.0)
            .map(|(&ix, &x)| (g.id(ix), x))
            .collect();
        sort_scores(&mut scores);
        scores.truncate(req.max_results);
        result.scores = scores;
        Ok(result)
    }

    /// Test view of the push: every node with a residual entry as `(node, r(v), thresh(v))`, sorted by node, plus
    /// whether the run was truncated.
    #[cfg(test)]
    pub(crate) fn ppr_residuals(
        &self,
        req: &PprRequest,
    ) -> Result<(Residuals, bool), SilsilaError> {
        let Pushed { g, r, result, .. } = self.push(req)?;
        let mut out: Vec<(NodeId, f64, f64)> =
            r.iter().map(|(&v, &x)| (g.id(v), x, g.thresh(v))).collect();
        out.sort_by_key(|e| e.0);
        Ok((out, result.truncated))
    }

    /// Power iteration over the nodes reachable from the seeds (§7.5), the oracle for tests and offline use.
    pub(crate) fn ppr_reference(
        &self,
        req: &PprRequest,
        tol: f64,
        max_iter: u32,
    ) -> Result<PprReference, SilsilaError> {
        validate(req)?;
        if !(tol.is_finite() && tol > 0.0) {
            return Err(bad("tol"));
        }
        if max_iter == 0 {
            return Err(bad("max_iter"));
        }
        let mut g = PprGraph::new(self, req)?;
        let (seeds, _) = g.seeds();
        let mut out = PprReference {
            scores: Vec::new(),
            iterations: 0,
            converged: false,
            rev: g.r,
        };
        if seeds.is_empty() {
            out.converged = true;
            return Ok(out);
        }
        // Reachable nodes in BFS order from the seeds (canonical order), dense positions.
        let mut pos: IdMap<usize, usize> = IdMap::default();
        let mut order: Vec<usize> = Vec::new();
        let mut frontier: VecDeque<usize> = VecDeque::new();
        // Seeds are merged by id: each gets its own position.
        for &(u, _) in &seeds {
            pos.insert(u, order.len());
            order.push(u);
            frontier.push_back(u);
        }
        while let Some(u) = frontier.pop_front() {
            g.cache_neighbours(u);
            for &(v, _) in &g.cache[&u].0 {
                if let std::collections::hash_map::Entry::Vacant(e) = pos.entry(v) {
                    e.insert(order.len());
                    order.push(v);
                    frontier.push_back(v);
                }
            }
        }
        let n = order.len();
        let mut s = vec![0.0; n];
        for &(u, w) in &seeds {
            s[pos[&u]] = w;
        }
        let adj: Vec<(Vec<(usize, f64)>, f64)> = order
            .iter()
            .map(|&u| {
                let (list, total) = &g.cache[&u];
                (list.iter().map(|&(v, w)| (pos[&v], w)).collect(), *total)
            })
            .collect();
        let alpha = req.alpha;
        let mut x = s.clone();
        for k in 1..=max_iter {
            let mut next: Vec<f64> = s.iter().map(|si| alpha * si).collect();
            let mut dangling = 0.0;
            for (u, (list, total)) in adj.iter().enumerate() {
                if *total == 0.0 {
                    dangling += x[u];
                } else {
                    for &(v, w) in list {
                        next[v] += (1.0 - alpha) * x[u] * w / total;
                    }
                }
            }
            for (i, si) in s.iter().enumerate() {
                next[i] += (1.0 - alpha) * dangling * si;
            }
            let diff: f64 = next.iter().zip(&x).map(|(a, b)| (a - b).abs()).sum();
            x = next;
            out.iterations = k;
            if diff < tol {
                out.converged = true;
                break;
            }
        }
        let mut scores: Vec<(NodeId, f64)> = order
            .iter()
            .zip(&x)
            .filter(|(_, v)| **v > 0.0)
            .map(|(&u, &v)| (g.id(u), v))
            .collect();
        sort_scores(&mut scores);
        out.scores = scores;
        Ok(out)
    }
}
