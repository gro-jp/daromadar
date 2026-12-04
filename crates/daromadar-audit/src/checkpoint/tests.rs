//! Checkpoint writer tests (spec 08 Tests): the cadence with a simulated clock, the write order and its retries,
//! the startup reconciliation, and the line format.

use daromadar_types::{SeededIdGen, SimulatedClock};

use super::*;
use crate::contract::block_on;
use crate::test_support::{START_MS, Scenario};
use crate::{CheckpointSig, MemAuditLog};

const TEN_MIN: u64 = 10 * 60 * 1000;

fn tick(s: &mut Scenario) -> WriteReport {
    block_on(s.writer.tick()).unwrap()
}

#[test]
fn cadence_rules() {
    let c = Cadence::from_config(&AuditConfig::default());
    assert_eq!(
        c,
        Cadence {
            every_events: 256,
            every_ms: TEN_MIN
        }
    );
    let s = Scenario::new();
    let mut info = s.chain();
    let head = |seq: u64| ChainHead { seq, ..info.head };
    let t0 = info.created_at_ms;
    assert_eq!(c.due(&info, &head(255), t0), None);
    assert_eq!(c.due(&info, &head(256), t0), Some(Trigger::Events));
    // Ten minutes since the chain's creation, with events.
    assert_eq!(
        c.due(&info, &head(2), t0 + 600_000),
        Some(Trigger::Interval)
    );
    assert_eq!(c.due(&info, &head(2), t0 + 599_999), None);
    // After a checkpoint at seq 40: its own checkpoint_written (seq 41) alone is not growth.
    info.last_checkpoint_seq = 40;
    info.last_checkpoint_at_ms = Some(t0 + 1_000);
    assert_eq!(c.due(&info, &head(41), t0 + 1_000 + 600_000), None);
    assert_eq!(c.due(&info, &head(42), t0 + 1_000 + 599_999), None);
    assert_eq!(
        c.due(&info, &head(42), t0 + 1_000 + 600_000),
        Some(Trigger::Interval)
    );
    assert_eq!(c.due(&info, &head(296), t0), Some(Trigger::Events));

    // every_events of 1 or 0 on an idle chain: the last checkpoint's own checkpoint_written is not growth either.
    for every_events in [0, 1] {
        let c = Cadence { every_events, ..c };
        assert_eq!(c.due(&info, &head(40), t0 + 1_000), None);
        assert_eq!(c.due(&info, &head(41), t0 + 1_000), None);
        assert_eq!(c.due(&info, &head(42), t0 + 1_000), Some(Trigger::Events));
    }
}

#[test]
fn cadence_256_events_trigger() {
    let mut s = Scenario::new();
    s.append(254);
    assert!(tick(&mut s).written.is_empty(), "head 255");
    s.append(1);
    let r = tick(&mut s);
    assert!(r.failed.is_empty());
    let cp = &r.written[0];
    assert_eq!((cp.checkpoint_no, cp.seq, cp.prev_digest), (1, 256, None));
    // The file line first, then the row and audit.checkpoint_written.
    assert_eq!(s.files.lines(s.ws).len(), 1);
    assert_eq!(s.db_checkpoints(), vec![cp.clone()]);
    let written = &s.entries()[256];
    assert_eq!(written.header.event_type, "audit.checkpoint_written");
    assert_eq!(s.chain().last_checkpoint_no, 1);
    assert_eq!(
        s.writer.created_digest(cp.chain_id, 1),
        Some(cp.digest().unwrap())
    );
}

#[test]
fn cadence_ten_minutes_with_events_and_idle_chain() {
    let mut s = Scenario::new();
    s.append(5);
    assert!(tick(&mut s).written.is_empty());
    s.clock.advance_ms(TEN_MIN);
    let first = tick(&mut s).written.remove(0);
    assert_eq!((first.checkpoint_no, first.seq), (1, 6));
    // Idle: only the checkpoint's own event since, so no checkpoint at any later tick.
    for _ in 0..3 {
        s.clock.advance_ms(TEN_MIN);
        assert!(tick(&mut s).written.is_empty());
    }
    // One event more: the time base is the last checkpoint, long past, so the next tick writes #2.
    s.append(1);
    let second = tick(&mut s).written.remove(0);
    assert_eq!((second.checkpoint_no, second.seq), (2, 8));
    assert_eq!(second.prev_digest, Some(first.digest().unwrap()));
}

