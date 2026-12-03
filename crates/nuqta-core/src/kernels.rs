//! Distance kernels (spec 02 §8). Safe Rust only, no runtime CPU dispatch, no `mul_add`, no `algebraic_*`.
//!
//! f32 kernels use 8 independent accumulators over 8-element chunks (`acc[j] += a[8c+j] * b[8c+j]`, separate
//! multiply and add), then the fixed reduction `((acc0+acc1)+(acc2+acc3))+((acc4+acc5)+(acc6+acc7))`, then the
//! remainder added sequentially. The result is deterministic for a given build. With feature `simd-wide` the same
//! lane structure runs on `wide::f32x8` and is bit-identical to the scalar path.
//!
//! All kernels take slices of equal length; a longer slice is cut to the shorter one's length.

use half::f16;

/// Whether this build runs the `wide::f32x8` kernels (feature `simd-wide`). Snapshots record it as bit 0 of their
/// informational `kernel_flags` byte (§15).
pub const SIMD_WIDE: bool = cfg!(feature = "simd-wide");

#[inline]
fn reduce8(acc: [f32; 8]) -> f32 {
    ((acc[0] + acc[1]) + (acc[2] + acc[3])) + ((acc[4] + acc[5]) + (acc[6] + acc[7]))
}

/// The scalar kernels (always compiled; the public functions use them unless `simd-wide` is on).
pub mod scalar {
    use super::reduce8;

    /// Dot product.
    #[must_use]
    pub fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len());
        let (a, b) = (&a[..n], &b[..n]);
        let mut acc = [0.0f32; 8];
        let (ca, ra) = a.as_chunks::<8>();
        let (cb, rb) = b.as_chunks::<8>();
        for (x, y) in ca.iter().zip(cb) {
            for j in 0..8 {
                let p = x[j] * y[j];
                acc[j] += p;
            }
        }
        let mut sum = reduce8(acc);
        for (x, y) in ra.iter().zip(rb) {
            let p = x * y;
            sum += p;
        }
        sum
    }

    /// Squared Euclidean distance.
    #[must_use]
    pub fn l2sq_f32(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len());
        let (a, b) = (&a[..n], &b[..n]);
        let mut acc = [0.0f32; 8];
        let (ca, ra) = a.as_chunks::<8>();
        let (cb, rb) = b.as_chunks::<8>();
        for (x, y) in ca.iter().zip(cb) {
            for j in 0..8 {
                let d = x[j] - y[j];
                let p = d * d;
                acc[j] += p;
            }
        }
        let mut sum = reduce8(acc);
        for (x, y) in ra.iter().zip(rb) {
            let d = x - y;
            let p = d * d;
            sum += p;
        }
        sum
    }
}

#[cfg(feature = "simd-wide")]
mod wide_impl {
    use wide::f32x8;

    use super::reduce8;

    #[inline]
    fn load(s: &[f32; 8]) -> f32x8 {
        f32x8::new(*s)
    }

    pub(super) fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len());
        let (a, b) = (&a[..n], &b[..n]);
        let mut acc = f32x8::splat(0.0);
        let (ca, ra) = a.as_chunks::<8>();
        let (cb, rb) = b.as_chunks::<8>();
        for (x, y) in ca.iter().zip(cb) {
            let p = load(x) * load(y);
            acc += p;
        }
        let mut sum = reduce8(acc.to_array());
        for (x, y) in ra.iter().zip(rb) {
            let p = x * y;
            sum += p;
        }
        sum
    }

    pub(super) fn l2sq_f32(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len());
        let (a, b) = (&a[..n], &b[..n]);
        let mut acc = f32x8::splat(0.0);
        let (ca, ra) = a.as_chunks::<8>();
        let (cb, rb) = b.as_chunks::<8>();
        for (x, y) in ca.iter().zip(cb) {
            let d = load(x) - load(y);
            let p = d * d;
            acc += p;
        }
        let mut sum = reduce8(acc.to_array());
        for (x, y) in ra.iter().zip(rb) {
            let d = x - y;
            let p = d * d;
            sum += p;
        }
        sum
    }
}

