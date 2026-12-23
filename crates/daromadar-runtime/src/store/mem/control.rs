//! `MemControlStore`, spec 13's in-memory `ControlStore` (spec 13 §12, spec 12 §18): its parts, its constructors and
//! the one transaction every write method runs in.
//!
//! **Which package writes which methods.** The struct, its constructors and `MemControlStore::transact` are this
//! module's. The M2 packages that own a `ControlStore` sub-trait's behaviour (spec 11 §3.4; the package entries of
//! the M2 plan and the lead's decision in its landing log) write its methods as inherent `pub(crate)` methods of
//! `MemControlStore` with the trait's signatures, in the modules below, and test them there directly:
//!
//! | methods | package | module |
//! |---|---|---|
//! | `TenancyStore`, `TranscriptStore`, `MaintenanceStore` | P09' | `mem/{tenancy, transcript, maintenance}` |
//! | `RunStore` (its `request_cancel` and the failed and completed cascades of `set_run_status` are P13''s) | P09', P13' | `mem/{runs, cancel}` |
//! | `TurnStore` (its `abandon_turn` is P13''s) | P10', P13' | `mem/{turns, abandon}` |
//! | `NotificationStore`, `ArtifactRecordStore` | P10' | `mem/{notifications, questions, artifacts}` |
//! | `LedgerStore`, and spec 07's `GrantStore`, `BudgetStore`, `PolicyVersionStore` by delegation to `MemState`'s policy states | P11' | `mem/{ledger, orphans, policy}` |
//! | `ApprovalStore` | P13' | `mem/approvals` |
//!
//! P13' then adds the thin `impl XStore for MemControlStore` blocks that call these methods, which make
//! `MemControlStore` a `ControlStore`, and `MemControlStore::new_for_tests`, the `async fn(Arc<dyn ControlMacKey>) ->
//! Arc<dyn ControlStore>` that `assert_control_store_contract!` takes (spec 13 Tests): a one-line wrapper of
//! `MemControlStore::for_tests` (feature `test-util`), with which it runs the macro. Until then this module has no
//! trait impl, so no method of a later package exists as a stub, and no contract case runs on this store. A contract
//! case is a `pub async fn` in its group's file of `store::contract` that reaches the store only through the traits;
//! the direct tests in the modules above are the mem side of the spec 13 cases until their contract cases run.
//!
//! **Locks.** One transaction takes, in this order: the state mutex (`MemControlStore::state`), the audit log's
//! mutex ([`MemAuditLog::begin_tx`]) and, inside `abandon_turn` only, the provider store's mutex
//! ([`MemProviderStateStore::apply_sync_with`]). The last two are the reverse of spec 13 §9.1's row order
//! (`provider_profiles` / `provider_status`, then the audit chains last): the mem store needs the audit transaction
//! open before the provider rows are written, so that their events commit with them. The rule that keeps this free
//! of deadlocks: no code takes the audit log's mutex while it holds the provider store's mutex, so the commit
//! closure of `apply_sync_with` appends only through the [`MemAuditTx`] it is given, never through
//! [`MemAuditLog`] itself. No lock is held across an `.await`.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use daromadar_audit::{
    AuditConfig, AuditError, AuditTarget, MemAuditLog, MemAuditTx, NewAuditEvent, Scope,
};
use daromadar_otel::outbox::OutboxRecord;
use daromadar_providers::MemProviderStateStore;
use daromadar_types::control_mac::ControlMacKey;
use daromadar_types::{Clock, EpochMs, IdGen, WorkspaceId};

use super::MemState;
use crate::store::Emit;
use crate::store::enums::{NotificationKind, NotificationTrust, ReadState};
use crate::store::error::{StoreError, StoreResult};
use crate::store::inputs::NewNotification;
use crate::store::records::NotificationRecord;

/// SQLSTATE `XX000` (internal error): what a failed append of [`MemAuditLog`] maps to. The mem store has no
/// connection to lose, so its storage failures (the failure hook, a stored seq refused) are never `Unavailable`
/// (spec 13 §12's mapping of `AuditError::Storage`).
pub const MEM_STORAGE_SQLSTATE: &str = "XX000";

/// Spec 13's in-memory `ControlStore` (spec 13 §12, spec 12 §18): every table in one [`MemState`] behind one
/// `std::sync::Mutex`, the injected [`Clock`] as the store clock (spec 13 §2), the audit chains in a [`MemAuditLog`]
/// written inside the same lock, and the [`MemProviderStateStore`] that `abandon_turn` writes. The control-MAC key
/// serves spec 07's grant and policy-version states, and the id generator names their rows and the audit chains.
pub struct MemControlStore {
    inner: Mutex<MemState>,
    clock: Arc<dyn Clock>,
    audit: MemAuditLog,
    providers: Arc<MemProviderStateStore>,
    mac: Arc<dyn ControlMacKey>,
    ids: Arc<dyn IdGen>,
}

impl fmt::Debug for MemControlStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemControlStore")
            .field("audit", &self.audit)
            .field("providers", &self.providers)
            .finish_non_exhaustive()
    }
}

impl MemControlStore {
    /// An empty store with spec 08 §19's audit defaults. `clock` is the store clock (`db_now_ms`) and the audit
    /// log's clock; `ids` names policy-version rows and audit chains; `mac` is the `ControlMacKey` of spec 07's grant
    /// and policy-version states (spec 13 §12: both stores are built with one); `providers` is the provider state
    /// store that `abandon_turn` decertifies through, which the daemon also hands to the router.
    pub fn new(
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGen>,
        mac: Arc<dyn ControlMacKey>,
        providers: Arc<MemProviderStateStore>,
    ) -> Self {
        Self::with_audit_config(clock, ids, mac, providers, &AuditConfig::default())
    }