#[test]
fn shutdown_triggers_once() {
    let mut s = Scenario::new();
    let other = s.new_chain();
    s.append(3);
    let r = block_on(s.writer.shutdown()).unwrap();
    assert_eq!(
        r.written.len(),
        1,
        "the other chain holds only audit.chain_created"
    );
    assert_eq!(r.written[0].workspace_id, s.ws);
    assert!(block_on(s.writer.shutdown()).unwrap().written.is_empty());
    s.append_to(other, 2);
    assert_eq!(
        block_on(s.writer.shutdown()).unwrap().written[0].workspace_id,
        other
    );
}

#[test]
fn checkpoint_now_and_unknown_chains() {
    let mut s = Scenario::new();
    let cp = s.checkpoint();
    assert_eq!((cp.checkpoint_no, cp.seq), (1, 1));
    // The head is now the checkpoint's own event, which is anchored by the next request.
    let next = s.checkpoint();
    assert_eq!((next.checkpoint_no, next.seq), (2, 2));
    assert_eq!(s.verify().error_count, 0);
    // A chain the tracker never saw: nothing to anchor.
    let clock = std::sync::Arc::new(SimulatedClock::new(START_MS));
    let log = std::sync::Arc::new(MemAuditLog::new(
        clock.clone(),
        std::sync::Arc::new(SeededIdGen::new(5)),
    ));
    let mut w = CheckpointWriter::new(
        log.clone(),
        s.files.clone(),
        HeadTracker::new(),
        clock,
        Cadence {
            every_events: 1,
            every_ms: 0,
        },
    );
    let ws = s.new_chain();
    block_on(log.ensure_chain(ws)).unwrap();
    assert_eq!(block_on(w.checkpoint_now(ws)).unwrap(), None);
    assert!(block_on(w.tick()).unwrap().written.is_empty());
    assert!(format!("{w:?}").starts_with("CheckpointWriter"));
}

#[test]
fn checkpoint_built_from_the_tracker_head() {
    let mut s = Scenario::new();
    s.append(2);
    let tracked = s.log.head_tracker().expected_head(s.ws).unwrap();
    let foreign = s.event(99);
    s.log.tamper().append_foreign(s.ws, foreign).unwrap();
    let cp = s.checkpoint();
    assert_eq!((cp.seq, cp.entry_hash), (tracked.seq, tracked.hash));
    assert!(
        s.log.head_tracker().hold(s.ws),
        "the row's append detected the foreign entry"
    );
}

#[test]
fn failed_writes_keep_one_line_per_checkpoint() {
    // The database write fails after the file line: the same checkpoint is stored at the next call.
    let mut s = Scenario::new();
    s.append(3);
    s.log.fail_next_appends(1);
    let err = block_on(s.writer.checkpoint_now(s.ws)).unwrap_err();
    assert!(matches!(err, CheckpointError::Store(_)), "{err}");
    assert_eq!(s.files.lines(s.ws).len(), 1);
    assert!(s.db_checkpoints().is_empty());
    s.append(2);
    let stored = block_on(s.writer.checkpoint_now(s.ws)).unwrap().unwrap();
    assert_eq!(
        (stored.checkpoint_no, stored.seq),
        (1, 4),
        "the pending one, not a new one"
    );
    assert_eq!(s.files.lines(s.ws).len(), 1);
    assert_eq!(s.db_checkpoints(), vec![stored]);

    // The file append fails: nothing reaches the database, and the retry writes the line once.
    s.files.fail_next_appends(1);
    s.clock.advance_ms(TEN_MIN);
    let r = tick(&mut s);
    assert!(r.written.is_empty());
    assert!(matches!(r.failed[0].1, CheckpointError::File(_)));
    assert_eq!(s.db_checkpoints().len(), 1);
    let r = tick(&mut s);
    assert_eq!(r.written[0].checkpoint_no, 2);
    assert_eq!(s.files.lines(s.ws).len(), 2);
    assert_eq!(s.verify().error_count, 0);
    assert_eq!(
        err.to_string(),
        "audit store: storage: injected append failure"
    );
}

