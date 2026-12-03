//! Validation rules and limits (spec 02 §4). Every `VectorStore` implementation calls these, so all backends
//! reject the same inputs with the same variants. A batch is validated completely before anything is written.

use std::collections::BTreeSet;

use crate::codec::encode_payload;
use crate::error::NuqtaError;
use crate::filter::validate_filter;
use crate::kernels::norm_sq_f64;
use crate::score::normalize;
use crate::types::{
    CollectionSpec, IndexKind, Metric, Payload, PayloadValue, Point, PointId, Quantization, Query,
    Vector, is_valid_payload_key,
};

/// Largest batch of `upsert`, `delete` or `get` (§4).
pub const MAX_BATCH: usize = 4096;
/// Dimension range upper bound.
pub const MAX_DIMENSION: u32 = 4096;
/// Most payload keys per point.
pub const MAX_PAYLOAD_KEYS: usize = 64;
/// Longest payload string, in bytes.
pub const MAX_STRING_BYTES: usize = 8192;
/// Longest payload list.
pub const MAX_LIST_LEN: usize = 256;
/// Largest encoded payload (§10.5), in bytes.
pub const MAX_ENCODED_PAYLOAD: usize = 65_536;
/// Most indexed keys per collection.
pub const MAX_INDEXED_KEYS: usize = 16;
/// Largest squared norm of a vector.
pub const MAX_NORM_SQ: f64 = 1e30;
/// Largest `k`.
pub const MAX_K: u32 = 1000;
/// Largest `ef`.
pub const MAX_EF: u32 = 10_000;
/// Largest scroll page.
pub const MAX_SCROLL_LIMIT: u32 = 1000;
/// Largest component magnitude of a vector stored in an F16 collection (`half::f16::MAX`); a larger one would be
/// stored as ±infinity (§4, §9.1, Decision 38).
pub const F16_MAX_COMPONENT: f32 = 65_504.0;

/// Validates a spec and returns it normalised (`indexed_keys` sorted by key).
///
/// # Errors
///
/// `InvalidCollectionName` or `InvalidSpec` with the rule: `dimension`, `hnsw`, `oversampling`,
/// `indexed_keys`, `embedder`.
pub fn spec(mut s: CollectionSpec) -> Result<CollectionSpec, NuqtaError> {
    if !crate::types::is_valid_collection_name(s.name.as_str()) {
        return Err(NuqtaError::InvalidCollectionName);
    }
    if s.dimension == 0 || s.dimension > MAX_DIMENSION {
        return Err(NuqtaError::InvalidSpec("dimension"));
    }
    if let IndexKind::Hnsw(p) = s.index
        && (!(4..=64).contains(&p.m)
            || p.ef_construction < p.m
            || p.ef_construction > 2000
            || !(1..=32).contains(&p.max_level))
    {
        return Err(NuqtaError::InvalidSpec("hnsw"));
    }
    if let Quantization::Int8 { oversampling, .. } = s.quantization
        && (!oversampling.is_finite() || !(1.0..=8.0).contains(&oversampling))
    {
        return Err(NuqtaError::InvalidSpec("oversampling"));
    }
    if s.indexed_keys.len() > MAX_INDEXED_KEYS
        || s.indexed_keys.iter().any(|k| !is_valid_payload_key(&k.key))
    {
        return Err(NuqtaError::InvalidSpec("indexed_keys"));
    }
    s.indexed_keys.sort_by(|a, b| a.key.cmp(&b.key));
    if s.indexed_keys.windows(2).any(|w| w[0].key == w[1].key) {
        return Err(NuqtaError::InvalidSpec("indexed_keys"));
    }
    if let Some(e) = &s.embedder {
        let printable = e.bytes().all(|b| (0x20..=0x7E).contains(&b));
        if e.is_empty()
            || e.len() > 256
            || !printable
            || e.bytes().filter(|b| *b == b'@').count() != 1
        {
            return Err(NuqtaError::InvalidSpec("embedder"));
        }
    }
    Ok(s)
}

/// Checks a batch length: `Ok(false)` for an empty batch (a no-op), `Ok(true)` otherwise.
///
/// # Errors
///
/// `BatchTooLarge` above `max`.
pub fn batch_len(n: usize, max: usize) -> Result<bool, NuqtaError> {
    if n > max {
        return Err(NuqtaError::BatchTooLarge { got: n, max });
    }
    Ok(n > 0)
}

/// Checks one vector against the collection: length, finiteness, norm (§4).
///
/// # Errors
///
/// `DimensionMismatch`, `NonFinite` or `BadNorm`, with `index`.
pub fn vector(index: usize, v: &[f32], dimension: u32, metric: Metric) -> Result<(), NuqtaError> {
    if u32::try_from(v.len()).ok() != Some(dimension) {
        return Err(NuqtaError::DimensionMismatch {
            index,
            expected: dimension,
            got: v.len(),
        });
    }
    if let Some(pos) = v.iter().position(|x| !x.is_finite()) {
        return Err(NuqtaError::NonFinite { index, pos });
    }
    let n = norm_sq_f64(v);
    if n > MAX_NORM_SQ || (metric == Metric::Cosine && n == 0.0) {
        return Err(NuqtaError::BadNorm { index });
    }
    Ok(())
}

