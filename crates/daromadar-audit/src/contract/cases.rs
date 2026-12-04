//! Cases 1 to 10 of spec 08 §10, one `async fn` each.

use std::sync::Arc;

use daromadar_types::{ActorId, CallId, RunId, ToolClass, TurnId, WorkspaceId};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{AuditLogContractEnv, Must, assert_valid_chain};
use crate::checkpoint::MemCheckpointStore;
use crate::payloads::{RunStatusChanged, ToolCallRequested};
use crate::report::FindingCode;
use crate::verify::{VerifyOptions, verify_workspace};
use crate::{
    AuditError, AuditEvent, AuditLog, AuditReceipt, AuditTarget, ChainHead, ChainInfo, Checkpoint,
    CheckpointSig, HexDigest, NewAuditEvent, PurgeReason, StoredEntry, VerifyReport, payload_hash,
};

/// The owner actor the cases name as purge actor and event actor (`purged_by_actor_id` has no foreign key).
fn owner() -> ActorId {
    ActorId::from(Uuid::from_u128(0x0a11_ce00))
}

fn run() -> RunId {
    RunId::from(Uuid::from_u128(0x0000_0e01))
}

/// A `run.status_changed` with a distinct `reason_code` per `n`.
fn status(n: usize) -> NewAuditEvent {
    NewAuditEvent {
        event: AuditEvent::from(RunStatusChanged {
            run_id: run(),
            from: "running".into(),
            to: "paused".into(),
            reason_code: format!("case_{n}"),
        }),
        run_id: Some(run()),
        actor_id: Some(owner()),
    }
}

/// A `tool_call.requested` whose scrubbed `args` are `args`.
fn requested(args: Value) -> NewAuditEvent {
    NewAuditEvent {
        event: AuditEvent::from(ToolCallRequested {
            call_id: CallId::from(Uuid::from_u128(0x0000_ca11)),
            turn_id: TurnId::from(Uuid::from_u128(0x0000_7001)),
            tool: "notify_user".into(),
            tool_class: ToolClass::Read,
            call_digest: HexDigest([0x11; 32]),
            vendor_call_id: None,
            resource_binding: "none".into(),
            args,
            args_truncated: false,
        }),
        run_id: Some(run()),
        actor_id: None,
    }
}

fn hex(bytes: [u8; 32]) -> String {
    HexDigest(bytes).to_string()
}

/// A fresh workspace with its chain created.
async fn chain_of(env: &dyn AuditLogContractEnv) -> (Arc<dyn AuditLog>, WorkspaceId, ChainHead) {
    let log = env.log();
    let ws = env.workspace().await;
    let head = log.ensure_chain(ws).await.must("ensure_chain");
    (log, ws, head)
}

async fn append(
    log: &dyn AuditLog,
    ws: WorkspaceId,
    events: Vec<NewAuditEvent>,
) -> Vec<AuditReceipt> {
    log.append(AuditTarget::Workspace(ws), events)
        .await
        .must("append")
}

async fn whole_chain(log: &dyn AuditLog, ws: WorkspaceId) -> (ChainInfo, Vec<StoredEntry>) {
    let info = log.chain(ws).await.must("chain");
    let entries = log.read_range(ws, 1, u32::MAX).await.must("read_range");
    (info, entries)
}

async fn entry(log: &dyn AuditLog, ws: WorkspaceId, seq: u64) -> StoredEntry {
    let mut page = log.read_range(ws, seq, 1).await.must("read_range");
    let e = page.pop().must("entry");
    assert_eq!(e.header.seq, seq, "read_range(seq, 1) starts at seq");
    e
}

async fn head(log: &dyn AuditLog, ws: WorkspaceId) -> ChainHead {
    log.head(ws).await.must("head")
}

