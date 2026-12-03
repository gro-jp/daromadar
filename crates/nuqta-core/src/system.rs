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
        epoch_ms(SystemTime::now())
    }
}

/// Milliseconds from the Unix epoch to `t`; negative for a time before 1970 (a clock set back).
fn epoch_ms(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_millis()).map_or(i64::MIN, |ms| -ms),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn system_clock_is_plausible() {
        // 2020-01-01 in ms; any real clock is later.
        assert!(SystemClock.now_ms() > 1_577_836_800_000);
    }

    #[test]
    fn epoch_ms_before_and_after_1970() {
        assert_eq!(epoch_ms(UNIX_EPOCH + Duration::from_millis(1_234)), 1_234);
        assert_eq!(epoch_ms(UNIX_EPOCH - Duration::from_millis(5)), -5);
    }
}
