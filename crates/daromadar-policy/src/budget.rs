//! Budgets: `[budgets]` config, the budget view, reservations and the `BudgetStore` trait (spec 07 §12.1
//! to §12.4).
//!
//! Each state change of a store records its spec 08 audit fact in the same transaction (spec 07 §15):
//! a reservation inserted → `BudgetReserved`; a reservation leaving `open` → one `BudgetReconciled`; a
//! counter first meeting its hard limit → `BreakerOpen`; `reset_error_breaker` → `BreakerReset`.
//! `Rejected` reservations and idempotent repeats record nothing.

use daromadar_types::usage::UsageSource;
use daromadar_types::{ActorId, ApprovalId, MessageId, ProviderId, ReservationId, RunId, TurnId};
use serde::{Deserialize, Serialize};

use crate::error::StoreError;
use crate::vocab::{BudgetKind, DenyReason, Obligation};

/// `policy.toml [budgets]` (spec 07 §12.1). Unknown keys are a load error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BudgetConfig {
    /// Hard: charged tokens per run. Default 500,000.
    pub max_run_tokens: u64,
    /// Soft: ascending thresholds, each below `max_run_tokens`. Default `[200_000]`. Until `m4-policy`
    /// each one acts as a hard limit (spec 07 §12.2).
    pub soft_run_tokens: Vec<u64>,
    /// Reservation floor per turn. Default 32,000.
    pub reserve_tokens_per_turn: u64,
    /// Hard: turns per run. Default 30.
    pub max_turns_per_run: u32,
    /// Hard: the consecutive-error breaker (spec 07 §12.6). Default 3.
    pub max_consecutive_tool_errors: u32,
    /// Per-turn cache-read signal (spec 07 §12.5). Default 180,000.
    pub max_cache_read_input_tokens_per_turn: u64,
    /// Hard: consecutive turns without usage (spec 07 §12.4). Default 2.
    pub max_unknown_usage_turns: u32,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        BudgetConfig {
            max_run_tokens: 500_000,
            soft_run_tokens: vec![200_000],
            reserve_tokens_per_turn: 32_000,
            max_turns_per_run: 30,
            max_consecutive_tool_errors: 3,
            max_cache_read_input_tokens_per_turn: 180_000,
            max_unknown_usage_turns: 2,
        }
    }
}

impl BudgetConfig {
    /// Highest soft threshold `t` with `tokens_used + tokens_reserved_open >= t` (spec 07 §12.2).
    pub fn soft_crossed(&self, v: &BudgetView) -> Option<u64> {
        let level = v.tokens_used.saturating_add(v.tokens_reserved_open);
        self.soft_run_tokens
            .iter()
            .copied()
            .filter(|t| level >= *t)
            .max()
    }

