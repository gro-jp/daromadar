//! [`ToolCtx`]: what a binder and a handler get besides the call (spec 16 §7.3).
//!
//! By milestone (spec 16 §9): at M2 the context has no `sandbox` field and no `holder()` or `browser_scope()`,
//! because those name `daromadar-sandbox` and `daromadar-egress` types that M2 does not build. They arrive with
//! `m5-sandbox` and `m5-egress`.

use crate::services::ToolServices;
use daromadar_types::dispatch::{CancelSignal, TurnBinding};
use daromadar_types::{CallId, Clock, Entropy, TaintSet};
use std::fmt;
use std::sync::Arc;

/// The context of one call, filled by the dispatcher (spec 12).
#[derive(Clone)]
pub struct ToolCtx {
    /// The turn attempt the call belongs to.
    pub binding: TurnBinding,
    /// The ledger row of the call.
    pub call_id: CallId,
    /// The handlers' backends.
    pub services: Arc<ToolServices>,
    /// The injected clock.
    pub clock: Arc<dyn Clock>,
    /// The injected entropy.
    pub entropy: Arc<dyn Entropy>,
    /// The run's taint when the call was admitted.
    pub run_taint: TaintSet,
    /// Cancellation of the call (spec 16 §8.2: a started handler with a committed `executing` marker is never
    /// aborted).
    pub cancel: CancelSignal,
    /// `true` when the call runs as an approved intent in `exec:{id}` after its turn ended (spec 12 §7.5).
    pub exec_after_turn: bool,
}

impl fmt::Debug for ToolCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolCtx")
            .field("binding", &self.binding)
            .field("call_id", &self.call_id)
            .field("services", &self.services)
            .field("run_taint", &self.run_taint)
            .field("cancel", &self.cancel)
            .field("exec_after_turn", &self.exec_after_turn)
            .finish_non_exhaustive()
    }
}
