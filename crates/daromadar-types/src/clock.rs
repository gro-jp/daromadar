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

/// An [`IdGen`] that builds monotonic UUIDv7 from an injected [`Clock`] and [`Entropy`], following
/// RFC 9562 §6.2 method 1 (a fixed-length counter). Deterministic whenever its sources are.
///
/// Layout after the version and variant bits: the 48-bit `unix_ts_ms`, a 42-bit counter (the 12
/// bits of `rand_a` and the top 30 bits of `rand_b`), and 32 random bits. Every id is strictly
/// greater than the one before it from the same generator (clones share the state):
///
/// - the timestamp is `clock.now_ms()`, clamped to 0 before the epoch and to the 48-bit maximum;
/// - when it is later than the last id's, the counter is reseeded with 41 random bits (its top bit
///   stays 0, so at least 2⁴¹ ids fit in that millisecond before it overflows);
/// - when it is the same or earlier (the clock went backwards), the last id's timestamp is kept
///   and the counter is incremented;
/// - when the counter overflows, the timestamp runs one millisecond ahead of the last one and the
///   counter is reseeded (RFC 9562 §6.2, counter rollover handling). At the 48-bit maximum
///   timestamp (the year 10889) the timestamp cannot run ahead, so order is no longer guaranteed.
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
/// let (a, b) = (ids.new_id(), ids.new_id());
/// assert_eq!(a.get_version_num(), 7);
/// assert!(a < b, "ids of the same millisecond are ordered");
/// ```
#[derive(Clone)]
pub struct V7IdGen {
    clock: Arc<dyn Clock>,
    entropy: Arc<dyn Entropy>,
    /// The last id's timestamp and counter; `None` before the first id.
    last: Arc<std::sync::Mutex<Option<V7State>>>,
}

/// The timestamp and counter of one id, shared by a [`V7IdGen`] and its clones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct V7State {
    /// `unix_ts_ms`.
    ms: u64,
    /// The 42-bit counter.
    counter: u64,
}

/// The largest 48-bit `unix_ts_ms`.
const V7_MAX_MS: u64 = (1 << 48) - 1;
/// Bits of `rand_a`, the counter's high part.
const V7_RAND_A_BITS: u32 = 12;
/// Bits of the counter in `rand_b`, below `rand_a`'s part.
const V7_COUNTER_LOW_BITS: u32 = 30;
/// The largest counter value; one more overflows.
const V7_COUNTER_MAX: u64 = (1 << (V7_RAND_A_BITS + V7_COUNTER_LOW_BITS)) - 1;
/// A reseeded counter takes 41 random bits, so its top bit is 0 (RFC 9562 §6.2 rollover guard).
const V7_SEED_MASK: u64 = V7_COUNTER_MAX >> 1;
/// The random bits of `rand_b` below the counter, fresh in every id.
const V7_TAIL_BITS: u32 = 32;

impl V7IdGen {
    /// An id generator over the given clock and entropy source.
    pub fn new(clock: Arc<dyn Clock>, entropy: Arc<dyn Entropy>) -> Self {
        Self {
            clock,
            entropy,
            last: Arc::default(),
        }
    }

    /// The timestamp and counter of the id after `last` at clock reading `now_ms`; `seed` becomes
    /// the counter whenever it starts over.
    fn advance(last: Option<V7State>, now_ms: u64, seed: u64) -> V7State {
        match last {
            // Same millisecond, or the clock went backwards: keep the timestamp, count up.
            Some(last) if now_ms <= last.ms && last.counter < V7_COUNTER_MAX => V7State {
                ms: last.ms,
                counter: last.counter + 1,
            },
            // The counter overflowed: run one millisecond ahead of the last id.
            Some(last) if now_ms <= last.ms => V7State {
                ms: last.ms.saturating_add(1).min(V7_MAX_MS),
                counter: seed,
            },
            // The first id, or a later millisecond.
            _ => V7State {
                ms: now_ms,
                counter: seed,
            },
        }
    }

