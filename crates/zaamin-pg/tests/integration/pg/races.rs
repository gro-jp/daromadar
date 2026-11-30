//! Concurrency on a real server (spec 01 §Tests): cancel racing park, lock-order stress, claim fairness.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::json;
use zaamin_core::{
    CancelOutcome, EntryState, JournalStore, LeaseToken, LockOutcome, NewEntry, PromiseSettlement,
    Rejection, ResolveOutcome, RunId, RunStatus, StepFailure, WorkerId, WorkflowKey, ZaaminError,
};
use zaamin_pg::PgJournal;

use super::env::{
    LEASE_MS, PgEnv, acquire, local, promise, registered, release, req, step, timer, worker,
};
use super::history;
use super::store::pg_test;

#[derive(Debug, Clone, Copy)]
enum ParkKind {
    Promise,
    Timer,
    Lock,
    Retry,
}

async fn park(
    s: &PgJournal,
    lease: &LeaseToken,
    kind: ParkKind,
    now: i64,
) -> Result<String, ZaaminError> {
    Ok(match kind {
        ParkKind::Promise => format!(
            "{:?}",
            s.promise_await(
                lease,
                &[],
                promise(0, zaamin_core::EntryKind::PromiseAwait, "p"),
                None
            )
            .await?
        ),
        ParkKind::Timer => format!(
            "{:?}",
            s.park_timer(lease, &[], timer(0, "t"), now + 60_000)
                .await?
        ),
        ParkKind::Lock => format!(
            "{:?}",
            s.lock_acquire(lease, &[], acquire(0, "k"), "k").await?
        ),
        ParkKind::Retry => {
            let e = NewEntry {
                attempt: 1,
                ..step(0, "s", EntryState::RetryWait, None)
            };
            let f = StepFailure {
                code: "x".into(),
                message: String::new(),
                attempts: 1,
            };
            format!(
                "{:?}",
                s.record_step_retry(lease, &[], e, f, now + 60_000, true)
                    .await?
            )
        }
    })
}

pg_test!(
    cancel_racing_park_never_leaves_cancelled_run_parked,
    |env| {
        let s = env.store.clone();
        let (_holder, lh) = env.running(json!("holder")).await;
        s.lock_acquire(&lh, &[], acquire(0, "k"), "k")
            .await
            .unwrap();
        let now = env.now().await;
        for kind in [
            ParkKind::Promise,
            ParkKind::Timer,
            ParkKind::Lock,
            ParkKind::Retry,
        ] {
            for i in 0..12 {
                let (id, lease) = env
                    .running(json!({"kind": format!("{kind:?}"), "i": i}))
                    .await;
                let (s1, s2) = (s.clone(), s.clone());
                let l = lease.clone();
                let cancel_first = i % 2 == 0;
                let t1 = tokio::spawn(async move {
                    if !cancel_first {
                        tokio::task::yield_now().await;
                    }
                    s1.cancel_run(&id, "race").await
                });
                let t2 = tokio::spawn(async move {
                    if cancel_first {
                        tokio::task::yield_now().await;
                    }
                    park(&s2, &l, kind, now).await
                });
                let cancel = t1.await.unwrap().unwrap();
                let parked = t2.await.unwrap();
                let r = env.run(id).await;
                assert!(
                    !(r.status == RunStatus::Waiting && r.cancel_requested_at_ms.is_some()),
                    "{kind:?}: cancelled run left parked ({cancel:?}, {parked:?})"
                );
                match r.status {
                    RunStatus::Cancelled => {}
                    RunStatus::Running => {
                        assert_eq!(parked.unwrap(), "Cancelled", "{kind:?}");
                        s.finish_cancelled(&lease, &[]).await.unwrap();
                    }
                    other => panic!("{kind:?}: unexpected status {other:?}"),
                }
                assert_eq!(env.status(id).await, RunStatus::Cancelled);
            }
        }
        let waiters: i64 = sqlx::query_scalar("SELECT count(*) FROM zaamin.lock_waiters")
            .fetch_one(&env.owner)
            .await
            .unwrap();
        assert_eq!(waiters, 0);
    }
);

/// SplitMix64, deterministic per task.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const KEYS: [&str; 4] = ["k0", "k1", "k2", "k3"];

/// What the stress tasks did that the tables do not show.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct StressCounts {
    runs: u32,
    /// Runs cancelled while they waited for a key (or had just been handed it).
    parked_cancels: u32,
    /// Runs taken over by another worker.
    reclaims: u32,
    /// Writes of the old owner refused during a takeover.
    stale_writes_refused: u32,
    /// Promises that several resolvers and the sweep raced for.
    promise_races: u32,
    /// Such promises that the deadline won.
    timeouts: u32,
}

/// What the stress tasks share: each task's current run, and the settlement of every run's promise `shared` as the
/// resolvers saw it.
#[derive(Debug)]
struct StressShared {
    runs: Vec<Mutex<Option<RunId>>>,
    seen: Mutex<BTreeMap<RunId, PromiseSettlement>>,
}

impl StressShared {
    fn current(&self, task: u32) -> Option<RunId> {
        *self.runs[usize::try_from(task).unwrap()].lock().unwrap()
    }

    fn set_current(&self, task: u32, run: RunId) {
        *self.runs[usize::try_from(task).unwrap()].lock().unwrap() = Some(run);
    }

