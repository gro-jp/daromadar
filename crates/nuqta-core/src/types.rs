//! Core types (spec 02 §3).

use std::collections::BTreeMap;
use std::fmt;

use crate::error::NuqtaError;

/// External point id. Ordering = byte order of the UUID = u128 big-endian order. Text form: lowercase hyphenated.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct PointId(pub uuid::Uuid);

impl PointId {
    /// The id whose UUID is the big-endian form of `v`.
    #[must_use]
    pub const fn from_u128(v: u128) -> Self {
        Self(uuid::Uuid::from_u128(v))
    }

    /// The id as a big-endian `u128` (the order of [`PointId`]).
    #[must_use]
    pub const fn as_u128(&self) -> u128 {
        self.0.as_u128()
    }

    /// The 16 bytes of the id, big-endian.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 16] {
        self.0.as_bytes()
    }
}

impl fmt::Display for PointId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0.hyphenated(), f)
    }
}

/// Collection name: `^[a-z0-9][a-z0-9_.:-]{0,127}$` (validated by [`CollectionName::parse`]).
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "String", into = "String")]
pub struct CollectionName(String);

impl CollectionName {
    /// Validates `s` against `^[a-z0-9][a-z0-9_.:-]{0,127}$`.
    ///
    /// # Errors
    ///
    /// [`NuqtaError::InvalidCollectionName`] when `s` does not match.
    pub fn parse(s: &str) -> Result<Self, NuqtaError> {
        if is_valid_collection_name(s) {
            Ok(Self(s.to_owned()))
        } else {
            Err(NuqtaError::InvalidCollectionName)
        }
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CollectionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for CollectionName {
    type Error = NuqtaError;
    fn try_from(s: String) -> Result<Self, NuqtaError> {
        if is_valid_collection_name(&s) {
            Ok(Self(s))
        } else {
            Err(NuqtaError::InvalidCollectionName)
        }
    }
}

impl From<CollectionName> for String {
    fn from(n: CollectionName) -> Self {
        n.0
    }
}

pub(crate) fn is_valid_collection_name(s: &str) -> bool {
    let b = s.as_bytes();
    let Some((first, rest)) = b.split_first() else {
        return false;
    };
    b.len() <= 128
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && rest.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b':' | b'-')
        })
}

/// Payload key syntax: `^[A-Za-z_][A-Za-z0-9_]{0,63}$`.
#[must_use]
pub fn is_valid_payload_key(s: &str) -> bool {
    let b = s.as_bytes();
    let Some((first, rest)) = b.split_first() else {
        return false;
    };
    b.len() <= 64
        && (first.is_ascii_alphabetic() || *first == b'_')
        && rest.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

/// A dense vector. No invariant at construction; validated against a collection (§4).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Vector(pub Vec<f32>);

/// One payload value (spec 02 §3). `Float` is finite only.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum PayloadValue {
    /// JSON-style null.
    Null,
    /// A boolean.
    Bool(bool),
    /// A signed integer.
    Int(i64),
    /// A finite float.
    Float(f64),
    /// A UTF-8 string (≤ 8192 bytes).
    Str(String),
    /// A list of strings (≤ 256 elements).
    StrList(Vec<String>),
    /// A list of integers (≤ 256 elements).
    IntList(Vec<i64>),
}

/// Flat map; keys `^[A-Za-z_][A-Za-z0-9_]{0,63}$`. `BTreeMap` gives canonical key order.
pub type Payload = BTreeMap<String, PayloadValue>;

/// A point: id, vector and payload.
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    /// The id.
    pub id: PointId,
    /// The vector.
    pub vector: Vector,
    /// The payload.
    pub payload: Payload,
}

/// The scoring metric (§6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Metric {
    /// Cosine similarity over unit-normalised vectors.
    Cosine,
    /// Plain dot product.
    Dot,
    /// Negative L2 distance.
    Euclidean,
}

