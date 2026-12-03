//! One collection's in-memory index (spec 02 §11 `CollectionIndex`): slots, live set, vectors, graph, key
//! indexes; apply semantics (§14.2); reads; the filter planner (§13).

use std::collections::{BTreeMap, BinaryHeap};
use std::sync::{Mutex, PoisonError};

use nuqta_core::filter::{Evaluator, KeyIndexes, SlotSource};
use nuqta_core::rng::level_for;
use nuqta_core::score::{cmp_results, score_of};
use nuqta_core::{
    CollectionSpec, Filter, IndexKind, Lsn, NuqtaError, Payload, Point, PointId, PointOp,
    PointRecord, Quantization, Query, ReadOptions, ScoredPoint, ScrollPage, Vector,
};
use roaring::RoaringBitmap;

use crate::arena::{Probe, VectorArena};
use crate::config::{HnswStoreConfig, PlannerMode};
use crate::graph::{Budget, Cand, Graph, VisitedSet, acorn_search, search_layer};

/// One slot's metadata.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SlotMeta {
    pub(crate) id: PointId,
    pub(crate) lsn: Lsn,
    pub(crate) level: u8,
    /// `None` once tombstoned.
    pub(crate) payload: Option<Payload>,
}

/// Why a query was answered by exact scan (§13 step 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExactReason {
    /// The collection's index kind is `Exact`.
    IndexExact,
    /// The query set `exact`.
    QueryExact,
    /// Planner mode `ForceExact`.
    ForceExact,
    /// `|allowed| ≤ max(k_eff, exact_max_allowed)`.
    SmallAllowed,
    /// `|allowed| / n_slots < exact_max_ratio`.
    LowRatio,
}

/// The layer-0 search mode (§13 step 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerMode {
    /// `search_layer` with the allowed set as the eligibility test.
    Navigate,
    /// ACORN-1 two-hop expansion.
    Acorn,
}

/// The route a query took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanPath {
    /// Nothing allowed: empty result.
    Empty,
    /// Exact scan.
    Exact(ExactReason),
    /// Graph search.
    Graph(LayerMode),
}

/// Why a graph search fell back to an exact scan (§13 steps 4–5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// The visited budget `|allowed| + 1` ran out.
    Budget,
    /// The graph returned fewer than `min(k, |allowed|)` results.
    FewerThanK,
}

/// Diagnostics of one query: the planner's route and work (tests and benchmarks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanTrace {
    /// `|allowed|`.
    pub allowed: u64,
    /// Graph nodes including tombstones.
    pub n_slots: u64,
    /// The route.
    pub path: PlanPath,
    /// A fallback to exact scan, if one ran.
    pub fallback: Option<Fallback>,
    /// Distance evaluations on layer 0 of the graph.
    pub graph_evals: u64,
}

#[derive(Debug)]
pub(crate) struct CollectionIndex {
    pub(crate) spec: CollectionSpec,
    pub(crate) incarnation: u64,
    pub(crate) applied_lsn: Lsn,
    pub(crate) slots: Vec<SlotMeta>,
    pub(crate) by_id: BTreeMap<PointId, u32>,
    pub(crate) live: RoaringBitmap,
    pub(crate) tombstones: u64,
    pub(crate) vectors: VectorArena,
    pub(crate) graph: Option<Graph>,
    pub(crate) key_indexes: KeyIndexes,
    pub(crate) ops_since_snapshot: u64,
    pub(crate) visited_pool: Mutex<Vec<VisitedSet>>,
    /// Slots allowed before `CapacityExceeded("slots")`: `u32::MAX - 1`, lowered only by tests.
    pub(crate) slot_limit: u32,
}

impl SlotSource for CollectionIndex {
    fn live(&self) -> &RoaringBitmap {
        &self.live
    }
    fn point(&self, slot: u32) -> Option<(&PointId, &Payload)> {
        let m = self.slots.get(usize::try_from(slot).ok()?)?;
        m.payload.as_ref().map(|p| (&m.id, p))
    }
    fn slot_of(&self, id: &PointId) -> Option<u32> {
        self.by_id.get(id).copied()
    }
}

