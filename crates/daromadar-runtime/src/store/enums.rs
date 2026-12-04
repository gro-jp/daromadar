//! Every text enum of the M2 `daromadar` tables (spec 13 §2: `text` + `CHECK` → a Rust enum with `as_str` /
//! `FromStr`), apart from the ledger's own ([`crate::ledger`]) and those other crates own (`TrustLevel`,
//! `ToolClass`, `TriggerOrigin`, `UsageSource` in `daromadar-types`; `ApprovalKind`, `ApprovalState` in
//! `daromadar-policy`). `NAMES` of each enum is what spec 13's `schema_enum_drift` test compares with the `CHECK`.

string_enum! {
    /// `runs.status` (spec 12 §3.1).
    pub enum RunStatus {
        /// Created, not yet claimed.
        Queued => "queued",
        /// Inside a workflow step.
        Running => "running",
        /// Awaiting `approval:{id}`.
        WaitingApproval => "waiting_approval",
        /// Awaiting `answer:{q}`, `provider:{n}` or `resume:{n}`.
        WaitingUser => "waiting_user",
        /// Sleeping until `quota:{n}`.
        WaitingQuota => "waiting_quota",
        /// Awaiting an `unseal:*` promise.
        WaitingUnseal => "waiting_unseal",
        /// Sleeping on `backoff:{n}`.
        Sleeping => "sleeping",
        /// The workflow returned (terminal).
        Completed => "completed",
        /// The workflow failed; `runs.fail_kind` says why (terminal).
        Failed => "failed",
        /// The owner cancelled the run (terminal).
        Cancelled => "cancelled",
    }
}

impl RunStatus {
    /// `true` for completed, failed and cancelled.
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled
        )
    }

    /// `true` for the statuses that store a [`WaitRef`](crate::store::WaitRef): the four `waiting_*` and `sleeping`
    /// (spec 13's `runs` `CHECK`: `wait_key` is set exactly then).
    pub const fn is_waiting(self) -> bool {
        matches!(
            self,
            RunStatus::WaitingApproval
                | RunStatus::WaitingUser
                | RunStatus::WaitingQuota
                | RunStatus::WaitingUnseal
                | RunStatus::Sleeping
        )
    }
}

string_enum! {
    /// `runs.fail_kind`: why a run failed (spec 12 §20). A separate type from the call's
    /// [`CallFailKind`](crate::ledger::CallFailKind).
    pub enum FailKind {
        /// `max_turns_per_run` reached.
        MaxTurns => "max_turns",
        /// A hard budget is exhausted.
        BudgetExhausted => "budget_exhausted",
        /// A turn-start budget approval was rejected or expired.
        BudgetDenied => "budget_denied",
        /// No provider can take the turn.
        NoEligibleProvider => "no_eligible_provider",
        /// The context does not fit even after compaction.
        ContextOverflow => "context_overflow",
        /// The vendor refused (spec 12 §4.4 rule 2).
        Refused => "refused",
        /// The pinned skill is gone.
        SkillMissing => "skill_missing",
        /// A control row failed its MAC or content check (spec 12 §17.6).
        IntegrityCheckFailed => "integrity_check_failed",
        /// The zaamin run is terminal or gone while the daromadar run was not (spec 12 §10.3).
        EngineTerminal => "engine_terminal",
        /// An unexpected error.
        Internal => "internal",
    }
}

string_enum! {
    /// `runs.blocked_reason` (spec 12 §3.1).
    pub enum BlockedReason {
        /// The run's workflow version is not registered.
        VersionMissing => "version_missing",
    }
}

string_enum! {
    /// `turns.state` (spec 12 §4.1, spec 13 §7.2).
    pub enum AttemptState {
        /// `begin_turn` committed; the token is accepted from here on.
        Starting => "starting",
        /// The provider process was spawned.
        Running => "running",
        /// An approval, a question or a sealed vault paused the attempt.
        Paused => "paused",
        /// `end_turn` committed (terminal).
        Finished => "finished",
        /// Recovery abandoned the attempt (terminal).
        Abandoned => "abandoned",
    }
}

