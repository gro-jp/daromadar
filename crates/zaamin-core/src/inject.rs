//! Injected sources of nondeterminism (spec 01 §3, spec 00 §11.1–§11.2).
//!
//! Domain code never reads the OS clock, the OS random source or generates ids itself; it goes through these
//! traits. Production implementations live in [`crate::system`] (feature `system`); deterministic ones in
//! [`crate::testkit`] (feature `testkit`).

/// Wall clock in milliseconds since the Unix epoch.
pub trait Clock: Send + Sync + 'static {
    /// Current time in ms since the Unix epoch.
    fn now_ms(&self) -> i64;
}

/// Source of fresh UUIDs (UUIDv7 in production).
pub trait IdGen: Send + Sync + 'static {
    /// Returns a new, never-before-returned UUID.
    fn new_uuid(&self) -> uuid::Uuid;
}

/// Source of random 64-bit values.
pub trait Entropy: Send + Sync + 'static {
    /// Returns the next random value.
    fn next_u64(&self) -> u64;
}

/// Asynchronous sleep, so attempt timeouts and inline retry backoff run under a simulated clock in tests.
#[async_trait::async_trait]
pub trait Sleeper: Send + Sync + 'static {
    /// Completes after `ms` milliseconds of this sleeper's time have passed.
    async fn sleep_ms(&self, ms: u64);
}
