//! Red-team rows of spec 14 in `daromadar-tools` (tier F; spec 11 §5.1 naming `sec_<area>_<nn>_<what>`):
//!
//! - SEC-DSP-01: a permit cannot be built outside the crate (compile-fail doctests in `src/redteam.rs`).
//! - SEC-DSP-02: executing with a permit for another digest is `PermitMismatch`; the handler is not entered.
//! - SEC-APR-07: no catalog tool resolves approvals or writes grants, policy, routing, skills or vault entries.

mod apr;
mod dsp;