    /// The UUIDv7 with these fields (RFC 9562 §5.7: version `0b0111`, variant `0b10`).
    fn encode(state: V7State, tail: u32) -> uuid::Uuid {
        let rand_a = u128::from(state.counter >> V7_COUNTER_LOW_BITS);
        let counter_low = u128::from(state.counter & ((1 << V7_COUNTER_LOW_BITS) - 1));
        uuid::Uuid::from_u128(
            (u128::from(state.ms) << 80)
                | (0x7_u128 << 76)
                | (rand_a << 64)
                | (0b10_u128 << 62)
                | (counter_low << V7_TAIL_BITS)
                | u128::from(tail),
        )
    }
}

impl std::fmt::Debug for V7IdGen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("V7IdGen").finish_non_exhaustive()
    }
}

impl IdGen for V7IdGen {
    fn new_id(&self) -> uuid::Uuid {
        let now_ms = u64::try_from(self.clock.now_ms())
            .unwrap_or(0)
            .min(V7_MAX_MS);
        // Six bytes for a counter seed (used only when the counter starts over), four for the tail.
        let mut random = [0u8; 10];
        self.entropy.fill(&mut random);
        let [s0, s1, s2, s3, s4, s5, t0, t1, t2, t3] = random;
        let seed = u64::from_be_bytes([0, 0, s0, s1, s2, s3, s4, s5]) & V7_SEED_MASK;
        let tail = u32::from_be_bytes([t0, t1, t2, t3]);
        // The state is two integers that are always consistent, so a poisoned lock is still usable.
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = Self::advance(*last, now_ms, seed);
        *last = Some(next);
        Self::encode(next, tail)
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
        assert_eq!(a.get_variant(), uuid::Variant::RFC4122);
        assert!(a < b);
        let (secs, _) = a.get_timestamp().unwrap().to_unix();
        assert_eq!(secs, 1_767_225_600);
        assert_eq!(ms_of(b), 1_767_225_600_001);
        // Before the epoch the timestamp is clamped to 0, beyond 48 bits to the maximum (fresh
        // generators: after an earlier id, a smaller reading keeps that id's timestamp).
        let before = V7IdGen::new(
            Arc::new(SimulatedClock::new(-5)),
            Arc::new(SeededEntropy::new(5)),
        );
        let (secs, nanos) = before.new_id().get_timestamp().unwrap().to_unix();
        assert_eq!((secs, nanos), (0, 0));
        let beyond = V7IdGen::new(
            Arc::new(SimulatedClock::new(i64::MAX)),
            Arc::new(SeededEntropy::new(5)),
        );
        assert_eq!(ms_of(beyond.new_id()), V7_MAX_MS);
        assert_eq!(format!("{:?}", ids.clone()), "V7IdGen { .. }");
    }

    /// `unix_ts_ms` of a UUIDv7.
    fn ms_of(id: uuid::Uuid) -> u64 {
        u64::try_from(id.as_u128() >> 80).unwrap()
    }

    /// The 42-bit counter of an id from [`V7IdGen`]: `rand_a`, then the top 30 bits of `rand_b`.
    fn counter_of(id: uuid::Uuid) -> u64 {
        let value = id.as_u128();
        let rand_a = u64::try_from((value >> 64) & 0xfff).unwrap();
        let low = u64::try_from((value >> 32) & 0x3fff_ffff).unwrap();
        (rand_a << 30) | low
    }

    /// Entropy whose bytes go down with every call (all `0xff`, then all `0xfe`, …): fresh random
    /// bits per id would order the second id of a millisecond before the first.
    #[derive(Debug)]
    struct Descending(std::sync::atomic::AtomicU8);

    impl Entropy for Descending {
        fn fill(&self, buf: &mut [u8]) {
            let byte = self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            buf.fill(byte);
        }
    }

