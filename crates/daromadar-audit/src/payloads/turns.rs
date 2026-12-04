//! Turn attempts and provider turns (spec 08 §4.2; emitted by spec 12 through spec 13's `TurnStore`, and by the
//! caller of a provider call without a `turns` row, spec 05 §4.6).
//!
//! `session.resume_failed` (M2b), `provider.failover` (`m6-router`) and `context.compacted` (`m4-runtime`) get
//! their structs with their first emitter.

use daromadar_types::{ProviderId, RunId, TurnId};
use serde::{Deserialize, Serialize};

use super::{AuditUsage, AuthMode, PayloadRules, rule};
use crate::{AuditError, HexDigest};

code_enum! {
    /// How the provider is reached (`turn.started.transport`).
    pub enum Transport {
        Cli => "cli",
        Api => "api",
    }
}

code_enum! {
    /// Spec 13 `turns.session_mode` (`turn.started.session_mode`); a first turn is always `replay`.
    pub enum SessionMode {
        Resume => "resume",
        Replay => "replay",
    }
}

/// `turn.started` (ws/tx, `turns` insert by `TurnStore::begin_turn`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TurnStarted {
    pub turn_id: TurnId,
    pub turn_no: u32,
    pub attempt: u16,
    pub provider_id: ProviderId,
    pub provider_version: String,
    pub transport: Transport,
    pub auth_mode: AuthMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub session_mode: SessionMode,
    pub receipts_injected: u32,
}

code_enum! {
    /// Spec 13 `AttemptOutcome` in snake_case (`turn.finished.end`).
    pub enum TurnEnd {
        Completed => "completed",
        PausedForApproval => "paused_for_approval",
        AskedUser => "asked_user",
        QuotaExhausted => "quota_exhausted",
        ProviderError => "provider_error",
        Interrupted => "interrupted",
        /// The attempt ended before any spawn because its budget reservation was `Rejected`.
        NotStarted => "not_started",
    }
}

code_enum! {
    /// What the init gate did in the attempt (`turn.finished.gate`, from spec 05 `TurnReceipt.init_gate`).
    pub enum GateOutcome {
        Passed => "passed",
        Failed => "failed",
        NotReached => "not_reached",
        NotApplicable => "not_applicable",
    }
}

/// `turn.finished` (ws/tx, `turns` update by `TurnStore::end_turn`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TurnFinished {
    pub turn_id: TurnId,
    pub end: TurnEnd,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_error_class: Option<String>,
    pub gate: GateOutcome,
    pub usage: AuditUsage,
    pub duration_ms: u64,
    pub compactions: u32,
    pub native_denials: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor_session_id_digest: Option<HexDigest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_ms: Option<i64>,
}

impl PayloadRules for TurnFinished {
    fn check(&self) -> Result<(), AuditError> {
        if self.end == TurnEnd::NotStarted {
            rule(
                self.gate == GateOutcome::NotApplicable,
                "turn.finished: not_started needs gate not_applicable",
            )?;
            rule(
                self.usage.has_no_counts()
                    && self.usage.source == daromadar_types::usage::UsageSource::Unavailable,
                "turn.finished: not_started carries no usage count and source unavailable",
            )?;
        }
        Ok(())
    }
}

/// `turn.abandoned` (ws/tx, `turns` update plus ledger repair by `TurnStore::abandon_turn`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TurnAbandoned {
    pub turn_id: TurnId,
    pub attempt: u16,
    pub repaired_calls: u32,
    pub indeterminate_calls: u32,
}

code_enum! {
    /// Where a lockdown violation was seen. `unknown` only from `TurnStore::abandon_turn`.
    pub enum LockdownPhase {
        InitGate => "init_gate",
        MidStream => "mid_stream",
        Unknown => "unknown",
    }
}

/// The violation code `abandon_turn` writes, alone, with `phase = unknown`.
pub const VIOLATION_UNKNOWN: &str = "unknown";

/// `provider.lockdown_violation` (ws/tx, once, in the `turns` update that ends the attempt). `violations` holds
/// spec 05 §4.6 codes (`unexpected_tool:<name>`, `mcp_server_missing`, `native_item:<type>`, …), names only.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProviderLockdownViolation {
    pub turn_id: TurnId,
    pub provider_id: ProviderId,
    pub provider_version: String,
    pub phase: LockdownPhase,
    pub prompt_sent: bool,
    pub violations: Vec<String>,
}

impl PayloadRules for ProviderLockdownViolation {
    fn check(&self) -> Result<(), AuditError> {
        let only_unknown = self.violations.len() == 1 && self.violations[0] == VIOLATION_UNKNOWN;
        rule(
            (self.phase == LockdownPhase::Unknown) == only_unknown
                && (only_unknown || !self.violations.iter().any(|v| v == VIOLATION_UNKNOWN)),
            "provider.lockdown_violation: phase unknown iff the only code is unknown",
        )
    }
}

code_enum! {
    /// The kind of provider call without a `turns` row (`provider.aux_lockdown_violation.purpose`).
    pub enum AuxPurpose {
        Review => "review",
        Compaction => "compaction",
        Canary => "canary",
    }
}

/// `provider.aux_lockdown_violation` (sys/after): a lockdown violation of a provider call without a `turns` row,
/// written by its caller when the call returned. At M2 its one emitter is the canary self-test (spec 05 §4.6,
/// §4.10).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProviderAuxLockdownViolation {
    pub purpose: AuxPurpose,
    /// The auxiliary `turn_id` (spec 05 §13); absent for `canary`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_turn_id: Option<TurnId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    pub provider_id: ProviderId,
    pub provider_version: String,
    pub phase: LockdownPhase,
    pub prompt_sent: bool,
    pub violations: Vec<String>,
}

impl PayloadRules for ProviderAuxLockdownViolation {
    fn check(&self) -> Result<(), AuditError> {
        rule(
            self.phase != LockdownPhase::Unknown,
            "provider.aux_lockdown_violation: phase is init_gate or mid_stream",
        )?;
        rule(
            self.purpose != AuxPurpose::Canary || self.call_turn_id.is_none(),
            "provider.aux_lockdown_violation: call_turn_id absent for canary",
        )
    }
}

no_conditional_rules!(TurnStarted, TurnAbandoned);
