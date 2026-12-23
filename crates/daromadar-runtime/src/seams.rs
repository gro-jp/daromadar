//! Crate-private seams between the parts of the runtime that M2 builds in parallel (the dispatcher, approvals,
//! context assembly and turns): each part calls the others through a trait here and its tests use fakes.
//!
//! | seam | called by | implemented by |
//! |---|---|---|
//! | [`PolicyPort`] | dispatcher step 5, the sealed hold (spec 12 §6.2) | `daromadar_policy::PolicyEngine` (the dispatcher package) |
//! | [`ApprovalsPort`] | dispatcher step 7 (spec 12 §6.2, §7.1, §7.2, §7.5) | the approvals module |
//! | [`DecisionBus`] | `ApprovalService::decide` publishes, the inline wait subscribes (spec 12 §7.2, §7.3) | concrete |
//! | [`RoutePort`] | `run_turn` step 3 (spec 12 §4.2) | `daromadar_providers::Router`, through an adapter that maps its `StoreError` onto spec 13's (the recovery package) |
//! | [`ContextAssembler`] | `run_turn` step 5 (spec 12 §4.2, §11, §13) | the context module |
//! | [`TurnRunner`] | `run_turn` steps 6, 8 and 9 and the stops of §4.3 | `daromadar_providers::Harnesses` (here) |
//!
//! The route, context and turn seams speak spec 05's types (`RouteRequest` / `RouteDecision`, `TurnInput` /
//! `SessionDirective` / `UsageSnapshot`, `ProviderHarness` / `TurnRequest` / `TurnReceipt`), so the attempt code is
//! written once against the provider interfaces and tested with fakes of the router, the context and the harness.
#![allow(
    dead_code,
    reason = "the dispatcher, approval and turn modules of M2 call these seams"
)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use daromadar_policy::{ApprovalState, EvalInput, Evaluation, HandlerSummary};
use daromadar_providers::{
    Harnesses, InterruptKind, ProviderCapabilities, ProviderError, ProviderErrorClass,
    ProviderEventSink, ProviderHarness, RouteDecision, RouteRequest, SessionDirective,
    TurnAttemptRef, TurnInput, TurnReceipt, TurnRequest, UsageSnapshot,
};
use daromadar_types::dispatch::{AttemptGate, CancelSignal, ToolResult, TurnBinding};
use daromadar_types::{ApprovalId, EpochMs, ProviderId};
use tokio::sync::broadcast;

use crate::error::RuntimeError;
use crate::store::{CallRecord, MessageRecord, RunRecord, SessionMode, Sha256};

/// The policy engine as the dispatcher sees it (spec 07 §5, §9.5). Synchronous and deterministic for equal inputs.
pub(crate) trait PolicyPort: Send + Sync + 'static {
    /// Dispatcher step 5 (spec 07 §5.2).
    fn evaluate(&self, inp: &EvalInput<'_>) -> Evaluation;
    /// Spec 07 §9.5's sealed hold: while set, no turn starts and a call pauses its attempt `VaultSealed`.
    fn sealed_hold(&self) -> bool;
}

/// A call whose evaluation returned `Ask` (dispatcher step 7). The dispatcher has entered the call in
/// `InflightCalls` before it asks, so an `executing` marker the port commits always has an entry (spec 12 §6.1).
#[derive(Debug)]
pub(crate) struct InlineAsk {
    /// The ledger row, still `requested`.
    pub(crate) call: CallRecord,
    /// The attempt the call belongs to.
    pub(crate) binding: TurnBinding,
    /// The step 5 evaluation with its obligations (the `ask` stamp of the approval).
    pub(crate) evaluation: Evaluation,
    /// The handler's card text, scrubbed into the approval card (spec 07 §13.2).
    pub(crate) summary: HandlerSummary,
    /// `RunPolicyState::unattended()`: chooses the approval TTL (spec 12 §7.1).
    pub(crate) unattended: bool,
    /// The attempt's gate: checked before the approval opens and before each admitting CAS (spec 12 §6.2).
    pub(crate) gate: AttemptGate,
    /// The request's cancel signal: ends the inline wait like an elapsed wait (spec 12 §7.2).
    pub(crate) cancel: CancelSignal,
}

/// How step 7 ended.
#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "returned once per call, never stored"
)]
pub(crate) enum AskOutcome {
    /// Answer the call with this result; the row was moved as spec 12 §7.2 says (`denied`, `pending_approval`).
    Answer(ToolResult),
    /// The owner approved inside the inline wait and the 7.5 check returned `Proceed`: the row is `executing`
    /// with its once-grants consumed, and the dispatcher continues at step 8's handler call.
    Execute(CallRecord),
}

