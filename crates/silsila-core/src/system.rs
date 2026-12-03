//! Production implementations of the injected traits (spec 03 §1).
//!
//! This is the only module of `silsila-core` that may read the OS clock or draw UUIDv7s (spec 00 §5). It is
//! excluded from the fast coverage gate and measured in the merged report (spec 00 §9.2).

use std::time::{SystemTime, UNIX_EPOCH};

use crate::inject::{Clock, IdGen};

/// The OS wall clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    // SYSTEM: the production clock is the one place that reads the OS wall clock.
    #[allow(clippy::disallowed_methods)]
    fn now_ms(&self) -> i64 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
            // A clock set before 1970: report the (negative) offset.
            Err(e) => i64::try_from(e.duration().as_millis()).map_or(i64::MIN, |ms| -ms),
        }
    }
}

/// UUIDv7 generator backed by the OS clock and the OS random source.
#[derive(Debug, Clone, Copy, Default)]
pub struct UuidV7Gen;

impl IdGen for UuidV7Gen {
    // SYSTEM: production ids read the OS clock and CSPRNG through uuid's v7 constructor.
    #[allow(clippy::disallowed_methods)]
    fn new_uuid(&self) -> uuid::Uuid {
        uuid::Uuid::now_v7()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_sources_produce_plausible_values() {
        // 2020-01-01 in ms; any real clock is later.
        assert!(SystemClock.now_ms() > 1_577_836_800_000);
        let a = UuidV7Gen.new_uuid();
        assert_eq!(a.get_version_num(), 7);
        assert_ne!(a, UuidV7Gen.new_uuid());
    }
}
