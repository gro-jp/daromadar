//! Spec 05 Tests "Router", the single-provider rows that run from M2 with the claude-only `routing.toml`
//! of §11: each claude `SkipReason`, `WaitUntil` (the minimum of the resets, never in the past),
//! `WaitForUnseal`, `WaitForLogin`, `NoEligibleProvider` (also after a re-route that excludes claude),
//! `TermsNotAcknowledged` against `TERMS_QUOTE_SETS`, a stored `disabled` state while `routing.toml`
//! enables the provider, and `Router::route` over the store (a store failure is returned as `Err`). The
//! rows with two or more providers, sticky ordering, the unattended reserve between providers, `hold` and
//! the slow fuzz run at `m6-router`.

use super::*;
use crate::contract::{block_on, claude_profile};
use crate::events::ProviderEventSink;
use crate::harness::{
    HealthReport, InterruptKind, LoginStatus, ProviderHarness, RateLimitSignal, ReplayReason,
    ResumeContext, ResumeVerdict, SelfTestMode, UsageCapabilities,
};
use crate::quota::{QuotaWindow, StatusEvent, StatusWindow};
use crate::reports::{ClaudeBaseline, SelfTestReport};
use crate::state::MemProviderStateStore;
use crate::terms::quote_set;
use crate::types::{
    AuthMode, Effort, ProviderError, ProviderErrorClass, TurnAttemptRef, TurnReceipt, TurnRequest,
    VendorSessionRef,
};
use daromadar_types::{SimulatedClock, TriggerOrigin};

const NOW: EpochMs = 1_767_225_600_000;
const HOUR: EpochMs = 3_600_000;

fn claude() -> ProviderId {
    ProviderId::claude()
}

fn caps() -> ProviderCapabilities {
    ProviderCapabilities {
        kind: ProviderKind::ClaudeCli,
        tool_path: ToolPath::McpHttp,
        tool_less_turns: true,
        structured_output: false,
        vendor_resume: true,
        reports_tool_inventory: true,
        usage: UsageCapabilities::default(),
        rate_limit_signal: RateLimitSignal::Structured,
        image_input: false,
        max_concurrent_turns: 1,
    }
}

/// A claude profile that §12.2 routes: terms acknowledged for the shipped quote set, logged in, the
/// resolved pair certified and the baseline holding the subscription's `apiKeySource`.
fn ready() -> ProviderProfileRow {
    let terms = quote_set(&claude()).unwrap();
    let mut baseline = ClaudeBaseline::default();
    baseline
        .api_key_source
        .insert(AuthMode::Subscription, "none".into());
    ProviderProfileRow {
        terms_ack_at_ms: Some(NOW - HOUR),
        terms_digest: Some(terms.digest()),
        terms_quote_set_version: Some(terms.quote_set_version),
        login_status: LoginStatusKind::LoggedIn,
        cli_version: Some("2.1.332".into()),
        binary_sha256: Some([7; 32]),
        certified_version: Some("2.1.332".into()),
        certified_binary_sha256: Some([7; 32]),
        certified_at_ms: Some(NOW - HOUR),
        init_baseline: Some(InitBaseline::Claude(baseline)),
        ..claude_profile(NOW - HOUR)
    }
}

fn req() -> RouteRequest {
    RouteRequest {
        role: None,
        trigger: TriggerOrigin::Interactive,
        needs: RouteNeeds {
            tools: ToolNeed::Mcp,
            structured_output: false,
            image_input: false,
        },
        previous_provider: None,
        exclude: BTreeSet::new(),
        now_ms: NOW,
        vault_sealed: false,
    }
}

fn status(window: StatusWindow, state: ProviderState) -> ProviderStatusRow {
    ProviderStatusRow {
        state,
        ..ProviderStatusRow::available(claude(), window, NOW - 60_000)
    }
}

fn five_hour() -> StatusWindow {
    StatusWindow::Window(QuotaWindow::FiveHour)
}

