//! `MemAuditLog` beyond the contract: the transaction API, the failure hook, head tracking through `MemAuditTx`
//! (spec 08 §6.4 rules 1–3), the tamper handle and the store rules of checkpoints and purges.

use std::sync::Arc;

use daromadar_types::{CallId, IdGen, RunId, SeededIdGen, SimulatedClock, ToolClass};
use serde_json::json;

use super::*;
use crate::contract::{assert_valid_chain, block_on};
use crate::payloads::{RunStatusChanged, ToolCallExecuting};
use crate::{AuditEvent, HeadCheck, Mismatch};

const START_MS: i64 = 1_767_225_600_000;

struct Fixture {
    clock: Arc<SimulatedClock>,
    log: MemAuditLog,
    ws: WorkspaceId,
    ids: SeededIdGen,
}

fn fixture() -> Fixture {
    fixture_with(&AuditConfig::default())
}

fn fixture_with(cfg: &AuditConfig) -> Fixture {
    let clock = Arc::new(SimulatedClock::new(START_MS));
    let log = MemAuditLog::with_config(clock.clone(), Arc::new(SeededIdGen::new(1)), cfg);
    let ids = SeededIdGen::new(2);
    let ws = WorkspaceId::from(ids.new_id());
    block_on(log.ensure_chain(ws)).unwrap();
    Fixture {
        clock,
        log,
        ws,
        ids,
    }
}

impl Fixture {
    fn new_ws(&self) -> WorkspaceId {
        WorkspaceId::from(self.ids.new_id())
    }

    fn append(&self, events: Vec<NewAuditEvent>) -> Result<Vec<AuditReceipt>, AuditError> {
        block_on(self.log.append(AuditTarget::Workspace(self.ws), events))
    }

    fn head(&self) -> ChainHead {
        block_on(self.log.head(self.ws)).unwrap()
    }

    fn entries(&self) -> Vec<StoredEntry> {
        block_on(self.log.read_range(self.ws, 1, u32::MAX)).unwrap()
    }

    fn entry(&self, seq: u64) -> StoredEntry {
        block_on(self.log.read_range(self.ws, seq, 1))
            .unwrap()
            .remove(0)
    }

    fn assert_valid(&self) {
        let info = block_on(self.log.chain(self.ws)).unwrap();
        assert_valid_chain(&info, &self.entries());
    }

    fn event_types(&self) -> Vec<String> {
        self.entries()
            .into_iter()
            .map(|e| e.header.event_type)
            .collect()
    }

    fn foreign(&self) -> AuditReceipt {
        self.log
            .tamper()
            .append_foreign(self.ws, status(99))
            .unwrap()
    }
}

fn status(n: u64) -> NewAuditEvent {
    NewAuditEvent {
        event: AuditEvent::from(RunStatusChanged {
            run_id: RunId::from(Uuid::from_u128(3)),
            from: "running".into(),
            to: "paused".into(),
            reason_code: format!("r{n}"),
        }),
        run_id: None,
        actor_id: None,
    }
}

fn executing(class: ToolClass) -> NewAuditEvent {
    NewAuditEvent {
        event: AuditEvent::from(ToolCallExecuting {
            call_id: CallId::from(Uuid::from_u128(5)),
            tool_class: class,
            approval_id: None,
            consumed_grant_ids: vec![],
            evaluation: None,
        }),
        run_id: None,
        actor_id: None,
    }
}

fn daemon() -> ActorId {
    ActorId::from(Uuid::from_u128(0xd))
}

fn owner() -> ActorId {
    ActorId::from(Uuid::from_u128(0x0))
}

