//! Bitmap evaluation of a validated filter over internal slots, with optional key-index postings (spec 02 §7.4).
//! Results are identical with or without indexes; indexes only accelerate.

use std::collections::BTreeMap;

use roaring::RoaringBitmap;

use super::{Condition, Filter, Scalar, cond_matches, matches};
use crate::types::{KeyIndex, KeyIndexKind, Payload, PayloadValue, PointId};

/// The live points an [`Evaluator`] runs over.
pub trait SlotSource {
    /// The live slots.
    fn live(&self) -> &RoaringBitmap;
    /// The id and payload of a live slot.
    fn point(&self, slot: u32) -> Option<(&PointId, &Payload)>;
    /// The live slot of an id.
    fn slot_of(&self, id: &PointId) -> Option<u32>;
}

/// A posting key of a `Keyword` index.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KeywordKey {
    /// A `Bool` value.
    Bool(bool),
    /// A `Str` value or `StrList` element.
    Str(String),
}

#[derive(Debug, Clone, Default)]
struct KeyPostings {
    kind: Option<KeyIndexKind>,
    keyword: BTreeMap<KeywordKey, RoaringBitmap>,
    integer: BTreeMap<i64, RoaringBitmap>,
    has_key: RoaringBitmap,
}

/// In-memory posting lists for a collection's `indexed_keys`. List values post every element; `has_key` holds
/// every slot whose payload has the key, whatever its value type.
#[derive(Debug, Clone, Default)]
pub struct KeyIndexes {
    keys: BTreeMap<String, KeyPostings>,
}

fn post<K: Ord>(map: &mut BTreeMap<K, RoaringBitmap>, k: K, slot: u32) {
    map.entry(k).or_default().insert(slot);
}

fn unpost<K: Ord>(map: &mut BTreeMap<K, RoaringBitmap>, k: &K, slot: u32) {
    if let Some(b) = map.get_mut(k) {
        b.remove(slot);
        if b.is_empty() {
            map.remove(k);
        }
    }
}

impl KeyIndexes {
    /// Empty postings for the given keys.
    #[must_use]
    pub fn new(keys: &[KeyIndex]) -> Self {
        Self {
            keys: keys
                .iter()
                .map(|k| {
                    (
                        k.key.clone(),
                        KeyPostings {
                            kind: Some(k.kind),
                            ..KeyPostings::default()
                        },
                    )
                })
                .collect(),
        }
    }

    /// Whether no key is indexed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Posts the indexed values of `payload` for `slot`.
    pub fn insert(&mut self, slot: u32, payload: &Payload) {
        for (key, p) in &mut self.keys {
            let Some(v) = payload.get(key) else { continue };
            p.has_key.insert(slot);
            match (p.kind, v) {
                (Some(KeyIndexKind::Keyword), PayloadValue::Bool(b)) => {
                    post(&mut p.keyword, KeywordKey::Bool(*b), slot)
                }
                (Some(KeyIndexKind::Keyword), PayloadValue::Str(s)) => {
                    post(&mut p.keyword, KeywordKey::Str(s.clone()), slot);
                }
                (Some(KeyIndexKind::Keyword), PayloadValue::StrList(l)) => {
                    for s in l {
                        post(&mut p.keyword, KeywordKey::Str(s.clone()), slot);
                    }
                }
                (Some(KeyIndexKind::Integer), PayloadValue::Int(n)) => {
                    post(&mut p.integer, *n, slot)
                }
                (Some(KeyIndexKind::Integer), PayloadValue::IntList(l)) => {
                    for n in l {
                        post(&mut p.integer, *n, slot);
                    }
                }
                _ => {}
            }
        }
    }

    /// Removes the postings `insert(slot, payload)` added.
    pub fn remove(&mut self, slot: u32, payload: &Payload) {
        for (key, p) in &mut self.keys {
            let Some(v) = payload.get(key) else { continue };
            p.has_key.remove(slot);
            match v {
                PayloadValue::Bool(b) => unpost(&mut p.keyword, &KeywordKey::Bool(*b), slot),
                PayloadValue::Str(s) => unpost(&mut p.keyword, &KeywordKey::Str(s.clone()), slot),
                PayloadValue::StrList(l) => {
                    for s in l {
                        unpost(&mut p.keyword, &KeywordKey::Str(s.clone()), slot);
                    }
                }
                PayloadValue::Int(n) => unpost(&mut p.integer, n, slot),
                PayloadValue::IntList(l) => {
                    for n in l {
                        unpost(&mut p.integer, n, slot);
                    }
                }
                PayloadValue::Null | PayloadValue::Float(_) => {}
            }
        }
    }

