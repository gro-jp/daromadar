//! External API wrappers over a `JournalStore` (spec 01 §8): `PromiseResolver` and `RunAdmin`.
//!
//! The embedding application authenticates callers before invoking these; zaamin performs no authorization. `by`
//! is a free-text resolver label (≤ 128 bytes, e.g. `console:actor:<uuid>`) stored as `settled_by` for audit.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Serialize;

use crate::cron::ScheduleSpec;
use crate::error::ZaaminError;
use crate::ids::{RunId, ScheduleId, WorkflowKey};
use crate::limits::{self, DEFAULT_PAYLOAD_MAX_BYTES};
use crate::promise::{PromiseSettlement, Rejection};
use crate::state::RunStatus;
use crate::store::{
    CancelOutcome, EnqueueOutcome, EnqueueRequest, JournalEntry, JournalStore, PromiseRecord,
    ResolveOutcome, RunFilter, RunRecord,
};
use crate::wake::{WakeHint, WakeSignal};
use crate::workflow::{Registry, Workflow};

async fn publish_best_effort(wake: Option<&Arc<dyn WakeSignal>>, run: RunId) {
    publish_hint(wake, Some(run)).await;
}

async fn publish_hint(wake: Option<&Arc<dyn WakeSignal>>, run_id: Option<RunId>) {
    if let Some(w) = wake
        && let Err(e) = w.publish(&WakeHint { run_id }).await
    {
        tracing::warn!(run_id = ?run_id, error = %e, "zaamin wake publish failed");
    }
}

/// Settles named promises from outside a workflow (approvals, callbacks).
#[derive(Clone)]
pub struct PromiseResolver {
    store: Arc<dyn JournalStore>,
    wake: Option<Arc<dyn WakeSignal>>,
    payload_max_bytes: u32,
}

impl std::fmt::Debug for PromiseResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromiseResolver")
            .field("wake", &self.wake.is_some())
            .field("payload_max_bytes", &self.payload_max_bytes)
            .finish_non_exhaustive()
    }
}

impl PromiseResolver {
    /// A resolver over `store`; `wake` (if any) receives a best-effort hint after each settlement. The payload
    /// limit is [`DEFAULT_PAYLOAD_MAX_BYTES`] until [`PromiseResolver::with_payload_max`] changes it.
    #[must_use]
    pub fn new(store: Arc<dyn JournalStore>, wake: Option<Arc<dyn WakeSignal>>) -> Self {
        Self {
            store,
            wake,
            payload_max_bytes: DEFAULT_PAYLOAD_MAX_BYTES,
        }
    }

    /// Sets the largest serialized promise value accepted, in bytes. Use the value given to the worker
    /// (`WorkerConfig::payload_max_bytes`) and the store, so that every layer applies the same limit.
    #[must_use]
    pub fn with_payload_max(mut self, max_bytes: u32) -> Self {
        self.payload_max_bytes = max_bytes;
        self
    }

    /// Resolves `(run, name)` with `value` (first write wins). Reserved names (`zaamin:`, `child:`) are
    /// `ReservedName`; a value over the payload limit is `PayloadTooLarge`, one containing U+0000 is
    /// `NulCharacter`.
    pub async fn resolve<T: Serialize>(
        &self,
        run: &RunId,
        name: &str,
        value: &T,
        by: &str,
    ) -> Result<ResolveOutcome, ZaaminError> {
        limits::validate_user_promise_name(name)?;
        limits::validate_settled_by(by)?;
        let value =
            serde_json::to_value(value).map_err(|e| ZaaminError::codec("promise_value", &e))?;
        // The stored form counts, as in the stores (spec 01 §3).
        let value = limits::normalized_json(value);
        limits::check_payload("promise_value", &value, self.payload_max_bytes)?;
        let out = self.store.resolve_promise(run, name, value, by).await?;
        if out == ResolveOutcome::Settled {
            publish_best_effort(self.wake.as_ref(), *run).await;
        }
        Ok(out)
    }

    /// Rejects `(run, name)`; same rules as [`PromiseResolver::resolve`], and the rejection code must be
    /// `[a-z0-9_]{1,64}` (the message has U+0000 removed and is truncated to 4 KiB). The stored value
    /// `{"code", "message"}` counts against the payload limit.
    pub async fn reject(
        &self,
        run: &RunId,
        name: &str,
        rejection: Rejection,
        by: &str,
    ) -> Result<ResolveOutcome, ZaaminError> {
        let rejection = Rejection {
            message: limits::truncate_message(&rejection.message),
            ..rejection
        };
        PromiseSettlement::Rejected(rejection.clone()).validate(
            name,
            by,
            self.payload_max_bytes,
        )?;
        let out = self.store.reject_promise(run, name, rejection, by).await?;
        if out == ResolveOutcome::Settled {
            publish_best_effort(self.wake.as_ref(), *run).await;
        }
        Ok(out)
    }

    /// The promise row, if any.
    pub async fn get(&self, run: &RunId, name: &str) -> Result<Option<PromiseRecord>, ZaaminError> {
        self.store.get_promise(run, name).await
    }
}

/// Options of [`RunAdmin::start`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartOptions {
    /// Caller-chosen run id; `None` = the store's `IdGen`.
    pub run_id: Option<RunId>,
    /// Idempotency key (≤ 256 bytes, unique across the store).
    pub idempotency_key: Option<String>,
    /// Claim priority (default 0).
    pub priority: i16,
    /// Not claimable before this time (default none).
    pub not_before_ms: Option<i64>,
    /// Labels (default `{}`, an empty object, not null).
    pub labels: serde_json::Value,
}

impl Default for StartOptions {
    fn default() -> Self {
        Self {
            run_id: None,
            idempotency_key: None,
            priority: 0,
            not_before_ms: None,
            labels: serde_json::json!({}),
        }
    }
}