/// `audit verify` of `ws`'s chain (spec 08 §8.2). The cases write no checkpoint, so an empty checkpoint store
/// stands for the checkpoint directory.
async fn verify(log: &dyn AuditLog, ws: WorkspaceId) -> VerifyReport {
    verify_workspace(
        log,
        &MemCheckpointStore::new(),
        ws,
        &VerifyOptions::default(),
    )
    .await
    .must("verify")
}

/// Case 1: `ensure_chain` is idempotent; seq 1 is `audit.chain_created`; genesis recomputes.
pub async fn case01_ensure_chain_idempotent_genesis_recomputes(env: &dyn AuditLogContractEnv) {
    let log = env.log();
    let ws = env.workspace().await;
    assert!(matches!(log.head(ws).await, Err(AuditError::ChainNotFound(w)) if w == ws));
    assert!(matches!(
        log.chain(ws).await,
        Err(AuditError::ChainNotFound(_))
    ));
    let h1 = log.ensure_chain(ws).await.must("ensure_chain");
    assert_eq!((h1.seq, h1.workspace_id), (1, ws));
    assert_eq!(log.ensure_chain(ws).await.must("ensure_chain again"), h1);
    assert_eq!(head(&*log, ws).await, h1);
    let (info, entries) = whole_chain(&*log, ws).await;
    assert_eq!(
        (info.workspace_id, info.chain_id, info.head),
        (ws, h1.chain_id, h1)
    );
    assert_eq!(
        (
            info.last_checkpoint_no,
            info.last_checkpoint_seq,
            info.last_checkpoint_at_ms
        ),
        (0, 0, None)
    );
    assert_valid_chain(&info, &entries);
    assert_eq!(entries.len(), 1);
    let first = &entries[0];
    assert_eq!(first.header.event_type, "audit.chain_created");
    assert_eq!(first.header.run_id, None);
    assert_eq!(first.payload_version, 1);
    assert_eq!(
        first.payload,
        json!({
            "chain_id": info.chain_id.to_string(),
            "workspace_id": ws.to_string(),
            "format_version": 1,
        })
    );
    assert_eq!(first.purge_seq, None);
    assert!(log.workspaces().await.must("workspaces").contains(&ws));
}

/// Case 2: A batch append gets consecutive seqs, and receipts match `read_range`.
pub async fn case02_batch_append_consecutive_receipts_match_read_range(
    env: &dyn AuditLogContractEnv,
) {
    let (log, ws, h1) = chain_of(env).await;
    let receipts = append(&*log, ws, (0..5).map(status).collect()).await;
    assert_eq!(
        receipts.iter().map(|r| r.seq).collect::<Vec<_>>(),
        [2, 3, 4, 5, 6]
    );
    let entries = log.read_range(ws, 2, 10).await.must("read_range");
    assert_eq!(entries.len(), 5);
    for (r, e) in receipts.iter().zip(&entries) {
        assert_eq!(r.chain_id, h1.chain_id);
        assert_eq!(
            (r.seq, r.entry_hash, r.recorded_at_ms),
            (e.header.seq, e.header.entry_hash, e.header.recorded_at_ms)
        );
        assert_eq!(e.header.event_type, "run.status_changed");
        assert_eq!(
            (e.header.run_id, e.header.actor_id),
            (Some(run()), Some(owner()))
        );
    }
    let last = receipts.last().must("last receipt");
    assert_eq!(head(&*log, ws).await.hash, last.entry_hash);
    // An empty batch appends nothing.
    assert!(append(&*log, ws, Vec::new()).await.is_empty());
    assert_eq!(head(&*log, ws).await.seq, 6);
    // A workspace without a chain is refused.
    let other = env.workspace().await;
    assert!(matches!(
        log.append(AuditTarget::Workspace(other), vec![status(9)]).await,
        Err(AuditError::ChainNotFound(w)) if w == other
    ));
    let (info, all) = whole_chain(&*log, ws).await;
    assert_valid_chain(&info, &all);
}