/// Everything [`decide`] reads, with the M2 template and a routable claude.
#[derive(Clone)]
struct Case {
    cfg: RoutingConfig,
    caps: BTreeMap<ProviderId, ProviderCapabilities>,
    profiles: Vec<ProviderProfileRow>,
    status: Vec<ProviderStatusRow>,
    held: BTreeSet<ProviderId>,
    req: RouteRequest,
}

impl Case {
    fn new() -> Self {
        Case {
            cfg: RoutingConfig::template().unwrap(),
            caps: BTreeMap::from([(claude(), caps())]),
            profiles: vec![ready()],
            status: Vec::new(),
            held: BTreeSet::new(),
            req: req(),
        }
    }

    fn claude_cfg(&mut self) -> &mut ProviderConfig {
        self.cfg.providers.get_mut(&claude()).unwrap()
    }

    fn profile(&mut self) -> &mut ProviderProfileRow {
        &mut self.profiles[0]
    }

    fn decide(&self) -> RouteDecision {
        decide(
            &self.cfg,
            &self.caps,
            &self.profiles,
            &self.status,
            &self.held,
            &self.req,
        )
    }
}

fn use_claude() -> RouteDecision {
    RouteDecision::Use {
        provider: claude(),
        model: Some("claude-sonnet-5-5".into()),
        effort: None,
        sticky: false,
    }
}

fn skipped(reason: SkipReason) -> Vec<(ProviderId, SkipReason)> {
    vec![(claude(), reason)]
}

/// The decision's skip list, and whether no `WaitUntil` lies at or before the request's now.
fn skips(d: &RouteDecision) -> &[(ProviderId, SkipReason)] {
    match d {
        RouteDecision::Use { .. } => &[],
        RouteDecision::WaitUntil { skipped, .. }
        | RouteDecision::WaitForUnseal { skipped }
        | RouteDecision::WaitForLogin { skipped }
        | RouteDecision::NoEligibleProvider { skipped } => skipped,
    }
}

#[test]
fn the_template_routes_claude() {
    assert_eq!(Case::new().decide(), use_claude());
    // An attended API run, a tool-less turn and a vault that is sealed for a provider without a vault
    // credential route the same.
    let mut c = Case::new();
    c.req.trigger = TriggerOrigin::Api;
    c.req.needs.tools = ToolNeed::NoneOk;
    c.req.vault_sealed = true;
    c.req.role = Some("general".into());
    assert_eq!(c.decide(), use_claude());
}

