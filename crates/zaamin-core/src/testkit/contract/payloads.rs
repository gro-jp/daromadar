//! Contract cases: payloads that a store cannot hold or would give back changed (spec 01 §3 limits): U+0000, deep
//! nesting, numbers that `JSONB` rewrites, failure codes.
//!
//! PostgreSQL `JSONB` rejects `\u0000` and `TEXT` rejects the NUL byte, while an in-memory store could keep
//! them. Every store refuses such payloads with the same domain error, and removes U+0000 from failure and
//! rejection messages and cancel reasons, so a run behaves the same on every backend.

use serde_json::{Value, json};

use super::ContractEnv;
use super::fixture::{
    Fx, Must, acquire, assert_err, caller_id, child_entry, local, promise, registered, req, step,
};
use crate::admin::PromiseResolver;
use crate::cron::ScheduleSpec;
use crate::error::ZaaminError;
use crate::limits::{self, MAX_JSON_DEPTH, normalized_json};
use crate::promise::{PromiseSettlement, Rejection};
use crate::state::{EntryKind, EntryState, RunStatus};
use crate::step::StepFailure;
use crate::store::{AwaitOutcome, EnqueueRequest, ResolveOutcome, ScheduledTick};
use crate::workflow::RunFailure;

fn nul(what: &'static str) -> ZaaminError {
    ZaaminError::NulCharacter { what }
}

/// Inputs, labels, promise values, step outputs, run outputs and schedule payloads containing U+0000 are
/// refused with `NulCharacter` and write nothing; keys with it are invalid names; failure and rejection
/// messages and cancel reasons are stored without it.
pub async fn nul_in_payload_handled_identically(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    // External entry points.
    assert_err(
        fx.store.enqueue(req(json!({"a": "x\u{0}y"}))).await,
        &nul("input"),
        "NUL in an input string",
    );
    assert_err(
        fx.store.enqueue(req(json!({"k\u{0}": 1}))).await,
        &nul("input"),
        "NUL in an input key",
    );
    let labelled = EnqueueRequest {
        labels: json!({"l": ["\u{0}"]}),
        ..req(json!(1))
    };
    assert_err(
        fx.store.enqueue(labelled).await,
        &nul("labels"),
        "NUL in labels",
    );
    let keyed = EnqueueRequest {
        idempotency_key: Some("k\u{0}".to_owned()),
        ..req(json!(1))
    };
    assert_err(
        fx.store.enqueue(keyed).await,
        &ZaaminError::InvalidName {
            what: "idempotency_key",
        },
        "NUL in an idempotency key",
    );
    assert!(fx.all_runs().await.is_empty());
    let schedule = ScheduleSpec::new("s", "* * * * *", "UTC", "contract.w", json!("\u{0}"));
    assert_err(
        fx.store.upsert_schedule(schedule).await,
        &nul("input"),
        "NUL in a schedule input",
    );
    assert!(fx.store.list_schedules().await.must("list").is_empty());

    let (id, lease) = fx.running(json!(1)).await;
    assert_err(
        fx.store
            .resolve_promise(&id, "p", json!(["\u{0}"]), "t")
            .await,
        &nul("promise_value"),
        "NUL in a promise value",
    );
    assert_eq!(fx.store.get_promise(&id, "p").await.must("get"), None);
    let rejection = Rejection {
        code: "denied".to_owned(),
        message: "a\u{0}b".to_owned(),
    };
    assert_eq!(
        fx.store
            .reject_promise(&id, "q", rejection, "t")
            .await
            .must("reject"),
        ResolveOutcome::Settled
    );
    assert_eq!(
        fx.settlement(id, "q").await,
        Some(PromiseSettlement::Rejected(Rejection {
            code: "denied".to_owned(),
            message: "ab".to_owned(),
        }))
    );

    // Fenced writes.
    assert_err(
        fx.store
            .record_step_result(
                &lease,
                &[],
                step(0, "s", EntryState::Completed, Some(json!("a\u{0}b"))),
                None,
            )
            .await,
        &nul("step_output"),
        "NUL in a step output",
    );
    assert!(!fx.has_entry(id, 0).await);
    let failure = StepFailure {
        code: "bad\u{0}".to_owned(),
        message: "m\u{0}n".to_owned(),
        attempts: 1,
    };
    fx.store
        .record_step_result(
            &lease,
            &[],
            step(0, "s", EntryState::Failed, None),
            Some(failure),
        )
        .await
        .must("failed step with NUL in its failure");
    assert_eq!(
        fx.entry(id, 0).await.failure,
        Some(StepFailure {
            code: "bad".to_owned(),
            message: "mn".to_owned(),
            attempts: 1,
        })
    );
    assert_err(
        fx.store
            .lock_acquire(&lease, &[], acquire(1, "k"), "k\u{0}")
            .await,
        &ZaaminError::InvalidName { what: "lock_key" },
        "NUL in a lock key",
    );
    assert_err(
        fx.store
            .complete(&lease, &[], json!({"out": "\u{0}"}))
            .await,
        &nul("output"),
        "NUL in a run output",
    );
    assert_eq!(fx.status(id).await, RunStatus::Running);
    fx.store
        .fail(
            &lease,
            &[],
            RunFailure {
                code: "own".to_owned(),
                message: "x\u{0}y".to_owned(),
            },
        )
        .await
        .must("fail with NUL in the message");
    let r = fx.run(id).await;
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(
        r.failure,
        Some(RunFailure {
            code: "own".to_owned(),
            message: "xy".to_owned(),
        })
    );

    // Cancel reasons.
    let queued = fx.start(json!(2)).await;
    fx.store
        .cancel_run(&queued, "stop\u{0}now")
        .await
        .must("cancel");
    assert_eq!(
        fx.run(queued).await.cancel_reason.as_deref(),
        Some("stopnow")
    );
}

