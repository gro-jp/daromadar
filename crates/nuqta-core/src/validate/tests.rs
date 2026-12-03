//! One test per row of the spec 02 §4 table.

use super::*;
use crate::filter::{Condition, Filter};
use crate::types::{CollectionName, HnswParams, KeyIndex, KeyIndexKind};

fn base() -> CollectionSpec {
    CollectionSpec::new(
        CollectionName::parse("c").unwrap(),
        3,
        Metric::Cosine,
        IndexKind::Hnsw(HnswParams::default()),
    )
}

fn pt(n: u128, v: Vec<f32>) -> Point {
    Point {
        id: PointId::from_u128(n),
        vector: Vector(v),
        payload: Payload::new(),
    }
}

fn spec_err(s: CollectionSpec, rule: &str) {
    match spec(s) {
        Err(NuqtaError::InvalidSpec(r)) => assert_eq!(r, rule),
        other => panic!("expected InvalidSpec({rule}), got {other:?}"),
    }
}

#[test]
fn row_collection_name() {
    // A name built around `parse` (e.g. by serde with a bypass) is still checked.
    let mut s = base();
    s.name = CollectionName::parse("ok").unwrap();
    assert!(spec(s).is_ok());
    assert!(matches!(
        CollectionName::parse("Bad"),
        Err(NuqtaError::InvalidCollectionName)
    ));
}

#[test]
fn row_dimension() {
    for d in [0, 4097] {
        spec_err(
            CollectionSpec {
                dimension: d,
                ..base()
            },
            "dimension",
        );
    }
    for d in [1, 4096] {
        assert!(
            spec(CollectionSpec {
                dimension: d,
                ..base()
            })
            .is_ok()
        );
    }
}

#[test]
fn row_hnsw_params() {
    let h = |m, ef, lvl| CollectionSpec {
        index: IndexKind::Hnsw(HnswParams {
            m,
            ef_construction: ef,
            seed: 1,
            max_level: lvl,
        }),
        ..base()
    };
    spec_err(h(3, 200, 16), "hnsw");
    spec_err(h(65, 200, 16), "hnsw");
    spec_err(h(16, 15, 16), "hnsw");
    spec_err(h(16, 2001, 16), "hnsw");
    spec_err(h(16, 200, 0), "hnsw");
    spec_err(h(16, 200, 33), "hnsw");
    assert!(spec(h(4, 4, 1)).is_ok());
    assert!(spec(h(64, 2000, 32)).is_ok());
    assert!(
        spec(CollectionSpec {
            index: IndexKind::Exact,
            ..base()
        })
        .is_ok()
    );
}

#[test]
fn row_int8_oversampling() {
    let q = |o| CollectionSpec {
        quantization: Quantization::Int8 {
            rescore: true,
            oversampling: o,
        },
        ..base()
    };
    for o in [0.5, 8.5, f32::NAN, f32::INFINITY] {
        spec_err(q(o), "oversampling");
    }
    for o in [1.0, 2.0, 8.0] {
        assert!(spec(q(o)).is_ok());
    }
}

#[test]
fn row_indexed_keys() {
    let k = |key: &str| KeyIndex {
        key: key.into(),
        kind: KeyIndexKind::Keyword,
    };
    let keys = |v: Vec<KeyIndex>| CollectionSpec {
        indexed_keys: v,
        ..base()
    };
    spec_err(
        keys((0..17).map(|i| k(&format!("k{i}"))).collect()),
        "indexed_keys",
    );
    spec_err(keys(vec![k("a"), k("a")]), "indexed_keys");
    spec_err(keys(vec![k("9a")]), "indexed_keys");
    let s = spec(keys(vec![k("b"), k("a")])).unwrap();
    assert_eq!(
        s.indexed_keys
            .iter()
            .map(|x| x.key.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "b"],
        "kept sorted"
    );
    assert!(spec(keys((0..16).map(|i| k(&format!("k{i:02}"))).collect())).is_ok());
}

#[test]
fn row_embedder_tag() {
    let e = |t: &str| CollectionSpec {
        embedder: Some(t.into()),
        ..base()
    };
    for bad in [
        "",
        "noat",
        "a@b@c",
        "a\u{7f}@b",
        "tab\t@x",
        &format!("{}@x", "a".repeat(255)),
        "é@x",
    ] {
        spec_err(e(bad), "embedder");
    }
    assert!(
        spec(e(
            "BAAI/bge-small-en-v1.5@0123456789abcdef0123456789abcdef01234567"
        ))
        .is_ok()
    );
    assert!(spec(e(&format!("{}@x", "a".repeat(254)))).is_ok());
}