    /// Every resolver of a promise must see the same settlement.
    fn saw(&self, run: RunId, s: PromiseSettlement) {
        let mut seen = self.seen.lock().unwrap();
        let first = seen.entry(run).or_insert_with(|| s.clone());
        assert_eq!(*first, s, "promise `shared` of {run}");
    }
}

/// The settlement that the answer of a resolve (with `mine`) implies.
fn settled_as(r: ResolveOutcome, mine: PromiseSettlement) -> PromiseSettlement {
    match r {
        ResolveOutcome::Settled | ResolveOutcome::Duplicate => mine,
        ResolveOutcome::Conflict(other) => other,
    }
}

/// Takes the run of `l` away from its worker while that worker writes, and returns the new owner's lease. Returns
/// the number of the old owner's writes that were refused, and whether the racing write got in (at `seq`).
async fn stress_takeover(
    s: &PgJournal,
    l: &LeaseToken,
    next: &WorkerId,
    keys: &[WorkflowKey],
    seq: u32,
    held: Option<&str>,
) -> (LeaseToken, u32, bool) {
    let lost = |r: &Result<(), ZaaminError>| matches!(r, Err(ZaaminError::LeaseLost { reason: _ }));
    let mut refused = 0;
    let old = [l.worker_id.clone()];
    let entry = [local(seq, 1)];
    let (write, expired) = tokio::join!(s.commit_entries(l, &entry), s.expire_worker_leases(&old));
    assert_eq!(expired.unwrap(), 1);
    let written = write.is_ok();
    if !written {
        assert!(lost(&write), "{write:?}");
        refused += 1;
    }
    // The lease has expired: whatever the order, a write that races the takeover is refused. It may hold the run
    // row while the claim looks (SKIP LOCKED), so the claim is repeated.
    let late = [local(seq + 1, 2)];
    let (mut claimed, zombie) =
        tokio::join!(s.claim(next, keys, 1, LEASE_MS), s.commit_entries(l, &late));
    assert!(lost(&zombie), "{zombie:?}");
    refused += 1;
    while claimed.as_ref().unwrap().is_empty() {
        claimed = s.claim(next, keys, 1, LEASE_MS).await;
    }
    let new = claimed.unwrap().remove(0).lease;
    assert_eq!((new.run_id, new.epoch), (l.run_id, l.epoch + 1));
    // And after it, a stale release of a key the run still holds is refused too.
    if let Some(k) = held {
        let r = s.lock_release(l, &[], release(seq + 1, k), k).await;
        assert!(lost(&r), "{r:?}");
        refused += 1;
    }
    (new, refused, written)
}

/// Creates promise `p{seq}` with a deadline that may be near and lets two resolvers and the deadline sweep race for
/// it. Returns whether the deadline won.
async fn stress_promise_race(s: &PgJournal, l: &LeaseToken, seq: u32, deadline_in: i64) -> bool {
    let run = l.run_id;
    let name = format!("p{seq}");
    let deadline = s.store_now_ms().await.unwrap() + deadline_in;
    let entry = promise(seq, zaamin_core::EntryKind::PromiseCreate, &name);
    let created = s
        .promise_create(l, &[], entry, Some(deadline))
        .await
        .unwrap();
    let rejection = Rejection {
        code: "no".to_owned(),
        message: String::new(),
    };
    let (a, b, swept) = tokio::join!(
        s.resolve_promise(&run, &name, json!(seq), "stress:a"),
        s.reject_promise(&run, &name, rejection.clone(), "stress:b"),
        s.sweep_expired_promises(64)
    );
    swept.unwrap();
    let (a, b) = (a.unwrap(), b.unwrap());
    assert!(
        a != ResolveOutcome::Settled || b != ResolveOutcome::Settled,
        "settled twice"
    );
    let a = settled_as(a, PromiseSettlement::Resolved(json!(seq)));
    let b = settled_as(b, PromiseSettlement::Rejected(rejection));
    assert_eq!(a, b, "both resolvers see the one settlement");
    if let Some(early) = created.settlement {
        assert_eq!(early, a);
    }
    let row = s.get_promise(&run, &name).await.unwrap().unwrap();
    assert_eq!(row.settlement.as_ref(), Some(&a));
    a == PromiseSettlement::TimedOut
}

