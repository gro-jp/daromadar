//! Integration tier of nuqta-embed (spec 02 §Tests, spec 11 §5.3): the real, digest-pinned model files in the
//! directory named by `NUQTA_IT_MODELS_DIR` / `DAROMADAR_IT_MODELS_DIR` (`FsModelCache` layout, spec 02 §20.3). The
//! model tests skip cleanly when neither is set, fail when a set directory lacks a pinned file or holds one that
//! fails its pin, and never download or write. `cache` runs `FsModelCache` on a fresh directory under Cargo's
//! `CARGO_TARGET_TMPDIR` and needs no variable (like redb's temp-file tier, spec 11 §5.3).
#![forbid(unsafe_code)]
// The harness API of spec 11 §5.4 is `pub` (copied between crates); a test crate exports nothing.
#![allow(unreachable_pub)]

#[cfg(test)]
#[path = "../support/mod.rs"]
mod support;

// `cfg(test)` makes the helpers test code for clippy's allow-*-in-tests (spec 11 §5.4).
#[cfg(test)]
mod cache;
#[cfg(test)]
mod models;
