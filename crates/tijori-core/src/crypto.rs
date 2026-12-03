//! Thin wrappers over the RustCrypto primitives (spec 04 §4, §6, §7, §9): XChaCha20-Poly1305, HKDF-SHA256,
//! HMAC-SHA256, SHA-256, Ed25519 and Argon2id. No primitive is implemented here; every key buffer is zeroizing.

use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::canon::Writer;
use crate::error::TijoriError;
use crate::inject::EntropySource;

/// A 32-byte symmetric key.
pub(crate) type Key32 = Zeroizing<[u8; 32]>;

/// XChaCha20-Poly1305 nonce length.
pub(crate) const NONCE_LEN: usize = 24;
/// Poly1305 tag length.
pub(crate) const TAG_LEN: usize = 16;

/// Fresh random bytes from the injected entropy source.
pub(crate) fn random<const N: usize>(entropy: &dyn EntropySource) -> Result<[u8; N], TijoriError> {
    let mut b = [0u8; N];
    entropy.fill(&mut b)?;
    Ok(b)
}

/// A fresh random key.
pub(crate) fn random_key(entropy: &dyn EntropySource) -> Result<Key32, TijoriError> {
    let mut k = Zeroizing::new([0u8; 32]);
    entropy.fill(k.as_mut())?;
    Ok(k)
}

fn cipher(key: &[u8; 32]) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new(&(*key).into())
}