/// One task: its own workflow key (so its claims only see its own runs) and a sequence of runs.
async fn stress_task(
    s: Arc<PgJournal>,
    shared: Arc<StressShared>,
    task: u32,
    ops: u32,
) -> StressCounts {
    let key = WorkflowKey::new(format!("it.stress{task}"), 1).unwrap();
    let keys = [key.clone()];
    let mut rng = Rng(u64::from(task) + 1);
    let mut runs_done = 0;
    let mut counts = StressCounts::default();
    let new_run = |n: u32| {
        let mut r = req(json!({"task": task, "n": n}));
        r.workflow = key.clone();
        r
    };
    let mut run = s.enqueue(new_run(0)).await.unwrap().run_id();
    shared.set_current(task, run);
    let mut lease: Option<LeaseToken> = None;
    let mut held: Vec<&str> = Vec::new();
    let mut seq: u32 = 0;
    let mut pending: Option<(u32, &str)> = None; // parked acquire to replay
    let mut done = 0;
    while done < ops {
        let Some(l) = lease.clone() else {
            // Sometimes the parked run is cancelled, whether it still waits or the key is being handed to it.
            if pending.is_some() && rng.below(20) == 0 {
                assert_eq!(
                    s.cancel_run(&run, "stress parked").await.unwrap(),
                    CancelOutcome::Finalized
                );
                done += 1;
                counts.parked_cancels += 1;
                runs_done += 1;
                held.clear();
                seq = 0;
                pending = None;
                run = s.enqueue(new_run(runs_done)).await.unwrap().run_id();
                shared.set_current(task, run);
                continue;
            }
            let c = s
                .claim(&worker(100 + task), &keys, 1, LEASE_MS)
                .await
                .unwrap();
            match c.into_iter().next() {
                Some(c) => {
                    assert_eq!(c.lease.run_id, run);
                    lease = Some(c.lease.clone());
                    if let Some((at, k)) = pending.take() {
                        let out = s
                            .lock_acquire(&c.lease, &[], acquire(at, k), k)
                            .await
                            .unwrap();
                        assert_eq!(out, LockOutcome::Granted, "replayed acquire after hand-off");
                        held.push(k);
                    }
                }
                None => tokio::time::sleep(std::time::Duration::from_millis(1)).await,
            }
            continue;
        };
        done += 1;
        match rng.below(16) {
            0..=6 => {
                let max = held.iter().max().copied();
                let free: Vec<&str> = KEYS
                    .iter()
                    .copied()
                    .filter(|k| max.is_none_or(|m| *k > m))
                    .collect();
                if free.is_empty() {
                    continue;
                }
                let k = free[usize::try_from(rng.below(free.len() as u64)).unwrap()];
                match s.lock_acquire(&l, &[], acquire(seq, k), k).await {
                    Ok(LockOutcome::Granted) => {
                        held.push(k);
                        seq += 1;
                    }
                    Ok(LockOutcome::Parked) => {
                        pending = Some((seq, k));
                        seq += 1;
                        lease = None;
                    }
                    Ok(LockOutcome::Cancelled) => panic!("no cancel was requested"),
                    // A parked waiter keeps its lower keys (spec 01 §5.5); the ascending order rules out cycles.
                    Err(e) => panic!("acquire: {e}"),
                }
            }
            7..=10 => {
                if held.is_empty() {
                    continue;
                }
                let i = usize::try_from(rng.below(held.len() as u64)).unwrap();
                let k = held.remove(i);
                s.lock_release(&l, &[], release(seq, k), k).await.unwrap();
                seq += 1;
            }
            11 | 12 => {
                // Another worker takes the run over, with its keys; the first one is left with a stale lease.
                let other = worker(1_000 * (task + 1) + u32::try_from(l.epoch).unwrap());
                let (new, refused, written) =
                    stress_takeover(&s, &l, &other, &keys, seq, held.first().copied()).await;
                seq += u32::from(written);
                counts.reclaims += 1;
                counts.stale_writes_refused += refused;
                lease = Some(new);
            }
            13 => {
                let deadline_in = i64::try_from(rng.below(6)).unwrap();
                let timed_out = stress_promise_race(&s, &l, seq, deadline_in).await;
                seq += 1;
                counts.promise_races += 1;
                counts.timeouts += u32::from(timed_out);
            }
            14 => {
                // Promise `shared` of some task's current run, while that task writes, parks or ends the run.
                let n = u32::try_from(shared.runs.len()).unwrap();
                let other = u32::try_from(rng.below(u64::from(n))).unwrap();
                if let Some(id) = shared.current(other) {
                    let mine = PromiseSettlement::Resolved(json!(task));
                    match s
                        .resolve_promise(&id, "shared", json!(task), "stress")
                        .await
                    {
                        Ok(r) => shared.saw(id, settled_as(r, mine)),
                        Err(ZaaminError::RunTerminal { run_id }) => assert_eq!(run_id, id),
                        Err(e) => panic!("resolve: {e}"),
                    }
                }
            }
            _ => {
                s.cancel_run(&run, "stress").await.unwrap();
                s.finish_cancelled(&l, &[]).await.unwrap();
                runs_done += 1;
                held.clear();
                seq = 0;
                run = s.enqueue(new_run(runs_done)).await.unwrap().run_id();
                shared.set_current(task, run);
                lease = None;
            }
        }
    }
    // Drain: get the lease back if parked, then finish (releasing every key).
    loop {
        if let Some(l) = lease.take() {
            s.finish_cancelled(&l, &[]).await.unwrap();
            break;
        }
        let c = s
            .claim(&worker(100 + task), &keys, 1, LEASE_MS)
            .await
            .unwrap();
        match c.into_iter().next() {
            Some(c) => lease = Some(c.lease),
            None => tokio::time::sleep(std::time::Duration::from_millis(1)).await,
        }
    }
    counts.runs = runs_done + 1;
    counts
}

