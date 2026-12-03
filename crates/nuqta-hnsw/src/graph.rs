//! The HNSW graph (spec 02 §11 `Graph`, §12): layer storage, `search_layer`, the neighbour-selection heuristic,
//! insert, and the ACORN-1 layer-0 search of §13.
//!
//! Every heap orders by `(distance, slot)` with `f32::total_cmp`, and nothing iterates a hash map, so a given op
//! sequence always builds the same graph (§12.6).

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BinaryHeap};

use roaring::RoaringBitmap;

use crate::arena::VectorArena;

/// A candidate: internal distance (lower is better) and slot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Cand {
    pub(crate) d: f32,
    pub(crate) s: u32,
}

impl Eq for Cand {}

impl Ord for Cand {
    fn cmp(&self, other: &Self) -> Ordering {
        self.d
            .total_cmp(&other.d)
            .then_with(|| self.s.cmp(&other.s))
    }
}

impl PartialOrd for Cand {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The visited-node budget of a search (§13 step 4).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Budget {
    limit: u64,
    pub(crate) used: u64,
}

/// The budget ran out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Aborted;

impl Budget {
    pub(crate) fn unlimited() -> Self {
        Self {
            limit: u64::MAX,
            used: 0,
        }
    }

    pub(crate) fn of(limit: u64) -> Self {
        Self { limit, used: 0 }
    }

    fn charge(&mut self) -> Result<(), Aborted> {
        self.used += 1;
        if self.used > self.limit {
            Err(Aborted)
        } else {
            Ok(())
        }
    }
}

/// An epoch-stamped visited set: O(1) membership and O(1) reset.
#[derive(Debug, Clone, Default)]
pub(crate) struct VisitedSet {
    marks: Vec<u32>,
    epoch: u32,
}

impl VisitedSet {
    pub(crate) fn reset(&mut self, n: usize) {
        if self.marks.len() < n {
            self.marks.resize(n, 0);
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.marks.iter_mut().for_each(|m| *m = 0);
            self.epoch = 1;
        }
    }

    /// `true` when `s` was not visited yet (and marks it).
    pub(crate) fn insert(&mut self, s: u32) -> bool {
        let i = usize::try_from(s).unwrap_or(usize::MAX);
        if i >= self.marks.len() {
            self.marks.resize(i + 1, 0);
        }
        if self.marks[i] == self.epoch {
            false
        } else {
            self.marks[i] = self.epoch;
            true
        }
    }

    #[cfg(test)]
    pub(crate) fn force_epoch(&mut self, e: u32) {
        self.epoch = e;
    }
}

fn idx(s: u32) -> usize {
    usize::try_from(s).unwrap_or(usize::MAX)
}

/// HNSW layers. Layer 0 has a fixed capacity of `m0 = 2m` per slot; upper layers keep lists of at most `m`.
#[derive(Debug, Clone)]
pub(crate) struct Graph {
    pub(crate) m: usize,
    pub(crate) m0: usize,
    pub(crate) ef_construction: usize,
    pub(crate) entry: Option<u32>,
    pub(crate) top_level: u8,
    pub(crate) layer0: Vec<u32>,
    pub(crate) layer0_len: Vec<u16>,
    pub(crate) upper: BTreeMap<u32, Vec<Vec<u32>>>,
}

impl Graph {
    pub(crate) fn new(m: u16, ef_construction: u16) -> Self {
        let m = usize::from(m);
        Self {
            m,
            m0: 2 * m,
            ef_construction: usize::from(ef_construction),
            entry: None,
            top_level: 0,
            layer0: Vec::new(),
            layer0_len: Vec::new(),
            upper: BTreeMap::new(),
        }
    }

    /// Room for slot `s` (the next slot) at `level`.
    pub(crate) fn add_slot(&mut self, s: u32, level: u8) {
        debug_assert_eq!(idx(s), self.layer0_len.len());
        self.layer0.extend(std::iter::repeat_n(0, self.m0));
        self.layer0_len.push(0);
        if level > 0 {
            self.upper.insert(s, vec![Vec::new(); usize::from(level)]);
        }
    }

    pub(crate) fn neighbours(&self, s: u32, layer: u8) -> &[u32] {
        if layer == 0 {
            let i = idx(s);
            let Some(&len) = self.layer0_len.get(i) else {
                return &[];
            };
            &self.layer0[i * self.m0..i * self.m0 + usize::from(len)]
        } else {
            self.upper
                .get(&s)
                .and_then(|l| l.get(usize::from(layer) - 1))
                .map_or(&[], Vec::as_slice)
        }
    }

