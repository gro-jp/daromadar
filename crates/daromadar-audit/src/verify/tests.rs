//! Verifier tests (spec 08 Tests, fast tier, M2 part): the unsigned-checkpoint cases, the checkpoint findings, the
//! entry and purge findings, the proptest; the slow tier repeats the proptest at 10,000 cases and verifies a
//! 1,000,000-entry chain.

use std::sync::{Arc, Mutex, OnceLock};

use daromadar_types::{ActorId, RunId, WorkspaceId};
use proptest::prelude::*;
use serde_json::{Value, json};
use uuid::Uuid;

use super::*;
use crate::contract::block_on;
use crate::report::{FindingCode, Severity};
use crate::test_support::{START_MS, Scenario, codes};
use crate::{
    AuditReceipt, AuditTarget, ChainHead, CheckpointSig, MAX_FINDINGS, NewAuditEvent, PurgeReason,
    SealedEntryHeader, VerifyExit,
};

fn sig() -> CheckpointSig {
    CheckpointSig {
        public_key: [0x21; 32],
        key_id: [0x30; 8],
        signed_at_ms: START_MS + 99,
        sig: [0x3f; 64],
    }
}

fn has(r: &VerifyReport, code: FindingCode, seq: Option<u64>, no: Option<u64>) -> bool {
    r.findings.iter().any(|f| {
        f.code == code && (seq.is_none() || f.seq == seq) && (no.is_none() || f.checkpoint_no == no)
    })
}

/// Ten events, checkpoint #1, ten events, checkpoint #2, five events: #2 anchors seq 22 and the head is 28.
fn two_checkpoints() -> (Scenario, Checkpoint) {
    let mut s = Scenario::new();
    s.append(10);
    s.checkpoint();
    s.append(10);
    let cp2 = s.checkpoint();
    s.append(5);
    (s, cp2)
}

#[test]
fn verify_unsigned_checkpoints_without_keys_exit_0() {
    // Only unsigned checkpoints and no keys.jsonl: exit 0, key trust none, the two warnings, the anchors and tails.
    let (s, cp2) = two_checkpoints();
    let n = cp2.seq;
    let r = s.verify();
    assert_eq!(r.exit(), VerifyExit::Ok);
    assert_eq!(r.exit().code(), 0);
    assert_eq!(r.key_trust, KeyTrust::None);
    assert!(
        r.to_text()
            .contains("key trust    none (no signing key yet)")
    );
    assert_eq!(codes(&r), ["NO_CHECKPOINT", "UNSIGNED_CHECKPOINT"]);
    assert_eq!(r.anchor, None);
    let u = r.unsigned_anchor.unwrap();
    assert_eq!((u.checkpoint_no, u.seq), (2, n));
    assert_eq!(r.head_seq, n + 1 + 5);
    assert_eq!(r.db_only_tail, Some((n + 1, r.head_seq)));
    assert_eq!(r.unanchored_tail, Some((1, r.head_seq)));
    assert_eq!(r.pending_checkpoints, 2);

    // A consistent rewrite at or before seq N: CHECKPOINT_HASH_MISMATCH at #2, exit 9.
    let (s, _) = two_checkpoints();
    s.rewrite_from(n - 3);
    let r = s.verify();
    assert_eq!(r.exit().code(), 9);
    assert!(has(
        &r,
        FindingCode::CheckpointHashMismatch,
        Some(n),
        Some(2)
    ));
    assert_eq!(r.error_count, 1, "{:?}", r.findings);

    // A consistent rewrite after seq N only: not detected.
    let (s, _) = two_checkpoints();
    s.rewrite_from(n + 2);
    let r = s.verify();
    assert_eq!(r.exit(), VerifyExit::Ok);
    assert_eq!(r.db_only_tail, Some((n + 1, r.head_seq)));

    // No checkpoint at all and no checkpoint directory: exit 0.
    let mut s = Scenario::new();
    s.append(3);
    s.files.set_directory_present(false);
    let r = s.verify();
    assert_eq!(r.exit(), VerifyExit::Ok);
    assert_eq!(codes(&r), ["NO_CHECKPOINT"]);
    assert_eq!((r.unsigned_anchor, r.db_only_tail), (None, Some((1, 4))));

    // The directory missing while last_checkpoint_no > 0: exit 12.
    let (s, _) = two_checkpoints();
    s.files.set_directory_present(false);
    let err = s.verify_with(&VerifyOptions::default()).unwrap_err();
    assert!(matches!(err, VerifyError::CheckpointDirMissing));
    assert_eq!(err.exit().code(), 12);
}