pg_test!(lock_order_stress_no_surviving_deadlock, |env| {
    history::install(&env).await;
    let shared = Arc::new(StressShared {
        runs: (0..8).map(|_| Mutex::new(None)).collect(),
        seen: Mutex::new(BTreeMap::new()),
    });
    // The clock moves on (by less than a lease in total), so that some deadlines pass while they are raced for.
    let stop = Arc::new(AtomicBool::new(false));
    let (owner, stop2) = (env.owner.clone(), Arc::clone(&stop));
    let ticker = tokio::spawn(async move {
        for _ in 0..LEASE_MS / 2 {
            if stop2.load(Ordering::SeqCst) {
                return;
            }
            sqlx::query("UPDATE zaamin_test.fake_clock SET ms = ms + 1")
                .execute(&owner)
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    });
    let mut tasks = tokio::task::JoinSet::new();
    for t in 0..8 {
        tasks.spawn(stress_task(
            env.store.clone(),
            Arc::clone(&shared),
            t,
            1_500,
        ));
    }
    let mut runs = 0;
    let mut counts = StressCounts::default();
    // In the order they end: a task that fails ends the test, although others may wait for its keys. The bound is
    // for a waiter that is never handed its key (the whole test takes seconds).
    let patience = std::time::Duration::from_secs(200);
    while let Some(t) = tokio::time::timeout(patience, tasks.join_next())
        .await
        .expect("a task waits for a key it is never handed")
    {
        let c = t.unwrap();
        runs += c.runs;
        counts.parked_cancels += c.parked_cancels;
        counts.reclaims += c.reclaims;
        counts.stale_writes_refused += c.stale_writes_refused;
        counts.promise_races += c.promise_races;
        counts.timeouts += c.timeouts;
    }
    stop.store(true, Ordering::SeqCst);
    ticker.await.unwrap();
    let (locks, waiters): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM zaamin.locks), (SELECT count(*) FROM zaamin.lock_waiters)",
    )
    .fetch_one(&env.owner)
    .await
    .unwrap();
    assert_eq!((locks, waiters), (0, 0));
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM zaamin.runs WHERE status NOT IN ('completed','failed','cancelled')",
    )
    .fetch_one(&env.owner)
    .await
    .unwrap();
    assert_eq!(open, 0);
    assert_eq!(
        env.store
            .list_runs(&zaamin_core::RunFilter::default())
            .await
            .unwrap()
            .len(),
        usize::try_from(runs).unwrap()
    );
    // Invariant 3: no accepted write carries an epoch above its run's current epoch.
    let bad: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM zaamin.steps s JOIN zaamin.runs r USING (run_id) WHERE s.lease_epoch > r.lease_epoch",
    )
    .fetch_one(&env.owner)
    .await
    .unwrap();
    assert_eq!(bad, 0);
    // Invariants 3 to 5 at the time of each write, from the recorded history.
    let writes = history::check_writes(&env).await;
    let grants = history::check_grants(&env).await;
    let settlements = history::check_settlements(&env).await;
    let seen = shared.seen.lock().unwrap().clone();
    for (run, s) in &seen {
        let stored = env.store.get_promise(run, "shared").await.unwrap().unwrap();
        assert_eq!(stored.settlement.as_ref(), Some(s), "{run}");
    }
    // The workload reached what the checks are about.
    let what = format!("{counts:?} {writes:?} {grants:?} {settlements:?}");
    assert!(counts.parked_cancels > 0 && grants.left > 0, "{what}");
    assert!(counts.reclaims > 0 && writes.reclaimed > 0, "{what}");
    assert!(counts.stale_writes_refused >= counts.reclaims, "{what}");
    assert!(counts.promise_races > 0 && counts.timeouts > 0, "{what}");
    assert!(counts.timeouts < counts.promise_races, "{what}");
    assert!(grants.contended_hand_offs > 0, "{what}");
    assert!(
        ["resolved", "timed_out"]
            .iter()
            .all(|st| settlements.by_state.contains_key(*st)),
        "{what}"
    );
    println!("{what}");
});

pg_test!(claim_fairness_due_order_within_bound, |env| {
    let s = env.store.as_ref();
    let mut ids = Vec::with_capacity(1_000);
    for i in 0..1_000 {
        ids.push(s.enqueue(req(json!(i))).await.unwrap().run_id());
        env.advance(1).await;
    }
    let batch = 8u32;
    let mut got: Vec<RunId> = Vec::new();
    let mut passes = 0;
    while got.len() < ids.len() {
        passes += 1;
        let c = s
            .claim(&worker(1), &registered(), batch, LEASE_MS)
            .await
            .unwrap();
        assert!(!c.is_empty());
        got.extend(c.into_iter().map(|c| c.lease.run_id));
    }
    assert_eq!(passes, 1_000usize.div_ceil(8));
    assert_eq!(got, ids, "claimed in due order");
    assert_eq!(got.iter().collect::<BTreeSet<_>>().len(), 1_000);
});

// ---- forced commit orders (spec 11 §3.3 "two-connection race tests") ----

/// Sessions of this test database that wait for a lock (row, tuple or transaction lock).
async fn lock_waiters(env: &PgEnv) -> i64 {
    sqlx::query_scalar(
        "SELECT count(DISTINCT l.pid) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
         WHERE NOT l.granted AND a.datname = current_database()",
    )
    .fetch_one(&env.owner)
    .await
    .unwrap()
}

