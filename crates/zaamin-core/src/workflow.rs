//! Workflows, their errors and the (name, version) registry (spec 01 §4).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::context::WorkflowContext;
use crate::error::ZaaminError;
use crate::ids::WorkflowKey;
use crate::interrupt::Interrupt;
use crate::limits;

/// A durable workflow: ordinary async Rust whose context operations are journaled.
///
/// Changing the order, kinds, names or inputs of context operations requires a new `VERSION`; old versions stay
/// registered until no non-terminal run uses them (spec 01 §4).
#[async_trait::async_trait]
pub trait Workflow: Send + Sync + 'static {
    /// Run input, stored as JSON.
    type Input: Serialize + DeserializeOwned + Send + 'static;
    /// Run output, stored as JSON.
    type Output: Serialize + DeserializeOwned + Send + 'static;
    /// Workflow name, 1..=128 bytes of `[a-z0-9_.-]`.
    const NAME: &'static str;
    /// Workflow version, `>= 1`.
    const VERSION: u32;

    /// The workflow body. Propagate `Interrupt`s with `?`; return `WorkflowError::Failed` to fail the run.
    async fn run(
        &self,
        ctx: &mut WorkflowContext,
        input: Self::Input,
    ) -> Result<Self::Output, WorkflowError>;
}

/// How a workflow body ends other than with an output.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkflowError {
    /// Engine control flow (suspension, cancellation, lease loss, …); the worker acts on the context's recorded
    /// interrupt regardless.
    #[error(transparent)]
    Interrupt(Interrupt),
    /// The workflow failed the run.
    #[error("run failed: {}", .0.code)]
    Failed(RunFailure),
}

impl From<Interrupt> for WorkflowError {
    fn from(i: Interrupt) -> Self {
        Self::Interrupt(i)
    }
}

/// The failure of a run (stored as `{"code", "message"}`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RunFailure {
    /// `[a-z0-9_]{1,64}`.
    pub code: String,
    /// At most 4 KiB, no secrets.
    pub message: String,
}

impl RunFailure {
    /// Builds a failure; the code is validated and the message truncated to 4 KiB on a character boundary.
    pub fn new(code: impl Into<String>, message: impl AsRef<str>) -> Result<Self, ZaaminError> {
        let code = code.into();
        limits::validate_failure_code(&code)?;
        Ok(Self {
            code,
            message: limits::truncate_message(message.as_ref()),
        })
    }

    /// The failure as stores keep it: a valid code ([`limits::sanitize_failure_code`]), U+0000 removed from the
    /// message and the message truncated to 4 KiB. The fields are public, so the worker and the stores apply it to failures they did not build.
    #[must_use]
    pub fn storable(self) -> Self {
        Self {
            code: limits::sanitize_failure_code(&self.code),
            message: limits::truncate_message(&self.message),
        }
    }

    /// Builds a failure from an engine code (`input_decode`, `panic`, `reclaim_limit`, …) known to be valid.
    pub(crate) fn engine(code: &'static str, message: &str) -> Self {
        Self {
            code: code.to_owned(),
            message: limits::truncate_message(message),
        }
    }
}

/// Object-safe form of [`Workflow`] over JSON, used by the registry and the worker.
#[async_trait::async_trait]
pub trait ErasedWorkflow: Send + Sync {
    /// Decodes `input` (failure → `Failed { code: "input_decode" }`), runs the body and encodes the output
    /// (failure → `Failed { code: "output_encode" }`).
    async fn run_json(
        &self,
        ctx: &mut WorkflowContext,
        input: serde_json::Value,
    ) -> Result<serde_json::Value, WorkflowError>;
}

struct Typed<W>(W);

