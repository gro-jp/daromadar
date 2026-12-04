//! `assert_provider_state_store_contract!` cases (spec 05 §3.3, §4.10, §10.3, §14.4; spec 13 §6.2).

use daromadar_types::ProviderId;

use super::{CONTRACT_START_MS as T, Must, ProviderStateContractEnv, claude_profile};
use crate::error::{CHECK_VIOLATION, FOREIGN_KEY_VIOLATION, StoreError};
use crate::facts::{CertificationVia, LoginEventState, ProviderAuditFact};
use crate::harness::{LoginDetail, LoginStatusKind};
use crate::quota::{
    CooldownPolicy, ProviderState, ProviderStatusRow, QuotaWindow, RateLimitObservation, RlSource,
    RlStatus, StatusEvent, StatusWindow,
};
use crate::reports::{ClaudeBaseline, InitBaseline, SelfTestKind, SelfTestReport};
use crate::state::{ProviderProfileRow, ProviderStateStore, baseline_digest, certifies};
use crate::types::{AuthMode, ProviderErrorClass, ProviderKind};

const COOLDOWN: CooldownPolicy = CooldownPolicy {
    base_ms: 900_000,
    cap_ms: 14_400_000,
};
const MINUTE: i64 = 60_000;

fn claude() -> ProviderId {
    ProviderId::claude()
}

fn rl(
    window: QuotaWindow,
    status: RlStatus,
    utilization: Option<f64>,
    resets_at_ms: Option<i64>,
    at: i64,
) -> StatusEvent {
    StatusEvent::RateLimit {
        obs: RateLimitObservation {
            window,
            status,
            utilization,
            resets_at_ms,
            source: RlSource::RateLimitEvent,
            observed_at_ms: at,
        },
        cooldown: COOLDOWN,
    }
}

fn gate(class: ProviderErrorClass, canary: bool) -> StatusEvent {
    StatusEvent::GateFailed { class, canary }
}

async fn row_of(
    store: &dyn ProviderStateStore,
    provider: &ProviderId,
    window: &StatusWindow,
) -> Option<ProviderStatusRow> {
    store
        .load_status()
        .await
        .must("load_status")
        .into_iter()
        .find(|r| &r.provider_id == provider && &r.quota_window == window)
}

async fn facts_since(env: &dyn ProviderStateContractEnv, before: usize) -> Vec<ProviderAuditFact> {
    env.facts().await.into_iter().skip(before).collect()
}

fn check_refused(result: Result<(), StoreError>, what: &str) {
    assert_eq!(result, Err(StoreError::backend(CHECK_VIOLATION)), "{what}");
}

fn status_changed(
    window: StatusWindow,
    from: ProviderState,
    to: ProviderState,
    class: Option<ProviderErrorClass>,
) -> ProviderAuditFact {
    ProviderAuditFact::StatusChanged {
        provider_id: claude(),
        window,
        from,
        to,
        last_error_class: class,
        utilization_permille: None,
        resets_at_ms: None,
        backoff_until_ms: None,
    }
}

fn report(mode: SelfTestKind, passed: bool, at_ms: i64) -> SelfTestReport {
    SelfTestReport {
        self_test_id: format!("st-{at_ms}"),
        mode,
        passed,
        failures: if passed {
            vec![]
        } else {
            vec!["canary_refused".into()]
        },
        lockdown: None,
        at_ms,
        auth_mode: AuthMode::Subscription,
        version: Some("2.1.332".into()),
        binary_sha256: Some([7; 32]),
        differences: vec![],
    }
}

/// Spec 05 §3.3, §4.10: a saved row loads back equal; a second save replaces the whole row, every column
/// included; a provider without a row loads `None`.
pub async fn profile_round_trip_replaces_the_whole_row(env: &dyn ProviderStateContractEnv) {
    let store = env.store();
    assert_eq!(store.load_profile(&claude()).await.must("load"), None);
    let row = claude_profile(T);
    store.save_profile(&row).await.must("save");
    assert_eq!(
        store.load_profile(&claude()).await.must("load"),
        Some(row.clone())
    );
    let full = ProviderProfileRow {
        binary_path: Some("/usr/local/share/claude/versions/2.1.332".into()),
        cli_version: Some("2.1.332".into()),
        binary_sha256: Some([7; 32]),
        certified_version: Some("2.1.332".into()),
        certified_binary_sha256: Some([7; 32]),
        certified_at_ms: Some(T + 1),
        init_baseline: Some(InitBaseline::Claude(ClaudeBaseline {
            permission_mode: "default".into(),
            api_key_source: [(AuthMode::Subscription, "none".to_owned())].into(),
            agents: vec!["claude".into(), "web-fetch".into()],
            ..ClaudeBaseline::default()
        })),
        login_status: LoginStatusKind::LoggedIn,
        login_detail: LoginDetail {
            method: Some("subscription".into()),
            expires_at_ms: Some(T + 9),
        },
        context_window_tokens: Some(200_000),
        last_selftest_at_ms: Some(T + 2),
        last_selftest_ok: Some(false),
        last_selftest_report: Some(report(SelfTestKind::Canary, false, T + 2)),
        last_failed_canary_report: Some(report(SelfTestKind::Canary, false, T + 2)),
        updated_at_ms: T + 3,
        ..row
    };
    store.save_profile(&full).await.must("replace");
    assert_eq!(
        env.reader().load_profile(&claude()).await.must("reader"),
        Some(full)
    );
    assert_eq!(
        store
            .load_profile(&ProviderId::codex())
            .await
            .must("load codex"),
        None
    );
}

