//! The vector-store cases VS01–VS22 (spec 02 §21). Each takes the store under test and the run's [`Ctx`].

use std::collections::BTreeSet;
use std::ops::Range;

use super::{Ctx, coll_name, component_tolerance, ok, payload, pid, point};
use crate::error::NuqtaError;
use crate::exact::ExactStore;
use crate::filter::{Condition, Filter, Scalar, matches};
use crate::rng::SplitMix64;
use crate::score::normalize;
use crate::store::VectorStore;
use crate::types::{
    CollectionName, CollectionSpec, EnsureOutcome, HnswParams, IndexKind, KeyIndex, KeyIndexKind,
    Metric, Payload, PayloadValue, Point, PointId, PointRecord, Quantization, Query, ReadOptions,
    ScoredPoint, Vector,
};

async fn create(s: &dyn VectorStore, spec: &CollectionSpec) {
    assert_eq!(
        ok(s.ensure_collection(spec.clone()).await, "ensure_collection"),
        EnsureOutcome::Created
    );
}

fn ids(r: &[ScoredPoint]) -> Vec<PointId> {
    r.iter().map(|p| p.id).collect()
}

fn rec_ids(r: &[PointRecord]) -> Vec<PointId> {
    r.iter().map(|p| p.id).collect()
}

fn exact_query(v: &[f32], k: u32) -> Query {
    Query {
        exact: true,
        ..Query::new(v.to_vec(), k)
    }
}

async fn scroll_all(
    s: &dyn VectorStore,
    c: &CollectionName,
    f: Option<&Filter>,
    read: ReadOptions,
) -> Vec<PointRecord> {
    let mut out = Vec::new();
    let mut after = None;
    loop {
        let page = ok(s.scroll(c, f, after, 1000, read).await, "scroll");
        out.extend(page.points);
        match page.next {
            Some(n) => after = Some(n),
            None => return out,
        }
    }
}

#[track_caller]
fn assert_err(
    r: Result<impl std::fmt::Debug, NuqtaError>,
    want: impl Fn(&NuqtaError) -> bool,
    what: &str,
) {
    match r {
        Err(e) if want(&e) => {}
        other => panic!("{what}: unexpected {other:?}"),
    }
}

/// `got` (a stored-form vector) equals `want` (its f32 input in stored f32 form) within the run's fidelity.
#[track_caller]
fn assert_vector_close(ctx: &Ctx, got: &[f32], want: &[f32], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: dimension");
    let max_abs = want.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    for (g, w) in got.iter().zip(want) {
        let tol = component_tolerance(ctx.quantization, *w, max_abs);
        assert!((g - w).abs() <= tol, "{what}: {g} vs {w}");
    }
}

/// Records equal to the oracle's: identical when the run is lossless, else equal ids, payloads and vector presence
/// with vectors within the stored form's fidelity of the oracle's f32 ones.
#[track_caller]
fn assert_records_close(
    ctx: &Ctx,
    got: &[Option<PointRecord>],
    want: &[Option<PointRecord>],
    what: &str,
) {
    if ctx.lossless() {
        assert_eq!(got, want, "{what}");
        return;
    }
    assert_eq!(got.len(), want.len(), "{what}: length");
    for (g, w) in got.iter().zip(want) {
        match (g, w) {
            (None, None) => {}
            (Some(g), Some(w)) => {
                assert_eq!((g.id, &g.payload), (w.id, &w.payload), "{what}");
                match (&g.vector, &w.vector) {
                    (Some(gv), Some(wv)) => assert_vector_close(ctx, &gv.0, &wv.0, what),
                    (gv, wv) => assert_eq!(gv.is_some(), wv.is_some(), "{what}: vector"),
                }
            }
            _ => panic!("{what}: presence differs"),
        }
    }
}

fn other_index(i: IndexKind) -> IndexKind {
    match i {
        IndexKind::Exact => IndexKind::Hnsw(HnswParams::default()),
        IndexKind::Hnsw(_) => IndexKind::Exact,
    }
}

/// VS01: ensure creates; a second identical ensure → `Existed`; a differing spec (each field) → `SpecMismatch`;
/// `collection` and `list_collections` (sorted by name) report it.
pub async fn vs01_ensure(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs01", 0, 3, Metric::Cosine);
    create(s, &spec).await;
    assert_eq!(
        ok(s.ensure_collection(spec.clone()).await, "again"),
        EnsureOutcome::Existed
    );
    assert_eq!(
        ok(s.collection(&spec.name).await, "collection"),
        Some(spec.clone())
    );
    let kw = |k: &str| KeyIndex {
        key: k.into(),
        kind: KeyIndexKind::Keyword,
    };
    let mut variants = vec![
        CollectionSpec {
            dimension: 4,
            ..spec.clone()
        },
        CollectionSpec {
            metric: Metric::Dot,
            ..spec.clone()
        },
        CollectionSpec {
            index: other_index(ctx.index),
            ..spec.clone()
        },
        CollectionSpec {
            embedder: Some("model@1".into()),
            ..spec.clone()
        },
        CollectionSpec {
            indexed_keys: vec![kw("k")],
            ..spec.clone()
        },
    ];
    // Every other quantization (the run's own may be any of them).
    for quantization in [
        Quantization::F32,
        Quantization::F16,
        Quantization::Int8 {
            rescore: true,
            oversampling: 2.0,
        },
        Quantization::Int8 {
            rescore: false,
            oversampling: 2.0,
        },
    ] {
        if quantization != spec.quantization {
            variants.push(CollectionSpec {
                quantization,
                ..spec.clone()
            });
        }
    }
    if let IndexKind::Hnsw(p) = ctx.index {
        for q in [
            HnswParams { m: p.m + 1, ..p },
            HnswParams {
                ef_construction: p.ef_construction + 1,
                ..p
            },
            HnswParams {
                seed: p.seed ^ 1,
                ..p
            },
            HnswParams {
                max_level: p.max_level - 1,
                ..p
            },
        ] {
            variants.push(CollectionSpec {
                index: IndexKind::Hnsw(q),
                ..spec.clone()
            });
        }
    }
    for v in variants {
        assert_err(
            s.ensure_collection(v).await,
            |e| matches!(e, NuqtaError::SpecMismatch(_)),
            "differing spec",
        );
    }
    assert_eq!(
        ok(s.collection(&spec.name).await, "unchanged"),
        Some(spec.clone())
    );
    // Indexed keys are kept sorted, so their input order does not matter.
    let keyed = CollectionSpec {
        indexed_keys: vec![kw("b"), kw("a")],
        ..ctx.spec("vs01", 1, 2, Metric::Dot)
    };
    assert_eq!(
        ok(s.ensure_collection(keyed.clone()).await, "keyed"),
        EnsureOutcome::Created
    );
    let sorted = CollectionSpec {
        indexed_keys: vec![kw("a"), kw("b")],
        ..keyed.clone()
    };
    assert_eq!(
        ok(s.ensure_collection(sorted.clone()).await, "keyed again"),
        EnsureOutcome::Existed
    );
    let all = ok(s.list_collections().await, "list");
    assert!(
        all.windows(2).all(|w| w[0].name < w[1].name),
        "list sorted by name"
    );
    let mine: Vec<CollectionSpec> = all
        .into_iter()
        .filter(|c| c.name.as_str().starts_with("contract-vs01-"))
        .collect();
    assert_eq!(mine, vec![spec, sorted]);
}

