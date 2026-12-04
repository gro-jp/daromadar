//! `assert_budget_store_contract!` cases (spec 07 Tests B4 to B6 and B7's store half,
//! `soft_threshold_breaker_open_once`, §12.3, §15).

use std::sync::Arc;

use daromadar_types::usage::UsageSource;
use daromadar_types::{ActorId, ProviderId, ReservationId, RunId, TurnId};
use futures::future::join_all;

use super::{BudgetContractEnv, CONTRACT_START_MS, Must, since};
use crate::budget::{
    AuxKey, BudgetConfig, BudgetStore, BudgetView, ChargedUsage, OrphanScope, ReservationState,
    ReserveOutcome, ReserveRequest, ToolOutcomeClass,
};
use crate::error::StoreError;
use crate::facts::PolicyAuditFact;
use crate::vocab::BudgetKind;

const NOW: i64 = CONTRACT_START_MS + 60_000;
/// `max_run_tokens` of [`cfg`], also the `hard_limit` of every reservation.
const HARD: u64 = 1_000;

/// Small limits so the cases cross them quickly: hard 1,000, soft 600 and 800, breaker 3, two unknown
/// turns, cache cap 500.
fn cfg() -> BudgetConfig {
    BudgetConfig {
        max_run_tokens: HARD,
        soft_run_tokens: vec![600, 800],
        reserve_tokens_per_turn: 100,
        max_turns_per_run: 30,
        max_consecutive_tool_errors: 3,
        max_cache_read_input_tokens_per_turn: 500,
        max_unknown_usage_turns: 2,
    }
}

/// A cfg without soft thresholds, for cases about the other limits.
fn cfg_no_soft() -> BudgetConfig {
    BudgetConfig {
        soft_run_tokens: vec![],
        ..cfg()
    }
}

fn usage(charged: u64, source: UsageSource) -> ChargedUsage {
    ChargedUsage {
        charged_tokens: charged,
        cache_read_input_tokens: None,
        source,
    }
}

fn aux(n: u32) -> AuxKey {
    AuxKey::compact(n).must("aux key")
}

struct Bx<'a> {
    env: &'a dyn BudgetContractEnv,
    store: Arc<dyn BudgetStore>,
}

