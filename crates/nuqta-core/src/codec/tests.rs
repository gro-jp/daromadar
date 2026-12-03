use proptest::prelude::*;

use super::*;

fn arb_value() -> impl Strategy<Value = PayloadValue> {
    prop_oneof![
        Just(PayloadValue::Null),
        any::<bool>().prop_map(PayloadValue::Bool),
        any::<i64>().prop_map(PayloadValue::Int),
        any::<f64>()
            .prop_filter("finite", |x| x.is_finite())
            .prop_map(PayloadValue::Float),
        ".{0,12}".prop_map(PayloadValue::Str),
        proptest::collection::vec(".{0,6}", 0..4).prop_map(PayloadValue::StrList),
        proptest::collection::vec(any::<i64>(), 0..4).prop_map(PayloadValue::IntList),
    ]
}

fn arb_payload() -> impl Strategy<Value = Payload> {
    proptest::collection::btree_map("[A-Za-z_][A-Za-z0-9_]{0,8}", arb_value(), 0..6)
}

fn arb_spec() -> impl Strategy<Value = CollectionSpec> {
    (
        "[a-z0-9][a-z0-9_.:-]{0,20}",
        1u32..=4096,
        0u8..3,
        prop_oneof![
            Just(Quantization::F32),
            Just(Quantization::F16),
            (any::<bool>(), 1.0f32..=8.0).prop_map(|(rescore, oversampling)| Quantization::Int8 {
                rescore,
                oversampling
            }),
        ],
        prop_oneof![
            Just(IndexKind::Exact),
            (4u16..=64, any::<u64>(), 1u8..=32).prop_map(|(m, seed, max_level)| IndexKind::Hnsw(
                HnswParams {
                    m,
                    ef_construction: m * 3,
                    seed,
                    max_level
                }
            )),
        ],
        proptest::option::of("[ -?A-~]{0,10}@[a-f0-9]{1,8}"),
        proptest::collection::btree_map("[a-z_]{1,8}", any::<bool>(), 0..4),
    )
        .prop_map(
            |(name, dimension, metric, quantization, index, embedder, keys)| CollectionSpec {
                name: CollectionName::parse(&name).unwrap(),
                dimension,
                metric: [Metric::Cosine, Metric::Dot, Metric::Euclidean][usize::from(metric)],
                quantization,
                index,
                embedder,
                indexed_keys: keys
                    .into_iter()
                    .map(|(key, int)| KeyIndex {
                        key,
                        kind: if int {
                            KeyIndexKind::Integer
                        } else {
                            KeyIndexKind::Keyword
                        },
                    })
                    .collect(),
            },
        )
}

/// The codec properties of spec 02 §10.5, run with `$cases` cases: 128 in the fast tier, 10,000 in [`slow`].
macro_rules! codec_properties {
    ($cases:expr) => {
proptest! {
    #![proptest_config(ProptestConfig::with_cases($cases))]

    #[test]
    fn payload_roundtrip(p in arb_payload()) {
        let b = encode_payload(&p);
        prop_assert_eq!(decode_payload(&b).unwrap(), p);
    }

    #[test]
    fn spec_roundtrip(s in arb_spec()) {
        let b = encode_spec(&s);
        prop_assert_eq!(decode_spec(&b).unwrap(), s);
    }

    #[test]
    fn vector_roundtrip_bit_exact(v in proptest::collection::vec(any::<u32>(), 0..40)) {
        let v: Vec<f32> = v.into_iter().map(f32::from_bits).filter(|x| x.is_finite()).collect();
        let dim = u32::try_from(v.len()).unwrap();
        let back = decode_vector(&encode_vector(&v), dim).unwrap();
        prop_assert_eq!(back.iter().map(|x| x.to_bits()).collect::<Vec<_>>(), v.iter().map(|x| x.to_bits()).collect::<Vec<_>>());
    }

    /// Every byte string that decodes is the canonical encoding of its result.
    #[test]
    fn only_canonical_bytes_decode(p in arb_payload(), s in arb_spec(), flips in proptest::collection::vec((any::<usize>(), any::<u8>()), 1..4), cut in any::<usize>()) {
        for (is_payload, orig) in [(true, encode_payload(&p)), (false, encode_spec(&s))] {
            let decodes = |b: &[u8]| if is_payload { decode_payload(b).is_ok() } else { decode_spec(b).is_ok() };
            let mut b = orig.clone();
            for (i, x) in &flips {
                let n = b.len();
                b[i % n] ^= x;
            }
            if let Ok(d) = decode_payload(&b) {
                prop_assert_eq!(encode_payload(&d), b.clone());
            }
            if let Ok(d) = decode_spec(&b) {
                prop_assert_eq!(encode_spec(&d), b.clone());
            }
            // Truncation and trailing bytes are always rejected.
            prop_assert!(!decodes(&orig[..cut % orig.len()]));
            let mut long = orig.clone();
            long.push(0);
            prop_assert!(!decodes(&long));
        }
    }
}
    };
}