#[test]
fn verify_signed_line_before_signing_is_key_unknown() {
    // A signed file line.
    let mut s = Scenario::new();
    s.append(3);
    let cp = s.checkpoint();
    let signed = Checkpoint {
        signature: Some(sig()),
        ..cp.clone()
    };
    let line = CheckpointLine::new(&signed).unwrap();
    assert_eq!(
        line.digest,
        cp.digest().unwrap(),
        "the signature is not in the digest"
    );
    s.files.set_lines(s.ws, vec![line.encode().unwrap()]);
    let r = s.verify();
    assert_eq!(r.exit().code(), 9);
    assert!(has(&r, FindingCode::CheckpointKeyUnknown, None, Some(1)));
    assert!(r.unsigned_anchor.is_none());

    // A signed database row under an unsigned line.
    let mut s = Scenario::new();
    s.append(3);
    s.checkpoint();
    block_on(
        s.log
            .set_checkpoint_signature(s.chain().chain_id, 1, &sig()),
    )
    .unwrap();
    let r = s.verify();
    assert_eq!(r.exit(), VerifyExit::VerifyFailed);
    assert_eq!(
        r.findings_with(FindingCode::CheckpointKeyUnknown).count(),
        1
    );
    assert!(has(&r, FindingCode::CheckpointDbMismatch, None, Some(1)));

    // --keys, --trust-key and --mirror-dir exit 2 naming m4-telemetry.
    let cases = [
        (
            "--keys",
            VerifyOptions {
                keys_file: Some("/mnt/keys.jsonl".into()),
                ..VerifyOptions::default()
            },
        ),
        (
            "--trust-key",
            VerifyOptions {
                trust_keys: vec!["21".repeat(32)],
                ..VerifyOptions::default()
            },
        ),
        (
            "--mirror-dir",
            VerifyOptions {
                mirror_dir: Some("/mnt/m".into()),
                ..VerifyOptions::default()
            },
        ),
    ];
    for (flag, opts) in cases {
        let err = s.verify_with(&opts).unwrap_err();
        assert_eq!(err.exit(), VerifyExit::Usage);
        assert_eq!(err.exit().code(), 2);
        assert_eq!(
            err.to_string(),
            format!("{flag} is accepted from milestone m4-telemetry")
        );
        let err = block_on(verify_all(&*s.log, &*s.files, &opts)).unwrap_err();
        assert_eq!(err.exit().code(), 2);
    }
}

/// A chain built directly, with `event_type(i)` for entry `i` (seq `i + 1`) and payload `{"n": i}`.
fn built_chain(
    n: usize,
    event_type: impl Fn(usize) -> &'static str,
) -> (ChainInfo, Vec<StoredEntry>) {
    let chain_id = Uuid::from_u128(0xc4a1);
    let ws = WorkspaceId::from(Uuid::from_u128(0x5a));
    let genesis = chain::genesis_hash(chain_id, ws, START_MS);
    let mut prev = genesis;
    let mut entries = Vec::with_capacity(n);
    for i in 0..n {
        let seq = u64::try_from(i).unwrap() + 1;
        let payload = json!({ "n": i });
        let event_type = event_type(i);
        let mut header = SealedEntryHeader {
            chain_id,
            seq,
            recorded_at_ms: START_MS + i64::try_from(seq).unwrap(),
            event_type: event_type.to_owned(),
            run_id: None,
            actor_id: None,
            payload_hash: chain::payload_hash(event_type, 1, &payload).unwrap(),
            prev_hash: prev,
            entry_hash: [0; 32],
        };
        header.entry_hash = chain::entry_hash(&header.entry_header());
        prev = header.entry_hash;
        entries.push(StoredEntry {
            header,
            payload_version: 1,
            payload,
            purged_at_ms: None,
            purge_seq: None,
            purge_reason: None,
            purged_by_actor_id: None,
        });
    }
    let info = info_for(chain_id, ws, genesis, &entries);
    (info, entries)
}

/// The chain row of `entries` (the head is the last entry).
fn info_for(
    chain_id: Uuid,
    ws: WorkspaceId,
    genesis: [u8; 32],
    entries: &[StoredEntry],
) -> ChainInfo {
    let last = entries.last().map(|e| &e.header);
    ChainInfo {
        chain_id,
        workspace_id: ws,
        genesis_hash: genesis,
        created_at_ms: START_MS,
        head: ChainHead {
            chain_id,
            workspace_id: ws,
            seq: last.map_or(0, |h| h.seq),
            hash: last.map_or(genesis, |h| h.entry_hash),
            recorded_at_ms: last.map_or(START_MS, |h| h.recorded_at_ms),
        },
        last_checkpoint_no: 0,
        last_checkpoint_seq: 0,
        last_checkpoint_at_ms: None,
    }
}

fn run(
    info: &ChainInfo,
    entries: &[StoredEntry],
    lines: &[String],
    db: Vec<Checkpoint>,
) -> VerifyReport {
    let mut v = Verifier::new(info, lines, db, &VerifyOptions::default()).unwrap();
    for e in entries {
        v.push(e);
    }
    v.finish()
}

/// `count` unsigned checkpoints of `info`'s chain, chained by digest, anchoring entries of `entries` round-robin.
fn checkpoint_lines(info: &ChainInfo, entries: &[StoredEntry], count: u64) -> Vec<String> {
    let mut prev = None;
    (1..=count)
        .map(|no| {
            let e = &entries[usize::try_from(no).unwrap() % entries.len()].header;
            let cp = Checkpoint {
                chain_id: info.chain_id,
                workspace_id: info.workspace_id,
                checkpoint_no: no,
                seq: e.seq,
                entry_hash: e.entry_hash,
                entry_recorded_at_ms: e.recorded_at_ms,
                created_at_ms: START_MS + 10_000,
                prev_digest: prev,
                signature: None,
            };
            let line = CheckpointLine::new(&cp).unwrap();
            prev = Some(line.digest);
            line.encode().unwrap()
        })
        .collect()
}