    #[test]
    fn v7_ids_of_one_millisecond_strictly_increase() {
        const T: i64 = 1_767_225_600_000;
        let ids = V7IdGen::new(
            Arc::new(SimulatedClock::new(T)),
            Arc::new(Descending(0xff.into())),
        );
        let first = ids.new_id();
        let second = ids.new_id();
        assert!(first < second, "{first} must sort before {second}");
        // The seed keeps the counter's top bit 0; the tail is the call's own random bits.
        assert_eq!(counter_of(first), V7_SEED_MASK);
        assert_eq!(counter_of(second), V7_SEED_MASK + 1);
        assert_eq!(first.as_u128() & 0xffff_ffff, 0xffff_ffff);
        assert_eq!(second.as_u128() & 0xffff_ffff, 0xfefe_fefe);
        // Many ids of one millisecond: one timestamp, counter + 1 each, strictly increasing.
        let ids = V7IdGen::new(
            Arc::new(SimulatedClock::new(T)),
            Arc::new(SeededEntropy::new(11)),
        );
        let all: Vec<uuid::Uuid> = (0..1_000).map(|_| ids.new_id()).collect();
        for pair in all.windows(2) {
            assert!(pair[0] < pair[1]);
            assert_eq!(ms_of(pair[1]), u64::try_from(T).unwrap());
            assert_eq!(counter_of(pair[1]), counter_of(pair[0]) + 1);
            assert_eq!(pair[1].get_version_num(), 7);
            assert_eq!(pair[1].get_variant(), uuid::Variant::RFC4122);
        }
        // Deterministic: the same sources give the same ids; clones share the sequence.
        let again = V7IdGen::new(
            Arc::new(SimulatedClock::new(T)),
            Arc::new(SeededEntropy::new(11)),
        );
        assert_eq!(again.new_id(), all[0]);
        let clone = again.clone();
        assert_eq!(clone.new_id(), all[1]);
        assert_eq!(again.new_id(), all[2]);
    }

    #[test]
    fn v7_ids_increase_when_the_clock_goes_backwards() {
        const T: u64 = 1_767_225_600_000;
        let clock = Arc::new(SimulatedClock::new(i64::try_from(T).unwrap()));
        let ids = V7IdGen::new(clock.clone(), Arc::new(Descending(0xff.into())));
        let a = ids.new_id();
        clock.set_ms(i64::try_from(T).unwrap() - 1_000);
        let b = ids.new_id();
        clock.set_ms(-1);
        let c = ids.new_id();
        assert!(a < b && b < c, "{a} {b} {c}");
        assert_eq!((ms_of(b), ms_of(c)), (T, T));
        assert_eq!(counter_of(c), counter_of(a) + 2);
        // Once the clock passes the last timestamp, its reading is used again.
        clock.set_ms(i64::try_from(T).unwrap() + 1);
        let d = ids.new_id();
        assert!(c < d);
        assert_eq!(ms_of(d), T + 1);
    }

    #[test]
    fn v7_counter_overflow_runs_the_timestamp_one_millisecond_ahead() {
        const T: u64 = 1_767_225_600_000;
        let clock = Arc::new(SimulatedClock::new(i64::try_from(T).unwrap()));
        let ids = V7IdGen::new(clock.clone(), Arc::new(SeededEntropy::new(3)));
        *ids.last.lock().unwrap() = Some(V7State {
            ms: T,
            counter: V7_COUNTER_MAX - 1,
        });
        let at_max = ids.new_id();
        assert_eq!((ms_of(at_max), counter_of(at_max)), (T, V7_COUNTER_MAX));
        // The next id of the same millisecond overflows: one ms ahead, counter reseeded.
        let ahead = ids.new_id();
        assert!(at_max < ahead);
        assert_eq!(ms_of(ahead), T + 1);
        assert!(counter_of(ahead) <= V7_SEED_MASK);
        // The clock has not caught up yet, so the ids stay on the timestamp ahead.
        let next = ids.new_id();
        assert!(ahead < next);
        assert_eq!(ms_of(next), T + 1);
        assert_eq!(counter_of(next), counter_of(ahead) + 1);
        clock.set_ms(i64::try_from(T).unwrap() + 2);
        let later = ids.new_id();
        assert!(next < later);
        assert_eq!(ms_of(later), T + 2);
        // At the largest 48-bit timestamp there is nowhere ahead to go: the timestamp saturates.
        let full = Some(V7State {
            ms: V7_MAX_MS,
            counter: V7_COUNTER_MAX,
        });
        assert_eq!(
            V7IdGen::advance(full, V7_MAX_MS, 7),
            V7State {
                ms: V7_MAX_MS,
                counter: 7
            }
        );
    }
}
