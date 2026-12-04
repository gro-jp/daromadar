//! The approval as this crate reads it, the handler's card text and `[approval]` config (spec 07 §11.4,
//! §13.1 to §13.3).

use daromadar_types::config::DurationMs;
use daromadar_types::{ActorId, ApprovalId, CallId, RunId, TaintSet, TriggerOrigin, WorkspaceId};
use serde::{Deserialize, Serialize};

use crate::action::PolicyAction;
use crate::request::ResourceBinding;
use crate::vocab::{Obligation, PolicyHash};

string_enum! {
    /// What raised an approval (spec 07 §13.1; `approvals.kind`, spec 13).
    pub enum ApprovalKind {
        /// A dispatcher Ask for one tool call.
        Tool => "tool",
        /// A refused egress connection (no promise; nothing waits on it).
        Egress => "egress",
        /// A crossed soft threshold at turn start (from `m4-policy`).
        Budget => "budget",
    }
}

string_enum! {
    /// `approvals.state` one to one (spec 13); owned here so that the view needs no runtime type.
    pub enum ApprovalState {
        /// Waiting for the owner.
        Pending => "pending",
        /// Approved (an Allow* decision).
        Approved => "approved",
        /// Denied by the owner.
        Rejected => "rejected",
        /// The deadline passed.
        Expired => "expired",
        /// Closed without a decision (run cancelled, attempt abandoned, superseded, run finished).
        Cancelled => "cancelled",
    }
}

/// The approval as this crate reads it (spec 07 §11.4). Spec 13's `ApprovalRecord` lives in
/// `daromadar-runtime`, which this crate cannot depend on (spec 00 row 20, a cycle); the runtime builds
/// this view from the record and the run. Not spec 09's wire `ApprovalView`, which is a console DTO.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalView {
    /// The approval.
    pub approval_id: ApprovalId,
    /// The run's workspace.
    pub workspace_id: WorkspaceId,
    /// The run's actor (`Grant.actor_id`).
    pub actor_id: ActorId,
    /// The run.
    pub run_id: RunId,
    /// Tool, egress or budget.
    pub kind: ApprovalKind,
    /// Kind `tool` only.
    pub call_id: Option<CallId>,
    /// Kind `tool` only.
    pub call_digest: Option<[u8; 32]>,
    /// The action of the call (egress: `egress_connect`).
    pub action: PolicyAction,
    /// The call's binding when the card was made (kind `tool`; egress: `Connection`).
    pub binding: Option<ResourceBinding>,
    /// Kind `egress` only.
    pub egress_origin: Option<String>,
    /// Kind `budget` only.
    pub budget_threshold: Option<u64>,
    /// `approvals.obligations`.
    pub obligations: Vec<Obligation>,
    /// The run's taint when the card was made (`TaintStepUp` grants' snapshot).
    pub taint_at_request: TaintSet,
    /// The hash of `approvals.policy_version_id`.
    pub policy_hash: PolicyHash,
    /// The approval's state.
    pub state: ApprovalState,
    /// `approvals.deadline_ms`.
    pub deadline_ms: i64,
}

/// The handler's raw card text, copied by the runtime from spec 16 §7.3's
/// `daromadar_tools::ApprovalSummary` (`title`, `details`), because this crate cannot depend on
/// `daromadar-tools`. `None` for egress and budget approvals (spec 07 §13.2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HandlerSummary {
    /// The card title (for `workspace_exec`, spec 16's display-only `program` label).
    pub title: String,
    /// The argument lines, already normalised by the handler.
    pub details: Vec<(String, String)>,
}

/// `daromadar.toml [approval]` (keys owned by spec 07 §13.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApprovalConfig {
    /// How long the dispatcher waits for a decision inside the call; `"0"` disables the inline wait.
    pub inline_wait: DurationMs,
    /// Expiry of `tool` and `budget` approvals of `interactive` and `api` runs (owner decision D7).
    pub ttl_interactive: DurationMs,
    /// Expiry of `tool` and `budget` approvals of `scheduled` and `followup` runs (owner decision D7).
    pub ttl_unattended: DurationMs,
    /// Expiry of `egress` cards.
    pub egress_card_ttl: DurationMs,
}