#[test]
fn commit_applies_and_drop_rolls_back() {
    let f = fixture();
    let mut tx = f.log.begin_tx();
    let r = tx
        .append(AuditTarget::Workspace(f.ws), vec![status(1), status(2)])
        .unwrap();
    assert_eq!(r.iter().map(|r| r.seq).collect::<Vec<_>>(), [2, 3]);
    assert_eq!(
        tx.head(f.ws).unwrap().seq,
        3,
        "the transaction sees its own entries"
    );
    drop(tx);
    assert_eq!(f.head().seq, 1, "rolled back");
    let tracker = f.log.head_tracker();
    assert_eq!(tracker.expected_head(f.ws), Some(f.head()));

    let mut tx = f.log.begin_tx();
    tx.append(AuditTarget::Workspace(f.ws), vec![status(1)])
        .unwrap();
    // A second append to the same chain continues on the staged head.
    let r = tx
        .append(AuditTarget::Workspace(f.ws), vec![status(2)])
        .unwrap();
    assert_eq!(r[0].seq, 3);
    assert!(format!("{tx:?}").contains("MemAuditTx"));
    tx.commit();
    assert_eq!(f.head().seq, 3);
    assert_eq!(tracker.expected_head(f.ws), Some(f.head()));
    f.assert_valid();
    assert!(format!("{:?}", f.log).contains("MemAuditLog"));
}

#[test]
fn ensure_chain_inside_a_transaction() {
    let f = fixture();
    let ws2 = f.new_ws();
    let mut tx = f.log.begin_tx();
    assert!(matches!(tx.head(ws2), Err(AuditError::ChainNotFound(_))));
    tx.set_daemon_actor(ws2, daemon());
    let h = tx.ensure_chain(ws2).unwrap();
    assert_eq!(h.seq, 1);
    assert_eq!(tx.ensure_chain(ws2).unwrap(), h, "idempotent");
    tx.append(AuditTarget::Workspace(ws2), vec![status(1)])
        .unwrap();
    // A sys event in the same transaction reaches the new chain too.
    let all = tx
        .append(AuditTarget::AllWorkspaces, vec![status(2)])
        .unwrap();
    assert_eq!(all.len(), 2);
    tx.commit();
    let entries = block_on(f.log.read_range(ws2, 1, 10)).unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].header.event_type, "audit.chain_created");
    assert_eq!(entries[0].header.actor_id, Some(daemon()));
    assert_valid_chain(&block_on(f.log.chain(ws2)).unwrap(), &entries);

    // A rolled-back creation leaves no chain.
    let ws3 = f.new_ws();
    let mut tx = f.log.begin_tx();
    tx.ensure_chain(ws3).unwrap();
    drop(tx);
    assert!(!block_on(f.log.workspaces()).unwrap().contains(&ws3));
    assert!(matches!(
        block_on(f.log.head(ws3)),
        Err(AuditError::ChainNotFound(_))
    ));
}

#[test]
fn all_workspaces_without_a_chain_appends_nothing() {
    let log = MemAuditLog::new(
        Arc::new(SimulatedClock::new(START_MS)),
        Arc::new(SeededIdGen::new(1)),
    );
    let r = block_on(log.append(AuditTarget::AllWorkspaces, vec![status(1)])).unwrap();
    assert!(r.is_empty());
    assert!(block_on(log.workspaces()).unwrap().is_empty());
}

#[test]
fn the_failure_hook_fails_the_append_and_its_transaction() {
    let f = fixture();
    f.log.fail_next_appends(1);
    assert!(matches!(
        f.append(vec![status(1)]),
        Err(AuditError::Storage(m)) if m == "injected append failure"
    ));
    assert_eq!(f.head().seq, 1, "nothing written");
    assert_eq!(f.append(vec![status(1)]).unwrap()[0].seq, 2);

    // Inside a transaction: the failure fails every later call, and commit applies nothing.
    f.log.fail_next_appends(1);
    let mut tx = f.log.begin_tx();
    assert!(
        tx.append(AuditTarget::Workspace(f.ws), vec![status(2)])
            .is_err()
    );
    assert!(matches!(
        tx.append(AuditTarget::Workspace(f.ws), vec![status(3)]),
        Err(AuditError::Storage(m)) if m == "audit transaction already failed"
    ));
    assert!(tx.ensure_chain(f.new_ws()).is_err());
    tx.commit();
    assert_eq!(f.head().seq, 2);

    // An empty batch writes nothing and does not use up the hook.
    f.log.fail_next_appends(1);
    assert!(f.append(vec![]).unwrap().is_empty());
    assert!(block_on(f.log.ensure_chain(f.new_ws())).is_err());
    f.log.fail_next_appends(3);
    f.log.fail_next_appends(0);
    assert!(f.append(vec![status(4)]).is_ok());
}

