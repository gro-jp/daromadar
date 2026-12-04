//! Red-team tests of spec 14 §10 whose engine part lives in zaamin-core (spec 11 §5.1, §10). Each test's
//! name starts with the lowercase SEC id, so `cargo xtask invariants` finds it and the selector
//! `test(/(^|::)redteam::/)` runs it.
//!
//! - [`apr`]: SEC-APR-02, a promise resolved before the workflow awaits it delivers one value; the first
//!   write wins (INV-08).
//! - [`eff`]: SEC-EFF-04, an at-most-once step replayed with a marker and no result is `StepIndeterminate`,
//!   and the zaamin part of SEC-EFF-05, a cancel during an at-most-once step (INV-09).

mod apr;
mod eff;