impl AttemptState {
    /// `true` for starting, running and paused: the states whose token is accepted (spec 13 §8).
    pub const fn is_open(self) -> bool {
        matches!(
            self,
            AttemptState::Starting | AttemptState::Running | AttemptState::Paused
        )
    }

    /// Spec 13 §7.2's table (`turn_state_ok` in SQL): starting → running | paused | finished | abandoned; running →
    /// paused | finished | abandoned; paused → finished | abandoned. A paused attempt never returns to running.
    pub const fn can_transition(from: AttemptState, to: AttemptState) -> bool {
        use AttemptState::*;
        matches!(
            (from, to),
            (Starting, Running | Paused | Finished | Abandoned)
                | (Running, Paused | Finished | Abandoned)
                | (Paused, Finished | Abandoned)
        )
    }
}

string_enum! {
    /// `turns.pause_reason`; the first reason wins (spec 12 §4.1).
    pub enum PauseReason {
        /// A call waits for the owner's approval.
        Approval => "approval",
        /// `ask_user` asked the owner.
        UserQuestion => "user_question",
        /// A call needed the vault while it was sealed.
        VaultSealed => "vault_sealed",
    }
}

string_enum! {
    /// `turns.outcome` and spec 08's `turn.finished.end` (spec 12 §4.1): the turn outcome without payloads, plus
    /// `NotStarted` for an attempt whose budget reservation was rejected before the spawn.
    pub enum AttemptOutcome {
        /// The model finished its turn.
        Completed => "completed",
        /// Calls wait for approval.
        PausedForApproval => "paused_for_approval",
        /// A question waits for the owner.
        AskedUser => "asked_user",
        /// The provider's quota is exhausted.
        QuotaExhausted => "quota_exhausted",
        /// The provider failed (spec 05 class in `outcome_detail`).
        ProviderError => "provider_error",
        /// The turn was interrupted.
        Interrupted => "interrupted",
        /// The reservation was rejected; nothing was spawned.
        NotStarted => "not_started",
    }
}

string_enum! {
    /// `turns.session_mode` (spec 12 §13): every attempt replays until vendor-session resume arrives (M2b).
    pub enum SessionMode {
        /// Continue the vendor session.
        Resume => "resume",
        /// A fresh vendor session built from the transcript.
        Replay => "replay",
    }
}

string_enum! {
    /// `messages.kind` (spec 12 §12 owns the list).
    pub enum MessageKind {
        /// The owner's task text (authority-bearing).
        OwnerInput => "owner_input",
        /// An owner note posted while the run is active (from `m7-console`).
        OwnerNote => "owner_note",
        /// Block B5 of turn n: notices and receipts as references.
        TurnInput => "turn_input",
        /// Model text, aggregated per vendor message.
        AssistantText => "assistant_text",
        /// An `ask_user` question.
        Question => "question",
        /// The owner's answer to a question.
        Answer => "answer",
        /// A compaction summary.
        Summary => "summary",
        /// A daemon notice (unseal, resume, quota or provider switch).
        Notice => "notice",
    }
}

string_enum! {
    /// `messages.role`, fixed per kind by spec 13's `CHECK`.
    pub enum MessageRole {
        /// The owner.
        Owner => "owner",
        /// The model.
        Assistant => "assistant",
        /// daromadar itself.
        Daemon => "daemon",
    }
}

impl MessageKind {
    /// The one role spec 13's `messages` `CHECK` allows for this kind.
    pub const fn role(self) -> MessageRole {
        match self {
            MessageKind::OwnerInput | MessageKind::OwnerNote | MessageKind::Answer => {
                MessageRole::Owner
            }
            MessageKind::AssistantText | MessageKind::Question => MessageRole::Assistant,
            MessageKind::TurnInput | MessageKind::Summary | MessageKind::Notice => {
                MessageRole::Daemon
            }
        }
    }
}

string_enum! {
    /// `tool_calls.origin`: the path a call came by (spec 13 §6.4).
    pub enum LedgerOrigin {
        /// A CLI provider's call through the MCP server.
        Mcp => "mcp",
        /// An `api:*` provider's in-process call (from `m6-router`).
        ApiProvider => "api_provider",
    }
}