#[test]
fn row_batch_size() {
    assert!(matches!(
        batch_len(4097, MAX_BATCH),
        Err(NuqtaError::BatchTooLarge {
            got: 4097,
            max: 4096
        })
    ));
    assert!(!batch_len(0, MAX_BATCH).unwrap());
    assert!(batch_len(4096, MAX_BATCH).unwrap());
    assert!(!ids(&[], MAX_BATCH).unwrap());
    let s = base();
    let many: Vec<Point> = (0..5).map(|i| pt(i, vec![1.0, 0.0, 0.0])).collect();
    assert!(matches!(
        points(&s, many, 4),
        Err(NuqtaError::BatchTooLarge { got: 5, max: 4 })
    ));
}

#[test]
fn row_vector_length() {
    let s = base();
    let r = points(
        &s,
        vec![pt(1, vec![1.0, 0.0, 0.0]), pt(2, vec![1.0])],
        MAX_BATCH,
    );
    assert!(matches!(
        r,
        Err(NuqtaError::DimensionMismatch {
            index: 1,
            expected: 3,
            got: 1
        })
    ));
}

#[test]
fn row_vector_components() {
    let s = base();
    let r = points(&s, vec![pt(1, vec![1.0, f32::NAN, 0.0])], MAX_BATCH);
    assert!(matches!(r, Err(NuqtaError::NonFinite { index: 0, pos: 1 })));
    let r = points(
        &s,
        vec![pt(1, vec![1.0, 0.0, f32::NEG_INFINITY])],
        MAX_BATCH,
    );
    assert!(matches!(r, Err(NuqtaError::NonFinite { index: 0, pos: 2 })));
}

#[test]
fn row_vector_components_f16_range() {
    let f16 = |metric| CollectionSpec {
        metric,
        quantization: Quantization::F16,
        ..base()
    };
    for metric in [Metric::Dot, Metric::Euclidean] {
        let r = points(
            &f16(metric),
            vec![
                pt(1, vec![65_504.0, -65_504.0, 0.0]),
                pt(2, vec![0.0, -65_505.0, 1.0]),
            ],
            MAX_BATCH,
        );
        assert!(matches!(r, Err(NuqtaError::NonFinite { index: 1, pos: 1 })));
    }
    // Cosine stores normalised components, and other quantizations keep f32 or int8 with a finite scale.
    assert!(
        points(
            &f16(Metric::Cosine),
            vec![pt(1, vec![1e6, 0.0, 0.0])],
            MAX_BATCH
        )
        .is_ok()
    );
    let int8 = CollectionSpec {
        metric: Metric::Dot,
        quantization: Quantization::Int8 {
            rescore: false,
            oversampling: 2.0,
        },
        ..base()
    };
    assert!(points(&int8, vec![pt(1, vec![1e6, 0.0, 0.0])], MAX_BATCH).is_ok());
}

#[test]
fn row_vector_norm() {
    let cos = base();
    assert!(matches!(
        points(&cos, vec![pt(1, vec![0.0; 3])], MAX_BATCH),
        Err(NuqtaError::BadNorm { index: 0 })
    ));
    let dot = CollectionSpec {
        metric: Metric::Dot,
        ..base()
    };
    assert!(
        points(&dot, vec![pt(1, vec![0.0; 3])], MAX_BATCH).is_ok(),
        "zero is fine for Dot"
    );
    let big = vec![1e15f32, 1e15, 1e15];
    assert!(matches!(
        points(&dot, vec![pt(1, big.clone())], MAX_BATCH),
        Err(NuqtaError::BadNorm { index: 0 })
    ));
    let euc = CollectionSpec {
        metric: Metric::Euclidean,
        ..base()
    };
    assert!(matches!(
        points(&euc, vec![pt(1, big)], MAX_BATCH),
        Err(NuqtaError::BadNorm { index: 0 })
    ));
    // Cosine vectors come back normalised.
    let out = points(&cos, vec![pt(1, vec![3.0, 4.0, 0.0])], MAX_BATCH).unwrap();
    assert_eq!(out[0].vector.0, vec![0.6, 0.8, 0.0]);
    assert_eq!(
        stored_form(Metric::Cosine, Vector(vec![0.0, 2.0])).0,
        vec![0.0, 1.0]
    );
    assert_eq!(
        stored_form(Metric::Dot, Vector(vec![0.0, 2.0])).0,
        vec![0.0, 2.0]
    );
}

#[test]
fn row_duplicate_ids() {
    let s = base();
    let v = vec![1.0, 0.0, 0.0];
    let r = points(
        &s,
        vec![pt(1, v.clone()), pt(2, v.clone()), pt(1, v)],
        MAX_BATCH,
    );
    assert!(matches!(r, Err(NuqtaError::DuplicateId { index: 2 })));
}

fn payload_reason(p: Payload) -> &'static str {
    match payload(4, &p) {
        Err(NuqtaError::InvalidPayload { index: 4, reason }) => reason,
        other => panic!("expected InvalidPayload, got {other:?}"),
    }
}

fn one(k: &str, v: PayloadValue) -> Payload {
    [(k.to_owned(), v)].into_iter().collect()
}

