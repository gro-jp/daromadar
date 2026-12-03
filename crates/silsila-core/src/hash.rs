//! A small multiply-rotate hasher (the FxHash scheme) for the arena's maps keyed by engine-generated ids and
//! positions. Maps keyed by host-supplied strings (node keys, idempotency keys) keep std's keyed SipHash, so a host
//! cannot force collisions through crafted keys.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

/// FxHash-style hasher. Not keyed: use it only for engine-generated keys.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct IdHasher {
    hash: u64,
}

impl IdHasher {
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(SEED);
    }
}

impl Hasher for IdHasher {
    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rest) = bytes.as_chunks::<8>();
        for c in chunks {
            self.add(u64::from_le_bytes(*c));
        }
        if !rest.is_empty() {
            let mut w = [0u8; 8];
            w[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(w));
        }
    }

    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }

    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }

    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }

    fn finish(&self) -> u64 {
        self.hash
    }
}

/// `HashMap` with [`IdHasher`].
pub(crate) type IdMap<K, V> = HashMap<K, V, BuildHasherDefault<IdHasher>>;
/// `HashSet` with [`IdHasher`].
pub(crate) type IdSet<K> = HashSet<K, BuildHasherDefault<IdHasher>>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::Hash;

    fn h<T: Hash>(t: &T) -> u64 {
        let mut s = IdHasher::default();
        t.hash(&mut s);
        s.finish()
    }

    #[test]
    fn distinguishes_ids_and_tails() {
        let a = uuid::Uuid::from_u128(1);
        let b = uuid::Uuid::from_u128(2);
        assert_ne!(h(&a), h(&b));
        assert_eq!(h(&a), h(&uuid::Uuid::from_u128(1)));
        assert_ne!(h(&(1usize, 2usize)), h(&(2usize, 1usize)));
        let mut s = IdHasher::default();
        s.write(&[1, 2, 3]);
        s.write_u8(4);
        s.write_u32(5);
        assert_ne!(s.finish(), 0);
        let mut m: IdMap<u64, u8> = IdMap::default();
        m.insert(7, 1);
        assert_eq!(m.get(&7), Some(&1));
        let mut set: IdSet<u64> = IdSet::default();
        assert!(set.insert(3));
    }
}
