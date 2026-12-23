//! The router's request and decision types (spec 05 §12.1).
//!
//! The `Router` itself and the pure `decide` function are in [`crate::router`], the `routing.toml` schema
//! (`RoutingConfig`) in [`crate::routing`]. Their M2 signatures (§12.1; the struct holds its configuration
//! in a `std::sync::RwLock<Arc<RoutingConfig>>`, spec 00 §2 row 27):
//!
//! ```text
//! impl Router {
//!     pub fn new(cfg: RoutingConfig, store: Arc<dyn ProviderStateStore>, harnesses: Arc<Harnesses>,
//!                clock: Arc<dyn Clock>) -> Router;
//!     /// Loads status rows and profiles through the store, then runs the pure §12.2 function. A store
//!     /// failure is returned as Err, never turned into a decision (spec 12 §9 retries the step).
//!     pub async fn route(&self, req: RouteRequest) -> Result<RouteDecision, StoreError>;
//! }
//! pub fn decide(cfg: &RoutingConfig, caps: &BTreeMap<ProviderId, ProviderCapabilities>,
//!               profiles: &[ProviderProfileRow], status: &[ProviderStatusRow], held: &BTreeSet<ProviderId>,
//!               req: &RouteRequest) -> RouteDecision;
//! ```
//!
//! `Router::hold` and `Router::reload` arrive with `m6-router` (§12.4, §11).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use daromadar_types::{EpochMs, ProviderId, TriggerOrigin};

use crate::harness::ProviderHarness;
use crate::types::Effort;

/// What a turn needs from a provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteRequest {
    /// The routing role; `None` = `defaults.role`.
    pub role: Option<String>,
    /// The run's trigger (`Scheduled` and `Followup` are unattended).
    pub trigger: TriggerOrigin,
    /// The capabilities the turn needs.
    pub needs: RouteNeeds,
    /// The previous turn's provider (sticky routing).
    pub previous_provider: Option<ProviderId>,
    /// Providers that failed this turn with a non-quota error.
    pub exclude: BTreeSet<ProviderId>,
    /// Now.
    pub now_ms: EpochMs,
    /// The vault is not unsealed, read by the runtime at route time.
    pub vault_sealed: bool,
}

/// The capabilities a turn needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RouteNeeds {
    /// How the turn's tools must reach it.
    pub tools: ToolNeed,
    /// A structured-output path.
    pub structured_output: bool,
    /// Image input.
    pub image_input: bool,
}

/// How a turn's tools must reach it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolNeed {
    /// Through the daromadar MCP server.
    Mcp,
    /// Through the in-process tool loop (API providers).
    InProcess,
    /// A tool-less turn: any provider will do.
    NoneOk,
}

/// The router's answer. `WaitUntil { at_ms }` is never at or before the request's `now_ms`.
#[derive(Clone, Debug, PartialEq)]
pub enum RouteDecision {
    /// Use this provider.
    Use {
        /// The provider.
        provider: ProviderId,
        /// The role's model for it, else its default.
        model: Option<String>,
        /// The role's effort for it, else its default.
        effort: Option<Effort>,
        /// The provider is the previous turn's (moved to the front of the chain).
        sticky: bool,
    },
    /// Every provider is blocked until a reset (`waiting_quota`).
    WaitUntil {
        /// The earliest reset.
        at_ms: EpochMs,
        /// Why each provider was skipped.
        skipped: Vec<(ProviderId, SkipReason)>,
    },
    /// A provider needs the vault (`waiting_unseal`).
    WaitForUnseal {
        /// Why each provider was skipped.
        skipped: Vec<(ProviderId, SkipReason)>,
    },
    /// A provider needs a login (`waiting_user`).
    WaitForLogin {
        /// Why each provider was skipped.
        skipped: Vec<(ProviderId, SkipReason)>,
    },
    /// No provider can serve the turn (the run fails).
    NoEligibleProvider {
        /// Why each provider was skipped.
        skipped: Vec<(ProviderId, SkipReason)>,
    },
}