/// A chain of `n` entries whose hashes are linked but not real SHA-256 values, with a checkpoint line anchoring its
/// last entry: verified with `--from-checkpoint 1`, which skips the recomputation, so the cap test stays cheap.
fn linked_chain(n: u64, event_type: &str) -> (ChainInfo, Vec<StoredEntry>, String) {
    let (info, _) = built_chain(0, |_| "run.created");
    let fake = |seq: u64| {
        let mut h = [0u8; 32];
        h[..8].copy_from_slice(&seq.to_be_bytes());
        h
    };
    let entries: Vec<StoredEntry> = (1..=n)
        .map(|seq| StoredEntry {
            header: SealedEntryHeader {
                chain_id: info.chain_id,
                seq,
                recorded_at_ms: START_MS,
                event_type: event_type.to_owned(),
                run_id: None,
                actor_id: None,
                payload_hash: [0; 32],
                prev_hash: if seq == 1 {
                    info.genesis_hash
                } else {
                    fake(seq - 1)
                },
                entry_hash: fake(seq),
            },
            payload_version: 1,
            payload: json!({}),
            purged_at_ms: None,
            purge_seq: None,
            purge_reason: None,
            purged_by_actor_id: None,
        })
        .collect();
    let info = info_for(
        info.chain_id,
        info.workspace_id,
        info.genesis_hash,
        &entries,
    );
    let cp = Checkpoint {
        chain_id: info.chain_id,
        workspace_id: info.workspace_id,
        checkpoint_no: 1,
        seq: n,
        entry_hash: fake(n),
        entry_recorded_at_ms: START_MS,
        created_at_ms: START_MS,
        prev_digest: None,
        signature: None,
    };
    let line = CheckpointLine::new(&cp).unwrap().encode().unwrap();
    (info, entries, line)
}

#[test]
fn unsigned_checkpoint_warning_aggregated() {
    // Many unsigned checkpoints: a single UNSIGNED_CHECKPOINT with the count and the range. The slow tier repeats
    // this with spec 08's 2,000 checkpoints.
    let (info, entries) = built_chain(3, |_| "run.status_changed");
    let lines = checkpoint_lines(&info, &entries, 60);
    let r = run(&info, &entries, &lines, Vec::new());
    assert_eq!(codes(&r), ["NO_CHECKPOINT", "UNSIGNED_CHECKPOINT"]);
    let w = r
        .findings_with(FindingCode::UnsignedCheckpoint)
        .next()
        .unwrap();
    assert_eq!(w.detail, "60 checkpoints, #1..#60");
    assert_eq!((r.exit(), r.pending_checkpoints), (VerifyExit::Ok, 60));
    assert_eq!(r.unsigned_anchor.unwrap().checkpoint_no, 60);

    // 1,000 warnings fill the cap; the Error found after it still gives exit 9.
    let (mut info, entries, line) = linked_chain(1_000, "x.unknown");
    info.head.seq += 1;
    let opts = VerifyOptions {
        from_checkpoint: Some(1),
        ..VerifyOptions::default()
    };
    let mut v = Verifier::new(&info, &[line], Vec::new(), &opts).unwrap();
    entries.iter().for_each(|e| v.push(e));
    let r = v.finish();
    assert_eq!(r.findings.len(), MAX_FINDINGS);
    assert!(
        r.findings
            .iter()
            .all(|f| f.code == FindingCode::UnknownEventType)
    );
    assert_eq!((r.error_count, r.warning_count), (1, 1_002));
    assert_eq!(r.exit().code(), 9);
    assert!(r.to_text().contains("; 3 more not listed"));
}

#[test]
fn checkpoint_findings_of_the_m2_list() {
    // Full-suffix recompute after an edit at or below a checkpoint: CHECKPOINT_HASH_MISMATCH.
    let (s, cp2) = two_checkpoints();
    s.rewrite_from(2);
    let r = s.verify();
    assert!(has(&r, FindingCode::CheckpointHashMismatch, None, Some(1)));
    assert!(has(
        &r,
        FindingCode::CheckpointHashMismatch,
        Some(cp2.seq),
        Some(2)
    ));
    assert!(
        !has(&r, FindingCode::PrevHashMismatch, None, None),
        "the rewrite itself is consistent"
    );

    // Truncation below a checkpoint, with the chain row moved back to match: CHECKPOINT_BEYOND_HEAD.
    let (s, cp2) = two_checkpoints();
    let keep = s.entries()[usize::try_from(cp2.seq).unwrap() - 3]
        .header
        .clone();
    let t = s.log.tamper();
    assert!(t.truncate_after(s.ws, keep.seq));
    assert!(t.edit_chain(s.ws, |c| {
        c.head.seq = keep.seq;
        c.head.hash = keep.entry_hash;
    }));
    let r = s.verify();
    assert_eq!(codes(&r)[0], "CHECKPOINT_BEYOND_HEAD", "{:?}", r.findings);
    assert!(has(
        &r,
        FindingCode::CheckpointBeyondHead,
        Some(cp2.seq),
        Some(2)
    ));
    assert_eq!(r.error_count, 1);

    // A broken prev_digest (the line's own digest recomputed): CHECKPOINT_CHAIN_BROKEN.
    let (s, _) = two_checkpoints();
    let mut lines = s.files.lines(s.ws);
    let mut l2 = CheckpointLine::parse(&lines[1]).unwrap().checkpoint;
    l2.prev_digest = Some([7; 32]);
    lines[1] = CheckpointLine::new(&l2).unwrap().encode().unwrap();
    s.files.set_lines(s.ws, lines);
    let r = s.verify();
    let broken: Vec<_> = r
        .findings_with(FindingCode::CheckpointChainBroken)
        .collect();
    assert_eq!(broken.len(), 1);
    assert_eq!(broken[0].checkpoint_no, Some(2));
    assert!(has(&r, FindingCode::CheckpointDbMismatch, None, Some(2)));
    assert_eq!(
        r.unsigned_anchor.unwrap().checkpoint_no,
        1,
        "#2 no longer anchors"
    );

    // A database checkpoint without a file line: CHECKPOINT_FILE_MISSING.
    let (s, _) = two_checkpoints();
    let mut lines = s.files.lines(s.ws);
    lines.pop();
    s.files.set_lines(s.ws, lines);
    let r = s.verify();
    assert_eq!(codes(&r)[0], "CHECKPOINT_FILE_MISSING");
    assert!(has(&r, FindingCode::CheckpointFileMissing, None, Some(2)));
    assert_eq!(r.unsigned_anchor.unwrap().checkpoint_no, 1);
}

