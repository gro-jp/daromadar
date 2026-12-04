//! Policy versions: the store trait and `version_digest` (spec 07 §9.1, §9.5).
//!
//! `daromadar.policy_versions` (spec 13) keeps every compiled policy that was activated, so that
//! `daromadar policy explain` can show the exact rules that decided a past call. The evaluator never
//! loads policy text from it: the active snapshot is always compiled from files (or the built-in source)
//! in this process.

use daromadar_types::canon::{self, CanonError, Encoder, Value};
use daromadar_types::control_mac::MacStatus;
use daromadar_types::{ActorId, PolicyVersionId};

use crate::error::StoreError;
use crate::vocab::PolicyHash;

/// Canon domain of [`version_digest`] (spec 00 §10.4, spec 07 §9.5).
pub const VERSION_DIGEST_DOMAIN: &str = "daromadar.policy-version.v1";

string_enum! {
    /// Values of spec 08's `policy.activated.source` (spec 07 §9.1). Until `m4-policy` only `startup`
    /// occurs (spec 07 §9.2).
    pub enum ActivationSource {
        /// The boot load, or the activation deferred to the unseal.
        Startup => "startup",
        /// `daromadar policy reload`.
        Cli => "cli",
        /// The console's reload button.
        Console => "console",
        /// `POST /api/v1/policy/reload`.
        Api => "api",
        /// SIGHUP to `daromadar serve`.
        Sighup => "sighup",
    }
}

/// A compiled policy to record and activate (spec 07 §9.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPolicyVersion {
    /// The bundle's hash (§8.4).
    pub hash: PolicyHash,
    /// The `policy.toml` text.
    pub source_toml: String,
    /// The raw Cedar files, `(relative path, text)`.
    pub cedar_files: Vec<(String, String)>,
    /// The generated Cedar text.
    pub cedar_text: String,
    /// Load warnings.
    pub warnings: Vec<String>,
    /// Who loaded it.
    pub loaded_by: ActorId,
    /// When.
    pub at_ms: i64,
    /// The `policy.toml` `preset` value (`balanced`, `strict` or `none`); not a column. The store records
    /// it in `policy.activated` through [`activated_preset`] (`custom` for `none`, §9.2).
    pub preset: String,
    /// What triggered the activation; not a column.
    pub source: ActivationSource,
    /// The §9.5 built-in bundle: recorded with `control_mac` NULL, also while the vault is sealed. Set it
    /// whenever `hash` is the built-in bundle's hash: only such a request may activate an existing NULL-MAC
    /// row, and only when that row's `cedar_text` equals this request's.
    pub builtin: bool,
}

/// Spec 08's `policy.activated.preset` for a `policy.toml` `preset` value (spec 07 §9.2): `balanced` and
/// `strict` are kept; `none`, and any other value, is `custom`, so the event carries only the three values
/// spec 08 allows. Every [`PolicyVersionStore`] records `PolicyActivated.preset` through it.
pub fn activated_preset(preset: &str) -> &'static str {
    match preset {
        "balanced" => "balanced",
        "strict" => "strict",
        _ => "custom",
    }
}

/// One recorded version (spec 07 §9.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PolicyVersionInfo {
    /// The row's key (spec 13); the `evaluation` object uses it.
    pub policy_version_id: PolicyVersionId,
    /// Monotonic from 1.
    pub version_no: u32,
    /// The bundle's hash.
    pub hash: PolicyHash,
    /// When the row was recorded.
    pub created_at_ms: i64,
    /// Whether it is the active row (exactly one is).
    pub active: bool,
    /// The control-MAC check of this read; `Valid` only when the MAC verified. A NULL-MAC row (the
    /// built-in bundle, §9.5) reads `Missing` (`KeyUnavailable` while sealed); the caller accepts it as
    /// built-in only when its hash and text equal `builtin_balanced` compiled in this process.
    pub mac: MacStatus,
}

/// A recorded version with its stored text (`PolicyVersionStore::get`, for `policy explain`). Callers
/// that show or rely on the stored text say "unverified" for anything but `info.mac == Valid`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredPolicyVersion {
    /// The row's summary and MAC status.
    pub info: PolicyVersionInfo,
    /// `source_toml`.
    pub source_toml: String,
    /// `cedar_files`, `(relative path, text)`.
    pub cedar_files: Vec<(String, String)>,
    /// `cedar_text`.
    pub cedar_text: String,
    /// `warnings`.
    pub warnings: Vec<String>,
    /// `loaded_by_actor_id`.
    pub loaded_by: ActorId,
    /// Latest activation.
    pub activated_at_ms: Option<i64>,
    /// Latest deactivation.
    pub deactivated_at_ms: Option<i64>,
}