/// Case 3: 32 concurrent appenders × 50 events give a gapless sequence with a valid chain.
pub async fn case03_concurrent_appenders_gapless_valid_chain(env: &dyn AuditLogContractEnv) {
    let (log, ws, _) = chain_of(env).await;
    let appenders = (0..32).map(|a| {
        let log = Arc::clone(&log);
        async move {
            let mut seqs = Vec::with_capacity(50);
            for i in 0..50 {
                let r = log
                    .append(AuditTarget::Workspace(ws), vec![status(a * 100 + i)])
                    .await
                    .must("concurrent append");
                seqs.extend(r.iter().map(|r| r.seq));
            }
            seqs
        }
    });
    let mut seqs: Vec<u64> = futures::future::join_all(appenders)
        .await
        .into_iter()
        .flatten()
        .collect();
    seqs.sort_unstable();
    assert_eq!(seqs, (2..=1601).collect::<Vec<u64>>());
    let (info, entries) = whole_chain(&*log, ws).await;
    assert_eq!(entries.len(), 1601);
    assert_valid_chain(&info, &entries);
}

/// Case 4: `AllWorkspaces` appends one copy per chain, and each copy verifies.
pub async fn case04_all_workspaces_one_copy_per_chain(env: &dyn AuditLogContractEnv) {
    let log = env.log();
    let mut ours = Vec::new();
    for _ in 0..3 {
        let ws = env.workspace().await;
        let h = log.ensure_chain(ws).await.must("ensure_chain");
        append(&*log, ws, vec![status(0)]).await;
        ours.push((ws, h.chain_id));
    }
    let chains = log.workspaces().await.must("workspaces").len();
    let receipts = log
        .append(AuditTarget::AllWorkspaces, vec![status(1), status(2)])
        .await
        .must("append to all");
    assert_eq!(
        receipts.len(),
        2 * chains,
        "one copy of each event per chain"
    );
    assert!(
        receipts.windows(2).all(|w| w[0].chain_id <= w[1].chain_id),
        "chains in ascending chain_id order"
    );
    for (ws, chain_id) in ours {
        let mine: Vec<&AuditReceipt> = receipts.iter().filter(|r| r.chain_id == chain_id).collect();
        assert_eq!(mine.iter().map(|r| r.seq).collect::<Vec<_>>(), [3, 4]);
        let (info, entries) = whole_chain(&*log, ws).await;
        assert_valid_chain(&info, &entries);
        assert_eq!(entries[2].payload["reason_code"], "case_1");
        assert_eq!(entries[3].payload["reason_code"], "case_2");
        assert_eq!(entries[3].header.entry_hash, mine[1].entry_hash);
    }
}

/// Case 5: `recorded_at_ms` stays monotonic when the clock goes backwards.
pub async fn case05_recorded_at_monotonic_when_clock_goes_back(env: &dyn AuditLogContractEnv) {
    let (log, ws, _) = chain_of(env).await;
    append(&*log, ws, vec![status(0)]).await;
    let before = head(&*log, ws).await;
    env.clock_behind_head(ws, 60_000).await;
    let r = append(&*log, ws, vec![status(1), status(2)]).await;
    assert!(r[0].recorded_at_ms >= before.recorded_at_ms);
    assert!(r[1].recorded_at_ms >= r[0].recorded_at_ms);
    let (info, entries) = whole_chain(&*log, ws).await;
    assert_valid_chain(&info, &entries);
}

