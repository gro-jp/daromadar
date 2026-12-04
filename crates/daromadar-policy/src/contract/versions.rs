//! `assert_policy_version_store_contract!` cases (spec 07 Tests V2's store half, V3's boot, MAC and digest
//! cases; §9.1, §9.5).

use daromadar_types::ActorId;
use daromadar_types::canon;
use daromadar_types::control_mac::{ControlTable, MacStatus};

use super::{CONTRACT_START_MS, Must, PolicyVersionContractEnv, PolicyVersionTamper, since};
use crate::error::StoreError;
use crate::facts::PolicyAuditFact;
use crate::versions::{ActivationSource, NewPolicyVersion, PolicyVersionInfo};
use crate::vocab::PolicyHash;

/// A version whose hash is `[n; 32]`, loaded by `by` at `CONTRACT_START_MS + n`.
fn version(n: u8, by: ActorId) -> NewPolicyVersion {
    NewPolicyVersion {
        hash: PolicyHash([n; 32]),
        source_toml: format!("version = 1\n# variant {n}\n"),
        cedar_files: vec![],
        cedar_text: format!(
            "@id(\"bal-local-read\")\npermit (principal, action, resource); // {n}"
        ),
        warnings: vec![format!("warning {n}")],
        loaded_by: by,
        at_ms: CONTRACT_START_MS + i64::from(n),
        preset: "balanced".into(),
        source: ActivationSource::Startup,
        builtin: false,
    }
}

fn activated(
    info: &PolicyVersionInfo,
    v: &NewPolicyVersion,
    previous: Option<&PolicyVersionInfo>,
) -> PolicyAuditFact {
    PolicyAuditFact::PolicyActivated {
        policy_version_id: info.policy_version_id,
        version_no: info.version_no,
        hash: info.hash,
        previous_hash: previous.map(|p| p.hash),
        toml_digest: canon::sha256(v.source_toml.as_bytes()),
        previous_version_id: previous.map(|p| p.policy_version_id),
        preset: v.preset.clone(),
        source: v.source,
        warnings: u32::try_from(v.warnings.len()).must("warnings"),
    }
}

/// Spec 07 V2's store half: a new hash is recorded as version 1, made active with a verified MAC, and
/// records one `PolicyActivated` with the given source and no previous version.
pub async fn record_new_version_activates_with_one_fact(env: &dyn PolicyVersionContractEnv) {
    let store = env.store();
    let by = env.actor().await;
    let v = version(1, by);
    let info = store.record_and_activate(v.clone()).await.must("record");
    assert_eq!(
        (info.version_no, info.hash, info.active, info.mac),
        (1, v.hash, true, MacStatus::Valid)
    );
    assert_eq!(info.created_at_ms, v.at_ms);
    assert_eq!(store.active().await.must("active"), Some(info));
    assert_eq!(env.facts().await, vec![activated(&info, &v, None)]);
}

/// Spec 07 §9.1, V2: a second hash becomes version 2 and the active row, naming the previous one; its
/// `preset = "none"` is recorded as `custom` (§9.2).
pub async fn second_hash_moves_active_and_names_previous(env: &dyn PolicyVersionContractEnv) {
    let store = env.store();
    let by = env.actor().await;
    let first = store.record_and_activate(version(1, by)).await.must("v1");
    let before = env.facts().await.len();
    let v2 = NewPolicyVersion {
        preset: "none".into(),
        ..version(2, by)
    };
    let second = store.record_and_activate(v2.clone()).await.must("v2");
    assert_eq!((second.version_no, second.active), (2, true));
    assert_eq!(store.active().await.must("active"), Some(second));
    let recorded = NewPolicyVersion {
        preset: "custom".into(),
        ..v2
    };
    assert_eq!(
        since(env.facts().await, before),
        vec![activated(&second, &recorded, Some(&first))]
    );
    let rows = store.list(10).await.must("list");
    assert_eq!(
        rows.iter().filter(|r| r.active).count(),
        1,
        "exactly one active row"
    );
}