/// The policy version store (spec 07 §9.1). Implemented by
/// [`MemPolicyVersionStore`](crate::mem::MemPolicyVersionStore) and by `daromadar-store-pg`; both pass
/// `assert_policy_version_store_contract!` (feature `test-util`) and are
/// constructed with an `Arc<dyn ControlMacKey>` (§9.5).
#[async_trait::async_trait]
pub trait PolicyVersionStore: Send + Sync {
    /// Idempotent on `hash`: an existing row is returned (and made active) instead of a new one.
    /// Writes the row's `control_mac` (§9.5); fails with `StoreError::KeyUnavailable` while the vault is
    /// sealed, except for the built-in bundle (§9.5), whose row is written with `control_mac` NULL.
    /// Records `PolicyAuditFact::PolicyActivated` (spec 08 `policy.activated`, §15) in the same
    /// transaction when the active row changes; when `hash` is already the active row, nothing is written
    /// and no event is recorded. An existing row that is not active is activated only when its MAC verifies,
    /// or when it is the built-in bundle's NULL-MAC row and `v.builtin` is set (§9.5: nothing is activated
    /// from a row whose MAC is `Invalid` or, outside the built-in bundle, `Missing`). A NULL-MAC row is the
    /// built-in bundle's only when its `policy_hash` and `cedar_text` equal `v`'s. Otherwise the row is
    /// returned unchanged (`active: false`, with its `mac` status), nothing is recorded as activated, and an
    /// `Invalid` row, or a NULL-MAC row that is not the built-in bundle's (asked for without `v.builtin`, or
    /// with other text), records `ControlMacInvalid` once (`Missing` for a NULL MAC, also while sealed).
    /// `PolicyActivated.preset` is [`activated_preset`]`(&v.preset)`.
    async fn record_and_activate(
        &self,
        v: NewPolicyVersion,
    ) -> Result<PolicyVersionInfo, StoreError>;
    /// The active row, if any.
    async fn active(&self) -> Result<Option<PolicyVersionInfo>, StoreError>;
    /// Returns the row with `mac` set from verification; callers that show or rely on stored text
    /// (explain) say "unverified" for anything but `MacStatus::Valid`.
    async fn get(&self, hash: &PolicyHash) -> Result<Option<StoredPolicyVersion>, StoreError>;
    /// The newest `limit` rows, newest first (`version_no` descending).
    async fn list(&self, limit: u32) -> Result<Vec<PolicyVersionInfo>, StoreError>;
}

/// `version_digest` = `canon::digest`, domain `daromadar.policy-version.v1` (spec 07 §9.5): 1 `Uuid`
/// id, 2 `U32` version_no, 3 `Digest` policy_hash, 4 `Digest` SHA-256(source_toml), 5 `Digest` SHA-256
/// of the canon `Json` encoding of `cedar_files` (the stored `[[path, text], …]` array), 6 `Digest`
/// SHA-256(cedar_text), 7 `Uuid` loaded_by, 8 `I64` created_at_ms. `info.active` and the activation
/// timestamps are mutable and not covered; `info.mac` is ignored.
///
/// # Errors
///
/// [`CanonError::TooLarge`] when the JSON encoding of `cedar_files` exceeds `canon::MAX_LEN`.
pub fn version_digest(v: &StoredPolicyVersion) -> Result<[u8; 32], CanonError> {
    let files_digest = canon::sha256(&cedar_files_json_encoding(&v.cedar_files)?);
    let mut e = Encoder::new(VERSION_DIGEST_DOMAIN)?;
    e.field(1, v.info.policy_version_id.to_canon())?
        .field(2, Value::U32(v.info.version_no))?
        .field(3, Value::Digest(&v.info.hash.0))?
        .field(4, Value::Digest(&canon::sha256(v.source_toml.as_bytes())))?
        .field(5, Value::Digest(&files_digest))?
        .field(6, Value::Digest(&canon::sha256(v.cedar_text.as_bytes())))?
        .field(7, v.loaded_by.to_canon())?
        .field(8, Value::I64(v.info.created_at_ms))?;
    Ok(canon::sha256(&e.finish()))
}

/// The `cedar_files` column value (`[[path, text], …]`, spec 13).
pub fn cedar_files_json(files: &[(String, String)]) -> serde_json::Value {
    serde_json::Value::Array(
        files
            .iter()
            .map(|(path, text)| serde_json::json!([path, text]))
            .collect(),
    )
}