    pub(crate) fn set_neighbours(&mut self, s: u32, layer: u8, n: &[u32]) {
        if layer == 0 {
            let i = idx(s);
            let len = n.len().min(self.m0);
            self.layer0[i * self.m0..i * self.m0 + len].copy_from_slice(&n[..len]);
            self.layer0_len[i] = u16::try_from(len).unwrap_or(u16::MAX);
        } else if let Some(l) = self
            .upper
            .get_mut(&s)
            .and_then(|l| l.get_mut(usize::from(layer) - 1))
        {
            *l = n.to_vec();
        }
    }

    /// Inserts slot `s` at `level` (§12.5). `live` must not contain `s` yet (it is checked before `s` is added);
    /// `fine` is the highest-fidelity representation in `arena`.
    pub(crate) fn insert(
        &mut self,
        s: u32,
        level: u8,
        live: &RoaringBitmap,
        arena: &VectorArena,
        visited: &mut VisitedSet,
    ) {
        self.add_slot(s, level);
        let entry = match self.entry {
            Some(e) if !live.is_empty() => e,
            _ => {
                self.entry = Some(s);
                self.top_level = level;
                return;
            }
        };
        let n_slots = self.layer0_len.len();
        let probe = arena.probe_slot(s);
        let mut dist = |e: u32| arena.fine(&probe, e);
        let all = |_: u32| true;
        let mut ep = vec![Cand {
            d: dist(entry),
            s: entry,
        }];
        let top = self.top_level;
        // Navigation only: tombstones are valid waypoints, and entries ⊆ W, so the result is never empty.
        for lc in (level.saturating_add(1)..=top).rev() {
            visited.reset(n_slots);
            let w = search_layer(
                self,
                &mut dist,
                &ep,
                1,
                lc,
                &all,
                &mut Budget::unlimited(),
                visited,
            )
            .unwrap_or_default();
            if let Some(best) = w.first() {
                ep = vec![*best];
            }
        }
        for lc in (0..=level.min(top)).rev() {
            visited.reset(n_slots);
            let w = search_layer(
                self,
                &mut dist,
                &ep,
                self.ef_construction,
                lc,
                &all,
                &mut Budget::unlimited(),
                visited,
            )
            .unwrap_or_default();
            let cap = if lc == 0 { self.m0 } else { self.m };
            let cands: Vec<Cand> = w.iter().copied().filter(|c| live.contains(c.s)).collect();
            let chosen = select(arena, &cands, self.m);
            self.set_neighbours(s, lc, &chosen);
            for &nb in &chosen {
                let mut list = self.neighbours(nb, lc).to_vec();
                list.push(s);
                if list.len() > cap {
                    let base = arena.probe_slot(nb);
                    let mut c: Vec<Cand> = list
                        .iter()
                        .filter(|&&x| x == s || live.contains(x))
                        .map(|&x| Cand {
                            d: arena.fine(&base, x),
                            s: x,
                        })
                        .collect();
                    c.sort();
                    list = select(arena, &c, cap);
                }
                self.set_neighbours(nb, lc, &list);
            }
            if !w.is_empty() {
                ep = w;
            }
        }
        if level > top {
            self.entry = Some(s);
            self.top_level = level;
        }
    }
}

/// `search_layer` of §12.3. Tombstoned and filtered-out nodes are traversed but never enter `W` (`eligible`).
/// Returns `W` sorted ascending.
#[allow(clippy::too_many_arguments)]
pub(crate) fn search_layer(
    g: &Graph,
    dist: &mut dyn FnMut(u32) -> f32,
    entries: &[Cand],
    ef: usize,
    layer: u8,
    eligible: &dyn Fn(u32) -> bool,
    budget: &mut Budget,
    visited: &mut VisitedSet,
) -> Result<Vec<Cand>, Aborted> {
    let mut c: BinaryHeap<Reverse<Cand>> = BinaryHeap::new();
    let mut w: BinaryHeap<Cand> = BinaryHeap::new();
    for e in entries {
        if visited.insert(e.s) {
            c.push(Reverse(*e));
            if eligible(e.s) {
                w.push(*e);
                if w.len() > ef {
                    w.pop();
                }
            }
        }
    }
    while let Some(Reverse(cur)) = c.pop() {
        if w.len() >= ef && w.peek().is_some_and(|m| cur.d > m.d) {
            break;
        }
        for &e in g.neighbours(cur.s, layer) {
            if visited.insert(e) {
                let d = dist(e);
                budget.charge()?;
                if w.len() < ef || w.peek().is_some_and(|m| d < m.d) {
                    let cand = Cand { d, s: e };
                    c.push(Reverse(cand));
                    if eligible(e) {
                        w.push(cand);
                        if w.len() > ef {
                            w.pop();
                        }
                    }
                }
            }
        }
    }
    Ok(w.into_sorted_vec())
}

/// The neighbour-selection heuristic of §12.4 (keepPrunedConnections = true, extendCandidates = false).
/// `candidates` are sorted by (distance to the base, slot) and exclude tombstones.
pub(crate) fn select(arena: &VectorArena, candidates: &[Cand], m: usize) -> Vec<u32> {
    let mut r: Vec<u32> = Vec::with_capacity(m);
    let mut discarded: Vec<u32> = Vec::new();
    for c in candidates {
        let probe = arena.probe_slot(c.s);
        if r.iter().all(|&x| c.d < arena.fine(&probe, x)) {
            r.push(c.s);
        } else {
            discarded.push(c.s);
        }
        if r.len() == m {
            return r;
        }
    }
    for e in discarded {
        if r.len() == m {
            break;
        }
        r.push(e);
    }
    r
}

/// The ACORN-1 neighbourhood of §13: allowed layer-0 neighbours first, then allowed two-hop neighbours through
/// non-allowed ones, in stored order, capped at `m0`.
pub(crate) fn acorn_neighbours(g: &Graph, c: u32, allowed: &RoaringBitmap) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::with_capacity(g.m0);
    for &n in g.neighbours(c, 0) {
        if allowed.contains(n) && !out.contains(&n) {
            out.push(n);
            if out.len() == g.m0 {
                return out;
            }
        }
    }
    for &n in g.neighbours(c, 0) {
        if !allowed.contains(n) {
            for &t in g.neighbours(n, 0) {
                if allowed.contains(t) && !out.contains(&t) {
                    out.push(t);
                    if out.len() == g.m0 {
                        return out;
                    }
                }
            }
        }
    }
    out
}

