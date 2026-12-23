//! The control-row digests this crate signs and verifies (spec 13 §6.10, spec 12 §17.6, spec 14 INV-21).
//!
//! An approval decision with an Allow* decision carries `approvals.control_mac` = HMAC-SHA256 under `K_ctl` over the
//! row digest built here (`ControlMacKey::mac(ControlTable::Approvals, digest)`). The runtime computes the digest in
//! `ApprovalService::decide` from the decision it is about to store and passes the MAC in
//! [`DecideApproval::control_mac`](crate::store::DecideApproval); before `exec:{id}` (spec 12 §7.5 step 0) it rebuilds
//! the digest from the stored record ([`ApprovalDecisionFields::from_record`]) and verifies the stored MAC. The store
//! never computes it: it stores and returns the MAC unchanged (spec 13 §12).
//!
//! Field 11 is `settled_at_ms` as the runtime passed it in `DecideApproval.now`, never the store clock (spec 13
//! §6.10, §13), so the digest computed before the decision equals the one rebuilt from the row afterwards.
//!
//! The `daromadar.schedule.v1` and `daromadar.skill.v1` digests join this module with `m4-vault-wiring` and
//! `m4-runtime`, together with their stores (spec 13 §12 "By milestone").

use daromadar_policy::ApprovalKind;
use daromadar_types::canon::{self, CanonError, Encoder, Value};
use daromadar_types::{ActorId, ApprovalId, EpochMs, RunId, WorkspaceId};

use crate::store::enums::{DecidedVia, DecisionKind};
use crate::store::error::Sha256;
use crate::store::records::ApprovalRecord;

/// Canon domain of the approval-decision row digest (spec 13 §6.10, spec 00 §10.4).
pub const APPROVAL_DECISION_DOMAIN: &str = "daromadar.approval-decision.v1";

/// The MAC'd fields of a decided `approvals` row, in spec 13 §6.10's tag order.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ApprovalDecisionFields<'a> {
    /// Tag 1, `Uuid`.
    pub approval_id: ApprovalId,
    /// Tag 2, `Uuid`.
    pub workspace_id: WorkspaceId,
    /// Tag 3, `Uuid`.
    pub run_id: RunId,
    /// Tag 4, `Str`: `approvals.kind`.
    pub kind: ApprovalKind,
    /// Tag 5, `Digest`, omitted when `None` (kind `tool` has it).
    pub call_digest: Option<&'a Sha256>,
    /// Tag 6, `Str`, omitted when `None` (kind `egress` has it).
    pub egress_origin: Option<&'a str>,
    /// Tag 7, `U64`, omitted when `None` (kind `budget` has it).
    pub budget_threshold: Option<u64>,
    /// Tag 8, `Str`: `approvals.decision`.
    pub decision: DecisionKind,
    /// Tag 9, `Uuid`: the deciding owner.
    pub decided_by_actor_id: ActorId,
    /// Tag 10, `Str`: `approvals.decided_via`.
    pub decided_via: DecidedVia,
    /// Tag 11, `I64`: `approvals.settled_at_ms`, which is `DecideApproval.now`.
    pub settled_at_ms: EpochMs,
}

impl<'a> ApprovalDecisionFields<'a> {
    /// The fields of a stored row, for the verification of spec 12 §7.5 step 0; `None` for a row without a decision
    /// (pending, expired, cancelled), which carries no MAC (spec 13 §6.10).
    pub fn from_record(r: &'a ApprovalRecord) -> Option<Self> {
        Some(ApprovalDecisionFields {
            approval_id: r.approval_id,
            workspace_id: r.workspace_id,
            run_id: r.run_id,
            kind: r.kind,
            call_digest: r.call_digest.as_ref(),
            egress_origin: r.egress_origin.as_deref(),
            budget_threshold: r.budget_threshold,
            decision: r.decision?,
            decided_by_actor_id: r.decided_by_actor_id?,
            decided_via: r.decided_via?,
            settled_at_ms: r.settled_at_ms?,
        })
    }
}

/// The canon bytes that [`approval_decision_digest`] hashes (domain [`APPROVAL_DECISION_DOMAIN`]).
///
/// # Errors
///
/// [`CanonError::TooLarge`] when `egress_origin` would push the encoding past `canon::MAX_LEN`; a stored row
/// (whose `egress_origin` has at most about 300 characters) never does.
pub fn approval_decision_encoding(f: &ApprovalDecisionFields<'_>) -> Result<Vec<u8>, CanonError> {
    let mut e = Encoder::new(APPROVAL_DECISION_DOMAIN)?;
    e.field(1, Value::Uuid(f.approval_id.as_uuid()))?
        .field(2, Value::Uuid(f.workspace_id.as_uuid()))?
        .field(3, Value::Uuid(f.run_id.as_uuid()))?
        .field(4, Value::Str(f.kind.as_str()))?
        .opt_field(5, f.call_digest.map(Value::Digest))?
        .opt_field(6, f.egress_origin.map(Value::Str))?
        .opt_field(7, f.budget_threshold.map(Value::U64))?
        .field(8, Value::Str(f.decision.as_str()))?
        .field(9, Value::Uuid(f.decided_by_actor_id.as_uuid()))?
        .field(10, Value::Str(f.decided_via.as_str()))?
        .field(11, Value::I64(f.settled_at_ms))?;
    Ok(e.finish())
}

