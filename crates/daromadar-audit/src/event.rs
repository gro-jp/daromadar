//! The audit event model (spec 08 §3.2, §3.4): [`NewAuditEvent`], [`AuditEvent`], [`EVENT_TYPES`].

use daromadar_types::{ActorId, RunId, WorkspaceId};
use serde::{Deserialize, Serialize};

use crate::payloads::*;
use crate::{AuditError, payload};

/// The one draft type for audit events (spec 08 §3.4). Every `ControlStore` method (spec 13 `Emit.audit`), spec
/// 12's runtime and every other emitter use it.
#[derive(Clone, Debug, PartialEq)]
pub struct NewAuditEvent {
    pub event: AuditEvent,
    pub run_id: Option<RunId>,
    /// The owner actor, or the workspace's daemon actor for daemon-originated events (spec 08 §3.1).
    pub actor_id: Option<ActorId>,
}

/// Which chains an append goes to (spec 08 §3.2).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum AuditTarget {
    /// The chain of one workspace (scope `ws`).
    Workspace(WorkspaceId),
    /// Every workspace chain, one copy each, in one transaction (scope `sys`).
    AllWorkspaces,
}

/// Where an event type is appended (spec 08 §3.2).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// The run's or object's workspace chain.
    Ws,
    /// Every workspace chain (daemon-wide events).
    Sys,
}

impl Scope {
    /// `ws` or `sys`, as spec 08 §4 writes it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Scope::Ws => "ws",
            Scope::Sys => "sys",
        }
    }
}

/// When an event is appended relative to the change it records (spec 08 §3.2).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum WriteClass {
    /// In the same transaction as the state change.
    Tx,
    /// A standalone append that commits before the action proceeds; on failure the action is denied.
    Before,
    /// Best effort after the fact, through the bounded `after` queue.
    After,
}

impl WriteClass {
    /// `tx`, `before` or `after`, as spec 08 §4 writes it.
    pub const fn as_str(self) -> &'static str {
        match self {
            WriteClass::Tx => "tx",
            WriteClass::Before => "before",
            WriteClass::After => "after",
        }
    }
}

/// The payload version of every event type in v1 (spec 08 §3.4).
pub const PAYLOAD_VERSION_V1: u16 = 1;