/// Dot product of two f32 slices.
#[must_use]
#[inline]
pub fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
    #[cfg(feature = "simd-wide")]
    {
        wide_impl::dot_f32(a, b)
    }
    #[cfg(not(feature = "simd-wide"))]
    {
        scalar::dot_f32(a, b)
    }
}

/// Squared Euclidean distance of two f32 slices.
#[must_use]
#[inline]
pub fn l2sq_f32(a: &[f32], b: &[f32]) -> f32 {
    #[cfg(feature = "simd-wide")]
    {
        wide_impl::l2sq_f32(a, b)
    }
    #[cfg(not(feature = "simd-wide"))]
    {
        scalar::l2sq_f32(a, b)
    }
}

/// Dot product of stored f16 components (each widened with `f16::to_f32`) and an f32 query.
#[must_use]
pub fn dot_f16_f32(stored: &[f16], q: &[f32]) -> f32 {
    let n = stored.len().min(q.len());
    let (a, b) = (&stored[..n], &q[..n]);
    let mut acc = [0.0f32; 8];
    let (ca, ra) = a.as_chunks::<8>();
    let (cb, rb) = b.as_chunks::<8>();
    for (x, y) in ca.iter().zip(cb) {
        for j in 0..8 {
            let p = x[j].to_f32() * y[j];
            acc[j] += p;
        }
    }
    let mut sum = reduce8(acc);
    for (x, y) in ra.iter().zip(rb) {
        let p = x.to_f32() * y;
        sum += p;
    }
    sum
}

/// Squared Euclidean distance of stored f16 components and an f32 query.
#[must_use]
pub fn l2sq_f16_f32(stored: &[f16], q: &[f32]) -> f32 {
    let n = stored.len().min(q.len());
    let (a, b) = (&stored[..n], &q[..n]);
    let mut acc = [0.0f32; 8];
    let (ca, ra) = a.as_chunks::<8>();
    let (cb, rb) = b.as_chunks::<8>();
    for (x, y) in ca.iter().zip(cb) {
        for j in 0..8 {
            let d = x[j].to_f32() - y[j];
            let p = d * d;
            acc[j] += p;
        }
    }
    let mut sum = reduce8(acc);
    for (x, y) in ra.iter().zip(rb) {
        let d = x.to_f32() - y;
        let p = d * d;
        sum += p;
    }
    sum
}

/// Dot product of int8 codes, widened to i32 (`|sum| <= 4096*127*127 < 2^31` for dimension ≤ 4096).
#[must_use]
pub fn dot_i8(a: &[i8], b: &[i8]) -> i32 {
    a.iter()
        .zip(b)
        .map(|(&x, &y)| i32::from(x) * i32::from(y))
        .sum()
}