/// The `daromadar.approval-decision.v1` row digest: SHA-256 of [`approval_decision_encoding`]. The runtime MACs it
/// with `ControlMacKey::mac(ControlTable::Approvals, &digest)` and verifies a stored MAC against it.
///
/// # Errors
///
/// As [`approval_decision_encoding`].
pub fn approval_decision_digest(f: &ApprovalDecisionFields<'_>) -> Result<Sha256, CanonError> {
    approval_decision_encoding(f).map(|bytes| canon::sha256(&bytes))
}

#[cfg(test)]
mod tests {
    use daromadar_types::control_mac::{ControlMacKey, ControlTable, FakeControlMacKey, MacStatus};
    use daromadar_types::{CallId, PolicyVersionId, TurnId};
    use serde_json::json;
    use uuid::Uuid;

    use super::*;
    use daromadar_policy::ApprovalState;

    /// A hex vector file: `#` comment lines, one `# sha256 <hex>` line, then the canon bytes as hex.
    fn vector(name: &str) -> (Vec<u8>, Sha256) {
        let path = format!(
            "{}/testdata/control_mac/{name}.hex",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        let mut hex = String::new();
        let mut sha = None;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("# sha256 ") {
                sha = Some(decode(rest.trim()));
            } else if !line.starts_with('#') {
                hex.push_str(line.trim());
            }
        }
        let sha: Sha256 = sha.unwrap().try_into().unwrap();
        (decode(&hex), sha)
    }

    fn decode(hex: &str) -> Vec<u8> {
        let hex = hex.to_ascii_lowercase();
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    fn uuid(text: &str) -> Uuid {
        text.parse().unwrap()
    }

    fn counting(start: u8) -> Sha256 {
        std::array::from_fn(|i| start + u8::try_from(i).unwrap())
    }

    /// The fixed row of `testdata/control_mac/approval_decision.hex`.
    fn fixed(call_digest: &Sha256) -> ApprovalDecisionFields<'_> {
        ApprovalDecisionFields {
            approval_id: ApprovalId::from_uuid(uuid("0190f3a2-7b1c-7def-8000-0000000000c1")),
            workspace_id: WorkspaceId::from_uuid(uuid("0190f3a2-7b1c-7def-8000-0000000000a1")),
            run_id: RunId::from_uuid(uuid("0190f3a2-7b1c-7def-8000-0000000000d1")),
            kind: ApprovalKind::Tool,
            call_digest: Some(call_digest),
            egress_origin: None,
            budget_threshold: None,
            decision: DecisionKind::AllowOnce,
            decided_by_actor_id: ActorId::from_uuid(uuid("0190f3a2-7b1c-7def-8000-0000000000a2")),
            decided_via: DecidedVia::Cli,
            settled_at_ms: 1_767_225_660_000,
        }
    }

    /// Spec 13 Tests `control_row_digest_vectors`, approval-decision part: the canon bytes and the digest of one
    /// fixed row, byte-exact against a vector computed outside Rust.
    #[test]
    fn control_row_digest_vectors() {
        let digest = counting(0x40);
        let row = fixed(&digest);
        let (bytes, sha) = vector("approval_decision");
        assert_eq!(approval_decision_encoding(&row).unwrap(), bytes);
        assert_eq!(approval_decision_digest(&row).unwrap(), sha);
        assert_eq!(canon::sha256(&bytes), sha);
    }