string_enum! {
    /// `tool_calls.verdict` and the verdict of a [`PolicyStamp`](crate::store::PolicyStamp).
    pub enum VerdictKind {
        /// Allowed.
        Allow => "allow",
        /// Needs the owner's approval.
        Ask => "ask",
        /// Denied.
        Deny => "deny",
    }
}

impl From<&daromadar_policy::Verdict> for VerdictKind {
    fn from(v: &daromadar_policy::Verdict) -> Self {
        match v {
            daromadar_policy::Verdict::Allow => VerdictKind::Allow,
            daromadar_policy::Verdict::Ask(_) => VerdictKind::Ask,
            daromadar_policy::Verdict::Deny(_) => VerdictKind::Deny,
        }
    }
}

string_enum! {
    /// `tool_calls.executing_from`: the state the `executing` marker left (in-turn or `exec:{id}`).
    pub enum ExecutingFrom {
        /// The dispatcher or the inline path committed the marker.
        Allowed => "allowed",
        /// `exec:{id}` committed it after the turn.
        Approved => "approved",
    }
}

string_enum! {
    /// `approvals.decision`: the owner's decision without its feedback (spec 07 `Decision`).
    pub enum DecisionKind {
        /// Allow this one call.
        AllowOnce => "allow_once",
        /// Allow matching calls for the rest of the run (from `m4-policy`).
        AllowForRun => "allow_for_run",
        /// A permanent scoped grant (from `m4-policy`).
        AlwaysAllowScoped => "always_allow_scoped",
        /// Deny, with optional feedback.
        Deny => "deny",
    }
}

impl From<&daromadar_policy::Decision> for DecisionKind {
    fn from(d: &daromadar_policy::Decision) -> Self {
        match d {
            daromadar_policy::Decision::AllowOnce => DecisionKind::AllowOnce,
            daromadar_policy::Decision::AllowForRun => DecisionKind::AllowForRun,
            daromadar_policy::Decision::AlwaysAllowScoped => DecisionKind::AlwaysAllowScoped,
            daromadar_policy::Decision::Deny { .. } => DecisionKind::Deny,
        }
    }
}

impl DecisionKind {
    /// `true` for the three Allow* decisions, which need a control MAC (spec 13 §6.10).
    pub const fn is_allow(self) -> bool {
        !matches!(self, DecisionKind::Deny)
    }
}

string_enum! {
    /// `approvals.decided_via` and spec 08's `via` (spec 12 §7.3 `OwnerCaller`).
    pub enum DecidedVia {
        /// The web console.
        Console => "console",
        /// The `daromadar` CLI through the local API token.
        Cli => "cli",
        /// Another `/api/v1` client.
        Api => "api",
    }
}

string_enum! {
    /// `notifications.kind` (spec 13 §6.5; spec 12 §17.2).
    pub enum NotificationKind {
        /// An approval waits for the owner.
        ApprovalRequested => "approval_requested",
        /// An `ask_user` question.
        Question => "question",
        /// A `notify_user` message.
        NotifyUser => "notify_user",
        /// A run completed.
        RunCompleted => "run_completed",
        /// A run failed.
        RunFailed => "run_failed",
        /// A run was cancelled.
        RunCancelled => "run_cancelled",
        /// A run waits for a quota reset.
        RunWaitingQuota => "run_waiting_quota",
        /// A run waits for the vault to be unsealed.
        RunWaitingUnseal => "run_waiting_unseal",
        /// An `Effect` call's outcome is unknown.
        CallIndeterminate => "call_indeterminate",
        /// A schedule tick was skipped.
        ScheduleTickSkipped => "schedule_tick_skipped",
        /// The consecutive-error breaker tripped; the run waits for `runs resume`.
        BreakerOpen => "breaker_open",
        /// A provider broke its tool lockdown.
        ProviderLockdownFailed => "provider_lockdown_failed",
        /// A provider needs the owner to log in again.
        ProviderAuthRequired => "provider_auth_required",
        /// A provider is degraded.
        ProviderDegraded => "provider_degraded",
        /// A provider version was certified.
        ProviderCertified => "provider_certified",
        /// Memory items wait for review (from `m4-memory`).
        MemoryReview => "memory_review",
        /// A control MAC or skill content check failed.
        AuditAlert => "audit_alert",
    }
}

