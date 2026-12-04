//! Provider persistence (spec 05 §3.3, §4.10, §10.1): the `provider_profiles` row, the
//! [`ProviderStateStore`] trait over `provider_profiles` and `provider_status`, and its in-memory
//! implementation [`MemProviderStateStore`].
//!
//! Both tables are per installation (no `workspace_id`): there is one dedicated vendor profile per
//! vendor. `daromadar-store-pg` implements the trait over the two tables (spec 13); the mem store
//! mirrors spec 13's `CHECK`s and foreign key with the same SQLSTATEs, so the fast tier and the
//! PostgreSQL contract agree.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use daromadar_types::canon::{self, Encoder, Value};
use daromadar_types::{EpochMs, ProviderId};

use crate::error::{CHECK_VIOLATION, FOREIGN_KEY_VIOLATION, StoreError};
use crate::facts::{LoginEventState, ProviderAuditFact, utilization_permille};
use crate::harness::{LoginDetail, LoginStatus, LoginStatusKind};
use crate::quota::{EventTarget, ProviderStatusRow, StatusEvent, StatusWindow, transition};
use crate::reports::{InitBaseline, SelfTestReport};
use crate::types::{AuthMode, ProviderErrorClass, ProviderKind};

/// The canon domain of the profile's `config_digest` (spec 00 §10.4).
pub const CONFIG_DIGEST_DOMAIN: &str = "daromadar.provider.config.v1";

/// The canon domain of the `baseline_digest` that `provider.version_certified` carries (spec 00 §10.4,
/// spec 05 §4.4).
pub const BASELINE_DIGEST_DOMAIN: &str = "daromadar.provider.baseline.v1";

/// The only trait over `daromadar.provider_profiles` and `daromadar.provider_status` (spec 05 §3.3).
/// Each change records its [`ProviderAuditFact`]s in the change's own transaction: `apply` records
/// `provider.status_changed` for every row whose state changed (and `provider.login_changed` when an
/// auth failure logs a CLI provider out); `save_profile` records `provider.terms_acknowledged` when the
/// three terms columns change and `provider.login_changed` when the login state or the auth mode changes;
/// `certify` records what `save_profile` and `apply` record, then the caller's
/// `provider.version_certified`.
#[async_trait::async_trait]
pub trait ProviderStateStore: Send + Sync {
    /// Every status row.
    async fn load_status(&self) -> Result<Vec<ProviderStatusRow>, StoreError>;
    /// Runs the §10.3 state machine for `event` on the provider's rows, on the locked rows, with
    /// `now_ms` as the time. A provider without a profile row → `Backend { sqlstate: "23503" }`.
    async fn apply(
        &self,
        provider: &ProviderId,
        event: StatusEvent,
        now_ms: EpochMs,
    ) -> Result<(), StoreError>;
    /// The provider's profile row.
    async fn load_profile(
        &self,
        provider: &ProviderId,
    ) -> Result<Option<ProviderProfileRow>, StoreError>;
    /// Inserts or replaces the whole row (callers read it with `load_profile` first and change only their
    /// columns). A row that breaks a spec 13 `CHECK` → `Backend { sqlstate: "23514" }`, nothing written.
    async fn save_profile(&self, row: &ProviderProfileRow) -> Result<(), StoreError>;
    /// A certification (§4.10), the only write of one: `save_profile(row)`, `apply(&row.provider_id,
    /// event, now_ms)` and `fact` in ONE transaction, with the facts `save_profile` and `apply` record and
    /// then `fact`. `row` carries the new certified pair, `certified_at_ms`, `init_baseline`, the self-test
    /// columns and a cleared `last_failed_canary_report`; `event` is §10.3's "self-test pass"
    /// (`SelfTestPassed { canary: true }` for a CLI provider). `fact` must be the
    /// [`ProviderAuditFact::VersionCertified`] of `row`'s provider and certified pair ([`certifies`]), the
    /// one record of its `owner_accepted`, `actor_id` and `via`. Any failure writes nothing (no profile row,
    /// no status change, no fact): a row that breaks a spec 13 `CHECK` and a refused `fact` → `Backend {
    /// sqlstate: "23514" }`; a status row the event cannot write → the error `apply` returns.
    async fn certify(
        &self,
        row: &ProviderProfileRow,
        event: StatusEvent,
        now_ms: EpochMs,
        fact: ProviderAuditFact,
    ) -> Result<(), StoreError>;
}

