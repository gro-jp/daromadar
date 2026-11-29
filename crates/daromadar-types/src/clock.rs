//! Injected time, id and entropy sources: `Clock`, `IdGen`, `Entropy` and their test doubles (spec 00 §11.1, §11.2).
//!
//! Domain code never reads the wall clock, makes ids or draws random bytes itself (CLAUDE.md
//! rule 1.3, enforced by `clippy.toml` `disallowed-methods`). It receives these traits instead:
//!
//! - production: [`crate::system::SystemClock`], [`crate::system::UuidV7Gen`] (or [`V7IdGen`]
//!   over the clock and the daemon's OS entropy source);
//! - tests (feature `test-util`, or `cfg(test)` inside this crate): `SimulatedClock`,
//!   `SeededIdGen`, `SeededEntropy`, which are deterministic.
//!
//! Timestamps are `i64` milliseconds since the Unix epoch ([`EpochMs`]); durations are `u64` ms.

use std::sync::Arc;

/// Milliseconds since the Unix epoch, the timestamp type of every daromadar crate (spec 05 §2,
/// spec 12 §1). Stored as PostgreSQL `BIGINT` and encoded in canon as `I64`.
pub type EpochMs = i64;

/// A source of wall-clock time.
///
/// ```
/// use daromadar_types::Clock;
/// struct Fixed(i64);
/// impl Clock for Fixed {
///     fn now_ms(&self) -> i64 { self.0 }
/// }
/// fn deadline(clock: &dyn Clock, timeout_ms: u64) -> i64 {
///     clock.now_ms().saturating_add(i64::try_from(timeout_ms).unwrap_or(i64::MAX))
/// }
/// assert_eq!(deadline(&Fixed(1_000), 500), 1_500);
/// ```
pub trait Clock: Send + Sync + 'static {
    /// Milliseconds since the Unix epoch.
    fn now_ms(&self) -> i64;
}

/// A source of new ids: UUIDv7 (time-ordered) in production, deterministic in tests.
pub trait IdGen: Send + Sync + 'static {
    /// A new, unique id (UUIDv7).
    fn new_id(&self) -> uuid::Uuid;
}

/// A source of random bytes. Key material (vault master key, DEKs, nonces, MCP tokens) always
/// comes from here, so production keys come from the OS CSPRNG.
pub trait Entropy: Send + Sync + 'static {
    /// Fills `buf` with random bytes.
    fn fill(&self, buf: &mut [u8]);
}

impl<T: Clock + ?Sized> Clock for Arc<T> {
    fn now_ms(&self) -> i64 {
        (**self).now_ms()
    }
}

impl<T: IdGen + ?Sized> IdGen for Arc<T> {
    fn new_id(&self) -> uuid::Uuid {
        (**self).new_id()
    }
}

impl<T: Entropy + ?Sized> Entropy for Arc<T> {
    fn fill(&self, buf: &mut [u8]) {
        (**self).fill(buf);
    }
}

/// An [`IdGen`] that builds UUIDv7 from an injected [`Clock`] and [`Entropy`]: the 48-bit
/// timestamp from `clock.now_ms()` (clamped to 0 before the epoch) and 74 random bits from
/// `entropy`. Deterministic whenever its sources are.
///
/// ```
/// use std::sync::Arc;
/// use daromadar_types::{Clock, Entropy, IdGen, clock::V7IdGen};
/// struct Fixed;
/// impl Clock for Fixed { fn now_ms(&self) -> i64 { 1_767_225_600_000 } }
/// struct Zeros;
/// impl Entropy for Zeros { fn fill(&self, buf: &mut [u8]) { buf.fill(0) } }
///
/// let ids = V7IdGen::new(Arc::new(Fixed), Arc::new(Zeros));
/// let id = ids.new_id();
/// assert_eq!(id.get_version_num(), 7);
/// ```
#[derive(Clone)]
pub struct V7IdGen {
    clock: Arc<dyn Clock>,
    entropy: Arc<dyn Entropy>,
}

impl V7IdGen {
    /// An id generator over the given clock and entropy source.
    pub fn new(clock: Arc<dyn Clock>, entropy: Arc<dyn Entropy>) -> Self {
        Self { clock, entropy }
    }
}

impl std::fmt::Debug for V7IdGen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("V7IdGen").finish_non_exhaustive()
    }
}

impl IdGen for V7IdGen {
    fn new_id(&self) -> uuid::Uuid {
        let ms = u64::try_from(self.clock.now_ms()).unwrap_or(0);
        let mut random = [0u8; 10];
        self.entropy.fill(&mut random);
        uuid::Builder::from_unix_timestamp_millis(ms, &random).into_uuid()
    }
}

