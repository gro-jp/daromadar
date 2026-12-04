# The control-plane schema: migrations, roles and grants

This chapter explains how daromadar's own PostgreSQL schema, `daromadar`, is created and changed, who may do what
in it, and how to check a schema change. The code is in the crate
[`daromadar-store-pg`](../../crates/daromadar-store-pg/README.md); the rules are
[spec 13](../../specs/13-CONTROL-PLANE-SCHEMA.md) (§3 migrations, §4 roles and privileges, §6 the DDL) and
[spec 10 §5](../../specs/10-OPS-AND-DEPLOYMENT.md#5-postgresql-bootstrap-migrations-and-grants) (when the steps run).

> **Status:** the schema half of milestone M2 is built: the nine migrations, the migrator, the grant pass, the
> bootstrap and the schema snapshot. The `daromadar` commands that use them (`daromadar init --db-admin-url`,
> `daromadar db migrate`, `daromadar serve`) are planned (available from milestone M2).

## One schema per crate family

Each PostgreSQL adapter owns one schema and migrates only that one, with its own `<schema>._migrations` table:
`zaamin` (durable execution), `nuqta` (vectors), `silsila` (graph memory), `tijori` (vault) and `daromadar` (the
control plane: runs, turns, the call ledger, approvals, grants, budgets, provider state, notifications, the audit
chain, the telemetry outbox, memory notes and sandbox volume trust). No foreign key crosses a schema boundary.

The `daromadar` schema has 30 tables, created by nine migration files in
`crates/daromadar-store-pg/migrations/`. Each file is copied verbatim from spec 13 §6, and a unit test compares the
files with the spec text, so the two cannot drift apart. Every invariant the database can enforce on its own is
enforced there twice over: by CHECK constraints and by guard triggers that raise SQLSTATE 23514 (for example "a
run's taint only grows", "an ended attempt is final", "audit rows are append-only").

## Two roles

| role | may | used by |
|---|---|---|
| `daromadar_owner` | own the database and every schema in it; run migrations (DDL) | the migration pass |
| `daromadar_app` | DML only, exactly as `sql/grants.sql` lists | `daromadar serve` and every other command |

An administrator creates both roles and the database once (`sql/bootstrap.sql`, spec 13 §4.2). `daromadar init
--db-admin-url <url>` runs it for you (planned, available from milestone M2); the statements create a role or the
database only if it is missing, so a second run changes nothing. The admin URL must name a superuser (spec 10 §5.1):
before it sends the `CREATE ROLE … PASSWORD` statements, the bootstrap turns off the server settings that would write
them, passwords included, to the server log, and only a superuser may change those settings. Any other administrator
is refused with SQLSTATE 42501 before a password is sent. The app role gets an empty `search_path`, a
30-second statement timeout and a 60-second idle-in-transaction timeout in that database. Every statement daromadar
issues therefore names its schema (`daromadar.runs`).

## The migration pass

The pass runs as the owner (spec 10 §5.2), in this order, under one outer advisory lock:

1. migrate each engine schema in use (at M2 only `zaamin`);
2. migrate `daromadar` (`daromadar_store_pg::migrate`);
3. grant: the generic engine rule for each migrated engine schema (`apply_engine_grants`), then `sql/grants.sql`
   (`apply_grants`).

The migrator holds a second advisory lock of its own for schema `daromadar` while it works, so two passes never
interleave. It refuses a database that is ahead of the binary, whose applied files changed (their SHA-256 differs) or
that has a hole in its history. Each file runs in its own transaction; a failure rolls that file back and stops the
pass.

There are no default privileges. The grant pass is the only source of the app role's rights, and it runs after every
pass, also when no migration was pending. A table a new migration adds is therefore closed to the app role until the
grant pass names it, so a forgotten grant fails closed instead of opening an append-only table to updates.

`daromadar serve` checks the schema as the app role at start. A database behind the binary stops it with exit 78
and the hint "run `daromadar db migrate`" (unless `db.migrate_on_start = "auto"`); a database ahead of the binary
always stops it, because downgrades are not supported.

## Changing the schema

Migrations are forward-only and are never edited after they shipped. To change the schema:

1. Change spec 13 first (a new subsection with the new file's DDL, and the decision that explains it).
2. Add the next numbered file (`0010_<name>.sql`) and its `MIGRATIONS` entry; extend `sql/grants.sql` for any new
   table.
3. Regenerate the snapshot and read its diff:

```sh
cargo xtask schema-snapshot           # rewrites crates/daromadar-store-pg/testdata/schema.snapshot
cargo xtask schema-snapshot --check   # what `cargo xtask verify --full` runs
```

The snapshot is a plain-text dump of the migrated schema (tables, columns, constraints, indexes, triggers and
function sources). It makes every schema change visible as a diff in review. Both commands run the integration
test `migrate_from_empty_matches_snapshot` against `DAROMADAR_IT_PG_URL` (from the environment or `.config/it.env`)
with `DAROMADAR_IT_REQUIRED=1`. The test writes its dump to `target/tmp/schema.snapshot.actual` on every run; without
`--check` the command copies that file over the snapshot.

## Integration tests and the template database

The crate's integration tests need `DAROMADAR_IT_PG_URL` and the test roles that `cargo xtask it-setup` creates
([spec 11 §5.3, §5.4](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Every test gets a database of its own,
`it_daromadar_store_pg_<pid>_<n>`. Migrating each one would dominate the test time, so the harness migrates one
template database, `it_daromadar_store_pg_tmpl_<d>`, and clones the others from it. `<d>` is derived from the
migrations' names and checksums: worktrees with the same migrations share one template, and a changed migration
gets a new one. `cargo xtask it-clean` drops leftover test databases and templates that nobody uses.

The tests include the "probes as tests" of spec 13: PostgreSQL behaviour the schema relies on, re-checked on every
server of the CI matrix (PostgreSQL 16 and 18). For example, a run deleted by the app role cascades into `grants`
although that role may not delete grants, because referential actions run with the table owner's privileges.
