# daromadar-store-pg

Implements daromadar's storage traits (runs, turns, approvals, audit log, notes, grants, budgets, provider state, telemetry outbox) on PostgreSQL in the `daromadar` schema, including its migrations. It is the only daromadar crate that talks to the database directly.

- **Status:** skeleton; implemented in milestone M2 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 13](../../specs/13-CONTROL-PLANE-SCHEMA.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 29).
- **Kind:** adapter (implements a core trait over one storage or network crate).
- **Licence:** MIT OR Apache-2.0.

## Working on this crate

Read [spec 13](../../specs/13-CONTROL-PLANE-SCHEMA.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-store-pg --lib`.
