//! Identifiers and the millisecond timestamp newtype (spec 01 §3).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::ZaaminError;

/// Milliseconds since the Unix epoch.
///
/// Domain code passes timestamps as plain `i64` ms in most signatures (spec 00 §11.1); this newtype exists for
/// places that want the unit in the type.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(transparent)]
pub struct EpochMs(pub i64);

impl fmt::Display for EpochMs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Identifier of one workflow run.
///
/// A UUIDv7 from the injected [`IdGen`](crate::IdGen), or chosen by the caller (`EnqueueRequest::run_id`, spec 01
/// §8). The nil UUID is never a valid run id. `Display` and serde use the lowercase hyphenated form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RunId(pub uuid::Uuid);

impl RunId {
    /// Returns the wrapped UUID.
    #[must_use]
    pub fn as_uuid(&self) -> &uuid::Uuid {
        &self.0
    }

    /// Returns `Err(ZaaminError::InvalidRunId)` for the nil UUID (spec 01 §8).
    pub fn validate(&self) -> Result<(), ZaaminError> {
        if self.0.is_nil() {
            Err(ZaaminError::InvalidRunId)
        } else {
            Ok(())
        }
    }
}

impl From<uuid::Uuid> for RunId {
    fn from(u: uuid::Uuid) -> Self {
        Self(u)
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0.hyphenated(), f)
    }
}

/// Identifier of one cron schedule (spec 01 §12); stable across `upsert_schedule` calls with the same name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ScheduleId(pub uuid::Uuid);

impl From<uuid::Uuid> for ScheduleId {
    fn from(u: uuid::Uuid) -> Self {
        Self(u)
    }
}

impl fmt::Display for ScheduleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0.hyphenated(), f)
    }
}

/// Identifier of one worker process: 1..=128 characters of `[A-Za-z0-9._:-]`.
///
/// The field is public as in spec 01 §3; [`WorkerId::new`] validates, and stores validate ids they receive.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkerId(pub String);

impl WorkerId {
    /// Builds a validated worker id.
    pub fn new(id: impl Into<String>) -> Result<Self, ZaaminError> {
        let w = Self(id.into());
        w.validate()?;
        Ok(w)
    }

    /// Checks the length and character rules.
    pub fn validate(&self) -> Result<(), ZaaminError> {
        let ok = (1..=128).contains(&self.0.len())
            && self
                .0
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
        if ok {
            Ok(())
        } else {
            Err(ZaaminError::InvalidName { what: "worker_id" })
        }
    }

    /// Returns the id as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WorkerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A workflow's registry key: name (1..=128 bytes of `[a-z0-9_.-]`) and version (`1..=`[`WorkflowKey::MAX_VERSION`])
/// (spec 01 §4).
///
/// Ordered by name, then version, so [`Registry::keys`](crate::Registry::keys) is sorted.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WorkflowKey {
    /// Workflow name, `Workflow::NAME`.
    pub name: String,
    /// Workflow version, `Workflow::VERSION`.
    pub version: u32,
}

impl WorkflowKey {
    /// The highest workflow version: `i32::MAX`, so that every store can keep the version in a signed 32-bit
    /// column (PostgreSQL `INTEGER`, spec 01 §10.1).
    pub const MAX_VERSION: u32 = i32::MAX.unsigned_abs();

    /// Builds a validated key.
    pub fn new(name: impl Into<String>, version: u32) -> Result<Self, ZaaminError> {
        let k = Self {
            name: name.into(),
            version,
        };
        k.validate()?;
        Ok(k)
    }

    /// Checks the name rules and `1 <= version <= MAX_VERSION`.
    pub fn validate(&self) -> Result<(), ZaaminError> {
        validate_workflow_name(&self.name)?;
        if !(1..=Self::MAX_VERSION).contains(&self.version) {
            return Err(ZaaminError::InvalidName {
                what: "workflow_version",
            });
        }
        Ok(())
    }
}

impl fmt::Display for WorkflowKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@v{}", self.name, self.version)
    }
}

/// Validates every key of a registered-key list passed to a store (`claim`, the version sweep, requeue, cron
/// materialization, heartbeats), so that all stores refuse the same lists.
pub fn validate_keys(keys: &[WorkflowKey]) -> Result<(), ZaaminError> {
    keys.iter().try_for_each(WorkflowKey::validate)
}

