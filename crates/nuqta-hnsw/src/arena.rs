//! Flat, slot-major vector storage per quantization (spec 02 §9, §11 `VectorArena`) and the distances over it
//! (§12.2): construction and exact scan use the highest-fidelity representation present ("fine"), graph traversal
//! uses f32/f16 values or int8 codes ("trav").
//!
//! | quantization | arrays present | fine | trav |
//! |---|---|---|---|
//! | F32 | f32 | f32 | f32 |
//! | F16 | f16 | f16 widened | f16 widened |
//! | Int8 rescore | f32, i8, scale, norm_sq | f32 | int8 |
//! | Int8 no rescore | i8, scale, norm_sq | int8 | int8 |

use half::f16;
use nuqta_core::kernels::{dot_f16_f32, dot_i8, l2sq_f16_f32};
use nuqta_core::quant::{Int8Vector, approx_l2sq_from_parts, quantize_i8};
use nuqta_core::score::distance;
use nuqta_core::{Metric, Quantization};

/// A prepared query (or a slot's vector used as one during construction).
#[derive(Debug, Clone)]
pub(crate) struct Probe {
    /// The f32 form (stored form for slots; the normalised query for queries).
    pub(crate) f32: Vec<f32>,
    /// The int8 form, for Int8 collections.
    pub(crate) i8: Option<Int8Vector>,
}

#[derive(Debug, Clone)]
pub(crate) struct VectorArena {
    pub(crate) dim: usize,
    pub(crate) metric: Metric,
    pub(crate) quant: Quantization,
    pub(crate) f32: Option<Vec<f32>>,
    pub(crate) f16: Option<Vec<f16>>,
    pub(crate) i8: Option<Vec<i8>>,
    pub(crate) scale: Option<Vec<f32>>,
    pub(crate) norm_sq: Option<Vec<f32>>,
}

/// The arrays a quantization keeps: (f32, f16, int8 codes with scale and norm).
pub(crate) fn layout(q: Quantization) -> (bool, bool, bool) {
    match q {
        Quantization::F32 => (true, false, false),
        Quantization::F16 => (false, true, false),
        Quantization::Int8 { rescore, .. } => (rescore, false, true),
    }
}

impl VectorArena {
    pub(crate) fn new(dim: usize, metric: Metric, quant: Quantization) -> Self {
        let (f, h, q) = layout(quant);
        Self {
            dim,
            metric,
            quant,
            f32: f.then(Vec::new),
            f16: h.then(Vec::new),
            i8: q.then(Vec::new),
            scale: q.then(Vec::new),
            norm_sq: q.then(Vec::new),
        }
    }

