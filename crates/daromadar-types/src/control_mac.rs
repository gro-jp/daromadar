//! Control-row MAC port: `ControlTable`, `MacStatus`, `ControlMacKey`, `mac_input` (spec 00 §15.5, spec 07 §9.5).
//!
//! Authority-bearing control rows (grants, policy versions, approval decisions, schedules, skill
//! enablement) carry a MAC so that a database writer cannot forge authority by inserting rows.
//! This module holds the one MAC port. The one production implementation is in
//! `daromadar-daemon` (HMAC-SHA256 under the vault-derived key `daromadar.control-mac/v1`);
//! engines and this crate never compute the HMAC. Every implementation MACs the bytes of
//! [`mac_input`], so they all agree on the envelope.
//!
//! ```
//! use daromadar_types::control_mac::{mac_input, ControlTable, MAC_DOMAIN};
//! let input = mac_input(ControlTable::Grants, &[0u8; 32]);
//! let decoded = daromadar_types::canon::decode(&input).unwrap();
//! assert_eq!(decoded.domain, MAC_DOMAIN);
//! assert_eq!(decoded.field(1), Some(&b"grants"[..]));
//! ```

use crate::canon;

/// Canon domain of the MAC envelope.
pub const MAC_DOMAIN: &str = "daromadar.control-mac.v1";

string_enum! {
    /// A table whose rows carry a control MAC. `as_str()` is the `Str` of MAC tag 1.
    pub enum ControlTable {
        /// `daromadar.grants`.
        Grants => "grants",
        /// `daromadar.policy_versions`.
        PolicyVersions => "policy_versions",
        /// Approval decisions (`daromadar.approvals`).
        Approvals => "approvals",
        /// `daromadar.schedules`.
        Schedules => "schedules",
        /// Skill enablement (`daromadar.skills`).
        Skills => "skills",
    }
}

/// The result of checking a row's MAC.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum MacStatus {
    /// The MAC matches; the row may be used.
    Valid,
    /// The MAC does not match; the row is never used.
    Invalid,
    /// The row has no MAC.
    Missing,
    /// The vault is sealed, so no MAC can be checked (checked before anything else).
    KeyUnavailable,
}

impl MacStatus {
    /// `true` only for [`MacStatus::Valid`].
    pub const fn is_valid(self) -> bool {
        matches!(self, MacStatus::Valid)
    }
}

/// The MAC key port, handed to stores and the runtime as `Arc<dyn ControlMacKey>`.
pub trait ControlMacKey: Send + Sync {
    /// HMAC-SHA256(K_ctl, [`mac_input`]`(table, row_digest)`). `None` while the vault is sealed.
    fn mac(&self, table: ControlTable, row_digest: &[u8; 32]) -> Option<[u8; 32]>;

    /// Constant-time comparison. `KeyUnavailable` while sealed (checked first); `Missing` when
    /// `mac` is `None`.
    fn verify(
        &self,
        table: ControlTable,
        row_digest: &[u8; 32],
        mac: Option<&[u8; 32]>,
    ) -> MacStatus;
}

/// The canon bytes the HMAC covers: domain [`MAC_DOMAIN`], tag 1 `Str` table name, tag 2
/// `Digest` row digest.
pub fn mac_input(table: ControlTable, row_digest: &[u8; 32]) -> Vec<u8> {
    // Built from canon's infallible pieces: the domain is a valid constant, the tags increase and
    // the values are short, so none of the Encoder's error cases can occur.
    let mut buf = canon::record_start(MAC_DOMAIN);
    canon::push_field(&mut buf, 1, table.as_str().as_bytes());
    canon::push_field(&mut buf, 2, row_digest);
    let mut out = Vec::with_capacity(canon::MAGIC.len() + 1 + buf.len());
    out.extend_from_slice(&canon::MAGIC);
    out.push(canon::VERSION);
    out.extend_from_slice(&buf);
    out
}

#[cfg(any(test, feature = "test-util"))]
pub use fake::FakeControlMacKey;

#[cfg(any(test, feature = "test-util"))]
mod fake {
    use super::{ControlMacKey, ControlTable, MacStatus, mac_input};
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A test double for [`ControlMacKey`]: "MAC" = SHA-256(key ‖ [`mac_input`]), plus a sealed
    /// switch. It is **not** an HMAC and is never used outside tests; it lets policy, runtime and
    /// store tests (spec 14 SEC-POL-04) forge, flip and seal without the vault.
    #[derive(Debug)]
    pub struct FakeControlMacKey {
        key: [u8; 32],
        sealed: AtomicBool,
    }

