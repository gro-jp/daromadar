//! Shared vocabulary of the daromadar crates (spec 00 §2 row 17, §10, §11, §15).
//!
//! Every `daromadar-*` crate depends on this crate; the engines (`zaamin`, `nuqta`, `silsila`,
//! `tijori`) never do. It does no network, database, process or file I/O. The only code that
//! touches the operating system (wall clock, UUIDv7 generator, process environment) lives in
//! [`system`], which the daemon and the CLI wire in at their composition roots.
//!
//! What lives where:
//!
//! | module | contents |
//! |---|---|
//! | [`ids`] | id newtypes (`RunId`, `TurnId`, …), digest newtypes, [`RunAttemptRef`], [`define_id!`] |
//! | [`clock`] | [`Clock`], [`IdGen`], [`Entropy`], [`clock::V7IdGen`]; test doubles under `test-util` |
//! | [`canon`] | the `DRCN` v1 binary encoding that everything hashed, signed or MAC'd goes through |
//! | [`taint`] | [`TaintSet`] with its fixed bit values |
//! | [`trust`], [`trigger`], [`tool`], [`provider`] | [`TrustLevel`], [`TriggerOrigin`], [`ToolClass`], [`ProviderId`] |
//! | [`trace`] | [`TraceContext`] (W3C trace id, span id, sampled flag) |
//! | [`error`] | [`ErrorKind`], [`HasErrorKind`], [`error::ParseEnumError`] |
//! | [`paths`] | the one directory resolver, [`paths::resolve`] |
//! | [`config`] | duration and size value parsers for every config file |
//! | [`dispatch`] | the tool-dispatch vocabulary shared by MCP server, providers, tools and runtime |
//! | [`usage`] | normalised token usage of one turn attempt |
//! | [`netblocks`] | the built-in table of blocked address ranges |
//! | [`control_mac`] | the control-row MAC port [`control_mac::ControlMacKey`] |
//! | [`auth_mac`] | the authentication-row digests and the `auth_mac` input (spec 13 §6.11) |
//! | [`system`] | `SystemClock`, `UuidV7Gen`, `env::ProcessEnv` (the only OS seams) |
#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[macro_use]
mod macros;
mod hex;

pub mod auth_mac;
pub mod canon;
pub mod clock;
pub mod config;
pub mod control_mac;
pub mod dispatch;
pub mod error;
pub mod ids;
pub mod netblocks;
pub mod paths;
pub mod provider;
pub mod system;
pub mod taint;
pub mod tool;
pub mod trace;
pub mod trigger;
pub mod trust;
pub mod usage;

#[cfg(test)]
mod redteam;

pub use clock::{Clock, Entropy, EpochMs, IdGen};
#[cfg(any(test, feature = "test-util"))]
pub use clock::{SeededEntropy, SeededIdGen, SimulatedClock};
pub use error::{ErrorKind, HasErrorKind};
pub use ids::*;
pub use provider::ProviderId;
pub use taint::TaintSet;
pub use tool::ToolClass;
pub use trace::TraceContext;
pub use trigger::TriggerOrigin;
pub use trust::TrustLevel;
pub use usage::{RawUsage, Usage};

/// Re-exports used by the exported [`define_id!`] macro. Not part of the public API.
#[doc(hidden)]
pub mod __private {
    pub use serde;
    pub use uuid;
}

/// Runs the code blocks of `README.md` as doctests (`cargo test -p daromadar-types --doc`).
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
#[derive(Debug)]
pub struct ReadmeDoctests;
