//! Runs, transcripts, tool calls, usage and run notifications (spec 09 §7.2, §7.3).

use super::common::{Sha256Digest, taint_names};
use daromadar_types::usage::UsageSource;
use daromadar_types::{
    ApprovalId, ArtifactId, CallId, NotificationId, ProviderId, RunId, TaintSet, ToolClass,
    TriggerOrigin, TrustLevel,
};
use serde::{Deserialize, Serialize};

/// How many of a run's notifications [`RunDetail::notifications`] carries: the newest 100 (spec 09 §7.3).
pub const RUN_DETAIL_NOTIFICATIONS: usize = 100;

/// A run's status (spec 12 §3.1; wire names are snake_case).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Created, not yet claimed by a worker.
    Queued,
    /// Inside a workflow step.
    Running,
    /// Waits on `approval:{id}`.
    WaitingApproval,
    /// Waits on an answer, a provider login or `runs resume`.
    WaitingUser,
    /// Waits for a quota reset.
    WaitingQuota,
    /// Waits for the vault to be unsealed.
    WaitingUnseal,
    /// Waits on a backoff or follow-up timer.
    Sleeping,
    /// Ended normally.
    Completed,
    /// Ended with an error.
    Failed,
    /// Cancelled by the owner.
    Cancelled,
}

impl RunStatus {
    /// Every status, in declaration order.
    pub const ALL: [RunStatus; 10] = [
        RunStatus::Queued,
        RunStatus::Running,
        RunStatus::WaitingApproval,
        RunStatus::WaitingUser,
        RunStatus::WaitingQuota,
        RunStatus::WaitingUnseal,
        RunStatus::Sleeping,
        RunStatus::Completed,
        RunStatus::Failed,
        RunStatus::Cancelled,
    ];

    /// The wire string.
    pub const fn as_str(self) -> &'static str {
        match self {
            RunStatus::Queued => "queued",
            RunStatus::Running => "running",
            RunStatus::WaitingApproval => "waiting_approval",
            RunStatus::WaitingUser => "waiting_user",
            RunStatus::WaitingQuota => "waiting_quota",
            RunStatus::WaitingUnseal => "waiting_unseal",
            RunStatus::Sleeping => "sleeping",
            RunStatus::Completed => "completed",
            RunStatus::Failed => "failed",
            RunStatus::Cancelled => "cancelled",
        }
    }

    /// `true` for `completed`, `failed` and `cancelled`.
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled
        )
    }
}

impl std::str::FromStr for RunStatus {
    type Err = UnknownRunStatus;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        RunStatus::ALL
            .into_iter()
            .find(|st| st.as_str() == s)
            .ok_or(UnknownRunStatus)
    }
}

/// A string that is not a [`RunStatus`]. The message never echoes it.
#[derive(Copy, Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown run status")]
pub struct UnknownRunStatus;

/// Token totals of a run or a turn attempt; every count is nullable, with its source (spec 09 §7.1).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageTotals {
    /// All input tokens, cache reads and writes included.
    pub input_tokens: Option<u64>,
    /// Input tokens read from the provider's cache.
    pub cached_input_tokens: Option<u64>,
    /// All output tokens, reasoning included.
    pub output_tokens: Option<u64>,
    /// Reasoning output tokens.
    pub reasoning_tokens: Option<u64>,
    /// List-price estimate in US dollars, never billing.
    pub cost_estimate_usd: Option<f64>,
    /// Where the numbers came from.
    pub source: UsageSource,
}

/// One row of `GET /api/v1/runs` (spec 09 §7.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    /// The run.
    pub run_id: RunId,
    /// Its title.
    pub title: String,
    /// Its status.
    pub status: RunStatus,
    /// What started it.
    pub origin: TriggerOrigin,
    /// The pinned skill name, if any.
    pub skill: Option<String>,
    /// Providers its attempts used, in first-use order.
    pub providers_used: Vec<ProviderId>,
    /// Its taint, as bit names.
    #[serde(with = "taint_names")]
    pub taint: TaintSet,
    /// Approvals still pending.
    pub pending_approvals: u32,
    /// Creation time.
    pub created_at_ms: i64,
    /// Last change.
    pub updated_at_ms: i64,
    /// Token totals.
    pub usage: UsageTotals,
}

/// One turn attempt of a run (spec 09 §7.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptView {
    /// The turn.
    pub turn_no: u32,
    /// The attempt within the turn.
    pub attempt: u32,
    /// The provider that ran it.
    pub provider: ProviderId,
    /// Its outcome (spec 12 §4.4), `None` while it runs.
    pub outcome: Option<String>,
    /// Start time.
    pub started_at_ms: i64,
    /// End time.
    pub ended_at_ms: Option<i64>,
    /// The row's `change_seq` (spec 13 §9.5).
    pub version: u64,
}

