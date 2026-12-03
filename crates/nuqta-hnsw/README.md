# nuqta-hnsw

HNSW (Hierarchical Navigable Small World) is a graph index that finds the near neighbours of a vector without
comparing it with every stored vector. This crate implements it from scratch as `HnswStore<L: PointLog>`, a
`nuqta_core::VectorStore` whose storage is any `PointLog` (in memory, redb or PostgreSQL):

- **reproducible:** a point's graph level depends only on the collection's seed and the point id, and inserts are
  applied one at a time in log order, so the same operations always build the same graph (the snapshot bytes are
  equal);
- **deletes** mark a point as a tombstone; it stays in the graph as a waypoint but is never returned;
- **a planner** picks exact scan or graph search per query: exact when the filter leaves few candidates (at most
  1000, or under 1 % of the graph), graph search otherwise (with ACORN two-hop expansion for selective filters), and
  exact again when the graph search visits too many points or finds too few;
- **compaction** rebuilds the graph without tombstones in three phases, so the CPU-heavy part runs without locks;
- **snapshots** store the whole in-memory index with a SHA-256 trailer; `open` loads the newest valid one and
  replays the log after it, or rebuilds from the log;
- **f32, f16 and int8** vector storage (int8 with optional rescoring by the f32 originals).

Several `HnswStore`s may share one log; each sees the others' writes on its next write or `refresh`.

- **Status:** implemented in milestone M3 ([spec 11 §3.5](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)); the
  milestone is not closed yet. Pre-1.0, so the API may still change.
- **Defined by:** [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md) §11–§16; [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) row 5.
- **Kind:** core-ish (no network, database or file I/O of its own). **Licence:** MIT OR Apache-2.0. **MSRV:** Rust 1.94.

## Example

```rust
use std::sync::Arc;
use nuqta_core::{MemPointLog, VectorStore};
use nuqta_hnsw::{HnswStore, HnswStoreConfig};

let (store, report) = HnswStore::open(MemPointLog::new(), clock, HnswStoreConfig::default()).await?;
store.ensure_collection(spec).await?;
let hits = store.query(&name, query).await?;
```

## Maintenance

nuqta never schedules work itself. The host that owns the store (in daromadar: `daromadar-daemon`, every 60 s)
calls `maintenance_status`; when `needs_compaction` it runs `prepare_compaction`, then `CompactionJob::build` on a
blocking thread, then `finish_compaction` (which also snapshots); otherwise, when `needs_snapshot`, `snapshot`.
Queries are CPU-bound and hold a read lock; call them from a blocking thread when that matters.

## Working on this crate

Read [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and
[CONTRIBUTING.md](../../CONTRIBUTING.md). Tests run with `cargo nextest run -p nuqta-hnsw --lib`; they include the
vector-store contract for both index kinds and every quantization (f32, f16, int8 with and without rescoring; the
quantized HNSW runs and one f32 HNSW run turn the planner's small-set rules off so that the graph search answers), the two-store cases (`assert_hnsw_store_contract!`, feature
`testkit`) and a small recall check (300 points, 32 dimensions, recall@10 ≥ 0.90).