/// VS02: invalid specs are rejected and nothing is created.
pub async fn vs02_invalid_specs(s: &dyn VectorStore, ctx: &Ctx) {
    assert!(matches!(
        CollectionName::parse("Bad Name"),
        Err(NuqtaError::InvalidCollectionName)
    ));
    let base = ctx.spec("vs02", 0, 3, Metric::Cosine);
    let hnsw = |m| {
        IndexKind::Hnsw(HnswParams {
            m,
            ..HnswParams::default()
        })
    };
    let cases: Vec<(CollectionSpec, &str)> = vec![
        (
            CollectionSpec {
                dimension: 0,
                ..base.clone()
            },
            "dimension",
        ),
        (
            CollectionSpec {
                dimension: 4097,
                ..base.clone()
            },
            "dimension",
        ),
        (
            CollectionSpec {
                index: hnsw(3),
                ..base.clone()
            },
            "hnsw",
        ),
        (
            CollectionSpec {
                quantization: Quantization::Int8 {
                    rescore: true,
                    oversampling: 0.5,
                },
                ..base.clone()
            },
            "oversampling",
        ),
        (
            CollectionSpec {
                quantization: Quantization::Int8 {
                    rescore: false,
                    oversampling: f32::NAN,
                },
                ..base.clone()
            },
            "oversampling",
        ),
        (
            CollectionSpec {
                indexed_keys: vec![
                    KeyIndex {
                        key: "a".into(),
                        kind: KeyIndexKind::Keyword,
                    },
                    KeyIndex {
                        key: "a".into(),
                        kind: KeyIndexKind::Integer,
                    },
                ],
                ..base.clone()
            },
            "indexed_keys",
        ),
        (
            CollectionSpec {
                embedder: Some("no-at-sign".into()),
                ..base.clone()
            },
            "embedder",
        ),
    ];
    for (spec, rule) in cases {
        match s.ensure_collection(spec).await {
            Err(NuqtaError::InvalidSpec(r)) => assert_eq!(r, rule),
            other => panic!("invalid spec ({rule}): unexpected {other:?}"),
        }
        assert_eq!(ok(s.collection(&base.name).await, "collection"), None);
    }
}

/// VS03: every method on a missing collection → `CollectionNotFound`; drop of a missing one → `false`.
pub async fn vs03_missing_collection(s: &dyn VectorStore, _ctx: &Ctx) {
    let c = coll_name("vs03", 0);
    let nf = |e: &NuqtaError| matches!(e, NuqtaError::CollectionNotFound(_));
    assert_err(
        s.upsert(&c, vec![point(1, &[1.0], Payload::new())]).await,
        nf,
        "upsert",
    );
    assert_err(s.delete(&c, &[pid(1)]).await, nf, "delete");
    assert_err(s.get(&c, &[pid(1)], ReadOptions::ALL).await, nf, "get");
    assert_err(s.query(&c, Query::new(vec![1.0], 1)).await, nf, "query");
    assert_err(s.count(&c, None).await, nf, "count");
    assert_err(
        s.scroll(&c, None, None, 10, ReadOptions::NONE).await,
        nf,
        "scroll",
    );
    assert!(!ok(s.drop_collection(&c).await, "drop missing"));
    assert_eq!(ok(s.collection(&c).await, "collection"), None);
}

/// VS04: drop removes points; a re-created collection is empty.
pub async fn vs04_drop_and_recreate(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs04", 0, 2, Metric::Dot);
    create(s, &spec).await;
    let pts = (1..=3)
        .map(|i| point(i, &[1.0, 0.5], Payload::new()))
        .collect();
    ok(s.upsert(&spec.name, pts).await, "upsert");
    assert!(ok(s.drop_collection(&spec.name).await, "drop"));
    assert!(!ok(s.drop_collection(&spec.name).await, "drop again"));
    assert_err(
        s.count(&spec.name, None).await,
        |e| matches!(e, NuqtaError::CollectionNotFound(_)),
        "count after drop",
    );
    create(s, &spec).await;
    assert_eq!(ok(s.count(&spec.name, None).await, "count"), 0);
    assert_eq!(
        ok(s.get(&spec.name, &[pid(1)], ReadOptions::ALL).await, "get"),
        vec![None]
    );
    assert!(
        ok(
            s.query(&spec.name, Query::new(vec![1.0, 0.0], 5)).await,
            "query"
        )
        .is_empty()
    );
}

fn all_types_payload() -> Payload {
    payload(&[
        ("n", PayloadValue::Null),
        ("b", PayloadValue::Bool(true)),
        ("i", PayloadValue::Int(-42)),
        ("f", PayloadValue::Float(1e15)),
        ("s", PayloadValue::Str("text ü".into())),
        ("sl", PayloadValue::StrList(vec!["a".into(), String::new()])),
        ("il", PayloadValue::IntList(vec![i64::MIN, 0, i64::MAX])),
        ("el", PayloadValue::IntList(vec![])),
    ])
}

/// VS05: upsert/get roundtrip per metric × quantization; payloads equal, vectors equal within the stored-form
/// fidelity of §6.3.
pub async fn vs05_roundtrip_per_metric_and_quantization(s: &dyn VectorStore, ctx: &Ctx) {
    let vecs: [[f32; 4]; 3] = [
        [0.5, -1.25, 2.0, 0.1],
        [3.0, 0.0, -4.0, 1.0],
        [-0.3, 0.7, 0.2, -0.9],
    ];
    let quants = [
        Quantization::F32,
        Quantization::F16,
        Quantization::Int8 {
            rescore: true,
            oversampling: 2.0,
        },
        Quantization::Int8 {
            rescore: false,
            oversampling: 2.0,
        },
    ];
    let mut n = 0;
    for metric in [Metric::Cosine, Metric::Dot, Metric::Euclidean] {
        for q in quants {
            let spec = CollectionSpec {
                quantization: q,
                ..ctx.spec("vs05", n, 4, metric)
            };
            n += 1;
            create(s, &spec).await;
            let pts: Vec<Point> = vecs
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    point(
                        i as u128 + 1,
                        v,
                        if i == 0 {
                            all_types_payload()
                        } else {
                            Payload::new()
                        },
                    )
                })
                .collect();
            ok(s.upsert(&spec.name, pts).await, "upsert");
            let got = ok(
                s.get(&spec.name, &[pid(1), pid(2), pid(3)], ReadOptions::ALL)
                    .await,
                "get",
            );
            for (i, rec) in got.into_iter().enumerate() {
                let rec = rec.unwrap_or_else(|| panic!("point {i} missing ({metric:?}, {q:?})"));
                assert_eq!(rec.id, pid(i as u128 + 1));
                let want_payload = if i == 0 {
                    all_types_payload()
                } else {
                    Payload::new()
                };
                assert_eq!(rec.payload.as_ref(), Some(&want_payload));
                let mut want = vecs[i].to_vec();
                if metric == Metric::Cosine {
                    normalize(&mut want);
                }
                let got_v = rec.vector.unwrap_or_else(|| panic!("vector missing")).0;
                assert_eq!(got_v.len(), 4);
                let max_abs = want.iter().fold(0.0f32, |m, x| m.max(x.abs()));
                for (g, w) in got_v.iter().zip(&want) {
                    let tol = component_tolerance(q, *w, max_abs);
                    assert!((g - w).abs() <= tol, "{metric:?} {q:?}: {g} vs {w}");
                }
            }
        }
    }
}