    impl FakeControlMacKey {
        /// An unsealed fake with the given key.
        pub fn new(key: [u8; 32]) -> Self {
            Self {
                key,
                sealed: AtomicBool::new(false),
            }
        }

        /// Seals (`true`) or unseals (`false`) the fake vault.
        pub fn set_sealed(&self, sealed: bool) {
            self.sealed.store(sealed, Ordering::SeqCst);
        }

        fn compute(&self, table: ControlTable, row_digest: &[u8; 32]) -> [u8; 32] {
            let mut input = self.key.to_vec();
            input.extend_from_slice(&mac_input(table, row_digest));
            crate::canon::sha256(&input)
        }
    }

    impl ControlMacKey for FakeControlMacKey {
        fn mac(&self, table: ControlTable, row_digest: &[u8; 32]) -> Option<[u8; 32]> {
            (!self.sealed.load(Ordering::SeqCst)).then(|| self.compute(table, row_digest))
        }

        fn verify(
            &self,
            table: ControlTable,
            row_digest: &[u8; 32],
            mac: Option<&[u8; 32]>,
        ) -> MacStatus {
            if self.sealed.load(Ordering::SeqCst) {
                return MacStatus::KeyUnavailable;
            }
            match mac {
                None => MacStatus::Missing,
                Some(m) if *m == self.compute(table, row_digest) => MacStatus::Valid,
                Some(_) => MacStatus::Invalid,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canon::{Encoder, Value};

    fn stored_vector() -> (Vec<u8>, String) {
        let path = format!(
            "{}/testdata/canon/control_mac.hex",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        let mut hex = String::new();
        let mut sha = String::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("# sha256 ") {
                sha = rest.trim().to_owned();
            } else if !line.starts_with('#') {
                hex.push_str(line.trim());
            }
        }
        let hex = hex.to_ascii_lowercase();
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        (bytes, sha)
    }

    fn counting_digest() -> [u8; 32] {
        std::array::from_fn(|i| u8::try_from(i).unwrap())
    }

    #[test]
    fn table_names_are_exact() {
        assert_eq!(
            ControlTable::NAMES,
            [
                "grants",
                "policy_versions",
                "approvals",
                "schedules",
                "skills"
            ]
        );
        for t in ControlTable::ALL {
            assert_eq!(t.as_str().parse::<ControlTable>().unwrap(), *t);
        }
    }

    #[test]
    fn mac_input_matches_stored_vector() {
        let (expected, sha) = stored_vector();
        let input = mac_input(ControlTable::Grants, &counting_digest());
        assert_eq!(input, expected);
        assert_eq!(crate::hex::encode(&canon::sha256(&input)), sha);
    }

    #[test]
    fn mac_input_equals_encoder_output() {
        let digest = counting_digest();
        for table in ControlTable::ALL {
            let mut e = Encoder::new(MAC_DOMAIN).unwrap();
            e.field(1, Value::Str(table.as_str()))
                .unwrap()
                .field(2, Value::Digest(&digest))
                .unwrap();
            assert_eq!(mac_input(*table, &digest), e.finish());
        }
    }

    #[test]
    fn fake_key_states() {
        let key = FakeControlMacKey::new([9; 32]);
        let digest = [1u8; 32];
        let mac = key.mac(ControlTable::Grants, &digest).unwrap();
        assert_eq!(
            key.verify(ControlTable::Grants, &digest, Some(&mac)),
            MacStatus::Valid
        );
        assert!(MacStatus::Valid.is_valid());
        // the table is bound into the MAC
        assert_eq!(
            key.verify(ControlTable::Schedules, &digest, Some(&mac)),
            MacStatus::Invalid
        );
        assert_eq!(
            key.verify(ControlTable::Grants, &[2; 32], Some(&mac)),
            MacStatus::Invalid
        );
        assert_eq!(
            key.verify(ControlTable::Grants, &digest, None),
            MacStatus::Missing
        );
        key.set_sealed(true);
        assert_eq!(key.mac(ControlTable::Grants, &digest), None);
        assert_eq!(
            key.verify(ControlTable::Grants, &digest, Some(&mac)),
            MacStatus::KeyUnavailable
        );
        assert_eq!(
            key.verify(ControlTable::Grants, &digest, None),
            MacStatus::KeyUnavailable
        );
        assert!(!MacStatus::KeyUnavailable.is_valid());
        key.set_sealed(false);
        assert_eq!(key.mac(ControlTable::Grants, &digest), Some(mac));
        let other = FakeControlMacKey::new([8; 32]);
        assert_ne!(other.mac(ControlTable::Grants, &digest), Some(mac));
    }
}