/// Dispatcher step 7: open the approval (spec 12 §7.1), wait inline (§7.2), and on an inline approval run the 7.5
/// check and its CASes.
#[async_trait]
pub(crate) trait ApprovalsPort: Send + Sync + 'static {
    async fn ask(&self, ask: InlineAsk) -> AskOutcome;
}

/// One published decision: a wake-up only. The `approvals` row stays authoritative (spec 12 D-11), so a waiter
/// re-reads it after every notice.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct DecisionNotice {
    pub(crate) approval: ApprovalId,
    pub(crate) state: ApprovalState,
}

/// What a subscriber sees.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum BusEvent {
    /// A decision for the subscribed approval.
    Decided(ApprovalState),
    /// The subscriber fell behind and notices were dropped: re-read the row.
    Lagged,
    /// The bus is gone: fall back to the store poll.
    Closed,
}

/// The in-process broadcast that `ApprovalService::decide` feeds and the inline wait subscribes to (spec 12 §7.2,
/// §7.3 step 3). A dropped notice only delays the waiter until its 1 000 ms store poll.
#[derive(Debug)]
pub(crate) struct DecisionBus {
    tx: Mutex<Option<broadcast::Sender<DecisionNotice>>>,
}

/// A subscription to one approval's decision.
#[derive(Debug)]
pub(crate) struct DecisionSubscription {
    approval: ApprovalId,
    rx: Option<broadcast::Receiver<DecisionNotice>>,
}

impl DecisionBus {
    /// Notices buffered per subscriber before it lags.
    pub(crate) const CAPACITY: usize = 256;

    pub(crate) fn new() -> Self {
        let (tx, _) = broadcast::channel(Self::CAPACITY);
        Self {
            tx: Mutex::new(Some(tx)),
        }
    }

    /// Subscribe BEFORE the store read that checks whether the approval is already decided, so no decision is lost
    /// between the two.
    pub(crate) fn subscribe(&self, approval: ApprovalId) -> DecisionSubscription {
        let rx = self.sender().map(|tx| tx.subscribe());
        DecisionSubscription { approval, rx }
    }

    /// Publish after the decision's commit. Without subscribers the notice is dropped.
    pub(crate) fn publish(&self, approval: ApprovalId, state: ApprovalState) {
        if let Some(tx) = self.sender() {
            // An error means no subscriber; nobody waits inline for this approval.
            let _ = tx.send(DecisionNotice { approval, state });
        }
    }

    /// Ends every subscription (daemon shutdown); waiters then rely on the store poll.
    pub(crate) fn close(&self) {
        self.tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    fn sender(&self) -> Option<broadcast::Sender<DecisionNotice>> {
        self.tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl Default for DecisionBus {
    fn default() -> Self {
        Self::new()
    }
}

impl DecisionSubscription {
    /// The next event for this approval; notices for other approvals are skipped.
    pub(crate) async fn next(&mut self) -> BusEvent {
        let Some(rx) = self.rx.as_mut() else {
            return BusEvent::Closed;
        };
        loop {
            match rx.recv().await {
                Ok(n) if n.approval == self.approval => return BusEvent::Decided(n.state),
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => return BusEvent::Lagged,
                Err(broadcast::error::RecvError::Closed) => return BusEvent::Closed,
            }
        }
    }
}

/// The router as `run_turn` sees it (spec 12 §4.2 step 3; spec 05 §12.1). `RouteDecision::Use` continues the
/// attempt; `WaitUntil`, `WaitForUnseal` and `WaitForLogin` become `NoRoute`; `NoEligibleProvider` aborts the run.
/// A store failure is no decision: it is returned as `Err` and never becomes `NoEligibleProvider` (spec 05
/// decision 89).
#[async_trait]
pub(crate) trait RoutePort: Send + Sync + 'static {
    /// Spec 05's `Router::route`: loads the status rows and profiles, then runs the pure §12.2 decision.
    /// `req.vault_sealed` is read through the `VaultStatus` port at route time (spec 12 §17.7). A failure of the
    /// router's `ProviderStateStore` passes through as `RuntimeError::Store(..)`, so spec 12 §9 applies: the
    /// step is retried on `Store(Unavailable | Backend)` and every other error is terminal.
    async fn route(&self, req: RouteRequest) -> Result<RouteDecision, RuntimeError>;
}

/// What context assembly needs for one attempt (spec 12 §4.2 step 5).
#[derive(Clone)]
pub(crate) struct ContextRequest {
    /// The run as read by this step: its pinned `rules_digest`, its `vendor_session` (13) and its taint.
    pub(crate) run: RunRecord,
    /// The turn being run.
    pub(crate) turn_no: u32,
    /// The number of the attempt the context is for: crash-recovery attempts (> 1) always replay (spec 05 §4.11
    /// condition 3).
    pub(crate) attempt: u32,
    /// The turn input row of `(run, turn_no)` (block B5), stored by step 4 with `put_turn_input`.
    pub(crate) turn_input: MessageRecord,
    /// The routed provider (step 3) and the model the route chose for it.
    pub(crate) provider: ProviderId,
    pub(crate) model: Option<String>,
    /// The routed provider's harness: its capabilities and `resume_verdict` (spec 05 §4.11).
    pub(crate) harness: Arc<dyn ProviderHarness>,
    /// Now, from the injected clock.
    pub(crate) now_ms: EpochMs,
}

impl std::fmt::Debug for ContextRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextRequest")
            .field("run", &self.run.run_id)
            .field("turn_no", &self.turn_no)
            .field("attempt", &self.attempt)
            .field("provider", &self.provider)
            .finish_non_exhaustive()
    }
}

