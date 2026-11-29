//! The OS seams of this crate: wall clock, UUIDv7 generator and process environment (spec 00 §5).
//!
//! This is the only module of `daromadar-types` allowed to call the methods that `clippy.toml`
//! disallows (`SystemTime::now`, `Uuid::now_v7`, `std::env::var_os`); each call carries
//! `#[allow(clippy::disallowed_methods)]` and a `// SYSTEM:` comment. Domain code receives these
//! through the [`Clock`], [`IdGen`] and [`EnvSource`] traits, and only the composition roots
//! (`daromadar-daemon`, `daromadar-cli`) construct them. Files matching `src/system.rs` are
//! measured in the merged coverage report, not in the fast gate (spec 00 §9.2).
//!
//! There is no `OsEntropy` here: reading the OS CSPRNG needs `getrandom`, which spec 00 row 17
//! does not list for this crate, so the daemon's `system` module provides it.

use crate::paths::EnvSource;
use crate::{Clock, IdGen};

/// The real wall clock.
#[derive(Copy, Clone, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    #[allow(clippy::disallowed_methods)]
    fn now_ms(&self) -> i64 {
        // SYSTEM: the production clock; everything else reads time through `Clock`.
        let now = std::time::SystemTime::now();
        match now.duration_since(std::time::UNIX_EPOCH) {
            Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
            Err(before) => i64::try_from(before.duration().as_millis())
                .map(|ms| -ms)
                .unwrap_or(i64::MIN),
        }
    }
}

/// UUIDv7 from the `uuid` crate's process-wide generator (monotonic within the process).
#[derive(Copy, Clone, Debug, Default)]
pub struct UuidV7Gen;

impl IdGen for UuidV7Gen {
    #[allow(clippy::disallowed_methods)]
    fn new_id(&self) -> uuid::Uuid {
        // SYSTEM: the production id generator (wall clock + OS randomness inside `uuid`).
        uuid::Uuid::now_v7()
    }
}

/// Reading the process environment.
pub mod env {
    use super::EnvSource;

    /// The real process environment, for [`crate::paths::resolve`] and config loading.
    #[derive(Copy, Clone, Debug, Default)]
    pub struct ProcessEnv;

    impl EnvSource for ProcessEnv {
        #[allow(clippy::disallowed_methods)]
        fn get(&self, key: &str) -> Option<std::ffi::OsString> {
            // SYSTEM: the one place that reads the process environment.
            std::env::var_os(key)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_clock_is_after_2026() {
        assert!(SystemClock.now_ms() > 1_767_225_600_000);
    }

    #[test]
    fn uuid_v7_ids_are_increasing() {
        let (a, b) = (UuidV7Gen.new_id(), UuidV7Gen.new_id());
        assert_eq!(a.get_version_num(), 7);
        assert!(a < b);
    }

    #[test]
    fn process_env_reads_a_variable_cargo_sets() {
        // Cargo sets CARGO_PKG_NAME for the test process; HOME is never read in the fast tier.
        assert_eq!(
            env::ProcessEnv.get("CARGO_PKG_NAME"),
            Some("daromadar-types".into())
        );
    }
}