string_enum! {
    /// `notifications.severity`.
    pub enum Severity {
        /// For information.
        Info => "info",
        /// Worth a look.
        Warning => "warning",
        /// The owner must act.
        ActionRequired => "action_required",
    }
}

string_enum! {
    /// `notifications.trust`: the INV-12 label (spec 12 §8.1). `untrusted` exactly when `source_taint` is non-zero.
    pub enum NotificationTrust {
        /// Written by the owner's own surfaces.
        Owner => "owner",
        /// Written by daromadar from a clean run.
        Daemon => "daemon",
        /// From a run that read untrusted content.
        Untrusted => "untrusted",
    }
}

string_enum! {
    /// `notifications.read_state`.
    pub enum ReadState {
        /// Not read yet.
        Unread => "unread",
        /// Read.
        Read => "read",
        /// Dismissed.
        Dismissed => "dismissed",
    }
}

string_enum! {
    /// `notifications.response_state` of a question (spec 13 §7.3).
    pub enum ResponseState {
        /// Waiting for the owner.
        Open => "open",
        /// Answered.
        Answered => "answered",
        /// The deadline passed.
        Expired => "expired",
        /// The run was cancelled or ended failed.
        Cancelled => "cancelled",
    }
}

string_enum! {
    /// `artifacts.sensitivity` (spec 16 §9.8).
    pub enum ArtifactSensitivity {
        /// Ordinary content.
        Normal => "normal",
        /// Content from an untrusted source.
        Untrusted => "untrusted",
        /// Content that may carry a secret.
        SecretBearing => "secret_bearing",
    }
}

string_enum! {
    /// `actors.kind`.
    pub enum ActorKind {
        /// A person (the owner in v1).
        Human => "human",
        /// The workspace's daemon actor.
        Daemon => "daemon",
    }
}

string_enum! {
    /// `actors.role` (admin, operator and viewer are reserved in v1).
    pub enum ActorRole {
        /// The workspace owner: the only principal that decides approvals (INV-08).
        Owner => "owner",
        /// Reserved.
        Admin => "admin",
        /// Reserved.
        Operator => "operator",
        /// Reserved.
        Viewer => "viewer",
        /// The daemon actor.
        Daemon => "daemon",
    }
}

string_enum! {
    /// `console_credentials.kind`.
    pub enum CredentialKind {
        /// An Argon2id password hash.
        Password => "password",
    }
}

string_enum! {
    /// `api_tokens.kind` (`device` is reserved, spec 09 §3.8).
    pub enum ApiTokenKind {
        /// The CLI's `<data>/local-api.token` (at most one live per workspace).
        LocalCli => "local_cli",
        /// Reserved.
        Device => "device",
    }
}