/// The run's open `ask_user` question (spec 09 §7.3, spec 12 §8.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenQuestion {
    /// The question's `notification_id`, which `POST …/answer` takes.
    pub question_id: NotificationId,
    /// The question text.
    pub text: String,
    /// Suggested answers.
    pub options: Vec<String>,
    /// `untrusted` when the asking run was tainted (spec 09 §4.5).
    pub trust: TrustLevel,
    /// When it was asked.
    pub asked_at_ms: i64,
    /// When it expires, if it does.
    pub deadline_ms: Option<i64>,
}

/// What a waiting run waits on: spec 13's `runs.wait_key` and `wait_deadline_ms` (spec 09 §7.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitView {
    /// The promise or timer name (`answer:{q}`, `approval:{id}`, `resume:{n}`, …).
    pub key: String,
    /// Its deadline, if it has one.
    pub deadline_ms: Option<i64>,
}

/// How urgent a notification is.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// For information.
    Info,
    /// Something went wrong.
    Warning,
    /// The owner must act.
    ActionRequired,
}

/// Whether the owner has seen a notification.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadState {
    /// Not seen yet.
    Unread,
    /// Seen.
    Read,
    /// Dismissed.
    Dismissed,
}

/// The state of a question notification.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseState {
    /// Waits for an answer.
    Open,
    /// Answered.
    Answered,
    /// Its deadline passed.
    Expired,
    /// Closed by a cancel or the run's end.
    Cancelled,
}

/// One notification (spec 09 §7.3). Text of an `untrusted` row is shown under the fixed label of spec 09 §4.5.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationView {
    /// The notification.
    pub notification_id: NotificationId,
    /// Its run, if any.
    pub run_id: Option<RunId>,
    /// Spec 13's notification kind (`question`, `notice`, …); clients show unknown kinds generically.
    pub kind: String,
    /// Urgency.
    pub severity: Severity,
    /// Title.
    pub title: String,
    /// Body.
    pub body: String,
    /// `owner`, `daemon` or `untrusted` (spec 12 §8.1).
    pub trust: TrustLevel,
    /// The run's taint when the row was written.
    #[serde(with = "taint_names")]
    pub source_taint: TaintSet,
    /// Read state.
    pub read_state: ReadState,
    /// For questions: open, answered, expired or cancelled.
    pub response_state: Option<ResponseState>,
    /// Creation time.
    pub created_at_ms: i64,
}

/// How an artifact's content is treated (spec 13 `artifacts.sensitivity`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactSensitivity {
    /// Daemon-made or trusted content.
    Normal,
    /// Untrusted content, wrapped when read.
    Untrusted,
    /// May carry a secret; never shown inline.
    SecretBearing,
}

/// The metadata of one artifact (spec 13 `artifacts` columns); content is never served inline (spec 09 §4.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactMeta {
    /// The artifact.
    pub artifact_id: ArtifactId,
    /// Its run.
    pub run_id: Option<RunId>,
    /// The call it came from.
    pub call_id: Option<CallId>,
    /// Media type without parameters.
    pub mime: String,
    /// Size in bytes.
    pub size_bytes: u64,
    /// SHA-256 of the content.
    pub sha256: Sha256Digest,
    /// How it is treated.
    pub sensitivity: ArtifactSensitivity,
    /// The taint its content carries.
    #[serde(with = "taint_names")]
    pub taint: TaintSet,
    /// `"<tool>.<field>"`, if any.
    pub label: Option<String>,
    /// Creation time.
    pub created_at_ms: i64,
    /// Expiry, if any.
    pub expires_at_ms: Option<i64>,
}

/// `GET /api/v1/runs/{run_id}` (spec 09 §7.3): the summary plus attempts, the open question, the wait, the
/// newest notifications and the artifacts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunDetail {
    /// The summary fields.
    #[serde(flatten)]
    pub summary: RunSummary,
    /// Turn attempts in order.
    pub attempts: Vec<AttemptView>,
    /// The open question, if the run waits on one.
    pub open_question: Option<OpenQuestion>,
    /// What the run waits on; `None` when it waits on nothing.
    pub wait: Option<WaitView>,
    /// The run's notifications, newest first, at most [`RUN_DETAIL_NOTIFICATIONS`].
    pub notifications: Vec<NotificationView>,
    /// The run's trace id (32 hex), if one was recorded.
    pub trace_id: Option<String>,
    /// The largest transcript `seq`.
    pub last_seq: u64,
    /// The run's artifacts.
    pub artifacts: Vec<ArtifactMeta>,
}