#[test]
fn row_payload_keys() {
    assert_eq!(payload_reason(one("9x", PayloadValue::Null)), "key");
    let many: Payload = (0..65)
        .map(|i| (format!("k{i}"), PayloadValue::Null))
        .collect();
    assert_eq!(payload_reason(many), "key");
    let max: Payload = (0..64)
        .map(|i| (format!("k{i}"), PayloadValue::Null))
        .collect();
    assert!(payload(0, &max).is_ok());
}

#[test]
fn row_payload_strings() {
    assert_eq!(
        payload_reason(one("s", PayloadValue::Str("x".repeat(8193)))),
        "string"
    );
    assert_eq!(
        payload_reason(one("s", PayloadValue::StrList(vec!["x".repeat(8193)]))),
        "string"
    );
    assert!(payload(0, &one("s", PayloadValue::Str("x".repeat(8192)))).is_ok());
}

#[test]
fn row_payload_lists() {
    assert_eq!(
        payload_reason(one("l", PayloadValue::IntList(vec![0; 257]))),
        "list"
    );
    assert_eq!(
        payload_reason(one("l", PayloadValue::StrList(vec![String::new(); 257]))),
        "list"
    );
    assert!(payload(0, &one("l", PayloadValue::IntList(vec![0; 256]))).is_ok());
}

#[test]
fn row_payload_floats() {
    for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(payload_reason(one("f", PayloadValue::Float(x))), "float");
    }
}

#[test]
fn row_encoded_payload_size() {
    // Nine strings of 8192 bytes exceed 65,536 encoded bytes.
    let big: Payload = (0..9)
        .map(|i| (format!("s{i}"), PayloadValue::Str("x".repeat(8192))))
        .collect();
    assert_eq!(payload_reason(big), "size");
    let ok: Payload = (0..7)
        .map(|i| (format!("s{i}"), PayloadValue::Str("x".repeat(8192))))
        .collect();
    assert!(payload(0, &ok).is_ok());
}

fn q(v: Vec<f32>, k: u32) -> Query {
    Query::new(v, k)
}

fn query_err(qy: Query) -> NuqtaError {
    query(&base(), qy).unwrap_err()
}

#[test]
fn row_query_k() {
    assert!(matches!(
        query_err(q(vec![1.0, 0.0, 0.0], 0)),
        NuqtaError::InvalidQuery("k")
    ));
    assert!(matches!(
        query_err(q(vec![1.0, 0.0, 0.0], 1001)),
        NuqtaError::InvalidQuery("k")
    ));
    assert!(query(&base(), q(vec![1.0, 0.0, 0.0], 1000)).is_ok());
}

#[test]
fn row_query_ef() {
    for ef in [0, 10_001] {
        let qy = Query {
            ef: Some(ef),
            ..q(vec![1.0, 0.0, 0.0], 1)
        };
        assert!(matches!(query_err(qy), NuqtaError::InvalidQuery("ef")));
    }
    assert!(
        query(
            &base(),
            Query {
                ef: Some(10_000),
                ..q(vec![1.0, 0.0, 0.0], 1)
            }
        )
        .is_ok()
    );
}

#[test]
fn row_query_vector() {
    assert!(matches!(
        query_err(q(vec![1.0], 1)),
        NuqtaError::DimensionMismatch { index: 0, .. }
    ));
    assert!(matches!(
        query_err(q(vec![f32::NAN, 0.0, 0.0], 1)),
        NuqtaError::NonFinite { index: 0, pos: 0 }
    ));
    assert!(matches!(
        query_err(q(vec![0.0; 3], 1)),
        NuqtaError::BadNorm { index: 0 }
    ));
    let out = query(&base(), q(vec![0.0, 0.0, 5.0], 1)).unwrap();
    assert_eq!(out.vector.0, vec![0.0, 0.0, 1.0], "Cosine query normalised");
}

#[test]
fn row_score_threshold() {
    for t in [f32::NAN, f32::INFINITY] {
        let qy = Query {
            score_threshold: Some(t),
            ..q(vec![1.0, 0.0, 0.0], 1)
        };
        assert!(matches!(
            query_err(qy),
            NuqtaError::InvalidQuery("score_threshold")
        ));
    }
}

#[test]
fn row_scroll_limit() {
    assert!(matches!(
        scroll_limit(0),
        Err(NuqtaError::InvalidQuery("limit"))
    ));
    assert!(matches!(
        scroll_limit(1001),
        Err(NuqtaError::InvalidQuery("limit"))
    ));
    assert!(scroll_limit(1000).is_ok());
}

#[test]
fn row_filter() {
    let f = Filter {
        must: vec![Condition::HasId { ids: vec![] }],
        ..Filter::default()
    };
    let qy = Query {
        filter: Some(f),
        ..q(vec![1.0, 0.0, 0.0], 1)
    };
    assert!(matches!(query_err(qy), NuqtaError::InvalidFilter("has_id")));
}