/// VS06: an overwrite replaces the vector and the whole payload; old keys are gone; the old vector no longer
/// matches.
pub async fn vs06_overwrite_replaces(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs06", 0, 3, Metric::Dot);
    create(s, &spec).await;
    let c = &spec.name;
    let old = payload(&[
        ("a", PayloadValue::Int(1)),
        ("b", PayloadValue::Str("x".into())),
    ]);
    ok(
        s.upsert(
            c,
            vec![
                point(1, &[1.0, 0.0, 0.0], old),
                point(2, &[0.0, 0.0, 1.0], Payload::new()),
            ],
        )
        .await,
        "upsert",
    );
    let new = payload(&[("c", PayloadValue::Bool(true))]);
    ok(
        s.upsert(c, vec![point(1, &[0.0, 1.0, 0.0], new.clone())])
            .await,
        "overwrite",
    );
    let got = ok(s.get(c, &[pid(1)], ReadOptions::ALL).await, "get").remove(0);
    assert_eq!(
        got,
        Some(PointRecord {
            id: pid(1),
            payload: Some(new),
            vector: Some(Vector(vec![0.0, 1.0, 0.0]))
        })
    );
    let has_a = Filter {
        must: vec![Condition::HasKey { key: "a".into() }],
        ..Filter::default()
    };
    assert_eq!(ok(s.count(c, Some(&has_a)).await, "count old key"), 0);
    assert_eq!(ok(s.count(c, None).await, "count"), 2);
    let r = ok(
        s.query(c, exact_query(&[1.0, 0.0, 0.0], 2)).await,
        "query old vector",
    );
    for p in &r {
        assert!(
            p.score.abs() <= ctx.caps.score_tolerance,
            "old vector still matches: {p:?}"
        );
    }
    let r = ok(
        s.query(c, Query::new(vec![0.0, 1.0, 0.0], 1)).await,
        "query new vector",
    );
    assert_eq!(ids(&r), vec![pid(1)]);
    // An identical vector with a new payload (payload-only update) is visible too.
    let p2 = payload(&[("d", PayloadValue::Int(4))]);
    ok(
        s.upsert(c, vec![point(1, &[0.0, 1.0, 0.0], p2.clone())])
            .await,
        "payload-only overwrite",
    );
    let got = ok(s.get(c, &[pid(1)], ReadOptions::ALL).await, "get").remove(0);
    assert_eq!(got.and_then(|r| r.payload), Some(p2));
}

/// VS07: dimension mismatch, NaN, Inf and bad norms reject the whole batch; the count is unchanged.
pub async fn vs07_invalid_vectors_reject_batch(s: &dyn VectorStore, ctx: &Ctx) {
    let cos = ctx.spec("vs07", 0, 3, Metric::Cosine);
    let dot = ctx.spec("vs07", 1, 3, Metric::Dot);
    for spec in [&cos, &dot] {
        create(s, spec).await;
        ok(
            s.upsert(
                &spec.name,
                vec![
                    point(1, &[1.0, 0.0, 0.0], Payload::new()),
                    point(2, &[0.0, 1.0, 0.0], Payload::new()),
                ],
            )
            .await,
            "seed",
        );
    }
    let good = point(10, &[1.0, 1.0, 1.0], Payload::new());
    type Want = fn(&NuqtaError) -> bool;
    let bad: Vec<(&CollectionSpec, Point, Want)> = vec![
        (&cos, point(11, &[1.0, 1.0], Payload::new()), |e| {
            matches!(
                e,
                NuqtaError::DimensionMismatch {
                    index: 1,
                    expected: 3,
                    got: 2
                }
            )
        }),
        (
            &cos,
            point(11, &[1.0, f32::NAN, 0.0], Payload::new()),
            |e| matches!(e, NuqtaError::NonFinite { index: 1, pos: 1 }),
        ),
        (
            &dot,
            point(11, &[f32::INFINITY, 0.0, 0.0], Payload::new()),
            |e| matches!(e, NuqtaError::NonFinite { index: 1, pos: 0 }),
        ),
        (&cos, point(11, &[0.0, 0.0, 0.0], Payload::new()), |e| {
            matches!(e, NuqtaError::BadNorm { index: 1 })
        }),
        (&dot, point(11, &[1e16, 0.0, 0.0], Payload::new()), |e| {
            matches!(e, NuqtaError::BadNorm { index: 1 })
        }),
    ];
    for (spec, p, want) in bad {
        assert_err(
            s.upsert(&spec.name, vec![good.clone(), p]).await,
            want,
            "bad vector",
        );
        assert_eq!(ok(s.count(&spec.name, None).await, "count"), 2);
        assert_eq!(
            ok(
                s.get(&spec.name, &[pid(10)], ReadOptions::NONE).await,
                "get"
            ),
            vec![None]
        );
    }
    // A zero vector is valid for Dot.
    ok(
        s.upsert(&dot.name, vec![point(12, &[0.0, 0.0, 0.0], Payload::new())])
            .await,
        "zero dot",
    );
    // F16 collections reject a component that f16 cannot hold (§4, Decision 38); 65,504 itself is fine.
    let f16 = CollectionSpec {
        quantization: Quantization::F16,
        ..ctx.spec("vs07", 2, 3, Metric::Euclidean)
    };
    create(s, &f16).await;
    assert_err(
        s.upsert(
            &f16.name,
            vec![
                point(1, &[65_504.0, 0.0, 0.0], Payload::new()),
                point(2, &[0.0, 0.0, -7e4], Payload::new()),
            ],
        )
        .await,
        |e| matches!(e, NuqtaError::NonFinite { index: 1, pos: 2 }),
        "f16 range",
    );
    assert_eq!(ok(s.count(&f16.name, None).await, "count f16"), 0);
}

/// VS08: duplicate id in a batch → `DuplicateId{index}`; a batch over the limit → `BatchTooLarge`; an empty batch is
/// an `Ok` no-op.
pub async fn vs08_batch_rules(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs08", 0, 2, Metric::Dot);
    create(s, &spec).await;
    let c = &spec.name;
    let v = [1.0, 2.0];
    let dup = vec![
        point(1, &v, Payload::new()),
        point(2, &v, Payload::new()),
        point(1, &v, Payload::new()),
    ];
    assert_err(
        s.upsert(c, dup).await,
        |e| matches!(e, NuqtaError::DuplicateId { index: 2 }),
        "duplicate",
    );
    assert_eq!(ok(s.count(c, None).await, "count"), 0);
    let big: Vec<Point> = (0..4097).map(|i| point(i, &v, Payload::new())).collect();
    assert_err(
        s.upsert(c, big).await,
        |e| matches!(e, NuqtaError::BatchTooLarge { got: 4097, .. }),
        "big upsert",
    );
    let big_ids: Vec<PointId> = (0..4097).map(pid).collect();
    assert_err(
        s.delete(c, &big_ids).await,
        |e| matches!(e, NuqtaError::BatchTooLarge { got: 4097, .. }),
        "big delete",
    );
    assert_err(
        s.get(c, &big_ids, ReadOptions::NONE).await,
        |e| matches!(e, NuqtaError::BatchTooLarge { got: 4097, .. }),
        "big get",
    );
    ok(s.upsert(c, vec![]).await, "empty upsert");
    assert_eq!(ok(s.delete(c, &[]).await, "empty delete"), 0);
    assert!(ok(s.get(c, &[], ReadOptions::ALL).await, "empty get").is_empty());
    assert_eq!(ok(s.count(c, None).await, "count"), 0);
}