#[test]
fn checkpoint_file_problems() {
    let (s, _) = two_checkpoints();
    let lines = s.files.lines(s.ws);
    // A line that does not parse, a second line of #1 with another digest, and a line that skips #3.
    let mut other = CheckpointLine::parse(&lines[0]).unwrap().checkpoint;
    other.created_at_ms += 1;
    let mut skip = CheckpointLine::parse(&lines[1]).unwrap().checkpoint;
    skip.checkpoint_no = 4;
    let edited = vec![
        lines[0].clone(),
        "{not json".to_owned(),
        CheckpointLine::new(&other).unwrap().encode().unwrap(),
        lines[1].clone(),
        CheckpointLine::new(&skip).unwrap().encode().unwrap(),
    ];
    s.files.set_lines(s.ws, edited);
    let r = s.verify();
    let broken: Vec<_> = r
        .findings_with(FindingCode::CheckpointChainBroken)
        .collect();
    assert_eq!(broken.len(), 3, "{broken:?}");
    assert!(
        broken[0]
            .detail
            .starts_with("line 2 of the checkpoint file")
    );
    assert!(
        !broken[0].detail.contains("not json"),
        "the line is never quoted"
    );
    assert_eq!(broken[1].checkpoint_no, Some(1));
    assert_eq!(
        (broken[2].checkpoint_no, broken[2].detail.as_str()),
        (Some(4), "checkpoint #4 follows #2")
    );

    // A line of another chain, a digest that does not recompute, checkpoints that do not start at #1.
    let (s, _) = two_checkpoints();
    let lines = s.files.lines(s.ws);
    let mut foreign = CheckpointLine::parse(&lines[0]).unwrap();
    foreign.checkpoint.chain_id = Uuid::from_u128(9);
    let mut stale = CheckpointLine::parse(&lines[1]).unwrap();
    stale.checkpoint.created_at_ms += 5;
    s.files.set_lines(
        s.ws,
        vec![foreign.encode().unwrap(), stale.encode().unwrap()],
    );
    let r = s.verify();
    let details: Vec<_> = r
        .findings_with(FindingCode::CheckpointChainBroken)
        .map(|f| f.detail.as_str())
        .collect();
    assert_eq!(
        details,
        [
            "the line names another chain",
            "the line's digest does not recompute",
            "the line's digest does not recompute",
            "prev_digest is not the previous checkpoint's digest"
        ],
    );
    let (s, _) = two_checkpoints();
    let lines = s.files.lines(s.ws);
    s.files.set_lines(s.ws, vec![lines[1].clone()]);
    let r = s.verify();
    assert!(
        r.findings
            .iter()
            .any(|f| f.detail == "the checkpoints start at #2, not #1")
    );
}

#[test]
fn entry_findings() {
    let mut s = Scenario::new();
    s.append(6);
    let t = s.log.tamper();
    // Payload row missing at 2; time going back at 4 (rewritten consistently from there).
    assert!(t.edit_entry(s.ws, 2, |e| e.payload = Value::Null));
    assert!(t.edit_entry(s.ws, 4, |e| e.header.recorded_at_ms = START_MS - 1));
    assert!(t.reseal_from(s.ws, 4));
    let r = s.verify();
    assert_eq!(
        codes(&r),
        ["PAYLOAD_MISSING", "TIME_REGRESSION", "NO_CHECKPOINT"]
    );
    assert_eq!((r.findings[0].seq, r.findings[1].seq), (Some(2), Some(4)));

    // A chain row whose head and stored genesis are not the entries'. Step 2 links seq 1 to the recomputed genesis,
    // so the stored one is reported once (spec 08 §8.2 steps 1 and 2).
    let mut s = Scenario::new();
    s.append(2);
    assert!(s.log.tamper().edit_chain(s.ws, |c| {
        c.head.seq += 1;
        c.genesis_hash = [0; 32];
    }));
    let r = s.verify();
    assert_eq!(
        codes(&r),
        ["GENESIS_MISMATCH", "HEAD_MISMATCH", "NO_CHECKPOINT"]
    );
    assert_eq!(r.findings[1].seq, Some(4));

    // The creation time changed instead: the recomputed genesis differs, and so does seq 1's link to it.
    let mut s = Scenario::new();
    s.append(2);
    assert!(s.log.tamper().edit_chain(s.ws, |c| c.created_at_ms += 1));
    let r = s.verify();
    assert_eq!(
        codes(&r),
        ["GENESIS_MISMATCH", "PREV_HASH_MISMATCH", "NO_CHECKPOINT"]
    );
    assert_eq!(r.findings[1].seq, Some(1));

    // An event type outside the catalogue is a warning, still hashed.
    let (info, entries) = built_chain(2, |i| if i == 0 { "run.created" } else { "x.unknown" });
    let r = run(&info, &entries, &[], Vec::new());
    assert_eq!(codes(&r), ["UNKNOWN_EVENT_TYPE", "NO_CHECKPOINT"]);
    assert_eq!(r.findings[0].severity, Severity::Warning);
    assert_eq!(r.exit(), VerifyExit::Ok);
}