#[test]
fn a_foreign_append_is_detected_before_the_next_event() {
    let f = fixture();
    f.log.set_daemon_actor(f.ws, daemon());
    let expected = f.head();
    let foreign = f.foreign();
    let tracker = f.log.head_tracker();
    assert!(!tracker.hold(f.ws));
    let r = f.append(vec![status(1)]).unwrap();
    assert_eq!(r.len(), 1, "the detection has no receipt");
    assert_eq!(r[0].seq, foreign.seq + 2);
    let det = f.entry(foreign.seq + 1);
    assert_eq!(det.header.event_type, "audit.head_mismatch");
    assert_eq!(det.header.actor_id, Some(daemon()));
    assert_eq!(det.header.run_id, None);
    assert_eq!(
        det.payload,
        json!({
            "expected_seq": expected.seq,
            "expected_hash": HexDigest(expected.hash).to_string(),
            "found_seq": foreign.seq,
            "found_hash": HexDigest(foreign.entry_hash).to_string(),
        })
    );
    assert!(tracker.hold(f.ws), "the workspace is held");
    assert_eq!(tracker.expected_head(f.ws), Some(f.head()));
    // The next append is normal.
    f.append(vec![status(2)]).unwrap();
    assert_eq!(
        f.event_types()
            .iter()
            .filter(|t| *t == "audit.head_mismatch")
            .count(),
        1
    );
    f.assert_valid();
}

#[test]
fn head_mismatch_survives_rollback() {
    let f = fixture();
    let expected = f.head();
    f.foreign();
    let tracker = f.log.head_tracker();
    let mut tx = f.log.begin_tx();
    tx.append(AuditTarget::Workspace(f.ws), vec![status(1)])
        .unwrap();
    assert!(tracker.hold(f.ws), "on at once, before commit");
    drop(tx);
    assert!(tracker.hold(f.ws), "stays on");
    assert_eq!(tracker.expected_head(f.ws), Some(expected), "unchanged");
    let drained = tracker.drain_detections();
    assert_eq!(drained.len(), 1);
    let (ws, det) = drained[0];
    // The daemon appends the queued detection alone, once.
    let before = f.head().seq;
    f.append(vec![det.event(None)]).unwrap();
    assert_eq!(f.head().seq, before + 1, "one audit.head_mismatch, not two");
    assert_eq!(ws, f.ws);
    assert!(tracker.hold(f.ws));

    // With that standalone append disabled, the next append detects the same foreign head again.
    let g = fixture();
    g.foreign();
    let t = g.log.head_tracker();
    drop({
        let mut tx = g.log.begin_tx();
        tx.append(AuditTarget::Workspace(g.ws), vec![status(1)])
            .unwrap();
        tx
    });
    let (_, det) = t.drain_detections()[0];
    // (The daemon's after queue retries a failed standalone append; here it fails and is given up.)
    g.log.fail_next_appends(1);
    assert!(g.append(vec![det.event(None)]).is_err());
    assert!(t.hold(g.ws));
    let r = g.append(vec![status(2)]).unwrap();
    let detection = g.entry(r[0].seq - 1);
    assert_eq!(detection.header.event_type, "audit.head_mismatch");
    assert_eq!(detection.payload, json!(det.to_payload()));
}

#[test]
fn a_rolled_back_append_gives_no_false_mismatch() {
    let f = fixture();
    let mut tx = f.log.begin_tx();
    tx.append(AuditTarget::Workspace(f.ws), vec![status(1)])
        .unwrap();
    drop(tx);
    f.append(vec![status(2)]).unwrap();
    assert!(!f.event_types().contains(&"audit.head_mismatch".to_owned()));
    assert!(!f.log.head_tracker().hold(f.ws));
    assert!(f.log.head_tracker().drain_detections().is_empty());
}

