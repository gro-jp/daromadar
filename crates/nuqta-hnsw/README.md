# nuqta-hnsw

HNSW (Hierarchical Navigable Small World) is a graph-based index that finds near neighbours of a vector quickly without comparing against every stored vector. This crate implements it from scratch as `HnswStore<L: PointLog>`: seeded, reproducible construction, deletion through tombstones, compaction, snapshots, and a planner that switches to exact search when a filter leaves only a few candidates. Storage comes from any `PointLog` (in memory, redb or PostgreSQL).

- **Status:** skeleton; implemented in milestone M3 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 5).
- **Kind:** core-ish (pure logic with larger compute dependencies; no network or database I/O).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `nuqta` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```rust,ignore
use nuqta_core::{MemPointLog, VectorStore};
use nuqta_hnsw::{HnswStore, HnswStoreConfig};

let (store, _report) = HnswStore::open(MemPointLog::default(), clock, HnswStoreConfig::default()).await?;
let hits = store.query(&name, query).await?;
```

## Working on this crate

Read [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p nuqta-hnsw --lib`.
