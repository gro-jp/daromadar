//! Runs (spec 08 §4.1; emitted by spec 12 through spec 13's `RunStore`).

use daromadar_types::{RunId, ScheduleId, TriggerOrigin};
use serde::{Deserialize, Serialize};

use super::{PayloadRules, rule};
use crate::{AuditError, HexDigest};

/// The skill a run was started with (`run.created.skill`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SkillRef {
    pub name: String,
    pub version: String,
    pub digest: HexDigest,
}

/// The zaamin workflow of a run (`run.created.workflow`; spec 01 `WorkflowKey`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkflowRef {
    pub name: String,
    pub version: u32,
}

/// `run.created` (ws/tx, `runs` insert).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RunCreated {
    pub run_id: RunId,
    pub trigger_origin: TriggerOrigin,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<SkillRef>,
    /// SHA-256 of the task text.
    pub task_digest: HexDigest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_id: Option<ScheduleId>,
    pub workflow: WorkflowRef,
}

/// `run.status_changed` (ws/tx, `runs` update of a non-terminal status). `from` and `to` are brief §4 run statuses.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RunStatusChanged {
    pub run_id: RunId,
    pub from: String,
    pub to: String,
    pub reason_code: String,
}

/// `run.status_repaired` (ws/tx, `runs` update by the reconciler).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RunStatusRepaired {
    pub run_id: RunId,
    pub from: String,
    pub to: String,
    /// The zaamin terminal state, or `missing` when the zaamin row is gone.
    pub engine_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail_kind: Option<String>,
}

code_enum! {
    /// The terminal status of `run.finished`.
    pub enum RunFinishedStatus {
        Completed => "completed",
        Failed => "failed",
        Cancelled => "cancelled",
    }
}

/// `run.finished` (ws/tx, terminal `runs` update, including `request_cancel`). For a cancel the header `actor_id`
/// is the canceller.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RunFinished {
    pub run_id: RunId,
    pub status: RunFinishedStatus,
    pub turns: u32,
    pub tool_calls: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_class: Option<String>,
    /// Cancel only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub with_schedules: Option<bool>,
}

impl PayloadRules for RunFinished {
    fn check(&self) -> Result<(), AuditError> {
        rule(
            self.with_schedules.is_none() || self.status == RunFinishedStatus::Cancelled,
            "run.finished: with_schedules only with status cancelled",
        )
    }
}

no_conditional_rules!(RunCreated, RunStatusChanged, RunStatusRepaired);