/// A re-route that excludes the only provider (§12.3's single-provider note) and the other reasons that
/// leave nothing to wait for.
#[test]
fn no_eligible_provider_rows() {
    type Edit = fn(&mut Case);
    let rows: Vec<(&str, Edit, SkipReason)> = vec![
        (
            "excluded after a non-quota error",
            |c| {
                c.req.exclude.insert(claude());
            },
            SkipReason::Excluded,
        ),
        (
            "disabled",
            |c| c.claude_cfg().enabled = false,
            SkipReason::Disabled,
        ),
        (
            "a chain entry with no [providers] table",
            |c| {
                c.cfg.providers.clear();
            },
            SkipReason::Disabled,
        ),
        (
            "held",
            |c| {
                c.held.insert(claude());
            },
            SkipReason::Held,
        ),
        (
            "no terms acknowledgement",
            |c| {
                let p = c.profile();
                p.terms_ack_at_ms = None;
                p.terms_digest = None;
                p.terms_quote_set_version = None;
            },
            SkipReason::TermsNotAcknowledged,
        ),
        (
            "acknowledged an older quote set",
            |c| {
                let p = c.profile();
                p.terms_digest = Some(crate::terms::terms_digest("claude", 0, &["old text"]));
                p.terms_quote_set_version = Some(0);
            },
            SkipReason::TermsNotAcknowledged,
        ),
        (
            "no profile row",
            |c| c.profiles.clear(),
            SkipReason::TermsNotAcknowledged,
        ),
        (
            "scheduled run, allow_unattended = false",
            |c| c.req.trigger = TriggerOrigin::Scheduled,
            SkipReason::UnattendedNotAllowed,
        ),
        (
            "followup run, allow_unattended = false",
            |c| c.req.trigger = TriggerOrigin::Followup,
            SkipReason::UnattendedNotAllowed,
        ),
        (
            "needs structured output",
            |c| c.req.needs.structured_output = true,
            SkipReason::MissingCapability,
        ),
        (
            "needs image input",
            |c| c.req.needs.image_input = true,
            SkipReason::MissingCapability,
        ),
        (
            "needs the in-process tool path",
            |c| c.req.needs.tools = ToolNeed::InProcess,
            SkipReason::MissingCapability,
        ),
        (
            "no harness",
            |c| c.caps.clear(),
            SkipReason::MissingCapability,
        ),
        (
            "provider row uncertified",
            |c| {
                c.status
                    .push(status(StatusWindow::Provider, ProviderState::Uncertified));
            },
            SkipReason::Uncertified,
        ),
        (
            "never certified",
            |c| {
                let p = c.profile();
                p.certified_version = None;
                p.certified_binary_sha256 = None;
                p.certified_at_ms = None;
            },
            SkipReason::Uncertified,
        ),
        (
            "certified_version != cli_version",
            |c| c.profile().cli_version = Some("2.1.333".into()),
            SkipReason::Uncertified,
        ),
        (
            "certified binary differs from the resolved one",
            |c| c.profile().binary_sha256 = Some([8; 32]),
            SkipReason::Uncertified,
        ),
        (
            "no baseline",
            |c| c.profile().init_baseline = None,
            SkipReason::Uncertified,
        ),
        (
            "baseline without an apiKeySource for the configured auth mode",
            |c| c.claude_cfg().auth = AuthMode::ApiKey,
            SkipReason::Uncertified,
        ),
        (
            "still disabled in provider_status (config on not applied yet)",
            |c| {
                c.status
                    .push(status(StatusWindow::Provider, ProviderState::Disabled));
            },
            SkipReason::Disabled,
        ),
    ];
    for (name, edit, reason) in rows {
        let mut c = Case::new();
        edit(&mut c);
        assert_eq!(
            c.decide(),
            RouteDecision::NoEligibleProvider {
                skipped: skipped(reason)
            },
            "{name}"
        );
    }
    // A role the file does not define routes nowhere.
    let mut c = Case::new();
    c.req.role = Some("planning".into());
    assert_eq!(
        c.decide(),
        RouteDecision::NoEligibleProvider {
            skipped: Vec::new()
        }
    );
}