/// VS09: invalid payloads (key syntax, NaN float, long string, long list, encoded size) are rejected.
pub async fn vs09_invalid_payloads(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs09", 0, 2, Metric::Dot);
    create(s, &spec).await;
    let c = &spec.name;
    let big: Payload = (0..9)
        .map(|i| (format!("s{i}"), PayloadValue::Str("x".repeat(8192))))
        .collect();
    let cases: Vec<(Payload, &str)> = vec![
        (payload(&[("bad-key", PayloadValue::Null)]), "key"),
        (payload(&[("f", PayloadValue::Float(f64::NAN))]), "float"),
        (
            payload(&[("s", PayloadValue::Str("x".repeat(8193)))]),
            "string",
        ),
        (
            payload(&[("l", PayloadValue::IntList(vec![1; 257]))]),
            "list",
        ),
        (big, "size"),
    ];
    for (p, reason) in cases {
        let batch = vec![
            point(1, &[1.0, 0.0], Payload::new()),
            point(2, &[1.0, 0.0], p),
        ];
        match s.upsert(c, batch).await {
            Err(NuqtaError::InvalidPayload {
                index: 1,
                reason: r,
            }) => assert_eq!(r, reason),
            other => panic!("invalid payload ({reason}): unexpected {other:?}"),
        }
        assert_eq!(ok(s.count(c, None).await, "count"), 0);
    }
}

/// VS10: delete counts existing points only; missing ids are ignored; duplicate input counts once; deleted points
/// are absent from get, query, count and scroll.
pub async fn vs10_delete_counts(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs10", 0, 2, Metric::Dot);
    create(s, &spec).await;
    let c = &spec.name;
    let pts = (1..=5)
        .map(|i| point(i, &[1.0, i as f32], Payload::new()))
        .collect();
    ok(s.upsert(c, pts).await, "upsert");
    assert_eq!(
        ok(
            s.delete(c, &[pid(2), pid(2), pid(9), pid(4)]).await,
            "delete"
        ),
        2
    );
    assert_eq!(ok(s.delete(c, &[pid(2)]).await, "delete again"), 0);
    assert_eq!(
        ok(
            s.get(c, &[pid(2), pid(4), pid(1)], ReadOptions::NONE).await,
            "get"
        )
        .iter()
        .map(Option::is_some)
        .collect::<Vec<_>>(),
        vec![false, false, true]
    );
    assert_eq!(ok(s.count(c, None).await, "count"), 3);
    let q = ids(&ok(
        s.query(c, Query::new(vec![0.0, 1.0], 10)).await,
        "query",
    ));
    assert_eq!(q, vec![pid(5), pid(3), pid(1)]);
    assert_eq!(
        rec_ids(&scroll_all(s, c, None, ReadOptions::NONE).await),
        vec![pid(1), pid(3), pid(5)]
    );
}

/// VS11: an empty collection: query `[]`, count 0, scroll `{[], None}`.
pub async fn vs11_empty_collection(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs11", 0, 2, Metric::Euclidean);
    create(s, &spec).await;
    let c = &spec.name;
    assert!(ok(s.query(c, Query::new(vec![1.0, 0.0], 3)).await, "query").is_empty());
    assert_eq!(ok(s.count(c, None).await, "count"), 0);
    let page = ok(
        s.scroll(c, None, None, 10, ReadOptions::ALL).await,
        "scroll",
    );
    assert!(page.points.is_empty() && page.next.is_none());
    // Deleting everything leaves an empty collection again.
    ok(
        s.upsert(c, vec![point(1, &[1.0, 1.0], Payload::new())])
            .await,
        "upsert",
    );
    assert_eq!(ok(s.delete(c, &[pid(1)]).await, "delete"), 1);
    assert!(ok(s.query(c, Query::new(vec![1.0, 0.0], 3)).await, "query").is_empty());
}

/// VS12: the score convention (§6.1) on hand-computed values.
pub async fn vs12_score_convention(s: &dyn VectorStore, ctx: &Ctx) {
    type Case = (Metric, [f32; 2], Vec<([f32; 2], f32)>);
    let cases: [Case; 3] = [
        (
            Metric::Cosine,
            [1.0, 0.0],
            vec![([3.0, 4.0], 0.6), ([0.0, -2.0], 0.0), ([-1.0, 0.0], -1.0)],
        ),
        (
            Metric::Dot,
            [1.0, 2.0],
            vec![([3.0, 4.0], 11.0), ([-1.0, 0.5], 0.0), ([0.0, -2.0], -4.0)],
        ),
        (
            Metric::Euclidean,
            [0.0, 0.0],
            vec![
                ([3.0, 4.0], -5.0),
                ([1.0, 1.0], -std::f32::consts::SQRT_2),
                ([0.0, 0.0], 0.0),
            ],
        ),
    ];
    for (n, (metric, q, pts)) in cases.into_iter().enumerate() {
        let spec = ctx.spec("vs12", u32::try_from(n).unwrap_or(0), 2, metric);
        create(s, &spec).await;
        let points = pts
            .iter()
            .enumerate()
            .map(|(i, (v, _))| point(i as u128 + 1, v, Payload::new()))
            .collect();
        ok(s.upsert(&spec.name, points).await, "upsert");
        let r = ok(s.query(&spec.name, exact_query(&q, 10)).await, "query");
        assert_eq!(r.len(), pts.len());
        for (i, (_, want)) in pts.iter().enumerate() {
            let got = r
                .iter()
                .find(|p| p.id == pid(i as u128 + 1))
                .map(|p| p.score);
            assert!(
                got.is_some_and(|g| (g - want).abs() <= ctx.score_tolerance(*want)),
                "{metric:?} point {i}: {got:?} vs {want}"
            );
        }
        assert!(r.iter().all(|p| p.score.is_finite()));
        assert!(r.windows(2).all(|w| w[0].score >= w[1].score));
    }
}

/// VS13: Cosine is scale-invariant and `get` returns unit-norm vectors.
pub async fn vs13_cosine_scaling(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs13", 0, 3, Metric::Cosine);
    create(s, &spec).await;
    let c = &spec.name;
    ok(
        s.upsert(
            c,
            vec![
                point(1, &[2.0, 0.0, 0.0], Payload::new()),
                point(2, &[1.0, 1.0, 0.0], Payload::new()),
                point(3, &[-5.0, 2.0, 9.0], Payload::new()),
            ],
        )
        .await,
        "upsert",
    );
    let a = ok(s.query(c, exact_query(&[1.0, 1.0, 0.0], 3)).await, "query");
    let b = ok(
        s.query(c, exact_query(&[7.0, 7.0, 0.0], 3)).await,
        "scaled query",
    );
    assert_eq!(ids(&a), ids(&b));
    for (x, y) in a.iter().zip(&b) {
        assert!((x.score - y.score).abs() <= ctx.score_tolerance(x.score));
    }
    // A scaled copy of a stored vector scores 1.
    ok(
        s.upsert(c, vec![point(4, &[0.5, 0.5, 0.0], Payload::new())])
            .await,
        "upsert scaled",
    );
    let r = ok(s.query(c, exact_query(&[3.0, 3.0, 0.0], 2)).await, "query");
    assert!(
        r.iter()
            .all(|p| (p.score - 1.0).abs() <= ctx.score_tolerance(1.0))
    );
    for rec in ok(
        s.get(c, &[pid(1), pid(2), pid(3), pid(4)], ReadOptions::ALL)
            .await,
        "get",
    )
    .into_iter()
    .flatten()
    {
        let v = rec.vector.unwrap_or_else(|| panic!("vector")).0;
        let n: f64 = v.iter().map(|x| f64::from(*x) * f64::from(*x)).sum();
        assert!((n.sqrt() - 1.0).abs() < ctx.norm_tolerance(), "norm {n}");
    }
}

