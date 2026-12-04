//! Red-team tests of spec 14 §10 whose code lives in this crate (spec 11 §5.1, §10): each test's name starts
//! with the lowercase SEC id, so `cargo xtask invariants` finds it and the selector `test(/(^|::)redteam::/)`
//! runs it.
//!
//! - [`net`]: SEC-NET-01 to SEC-NET-04 and SEC-NET-11, the MCP perimeter of INV-15.

mod net;