/// §12.2 (spec 05 decision 89): `st = effective_state(p)` comes before the `Disabled` line, so a provider
/// whose stored state is still `disabled` is skipped as `Disabled` while `routing.toml` says
/// `enabled = true`, until §10.3's `config on` moves the row to `uncertified`. Only `Excluded` comes first.
#[test]
fn stored_disabled_state_is_skipped_while_routing_toml_enables() {
    use crate::quota::transition;
    let mut c = Case::new();
    assert!(c.claude_cfg().enabled, "the M2 template enables claude");
    let off = transition(
        &ProviderStatusRow::available(claude(), StatusWindow::Provider, NOW - HOUR),
        &StatusEvent::ConfigOff,
        NOW - HOUR,
    )
    .unwrap();
    assert_eq!(off.state, ProviderState::Disabled);
    c.status = vec![off.clone()];
    let disabled = RouteDecision::NoEligibleProvider {
        skipped: skipped(SkipReason::Disabled),
    };
    assert_eq!(c.decide(), disabled);

    // `Disabled` outranks every later reason: held, no terms, unattended, a missing capability, logged
    // out, a sealed vault with a credential, and an exhausted window (which would otherwise wait).
    let mut later = c.clone();
    later.held.insert(claude());
    later.req.trigger = TriggerOrigin::Scheduled;
    later.req.needs.image_input = true;
    later.req.vault_sealed = true;
    let p = later.profile();
    p.terms_ack_at_ms = None;
    p.terms_digest = None;
    p.login_status = LoginStatusKind::LoggedOut;
    p.credential_handle = Some("vault://providers/claude-oauth-token".into());
    let mut five = status(five_hour(), ProviderState::Exhausted);
    five.resets_at_ms = Some(NOW + HOUR);
    later.status.push(five);
    assert_eq!(later.decide(), disabled);

    // An exclusion is checked first.
    let mut excluded = c.clone();
    excluded.req.exclude.insert(claude());
    assert_eq!(
        excluded.decide(),
        RouteDecision::NoEligibleProvider {
            skipped: skipped(SkipReason::Excluded)
        }
    );

    // `config on` moves the row to `uncertified`, skipped until a canary passes; then claude routes.
    let on = transition(&off, &StatusEvent::ConfigOn, NOW - 1_000).unwrap();
    assert_eq!(on.state, ProviderState::Uncertified);
    c.status = vec![on.clone()];
    assert_eq!(
        c.decide(),
        RouteDecision::NoEligibleProvider {
            skipped: skipped(SkipReason::Uncertified)
        }
    );
    let passed = transition(&on, &StatusEvent::SelfTestPassed { canary: true }, NOW).unwrap();
    c.status = vec![passed];
    assert_eq!(c.decide(), use_claude());
}

#[test]
fn wait_for_login_and_unseal_rows() {
    type Edit = fn(&mut Case);
    let login: Vec<(&str, Edit, SkipReason)> = vec![
        (
            "keyring locked",
            |c| c.profile().login_status = LoginStatusKind::KeyringLocked,
            SkipReason::KeyringLocked,
        ),
        (
            "logged out",
            |c| c.profile().login_status = LoginStatusKind::LoggedOut,
            SkipReason::AuthRequired,
        ),
        (
            "login state unknown (before serve read it)",
            |c| c.profile().login_status = LoginStatusKind::Unknown,
            SkipReason::AuthRequired,
        ),
        (
            "provider row auth_required",
            |c| {
                c.status
                    .push(status(StatusWindow::Provider, ProviderState::AuthRequired));
            },
            SkipReason::AuthRequired,
        ),
    ];
    for (name, edit, reason) in login {
        let mut c = Case::new();
        edit(&mut c);
        assert_eq!(
            c.decide(),
            RouteDecision::WaitForLogin {
                skipped: skipped(reason)
            },
            "{name}"
        );
    }
    // A profile with a vault credential while the vault is sealed (claude's `oauth_token` mode from M4).
    let mut c = Case::new();
    c.profile().credential_handle = Some("vault://providers/claude-oauth-token".into());
    assert_eq!(c.decide(), use_claude(), "unsealed");
    c.req.vault_sealed = true;
    assert_eq!(
        c.decide(),
        RouteDecision::WaitForUnseal {
            skipped: skipped(SkipReason::VaultSealed)
        }
    );
}

