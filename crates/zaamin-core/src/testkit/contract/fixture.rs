//! Shared helpers of the contract cases: names, request and entry builders, and a thin driver over the store.

use std::fmt;
use std::sync::Arc;

use serde_json::{Value, json};

use super::ContractEnv;
use crate::canon;
use crate::error::ZaaminError;
use crate::ids::{LeaseToken, RunId, WorkerId, WorkflowKey};
use crate::promise::PromiseSettlement;
use crate::state::{EntryKind, EntryState, RunStatus};
use crate::store::{
    ClaimedRun, EnqueueOutcome, EnqueueRequest, JournalEntry, JournalStore, NewEntry,
    PromiseRecord, RunFilter, RunRecord,
};

/// Lease length used by the cases.
pub(crate) const LEASE_MS: u64 = 30_000;

/// Unwraps a result or option inside a contract case, panicking with `what` and the error (the cases are test
/// code compiled outside `cfg(test)`, where `unwrap` is denied).
pub(crate) trait Must<T> {
    /// The value, or a panic naming `what`.
    fn must(self, what: &str) -> T;
}

impl<T, E: fmt::Display> Must<T> for Result<T, E> {
    #[track_caller]
    fn must(self, what: &str) -> T {
        match self {
            Ok(v) => v,
            Err(e) => panic!("{what}: {e}"),
        }
    }
}

impl<T> Must<T> for Option<T> {
    #[track_caller]
    fn must(self, what: &str) -> T {
        match self {
            Some(v) => v,
            None => panic!("{what}: missing"),
        }
    }
}

/// The workflow every case runs.
pub(crate) fn wf() -> WorkflowKey {
    WorkflowKey {
        name: "contract.w".to_owned(),
        version: 1,
    }
}

/// Another registered workflow.
pub(crate) fn wf_other() -> WorkflowKey {
    WorkflowKey {
        name: "contract.other".to_owned(),
        version: 1,
    }
}

/// A key no worker registers.
pub(crate) fn wf_unregistered() -> WorkflowKey {
    WorkflowKey {
        name: "contract.w".to_owned(),
        version: 9,
    }
}

/// The keys the cases' workers register.
pub(crate) fn registered() -> Vec<WorkflowKey> {
    vec![wf(), wf_other()]
}

/// Worker `n`.
pub(crate) fn worker(n: u32) -> WorkerId {
    WorkerId(format!("contract-worker-{n}"))
}

/// A caller-chosen run id that no `IdGen` of the cases produces.
pub(crate) fn caller_id(n: u128) -> RunId {
    RunId(uuid::Uuid::from_u128(
        0xC0FF_EE00_0000_4000_8000_0000_0000_0000 | n,
    ))
}

/// A plain enqueue request of [`wf`].
pub(crate) fn req(input: Value) -> EnqueueRequest {
    EnqueueRequest {
        workflow: wf(),
        input,
        run_id: None,
        idempotency_key: None,
        priority: 0,
        not_before_ms: None,
        labels: json!({}),
        parent: None,
        schedule: None,
    }
}

fn entry(seq: u32, kind: EntryKind, name: &str, input: &Value, state: EntryState) -> NewEntry {
    NewEntry {
        seq,
        kind,
        name: name.to_owned(),
        input_hash: canon::digest(kind.as_str(), name, input),
        state,
        output: None,
        attempt: 0,
    }
}

/// A buffered local entry (`now` / `random` / `new_id`) with its value.
pub(crate) fn local(seq: u32, kind: EntryKind, value: Value) -> NewEntry {
    NewEntry {
        output: Some(value),
        ..entry(seq, kind, "", &Value::Null, EntryState::Completed)
    }
}

/// A `step` entry in `state` with `output`.
pub(crate) fn step(seq: u32, name: &str, state: EntryState, output: Option<Value>) -> NewEntry {
    NewEntry {
        output,
        ..entry(seq, EntryKind::Step, name, &json!({"step": name}), state)
    }
}

/// A `step_amo` entry in `state` with `output`.
pub(crate) fn amo(seq: u32, name: &str, state: EntryState, output: Option<Value>) -> NewEntry {
    NewEntry {
        output,
        ..entry(seq, EntryKind::StepAmo, name, &json!({"amo": name}), state)
    }
}

/// A `timer` entry.
pub(crate) fn timer(seq: u32, name: &str) -> NewEntry {
    entry(
        seq,
        EntryKind::Timer,
        name,
        &Value::Null,
        EntryState::Waiting,
    )
}

/// A `promise_create` / `promise_await` / `promise_peek` entry.
pub(crate) fn promise(seq: u32, kind: EntryKind, name: &str) -> NewEntry {
    let state = if kind == EntryKind::PromiseAwait {
        EntryState::Waiting
    } else {
        EntryState::Completed
    };
    entry(seq, kind, name, &Value::Null, state)
}

/// A `lock_acquire` entry.
pub(crate) fn acquire(seq: u32, key: &str) -> NewEntry {
    entry(
        seq,
        EntryKind::LockAcquire,
        key,
        &json!(key),
        EntryState::Waiting,
    )
}

/// A `lock_release` entry.
pub(crate) fn release(seq: u32, key: &str) -> NewEntry {
    entry(
        seq,
        EntryKind::LockRelease,
        key,
        &json!(key),
        EntryState::Completed,
    )
}

/// A `child` entry recording the child's id.
pub(crate) fn child_entry(seq: u32, name: &str, child: RunId) -> NewEntry {
    NewEntry {
        output: Some(json!(child.to_string())),
        ..entry(
            seq,
            EntryKind::Child,
            name,
            &json!({"workflow": "contract.w", "version": 1, "input": {"child": name}}),
            EntryState::Completed,
        )
    }
}