#[cfg(any(test, feature = "test-util"))]
pub use doubles::{SeededEntropy, SeededIdGen, SimulatedClock};

#[cfg(any(test, feature = "test-util"))]
mod doubles {
    use super::{Clock, Entropy, IdGen};
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

    /// A clock that moves only when the test says so (spec 00 §11.1).
    ///
    /// ```
    /// # #[cfg(feature = "test-util")] {
    /// use daromadar_types::{Clock, SimulatedClock};
    /// let clock = SimulatedClock::new(1_000);
    /// clock.advance_ms(250);
    /// assert_eq!(clock.now_ms(), 1_250);
    /// clock.set_ms(0);
    /// assert_eq!(clock.now_ms(), 0);
    /// # }
    /// ```
    #[derive(Debug, Default)]
    pub struct SimulatedClock {
        now: AtomicI64,
    }

    impl SimulatedClock {
        /// A clock that reads `start_ms` until moved.
        pub fn new(start_ms: i64) -> Self {
            Self {
                now: AtomicI64::new(start_ms),
            }
        }

        /// Sets the time.
        pub fn set_ms(&self, ms: i64) {
            self.now.store(ms, Ordering::SeqCst);
        }

        /// Moves the time forward by `delta_ms` (saturating at `i64::MAX`).
        pub fn advance_ms(&self, delta_ms: u64) {
            let delta = i64::try_from(delta_ms).unwrap_or(i64::MAX);
            // A plain CAS loop: `fetch_update` is deprecated on current toolchains and its
            // replacement `try_update` is newer than the MSRV.
            let mut current = self.now.load(Ordering::SeqCst);
            loop {
                let next = current.saturating_add(delta);
                match self.now.compare_exchange_weak(
                    current,
                    next,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(_) => break,
                    Err(actual) => current = actual,
                }
            }
        }
    }

    impl Clock for SimulatedClock {
        fn now_ms(&self) -> i64 {
            self.now.load(Ordering::SeqCst)
        }
    }

    const GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;