    /// The rules of spec 07 §12.1 and §8.3 (`PolicyLoadError::Budgets`): the four hard limits are not zero,
    /// and `soft_run_tokens` is strictly ascending with every threshold above zero and below
    /// `max_run_tokens`. The stores rely on a validated config (a zero limit would never be "first met").
    ///
    /// # Errors
    ///
    /// A message naming the broken rule (key names only, no values).
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.max_run_tokens == 0
            || self.max_turns_per_run == 0
            || self.max_consecutive_tool_errors == 0
            || self.max_unknown_usage_turns == 0
        {
            return Err(
                "max_run_tokens, max_turns_per_run, max_consecutive_tool_errors and max_unknown_usage_turns must not be zero",
            );
        }
        if self.soft_run_tokens.windows(2).any(|w| w[0] >= w[1]) {
            return Err("soft_run_tokens must be strictly ascending");
        }
        if self
            .soft_run_tokens
            .iter()
            .any(|t| *t == 0 || *t >= self.max_run_tokens)
        {
            return Err(
                "each soft_run_tokens threshold must be above zero and below max_run_tokens",
            );
        }
        Ok(())
    }

    /// Tool-call time (evaluation step 2, spec 07 §5.1, §12.2): the first hard limit the counters have
    /// reached, as `(kind, counter, limit)`, checked in this order: `tokens_used >= max_run_tokens`; until
    /// `m4-policy`, `tokens_used + tokens_reserved_open >= t` for a soft threshold `t` (reported with the
    /// lowest such `t` and the counter `tokens_used + tokens_reserved_open`), because each soft threshold acts
    /// as a hard limit and step 4 never raises `SoftBudget`; `turn_count > max_turns_per_run`;
    /// `consecutive_tool_errors >= max_consecutive_tool_errors`; `consecutive_unknown_usage >=
    /// max_unknown_usage_turns`.
    pub fn hard_exceeded(&self, v: &BudgetView) -> Option<(BudgetKind, u64, u64)> {
        if v.tokens_used >= self.max_run_tokens {
            return Some((BudgetKind::RunTokens, v.tokens_used, self.max_run_tokens));
        }
        let level = v.tokens_used.saturating_add(v.tokens_reserved_open);
        if let Some(t) = self.lowest_soft_threshold().filter(|t| level >= *t) {
            return Some((BudgetKind::RunTokens, level, t));
        }
        if v.turn_count > self.max_turns_per_run {
            return Some((
                BudgetKind::Turns,
                u64::from(v.turn_count),
                u64::from(self.max_turns_per_run),
            ));
        }
        if v.consecutive_tool_errors >= self.max_consecutive_tool_errors {
            return Some((
                BudgetKind::ConsecutiveToolErrors,
                u64::from(v.consecutive_tool_errors),
                u64::from(self.max_consecutive_tool_errors),
            ));
        }
        if v.consecutive_unknown_usage >= self.max_unknown_usage_turns {
            return Some((
                BudgetKind::UnknownUsage,
                u64::from(v.consecutive_unknown_usage),
                u64::from(self.max_unknown_usage_turns),
            ));
        }
        None
    }

    /// The lowest soft threshold: the `limit` of the interim `budget.breaker_open {kind: run_tokens}`
    /// that a store records when `tokens_used` first meets it (spec 07 §12.2, until `m4-policy`).
    pub fn lowest_soft_threshold(&self) -> Option<u64> {
        self.soft_run_tokens.iter().copied().min()
    }
}

/// A run's budget counters (spec 07 §12.2), read by `BudgetStore::view` in one statement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BudgetView {
    /// Charged tokens (`runs.tokens_used`).
    pub tokens_used: u64,
    /// Sum of the run's `open` reservations.
    pub tokens_reserved_open: u64,
    /// Turns counted (`runs.turns_used`; spec 13's `end_turn` advances it, not the budget store).
    pub turn_count: u32,
    /// The breaker counter (`runs.consecutive_tool_errors`).
    pub consecutive_tool_errors: u32,
    /// Consecutive turns without usage (`runs.consecutive_unknown_usage`).
    pub consecutive_unknown_usage: u32,
}

/// The turn-start check's answer (spec 07 §12.2). Until `m4-policy` it is never `NeedsApproval`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnBudgetVerdict {
    /// Start the turn and reserve this many tokens.
    Proceed {
        /// The reservation amount.
        reserve: u64,
    },
    /// A crossed, undischarged soft threshold needs a budget approval (from `m4-policy`).
    NeedsApproval(Obligation),
    /// A hard limit is reached.
    Deny(DenyReason),
}

/// One reservation request (spec 07 §12.3). One reservation per turn attempt, or per auxiliary call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReserveRequest {
    /// The idempotency key.
    pub reservation_id: ReservationId,
    /// The run it is charged to.
    pub run_id: RunId,
    /// `None` for auxiliary calls (tribunal, compaction; spec 12 D-10).
    pub turn_id: Option<TurnId>,
    /// `Some` iff `turn_id` is `Some`.
    pub attempt: Option<u32>,
    /// `Some` iff `turn_id` is `None`: the durable operation key of an auxiliary call.
    pub aux_key: Option<AuxKey>,
    /// The provider of the turn or call.
    pub provider: ProviderId,
    /// Tokens to reserve.
    pub tokens: u64,
    /// The run's hard token limit (`max_run_tokens`).
    pub hard_limit: u64,
    /// The current time.
    pub now_ms: i64,
}

