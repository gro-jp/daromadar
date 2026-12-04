//! Report tests (spec 08 Tests, "Verify output"): text and `--json` snapshots, the exit codes 0 / 9 / 12 / 2, the
//! severities and the findings cap.
//!
//! The snapshots are golden files in `testdata/verify/`, compared whole. They are not insta snapshots, because
//! insta runs `cargo metadata` in every test process to find the workspace, which alone takes longer than the fast
//! tier's 100 ms per test (spec 11 §5.1).

use super::*;
use crate::VerifyError;
use crate::test_support::Scenario;

/// Compares `actual` with the golden file `testdata/verify/<name>`. When the change is meant, copy the printed
/// output into the file and review the diff.
#[track_caller]
fn golden(expected: &str, actual: &str, name: &str) {
    assert!(
        expected == actual,
        "testdata/verify/{name} differs; the current output is:\n{actual}<<<end of {name}>>>"
    );
}

/// The M2 case: unsigned checkpoints only, no key.
fn unsigned_scenario() -> Scenario {
    let mut s = Scenario::new();
    s.append(10);
    s.checkpoint();
    s.append(10);
    s.checkpoint();
    s.append(5);
    s
}

#[test]
fn text_unsigned_checkpoints() {
    let text = unsigned_scenario().verify().to_text();
    golden(
        include_str!("../../testdata/verify/text_unsigned_checkpoints.txt"),
        &text,
        "text_unsigned_checkpoints.txt",
    );
}

#[test]
fn text_tamper_found() {
    let s = unsigned_scenario();
    s.rewrite_from(19);
    assert!(
        s.log
            .tamper()
            .edit_entry(s.ws, 3, |e| e.payload["reason_code"] =
                serde_json::json!("x"))
    );
    let r = s.verify();
    assert_eq!(r.exit().code(), 9);
    golden(
        include_str!("../../testdata/verify/text_tamper_found.txt"),
        &r.to_text(),
        "text_tamper_found.txt",
    );
}

#[test]
fn text_no_checkpoint_and_two_chains() {
    let mut s = Scenario::new();
    let other = s.new_chain();
    s.append(2);
    s.append_to(other, 1);
    let reports =
        crate::contract::block_on(crate::verify_all(&*s.log, &*s.files, &Default::default()))
            .unwrap();
    golden(
        include_str!("../../testdata/verify/text_no_checkpoint_and_two_chains.txt"),
        &reports_text(&reports),
        "text_no_checkpoint_and_two_chains.txt",
    );
}

#[test]
fn json_unsigned_checkpoints() {
    let r = unsigned_scenario().verify();
    let json = reports_json(&[r]).unwrap() + "\n";
    golden(
        include_str!("../../testdata/verify/json_unsigned_checkpoints.json"),
        &json,
        "json_unsigned_checkpoints.json",
    );
}

/// The forms of later milestones, built by hand: a signed anchor, compared and unavailable external sources.
#[test]
fn text_signed_anchor_forms() {
    let mut r = unsigned_scenario().verify();
    r.anchor = Some(AnchorInfo {
        checkpoint_no: 1,
        seq: 11,
        signed_at_ms: Some(1_795_948_867_000),
        key_id: Some(HexKeyId([0x5a, 0x1c, 0x09, 0xd2, 0xe4, 0xf3, 0x7b, 0x10])),
        source: CheckpointSource::File,
    });
    r.key_trust = KeyTrust::LocalFile;
    r.external = vec![
        ExternalSourceReport {
            source: ExternalSource::Clickhouse,
            status: ExternalStatus::Compared { rows: 2, behind: 0 },
        },
        ExternalSourceReport {
            source: ExternalSource::Mirror,
            status: ExternalStatus::Unavailable,
        },
    ];
    r.findings.clear();
    (r.error_count, r.warning_count) = (0, 0);
    let both = r.to_text();
    assert!(both.contains("  anchor       checkpoint #1  seq 11  signed 2026-11-29T10:41:07Z  key 5a1c09d2e4f37b10 (file)\n"));
    assert!(both.contains(
        "  tail         seq 23..28 (6 entries) after the newest checkpoint; seq 1..28 not covered"
    ));
    assert!(both.contains(
        "  key trust    local keys.jsonl (trust on first use; a data-dir writer can replace it)\n"
    ));
    assert!(both.contains(
        "  external     clickhouse: 2 checkpoints compared, 0 behind; mirror: unavailable\n"
    ));
    assert!(both.contains("  findings     none\n"));
    assert!(both.contains(
        "OK: tamper-evident through seq 11; a database-only writer is detected through seq 22\n"
    ));
    r.unsigned_anchor = None;
    r.unanchored_tail = Some((12, 28));
    let signed = r.to_text();
    assert!(
        signed.contains(
            "  tail         seq 12..28 (17 entries) not covered by a signed checkpoint\n"
        )
    );
    assert!(signed.contains("  result       OK: tamper-evident through seq 11\n"));
    r.unanchored_tail = None;
    assert!(
        r.to_text()
            .contains("none: the head is covered by a signed checkpoint")
    );
    for (k, text) in [
        (
            KeyTrust::TrustKeyArgs,
            "--trust-key keys given on the command line",
        ),
        (
            KeyTrust::ExternalFile,
            "--keys file kept outside the data directory",
        ),
    ] {
        assert_eq!(k.text(), text);
    }
    assert_eq!(utc_text(-1_000), "1969-12-31T23:59:59Z");
    assert_eq!(utc_text(951_782_400_000), "2000-02-29T00:00:00Z");
}

#[test]
fn exit_codes_0_9_12_2() {
    let s = unsigned_scenario();
    let ok = s.verify();
    assert_eq!(VerifyExit::of(std::slice::from_ref(&ok)).code(), 0);
    s.log
        .tamper()
        .edit_entry(s.ws, 2, |e| e.header.recorded_at_ms += 1);
    let bad = s.verify();
    assert_eq!(VerifyExit::of(&[ok, bad]).code(), 9);
    assert_eq!(VerifyExit::of(&[]), VerifyExit::Ok);
    assert_eq!(VerifyError::CheckpointDirMissing.exit().code(), 12);
    assert_eq!(VerifyError::NotYet { flag: "--keys" }.exit().code(), 2);
}

#[test]
fn severities_and_cap() {
    let warnings: Vec<_> = FindingCode::ALL
        .iter()
        .filter(|c| c.severity() == Severity::Warning)
        .map(|c| c.as_str())
        .collect();
    assert_eq!(
        warnings,
        [
            "UNKNOWN_EVENT_TYPE",
            "UNSIGNED_CHECKPOINT",
            "NO_CHECKPOINT",
            "EXTERNAL_UNAVAILABLE",
            "SUPERSEDED_BY_RESTORE"
        ]
    );
    assert_eq!(FindingCode::ALL.len(), 27);
    let mut f = Findings::default();
    for _ in 0..MAX_FINDINGS + 3 {
        f.add(FindingCode::SeqGap, Some(1), None, "x");
    }
    f.add(FindingCode::NoCheckpoint, None, None, "");
    assert_eq!(
        (f.list.len(), f.errors, f.warnings),
        (MAX_FINDINGS, 1_003, 1)
    );
    let finding = Finding::new(FindingCode::CheckpointHashMismatch, Some(4), Some(2), "d");
    assert_eq!(
        finding_text(&finding),
        "CHECKPOINT_HASH_MISMATCH checkpoint #2 seq 4: d"
    );
    assert_eq!(
        finding_text(&Finding::new(FindingCode::HeadMismatch, None, None, "")),
        "HEAD_MISMATCH"
    );
}