#[test]
fn commit_report_race() {
    let f = fixture();
    let tracker = f.log.head_tracker();
    let mut a = f.log.begin_tx();
    a.append(AuditTarget::Workspace(f.ws), vec![status(1)])
        .unwrap();
    let late = a.commit_deferred();
    assert_eq!(late.len(), 1);
    // B takes the lock before A reports: it promotes A's in-flight head and appends normally.
    let b = f.append(vec![status(2)]).unwrap();
    assert_eq!(b[0].seq, 3);
    for p in late {
        p.committed(); // no-op
    }
    assert_eq!(tracker.expected_head(f.ws), Some(f.head()));
    assert!(!f.event_types().contains(&"audit.head_mismatch".to_owned()));
    // A failed transaction defers nothing.
    f.log.fail_next_appends(1);
    let mut c = f.log.begin_tx();
    assert!(
        c.append(AuditTarget::Workspace(f.ws), vec![status(3)])
            .is_err()
    );
    assert!(c.commit_deferred().is_empty());
}

#[test]
fn effect_marker_refused_on_detecting_tx() {
    let f = fixture();
    f.foreign();
    let before = f.head();
    let tracker = f.log.head_tracker();
    let mut tx = f.log.begin_tx();
    assert!(matches!(
        tx.append(
            AuditTarget::Workspace(f.ws),
            vec![executing(ToolClass::Effect)]
        ),
        Err(AuditError::IntegrityHold)
    ));
    tx.commit(); // a failed transaction commits nothing
    assert_eq!(f.head(), before, "no tool_call.executing committed");
    assert!(tracker.hold(f.ws));
    let (_, det) = tracker.drain_detections()[0];
    f.append(vec![det.event(None)]).unwrap();
    assert_eq!(
        f.entry(f.head().seq).header.event_type,
        "audit.head_mismatch"
    );

    // With the hold already on, an Effect marker is refused again, also later in a transaction.
    assert!(matches!(
        f.append(vec![executing(ToolClass::Effect)]),
        Err(AuditError::IntegrityHold)
    ));
    let mut tx = f.log.begin_tx();
    tx.append(AuditTarget::Workspace(f.ws), vec![status(1)])
        .unwrap();
    assert!(matches!(
        tx.append(
            AuditTarget::Workspace(f.ws),
            vec![executing(ToolClass::Effect)]
        ),
        Err(AuditError::IntegrityHold)
    ));
    drop(tx);
    assert!(tracker.drain_detections().is_empty(), "no new detection");
    // IdempotentWrite and Read markers commit under the hold.
    f.append(vec![executing(ToolClass::IdempotentWrite)])
        .unwrap();
    f.append(vec![executing(ToolClass::Read)]).unwrap();
    f.assert_valid();
}

#[test]
fn restart_seeds_the_hold_from_the_chain() {
    let f = fixture();
    f.foreign();
    f.append(vec![status(1)]).unwrap(); // commits the detection
    let ws2 = f.new_ws();
    block_on(f.log.ensure_chain(ws2)).unwrap();
    let old = f.log.head_tracker();
    let fresh = f.log.restart_tracker();
    assert!(fresh.hold(f.ws), "the hold survives the restart");
    assert!(!fresh.hold(ws2));
    assert_eq!(fresh.expected_head(f.ws), Some(f.head()));
    assert_eq!(
        fresh.check(f.ws, &f.head()),
        HeadCheck::Match,
        "seeded with the head"
    );
    // The log appends through the new tracker from now on.
    f.append(vec![status(2)]).unwrap();
    assert_eq!(fresh.expected_head(f.ws), Some(f.head()));
    assert_ne!(old.expected_head(f.ws), Some(f.head()));

    // A latest audit.head_mismatch that does not parse counts as a detection (fail closed).
    let g = fixture();
    g.log
        .tamper()
        .append_foreign(
            g.ws,
            Mismatch {
                expected_seq: 1,
                expected_hash: [1; 32],
                found_seq: 1,
                found_hash: [1; 32],
            }
            .event(None),
        )
        .unwrap();
    assert!(
        !g.log.restart_tracker().hold(g.ws),
        "a resolved one does not hold"
    );
    let last = g.head().seq;
    assert!(
        g.log
            .tamper()
            .edit_entry(g.ws, last, |e| e.payload = json!({"x": 1}))
    );
    assert!(g.log.restart_tracker().hold(g.ws));
}