    /// [`MemControlStore::new`] with the audit log applying `cfg` (`audit.max_payload_size`, spec 08 §19).
    pub fn with_audit_config(
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGen>,
        mac: Arc<dyn ControlMacKey>,
        providers: Arc<MemProviderStateStore>,
        cfg: &AuditConfig,
    ) -> Self {
        let audit = MemAuditLog::with_config(clock.clone(), ids.clone(), cfg);
        MemControlStore {
            inner: Mutex::new(MemState::new()),
            clock,
            audit,
            providers,
            mac,
            ids,
        }
    }

    /// An empty store for tests (feature `test-util`, spec 00 §3.4): its clock is a `SimulatedClock` standing at
    /// the contract cases' start (2026-01-01T00:00:00Z), its ids come from `SeededIdGen::new(0)`, its provider
    /// store is new and empty, and `mac` is the control-MAC key (`assert_control_store_contract!` passes a fake key
    /// a case can seal).
    #[cfg(any(test, feature = "test-util"))]
    pub fn for_tests(mac: Arc<dyn ControlMacKey>) -> Self {
        use daromadar_types::{SeededIdGen, SimulatedClock};
        Self::new(
            Arc::new(SimulatedClock::new(
                crate::store::contract::CONTRACT_START_MS,
            )),
            Arc::new(SeededIdGen::new(0)),
            mac,
            Arc::new(MemProviderStateStore::new()),
        )
    }

    /// The audit log the store appends to (the daemon reads its chains, hands its `HeadTracker` to the runtime's
    /// `AuditIntegrity` port and writes checkpoints through it).
    pub fn audit_log(&self) -> &MemAuditLog {
        &self.audit
    }

    /// The provider state store `abandon_turn` writes (spec 05 §3.3).
    pub fn providers(&self) -> &Arc<MemProviderStateStore> {
        &self.providers
    }

    /// The store clock (spec 13 §2): `db_now_ms()`, token expiry, approval and question deadlines.
    #[allow(
        dead_code,
        reason = "the group modules of the M2 packages call it (module docs)"
    )]
    pub(crate) fn store_now_ms(&self) -> EpochMs {
        self.clock.now_ms()
    }

    /// The control-MAC key of spec 07's grant and policy-version states.
    #[allow(
        dead_code,
        reason = "the group modules of the M2 packages call it (module docs)"
    )]
    pub(crate) fn mac(&self) -> &dyn ControlMacKey {
        self.mac.as_ref()
    }

    /// The id generator of spec 07's policy-version rows.
    #[allow(
        dead_code,
        reason = "the group modules of the M2 packages call it (module docs)"
    )]
    pub(crate) fn ids(&self) -> &dyn IdGen {
        self.ids.as_ref()
    }

    /// Takes the state mutex. Every change is applied after its last fallible step, so a lock poisoned by a
    /// panicking test thread still guards a consistent state.
    pub(crate) fn state(&self) -> MutexGuard<'_, MemState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One transaction of a write method (spec 13 §13, §12 "Emit"): under the state lock `plan` reads the tables
    /// and returns its change; then `emit.notifications` and `emit.outbox` are checked as spec 13's keys and
    /// `CHECK`s check them, then `emit.audit` is appended to the audit chains (the chains last, spec 13 §9.1), and
    /// only when all of that passed is the change applied, the notifications and outbox rows inserted and the audit
    /// transaction committed. Any error writes nothing: no row, no event, no notification. A [`Planned::nothing`] (a
    /// replay, a refused CAS) writes nothing and applies no `Emit`. A change's [last step](Planned::last_step) runs
    /// after the append, right before the rows are written, so its own writes (the provider rows of `abandon_turn`)
    /// happen only when nothing else can fail and only if it succeeds itself; its own events follow `emit.audit` on
    /// the chains.
    ///
    /// `ws` is the workspace whose chain the `ws`-scoped events go to; `sys`-scoped events go to every chain (spec
    /// 08 §3.2). An audit error is mapped by [`StoreError::from_audit_append`], with [`MEM_STORAGE_SQLSTATE`] for a
    /// storage failure.
    #[allow(
        dead_code,
        reason = "the group modules of the M2 packages call it (module docs)"
    )]
    pub(crate) fn transact<R>(
        &self,
        ws: WorkspaceId,
        plan: impl FnOnce(&MemState) -> StoreResult<Planned<R>>,
    ) -> StoreResult<R> {
        let mut state = self.state();
        let Planned {
            value,
            emit,
            apply,
            last_step,
        } = plan(&state)?;
        let Some(apply) = apply else {
            return Ok(value);
        };
        // The rows first, the audit chains last (spec 13 §9.1, §13 "chain lock last"): a refused notification or
        // outbox row fails before any append, as in PostgreSQL.
        let mut notifications: Vec<NotificationRecord> = Vec::new();
        for n in emit.notifications {
            let row = notification_row(&state, &notifications, n)?;
            notifications.push(row);
        }
        check_outbox(&state, &emit.outbox)?;
        let mut tx = self.audit.begin_tx();
        append_audit(&mut tx, ws, emit.audit)?;
        if let Some(step) = last_step {
            step(&mut tx, ws)?;
        }
        apply(&mut state);
        for n in notifications {
            state.notifications.insert(n.notification_id, n);
        }
        state.outbox.extend(emit.outbox);
        tx.commit();
        Ok(value)
    }
}