/// `true` when `fact` is the `provider.version_certified` of `row`: a
/// [`ProviderAuditFact::VersionCertified`] for `row`'s provider whose version and binary SHA-256 equal
/// `row`'s certified pair. [`ProviderStateStore::certify`] refuses any other fact (spec 05 §3.3).
pub fn certifies(row: &ProviderProfileRow, fact: &ProviderAuditFact) -> bool {
    match fact {
        ProviderAuditFact::VersionCertified {
            provider_id,
            version,
            binary_sha256,
            ..
        } => {
            *provider_id == row.provider_id
                && row.certified_version.as_deref() == Some(version.as_str())
                && row.certified_binary_sha256 == Some(*binary_sha256)
        }
        _ => false,
    }
}

/// One `provider_profiles` row (spec 05 §4.10, spec 13 §6.2), one field per column under the column
/// names.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderProfileRow {
    /// Primary key.
    pub provider_id: ProviderId,
    /// CLI kinds only for ids `claude`/`codex`/`agy` (`kind = provider_id || '_cli'`), API kinds only for
    /// `api:<name>`.
    pub kind: ProviderKind,
    /// The auth mode.
    pub auth_mode: AuthMode,
    /// `<data>/providers/<name>/`; set exactly for CLI kinds.
    pub profile_dir: Option<String>,
    /// The resolved absolute path (§4.3); `None` for API kinds.
    pub binary_path: Option<String>,
    /// The vault handle for `oauth_token`, and for `api_key` on `agy_cli` and the API kinds; `None`
    /// otherwise, including `api_key` on `claude_cli` / `codex_cli`.
    pub credential_handle: Option<String>,
    /// The `routing.toml` `[providers.<id>]` table applied at boot; display and audit only.
    pub config_snapshot: serde_json::Value,
    /// [`config_digest`] of `config_snapshot`.
    pub config_digest: [u8; 32],
    /// The version observed at the last resolution; `None` for API kinds.
    pub cli_version: Option<String>,
    /// The SHA-256 observed at the last resolution; `None` for API kinds.
    pub binary_sha256: Option<[u8; 32]>,
    /// The last version whose self-test passed.
    pub certified_version: Option<String>,
    /// SHA-256 of that binary.
    pub certified_binary_sha256: Option<[u8; 32]>,
    /// Set exactly with `certified_version`.
    pub certified_at_ms: Option<EpochMs>,
    /// The certified init baseline.
    pub init_baseline: Option<InitBaseline>,
    /// The vendor-reported login state.
    pub login_status: LoginStatusKind,
    /// `method` and `expires_at_ms`; never credentials.
    pub login_detail: LoginDetail,
    /// When the terms were acknowledged.
    pub terms_ack_at_ms: Option<EpochMs>,
    /// The digest of the quote set accepted.
    pub terms_digest: Option<[u8; 32]>,
    /// The version of the quote set accepted.
    pub terms_quote_set_version: Option<u32>,
    /// The owner's override of the context window (> 0).
    pub context_window_tokens: Option<i64>,
    /// The last self-test of either kind.
    pub last_selftest_at_ms: Option<EpochMs>,
    /// Set exactly with `last_selftest_at_ms`.
    pub last_selftest_ok: Option<bool>,
    /// The last self-test's report.
    pub last_selftest_report: Option<SelfTestReport>,
    /// The report of the last failed canary; set only by a failed canary, cleared only by a passed one.
    pub last_failed_canary_report: Option<SelfTestReport>,
    /// When the row was last written.
    pub updated_at_ms: EpochMs,
}

impl ProviderProfileRow {
    /// The login state as [`LoginStatus`] (the detail of `Unknown` is not stored, so it is empty).
    pub fn login(&self) -> LoginStatus {
        match self.login_status {
            LoginStatusKind::LoggedIn => LoginStatus::LoggedIn {
                method: self.login_detail.method.clone().unwrap_or_default(),
                expires_at_ms: self.login_detail.expires_at_ms,
            },
            LoginStatusKind::LoggedOut => LoginStatus::LoggedOut,
            LoginStatusKind::KeyringLocked => LoginStatus::KeyringLocked,
            LoginStatusKind::ApiKey => LoginStatus::ApiKey {
                handle: self.credential_handle.clone(),
            },
            LoginStatusKind::Unknown => LoginStatus::Unknown {
                detail: String::new(),
            },
        }
    }

