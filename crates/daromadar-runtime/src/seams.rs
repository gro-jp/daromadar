//! Crate-private seams between the parts of the runtime that M2 builds in parallel (the dispatcher, approvals,
//! context assembly and turns): each part calls the others through a trait here and its tests use fakes.
//!
//! | seam | called by | implemented by |
//! |---|---|---|
//! | [`PolicyPort`] | dispatcher step 5, the sealed hold (spec 12 §6.2) | `daromadar_policy::PolicyEngine` |
//! | [`ApprovalsPort`] | dispatcher step 7 (spec 12 §6.2, §7.1, §7.2, §7.5) | the approvals module |
//! | [`DecisionBus`] | `ApprovalService::decide` publishes, the inline wait subscribes (spec 12 §7.2, §7.3) | concrete |
//!
//! The route, context and turn seams take `daromadar-providers` types (spec 05 `RouteRequest`, `TurnInput`,
//! `ProviderHarness`) and are added with them.
#![allow(
    dead_code,
    reason = "the dispatcher, approval and turn modules of M2 call these seams"
)]

use std::sync::Mutex;

use async_trait::async_trait;
use daromadar_policy::{ApprovalState, EvalInput, Evaluation, HandlerSummary};
use daromadar_types::ApprovalId;
use daromadar_types::dispatch::{AttemptGate, CancelSignal, ToolResult, TurnBinding};
use tokio::sync::broadcast;

use crate::store::CallRecord;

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

    #[test]
    fn policy_port_is_object_safe() {
        let port: Arc<dyn PolicyPort> = Arc::new(HeldPolicy {
            hold: AtomicBool::new(true),
        });
        assert!(port.sealed_hold());
    }
}