/// Spec 13 `profile_credential_handle_rule`: `save_profile` accepts `codex` and `claude` with `auth_mode =
/// api_key` and a NULL `credential_handle` and rejects them with a handle set; it rejects `agy`, `api:*`
/// `api_key` profiles and `claude` `oauth_token` with a NULL handle (spec 05 §4.10).
pub async fn profile_credential_handle_rule(env: &dyn ProviderStateContractEnv) {
    let store = env.store();
    let handle = Some("vault://providers/claude-oauth-token".to_owned());
    let cli = |id: ProviderId,
               kind: ProviderKind,
               auth_mode: AuthMode,
               credential_handle: Option<String>| ProviderProfileRow {
        provider_id: id,
        kind,
        auth_mode,
        credential_handle,
        ..claude_profile(T)
    };
    let api = |credential_handle: Option<String>| ProviderProfileRow {
        provider_id: ProviderId::api("anthropic").must("id"),
        kind: ProviderKind::AnthropicMessages,
        auth_mode: AuthMode::ApiKey,
        profile_dir: None,
        credential_handle,
        ..claude_profile(T)
    };
    for row in [
        cli(
            ProviderId::codex(),
            ProviderKind::CodexCli,
            AuthMode::ApiKey,
            None,
        ),
        cli(claude(), ProviderKind::ClaudeCli, AuthMode::ApiKey, None),
        cli(
            ProviderId::agy(),
            ProviderKind::AgyCli,
            AuthMode::ApiKey,
            handle.clone(),
        ),
        cli(
            claude(),
            ProviderKind::ClaudeCli,
            AuthMode::OauthToken,
            handle.clone(),
        ),
        api(Some("vault://providers/anthropic-api-key".into())),
    ] {
        store.save_profile(&row).await.must("accepted row");
        assert_eq!(
            store.load_profile(&row.provider_id).await.must("load"),
            Some(row)
        );
    }
    for (row, what) in [
        (
            cli(
                ProviderId::codex(),
                ProviderKind::CodexCli,
                AuthMode::ApiKey,
                handle.clone(),
            ),
            "codex api_key with a handle",
        ),
        (
            cli(
                claude(),
                ProviderKind::ClaudeCli,
                AuthMode::ApiKey,
                handle.clone(),
            ),
            "claude api_key with a handle",
        ),
        (
            cli(
                ProviderId::agy(),
                ProviderKind::AgyCli,
                AuthMode::ApiKey,
                None,
            ),
            "agy api_key without a handle",
        ),
        (api(None), "api:* api_key without a handle"),
        (
            cli(
                claude(),
                ProviderKind::ClaudeCli,
                AuthMode::OauthToken,
                None,
            ),
            "claude oauth_token without a handle",
        ),
    ] {
        let before = store.load_profile(&row.provider_id).await.must("load");
        check_refused(store.save_profile(&row).await, what);
        assert_eq!(
            store.load_profile(&row.provider_id).await.must("load"),
            before,
            "{what}: unchanged"
        );
    }
}