/// XChaCha20-Poly1305 encryption; returns `ciphertext ‖ tag`.
///
/// # Errors
///
/// [`TijoriError::Limits`] (`Material`) for a message beyond the cipher's limit (2^38 bytes); tijori's are
/// at most 64 KiB.
pub(crate) fn seal(
    key: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, TijoriError> {
    let mut buf = Zeroizing::new(Vec::with_capacity(plaintext.len() + TAG_LEN));
    buf.extend_from_slice(plaintext);
    let n = XNonce::from(*nonce);
    cipher(key)
        .encrypt_in_place(&n, aad, &mut *buf)
        .map_err(|_| TijoriError::Limits(crate::error::LimitWhat::Material))?;
    // After encryption the buffer holds ciphertext, not plaintext.
    Ok(buf.to_vec())
}

/// XChaCha20-Poly1305 decryption into a zeroizing buffer; `None` when the tag does not verify.
pub(crate) fn open(
    key: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    ciphertext: &[u8],
) -> Option<Zeroizing<Vec<u8>>> {
    if ciphertext.len() < TAG_LEN {
        return None;
    }
    let mut buf = Zeroizing::new(ciphertext.to_vec());
    let n = XNonce::from(*nonce);
    match cipher(key).decrypt_in_place(&n, aad, &mut *buf) {
        Ok(()) => Some(buf),
        Err(_) => None,
    }
}

/// Opens a 48-byte wrapped 32-byte key.
pub(crate) fn open_key(
    key: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    wrapped: &[u8],
) -> Option<Key32> {
    let pt = open(key, nonce, aad, wrapped)?;
    let arr: [u8; 32] = pt.as_slice().try_into().ok()?;
    Some(Zeroizing::new(arr))
}

/// HKDF-SHA256 with `salt = vault_id` and `info = canon(1 "tijori.hkdf-info.v1", 2 label)` (spec 04 §6).
pub(crate) fn hkdf_info(label: &str) -> Vec<u8> {
    let mut w = Writer::new("tijori.hkdf-info.v1");
    w.str(2, label);
    w.into_vec()
}

/// Derives a 32-byte sub-key.
pub(crate) fn derive(ikm: &[u8; 32], vault_id: &uuid::Uuid, label: &str) -> Key32 {
    let hk = hkdf::Hkdf::<Sha256>::new(Some(vault_id.as_bytes()), ikm);
    let mut out = Zeroizing::new([0u8; 32]);
    // 32 bytes is far below HKDF-SHA256's 8160-byte output limit.
    let _ = hk.expand(&hkdf_info(label), out.as_mut());
    out
}

type HmacSha256 = Hmac<Sha256>;

/// HMAC keyed with a 32-byte key. HMAC pads a key shorter than the 64-byte block with zeros (RFC 2104), so the
/// padded block is the same key; this form is infallible.
fn hmac_init(key: &[u8; 32]) -> HmacSha256 {
    let mut block = Zeroizing::new([0u8; 64]);
    block[..32].copy_from_slice(key);
    <HmacSha256 as KeyInit>::new(&(*block).into())
}

/// HMAC-SHA256.
pub(crate) fn hmac256(key: &[u8; 32], msg: &[u8]) -> [u8; 32] {
    let mut mac = hmac_init(key);
    mac.update(msg);
    mac.finalize().into_bytes().into()
}

/// Constant-time HMAC-SHA256 verification.
pub(crate) fn hmac256_verify(key: &[u8; 32], msg: &[u8], tag: &[u8; 32]) -> bool {
    let mut mac = hmac_init(key);
    mac.update(msg);
    mac.verify_slice(tag).is_ok()
}

/// SHA-256.
pub(crate) fn sha256(msg: &[u8]) -> [u8; 32] {
    Sha256::digest(msg).into()
}

/// The Ed25519 public key for a 32-byte seed.
pub(crate) fn ed25519_public(seed: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

/// An Ed25519 signature.
pub(crate) fn ed25519_sign(seed: &[u8; 32], msg: &[u8]) -> [u8; 64] {
    SigningKey::from_bytes(seed).sign(msg).to_bytes()
}

/// Strict Ed25519 verification.
pub(crate) fn ed25519_verify(public: &[u8; 32], msg: &[u8], sig: &[u8]) -> bool {
    let Ok(vk) = VerifyingKey::from_bytes(public) else {
        return false;
    };
    let Ok(sig) = <[u8; 64]>::try_from(sig) else {
        return false;
    };
    vk.verify_strict(msg, &ed25519_dalek::Signature::from_bytes(&sig))
        .is_ok()
}

/// Argon2id v0x13 with 32-byte output. The caller has checked the parameter bounds.
pub(crate) fn argon2id(
    m_kib: u32,
    t: u32,
    p: u32,
    salt: &[u8],
    passphrase: &[u8],
) -> Result<Key32, TijoriError> {
    let params = argon2::Params::new(m_kib, t, p, Some(32))
        .map_err(|_| TijoriError::KdfParamsOutOfBounds)?;
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut out = Zeroizing::new([0u8; 32]);
    a.hash_password_into(passphrase, salt, out.as_mut())
        .map_err(|_| TijoriError::KdfParamsOutOfBounds)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn vid() -> uuid::Uuid {
        uuid::Uuid::parse_str("0190f3c2-5a4b-7c3d-8e9f-0a1b2c3d4e5f").unwrap()
    }

    fn mk() -> [u8; 32] {
        let mut k = [0u8; 32];
        for (i, b) in k.iter_mut().enumerate() {
            *b = u8::try_from(i).unwrap();
        }
        k
    }

    #[test]
    fn hkdf_vectors() {
        let cases = [
            (
                "dek-wrap",
                "544a524901010000001374696a6f72692e686b64662d696e666f2e7631020000000864656b2d77726170",
                "14ea34529980c0596def4f36a799514c0207d86265be7b4162ec606ca9382bb2",
            ),
            (
                "head-mac",
                "544a524901010000001374696a6f72692e686b64662d696e666f2e76310200000008686561642d6d6163",
                "57d1804aa4e62183032e84874b3813032302c56909e8ef888ec28e88331ebe50",
            ),
            (
                "checkpoint-sign",
                "544a524901010000001374696a6f72692e686b64662d696e666f2e7631020000000f636865636b706f696e742d7369676e",
                "293bfb4de9660e64767f24074fa81dbea9fd0b076adb18e71a95ec8a88c08039",
            ),
        ];
        for (label, info, out) in cases {
            assert_eq!(hex(&hkdf_info(label)), info, "{label}");
            assert_eq!(hex(derive(&mk(), &vid(), label).as_ref()), out, "{label}");
        }
        let host_root = [0xa5u8; 32];
        assert_eq!(
            hex(derive(&host_root, &vid(), "host/example.audit-checkpoint/v1").as_ref()),
            "97993545848d5c7febaaeed4287dd462d4c4504b74dbf4d5c9f613e121d4b89f"
        );
    }

    #[test]
    fn aead_roundtrip_and_tamper() {
        let key = [7u8; 32];
        let nonce = [9u8; 24];
        let ct = seal(&key, &nonce, b"aad", b"secret").unwrap();
        assert_eq!(ct.len(), 6 + TAG_LEN);
        assert_eq!(
            open(&key, &nonce, b"aad", &ct).unwrap().as_slice(),
            b"secret"
        );
        assert!(open(&key, &nonce, b"aaD", &ct).is_none());
        assert!(open(&[8u8; 32], &nonce, b"aad", &ct).is_none());
        assert!(open(&key, &[0u8; 24], b"aad", &ct).is_none());
        assert!(open(&key, &nonce, b"aad", &ct[..3]).is_none());
        let mut bad = ct.clone();
        bad[0] ^= 1;
        assert!(open(&key, &nonce, b"aad", &bad).is_none());
        let wrapped = seal(&key, &nonce, b"k", &[1u8; 32]).unwrap();
        assert_eq!(wrapped.len(), 48);
        assert_eq!(
            open_key(&key, &nonce, b"k", &wrapped).unwrap().as_ref(),
            &[1u8; 32]
        );
        let short = seal(&key, &nonce, b"k", &[1u8; 31]).unwrap();
        assert!(open_key(&key, &nonce, b"k", &short).is_none());
    }

    #[test]
    fn hmac_and_sha() {
        let tag = hmac256(&[1; 32], b"m");
        let mut reference = <HmacSha256 as KeyInit>::new_from_slice(&[1; 32]).unwrap();
        reference.update(b"m");
        assert_eq!(tag, <[u8; 32]>::from(reference.finalize().into_bytes()));
        assert!(hmac256_verify(&[1; 32], b"m", &tag));
        assert!(!hmac256_verify(&[1; 32], b"n", &tag));
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn ed25519_sign_verify() {
        let seed = [3u8; 32];
        let pk = ed25519_public(&seed);
        let sig = ed25519_sign(&seed, b"body");
        assert!(ed25519_verify(&pk, b"body", &sig));
        assert!(!ed25519_verify(&pk, b"bodx", &sig));
        assert!(!ed25519_verify(&pk, b"body", &sig[..63]));
        assert!(!ed25519_verify(&ed25519_public(&[4u8; 32]), b"body", &sig));
    }

    #[test]
    fn argon2id_small_params() {
        let a = argon2id(8, 1, 1, &[1u8; 16], b"pw").unwrap();
        let b = argon2id(8, 1, 1, &[1u8; 16], b"pw").unwrap();
        let c = argon2id(8, 1, 1, &[2u8; 16], b"pw").unwrap();
        assert_eq!(a.as_ref(), b.as_ref());
        assert_ne!(a.as_ref(), c.as_ref());
        assert!(matches!(
            argon2id(1, 1, 1, &[1u8; 16], b"pw"),
            Err(TijoriError::KdfParamsOutOfBounds)
        ));
        assert!(matches!(
            argon2id(8, 1, 1, &[1u8; 4], b"pw"),
            Err(TijoriError::KdfParamsOutOfBounds)
        ));
    }
}
