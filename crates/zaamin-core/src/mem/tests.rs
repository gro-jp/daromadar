//! `MemJournal` specifics beyond the shared contract: inspection helpers, replayed (idempotent) writes, argument
//! checks and the workers table.

use std::sync::Arc;

use serde_json::json;

use super::MemJournal;
use crate::cron::{MisfirePolicy, ScheduleSpec};
use crate::error::ZaaminError;
use crate::ids::{LeaseToken, RunId, ScheduleId, WorkerId, WorkflowKey};
use crate::inject::IdGen;
use crate::promise::{PromiseSettlement, Rejection};
use crate::state::{EntryKind, EntryState, RunStatus};
use crate::store::{
    AwaitOutcome, EnqueueRequest, JournalStore, LockOutcome, NewEntry, ParentLink, RunFilter,
    StartOutcome, WorkerInfo,
};
use crate::testkit::{SeqIdGen, SimulatedClock};

fn wf() -> WorkflowKey {
    WorkflowKey::new("w", 1).unwrap()
}

fn req(input: serde_json::Value) -> EnqueueRequest {
    EnqueueRequest {
        workflow: wf(),
        input,
        run_id: None,
        idempotency_key: None,
        priority: 0,
        not_before_ms: None,
        labels: json!({}),
        parent: None,
        schedule: None,
    }
}

fn entry(seq: u32, kind: EntryKind, name: &str, state: EntryState) -> NewEntry {
    NewEntry {
        seq,
        kind,
        name: name.to_owned(),
        input_hash: crate::canon::digest(kind.as_str(), name, &json!(null)),
        state,
        output: None,
        attempt: 0,
    }
}

fn store() -> (Arc<SimulatedClock>, Arc<MemJournal>) {
    let clock = SimulatedClock::new(1_000);
    let j = MemJournal::new(clock.clone(), Arc::new(SeqIdGen::new()));
    (clock, j)
}

async fn running(j: &MemJournal, input: serde_json::Value) -> LeaseToken {
    j.enqueue(req(input)).await.unwrap();
    let mut c = j
        .claim(&WorkerId::new("w1").unwrap(), &[wf()], 1, 10_000)
        .await
        .unwrap();
    c.remove(0).lease
}

