//! Scores, metrics and ordering (spec 02 §6).
//!
//! Externally higher is better: Cosine and Dot score `dot(q, x)`, Euclidean scores `-sqrt(Σ (q_i - x_i)²)`.
//! Internally lower is better: the "distance" is `-dot` for Cosine/Dot and squared L2 for Euclidean, converted to
//! the external score only for returned results (monotone, so order is preserved).

use std::cmp::Ordering;

use crate::kernels::{dot_f32, l2sq_f32, norm_sq_f64};
use crate::types::{Metric, PointId, ScoredPoint};

/// L2-normalises `v` in place (§6.2): `n = sqrt(Σ v_i² in f64)`, `v_i := (v_i as f64 / n) as f32`.
/// Returns `false` (and leaves `v` unchanged) when the norm is zero.
pub fn normalize(v: &mut [f32]) -> bool {
    let n = norm_sq_f64(v).sqrt();
    if n == 0.0 || !n.is_finite() {
        return false;
    }
    for x in v.iter_mut() {
        *x = crate::quant::f64_to_f32(f64::from(*x) / n);
    }
    true
}

/// The internal distance between a query and a stored f32 vector (lower is better).
#[must_use]
#[inline]
pub fn distance(metric: Metric, q: &[f32], x: &[f32]) -> f32 {
    match metric {
        Metric::Cosine | Metric::Dot => -dot_f32(q, x),
        Metric::Euclidean => l2sq_f32(q, x),
    }
}

/// The external score of an internal distance (§6.1). Squared L2 is clamped at 0 before the square root, so the
/// Euclidean score is never NaN.
#[must_use]
#[inline]
pub fn score_of(metric: Metric, distance: f32) -> f32 {
    match metric {
        Metric::Cosine | Metric::Dot => -distance,
        Metric::Euclidean => -(distance.max(0.0)).sqrt(),
    }
}

/// The external score of a stored f32 vector for a query.
#[must_use]
pub fn score(metric: Metric, q: &[f32], x: &[f32]) -> f32 {
    score_of(metric, distance(metric, q, x))
}

/// Result order (§6.4): score descending by `f32::total_cmp`, then id ascending. No epsilon.
#[must_use]
pub fn cmp_results(a_score: f32, a_id: &PointId, b_score: f32, b_id: &PointId) -> Ordering {
    b_score.total_cmp(&a_score).then_with(|| a_id.cmp(b_id))
}

/// Sorts results by §6.4, keeps the first `k`, then drops those below `threshold` (§5.1: the threshold removes
/// results from the top-k; it never causes more points to be searched).
pub fn finish_results(results: &mut Vec<ScoredPoint>, k: usize, threshold: Option<f32>) {
    results.sort_by(|a, b| cmp_results(a.score, &a.id, b.score, &b.id));
    results.truncate(k);
    if let Some(t) = threshold {
        results.retain(|r| r.score >= t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_unit_and_zero() {
        let mut v = vec![3.0f32, 4.0];
        assert!(normalize(&mut v));
        assert_eq!(v, vec![0.6, 0.8]);
        let mut z = vec![0.0f32, 0.0];
        assert!(!normalize(&mut z));
        assert_eq!(z, vec![0.0, 0.0]);
    }

    #[test]
    fn scores_per_metric() {
        let q = [1.0f32, 0.0];
        let x = [0.0f32, 1.0];
        assert_eq!(score(Metric::Dot, &q, &x), 0.0);
        assert_eq!(score(Metric::Cosine, &q, &q), 1.0);
        assert!((score(Metric::Euclidean, &q, &x) + 2.0f32.sqrt()).abs() < 1e-6);
        assert_eq!(
            score(Metric::Euclidean, &q, &q).to_bits(),
            (-0.0f32).to_bits()
        );
        assert_eq!(score_of(Metric::Euclidean, -1.0), -0.0);
        assert_eq!(distance(Metric::Dot, &[2.0], &[3.0]), -6.0);
    }

    #[test]
    fn order_is_score_desc_then_id_asc() {
        let p = |id: u128, s: f32| ScoredPoint {
            id: PointId::from_u128(id),
            score: s,
            payload: None,
            vector: None,
        };
        let mut r = vec![p(3, 0.5), p(1, 0.5), p(2, 0.9), p(4, -0.1)];
        finish_results(&mut r, 3, None);
        let ids: Vec<u128> = r.iter().map(|x| x.id.as_u128()).collect();
        assert_eq!(ids, vec![2, 1, 3]);
        let mut r = vec![p(3, 0.5), p(1, 0.5), p(2, 0.9), p(4, -0.1)];
        finish_results(&mut r, 3, Some(0.6));
        assert_eq!(r.len(), 1);
        // The threshold applies after the top-k cut.
        let mut r = vec![p(1, 0.9), p(2, 0.8), p(3, 0.7)];
        finish_results(&mut r, 1, Some(0.75));
        assert_eq!(r.len(), 1);
    }
}
