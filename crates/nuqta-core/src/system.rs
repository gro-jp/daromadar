//! Production implementations of the injected seams (spec 02 §3). This is the only module of `nuqta-core` that
//! may read the OS clock (spec 00 §5); it is excluded from the fast coverage gate and measured in the merged report
//! (spec 00 §9.2).

use std::time::{SystemTime, UNIX_EPOCH};

use crate::clock::Clock;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_clock_is_plausible() {
        // 2020-01-01 in ms; any real clock is later.
        assert!(SystemClock.now_ms() > 1_577_836_800_000);
    }
}