/// Spec 13 §6.2: every other `provider_profiles` `CHECK` refuses its row with SQLSTATE 23514, writes
/// nothing and records no fact.
pub async fn profile_checks_refuse_and_write_nothing(env: &dyn ProviderStateContractEnv) {
    let store = env.store();
    let base = claude_profile(T);
    store.save_profile(&base).await.must("base");
    let facts = env.facts().await.len();
    let api_base = ProviderProfileRow {
        provider_id: ProviderId::api("ollama").must("id"),
        kind: ProviderKind::OpenAiChat,
        auth_mode: AuthMode::None,
        profile_dir: None,
        ..base.clone()
    };
    let long = "9".repeat(65);
    let bad: Vec<(&str, ProviderProfileRow)> = vec![
        (
            "empty binary_path",
            ProviderProfileRow {
                binary_path: Some(String::new()),
                ..base.clone()
            },
        ),
        (
            "binary_path over 4096",
            ProviderProfileRow {
                binary_path: Some("/".repeat(4097)),
                ..base.clone()
            },
        ),
        (
            "credential_handle pattern",
            ProviderProfileRow {
                auth_mode: AuthMode::OauthToken,
                credential_handle: Some("vault://Providers/k".into()),
                ..base.clone()
            },
        ),
        (
            "cli_version over 64",
            ProviderProfileRow {
                cli_version: Some(long.clone()),
                ..base.clone()
            },
        ),
        (
            "certified_version over 64",
            ProviderProfileRow {
                certified_version: Some(long),
                certified_binary_sha256: Some([1; 32]),
                certified_at_ms: Some(T),
                ..base.clone()
            },
        ),
        (
            "terms_quote_set_version 0",
            ProviderProfileRow {
                terms_ack_at_ms: Some(T),
                terms_digest: Some([1; 32]),
                terms_quote_set_version: Some(0),
                ..base.clone()
            },
        ),
        (
            "context_window_tokens 0",
            ProviderProfileRow {
                context_window_tokens: Some(0),
                ..base.clone()
            },
        ),
        (
            "cli kind of another id",
            ProviderProfileRow {
                kind: ProviderKind::CodexCli,
                ..base.clone()
            },
        ),
        (
            "api kind on a cli id",
            ProviderProfileRow {
                kind: ProviderKind::OpenAiChat,
                profile_dir: None,
                auth_mode: AuthMode::None,
                ..base.clone()
            },
        ),
        (
            "cli kind without profile_dir",
            ProviderProfileRow {
                profile_dir: None,
                ..base.clone()
            },
        ),
        (
            "auth none on a cli kind",
            ProviderProfileRow {
                auth_mode: AuthMode::None,
                ..base.clone()
            },
        ),
        (
            "subscription on an api kind",
            ProviderProfileRow {
                auth_mode: AuthMode::Subscription,
                ..api_base.clone()
            },
        ),
        (
            "api kind with profile_dir",
            ProviderProfileRow {
                profile_dir: Some("/data/x".into()),
                ..api_base.clone()
            },
        ),
        (
            "api kind with binary_path",
            ProviderProfileRow {
                binary_path: Some("/usr/bin/x".into()),
                ..api_base.clone()
            },
        ),
        (
            "oauth_token on codex",
            ProviderProfileRow {
                provider_id: ProviderId::codex(),
                kind: ProviderKind::CodexCli,
                auth_mode: AuthMode::OauthToken,
                credential_handle: Some("vault://providers/x".into()),
                ..base.clone()
            },
        ),
        (
            "certified version without sha",
            ProviderProfileRow {
                certified_version: Some("1".into()),
                certified_at_ms: Some(T),
                ..base.clone()
            },
        ),
        (
            "certified version without time",
            ProviderProfileRow {
                certified_version: Some("1".into()),
                certified_binary_sha256: Some([1; 32]),
                ..base.clone()
            },
        ),
        (
            "terms ack without digest",
            ProviderProfileRow {
                terms_ack_at_ms: Some(T),
                terms_quote_set_version: Some(1),
                ..base.clone()
            },
        ),
        (
            "terms ack without version",
            ProviderProfileRow {
                terms_ack_at_ms: Some(T),
                terms_digest: Some([1; 32]),
                ..base.clone()
            },
        ),
        (
            "self-test time without result",
            ProviderProfileRow {
                last_selftest_at_ms: Some(T),
                ..base.clone()
            },
        ),
        (
            "failed canary report without self-test time",
            ProviderProfileRow {
                last_failed_canary_report: Some(report(SelfTestKind::Canary, false, T)),
                ..base.clone()
            },
        ),
    ];
    for (what, row) in bad {
        let before = store.load_profile(&row.provider_id).await.must("load");
        check_refused(store.save_profile(&row).await, what);
        assert_eq!(
            store.load_profile(&row.provider_id).await.must("load"),
            before,
            "{what}: unchanged"
        );
    }
    assert_eq!(env.facts().await.len(), facts, "no fact from a refused row");
    store
        .save_profile(&api_base)
        .await
        .must("the api base row is valid");
}

/// Spec 05 §14.4, §14.5, spec 13 §6.2: a save that changes the three terms columns records one
/// `provider.terms_acknowledged`; the same columns saved again record nothing; a new acknowledgement (a
/// bumped quote set) records one more.
pub async fn terms_acknowledged_once_per_change(env: &dyn ProviderStateContractEnv) {
    let store = env.store();
    store.save_profile(&claude_profile(T)).await.must("base");
    assert_eq!(env.facts().await, vec![], "a new row without terms");
    let acked = ProviderProfileRow {
        terms_ack_at_ms: Some(T + 1),
        terms_digest: Some([3; 32]),
        terms_quote_set_version: Some(1),
        updated_at_ms: T + 1,
        ..claude_profile(T)
    };
    store.save_profile(&acked).await.must("ack");
    let fact = |d: u8, v: u32| ProviderAuditFact::TermsAcknowledged {
        provider_id: claude(),
        terms_digest: [d; 32],
        quote_set_version: v,
    };
    assert_eq!(env.facts().await, vec![fact(3, 1)]);
    let other_column = ProviderProfileRow {
        cli_version: Some("2.1.332".into()),
        updated_at_ms: T + 2,
        ..acked.clone()
    };
    store
        .save_profile(&other_column)
        .await
        .must("unrelated change");
    assert_eq!(env.facts().await, vec![fact(3, 1)], "terms unchanged");
    let bumped = ProviderProfileRow {
        terms_ack_at_ms: Some(T + 3),
        terms_digest: Some([4; 32]),
        terms_quote_set_version: Some(2),
        ..other_column
    };
    store.save_profile(&bumped).await.must("re-ack");
    assert_eq!(env.facts().await, vec![fact(3, 1), fact(4, 2)]);
    let loaded = store.load_profile(&claude()).await.must("load").must("row");
    assert_eq!(
        loaded.cli_version.as_deref(),
        Some("2.1.332"),
        "the other columns are kept"
    );
}