impl RunDetail {
    /// Orders [`Self::notifications`] newest first (time, then id) and keeps the newest
    /// [`RUN_DETAIL_NOTIFICATIONS`], as the API promises whatever order the service used.
    pub fn normalise_notifications(&mut self) {
        self.notifications.sort_by(|a, b| {
            (b.created_at_ms, b.notification_id).cmp(&(a.created_at_ms, a.notification_id))
        });
        self.notifications.truncate(RUN_DETAIL_NOTIFICATIONS);
    }
}

/// One transcript row (spec 09 §7.3; `kind` values are spec 12's, shown generically when unknown).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptEvent {
    /// `messages.seq`.
    pub seq: u64,
    /// The turn, `None` for run-level rows.
    pub turn_no: Option<u32>,
    /// The attempt, `None` for run-level rows.
    pub attempt: Option<u32>,
    /// The message kind.
    pub kind: String,
    /// Its trust.
    pub trust: TrustLevel,
    /// The rendered, already scrubbed text.
    pub text: Option<String>,
    /// The call it belongs to.
    pub call_id: Option<CallId>,
    /// The approval it belongs to.
    pub approval_id: Option<ApprovalId>,
    /// An artifact holding the rest.
    pub artifact_id: Option<ArtifactId>,
    /// `true` when `text` was cut.
    pub truncated: bool,
    /// Creation time.
    pub created_at_ms: i64,
}

/// `GET /api/v1/runs/{run_id}/transcript`: `{"items": [...], "next_after_seq": n}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptPage {
    /// Rows with `seq` greater than the request's `after_seq`.
    pub items: Vec<TranscriptEvent>,
    /// The `after_seq` of the next request: the last row's `seq`, or the request's when no row came back.
    pub next_after_seq: u64,
}

/// A ledger state (spec 12 §5.1).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallState {
    Requested,
    Denied,
    PendingApproval,
    Allowed,
    Approved,
    Executing,
    Done,
    Failed,
    Indeterminate,
    Rejected,
    Expired,
    Cancelled,
}

/// The owner's verdict on an `indeterminate` call (spec 12 §5).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationVerdict {
    /// The effect happened.
    Happened,
    /// It did not.
    DidNotHappen,
}

/// An owner annotation on a call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerAnnotationView {
    /// The verdict.
    pub verdict: AnnotationVerdict,
    /// A note.
    pub note: Option<String>,
    /// When it was written.
    pub at_ms: i64,
}

/// One ledger row (spec 09 §7.3). `deny_source` and `fail_kind` carry spec 13's values unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallView {
    /// The call.
    pub call_id: CallId,
    /// Its turn.
    pub turn_no: u32,
    /// Its attempt.
    pub attempt: u32,
    /// The tool name.
    pub tool: String,
    /// The tool class.
    pub class: ToolClass,
    /// The ledger state.
    pub state: CallState,
    /// Who denied it.
    pub deny_source: Option<String>,
    /// Why it failed.
    pub fail_kind: Option<String>,
    /// The call digest.
    pub call_digest: Sha256Digest,
    /// The bound resource (an origin), if any.
    pub resource: Option<String>,
    /// The scrubbed result summary (≤ 2,000 characters).
    pub result_summary: Option<String>,
    /// The artifact with the full result.
    pub artifact_id: Option<ArtifactId>,
    /// The owner's annotation.
    pub owner_annotation: Option<OwnerAnnotationView>,
    /// When it was requested.
    pub requested_at_ms: i64,
    /// When it ended.
    pub finished_at_ms: Option<i64>,
    /// The row's `change_seq`.
    pub version: u64,
}

/// Usage of one turn attempt (spec 09 §7.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TurnUsage {
    /// The turn.
    pub turn_no: u32,
    /// The attempt.
    pub attempt: u32,
    /// The provider.
    pub provider: ProviderId,
    /// The model, if known.
    pub model: Option<String>,
    /// All input tokens.
    pub input_tokens: Option<u64>,
    /// Cached input tokens.
    pub cached_input_tokens: Option<u64>,
    /// Output tokens.
    pub output_tokens: Option<u64>,
    /// Reasoning tokens.
    pub reasoning_tokens: Option<u64>,
    /// Where the numbers came from.
    pub source: UsageSource,
    /// Attempt latency, when it ended.
    pub latency_ms: Option<u64>,
    /// `true` when the attempt compacted the context.
    pub compacted: bool,
    /// List-price estimate in US dollars.
    pub cost_estimate_usd: Option<f64>,
    /// The attempt row's `change_seq`.
    pub version: u64,
}

