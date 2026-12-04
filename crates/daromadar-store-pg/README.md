# daromadar-store-pg

Implements daromadar's storage traits (runs, turns, approvals, audit log, notes, grants, budgets, provider state,
telemetry outbox) on PostgreSQL in the `daromadar` schema, including its migrations. It is the only daromadar crate
that talks to the database directly: the daemon and the CLI reach PostgreSQL only through what this crate exports.

- **Status:** in progress (milestone M2, [spec 11 §3.4](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). The schema
  half works: the nine migrations, the migrator, the grant pass, the bootstrap of roles and database, and the
  connection exports. The store implementations (`PgControlStore`, `PgAuditLog`, the policy and provider stores)
  arrive with later packages of M2, and with them the mapping of database errors onto spec 13 §12's `StoreError`
  (constraint names, the retry on SQLSTATE `40001` and `40P01`, a lost connection as `Unavailable`): `StoreError`
  belongs to `daromadar-runtime`, which this crate does not depend on yet.
- **Defined by:** [spec 13](../../specs/13-CONTROL-PLANE-SCHEMA.md) (§3 migrations, §4 roles and privileges, §6 DDL);
  the migration pass that uses it is [spec 10 §5](../../specs/10-OPS-AND-DEPLOYMENT.md#5-postgresql-bootstrap-migrations-and-grants).
  Its place in the crate graph and the crates it may depend on are in
  [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 29).
- **Kind:** adapter (implements a core trait over one storage or network crate).
- **Requires:** PostgreSQL 16 or newer. **Licence:** MIT OR Apache-2.0. **MSRV:** Rust 1.94.
- **Dependencies:** `daromadar-types` (for SHA-256), `sqlx` 0.9 (runtime queries with binds, no compile-time query
  macros), `tokio` (`time`, for the poll of the outer migration lock), `thiserror`.

## What is in the crate today

| item | what it does | spec |
|---|---|---|
| `migrations/0001…0009_*.sql` | the 30 tables of the `daromadar` schema, their indexes, functions and guard triggers, copied verbatim from spec 13 §6.1 to §6.9 (a unit test compares each file with the spec text) | 13 §6 |
| `migrate`, `MIGRATIONS`, `EXPECTED_VERSION` | the migrator: one dedicated owner connection, the advisory lock `hashtextextended('daromadar._migrations', 0)`, one transaction per file, a row in `daromadar._migrations` per applied file | 13 §3.2, §3.3 |
| `migrate_with` (feature `test-util` only) | the migrator over an explicit list, so integration tests can play an older, newer or altered binary; shipped builds do not have it | 00 §3.4 |
| `check_schema`, `SchemaVersion::require_current` | the start-up check as the app role: the database version against the binary's; behind and ahead are `DatabaseBehind` and `DatabaseAhead` | 13 §3.4 |
| `apply_grants` (`sql/grants.sql`) | every privilege of `daromadar_app` in schema `daromadar` | 13 §4.3 |
| `apply_engine_grants` | the generic rule for an engine schema (`zaamin`, `nuqta`, `silsila`, `tijori`) | 13 §4.3 |
| `run_bootstrap`, `render_bootstrap_script` (`sql/bootstrap.sql`) | the two roles and the database, created once by an administrator; or the same as a `psql` script that reads the passwords from their files | 13 §4.2, 10 §5.1 |
| `PgPool`, `PgConfig`, `connect_pool`, `OuterMigrationLock` | what the composition root uses instead of naming `sqlx` | 13 §3.3, 00 §3.3 |

### The migrator

`migrate(&owner_pool)` takes one connection from the owner pool and holds the per-schema advisory lock for the whole
pass, so two migrators never interleave. It creates schema `daromadar` and `daromadar._migrations` when they are
missing, then refuses to touch a database that is ahead of the binary (`DatabaseAhead`), whose applied files changed
(`ChecksumMismatch`; the checksum is SHA-256 of the file with CRLF read as LF) or that has a hole in its history
(`Gap`). Each missing file runs in its own transaction with its `_migrations` row (`applied_at_ms` from the
database clock, `execution_ms`, `binary_version`); a failing file is rolled back and the pass stops, earlier files
stay. Running it twice applies nothing the second time. Its connection is closed afterwards and never returns to the
pool, so a dropped pass cannot leave the lock held. A file whose first line is `-- daromadar:no-transaction` runs
outside a transaction (for `CREATE INDEX CONCURRENTLY`; no v1 migration needs it). The per-schema lock nests inside
the outer lock that the daemon's migration pass takes first (spec 10 §5.2); the two keys differ, so they never
deadlock.

The migrations contain no `GRANT` or `REVOKE`. Privileges come only from the grant pass, which runs after every
migration pass: `apply_engine_grants` for each migrated engine schema, then `apply_grants`. There are no default
privileges, so a table that a later migration adds is closed to the app role until the next grant pass gives it
exactly what spec 13 §4.3 lists. Both functions check their names before substituting them (the role against
`^[a-z_][a-z0-9_]{0,62}$`, the schema against the four engine names) and run in one transaction each.

### Bootstrap and connections

`run_bootstrap(&admin, "daromadar", owner_password_file, app_password_file)` reads both passwords from their files,
creates `daromadar_owner` and `daromadar_app` only if they are missing, creates the database only if it is missing,
and then sets its ACL and the app role's settings (`search_path = ''`, `statement_timeout = '30s'`,
`idle_in_transaction_session_timeout = '60s'`) while connected to it. Re-running it changes nothing. The password
literals never reach a log: the connections that run the statements log no statement text on the client side, the
rendered statements are never printed, and every error carries a SQLSTATE only. On the server side, the admin
session first turns off every setting that would write its statement text to the server log (`log_statement`,
`log_min_error_statement` for a failing statement, the duration and sampling logs). Only a superuser may change
those settings, and spec 10 §5.1 runs the bootstrap as one; any other administrator gets `Sql` with SQLSTATE `42501`
before a password is sent. `render_bootstrap_script` prints the same statements as a `psql` script that reads the
two password files itself, so it holds no password.

`connect_pool(&PgConfig)` opens the one pool the daemon shares with every PostgreSQL adapter, and opens one connection
of it at once, so a wrong setting fails there. The password is read from `PgConfig.password_file` at connect time;
no password is ever put on a command line. A `PgConfig.url` that carries a password (`user:password@`, or a
`password` parameter) is refused as `Unavailable`, and `PgConfig`'s `Debug` output shows such a URL as
`<redacted: carries a password>`.
`OuterMigrationLock::acquire` takes the outer lock of spec 10 §5.2 on a connection of its own: it polls every 500 ms
for up to 60 s (`LockTimeout` after that); dropping the lock closes the connection, which releases it.

Errors are `MigrateError` (spec 13 §3.3). Settings that cannot be used (an unparsable URL, a URL with a password,
an unknown `sslmode`, an unreadable or empty password file) are reported as `Unavailable`, and a name that fails its check as `Sql` with
SQLSTATE `42602` (role or database) or `3F000` (engine schema), without touching the database.

## Schema snapshot

`testdata/schema.snapshot` is a text dump of the freshly migrated schema: every table with its columns, constraints,
indexes and triggers, then every function with its source. It exists for review: a change to the schema shows up as
a diff of this file in the pull request.

```sh
cargo xtask schema-snapshot --check   # fails when the migrations and the snapshot differ
cargo xtask schema-snapshot           # rewrites the snapshot from a freshly migrated database
```

Both run the integration test `migrate_from_empty_matches_snapshot` against `DAROMADAR_IT_PG_URL` (from the
environment or `.config/it.env`). The test always writes its dump to `target/tmp/schema.snapshot.actual` before it
compares; the command without `--check` copies that file over the snapshot. The dump uses forms that read the same on
PostgreSQL 16 and 18 (NOT NULL as a column attribute, functions from their source text).

## Working on this crate

Read [spec 13](../../specs/13-CONTROL-PLANE-SCHEMA.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and
[CONTRIBUTING.md](../../CONTRIBUTING.md).

- **Fast tier:** unit tests next to the code in `src/`, `cargo nextest run -p daromadar-store-pg --lib`. They need no
  database: file names, numbering, checksums, the `no-transaction` header, name checks, the bootstrap goldens under
  `testdata/bootstrap/`, and that every SQL file equals its spec 13 block.
- **Integration tier:** `tests/integration/` (`migrate`, `grants`, `bootstrap`, `probes`, `snapshot`), run with
  `cargo nextest run -p daromadar-store-pg --all-features --profile integration --test integration`
  (`--all-features` turns on `test-util`, which the tests need for `migrate_with`). It needs `DAROMADAR_IT_PG_URL` and
  the roles of `cargo xtask it-setup`; databases are created and dropped through `DAROMADAR_IT_PG_ADMIN_URL` (default:
  `DAROMADAR_IT_PG_URL`), which must be a superuser: the bootstrap tests run `run_bootstrap` with it, and one of them
  creates and drops a role `it_daromadar_store_pg_nosuper_<pid>` of its own.
- **Template database:** to save migration time, the harness in `tests/support/mod.rs` clones each test database from
  `it_daromadar_store_pg_tmpl_<d>`, where `<d>` is the first 16 hex digits of a SHA-256 over the migrations' names
  and checksums. It builds the template on first use; worktrees with the same migrations share it, and a changed
  migration gets a new one. `cargo xtask it-clean` drops leftover test databases and templates.
- A changed migration is never edited after it shipped: add a new numbered file, change spec 13 first, then
  regenerate the snapshot.
