//! Concurrency on a real server (spec 01 §Tests): cancel racing park, lock-order stress, claim fairness.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::json;
use zaamin_core::{
    EntryState, JournalStore, LeaseToken, LockOutcome, NewEntry, RunId, RunStatus, StepFailure,
    WorkflowKey, ZaaminError,
};
use zaamin_pg::PgJournal;

use super::env::{
    LEASE_MS, PgEnv, acquire, promise, registered, release, req, step, timer, worker,
};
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

/// One task: its own workflow key (so its claims only see its own runs) and a sequence of runs.
async fn stress_task(s: Arc<PgJournal>, task: u32, ops: u32) -> u32 {
    let key = WorkflowKey::new(format!("it.stress{task}"), 1).unwrap();
    let keys = [key.clone()];
    let mut rng = Rng(u64::from(task) + 1);
    let mut runs_done = 0;
    let new_run = |n: u32| {
        let mut r = req(json!({"task": task, "n": n}));
        r.workflow = key.clone();
        r
    };
    let mut run = s.enqueue(new_run(0)).await.unwrap().run_id();
    let mut lease: Option<LeaseToken> = None;
    let mut held: Vec<&str> = Vec::new();
    let mut seq: u32 = 0;
    let mut pending: Option<(u32, &str)> = None; // parked acquire to replay
    let mut done = 0;
    while done < ops {
        let Some(l) = lease.clone() else {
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
        match rng.below(10) {
            0..=4 => {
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
            5..=8 => {
                if held.is_empty() {
                    continue;
                }
                let i = usize::try_from(rng.below(held.len() as u64)).unwrap();
                let k = held.remove(i);
                s.lock_release(&l, &[], release(seq, k), k).await.unwrap();
                seq += 1;
            }
            _ => {
                s.cancel_run(&run, "stress").await.unwrap();
                s.finish_cancelled(&l, &[]).await.unwrap();
                runs_done += 1;
                held.clear();
                seq = 0;
                run = s.enqueue(new_run(runs_done)).await.unwrap().run_id();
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
    runs_done + 1
}

pg_test!(lock_order_stress_no_surviving_deadlock, |env| {
    let mut tasks = Vec::new();
    for t in 0..8 {
        tasks.push(tokio::spawn(stress_task(env.store.clone(), t, 500)));
    }
    let mut runs = 0;
    for t in tasks {
        runs += t.await.unwrap();
    }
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
