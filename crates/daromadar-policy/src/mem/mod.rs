//! In-memory implementations of the three policy stores (spec 07 §9.1, §11.5, §12.3).
//!
//! Always compiled (spec 00 §3.4): other crates' fast tests use them. Each store is a state struct
//! behind one `std::sync::Mutex` that is never held across an `.await`. The state structs
//! ([`MemGrantState`], [`MemBudgetState`], [`MemPolicyVersionState`]) are public so that spec 13's
//! `MemControlStore` can keep them under its own single lock and run the same rules in the same
//! critical section as its other writes (the spec 07 supertraits "delegating to spec 07's mem semantics",
//! spec 13 §12). Each state records its [`PolicyAuditFact`](crate::facts::PolicyAuditFact)s in the call
//! that changes it; `drain_facts` hands them over for conversion into audit events.

mod budget;
mod grants;
mod versions;

pub use budget::{MemBudgetState, MemBudgetStore};
pub use grants::{MemGrantState, MemGrantStore};
pub use versions::{MemPolicyVersionState, MemPolicyVersionStore};

use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::error::StoreError;

/// SQLSTATE of a `CHECK` constraint or guard-trigger violation, which the PostgreSQL stores report as
/// `StoreError::Backend`; the mem stores report the same code for the same rule (spec 13 §12 mapping).
const CHECK_VIOLATION: &str = "23514";
/// SQLSTATE of a unique violation (a second row with the same key).
const UNIQUE_VIOLATION: &str = "23505";
/// SQLSTATE of "program limit exceeded": a value too large for the canonical encoding (spec 00 §10.1).
const PROGRAM_LIMIT_EXCEEDED: &str = "54000";

/// A [`StoreError::Backend`] with the given SQLSTATE.
fn backend(sqlstate: &str) -> StoreError {
    StoreError::Backend {
        sqlstate: sqlstate.to_owned(),
    }
}

/// Locks a store mutex, recovering the data of a poisoned lock (a panicking test thread must not wedge
/// every later call; each state change is applied whole or not at all).
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