/// `1` inside `depth` arrays.
fn nested(depth: usize) -> serde_json::Value {
    (0..depth).fold(json!(1), |v, _| json!([v]))
}

/// Values nested up to `MAX_JSON_DEPTH` are stored and read back everywhere (also inside a settlement); one level
/// more is `PayloadTooDeep` at every boundary and writes nothing (codex M1 review Part 1 #8).
pub async fn deep_payloads_rejected_identically(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let deep = |what| ZaaminError::PayloadTooDeep {
        what,
        max: MAX_JSON_DEPTH,
    };
    let over = || nested(MAX_JSON_DEPTH + 1);
    let ok = || nested(MAX_JSON_DEPTH);
    assert_err(fx.store.enqueue(req(over())).await, &deep("input"), "input");
    let labelled = |labels| EnqueueRequest {
        labels,
        ..req(ok())
    };
    assert_err(
        fx.store.enqueue(labelled(over())).await,
        &deep("labels"),
        "labels",
    );
    let schedule = |input| ScheduleSpec::new("s", "* * * * *", "UTC", "contract.w", input);
    assert_err(
        fx.store.upsert_schedule(schedule(over())).await,
        &deep("input"),
        "schedule input",
    );
    assert!(fx.all_runs().await.is_empty());
    assert!(fx.store.list_schedules().await.must("list").is_empty());
    let id = fx.start_req(labelled(ok())).await;
    let claimed = fx.claim_only(id, 1).await;
    assert!(!claimed.unreadable);
    assert_eq!((claimed.input, claimed.labels), (ok(), ok()));
    let lease = claimed.lease;

    assert_err(
        fx.store.resolve_promise(&id, "p", over(), "t").await,
        &deep("promise_value"),
        "promise value",
    );
    let before = fx.snapshot().await;
    let bad_local = local(8, EntryKind::Now, over());
    assert_err(
        fx.store.commit_entries(&lease, &[bad_local]).await,
        &deep("entry_output"),
        "local entry",
    );
    let nul_local = local(8, EntryKind::Now, json!("\u{0}"));
    assert_err(
        fx.store.commit_entries(&lease, &[nul_local]).await,
        &nul("entry_output"),
        "NUL in a local entry",
    );
    let completed = |v| step(0, "s", EntryState::Completed, Some(v));
    assert_err(
        fx.store
            .record_step_result(&lease, &[], completed(over()), None)
            .await,
        &deep("step_output"),
        "step output",
    );
    let child = super::fixture::caller_id(7);
    let child_req = |input| EnqueueRequest {
        run_id: Some(child),
        ..req(input)
    };
    assert_err(
        fx.store
            .enqueue_child(&lease, &[], child_entry(3, "c", child), child_req(over()))
            .await,
        &deep("input"),
        "child input",
    );
    let mut entry = child_entry(3, "c", child);
    entry.output = Some(over());
    assert_err(
        fx.store
            .enqueue_child(&lease, &[], entry, child_req(json!(1)))
            .await,
        &deep("entry_output"),
        "child entry",
    );
    assert_err(
        fx.store.complete(&lease, &[], over()).await,
        &deep("output"),
        "run output",
    );
    assert_eq!(fx.snapshot().await, before, "a refusal writes nothing");

    fx.store
        .record_step_result(&lease, &[], completed(ok()), None)
        .await
        .must("step output at the limit");
    fx.store
        .resolve_promise(&id, "p", ok(), "t")
        .await
        .must("promise value at the limit");
    let entry = promise(1, EntryKind::PromiseAwait, "p");
    assert_eq!(
        fx.store
            .promise_await(&lease, &[], entry, None)
            .await
            .must("await"),
        AwaitOutcome::Settled(PromiseSettlement::Resolved(ok()))
    );
    assert_eq!(
        fx.store.load_journal(&lease).await.must("load").len(),
        2,
        "the journal reads back, settlement wrapper included"
    );
    fx.store
        .complete(&lease, &[], ok())
        .await
        .must("run output at the limit");
    assert_eq!(fx.run(id).await.output, Some(ok()));
}

