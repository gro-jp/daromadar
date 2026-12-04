//! `MemBudgetStore` (spec 07 §12.3).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use daromadar_types::usage::UsageSource;
use daromadar_types::{ActorId, ReservationId, RunId, TurnId};

use super::{CHECK_VIOLATION, UNIQUE_VIOLATION, backend};
use crate::budget::{
    AuxKey, BudgetConfig, BudgetStore, BudgetView, ChargedUsage, OrphanScope, ReconcileOutcome,
    ReservationState, ReserveOutcome, ReserveRequest, ToolOutcomeClass,
};
use crate::error::StoreError;
use crate::facts::PolicyAuditFact;
use crate::vocab::BudgetKind;

/// A run's counters (the `daromadar.runs` budget columns, spec 13).
#[derive(Clone, Copy, Debug, Default)]
struct RunCounters {
    tokens_used: u64,
    turns_used: u32,
    consecutive_tool_errors: u32,
    consecutive_unknown_usage: u32,
}

/// One `daromadar.budget_reservations` row, reduced to what the rules read (the charged amount and the
/// usage source of a closed row live in its `BudgetReconciled` fact).
#[derive(Clone, Debug)]
struct Reservation {
    run_id: RunId,
    turn_id: Option<TurnId>,
    attempt: Option<u32>,
    aux_key: Option<AuxKey>,
    reserved: u64,
    state: ReservationState,
    /// Insertion order, for the settling order of `settle_orphans`.
    seq: u64,
}

/// The budget store's state, without its lock (see the [module docs](crate::mem)).
///
/// Runs must be registered ([`MemBudgetState::register_run`]) before they are used, as the PostgreSQL
/// store needs the `runs` row; an unknown run is `NotFound { entity: "run" }`.
#[derive(Debug, Default)]
pub struct MemBudgetState {
    runs: BTreeMap<RunId, RunCounters>,
    reservations: BTreeMap<ReservationId, Reservation>,
    next_seq: u64,
    facts: Vec<PolicyAuditFact>,
}

impl MemBudgetState {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a run's counters at zero (spec 13 `create_run`); a known run is left unchanged.
    pub fn register_run(&mut self, run_id: RunId) {
        self.runs.entry(run_id).or_default();
    }

    /// Counts one turn (`turns_used + 1`, read as `BudgetView::turn_count`). Spec 13's `end_turn` decides
    /// when a turn counts (spec 07 §12.2); the budget store never advances it itself.
    ///
    /// # Errors
    ///
    /// `NotFound { entity: "run" }`.
    pub fn count_turn(&mut self, run_id: RunId) -> Result<BudgetView, StoreError> {
        let c = self.counters_mut(run_id)?;
        c.turns_used = c.turns_used.saturating_add(1);
        self.view(run_id)
    }

    /// [`BudgetStore::view`].
    ///
    /// # Errors
    ///
    /// `NotFound { entity: "run" }`.
    pub fn view(&self, run_id: RunId) -> Result<BudgetView, StoreError> {
        let c = self
            .runs
            .get(&run_id)
            .ok_or(StoreError::NotFound { entity: "run" })?;
        let open = self
            .reservations
            .values()
            .filter(|r| r.run_id == run_id && r.state == ReservationState::Open)
            .fold(0u64, |sum, r| sum.saturating_add(r.reserved));
        Ok(BudgetView {
            tokens_used: c.tokens_used,
            tokens_reserved_open: open,
            turn_count: c.turns_used,
            consecutive_tool_errors: c.consecutive_tool_errors,
            consecutive_unknown_usage: c.consecutive_unknown_usage,
        })
    }

