//! Named promises: deadlines, handles and settlements (spec 01 §5.2, §8).

use std::fmt;
use std::marker::PhantomData;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::canon;
use crate::error::ZaaminError;
use crate::ids::RunId;
use crate::limits;
use crate::state::PromiseState;

/// Deadline of a promise as given by the workflow. Deadlines only shrink: the effective deadline is the minimum of
/// all non-`None` deadlines given for that name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Deadline {
    /// No deadline from this call.
    #[default]
    None,
    /// Absolute time, ms since the Unix epoch.
    At(i64),
    /// Relative to the journaled `ctx.now` at the operation's first entry.
    After(u64),
}

impl Deadline {
    /// The absolute deadline, given the journaled `now_ms` of the first entry. Saturates at `i64::MAX`.
    #[must_use]
    pub fn resolve(&self, now_ms: i64) -> Option<i64> {
        match *self {
            Self::None => None,
            Self::At(t) => Some(t),
            Self::After(d) => Some(now_ms.saturating_add(i64::try_from(d).unwrap_or(i64::MAX))),
        }
    }
}

/// A rejection reason (also the value of a `rejected` promise row: `{"code", "message"}`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rejection {
    /// `[a-z0-9_]{1,64}`.
    pub code: String,
    /// At most 4 KiB, no secrets.
    pub message: String,
}

/// Typed settlement observed by the workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settlement<T> {
    /// Resolved with a value.
    Resolved(T),
    /// Rejected.
    Rejected(Rejection),
    /// The deadline passed first.
    TimedOut,
    /// The promise's run reached a terminal state first. (A cancelled child settles its parent's promise as
    /// `Rejected { code: "child_cancelled" }`, not as `Cancelled`.)
    Cancelled,
}

/// Untyped settlement as stored and journaled. Serialized as `{"state": "...", "value": ...}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum PromiseSettlement {
    /// Resolved with a JSON value.
    Resolved(serde_json::Value),
    /// Rejected.
    Rejected(Rejection),
    /// The deadline passed first.
    TimedOut,
    /// The run reached a terminal state first.
    Cancelled,
}

impl PromiseSettlement {
    /// The promise state this settlement represents.
    #[must_use]
    pub fn state(&self) -> PromiseState {
        match self {
            Self::Resolved(_) => PromiseState::Resolved,
            Self::Rejected(_) => PromiseState::Rejected,
            Self::TimedOut => PromiseState::TimedOut,
            Self::Cancelled => PromiseState::Cancelled,
        }
    }

    /// The `value` column: the resolved value, `{"code","message"}` for a rejection, none otherwise.
    #[must_use]
    pub fn stored_value(&self) -> Option<serde_json::Value> {
        match self {
            Self::Resolved(v) => Some(v.clone()),
            Self::Rejected(r) => Some(serde_json::json!({ "code": r.code, "message": r.message })),
            Self::TimedOut | Self::Cancelled => None,
        }
    }

    /// Rebuilds a settlement from the `state` and `value` columns; `pending` gives `None`.
    pub fn from_stored(
        state: PromiseState,
        value: Option<serde_json::Value>,
    ) -> Result<Option<Self>, ZaaminError> {
        Ok(Some(match state {
            PromiseState::Pending => return Ok(None),
            PromiseState::Resolved => Self::Resolved(value.ok_or(ZaaminError::Corrupt {
                what: "promise_value",
            })?),
            PromiseState::Rejected => {
                let v = value.ok_or(ZaaminError::Corrupt {
                    what: "promise_value",
                })?;
                Self::Rejected(serde_json::from_value(v).map_err(|_| ZaaminError::Corrupt {
                    what: "promise_value",
                })?)
            }
            PromiseState::TimedOut => Self::TimedOut,
            PromiseState::Cancelled => Self::Cancelled,
        }))
    }

    /// `value_digest`: `canon::digest("settlement", state, value)` with `null` for no value. Two settlements are
    /// duplicates iff their digests are equal.
    #[must_use]
    pub fn digest(&self) -> [u8; 32] {
        let v = self.stored_value().unwrap_or(serde_json::Value::Null);
        canon::digest("settlement", self.state().as_str(), &v)
    }

    /// The settlement in stored form: a resolved value normalized ([`limits::normalize_json`]), a rejection message
    /// without U+0000 and truncated ([`limits::truncate_message`]).
    #[must_use]
    pub fn normalized(mut self) -> Self {
        match &mut self {
            Self::Resolved(v) => limits::normalize_json(v),
            Self::Rejected(r) => r.message = limits::truncate_message(&r.message),
            Self::TimedOut | Self::Cancelled => {}
        }
        self
    }

    /// The checks of a settlement given by a resolver, in the one order of every store and of `PromiseResolver`: the
    /// promise name (reserved ones included), the label `by`, a rejection's code, then the stored value against
    /// `payload_max`. Give it the settlement as it will be stored ([`PromiseSettlement::normalized`]).
    pub fn validate(&self, name: &str, by: &str, payload_max: u32) -> Result<(), ZaaminError> {
        limits::validate_user_promise_name(name)?;
        limits::validate_settled_by(by)?;
        if let Self::Rejected(r) = self {
            limits::validate_failure_code(&r.code)?;
        }
        // Not through `stored_value`: cloning a deeply nested value recurses, and its depth is not checked yet.
        let stored = match self {
            Self::Resolved(v) => return limits::check_payload("promise_value", v, payload_max),
            other => other.stored_value(),
        };
        stored.map_or(Ok(()), |v| {
            limits::check_payload("promise_value", &v, payload_max)
        })
    }