macro_rules! audit_events {
    ($( $(#[$vmeta:meta])* $variant:ident => $event_type:literal, $scope:ident, $class:ident; )+) => {
        /// One audit event with its typed payload (spec 08 §3.4, §4).
        ///
        /// Each variant is named by the CamelCase of its `event_type` without dots and wraps the payload struct of
        /// the same name. Only the event types that M2 emits have a variant ([`TYPED_EVENT_TYPES`]); a variant lands
        /// with the first emitter of its event, and [`EVENT_TYPES`] lists every §4 row already. The serde form
        /// (`{"type": <event_type>, "payload": {…}}`) is for fixtures only: the stored JSON is
        /// [`AuditEvent::payload_json`].
        #[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
        #[serde(tag = "type", content = "payload")]
        #[non_exhaustive]
        pub enum AuditEvent {
            $( $(#[$vmeta])* #[serde(rename = $event_type)] $variant($variant), )+
        }

        /// The event types that have a typed [`AuditEvent`] variant, in declaration order (spec 08 §4 order).
        pub const TYPED_EVENT_TYPES: &[&str] = &[$($event_type),+];

        impl AuditEvent {
            /// The `event_type` string (spec 08 §4, column 1).
            pub fn event_type(&self) -> &'static str {
                match self {
                    $(AuditEvent::$variant(_) => $event_type,)+
                }
            }

            /// Where the event is appended (spec 08 §4, column 2).
            pub fn scope(&self) -> Scope {
                match self {
                    $(AuditEvent::$variant(_) => Scope::$scope,)+
                }
            }

            /// When the event is appended (spec 08 §4, column 2).
            pub fn write_class(&self) -> WriteClass {
                match self {
                    $(AuditEvent::$variant(_) => WriteClass::$class,)+
                }
            }

            fn checked_value(&self) -> Result<serde_json::Value, AuditError> {
                match self {
                    $(AuditEvent::$variant(p) => {
                        p.check()?;
                        serde_json::to_value(p).map_err(|_| AuditError::PayloadNotCanonical("unserialisable"))
                    })+
                }
            }

            fn check_rules(&self) -> Result<(), AuditError> {
                match self {
                    $(AuditEvent::$variant(p) => p.check(),)+
                }
            }
        }

        $(
            impl From<$variant> for AuditEvent {
                fn from(p: $variant) -> Self {
                    AuditEvent::$variant(p)
                }
            }
        )+
    };
}

audit_events! {
    // §4.1 Runs
    RunCreated => "run.created", Ws, Tx;
    RunStatusChanged => "run.status_changed", Ws, Tx;
    RunStatusRepaired => "run.status_repaired", Ws, Tx;
    RunFinished => "run.finished", Ws, Tx;
    // §4.2 Turn attempts and provider turns
    TurnStarted => "turn.started", Ws, Tx;
    TurnFinished => "turn.finished", Ws, Tx;
    TurnAbandoned => "turn.abandoned", Ws, Tx;
    ProviderLockdownViolation => "provider.lockdown_violation", Ws, Tx;
    ProviderAuxLockdownViolation => "provider.aux_lockdown_violation", Sys, After;
    // §4.3 Tool calls and questions
    ToolCallRequested => "tool_call.requested", Ws, Tx;
    ToolCallDenied => "tool_call.denied", Ws, Tx;
    ToolCallAllowed => "tool_call.allowed", Ws, Tx;
    ToolCallPendingApproval => "tool_call.pending_approval", Ws, Tx;
    ToolCallApproved => "tool_call.approved", Ws, Tx;
    ToolCallRejected => "tool_call.rejected", Ws, Tx;
    ToolCallExpired => "tool_call.expired", Ws, Tx;
    ToolCallCancelled => "tool_call.cancelled", Ws, Tx;
    ToolCallExecuting => "tool_call.executing", Ws, Tx;
    ToolCallDone => "tool_call.done", Ws, Tx;
    ToolCallFailed => "tool_call.failed", Ws, Tx;
    ToolCallIndeterminate => "tool_call.indeterminate", Ws, Tx;
    ToolCallAnnotated => "tool_call.annotated", Ws, Tx;
    QuestionAsked => "question.asked", Ws, Tx;
    QuestionAnswered => "question.answered", Ws, Tx;
    QuestionExpired => "question.expired", Ws, Tx;
    QuestionCancelled => "question.cancelled", Ws, Tx;
    // §4.4 Approvals, grants, budgets, policy
    ApprovalRequested => "approval.requested", Ws, Tx;
    ApprovalDecided => "approval.decided", Ws, Tx;
    ApprovalExpired => "approval.expired", Ws, Tx;
    ApprovalCancelled => "approval.cancelled", Ws, Tx;
    GrantCreated => "grant.created", Ws, Tx;
    GrantRevoked => "grant.revoked", Ws, Tx;
    GrantConsumed => "grant.consumed", Ws, Tx;
    BudgetReserved => "budget.reserved", Ws, Tx;
    BudgetReconciled => "budget.reconciled", Ws, Tx;
    BudgetBreakerOpen => "budget.breaker_open", Ws, Tx;
    BudgetBreakerReset => "budget.breaker_reset", Ws, Tx;
    ControlMacInvalid => "control.mac_invalid", Ws, After;
    PolicyActivated => "policy.activated", Ws, Tx;
    // §4.6 Providers
    ProviderLoginChanged => "provider.login_changed", Sys, Tx;
    ProviderTermsAcknowledged => "provider.terms_acknowledged", Sys, Tx;
    ProviderStatusChanged => "provider.status_changed", Sys, Tx;
    ProviderVersionChanged => "provider.version_changed", Sys, After;
    ProviderSelfTest => "provider.self_test", Sys, After;
    ProviderVersionCertified => "provider.version_certified", Sys, Tx;
    // §4.9 Redaction
    DataRedacted => "data.redacted", Ws, Tx;
    // §4.10 Console and API authentication
    ApiTokenIssued => "api.token_issued", Sys, Tx;
    AuthMacInvalid => "auth.mac_invalid", Sys, After;
    // §4.11 Daemon and audit's own events
    DaemonStarted => "daemon.started", Sys, After;
    DaemonStopped => "daemon.stopped", Sys, After;
    AuditChainCreated => "audit.chain_created", Ws, Tx;
    AuditCheckpointWritten => "audit.checkpoint_written", Ws, Tx;
    AuditCheckpointSigned => "audit.checkpoint_signed", Ws, Tx;
    AuditPayloadPurged => "audit.payload_purged", Ws, Tx;
    AuditHeadMismatch => "audit.head_mismatch", Ws, Tx;
}

impl AuditEvent {
    /// The payload version; 1 for every type in v1 (encoded as canon `U32`, spec 08 §5.2).
    pub fn payload_version(&self) -> u16 {
        PAYLOAD_VERSION_V1
    }

    /// The payload JSON object that is stored and hashed, with spec 08 §3.3 applied: U+0000 replaced (rule 3;
    /// `PayloadNotCanonical("nul key collision")` when two keys of one object become equal), tool arguments cut to
    /// 8 KiB with `args_truncated` set ([`ToolCallRequested::with_capped_args`], rule 4), the row's conditional
    /// rules, owner feedback capped at 1 KiB (rule 4), and no float at any depth (rule 1,
    /// `PayloadNotCanonical("float")`). The size limit of rule 5 depends on configuration: see
    /// [`payload::check_size`].
    pub fn payload_json(&self) -> Result<serde_json::Value, AuditError> {
        let mut value = match self {
            // The args cap runs before the row's rules, which check the stored form (spec 08 §3.3 rules 4 and 5).
            AuditEvent::ToolCallRequested(p) => {
                AuditEvent::ToolCallRequested(p.with_capped_args()?).checked_value()?
            }
            _ => self.checked_value()?,
        };
        payload::normalise(&mut value)?;
        payload::cap_text(&mut value);
        payload::validate(&value)?;
        Ok(value)
    }

    /// Rebuilds a typed event from its stored `event_type` and payload object and checks the payload rules and the
    /// row's conditional rules. Fails with `PayloadNotCanonical` for a payload that [`payload::validate`] rejects,
    /// an event type without a variant, a payload whose fields do not match
    /// the row (`deny_unknown_fields`), or a payload that breaks a rule. A purged payload (spec 08 §9.1, `"_purged":
    /// true`) is not a typed payload and fails here.
    pub fn from_payload(
        event_type: &str,
        payload: serde_json::Value,
    ) -> Result<AuditEvent, AuditError> {
        payload::validate(&payload)?;
        if !TYPED_EVENT_TYPES.contains(&event_type) {
            return Err(AuditError::PayloadNotCanonical(
                "event type has no typed variant",
            ));
        }
        let tagged = serde_json::json!({ "type": event_type, "payload": payload });
        let event: AuditEvent = serde_json::from_value(tagged).map_err(|_| {
            AuditError::PayloadNotCanonical("payload does not match its event type")
        })?;
        event.check_rules()?;
        Ok(event)
    }
}

/// Every `event_type` of spec 08 §4.1–§4.11, sorted by bytes (spec 08 §3.4). Complete from M2, also for the types
/// that have no typed variant yet, so spec 13's `audit_events` CHECK, the verifier's `UNKNOWN_EVENT_TYPE` check and
/// the catalogue tests work unchanged.
pub const EVENT_TYPES: &[&str] = &[
    "api.token_issued",
    "api.token_revoked",
    "approval.cancelled",
    "approval.decided",
    "approval.expired",
    "approval.requested",
    "audit.chain_created",
    "audit.checkpoint_sign_skipped",
    "audit.checkpoint_signed",
    "audit.checkpoint_written",
    "audit.head_mismatch",
    "audit.leak_purge_completed",
    "audit.payload_purged",
    "audit.restore_accepted",
    "audit.signing_key_pinned",
    "audit.verification_failed",
    "auth.mac_invalid",
    "budget.breaker_open",
    "budget.breaker_reset",
    "budget.reconciled",
    "budget.reserved",
    "console.login_failed",
    "console.login_succeeded",
    "console.logout",
    "console.password_changed",
    "console.reauth_failed",
    "console.reauth_succeeded",
    "console.session_revoked",
    "context.compacted",
    "control.mac_invalid",
    "control.mac_rekeyed",
    "daemon.started",
    "daemon.stopped",
    "data.redacted",
    "egress.denied",
    "egress.events_dropped",
    "egress.host_contacted",
    "grant.consumed",
    "grant.created",
    "grant.revoked",
    "memory.ended",
    "memory.expired",
    "memory.forget_proposed",
    "memory.forgotten",
    "memory.generation.activated",
    "memory.generation.created",
    "memory.generation.failed",
    "memory.predicate.registered",
    "memory.purged",
    "memory.quarantined",
    "memory.remembered",
    "memory.restored",
    "memory.review.approved",
    "memory.review.confirmed",
    "memory.review.edited",
    "memory.review.rejected",
    "memory.unchanged",
    "policy.activated",
    "provider.aux_lockdown_violation",
    "provider.failover",
    "provider.lockdown_violation",
    "provider.login_changed",
    "provider.self_test",
    "provider.status_changed",
    "provider.terms_acknowledged",
    "provider.version_certified",
    "provider.version_changed",
    "question.answered",
    "question.asked",
    "question.cancelled",
    "question.expired",
    "run.created",
    "run.finished",
    "run.status_changed",
    "run.status_repaired",
    "sandbox.volume_marked_trusted",
    "schedule.changed",
    "schedule.created",
    "session.resume_failed",
    "skill.enabled_changed",
    "skill.registered",
    "tool_call.allowed",
    "tool_call.annotated",
    "tool_call.approved",
    "tool_call.cancelled",
    "tool_call.denied",
    "tool_call.done",
    "tool_call.executing",
    "tool_call.expired",
    "tool_call.failed",
    "tool_call.indeterminate",
    "tool_call.pending_approval",
    "tool_call.rejected",
    "tool_call.requested",
    "turn.abandoned",
    "turn.finished",
    "turn.started",
    "vault.checkpoint_write_failed",
    "vault.created",
    "vault.imported",
    "vault.integrity_alarm",
    "vault.key_slots_changed",
    "vault.rekeyed",
    "vault.rollback_accepted",
    "vault.rollback_detected",
    "vault.sealed",
    "vault.secret_deleted",
    "vault.secret_possibly_exposed",
    "vault.secret_rotated",
    "vault.secret_used",
    "vault.secret_written",
    "vault.unseal_failed",
    "vault.unsealed",
    "vault.use_denied",
];

/// `true` when `s` matches spec 08 §3.1's `event_type` rule: `^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$` and at most
/// 64 bytes (the same rule as spec 13's `audit_events` CHECK).
pub fn is_valid_event_type(s: &str) -> bool {
    if s.is_empty() || s.len() > 64 {
        return false;
    }
    let mut segments = 0usize;
    for seg in s.split('.') {
        let mut bytes = seg.bytes();
        let first_ok = bytes.next().is_some_and(|b| b.is_ascii_lowercase());
        if !first_ok || !bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') {
            return false;
        }
        segments += 1;
    }
    segments >= 2
}
