//! Scalar quantizers (spec 02 §9): F16 storage and per-vector symmetric absmax int8 codes.

use half::f16;

use crate::kernels::{dot_i8, norm_sq_f64};

/// Encodes f32 components as IEEE binary16 (round-to-nearest-even via `f16::from_f32`).
#[must_use]
pub fn encode_f16(x: &[f32]) -> Vec<f16> {
    x.iter().map(|&v| f16::from_f32(v)).collect()
}

/// Widens f16 components to f32 (the stored form of an F16 vector, §6.3).
#[must_use]
pub fn decode_f16(x: &[f16]) -> Vec<f32> {
    x.iter().map(|v| v.to_f32()).collect()
}

/// One int8-quantized vector (§9.2): codes, scale and the exact squared norm of the f32 vector.
#[derive(Debug, Clone, PartialEq)]
pub struct Int8Vector {
    /// `clamp(round(x_i / scale), -127, 127)`; all 0 when `scale = 0`.
    pub codes: Vec<i8>,
    /// `max_i |x_i| / 127`, or 0 for the zero vector.
    pub scale: f32,
    /// `Σ x_i²` of the f32 vector.
    pub norm_sq: f32,
}

/// Quantizes `x` (already normalised for Cosine) per §9.2:
///
/// ```text
/// s = max_i |x_i| / 127            (s = 0 when x = 0; then all codes are 0)
/// q_i = clamp(round(x_i / s), -127, 127) as i8      (f32::round: half away from zero)
/// ```
#[must_use]
pub fn quantize_i8(x: &[f32]) -> Int8Vector {
    let max_abs = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let scale = max_abs / 127.0;
    let codes = if scale > 0.0 {
        x.iter().map(|&v| round_clamp_i8(v / scale)).collect()
    } else {
        vec![0; x.len()]
    };
    let norm_sq = f64_to_f32(norm_sq_f64(x));
    Int8Vector {
        codes,
        scale,
        norm_sq,
    }
}

// The rounded, clamped value is an integer in [-127, 127], so the cast is exact.
#[allow(clippy::cast_possible_truncation)]
fn round_clamp_i8(v: f32) -> i8 {
    v.round().clamp(-127.0, 127.0) as i8
}

impl Int8Vector {
    /// The dequantised vector `scale * q_i` (stored form of `Int8 { rescore: false }`, §6.3).
    #[must_use]
    pub fn dequantize(&self) -> Vec<f32> {
        self.codes
            .iter()
            .map(|&q| self.scale * f32::from(q))
            .collect()
    }

    /// Approximate dot product `s_q * s_x * dot_i8(q_q, q_x)`.
    #[must_use]
    pub fn approx_dot(&self, other: &Self) -> f32 {
        let d = dot_i8(&self.codes, &other.codes);
        self.scale * other.scale * i32_to_f32(d)
    }

    /// Approximate squared L2 distance `max(0, norm_sq_q + norm_sq_x - 2 * dot)`; int8 rounding can make the raw
    /// value negative, so it is clamped before ranking and before §6.1's `-sqrt`.
    #[must_use]
    pub fn approx_l2sq(&self, other: &Self) -> f32 {
        approx_l2sq_from_parts(self.norm_sq, other.norm_sq, self.approx_dot(other))
    }
}

/// `max(0, a + b - 2 * dot)`.
#[must_use]
pub fn approx_l2sq_from_parts(norm_sq_a: f32, norm_sq_b: f32, dot: f32) -> f32 {
    let raw = norm_sq_a + norm_sq_b - 2.0 * dot;
    raw.max(0.0)
}

/// An f64 rounded to the nearest f32 (the squared norm of a validated vector is <= 1e30 < f32::MAX).
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn f64_to_f32(v: f64) -> f32 {
    v as f32
}

/// An i32 as f32 (rounded to nearest for |d| > 2^24, which only large dimensions reach; an int8 dot product is an
/// approximation already).
#[allow(clippy::cast_precision_loss)]
fn i32_to_f32(d: i32) -> f32 {
    d as f32
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::rng::SplitMix64;

    #[test]
    fn f16_roundtrip_is_nearest_even() {
        let x = [1.0f32, -0.5, 65504.0, 1e-8, 0.1];
        let h = encode_f16(&x);
        let back = decode_f16(&h);
        assert_eq!(back[0], 1.0);
        assert_eq!(back[1], -0.5);
        assert_eq!(back[2], 65504.0);
        assert!((back[4] - 0.1).abs() < 1e-4);
    }

    #[test]
    fn int8_zero_vector_has_zero_scale_and_codes() {
        let q = quantize_i8(&[0.0, 0.0, 0.0]);
        assert_eq!(q.scale, 0.0);
        assert_eq!(q.codes, vec![0, 0, 0]);
        assert_eq!(q.norm_sq, 0.0);
        assert_eq!(q.dequantize(), vec![0.0, 0.0, 0.0]);
    }

    #[test]
    fn int8_euclidean_known_answer_is_clamped() {
        // x = q = [1.0, 0.5]: s = 1/127, codes [127, 64] (63.5 rounds away from zero).
        let x = quantize_i8(&[1.0, 0.5]);
        assert_eq!(x.codes, vec![127, 64]);
        let dot = x.approx_dot(&x);
        let raw = x.norm_sq + x.norm_sq - 2.0 * dot;
        assert!((raw - (-0.0079)).abs() < 1e-4, "raw {raw}");
        let l2 = x.approx_l2sq(&x);
        assert_eq!(l2, 0.0);
        let score = -l2.sqrt();
        assert_eq!(score.to_bits(), (-0.0f32).to_bits());
    }

    #[test]
    fn rounding_and_clamping_of_codes() {
        assert_eq!(round_clamp_i8(126.5), 127);
        assert_eq!(round_clamp_i8(-126.5), -127);
        assert_eq!(round_clamp_i8(400.0), 127);
        assert_eq!(round_clamp_i8(-400.0), -127);
        assert_eq!(round_clamp_i8(-0.4), 0);
        assert_eq!(round_clamp_i8(2.5), 3);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        #[test]
        fn int8_error_bound(dim in 1usize..=64, seed in any::<u64>(), mag in 0.001f32..100.0) {
            let mut g = SplitMix64::new(seed);
            let x: Vec<f32> = (0..dim).map(|_| (g.next_f32() * 2.0 - 1.0) * mag).collect();
            let q = quantize_i8(&x);
            for (i, &xi) in x.iter().enumerate() {
                let err = (xi - q.scale * f32::from(q.codes[i])).abs();
                // |x_i - s q_i| <= s/2, plus f32 rounding of the division and product.
                prop_assert!(err <= q.scale / 2.0 + 4.0 * f32::EPSILON * xi.abs().max(q.scale * 127.0));
            }
            let deq = q.dequantize();
            prop_assert_eq!(deq.len(), dim);
        }

        #[test]
        fn int8_euclidean_scores_are_finite_and_not_positive(dim in 1usize..=32, seed in any::<u64>(), same in any::<bool>()) {
            let mut g = SplitMix64::new(seed);
            let a: Vec<f32> = (0..dim).map(|_| g.next_f32() * 2.0 - 1.0).collect();
            let b: Vec<f32> = if same { a.clone() } else { (0..dim).map(|_| g.next_f32() * 2.0 - 1.0).collect() };
            let (qa, qb) = (quantize_i8(&a), quantize_i8(&b));
            let score = -qa.approx_l2sq(&qb).sqrt();
            prop_assert!(score.is_finite());
            prop_assert!(score <= 0.0);
        }
    }
}
