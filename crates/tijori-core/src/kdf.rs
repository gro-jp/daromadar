//! Passphrase slot parameters (spec 04 §4.2): canon encoding and the bounds that are checked on the DECODED values
//! before any memory is allocated or the KDF runs.

use crate::canon::{CanonError, Reader, Writer};
use crate::error::TijoriError;

/// Argon2id parameters of one passphrase slot, salt included.
#[derive(Clone, PartialEq, Eq)]
pub struct Argon2Params {
    /// Memory cost in KiB.
    pub m_kib: u32,
    /// Passes.
    pub t_cost: u32,
    /// Lanes.
    pub p_cost: u32,
    /// Salt (32 random bytes when tijori creates a slot).
    pub salt: Vec<u8>,
}

impl std::fmt::Debug for Argon2Params {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Argon2Params {{ m_kib: {}, t_cost: {}, p_cost: {}, salt_len: {} }}",
            self.m_kib,
            self.t_cost,
            self.p_cost,
            self.salt.len()
        )
    }
}

impl Argon2Params {
    /// The defaults of spec 04 §4.2 (m = 64 MiB, t = 3, p = 4) with the given salt.
    pub fn defaults_with_salt(salt: Vec<u8>) -> Self {
        Argon2Params {
            m_kib: 65_536,
            t_cost: 3,
            p_cost: 4,
            salt,
        }
    }

    /// Canon v1: `1 "tijori.kdf.v1", 2 "argon2id", 3 0x13, 4 m_kib, 5 t_cost, 6 p_cost, 7 salt`.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new("tijori.kdf.v1");
        w.str(2, "argon2id")
            .u8(3, 0x13)
            .u32(4, self.m_kib)
            .u32(5, self.t_cost)
            .u32(6, self.p_cost)
            .bytes(7, &self.salt);
        w.into_vec()
    }

    /// Decodes slot params.
    pub(crate) fn decode(data: &[u8]) -> Result<Self, CanonError> {
        let mut r = Reader::open(data, "tijori.kdf.v1", 512)?;
        if r.str(2, 16)? != "argon2id" || r.u8(3)? != 0x13 {
            return Err(CanonError::Value);
        }
        let m_kib = r.u32(4)?;
        let t_cost = r.u32(5)?;
        let p_cost = r.u32(6)?;
        let salt = r.field(7)?.to_vec();
        r.finish()?;
        Ok(Argon2Params {
            m_kib,
            t_cost,
            p_cost,
            salt,
        })
    }
}

/// Which parameter ranges unseal and slot creation accept.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum KdfPolicy {
    /// m 32,768..=2,097,152 KiB, t 1..=20, p 1..=16, salt 16..=64 bytes.
    #[default]
    Standard,
    /// As `Standard` but m from 8 KiB, for fast tests (feature `testkit`; never in a release build).
    #[cfg(any(test, feature = "testkit"))]
    TestOnly,
}

impl KdfPolicy {
    /// Checks `p` against this policy.
    ///
    /// # Errors
    ///
    /// [`TijoriError::KdfParamsOutOfBounds`] outside the range.
    pub fn check(self, p: &Argon2Params) -> Result<(), TijoriError> {
        let m_min = match self {
            KdfPolicy::Standard => 32_768,
            #[cfg(any(test, feature = "testkit"))]
            KdfPolicy::TestOnly => 8,
        };
        let ok = (m_min..=2_097_152).contains(&p.m_kib)
            && (1..=20).contains(&p.t_cost)
            && (1..=16).contains(&p.p_cost)
            && (16..=64).contains(&p.salt.len());
        if ok {
            Ok(())
        } else {
            Err(TijoriError::KdfParamsOutOfBounds)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_roundtrip_and_bounds() {
        let p = Argon2Params::defaults_with_salt(vec![1; 32]);
        let enc = p.encode();
        assert_eq!(Argon2Params::decode(&enc).unwrap(), p);
        assert!(format!("{p:?}").contains("salt_len: 32"));
        KdfPolicy::Standard.check(&p).unwrap();
        let mut small = p.clone();
        small.m_kib = 8;
        small.p_cost = 1;
        assert!(KdfPolicy::Standard.check(&small).is_err());
        KdfPolicy::TestOnly.check(&small).unwrap();
        for f in [
            |p: &mut Argon2Params| p.m_kib = 2_097_153,
            |p: &mut Argon2Params| p.t_cost = 0,
            |p: &mut Argon2Params| p.t_cost = 21,
            |p: &mut Argon2Params| p.p_cost = 0,
            |p: &mut Argon2Params| p.p_cost = 17,
            |p: &mut Argon2Params| p.salt = vec![0; 15],
            |p: &mut Argon2Params| p.salt = vec![0; 65],
        ] {
            let mut q = p.clone();
            f(&mut q);
            assert_eq!(
                KdfPolicy::Standard.check(&q),
                Err(TijoriError::KdfParamsOutOfBounds)
            );
        }
        assert_eq!(KdfPolicy::default(), KdfPolicy::Standard);
    }

    #[test]
    fn params_decode_rejects_other_algorithms() {
        let mut w = Writer::new("tijori.kdf.v1");
        w.str(2, "scrypt").u8(3, 0x13);
        assert!(Argon2Params::decode(&w.into_vec()).is_err());
        let mut w = Writer::new("tijori.kdf.v1");
        w.str(2, "argon2id").u8(3, 0x10);
        assert!(Argon2Params::decode(&w.into_vec()).is_err());
    }
}
