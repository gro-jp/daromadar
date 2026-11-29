//! What a running context shares with its worker: the injected dependencies, the per-run signals set by the
//! renewal task, and the guarded invocation of step closures (spec 01 §5.1, §5.6, §9.2).

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt as _;
use futures::future::Either;

use crate::cancel::{CancelSignal, CancelSource};
use crate::inject::{Clock, Entropy, IdGen, Sleeper};
use crate::step::AttemptError;
use crate::store::JournalStore;

/// The store and injected sources a context and its worker use.
pub(crate) struct EngineDeps {
    /// The journal store.
    pub(crate) store: Arc<dyn JournalStore>,
    /// Worker clock (journaled `now`, timer and retry times).
    pub(crate) clock: Arc<dyn Clock>,
    /// Ids for journaled `new_id` (child run ids).
    pub(crate) ids: Arc<dyn IdGen>,
    /// Entropy for journaled `random_u64`.
    pub(crate) entropy: Arc<dyn Entropy>,
    /// Attempt timeouts, inline backoff and renewal.
    pub(crate) sleeper: Arc<dyn Sleeper>,
    /// Maximum serialized payload.
    pub(crate) payload_max_bytes: u32,
    /// Longest retry backoff slept inline instead of parking.
    pub(crate) inline_backoff_max_ms: u64,
}

impl std::fmt::Debug for EngineDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineDeps")
            .field("payload_max_bytes", &self.payload_max_bytes)
            .field("inline_backoff_max_ms", &self.inline_backoff_max_ms)
            .finish_non_exhaustive()
    }
}

/// Flags shared between one execution's context and its renewal task.
///
/// `cancel_requested` is the context's in-memory cancel flag (spec 01 §5.6); `lease_lost` makes the next context
/// operation return `Interrupt::LeaseLost`. Both also fire the `StepCtx::cancel` signal of an in-flight closure.
#[derive(Debug)]
pub(crate) struct RunSignals {
    cancel_requested: AtomicBool,
    lease_lost: AtomicBool,
    step_cancel: CancelSource,
}

impl RunSignals {
    /// Signals for a fresh execution; `cancel_requested` comes from the claim.
    pub(crate) fn new(cancel_requested: bool) -> Arc<Self> {
        let (step_cancel, _) = CancelSignal::pair();
        let s = Self {
            cancel_requested: AtomicBool::new(false),
            lease_lost: AtomicBool::new(false),
            step_cancel,
        };
        if cancel_requested {
            s.request_cancel();
        }
        Arc::new(s)
    }

    /// A cancel request was observed (claim, renewal or a `Cancelled` store outcome).
    pub(crate) fn request_cancel(&self) {
        self.cancel_requested.store(true, Ordering::SeqCst);
        self.step_cancel.fire();
    }

    /// The lease is lost or presumed lost.
    pub(crate) fn lose_lease(&self) {
        self.lease_lost.store(true, Ordering::SeqCst);
        self.step_cancel.fire();
    }

    /// Fires `StepCtx::cancel` only (shutdown past the grace period).
    pub(crate) fn fire_step_cancel(&self) {
        self.step_cancel.fire();
    }

    /// Whether a cancel request was observed.
    pub(crate) fn is_cancel_requested(&self) -> bool {
        self.cancel_requested.load(Ordering::SeqCst)
    }

    /// Whether the lease is lost.
    pub(crate) fn is_lease_lost(&self) -> bool {
        self.lease_lost.load(Ordering::SeqCst)
    }

    /// The signal handed to step closures.
    pub(crate) fn step_signal(&self) -> CancelSignal {
        self.step_cancel.signal()
    }
}

/// How one guarded closure invocation ended.
#[derive(Debug)]
pub(crate) enum AttemptOutcome<T> {
    /// The closure's future completed.
    Done(Result<T, AttemptError>),
    /// The closure (or its future) panicked.
    Panicked,
    /// The timeout fired first; the closure's future was dropped.
    TimedOut,
}

/// Awaits the future returned by a [`call_guarded`] closure call under `catch_unwind`, with an optional timeout
/// through the injected sleeper. A panic while building the future (`Err` input) counts as a panic of the attempt.
pub(crate) async fn guarded_attempt<T, Fut>(
    fut: std::thread::Result<Fut>,
    timeout_ms: Option<u64>,
    sleeper: Arc<dyn Sleeper>,
) -> AttemptOutcome<T>
where
    Fut: Future<Output = Result<T, AttemptError>> + Send,
{
    let Ok(fut) = fut else {
        return AttemptOutcome::Panicked;
    };
    let guarded = AssertUnwindSafe(fut).catch_unwind();
    let finished = match timeout_ms {
        None => guarded.await,
        Some(ms) => {
            let guarded = std::pin::pin!(guarded);
            match futures::future::select(guarded, sleeper.sleep_ms(ms)).await {
                Either::Left((r, _)) => r,
                Either::Right(_) => return AttemptOutcome::TimedOut,
            }
        }
    };
    match finished {
        Ok(r) => AttemptOutcome::Done(r),
        Err(_) => AttemptOutcome::Panicked,
    }
}

/// Calls `f` under `catch_unwind` (a closure that panics before returning its future).
pub(crate) fn call_guarded<R>(f: impl FnOnce() -> R) -> std::thread::Result<R> {
    std::panic::catch_unwind(AssertUnwindSafe(f))
}
