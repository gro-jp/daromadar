//! Red-team rows of spec 14 §10 that `daromadar-audit` proves in the fast tier at M2: SEC-AUD-01 to SEC-AUD-04.
//! Each runs the real path: `MemAuditLog` appends, the checkpoint writer's unsigned checkpoints in a
//! `MemCheckpointStore`, tampering through `MemAuditLog::tamper` (spec 14 ADV-04a), and `verify_workspace`.

use serde_json::json;

use crate::report::FindingCode;
use crate::test_support::{Scenario, codes};
use crate::{Severity, VerifyExit};

fn error_seqs(r: &crate::VerifyReport) -> Vec<u64> {
    r.findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .filter_map(|f| f.seq)
        .collect()
}

/// SEC-AUD-01: modify a payload, an `event_type` or a timestamp: verify fails at that seq.
#[test]
fn sec_aud_01_modified_payload_type_or_time_fails_at_that_seq() {
    let edits: [fn(&mut crate::StoredEntry); 3] = [
        |e| e.payload["reason_code"] = json!("edited"),
        |e| e.header.event_type = "run.created".into(),
        |e| e.header.recorded_at_ms -= 7,
    ];
    for (i, edit) in edits.into_iter().enumerate() {
        let mut s = Scenario::new();
        s.append(8);
        s.checkpoint();
        assert_eq!(s.verify().exit(), VerifyExit::Ok);
        assert!(s.log.tamper().edit_entry(s.ws, 5, edit));
        let r = s.verify();
        assert_eq!(r.exit().code(), 9, "edit {i}");
        assert!(
            !error_seqs(&r).is_empty() && error_seqs(&r).iter().all(|&q| q == 5),
            "edit {i}: {:?}",
            r.findings
        );
    }
}

/// SEC-AUD-02: delete or insert a row: a gap or hash mismatch is reported.
#[test]
fn sec_aud_02_deleted_or_inserted_row_reported() {
    let mut s = Scenario::new();
    s.append(6);
    assert!(s.log.tamper().delete_entry(s.ws, 4));
    let r = s.verify();
    assert_eq!(r.exit(), VerifyExit::VerifyFailed);
    assert_eq!(codes(&r)[..2], ["SEQ_GAP", "PREV_HASH_MISMATCH"]);
    assert_eq!((r.findings[0].seq, r.findings[1].seq), (Some(4), Some(5)));

    // An inserted row: a well-formed second seq 5, sealed onto seq 4 and stored after the genuine one.
    let mut s = Scenario::new();
    s.append(6);
    let mut forged = s.entries()[4].clone();
    forged.payload["reason_code"] = json!("inserted");
    forged.header.payload_hash =
        crate::payload_hash(&forged.header.event_type, 1, &forged.payload).unwrap();
    forged.header.entry_hash = crate::entry_hash(&forged.header.entry_header());
    assert!(s.log.tamper().insert_entry(s.ws, forged));
    let r = s.verify();
    assert_eq!(r.exit().code(), 9);
    assert!(
        r.findings_with(FindingCode::SeqDuplicate)
            .any(|f| f.seq == Some(6)),
        "{:?}",
        r.findings
    );
    assert!(
        r.findings_with(FindingCode::PrevHashMismatch)
            .any(|f| f.seq == Some(5))
    );
}

/// SEC-AUD-03: a consistent rewrite at or before seq N, the newest checkpoint #k's seq: `CHECKPOINT_HASH_MISMATCH`
/// at #k, exit 9. The checkpoint is unsigned, as every checkpoint is before `m4-telemetry`.
#[test]
fn sec_aud_03_consistent_rewrite_before_newest_checkpoint_detected() {
    let mut s = Scenario::new();
    s.append(12);
    s.checkpoint();
    s.append(12);
    let k = s.checkpoint();
    s.append(4);
    for at in [k.seq, k.seq - 1, k.seq - 9] {
        let mut t = Scenario::new();
        t.append(12);
        t.checkpoint();
        t.append(12);
        assert_eq!(t.checkpoint(), k);
        t.append(4);
        t.rewrite_from(at);
        let r = t.verify();
        assert_eq!(r.exit().code(), 9, "rewrite at {at}");
        assert_eq!(
            codes(&r),
            [
                "CHECKPOINT_HASH_MISMATCH",
                "NO_CHECKPOINT",
                "UNSIGNED_CHECKPOINT"
            ]
        );
        assert_eq!(
            (r.findings[0].checkpoint_no, r.findings[0].seq),
            (Some(2), Some(k.seq))
        );
    }
}

/// SEC-AUD-04: a consistent rewrite after the newest checkpoint #k at seq N is not detected: exit 0, `db_only_tail
/// = (N+1, head)`, `unanchored_tail = (1, head)`, warnings `NO_CHECKPOINT` and `UNSIGNED_CHECKPOINT` (documents
/// spec 14 R-08).
#[test]
fn sec_aud_04_consistent_rewrite_after_newest_checkpoint_not_detected() {
    let mut s = Scenario::new();
    s.append(12);
    let k = s.checkpoint();
    s.append(6);
    let head = s.chain().head.seq;
    s.rewrite_from(k.seq + 1);
    s.rewrite_from(head);
    let r = s.verify();
    assert_eq!(r.exit(), VerifyExit::Ok);
    assert_eq!(r.exit().code(), 0);
    assert_eq!(codes(&r), ["NO_CHECKPOINT", "UNSIGNED_CHECKPOINT"]);
    assert_eq!(r.db_only_tail, Some((k.seq + 1, head)));
    assert_eq!(r.unanchored_tail, Some((1, head)));
    assert_eq!(r.anchor, None);
    assert_eq!(
        r.unsigned_anchor.map(|a| (a.checkpoint_no, a.seq)),
        Some((1, k.seq))
    );
    let text = r.to_text();
    assert!(text.contains("a writer of the database and <data>/checkpoints is not detected"));
    assert!(text.contains(&format!("tail         seq {}..{head} ", k.seq + 1)));
}