/// The canon `jv` bytes of [`cedar_files_json`] (spec 00 §10.2): encoded as the one `Json` field of a
/// scratch record, then cut out of it, so the bytes are exactly canon's.
fn cedar_files_json_encoding(files: &[(String, String)]) -> Result<Vec<u8>, CanonError> {
    let value = cedar_files_json(files);
    let mut e = Encoder::new("daromadar.policy-version.cedar-files")?;
    e.field(1, Value::Json(&value))?;
    let bytes = e.finish();
    let decoded = canon::decode(&bytes)?;
    decoded
        .field(1)
        .map(<[u8]>::to_vec)
        .ok_or(CanonError::Truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn stored() -> StoredPolicyVersion {
        StoredPolicyVersion {
            info: PolicyVersionInfo {
                policy_version_id: PolicyVersionId::from_uuid(uuid::Uuid::from_u128(1)),
                version_no: 1,
                hash: PolicyHash([3; 32]),
                created_at_ms: 1_767_225_600_000,
                active: true,
                mac: MacStatus::Valid,
            },
            source_toml: "version = 1\n".into(),
            cedar_files: vec![(
                "a.cedar".into(),
                "permit(principal, action, resource);".into(),
            )],
            cedar_text: "@id(\"bal-local-read\")\npermit(principal, action, resource);".into(),
            warnings: vec![],
            loaded_by: ActorId::from_uuid(uuid::Uuid::from_u128(2)),
            activated_at_ms: Some(1),
            deactivated_at_ms: None,
        }
    }

    #[test]
    fn version_digest_stable_and_covers_every_column() {
        let base = version_digest(&stored()).unwrap();
        assert_eq!(version_digest(&stored()).unwrap(), base);
        let mut changed = Vec::new();
        let mut v = stored();
        v.info.policy_version_id = PolicyVersionId::from_uuid(uuid::Uuid::from_u128(9));
        changed.push(v);
        let mut v = stored();
        v.info.version_no = 2;
        changed.push(v);
        let mut v = stored();
        v.info.hash = PolicyHash([4; 32]);
        changed.push(v);
        let mut v = stored();
        v.source_toml.push(' ');
        changed.push(v);
        let mut v = stored();
        v.cedar_files[0].1.push(' ');
        changed.push(v);
        let mut v = stored();
        v.cedar_files.clear();
        changed.push(v);
        let mut v = stored();
        v.cedar_text.push(' ');
        changed.push(v);
        let mut v = stored();
        v.loaded_by = ActorId::from_uuid(uuid::Uuid::from_u128(9));
        changed.push(v);
        let mut v = stored();
        v.info.created_at_ms += 1;
        changed.push(v);
        for (i, v) in changed.iter().enumerate() {
            assert_ne!(version_digest(v).unwrap(), base, "column {i}");
        }
        // Not covered: activation state, timestamps of (de)activation, warnings, the MAC status.
        let mut same = stored();
        same.info.active = false;
        same.info.mac = MacStatus::Invalid;
        same.activated_at_ms = None;
        same.deactivated_at_ms = Some(5);
        same.warnings.push("w".into());
        assert_eq!(version_digest(&same).unwrap(), base);
    }

    #[test]
    fn cedar_files_encoding_is_canon_json() {
        let files = vec![("a.cedar".to_owned(), "x".to_owned())];
        assert_eq!(
            cedar_files_json(&files),
            serde_json::json!([["a.cedar", "x"]])
        );
        let jv = cedar_files_json_encoding(&files).unwrap();
        // jv: array (0x07) of one element, an array of two strings (0x06 len bytes).
        let mut expected = vec![0x07, 0, 0, 0, 1, 0x07, 0, 0, 0, 2, 0x06, 0, 0, 0, 7];
        expected.extend_from_slice(b"a.cedar");
        expected.extend_from_slice(&[0x06, 0, 0, 0, 1, b'x']);
        assert_eq!(jv, expected);
        assert_eq!(
            cedar_files_json_encoding(&[]).unwrap(),
            vec![0x07, 0, 0, 0, 0]
        );
    }

    #[test]
    fn activated_preset_maps_none_to_custom() {
        for (preset, recorded) in [
            ("balanced", "balanced"),
            ("strict", "strict"),
            ("none", "custom"),
            ("custom", "custom"),
            ("", "custom"),
        ] {
            assert_eq!(activated_preset(preset), recorded, "{preset:?}");
        }
    }

    #[test]
    fn activation_source_names() {
        assert_eq!(
            ActivationSource::NAMES,
            ["startup", "cli", "console", "api", "sighup"]
        );
    }
}
