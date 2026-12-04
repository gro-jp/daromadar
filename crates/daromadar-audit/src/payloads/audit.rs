//! Redaction (spec 08 §4.9), API tokens and authentication rows (§4.10), and the daemon's and the audit log's own
//! events (§4.11).
//!
//! Not yet typed, because no M2 code emits them: `audit.checkpoint_sign_skipped`, `audit.signing_key_pinned`,
//! `audit.leak_purge_completed`, `audit.restore_accepted` and `audit.verification_failed` (`m4-telemetry` and the
//! restore acceptance), and the console events and `api.token_revoked` (`m7-console`).

use daromadar_types::{ApiTokenId, PolicyVersionId, WorkspaceId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{MacFinding, PayloadRules, PurgeReason, rule};
use crate::{AuditError, HexDigest, HexKeyId};

code_enum! {
    /// The tables a redaction can touch (`data.redacted.table`). Never `memory_notes`: notes are purged whole and
    /// write `memory.purged`.
    pub enum RedactedTable {
        Messages => "messages",
        ToolCalls => "tool_calls",
        Notifications => "notifications",
        Artifacts => "artifacts",
    }
}

/// `data.redacted` (ws/tx, the redacted row; spec 13 `TranscriptStore::redact_message`, `LedgerStore::redact_call`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DataRedacted {
    pub table: RedactedTable,
    pub row_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    pub reason: PurgeReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_id: Option<Uuid>,
}

code_enum! {
    /// The values of spec 13's `api_tokens.kind` CHECK (`api.token_issued.kind`); `device` is reserved.
    pub enum ApiTokenKind {
        LocalCli => "local_cli",
        Device => "device",
    }
}

/// `api.token_issued` (sys/tx, `api_tokens` insert). Ids and codes only; the token itself never appears.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ApiTokenIssued {
    pub token_id: ApiTokenId,
    pub kind: ApiTokenKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

code_enum! {
    /// The authentication tables whose rows carry an `auth_mac` (`auth.mac_invalid.table`; spec 14 INV-22).
    pub enum AuthRowTable {
        ApiTokens => "api_tokens",
        ConsoleSessions => "console_sessions",
        ConsoleCredentials => "console_credentials",
    }
}

/// `auth.mac_invalid` (sys/after, from the authentication read that finds a row whose `auth_mac` does not verify).
/// Recorded once per row per daemon process.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AuthMacInvalid {
    pub table: AuthRowTable,
    pub row_id: Uuid,
    pub status: MacFinding,
}

/// `daemon.started` (sys/after).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DaemonStarted {
    pub daromadar_version: String,
    pub config_digest: HexDigest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_version_id: Option<PolicyVersionId>,
}

code_enum! {
    /// Why the daemon stopped (`daemon.stopped.reason`).
    pub enum DaemonStopReason {
        Sigterm => "sigterm",
        Sigint => "sigint",
        Fatal => "fatal",
    }
}

/// `daemon.stopped` (sys/after).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DaemonStopped {
    pub reason: DaemonStopReason,
}

/// The chain format of `audit.chain_created` in v1.
pub const CHAIN_FORMAT_VERSION: u16 = 1;

/// `audit.chain_created` (ws/tx, seq 1, `audit_chains` insert).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AuditChainCreated {
    pub chain_id: Uuid,
    pub workspace_id: WorkspaceId,
    /// Always [`CHAIN_FORMAT_VERSION`].
    pub format_version: u16,
}

impl PayloadRules for AuditChainCreated {
    fn check(&self) -> Result<(), AuditError> {
        rule(
            self.format_version == CHAIN_FORMAT_VERSION,
            "audit.chain_created: format_version is 1",
        )
    }
}

/// `audit.checkpoint_written` (ws/tx, `audit_checkpoints` insert). Until `m4-telemetry` every checkpoint is
/// written unsigned (spec 08 §7).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AuditCheckpointWritten {
    pub checkpoint_no: u64,
    pub seq: u64,
    pub entry_hash: HexDigest,
    pub digest: HexDigest,
    pub signed: bool,
    /// Exactly when `signed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<HexKeyId>,
}

impl PayloadRules for AuditCheckpointWritten {
    fn check(&self) -> Result<(), AuditError> {
        rule(
            self.key_id.is_some() == self.signed,
            "audit.checkpoint_written: key_id exactly when signed",
        )
    }
}

code_enum! {
    /// Why a deferred signature was trusted (`audit.checkpoint_signed.basis`, spec 08 §7.5).
    pub enum SigningBasis {
        ProcessMemory => "process_memory",
        Clickhouse => "clickhouse",
        Mirror => "mirror",
    }
}

/// `audit.checkpoint_signed` (ws/tx, `audit_checkpoints` signature columns set; `AuditLog::set_checkpoint_signature`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AuditCheckpointSigned {
    pub checkpoint_no: u64,
    pub key_id: HexKeyId,
    pub deferred_ms: u64,
    pub basis: SigningBasis,
}

/// `audit.payload_purged` (ws/tx, `audit_payloads` redaction; `AuditLog::purge_payload`, spec 08 §9.1).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AuditPayloadPurged {
    pub target_seq: u64,
    /// The original `audit_events.payload_hash`.
    pub target_payload_hash: HexDigest,
    /// The seq of the previous `audit.payload_purged` of the same `target_seq`; absent on the first purge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_purge_seq: Option<u64>,
    /// `payload_hash(event_type, payload_version, redacted)` of the target entry.
    pub redacted_payload_hash: HexDigest,
    pub reason: PurgeReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_id: Option<Uuid>,
}

impl PayloadRules for AuditPayloadPurged {
    fn check(&self) -> Result<(), AuditError> {
        rule(
            self.prior_purge_seq.is_none_or(|p| p > self.target_seq),
            "audit.payload_purged: prior_purge_seq is after target_seq",
        )
    }
}

/// `audit.head_mismatch` (ws/tx, spec 08 §6.4). A detection has `expected_* ≠ found_*` and the daemon actor in the
/// header; the acknowledgement (from `m4-telemetry`) has `expected_* = found_*` and the owner.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AuditHeadMismatch {
    pub expected_seq: u64,
    pub expected_hash: HexDigest,
    pub found_seq: u64,
    pub found_hash: HexDigest,
}

impl AuditHeadMismatch {
    /// `true` for a detection, `false` for an acknowledgement (spec 08 §4.11).
    pub fn is_detection(&self) -> bool {
        (self.expected_seq, self.expected_hash) != (self.found_seq, self.found_hash)
    }
}

no_conditional_rules!(
    DataRedacted,
    ApiTokenIssued,
    AuthMacInvalid,
    DaemonStarted,
    DaemonStopped,
    AuditCheckpointSigned,
    AuditHeadMismatch,
);