#[tokio::test]
async fn inspection_helpers() {
    let (_, j) = store();
    assert!(format!("{j:?}").contains("MemJournal"));
    let a = running(&j, json!(1)).await;
    let b = running(&j, json!(2)).await;
    let acquire = |seq| entry(seq, EntryKind::LockAcquire, "k", EntryState::Waiting);
    assert_eq!(
        j.lock_acquire(&a, &[], acquire(0), "k").await.unwrap(),
        LockOutcome::Granted
    );
    assert_eq!(
        j.lock_acquire(&b, &[], acquire(0), "k").await.unwrap(),
        LockOutcome::Parked
    );
    assert_eq!(j.lock_holder("k"), Some((a.run_id, 0)));
    assert_eq!(j.lock_waiters("k"), vec![b.run_id]);
    assert_eq!(j.lock_holder("none"), None);
    assert!(j.lock_waiters("none").is_empty());
    let limited = j
        .list_runs(&RunFilter {
            limit: Some(1),
            ..RunFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(
        limited[0].run_id, a.run_id,
        "ordered by (created_at, run_id)"
    );
    assert!(
        j.load_journal_unfenced(&RunId(uuid::Uuid::from_u128(9)))
            .await
            .unwrap()
            .is_empty()
    );
}

#[derive(Debug)]
struct ConstIds;

impl IdGen for ConstIds {
    fn new_uuid(&self) -> uuid::Uuid {
        uuid::Uuid::from_u128(5)
    }
}

#[tokio::test]
async fn colliding_id_generator_is_reported() {
    let j = MemJournal::new(SimulatedClock::new(0), Arc::new(ConstIds));
    j.enqueue(req(json!(1))).await.unwrap();
    assert_eq!(
        j.enqueue(req(json!(2))).await,
        Err(ZaaminError::Corrupt {
            what: "id_generator"
        })
    );
    assert_eq!(j.list_runs(&RunFilter::default()).await.unwrap().len(), 1);
}

#[tokio::test]
async fn workers_table() {
    let (clock, j) = store();
    let id = WorkerId::new("host-1").unwrap();
    let info = WorkerInfo {
        worker_id: id.clone(),
        host: "host".into(),
        pid: 7,
        registered: vec![wf()],
    };
    j.heartbeat_worker(&info).await.unwrap();
    clock.advance_ms(10);
    j.heartbeat_worker(&info).await.unwrap();
    let row = j.worker_row(&id).unwrap();
    assert_eq!(
        (row.started_at_ms, row.last_seen_at_ms, row.stopped_at_ms),
        (1_000, 1_010, None)
    );
    assert_eq!(row.info, info);
    clock.advance_ms(5);
    j.stop_worker(&id).await.unwrap();
    assert_eq!(j.worker_row(&id).unwrap().stopped_at_ms, Some(1_015));
    j.heartbeat_worker(&info).await.unwrap();
    assert_eq!(j.worker_row(&id).unwrap().stopped_at_ms, None);
    j.stop_worker(&WorkerId::new("other").unwrap())
        .await
        .unwrap();
    assert_eq!(j.worker_row(&WorkerId::new("other").unwrap()), None);
    let bad = WorkerInfo {
        worker_id: WorkerId("bad id!".into()),
        ..info
    };
    assert!(matches!(
        j.heartbeat_worker(&bad).await,
        Err(ZaaminError::InvalidName { .. })
    ));
    assert!(matches!(
        j.claim(&WorkerId(String::new()), &[wf()], 1, 1).await,
        Err(ZaaminError::InvalidName { .. })
    ));
}

#[tokio::test]
async fn replayed_writes_are_idempotent() {
    let (_, j) = store();
    let l = running(&j, json!(1)).await;
    let run = l.run_id;
    // promise_await whose entry is already completed returns the journaled settlement.
    j.resolve_promise(&run, "p", json!(1), "t").await.unwrap();
    let aw = entry(0, EntryKind::PromiseAwait, "p", EntryState::Waiting);
    let first = j.promise_await(&l, &[], aw.clone(), None).await.unwrap();
    assert_eq!(
        first,
        AwaitOutcome::Settled(PromiseSettlement::Resolved(json!(1)))
    );
    assert_eq!(j.promise_await(&l, &[], aw, None).await.unwrap(), first);
    // promise_peek replay returns the recorded value.
    let pk = entry(1, EntryKind::PromisePeek, "q", EntryState::Completed);
    assert_eq!(j.promise_peek(&l, &[], pk.clone()).await.unwrap(), None);
    j.resolve_promise(&run, "q", json!(2), "t").await.unwrap();
    assert_eq!(j.promise_peek(&l, &[], pk).await.unwrap(), None);
    // lock_acquire / lock_release replays.
    let acq = entry(2, EntryKind::LockAcquire, "k", EntryState::Waiting);
    assert_eq!(
        j.lock_acquire(&l, &[], acq.clone(), "k").await.unwrap(),
        LockOutcome::Granted
    );
    assert_eq!(
        j.lock_acquire(&l, &[], acq, "k").await.unwrap(),
        LockOutcome::Granted
    );
    let rel = entry(3, EntryKind::LockRelease, "k", EntryState::Completed);
    j.lock_release(&l, &[], rel.clone(), "k").await.unwrap();
    j.lock_release(&l, &[], rel, "k").await.unwrap();
    assert_eq!(j.lock_holder("k"), None);
    // record_step_started replayed identically.
    let marker = entry(4, EntryKind::StepAmo, "a", EntryState::Started);
    for want in [StartOutcome::Started, StartOutcome::AlreadyStarted] {
        assert_eq!(
            j.record_step_started(&l, &[], marker.clone())
                .await
                .unwrap(),
            want
        );
    }
    // promise_create replay keeps the first entry.
    let cr = entry(5, EntryKind::PromiseCreate, "q", EntryState::Completed);
    let s = j.promise_create(&l, &[], cr.clone(), None).await.unwrap();
    assert_eq!(s.settlement, Some(PromiseSettlement::Resolved(json!(2))));
    assert_eq!(j.promise_create(&l, &[], cr, Some(0)).await.unwrap(), s);
}

#[tokio::test]
async fn argument_checks() {
    let (_, j) = store();
    let l = running(&j, json!(1)).await;
    let run = l.run_id;
    let wrong = entry(0, EntryKind::Now, "", EntryState::Completed);
    let iet = Err(ZaaminError::InvalidEntryTransition);
    assert_eq!(j.park_timer(&l, &[], wrong.clone(), 0).await.map(drop), iet);
    assert_eq!(
        j.record_step_result(&l, &[], wrong.clone(), None).await,
        Err(ZaaminError::InvalidEntryTransition)
    );
    let retry_state = entry(0, EntryKind::Step, "s", EntryState::RetryWait);
    assert_eq!(
        j.record_step_result(&l, &[], retry_state, None).await,
        Err(ZaaminError::InvalidEntryTransition)
    );
    assert_eq!(
        j.record_step_started(&l, &[], wrong.clone()).await,
        Err(ZaaminError::InvalidEntryTransition)
    );
    assert!(matches!(
        j.lock_acquire(
            &l,
            &[],
            entry(0, EntryKind::LockAcquire, "", EntryState::Waiting),
            ""
        )
        .await,
        Err(ZaaminError::InvalidName { .. })
    ));
    assert!(matches!(
        j.promise_create(
            &l,
            &[],
            entry(0, EntryKind::PromiseCreate, "", EntryState::Completed),
            None
        )
        .await,
        Err(ZaaminError::InvalidName { .. })
    ));
    // Rejections are validated and truncated at the store boundary.
    let bad = Rejection {
        code: "Bad Code".into(),
        message: String::new(),
    };
    assert_eq!(
        j.reject_promise(&run, "p", bad, "t").await,
        Err(ZaaminError::InvalidFailureCode)
    );
    let long = Rejection {
        code: "no".into(),
        message: "é".repeat(5_000),
    };
    j.reject_promise(&run, "p", long, "t").await.unwrap();
    match j.get_promise(&run, "p").await.unwrap().unwrap().settlement {
        Some(PromiseSettlement::Rejected(r)) => assert!(r.message.len() <= 4096),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        j.resolve_promise(&run, "q", json!(1), &"x".repeat(129))
            .await,
        Err(ZaaminError::InvalidName { .. })
    ));
    // enqueue_child whose key already names another run conflicts and writes nothing.
    let other = j
        .enqueue(EnqueueRequest {
            idempotency_key: Some("taken".into()),
            ..req(json!(2))
        })
        .await
        .unwrap()
        .run_id();
    let child = RunId(uuid::Uuid::from_u128(0xC0));
    let creq = EnqueueRequest {
        run_id: Some(child),
        idempotency_key: Some("taken".into()),
        parent: Some(ParentLink {
            parent_run_id: run,
            promise_name: "child:c".into(),
            cancel_with_parent: true,
        }),
        ..req(json!(3))
    };
    assert_eq!(
        j.enqueue_child(
            &l,
            &[],
            entry(0, EntryKind::Child, "c", EntryState::Completed),
            creq
        )
        .await,
        Err(ZaaminError::IdempotencyConflict { existing: other })
    );
    assert!(j.load_journal_unfenced(&run).await.unwrap().is_empty());
    assert_eq!(j.get_run(&child).await.unwrap(), None);
    assert_eq!(
        j.get_run(&run).await.unwrap().unwrap().status,
        RunStatus::Running
    );
}

mod slow {
    //! Slow tier (spec 01 §Tests): the 10,000-run claim fairness simulation over `MemJournal`.

    use std::collections::BTreeSet;

    use super::*;

    /// SplitMix64, so the arrival pattern is the same on every run.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            (z ^ (z >> 31)) % n
        }
    }

    /// 10,000 runs arrive in bursts faster than one worker claims them (20 per pass, claim batch 8), with
    /// `not_before` jitter. Every pass must claim exactly the oldest due runs (due time, then run id: the claim
    /// order of spec 01 §9.2 at equal priority), so a run never waits behind younger due runs; once arrivals stop,
    /// the backlog drains in `⌈backlog / batch⌉` passes.
    #[tokio::test]
    async fn claim_fairness_10k_runs_due_order_no_starvation() {
        const TOTAL: usize = 10_000;
        const BATCH: u32 = 8;
        let (clock, j) = store();
        let worker = WorkerId::new("fair").unwrap();
        let mut rng = Rng(42);
        // The model: unclaimed runs by (due, id).
        let mut backlog: BTreeSet<(i64, RunId)> = BTreeSet::new();
        let mut enqueued = 0;
        let mut claimed_total = 0;
        let mut passes_after_arrivals = 0u64;
        let mut max_wait_ms = 0i64;
        while claimed_total < TOTAL {
            let now = crate::inject::Clock::now_ms(&*clock);
            if enqueued < TOTAL {
                for _ in 0..20.min(TOTAL - enqueued) {
                    let not_before = now + i64::try_from(rng.below(50)).unwrap();
                    let mut r = req(json!(enqueued));
                    r.not_before_ms = Some(not_before);
                    let crate::store::EnqueueOutcome::Created(id) = j.enqueue(r).await.unwrap()
                    else {
                        panic!("created");
                    };
                    backlog.insert((not_before.max(now), id));
                    enqueued += 1;
                }
            } else {
                passes_after_arrivals += 1;
            }
            let claimed = j.claim(&worker, &[wf()], BATCH, 60_000).await.unwrap();
            let expected: Vec<(i64, RunId)> = backlog
                .iter()
                .take_while(|(due, _)| *due <= now)
                .take(BATCH as usize)
                .copied()
                .collect();
            let got: Vec<RunId> = claimed.iter().map(|c| c.lease.run_id).collect();
            assert_eq!(
                got,
                expected.iter().map(|(_, id)| *id).collect::<Vec<_>>(),
                "pass at {now}: not the oldest due runs"
            );
            for (due, id) in &expected {
                backlog.remove(&(*due, *id));
                max_wait_ms = max_wait_ms.max(now - due);
            }
            for c in claimed {
                j.complete(&c.lease, &[], json!("done")).await.unwrap();
            }
            claimed_total += got.len();
            clock.advance_ms(1);
        }
        assert!(backlog.is_empty());
        // After the last arrival the backlog (at most TOTAL) drains at one batch per pass.
        let bound = (TOTAL as u64).div_ceil(u64::from(BATCH));
        assert!(
            passes_after_arrivals <= bound,
            "{passes_after_arrivals} > {bound}"
        );
        // A due run waits at most for the runs due before it: the backlog never exceeds TOTAL, so the wait is
        // bounded by TOTAL / BATCH passes of 1 ms each.
        assert!(
            max_wait_ms <= i64::try_from(bound).unwrap(),
            "{max_wait_ms}"
        );
    }
}