/// Spec 07 V2: re-activating an older stored hash returns that row (idempotent on hash, no new row) and
/// records one `PolicyActivated`.
pub async fn reactivating_older_hash_reuses_row_and_records_one(
    env: &dyn PolicyVersionContractEnv,
) {
    let store = env.store();
    let by = env.actor().await;
    let first = store.record_and_activate(version(1, by)).await.must("v1");
    let second = store.record_and_activate(version(2, by)).await.must("v2");
    let before = env.facts().await.len();
    let again = version(1, by);
    let back = store
        .record_and_activate(again.clone())
        .await
        .must("v1 again");
    assert_eq!(back.policy_version_id, first.policy_version_id);
    assert_eq!((back.version_no, back.active), (1, true));
    assert_eq!(store.list(10).await.must("list").len(), 2, "no new row");
    assert_eq!(
        since(env.facts().await, before),
        vec![activated(&back, &again, Some(&second))]
    );
}

/// Spec 07 §9.1, V2: recording the hash that is already active writes and records nothing.
pub async fn already_active_hash_records_nothing(env: &dyn PolicyVersionContractEnv) {
    let store = env.store();
    let by = env.actor().await;
    let first = store.record_and_activate(version(1, by)).await.must("v1");
    let before = env.facts().await.len();
    let again = store
        .record_and_activate(version(1, by))
        .await
        .must("v1 again");
    assert_eq!(again, first);
    assert_eq!(env.facts().await.len(), before);
}

/// Spec 07 §9.5: while sealed, a non-built-in version fails with KeyUnavailable and nothing changes.
pub async fn sealed_non_builtin_key_unavailable_writes_nothing(env: &dyn PolicyVersionContractEnv) {
    let store = env.store();
    let by = env.actor().await;
    env.set_sealed(true);
    assert_eq!(
        store.record_and_activate(version(1, by)).await,
        Err(StoreError::KeyUnavailable)
    );
    env.set_sealed(false);
    assert_eq!(store.active().await.must("active"), None);
    assert!(store.list(10).await.must("list").is_empty());
    let first = store.record_and_activate(version(2, by)).await.must("v2");
    env.set_sealed(true);
    assert_eq!(
        store.record_and_activate(version(3, by)).await,
        Err(StoreError::KeyUnavailable)
    );
    assert_eq!(
        store.record_and_activate(version(2, by)).await,
        Err(StoreError::KeyUnavailable)
    );
    env.set_sealed(false);
    let active = store.active().await.must("active").must("one active");
    assert_eq!(active.policy_version_id, first.policy_version_id);
    assert_eq!(env.facts().await.len(), 1, "only the unsealed activation");
}

/// Spec 07 V3 boot case: the built-in bundle is recorded while sealed, with `control_mac` NULL and
/// `source = startup`; it reads `KeyUnavailable` sealed and `Missing` unsealed, and records no
/// `ControlMacInvalid`.
pub async fn builtin_recorded_while_sealed_without_mac(env: &dyn PolicyVersionContractEnv) {
    let store = env.store();
    let by = env.actor().await;
    let builtin = NewPolicyVersion {
        builtin: true,
        ..version(9, by)
    };
    env.set_sealed(true);
    let info = store
        .record_and_activate(builtin.clone())
        .await
        .must("builtin");
    assert_eq!(
        (info.version_no, info.active, info.mac),
        (1, true, MacStatus::KeyUnavailable)
    );
    assert_eq!(env.facts().await, vec![activated(&info, &builtin, None)]);
    env.set_sealed(false);
    let stored = store.get(&builtin.hash).await.must("get").must("row");
    assert_eq!(stored.info.mac, MacStatus::Missing);
    assert_eq!(stored.cedar_text, builtin.cedar_text);
    assert_eq!(
        store.active().await.must("active").map(|i| i.mac),
        Some(MacStatus::Missing)
    );
    assert_eq!(
        env.facts().await.len(),
        1,
        "a NULL-MAC row is no MAC finding"
    );
}