/// The durable operation key of an auxiliary reservation (spec 07 §12.3): `compact:<n>` for compaction
/// before turn n, `tribunal:approval:<approval_id>` or `tribunal:plan:<message_id>` for a tribunal
/// reviews step. Anything else is rejected at construction.
///
/// ```
/// use daromadar_policy::AuxKey;
/// assert_eq!(AuxKey::compact(7).unwrap().as_str(), "compact:7");
/// assert!(AuxKey::compact(0).is_none());
/// assert!(AuxKey::parse("tribunal:plan:0190f3a2-7b1c-7def-8000-0123456789ab").is_ok());
/// assert!(AuxKey::parse("compact:07").is_err());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AuxKey(String);

/// Text that is none of the three `aux_key` formats. Never echoes the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "not an auxiliary reservation key (compact:<n>, tribunal:approval:<id>, tribunal:plan:<id>)"
)]
pub struct InvalidAuxKey;

impl AuxKey {
    /// `compact:<turn_no>`; `None` for turn 0.
    pub fn compact(turn_no: u32) -> Option<AuxKey> {
        (turn_no >= 1).then(|| AuxKey(format!("compact:{turn_no}")))
    }

    /// `tribunal:approval:<approval_id>`.
    pub fn tribunal_approval(approval: ApprovalId) -> AuxKey {
        AuxKey(format!("tribunal:approval:{approval}"))
    }

    /// `tribunal:plan:<message_id>`.
    pub fn tribunal_plan(message: MessageId) -> AuxKey {
        AuxKey(format!("tribunal:plan:{message}"))
    }

    /// Checks one of the three formats (the `budget_reservations.aux_key` CHECK of spec 13).
    pub fn parse(text: &str) -> Result<AuxKey, InvalidAuxKey> {
        let ok = if let Some(n) = text.strip_prefix("compact:") {
            (1..=10).contains(&n.len())
                && n.bytes().all(|b| b.is_ascii_digit())
                && !n.starts_with('0')
        } else if let Some(id) = text
            .strip_prefix("tribunal:approval:")
            .or_else(|| text.strip_prefix("tribunal:plan:"))
        {
            is_lower_hyphenated_uuid(id)
        } else {
            false
        };
        if ok {
            Ok(AuxKey(text.to_owned()))
        } else {
            Err(InvalidAuxKey)
        }
    }

    /// The key text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for AuxKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for AuxKey {
    type Err = InvalidAuxKey;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        AuxKey::parse(s)
    }
}

fn is_lower_hyphenated_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(c),
        })
}

/// Which open reservations `settle_orphans` charges as `charged_unknown` (spec 07 §12.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OrphanScope {
    /// The open reservation of that abandoned attempt only.
    Attempt {
        /// The abandoned attempt.
        turn_id: TurnId,
    },
    /// Open reservations of that run and key whose id is not in `live`.
    Aux {
        /// The run.
        run_id: RunId,
        /// The auxiliary step's key.
        aux_key: AuxKey,
        /// Reservations of this process that are still in use.
        live: Vec<ReservationId>,
    },
    /// Every open reservation of every run; only at startup, before the worker starts.
    AllOpen,
}

/// The answer of `try_reserve`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReserveOutcome {
    /// The reservation exists (inserted now, or by an earlier call with the same id).
    Reserved {
        /// The run's counters afterwards.
        view: BudgetView,
    },
    /// `used + open + tokens > hard_limit`; nothing was written.
    Rejected {
        /// The run's counters.
        view: BudgetView,
    },
}

impl ReserveOutcome {
    /// The view either variant carries.
    pub const fn view(&self) -> &BudgetView {
        match self {
            ReserveOutcome::Reserved { view } | ReserveOutcome::Rejected { view } => view,
        }
    }

    /// `true` for `Reserved`.
    pub const fn is_reserved(&self) -> bool {
        matches!(self, ReserveOutcome::Reserved { .. })
    }
}