#[test]
fn recorded_at_is_clamped_to_the_head_when_the_clock_goes_back() {
    let f = fixture();
    f.clock.advance_ms(5_000);
    let r1 = f.append(vec![status(1)]).unwrap();
    f.clock.set_ms(START_MS);
    let r2 = f.append(vec![status(2)]).unwrap();
    assert_eq!(r2[0].recorded_at_ms, r1[0].recorded_at_ms);
}

#[test]
fn a_payload_over_the_configured_size_is_refused() {
    let cfg = AuditConfig {
        max_payload_size: daromadar_types::config::ByteSize::from_bytes(160),
        ..AuditConfig::default()
    };
    let f = fixture_with(&cfg);
    assert!(f.append(vec![status(1)]).is_ok());
    let big = NewAuditEvent {
        event: AuditEvent::from(RunStatusChanged {
            run_id: RunId::from(Uuid::from_u128(3)),
            from: "x".repeat(200),
            to: "paused".into(),
            reason_code: "r".into(),
        }),
        run_id: None,
        actor_id: None,
    };
    assert!(matches!(
        f.append(vec![big]),
        Err(AuditError::PayloadTooLarge(_))
    ));
}

fn purge(
    f: &Fixture,
    seq: u64,
    redacted: Value,
    scan: Option<Uuid>,
) -> Result<AuditReceipt, AuditError> {
    block_on(
        f.log
            .purge_payload(f.ws, seq, redacted, PurgeReason::Operator, scan, owner()),
    )
}

#[test]
fn purge_rules_beyond_the_contract() {
    let f = fixture();
    let s = f.append(vec![status(1)]).unwrap()[0].seq;
    let mut redacted = f.entry(s).payload;
    redacted["reason_code"] = json!("[purged]");
    // The redacted payload must carry "_purged": true.
    assert!(matches!(
        purge(&f, s, redacted.clone(), None),
        Err(AuditError::PayloadNotCanonical(_))
    ));
    redacted["_purged"] = json!(true);
    // A missing target is refused like a tampered one; so is an unknown chain.
    assert!(matches!(
        purge(&f, 99, redacted.clone(), None),
        Err(AuditError::PayloadAlreadyTampered(99))
    ));
    assert!(matches!(
        block_on(f.log.purge_payload(
            f.new_ws(),
            1,
            redacted.clone(),
            PurgeReason::Operator,
            None,
            owner()
        )),
        Err(AuditError::ChainNotFound(_))
    ));
    // A redacted payload with a float is refused before anything is written.
    let mut floaty = redacted.clone();
    floaty["f"] = json!(0.5);
    assert!(matches!(
        purge(&f, s, floaty, None),
        Err(AuditError::PayloadNotCanonical("float"))
    ));
    // Without a scan id there is no deduplication; the record carries the purge actor.
    let r1 = purge(&f, s, redacted.clone(), None).unwrap();
    let r2 = purge(&f, s, redacted.clone(), None).unwrap();
    assert_eq!(r2.seq, r1.seq + 1);
    assert_eq!(f.entry(r1.seq).header.actor_id, Some(owner()));
    assert_eq!(f.entry(r2.seq).payload["prior_purge_seq"], r1.seq);
    let target = f.entry(s);
    assert_eq!(target.purge_seq, Some(r2.seq));
    assert_eq!(target.purged_at_ms, Some(START_MS));
    // A purge record whose recorded hash was tampered with makes the next purge refuse.
    assert!(f.log.tamper().edit_entry(f.ws, r2.seq, |e| {
        e.payload["redacted_payload_hash"] = json!(HexDigest([0; 32]).to_string());
    }));
    assert!(matches!(
        purge(&f, s, redacted.clone(), None),
        Err(AuditError::PayloadAlreadyTampered(_))
    ));
    // So does a purge_seq that names no purge record of this entry.
    assert!(
        f.log
            .tamper()
            .edit_entry(f.ws, s, |e| e.purge_seq = Some(1))
    );
    assert!(matches!(
        purge(&f, s, redacted, None),
        Err(AuditError::PayloadAlreadyTampered(_))
    ));
}