/// Why the router skipped a provider (§12.2).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SkipReason {
    /// `enabled = false`.
    Disabled,
    /// Held for a login (from `m6-router`).
    Held,
    /// No current terms acknowledgement (§14.4).
    TermsNotAcknowledged,
    /// An unattended run and `allow_unattended = false`.
    UnattendedNotAllowed,
    /// A login is needed.
    AuthRequired,
    /// The OS keyring is locked.
    KeyringLocked,
    /// The provider needs a vault secret and the vault is sealed.
    VaultSealed,
    /// Not certified for the resolved binary or auth mode.
    Uncertified,
    /// Out of quota.
    Exhausted {
        /// The provider's blocked-until time (§10.1).
        resets_at_ms: EpochMs,
    },
    /// Backing off after transient errors.
    Backoff {
        /// The provider's blocked-until time (§10.1).
        until_ms: EpochMs,
    },
    /// The utilization reached the reserve (unattended) or the ceiling (attended); a deferral (§10.4).
    ReserveReached {
        /// The active utilization.
        utilization: f64,
        /// When the reserve no longer applies.
        wake_at_ms: EpochMs,
    },
    /// The provider lacks a needed capability.
    MissingCapability,
    /// In `RouteRequest::exclude`.
    Excluded,
}

/// The harnesses by id, built by the daemon from `routing.toml`.
#[derive(Clone, Default)]
pub struct Harnesses(pub BTreeMap<ProviderId, Arc<dyn ProviderHarness>>);