/// Checks a workflow name: 1..=128 bytes of `[a-z0-9_.-]`.
pub fn validate_workflow_name(name: &str) -> Result<(), ZaaminError> {
    let ok = (1..=128).contains(&name.len())
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        });
    if ok {
        Ok(())
    } else {
        Err(ZaaminError::InvalidName {
            what: "workflow_name",
        })
    }
}

/// Proof that a worker holds the lease of a run at a given epoch (spec 01 §3, §8).
///
/// Every fenced [`JournalStore`](crate::JournalStore) method checks it against the run row; a stale epoch or
/// incarnation, another worker or an expired lease yields `ZaaminError::LeaseLost`. Not serializable (spec 01 §3).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LeaseToken {
    /// The leased run.
    pub run_id: RunId,
    /// The worker that claimed it.
    pub worker_id: WorkerId,
    /// Lease epoch, incremented by every claim.
    pub epoch: i64,
    /// The run row's incarnation: a store-wide number that no other row inserted into the same store ever
    /// carries, also after retention deleted a run and its id was enqueued again (spec 01 §8). A token of a
    /// deleted run therefore never matches the new run with the same id, worker and epoch.
    pub incarnation: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_id_display_is_lowercase_hyphenated_and_nil_is_invalid() {
        let u = uuid::Uuid::from_u128(0x0192_ABCD_0000_7000_8000_0000_0000_00FF);
        let id = RunId(u);
        assert_eq!(id.to_string(), "0192abcd-0000-7000-8000-0000000000ff");
        assert_eq!(
            serde_json::to_string(&id).unwrap(),
            "\"0192abcd-0000-7000-8000-0000000000ff\""
        );
        assert!(id.validate().is_ok());
        assert_eq!(
            RunId(uuid::Uuid::nil()).validate(),
            Err(ZaaminError::InvalidRunId)
        );
        assert_eq!(RunId::from(u).as_uuid(), &u);
        assert_eq!(
            ScheduleId::from(u).to_string(),
            "0192abcd-0000-7000-8000-0000000000ff"
        );
    }

    #[test]
    fn worker_id_rules() {
        assert!(WorkerId::new("host-1234-abcdef01").is_ok());
        assert!(WorkerId::new("a.b_c:d-E9").is_ok());
        assert!(WorkerId::new("").is_err());
        assert!(WorkerId::new("has space").is_err());
        assert!(WorkerId::new("x".repeat(128)).is_ok());
        assert!(WorkerId::new("x".repeat(129)).is_err());
        let w = WorkerId::new("w1").unwrap();
        assert_eq!(w.as_str(), "w1");
        assert_eq!(w.to_string(), "w1");
    }

    #[test]
    fn workflow_key_rules_and_order() {
        assert!(WorkflowKey::new("agent_run", 1).is_ok());
        assert!(WorkflowKey::new("a.b-c_9", 3).is_ok());
        assert_eq!(
            WorkflowKey::new("Agent", 1),
            Err(ZaaminError::InvalidName {
                what: "workflow_name"
            })
        );
        assert!(WorkflowKey::new("", 1).is_err());
        assert!(WorkflowKey::new("x".repeat(129), 1).is_err());
        assert_eq!(
            WorkflowKey::new("a", 0),
            Err(ZaaminError::InvalidName {
                what: "workflow_version"
            })
        );
        // Versions must fit a signed 32-bit column in every store.
        assert_eq!(WorkflowKey::MAX_VERSION, 2_147_483_647);
        assert!(WorkflowKey::new("a", WorkflowKey::MAX_VERSION).is_ok());
        assert_eq!(
            WorkflowKey::new("a", WorkflowKey::MAX_VERSION + 1),
            Err(ZaaminError::InvalidName {
                what: "workflow_version"
            })
        );
        let big = WorkflowKey {
            name: "a".into(),
            version: u32::MAX,
        };
        assert!(validate_keys(&[WorkflowKey::new("a", 1).unwrap()]).is_ok());
        assert!(validate_keys(&[WorkflowKey::new("a", 1).unwrap(), big]).is_err());
        let a1 = WorkflowKey::new("a", 1).unwrap();
        let a2 = WorkflowKey::new("a", 2).unwrap();
        let b1 = WorkflowKey::new("b", 1).unwrap();
        assert!(a1 < a2 && a2 < b1);
        assert_eq!(a2.to_string(), "a@v2");
        assert_eq!(EpochMs(5).to_string(), "5");
    }
}