    /// Decodes into a typed settlement; a resolved value that does not decode into `T` is
    /// `ZaaminError::Codec { what: "promise_value", .. }` (the run then fails with `promise_decode`).
    pub fn decode<T: DeserializeOwned>(&self) -> Result<Settlement<T>, ZaaminError> {
        Ok(match self {
            Self::Resolved(v) => Settlement::Resolved(
                T::deserialize(v).map_err(|e| ZaaminError::codec("promise_value", &e))?,
            ),
            Self::Rejected(r) => Settlement::Rejected(r.clone()),
            Self::TimedOut => Settlement::TimedOut,
            Self::Cancelled => Settlement::Cancelled,
        })
    }
}

/// Handle returned by `WorkflowContext::promise`: the address `(run_id, name)` to hand to a resolver.
pub struct PromiseHandle<T> {
    /// The run that owns the promise.
    pub run_id: RunId,
    /// Promise name.
    pub name: String,
    /// Effective deadline when the promise was created or found by this call: the minimum of every deadline given
    /// for the name so far (the value stored on the row while it is pending), journaled for replay.
    pub deadline_at_ms: Option<i64>,
    _t: PhantomData<fn() -> T>,
}

impl<T> PromiseHandle<T> {
    /// Builds a handle.
    #[must_use]
    pub fn new(run_id: RunId, name: impl Into<String>, deadline_at_ms: Option<i64>) -> Self {
        Self {
            run_id,
            name: name.into(),
            deadline_at_ms,
            _t: PhantomData,
        }
    }
}

impl<T> Clone for PromiseHandle<T> {
    fn clone(&self) -> Self {
        Self::new(self.run_id, self.name.clone(), self.deadline_at_ms)
    }
}

impl<T> PartialEq for PromiseHandle<T> {
    fn eq(&self, other: &Self) -> bool {
        self.run_id == other.run_id
            && self.name == other.name
            && self.deadline_at_ms == other.deadline_at_ms
    }
}

impl<T> Eq for PromiseHandle<T> {}

impl<T> fmt::Debug for PromiseHandle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PromiseHandle")
            .field("run_id", &self.run_id)
            .field("name", &self.name)
            .field("deadline_at_ms", &self.deadline_at_ms)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn deadline_resolution() {
        assert_eq!(Deadline::None.resolve(10), None);
        assert_eq!(Deadline::At(5).resolve(10), Some(5));
        assert_eq!(Deadline::After(5).resolve(10), Some(15));
        assert_eq!(Deadline::After(u64::MAX).resolve(10), Some(i64::MAX));
        assert_eq!(Deadline::default(), Deadline::None);
    }

    #[test]
    fn stored_roundtrip_and_digest() {
        let all = [
            PromiseSettlement::Resolved(json!({"ok": true})),
            PromiseSettlement::Rejected(Rejection {
                code: "denied".into(),
                message: "no".into(),
            }),
            PromiseSettlement::TimedOut,
            PromiseSettlement::Cancelled,
        ];
        for s in &all {
            let back = PromiseSettlement::from_stored(s.state(), s.stored_value())
                .unwrap()
                .unwrap();
            assert_eq!(&back, s);
            let j = serde_json::to_value(s).unwrap();
            assert_eq!(j["state"], s.state().as_str());
            assert_eq!(&serde_json::from_value::<PromiseSettlement>(j).unwrap(), s);
        }
        let digests: std::collections::HashSet<_> =
            all.iter().map(PromiseSettlement::digest).collect();
        assert_eq!(digests.len(), 4);
        assert_eq!(
            PromiseSettlement::Resolved(json!(1)).digest(),
            PromiseSettlement::Resolved(json!(1)).digest()
        );
        assert_ne!(
            PromiseSettlement::Resolved(json!(1)).digest(),
            PromiseSettlement::Resolved(json!(2)).digest()
        );
        // A resolve with value null differs from a timeout.
        assert_ne!(
            PromiseSettlement::Resolved(json!(null)).digest(),
            PromiseSettlement::TimedOut.digest()
        );
        assert_eq!(
            PromiseSettlement::from_stored(PromiseState::Pending, None).unwrap(),
            None
        );
        assert!(PromiseSettlement::from_stored(PromiseState::Resolved, None).is_err());
        assert!(PromiseSettlement::from_stored(PromiseState::Rejected, None).is_err());
        assert!(PromiseSettlement::from_stored(PromiseState::Rejected, Some(json!(3))).is_err());
    }

    #[test]
    fn typed_decode() {
        let s = PromiseSettlement::Resolved(json!(7));
        assert_eq!(s.decode::<u32>().unwrap(), Settlement::Resolved(7));
        assert!(matches!(
            s.decode::<String>(),
            Err(ZaaminError::Codec {
                what: "promise_value",
                ..
            })
        ));
        let r = Rejection {
            code: "c".into(),
            message: "m".into(),
        };
        assert_eq!(
            PromiseSettlement::Rejected(r.clone())
                .decode::<u32>()
                .unwrap(),
            Settlement::Rejected(r)
        );
        assert_eq!(
            PromiseSettlement::TimedOut.decode::<u32>().unwrap(),
            Settlement::TimedOut
        );
        assert_eq!(
            PromiseSettlement::Cancelled.decode::<u32>().unwrap(),
            Settlement::Cancelled
        );
    }

    #[test]
    fn handle_impls() {
        let h: PromiseHandle<u32> =
            PromiseHandle::new(RunId(uuid::Uuid::from_u128(1)), "p", Some(3));
        assert_eq!(h.clone(), h);
        assert!(format!("{h:?}").contains("\"p\""));
    }
}
