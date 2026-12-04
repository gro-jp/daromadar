//! Deterministic durable-execution model, replay journal and in-memory reference store for zaamin.
//!
//! Workflows are ordinary async Rust whose context operations (steps, named promises, timers, keyed locks, child
//! runs, journaled clock/random/id reads) are recorded in a journal, so a run survives crashes and resumes by
//! replay (spec 01). This crate holds the model, the [`JournalStore`] and [`WakeSignal`] traits, the worker and
//! the in-memory store; it does no network, database, process or file I/O.
#![forbid(unsafe_code)]

mod admin;
mod cancel;
pub mod canon;
mod context;
pub mod cron;
mod error;
mod handles;
mod ids;
mod inject;
mod interrupt;
pub mod limits;
mod mem;
mod promise;
#[cfg(test)]
mod redteam;
mod retry;
pub mod state;
mod step;
mod store;
#[cfg(feature = "system")]
pub mod system;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;
mod wake;
mod worker;
mod workflow;

pub use admin::{PromiseResolver, RunAdmin, StartOptions};
pub use cancel::{CancelSignal, CancelSource};
pub use context::{RunAttemptInfo, WorkflowContext};
pub use cron::{CronExpr, FiredTick, TICK_WALK_CAP, TickPlan, plan_ticks, tick_idempotency_key};
pub use cron::{MisfirePolicy, ScheduleRecord, ScheduleSpec, TickReport};
pub use error::{LeaseLostReason, StoreError, ZaaminError};
pub use handles::{
    ChildHandle, ChildOptions, LockHandle, child_idempotency_key, child_promise_name,
    child_settlement,
};
pub use ids::{
    EpochMs, LeaseToken, RunId, ScheduleId, WorkerId, WorkflowKey, validate_keys,
    validate_workflow_name,
};
pub use inject::{Clock, Entropy, IdGen, Sleeper};
pub use interrupt::{
    BlockReason, DeterminismViolation, EntryFingerprint, Interrupt, SuspendReason,
};
pub use mem::{MemJournal, MemSubscription, MemWake, MemWorkerRow};
pub use promise::{Deadline, PromiseHandle, PromiseSettlement, Rejection, Settlement};
pub use retry::RetryPolicy;
pub use state::{EntryKind, EntryState, PromiseState, RunStatus, WaitKind};
pub use step::{
    AmoOptions, AttemptError, StepCtx, StepError, StepFailure, StepIndeterminate, StepOptions,
    idempotency_key,
};
pub use store::{
    AwaitOutcome, CancelOutcome, ClaimedRun, EnqueueOutcome, EnqueueRequest, JournalEntry,
    JournalStore, LockOutcome, NewEntry, ParentLink, PromiseCreated, PromiseRecord, RenewOutcome,
    ResolveOutcome, RetryOutcome, RunFilter, RunRecord, ScheduledTick, StartOutcome, TimerOutcome,
    WorkerInfo, run_input_digest,
};
pub use wake::{WakeEvent, WakeHint, WakeSignal, WakeSubscription};
pub use worker::{PassReport, Worker, WorkerConfig};
pub use workflow::{ErasedWorkflow, Registry, RunFailure, Workflow, WorkflowError};

/// The README's examples, compiled (and, where they do not need a server, run) by `cargo test --doc`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
