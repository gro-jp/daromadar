# nuqta-pg

Stores nuqta's point log (the durable list of inserts and deletes an index is built from) in the PostgreSQL schema `nuqta`. An `HnswStore` opened over `PgPointLog` rebuilds its index from the log after a restart.

- **Status:** skeleton; implemented in milestone M3 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 7).
- **Kind:** adapter (implements a core trait over one storage or network crate).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `nuqta` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```rust,ignore
nuqta_pg::migrate(&owner_pool).await?;                 // creates or upgrades schema `nuqta`
let log = nuqta_pg::PgPointLog::new(pool);
let (store, _report) = nuqta_hnsw::HnswStore::open(log, clock, config).await?;
```

## Working on this crate

Read [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p nuqta-pg --lib`.