/// Spec 05 §14.4, spec 08 `provider.login_changed` (Tx with the `provider_profiles` update): a save that
/// changes the login state or the auth mode records one fact with the mapped state; `unknown` records
/// none.
pub async fn login_changed_on_state_or_auth_mode_change(env: &dyn ProviderStateContractEnv) {
    let store = env.store();
    let base = claude_profile(T);
    store.save_profile(&base).await.must("base");
    let with =
        |kind: LoginStatusKind, auth_mode: AuthMode, method: Option<&str>| ProviderProfileRow {
            login_status: kind,
            auth_mode,
            login_detail: LoginDetail {
                method: method.map(str::to_owned),
                expires_at_ms: None,
            },
            ..base.clone()
        };
    let steps = [
        (
            with(
                LoginStatusKind::LoggedIn,
                AuthMode::Subscription,
                Some("subscription"),
            ),
            Some((LoginEventState::LoggedIn, AuthMode::Subscription)),
        ),
        (
            with(
                LoginStatusKind::LoggedIn,
                AuthMode::Subscription,
                Some("claude.ai"),
            ),
            None,
        ),
        (
            with(LoginStatusKind::Unknown, AuthMode::Subscription, None),
            None,
        ),
        (
            with(LoginStatusKind::LoggedOut, AuthMode::Subscription, None),
            Some((LoginEventState::LoggedOut, AuthMode::Subscription)),
        ),
        (
            with(LoginStatusKind::LoggedOut, AuthMode::ApiKey, None),
            Some((LoginEventState::LoggedOut, AuthMode::ApiKey)),
        ),
        (
            with(LoginStatusKind::ApiKey, AuthMode::ApiKey, None),
            Some((LoginEventState::ApiKeySet, AuthMode::ApiKey)),
        ),
        (
            with(LoginStatusKind::KeyringLocked, AuthMode::ApiKey, None),
            Some((LoginEventState::KeyringLocked, AuthMode::ApiKey)),
        ),
    ];
    for (row, want) in steps {
        let before = env.facts().await.len();
        store.save_profile(&row).await.must("save");
        let want: Vec<ProviderAuditFact> = want
            .into_iter()
            .map(|(state, auth_mode)| ProviderAuditFact::LoginChanged {
                provider_id: claude(),
                state,
                auth_mode,
            })
            .collect();
        assert_eq!(
            facts_since(env, before).await,
            want,
            "{:?} {:?}",
            row.login_status,
            row.auth_mode
        );
    }
    // A new row that is already logged in records its state.
    let codex = ProviderProfileRow {
        provider_id: ProviderId::codex(),
        kind: ProviderKind::CodexCli,
        login_status: LoginStatusKind::LoggedIn,
        ..base
    };
    let before = env.facts().await.len();
    store.save_profile(&codex).await.must("codex");
    assert_eq!(
        facts_since(env, before).await,
        vec![ProviderAuditFact::LoginChanged {
            provider_id: ProviderId::codex(),
            state: LoginEventState::LoggedIn,
            auth_mode: AuthMode::Subscription
        }]
    );
}

/// Spec 13 §6.2: `provider_status.provider_id` references `provider_profiles`, so an event that writes a
/// status row of a provider without a profile fails with SQLSTATE 23503 and writes nothing; one that
/// writes nothing succeeds.
pub async fn status_needs_a_profile_row(env: &dyn ProviderStateContractEnv) {
    let store = env.store();
    let codex = ProviderId::codex();
    let gate_failed = store
        .apply(
            &codex,
            gate(ProviderErrorClass::LockdownViolation, false),
            T,
        )
        .await;
    assert_eq!(gate_failed, Err(StoreError::backend(FOREIGN_KEY_VIOLATION)));
    let window = store
        .apply(
            &codex,
            rl(QuotaWindow::FiveHour, RlStatus::Rejected, None, None, T),
            T,
        )
        .await;
    assert_eq!(window, Err(StoreError::backend(FOREIGN_KEY_VIOLATION)));
    store
        .apply(&codex, StatusEvent::TurnOk, T)
        .await
        .must("turn ok writes nothing");
    assert_eq!(store.load_status().await.must("load"), vec![]);
    assert_eq!(env.facts().await, vec![]);
}

/// Spec 05 §4.6 step 3, §10.3, spec 13 `abandon_after_stop_violation_decertifies` (store half): a gate
/// failure moves the `provider` row to `uncertified` with one `provider.status_changed`; a second one
/// writes the row again but records no second fact.
pub async fn gate_failure_decertifies_with_one_fact(env: &dyn ProviderStateContractEnv) {
    let store = env.store();
    store.save_profile(&claude_profile(T)).await.must("profile");
    store
        .apply(
            &claude(),
            gate(ProviderErrorClass::LockdownViolation, false),
            T + 1,
        )
        .await
        .must("violation");
    let row = row_of(store.as_ref(), &claude(), &StatusWindow::Provider)
        .await
        .must("provider row");
    assert_eq!(
        (row.state, row.last_error_class, row.observed_at_ms),
        (
            ProviderState::Uncertified,
            Some(ProviderErrorClass::LockdownViolation),
            T + 1
        )
    );
    let one = vec![status_changed(
        StatusWindow::Provider,
        ProviderState::Available,
        ProviderState::Uncertified,
        Some(ProviderErrorClass::LockdownViolation),
    )];
    assert_eq!(env.facts().await, one);
    store
        .apply(
            &claude(),
            gate(ProviderErrorClass::LockdownViolation, false),
            T + 2,
        )
        .await
        .must("again");
    assert_eq!(
        env.facts().await,
        one,
        "an uncertified row gives no second status_changed"
    );
    let again = row_of(store.as_ref(), &claude(), &StatusWindow::Provider)
        .await
        .must("provider row");
    assert_eq!(
        (again.state, again.observed_at_ms),
        (ProviderState::Uncertified, T + 2)
    );
}