/// The closure that writes a planned change's rows.
type Apply = Box<dyn FnOnce(&mut MemState)>;

/// The last fallible step of a planned change, with the transaction's audit transaction and workspace.
type LastStep = Box<dyn for<'t> FnOnce(&mut MemAuditTx<'t>, WorkspaceId) -> StoreResult<()>>;

/// A change a write method computed under the lock: the value it returns, its `Emit`, and the closure that applies
/// its rows once every fallible step of the transaction passed (see [`MemControlStore::transact`]).
#[allow(
    dead_code,
    reason = "the group modules of the M2 packages build it (module docs)"
)]
pub(crate) struct Planned<R> {
    value: R,
    emit: Emit,
    apply: Option<Apply>,
    last_step: Option<LastStep>,
}

#[allow(
    dead_code,
    reason = "the group modules of the M2 packages build it (module docs)"
)]
impl<R> Planned<R> {
    /// A change that writes: `apply` writes the method's rows, `emit` is committed with them.
    pub(crate) fn write(value: R, emit: Emit, apply: impl FnOnce(&mut MemState) + 'static) -> Self {
        Planned {
            value,
            emit,
            apply: Some(Box::new(apply)),
            last_step: None,
        }
    }

    /// Adds the change's last fallible step: it runs inside the transaction after the `Emit` was appended and
    /// checked and before any row is written, with the audit transaction to append to; an `Err` writes nothing.
    /// `abandon_turn` decertifies the provider here, through `MemProviderStateStore::apply_sync_with`, appending
    /// the facts' events inside its commit closure, so the provider rows are written only together with the rest
    /// (spec 13 §12 `abandon_turn`, `abandon_after_stop_violation_decertifies`). A [`Planned::nothing`] has none.
    pub(crate) fn last_step(
        mut self,
        step: impl for<'t> FnOnce(&mut MemAuditTx<'t>, WorkspaceId) -> StoreResult<()> + 'static,
    ) -> Self {
        if self.apply.is_some() {
            self.last_step = Some(Box::new(step));
        }
        self
    }

    /// A call that writes nothing (a replay, an idempotent repeat): its `Emit` is not applied.
    pub(crate) fn nothing(value: R) -> Self {
        Planned {
            value,
            emit: Emit::none(),
            apply: None,
            last_step: None,
        }
    }
}

impl<R: fmt::Debug> fmt::Debug for Planned<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Planned")
            .field("value", &self.value)
            .field("emit", &self.emit)
            .field("writes", &self.apply.is_some())
            .field("last_step", &self.last_step.is_some())
            .finish()
    }
}

/// Appends `events` in order inside `tx`: `ws`-scoped events to `ws`'s chain, `sys`-scoped ones to every chain, each
/// run of one target in one append (spec 08 §3.2, §6.1 rule 4). A failed append fails the whole transaction.
pub(crate) fn append_audit(
    tx: &mut MemAuditTx<'_>,
    ws: WorkspaceId,
    events: Vec<NewAuditEvent>,
) -> StoreResult<()> {
    let mut run: Vec<NewAuditEvent> = Vec::new();
    let mut target: Option<AuditTarget> = None;
    for event in events {
        let next = match event.event.scope() {
            Scope::Ws => AuditTarget::Workspace(ws),
            Scope::Sys => AuditTarget::AllWorkspaces,
        };
        if let Some(current) = target
            && current != next
        {
            tx.append(current, std::mem::take(&mut run))
                .map_err(map_audit_error)?;
        }
        target = Some(next);
        run.push(event);
    }
    if let Some(current) = target {
        tx.append(current, run).map_err(map_audit_error)?;
    }
    Ok(())
}

/// Spec 13 §12's mapping of an append error, with the mem store's storage failures as
/// [`MEM_STORAGE_SQLSTATE`].
pub(crate) fn map_audit_error(err: AuditError) -> StoreError {
    StoreError::from_audit_append(err, |_| StoreError::Backend {
        sqlstate: MEM_STORAGE_SQLSTATE.to_owned(),
    })
}

