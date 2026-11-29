//! Fixture for the slow-tier xtask test of the root `clippy.toml` (spec 11 §3.1 Exit, spec 00 §5).
//!
//! Each function calls one method that `clippy.toml` lists in `disallowed-methods`. `cargo clippy`
//! on this crate must reject all three with `clippy::disallowed_methods`; if it ever passes, the
//! determinism rule of CLAUDE.md §1.3 is no longer enforced by the compiler.
#![forbid(unsafe_code)]

use std::process::Command;
use std::time::SystemTime;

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