/// Spec 05 Tests `uncertified_survives_auth_failure_and_login` (store half): after a violation, an auth
/// failure of another turn, a `ConfigDrift`, a failed and a passed Static run, a canary that failed with
/// `AuthRequired`, config off and on, and a login, the `provider` row is still `uncertified` with
/// `last_error_class = lockdown_violation` and the violation's `observed_at_ms` (so the canary stays due;
/// while disabled, after config on), also through a new store reader; `login_status` follows the auth
/// events; only a passed canary ends it. The other two halves of that test need code this crate does not
/// have yet and are asserted where it lands, with this event sequence: "not routed until a canary
/// passed" beside `decide()` (§12.2), and "after each event the canary is still due" beside the due
/// check of §4.10.
pub async fn uncertified_survives_auth_failure_and_login(env: &dyn ProviderStateContractEnv) {
    let store = env.store();
    let logged_in = ProviderProfileRow {
        login_status: LoginStatusKind::LoggedIn,
        login_detail: LoginDetail {
            method: Some("subscription".into()),
            expires_at_ms: None,
        },
        ..claude_profile(T)
    };
    store.save_profile(&logged_in).await.must("profile");
    let t1 = T + MINUTE;
    store
        .apply(
            &claude(),
            gate(ProviderErrorClass::LockdownViolation, false),
            t1,
        )
        .await
        .must("violation");
    let held = |state: ProviderState| async move {
        for reader in [env.store(), env.reader()] {
            let row = row_of(reader.as_ref(), &claude(), &StatusWindow::Provider)
                .await
                .must("provider row");
            assert_eq!(
                (row.state, row.last_error_class, row.observed_at_ms),
                (state, Some(ProviderErrorClass::LockdownViolation), t1)
            );
        }
    };
    held(ProviderState::Uncertified).await;
    let login = |want: LoginStatusKind| async move {
        let row = env
            .reader()
            .load_profile(&claude())
            .await
            .must("load")
            .must("row");
        assert_eq!(row.login_status, want);
    };
    let steps: [(StatusEvent, ProviderState); 5] = [
        (
            StatusEvent::AuthFailure {
                class: ProviderErrorClass::AuthRequired,
            },
            ProviderState::Uncertified,
        ),
        (
            gate(ProviderErrorClass::ConfigDrift, false),
            ProviderState::Uncertified,
        ),
        (
            gate(ProviderErrorClass::VersionUncertified, false),
            ProviderState::Uncertified,
        ),
        (
            StatusEvent::SelfTestPassed { canary: false },
            ProviderState::Uncertified,
        ),
        (
            gate(ProviderErrorClass::AuthRequired, true),
            ProviderState::Uncertified,
        ),
    ];
    for (i, (event, state)) in (2..).zip(steps) {
        store
            .apply(&claude(), event, t1 + i * MINUTE)
            .await
            .must("event");
        held(state).await;
    }
    login(LoginStatusKind::LoggedOut).await;
    store
        .apply(&claude(), StatusEvent::ConfigOff, t1 + 10 * MINUTE)
        .await
        .must("off");
    held(ProviderState::Disabled).await;
    store
        .apply(&claude(), StatusEvent::ConfigOn, t1 + 11 * MINUTE)
        .await
        .must("on");
    held(ProviderState::Uncertified).await;
    let relogged = ProviderProfileRow {
        updated_at_ms: t1 + 12 * MINUTE,
        ..logged_in.clone()
    };
    store.save_profile(&relogged).await.must("login refresh");
    store
        .apply(&claude(), StatusEvent::LoginOk, t1 + 12 * MINUTE)
        .await
        .must("login");
    held(ProviderState::Uncertified).await;
    login(LoginStatusKind::LoggedIn).await;
    store
        .apply(
            &claude(),
            StatusEvent::SelfTestPassed { canary: true },
            t1 + 13 * MINUTE,
        )
        .await
        .must("canary");
    let row = row_of(env.reader().as_ref(), &claude(), &StatusWindow::Provider)
        .await
        .must("provider row");
    assert_eq!(
        (row.state, row.last_error_class, row.observed_at_ms),
        (ProviderState::Available, None, t1 + 13 * MINUTE)
    );
    let lv = Some(ProviderErrorClass::LockdownViolation);
    let w = StatusWindow::Provider;
    let login_fact = |state| ProviderAuditFact::LoginChanged {
        provider_id: claude(),
        state,
        auth_mode: AuthMode::Subscription,
    };
    assert_eq!(
        env.facts().await,
        vec![
            login_fact(LoginEventState::LoggedIn),
            status_changed(
                w.clone(),
                ProviderState::Available,
                ProviderState::Uncertified,
                lv
            ),
            login_fact(LoginEventState::LoggedOut),
            status_changed(
                w.clone(),
                ProviderState::Uncertified,
                ProviderState::Disabled,
                lv
            ),
            status_changed(
                w.clone(),
                ProviderState::Disabled,
                ProviderState::Uncertified,
                lv
            ),
            login_fact(LoginEventState::LoggedIn),
            status_changed(
                w,
                ProviderState::Uncertified,
                ProviderState::Available,
                None
            ),
        ]
    );
}