/// Squared norm computed in f64 (validation and normalisation only).
#[must_use]
pub fn norm_sq_f64(a: &[f32]) -> f64 {
    a.iter().map(|&x| f64::from(x) * f64::from(x)).sum()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn ref_dot(a: &[f32], b: &[f32]) -> f64 {
        a.iter()
            .zip(b)
            .map(|(&x, &y)| f64::from(x) * f64::from(y))
            .sum()
    }
    fn ref_l2(a: &[f32], b: &[f32]) -> f64 {
        a.iter()
            .zip(b)
            .map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2))
            .sum()
    }
    fn close(got: f32, want: f64, scale: f64) -> bool {
        (f64::from(got) - want).abs() <= 1e-5 * scale.max(1e-6)
    }
    fn abs_scale(a: &[f32], b: &[f32]) -> f64 {
        a.iter()
            .zip(b)
            .map(|(&x, &y)| (f64::from(x) * f64::from(y)).abs())
            .sum()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn f32_kernels_match_f64_reference(len in 0usize..=17, seed in any::<u64>()) {
            let mut rng = crate::rng::SplitMix64::new(seed);
            let a: Vec<f32> = (0..len).map(|_| rng.next_f32() * 4.0 - 2.0).collect();
            let b: Vec<f32> = (0..len).map(|_| rng.next_f32() * 4.0 - 2.0).collect();
            prop_assert!(close(dot_f32(&a, &b), ref_dot(&a, &b), abs_scale(&a, &b)));
            prop_assert!(close(scalar::dot_f32(&a, &b), ref_dot(&a, &b), abs_scale(&a, &b)));
            let l2 = ref_l2(&a, &b);
            prop_assert!(close(l2sq_f32(&a, &b), l2, l2));
            prop_assert!(close(scalar::l2sq_f32(&a, &b), l2, l2));
            let h: Vec<f16> = a.iter().map(|&x| f16::from_f32(x)).collect();
            let w: Vec<f32> = h.iter().map(|x| x.to_f32()).collect();
            prop_assert!(close(dot_f16_f32(&h, &b), ref_dot(&w, &b), abs_scale(&w, &b)));
            let l2h = ref_l2(&w, &b);
            prop_assert!(close(l2sq_f16_f32(&h, &b), l2h, l2h));
        }

        #[test]
        fn longer_inputs_match_reference(len in 18usize..=300, seed in any::<u64>()) {
            let mut rng = crate::rng::SplitMix64::new(seed);
            let a: Vec<f32> = (0..len).map(|_| rng.next_f32() - 0.5).collect();
            let b: Vec<f32> = (0..len).map(|_| rng.next_f32() - 0.5).collect();
            prop_assert!(close(dot_f32(&a, &b), ref_dot(&a, &b), abs_scale(&a, &b)));
            let l2 = ref_l2(&a, &b);
            prop_assert!(close(l2sq_f32(&a, &b), l2, l2));
        }
    }

    #[test]
    fn i8_and_norm() {
        assert_eq!(dot_i8(&[127, -127, 3], &[127, -127, -2]), 127 * 127 * 2 - 6);
        assert_eq!(dot_i8(&[], &[]), 0);
        let big = vec![-127i8; 4096];
        assert_eq!(dot_i8(&big, &big), 4096 * 127 * 127);
        assert!((norm_sq_f64(&[3.0, 4.0]) - 25.0).abs() < f64::EPSILON);
    }

    #[test]
    fn mismatched_lengths_use_the_shorter() {
        assert!((dot_f32(&[1.0, 2.0, 3.0], &[1.0, 1.0]) - 3.0).abs() < f32::EPSILON);
        assert!((l2sq_f32(&[1.0, 2.0, 3.0], &[1.0, 1.0]) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn kernels_are_reproducible_bit_for_bit() {
        let mut rng = crate::rng::SplitMix64::new(7);
        let a: Vec<f32> = (0..133).map(|_| rng.next_f32()).collect();
        let b: Vec<f32> = (0..133).map(|_| rng.next_f32()).collect();
        assert_eq!(dot_f32(&a, &b).to_bits(), dot_f32(&a, &b).to_bits());
        assert_eq!(l2sq_f32(&a, &b).to_bits(), l2sq_f32(&a, &b).to_bits());
    }

    #[cfg(feature = "simd-wide")]
    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        #[test]
        fn simd_wide_is_bit_identical_to_scalar(len in 0usize..=70, seed in any::<u64>()) {
            let mut rng = crate::rng::SplitMix64::new(seed);
            let a: Vec<f32> = (0..len).map(|_| rng.next_f32() * 8.0 - 4.0).collect();
            let b: Vec<f32> = (0..len).map(|_| rng.next_f32() * 8.0 - 4.0).collect();
            prop_assert_eq!(wide_impl::dot_f32(&a, &b).to_bits(), scalar::dot_f32(&a, &b).to_bits());
            prop_assert_eq!(wide_impl::l2sq_f32(&a, &b).to_bits(), scalar::l2sq_f32(&a, &b).to_bits());
        }
    }
}