impl<'a> Bx<'a> {
    fn new(env: &'a dyn BudgetContractEnv) -> Bx<'a> {
        Bx {
            env,
            store: env.store(),
        }
    }

    fn rid(&self) -> ReservationId {
        ReservationId::from_uuid(self.env.new_id())
    }

    fn turn_req(&self, run: RunId, turn: TurnId, attempt: u32, tokens: u64) -> ReserveRequest {
        ReserveRequest {
            reservation_id: self.rid(),
            run_id: run,
            turn_id: Some(turn),
            attempt: Some(attempt),
            aux_key: None,
            provider: ProviderId::claude(),
            tokens,
            hard_limit: HARD,
            now_ms: NOW,
        }
    }

    fn aux_req(&self, run: RunId, key: AuxKey, tokens: u64) -> ReserveRequest {
        ReserveRequest {
            reservation_id: self.rid(),
            run_id: run,
            turn_id: None,
            attempt: None,
            aux_key: Some(key),
            provider: ProviderId::claude(),
            tokens,
            hard_limit: HARD,
            now_ms: NOW,
        }
    }

    /// Reserves `r` and asserts it was `Reserved`; returns its id.
    async fn reserve(&self, r: ReserveRequest) -> ReservationId {
        let id = r.reservation_id;
        let out = self.store.try_reserve(r).await.must("try_reserve");
        assert!(out.is_reserved(), "reserved: {out:?}");
        id
    }

    /// An auxiliary reservation of `tokens`, reconciled at once with `charged` of `source`.
    async fn charge(
        &self,
        run: RunId,
        n: u32,
        charged: u64,
        source: UsageSource,
        cfg: &BudgetConfig,
    ) {
        let id = self.reserve(self.aux_req(run, aux(n), 1)).await;
        self.store
            .reconcile(id, usage(charged, source), cfg, NOW)
            .await
            .must("reconcile");
    }

    async fn view(&self, run: RunId) -> BudgetView {
        self.store.view(run).await.must("view")
    }

    async fn facts(&self) -> Vec<PolicyAuditFact> {
        self.env.facts().await
    }
}

fn breaker(run: RunId, kind: BudgetKind, observed: u64, limit: u64) -> PolicyAuditFact {
    PolicyAuditFact::BreakerOpen {
        run_id: run,
        kind,
        observed,
        limit,
    }
}

fn breakers(facts: &[PolicyAuditFact]) -> Vec<PolicyAuditFact> {
    facts
        .iter()
        .filter(|f| matches!(f, PolicyAuditFact::BreakerOpen { .. }))
        .cloned()
        .collect()
}

/// Spec 07 §12.3, §15: a turn reservation counts as open and records one `BudgetReserved` with its turn.
pub async fn reserve_records_fact_and_counts_open(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let run = env.run().await;
    let turn = env.attempt(run, 1).await;
    let req = b.turn_req(run, turn, 1, 300);
    let id = req.reservation_id;
    let out = b.store.try_reserve(req).await.must("try_reserve");
    let expected_view = BudgetView {
        tokens_reserved_open: 300,
        ..BudgetView::default()
    };
    assert_eq!(
        out,
        ReserveOutcome::Reserved {
            view: expected_view
        }
    );
    assert_eq!(b.view(run).await, expected_view);
    assert_eq!(
        b.facts().await,
        vec![PolicyAuditFact::BudgetReserved {
            reservation_id: id,
            run_id: run,
            turn_id: Some(turn),
            attempt: Some(1),
            aux_key: None,
            provider: ProviderId::claude(),
            tokens: 300,
        }]
    );
}

/// Spec 07 §12.3: `used + open + tokens <= hard_limit` reserves (the boundary included); one more token is
/// `Rejected`, writes nothing and records nothing. An auxiliary reservation counts against the run and its
/// fact carries `aux_key` and no turn fields (B5).
pub async fn reserve_boundary_rejected_and_aux_fact(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let run = env.run().await;
    let first = b.aux_req(run, aux(1), 600);
    let first_id = first.reservation_id;
    b.reserve(first).await;
    b.reserve(b.aux_req(run, aux(1), 400)).await;
    let out = b
        .store
        .try_reserve(b.aux_req(run, aux(2), 1))
        .await
        .must("over");
    assert_eq!(
        out,
        ReserveOutcome::Rejected {
            view: BudgetView {
                tokens_reserved_open: HARD,
                ..BudgetView::default()
            }
        }
    );
    let facts = b.facts().await;
    assert_eq!(facts.len(), 2, "rejected records nothing");
    assert_eq!(
        facts[0],
        PolicyAuditFact::BudgetReserved {
            reservation_id: first_id,
            run_id: run,
            turn_id: None,
            attempt: None,
            aux_key: Some(aux(1)),
            provider: ProviderId::claude(),
            tokens: 600,
        }
    );
}

/// Spec 07 §12.3: `try_reserve` is idempotent on `reservation_id`; the same id reused for another run is
/// refused and reserves nothing.
pub async fn reserve_idempotent_on_id(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let run = env.run().await;
    let turn = env.attempt(run, 1).await;
    let req = b.turn_req(run, turn, 1, 300);
    b.reserve(req.clone()).await;
    b.reserve(req.clone()).await;
    assert_eq!(b.view(run).await.tokens_reserved_open, 300);
    assert_eq!(b.facts().await.len(), 1, "a repeat records nothing");
    let other_run = env.run().await;
    let other_turn = env.attempt(other_run, 1).await;
    let reused = ReserveRequest {
        run_id: other_run,
        turn_id: Some(other_turn),
        ..req
    };
    let r = b.store.try_reserve(reused).await;
    assert!(
        matches!(r, Err(StoreError::Backend { .. })),
        "the id reused for another run: {r:?}"
    );
    assert_eq!(b.view(other_run).await, BudgetView::default());
    assert_eq!(b.facts().await.len(), 1);
}

/// Spec 07 B5: 32 concurrent `try_reserve` calls where exactly 5 fit → exactly 5 succeed and exactly 5
/// `BudgetReserved` facts name them.
pub async fn concurrent_reserves_exactly_k_fit(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let run = env.run().await;
    let reqs: Vec<ReserveRequest> = (1..=32).map(|n| b.aux_req(run, aux(n), 200)).collect();
    let outs = join_all(reqs.iter().map(|r| b.store.try_reserve(r.clone()))).await;
    let mut won: Vec<ReservationId> = Vec::new();
    for (r, out) in reqs.iter().zip(outs) {
        if out.must("try_reserve").is_reserved() {
            won.push(r.reservation_id);
        }
    }
    assert_eq!(won.len(), 5);
    assert_eq!(b.view(run).await.tokens_reserved_open, HARD);
    let mut recorded: Vec<ReservationId> = b
        .facts()
        .await
        .iter()
        .filter_map(|f| match f {
            PolicyAuditFact::BudgetReserved { reservation_id, .. } => Some(*reservation_id),
            _ => None,
        })
        .collect();
    recorded.sort();
    won.sort();
    assert_eq!(recorded, won);
}

/// Spec 13 `budget_one_per_attempt`: a second reservation for the same attempt is refused.
pub async fn one_reservation_per_attempt(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let run = env.run().await;
    let turn = env.attempt(run, 1).await;
    b.reserve(b.turn_req(run, turn, 1, 300)).await;
    let r = b.store.try_reserve(b.turn_req(run, turn, 1, 100)).await;
    assert!(matches!(r, Err(StoreError::Backend { .. })), "{r:?}");
    assert_eq!(b.view(run).await.tokens_reserved_open, 300);
    assert_eq!(b.facts().await.len(), 1);
}

/// Spec 07 §12.3: `attempt` is set iff `turn_id` is, and `aux_key` iff it is not.
pub async fn reserve_shape_mismatch_rejected(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let run = env.run().await;
    let turn = env.attempt(run, 1).await;
    let mut no_attempt = b.turn_req(run, turn, 1, 10);
    no_attempt.attempt = None;
    let mut neither = b.aux_req(run, aux(1), 10);
    neither.aux_key = None;
    let mut both = b.turn_req(run, turn, 1, 10);
    both.aux_key = Some(aux(1));
    for r in [no_attempt, neither, both] {
        let out = b.store.try_reserve(r).await;
        assert!(matches!(out, Err(StoreError::Backend { .. })), "{out:?}");
    }
    assert_eq!(b.view(run).await, BudgetView::default());
    assert!(b.facts().await.is_empty());
}

/// Spec 07 §12.3, §15: reconcile charges the usage, closes the reservation, records one
/// `BudgetReconciled`, and is a no-op when repeated.
pub async fn reconcile_charges_and_is_idempotent(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let run = env.run().await;
    let turn = env.attempt(run, 1).await;
    let id = b.reserve(b.turn_req(run, turn, 1, 300)).await;
    let before = b.facts().await.len();
    let u = ChargedUsage {
        charged_tokens: 250,
        cache_read_input_tokens: Some(10),
        source: UsageSource::Reported,
    };
    let out = b
        .store
        .reconcile(id, u, &cfg(), NOW)
        .await
        .must("reconcile");
    let view = BudgetView {
        tokens_used: 250,
        ..BudgetView::default()
    };
    assert_eq!(out.view, view);
    assert_eq!(
        (out.soft_crossed, out.hard_reached, out.cached_cap_exceeded),
        (None, false, false)
    );
    assert_eq!(
        since(b.facts().await, before),
        vec![PolicyAuditFact::BudgetReconciled {
            reservation_id: id,
            run_id: run,
            state: ReservationState::Reconciled,
            charged_tokens: 250,
            cache_read_input_tokens: Some(10),
            usage_source: UsageSource::Reported,
            soft_crossed: None,
            hard_reached: false,
        }]
    );
    let after = b.facts().await.len();
    let again = b
        .store
        .reconcile(id, usage(999, UsageSource::Reported), &cfg(), NOW)
        .await
        .must("repeat");
    assert_eq!(again.view, view, "a repeat charges nothing");
    assert_eq!(b.facts().await.len(), after, "a repeat records nothing");
}

/// Spec 07 §12.3: release closes the reservation with charge 0 and `usage_source = unavailable`.
pub async fn release_closes_without_charge(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let run = env.run().await;
    let id = b.reserve(b.aux_req(run, aux(1), 300)).await;
    let before = b.facts().await.len();
    b.store.release(id, NOW).await.must("release");
    assert_eq!(b.view(run).await, BudgetView::default());
    assert_eq!(
        since(b.facts().await, before),
        vec![PolicyAuditFact::BudgetReconciled {
            reservation_id: id,
            run_id: run,
            state: ReservationState::Released,
            charged_tokens: 0,
            cache_read_input_tokens: None,
            usage_source: UsageSource::Unavailable,
            soft_crossed: None,
            hard_reached: false,
        }]
    );
}

/// Spec 07 §12.3, §15 (the `budget.reconciled` row): a release charges nothing and moves no counter, so
/// its fact has no `soft_crossed` and `hard_reached = false`, even on a run already past its hard limit
/// and every soft threshold; the run's counters stay as they were.
pub async fn release_past_hard_limit_records_no_threshold(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let c = cfg(); // soft [600, 800], hard 1,000
    let run = env.run().await;
    b.charge(run, 1, 1_200, UsageSource::Reported, &c).await;
    let past = b.view(run).await;
    assert_eq!(past.tokens_used, 1_200, "past the hard limit");
    let turn = env.attempt(run, 1).await;
    let id = b
        .reserve(ReserveRequest {
            hard_limit: u64::MAX,
            ..b.turn_req(run, turn, 1, 100)
        })
        .await;
    let before = b.facts().await.len();
    b.store.release(id, NOW).await.must("release");
    assert_eq!(b.view(run).await, past, "a release moves no counter");
    assert_eq!(
        since(b.facts().await, before),
        vec![PolicyAuditFact::BudgetReconciled {
            reservation_id: id,
            run_id: run,
            state: ReservationState::Released,
            charged_tokens: 0,
            cache_read_input_tokens: None,
            usage_source: UsageSource::Unavailable,
            soft_crossed: None,
            hard_reached: false,
        }]
    );
}

/// Spec 07 §12.3 state table, B5: a reservation in `reconciled`, `released` or `charged_unknown` ignores
/// every later reconcile, release and orphan settlement: no counter changes, nothing recorded.
pub async fn terminal_reservations_ignore_later_events(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let c = cfg_no_soft();
    let run = env.run().await;
    let t1 = env.attempt(run, 1).await;
    let reconciled = b.reserve(b.turn_req(run, t1, 1, 100)).await;
    b.store
        .reconcile(reconciled, usage(50, UsageSource::Reported), &c, NOW)
        .await
        .must("reconcile");
    let released = b.reserve(b.aux_req(run, aux(1), 100)).await;
    b.store.release(released, NOW).await.must("release");
    let t2 = env.attempt(run, 2).await;
    let unknown = b.reserve(b.turn_req(run, t2, 2, 100)).await;
    b.store
        .settle_orphans(OrphanScope::Attempt { turn_id: t2 }, &c, NOW)
        .await
        .must("settle");
    let view = b.view(run).await;
    assert_eq!(view.tokens_used, 150);
    assert_eq!(view.tokens_reserved_open, 0);
    let before = b.facts().await.len();
    for id in [reconciled, released, unknown] {
        b.store
            .reconcile(id, usage(77, UsageSource::Reported), &c, NOW)
            .await
            .must("reconcile again");
        b.store.release(id, NOW).await.must("release again");
    }
    for turn_id in [t1, t2] {
        let views = b
            .store
            .settle_orphans(OrphanScope::Attempt { turn_id }, &c, NOW)
            .await
            .must("settle again");
        assert!(views.is_empty());
    }
    assert_eq!(b.view(run).await, view);
    assert_eq!(b.facts().await.len(), before);
}

/// Spec 07 §12.4, B4: an unknown usage increments `consecutive_unknown_usage`, a known one resets it;
/// `BreakerOpen{unknown_usage}` is recorded once each time the counter first meets its limit.
pub async fn unknown_usage_counter_and_breaker(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let c = cfg_no_soft();
    let run = env.run().await;
    b.charge(run, 1, 10, UsageSource::Unavailable, &c).await;
    assert_eq!(b.view(run).await.consecutive_unknown_usage, 1);
    b.charge(run, 2, 10, UsageSource::Derived, &c).await;
    assert_eq!(b.view(run).await.consecutive_unknown_usage, 0);
    b.charge(run, 3, 10, UsageSource::Unavailable, &c).await;
    b.charge(run, 4, 10, UsageSource::Unavailable, &c).await;
    b.charge(run, 5, 10, UsageSource::Unavailable, &c).await;
    assert_eq!(b.view(run).await.consecutive_unknown_usage, 3);
    assert_eq!(
        breakers(&b.facts().await),
        vec![breaker(run, BudgetKind::UnknownUsage, 2, 2)],
        "once on reaching the limit"
    );
    b.charge(run, 6, 10, UsageSource::Reported, &c).await;
    b.charge(run, 7, 10, UsageSource::Unavailable, &c).await;
    b.charge(run, 8, 10, UsageSource::Unavailable, &c).await;
    assert_eq!(breakers(&b.facts().await).len(), 2, "again after a reset");
}

/// Spec 07 §12.2, B5: `hard_reached` and `BreakerOpen{run_tokens, limit: max_run_tokens}` once, when
/// `tokens_used` first meets the hard limit (reported usage above the reservation is charged in full).
pub async fn hard_limit_breaker_open_once(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let c = cfg_no_soft();
    let run = env.run().await;
    b.charge(run, 1, 900, UsageSource::Reported, &c).await;
    let id = b.reserve(b.aux_req(run, aux(2), 100)).await;
    let out = b
        .store
        .reconcile(id, usage(200, UsageSource::Reported), &c, NOW)
        .await
        .must("over");
    assert!(out.hard_reached);
    assert_eq!(out.view.tokens_used, 1_100);
    let id = b
        .reserve(ReserveRequest {
            hard_limit: u64::MAX,
            ..b.aux_req(run, aux(3), 1)
        })
        .await;
    let out = b
        .store
        .reconcile(id, usage(1, UsageSource::Reported), &c, NOW)
        .await
        .must("after");
    assert!(out.hard_reached);
    assert_eq!(
        breakers(&b.facts().await),
        vec![breaker(run, BudgetKind::RunTokens, 1_100, HARD)]
    );
    let reconciled: Vec<bool> = b
        .facts()
        .await
        .iter()
        .filter_map(|f| match f {
            PolicyAuditFact::BudgetReconciled { hard_reached, .. } => Some(*hard_reached),
            _ => None,
        })
        .collect();
    assert_eq!(reconciled, vec![false, true, true]);
}

/// Spec 07 §12.2 and Tests (`soft_threshold_acts_as_hard_until_m4_policy`'s store half, RESOLUTIONS R36):
/// the `reconcile` that first makes `tokens_used ≥ t` for the lowest soft threshold `t` records
/// `budget.breaker_open {kind: run_tokens, observed: tokens_used, limit: t}` once; the same through
/// `settle_orphans` (a `charged_unknown` reservation); a reconcile that jumps past two thresholds records
/// one event with the lower one; later reconciles, a higher threshold and idempotent repeats record none.
pub async fn soft_threshold_breaker_open_once(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let c = cfg(); // soft [600, 800], hard 1,000
    // Through reconcile, step by step.
    let run_a = env.run().await;
    b.charge(run_a, 1, 599, UsageSource::Reported, &c).await;
    assert!(breakers(&b.facts().await).is_empty(), "599 < 600");
    let id = b.reserve(b.aux_req(run_a, aux(2), 1)).await;
    let out = b
        .store
        .reconcile(id, usage(1, UsageSource::Reported), &c, NOW)
        .await
        .must("meet 600");
    assert_eq!(out.soft_crossed, Some(600));
    assert!(!out.hard_reached);
    assert_eq!(
        breakers(&b.facts().await),
        vec![breaker(run_a, BudgetKind::RunTokens, 600, 600)]
    );
    let n = b.facts().await.len();
    b.store
        .reconcile(id, usage(1, UsageSource::Reported), &c, NOW)
        .await
        .must("repeat");
    assert_eq!(
        b.facts().await.len(),
        n,
        "an idempotent repeat records none"
    );
    b.charge(run_a, 3, 250, UsageSource::Reported, &c).await; // 850: the higher threshold 800
    b.charge(run_a, 4, 50, UsageSource::Reported, &c).await;
    let a_breakers: Vec<PolicyAuditFact> = breakers(&b.facts().await);
    assert_eq!(
        a_breakers,
        vec![breaker(run_a, BudgetKind::RunTokens, 600, 600)],
        "once per run"
    );

    // Through settle_orphans: a charged_unknown reservation meets the threshold.
    let run_b = env.run().await;
    b.reserve(b.aux_req(run_b, aux(1), 650)).await;
    let before = b.facts().await.len();
    let views = b
        .store
        .settle_orphans(
            OrphanScope::Aux {
                run_id: run_b,
                aux_key: aux(1),
                live: vec![],
            },
            &c,
            NOW,
        )
        .await
        .must("settle");
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].tokens_used, 650);
    assert_eq!(
        breakers(&since(b.facts().await, before)),
        vec![breaker(run_b, BudgetKind::RunTokens, 650, 600)]
    );

    // One reconcile past both thresholds: one event, with the lower threshold.
    let run_c = env.run().await;
    let before = b.facts().await.len();
    b.charge(run_c, 1, 900, UsageSource::Reported, &c).await;
    assert_eq!(
        breakers(&since(b.facts().await, before)),
        vec![breaker(run_c, BudgetKind::RunTokens, 900, 600)]
    );
}