/// VS14: identical vectors under different ids come back in ascending id order; with `tie_cut_by_id` the k-boundary
/// cut keeps the smallest ids.
pub async fn vs14_ties_by_id(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs14", 0, 2, Metric::Dot);
    create(s, &spec).await;
    let c = &spec.name;
    let pts = vec![
        point(5, &[1.0, 1.0], Payload::new()),
        point(3, &[1.0, 1.0], Payload::new()),
        point(9, &[1.0, 1.0], Payload::new()),
        point(1, &[0.5, 0.5], Payload::new()),
    ];
    ok(s.upsert(c, pts).await, "upsert");
    let r = ok(s.query(c, Query::new(vec![1.0, 1.0], 10)).await, "query");
    assert_eq!(ids(&r), vec![pid(3), pid(5), pid(9), pid(1)]);
    if ctx.caps.tie_cut_by_id {
        let r = ok(s.query(c, Query::new(vec![1.0, 1.0], 2)).await, "cut");
        assert_eq!(ids(&r), vec![pid(3), pid(5)]);
        let r = ok(s.query(c, exact_query(&[1.0, 1.0], 1)).await, "exact cut");
        assert_eq!(ids(&r), vec![pid(3)]);
    }
}

/// VS15: k above the live count returns all live points; `score_threshold` only removes results; the read flags
/// are honoured.
pub async fn vs15_k_threshold_and_read_flags(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs15", 0, 2, Metric::Dot);
    create(s, &spec).await;
    let c = &spec.name;
    let pts = [(1, 1.0), (2, 0.5), (3, 0.1)]
        .iter()
        .map(|(i, x)| {
            point(
                *i,
                &[*x, 0.0],
                payload(&[("n", PayloadValue::Int(i64::try_from(*i).unwrap_or(0)))]),
            )
        })
        .collect();
    ok(s.upsert(c, pts).await, "upsert");
    let all = ok(
        s.query(c, Query::new(vec![1.0, 0.0], 1000)).await,
        "k > live",
    );
    assert_eq!(ids(&all), vec![pid(1), pid(2), pid(3)]);
    let t = Query {
        score_threshold: Some(0.3),
        ..Query::new(vec![1.0, 0.0], 10)
    };
    assert_eq!(
        ids(&ok(s.query(c, t).await, "threshold")),
        vec![pid(1), pid(2)]
    );
    let t = Query {
        score_threshold: Some(0.3),
        ..Query::new(vec![1.0, 0.0], 1)
    };
    assert_eq!(
        ids(&ok(s.query(c, t).await, "threshold after k")),
        vec![pid(1)]
    );
    let t = Query {
        score_threshold: Some(5.0),
        ..Query::new(vec![1.0, 0.0], 3)
    };
    assert!(ok(s.query(c, t).await, "threshold above all").is_empty());
    for read in [
        ReadOptions::NONE,
        ReadOptions::ALL,
        ReadOptions {
            with_payload: true,
            with_vector: false,
        },
        ReadOptions {
            with_payload: false,
            with_vector: true,
        },
    ] {
        let r = ok(
            s.query(
                c,
                Query {
                    read,
                    ..Query::new(vec![1.0, 0.0], 1)
                },
            )
            .await,
            "query flags",
        );
        assert_eq!(r[0].payload.is_some(), read.with_payload);
        assert_eq!(r[0].vector.is_some(), read.with_vector);
        if read.with_payload {
            assert_eq!(r[0].payload, Some(payload(&[("n", PayloadValue::Int(1))])));
        }
        if read.with_vector {
            assert_eq!(r[0].vector, Some(Vector(vec![1.0, 0.0])));
        }
        let g = ok(s.get(c, &[pid(2)], read).await, "get flags")
            .remove(0)
            .unwrap_or_else(|| panic!("present"));
        assert_eq!(
            (g.payload.is_some(), g.vector.is_some()),
            (read.with_payload, read.with_vector)
        );
        let p = ok(s.scroll(c, None, None, 1, read).await, "scroll flags");
        assert_eq!(
            (p.points[0].payload.is_some(), p.points[0].vector.is_some()),
            (read.with_payload, read.with_vector)
        );
    }
}

/// The 24-point fixture of VS16/VS17.
fn fixture_payload(i: u32) -> Payload {
    let mut p = Payload::new();
    match i % 6 {
        0 => p.insert("kw".into(), PayloadValue::Str("red".into())),
        1 => p.insert("kw".into(), PayloadValue::Str("green".into())),
        2 => p.insert(
            "kw".into(),
            PayloadValue::StrList(vec!["red".into(), "blue".into()]),
        ),
        3 => p.insert("kw".into(), PayloadValue::StrList(vec![])),
        4 => p.insert("kw".into(), PayloadValue::Bool(true)),
        _ => None,
    };
    let n = i64::from(i);
    match i % 5 {
        0 => p.insert("num".into(), PayloadValue::Int(n)),
        1 => p.insert("num".into(), PayloadValue::IntList(vec![n, n + 100])),
        2 => p.insert("num".into(), PayloadValue::Float(f64::from(i))),
        3 => p.insert("num".into(), PayloadValue::Null),
        _ => None,
    };
    match i % 4 {
        0 => p.insert("plain".into(), PayloadValue::Str(format!("prefix-{i}"))),
        1 => p.insert(
            "plain".into(),
            PayloadValue::StrList(vec!["pre".into(), "x".into()]),
        ),
        2 => p.insert("plain".into(), PayloadValue::Int(1)),
        _ => None,
    };
    if i < 20 {
        p.insert("flag".into(), PayloadValue::Bool(i.is_multiple_of(2)));
    }
    p
}

async fn fixture(
    s: &dyn VectorStore,
    ctx: &Ctx,
    case: &str,
) -> (CollectionName, Vec<(PointId, Payload)>) {
    let spec = CollectionSpec {
        indexed_keys: vec![
            KeyIndex {
                key: "kw".into(),
                kind: KeyIndexKind::Keyword,
            },
            KeyIndex {
                key: "num".into(),
                kind: KeyIndexKind::Integer,
            },
        ],
        ..ctx.spec(case, 0, 2, Metric::Euclidean)
    };
    create(s, &spec).await;
    let pts: Vec<Point> = (0..24u32)
        .map(|i| {
            point(
                u128::from(i) + 1,
                &[f32::from(u8::try_from(i).unwrap_or(0)), 1.0],
                fixture_payload(i),
            )
        })
        .collect();
    let truth = pts.iter().map(|p| (p.id, p.payload.clone())).collect();
    ok(s.upsert(&spec.name, pts).await, "fixture upsert");
    (spec.name, truth)
}