    /// [`BudgetStore::try_reserve`]. A request whose turn fields and `aux_key` disagree (spec 07 §12.3)
    /// is the `budget_reservations` `CHECK` (`Backend { sqlstate: "23514" }`); a second reservation for the
    /// same attempt is `budget_one_per_attempt` (`Backend { sqlstate: "23505" }`). A known
    /// `reservation_id` with the same run, attempt and key is a repeat (`Reserved`, whatever the row's
    /// state, nothing written); with another run, attempt or key it is `Backend { sqlstate: "23505" }`.
    ///
    /// # Errors
    ///
    /// As listed, or `NotFound { entity: "run" }`; nothing is written on any error.
    pub fn try_reserve(&mut self, r: &ReserveRequest) -> Result<ReserveOutcome, StoreError> {
        let shape_ok = r.turn_id.is_some() == r.attempt.is_some()
            && r.turn_id.is_none() == r.aux_key.is_some()
            && r.attempt.is_none_or(|a| a >= 1);
        if !shape_ok {
            return Err(backend(CHECK_VIOLATION));
        }
        let view = self.view(r.run_id)?;
        if let Some(existing) = self.reservations.get(&r.reservation_id) {
            // A repeat of the same request is answered from the stored row; the same id with another run,
            // attempt or key is a different reservation that reuses the key.
            let same = existing.run_id == r.run_id
                && existing.turn_id == r.turn_id
                && existing.attempt == r.attempt
                && existing.aux_key == r.aux_key;
            return if same {
                Ok(ReserveOutcome::Reserved { view })
            } else {
                Err(backend(UNIQUE_VIOLATION))
            };
        }
        if let Some(turn) = r.turn_id
            && self.reservations.values().any(|x| x.turn_id == Some(turn))
        {
            return Err(backend(UNIQUE_VIOLATION));
        }
        let level = view
            .tokens_used
            .saturating_add(view.tokens_reserved_open)
            .saturating_add(r.tokens);
        if level > r.hard_limit {
            return Ok(ReserveOutcome::Rejected { view });
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.reservations.insert(
            r.reservation_id,
            Reservation {
                run_id: r.run_id,
                turn_id: r.turn_id,
                attempt: r.attempt,
                aux_key: r.aux_key.clone(),
                reserved: r.tokens,
                state: ReservationState::Open,
                seq,
            },
        );
        self.facts.push(PolicyAuditFact::BudgetReserved {
            reservation_id: r.reservation_id,
            run_id: r.run_id,
            turn_id: r.turn_id,
            attempt: r.attempt,
            aux_key: r.aux_key.clone(),
            provider: r.provider.clone(),
            tokens: r.tokens,
        });
        Ok(ReserveOutcome::Reserved {
            view: self.view(r.run_id)?,
        })
    }

    /// [`BudgetStore::reconcile`]: `open` → `reconciled`, `tokens_used += charged`; a usage source of
    /// `Unavailable` increments `consecutive_unknown_usage`, any other resets it (spec 07 §12.4). A
    /// reservation that is no longer `open` is left unchanged and records nothing.
    ///
    /// # Errors
    ///
    /// `NotFound { entity: "budget_reservation" }`.
    pub fn reconcile(
        &mut self,
        id: ReservationId,
        u: ChargedUsage,
        cfg: &BudgetConfig,
        _now_ms: i64,
    ) -> Result<ReconcileOutcome, StoreError> {
        let res = self
            .reservations
            .get(&id)
            .ok_or(StoreError::NotFound {
                entity: "budget_reservation",
            })?
            .clone();
        let cached_cap_exceeded = u
            .cache_read_input_tokens
            .is_some_and(|c| c > cfg.max_cache_read_input_tokens_per_turn);
        let run = res.run_id;
        if res.state == ReservationState::Open {
            let before = *self.counters_mut(run)?;
            self.close(id, ReservationState::Reconciled);
            let c = self.counters_mut(run)?;
            c.tokens_used = c.tokens_used.saturating_add(u.charged_tokens);
            c.consecutive_unknown_usage = if u.source == UsageSource::Unavailable {
                c.consecutive_unknown_usage.saturating_add(1)
            } else {
                0
            };
            let after = *c;
            let view = self.view(run)?;
            self.facts.push(PolicyAuditFact::BudgetReconciled {
                reservation_id: id,
                run_id: run,
                state: ReservationState::Reconciled,
                charged_tokens: u.charged_tokens,
                cache_read_input_tokens: u.cache_read_input_tokens,
                usage_source: u.source,
                soft_crossed: cfg.soft_crossed(&view),
                hard_reached: view.tokens_used >= cfg.max_run_tokens,
            });
            self.token_breakers(run, before.tokens_used, after.tokens_used, cfg);
            self.unknown_breaker(
                run,
                before.consecutive_unknown_usage,
                after.consecutive_unknown_usage,
                cfg,
            );
        }
        let view = self.view(run)?;
        Ok(ReconcileOutcome {
            view,
            soft_crossed: cfg.soft_crossed(&view),
            hard_reached: view.tokens_used >= cfg.max_run_tokens,
            cached_cap_exceeded,
        })
    }

    /// [`BudgetStore::release`]: `open` → `released`, charged 0; no counter changes. A reservation that is
    /// no longer `open` is left unchanged and records nothing.
    ///
    /// # Errors
    ///
    /// `NotFound { entity: "budget_reservation" }`.
    pub fn release(&mut self, id: ReservationId, _now_ms: i64) -> Result<(), StoreError> {
        let res = self
            .reservations
            .get(&id)
            .ok_or(StoreError::NotFound {
                entity: "budget_reservation",
            })?
            .clone();
        if res.state != ReservationState::Open {
            return Ok(());
        }
        self.close(id, ReservationState::Released);
        // A release charges nothing and moves no counter, and `release` takes no `BudgetConfig`, so the
        // fact has no `soft_crossed` and `hard_reached = false`, even on a run past its limits (spec 07
        // §12.3, §15).
        self.facts.push(PolicyAuditFact::BudgetReconciled {
            reservation_id: id,
            run_id: res.run_id,
            state: ReservationState::Released,
            charged_tokens: 0,
            cache_read_input_tokens: None,
            usage_source: UsageSource::Unavailable,
            soft_crossed: None,
            hard_reached: false,
        });
        Ok(())
    }

    /// [`BudgetStore::settle_orphans`]: each matched `open` row → `charged_unknown` (charged = reserved),
    /// runs in id order and rows in insertion order; each affected run's `consecutive_unknown_usage`
    /// increments once. Returns the view of each affected run.
    ///
    /// # Errors
    ///
    /// `NotFound { entity: "run" }` (not reachable through the public API).
    pub fn settle_orphans(
        &mut self,
        scope: &OrphanScope,
        cfg: &BudgetConfig,
        _now_ms: i64,
    ) -> Result<Vec<BudgetView>, StoreError> {
        let live: BTreeSet<ReservationId> = match scope {
            OrphanScope::Aux { live, .. } => live.iter().copied().collect(),
            OrphanScope::Attempt { .. } | OrphanScope::AllOpen => BTreeSet::new(),
        };
        let mut by_run: BTreeMap<RunId, Vec<(u64, ReservationId)>> = BTreeMap::new();
        for (id, r) in &self.reservations {
            if r.state != ReservationState::Open {
                continue;
            }
            let matched = match scope {
                OrphanScope::Attempt { turn_id } => r.turn_id == Some(*turn_id),
                OrphanScope::Aux {
                    run_id, aux_key, ..
                } => {
                    r.run_id == *run_id && r.aux_key.as_ref() == Some(aux_key) && !live.contains(id)
                }
                OrphanScope::AllOpen => true,
            };
            if matched {
                by_run.entry(r.run_id).or_default().push((r.seq, *id));
            }
        }
        let mut views = Vec::with_capacity(by_run.len());
        for (run, mut rows) in by_run {
            rows.sort_unstable();
            let unknown_before = self.counters_mut(run)?.consecutive_unknown_usage;
            for (_, id) in rows {
                let reserved = self.reservations.get(&id).map_or(0, |r| r.reserved);
                let before = self.counters_mut(run)?.tokens_used;
                self.close(id, ReservationState::ChargedUnknown);
                let c = self.counters_mut(run)?;
                c.tokens_used = c.tokens_used.saturating_add(reserved);
                let after = c.tokens_used;
                let view = self.view(run)?;
                self.facts.push(PolicyAuditFact::BudgetReconciled {
                    reservation_id: id,
                    run_id: run,
                    state: ReservationState::ChargedUnknown,
                    charged_tokens: reserved,
                    cache_read_input_tokens: None,
                    usage_source: UsageSource::Unavailable,
                    soft_crossed: cfg.soft_crossed(&view),
                    hard_reached: view.tokens_used >= cfg.max_run_tokens,
                });
                self.token_breakers(run, before, after, cfg);
            }
            let c = self.counters_mut(run)?;
            c.consecutive_unknown_usage = c.consecutive_unknown_usage.saturating_add(1);
            let unknown_after = c.consecutive_unknown_usage;
            self.unknown_breaker(run, unknown_before, unknown_after, cfg);
            views.push(self.view(run)?);
        }
        Ok(views)
    }

    /// [`BudgetStore::record_tool_outcome`] (spec 07 §12.6).
    ///
    /// # Errors
    ///
    /// `NotFound { entity: "run" }`.
    pub fn record_tool_outcome(
        &mut self,
        run_id: RunId,
        o: ToolOutcomeClass,
        cfg: &BudgetConfig,
    ) -> Result<BudgetView, StoreError> {
        let c = self.counters_mut(run_id)?;
        let before = c.consecutive_tool_errors;
        c.consecutive_tool_errors = match o {
            ToolOutcomeClass::Success => 0,
            ToolOutcomeClass::ToolError | ToolOutcomeClass::PolicyDenied => {
                before.saturating_add(1)
            }
            ToolOutcomeClass::OwnerDenied | ToolOutcomeClass::Pending => before,
        };
        let after = c.consecutive_tool_errors;
        let limit = cfg.max_consecutive_tool_errors;
        if before < limit && after >= limit {
            self.facts.push(PolicyAuditFact::BreakerOpen {
                run_id,
                kind: BudgetKind::ConsecutiveToolErrors,
                observed: u64::from(after),
                limit: u64::from(limit),
            });
        }
        self.view(run_id)
    }

    /// [`BudgetStore::reset_error_breaker`]: the counter → 0 and one `BreakerReset` fact per call (a
    /// repeated reset after a crash records again, spec 07 §12.6, RESOLUTIONS R4).
    ///
    /// # Errors
    ///
    /// `NotFound { entity: "run" }`.
    pub fn reset_error_breaker(&mut self, run_id: RunId, _by: ActorId) -> Result<(), StoreError> {
        self.counters_mut(run_id)?.consecutive_tool_errors = 0;
        self.facts.push(PolicyAuditFact::BreakerReset {
            run_id,
            kind: BudgetKind::ConsecutiveToolErrors,
        });
        Ok(())
    }

    /// Every fact recorded so far.
    pub fn facts(&self) -> &[PolicyAuditFact] {
        &self.facts
    }

    /// Takes the facts recorded since the last drain.
    pub fn drain_facts(&mut self) -> Vec<PolicyAuditFact> {
        std::mem::take(&mut self.facts)
    }

    fn counters_mut(&mut self, run_id: RunId) -> Result<&mut RunCounters, StoreError> {
        self.runs
            .get_mut(&run_id)
            .ok_or(StoreError::NotFound { entity: "run" })
    }

    fn close(&mut self, id: ReservationId, state: ReservationState) {
        if let Some(r) = self.reservations.get_mut(&id) {
            r.state = state;
        }
    }

    /// `run_tokens` breaker facts for a `tokens_used` change: the hard limit when it is first met, and,
    /// until `m4-policy`, the lowest soft threshold when it is first met (spec 07 §12.2, RESOLUTIONS R36).
    fn token_breakers(&mut self, run_id: RunId, before: u64, after: u64, cfg: &BudgetConfig) {
        if let Some(t) = cfg.lowest_soft_threshold()
            && before < t
            && after >= t
        {
            self.facts.push(PolicyAuditFact::BreakerOpen {
                run_id,
                kind: BudgetKind::RunTokens,
                observed: after,
                limit: t,
            });
        }
        let max = cfg.max_run_tokens;
        if before < max && after >= max {
            self.facts.push(PolicyAuditFact::BreakerOpen {
                run_id,
                kind: BudgetKind::RunTokens,
                observed: after,
                limit: max,
            });
        }
    }

    /// The `unknown_usage` breaker fact when the counter first meets its limit.
    fn unknown_breaker(&mut self, run_id: RunId, before: u32, after: u32, cfg: &BudgetConfig) {
        let limit = cfg.max_unknown_usage_turns;
        if before < limit && after >= limit {
            self.facts.push(PolicyAuditFact::BreakerOpen {
                run_id,
                kind: BudgetKind::UnknownUsage,
                observed: u64::from(after),
                limit: u64::from(limit),
            });
        }
    }
}

/// The in-memory [`BudgetStore`]: a [`MemBudgetState`] behind one mutex (spec 07 §12.3: "one mutex per
/// run"; one for all runs is the same rule, stricter).
#[derive(Debug, Default)]
pub struct MemBudgetStore {
    state: Mutex<MemBudgetState>,
}

impl MemBudgetStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// See [`MemBudgetState::register_run`].
    pub fn register_run(&self, run_id: RunId) {
        super::lock(&self.state).register_run(run_id);
    }

