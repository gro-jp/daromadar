//! Audit facts recorded by the stores in the transaction of the change that causes them (spec 07 §15).
//!
//! This crate does not depend on `daromadar-audit`, so its stores record these facts as data:
//! `daromadar-store-pg` converts each into spec 08's `NewAuditEvent` in that transaction, and the mem
//! stores append them to a list that the contract macros read (`facts()`).

use daromadar_types::control_mac::{ControlTable, MacStatus};
use daromadar_types::usage::UsageSource;
use daromadar_types::{PolicyVersionId, ProviderId, ReservationId, RunId, TurnId};

use crate::budget::{AuxKey, ReservationState};
use crate::versions::ActivationSource;
use crate::vocab::{BudgetKind, PolicyHash};

/// Audit facts recorded by BudgetStore / PolicyVersionStore in the transaction of the change that causes
/// them (ControlMacInvalid: by GrantStore / PolicyVersionStore on the read that detects it, class `after`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyAuditFact {
    /// `budget.reserved`: a reservation row was inserted.
    BudgetReserved {
        /// The reservation.
        reservation_id: ReservationId,
        /// Its run.
        run_id: RunId,
        /// The attempt; `None` for an auxiliary reservation.
        turn_id: Option<TurnId>,
        /// The attempt number; `None` for an auxiliary reservation.
        attempt: Option<u32>,
        /// Present iff the turn fields are absent.
        aux_key: Option<AuxKey>,
        /// The provider.
        provider: ProviderId,
        /// Tokens reserved.
        tokens: u64,
    },
    /// `budget.reconciled`: one reservation left `open`.
    BudgetReconciled {
        /// The reservation.
        reservation_id: ReservationId,
        /// Its run.
        run_id: RunId,
        /// The terminal state.
        state: ReservationState,
        /// Tokens charged.
        charged_tokens: u64,
        /// The turn's cache reads, when reconciled with usage.
        cache_read_input_tokens: Option<u64>,
        /// `unavailable` for `released` and `charged_unknown`.
        usage_source: UsageSource,
        /// The highest soft threshold the run's counters meet afterwards. Always `None` in a `released`
        /// fact: a release charges nothing and moves no counter, and `release` takes no `BudgetConfig`
        /// (spec 07 §12.3, §15).
        soft_crossed: Option<u64>,
        /// Whether `tokens_used >= max_run_tokens` afterwards. Always `false` in a `released` fact, for
        /// the same reason, even on a run already past the limit (spec 07 §15).
        hard_reached: bool,
    },
    /// `budget.breaker_open`: a counter first met its limit.
    BreakerOpen {
        /// The run.
        run_id: RunId,
        /// Which counter.
        kind: BudgetKind,
        /// The counter when the limit was met (spec 08 §4.4; not `value`, which spec 08 §3.3 rule 6
        /// forbids as a payload field name).
        observed: u64,
        /// The limit it met (until `m4-policy`, for `run_tokens` also the lowest soft threshold).
        limit: u64,
    },
    /// `budget.breaker_reset`: the owner reset a breaker.
    BreakerReset {
        /// The run.
        run_id: RunId,
        /// Which counter.
        kind: BudgetKind,
    },
    /// `policy.activated`: the active policy row changed.
    PolicyActivated {
        /// The activated row.
        policy_version_id: PolicyVersionId,
        /// Its number.
        version_no: u32,
        /// Its hash.
        hash: PolicyHash,
        /// The hash of the row that was active before.
        previous_hash: Option<PolicyHash>,
        /// SHA-256 of the activated row's `source_toml`.
        toml_digest: [u8; 32],
        /// The row that was active before.
        previous_version_id: Option<PolicyVersionId>,
        /// `balanced`, `strict`, or `custom` for `none`.
        preset: String,
        /// What triggered it.
        source: ActivationSource,
        /// Number of load warnings.
        warnings: u32,
    },
    /// `control.mac_invalid`: a grant or policy-version row failed its control-MAC check (once per row per
    /// process).
    ControlMacInvalid {
        /// The row's table.
        table: ControlTable,
        /// The row's id.
        row_id: uuid::Uuid,
        /// `Invalid` or `Missing` only.
        status: MacStatus,
    },
}

impl PolicyAuditFact {
    /// The spec 08 `event_type` this fact becomes.
    pub const fn event_type(&self) -> &'static str {
        match self {
            PolicyAuditFact::BudgetReserved { .. } => "budget.reserved",
            PolicyAuditFact::BudgetReconciled { .. } => "budget.reconciled",
            PolicyAuditFact::BreakerOpen { .. } => "budget.breaker_open",
            PolicyAuditFact::BreakerReset { .. } => "budget.breaker_reset",
            PolicyAuditFact::PolicyActivated { .. } => "policy.activated",
            PolicyAuditFact::ControlMacInvalid { .. } => "control.mac_invalid",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_types_are_spec_08_strings() {
        let run = RunId::from_uuid(uuid::Uuid::nil());
        let facts = [
            PolicyAuditFact::BreakerOpen {
                run_id: run,
                kind: BudgetKind::Turns,
                observed: 1,
                limit: 1,
            },
            PolicyAuditFact::BreakerReset {
                run_id: run,
                kind: BudgetKind::ConsecutiveToolErrors,
            },
            PolicyAuditFact::ControlMacInvalid {
                table: ControlTable::Grants,
                row_id: uuid::Uuid::nil(),
                status: MacStatus::Missing,
            },
            PolicyAuditFact::BudgetReconciled {
                reservation_id: ReservationId::from_uuid(uuid::Uuid::nil()),
                run_id: run,
                state: ReservationState::Released,
                charged_tokens: 0,
                cache_read_input_tokens: None,
                usage_source: UsageSource::Unavailable,
                soft_crossed: None,
                hard_reached: false,
            },
            PolicyAuditFact::BudgetReserved {
                reservation_id: ReservationId::from_uuid(uuid::Uuid::nil()),
                run_id: run,
                turn_id: None,
                attempt: None,
                aux_key: AuxKey::compact(1),
                provider: ProviderId::claude(),
                tokens: 1,
            },
            PolicyAuditFact::PolicyActivated {
                policy_version_id: PolicyVersionId::from_uuid(uuid::Uuid::nil()),
                version_no: 1,
                hash: PolicyHash([0; 32]),
                previous_hash: None,
                toml_digest: [0; 32],
                previous_version_id: None,
                preset: "balanced".into(),
                source: ActivationSource::Startup,
                warnings: 0,
            },
        ];
        let types: Vec<&str> = facts.iter().map(PolicyAuditFact::event_type).collect();
        assert_eq!(
            types,
            [
                "budget.breaker_open",
                "budget.breaker_reset",
                "control.mac_invalid",
                "budget.reconciled",
                "budget.reserved",
                "policy.activated"
            ]
        );
    }
}