/// Checkpoint #1 written to the file only, as a crash between §7.4 steps 3 and 4 leaves it.
fn crashed_after_file_line() -> (Scenario, Checkpoint) {
    let mut s = Scenario::new();
    s.append(4);
    let head = s.chain().head;
    let cp = Checkpoint {
        chain_id: head.chain_id,
        workspace_id: s.ws,
        checkpoint_no: 1,
        seq: head.seq,
        entry_hash: head.hash,
        entry_recorded_at_ms: head.recorded_at_ms,
        created_at_ms: head.recorded_at_ms + 1,
        prev_digest: None,
        signature: None,
    };
    let line = CheckpointLine::new(&cp).unwrap().encode().unwrap();
    crate::CheckpointFileStore::append(&*s.files, s.ws, &line).unwrap();
    (s, cp)
}

#[test]
fn startup_reconciliation_inserts_missing_rows() {
    let (mut s, cp) = crashed_after_file_line();
    let r = block_on(s.writer.reconcile_startup()).unwrap();
    assert_eq!(
        r,
        ReconcileReport {
            inserted: vec![(s.ws, 1)],
            left_in_file: vec![]
        }
    );
    assert_eq!(s.db_checkpoints(), vec![cp.clone()]);
    assert_eq!(
        s.writer.created_digest(cp.chain_id, 1),
        None,
        "not created by this process"
    );
    // Idempotent, and the next checkpoint chains to the reconciled one.
    assert_eq!(
        block_on(s.writer.reconcile_startup()).unwrap(),
        ReconcileReport::default()
    );
    s.append(1);
    let next = s.checkpoint();
    assert_eq!(next.prev_digest, Some(cp.digest().unwrap()));
    assert_eq!(s.verify().error_count, 0);
    // A missing directory reads as no lines.
    s.files.set_directory_present(false);
    assert_eq!(
        block_on(s.writer.reconcile_startup()).unwrap(),
        ReconcileReport::default()
    );
}

#[test]
fn startup_recovery_never_inserts_line_beyond_db_head() {
    // An older database restored under a newer checkpoint file: the line names a seq past the head.
    let (mut s, cp) = crashed_after_file_line();
    let beyond = Checkpoint {
        checkpoint_no: 2,
        seq: cp.seq + 5,
        prev_digest: Some(cp.digest().unwrap()),
        ..cp.clone()
    };
    let line = CheckpointLine::new(&beyond).unwrap().encode().unwrap();
    crate::CheckpointFileStore::append(&*s.files, s.ws, &line).unwrap();
    let r = block_on(s.writer.reconcile_startup()).unwrap();
    assert_eq!(r.inserted, vec![(s.ws, 1)]);
    assert_eq!(r.left_in_file, vec![(s.ws, 1)]);
    assert_eq!(s.db_checkpoints(), vec![cp.clone()]);

    // Lines that are signed, chain to nothing, name another entry, or do not recompute stay in the file.
    let variants: [fn(&mut Checkpoint); 4] = [
        |c| {
            c.signature = Some(CheckpointSig {
                public_key: [1; 32],
                key_id: [2; 8],
                signed_at_ms: 3,
                sig: [4; 64],
            })
        },
        |c| c.prev_digest = Some([9; 32]),
        |c| c.entry_hash = [5; 32],
        |c| c.created_at_ms += 1,
    ];
    for (i, change) in variants.into_iter().enumerate() {
        let (mut s, cp) = crashed_after_file_line();
        let mut bad = cp.clone();
        change(&mut bad);
        let mut line = CheckpointLine::new(&bad).unwrap();
        if i == 3 {
            line.digest = cp.digest().unwrap();
        }
        s.files.set_lines(s.ws, vec![line.encode().unwrap()]);
        let r = block_on(s.writer.reconcile_startup()).unwrap();
        assert_eq!(
            (r.inserted.len(), r.left_in_file.clone()),
            (0, vec![(s.ws, 1)]),
            "variant {i}"
        );
        assert!(s.db_checkpoints().is_empty());
    }
}