/// Every store keeps the same form of a number: the one `normalize_json` computes. Repeated writes and identity
/// checks compare that form (codex M1 review Part 1 #6).
pub async fn numbers_normalized_identically(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let raw = crate::testkit::workflows::numbers;
    let want = normalized_json(raw());
    assert_ne!(raw().to_string(), want.to_string());
    let text = |v: Option<serde_json::Value>| v.map(|v| v.to_string());
    let want_text = Some(want.to_string());
    let keyed = |input| EnqueueRequest {
        idempotency_key: Some("k".to_owned()),
        labels: raw(),
        ..req(input)
    };
    let id = fx.start_req(keyed(raw())).await;
    for input in [raw(), want.clone()] {
        let again = fx.store.enqueue(keyed(input)).await.must("same identity");
        assert_eq!(again.run_id(), id);
    }
    let c = fx.claim_only(id, 1).await;
    assert_eq!(text(Some(c.input)), want_text);
    assert_eq!(text(Some(c.labels)), want_text);
    let lease = c.lease;
    let completed = |v| step(1, "s", EntryState::Completed, Some(v));
    let locals = [local(0, EntryKind::Now, raw())];
    for v in [raw(), want.clone()] {
        fx.store
            .record_step_result(&lease, &locals, completed(v), None)
            .await
            .must("step result, first or repeated");
    }
    for seq in [0, 1] {
        assert_eq!(text(fx.entry(id, seq).await.output), want_text);
    }
    let settle = |v| fx.store.resolve_promise(&id, "p", v, "t");
    assert_eq!(settle(raw()).await.must("r"), ResolveOutcome::Settled);
    assert_eq!(settle(raw()).await.must("r"), ResolveOutcome::Duplicate);
    assert_eq!(
        settle(want.clone()).await.must("r"),
        ResolveOutcome::Duplicate
    );
    let out = fx
        .store
        .promise_await(&lease, &[], promise(2, EntryKind::PromiseAwait, "p"), None)
        .await
        .must("await");
    let AwaitOutcome::Settled(PromiseSettlement::Resolved(live)) = out else {
        panic!("settled expected, got {out:?}")
    };
    assert_eq!(text(Some(live)), want_text);
    let recorded = fx.entry(id, 2).await.output.must("settlement");
    assert_eq!(text(recorded.get("value").cloned()), want_text);
    fx.store.complete(&lease, &[], raw()).await.must("complete");
    assert_eq!(text(fx.run(id).await.output), want_text);
    let spec = ScheduleSpec::new("s", "* * * * *", "UTC", "contract.w", raw());
    fx.store.upsert_schedule(spec).await.must("schedule");
    let listed = fx.store.list_schedules().await.must("list").remove(0);
    assert_eq!(text(Some(listed.spec.input)), want_text);
}