/// Spec 07 §12.5, B7's store half: `cached_cap_exceeded` above `max_cache_read_input_tokens_per_turn`.
pub async fn cached_cap_exceeded_flag(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let c = cfg_no_soft();
    let run = env.run().await;
    for (n, cache, expected) in [
        (1, Some(501), true),
        (2, Some(500), false),
        (3, None, false),
    ] {
        let id = b.reserve(b.aux_req(run, aux(n), 1)).await;
        let u = ChargedUsage {
            charged_tokens: 1,
            cache_read_input_tokens: cache,
            source: UsageSource::Reported,
        };
        let out = b.store.reconcile(id, u, &c, NOW).await.must("reconcile");
        assert_eq!(out.cached_cap_exceeded, expected, "{cache:?}");
    }
}

/// Spec 07 B4, B5: `settle_orphans(Attempt)` charges only that attempt's open reservation (charged =
/// reserved, `usage_source = unavailable`), increments the unknown counter once, leaves another open
/// reservation of the run alone (whose later reconcile records its reported usage), and is idempotent;
/// the next attempt of the turn reserves anew (fresh id and turn attempt), counted as open.
pub async fn settle_orphans_attempt_scope(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let c = cfg_no_soft();
    let run = env.run().await;
    let turn = env.attempt(run, 1).await;
    let crashed = b.reserve(b.turn_req(run, turn, 1, 300)).await;
    let compaction = b.reserve(b.aux_req(run, aux(2), 200)).await;
    let before = b.facts().await.len();
    let views = b
        .store
        .settle_orphans(OrphanScope::Attempt { turn_id: turn }, &c, NOW)
        .await
        .must("settle");
    let expected = BudgetView {
        tokens_used: 300,
        tokens_reserved_open: 200,
        consecutive_unknown_usage: 1,
        ..BudgetView::default()
    };
    assert_eq!(views, vec![expected]);
    assert_eq!(
        since(b.facts().await, before),
        vec![PolicyAuditFact::BudgetReconciled {
            reservation_id: crashed,
            run_id: run,
            state: ReservationState::ChargedUnknown,
            charged_tokens: 300,
            cache_read_input_tokens: None,
            usage_source: UsageSource::Unavailable,
            soft_crossed: None,
            hard_reached: false,
        }]
    );
    let n = b.facts().await.len();
    assert!(
        b.store
            .settle_orphans(OrphanScope::Attempt { turn_id: turn }, &c, NOW)
            .await
            .must("again")
            .is_empty()
    );
    assert_eq!(b.facts().await.len(), n);
    let retry_turn = env.attempt(run, 2).await;
    let retry_req = b.turn_req(run, retry_turn, 2, 250);
    let retry = retry_req.reservation_id;
    let reserved = b.store.try_reserve(retry_req).await.must("retry");
    assert_eq!(
        reserved,
        ReserveOutcome::Reserved {
            view: BudgetView {
                tokens_used: 300,
                tokens_reserved_open: 450,
                consecutive_unknown_usage: 1,
                ..BudgetView::default()
            }
        }
    );
    assert_eq!(
        since(b.facts().await, n),
        vec![PolicyAuditFact::BudgetReserved {
            reservation_id: retry,
            run_id: run,
            turn_id: Some(retry_turn),
            attempt: Some(2),
            aux_key: None,
            provider: ProviderId::claude(),
            tokens: 250,
        }]
    );
    let out = b
        .store
        .reconcile(compaction, usage(150, UsageSource::Reported), &c, NOW)
        .await
        .must("reconcile");
    assert_eq!(out.view.tokens_used, 450);
    assert_eq!(out.view.tokens_reserved_open, 250);
    assert_eq!(out.view.consecutive_unknown_usage, 0);
}

