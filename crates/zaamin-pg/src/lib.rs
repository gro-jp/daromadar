//! PostgreSQL journal store and LISTEN/NOTIFY wake signal for zaamin (spec 01 §10).
//!
//! - [`PgJournal`] implements [`zaamin_core::JournalStore`] in schema `zaamin`: fenced writes check the lease epoch
//!   and the database clock (`zaamin.now_ms()`) under the run row lock, so a stale worker never commits (G6).
//! - [`PgWakeSignal`] implements [`zaamin_core::WakeSignal`] with `LISTEN zaamin_wake` on a dedicated connection.
//! - [`migrate`] / [`check_schema`] own the schema's migrations and its `zaamin._migrations` table.
//!
//! Queries are runtime `sqlx::query` calls with binds (no compile-time macros). The app role needs only the DML
//! grants of spec 13 §4.3's generic rule; the owner role runs [`migrate`].
#![forbid(unsafe_code)]

mod error;
mod journal;
mod migrate;
mod rows;
mod tx;
mod wake;

pub use journal::PgJournal;
pub use migrate::{
    EXPECTED_VERSION, MIGRATIONS, MigrateError, Migration, MigrationReport, SchemaStatus,
    check_schema, migrate, migrate_with, plan,
};
pub use wake::{LISTENER_APPLICATION_NAME, PgWakeSignal, PgWakeSubscription};

/// The NOTIFY channel of wake hints.
pub const WAKE_CHANNEL: &str = tx::CHANNEL;

/// The README's examples, compiled (and, where they do not need a server, run) by `cargo test --doc`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
