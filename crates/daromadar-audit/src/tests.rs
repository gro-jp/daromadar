//! Catalogue tests: [`EVENT_TYPES`] against spec 08 §4, every typed variant against its row, and the payload rules
//! applied through [`AuditEvent::payload_json`].

use std::collections::{BTreeMap, BTreeSet};

use daromadar_types::control_mac::ControlTable;
use daromadar_types::usage::UsageSource;
use daromadar_types::*;
use serde_json::json;
use uuid::Uuid;

use crate::payloads::*;
use crate::*;

const SPEC_08: &str = include_str!("../../../specs/08-AUDIT-AND-TELEMETRY.md");

/// `(event_type, Some((scope, class)))` for every row of spec 08 §4.1–§4.11, read from the spec text. The second
/// column of the §4.10 table is "tx with", so its rows carry `None` (that table says "all sys/tx" except the rows it
/// names).
fn spec_rows() -> BTreeMap<String, Option<(String, String)>> {
    let start = SPEC_08.find("\n## 4. Audit event catalog").unwrap();
    let end = SPEC_08.find("\n### 4.12 ").unwrap();
    let mut rows = BTreeMap::new();
    for line in SPEC_08[start..end].lines() {
        let Some(rest) = line.strip_prefix("| `") else {
            continue;
        };
        let Some((name, rest)) = rest.split_once('`') else {
            continue;
        };
        if !name.contains('.') {
            continue; // the `blocked_by` table of §4.3 lists step names, not events
        }
        let column2 = rest
            .trim_start_matches(" |")
            .trim_start()
            .split(" | ")
            .next()
            .unwrap_or("");
        rows.insert(name.to_owned(), scope_class(column2));
    }
    rows
}

fn scope_class(column: &str) -> Option<(String, String)> {
    let (scope, rest) = column.split_once('/')?;
    if scope != "ws" && scope != "sys" {
        return None;
    }
    let rest = rest.trim_start_matches("**");
    let class = ["tx", "before", "after"]
        .into_iter()
        .find(|c| rest.starts_with(c))?;
    Some((scope.to_owned(), class.to_owned()))
}

#[test]
fn event_types_sorted_unique_and_valid() {
    assert!(
        EVENT_TYPES.windows(2).all(|w| w[0] < w[1]),
        "EVENT_TYPES must be sorted by bytes and unique"
    );
    for t in EVENT_TYPES {
        assert!(
            is_valid_event_type(t),
            "{t} breaks the §3.1 event_type rule"
        );
    }
}

#[test]
fn event_types_equal_the_spec_rows() {
    let spec: BTreeSet<String> = spec_rows().into_keys().collect();
    let ours: BTreeSet<String> = EVENT_TYPES.iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(
        ours, spec,
        "EVENT_TYPES must list exactly the rows of spec 08 §4.1–§4.11"
    );
    assert_eq!(EVENT_TYPES.len(), 114);
}

#[test]
fn typed_variants_are_catalogue_rows() {
    let all: BTreeSet<&str> = EVENT_TYPES.iter().copied().collect();
    let typed: BTreeSet<&str> = TYPED_EVENT_TYPES.iter().copied().collect();
    assert_eq!(
        typed.len(),
        TYPED_EVENT_TYPES.len(),
        "a typed event type is listed twice"
    );
    assert!(typed.is_subset(&all));
    assert_eq!(
        samples().len(),
        TYPED_EVENT_TYPES.len(),
        "one sample per typed variant"
    );
    let sampled: BTreeSet<&str> = samples().iter().map(AuditEvent::event_type).collect();
    assert_eq!(sampled, typed);
}

#[test]
fn scope_and_class_match_the_spec() {
    let rows = spec_rows();
    for ev in samples() {
        let t = ev.event_type();
        let expected = match rows[t].clone() {
            Some(sc) => sc,
            // §4.10: "All sys/tx …", with `auth.mac_invalid` class `after`.
            None if t == "auth.mac_invalid" => ("sys".into(), "after".into()),
            None => ("sys".into(), "tx".into()),
        };
        assert_eq!(
            (ev.scope().as_str(), ev.write_class().as_str()),
            (&*expected.0, &*expected.1),
            "{t}"
        );
    }
}

#[test]
fn removed_draft_names_are_not_events() {
    for name in [
        "tool_call.verdict",
        "tool_call.finished",
        "tool_call.settled",
        "tool_call.permit_mismatch",
        "approval.closed",
        "auth.event",
        "turn.init_gate_failed",
        "provider.init_rejected",
        "policy.evaluated",
        "run.cancelled",
        "memory.confirmed",
        "memory.quarantine_decided",
    ] {
        assert!(
            !EVENT_TYPES.contains(&name),
            "{name} must not be an event type"
        );
    }
}

#[test]
fn event_type_rule() {
    for ok in [
        "a.b",
        "tool_call.denied",
        "memory.review.approved",
        "x9.y_z",
    ] {
        assert!(is_valid_event_type(ok), "{ok}");
    }
    for bad in [
        "",
        "a",
        "A.b",
        "a.",
        ".a",
        "a..b",
        "1a.b",
        "a.B",
        "a.b-c",
        &format!("a.{}", "b".repeat(63)),
    ] {
        assert!(!is_valid_event_type(bad), "{bad}");
    }
}

