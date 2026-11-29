//! Wake hints (spec 01 §8). Hints are only hints: correctness rests on the store's due index and polling (G5).

use crate::error::ZaaminError;
use crate::ids::RunId;

/// A source of wake hints (PostgreSQL LISTEN/NOTIFY, Valkey pub/sub, in-memory).
#[async_trait::async_trait]
pub trait WakeSignal: Send + Sync + 'static {
    /// Must not return until the subscription is active (LISTEN committed / SUBSCRIBE acknowledged).
    async fn subscribe(&self) -> Result<Box<dyn WakeSubscription>, ZaaminError>;
    /// Best-effort publish after a commit; used by out-of-band signals (Valkey). Errors are logged, never fatal.
    async fn publish(&self, hint: &WakeHint) -> Result<(), ZaaminError>;
}

/// An active subscription.
#[async_trait::async_trait]
pub trait WakeSubscription: Send {
    /// Waits up to `max_wait_ms` for the next event.
    async fn wait(&mut self, max_wait_ms: u64) -> WakeEvent;
}

/// What a subscription observed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WakeEvent {
    /// A hint arrived.
    Hint(WakeHint),
    /// Nothing arrived within `max_wait_ms`.
    Timeout,
    /// The subscription reconnected and hints may have been lost; the caller rescans.
    Gap,
}

/// A wake hint. The run id is diagnostic only and never trusted to pick a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct WakeHint {
    /// The run that became claimable, if known.
    pub run_id: Option<RunId>,
}