    /// The spec 13 `provider_profiles` `CHECK` this row breaks, if any (the id, kind and auth mode
    /// patterns hold by construction).
    pub fn constraint_violation(&self) -> Option<&'static str> {
        let cli = self.kind.is_cli();
        let api_key_by_vendor = self.auth_mode == AuthMode::ApiKey
            && matches!(self.kind, ProviderKind::ClaudeCli | ProviderKind::CodexCli);
        let chars = |s: &Option<String>| s.as_deref().map(|s| s.chars().count());
        let rules: [(bool, &'static str); 21] = [
            (
                chars(&self.binary_path).is_none_or(|n| (1..=4096).contains(&n)),
                "length(binary_path) BETWEEN 1 AND 4096",
            ),
            (
                self.credential_handle
                    .as_deref()
                    .is_none_or(is_valid_credential_handle),
                "credential_handle ~ '^vault://…'",
            ),
            (
                chars(&self.cli_version).is_none_or(|n| n <= 64),
                "length(cli_version) <= 64",
            ),
            (
                chars(&self.certified_version).is_none_or(|n| n <= 64),
                "length(certified_version) <= 64",
            ),
            (
                self.terms_quote_set_version.is_none_or(|v| v >= 1),
                "terms_quote_set_version >= 1",
            ),
            (
                self.context_window_tokens.is_none_or(|t| t > 0),
                "context_window_tokens > 0",
            ),
            (
                self.provider_id.is_api()
                    == matches!(
                        self.kind,
                        ProviderKind::AnthropicMessages | ProviderKind::OpenAiChat
                    ),
                "(provider_id LIKE 'api:%') = (kind IN API kinds)",
            ),
            (
                self.kind.fits(&self.provider_id),
                "provider_id LIKE 'api:%' OR kind = provider_id || '_cli'",
            ),
            (
                cli == self.profile_dir.is_some(),
                "(kind IN CLI kinds) = (profile_dir IS NOT NULL)",
            ),
            (
                cli || self.binary_path.is_none(),
                "kind IN CLI kinds OR binary_path IS NULL",
            ),
            (
                !matches!(self.auth_mode, AuthMode::ApiKey | AuthMode::OauthToken)
                    || self.credential_handle.is_some()
                    || api_key_by_vendor,
                "auth_mode NOT IN ('api_key','oauth_token') OR credential_handle IS NOT NULL OR vendor-stored api_key",
            ),
            (
                !api_key_by_vendor || self.credential_handle.is_none(),
                "vendor-stored api_key has no credential_handle",
            ),
            (
                self.auth_mode != AuthMode::OauthToken || self.kind == ProviderKind::ClaudeCli,
                "auth_mode <> 'oauth_token' OR kind = 'claude_cli'",
            ),
            (
                self.auth_mode != AuthMode::Subscription || cli,
                "auth_mode <> 'subscription' OR kind IN CLI kinds",
            ),
            (
                self.auth_mode != AuthMode::None || !cli,
                "auth_mode <> 'none' OR kind IN API kinds",
            ),
            (
                self.certified_version.is_none() == self.certified_binary_sha256.is_none(),
                "(certified_version IS NULL) = (certified_binary_sha256 IS NULL)",
            ),
            (
                self.certified_version.is_none() == self.certified_at_ms.is_none(),
                "(certified_version IS NULL) = (certified_at_ms IS NULL)",
            ),
            (
                self.terms_ack_at_ms.is_none() == self.terms_digest.is_none(),
                "(terms_ack_at_ms IS NULL) = (terms_digest IS NULL)",
            ),
            (
                self.terms_ack_at_ms.is_none() == self.terms_quote_set_version.is_none(),
                "(terms_ack_at_ms IS NULL) = (terms_quote_set_version IS NULL)",
            ),
            (
                self.last_selftest_at_ms.is_none() == self.last_selftest_ok.is_none(),
                "(last_selftest_at_ms IS NULL) = (last_selftest_ok IS NULL)",
            ),
            (
                self.last_failed_canary_report.is_none() || self.last_selftest_at_ms.is_some(),
                "last_failed_canary_report IS NULL OR last_selftest_at_ms IS NOT NULL",
            ),
        ];
        rules.into_iter().find(|(ok, _)| !ok).map(|(_, rule)| rule)
    }
}