/// Spec 07 B5: `settle_orphans(Aux)` skips the ids in `live` and other keys, and is idempotent.
pub async fn settle_orphans_aux_skips_live(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let c = cfg_no_soft();
    let run = env.run().await;
    let stale = b.reserve(b.aux_req(run, aux(1), 100)).await;
    let live = b.reserve(b.aux_req(run, aux(1), 200)).await;
    b.reserve(b.aux_req(run, aux(2), 300)).await;
    let scope = OrphanScope::Aux {
        run_id: run,
        aux_key: aux(1),
        live: vec![live],
    };
    let before = b.facts().await.len();
    let views = b
        .store
        .settle_orphans(scope.clone(), &c, NOW)
        .await
        .must("settle");
    assert_eq!(views.len(), 1);
    assert_eq!(
        (views[0].tokens_used, views[0].tokens_reserved_open),
        (100, 500)
    );
    let settled: Vec<ReservationId> = since(b.facts().await, before)
        .iter()
        .filter_map(|f| match f {
            PolicyAuditFact::BudgetReconciled { reservation_id, .. } => Some(*reservation_id),
            _ => None,
        })
        .collect();
    assert_eq!(settled, vec![stale]);
    let n = b.facts().await.len();
    assert!(
        b.store
            .settle_orphans(scope, &c, NOW)
            .await
            .must("again")
            .is_empty()
    );
    assert_eq!(b.facts().await.len(), n);
}

