//! `HeadTracker` rules 1–3 of spec 08 §6.4, driven by a local fake transaction: seal, `begin`, `committed()` or
//! drop, in-flight promotion, and `IntegrityHold` for an `Effect` marker under a detection or the hold. The same
//! rules through `MemAuditTx` are in `mem::tests`; through `transition_call` they are spec 13's ControlStore
//! contract cases.

use super::*;
use crate::chain::genesis_hash;
use crate::payloads::{AuditChainCreated, RunStatusChanged, ToolCallExecuting};
use daromadar_types::{CallId, RunId};
use uuid::Uuid;

const WS: u128 = 2;

fn ws() -> WorkspaceId {
    WorkspaceId::from(Uuid::from_u128(WS))
}

fn genesis() -> ChainHead {
    let chain_id = Uuid::from_u128(1);
    ChainHead {
        chain_id,
        workspace_id: ws(),
        seq: 0,
        hash: genesis_hash(chain_id, ws(), 1_000),
        recorded_at_ms: 1_000,
    }
}

fn status() -> NewAuditEvent {
    NewAuditEvent {
        event: AuditEvent::from(RunStatusChanged {
            run_id: RunId::from(Uuid::from_u128(3)),
            from: "running".into(),
            to: "paused".into(),
            reason_code: "x".into(),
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

fn opts() -> AppendOptions {
    AppendOptions {
        daemon_actor: Some(ActorId::from(Uuid::from_u128(9))),
        max_payload_size: 16 * 1024,
    }
}

/// Seals `n` status events onto `head`, as a writer that bypasses the tracker would (a foreign append).
fn foreign(head: &ChainHead, n: usize) -> ChainHead {
    let mut h = *head;
    for _ in 0..n {
        let e = chain::seal(&h, &status(), 2_000).unwrap();
        h = chain::advance(&h, &e);
    }
    h
}

/// A fake transaction: prepare under the "lock", then commit (apply + `committed()`) or roll back (drop).
fn commit(tracker: &HeadTracker, db: &mut ChainHead, events: &[NewAuditEvent]) -> PreparedAppend {
    let p = tracker.prepare_append(db, events, 3_000, &opts()).unwrap();
    *db = p.head;
    p
}

#[test]
fn an_unknown_chain_is_adopted() {
    let t = HeadTracker::new();
    let h = foreign(&genesis(), 3);
    assert_eq!(t.expected_head(ws()), None);
    assert!(!t.hold(ws()));
    assert_eq!(t.check(ws(), &h), HeadCheck::Match);
    assert_eq!(t.expected_head(ws()), Some(h));
}

#[test]
fn a_foreign_head_is_a_mismatch_with_both_heads() {
    let t = HeadTracker::new();
    let g = genesis();
    t.seed(&g, None);
    assert_eq!(t.check(ws(), &g), HeadCheck::Match);
    let h = foreign(&g, 2);
    assert_eq!(
        t.check(ws(), &h),
        HeadCheck::Mismatch(Mismatch {
            expected_seq: 0,
            expected_hash: g.hash,
            found_seq: 2,
            found_hash: h.hash,
        })
    );
    // Checking does not set the hold; beginning the detecting transaction does.
    assert!(!t.hold(ws()));
}

#[test]
fn rule1_expected_head_changes_only_after_commit() {
    let t = HeadTracker::new();
    let g = genesis();
    t.seed(&g, None);
    let mut db = g;
    let p = commit(&t, &mut db, &[status()]);
    assert_eq!(t.expected_head(ws()), Some(g), "unchanged before commit");
    p.pending.committed();
    assert_eq!(t.expected_head(ws()), Some(db));

    // A rolled-back append leaves the expected head and gives no false mismatch next time.
    let committed = db;
    let p = t.prepare_append(&db, &[status()], 3_000, &opts()).unwrap();
    drop(p);
    assert_eq!(t.expected_head(ws()), Some(committed));
    assert_eq!(t.check(ws(), &committed), HeadCheck::Match);
    assert!(t.drain_detections().is_empty());
    assert!(!t.hold(ws()));
}

#[test]
fn rule1_a_committed_in_flight_head_is_promoted_and_the_late_report_is_a_no_op() {
    let t = HeadTracker::new();
    let g = genesis();
    t.seed(&g, None);
    let mut db = g;
    // A commits, but its committed() runs only after B took the chain lock.
    let a = commit(&t, &mut db, &[status()]);
    let b = t.prepare_append(&db, &[status()], 3_000, &opts()).unwrap();
    assert_eq!(b.requested_from, 0, "B appends normally");
    assert_eq!(t.expected_head(ws()), Some(a.head), "A's head promoted");
    a.pending.committed();
    assert_eq!(
        t.expected_head(ws()),
        Some(a.head),
        "late report is a no-op"
    );
    let b_head = b.head;
    b.pending.committed();
    assert_eq!(t.expected_head(ws()), Some(b_head));
}

#[test]
fn rule1_a_head_equal_to_neither_is_a_mismatch() {
    let t = HeadTracker::new();
    let g = genesis();
    t.seed(&g, None);
    let a = t.prepare_append(&g, &[status()], 3_000, &opts()).unwrap();
    let other = foreign(&g, 1); // seq 1 too, but another entry
    assert_ne!(other.hash, a.head.hash);
    assert!(matches!(t.check(ws(), &other), HeadCheck::Mismatch(_)));
    drop(a);
}

#[test]
fn rule1_a_stale_ticket_is_a_no_op() {
    let t = HeadTracker::new();
    let g = genesis();
    t.seed(&g, None);
    let h1 = foreign(&g, 1);
    let det = Mismatch {
        expected_seq: 0,
        expected_hash: g.hash,
        found_seq: 9,
        found_hash: [9; 32],
    };
    let old = t.begin(ws(), &h1, Some(det));
    let new = t.begin(ws(), &h1, None);
    // The superseded detecting transaction's drop queues nothing and keeps the newer in-flight head.
    drop(old);
    assert!(t.drain_detections().is_empty());
    new.committed();
    assert_eq!(t.expected_head(ws()), Some(h1));
    // A stale committed() changes nothing either.
    let stale = t.begin(ws(), &foreign(&h1, 1), None);
    let _newer = t.begin(ws(), &h1, None);
    stale.committed();
    assert_eq!(t.expected_head(ws()), Some(h1));
}

#[test]
fn rule2_hold_starts_at_detection_and_a_rolled_back_detection_is_kept() {
    let t = HeadTracker::new();
    let g = genesis();
    t.seed(&g, None);
    let h = foreign(&g, 2);
    let p = t.prepare_append(&h, &[status()], 3_000, &opts()).unwrap();
    assert!(t.hold(ws()), "hold on before commit");
    let det = *p.pending.detection().unwrap();
    assert_eq!((det.expected_seq, det.found_seq), (0, 2));
    assert_eq!(p.requested_from, 1);
    drop(p); // rollback
    assert!(t.hold(ws()), "hold stays");
    assert_eq!(t.expected_head(ws()), Some(g), "expected head unchanged");
    assert_eq!(t.drain_detections(), vec![(ws(), det)]);
    assert!(t.drain_detections().is_empty(), "drained once");
    // The next append detects the same foreign head again.
    assert_eq!(t.check(ws(), &h), HeadCheck::Mismatch(det));
}

#[test]
fn rule2_a_committed_detection_adopts_the_chain_and_keeps_the_hold() {
    let t = HeadTracker::new();
    let g = genesis();
    t.seed(&g, None);
    let mut db = foreign(&g, 1);
    let p = commit(&t, &mut db, &[status()]);
    p.pending.committed();
    assert!(t.hold(ws()));
    assert_eq!(t.expected_head(ws()), Some(db));
    assert!(t.drain_detections().is_empty());
    let next = commit(&t, &mut db, &[status()]);
    assert_eq!(next.requested_from, 0, "no second detection");
    next.pending.committed();
    assert!(t.hold(ws()), "nothing clears the hold before m4-telemetry");
}

#[test]
fn rule3_an_effect_marker_is_refused_under_a_detection() {
    let t = HeadTracker::new();
    let g = genesis();
    t.seed(&g, None);
    let h = foreign(&g, 1);
    let err = t
        .prepare_append(&h, &[executing(ToolClass::Effect)], 3_000, &opts())
        .unwrap_err();
    assert!(matches!(err, AuditError::IntegrityHold));
    assert!(t.hold(ws()));
    assert_eq!(t.expected_head(ws()), Some(g));
    let drained = t.drain_detections();
    assert_eq!(drained.len(), 1, "the detection is appended alone");
    assert_eq!(drained[0].1.found_seq, 1);
}

#[test]
fn rule3_an_effect_marker_is_refused_under_the_hold_and_others_pass() {
    let t = HeadTracker::new();
    let mut db = foreign(&genesis(), 1);
    t.seed(&genesis(), None);
    commit(&t, &mut db, &[status()]).pending.committed(); // the detection commits
    assert!(t.hold(ws()));
    assert!(matches!(
        t.prepare_append(
            &db,
            &[status(), executing(ToolClass::Effect)],
            3_000,
            &opts()
        ),
        Err(AuditError::IntegrityHold)
    ));
    assert!(t.drain_detections().is_empty(), "no new detection");
    for class in [ToolClass::IdempotentWrite, ToolClass::Read] {
        let p = commit(&t, &mut db, &[executing(class)]);
        assert_eq!(p.requested_from, 0);
        p.pending.committed();
    }
    // Without a detection or hold an Effect marker passes.
    let t2 = HeadTracker::new();
    t2.seed(&genesis(), None);
    assert!(
        t2.prepare_append(&genesis(), &[executing(ToolClass::Effect)], 3_000, &opts())
            .is_ok()
    );
}

#[test]
fn the_detection_is_sealed_first_with_the_daemon_actor() {
    let t = HeadTracker::new();
    let g = genesis();
    t.seed(&g, None);
    let h = foreign(&g, 2);
    let p = t
        .prepare_append(&h, &[status(), status()], 3_000, &opts())
        .unwrap();
    assert_eq!(p.entries.len(), 3);
    let first = &p.entries[0];
    assert_eq!(first.event_type, "audit.head_mismatch");
    assert_eq!(first.actor_id, opts().daemon_actor);
    assert_eq!(first.run_id, None);
    assert_eq!((first.seq, first.prev_hash), (3, h.hash));
    assert_eq!(first.payload["found_seq"], 2);
    assert_eq!(first.payload["expected_seq"], 0);
    assert_eq!(p.entries[2].seq, 5);
    assert_eq!(p.head.seq, 5);
    assert_eq!(*p.pending.sealed(), p.head);
    assert_eq!(p.pending.workspace_id(), ws());
}

#[test]
fn the_standalone_append_of_a_drained_detection_is_not_doubled() {
    let t = HeadTracker::new();
    let g = genesis();
    t.seed(&g, None);
    let h = foreign(&g, 1);
    drop(t.prepare_append(&h, &[status()], 3_000, &opts()).unwrap());
    let (dws, det) = t.drain_detections()[0];
    assert_eq!(dws, ws());
    let p = t
        .prepare_append(&h, &[det.event(opts().daemon_actor)], 3_000, &opts())
        .unwrap();
    assert_eq!(p.entries.len(), 1, "one audit.head_mismatch, not two");
    assert_eq!(p.requested_from, 0);
    assert_eq!(p.pending.detection(), Some(&det));
    // A detection with other values is prepended as usual.
    let other = Mismatch {
        found_seq: 7,
        ..det
    };
    let q = t
        .prepare_append(&h, &[other.event(None)], 3_000, &opts())
        .unwrap();
    assert_eq!(q.entries.len(), 2);
    drop(q);
    drop(p);
}

#[test]
fn a_failed_detecting_append_still_records_the_detection() {
    let t = HeadTracker::new();
    let g = genesis();
    t.seed(&g, None);
    let h = foreign(&g, 1);
    let bad = NewAuditEvent {
        event: AuditEvent::from(AuditChainCreated {
            chain_id: Uuid::from_u128(1),
            workspace_id: ws(),
            format_version: 9,
        }),
        run_id: None,
        actor_id: None,
    };
    assert!(matches!(
        t.prepare_append(&h, &[status(), bad], 3_000, &opts()),
        Err(AuditError::PayloadNotCanonical(_))
    ));
    assert!(t.hold(ws()));
    assert_eq!(t.drain_detections().len(), 1);
    // Too large is refused the same way.
    let tiny = AppendOptions {
        max_payload_size: 8,
        ..opts()
    };
    assert!(matches!(
        t.prepare_append(&g, &[status()], 3_000, &tiny),
        Err(AuditError::PayloadTooLarge(_))
    ));
}

#[test]
fn reseal_moves_the_in_flight_head_under_the_same_ticket() {
    let t = HeadTracker::new();
    let g = genesis();
    t.seed(&g, None);
    let mut p = t.prepare_append(&g, &[status()], 3_000, &opts()).unwrap();
    let later = foreign(&p.head, 1);
    p.pending.reseal(&later);
    assert_eq!(*p.pending.sealed(), later);
    // The resealed head is promoted when found committed.
    assert_eq!(t.check(ws(), &later), HeadCheck::Match);
    assert_eq!(t.expected_head(ws()), Some(later));
    p.pending.committed();
    // Resealing a stale pending head changes nothing.
    let mut stale = t.begin(ws(), &later, None);
    let fresh = t.begin(ws(), &later, None);
    stale.reseal(&foreign(&later, 1));
    fresh.committed();
    assert_eq!(t.expected_head(ws()), Some(later));
    drop(stale);
}

#[test]
fn seed_reads_the_hold_from_the_chain_and_never_clears_it() {
    let g = genesis();
    let det = Mismatch {
        expected_seq: 1,
        expected_hash: [1; 32],
        found_seq: 2,
        found_hash: [2; 32],
    };
    let ack = Mismatch {
        expected_seq: 2,
        expected_hash: [2; 32],
        ..det
    };
    assert!(det.is_detection());
    assert!(!ack.is_detection());
    // Restart: a chain whose latest head_mismatch is a detection starts held.
    let t = HeadTracker::new();
    t.seed(&g, Some(&det));
    assert!(t.hold(ws()));
    assert_eq!(t.expected_head(ws()), Some(g));
    // A resolved latest head_mismatch, or none, starts unheld.
    let t2 = HeadTracker::new();
    t2.seed(&g, Some(&ack));
    assert!(!t2.hold(ws()));
    t2.seed(&g, None);
    assert!(!t2.hold(ws()));
    // Seeding again never clears a hold that is on.
    t.seed(&g, Some(&ack));
    assert!(t.hold(ws()));
    // Seeding forgets an in-flight head.
    let h1 = foreign(&g, 1);
    let p = t.begin(ws(), &h1, None);
    t.seed(&g, None);
    assert!(matches!(t.check(ws(), &h1), HeadCheck::Mismatch(_)));
    p.committed();
    assert_eq!(t.expected_head(ws()), Some(g), "stale after seed");
}

#[test]
fn mismatch_payload_round_trip() {
    let m = Mismatch {
        expected_seq: 4,
        expected_hash: [4; 32],
        found_seq: 6,
        found_hash: [6; 32],
    };
    let p = m.to_payload();
    assert!(p.is_detection());
    assert_eq!(Mismatch::from_payload(&p), m);
    let ev = m.event(None);
    assert_eq!(ev.event.event_type(), "audit.head_mismatch");
    assert_eq!((ev.run_id, ev.actor_id), (None, None));
    assert!(is_effect_marker(&executing(ToolClass::Effect)));
    assert!(!is_effect_marker(&executing(ToolClass::Read)));
    assert!(!is_effect_marker(&status()));
    let t = HeadTracker::new();
    t.seed(&genesis(), None);
    assert!(format!("{t:?}").contains("HeadTracker"));
    let pending = t.begin(ws(), &genesis(), Some(m));
    assert!(format!("{pending:?}").contains("PendingHead"));
    pending.committed();
}

#[test]
fn a_stored_head_mismatch_seeds_the_tracker() {
    let g = genesis();
    let m = Mismatch {
        expected_seq: 0,
        expected_hash: g.hash,
        found_seq: 2,
        found_hash: [2; 32],
    };
    let sealed = chain::seal(&g, &m.event(None), 5).unwrap();
    let mut stored = sealed.into_stored(g.chain_id);
    assert_eq!(Mismatch::from_entry(&stored), Some(m));
    // A damaged payload counts as a detection.
    stored.payload = serde_json::json!({"x": 1});
    let damaged = Mismatch::from_entry(&stored).unwrap();
    assert!(damaged.is_detection());
    assert_eq!(damaged.found_seq, stored.header.seq);
    // Another event type is no head_mismatch.
    let other = chain::seal(&g, &status(), 5)
        .unwrap()
        .into_stored(g.chain_id);
    assert_eq!(Mismatch::from_entry(&other), None);
}

#[test]
fn the_same_rolled_back_detection_is_queued_once() {
    let t = HeadTracker::new();
    let g = genesis();
    t.seed(&g, None);
    let h = foreign(&g, 1);
    drop(t.prepare_append(&h, &[status()], 3_000, &opts()).unwrap());
    drop(t.prepare_append(&h, &[status()], 3_000, &opts()).unwrap());
    assert_eq!(t.drain_detections().len(), 1);
}