async fn check_filter(
    s: &dyn VectorStore,
    c: &CollectionName,
    truth: &[(PointId, Payload)],
    f: &Filter,
    what: &str,
) {
    let want: Vec<PointId> = truth
        .iter()
        .filter(|(id, p)| matches(f, p, id))
        .map(|(id, _)| *id)
        .collect();
    let q = Query {
        filter: Some(f.clone()),
        ..Query::new(vec![0.0, 0.0], 1000)
    };
    let mut got = ids(&ok(s.query(c, q).await, what));
    got.sort();
    assert_eq!(got, want, "query: {what}");
    let q = Query {
        filter: Some(f.clone()),
        exact: true,
        ..Query::new(vec![0.0, 0.0], 1000)
    };
    let mut got = ids(&ok(s.query(c, q).await, what));
    got.sort();
    assert_eq!(got, want, "exact query: {what}");
    assert_eq!(
        ok(s.count(c, Some(f)).await, what),
        u64::try_from(want.len()).unwrap_or(0),
        "count: {what}"
    );
    let mut got = rec_ids(&scroll_all(s, c, Some(f), ReadOptions::NONE).await);
    got.sort();
    assert_eq!(got, want, "scroll: {what}");
}

fn must(c: Condition) -> Filter {
    Filter {
        must: vec![c],
        ..Filter::default()
    }
}

fn eq(key: &str, v: Scalar) -> Condition {
    Condition::Eq {
        key: key.into(),
        value: v,
    }
}

/// VS16: the §7.2 truth table on a fixed 24-point fixture (missing keys, type mismatches, lists, empty lists,
/// `must_not` on a missing key); query, count and scroll agree with the expected id sets.
pub async fn vs16_filter_truth_table(s: &dyn VectorStore, ctx: &Ctx) {
    let (c, truth) = fixture(s, ctx, "vs16").await;
    let ri = |gt, gte, lt, lte| Condition::RangeI64 {
        key: "num".into(),
        gt,
        gte,
        lt,
        lte,
    };
    let mut filters: Vec<(Filter, &str)> = vec![
        (Filter::default(), "empty filter"),
        (
            must(eq("kw", Scalar::Str("red".into()))),
            "eq str incl. list element",
        ),
        (must(eq("kw", Scalar::Bool(true))), "eq bool"),
        (
            must(eq("kw", Scalar::Str(String::new()))),
            "empty list never matches",
        ),
        (must(eq("num", Scalar::Int(10))), "eq int"),
        (must(eq("num", Scalar::Int(106))), "eq int list element"),
        (must(eq("num", Scalar::Int(2))), "int never matches float"),
        (must(eq("plain", Scalar::Str("1".into()))), "type mismatch"),
        (must(eq("missing", Scalar::Int(1))), "missing key"),
        (
            must(Condition::In {
                key: "kw".into(),
                values: vec![Scalar::Str("green".into()), Scalar::Str("blue".into())],
            }),
            "in",
        ),
        (
            must(Condition::In {
                key: "num".into(),
                values: vec![Scalar::Int(0), Scalar::Str("x".into()), Scalar::Int(111)],
            }),
            "in mixed",
        ),
        (must(ri(None, Some(5), Some(15), None)), "range i64"),
        (
            must(ri(Some(5), None, Some(3), None)),
            "range lower > upper",
        ),
        (must(ri(None, None, None, Some(i64::MAX))), "range all ints"),
        (
            must(Condition::RangeF64 {
                key: "num".into(),
                gt: Some(1.5),
                gte: None,
                lt: None,
                lte: Some(12.0),
            }),
            "range f64",
        ),
        (
            Filter {
                must_not: vec![eq("flag", Scalar::Bool(true))],
                ..Filter::default()
            },
            "must_not incl. missing",
        ),
        (
            Filter {
                must_not: vec![eq("kw", Scalar::Str("red".into()))],
                ..Filter::default()
            },
            "must_not on list",
        ),
        (
            must(Condition::HasId {
                ids: vec![pid(3), pid(99)],
            }),
            "has id",
        ),
    ];
    if ctx.caps.prefix_filter {
        filters.push((
            must(Condition::Prefix {
                key: "plain".into(),
                prefix: "pre".into(),
            }),
            "prefix",
        ));
        filters.push((
            must(Condition::Prefix {
                key: "kw".into(),
                prefix: String::new(),
            }),
            "empty prefix",
        ));
        filters.push((
            must(Condition::Prefix {
                key: "kw".into(),
                prefix: "gr".into(),
            }),
            "prefix on indexed key",
        ));
    }
    if ctx.caps.null_and_has_key_exact {
        filters.push((must(Condition::IsNull { key: "num".into() }), "is null"));
        filters.push((
            must(Condition::HasKey { key: "kw".into() }),
            "has key incl. empty list",
        ));
        filters.push((
            must(Condition::HasKey { key: "num".into() }),
            "has key incl. null",
        ));
    }
    for (f, what) in &filters {
        check_filter(s, &c, &truth, f, what).await;
    }
}

/// VS17: `min_should`, nested filters, `HasId`, `Prefix` (gated) and `IsNull`/`HasKey` (gated) in combination.
pub async fn vs17_boolean_filters(s: &dyn VectorStore, ctx: &Ctx) {
    let (c, truth) = fixture(s, ctx, "vs17").await;
    let should = vec![
        eq("kw", Scalar::Str("red".into())),
        eq("flag", Scalar::Bool(true)),
        Condition::RangeI64 {
            key: "num".into(),
            gt: None,
            gte: None,
            lt: Some(10),
            lte: None,
        },
    ];
    let mut filters = vec![
        (
            Filter {
                should: should.clone(),
                ..Filter::default()
            },
            "should any",
        ),
        (
            Filter {
                should: should.clone(),
                min_should: Some(2),
                ..Filter::default()
            },
            "min_should 2",
        ),
        (
            Filter {
                should,
                min_should: Some(3),
                ..Filter::default()
            },
            "min_should all",
        ),
        (
            Filter {
                must: vec![Condition::Nested(Box::new(Filter {
                    should: vec![
                        eq("kw", Scalar::Str("green".into())),
                        eq("kw", Scalar::Str("blue".into())),
                    ],
                    ..Filter::default()
                }))],
                must_not: vec![Condition::Nested(Box::new(must(eq(
                    "flag",
                    Scalar::Bool(false),
                ))))],
                ..Filter::default()
            },
            "nested",
        ),
        (
            Filter {
                must: vec![Condition::HasId {
                    ids: vec![pid(3), pid(7), pid(8), pid(100)],
                }],
                must_not: vec![eq("flag", Scalar::Bool(true))],
                ..Filter::default()
            },
            "has id with must_not",
        ),
    ];
    if ctx.caps.prefix_filter {
        filters.push((
            Filter {
                should: vec![
                    Condition::Prefix {
                        key: "plain".into(),
                        prefix: "prefix-1".into(),
                    },
                    eq("num", Scalar::Int(5)),
                ],
                ..Filter::default()
            },
            "prefix in should",
        ));
    }
    if ctx.caps.null_and_has_key_exact {
        filters.push((
            Filter {
                must: vec![Condition::HasKey { key: "num".into() }],
                must_not: vec![Condition::IsNull { key: "num".into() }],
                ..Filter::default()
            },
            "has key but not null",
        ));
    }
    for (f, what) in &filters {
        check_filter(s, &c, &truth, f, what).await;
    }
}