#[async_trait::async_trait]
impl<W: Workflow> ErasedWorkflow for Typed<W> {
    async fn run_json(
        &self,
        ctx: &mut WorkflowContext,
        input: serde_json::Value,
    ) -> Result<serde_json::Value, WorkflowError> {
        let input: W::Input = serde_json::from_value(input).map_err(|_| {
            WorkflowError::Failed(RunFailure::engine(
                "input_decode",
                "input does not decode into the workflow input type",
            ))
        })?;
        let output = self.0.run(ctx, input).await?;
        serde_json::to_value(&output).map_err(|_| {
            WorkflowError::Failed(RunFailure::engine(
                "output_encode",
                "workflow output does not encode as JSON",
            ))
        })
    }
}

/// Registered workflows keyed by (name, version), and the current version per name.
#[derive(Default)]
pub struct Registry {
    workflows: BTreeMap<WorkflowKey, Arc<dyn ErasedWorkflow>>,
    current: BTreeMap<String, u32>,
}

impl fmt::Debug for Registry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registry")
            .field("keys", &self.workflows.keys().collect::<Vec<_>>())
            .field("current", &self.current)
            .finish()
    }
}

impl Registry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `w` under `(W::NAME, W::VERSION)`. An invalid key is `InvalidName`; a duplicate key is
    /// `DuplicateWorkflow`.
    pub fn register<W: Workflow>(&mut self, w: W) -> Result<(), ZaaminError> {
        let key = WorkflowKey::new(W::NAME, W::VERSION)?;
        if self.workflows.contains_key(&key) {
            return Err(ZaaminError::DuplicateWorkflow {
                name: key.name,
                version: key.version,
            });
        }
        self.workflows.insert(key, Arc::new(Typed(w)));
        Ok(())
    }

    /// Makes `version` the version new runs of `name` start with. Without a call, the highest registered version
    /// is current. An unregistered key is `VersionNotRegistered`.
    pub fn set_current(&mut self, name: &str, version: u32) -> Result<(), ZaaminError> {
        let key = WorkflowKey {
            name: name.to_owned(),
            version,
        };
        if !self.workflows.contains_key(&key) {
            return Err(ZaaminError::VersionNotRegistered {
                name: key.name,
                version,
            });
        }
        self.current.insert(key.name, version);
        Ok(())
    }

    /// The version new runs of `name` use: the one given to `set_current`, else the highest registered.
    #[must_use]
    pub fn current_version(&self, name: &str) -> Option<u32> {
        if let Some(v) = self.current.get(name) {
            return Some(*v);
        }
        self.workflows
            .keys()
            .filter(|k| k.name == name)
            .map(|k| k.version)
            .max()
    }

    /// The current key of every registered name, sorted (used for cron materialization, spec 01 §12).
    #[must_use]
    pub fn current_keys(&self) -> Vec<WorkflowKey> {
        let mut names: Vec<&str> = self.workflows.keys().map(|k| k.name.as_str()).collect();
        names.dedup();
        names
            .into_iter()
            .filter_map(|n| {
                self.current_version(n).map(|version| WorkflowKey {
                    name: n.to_owned(),
                    version,
                })
            })
            .collect()
    }

    /// Every registered key, sorted.
    #[must_use]
    pub fn keys(&self) -> Vec<WorkflowKey> {
        self.workflows.keys().cloned().collect()
    }

    /// The handler for `key`.
    #[must_use]
    pub fn get(&self, key: &WorkflowKey) -> Option<Arc<dyn ErasedWorkflow>> {
        self.workflows.get(key).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo;
    #[async_trait::async_trait]
    impl Workflow for Echo {
        type Input = u32;
        type Output = u32;
        const NAME: &'static str = "echo";
        const VERSION: u32 = 1;
        async fn run(&self, _ctx: &mut WorkflowContext, input: u32) -> Result<u32, WorkflowError> {
            if input == 0 {
                return Err(WorkflowError::Failed(RunFailure::engine(
                    "zero",
                    "zero input",
                )));
            }
            Ok(input + 1)
        }
    }

    struct EchoV3;
    #[async_trait::async_trait]
    impl Workflow for EchoV3 {
        type Input = u32;
        type Output = u32;
        const NAME: &'static str = "echo";
        const VERSION: u32 = 3;
        async fn run(&self, _ctx: &mut WorkflowContext, input: u32) -> Result<u32, WorkflowError> {
            Ok(input)
        }
    }

    struct Bad;
    #[async_trait::async_trait]
    impl Workflow for Bad {
        type Input = ();
        type Output = ();
        const NAME: &'static str = "Bad Name";
        const VERSION: u32 = 1;
        async fn run(&self, _ctx: &mut WorkflowContext, _input: ()) -> Result<(), WorkflowError> {
            Ok(())
        }
    }

    #[test]
    fn register_and_versions() {
        let mut r = Registry::new();
        assert_eq!(r.current_version("echo"), None);
        r.register(Echo).unwrap();
        assert_eq!(
            r.register(Echo),
            Err(ZaaminError::DuplicateWorkflow {
                name: "echo".into(),
                version: 1
            })
        );
        assert_eq!(
            r.register(Bad),
            Err(ZaaminError::InvalidName {
                what: "workflow_name"
            })
        );
        r.register(EchoV3).unwrap();
        assert_eq!(r.current_version("echo"), Some(3));
        assert_eq!(
            r.set_current("echo", 2),
            Err(ZaaminError::VersionNotRegistered {
                name: "echo".into(),
                version: 2
            })
        );
        r.set_current("echo", 1).unwrap();
        assert_eq!(r.current_version("echo"), Some(1));
        assert_eq!(
            r.keys(),
            vec![
                WorkflowKey::new("echo", 1).unwrap(),
                WorkflowKey::new("echo", 3).unwrap()
            ]
        );
        assert_eq!(r.current_keys(), vec![WorkflowKey::new("echo", 1).unwrap()]);
        assert!(r.get(&WorkflowKey::new("echo", 3).unwrap()).is_some());
        assert!(r.get(&WorkflowKey::new("echo", 2).unwrap()).is_none());
        assert!(format!("{r:?}").contains("echo"));
    }

    #[tokio::test]
    async fn erased_run_json() {
        let mut r = Registry::new();
        r.register(Echo).unwrap();
        let h = r.get(&WorkflowKey::new("echo", 1).unwrap()).unwrap();
        let mut ctx = WorkflowContext::detached_for_tests();
        assert_eq!(
            h.run_json(&mut ctx, serde_json::json!(4)).await.unwrap(),
            serde_json::json!(5)
        );
        match h.run_json(&mut ctx, serde_json::json!("x")).await {
            Err(WorkflowError::Failed(f)) => assert_eq!(f.code, "input_decode"),
            other => panic!("{other:?}"),
        }
        match h.run_json(&mut ctx, serde_json::json!(0)).await {
            Err(WorkflowError::Failed(f)) => assert_eq!(
                (f.code.as_str(), f.message.as_str()),
                ("zero", "zero input")
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn run_failure_rules() {
        assert_eq!(
            RunFailure::new("Bad", "m"),
            Err(ZaaminError::InvalidFailureCode)
        );
        assert_eq!(
            RunFailure::new("ok", "x".repeat(5000))
                .unwrap()
                .message
                .len(),
            4096
        );
        let raw = RunFailure {
            code: "c\0d".into(),
            message: format!("a\0b{}", "x".repeat(5000)),
        }
        .storable();
        assert_eq!(raw.code, "cd");
        assert!(raw.message.starts_with("abx") && raw.message.len() == 4096);
        let e: WorkflowError = Interrupt::Cancelled.into();
        assert_eq!(e, WorkflowError::Interrupt(Interrupt::Cancelled));
        assert_eq!(
            WorkflowError::Failed(RunFailure::engine("panic", "p")).to_string(),
            "run failed: panic"
        );
    }
}