/// Failure codes are stored as `[a-z0-9_]{1,64}` (spec 01 §4): the stores sanitize codes that callers built through
/// the public fields (agy M1 review Part 1 #7).
pub async fn failure_codes_sanitized_identically(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let failure = |code: &str| StepFailure {
        code: code.to_owned(),
        message: "m".to_owned(),
        attempts: 1,
    };
    let (id, lease) = fx.running(json!(1)).await;
    fx.store
        .record_step_result(
            &lease,
            &[],
            step(0, "s", EntryState::Failed, None),
            Some(failure("BAD CODE!")),
        )
        .await
        .must("failed step");
    assert_eq!(fx.entry(id, 0).await.failure, Some(failure("bad_code_")));
    let retry = step(1, "r", EntryState::RetryWait, None);
    fx.store
        .record_step_retry(&lease, &[], retry, failure(""), 0, false)
        .await
        .must("retry");
    assert_eq!(fx.entry(id, 1).await.failure, Some(failure("unspecified")));
    fx.store
        .fail(
            &lease,
            &[],
            RunFailure {
                code: "X".repeat(90),
                message: String::new(),
            },
        )
        .await
        .must("fail");
    assert_eq!(
        fx.run(id).await.failure.must("failure").code,
        "x".repeat(64)
    );
}

/// Every store applies the configured payload limit to the stored form of the same payloads: run inputs, promise
/// values, rejections, schedule inputs and run outputs. A refused write changes nothing.
pub async fn payload_limit_applied_identically(env: &dyn ContractEnv) {
    const MAX: u32 = 64;
    let store = env.store_with_payload_max(MAX);
    let fx = Fx {
        env,
        store: store.clone(),
    };
    let too_large = |what: &'static str, v: &Value| ZaaminError::PayloadTooLarge {
        what,
        size: limits::serialized_len(v),
        max: u64::from(MAX),
    };
    // The stored form counts: the short `1e18` is stored as nineteen digits.
    let numbers = json!([1e18, 1e18, 1e18, 1e18]);
    assert!(limits::serialized_len(&numbers) <= u64::from(MAX));
    let stored = normalized_json(numbers.clone());
    assert!(limits::serialized_len(&stored) > u64::from(MAX));
    assert_err(
        store.enqueue(req(numbers.clone())).await,
        &too_large("input", &stored),
        "input",
    );
    let (id, lease) = fx.running(json!(1)).await;
    assert_err(
        store.resolve_promise(&id, "p", numbers.clone(), "t").await,
        &too_large("promise_value", &stored),
        "promise value",
    );
    // A rejection counts as its stored value `{"code", "message"}`.
    let rejection = |message: String| Rejection {
        code: "denied".to_owned(),
        message,
    };
    let long = rejection("m".repeat(64));
    let value = json!({"code": "denied", "message": "m".repeat(64)});
    assert_err(
        store.reject_promise(&id, "p", long.clone(), "t").await,
        &too_large("promise_value", &value),
        "rejection",
    );
    let resolver =
        PromiseResolver::new(env.store_with_payload_max(1 << 20), None).with_payload_max(MAX);
    assert_err(
        resolver.reject(&id, "p", long.clone(), "t").await,
        &too_large("promise_value", &value),
        "rejection through the resolver",
    );
    assert_err(
        resolver.resolve(&id, "p", &numbers, "t").await,
        &too_large("promise_value", &stored),
        "value through the resolver",
    );
    // The other checks come first, in one order in every store: name, label, code, size.
    let bad_code = Rejection {
        code: "Bad Code".to_owned(),
        ..long.clone()
    };
    assert_err(
        store
            .reject_promise(&id, "child:c", bad_code.clone(), "t")
            .await,
        &ZaaminError::ReservedName,
        "name before code",
    );
    assert_err(
        store
            .reject_promise(&id, "p", bad_code.clone(), &"b".repeat(129))
            .await,
        &ZaaminError::InvalidName { what: "settled_by" },
        "label before code",
    );
    assert_err(
        store.reject_promise(&id, "p", bad_code, "t").await,
        &ZaaminError::InvalidFailureCode,
        "code before size",
    );
    assert_err(
        store.resolve_promise(&id, "", numbers.clone(), "t").await,
        &ZaaminError::InvalidName {
            what: "promise_name",
        },
        "name before size",
    );
    assert_eq!(store.get_promise(&id, "p").await.must("get"), None);
    // A truncated message is measured after the truncation: the limit is on what is stored.
    assert_eq!(
        store
            .reject_promise(&id, "p", rejection("short".to_owned()), "t")
            .await
            .must("short rejection"),
        ResolveOutcome::Settled
    );
    let schedule = ScheduleSpec::new("s", "* * * * *", "UTC", "contract.w", numbers.clone());
    assert_err(
        store.upsert_schedule(schedule).await,
        &too_large("input", &stored),
        "schedule input",
    );
    assert!(store.list_schedules().await.must("list").is_empty());
    assert_err(
        store.complete(&lease, &[], numbers).await,
        &too_large("output", &stored),
        "output",
    );
    assert_eq!(fx.status(id).await, RunStatus::Running);
}

