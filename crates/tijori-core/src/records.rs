//! Stored rows (spec 04 §9.1, §14), their MAC inputs and the digests over them (§9.2), the secret AAD (§7.2) and the
//! checkpoint body (§9.5). Stores never interpret any of this.

use crate::canon::{CHECKPOINT_MAGIC, CanonError, Reader, Writer};
use crate::crypto;
use crate::ids::{Handle, ScopeId, SlotId, VaultId};
use crate::slots::KeySlotRecord;

/// The encrypted part of a version row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedPayload {
    /// Nonce of the DEK wrap.
    pub dek_nonce: [u8; 24],
    /// `XChaCha20-Poly1305(KWK, dek_nonce, DEK, AAD(dek-wrap))`, 48 bytes.
    pub wrapped_dek: Vec<u8>,
    /// Nonce of the payload.
    pub payload_nonce: [u8; 24],
    /// `XChaCha20-Poly1305(DEK, payload_nonce, material, AAD(payload))`.
    pub payload_ct: Vec<u8>,
}

/// One version of one secret. Pins and label are immutable per version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionRecord {
    /// Scope.
    pub scope: ScopeId,
    /// Handle.
    pub handle: Handle,
    /// Version (1..).
    pub version: u32,
    /// Kind code (1–6).
    pub kind: u8,
    /// Kind param (header name, `totp` or empty).
    pub kind_param: String,
    /// Canonical pins, sorted and deduplicated.
    pub pins: Vec<String>,
    /// Label (≤ 200 bytes).
    pub label: String,
    /// Creation time.
    pub created_at_ms: i64,
    /// Vault counter of the commit that created it.
    pub created_counter: u64,
    /// The ciphertext; `None` once destroyed.
    pub sealed: Option<SealedPayload>,
    /// When the ciphertext was destroyed.
    pub destroyed_at_ms: Option<i64>,
}

/// The MAC'd head of one secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadRecord {
    /// Scope.
    pub scope: ScopeId,
    /// Handle.
    pub handle: Handle,
    /// Current version.
    pub current_version: u32,
    /// Lowest usable version.
    pub min_version: u32,
    /// Deleted.
    pub tombstoned: bool,
    /// Kind code.
    pub kind_code: u8,
    /// Counter of the commit that last changed it.
    pub updated_counter: u64,
    /// Time of that commit.
    pub updated_at_ms: i64,
    /// `HMAC-SHA256(HMK, head MAC input)`.
    pub mac: [u8; 32],
}

/// The MAC'd vault row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultRecord {
    /// Vault id.
    pub vault_id: VaultId,
    /// Always 1.
    pub format_version: u8,
    /// Commit counter.
    pub counter: u64,
    /// Digest over every head.
    pub heads_digest: [u8; 32],
    /// Digest over every slot.
    pub slots_digest: [u8; 32],
    /// Current checkpoint public key.
    pub checkpoint_pubkey: [u8; 32],
    /// Key before the last rekey (zeros before any rekey).
    pub checkpoint_prev_pubkey: [u8; 32],
    /// Counter of the commit that introduced `checkpoint_pubkey`.
    pub checkpoint_key_since: u64,
    /// Nonce of the wrapped host root.
    pub host_root_nonce: [u8; 24],
    /// Wrapped host root (48 bytes).
    pub host_root_ct: Vec<u8>,
    /// Creation time.
    pub created_at_ms: i64,
    /// Last update time (not MAC'd).
    pub updated_at_ms: i64,
    /// `HMAC-SHA256(HMK, vault MAC input)`.
    pub mac: [u8; 32],
}

/// The store's informational copy of a checkpoint (the file is the authority).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointRecord {
    /// Counter.
    pub counter: u64,
    /// The signed body.
    pub body: Vec<u8>,
    /// Ed25519 signature over `body` (64 bytes).
    pub signature: Vec<u8>,
    /// Write time.
    pub written_at_ms: i64,
}

/// Head MAC input: `canon(1 "tijori.head.v1", 2 vault_id, 3 scope_id, 4 handle, 5 current u32, 6 min u32,
/// 7 tombstoned u8, 8 kind_code u8, 9 updated_counter u64)`.
pub(crate) fn head_mac_input(vault: &VaultId, h: &HeadRecord) -> Vec<u8> {
    let mut w = Writer::new("tijori.head.v1");
    w.uuid(2, &vault.0)
        .uuid(3, &h.scope.0)
        .str(4, h.handle.as_str())
        .u32(5, h.current_version)
        .u32(6, h.min_version)
        .u8(7, u8::from(h.tombstoned))
        .u8(8, h.kind_code)
        .u64(9, h.updated_counter);
    w.into_vec()
}