#[test]
fn wait_until_is_the_blocked_until_time() {
    // Exhausted: the latest reset of the provider's unexpired Exhausted rows (blocked-until, §10.1).
    let mut c = Case::new();
    let mut five = status(five_hour(), ProviderState::Exhausted);
    five.resets_at_ms = Some(NOW + HOUR);
    five.utilization = Some(1.0);
    let mut week = status(
        StatusWindow::Window(QuotaWindow::SevenDay),
        ProviderState::Exhausted,
    );
    week.resets_at_ms = Some(NOW + 3 * HOUR);
    c.status = vec![five.clone(), week];
    assert_eq!(
        c.decide(),
        RouteDecision::WaitUntil {
            at_ms: NOW + 3 * HOUR,
            skipped: skipped(SkipReason::Exhausted {
                resets_at_ms: NOW + 3 * HOUR
            })
        }
    );
    // Backoff after transient errors.
    let mut c = Case::new();
    let mut backoff = status(StatusWindow::Provider, ProviderState::Backoff);
    backoff.backoff_until_ms = Some(NOW + 8_000);
    c.status = vec![backoff];
    assert_eq!(
        c.decide(),
        RouteDecision::WaitUntil {
            at_ms: NOW + 8_000,
            skipped: skipped(SkipReason::Backoff {
                until_ms: NOW + 8_000
            })
        }
    );
    // With `on_all_exhausted = "fail"` nothing waits: the run fails.
    let mut c = Case::new();
    c.cfg.defaults.on_all_exhausted = OnAllExhausted::Fail;
    c.status = vec![five];
    assert!(matches!(
        c.decide(),
        RouteDecision::NoEligibleProvider { .. }
    ));
}

#[test]
fn reserve_reached_is_a_deferral() {
    // Attended: a window at the interactive ceiling (1.0) defers until that window resets.
    let mut c = Case::new();
    let mut five = status(five_hour(), ProviderState::Warning);
    five.utilization = Some(1.0);
    five.resets_at_ms = Some(NOW + HOUR);
    let mut week = status(
        StatusWindow::Window(QuotaWindow::SevenDay),
        ProviderState::Warning,
    );
    week.utilization = Some(0.5);
    week.resets_at_ms = Some(NOW + 9 * HOUR);
    c.status = vec![five.clone(), week];
    assert_eq!(
        c.decide(),
        RouteDecision::WaitUntil {
            at_ms: NOW + HOUR,
            skipped: skipped(SkipReason::ReserveReached {
                utilization: 1.0,
                wake_at_ms: NOW + HOUR
            })
        }
    );
    // Below the ceiling it routes.
    five.utilization = Some(0.85);
    c.status = vec![five.clone()];
    assert_eq!(c.decide(), use_claude());
    // Unattended, once the owner allowed it: the same window reaches the reserve (0.8).
    c.claude_cfg().allow_unattended = true;
    c.req.trigger = TriggerOrigin::Scheduled;
    assert_eq!(
        c.decide(),
        RouteDecision::WaitUntil {
            at_ms: NOW + HOUR,
            skipped: skipped(SkipReason::ReserveReached {
                utilization: 0.85,
                wake_at_ms: NOW + HOUR
            })
        }
    );
    // A utilization without a reset time stays active for max_unknown_reset_cooldown after it was
    // observed, and the deferral wakes then.
    let mut c = Case::new();
    let mut unknown = status(
        StatusWindow::Window(QuotaWindow::Unknown),
        ProviderState::Warning,
    );
    unknown.utilization = Some(1.0);
    unknown.observed_at_ms = NOW - HOUR;
    c.status = vec![unknown.clone()];
    assert_eq!(
        c.decide(),
        RouteDecision::WaitUntil {
            at_ms: NOW + 3 * HOUR,
            skipped: skipped(SkipReason::ReserveReached {
                utilization: 1.0,
                wake_at_ms: NOW + 3 * HOUR
            })
        }
    );
    // After that it is inactive and ignored.
    unknown.observed_at_ms = NOW - 4 * HOUR;
    c.status = vec![unknown];
    assert_eq!(c.decide(), use_claude());
}