/// `true` if `handle` matches spec 13's `credential_handle` pattern
/// `^vault://[a-z0-9][a-z0-9_-]{0,62}/[a-z0-9][a-z0-9_.-]{0,126}$`.
pub fn is_valid_credential_handle(handle: &str) -> bool {
    fn part(s: &str, max: usize, extra: &[u8]) -> bool {
        let b = s.as_bytes();
        (1..=max).contains(&b.len())
            && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
            && b[1..]
                .iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || extra.contains(c))
    }
    handle
        .strip_prefix("vault://")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(scope, name)| part(scope, 63, b"_-") && part(name, 127, b"_.-"))
}

/// The profile's `config_digest`: `digest("daromadar.provider.config.v1", 1 Str provider_id, 2 Json
/// config_snapshot)` (§4.4).
pub fn config_digest(provider: &ProviderId, config_snapshot: &serde_json::Value) -> [u8; 32] {
    let encode = || -> Result<Vec<u8>, canon::CanonError> {
        let mut e = Encoder::new(CONFIG_DIGEST_DOMAIN)?;
        e.field(1, Value::Str(provider.as_str()))?
            .field(2, Value::Json(config_snapshot))?;
        Ok(e.finish())
    };
    // Only a snapshot over canon's 16 MiB limit fails; its digest is then that of an empty encoding, which
    // no real snapshot has.
    canon::sha256(&encode().unwrap_or_default())
}

/// The `baseline_digest` of `provider.version_certified`: `digest("daromadar.provider.baseline.v1",
/// 1 Str provider_id, 2 Json init_baseline)` over the `init_baseline` a certification stores, encoded as
/// the JSON of its `provider_profiles` column (§4.4, §4.10).
pub fn baseline_digest(provider: &ProviderId, init_baseline: &InitBaseline) -> [u8; 32] {
    let encode = || -> Option<Vec<u8>> {
        // A baseline holds strings, lists and a map keyed by a unit enum, so it always converts.
        let json = serde_json::to_value(init_baseline).ok()?;
        let mut e = Encoder::new(BASELINE_DIGEST_DOMAIN).ok()?;
        e.field(1, Value::Str(provider.as_str()))
            .ok()?
            .field(2, Value::Json(&json))
            .ok()?;
        Some(e.finish())
    };
    // As for `config_digest`: only an encoding over canon's 16 MiB limit fails, and its digest is then that
    // of an empty encoding, which no real baseline has.
    canon::sha256(&encode().unwrap_or_default())
}

/// The in-memory [`ProviderStateStore`]. Always compiled (spec 00 §3.4): spec 13's `MemControlStore`
/// holds one and writes the `provider` row from `abandon_turn` through
/// [`MemProviderStateStore::apply_sync_with`] (or [`MemProviderStateStore::apply_sync`]) under its own
/// lock. One `std::sync::Mutex`, never held across an `.await`.
#[derive(Debug, Default)]
pub struct MemProviderStateStore {
    inner: Mutex<MemState>,
}

#[derive(Debug, Default)]
struct MemState {
    profiles: BTreeMap<ProviderId, ProviderProfileRow>,
    status: StatusRows,
    facts: Vec<ProviderAuditFact>,
}

impl MemProviderStateStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, MemState> {
        // A panicking test thread must not wedge every later call; each change is applied whole or not at all.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// [`ProviderStateStore::apply`] for a caller that holds its own lock (spec 13's `MemControlStore` in
    /// `abandon_turn`): applies `event` synchronously and returns the facts of the change instead of
    /// recording them, so the caller appends them in its own transaction.
    ///
    /// The rows are written before this returns, so the change is all or nothing only if every step of
    /// the caller that can fail comes before this call and the returned facts are appended infallibly. A
    /// caller with a fallible step left (an audit append, its own commit) uses
    /// [`MemProviderStateStore::apply_sync_with`].
    pub fn apply_sync(
        &self,
        provider: &ProviderId,
        event: StatusEvent,
        now_ms: EpochMs,
    ) -> Result<Vec<ProviderAuditFact>, StoreError> {
        match self.apply_sync_with(provider, event, now_ms, |_| {
            Ok::<(), std::convert::Infallible>(())
        })? {
            Ok(facts) => Ok(facts),
            Err(never) => match never {},
        }
    }