#[test]
fn from_checkpoint_skips_rehashing_below_it() {
    let mut s = Scenario::new();
    s.append(5);
    s.checkpoint();
    s.append(2);
    assert!(
        s.log
            .tamper()
            .edit_entry(s.ws, 3, |e| e.payload["reason_code"] = json!("x"))
    );
    let from = VerifyOptions {
        from_checkpoint: Some(1),
        ..VerifyOptions::default()
    };
    assert!(has(
        &s.verify(),
        FindingCode::PayloadHashMismatch,
        Some(3),
        None
    ));
    let r = s.verify_with(&from).unwrap();
    assert_eq!(r.error_count, 0, "{:?}", r.findings);
    // Links below it are still checked.
    assert!(s.log.tamper().delete_entry(s.ws, 2));
    assert!(has(
        &s.verify_with(&from).unwrap(),
        FindingCode::SeqGap,
        Some(2),
        None
    ));
    let err = s
        .verify_with(&VerifyOptions {
            from_checkpoint: Some(7),
            ..VerifyOptions::default()
        })
        .unwrap_err();
    assert!(matches!(err, VerifyError::UnknownCheckpoint(7)));
    assert_eq!(err.exit(), VerifyExit::Usage);
}

/// A purged entry at seq 2 (scan 1), then a second purge of it (scan 2): the records are at seqs 4 and 5.
fn purged_twice() -> Scenario {
    let mut s = Scenario::new();
    s.append(2);
    let by = ActorId::from(Uuid::from_u128(0xa11c));
    for scan in [1u128, 2] {
        let mut redacted = s.entries()[1].payload.clone();
        redacted["reason_code"] = json!(format!("[purged {scan}]"));
        redacted["_purged"] = json!(true);
        block_on(s.log.purge_payload(
            s.ws,
            2,
            redacted,
            PurgeReason::Operator,
            Some(Uuid::from_u128(scan)),
            by,
        ))
        .unwrap();
    }
    s
}

#[test]
fn purge_findings() {
    let s = purged_twice();
    let r = s.verify();
    assert_eq!((r.error_count, r.purged_payloads), (0, 1));
    assert!(r.to_text().contains("(1 payloads purged)"));

    // A purge whose record is not a purge record (the entry at seq 3 is a status change).
    let s = purged_twice();
    assert!(
        s.log
            .tamper()
            .edit_entry(s.ws, 2, |e| e.purge_seq = Some(3))
    );
    let r = s.verify();
    assert!(has(&r, FindingCode::PurgeWithoutRecord, Some(2), None));
    assert_eq!(r.error_count, 1);

    // A record with the wrong target_payload_hash (rewritten consistently).
    let s = purged_twice();
    assert!(
        s.log
            .tamper()
            .edit_entry(s.ws, 5, |e| e.payload["target_payload_hash"] =
                json!("ab".repeat(32)))
    );
    assert!(s.log.tamper().reseal_from(s.ws, 5));
    let r = s.verify();
    assert_eq!(codes(&r), ["PURGE_WITHOUT_RECORD", "NO_CHECKPOINT"]);

    // A prior_purge_seq that names a non-purge entry, or a missing one.
    for prior in [3u64, 4] {
        let s = purged_twice();
        assert!(
            s.log
                .tamper()
                .edit_entry(s.ws, 5, |e| e.payload["prior_purge_seq"] = json!(prior))
        );
        assert!(s.log.tamper().reseal_from(s.ws, 5));
        if prior == 4 {
            assert!(s.log.tamper().delete_entry(s.ws, 4));
        }
        let r = s.verify();
        assert!(
            has(&r, FindingCode::PurgeWithoutRecord, Some(2), None),
            "{prior}: {:?}",
            r.findings
        );
    }

    // A prior_purge_seq that is not lower than the record naming it.
    let s = purged_twice();
    assert!(
        s.log
            .tamper()
            .edit_entry(s.ws, 5, |e| e.payload["prior_purge_seq"] = json!(5))
    );
    assert!(s.log.tamper().reseal_from(s.ws, 5));
    assert!(has(
        &s.verify(),
        FindingCode::PurgeWithoutRecord,
        Some(2),
        None
    ));

    // A purged payload changed afterwards.
    let s = purged_twice();
    assert!(
        s.log
            .tamper()
            .edit_entry(s.ws, 2, |e| e.payload["extra"] = json!(1))
    );
    let r = s.verify();
    assert_eq!(codes(&r), ["PURGED_PAYLOAD_MISMATCH", "NO_CHECKPOINT"]);
    assert_eq!(r.findings[0].seq, Some(2));
}