codec_properties!(128);

/// Slow tier (spec 02 §Tests): the codec properties with 10,000 cases each.
mod slow {
    use super::*;

    codec_properties!(10_000);
}

fn corrupt(r: Result<impl std::fmt::Debug, NuqtaError>, why: &str) {
    match r {
        Err(NuqtaError::Corrupt(w)) => assert_eq!(w, why),
        other => panic!("expected Corrupt({why}), got {other:?}"),
    }
}

#[test]
fn payload_rejections() {
    corrupt(decode_payload(&[2, 0, 0]), "payload version");
    corrupt(decode_payload(&[1, 0, 0, 9]), "trailing bytes");
    corrupt(decode_payload(&[1, 1]), "truncated");
    // key "a", tag 9
    corrupt(decode_payload(&[1, 1, 0, 1, 0, b'a', 9]), "payload tag");
    // bool byte 2
    corrupt(decode_payload(&[1, 1, 0, 1, 0, b'a', 1, 2]), "bool");
    // invalid UTF-8 key
    corrupt(decode_payload(&[1, 1, 0, 1, 0, 0xFF, 0]), "utf8");
    // keys out of order: "b" then "a"
    corrupt(
        decode_payload(&[1, 2, 0, 1, 0, b'b', 0, 1, 0, b'a', 0]),
        "key order",
    );
    // duplicate key
    corrupt(
        decode_payload(&[1, 2, 0, 1, 0, b'a', 0, 1, 0, b'a', 0]),
        "key order",
    );
    // NaN float
    let mut b = vec![1, 1, 0, 1, 0, b'a', 3];
    b.extend_from_slice(&f64::NAN.to_le_bytes());
    corrupt(decode_payload(&b), "float");
}

#[test]
fn vector_and_spec_rejections() {
    corrupt(decode_vector(&[0; 7], 2), "vector length");
    corrupt(decode_vector(&f32::INFINITY.to_le_bytes(), 1), "float");
    let s = CollectionSpec::new(
        CollectionName::parse("c").unwrap(),
        3,
        Metric::Dot,
        IndexKind::Exact,
    );
    let b = encode_spec(&s);
    let at = |i: usize, v: u8| {
        let mut x = b.clone();
        x[i] = v;
        x
    };
    corrupt(decode_spec(&at(0, 2)), "spec version");
    corrupt(decode_spec(&at(3, b'C')), "name");
    corrupt(decode_spec(&at(8, 3)), "metric");
    corrupt(decode_spec(&at(9, 3)), "quantization");
    corrupt(decode_spec(&at(10, 2)), "index");
    corrupt(decode_spec(&at(11, 2)), "bool");
    let mut q = CollectionSpec {
        quantization: Quantization::Int8 {
            rescore: true,
            oversampling: 2.0,
        },
        ..s.clone()
    };
    let mut qb = encode_spec(&q);
    qb[11..15].copy_from_slice(&f32::NAN.to_le_bytes());
    corrupt(decode_spec(&qb), "float");
    q.indexed_keys = vec![
        KeyIndex {
            key: "b".into(),
            kind: KeyIndexKind::Keyword,
        },
        KeyIndex {
            key: "a".into(),
            kind: KeyIndexKind::Integer,
        },
    ];
    corrupt(decode_spec(&encode_spec(&q)), "key order");
    q.indexed_keys = vec![KeyIndex {
        key: "a".into(),
        kind: KeyIndexKind::Keyword,
    }];
    let mut kb = encode_spec(&q);
    let last = kb.len() - 1;
    kb[last] = 7;
    corrupt(decode_spec(&kb), "key kind");
}

#[test]
fn writer_and_reader_helpers() {
    let mut w = Writer::new();
    assert!(w.is_empty());
    w.u64(7);
    w.f32(1.5);
    w.len16(70_000);
    w.len32(3);
    assert_eq!(w.len(), 8 + 4 + 2 + 4);
    let b = w.into_bytes();
    let mut r = Reader::new(&b);
    assert_eq!(r.u64().unwrap(), 7);
    assert_eq!(r.f32().unwrap(), 1.5);
    assert_eq!(r.u16().unwrap(), u16::MAX);
    assert_eq!(r.u32().unwrap(), 3);
    assert!(r.finish().is_ok());
    assert!(r.take(1).is_err());
}