fn checkpoint(f: &Fixture, no: u64, prev: Option<[u8; 32]>) -> Checkpoint {
    let h = f.head();
    let info = block_on(f.log.chain(f.ws)).unwrap();
    Checkpoint {
        chain_id: info.chain_id,
        workspace_id: f.ws,
        checkpoint_no: no,
        seq: h.seq,
        entry_hash: h.hash,
        entry_recorded_at_ms: h.recorded_at_ms,
        created_at_ms: h.recorded_at_ms + 10,
        prev_digest: prev,
        signature: None,
    }
}

fn put(f: &Fixture, cp: &Checkpoint) -> Result<AuditReceipt, AuditError> {
    block_on(f.log.put_checkpoint(cp))
}

#[test]
fn checkpoint_store_rules() {
    let f = fixture();
    f.append(vec![status(1)]).unwrap();
    let storage = |r: Result<AuditReceipt, AuditError>| matches!(r, Err(AuditError::Storage(_)));
    // prev_digest is absent exactly for checkpoint 1.
    assert!(storage(put(&f, &checkpoint(&f, 1, Some([1; 32])))));
    assert!(storage(put(&f, &checkpoint(&f, 2, None))));
    assert!(storage(put(&f, &checkpoint(&f, 0, None))));
    // The anchor must be a stored entry.
    let mut ghost = checkpoint(&f, 1, None);
    ghost.entry_hash = [7; 32];
    assert!(storage(put(&f, &ghost)));
    ghost.seq = 99;
    assert!(storage(put(&f, &ghost)));
    // The chain id must be the workspace's chain; an unknown workspace has none.
    let mut foreign_chain = checkpoint(&f, 1, None);
    foreign_chain.chain_id = Uuid::from_u128(77);
    assert!(storage(put(&f, &foreign_chain)));
    foreign_chain.workspace_id = f.new_ws();
    assert!(matches!(
        put(&f, &foreign_chain),
        Err(AuditError::ChainNotFound(_))
    ));
    // Checkpoint 1 is written signed at creation.
    let sig = CheckpointSig {
        public_key: [1; 32],
        key_id: [2; 8],
        signed_at_ms: START_MS + 50,
        sig: [3; 64],
    };
    let mut cp1 = checkpoint(&f, 1, None);
    cp1.signature = Some(sig);
    let r1 = put(&f, &cp1).unwrap();
    let written = f.entry(r1.seq);
    assert_eq!(written.payload["signed"], true);
    assert_eq!(written.payload["key_id"], HexKeyId([2; 8]).to_string());
    // A re-put without the signature matches; a deferred signature on it conflicts.
    let unsigned = Checkpoint {
        signature: None,
        ..cp1.clone()
    };
    assert_eq!(put(&f, &unsigned).unwrap(), r1);
    assert!(matches!(
        block_on(f.log.set_checkpoint_signature(cp1.chain_id, 1, &sig)),
        Err(AuditError::CheckpointConflict { .. })
    ));
    // The position only advances.
    let cp2 = checkpoint(&f, 2, Some(cp1.digest().unwrap()));
    put(&f, &cp2).unwrap();
    let mut back = checkpoint(&f, 3, Some(cp2.digest().unwrap()));
    back.seq = 2;
    back.entry_hash = f.entry(2).header.entry_hash;
    back.entry_recorded_at_ms = f.entry(2).header.recorded_at_ms;
    assert!(storage(put(&f, &back)));
    // A deferred signature records deferred_ms from the creation time and the process_memory basis.
    let cp3 = checkpoint(&f, 3, Some(cp2.digest().unwrap()));
    put(&f, &cp3).unwrap();
    let late = CheckpointSig {
        signed_at_ms: cp3.created_at_ms + 1_500,
        ..sig
    };
    let r = block_on(f.log.set_checkpoint_signature(cp3.chain_id, 3, &late)).unwrap();
    let signed = f.entry(r.seq);
    assert_eq!(signed.payload["deferred_ms"], 1_500);
    assert_eq!(signed.payload["basis"], "process_memory");
    // An unknown chain has nothing to sign.
    assert!(matches!(
        block_on(f.log.set_checkpoint_signature(Uuid::from_u128(5), 1, &sig)),
        Err(AuditError::CheckpointConflict { no: 1, .. })
    ));
    assert!(matches!(
        block_on(f.log.checkpoints(f.new_ws(), 1)),
        Err(AuditError::ChainNotFound(_))
    ));
    f.assert_valid();
}

