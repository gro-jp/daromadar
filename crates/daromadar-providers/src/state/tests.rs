//! Unit tests of the profile row and the mem store beyond the contract cases: `apply_sync` under a
//! caller's lock (the decertification `abandon_turn` writes, spec 13 §12), `apply_sync_with` writing only
//! after the caller's commit, `certify`'s fact rule and its foreign key, the `config_digest` and
//! `baseline_digest` encodings and the `credential_handle` pattern.

use std::sync::Mutex;

use daromadar_types::canon;

use super::*;
use crate::contract::{CONTRACT_START_MS as T, block_on, claude_profile};
use crate::quota::ProviderState;

fn violation() -> StatusEvent {
    StatusEvent::GateFailed {
        class: ProviderErrorClass::LockdownViolation,
        canary: false,
    }
}

#[test]
fn apply_sync_decertifies_under_a_callers_lock_with_one_fact() {
    let store = MemProviderStateStore::new();
    block_on(store.save_profile(&claude_profile(T))).unwrap();
    // The caller's own lock (spec 13's MemControlStore) is held across the call: apply_sync takes only
    // the store's lock and never awaits.
    let caller = Mutex::new(());
    let guard = caller.lock().unwrap();
    let facts = store
        .apply_sync(&ProviderId::claude(), violation(), T + 1)
        .unwrap();
    drop(guard);
    assert_eq!(
        facts,
        vec![ProviderAuditFact::StatusChanged {
            provider_id: ProviderId::claude(),
            window: StatusWindow::Provider,
            from: ProviderState::Available,
            to: ProviderState::Uncertified,
            last_error_class: Some(ProviderErrorClass::LockdownViolation),
            utilization_permille: None,
            resets_at_ms: None,
            backoff_until_ms: None,
        }]
    );
    assert_eq!(
        store.facts(),
        vec![],
        "the caller appends the facts; the store records none"
    );
    let rows = block_on(store.load_status()).unwrap();
    assert_eq!((rows.len(), rows[0].state), (1, ProviderState::Uncertified));
    // An already uncertified row: written again (the violation's time moves) but no second fact.
    assert_eq!(
        store
            .apply_sync(&ProviderId::claude(), violation(), T + 2)
            .unwrap(),
        vec![]
    );
    assert_eq!(
        block_on(store.load_status()).unwrap()[0].observed_at_ms,
        T + 2
    );
    // A disabled row stays disabled.
    let disabled = MemProviderStateStore::new();
    block_on(disabled.save_profile(&claude_profile(T))).unwrap();
    disabled
        .apply_sync(&ProviderId::claude(), StatusEvent::ConfigOff, T)
        .unwrap();
    assert_eq!(
        disabled
            .apply_sync(&ProviderId::claude(), violation(), T + 1)
            .unwrap(),
        vec![]
    );
    assert_eq!(
        block_on(disabled.load_status()).unwrap()[0].state,
        ProviderState::Disabled
    );
    // No profile row: the foreign key refuses it.
    assert_eq!(
        MemProviderStateStore::new().apply_sync(&ProviderId::claude(), violation(), T),
        Err(StoreError::backend(FOREIGN_KEY_VIOLATION))
    );
}