/// What one reservation is charged (spec 07 §12.4; the caller computes it from `Usage`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChargedUsage {
    /// Tokens charged against `max_run_tokens`.
    pub charged_tokens: u64,
    /// Cache reads of the turn, for the per-turn cap (§12.5).
    pub cache_read_input_tokens: Option<u64>,
    /// The weakest source of `input_tokens` and `output_tokens`; `Unavailable` counts as an unknown-usage
    /// turn.
    pub source: UsageSource,
}

/// The answer of `reconcile`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconcileOutcome {
    /// The run's counters afterwards.
    pub view: BudgetView,
    /// [`BudgetConfig::soft_crossed`] of `view`.
    pub soft_crossed: Option<u64>,
    /// `view.tokens_used >= max_run_tokens`.
    pub hard_reached: bool,
    /// The turn's cache reads exceeded `max_cache_read_input_tokens_per_turn` (§12.5).
    pub cached_cap_exceeded: bool,
}

/// The budget store (spec 07 §12.3). Implemented by [`MemBudgetStore`](crate::mem::MemBudgetStore) and
/// by `daromadar-store-pg`; both pass `assert_budget_store_contract!` (feature `test-util`).
#[async_trait::async_trait]
pub trait BudgetStore: Send + Sync {
    /// Atomic: succeeds only if used + open + tokens <= hard_limit. Idempotent on reservation_id.
    async fn try_reserve(&self, r: ReserveRequest) -> Result<ReserveOutcome, StoreError>;
    /// open → reconciled; adds charged_tokens to used; idempotent on reservation_id.
    async fn reconcile(
        &self,
        id: ReservationId,
        u: ChargedUsage,
        cfg: &BudgetConfig,
        now_ms: i64,
    ) -> Result<ReconcileOutcome, StoreError>;
    /// open → released (the turn never started).
    async fn release(&self, id: ReservationId, now_ms: i64) -> Result<(), StoreError>;
    /// Crash recovery. `Attempt`: the open reservation of that abandoned attempt only. `Aux`: open
    /// reservations of that run and key whose id is not in `live`. `AllOpen`: every open reservation of
    /// every run; called only by the startup reconciler before the zaamin worker starts and before any
    /// `try_reserve` of this process. Each matched row → `charged_unknown` (charged = reserved); each run
    /// with at least one settled row gets `consecutive_unknown_usage` +1 once per call. `cfg` supplies the
    /// limits for the breaker-open facts of the charge (§12.2, §15). Returns the view of each affected
    /// run, in run id order.
    async fn settle_orphans(
        &self,
        scope: OrphanScope,
        cfg: &BudgetConfig,
        now_ms: i64,
    ) -> Result<Vec<BudgetView>, StoreError>;
    /// `cfg` supplies `max_consecutive_tool_errors` for the breaker-open fact (§12.6).
    async fn record_tool_outcome(
        &self,
        run_id: RunId,
        o: ToolOutcomeClass,
        cfg: &BudgetConfig,
    ) -> Result<BudgetView, StoreError>;
    /// The owner's reset of the consecutive-error breaker (run resume, §12.6).
    async fn reset_error_breaker(&self, run_id: RunId, by: ActorId) -> Result<(), StoreError>;
    /// The run's counters.
    async fn view(&self, run_id: RunId) -> Result<BudgetView, StoreError>;
}

string_enum! {
    /// How one tool result counts for the consecutive-error breaker (spec 07 §12.6).
    pub enum ToolOutcomeClass {
        /// Resets the counter.
        Success => "success",
        /// Increments it.
        ToolError => "tool_error",
        /// Increments it.
        PolicyDenied => "policy_denied",
        /// Leaves it unchanged (the owner's choice, not a model fault).
        OwnerDenied => "owner_denied",
        /// Leaves it unchanged (the turn is ending for a human).
        Pending => "pending",
    }
}