#[test]
fn the_tamper_handle_edits_rows_behind_the_log() {
    let f = fixture();
    f.append((0..4).map(status).collect()).unwrap();
    let t = f.log.tamper();
    assert!(format!("{t:?}").contains("MemTamper"));
    let other = f.new_ws();
    assert!(!t.edit_entry(other, 1, |_| {}));
    assert!(!t.edit_entry(f.ws, 99, |_| {}));
    assert!(!t.delete_entry(f.ws, 99));
    assert!(!t.edit_chain(other, |_| {}));
    assert!(!t.reseal_from(other, 1));
    assert!(matches!(
        t.append_foreign(other, status(1)),
        Err(AuditError::ChainNotFound(_))
    ));
    // Delete and re-insert keep seq order.
    let third = f.entry(3);
    assert!(t.delete_entry(f.ws, 3));
    assert_eq!(
        f.entries().iter().map(|e| e.header.seq).collect::<Vec<_>>(),
        [1, 2, 4, 5]
    );
    assert!(t.insert_entry(f.ws, third.clone()));
    assert!(t.insert_entry(f.ws, third.clone()));
    assert_eq!(
        f.entries().iter().map(|e| e.header.seq).collect::<Vec<_>>(),
        [1, 2, 3, 3, 4, 5]
    );
    assert!(t.delete_entry(f.ws, 3));
    assert!(!t.insert_entry(other, third));
    f.assert_valid();
    // An edit breaks the chain; a consistent rewrite from that seq repairs it.
    assert!(t.edit_entry(f.ws, 3, |e| e.payload["to"] = json!("forged")));
    assert!(t.reseal_from(f.ws, 3));
    f.assert_valid();
    // Truncation leaves the head until it is edited too.
    assert!(t.truncate_after(f.ws, 2));
    assert_eq!(f.entries().len(), 2);
    assert_eq!(f.head().seq, 5);
    assert!(t.edit_chain(f.ws, |c| {
        c.head.seq = 2;
        c.head.hash = [0; 32];
    }));
    assert!(t.reseal_from(f.ws, 1));
    f.assert_valid();
    assert!(!t.truncate_after(other, 1));
}

fn is_duplicate_key(r: &Result<Vec<AuditReceipt>, AuditError>) -> bool {
    matches!(r, Err(AuditError::Storage(m)) if m == "audit_events: (chain_id, seq) already exists")
}

#[test]
fn an_append_onto_a_head_moved_back_is_refused_like_a_duplicate_key() {
    let f = fixture();
    f.append((0..4).map(status).collect()).unwrap();
    let seqs = |f: &Fixture| -> Vec<u64> { f.entries().iter().map(|e| e.header.seq).collect() };
    // A writer moves the head back to seq 2 but leaves entries 3 to 5 in place.
    let (second, fifth) = (f.entry(2).header, f.entry(5).header);
    assert!(f.log.tamper().edit_chain(f.ws, |c| {
        c.head.seq = 2;
        c.head.hash = second.entry_hash;
    }));
    // The detection would be seq 3, which is stored: PostgreSQL's primary key (chain_id, seq) refuses that insert,
    // and so does the in-memory log. Nothing is written and the head stays.
    assert!(is_duplicate_key(&f.append(vec![status(9)])));
    assert_eq!(seqs(&f), [1, 2, 3, 4, 5]);
    assert_eq!(f.head().seq, 2);
    // The rolled-back detection holds the workspace and waits for the daemon (spec 08 §6.4 rule 2).
    let tracker = f.log.head_tracker();
    assert!(tracker.hold(f.ws));
    let queued = tracker.drain_detections();
    assert_eq!(queued.len(), 1);
    let det = queued[0].1;
    assert_eq!(
        (
            det.expected_seq,
            det.expected_hash,
            det.found_seq,
            det.found_hash
        ),
        (5, fifth.entry_hash, 2, second.entry_hash)
    );
    // The foreign append of the tamper handle checks no key and keeps the order.
    f.log.tamper().append_foreign(f.ws, status(10)).unwrap();
    assert_eq!(seqs(&f), [1, 2, 3, 3, 4, 5]);
    // Formatting the log while the tamper handle holds its lock does not deadlock.
    assert!(f.log.tamper().edit_entry(f.ws, 1, |_| {
        assert!(format!("{:?}", f.log).contains("None"));
    }));
}

