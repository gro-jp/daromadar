//! Test workflows for the worker scenarios of the contract (spec 01 §13.2 "worker scenarios").
//!
//! One workflow, `contract.w` v1, runs the script named by its input (`{"script": "...", ...}`). A shared
//! [`Probe`] counts closure invocations (the "fake recipient"), lets a case make a named point hang forever (a
//! crash point: the case then drops the worker's future) and tells the case when a point was reached.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::context::WorkflowContext;
use crate::handles::LockHandle;
use crate::promise::{Deadline, Settlement};
use crate::step::{AmoOptions, AttemptError, StepError, StepFailure, StepOptions};
use crate::workflow::{RunFailure, Workflow, WorkflowError};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Shared state between a case and the workflow's closures.
#[derive(Debug, Default)]
pub(crate) struct Probe {
    counts: Mutex<BTreeMap<String, u32>>,
    entered: Mutex<BTreeMap<String, Arc<Notify>>>,
    hang: Mutex<BTreeSet<String>>,
    /// Which shape the `variant` script takes (determinism cases).
    pub(crate) variant: AtomicU32,
    /// Set by closures that observed `StepCtx::cancel`.
    pub(crate) cancel_seen: AtomicBool,
    /// Released by the case to let the `gate` step finish.
    pub(crate) release: Notify,
}

impl Probe {
    /// How often point `name` was reached.
    pub(crate) fn count(&self, name: &str) -> u32 {
        lock(&self.counts).get(name).copied().unwrap_or(0)
    }

    /// Makes point `name` hang forever (`true`) or pass (`false`).
    pub(crate) fn set_hang(&self, name: &str, on: bool) {
        let mut h = lock(&self.hang);
        if on {
            h.insert(name.to_owned());
        } else {
            h.remove(name);
        }
    }

    fn notify_for(&self, name: &str) -> Arc<Notify> {
        Arc::clone(lock(&self.entered).entry(name.to_owned()).or_default())
    }

    /// Completes once point `name` has been reached (a reach before the call counts once).
    pub(crate) async fn entered(&self, name: &str) {
        self.notify_for(name).notified().await;
    }

    /// Counts the point, signals it and, if configured, hangs forever. Returns the count.
    async fn point(&self, name: &str) -> u32 {
        let n = {
            let mut c = lock(&self.counts);
            let n = c.entry(name.to_owned()).or_insert(0);
            *n += 1;
            *n
        };
        self.notify_for(name).notify_one();
        if lock(&self.hang).contains(name) {
            std::future::pending::<()>().await;
        }
        n
    }
}

/// `contract.w` v1: runs the script named in its input.
#[derive(Debug, Clone)]
pub(crate) struct Scripted {
    pub(crate) probe: Arc<Probe>,
}

fn failed(f: StepFailure) -> WorkflowError {
    WorkflowError::Failed(RunFailure {
        code: f.code,
        message: f.message,
    })
}

/// Numbers on which `serde_json` and PostgreSQL `JSONB` text differ (exponents, negative zero), and some that need
/// an exact float parser.
pub(crate) fn numbers() -> Value {
    json!([
        1e18,
        -1.5e17,
        123_456_789_012_345_680.0,
        1e19,
        1e20,
        f64::MAX,
        -0.0,
        1e-7,
        5e-324,
        0.1 + 0.2,
        1.5,
        100.0,
        {"k": [2e18]}
    ])
}

fn no_retry() -> StepOptions {
    StepOptions::default()
}

impl Scripted {
    /// A step whose closure reaches point `name` and returns `json!(name)`.
    async fn step(
        &self,
        ctx: &mut WorkflowContext,
        name: &str,
        input: &Value,
    ) -> Result<Value, WorkflowError> {
        let p = Arc::clone(&self.probe);
        let point = name.to_owned();
        let r = ctx
            .step(name, input, no_retry(), move |_sc| {
                let p = Arc::clone(&p);
                let point = point.clone();
                async move {
                    p.point(&point).await;
                    Ok::<Value, AttemptError>(json!(point))
                }
            })
            .await?;
        r.map_err(failed)
    }

