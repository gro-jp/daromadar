//! Checkpoint data and the checkpoint `digest` encoding (spec 08 §7.1).
//!
//! The digest covers the anchored entry and the previous checkpoint's digest, never the signature or the key, so
//! checkpoints form their own hash chain that stays stable when a checkpoint is signed after it was written
//! (spec 08 §7.5). Until `m4-telemetry` every checkpoint is unsigned; [`CheckpointSig`] is stored data only and the
//! signed-message encoding arrives with signing.

use daromadar_types::WorkspaceId;
use daromadar_types::canon::{self, CanonError, Canonical, Encoder, Value};
use uuid::Uuid;

/// The canon domain of the checkpoint digest (spec 08 §5.1).
pub const CHECKPOINT_DOMAIN: &str = "daromadar.audit.checkpoint.v1";

/// One checkpoint of a workspace chain (spec 08 §7.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub chain_id: Uuid,
    pub workspace_id: WorkspaceId,
    /// 1, 2, 3 … per chain.
    pub checkpoint_no: u64,
    /// The anchored entry.
    pub seq: u64,
    pub entry_hash: [u8; 32],
    pub entry_recorded_at_ms: i64,
    pub created_at_ms: i64,
    /// The digest of checkpoint `checkpoint_no - 1`; `None` only for checkpoint 1. For the restore checkpoint after
    /// `N = 0` it is the chain's `genesis_hash` (spec 08 §8.6).
    pub prev_digest: Option<[u8; 32]>,
    pub signature: Option<CheckpointSig>,
}

/// A checkpoint signature as stored (`audit_checkpoints` signature columns, spec 13 §6.6): the four fields are set
/// together, once.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CheckpointSig {
    pub public_key: [u8; 32],
    /// `SHA-256(public_key)[0..8]`, a lookup label only (spec 08 §7.2).
    pub key_id: [u8; 8],
    pub signed_at_ms: i64,
    pub sig: [u8; 64],
}

impl Canonical for Checkpoint {
    const DOMAIN: &'static str = CHECKPOINT_DOMAIN;

    /// Tags 1–8 of spec 08 §7.1; field 8 (`prev_digest`) is omitted only for checkpoint 1.
    fn encode(&self, e: &mut Encoder) -> Result<(), CanonError> {
        e.field(1, Value::Uuid(self.chain_id))?
            .field(2, Value::Uuid(self.workspace_id.as_uuid()))?
            .field(3, Value::U64(self.checkpoint_no))?
            .field(4, Value::U64(self.seq))?
            .field(5, Value::Digest(&self.entry_hash))?
            .field(6, Value::I64(self.entry_recorded_at_ms))?
            .field(7, Value::I64(self.created_at_ms))?
            .opt_field(8, self.prev_digest.as_ref().map(Value::Digest))?;
        Ok(())
    }
}

impl Checkpoint {
    /// The canon bytes the digest covers (spec 08 §7.1).
    pub fn digest_input(&self) -> Result<Vec<u8>, CanonError> {
        canon::to_bytes(self)
    }

    /// `SHA-256` of [`Checkpoint::digest_input`]: the checkpoint `digest` (spec 08 §7.1, vectors A6 and A7).
    pub fn digest(&self) -> Result<[u8; 32], CanonError> {
        canon::digest(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex;
    use serde_json::Value as Json;

    fn uuid(s: &str) -> Uuid {
        Uuid::parse_str(s).unwrap()
    }

    fn h32(s: &str) -> [u8; 32] {
        hex::decode::<32>(s).unwrap()
    }

    fn from_golden(path: &str, text: &str) -> (Checkpoint, [u8; 32]) {
        let v: Json = serde_json::from_str(text).unwrap();
        let input = &v["input"];
        let cp = Checkpoint {
            chain_id: uuid(input["chain_id"].as_str().unwrap()),
            workspace_id: WorkspaceId::from(uuid(input["workspace_id"].as_str().unwrap())),
            checkpoint_no: input["checkpoint_no"].as_u64().unwrap(),
            seq: input["seq"].as_u64().unwrap(),
            entry_hash: h32(input["entry_hash"].as_str().unwrap()),
            entry_recorded_at_ms: input["entry_recorded_at_ms"].as_i64().unwrap(),
            created_at_ms: input["created_at_ms"].as_i64().unwrap(),
            prev_digest: input["prev_digest"].as_str().map(h32),
            signature: None,
        };
        let expected = v["sha256"]
            .as_str()
            .unwrap_or_else(|| panic!("{path}: sha256"));
        (cp, h32(expected))
    }

    const A6: &str = include_str!("../testdata/golden/a6_checkpoint_digest.json");
    const A7: &str = include_str!("../testdata/golden/a7_checkpoint_digest.json");

    #[test]
    fn vector_a6_first_checkpoint_digest() {
        let (cp, expected) = from_golden("a6", A6);
        assert_eq!(cp.prev_digest, None);
        assert_eq!(cp.digest().unwrap(), expected);
    }

    #[test]
    fn vector_a7_second_checkpoint_digest_chains_a6() {
        let (a6, a6_digest) = from_golden("a6", A6);
        let (a7, expected) = from_golden("a7", A7);
        assert_eq!(a7.prev_digest, Some(a6.digest().unwrap()));
        assert_eq!(a7.prev_digest, Some(a6_digest));
        assert_eq!(a7.digest().unwrap(), expected);
    }

    #[test]
    fn digest_ignores_the_signature() {
        let (mut cp, expected) = from_golden("a6", A6);
        cp.signature = Some(CheckpointSig {
            public_key: [0x21; 32],
            key_id: [0x30; 8],
            signed_at_ms: 1,
            sig: [0x3f; 64],
        });
        assert_eq!(cp.digest().unwrap(), expected);
    }

    #[test]
    fn encoding_uses_the_checkpoint_domain_and_tags() {
        let (a6, _) = from_golden("a6", A6);
        let d = canon::decode(&a6.digest_input().unwrap()).unwrap();
        assert_eq!(d.domain, CHECKPOINT_DOMAIN);
        assert_eq!(
            d.fields.iter().map(|(t, _)| *t).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6, 7]
        );
        assert_eq!(d.field(1).unwrap(), a6.chain_id.as_bytes());
        assert_eq!(d.field(3).unwrap(), 1u64.to_be_bytes());
        assert_eq!(d.field(5).unwrap(), a6.entry_hash);
        let (a7, _) = from_golden("a7", A7);
        let d7 = canon::decode(&a7.digest_input().unwrap()).unwrap();
        assert_eq!(
            d7.fields.iter().map(|(t, _)| *t).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6, 7, 8]
        );
        assert_eq!(d7.field(8).unwrap(), a7.prev_digest.unwrap());
        assert_eq!(d7.field(7).unwrap(), a7.created_at_ms.to_be_bytes());
    }
}
