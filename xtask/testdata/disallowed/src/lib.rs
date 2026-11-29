//! Fixture for the slow-tier xtask test of the root `clippy.toml` (spec 11 §3.1 Exit, spec 00 §5).
//!
//! Each function calls one method that `clippy.toml` lists in `disallowed-methods`. `cargo clippy`
//! on this crate must reject all seven with `clippy::disallowed_methods`, one error per call; if it
//! ever passes, the determinism rule of CLAUDE.md §1.3 is no longer enforced by the compiler.
//! `elapsed` reads the clock as surely as `now` does, and the working and temp directories come from
//! the environment. (The jiff entries join once a workspace member depends on jiff, so its crates are
//! in the workspace lockfile and this offline run can resolve them.)
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use uuid::Uuid;

/// Reads the wall clock directly instead of an injected `Clock`.
pub fn wall_clock() -> SystemTime {
    SystemTime::now()
}

/// Draws a random v4 id instead of using the injected `IdGen`.
pub fn random_id() -> Uuid {
    Uuid::new_v4()
}

/// Builds a process directly instead of going through the injected process spawner.
pub fn spawn_directly() -> Command {
    Command::new("true")
}

/// Reads the wall clock through `elapsed` instead of an injected `Clock`.
pub fn wall_ms() -> u128 {
    SystemTime::UNIX_EPOCH
        .elapsed()
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Reads the monotonic clock through `elapsed` instead of an injected `Clock`.
pub fn waited(start: Instant) -> Duration {
    start.elapsed()
}

/// Reads `TMPDIR` from the environment instead of the injected environment.
pub fn scratch() -> PathBuf {
    std::env::temp_dir()
}

/// Reads the process working directory instead of the injected environment.
pub fn here() -> std::io::Result<PathBuf> {
    std::env::current_dir()
}