/// Spec 07 §9.1: `get` returns the stored text with `mac` from verification; an unknown hash is `None`.
pub async fn get_returns_stored_row(env: &dyn PolicyVersionContractEnv) {
    let store = env.store();
    let by = env.actor().await;
    let v = NewPolicyVersion {
        cedar_files: vec![(
            "custom.cedar".into(),
            "forbid (principal, action, resource);".into(),
        )],
        ..version(1, by)
    };
    let info = store.record_and_activate(v.clone()).await.must("record");
    let stored = store.get(&v.hash).await.must("get").must("row");
    assert_eq!(stored.info, info);
    assert_eq!(stored.source_toml, v.source_toml);
    assert_eq!(stored.cedar_files, v.cedar_files);
    assert_eq!(stored.cedar_text, v.cedar_text);
    assert_eq!(stored.warnings, v.warnings);
    assert_eq!(stored.loaded_by, by);
    assert_eq!(stored.activated_at_ms, Some(v.at_ms));
    assert_eq!(stored.deactivated_at_ms, None);
    assert_eq!(
        store.get(&PolicyHash([0xee; 32])).await.must("get unknown"),
        None
    );
}

/// Spec 07 V3 MAC case: a stored row whose `cedar_text` (or `source_toml`, or `control_mac`) was altered
/// reads `MacStatus::Invalid` and records one `ControlMacInvalid`, once per row.
pub async fn tampered_row_reads_invalid_once(env: &dyn PolicyVersionContractEnv) {
    let store = env.store();
    let by = env.actor().await;
    let edits = [
        PolicyVersionTamper::CedarText("permit (principal, action, resource);".into()),
        PolicyVersionTamper::SourceToml("version = 1\npreset = \"none\"\n".into()),
        PolicyVersionTamper::CedarFiles(vec![(
            "x.cedar".into(),
            "permit (principal, action, resource);".into(),
        )]),
        PolicyVersionTamper::ControlMac(Some([0x66; 32])),
    ];
    for (n, edit) in (1u8..).zip(edits) {
        let v = version(n, by);
        let info = store.record_and_activate(v.clone()).await.must("record");
        env.tamper(info.policy_version_id, edit).await;
        let before = env.facts().await.len();
        let stored = store.get(&v.hash).await.must("get").must("row");
        assert_eq!(stored.info.mac, MacStatus::Invalid, "edit {n}");
        assert_eq!(
            since(env.facts().await, before),
            vec![PolicyAuditFact::ControlMacInvalid {
                table: ControlTable::PolicyVersions,
                row_id: info.policy_version_id.as_uuid(),
                status: MacStatus::Invalid,
            }]
        );
        let again = env.facts().await.len();
        store.get(&v.hash).await.must("get again");
        store.list(10).await.must("list");
        assert_eq!(env.facts().await.len(), again, "recorded once per row");
    }
}

/// Spec 14 INV-21 at store level: a stored row whose MAC verifies `Invalid` is never made active again.
pub async fn invalid_row_is_never_reactivated(env: &dyn PolicyVersionContractEnv) {
    let store = env.store();
    let by = env.actor().await;
    let first = store.record_and_activate(version(1, by)).await.must("v1");
    let second = store.record_and_activate(version(2, by)).await.must("v2");
    env.tamper(
        first.policy_version_id,
        PolicyVersionTamper::CedarText("forged".into()),
    )
    .await;
    let before = env.facts().await.len();
    let back = store
        .record_and_activate(version(1, by))
        .await
        .must("v1 again");
    assert_eq!(
        (back.policy_version_id, back.active, back.mac),
        (first.policy_version_id, false, MacStatus::Invalid)
    );
    assert_eq!(store.active().await.must("active"), Some(second));
    assert_eq!(
        since(env.facts().await, before),
        vec![PolicyAuditFact::ControlMacInvalid {
            table: ControlTable::PolicyVersions,
            row_id: first.policy_version_id.as_uuid(),
            status: MacStatus::Invalid,
        }],
        "no PolicyActivated"
    );
}