/// The `notifications` row an `Emit` inserts, checked in PostgreSQL's order against the `CHECK`s, unique keys and
/// foreign keys of spec 13 §6.5 that concern a new row with no response (the names are those of
/// `crates/daromadar-store-pg/testdata/schema.snapshot`). First the `CHECK`s, in constraint-name order as PostgreSQL
/// runs them: the body has at most 20 000 characters (`notifications_body_check`); a question is never inserted
/// through an `Emit`, only `record_question` writes one, with its response state (`notifications_check`); a tainted
/// row is `untrusted` (`notifications_check3`) and only questions and `notify_user` rows are (`notifications_check4`,
/// spec 14 INV-12); `ref` is an object (`notifications_ref_check`); the title has 1 to 300 characters
/// (`notifications_title_check`). Then the unique keys, against the stored rows and the rows of the same `Emit`
/// already accepted (`accepted`) → `AlreadyExists`. Then the foreign keys: the recipient actor, the run and the
/// source call belong to the row's workspace. A `CHECK` or foreign key failure → `Constraint` with its name.
pub(crate) fn notification_row(
    state: &MemState,
    accepted: &[NotificationRecord],
    n: NewNotification,
) -> StoreResult<NotificationRecord> {
    let constraint = |name: &str| StoreError::Constraint {
        name: name.to_owned(),
    };
    let ws = n.workspace_id;
    let title_chars = n.title.chars().count();
    let rules: [(bool, &str); 6] = [
        (n.body.chars().count() <= 20_000, "notifications_body_check"),
        (n.kind != NotificationKind::Question, "notifications_check"),
        (
            n.source_taint.is_empty() || n.trust == NotificationTrust::Untrusted,
            "notifications_check3",
        ),
        (
            n.trust != NotificationTrust::Untrusted || n.kind == NotificationKind::NotifyUser,
            "notifications_check4",
        ),
        (n.r#ref.is_object(), "notifications_ref_check"),
        (
            (1..=300).contains(&title_chars),
            "notifications_title_check",
        ),
    ];
    if let Some((_, rule)) = rules.into_iter().find(|(ok, _)| !ok) {
        return Err(constraint(rule));
    }
    let row = NotificationRecord {
        notification_id: n.notification_id,
        workspace_id: ws,
        recipient_actor_id: n.recipient_actor_id,
        run_id: n.run_id,
        kind: n.kind,
        severity: n.severity,
        trust: n.trust,
        source_taint: n.source_taint,
        title: n.title,
        body: n.body,
        options: Vec::new(),
        r#ref: n.r#ref,
        source_call_id: n.source_call_id,
        read_state: ReadState::Unread,
        response_state: None,
        response_message_seq: None,
        responded_by_actor_id: None,
        deadline_ms: None,
        promise_resolved_at_ms: None,
        created_at_ms: n.now,
        read_at_ms: None,
        responded_at_ms: None,
        redacted_at_ms: None,
        redaction_reason: None,
        redaction_no: 0,
    };
    if state
        .notifications
        .values()
        .chain(accepted)
        .any(|o| same_key(o, &row))
    {
        return Err(StoreError::AlreadyExists {
            entity: "notifications",
        });
    }
    // The foreign keys last, as PostgreSQL checks them after the row's CHECKs and unique indexes.
    if !state
        .actors
        .get(&row.recipient_actor_id)
        .is_some_and(|a| a.workspace_id == ws)
    {
        return Err(constraint(
            "notifications_workspace_id_recipient_actor_id_fkey",
        ));
    }
    if row
        .run_id
        .is_some_and(|run| !state.runs.get(&run).is_some_and(|r| r.workspace_id == ws))
    {
        return Err(constraint("notifications_workspace_id_run_id_fkey"));
    }
    if row
        .source_call_id
        .is_some_and(|call| !state.calls.get(&call).is_some_and(|c| c.workspace_id == ws))
    {
        return Err(constraint("notifications_workspace_id_source_call_id_fkey"));
    }
    Ok(row)
}

/// Whether two notification rows share a unique key of spec 13 §6.5: the primary key, `source_call_id`, or
/// `notifications_one_memory_review` (one `memory_review` row per workspace and run; rows without a run never clash,
/// as NULLs are distinct in a unique index).
fn same_key(a: &NotificationRecord, b: &NotificationRecord) -> bool {
    let review =
        |r: &NotificationRecord| r.kind == NotificationKind::MemoryReview && r.run_id.is_some();
    a.notification_id == b.notification_id
        || (a.source_call_id.is_some() && a.source_call_id == b.source_call_id)
        || (review(a) && review(b) && (a.workspace_id, a.run_id) == (b.workspace_id, b.run_id))
}

/// The keys and `CHECK`s of spec 13 §6.7's `telemetry_outbox` for the rows an `Emit` inserts, each row in
/// PostgreSQL's order: `row` an object (`telemetry_outbox_row_check` → `Constraint`), then `event_id` unique among the
/// stored rows and the earlier new ones (`AlreadyExists`), then the workspace present
/// (`telemetry_outbox_workspace_id_fkey` → `Constraint`).
pub(crate) fn check_outbox(state: &MemState, rows: &[OutboxRecord]) -> StoreResult<()> {
    let constraint = |name: &str| StoreError::Constraint {
        name: name.to_owned(),
    };
    for (i, r) in rows.iter().enumerate() {
        if !r.row.is_object() {
            return Err(constraint("telemetry_outbox_row_check"));
        }
        let mut seen = state.outbox.iter().chain(&rows[..i]);
        if seen.any(|o| o.event_id == r.event_id) {
            return Err(StoreError::AlreadyExists {
                entity: "telemetry_outbox",
            });
        }
        if r.workspace_id
            .is_some_and(|ws| !state.workspaces.contains_key(&ws))
        {
            return Err(constraint("telemetry_outbox_workspace_id_fkey"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use daromadar_audit::payloads::{ProviderState, ProviderStatusChanged, RunStatusChanged};
    use daromadar_audit::{AuditLog, NewAuditEvent};
    use daromadar_otel::outbox::{AnalyticsTable, OutboxRecord};
    use daromadar_types::control_mac::{ControlTable, FakeControlMacKey, MacStatus};
    use daromadar_types::{ActorId, CallId, NotificationId, ProviderId, TaintSet, WorkspaceId};

    use super::*;
    use crate::store::contract::{CONTRACT_MAC_KEY, CONTRACT_START_MS};
    use crate::store::fixtures::{self, run_id, turn_id, uuid};
    use crate::store::{NotificationKind, Severity};

    /// `StoreError` has no `PartialEq`: results are compared by their `Debug` text.
    macro_rules! assert_same {
        ($left:expr, $right:expr $(, $($msg:tt)+)?) => {
            assert_eq!(format!("{:?}", $left), format!("{:?}", $right) $(, $($msg)+)?)
        };
    }

    fn ws2() -> WorkspaceId {
        WorkspaceId::from_uuid(uuid(2))
    }

    fn owner_id() -> ActorId {
        ActorId::from_uuid(uuid(3))
    }

    /// A store with workspace 1 (its owner, run 50 and call 70) and an empty workspace 2, both with an audit chain.
    fn store() -> MemControlStore {
        let store = MemControlStore::for_tests(Arc::new(FakeControlMacKey::new(CONTRACT_MAC_KEY)));
        {
            let mut st = store.state();
            for ws in [fixtures::workspace(), ws2()] {
                st.workspaces.insert(ws, fixtures::workspace_row(ws));
            }
            st.actors.insert(
                owner_id(),
                fixtures::owner(fixtures::workspace(), owner_id()),
            );
            let other = ActorId::from_uuid(uuid(4));
            st.actors.insert(other, fixtures::owner(ws2(), other));
            st.runs.insert(run_id(50), fixtures::run(run_id(50)));
            let call = fixtures::call(call_id(70), run_id(50), turn_id(60), Some("toolu_a"));
            st.calls.insert(call.call_id, call);
        }
        let mut tx = store.audit_log().begin_tx();
        tx.ensure_chain(fixtures::workspace()).unwrap();
        tx.ensure_chain(ws2()).unwrap();
        tx.commit();
        store
    }

    fn call_id(n: u128) -> CallId {
        CallId::from_uuid(uuid(n))
    }

    fn ws_event() -> NewAuditEvent {
        NewAuditEvent {
            event: RunStatusChanged {
                run_id: run_id(50),
                from: "waiting_user".into(),
                to: "running".into(),
                reason_code: "resumed".into(),
            }
            .into(),
            run_id: Some(run_id(50)),
            actor_id: Some(owner_id()),
        }
    }

    fn sys_event() -> NewAuditEvent {
        NewAuditEvent {
            event: ProviderStatusChanged {
                provider_id: ProviderId::claude(),
                window: "provider".into(),
                from: ProviderState::Available,
                to: ProviderState::Uncertified,
                last_error_class: Some("lockdown_violation".into()),
                utilization_permille: None,
                resets_at_ms: None,
                backoff_until_ms: None,
            }
            .into(),
            run_id: None,
            actor_id: None,
        }
    }

    fn notice(n: u128) -> NewNotification {
        NewNotification {
            notification_id: NotificationId::from_uuid(uuid(n)),
            workspace_id: fixtures::workspace(),
            recipient_actor_id: owner_id(),
            run_id: Some(run_id(50)),
            kind: NotificationKind::RunCompleted,
            severity: Severity::Info,
            trust: NotificationTrust::Daemon,
            source_taint: TaintSet::EMPTY,
            title: "Run completed".into(),
            body: String::new(),
            r#ref: serde_json::json!({}),
            source_call_id: None,
            now: 9,
        }
    }

    fn outbox(n: u128) -> OutboxRecord {
        OutboxRecord {
            event_id: uuid(n),
            workspace_id: Some(fixtures::workspace()),
            target: AnalyticsTable::LlmTurns,
            entity_id: uuid(60),
            row: serde_json::json!({"turn_id": uuid(60).to_string()}),
        }
    }

    fn head_seq(store: &MemControlStore, ws: WorkspaceId) -> u64 {
        futures_block_on(store.audit_log().head(ws)).unwrap().seq
    }

    /// The audit log answers at once; a tiny executor keeps these tests synchronous.
    fn futures_block_on<F: std::future::Future>(f: F) -> F::Output {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(f)
    }

    /// What a write leaves: the run's title, the notification and outbox counts and both chain heads.
    fn snapshot(store: &MemControlStore) -> (String, usize, usize, u64, u64) {
        let st = store.state();
        let title = st.runs[&run_id(50)].title.clone();
        let counts = (st.notifications.len(), st.outbox.len());
        drop(st);
        (
            title,
            counts.0,
            counts.1,
            head_seq(store, fixtures::workspace()),
            head_seq(store, ws2()),
        )
    }

    fn retitle(store: &MemControlStore, emit: Emit) -> StoreResult<&'static str> {
        store.transact(fixtures::workspace(), move |st| {
            assert!(st.runs.contains_key(&run_id(50)));
            Ok(Planned::write("written", emit, |st: &mut MemState| {
                if let Some(run) = st.runs.get_mut(&run_id(50)) {
                    run.title = "renamed".into();
                }
            }))
        })
    }

    #[test]
    fn transact_commits_rows_events_notifications_and_outbox_together() {
        let store = store();
        let before = snapshot(&store);
        assert_eq!(before.3, 1, "audit.chain_created is seq 1");
        let emit = Emit {
            audit: vec![ws_event(), sys_event(), ws_event()],
            outbox: vec![outbox(80)],
            notifications: vec![notice(90)],
        };
        assert_same!(retitle(&store, emit), Ok::<_, StoreError>("written"));
        // ws, sys, ws on workspace 1's chain; the sys event once on workspace 2's.
        assert_eq!(snapshot(&store), ("renamed".into(), 1, 1, 4, 2));
        let row = store.state().notifications[&NotificationId::from_uuid(uuid(90))].clone();
        assert_eq!(
            (row.read_state, row.response_state, row.options.len()),
            (ReadState::Unread, None, 0)
        );
        assert_eq!((row.created_at_ms, row.redaction_no), (9, 0));
        let events =
            futures_block_on(store.audit_log().read_range(fixtures::workspace(), 2, 10)).unwrap();
        let types: Vec<&str> = events
            .iter()
            .map(|e| e.header.event_type.as_str())
            .collect();
        assert_eq!(
            types,
            [
                "run.status_changed",
                "provider.status_changed",
                "run.status_changed"
            ]
        );
    }

    #[test]
    fn a_failed_append_writes_nothing() {
        let store = store();
        let before = snapshot(&store);
        store.audit_log().fail_next_appends(1);
        let emit = Emit {
            audit: vec![ws_event()],
            outbox: vec![outbox(80)],
            notifications: vec![notice(90)],
        };
        assert_same!(
            retitle(&store, emit),
            Err::<(), _>(StoreError::Backend {
                sqlstate: MEM_STORAGE_SQLSTATE.into()
            })
        );
        assert_eq!(snapshot(&store), before);
        // The hook is spent: the same write now commits whole.
        let emit = Emit {
            audit: vec![ws_event()],
            outbox: vec![outbox(80)],
            notifications: vec![notice(90)],
        };
        assert_same!(retitle(&store, emit), Ok::<_, StoreError>("written"));
        assert_eq!(snapshot(&store), ("renamed".into(), 1, 1, 2, 1));
    }

    #[test]
    fn a_workspace_without_a_chain_writes_nothing() {
        let store = store();
        let before = snapshot(&store);
        let result = store.transact(WorkspaceId::from_uuid(uuid(6)), move |_| {
            Ok(Planned::write(
                (),
                Emit::audit([ws_event()]),
                |st: &mut MemState| {
                    if let Some(run) = st.runs.get_mut(&run_id(50)) {
                        run.title = "renamed".into();
                    }
                },
            ))
        });
        assert_same!(
            result,
            Err::<(), _>(StoreError::NotFound {
                entity: "audit_chain"
            })
        );
        assert_eq!(snapshot(&store), before);
    }

    #[test]
    fn nothing_and_plan_errors_write_nothing() {
        let store = store();
        let before = snapshot(&store);
        // A replay needs no chain and applies no Emit.
        let replay = store.transact(WorkspaceId::from_uuid(uuid(6)), |_| Ok(Planned::nothing(7)));
        assert_same!(replay, Ok::<_, StoreError>(7));
        let refused: StoreResult<()> = store.transact(fixtures::workspace(), |_| {
            Err(StoreError::stale("run", &["running"], "completed"))
        });
        assert!(refused.unwrap_err().is_stale("run"));
        assert_eq!(snapshot(&store), before);
        assert!(format!("{:?}", Planned::nothing(1)).contains("writes: false"));
    }

    /// `notification_row` for a row that is the first of its `Emit`.
    fn first_row(store: &MemControlStore, n: NewNotification) -> StoreResult<NotificationRecord> {
        notification_row(&store.state(), &[], n)
    }

    #[test]
    fn notification_rows_follow_spec_13_keys_and_checks() {
        let store = store();
        assert!(first_row(&store, notice(90)).is_ok());
        let stored = first_row(&store, notice(91)).unwrap();
        store
            .state()
            .notifications
            .insert(stored.notification_id, stored);
        let mut with_call = notice(92);
        with_call.source_call_id = Some(call_id(70));
        with_call.kind = NotificationKind::NotifyUser;
        let constraint = |name: &str| {
            Err::<(), _>(StoreError::Constraint {
                name: name.to_owned(),
            })
        };
        let exists = || {
            Err::<(), _>(StoreError::AlreadyExists {
                entity: "notifications",
            })
        };
        let cases: Vec<(&str, NewNotification, Result<(), StoreError>)> = vec![
            ("stored id", notice(91), exists()),
            (
                "stored id and an unknown run: the unique key before the foreign key",
                NewNotification {
                    run_id: Some(run_id(51)),
                    ..notice(91)
                },
                exists(),
            ),
            (
                "recipient of another workspace",
                NewNotification {
                    recipient_actor_id: ActorId::from_uuid(uuid(4)),
                    ..notice(93)
                },
                constraint("notifications_workspace_id_recipient_actor_id_fkey"),
            ),
            (
                "unknown run",
                NewNotification {
                    run_id: Some(run_id(51)),
                    ..notice(93)
                },
                constraint("notifications_workspace_id_run_id_fkey"),
            ),
            (
                "unknown call",
                NewNotification {
                    source_call_id: Some(call_id(71)),
                    ..notice(93)
                },
                constraint("notifications_workspace_id_source_call_id_fkey"),
            ),
            (
                "a question",
                NewNotification {
                    kind: NotificationKind::Question,
                    ..notice(93)
                },
                constraint("notifications_check"),
            ),
            (
                "empty title",
                NewNotification {
                    title: String::new(),
                    ..notice(93)
                },
                constraint("notifications_title_check"),
            ),
            (
                "long title",
                NewNotification {
                    title: "é".repeat(301),
                    ..notice(93)
                },
                constraint("notifications_title_check"),
            ),
            (
                "long body",
                NewNotification {
                    body: "b".repeat(20_001),
                    ..notice(93)
                },
                constraint("notifications_body_check"),
            ),
            (
                "ref not an object",
                NewNotification {
                    r#ref: serde_json::json!([]),
                    ..notice(93)
                },
                constraint("notifications_ref_check"),
            ),
            (
                "tainted daemon notice",
                NewNotification {
                    source_taint: TaintSet::WEB,
                    ..notice(93)
                },
                constraint("notifications_check3"),
            ),
            (
                "untrusted run notice",
                NewNotification {
                    trust: NotificationTrust::Untrusted,
                    ..notice(93)
                },
                constraint("notifications_check4"),
            ),
            // A row that breaks two CHECKs reports the first by name, as PostgreSQL runs them.
            (
                "a question with a long body",
                NewNotification {
                    kind: NotificationKind::Question,
                    body: "b".repeat(20_001),
                    ..notice(93)
                },
                constraint("notifications_body_check"),
            ),
            (
                "an untrusted run notice with an empty title",
                NewNotification {
                    trust: NotificationTrust::Untrusted,
                    title: String::new(),
                    ..notice(93)
                },
                constraint("notifications_check4"),
            ),
            (
                "a tainted daemon notice with a list as ref",
                NewNotification {
                    source_taint: TaintSet::WEB,
                    r#ref: serde_json::json!([]),
                    ..notice(93)
                },
                constraint("notifications_check3"),
            ),
            (
                "an empty title and a list as ref",
                NewNotification {
                    title: String::new(),
                    r#ref: serde_json::json!([]),
                    ..notice(93)
                },
                constraint("notifications_ref_check"),
            ),
        ];
        for (what, n, want) in cases {
            assert_same!(first_row(&store, n).map(|_| ()), want, "{what}");
        }
        // A title of 300 characters and a tainted untrusted notify_user row pass.
        let edge = NewNotification {
            title: "é".repeat(300),
            body: "b".repeat(20_000),
            kind: NotificationKind::NotifyUser,
            trust: NotificationTrust::Untrusted,
            source_taint: TaintSet::WEB,
            ..with_call.clone()
        };
        assert!(first_row(&store, edge).is_ok());
        // One memory review per workspace and run; reviews without a run never clash.
        let review = |id: u128, run: Option<daromadar_types::RunId>| NewNotification {
            kind: NotificationKind::MemoryReview,
            run_id: run,
            ..notice(id)
        };
        let stored = first_row(&store, review(94, Some(run_id(50)))).unwrap();
        store
            .state()
            .notifications
            .insert(stored.notification_id, stored);
        assert_same!(
            first_row(&store, review(95, Some(run_id(50)))).map(|_| ()),
            exists()
        );
        let unbound = first_row(&store, review(96, None)).unwrap();
        store
            .state()
            .notifications
            .insert(unbound.notification_id, unbound);
        assert!(first_row(&store, review(97, None)).is_ok());
        // An earlier row of the same Emit is a unique key like a stored one, checked before the foreign keys.
        let accepted = first_row(&store, notice(93)).unwrap();
        let again = NewNotification {
            run_id: Some(run_id(51)),
            ..notice(93)
        };
        assert_same!(
            notification_row(&store.state(), &[accepted], again).map(|_| ()),
            exists()
        );
        // Two new rows with one key, also when the second has an unknown run, are refused whole.
        let before = snapshot(&store);
        for second in [
            NewNotification {
                ..with_call.clone()
            },
            NewNotification {
                run_id: Some(run_id(51)),
                ..with_call.clone()
            },
        ] {
            let dup = Emit {
                notifications: vec![with_call.clone(), second],
                ..Emit::audit([ws_event()])
            };
            assert_same!(retitle(&store, dup), exists());
            assert_eq!(snapshot(&store), before);
        }
    }

    #[test]
    fn outbox_rows_follow_spec_13_keys_and_checks() {
        let store = store();
        store.state().outbox.push(outbox(80));
        let before = snapshot(&store);
        let exists = || StoreError::AlreadyExists {
            entity: "telemetry_outbox",
        };
        let constraint = |name: &str| StoreError::Constraint {
            name: name.to_owned(),
        };
        let unknown_ws = Some(WorkspaceId::from_uuid(uuid(6)));
        let text = serde_json::json!("text");
        let refused = [
            ("stored event id", vec![outbox(80)], exists()),
            (
                "one new event id twice",
                vec![outbox(81), outbox(81)],
                exists(),
            ),
            (
                "unknown workspace",
                vec![OutboxRecord {
                    workspace_id: unknown_ws,
                    ..outbox(82)
                }],
                constraint("telemetry_outbox_workspace_id_fkey"),
            ),
            (
                "row not an object",
                vec![OutboxRecord {
                    row: text.clone(),
                    ..outbox(83)
                }],
                constraint("telemetry_outbox_row_check"),
            ),
            // PostgreSQL's order: the CHECK, then the unique key, then the foreign key.
            (
                "a stored event id whose row is not an object",
                vec![OutboxRecord {
                    row: text.clone(),
                    ..outbox(80)
                }],
                constraint("telemetry_outbox_row_check"),
            ),
            (
                "a repeated new event id whose row is not an object",
                vec![
                    outbox(81),
                    OutboxRecord {
                        row: text,
                        ..outbox(81)
                    },
                ],
                constraint("telemetry_outbox_row_check"),
            ),
            (
                "a stored event id of an unknown workspace",
                vec![OutboxRecord {
                    workspace_id: unknown_ws,
                    ..outbox(80)
                }],
                exists(),
            ),
        ];
        for (what, rows, want) in refused {
            let emit = Emit {
                outbox: rows,
                ..Emit::none()
            };
            assert_same!(retitle(&store, emit), Err::<&str, _>(want), "{what}");
            assert_eq!(snapshot(&store), before, "{what}");
        }
        let daemon_wide = OutboxRecord {
            workspace_id: None,
            ..outbox(84)
        };
        let emit = Emit {
            outbox: vec![daemon_wide],
            ..Emit::none()
        };
        assert_same!(retitle(&store, emit), Ok::<_, StoreError>("written"));
        assert_eq!(store.state().outbox.len(), 2);
    }

    #[test]
    fn rows_are_checked_before_the_audit_append() {
        let store = store();
        let before = snapshot(&store);
        let bad_title = NewNotification {
            title: String::new(),
            ..notice(90)
        };
        // A workspace without a chain: the notification's CHECK fails first, not the append.
        let no_chain = store.transact(WorkspaceId::from_uuid(uuid(6)), move |_| {
            let emit = Emit {
                notifications: vec![bad_title],
                ..Emit::audit([ws_event()])
            };
            Ok(Planned::write((), emit, |_: &mut MemState| {}))
        });
        assert_same!(
            no_chain,
            Err::<(), _>(StoreError::Constraint {
                name: "notifications_title_check".into()
            })
        );
        // An armed append failure: the outbox CHECK fails first, and the append is never tried.
        store.audit_log().fail_next_appends(1);
        let bad_row = Emit {
            outbox: vec![OutboxRecord {
                row: serde_json::json!([]),
                ..outbox(80)
            }],
            ..Emit::audit([ws_event()])
        };
        assert_same!(
            retitle(&store, bad_row),
            Err::<(), _>(StoreError::Constraint {
                name: "telemetry_outbox_row_check".into()
            })
        );
        assert_eq!(snapshot(&store), before);
        assert_same!(
            retitle(&store, Emit::audit([ws_event()])),
            Err::<(), _>(StoreError::Backend {
                sqlstate: MEM_STORAGE_SQLSTATE.into()
            }),
            "the hook is still armed"
        );
        assert_eq!(snapshot(&store), before);
    }

    /// `abandon_turn`'s shape: the provider decertified in the last step through `apply_sync_with`, its facts'
    /// events appended inside the commit closure.
    fn decertify_last(store: &MemControlStore) -> StoreResult<&'static str> {
        use daromadar_providers::{ProviderErrorClass, StatusEvent};
        let providers = store.providers().clone();
        store.transact(fixtures::workspace(), move |_| {
            let planned = Planned::write("written", Emit::none(), |st: &mut MemState| {
                if let Some(run) = st.runs.get_mut(&run_id(50)) {
                    run.title = "renamed".into();
                }
            });
            Ok(planned.last_step(move |tx, ws| {
                let violation = StatusEvent::GateFailed {
                    class: ProviderErrorClass::LockdownViolation,
                    canary: false,
                };
                let written = providers
                    .apply_sync_with(&ProviderId::claude(), violation, 7, |facts| {
                        append_audit(tx, ws, facts.iter().map(|_| sys_event()).collect())
                    })
                    .map_err(|_| StoreError::Backend {
                        sqlstate: "23503".into(),
                    })?;
                written.map(|_| ())
            }))
        })
    }

    #[test]
    fn last_step_writes_its_rows_only_with_the_rest() {
        use daromadar_providers::{ProviderState as Status, ProviderStateStore};
        let store = store();
        futures_block_on(
            store
                .providers()
                .save_profile(&daromadar_providers::contract::claude_profile(1)),
        )
        .unwrap();
        let before = snapshot(&store);
        // The append inside the last step fails: no provider row, no event, no run change.
        store.audit_log().fail_next_appends(1);
        assert_same!(
            decertify_last(&store),
            Err::<(), _>(StoreError::Backend {
                sqlstate: MEM_STORAGE_SQLSTATE.into()
            })
        );
        assert_eq!(snapshot(&store), before);
        assert!(
            futures_block_on(store.providers().load_status())
                .unwrap()
                .is_empty()
        );
        // It succeeds: the provider row, its event on every chain and the run change commit together.
        assert_same!(decertify_last(&store), Ok::<_, StoreError>("written"));
        assert_eq!(snapshot(&store), ("renamed".into(), 0, 0, 2, 2));
        let rows = futures_block_on(store.providers().load_status()).unwrap();
        assert_eq!(rows[0].state, Status::Uncertified);
        assert!(
            store.providers().facts().is_empty(),
            "the store appended them itself"
        );
        // A plan that writes nothing runs no last step.
        let ran = Planned::nothing(()).last_step(|_, _| panic!("must not run"));
        assert!(format!("{ran:?}").contains("last_step: false"));
    }

    #[test]
    fn test_store_parts() {
        let key = Arc::new(FakeControlMacKey::new(CONTRACT_MAC_KEY));
        let store = MemControlStore::for_tests(key.clone());
        assert_eq!(store.store_now_ms(), CONTRACT_START_MS);
        assert_eq!(
            store.mac().verify(ControlTable::Grants, &[1; 32], None),
            MacStatus::Missing
        );
        key.set_sealed(true);
        assert_eq!(
            store.mac().verify(ControlTable::Grants, &[1; 32], None),
            MacStatus::KeyUnavailable
        );
        let (a, b) = (store.ids().new_id(), store.ids().new_id());
        assert_ne!(a, b);
        use daromadar_providers::ProviderStateStore;
        assert!(
            futures_block_on(store.providers().load_status())
                .unwrap()
                .is_empty()
        );
        assert!(store.state().runs.is_empty() && store.state().outbox.is_empty());
        let text = format!("{store:?}");
        assert!(
            text.starts_with("MemControlStore") && text.contains(".."),
            "{text}"
        );
        // The store's clock is the audit log's: a chain made through it records the store time.
        let mut tx = store.audit_log().begin_tx();
        let head = tx.ensure_chain(fixtures::workspace()).unwrap();
        tx.commit();
        assert_eq!(head.recorded_at_ms, CONTRACT_START_MS);
    }
}
