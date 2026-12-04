//! Integration tier of daromadar-store-pg (spec 13 Tests, spec 11 §5): every test gets a database of its own on
//! the server named by `DAROMADAR_IT_PG_URL` (created and dropped through `DAROMADAR_IT_PG_ADMIN_URL` when it is set)
//! and skips cleanly when the variable is unset.
#![forbid(unsafe_code)]
// The harness API of spec 11 §5.4 is `pub` (copied between crates); a test crate exports nothing.
#![allow(unreachable_pub)]

#[cfg(test)]
#[path = "../support/mod.rs"]
mod support;

// `cfg(test)` makes the helpers test code for clippy's allow-*-in-tests (spec 11 §5.4).
#[cfg(test)]
mod bootstrap;
#[cfg(test)]
mod grants;
#[cfg(test)]
mod migrate;
#[cfg(test)]
mod probes;
#[cfg(test)]
mod snapshot;
