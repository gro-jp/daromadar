//! SplitMix64 and the seeded HNSW level assignment (spec 02 §12.1). No `rand` dependency (spec 00 §11.2).

use crate::types::PointId;

/// The SplitMix64 output function applied to `x + 0x9E3779B97F4A7C15` (the standard constants
/// 0x9E3779B97F4A7C15, 0xBF58476D1CE4E5B9, 0x94D049BB133111EB, shifts 30/27/31). `splitmix64(0)` is the first
/// output of a SplitMix64 generator seeded with 0.
#[must_use]
pub const fn splitmix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A SplitMix64 generator (deterministic test data, fixture generators).
#[derive(Debug, Clone)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// A generator with the given seed.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        let out = splitmix64(self.state);
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        out
    }

    /// A uniform f64 in [0, 1) from the top 53 bits.
    pub fn next_f64(&mut self) -> f64 {
        unit_f64(self.next_u64() >> 11) - TWO_POW_M53
    }

    /// A uniform f32 in [0, 1).
    pub fn next_f32(&mut self) -> f32 {
        // The top 24 bits are exactly representable in an f32.
        let top = u32::try_from(self.next_u64() >> 40).unwrap_or(0);
        u24_to_f32(top) / 16_777_216.0
    }

    /// A uniform integer in `0..n` (`n > 0`; slight modulo bias is irrelevant for test data).
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next_u64() % n }
    }

    /// A standard normal sample (Box–Muller, one of the pair).
    pub fn next_normal(&mut self) -> f64 {
        let u1 = 1.0 - self.next_f64(); // (0, 1]
        let u2 = self.next_f64();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }
}

const TWO_POW_M53: f64 = 1.0 / 9_007_199_254_740_992.0;

/// `(top53 + 1) / 2^53`, in (0, 1], for a value below 2^53.
fn unit_f64(top53: u64) -> f64 {
    // Exact: integers below 2^53 are representable in an f64. Converted through two exact u32 halves.
    let hi = u32::try_from(top53 >> 32).unwrap_or(u32::MAX);
    let lo = u32::try_from(top53 & 0xFFFF_FFFF).unwrap_or(u32::MAX);
    (f64::from(hi) * 4_294_967_296.0 + f64::from(lo) + 1.0) * TWO_POW_M53
}

fn u24_to_f32(v: u32) -> f32 {
    // Exact for values below 2^24.
    let hi = u16::try_from(v >> 16).unwrap_or(u16::MAX);
    let lo = u16::try_from(v & 0xFFFF).unwrap_or(u16::MAX);
    f32::from(hi) * 65_536.0 + f32::from(lo)
}

/// The HNSW level of a point (spec 02 §12.1): a function of (seed, id) only, so rebuilds in any order give each
/// point the same level.
///
/// ```text
/// mL = 1 / ln(m)
/// h  = splitmix64(seed ^ splitmix64(id_hi64 ^ splitmix64(id_lo64)))
/// u  = ((h >> 11) as f64 + 1.0) / 2^53          // u in (0, 1]
/// level = min(floor(-ln(u) * mL), max_level)
/// ```
#[must_use]
pub fn level_for(seed: u64, id: PointId, m: u16, max_level: u8) -> u8 {
    let v = id.as_u128();
    let hi = u64::try_from(v >> 64).unwrap_or(0);
    let lo = u64::try_from(v & u128::from(u64::MAX)).unwrap_or(0);
    let h = splitmix64(seed ^ splitmix64(hi ^ splitmix64(lo)));
    let u = unit_f64(h >> 11);
    let ml = 1.0 / f64::from(m.max(2)).ln();
    let raw = (-u.ln() * ml).floor();
    // raw >= 0 because u <= 1; compare in f64 before converting so the cast is exact.
    let mut level = 0u8;
    while level < max_level && f64::from(level) + 1.0 <= raw {
        level += 1;
    }
    level
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitmix64_known_answers() {
        // A SplitMix64 generator seeded with 0 (Vigna's reference implementation).
        let mut g = SplitMix64::new(0);
        assert_eq!(g.next_u64(), 0xE220_A839_7B1D_CDAF);
        assert_eq!(g.next_u64(), 0x6E78_9E6A_A1B9_65F4);
        assert_eq!(g.next_u64(), 0x06C4_5D18_8009_454F);
        assert_eq!(splitmix64(0), 0xE220_A839_7B1D_CDAF);
    }

    #[test]
    fn unit_ranges() {
        let mut g = SplitMix64::new(42);
        for _ in 0..1000 {
            let f = g.next_f64();
            assert!((0.0..1.0).contains(&f));
            let s = g.next_f32();
            assert!((0.0..1.0).contains(&s));
            assert!(g.below(7) < 7);
            assert!(g.next_normal().is_finite());
        }
        assert_eq!(g.below(0), 0);
        assert!((unit_f64(0) - TWO_POW_M53).abs() < f64::EPSILON);
        assert!((unit_f64((1 << 53) - 1) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn level_distribution_matches_one_over_m() {
        let m = 16u16;
        let n = 100_000u32;
        let mut g = SplitMix64::new(0x5EED);
        let mut at_least_one = 0u32;
        let mut max_seen = 0u8;
        for _ in 0..n {
            let id = PointId::from_u128(u128::from(g.next_u64()) << 64 | u128::from(g.next_u64()));
            let l = level_for(0x6e75_7174_6100_0001, id, m, 16);
            max_seen = max_seen.max(l);
            if l >= 1 {
                at_least_one += 1;
            }
        }
        let frac = f64::from(at_least_one) / f64::from(n);
        let want = 1.0 / f64::from(m);
        assert!(
            (frac - want).abs() <= 0.1 * want,
            "fraction {frac}, want {want}"
        );
        assert!(max_seen <= 16);
    }

    #[test]
    fn level_depends_on_seed_and_id_only_and_is_capped() {
        let id = PointId::from_u128(12345);
        assert_eq!(level_for(1, id, 16, 16), level_for(1, id, 16, 16));
        // Some id among the first thousand differs between two seeds.
        assert!((0..1000u128).any(|i| {
            let id = PointId::from_u128(i);
            level_for(1, id, 4, 32) != level_for(2, id, 4, 32)
        }));
        // max_level caps; m = 4 gives high levels often enough to hit a cap of 1.
        assert!((0..1000u128).all(|i| level_for(9, PointId::from_u128(i), 4, 1) <= 1));
        assert!((0..1000u128).any(|i| level_for(9, PointId::from_u128(i), 4, 1) == 1));
    }
}