#[test]
fn apply_sync_with_writes_only_after_the_callers_commit() {
    let store = MemProviderStateStore::new();
    let logged_in = ProviderProfileRow {
        login_status: LoginStatusKind::LoggedIn,
        ..claude_profile(T)
    };
    block_on(store.save_profile(&logged_in)).unwrap();
    store.drain_facts();
    let claude = ProviderId::claude();
    let auth = || StatusEvent::AuthFailure {
        class: ProviderErrorClass::AuthRequired,
    };
    // The caller's commit (its audit append) fails: neither the status row nor the logout is written.
    let mut seen = Vec::new();
    let failed = store
        .apply_sync_with(&claude, auth(), T + 1, |facts| {
            seen = facts.to_vec();
            Err("audit append failed")
        })
        .unwrap();
    assert_eq!(failed, Err("audit append failed"));
    assert_eq!(seen.len(), 2, "status_changed and login_changed: {seen:?}");
    assert_eq!(block_on(store.load_status()).unwrap(), vec![]);
    assert_eq!(
        block_on(store.load_profile(&claude)).unwrap().unwrap(),
        logged_in
    );
    assert_eq!(store.facts(), vec![]);
    // The commit succeeds: the change is written and its facts come back, none recorded by the store.
    let written = store
        .apply_sync_with(&claude, auth(), T + 2, |facts| {
            assert_eq!(facts, seen.as_slice());
            Ok::<(), &str>(())
        })
        .unwrap()
        .unwrap();
    assert_eq!(written, seen);
    let rows = block_on(store.load_status()).unwrap();
    assert_eq!(
        (rows.len(), rows[0].state),
        (1, ProviderState::AuthRequired)
    );
    assert_eq!(
        block_on(store.load_profile(&claude))
            .unwrap()
            .unwrap()
            .login_status,
        LoginStatusKind::LoggedOut
    );
    assert_eq!(store.facts(), vec![]);
    // A store error runs no commit.
    let mut called = false;
    let refused = MemProviderStateStore::new().apply_sync_with(&claude, violation(), T, |_| {
        called = true;
        Ok::<(), &str>(())
    });
    assert_eq!(refused, Err(StoreError::backend(FOREIGN_KEY_VIOLATION)));
    assert!(!called);
}

#[test]
fn drain_hands_over_the_recorded_facts_once() {
    let store = MemProviderStateStore::new();
    let row = ProviderProfileRow {
        login_status: LoginStatusKind::LoggedIn,
        ..claude_profile(T)
    };
    block_on(store.save_profile(&row)).unwrap();
    block_on(store.apply(
        &ProviderId::claude(),
        StatusEvent::AuthFailure {
            class: ProviderErrorClass::KeyringLocked,
        },
        T + 1,
    ))
    .unwrap();
    let drained = store.drain_facts();
    assert_eq!(
        drained.len(),
        3,
        "logged in, auth_required, keyring_locked: {drained:?}"
    );
    assert_eq!(store.drain_facts(), vec![]);
    let profile = block_on(store.load_profile(&ProviderId::claude()))
        .unwrap()
        .unwrap();
    assert_eq!(
        (profile.login_status, profile.updated_at_ms),
        (LoginStatusKind::KeyringLocked, T + 1)
    );
    // An API provider's auth failure leaves its profile's login state alone.
    let api = ProviderProfileRow {
        provider_id: ProviderId::api("anthropic").unwrap(),
        kind: ProviderKind::AnthropicMessages,
        auth_mode: AuthMode::ApiKey,
        profile_dir: None,
        credential_handle: Some("vault://providers/anthropic-api-key".into()),
        login_status: LoginStatusKind::ApiKey,
        ..claude_profile(T)
    };
    block_on(store.save_profile(&api)).unwrap();
    store.drain_facts();
    block_on(store.apply(
        &api.provider_id,
        StatusEvent::AuthFailure {
            class: ProviderErrorClass::AuthRequired,
        },
        T + 2,
    ))
    .unwrap();
    assert_eq!(
        block_on(store.load_profile(&api.provider_id))
            .unwrap()
            .unwrap()
            .login_status,
        LoginStatusKind::ApiKey
    );
    assert_eq!(store.drain_facts().len(), 1, "only the status change");
}

