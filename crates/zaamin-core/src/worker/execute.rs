//! One execution of a claimed run (spec 01 §9.2 `execute`): reclaim limit, cancel finalization, registry dispatch,
//! replay of the body with a renewal task, and the finishing write chosen from the context's recorded interrupt or
//! the body's return value.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::Either;

use super::Inner;
use crate::context::{RunSignals, WorkflowContext};
use crate::error::ZaaminError;
use crate::ids::LeaseToken;
use crate::interrupt::{BlockReason, Interrupt};
use crate::limits;
use crate::store::ClaimedRun;
use crate::workflow::{RunFailure, WorkflowError};

/// How the body future ended.
enum BodyEnd {
    /// The body returned (`Err(_)`: it panicked outside a step closure).
    Returned(std::thread::Result<Result<serde_json::Value, WorkflowError>>),
    /// The renewal task lost the lease first; the body future was dropped.
    LeaseLost,
}

/// The finishing write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Action {
    /// No write: parked by the store, lease lost, or the store failed.
    Nothing,
    /// `finish_cancelled`.
    Cancel,
    /// `block` (determinism violation).
    Block(BlockReason),
    /// `fail`.
    Fail(RunFailure),
    /// `complete`.
    Complete(serde_json::Value),
}

/// The run failure for a `Fatal` interrupt: `ZaaminError::code`, except that a promise value that does not decode
/// is `promise_decode` (spec 01 §5.2).
pub(super) fn failure_for_fatal(e: &ZaaminError) -> RunFailure {
    let code = match e {
        ZaaminError::Codec {
            what: "promise_value",
            ..
        } => "promise_decode",
        other => other.code(),
    };
    RunFailure::engine(code, &e.to_string())
}

/// The worker action for an interrupt (spec 01 §9.2 table).
pub(super) fn action_for_interrupt(i: &Interrupt) -> Action {
    match i {
        Interrupt::Suspended(_) | Interrupt::LeaseLost | Interrupt::Store(_) => Action::Nothing,
        Interrupt::Cancelled => Action::Cancel,
        Interrupt::Blocked(v) => Action::Block(v.clone()),
        Interrupt::Fatal(e) => Action::Fail(failure_for_fatal(e)),
    }
}

impl Inner {
    /// Executes one claimed run to its next park or finish point.
    pub(super) async fn execute(&self, claimed: ClaimedRun, signals: Arc<RunSignals>) {
        let lease = claimed.lease.clone();
        let store = &self.deps.store;
        if claimed.reclaim_count > self.config.max_reclaims {
            let f = RunFailure::engine("reclaim_limit", "the run's lease expired too many times");
            log_finish("fail", &lease, store.fail(&lease, &[], f).await);
            return;
        }
        if claimed.cancel_requested {
            // §5.6: the body is not replayed; finalize marks started at-most-once entries indeterminate.
            log_finish(
                "finish_cancelled",
                &lease,
                store.finish_cancelled(&lease, &[]).await,
            );
            return;
        }
        let Some(handler) = self.registry.get(&claimed.workflow) else {
            // The claim only returns registered keys; if the registry and the claim disagree, hand the run back so
            // the version sweep parks it as `version_missing` (§9.4).
            log_finish("release_lease", &lease, store.release_lease(&lease).await);
            return;
        };
        let journal = match store.load_journal(&lease).await {
            Ok(j) => j,
            Err(e) => {
                tracing::warn!(run_id = %lease.run_id, error = %e, "zaamin load_journal failed; abandoning the run");
                return;
            }
        };
        let mut ctx = WorkflowContext::new(
            Arc::clone(&self.deps),
            &claimed,
            journal,
            Arc::clone(&signals),
        );
        let end = {
            let body = AssertUnwindSafe(handler.run_json(&mut ctx, claimed.input)).catch_unwind();
            let renewal = self.renewal(&lease, &signals);
            match futures::future::select(std::pin::pin!(body), std::pin::pin!(renewal)).await {
                Either::Left((r, _)) => BodyEnd::Returned(r),
                Either::Right(((), _)) => BodyEnd::LeaseLost,
            }
        };
        let action = self.decide(&ctx, end, &signals);
        self.perform(&lease, &mut ctx, action).await;
    }

    /// Acts on the context's recorded interrupt first, else on the return value (spec 01 §9.2 step 6).
    fn decide(&self, ctx: &WorkflowContext, end: BodyEnd, signals: &RunSignals) -> Action {
        let returned = match end {
            BodyEnd::LeaseLost => return Action::Nothing,
            BodyEnd::Returned(r) => r,
        };
        if signals.is_lease_lost() {
            return Action::Nothing;
        }
        if let Some(i) = ctx.recorded_interrupt() {
            return action_for_interrupt(i);
        }
        match returned {
            Err(_) => Action::Fail(RunFailure::engine(
                "panic",
                "the workflow body panicked outside a step closure",
            )),
            Ok(Err(WorkflowError::Interrupt(i))) => action_for_interrupt(&i),
            // The fields are public: remove what no store can hold (U+0000) and truncate the message.
            Ok(Err(WorkflowError::Failed(f))) => Action::Fail(f.storable()),
            Ok(Ok(output)) => {
                if let Some(v) = ctx.trailing_violation() {
                    return Action::Block(v);
                }
                match limits::check_payload("output", &output, self.config.payload_max_bytes) {
                    Ok(()) => Action::Complete(output),
                    Err(e) => Action::Fail(failure_for_fatal(&e)),
                }
            }
        }
    }