#[test]
fn every_sample_builds_and_round_trips() {
    for ev in samples() {
        let t = ev.event_type();
        assert_eq!(ev.payload_version(), 1);
        let payload = ev.payload_json().unwrap_or_else(|e| panic!("{t}: {e}"));
        assert!(payload.is_object(), "{t}");
        payload::validate(&payload).unwrap();
        let back =
            AuditEvent::from_payload(t, payload.clone()).unwrap_or_else(|e| panic!("{t}: {e}"));
        assert_eq!(back, ev, "{t}");
        // The fixture form carries the event type as its tag.
        let tagged = serde_json::to_value(&ev).unwrap();
        assert_eq!(tagged["type"], json!(t));
        assert_eq!(tagged["payload"], payload, "{t}");
        assert_eq!(serde_json::from_value::<AuditEvent>(tagged).unwrap(), ev);
    }
}

/// Payload subtrees whose keys spec 08 does not name, so §3.3 rule 6 does not reach inside them: `args` holds the
/// tool's own argument names (§3.3 rule 4), and `constraint` is spec 07 §11.6's `GrantConstraint`, copied verbatim
/// (§4, common object `constraint`: spec 07 owns its kinds and fields). The key itself is still checked.
const FREE_FORM_SUBTREES: &[&str] = &["args", "constraint"];

