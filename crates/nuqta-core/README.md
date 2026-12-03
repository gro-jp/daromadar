# nuqta-core

nuqta (نقطہ, "point") is a vector store: it keeps lists of numbers ("embeddings") that describe pieces of text, each
with a small typed payload, and finds the stored points closest to a query vector. This crate holds the shared pieces
that every nuqta back end uses:

- the types: `PointId`, `CollectionName`, `Vector`, `Payload` / `PayloadValue`, `CollectionSpec`, `Query`, …;
- validation of every input (`nuqta_core::validate`), so all back ends reject the same inputs with the same errors;
- the `VectorStore` trait and `ExactStore`, an in-memory store that scans every point (the reference "oracle");
- the filter language (`Filter`, `Condition`), point-wise matching and a bitmap evaluator with key indexes;
- the distance kernels (cosine, dot product, Euclidean) and the f16 and int8 quantizers;
- the `PointLog` trait (the durable log a store is rebuilt from) and `MemPointLog`, its in-memory version;
- the binary codecs for payloads, vectors and specs; `copy_collection`; the `Embedder` trait; an injected `Clock`;
- behind the `testkit` feature: the contract tests every back end runs (`assert_vector_store_contract!`,
  `assert_point_log_contract!`), `ManualClock` and a clustered test-data generator.

It does no network, database, process or file I/O. The HNSW index is [`nuqta-hnsw`](../nuqta-hnsw/README.md); the
embedders are [`nuqta-embed`](../nuqta-embed/README.md).

- **Status:** implemented in milestone M3 ([spec 11 §3.5](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)); the
  milestone is not closed yet. Pre-1.0, so the API may still change.
- **Defined by:** [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md) (the normative text; this README explains it); its
  place in the crate graph is [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) row 4.
- **Kind:** core. **Licence:** MIT OR Apache-2.0. **MSRV:** Rust 1.94.
- **Standalone:** nuqta never depends on daromadar or on another engine.

## Concepts

| term | meaning |
|---|---|
| collection | A named set of points with a fixed `CollectionSpec`: dimension (1–4096), metric, quantization, index kind, embedder tag and indexed payload keys. `ensure_collection` creates it or checks that the spec is identical. |
| point | An id (a UUID), a vector of `dimension` finite `f32` values and a flat payload (at most 64 keys). |
| score | Higher is better, always. Cosine and Dot score the dot product (Cosine vectors are normalised to length 1 when stored); Euclidean scores the negative distance. Results are sorted by score, then by id. |
| filter | `must` (all true), `should` (at least `min_should`, default 1), `must_not` (none true); conditions `Eq`, `In`, `RangeI64`, `RangeF64`, `Prefix`, `IsNull`, `HasKey`, `HasId`, `Nested`. A missing key or another value type never matches; a list matches when one element does. |
| log | A `PointLog` keeps every collection's points as an ordered log of upserts and deletes, numbered by a log sequence number (lsn). Only the latest op per point is kept ("collapsed"). |

## Example

```rust
use nuqta_core::{CollectionName, CollectionSpec, ExactStore, IndexKind, Metric, Point, PointId, Query, Vector, VectorStore};

let store = ExactStore::new();
let name = CollectionName::parse("notes")?;
store.ensure_collection(CollectionSpec::new(name.clone(), 3, Metric::Cosine, IndexKind::Exact)).await?;
store
    .upsert(&name, vec![Point { id: PointId::from_u128(1), vector: Vector(vec![1.0, 0.0, 0.0]), payload: Default::default() }])
    .await?;
let hits = store.query(&name, Query::new(vec![0.9, 0.1, 0.0], 5)).await?;
assert_eq!(hits[0].id, PointId::from_u128(1));
```

## Limits

Batches of at most 4096 points or ids; payload strings up to 8192 bytes, lists up to 256 elements, an encoded payload
up to 64 KiB; `k` up to 1000; filters up to 8 levels deep and 256 conditions. The full table is spec 02 §4.
Error messages carry indexes, key names and counts, never payload values or vector components.

## Testing a back end

A back end crate takes `nuqta-core` with the `testkit` feature as a dev-dependency and runs the same contract cases:

```rust
nuqta_core::assert_vector_store_contract!(my_store, async { MyStore::new() }, nuqta_core::contract::VectorStoreCaps::FULL);
nuqta_core::assert_point_log_contract!(my_log, async { MyLog::new() });
```

## Working on this crate

Read [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and
[CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with
`cargo nextest run -p nuqta-core --lib`. The optional feature `simd-wide` runs the f32 kernels on `wide::f32x8`; a
test checks that its results are bit-identical to the scalar path.
