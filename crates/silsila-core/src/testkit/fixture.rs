//! The synthetic fixture of spec 03 §13: predicates, nodes, preferential-attachment edges, literal facts and later
//! ends and corrections, generated as write batches with an in-crate SplitMix64 PRNG (no `rand` dependency,
//! spec 00 §11.2), so the same spec always yields the same batches.

use std::collections::BTreeMap;

use crate::model::{
    Cardinality, Confidence, EpochMs, F64, Interval, Literal, NodeKey, NodeKind, PredicateName,
    Provenance, ValueType,
};
use crate::ops::{FactObjectRef, NewValue, NodeRef, ObjectSelector, Op, WriteBatch};

/// SplitMix64 (Steele, Lea and Flood): a small, fast, seedable generator for fixtures and tests.
#[derive(Debug, Clone)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// A generator seeded with `seed`.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (`n > 0`; `0` for `n = 0`), by the multiply-high method.
    pub fn below(&mut self, n: u64) -> u64 {
        u64::try_from((u128::from(self.next_u64()) * u128::from(n)) >> 64).unwrap_or(u64::MAX)
    }

    /// Uniform index in `0..n`.
    pub fn index(&mut self, n: usize) -> usize {
        usize::try_from(self.below(n as u64)).unwrap_or(0)
    }

    /// Uniform in `[0, 1)`.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// True with probability `p`.
    pub fn chance(&mut self, p: f64) -> bool {
        self.unit() < p
    }
}

/// Size and shape of a synthetic fixture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixtureSpec {
    /// PRNG seed.
    pub seed: u64,
    /// Nodes.
    pub nodes: usize,
    /// Node-object facts (edges).
    pub node_edges: usize,
    /// Literal-object facts.
    pub literal_facts: usize,
    /// Predicates; even positions are node-typed, odd ones literal-typed (Int, Text, Float, Bool, Time in turn).
    pub predicates: usize,
    /// The first `functional_predicates` predicates are `Functional`, the rest `Multi`.
    pub functional_predicates: usize,
    /// Ops per write batch.
    pub batch_ops: usize,
}

impl FixtureSpec {
    /// The benchmark fixture of spec 03 §13: seed 42, 100,000 nodes, 500,000 edges, 200,000 literal facts, 20
    /// predicates (5 functional), 1,000 ops per batch.
    pub const BENCH: FixtureSpec = FixtureSpec {
        seed: 42,
        nodes: 100_000,
        node_edges: 500_000,
        literal_facts: 200_000,
        predicates: 20,
        functional_predicates: 5,
        batch_ops: 1_000,
    };

    /// The same shape with every count scaled to `percent` % (at least one node and one predicate of each type).
    #[must_use]
    pub fn scaled(&self, percent: usize) -> FixtureSpec {
        let s = |n: usize| (n * percent / 100).max(1);
        FixtureSpec {
            nodes: s(self.nodes),
            node_edges: s(self.node_edges),
            literal_facts: s(self.literal_facts),
            ..*self
        }
    }
}

/// Valid times start here (2021-01-01T00:00:00Z) and spread over five years.
pub const FIXTURE_T0: i64 = 1_609_459_200_000;
/// Five years of 365 days, in ms.
pub const FIXTURE_SPAN_MS: i64 = 5 * 365 * 86_400_000;

/// The node kind of every fixture node.
#[must_use]
pub fn node_kind() -> NodeKind {
    NodeKind::new("N").unwrap_or_else(|_| unreachable!("valid kind"))
}

/// The key of fixture node `i`.
#[must_use]
pub fn node_key(i: usize) -> NodeKey {
    NodeKey::new(format!("n{i}")).unwrap_or_else(|_| unreachable!("valid key"))
}

/// The name of fixture predicate `i`.
#[must_use]
pub fn predicate_name(i: usize) -> PredicateName {
    PredicateName::new(format!("p{i:02}")).unwrap_or_else(|_| unreachable!("valid name"))
}

/// The value type of fixture predicate `i`.
#[must_use]
pub fn predicate_type(i: usize) -> ValueType {
    if i.is_multiple_of(2) {
        return ValueType::Node { kind: None };
    }
    match (i / 2) % 5 {
        0 => ValueType::Int,
        1 => ValueType::Text,
        2 => ValueType::Float,
        3 => ValueType::Bool,
        _ => ValueType::Time,
    }
}

/// A generated fixture: the batches to write, in order.
#[derive(Debug, Clone)]
pub struct Fixture {
    /// The spec it was generated from.
    pub spec: FixtureSpec,
    /// Predicate definitions, then nodes, then facts, then ends and corrections.
    pub batches: Vec<WriteBatch>,
    /// Ops in all batches.
    pub ops: usize,
}

fn node_ref(i: usize) -> NodeRef {
    NodeRef::Key {
        kind: node_kind(),
        key: node_key(i),
    }
}

/// One fact as generated: (subject, predicate, object, valid).
type Fact = (usize, usize, FactObjectRef, Interval);