    /// An at-most-once step reaching point `name`; returns `"ok"`, `"failed"` or `"indeterminate"`.
    async fn amo(&self, ctx: &mut WorkflowContext, name: &str) -> Result<Value, WorkflowError> {
        let p = Arc::clone(&self.probe);
        let point = name.to_owned();
        let r = ctx
            .step_at_most_once(
                name,
                &json!(name),
                AmoOptions::default(),
                move |_sc| async move {
                    p.point(&point).await;
                    Ok::<Value, AttemptError>(json!("sent"))
                },
            )
            .await?;
        Ok(json!(match r {
            Ok(_) => "ok",
            Err(StepError::Failed(_)) => "failed",
            Err(StepError::Indeterminate(_)) => "indeterminate",
        }))
    }

    async fn variant(&self, ctx: &mut WorkflowContext) -> Result<Value, WorkflowError> {
        match self.probe.variant.load(Ordering::SeqCst) {
            1 => self.step(ctx, "x", &json!(1)).await?,
            2 => self.step(ctx, "a", &json!(2)).await?,
            3 => {
                ctx.sleep_until("a", 0).await?;
                json!(null)
            }
            _ => self.step(ctx, "a", &json!(1)).await?,
        };
        if self.probe.variant.load(Ordering::SeqCst) == 4 {
            return Ok(json!("short"));
        }
        ctx.await_promise::<Value>("p", Deadline::None).await?;
        Ok(json!("done"))
    }

    /// A step whose closure waits for `StepCtx::cancel`, at most once or not.
    async fn until_cancel(
        &self,
        ctx: &mut WorkflowContext,
        at_most_once: bool,
    ) -> Result<Value, WorkflowError> {
        let p = Arc::clone(&self.probe);
        let body = move |sc: crate::step::StepCtx| {
            let p = Arc::clone(&p);
            async move {
                p.point("c").await;
                sc.cancel.cancelled().await;
                p.cancel_seen.store(true, Ordering::SeqCst);
                Ok::<Value, AttemptError>(json!("stopped"))
            }
        };
        if at_most_once {
            let r = ctx
                .step_at_most_once("c", &json!("c"), AmoOptions::default(), body)
                .await?;
            r.map_err(|e| match e {
                StepError::Failed(f) => failed(f),
                StepError::Indeterminate(_) => WorkflowError::Failed(RunFailure {
                    code: "indeterminate".to_owned(),
                    message: String::new(),
                }),
            })?;
        } else {
            ctx.step("c", &json!("c"), no_retry(), body)
                .await?
                .map_err(failed)?;
        }
        ctx.check_cancelled()?;
        Ok(json!("not cancelled"))
    }
}

#[async_trait::async_trait]
impl Workflow for Scripted {
    type Input = Value;
    type Output = Value;
    const NAME: &'static str = "contract.w";
    const VERSION: u32 = 1;