/// `ceil(k * oversampling)` for Int8 with rescoring, else `k` (§9.3).
pub(crate) fn k_eff(k: u32, q: Quantization) -> usize {
    let k_us = usize::try_from(k).unwrap_or(usize::MAX);
    match q {
        Quantization::Int8 {
            rescore: true,
            oversampling,
        } => {
            let v = (f64::from(k) * f64::from(oversampling)).ceil();
            // k ≤ 1000 and oversampling ≤ 8, so v ≤ 8000 and the conversion is exact.
            let mut n = k_us;
            while f64::from(u32::try_from(n).unwrap_or(u32::MAX)) < v {
                n += 1;
            }
            n
        }
        _ => k_us,
    }
}

fn idx(s: u32) -> usize {
    usize::try_from(s).unwrap_or(usize::MAX)
}

fn len_u64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// The worst-first heap entry of an exact scan (score desc, id asc is "better").
#[derive(Debug, Clone, Copy, PartialEq)]
struct Ranked {
    score: f32,
    id: PointId,
    slot: u32,
}

impl Eq for Ranked {}

impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Greater = better, so a max-heap of `Reverse` pops the worst; we keep a max-heap of "worse is greater".
        cmp_results(self.score, &self.id, other.score, &other.id)
    }
}

impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl CollectionIndex {
    pub(crate) fn new(spec: CollectionSpec, incarnation: u64) -> Self {
        let dim = usize::try_from(spec.dimension).unwrap_or(0);
        let graph = match spec.index {
            IndexKind::Exact => None,
            IndexKind::Hnsw(p) => Some(Graph::new(p.m, p.ef_construction)),
        };
        Self {
            vectors: VectorArena::new(dim, spec.metric, spec.quantization),
            key_indexes: KeyIndexes::new(&spec.indexed_keys),
            spec,
            incarnation,
            applied_lsn: Lsn(0),
            slots: Vec::new(),
            by_id: BTreeMap::new(),
            live: RoaringBitmap::new(),
            tombstones: 0,
            graph,
            ops_since_snapshot: 0,
            visited_pool: Mutex::new(Vec::new()),
            slot_limit: u32::MAX - 1,
        }
    }

    pub(crate) fn n_slots(&self) -> u32 {
        u32::try_from(self.slots.len()).unwrap_or(u32::MAX)
    }

    pub(crate) fn live_count(&self) -> u64 {
        self.live.len()
    }

    /// How many new slots `ops` need at most (for the capacity check before an append).
    pub(crate) fn check_capacity(&self, new_slots: usize) -> Result<(), NuqtaError> {
        let total = self.slots.len().saturating_add(new_slots);
        if total > usize::try_from(self.slot_limit).unwrap_or(usize::MAX) {
            return Err(NuqtaError::CapacityExceeded("slots"));
        }
        Ok(())
    }

    fn take_visited(&self) -> VisitedSet {
        self.visited_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .unwrap_or_default()
    }

    fn give_visited(&self, v: VisitedSet) {
        self.visited_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(v);
    }

    // ---- writes (§14.2) ----

    /// Applies one op with its lsn; skips ops at or below `applied_lsn`. Returns whether a live point was deleted.
    pub(crate) fn apply(&mut self, lsn: Lsn, op: &PointOp) -> Result<bool, NuqtaError> {
        if lsn <= self.applied_lsn {
            return Ok(false);
        }
        let mut deleted = false;
        match op {
            PointOp::Upsert(p) => {
                if let Some(&slot) = self.by_id.get(&p.id) {
                    if self.vectors.same_stored(slot, &p.vector.0) {
                        self.payload_only(slot, lsn, &p.payload);
                    } else {
                        self.check_capacity(1)?;
                        self.tombstone(slot);
                        self.insert_new(lsn, p);
                    }
                } else {
                    self.check_capacity(1)?;
                    self.insert_new(lsn, p);
                }
            }
            PointOp::Delete(id) => {
                if let Some(&slot) = self.by_id.get(id) {
                    self.tombstone(slot);
                    deleted = true;
                }
            }
        }
        self.applied_lsn = lsn;
        self.ops_since_snapshot += 1;
        Ok(deleted)
    }

    fn payload_only(&mut self, slot: u32, lsn: Lsn, payload: &Payload) {
        let meta = &mut self.slots[idx(slot)];
        if let Some(old) = meta.payload.take() {
            self.key_indexes.remove(slot, &old);
        }
        self.key_indexes.insert(slot, payload);
        meta.payload = Some(payload.clone());
        meta.lsn = lsn;
    }

    /// Tombstone: `live.remove`, payload dropped, postings removed, `by_id.remove`; the vector and graph edges stay
    /// for navigation.
    pub(crate) fn tombstone(&mut self, slot: u32) {
        let meta = &mut self.slots[idx(slot)];
        if let Some(old) = meta.payload.take() {
            self.key_indexes.remove(slot, &old);
        }
        self.by_id.remove(&meta.id);
        self.live.remove(slot);
        self.tombstones += 1;
    }

    fn insert_new(&mut self, lsn: Lsn, p: &Point) {
        let slot = self.n_slots();
        let level = match self.spec.index {
            IndexKind::Hnsw(h) => level_for(h.seed, p.id, h.m, h.max_level),
            IndexKind::Exact => 0,
        };
        self.slots.push(SlotMeta {
            id: p.id,
            lsn,
            level,
            payload: Some(p.payload.clone()),
        });
        self.vectors.push(&p.vector.0);
        self.key_indexes.insert(slot, &p.payload);
        self.link(slot, level);
        self.live.insert(slot);
        self.by_id.insert(p.id, slot);
    }

    /// Graph insert of an already stored slot (`live` must not contain it yet).
    fn link(&mut self, slot: u32, level: u8) {
        if let Some(g) = &mut self.graph {
            let mut visited = self
                .visited_pool
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner)
                .pop()
                .unwrap_or_default();
            g.insert(slot, level, &self.live, &self.vectors, &mut visited);
            self.visited_pool
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner)
                .push(visited);
        }
    }

    // ---- compaction (§14.3) ----

    /// A copy with only the live points, renumbered in ascending lsn order, without graph edges (they are built by
    /// [`Self::build_graph`]).
    pub(crate) fn live_copy(&self) -> Self {
        let mut out = Self::new(self.spec.clone(), self.incarnation);
        out.slot_limit = self.slot_limit;
        let mut order: Vec<u32> = self.live.iter().collect();
        order.sort_by_key(|s| (self.slots[idx(*s)].lsn, *s));
        for old in order {
            let m = &self.slots[idx(old)];
            let slot = out.n_slots();
            out.slots.push(m.clone());
            out.vectors.push_from(&self.vectors, old);
            if let Some(p) = &m.payload {
                out.key_indexes.insert(slot, p);
            }
            out.by_id.insert(m.id, slot);
        }
        out.applied_lsn = self.applied_lsn;
        out
    }

    /// Builds the graph of a [`Self::live_copy`] by inserting its slots in order (no locks; CPU-heavy).
    pub(crate) fn build_graph(&mut self) {
        for slot in 0..self.n_slots() {
            let level = self.slots[idx(slot)].level;
            self.link(slot, level);
            self.live.insert(slot);
        }
    }

    // ---- reads ----

    pub(crate) fn record(&self, slot: u32, read: ReadOptions) -> PointRecord {
        let m = &self.slots[idx(slot)];
        PointRecord {
            id: m.id,
            payload: if read.with_payload {
                m.payload.clone()
            } else {
                None
            },
            vector: read.with_vector.then(|| Vector(self.vectors.stored(slot))),
        }
    }

    pub(crate) fn get(&self, ids: &[PointId], read: ReadOptions) -> Vec<Option<PointRecord>> {
        ids.iter()
            .map(|id| self.by_id.get(id).map(|&s| self.record(s, read)))
            .collect()
    }

    fn allowed(&self, filter: Option<&Filter>) -> RoaringBitmap {
        match filter {
            None => self.live.clone(),
            Some(f) => Evaluator::new(self, Some(&self.key_indexes)).evaluate(f),
        }
    }

    pub(crate) fn count(&self, filter: Option<&Filter>) -> u64 {
        match filter {
            None => self.live.len(),
            Some(_) => self.allowed(filter).len(),
        }
    }

    pub(crate) fn scroll(
        &self,
        filter: Option<&Filter>,
        after: Option<PointId>,
        limit: u32,
        read: ReadOptions,
    ) -> ScrollPage {
        let allowed = filter.map(|f| Evaluator::new(self, Some(&self.key_indexes)).evaluate(f));
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let range = match after {
            Some(a) => self
                .by_id
                .range((std::ops::Bound::Excluded(a), std::ops::Bound::Unbounded)),
            None => self.by_id.range(..),
        };
        let mut points: Vec<PointRecord> = range
            .filter(|(_, s)| allowed.as_ref().is_none_or(|a| a.contains(**s)))
            .take(limit + 1)
            .map(|(_, &s)| self.record(s, read))
            .collect();
        let more = points.len() > limit;
        points.truncate(limit);
        let next = if more {
            points.last().map(|p| p.id)
        } else {
            None
        };
        ScrollPage { points, next }
    }

    /// Exact scan over `allowed` with the highest-fidelity representation; the best `k` by §6.4.
    fn exact_scan(&self, probe: &Probe, allowed: &RoaringBitmap, k: usize) -> Vec<(f32, u32)> {
        let metric = self.spec.metric;
        let mut heap: BinaryHeap<Ranked> = BinaryHeap::with_capacity(k + 1);
        for s in allowed {
            let score = score_of(metric, self.vectors.fine(probe, s));
            let r = Ranked {
                score,
                id: self.slots[idx(s)].id,
                slot: s,
            };
            if heap.len() < k {
                heap.push(r);
            } else if heap.peek().is_some_and(|worst| r < *worst) {
                heap.pop();
                heap.push(r);
            }
        }
        heap.into_sorted_vec()
            .into_iter()
            .map(|r| (r.score, r.slot))
            .collect()
    }

    /// Runs a validated query (§12.7, §13). Returns the results and the planner's trace.
    pub(crate) fn query(&self, q: &Query, cfg: &HnswStoreConfig) -> (Vec<ScoredPoint>, PlanTrace) {
        let allowed = self.allowed(q.filter.as_ref());
        let n_allowed = allowed.len();
        let n_slots = len_u64(self.slots.len());
        let mut trace = PlanTrace {
            allowed: n_allowed,
            n_slots,
            path: PlanPath::Empty,
            fallback: None,
            graph_evals: 0,
        };
        if n_allowed == 0 {
            return (Vec::new(), trace);
        }
        let k = usize::try_from(q.k).unwrap_or(usize::MAX);
        let keff = k_eff(q.k, self.spec.quantization);
        let probe = self.vectors.probe(&q.vector.0);
        let planner = cfg.planner;
        let ratio = to_f64(n_allowed) / to_f64(n_slots.max(1));
        let exact_reason = match (&self.graph, planner.mode) {
            (None, _) => Some(ExactReason::IndexExact),
            _ if q.exact => Some(ExactReason::QueryExact),
            (_, PlannerMode::ForceExact) => Some(ExactReason::ForceExact),
            (_, PlannerMode::ForceGraph) => None,
            _ if n_allowed <= len_u64(keff).max(planner.exact_max_allowed) => {
                Some(ExactReason::SmallAllowed)
            }
            _ if ratio < planner.exact_max_ratio => Some(ExactReason::LowRatio),
            _ => None,
        };
        let ranked = match (exact_reason, &self.graph) {
            (None, Some(g)) => {
                let mode = if q.filter.is_some() && ratio < planner.acorn_below_ratio {
                    LayerMode::Acorn
                } else {
                    LayerMode::Navigate
                };
                trace.path = PlanPath::Graph(mode);
                let forced = planner.mode == PlannerMode::ForceGraph;
                match self.graph_search(
                    g,
                    &probe,
                    &allowed,
                    mode,
                    keff,
                    q.ef.unwrap_or(cfg.default_ef_search),
                    forced,
                    &mut trace,
                ) {
                    Some(r) if forced || r.len() >= k.min(idx_len(n_allowed)) => r,
                    Some(_) => {
                        trace.fallback = Some(Fallback::FewerThanK);
                        self.exact_scan(&probe, &allowed, k)
                    }
                    None => {
                        trace.fallback = Some(Fallback::Budget);
                        self.exact_scan(&probe, &allowed, k)
                    }
                }
            }
            (reason, _) => {
                trace.path = PlanPath::Exact(reason.unwrap_or(ExactReason::IndexExact));
                self.exact_scan(&probe, &allowed, k)
            }
        };
        let mut out: Vec<ScoredPoint> = ranked
            .into_iter()
            .map(|(score, s)| {
                let r = self.record(s, q.read);
                ScoredPoint {
                    id: r.id,
                    score,
                    payload: r.payload,
                    vector: r.vector,
                }
            })
            .collect();
        out.sort_by(|a, b| cmp_results(a.score, &a.id, b.score, &b.id));
        out.truncate(k);
        if let Some(t) = q.score_threshold {
            out.retain(|r| r.score >= t);
        }
        (out, trace)
    }

    /// Graph search; `None` when the visited budget ran out. Results are (score, slot), best first: k_eff of them
    /// plus any tied with the k_eff-th, rescored with f32 originals for Int8 with rescoring.
    #[allow(clippy::too_many_arguments)]
    fn graph_search(
        &self,
        g: &Graph,
        probe: &Probe,
        allowed: &RoaringBitmap,
        mode: LayerMode,
        keff: usize,
        ef: u32,
        forced: bool,
        trace: &mut PlanTrace,
    ) -> Option<Vec<(f32, u32)>> {
        let entry = g.entry?;
        let mut visited = self.take_visited();
        let n = self.slots.len();
        let mut dist = |s: u32| self.vectors.trav(probe, s);
        let all = |_: u32| true;
        let mut ep = Cand {
            d: dist(entry),
            s: entry,
        };
        for lc in (1..=g.top_level).rev() {
            visited.reset(n);
            if let Ok(w) = search_layer(
                g,
                &mut dist,
                &[ep],
                1,
                lc,
                &all,
                &mut Budget::unlimited(),
                &mut visited,
            ) && let Some(best) = w.first()
            {
                ep = *best;
            }
        }
        let ef_eff = usize::try_from(ef).unwrap_or(usize::MAX).max(keff);
        let mut budget = if forced {
            Budget::unlimited()
        } else {
            Budget::of(allowed.len().saturating_add(1))
        };
        visited.reset(n);
        let res = match mode {
            LayerMode::Navigate => {
                let eligible = |s: u32| allowed.contains(s);
                search_layer(
                    g,
                    &mut dist,
                    &[ep],
                    ef_eff,
                    0,
                    &eligible,
                    &mut budget,
                    &mut visited,
                )
            }
            LayerMode::Acorn => {
                acorn_search(g, &mut dist, ep, ef_eff, allowed, &mut budget, &mut visited)
            }
        };
        trace.graph_evals = budget.used;
        self.give_visited(visited);
        let mut w = res.ok()?;
        let metric = self.spec.metric;
        let rescore = self.vectors.rescores();
        // Top k_eff by (distance, slot), plus every candidate tied with the k_eff-th, so the final §6.4 sort cuts
        // ties at the boundary by id, not by slot (§12.7).
        if let Some(last) = w.get(keff.saturating_sub(1)).map(|c| c.d.to_bits())
            && keff > 0
        {
            let tied = w[keff..]
                .iter()
                .take_while(|c| c.d.to_bits() == last)
                .count();
            w.truncate(keff + tied);
        }
        Some(
            w.into_iter()
                .map(|c| {
                    let d = if rescore {
                        self.vectors.fine(probe, c.s)
                    } else {
                        c.d
                    };
                    (score_of(metric, d), c.s)
                })
                .collect(),
        )
    }
}

fn idx_len(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

/// A count as f64 (exact below 2^53, which slot counts never reach).
#[allow(clippy::cast_precision_loss)]
fn to_f64(n: u64) -> f64 {
    n as f64
}

#[cfg(test)]
mod tests;