/// `expire_worker_leases` makes runs claimable, so it publishes a hint per run like every such write (agy M1
/// review Part 1 #5c; `PgJournal` notifies too).
#[tokio::test]
async fn expire_worker_leases_publishes_hints() {
    let (_, j) = store();
    let l = running(&j, json!(1)).await;
    let wake = j.wake();
    let before = wake.hints_published();
    assert_eq!(
        j.expire_worker_leases(std::slice::from_ref(&l.worker_id))
            .await,
        Ok(1)
    );
    assert_eq!(wake.hints_published(), before + 1);
    assert_eq!(j.expire_worker_leases(&[]).await, Ok(0));
    assert_eq!(wake.hints_published(), before + 1);
}

/// Hands out the given ids, then the last one for ever.
#[derive(Debug)]
struct ListIds(std::sync::Mutex<Vec<u128>>);

impl ListIds {
    fn new(ids: &[u128]) -> Arc<Self> {
        Arc::new(Self(std::sync::Mutex::new(
            ids.iter().rev().copied().collect(),
        )))
    }
}

impl IdGen for ListIds {
    fn new_uuid(&self) -> uuid::Uuid {
        let mut ids = self.0.lock().unwrap();
        let id = if ids.len() > 1 {
            ids.pop()
        } else {
            ids.last().copied()
        };
        uuid::Uuid::from_u128(id.unwrap())
    }
}

