# silsila-pg

Stores silsila's facts and revisions in the PostgreSQL schema `silsila`. The in-memory arena is rebuilt from it at start-up, so queries stay fast while the database keeps the history.

- **Status:** skeleton; implemented in milestone M3 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 03](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 11).
- **Kind:** adapter (implements a core trait over one storage or network crate).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `silsila` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```rust,ignore
let store = silsila_pg::PgGraphStore::connect(app_pool).await?;   // app role; migrations run separately
let graph = silsila_core::Graph::new(std::sync::Arc::new(store), clock, ids, config);
```

## Working on this crate

Read [spec 03](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p silsila-pg --lib`.