/// What context assembly hands to the attempt (spec 12 §4.2 steps 6 and 8): the parts of spec 05's `TurnRequest`
/// it decides and the columns of `NewAttempt` it fixes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AssembledContext {
    /// Blocks B0 to B2 (11.1), for the vendor's system-prompt slot.
    pub(crate) system_prompt: String,
    /// The replayed context, or on a resume only what is new since the session's last turn.
    pub(crate) input: TurnInput,
    /// A fresh vendor session or the resume of the run's one (13).
    pub(crate) session: SessionDirective,
    /// `turns.session_mode`, matching `session`.
    pub(crate) session_mode: SessionMode,
    /// The resumed session's last cumulative usage (spec 05 §9.2); `None` on a fresh session.
    pub(crate) prior_usage_snapshot: Option<UsageSnapshot>,
    /// `turns.input_digest`: SHA-256 of the canonical assembled input.
    pub(crate) input_digest: Sha256,
    /// `turns.context_manifest`: which blocks and records the context holds.
    pub(crate) context_manifest: serde_json::Value,
}

/// Context assembly as `run_turn` sees it (spec 12 §4.2 step 5, §11, §13).
#[async_trait]
pub(crate) trait ContextAssembler: Send + Sync + 'static {
    /// Decides the session mode (13) and assembles blocks B0 to B5 (11). When the context renders records of
    /// another run, it commits `add_run_taint` for them before it returns (3.3); without that commit it fails, and
    /// no attempt begins.
    async fn assemble(&self, req: ContextRequest) -> Result<AssembledContext, RuntimeError>;
}

/// The provider half of an attempt as `run_turn` sees it (spec 12 §4.2 steps 6, 8 and 9; §4.3): the harness of
/// the routed provider, its capabilities (whether the attempt's gate starts `Waiting`), the turn and its stops.
#[async_trait]
pub(crate) trait TurnRunner: Send + Sync + 'static {
    /// The harness of `provider`; `None` when the routing configuration has none.
    fn harness(&self, provider: &ProviderId) -> Option<Arc<dyn ProviderHarness>>;

    /// The provider's capabilities, which make the attempt's gate (spec 05 §4.6a).
    fn capabilities(&self, provider: &ProviderId) -> Option<ProviderCapabilities> {
        self.harness(provider).map(|h| h.capabilities())
    }

    /// Runs the attempt on `provider` (spec 05 §3.1). A provider without a harness reaches no vendor, so it is an
    /// `Err` of class `ProcessFailed`, the class of a turn that could not be started (spec 05 §2).
    async fn execute_turn(
        &self,
        provider: &ProviderId,
        req: TurnRequest,
        sink: &dyn ProviderEventSink,
    ) -> Result<TurnReceipt, ProviderError> {
        match self.harness(provider) {
            Some(h) => h.execute_turn(req, sink).await,
            None => Err(ProviderError::new(
                ProviderErrorClass::ProcessFailed,
                "no harness for the provider",
            )),
        }
    }

    /// Interrupts the attempt (spec 05 §4.7). A provider without a harness runs no attempt: `Ok(false)`.
    async fn interrupt(
        &self,
        provider: &ProviderId,
        turn: TurnAttemptRef,
        kind: InterruptKind,
    ) -> Result<bool, ProviderError> {
        match self.harness(provider) {
            Some(h) => h.interrupt(turn, kind).await,
            None => Ok(false),
        }
    }
}