#[test]
fn verify_all_and_error_exits() {
    let mut s = Scenario::new();
    let other = s.new_chain();
    s.append_to(other, 2);
    let reports = block_on(verify_all(&*s.log, &*s.files, &VerifyOptions::default())).unwrap();
    assert_eq!(reports.len(), 2);
    assert!(
        reports
            .iter()
            .any(|r| r.workspace_id == other && r.head_seq == 3)
    );
    assert_eq!(VerifyExit::of(&reports), VerifyExit::Ok);
    let unknown = WorkspaceId::from(Uuid::from_u128(77));
    let err = block_on(verify_workspace(
        &*s.log,
        &*s.files,
        unknown,
        &VerifyOptions::default(),
    ))
    .unwrap_err();
    assert_eq!(
        (err.exit(), err.to_string()),
        (
            VerifyExit::Usage,
            format!("workspace {unknown} has no audit chain")
        )
    );
    let store = VerifyError::Store(AuditError::Storage("connection refused".into()));
    assert_eq!(store.exit().code(), 12);
    let file = VerifyError::File(io::Error::from(io::ErrorKind::PermissionDenied));
    assert_eq!(file.exit().code(), 12);
}

/// An `AuditLog` over a scenario's `MemAuditLog` that appends while the verifier reads, as a running daemon does:
/// one event commits before each page is read and, with `after_page`, one more after it, until `events` runs out.
/// It counts the chain row reads.
struct BusyLog {
    log: Arc<dyn AuditLog>,
    events: Mutex<Vec<NewAuditEvent>>,
    after_page: bool,
    chain_reads: Mutex<u32>,
}

impl BusyLog {
    fn new(s: &Scenario, events: usize, after_page: bool) -> BusyLog {
        BusyLog {
            log: s.log.clone(),
            events: Mutex::new((0..events).map(|i| s.event(1_000 + i)).collect()),
            after_page,
            chain_reads: Mutex::new(0),
        }
    }

    fn chain_reads(&self) -> u32 {
        *self.chain_reads.lock().unwrap()
    }

