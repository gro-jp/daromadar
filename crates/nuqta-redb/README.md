# nuqta-redb

Stores nuqta's point log in a single local file with redb, an embedded key-value database written in Rust. Good for one-machine setups without PostgreSQL. Its tests run in memory through redb's `InMemoryBackend`.

- **Status:** skeleton; implemented in milestone M3 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 8).
- **Kind:** adapter (implements a core trait over one storage or network crate).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `nuqta` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```rust,ignore
let db = std::sync::Arc::new(redb::Database::create("vectors.redb")?);
let log = nuqta_redb::RedbPointLog::new(db);
let (store, _report) = nuqta_hnsw::HnswStore::open(log, clock, config).await?;
```

## Working on this crate

Read [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p nuqta-redb --lib`.