/// `GET /api/v1/runs/{run_id}/usage`: `{"turns": [TurnUsage], "totals": UsageTotals}`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunUsage {
    /// Per attempt.
    pub turns: Vec<TurnUsage>,
    /// For the run.
    pub totals: UsageTotals,
}

/// `POST /api/v1/runs` body (spec 09 §7.2). Unknown keys are refused.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRun {
    /// The task text.
    pub prompt: String,
    /// The provider to use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderId>,
    /// A skill name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    /// The run this one continues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continue_run_id: Option<RunId>,
    /// A title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Origins the owner trusts for this task (`https://…`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_origins: Option<Vec<String>>,
}

/// `POST /api/v1/runs/{run_id}/cancel` body; an empty body means the defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelRequest {
    /// Why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Also cancel the schedules the run owns (spec 12 §16 step 5).
    #[serde(default)]
    pub with_schedules: bool,
}

/// `POST /api/v1/runs/{run_id}/answer` body (spec 09 §7.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerRequest {
    /// The open question's `notification_id` (`RunDetail.open_question.question_id`).
    pub question_id: NotificationId,
    /// The answer.
    pub text: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn id<T: From<uuid::Uuid>>(n: u128) -> T {
        T::from(uuid::Uuid::from_u128(n))
    }

    fn summary() -> RunSummary {
        RunSummary {
            run_id: id(1),
            title: "t".into(),
            status: RunStatus::WaitingUser,
            origin: TriggerOrigin::Interactive,
            skill: None,
            providers_used: vec![ProviderId::claude()],
            taint: TaintSet::WEB,
            pending_approvals: 0,
            created_at_ms: 1,
            updated_at_ms: 2,
            usage: UsageTotals::default(),
        }
    }

    fn note(n: u128, at: i64) -> NotificationView {
        NotificationView {
            notification_id: id(n),
            run_id: Some(id(1)),
            kind: "notice".into(),
            severity: Severity::Info,
            title: "n".into(),
            body: "b".into(),
            trust: TrustLevel::Untrusted,
            source_taint: TaintSet::WEB,
            read_state: ReadState::Unread,
            response_state: None,
            created_at_ms: at,
        }
    }

    #[test]
    fn run_detail_shape_is_flat() {
        let detail = RunDetail {
            summary: summary(),
            attempts: vec![],
            open_question: None,
            wait: Some(WaitView {
                key: "resume:3".into(),
                deadline_ms: None,
            }),
            notifications: vec![note(9, 5)],
            trace_id: None,
            last_seq: 4,
            artifacts: vec![],
        };
        let v = serde_json::to_value(&detail).unwrap();
        assert_eq!(v["status"], "waiting_user");
        assert_eq!(v["origin"], "interactive");
        assert_eq!(v["taint"], json!(["web"]));
        assert_eq!(v["wait"], json!({"key": "resume:3", "deadline_ms": null}));
        assert_eq!(v["notifications"][0]["trust"], "untrusted");
        assert_eq!(v["notifications"][0]["source_taint"], json!(["web"]));
        assert_eq!(v["usage"]["source"], "unavailable");
        let back: RunDetail = serde_json::from_value(v).unwrap();
        assert_eq!(back, detail);
    }

    #[test]
    fn requests_refuse_unknown_keys_and_default_cleanly() {
        assert!(serde_json::from_value::<CreateRun>(json!({"prompt": "x", "pins": []})).is_err());
        let c: CreateRun = serde_json::from_value(json!({"prompt": "x"})).unwrap();
        assert_eq!(serde_json::to_value(&c).unwrap(), json!({"prompt": "x"}));
        let cancel: CancelRequest = serde_json::from_value(json!({})).unwrap();
        assert_eq!(cancel, CancelRequest::default());
        assert!(serde_json::from_value::<AnswerRequest>(json!({"text": "x"})).is_err());
        assert!(RunStatus::ALL.iter().filter(|s| s.is_terminal()).count() == 3);
        for st in RunStatus::ALL {
            assert_eq!(serde_json::to_value(st).unwrap(), st.as_str());
            assert_eq!(st.as_str().parse::<RunStatus>(), Ok(st));
        }
        assert_eq!("done".parse::<RunStatus>(), Err(UnknownRunStatus));
    }
}