    /// The postings answer for a condition, or `None` when it needs per-point evaluation.
    pub(crate) fn answer(&self, c: &Condition) -> Option<RoaringBitmap> {
        match c {
            Condition::Eq { key, value } => self.eq_postings(key, value),
            Condition::In { key, values } => {
                let mut out = RoaringBitmap::new();
                for v in values {
                    out |= self.eq_postings(key, v)?;
                }
                Some(out)
            }
            Condition::RangeI64 {
                key,
                gt,
                gte,
                lt,
                lte,
            } => {
                let p = self
                    .keys
                    .get(key)
                    .filter(|p| p.kind == Some(KeyIndexKind::Integer))?;
                let mut lo = i64::MIN;
                let mut hi = i64::MAX;
                if let Some(g) = gt {
                    let Some(g1) = g.checked_add(1) else {
                        return Some(RoaringBitmap::new());
                    };
                    lo = lo.max(g1);
                }
                if let Some(g) = gte {
                    lo = lo.max(*g);
                }
                if let Some(l) = lt {
                    let Some(l1) = l.checked_sub(1) else {
                        return Some(RoaringBitmap::new());
                    };
                    hi = hi.min(l1);
                }
                if let Some(l) = lte {
                    hi = hi.min(*l);
                }
                let mut out = RoaringBitmap::new();
                if lo <= hi {
                    for b in p.integer.range(lo..=hi).map(|(_, b)| b) {
                        out |= b;
                    }
                }
                Some(out)
            }
            Condition::HasKey { key } => self.keys.get(key).map(|p| p.has_key.clone()),
            Condition::Prefix { key, prefix } => {
                let p = self
                    .keys
                    .get(key)
                    .filter(|p| p.kind == Some(KeyIndexKind::Keyword))?;
                let mut out = RoaringBitmap::new();
                for (k, b) in p.keyword.range(KeywordKey::Str(prefix.clone())..) {
                    match k {
                        KeywordKey::Str(s) if s.as_bytes().starts_with(prefix.as_bytes()) => {
                            out |= b
                        }
                        _ => break,
                    }
                }
                Some(out)
            }
            _ => None,
        }
    }

    fn eq_postings(&self, key: &str, value: &Scalar) -> Option<RoaringBitmap> {
        let p = self.keys.get(key)?;
        let empty = RoaringBitmap::new;
        match (p.kind, value) {
            (Some(KeyIndexKind::Keyword), Scalar::Bool(b)) => Some(
                p.keyword
                    .get(&KeywordKey::Bool(*b))
                    .cloned()
                    .unwrap_or_else(empty),
            ),
            (Some(KeyIndexKind::Keyword), Scalar::Str(s)) => Some(
                p.keyword
                    .get(&KeywordKey::Str(s.clone()))
                    .cloned()
                    .unwrap_or_else(empty),
            ),
            (Some(KeyIndexKind::Integer), Scalar::Int(n)) => {
                Some(p.integer.get(n).cloned().unwrap_or_else(empty))
            }
            _ => None,
        }
    }
}

/// Evaluates validated filters to bitmaps of live slots.
#[derive(Debug)]
pub struct Evaluator<'a, S: SlotSource + ?Sized> {
    source: &'a S,
    indexes: Option<&'a KeyIndexes>,
}

impl<'a, S: SlotSource + ?Sized> Evaluator<'a, S> {
    /// An evaluator over `source`, using `indexes` where a condition allows.
    #[must_use]
    pub fn new(source: &'a S, indexes: Option<&'a KeyIndexes>) -> Self {
        Self { source, indexes }
    }

    /// `{slot ∈ live | matches(filter, payload(slot), id(slot))}`.
    #[must_use]
    pub fn evaluate(&self, filter: &Filter) -> RoaringBitmap {
        self.filter_within(filter, self.source.live())
    }

    fn filter_within(&self, f: &Filter, universe: &RoaringBitmap) -> RoaringBitmap {
        let mut acc = universe.clone();
        for c in &f.must {
            if acc.is_empty() {
                return acc;
            }
            acc = self.cond_within(c, &acc);
        }
        if !f.should.is_empty() && !acc.is_empty() {
            let need = f
                .min_should
                .map_or(1, |n| usize::try_from(n).unwrap_or(usize::MAX));
            if need <= 1 {
                let mut any = RoaringBitmap::new();
                for c in &f.should {
                    any |= self.cond_within(c, &acc);
                }
                acc = any;
            } else {
                // ge[j] = slots with at least j true conditions among those seen so far.
                let mut ge: Vec<RoaringBitmap> = vec![RoaringBitmap::new(); need + 1];
                ge[0] = acc.clone();
                for c in &f.should {
                    let b = self.cond_within(c, &acc);
                    for j in (1..=need).rev() {
                        let add = &ge[j - 1] & &b;
                        ge[j] |= add;
                    }
                }
                acc = std::mem::take(&mut ge[need]);
            }
        }
        for c in &f.must_not {
            if acc.is_empty() {
                return acc;
            }
            let hit = self.cond_within(c, &acc);
            acc -= hit;
        }
        acc
    }

    fn cond_within(&self, c: &Condition, cand: &RoaringBitmap) -> RoaringBitmap {
        match c {
            Condition::HasId { ids } => ids
                .iter()
                .filter_map(|id| self.source.slot_of(id))
                .filter(|s| cand.contains(*s))
                .collect(),
            Condition::Nested(f) => self.filter_within(f, cand),
            _ => {
                if let Some(b) = self.indexes.and_then(|ix| ix.answer(c)) {
                    return b & cand;
                }
                cand.iter()
                    .filter(|&s| {
                        self.source
                            .point(s)
                            .is_some_and(|(id, p)| cond_matches(c, p, id))
                    })
                    .collect()
            }
        }
    }

    /// Point-wise reference evaluation (no indexes): `{slot ∈ live | matches(...)}`.
    #[must_use]
    pub fn evaluate_by_scan(&self, filter: &Filter) -> RoaringBitmap {
        self.source
            .live()
            .iter()
            .filter(|&s| {
                self.source
                    .point(s)
                    .is_some_and(|(id, p)| matches(filter, p, id))
            })
            .collect()
    }
}