/// Waits (real time, at most 30 s) until `n` sessions wait for a lock.
async fn until_waiters(env: &PgEnv, n: i64) {
    for _ in 0..3_000 {
        if lock_waiters(env).await >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("{n} sessions never queued on the run row");
}

/// Two operations on two pool connections, forced to commit in the order `first`, `second`: a third (owner)
/// connection holds the run row lock while `first` queues on it and then `second`; PostgreSQL grants row lock
/// waiters in queue order, so the commit order is fixed while both really run concurrently.
async fn in_commit_order<A, B>(
    env: &PgEnv,
    run: RunId,
    first: A,
    second: B,
) -> (A::Output, B::Output)
where
    A: std::future::Future + Send + 'static,
    A::Output: Send + 'static,
    B: std::future::Future + Send + 'static,
    B::Output: Send + 'static,
{
    let mut tx = env.owner.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM zaamin.runs WHERE run_id = $1 FOR UPDATE")
        .bind(run.0)
        .execute(&mut *tx)
        .await
        .unwrap();
    let before = lock_waiters(env).await;
    let a = tokio::spawn(first);
    until_waiters(env, before + 1).await;
    let b = tokio::spawn(second);
    until_waiters(env, before + 2).await;
    tx.commit().await.unwrap();
    (a.await.unwrap(), b.await.unwrap())
}

pg_test!(cancel_racing_promise_park_in_both_commit_orders, |env| {
    for cancel_first in [true, false] {
        let (id, lease) = env.running(json!({"cancel_first": cancel_first})).await;
        let (s1, s2) = (env.store.clone(), env.store.clone());
        let l = lease.clone();
        let cancel = async move { s1.cancel_run(&id, "race").await.unwrap() };
        let park = async move {
            s2.promise_await(
                &l,
                &[],
                promise(0, zaamin_core::EntryKind::PromiseAwait, "p"),
                None,
            )
            .await
            .unwrap()
        };
        if cancel_first {
            let (c, p) = in_commit_order(&env, id, cancel, park).await;
            assert_eq!(c, zaamin_core::CancelOutcome::Requested);
            // The fence saw the committed cancel: no park, the run keeps its lease.
            assert_eq!(p, zaamin_core::AwaitOutcome::Cancelled);
            assert_eq!(env.status(id).await, RunStatus::Running);
            env.store.finish_cancelled(&lease, &[]).await.unwrap();
        } else {
            let (p, c) = in_commit_order(&env, id, park, cancel).await;
            assert_eq!(p, zaamin_core::AwaitOutcome::Parked);
            // cancel_run found the run parked and finalized it directly.
            assert_eq!(c, zaamin_core::CancelOutcome::Finalized);
        }
        let r = env.run(id).await;
        assert_eq!(
            r.status,
            RunStatus::Cancelled,
            "cancel_first = {cancel_first}"
        );
        assert_eq!((r.wait_kind, r.next_wake_at_ms), (None, None));
        let p = env.store.get_promise(&id, "p").await.unwrap().unwrap();
        assert_eq!(p.state, zaamin_core::PromiseState::Cancelled);
    }
});

pg_test!(
    cancel_racing_timer_lock_and_retry_park_in_both_commit_orders,
    |env| {
        let s = env.store.clone();
        let (_holder, lh) = env.running(json!("holder")).await;
        s.lock_acquire(&lh, &[], acquire(0, "k"), "k")
            .await
            .unwrap();
        let now = env.now().await;
        for kind in [ParkKind::Timer, ParkKind::Lock, ParkKind::Retry] {
            for cancel_first in [true, false] {
                let what = format!("{kind:?}, cancel_first = {cancel_first}");
                let (id, lease) = env.running(json!(what)).await;
                let (s1, s2) = (s.clone(), s.clone());
                let l = lease.clone();
                let cancel = async move { s1.cancel_run(&id, "race").await.unwrap() };
                let parked = async move { park(&s2, &l, kind, now).await.unwrap() };
                if cancel_first {
                    let (c, p) = in_commit_order(&env, id, cancel, parked).await;
                    assert_eq!(c, CancelOutcome::Requested, "{what}");
                    // The fence saw the committed cancel: no park, no waiter, the run keeps its lease.
                    assert_eq!(p, "Cancelled", "{what}");
                    let r = env.run(id).await;
                    assert_eq!(r.status, RunStatus::Running, "{what}");
                    assert_eq!(r.lease_epoch, lease.epoch, "{what}");
                    assert_eq!(waiter_count(&env).await, 0, "{what}");
                    s.finish_cancelled(&lease, &[]).await.unwrap();
                } else {
                    let (p, c) = in_commit_order(&env, id, parked, cancel).await;
                    assert_eq!(p, "Parked", "{what}");
                    // cancel_run found the run parked and finalized it directly.
                    assert_eq!(c, CancelOutcome::Finalized, "{what}");
                }
                let r = env.run(id).await;
                assert_eq!(r.status, RunStatus::Cancelled, "{what}");
                assert_eq!((r.wait_kind, r.next_wake_at_ms), (None, None), "{what}");
                assert_eq!(waiter_count(&env).await, 0, "{what}");
            }
        }
        assert_eq!(env.run(lh.run_id).await.status, RunStatus::Running);
    }
);

async fn waiter_count(env: &PgEnv) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM zaamin.lock_waiters")
        .fetch_one(&env.owner)
        .await
        .unwrap()
}