/// Spec 07 B4: after a simulated crash during compaction, `settle_orphans(AllOpen)` charges every open
/// reservation of every run, increments each run's unknown counter once, leaves
/// `tokens_reserved_open = 0`, and a reservation of exactly `hard_limit − used` then succeeds.
pub async fn settle_orphans_all_open_after_crash(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let c = cfg_no_soft();
    let run_a = env.run().await;
    let run_b = env.run().await;
    let turn = env.attempt(run_a, 1).await;
    b.reserve(b.turn_req(run_a, turn, 1, 300)).await;
    b.reserve(b.aux_req(run_a, aux(2), 200)).await;
    b.reserve(b.aux_req(run_b, aux(1), 100)).await;
    let before = b.facts().await.len();
    let views = b
        .store
        .settle_orphans(OrphanScope::AllOpen, &c, NOW)
        .await
        .must("settle");
    let mut expected = [
        (
            run_a,
            BudgetView {
                tokens_used: 500,
                consecutive_unknown_usage: 1,
                ..BudgetView::default()
            },
        ),
        (
            run_b,
            BudgetView {
                tokens_used: 100,
                consecutive_unknown_usage: 1,
                ..BudgetView::default()
            },
        ),
    ];
    expected.sort_by_key(|(run, _)| *run);
    assert_eq!(
        views,
        expected.iter().map(|(_, v)| *v).collect::<Vec<_>>(),
        "run id order"
    );
    let settled = since(b.facts().await, before)
        .iter()
        .filter(|f| {
            matches!(
                f,
                PolicyAuditFact::BudgetReconciled {
                    state: ReservationState::ChargedUnknown,
                    ..
                }
            )
        })
        .count();
    assert_eq!(settled, 3);
    let n = b.facts().await.len();
    assert!(
        b.store
            .settle_orphans(OrphanScope::AllOpen, &c, NOW)
            .await
            .must("again")
            .is_empty()
    );
    assert_eq!(b.facts().await.len(), n, "a second sweep settles nothing");
    let rest = b
        .store
        .try_reserve(b.aux_req(run_a, aux(3), HARD - 500))
        .await
        .must("rest");
    assert!(rest.is_reserved(), "exactly hard_limit - used fits");
}