string_enum! {
    /// `budget_reservations.state` (spec 13): `open` → one of the three terminal states, once.
    pub enum ReservationState {
        /// Reserved, not yet settled.
        Open => "open",
        /// Charged the turn's usage.
        Reconciled => "reconciled",
        /// The turn never started; charged 0.
        Released => "released",
        /// Settled after a crash; charged the reserved amount.
        ChargedUnknown => "charged_unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(used: u64, open: u64) -> BudgetView {
        BudgetView {
            tokens_used: used,
            tokens_reserved_open: open,
            ..BudgetView::default()
        }
    }

    #[test]
    fn defaults_and_serde() {
        let cfg = BudgetConfig::default();
        assert_eq!(cfg.max_run_tokens, 500_000);
        assert_eq!(cfg.soft_run_tokens, [200_000]);
        assert_eq!(cfg.reserve_tokens_per_turn, 32_000);
        assert_eq!(cfg.max_turns_per_run, 30);
        assert_eq!(cfg.max_consecutive_tool_errors, 3);
        assert_eq!(cfg.max_cache_read_input_tokens_per_turn, 180_000);
        assert_eq!(cfg.max_unknown_usage_turns, 2);
        let partial: BudgetConfig =
            serde_json::from_str(r#"{"max_run_tokens":1000,"soft_run_tokens":[100,500]}"#).unwrap();
        assert_eq!(partial.max_run_tokens, 1000);
        assert_eq!(partial.max_turns_per_run, 30);
        assert!(serde_json::from_str::<BudgetConfig>(r#"{"max_tokens":1}"#).is_err());
    }

    #[test]
    fn hard_exceeded_boundaries_and_order() {
        let cfg = BudgetConfig {
            max_run_tokens: 1_000,
            soft_run_tokens: vec![400, 700],
            ..BudgetConfig::default()
        };
        assert_eq!(cfg.hard_exceeded(&view(399, 0)), None);
        assert_eq!(cfg.hard_exceeded(&view(200, 199)), None);
        assert_eq!(
            cfg.hard_exceeded(&view(400, 0)),
            Some((BudgetKind::RunTokens, 400, 400))
        );
        assert_eq!(
            cfg.hard_exceeded(&view(300, 450)),
            Some((BudgetKind::RunTokens, 750, 400))
        );
        assert_eq!(
            cfg.hard_exceeded(&view(1_000, 0)),
            Some((BudgetKind::RunTokens, 1_000, 1_000))
        );
        assert_eq!(
            cfg.hard_exceeded(&view(u64::MAX, u64::MAX)),
            Some((BudgetKind::RunTokens, u64::MAX, 1_000))
        );
        let with = |f: &dyn Fn(&mut BudgetView)| {
            let mut v = view(0, 0);
            f(&mut v);
            cfg.hard_exceeded(&v)
        };
        assert_eq!(with(&|v| v.turn_count = 30), None);
        assert_eq!(
            with(&|v| v.turn_count = 31),
            Some((BudgetKind::Turns, 31, 30))
        );
        assert_eq!(with(&|v| v.consecutive_tool_errors = 2), None);
        assert_eq!(
            with(&|v| v.consecutive_tool_errors = 3),
            Some((BudgetKind::ConsecutiveToolErrors, 3, 3))
        );
        assert_eq!(with(&|v| v.consecutive_unknown_usage = 1), None);
        assert_eq!(
            with(&|v| v.consecutive_unknown_usage = 2),
            Some((BudgetKind::UnknownUsage, 2, 2))
        );
        // Tokens are reported before the other counters.
        assert_eq!(
            with(&|v| {
                v.tokens_used = 500;
                v.turn_count = 99;
            }),
            Some((BudgetKind::RunTokens, 500, 400))
        );
        let no_soft = BudgetConfig {
            soft_run_tokens: vec![],
            ..cfg
        };
        assert_eq!(no_soft.hard_exceeded(&view(999, 500)), None);
    }

    #[test]
    fn validate_rules() {
        assert_eq!(BudgetConfig::default().validate(), Ok(()));
        let ok_empty = BudgetConfig {
            soft_run_tokens: vec![],
            ..BudgetConfig::default()
        };
        assert_eq!(ok_empty.validate(), Ok(()));
        let bad = [
            BudgetConfig {
                max_run_tokens: 0,
                soft_run_tokens: vec![],
                ..BudgetConfig::default()
            },
            BudgetConfig {
                max_turns_per_run: 0,
                ..BudgetConfig::default()
            },
            BudgetConfig {
                max_consecutive_tool_errors: 0,
                ..BudgetConfig::default()
            },
            BudgetConfig {
                max_unknown_usage_turns: 0,
                ..BudgetConfig::default()
            },
            BudgetConfig {
                soft_run_tokens: vec![300_000, 200_000],
                ..BudgetConfig::default()
            },
            BudgetConfig {
                soft_run_tokens: vec![200_000, 200_000],
                ..BudgetConfig::default()
            },
            BudgetConfig {
                soft_run_tokens: vec![0],
                ..BudgetConfig::default()
            },
            BudgetConfig {
                soft_run_tokens: vec![500_000],
                ..BudgetConfig::default()
            },
        ];
        for (i, cfg) in bad.iter().enumerate() {
            assert!(cfg.validate().is_err(), "case {i}");
        }
    }

    #[test]
    fn soft_thresholds() {
        let cfg = BudgetConfig {
            soft_run_tokens: vec![100, 200, 300],
            ..BudgetConfig::default()
        };
        assert_eq!(cfg.soft_crossed(&view(99, 0)), None);
        assert_eq!(cfg.soft_crossed(&view(100, 0)), Some(100));
        assert_eq!(cfg.soft_crossed(&view(150, 60)), Some(200));
        assert_eq!(cfg.soft_crossed(&view(u64::MAX, u64::MAX)), Some(300));
        assert_eq!(cfg.lowest_soft_threshold(), Some(100));
        let none = BudgetConfig {
            soft_run_tokens: vec![],
            ..BudgetConfig::default()
        };
        assert_eq!(none.soft_crossed(&view(u64::MAX, 0)), None);
        assert_eq!(none.lowest_soft_threshold(), None);
    }

    #[test]
    fn aux_keys() {
        let approval =
            ApprovalId::from_uuid("0190f3a2-7b1c-7def-8000-0123456789ab".parse().unwrap());
        let message = MessageId::from_uuid(uuid::Uuid::nil());
        assert_eq!(
            AuxKey::tribunal_approval(approval).as_str(),
            "tribunal:approval:0190f3a2-7b1c-7def-8000-0123456789ab"
        );
        assert_eq!(
            AuxKey::tribunal_plan(message).to_string(),
            "tribunal:plan:00000000-0000-0000-0000-000000000000"
        );
        assert_eq!(
            AuxKey::compact(u32::MAX).unwrap().as_str(),
            "compact:4294967295"
        );
        for good in [
            "compact:1",
            "compact:9999999999",
            "tribunal:approval:0190f3a2-7b1c-7def-8000-0123456789ab",
        ] {
            assert_eq!(good.parse::<AuxKey>().unwrap().as_str(), good);
        }
        for bad in [
            "",
            "compact:",
            "compact:0",
            "compact:01",
            "compact:12345678901",
            "compact:1a",
            "tribunal:approval:0190F3A2-7B1C-7DEF-8000-0123456789AB",
            "tribunal:approval:0190f3a27b1c7def80000123456789ab",
            "tribunal:review:0190f3a2-7b1c-7def-8000-0123456789ab",
            "turn:1",
        ] {
            assert_eq!(AuxKey::parse(bad), Err(InvalidAuxKey), "{bad:?}");
        }
    }

    #[test]
    fn outcome_helpers_and_names() {
        let r = ReserveOutcome::Reserved { view: view(1, 2) };
        assert!(r.is_reserved());
        assert_eq!(r.view().tokens_reserved_open, 2);
        let j = ReserveOutcome::Rejected { view: view(3, 0) };
        assert!(!j.is_reserved());
        assert_eq!(j.view().tokens_used, 3);
        assert_eq!(
            ToolOutcomeClass::NAMES,
            [
                "success",
                "tool_error",
                "policy_denied",
                "owner_denied",
                "pending"
            ]
        );
        assert_eq!(
            ReservationState::NAMES,
            ["open", "reconciled", "released", "charged_unknown"]
        );
    }
}