/// Spec 07 §9.5: a NULL-MAC row is activated only for a built-in request; asked for as a file policy it
/// stays inactive, reads `Missing` and records one `ControlMacInvalid { status: Missing }`.
pub async fn null_mac_row_activated_only_for_builtin(env: &dyn PolicyVersionContractEnv) {
    let store = env.store();
    let by = env.actor().await;
    let builtin = NewPolicyVersion {
        builtin: true,
        ..version(1, by)
    };
    let row = store
        .record_and_activate(builtin.clone())
        .await
        .must("builtin");
    let second = store.record_and_activate(version(2, by)).await.must("v2");
    let before = env.facts().await.len();
    let as_file = store
        .record_and_activate(version(1, by))
        .await
        .must("as file");
    assert_eq!(
        (as_file.policy_version_id, as_file.active, as_file.mac),
        (row.policy_version_id, false, MacStatus::Missing)
    );
    assert_eq!(store.active().await.must("active"), Some(second));
    assert_eq!(
        since(env.facts().await, before),
        vec![PolicyAuditFact::ControlMacInvalid {
            table: ControlTable::PolicyVersions,
            row_id: row.policy_version_id.as_uuid(),
            status: MacStatus::Missing,
        }]
    );
    let back = store
        .record_and_activate(builtin.clone())
        .await
        .must("builtin again");
    assert!(
        back.active,
        "the built-in request activates the built-in row"
    );
    assert_eq!(
        env.facts().await.last(),
        Some(&activated(&back, &builtin, Some(&second)))
    );
}

/// Spec 07 §9.5: a NULL-MAC row counts as the built-in bundle only when its `cedar_text` also equals the
/// built-in request's. A row with the built-in hash and other text (a database writer's edit, spec 14
/// ADV-04a) is never activated by a built-in request, sealed or not, and records one
/// `ControlMacInvalid { status: Missing }`.
pub async fn null_mac_row_with_other_text_never_activated(env: &dyn PolicyVersionContractEnv) {
    let store = env.store();
    let by = env.actor().await;
    let builtin = NewPolicyVersion {
        builtin: true,
        ..version(1, by)
    };
    let row = store
        .record_and_activate(builtin.clone())
        .await
        .must("builtin");
    let second = store.record_and_activate(version(2, by)).await.must("v2");
    env.tamper(
        row.policy_version_id,
        PolicyVersionTamper::CedarText("permit (principal, action, resource);".into()),
    )
    .await;
    let before = env.facts().await.len();
    env.set_sealed(true);
    let sealed = store
        .record_and_activate(builtin.clone())
        .await
        .must("sealed builtin");
    assert_eq!(
        (sealed.policy_version_id, sealed.active, sealed.mac),
        (row.policy_version_id, false, MacStatus::KeyUnavailable)
    );
    env.set_sealed(false);
    let unsealed = store
        .record_and_activate(builtin)
        .await
        .must("unsealed builtin");
    assert_eq!(
        (unsealed.policy_version_id, unsealed.active, unsealed.mac),
        (row.policy_version_id, false, MacStatus::Missing)
    );
    assert_eq!(store.active().await.must("active"), Some(second));
    assert_eq!(
        since(env.facts().await, before),
        vec![PolicyAuditFact::ControlMacInvalid {
            table: ControlTable::PolicyVersions,
            row_id: row.policy_version_id.as_uuid(),
            status: MacStatus::Missing,
        }],
        "one finding, no PolicyActivated"
    );
}