/// Spec 07 §12.6, B6: Success resets the breaker counter, ToolError and PolicyDenied increment it,
/// OwnerDenied and Pending leave it unchanged.
pub async fn record_tool_outcome_classes(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let c = BudgetConfig {
        max_consecutive_tool_errors: 10,
        ..cfg()
    };
    let run = env.run().await;
    let mut expected = 0;
    for (o, after) in [
        (ToolOutcomeClass::ToolError, 1),
        (ToolOutcomeClass::PolicyDenied, 2),
        (ToolOutcomeClass::OwnerDenied, 2),
        (ToolOutcomeClass::Pending, 2),
        (ToolOutcomeClass::ToolError, 3),
        (ToolOutcomeClass::Success, 0),
    ] {
        let view = b.store.record_tool_outcome(run, o, &c).await.must("record");
        expected = after;
        assert_eq!(view.consecutive_tool_errors, expected, "{o}");
    }
    assert_eq!(b.view(run).await.consecutive_tool_errors, expected);
    assert!(b.facts().await.is_empty());
}

/// Spec 07 §12.6, B6: `BreakerOpen{consecutive_tool_errors}` once on reaching the limit, not on later
/// increments; `reset_error_breaker` records `BreakerReset` and the breaker can open again.
pub async fn error_breaker_opens_once_and_resets(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let c = cfg();
    let run = env.run().await;
    let owner = ActorId::from_uuid(env.new_id());
    for _ in 0..4 {
        b.store
            .record_tool_outcome(run, ToolOutcomeClass::ToolError, &c)
            .await
            .must("error");
    }
    assert_eq!(b.view(run).await.consecutive_tool_errors, 4);
    assert_eq!(
        b.facts().await,
        vec![breaker(run, BudgetKind::ConsecutiveToolErrors, 3, 3)]
    );
    b.store.reset_error_breaker(run, owner).await.must("reset");
    assert_eq!(b.view(run).await.consecutive_tool_errors, 0);
    assert_eq!(
        b.facts().await.last(),
        Some(&PolicyAuditFact::BreakerReset {
            run_id: run,
            kind: BudgetKind::ConsecutiveToolErrors
        })
    );
    for _ in 0..3 {
        b.store
            .record_tool_outcome(run, ToolOutcomeClass::PolicyDenied, &c)
            .await
            .must("denied");
    }
    assert_eq!(
        breakers(&b.facts().await).len(),
        2,
        "opens again after a reset"
    );
}

