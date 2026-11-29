//! Test support (feature `testkit`, spec 01 §13). Only dev-dependency edges enable the feature (spec 00 R8);
//! inside this crate it is also compiled for `cfg(test)`.
//!
//! - [`SimulatedClock`], [`SeqIdGen`], [`SeqEntropy`]: deterministic time, ids and entropy (spec 01 §13.1).
//! - [`ContractEnv`] and [`assert_journal_contract!`](crate::assert_journal_contract): the store contract of spec
//!   01 §13.2, run against [`MemEnv`] (`MemJournal`) here and against `PgJournal` in zaamin-pg's integration
//!   tests.
//! - [`FaultyStore`]: fault injection, a call log and a scheduling [`Gate`] around any store.
//! - [`sim`]: the crash/replay simulator of spec 01 §13.3 (several workers over one gated `MemJournal`).

mod clock;
pub mod contract;
mod faulty;
mod mem_env;
pub mod sim;
mod workflows;

pub use clock::{SeqEntropy, SeqIdGen, SimulatedClock};
pub use contract::{CONTRACT_START_MS, ContractEnv};
pub use faulty::{CallLog, CallRecord, FaultKind, FaultyStore, Gate};
pub use mem_env::MemEnv;