/// `acorn_search` of §13: `search_layer` on layer 0 with the ACORN neighbourhood, `C` and `W` restricted to allowed
/// nodes (the entry point may be non-allowed: it is expanded but never added to `W`).
pub(crate) fn acorn_search(
    g: &Graph,
    dist: &mut dyn FnMut(u32) -> f32,
    ep: Cand,
    ef: usize,
    allowed: &RoaringBitmap,
    budget: &mut Budget,
    visited: &mut VisitedSet,
) -> Result<Vec<Cand>, Aborted> {
    let mut c: BinaryHeap<Reverse<Cand>> = BinaryHeap::new();
    let mut w: BinaryHeap<Cand> = BinaryHeap::new();
    visited.insert(ep.s);
    c.push(Reverse(ep));
    if allowed.contains(ep.s) {
        w.push(ep);
    }
    while let Some(Reverse(cur)) = c.pop() {
        if w.len() >= ef && w.peek().is_some_and(|m| cur.d > m.d) {
            break;
        }
        for e in acorn_neighbours(g, cur.s, allowed) {
            if visited.insert(e) {
                let d = dist(e);
                budget.charge()?;
                if w.len() < ef || w.peek().is_some_and(|m| d < m.d) {
                    let cand = Cand { d, s: e };
                    c.push(Reverse(cand));
                    w.push(cand);
                    if w.len() > ef {
                        w.pop();
                    }
                }
            }
        }
    }
    Ok(w.into_sorted_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visited_set_epochs_wrap_and_reset() {
        let mut v = VisitedSet::default();
        v.reset(4);
        assert!(v.insert(2));
        assert!(!v.insert(2));
        assert!(v.insert(9), "grows on demand");
        v.force_epoch(u32::MAX);
        v.reset(4);
        assert!(v.insert(2), "a wrapped epoch clears the marks");
        assert!(!v.insert(2));
    }

    #[test]
    fn budget_and_candidate_order() {
        let mut b = Budget::of(2);
        assert!(b.charge().is_ok() && b.charge().is_ok());
        assert_eq!(b.charge(), Err(Aborted));
        assert_eq!(b.used, 3);
        let a = Cand { d: 1.0, s: 5 };
        let c = Cand { d: 1.0, s: 2 };
        assert!(c < a);
        assert_eq!(a.partial_cmp(&c), Some(Ordering::Greater));
        let g = Graph::new(4, 8);
        assert!(g.neighbours(3, 0).is_empty());
        assert!(g.neighbours(3, 2).is_empty());
    }
}
