# 13 — Control-Plane Schema

This spec owns every object in the PostgreSQL schema `daromadar`: the migration files and migrator, the two database
roles and their privileges, the full DDL of the 26 tables listed in the design brief §4b plus four tables added here,
the indexes behind every hot query, the concurrency rules, the retention rules, and the `ControlStore` trait (defined
in `daromadar-runtime`, implemented by `MemControlStore` and by `PgControlStore` in `daromadar-store-pg`). Other specs
define the meaning of runs, turns, calls, approvals, policy, providers, memory and audit; this spec fixes how that
state is stored and changed atomically.

## 1. Scope and ownership

| owner | objects |
|---|---|
| this spec (13) | schema `daromadar`, `daromadar._migrations`, all `daromadar.*` tables, functions, triggers, indexes, `grants.sql`, `bootstrap.sql`, `ControlStore` trait + its mapping to SQL, column names |
| spec 01 | schema `zaamin` (runs, steps, promises, timers, locks, lock_waiters, schedules, workers) |
| spec 02 | schema `nuqta` (collections, points, snapshots) |
| spec 03 | schema `silsila` (namespaces, nodes, fact_versions, predicates, revisions) |
| spec 04 | schema `tijori` (vaults, key_slots, secret_heads, secret_versions, checkpoints) |
| spec 04 | `derive_subkey` / `HostKeyLabel` used for the control-row MAC key (§6.10) |
| spec 05 | meaning of provider profiles, certification, terms acknowledgement, provider status (`ProviderStateStore`) |
| spec 06 | meaning of sandbox volume trust (`SandboxTrustStore`), workspace-connection taint |
| spec 07 | meaning of verdicts, obligations, grants (`GrantStore`), budgets (`BudgetStore`), policy versions (`PolicyVersionStore`), approval kinds and expiry |
| spec 08 | audit event model and `event_type` registry (`NewAuditEvent`), canonical encoding, hash formula, checkpoints, purge, outbox consumer semantics, delivered-row retention and dead-letter limit |
| spec 09 | console/API auth semantics, SSE wire format, CLI commands that call the store |
| spec 10 | `daromadar.toml` layout (`[db]`, `[retention]`), bootstrap command, outer migration lock, backups |
| spec 12 | run/turn/attempt workflow, call-ledger semantics, transcript kinds, receipts, schedules workflow, questions |
| spec 15 | memory semantics: notes, quarantine, lexical documents, index generations and jobs |

Rules:
- No foreign key crosses a schema boundary. daromadar refers to engine objects by id value or name only (§10).
- PostgreSQL ≥ 16 is required (brief §3); 18 is the recommended server [research: clickstack Q6b].
- All SQL in `daromadar-store-pg` is runtime `sqlx::query` with binds; no compile-time query macros (brief §3).
- Every statement schema-qualifies its objects (`daromadar.runs`); the app role's `search_path` is empty (§4).
- Where a semantic owner and this spec disagree on a state list, the semantic owner wins and this spec's CHECK list
  is changed by a migration; the drift test (§Tests) compares every CHECK list with the owning Rust enum.

## 2. Column conventions

| kind | SQL type | Rust type | rule |
|---|---|---|---|
| id | `uuid` | newtype over `uuid::Uuid` (UUIDv7 from the injected `IdGen`) | no DB defaults for ids |
| timestamp | `bigint`, suffix `_ms` | `EpochMs(i64)` | ms since Unix epoch |
| duration | `bigint`, suffix `_ms` | `u64` | |
| digest | `bytea` + `CHECK (octet_length(x) = 32)` | `[u8; 32]` | SHA-256 |
| enum | `text` + `CHECK (x IN (...))` | Rust enum with `as_str()` / `FromStr` | snake_case strings; a fast-tier test (§Tests) asserts each CHECK list equals the Rust enum's string list |
| bit set | `integer` + `CHECK (x BETWEEN 0 AND 65535)` | `TaintSet(u16)` | bit values defined in `daromadar-types` (spec 00): `WEB = 1`, `BROWSER = 2`, `HTTP = 4`, `UNTRUSTED_MEMORY = 8`, `FILE_FROM_NETWORK = 16` |
| JSON | `jsonb` | `serde_json::Value` or a typed struct | never hashed directly (brief §3) |
| calendar day | `text` `^\d{4}-\d{2}-\d{2}$` | `String` from `jiff` | sqlx has no jiff feature [research: deps Q1-sqlx], so no SQL `date` columns |
| trace ids | `text` `^[0-9a-f]{32}$` / `^[0-9a-f]{16}$` | `TraceContext` fields | |

Regex CHECKs. No CHECK regex uses a repetition bound above 255 (PostgreSQL's RE_DUPMAX). A longer limit is written
as `+`/`*` plus a separate `length(...)` predicate. PostgreSQL compiles a CHECK pattern only when it evaluates it, so
a bound above 255 passes `CREATE TABLE` and then fails every non-NULL insert with SQLSTATE 2201B (invalid regular
expression) instead of 23514; the fast-tier test `check_regex_bounds_within_re_dupmax` enforces this rule.

Tenancy: every tenant-owned table carries `workspace_id uuid NOT NULL`. Each referenced table declares
`UNIQUE (workspace_id, <id>)` and children reference it with a composite foreign key that includes `workspace_id`, so a
row can never point at another workspace's row [consult: codex Part 1, 03 Major] [consult: codex Part 1, 09 Major].
Three tables are installation-wide and carry no `workspace_id`: `policy_versions` (spec 07: one policy for every
workspace of the daemon), `provider_profiles` and `provider_status` (spec 05: one profile per vendor per installation,
`<data>/providers/<name>/`). Row-level security is not used in v1 (one owner per database); the store's read methods
take `WorkspaceId` and filter by it.

Clocks. `daromadar.db_now_ms()` (§6.1) is the store clock. The PostgreSQL adapter uses it, and `MemControlStore`
uses its injected `Clock` in the same places, for:
- lease and claim comparisons (outbox, index jobs) and backoff;
- per-turn MCP token expiry (`turns.mcp_token_expires_at_ms`, written as `db_now + ttl` inside `begin_turn` and
  compared with `db_now` in `turn_by_mcp_token`);
- approval and question deadlines (`approvals.deadline_ms`, `notifications.deadline_ms`, written as `db_now + ttl`
  inside the creating method and compared with `db_now` in `decide_approval`, `settle_approval`, `answer_question`
  and `settle_question`), matching spec 01's store-clock promise deadlines and spec 12 D-11;
- audit `recorded_at_ms` (spec 08 §6.1).
Other domain timestamps (`created_at_ms`, `finished_at_ms`, …) come from the `now` argument of the injected `Clock`,
so the contract tests run identically against `MemControlStore` (brief §3). In particular a decided approval's
`settled_at_ms` is `DecideApproval.now`, never the store clock: it is field 11 of the §6.10 approval-decision
digest that the runtime MACs before calling the store.

## 3. Migrations

### 3.1 Layout

```
crates/daromadar-store-pg/
  migrations/
    0001_tenancy.sql
    0002_policy_providers_skills.sql
    0003_runs_turns_messages.sql
    0004_call_ledger.sql
    0005_schedules_notifications.sql
    0006_audit.sql
    0007_telemetry_outbox.sql
    0008_memory.sql
    0009_sandbox_volumes.sql
  sql/
    bootstrap.sql        -- roles + database; run once by an administrator, not a migration
    grants.sql           -- privileges; re-applied after every migrate, idempotent
  src/migrate.rs
  testdata/schema.snapshot
```

File name regex `^(\d{4})_([a-z0-9_]+)\.sql$`; versions start at 1 and are contiguous. A file whose first line is
`-- daromadar:no-transaction` runs outside a transaction (needed only for future `CREATE INDEX CONCURRENTLY`; none in
v1). Migrations are forward-only. A destructive change is done in two releases (add new → backfill → switch readers →
drop old). There are no down migrations; rollback is restore from backup (spec 10).

### 3.2 Migration table

Created by the migrator before applying `0001` (it is not itself a numbered migration):

```sql
CREATE SCHEMA IF NOT EXISTS daromadar;
CREATE TABLE IF NOT EXISTS daromadar._migrations (
    version        integer PRIMARY KEY CHECK (version >= 1),
    name           text    NOT NULL,
    checksum       bytea   NOT NULL CHECK (octet_length(checksum) = 32),  -- SHA-256 of file bytes, CRLF -> LF
    applied_at_ms  bigint  NOT NULL,
    execution_ms   bigint  NOT NULL CHECK (execution_ms >= 0),
    binary_version text    NOT NULL                                       -- CARGO_PKG_VERSION of daromadar-store-pg
);
```

### 3.3 Migrator

```rust
// daromadar-store-pg/src/migrate.rs
pub struct Migration { pub version: i32, pub name: &'static str, pub sql: &'static str, pub no_transaction: bool }
pub static MIGRATIONS: &[Migration];          // built from include_str! of each file, in order
pub const EXPECTED_VERSION: i32 = 9;

pub async fn migrate(owner: &PgPool) -> Result<MigrationReport, MigrateError>;
pub async fn apply_grants(owner: &PgPool, app_role: &str) -> Result<(), MigrateError>;
pub async fn check_schema(app: &PgPool) -> Result<SchemaVersion, MigrateError>;

pub struct MigrationReport { pub applied: Vec<i32>, pub already: Vec<i32> }
/// Named `SchemaVersion`, so it never clashes with the per-schema `SchemaStatus` of spec 10 §5.4.
pub struct SchemaVersion { pub db_version: i32, pub expected: i32 }

#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
    #[error("migration {version} checksum differs from the applied one")] ChecksumMismatch { version: i32 },
    #[error("database schema {db} is newer than this binary ({binary})")] DatabaseAhead { db: i32, binary: i32 },
    #[error("database schema {db} is older than this binary ({binary}); run `daromadar db migrate`")] DatabaseBehind { db: i32, binary: i32 },
    #[error("applied migrations are not contiguous: missing {missing}")] Gap { missing: i32 },
    #[error("migration {version} failed: SQLSTATE {sqlstate}")] Sql { version: i32, sqlstate: String },
    #[error("migration lock not acquired within 60 s")] LockTimeout,       // OuterMigrationLock::acquire only
    #[error("database unavailable")] Unavailable,
}
```

Exports for the composition root. `daromadar-daemon` and `daromadar-cli` never name `sqlx` (spec 00 §3.3: the
cargo-deny wrapper list of `sqlx` holds the adapters only). This crate therefore exports everything they need to
reach PostgreSQL, from `src/exports.rs`, re-exported at the crate root:

```rust
pub use sqlx::PgPool;                        // the one pool type; the daemon passes clones to every pg adapter
pub struct PgConfig {                        // built by the daemon from spec 10 §9.2's `[db]` keys
    pub url: String,                         // `db.url` or `db.owner_url`; never carries a password
    pub password_file: Option<PathBuf>,      // `db.password_file` or `db.owner_password_file`, read at connect time
    pub sslmode: String,
    pub pool_max: u32,
    pub pool_min: u32,
    pub connect_timeout_ms: u64,
}
pub async fn connect_pool(cfg: &PgConfig) -> Result<PgPool, MigrateError>;
/// Spec 10 §5.2 step 1: the outer advisory lock, on its own owner connection (never taken from a pool) and polled
/// as that step says. Dropping it closes the connection, which releases the lock.
pub struct OuterMigrationLock { /* one dedicated connection */ }
impl OuterMigrationLock {
    pub async fn acquire(owner: &PgConfig, key: i64) -> Result<OuterMigrationLock, MigrateError>;
    pub async fn release(self) -> Result<(), MigrateError>;
}
/// §4.2: renders `sql/bootstrap.sql` for `db_name` and runs it as the administrator (`init --db-admin-url`). The two
/// passwords are read from the files that spec 10 §6 step 4 writes first (`secrets/pg-owner.pass`, `pg-app.pass`).
pub async fn run_bootstrap(admin: &PgConfig, db_name: &str, owner_password_file: &Path, app_password_file: &Path)
    -> Result<(), MigrateError>;
/// §4.3's generic engine rule for one engine schema (`zaamin`, `nuqta`, `silsila`, `tijori`); §3.4 step 6.
pub async fn apply_engine_grants(owner: &PgPool, schema: &str, app_role: &str) -> Result<(), MigrateError>;
```

A password is read from its file and handed to the connection options. It never appears in a URL, argv, a log line
or an error (spec 14 INV-02, spec 00 §11.3). The engine migrators (`zaamin_pg::migrate` and the others) take
`&sqlx::PgPool`, which is the same type as this crate's `PgPool`, so the daemon calls them with this crate's pool
without naming `sqlx`. `schema` in `apply_engine_grants` is checked against the four engine names and `app_role`
against the role regex below before either is substituted.

Algorithm of `migrate` (one dedicated connection from the owner pool):
1. `SELECT pg_advisory_lock(hashtextextended('daromadar._migrations', 0))` — serialises concurrent migrators of this
   schema.
2. Create schema + `_migrations` if absent (§3.2).
3. Read applied rows. Any applied version > `EXPECTED_VERSION` → `DatabaseAhead`. Any applied checksum ≠ embedded
   checksum → `ChecksumMismatch`. Non-contiguous applied set → `Gap`.
4. For each embedded migration not applied, in order: `BEGIN` → execute the file → insert the `_migrations` row with
   `applied_at_ms = daromadar.db_now_ms()` (for `0001`, the inline expression of §6.1) → `COMMIT`. A failure rolls
   back that file and stops (earlier files stay committed).
5. `pg_advisory_unlock(...)`.

Executing a multi-statement file uses `sqlx::raw_sql` inside the transaction. **Probe:** `sqlx::raw_sql` in sqlx 0.9
executes a multi-statement script within an open transaction; fallback is splitting on a `-- daromadar:stmt` marker.

`apply_grants` executes `sql/grants.sql` with the role name substituted (validated against `^[a-z_][a-z0-9_]{0,62}$`
before substitution, then quoted with `quote_ident` semantics). It runs after every `migrate`.

### 3.4 Engine schemas and the orchestrator

Each engine adapter migrates only its own schema with its own `<schema>._migrations` table and its own advisory-lock
key `hashtextextended('<schema>._migrations', 0)` (brief §3). The orchestrator (`daromadar-daemon::migrate`, used by
`daromadar db migrate`, `daromadar init` and `serve` with `db.migrate_on_start = "auto"`) connects with `db.owner_url`
and runs, in this fixed order, stopping at the first error:

| order | step | condition |
|---|---|---|
| 0 | take spec 10's outer advisory lock (one fixed key for the whole orchestration); the per-schema locks of steps 1–5 nest inside it | always |
| 1 | `zaamin_pg::migrate` (spec 01) | always |
| 2 | `nuqta_pg::migrate` (spec 02 §17) | vector point log backend is `pg` |
| 3 | `silsila_pg::migrate` (spec 03 §9.2) | graph backend is `pg` |
| 4 | `PgVaultStore::migrate` (spec 04 §15) | vault backend is `pg` |
| 5 | `daromadar_store_pg::migrate` | always |
| 6 | grants for `daromadar_app`: for each migrated engine schema (`zaamin` always; `nuqta`, `silsila`, `tijori` when migrated in steps 2–4) the generic engine rule of §4.3; then `daromadar_store_pg::apply_grants` (`grants.sql`). No engine defines a grant routine that daromadar calls (resolution A14): zaamin-pg, nuqta-pg and silsila-pg define none; tijori defines none for the host either, so the §4.3 rule applies to schema `tijori` (spec 04 §15; its `PgVaultStore::grant_app` exists only for standalone deployments and is not called here) | always |
| 7 | release the outer lock | always |

Because no FK crosses schemas, the order only makes runs reproducible; any order would produce the same schemas.
Privileges come only from step 6. No `ALTER DEFAULT PRIVILEGES` is used, because a default grant of
`INSERT, UPDATE, DELETE` would undercut the append-only audit grants of §4.3 for tables created by later migrations.

Startup (`daromadar serve`, app role): `check_schema` on every schema it uses (`zaamin_pg::check_schema`,
`nuqta_pg::check_schema`, `silsila_pg::check_schema` and this crate's, each compared with that crate's
`EXPECTED_VERSION`).
- `db_version > expected` → `DatabaseAhead` (spec 10 reports it as `SchemaTooNew`), exit 78 (downgrades are not
  supported; spec 10 §7.3; exit codes: spec 09 §9.2).
- `db_version < expected` and `db.migrate_on_start = "check"` (the default) → `DatabaseBehind`, exit 78 with the
  message ``run `daromadar db migrate` ``. `serve` never runs owner-role DDL in this mode.
- `db_version < expected` and `db.migrate_on_start = "auto"` (opt-in) → run the orchestrator with `db.owner_url`
  (spec 10 takes its pre-migration dump first when `backup.pre_migration` is set), then continue.
The key, its values and its default (`"check"`) are owned by spec 10 §9.2.

## 4. Roles and privileges

### 4.1 Roles

| role | login | owns | used by |
|---|---|---|---|
| `daromadar_owner` | yes | the database, schemas `zaamin`, `nuqta`, `silsila`, `tijori`, `daromadar` and every object in them | the orchestrator (§3.4), `daromadar db migrate`, ops (spec 10) |
| `daromadar_app` | yes | nothing | `daromadar serve` and every other CLI command (DML only) [consult: codex Part 1, 10 Major] |

### 4.2 `sql/bootstrap.sql` (administrator, once)

Passwords are generated and stored as defined in spec 10; the statements below are issued by
`daromadar init --db-admin-url …`, or printed by `daromadar db bootstrap-sql` for the user to run (spec 10 §5), with
the passwords inserted as quoted literals.

The `bootstrap.sql` renderer takes the database name as a parameter, `daromadar` by default (validated against
`^[a-z_][a-z0-9_]{0,62}$` and quoted like the role name of §3.3). `daromadar restore` (spec 10 §10.3) renders the
`CREATE DATABASE … OWNER daromadar_owner`, `REVOKE ALL ON DATABASE`, `GRANT CONNECT ON DATABASE` and the three
`ALTER ROLE daromadar_app IN DATABASE <name> SET …` statements for its staging database `daromadar_restore_<ts>`, so
the backup is restored and migrated there before the live database is touched. The two `CREATE ROLE` statements are
issued only when the roles are missing (`SELECT 1 FROM pg_roles WHERE rolname = …`). Per-database ACLs and the
per-database role settings stay attached to the database through the later `ALTER DATABASE … RENAME` (spec 10
§10.3), so the renamed staging database needs no second grant pass. Shown with the default name:

```sql
CREATE ROLE daromadar_owner LOGIN PASSWORD '<generated>';
CREATE ROLE daromadar_app   LOGIN PASSWORD '<generated>';
CREATE DATABASE daromadar OWNER daromadar_owner;
-- connected to database daromadar:
REVOKE ALL ON DATABASE daromadar FROM PUBLIC;
GRANT CONNECT ON DATABASE daromadar TO daromadar_app;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
ALTER ROLE daromadar_app IN DATABASE daromadar SET search_path = '';
ALTER ROLE daromadar_app IN DATABASE daromadar SET statement_timeout = '30s';
ALTER ROLE daromadar_app IN DATABASE daromadar SET idle_in_transaction_session_timeout = '60s';
```

### 4.3 `sql/grants.sql` (owner, after every migrate)

```sql
REVOKE ALL ON SCHEMA daromadar FROM PUBLIC;
GRANT USAGE ON SCHEMA daromadar TO :app;
REVOKE ALL ON ALL TABLES IN SCHEMA daromadar FROM :app;
REVOKE ALL ON ALL SEQUENCES IN SCHEMA daromadar FROM :app;
GRANT USAGE ON ALL SEQUENCES IN SCHEMA daromadar TO :app;         -- identity column of telemetry_outbox
GRANT EXECUTE ON FUNCTION daromadar.db_now_ms() TO :app;

GRANT SELECT ON daromadar._migrations TO :app;

GRANT SELECT, INSERT, UPDATE, DELETE ON
    daromadar.console_credentials, daromadar.console_sessions, daromadar.provider_profiles,
    daromadar.provider_status, daromadar.runs, daromadar.turns, daromadar.messages, daromadar.artifacts,
    daromadar.tool_calls, daromadar.approvals, daromadar.budget_reservations, daromadar.notifications,
    daromadar.telemetry_outbox, daromadar.memory_lexical_docs, daromadar.memory_index_jobs,
    daromadar.sandbox_volumes
TO :app;

GRANT SELECT, INSERT, UPDATE ON daromadar.api_tokens, daromadar.skills, daromadar.schedules,
    daromadar.schedule_ticks, daromadar.memory_index_generations TO :app;
GRANT DELETE ON daromadar.schedule_ticks TO :app;                -- §11 GC of settled ticks

GRANT SELECT, INSERT ON daromadar.workspaces, daromadar.actors, daromadar.policy_versions,
    daromadar.grants, daromadar.audit_chains, daromadar.audit_events, daromadar.audit_payloads,
    daromadar.audit_checkpoints, daromadar.memory_notes TO :app;
GRANT UPDATE (display_name, time_zone, archived_at_ms)            ON daromadar.workspaces      TO :app;
GRANT UPDATE (display_name, disabled_at_ms)                       ON daromadar.actors          TO :app;
GRANT UPDATE (active, activated_at_ms, deactivated_at_ms, control_mac)   -- control_mac: remac_rows only (§6.10)
                                                                   ON daromadar.policy_versions TO :app;
GRANT UPDATE (uses_remaining, last_used_at_ms, consumed_by_call_id, revoked_at_ms, revoked_by_actor_id, revoke_reason,
              control_mac)                                         ON daromadar.grants          TO :app;
GRANT UPDATE (head_seq, head_hash, head_recorded_at_ms, last_checkpoint_no, last_checkpoint_seq, last_checkpoint_at_ms)
                                                                   ON daromadar.audit_chains    TO :app;
GRANT UPDATE (payload, purged_at_ms, purge_seq, purge_reason, purged_by_actor_id)
                                                                   ON daromadar.audit_payloads  TO :app;
GRANT UPDATE (public_key, key_id, signed_at_ms, signature, exported_at_ms)
                                                                   ON daromadar.audit_checkpoints TO :app;
GRANT UPDATE (status, status_changed_at_ms, status_changed_by_actor_id, tx_to_ms, title, body, tags, provenance,
              purged_at_ms, purge_audit_event_id)                 ON daromadar.memory_notes    TO :app;
```

`:app` is the substituted role name. The app role has no `DELETE` on any audit table, `audit_events` is insert-only,
payload purge and deferred checkpoint signing are column-restricted `UPDATE`s whose content the guard triggers limit
further (§6.6). The app role cannot change an actor's `role`. A compromised daemon can still append false events; the
chain is tamper-evident against an attacker who cannot also rewrite the external checkpoint (brief §0.6, §10).

Run-scoped grants, approvals and other run children are removed only by `ON DELETE CASCADE` from `runs`.
**Probe:** PostgreSQL performs referential actions with the privileges of the table owner, so the cascade works
although `daromadar_app` has no `DELETE` on `grants`, and the `SET NULL (column)` actions work without column `UPDATE`
grants; if the probe fails, add the missing privilege and keep the invariant in code. **Probe:** whether inserting into
a table with a `GENERATED ALWAYS AS IDENTITY` column needs `USAGE` on the identity sequence; the sequence grant above
is kept either way.

Engine schemas (generic engine rule, resolution A14). Engine adapters ship no grant routine and their migrations
contain no `GRANT`/`REVOKE`; step 6 of §3.4 applies these four statements as owner to each engine schema `s` in use
(`zaamin` always; `nuqta`, `silsila`, `tijori` when their backend is `pg`), after every migration pass, so objects
created by later migrations get their grants on the next pass:

```sql
GRANT USAGE ON SCHEMA s TO :app;
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA s TO :app;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA s TO :app;
REVOKE INSERT, UPDATE, DELETE ON s._migrations FROM :app;
```

Engine specs 01–04 reference this rule; an engine that needs another privilege shape changes this section first.
Append-only properties of engine tables are enforced by their own triggers, not by these grants.

## 5. Table inventory

30 tables: the 26 of brief §4b plus `memory_lexical_docs`, `memory_index_generations` (spec 15 D2),
`sandbox_volumes` (spec 06 volume trust) and `schedule_ticks` (serialised tick admission, §6.5).

| table | purpose | main writer | retention (§11) |
|---|---|---|---|
| `workspaces` | tenant root; one per owner in v1 | bootstrap | never deleted |
| `actors` | owner + daemon actor per workspace (roles admin/operator/viewer reserved) | bootstrap, console | never deleted |
| `console_credentials` | Argon2id password hash per human actor, with `auth_mac` (§6.11) | console | while actor exists |
| `console_sessions` | console cookie sessions (hashes only; CSRF tokens are derived, spec 09), with `auth_mac` | console | expired/revoked: 30 d |
| `api_tokens` | `/api/v1` bearer tokens incl. the `local-api.token` CLI token (hashes only), with `auth_mac` | console, CLI | kept |
| `policy_versions` | every loaded policy (spec 07): source, compiled Cedar, hash, active flag; installation-wide | policy | kept |
| `provider_profiles` | per vendor per installation: profile dir, auth mode, certification, terms acknowledgement, self-test | providers | kept |
| `provider_status` | quota / rate-limit / health state per provider and quota window (spec 05 §10) | providers, router | upsert, no history |
| `skills` | installed skill versions with digest, manifest, body, trust, approval | runtime | kept |
| `runs` | one row per agent run (tribunal reviews write no `runs` or `turns` rows, spec 12 §9.5 / D-10); `run_id` = zaamin run id | runtime | optional GC of terminal runs |
| `turns` | one row per turn ATTEMPT, unique (run_id, turn_no, attempt); state, pause reason, usage, MCP token hash | runtime, providers | with run |
| `messages` | transcript events per run (spec 12 kinds), gapless `seq` (SSE resume) | runtime | with run |
| `tool_calls` | the call ledger (spec 12 §5), one row per requested call | dispatcher, workflow, recovery | with run |
| `approvals` | human decision requests of kind `tool`, `egress` or `budget` (spec 07 §13.1) | dispatcher, egress, console | with run |
| `grants` | once / run / permanent discharges of obligations (spec 07 §11) | console via runtime | permanent: kept; others with run |
| `budget_reservations` | per-attempt token reservations (spec 07 §12.3) | policy, runtime | closed: 90 d |
| `schedules` | cron, one-shot and followup schedules (spec 12 §15) | runtime | kept (cancelled flag) |
| `schedule_ticks` | one admission record per (schedule, tick): pending / started / skipped (§6.5) | runtime (`enqueue_tick` inserts, `admit_tick` settles) | settled: 30 d |
| `artifacts` | large results / files in `<data>/artifacts/` | tools | expiry per row; with run |
| `notifications` | console/CLI notifications and `ask_user` questions, with trust label | runtime | read/dismissed: 90 d |
| `audit_chains` | chain head per workspace | store | never |
| `audit_events` | hash-chained events | store | never |
| `audit_payloads` | JSONB payloads, redactable by purge | store | row never deleted |
| `audit_checkpoints` | DB copy of checkpoints, signed now or later (trusted copy is in `<data>/checkpoints/`) | audit | never |
| `telemetry_outbox` | rows for the typed ClickHouse tables, one consumer | store | spec 08 §18 |
| `memory_notes` | notes, entity summaries and forget proposals, revisioned (spec 15) | memory | never deleted (purge blanks content) |
| `memory_lexical_docs` | pre-analysed lexical documents per index generation (spec 15 §12.4) | memory indexer | with generation |
| `memory_index_generations` | index generations per workspace (spec 15 §8.1) | memory | kept |
| `memory_index_jobs` | idempotent index jobs per item revision and generation (spec 15 §8.2) | memory | done/superseded: 7 d |
| `sandbox_volumes` | taint record per persistent sandbox volume (spec 06) | sandbox via runtime | until the volume is removed |

## 6. DDL

Each subsection is one migration file, reproduced in full. Trigger functions all set `search_path = pg_catalog` and
raise `check_violation` (SQLSTATE 23514) so the adapter maps every invariant breach to `StoreError::Constraint`.
Guard triggers never list columns that a referential `SET NULL` action may change, so parent deletes are not blocked.

### 6.1 `0001_tenancy.sql`

```sql
CREATE FUNCTION daromadar.db_now_ms() RETURNS bigint
    LANGUAGE sql VOLATILE SET search_path = pg_catalog
    AS $$ SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint $$;

CREATE TABLE daromadar.workspaces (
    workspace_id   uuid   PRIMARY KEY,
    slug           text   NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    display_name   text   NOT NULL CHECK (length(display_name) BETWEEN 1 AND 200),
    time_zone      text   NOT NULL CHECK (length(time_zone) BETWEEN 1 AND 64),   -- IANA name, validated with jiff
    created_at_ms  bigint NOT NULL,
    archived_at_ms bigint
);

CREATE TABLE daromadar.actors (
    actor_id       uuid   PRIMARY KEY,
    workspace_id   uuid   NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    kind           text   NOT NULL CHECK (kind IN ('human','daemon')),
    role           text   NOT NULL CHECK (role IN ('owner','admin','operator','viewer','daemon')),
    handle         text   NOT NULL CHECK (handle ~ '^[a-z0-9][a-z0-9._-]{0,62}$'),   -- 'owner', 'daemon' in v1
    display_name   text   NOT NULL CHECK (length(display_name) BETWEEN 1 AND 200),
    created_at_ms  bigint NOT NULL,
    disabled_at_ms bigint,
    UNIQUE (workspace_id, actor_id),
    UNIQUE (workspace_id, handle),
    CHECK ((kind = 'daemon') = (role = 'daemon'))
);
CREATE UNIQUE INDEX actors_one_owner  ON daromadar.actors (workspace_id) WHERE role = 'owner';
CREATE UNIQUE INDEX actors_one_daemon ON daromadar.actors (workspace_id) WHERE kind = 'daemon';

CREATE TABLE daromadar.console_credentials (
    credential_id   uuid    PRIMARY KEY,
    workspace_id    uuid    NOT NULL,
    actor_id        uuid    NOT NULL,
    kind            text    NOT NULL CHECK (kind IN ('password')),
    login_name      text    NOT NULL CHECK (login_name ~ '^[a-z0-9][a-z0-9._-]{0,62}$'),
    phc             text    NOT NULL CHECK (phc LIKE '$argon2id$%'),   -- spec 09 "password_phc" is this column
    created_at_ms   bigint  NOT NULL,
    updated_at_ms   bigint  NOT NULL,
    failed_attempts integer NOT NULL DEFAULT 0 CHECK (failed_attempts >= 0),
    locked_until_ms bigint,
    auth_mac        bytea   NOT NULL CHECK (octet_length(auth_mac) = 32),   -- §6.11, K_auth (spec 14 INV-22)
    FOREIGN KEY (workspace_id, actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    UNIQUE (actor_id, kind),
    UNIQUE (workspace_id, login_name)
);

CREATE TABLE daromadar.console_sessions (
    session_id         uuid   PRIMARY KEY,
    workspace_id       uuid   NOT NULL,
    actor_id           uuid   NOT NULL,
    token_hash         bytea  NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),  -- SHA-256 of cookie value
    created_at_ms      bigint NOT NULL,
    last_seen_at_ms    bigint NOT NULL,
    idle_expires_at_ms bigint NOT NULL,
    expires_at_ms      bigint NOT NULL,   -- absolute lifetime (spec 09 "absolute_expires_at_ms" is this column)
    reauth_at_ms       bigint,            -- last password re-entry (spec 09 §3.6)
    revoked_at_ms      bigint,
    user_agent         text   CHECK (length(user_agent) <= 512),
    auth_mac           bytea  NOT NULL CHECK (octet_length(auth_mac) = 32),   -- §6.11; rewritten with reauth_at_ms
    FOREIGN KEY (workspace_id, actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    CHECK (expires_at_ms > created_at_ms AND idle_expires_at_ms <= expires_at_ms)
);
CREATE INDEX console_sessions_actor ON daromadar.console_sessions (workspace_id, actor_id) WHERE revoked_at_ms IS NULL;
CREATE INDEX console_sessions_gc    ON daromadar.console_sessions (expires_at_ms);

CREATE TABLE daromadar.api_tokens (
    token_id        uuid   PRIMARY KEY,
    workspace_id    uuid   NOT NULL,
    actor_id        uuid   NOT NULL,
    kind            text   NOT NULL CHECK (kind IN ('local_cli','device')),   -- 'device' reserved (spec 09 §3.8)
    name            text   NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    token_hash      bytea  NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    display_prefix  text   NOT NULL CHECK (display_prefix ~ '^[A-Za-z0-9_-]{4,12}$'),
    scopes          text[] NOT NULL CHECK (cardinality(scopes) >= 1),   -- scope names owned by spec 09
    created_at_ms   bigint NOT NULL,
    last_used_at_ms bigint,
    expires_at_ms   bigint,
    revoked_at_ms   bigint,
    auth_mac        bytea  NOT NULL CHECK (octet_length(auth_mac) = 32),   -- §6.11, K_auth (spec 14 INV-22)
    FOREIGN KEY (workspace_id, actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    CHECK (kind <> 'device' OR expires_at_ms IS NOT NULL)
);
CREATE UNIQUE INDEX api_tokens_one_local_cli ON daromadar.api_tokens (workspace_id)
    WHERE kind = 'local_cli' AND revoked_at_ms IS NULL;
```

CSRF tokens are derived from the session secret (spec 09) and nothing about them is stored. The three
authentication tables carry `auth_mac` (§6.11): a row whose MAC does not verify under `K_auth` confers nothing.

### 6.2 `0002_policy_providers_skills.sql`

```sql
-- §6.10 host-root rotation: true only inside remac_rows' transaction for this table (SET LOCAL
-- daromadar.remac_table = '<table>') and only when the update replaces an existing MAC and changes nothing else.
CREATE FUNCTION daromadar.remac_only(tbl text, old_row jsonb, new_row jsonb) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog AS $$
    SELECT coalesce(current_setting('daromadar.remac_table', true) = tbl, false)
       AND old_row ->> 'control_mac' IS NOT NULL AND new_row ->> 'control_mac' IS NOT NULL
       AND (old_row - 'control_mac') = (new_row - 'control_mac')
$$;

CREATE TABLE daromadar.policy_versions (                -- installation-wide (spec 07 §9.1)
    policy_version_id  uuid    PRIMARY KEY,
    version_no         integer NOT NULL UNIQUE CHECK (version_no >= 1),
    policy_hash        bytea   NOT NULL UNIQUE CHECK (octet_length(policy_hash) = 32),   -- PolicyHash (spec 07 §8.4)
    source_toml        text    NOT NULL,
    cedar_files        jsonb   NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(cedar_files) = 'array'),  -- [[name, text], …]
    cedar_text         text    NOT NULL,
    warnings           text[]  NOT NULL DEFAULT '{}',
    loaded_by_actor_id uuid    NOT NULL REFERENCES daromadar.actors (actor_id),
    created_at_ms      bigint  NOT NULL,
    active             boolean NOT NULL DEFAULT false,
    activated_at_ms    bigint,                         -- latest activation
    deactivated_at_ms  bigint,                         -- latest deactivation
    control_mac        bytea   CHECK (octet_length(control_mac) = 32),   -- §6.10; NULL only for the built-in bundle
    CHECK (NOT active OR activated_at_ms IS NOT NULL)
);
CREATE UNIQUE INDEX policy_versions_one_active ON daromadar.policy_versions ((true)) WHERE active;

CREATE FUNCTION daromadar.policy_versions_guard() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF daromadar.remac_only(TG_TABLE_NAME, to_jsonb(OLD), to_jsonb(NEW)) THEN RETURN NEW; END IF;   -- §6.10
    IF (NEW.policy_version_id, NEW.version_no, NEW.policy_hash, NEW.source_toml, NEW.cedar_files, NEW.cedar_text,
        NEW.warnings, NEW.loaded_by_actor_id, NEW.created_at_ms, NEW.control_mac)
       IS DISTINCT FROM
       (OLD.policy_version_id, OLD.version_no, OLD.policy_hash, OLD.source_toml, OLD.cedar_files, OLD.cedar_text,
        OLD.warnings, OLD.loaded_by_actor_id, OLD.created_at_ms, OLD.control_mac) THEN
        RAISE EXCEPTION 'policy_versions: content is immutable' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER policy_versions_guard BEFORE UPDATE ON daromadar.policy_versions
    FOR EACH ROW EXECUTE FUNCTION daromadar.policy_versions_guard();

CREATE TABLE daromadar.provider_profiles (              -- one row per vendor per installation (spec 05 §4.10)
    provider_id             text    PRIMARY KEY CHECK (provider_id ~ '^(claude|codex|agy|api:[a-z0-9][a-z0-9_-]{0,62})$'),
    kind                    text    NOT NULL CHECK (kind IN ('claude_cli','codex_cli','agy_cli',
                                      'anthropic_messages','openai_chat')),          -- spec 05 ProviderKind
    auth_mode               text    NOT NULL CHECK (auth_mode IN ('subscription','oauth_token','api_key','none')),
    binary_path             text    CHECK (length(binary_path) BETWEEN 1 AND 4096),   -- resolved absolute path (spec 05 §4.3); NULL for API kinds
    profile_dir             text,                    -- <data>/providers/<name>/ for CLI providers
    credential_handle       text    CHECK (credential_handle ~ '^vault://[a-z0-9][a-z0-9_-]{0,62}/[a-z0-9][a-z0-9_.-]{0,126}$'),
    config_snapshot         jsonb   NOT NULL,         -- routing.toml section applied at boot; display/audit only
    config_digest           bytea   NOT NULL CHECK (octet_length(config_digest) = 32),
    cli_version             text    CHECK (length(cli_version) <= 64),          -- observed version of binary_path
    binary_sha256           bytea   CHECK (octet_length(binary_sha256) = 32),   -- observed SHA-256 of binary_path
    certified_version       text    CHECK (length(certified_version) <= 64),
    certified_binary_sha256 bytea   CHECK (octet_length(certified_binary_sha256) = 32),
    certified_at_ms         bigint,
    init_baseline           jsonb,                    -- certified init snapshot (claude/agy) or feature list plus per-model catalog record `models[]` (codex, spec 05 §6.5)
    login_status            text    NOT NULL CHECK (login_status IN ('logged_in','logged_out','keyring_locked','api_key','unknown')),
    login_detail            jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(login_detail) = 'object'),  -- method, expires_at_ms; never credentials
    terms_ack_at_ms         bigint,
    terms_digest            bytea   CHECK (octet_length(terms_digest) = 32),    -- SHA-256 of the quote set accepted
    terms_quote_set_version integer CHECK (terms_quote_set_version >= 1),       -- spec 05 §14.4 / §15 quote_set_version
    context_window_tokens   bigint  CHECK (context_window_tokens > 0),          -- spec 12 §11.4
    last_selftest_at_ms     bigint,
    last_selftest_ok        boolean,
    last_selftest_report    jsonb,                    -- spec 05 SelfTestReport (version, binary_sha256, differences[], …)
    last_failed_canary_report jsonb,                  -- SelfTestReport of the last failed canary (spec 05 §4.10)
    updated_at_ms           bigint  NOT NULL,
    CHECK ((provider_id LIKE 'api:%') = (kind IN ('anthropic_messages','openai_chat'))),
    CHECK (provider_id LIKE 'api:%' OR kind = provider_id || '_cli'),
    CHECK ((kind IN ('claude_cli','codex_cli','agy_cli')) = (profile_dir IS NOT NULL)),
    CHECK (kind IN ('claude_cli','codex_cli','agy_cli') OR binary_path IS NULL),
    CHECK (auth_mode NOT IN ('api_key','oauth_token') OR credential_handle IS NOT NULL
           OR (auth_mode = 'api_key' AND kind IN ('claude_cli','codex_cli'))),   -- vendor login stores the key (spec 05 §4.10)
    CHECK (NOT (auth_mode = 'api_key' AND kind IN ('claude_cli','codex_cli')) OR credential_handle IS NULL),
    CHECK (auth_mode <> 'oauth_token' OR kind = 'claude_cli'),
    CHECK (auth_mode <> 'subscription' OR kind IN ('claude_cli','codex_cli','agy_cli')),
    CHECK (auth_mode <> 'none' OR kind IN ('anthropic_messages','openai_chat')),
    CHECK ((certified_version IS NULL) = (certified_binary_sha256 IS NULL)),
    CHECK ((certified_version IS NULL) = (certified_at_ms IS NULL)),
    CHECK ((terms_ack_at_ms IS NULL) = (terms_digest IS NULL)),
    CHECK ((terms_ack_at_ms IS NULL) = (terms_quote_set_version IS NULL)),
    CHECK ((last_selftest_at_ms IS NULL) = (last_selftest_ok IS NULL)),
    CHECK (last_failed_canary_report IS NULL OR last_selftest_at_ms IS NOT NULL)
);

CREATE TABLE daromadar.provider_status (                -- one row per (provider, quota window) (spec 05 §10.1)
    provider_id          text    NOT NULL REFERENCES daromadar.provider_profiles (provider_id),
    quota_window         text    NOT NULL CHECK (quota_window ~ '^(five_hour|seven_day|seven_day_model:[A-Za-z0-9._-]{1,64}|overage|api|unknown|provider)$'),
    state                text    NOT NULL CHECK (state IN ('available','warning','exhausted','backoff','auth_required','uncertified','disabled')),
    utilization          double precision CHECK (utilization IS NULL OR (utilization >= 0 AND utilization <= 1)),
    resets_at_ms         bigint,
    backoff_until_ms     bigint,
    consecutive_failures integer NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
    cooldown_step        integer NOT NULL DEFAULT 0 CHECK (cooldown_step >= 0),
    source               text    CHECK (source IN ('rate_limit_event','error_text','usage_command','http_headers','cooldown_default')),  -- spec 05 RlSource; NULL for provider-wide rows
    last_error_class     text    CHECK (last_error_class ~ '^[a-z][a-z0-9_]{0,63}$'),
    observed_at_ms       bigint  NOT NULL,
    detail               jsonb,                       -- scrubbed vendor fields; never credentials
    PRIMARY KEY (provider_id, quota_window),
    CHECK (state <> 'exhausted' OR resets_at_ms IS NOT NULL),
    CHECK (state <> 'backoff' OR backoff_until_ms IS NOT NULL)
);

CREATE TABLE daromadar.skills (
    skill_id             uuid    PRIMARY KEY,
    workspace_id         uuid    NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    name                 text    NOT NULL CHECK (name ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    version              text    NOT NULL CHECK (version ~ '^\d{1,9}\.\d{1,9}\.\d{1,9}$'),
    content_digest       bytea   NOT NULL CHECK (octet_length(content_digest) = 32),   -- SkillDigest (spec 12 §14)
    manifest             jsonb   NOT NULL CHECK (jsonb_typeof(manifest) = 'object'),   -- parsed front matter
    body                 text    NOT NULL,                                             -- pinned instructions
    source               text    NOT NULL CHECK (source IN ('builtin','user_dir','imported')),
    path                 text    NOT NULL CHECK (length(path) BETWEEN 1 AND 1024),
    declared_domains     text[]  NOT NULL DEFAULT '{}',
    allowed_tools        text[],                                                       -- NULL = no narrowing
    trust                text    NOT NULL CHECK (trust IN ('owner','untrusted')),
    enabled              boolean NOT NULL DEFAULT false,
    approved_by_actor_id uuid,
    approved_at_ms       bigint,
    installed_at_ms      bigint  NOT NULL,
    removed_at_ms        bigint,
    control_mac          bytea   CHECK (octet_length(control_mac) = 32),   -- §6.10 (approval, enablement, trust)
    UNIQUE (workspace_id, name, version),
    UNIQUE (workspace_id, content_digest),
    UNIQUE (workspace_id, skill_id),
    FOREIGN KEY (workspace_id, approved_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    CHECK ((approved_at_ms IS NULL) = (approved_by_actor_id IS NULL)),
    CHECK (NOT enabled OR (approved_at_ms IS NOT NULL AND removed_at_ms IS NULL)),
    CHECK (approved_at_ms IS NULL OR control_mac IS NOT NULL)
);

CREATE FUNCTION daromadar.skills_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.name, NEW.version, NEW.content_digest, NEW.manifest, NEW.body)
       IS DISTINCT FROM (OLD.workspace_id, OLD.name, OLD.version, OLD.content_digest, OLD.manifest, OLD.body) THEN
        RAISE EXCEPTION 'skills: a version is immutable' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER skills_guard BEFORE UPDATE ON daromadar.skills FOR EACH ROW EXECUTE FUNCTION daromadar.skills_guard();
```

`provider_profiles` has every column of spec 05 §4.10 with spec 05's meaning (`kind`, `auth_mode`, `binary_path`,
the certification columns, `init_baseline`, `terms_ack_at_ms`, `terms_digest`, `terms_quote_set_version`,
`updated_at_ms`), and spec 05's `ProviderProfileRow` maps to it one field per column (§12 record rule). The other
columns are this spec's: `profile_dir` (the dedicated profile directory, brief §7), `credential_handle` (the vault
handle for `oauth_token` and for `api_key` on `agy_cli` and the API kinds; NULL for `api_key` on `claude_cli` /
`codex_cli`, whose vendor login stores the key, spec 05 §4.10), `config_snapshot` / `config_digest`, the observed `cli_version` /
`binary_sha256` of `binary_path` (compared with the certified pair to detect a version change, spec 05 §4.10),
`login_status` / `login_detail`, `context_window_tokens` (spec 12 §11.4), the `last_selftest_*` columns and `last_failed_canary_report`, which only a failed canary sets and only
a passed one clears. The
transport is derived from `kind` (`*_cli` = CLI subprocess, `anthropic_messages` / `openai_chat` = in-process API);
there is no separate `transport` column. The terms acknowledgement (spec 05 §14.4 step 3) writes `terms_ack_at_ms`,
`terms_digest` and `terms_quote_set_version` together in `save_profile`'s transaction, with its audit event.
A certification writes the certified pair, `certified_at_ms` and `init_baseline` together with the status change out
of `uncertified` and `provider.version_certified` in `certify`'s transaction (spec 05 §3.3, §4.10).
For `codex_cli`, `init_baseline` holds the certified feature list and the per-model catalog records (`models[]`,
spec 05 §6.5), so a change in a model's catalog entry (for example its tool mode) is a baseline difference like a
changed feature; the column stays opaque JSON to this spec.

**Probe:** P-CX-14 (owned by spec 05). In the dedicated codex `CODEX_HOME`: (1) does `codex debug models` (without
`--bundled`) refresh the catalog remotely, and which `tool_mode` does it give for each subscription model? (2) does
`-c model_catalog_json=<file>`, with `tool_mode` removed (and `apply_patch_tool_type` / `shell_type` changed), take
effect for ChatGPT-plan models? Extended P-CX-01: under the full recipe with a code-mode model, can a code-mode
`exec` cell read a canary file outside the turn dir or open a network socket, and does it emit any `item.*` JSONL
event? The answers decide what spec 05 stores in `models[]`; no column of this spec changes.

`quota_window = 'provider'` holds provider-wide states that belong to no vendor window (`backoff`, `auth_required`,
`uncertified`, `disabled`); the effective provider state is the worst row (spec 05 §10.1). The column is spec 05's
`window` renamed, because `window` is a SQL keyword (`WINDOW` clause); `source` is spec 05's `RlSource` and is NULL
when a change does not come from a vendor signal (provider-wide rows, self-test, login).

### 6.3 `0003_runs_turns_messages.sql`

```sql
CREATE TABLE daromadar.runs (
    run_id                    uuid    PRIMARY KEY,           -- = zaamin run id (§10)
    workspace_id              uuid    NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    actor_id                  uuid    NOT NULL,              -- the workspace owner actor for every run, including scheduled and followup runs (spec 12 §9.2, D-39)
    parent_run_id             uuid,                          -- continuation or followup
    trigger_origin            text    NOT NULL CHECK (trigger_origin IN ('interactive','scheduled','followup','api')),
    schedule_id               uuid,                          -- FK added in 0005
    skill_id                  uuid,
    client_request_id         text    CHECK (client_request_id ~ '^[A-Za-z0-9._:-]{1,128}$'),
    title                     text    NOT NULL CHECK (length(title) BETWEEN 1 AND 300),
    routing_role              text    NOT NULL CHECK (routing_role ~ '^[a-z0-9_-]{1,64}$'),
    workflow_name             text    NOT NULL CHECK (workflow_name ~ '^[a-z][a-z0-9_]{0,63}$'),
    workflow_version          integer NOT NULL CHECK (workflow_version >= 1),
    policy_version_id         uuid    NOT NULL REFERENCES daromadar.policy_versions (policy_version_id),
    rules_digest              bytea   CHECK (octet_length(rules_digest) = 32),   -- B0 rules pinned in init (spec 12)
    status                    text    NOT NULL CHECK (status IN ('queued','running','waiting_approval','waiting_user',
                                         'waiting_quota','waiting_unseal','sleeping','completed','failed','cancelled')),
    status_detail             jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(status_detail) = 'object'),
    wait_key                  text    CHECK (wait_key ~ '^[a-z_]+(:[A-Za-z0-9_-]{1,64}){0,3}$'),  -- promise / timer name
    wait_deadline_ms          bigint,
    blocked_reason            text    CHECK (blocked_reason IN ('version_missing')),
    fail_kind                 text    CHECK (fail_kind IN ('max_turns','budget_exhausted','budget_denied',
                                         'no_eligible_provider','context_overflow','refused','skill_missing',
                                         'integrity_check_failed','engine_terminal','internal')),   -- spec 12 §20 FailKind
    taint                     integer NOT NULL DEFAULT 0 CHECK (taint BETWEEN 0 AND 65535),
    tainted_at_ms             bigint,
    trusted_origins           text[]  NOT NULL DEFAULT '{}',
    workspace_origins         text[]  NOT NULL DEFAULT '{}',   -- workspace-only trusted origins (resolution B11, §10.5)
    budget_limits             jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(budget_limits) = 'object'),
    tokens_used               bigint  NOT NULL DEFAULT 0 CHECK (tokens_used >= 0),        -- charged tokens (spec 07)
    turns_used                integer NOT NULL DEFAULT 0 CHECK (turns_used >= 0),         -- turn_count (spec 07)
    consecutive_tool_errors   integer NOT NULL DEFAULT 0 CHECK (consecutive_tool_errors >= 0),
    consecutive_unknown_usage integer NOT NULL DEFAULT 0 CHECK (consecutive_unknown_usage >= 0),
    usage_incomplete          boolean NOT NULL DEFAULT false,   -- some turn had usage_source = 'unavailable'
    last_message_seq          bigint  NOT NULL DEFAULT 0 CHECK (last_message_seq >= 0),
    last_change_seq           bigint  NOT NULL DEFAULT 0 CHECK (last_change_seq >= 0),   -- turns/tool_calls row versions (§9.5)
    current_provider_id       text    CHECK (current_provider_id ~ '^(claude|codex|agy|api:[a-z0-9][a-z0-9_-]{0,62})$'),
    vendor_session            jsonb   CHECK (vendor_session IS NULL OR jsonb_typeof(vendor_session) = 'object'),  -- spec 12 §13: canonical JSON of VendorSessionRef, written only by end_turn
    trace_id                  text    CHECK (trace_id ~ '^[0-9a-f]{32}$'),
    created_at_ms             bigint  NOT NULL,
    engine_started_at_ms      bigint,                         -- zaamin run known to exist
    started_at_ms             bigint,
    updated_at_ms             bigint  NOT NULL,
    cancel_requested_at_ms    bigint,
    engine_cancelled_at_ms    bigint,                         -- zaamin cancel_run delivered after request_cancel (§10.2)
    finished_at_ms            bigint,
    UNIQUE (workspace_id, run_id),
    FOREIGN KEY (workspace_id, actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, skill_id) REFERENCES daromadar.skills (workspace_id, skill_id),
    CHECK ((taint = 0) = (tainted_at_ms IS NULL)),
    CHECK ((status IN ('completed','failed','cancelled')) = (finished_at_ms IS NOT NULL)),
    CHECK ((status = 'failed') = (fail_kind IS NOT NULL)),
    CHECK ((status IN ('waiting_approval','waiting_user','waiting_quota','waiting_unseal','sleeping')) = (wait_key IS NOT NULL)),
    CHECK (wait_deadline_ms IS NULL OR wait_key IS NOT NULL),
    CHECK (engine_cancelled_at_ms IS NULL OR cancel_requested_at_ms IS NOT NULL),
    CHECK (trigger_origin <> 'scheduled' OR schedule_id IS NOT NULL),
    CHECK (trigger_origin IN ('scheduled','followup') OR schedule_id IS NULL)
    -- "a followup has a parent" is an insert-only rule in runs_guard, not a CHECK: the self-referencing FK below
    -- nulls parent_run_id when retention GC deletes the parent (§11), and a CHECK would block that delete
);
ALTER TABLE daromadar.runs ADD FOREIGN KEY (workspace_id, parent_run_id)
    REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE SET NULL (parent_run_id);
CREATE UNIQUE INDEX runs_client_request ON daromadar.runs (workspace_id, client_request_id)
    WHERE client_request_id IS NOT NULL;
CREATE INDEX runs_list        ON daromadar.runs (workspace_id, created_at_ms DESC, run_id DESC);
CREATE INDEX runs_by_status   ON daromadar.runs (workspace_id, status, created_at_ms DESC, run_id DESC);
CREATE INDEX runs_active      ON daromadar.runs (workspace_id, updated_at_ms DESC)
    WHERE status NOT IN ('completed','failed','cancelled');
CREATE INDEX runs_engine_todo ON daromadar.runs (created_at_ms) WHERE engine_started_at_ms IS NULL;
CREATE INDEX runs_cancel_todo ON daromadar.runs (cancel_requested_at_ms)
    WHERE cancel_requested_at_ms IS NOT NULL AND engine_cancelled_at_ms IS NULL;
CREATE INDEX runs_parent      ON daromadar.runs (parent_run_id) WHERE parent_run_id IS NOT NULL;
CREATE INDEX runs_schedule    ON daromadar.runs (schedule_id, created_at_ms DESC) WHERE schedule_id IS NOT NULL;
CREATE INDEX runs_policy      ON daromadar.runs (policy_version_id);
CREATE INDEX runs_gc          ON daromadar.runs (finished_at_ms) WHERE finished_at_ms IS NOT NULL;

CREATE FUNCTION daromadar.runs_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NEW.trigger_origin = 'followup' AND NEW.parent_run_id IS NULL THEN
            RAISE EXCEPTION 'runs: followup needs a parent' USING ERRCODE = 'check_violation';
        END IF;
        RETURN NEW;
    END IF;
    -- TG_OP = 'UPDATE' from here on; parent_run_id is not checked, so the FK's SET NULL is never blocked
    IF (NEW.workspace_id, NEW.actor_id, NEW.trigger_origin, NEW.created_at_ms)
       IS DISTINCT FROM (OLD.workspace_id, OLD.actor_id, OLD.trigger_origin, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'runs: identity columns are immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.taint & OLD.taint) <> OLD.taint THEN
        RAISE EXCEPTION 'runs: taint may only grow' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.tainted_at_ms IS NOT NULL AND NEW.tainted_at_ms IS DISTINCT FROM OLD.tainted_at_ms THEN
        RAISE EXCEPTION 'runs: tainted_at_ms is set once' USING ERRCODE = 'check_violation';
    END IF;
    IF NOT (NEW.trusted_origins @> OLD.trusted_origins) OR NOT (NEW.workspace_origins @> OLD.workspace_origins) THEN
        RAISE EXCEPTION 'runs: trusted origin sets may only grow' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.last_message_seq < OLD.last_message_seq OR NEW.last_change_seq < OLD.last_change_seq
       OR NEW.tokens_used < OLD.tokens_used OR NEW.turns_used < OLD.turns_used THEN
        RAISE EXCEPTION 'runs: counters may only grow' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.status IN ('completed','failed','cancelled') AND NEW.status <> OLD.status THEN
        RAISE EXCEPTION 'runs: terminal status is final' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.status = 'queued' AND OLD.status <> 'queued' THEN
        RAISE EXCEPTION 'runs: cannot return to queued' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER runs_guard BEFORE INSERT OR UPDATE ON daromadar.runs FOR EACH ROW EXECUTE FUNCTION daromadar.runs_guard();

CREATE TABLE daromadar.turns (
    turn_id                  uuid    PRIMARY KEY,
    workspace_id             uuid    NOT NULL,
    run_id                   uuid    NOT NULL,
    turn_no                  integer NOT NULL CHECK (turn_no >= 1),
    attempt                  integer NOT NULL CHECK (attempt >= 1),
    provider_id              text    NOT NULL CHECK (provider_id ~ '^(claude|codex|agy|api:[a-z0-9][a-z0-9_-]{0,62})$'),
    model                    text    CHECK (length(model) <= 128),
    state                    text    NOT NULL CHECK (state IN ('starting','running','paused','finished','abandoned')),
    pause_reason             text    CHECK (pause_reason IN ('approval','user_question','vault_sealed')),  -- first wins
    session_mode             text    NOT NULL CHECK (session_mode IN ('resume','replay')),               -- spec 12 §13; first turn = replay
    provider_pid             integer CHECK (provider_pid > 0),
    outcome                  text    CHECK (outcome IN ('completed','paused_for_approval','asked_user',
                                        'quota_exhausted','provider_error','interrupted','not_started')),  -- §12 AttemptOutcome
    outcome_detail           jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(outcome_detail) = 'object'),
    end_kind                 text    CHECK (end_kind ~ '^[a-z][a-z0-9_]{0,63}$'),   -- harness end class (spec 05)
    step_result              jsonb   CHECK (step_result IS NULL OR jsonb_typeof(step_result) = 'object'),
                                     -- spec 12 §4.2 step 10: the TurnStep that turn:{n} returns; replayed by §10.1 step 4a
    mcp_token_hash           bytea   UNIQUE CHECK (octet_length(mcp_token_hash) = 32),  -- SHA-256 of the per-attempt bearer
    mcp_token_expires_at_ms  bigint,                                                  -- store clock (§2)
    mcp_token_revoked_at_ms  bigint,   -- closed to admission: for every provider, api:* included (which has no token)
    stop_violation           boolean NOT NULL DEFAULT false,   -- both sticky and independent (spec 12 §4.3)
    stop_refusal             boolean NOT NULL DEFAULT false,
    vendor_session_id        text    CHECK (length(vendor_session_id) BETWEEN 1 AND 200),
    input_digest             bytea   NOT NULL CHECK (octet_length(input_digest) = 32),  -- SHA-256(canon(assembled input))
    context_manifest         jsonb   NOT NULL DEFAULT '{}',          -- item ids + digests (spec 12)
    skill_id                 uuid,
    last_call_seq            integer NOT NULL DEFAULT 0 CHECK (last_call_seq >= 0),
    change_seq               bigint  NOT NULL CHECK (change_seq >= 1),   -- row version from runs.last_change_seq (§9.5)
    input_tokens             bigint  CHECK (input_tokens >= 0),             -- inclusive of cache read/write
    cache_read_input_tokens  bigint  CHECK (cache_read_input_tokens >= 0),  -- subset of input_tokens
    cache_write_input_tokens bigint  CHECK (cache_write_input_tokens >= 0), -- subset of input_tokens
    output_tokens            bigint  CHECK (output_tokens >= 0),
    reasoning_output_tokens  bigint  CHECK (reasoning_output_tokens >= 0),  -- claude: Σ thinkingTokens (spec 05 §9.2); NULL when not reported
    usage_source             text    NOT NULL DEFAULT 'unavailable' CHECK (usage_source IN ('reported','derived','unavailable')),
    usage_field_sources      jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(usage_field_sources) = 'object'),  -- field -> source (spec 05 UsageField)
    usage_raw                jsonb,                                  -- vendor usage object(s), verbatim (spec 05 §9.1)
    cost_estimate_usd_micros bigint  CHECK (cost_estimate_usd_micros >= 0),   -- list-price estimate, not billing
    compacted                boolean NOT NULL DEFAULT false,
    exit_code                integer,
    ttft_ms                  bigint  CHECK (ttft_ms >= 0),
    latency_ms               bigint  CHECK (latency_ms >= 0),
    trace_id                 text    CHECK (trace_id ~ '^[0-9a-f]{32}$'),
    span_id                  text    CHECK (span_id ~ '^[0-9a-f]{16}$'),
    started_at_ms            bigint  NOT NULL,
    running_at_ms            bigint,
    paused_at_ms             bigint,
    ended_at_ms              bigint,
    UNIQUE (run_id, turn_no, attempt),
    UNIQUE (workspace_id, run_id, turn_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, skill_id) REFERENCES daromadar.skills (workspace_id, skill_id),
    CHECK ((state IN ('finished','abandoned')) = (ended_at_ms IS NOT NULL)),
    CHECK (state <> 'finished' OR outcome IS NOT NULL),
    CHECK (state <> 'finished' OR outcome = 'not_started' OR step_result IS NOT NULL),
    CHECK (state <> 'paused' OR (pause_reason IS NOT NULL AND paused_at_ms IS NOT NULL)),
    CHECK ((pause_reason IS NULL) = (paused_at_ms IS NULL)),
    CHECK ((mcp_token_hash IS NULL) = (mcp_token_expires_at_ms IS NULL)),
    CHECK (state NOT IN ('finished','abandoned') OR mcp_token_hash IS NULL OR mcp_token_revoked_at_ms IS NOT NULL),
    CHECK (usage_source <> 'unavailable' OR (input_tokens IS NULL AND cache_read_input_tokens IS NULL
           AND cache_write_input_tokens IS NULL AND output_tokens IS NULL AND reasoning_output_tokens IS NULL))
);
CREATE INDEX turns_open ON daromadar.turns (run_id) WHERE state IN ('starting','running','paused');
CREATE INDEX turns_skill ON daromadar.turns (skill_id) WHERE skill_id IS NOT NULL;
CREATE UNIQUE INDEX turns_change ON daromadar.turns (run_id, change_seq);

CREATE FUNCTION daromadar.turn_state_ok(from_s text, to_s text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog AS $$
    SELECT (from_s, to_s) IN (VALUES
        ('starting','running'), ('starting','paused'), ('starting','finished'), ('starting','abandoned'),
        ('running','paused'), ('running','finished'), ('running','abandoned'),
        ('paused','finished'), ('paused','abandoned'))
$$;

CREATE FUNCTION daromadar.turns_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.run_id, NEW.turn_no, NEW.attempt, NEW.provider_id, NEW.input_digest, NEW.started_at_ms,
        NEW.session_mode)
       IS DISTINCT FROM
       (OLD.workspace_id, OLD.run_id, OLD.turn_no, OLD.attempt, OLD.provider_id, OLD.input_digest, OLD.started_at_ms,
        OLD.session_mode) THEN
        RAISE EXCEPTION 'turns: identity columns are immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.state IN ('finished','abandoned') AND ROW(NEW.*) IS DISTINCT FROM ROW(OLD.*) THEN
        RAISE EXCEPTION 'turns: an ended attempt is final' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.state <> OLD.state AND NOT daromadar.turn_state_ok(OLD.state, NEW.state) THEN
        RAISE EXCEPTION 'turns: illegal transition % -> %', OLD.state, NEW.state USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.pause_reason IS NOT NULL AND NEW.pause_reason IS DISTINCT FROM OLD.pause_reason THEN
        RAISE EXCEPTION 'turns: pause_reason is set once (first wins)' USING ERRCODE = 'check_violation';
    END IF;
    IF (OLD.mcp_token_hash, OLD.mcp_token_expires_at_ms) IS DISTINCT FROM (NEW.mcp_token_hash, NEW.mcp_token_expires_at_ms) THEN
        RAISE EXCEPTION 'turns: the token hash is set at insert only' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.mcp_token_revoked_at_ms IS NOT NULL AND NEW.mcp_token_revoked_at_ms IS DISTINCT FROM OLD.mcp_token_revoked_at_ms THEN
        RAISE EXCEPTION 'turns: revocation is final' USING ERRCODE = 'check_violation';
    END IF;
    IF (OLD.stop_violation AND NOT NEW.stop_violation) OR (OLD.stop_refusal AND NOT NEW.stop_refusal) THEN
        RAISE EXCEPTION 'turns: stop facts are sticky' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.last_call_seq < OLD.last_call_seq THEN
        RAISE EXCEPTION 'turns: last_call_seq may only grow' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.change_seq <= OLD.change_seq THEN
        RAISE EXCEPTION 'turns: every update takes a new change_seq' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER turns_guard BEFORE UPDATE ON daromadar.turns FOR EACH ROW EXECUTE FUNCTION daromadar.turns_guard();

CREATE TABLE daromadar.artifacts (
    artifact_id    uuid    PRIMARY KEY,
    workspace_id   uuid    NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    run_id         uuid,
    source_call_id uuid,                                   -- FK added in 0004
    sha256         bytea   NOT NULL CHECK (octet_length(sha256) = 32),
    size_bytes     bigint  NOT NULL CHECK (size_bytes >= 0),
    mime           text    NOT NULL CHECK (mime ~ '^[a-z0-9.+-]+/[a-z0-9.+-]+$'),
    path           text    NOT NULL CHECK (path ~ '^[0-9a-f]{2}/[0-9a-f]{64}$'),   -- relative to <data>/artifacts/
    sensitivity    text    NOT NULL CHECK (sensitivity IN ('normal','untrusted','secret_bearing')),
    taint          integer NOT NULL DEFAULT 0 CHECK (taint BETWEEN 0 AND 65535),
    label          text    CHECK (length(label) <= 300),
    created_at_ms  bigint  NOT NULL,
    expires_at_ms  bigint,
    deleted_at_ms  bigint,
    UNIQUE (workspace_id, artifact_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    CHECK (path = encode(substring(sha256 FROM 1 FOR 1), 'hex') || '/' || encode(sha256, 'hex'))
);
CREATE INDEX artifacts_run    ON daromadar.artifacts (run_id) WHERE run_id IS NOT NULL;
CREATE INDEX artifacts_sha    ON daromadar.artifacts (sha256);
CREATE INDEX artifacts_expiry ON daromadar.artifacts (expires_at_ms) WHERE deleted_at_ms IS NULL AND expires_at_ms IS NOT NULL;

CREATE TABLE daromadar.messages (
    workspace_id     uuid    NOT NULL,
    run_id           uuid    NOT NULL,
    seq              bigint  NOT NULL CHECK (seq >= 1),
    message_id       uuid    NOT NULL UNIQUE,
    turn_no          integer CHECK (turn_no >= 1),
    turn_id          uuid,                                 -- attempt row; NULL for run-level rows and turn_input
    call_id          uuid,                                 -- question / answer: the ask_user call (FK added in 0004)
    kind             text    NOT NULL CHECK (kind IN ('owner_input','owner_note','turn_input','assistant_text',
                                'question','answer','summary','notice')),
    role             text    NOT NULL CHECK (role IN ('owner','assistant','daemon')),
    trust            text    NOT NULL CHECK (trust IN ('owner','daemon','trusted_tool','untrusted')),
    taint            integer NOT NULL DEFAULT 0 CHECK (taint BETWEEN 0 AND 65535),
    content          jsonb   NOT NULL CHECK (jsonb_typeof(content) = 'object'),
    content_digest   bytea   NOT NULL CHECK (octet_length(content_digest) = 32),   -- of the original content
    artifact_id      uuid,
    provider_id      text    CHECK (provider_id ~ '^(claude|codex|agy|api:[a-z0-9][a-z0-9_-]{0,62})$'),
    is_final         boolean NOT NULL DEFAULT false,       -- last assistant_text of an attempt
    covers_from_turn integer CHECK (covers_from_turn >= 1),
    covers_to_turn   integer CHECK (covers_to_turn >= 1),
    provider_visible boolean NOT NULL DEFAULT true,
    created_at_ms    bigint  NOT NULL,
    redacted_at_ms   bigint,                               -- latest redaction
    redaction_reason text    CHECK (length(redaction_reason) BETWEEN 1 AND 1000),
    redaction_no     integer NOT NULL DEFAULT 0 CHECK (redaction_no >= 0),   -- number of redactions applied
    PRIMARY KEY (run_id, seq),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, run_id, turn_id) REFERENCES daromadar.turns (workspace_id, run_id, turn_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, artifact_id) REFERENCES daromadar.artifacts (workspace_id, artifact_id)
        ON DELETE SET NULL (artifact_id),
    CHECK ((redacted_at_ms IS NULL) = (redaction_reason IS NULL)),
    CHECK ((redaction_no = 0) = (redacted_at_ms IS NULL)),
    CHECK (role = CASE kind WHEN 'owner_input' THEN 'owner' WHEN 'owner_note' THEN 'owner' WHEN 'answer' THEN 'owner'
                            WHEN 'assistant_text' THEN 'assistant' WHEN 'question' THEN 'assistant'
                            ELSE 'daemon' END),
    CHECK (kind NOT IN ('question','answer') OR call_id IS NOT NULL),
    CHECK (kind <> 'turn_input' OR (turn_no IS NOT NULL AND turn_id IS NULL)),
    CHECK ((kind = 'summary') = (covers_from_turn IS NOT NULL)),
    CHECK ((covers_from_turn IS NULL) = (covers_to_turn IS NULL)),
    CHECK (covers_from_turn IS NULL OR covers_from_turn <= covers_to_turn),
    CHECK (NOT is_final OR kind = 'assistant_text')
);
CREATE INDEX messages_turn     ON daromadar.messages (turn_id) WHERE turn_id IS NOT NULL;
CREATE INDEX messages_artifact ON daromadar.messages (artifact_id) WHERE artifact_id IS NOT NULL;
CREATE UNIQUE INDEX messages_one_turn_input ON daromadar.messages (run_id, turn_no) WHERE kind = 'turn_input';
CREATE UNIQUE INDEX messages_one_summary    ON daromadar.messages (run_id, covers_from_turn, covers_to_turn) WHERE kind = 'summary';
CREATE UNIQUE INDEX messages_one_question   ON daromadar.messages (call_id) WHERE kind = 'question';
CREATE UNIQUE INDEX messages_one_answer     ON daromadar.messages (call_id) WHERE kind = 'answer';

CREATE FUNCTION daromadar.messages_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.run_id, NEW.seq, NEW.message_id, NEW.turn_no, NEW.turn_id, NEW.call_id, NEW.kind,
        NEW.role, NEW.trust, NEW.taint, NEW.content_digest, NEW.covers_from_turn, NEW.covers_to_turn, NEW.created_at_ms)
       IS DISTINCT FROM
       (OLD.workspace_id, OLD.run_id, OLD.seq, OLD.message_id, OLD.turn_no, OLD.turn_id, OLD.call_id, OLD.kind,
        OLD.role, OLD.trust, OLD.taint, OLD.content_digest, OLD.covers_from_turn, OLD.covers_to_turn, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'messages: identity columns are immutable' USING ERRCODE = 'check_violation';
    END IF;
    -- a redaction is the only content change; every redaction takes redaction_no + 1 (spec 08 §9.2: repeatable,
    -- so a second leak found later in an already redacted row can still be removed)
    IF NEW.redaction_no <> OLD.redaction_no
       AND NOT (NEW.redaction_no = OLD.redaction_no + 1 AND NEW.redacted_at_ms IS NOT NULL) THEN
        RAISE EXCEPTION 'messages: redaction_no advances by one per redaction' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.content IS DISTINCT FROM OLD.content
       AND NOT (NEW.redaction_no = OLD.redaction_no + 1 AND NEW.redacted_at_ms IS NOT NULL) THEN
        RAISE EXCEPTION 'messages: content changes only by a redaction (redaction_no + 1)' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.redacted_at_ms, NEW.redaction_reason) IS DISTINCT FROM (OLD.redacted_at_ms, OLD.redaction_reason)
       AND NEW.redaction_no = OLD.redaction_no THEN
        RAISE EXCEPTION 'messages: redaction columns change only with redaction_no + 1' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER messages_guard BEFORE UPDATE ON daromadar.messages FOR EACH ROW EXECUTE FUNCTION daromadar.messages_guard();
```

The `messages.kind` list is spec 12 §12's, which owns its meaning; a new kind is a new migration. Tool calls and
results are not copied into `messages`; renderers join `tool_calls` and `artifacts` by id (spec 12 §12). A `turn_input`
row is built once per `(run, turn_no)`, holds receipts as call ids (spec 12 §11.5) and is reused by every attempt of
that turn; a `summary` row is unique per covered
turn range, so a re-run compaction step stores it once. `artifact_id` is cleared by the column-list `SET NULL`.
Redaction (`redact_message`, `redact_matches`) replaces `content`, sets `redacted_at_ms` / `redaction_reason` to the
latest redaction and increments `redaction_no`; it can be repeated, and `content_digest` (of the original content)
and every identity column stay unchanged.
**Probe:** `ON DELETE SET NULL (column)` is accepted on composite foreign keys on PostgreSQL 16 (feature introduced
in 15).

### 6.4 `0004_call_ledger.sql`

```sql
CREATE TABLE daromadar.tool_calls (
    call_id                uuid    PRIMARY KEY,
    workspace_id           uuid    NOT NULL,
    run_id                 uuid    NOT NULL,
    turn_id                uuid    NOT NULL,
    turn_no                integer NOT NULL CHECK (turn_no >= 1),      -- copied from the attempt row
    attempt                integer NOT NULL CHECK (attempt >= 1),
    call_seq               integer NOT NULL CHECK (call_seq >= 1),
    change_seq             bigint  NOT NULL CHECK (change_seq >= 1),   -- row version from runs.last_change_seq (§9.5)
    vendor_call_id         text    CHECK (length(vendor_call_id) BETWEEN 1 AND 200),   -- api:* (scoped to the model request, spec 05 §8.1) and claude (spec 16 §7.4 step 5); NULL when the client sends none (B14)
    origin                 text    NOT NULL CHECK (origin IN ('mcp','api_provider')),
    tool_name              text    NOT NULL CHECK (tool_name ~ '^[a-z][a-z0-9_]{0,63}$'),
    tool_class             text    NOT NULL CHECK (tool_class IN ('read','idempotent_write','effect')),
    cedar_action           text    NOT NULL CHECK (cedar_action ~ '^[a-z][a-z0-9_]{0,63}$'),
    args                   jsonb   NOT NULL,             -- normalised arguments (spec 16), scrubbed, redactable
    resource_binding       jsonb   NOT NULL CHECK (jsonb_typeof(resource_binding) = 'object'),
    call_digest            bytea   NOT NULL CHECK (octet_length(call_digest) = 32),
    state                  text    NOT NULL CHECK (state IN ('requested','denied','pending_approval','allowed',
                                     'approved','rejected','expired','cancelled','executing','done','failed','indeterminate')),
    deny_source            text    CHECK (deny_source IN ('policy','approval','policy_recheck','turn_paused','skill_scope',
                                     'audit_integrity','attempt_abandoned','run_cancelled')),   -- spec 12 DenySource
    deny_reason            text    CHECK (deny_reason ~ '^[a-z][a-z0-9_]{0,63}$'),   -- reason_code of the DENIED answer (spec 16 §6.6); NULL: spec 12 §6.2's code per deny_source
    reject_source          text    CHECK (reject_source IN ('owner')),              -- spec 12 RejectSource
    fail_kind              text    CHECK (fail_kind IN ('handler','timeout','client_cancelled','interrupted',
                                     'interrupted_idempotent','vault_sealed','binding_changed','reeval_blocked')),
    reason_text            text    CHECK (length(reason_text) <= 4000),           -- scrubbed text shown to the model
    approval_id            uuid,                          -- current approval (FK added below)
    verdict                text    CHECK (verdict IN ('allow','ask','deny')),
    obligations            jsonb   NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(obligations) = 'array'),
    determining_policy_ids text[]  NOT NULL DEFAULT '{}',
    policy_version_id      uuid    REFERENCES daromadar.policy_versions (policy_version_id),
    taint_at_request       integer NOT NULL CHECK (taint_at_request BETWEEN 0 AND 65535),
    taint_added            integer NOT NULL DEFAULT 0 CHECK (taint_added BETWEEN 0 AND 65535),
    result                 jsonb,                         -- scrubbed MCP result content (text <= 50,000 chars), redactable
    result_artifact_id     uuid,
    result_trust           text    CHECK (result_trust IN ('owner','daemon','trusted_tool','untrusted')),
    is_error               boolean,
    execution_ms           bigint  CHECK (execution_ms >= 0),
    receipt_required       boolean NOT NULL DEFAULT false,   -- spec 12 §11.5
    receipt_turn_no        integer CHECK (receipt_turn_no >= 1),   -- turn whose input carried the receipt; NULL = owed
    owner_annotation       jsonb   CHECK (owner_annotation IS NULL OR jsonb_typeof(owner_annotation) = 'object'),
    owner_annotated_at_ms  bigint,
    requested_at_ms        bigint  NOT NULL,
    decided_at_ms          bigint,
    executing_at_ms        bigint,
    executing_from         text    CHECK (executing_from IN ('allowed','approved')),   -- state the marker left: in-turn / exec:{id}
    finished_at_ms         bigint,
    redacted_at_ms         bigint,                        -- latest redaction
    redaction_no           integer NOT NULL DEFAULT 0 CHECK (redaction_no >= 0),   -- number of redactions applied
    trace_id               text    CHECK (trace_id ~ '^[0-9a-f]{32}$'),
    span_id                text    CHECK (span_id ~ '^[0-9a-f]{16}$'),
    UNIQUE (workspace_id, call_id),
    UNIQUE (workspace_id, run_id, turn_id, call_id, call_digest),
    UNIQUE (turn_id, call_seq),
    FOREIGN KEY (workspace_id, run_id, turn_id) REFERENCES daromadar.turns (workspace_id, run_id, turn_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, result_artifact_id) REFERENCES daromadar.artifacts (workspace_id, artifact_id)
        ON DELETE SET NULL (result_artifact_id),
    CHECK (state NOT IN ('pending_approval','allowed','approved') OR verdict IS NOT NULL),
    CHECK ((verdict IS NULL) = (decided_at_ms IS NULL)),
    CHECK ((state = 'denied') = (deny_source IS NOT NULL)),
    CHECK ((state = 'rejected') = (reject_source IS NOT NULL)),
    CHECK ((state = 'failed') = (fail_kind IS NOT NULL)),
    CHECK (deny_source IS DISTINCT FROM 'policy' OR deny_reason IS NOT NULL),
    CHECK (fail_kind IS DISTINCT FROM 'interrupted_idempotent' OR tool_class = 'idempotent_write'),
    CHECK (state NOT IN ('pending_approval','approved') OR approval_id IS NOT NULL),
    CHECK (state NOT IN ('executing','indeterminate') OR executing_at_ms IS NOT NULL),
    CHECK ((executing_at_ms IS NULL) = (executing_from IS NULL)),
    CHECK ((state IN ('denied','rejected','expired','cancelled','done','failed','indeterminate')) = (finished_at_ms IS NOT NULL)),
    CHECK (state NOT IN ('done','failed') OR is_error IS NOT NULL),
    CHECK ((result IS NULL AND result_artifact_id IS NULL) OR result_trust IS NOT NULL),
    CHECK (state <> 'indeterminate' OR tool_class = 'effect'),
    CHECK (receipt_turn_no IS NULL OR receipt_required),
    CHECK ((owner_annotation IS NULL) = (owner_annotated_at_ms IS NULL)),
    CHECK (owner_annotation IS NULL OR state = 'indeterminate'),
    CHECK ((redaction_no = 0) = (redacted_at_ms IS NULL))
);
CREATE UNIQUE INDEX tool_calls_vendor_dedupe ON daromadar.tool_calls (turn_id, vendor_call_id) WHERE vendor_call_id IS NOT NULL;
CREATE INDEX tool_calls_run      ON daromadar.tool_calls (run_id, requested_at_ms);
CREATE INDEX tool_calls_turn_no  ON daromadar.tool_calls (run_id, turn_no, attempt, call_seq);
CREATE INDEX tool_calls_open     ON daromadar.tool_calls (run_id) WHERE state IN ('requested','pending_approval','allowed','approved','executing');
CREATE INDEX tool_calls_owed     ON daromadar.tool_calls (run_id) WHERE receipt_required AND receipt_turn_no IS NULL;
CREATE INDEX tool_calls_artifact ON daromadar.tool_calls (result_artifact_id) WHERE result_artifact_id IS NOT NULL;
CREATE INDEX tool_calls_policy   ON daromadar.tool_calls (policy_version_id) WHERE policy_version_id IS NOT NULL;
CREATE UNIQUE INDEX tool_calls_change ON daromadar.tool_calls (run_id, change_seq);

ALTER TABLE daromadar.messages ADD FOREIGN KEY (workspace_id, call_id)
    REFERENCES daromadar.tool_calls (workspace_id, call_id) ON DELETE CASCADE;
CREATE INDEX messages_call ON daromadar.messages (call_id) WHERE call_id IS NOT NULL;
ALTER TABLE daromadar.artifacts ADD FOREIGN KEY (workspace_id, source_call_id)
    REFERENCES daromadar.tool_calls (workspace_id, call_id) ON DELETE SET NULL (source_call_id);
CREATE INDEX artifacts_call ON daromadar.artifacts (source_call_id) WHERE source_call_id IS NOT NULL;

-- Generated from spec 12 §5.2 (the owner of the ledger) can_transition(from, to, class); tested exhaustively on
-- both sides. No approved -> done: post-turn execution always commits executing.
CREATE FUNCTION daromadar.call_transition_ok(from_s text, to_s text, cls text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog AS $$
    SELECT (from_s, to_s) IN (VALUES
        ('requested','denied'), ('requested','pending_approval'), ('requested','allowed'),
        ('pending_approval','approved'), ('pending_approval','rejected'), ('pending_approval','expired'),
        ('pending_approval','cancelled'),
        ('allowed','executing'), ('allowed','failed'),
        ('approved','executing'), ('approved','failed'), ('approved','pending_approval'), ('approved','cancelled'),
        ('executing','done'), ('executing','failed'))
    OR (cls = 'effect' AND (from_s, to_s) = ('executing','indeterminate'))
    OR (cls = 'read'   AND (from_s, to_s) = ('allowed','done'))
$$;

CREATE FUNCTION daromadar.tool_calls_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.run_id, NEW.turn_id, NEW.turn_no, NEW.attempt, NEW.call_seq, NEW.vendor_call_id,
        NEW.origin, NEW.tool_name, NEW.tool_class, NEW.cedar_action, NEW.call_digest, NEW.taint_at_request,
        NEW.requested_at_ms)
       IS DISTINCT FROM
       (OLD.workspace_id, OLD.run_id, OLD.turn_id, OLD.turn_no, OLD.attempt, OLD.call_seq, OLD.vendor_call_id,
        OLD.origin, OLD.tool_name, OLD.tool_class, OLD.cedar_action, OLD.call_digest, OLD.taint_at_request,
        OLD.requested_at_ms) THEN
        RAISE EXCEPTION 'tool_calls: identity columns are immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.state <> OLD.state AND NOT daromadar.call_transition_ok(OLD.state, NEW.state, OLD.tool_class) THEN
        RAISE EXCEPTION 'tool_calls: illegal transition % -> %', OLD.state, NEW.state USING ERRCODE = 'check_violation';
    END IF;
    -- every redaction takes redaction_no + 1 and may be repeated (spec 08 §9.2); the first result write is the only
    -- other change of args/result
    IF NEW.redaction_no <> OLD.redaction_no
       AND NOT (NEW.redaction_no = OLD.redaction_no + 1 AND NEW.redacted_at_ms IS NOT NULL) THEN
        RAISE EXCEPTION 'tool_calls: redaction_no advances by one per redaction' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.args, NEW.result) IS DISTINCT FROM (OLD.args, OLD.result)
       AND NOT (NEW.redaction_no = OLD.redaction_no + 1 AND NEW.redacted_at_ms IS NOT NULL)
       AND NOT (OLD.result IS NULL AND NEW.args = OLD.args AND NEW.redaction_no = OLD.redaction_no) THEN
        RAISE EXCEPTION 'tool_calls: args/result change only by first write or a redaction (redaction_no + 1)' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.redacted_at_ms IS DISTINCT FROM OLD.redacted_at_ms AND NEW.redaction_no = OLD.redaction_no THEN
        RAISE EXCEPTION 'tool_calls: redacted_at_ms changes only with redaction_no + 1' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.receipt_turn_no IS NOT NULL AND NEW.receipt_turn_no IS DISTINCT FROM OLD.receipt_turn_no
       AND NOT (NEW.receipt_turn_no IS NULL AND (
            NEW.owner_annotated_at_ms IS DISTINCT FROM OLD.owner_annotated_at_ms
            OR EXISTS (SELECT 1 FROM daromadar.turns t       -- end_turn / abandon_turn update the turn first
                       WHERE t.run_id = OLD.run_id AND t.turn_no = OLD.receipt_turn_no
                         AND NOT EXISTS (SELECT 1 FROM daromadar.turns l   -- the last attempt decides
                                         WHERE l.run_id = t.run_id AND l.turn_no = t.turn_no AND l.attempt > t.attempt)
                         AND ((t.state = 'finished'
                               AND t.outcome IN ('quota_exhausted','provider_error','interrupted','not_started'))
                              OR (t.state = 'abandoned' AND (t.stop_violation OR t.stop_refusal)))))) THEN
        RAISE EXCEPTION 'tool_calls: a reported receipt is owed again only by a new owner annotation or the failed end of the reporting turn' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.change_seq <= OLD.change_seq          -- referential SET NULL of approval_id / result_artifact_id is exempt
       AND (to_jsonb(NEW) - 'approval_id' - 'result_artifact_id') IS DISTINCT FROM
           (to_jsonb(OLD) - 'approval_id' - 'result_artifact_id') THEN
        RAISE EXCEPTION 'tool_calls: every update takes a new change_seq' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER tool_calls_guard BEFORE UPDATE ON daromadar.tool_calls FOR EACH ROW EXECUTE FUNCTION daromadar.tool_calls_guard();

CREATE TABLE daromadar.approvals (
    approval_id            uuid    PRIMARY KEY,
    workspace_id           uuid    NOT NULL,
    run_id                 uuid    NOT NULL,
    kind                   text    NOT NULL CHECK (kind IN ('tool','egress','budget')),   -- spec 07 §13.1
    turn_id                uuid,                                 -- kind 'tool' only
    call_id                uuid,                                 -- kind 'tool' only
    call_digest            bytea   CHECK (octet_length(call_digest) = 32),
    egress_origin          text    CHECK (egress_origin ~ '^[a-z][a-z0-9+.-]*://[^/?#\s]+$' AND length(split_part(egress_origin, '://', 2)) <= 300),   -- kind 'egress'; authority 1..300 chars (PostgreSQL regex bounds max 255, so the length is checked outside the pattern)
    egress_attempts        integer NOT NULL DEFAULT 1 CHECK (egress_attempts >= 1),        -- refused connections counted on the card
    budget_threshold       bigint  CHECK (budget_threshold > 0),                           -- kind 'budget'
    obligations            jsonb   NOT NULL CHECK (jsonb_typeof(obligations) = 'array' AND jsonb_array_length(obligations) >= 1),
    card                   jsonb   NOT NULL CHECK (jsonb_typeof(card) = 'object'),         -- scrubbed ApprovalSummary (spec 07 §13.2)
    policy_version_id      uuid    NOT NULL REFERENCES daromadar.policy_versions (policy_version_id),
    promise_name           text,                                 -- zaamin named promise (brief §6.3); NULL for egress
    state                  text    NOT NULL CHECK (state IN ('pending','approved','rejected','expired','cancelled')),
    decision               text    CHECK (decision IN ('allow_once','allow_for_run','always_allow_scoped','deny')),
    feedback               text    CHECK (length(feedback) <= 4000),
    decided_by_actor_id    uuid,                                 -- an owner actor (trigger below)
    decided_via            text    CHECK (decided_via IN ('console','cli','api')),
    close_reason           text    CHECK (close_reason ~ '^[a-z][a-z0-9_]{0,63}$'),   -- expired / cancelled cause
    settled_at_ms          bigint,
    deadline_ms            bigint  NOT NULL,                     -- store clock (§2); TTL per spec 07 §13.3
    inline_wait_ms         bigint  NOT NULL CHECK (inline_wait_ms >= 0),
    tribunal_advisory      jsonb,                                 -- advisory only, never decides
    created_at_ms          bigint  NOT NULL,
    promise_resolved_at_ms bigint,
    control_mac            bytea   CHECK (octet_length(control_mac) = 32),   -- §6.10, Allow* decisions only
    UNIQUE (workspace_id, approval_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, run_id, turn_id, call_id, call_digest)
        REFERENCES daromadar.tool_calls (workspace_id, run_id, turn_id, call_id, call_digest) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, decided_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    CHECK ((kind = 'tool') = (call_id IS NOT NULL)),
    CHECK ((call_id IS NULL) = (turn_id IS NULL) AND (call_id IS NULL) = (call_digest IS NULL)),
    CHECK ((kind = 'egress') = (egress_origin IS NOT NULL)),
    CHECK ((kind = 'budget') = (budget_threshold IS NOT NULL)),
    CHECK (kind = 'egress' OR egress_attempts = 1),
    CHECK (CASE WHEN kind = 'egress' THEN promise_name IS NULL
                ELSE promise_name = 'approval:' || approval_id::text END),
    CHECK (kind <> 'egress' OR decision IS DISTINCT FROM 'allow_once'),    -- spec 07 §14.2
    CHECK ((state = 'pending') = (settled_at_ms IS NULL)),
    CHECK (CASE state
             WHEN 'approved' THEN coalesce(decision IN ('allow_once','allow_for_run','always_allow_scoped'), false)
             WHEN 'rejected' THEN coalesce(decision = 'deny', false)
             ELSE decision IS NULL END),
    CHECK ((decision IS NULL) = (decided_by_actor_id IS NULL)),
    CHECK ((decision IS NULL) = (decided_via IS NULL)),
    CHECK ((state IN ('expired','cancelled')) = (close_reason IS NOT NULL)),
    CHECK (feedback IS NULL OR decision = 'deny'),
    CHECK (promise_resolved_at_ms IS NULL OR (state <> 'pending' AND promise_name IS NOT NULL)),
    CHECK (coalesce(decision IN ('allow_once','allow_for_run','always_allow_scoped'), false) = (control_mac IS NOT NULL))
);
CREATE UNIQUE INDEX approvals_one_pending_per_call ON daromadar.approvals (call_id) WHERE state = 'pending' AND kind = 'tool';
CREATE UNIQUE INDEX approvals_one_egress_card      ON daromadar.approvals (run_id, egress_origin) WHERE state = 'pending' AND kind = 'egress';
CREATE UNIQUE INDEX approvals_one_budget_pending   ON daromadar.approvals (run_id) WHERE state = 'pending' AND kind = 'budget';
CREATE INDEX approvals_egress_deadline ON daromadar.approvals (deadline_ms) WHERE state = 'pending' AND kind = 'egress';
CREATE INDEX approvals_call     ON daromadar.approvals (call_id) WHERE call_id IS NOT NULL;
CREATE INDEX approvals_run      ON daromadar.approvals (run_id, created_at_ms);
CREATE INDEX approvals_pending  ON daromadar.approvals (workspace_id, created_at_ms, approval_id) WHERE state = 'pending';
CREATE INDEX approvals_unsynced ON daromadar.approvals (settled_at_ms)
    WHERE state <> 'pending' AND promise_name IS NOT NULL AND promise_resolved_at_ms IS NULL;
CREATE INDEX approvals_policy   ON daromadar.approvals (policy_version_id);
CREATE INDEX approvals_decider  ON daromadar.approvals (decided_by_actor_id) WHERE decided_by_actor_id IS NOT NULL;

ALTER TABLE daromadar.tool_calls ADD FOREIGN KEY (workspace_id, approval_id)
    REFERENCES daromadar.approvals (workspace_id, approval_id) ON DELETE SET NULL (approval_id);
CREATE INDEX tool_calls_approval ON daromadar.tool_calls (approval_id) WHERE approval_id IS NOT NULL;

CREATE FUNCTION daromadar.is_owner_actor(ws uuid, a uuid) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog AS $$
    SELECT EXISTS (SELECT 1 FROM daromadar.actors
                   WHERE workspace_id = ws AND actor_id = a AND kind = 'human' AND role = 'owner'
                     AND disabled_at_ms IS NULL)
$$;

CREATE FUNCTION daromadar.approvals_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF daromadar.remac_only(TG_TABLE_NAME, to_jsonb(OLD), to_jsonb(NEW)) THEN RETURN NEW; END IF;   -- §6.10
        IF (NEW.workspace_id, NEW.run_id, NEW.kind, NEW.turn_id, NEW.call_id, NEW.call_digest, NEW.egress_origin,
            NEW.budget_threshold, NEW.obligations, NEW.promise_name, NEW.deadline_ms, NEW.inline_wait_ms, NEW.created_at_ms)
           IS DISTINCT FROM
           (OLD.workspace_id, OLD.run_id, OLD.kind, OLD.turn_id, OLD.call_id, OLD.call_digest, OLD.egress_origin,
            OLD.budget_threshold, OLD.obligations, OLD.promise_name, OLD.deadline_ms, OLD.inline_wait_ms, OLD.created_at_ms) THEN
            RAISE EXCEPTION 'approvals: identity columns are immutable' USING ERRCODE = 'check_violation';
        END IF;
        IF OLD.state <> 'pending' AND (NEW.state, NEW.decision, NEW.feedback, NEW.decided_by_actor_id, NEW.decided_via,
                                       NEW.close_reason, NEW.settled_at_ms, NEW.control_mac)
           IS DISTINCT FROM (OLD.state, OLD.decision, OLD.feedback, OLD.decided_by_actor_id, OLD.decided_via,
                             OLD.close_reason, OLD.settled_at_ms, OLD.control_mac) THEN
            RAISE EXCEPTION 'approvals: a settled approval is final' USING ERRCODE = 'check_violation';
        END IF;
        IF NEW.egress_attempts < OLD.egress_attempts THEN
            RAISE EXCEPTION 'approvals: egress_attempts may only grow' USING ERRCODE = 'check_violation';
        END IF;
        IF OLD.promise_resolved_at_ms IS NOT NULL AND NEW.promise_resolved_at_ms IS DISTINCT FROM OLD.promise_resolved_at_ms THEN
            RAISE EXCEPTION 'approvals: promise_resolved_at_ms is set once' USING ERRCODE = 'check_violation';
        END IF;
    END IF;
    IF NEW.decided_by_actor_id IS NOT NULL AND NOT daromadar.is_owner_actor(NEW.workspace_id, NEW.decided_by_actor_id) THEN
        RAISE EXCEPTION 'approvals: only an enabled owner actor decides (INV-08)' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER approvals_guard BEFORE INSERT OR UPDATE ON daromadar.approvals
    FOR EACH ROW EXECUTE FUNCTION daromadar.approvals_guard();

CREATE TABLE daromadar.grants (                            -- spec 07 §11.1 Grant, one row per grant
    grant_id                uuid    PRIMARY KEY,
    workspace_id            uuid    NOT NULL,
    actor_id                uuid    NOT NULL,                 -- principal the grant applies to (the run's actor)
    granted_by_actor_id     uuid    NOT NULL,                 -- the owner who decided
    source_approval_id      uuid    NOT NULL,                 -- created_from_approval (grant_digest tag 17); no FK, see below
    scope                   text    NOT NULL CHECK (scope IN ('once','run','permanent')),
    run_id                  uuid,
    once_call_id            uuid,                     -- spec 07 GrantScope::Once.call_id; grant_digest tag 18
    obligation_kind         text    NOT NULL CHECK (obligation_kind IN ('rule_ask','taint_step_up','soft_budget')),
    rule_id                 text    CHECK (rule_id ~ '^[A-Za-z0-9_.:-]{1,128}$'),
    cedar_action            text    NOT NULL CHECK (cedar_action ~ '^[a-z][a-z0-9_]{0,63}$'),   -- PolicyAction
    resource_constraint     jsonb   NOT NULL CHECK (jsonb_typeof(resource_constraint) = 'object'
                                      AND resource_constraint->>'kind' IN ('call_digest','origin','handle_at_origin','binary',
                                          'path','path_prefix','memory_scope','schedule_op','any_resource')),
    call_digest             bytea   CHECK (octet_length(call_digest) = 32),   -- copy of a call_digest constraint, for indexing
    taint_snapshot          integer CHECK (taint_snapshot BETWEEN 1 AND 65535),
    soft_threshold          bigint  CHECK (soft_threshold > 0),
    uses_remaining          integer CHECK (uses_remaining IN (0, 1)),          -- Some(1) for once grants, else NULL
    policy_hash_at_creation bytea   NOT NULL CHECK (octet_length(policy_hash_at_creation) = 32),
    grant_digest            bytea   NOT NULL CHECK (octet_length(grant_digest) = 32),   -- spec 07, domain daromadar.grant.v1
    created_at_ms           bigint  NOT NULL,
    expires_at_ms           bigint,
    last_used_at_ms         bigint,
    consumed_by_call_id     uuid,
    revoked_at_ms           bigint,
    revoked_by_actor_id     uuid,
    revoke_reason           text    CHECK (length(revoke_reason) <= 1000),
    control_mac             bytea   NOT NULL CHECK (octet_length(control_mac) = 32),   -- §6.10, over grant_digest
    UNIQUE (workspace_id, grant_id),
    FOREIGN KEY (workspace_id, actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, granted_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, revoked_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, once_call_id) REFERENCES daromadar.tool_calls (workspace_id, call_id),
    CHECK ((scope = 'permanent') = (run_id IS NULL)),
    CHECK ((scope = 'once') = (uses_remaining IS NOT NULL)),
    CHECK ((scope = 'once') = (once_call_id IS NOT NULL)),
    CHECK (consumed_by_call_id IS NULL OR consumed_by_call_id = once_call_id),
    CHECK ((scope = 'once') = (resource_constraint->>'kind' = 'call_digest')),
    CHECK ((resource_constraint->>'kind' = 'call_digest') = (call_digest IS NOT NULL)),
    CHECK (call_digest IS NULL OR resource_constraint->>'digest' = encode(call_digest, 'hex')),
    CHECK ((obligation_kind = 'rule_ask') = (rule_id IS NOT NULL)),
    CHECK ((obligation_kind = 'taint_step_up') = (taint_snapshot IS NOT NULL)),
    CHECK ((obligation_kind = 'soft_budget') = (soft_threshold IS NOT NULL)),
    CHECK (obligation_kind = 'rule_ask' OR scope <> 'permanent'),       -- spec 07 §11.3: capped to Run
    CHECK ((consumed_by_call_id IS NULL) = (uses_remaining IS DISTINCT FROM 0)),
    CHECK ((revoked_at_ms IS NULL) = (revoked_by_actor_id IS NULL))
);
CREATE INDEX grants_candidates ON daromadar.grants (workspace_id, actor_id, cedar_action) WHERE revoked_at_ms IS NULL;
CREATE INDEX grants_run        ON daromadar.grants (run_id) WHERE run_id IS NOT NULL;
CREATE INDEX grants_once_call  ON daromadar.grants (once_call_id) WHERE once_call_id IS NOT NULL;
CREATE INDEX grants_approval   ON daromadar.grants (source_approval_id);
CREATE INDEX grants_list       ON daromadar.grants (workspace_id, created_at_ms DESC, grant_id DESC);

CREATE FUNCTION daromadar.grants_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NOT daromadar.is_owner_actor(NEW.workspace_id, NEW.granted_by_actor_id) THEN
            RAISE EXCEPTION 'grants: only an enabled owner actor grants' USING ERRCODE = 'check_violation';
        END IF;
        IF NOT EXISTS (SELECT 1 FROM daromadar.approvals a
                       WHERE a.workspace_id = NEW.workspace_id AND a.approval_id = NEW.source_approval_id
                         AND a.state = 'approved') THEN
            RAISE EXCEPTION 'grants: source approval must be an approved approval of the workspace' USING ERRCODE = 'check_violation';
        END IF;
        RETURN NEW;
    END IF;
    IF daromadar.remac_only(TG_TABLE_NAME, to_jsonb(OLD), to_jsonb(NEW)) THEN RETURN NEW; END IF;   -- §6.10
    IF (NEW.workspace_id, NEW.actor_id, NEW.granted_by_actor_id, NEW.source_approval_id, NEW.scope, NEW.run_id,
        NEW.once_call_id, NEW.obligation_kind, NEW.rule_id, NEW.cedar_action, NEW.resource_constraint, NEW.call_digest,
        NEW.taint_snapshot, NEW.soft_threshold, NEW.policy_hash_at_creation, NEW.grant_digest, NEW.created_at_ms,
        NEW.expires_at_ms, NEW.control_mac)
       IS DISTINCT FROM
       (OLD.workspace_id, OLD.actor_id, OLD.granted_by_actor_id, OLD.source_approval_id, OLD.scope, OLD.run_id,
        OLD.once_call_id, OLD.obligation_kind, OLD.rule_id, OLD.cedar_action, OLD.resource_constraint, OLD.call_digest,
        OLD.taint_snapshot, OLD.soft_threshold, OLD.policy_hash_at_creation, OLD.grant_digest, OLD.created_at_ms,
        OLD.expires_at_ms, OLD.control_mac) THEN
        RAISE EXCEPTION 'grants: content is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.uses_remaining IS DISTINCT FROM OLD.uses_remaining AND NOT (OLD.uses_remaining = 1 AND NEW.uses_remaining = 0) THEN
        RAISE EXCEPTION 'grants: uses_remaining only goes 1 -> 0' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.revoked_at_ms IS NOT NULL AND (NEW.revoked_at_ms, NEW.revoked_by_actor_id, NEW.revoke_reason)
       IS DISTINCT FROM (OLD.revoked_at_ms, OLD.revoked_by_actor_id, OLD.revoke_reason) THEN
        RAISE EXCEPTION 'grants: revocation is final' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER grants_guard BEFORE INSERT OR UPDATE ON daromadar.grants FOR EACH ROW EXECUTE FUNCTION daromadar.grants_guard();

CREATE TABLE daromadar.budget_reservations (               -- spec 07 §12.3, one row per reservation
    reservation_id  uuid    PRIMARY KEY,                  -- ReserveRequest.reservation_id (idempotency key)
    workspace_id    uuid    NOT NULL,
    run_id          uuid    NOT NULL,
    turn_id         uuid,                                 -- the attempt row; NULL for auxiliary calls (tribunal, compaction: spec 12 D-10)
    attempt         integer CHECK (attempt >= 1),
    aux_key         text    CHECK (aux_key ~ '^(compact:[1-9][0-9]{0,9}|tribunal:(approval|plan):[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$'),
                                                          -- spec 07 §12.3 durable operation key of an auxiliary reservation
    provider_id     text    NOT NULL CHECK (provider_id ~ '^(claude|codex|agy|api:[a-z0-9][a-z0-9_-]{0,62})$'),
    reserved_tokens bigint  NOT NULL CHECK (reserved_tokens >= 0),
    charged_tokens  bigint  CHECK (charged_tokens >= 0),
    usage_source    text    CHECK (usage_source IN ('reported','derived','unavailable')),
    state           text    NOT NULL CHECK (state IN ('open','reconciled','released','charged_unknown')),
    created_at_ms   bigint  NOT NULL,
    closed_at_ms    bigint,
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, run_id, turn_id) REFERENCES daromadar.turns (workspace_id, run_id, turn_id) ON DELETE CASCADE,
    CHECK ((turn_id IS NULL) = (attempt IS NULL)),
    CHECK ((turn_id IS NULL) = (aux_key IS NOT NULL)),
    CHECK ((state = 'open') = (closed_at_ms IS NULL)),
    CHECK ((state = 'open') = (charged_tokens IS NULL)),
    CHECK (state <> 'released' OR charged_tokens = 0),
    CHECK (state <> 'charged_unknown' OR (charged_tokens = reserved_tokens AND usage_source = 'unavailable')),
    CHECK (state <> 'reconciled' OR usage_source IS NOT NULL)
);
CREATE UNIQUE INDEX budget_one_per_attempt ON daromadar.budget_reservations (turn_id) WHERE turn_id IS NOT NULL;
CREATE INDEX budget_open ON daromadar.budget_reservations (run_id) WHERE state = 'open';
CREATE INDEX budget_open_aux ON daromadar.budget_reservations (run_id, aux_key) WHERE state = 'open' AND aux_key IS NOT NULL;
CREATE INDEX budget_run  ON daromadar.budget_reservations (run_id, created_at_ms);
CREATE INDEX budget_gc   ON daromadar.budget_reservations (closed_at_ms) WHERE state <> 'open';

CREATE FUNCTION daromadar.budget_reservations_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.reservation_id, NEW.workspace_id, NEW.run_id, NEW.turn_id, NEW.attempt, NEW.aux_key, NEW.provider_id,
        NEW.reserved_tokens, NEW.created_at_ms)
       IS DISTINCT FROM (OLD.reservation_id, OLD.workspace_id, OLD.run_id, OLD.turn_id, OLD.attempt, OLD.aux_key,
        OLD.provider_id, OLD.reserved_tokens, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'budget_reservations: identity is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.state <> 'open' AND ROW(NEW.*) IS DISTINCT FROM ROW(OLD.*) THEN
        RAISE EXCEPTION 'budget_reservations: a closed reservation is final' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER budget_reservations_guard BEFORE UPDATE ON daromadar.budget_reservations
    FOR EACH ROW EXECUTE FUNCTION daromadar.budget_reservations_guard();
```

`resource_constraint` holds the canonical JSON form of spec 07's `GrantConstraint`, one object per variant:
`{"kind":"call_digest","digest":"<hex64>"}`, `{"kind":"origin","origin":…,"methods":[…]|null,"handle":…|null}`,
`{"kind":"handle_at_origin","handle":…,"origin":…}`, `{"kind":"binary","name":…}`, `{"kind":"path","path":…}`,
`{"kind":"path_prefix","dir":…}`, `{"kind":"memory_scope","scope":…}`, `{"kind":"schedule_op","op":…}`,
`{"kind":"any_resource"}`. `methods` is sorted and deduplicated. `PgControlStore` decodes it with
`#[serde(deny_unknown_fields)]` into `GrantConstraint`, so a round trip never widens a grant; matching
(`Grant::matches`, spec 07 §11.2) runs in Rust on the decoded value. `grant_digest` is computed by spec 07 over every
grant field including the constraint, `taint_snapshot` and `soft_threshold` (domain `daromadar.grant.v1`, tag table in
spec 07).

`source_approval_id` is covered by `grant_digest` (tag 17), so it is NOT NULL and immutable, and it has no foreign key:
a permanent grant outlives the run GC that deletes its approval (§11), and a referential `SET NULL` would make the
recomputed digest differ and the grant fail its MAC check. The insert branch of `grants_guard` checks instead that
the approval exists in the same workspace and is `approved` (`decide_approval` updates the approval before inserting
its grants, §13). After GC the id is a dangling reference kept for audit, like `audit_events.run_id`.

A `once` grant names the one call it was made for: `once_call_id` (spec 07 `GrantScope::Once.call_id`, grant_digest
tag 18) is NOT NULL exactly for scope `once`, references that call in the same workspace, and is immutable. Two calls
with identical arguments and binding have the same `call_digest`, so the digest alone does not tell them apart;
`consume_once` therefore requires `once_call_id = $call` as well as `uses_remaining = 1`, and `consumed_by_call_id`
can only ever be that call (CHECK). A sibling call with the same digest neither consumes the grant nor is discharged
by it.

Auxiliary reservations (tribunal reviews and compaction, spec 12 D-10) have no attempt row; they carry `aux_key`,
the durable operation key of spec 07 §12.3 (`compact:<turn_no>`, `tribunal:approval:<approval_id>`,
`tribunal:plan:<message_id>`, spec 07 `AuxKey`), and exactly one of `turn_id` and `aux_key` is set. A re-run of the
auxiliary step after a crash finds its earlier open rows by `(run_id, aux_key)` (`budget_open_aux`) and closes them
with `settle_orphans(OrphanScope::Aux { .. })` (§13).

### 6.5 `0005_schedules_notifications.sql`

```sql
CREATE TABLE daromadar.schedules (
    schedule_id               uuid    PRIMARY KEY,           -- daromadar id; the engine's cron id is zaamin_schedule_id (§10.1)
    workspace_id              uuid    NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    owner_actor_id            uuid    NOT NULL,
    kind                      text    NOT NULL CHECK (kind IN ('cron','once','followup')),   -- spec 12 §15
    name                      text    NOT NULL CHECK (name ~ '^[a-z0-9][a-z0-9_-]{0,62}$'),
    cron_expr                 text    CHECK (length(cron_expr) BETWEEN 1 AND 200),
    time_zone                 text    CHECK (length(time_zone) BETWEEN 1 AND 64),
    misfire_policy            text    CHECK (misfire_policy IN ('skip','run_once','run_all')),
    due_at_ms                 bigint,                         -- once / followup
    end_at_ms                 bigint,                         -- cron only: no tick at or after it is admitted (§6.5)
    overlap                   text    NOT NULL DEFAULT 'skip' CHECK (overlap IN ('skip','queue','allow')),   -- MAC'd, immutable
    task_text                 text    NOT NULL CHECK (length(task_text) BETWEEN 1 AND 20000),   -- owner-approved instruction
    skill_id                  uuid,
    routing_role              text    NOT NULL CHECK (routing_role ~ '^[a-z0-9_-]{1,64}$'),
    created_by_run_id         uuid,                          -- origin run (followup parent)
    created_by_call_id        uuid,                          -- the schedule_create call
    origin_call_digest        bytea   CHECK (octet_length(origin_call_digest) = 32),   -- schedule_create idempotency (spec 12 §15)
    taint_at_create           integer NOT NULL DEFAULT 0 CHECK (taint_at_create BETWEEN 0 AND 65535),
    trusted_origins_at_create text[]  NOT NULL DEFAULT '{}',
    zaamin_run_id             uuid,                          -- the 'followup' workflow run for kind once / followup
    zaamin_schedule_id        uuid,                          -- kind cron: id returned by RunAdmin::schedule (§10.1); set once
    enabled                   boolean NOT NULL DEFAULT true,
    created_at_ms             bigint  NOT NULL,
    updated_at_ms             bigint  NOT NULL,
    engine_registered_at_ms   bigint,
    cancelled_at_ms           bigint,
    last_tick_ms              bigint,
    last_tick_outcome         text    CHECK (last_tick_outcome IN ('started','skipped_overlap','skipped_disabled',
                                         'skipped_expired','skipped_queue_full','failed')),
    last_fired_at_ms          bigint,
    last_run_id               uuid,
    control_mac               bytea   NOT NULL CHECK (octet_length(control_mac) = 32),   -- §6.10, immutable
    UNIQUE (workspace_id, schedule_id),
    FOREIGN KEY (workspace_id, owner_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, skill_id) REFERENCES daromadar.skills (workspace_id, skill_id),
    FOREIGN KEY (workspace_id, created_by_run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE SET NULL (created_by_run_id),
    FOREIGN KEY (workspace_id, last_run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE SET NULL (last_run_id),
    FOREIGN KEY (workspace_id, created_by_call_id) REFERENCES daromadar.tool_calls (workspace_id, call_id) ON DELETE SET NULL (created_by_call_id),
    CHECK ((kind = 'cron') = (cron_expr IS NOT NULL)),
    CHECK ((kind = 'cron') = (time_zone IS NOT NULL)),
    CHECK ((kind = 'cron') = (misfire_policy IS NOT NULL)),
    CHECK ((kind = 'cron') = (due_at_ms IS NULL)),
    CHECK (end_at_ms IS NULL OR (kind = 'cron' AND end_at_ms > created_at_ms)),
    CHECK (kind <> 'followup' OR created_by_run_id IS NOT NULL OR engine_registered_at_ms IS NOT NULL),
    CHECK (zaamin_run_id IS NULL OR kind <> 'cron'),
    CHECK (zaamin_schedule_id IS NULL OR kind = 'cron'),
    CHECK (kind <> 'cron' OR engine_registered_at_ms IS NULL OR zaamin_schedule_id IS NOT NULL),
    CHECK ((taint_at_create = 0) OR created_by_run_id IS NOT NULL OR engine_registered_at_ms IS NOT NULL),
    CHECK (cancelled_at_ms IS NULL OR NOT enabled)
);
CREATE UNIQUE INDEX schedules_live_name   ON daromadar.schedules (workspace_id, name) WHERE cancelled_at_ms IS NULL;
CREATE UNIQUE INDEX schedules_call_digest ON daromadar.schedules (workspace_id, origin_call_digest) WHERE origin_call_digest IS NOT NULL;
CREATE INDEX schedules_engine_todo ON daromadar.schedules (created_at_ms) WHERE engine_registered_at_ms IS NULL AND cancelled_at_ms IS NULL;
CREATE INDEX schedules_created_by  ON daromadar.schedules (created_by_run_id) WHERE created_by_run_id IS NOT NULL;
CREATE INDEX schedules_call        ON daromadar.schedules (created_by_call_id) WHERE created_by_call_id IS NOT NULL;
CREATE INDEX schedules_last_run    ON daromadar.schedules (last_run_id) WHERE last_run_id IS NOT NULL;
ALTER TABLE daromadar.runs ADD FOREIGN KEY (workspace_id, schedule_id) REFERENCES daromadar.schedules (workspace_id, schedule_id);

CREATE FUNCTION daromadar.schedules_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF daromadar.remac_only(TG_TABLE_NAME, to_jsonb(OLD), to_jsonb(NEW)) THEN RETURN NEW; END IF;   -- §6.10
    IF (NEW.workspace_id, NEW.owner_actor_id, NEW.kind, NEW.task_text, NEW.cron_expr, NEW.time_zone, NEW.misfire_policy,
        NEW.due_at_ms, NEW.end_at_ms, NEW.overlap, NEW.skill_id, NEW.routing_role, NEW.origin_call_digest,
        NEW.taint_at_create, NEW.trusted_origins_at_create, NEW.created_at_ms, NEW.control_mac)
       IS DISTINCT FROM (OLD.workspace_id, OLD.owner_actor_id, OLD.kind, OLD.task_text, OLD.cron_expr, OLD.time_zone,
        OLD.misfire_policy, OLD.due_at_ms, OLD.end_at_ms, OLD.overlap, OLD.skill_id, OLD.routing_role,
        OLD.origin_call_digest, OLD.taint_at_create, OLD.trusted_origins_at_create, OLD.created_at_ms, OLD.control_mac) THEN
        RAISE EXCEPTION 'schedules: identity and approved instruction are immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.zaamin_schedule_id IS NOT NULL AND NEW.zaamin_schedule_id IS DISTINCT FROM OLD.zaamin_schedule_id THEN
        RAISE EXCEPTION 'schedules: zaamin_schedule_id is immutable once set' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.cancelled_at_ms IS NOT NULL AND (NEW.cancelled_at_ms IS DISTINCT FROM OLD.cancelled_at_ms OR NEW.enabled) THEN
        RAISE EXCEPTION 'schedules: cancellation is final' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER schedules_guard BEFORE UPDATE ON daromadar.schedules FOR EACH ROW EXECUTE FUNCTION daromadar.schedules_guard();

CREATE TABLE daromadar.schedule_ticks (                       -- admission record per (schedule, tick): inserted by enqueue_tick, settled by admit_tick
    workspace_id   uuid    NOT NULL,
    schedule_id    uuid    NOT NULL,
    tick_ms        bigint  NOT NULL,
    state          text    NOT NULL CHECK (state IN ('pending','started','skipped')),
    run_id         uuid,                                   -- the started run; NULL after run GC
    skip_reason    text    CHECK (skip_reason IN ('skipped_overlap','skipped_disabled','skipped_expired','skipped_queue_full')),
    created_at_ms  bigint  NOT NULL,
    updated_at_ms  bigint  NOT NULL,
    PRIMARY KEY (schedule_id, tick_ms),
    FOREIGN KEY (workspace_id, schedule_id) REFERENCES daromadar.schedules (workspace_id, schedule_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE SET NULL (run_id),
    CHECK ((state = 'skipped') = (skip_reason IS NOT NULL)),
    CHECK (state <> 'pending' OR run_id IS NULL)
);
CREATE INDEX schedule_ticks_pending ON daromadar.schedule_ticks (schedule_id, tick_ms) WHERE state = 'pending';
CREATE INDEX schedule_ticks_run     ON daromadar.schedule_ticks (run_id) WHERE run_id IS NOT NULL;
CREATE INDEX schedule_ticks_gc      ON daromadar.schedule_ticks (tick_ms) WHERE state <> 'pending';

CREATE FUNCTION daromadar.schedule_ticks_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.schedule_id, NEW.tick_ms, NEW.created_at_ms)
       IS DISTINCT FROM (OLD.workspace_id, OLD.schedule_id, OLD.tick_ms, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'schedule_ticks: identity is immutable' USING ERRCODE = 'check_violation';
    END IF;
    -- pending -> started | skipped; settled rows change only by the referential SET NULL of run_id
    IF OLD.state <> 'pending' AND (NEW.state, NEW.skip_reason) IS DISTINCT FROM (OLD.state, OLD.skip_reason) THEN
        RAISE EXCEPTION 'schedule_ticks: a settled tick is final' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER schedule_ticks_guard BEFORE UPDATE ON daromadar.schedule_ticks
    FOR EACH ROW EXECUTE FUNCTION daromadar.schedule_ticks_guard();

CREATE TABLE daromadar.notifications (
    notification_id        uuid    PRIMARY KEY,
    workspace_id           uuid    NOT NULL,
    recipient_actor_id     uuid    NOT NULL,
    run_id                 uuid,
    kind                   text    NOT NULL CHECK (kind IN ('approval_requested','question','notify_user','run_completed',
                                     'run_failed','run_cancelled','run_waiting_quota','run_waiting_unseal',
                                     'call_indeterminate','schedule_tick_skipped','breaker_open',
                                     'provider_lockdown_failed','provider_auth_required',
                                     'provider_degraded','provider_certified','memory_review','audit_alert')),
    severity               text    NOT NULL CHECK (severity IN ('info','warning','action_required')),
    trust                  text    NOT NULL CHECK (trust IN ('owner','daemon','untrusted')),   -- INV-12 label
    source_taint           integer NOT NULL DEFAULT 0 CHECK (source_taint BETWEEN 0 AND 65535),  -- run taint at creation
    title                  text    NOT NULL CHECK (length(title) BETWEEN 1 AND 300),
    body                   text    NOT NULL CHECK (length(body) <= 20000),     -- plain text, scrubbed
    options                text[]  NOT NULL DEFAULT '{}',                      -- ask_user answer options
    ref                    jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(ref) = 'object'),
    source_call_id         uuid    UNIQUE,                                     -- notify_user / ask_user call (idempotency)
    read_state             text    NOT NULL DEFAULT 'unread' CHECK (read_state IN ('unread','read','dismissed')),
    response_state         text    CHECK (response_state IN ('open','answered','expired','cancelled')),
    response_message_seq   bigint,
    responded_by_actor_id  uuid,
    deadline_ms            bigint,                                             -- store clock (§2); NULL = no expiry
    promise_resolved_at_ms bigint,                                             -- answer:<notification_id> resolved
    created_at_ms          bigint  NOT NULL,
    read_at_ms             bigint,
    responded_at_ms        bigint,
    redacted_at_ms         bigint,                                             -- latest redaction of body
    redaction_reason       text    CHECK (length(redaction_reason) BETWEEN 1 AND 1000),
    redaction_no           integer NOT NULL DEFAULT 0 CHECK (redaction_no >= 0),
    UNIQUE (workspace_id, notification_id),
    FOREIGN KEY (workspace_id, recipient_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, responded_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, source_call_id) REFERENCES daromadar.tool_calls (workspace_id, call_id) ON DELETE SET NULL (source_call_id),
    CHECK ((kind = 'question') = (response_state IS NOT NULL)),
    CHECK (kind <> 'question' OR run_id IS NOT NULL),
    CHECK (kind = 'question' OR cardinality(options) = 0),
    CHECK (source_taint = 0 OR trust = 'untrusted'),
    CHECK (trust <> 'untrusted' OR kind IN ('question','notify_user')),
    CHECK (coalesce(response_state = 'answered', false) = (response_message_seq IS NOT NULL)),
    CHECK (coalesce(response_state = 'answered', false) = (responded_by_actor_id IS NOT NULL)),
    CHECK (coalesce(response_state IN ('answered','expired','cancelled'), false) = (responded_at_ms IS NOT NULL)),
    CHECK (promise_resolved_at_ms IS NULL OR response_state IN ('answered','expired','cancelled')),
    CHECK ((redacted_at_ms IS NULL) = (redaction_reason IS NULL)),
    CHECK ((redaction_no = 0) = (redacted_at_ms IS NULL))
);
CREATE INDEX notifications_unread ON daromadar.notifications (workspace_id, recipient_actor_id, created_at_ms DESC)
    WHERE read_state = 'unread';
CREATE INDEX notifications_list   ON daromadar.notifications (workspace_id, recipient_actor_id, created_at_ms DESC, notification_id DESC);
CREATE INDEX notifications_open_q ON daromadar.notifications (workspace_id, created_at_ms) WHERE response_state = 'open';
CREATE INDEX notifications_unsynced ON daromadar.notifications (responded_at_ms)
    WHERE response_state IN ('answered','expired','cancelled') AND promise_resolved_at_ms IS NULL;
CREATE INDEX notifications_run    ON daromadar.notifications (run_id) WHERE run_id IS NOT NULL;
CREATE INDEX notifications_gc     ON daromadar.notifications (created_at_ms) WHERE read_state <> 'unread';
CREATE UNIQUE INDEX notifications_one_memory_review ON daromadar.notifications (workspace_id, run_id)
    WHERE kind = 'memory_review';

CREATE FUNCTION daromadar.notifications_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.recipient_actor_id, NEW.kind, NEW.severity, NEW.trust, NEW.source_taint, NEW.title,
        NEW.options, NEW.deadline_ms, NEW.created_at_ms)
       IS DISTINCT FROM
       (OLD.workspace_id, OLD.recipient_actor_id, OLD.kind, OLD.severity, OLD.trust, OLD.source_taint, OLD.title,
        OLD.options, OLD.deadline_ms, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'notifications: content and trust label are immutable' USING ERRCODE = 'check_violation';
    END IF;
    -- body changes only by a redaction (redact_matches), which takes redaction_no + 1 and may be repeated
    IF NEW.redaction_no <> OLD.redaction_no
       AND NOT (NEW.redaction_no = OLD.redaction_no + 1 AND NEW.redacted_at_ms IS NOT NULL) THEN
        RAISE EXCEPTION 'notifications: redaction_no advances by one per redaction' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.body IS DISTINCT FROM OLD.body
       AND NOT (NEW.redaction_no = OLD.redaction_no + 1 AND NEW.redacted_at_ms IS NOT NULL) THEN
        RAISE EXCEPTION 'notifications: body changes only by a redaction (redaction_no + 1)' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.redacted_at_ms, NEW.redaction_reason) IS DISTINCT FROM (OLD.redacted_at_ms, OLD.redaction_reason)
       AND NEW.redaction_no = OLD.redaction_no THEN
        RAISE EXCEPTION 'notifications: redaction columns change only with redaction_no + 1' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.response_state IS DISTINCT FROM 'open' AND NEW.response_state IS DISTINCT FROM OLD.response_state THEN
        RAISE EXCEPTION 'notifications: a settled question is final' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.promise_resolved_at_ms IS NOT NULL AND NEW.promise_resolved_at_ms IS DISTINCT FROM OLD.promise_resolved_at_ms THEN
        RAISE EXCEPTION 'notifications: promise_resolved_at_ms is set once' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER notifications_guard BEFORE UPDATE ON daromadar.notifications
    FOR EACH ROW EXECUTE FUNCTION daromadar.notifications_guard();
```

Questions. An `ask_user` question is one `notifications` row (`kind = 'question'`, `source_call_id` = the `ask_user`
call) plus one transcript row (`messages.kind = 'question'`, `call_id` = the same call), written together by
`record_question` (§12), which ends the call as `done` in the same transaction. A turn has at most one question, decided
under the run lock (spec 12 §8.1); a call that `exec:{id}` admitted records it without a write to its ended `turns` row.
The question id is the `notification_id` (`TurnOutcome::AskedUser { question_id: NotificationId }`); the answer resolves
the zaamin promise `answer:<notification_id>`. The answer text is a `messages` row (`kind = 'answer'`, `call_id` = the
`ask_user` call) whose `seq` is stored in `response_message_seq`.

Trust label (spec 14 INV-12). `notify_user` and `ask_user` notifications from a run with non-zero taint are stored
with `trust = 'untrusted'` and `source_taint = runs.taint` at creation, read inside the creating transaction under the
run lock; other daemon notifications have `trust = 'daemon'`. The label is immutable. Spec 09 renders untrusted rows
in its untrusted style with a "from a run that read untrusted content" label and never auto-links their text.
`body` is the one content column that changes, and only by a leak redaction (`redact_matches`, `redaction_no + 1`,
repeatable); the trust label, title and options never change.

Memory review (spec 15). A run has at most one `memory_review` notification (`notifications_one_memory_review`). The
first quarantine of a run inserts it with a fixed title and body (`INSERT … ON CONFLICT DO NOTHING`, no run text in
it); a later quarantine on the same run only sets `read_state = 'unread', read_at_ms = NULL` on the existing row,
which the guard allows (both columns are mutable).

Scheduled ticks. `schedule_ticks` holds one row per `(schedule_id, tick_ms)`: `enqueue_tick` (§12, §13) inserts it
`pending`, and `admit_tick` settles it `started` with the run it created or `skipped` with the reason. Under
`overlap = 'queue'` a tick stays `pending` (`Wait`, nothing written) while the schedule has a non-terminal run or an
earlier pending tick (FIFO by `tick_ms`), and is `skipped_queue_full` when more than `schedule.max_queued` ticks are
pending. Admission takes the `schedules` row `FOR UPDATE`, so two ticks of one schedule
are decided one after the other and `overlap = 'skip'` can never start two runs. `end_at_ms` (cron only, set at
create from spec 16's `end_at`) ends the schedule: a tick at or after it is `skipped_expired`. `overlap` and
`end_at_ms` are part of the schedule MAC (§6.10, fields 15 and 16) and immutable.

### 6.6 `0006_audit.sql`

```sql
CREATE FUNCTION daromadar.audit_append_only() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    RAISE EXCEPTION '%: rows are append-only', TG_TABLE_NAME USING ERRCODE = 'check_violation';
END $$;

CREATE TABLE daromadar.audit_chains (
    chain_id              uuid   PRIMARY KEY,
    workspace_id          uuid   NOT NULL UNIQUE REFERENCES daromadar.workspaces (workspace_id),  -- one chain per workspace
    genesis_hash          bytea  NOT NULL CHECK (octet_length(genesis_hash) = 32),   -- spec 08 §5.3
    head_seq              bigint NOT NULL DEFAULT 0 CHECK (head_seq >= 0),
    head_hash             bytea  NOT NULL CHECK (octet_length(head_hash) = 32),
    head_recorded_at_ms   bigint,
    last_checkpoint_no    bigint NOT NULL DEFAULT 0 CHECK (last_checkpoint_no >= 0),
    last_checkpoint_seq   bigint NOT NULL DEFAULT 0 CHECK (last_checkpoint_seq >= 0),
    last_checkpoint_at_ms bigint,
    created_at_ms         bigint NOT NULL,
    CHECK (head_seq > 0 OR head_hash = genesis_hash),
    CHECK (last_checkpoint_seq <= head_seq),
    CHECK ((last_checkpoint_no = 0) = (last_checkpoint_at_ms IS NULL))
);

CREATE FUNCTION daromadar.audit_chains_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.chain_id, NEW.workspace_id, NEW.genesis_hash, NEW.created_at_ms)
       IS DISTINCT FROM (OLD.chain_id, OLD.workspace_id, OLD.genesis_hash, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'audit_chains: identity is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.head_seq < OLD.head_seq OR (NEW.head_seq = OLD.head_seq AND NEW.head_hash <> OLD.head_hash) THEN
        RAISE EXCEPTION 'audit_chains: head may only advance' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.last_checkpoint_no < OLD.last_checkpoint_no OR NEW.last_checkpoint_seq < OLD.last_checkpoint_seq THEN
        RAISE EXCEPTION 'audit_chains: checkpoint position may only advance' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER audit_chains_guard BEFORE UPDATE ON daromadar.audit_chains FOR EACH ROW EXECUTE FUNCTION daromadar.audit_chains_guard();
CREATE TRIGGER audit_chains_no_delete BEFORE DELETE ON daromadar.audit_chains FOR EACH ROW EXECUTE FUNCTION daromadar.audit_append_only();

CREATE TABLE daromadar.audit_events (
    chain_id       uuid   NOT NULL REFERENCES daromadar.audit_chains (chain_id),
    seq            bigint NOT NULL CHECK (seq >= 1),
    recorded_at_ms bigint NOT NULL,
    event_type     text   NOT NULL CHECK (event_type ~ '^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$'
                                          AND octet_length(event_type) <= 64),   -- spec 08 §3.1 (e.g. tool_call.denied)
    run_id         uuid,                 -- no FK: audit outlives run GC
    actor_id       uuid,                 -- no FK: audit is independent of operational rows
    payload_hash   bytea  NOT NULL CHECK (octet_length(payload_hash) = 32),
    prev_hash      bytea  NOT NULL CHECK (octet_length(prev_hash) = 32),
    entry_hash     bytea  NOT NULL CHECK (octet_length(entry_hash) = 32),
    PRIMARY KEY (chain_id, seq),
    UNIQUE (chain_id, seq, payload_hash),
    UNIQUE (chain_id, seq, entry_hash)
);
CREATE INDEX audit_events_run  ON daromadar.audit_events (chain_id, run_id, seq) WHERE run_id IS NOT NULL;
CREATE INDEX audit_events_time ON daromadar.audit_events (chain_id, recorded_at_ms);
CREATE INDEX audit_events_head_mismatch ON daromadar.audit_events (chain_id, seq)
    WHERE event_type = 'audit.head_mismatch';   -- spec 08 §6.4: latest one per chain at startup
CREATE TRIGGER audit_events_append_only BEFORE UPDATE OR DELETE ON daromadar.audit_events
    FOR EACH ROW EXECUTE FUNCTION daromadar.audit_append_only();

CREATE TABLE daromadar.audit_payloads (
    chain_id           uuid     NOT NULL,
    seq                bigint   NOT NULL,
    payload_hash       bytea    NOT NULL CHECK (octet_length(payload_hash) = 32),
    payload_version    smallint NOT NULL CHECK (payload_version >= 1),     -- spec 08 §3.4
    payload            jsonb    NOT NULL CHECK (jsonb_typeof(payload) = 'object'),
    purged_at_ms       bigint,
    purge_seq          bigint,                                           -- seq of the audit.payload_purged event
    purge_reason       text     CHECK (purge_reason IN ('leaked_secret','personal_data','operator')),
    purged_by_actor_id uuid,
    PRIMARY KEY (chain_id, seq),
    FOREIGN KEY (chain_id, seq, payload_hash) REFERENCES daromadar.audit_events (chain_id, seq, payload_hash),
    FOREIGN KEY (chain_id, purge_seq) REFERENCES daromadar.audit_events (chain_id, seq),
    CHECK ((purged_at_ms IS NULL) = (purge_seq IS NULL)),
    CHECK ((purged_at_ms IS NULL) = (purge_reason IS NULL)),
    CHECK ((purged_at_ms IS NULL) = (purged_by_actor_id IS NULL)),
    CHECK (purge_seq IS NULL OR purge_seq > seq)
);
CREATE INDEX audit_payloads_purge ON daromadar.audit_payloads (chain_id, purge_seq) WHERE purge_seq IS NOT NULL;

CREATE FUNCTION daromadar.audit_payloads_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'audit_payloads: rows are never deleted' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.chain_id, NEW.seq, NEW.payload_hash, NEW.payload_version)
       IS DISTINCT FROM (OLD.chain_id, OLD.seq, OLD.payload_hash, OLD.payload_version) THEN
        RAISE EXCEPTION 'audit_payloads: identity is immutable' USING ERRCODE = 'check_violation';
    END IF;
    -- spec 08 §5.4: every purge (a first one or a later one for a newly found leak) sets all five purge columns
    -- together with a purge_seq above the previous one (or above seq for the first purge); nothing else changes
    IF ROW(NEW.*) IS DISTINCT FROM ROW(OLD.*)
       AND NOT (NEW.purge_seq IS NOT NULL AND NEW.purge_seq > coalesce(OLD.purge_seq, OLD.seq)
                AND NEW.purged_at_ms IS NOT NULL AND NEW.purge_reason IS NOT NULL
                AND NEW.purged_by_actor_id IS NOT NULL) THEN
        RAISE EXCEPTION 'audit_payloads: changes only by a purge with a later purge_seq' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.purge_seq IS NOT NULL AND NOT coalesce((NEW.payload->>'_purged')::boolean, false) THEN
        RAISE EXCEPTION 'audit_payloads: a purged payload carries "_purged": true' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER audit_payloads_guard BEFORE UPDATE OR DELETE ON daromadar.audit_payloads
    FOR EACH ROW EXECUTE FUNCTION daromadar.audit_payloads_guard();

CREATE TABLE daromadar.audit_checkpoints (                 -- spec 08 §7.1
    chain_id             uuid   NOT NULL,
    checkpoint_no        bigint NOT NULL CHECK (checkpoint_no >= 1),
    seq                  bigint NOT NULL CHECK (seq >= 1),
    entry_hash           bytea  NOT NULL CHECK (octet_length(entry_hash) = 32),
    entry_recorded_at_ms bigint NOT NULL,
    created_at_ms        bigint NOT NULL,
    prev_digest          bytea  CHECK (octet_length(prev_digest) = 32),
    digest               bytea  NOT NULL CHECK (octet_length(digest) = 32),
    public_key           bytea  CHECK (octet_length(public_key) = 32),      -- Ed25519 signing key, exported with the row (spec 08 §7.2)
    key_id               text   CHECK (key_id ~ '^[0-9a-f]{16}$'),          -- SHA-256(public key)[0..8], hex
    signed_at_ms         bigint,
    signature            bytea  CHECK (octet_length(signature) = 64),
    exported_at_ms       bigint,                                            -- set when the outbox row is delivered
    PRIMARY KEY (chain_id, checkpoint_no),
    FOREIGN KEY (chain_id, seq, entry_hash) REFERENCES daromadar.audit_events (chain_id, seq, entry_hash),
    CHECK ((checkpoint_no = 1) = (prev_digest IS NULL)),
    CHECK ((public_key IS NULL) = (key_id IS NULL) AND (key_id IS NULL) = (signed_at_ms IS NULL)
           AND (key_id IS NULL) = (signature IS NULL))
);
CREATE INDEX audit_checkpoints_seq      ON daromadar.audit_checkpoints (chain_id, seq, entry_hash);
CREATE INDEX audit_checkpoints_unsigned ON daromadar.audit_checkpoints (chain_id, checkpoint_no) WHERE signature IS NULL;

CREATE FUNCTION daromadar.audit_checkpoints_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'audit_checkpoints: rows are never deleted' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.chain_id, NEW.checkpoint_no, NEW.seq, NEW.entry_hash, NEW.entry_recorded_at_ms, NEW.created_at_ms,
        NEW.prev_digest, NEW.digest)
       IS DISTINCT FROM (OLD.chain_id, OLD.checkpoint_no, OLD.seq, OLD.entry_hash, OLD.entry_recorded_at_ms,
        OLD.created_at_ms, OLD.prev_digest, OLD.digest) THEN
        RAISE EXCEPTION 'audit_checkpoints: content is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.signature IS NOT NULL AND (NEW.public_key, NEW.key_id, NEW.signed_at_ms, NEW.signature)
       IS DISTINCT FROM (OLD.public_key, OLD.key_id, OLD.signed_at_ms, OLD.signature) THEN
        RAISE EXCEPTION 'audit_checkpoints: a signature is set once' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.exported_at_ms IS NOT NULL AND NEW.exported_at_ms IS DISTINCT FROM OLD.exported_at_ms THEN
        RAISE EXCEPTION 'audit_checkpoints: exported_at_ms is set once' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER audit_checkpoints_guard BEFORE UPDATE OR DELETE ON daromadar.audit_checkpoints
    FOR EACH ROW EXECUTE FUNCTION daromadar.audit_checkpoints_guard();
```

The `(chain_id, seq, payload_hash)` and `(chain_id, seq, entry_hash)` foreign keys make it impossible to store a
payload or checkpoint whose hash differs from the chained event. Hash formula, genesis value, canonical encoding,
checkpoint digest and signature: spec 08 (brief §10). Purge (spec 08 §9.1) replaces `payload` with the redacted JSON
(matched substrings → `[purged]`, `"_purged": true`) and sets `purged_at_ms`, `purge_seq`, `purge_reason` and
`purged_by_actor_id` in the same statement. A payload can be purged again when a later leak scan finds another value
in it (spec 08 §5.4): each purge writes all five columns together with a `purge_seq` greater than the previous one
(greater than `seq` for the first), so `purge_seq` always names the latest `audit.payload_purged` event;
`payload_hash` stays, so the chain still verifies and the verifier checks the purge record at `purge_seq`
[consult: agy Q19] [consult: codex Q15]. Checkpoints are written unsigned while the vault is sealed and signed once
later (`public_key`, `key_id`, `signed_at_ms`, `signature` go from NULL to set together, once; spec 08 §7.5). The
`public_key` is stored with every signed row so an exported copy shows which key signed it even after `keys.jsonl`
is replaced (spec 08 §7.2).

### 6.7 `0007_telemetry_outbox.sql`

```sql
CREATE TABLE daromadar.telemetry_outbox (                   -- semantics: spec 08 §15.1
    id                 bigint  GENERATED ALWAYS AS IDENTITY PRIMARY KEY,   -- ClickHouse ReplacingMergeTree version
    event_id           uuid    NOT NULL UNIQUE,                            -- ClickHouse dedupe column
    workspace_id       uuid    REFERENCES daromadar.workspaces (workspace_id),   -- NULL for daemon-wide rows
    target             text    NOT NULL CHECK (target IN ('llm_turns','tool_calls','egress_events','approvals','audit_checkpoints')),
    entity_id          uuid    NOT NULL,                                   -- turn / call / approval / connection / checkpoint id
    row                jsonb   NOT NULL CHECK (jsonb_typeof(row) = 'object'),   -- row schema per target: spec 08 §14
    created_at_ms      bigint  NOT NULL,
    attempts           integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at_ms bigint  NOT NULL,
    claimed_until_ms   bigint,
    delivered_at_ms    bigint,
    dead_at_ms         bigint,
    last_error_class   text    CHECK (last_error_class ~ '^[a-z][a-z0-9_]{0,63}$'),
    CHECK (delivered_at_ms IS NULL OR dead_at_ms IS NULL)
);
CREATE INDEX telemetry_outbox_ready ON daromadar.telemetry_outbox (id)
    WHERE delivered_at_ms IS NULL AND dead_at_ms IS NULL;
CREATE INDEX telemetry_outbox_target    ON daromadar.telemetry_outbox (target, id) WHERE delivered_at_ms IS NULL AND dead_at_ms IS NULL;
CREATE INDEX telemetry_outbox_delivered ON daromadar.telemetry_outbox (delivered_at_ms) WHERE delivered_at_ms IS NOT NULL;
CREATE INDEX telemetry_outbox_dead      ON daromadar.telemetry_outbox (dead_at_ms) WHERE dead_at_ms IS NOT NULL;
CREATE INDEX telemetry_outbox_ws        ON daromadar.telemetry_outbox (workspace_id) WHERE workspace_id IS NOT NULL;
```

`target` names the ClickHouse table (`AnalyticsTable`, spec 08 §14). Entity snapshots are inserted in the same
transaction as the entity update and after it, so a later snapshot of the same entity gets a larger `id`, which spec
08 uses as the `ReplacingMergeTree` version. The consumer selects undelivered rows by state, `ORDER BY id`, not by
`id > cursor`, so a row whose transaction commits late is still delivered on a later poll [research: priorart B3c].
Rows never contain prompt or completion text and are scrubbed before insert. **Probe:** the column name `row` is
accepted unquoted in `CREATE TABLE`, `INSERT` column lists and `RETURNING` (it is a non-reserved keyword); fallback is
to quote it everywhere.

### 6.8 `0008_memory.sql`

```sql
CREATE TABLE daromadar.memory_notes (                        -- spec 15 §12.2 NoteRevision
    workspace_id               uuid     NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    note_id                    uuid     NOT NULL,
    revision                   integer  NOT NULL CHECK (revision >= 1),
    kind                       text     NOT NULL CHECK (kind IN ('note','entity_summary','forget_proposal')),
    status                     text     NOT NULL CHECK (status IN ('active','quarantined','rejected','forgotten',
                                          'expired','replaced','purged')),
    trust                      text     NOT NULL CHECK (trust IN ('quarantined','agent_inferred','trusted')),   -- MemoryTrust
    origin_trust               text     NOT NULL CHECK (origin_trust IN ('owner','daemon','trusted_tool','untrusted')),
    taint                      integer  NOT NULL DEFAULT 0 CHECK (taint BETWEEN 0 AND 65535),
    title                      text     CHECK (length(title) <= 300),
    body                       text     NOT NULL CHECK (length(body) <= 65536),
    tags                       text[]   NOT NULL DEFAULT '{}',
    entity_ids                 uuid[]   NOT NULL DEFAULT '{}',          -- silsila node ids (spec 03)
    entity_ns                  text     NOT NULL CHECK (entity_ns IN ('main','quarantine')),
    targets                    text[]   NOT NULL DEFAULT '{}',          -- MemId display strings ('f.<uuid>', 'n.<uuid>', 'e.<uuid>')
    provenance                 jsonb    NOT NULL CHECK (jsonb_typeof(provenance) = 'object'),   -- ProvenanceV1 (spec 15 §3)
    idempotency_key            bytea    CHECK (octet_length(idempotency_key) = 32),
    content_sha256             bytea    NOT NULL CHECK (octet_length(content_sha256) = 32),
    chunk_count                smallint NOT NULL CHECK (chunk_count BETWEEN 0 AND 64),
    tx_from_ms                 bigint   NOT NULL,
    tx_to_ms                   bigint,
    created_by_actor_id        uuid     NOT NULL,
    run_id                     uuid,                                     -- copied from provenance for indexing
    call_id                    uuid,
    status_changed_at_ms       bigint   NOT NULL,
    status_changed_by_actor_id uuid,
    purged_at_ms               bigint,
    purge_audit_event_id       uuid,                                     -- PurgeTicket.audit_event_id (spec 15 §9.3)
    PRIMARY KEY (workspace_id, note_id, revision),
    FOREIGN KEY (workspace_id, created_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, status_changed_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE SET NULL (run_id),
    FOREIGN KEY (workspace_id, call_id) REFERENCES daromadar.tool_calls (workspace_id, call_id) ON DELETE SET NULL (call_id),
    CHECK (status = 'purged' OR length(body) >= 1),
    CHECK ((status = 'purged') = (purged_at_ms IS NOT NULL)),
    CHECK ((status = 'purged') = (purge_audit_event_id IS NOT NULL)),
    CHECK (status <> 'purged' OR (body = '' AND title IS NULL AND cardinality(tags) = 0)),
    CHECK (tx_to_ms IS NULL OR tx_to_ms >= tx_from_ms),
    CHECK (kind <> 'entity_summary' OR cardinality(entity_ids) = 1),
    CHECK (kind <> 'forget_proposal' OR cardinality(targets) >= 1)
);
CREATE UNIQUE INDEX memory_notes_current     ON daromadar.memory_notes (workspace_id, note_id) WHERE tx_to_ms IS NULL;
CREATE UNIQUE INDEX memory_notes_one_summary ON daromadar.memory_notes (workspace_id, (entity_ids[1]))
    WHERE kind = 'entity_summary' AND status = 'active' AND tx_to_ms IS NULL;
CREATE UNIQUE INDEX memory_notes_idempotency ON daromadar.memory_notes (workspace_id, idempotency_key) WHERE idempotency_key IS NOT NULL;
CREATE INDEX memory_notes_content  ON daromadar.memory_notes (workspace_id, content_sha256) WHERE tx_to_ms IS NULL;
CREATE INDEX memory_notes_live     ON daromadar.memory_notes (workspace_id, status, tx_from_ms DESC) WHERE tx_to_ms IS NULL;
CREATE INDEX memory_notes_entities ON daromadar.memory_notes USING gin (entity_ids);
CREATE INDEX memory_notes_run      ON daromadar.memory_notes (run_id) WHERE run_id IS NOT NULL;
CREATE INDEX memory_notes_call     ON daromadar.memory_notes (call_id) WHERE call_id IS NOT NULL;

-- Exactly three UPDATE shapes (spec 15 §12.6): (0) a referential SET NULL of run_id / call_id; (1) closing a revision
-- (tx_to_ms NULL -> value, nothing else); (2) the ticketed purge. Every other status change is a new revision
-- (spec 15 §10.1). run_id / call_id are excluded from the comparisons so run GC is never blocked (§6 rule).
CREATE FUNCTION daromadar.memory_notes_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    ticket  text  := coalesce(current_setting('daromadar.purge_ticket', true), '');
    old_row jsonb := to_jsonb(OLD) - 'run_id' - 'call_id';
    new_row jsonb := to_jsonb(NEW) - 'run_id' - 'call_id';
    purge_cols text[] := ARRAY['status','title','body','tags','provenance','purged_at_ms','purge_audit_event_id',
                               'status_changed_at_ms','status_changed_by_actor_id'];
BEGIN
    IF new_row = old_row THEN
        RETURN NEW;                                                            -- (0)
    END IF;
    IF OLD.tx_to_ms IS NULL AND NEW.tx_to_ms IS NOT NULL
       AND (new_row - 'tx_to_ms') = (old_row - 'tx_to_ms') THEN
        RETURN NEW;                                                            -- (1)
    END IF;
    IF OLD.status <> 'purged' AND NEW.status = 'purged' THEN                   -- (2)
        IF ticket = '' OR ticket IS DISTINCT FROM NEW.purge_audit_event_id::text THEN
            RAISE EXCEPTION 'memory_notes: purge needs daromadar.purge_ticket = purge_audit_event_id'
                USING ERRCODE = 'check_violation';
        END IF;
        -- jsonb_set create_missing = false: only a source that already has a url key (ToolResult) is blanked
        IF NEW.title IS NOT NULL OR NEW.body <> '' OR cardinality(NEW.tags) <> 0
           OR NEW.provenance IS DISTINCT FROM jsonb_set(OLD.provenance, '{source,url}', 'null'::jsonb, false) THEN
            RAISE EXCEPTION 'memory_notes: purge blanks title, body, tags and provenance.source.url'
                USING ERRCODE = 'check_violation';
        END IF;
        IF (new_row - purge_cols) IS DISTINCT FROM (old_row - purge_cols) THEN
            RAISE EXCEPTION 'memory_notes: purge changes no other column' USING ERRCODE = 'check_violation';
        END IF;
        RETURN NEW;
    END IF;
    RAISE EXCEPTION 'memory_notes: only closing a revision and the ticketed purge update a row (status % -> %)',
        OLD.status, NEW.status USING ERRCODE = 'check_violation';
END $$;
CREATE TRIGGER memory_notes_guard BEFORE UPDATE ON daromadar.memory_notes FOR EACH ROW EXECUTE FUNCTION daromadar.memory_notes_guard();
CREATE TRIGGER memory_notes_no_delete BEFORE DELETE ON daromadar.memory_notes FOR EACH ROW EXECUTE FUNCTION daromadar.audit_append_only();

CREATE TABLE daromadar.memory_index_generations (            -- spec 15 §8.1, §8.6, §12.6
    workspace_id            uuid    NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    generation_no           integer NOT NULL CHECK (generation_no >= 1),
    model_id                text    NOT NULL CHECK (length(model_id) BETWEEN 1 AND 256),   -- embedder tag <model>@<revision> (spec 02 §4)
    dims                    integer NOT NULL CHECK (dims BETWEEN 1 AND 4096),              -- spec 02 §4
    lexical_analyzer_id     text    NOT NULL CHECK (length(lexical_analyzer_id) BETWEEN 1 AND 64),   -- 'lexical:simple-v1'
    collection              text    NOT NULL UNIQUE CHECK (collection ~ '^[a-z0-9][a-z0-9_.:-]{0,127}$'),
                                    -- spec 02 §3 CollectionName; named daromadar.mem.<workspace_id>.g<n> (spec 15 §8.1)
    collection_spec         jsonb   NOT NULL CHECK (jsonb_typeof(collection_spec) = 'object'),   -- nuqta CollectionSpec (serde form)
    collection_spec_sha256  bytea   NOT NULL CHECK (octet_length(collection_spec_sha256) = 32),
    backend_id              text    NOT NULL CHECK (backend_id IN ('hnsw+pg','hnsw+redb','qdrant')),   -- spec 15 §8.6
    graph_store_id          text    NOT NULL CHECK (graph_store_id IN ('pg','redb')),
    state                   text    NOT NULL CHECK (state IN ('building','active','retired','failed','dropped')),
    backfill_cursor         jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(backfill_cursor) = 'object'),
    graph_cursor_main       bigint  NOT NULL DEFAULT 0 CHECK (graph_cursor_main >= 0),         -- silsila Rev, namespace main
    graph_cursor_quarantine bigint  NOT NULL DEFAULT 0 CHECK (graph_cursor_quarantine >= 0),   -- silsila Rev, namespace quarantine
    failed_code             text    CHECK (failed_code ~ '^[a-z][a-z0-9_]{0,63}$'),
    created_at_ms           bigint  NOT NULL,
    activated_at_ms         bigint,
    retired_at_ms           bigint,
    finished_at_ms          bigint,                            -- failed / dropped
    PRIMARY KEY (workspace_id, generation_no),
    CHECK (state NOT IN ('active','retired') OR activated_at_ms IS NOT NULL),
    CHECK ((state IN ('failed','dropped')) = (finished_at_ms IS NOT NULL)),
    CHECK ((state = 'failed') = (failed_code IS NOT NULL))
);
CREATE UNIQUE INDEX memory_index_generations_one_active   ON daromadar.memory_index_generations (workspace_id) WHERE state = 'active';
CREATE UNIQUE INDEX memory_index_generations_one_building ON daromadar.memory_index_generations (workspace_id) WHERE state = 'building';

CREATE FUNCTION daromadar.memory_generation_ok(from_s text, to_s text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog AS $$
    SELECT (from_s, to_s) IN (VALUES ('building','active'), ('building','failed'), ('active','retired'),
                                     ('retired','dropped'))
$$;
CREATE FUNCTION daromadar.memory_index_generations_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.generation_no, NEW.model_id, NEW.dims, NEW.lexical_analyzer_id, NEW.collection,
        NEW.collection_spec, NEW.collection_spec_sha256, NEW.graph_store_id, NEW.created_at_ms)
       IS DISTINCT FROM (OLD.workspace_id, OLD.generation_no, OLD.model_id, OLD.dims, OLD.lexical_analyzer_id,
        OLD.collection, OLD.collection_spec, OLD.collection_spec_sha256, OLD.graph_store_id, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'memory_index_generations: identity is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.state <> OLD.state AND NOT daromadar.memory_generation_ok(OLD.state, NEW.state) THEN
        RAISE EXCEPTION 'memory_index_generations: illegal transition % -> %', OLD.state, NEW.state USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.backend_id IS DISTINCT FROM OLD.backend_id AND OLD.state NOT IN ('building','active') THEN
        RAISE EXCEPTION 'memory_index_generations: backend_id changes only on a building or active generation'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.graph_cursor_main < OLD.graph_cursor_main OR NEW.graph_cursor_quarantine < OLD.graph_cursor_quarantine THEN
        RAISE EXCEPTION 'memory_index_generations: graph cursors may only grow' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER memory_index_generations_guard BEFORE UPDATE ON daromadar.memory_index_generations
    FOR EACH ROW EXECUTE FUNCTION daromadar.memory_index_generations_guard();

CREATE TABLE daromadar.memory_lexical_docs (                 -- spec 15 §12.4 LexDoc
    workspace_id  uuid     NOT NULL,
    generation_no integer  NOT NULL,
    item_kind     text     NOT NULL CHECK (item_kind IN ('fact','note','entity')),
    item_id       uuid     NOT NULL,
    revision      bigint   NOT NULL CHECK (revision >= 0),
    chunk_no      smallint NOT NULL CHECK (chunk_no >= 0),
    ns            text     NOT NULL CHECK (ns IN ('main','quarantine')),
    state         text     NOT NULL CHECK (state IN ('open','closed')),
    analyzed      text     NOT NULL,               -- terms from lex::analyze joined by single spaces
    exact_keys    text[]   NOT NULL DEFAULT '{}',
    tsv           tsvector GENERATED ALWAYS AS (to_tsvector('simple'::regconfig, analyzed)) STORED,
    updated_at_ms bigint   NOT NULL,
    PRIMARY KEY (workspace_id, generation_no, item_kind, item_id, revision, chunk_no),
    FOREIGN KEY (workspace_id, generation_no)
        REFERENCES daromadar.memory_index_generations (workspace_id, generation_no) ON DELETE CASCADE
);
CREATE INDEX memory_lexical_docs_tsv   ON daromadar.memory_lexical_docs USING gin (tsv);
CREATE INDEX memory_lexical_docs_keys  ON daromadar.memory_lexical_docs USING gin (exact_keys);
CREATE INDEX memory_lexical_docs_count ON daromadar.memory_lexical_docs (workspace_id, generation_no, item_kind, ns, state);

CREATE TABLE daromadar.memory_index_jobs (                   -- spec 15 §8.2
    job_id              uuid    PRIMARY KEY,
    workspace_id        uuid    NOT NULL,
    generation_no       integer NOT NULL,
    model_id            text    NOT NULL CHECK (length(model_id) BETWEEN 1 AND 256),   -- = the generation's embedder tag
    item_kind           text    NOT NULL CHECK (item_kind IN ('fact','note','entity')),
    item_id             uuid    NOT NULL,
    revision            bigint  NOT NULL CHECK (revision >= 0),
    run_id              uuid,                                  -- writing run (read-your-writes)
    state               text    NOT NULL CHECK (state IN ('pending','running','done','dead','superseded')),
    attempts            integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at_ms  bigint  NOT NULL,
    last_error_code     text    CHECK (last_error_code ~ '^[a-z][a-z0-9_]{0,63}$'),   -- codes only, never item text
    lease_owner         text    CHECK (length(lease_owner) BETWEEN 1 AND 128),
    lease_expires_at_ms bigint,                                -- store clock (§2)
    created_at_ms       bigint  NOT NULL,
    updated_at_ms       bigint  NOT NULL,
    UNIQUE (workspace_id, generation_no, item_kind, item_id, revision, model_id),
    FOREIGN KEY (workspace_id, generation_no)
        REFERENCES daromadar.memory_index_generations (workspace_id, generation_no) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE SET NULL (run_id),
    CHECK ((state = 'running') = (lease_expires_at_ms IS NOT NULL)),
    CHECK ((lease_owner IS NULL) = (lease_expires_at_ms IS NULL))
);
CREATE INDEX memory_index_jobs_ready ON daromadar.memory_index_jobs (created_at_ms, job_id) WHERE state IN ('pending','running');
CREATE INDEX memory_index_jobs_run   ON daromadar.memory_index_jobs (workspace_id, run_id) WHERE run_id IS NOT NULL AND state IN ('pending','running');
CREATE INDEX memory_index_jobs_item  ON daromadar.memory_index_jobs (workspace_id, generation_no, item_kind, item_id, revision DESC);
CREATE INDEX memory_index_jobs_dead  ON daromadar.memory_index_jobs (workspace_id, generation_no) WHERE state = 'dead';
CREATE INDEX memory_index_jobs_gc    ON daromadar.memory_index_jobs (updated_at_ms) WHERE state IN ('done','superseded');
```

`audit_append_only()` comes from `0006` and is reused here as a generic "no delete" trigger. Notes are revisioned:
`put_revision` inserts revision r+1 and sets `tx_to_ms` of revision r in one transaction (spec 15 §12.2); every
status change other than purge is such a new revision (spec 15 §10.1), so no status changes in place. The only
in-place content change is the purge transition (status → `purged`, `title` → NULL, `body` → `''`, `tags` → `'{}'`,
`provenance.source.url` → null where that key exists, `jsonb_set(…, false)`, so a source without a `url` such as
a `ModelAssertion` keeps its shape; `purged_at_ms`, `purge_audit_event_id` and `status_changed_*` set; `content_sha256`
and `chunk_count` kept), allowed only when the transaction has set `SET LOCAL daromadar.purge_ticket = '<audit event
id>'` from spec 15's `PurgeTicket` and that value equals the row's new `purge_audit_event_id`. Tags and source URLs
are blanked because a leaked value can sit in either.

Generations (spec 15 §8.1, §8.6): `collection_spec` is immutable; `backend_id` changes only through
`IndexJobStore::set_backend` (CAS, building or active generations); `graph_cursor_main` / `graph_cursor_quarantine`
are per silsila namespace, because silsila revisions are numbered per namespace (spec 03), and only grow;
`failed_code` is set with the `failed` state. Lexical documents store terms that the shared Rust analyser already produced and
are indexed under the `simple` configuration only (spec 15 D9); `memory_notes` has no `tsvector` of its own.
**Probe:** a `STORED` generated column using `to_tsvector` with a constant `regconfig` is accepted as immutable on
PostgreSQL 16 — settled `confirmed` 2026-12-04 (PZ-13-6). Whether the `simple` parser keeps non-ASCII terms whole is
spec 15 §12.4's own probe.

### 6.9 `0009_sandbox_volumes.sql`

```sql
CREATE TABLE daromadar.sandbox_volumes (                     -- spec 06 persistent-volume trust record
    workspace_id           uuid    NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    volume_name            text    NOT NULL CHECK (volume_name ~ '^dmr-[a-z0-9][a-z0-9_.-]{0,250}$'),  -- e.g. dmr-proj-<ws>-<p>
    taint                  integer NOT NULL DEFAULT 0 CHECK (taint BETWEEN 0 AND 65535),
    tainted_at_ms          bigint,
    last_tainted_by_run_id uuid,
    marked_trusted_at_ms   bigint,                       -- latest owner clear (resolution B9)
    marked_trusted_by_actor_id uuid,
    created_at_ms          bigint  NOT NULL,
    updated_at_ms          bigint  NOT NULL,
    PRIMARY KEY (workspace_id, volume_name),
    FOREIGN KEY (workspace_id, last_tainted_by_run_id) REFERENCES daromadar.runs (workspace_id, run_id)
        ON DELETE SET NULL (last_tainted_by_run_id),
    FOREIGN KEY (workspace_id, marked_trusted_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    CHECK ((taint = 0) = (tainted_at_ms IS NULL)),
    CHECK ((marked_trusted_at_ms IS NULL) = (marked_trusted_by_actor_id IS NULL))
);
CREATE INDEX sandbox_volumes_run ON daromadar.sandbox_volumes (last_tainted_by_run_id) WHERE last_tainted_by_run_id IS NOT NULL;
CREATE INDEX sandbox_volumes_marker ON daromadar.sandbox_volumes (marked_trusted_by_actor_id) WHERE marked_trusted_by_actor_id IS NOT NULL;

CREATE FUNCTION daromadar.sandbox_volumes_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    owner_clear boolean := NEW.taint = 0 AND NEW.tainted_at_ms IS NULL
        AND NEW.marked_trusted_at_ms IS NOT NULL
        AND NEW.marked_trusted_at_ms IS DISTINCT FROM OLD.marked_trusted_at_ms
        AND daromadar.is_owner_actor(NEW.workspace_id, NEW.marked_trusted_by_actor_id);
BEGIN
    IF (NEW.workspace_id, NEW.volume_name, NEW.created_at_ms) IS DISTINCT FROM (OLD.workspace_id, OLD.volume_name, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'sandbox_volumes: identity is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.marked_trusted_at_ms, NEW.marked_trusted_by_actor_id)
       IS DISTINCT FROM (OLD.marked_trusted_at_ms, OLD.marked_trusted_by_actor_id) AND NOT owner_clear THEN
        RAISE EXCEPTION 'sandbox_volumes: only an owner clear sets marked_trusted_*' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.taint & OLD.taint) <> OLD.taint AND NOT owner_clear THEN
        RAISE EXCEPTION 'sandbox_volumes: taint only grows, except an owner clear to 0' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.tainted_at_ms IS NOT NULL AND NEW.tainted_at_ms IS DISTINCT FROM OLD.tainted_at_ms AND NOT owner_clear THEN
        RAISE EXCEPTION 'sandbox_volumes: tainted_at_ms is set once per tainting' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER sandbox_volumes_guard BEFORE UPDATE ON daromadar.sandbox_volumes
    FOR EACH ROW EXECUTE FUNCTION daromadar.sandbox_volumes_guard();
```

A row is written (taint `|=` the run's taint) in the transaction that commits the `executing` marker of a
`workspace_write_file`, `workspace_edit_file` or `workspace_exec` call by a run with non-zero taint
(`transition_call` with `CallTransition::Executing { volume_taint: Some(..) }`, named by spec 16 §9.5 `volume_mark`;
spec 06 §12.2), and by `record_workspace_connection` (§10.5) for the first
allowed connection of a workspace container, in the same transaction as the run taint. Spec 06's
`SandboxManager::workspace_trust` reads it; spec 16 wraps reads from a volume with non-zero taint and adds
`FILE_FROM_NETWORK`. The owner clears a record with `daromadar sandbox volume mark-trusted <name>` (spec 09, re-auth,
resolution B9): `mark_volume_trusted` sets `taint = 0`, `tainted_at_ms = NULL`, `marked_trusted_at_ms`,
`marked_trusted_by_actor_id` (an enabled owner, checked by the trigger) and appends `sandbox.volume_marked_trusted`
in one transaction. Later tainted writes mark it again. Apart from that owner clear, `taint` only grows. The row is
deleted only together with the volume (`forget_volume`, called by `daromadar sandbox volume rm`, spec 09).

### 6.10 Control-row MACs (resolution B7)

Authority-bearing rows carry `control_mac` (columns defined in `0002`, `0004`, `0005` above) so that a writer with
database access but without the vault (spec 14 ADV-04a, R-07) cannot mint authority by inserting or editing rows.
Authentication rows (`console_credentials`, `console_sessions`, `api_tokens`) are authority too, but they must work
while the vault is sealed; they carry `auth_mac` under a separate key instead (§6.11).
The key, the trait and the MAC envelope are spec 07 §9.5's: `K_ctl = derive_subkey(HostKeyLabel::parse(
"daromadar.control-mac/v1"))` (spec 04 §6), held by `daromadar-daemon` while the vault is unsealed, exposed as
`daromadar_types::control_mac::ControlMacKey` with
`mac(table, row_digest) = HMAC-SHA256(K_ctl, canon("daromadar.control-mac.v1": 1 Str table name, 2 Digest
row_digest))`, `None` while sealed, and `verify(..) -> MacStatus { Valid, Invalid, Missing, KeyUnavailable }`.
This section fixes the row digest of the three tables whose encoding spec 12 §17.6 delegates here, and the storage
rules for all five. Every row digest covers immutable authority columns only (as spec 07 does for grants):

| table (`ControlTable`) | row digest | signed / verified by | `control_mac` NULL allowed |
|---|---|---|---|
| `grants` | `grant_digest` (spec 07 §9.5, §11.6) | the store's `GrantStore` impl via `ControlMacKey`; `candidates()` returns only `Valid` rows | never (insert while sealed → `KeyUnavailable`, spec 07) |
| `policy_versions` | `version_digest`, domain `daromadar.policy-version.v1` (spec 07 §9.5) | the store's `PolicyVersionStore` impl; `PolicyVersionInfo.mac` | only for the built-in bundle row (spec 07 §9.5) |
| `approvals` | `canon::digest`, domain `daromadar.approval-decision.v1`: 1 Uuid `approval_id`, 2 Uuid `workspace_id`, 3 Uuid `run_id`, 4 Str `kind`, 5 Digest `call_digest`?, 6 Str `egress_origin`?, 7 U64 `budget_threshold`?, 8 Str `decision`, 9 Uuid `decided_by_actor_id`, 10 Str `decided_via`, 11 I64 `settled_at_ms` | runtime (spec 12 §17.6): computed in `ApprovalService::decide`, passed in `DecideApproval.control_mac`; verified before `exec:{id}` | unless the decision is Allow* (pending, `deny`, expired, cancelled rows carry none) |
| `schedules` | `canon::digest`, domain `daromadar.schedule.v1`: 1 Uuid `schedule_id`, 2 Uuid `workspace_id`, 3 Uuid `owner_actor_id`, 4 Str `kind`, 5 Digest SHA-256(`task_text`), 6 Str `cron_expr`?, 7 Str `time_zone`?, 8 Str `misfire_policy`?, 9 I64 `due_at_ms`?, 10 Uuid `skill_id`?, 11 Str `routing_role`, 12 U32 `taint_at_create`, 13 Set<Str> `trusted_origins_at_create`, 14 I64 `created_at_ms`, 15 Str `overlap`, 16 I64 `end_at_ms`? | runtime: computed in `ScheduleService::create`, passed in `NewSchedule.control_mac`; verified by the started run's `verify:{k}` step (spec 12 §9.1) | never (create while sealed is refused by spec 12) |
| `skills` | `canon::digest`, domain `daromadar.skill.v1`: 1 Uuid `skill_id`, 2 Uuid `workspace_id`, 3 Digest `content_digest`, 4 Str `trust`, 5 Bool `enabled`, 6 Uuid `approved_by_actor_id`?, 7 I64 `approved_at_ms`?, 8 Set<Str> `allowed_tools`?, 9 Set<Str> `declared_domains` | runtime: passed in `approve_skill` / `set_skill_enabled`; verified by `verify:{k}` | until the skill is approved |

`?` marks an optional field (`opt_field`, omitted when NULL). Approval field 11 is the value `decide_approval`
writes into `settled_at_ms`, which is `DecideApproval.now` (the `now` the runtime put into this digest, spec 12
§7.3 step 2), never `db_now_ms()` (§13). The skill digest does not cover `manifest` or `body` directly: it binds them
through field 3 `content_digest`, so spec 12 §17.6's `verify_control_rows` recomputes spec 12 §14's `SkillDigest`
from the stored `manifest` (re-encoded to canonical TOML) and `body` and requires it to equal `content_digest` and
the digest pinned in `init`, and requires `allowed_tools` and `declared_domains` to equal the manifest's values;
any mismatch is handled like an `Invalid` MAC (below). Skills are the one table whose digest includes a
mutable column (`enabled`, plus the approval columns): enablement is itself the authority, so `approve_skill` and
`set_skill_enabled` take the new MAC and store it in the same update. Storage rules enforced by CHECKs and guard
triggers: `grants.control_mac` and `schedules.control_mac` are NOT NULL and immutable; `policy_versions.control_mac`
is immutable; an approval's `control_mac` is set in the same update that settles it as approved and is then final;
skills' `control_mac` is NOT NULL once `approved_at_ms` is set. The store sees `K_ctl` only through
`ControlMacKey` and never re-MACs an existing row on its own, so a row written by another writer stays `Missing` or
`Invalid`. The one exception is host-root rotation below.

Host-root rotation (spec 07 §9.5 "Host-root rotation", spec 04 §4.6). `K_ctl` changes when the vault is rekeyed with
`rotate_host_root`; the daemon exports the previous `daromadar.control-mac/v1` sub-key and, before the new key is
used, re-signs the rows that verify under the old one:
1. per table (`grants`, `approvals` with an Allow* decision, `schedules`, `skills`, `policy_versions`), read every row
   with `HousekeepingStore::control_rows(table, after, limit)` (id, row digest, stored `control_mac`; the digest is
   computed by the same function the table's verifier uses, §6.10 table);
2. verify each under the previous key; compute the new MAC only for rows that verify `Valid`. `Invalid` and
   `Missing` rows are left untouched and stay findings;
3. call `remac_rows(table, rows, emit)` once per table: ONE transaction that sets
   `SET LOCAL daromadar.remac_table = '<table>'`, updates `control_mac` from `old_mac` to `new_mac` for each listed
   row (CAS on `old_mac`; a row whose MAC differs → `StaleState { entity: "control_mac" }`, nothing written), and
   appends `control.mac_rekeyed { table, rows }` (spec 08 §4.4, scope `sys`/`tx`: one transaction spans the rows of
   every workspace and `policy_versions` is installation-wide, so the event goes to every workspace chain,
   `AuditTarget::AllWorkspaces`; header actor = the daemon actor; one event per table per rotation) from `emit`.
The guard triggers of `policy_versions`, `grants`, `approvals` and `schedules` accept an update only through
`daromadar.remac_only` (§6.2): inside that transaction, for that table, replacing a non-NULL MAC with a non-NULL MAC
and changing nothing else. A `control_mac` change outside `remac_rows` stays rejected (skills, whose MAC also changes
on approval and enablement, need no exception). `MemControlStore` exposes no other path that changes a stored MAC.
A rotation without the previous sub-key (tijori CLI outside the daemon) follows spec 07 §9.5's rule (refused for a
vault daromadar uses, or every control row becomes invalid with a printed warning); this store changes no row then.

While the vault is sealed, every write that creates authority needs the key and fails without writing anything:
an Allow* approval decision (`decide_approval`: its grants cannot be MAC'd, and the runtime cannot compute the
approval MAC), a grant insert, `record_and_activate` of a non-built-in policy version, `create_schedule`, and skill
approval or enablement (`approve_skill`, `set_skill_enabled`). The store reports this as
`StoreError::KeyUnavailable` (§12), and where the runtime computes the MAC itself (approvals, schedules, skills;
spec 12 §17.6) it refuses before calling the store with its own `VaultSealed`; spec 09 maps both to
`423 vault_sealed` (CLI exit 8). Writes that only remove or narrow authority need no MAC and work while sealed: a
`deny` decision, `GrantStore::revoke`, `consume_once`, `cancel_schedule`, `set_schedule_enabled(false)`, skill
removal, `request_cancel`, approval expiry and cancellation.

A row that verifies `Invalid` or `Missing` (with the key available) is never used as authority; the verifier appends
the audit event `control.mac_invalid` (spec 08 owns the string) and raises an `audit_alert` notification. The MAC
authenticates content, not freshness, and covers no narrowing column (revocation, consumption, schedule
`enabled`/`cancelled_at_ms`): restoring an earlier state of those columns is not detected here (spec 07 §9.5,
spec 14 residual R-07; the audit chain records the change).

### 6.11 Authentication-row MACs (INV-22)

`console_credentials`, `console_sessions` and `api_tokens` carry `auth_mac bytea NOT NULL` (32 bytes, §6.1), so a
database writer without `<data>/` (spec 14 ADV-04a) cannot insert or edit a row that the console or the local API
accepts as a login, a session or a bearer token. The key is `K_auth`, the key in `<data>/auth-mac.key` (0600, owner
UID; spec 14 INV-22 defines it, spec 09 §3.1 uses it). `K_auth` is not `K_ctl`: it does not come from the vault, so
it is available while the vault is sealed and login, sessions and the CLI token keep working then.

```
auth_mac   = HMAC-SHA256(K_auth, canon("daromadar.auth-mac.v1": 1 Str table, 2 Digest row_digest))
row_digest = canon::digest(<domain>, fields below)          -- `?` = opt_field, omitted when NULL
```

| table | domain | fields |
|---|---|---|
| `api_tokens` | `daromadar.api-token.v1` | 1 Uuid `token_id`, 2 Uuid `workspace_id`, 3 Uuid `actor_id`, 4 Str role (`owner`), 5 Str `kind`, 6 Digest `token_hash`, 7 Set<Str> `scopes`, 8 I64 `created_at_ms`, 9 I64 `expires_at_ms`? |
| `console_sessions` | `daromadar.console-session.v1` | 1 Uuid `session_id`, 2 Uuid `workspace_id`, 3 Uuid `actor_id`, 4 Str role, 5 Digest `token_hash`, 6 I64 `created_at_ms`, 7 I64 `expires_at_ms`, 8 I64 `reauth_at_ms`? |
| `console_credentials` | `daromadar.console-credential.v1` | 1 Uuid `credential_id`, 2 Uuid `workspace_id`, 3 Uuid `actor_id`, 4 Str role, 5 Str `login_name`, 6 Digest SHA-256(`phc`), 7 I64 `updated_at_ms` |

`role` is the actor's `actors.role` at write time (these tables have no role column); the lookups below return it
from a join with `actors`, so a changed `actors.role` no longer verifies. Not covered, by design (spec 14 R-07):
`revoked_at_ms`, `last_used_at_ms`, `last_seen_at_ms`, `idle_expires_at_ms`, `user_agent`, `failed_attempts` and
`locked_until_ms`. Revocation and lockout only narrow authority; restoring an earlier value of those columns is not
detected here, as for the control rows (§6.10).

The store never holds `K_auth` and never verifies an `auth_mac`. Its caller computes the MAC and passes it in:
`bootstrap_workspace` (the owner credential, when the input has one), `update_password` (new `phc` and
`updated_at_ms` with their MAC), `create_session`, `mark_session_reauth` (new `reauth_at_ms` with its MAC, one update)
and `create_api_token`. `session_by_token_hash`, `api_token_by_hash` and `credential_by_login` return the stored
`auth_mac` and the joined role verbatim. The caller is the daemon's `AuthStore` adapter (spec 09 §6), which holds
`K_auth`: it verifies the MAC before the row confers anything, and on failure records `auth.mac_invalid` (spec 08;
table and row id only) and treats the request as unauthenticated (spec 09 §3.1, §3.3, §3.4, §3.7). `daromadar-console`
never holds `K_auth`. The MAC'd fields are the only source of the `Caller`'s workspace, actor and role.

The three row digests, the `daromadar.auth-mac.v1` envelope and their test vectors live in `daromadar_types::auth_mac`
(spec 00 §15.7), not in this crate or the daemon, so the daemon's adapter, the mem store's contract cases and the pg
tests compute the same bytes from one implementation. That module computes digests and the MAC input only; the
HMAC under `K_auth` is computed by the daemon, which holds the key.

## 7. State machines enforced by the store

Each state machine is enforced twice with the same table: in Rust (`transition_allowed` in `daromadar-runtime`,
spec 12 §5.2, used by `MemControlStore` and by `PgControlStore` before issuing SQL) and in the PostgreSQL guard
triggers (§6). Idempotent replay rule for every CAS method: if the row is already in the requested target state with
identical data, the method returns `Ok` with the current record and does NOT apply its `Emit` (no duplicate audit
events from at-least-once steps). Otherwise a source state outside the allowed set returns `StoreError::StaleState`
(or `IllegalTransition` when the pair is not in the table at all).

### 7.1 Call ledger (`tool_calls.state`) — spec 12 §5.2, brief §4

This table is spec 12 §5.2 restated with the store method that performs each edge; spec 12 owns it, and
`call_transition_ok` (§6.4) is generated from it. Execution re-checks (spec 12 §7.5, spec 07 §13.4) run only on the
inline path (from `requested`) and inside the workflow step `exec:{id}` (from `approved`); `settle_approval` runs no
policy evaluation (spec 12 §7.4 step 2).

| from | to | class | performed by | stored detail |
|---|---|---|---|---|
| requested | denied | any | dispatcher (attempt paused; skill scope; `Effect` call while the workspace's audit chain has an unacknowledged head mismatch, resolution B6, spec 12 §6.2 step 4c; policy Deny; owner Deny inside the inline wait; inline re-check `Blocked` / `BindingChanged` / digest mismatch found before the `Allowed` commit; the attempt's gate is closed before an approval is opened or before the `Allowed` CAS → `attempt_abandoned`, spec 12 §6.2), recovery (attempt abandoned), `request_cancel` | `deny_source` ∈ turn_paused / skill_scope / audit_integrity / policy / approval / policy_recheck / attempt_abandoned / run_cancelled; `deny_reason` for an answer DENIED; re-check stamp for policy_recheck; `receipt` |
| requested | pending_approval | any | `park_call_for_approval` (inline wait elapsed, client cancelled, sibling paused the attempt, the attempt's gate closed during the inline wait, inline re-check `NeedsNewApproval` after `create_approval` of the new approval) | `approval_id`; attempt paused in the same transaction |
| requested | allowed | any | dispatcher: verdict Allow, or Allow* decided inside the inline wait and the inline re-check returned `Proceed` | policy stamp (re-check stamp on the inline path) |
| pending_approval | approved | any | `settle_approval(Execute)`: the approval row is `approved` | none; the `ask` stamp from `create_approval` stays |
| pending_approval | rejected | any | `settle_approval(OwnerRejected)`: the approval row is `rejected` | `reject_source` = owner |
| pending_approval | expired | any | `settle_approval(Expire)` | |
| pending_approval | cancelled | any | `request_cancel`; `set_run_status` to failed (spec 12 §3.2) | |
| allowed | executing | any (mandatory for effect and idempotent_write; the dispatcher also takes it for `ask_user`) | dispatcher, marker committed before the handler, only if its `RecheckBasis` still matches (§12) | `executing_from` = allowed, once-grants consumed, volume taint |
| allowed | done | read only | dispatcher, no marker | result, `result_trust`, taint |
| allowed | failed | any | dispatcher (failure before the handler, e.g. `vault_sealed`; the attempt's gate is closed before the `Executing` CAS or before an unmarked Read starts → `interrupted`, spec 12 §6.2; the `Executing` CAS refused after the `Allowed` commit, on the plain-Allow and the inline path alike: `RecheckBasis` still stale after 3 retries or its repeated check not `Proceed`, once-grant consumption failed, audit head mismatch detected by that transaction → `reeval_blocked`, spec 12 D-8 / D-47, spec 07 §13.4 steps 3 and 5), recovery (`interrupted`), `request_cancel` (`interrupted`, audit `tool_call.failed`) | `fail_kind`; `receipt`; re-check stamp when a repeated check ran |
| approved | executing | any | `exec:{id}`: re-check `Proceed` and an unchanged `RecheckBasis`; once-grants consumed in the same transaction | `executing_from` = approved, re-check stamp, once-grants consumed, volume taint |
| approved | failed | any | `exec:{id}`: re-check `Blocked` (`reeval_blocked`), `BindingChanged` or digest mismatch (`binding_changed`) | `fail_kind`, re-check stamp |
| approved | pending_approval | any | `exec:{id}`: re-check `NeedsNewApproval` → `reapprove_call` (new approval row, new `approval_id`, one transaction) | new `approval_id`; the earlier approval row stays `approved` |
| approved | cancelled | any | `request_cancel` before `exec:{id}`; `set_run_status` to failed | |
| executing | done | any | dispatcher or `exec:{id}`; for `ask_user` `record_question` | result, taint, `receipt` |
| executing | failed | any | handler error; dispatcher, in-turn call whose handler was never started because the attempt's gate was closed at the last check (`interrupted` for every class: a proven non-start, spec 12 §6.2); dispatcher or `exec:{id}`, `ask_user` whose `record_question` returned `TurnHasQuestion` (`interrupted`, result PAUSED, receipt owed, spec 12 §8.1); recovery (`abandon_turn`, or `repair_orphan_executing` for a terminal run or an ended attempt) for idempotent_write (`interrupted_idempotent`) and read (`interrupted`) | `fail_kind`; `receipt` |
| executing | indeterminate | effect only | recovery found the marker without a result (`abandon_turn`; `exec_unknown` on replay; `repair_orphan_executing` when the run became terminal, or the attempt of an in-turn call ended, and the call has no `InflightCalls` entry in this process, spec 12 §10.3, e.g. a crash or dropped handler future after cancel, before the handler's result was stored; a handler still running after cancel keeps its row and ends `done` / `failed`); never retried | `call_indeterminate` notification |

Not allowed: `requested → cancelled` (run cancel denies instead), `allowed → cancelled` (an abandoned or
run-cancelled allowed call fails as `interrupted`), `approved → denied` (a post-turn re-check deny is `approved → failed(reeval_blocked)`),
`allowed → denied` (once the inline row is `allowed`, every later failure is `allowed → failed(reeval_blocked)`;
`denied(policy_recheck)` applies only while the row is still `requested`),
`pending_approval → rejected` by policy (`reject_source` is only `owner`), `approved → done` for any class (post-turn
execution always commits `executing`, because the once-grant consumption shares that transaction), and
`allowed → done` for `idempotent_write`, which must pass through `executing` so recovery can map
`executing + idempotent_write → failed(interrupted_idempotent)`. Terminal: denied, rejected, expired, cancelled, done,
failed, indeterminate. Re-approval is a state transition on both paths: inline `requested → pending_approval`
(`create_approval` for the new approval, then `park_call_for_approval`), post-turn `approved → pending_approval`
(`reapprove_call`); the workflow then awaits the new `approval:<id>` promise (spec 12 §7.4 step 3).

Cancellation and attempt fence. `transition_call` admits a call to `allowed` or `executing` only while the run can
still act and, on the in-turn path, only for a live attempt. Under the run lock and before the `RecheckBasis`
comparison it checks:
- `Allowed` and `Executing` targets: the `runs` row is non-terminal with `cancel_requested_at_ms IS NULL`, else
  `StaleState { entity: "run_cancelled" }`;
- an in-turn transition (`Allowed`, and `Executing` from `allowed`: the dispatcher path, whose call belongs to a
  live attempt; `Executing` from `approved` runs in `exec:{id}` after the attempt ended and carries no in-turn
  binding): the call's `turns` row is the run's newest attempt, in `starting|running|paused`, with
  `mcp_token_revoked_at_ms IS NULL`, else `StaleState { entity: "attempt_ended" }`.
Nothing is written on failure. The attempt's in-memory gate (spec 12 §6.2, spec 00 §15.2) is checked by the dispatcher
in addition; the store does not know it, and this fence is unchanged by it. Moves to `denied` and `failed` are not
admissions and are not fenced, so the dispatcher can close a row after its attempt's token was revoked or its attempt
ended. `insert_call` has an attempt fence of its own: under the run lock, an attempt that is `finished` or `abandoned`
or revoked (`mcp_token_revoked_at_ms` set, for `api:*` too) → `StaleState { entity: "attempt_ended" }`, nothing written,
checked before the dedupe.
Run fence. A run that is terminal or has `cancel_requested_at_ms` set takes no new call, approval or grant. Under the
run lock and before anything else, `insert_call`, `create_approval` (every kind) and `reapprove_call` return
`StaleState { entity: "run_cancelled" }`, and `decide_approval` of a still pending approval with an Allow* decision
returns `StoreError::Closed`; nothing is written. A `Deny`, a replay of an applied decision and every move that closes a
row are not fenced. A cancel is terminal at once, so nothing can appear between its sweep and the closing of the
attempt's gate.
Together with `request_cancel` moving `allowed` rows to `failed(interrupted)` in its
own transaction under the same lock, no call is admitted to `allowed` / `executing` after `request_cancel` commits,
and no Effect handler is entered for a cancelled run.

### 7.2 Attempts (`turns.state`) — spec 12 §4.1 `AttemptState`

| from | to | by |
|---|---|---|
| — | starting | `begin_turn` (attempt = max + 1, token hash, session mode) |
| starting | running | `mark_turn_running` (provider spawned; `provider_pid`) |
| starting | finished | `end_turn` (spawn failure, or a gate failure before the prompt; the owner cancelled before the spawn: outcome `interrupted`, spec 05 §4.4; `AttemptOutcome::NotStarted` when the budget reservation was rejected, spec 12 §4.2 step 7) |
| starting, running | paused | `set_turn_paused` / `park_call_for_approval` / `record_question`; `pause_reason` set once, first reason wins |
| running, paused | finished | `end_turn`; token revoked in the same update |
| starting, running, paused | abandoned | `abandon_turn` (recovery, spec 12 §10.1); token revoked; ledger repaired in the same transaction |

Terminal: finished, abandoned. A paused attempt never returns to running. `starting → paused` exists because the
token is accepted from `begin_turn` on (resolution A2) and a call can pause the attempt before the `Spawned` event is
processed (the gate opens in the harness's stdout reader, which does not wait for that event to be processed; codex
and `api:*` start with an open gate): an Ask after the inline wait, `ask_user`, or a sealed vault. `mark_turn_running` on an attempt that is already `paused` sets only
`provider_pid` and `running_at_ms` (new `change_seq`) and leaves `state = 'paused'`; on a `finished` or `abandoned`
attempt it is a no-op that returns the stored record.

### 7.3 Other machines

| table.column | transitions | terminal |
|---|---|---|
| `runs.status` | any non-terminal → any other non-terminal except `queued`; a waiting status → itself with a different `wait_key` (e.g. `waiting_approval` from `approval:A` to `approval:B`); any non-terminal → completed / failed / cancelled (spec 12 §3.2 decides which edges it uses). `wait_key` is set exactly when the status is waiting, to the name the workflow awaits (`WaitRef`, §12) | completed, failed, cancelled |
| `approvals.state` | pending → approved / rejected (`decide_approval`; approved needs `control_mac`, §6.10); pending → expired (`settle_approval(Expire)`, `decide_approval` after the deadline, and for egress cards `create_approval` finding the run's card for that origin past its deadline or `expire_stale_egress_cards`); pending → cancelled (`request_cancel`, `abandon_turn`, `settle_approval(Cancel)`, and, with `close_reason = 'run_finished'`, `set_run_status` to completed / failed for egress cards and to failed for every kind). A re-approval (`create_approval` inline, `reapprove_call` in `exec:{id}`) inserts a NEW pending row for the same call and leaves the earlier `approved` row unchanged | all but pending |
| `grants` | active → revoked (once); `uses_remaining` 1 → 0 once (`consume_once` by the call named in `once_call_id`) | revoked |
| `budget_reservations.state` | open → reconciled / released / charged_unknown (spec 07 §12.3) | all but open |
| `notifications.response_state` | open → answered (`answer_question`, audit `question.answered`); open → expired (`settle_question(Expired)` from spec 12's `answer_settle:{q}`, audit `question.expired`); open → cancelled (`request_cancel`, audit `question.cancelled { reason_code: run_cancelled }`; `settle_question(Cancelled)` for the same edge, same event; `set_run_status` to failed, `reason_code: run_finished`) | all but open |
| `schedules` | enabled ↔ disabled; any → cancelled | cancelled |
| `schedule_ticks.state` | (insert, `enqueue_tick`) → pending; pending → started / skipped (`admit_tick`) | started, skipped |
| `memory_notes.status` | any → purged (ticket) only; every other status change is a new revision (spec 15 §10.1) | purged |
| `memory_index_generations.state` | building → active / failed; active → retired; retired → dropped | failed, dropped |
| `memory_index_jobs.state` | pending → running → done / pending (retry) / dead / superseded; dead → pending (`requeue_dead`) | done, superseded |
| `telemetry_outbox` | undelivered → claimed → delivered / undelivered (backoff) / dead; dead → undelivered (`daromadar stats retry-dead`, spec 08) | delivered |
| `sandbox_volumes.taint` | only grows; owner clear → 0 (`mark_volume_trusted`, B9) | — |
| `runs.trusted_origins`, `runs.workspace_origins`, `runs.last_change_seq` | only grow | — |
| `memory_index_generations.graph_cursor_main` / `graph_cursor_quarantine` | only grow (`record_graph_write`) | — |

## 8. Hot queries and their indexes

Run claiming belongs to zaamin (spec 01); the daromadar schema has no run-claim query. The only claim queries here
are the outbox and index-job queues (§9.3).

| query | caller | index |
|---|---|---|
| per-attempt MCP bearer → attempt + run (brief §6.1 step 1) | runtime's token verifier behind spec 16's perimeter (cache miss) | `turns.mcp_token_hash` UNIQUE |
| vendor call id dedupe within an attempt (`call_by_vendor_id` before bind, `insert_call`) | dispatcher | `tool_calls_vendor_dedupe` |
| calls of turn n across attempts (receipts block) | runtime recovery | `tool_calls_turn_no` |
| owed receipts of a run | `put_turn_input` | `tool_calls_owed` |
| open calls of a run (cancel, recovery) | runtime | `tool_calls_open` |
| turn input / summary lookups | context assembly | `messages_one_turn_input`, `messages_one_summary` |
| console run list, newest first, keyset `(created_at_ms, run_id) <` cursor | console `/runs` | `runs_list`, `runs_by_status` |
| active runs dashboard | console `/` | `runs_active` |
| `waiting_unseal` runs and their `wait_key` (`on_unsealed`, unseal reconciler, spec 12 §8.3 / §10.3) | runtime | `runs_by_status` |
| stale pending egress cards (`expire_stale_egress_cards`) | runtime periodic reconciler (spec 12 §10.3) | `approvals_egress_deadline` |
| `executing` calls of terminal runs, and in-turn ones of ended attempts (`orphan_executing_calls`) | runtime reconciler (spec 12 §10.3) | `tool_calls_open` + `runs` PK + `turns` PK |
| pending approvals badge + list | console, CLI | `approvals_pending` |
| pending egress card for (run, origin) | egress proxy | `approvals_one_egress_card` |
| SSE resume of a run stream: transcript `seq > cursor` | console SSE | `messages` PK `(run_id, seq)` |
| run stream: turn / call rows with `change_seq` above a known row version (§9.5) | console SSE | `turns_change`, `tool_calls_change` |
| SSE resume of the global stream: `audit_events (chain_id, seq) > Last-Event-ID` (spec 09 §8.3) | console SSE | `audit_events` PK `(chain_id, seq)` |
| latest `audit.head_mismatch` per chain at startup (spec 08 §6.4) | audit `HeadTracker` | `audit_events_head_mismatch` |
| run policy state (taint, trusted and workspace origins) before an evaluation | dispatcher | `runs` PK |
| unread notifications / open questions | console, CLI | `notifications_unread`, `notifications_open_q` |
| grant candidates for a policy evaluation | policy (`GrantStore::candidates`) | `grants_candidates`, `grants_run` |
| budget view of a run | policy (`BudgetStore::view`) | `runs` PK + `budget_open` |
| provider status for the router | router (`ProviderStateStore::load_status`) | `provider_status` PK |
| outbox ready rows | outbox consumer | `telemetry_outbox_ready` |
| index jobs ready / pending for a run | memory indexer, read-your-writes | `memory_index_jobs_ready`, `memory_index_jobs_run` |
| lexical recall | memory (`LexicalIndex::search`) | `memory_lexical_docs_tsv`, `memory_lexical_docs_keys` |
| reconcilers: runs without engine start, cancels not yet delivered to zaamin, schedules not registered, approvals / questions with unresolved promise | daemon | `runs_engine_todo`, `runs_cancel_todo`, `schedules_engine_todo`, `approvals_unsynced`, `notifications_unsynced` |
| tick admission: non-terminal runs of a schedule, pending ticks of a schedule (count for `max_queued`, smaller `tick_ms` for FIFO) (`admit_tick`); tick dedupe (`enqueue_tick`) | runtime (`scheduled_task`) | `runs_schedule`, `schedule_ticks` PK, `schedule_ticks_pending` |
| open auxiliary reservations of `(run, aux_key)` (`settle_orphans` scope `Aux`) | runtime recovery | `budget_open_aux` |
| volume trust | sandbox driver | `sandbox_volumes` PK |
| session / API token lookup by hash | console auth | UNIQUE `token_hash` |

Every foreign key has an index whose leading column is the referencing id (listed in §6), so cascades and parent
deletes do not scan child tables.

Reference SQL for the hottest paths:

```sql
-- turn_by_mcp_token (spec 16 §4.2 TurnCredentials::lookup on a cache miss; the runtime caches hits by hash until
-- end_turn / abandon_turn / revoke_turn_token committed and execute_turn returned; an attempt whose in-memory gate is
-- closed stays cached as closed until then and is never looked up here, spec 12 §6.1). 'starting' is accepted
-- (resolution A2): the token exists only after begin_turn, and the vendor CLI connects before mark_turn_running / the
-- init gate (its tools/call waits for the gate, spec 12 §6.2).
SELECT t.workspace_id, r.actor_id, t.run_id, t.turn_id, t.turn_no, t.attempt, t.provider_id, t.state, t.skill_id,
       t.mcp_token_expires_at_ms, r.trigger_origin, r.status AS run_status, r.taint
FROM daromadar.turns t JOIN daromadar.runs r ON r.run_id = t.run_id
WHERE t.mcp_token_hash = $1 AND t.state IN ('starting','running','paused') AND t.mcp_token_revoked_at_ms IS NULL
  AND t.mcp_token_expires_at_ms > daromadar.db_now_ms();

-- GrantStore::candidates (spec 07 §11.5); MAC check (§6.10, only Valid rows returned) and constraint matching
-- happen in Rust on the decoded rows; a once grant matches only the call named in once_call_id (spec 07 §11.2)
SELECT * FROM daromadar.grants
WHERE workspace_id = $1 AND actor_id = $2 AND revoked_at_ms IS NULL
  AND (expires_at_ms IS NULL OR expires_at_ms > $5)
  AND uses_remaining IS DISTINCT FROM 0
  AND ((cedar_action = $3 AND (scope = 'permanent' OR run_id = $4))
       OR (obligation_kind = 'soft_budget' AND run_id = $4))
ORDER BY created_at_ms, grant_id;

-- RunPolicyState (spec 07 §4), read by the dispatcher before each evaluation (RunStore::run returns these columns)
SELECT r.trigger_origin, r.taint, r.tainted_at_ms, r.trusted_origins, r.workspace_origins
FROM daromadar.runs r WHERE r.workspace_id = $1 AND r.run_id = $2;

-- BudgetStore::view
SELECT r.tokens_used, r.turns_used, r.consecutive_tool_errors, r.consecutive_unknown_usage,
       coalesce((SELECT sum(b.reserved_tokens) FROM daromadar.budget_reservations b
                 WHERE b.run_id = r.run_id AND b.state = 'open'), 0) AS tokens_reserved_open
FROM daromadar.runs r WHERE r.run_id = $1;
```

## 9. Concurrency

### 9.1 Isolation and lock order

All transactions run at READ COMMITTED. Multi-row invariants are protected by explicit row locks, unique / partial
unique indexes, CHECKs and the guard triggers; v1 has no SERIALIZABLE section. Lock acquisition order, always:

1. `runs` row (`SELECT … FOR NO KEY UPDATE`) — every transaction that writes any run-scoped row takes it first
   (spec 07's `try_reserve` "locks the run row" is this lock).
2. Transaction-scoped advisory lock `pg_advisory_xact_lock(hashtextextended('daromadar.policy_versions', 0))` — only
   for policy activation.
3. Other rows by table in this order: `turns`, `tool_calls`, `approvals`, `grants`, `budget_reservations`,
   `schedules`, `schedule_ticks`, `notifications`, `messages`, `sandbox_volumes`, `memory_notes`, `memory_index_generations`,
   `memory_lexical_docs`, `memory_index_jobs`, `provider_profiles`, `provider_status`.
4. `audit_chains` row (`FOR UPDATE`; several chains in ascending `chain_id`) — always last, immediately before
   commit, so the per-workspace chain lock is held for the shortest time [consult: codex Q15] (spec 08 §6.1 rule 1).

No transaction is held open across a network call, a subprocess, an inline approval wait or an embedding computation.
`FOR NO KEY UPDATE` on `runs` does not conflict with the `FOR KEY SHARE` locks that child-row inserts take for their
foreign keys.

The adapter retries a whole transaction closure up to 3 times on SQLSTATE `40001` or `40P01` (backoff 10, 50, 200 ms);
`Emit` is recomputed on retry (audit seq is assigned under the chain lock inside the transaction).

Chain head detection inside an owning transaction (spec 08 §6.4, resolution B6). Both store implementations append
`Emit.audit` through spec 08's `HeadTracker`, which compares the locked chain head with the head it expects:
- The tracker changes its expected head only after the transaction commits, both for a normal append and for a
  detection. On rollback (commit error, a `40001` / `40P01` retry, a failed CAS) it keeps the previous expected head,
  so the next append detects the same mismatch again.
- On detection the workspace hold (`hold(ws)`) is set in memory at once, before commit, and stays set until a
  committed acknowledgement (spec 08 §6.4).
- If the detecting transaction carries `tool_call.executing` for an `Effect` call (`transition_call` with
  `CallTransition::Executing` on an `effect` row), the store does not commit the marker: it rolls the transaction
  back, appends `audit.head_mismatch` alone in its own transaction, and returns
  `StoreError::StaleState { entity: "audit_chain", .. }`. The dispatcher or `exec:{id}` then takes the hold path
  (`denied(audit_integrity)` / `failed(reeval_blocked)`, spec 12 §6.2 step 4c / §7.5 step 0); the handler is never
  entered. Any other detecting transaction commits `audit.head_mismatch` first and then its own events.

### 9.2 Invariants and the lock that protects them

| invariant | protection |
|---|---|
| `messages.seq` gapless per run, commit order = seq order | `UPDATE runs SET last_message_seq = last_message_seq + n … RETURNING` under the run lock, held to commit [research: priorart B3c] |
| `tool_calls.call_seq` gapless per attempt | `UPDATE turns SET last_call_seq = last_call_seq + 1 … RETURNING` under the run lock |
| `turns.change_seq` / `tool_calls.change_seq` unique and increasing per run, commit order = change order | `UPDATE runs SET last_change_seq = last_change_seq + 1 … RETURNING` under the run lock for every insert or update of either table; triggers reject an update that does not take a new value; unique `(run_id, change_seq)` as backstop |
| attempt numbers 1, 2, 3 per turn | `begin_turn` computes `max(attempt) + 1` under the run lock; unique `(run_id, turn_no, attempt)` as backstop |
| first pause reason wins | `UPDATE turns SET pause_reason = coalesce(pause_reason, $r) … RETURNING pause_reason` under the run lock; trigger makes it set-once |
| one `turn_input` per turn, one `summary` per covered range, one answer per question | partial unique indexes on `messages`; the methods return the existing row on conflict |
| `audit_events.seq` gapless per workspace, `prev_hash` = previous `entry_hash` | chain head `FOR UPDATE`, append, `UPDATE … WHERE head_seq = $old` |
| one pending approval per call; one pending egress card per (run, origin); one pending budget approval per run | partial unique `approvals_one_pending_per_call`, `approvals_one_egress_card`, `approvals_one_budget_pending`; `create_approval` reads the existing pending egress / budget row under the run lock first, so a replay returns it (`Existing`) and a stale egress card is expired before its replacement is inserted |
| an egress card past its deadline is never reused, is expired within one reconcile interval, and never stays pending after its run ends | `create_approval` (stale card), `expire_stale_egress_cards` (periodic), `set_run_status` to completed / failed (`run_finished`), `request_cancel` |
| a decision applies once, only by the owner | `UPDATE approvals … WHERE approval_id = $1 AND state = 'pending'` under the run lock; trigger checks the owner actor and makes settled rows final |
| a cancelled run leaves no open question and no unresolved approval or question promise; no question of a terminal run is answered | `request_cancel` closes them in its transaction under the run lock; `answer_question` reads `runs.status` under the run lock (`Closed`) |
| decision vs. inline-timeout park race | `park_call_for_approval` locks the run, reads the approval `FOR UPDATE`; if already settled it returns `AlreadyDecided` and does not park |
| one executor per approved call | both executors CAS from `requested` (inline) or `approved` (workflow) |
| an `executing` marker commits only if the evaluation's inputs are unchanged | `CallTransition::Executing.basis` compared with `runs` and the discharging grants under the run lock (`StaleState { entity: "recheck_basis" }`) |
| no call, approval or grant of a run appears after the run ended or was cancelled | run fence under the run lock in `insert_call`, `create_approval`, `reapprove_call` and Allow* decisions (§7.1) |
| no call row of an attempt appears after the attempt ended or its token was revoked | `insert_call` checks the `turns` row under the run lock (`StaleState { entity: "attempt_ended" }`, §7.1) |
| an `executing` row is never left unresolved when its handler is gone | `abandon_turn` (open attempt), `exec_unknown:{id}` (`executing_from = 'approved'`, live run), `repair_orphan_executing` (terminal run, or ended attempt with `executing_from = 'allowed'`; spec 12 §10.3) |
| a run that ends failed or cancelled leaves no pending approval, no `pending_approval` / `approved` call and no open question | `set_run_status` to failed and `request_cancel` close them in their transaction under the run lock |
| no call is admitted to `allowed` / `executing` after `request_cancel` commits; no in-turn admission for an ended or revoked attempt | `transition_call` checks `runs` (non-terminal, `cancel_requested_at_ms IS NULL`) and, in-turn, the newest live attempt with an unrevoked token, under the run lock before the basis (`StaleState { entity: "run_cancelled" }` / `"attempt_ended"`, §7.1); `request_cancel` moves `allowed` rows to `failed(interrupted)` under the same lock; `begin_turn` refuses a cancelled or terminal run (`Closed`) |
| no `Effect` marker commits in a transaction that detected a foreign chain append | §9.1 head detection rule (`StaleState { entity: "audit_chain" }`) |
| a `once` grant is used once, and only by the call it was made for | `UPDATE grants SET uses_remaining = 0, consumed_by_call_id = $call, … WHERE grant_id = ANY($1) AND uses_remaining = 1 AND once_call_id = $call AND revoked_at_ms IS NULL`; row count ≠ number of ids → rollback, `ConsumeError` (spec 07), inside the `executing` transaction; CHECK `consumed_by_call_id = once_call_id` as backstop |
| two ticks of one schedule are admitted one at a time (`overlap = 'skip'` starts at most one run) | `admit_tick` locks the `schedules` row `FOR UPDATE` before reading the schedule's runs and ticks; PK `(schedule_id, tick_ms)` and `runs_client_request` dedupe a replayed tick |
| hard budget never exceeded by concurrent reservations | run lock, `tokens_used + Σ open reserved + tokens ≤ hard_limit`, insert (spec 07 §12.3) |
| run taint only grows, durably before results reach a model | `UPDATE runs SET taint = taint \| $bits` in the same transaction that stores the call result; trigger rejects shrinking [consult: codex Q13] |
| a workspace connection's run taint, volume taint and `workspace_origins` entry commit together | `record_workspace_connection` (§10.5): run lock, then `sandbox_volumes`, one transaction |
| derived runs start with the creator's taint | `create_run` reads parent / schedule taint inside its transaction (§10.3) |
| one active policy version | partial unique `policy_versions_one_active`; activation updates old then new in one transaction under the advisory lock |
| vendor-call dedupe | run lock + `tool_calls_vendor_dedupe` as backstop; the loser of a race gets `Duplicate` and writes nothing |

### 9.3 Queues (outbox and index jobs)

Claims use `FOR UPDATE SKIP LOCKED` and a lease in DB time; the lease survives the claim transaction so no transaction
is open while delivering. Outbox (spec 08 §15.2, `OutboxSource::claim`):

```sql
UPDATE daromadar.telemetry_outbox
SET claimed_until_ms = daromadar.db_now_ms() + $2
WHERE id IN (
    SELECT id FROM daromadar.telemetry_outbox
    WHERE delivered_at_ms IS NULL AND dead_at_ms IS NULL
      AND next_attempt_at_ms <= daromadar.db_now_ms()
      AND (claimed_until_ms IS NULL OR claimed_until_ms < daromadar.db_now_ms())
    ORDER BY id
    LIMIT $1
    FOR UPDATE SKIP LOCKED)
RETURNING id, event_id, target, row, attempts;
-- mark_delivered: UPDATE … SET delivered_at_ms = daromadar.db_now_ms(), claimed_until_ms = NULL
--                 WHERE id = ANY($1) AND delivered_at_ms IS NULL
-- reschedule:     UPDATE … SET claimed_until_ms = NULL, attempts = attempts + 1, last_error_class = $3,
--                              next_attempt_at_ms = $2 WHERE id = ANY($1)
-- mark_dead:      UPDATE … SET claimed_until_ms = NULL, attempts = attempts + 1, last_error_class = $2,
--                              dead_at_ms = daromadar.db_now_ms() WHERE id = $1
-- prune_delivered: DELETE … WHERE delivered_at_ms < $1 (batches of 1,000)
```

The dead-letter limit, backoff and delivered-row retention are spec 08's (`[outbox]`, spec 08 §19); this spec
defines no outbox keys. Index jobs (spec 15 §8.2, `IndexJobStore::claim`) use the same shape with `state =
'running'`, `lease_owner`, `lease_expires_at_ms = db_now + lease`, eligibility `state = 'pending' AND
next_attempt_at_ms <= db_now` or `state = 'running' AND lease_expires_at_ms < db_now`, `ORDER BY created_at_ms,
job_id`; `finish` checks `lease_owner` and the lease (else `LeaseLost`). Delivery is at-least-once; ClickHouse
dedupes by `(sorting key, version = id)` and nuqta upserts are idempotent per deterministic point id. A lease of 0 ms
makes a claimed row reclaimable immediately; the contract tests use this instead of waiting.

### 9.4 Wake hints

Mutating transactions that the console shows issue `SELECT pg_notify('daromadar_events', $payload)` before commit,
payload `<workspace_id>:<kind>:<id>` (kind ∈ `run`, `message`, `approval`, `notification`, `provider`; provider rows
are installation-wide and use `-` as the workspace part). The outbox insert issues `pg_notify('daromadar_outbox',
'')`. Notifications are hints only: they are delivered only after commit, payloads must stay short, and a listener
that is not connected misses them, so every consumer also polls and re-reads state from the tables
[research: clickstack Q6c]. zaamin's own wake channel is spec 01's.

### 9.5 Resume cursors and row versions for the console (resolution A15)

No event table exists. Spec 09 §8.1/§8.3 owns the streams; this spec provides the sequences, each allocated under a
lock so its order equals commit order:

| stream (spec 09) | sequence | store read |
|---|---|---|
| run stream, transcript | `messages.seq` (per run) | `messages_since(run, cursor, limit)` |
| run stream, attempts and ledger | row version `change_seq` on `turns` and `tool_calls`, from `runs.last_change_seq` (per run) | the snapshot reads current rows with their `change_seq`; `rows_changed_since(run, version, limit)` returns only rows with a larger `change_seq`, ordered by it (each row once, in its current state) |
| global stream | `audit_events.seq` (per workspace chain) | `AuditLog::read_range(ws, cursor + 1, limit)` |

Ledger and turn rows are not replayed event by event: a client keeps, per row, the copy with the larger `change_seq`,
so a live fetch and a snapshot can arrive in either order without an older copy overwriting a newer one, and a
reconnect may fetch only `rows_changed_since` the largest version it holds instead of every row. Ephemeral deltas
(thought / text deltas) are not stored and not resumable; after a reconnect the client relies on the snapshot.

## 10. Links to the engine schemas

### 10.1 Id and name links

| daromadar column | engine object | rule |
|---|---|---|
| `runs.run_id` | zaamin run id (spec 01 `zaamin.runs`) | same UUID, chosen by daromadar and passed as `StartOptions.run_id` / `EnqueueRequest.run_id` (spec 01); no FK |
| `approvals.promise_name` = `approval:<approval_id>` (kinds tool, budget) | zaamin named promise `(run_id, name)` | resolved after the approval commit; egress cards have no promise (spec 07 §14.2) |
| `notifications.notification_id` (questions) | zaamin promise `answer:<notification_id>` | resolved after the answer commit |
| `schedules.zaamin_schedule_id` (kind cron) | zaamin cron schedule id (`zaamin.schedules`) | the id returned by `RunAdmin::schedule` (upsert by name `daromadar:<schedule_id>`, so re-registration is idempotent), stored by `mark_schedule_registered`; used by `set_schedule_enabled` on cancel / disable (spec 12 §15); no FK |
| `schedules.zaamin_run_id` (kinds once, followup) | zaamin run of the `followup` workflow | same UUID; no FK |
| `memory_index_generations.collection` | nuqta collection name | text reference |
| `memory_notes.entity_ids`, `memory_index_jobs.item_id`, `memory_lexical_docs.item_id` (fact, entity) | silsila fact-version and node ids | id references |
| silsila namespaces | `daromadar.<workspace_id>.main` / `daromadar.<workspace_id>.quarantine` | looked up by name with `Graph::create_namespace` (idempotent by name, spec 03) per spec 15 §2.1; daromadar stores no namespace id and does not use `workspace_id` as a silsila key |
| `provider_profiles.credential_handle`, any `vault://…` in args | tijori secret heads | handle strings only, never values |
| `workspace_id` | tijori `ScopeId` (spec 04 §3, AAD tag 4) | daromadar passes its `workspace_id` as the `ScopeId` |

### 10.2 Starting runs (daromadar row first, every origin)

1. `create_run` inserts `runs` (status `queued`, `engine_started_at_ms = NULL`) and the initial messages, with audit,
   deduplicated by `run_id` and by `(workspace_id, client_request_id)`.
2. The runtime starts the zaamin workflow with the same `run_id` (spec 01 `RunAdmin::start` with
   `StartOptions { run_id: Some(run_id), … }`); an existing run id with the same workflow and input digest is
   `Existing`, a different digest is `IdempotencyConflict` (spec 01).
3. `mark_engine_started(run_id, now)`.
4. A reconciler (at boot and every `runtime.reconcile_interval`, spec 12) lists `runs_missing_engine_start` older than
   30 s (runs with `cancel_requested_at_ms` set are excluded) and repeats steps 2–3.

Cancellation follows the same pattern: `request_cancel` commits first (§13), then the runtime calls zaamin
`cancel_run` and `mark_engine_cancelled(run, now)`. The cancel reconciler lists `runs_cancel_undelivered(limit)`
(`cancel_requested_at_ms IS NOT NULL AND engine_cancelled_at_ms IS NULL`, index `runs_cancel_todo`) and repeats the
zaamin call and the mark, so a crash between the commit and `cancel_run` never leaves the workflow running.

Scheduled runs (spec 12 §9.2): the zaamin cron tick starts a separate `scheduled_task` workflow run (spec 01
idempotency key `(schedule_id, tick_ms)`). It journals `run_id = ctx.new_id()`, records the tick with
`ScheduleStore::enqueue_tick(schedule_id, tick_ms, now)` (row `pending`), then calls
`ScheduleStore::admit_tick(schedule_id, tick_ms, run, max_queued, now)` (through spec 12's scheduled start, repeated
after each `Wait`), which decides the tick
and, when it is admitted, follows step 1 inside the same transaction, then steps 2–3, with
`trigger_origin = scheduled`, `schedule_id` set, the workspace owner actor as `actor_id` (spec 12 D-39) and
`client_request_id = "sched:<schedule_id>:<tick_ms>"`; a re-run of the step returns the recorded admission. Overlap,
disablement and `end_at_ms` are decided there under the schedule row lock (§6.5), not in a separate earlier step,
so two concurrent ticks cannot both see "no run in progress". One-shot and followup
schedules (kinds `once`, `followup`) are started by the `followup` workflow (spec 12 §9.3) the same way with
`client_request_id = "sched:<schedule_id>:<due_at_ms>"`; kind `followup` sets `trigger_origin = followup` and
`parent_run_id = created_by_run_id`, kind `once` sets `trigger_origin = scheduled` and no parent. Schedules follow the
same "daromadar row first, then engine (cron schedule or followup run), then `mark_schedule_registered`, plus
reconciler" pattern.

### 10.3 Taint inheritance

`create_run` applies, inside its transaction (spec 14 INV-10, spec 07 §10.1):
- `parent_run_id` set (continuation or followup): `taint |= parent.taint`, `trusted_origins ∪= parent.trusted_origins`;
- `schedule_id` set: `taint |= schedule.taint_at_create`, `trusted_origins ∪= schedule.trusted_origins_at_create`;
- `tainted_at_ms = created_at_ms` when the resulting taint is non-zero.
`create_schedule` stores `taint_at_create = runs.taint` and `trusted_origins_at_create = runs.trusted_origins` of the
creating run, read under its run lock. A result that the parent commits after this transaction is covered by
`add_run_taint` before the child's prompt (spec 12 §3.3). A console-created schedule stores 0 and `{}`.
`workspace_origins` is not inherited by derived runs.

### 10.4 Status

`runs.status` is the daromadar view, written by the workflow's steps through `set_run_status` (idempotent replay rule,
§7). Every waiting status is written with the `WaitRef` of the promise or timer the workflow awaits next (§12), so
`runs.wait_key` always names that promise; wakers that only know the run (`RunService::on_unsealed`, the unseal
reconciler, spec 12 §8.3 / §10.3) list `waiting_unseal` runs through `runs_by_status` and resolve exactly their
`wait_key`. `daromadar doctor` (spec 09/10) reports daromadar runs that are non-terminal while their zaamin run is terminal,
and the reverse; the runtime reconciler repairs the first case (spec 12 §10.3) only for runs with
`engine_started_at_ms IS NOT NULL` whose zaamin run is terminal or no longer exists (→ `failed(engine_terminal)`,
`run.status_repaired`). A run with `engine_started_at_ms IS NULL` may have no zaamin row yet by design (a crash
before §10.2 step 3, or the normal in-process window before `RunAdmin::start`); it is handled only by
`runs_missing_engine_start` (§10.2 step 4), which starts it, and is never repaired as `engine_terminal`.

Nothing in the `daromadar` schema depends on zaamin rows after a run terminates (resolution B2): by the time a run's
status becomes terminal, its transcript, ledger, attempts, approvals, usage and final output are already in
`daromadar.*` rows written by the workflow's own steps, and the console and audit read only those. zaamin's
retention of terminal runs (30 days, spec 01) may delete journal rows without affecting any query of this spec.

### 10.5 Workspace connections (resolution B11)

`record_workspace_connection(run, origin, project_volume, now, emit)` is called by the runtime's
`ConnectAuthorizer::before_first_byte` (spec 06 §6.6, spec 12 §17.4) for the first allowed connection of a workspace
container to an origin. In one transaction under the run lock:
1. if the run's taint is empty before this call, append `origin` to `runs.workspace_origins`;
2. `taint |= FILE_FROM_NETWORK` (and `tainted_at_ms` if first);
3. when `project_volume` is set, `sandbox_volumes.taint |= FILE_FROM_NETWORK` for that volume.
`workspace_origins` is consulted only for `source = workspace` connections: spec 07 treats an origin in
`trusted_origins ∪ workspace_origins` as trusted for further workspace traffic of that run, and steps up any other
new host. It never enters `trusted_origins` and never applies to `http_request` or browser traffic. Derived runs do not
inherit it (§10.3).

## 11. Retention

GC runs in the daemon once per hour (`HousekeepingStore::gc`, from M4: §12 "By milestone"), deleting in batches of
1,000 rows per transaction.

| data | rule | default |
|---|---|---|
| `audit_events`, `audit_chains`, `audit_checkpoints`, `audit_payloads` | never deleted (no privilege, triggers); payload purge only through spec 08 §9 | — |
| `memory_notes` | never deleted; forget is a new revision, purge blanks content (spec 15) | — |
| `memory_index_generations` | kept; spec 15 drops retired generations (`dropped` state) and their lexical docs | — |
| `policy_versions`, `skills`, `schedules`, `grants` (permanent), `api_tokens`, `workspaces`, `actors`, `provider_profiles` | kept | — |
| `telemetry_outbox` | delivered rows pruned by spec 08's consumer (`prune_delivered`); dead rows kept until `retry-dead` or manual delete (spec 08 §18) | spec 08 |
| `memory_index_jobs` done / superseded | `updated_at_ms < now − retention.index_jobs` | `"7d"` |
| `console_sessions` | `max(expires_at_ms, revoked_at_ms) < now − retention.sessions` | `"30d"` |
| `notifications` read / dismissed | `created_at_ms < now − retention.notifications` | `"90d"` |
| `budget_reservations` closed | `closed_at_ms < now − retention.budget_reservations` | `"90d"` |
| `schedule_ticks` settled (`started`, `skipped`) | `tick_ms < now − 30 d` (fixed: a row is needed only while its `scheduled_task` run can replay, and zaamin keeps terminal runs 30 days, resolution B2); `pending` rows are never deleted | 30 d |
| `artifacts` | row with `expires_at_ms < now` (set at insert from spec 10's `retention.artifacts`): file deleted when no other live row has the same `sha256`, then `deleted_at_ms` set | per row |
| terminal `runs` (cascades turns, messages, tool_calls, approvals, run/once grants, reservations, artifacts, notifications; nulls `schedule_ticks.run_id`) | `finished_at_ms < now − retention.runs` when `retention.runs ≠ "0"` | `"0"` = keep forever |

Partitioning: none in v1. Every table is keyed for single-owner volumes and retention deletes rows by index; the
decision is revisited when `daromadar doctor` reports a table above 10 million rows.

## 12. `ControlStore` trait

Crate `daromadar-runtime`, module `store`. Object-safe via `async_trait` (used as `Arc<dyn ControlStore>`). This is
the only definition of `ControlStore`; spec 12 states which methods each workflow step calls. All id newtypes live in
`daromadar-types`: the brief §2 ids plus `SessionId`, `ApiTokenId`, `CredentialId`, `PolicyVersionId`, `SkillId`,
`ScheduleId`, `NotificationId`, `ReservationId`, `MessageId`, `ChainId`; no other crate defines them (specs 09 and 12
use these). Record structs have exactly the columns of their table as fields (same names; NULL → `Option`;
`bytea(32)` → `[u8; 32]`; text enums → Rust enums). Both implementations are constructed with an
`Arc<dyn daromadar_types::control_mac::ControlMacKey>`, which their `GrantStore` and `PolicyVersionStore` impls use
(§6.10); approval, schedule and skill MACs arrive as `control_mac` fields of the inputs and are returned unchanged in
the records for the runtime to verify.

`ControlStore` also requires spec 07's `daromadar_policy::{GrantStore, BudgetStore, PolicyVersionStore}` as
supertraits; `PgControlStore` implements them over `grants`, `budget_reservations` + `runs` counters, and
`policy_versions`. `PgControlStore` additionally implements spec 05's `daromadar_providers::ProviderStateStore`
(provider tables), spec 08's `AuditLog`, `OutboxSource` and `OutboxWriter`, and spec 15's `NoteStore`,
`IndexJobStore` and `LexicalIndex` (§14). This needs `daromadar-store-pg → daromadar-policy, daromadar-providers,
daromadar-memory, daromadar-audit, daromadar-otel` in spec 00's DAG.

```rust
pub type StoreResult<T> = Result<T, StoreError>;
pub type Sha256 = [u8; 32];

/// Side effects committed atomically with the state change of the method they are passed to.
#[derive(Debug, Default, Clone)]
pub struct Emit {
    pub audit: Vec<daromadar_audit::NewAuditEvent>,     // event types from spec 08 §4 only
    pub outbox: Vec<daromadar_otel::OutboxRecord>,       // event_id, workspace_id, target, entity_id, row (spec 08 §15.1)
    pub notifications: Vec<NewNotification>,
}

pub enum Created<T> { Created(T), Existing(T) }
pub struct PageReq { pub limit: u32 /* 1..=200 */, pub after: Option<Cursor> }
pub struct Page<T> { pub items: Vec<T>, pub next: Option<Cursor> }    // Cursor = opaque (sort key, id)

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{entity} not found")] NotFound { entity: &'static str },
    #[error("{entity} already exists")] AlreadyExists { entity: &'static str },
    #[error("{entity} is {actual}, expected one of {expected:?}")]
    StaleState { entity: &'static str, expected: Vec<&'static str>, actual: String },
    #[error("illegal {entity} transition {from} -> {to}")]
    IllegalTransition { entity: &'static str, from: String, to: String },
    #[error("approval digest mismatch")] DigestMismatch,
    #[error("forbidden: {reason}")] Forbidden { reason: &'static str },        // e.g. decision by a non-owner actor
    #[error("constraint {name} violated")] Constraint { name: String },        // constraint/trigger name only
    #[error("control MAC key unavailable (vault sealed)")] KeyUnavailable,     // §6.10; maps to spec 07's KeyUnavailable
    #[error("run is cancelled or terminal")] Closed,   // begin_turn, Allow* in decide_approval (§7.1)
    #[error("schema version mismatch")] Schema(#[from] SchemaMismatch),
    #[error("database unavailable")] Unavailable,
    #[error("backend error SQLSTATE {sqlstate}")] Backend { sqlstate: String }, // never bound values or row data
}

// The spec 07 supertrait impls (GrantStore, BudgetStore, PolicyVersionStore) return daromadar_policy::StoreError:
//   KeyUnavailable → KeyUnavailable; NotFound → NotFound; Unavailable → Unavailable;
//   a grant row that fails decoding or MAC verification → Corrupt { grant_id } (row skipped, reported, never used);
//   every other variant → Backend { sqlstate } with the failing statement's SQLSTATE (23514 for a guard trigger).
// decide_approval with an Allow* decision returns KeyUnavailable while sealed and writes nothing (§6.10).

// An `Emit.audit` append fails with spec 08's `AuditError` (spec 08 §6.1 rule 4, §6.3). The method rolls back its
// whole transaction and returns this mapping; there is no `Audit` variant:
//   ChainNotFound(_)                       → NotFound { entity: "audit_chain" }
//   PayloadNotCanonical(_), PayloadTooLarge(_) → Constraint { name: "audit_payload" }
//   IntegrityHold                          → StaleState { entity: "audit_chain", expected: vec!["no_audit_hold"],
//                                                         actual: "audit_hold".into() }   (spec 08 §6.4 rule 3)
//   Storage(_)                             → Unavailable when the connection was lost, else Backend { sqlstate }
//   PayloadAlreadyTampered, CheckpointConflict, Signature: never returned by an append (they belong to
//   `purge_payload` and the checkpoint methods); mapped like Storage if one ever is.
// `MemControlStore` applies the same mapping to `MemAuditLog`'s errors.

#[async_trait::async_trait]
pub trait TenancyStore: Send + Sync {
    /// `req.owner_credential` is optional: an M2 `init` bootstraps without a console credential (spec 10 §6 step 6);
    /// `m7-console` adds the credential to an existing workspace with an idempotent insert of its own (a workspace
    /// that already has one is left unchanged).
    async fn bootstrap_workspace(&self, req: BootstrapWorkspace, emit: Emit) -> StoreResult<WorkspaceBundle>;
    async fn workspace(&self, id: WorkspaceId) -> StoreResult<WorkspaceRecord>;
    async fn workspace_by_slug(&self, slug: &str) -> StoreResult<WorkspaceRecord>;
    async fn actor(&self, ws: WorkspaceId, id: ActorId) -> StoreResult<ActorRecord>;
    async fn owner_actor(&self, ws: WorkspaceId) -> StoreResult<ActorRecord>;
    async fn daemon_actor(&self, ws: WorkspaceId) -> StoreResult<ActorRecord>;
    async fn credential_by_login(&self, ws: WorkspaceId, login: &str) -> StoreResult<Option<CredentialRecord>>;
    async fn record_login_attempt(&self, id: CredentialId, a: LoginAttempt, emit: Emit) -> StoreResult<()>;
    /// §6.11: `phc`, `updated_at_ms = now` and the caller's `auth_mac` over the new row, one update.
    async fn update_password(&self, id: CredentialId, phc: String, auth_mac: Sha256, now: EpochMs, emit: Emit) -> StoreResult<()>;
    /// `NewSession.auth_mac` (§6.11) is stored verbatim; `BootstrapWorkspace` and `NewApiToken` carry theirs the same way.
    async fn create_session(&self, s: NewSession, emit: Emit) -> StoreResult<SessionRecord>;
    /// Returns the row with its stored `auth_mac` and the actor's joined `role`; the caller verifies (§6.11).
    async fn session_by_token_hash(&self, h: &Sha256, now: EpochMs) -> StoreResult<Option<SessionRecord>>;
    async fn touch_session(&self, id: SessionId, now: EpochMs, idle_expires_at: EpochMs) -> StoreResult<()>;
    /// `reauth_at_ms = now` and the new `auth_mac` over the row with that value, one update (§6.11).
    async fn mark_session_reauth(&self, id: SessionId, now: EpochMs, auth_mac: Sha256, emit: Emit) -> StoreResult<()>;
    async fn revoke_session(&self, id: SessionId, now: EpochMs, emit: Emit) -> StoreResult<()>;
    async fn create_api_token(&self, t: NewApiToken, emit: Emit) -> StoreResult<ApiTokenRecord>;
    async fn api_token_by_hash(&self, h: &Sha256, now: EpochMs) -> StoreResult<Option<ApiTokenRecord>>;
    /// Sets `last_used_at_ms = now` (not MAC'd, §6.11); spec 09's `AuthStore::touch_token` calls it at most once per
    /// 60 s per token. A revoked or unknown token: nothing written, `Ok(())`.
    async fn touch_api_token(&self, id: ApiTokenId, now: EpochMs) -> StoreResult<()>;
    async fn revoke_api_token(&self, ws: WorkspaceId, id: ApiTokenId, now: EpochMs, emit: Emit) -> StoreResult<()>;
    async fn list_api_tokens(&self, ws: WorkspaceId) -> StoreResult<Vec<ApiTokenRecord>>;
}

#[async_trait::async_trait]
pub trait RunStore: Send + Sync {
    /// Dedupe by run_id, then (workspace, client_request_id); applies taint inheritance (§10.3).
    async fn create_run(&self, r: NewRun, initial: Vec<NewMessage>, emit: Emit) -> StoreResult<Created<RunRecord>>;
    async fn mark_engine_started(&self, run: RunId, now: EpochMs) -> StoreResult<()>;
    /// `engine_started_at_ms IS NULL AND cancel_requested_at_ms IS NULL`, older than `older_than`.
    async fn runs_missing_engine_start(&self, older_than: EpochMs, limit: u32) -> StoreResult<Vec<RunRecord>>;
    /// Cancel reconciler (§10.2): `cancel_requested_at_ms IS NOT NULL AND engine_cancelled_at_ms IS NULL`; no lock.
    async fn runs_cancel_undelivered(&self, limit: u32) -> StoreResult<Vec<RunRecord>>;
    /// Sets `engine_cancelled_at_ms` after zaamin `cancel_run` returned; no-op if already set.
    async fn mark_engine_cancelled(&self, run: RunId, now: EpochMs) -> StoreResult<()>;
    async fn run(&self, ws: WorkspaceId, run: RunId) -> StoreResult<RunRecord>;
    async fn list_runs(&self, f: RunFilter, page: PageReq) -> StoreResult<Page<RunRecord>>;   // f.workspace required
    /// CAS on `c.from`; writes status, wait_key/wait_deadline_ms (from `c.wait`), fail_kind, blocked_reason,
    /// status_detail. A change to `completed` or `failed` also cancels the run's pending egress cards;
    /// a change to `failed` also closes its other pending approvals, the calls waiting for one and its open questions
    /// (§13, spec 12 §3.2).
    async fn set_run_status(&self, run: RunId, c: RunStatusChange, emit: Emit) -> StoreResult<RunRecord>;
    async fn add_run_taint(&self, run: RunId, bits: TaintSet, now: EpochMs, emit: Emit) -> StoreResult<TaintState>;
    async fn add_trusted_origins(&self, run: RunId, origins: Vec<String>, now: EpochMs) -> StoreResult<()>;
    /// §10.5: workspace_origins (clean run only) + FILE_FROM_NETWORK on the run and the project volume, one transaction.
    async fn record_workspace_connection(&self, run: RunId, origin: String, project_volume: Option<String>, now: EpochMs,
                                         emit: Emit) -> StoreResult<TaintState>;
    async fn set_current_provider(&self, run: RunId, p: ProviderId, now: EpochMs, emit: Emit) -> StoreResult<()>;
    // No set_vendor_session: `runs.vendor_session` is written only by `TurnStore::end_turn` (AttemptEnd.run_vendor_session).
    /// Spec 12 §16 step 1 in one transaction: status cancelled; approvals pending → cancelled;
    /// ledger pending_approval → cancelled, approved → cancelled, requested → denied(run_cancelled),
    /// allowed → failed(interrupted) with `tool_call.failed`; receipts owed;
    /// every `open` question of the run → cancelled (`responded_at_ms = now`, audit `question.cancelled
    /// { reason_code: run_cancelled }` per question, from `emit`); `promise_resolved_at_ms = now` on every approval
    /// (with a promise) and question of the run whose promise is still unresolved, since nothing awaits them.
    async fn request_cancel(&self, ws: WorkspaceId, run: RunId, by: ActorId, now: EpochMs, emit: Emit) -> StoreResult<CancelEffects>;
}

/// Spec 12 §3.1's `RunPort::set_status(run, st, wait)` maps onto this one field per field.
pub struct RunStatusChange {
    pub from: Vec<RunStatus>,                 // CAS: the current status must be one of these
    pub to: RunStatus,
    pub wait: Option<WaitRef>,                // Some iff `to` is a waiting status (runs CHECK); else Constraint
    pub fail_kind: Option<FailKind>,          // Some iff `to` = Failed
    pub blocked_reason: Option<BlockedReason>,
    pub status_detail: serde_json::Value,     // object
    pub now: EpochMs,
}
/// The exact promise or timer name the workflow awaits next (spec 12 §9.1): `approval:{id}`, `answer:{q}`,
/// `unseal:init:{k}`, `unseal:{n}`, `unseal:exec:{id}:{u}`, `provider:{n}`, `resume:{n}`, `quota:{n}`, `backoff:{n}`.
/// Stored verbatim in `runs.wait_key` / `runs.wait_deadline_ms`; `RunService::on_unsealed` and the unseal
/// reconciler (spec 12 §8.3, §10.3) resolve exactly `runs.wait_key` and never derive a key from the status.
pub struct WaitRef { pub key: String, pub deadline_ms: Option<EpochMs> }

#[async_trait::async_trait]
pub trait TurnStore: Send + Sync {
    /// attempt = max + 1; stores SHA-256 of the per-attempt MCP token, expiry = db_now + token_ttl (§2),
    /// provider, session mode; state 'starting' (the token is accepted from here on). No nonce: untrusted-wrapping
    /// nonces are fresh per rendered result and never stored (resolution A16, spec 12 D-32, spec 16 §6.3).
    /// A run with `cancel_requested_at_ms` set or a terminal status → `StoreError::Closed`, nothing written.
    async fn begin_turn(&self, t: NewAttempt, emit: Emit) -> StoreResult<TurnRecord>;
    /// Store clock; only state starting|running|paused (resolution A2), unexpired and unrevoked tokens; §8 SQL.
    async fn turn_by_mcp_token(&self, h: &Sha256) -> StoreResult<Option<TurnAuth>>;
    async fn turn(&self, turn: TurnId) -> StoreResult<TurnRecord>;
    async fn list_attempts(&self, run: RunId, turn_no: u32) -> StoreResult<Vec<TurnRecord>>;   // ordered by attempt
    async fn list_turns(&self, run: RunId) -> StoreResult<Vec<TurnRecord>>;
    /// starting → running. Already `paused` (a call paused it from `starting`, §7.2): sets only `provider_pid` and
    /// `running_at_ms` (new change_seq), state stays `paused`. `finished` / `abandoned`: no-op, returns the record.
    async fn mark_turn_running(&self, turn: TurnId, pid: Option<u32>, now: EpochMs) -> StoreResult<TurnRecord>;
    /// starting | running → paused (§7.2). First reason wins; returns the stored reason to every caller.
    async fn set_turn_paused(&self, turn: TurnId, reason: PauseReason, now: EpochMs, emit: Emit) -> StoreResult<PauseReason>;
    /// Every stop, after its first signal, retried (spec 12 §4.3). Closes the attempt to admission, whatever its
    /// provider. `facts` is ORed into `stop_violation` and `stop_refusal`. Idempotent; an ended attempt is
    /// unchanged.
    async fn revoke_turn_token(&self, turn: TurnId, facts: StopFacts, now: EpochMs) -> StoreResult<()>;
    /// state finished, outcome, usage, timings, vendor session id, end kind, and `step_result` (the `TurnStep` that
    /// `turn:{n}` returns, spec 12 §4.2 step 10) in the same update; `step_result` absent for an outcome other than
    /// `not_started` → `Constraint`, nothing written. Token revoked; `runs.vendor_session` = canonical JSON of
    /// `end.run_vendor_session` (NULL when None) for every outcome except `not_started`, under the run lock; runs
    /// counters (usage_incomplete; turns_used + 1 when the outcome is not `not_started`, nor `interrupted` with
    /// `prompt_sent = false`, and no other attempt of the same (run_id,
    /// turn_no) is already counted, i.e. no other `finished` attempt with outcome <> 'not_started', checked under the
    /// run lock; abandoned attempts never count, so each turn_no counts exactly once, when its final attempt ends, spec
    /// 12 §4.1 `turn_count`); calls of the turn (every attempt) owe receipts per spec 12 §11.5 (d), i.e. when `outcome`
    /// or `end_kind` is `quota_exhausted`, `provider_error` or `interrupted`; otherwise `receipt_required = false` on
    /// the calls in `end.delivered` (each must be a `done` row of this attempt with `is_error = false` and no
    /// `receipt_turn_no`, else it is skipped). `outcome` `quota_exhausted`, `provider_error`, `interrupted` or
    /// `not_started`: `receipt_turn_no = NULL` on every call of the run whose `receipt_turn_no` is this `turn_no` (spec
    /// 12 §11.5), after the `turns` update; outbox `llm_turns` snapshot. An attempt
    /// already `finished` (replay) returns the stored record unchanged, including its `step_result`, and writes nothing
    /// (a different `step_result` in the replay is ignored). `AttemptOutcome::NotStarted` (spec 12 §4.2 step 7,
    /// reservation `Rejected`): accepted only from `starting` (else `StaleState { entity: "turn" }`); writes
    /// `usage_source = 'unavailable'` with NULL token columns, leaves `turns_used`, `usage_incomplete` and
    /// `runs.vendor_session` unchanged (`run_vendor_session` must be None, else `Constraint`), and its `emit` carries
    /// `turn.finished { end: not_started }` and no `llm_turns` outbox record (one present → `Constraint`).
    async fn end_turn(&self, turn: TurnId, end: AttemptEnd, emit: Emit) -> StoreResult<TurnRecord>;
    /// Recovery (spec 12 §10.1 steps 1 + 3): state abandoned, token revoked, ledger repair in one transaction:
    /// executing+effect → indeterminate; executing+idempotent_write → failed(interrupted_idempotent);
    /// allowed → failed(interrupted); requested → denied(attempt_abandoned) and its pending approval → cancelled;
    /// executing+read → failed(interrupted); pending_approval unchanged; then every terminal call of the attempt, not
    /// only the repaired ones, gets `receipt_required = true` (spec 12 §11.5 (a); not the `done` of an `ask_user` with
    /// `executing_from = 'allowed'`). An attempt with a stop fact also clears `receipt_turn_no` as a failed `end_turn`
    /// does. When the row's
    /// `stop_violation` is set (read under the run lock), the same transaction applies spec 05 §10.3's gate failure to
    /// the provider's `provider` row (`uncertified`, `last_error_class = lockdown_violation`; a row that already is so
    /// keeps its state and class, and only its `observed_at_ms` moves to `now`, so a canary that failed before this
    /// violation is due again; `disabled` stays), which also makes the self-test due (spec 05 §4.10), and appends
    /// `provider.lockdown_violation` (phase and codes `unknown`) and the owner notification
    /// `provider_lockdown_failed`. If the state changed, also `provider.status_changed`, the outbox row of spec 05
    /// §10.3 and NOTIFY provider, with the locked-row code of `ProviderStateStore::apply`; a write that moves only
    /// `observed_at_ms` is not a state change (spec 05 §10.3) and writes none of these three.
    /// An attempt already abandoned or finished: nothing written.
    async fn abandon_turn(&self, turn: TurnId, now: EpochMs, emit: Emit) -> StoreResult<AbandonReport>;
}

/// Store input of `end_turn` (spec 12 §4.2 steps 7 and 10). Spec 05's `TurnEnd` stays the harness enum only; the
/// runtime builds this from the `TurnReceipt` and the outcome it derives (spec 12 §4.4).
pub struct AttemptEnd {
    pub outcome: AttemptOutcome,                     // turns.outcome
    pub outcome_detail: serde_json::Value,           // object: provider error class, resets_at_ms, cached_cap_exceeded
    pub usage: daromadar_types::usage::Usage,        // spec 00 §15.3, spec 05 §9; stored unavailable for NotStarted
    pub vendor_session: Option<daromadar_providers::VendorSessionRef>,   // turns.vendor_session_id = its vendor_session_id
    pub run_vendor_session: Option<daromadar_providers::VendorSessionRef>, // runs.vendor_session (spec 12 §13), written by
                                                     // end_turn under the run lock; NotStarted must pass None and leaves
                                                     // the column unchanged
    pub delivered: Vec<CallId>,                      // proven deliveries (spec 12 §11.5); empty for NotStarted
    pub step_result: Option<serde_json::Value>,      // object; required unless outcome is NotStarted (else Constraint)
    pub end_kind: Option<String>,                    // harness end class (spec 05)
    pub prompt_sent: bool,                           // spec 05 TurnReceipt; not stored
    pub model: Option<String>,
    pub exit_code: Option<i32>,
    pub ttft_ms: Option<u64>,
    pub latency_ms: Option<u64>,
    pub compacted: bool,
    pub cost_estimate_usd_micros: Option<u64>,
    pub now: EpochMs,                                // ended_at_ms
}
/// `turns.outcome` values one to one (schema_enum_drift).
pub enum AttemptOutcome { Completed, PausedForApproval, AskedUser, QuotaExhausted, ProviderError, Interrupted, NotStarted }
// TurnRecord follows the record rule (one field per `turns` column), so it carries
// `pub step_result: Option<serde_json::Value>` and recovery (spec 12 §10.1 step 4a) returns that value for a newest
// attempt that is already `finished` instead of running the turn again.

/// Row of the §8 `turn_by_mcp_token` SQL. `binding()` gives spec 16 §4.2's `TurnBinding`, from which the runtime's
/// `TurnCredentials` impl builds `AuthenticatedTurn { binding, token_hash, expires_at_ms }`.
pub struct TurnAuth {
    pub workspace_id: WorkspaceId,
    pub actor_id: ActorId,                  // runs.actor_id (the workspace owner, spec 12 D-39)
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub turn_no: u32,
    pub attempt: u32,
    pub provider: ProviderId,               // turns.provider_id
    pub state: AttemptState,                // Starting | Running | Paused
    pub skill_id: Option<SkillId>,
    pub expires_at_ms: EpochMs,             // turns.mcp_token_expires_at_ms (store clock)
    pub trigger_origin: TriggerOrigin,
    pub run_status: RunStatus,
    pub run_taint: TaintSet,                // runs.taint at lookup time
}
impl TurnAuth { pub fn binding(&self) -> daromadar_types::dispatch::TurnBinding; }

#[async_trait::async_trait]
pub trait TranscriptStore: Send + Sync {
    async fn append_messages(&self, run: RunId, m: Vec<NewMessage>, emit: Emit) -> StoreResult<Vec<MessageRef>>;
    /// Idempotent per (run, turn_no); in the same transaction sets receipt_turn_no = turn_no on `receipts`, the call
    /// ids of this run that the content lists as reported. The content holds references, no result text (spec 12 §11.5).
    /// Replay: the first row; when the newest attempt of `turn_no` is `not_started`, `receipt_turn_no = turn_no` again
    /// on that row's reported calls that are still owed and have no owner annotation later than the row.
    async fn put_turn_input(&self, run: RunId, turn_no: u32, m: NewMessage, receipts: Vec<CallId>, emit: Emit)
        -> StoreResult<Created<MessageRecord>>;
    async fn turn_input(&self, run: RunId, turn_no: u32) -> StoreResult<Option<MessageRecord>>;
    /// Idempotent per covered range.
    async fn put_summary(&self, run: RunId, covers: (u32, u32), m: NewMessage, emit: Emit) -> StoreResult<Created<MessageRecord>>;
    async fn messages_since(&self, run: RunId, after_seq: u64, limit: u32) -> StoreResult<Vec<MessageRecord>>;
    /// Replaces `content`, sets `redacted_at_ms` / `redaction_reason`, `redaction_no + 1`; repeatable (§6.3).
    async fn redact_message(&self, run: RunId, seq: u64, reason: String, now: EpochMs, emit: Emit) -> StoreResult<()>;
}

#[async_trait::async_trait]
pub trait LedgerStore: Send + Sync {
    /// requested; dedupe (turn_id, vendor_call_id); taint_at_request = runs.taint; returns the attempt state so
    /// the dispatcher applies the paused check (spec 12 §6 step 4). Run fence (§7.1) first:
    /// `StaleState { entity: "run_cancelled" }`. An attempt that is finished, abandoned or revoked
    /// → `StaleState { entity: "attempt_ended" }`, checked first, nothing written (§7.1). A row of this attempt with the same
    /// `vendor_call_id` → `Duplicate` with that row, whatever its tool, arguments or state: nothing is written, no
    /// `call_seq` or `change_seq` is taken and `emit` is not applied. The dispatcher compares tool and arguments and
    /// chooses the answer (spec 12 §6.2, "Duplicate calls"); the store does not.
    async fn insert_call(&self, c: NewCall, emit: Emit) -> StoreResult<CallInsert>;
    /// The call of this attempt with this vendor call id, if any (spec 12 §6.2 step 2: after parse, before bind).
    /// Plain read, no lock; `insert_call` decides a race.
    async fn call_by_vendor_id(&self, turn: TurnId, vendor_call_id: &str) -> StoreResult<Option<CallRecord>>;
    /// CAS from `from`; validated against §7.1 before SQL. `Allowed` / `Executing` targets first pass the §7.1
    /// cancellation and attempt fence under the run lock (`StaleState { entity: "run_cancelled" | "attempt_ended" }`,
    /// nothing written), then the `RecheckBasis` comparison.
    async fn transition_call(&self, call: CallId, from: CallState, step: CallTransition, now: EpochMs, emit: Emit)
        -> StoreResult<CallRecord>;
    async fn call(&self, call: CallId) -> StoreResult<CallRecord>;
    async fn calls_for_turn_no(&self, run: RunId, turn_no: u32) -> StoreResult<Vec<CallRecord>>; // ordered (attempt, call_seq)
    async fn calls_for_run(&self, run: RunId) -> StoreResult<Vec<CallRecord>>;
    async fn owed_receipts(&self, run: RunId) -> StoreResult<Vec<CallRecord>>;   // receipt_required AND receipt_turn_no IS NULL
    /// Indeterminate calls only; makes the receipt owed again.
    async fn annotate_call(&self, ws: WorkspaceId, call: CallId, a: OwnerAnnotation, by: ActorId, now: EpochMs, emit: Emit)
        -> StoreResult<CallRecord>;
    /// Replaces `args` / `result`, sets `redacted_at_ms`, `redaction_no + 1`; repeatable (§6.4). Same transaction:
    /// `expires_at_ms = now` on the call's `<tool>.receipt` artifacts (spec 12 §11.5); the §11 GC removes the files.
    async fn redact_call(&self, call: CallId, reason: String, now: EpochMs, emit: Emit) -> StoreResult<()>;
    /// Reconciler listing (spec 12 §10.3, startup and periodic): `executing` rows whose run is terminal (completed /
    /// failed / cancelled), and those with `executing_from = 'allowed'` whose attempt is finished or abandoned, ordered
    /// by (run_id, call_id). Never a row of an open attempt, nor an `executing_from = 'approved'` row of a live run
    /// (its `exec:{id}` step is open and replay resolves it).
    async fn orphan_executing_calls(&self, limit: u32) -> StoreResult<Vec<CallRecord>>;
    /// Spec 12 §10.3: for each listed call of `run` that qualifies as above and is still `executing`, the §10.1 step 1
    /// class mapping in one transaction: effect → indeterminate (+ `call_indeterminate` notification),
    /// idempotent_write → failed(interrupted_idempotent), read → failed(interrupted); spec 08 §4.3 events in `emit`;
    /// repaired rows owe receipts (as `abandon_turn`). The runtime lists only calls with no `InflightCalls` entry in
    /// this process (spec 12 §10.3: one registry of call ids entered by the dispatcher and by `exec:{id}` before the
    /// `executing` CAS and left only after the terminal `transition_call` commits or the handler future is dropped,
    /// independent of the `AttemptRegistry`, so a revoked attempt's still-running handler is never repaired); an
    /// `executing` row of the run that is not listed is never touched. A listed `executing` call that does not qualify
    /// → `StaleState { entity: "orphan_call" }`, nothing written. A listed id that is no longer `executing` at commit is
    /// skipped, and the `emit` entries that name it are not applied; no row repaired → `Ok` with an empty report and no
    /// `emit`.
    /// Idempotent: a second call with the same ids finds them settled and writes nothing.
    async fn repair_orphan_executing(&self, run: RunId, calls: &[CallId], now: EpochMs, emit: Emit) -> StoreResult<AbandonReport>;
    /// Console row versions (§9.5): turns and tool_calls rows of the run with change_seq > after, by change_seq.
    async fn rows_changed_since(&self, run: RunId, after_change_seq: u64, limit: u32) -> StoreResult<Vec<RunChange>>;
}

pub enum RunChange { Turn(TurnRecord), Call(CallRecord) }   // each carries its change_seq

pub enum CallInsert { Inserted { call: CallRecord, attempt_state: AttemptState }, Duplicate { call: CallRecord } }

pub enum CallTransition {
    Denied { source: DenySource, reason: Option<String>, text: String, stamp: Option<PolicyStamp>,
             receipt: bool },                          // in-turn MCP call, or a gate rule / fence (spec 12 §11.5 (f))
    Allowed { stamp: Option<PolicyStamp> },   // inline path: Some(re-check stamp); None keeps the current stamp
    Executing { consume_once: Vec<GrantId>, volume_taint: Option<VolumeTaint>,     // spec 07 §13.4, spec 06
                recheck: Option<PolicyStamp>,          // from approved: the exec:{id} re-check stamp (Proceed)
                basis: RecheckBasis },                 // inputs of the evaluation that allowed it (spec 07 §13.4 step 3)
    Done { result: Option<serde_json::Value>, artifact: Option<ArtifactId>, result_trust: TrustLevel,
           is_error: bool, taint_added: TaintSet, execution_ms: u64,
           receipt: bool },                   // also runs.taint; receipt: spec 12 §11.5 (f)
    Failed { kind: CallFailKind, result: Option<serde_json::Value>, text: Option<String>, execution_ms: Option<u64>,
             receipt: bool,                            // true sets receipt_required (spec 12 §11.5 (f)); false leaves it
             recheck: Option<PolicyStamp> },           // from approved: ReevalBlocked / BindingChanged re-check stamp;
                                                       // from allowed: ReevalBlocked after a refused Executing CAS
    Indeterminate,
}
pub struct PolicyStamp { pub verdict: VerdictKind, pub obligations: serde_json::Value,
                         pub determining_policy_ids: Vec<String>, pub policy_version_id: PolicyVersionId }
pub struct VolumeTaint { pub volume_name: String, pub bits: TaintSet }
/// Compare-and-retry basis of the claiming transaction (spec 07 §13.4 step 3, spec 12 §7.5 step 4, spec 16 §7.4).
/// Under the run lock the store compares it with the `runs` row (`taint`, `tainted_at_ms`, `cardinality` of
/// `trusted_origins` and `workspace_origins`; both sets only grow, so a length is a version) and checks that every
/// listed grant is still unrevoked and unexpired (`expires_at_ms IS NULL OR expires_at_ms > now`) and, for a once
/// grant, unconsumed. On any difference it writes nothing (no marker, no consumption, no `emit`) and returns
/// `StoreError::StaleState { entity: "recheck_basis", .. }`; spec 12 §7.5 then repeats its steps 1–4 (at most 3 times,
/// then `failed(reeval_blocked)` from `approved` or `allowed`: the inline row is already `allowed` when the
/// `Executing` CAS runs, so `denied(policy_recheck)` never follows this error).
pub struct RecheckBasis {
    pub run_taint: TaintSet,
    pub tainted_at_ms: Option<EpochMs>,
    pub trusted_origins_len: u32,
    pub workspace_origins_len: u32,
    pub discharged_grant_ids: Vec<GrantId>,   // every grant that discharged an obligation in that evaluation
}
// A stamp overwrites verdict, obligations, determining_policy_ids and policy_version_id; decided_at_ms keeps the
// first decision time. The re-check result is also the `evaluation` of the outcome's audit event (spec 08 §4.3).

#[async_trait::async_trait]
pub trait ApprovalStore: Send + Sync {
    /// Kinds tool | egress | budget. deadline = db_now + a.ttl (spec 07 §13.3). Tool: call must be `requested`;
    /// sets tool_calls.approval_id and the 'ask' policy stamp. Egress: an existing pending card for (run, origin)
    /// with `deadline_ms > db_now` gets egress_attempts + 1 and is returned as Existing; one with
    /// `deadline_ms <= db_now` is first settled `expired` (audit `approval.expired`, built by the store) and the new
    /// card is inserted and returned as Created. Budget: an existing pending budget approval of the run with the
    /// same `budget_threshold` is returned as Existing (replay of `turn:{n}`, spec 12 §4.2 step 2); a different
    /// threshold → AlreadyExists. `Existing` never applies `emit`. Run fence §7.1.
    async fn create_approval(&self, a: NewApproval, emit: Emit) -> StoreResult<Created<ApprovalRecord>>;
    /// Periodic reconciler (spec 12 §10.3): pending egress cards with `deadline_ms <= db_now` → `expired`
    /// (`close_reason = 'expired'`, audit `approval.expired` and outbox `approvals` per card, built by the store),
    /// at most `limit` cards, one transaction per run (run lock). Egress cards have no promise and no workflow step,
    /// so nothing else expires them. Returns the cards it settled.
    async fn expire_stale_egress_cards(&self, now: EpochMs, limit: u32) -> StoreResult<Vec<ApprovalRecord>>;
    /// requested → pending_approval and set_turn_paused(Approval) (attempt `starting` or `running` → `paused`, §7.2),
    /// one transaction.
    async fn park_call_for_approval(&self, call: CallId, approval: ApprovalId, now: EpochMs, emit: Emit) -> StoreResult<ParkOutcome>;
    /// Approvals and grants only; the ledger is moved later by settle_approval (or by the inline waiter).
    /// Writes `settled_at_ms = d.now` (the value in the §6.10 approval digest), never `db_now_ms()`; the deadline
    /// is compared with `db_now_ms()` separately; `decision`, `decided_by_actor_id` (= `d.actor`) and `decided_via`
    /// (= `d.via`) are written verbatim. An identical retry (same decision, actor and via) → `AlreadyApplied` with
    /// the first row's `settled_at_ms` and `control_mac` unchanged.
    async fn decide_approval(&self, d: DecideApproval, emit: Emit) -> StoreResult<DecideOutcome>;
    /// Step `approval_settle:{id}` (spec 12 §7.4 step 2): moves the ledger row from `pending_approval` according to
    /// the approval row. Runs no policy evaluation; the execution re-check happens later in `exec:{id}`.
    async fn settle_approval(&self, id: ApprovalId, s: Settlement, now: EpochMs, emit: Emit) -> StoreResult<SettleOutcome>;
    /// Step `exec:{id}` after the re-check returned `NeedsNewApproval` (spec 12 §5.2, §7.5): in one transaction
    /// inserts `next` (kind tool, same call and call_digest, state pending), CAS `approved → pending_approval` and sets
    /// `tool_calls.approval_id = next.approval_id`. The earlier approval row stays `approved`. Replay with the same
    /// `next.approval_id` returns `Existing` without applying `emit`.
    async fn reapprove_call(&self, call: CallId, next: NewApproval, recheck: PolicyStamp, now: EpochMs, emit: Emit)
        -> StoreResult<Created<ApprovalRecord>>;
    async fn approval(&self, ws: WorkspaceId, id: ApprovalId) -> StoreResult<ApprovalRecord>;
    async fn pending_approvals(&self, ws: WorkspaceId, page: PageReq) -> StoreResult<Page<ApprovalRecord>>;
    async fn approvals_for_run(&self, run: RunId) -> StoreResult<Vec<ApprovalRecord>>;
    async fn approvals_unresolved_promises(&self, limit: u32) -> StoreResult<Vec<ApprovalRecord>>;
    async fn mark_promise_resolved(&self, id: ApprovalId, now: EpochMs) -> StoreResult<()>;
    async fn attach_tribunal_advisory(&self, id: ApprovalId, advisory: serde_json::Value, now: EpochMs, emit: Emit) -> StoreResult<()>;
}

pub struct DecideApproval {
    pub workspace: WorkspaceId, pub approval: ApprovalId, pub expected_call_digest: Option<Sha256>,  // Some for kind tool
    pub decision: Decision,                 // brief §4: AllowOnce | AllowForRun | AlwaysAllowScoped | Deny{feedback}
    pub actor: ActorId,                     // must be the workspace's enabled owner actor, else Forbidden
    pub via: DecidedVia,
    pub now: EpochMs,                       // stored as approvals.settled_at_ms; = §6.10 digest field 11
    pub grants: Vec<daromadar_policy::Grant>,   // grants_for_decision (spec 07 §11.4); empty for Deny
    pub control_mac: Option<Sha256>,        // §6.10 approval-decision MAC from the runtime; Some iff Allow*
}
pub enum DecideOutcome { Applied { approval: ApprovalRecord, grants: Vec<GrantId> },
                         AlreadyApplied { approval: ApprovalRecord },   // identical retry: same receipt
                         Conflict { approval: ApprovalRecord },         // different decision already stored
                         Expired { approval: ApprovalRecord } }         // db_now >= deadline_ms; settled as expired
pub enum ParkOutcome { Parked { call: CallRecord, turn: TurnRecord }, AlreadyDecided { approval: ApprovalRecord } }
pub enum Settlement {                                 // no variant evaluates policy (spec 12 §7.4 step 2)
    Execute,                                           // approval approved → call pending_approval → approved
    OwnerRejected,                                     // approval rejected → call rejected(owner)
    Expire,                                            // approval pending and db_now >= deadline → expired (+ call)
    Cancel { reason_code: String },                    // approval pending → cancelled (+ call)
}
pub enum SettleOutcome { Settled { approval: ApprovalRecord, call: Option<CallRecord> },
                         DecidedFirst { approval: ApprovalRecord } }    // Expire lost to a decision committed in time

#[async_trait::async_trait]
pub trait ScheduleStore: Send + Sync {
    /// Dedupe (workspace, origin_call_digest) → Existing (spec 12 §15); live name with a different definition →
    /// AlreadyExists;
    /// stores taint_at_create / trusted_origins_at_create (§10.3), `NewSchedule.overlap` and `NewSchedule.end_at_ms`
    /// (cron only; both immutable and covered by the MAC, §6.10 fields 15–16) and `NewSchedule.control_mac: Sha256`
    /// (§6.10; required, not Option: the column is NOT NULL and spec 12 refuses to create a schedule while sealed).
    async fn create_schedule(&self, s: NewSchedule, emit: Emit) -> StoreResult<Created<ScheduleRecord>>;
    /// Sets `engine_registered_at_ms` and the engine link (§10.1): kind cron needs `zaamin_schedule` (the id
    /// `RunAdmin::schedule` returned) and no `zaamin_run`; kinds once / followup need `zaamin_run` and no
    /// `zaamin_schedule`; another shape → `Constraint`. A replay with the same ids is `Ok` and writes nothing; a
    /// different `zaamin_schedule` for an already-registered row → `Constraint` (set once, `schedules_guard`).
    async fn mark_schedule_registered(&self, id: ScheduleId, zaamin_run: Option<RunId>,
        zaamin_schedule: Option<zaamin_core::ScheduleId>, now: EpochMs) -> StoreResult<()>;
    async fn schedules_missing_registration(&self, older_than: EpochMs, limit: u32) -> StoreResult<Vec<ScheduleRecord>>;
    async fn schedule(&self, ws: WorkspaceId, id: ScheduleId) -> StoreResult<ScheduleRecord>;
    async fn list_schedules(&self, ws: WorkspaceId, include_cancelled: bool) -> StoreResult<Vec<ScheduleRecord>>;
    async fn set_schedule_enabled(&self, ws: WorkspaceId, id: ScheduleId, enabled: bool, now: EpochMs, emit: Emit) -> StoreResult<()>;
    async fn cancel_schedule(&self, ws: WorkspaceId, id: ScheduleId, by: ActorId, now: EpochMs, emit: Emit) -> StoreResult<ScheduleRecord>;
    /// Spec 12 §9.2 step `enqueue`: inserts the `schedule_ticks` row `(id, tick_ms, state = 'pending')`
    /// (`INSERT … ON CONFLICT DO NOTHING`); a row that already exists, pending or settled, is left unchanged and
    /// the call is `Ok` (replay). No decision, no audit, no `schedules` write. Unknown schedule → `NotFound`.
    async fn enqueue_tick(&self, id: ScheduleId, tick_ms: EpochMs, now: EpochMs) -> StoreResult<()>;
    /// Cron tick admission (§6.5, spec 12 §9.2 rules 1–6), one transaction: `schedules` row `FOR UPDATE`, then
    /// first match wins:
    /// 1. the `schedule_ticks` row for (id, tick_ms) is `started` / `skipped` → its recorded result (replay; also
    ///    an existing run with `client_request_id = "sched:<id>:<tick_ms>"` → `Started`); no row (no
    ///    `enqueue_tick` first) → `NotFound { entity: "schedule_tick" }`;
    /// 2. cancelled or disabled → `Skipped(SkippedDisabled)`;
    /// 3. `end_at_ms` set and `tick_ms >= end_at_ms` → `Skipped(SkippedExpired)`;
    /// 4. `overlap = 'skip'` and a non-terminal run of the schedule (`runs_schedule`) → `Skipped(SkippedOverlap)`;
    /// 5. `overlap = 'queue'`: more `pending` ticks of the schedule than `max_queued` (spec 12
    ///    `schedule.max_queued`, this tick counted) → `Skipped(SkippedQueueFull)`; else a non-terminal run of the
    ///    schedule, or a `pending` tick with a smaller `tick_ms` (FIFO by tick time) → `Wait`, nothing written
    ///    (the row stays `pending`, no `schedules` update, no audit);
    /// 6. otherwise (`'allow'`, or the conditions above passed) admit: `create_run(run)` in this transaction
    ///    (taint inheritance §10.3), tick row `started` with the run id → `Started`.
    /// Every terminal decision (`Started`, `Skipped`) settles the tick row (`pending` → `started` / `skipped`) and
    /// applies the `record_tick` bookkeeping in the same transaction: `last_tick_ms` / `last_tick_outcome` (and
    /// `last_fired_at_ms` / `last_run_id` when started), same no-op rule as `record_tick`; it appends its audit
    /// from `emit`. A pending tick whose schedule was cancelled, or whose `tick_ms` reached `end_at_ms`, while it
    /// waited is settled by its next call under rules 2–3. `run.schedule_id` must be `id` and
    /// `run.client_request_id` `"sched:<id>:<tick_ms>"` (else `Constraint`).
    async fn admit_tick(&self, id: ScheduleId, tick_ms: EpochMs, run: NewRun, max_queued: u32, now: EpochMs, emit: Emit) -> StoreResult<TickAdmission>;
    /// The `schedules` bookkeeping alone, idempotent per (schedule, tick_ms), for outcomes decided outside
    /// `admit_tick` (`failed`); `admit_tick` applies the same bookkeeping inside its own transaction.
    async fn record_tick(&self, id: ScheduleId, tick_ms: EpochMs, outcome: TickOutcome, run: Option<RunId>, now: EpochMs) -> StoreResult<()>;
}
pub enum TickAdmission { Started(RunId), Skipped(TickSkip), Wait }
/// `schedule_ticks.skip_reason` and the matching `schedules.last_tick_outcome` values one to one.
pub enum TickSkip { SkippedOverlap, SkippedDisabled, SkippedExpired, SkippedQueueFull }

#[async_trait::async_trait]
pub trait SkillStore: Send + Sync {
    async fn upsert_skill(&self, s: SkillUpsert, emit: Emit) -> StoreResult<Created<SkillRecord>>;   // key (ws, name, version); same digest → Existing
    /// `mac` = the §6.10 skill MAC over the row as it will be after this update (computed by the runtime).
    async fn approve_skill(&self, ws: WorkspaceId, id: SkillId, by: ActorId, mac: Sha256, now: EpochMs, emit: Emit) -> StoreResult<SkillRecord>;
    /// emit = `skill.enabled_changed` (spec 08 §4.9), for disable (`skills remove`) and re-enable alike.
    async fn set_skill_enabled(&self, ws: WorkspaceId, id: SkillId, enabled: bool, mac: Sha256, now: EpochMs, emit: Emit) -> StoreResult<SkillRecord>;
    async fn skill(&self, ws: WorkspaceId, id: SkillId) -> StoreResult<SkillRecord>;
    async fn skill_by_name(&self, ws: WorkspaceId, name: &str, version: Option<&str>) -> StoreResult<Option<SkillRecord>>;
    async fn skill_by_digest(&self, ws: WorkspaceId, digest: &Sha256) -> StoreResult<Option<SkillRecord>>;
    async fn list_skills(&self, ws: WorkspaceId) -> StoreResult<Vec<SkillRecord>>;
}

/// Row-level artifact records; spec 16's tool-facing `daromadar_tools::ArtifactStore` is adapted over this by the daemon.
#[async_trait::async_trait]
pub trait ArtifactRecordStore: Send + Sync {
    async fn insert_artifact(&self, a: NewArtifact, emit: Emit) -> StoreResult<ArtifactRecord>;
    async fn artifact(&self, ws: WorkspaceId, id: ArtifactId) -> StoreResult<ArtifactRecord>;
    async fn artifacts_for_run(&self, run: RunId) -> StoreResult<Vec<ArtifactRecord>>;
    /// Newest row of `source_call_id` (index `artifacts_call`) and `label` with `deleted_at_ms` NULL and `expires_at_ms`
    /// NULL or > `now`; the latest `created_at_ms`, then `artifact_id`, wins. Serves spec 16's `find_by_call`.
    async fn artifact_for_call(&self, ws: WorkspaceId, call: CallId, label: &str, now: EpochMs) -> StoreResult<Option<ArtifactRecord>>;
    async fn expired_artifacts(&self, now: EpochMs, limit: u32) -> StoreResult<Vec<ArtifactRecord>>;
    async fn mark_artifact_deleted(&self, id: ArtifactId, now: EpochMs) -> StoreResult<()>;
    async fn sha256_referenced(&self, sha: &Sha256) -> StoreResult<bool>;   // any live row besides deleted ones
}

#[async_trait::async_trait]
pub trait NotificationStore: Send + Sync {
    /// Dedupe `source_call_id`. Kind `memory_review`: one per run (`notifications_one_memory_review`); an existing row
    /// is returned as `Existing` after `read_state = 'unread', read_at_ms = NULL` (§6.5).
    async fn insert_notification(&self, n: NewNotification) -> StoreResult<Created<NotificationRecord>>;
    /// ask_user (spec 12 §8): notification kind 'question' (trust from runs.taint, deadline = db_now + ttl),
    /// messages kind 'question', set_turn_paused(UserQuestion) (attempt `starting` or `running` → `paused`, §7.2) and
    /// the source call `executing → done` with `q.result` (a StoredResult; no taint, no receipt), one transaction;
    /// `q.id` is the notification_id. Under the run lock: a question with this source_call_id → `Existing`; else any
    /// question of the call's `(run_id, turn_no)` → `TurnHasQuestion`, nothing written. A source call with
    /// `executing_from = 'approved'`: no `turns` write, and the receipt is owed. So a question is stored iff its call
    /// is `done`.
    async fn record_question(&self, q: NewQuestion, emit: Emit) -> StoreResult<QuestionInsert>;
    /// The question whose source call has this `(run_id, turn_no)`, whatever its state (spec 12 §9.1 `question:{n}`).
    async fn question_of_turn(&self, run: RunId, turn_no: u32) -> StoreResult<Option<NotificationRecord>>;
    async fn list_notifications(&self, ws: WorkspaceId, actor: ActorId, f: NotificationFilter, page: PageReq) -> StoreResult<Page<NotificationRecord>>;
    async fn mark_notifications(&self, ws: WorkspaceId, actor: ActorId, ids: Vec<NotificationId>, state: ReadState, now: EpochMs) -> StoreResult<u32>;
    /// Owner actor only; open and db_now < deadline and the run not terminal; inserts messages kind 'answer'.
    /// A terminal run → `Closed` (nothing written, no `emit`), even if the question is still open.
    async fn answer_question(&self, a: AnswerQuestion, emit: Emit) -> StoreResult<AnswerOutcome>;
    /// open → expired (spec 12 `answer_settle:{q}`, emit `question.expired { notification_id, call_id, deadline_ms }`)
    /// or open → cancelled (emit `question.cancelled { notification_id, call_id, reason_code }`); spec 08 §4.3.
    /// Already in the target state → idempotent replay, no `emit`.
    async fn settle_question(&self, id: NotificationId, s: QuestionSettlement, now: EpochMs, emit: Emit) -> StoreResult<NotificationRecord>;
    async fn open_questions(&self, ws: WorkspaceId) -> StoreResult<Vec<NotificationRecord>>;
    async fn questions_unresolved_promises(&self, limit: u32) -> StoreResult<Vec<NotificationRecord>>;
    async fn mark_question_promise_resolved(&self, id: NotificationId, now: EpochMs) -> StoreResult<()>;
}
pub enum QuestionInsert { Created(NotificationRecord), Existing(NotificationRecord), TurnHasQuestion(NotificationId) }
/// `Closed.state`: the question's `response_state` when it is no longer open, else the run's terminal status.
pub enum AnswerOutcome { Answered { message: MessageRef }, AlreadyAnswered { message: MessageRef }, Closed { state: String } }
pub enum QuestionSettlement { Expired, Cancelled }

#[async_trait::async_trait]
pub trait VolumeTrustStore: Send + Sync {
    async fn volume_trust(&self, ws: WorkspaceId, volume: &str) -> StoreResult<Option<VolumeTrustRecord>>;
    // No separate "add taint" method: volume taint is written by transition_call(Executing { volume_taint }) and
    // record_workspace_connection, in the transaction of the effect they guard (spec 06 §12.2).
    /// Owner clear (resolution B9): taint → 0, marked_trusted_*; `by` must be the enabled owner (else Forbidden);
    /// emit carries `sandbox.volume_marked_trusted`. NotFound when no record exists.
    async fn mark_volume_trusted(&self, ws: WorkspaceId, volume: &str, by: ActorId, now: EpochMs, emit: Emit)
        -> StoreResult<VolumeTrustRecord>;
    async fn forget_volume(&self, ws: WorkspaceId, volume: &str, now: EpochMs, emit: Emit) -> StoreResult<()>;
}

#[async_trait::async_trait]
pub trait MaintenanceStore: Send + Sync {                                 // from M2 ("By milestone" below)
    async fn db_now_ms(&self) -> StoreResult<EpochMs>;                      // store clock (§2)
    async fn schema_status(&self) -> StoreResult<Vec<SchemaStatusRow>>;
}

#[async_trait::async_trait]
pub trait HousekeepingStore: Send + Sync {                               // from M4, method by method ("By milestone")
    async fn gc(&self, policy: RetentionPolicy, now: EpochMs) -> StoreResult<GcReport>;
    async fn consistency_report(&self, ws: WorkspaceId) -> StoreResult<ConsistencyReport>;
    /// Leak purge (spec 08 §9.2): for each `RedactRow`, under the run lock of its run, read the string at
    /// (`column`, `json_path`), compare its SHA-256 with `content_sha256` (CAS), replace each byte range with
    /// "[purged]" (ranges applied from the end, so earlier offsets stay valid), set `redacted_at_ms` (and
    /// `redaction_reason` where the table has it) and `redaction_no + 1`. A CAS mismatch, a missing path or a range
    /// outside the string skips that row and lists it in `stale`; the scan is re-run for it. One transaction per row
    /// batch, with audit. The rows hold offsets only (tijori `LeakMatch { start, end, .. }`, spec 04), never values,
    /// so the purge needs neither the matcher nor the secret after the scan.
    async fn redact_matches(&self, scan_id: uuid::Uuid, rows: Vec<RedactRow>, now: EpochMs, emit: Emit) -> StoreResult<RedactReport>;
    /// Host-root rotation (§6.10): rows of `table` ordered by id, keyset after `after`; approvals only with an
    /// Allow* decision. No MAC check here; the daemon verifies under the previous key.
    async fn control_rows(&self, table: ControlTable, after: Option<uuid::Uuid>, limit: u32)
        -> StoreResult<Vec<ControlRow>>;
    /// Host-root rotation (§6.10): one transaction per table; `control_mac` old → new for each listed row (CAS on
    /// `old_mac`, any miss → `StaleState { entity: "control_mac" }`, nothing written); emit carries
    /// `control.mac_rekeyed { table, rows }` (scope `sys`, every workspace chain). The only method that changes an existing MAC (as `ControlStore::remac_rows`).
    async fn remac_rows(&self, table: ControlTable, rows: Vec<RemacRow>, emit: Emit) -> StoreResult<u64>;
}
pub struct RedactRow {
    pub table: RedactTable,                 // Messages | ToolCalls | Notifications
    pub key: RowKey,
    pub column: RedactColumn,               // Content (messages) | Args | Result (tool_calls) | Body (notifications)
    pub json_path: Option<Vec<PathSeg>>,    // path to a JSON string inside a jsonb column; None for text `body`
    pub ranges: Vec<(u32, u32)>,            // [start, end) byte offsets in that string, sorted, non-overlapping
    pub content_sha256: Sha256,             // SHA-256 of the UTF-8 string the ranges index into, as scanned
}
pub enum RedactTable { Messages, ToolCalls, Notifications }
pub enum RedactColumn { Content, Args, Result, Body }
pub enum PathSeg { Key(String), Index(u32) }
pub enum RowKey { Message { run: RunId, seq: u64 }, Call(CallId), Notification(NotificationId) }
pub struct RedactReport { pub redacted: u64, pub stale: Vec<RowKey> }
pub struct ControlRow { pub id: uuid::Uuid, pub row_digest: Sha256, pub control_mac: Option<Sha256> }
pub struct RemacRow { pub id: uuid::Uuid, pub old_mac: Sha256, pub new_mac: Sha256 }

pub trait ControlStore: TenancyStore + RunStore + TurnStore + TranscriptStore + LedgerStore + ApprovalStore
    + ScheduleStore + SkillStore + ArtifactRecordStore + NotificationStore + VolumeTrustStore + MaintenanceStore
    + HousekeepingStore
    + daromadar_policy::GrantStore + daromadar_policy::BudgetStore + daromadar_policy::PolicyVersionStore {}
impl<T> ControlStore for T where T: TenancyStore + RunStore + TurnStore + TranscriptStore + LedgerStore + ApprovalStore
    + ScheduleStore + SkillStore + ArtifactRecordStore + NotificationStore + VolumeTrustStore + MaintenanceStore
    + HousekeepingStore
    + daromadar_policy::GrantStore + daromadar_policy::BudgetStore + daromadar_policy::PolicyVersionStore {}
```

By milestone (spec 11 §3.4; owner decision 10, "Accept the bundle (Recommended)", whose item says that the blanket
`ControlStore` grows by milestone). The block above is the v1 trait. At M2 the blanket is:

```rust
pub trait ControlStore: TenancyStore + RunStore + TurnStore + TranscriptStore + LedgerStore + ApprovalStore
    + ArtifactRecordStore + NotificationStore + MaintenanceStore
    + daromadar_policy::GrantStore + daromadar_policy::BudgetStore + daromadar_policy::PolicyVersionStore {}
```

with the same blanket `impl`, and `MaintenanceStore` holds only `db_now_ms` and `schema_status`. Each later trait
joins the blanket in the worktree that builds its feature, together with its contract cases, its PostgreSQL and mem
implementations and the macro change, in one branch (spec 11 §4 W5):
- `ScheduleStore` with `m4-vault-wiring` (schedules), `SkillStore` with `m4-runtime` (skills), `VolumeTrustStore`
  with `m5-sandbox` (project volumes).
- `HousekeepingStore`, the second maintenance trait, at M4. It joins the blanket with the first worktree that builds
  one of its methods, and each further method is added by its own worktree in the same way: `control_rows` and
  `remac_rows` with `m4-policy`, which runs the re-MAC cases (§6.10, spec 07 §9.5; `vault rekey
  --rotate-host-root` calls them from `m4-vault-wiring`); `redact_matches` with `m4-telemetry`, which builds the leak
  purge (spec 08 §9.2); `gc` with the retention GC (§11; spec 11 §3.4 "Placed later": M4).
- `consistency_report` has no caller in any spec yet, and `ConsistencyReport` has no fields. It joins
  `HousekeepingStore` with the retention GC; that worktree gives it a caller, its fields and a contract case, or
  removes it from this section if nothing needs it.
- Methods and approval kinds of a trait that M2 already has join it the same way when a later worktree builds their
  feature, so M2 builds no store path that no M2 case tests: `ApprovalStore::expire_stale_egress_cards`, the egress
  kind of `create_approval` (with its run fence, §7.1), the close of pending egress cards in `set_run_status` and
  `RunStore::record_workspace_connection` (§10.5) with `m5-egress`; the budget kind of `create_approval` with
  `m4-policy` (budget approvals, spec 07 §12.2). Until then `NewApproval` has only the tool form, and the periodic
  reconciler does not run the egress expiry (spec 12 §10.3). The migrations hold all three approval kinds from M2,
  so no DDL changes later; the contract cases of these methods and kinds run with the same worktrees (Tests,
  placement; spec 11 §3.4 "Placed later").

Until `gc` exists, retention deletes nothing, so every row of §11 is kept.

`MemControlStore` (in `daromadar-runtime`, one `std::sync::Mutex<State>`, never held across `.await`) implements every
trait (including the three spec 07 supertraits, delegating to spec 07's mem semantics) with the same transition
tables, the same dedupe keys and the same `Emit` atomicity, uses its injected `Clock` as the store clock, and keeps its
audit chain through `daromadar_audit::MemAuditLog` so chain hashes match the PG implementation byte for byte. It is
built with the `MemProviderStateStore` (spec 05 §3.3) that its `abandon_turn` writes to, under the same lock.
`MemControlStore` and the other mem impls are always compiled, with no feature, because other crates' fast tests use them.
Test helpers are compiled only under `#[cfg(any(test, feature = "test-util"))]` (spec 00 §3.4):
`assert_control_store_contract!` and its case files, and `MemControlStore::force_call_state`, which sets a call's
`state` without the §7.1 checks and exists only for dispatcher tests that need a row in a given state.

Vendor session (spec 12 §13, owner decision B16). `runs.vendor_session` is the canonical JSON of spec 05's
`VendorSessionRef` (including its usage snapshot) and has exactly one writer: `end_turn`, from
`AttemptEnd.run_vendor_session`, under the run lock. There is no `RunStore::set_vendor_session` (and none in
`MemControlStore`). `turns.vendor_session_id` is the attempt's own `AttemptEnd.vendor_session.vendor_session_id`.
P-CL-05 (spec 05 §17) compared `result.modelUsage[*]` token counts and `total_cost_usd` between a `claude -p` turn and
its `--resume`: confirmed on 2.1.332 (2026-11-30), both are cumulative across processes, so the stored usage snapshot
is differenced against the next turn for the token fields too (spec 05 §9.2 rule 2; fixture
`claude_resume_cumulative_usage.jsonl`).

MCP token verification (resolution A2): the per-attempt token (spec 16 format `dmcp_` + base64url of 32 bytes from
`Entropy`, TTL per spec 16) is minted by the runtime and passed to `begin_turn`; only its SHA-256 is stored. The MCP
perimeter verifies through `daromadar_types::dispatch::TurnCredentials` (spec 16 §4.2), which the runtime implements
over `turn_by_mcp_token` with an in-memory registry keyed by hash. A stop closes the attempt's gate in memory first
(spec 12 §4.3), and a closed entry answers "no such token" without reading the store; it is removed when `end_turn`,
`abandon_turn` or `revoke_turn_token` committed and `execute_turn` returned. The token is valid from `begin_turn` (state `starting`) until the gate
closes, the attempt ends or the token is revoked. It authenticates the client from the start; whether a `tools/call`
is admitted is the gate's decision (spec 12 §6.2 step 1), so there is no activation step in the store. A revoked or
ended attempt's token fails the lookup in every process, including after a daemon restart.

## 13. Method → tables → transaction

Every row below is ONE transaction. "run lock" = `SELECT 1 FROM daromadar.runs WHERE run_id = $1 FOR NO KEY UPDATE`.
Every method with an `emit` argument also appends its audit events (chain lock last), inserts its outbox rows and
notifications in the same transaction. Event types come from spec 08 §4. Every insert or update of a `turns` or
`tool_calls` row takes a new `change_seq` from `runs.last_change_seq` (§9.2). `control_mac` columns are written
only as §6.10 says (grants and policy versions by the store with `ControlMacKey`; approval decisions, schedules and
skill approval / enablement from the caller's input).

| method | reads | writes | locks / notes |
|---|---|---|---|
| `bootstrap_workspace` | — | workspaces, actors (owner + daemon), console_credentials only when the input carries one (`auth_mac` from the input, §6.11), audit_chains (genesis, `audit.chain_created` seq 1) | slug UNIQUE → `AlreadyExists` |
| `record_login_attempt` | console_credentials | console_credentials (`failed_attempts`, `locked_until_ms`; not MAC'd) | row `FOR UPDATE` |
| `update_password` | console_credentials | console_credentials (`phc`, `updated_at_ms`, `auth_mac` from the caller, one update) | row `FOR UPDATE` |
| `create_session` / `revoke_session` / `mark_session_reauth` | — | console_sessions (`create_session`: `auth_mac` from the input; `mark_session_reauth`: `reauth_at_ms` and the caller's new `auth_mac` together; revoke: `revoked_at_ms` only) | |
| `session_by_token_hash` / `api_token_by_hash` / `credential_by_login` | the table ⋈ actors (`role`) | — | session filter `revoked_at_ms IS NULL AND expires_at_ms > now AND idle_expires_at_ms > now`; token filter not revoked, not expired; each returns the stored `auth_mac` and the joined `role` verbatim for the daemon's `AuthStore` to verify (§6.11) |
| `create_api_token` / `revoke_api_token` | — | api_tokens (`create`: `auth_mac` from the input) | one live `local_cli` per workspace (partial unique) |
| `touch_api_token` | — | api_tokens (`last_used_at_ms` only; not MAC'd) | `WHERE token_id = $1 AND revoked_at_ms IS NULL`; zero rows → `Ok`, nothing written |
| `PolicyVersionStore::record_and_activate` (spec 07) | policy_versions by `policy_hash` | policy_versions (old `active=false, deactivated_at_ms`; new or existing row `active=true, activated_at_ms`; a new row's `control_mac` from `ControlMacKey`, NULL only for the built-in bundle) | advisory lock; `version_no = max + 1` for a new hash; sealed and not built-in → `KeyUnavailable` (spec 07 §9.5) |
| `create_run` | runs (dedupe), parent run, schedule | runs (taint inheritance §10.3), messages (seq 1..n), runs.last_message_seq | run lock on the parent (if any); duplicate → `Existing` without applying `emit` |
| `mark_engine_started` | — | runs.engine_started_at_ms | no-op if set |
| `runs_missing_engine_start` | runs (`runs_engine_todo`, `AND cancel_requested_at_ms IS NULL`) | — | no lock |
| `runs_cancel_undelivered` | runs (`runs_cancel_todo`) | — | no lock |
| `mark_engine_cancelled` | — | runs.engine_cancelled_at_ms | after zaamin `cancel_run` returned; no-op if set |
| `set_run_status` | runs; approvals (pending egress cards of the run) when `to` is completed / failed; approvals (pending, every kind), tool_calls (`pending_approval`, `approved`) and notifications (open questions) of the run when `to` is failed | runs (status, `wait_key` / `wait_deadline_ms` = `c.wait` or both NULL, fail_kind, blocked_reason, status_detail, started/finished, updated); for `to` ∈ completed / failed (spec 12 §3.2 `finish:{n}`): every pending egress card of the run, and for failed every pending approval of any kind → `cancelled` (`close_reason = 'run_finished'`, audit `approval.cancelled { reason_code: run_finished }` built by the store per row, spec 08 §4.4); for failed also tool_calls `pending_approval` / `approved` → `cancelled` (`tool_call.cancelled`; `executing` untouched), `open` questions → `cancelled` (`responded_at_ms = now`, `question.cancelled { reason_code: run_finished }`), `promise_resolved_at_ms = now` on every approval with a promise and question of the run not yet resolved; outbox `approvals`, `tool_calls` | run lock; CAS on `from`; `wait` must be `Some` iff `to` is a waiting status (else `Constraint`, nothing written); a waiting status may be rewritten to itself with a different `wait` (the next approval of a queue, spec 12 §9.1); identical `to` + `wait` + detail → idempotent replay, no `emit`; NOTIFY run |
| `add_run_taint` | runs | runs (`taint = taint \| $bits`, `tainted_at_ms` if first) | run lock |
| `set_current_provider` | runs | runs | run lock (`runs.vendor_session` has no setter of its own: `end_turn` writes it) |
| `record_workspace_connection` | runs, sandbox_volumes | runs (`workspace_origins` if taint was empty, `taint \|= FILE_FROM_NETWORK`, `tainted_at_ms`), sandbox_volumes (insert or `taint \|= FILE_FROM_NETWORK`) | run lock; §10.5 |
| `request_cancel` | runs, approvals, tool_calls, notifications (questions of the run) `FOR UPDATE` | runs (cancel_requested_at_ms, status cancelled), approvals (pending → cancelled; `promise_resolved_at_ms = now` on every row of the run with a `promise_name` and no resolution yet), tool_calls (§7.1 cancel edges; `allowed` → `failed(interrupted)` with `tool_call.failed`; receipts owed), notifications (`open` questions → `cancelled`, `responded_at_ms = now`; `promise_resolved_at_ms = now` on every question of the run not yet resolved), audit `question.cancelled { reason_code: run_cancelled }` per question | run lock; zaamin `cancel_run` is called by the runtime after commit, then `mark_engine_cancelled` (the cancel reconciler retries both, §10.2); budget reservations follow spec 07 |
| `begin_turn` | runs, turns | turns (`starting`, attempt = max + 1, token hash + expiry from `db_now_ms()`), runs.current_provider_id | run lock; `cancel_requested_at_ms` set or terminal status → `StoreError::Closed`, nothing written |
| `turn_by_mcp_token` | turns ⋈ runs | — | §8 SQL; no lock |
| `mark_turn_running` | turns | turns (`starting` → `running`, `provider_pid`, `running_at_ms`); on a `paused` attempt only `provider_pid` and `running_at_ms` (state stays `paused`) | run lock; `finished` / `abandoned` → no-op returning the record |
| `set_turn_paused` | turns | turns (`starting` or `running` → `paused`, `pause_reason` if unset, `paused_at_ms`) | run lock; first reason wins; idempotent |
| `revoke_turn_token` | turns | turns.mcp_token_revoked_at_ms (also without a token hash), `stop_violation`, `stop_refusal` | run lock; idempotent; the flags are ORed, so a second call may add one; `finished` / `abandoned` → nothing written |
| `end_turn` | turns, runs, tool_calls | turns (`finished`, outcome, usage, timings, vendor_session_id, end_kind, `step_result`, token revoked; `step_result` absent for an outcome other than `not_started` → `Constraint`), runs (`vendor_session` = canonical JSON of `run_vendor_session`, NULL when None, for every outcome except `not_started`; `turns_used` + 1 when the outcome is not `not_started`, nor `interrupted` with `prompt_sent = false`, and `NOT EXISTS (SELECT 1 FROM daromadar.turns WHERE run_id = $run AND turn_no = $n AND turn_id <> $turn AND state = 'finished' AND outcome <> 'not_started')`, so each turn_no counts once however many attempts crashed; `usage_incomplete`), tool_calls (receipts of the turn's calls owed, rule (d) by `outcome` or `end_kind`, else cleared for `delivered`; `receipt_turn_no = NULL` where it is this turn_no and the outcome is a failed one), outbox `llm_turns` | run lock (the `NOT EXISTS` runs under it; `MemControlStore` applies the same rule); attempt already `finished` → returns the stored record unchanged, including its `step_result`, writes nothing; input `AttemptEnd` (§12); `NotStarted` only from `starting`: `usage_source = 'unavailable'`, runs counters and `runs.vendor_session` unchanged, no `llm_turns` row |
| `abandon_turn` | turns, tool_calls, approvals | turns (`abandoned`, token revoked), tool_calls (§7.1 recovery edges; receipts owed for every terminal call of the attempt, a `done` in-turn `ask_user` excepted; with a stop fact `receipt_turn_no = NULL` as in `end_turn`), approvals (pending of `requested` calls → cancelled), notifications (`call_indeterminate`), outbox `tool_calls`; with `stop_violation` set also provider_status (the `provider` row → `uncertified`; one that already is so with `lockdown_violation` only moves `observed_at_ms` to `now`), notifications (`provider_lockdown_failed`), audit `provider.lockdown_violation` and, on a state change, `provider.status_changed`, the spec 05 §10.3 outbox row and NOTIFY provider (the locked-row code of `ProviderStateStore::apply`) | run lock, then §9.1 order (`provider_status` last, all chains in ascending order); an attempt that is already `abandoned` or `finished` → nothing written |
| `append_messages` | runs | runs.last_message_seq, messages | run lock gives gapless seq; NOTIFY message |
| `put_turn_input` | messages (unique turn_input) | messages (`turn_input`), tool_calls.receipt_turn_no | run lock; conflict → `Existing`, receipts untouched, but after a `not_started` newest attempt the row's own receipts are marked again (§12) |
| `put_summary` | messages (unique summary) | messages (`summary`) | run lock; conflict → `Existing` |
| `insert_call` | runs, turns, tool_calls (dedupe) | turns.last_call_seq, tool_calls (`requested`, `taint_at_request = runs.taint`) | run lock; run fence (§7.1); attempt finished, abandoned or revoked → `StaleState { entity: "attempt_ended" }`, checked before the dedupe; returns the attempt state; duplicate → the existing row, nothing written |
| `call_by_vendor_id` | tool_calls (`tool_calls_vendor_dedupe`) | — | no lock |
| `transition_call` | tool_calls; `Executing`: runs (`RecheckBasis` columns) and the basis grants | tool_calls; `Executing` also `executing_from` and grants (`consume_once`) and sandbox_volumes (insert or `taint \|= bits` for `volume_taint`, spec 06 §12.2); `Done` also runs (`taint`); `Denied` / `Done` / `Failed` with `receipt` also `receipt_required = true`; outbox `tool_calls` on terminal states | run lock; CAS on `from`; validated against §7.1; `Allowed` and `Executing` targets: the `runs` row must be non-terminal with `cancel_requested_at_ms IS NULL`, otherwise `StaleState { entity: "run_cancelled" }`; for a call whose transition carries an in-turn binding (`Allowed`, `Executing` from `allowed`), the `turns` row must be the run's newest attempt, in `starting\|running\|paused`, with `mcp_token_revoked_at_ms IS NULL`, otherwise `StaleState { entity: "attempt_ended" }`; both checks run under the run lock before the basis comparison, and nothing is written on failure; `Executing`: basis compared next (`StaleState { entity: "recheck_basis" }`, nothing written); an `Effect` marker whose audit append detects a chain head mismatch is not committed (§9.1, `StaleState { entity: "audit_chain" }`) |
| `annotate_call` | tool_calls | tool_calls (owner_annotation, receipt owed again) | run lock; owner actor only |
| `orphan_executing_calls` | tool_calls (`tool_calls_open`, state `executing`) ⋈ runs ⋈ turns: run terminal, or `executing_from = 'allowed'` and turn finished / abandoned | — | no lock |
| `repair_orphan_executing` | runs, turns, the listed `calls` `FOR UPDATE` | tool_calls (only the listed `calls` still in `executing`: executing → indeterminate / failed(interrupted_idempotent) / failed(interrupted) by class, receipts owed), notifications (`call_indeterminate` per effect row), outbox `tool_calls` | run lock; each listed `executing` call must qualify as in `orphan_executing_calls`, else `StaleState { entity: "orphan_call" }` and nothing written; a listed id no longer `executing` is skipped (its `emit` entries are not applied); unlisted rows untouched; idempotent (a second call with the same ids writes nothing); the runtime lists only calls with no `InflightCalls` entry (spec 12 §10.3) |
| `create_approval` | tool_calls (`requested`) for kind tool; approvals (pending egress card for (run, origin) / pending budget approval of the run) `FOR UPDATE` | approvals (`pending`, deadline = db_now + ttl), tool_calls (approval_id, verdict `ask`, obligations, policy stamp, `decided_at_ms`; state stays `requested`), notifications (`approval_requested`), outbox `approvals`; egress with a stale card: that card → `expired` (`close_reason = 'expired'`, audit `approval.expired`) before the insert | run lock; run fence (§7.1); tool: partial unique → `AlreadyExists`; egress: live card (`deadline_ms > db_now_ms()`) → `Existing` with `egress_attempts + 1`, stale card → expired, new card `Created`; budget: pending row with the same `budget_threshold` → `Existing` (other threshold → `AlreadyExists`); `Existing` applies no `emit` |
| `expire_stale_egress_cards` | approvals (`approvals_egress_deadline`, `deadline_ms <= db_now_ms()`, no lock), then per run the cards again `FOR UPDATE` | approvals (`expired`, `close_reason = 'expired'`, `settled_at_ms`), audit `approval.expired`, outbox `approvals` per card | one transaction per run: run lock first (§9.1 order), re-check `pending` and the deadline, skip cards settled meanwhile; called by spec 12 §10.3's periodic reconciler |
| `park_call_for_approval` | approvals `FOR UPDATE` | tool_calls → `pending_approval`, turns `starting` / `running` → `paused` (`pause_reason` first wins) | run lock; settled approval → `AlreadyDecided`, nothing written |
| `decide_approval` | approvals `FOR UPDATE` | approvals first (approved / rejected: `settled_at_ms = DecideApproval.now`, the value in the §6.10 digest, never `db_now_ms()`; `decided_via` and `decided_by_actor_id` from the input verbatim; `DecideApproval.control_mac` stored for Allow*; expired on a late decision), then grants (one per obligation, spec 07 §11.3; `source_approval_id` = this approval; `control_mac` from `ControlMacKey`, sealed → `KeyUnavailable` and nothing written), outbox `approvals` | run lock; owner check (`Forbidden`); run fence for Allow* (§7.1, `Closed`); digest check; `db_now_ms() >= deadline_ms` → settle `expired`; never touches tool_calls; NOTIFY approval |
| `settle_approval` | approvals `FOR UPDATE`, tool_calls | approvals (Expire / Cancel), tool_calls (pending_approval → approved / rejected(owner) / expired / cancelled; receipts owed for the closed ones), outbox `approvals`, `tool_calls` | run lock; no policy evaluation; Expire compares with `db_now_ms()`; idempotent |
| `reapprove_call` | tool_calls (`approved`), approvals | approvals (new `pending` row, deadline = db_now + ttl), tool_calls (approved → pending_approval, `approval_id` = new, re-check stamp), notifications (`approval_requested`), outbox `approvals`, `tool_calls` | run lock; run fence (§7.1); CAS on `approved`; replay with the same approval id → `Existing` |
| `mark_promise_resolved` | — | approvals.promise_resolved_at_ms | reconciler re-resolves rows of `approvals_unresolved_promises` (zaamin resolve is first-write-wins, brief §6.3) and marks a row resolved also when zaamin answers `RunTerminal` / `RunNotFound` (spec 12 §10.3); same for `mark_question_promise_resolved` |
| `GrantStore::candidates` / `consume_once` / `revoke` (spec 07) | grants | grants (`uses_remaining`, `last_used_at_ms`, `consumed_by_call_id`; revoked_*) | §8 SQL; `consume_once` also requires `once_call_id = $call` for every listed grant (`uses_remaining = 1 AND once_call_id = $call`), all-or-nothing: one grant made for another call → nothing written, `ConsumeError`; revoke: row `FOR UPDATE` |
| `BudgetStore::try_reserve` (spec 07) | runs, budget_reservations | budget_reservations (`open`) | run lock; idempotent on `reservation_id` |
| `BudgetStore::reconcile` / `release` / `settle_orphans` | budget_reservations, runs | budget_reservations (closed state), runs (`tokens_used += charged`, `consecutive_unknown_usage` +1 or reset) | run lock; `settle_orphans(scope)`: `Attempt` → the open row with that `turn_id`; `Aux` → open rows with that `(run_id, aux_key)` and id not in `live`; `AllOpen` → every open row (startup only); each → `charged_unknown` (charged = reserved); run lock on each affected run, taken in `run_id` order |
| `BudgetStore::record_tool_outcome` / `reset_error_breaker` | runs | runs.consecutive_tool_errors | run lock |
| `ProviderStateStore::apply` / `save_profile` (spec 05) | provider_status / provider_profiles | `INSERT … ON CONFLICT DO UPDATE` of the whole row (callers read it with `load_profile` first, spec 05 §14.5); audit `provider.status_changed` (`apply`, on a state change) and, when `save_profile` changes the three terms columns, `provider.terms_acknowledged` in the same transaction (§6.2); outbox | NOTIFY provider on state change |
| `ProviderStateStore::certify` (spec 05 §3.3, §4.10) | provider_profiles, provider_status (the provider's rows, locked as in `apply`) | provider_profiles (the whole row, as `save_profile`: certified pair, `certified_at_ms`, `init_baseline`, self-test columns), provider_status (spec 05 §10.3's self-test pass, as `apply`), audit `provider.version_certified` from the caller's fact (its `owner_accepted`, `actor_id` and `via` are in no column), `provider.status_changed` on a state change and what `save_profile` appends; outbox | ONE transaction in §9.1 order (`provider_profiles`, `provider_status`, the `sys` chain last); all or nothing: a CHECK failure, a fact that is not the row's `VersionCertified` or a failed append writes no row, no status change and no event; NOTIFY provider on state change |
| `create_schedule` | schedules (dedupe `origin_call_digest`), creating run | schedules (`overlap`, `end_at_ms`, `NewSchedule.control_mac`) | run lock on the creating run; live-name partial unique → `AlreadyExists` |
| `admit_tick` | schedules `FOR UPDATE`, runs of the schedule (`runs_schedule`), schedule_ticks (PK, `schedule_ticks_pending`), runs (dedupe `runs_client_request`) | runs (via `create_run`, taint inheritance §10.3, initial messages), schedule_ticks (`pending` → `started` / `skipped`), schedules (`last_tick_ms`, `last_tick_outcome`, `last_fired_at_ms`, `last_run_id`: the `record_tick` bookkeeping, same transaction), audit from `emit` | one transaction; the schedules row lock serialises ticks of one schedule; replay of the same (schedule_id, tick_ms) returns the recorded result (dedupe on `runs_client_request` and the `schedule_ticks` PK) without applying `emit`; `Wait` writes nothing; no tick row → `NotFound` |
| `enqueue_tick` | schedules (workspace of the schedule) | schedule_ticks (`INSERT … ON CONFLICT DO NOTHING`, state `pending`) | idempotent per (schedule_id, tick_ms): an existing row, pending or settled, is unchanged; the FK check's `FOR KEY SHARE` on the schedules row waits for a concurrent `admit_tick`'s `FOR UPDATE` |
| `mark_schedule_registered` | schedules | schedules (`engine_registered_at_ms`; `zaamin_schedule_id` for cron, `zaamin_run_id` for once / followup) | after the engine registration (spec 12 §15 step 4); replay with the same ids writes nothing |
| `cancel_schedule` / `set_schedule_enabled` | schedules | schedules (`control_mac` unchanged: not covered) | after commit the runtime calls zaamin `set_schedule_enabled(zaamin_schedule_id, false)` (cron) or `RunAdmin::cancel(zaamin_run_id)` (once / followup), both read from the returned record (spec 12 §15) |
| `record_tick` | schedules | schedules (last_tick_ms, last_tick_outcome, last_fired_at_ms, last_run_id) | no-op when `last_tick_ms >= tick_ms` |
| `upsert_skill` / `approve_skill` | skills | skills (`control_mac` = the given MAC on approve); `upsert_skill`'s `emit` is `skill.registered` (spec 08 §4.9) | CHECK: enabled requires approval; approved requires a MAC |
| `set_skill_enabled` | skills | skills (`enabled`, `control_mac` = the given MAC); its `emit` is `skill.enabled_changed { name, version, digest, enabled, via }` (spec 08 §4.9; disable from `daromadar skills remove`, spec 09, or re-enable), header `actor_id` = the owner | unchanged `enabled` → idempotent replay, no `emit`; CHECK: enabled requires approval |
| `insert_artifact` | — | artifacts | file written and fsynced BEFORE the row is inserted |
| `insert_notification` | notifications (dedupe `source_call_id`; `memory_review`: `notifications_one_memory_review`) | notifications (`memory_review`: `INSERT … ON CONFLICT DO NOTHING` with a fixed title and body; on conflict `read_state = 'unread', read_at_ms = NULL` on the existing row) | NOTIFY notification |
| `record_question` | runs (taint), turns, tool_calls, notifications (questions of the turn) | notifications (`question`, trust, deadline), messages (`question`), turns (`starting` / `running` → `paused`, `user_question` if first; not for `executing_from = 'approved'`), tool_calls (`executing` → `done`, `result` from the input; receipt owed for `executing_from = 'approved'`), outbox `tool_calls` | run lock; dedupe `source_call_id`; then a question of the same `(run_id, turn_no)` → `TurnHasQuestion`, nothing written; source call not `executing` → `StaleState { entity: "call" }`, nothing written; terminal run → `Closed`, nothing written; accepted after `revoke_turn_token` |
| `question_of_turn` | notifications ⋈ tool_calls by `(run_id, turn_no)` | — | no lock |
| `answer_question` | runs (status), notifications `FOR UPDATE` | messages (`answer`), runs.last_message_seq, notifications (`answered`), audit `question.answered` | run lock; owner check; deadline vs `db_now_ms()`; terminal run → `Closed`, nothing written; runtime resolves `answer:<notification_id>` after commit |
| `settle_question` | notifications `FOR UPDATE` | notifications (`expired` / `cancelled`, `responded_at_ms`), audit `question.expired` / `question.cancelled` (spec 08 §4.3) | run lock; idempotent (replay applies no `emit`) |
| `mark_volume_trusted` | sandbox_volumes `FOR UPDATE` | sandbox_volumes (`taint = 0`, `tainted_at_ms = NULL`, `marked_trusted_*`) | owner check in Rust (`Forbidden`) and trigger; audit `sandbox.volume_marked_trusted` |
| `rows_changed_since` | turns, tool_calls by `(run_id, change_seq)` | — | no lock; §9.5 |
| `redact_matches` | named rows `FOR UPDATE` | messages `content` / tool_calls `args` / `result` / notifications `body` (byte ranges → `[purged]`), `redacted_at_ms`, `redaction_reason` where present, `redaction_no + 1` | run lock per affected run, in `run_id` order; CAS on `content_sha256` per row, a mismatch skips the row and returns it in `RedactReport.stale` |
| `control_rows` | the table's rows (approvals: `decision` Allow*), keyset by id | — | no lock; row digest per §6.10 |
| `remac_rows` | the listed rows `FOR UPDATE` | `control_mac` only, under `SET LOCAL daromadar.remac_table`; audit `control.mac_rekeyed` (scope `sys`: appended to every workspace chain, heads locked last in ascending `chain_id`, spec 08 §4) | one transaction for the whole table; for run-scoped rows (approvals, run / once grants) the run locks of the affected runs first, in ascending `run_id` (§9.1 order); CAS on `old_mac` |
| `gc` | per §11 | deletes per §11 | batches of 1,000; never touches audit tables, memory_notes or the outbox |

## 14. Other traits implemented by `daromadar-store-pg`

Signatures are owned by the named specs; this table fixes the SQL each method uses.

| trait (spec) | method | tables / SQL |
|---|---|---|
| `AuditLog` (08 §10) | `append(target, events)` | standalone transaction: chain head(s) `FOR UPDATE` → `audit_events` + `audit_payloads (chain_id, seq, payload_hash, payload_version, payload)` → advance head |
| | `ensure_chain(ws)` / `head(ws)` / `chain(ws)` | `audit_chains` |
| | `read_range(ws, from_seq, limit)` | `audit_events ⋈ audit_payloads` ordered by seq (verifier, workspace SSE stream, export) |
| | `put_checkpoint(cp)` | idempotent on `(chain_id, checkpoint_no)`: insert `audit_checkpoints` (signature NULL while sealed) + `audit_chains.last_checkpoint_no/seq/at_ms` + `audit.checkpoint_written` + outbox `audit_checkpoints`, one transaction; a different row with the same key → `CheckpointConflict` |
| | `set_checkpoint_signature(chain_id, no, sig)` | `UPDATE audit_checkpoints SET public_key, key_id, signed_at_ms, signature WHERE … AND signature IS NULL` (from `CheckpointSig`) + `audit.checkpoint_signed` + outbox, one transaction |
| | `checkpoints(ws, from_no)` | `audit_checkpoints` by PK |
| | `purge_payload(ws, target_seq, redacted, reason, scan_id, by)` | one transaction: payload row `FOR UPDATE`, re-hash check, append `audit.payload_purged` (seq p), then `UPDATE audit_payloads SET payload = $redacted, purged_at_ms = now, purge_seq = p, purge_reason = $reason, purged_by_actor_id = $by` |
| | `workspaces()` | `audit_chains` |
| `OutboxSource` (08 §15.2) | `claim` / `mark_delivered` / `reschedule` / `mark_dead` / `backlog` / `trim_pending` / `prune_delivered` | §9.3 SQL; on delivery of `audit_checkpoints` rows also sets `audit_checkpoints.exported_at_ms` |
| `OutboxWriter` (08 §15.1) | `enqueue(recs)` | insert `telemetry_outbox` + `pg_notify('daromadar_outbox', '')` |
| `NoteStore` (15 §12.2) | `put_revision(rev, expected_prev, jobs, audit)` | one transaction: CAS current revision = `expected_prev` (`tx_to_ms IS NULL`), set its `tx_to_ms`, insert r+1, insert `jobs` (`ON CONFLICT DO NOTHING`), append `audit` (chain lock last); idempotency_key conflict → `Existing`, nothing written |
| | `get(ws, id, view)` / `get_revision` / `history` / `list` | `Current`: `tx_to_ms IS NULL`; `AtTx(t)`: `tx_from_ms <= t AND (tx_to_ms IS NULL OR tx_to_ms > t)` |
| | `find_active_by_content` / `active_summary` | `memory_notes_content` / `memory_notes_one_summary` |
| | `purge(ws, id, ticket, at_ms, audit)` | one transaction with `SET LOCAL daromadar.purge_ticket = ticket.audit_event_id`: every revision → `status = 'purged'`, `title = NULL`, `body = ''`, `tags = '{}'`, `provenance = jsonb_set(provenance, '{source,url}', 'null', false)`, `purged_at_ms = at_ms`, `purge_audit_event_id = ticket.audit_event_id`, `status_changed_at_ms = at_ms`, `status_changed_by_actor_id = ticket.actor`; append `audit` (`memory.purged`) |
| `IndexJobStore` (15 §12.3) | `enqueue` / `claim` / `finish` / `pending_for_run` / `stats` / `requeue_dead` | `memory_index_jobs`, §9.3 shape |
| | `record_graph_write(GraphWriteRecord { ws, ns, rev, jobs, audit })` | one transaction: `active` / `building` generations of `ws` `FOR UPDATE`; any `graph_cursor_<ns>` already `>= rev` → `Conflict`, nothing written; else insert `jobs` (`ON CONFLICT DO NOTHING`), set that namespace's cursor := `rev`, append `audit` (chain lock last) |
| | `generations` / `create_generation` / `set_backfill_cursor` / `transition` / `activate` / `set_backend` | `memory_index_generations`; `create_generation` (`generation_no = max + 1`), `transition(→ failed)` (sets `failed_code`, `finished_at_ms`) and `activate` (building → active and the previous active → retired, partial uniques as backstop) append `memory.generation.created` / `failed` / `activated`, built by the store from the row, in the same transaction; `set_backend(ws, generation, from, to)` is `UPDATE … SET backend_id = $to WHERE … AND backend_id = $from AND state IN ('building','active')` (0 rows → `Conflict`), no audit |
| `LexicalIndex` (15 §12.4) | `upsert` / `delete` / `delete_generation` / `count_open` | `memory_lexical_docs` by PK; `INSERT … ON CONFLICT (pk) DO UPDATE` |
| | `search(q)` | SQL below |
| `GrantStore`, `BudgetStore`, `PolicyVersionStore` (07) | see §13 | `grants`, `budget_reservations` + `runs`, `policy_versions` |
| `ProviderStateStore` (05 §3.3) | `load_status` / `apply` / `load_profile` / `save_profile` / `certify` | `provider_status`, `provider_profiles`; `apply` runs spec 05's §10.3 state machine in Rust on the locked row; `certify` is `save_profile` and `apply` with `provider.version_certified` in one transaction (§13) |

```sql
-- LexicalIndex::search (spec 15 §12.4): pre-analysed terms, 'simple' configuration only
SELECT d.item_kind, d.item_id, d.revision, d.chunk_no,
       (d.exact_keys && $4::text[]) AS exact,
       cardinality(ARRAY(SELECT unnest(d.exact_keys) INTERSECT SELECT unnest($4::text[]))) AS exact_n,
       ts_rank_cd(d.tsv, q.q) AS score
FROM daromadar.memory_lexical_docs d
CROSS JOIN LATERAL (SELECT to_tsquery('simple', $3) AS q) q          -- $3 = terms joined by ' | '
WHERE d.workspace_id = $1 AND d.generation_no = $2
  AND d.ns = ANY($5) AND d.item_kind = ANY($6) AND (NOT $7 OR d.state = 'open')
  AND (d.tsv @@ q.q OR d.exact_keys && $4::text[])
ORDER BY exact DESC, exact_n DESC, score DESC, d.item_kind, d.item_id, d.revision, d.chunk_no
LIMIT $8;
```

## 15. Configuration keys (`daromadar.toml`, read by `daromadar-daemon`)

Spec 10 §9.2 owns the file layout, the unit-string format (durations such as `"7d"`, no `_ms`/`_days` suffix) and
every default; this table lists the keys this spec reads.

| key | default | meaning |
|---|---|---|
| `db.url`, `db.password_file` | spec 10 | app-role connection |
| `db.owner_url`, `db.owner_password_file` | spec 10 | owner-role connection for the orchestrator (§3.4) |
| `db.migrate_on_start` | `"check"` (spec 10; `"auto"` is opt-in) | §3.4 startup behaviour |
| `db.pool_max` | spec 10 | app pool size (one extra dedicated connection for LISTEN) |
| `retention.index_jobs` | `"7d"` | §11 |
| `retention.sessions` | `"30d"` | §11 |
| `retention.notifications` | `"90d"` | §11 |
| `retention.budget_reservations` | `"90d"` | §11 |
| `retention.runs` | `"0"` | §11; `"0"` keeps runs forever |

Outbox delivery, dead-letter and delivered-retention keys are spec 08's (`[outbox]`, spec 08 §19; spec 10 §9.2
lists the same section). `telemetry_outbox` has no `[retention]` key.

## Tests

Placement (spec 11 §3.4, decision of 2026-12-04 below): every case runs from M2 except `derived_run_inherits_taint`'s
continuation, followup and one-shot variants (`m4-runtime`, which builds continuation runs and one-shot `at_ms`
schedules; the cron variant at `m4-vault-wiring` with cron schedules, spec 11 §3.6), the cases of `ControlStore`
sub-traits that arrive later (`ScheduleStore` at `m4-vault-wiring`, `SkillStore` at `m4-runtime`, `VolumeTrustStore`
at `m5-sandbox`, each with its trait), and the assertions that a mutation inserts the outbox snapshot the runtime
would pass (for example the outbox row of `abandon_after_stop_violation_decertifies`), which run at `m4-telemetry`
with the producers. The store's insert of a caller-supplied record runs from M2; the outbox consumer cases
(`outbox_two_consumers_no_double_claim`, `outbox_late_commit_not_lost`, `outbox_version_monotonic_per_entity`) run at
`m4-telemetry` with the store's consumer side (spec 11 §3.6). Cases of any other feature that a later milestone builds
(budget approvals, egress cards, re-MAC, retention GC, memory, skills, schedules, volumes) run with that milestone;
spec 11 §3.4 "Placed later" names them.

Fast tier (`cargo nextest run --workspace --lib`, no database):
- `daromadar_runtime::assert_control_store_contract!(MemControlStore::new_for_tests)` — the macro takes an
  `async fn(Arc<dyn ControlMacKey>) -> Arc<dyn ControlStore>` producing an empty store (the macro passes a test key
  implementation with a fixed key that a case can switch to "sealed") and expands one `#[tokio::test]` per case.
  Spec 12's former cases are merged here:
  `bootstrap_creates_owner_daemon_chain`, `bootstrap_slug_unique`, `session_lookup_respects_expiry_idle_and_revocation`,
  `api_token_lookup_by_hash_and_single_local_cli`, `create_run_dedupes_run_id_and_client_request_id`,
  `create_run_appends_initial_messages_from_seq_1`, `derived_run_inherits_taint` (continuation, followup, cron and
  one-shot schedule), `runs_missing_engine_start_until_marked`, `list_runs_keyset_pagination_is_stable`,
  `set_run_status_cas_rejects_unexpected_from`, `terminal_run_status_is_final`, `replayed_status_change_is_noop_without_audit`,
  `taint_only_grows_and_tainted_at_set_once`, `attempt_numbering` (1, 2, 3; unique `(run, turn_no, attempt)`),
  `turn_state_table_exhaustive`, `token_lookup_live_states` (hash hit for `starting`, `running` and `paused`;
  revoked, expired, finished and abandoned attempts miss; store clock), `pause_first_wins` (concurrent `set_turn_paused` with different reasons return the first to both),
  `pause_from_starting` (`set_turn_paused`, `park_call_for_approval` and `record_question` on a `starting` attempt →
  `paused` with the reason; no `Constraint`), `mark_running_after_pause_keeps_paused` (then `mark_turn_running` sets
  `provider_pid` / `running_at_ms` and a new `change_seq`, state stays `paused`; on a finished or abandoned attempt
  it returns the record and writes nothing), `end_turn_not_started_from_starting` (`AttemptOutcome::NotStarted`
  from `starting` → `finished`, outcome `not_started`, `usage_source = 'unavailable'`, `turns_used` unchanged, no
  `llm_turns` outbox row; from `running` → `StaleState`),
  `turns_used_counts_turn_after_abandoned_attempt` (attempt 1 of turn n abandoned, attempt 2 finished →
  `turns_used = 1`; a second `end_turn` of attempt 2 (replay) leaves it at 1; a further finished attempt of the same
  turn_no adds nothing; an attempt ending `not_started`, or `interrupted` with `prompt_sent = false`, never counts),
  `end_turn_persists_step_result` (the stored `step_result` round-trips byte-identically; a second `end_turn` with
  a different value leaves the first one in place; `step_result` missing for an outcome other than `not_started` →
  `Constraint`, nothing written), `end_turn_persists_run_vendor_session` (`runs.vendor_session` round-trips the
  `VendorSessionRef` including `usage_snapshot`; a `not_started` end leaves it unchanged),
  `begin_turn_refused_after_cancel` (after `request_cancel`, and on a terminal run → `Closed`, nothing written),
  `cancel_undelivered_listed_until_marked` (`runs_cancel_undelivered` lists a cancelled run until
  `mark_engine_cancelled`; a second mark is a no-op; `runs_missing_engine_start` omits cancelled runs),
  `insert_call_allocates_gapless_call_seq`, `insert_call_dedupes_vendor_call_id_within_attempt_only`,
  `insert_call_request_scoped_ids_are_distinct` (`r1:call_0`, `r2:call_0`, `r1#1` of one attempt: three rows; `r1:call_0`
  again: `Duplicate`),
  `insert_call_duplicate_writes_nothing` (same id with another tool or other arguments, in every row state, and two
  concurrent inserts: one `Inserted`, one `Duplicate` with the stored row; no `call_seq` or `change_seq` gap, no audit
  event), `run_fence` (after `request_cancel` while the attempt is
  not yet revoked, and on a completed and a failed run: `insert_call`, `create_approval` of each kind, `reapprove_call`
  → `StaleState { entity: "run_cancelled" }`, each Allow* → `Closed`, nothing written, no grant; `Deny` accepted),
  `insert_call_refused_for_ended_attempt` (finished, abandoned, revoked → `StaleState { entity: "attempt_ended" }`,
  no row, no `call_seq`, also when the vendor call id exists; `paused` accepted),
  `call_by_vendor_id_within_attempt_only`, `receipt_flag_sets_receipt_required` (`Denied`, `Done` and `Failed`; `false`
  never clears it), `executing_to_failed_interrupted_every_class`, `close_moves_accepted_after_token_revoked`
  (`requested → denied(attempt_abandoned)`, `allowed → failed(interrupted)` and `executing → failed(interrupted)` after
  `revoke_turn_token`, while `Allowed` / `Executing` stay refused), `revoke_turn_token_without_token` (api attempt:
  `Ok`, then `insert_call` and the in-turn admitting CASes → `attempt_ended`), `stop_facts_sticky` (each added after the
  revocation, both in either order, never cleared, also not by a later call with neither flag),
  `abandon_after_stop_violation_decertifies` (each state of the `provider` row: `uncertified` and one
  `provider.lockdown_violation` and one `provider_lockdown_failed` in the abandon transaction, all or nothing; a second
  `abandon_turn` writes nothing; an already `uncertified` row keeps its state, has
  `last_error_class = lockdown_violation` (unchanged when it had it) and `observed_at_ms = now`, and gives no
  `provider.status_changed` and no outbox row for it; a `disabled` row is unchanged; with only `stop_refusal`, or
  neither, none of it),
  `record_question_ends_call` (question, message, pause and `executing → done` in one transaction, or none of them; a
  replay returns `Existing` and writes nothing; a row that is not `executing` → `StaleState { entity: "call" }`),
  `record_question_closed_on_terminal_run`, `one_question_per_turn` (two calls of one turn, sequential and concurrent:
  one `Created`, the other `TurnHasQuestion` with nothing written; another turn is free),
  `post_turn_question_leaves_turn_unchanged` (`executing_from = 'approved'`, attempt finished: question, message and
  `done`, receipt owed, `turns` row unchanged; `question_of_turn` finds it),
  `end_turn_clears_only_delivered` (a row that is not `done`, has `is_error`, is of another attempt or is not listed
  keeps its receipt; nothing is cleared when rule (d) applies),
  `failed_turn_reowes_reported_receipts` (each failed outcome, and an abandoned attempt with a stop fact; a completed or
  paused end, and an abandoned attempt without one, leave `receipt_turn_no`; a direct update → `Constraint`, also after
  `not_started` then `completed` attempts of one turn),
  `turn_input_replay_after_not_started` (`not_started` clears the receipts, `put_turn_input` replays, attempt 2 ends
  `completed`: nothing is owed; a call annotated after the row stays owed),
  `end_turn_receipts_by_end_kind` (outcome
  `paused_for_approval` with end kind `interrupted` owes receipts by rule (d); with `completed` rule (d) adds none),
  `insert_call_reports_paused_attempt`, `call_transitions_match_table_exhaustively` (all 12×12×3 pairs, same table as
  spec 12's `ledger::table_exhaustive`), `idempotent_write_cannot_skip_executing`, `effect_call_cannot_finish_without_executing`,
  `approved_never_goes_to_done` (every class), `reject_source_is_owner_only`,
  `done_extends_run_taint_in_same_commit`, `executing_consumes_once_grants_atomically`,
  `consume_once_rejects_other_call` (a once grant consumed with a different call id, e.g. a sibling call with the
  same `call_digest`, fails and nothing is written), `once_grant_call_id_roundtrip` (a once grant's `once_call_id`
  is stored, read back equal to spec 07 `GrantScope::Once.call_id`, and the recomputed `grant_digest` (tag 18)
  verifies; a once grant without it, or a run grant with it → `Constraint`),
  `executing_refused_after_cancel` and `allowed_refused_after_cancel` (`request_cancel` commits between the
  dispatcher's read-only check and the `Allowed` / `Executing` CAS → `StaleState { entity: "run_cancelled" }`, no
  marker, no grant consumption, no audit; `request_cancel` moves an `allowed` row to `failed(interrupted)` with
  `tool_call.failed`), `executing_refused_for_revoked_attempt` (`Executing` from `allowed` for an attempt whose
  token was revoked, that ended, or that is no longer the newest → `StaleState { entity: "attempt_ended" }`;
  `Executing` from `approved` in `exec:{id}` is not subject to the attempt check),
  `executing_records_volume_taint`, `calls_for_turn_no_spans_attempts_in_order`, `abandon_repairs` (spec 12 §10.1
  step 3 per class; repaired rows and calls that were already terminal owe receipts, for an API attempt too, also after
  a second attempt that pauses; pending approval of a requested call cancelled),
  `turn_input_idempotent` (second `put_turn_input` returns the first row; receipts marked once),
  `summary_idempotent` (same covers → same row), `owed_receipts_until_delivered`, `annotation_reowes_receipt`,
  `one_pending_approval_per_call`, `one_pending_egress_card_per_origin_counts_attempts`, `egress_card_has_no_promise`,
  `budget_approval_shape`, `decide_applies_once_and_identical_retry_returns_receipt`, `decide_conflicting_retry_is_conflict`,
  `decide_after_deadline_settles_expired` (store clock), `decide_digest_mismatch_rejected`,
  `decide_by_daemon_actor_rejected`, `decide_creates_one_grant_per_obligation`, `decide_leaves_ledger_untouched`,
  `park_after_decision_returns_already_decided`, `decide_while_requested_leaves_ledger_to_inline_waiter`,
  `settle_execute_owner_reject_expire_cancel` (approved → call `approved` with the `ask` stamp unchanged; rejected →
  `rejected(owner)`), `reapprove_from_approved` (`approved → pending_approval`, new `approval_id`, earlier approval
  stays `approved`, replay returns `Existing`), `inline_reapprove_from_requested`, `exec_recheck_outcomes_store_stamp`
  (`Executing` / `Failed(reeval_blocked | binding_changed)` from `approved`; `Denied(policy_recheck)` from
  `requested`; `Failed(reeval_blocked)` from `allowed` after a refused `Executing` CAS; `Denied` from `allowed` →
  `IllegalTransition`), `settle_expire_loses_to_timely_decision`,
  `allow_decision_mac_verifies_after_decide` (decide Allow* with a fake `ControlMacKey` and a MAC over the §6.10
  digest built with `settled_at_ms = DecideApproval.now`; the store clock set to a different value; reload the row,
  recompute the digest from its columns, `verify` → `Valid`),
  `settle_approval_idempotent`, `unresolved_promises_listed_until_marked`, `cancel_effects` (spec 12 §16 step 1 edges),
  `cancel_closes_open_question` (`request_cancel` with an open question → `cancelled`, `responded_at_ms` set,
  `question.cancelled` appended; the question and the cancelled approvals have `promise_resolved_at_ms` set and are
  absent from `questions_unresolved_promises` / `approvals_unresolved_promises`; a later `answer_question` →
  `Closed`), `answer_on_terminal_run_closed` (open question of a failed run → `Closed`, nothing written),
  `settle_question_emits_once` (`Expired` appends `question.expired`; replay appends nothing),
  `append_messages_gapless_and_since`, `redact_message_keeps_digest_and_increments_redaction_no`,
  `second_redaction_succeeds` (a second redaction of an already redacted message, tool_call and notification
  succeeds with `redaction_no = 2`; `content_digest` unchanged), `redaction_without_increment_rejected` (a content,
  `args` / `result` or `body` change without `redaction_no + 1` → `Constraint`), `redact_matches_cas_mismatch_stale`
  (a row whose string changed since the scan is skipped and returned in `RedactReport.stale`; the other rows are
  redacted), `redact_matches_notification_body` (byte ranges in a notification `body` become `[purged]`,
  `redacted_at_ms` / `redaction_reason` set, trust label unchanged), `memory_review_notification_once_per_run` (two
  quarantines of one run leave one `memory_review` row, set `unread` again by the second),
  `schedule_create_dedupes_origin_call_digest`,
  `schedule_kind_shapes` (cron needs cron_expr; once/followup need due_at_ms; `end_at_ms` only on cron and after
  `created_at_ms`), `record_tick_idempotent`, `enqueue_tick_idempotent` (a second call, or a call after the tick
  settled, leaves the row unchanged), `admit_tick_without_enqueue_not_found`, `admit_tick_expired` (a tick at or after `end_at_ms` →
  `Skipped(SkippedExpired)`, no run), `admit_tick_replay_returns_recorded` (a second call for the same tick returns
  the same `Started` run id or the same skip, without audit), `admit_tick_overlap_modes` (`skip` with a running run
  → `SkippedOverlap`; `queue` → `Wait` with the row still `pending` and nothing else written, then `Started` once
  the run ends; `allow` → `Started`), `admit_tick_queue_fifo_by_tick` (two pending ticks, no running run: the later
  one gets `Wait` until the earlier one is settled), `admit_tick_queue_max_queued` (`max_queued + 1` pending ticks →
  the tick being admitted is `SkippedQueueFull`; `max_queued` pending → `Wait` or `Started`),
  `cron_schedule_cancel_disables_engine_schedule` (store half: `mark_schedule_registered` of a cron row stores the
  given `zaamin_schedule`, and a cron registration without it, or a once / followup one with it → `Constraint`;
  a replay with the same id writes nothing, a different id → `Constraint`; `cancel_schedule` returns the record
  carrying that `zaamin_schedule_id`. Spec 12 §15 runs the engine half with a fake `RunAdmin`: cancel calls
  `set_schedule_enabled` with exactly that id, and the next tick materialises no `scheduled_task` run),
  `skill_digest_lookup`, `record_question_pauses_and_labels_trust` (tainted run → `untrusted`, `source_taint`),
  `answer_question_once`, `answer_after_deadline_closed`, `question_unresolved_promises_listed_until_marked`,
  `notification_trust_immutable`, `emit_appends_gapless_chain_with_prev_hash`, `failed_cas_appends_no_audit_and_no_outbox`,
  `audit_per_mutation` (each mutating call appends exactly the given events), `gc_never_touches_audit_notes_or_outbox`,
  `workspace_isolation_on_every_read`, `profile_credential_handle_rule` (`save_profile` accepts `codex` and `claude`
  with `auth_mode = api_key` and a NULL `credential_handle`, and rejects them with a handle set; rejects `agy`,
  `api:*` `api_key` profiles and `claude` `oauth_token` with a NULL handle; spec 05 §4.10),
  `change_seq_per_run` (every turn and call insert or update takes the next run `change_seq`; `rows_changed_since`
  returns each changed row once, in change order), `workspace_connection_records_origin_only_when_clean` (clean run
  → origin in `workspace_origins`, run and volume get `FILE_FROM_NETWORK` together; tainted run → taint only; derived
  runs do not inherit `workspace_origins`; two calls for different origins on a clean run, run sequentially under
  the run lock → only the first origin is appended and both leave `FILE_FROM_NETWORK` set),
  `auth_rows_store_and_return_mac` (§6.11: `bootstrap_workspace`, `create_session`, `create_api_token` and
  `update_password` store the caller's `auth_mac` verbatim; `mark_session_reauth` writes `reauth_at_ms` and the new
  MAC in one update; the three lookups return the stored MAC and the actor's role),
  `settle_orphans_scopes` (`Attempt` closes only that attempt's open row; `Aux` closes the open rows of that
  `(run, aux_key)` except the `live` ids; `AllOpen` closes every open row; each `charged_unknown` with charged =
  reserved; a reservation with both or neither of `turn_id` / `aux_key` → `Constraint`), `mark_volume_trusted_owner_only` (owner clears to 0 with audit; daemon
  actor `Forbidden`; a later tainted write marks it again), spec 12's `reapprove_call_atomic` and `ledger_table`
  (the same table check as `call_transitions_match_table_exhaustively`), and the control-MAC cases (§6.10): `grant_insert_sealed_key_unavailable`
  (nothing written), `grant_candidates_return_only_valid` (a row whose MAC or `grant_digest` was altered is skipped),
  `policy_builtin_row_only_null_mac`, `approved_decision_requires_mac` (Allow* without a MAC rejected; `deny`,
  expired and cancelled rows carry none), `schedule_and_skill_mac_stored_and_returned`, `schedule_mac_immutable`,
  `sealed_authority_writes_key_unavailable` (Allow* decide, grant insert, non-built-in policy activation →
  `KeyUnavailable`, nothing written; `deny` decide, grant revoke, schedule cancel and run cancel succeed sealed),
  `grant_source_approval_immutable_and_survives_run_gc` (a permanent grant keeps its `source_approval_id` and still
  verifies after its run and approval are deleted; insert with an unknown or non-approved approval → `Constraint`),
  `token_lookup_returns_actor_and_provider` (`TurnAuth.binding()` equals spec 16's `TurnBinding`),
  `policy_error_mapping` (each `StoreError` variant maps onto `daromadar_policy::StoreError` as §12 says),
  `set_run_status_wait_ref` (a waiting status without `wait`, or a non-waiting status with one → `Constraint`,
  nothing written; `wait_key` / `wait_deadline_ms` stored verbatim; a non-waiting status clears both),
  `waiting_status_rewritten_with_new_wait_key` (`waiting_approval` `approval:A` → `approval:B` succeeds; the same
  change replayed is a no-op without audit), `budget_approval_open_idempotent` (a second `create_approval` of kind
  budget with the same threshold returns `Existing` with the first id and no audit; another threshold →
  `AlreadyExists`), `stale_egress_card_expired_and_replaced` (after the card's deadline, the next refused
  connection expires it with `approval.expired` and returns a new `Created` card; before it, `Existing` with
  `egress_attempts + 1`), `expire_stale_egress_cards_past_deadline_only`, `finish_cancels_pending_egress_cards`
  (`set_run_status` to completed and to failed → cards `cancelled`, `close_reason = run_finished`,
  `approval.cancelled { reason_code: run_finished }`), `finish_closes_pending_approvals_and_questions` (to failed: tool
  and budget approvals, `pending_approval` and `approved` calls and open questions → `cancelled` with their events,
  promises marked resolved; an approval decided before and an `executing` call untouched; a replay writes nothing),
  `repair_orphan_executing_listed_ids_only` (terminal run: each listed `executing` call by class, effect →
  `indeterminate` + `call_indeterminate`, idempotent_write → `failed(interrupted_idempotent)`, read →
  `failed(interrupted)`, one transaction; an `executing` row that is not listed stays `executing`; a listed id that
  is no longer `executing` is skipped; second call writes nothing),
  `orphan_executing_calls_lists_qualifying_rows_only` (terminal run; live run: an in-turn row of a finished and of an
  abandoned attempt listed and repaired, a row of an open attempt and an `executing_from = 'approved'` row not listed
  and refused with `StaleState { entity: "orphan_call" }`),
  `executing_recheck_basis_stale` (taint grown, `tainted_at_ms` set, an origin added, a basis grant revoked or
  expired or a once grant consumed, each between evaluation and CAS → `StaleState { entity: "recheck_basis" }`,
  no marker, no consumption, no audit), `effect_marker_refused_on_detecting_tx` and `head_mismatch_survives_rollback`
  (spec 08 §6.4's cases run through `transition_call`: no `executing` marker, `audit.head_mismatch` committed alone,
  `StaleState { entity: "audit_chain" }`; after a rolled-back detection the next append detects again),
  `remac_rows_rewrites_listed_rows_only` (listed rows get the new MAC and `control.mac_rekeyed`; unlisted rows and a
  row whose `old_mac` differs are untouched, the latter → `StaleState`, nothing written),
  `control_mac_unchanged_outside_remac` (no other method changes a stored grant, approval, schedule or policy-version
  MAC), `skill_enable_change_emits_enabled_changed`, `remac_emits_sys_event` (`control.mac_rekeyed` lands on every
  workspace chain, one per table).
- `NoteStore` / `IndexJobStore` cases owned here (in addition to spec 15's macros): `note_status_changes_only_by_revision`
  (an in-place `quarantined → rejected` is refused), `note_purge_blanks_tags_and_source_url` (purge needs the ticket
  equal to `purge_audit_event_id`; tags empty, `provenance.source.url` null, other columns unchanged),
  `purge_preserves_provenance_shape` (a `ModelAssertion` note stays free of a `url` key after purge; a `ToolResult`
  note's existing `url` becomes null),
  `record_graph_write_per_namespace_cursor` (jobs, audit and the `ns` cursor commit together; `rev` at or below the
  cursor → `Conflict`, nothing written), `set_backend_cas`, `generation_events_same_tx`.
- Spec 07's `assert_grant_store_contract!`, `assert_budget_store_contract!` and policy-version cases, spec 05's
  provider-state cases and spec 15's `assert_note_store_contract!` / `assert_lexical_index_contract!` /
  `assert_index_job_store_contract!` against the mem implementations (owned by those specs).
- `schema_enum_drift`: parses every `CHECK (<col> IN (...))` list, the `call_transition_ok`, `turn_state_ok` and
  `memory_generation_ok` VALUES lists from the embedded migration files and asserts equality with the Rust enums
  (spec 12 `CallState`, `DenySource`, `RejectSource`, `CallFailKind`, `AttemptState`, `PauseReason`,
  transcript kinds, this spec's `AttemptOutcome` → `turns.outcome`, `TickSkip` → `schedule_ticks.skip_reason`,
  `FailKind` → `runs.fail_kind`; spec 07 `ObligationKind`, `GrantConstraint` kinds, reservation states, `ApprovalKind`;
  spec 05 `ProviderKind` → `provider_profiles.kind`, `ProviderState`, `AuthMode`, `LoginStatus`; spec 15 `NoteKind`, `NoteStatus`, `MemoryTrust`, job and generation
  states, `backend_id` / `graph_store_id` values; spec 08 `AnalyticsTable`, `PurgeReason`) and the transition tables.
- `control_row_digest_vectors`: one fixed row per §6.10 domain owned here (`daromadar.approval-decision.v1`,
  `daromadar.schedule.v1` including fields 15 `overlap` and 16 `end_at_ms`, `daromadar.skill.v1`), digest byte-exact
  against `crates/daromadar-runtime/testdata/control_mac/*.hex`; `auth_row_digest_vectors`: the same for the §6.11
  domains (`daromadar.api-token.v1`, `daromadar.console-session.v1` with and without `reauth_at_ms`,
  `daromadar.console-credential.v1`) and the `daromadar.auth-mac.v1` envelope. It lives in `daromadar-types`, beside
  the one implementation of those digests (`daromadar_types::auth_mac`, spec 00 §15.7), against
  `crates/daromadar-types/testdata/auth_mac/*.hex`.
- `check_regex_bounds_within_re_dupmax`: a static test over every `crates/*/migrations/*.sql` file of the workspace
  (daromadar's and the engines') that extracts every `~ '...'` literal and fails on any `{m,n}` or `{n}` with a count
  above 255 (§2). It is a fast-tier unit test of `xtask` (module `sql_lint`), because it reads files of several
  crates and no single crate owns them; it compiles no SQL.
- `grant_constraint_json_roundtrip`: every `GrantConstraint` variant serialises to the §6.4 form and back unchanged;
  unknown fields are rejected.
- Migrator unit tests (no DB): file-name parsing, contiguous numbering, checksum with CRLF normalisation,
  `no-transaction` header detection, role-name validation for `apply_grants`.
- Model-based proptest (small case count): random operation sequences against `MemControlStore` keep the §9.2
  invariants.

Slow tier (`slow` profile): the same model-based proptest with large case counts and long sequences.

Integration tier (`tests/pg_*.rs` in `daromadar-store-pg`, gated by `DAROMADAR_IT_PG_URL` (owner) and
`DAROMADAR_IT_PG_APP_URL`; each test creates and drops its own database through `DAROMADAR_IT_PG_ADMIN_URL`, cloned
from a migrated template database as spec 11 §5.4 says):
- Row-inspection and tamper helper: module `test_util` of this crate (feature `test-util`, spec 00 §3.4). As owner, it
  reads rows by id, edits an audit payload or its `payload_hash`, edits a MAC'd field and revokes a grant, so the
  red-team and acceptance tests can tamper without SQL of their own. `daromadar-cli`'s integration tests reach it
  through `daromadar-daemon`'s `test-util` feature, which re-exports it (spec 00 §3.3); no test outside this crate
  names `sqlx`.
- `assert_control_store_contract!(PgControlStore::connect_fresh)`, plus the spec 07, 05, 08 and 15 contract macros
  against `PgControlStore` / `PgAuditLog`.
- `grant_constraint_roundtrip_matches_mem`: per `GrantConstraint` variant, insert through `PgControlStore`, read back
  through `GrantStore::candidates`, and assert `matches()` gives the same answer as `MemGrantStore` for a table of
  near-miss requests (other method, other handle, child path under an exact `Path`, sibling of a `PathPrefix`, wider
  run taint than `taint_snapshot`, lower soft threshold).
- `migrate_from_empty_matches_snapshot` (catalog dump of tables, columns, constraints, indexes, triggers, functions vs
  `testdata/schema.snapshot`, regenerated by `cargo xtask schema-snapshot`; the test always writes the
  dump of the freshly migrated database to `concat!(env!("CARGO_TARGET_TMPDIR"),
  "/schema.snapshot.actual")` before it compares, and `cargo xtask schema-snapshot` copies that file over
  the snapshot, so no environment variable selects a write mode; spec 11 §3.1), `migrate_is_idempotent`,
  `checksum_mismatch_refuses`, `database_ahead_refuses`, `concurrent_migrators_serialise`,
  `daromadar_migrates_without_engine_schemas`, `startup_check_mode_refuses_behind_schema`, `startup_auto_mode_migrates`,
  `orchestrator_applies_engine_grants_then_grants_sql`.
- `privilege_matrix`: as `daromadar_app`, each statement of a table of (table, operation, column) succeeds or fails with
  42501 exactly as §4.3 says (incl. `DELETE`/`UPDATE` on `audit_events`, `UPDATE audit_payloads.payload_hash`,
  `UPDATE actors.role`, `UPDATE audit_checkpoints.digest`).
- `constraint_catalogue`: one row per CHECK / UNIQUE / FK in §6 with a violating statement and the expected SQLSTATE
  (23514 / 23505 / 23503), including cross-workspace composite FKs and approval / payload / checkpoint digest FKs, and
  the two `provider_profiles.credential_handle` CHECKs (a `codex_cli` `api_key` row with a NULL handle is accepted),
  the `audit_events.event_type` regex (accepts `tool_call.denied`, `memory.generation.created`; rejects `Tool.x`,
  `tool_call`, `1x.y`), `memory_index_generations.collection` (accepts `daromadar.mem.<uuid>.g1`), the checkpoint
  signature group incl. `public_key`, `(purged_at_ms IS NULL) = (purged_by_actor_id IS NULL)`, the
  `approvals.egress_origin` CHECK (accepts `https://api.example.com:443`, `https://[2001:db8::1]:8443` and an
  authority of exactly 300 characters; rejects a 301-character authority, `https://a/b`, `https://` and an authority
  containing whitespace, each with 23514, never 2201B), the once-grant CHECKs (`once_call_id` iff scope `once`;
  `consumed_by_call_id` other than `once_call_id`), the `budget_reservations` `turn_id` / `aux_key` exclusivity and
  `aux_key` regex, `schedules.end_at_ms` (cron only, after `created_at_ms`), `schedule_ticks` (`skip_reason` iff
  `skipped`), the `turns` CHECK requiring `step_result` on a started `finished` attempt, the `auth_mac` length on
  the three authentication tables, and the `(redaction_no = 0) = (redacted_at_ms IS NULL)` pairs.
- `guard_triggers`: taint shrink, terminal run change, illegal call transition, illegal attempt transition, pause
  reason overwrite, token hash change, settled approval change, decision by a non-owner, grant content change,
  `uses_remaining` 0 → 1, grant un-revoke, grant `once_call_id` change, payload change without a new
  `purge_seq`, a purge whose `purge_seq` is not above the previous one (a second purge with a larger `purge_seq`
  and all five columns set is accepted), a message / tool_call / notification content change without
  `redaction_no + 1`, `schedules.overlap` or `end_at_ms` change (`schedules_guard_rejects_overlap_and_end_at_update`),
  a settled `schedule_ticks` row change, checkpoint re-sign,
  chain head regression, note content change without ticket, note purge with a ticket different from
  `purge_audit_event_id`, any in-place note status change other than purge, grant `source_approval_id` change,
  generation `collection_spec` change, graph cursor regression, `backend_id` change on a retired generation, volume taint shrink
  without an owner clear, volume clear by a non-owner, `workspace_origins` shrink, turn or call update without a new
  `change_seq` (a referential `SET NULL` of `tool_calls.approval_id` is accepted), notification label change, audit
  delete, a `followup` run inserted without `parent_run_id`, a `control_mac` change outside `remac_rows` on
  `grants` / `approvals` / `schedules` / `policy_versions`, and inside `daromadar.remac_table` a MAC change combined
  with any other column change, or NULL → MAC (all rejected; a MAC-only change inside it is accepted).
- `gc_deletes_parent_of_followup`: with `retention.runs` set, GC deletes a terminal parent run whose followup child
  remains; the child's `parent_run_id` becomes NULL and the batch commits.
- `remac_rows_pg`: the §6.10 rotation path against PostgreSQL (one transaction per table, guard exception, CAS).
- `control_mac_tamper_pg`: as owner (triggers disabled), edit a grant's `resource_constraint`, a schedule's
  `task_text`, a skill's `enabled` and an approved approval's `call_digest` directly in SQL → the grant is omitted by
  `GrantStore::candidates`, and the stored MACs no longer verify against the §6.10 digests of the edited rows; a
  skill's `body` and its manifest's `project` edited with `content_digest` and the MAC left alone → the MAC still
  verifies, and spec 12 §14's `SkillDigest` recomputed from the row read back differs from `content_digest` (the
  check spec 12 §17.6 adds).
- Concurrency: `chain_append_8_concurrent_gapless`, `message_seq_concurrent_gapless`, `decide_race_one_applied`,
  `park_vs_decide_race`, `pause_race_first_wins`, `reserve_race_respects_limit`, `once_grant_race_one_use`,
  `admit_tick_serializes_concurrent_ticks` (two connections admit two ticks of one `overlap = 'skip'` schedule at
  once: exactly one run row), `cancel_vs_executing_race` (`request_cancel` and an `Executing` CAS on two
  connections: either the marker commits before the cancel or the CAS fails with `run_cancelled`, never both),
  `outbox_two_consumers_no_double_claim`, `outbox_late_commit_not_lost` (tx A inserts, tx B inserts and commits,
  consumer drains, A commits, consumer drains again → both delivered) [research: priorart B3c],
  `outbox_version_monotonic_per_entity`.
- Probes as tests: `set_null_column_list_on_composite_fk`, `generated_tsvector_column`,
  `fk_cascade_and_set_null_without_child_privileges`, `identity_insert_sequence_privilege`, `row_column_name_unquoted`,
  `raw_sql_multi_statement_in_tx`.
- Lexical: pre-analysed terms match under `simple`; exact keys (hex SHA, file path) rank first; open-only filter;
  `delete_generation` removes every document of the generation.
- GC: each §11 rule deletes exactly the eligible rows; audit rows, notes and outbox untouched.

## Out of scope for v1

- Row-level security and multi-member workspaces (roles `admin`/`operator`/`viewer` exist in the CHECK but no code
  path creates them).
- Table partitioning (§11).
- Down migrations.
- A ClickHouse-side copy of audit events (only checkpoints are exported).

## Decisions taken in this spec

- One migration set of 9 files in `daromadar-store-pg/migrations`, own migrator (not sqlx's migration table), per-schema
  advisory lock key `hashtextextended('<schema>._migrations', 0)` nested inside spec 10's outer orchestration lock;
  grants only from the generic engine rule of §4.3 (applied to every engine schema in use; engines ship no grant
  routine, resolution A14) plus a re-applied `grants.sql`; no `ALTER DEFAULT PRIVILEGES`; roles in a one-time
  `bootstrap.sql` issued by `daromadar init --db-admin-url` or printed by `daromadar db bootstrap-sql`. The
  `bootstrap.sql` renderer takes the database name (default `daromadar`), so `daromadar restore` creates and prepares
  its staging database `daromadar_restore_<ts>` with the same ACLs and role settings before the live database is
  touched; role creation stays conditional on the roles being missing (spec 10 §10.3).
- Startup follows spec 10's `db.migrate_on_start`: default `"check"` (behind → exit 78, `serve` never runs owner DDL),
  `"auto"` opt-in; a database ahead of the binary always refuses (spec 10 `SchemaTooNew`).
- Four tables added to brief §4b: `memory_lexical_docs` and `memory_index_generations` (spec 15 D2),
  `sandbox_volumes` (spec 06 persistent-volume taint) and `schedule_ticks` (serialised tick admission). 30 tables in
  total.
- Cron tick admission is one store method, `ScheduleStore::admit_tick`, that locks the `schedules` row, reads the
  schedule's runs and ticks, decides `overlap` / disablement / `end_at_ms`, creates the run and records the tick in
  one transaction, so two concurrent ticks under `overlap = 'skip'` start at most one run; `enqueue_tick` first
  inserts the tick `pending`, `overlap = 'queue'` waits FIFO by `tick_ms` (`Wait` writes nothing) and skips past
  `schedule.max_queued` pending ticks; `schedule_ticks` records each decision (`pending` / `started` / `skipped`) for
  replay, and settled ticks are deleted after a fixed 30 days.
  `schedules.end_at_ms` (cron only) stores spec 16's `end_at`; `overlap` and `end_at_ms` are immutable and join the
  schedule MAC as fields 15 and 16; `last_tick_outcome` adds `skipped_expired` and `skipped_queue_full`.
- Authentication rows (`console_credentials`, `console_sessions`, `api_tokens`) carry `auth_mac` under `K_auth`
  (`<data>/auth-mac.key`, spec 14 INV-22), not `K_ctl`, so login works while sealed; §6.11 fixes the envelope
  `daromadar.auth-mac.v1` and the three row digests. The store never holds `K_auth`: the console layer passes the MAC
  in and verifies the MAC and joined role the lookups return. Revocation, last-use, lockout and idle-expiry columns
  are not covered (R-07).
- A `once` grant names its call (`grants.once_call_id`, spec 07 `GrantScope::Once.call_id`, grant_digest tag 18,
  FK to `tool_calls`); `consume_once` requires `once_call_id = $call`, and `consumed_by_call_id` can only be that
  call, so a sibling call with the same `call_digest` neither consumes nor is discharged by it.
- Cancellation fence: `transition_call` refuses `Allowed` / `Executing` for a cancelled or terminal run
  (`StaleState { entity: "run_cancelled" }`) and, on the in-turn path, for an attempt that is not the newest live
  one with an unrevoked token (`"attempt_ended"`), under the run lock before the basis; `request_cancel` also moves
  `allowed` calls to `failed(interrupted)`; `begin_turn` refuses a cancelled or terminal run (`StoreError::Closed`,
  a new variant); `runs.engine_cancelled_at_ms` with `runs_cancel_undelivered` / `mark_engine_cancelled` makes the
  zaamin `cancel_run` call reconciled like the engine start; `runs_missing_engine_start` skips cancelled runs.
- `repair_orphan_executing(run, calls, now, emit)` repairs only the listed calls still `executing` (the runtime
  lists those without an `InflightCalls` entry), skips listed ids that settled meanwhile, and never touches an
  unlisted row.
- `turns.step_result` stores the `TurnStep` that `turn:{n}` returns (spec 12 §4.2 step 10), written by `end_turn`
  and required for every started `finished` attempt, so recovery (spec 12 §10.1 step 4a) returns it for an attempt
  that already finished instead of running the turn a second time.
- `runs.vendor_session` has one writer, `end_turn` (`AttemptEnd.run_vendor_session`, spec 05 `VendorSessionRef`);
  `RunStore::set_vendor_session` is removed. Claude token fields stay `PerProcess` until probe P-CL-05 passes (it
  passed on 2026-11-30: they are `CumulativeSession`, spec 05 §9.2).
- Redaction is repeatable: `messages`, `tool_calls` and `notifications` carry `redaction_no`, and content changes
  only together with `redaction_no + 1`; `audit_payloads` may be purged again with a larger `purge_seq` (spec 08
  §5.4). `redact_matches` takes value-free `RedactRow`s (byte ranges plus a SHA-256 CAS of the scanned string) and
  reports stale rows instead of failing the batch. Notifications gain `redacted_at_ms` / `redaction_reason`; their
  `body` changes only by redaction.
- One `memory_review` notification per run (partial unique index); a later quarantine marks it unread again.
- Purge blanks `provenance.source.url` with `jsonb_set(…, false)`, so a provenance source without a `url` key keeps
  its shape.
- Auxiliary budget reservations carry `aux_key` (spec 07 §12.3), exactly one of `turn_id` / `aux_key` is set, and
  `settle_orphans(scope)` closes `Attempt`, `Aux` (except `live`) or `AllOpen` rows.
- No CHECK regex uses a repetition bound above 255 (PostgreSQL RE_DUPMAX); `approvals.egress_origin` checks its
  300-character authority limit with `length(split_part(…))`, tested statically and in the constraint catalogue.
- `provider_profiles.init_baseline` for codex also records the per-model catalog entries `models[]` (spec 05 §6.5);
  probe P-CX-14 decides their content.
- `policy_versions`, `provider_profiles` and `provider_status` are installation-wide (no `workspace_id`), following
  spec 07 (one policy for all workspaces) and spec 05 (one profile per vendor per installation).
- `provider_status.quota_window` (spec 05's `window`, renamed because it is a SQL keyword) with the value `provider`
  for provider-wide states (spec 05 §10.1); `source` is spec 05's `RlSource`, nullable, NULL for changes that do not
  come from a vendor signal (the earlier extra value `daemon` is dropped); `utilization` is `double precision` (f64).
- No foreign key crosses a schema; engine links are id values or names plus reconcilers. silsila namespaces are
  resolved by name per spec 15, not keyed by `workspace_id`.
- Every run (interactive, API, scheduled, followup) is created daromadar row first, then zaamin start with the
  caller-chosen `run_id` (spec 01 `StartOptions.run_id`), then `mark_engine_started`, with a reconciler. Scheduled and
  followup runs come from spec 12's `scheduled_task` / `followup` workflows through `RunService::start` with
  `client_request_id = "sched:<schedule_id>:<tick_ms|due_at_ms>"`.
- Derived runs inherit taint and trusted origins inside `create_run` (parent run, or the schedule's
  `taint_at_create` / `trusted_origins_at_create`); they do not inherit `workspace_origins`.
- Resolution B11 is stored as `runs.workspace_origins` (only grows, workspace traffic only), written by the new
  method `record_workspace_connection`, which also commits the run's and the project volume's `FILE_FROM_NETWORK`
  in the same transaction (spec 06 §6.6 requires that atomicity); the origin is recorded only when the run was clean.
- Resolution B9: `sandbox_volumes` gets `marked_trusted_at_ms` / `marked_trusted_by_actor_id` and the method
  `mark_volume_trusted`; the guard trigger allows a taint decrease only as an owner clear to 0.
- Resolution B7: `control_mac` columns on `policy_versions`, `grants`, `approvals`, `schedules` and `skills`, using
  spec 07 §9.5's `ControlMacKey` / `MacStatus` and MAC envelope (`daromadar.control-mac.v1` over table name + row
  digest). This spec defines the row digests `daromadar.approval-decision.v1`, `daromadar.schedule.v1` and
  `daromadar.skill.v1` that spec 12 §17.6 delegates here. Digests cover immutable authority columns only, except
  skills, whose `enabled` / approval columns are the authority. Nothing authority-bearing is written while sealed:
  grants, non-built-in policy rows, Allow* decisions, schedules and skill approvals require a MAC (CHECKs), and the
  store re-MACs a row only in host-root rotation: `control_rows` + `remac_rows` (one transaction per table, CAS on
  the old MAC, rows that verified `Valid` under the previous key only, audit `control.mac_rekeyed`), allowed by the
  guard triggers through `daromadar.remac_only` under `SET LOCAL daromadar.remac_table`; the app role gets column
  `UPDATE (control_mac)` on `grants` and `policy_versions` for it (spec 07 §9.5). Replay of an earlier state of an
  uncovered (narrowing) column is a residual risk.
  While sealed, authority-creating writes fail with `StoreError::KeyUnavailable` (mapped onto spec 07's
  `KeyUnavailable`; spec 09 answers `423 vault_sealed`); narrowing writes need no MAC.
- Resolution A15: no event table; console resume uses `messages.seq`, a per-run `change_seq` on `turns` and
  `tool_calls` as row versions (allocated from `runs.last_change_seq`, read with `rows_changed_since`), and the audit
  chain `seq` (§9.5).
- Resolution A2: `turn_by_mcp_token` accepts attempts in `starting`, `running` and `paused`, and returns `TurnAuth`
  (§12), which carries the run's `actor_id` and the attempt's provider so spec 16's `TurnBinding` is built without a
  second query.
- `grants.source_approval_id` is NOT NULL, immutable and has no foreign key (it is in `grant_digest`, tag 17; a
  `SET NULL` after run GC would break MAC verification of permanent grants); the insert trigger checks that the
  approval exists, is in the workspace and is `approved`.
- `runs.kind` and `turns.tool_less` are dropped: `tribunal_review` writes no `runs` or `turns` rows (spec 12 §9.5,
  D-10). `runs.actor_id` is the workspace owner for every run, scheduled and followup included (spec 12 D-39), and is
  immutable.
- Volume taint has no store method of its own: it is written in the `executing` transaction of the tainted write
  (`transition_call`) or by `record_workspace_connection` (spec 06 §12.2); `add_volume_taint` is removed.
- `memory_notes`: no in-place status change except the ticketed purge, which also blanks `tags` and
  `provenance.source.url` and records `purge_audit_event_id` equal to the purge ticket (spec 15 §12.6).
  `memory_index_generations`: one graph cursor per silsila namespace, `collection_spec` (+ SHA-256), `backend_id`,
  `graph_store_id`, `failed_code`; collection names follow spec 02's `CollectionName`; `model_id` up to 256 bytes and
  `dims` up to 4096 (spec 02 §4).
- `audit_checkpoints.public_key` joins the set-once signature group (spec 08 §7.2); `audit_payloads` sets all five
  purge columns together, including `purged_by_actor_id`; `audit_events.event_type` uses spec 08 §3.1's regex.
- Resolution B2: nothing in `daromadar.*` depends on zaamin rows after run termination (§10.4).
- Composite `(workspace_id, id)` foreign keys on every tenant reference; composite FKs also pin approval→call digest,
  payload→event hash and checkpoint→event hash.
- PostgreSQL guard triggers duplicate the Rust state machines (defence in depth; same tables tested by the drift test).
- The call-ledger table and `call_transition_ok` are generated from spec 12 §5.2: `allowed → done` only for `read`;
  no `approved → done` for any class; `approved → failed` for spec 07's `Blocked` / `BindingChanged`
  (`reeval_blocked`, `binding_changed`); `approved → pending_approval` for `NeedsNewApproval`; an inline re-check
  failure found before the `Allowed` commit is `requested → denied(policy_recheck)`, and any failure after it (the
  `Executing` CAS refused: stale basis exhausted, once-grant consumption failed, audit head mismatch) is
  `allowed → failed(reeval_blocked)` (spec 12 D-8, D-47); no `allowed → denied`; run cancel denies `requested` calls (`deny_source =
  run_cancelled`); an abandoned `allowed` call fails (`interrupted`); no `requested|allowed → cancelled` and no
  `approved → denied`. `deny_source`, `reject_source` (`owner` only) and `fail_kind` equal spec 12's `DenySource`,
  `RejectSource` and `CallFailKind`.
- `decide_approval` changes only `approvals` and `grants`; `settle_approval` moves the ledger from
  `pending_approval` according to the approval row and evaluates no policy (`Settlement::{Execute, OwnerRejected,
  Expire, Cancel}`); the execution re-check runs in the inline waiter or in `exec:{id}`, whose outcomes are stored by
  `transition_call` (`Executing` / `Failed` / `Denied` carry the re-check stamp) and, for `NeedsNewApproval` after
  `approved`, by the new method `reapprove_call`.
- `runs.fail_kind` (not `error_class`) holds spec 12's ten `FailKind` values exactly (incl. `integrity_check_failed`);
  `tool_calls.deny_source` includes `audit_integrity` (resolution B6); `notifications.kind` includes `run_cancelled`
  and `breaker_open` (spec 12 §17.2), and `provider_certified` (spec 05 §4.10).
- `provider_profiles` has spec 05 §4.10's columns (`kind`, `binary_path`, `terms_quote_set_version` included) plus
  this spec's `profile_dir`, `credential_handle`, `config_snapshot`, `config_digest`, observed `cli_version` /
  `binary_sha256`, login, context-window and self-test columns (`last_failed_canary_report` included); `transport` is derived from `kind` and not stored.
  `credential_handle` is required for `oauth_token` and for `api_key` on `agy_cli` and the API kinds, and must be NULL
  for `api_key` on `claude_cli` / `codex_cli`, where the vendor's own login stores the key (spec 05 §4.10, decision 4).
- Approval kinds `tool`, `egress`, `budget` in one table; egress cards have no promise and are unique per pending
  (run, origin); only an enabled owner actor can decide an approval or create a grant (trigger).
- Egress cards leave `pending` without a workflow: `create_approval` expires a card past its deadline before
  inserting its replacement, `expire_stale_egress_cards` (index `approvals_egress_deadline`) runs from spec 12
  §10.3's periodic reconciler, and `set_run_status` to completed / failed cancels the run's pending cards with
  `close_reason = run_finished` (`approval.cancelled.reason_code` `run_finished`, spec 08 §4.4).
- `create_approval` of kind budget is idempotent for a replayed `turn:{n}`: a pending budget approval of the run
  with the same `budget_threshold` is returned as `Existing` without `emit` (spec 12 §4.2 step 2).
- `RunStatusChange` carries `wait: Option<WaitRef>` (spec 12's `set_status(run, st, wait)`): `runs.wait_key` is the
  exact promise or timer name, required exactly for waiting statuses; a waiting status may be rewritten with a new
  key; wakers resolve `wait_key` and never derive it.
- The "followup has a parent" rule is an insert-only branch of `runs_guard` (now `BEFORE INSERT OR UPDATE`), not a
  CHECK, so retention GC can delete a parent run and let the FK null the child's `parent_run_id`.
- `LedgerStore::orphan_executing_calls` and `repair_orphan_executing` close `executing` rows of terminal runs (and
  in-turn ones of ended attempts, the last entries of this list) with
  the abandon class mapping (spec 12 §10.3, crash case C20). The runtime repairs only calls with no entry in its
  process-wide `InflightCalls` registry (spec 12 §6.1 / §10.3; it replaces the `ExecRegistry` and outlives the
  attempt's `AttemptRegistry` entry), so a dispatcher-path handler still running after a run cancel keeps its row
  and its result (spec 14 INV-09, SEC-EFF-05).
- `CallTransition::Executing` carries a `RecheckBasis` (run taint, `tainted_at_ms`, origin-set lengths, discharging
  grants) that the store compares under the run lock; a difference is `StaleState { entity: "recheck_basis" }` and
  spec 12 §7.5 retries (spec 07 §13.4 step 3, spec 16 §7.4).
- Audit head detection inside a store transaction follows spec 08 §6.4: the tracker adopts a head only after
  commit, the hold starts at detection, and a detecting transaction never commits an `Effect` call's `executing`
  marker (`StaleState { entity: "audit_chain" }`, detection committed alone).
- `set_skill_enabled`'s `emit` is `skill.enabled_changed` (spec 08 §4.9).
- Attempts may go `starting → paused` (`turn_state_ok`, §7.2): the MCP token is accepted from `begin_turn`
  (resolution A2), so an Ask after the inline wait, `ask_user` or a sealed vault can pause an attempt before
  `Spawned` is processed. A later `mark_turn_running` on a paused attempt records `provider_pid` / `running_at_ms`
  only and keeps `paused`; on an ended attempt it is a no-op.
- `end_turn` takes this spec's `AttemptEnd { outcome: AttemptOutcome, .. }` (not spec 05's harness `TurnEnd`);
  `AttemptOutcome` adds `NotStarted` (`turns.outcome = 'not_started'`, spec 08 `turn.finished.end`) for an attempt
  whose budget reservation was rejected: only from `starting`, usage `unavailable`, no `turns_used` increment, no
  `llm_turns` outbox row.
- `turns_used` (spec 07 §12.2 `turn_count`) is no longer "+1 for attempt 1 only", which missed every turn whose first
  attempt crashed (one free turn per reclaim): `end_turn` adds 1 when the outcome is not `not_started` and no other
  attempt of the same `(run_id, turn_no)` already ended `finished` with a started outcome; abandoned attempts never
  count, so each turn counts once when its final attempt ends; nor does `interrupted` without a sent prompt (spec 12
  §18, contract `turns_used_counts_turn_after_abandoned_attempt`). `end_turn` on an already `finished` attempt is a
  no-op.
- `decide_approval` writes `approvals.settled_at_ms = DecideApproval.now`, the value the runtime put into the §6.10
  approval-decision digest (field 11), and compares the deadline with `db_now_ms()` separately, so a stored Allow*
  row re-verifies `Valid`.
- `request_cancel` also cancels the run's open `ask_user` questions (`question.cancelled { reason_code:
  run_cancelled }`) and sets `promise_resolved_at_ms` on every unresolved approval and question promise of the run,
  so the promise reconcilers do not retry promises of a terminal run; `answer_question` on a terminal run returns
  `Closed`; `settle_question` emits `question.expired` / `question.cancelled` (spec 08 §4.3).
- The `engine_terminal` repair (§10.4, spec 12 §10.3) applies only to runs with `engine_started_at_ms` set; runs
  without it are only started by the `runs_missing_engine_start` reconciler.
- The skill MAC binds `manifest` and `body` through `content_digest`; spec 12 §17.6 recomputes the skill digest from
  the stored columns (§6.10), so the store returns `manifest` and `body` exactly as stored.
- `control.mac_rekeyed` is a spec 08 §4.4 `sys/tx` event (every workspace chain, daemon actor, one per table per
  rotation), appended by `remac_rows`.
- Approval, question and MCP-token deadlines are written and compared with the store clock (`db_now_ms()`).
- The per-attempt MCP token hash stays on `daromadar.turns` (with `mcp_token_revoked_at_ms`), minted by the runtime in
  spec 16's `dmcp_` format, verified through `daromadar_types::dispatch::TurnCredentials` (spec 16 §4.2) with an
  in-memory cache over `turn_by_mcp_token`, so revocation is visible to every component and survives a restart
  (resolution A2).
- Grants store spec 07's `GrantConstraint` as canonical JSON (`resource_constraint`) plus `taint_snapshot`,
  `soft_threshold` and `uses_remaining`; matching runs in Rust on the decoded value.
- Budgets: spec 07's `BudgetStore` is the only budget trait; one reservation per attempt (`open → reconciled |
  released | charged_unknown`); `runs.consecutive_unknown_usage` added; unknown usage of a crashed attempt or
  auxiliary call is charged at the reserved amount by `settle_orphans` (attempt, auxiliary-key, or startup-wide
  scope).
- `ControlStore` sub-traits: tenancy, runs, turns, transcript, ledger, approvals, schedules, skills,
  `ArtifactRecordStore` (renamed so it does not collide with spec 16's `daromadar_tools::ArtifactStore`),
  notifications, volume trust, maintenance; plus spec 07's `GrantStore`, `BudgetStore` and `PolicyVersionStore` as
  supertraits. `Emit` carries spec 08's `NewAuditEvent` and `OutboxRecord`.
- Turns carry spec 12's attempt state, first-wins pause reason, provider pid and session mode, and no untrusted-wrapping
  nonce (fresh per rendered result and never stored, spec 12 D-32 / spec 16 §6.3); usage
  columns use the GenAI names `cache_read_input_tokens`, `cache_write_input_tokens`, `reasoning_output_tokens`, with
  per-field sources in `usage_field_sources`.
- Transcript kinds are spec 12's; tool calls are not copied into `messages`; one `turn_input` per turn, one `summary`
  per covered range, one question and one answer per `ask_user` call.
- `ask_user` question id = `notification_id`; promise `answer:<notification_id>`; the question notification stores the
  `ask_user` call as `source_call_id`.
- Notifications carry an immutable trust label (`owner` / `daemon` / `untrusted`) and the run's taint at creation.
- Schedules have `kind` (`cron` / `once` / `followup`), `overlap`, `due_at_ms`, and dedupe on `origin_call_digest` per
  workspace (spec 12 §15's key), with `created_by_call_id` kept as a reference.
- `schedules.schedule_id` is daromadar's own id, not the zaamin cron id: spec 01's `ScheduleSpec` has no id field and
  `RunAdmin::schedule` returns the id it upserts by name (`daromadar:<schedule_id>`). Cron rows store that id in the
  new set-once column `zaamin_schedule_id` (CHECKs: cron only; required once registered), written by
  `mark_schedule_registered(id, zaamin_run, zaamin_schedule, now)` and used by cancel / disable, so a cancelled cron
  schedule stops ticking in the engine.
- Audit DDL is spec 08's: JSONB payloads purged by redaction with `purge_seq`; checkpoints keyed by `checkpoint_no`,
  chained by digest and signed later when the vault was sealed.
- Outbox rows have an identity `id` (ClickHouse version), `event_id`, `target`, `entity_id`, `row`; claims order by
  `id`; retention and dead-letter limits are spec 08's.
- Memory DDL is spec 15's: note statuses, kinds, `MemoryTrust`, provenance JSONB, `tx_from_ms`/`tx_to_ms`, one ticketed
  purge transition, pre-analysed lexical documents under `simple` only, jobs keyed by
  `(workspace, generation, item_kind, item_id, revision, model_id)`.
- `console_sessions` stores no CSRF material; `api_tokens.kind` is `local_cli` | `device`; column names `phc` and
  `expires_at_ms` are kept and spec 09 refers to them.
- Skills store their manifest and body so a run's pinned digest stays resolvable after file edits.
- All id newtypes, including `SessionId`, `ApiTokenId`, `CredentialId`, `PolicyVersionId`, `SkillId`, `ScheduleId`,
  `NotificationId`, `ReservationId`, `MessageId` and `ChainId`, live in `daromadar-types`.
- `daromadar-store-pg` depends on `daromadar-policy`, `daromadar-providers`, `daromadar-memory`, `daromadar-audit`
  and `daromadar-otel` to implement their store traits (requested in spec 00's DAG). The HMAC itself is computed in
  the daemon's `ControlMacKey` implementation (spec 07 §9.5), so neither store crate needs `hmac`.
- Calendar days stored as `text` `YYYY-MM-DD` (no SQL `date`, no sqlx time feature).
- App role: empty `search_path`, `statement_timeout = 30s`, `idle_in_transaction_session_timeout = 60s`.
- No partitioning in v1; retention by indexed deletes; runs kept forever by default; retention keys are unit strings.
- New `xtask` subcommand `schema-snapshot`.
- Duplicate calls (step P, 2026-11-30, F2 and F3; spec 12 D-72): `LedgerStore::call_by_vendor_id` is the lookup before
  `bind`; `insert_call` returns `Duplicate` with the stored row and writes nothing, and the dispatcher, not the store,
  compares tool and arguments. `tool_calls_vendor_dedupe` and the 200-character limit stay (spec 16 §7.4
  accepts at most 128 bytes from Claude; `api:*` ids keep the wider limit).
- Stop order (step P, 2026-11-30, F3 and F5; spec 12 D-70): the store's fence and the durable token revocation are
  unchanged; `revoke_turn_token` now follows the first signal of every stop and is retried. It is called for `api:*`
  attempts too, so the CHECK that tied `mcp_token_revoked_at_ms` to a token hash is gone: the column means "attempt
  closed to admission". `turns.stop_violation` and `turns.stop_refusal` keep a
  violation and a refusal across a crash, both if both happened (spec 12 D-78). `abandon_turn` settles the provider side
  of a `stop_violation` in its own transaction, because the process that saw it may have died before it wrote the
  status. `executing → failed(interrupted)` for a proven non-start uses an edge and a `fail_kind` that already existed.
- `CallTransition::Denied` / `Done` / `Failed` carry `receipt`, and `end_turn` applies receipt rule (d) by `outcome` or
  `end_kind` (spec 12 D-74).
- `insert_call` refuses an attempt that is finished, abandoned or revoked (spec 12 D-70), so no row appears after the
  turn's outcome was derived.
- `tool_calls.executing_from` (new column) records which edge committed the marker. The orphan repair uses it to cover
  in-turn `executing` rows of ended attempts in live runs without touching a row of an open `exec:{id}` (spec 12 D-76).
- `set_run_status` to failed closes every pending approval, `pending_approval` / `approved` call and open
  question of the run, not only egress cards: a refusal ends a run that may have them (spec 12 §3.2, §4.4 rule 2).
- Run fence (spec 12 D-82): §7.1. `record_question` ends its call itself (spec 12 D-79), so neither `abandon_turn` nor
  the orphan repair needs a result built by this crate (R12a).
- Receipts (spec 12 D-86, D-87): a result beyond the receipt share is an artifact found by `source_call_id` and label
  (`artifact_for_call`), so
  `tool_calls` is not touched. `AttemptEnd.delivered` is the only way that a required receipt is cleared, and the
  guard lets `receipt_turn_no` go back to NULL when the turn that reported it failed. No column is added.
- Questions (spec 12 D-89): one per `(run_id, turn_no)`, decided in `record_question` under the run lock; a post-turn
  `ask_user` writes no `turns` row.
- A late parent result (spec 12 D-85): `create_run` still copies the parent's taint; `add_run_taint` before the first
  prompt covers what the parent committed after that.
- `vendor_call_id` of an API call is `r{i}:{id}` or `r{i}#{k}` (spec 05 §8.1), at most 140 characters of ASCII; the
  column, its CHECK and `tool_calls_vendor_dedupe` do not change.
- F1 to F7 above are listed in spec 11 decision 55. No column stores `turn.finished.gate` (spec 08 §4.2); it is audit
  only, so its new values need no CHECK here.
- First cut of M2 (2026-12-04; spec 11 decision 64). Owner decisions 8 ("Recommended cut (Recommended)") and 10
  ("Accept the bundle (Recommended)"; the bundle's items that touch this spec: the `ControlStore` sub-traits grow by
  milestone, §12 "By milestone", and all nine migrations at M2). Tests (spec 11 G3): `derived_run_inherits_taint`'s
  continuation and followup variants move to `m4-runtime`, because no derived run can be created before it (spec 12
  §3.3); the assertions that a mutation inserts the outbox snapshot the runtime would pass move to `m4-telemetry`,
  which adds the producers, while the store's insert of a caller-supplied record stays at M2, and the outbox consumer
  cases run with the consumer side at `m4-telemetry`; the cases of a later sub-trait move with it, and the cases of
  features that later milestones build run with them (spec 11 §3.4 "Placed later").
  `migrate_from_empty_matches_snapshot` always writes the actual catalogue dump under `CARGO_TARGET_TMPDIR`, which
  `cargo xtask schema-snapshot` copies over the snapshot, so no new integration variable is needed (spec 11 §3.1).
  No DDL changes.
- Interface fixes found while planning M2 (2026-12-04; spec 11 decision 65; no owner choice, each item restates or
  tightens a mechanism). (1) §6.11: the store returns `auth_mac` and the joined role verbatim and never verifies; the
  daemon's `AuthStore` adapter holds `K_auth` and verifies, as spec 09 §6 already said (this spec had named "the
  console layer"). The three row digests, the `daromadar.auth-mac.v1` envelope and their vectors move to
  `daromadar_types::auth_mac` (spec 00 §15.7), so the daemon and every test compute them with one implementation.
  (2) §12: `BootstrapWorkspace`'s owner credential is optional, because M2's `init` sets no console password (spec 10
  §6 step 6); `m7-console` adds the credential to an existing workspace idempotently. (3) §12, §13:
  `TenancyStore::touch_api_token`, which spec 09's `AuthStore::touch_token` needs, writes `last_used_at_ms` only.
  (4) §12: the `AuditError` → `StoreError` mapping replaces spec 08 §6.3's `ControlStoreError::Audit`, which no type
  defined; an integrity hold keeps spec 08 §6.4 rule 3's `StaleState { entity: "audit_chain" }`. (5) §12:
  `AttemptEnd.usage` is `daromadar_types::usage::Usage` (spec 00 §15.3), the one usage type. (6) §3.3: this crate
  exports `PgPool`, `PgConfig`, `connect_pool`, `OuterMigrationLock`, `run_bootstrap` and `apply_engine_grants`, so
  the daemon and the CLI never name `sqlx` (spec 00 §3.3, spec 10 §5.4); its `SchemaStatus` is renamed
  `SchemaVersion`, because spec 10 §5.4 has a `SchemaStatus` of its own. (7) Tests: `check_regex_bounds_within_re_dupmax`
  is an `xtask` fast test over every crate's migrations, because no single crate owns them; `auth_row_digest_vectors`
  runs in `daromadar-types`; mem impls are always compiled, while the contract macro and `force_call_state` are
  `test-util` only (spec 00 §3.4); the row-inspection and tamper helper is this crate's `test-util` module, which
  `daromadar-daemon` re-exports for the CLI's tests; integration tests clone a migrated template database (spec 11
  §5.4). No DDL changes. INV-22 is unchanged: no `Caller` comes from a row whose `auth_mac` fails; only the text now
  names the one component that checks.
- The §6.8 probe on the generated `tsv` column is settled `confirmed` (2026-12-04, PZ-13-6; spec 11 decision 67).
  PostgreSQL 18.7 runs the DDL as written and refuses the one-argument `to_tsvector` and a run-time `text` →
  `regconfig` cast with "generation expression is not immutable". PostgreSQL 16 declares `to_tsvector(regconfig,
  text)` immutable, and its manual (§5.3, §12.2.2) shows the same kind of stored column. `STORED` stays explicit:
  PostgreSQL 18 makes a generated column without it virtual, and the GIN index is built on the stored `tsv`. The
  marker no longer carries spec 15's tokenization question, which has its own probe (spec 15 §12.4). M2 builds
  `0008_memory.sql` (owner decision 10, "Accept the bundle (Recommended)", put all nine migrations in M2), so the
  probe gains the consumer `M2`. No DDL changes.
- Fixes from a second check of the M2 spec changes (2026-12-04; spec 11 decision 68). (1) §12: owner decision 10
  ("Accept the bundle (Recommended)") says that the blanket `ControlStore` grows by milestone and that a second
  maintenance trait arrives at M4, but §12 still gave only the v1 trait, so the M2 shape had to be guessed. The new
  "By milestone" paragraph gives the M2 blanket; `MaintenanceStore` keeps `db_now_ms` and `schema_status`, and
  `gc`, `consistency_report`, `redact_matches`, `control_rows` and `remac_rows` form `HousekeepingStore`, each
  method arriving with the worktree that builds its feature (`m4-policy` for the re-MAC, `m4-telemetry` for the leak
  purge, the retention GC at M4); `ScheduleStore`, `SkillStore` and `VolumeTrustStore` join with
  `m4-vault-wiring`, `m4-runtime` and `m5-sandbox`, each with its contract cases in one branch.
  `consistency_report`, which no spec calls, goes with the retention GC. The v1 trait and every method are unchanged;
  `ControlStore::remac_rows` and `ControlStore::redact_matches` still name the v1 blanket. No DDL changes.
  (2) §13: the `ProviderStateStore` row says that `save_profile` writes the whole row after a `load_profile` and
  appends `provider.terms_acknowledged` when it changes the terms columns, as §6.2 and spec 05 §14.5 say; it named
  only `provider.status_changed`.
- Fixes from a third check of the M2 spec changes (2026-12-04; spec 11 decision 69). Tests, placement: the one-shot
  variant of `derived_run_inherits_taint` runs at `m4-runtime`, which builds one-shot `at_ms` schedules (spec 11
  §3.6), not at `m4-vault-wiring`; the cron variant stays there. No DDL changes.
- Fixes from a fourth check of the M2 spec changes (2026-12-04; spec 11 decision 70; no owner choice). §12: the M2
  traits held methods and approval kinds whose features arrive later (`expire_stale_egress_cards`, the egress and
  budget kinds of `create_approval` and its run fence, the egress-card close in `set_run_status`,
  `record_workspace_connection`), while their contract cases already ran with those features. M2 would have had to
  build them with no test or change a frozen trait. Of the two routes, implementing them at M2 untested or letting
  them join with their worktrees, this spec takes the second, as it already does for whole sub-traits: each joins
  its trait in `m5-egress` or `m4-policy`, with both stores and the contract macro in one branch (spec 11 §4 W5).
  M2 builds fewer paths and none of them is looser; the migrations and the v1 trait are unchanged. Spec 12 §10.3's
  reconciler names the milestone of the egress expiry.
- Fixes found while building M2 (2026-12-04; spec 05 decision 88; no owner choice). (1) §13, §14, §6.2: spec 05
  §4.10 stores a certification and its status change in one transaction, and spec 08 §4.6 writes
  `provider.version_certified` in it, but the four `ProviderStateStore` methods could not do that, and the event's
  `owner_accepted`, `actor_id` and `via` are in no column. The new fifth method `certify(row, event, now_ms, fact)`
  saves the profile row, applies the status event and appends the event from the caller's fact in one transaction,
  or writes none of them; §13 gives its row and §14 lists it. (2) §12 `abandon_turn`, §13 and Tests: the trait said
  that a `provider` row already `uncertified` for a violation "is unchanged", while spec 05 §10.3 lets a new
  violation move `observed_at_ms`, so that a canary which failed before it is due again (spec 05 §4.10 (c)). Spec
  05's rule stands: state and class stay, `observed_at_ms` moves to `now`, and since that is not a state change, no
  `provider.status_changed`, no outbox row and no NOTIFY are written, as spec 05 §10.3 now states too.
  `abandon_after_stop_violation_decertifies` checks it. No DDL changes. Neither fix weakens a rule: (1) makes an
  existing atomicity rule implementable, and (2) can only make a canary due again.
- Fix found while building M2's wave 3 (2026-12-23; no owner choice). §12's `CallTransition::Done` comment and
  §13's `transition_call` row said that `Done` also writes `runs.consecutive_tool_errors`, while §13's own
  `record_tool_outcome` row, spec 12 §6.2 step 8 and spec 07 §12.6 make `BudgetStore::record_tool_outcome` its only
  writer: it runs after the `Done` commit, classifies the result by spec 16 §6.6's status (which `Done` does not
  see) and needs the `BudgetConfig` that `Done` does not carry. Both writing would count every tool error twice and
  open the breaker early. `Done` now writes only `runs.taint` among the `runs` columns. No DDL change; the breaker
  rule of spec 07 §12.6 is unchanged.

## Changes from the Gemini draft

- Gemini spec 00 put all engines' SQL in one `migrations/postgres/0001…0005` directory and named
  `0005_munshi_control_plane.sql` without any content; replaced by per-crate migrations, one schema and one
  `_migrations` table per crate family, and the full DDL above [consult: codex Part 1, 00 Major] [consult: codex Q19]
  [consult: agy Q19].
- Gemini spec 08 `munshi_audit_chain` (`SHA256(prev || seq || …)` without delimiters, single global chain, no head lock,
  payload inside the hashed row) → per-workspace chain with a locked head row, canonical encoding (spec 08), separate
  redactable `audit_payloads`, `audit_checkpoints` for externally anchored heads [consult: codex Q15] [consult: agy Q15]
  [consult: agy Q19].
- Gemini spec 09 "every table across zaamin, suraagh, silsila, tijori, munshi-policy and ClickStack requires
  workspace_id and actor_id" → tenancy is enforced in the `daromadar` schema with composite foreign keys; engines keep
  their own tenant keys per their specs; actor ids appear only where an action is attributed
  [consult: codex Part 1, 09 Major] [consult: codex Part 1, 03 Major].
- Gemini spec 09 roles `Admin/Operator/Viewer` kept only as reserved CHECK values; v1 has one owner and one daemon actor.
- Gemini spec 08 non-nullable usage counters → nullable columns with usage sources [consult: codex Part 1, 08 Major]
  [consult: agy Part 1, CLAUDE.md blocker] [research: claude Q2b].
- Gemini spec 07 `AlwaysAllowScoped` appending Cedar permit text → rows in `grants` (brief §4), and authority-bearing
  rows (grants, approval decisions, schedules, policy versions, skill enablement) carry a vault-keyed MAC so a
  database writer without the vault cannot mint authority (resolution B7, spec 14 R-07).
- Gemini spec 02/03 `seq_no > watermark` tailing → state-based outbox claims [research: priorart B3c].
- Gemini spec 10 single database user with fallback passwords → `daromadar_owner` / `daromadar_app` split with a
  privilege matrix [consult: codex Part 1, 10 Major].
- Chat channel and webhook state removed (brief D1); console sessions and API tokens store hashes only, and every
  authentication row carries an `auth_mac` under a key outside the database (§6.11, spec 14 INV-22).
- Gemini spec 08 `redacted_prompt` / `redacted_completion` columns → no prompt or completion text in the outbox by
  default (brief §10).

## Open questions

None. The control-MAC port is spec 07 §9.5's `ControlMacKey`, confirmed by spec 00 §15.5 and used by spec 12 §17.6
(resolution B7).