/// The key `cron:{schedule}:{tick}` and the tick link belong to cron materialization: no caller can enqueue a run
/// with them, so a tick never finds its key taken (G9).
pub async fn reserved_tick_keys_rejected(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let now = fx.now().await;
    let spec = ScheduleSpec::new("s", "* * * * *", "UTC", "contract.w", json!({"tick": true}));
    let schedule_id = fx.store.upsert_schedule(spec).await.must("schedule");
    let tick_ms = (now / 60_000 + 1) * 60_000;
    let keyed = |key: String| EnqueueRequest {
        idempotency_key: Some(key),
        ..req(json!({"tick": true}))
    };
    let tick_key = crate::cron::tick_idempotency_key(&schedule_id, tick_ms);
    for key in [tick_key.clone(), "cron:".to_owned(), "cron:x".to_owned()] {
        assert_err(
            fx.store.enqueue(keyed(key)).await,
            &ZaaminError::ReservedName,
            "a tick key",
        );
    }
    let linked = EnqueueRequest {
        schedule: Some(ScheduledTick {
            schedule_id,
            tick_ms,
        }),
        ..req(json!(1))
    };
    let not_a_tick = ZaaminError::InvalidSchedule { field: "schedule" };
    assert_err(
        fx.store.enqueue(linked.clone()).await,
        &not_a_tick,
        "a tick link",
    );
    assert!(fx.all_runs().await.is_empty());
    let (_, lease) = fx.running(json!("parent")).await;
    let before = fx.snapshot().await;
    let child = caller_id(1);
    for (r, want) in [
        (keyed(tick_key), &ZaaminError::ReservedName),
        (linked, &not_a_tick),
    ] {
        let r = EnqueueRequest {
            run_id: Some(child),
            ..r
        };
        assert_err(
            fx.store
                .enqueue_child(&lease, &[], child_entry(0, "c", child), r)
                .await,
            want,
            "a child",
        );
    }
    assert_eq!(fx.snapshot().await, before);
    // Keys that merely look similar are the caller's.
    fx.store
        .enqueue(keyed("cronjob".to_owned()))
        .await
        .must("another key");
    fx.advance(u64::try_from(tick_ms - now).unwrap_or(0)).await;
    let reports = fx
        .store
        .materialize_due_ticks(&registered(), 10)
        .await
        .must("materialize");
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].fired.len(), 1);
    assert!(reports[0].fired[0].created);
}