/// Everything a zombie or failed write must leave unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Snapshot {
    runs: Vec<RunRecord>,
    journals: Vec<Vec<JournalEntry>>,
    promises: Vec<Option<PromiseRecord>>,
}

/// Promise names the snapshots read for every run.
const SNAPSHOT_PROMISES: [&str; 3] = ["p", "q", "child:c"];

/// A driver over one environment.
pub(crate) struct Fx<'a> {
    pub(crate) env: &'a dyn ContractEnv,
    pub(crate) store: Arc<dyn JournalStore>,
}

impl<'a> Fx<'a> {
    /// A driver for `env`.
    pub(crate) fn new(env: &'a dyn ContractEnv) -> Self {
        Self {
            env,
            store: env.store(),
        }
    }

    /// The store clock of the environment.
    pub(crate) async fn now(&self) -> i64 {
        self.env.now_ms().await
    }

    /// Advances the store clock.
    pub(crate) async fn advance(&self, ms: u64) {
        self.env.advance_ms(ms).await;
    }

    /// Enqueues `r` and returns the new run's id.
    pub(crate) async fn start_req(&self, r: EnqueueRequest) -> RunId {
        match self.store.enqueue(r).await.must("enqueue") {
            EnqueueOutcome::Created(id) => id,
            other => panic!("enqueue: expected Created, got {other:?}"),
        }
    }

    /// Enqueues a run of [`wf`] with `input`.
    pub(crate) async fn start(&self, input: Value) -> RunId {
        self.start_req(req(input)).await
    }

    /// Claims up to `max` runs as worker `w`.
    pub(crate) async fn claim_max(&self, w: u32, max: u32) -> Vec<ClaimedRun> {
        self.store
            .claim(&worker(w), &registered(), max, LEASE_MS)
            .await
            .must("claim")
    }

    /// Claims exactly one run as worker `w` and checks it is `run`.
    pub(crate) async fn claim_only(&self, run: RunId, w: u32) -> ClaimedRun {
        let mut got = self.claim_max(w, 1).await;
        assert_eq!(got.len(), 1, "claim_only: expected one due run");
        let c = got.remove(0);
        assert_eq!(c.lease.run_id, run, "claim_only: claimed another run");
        c
    }

    /// Enqueues and claims a run of [`wf`] as worker 1.
    pub(crate) async fn running(&self, input: Value) -> (RunId, LeaseToken) {
        let id = self.start(input).await;
        let c = self.claim_only(id, 1).await;
        (id, c.lease)
    }

    /// Lets the lease of a running run expire and reclaims it as worker `w`.
    pub(crate) async fn reclaim(&self, run: RunId, w: u32) -> LeaseToken {
        let r = self.run(run).await;
        let exp = r.lease_expires_at_ms.must("reclaim: lease expiry");
        let now = self.now().await;
        if exp > now {
            self.advance(u64::try_from(exp - now).unwrap_or(0)).await;
        }
        self.claim_only(run, w).await.lease
    }

    /// The run row (must exist).
    pub(crate) async fn run(&self, id: RunId) -> RunRecord {
        self.store
            .get_run(&id)
            .await
            .must("get_run")
            .must("run row")
    }

    /// The run's status.
    pub(crate) async fn status(&self, id: RunId) -> RunStatus {
        self.run(id).await.status
    }

    /// The run's journal.
    pub(crate) async fn journal(&self, id: RunId) -> Vec<JournalEntry> {
        self.store
            .load_journal_unfenced(&id)
            .await
            .must("load_journal_unfenced")
    }

    /// The journal row at `seq` (must exist).
    pub(crate) async fn entry(&self, id: RunId, seq: u32) -> JournalEntry {
        self.journal(id)
            .await
            .into_iter()
            .find(|e| e.seq == seq)
            .must("journal entry")
    }

    /// Whether the journal has a row at `seq`.
    pub(crate) async fn has_entry(&self, id: RunId, seq: u32) -> bool {
        self.journal(id).await.iter().any(|e| e.seq == seq)
    }

    /// The promise row (must exist).
    pub(crate) async fn promise(&self, id: RunId, name: &str) -> PromiseRecord {
        self.store
            .get_promise(&id, name)
            .await
            .must("get_promise")
            .must("promise row")
    }

    /// The settlement of a promise row (must exist).
    pub(crate) async fn settlement(&self, id: RunId, name: &str) -> Option<PromiseSettlement> {
        self.promise(id, name).await.settlement
    }

    /// Every run row.
    pub(crate) async fn all_runs(&self) -> Vec<RunRecord> {
        self.store
            .list_runs(&RunFilter::default())
            .await
            .must("list_runs")
    }

    /// Runs, journals and the usual promises of every run.
    pub(crate) async fn snapshot(&self) -> Snapshot {
        let runs = self.all_runs().await;
        let mut journals = Vec::new();
        let mut promises = Vec::new();
        for r in &runs {
            journals.push(self.journal(r.run_id).await);
            for p in SNAPSHOT_PROMISES {
                promises.push(
                    self.store
                        .get_promise(&r.run_id, p)
                        .await
                        .must("get_promise"),
                );
            }
        }
        Snapshot {
            runs,
            journals,
            promises,
        }
    }
}

/// Asserts `r` is `Err(want)`.
#[track_caller]
pub(crate) fn assert_err<T: fmt::Debug>(r: Result<T, ZaaminError>, want: &ZaaminError, what: &str) {
    match r {
        Err(e) => assert_eq!(&e, want, "{what}"),
        Ok(v) => panic!("{what}: expected {want:?}, got Ok({v:?})"),
    }
}