fn schedule(name: &str) -> ScheduleSpec {
    ScheduleSpec {
        misfire_policy: MisfirePolicy::RunAll,
        ..ScheduleSpec::new(name, "* * * * *", "UTC", "w", json!({"tick": true}))
    }
}

/// A materialization that runs out of ids on a later tick, or on a later schedule, inserts no run, advances no
/// cursor and publishes no hint (codex M1 review Part 1 #11).
#[tokio::test]
async fn failed_materialization_changes_nothing() {
    for (schedules, ticks) in [(vec!["a"], 3), (vec!["a", "b"], 1)] {
        let clock = SimulatedClock::new(0);
        // Two schedule ids (one unused with a single schedule), then one run id that collides with itself.
        let mut ids: Vec<u128> = (1..=schedules.len() as u128).collect();
        ids.push(9);
        let j = MemJournal::new(clock.clone(), ListIds::new(&ids));
        for name in &schedules {
            j.upsert_schedule(schedule(name)).await.unwrap();
        }
        clock.advance_ms(ticks * 60_000);
        let hints = j.wake().hints_published();
        let before = j.list_schedules().await.unwrap();
        assert_eq!(
            j.materialize_due_ticks(&[wf()], 10).await,
            Err(ZaaminError::Corrupt {
                what: "id_generator"
            })
        );
        assert!(j.list_runs(&RunFilter::default()).await.unwrap().is_empty());
        assert_eq!(j.list_schedules().await.unwrap(), before);
        assert_eq!(j.wake().hints_published(), hints);
    }
}