impl fmt::Debug for Harnesses {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Harnesses")
            .field(&self.0.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::block_on;
    use crate::events::ProviderEventSink;
    use crate::harness::{
        HealthReport, InterruptKind, LoginStatus, ProviderCapabilities, RateLimitSignal,
        ReplayReason, ResumeContext, ResumeVerdict, SelfTestMode, ToolPath, UsageCapabilities,
    };
    use crate::reports::SelfTestReport;
    use crate::types::{
        ProviderError, ProviderErrorClass, ProviderKind, TurnAttemptRef, TurnReceipt, TurnRequest,
        VendorSessionRef,
    };

    /// A harness that never reaches a vendor: enough to show the trait is object safe, as the router
    /// holds it (`Arc<dyn ProviderHarness>`).
    struct Offline(ProviderId);

    #[async_trait::async_trait]
    impl ProviderHarness for Offline {
        fn id(&self) -> &ProviderId {
            &self.0
        }
        fn capabilities(&self) -> ProviderCapabilities {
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
        async fn health(&self) -> HealthReport {
            HealthReport::default()
        }
        async fn login_status(&self) -> Result<LoginStatus, ProviderError> {
            Ok(LoginStatus::LoggedOut)
        }
        async fn self_test(&self, _mode: SelfTestMode) -> Result<SelfTestReport, ProviderError> {
            Err(ProviderError::new(
                ProviderErrorClass::AuthRequired,
                "logged_out",
            ))
        }
        fn resume_verdict(&self, _prior: &VendorSessionRef, ctx: &ResumeContext) -> ResumeVerdict {
            let _ = ctx.resume_enabled;
            ResumeVerdict::Replay {
                reason: ReplayReason::ResumeDisabled,
            }
        }
        async fn execute_turn(
            &self,
            _req: TurnRequest,
            _sink: &dyn ProviderEventSink,
        ) -> Result<TurnReceipt, ProviderError> {
            Err(ProviderError::new(
                ProviderErrorClass::ProcessFailed,
                "offline",
            ))
        }
        async fn interrupt(
            &self,
            _turn: TurnAttemptRef,
            _kind: InterruptKind,
        ) -> Result<bool, ProviderError> {
            Ok(false)
        }
    }

    #[test]
    fn harnesses_hold_object_safe_harnesses() {
        let claude: Arc<dyn ProviderHarness> = Arc::new(Offline(ProviderId::claude()));
        let h = Harnesses(BTreeMap::from([(ProviderId::claude(), claude)]));
        assert_eq!(format!("{h:?}"), "Harnesses([ProviderId(\"claude\")])");
        let p = &h.0[&ProviderId::claude()];
        assert_eq!(p.id(), &ProviderId::claude());
        assert!(
            p.capabilities().new_attempt_gate().state()
                != daromadar_types::dispatch::GateState::Open
        );
        assert_eq!(block_on(p.health()), HealthReport::default());
        assert_eq!(block_on(p.login_status()), Ok(LoginStatus::LoggedOut));
        assert!(block_on(p.self_test(SelfTestMode::Static)).is_err());
        let turn = TurnAttemptRef {
            run_id: daromadar_types::RunId::from_uuid(uuid::Uuid::nil()),
            turn_no: 1,
            attempt: 1,
        };
        assert_eq!(block_on(p.interrupt(turn, InterruptKind::Kill)), Ok(false));

        let ids = daromadar_types::SeededIdGen::new(9);
        let (_tx, control) = tokio::sync::watch::channel(crate::harness::TurnSignal::default());
        let req = TurnRequest {
            workspace_id: daromadar_types::WorkspaceId::generate(&ids),
            run_id: turn.run_id,
            turn_id: daromadar_types::TurnId::generate(&ids),
            turn_no: 1,
            attempt: 1,
            trigger: TriggerOrigin::Interactive,
            role: "general".into(),
            model: Some("claude-sonnet-5-5".into()),
            effort: None,
            system_prompt: "rules".into(),
            input: crate::types::TurnInput::Replay {
                items: vec![crate::types::InputItem::UserText("hi".into())],
            },
            session: crate::types::SessionDirective::Fresh {
                session_uuid: uuid::Uuid::nil(),
            },
            tools: crate::types::ToolExposure::None,
            output_schema: None,
            prior_usage_snapshot: None,
            limits: crate::types::TurnLimits {
                deadline_ms: 1_800_000,
                idle_timeout_ms: 300_000,
                startup_timeout_ms: 25_000,
                max_model_requests: 25,
                max_output_tokens: 8_192,
            },
            control,
            gate: p.capabilities().new_attempt_gate(),
            trace: daromadar_types::TraceContext::parse_traceparent(
                "00-0123456789abcdef0123456789abcdef-0123456789abcdef-01",
            )
            .unwrap(),
        };
        struct Discard;
        impl ProviderEventSink for Discard {
            fn emit(&self, _event: crate::events::ProviderEvent) {}
        }
        Discard.emit(crate::events::ProviderEvent::GatePassed);
        let err = block_on(p.execute_turn(req, &Discard)).unwrap_err();
        assert_eq!(err.class, ProviderErrorClass::ProcessFailed);

        let prior = VendorSessionRef {
            provider: ProviderId::claude(),
            vendor_session_id: "s".into(),
            vendor_version: "2.1.332".into(),
            auth_mode: crate::types::AuthMode::Subscription,
            system_prompt_digest: [0; 32],
            catalog_digest: [0; 32],
            rules_digest: [0; 32],
            skill_digest: None,
            last_turn_id: daromadar_types::TurnId::generate(&ids),
            last_turn_no: 1,
            last_used_at_ms: 0,
            ended_cleanly: true,
            usage_snapshot: None,
        };
        let ctx = ResumeContext {
            attempt: 1,
            now_ms: 1,
            auth_mode: crate::types::AuthMode::Subscription,
            certified_version: Some("2.1.332".into()),
            system_prompt_digest: [0; 32],
            catalog_digest: [0; 32],
            rules_digest: [0; 32],
            skill_digest: None,
            previous_turn_id: Some(prior.last_turn_id),
            compacted_since_turn_no: None,
            session_in_use: false,
            max_idle_ms: 3_600_000,
            resume_enabled: false,
        };
        assert_eq!(
            p.resume_verdict(&prior, &ctx),
            ResumeVerdict::Replay {
                reason: ReplayReason::ResumeDisabled
            }
        );
    }

    #[test]
    fn harnesses_debug_lists_ids() {
        assert_eq!(format!("{:?}", Harnesses::default()), "Harnesses([])");
        let d = RouteDecision::WaitUntil {
            at_ms: 5,
            skipped: vec![(
                ProviderId::claude(),
                SkipReason::Exhausted { resets_at_ms: 5 },
            )],
        };
        assert!(format!("{d:?}").contains("Exhausted"));
    }
}