/// VS18: invalid filters (each §7.3 rule) and invalid queries are rejected by query, count and scroll.
pub async fn vs18_invalid_filters_and_queries(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs18", 0, 2, Metric::Cosine);
    create(s, &spec).await;
    let c = &spec.name;
    ok(
        s.upsert(c, vec![point(1, &[1.0, 0.0], Payload::new())])
            .await,
        "upsert",
    );
    let hk = Condition::HasKey { key: "a".into() };
    let mut deep = Filter::default();
    for _ in 0..8 {
        deep = must(Condition::Nested(Box::new(deep)));
    }
    let ri = |gt, gte, lt, lte| {
        must(Condition::RangeI64 {
            key: "a".into(),
            gt,
            gte,
            lt,
            lte,
        })
    };
    let rf = |gt, gte, lt, lte| {
        must(Condition::RangeF64 {
            key: "a".into(),
            gt,
            gte,
            lt,
            lte,
        })
    };
    let bad = vec![
        deep,
        Filter {
            must: vec![hk.clone(); 257],
            ..Filter::default()
        },
        must(Condition::In {
            key: "a".into(),
            values: vec![],
        }),
        must(Condition::In {
            key: "a".into(),
            values: vec![Scalar::Int(1); 1025],
        }),
        must(Condition::HasId { ids: vec![] }),
        must(Condition::HasId {
            ids: vec![pid(1); 4097],
        }),
        Filter {
            min_should: Some(1),
            ..Filter::default()
        },
        Filter {
            should: vec![hk.clone()],
            min_should: Some(0),
            ..Filter::default()
        },
        Filter {
            should: vec![hk],
            min_should: Some(2),
            ..Filter::default()
        },
        ri(None, None, None, None),
        rf(Some(f64::NAN), None, None, None),
        rf(None, None, None, Some(f64::INFINITY)),
        ri(Some(1), Some(1), None, None),
        ri(None, None, Some(1), Some(1)),
        must(eq("bad key", Scalar::Int(1))),
        must(Condition::Prefix {
            key: "a".into(),
            prefix: "x".repeat(8193),
        }),
    ];
    let inv = |e: &NuqtaError| matches!(e, NuqtaError::InvalidFilter(_));
    for f in &bad {
        let q = Query {
            filter: Some(f.clone()),
            ..Query::new(vec![1.0, 0.0], 1)
        };
        assert_err(s.query(c, q).await, inv, "query filter");
        assert_err(s.count(c, Some(f)).await, inv, "count filter");
        assert_err(
            s.scroll(c, Some(f), None, 10, ReadOptions::NONE).await,
            inv,
            "scroll filter",
        );
    }
    let base = || Query::new(vec![1.0, 0.0], 1);
    let iq =
        |w: &'static str| move |e: &NuqtaError| matches!(e, NuqtaError::InvalidQuery(x) if *x == w);
    assert_err(s.query(c, Query { k: 0, ..base() }).await, iq("k"), "k 0");
    assert_err(
        s.query(c, Query { k: 1001, ..base() }).await,
        iq("k"),
        "k 1001",
    );
    assert_err(
        s.query(
            c,
            Query {
                ef: Some(0),
                ..base()
            },
        )
        .await,
        iq("ef"),
        "ef 0",
    );
    assert_err(
        s.query(
            c,
            Query {
                score_threshold: Some(f32::NAN),
                ..base()
            },
        )
        .await,
        iq("score_threshold"),
        "nan threshold",
    );
    assert_err(
        s.query(c, Query::new(vec![1.0], 1)).await,
        |e| matches!(e, NuqtaError::DimensionMismatch { index: 0, .. }),
        "query dim",
    );
    assert_err(
        s.query(c, Query::new(vec![f32::NAN, 0.0], 1)).await,
        |e| matches!(e, NuqtaError::NonFinite { index: 0, .. }),
        "query nan",
    );
    assert_err(
        s.query(c, Query::new(vec![0.0, 0.0], 1)).await,
        |e| matches!(e, NuqtaError::BadNorm { index: 0 }),
        "query zero",
    );
    assert_err(
        s.scroll(c, None, None, 0, ReadOptions::NONE).await,
        iq("limit"),
        "scroll limit 0",
    );
    assert_err(
        s.scroll(c, None, None, 1001, ReadOptions::NONE).await,
        iq("limit"),
        "scroll limit 1001",
    );
}