/// Pushes the JSON path of every object key in `v` that is in [`payload::FORBIDDEN_FIELD_NAMES`], at any depth
/// outside the [`FREE_FORM_SUBTREES`].
fn forbidden_keys(v: &serde_json::Value, path: &str, found: &mut Vec<String>) {
    match v {
        serde_json::Value::Object(map) => {
            for (k, item) in map {
                let here = format!("{path}.{k}");
                if payload::FORBIDDEN_FIELD_NAMES.contains(&k.as_str()) {
                    found.push(here.clone());
                }
                if !FREE_FORM_SUBTREES.contains(&k.as_str()) {
                    forbidden_keys(item, &here, found);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                forbidden_keys(item, &format!("{path}[{i}]"), found);
            }
        }
        _ => {}
    }
}

#[test]
fn no_payload_uses_a_forbidden_field_name() {
    // The walk finds a forbidden key at any depth, in objects and arrays, but not inside a free-form subtree.
    let mut found = Vec::new();
    forbidden_keys(
        &json!({
            "a": [{"value": 1}],
            "args": {"token": "t"},
            "constraint": {"kind": "any_resource", "secret": 1},
            "prompt": 2,
        }),
        "$",
        &mut found,
    );
    assert_eq!(found, ["$.a[0].value", "$.prompt"]);
    // Spec 08 §3.3 rule 6, over the stored payload of every typed variant.
    for ev in samples() {
        let t = ev.event_type();
        let mut found = Vec::new();
        forbidden_keys(&ev.payload_json().unwrap(), "$", &mut found);
        assert!(
            found.is_empty(),
            "{t} uses forbidden field names {found:?} (spec 08 §3.3 rule 6)"
        );
    }
}

#[test]
fn key_order_does_not_change_the_payload() {
    let a: serde_json::Value = serde_json::from_str(
        r#"{"run_id":"00000000-0000-0000-0000-000000000003","from":"running","to":"waiting_approval","reason_code":"approval_pending"}"#,
    )
    .unwrap();
    let b: serde_json::Value = serde_json::from_str(
        r#"{"reason_code":"approval_pending","to":"waiting_approval","from":"running","run_id":"00000000-0000-0000-0000-000000000003"}"#,
    )
    .unwrap();
    let ea = AuditEvent::from_payload("run.status_changed", a).unwrap();
    let eb = AuditEvent::from_payload("run.status_changed", b).unwrap();
    assert_eq!(ea, eb);
    let enc = |v: &serde_json::Value| {
        let mut e = canon::Encoder::new("daromadar.audit.payload.v1").unwrap();
        e.field(3, canon::Value::Json(v)).unwrap();
        e.finish()
    };
    assert_eq!(
        enc(&ea.payload_json().unwrap()),
        enc(&eb.payload_json().unwrap())
    );
}

#[test]
fn nul_in_a_string_is_replaced() {
    let ev = AuditEvent::from(RunStatusChanged {
        run_id: id(3),
        from: "running".into(),
        to: "failed".into(),
        reason_code: "bad\u{0}code".into(),
    });
    assert_eq!(
        ev.payload_json().unwrap()["reason_code"],
        json!("bad\u{FFFD}code")
    );
    let args = AuditEvent::from(ToolCallRequested {
        args: json!({"k\u{0}": "v\u{0}"}),
        ..requested()
    });
    assert_eq!(
        args.payload_json().unwrap()["args"],
        json!({"k\u{FFFD}": "v\u{FFFD}"})
    );
}

#[test]
fn float_in_args_is_rejected() {
    let ev = AuditEvent::from(ToolCallRequested {
        args: json!({"n": 0.5}),
        ..requested()
    });
    assert!(matches!(
        ev.payload_json(),
        Err(AuditError::PayloadNotCanonical("float"))
    ));
    let ev = AuditEvent::from(ToolCallRequested {
        args: json!([1]),
        ..requested()
    });
    assert!(matches!(
        ev.payload_json(),
        Err(AuditError::PayloadNotCanonical(_))
    ));
}

#[test]
fn args_at_the_cap_are_kept_whole() {
    // {"s": <string>}: 5 (object) + 4 + 1 (key) + 5 (string header) = 15 bytes around the string.
    let at_cap = json!({ "s": "x".repeat(ARGS_CAP_BYTES - 15) });
    assert_eq!(payload::canonical_len(&at_cap), ARGS_CAP_BYTES);
    for emitter_cut in [false, true] {
        let ev = AuditEvent::from(ToolCallRequested {
            args: at_cap.clone(),
            args_truncated: emitter_cut,
            ..requested()
        });
        let stored = ev.payload_json().unwrap();
        assert_eq!(stored["args"], at_cap);
        assert_eq!(stored["args_truncated"], json!(emitter_cut));
    }
}

#[test]
fn args_over_8_kib_are_cut_and_flagged() {
    // A long `notify_user` text: the keys before "text" in byte order stay whole, the text is cut, and the keys
    // after it are dropped (spec 08 §3.3 rule 4).
    let args = json!({
        "level": 2,
        "text": "é".repeat(ARGS_CAP_BYTES),
        "title": "kept only if it fits",
    });
    let ev = AuditEvent::from(ToolCallRequested {
        args,
        ..requested()
    });
    let stored = ev.payload_json().unwrap();
    assert_eq!(stored["args_truncated"], json!(true));
    let cut = &stored["args"];
    assert!(payload::canonical_len(cut) <= ARGS_CAP_BYTES);
    // 5 (object) + 4 + 5 + 9 ("level": 2) + 4 + 4 + 5 ("text" and its string header) = 36 bytes; the text takes the
    // rest down to a whole two-byte character.
    assert_eq!(cut["level"], json!(2));
    let text = cut["text"].as_str().unwrap();
    assert_eq!(text.len(), ARGS_CAP_BYTES - 36);
    assert!(text.chars().all(|c| c == 'é'));
    assert!(cut.get("title").is_none());
    // Deterministic, and the stored form is accepted back unchanged.
    assert_eq!(ev.payload_json().unwrap(), stored);
    let back = AuditEvent::from_payload("tool_call.requested", stored.clone()).unwrap();
    assert_eq!(back.payload_json().unwrap(), stored);
}

#[test]
fn args_are_measured_after_nul_replacement() {
    // 3,000 U+0000 characters fit as 3,015 canonical bytes, but each becomes the three-byte U+FFFD, which makes
    // 9,015 bytes, over the cap.
    let ev = AuditEvent::from(ToolCallRequested {
        args: json!({ "s": "\u{0}".repeat(3000) }),
        ..requested()
    });
    let stored = ev.payload_json().unwrap();
    assert_eq!(stored["args_truncated"], json!(true));
    assert!(payload::canonical_len(&stored["args"]) <= ARGS_CAP_BYTES);
    let s = stored["args"]["s"].as_str().unwrap();
    assert!(!s.is_empty() && s.chars().all(|c| c == '\u{FFFD}'));
}

#[test]
fn nul_key_collision_is_rejected() {
    let ev = AuditEvent::from(ToolCallRequested {
        args: json!({ "k\u{0}": "requested", "k\u{FFFD}": "shown" }),
        ..requested()
    });
    assert!(matches!(
        ev.payload_json(),
        Err(AuditError::PayloadNotCanonical("nul key collision"))
    ));
    let nested = AuditEvent::from(ToolCallRequested {
        args: json!({ "o": { "\u{0}": 1, "\u{FFFD}": 2 } }),
        ..requested()
    });
    assert!(matches!(
        nested.payload_json(),
        Err(AuditError::PayloadNotCanonical("nul key collision"))
    ));
}

#[test]
fn stored_args_over_8_kib_are_rejected() {
    // from_payload checks the stored form: a writer that skipped the cap is caught.
    let mut stored = AuditEvent::from(requested()).payload_json().unwrap();
    stored["args"] = json!({ "s": "x".repeat(ARGS_CAP_BYTES) });
    assert!(matches!(
        AuditEvent::from_payload("tool_call.requested", stored),
        Err(AuditError::PayloadNotCanonical(
            "tool_call.requested: args over 8 KiB of canonical bytes"
        ))
    ));
}

#[test]
fn from_payload_validates_first() {
    assert!(matches!(
        AuditEvent::from_payload("run.status_changed", json!([])),
        Err(AuditError::PayloadNotCanonical("object"))
    ));
    let float = json!({"call_id": Uuid::from_u128(5), "detected_in_attempt": 1.5});
    assert!(matches!(
        AuditEvent::from_payload("tool_call.indeterminate", float),
        Err(AuditError::PayloadNotCanonical("float"))
    ));
}

#[test]
fn feedback_is_capped() {
    let ev = AuditEvent::from(ApprovalDecided {
        feedback: Some("x".repeat(5000)),
        ..decided()
    });
    assert_eq!(
        ev.payload_json().unwrap()["feedback"]
            .as_str()
            .unwrap()
            .len(),
        payload::FEEDBACK_CAP_BYTES
    );
}

#[test]
fn from_payload_rejects_untyped_unknown_and_mismatched() {
    assert!(AuditEvent::from_payload("no.such_event", json!({})).is_err());
    assert!(
        AuditEvent::from_payload(
            "vault.created",
            json!({"vault_id": "x", "slot_kind": "passphrase"})
        )
        .is_err()
    );
    let mut p = AuditEvent::from(ToolCallApproved {
        call_id: id(5),
        approval_id: id(6),
    })
    .payload_json()
    .unwrap();
    p["evaluation"] = json!({});
    assert!(
        AuditEvent::from_payload("tool_call.approved", p).is_err(),
        "ToolCallApproved has no evaluation"
    );
    let mut purged = AuditEvent::from(DaemonStopped {
        reason: DaemonStopReason::Sigint,
    })
    .payload_json()
    .unwrap();
    purged["_purged"] = json!(true);
    assert!(AuditEvent::from_payload("daemon.stopped", purged).is_err());
    let broken = json!({"chain_id": Uuid::from_u128(1), "workspace_id": Uuid::from_u128(2), "format_version": 2});
    assert!(matches!(
        AuditEvent::from_payload("audit.chain_created", broken),
        Err(AuditError::PayloadNotCanonical(
            "audit.chain_created: format_version is 1"
        ))
    ));
}

/// Every conditional rule of an M2 row: each case must fail `payload_json` with `PayloadNotCanonical`.
#[test]
fn conditional_rules_reject() {
    let ev = |e: AuditEvent| e;
    let cases: Vec<(&str, AuditEvent)> = vec![
        (
            "run.finished with_schedules",
            ev(RunFinished {
                with_schedules: Some(true),
                ..finished()
            }
            .into()),
        ),
        (
            "turn.finished not_started gate",
            ev(TurnFinished {
                gate: GateOutcome::NotReached,
                ..not_started()
            }
            .into()),
        ),
        (
            "turn.finished not_started usage",
            ev(TurnFinished {
                usage: AuditUsage {
                    input_tokens: Some(1),
                    ..AuditUsage::UNAVAILABLE
                },
                ..not_started()
            }
            .into()),
        ),
        (
            "turn.finished not_started source",
            ev(TurnFinished {
                usage: AuditUsage {
                    source: UsageSource::Derived,
                    ..AuditUsage::UNAVAILABLE
                },
                ..not_started()
            }
            .into()),
        ),
        (
            "lockdown unknown phase",
            ev(ProviderLockdownViolation {
                phase: LockdownPhase::Unknown,
                ..lockdown()
            }
            .into()),
        ),
        (
            "lockdown unknown code",
            ev(ProviderLockdownViolation {
                violations: vec!["unknown".into(), "extra_skill".into()],
                ..lockdown()
            }
            .into()),
        ),
        (
            "lockdown unknown code without unknown phase",
            ev(ProviderLockdownViolation {
                violations: vec!["unknown".into()],
                ..lockdown()
            }
            .into()),
        ),
        (
            "aux unknown phase",
            ev(ProviderAuxLockdownViolation {
                phase: LockdownPhase::Unknown,
                ..aux()
            }
            .into()),
        ),
        (
            "aux canary call_turn_id",
            ev(ProviderAuxLockdownViolation {
                call_turn_id: Some(id(9)),
                ..aux()
            }
            .into()),
        ),
        (
            "denied policy no evaluation",
            ev(ToolCallDenied {
                evaluation: None,
                ..denied()
            }
            .into()),
        ),
        (
            "denied evaluation on audit_integrity",
            ev(ToolCallDenied {
                reason: DenySource::AuditIntegrity,
                ..denied()
            }
            .into()),
        ),
        (
            "denied recheck on policy",
            ev(ToolCallDenied {
                recheck: Some(RecheckResult::Blocked),
                ..denied()
            }
            .into()),
        ),
        (
            "denied feedback on policy",
            ev(ToolCallDenied {
                feedback: Some("no".into()),
                ..denied()
            }
            .into()),
        ),
        (
            "pending approved without previous",
            ev(ToolCallPendingApproval {
                from: PendingFrom::Approved,
                ..pending()
            }
            .into()),
        ),
        (
            "pending previous with requested",
            ev(ToolCallPendingApproval {
                previous_approval_id: Some(id(8)),
                ..pending()
            }
            .into()),
        ),
        (
            "pending attempt_ended from approved",
            ev(ToolCallPendingApproval {
                from: PendingFrom::Approved,
                previous_approval_id: Some(id(8)),
                reason: PendingReason::AttemptEnded,
                ..pending()
            }
            .into()),
        ),
        (
            "pending evaluation",
            ev(ToolCallPendingApproval {
                evaluation: Some(evaluation()),
                ..pending()
            }
            .into()),
        ),
        (
            "failed tool_error",
            ev(ToolCallFailed {
                tool_error: Some("upstream".into()),
                ..failed_policy()
            }
            .into()),
        ),
        (
            "failed blocked_by missing",
            ev(ToolCallFailed {
                blocked_by: None,
                evaluation: None,
                ..failed_policy()
            }
            .into()),
        ),
        (
            "failed blocked_by on handler",
            ev(ToolCallFailed {
                error_class: CallFailKind::Handler,
                ..failed_policy()
            }
            .into()),
        ),
        (
            "failed policy without evaluation",
            ev(ToolCallFailed {
                evaluation: None,
                ..failed_policy()
            }
            .into()),
        ),
        (
            "failed evaluation with control_mac",
            ev(ToolCallFailed {
                blocked_by: Some(BlockedBy::ControlMac),
                ..failed_policy()
            }
            .into()),
        ),
        (
            "approval egress_origin",
            ev(ApprovalRequested {
                egress_origin: Some("https://a".into()),
                ..requested_approval()
            }
            .into()),
        ),
        (
            "grant once without call",
            ev(GrantCreated {
                once_call_id: None,
                ..grant()
            }
            .into()),
        ),
        (
            "grant run with call",
            ev(GrantCreated {
                scope: GrantScope::Run,
                ..grant()
            }
            .into()),
        ),
        (
            "grant constraint kind",
            ev(GrantCreated {
                constraint: GrantConstraintJson(json!({"kind": "all"})),
                ..grant()
            }
            .into()),
        ),
        (
            "reserved partial turn",
            ev(BudgetReserved {
                attempt: None,
                ..reserved()
            }
            .into()),
        ),
        (
            "reserved aux with turn",
            ev(BudgetReserved {
                aux_key: Some("compact:1".into()),
                ..reserved()
            }
            .into()),
        ),
        (
            "reserved bad aux key",
            ev(BudgetReserved {
                turn_id: None,
                turn_no: None,
                attempt: None,
                aux_key: Some("x".into()),
                ..reserved()
            }
            .into()),
        ),
        (
            "status window",
            ev(ProviderStatusChanged {
                window: "weekly".into(),
                ..status()
            }
            .into()),
        ),
        (
            "status empty model window",
            ev(ProviderStatusChanged {
                window: "seven_day_model:".into(),
                ..status()
            }
            .into()),
        ),
        (
            "checkpoint key_id unsigned",
            ev(AuditCheckpointWritten {
                key_id: Some(HexKeyId([1; 8])),
                ..cp_written()
            }
            .into()),
        ),
        (
            "checkpoint signed without key",
            ev(AuditCheckpointWritten {
                signed: true,
                ..cp_written()
            }
            .into()),
        ),
        (
            "purge prior before target",
            ev(AuditPayloadPurged {
                prior_purge_seq: Some(3),
                ..purged()
            }
            .into()),
        ),
    ];
    for (name, ev) in cases {
        assert!(
            matches!(ev.payload_json(), Err(AuditError::PayloadNotCanonical(_))),
            "{name} must be rejected"
        );
    }
}

#[test]
fn conditional_rules_accept_the_allowed_forms() {
    let ok: Vec<AuditEvent> = vec![
        BudgetReserved {
            turn_id: None,
            turn_no: None,
            attempt: None,
            aux_key: Some("tribunal:plan:01937a2e-0000-7000-8000-000000000017".into()),
            ..reserved()
        }
        .into(),
        ProviderAuxLockdownViolation {
            purpose: AuxPurpose::Review,
            call_turn_id: Some(id(11)),
            run_id: Some(id(3)),
            ..aux()
        }
        .into(),
        RunFinished {
            status: RunFinishedStatus::Cancelled,
            with_schedules: Some(false),
            ..finished()
        }
        .into(),
        ToolCallDenied {
            reason: DenySource::PolicyRecheck,
            evaluation: None,
            recheck: Some(RecheckResult::BindingChanged),
            ..denied()
        }
        .into(),
        ToolCallDenied {
            reason: DenySource::Approval,
            evaluation: None,
            feedback: Some("no".into()),
            ..denied()
        }
        .into(),
        ToolCallPendingApproval {
            from: PendingFrom::Approved,
            previous_approval_id: Some(id(8)),
            reason: PendingReason::NeedsNewApproval,
            evaluation: Some(evaluation()),
            ..pending()
        }
        .into(),
        ToolCallFailed {
            error_class: CallFailKind::Handler,
            blocked_by: None,
            evaluation: None,
            tool_error: Some("upstream".into()),
            ..failed_policy()
        }
        .into(),
        ToolCallFailed {
            blocked_by: Some(BlockedBy::GrantUnavailable),
            evaluation: None,
            ..failed_policy()
        }
        .into(),
        GrantCreated {
            scope: GrantScope::Permanent,
            once_call_id: None,
            run_id: None,
            ..grant()
        }
        .into(),
        ProviderStatusChanged {
            window: "seven_day_model:opus".into(),
            ..status()
        }
        .into(),
        ProviderLockdownViolation {
            phase: LockdownPhase::Unknown,
            violations: vec!["unknown".into()],
            ..lockdown()
        }
        .into(),
        AuditCheckpointWritten {
            signed: true,
            key_id: Some(HexKeyId([1; 8])),
            ..cp_written()
        }
        .into(),
        AuditPayloadPurged {
            prior_purge_seq: Some(11),
            ..purged()
        }
        .into(),
    ];
    for ev in ok {
        ev.payload_json()
            .unwrap_or_else(|e| panic!("{}: {e}", ev.event_type()));
    }
}

#[test]
fn head_mismatch_detection_and_acknowledgement() {
    let det = AuditHeadMismatch {
        expected_seq: 4,
        expected_hash: d(1),
        found_seq: 5,
        found_hash: d(2),
    };
    assert!(det.is_detection());
    let ack = AuditHeadMismatch {
        expected_seq: 5,
        expected_hash: d(2),
        found_seq: 5,
        found_hash: d(2),
    };
    assert!(!ack.is_detection());
}

#[test]
fn value_lists_are_the_spec_lists() {
    let names = |v: Vec<&str>| v.join("|");
    assert_eq!(
        names(DenySource::ALL.iter().map(|x| x.as_str()).collect()),
        "policy|approval|policy_recheck|turn_paused|skill_scope|audit_integrity|attempt_abandoned|run_cancelled"
    );
    assert_eq!(
        names(CallFailKind::ALL.iter().map(|x| x.as_str()).collect()),
        "handler|timeout|client_cancelled|interrupted|interrupted_idempotent|vault_sealed|binding_changed|reeval_blocked"
    );
    assert_eq!(
        names(RejectSource::ALL.iter().map(|x| x.as_str()).collect()),
        "owner"
    );
    assert_eq!(
        names(ApprovalKind::ALL.iter().map(|x| x.as_str()).collect()),
        "tool|budget|egress"
    );
    assert_eq!(
        names(PendingReason::ALL.iter().map(|x| x.as_str()).collect()),
        "inline_wait_elapsed|client_cancelled|sibling_paused|needs_new_approval|attempt_ended"
    );
    assert_eq!(
        names(TurnEnd::ALL.iter().map(|x| x.as_str()).collect()),
        "completed|paused_for_approval|asked_user|quota_exhausted|provider_error|interrupted|not_started"
    );
    assert_eq!(
        names(GateOutcome::ALL.iter().map(|x| x.as_str()).collect()),
        "passed|failed|not_reached|not_applicable"
    );
    assert_eq!(
        names(BlockedBy::ALL.iter().map(|x| x.as_str()).collect()),
        "policy|control_mac|audit_integrity|grant_unavailable"
    );
    assert_eq!(
        names(
            QuestionCancelReason::ALL
                .iter()
                .map(|x| x.as_str())
                .collect()
        ),
        "run_cancelled|run_finished"
    );
    assert_eq!(
        names(
            ApprovalCancelReason::ALL
                .iter()
                .map(|x| x.as_str())
                .collect()
        ),
        "run_cancelled|attempt_abandoned|superseded|run_finished"
    );
    assert_eq!(
        names(RedactedTable::ALL.iter().map(|x| x.as_str()).collect()),
        "messages|tool_calls|notifications|artifacts"
    );
    assert_eq!(
        names(ProviderState::ALL.iter().map(|x| x.as_str()).collect()),
        "available|warning|exhausted|backoff|auth_required|uncertified|disabled"
    );
}

// ---- samples: one event of every typed variant, with every optional field set where the rules allow ----

fn id<T: From<Uuid>>(n: u128) -> T {
    T::from(Uuid::from_u128(n))
}

fn d(n: u8) -> HexDigest {
    HexDigest([n; 32])
}

fn evaluation() -> Evaluation {
    Evaluation {
        verdict: Verdict::Ask,
        deny_reason: Some("forbidden".into()),
        rule_ids: vec!["guard-blocked-ip".into()],
        obligations: vec![ObligationRef {
            kind: ObligationKind::RuleAsk,
            rule_id: Some("ask-effects".into()),
        }],
        discharged: vec![DischargedRef {
            kind: ObligationKind::TaintStepUp,
            rule_id: None,
            grant_id: id(40),
        }],
        policy_version_id: id(41),
        policy_hash: d(42),
        taint_bits: TaintSet::WEB | TaintSet::HTTP,
        budget: BudgetSnapshot {
            tokens_used: 1200,
            tokens_reserved_open: 300,
            turns: 2,
        },
    }
}

fn finished() -> RunFinished {
    RunFinished {
        run_id: id(3),
        status: RunFinishedStatus::Failed,
        turns: 3,
        tool_calls: 4,
        error_class: Some("refused".into()),
        with_schedules: None,
    }
}

fn not_started() -> TurnFinished {
    TurnFinished {
        turn_id: id(10),
        end: TurnEnd::NotStarted,
        provider_error_class: None,
        gate: GateOutcome::NotApplicable,
        usage: AuditUsage::UNAVAILABLE,
        duration_ms: 0,
        compactions: 0,
        native_denials: 0,
        vendor_session_id_digest: None,
        resets_at_ms: None,
    }
}

fn lockdown() -> ProviderLockdownViolation {
    ProviderLockdownViolation {
        turn_id: id(10),
        provider_id: ProviderId::claude(),
        provider_version: "2.1.332".into(),
        phase: LockdownPhase::InitGate,
        prompt_sent: true,
        violations: vec!["unexpected_tool:Bash".into()],
    }
}

fn aux() -> ProviderAuxLockdownViolation {
    ProviderAuxLockdownViolation {
        purpose: AuxPurpose::Canary,
        call_turn_id: None,
        run_id: None,
        provider_id: ProviderId::claude(),
        provider_version: "2.1.332".into(),
        phase: LockdownPhase::MidStream,
        prompt_sent: true,
        violations: vec!["mcp_server_missing".into(), "extra_plugin".into()],
    }
}

fn requested() -> ToolCallRequested {
    ToolCallRequested {
        call_id: id(5),
        turn_id: id(10),
        tool: "notify_user".into(),
        tool_class: ToolClass::IdempotentWrite,
        call_digest: d(7),
        vendor_call_id: Some("toolu_01".into()),
        resource_binding: "none".into(),
        args: json!({"text_digest": "ab", "level": 2}),
        args_truncated: false,
    }
}

fn denied() -> ToolCallDenied {
    ToolCallDenied {
        call_id: id(5),
        reason: DenySource::Policy,
        evaluation: Some(evaluation()),
        recheck: None,
        approval_id: Some(id(6)),
        feedback: None,
    }
}

fn pending() -> ToolCallPendingApproval {
    ToolCallPendingApproval {
        call_id: id(5),
        approval_id: id(6),
        from: PendingFrom::Requested,
        reason: PendingReason::InlineWaitElapsed,
        evaluation: None,
        previous_approval_id: None,
    }
}

fn failed_policy() -> ToolCallFailed {
    ToolCallFailed {
        call_id: id(5),
        error_class: CallFailKind::ReevalBlocked,
        tool_error: None,
        blocked_by: Some(BlockedBy::Policy),
        evaluation: Some(evaluation()),
        result_digest: Some(d(8)),
        exec_ms: Some(12),
        taint_after: TaintSet::EMPTY,
        vault_handles: vec![],
    }
}

fn requested_approval() -> ApprovalRequested {
    ApprovalRequested {
        approval_id: id(6),
        kind: ApprovalKind::Tool,
        call_id: Some(id(5)),
        call_digest: Some(d(7)),
        tool: Some("dev_effect_append".into()),
        egress_origin: None,
        previous_approval_id: Some(id(60)),
        obligations: vec![ObligationRef {
            kind: ObligationKind::RuleAsk,
            rule_id: None,
        }],
        expires_at_ms: Some(1_764_000_000_000),
        inline_wait_ms: 30_000,
    }
}

fn decided() -> ApprovalDecided {
    ApprovalDecided {
        approval_id: id(6),
        decision: ApprovalDecision::AllowOnce,
        via: Via::Cli,
        inline: true,
        wait_ms: 1500,
        grant_id: Some(id(40)),
        feedback: Some("ok".into()),
        tribunal: Some(TribunalSummary {
            verdict: "advisory_approve".into(),
            quorum: 2,
        }),
    }
}

fn grant() -> GrantCreated {
    GrantCreated {
        grant_id: id(40),
        grant_digest: d(43),
        scope: GrantScope::Once,
        run_id: Some(id(3)),
        once_call_id: Some(id(5)),
        obligation_kind: ObligationKind::RuleAsk,
        rule_id: Some("ask-effects".into()),
        action: "dev_effect".into(),
        constraint: GrantConstraintJson(json!({"kind": "call_digest", "digest": d(7).to_string()})),
        soft_threshold: Some(100_000),
        taint_snapshot: Some(TaintSet::WEB),
        max_uses: Some(1),
        expires_at_ms: Some(1_764_000_100_000),
        created_from_approval: Some(id(6)),
        created_by: id(4),
    }
}

fn reserved() -> BudgetReserved {
    BudgetReserved {
        reservation_id: id(50),
        turn_id: Some(id(10)),
        turn_no: Some(1),
        attempt: Some(1),
        aux_key: None,
        provider_id: ProviderId::claude(),
        tokens: 20_000,
    }
}

fn status() -> ProviderStatusChanged {
    ProviderStatusChanged {
        provider_id: ProviderId::claude(),
        window: "five_hour".into(),
        from: ProviderState::Available,
        to: ProviderState::Warning,
        last_error_class: Some("rate_limited".into()),
        utilization_permille: Some(820),
        resets_at_ms: Some(1_764_003_600_000),
        backoff_until_ms: Some(1_764_000_060_000),
    }
}

fn cp_written() -> AuditCheckpointWritten {
    AuditCheckpointWritten {
        checkpoint_no: 12,
        seq: 3072,
        entry_hash: d(20),
        digest: d(21),
        signed: false,
        key_id: None,
    }
}

fn purged() -> AuditPayloadPurged {
    AuditPayloadPurged {
        target_seq: 10,
        target_payload_hash: d(22),
        prior_purge_seq: None,
        redacted_payload_hash: d(23),
        reason: PurgeReason::LeakedSecret,
        scan_id: Some(Uuid::from_u128(24)),
    }
}

/// One event of every typed variant, in [`TYPED_EVENT_TYPES`] order.
fn samples() -> Vec<AuditEvent> {
    vec![
        RunCreated {
            run_id: id(3),
            trigger_origin: TriggerOrigin::Interactive,
            role: "main".into(),
            skill: Some(SkillRef {
                name: "triage".into(),
                version: "1.0.0".into(),
                digest: d(30),
            }),
            task_digest: d(31),
            parent_run_id: Some(id(32)),
            schedule_id: Some(id(33)),
            workflow: WorkflowRef {
                name: "agent_run".into(),
                version: 1,
            },
        }
        .into(),
        RunStatusChanged {
            run_id: id(3),
            from: "running".into(),
            to: "waiting_approval".into(),
            reason_code: "approval_pending".into(),
        }
        .into(),
        RunStatusRepaired {
            run_id: id(3),
            from: "running".into(),
            to: "failed".into(),
            engine_state: "missing".into(),
            fail_kind: Some("engine_terminal".into()),
        }
        .into(),
        finished().into(),
        TurnStarted {
            turn_id: id(10),
            turn_no: 1,
            attempt: 1,
            provider_id: ProviderId::claude(),
            provider_version: "2.1.332".into(),
            transport: Transport::Cli,
            auth_mode: AuthMode::Subscription,
            model: Some("claude-sonnet".into()),
            session_mode: SessionMode::Replay,
            receipts_injected: 0,
        }
        .into(),
        TurnFinished {
            end: TurnEnd::ProviderError,
            provider_error_class: Some("lockdown_violation".into()),
            gate: GateOutcome::Failed,
            usage: AuditUsage {
                input_tokens: Some(1000),
                cache_read_input_tokens: Some(600),
                cache_write_input_tokens: Some(100),
                output_tokens: Some(50),
                reasoning_output_tokens: Some(10),
                source: UsageSource::Reported,
            },
            duration_ms: 4200,
            compactions: 0,
            native_denials: 1,
            vendor_session_id_digest: Some(d(11)),
            resets_at_ms: Some(1_764_003_600_000),
            ..not_started()
        }
        .into(),
        TurnAbandoned {
            turn_id: id(10),
            attempt: 2,
            repaired_calls: 1,
            indeterminate_calls: 1,
        }
        .into(),
        lockdown().into(),
        aux().into(),
        requested().into(),
        denied().into(),
        ToolCallAllowed {
            call_id: id(5),
            evaluation: evaluation(),
            approval_id: Some(id(6)),
        }
        .into(),
        pending().into(),
        ToolCallApproved {
            call_id: id(5),
            approval_id: id(6),
        }
        .into(),
        ToolCallRejected {
            call_id: id(5),
            approval_id: id(6),
            reason: RejectSource::Owner,
        }
        .into(),
        ToolCallExpired {
            call_id: id(5),
            approval_id: id(6),
        }
        .into(),
        ToolCallCancelled {
            call_id: id(5),
            approval_id: Some(id(6)),
        }
        .into(),
        ToolCallExecuting {
            call_id: id(5),
            tool_class: ToolClass::Effect,
            approval_id: Some(id(6)),
            consumed_grant_ids: vec![id(40)],
            evaluation: Some(evaluation()),
        }
        .into(),
        ToolCallDone {
            call_id: id(5),
            is_error: false,
            result_digest: d(12),
            result_chars: 900,
            artifact_id: Some(id(13)),
            exec_ms: 40,
            taint_after: TaintSet::WEB,
            vault_handles: vec!["vault://github/token".into()],
        }
        .into(),
        failed_policy().into(),
        ToolCallIndeterminate {
            call_id: id(5),
            detected_in_attempt: 2,
        }
        .into(),
        ToolCallAnnotated {
            call_id: id(5),
            annotation: "did_not_happen".into(),
            note_digest: Some(d(14)),
        }
        .into(),
        QuestionAsked {
            notification_id: id(15),
            call_id: id(5),
            turn_id: id(10),
            text_digest: d(16),
            options: 2,
            deadline_ms: Some(1_764_086_400_000),
        }
        .into(),
        QuestionAnswered {
            notification_id: id(15),
            call_id: id(5),
            message_id: id(17),
            via: Via::Cli,
            answer_digest: d(18),
        }
        .into(),
        QuestionExpired {
            notification_id: id(15),
            call_id: id(5),
            deadline_ms: 1_764_086_400_000,
        }
        .into(),
        QuestionCancelled {
            notification_id: id(15),
            call_id: id(5),
            reason_code: QuestionCancelReason::RunFinished,
        }
        .into(),
        requested_approval().into(),
        decided().into(),
        ApprovalExpired {
            approval_id: id(6),
            expires_at_ms: 1_764_259_200_000,
        }
        .into(),
        ApprovalCancelled {
            approval_id: id(6),
            reason_code: ApprovalCancelReason::RunFinished,
        }
        .into(),
        grant().into(),
        GrantRevoked {
            grant_id: id(40),
            reason_code: "owner".into(),
        }
        .into(),
        GrantConsumed {
            grant_id: id(40),
            call_id: id(5),
        }
        .into(),
        reserved().into(),
        BudgetReconciled {
            reservation_id: id(50),
            state: ReservationEnd::ChargedUnknown,
            charged_tokens: 20_000,
            cache_read_input_tokens: Some(600),
            usage_source: UsageSource::Unavailable,
            soft_crossed: Some(100_000),
            hard_reached: false,
        }
        .into(),
        BudgetBreakerOpen {
            kind: BreakerKind::RunTokens,
            observed: 120_000,
            limit: 100_000,
        }
        .into(),
        BudgetBreakerReset {
            kind: BreakerKind::ConsecutiveToolErrors,
        }
        .into(),
        ControlMacInvalid {
            table: ControlTable::Grants,
            row_id: Uuid::from_u128(40),
            status: MacFinding::Invalid,
        }
        .into(),
        PolicyActivated {
            policy_version_id: id(41),
            version_no: 2,
            preset: PolicyPreset::Balanced,
            policy_hash: d(42),
            previous_policy_hash: Some(d(44)),
            toml_digest: d(45),
            previous_version_id: Some(id(46)),
            source: ActivationSource::Startup,
            validation_warnings: 0,
        }
        .into(),
        ProviderLoginChanged {
            provider_id: ProviderId::claude(),
            state: LoginState::LoggedIn,
            auth_mode: AuthMode::Subscription,
        }
        .into(),
        ProviderTermsAcknowledged {
            provider_id: ProviderId::claude(),
            terms_digest: d(47),
            quote_set_version: 1,
        }
        .into(),
        status().into(),
        ProviderVersionChanged {
            provider_id: ProviderId::claude(),
            old_version: Some("2.1.331".into()),
            new_version: "2.1.332".into(),
            binary_sha256: d(48),
        }
        .into(),
        ProviderSelfTest {
            provider_id: ProviderId::claude(),
            kind: SelfTestKind::Canary,
            passed: false,
            version: "2.1.332".into(),
            binary_sha256: d(48),
            failures: vec!["canary_skipped:exhausted".into()],
        }
        .into(),
        ProviderVersionCertified {
            provider_id: ProviderId::claude(),
            version: "2.1.332".into(),
            binary_sha256: d(48),
            baseline_digest: d(49),
            differences: vec![BaselineDifference {
                field: "slash_commands".into(),
                change: "added".into(),
                name: "review".into(),
            }],
            owner_accepted: true,
            actor_id: Some(id(4)),
            via: CertificationVia::Cli,
        }
        .into(),
        DataRedacted {
            table: RedactedTable::Messages,
            row_id: Uuid::from_u128(17),
            column: Some("content".into()),
            reason: PurgeReason::PersonalData,
            scan_id: Some(Uuid::from_u128(24)),
        }
        .into(),
        ApiTokenIssued {
            token_id: id(51),
            kind: ApiTokenKind::LocalCli,
            expires_at_ms: Some(1_795_536_000_000),
        }
        .into(),
        AuthMacInvalid {
            table: AuthRowTable::ApiTokens,
            row_id: Uuid::from_u128(51),
            status: MacFinding::Missing,
        }
        .into(),
        DaemonStarted {
            daromadar_version: "0.0.0".into(),
            config_digest: d(52),
            policy_version_id: Some(id(41)),
        }
        .into(),
        DaemonStopped {
            reason: DaemonStopReason::Sigterm,
        }
        .into(),
        AuditChainCreated {
            chain_id: Uuid::from_u128(1),
            workspace_id: id(2),
            format_version: payloads::CHAIN_FORMAT_VERSION,
        }
        .into(),
        cp_written().into(),
        AuditCheckpointSigned {
            checkpoint_no: 12,
            key_id: HexKeyId([0x30; 8]),
            deferred_ms: 1000,
            basis: SigningBasis::ProcessMemory,
        }
        .into(),
        purged().into(),
        AuditHeadMismatch {
            expected_seq: 4,
            expected_hash: d(1),
            found_seq: 5,
            found_hash: d(2),
        }
        .into(),
    ]
}
