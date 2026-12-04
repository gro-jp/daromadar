//! In-memory doubles of the process and filesystem ports for fast tests (spec 05 §3.2, Tests), here and, under
//! feature `test-util`, in other crates (`daromadar-daemon`'s `init` uses `MemTurnDir` to prove it reads nothing in a
//! profile, SEC-VND-02).
//!
//! | double | port |
//! |---|---|
//! | [`ScriptedSpawner`] | [`ProcessSpawner`](crate::ports::ProcessSpawner) |
//! | [`MemTurnDir`] | [`TurnDir`](crate::ports::TurnDir) |
//! | [`MemProfileLocks`] | [`ProfileLocks`](crate::ports::ProfileLocks) |
//! | [`FakeProcessInspector`] | [`ProcessInspector`](crate::ports::ProcessInspector) |
//! | [`PatternLogScrubber`] | [`LogScrubber`](crate::ports::LogScrubber) |
//! | [`TokioClock`] | [`Clock`] on tokio's (pausable) clock |
//!
//! Timers in this crate are `tokio::time` timers, so tests run on tokio's paused clock
//! (`#[tokio::test(start_paused = true)]`). [`TokioClock`] reads that same clock, so the epoch times an attempt
//! records advance with its timers, as a `SimulatedClock` advanced by the same amount would.

mod fs;
mod spawner;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use daromadar_types::Clock;
use tokio::time::Instant;

use crate::ports::{
    BinaryIdentity, ChunkScrubber, LogScrubber, ProcessIdentity, ProcessInspector, Signal,
};

pub use fs::{MemLockGuard, MemProfileLocks, MemTurnDir, TurnDirCall};
pub use spawner::{Reaction, Script, ScriptedSpawner, SignalRecord};

/// A [`Clock`] that reads tokio's clock: `base_ms` plus the time since it was made.
#[derive(Clone, Copy, Debug)]
pub struct TokioClock {
    base_ms: i64,
    start: Instant,
}

impl TokioClock {
    /// Starts at `base_ms`.
    pub fn new(base_ms: i64) -> TokioClock {
        TokioClock {
            base_ms,
            start: Instant::now(),
        }
    }
}

impl Clock for TokioClock {
    fn now_ms(&self) -> i64 {
        let elapsed = i64::try_from(self.start.elapsed().as_millis()).unwrap_or(i64::MAX);
        self.base_ms.saturating_add(elapsed)
    }
}

/// One signal the inspector sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InspectorSignal {
    /// The process group.
    pub pgid: u32,
    /// The signal.
    pub signal: Signal,
    /// When (tokio's clock).
    pub at: Instant,
}

#[derive(Debug, Default)]
struct InspectorState {
    boot_id: String,
    boot_fails: bool,
    any_process: bool,
    procs: BTreeMap<u32, ProcessIdentity>,
    gone: Vec<u32>,
    unreadable: Vec<u32>,
    dies_on: BTreeMap<u32, Signal>,
    signals: Vec<InspectorSignal>,
    binaries: BTreeMap<PathBuf, BinaryIdentity>,
}

/// A [`ProcessInspector`] over a table of processes. SIGKILL removes a process; [`FakeProcessInspector::dies_on`]
/// makes another signal remove it.
#[derive(Clone, Debug, Default)]
pub struct FakeProcessInspector {
    st: Arc<Mutex<InspectorState>>,
}

impl FakeProcessInspector {
    /// An inspector of a boot named `boot_id`, with no processes.
    pub fn new(boot_id: &str) -> FakeProcessInspector {
        let me = FakeProcessInspector::default();
        me.st().boot_id = boot_id.to_owned();
        me
    }

    fn st(&self) -> std::sync::MutexGuard<'_, InspectorState> {
        self.st.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every pid not in the table exists, with start time `start-<pid>` and no executable (for spawned children).
    pub fn with_any_process(self) -> FakeProcessInspector {
        self.st().any_process = true;
        self
    }

    /// Puts a process into the table.
    pub fn set_process(&self, pid: u32, identity: ProcessIdentity) {
        self.st().procs.insert(pid, identity);
    }

    /// `sig` to `pid`'s group ends that process.
    pub fn dies_on(&self, pid: u32, sig: Signal) {
        self.st().dies_on.insert(pid, sig);
    }

    /// `identity(pid)` fails from now on.
    pub fn fail_identity(&self, pid: u32) {
        self.st().unreadable.push(pid);
    }

    /// `boot_id` fails from now on.
    pub fn fail_boot_id(&self) {
        self.st().boot_fails = true;
    }

    /// Sets what `binary_identity(path)` returns.
    pub fn set_binary(&self, path: &Path, identity: BinaryIdentity) {
        self.st().binaries.insert(path.to_path_buf(), identity);
    }

    /// Every signal so far.
    pub fn signals(&self) -> Vec<InspectorSignal> {
        self.st().signals.clone()
    }
}

#[async_trait::async_trait]
impl ProcessInspector for FakeProcessInspector {
    async fn boot_id(&self) -> std::io::Result<String> {
        let st = self.st();
        if st.boot_fails {
            return Err(std::io::Error::other("boot id unavailable"));
        }
        Ok(st.boot_id.clone())
    }