    async fn perform(&self, lease: &LeaseToken, ctx: &mut WorkflowContext, action: Action) {
        let store = &self.deps.store;
        let locals = ctx.take_locals();
        match action {
            Action::Nothing => {}
            Action::Cancel => log_finish(
                "finish_cancelled",
                lease,
                store.finish_cancelled(lease, &locals).await,
            ),
            Action::Block(reason) => {
                tracing::warn!(run_id = %lease.run_id, "zaamin determinism violation; run parked nondeterministic");
                log_finish("block", lease, store.block(lease, &reason).await);
            }
            Action::Fail(f) => log_finish("fail", lease, store.fail(lease, &locals, f).await),
            Action::Complete(v) => match store.complete(lease, &locals, v).await {
                Err(e) if is_refusal(&e) => {
                    // Every replay would compute the same output and be refused again, so the run would loop
                    // through reclaims until `reclaim_limit`. Fail it with the refusal's code instead. The
                    // locals are dropped: nobody replays a terminal run, and they may be what was refused.
                    tracing::warn!(run_id = %lease.run_id, error = %e, "zaamin store refused the run output; failing the run");
                    let f = failure_for_fatal(&e);
                    log_finish("fail", lease, store.fail(lease, &[], f).await);
                }
                r => log_finish("complete", lease, r),
            },
        }
    }

    /// The renewal task (spec 01 §9.2 step 4): every `renew_every_ms`, `renew`; a reported cancel sets the
    /// context flag and fires `StepCtx::cancel`; `LeaseLost`, or no successful renewal for
    /// `lease_ms − renew_every_ms` by the worker clock, marks the lease lost and ends the task (and so the body).
    async fn renewal(&self, lease: &LeaseToken, signals: &RunSignals) {
        let every = self.config.renew_every_ms;
        let budget = i64::try_from(self.config.lease_ms.saturating_sub(every)).unwrap_or(i64::MAX);
        let mut last_ok = self.deps.clock.now_ms();
        loop {
            self.deps.sleeper.sleep_ms(every).await;
            match self.deps.store.renew(lease, self.config.lease_ms).await {
                Ok(out) => {
                    last_ok = self.deps.clock.now_ms();
                    if out.cancel_requested {
                        signals.request_cancel();
                    }
                }
                Err(ZaaminError::LeaseLost { .. }) => {
                    signals.lose_lease();
                    return;
                }
                Err(e) => {
                    tracing::warn!(run_id = %lease.run_id, error = %e, "zaamin lease renewal failed");
                    if self.deps.clock.now_ms().saturating_sub(last_ok) >= budget {
                        signals.lose_lease();
                        return;
                    }
                }
            }
        }
    }
}

/// True for a store answer that replaying the run cannot change: anything but a lost lease or a backend failure
/// (for example `PayloadTooLarge` when the store's payload limit is lower than the worker's).
fn is_refusal(e: &ZaaminError) -> bool {
    !matches!(e, ZaaminError::LeaseLost { .. } | ZaaminError::Store(_))
}

fn log_finish(what: &'static str, lease: &LeaseToken, r: Result<(), ZaaminError>) {
    if let Err(e) = r {
        tracing::warn!(run_id = %lease.run_id, op = what, error = %e, "zaamin finishing write failed; lease expiry will reclaim the run");
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::context::test_support::{Harness, Script, script};
    use crate::ids::{WorkerId, WorkflowKey};
    use crate::state::RunStatus;

    fn harness() -> Harness {
        Harness::new(|r| {
            r.register(script(|ctx, input| {
                Box::pin(async move {
                    ctx.sleep("t", 1_000).await?;
                    Ok(input)
                })
            }))
            .unwrap();
        })
    }

    #[tokio::test]
    async fn missing_handler_hands_the_run_back() {
        let h = harness();
        let id = h.start::<Script>(&json!(null)).await;
        let w1 = WorkerId("w1".into());
        let mut c = h
            .store
            .claim(&w1, &h.registry.keys(), 1, 30_000)
            .await
            .unwrap()
            .remove(0);
        c.workflow = WorkflowKey::new("ghost", 1).unwrap();
        h.worker.inner.execute(c, RunSignals::new(false)).await;
        assert_eq!(h.run(id).await.status, RunStatus::Queued);
    }

    #[tokio::test]
    async fn stale_claim_is_abandoned_at_load_journal() {
        let h = harness();
        let id = h.start::<Script>(&json!(null)).await;
        let keys = h.registry.keys();
        let c = h
            .store
            .claim(&WorkerId("w1".into()), &keys, 1, 30_000)
            .await
            .unwrap()
            .remove(0);
        h.clock.advance_ms(30_000);
        h.store
            .claim(&WorkerId("w9".into()), &keys, 1, 30_000)
            .await
            .unwrap();
        h.worker.inner.execute(c, RunSignals::new(false)).await;
        let r = h.run(id).await;
        assert_eq!(
            (r.status, r.lease_worker_id),
            (RunStatus::Running, Some(WorkerId("w9".into())))
        );
        assert!(h.journal(id).await.is_empty());
    }

    #[test]
    fn lease_loss_wins_over_the_return_value() {
        let h = harness();
        let ctx = WorkflowContext::detached_for_tests();
        let signals = RunSignals::new(false);
        let ok = || BodyEnd::Returned(Ok(Ok(json!(1))));
        assert_eq!(
            h.worker.inner.decide(&ctx, ok(), &signals),
            Action::Complete(json!(1))
        );
        assert_eq!(
            h.worker.inner.decide(&ctx, BodyEnd::LeaseLost, &signals),
            Action::Nothing
        );
        signals.lose_lease();
        assert_eq!(h.worker.inner.decide(&ctx, ok(), &signals), Action::Nothing);
    }
}