/// Vector storage (§9).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Quantization {
    /// f32 components.
    F32,
    /// Vectors stored only as IEEE binary16; no f32 originals are kept.
    F16,
    /// Per-vector symmetric absmax int8 codes (§9.2). `rescore = true` keeps f32 originals resident and
    /// rescoring the top ceil(k * oversampling) candidates with them. oversampling in [1.0, 8.0], default 2.0.
    Int8 {
        /// Keep f32 originals and rescore with them.
        rescore: bool,
        /// Candidate multiplier, 1.0..=8.0.
        oversampling: f32,
    },
}

/// HNSW parameters (§3, §12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HnswParams {
    /// Default 16, range 4..=64; layer-0 degree cap m0 = 2*m.
    pub m: u16,
    /// Default 200, range m..=2000.
    pub ef_construction: u16,
    /// Default 0x6e75_7174_6100_0001 ("nuqta" tag).
    pub seed: u64,
    /// Default 16, range 1..=32.
    pub max_level: u8,
}

impl Default for HnswParams {
    fn default() -> Self {
        Self {
            m: 16,
            ef_construction: 200,
            seed: 0x6e75_7174_6100_0001,
            max_level: 16,
        }
    }
}

/// Index kind of a collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum IndexKind {
    /// Full scan only.
    Exact,
    /// HNSW graph with the given parameters.
    Hnsw(HnswParams),
}

/// Kind of an in-memory payload key index (§7.4).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum KeyIndexKind {
    /// Posts `Bool`, `Str` and `StrList` values.
    Keyword,
    /// Posts `Int` and `IntList` values.
    Integer,
}

/// One indexed payload key.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyIndex {
    /// The payload key.
    pub key: String,
    /// The index kind.
    pub kind: KeyIndexKind,
}

/// A collection's fixed definition.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CollectionSpec {
    /// The name.
    pub name: CollectionName,
    /// 1..=4096, fixed per collection (no default; never assume 768).
    pub dimension: u32,
    /// The scoring metric.
    pub metric: Metric,
    /// Vector storage.
    pub quantization: Quantization,
    /// Index kind.
    pub index: IndexKind,
    /// Embedder tag `"<model_id>@<revision>"` (§20.1) or None. Part of spec equality, so a collection can never mix
    /// embedders or dimensions.
    pub embedder: Option<String>,
    /// Payload keys with in-memory posting lists (acceleration only; results identical with or without, §7.4).
    /// At most 16, unique keys, kept sorted by key.
    pub indexed_keys: Vec<KeyIndex>,
}

impl CollectionSpec {
    /// A spec with F32 storage, no embedder and no indexed keys.
    #[must_use]
    pub fn new(name: CollectionName, dimension: u32, metric: Metric, index: IndexKind) -> Self {
        Self {
            name,
            dimension,
            metric,
            quantization: Quantization::F32,
            index,
            embedder: None,
            indexed_keys: Vec::new(),
        }
    }
}

/// Log sequence number: 0 = "nothing"; the first op of a collection is 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Lsn(pub u64);

/// Result of `ensure_collection` / `create_collection`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnsureOutcome {
    /// The collection was created.
    Created,
    /// An identical collection already existed.
    Existed,
}

/// What a read returns besides the id.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadOptions {
    /// Attach the payload.
    pub with_payload: bool,
    /// Attach the stored vector (§6.3).
    pub with_vector: bool,
}

impl ReadOptions {
    /// Payload and vector.
    pub const ALL: Self = Self {
        with_payload: true,
        with_vector: true,
    };
    /// Ids only.
    pub const NONE: Self = Self {
        with_payload: false,
        with_vector: false,
    };
}

/// A point read by `get` or `scroll`.
#[derive(Debug, Clone, PartialEq)]
pub struct PointRecord {
    /// The id.
    pub id: PointId,
    /// The payload, when requested.
    pub payload: Option<Payload>,
    /// The stored vector (§6.3), when requested.
    pub vector: Option<Vector>,
}

/// A query result.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoredPoint {
    /// The id.
    pub id: PointId,
    /// The score (§6.1; higher is better, always finite).
    pub score: f32,
    /// The payload, when requested.
    pub payload: Option<Payload>,
    /// The stored vector (§6.3), when requested.
    pub vector: Option<Vector>,
}