string_enum! {
    /// The owner's annotation of an `indeterminate` call (`tool_calls.owner_annotation.verdict`, spec 12 §5.2;
    /// spec 08 `tool_call.annotated.annotation`).
    pub enum AnnotationVerdict {
        /// The effect happened.
        Happened => "happened",
        /// The effect did not happen.
        DidNotHappen => "did_not_happen",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_enums_round_trip() {
        assert_string_enums!(
            RunStatus,
            FailKind,
            BlockedReason,
            AttemptState,
            PauseReason,
            AttemptOutcome,
            SessionMode,
            MessageKind,
            MessageRole,
            LedgerOrigin,
            VerdictKind,
            ExecutingFrom,
            DecisionKind,
            DecidedVia,
            NotificationKind,
            Severity,
            NotificationTrust,
            ReadState,
            ResponseState,
            ArtifactSensitivity,
            ActorKind,
            ActorRole,
            CredentialKind,
            ApiTokenKind,
            AnnotationVerdict,
        );
    }

    #[test]
    fn check_lists_of_spec_13() {
        assert_eq!(
            FailKind::NAMES,
            [
                "max_turns",
                "budget_exhausted",
                "budget_denied",
                "no_eligible_provider",
                "context_overflow",
                "refused",
                "skill_missing",
                "integrity_check_failed",
                "engine_terminal",
                "internal"
            ]
        );
        assert_eq!(NotificationKind::ALL.len(), 17);
        assert_eq!(RunStatus::ALL.len(), 10);
        assert_eq!(AttemptOutcome::ALL.len(), 7);
    }

    #[test]
    fn run_status_classes() {
        let terminal: Vec<_> = RunStatus::ALL
            .iter()
            .filter(|s| s.is_terminal())
            .map(|s| s.as_str())
            .collect();
        assert_eq!(terminal, ["completed", "failed", "cancelled"]);
        let waiting: Vec<_> = RunStatus::ALL
            .iter()
            .filter(|s| s.is_waiting())
            .map(|s| s.as_str())
            .collect();
        assert_eq!(
            waiting,
            [
                "waiting_approval",
                "waiting_user",
                "waiting_quota",
                "waiting_unseal",
                "sleeping"
            ]
        );
        assert!(!RunStatus::Queued.is_waiting() && !RunStatus::Running.is_terminal());
    }

    #[test]
    fn attempt_state_table_is_spec_13_section_7_2() {
        use AttemptState::*;
        let allowed = [
            (Starting, Running),
            (Starting, Paused),
            (Starting, Finished),
            (Starting, Abandoned),
            (Running, Paused),
            (Running, Finished),
            (Running, Abandoned),
            (Paused, Finished),
            (Paused, Abandoned),
        ];
        for &from in AttemptState::ALL {
            for &to in AttemptState::ALL {
                assert_eq!(
                    AttemptState::can_transition(from, to),
                    allowed.contains(&(from, to)),
                    "{from} -> {to}"
                );
            }
        }
        let open: Vec<_> = AttemptState::ALL
            .iter()
            .filter(|s| s.is_open())
            .map(|s| s.as_str())
            .collect();
        assert_eq!(open, ["starting", "running", "paused"]);
    }

    #[test]
    fn message_roles_follow_the_check() {
        let roles: Vec<_> = MessageKind::ALL
            .iter()
            .map(|k| (k.as_str(), k.role().as_str()))
            .collect();
        assert_eq!(
            roles,
            [
                ("owner_input", "owner"),
                ("owner_note", "owner"),
                ("turn_input", "daemon"),
                ("assistant_text", "assistant"),
                ("question", "assistant"),
                ("answer", "owner"),
                ("summary", "daemon"),
                ("notice", "daemon"),
            ]
        );
    }

    #[test]
    fn verdict_and_decision_conversions() {
        use daromadar_policy::{Decision, DenyReason, Verdict};
        assert_eq!(VerdictKind::from(&Verdict::Allow), VerdictKind::Allow);
        assert_eq!(VerdictKind::from(&Verdict::Ask(vec![])), VerdictKind::Ask);
        assert_eq!(
            VerdictKind::from(&Verdict::Deny(DenyReason::NoPermit)),
            VerdictKind::Deny
        );
        assert_eq!(
            DecisionKind::from(&Decision::AllowOnce),
            DecisionKind::AllowOnce
        );
        assert_eq!(
            DecisionKind::from(&Decision::AllowForRun),
            DecisionKind::AllowForRun
        );
        assert_eq!(
            DecisionKind::from(&Decision::AlwaysAllowScoped),
            DecisionKind::AlwaysAllowScoped
        );
        assert_eq!(
            DecisionKind::from(&Decision::Deny { feedback: None }),
            DecisionKind::Deny
        );
        let allow: Vec<_> = DecisionKind::ALL
            .iter()
            .filter(|d| d.is_allow())
            .map(|d| d.as_str())
            .collect();
        assert_eq!(
            allow,
            ["allow_once", "allow_for_run", "always_allow_scoped"]
        );
    }
}