/// `BudgetStore::view` of a fresh run is all zeros; an unknown run or reservation is `NotFound`.
pub async fn view_and_unknown_ids(env: &dyn BudgetContractEnv) {
    let b = Bx::new(env);
    let c = cfg();
    let run = env.run().await;
    assert_eq!(b.view(run).await, BudgetView::default());
    let ghost = RunId::from_uuid(env.new_id());
    let not_found = |r: Result<(), StoreError>| matches!(r, Err(StoreError::NotFound { .. }));
    assert!(not_found(b.store.view(ghost).await.map(|_| ())), "view");
    assert!(
        not_found(
            b.store
                .try_reserve(b.aux_req(ghost, aux(1), 1))
                .await
                .map(|_| ())
        ),
        "try_reserve"
    );
    assert!(not_found(
        b.store
            .record_tool_outcome(ghost, ToolOutcomeClass::Success, &c)
            .await
            .map(|_| ())
    ));
    assert!(not_found(
        b.store
            .reset_error_breaker(ghost, ActorId::from_uuid(env.new_id()))
            .await
    ));
    let missing = b.rid();
    assert!(not_found(
        b.store
            .reconcile(missing, usage(1, UsageSource::Reported), &c, NOW)
            .await
            .map(|_| ())
    ));
    assert!(not_found(b.store.release(missing, NOW).await));
    assert!(b.facts().await.is_empty());
}

