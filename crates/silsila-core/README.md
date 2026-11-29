# silsila-core

silsila is a graph memory where every fact ("Ada works at Acme") carries two time axes: when it was true in the world (valid time) and when the system learned it (transaction time). You can ask what was true at a past moment, or what the system believed at a past moment, and newer facts close older contradicting ones instead of deleting them. This crate holds the fact model, the in-memory index arena, temporal queries, the predicate registry, forward-push personalised PageRank for "what is related to this" questions, the `GraphStore` trait with `MemGraphStore`, and the contract test macro behind the `testkit` feature. It does no network, database or file I/O.

- **Status:** skeleton; implemented in milestone M3 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 03](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 10).
- **Kind:** core (pure domain logic; no network, database, process or file I/O).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `silsila` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```rust,ignore
use silsila_core::{Graph, MemGraphStore, SilsilaConfig, TemporalView};

let graph = Graph::new(std::sync::Arc::new(MemGraphStore::default()), clock, ids, SilsilaConfig::default());
let ns = graph.create_namespace(&name, Default::default()).await?;
let space = graph.space(ns).await?;
space.write(batch).await?;                                  // assert facts with valid-time intervals
// `fact_query` is a FactQuery whose view is TemporalView::valid_at(t): "what was true at time t".
let page = space.facts(&fact_query)?;
```

## Working on this crate

Read [spec 03](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p silsila-core --lib`.