/// Vault MAC input (spec 04 §9.1).
pub(crate) fn vault_mac_input(v: &VaultRecord) -> Vec<u8> {
    let mut root = Vec::with_capacity(24 + v.host_root_ct.len());
    root.extend_from_slice(&v.host_root_nonce);
    root.extend_from_slice(&v.host_root_ct);
    let mut w = Writer::new("tijori.vault.v1");
    w.uuid(2, &v.vault_id.0)
        .u8(3, v.format_version)
        .u64(4, v.counter)
        .bytes(5, &v.heads_digest)
        .bytes(6, &v.slots_digest)
        .bytes(7, &v.checkpoint_pubkey)
        .bytes(8, &root)
        .i64(9, v.created_at_ms)
        .bytes(10, &v.checkpoint_prev_pubkey)
        .u64(11, v.checkpoint_key_since);
    w.into_vec()
}

/// `heads_digest` over heads in ascending (scope, handle) order (spec 04 §9.2).
pub(crate) fn heads_digest<'a>(
    vault: &VaultId,
    heads: impl Iterator<Item = &'a HeadRecord>,
) -> [u8; 32] {
    let mut sorted: Vec<&HeadRecord> = heads.collect();
    sorted.sort_by(|a, b| (a.scope, &a.handle).cmp(&(b.scope, &b.handle)));
    let mut w = Writer::new("tijori.heads-digest.v1");
    w.u64(2, sorted.len() as u64);
    for h in sorted {
        w.bytes(3, &head_mac_input(vault, h));
    }
    crypto::sha256(&w.into_vec())
}

/// `slots_digest` over slots in ascending slot id order (spec 04 §9.2).
pub(crate) fn slots_digest<'a>(slots: impl Iterator<Item = &'a KeySlotRecord>) -> [u8; 32] {
    let mut sorted: Vec<&KeySlotRecord> = slots.collect();
    sorted.sort_by_key(|s| s.slot_id);
    let mut w = Writer::new("tijori.slots-digest.v1");
    w.u64(2, sorted.len() as u64);
    for s in sorted {
        let mut r = Writer::new("tijori.slot-record.v1");
        r.uuid(2, &s.slot_id.0)
            .u8(3, s.kind as u8)
            .str(4, &s.label)
            .bytes(5, &s.params)
            .bytes(6, s.wrap_nonce.as_ref().map_or(&[][..], |n| &n[..]))
            .bytes(7, &s.wrapped_mk);
        w.bytes(3, &r.into_vec());
    }
    crypto::sha256(&w.into_vec())
}

/// Purpose of a secret AAD.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum AadPurpose {
    /// `tijori.dek-wrap.v1`.
    DekWrap,
    /// `tijori.payload.v1`.
    Payload,
}

/// The identity and metadata bound into a secret's AAD (spec 04 §7.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AadFields<'a> {
    pub vault: &'a VaultId,
    pub scope: &'a ScopeId,
    pub handle: &'a Handle,
    pub version: u32,
    pub kind: u8,
    pub kind_param: &'a str,
    pub pins: &'a [String],
    pub label: &'a str,
}

/// Sorts and deduplicates canonical pins bytewise.
pub(crate) fn sort_pins(pins: &[String]) -> Vec<String> {
    let mut v = pins.to_vec();
    v.sort();
    v.dedup();
    v
}

/// The secret AAD (spec 04 §7.2): pins are sorted ascending bytewise and deduplicated here.
pub(crate) fn secret_aad(purpose: AadPurpose, f: &AadFields<'_>) -> Vec<u8> {
    let label = match purpose {
        AadPurpose::DekWrap => "tijori.dek-wrap.v1",
        AadPurpose::Payload => "tijori.payload.v1",
    };
    let mut w = Writer::new(label);
    w.str(2, "xchacha20poly1305")
        .uuid(3, &f.vault.0)
        .uuid(4, &f.scope.0)
        .str(5, f.handle.as_str())
        .u32(6, f.version)
        .u8(7, f.kind)
        .str(8, f.kind_param)
        .str_list(9, &sort_pins(f.pins))
        .str(10, f.label);
    w.into_vec()
}

/// The slot AAD: `canon(1 "tijori.slot.v1", 2 vault_id, 3 slot_id, 4 kind u8, 5 params)` (spec 04 §4.5).
pub(crate) fn slot_aad(vault: &VaultId, slot: &SlotId, kind: u8, params: &[u8]) -> Vec<u8> {
    let mut w = Writer::new("tijori.slot.v1");
    w.uuid(2, &vault.0)
        .uuid(3, &slot.0)
        .u8(4, kind)
        .bytes(5, params);
    w.into_vec()
}