    /// [`MemProviderStateStore::apply_sync`] with the caller's commit inside: computes the change under
    /// the store's lock, runs `commit` with its facts (the caller appends them and commits its own
    /// transaction), and writes the rows only if `commit` returns `Ok`, so spec 13's "all or nothing"
    /// holds across both stores. `Err(e)` from the store (the foreign key or a `CHECK`) runs no `commit`;
    /// `Ok(Err(e))` is `commit`'s error, with nothing written; `Ok(Ok(facts))` is the written change.
    ///
    /// `commit` runs while the store's lock is held: take the caller's own lock before this call, never
    /// inside `commit`, and never call this store from `commit` (the lock is not reentrant).
    pub fn apply_sync_with<E>(
        &self,
        provider: &ProviderId,
        event: StatusEvent,
        now_ms: EpochMs,
        commit: impl FnOnce(&[ProviderAuditFact]) -> Result<(), E>,
    ) -> Result<Result<Vec<ProviderAuditFact>, E>, StoreError> {
        let mut state = self.lock();
        let change = plan_apply(
            &state.status,
            state.profiles.get(provider),
            provider,
            &event,
            now_ms,
        )?;
        if let Err(e) = commit(&change.facts) {
            return Ok(Err(e));
        }
        Ok(Ok(change.write(&mut state)))
    }

    /// Every fact recorded so far by `apply`, `save_profile` and `certify`, in order.
    pub fn facts(&self) -> Vec<ProviderAuditFact> {
        self.lock().facts.clone()
    }

    /// Takes the recorded facts (for conversion into audit events).
    pub fn drain_facts(&self) -> Vec<ProviderAuditFact> {
        std::mem::take(&mut self.lock().facts)
    }
}

/// One computed change of `apply`, not yet written: the status rows, the logged-out profile row (an auth
/// failure of a CLI provider) and the facts.
struct StatusChange {
    rows: Vec<((ProviderId, StatusWindow), ProviderStatusRow)>,
    profile: Option<ProviderProfileRow>,
    facts: Vec<ProviderAuditFact>,
}

impl StatusChange {
    /// Writes the change whole and returns its facts.
    fn write(self, state: &mut MemState) -> Vec<ProviderAuditFact> {
        if let Some(row) = self.profile {
            state.profiles.insert(row.provider_id.clone(), row);
        }
        state.status.extend(self.rows);
        self.facts
    }
}

/// The status rows of [`MemState`], by provider and window.
type StatusRows = BTreeMap<(ProviderId, StatusWindow), ProviderStatusRow>;

/// The state machine on the provider's rows, computed without writing; any error means nothing is
/// written. `profile` is the provider's profile row as the change sees it (the stored one, or the row
/// `certify` saves in the same change). A status row needs it (the foreign key), so an event that would
/// write one for a provider without a profile fails.
fn plan_apply(
    status: &StatusRows,
    profile: Option<&ProviderProfileRow>,
    provider: &ProviderId,
    event: &StatusEvent,
    now_ms: EpochMs,
) -> Result<StatusChange, StoreError> {
    let windows: Vec<StatusWindow> = match event.target() {
        EventTarget::Window(w) => vec![StatusWindow::Window(w)],
        EventTarget::Provider => vec![StatusWindow::Provider],
        EventTarget::AllRows => status
            .keys()
            .filter(|(p, _)| p == provider)
            .map(|(_, w)| w.clone())
            .collect(),
    };
    let mut writes = Vec::new();
    let mut facts = Vec::new();
    for window in windows {
        let key = (provider.clone(), window);
        let current = status.get(&key).cloned().unwrap_or_else(|| {
            ProviderStatusRow::available(provider.clone(), key.1.clone(), now_ms)
        });
        let Some(next) = transition(&current, event, now_ms) else {
            continue;
        };
        if next.constraint_violation().is_some() {
            return Err(StoreError::backend(CHECK_VIOLATION));
        }
        let from = current.effective_state(now_ms);
        if from != next.state {
            facts.push(ProviderAuditFact::StatusChanged {
                provider_id: provider.clone(),
                window: key.1.clone(),
                from,
                to: next.state,
                last_error_class: next.last_error_class,
                utilization_permille: next.utilization.and_then(utilization_permille),
                resets_at_ms: next.resets_at_ms,
                backoff_until_ms: next.backoff_until_ms,
            });
        }
        writes.push((key, next));
    }
    let Some(profile) = profile else {
        return if writes.is_empty() {
            Ok(StatusChange {
                rows: writes,
                profile: None,
                facts,
            })
        } else {
            Err(StoreError::backend(FOREIGN_KEY_VIOLATION))
        };
    };
    // An auth failure of a CLI provider also logs its profile out (§10.3).
    let logout = match event {
        StatusEvent::AuthFailure { class } if !provider.is_api() => {
            let to = if *class == ProviderErrorClass::KeyringLocked {
                LoginStatusKind::KeyringLocked
            } else {
                LoginStatusKind::LoggedOut
            };
            (profile.login_status != to).then(|| ProviderProfileRow {
                login_status: to,
                login_detail: LoginDetail::default(),
                updated_at_ms: now_ms,
                ..profile.clone()
            })
        }
        _ => None,
    };
    if let Some(row) = &logout {
        facts.extend(login_fact(Some(profile), row));
    }
    Ok(StatusChange {
        rows: writes,
        profile: logout,
        facts,
    })
}

