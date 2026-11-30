//! Integration tier of zaamin-pg (spec 01 §Tests, spec 11 §5): every test gets its own migrated database on the
//! server named by `ZAAMIN_IT_PG_URL` / `DAROMADAR_IT_PG_URL` and skips cleanly when neither is set.
#![forbid(unsafe_code)]
// The harness API of spec 11 §5.4 is `pub` (copied between crates); a test crate exports nothing.
#![allow(unreachable_pub)]

#[cfg(test)]
#[path = "../support/mod.rs"]
mod support;

// `cfg(test)` makes the helpers test code for clippy's allow-*-in-tests (spec 11 §5.4).
#[cfg(test)]
mod pg;
