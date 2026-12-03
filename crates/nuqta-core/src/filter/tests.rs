use std::collections::BTreeMap;

use proptest::prelude::*;
use roaring::RoaringBitmap;

use super::*;
use crate::types::{KeyIndex, KeyIndexKind};

fn id(n: u128) -> PointId {
    PointId::from_u128(n)
}

fn pl(entries: &[(&str, PayloadValue)]) -> Payload {
    entries
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn eq(key: &str, v: Scalar) -> Condition {
    Condition::Eq {
        key: key.into(),
        value: v,
    }
}

fn must(c: Condition) -> Filter {
    Filter {
        must: vec![c],
        ..Filter::default()
    }
}

#[test]
fn truth_table_field_conditions() {
    let p = pl(&[
        ("b", PayloadValue::Bool(true)),
        ("i", PayloadValue::Int(5)),
        ("f", PayloadValue::Float(5.0)),
        ("s", PayloadValue::Str("hello".into())),
        ("sl", PayloadValue::StrList(vec!["a".into(), "bc".into()])),
        ("il", PayloadValue::IntList(vec![1, 9])),
        ("n", PayloadValue::Null),
        ("el", PayloadValue::StrList(vec![])),
        ("eil", PayloadValue::IntList(vec![])),
    ]);
    let x = id(1);
    let t = |c: Condition| cond_matches(&c, &p, &x);
    // Eq
    assert!(t(eq("b", Scalar::Bool(true))));
    assert!(!t(eq("b", Scalar::Bool(false))));
    assert!(t(eq("i", Scalar::Int(5))));
    assert!(!t(eq("f", Scalar::Int(5))), "Int never matches Float");
    assert!(!t(eq("i", Scalar::Str("5".into()))), "type mismatch");
    assert!(t(eq("il", Scalar::Int(9))));
    assert!(t(eq("s", Scalar::Str("hello".into()))));
    assert!(t(eq("sl", Scalar::Str("bc".into()))));
    assert!(!t(eq("missing", Scalar::Int(1))));
    assert!(
        !t(eq("el", Scalar::Str(String::new()))),
        "empty list never satisfies Eq"
    );
    assert!(!t(eq("eil", Scalar::Int(0))));
    // In
    assert!(t(Condition::In {
        key: "i".into(),
        values: vec![Scalar::Int(1), Scalar::Int(5)]
    }));
    assert!(!t(Condition::In {
        key: "i".into(),
        values: vec![Scalar::Str("x".into())]
    }));
    assert!(!t(Condition::In {
        key: "missing".into(),
        values: vec![Scalar::Int(5)]
    }));
    // RangeI64
    let r = |key: &str, gt, gte, lt, lte| Condition::RangeI64 {
        key: key.into(),
        gt,
        gte,
        lt,
        lte,
    };
    assert!(t(r("i", Some(4), None, None, Some(5))));
    assert!(!t(r("i", Some(5), None, None, None)));
    assert!(t(r("il", None, Some(9), None, None)));
    assert!(
        !t(r("f", None, Some(0), None, None)),
        "Float never matches RangeI64"
    );
    assert!(
        !t(r("i", Some(10), None, Some(1), None)),
        "lower > upper matches nothing"
    );
    assert!(!t(r("eil", None, Some(i64::MIN), None, None)));
    assert!(!t(r("missing", None, Some(0), None, None)));
    // RangeF64
    let rf = |key: &str, gt, gte, lt, lte| Condition::RangeF64 {
        key: key.into(),
        gt,
        gte,
        lt,
        lte,
    };
    assert!(t(rf("f", Some(4.5), None, Some(5.5), None)));
    assert!(t(rf("f", None, Some(5.0), None, Some(5.0))));
    assert!(!t(rf("f", Some(5.0), None, None, None)));
    assert!(
        !t(rf("i", None, Some(0.0), None, None)),
        "Int never matches RangeF64"
    );
    // Prefix
    let pre = |key: &str, p: &str| Condition::Prefix {
        key: key.into(),
        prefix: p.into(),
    };
    assert!(t(pre("s", "he")));
    assert!(t(pre("s", "")));
    assert!(!t(pre("s", "x")));
    assert!(t(pre("sl", "b")));
    assert!(
        !t(pre("el", "")),
        "empty prefix does not match an empty StrList"
    );
    assert!(t(pre("sl", "")));
    assert!(!t(pre("i", "")));
    // IsNull / HasKey / HasId
    assert!(t(Condition::IsNull { key: "n".into() }));
    assert!(!t(Condition::IsNull { key: "i".into() }));
    assert!(!t(Condition::IsNull {
        key: "missing".into()
    }));
    assert!(t(Condition::HasKey { key: "n".into() }));
    assert!(t(Condition::HasKey { key: "el".into() }));
    assert!(!t(Condition::HasKey {
        key: "missing".into()
    }));
    assert!(t(Condition::HasId {
        ids: vec![id(2), id(1)]
    }));
    assert!(!t(Condition::HasId { ids: vec![id(2)] }));
    assert!(t(Condition::Nested(Box::new(must(eq(
        "i",
        Scalar::Int(5)
    ))))));
}

#[test]
fn boolean_structure() {
    let p = pl(&[("a", PayloadValue::Int(1)), ("b", PayloadValue::Int(2))]);
    let x = id(1);
    assert!(matches(&Filter::default(), &p, &x));
    // must_not on a missing key matches.
    let f = Filter {
        must_not: vec![eq("zzz", Scalar::Int(1))],
        ..Filter::default()
    };
    assert!(matches(&f, &p, &x));
    let f = Filter {
        must_not: vec![eq("a", Scalar::Int(1))],
        ..Filter::default()
    };
    assert!(!matches(&f, &p, &x));
    let should = vec![
        eq("a", Scalar::Int(1)),
        eq("b", Scalar::Int(2)),
        eq("c", Scalar::Int(3)),
    ];
    let f = Filter {
        should: should.clone(),
        ..Filter::default()
    };
    assert!(matches(&f, &p, &x));
    let f = Filter {
        should: should.clone(),
        min_should: Some(2),
        ..Filter::default()
    };
    assert!(matches(&f, &p, &x));
    let f = Filter {
        should,
        min_should: Some(3),
        ..Filter::default()
    };
    assert!(!matches(&f, &p, &x));
    let f = Filter {
        must: vec![eq("a", Scalar::Int(2))],
        ..Filter::default()
    };
    assert!(!matches(&f, &p, &x));
}

#[test]
fn validation_rules() {
    let ok = |f: &Filter| validate_filter(f).is_ok();
    let err = |f: &Filter, rule: &str| matches!(validate_filter(f), Err(NuqtaError::InvalidFilter(r)) if r == rule);
    assert!(ok(&Filter::default()));
    // depth: 8 levels allowed, 9 rejected.
    let mut f = Filter::default();
    for _ in 0..7 {
        f = must(Condition::Nested(Box::new(f)));
    }
    assert!(ok(&f));
    let f9 = must(Condition::Nested(Box::new(f)));
    assert!(err(&f9, "depth"));
    // condition count
    let many = Filter {
        must: vec![Condition::HasKey { key: "a".into() }; 257],
        ..Filter::default()
    };
    assert!(err(&many, "conditions"));
    let max = Filter {
        must: vec![Condition::HasKey { key: "a".into() }; 256],
        ..Filter::default()
    };
    assert!(ok(&max));
    // In
    assert!(err(
        &must(Condition::In {
            key: "a".into(),
            values: vec![]
        }),
        "in"
    ));
    assert!(err(
        &must(Condition::In {
            key: "a".into(),
            values: vec![Scalar::Int(1); 1025]
        }),
        "in"
    ));
    assert!(ok(&must(Condition::In {
        key: "a".into(),
        values: vec![Scalar::Int(1); 1024]
    })));
    // HasId
    assert!(err(&must(Condition::HasId { ids: vec![] }), "has_id"));
    assert!(err(
        &must(Condition::HasId {
            ids: vec![id(1); 4097]
        }),
        "has_id"
    ));
    // min_should
    let s = vec![Condition::HasKey { key: "a".into() }];
    assert!(err(
        &Filter {
            min_should: Some(1),
            ..Filter::default()
        },
        "min_should"
    ));
    assert!(err(
        &Filter {
            should: s.clone(),
            min_should: Some(0),
            ..Filter::default()
        },
        "min_should"
    ));
    assert!(err(
        &Filter {
            should: s.clone(),
            min_should: Some(2),
            ..Filter::default()
        },
        "min_should"
    ));
    assert!(ok(&Filter {
        should: s,
        min_should: Some(1),
        ..Filter::default()
    }));
    // ranges
    let ri = |gt, gte, lt, lte| {
        must(Condition::RangeI64 {
            key: "a".into(),
            gt,
            gte,
            lt,
            lte,
        })
    };
    assert!(err(&ri(None, None, None, None), "range"));
    assert!(err(&ri(Some(1), Some(1), None, None), "range"));
    assert!(err(&ri(None, None, Some(1), Some(1)), "range"));
    assert!(
        ok(&ri(Some(5), None, Some(1), None)),
        "lower > upper is valid"
    );
    let rf = |gt, gte, lt, lte| {
        must(Condition::RangeF64 {
            key: "a".into(),
            gt,
            gte,
            lt,
            lte,
        })
    };
    assert!(err(&rf(Some(f64::NAN), None, None, None), "range"));
    assert!(err(&rf(None, None, Some(f64::INFINITY), None), "range"));
    assert!(err(&rf(None, None, None, None), "range"));
    assert!(ok(&rf(None, Some(0.5), None, None)));
    // keys and prefix
    assert!(err(&must(eq("9bad", Scalar::Int(1))), "key"));
    assert!(err(&must(Condition::IsNull { key: String::new() }), "key"));
    assert!(err(
        &must(Condition::Prefix {
            key: "a".into(),
            prefix: "x".repeat(8193)
        }),
        "prefix"
    ));
    assert!(ok(&must(Condition::Prefix {
        key: "a".into(),
        prefix: "x".repeat(8192)
    })));
    assert!(err(
        &must(Condition::Prefix {
            key: "a-b".into(),
            prefix: String::new()
        }),
        "key"
    ));
    assert!(err(
        &must(Condition::RangeF64 {
            key: "a b".into(),
            gt: Some(1.0),
            gte: None,
            lt: None,
            lte: None
        }),
        "key"
    ));
    assert!(err(
        &must(Condition::RangeI64 {
            key: "".into(),
            gt: Some(1),
            gte: None,
            lt: None,
            lte: None
        }),
        "key"
    ));
    assert!(err(
        &must(Condition::In {
            key: "".into(),
            values: vec![Scalar::Int(1)]
        }),
        "key"
    ));
    // nested errors surface
    assert!(err(
        &must(Condition::Nested(Box::new(must(Condition::HasId {
            ids: vec![]
        })))),
        "has_id"
    ));
}

// ---- evaluator vs scan ----

struct VecSource {
    live: RoaringBitmap,
    points: BTreeMap<u32, (PointId, Payload)>,
}

impl SlotSource for VecSource {
    fn live(&self) -> &RoaringBitmap {
        &self.live
    }
    fn point(&self, slot: u32) -> Option<(&PointId, &Payload)> {
        self.points.get(&slot).map(|(i, p)| (i, p))
    }
    fn slot_of(&self, id: &PointId) -> Option<u32> {
        self.points
            .iter()
            .find(|(_, (i, _))| i == id)
            .map(|(s, _)| *s)
    }
}

const KEYS: [&str; 4] = ["kw", "num", "mix", "plain"];

fn arb_value() -> impl Strategy<Value = PayloadValue> {
    prop_oneof![
        Just(PayloadValue::Null),
        any::<bool>().prop_map(PayloadValue::Bool),
        (-3i64..3).prop_map(PayloadValue::Int),
        (-3i64..3).prop_map(|v| PayloadValue::Float(v as f64)),
        "[ab]{0,2}".prop_map(PayloadValue::Str),
        proptest::collection::vec("[ab]{0,2}", 0..3).prop_map(PayloadValue::StrList),
        proptest::collection::vec(-3i64..3, 0..3).prop_map(PayloadValue::IntList),
    ]
}

fn arb_payload() -> impl Strategy<Value = Payload> {
    proptest::collection::btree_map(
        proptest::sample::select(KEYS.to_vec()).prop_map(str::to_owned),
        arb_value(),
        0..4,
    )
}

fn arb_scalar() -> impl Strategy<Value = Scalar> {
    prop_oneof![
        any::<bool>().prop_map(Scalar::Bool),
        (-3i64..3).prop_map(Scalar::Int),
        "[ab]{0,2}".prop_map(Scalar::Str)
    ]
}

fn arb_key() -> impl Strategy<Value = String> {
    proptest::sample::select(KEYS.to_vec()).prop_map(str::to_owned)
}

fn arb_leaf() -> impl Strategy<Value = Condition> {
    let ob = || proptest::option::of(-4i64..4);
    let obf = || proptest::option::of((-4i64..4).prop_map(|v| v as f64 + 0.5));
    prop_oneof![
        (arb_key(), arb_scalar()).prop_map(|(key, value)| Condition::Eq { key, value }),
        (arb_key(), proptest::collection::vec(arb_scalar(), 1..3))
            .prop_map(|(key, values)| Condition::In { key, values }),
        (arb_key(), ob(), ob()).prop_map(|(key, lo, hi)| Condition::RangeI64 {
            key,
            gt: None,
            gte: lo.or(Some(-10)),
            lt: hi,
            lte: None
        }),
        (arb_key(), ob(), ob()).prop_map(|(key, lo, hi)| Condition::RangeI64 {
            key,
            gt: lo,
            gte: None,
            lt: None,
            lte: hi.or(Some(10))
        }),
        (arb_key(), obf(), obf()).prop_map(|(key, lo, hi)| Condition::RangeF64 {
            key,
            gt: lo,
            gte: None,
            lt: hi.or(Some(10.0)),
            lte: None
        }),
        (arb_key(), "[ab]{0,2}").prop_map(|(key, prefix)| Condition::Prefix { key, prefix }),
        arb_key().prop_map(|key| Condition::IsNull { key }),
        arb_key().prop_map(|key| Condition::HasKey { key }),
        proptest::collection::vec(0u128..12, 1..4).prop_map(|v| Condition::HasId {
            ids: v.into_iter().map(id).collect()
        }),
    ]
}

fn arb_filter() -> impl Strategy<Value = Filter> {
    let leaf_filter = (
        proptest::collection::vec(arb_leaf(), 0..3),
        proptest::collection::vec(arb_leaf(), 0..4),
        proptest::collection::vec(arb_leaf(), 0..2),
        0u32..4,
    )
        .prop_map(|(must, should, must_not, ms)| {
            let min_should = if should.is_empty() || ms == 0 {
                None
            } else {
                Some(ms.min(u32::try_from(should.len()).unwrap_or(1)))
            };
            Filter {
                must,
                should,
                min_should,
                must_not,
            }
        });
    leaf_filter.prop_recursive(2, 8, 2, |inner| {
        (inner.clone(), inner).prop_map(|(a, b)| Filter {
            must: vec![Condition::Nested(Box::new(a))],
            should: vec![],
            min_should: None,
            must_not: vec![Condition::Nested(Box::new(b))],
        })
    })
}

/// The evaluator property of spec 02 §7.4, run with `$cases` cases: 128 in the fast tier, 10,000 in [`slow`].
macro_rules! filter_properties {
    ($cases:expr) => {
        proptest! {
            #![proptest_config(ProptestConfig::with_cases($cases))]

            #[test]
            fn indexed_equals_scan_equals_matches(
                payloads in proptest::collection::vec(arb_payload(), 0..12),
                dead in proptest::collection::vec(any::<bool>(), 12),
                filter in arb_filter(),
            ) {
                prop_assume!(validate_filter(&filter).is_ok());
                let mut src = VecSource { live: RoaringBitmap::new(), points: BTreeMap::new() };
                let keys = [
                    KeyIndex { key: "kw".into(), kind: KeyIndexKind::Keyword },
                    KeyIndex { key: "mix".into(), kind: KeyIndexKind::Keyword },
                    KeyIndex { key: "num".into(), kind: KeyIndexKind::Integer },
                ];
                let mut ix = KeyIndexes::new(&keys);
                for (i, p) in payloads.iter().enumerate() {
                    let slot = u32::try_from(i).unwrap_or(0);
                    ix.insert(slot, p);
                    src.points.insert(slot, (id(i as u128), p.clone()));
                    src.live.insert(slot);
                    if dead[i] {
                        // Tombstone: postings and liveness removed, the point stays in the source (not live).
                        ix.remove(slot, p);
                        src.live.remove(slot);
                    }
                }
                let want: RoaringBitmap = src
                    .live
                    .iter()
                    .filter(|s| { let (i, p) = &src.points[s]; matches(&filter, p, i) })
                    .collect();
                let with = Evaluator::new(&src, Some(&ix)).evaluate(&filter);
                let without = Evaluator::new(&src, None).evaluate(&filter);
                let scan = Evaluator::new(&src, None).evaluate_by_scan(&filter);
                prop_assert_eq!(&with, &want);
                prop_assert_eq!(&without, &want);
                prop_assert_eq!(&scan, &want);
            }
        }
    };
}

filter_properties!(128);

/// Slow tier (spec 02 §Tests): the evaluator property with 10,000 cases.
mod slow {
    use super::*;

    filter_properties!(10_000);
}

#[test]
fn postings_answer_ranges_and_prefixes() {
    let keys = [
        KeyIndex {
            key: "n".into(),
            kind: KeyIndexKind::Integer,
        },
        KeyIndex {
            key: "s".into(),
            kind: KeyIndexKind::Keyword,
        },
    ];
    let mut ix = KeyIndexes::new(&keys);
    assert!(!ix.is_empty());
    assert!(KeyIndexes::default().is_empty());
    let p0 = pl(&[
        ("n", PayloadValue::Int(i64::MAX)),
        ("s", PayloadValue::Str("ab".into())),
    ]);
    let p1 = pl(&[
        ("n", PayloadValue::Int(i64::MIN)),
        ("s", PayloadValue::Bool(true)),
    ]);
    let p2 = pl(&[
        ("n", PayloadValue::IntList(vec![0, 0])),
        ("s", PayloadValue::StrList(vec!["b".into(), "abc".into()])),
    ]);
    ix.insert(0, &p0);
    ix.insert(1, &p1);
    ix.insert(2, &p2);
    let r = |gt, gte, lt, lte| {
        ix.answer(&Condition::RangeI64 {
            key: "n".into(),
            gt,
            gte,
            lt,
            lte,
        })
        .unwrap()
    };
    // (r borrows ix immutably until its last use below.)
    assert!(r(Some(i64::MAX), None, None, None).is_empty());
    assert!(r(None, None, Some(i64::MIN), None).is_empty());
    assert_eq!(r(None, Some(i64::MIN), None, None).len(), 3);
    assert_eq!(
        r(Some(-1), None, Some(1), None).iter().collect::<Vec<_>>(),
        vec![2]
    );
    assert!(r(Some(5), None, Some(1), None).is_empty());
    let pre = |ix: &KeyIndexes, p: &str| {
        ix.answer(&Condition::Prefix {
            key: "s".into(),
            prefix: p.into(),
        })
        .unwrap()
    };
    assert_eq!(pre(&ix, "ab").iter().collect::<Vec<_>>(), vec![0, 2]);
    assert_eq!(pre(&ix, "").iter().collect::<Vec<_>>(), vec![0, 2]);
    assert!(
        ix.answer(&Condition::Prefix {
            key: "n".into(),
            prefix: String::new()
        })
        .is_none()
    );
    assert!(ix.answer(&eq("s", Scalar::Int(1))).is_none());
    assert_eq!(ix.answer(&eq("s", Scalar::Bool(true))).unwrap().len(), 1);
    assert!(ix.answer(&Condition::IsNull { key: "s".into() }).is_none());
    assert!(
        ix.answer(&Condition::HasKey { key: "zzz".into() })
            .is_none()
    );
    ix.remove(2, &p2);
    ix.remove(0, &p0);
    ix.remove(1, &p1);
    assert!(
        ix.answer(&Condition::HasKey { key: "n".into() })
            .unwrap()
            .is_empty()
    );
    assert!(pre(&ix, "").is_empty());
    // Removing a payload with unindexed value types is harmless.
    ix.remove(
        3,
        &pl(&[("n", PayloadValue::Null), ("s", PayloadValue::Float(1.0))]),
    );
}