/// Spec 07 §9.5: while sealed, a built-in request whose hash names a MAC'd row (which cannot be verified
/// now) does not activate it.
pub async fn sealed_builtin_request_never_activates_a_maced_row(
    env: &dyn PolicyVersionContractEnv,
) {
    let store = env.store();
    let by = env.actor().await;
    let first = store.record_and_activate(version(1, by)).await.must("v1");
    let second = store.record_and_activate(version(2, by)).await.must("v2");
    let before = env.facts().await.len();
    env.set_sealed(true);
    let builtin = NewPolicyVersion {
        builtin: true,
        ..version(1, by)
    };
    let info = store
        .record_and_activate(builtin)
        .await
        .must("sealed builtin");
    assert_eq!(
        (info.policy_version_id, info.active, info.mac),
        (first.policy_version_id, false, MacStatus::KeyUnavailable)
    );
    let active = store.active().await.must("active").must("one active");
    assert_eq!(active.policy_version_id, second.policy_version_id);
    env.set_sealed(false);
    assert_eq!(
        env.facts().await.len(),
        before,
        "nothing activated, nothing found"
    );
}

/// Spec 07 §9.1: `list` is newest first and honours its limit.
pub async fn list_newest_first_with_limit(env: &dyn PolicyVersionContractEnv) {
    let store = env.store();
    let by = env.actor().await;
    for n in 1..=3 {
        store
            .record_and_activate(version(n, by))
            .await
            .must("record");
    }
    let two: Vec<u32> = store
        .list(2)
        .await
        .must("list")
        .iter()
        .map(|i| i.version_no)
        .collect();
    assert_eq!(two, vec![3, 2]);
    let all = store.list(10).await.must("list all");
    assert_eq!(
        all.iter().map(|i| i.version_no).collect::<Vec<_>>(),
        vec![3, 2, 1]
    );
    assert!(all.iter().all(|i| i.mac == MacStatus::Valid));
    assert_eq!(all.iter().filter(|i| i.active).count(), 1);
}

/// Generates one `#[test]` per policy version case inside a module `policy_version_store_contract`.
#[doc(hidden)]
#[macro_export]
macro_rules! __policy_version_store_contract_cases {
    ($make_env:expr, $runner:path; $($case:ident),+ $(,)?) => {
        #[allow(unused_imports)]
        mod policy_version_store_contract {
            use super::*;
            $(
                #[test]
                fn $case() {
                    $crate::contract::run_version_case($runner, $make_env, |env| {
                        ::std::boxed::Box::pin($crate::contract::cases::$case(env))
                    });
                }
            )+
        }
    };
}

/// Generates spec 07's policy version store cases (V2's store half; V3's boot, MAC and digest cases) as
/// one `#[test]` per case, in a module `policy_version_store_contract`. Arguments as
/// [`assert_grant_store_contract!`](crate::assert_grant_store_contract), with an
/// `Option<E: PolicyVersionContractEnv>`.
#[macro_export]
macro_rules! assert_policy_version_store_contract {
    ($make_env:expr) => {
        $crate::assert_policy_version_store_contract!($make_env, runner = $crate::contract::default_runner);
    };
    ($make_env:expr, runner = $runner:path) => {
        $crate::__policy_version_store_contract_cases!($make_env, $runner;
            record_new_version_activates_with_one_fact,
            second_hash_moves_active_and_names_previous,
            reactivating_older_hash_reuses_row_and_records_one,
            already_active_hash_records_nothing,
            sealed_non_builtin_key_unavailable_writes_nothing,
            builtin_recorded_while_sealed_without_mac,
            get_returns_stored_row,
            tampered_row_reads_invalid_once,
            invalid_row_is_never_reactivated,
            null_mac_row_activated_only_for_builtin,
            null_mac_row_with_other_text_never_activated,
            sealed_builtin_request_never_activates_a_maced_row,
            list_newest_first_with_limit,
        );
    };
}
