# nuqta-core

nuqta is a vector index: it stores lists of numbers ("embeddings") that describe pieces of text and finds the stored items closest to a query. This crate holds the shared pieces: vector and payload types, the filter language and its evaluator, distance functions (cosine, dot product, Euclidean), scalar quantizers (f16, int8), the `VectorStore`, `PointLog` and `Embedder` traits, an exact brute-force store (`ExactStore`) used as the reference, an in-memory log, and the contract test macros behind the `testkit` feature. It does no network, database or file I/O.

- **Status:** skeleton; implemented in milestone M3 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 4).
- **Kind:** core (pure domain logic; no network, database, process or file I/O).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `nuqta` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```rust,ignore
use nuqta_core::{ExactStore, VectorStore};

let store = ExactStore::new(clock);
store.ensure_collection(spec).await?;          // name, dimension, distance metric
store.upsert(&name, points).await?;            // id + vector + JSON payload per point
let hits = store.query(&name, query).await?;   // top-k by score, optional payload filter
```

## Working on this crate

Read [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p nuqta-core --lib`.