    async fn append_one(&self, ws: WorkspaceId) -> Result<(), AuditError> {
        let next = self.events.lock().unwrap().pop();
        if let Some(event) = next {
            self.log
                .append(AuditTarget::Workspace(ws), vec![event])
                .await?;
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl AuditLog for BusyLog {
    async fn append(
        &self,
        target: AuditTarget,
        events: Vec<NewAuditEvent>,
    ) -> Result<Vec<AuditReceipt>, AuditError> {
        self.log.append(target, events).await
    }
    async fn ensure_chain(&self, ws: WorkspaceId) -> Result<ChainHead, AuditError> {
        self.log.ensure_chain(ws).await
    }
    async fn head(&self, ws: WorkspaceId) -> Result<ChainHead, AuditError> {
        self.log.head(ws).await
    }
    async fn chain(&self, ws: WorkspaceId) -> Result<ChainInfo, AuditError> {
        *self.chain_reads.lock().unwrap() += 1;
        self.log.chain(ws).await
    }
    async fn read_range(
        &self,
        ws: WorkspaceId,
        from_seq: u64,
        limit: u32,
    ) -> Result<Vec<StoredEntry>, AuditError> {
        self.append_one(ws).await?;
        let page = self.log.read_range(ws, from_seq, limit).await?;
        if self.after_page {
            self.append_one(ws).await?;
        }
        Ok(page)
    }
    async fn put_checkpoint(&self, cp: &Checkpoint) -> Result<AuditReceipt, AuditError> {
        self.log.put_checkpoint(cp).await
    }
    async fn set_checkpoint_signature(
        &self,
        chain_id: Uuid,
        no: u64,
        sig: &CheckpointSig,
    ) -> Result<AuditReceipt, AuditError> {
        self.log.set_checkpoint_signature(chain_id, no, sig).await
    }
    async fn checkpoints(
        &self,
        ws: WorkspaceId,
        from_no: u64,
    ) -> Result<Vec<Checkpoint>, AuditError> {
        self.log.checkpoints(ws, from_no).await
    }
    async fn purge_payload(
        &self,
        ws: WorkspaceId,
        target_seq: u64,
        redacted: Value,
        reason: PurgeReason,
        scan_id: Option<Uuid>,
        by: ActorId,
    ) -> Result<AuditReceipt, AuditError> {
        self.log
            .purge_payload(ws, target_seq, redacted, reason, scan_id, by)
            .await
    }
    async fn workspaces(&self) -> Result<Vec<WorkspaceId>, AuditError> {
        self.log.workspaces().await
    }
}

#[test]
fn appends_during_verify_are_not_head_mismatch() {
    let verify = |log: &BusyLog, s: &Scenario| {
        block_on(verify_workspace(
            log,
            &*s.files,
            s.ws,
            &VerifyOptions::default(),
        ))
        .unwrap()
    };
    // Seqs 1 to 4, checkpoint #1 at seq 4, its audit.checkpoint_written at seq 5. An event commits after the chain
    // row is read and before the entries are: the row is read again.
    let mut s = Scenario::new();
    s.append(3);
    s.checkpoint();
    let busy = BusyLog::new(&s, 1, false);
    let r = verify(&busy, &s);
    assert_eq!(r.error_count, 0, "{:?}", r.findings);
    assert_eq!((r.head_seq, r.entries_checked), (6, 6));
    assert_eq!(busy.chain_reads(), 2);

    // Another one commits before that second read: the entries after the last one read are streamed too.
    let busy = BusyLog::new(&s, 2, true);
    let r = verify(&busy, &s);
    assert_eq!(r.error_count, 0, "{:?}", r.findings);
    assert_eq!((r.head_seq, r.entries_checked), (8, 8));
    assert_eq!(busy.chain_reads(), 2);

    // Appends that never stop: the row is read again HEAD_REREADS times, then the entries past its head are
    // HEAD_MISMATCH.
    let busy = BusyLog::new(&s, 20, true);
    let r = verify(&busy, &s);
    assert_eq!(busy.chain_reads(), 1 + HEAD_REREADS);
    assert_eq!(
        codes(&r),
        ["HEAD_MISMATCH", "NO_CHECKPOINT", "UNSIGNED_CHECKPOINT"]
    );
    assert_eq!(r.findings[0].seq, Some(r.head_seq - 1));
}

#[test]
fn tail_appended_without_moving_the_chain_row_is_head_mismatch() {
    // A well-formed entry sealed onto the head and stored, with the chain row's head left where it was: reading the
    // row again does not hide it.
    let mut s = Scenario::new();
    s.append(3);
    let head = s.chain().head;
    let t = s.log.tamper();
    t.append_foreign(s.ws, s.event(99)).unwrap();
    assert!(t.edit_chain(s.ws, |c| c.head = head));
    let r = s.verify();
    assert_eq!(codes(&r), ["HEAD_MISMATCH", "NO_CHECKPOINT"]);
    assert_eq!(
        (r.findings[0].seq, r.head_seq),
        (Some(head.seq), head.seq + 1)
    );
}

/// A chain of 32 (fast tier) or 500 (slow tier) entries, built once per test process; the proptests take prefixes
/// of it.
fn base(max: usize) -> &'static (ChainInfo, Vec<StoredEntry>) {
    static SMALL: OnceLock<(ChainInfo, Vec<StoredEntry>)> = OnceLock::new();
    static LARGE: OnceLock<(ChainInfo, Vec<StoredEntry>)> = OnceLock::new();
    let (cell, len) = if max <= 32 {
        (&SMALL, 32)
    } else {
        (&LARGE, 500)
    };
    cell.get_or_init(|| built_chain(len, |_| "run.status_changed"))
}

/// The first `n` entries of the base chain of `max` entries, and their chain row.
fn prefix(n: usize, max: usize) -> (ChainInfo, Vec<StoredEntry>) {
    let (info, entries) = base(max);
    let entries = entries[..n].to_vec();
    (
        info_for(
            info.chain_id,
            info.workspace_id,
            info.genesis_hash,
            &entries,
        ),
        entries,
    )
}

/// One mutation of one header field or of the payload (spec 08 Tests, verifier proptest).
fn mutate(e: &mut StoredEntry, field: u8, n: usize) {
    let h = &mut e.header;
    match field {
        0 => {
            h.seq = if h.seq > 1 {
                h.seq - 1
            } else {
                u64::try_from(n).unwrap() + 2
            }
        }
        1 => h.recorded_at_ms += 1,
        2 => h.event_type = "run.created".into(),
        3 => h.run_id = Some(RunId::from(Uuid::from_u128(3))),
        4 => h.actor_id = Some(ActorId::from(Uuid::from_u128(4))),
        5 => h.payload_hash[0] ^= 1,
        6 => h.prev_hash[31] ^= 1,
        7 => h.entry_hash[5] ^= 1,
        8 => h.chain_id = Uuid::from_u128(8),
        _ => e.payload["n"] = json!(-1),
    }
}

fn error_at(r: &VerifyReport, seq: u64) -> bool {
    r.findings
        .iter()
        .any(|f| f.severity == Severity::Error && f.seq == Some(seq))
}

/// `cases` cases; a failing case is saved under `proptest-regressions/`, which is committed (spec 11 §5.1).
fn proptest_cases(cases: u32) -> ProptestConfig {
    ProptestConfig::with_cases(cases)
}

/// The four properties of spec 08's verifier proptest, over chains of up to `max` entries.
macro_rules! verifier_properties {
    ($cases:expr, $max:expr) => {
        proptest! {
            #![proptest_config(proptest_cases($cases))]

            #[test]
            fn proptest_random_chains_verify_clean(n in 1usize..=$max) {
                let (info, entries) = prefix(n, $max);
                let r = run(&info, &entries, &[], Vec::new());
                prop_assert_eq!(r.error_count, 0);
                prop_assert_eq!(r.head_seq, u64::try_from(n).unwrap());
            }

            #[test]
            fn proptest_single_mutation_found_at_its_seq(
                n in 1usize..=$max, at in any::<prop::sample::Index>(), field in 0u8..10,
            ) {
                let (info, mut entries) = prefix(n, $max);
                let k = at.index(n);
                mutate(&mut entries[k], field, n);
                let r = run(&info, &entries, &[], Vec::new());
                prop_assert!(error_at(&r, u64::try_from(k).unwrap() + 1), "field {} at {}: {:?}", field, k, r.findings);
            }

            #[test]
            fn proptest_deleted_middle_entry_is_seq_gap(n in 3usize..=$max, at in any::<prop::sample::Index>()) {
                let (info, mut entries) = prefix(n, $max);
                let k = 1 + at.index(n - 2);
                entries.remove(k);
                let r = run(&info, &entries, &[], Vec::new());
                prop_assert!(has(&r, FindingCode::SeqGap, Some(u64::try_from(k).unwrap() + 1), None));
            }

            #[test]
            fn proptest_swapped_entries_are_prev_hash_mismatch(
                n in 2usize..=$max, a in any::<prop::sample::Index>(), b in any::<prop::sample::Index>(),
            ) {
                let (info, mut entries) = prefix(n, $max);
                let (i, j) = (a.index(n), b.index(n));
                prop_assume!(i != j);
                entries.swap(i, j);
                let r = run(&info, &entries, &[], Vec::new());
                prop_assert!(has(&r, FindingCode::PrevHashMismatch, None, None));
            }
        }
    };
}

// The fast tier keeps each property under its 100 ms budget (spec 11 §5.1: 32 cases, chains of up to 32 entries);
// the slow tier runs spec 08's parameters (256 cases, chains of 1..500) and the 10,000-case mutation run.
verifier_properties!(32, 32);

mod slow {
    use super::*;

    mod spec_parameters {
        use super::*;
        verifier_properties!(256, 500);
    }

    proptest! {
        #![proptest_config(proptest_cases(10_000))]

        #[test]
        fn proptest_mutation_detection_10k(n in 1usize..=500, at in any::<prop::sample::Index>(), field in 0u8..10) {
            let (info, mut entries) = prefix(n, 500);
            let k = at.index(n);
            mutate(&mut entries[k], field, n);
            let r = run(&info, &entries, &[], Vec::new());
            prop_assert!(error_at(&r, u64::try_from(k).unwrap() + 1), "field {} at {}: {:?}", field, k, r.findings);
        }
    }

    /// Spec 08's numbers: 2,000 unsigned checkpoints give one `UNSIGNED_CHECKPOINT` with the count and the range.
    #[test]
    fn unsigned_checkpoint_warning_aggregated_2000() {
        let (info, entries) = built_chain(3, |_| "run.status_changed");
        let lines = checkpoint_lines(&info, &entries, 2_000);
        let r = run(&info, &entries, &lines, Vec::new());
        assert_eq!(codes(&r), ["NO_CHECKPOINT", "UNSIGNED_CHECKPOINT"]);
        let w = r
            .findings_with(FindingCode::UnsignedCheckpoint)
            .next()
            .unwrap();
        assert_eq!(w.detail, "2000 checkpoints, #1..#2000");
        assert_eq!((r.exit(), r.pending_checkpoints), (VerifyExit::Ok, 2_000));
    }

    /// A 1,000,000-entry chain, generated and verified page by page as `verify_workspace` streams it (spec 08
    /// Tests, slow tier; also the §8.2 throughput measurement).
    #[test]
    fn million_entry_chain_verifies() {
        const N: u64 = 1_000_000;
        let chain_id = Uuid::from_u128(0xc4a1);
        let ws = WorkspaceId::from(Uuid::from_u128(0x5a));
        let genesis = chain::genesis_hash(chain_id, ws, START_MS);
        let mut prev = genesis;
        let mut v = Verifier::new(
            &info_for(chain_id, ws, genesis, &[]),
            &[],
            Vec::new(),
            &VerifyOptions::default(),
        )
        .unwrap();
        let mut page = Vec::with_capacity(usize::try_from(PAGE_SIZE).unwrap());
        for seq in 1..=N {
            let payload = json!({ "n": seq });
            let mut header = SealedEntryHeader {
                chain_id,
                seq,
                recorded_at_ms: START_MS,
                event_type: "run.status_changed".into(),
                run_id: None,
                actor_id: None,
                payload_hash: chain::payload_hash("run.status_changed", 1, &payload).unwrap(),
                prev_hash: prev,
                entry_hash: [0; 32],
            };
            header.entry_hash = chain::entry_hash(&header.entry_header());
            prev = header.entry_hash;
            page.push(StoredEntry {
                header,
                payload_version: 1,
                payload,
                purged_at_ms: None,
                purge_seq: None,
                purge_reason: None,
                purged_by_actor_id: None,
            });
            if page.len() == page.capacity() {
                page.drain(..).for_each(|e| v.push(&e));
            }
        }
        page.drain(..).for_each(|e| v.push(&e));
        // The chain row, known only now that the chain is generated.
        v.set_head(ChainHead {
            chain_id,
            workspace_id: ws,
            seq: N,
            hash: prev,
            recorded_at_ms: START_MS,
        });
        let r = v.finish();
        assert_eq!((r.error_count, r.entries_checked, r.head_seq), (0, N, N));
    }

    /// `verify_workspace` pages through a chain longer than one page.
    #[test]
    fn verify_workspace_pages_through_long_chains() {
        let mut s = Scenario::new();
        let n = usize::try_from(PAGE_SIZE).unwrap() * 2 + 5;
        s.append(n);
        let r = s.verify();
        assert_eq!(
            (r.error_count, r.entries_checked),
            (0, u64::try_from(n).unwrap() + 1)
        );
    }
}