struct Gen {
    rng: SplitMix64,
    spec: FixtureSpec,
    node_preds: Vec<usize>,
    literal_preds: Vec<usize>,
}

impl Gen {
    fn interval(&mut self) -> Interval {
        let from = FIXTURE_T0 + self.ms_below(FIXTURE_SPAN_MS);
        if self.rng.chance(0.5) {
            Interval::since(EpochMs(from))
        } else {
            let len = 86_400_000 + self.ms_below(365 * 86_400_000);
            Interval {
                from: EpochMs(from),
                to: Some(EpochMs(from + len)),
            }
        }
    }

    /// Uniform in `0..n` for a positive `n`.
    fn ms_below(&mut self, n: i64) -> i64 {
        let x = self.rng.below(u64::try_from(n).unwrap_or(1));
        i64::try_from(x).unwrap_or(0)
    }

    fn confidence(&mut self) -> Confidence {
        let c = [1.0, 0.9, 0.75, 0.5][self.rng.index(4)];
        Confidence::new(c).unwrap_or_default()
    }

    fn literal(&mut self, p: usize) -> Literal {
        match predicate_type(p) {
            ValueType::Int => Literal::Int(self.ms_below(1_000)),
            ValueType::Float => {
                Literal::Float(F64::new(self.rng.unit() * 100.0).unwrap_or_else(|_| unreachable!()))
            }
            ValueType::Bool => Literal::Bool(self.rng.chance(0.5)),
            ValueType::Time => Literal::Time(EpochMs(FIXTURE_T0 + self.ms_below(FIXTURE_SPAN_MS))),
            ValueType::Text | ValueType::Node { .. } => {
                Literal::Text(format!("t{}", self.rng.below(5_000)))
            }
        }
    }

    fn value(&mut self, object: FactObjectRef, k: usize) -> NewValue {
        NewValue {
            object,
            confidence: self.confidence(),
            provenance: Provenance::new(format!("fx-{}", k % 1_000)),
        }
    }

    fn cardinality(&self, p: usize) -> Cardinality {
        if p < self.spec.functional_predicates {
            Cardinality::Functional
        } else {
            Cardinality::Multi
        }
    }
}

/// Generates the fixture of `spec` (deterministic in `spec`).
#[must_use]
pub fn synthetic(spec: &FixtureSpec) -> Fixture {
    let predicates = spec.predicates.max(2);
    let mut g = Gen {
        rng: SplitMix64::new(spec.seed),
        spec: *spec,
        node_preds: (0..predicates).filter(|p| p.is_multiple_of(2)).collect(),
        literal_preds: (0..predicates).filter(|p| !p.is_multiple_of(2)).collect(),
    };
    let nodes = spec.nodes.max(1);
    let mut ops: Vec<Op> = (0..predicates)
        .map(|p| Op::DefinePredicate {
            name: predicate_name(p),
            cardinality: g.cardinality(p),
            value_type: predicate_type(p),
            description: format!("fixture predicate {p}"),
        })
        .collect();
    let mut batches = vec![WriteBatch::new("fixture", std::mem::take(&mut ops))];
    let chunk = spec.batch_ops.max(1);
    let push = |batches: &mut Vec<WriteBatch>, ops: Vec<Op>| {
        for c in ops.chunks(chunk) {
            batches.push(WriteBatch::new("fixture", c.to_vec()));
        }
    };
    let node_ops: Vec<Op> = (0..nodes)
        .map(|i| Op::EnsureNode {
            kind: node_kind(),
            key: node_key(i),
        })
        .collect();
    push(&mut batches, node_ops);
    // Facts: edges by preferential attachment (an endpoint list, so a node is picked in proportion to its degree)
    // mixed with literal facts.
    let mut endpoints: Vec<usize> = Vec::new();
    let mut facts: Vec<Fact> = Vec::with_capacity(spec.node_edges + spec.literal_facts);
    let total = spec.node_edges + spec.literal_facts;
    let (mut edges_left, mut literals_left) = (spec.node_edges, spec.literal_facts);
    for _ in 0..total {
        let edge =
            literals_left == 0 || (edges_left > 0 && g.rng.below(total as u64) < edges_left as u64);
        let s = g.rng.index(nodes);
        let iv = g.interval();
        if edge {
            edges_left -= 1;
            let o = if !endpoints.is_empty() && g.rng.chance(0.8) {
                endpoints[g.rng.index(endpoints.len())]
            } else {
                g.rng.index(nodes)
            };
            endpoints.push(s);
            endpoints.push(o);
            let p = g.node_preds[g.rng.index(g.node_preds.len())];
            facts.push((s, p, FactObjectRef::Node(node_ref(o)), iv));
        } else {
            literals_left -= 1;
            let p = g.literal_preds[g.rng.index(g.literal_preds.len())];
            let l = g.literal(p);
            facts.push((s, p, FactObjectRef::Literal(l), iv));
        }
    }
    let mut fact_ops = Vec::with_capacity(facts.len());
    for (k, (s, p, o, iv)) in facts.iter().enumerate() {
        let value = g.value(o.clone(), k);
        fact_ops.push(Op::Assert {
            subject: node_ref(*s),
            predicate: predicate_name(*p),
            value,
            valid: *iv,
        });
    }
    push(&mut batches, fact_ops);
    // 10 % of the facts are later ended or corrected, so history and closed versions exist.
    let mut later = Vec::new();
    for (s, p, o, iv) in &facts {
        if !g.rng.chance(0.1) {
            continue;
        }
        let functional = g.cardinality(*p) == Cardinality::Functional;
        let len = iv.to.map_or(365 * 86_400_000, |t| t.0 - iv.from.0);
        let cut = iv.from.0 + 1 + g.ms_below(len.max(2) - 1);
        if g.rng.chance(0.5) {
            later.push(Op::End {
                subject: node_ref(*s),
                predicate: predicate_name(*p),
                object: ObjectSelector::Exactly(o.clone()),
                at: EpochMs(cut),
            });
        } else {
            let with = if g.rng.chance(0.5) {
                let object = if g.node_preds.contains(p) {
                    FactObjectRef::Node(node_ref(g.rng.index(nodes)))
                } else {
                    FactObjectRef::Literal(g.literal(*p))
                };
                Some(g.value(object, later.len()))
            } else {
                None
            };
            let replace = if functional && with.is_some() {
                ObjectSelector::Any
            } else {
                ObjectSelector::Exactly(o.clone())
            };
            later.push(Op::Correct {
                subject: node_ref(*s),
                predicate: predicate_name(*p),
                replace,
                with,
                valid: Interval {
                    from: EpochMs(cut),
                    to: Some(EpochMs(cut + 1 + g.ms_below(30 * 86_400_000))),
                },
            });
        }
    }
    push(&mut batches, later);
    let ops = batches.iter().map(|b| b.ops.len()).sum();
    Fixture {
        spec: *spec,
        batches,
        ops,
    }
}