impl Default for ApprovalConfig {
    fn default() -> Self {
        ApprovalConfig {
            inline_wait: DurationMs::from_ms(20_000),
            ttl_interactive: DurationMs::from_ms(72 * 3_600_000),
            ttl_unattended: DurationMs::from_ms(12 * 3_600_000),
            egress_card_ttl: DurationMs::from_ms(3_600_000),
        }
    }
}

impl ApprovalConfig {
    /// The expiry of an approval of `kind` raised by a run of `trigger` (spec 07 §13.3): egress cards
    /// `egress_card_ttl`; tool and budget approvals `ttl_unattended` for scheduled and followup runs,
    /// `ttl_interactive` otherwise.
    pub fn ttl(&self, kind: ApprovalKind, trigger: TriggerOrigin) -> DurationMs {
        match kind {
            ApprovalKind::Egress => self.egress_card_ttl,
            ApprovalKind::Tool | ApprovalKind::Budget if trigger.is_unattended() => {
                self.ttl_unattended
            }
            ApprovalKind::Tool | ApprovalKind::Budget => self.ttl_interactive,
        }
    }

    /// `created_at_ms + ttl`: the approval's `deadline_ms` and its promise deadline (spec 07 §13.3).
    pub fn deadline_ms(
        &self,
        kind: ApprovalKind,
        trigger: TriggerOrigin,
        created_at_ms: i64,
    ) -> i64 {
        let ttl = i64::try_from(self.ttl(kind, trigger).as_ms()).unwrap_or(i64::MAX);
        created_at_ms.saturating_add(ttl)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(ApprovalKind::NAMES, ["tool", "egress", "budget"]);
        assert_eq!(
            ApprovalState::NAMES,
            ["pending", "approved", "rejected", "expired", "cancelled"]
        );
        assert_eq!("egress".parse::<ApprovalKind>(), Ok(ApprovalKind::Egress));
    }

    #[test]
    fn ttl_per_kind_and_trigger() {
        let cfg = ApprovalConfig::default();
        assert_eq!(cfg.inline_wait.as_ms(), 20_000);
        for t in [TriggerOrigin::Interactive, TriggerOrigin::Api] {
            assert_eq!(cfg.ttl(ApprovalKind::Tool, t).as_ms(), 259_200_000);
            assert_eq!(cfg.ttl(ApprovalKind::Budget, t).as_ms(), 259_200_000);
        }
        for t in [TriggerOrigin::Scheduled, TriggerOrigin::Followup] {
            assert_eq!(cfg.ttl(ApprovalKind::Tool, t).as_ms(), 43_200_000);
            assert_eq!(cfg.ttl(ApprovalKind::Budget, t).as_ms(), 43_200_000);
        }
        for t in TriggerOrigin::ALL {
            assert_eq!(cfg.ttl(ApprovalKind::Egress, *t).as_ms(), 3_600_000);
        }
        assert_eq!(
            cfg.deadline_ms(ApprovalKind::Tool, TriggerOrigin::Scheduled, 1_000),
            43_201_000
        );
        assert_eq!(
            cfg.deadline_ms(ApprovalKind::Tool, TriggerOrigin::Api, i64::MAX - 1),
            i64::MAX
        );
    }

    #[test]
    fn config_serde() {
        let cfg: ApprovalConfig =
            serde_json::from_str(r#"{"inline_wait":"0","ttl_unattended":"30m"}"#).unwrap();
        assert!(cfg.inline_wait.is_zero());
        assert_eq!(cfg.ttl_unattended.as_ms(), 1_800_000);
        assert_eq!(
            cfg.ttl_interactive,
            ApprovalConfig::default().ttl_interactive
        );
        assert!(serde_json::from_str::<ApprovalConfig>(r#"{"on_ask":"deny"}"#).is_err());
        assert!(serde_json::from_str::<ApprovalConfig>(r#"{"inline_wait":20}"#).is_err());
    }
}