/// A tick whose run exists already is fired by that run, also when an upsert changed the input since; a run that has
/// the tick's key without being its run blocks the schedule, which is left as it was (codex M1 review Part 1 #10).
/// Neither can be written through the store, so the rows are edited.
#[tokio::test]
async fn existing_runs_of_a_tick_are_checked() {
    let clock = SimulatedClock::new(0);
    let j = MemJournal::new(clock.clone(), Arc::new(SeqIdGen::new()));
    let a = j.upsert_schedule(schedule("a")).await.unwrap();
    clock.advance_ms(60_000);
    let first = j.materialize_due_ticks(&[wf()], 10).await.unwrap();
    let run = first[0].fired[0].run_id;
    let rewind = || {
        j.with_tables(|t| t.schedules.get_mut(&a).unwrap().rec.next_tick_ms = Some(60_000));
    };
    rewind();
    let changed = ScheduleSpec {
        input: json!("changed"),
        ..schedule("a")
    };
    j.upsert_schedule(changed).await.unwrap();
    clock.advance_ms(60_000);
    let again = j.materialize_due_ticks(&[wf()], 10).await.unwrap();
    let fired: Vec<_> = again[0]
        .fired
        .iter()
        .map(|f| (f.tick_ms, f.created))
        .collect();
    assert_eq!(fired, vec![(60_000, false), (120_000, true)]);
    assert_eq!(again[0].fired[0].run_id, run);

    // The second tick's key belongs to a run of another tick, of another schedule, or of none.
    let other = ScheduleId(uuid::Uuid::from_u128(99));
    for (schedule_id, tick_ms) in [
        (Some(a), Some(1)),
        (Some(other), Some(60_000)),
        (None, None),
    ] {
        rewind();
        j.with_tables(|t| {
            let rec = &mut t.runs.get_mut(&run).unwrap().rec;
            (rec.schedule_id, rec.scheduled_for_ms) = (schedule_id, tick_ms);
        });
        let b = j.upsert_schedule(schedule("b")).await.unwrap();
        clock.advance_ms(60_000);
        let runs = j.list_runs(&RunFilter::default()).await.unwrap().len();
        let reports = j.materialize_due_ticks(&[wf()], 1).await.unwrap();
        assert_eq!(
            reports.len(),
            2,
            "a blocked schedule does not use up the limit"
        );
        assert_eq!(reports[0].schedule_id, a);
        assert_eq!(reports[0].blocked_by, Some(run));
        assert!(reports[0].left_due && reports[0].fired.is_empty());
        assert_eq!(reports[1].schedule_id, b);
        assert_eq!((reports[1].blocked_by, reports[1].fired.len()), (None, 1));
        assert_eq!(
            j.list_runs(&RunFilter::default()).await.unwrap().len(),
            runs + 1
        );
        let rec = j.list_schedules().await.unwrap().remove(0);
        assert_eq!((rec.schedule_id, rec.next_tick_ms), (a, Some(60_000)));
        j.delete_schedule(&b).await.unwrap();
    }
}

/// A generator that keeps returning a used schedule id is reported, not asked for ever.
#[tokio::test]
async fn colliding_schedule_id_is_reported() {
    let j = MemJournal::new(SimulatedClock::new(0), Arc::new(ConstIds));
    j.upsert_schedule(schedule("a")).await.unwrap();
    assert_eq!(
        j.upsert_schedule(schedule("b")).await,
        Err(ZaaminError::Corrupt {
            what: "id_generator"
        })
    );
    assert_eq!(j.list_schedules().await.unwrap().len(), 1);
}

/// A `child` row whose output is not a run id (not written by the store) is reported.
#[tokio::test]
async fn unreadable_child_entry_is_corrupt() {
    let (_, j) = store();
    let l = running(&j, json!(1)).await;
    let child = || entry(0, EntryKind::Child, "c", EntryState::Completed);
    let id = j.enqueue_child(&l, &[], child(), req(json!(2))).await;
    let id = id.unwrap();
    for output in [None, Some(json!(1)), Some(json!("x"))] {
        j.with_tables(|t| {
            let row = t.runs.get_mut(&l.run_id).unwrap();
            row.journal.get_mut(&0).unwrap().output = output;
        });
        assert_eq!(
            j.enqueue_child(&l, &[], child(), req(json!(2))).await,
            Err(ZaaminError::Corrupt {
                what: "child_run_id"
            })
        );
    }
    let runs = j.list_runs(&RunFilter::default()).await.unwrap();
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().any(|r| r.run_id == id));
}