/// The host root AAD: `canon(1 "tijori.host-root.v1", 2 vault_id)`.
pub(crate) fn host_root_aad(vault: &VaultId) -> Vec<u8> {
    let mut w = Writer::new("tijori.host-root.v1");
    w.uuid(2, &vault.0);
    w.into_vec()
}

/// A decoded checkpoint (spec 04 §9.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Checkpoint {
    pub vault_id: VaultId,
    pub counter: u64,
    pub heads_digest: [u8; 32],
    pub slots_digest: [u8; 32],
    pub written_at_ms: i64,
    pub pubkey: [u8; 32],
    /// The exact signed body.
    pub body: Vec<u8>,
    pub signature: Vec<u8>,
}

/// `"TJCK" 0x01 canon-fields(1 "tijori.checkpoint.v1", 2 vault_id, 3 counter, 4 heads_digest, 5 slots_digest,
/// 6 written_at_ms, 7 checkpoint_pubkey)`.
pub(crate) fn checkpoint_body(v: &VaultRecord, written_at_ms: i64) -> Vec<u8> {
    let mut w = Writer::with_magic(CHECKPOINT_MAGIC, "tijori.checkpoint.v1");
    w.uuid(2, &v.vault_id.0)
        .u64(3, v.counter)
        .bytes(4, &v.heads_digest)
        .bytes(5, &v.slots_digest)
        .i64(6, written_at_ms)
        .bytes(7, &v.checkpoint_pubkey);
    w.into_vec()
}

/// File form: `body ‖ field(8, signature)`.
pub(crate) fn checkpoint_file(body: &[u8], signature: &[u8; 64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 69);
    out.extend_from_slice(body);
    out.push(8);
    out.extend_from_slice(&64u32.to_be_bytes());
    out.extend_from_slice(signature);
    out
}

/// Decodes a checkpoint file (the signature is not checked here).
pub(crate) fn decode_checkpoint(file: &[u8]) -> Result<Checkpoint, CanonError> {
    let mut r = Reader::open_with_magic(file, CHECKPOINT_MAGIC, "tijori.checkpoint.v1", 4096)?;
    let vault_id = VaultId(r.uuid(2)?);
    let counter = r.u64(3)?;
    let heads_digest = r.array(4)?;
    let slots_digest = r.array(5)?;
    let written_at_ms = r.i64(6)?;
    let pubkey = r.array(7)?;
    let body_len = file.len().saturating_sub(69);
    let signature = r.array::<64>(8)?.to_vec();
    r.finish()?;
    Ok(Checkpoint {
        vault_id,
        counter,
        heads_digest,
        slots_digest,
        written_at_ms,
        pubkey,
        body: file[..body_len].to_vec(),
        signature,
    })
}