/// `provider.login_changed` for a write of `new` over `old`: when the login state or the auth mode
/// changed, unless the new state is `unknown` (which emits no event, §14.4).
fn login_fact(
    old: Option<&ProviderProfileRow>,
    new: &ProviderProfileRow,
) -> Option<ProviderAuditFact> {
    let state = match new.login_status {
        LoginStatusKind::LoggedIn => LoginEventState::LoggedIn,
        LoginStatusKind::LoggedOut => LoginEventState::LoggedOut,
        LoginStatusKind::KeyringLocked => LoginEventState::KeyringLocked,
        LoginStatusKind::ApiKey => LoginEventState::ApiKeySet,
        LoginStatusKind::Unknown => return None,
    };
    let changed =
        old.is_none_or(|o| o.login_status != new.login_status || o.auth_mode != new.auth_mode);
    changed.then(|| ProviderAuditFact::LoginChanged {
        provider_id: new.provider_id.clone(),
        state,
        auth_mode: new.auth_mode,
    })
}

/// The facts of saving `row` over the stored profile (`provider.terms_acknowledged`,
/// `provider.login_changed`), computed without writing; a row that breaks a spec 13 `CHECK` fails.
fn plan_save(
    state: &MemState,
    row: &ProviderProfileRow,
) -> Result<Vec<ProviderAuditFact>, StoreError> {
    if row.constraint_violation().is_some() {
        return Err(StoreError::backend(CHECK_VIOLATION));
    }
    let old = state.profiles.get(&row.provider_id);
    let mut facts = Vec::new();
    let terms =
        |r: &ProviderProfileRow| (r.terms_ack_at_ms, r.terms_digest, r.terms_quote_set_version);
    if let (Some(_), Some(terms_digest), Some(quote_set_version)) = terms(row)
        && old.is_none_or(|o| terms(o) != terms(row))
    {
        facts.push(ProviderAuditFact::TermsAcknowledged {
            provider_id: row.provider_id.clone(),
            terms_digest,
            quote_set_version,
        });
    }
    facts.extend(login_fact(old, row));
    Ok(facts)
}

#[async_trait::async_trait]
impl ProviderStateStore for MemProviderStateStore {
    async fn load_status(&self) -> Result<Vec<ProviderStatusRow>, StoreError> {
        Ok(self.lock().status.values().cloned().collect())
    }

    async fn apply(
        &self,
        provider: &ProviderId,
        event: StatusEvent,
        now_ms: EpochMs,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        let facts = plan_apply(
            &state.status,
            state.profiles.get(provider),
            provider,
            &event,
            now_ms,
        )?
        .write(&mut state);
        state.facts.extend(facts);
        Ok(())
    }

    async fn load_profile(
        &self,
        provider: &ProviderId,
    ) -> Result<Option<ProviderProfileRow>, StoreError> {
        Ok(self.lock().profiles.get(provider).cloned())
    }

    async fn save_profile(&self, row: &ProviderProfileRow) -> Result<(), StoreError> {
        let mut state = self.lock();
        let facts = plan_save(&state, row)?;
        state.profiles.insert(row.provider_id.clone(), row.clone());
        state.facts.extend(facts);
        Ok(())
    }

    async fn certify(
        &self,
        row: &ProviderProfileRow,
        event: StatusEvent,
        now_ms: EpochMs,
        fact: ProviderAuditFact,
    ) -> Result<(), StoreError> {
        if !certifies(row, &fact) {
            return Err(StoreError::backend(CHECK_VIOLATION));
        }
        let mut state = self.lock();
        // Every part is computed before anything is written, so a failure of either leaves all as it was.
        let saved = plan_save(&state, row)?;
        let change = plan_apply(&state.status, Some(row), &row.provider_id, &event, now_ms)?;
        state.profiles.insert(row.provider_id.clone(), row.clone());
        let changed = change.write(&mut state);
        state.facts.extend(saved);
        state.facts.extend(changed);
        state.facts.push(fact);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