#[test]
fn line_format_round_trips() {
    let s = Scenario::new();
    let head = s.chain().head;
    let mut cp = Checkpoint {
        chain_id: head.chain_id,
        workspace_id: s.ws,
        checkpoint_no: 2,
        seq: 1,
        entry_hash: head.hash,
        entry_recorded_at_ms: head.recorded_at_ms,
        created_at_ms: START_MS + 3,
        prev_digest: Some([0xab; 32]),
        signature: None,
    };
    let line = CheckpointLine::new(&cp).unwrap();
    let text = line.encode().unwrap();
    assert!(text.starts_with(r#"{"format":1,"chain_id":""#));
    assert!(text.ends_with(r#""public_key":null,"key_id":null,"signed_at_ms":null,"sig":null}"#));
    assert_eq!(CheckpointLine::parse(&text).unwrap(), line);
    cp.signature = Some(CheckpointSig {
        public_key: [1; 32],
        key_id: [2; 8],
        signed_at_ms: 3,
        sig: [0xff; 64],
    });
    let signed = CheckpointLine::new(&cp).unwrap();
    assert_eq!(signed.digest, line.digest);
    let text = signed.encode().unwrap();
    assert!(
        text.ends_with(&format!(r#""sig":"{}/w=="}}"#, "/".repeat(84))),
        "{text}"
    );
    assert_eq!(CheckpointLine::parse(&text).unwrap(), signed);

    let bad = |t: &str| CheckpointLine::parse(t).unwrap_err();
    assert_eq!(bad("{}"), LineError::Malformed);
    assert_eq!(
        bad(&text.replace(r#""format":1"#, r#""format":2"#)),
        LineError::Format(2)
    );
    assert_eq!(
        bad(&text.replace(r#""signed_at_ms":3"#, r#""signed_at_ms":null"#)),
        LineError::Signature
    );
    let short_sig = text.replace(
        &text[text.find(r#""sig":""#).unwrap()..],
        r#""sig":"AAAA"}"#,
    );
    assert_eq!(bad(&short_sig), LineError::Signature);
    assert_eq!(
        bad(&text.replace('}', r#","extra":1}"#)),
        LineError::Malformed
    );
    assert_eq!(
        LineError::Format(2).to_string(),
        "unknown checkpoint line format 2"
    );
}

#[test]
fn mem_checkpoint_store() {
    let s = MemCheckpointStore::default();
    let ws = daromadar_types::WorkspaceId::from(uuid::Uuid::from_u128(1));
    assert_eq!(s.read_all(ws).unwrap(), Vec::<String>::new());
    s.append(ws, "a").unwrap();
    s.append(ws, "b").unwrap();
    assert_eq!(s.read_all(ws).unwrap(), ["a", "b"]);
    assert_eq!(
        s.append(ws, "c\nd").unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    s.fail_next_appends(1);
    assert!(s.append(ws, "c").is_err());
    s.append(ws, "c").unwrap();
    assert_eq!(s.lines(ws), ["a", "b", "c"]);
    let gone = MemCheckpointStore::without_directory();
    assert_eq!(
        gone.read_all(ws).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(
        gone.append(ws, "a").unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    gone.set_directory_present(true);
    assert!(gone.read_all(ws).unwrap().is_empty());
}

/// The daemon runs the writer and the verifier on tokio tasks, so their futures must be `Send`.
#[test]
fn futures_are_send() {
    fn send<T: Send>(_: &T) {}
    let mut s = Scenario::new();
    let ws = s.ws;
    send(&s.writer.tick());
    send(&s.writer.shutdown());
    send(&s.writer.checkpoint_now(ws));
    send(&s.writer.reconcile_startup());
    let opts = crate::VerifyOptions::default();
    send(&crate::verify_workspace(&*s.log, &*s.files, ws, &opts));
    send(&crate::verify_all(&*s.log, &*s.files, &opts));
}