/// The daemon builds `Harnesses` from `routing.toml` (spec 05 §12.1) and hands it to the runtime.
impl TurnRunner for Harnesses {
    fn harness(&self, provider: &ProviderId) -> Option<Arc<dyn ProviderHarness>> {
        self.0.get(provider).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use uuid::Uuid;

    fn id(n: u128) -> ApprovalId {
        ApprovalId::from_uuid(Uuid::from_u128(n))
    }

    #[tokio::test]
    async fn subscriber_sees_only_its_approval() {
        let bus = DecisionBus::new();
        let mut sub = bus.subscribe(id(2));
        bus.publish(id(1), ApprovalState::Rejected);
        bus.publish(id(2), ApprovalState::Approved);
        assert_eq!(sub.next().await, BusEvent::Decided(ApprovalState::Approved));
    }

    #[tokio::test]
    async fn publish_without_subscribers_is_dropped() {
        let bus = DecisionBus::default();
        bus.publish(id(1), ApprovalState::Approved);
        let mut sub = bus.subscribe(id(1));
        bus.publish(id(1), ApprovalState::Expired);
        assert_eq!(sub.next().await, BusEvent::Decided(ApprovalState::Expired));
    }

    #[tokio::test]
    async fn lagging_subscriber_is_told_to_reread() {
        let bus = DecisionBus::new();
        let mut sub = bus.subscribe(id(9));
        for n in 0..(DecisionBus::CAPACITY as u128 + 1) {
            bus.publish(id(1000 + n), ApprovalState::Approved);
        }
        assert_eq!(sub.next().await, BusEvent::Lagged);
    }

    #[tokio::test]
    async fn close_ends_subscriptions() {
        let bus = DecisionBus::new();
        let mut before = bus.subscribe(id(1));
        bus.close();
        assert_eq!(before.next().await, BusEvent::Closed);
        let mut after = bus.subscribe(id(1));
        assert_eq!(after.next().await, BusEvent::Closed);
        bus.publish(id(1), ApprovalState::Approved);
    }

    /// A policy that must not be consulted (the hold is checked first).
    struct HeldPolicy {
        hold: AtomicBool,
    }

    impl PolicyPort for HeldPolicy {
        fn evaluate(&self, _inp: &EvalInput<'_>) -> Evaluation {
            panic!("policy evaluated while the sealed hold is set")
        }

        fn sealed_hold(&self) -> bool {
            self.hold.load(Ordering::SeqCst)
        }
    }

    /// A router that routes every attended turn to claude and makes unattended ones wait for a login. With
    /// `store_down` its provider state store cannot be reached, and every route fails with
    /// `Store(Unavailable)`.
    struct FixedRouter {
        store_down: bool,
    }

    #[async_trait]
    impl RoutePort for FixedRouter {
        async fn route(&self, req: RouteRequest) -> Result<RouteDecision, RuntimeError> {
            if self.store_down {
                return Err(RuntimeError::Store(crate::store::StoreError::Unavailable));
            }
            if req.trigger == daromadar_types::TriggerOrigin::Scheduled {
                return Ok(RouteDecision::WaitForLogin { skipped: vec![] });
            }
            Ok(RouteDecision::Use {
                provider: ProviderId::claude(),
                model: Some("claude-sonnet-5-5".into()),
                effort: None,
                sticky: req.previous_provider.is_some(),
            })
        }
    }

    fn route_request(trigger: daromadar_types::TriggerOrigin) -> RouteRequest {
        RouteRequest {
            role: None,
            trigger,
            needs: daromadar_providers::RouteNeeds {
                tools: daromadar_providers::ToolNeed::Mcp,
                structured_output: false,
                image_input: false,
            },
            previous_provider: Some(ProviderId::claude()),
            exclude: Default::default(),
            now_ms: 1,
            vault_sealed: true,
        }
    }

    #[tokio::test]
    async fn route_port_is_object_safe() {
        let port: Arc<dyn RoutePort> = Arc::new(FixedRouter { store_down: false });
        let used = port
            .route(route_request(daromadar_types::TriggerOrigin::Interactive))
            .await
            .unwrap();
        assert!(
            matches!(used, RouteDecision::Use { ref provider, sticky: true, .. } if *provider == ProviderId::claude()),
            "{used:?}"
        );
        let waits = port
            .route(route_request(daromadar_types::TriggerOrigin::Scheduled))
            .await
            .unwrap();
        assert_eq!(waits, RouteDecision::WaitForLogin { skipped: vec![] });
    }

    /// A store failure reaches `run_turn` as an error, not as a decision, and is one that spec 12 §9 retries.
    #[tokio::test]
    async fn route_port_passes_a_store_failure_through() {
        let port: Arc<dyn RoutePort> = Arc::new(FixedRouter { store_down: true });
        for trigger in [
            daromadar_types::TriggerOrigin::Interactive,
            daromadar_types::TriggerOrigin::Scheduled,
        ] {
            match port.route(route_request(trigger)).await {
                Err(RuntimeError::Store(err @ crate::store::StoreError::Unavailable)) => {
                    assert!(err.is_transient(), "spec 12 §9 retries Store(Unavailable)");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    /// A harness that never reaches a vendor; `interrupt` reports an active attempt.
    struct Offline(ProviderId);

    #[async_trait]
    impl ProviderHarness for Offline {
        fn id(&self) -> &ProviderId {
            &self.0
        }
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                kind: daromadar_providers::ProviderKind::ClaudeCli,
                tool_path: daromadar_providers::ToolPath::McpHttp,
                tool_less_turns: true,
                structured_output: false,
                vendor_resume: true,
                reports_tool_inventory: true,
                usage: daromadar_providers::UsageCapabilities::default(),
                rate_limit_signal: daromadar_providers::RateLimitSignal::Structured,
                image_input: false,
                max_concurrent_turns: 1,
            }
        }
        async fn health(&self) -> daromadar_providers::HealthReport {
            daromadar_providers::HealthReport::default()
        }
        async fn login_status(&self) -> Result<daromadar_providers::LoginStatus, ProviderError> {
            Ok(daromadar_providers::LoginStatus::LoggedOut)
        }
        async fn self_test(
            &self,
            _mode: daromadar_providers::SelfTestMode,
        ) -> Result<daromadar_providers::SelfTestReport, ProviderError> {
            Err(ProviderError::new(
                ProviderErrorClass::AuthRequired,
                "logged_out",
            ))
        }
        fn resume_verdict(
            &self,
            _prior: &daromadar_providers::VendorSessionRef,
            _ctx: &daromadar_providers::ResumeContext,
        ) -> daromadar_providers::ResumeVerdict {
            daromadar_providers::ResumeVerdict::Replay {
                reason: daromadar_providers::ReplayReason::ResumeDisabled,
            }
        }
        async fn execute_turn(
            &self,
            _req: TurnRequest,
            _sink: &dyn ProviderEventSink,
        ) -> Result<TurnReceipt, ProviderError> {
            Err(ProviderError::new(ProviderErrorClass::Transient, "offline"))
        }
        async fn interrupt(
            &self,
            _turn: TurnAttemptRef,
            _kind: InterruptKind,
        ) -> Result<bool, ProviderError> {
            Ok(true)
        }
    }

    struct NoSink;

    impl ProviderEventSink for NoSink {
        fn emit(&self, _event: daromadar_providers::ProviderEvent) {}
    }

    fn turn_request() -> TurnRequest {
        let (_tx, control) =
            tokio::sync::watch::channel(daromadar_providers::TurnSignal::default());
        TurnRequest {
            workspace_id: daromadar_types::WorkspaceId::from_uuid(Uuid::from_u128(1)),
            run_id: daromadar_types::RunId::from_uuid(Uuid::from_u128(2)),
            turn_id: daromadar_types::TurnId::from_uuid(Uuid::from_u128(3)),
            turn_no: 1,
            attempt: 1,
            trigger: daromadar_types::TriggerOrigin::Interactive,
            role: "default".into(),
            model: None,
            effort: None,
            system_prompt: "rules".into(),
            input: TurnInput::Replay { items: vec![] },
            session: SessionDirective::Fresh {
                session_uuid: Uuid::from_u128(4),
            },
            tools: daromadar_providers::ToolExposure::None,
            output_schema: None,
            prior_usage_snapshot: None,
            limits: daromadar_providers::TurnLimits {
                deadline_ms: 10,
                idle_timeout_ms: 1,
                startup_timeout_ms: 1,
                max_model_requests: 1,
                max_output_tokens: 1,
            },
            control,
            gate: AttemptGate::waiting(),
            trace: daromadar_types::trace::TraceContext::parse_traceparent(
                "00-0123456789abcdef0123456789abcdef-0123456789abcdef-01",
            )
            .unwrap(),
        }
    }

    #[tokio::test]
    async fn harnesses_run_turns_by_provider() {
        let claude: Arc<dyn ProviderHarness> = Arc::new(Offline(ProviderId::claude()));
        let runner: Arc<dyn TurnRunner> = Arc::new(Harnesses(
            [(ProviderId::claude(), claude)].into_iter().collect(),
        ));
        let codex = ProviderId::codex();
        assert_eq!(
            runner.harness(&ProviderId::claude()).unwrap().id(),
            &ProviderId::claude()
        );
        assert!(runner.harness(&codex).is_none());
        let caps = runner.capabilities(&ProviderId::claude()).unwrap();
        assert_eq!(
            caps.new_attempt_gate().state(),
            daromadar_types::dispatch::GateState::Waiting
        );
        assert!(runner.capabilities(&codex).is_none());

        let delegated = runner
            .execute_turn(&ProviderId::claude(), turn_request(), &NoSink)
            .await
            .unwrap_err();
        assert_eq!(
            (delegated.class, delegated.detail.as_str()),
            (ProviderErrorClass::Transient, "offline")
        );
        let missing = runner
            .execute_turn(&codex, turn_request(), &NoSink)
            .await
            .unwrap_err();
        assert_eq!(missing.class, ProviderErrorClass::ProcessFailed);
        assert!(missing.lockdown.is_none());

        let turn = TurnAttemptRef {
            run_id: daromadar_types::RunId::from_uuid(Uuid::from_u128(2)),
            turn_no: 1,
            attempt: 1,
        };
        assert_eq!(
            runner
                .interrupt(&ProviderId::claude(), turn, InterruptKind::Kill)
                .await,
            Ok(true)
        );
        assert_eq!(
            runner
                .interrupt(&codex, turn, InterruptKind::Graceful)
                .await,
            Ok(false)
        );
    }

    /// Replays the run's history as one user item in a fresh session.
    struct ReplayAll;

    #[async_trait]
    impl ContextAssembler for ReplayAll {
        async fn assemble(&self, req: ContextRequest) -> Result<AssembledContext, RuntimeError> {
            if req.attempt == 0 {
                return Err(RuntimeError::StepResultMissing);
            }
            Ok(AssembledContext {
                system_prompt: "rules".into(),
                input: TurnInput::Replay {
                    items: vec![daromadar_providers::InputItem::UserText(
                        req.turn_input.content.to_string(),
                    )],
                },
                session: SessionDirective::Fresh {
                    session_uuid: Uuid::from_u128(u128::from(req.turn_no)),
                },
                session_mode: SessionMode::Replay,
                prior_usage_snapshot: None,
                input_digest: [u8::try_from(req.turn_no).unwrap_or(u8::MAX); 32],
                context_manifest: serde_json::json!({"blocks": ["b0", "b5"]}),
            })
        }
    }

    #[tokio::test]
    async fn context_assembler_is_object_safe() {
        use crate::store::fixtures::{self, run_id};
        let assembler: Arc<dyn ContextAssembler> = Arc::new(ReplayAll);
        let req = ContextRequest {
            run: fixtures::run(run_id(1)),
            turn_no: 2,
            attempt: 1,
            turn_input: fixtures::message(run_id(1), 3),
            provider: ProviderId::claude(),
            model: None,
            harness: Arc::new(Offline(ProviderId::claude())),
            now_ms: 5,
        };
        let text = format!("{req:?}");
        assert!(
            text.contains("turn_no: 2") && !text.contains("content"),
            "{text}"
        );
        let ctx = assembler.assemble(req.clone()).await.unwrap();
        assert_eq!(ctx.session_mode, SessionMode::Replay);
        assert!(matches!(ctx.session, SessionDirective::Fresh { .. }));
        assert_eq!(ctx.input_digest, [2; 32]);
        let refused = assembler
            .assemble(ContextRequest { attempt: 0, ..req })
            .await
            .unwrap_err();
        assert!(matches!(refused, RuntimeError::StepResultMissing));
    }

    #[test]
    fn policy_port_is_object_safe() {
        let port: Arc<dyn PolicyPort> = Arc::new(HeldPolicy {
            hold: AtomicBool::new(true),
        });
        assert!(port.sealed_hold());
    }
}
