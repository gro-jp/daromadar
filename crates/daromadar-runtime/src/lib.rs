//! Agent runtime for daromadar: runs, turns, call ledger, approvals, context and the one tool dispatcher.
#![forbid(unsafe_code)]
//!
//! Spec 12 owns this crate; spec 13 §12 owns its store traits. What M2's first package builds is the interface
//! that every later runtime package works against:
//!
//! | module | contents |
//! |---|---|
//! | [`store`] | spec 13's `ControlStore` traits, records, inputs (with [`AttemptEnd`]), enums, [`StoreError`], [`Emit`], [`MemControlStore`] and its state layout, and the contract macro (feature `test-util`) |
//! | [`ledger`] | [`CallState`], [`DenySource`], [`RejectSource`], [`CallFailKind`], table 5.2 and [`can_transition`] (spec 12 §5) |
//! | [`crash`] | [`CrashPoint`], [`Crashed`], [`CrashPoints`], [`NoCrashPoints`] and the fast-tier fake (spec 12 §17.5) |
//! | [`ports`] | [`RunLifecycle`], [`CommitObserver`], [`ScratchSweeper`], [`AuditIntegrity`], [`VaultStatus`] (spec 12 §17) |
//! | [`config`] | [`RuntimeConfig`] (spec 12 §19) |
//! | [`error`] | [`RuntimeError`] (spec 12 §20) |
//!
//! [`StopFact`] and [`StopFacts`] are spec 05's, re-exported (spec 12 §4.1): the two sticky flags of an attempt that
//! `TurnStore::revoke_turn_token` ORs into `turns.stop_violation` and `turns.stop_refusal`.
//!
//! The crate does no network, process or file I/O (spec 12 §1); the daemon implements the ports.

#[macro_use]
mod macros;

pub mod config;
pub mod crash;
pub mod error;
pub mod ledger;
pub mod ports;
mod seams;
pub mod store;

pub use config::RuntimeConfig;
pub use crash::{CrashPoint, CrashPoints, Crashed, NoCrashPoints};
pub use daromadar_providers::{StopFact, StopFacts};
pub use error::{ParseEnumError, RuntimeError};
pub use ledger::{CallFailKind, CallState, DenySource, RejectSource, can_transition};
pub use ports::{
    AttemptRef, AuditIntegrity, CommitHint, CommitObserver, RunLifecycle, ScratchSweeper,
    SweepError, SweepReport, VaultStatus,
};
pub use store::{
    AttemptEnd, AttemptOutcome, AttemptState, ControlStore, Emit, FailKind, MemControlStore,
    PauseReason, RunStatus, StoreError, StoreResult, WaitRef,
};