/// A k-nearest-neighbour query.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    /// The query vector.
    pub vector: Vector,
    /// 1..=1000.
    pub k: u32,
    /// Payload filter.
    pub filter: Option<crate::filter::Filter>,
    /// HNSW beam width override, 1..=10_000; ignored by Exact.
    pub ef: Option<u32>,
    /// Keep results with score >= threshold (finite).
    pub score_threshold: Option<f32>,
    /// Force exact scan (same as `IndexKind::Exact` for this query).
    pub exact: bool,
    /// What to attach to results.
    pub read: ReadOptions,
}

impl Query {
    /// A query for the `k` nearest neighbours of `vector`, without filter or options.
    #[must_use]
    pub fn new(vector: Vec<f32>, k: u32) -> Self {
        Self {
            vector: Vector(vector),
            k,
            filter: None,
            ef: None,
            score_threshold: None,
            exact: false,
            read: ReadOptions::NONE,
        }
    }
}

/// One page of a scroll.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollPage {
    /// The points, ascending by id.
    pub points: Vec<PointRecord>,
    /// Id of the last returned point if more matching points may follow.
    pub next: Option<PointId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_names() {
        for ok in [
            "a",
            "0",
            "a_b.c:d-e",
            &"a".repeat(128),
            "daromadar.mem.ws.g1",
        ] {
            assert_eq!(
                CollectionName::parse(ok)
                    .map(|n| n.as_str().to_owned())
                    .ok()
                    .as_deref(),
                Some(ok)
            );
        }
        for bad in [
            "",
            "A",
            "_a",
            "-a",
            ".a",
            "a b",
            "aB",
            &"a".repeat(129),
            "é",
            "a/b",
        ] {
            assert!(
                matches!(
                    CollectionName::parse(bad),
                    Err(NuqtaError::InvalidCollectionName)
                ),
                "{bad}"
            );
        }
        let n = CollectionName::parse("abc").unwrap();
        assert_eq!(n.to_string(), "abc");
        assert_eq!(String::from(n.clone()), "abc");
        assert!(CollectionName::try_from("Bad".to_owned()).is_err());
        assert_eq!(
            CollectionName::try_from("ok".to_owned()).unwrap().as_str(),
            "ok"
        );
    }

    #[test]
    fn payload_keys() {
        for ok in ["a", "_", "A_9", &"k".repeat(64)] {
            assert!(is_valid_payload_key(ok), "{ok}");
        }
        for bad in ["", "9a", "a-b", "a.b", &"k".repeat(65), "ä"] {
            assert!(!is_valid_payload_key(bad), "{bad}");
        }
    }

    #[test]
    fn point_id_order_and_text() {
        let a = PointId::from_u128(1);
        let b = PointId::from_u128(1 << 64);
        assert!(a < b);
        assert_eq!(b.as_u128(), 1 << 64);
        assert_eq!(a.as_bytes()[15], 1);
        assert_eq!(a.to_string(), "00000000-0000-0000-0000-000000000001");
    }

    #[test]
    fn defaults_and_constructors() {
        let p = HnswParams::default();
        assert_eq!(
            (p.m, p.ef_construction, p.seed, p.max_level),
            (16, 200, 0x6e75_7174_6100_0001, 16)
        );
        let spec = CollectionSpec::new(
            CollectionName::parse("c").unwrap(),
            3,
            Metric::Dot,
            IndexKind::Exact,
        );
        assert_eq!(spec.quantization, Quantization::F32);
        assert!(spec.embedder.is_none() && spec.indexed_keys.is_empty());
        let q = Query::new(vec![1.0], 3);
        assert_eq!((q.k, q.exact, q.read), (3, false, ReadOptions::NONE));
        assert_eq!(
            ReadOptions::ALL,
            ReadOptions {
                with_payload: true,
                with_vector: true
            }
        );
        assert_eq!(Lsn::default(), Lsn(0));
    }
}