/// Lazy expiry (§10.1): rows whose time has passed never block and never give a `WaitUntil` in the past.
#[test]
fn expired_rows_route_and_never_wait_in_the_past() {
    // A Backoff row at its end routes `Use`.
    let mut backoff = status(StatusWindow::Provider, ProviderState::Backoff);
    backoff.backoff_until_ms = Some(NOW);
    backoff.consecutive_failures = 3;
    // An Exhausted row lazily expired keeps none of its utilization.
    let mut exhausted = status(five_hour(), ProviderState::Exhausted);
    exhausted.resets_at_ms = Some(NOW - 1);
    exhausted.utilization = Some(1.0);
    // A Warning row whose reset has passed does not trigger `ReserveReached`.
    let mut warning = status(
        StatusWindow::Window(QuotaWindow::SevenDay),
        ProviderState::Warning,
    );
    warning.resets_at_ms = Some(NOW);
    warning.utilization = Some(1.0);
    for rows in [
        vec![backoff.clone()],
        vec![exhausted.clone()],
        vec![warning.clone()],
        vec![backoff, exhausted, warning],
    ] {
        let mut c = Case::new();
        c.status = rows;
        assert_eq!(c.decide(), use_claude());
    }
}

/// Property (§12.1): for every combination of row states, times around now and utilizations, the
/// decision never is `WaitUntil { at_ms ≤ now }`, a `WaitUntil` waits for exactly the earliest of its
/// skips' times, and a `Use` happens only when no row blocks.
#[test]
fn no_wait_until_at_or_before_now() {
    let offsets = [-2 * HOUR, -1, 0, 1, HOUR];
    let utilizations = [None, Some(0.5), Some(0.8), Some(1.0)];
    let states = [
        ProviderState::Available,
        ProviderState::Warning,
        ProviderState::Exhausted,
        ProviderState::Backoff,
    ];
    let mut base = Case::new();
    base.claude_cfg().allow_unattended = true;
    let mut checked = 0;
    for state in states {
        for offset in offsets {
            for u in utilizations {
                for unattended in [false, true] {
                    let mut c = base.clone();
                    if unattended {
                        c.req.trigger = TriggerOrigin::Followup;
                    }
                    let mut row = status(five_hour(), state);
                    row.utilization = u;
                    row.resets_at_ms = Some(NOW + offset);
                    row.backoff_until_ms =
                        (state == ProviderState::Backoff).then_some(NOW + offset);
                    let mut provider = status(StatusWindow::Provider, ProviderState::Backoff);
                    provider.backoff_until_ms = Some(NOW - offset);
                    c.status = vec![row, provider];
                    let d = c.decide();
                    match &d {
                        RouteDecision::WaitUntil { at_ms, skipped } => {
                            assert!(*at_ms > NOW, "{d:?}");
                            // Every timed skip is later than now by construction, so the earliest of
                            // them all is the wait; an untimed skip never sets it.
                            let earliest = skipped
                                .iter()
                                .filter_map(|(_, r)| match r {
                                    SkipReason::Exhausted { resets_at_ms } => Some(*resets_at_ms),
                                    SkipReason::Backoff { until_ms } => Some(*until_ms),
                                    SkipReason::ReserveReached { wake_at_ms, .. } => {
                                        Some(*wake_at_ms)
                                    }
                                    _ => None,
                                })
                                .min();
                            assert_eq!(Some(*at_ms), earliest, "{d:?}");
                        }
                        RouteDecision::Use { .. } => {
                            assert_eq!(blocked_until(&c.status, &claude(), NOW), None, "{d:?}");
                        }
                        other => panic!("{other:?}"),
                    }
                    assert!(skips(&d).len() <= 1);
                    checked += 1;
                }
            }
        }
    }
    assert_eq!(checked, 160);
}

