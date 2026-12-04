//! Red-team tests of spec 14 §10 whose code lives in this crate (spec 11 §5.1, §10): each test's
//! name starts with the lowercase SEC id, so `cargo xtask invariants` finds it and the selector
//! `test(/(^|::)redteam::/)` runs it.
//!
//! - [`tnt`]: SEC-TNT-01, a run's taint only grows (INV-10).
//! - [`net`]: SEC-NET-12, per-turn MCP tokens come from the injected entropy, 32 bytes (INV-15).

mod net;
mod tnt;