/// The counter of a checkpoint file, if it decodes (used by checkpoint stores to never lower the file).
pub fn checkpoint_counter(file: &[u8]) -> Option<u64> {
    decode_checkpoint(file).ok().map(|c| c.counter)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn vid() -> VaultId {
        VaultId(uuid::Uuid::parse_str("0190f3c2-5a4b-7c3d-8e9f-0a1b2c3d4e5f").unwrap())
    }

    fn sid() -> ScopeId {
        ScopeId(uuid::Uuid::parse_str("0190f3c2-0000-7000-8000-000000000001").unwrap())
    }

    const A1: &str = "544a524901010000001174696a6f72692e7061796c6f61642e76310200000011786368616368613230706f6c79313330350300000010\
0190f3c25a4b7c3d8e9f0a1b2c3d4e5f04000000100190f3c2000070008000000000000001050000001b7661756c743a2f2f67697468\
75622f6465706c6f795f746f6b656e06000000040000000307000000010108000000000900000022000000010000001a68747470733a\
2f2f6170692e6769746875622e636f6d3a3434330a00000013476974487562206465706c6f7920746f6b656e";

    const A3: &str = "544a524901010000001174696a6f72692e7061796c6f61642e76310200000011786368616368613230706f6c79313330350300000010\
0190f3c25a4b7c3d8e9f0a1b2c3d4e5f04000000100190f3c200007000800000000000000105000000157661756c743a2f2f616e7468\
726f7069632f6170690600000004000000010700000001020800000009782d6170692d6b6579090000003f0000000200000016687474\
70733a2f2f612e6578616d706c653a383434330000001d68747470733a2f2f6170692e616e7468726f7069632e636f6d3a3434330a00\
000000";

    #[test]
    fn aad_vectors_a1_a2_a3() {
        let (v, s) = (vid(), sid());
        let h = Handle::parse("vault://github/deploy_token").unwrap();
        let pins = vec!["https://api.github.com:443".to_owned()];
        let f = AadFields {
            vault: &v,
            scope: &s,
            handle: &h,
            version: 3,
            kind: 1,
            kind_param: "",
            pins: &pins,
            label: "GitHub deploy token",
        };
        let a1 = secret_aad(AadPurpose::Payload, &f);
        assert_eq!(a1.len(), 206);
        assert_eq!(hex(&a1), A1);
        assert_eq!(
            hex(&crypto::sha256(&a1)),
            "a491f6fad5fca64e9320b53d255d4abbb5c07ff42f20087b3083285a76482a22"
        );
        let a2 = secret_aad(AadPurpose::DekWrap, &f);
        assert_eq!(a2.len(), 207);
        assert_eq!(
            hex(&crypto::sha256(&a2)),
            "5094c87db7ef9e6821ba7d6741d0e9b16d40adc91430abd3d64455cfacc9d88d"
        );
        let h3 = Handle::parse("vault://anthropic/api").unwrap();
        let pins3 = vec![
            "https://api.anthropic.com:443".to_owned(),
            "https://api.anthropic.com:443".to_owned(),
            "https://a.example:8443".to_owned(),
        ];
        let f3 = AadFields {
            vault: &v,
            scope: &s,
            handle: &h3,
            version: 1,
            kind: 2,
            kind_param: "x-api-key",
            pins: &pins3,
            label: "",
        };
        let a3 = secret_aad(AadPurpose::Payload, &f3);
        assert_eq!(a3.len(), 219);
        assert_eq!(a3, unhex(A3));
        assert_eq!(
            hex(&crypto::sha256(&a3)),
            "c772cd1ec6a8215c53c783f1e79be5f9ebfae06319e53baa76b7910a35eb757b"
        );
    }

    #[test]
    fn head_mac_vector() {
        let hmk = crypto::derive(
            &core::array::from_fn(|i| u8::try_from(i).unwrap()),
            &vid().0,
            "head-mac",
        );
        let h = HeadRecord {
            scope: sid(),
            handle: Handle::parse("vault://github/deploy_token").unwrap(),
            current_version: 3,
            min_version: 3,
            tombstoned: false,
            kind_code: 1,
            updated_counter: 42,
            updated_at_ms: 0,
            mac: [0; 32],
        };
        let input = head_mac_input(&vid(), &h);
        assert_eq!(
            hex(&input),
            "544a524901010000000e74696a6f72692e686561642e763102000000100190f3c25a4b7c3d8e9f0a1b2c3d4e5f03000000100190f3c2000070008000000000000001040000001b7661756c743a2f2f6769746875622f6465706c6f795f746f6b656e0500000004000000030600000004000000030700000001000800000001010900000008000000000000002a"
        );
        assert_eq!(
            hex(&crypto::hmac256(&hmk, &input)),
            "5e7c305e68ac2467251fd7d3047e1f6a160c118f8350f3b2d2932908a60950a8"
        );
    }

    #[test]
    fn checkpoint_encode_decode() {
        let v = VaultRecord {
            vault_id: vid(),
            format_version: 1,
            counter: 7,
            heads_digest: [1; 32],
            slots_digest: [2; 32],
            checkpoint_pubkey: [3; 32],
            checkpoint_prev_pubkey: [0; 32],
            checkpoint_key_since: 1,
            host_root_nonce: [4; 24],
            host_root_ct: vec![5; 48],
            created_at_ms: 1,
            updated_at_ms: 2,
            mac: [0; 32],
        };
        let body = checkpoint_body(&v, 99);
        let file = checkpoint_file(&body, &[6; 64]);
        let c = decode_checkpoint(&file).unwrap();
        assert_eq!(c.counter, 7);
        assert_eq!(c.body, body);
        assert_eq!(c.signature, vec![6; 64]);
        assert_eq!(c.written_at_ms, 99);
        assert_eq!(c.pubkey, [3; 32]);
        assert_eq!(c.vault_id, vid());
        assert_eq!(checkpoint_counter(&file), Some(7));
        assert_eq!(checkpoint_counter(&file[..10]), None);
        let mut trailing = file.clone();
        trailing.push(0);
        assert!(decode_checkpoint(&trailing).is_err());
        assert_ne!(vault_mac_input(&v), Vec::<u8>::new());
    }
}