/// A run parked on promise `p` with the given deadline.
async fn parked_on_p(env: &PgEnv, input: serde_json::Value, deadline: i64) -> RunId {
    let (id, lease) = env.running(input).await;
    let parked = env
        .store
        .promise_await(
            &lease,
            &[],
            promise(0, zaamin_core::EntryKind::PromiseAwait, "p"),
            Some(deadline),
        )
        .await
        .unwrap();
    assert_eq!(parked, zaamin_core::AwaitOutcome::Parked);
    id
}

/// The run replays the settlement and completes.
async fn replays(env: &PgEnv, id: RunId, deadline: i64, want: PromiseSettlement) {
    assert_eq!(env.status(id).await, RunStatus::Queued);
    let l = env.claim(id, 2).await.lease;
    let entry = promise(0, zaamin_core::EntryKind::PromiseAwait, "p");
    let got = env
        .store
        .promise_await(&l, &[], entry, Some(deadline))
        .await
        .unwrap();
    assert_eq!(got, zaamin_core::AwaitOutcome::Settled(want));
    env.store.complete(&l, &[], json!("done")).await.unwrap();
}

pg_test!(
    resolve_before_the_deadline_racing_the_sweep_after_it,
    |env| {
        history::install(&env).await;
        // The resolver decided before the deadline and has not committed yet (it waits for the promise row) when the
        // deadline passes and the sweep finds the promise due.
        let now = env.now().await;
        let id = parked_on_p(&env, json!("in flight"), now + 1_000).await;
        let mut gate = env.owner.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM zaamin.promises WHERE run_id = $1 FOR UPDATE")
            .bind(id.0)
            .execute(&mut *gate)
            .await
            .unwrap();
        let before = lock_waiters(&env).await;
        let s = env.store.clone();
        let resolve =
            tokio::spawn(async move { s.resolve_promise(&id, "p", json!("in time"), "t").await });
        until_waiters(&env, before + 1).await;
        env.advance(1_000).await;
        let s = env.store.clone();
        let sweep = tokio::spawn(async move { s.sweep_expired_promises(10).await });
        until_waiters(&env, before + 2).await;
        gate.commit().await.unwrap();
        assert_eq!(resolve.await.unwrap().unwrap(), ResolveOutcome::Settled);
        assert_eq!(sweep.await.unwrap().unwrap(), 0, "the sweep came second");
        let in_time = PromiseSettlement::Resolved(json!("in time"));
        let p = env.store.get_promise(&id, "p").await.unwrap().unwrap();
        assert_eq!(p.settlement.as_ref(), Some(&in_time));
        assert_eq!(p.settled_by.as_deref(), Some("t"));
        replays(&env, id, now + 1_000, in_time).await;

        // The resolver was called before the deadline but got the run row only after it: it decides by the clock under
        // the lock, so it records the timeout itself, and the sweep behind it finds nothing to do.
        let now = env.now().await;
        let id = parked_on_p(&env, json!("late"), now + 1_000).await;
        let mut gate = env.owner.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM zaamin.runs WHERE run_id = $1 FOR UPDATE")
            .bind(id.0)
            .execute(&mut *gate)
            .await
            .unwrap();
        let before = lock_waiters(&env).await;
        let s = env.store.clone();
        let resolve = tokio::spawn(async move { s.resolve_promise(&id, "p", json!(1), "t").await });
        until_waiters(&env, before + 1).await;
        env.advance(1_000).await;
        let s = env.store.clone();
        let sweep = tokio::spawn(async move { s.sweep_expired_promises(10).await });
        until_waiters(&env, before + 2).await;
        gate.commit().await.unwrap();
        assert_eq!(
            resolve.await.unwrap().unwrap(),
            ResolveOutcome::Conflict(PromiseSettlement::TimedOut)
        );
        assert_eq!(sweep.await.unwrap().unwrap(), 0);
        replays(&env, id, now + 1_000, PromiseSettlement::TimedOut).await;

        // Unforced: a resolver that starts before the deadline races the passing of the deadline and the sweep.
        for i in 0..30 {
            let now = env.now().await;
            let id = parked_on_p(&env, json!(i), now + 1).await;
            let barrier = Arc::new(tokio::sync::Barrier::new(2));
            let (s, b) = (env.store.clone(), Arc::clone(&barrier));
            let resolve = tokio::spawn(async move {
                b.wait().await;
                s.resolve_promise(&id, "p", json!(i), "t").await.unwrap()
            });
            barrier.wait().await;
            env.advance(1).await;
            let swept = env.store.sweep_expired_promises(10).await.unwrap();
            let resolved = resolve.await.unwrap();
            let p = env.store.get_promise(&id, "p").await.unwrap().unwrap();
            let mine = PromiseSettlement::Resolved(json!(i));
            let want = settled_as(resolved.clone(), mine.clone());
            assert_eq!(
                p.settlement.as_ref(),
                Some(&want),
                "round {i}: {resolved:?}"
            );
            if resolved == ResolveOutcome::Settled {
                assert_eq!((swept, want), (0, mine), "round {i}");
            } else {
                assert_eq!(want, PromiseSettlement::TimedOut, "round {i}");
            }
            let l = env.claim(id, 2).await.lease;
            env.store.complete(&l, &[], json!(null)).await.unwrap();
        }
        // One settlement per promise, none of them ever changed.
        let settled = history::check_settlements(&env).await;
        assert_eq!(settled.by_state.values().sum::<usize>(), 32, "{settled:?}");
    }
);