/// Case 6: A float in a payload is rejected; key order in a payload does not change the hash.
pub async fn case06_float_rejected_key_order_irrelevant(env: &dyn AuditLogContractEnv) {
    let (log, ws, h) = chain_of(env).await;
    assert!(matches!(
        log.append(
            AuditTarget::Workspace(ws),
            vec![requested(json!({"x": 1.5}))]
        )
        .await,
        Err(AuditError::PayloadNotCanonical("float"))
    ));
    // A float deep in the second event refuses the whole batch.
    assert!(matches!(
        log.append(
            AuditTarget::Workspace(ws),
            vec![status(0), requested(json!({"a": [{"b": 0.25}]}))]
        )
        .await,
        Err(AuditError::PayloadNotCanonical("float"))
    ));
    assert_eq!(head(&*log, ws).await, h, "nothing appended");
    let a: Value = serde_json::from_str(r#"{"b": 1, "a": [2, {"d": 3, "c": 4}]}"#).must("json");
    let b: Value = serde_json::from_str(r#"{"a": [2, {"c": 4, "d": 3}], "b": 1}"#).must("json");
    let r = append(&*log, ws, vec![requested(a), requested(b)]).await;
    let entries = log.read_range(ws, r[0].seq, 2).await.must("read_range");
    assert_eq!(
        entries[0].header.payload_hash,
        entries[1].header.payload_hash
    );
    for e in &entries {
        assert_eq!(
            payload_hash(&e.header.event_type, e.payload_version, &e.payload).must("re-hash"),
            e.header.payload_hash,
            "the stored payload re-hashes"
        );
    }
}

/// The unsigned checkpoint 1 of `ws`'s current head, created 10 ms after it.
fn checkpoint_at(info: &ChainInfo, h: &ChainHead, no: u64, prev: Option<[u8; 32]>) -> Checkpoint {
    Checkpoint {
        chain_id: info.chain_id,
        workspace_id: info.workspace_id,
        checkpoint_no: no,
        seq: h.seq,
        entry_hash: h.hash,
        entry_recorded_at_ms: h.recorded_at_ms,
        created_at_ms: h.recorded_at_ms + 10,
        prev_digest: prev,
        signature: None,
    }
}

/// Case 7: `put_checkpoint` is idempotent, and a different checkpoint with the same `no` returns `CheckpointConflict`;
/// an unsigned checkpoint (all four signature fields `None`) is stored.
pub async fn case07_put_checkpoint_idempotent_conflict_unsigned_stored(
    env: &dyn AuditLogContractEnv,
) {
    let (log, ws, _) = chain_of(env).await;
    append(&*log, ws, vec![status(0), status(1)]).await;
    let h = head(&*log, ws).await;
    let info = log.chain(ws).await.must("chain");
    let cp1 = checkpoint_at(&info, &h, 1, None);
    let r1 = log.put_checkpoint(&cp1).await.must("put_checkpoint");
    assert_eq!(r1.seq, h.seq + 1);
    let written = entry(&*log, ws, r1.seq).await;
    assert_eq!(written.header.event_type, "audit.checkpoint_written");
    assert_eq!(written.header.entry_hash, r1.entry_hash);
    assert_eq!(
        written.payload,
        json!({
            "checkpoint_no": 1,
            "seq": h.seq,
            "entry_hash": hex(h.hash),
            "digest": hex(cp1.digest().must("digest")),
            "signed": false,
        })
    );
    let after = head(&*log, ws).await;
    assert_eq!(after.seq, r1.seq);
    // Idempotent: the same checkpoint again returns the same receipt and appends nothing.
    assert_eq!(log.put_checkpoint(&cp1).await.must("put again"), r1);
    assert_eq!(head(&*log, ws).await, after);
    // A different checkpoint under the same number.
    let other = Checkpoint {
        created_at_ms: cp1.created_at_ms + 1,
        ..cp1.clone()
    };
    assert!(matches!(
        log.put_checkpoint(&other).await,
        Err(AuditError::CheckpointConflict { chain_id, no: 1 }) if chain_id == info.chain_id
    ));
    assert_eq!(head(&*log, ws).await, after);
    let stored = log.checkpoints(ws, 1).await.must("checkpoints");
    assert_eq!(stored, vec![cp1.clone()]);
    assert_eq!(stored[0].signature, None);
    let info1 = log.chain(ws).await.must("chain");
    assert_eq!(
        (
            info1.last_checkpoint_no,
            info1.last_checkpoint_seq,
            info1.last_checkpoint_at_ms
        ),
        (1, h.seq, Some(cp1.created_at_ms))
    );
    // Checkpoint 2 carries the digest of checkpoint 1.
    let cp2 = checkpoint_at(&info1, &after, 2, Some(cp1.digest().must("digest")));
    log.put_checkpoint(&cp2).await.must("put checkpoint 2");
    assert_eq!(
        log.checkpoints(ws, 2).await.must("from 2"),
        vec![cp2.clone()]
    );
    assert_eq!(log.checkpoints(ws, 1).await.must("from 1"), vec![cp1, cp2]);
    let (info2, entries) = whole_chain(&*log, ws).await;
    assert_eq!(info2.last_checkpoint_no, 2);
    assert_valid_chain(&info2, &entries);
}

/// Case 8: `set_checkpoint_signature` sets the signature fields once and appends `audit.checkpoint_signed`; a second
/// call with a different signature returns `CheckpointConflict`; the digest, seq and entry hash never change.
pub async fn case08_set_checkpoint_signature_once(env: &dyn AuditLogContractEnv) {
    let (log, ws, _) = chain_of(env).await;
    append(&*log, ws, vec![status(0)]).await;
    let h = head(&*log, ws).await;
    let info = log.chain(ws).await.must("chain");
    let cp1 = checkpoint_at(&info, &h, 1, None);
    log.put_checkpoint(&cp1).await.must("put_checkpoint");
    let digest = cp1.digest().must("digest");
    let sig = CheckpointSig {
        public_key: [0x21; 32],
        key_id: [0x30; 8],
        signed_at_ms: cp1.created_at_ms + 30,
        sig: [0x3f; 64],
    };
    let r = log
        .set_checkpoint_signature(info.chain_id, 1, &sig)
        .await
        .must("set_checkpoint_signature");
    let signed = entry(&*log, ws, r.seq).await;
    assert_eq!(signed.header.event_type, "audit.checkpoint_signed");
    assert_eq!(signed.payload["checkpoint_no"], 1);
    assert_eq!(signed.payload["key_id"], "3030303030303030");
    let stored = log.checkpoints(ws, 1).await.must("checkpoints").remove(0);
    assert_eq!(stored.signature, Some(sig));
    assert_eq!(
        stored.digest().must("digest"),
        digest,
        "the digest never changes"
    );
    assert_eq!((stored.seq, stored.entry_hash), (cp1.seq, cp1.entry_hash));
    let after = head(&*log, ws).await;
    // The same signature again returns the same receipt and appends nothing.
    assert_eq!(
        log.set_checkpoint_signature(info.chain_id, 1, &sig)
            .await
            .must("same signature"),
        r
    );
    assert_eq!(head(&*log, ws).await, after);
    // A different signature is refused, and the stored one stays.
    let other = CheckpointSig {
        sig: [0x40; 64],
        ..sig
    };
    assert!(matches!(
        log.set_checkpoint_signature(info.chain_id, 1, &other).await,
        Err(AuditError::CheckpointConflict { no: 1, .. })
    ));
    // So is a checkpoint that does not exist.
    assert!(matches!(
        log.set_checkpoint_signature(info.chain_id, 9, &sig).await,
        Err(AuditError::CheckpointConflict { no: 9, .. })
    ));
    assert_eq!(head(&*log, ws).await, after);
    let stored = log.checkpoints(ws, 1).await.must("checkpoints").remove(0);
    assert_eq!(stored.signature, Some(sig));
    assert_eq!(stored.digest().must("digest"), digest);
}

/// The purge record's payload as spec 08 §4.11 states it.
fn purge_record(
    target_seq: u64,
    original: [u8; 32],
    prior: Option<u64>,
    redacted: &Value,
    reason: &str,
    scan: Uuid,
) -> Value {
    let mut v = json!({
        "target_seq": target_seq,
        "target_payload_hash": hex(original),
        "redacted_payload_hash": hex(payload_hash("tool_call.requested", 1, redacted).must("hash")),
        "reason": reason,
        "scan_id": scan.to_string(),
    });
    if let (Some(p), Some(map)) = (prior, v.as_object_mut()) {
        map.insert("prior_purge_seq".into(), json!(p));
    }
    v
}

/// Case 9: `purge_payload` makes verify pass with `purged_payloads == 1` and sets all five purge columns; the stored
/// payload is the redacted JSON, not NULL; purging a tampered payload gives `PayloadAlreadyTampered`; a second purge
/// of the same seq with a different `scan_id` succeeds, its record carries `prior_purge_seq` = the first record's
/// seq, and verify passes with two records; a repeat with the same `(target_seq, scan_id)` returns the existing
/// receipt and appends nothing; a purged payload modified afterwards gives `PURGED_PAYLOAD_MISMATCH` on verify and
/// `PayloadAlreadyTampered` on the next purge.
pub async fn case09_purge_payload_store_rules(env: &dyn AuditLogContractEnv) {
    let (log, ws, _) = chain_of(env).await;
    let r = append(
        &*log,
        ws,
        vec![requested(json!({"text": "hello s3cr3t-value"})), status(0)],
    )
    .await;
    let (s, unpurged) = (r[0].seq, r[1].seq);
    let target = entry(&*log, ws, s).await;
    let original = target.header.payload_hash;
    let mut redacted = target.payload.clone();
    redacted["args"]["text"] = json!("hello [purged]");
    redacted["_purged"] = json!(true);
    let (scan1, scan2) = (Uuid::from_u128(0x5ca1), Uuid::from_u128(0x5ca2));

    let r1 = log
        .purge_payload(
            ws,
            s,
            redacted.clone(),
            PurgeReason::LeakedSecret,
            Some(scan1),
            owner(),
        )
        .await
        .must("purge");
    let record = entry(&*log, ws, r1.seq).await;
    assert_eq!(record.header.event_type, "audit.payload_purged");
    assert_eq!(record.header.entry_hash, r1.entry_hash);
    assert_eq!(
        record.payload,
        purge_record(s, original, None, &redacted, "leaked_secret", scan1)
    );
    let purged = entry(&*log, ws, s).await;
    assert_eq!(purged.payload, redacted, "the redacted JSON, not NULL");
    assert!(purged.purged_at_ms.is_some());
    assert_eq!(purged.purge_seq, Some(r1.seq));
    assert_eq!(purged.purge_reason, Some(PurgeReason::LeakedSecret));
    assert_eq!(purged.purged_by_actor_id, Some(owner()));
    assert_eq!(
        purged.header.payload_hash, original,
        "the chain is untouched"
    );
    let (info, entries) = whole_chain(&*log, ws).await;
    assert_valid_chain(&info, &entries);
    let report = verify(&*log, ws).await;
    assert_eq!(
        (report.error_count, report.purged_payloads),
        (0, 1),
        "verify passes with one purged payload: {:?}",
        report.findings
    );

    // The same (target_seq, scan_id) again: the existing receipt, nothing appended.
    let before = head(&*log, ws).await;
    let repeat = log
        .purge_payload(
            ws,
            s,
            redacted.clone(),
            PurgeReason::LeakedSecret,
            Some(scan1),
            owner(),
        )
        .await
        .must("repeat");
    assert_eq!(repeat, r1);
    assert_eq!(head(&*log, ws).await, before);

    // A second leak in the same payload, found by a later scan.
    let mut redacted2 = redacted.clone();
    redacted2["args"]["text"] = json!("[purged] [purged]");
    let r2 = log
        .purge_payload(
            ws,
            s,
            redacted2.clone(),
            PurgeReason::PersonalData,
            Some(scan2),
            owner(),
        )
        .await
        .must("second purge");
    assert_eq!(
        entry(&*log, ws, r2.seq).await.payload,
        purge_record(
            s,
            original,
            Some(r1.seq),
            &redacted2,
            "personal_data",
            scan2
        )
    );
    let purged2 = entry(&*log, ws, s).await;
    assert_eq!(purged2.payload, redacted2);
    assert_eq!(purged2.purge_seq, Some(r2.seq));
    assert_eq!(purged2.purge_reason, Some(PurgeReason::PersonalData));
    let report = verify(&*log, ws).await;
    assert_eq!(
        (report.error_count, report.purged_payloads),
        (0, 1),
        "verify passes with two linked records: {:?}",
        report.findings
    );
    // The first scan's repeat still finds its own record.
    assert_eq!(
        log.purge_payload(
            ws,
            s,
            redacted,
            PurgeReason::LeakedSecret,
            Some(scan1),
            owner()
        )
        .await
        .must("first repeat"),
        r1
    );

    // A tampered payload is never laundered: unpurged, and purged then modified.
    env.tamper_payload(ws, unpurged, json!({"forged": true}))
        .await;
    let before = head(&*log, ws).await;
    assert!(matches!(
        log.purge_payload(
            ws,
            unpurged,
            json!({"_purged": true}),
            PurgeReason::Operator,
            Some(Uuid::from_u128(0x5ca3)),
            owner()
        )
        .await,
        Err(AuditError::PayloadAlreadyTampered(seq)) if seq == unpurged
    ));
    env.tamper_payload(ws, s, json!({"_purged": true, "edited": 1}))
        .await;
    assert!(matches!(
        log.purge_payload(
            ws,
            s,
            json!({"_purged": true}),
            PurgeReason::Operator,
            Some(Uuid::from_u128(0x5ca4)),
            owner()
        )
        .await,
        Err(AuditError::PayloadAlreadyTampered(seq)) if seq == s
    ));
    assert_eq!(head(&*log, ws).await, before, "nothing appended");
    let report = verify(&*log, ws).await;
    assert_eq!(report.exit().code(), 9);
    assert!(
        report
            .findings_with(FindingCode::PurgedPayloadMismatch)
            .any(|f| f.seq == Some(s)),
        "{:?}",
        report.findings
    );
    assert!(
        report
            .findings_with(FindingCode::PayloadHashMismatch)
            .any(|f| f.seq == Some(unpurged))
    );
}

/// Case 10: `read_range` paginates at boundaries.
pub async fn case10_read_range_paginates(env: &dyn AuditLogContractEnv) {
    let (log, ws, _) = chain_of(env).await;
    append(&*log, ws, (0..24).map(status).collect()).await;
    let page = |from: u64, limit: u32| {
        let log = Arc::clone(&log);
        async move {
            log.read_range(ws, from, limit)
                .await
                .must("read_range")
                .iter()
                .map(|e| e.header.seq)
                .collect::<Vec<u64>>()
        }
    };
    assert_eq!(page(1, 10).await, (1..=10).collect::<Vec<u64>>());
    assert_eq!(page(11, 10).await, (11..=20).collect::<Vec<u64>>());
    assert_eq!(page(21, 10).await, (21..=25).collect::<Vec<u64>>());
    assert!(page(26, 10).await.is_empty());
    assert!(page(1, 0).await.is_empty());
    assert_eq!(page(0, 3).await, [1, 2, 3]);
    assert_eq!(page(25, 1).await, [25]);
    let mut walked = Vec::new();
    let mut from = 1;
    loop {
        let p = log.read_range(ws, from, 7).await.must("page");
        let Some(last) = p.last() else { break };
        from = last.header.seq + 1;
        walked.extend(p);
    }
    let (info, all) = whole_chain(&*log, ws).await;
    assert_eq!(walked, all);
    assert_valid_chain(&info, &all);
    let unknown = env.workspace().await;
    assert!(matches!(
        log.read_range(unknown, 1, 10).await,
        Err(AuditError::ChainNotFound(w)) if w == unknown
    ));
}
