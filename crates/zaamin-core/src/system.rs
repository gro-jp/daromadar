//! Production implementations of the injected traits (feature `system`, default on; spec 01 §3).
//!
//! This is the only module of `zaamin-core` that may read the OS clock or the OS random source (spec 00 §5). It is
//! excluded from the fast coverage gate and measured in the merged report (spec 00 §9.2).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::inject::{Clock, Entropy, IdGen, Sleeper};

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

/// The OS CSPRNG.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsEntropy;

impl Entropy for OsEntropy {
    /// # Panics
    ///
    /// Panics if the operating system's random source fails, which leaves the process without any source of
    /// randomness; there is no meaningful fallback.
    // SYSTEM: the production entropy source is the one place that reads the OS CSPRNG.
    #[allow(clippy::disallowed_methods)]
    fn next_u64(&self) -> u64 {
        match getrandom::u64() {
            Ok(v) => v,
            Err(e) => panic!("OS random source unavailable: {e}"),
        }
    }
}

/// Real-time sleep on the tokio timer.
#[derive(Debug, Clone, Copy, Default)]
pub struct TokioSleeper;

#[async_trait::async_trait]
impl Sleeper for TokioSleeper {
    async fn sleep_ms(&self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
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
        assert_ne!(OsEntropy.next_u64(), OsEntropy.next_u64());
    }

    #[tokio::test(start_paused = true)]
    async fn tokio_sleeper_sleeps_on_paused_time() {
        let start = tokio::time::Instant::now();
        TokioSleeper.sleep_ms(5).await;
        assert!(start.elapsed() >= Duration::from_millis(5));
    }
}