    #[test]
    fn optional_fields_and_every_field_change_the_digest() {
        let digest = counting(0x40);
        let row = fixed(&digest);
        let base = approval_decision_digest(&row).unwrap();
        let decoded = canon::decode(&approval_decision_encoding(&row).unwrap()).unwrap();
        assert_eq!(decoded.domain, APPROVAL_DECISION_DOMAIN);
        assert!(decoded.field(5).is_some());
        assert_eq!(decoded.field(6), None);
        assert_eq!(decoded.field(7), None);
        let egress = ApprovalDecisionFields {
            kind: ApprovalKind::Egress,
            call_digest: None,
            egress_origin: Some("https://api.example.com:443"),
            decision: DecisionKind::AllowForRun,
            ..row
        };
        let decoded = canon::decode(&approval_decision_encoding(&egress).unwrap()).unwrap();
        assert_eq!(decoded.field(5), None);
        assert_eq!(decoded.field(6), Some(&b"https://api.example.com:443"[..]));
        let budget = ApprovalDecisionFields {
            kind: ApprovalKind::Budget,
            call_digest: None,
            budget_threshold: Some(200_000),
            ..row
        };
        let decoded = canon::decode(&approval_decision_encoding(&budget).unwrap()).unwrap();
        assert_eq!(decoded.field(7), Some(&200_000u64.to_be_bytes()[..]));
        let other_digest = counting(0x41);
        let changed = [
            ApprovalDecisionFields {
                approval_id: ApprovalId::from_uuid(Uuid::from_u128(9)),
                ..row
            },
            ApprovalDecisionFields {
                workspace_id: WorkspaceId::from_uuid(Uuid::from_u128(9)),
                ..row
            },
            ApprovalDecisionFields {
                run_id: RunId::from_uuid(Uuid::from_u128(9)),
                ..row
            },
            ApprovalDecisionFields {
                call_digest: Some(&other_digest),
                ..row
            },
            ApprovalDecisionFields {
                decision: DecisionKind::AlwaysAllowScoped,
                ..row
            },
            ApprovalDecisionFields {
                decided_by_actor_id: ActorId::from_uuid(Uuid::from_u128(9)),
                ..row
            },
            ApprovalDecisionFields {
                decided_via: DecidedVia::Console,
                ..row
            },
            ApprovalDecisionFields {
                settled_at_ms: row.settled_at_ms + 1,
                ..row
            },
            egress,
            budget,
        ];
        for c in changed {
            assert_ne!(approval_decision_digest(&c).unwrap(), base, "{c:?}");
        }
    }

    fn record(call_digest: Sha256) -> ApprovalRecord {
        ApprovalRecord {
            approval_id: ApprovalId::from_uuid(Uuid::from_u128(1)),
            workspace_id: WorkspaceId::from_uuid(Uuid::from_u128(2)),
            run_id: RunId::from_uuid(Uuid::from_u128(3)),
            kind: ApprovalKind::Tool,
            turn_id: Some(TurnId::from_uuid(Uuid::from_u128(4))),
            call_id: Some(CallId::from_uuid(Uuid::from_u128(5))),
            call_digest: Some(call_digest),
            egress_origin: None,
            egress_attempts: 1,
            budget_threshold: None,
            obligations: json!([{"kind": "rule_ask"}]),
            card: json!({}),
            policy_version_id: PolicyVersionId::from_uuid(Uuid::from_u128(6)),
            promise_name: Some("approval:1".into()),
            state: ApprovalState::Pending,
            decision: None,
            feedback: None,
            decided_by_actor_id: None,
            decided_via: None,
            close_reason: None,
            settled_at_ms: None,
            deadline_ms: 10,
            inline_wait_ms: 0,
            tribunal_advisory: None,
            created_at_ms: 1,
            promise_resolved_at_ms: None,
            control_mac: None,
        }
    }

    /// The runtime's two uses: the MAC computed before the decision verifies against the digest rebuilt from the
    /// stored row, whatever the store clock was; a changed column no longer verifies.
    #[test]
    fn digest_from_record_matches_the_decision_digest() {
        let pending = record([7; 32]);
        assert_eq!(ApprovalDecisionFields::from_record(&pending), None);
        let owner = ActorId::from_uuid(Uuid::from_u128(8));
        let before = ApprovalDecisionFields {
            approval_id: pending.approval_id,
            workspace_id: pending.workspace_id,
            run_id: pending.run_id,
            kind: pending.kind,
            call_digest: pending.call_digest.as_ref(),
            egress_origin: None,
            budget_threshold: None,
            decision: DecisionKind::AllowOnce,
            decided_by_actor_id: owner,
            decided_via: DecidedVia::Api,
            settled_at_ms: 5_000,
        };
        let key = FakeControlMacKey::new([0x5a; 32]);
        let mac = key
            .mac(
                ControlTable::Approvals,
                &approval_decision_digest(&before).unwrap(),
            )
            .unwrap();
        let mut stored = pending.clone();
        stored.state = ApprovalState::Approved;
        stored.decision = Some(DecisionKind::AllowOnce);
        stored.decided_by_actor_id = Some(owner);
        stored.decided_via = Some(DecidedVia::Api);
        stored.settled_at_ms = Some(5_000);
        stored.control_mac = Some(mac);
        let verify = |r: &ApprovalRecord| {
            let fields = ApprovalDecisionFields::from_record(r).unwrap();
            key.verify(
                ControlTable::Approvals,
                &approval_decision_digest(&fields).unwrap(),
                r.control_mac.as_ref(),
            )
        };
        assert_eq!(verify(&stored), MacStatus::Valid);
        let mut edited = stored.clone();
        edited.call_digest = Some([8; 32]);
        assert_eq!(verify(&edited), MacStatus::Invalid);
        let mut no_mac = stored;
        no_mac.control_mac = None;
        assert_eq!(verify(&no_mac), MacStatus::Missing);
    }
}