    fn row<'a, T>(&self, a: &'a [T], slot: u32) -> &'a [T] {
        let s = usize::try_from(slot).unwrap_or(usize::MAX);
        &a[s * self.dim..(s + 1) * self.dim]
    }

    fn at<T: Copy>(a: &[T], slot: u32) -> T {
        a[usize::try_from(slot).unwrap_or(usize::MAX)]
    }

    /// Appends a vector given in stored f32 form (§6.2).
    pub(crate) fn push(&mut self, v: &[f32]) {
        if let Some(a) = &mut self.f32 {
            a.extend_from_slice(v);
        }
        if let Some(a) = &mut self.f16 {
            a.extend(v.iter().map(|x| f16::from_f32(*x)));
        }
        if let (Some(c), Some(s), Some(n)) = (&mut self.i8, &mut self.scale, &mut self.norm_sq) {
            let q = quantize_i8(v);
            c.extend_from_slice(&q.codes);
            s.push(q.scale);
            n.push(q.norm_sq);
        }
    }

    /// Appends slot `slot` of `other` (same layout) unchanged.
    pub(crate) fn push_from(&mut self, other: &Self, slot: u32) {
        if let (Some(a), Some(b)) = (&mut self.f32, &other.f32) {
            a.extend_from_slice(other.row(b, slot));
        }
        if let (Some(a), Some(b)) = (&mut self.f16, &other.f16) {
            a.extend_from_slice(other.row(b, slot));
        }
        if let (Some(a), Some(b)) = (&mut self.i8, &other.i8) {
            a.extend_from_slice(other.row(b, slot));
        }
        if let (Some(a), Some(b)) = (&mut self.scale, &other.scale) {
            a.push(Self::at(b, slot));
        }
        if let (Some(a), Some(b)) = (&mut self.norm_sq, &other.norm_sq) {
            a.push(Self::at(b, slot));
        }
    }

    fn int8_of(&self, slot: u32) -> Option<Int8Vector> {
        match (&self.i8, &self.scale, &self.norm_sq) {
            (Some(c), Some(s), Some(n)) => Some(Int8Vector {
                codes: self.row(c, slot).to_vec(),
                scale: Self::at(s, slot),
                norm_sq: Self::at(n, slot),
            }),
            _ => None,
        }
    }

    /// The stored form returned by `get`/`scroll`/`with_vector` (§6.3).
    pub(crate) fn stored(&self, slot: u32) -> Vec<f32> {
        if let Some(a) = &self.f32 {
            return self.row(a, slot).to_vec();
        }
        if let Some(a) = &self.f16 {
            return self.row(a, slot).iter().map(|x| x.to_f32()).collect();
        }
        self.int8_of(slot)
            .map(|q| q.dequantize())
            .unwrap_or_default()
    }

    /// Whether `v` (stored f32 form) has a bit-identical stored representation to `slot`'s. For Int8 without
    /// originals that includes `norm_sq` (the f32 vector's, used by Euclidean distances, §9.2): two vectors with the
    /// same codes and scale but different norms are different, or a rebuild from the log would not reproduce the
    /// live index.
    pub(crate) fn same_stored(&self, slot: u32, v: &[f32]) -> bool {
        if let Some(a) = &self.f32 {
            return self
                .row(a, slot)
                .iter()
                .zip(v)
                .all(|(x, y)| x.to_bits() == y.to_bits());
        }
        if let Some(a) = &self.f16 {
            return self
                .row(a, slot)
                .iter()
                .zip(v)
                .all(|(x, y)| x.to_bits() == f16::from_f32(*y).to_bits());
        }
        match self.int8_of(slot) {
            Some(q) => {
                let n = quantize_i8(v);
                q.codes == n.codes
                    && q.scale.to_bits() == n.scale.to_bits()
                    && q.norm_sq.to_bits() == n.norm_sq.to_bits()
            }
            None => false,
        }
    }

    /// A query probe for a vector in stored f32 form.
    pub(crate) fn probe(&self, v: &[f32]) -> Probe {
        Probe {
            f32: v.to_vec(),
            i8: self.i8.is_some().then(|| quantize_i8(v)),
        }
    }

    /// A slot's own vector as a probe, from its highest-fidelity representation (construction, §9.3).
    pub(crate) fn probe_slot(&self, slot: u32) -> Probe {
        Probe {
            f32: self.stored(slot),
            i8: self.int8_of(slot),
        }
    }

    fn int8_distance(&self, q: &Int8Vector, slot: u32) -> f32 {
        let (Some(c), Some(s), Some(n)) = (&self.i8, &self.scale, &self.norm_sq) else {
            return f32::INFINITY;
        };
        let codes = self.row(c, slot);
        #[allow(clippy::cast_precision_loss)]
        // an int8 dot product is an approximation already (§9.2)
        let dot = q.scale * Self::at(s, slot) * dot_i8(&q.codes, codes) as f32;
        match self.metric {
            Metric::Cosine | Metric::Dot => -dot,
            Metric::Euclidean => approx_l2sq_from_parts(q.norm_sq, Self::at(n, slot), dot),
        }
    }

    fn float_distance(&self, q: &[f32], slot: u32) -> Option<f32> {
        if let Some(a) = &self.f32 {
            return Some(distance(self.metric, q, self.row(a, slot)));
        }
        if let Some(a) = &self.f16 {
            let r = self.row(a, slot);
            return Some(match self.metric {
                Metric::Cosine | Metric::Dot => -dot_f16_f32(r, q),
                Metric::Euclidean => l2sq_f16_f32(r, q),
            });
        }
        None
    }

    /// Highest-fidelity internal distance (construction, exact scan, rescoring). Lower is better.
    pub(crate) fn fine(&self, p: &Probe, slot: u32) -> f32 {
        if let Some(d) = self.float_distance(&p.f32, slot) {
            return d;
        }
        p.i8.as_ref()
            .map_or(f32::INFINITY, |q| self.int8_distance(q, slot))
    }

    /// Traversal distance (graph search at query time).
    pub(crate) fn trav(&self, p: &Probe, slot: u32) -> f32 {
        match (&p.i8, self.i8.is_some()) {
            (Some(q), true) => self.int8_distance(q, slot),
            _ => self.fine(p, slot),
        }
    }

    /// Whether query-time scores are rescored with f32 originals (Int8 with rescore).
    pub(crate) fn rescores(&self) -> bool {
        matches!(self.quant, Quantization::Int8 { rescore: true, .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_and_stored_forms() {
        let v = [0.5f32, -0.25, 1.0];
        for q in [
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
            let mut a = VectorArena::new(3, Metric::Dot, q);
            a.push(&v);
            a.push(&[1.0, 1.0, 1.0]);
            let s = a.stored(0);
            for (x, y) in s.iter().zip(&v) {
                assert!((x - y).abs() <= 1.0 / 254.0 + 1e-6, "{q:?}");
            }
            assert!(a.same_stored(0, &v), "{q:?}");
            assert!(!a.same_stored(0, &[0.5, -0.25, 0.0]), "{q:?}");
            let p = a.probe(&[1.0, 0.0, 0.0]);
            assert!((a.fine(&p, 0) + 0.5).abs() < 0.01, "{q:?}");
            assert!((a.trav(&p, 0) + 0.5).abs() < 0.01, "{q:?}");
            let ps = a.probe_slot(1);
            assert!((a.fine(&ps, 1) + 3.0).abs() < 0.05, "{q:?}");
            let mut b = VectorArena::new(3, Metric::Dot, q);
            b.push_from(&a, 1);
            assert_eq!(b.stored(0), a.stored(1));
            assert_eq!(
                a.rescores(),
                matches!(q, Quantization::Int8 { rescore: true, .. })
            );
        }
    }

    #[test]
    fn int8_without_originals_compares_the_norm() {
        // Same codes and scale (1/127; [127, 64]), different f32 norms.
        let q = Quantization::Int8 {
            rescore: false,
            oversampling: 2.0,
        };
        let mut a = VectorArena::new(2, Metric::Euclidean, q);
        a.push(&[1.0, 0.5]);
        let other = quantize_i8(&[1.0, 0.501]);
        let own = quantize_i8(&[1.0, 0.5]);
        assert_eq!((other.codes, other.scale), (own.codes, own.scale));
        assert!(a.same_stored(0, &[1.0, 0.5]));
        assert!(!a.same_stored(0, &[1.0, 0.501]));
    }

    #[test]
    fn euclidean_distances() {
        for q in [
            Quantization::F32,
            Quantization::F16,
            Quantization::Int8 {
                rescore: false,
                oversampling: 1.0,
            },
        ] {
            let mut a = VectorArena::new(2, Metric::Euclidean, q);
            a.push(&[3.0, 4.0]);
            let p = a.probe(&[0.0, 0.0]);
            assert!((a.fine(&p, 0) - 25.0).abs() < 0.5, "{q:?}");
            // The int8 approximation is clamped at 0 for identical vectors.
            let same = a.probe_slot(0);
            assert!(a.trav(&same, 0) >= 0.0);
        }
    }
}