#[test]
fn role_model_and_effort_and_the_sticky_flag() {
    let mut c = Case::new();
    let role = c.cfg.roles.get_mut("general").unwrap();
    role.models.insert(claude(), "claude-opus-5-5".into());
    role.effort.insert(claude(), Effort::High);
    c.req.previous_provider = Some(claude());
    assert_eq!(
        c.decide(),
        RouteDecision::Use {
            provider: claude(),
            model: Some("claude-opus-5-5".into()),
            effort: Some(Effort::High),
            sticky: true,
        }
    );
    // Without a role entry the provider's own values apply; "" is the vendor's default model.
    let mut c = Case::new();
    c.claude_cfg().models.default = String::new();
    c.claude_cfg().effort = Some(Effort::Low);
    c.cfg.defaults.sticky = false;
    c.req.previous_provider = Some(claude());
    assert_eq!(
        c.decide(),
        RouteDecision::Use {
            provider: claude(),
            model: None,
            effort: Some(Effort::Low),
            sticky: false,
        }
    );
    // A role model of "" also means the vendor's default; a previous provider outside the chain is not
    // sticky.
    let mut c = Case::new();
    c.cfg
        .roles
        .get_mut("general")
        .unwrap()
        .models
        .insert(claude(), String::new());
    c.req.previous_provider = Some(ProviderId::codex());
    assert_eq!(
        c.decide(),
        RouteDecision::Use {
            provider: claude(),
            model: None,
            effort: None,
            sticky: false,
        }
    );
}

/// A harness that is never asked to run anything: the router reads only its capabilities.
struct Idle;

#[async_trait::async_trait]
impl ProviderHarness for Idle {
    fn id(&self) -> &ProviderId {
        static CLAUDE: std::sync::OnceLock<ProviderId> = std::sync::OnceLock::new();
        CLAUDE.get_or_init(ProviderId::claude)
    }
    fn capabilities(&self) -> ProviderCapabilities {
        caps()
    }
    async fn health(&self) -> HealthReport {
        HealthReport::default()
    }
    async fn login_status(&self) -> Result<LoginStatus, ProviderError> {
        Ok(LoginStatus::LoggedOut)
    }
    async fn self_test(&self, _mode: SelfTestMode) -> Result<SelfTestReport, ProviderError> {
        Err(ProviderError::new(ProviderErrorClass::Unknown, "idle"))
    }
    fn resume_verdict(&self, _prior: &VendorSessionRef, _ctx: &ResumeContext) -> ResumeVerdict {
        ResumeVerdict::Replay {
            reason: ReplayReason::ResumeDisabled,
        }
    }
    async fn execute_turn(
        &self,
        _req: TurnRequest,
        _sink: &dyn ProviderEventSink,
    ) -> Result<TurnReceipt, ProviderError> {
        Err(ProviderError::new(ProviderErrorClass::Unknown, "idle"))
    }
    async fn interrupt(
        &self,
        _turn: TurnAttemptRef,
        _kind: InterruptKind,
    ) -> Result<bool, ProviderError> {
        Ok(false)
    }
}

fn router(store: Arc<dyn ProviderStateStore>) -> Router {
    let claude_harness: Arc<dyn ProviderHarness> = Arc::new(Idle);
    Router::new(
        RoutingConfig::template().unwrap(),
        store,
        Arc::new(Harnesses(BTreeMap::from([(claude(), claude_harness)]))),
        Arc::new(SimulatedClock::new(NOW)),
    )
}

/// Done line of the package: the `routing.toml` that `init` writes parses and routes to `claude`.
#[test]
fn router_routes_the_m2_template_to_claude_over_the_store() {
    let store = Arc::new(MemProviderStateStore::new());
    let r = router(store.clone());
    // Before the terms step and the boot: nothing to route to.
    assert_eq!(
        block_on(r.route(req())),
        Ok(RouteDecision::NoEligibleProvider {
            skipped: skipped(SkipReason::TermsNotAcknowledged)
        })
    );
    block_on(store.save_profile(&ready())).unwrap();
    assert_eq!(block_on(r.route(req())), Ok(use_claude()));
    // The status rows come from the store too: a quota rejection makes the next route wait for the reset.
    block_on(store.apply(
        &claude(),
        StatusEvent::QuotaErrorText {
            window: QuotaWindow::FiveHour,
            resets_at_ms: Some(NOW + HOUR),
            cooldown: RoutingConfig::template().unwrap().defaults.cooldown(),
        },
        NOW,
    ))
    .unwrap();
    assert_eq!(
        block_on(r.route(req())),
        Ok(RouteDecision::WaitUntil {
            at_ms: NOW + HOUR,
            skipped: skipped(SkipReason::Exhausted {
                resets_at_ms: NOW + HOUR
            })
        })
    );
    let shown = format!("{r:?}");
    assert!(shown.starts_with("Router {") && shown.contains("Harnesses([ProviderId(\"claude\")])"));
}