    async fn run(&self, ctx: &mut WorkflowContext, input: Value) -> Result<Value, WorkflowError> {
        let script = input.get("script").and_then(Value::as_str).unwrap_or("");
        match script {
            "two_steps" => {
                let a = self.step(ctx, "a", &json!(1)).await?;
                let b = self.step(ctx, "b", &json!(2)).await?;
                Ok(json!({"a": a, "b": b}))
            }
            "variant" => self.variant(ctx).await,
            "amo" => {
                self.step(ctx, "pre", &json!(0)).await?;
                self.amo(ctx, "send").await
            }
            "approval" => {
                ctx.promise::<Value>("approval", Deadline::None).await?;
                match ctx
                    .await_promise::<Value>("approval", Deadline::None)
                    .await?
                {
                    Settlement::Resolved(v) => Ok(v),
                    other => Ok(json!(format!("{other:?}"))),
                }
            }
            "sleep_until" => {
                let at = input.get("at").and_then(Value::as_i64).unwrap_or(0);
                ctx.sleep_until("quota", at).await?;
                Ok(json!("woke"))
            }
            "lock_await" => {
                ctx.lock("k").await?;
                ctx.await_promise::<Value>("p", Deadline::None).await?;
                Ok(json!("unreachable"))
            }
            "hang" => self.step(ctx, "h", &json!(0)).await,
            "panic_body" => panic!("contract panic in the workflow body"),
            "panic_step" => {
                let p = Arc::clone(&self.probe);
                let r = ctx
                    .step("s", &json!(0), no_retry(), move |_sc| {
                        let p = Arc::clone(&p);
                        async move {
                            let n = p.point("s").await;
                            assert!(n > 1, "contract panic in the first attempt");
                            Ok::<u32, AttemptError>(n)
                        }
                    })
                    .await?;
                Ok(json!(r.map_err(failed)?))
            }
            "cancel_step" => self.until_cancel(ctx, false).await,
            "amo_cancel" => self.until_cancel(ctx, true).await,
            "amo_hang" => self.amo(ctx, "c").await,
            "gate_then_await" => {
                let p = Arc::clone(&self.probe);
                ctx.step("gate", &json!(0), no_retry(), move |_sc| {
                    let p = Arc::clone(&p);
                    async move {
                        p.point("gate").await;
                        p.release.notified().await;
                        Ok::<Value, AttemptError>(json!("open"))
                    }
                })
                .await?
                .map_err(failed)?;
                ctx.await_promise::<Value>("p", Deadline::None).await?;
                Ok(json!("resolved"))
            }
            "nul" => {
                // A step output and a run output that no store can hold (U+0000).
                let p = Arc::clone(&self.probe);
                let r = ctx
                    .step("n", &json!(0), no_retry(), move |_sc| {
                        let p = Arc::clone(&p);
                        async move {
                            p.point("n").await;
                            Ok::<Value, AttemptError>(json!("a\u{0}b"))
                        }
                    })
                    .await?;
                let code = r.err().map(|f| f.code).unwrap_or_default();
                Ok(json!({"step_code": code, "out": "x\u{0}"}))
            }
            "nul_failure" => Err(WorkflowError::Failed(RunFailure {
                code: "own".to_owned(),
                message: "a\u{0}b".to_owned(),
            })),
            "numbers" => {
                // Finite numbers whose JSONB form differs from their serde_json form, as a step output and as a
                // promise value, each used as the input of a later step.
                let a = ctx
                    .step("a", &json!(0), no_retry(), |_sc| async {
                        Ok::<Value, AttemptError>(numbers())
                    })
                    .await?
                    .map_err(failed)?;
                self.step(ctx, "b", &a).await?;
                let v = match ctx.await_promise::<Value>("v", Deadline::None).await? {
                    Settlement::Resolved(v) => v,
                    other => json!(format!("{other:?}")),
                };
                self.step(ctx, "c", &v).await?;
                ctx.await_promise::<Value>("p", Deadline::None).await?;
                Ok(json!({"a": a, "v": v}))
            }
            "nan" => {
                // `f64::NAN` encodes as JSON `null`, which does not decode into `f64` on replay.
                let r = ctx
                    .step("n", &json!(0), no_retry(), |_sc| async {
                        Ok::<f64, AttemptError>(f64::NAN)
                    })
                    .await?;
                let amo = ctx
                    .step_at_most_once("m", &json!(0), AmoOptions::default(), |_sc| async {
                        Ok::<f64, AttemptError>(f64::INFINITY)
                    })
                    .await?;
                let amo = match amo {
                    Err(StepError::Failed(f)) => f.code,
                    other => format!("{other:?}"),
                };
                self.step(ctx, "after", &json!(r.is_err())).await?;
                ctx.await_promise::<Value>("p", Deadline::None).await?;
                Ok(json!({"step": r.err().map(|f| f.code), "amo": amo}))
            }
            "lock_variant" => {
                // Records [lock, step] under variant 0; variant 1 misuses the held lock at seq 1 instead.
                let n = input.get("n").and_then(Value::as_u64).unwrap_or(0);
                ctx.lock(&format!("k{n}")).await?;
                if self.probe.variant.load(Ordering::SeqCst) == 0 {
                    self.step(ctx, "a", &json!(1)).await?;
                    self.step(ctx, "x", &json!(1)).await?;
                    return Ok(json!("recorded"));
                }
                match n {
                    0 => drop(ctx.await_promise::<Value>("p", Deadline::None).await?),
                    1 => drop(ctx.await_promise::<Value>("p", Deadline::After(1)).await?),
                    2 => ctx.sleep("t", 1).await?,
                    3 => ctx.sleep_until("t", 0).await?,
                    4 => drop(ctx.lock("a").await?),
                    5 => drop(ctx.lock(&format!("k{n}")).await?),
                    _ => {
                        ctx.unlock(LockHandle {
                            key: "other".to_owned(),
                        })
                        .await?;
                    }
                }
                Ok(json!("unreachable"))
            }
            "big_output" => {
                let n = input.get("bytes").and_then(Value::as_u64).unwrap_or(0);
                Ok(json!("x".repeat(usize::try_from(n).unwrap_or(0))))
            }
            _ => Err(WorkflowError::Failed(RunFailure {
                code: "unknown_script".to_owned(),
                message: String::new(),
            })),
        }
    }
}