/// VS19: scroll pagination with limit 7 over 50 points and deletes between pages: each point present for the whole
/// scroll appears exactly once, in ascending order.
pub async fn vs19_scroll_pagination(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs19", 0, 2, Metric::Dot);
    create(s, &spec).await;
    let c = &spec.name;
    let all: Vec<u128> = (0..50u128).map(|i| (i * 7919) % 1009 + 1).collect();
    let pts = all
        .iter()
        .map(|&i| {
            point(
                i,
                &[1.0, 0.0],
                payload(&[("i", PayloadValue::Int(i64::try_from(i).unwrap_or(0)))]),
            )
        })
        .collect();
    ok(s.upsert(c, pts).await, "upsert");
    let mut sorted = all.clone();
    sorted.sort_unstable();
    // Delete, during the scroll, points both behind and ahead of the cursor.
    let doomed: BTreeSet<u128> = sorted.iter().copied().filter(|i| i % 3 == 0).collect();
    let mut seen: Vec<PointId> = Vec::new();
    let mut deleted_ahead: BTreeSet<PointId> = BTreeSet::new();
    let mut after = None;
    let mut pages = 0;
    loop {
        let page = ok(
            s.scroll(c, None, after, 7, ReadOptions::NONE).await,
            "scroll page",
        );
        assert!(page.points.len() <= 7);
        seen.extend(rec_ids(&page.points));
        pages += 1;
        if pages == 2 {
            let cursor = seen.last().copied();
            let del: Vec<PointId> = doomed.iter().map(|i| pid(*i)).collect();
            for id in &del {
                if cursor.is_some_and(|cur| *id > cur) {
                    deleted_ahead.insert(*id);
                }
            }
            ok(s.delete(c, &del).await, "delete between pages");
        }
        match page.next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    let unique: BTreeSet<PointId> = seen.iter().copied().collect();
    assert_eq!(unique.len(), seen.len(), "each point at most once");
    for i in &sorted {
        if !doomed.contains(i) {
            assert!(unique.contains(&pid(*i)), "survivor {i} missing");
        }
    }
    for id in &deleted_ahead {
        assert!(
            !unique.contains(id),
            "point deleted ahead of the cursor was returned"
        );
    }
    if ctx.caps.scroll_by_id {
        assert!(seen.windows(2).all(|w| w[0] < w[1]), "ascending");
    }
    // A filtered scroll pages too.
    let f = must(Condition::RangeI64 {
        key: "i".into(),
        gt: None,
        gte: Some(500),
        lt: None,
        lte: None,
    });
    let got = scroll_all(s, c, Some(&f), ReadOptions::NONE).await;
    let want: Vec<PointId> = sorted
        .iter()
        .filter(|i| **i >= 500 && !doomed.contains(i))
        .map(|i| pid(*i))
        .collect();
    let mut g = rec_ids(&got);
    g.sort();
    assert_eq!(g, want);
}

/// VS20: `get` alignment for mixed present, missing and duplicate ids.
pub async fn vs20_get_alignment(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs20", 0, 2, Metric::Dot);
    create(s, &spec).await;
    let c = &spec.name;
    ok(
        s.upsert(
            c,
            (1..=3)
                .map(|i| point(i, &[1.0, 2.0], Payload::new()))
                .collect(),
        )
        .await,
        "upsert",
    );
    let r = ok(
        s.get(
            c,
            &[pid(3), pid(9), pid(1), pid(3), pid(7)],
            ReadOptions::NONE,
        )
        .await,
        "get",
    );
    let got: Vec<Option<PointId>> = r.iter().map(|x| x.as_ref().map(|p| p.id)).collect();
    assert_eq!(
        got,
        vec![Some(pid(3)), None, Some(pid(1)), Some(pid(3)), None]
    );
}

/// VS21: 8 tasks upsert disjoint ids while 8 tasks query; the final count and `get` are correct.
pub async fn vs21_concurrency(s: &dyn VectorStore, ctx: &Ctx) {
    let spec = ctx.spec("vs21", 0, 4, Metric::Dot);
    create(s, &spec).await;
    let c = &spec.name;
    let vec_of = |i: u128| {
        let x = f32::from(u16::try_from(i).unwrap_or(0));
        [x, 1.0, -x / 2.0, 0.25]
    };
    let writers = (0..8u128).map(|w| async move {
        for b in 0..5u128 {
            let pts = (0..5u128).map(|j| {
                let i = w * 25 + b * 5 + j;
                point(i, &vec_of(i), Payload::new())
            });
            ok(s.upsert(c, pts.collect()).await, "concurrent upsert");
        }
    });
    let readers = (0..8u32).map(|r| async move {
        for _ in 0..10 {
            let res = ok(
                s.query(
                    c,
                    Query::new(
                        vec![1.0, 0.0, 0.0, f32::from(u8::try_from(r).unwrap_or(0))],
                        5,
                    ),
                )
                .await,
                "concurrent query",
            );
            assert!(res.len() <= 5);
            let n = ok(s.count(c, None).await, "concurrent count");
            assert!(n <= 200);
        }
    });
    futures::future::join(
        futures::future::join_all(writers),
        futures::future::join_all(readers),
    )
    .await;
    assert_eq!(ok(s.count(c, None).await, "final count"), 200);
    let all: Vec<PointId> = (0..200).map(pid).collect();
    for (i, rec) in ok(s.get(c, &all, ReadOptions::ALL).await, "final get")
        .into_iter()
        .enumerate()
    {
        let rec = rec.unwrap_or_else(|| panic!("point {i} missing"));
        let want = vec_of(i as u128);
        let got = rec.vector.unwrap_or_else(|| panic!("vector {i} missing")).0;
        assert_vector_close(ctx, &got, &want, "final get");
    }
}

/// VS22: seeded random op sequences against `ExactStore`: get/count/scroll identical, exact queries identical
/// within tolerance. The macro splits the 200 sequences into four tests.
pub async fn vs22_differential(s: &dyn VectorStore, ctx: &Ctx, seeds: Range<u64>) {
    let oracle = ExactStore::new();
    for seed in seeds {
        let mut g = SplitMix64::new(0xD1FF_0000 + seed);
        let metric = [Metric::Cosine, Metric::Dot, Metric::Euclidean]
            [usize::try_from(seed % 3).unwrap_or(0)];
        let mut spec = ctx.spec("vs22", u32::try_from(seed).unwrap_or(0), 3, metric);
        if seed % 2 == 0 {
            spec.indexed_keys = vec![
                KeyIndex {
                    key: "g".into(),
                    kind: KeyIndexKind::Integer,
                },
                KeyIndex {
                    key: "t".into(),
                    kind: KeyIndexKind::Keyword,
                },
            ];
        }
        create(s, &spec).await;
        create(&oracle, &spec).await;
        let c = &spec.name;
        for _ in 0..8 {
            if g.below(3) < 2 {
                let n = 1 + g.below(4);
                let mut used = BTreeSet::new();
                let mut pts = Vec::new();
                for _ in 0..n {
                    let id = u128::from(g.below(12));
                    if !used.insert(id) {
                        continue;
                    }
                    let v: Vec<f32> = (0..3).map(|_| g.next_f32() * 2.0 - 1.0 + 0.01).collect();
                    let p = payload(&[
                        (
                            "g",
                            PayloadValue::Int(i64::try_from(g.below(3)).unwrap_or(0)),
                        ),
                        (
                            "t",
                            PayloadValue::Str(if g.below(2) == 0 {
                                "a".into()
                            } else {
                                "b".into()
                            }),
                        ),
                    ]);
                    pts.push(point(id, &v, p));
                }
                ok(s.upsert(c, pts.clone()).await, "upsert");
                ok(oracle.upsert(c, pts).await, "oracle upsert");
            } else {
                let del: Vec<PointId> = (0..1 + g.below(3))
                    .map(|_| pid(u128::from(g.below(12))))
                    .collect();
                let a = ok(s.delete(c, &del).await, "delete");
                let b = ok(oracle.delete(c, &del).await, "oracle delete");
                assert_eq!(a, b, "delete count (seed {seed})");
            }
        }
        let every: Vec<PointId> = (0..12).map(pid).collect();
        let a = ok(s.get(c, &every, ReadOptions::ALL).await, "get");
        let b = ok(oracle.get(c, &every, ReadOptions::ALL).await, "oracle get");
        assert_records_close(ctx, &a, &b, &format!("get (seed {seed})"));
        let f = must(eq("g", Scalar::Int(1)));
        for filt in [None, Some(&f)] {
            assert_eq!(
                ok(s.count(c, filt).await, "count"),
                ok(oracle.count(c, filt).await, "oracle count"),
                "count (seed {seed})"
            );
            let some = |r: Vec<PointRecord>| r.into_iter().map(Some).collect::<Vec<_>>();
            assert_records_close(
                ctx,
                &some(scroll_all(s, c, filt, ReadOptions::ALL).await),
                &some(scroll_all(&oracle, c, filt, ReadOptions::ALL).await),
                &format!("scroll (seed {seed})"),
            );
            let q = Query {
                filter: filt.cloned(),
                ..exact_query(&[0.3, -0.2, 0.9], 5)
            };
            let a = ok(s.query(c, q.clone()).await, "query");
            if ctx.lossless() {
                let b = ok(oracle.query(c, q).await, "oracle query");
                assert_eq!(ids(&a), ids(&b), "query ids (seed {seed})");
                for (x, y) in a.iter().zip(&b) {
                    assert!(
                        (x.score - y.score).abs() <= ctx.caps.score_tolerance,
                        "score (seed {seed})"
                    );
                }
            } else {
                // Approximate scores (§9): each result is a matching point with its exact score within the
                // tolerance, and no point clearly better than the worst result is missing.
                let all = ok(
                    oracle.query(c, Query { k: 1000, ..q }).await,
                    "oracle query",
                );
                assert_eq!(a.len(), all.len().min(5), "query length (seed {seed})");
                let exact = |id: PointId| all.iter().find(|t| t.id == id).map(|t| t.score);
                let mut worst = f32::INFINITY;
                for p in &a {
                    let e =
                        exact(p.id).unwrap_or_else(|| panic!("query (seed {seed}): {:?}", p.id));
                    assert!(
                        (p.score - e).abs() <= ctx.score_tolerance(e),
                        "score (seed {seed}): {} vs {e}",
                        p.score
                    );
                    worst = worst.min(e);
                }
                for t in &all {
                    assert!(
                        t.score <= worst + 2.0 * ctx.score_tolerance(t.score)
                            || a.iter().any(|p| p.id == t.id),
                        "query (seed {seed}) missed {:?}",
                        t.id
                    );
                }
            }
        }
    }
}
