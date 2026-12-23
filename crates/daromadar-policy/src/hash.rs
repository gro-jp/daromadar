//! The policy hash and the compiler version constant (spec 07 §8.4).
//!
//! `PolicyHash = SHA-256(canon(…))` with `daromadar_types::canon`, domain [`POLICY_HASH_DOMAIN`], over, in
//! order: 1 `U32` format version 1, 2 `Str` the schema text actually compiled ([`schema_text`]), 3 `Str` the
//! full generated Cedar text, 4 `Record` the canonical encoding of [`PolicyConfig`] (budgets, trust origins,
//! lint list), 5 `Str` [`COMPILER_VERSION`]. Raw files, the `netblocks` table and `extra_blocked_cidrs` are
//! inside the Cedar text. Equal inputs give equal hashes on every machine (test V1).
//!
//! [`schema_text`]: crate::schema::schema_text

use daromadar_types::canon::{self, CanonError, Encoder, Value};

use crate::bundle::PolicyLoadError;
use crate::config::PolicyConfig;
use crate::vocab::PolicyHash;

/// The compiler version inside every policy hash (spec 07 §8.4). It is not the crate version, which the
/// release job stamps at build time and which would change every hash at every release. Bump it by hand, in the
/// same change, whenever the compiler would produce a different Cedar text or [`PolicyConfig`] encoding from
/// the same `policy.toml`, so that a changed compilation never reuses an old hash.
pub const COMPILER_VERSION: &str = "daromadar-policy-compiler/1";

/// Canon domain of the policy hash (spec 07 §8.4, the tag `"daromadar.policy"`).
pub const POLICY_HASH_DOMAIN: &str = "daromadar.policy";

/// Format version of the policy hash encoding (field 1).
pub const POLICY_HASH_FORMAT: u32 = 1;

/// The policy hash of one compiled bundle.
///
/// # Errors
///
/// [`PolicyLoadError::Validation`] when the encoding would exceed canon's 16 MiB limit (`MAX_LEN`), so a bundle
/// too large to hash is refused like an invalid one.
pub fn policy_hash(
    schema_text: &str,
    cedar_text: &str,
    config: &PolicyConfig,
) -> Result<PolicyHash, PolicyLoadError> {
    encode(schema_text, cedar_text, config)
        .map(|bytes| PolicyHash(canon::sha256(&bytes)))
        .map_err(|_| {
            PolicyLoadError::Validation(vec![format!(
                "the compiled policy exceeds the {} MiB limit of the policy hash encoding",
                canon::MAX_LEN / (1024 * 1024)
            )])
        })
}

fn encode(
    schema_text: &str,
    cedar_text: &str,
    config: &PolicyConfig,
) -> Result<Vec<u8>, CanonError> {
    let config = config.canon_record()?;
    let mut e = Encoder::new(POLICY_HASH_DOMAIN)?;
    e.field(1, Value::U32(POLICY_HASH_FORMAT))?
        .field(2, Value::Str(schema_text))?
        .field(3, Value::Str(cedar_text))?
        .field(4, Value::Record(config))?
        .field(5, Value::Str(COMPILER_VERSION))?;
    Ok(e.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{SCHEMA_TEXT, schema_text};

    const CEDAR: &str = "@id(\"bal-local-read\")\npermit (principal, action == Daromadar::Action::\"interact\", resource);\n";

    fn hash(schema: &str, cedar: &str, cfg: &PolicyConfig) -> PolicyHash {
        policy_hash(schema, cedar, cfg).unwrap()
    }

    #[test]
    fn compiler_version_is_the_fixed_constant() {
        assert_eq!(COMPILER_VERSION, "daromadar-policy-compiler/1");
    }

    // V1 (config, text and schema half): stable for equal inputs; any covered input changes it.
    #[test]
    fn v1_hash_stable_and_sensitive() {
        let cfg = PolicyConfig::default();
        let h = hash(schema_text(), CEDAR, &cfg);
        assert_eq!(h, hash(schema_text(), CEDAR, &cfg.clone()));
        // Equal text in another allocation gives the same hash.
        let (schema_copy, cedar_copy) = (String::from(schema_text()), String::from(CEDAR));
        assert_eq!(h, hash(&schema_copy, &cedar_copy, &PolicyConfig::default()));
        // The Cedar text (a rule, a raw file and extra blocked ranges all live in it).
        assert_ne!(h, hash(schema_text(), &format!("{CEDAR}\n"), &cfg));
        // The schema text: a dev build never shares a hash with a release build (S3).
        assert_ne!(hash(SCHEMA_TEXT, CEDAR, &cfg), h);
        // A budget value and a trust origin.
        let mut budget = cfg.clone();
        budget.budgets.max_turns_per_run = 31;
        assert_ne!(hash(schema_text(), CEDAR, &budget), h);
        let mut trust = cfg.clone();
        trust
            .trust
            .tool_origins
            .insert("https://docs.example".into());
        assert_ne!(hash(schema_text(), CEDAR, &trust), h);
    }

    // V1 against pinned values: the encoding never changes silently. The inputs are fixed literals (the schema
    // text is a short stand-in, so a schema edit, which changes every hash through field 2 anyway, does not
    // touch this vector), the default `PolicyConfig` and the constants of this module. A change to either digest
    // means the compiler now encodes the same `policy.toml` differently: bump `COMPILER_VERSION` (or
    // `POLICY_HASH_FORMAT` for a change of the field layout) in the same change, then update the digests here.
    #[test]
    fn v1_pinned_vector() {
        let bytes = encode("schema", CEDAR, &PolicyConfig::default()).unwrap();
        let decoded = canon::decode(&bytes).unwrap();
        assert_eq!(decoded.domain, POLICY_HASH_DOMAIN);
        let tags: Vec<u8> = decoded.fields.iter().map(|(t, _)| *t).collect();
        assert_eq!(tags, [1, 2, 3, 4, 5]);
        assert_eq!(decoded.fields[0].1, 1u32.to_be_bytes());
        assert_eq!(decoded.fields[1].1, b"schema");
        assert_eq!(decoded.fields[2].1, CEDAR.as_bytes());
        assert_eq!(decoded.fields[4].1, COMPILER_VERSION.as_bytes());
        let cfg = PolicyConfig::default().canon_record().unwrap();
        assert_eq!(decoded.fields[3].1, cfg.as_bytes());
        // The default configuration's encoding alone, so a failure points at it.
        assert_eq!(
            crate::hex::encode(&canon::sha256(cfg.as_bytes())),
            "3d0e6aa57ddcdf3a7ad3ebf7405443356a962216513fa60b4e4959aba16ea8d3"
        );
        // The whole policy hash.
        assert_eq!(
            hash("schema", CEDAR, &PolicyConfig::default()).to_string(),
            "6827365493995e7b957ca72eead1a0693b3ee16307cb5dc3bc9e50d3f0a5fbea"
        );
    }

    #[test]
    fn oversized_bundle_is_a_validation_error() {
        let huge = "x".repeat(canon::MAX_LEN);
        assert!(matches!(
            policy_hash(schema_text(), &huge, &PolicyConfig::default()),
            Err(PolicyLoadError::Validation(v)) if v.len() == 1
        ));
    }
}