pg_test!(resolve_racing_timeout_one_terminal_settlement, |env| {
    for resolve_first in [true, false] {
        let (id, lease) = env.running(json!({"resolve_first": resolve_first})).await;
        let now = env.now().await;
        let parked = env
            .store
            .promise_await(
                &lease,
                &[],
                promise(0, zaamin_core::EntryKind::PromiseAwait, "p"),
                Some(now + 1_000),
            )
            .await
            .unwrap();
        assert_eq!(parked, zaamin_core::AwaitOutcome::Parked);
        // The deadline has passed by the store clock when both race.
        env.advance(1_000).await;
        let (s1, s2) = (env.store.clone(), env.store.clone());
        let resolve = async move {
            s1.resolve_promise(&id, "p", json!("late"), "t")
                .await
                .unwrap()
        };
        let sweep = async move { s2.sweep_expired_promises(10).await.unwrap() };
        let (resolved, swept) = if resolve_first {
            in_commit_order(&env, id, resolve, sweep).await
        } else {
            let (sw, r) = in_commit_order(&env, id, sweep, resolve).await;
            (r, sw)
        };
        // Exactly one timeout transition: by the resolver (which enforces the deadline) or by the sweep.
        assert_eq!(
            resolved,
            zaamin_core::ResolveOutcome::Conflict(zaamin_core::PromiseSettlement::TimedOut)
        );
        assert_eq!(
            swept,
            u64::from(!resolve_first),
            "resolve_first = {resolve_first}"
        );
        let p = env.store.get_promise(&id, "p").await.unwrap().unwrap();
        assert_eq!(
            (p.state, p.settled_by.as_deref()),
            (zaamin_core::PromiseState::TimedOut, Some("zaamin:deadline"))
        );
        // The parked run was requeued once and replays the timeout.
        assert_eq!(env.status(id).await, RunStatus::Queued);
        let l2 = env.claim(id, 2).await.lease;
        assert_eq!(
            env.store
                .promise_await(
                    &l2,
                    &[],
                    promise(0, zaamin_core::EntryKind::PromiseAwait, "p"),
                    Some(now + 1_000)
                )
                .await
                .unwrap(),
            zaamin_core::AwaitOutcome::Settled(zaamin_core::PromiseSettlement::TimedOut)
        );
        env.store.complete(&l2, &[], json!("done")).await.unwrap();
    }
    // Before the deadline the sweep does not touch the run, so there is no race to order; the contract case
    // `deadline_race_resolve_first` pins that the resolver wins there.
});

pg_test!(concurrent_claims_have_exactly_one_owner, |env| {
    // One due run, four claimers released at once on four connections, 25 rounds.
    for round in 0..25 {
        let id = env.start(json!({"round": round})).await;
        let barrier = Arc::new(tokio::sync::Barrier::new(4));
        let mut tasks = Vec::new();
        for w in 0..4 {
            let (s, b) = (env.store.clone(), Arc::clone(&barrier));
            tasks.push(tokio::spawn(async move {
                b.wait().await;
                s.claim(&worker(w), &registered(), 1, LEASE_MS)
                    .await
                    .unwrap()
            }));
        }
        let mut owners = Vec::new();
        for t in tasks {
            owners.extend(t.await.unwrap());
        }
        assert_eq!(owners.len(), 1, "round {round}: one owner");
        assert_eq!(owners[0].lease.run_id, id);
        assert_eq!(owners[0].lease.epoch, 1);
        env.store
            .complete(&owners[0].lease, &[], json!(round))
            .await
            .unwrap();
    }
    // Many due runs: concurrent batches are disjoint and cover every run.
    let mut ids = BTreeSet::new();
    for i in 0..64 {
        ids.insert(env.start(json!({"bulk": i})).await);
    }
    let barrier = Arc::new(tokio::sync::Barrier::new(4));
    let mut tasks = Vec::new();
    for w in 0..4 {
        let (s, b) = (env.store.clone(), Arc::clone(&barrier));
        tasks.push(tokio::spawn(async move {
            b.wait().await;
            let mut got = Vec::new();
            loop {
                let c = s
                    .claim(&worker(w), &registered(), 5, LEASE_MS)
                    .await
                    .unwrap();
                if c.is_empty() {
                    return got;
                }
                got.extend(c.into_iter().map(|c| c.lease.run_id));
            }
        }));
    }
    let mut seen = Vec::new();
    for t in tasks {
        seen.extend(t.await.unwrap());
    }
    assert_eq!(seen.len(), ids.len(), "no run claimed twice");
    assert_eq!(seen.into_iter().collect::<BTreeSet<_>>(), ids);
});

// ---- the store clock is read after the run row lock (codex M1 review Part 1 #1) ----

/// Holds the run row `FOR SHARE` (a fenced read) while `op` queues on it, moves the store clock past the lease
/// expiry and only then lets `op` lock the row. No other worker reclaims the run in between.
async fn blocked_across_expiry<F>(env: &PgEnv, run: RunId, op: F) -> F::Output
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    let mut tx = env.owner.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM zaamin.runs WHERE run_id = $1 FOR SHARE")
        .bind(run.0)
        .execute(&mut *tx)
        .await
        .unwrap();
    let before = lock_waiters(env).await;
    let task = tokio::spawn(op);
    until_waiters(env, before + 1).await;
    env.advance(2).await;
    tx.commit().await.unwrap();
    task.await.unwrap()
}