/// Starting, cancelling, requeueing and inspecting runs, and registering schedules.
#[derive(Clone)]
pub struct RunAdmin {
    store: Arc<dyn JournalStore>,
    registry: Arc<Registry>,
    wake: Option<Arc<dyn WakeSignal>>,
    payload_max_bytes: u32,
}

impl std::fmt::Debug for RunAdmin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunAdmin")
            .field("registry", &self.registry)
            .field("wake", &self.wake.is_some())
            .field("payload_max_bytes", &self.payload_max_bytes)
            .finish_non_exhaustive()
    }
}

impl RunAdmin {
    /// An admin over `store` for the workflows in `registry`. The payload limit is
    /// [`DEFAULT_PAYLOAD_MAX_BYTES`] until [`RunAdmin::with_payload_max`] changes it.
    #[must_use]
    pub fn new(
        store: Arc<dyn JournalStore>,
        registry: Arc<Registry>,
        wake: Option<Arc<dyn WakeSignal>>,
    ) -> Self {
        Self {
            store,
            registry,
            wake,
            payload_max_bytes: DEFAULT_PAYLOAD_MAX_BYTES,
        }
    }

    /// Sets the largest serialized run input accepted by [`RunAdmin::start`], in bytes. Use the value given to
    /// the worker (`WorkerConfig::payload_max_bytes`) and the store, so that every layer applies the same limit.
    #[must_use]
    pub fn with_payload_max(mut self, max_bytes: u32) -> Self {
        self.payload_max_bytes = max_bytes;
        self
    }

    /// Starts a run of `W` at `registry.current_version(W::NAME)` (none → `UnknownWorkflow`). Idempotent under
    /// the identity rules of spec 01 §8: repeating the call with the same `run_id` or key, name and input returns
    /// `Existing`. On `Created`, publishes a wake hint if `wake` is set. An input over the payload limit is
    /// `PayloadTooLarge`; an input or labels containing U+0000 is `NulCharacter`.
    pub async fn start<W: Workflow>(
        &self,
        input: &W::Input,
        opts: StartOptions,
    ) -> Result<EnqueueOutcome, ZaaminError> {
        let version =
            self.registry
                .current_version(W::NAME)
                .ok_or_else(|| ZaaminError::UnknownWorkflow {
                    name: W::NAME.to_owned(),
                })?;
        let input = serde_json::to_value(input).map_err(|e| ZaaminError::codec("input", &e))?;
        // The stored form counts, as in the stores (spec 01 §3).
        let input = limits::normalized_json(input);
        limits::check_payload("input", &input, self.payload_max_bytes)?;
        limits::check_storable("labels", &opts.labels)?;
        let req = EnqueueRequest {
            workflow: WorkflowKey {
                name: W::NAME.to_owned(),
                version,
            },
            input,
            run_id: opts.run_id,
            idempotency_key: opts.idempotency_key,
            priority: opts.priority,
            not_before_ms: opts.not_before_ms,
            labels: opts.labels,
            parent: None,
            schedule: None,
        };
        let out = self.store.enqueue(req).await?;
        if let EnqueueOutcome::Created(id) = out {
            publish_best_effort(self.wake.as_ref(), id).await;
        }
        Ok(out)
    }

    /// Cancels a run (`JournalStore::cancel_run`).
    pub async fn cancel(&self, run: &RunId, reason: &str) -> Result<CancelOutcome, ZaaminError> {
        let out = self.store.cancel_run(run, reason).await?;
        if out == CancelOutcome::Requested {
            publish_best_effort(self.wake.as_ref(), *run).await;
        }
        Ok(out)
    }

    /// Requeues a `nondeterministic` or `version_missing` run (`JournalStore::requeue_blocked`).
    pub async fn requeue(&self, run: &RunId) -> Result<(), ZaaminError> {
        self.store.requeue_blocked(run).await?;
        publish_best_effort(self.wake.as_ref(), *run).await;
        Ok(())
    }

    /// The run row.
    pub async fn get(&self, run: &RunId) -> Result<Option<RunRecord>, ZaaminError> {
        self.store.get_run(run).await
    }

    /// The run's journal (unfenced inspection).
    pub async fn journal(&self, run: &RunId) -> Result<Vec<JournalEntry>, ZaaminError> {
        self.store.load_journal_unfenced(run).await
    }

    /// Counts of non-terminal runs per (key, status), sorted. A version can be unregistered once it has no rows.
    pub async fn count_runs_by_version(
        &self,
    ) -> Result<Vec<(WorkflowKey, RunStatus, u64)>, ZaaminError> {
        let filter = RunFilter {
            statuses: RunStatus::ALL
                .iter()
                .copied()
                .filter(|s| !s.is_terminal())
                .collect(),
            ..RunFilter::default()
        };
        let mut counts: BTreeMap<(WorkflowKey, RunStatus), u64> = BTreeMap::new();
        for r in self.store.list_runs(&filter).await? {
            *counts.entry((r.workflow, r.status)).or_default() += 1;
        }
        Ok(counts.into_iter().map(|((k, s), n)| (k, s, n)).collect())
    }

    /// Validates and upserts a schedule by name; returns its stable id. The input has the payload limit of run
    /// inputs. When the schedule is enabled, publishes a wake hint if `wake` is set.
    pub async fn schedule(&self, spec: ScheduleSpec) -> Result<ScheduleId, ZaaminError> {
        let spec = spec.normalized();
        spec.validate_for(self.payload_max_bytes)?;
        let enabled = spec.enabled;
        let id = self.store.upsert_schedule(spec).await?;
        if enabled {
            publish_hint(self.wake.as_ref(), None).await;
        }
        Ok(id)
    }
}