/// A store whose reads fail.
struct Broken {
    status_fails: bool,
}

#[async_trait::async_trait]
impl ProviderStateStore for Broken {
    async fn load_status(&self) -> Result<Vec<ProviderStatusRow>, StoreError> {
        if self.status_fails {
            Err(StoreError::Unavailable)
        } else {
            Ok(Vec::new())
        }
    }
    async fn apply(
        &self,
        _provider: &ProviderId,
        _event: crate::quota::StatusEvent,
        _now_ms: EpochMs,
    ) -> Result<(), StoreError> {
        Err(StoreError::Unavailable)
    }
    async fn load_profile(
        &self,
        _provider: &ProviderId,
    ) -> Result<Option<ProviderProfileRow>, StoreError> {
        Err(StoreError::backend("XX000"))
    }
    async fn save_profile(&self, _row: &ProviderProfileRow) -> Result<(), StoreError> {
        Err(StoreError::Unavailable)
    }
    async fn certify(
        &self,
        _row: &ProviderProfileRow,
        _event: StatusEvent,
        _now_ms: EpochMs,
        _fact: crate::facts::ProviderAuditFact,
    ) -> Result<(), StoreError> {
        Err(StoreError::Unavailable)
    }
}

/// §12.1 (spec 05 decision 89): a store failure is returned as `Err`, never turned into a decision, so
/// spec 12 §9 can retry the step. Neither a failing status read nor a failing profile read after a good
/// status read yields a `RouteDecision` (in particular no `NoEligibleProvider`, which would end the run).
#[test]
fn a_store_failure_is_returned_not_decided() {
    for (status_fails, err) in [
        (true, StoreError::Unavailable),
        (false, StoreError::backend("XX000")),
    ] {
        let r = router(Arc::new(Broken { status_fails }));
        assert_eq!(block_on(r.route(req())), Err(err.clone()));
        // The same for every trigger and for a re-route that excludes claude.
        let mut rerouted = req();
        rerouted.trigger = TriggerOrigin::Scheduled;
        rerouted.exclude.insert(claude());
        assert_eq!(block_on(r.route(rerouted)), Err(err));
    }
    let broken = Broken {
        status_fails: false,
    };
    assert!(block_on(broken.apply(&claude(), StatusEvent::TurnOk, NOW)).is_err());
    assert!(block_on(broken.save_profile(&ready())).is_err());
    let fact = crate::facts::ProviderAuditFact::LoginChanged {
        provider_id: claude(),
        state: crate::facts::LoginEventState::LoggedIn,
        auth_mode: AuthMode::Subscription,
    };
    assert!(
        block_on(broken.certify(
            &ready(),
            StatusEvent::SelfTestPassed { canary: true },
            NOW,
            fact
        ))
        .is_err()
    );
    let idle = Idle;
    assert_eq!(idle.id(), &claude());
    assert_eq!(block_on(idle.health()), HealthReport::default());
    assert!(block_on(idle.login_status()).is_ok());
    assert!(block_on(idle.self_test(SelfTestMode::Static)).is_err());
    let turn = TurnAttemptRef {
        run_id: daromadar_types::RunId::from_uuid(uuid::Uuid::nil()),
        turn_no: 1,
        attempt: 1,
    };
    assert_eq!(
        block_on(idle.interrupt(turn, InterruptKind::Kill)),
        Ok(false)
    );
}