/// Checks one payload (§4).
///
/// # Errors
///
/// `InvalidPayload` with reason `key`, `string`, `list`, `float` or `size`.
pub fn payload(index: usize, p: &Payload) -> Result<(), NuqtaError> {
    let bad = |reason| Err(NuqtaError::InvalidPayload { index, reason });
    if p.len() > MAX_PAYLOAD_KEYS || p.keys().any(|k| !is_valid_payload_key(k)) {
        return bad("key");
    }
    for v in p.values() {
        match v {
            PayloadValue::Str(s) if s.len() > MAX_STRING_BYTES => return bad("string"),
            PayloadValue::StrList(l) if l.len() > MAX_LIST_LEN => return bad("list"),
            PayloadValue::StrList(l) if l.iter().any(|s| s.len() > MAX_STRING_BYTES) => {
                return bad("string");
            }
            PayloadValue::IntList(l) if l.len() > MAX_LIST_LEN => return bad("list"),
            PayloadValue::Float(x) if !x.is_finite() => return bad("float"),
            _ => {}
        }
    }
    if encode_payload(p).len() > MAX_ENCODED_PAYLOAD {
        return bad("size");
    }
    Ok(())
}

/// Validates an upsert batch for `spec` (batch size, then each point in order: vector, the F16 range, payload,
/// duplicate id) and returns it with Cosine vectors L2-normalised (§6.2), ready for storage.
///
/// # Errors
///
/// The first failing rule; nothing is changed.
pub fn points(
    spec: &CollectionSpec,
    mut points: Vec<Point>,
    max: usize,
) -> Result<Vec<Point>, NuqtaError> {
    batch_len(points.len(), max)?;
    let mut seen = BTreeSet::new();
    for (i, p) in points.iter().enumerate() {
        vector(i, &p.vector.0, spec.dimension, spec.metric)?;
        // Cosine vectors are stored normalised (components ≤ 1), so only Dot and Euclidean can exceed f16's range.
        if spec.quantization == Quantization::F16
            && spec.metric != Metric::Cosine
            && let Some(pos) = p.vector.0.iter().position(|x| x.abs() > F16_MAX_COMPONENT)
        {
            return Err(NuqtaError::NonFinite { index: i, pos });
        }
        payload(i, &p.payload)?;
        if !seen.insert(p.id) {
            return Err(NuqtaError::DuplicateId { index: i });
        }
    }
    if spec.metric == Metric::Cosine {
        for p in &mut points {
            normalize(&mut p.vector.0);
        }
    }
    Ok(points)
}

/// Checks a list of ids for `delete` / `get`; `Ok(false)` when empty.
///
/// # Errors
///
/// `BatchTooLarge` above `max`.
pub fn ids(ids: &[PointId], max: usize) -> Result<bool, NuqtaError> {
    batch_len(ids.len(), max)
}

/// Validates a query and returns it with the vector normalised for Cosine (§6.2).
///
/// # Errors
///
/// `InvalidQuery` (`k`, `ef`, `score_threshold`), the vector rules with index 0, or `InvalidFilter`.
pub fn query(spec: &CollectionSpec, mut q: Query) -> Result<Query, NuqtaError> {
    if q.k == 0 || q.k > MAX_K {
        return Err(NuqtaError::InvalidQuery("k"));
    }
    if q.ef.is_some_and(|e| e == 0 || e > MAX_EF) {
        return Err(NuqtaError::InvalidQuery("ef"));
    }
    if q.score_threshold.is_some_and(|t| !t.is_finite()) {
        return Err(NuqtaError::InvalidQuery("score_threshold"));
    }
    vector(0, &q.vector.0, spec.dimension, spec.metric)?;
    if let Some(f) = &q.filter {
        validate_filter(f)?;
    }
    if spec.metric == Metric::Cosine {
        normalize(&mut q.vector.0);
    }
    Ok(q)
}

/// Checks a scroll page size.
///
/// # Errors
///
/// `InvalidQuery("limit")` outside 1..=1000.
pub fn scroll_limit(limit: u32) -> Result<(), NuqtaError> {
    if limit == 0 || limit > MAX_SCROLL_LIMIT {
        return Err(NuqtaError::InvalidQuery("limit"));
    }
    Ok(())
}

/// A vector in the stored form for `metric` (normalised for Cosine). For callers that already validated it.
#[must_use]
pub fn stored_form(metric: Metric, mut v: Vector) -> Vector {
    if metric == Metric::Cosine {
        normalize(&mut v.0);
    }
    v
}

#[cfg(test)]
mod tests;