/// Spec 05 §10.3: a rejection without a reset time exhausts the window for `min(base × 2^step, cap)`,
/// doubling per consecutive unknown-reset exhaustion; a successful turn resets the exponent.
pub async fn unknown_reset_cooldown_doubles_and_resets_after_success(
    env: &dyn ProviderStateContractEnv,
) {
    let store = env.store();
    store.save_profile(&claude_profile(T)).await.must("profile");
    let w = StatusWindow::Window(QuotaWindow::FiveHour);
    let mut at = T;
    for (step, minutes) in (1u32..).zip([15, 30, 60, 120, 240, 240]) {
        store
            .apply(
                &claude(),
                rl(
                    QuotaWindow::FiveHour,
                    RlStatus::Rejected,
                    Some(1.0),
                    None,
                    at,
                ),
                at,
            )
            .await
            .must("reject");
        let row = row_of(store.as_ref(), &claude(), &w).await.must("row");
        assert_eq!(
            (row.state, row.cooldown_step, row.source),
            (
                ProviderState::Exhausted,
                step,
                Some(RlSource::CooldownDefault)
            )
        );
        assert_eq!(row.resets_at_ms, Some(at + minutes * MINUTE), "step {step}");
        at = row.resets_at_ms.must("reset") + 1;
    }
    let before = env.facts().await.len();
    store
        .apply(&claude(), StatusEvent::TurnOk, at)
        .await
        .must("turn ok");
    let row = row_of(store.as_ref(), &claude(), &w).await.must("row");
    assert_eq!(
        (
            row.state,
            row.cooldown_step,
            row.resets_at_ms,
            row.utilization
        ),
        (ProviderState::Available, 0, None, None)
    );
    assert_eq!(
        facts_since(env, before).await,
        vec![],
        "the window had already expired: it read as available"
    );
    store
        .apply(
            &claude(),
            rl(
                QuotaWindow::FiveHour,
                RlStatus::Rejected,
                None,
                None,
                at + 1,
            ),
            at + 1,
        )
        .await
        .must("reject");
    let row = row_of(store.as_ref(), &claude(), &w).await.must("row");
    assert_eq!(row.resets_at_ms, Some(at + 1 + 15 * MINUTE));
    let first = env.facts().await.into_iter().next().must("first fact");
    assert_eq!(
        first,
        ProviderAuditFact::StatusChanged {
            provider_id: claude(),
            window: w,
            from: ProviderState::Available,
            to: ProviderState::Exhausted,
            last_error_class: None,
            utilization_permille: Some(1000),
            resets_at_ms: Some(T + 15 * MINUTE),
            backoff_until_ms: None,
        }
    );
}

/// Spec 05 §10.3: rows are per window; a successful turn settles every row of the provider (backoff and
/// exhausted rows become available, counters reset) and leaves other providers' rows alone.
pub async fn turn_ok_settles_every_row_of_the_provider(env: &dyn ProviderStateContractEnv) {
    let store = env.store();
    store.save_profile(&claude_profile(T)).await.must("profile");
    let ollama = ProviderProfileRow {
        provider_id: ProviderId::api("ollama").must("id"),
        kind: ProviderKind::OpenAiChat,
        auth_mode: AuthMode::None,
        profile_dir: None,
        ..claude_profile(T)
    };
    store.save_profile(&ollama).await.must("api profile");
    store
        .apply(
            &ollama.provider_id,
            StatusEvent::TransientError {
                class: ProviderErrorClass::Overloaded,
            },
            T,
        )
        .await
        .must("api backoff");
    store
        .apply(
            &claude(),
            StatusEvent::TransientError {
                class: ProviderErrorClass::Transient,
            },
            T,
        )
        .await
        .must("backoff");
    let backoff = row_of(store.as_ref(), &claude(), &StatusWindow::Provider)
        .await
        .must("row");
    assert_eq!(
        (
            backoff.state,
            backoff.backoff_until_ms,
            backoff.consecutive_failures
        ),
        (ProviderState::Backoff, Some(T + 2_000), 1)
    );
    store
        .apply(
            &claude(),
            rl(
                QuotaWindow::SevenDay,
                RlStatus::Rejected,
                None,
                Some(T + 3_600_000),
                T,
            ),
            T,
        )
        .await
        .must("exhaust");
    store
        .apply(
            &claude(),
            rl(
                QuotaWindow::FiveHour,
                RlStatus::AllowedWarning,
                Some(0.85),
                Some(T + 600_000),
                T,
            ),
            T,
        )
        .await
        .must("warn");
    let before = env.facts().await.len();
    store
        .apply(&claude(), StatusEvent::TurnOk, T + 10)
        .await
        .must("turn ok");
    let rows = store.load_status().await.must("load");
    let state = |p: &ProviderId, w: StatusWindow| {
        rows.iter()
            .find(|r| &r.provider_id == p && r.quota_window == w)
            .map(|r| (r.state, r.consecutive_failures))
    };
    assert_eq!(
        state(&claude(), StatusWindow::Provider),
        Some((ProviderState::Available, 0))
    );
    assert_eq!(
        state(&claude(), StatusWindow::Window(QuotaWindow::SevenDay)),
        Some((ProviderState::Available, 0))
    );
    let warning = rows
        .iter()
        .find(|r| r.quota_window == StatusWindow::Window(QuotaWindow::FiveHour))
        .must("warning row");
    assert_eq!(
        (warning.state, warning.utilization, warning.observed_at_ms),
        (ProviderState::Warning, Some(0.85), T),
        "unchanged, not written"
    );
    assert_eq!(
        state(&ollama.provider_id, StatusWindow::Provider),
        Some((ProviderState::Backoff, 1))
    );
    let mut got: Vec<String> = facts_since(env, before)
        .await
        .iter()
        .map(|f| format!("{f:?}"))
        .collect();
    got.sort();
    let mut want: Vec<String> = [
        status_changed(
            StatusWindow::Provider,
            ProviderState::Backoff,
            ProviderState::Available,
            None,
        ),
        status_changed(
            StatusWindow::Window(QuotaWindow::SevenDay),
            ProviderState::Exhausted,
            ProviderState::Available,
            None,
        ),
    ]
    .iter()
    .map(|f| format!("{f:?}"))
    .collect();
    want.sort();
    assert_eq!(got, want);
}