#[test]
fn config_digest_follows_section_4_4() {
    let id = ProviderId::claude();
    let snapshot = serde_json::json!({"b": 1, "a": "x"});
    let mut e = canon::Encoder::new("daromadar.provider.config.v1").unwrap();
    e.field(1, canon::Value::Str("claude"))
        .unwrap()
        .field(2, canon::Value::Json(&snapshot))
        .unwrap();
    assert_eq!(config_digest(&id, &snapshot), canon::sha256(&e.finish()));
    let decoded = canon::decode(&{
        let mut e = canon::Encoder::new(CONFIG_DIGEST_DOMAIN).unwrap();
        e.field(1, canon::Value::Str("claude")).unwrap();
        e.finish()
    })
    .unwrap();
    assert_eq!(decoded.domain, "daromadar.provider.config.v1");
    // key order does not matter (canon sorts object keys); the provider id does
    assert_eq!(
        config_digest(&id, &serde_json::json!({"a": "x", "b": 1})),
        config_digest(&id, &snapshot)
    );
    assert_ne!(
        config_digest(&ProviderId::codex(), &snapshot),
        config_digest(&id, &snapshot)
    );
}

#[test]
fn baseline_digest_follows_section_4_4() {
    use crate::reports::ClaudeBaseline;
    let id = ProviderId::claude();
    let baseline = InitBaseline::Claude(ClaudeBaseline {
        permission_mode: "default".into(),
        api_key_source: [(AuthMode::Subscription, "none".to_owned())].into(),
        agents: vec!["claude".into()],
        ..ClaudeBaseline::default()
    });
    let json = serde_json::to_value(&baseline).unwrap();
    assert_eq!(json["kind"], "claude_cli", "the column's JSON form: {json}");
    let mut e = canon::Encoder::new("daromadar.provider.baseline.v1").unwrap();
    e.field(1, canon::Value::Str("claude"))
        .unwrap()
        .field(2, canon::Value::Json(&json))
        .unwrap();
    let bytes = e.finish();
    assert_eq!(baseline_digest(&id, &baseline), canon::sha256(&bytes));
    let decoded = canon::decode(&bytes).unwrap();
    assert_eq!(decoded.domain, BASELINE_DIGEST_DOMAIN);
    assert_eq!(
        decoded
            .fields
            .iter()
            .map(|(tag, _)| *tag)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    // the provider id and every baseline field count; it is not the config digest's encoding
    assert_ne!(
        baseline_digest(&ProviderId::codex(), &baseline),
        baseline_digest(&id, &baseline)
    );
    let mut other = baseline.claude().unwrap().clone();
    other.agents.push("web-fetch".into());
    assert_ne!(
        baseline_digest(&id, &InitBaseline::Claude(other)),
        baseline_digest(&id, &baseline)
    );
    assert_ne!(baseline_digest(&id, &baseline), config_digest(&id, &json));
}

#[test]
fn certify_refuses_a_fact_that_is_not_the_rows() {
    let row = ProviderProfileRow {
        certified_version: Some("2.1.332".into()),
        certified_binary_sha256: Some([7; 32]),
        certified_at_ms: Some(T),
        ..claude_profile(T)
    };
    let fact = |provider_id: ProviderId, version: &str, sha: [u8; 32]| {
        ProviderAuditFact::VersionCertified {
            provider_id,
            version: version.into(),
            binary_sha256: sha,
            baseline_digest: [0; 32],
            differences: vec![],
            owner_accepted: true,
            actor_id: None,
            via: crate::facts::CertificationVia::Cli,
        }
    };
    assert!(certifies(
        &row,
        &fact(ProviderId::claude(), "2.1.332", [7; 32])
    ));
    assert!(!certifies(
        &row,
        &fact(ProviderId::agy(), "2.1.332", [7; 32])
    ));
    assert!(!certifies(
        &row,
        &fact(ProviderId::claude(), "2.1.33", [7; 32])
    ));
    assert!(!certifies(
        &row,
        &fact(ProviderId::claude(), "2.1.332", [6; 32])
    ));
    // a row without a certified pair certifies nothing
    assert!(!certifies(
        &claude_profile(T),
        &fact(ProviderId::claude(), "2.1.332", [7; 32])
    ));
    assert!(!certifies(
        &row,
        &ProviderAuditFact::TermsAcknowledged {
            provider_id: ProviderId::claude(),
            terms_digest: [7; 32],
            quote_set_version: 1,
        }
    ));
}

#[test]
fn certify_of_a_new_provider_writes_the_profile_and_its_status_row() {
    // The status row's foreign key is satisfied by the row saved in the same change.
    let store = MemProviderStateStore::new();
    let row = ProviderProfileRow {
        certified_version: Some("2.1.332".into()),
        certified_binary_sha256: Some([7; 32]),
        certified_at_ms: Some(T),
        ..claude_profile(T)
    };
    let fact = ProviderAuditFact::VersionCertified {
        provider_id: ProviderId::claude(),
        version: "2.1.332".into(),
        binary_sha256: [7; 32],
        baseline_digest: [0; 32],
        differences: vec![],
        owner_accepted: false,
        actor_id: None,
        via: crate::facts::CertificationVia::Daemon,
    };
    block_on(store.certify(&row, violation(), T, fact.clone())).unwrap();
    assert_eq!(
        block_on(store.load_profile(&ProviderId::claude())).unwrap(),
        Some(row)
    );
    let rows = block_on(store.load_status()).unwrap();
    assert_eq!((rows.len(), rows[0].state), (1, ProviderState::Uncertified));
    let facts = store.facts();
    assert_eq!(facts.len(), 2, "status_changed, then the fact: {facts:?}");
    assert_eq!(facts[1], fact);
}

#[test]
fn credential_handle_pattern() {
    for good in [
        "vault://providers/claude-oauth-token",
        "vault://a/b",
        "vault://p_1-x/name.v2",
        &format!("vault://{}/{}", "a".repeat(63), "b".repeat(127)),
    ] {
        assert!(is_valid_credential_handle(good), "{good}");
    }
    for bad in [
        "",
        "vault://",
        "vault://providers",
        "vault://providers/",
        "vault:///name",
        "vault://Providers/k",
        "vault://providers/K",
        "vault://_p/k",
        "vault://p/.k",
        "vault://p/k/l",
        "vault://p.q/k",
        "https://p/k",
        &format!("vault://{}/k", "a".repeat(64)),
        &format!("vault://p/{}", "b".repeat(128)),
    ] {
        assert!(!is_valid_credential_handle(bad), "{bad}");
    }
}

#[test]
fn login_status_from_columns() {
    let mut row = claude_profile(T);
    assert_eq!(
        row.login(),
        LoginStatus::Unknown {
            detail: String::new()
        }
    );
    row.login_status = LoginStatusKind::LoggedIn;
    row.login_detail = LoginDetail {
        method: Some("subscription".into()),
        expires_at_ms: Some(9),
    };
    assert_eq!(
        row.login(),
        LoginStatus::LoggedIn {
            method: "subscription".into(),
            expires_at_ms: Some(9)
        }
    );
    for (kind, status) in [
        (LoginStatusKind::LoggedOut, LoginStatus::LoggedOut),
        (LoginStatusKind::KeyringLocked, LoginStatus::KeyringLocked),
        (
            LoginStatusKind::ApiKey,
            LoginStatus::ApiKey { handle: None },
        ),
    ] {
        row.login_status = kind;
        assert_eq!(row.login(), status);
        let (back, _) = status.to_columns();
        assert_eq!(back, kind);
    }
}

#[test]
fn each_check_has_a_name() {
    let mut row = claude_profile(T);
    assert_eq!(row.constraint_violation(), None);
    row.context_window_tokens = Some(-1);
    assert_eq!(
        row.constraint_violation(),
        Some("context_window_tokens > 0")
    );
    row.context_window_tokens = Some(1);
    row.binary_path = Some("é".repeat(4096));
    assert_eq!(
        row.constraint_violation(),
        None,
        "length counts characters, as PostgreSQL's length()"
    );
}