    /// See [`MemBudgetState::count_turn`].
    ///
    /// # Errors
    ///
    /// `NotFound { entity: "run" }`.
    pub fn count_turn(&self, run_id: RunId) -> Result<BudgetView, StoreError> {
        super::lock(&self.state).count_turn(run_id)
    }

    /// Every fact recorded so far.
    pub fn facts(&self) -> Vec<PolicyAuditFact> {
        super::lock(&self.state).facts().to_vec()
    }
}

#[async_trait::async_trait]
impl BudgetStore for MemBudgetStore {
    async fn try_reserve(&self, r: ReserveRequest) -> Result<ReserveOutcome, StoreError> {
        super::lock(&self.state).try_reserve(&r)
    }

    async fn reconcile(
        &self,
        id: ReservationId,
        u: ChargedUsage,
        cfg: &BudgetConfig,
        now_ms: i64,
    ) -> Result<ReconcileOutcome, StoreError> {
        super::lock(&self.state).reconcile(id, u, cfg, now_ms)
    }

    async fn release(&self, id: ReservationId, now_ms: i64) -> Result<(), StoreError> {
        super::lock(&self.state).release(id, now_ms)
    }

    async fn settle_orphans(
        &self,
        scope: OrphanScope,
        cfg: &BudgetConfig,
        now_ms: i64,
    ) -> Result<Vec<BudgetView>, StoreError> {
        super::lock(&self.state).settle_orphans(&scope, cfg, now_ms)
    }