/// Spec 13 §6.2: a utilization outside 0..=1 (or NaN) breaks the `provider_status` `CHECK`: SQLSTATE
/// 23514, nothing written, no fact.
pub async fn invalid_utilization_writes_nothing(env: &dyn ProviderStateContractEnv) {
    let store = env.store();
    store.save_profile(&claude_profile(T)).await.must("profile");
    let before = env.facts().await;
    for u in [1.5, -0.25, f64::NAN] {
        let result = store
            .apply(
                &claude(),
                rl(
                    QuotaWindow::FiveHour,
                    RlStatus::Rejected,
                    Some(u),
                    Some(T + 1),
                    T,
                ),
                T,
            )
            .await;
        assert_eq!(result, Err(StoreError::backend(CHECK_VIOLATION)), "{u}");
    }
    assert_eq!(store.load_status().await.must("load"), vec![]);
    assert_eq!(env.facts().await, before);
}

/// Spec 13 §6.2 `provider_status.quota_window` CHECK: a `seven_day_model:` label outside
/// `[A-Za-z0-9._-]{1,64}`, from a rate-limit observation or from quota error text, is refused with 23514;
/// nothing is written and no fact recorded.
pub async fn invalid_quota_window_writes_nothing(env: &dyn ProviderStateContractEnv) {
    let store = env.store();
    store.save_profile(&claude_profile(T)).await.must("profile");
    let before = env.facts().await;
    for label in [String::new(), "a b".to_owned(), "x".repeat(65)] {
        let window = QuotaWindow::SevenDayModel(label.clone());
        let events = [
            rl(window.clone(), RlStatus::Rejected, None, Some(T + 1), T),
            StatusEvent::QuotaErrorText {
                window,
                resets_at_ms: Some(T + 1),
                cooldown: COOLDOWN,
            },
        ];
        for event in events {
            let result = store.apply(&claude(), event, T).await;
            assert_eq!(
                result,
                Err(StoreError::backend(CHECK_VIOLATION)),
                "{label:?}"
            );
        }
    }
    assert_eq!(store.load_status().await.must("load"), vec![]);
    assert_eq!(env.facts().await, before);
}

/// Spec 05 §10.3: a disabled `provider` row ignores every event but config on, which makes it
/// `uncertified` until a self-test passes.
pub async fn disabled_ignores_events_until_config_on(env: &dyn ProviderStateContractEnv) {
    let store = env.store();
    store.save_profile(&claude_profile(T)).await.must("profile");
    store
        .apply(&claude(), StatusEvent::ConfigOff, T)
        .await
        .must("off");
    let w = StatusWindow::Provider;
    assert_eq!(
        env.facts().await,
        vec![status_changed(
            w.clone(),
            ProviderState::Available,
            ProviderState::Disabled,
            None
        )]
    );
    for event in [
        StatusEvent::TurnOk,
        StatusEvent::TransientError {
            class: ProviderErrorClass::Transient,
        },
        gate(ProviderErrorClass::LockdownViolation, false),
        StatusEvent::SelfTestPassed { canary: true },
        StatusEvent::LoginOk,
        StatusEvent::ConfigOff,
    ] {
        store.apply(&claude(), event, T + 1).await.must("ignored");
        let row = row_of(store.as_ref(), &claude(), &w).await.must("row");
        assert_eq!(
            (row.state, row.observed_at_ms),
            (ProviderState::Disabled, T)
        );
    }
    store
        .apply(&claude(), StatusEvent::ConfigOn, T + 2)
        .await
        .must("on");
    assert_eq!(
        row_of(store.as_ref(), &claude(), &w)
            .await
            .must("row")
            .state,
        ProviderState::Uncertified
    );
    assert_eq!(env.facts().await.len(), 2);
}