pg_test!(renew_blocked_across_expiry_is_lease_lost, |env| {
    let (id, lease) = env.running(json!("renew")).await;
    let expires = env.run(id).await.lease_expires_at_ms;
    // One millisecond before the expiry when the renewal starts, one after when it gets the row.
    env.advance(LEASE_MS - 1).await;
    let (s, l) = (env.store.clone(), lease.clone());
    let out = blocked_across_expiry(&env, id, async move { s.renew(&l, LEASE_MS).await }).await;
    assert_eq!(
        out,
        Err(ZaaminError::LeaseLost {
            reason: zaamin_core::LeaseLostReason::Expired
        })
    );
    let r = env.run(id).await;
    assert_eq!(
        r.lease_expires_at_ms, expires,
        "the dead lease was not extended"
    );
    assert_eq!(r.lease_epoch, lease.epoch);
});

pg_test!(write_blocked_across_expiry_is_lease_lost, |env| {
    let (id, lease) = env.running(json!("write")).await;
    env.advance(LEASE_MS - 1).await;
    let (s, l) = (env.store.clone(), lease.clone());
    let write = async move {
        s.record_step_result(
            &l,
            &[],
            step(0, "s", EntryState::Completed, Some(json!(1))),
            None,
        )
        .await
    };
    let out = blocked_across_expiry(&env, id, write).await;
    assert_eq!(
        out,
        Err(ZaaminError::LeaseLost {
            reason: zaamin_core::LeaseLostReason::Expired
        })
    );
    assert!(
        env.store
            .load_journal_unfenced(&id)
            .await
            .unwrap()
            .is_empty(),
        "nothing committed after the expiry"
    );
});

// ---- every journal transaction runs at READ COMMITTED (codex M1 review Part 1 #4) ----

pg_test!(lock_hand_off_with_repeatable_read_session_default, |env| {
    // A pool whose sessions default to REPEATABLE READ (a role or server setting the store must not inherit).
    let rr = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .after_connect(|conn, _| {
            Box::pin(async move {
                use sqlx::Executor;
                conn.execute("SET search_path TO ''").await?;
                conn.execute("SET default_transaction_isolation TO 'repeatable read'")
                    .await?;
                Ok(())
            })
        })
        .connect(&env.db.app_url)
        .await
        .unwrap();
    let iso: String = sqlx::query_scalar("SHOW default_transaction_isolation")
        .fetch_one(&rr)
        .await
        .unwrap();
    assert_eq!(iso, "repeatable read");
    let store = Arc::new(PgJournal::new(
        rr.clone(),
        Arc::new(zaamin_core::testkit::SeqIdGen::new()),
    ));
    // The hand-off by a release and by a terminal transition (whose plan is read before and after locking).
    for by_complete in [false, true] {
        let (h, lh) = env.running(json!("holder")).await;
        assert_eq!(
            store
                .lock_acquire(&lh, &[], acquire(0, "k"), "k")
                .await
                .unwrap(),
            LockOutcome::Granted
        );
        let (w, lw) = env.running(json!("waiter")).await;
        // Another session holds the key's advisory lock, so the waiter queues on it first and the holder's release
        // second: the release starts (and, at REPEATABLE READ, takes its snapshot) before the waiter commits.
        let mut gate = env.owner.acquire().await.unwrap();
        sqlx::query("SELECT pg_advisory_lock(zaamin.key_hash('k'))")
            .execute(&mut *gate)
            .await
            .unwrap();
        let before = lock_waiters(&env).await;
        let s = store.clone();
        let waiter =
            tokio::spawn(async move { s.lock_acquire(&lw, &[], acquire(0, "k"), "k").await });
        until_waiters(&env, before + 1).await;
        let s = store.clone();
        let lh2 = lh.clone();
        let holder = tokio::spawn(async move {
            if by_complete {
                s.complete(&lh, &[], json!("done")).await
            } else {
                s.lock_release(&lh, &[], release(1, "k"), "k").await
            }
        });
        until_waiters(&env, before + 2).await;
        sqlx::query("SELECT pg_advisory_unlock(zaamin.key_hash('k'))")
            .execute(&mut *gate)
            .await
            .unwrap();
        drop(gate);
        assert_eq!(waiter.await.unwrap().unwrap(), LockOutcome::Parked);
        holder.await.unwrap().unwrap();
        // The release saw the committed waiter and handed the key over.
        let (holder_of_k, waiters): (Option<uuid::Uuid>, i64) = sqlx::query_as(
            "SELECT (SELECT holder_run_id FROM zaamin.locks WHERE lock_key = 'k'), \
                (SELECT count(*) FROM zaamin.lock_waiters)",
        )
        .fetch_one(&env.owner)
        .await
        .unwrap();
        assert_eq!(
            (holder_of_k, waiters),
            (Some(w.0), 0),
            "holder {h}, by_complete = {by_complete}"
        );
        assert_eq!(env.status(w).await, RunStatus::Queued);
        // Both runs end, so the next round starts with a free key.
        store.cancel_run(&w, "next round").await.unwrap();
        store.cancel_run(&h, "next round").await.unwrap();
        if !by_complete {
            env.store.finish_cancelled(&lh2, &[]).await.unwrap();
        }
    }
    drop(store);
    rr.close().await;
});