/// Counts of the ops of a fixture by kind, for tests and bench reports.
#[must_use]
pub fn op_counts(f: &Fixture) -> BTreeMap<&'static str, usize> {
    let mut m = BTreeMap::new();
    for op in f.batches.iter().flat_map(|b| &b.ops) {
        let k = match op {
            Op::DefinePredicate { .. } => "define",
            Op::EnsureNode { .. } => "node",
            Op::Assert { .. } => "assert",
            Op::Correct { .. } => "correct",
            Op::End { .. } => "end",
            Op::Retract { .. } => "retract",
            Op::RetractMatching { .. } => "retract_matching",
        };
        *m.entry(k).or_insert(0) += 1;
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitmix_is_deterministic_and_bounded() {
        let mut a = SplitMix64::new(7);
        let mut b = SplitMix64::new(7);
        for _ in 0..100 {
            assert_eq!(a.next_u64(), b.next_u64());
            let x = a.below(10);
            assert_eq!(x, b.below(10));
            assert!(x < 10);
            let u = a.unit();
            assert_eq!(u.to_bits(), b.unit().to_bits());
            assert!((0.0..1.0).contains(&u));
        }
        assert_eq!(a.below(0), 0);
        // First output of SplitMix64 for seed 0 (reference value of the published algorithm).
        assert_eq!(SplitMix64::new(0).next_u64(), 0xe220_a839_7b1d_cdaf);
        let mut c = SplitMix64::new(1);
        assert!((0..1_000).any(|_| c.chance(0.5)) && (0..1_000).any(|_| !c.chance(0.5)));
    }

    #[test]
    fn fixture_is_deterministic_and_shaped() {
        let spec = FixtureSpec::BENCH.scaled(0);
        assert_eq!((spec.nodes, spec.node_edges, spec.literal_facts), (1, 1, 1));
        let spec = FixtureSpec {
            nodes: 50,
            node_edges: 200,
            literal_facts: 100,
            batch_ops: 64,
            ..FixtureSpec::BENCH
        };
        let a = synthetic(&spec);
        let b = synthetic(&spec);
        assert_eq!(format!("{:?}", a.batches), format!("{:?}", b.batches));
        let counts = op_counts(&a);
        assert_eq!(counts["define"], 20);
        assert_eq!(counts["node"], 50);
        assert_eq!(counts["assert"], 300);
        let later =
            counts.get("end").copied().unwrap_or(0) + counts.get("correct").copied().unwrap_or(0);
        assert!((10..=60).contains(&later), "about 10 % later: {later}");
        assert!(a.batches[1..].iter().all(|b| b.ops.len() <= 64));
        assert_eq!(a.ops, counts.values().sum::<usize>());
        for p in 0..20 {
            let t = predicate_type(p);
            assert_eq!(p.is_multiple_of(2), matches!(t, ValueType::Node { .. }));
        }
        assert_eq!(predicate_name(3).as_str(), "p03");
        assert_eq!(node_key(5).as_str(), "n5");
    }
}