    async fn record_tool_outcome(
        &self,
        run_id: RunId,
        o: ToolOutcomeClass,
        cfg: &BudgetConfig,
    ) -> Result<BudgetView, StoreError> {
        super::lock(&self.state).record_tool_outcome(run_id, o, cfg)
    }

    async fn reset_error_breaker(&self, run_id: RunId, by: ActorId) -> Result<(), StoreError> {
        super::lock(&self.state).reset_error_breaker(run_id, by)
    }

    async fn view(&self, run_id: RunId) -> Result<BudgetView, StoreError> {
        super::lock(&self.state).view(run_id)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use daromadar_types::ProviderId;

    use super::*;
    use crate::contract::block_on;

    fn run(n: u128) -> RunId {
        RunId::from_uuid(uuid::Uuid::from_u128(n))
    }

    fn aux_req(n: u128, run_id: RunId, tokens: u64, hard_limit: u64) -> ReserveRequest {
        ReserveRequest {
            reservation_id: ReservationId::from_uuid(uuid::Uuid::from_u128(1_000 + n)),
            run_id,
            turn_id: None,
            attempt: None,
            aux_key: AuxKey::compact(1),
            provider: ProviderId::claude(),
            tokens,
            hard_limit,
            now_ms: 0,
        }
    }

    #[test]
    fn real_threads_reserve_exactly_k() {
        let store = Arc::new(MemBudgetStore::new());
        store.register_run(run(1));
        let threads: Vec<_> = (0..16)
            .map(|n| {
                let store = store.clone();
                std::thread::spawn(move || {
                    block_on(store.try_reserve(aux_req(n, run(1), 100, 500)))
                        .unwrap()
                        .is_reserved()
                })
            })
            .collect();
        let won = threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(|r| *r)
            .count();
        assert_eq!(won, 5);
        assert_eq!(
            block_on(store.view(run(1))).unwrap().tokens_reserved_open,
            500
        );
    }

    #[test]
    fn count_turn_and_register_run() {
        let store = MemBudgetStore::new();
        store.register_run(run(1));
        assert_eq!(store.count_turn(run(1)).unwrap().turn_count, 1);
        assert_eq!(store.count_turn(run(1)).unwrap().turn_count, 2);
        store.register_run(run(1));
        assert_eq!(
            block_on(store.view(run(1))).unwrap().turn_count,
            2,
            "registering again keeps the counters"
        );
        assert_eq!(
            store.count_turn(run(2)),
            Err(StoreError::NotFound { entity: "run" })
        );
        let mut state = MemBudgetState::new();
        state.register_run(run(3));
        state.try_reserve(&aux_req(1, run(3), 10, 100)).unwrap();
        assert_eq!(state.facts().len(), 1);
        assert_eq!(state.drain_facts().len(), 1);
        assert!(state.facts().is_empty());
    }
}