/// Spec 05 Tests `certify_is_one_transaction` (§3.3, §4.10; spec 13 §13): on an `uncertified` provider,
/// `certify` writes the profile row with the certified pair and baseline, the `provider` row's change to
/// `available` with one `provider.status_changed`, and exactly one `provider.version_certified`, the given
/// fact, after it. With a row that breaks a `CHECK`, or with a fact that is not the row's
/// `VersionCertified` (another kind of fact, another provider, another version, another binary), it writes
/// none of them: the status row, the profile row and the facts stay as they were.
pub async fn certify_is_one_transaction(env: &dyn ProviderStateContractEnv) {
    let store = env.store();
    let before = claude_profile(T);
    store.save_profile(&before).await.must("profile");
    store
        .apply(
            &claude(),
            gate(ProviderErrorClass::LockdownViolation, false),
            T + 1,
        )
        .await
        .must("violation");
    let held = row_of(store.as_ref(), &claude(), &StatusWindow::Provider)
        .await
        .must("provider row");
    assert_eq!(held.state, ProviderState::Uncertified);
    let facts_before = env.facts().await;
    assert_eq!(facts_before.len(), 1, "{facts_before:?}");

    let at = T + 2;
    let baseline = InitBaseline::Claude(ClaudeBaseline {
        permission_mode: "default".into(),
        api_key_source: [(AuthMode::Subscription, "none".to_owned())].into(),
        agents: vec!["claude".into()],
        ..ClaudeBaseline::default()
    });
    let certified = ProviderProfileRow {
        binary_path: Some("/usr/local/share/claude/versions/2.1.332".into()),
        cli_version: Some("2.1.332".into()),
        binary_sha256: Some([7; 32]),
        certified_version: Some("2.1.332".into()),
        certified_binary_sha256: Some([7; 32]),
        certified_at_ms: Some(at),
        init_baseline: Some(baseline.clone()),
        last_selftest_at_ms: Some(at),
        last_selftest_ok: Some(true),
        last_selftest_report: Some(report(SelfTestKind::Canary, true, at)),
        last_failed_canary_report: None,
        updated_at_ms: at,
        ..before.clone()
    };
    let fact = ProviderAuditFact::VersionCertified {
        provider_id: claude(),
        version: "2.1.332".into(),
        binary_sha256: [7; 32],
        baseline_digest: baseline_digest(&claude(), &baseline),
        differences: vec![],
        owner_accepted: false,
        actor_id: None,
        via: CertificationVia::Daemon,
    };
    let pass = || StatusEvent::SelfTestPassed { canary: true };

    // Each refused call leaves every table and the facts as they were.
    let unchanged = |what: &'static str| async move {
        for reader in [env.store(), env.reader()] {
            assert_eq!(
                reader.load_profile(&claude()).await.must("load"),
                Some(claude_profile(T)),
                "{what}: profile row"
            );
            let row = row_of(reader.as_ref(), &claude(), &StatusWindow::Provider)
                .await
                .must("provider row");
            assert_eq!(
                (row.state, row.observed_at_ms),
                (ProviderState::Uncertified, T + 1),
                "{what}: status row"
            );
        }
        assert_eq!(env.facts().await.len(), 1, "{what}: facts");
    };
    // The certified pair stays intact, so the fact is the row's and only the CHECK can refuse the call.
    let broken = ProviderProfileRow {
        cli_version: Some("9".repeat(65)),
        ..certified.clone()
    };
    assert!(certifies(&broken, &fact), "the fact rule must pass");
    assert!(
        broken.constraint_violation().is_some(),
        "the row must break a CHECK"
    );
    check_refused(
        store.certify(&broken, pass(), at, fact.clone()).await,
        "a row that breaks a CHECK",
    );
    unchanged("broken row").await;
    let refused_facts = [
        (
            "another kind of fact",
            ProviderAuditFact::SelfTest {
                provider_id: claude(),
                kind: SelfTestKind::Canary,
                passed: true,
                version: "2.1.332".into(),
                binary_sha256: [7; 32],
                failures: vec![],
            },
        ),
        ("another provider", {
            let mut f = fact.clone();
            if let ProviderAuditFact::VersionCertified { provider_id, .. } = &mut f {
                *provider_id = ProviderId::codex();
            }
            f
        }),
        ("another version", {
            let mut f = fact.clone();
            if let ProviderAuditFact::VersionCertified { version, .. } = &mut f {
                *version = "2.1.333".into();
            }
            f
        }),
        ("another binary", {
            let mut f = fact.clone();
            if let ProviderAuditFact::VersionCertified { binary_sha256, .. } = &mut f {
                *binary_sha256 = [8; 32];
            }
            f
        }),
    ];
    for (what, wrong) in refused_facts {
        check_refused(store.certify(&certified, pass(), at, wrong).await, what);
        unchanged(what).await;
    }

    store
        .certify(&certified, pass(), at, fact.clone())
        .await
        .must("certify");
    for reader in [env.store(), env.reader()] {
        assert_eq!(
            reader.load_profile(&claude()).await.must("load"),
            Some(certified.clone())
        );
        let row = row_of(reader.as_ref(), &claude(), &StatusWindow::Provider)
            .await
            .must("provider row");
        assert_eq!(
            (row.state, row.last_error_class, row.observed_at_ms),
            (ProviderState::Available, None, at)
        );
    }
    assert_eq!(
        facts_since(env, facts_before.len()).await,
        vec![
            status_changed(
                StatusWindow::Provider,
                ProviderState::Uncertified,
                ProviderState::Available,
                None
            ),
            fact,
        ]
    );
}