    /// SplitMix64 output function (in-house, so results never change with a `rand` release;
    /// spec 00 §11.2).
    fn mix(mut z: u64) -> u64 {
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Deterministic [`Entropy`]: a SplitMix64 stream from a seed. Never use outside tests.
    ///
    /// ```
    /// # #[cfg(feature = "test-util")] {
    /// use daromadar_types::{Entropy, SeededEntropy};
    /// let (a, b) = (SeededEntropy::new(7), SeededEntropy::new(7));
    /// let (mut x, mut y) = ([0u8; 12], [0u8; 12]);
    /// a.fill(&mut x);
    /// b.fill(&mut y);
    /// assert_eq!(x, y);
    /// # }
    /// ```
    #[derive(Debug)]
    pub struct SeededEntropy {
        state: AtomicU64,
    }

    impl SeededEntropy {
        /// A stream determined by `seed`.
        pub fn new(seed: u64) -> Self {
            Self {
                state: AtomicU64::new(seed),
            }
        }

        /// The next 64 random bits of the stream.
        pub fn next_u64(&self) -> u64 {
            let prev = self.state.fetch_add(GAMMA, Ordering::Relaxed);
            mix(prev.wrapping_add(GAMMA))
        }
    }

    impl Entropy for SeededEntropy {
        fn fill(&self, buf: &mut [u8]) {
            for chunk in buf.chunks_mut(8) {
                let bytes = self.next_u64().to_le_bytes();
                chunk.copy_from_slice(&bytes[..chunk.len()]);
            }
        }
    }

    /// Deterministic [`IdGen`]: UUIDv7 whose timestamp is `start_ms + n` for the n-th id (so ids
    /// are strictly increasing) and whose random bits come from a seeded stream.
    ///
    /// ```
    /// # #[cfg(feature = "test-util")] {
    /// use daromadar_types::{IdGen, SeededIdGen};
    /// let ids = SeededIdGen::new(1);
    /// let (a, b) = (ids.new_id(), ids.new_id());
    /// assert!(a < b);
    /// assert_eq!(SeededIdGen::new(1).new_id(), a);
    /// # }
    /// ```
    #[derive(Debug)]
    pub struct SeededIdGen {
        next: AtomicU64,
        start_ms: u64,
        random: SeededEntropy,
    }

    impl SeededIdGen {
        /// 2026-01-01T00:00:00Z, the default first timestamp.
        pub const DEFAULT_START_MS: u64 = 1_767_225_600_000;

        /// A generator whose first id carries [`Self::DEFAULT_START_MS`].
        pub fn new(seed: u64) -> Self {
            Self::with_start_ms(seed, Self::DEFAULT_START_MS)
        }

        /// A generator whose first id carries `start_ms`.
        pub fn with_start_ms(seed: u64, start_ms: u64) -> Self {
            Self {
                next: AtomicU64::new(0),
                start_ms,
                random: SeededEntropy::new(seed),
            }
        }
    }

    impl IdGen for SeededIdGen {
        fn new_id(&self) -> uuid::Uuid {
            let n = self.next.fetch_add(1, Ordering::Relaxed);
            let mut random = [0u8; 10];
            self.random.fill(&mut random);
            uuid::Builder::from_unix_timestamp_millis(self.start_ms.saturating_add(n), &random)
                .into_uuid()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_clock_moves_only_on_request() {
        let clock = SimulatedClock::new(10);
        assert_eq!(clock.now_ms(), 10);
        clock.advance_ms(5);
        assert_eq!(clock.now_ms(), 15);
        clock.set_ms(-3);
        assert_eq!(clock.now_ms(), -3);
        clock.advance_ms(u64::MAX);
        assert_eq!(clock.now_ms(), i64::MAX - 3);
        clock.advance_ms(10);
        assert_eq!(clock.now_ms(), i64::MAX);
        assert_eq!(SimulatedClock::default().now_ms(), 0);
    }

    #[test]
    fn arc_forwards() {
        let clock: Arc<dyn Clock> = Arc::new(SimulatedClock::new(42));
        assert_eq!(clock.now_ms(), 42);
        let ids: Arc<dyn IdGen> = Arc::new(SeededIdGen::new(3));
        assert_eq!(ids.new_id(), SeededIdGen::new(3).new_id());
        let entropy: Arc<dyn Entropy> = Arc::new(SeededEntropy::new(3));
        let mut a = [0u8; 4];
        entropy.fill(&mut a);
        let mut b = [0u8; 4];
        SeededEntropy::new(3).fill(&mut b);
        assert_eq!(a, b);
    }

    #[test]
    fn seeded_entropy_is_deterministic_and_seed_dependent() {
        let a = SeededEntropy::new(1);
        let b = SeededEntropy::new(1);
        let c = SeededEntropy::new(2);
        let (mut x, mut y, mut z) = ([0u8; 19], [0u8; 19], [0u8; 19]);
        a.fill(&mut x);
        b.fill(&mut y);
        c.fill(&mut z);
        assert_eq!(x, y);
        assert_ne!(x, z);
        // the stream continues
        let mut next = [0u8; 19];
        a.fill(&mut next);
        assert_ne!(x, next);
        // SplitMix64 reference value for seed 0 (first output).
        assert_eq!(SeededEntropy::new(0).next_u64(), 0xE220_A839_7B1D_CDAF);
    }

    #[test]
    fn seeded_ids_are_v7_and_increasing() {
        let ids = SeededIdGen::with_start_ms(9, 1_000);
        let first = ids.new_id();
        let second = ids.new_id();
        assert_eq!(first.get_version_num(), 7);
        assert!(first < second);
        let (secs, nanos) = first.get_timestamp().unwrap().to_unix();
        assert_eq!((secs, nanos), (1, 0));
        assert_eq!(SeededIdGen::with_start_ms(9, 1_000).new_id(), first);
        assert_ne!(SeededIdGen::with_start_ms(8, 1_000).new_id(), first);
    }

    #[test]
    fn v7_from_clock_and_entropy() {
        let clock = Arc::new(SimulatedClock::new(1_767_225_600_000));
        let ids = V7IdGen::new(clock.clone(), Arc::new(SeededEntropy::new(5)));
        let a = ids.new_id();
        clock.advance_ms(1);
        let b = ids.new_id();
        assert_eq!(a.get_version_num(), 7);
        assert!(a < b);
        let (secs, _) = a.get_timestamp().unwrap().to_unix();
        assert_eq!(secs, 1_767_225_600);
        // before the epoch the timestamp is clamped to 0
        clock.set_ms(-5);
        let (secs, nanos) = ids.new_id().get_timestamp().unwrap().to_unix();
        assert_eq!((secs, nanos), (0, 0));
        assert_eq!(format!("{:?}", ids.clone()), "V7IdGen { .. }");
    }
}
