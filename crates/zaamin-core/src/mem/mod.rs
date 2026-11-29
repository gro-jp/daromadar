//! The in-memory reference store `MemJournal` and wake signal `MemWake` (spec 01 §13.1).
//!
//! `MemJournal` implements every [`JournalStore`](crate::JournalStore) method over one `std::sync::Mutex` held for
//! the whole operation, so each method is atomic like a transaction. Its injected [`Clock`](crate::Clock) is the
//! store clock (lease expiry, due-ness, deadlines) and its injected [`IdGen`](crate::IdGen) picks the run and
//! schedule ids the caller did not choose. It is the reference the PostgreSQL store must match: both apply the
//! pure decisions of [`crate::state`] and pass `assert_journal_contract!`. It is not durable.
//!
//! Both types live outside `testkit` (they contain no deterministic entropy, spec 01 §13.1).

mod journal;
mod state;
#[cfg(test)]
mod tests;
mod wake;

pub use journal::{MemJournal, MemWorkerRow};
pub use wake::{MemSubscription, MemWake};
