//! Lock and child-run handles (spec 01 §5.5, §5.7).

use std::fmt;
use std::marker::PhantomData;

use crate::ids::RunId;
use crate::promise::{PromiseSettlement, Rejection};
use crate::state::RunStatus;
use crate::workflow::RunFailure;

/// A lock held by the run. Releasing is explicit (`WorkflowContext::unlock`); there is no `Drop` release because
/// locks belong to runs, not to processes (spec 01 §5.5).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LockHandle {
    /// The held key.
    pub key: String,
}

/// Options of `WorkflowContext::enqueue_child`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildOptions {
    /// Claim priority (higher first).
    pub priority: i16,
    /// Labels of the child run.
    pub labels: serde_json::Value,
    /// Request cancel of the child when the parent reaches a terminal state.
    pub cancel_with_parent: bool,
}

impl Default for ChildOptions {
    /// Priority 0, labels `{}`, `cancel_with_parent = true`.
    fn default() -> Self {
        Self {
            priority: 0,
            labels: serde_json::json!({}),
            cancel_with_parent: true,
        }
    }
}

/// Handle of a child run; awaiting it awaits the parent's promise `child:{name}`.
pub struct ChildHandle<T> {
    /// The child run's id (from a journaled `new_id`).
    pub run_id: RunId,
    /// The child's name within the parent (the promise is `child:{name}`).
    pub name: String,
    _t: PhantomData<fn() -> T>,
}

impl<T> ChildHandle<T> {
    /// Builds a handle.
    #[must_use]
    pub fn new(run_id: RunId, name: impl Into<String>) -> Self {
        Self {
            run_id,
            name: name.into(),
            _t: PhantomData,
        }
    }

    /// The parent-side promise name, `child:{name}`.
    #[must_use]
    pub fn promise_name(&self) -> String {
        child_promise_name(&self.name)
    }
}

/// `child:{name}`.
#[must_use]
pub fn child_promise_name(name: &str) -> String {
    format!("child:{name}")
}

/// Idempotency key of a child run: `child:{parent_run_id}:{name}` (spec 01 §5.7).
#[must_use]
pub fn child_idempotency_key(parent: &RunId, name: &str) -> String {
    format!("{}{parent}:{name}", crate::limits::CHILD_KEY_PREFIX)
}

/// The settlement of a parent's `child:{name}` promise when the child reaches the terminal `status` (spec 01
/// §5.7): `Resolved(output)` for `completed` (a missing output is `null`), `Rejected{child_failed}` for
/// `failed`, `Rejected{child_cancelled}` otherwise. A failure carries only the child's failure code, never its
/// free-text message. Every store builds the settlement with this function, so the parent observes the same
/// value (and the same settlement digest) on every backend.
#[must_use]
pub fn child_settlement(
    status: RunStatus,
    output: Option<&serde_json::Value>,
    failure: Option<&RunFailure>,
) -> PromiseSettlement {
    match status {
        RunStatus::Completed => {
            PromiseSettlement::Resolved(output.cloned().unwrap_or(serde_json::Value::Null))
        }
        RunStatus::Failed => PromiseSettlement::Rejected(Rejection {
            code: "child_failed".to_owned(),
            message: format!(
                "child run failed: {}",
                failure.map_or("", |f| f.code.as_str())
            ),
        }),
        _ => PromiseSettlement::Rejected(Rejection {
            code: "child_cancelled".to_owned(),
            message: "child run cancelled".to_owned(),
        }),
    }
}

impl<T> Clone for ChildHandle<T> {
    fn clone(&self) -> Self {
        Self::new(self.run_id, self.name.clone())
    }
}

impl<T> PartialEq for ChildHandle<T> {
    fn eq(&self, other: &Self) -> bool {
        self.run_id == other.run_id && self.name == other.name
    }
}

impl<T> Eq for ChildHandle<T> {}

impl<T> fmt::Debug for ChildHandle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildHandle")
            .field("run_id", &self.run_id)
            .field("name", &self.name)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_names_and_defaults() {
        let id = RunId(uuid::Uuid::from_u128(2));
        let h: ChildHandle<()> = ChildHandle::new(id, "fetch");
        assert_eq!(h.promise_name(), "child:fetch");
        assert_eq!(h.clone(), h);
        assert!(format!("{h:?}").contains("fetch"));
        assert_eq!(
            child_idempotency_key(&id, "fetch"),
            format!("child:{id}:fetch")
        );
        let o = ChildOptions::default();
        assert!(o.cancel_with_parent);
        assert_eq!(o.labels, serde_json::json!({}));
        assert_eq!(LockHandle { key: "k".into() }.key, "k");
    }

    #[test]
    fn child_settlements() {
        let out = serde_json::json!({"n": 1});
        assert_eq!(
            child_settlement(RunStatus::Completed, Some(&out), None),
            PromiseSettlement::Resolved(out)
        );
        assert_eq!(
            child_settlement(RunStatus::Completed, None, None),
            PromiseSettlement::Resolved(serde_json::Value::Null)
        );
        let f = RunFailure {
            code: "boom".into(),
            message: "free text".into(),
        };
        let rejected = |code: &str, message: &str| {
            PromiseSettlement::Rejected(Rejection {
                code: code.into(),
                message: message.into(),
            })
        };
        assert_eq!(
            child_settlement(RunStatus::Failed, None, Some(&f)),
            rejected("child_failed", "child run failed: boom")
        );
        assert_eq!(
            child_settlement(RunStatus::Cancelled, None, Some(&f)),
            rejected("child_cancelled", "child run cancelled")
        );
    }
}