#[test]
fn a_later_append_onto_a_stored_seq_fails_the_transaction() {
    let f = fixture();
    f.append((0..4).map(status).collect()).unwrap();
    // Entries 3 and 4 are deleted and the head moved back to seq 2; entry 5 stays.
    let t = f.log.tamper();
    let second = f.entry(2).header;
    assert!(t.delete_entry(f.ws, 3) && t.delete_entry(f.ws, 4));
    assert!(t.edit_chain(f.ws, |c| {
        c.head.seq = 2;
        c.head.hash = second.entry_hash;
    }));
    let mut tx = f.log.begin_tx();
    // The detection takes seq 3 and the event seq 4, both free; the next append reaches the stored seq 5.
    let r = tx
        .append(AuditTarget::Workspace(f.ws), vec![status(9)])
        .unwrap();
    assert_eq!(r[0].seq, 4);
    assert!(is_duplicate_key(
        &tx.append(AuditTarget::Workspace(f.ws), vec![status(10)])
    ));
    tx.commit();
    // The failed transaction applies nothing; its detection is queued.
    let seqs: Vec<u64> = f.entries().iter().map(|e| e.header.seq).collect();
    assert_eq!(seqs, [1, 2, 5]);
    assert_eq!(f.head().seq, 2);
    assert_eq!(f.log.head_tracker().drain_detections().len(), 1);
}

#[test]
fn the_tamper_handle_edits_checkpoints() {
    let f = fixture();
    f.append(vec![status(1)]).unwrap();
    let cp = checkpoint(&f, 1, None);
    put(&f, &cp).unwrap();
    let t = f.log.tamper();
    assert!(t.edit_checkpoint(f.ws, 1, |c| c.created_at_ms += 1));
    assert_eq!(
        block_on(f.log.checkpoints(f.ws, 1)).unwrap()[0].created_at_ms,
        cp.created_at_ms + 1
    );
    assert!(!t.edit_checkpoint(f.ws, 2, |_| {}));
    assert!(t.delete_checkpoint(f.ws, 1));
    assert!(!t.delete_checkpoint(f.ws, 1));
    assert!(block_on(f.log.checkpoints(f.ws, 1)).unwrap().is_empty());
}

/// Real threads contending for the log's mutex (the contract's case 3 polls its appenders on one thread). Kept
/// small for the fast tier's 100 ms; the stress run is in `slow`.
#[test]
fn concurrent_threads_append_a_gapless_chain() {
    let f = fixture();
    std::thread::scope(|s| {
        for a in 0..8 {
            let log = &f.log;
            let ws = f.ws;
            s.spawn(move || {
                for i in 0..40 {
                    block_on(log.append(AuditTarget::Workspace(ws), vec![status(a * 100 + i)]))
                        .unwrap();
                }
            });
        }
    });
    assert_eq!(f.head().seq, 321);
    f.assert_valid();
}

mod slow {
    use super::*;

    /// Spec 08 Tests, slow tier: 64 tasks × 10,000 events, gapless.
    #[test]
    fn concurrent_stress_64_by_10000() {
        let f = fixture();
        std::thread::scope(|s| {
            for a in 0..64 {
                let log = &f.log;
                let ws = f.ws;
                s.spawn(move || {
                    for i in 0..10_000 {
                        block_on(
                            log.append(AuditTarget::Workspace(ws), vec![status(a * 100_000 + i)]),
                        )
                        .unwrap();
                    }
                });
            }
        });
        assert_eq!(f.head().seq, 640_001);
        f.assert_valid();
    }
}