    async fn identity(&self, pid: u32) -> std::io::Result<Option<ProcessIdentity>> {
        let st = self.st();
        if st.unreadable.contains(&pid) {
            return Err(std::io::Error::other("identity unavailable"));
        }
        if st.gone.contains(&pid) {
            return Ok(None);
        }
        let known = st.procs.get(&pid).cloned();
        Ok(known.or_else(|| {
            st.any_process.then(|| ProcessIdentity {
                start_time: format!("start-{pid}"),
                exe: None,
            })
        }))
    }

    async fn signal_group(&self, pgid: u32, sig: Signal) -> std::io::Result<()> {
        let mut st = self.st();
        st.signals.push(InspectorSignal {
            pgid,
            signal: sig,
            at: Instant::now(),
        });
        if sig == Signal::Kill || st.dies_on.get(&pgid) == Some(&sig) {
            st.procs.remove(&pgid);
            st.gone.push(pgid);
        }
        Ok(())
    }

    async fn binary_identity(&self, path: &Path) -> std::io::Result<BinaryIdentity> {
        self.st()
            .binaries
            .get(path)
            .copied()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
    }
}

/// The text a [`PatternLogScrubber`] writes instead of a pattern.
pub const REDACTED: &[u8] = b"[REDACTED]";

/// A [`LogScrubber`] that replaces a fixed list of byte strings with [`REDACTED`], also when one is split across
/// two chunks (it holds back the last `longest - 1` bytes until the next chunk or the end).
#[derive(Clone, Debug, Default)]
pub struct PatternLogScrubber {
    patterns: Arc<Vec<Vec<u8>>>,
}

impl PatternLogScrubber {
    /// Scrubs `patterns` (empty patterns are ignored).
    pub fn new(patterns: &[&[u8]]) -> PatternLogScrubber {
        PatternLogScrubber {
            patterns: Arc::new(
                patterns
                    .iter()
                    .filter(|p| !p.is_empty())
                    .map(|p| p.to_vec())
                    .collect(),
            ),
        }
    }
}

impl LogScrubber for PatternLogScrubber {
    fn open(&self) -> Box<dyn ChunkScrubber> {
        Box::new(PatternChunks {
            patterns: Arc::clone(&self.patterns),
            pending: Vec::new(),
        })
    }
}

struct PatternChunks {
    patterns: Arc<Vec<Vec<u8>>>,
    pending: Vec<u8>,
}

impl PatternChunks {
    /// Replaces every complete match in `pending`; keeps the last `hold` unmatched bytes.
    fn scrub(&mut self, hold: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut i = 0;
        let buf = std::mem::take(&mut self.pending);
        while i < buf.len() {
            if let Some(p) = self.patterns.iter().find(|p| buf[i..].starts_with(p)) {
                out.extend_from_slice(REDACTED);
                i += p.len();
            } else if buf.len() - i <= hold
                && self.patterns.iter().any(|p| p.starts_with(&buf[i..]))
            {
                break;
            } else {
                out.push(buf[i]);
                i += 1;
            }
        }
        self.pending = buf[i..].to_vec();
        out
    }
}

impl ChunkScrubber for PatternChunks {
    fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.pending.extend_from_slice(chunk);
        let hold = self.patterns.iter().map(Vec::len).max().unwrap_or(1) - 1;
        self.scrub(hold)
    }

    fn finish(mut self: Box<Self>) -> Vec<u8> {
        let mut out = self.scrub(0);
        out.append(&mut self.pending);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubber_is_split_safe() {
        let s = PatternLogScrubber::new(&[b"dmcp_SECRET", b""]);
        let text = b"a dmcp_SECRET b dmcp_SEC c dmcp_SECRET";
        for cut in 0..=text.len() {
            let mut c = s.open();
            let mut out = c.push(&text[..cut]);
            out.extend(c.push(&text[cut..]));
            out.extend(c.finish());
            assert_eq!(out, b"a [REDACTED] b dmcp_SEC c [REDACTED]", "cut {cut}");
        }
        let none = PatternLogScrubber::new(&[]);
        let mut c = none.open();
        assert_eq!(c.push(b"abc"), b"abc");
        assert!(c.finish().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn inspector_and_clock() {
        let clock = TokioClock::new(1_000);
        tokio::time::advance(std::time::Duration::from_millis(250)).await;
        assert_eq!(clock.now_ms(), 1_250);
        let insp = FakeProcessInspector::new("b").with_any_process();
        assert_eq!(insp.boot_id().await.unwrap(), "b");
        assert_eq!(
            insp.identity(7).await.unwrap().unwrap().start_time,
            "start-7"
        );
        insp.signal_group(7, Signal::Kill).await.unwrap();
        assert_eq!(insp.identity(7).await.unwrap(), None);
        assert_eq!(insp.signals()[0].pgid, 7);
        let id = BinaryIdentity {
            size: 1,
            mtime_ms: 2,
            sha256: [3; 32],
        };
        insp.set_binary(Path::new("/v/c"), id);
        assert_eq!(insp.binary_identity(Path::new("/v/c")).await.unwrap(), id);
        assert!(insp.binary_identity(Path::new("/v/x")).await.is_err());
    }
}
