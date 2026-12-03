//! Injected sources of nondeterminism (spec 03 §3, spec 00 §11.1–§11.2). Production implementations live in
//! [`crate::system`]; deterministic ones in `testkit` (feature `testkit`).

/// Wall clock in milliseconds since the Unix epoch.
pub trait Clock: Send + Sync {
    /// Current time in ms since the Unix epoch.
    fn now_ms(&self) -> i64;
}

/// Source of fresh UUIDs (UUIDv7 in production).
pub trait IdGen: Send + Sync {
    /// Returns a new, never-before-returned UUID.
    fn new_uuid(&self) -> uuid::Uuid;
}