/// Generates one `#[test]` per budget case inside a module `budget_store_contract`.
#[doc(hidden)]
#[macro_export]
macro_rules! __budget_store_contract_cases {
    ($make_env:expr, $runner:path; $($case:ident),+ $(,)?) => {
        #[allow(unused_imports)]
        mod budget_store_contract {
            use super::*;
            $(
                #[test]
                fn $case() {
                    $crate::contract::run_budget_case($runner, $make_env, |env| {
                        ::std::boxed::Box::pin($crate::contract::cases::$case(env))
                    });
                }
            )+
        }
    };
}

/// Generates spec 07's budget store contract (Tests B4 to B6, B7's store half and
/// `soft_threshold_breaker_open_once`) as one `#[test]` per case, in a module `budget_store_contract`.
/// Arguments as [`assert_grant_store_contract!`](crate::assert_grant_store_contract), with an
/// `Option<E: BudgetContractEnv>`.
#[macro_export]
macro_rules! assert_budget_store_contract {
    ($make_env:expr) => {
        $crate::assert_budget_store_contract!($make_env, runner = $crate::contract::default_runner);
    };
    ($make_env:expr, runner = $runner:path) => {
        $crate::__budget_store_contract_cases!($make_env, $runner;
            reserve_records_fact_and_counts_open,
            reserve_boundary_rejected_and_aux_fact,
            reserve_idempotent_on_id,
            concurrent_reserves_exactly_k_fit,
            one_reservation_per_attempt,
            reserve_shape_mismatch_rejected,
            reconcile_charges_and_is_idempotent,
            release_closes_without_charge,
            release_past_hard_limit_records_no_threshold,
            terminal_reservations_ignore_later_events,
            unknown_usage_counter_and_breaker,
            hard_limit_breaker_open_once,
            soft_threshold_breaker_open_once,
            cached_cap_exceeded_flag,
            settle_orphans_attempt_scope,
            settle_orphans_aux_skips_live,
            settle_orphans_all_open_after_crash,
            record_tool_outcome_classes,
            error_breaker_opens_once_and_resets,
            view_and_unknown_ids,
        );
    };
}
