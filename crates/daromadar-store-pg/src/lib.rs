//! PostgreSQL control-plane store for daromadar (schema daromadar).
//!
//! Spec 13 owns everything here. This crate currently holds the schema half (milestone M2, package `pg-schema`):
//! - the nine migrations of spec 13 §6, verbatim, and their own migrator ([`migrate`], [`check_schema`]; spec 13
//!   §3.1 to §3.3);
//! - the grant pass: `sql/grants.sql` ([`apply_grants`]) and the generic engine rule ([`apply_engine_grants`]),
//!   spec 13 §4.3;
//! - the bootstrap of roles and database, `sql/bootstrap.sql` ([`run_bootstrap`], [`render_bootstrap_script`]),
//!   spec 13 §4.2 and spec 10 §5.1;
//! - the exports the composition root uses instead of naming `sqlx` ([`PgPool`], [`PgConfig`], [`connect_pool`],
//!   [`OuterMigrationLock`]), spec 13 §3.3 and spec 00 §3.3.
//!
//! The store implementations (`PgControlStore`, `PgAuditLog` and the policy and provider stores) arrive with later
//! packages of the same milestone.
#![forbid(unsafe_code)]

mod bootstrap;
mod error;
mod exports;
mod grants;
mod migrate;

pub use bootstrap::{
    APP_ROLE, BOOTSTRAP_SQL, BootstrapStatements, OWNER_ROLE, quote_literal, render_bootstrap,
    render_bootstrap_script, run_bootstrap,
};
pub use error::MigrateError;
pub use exports::{OuterMigrationLock, PgConfig, PgPool, connect_pool};
pub use grants::{
    ENGINE_SCHEMAS, GRANTS_SQL, apply_engine_grants, apply_grants, render_engine_grants,
    render_grants, valid_identifier,
};
pub use migrate::{
    EXPECTED_VERSION, MIGRATIONS, Migration, MigrationReport, NO_TRANSACTION_HEADER, SchemaVersion,
    check_schema, checksum, has_no_transaction_header, migrate, migrate_with, parse_file_name,
    plan,
};
