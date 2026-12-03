# 02 — nuqta Vector Engine

`nuqta` is a standalone, embeddable, pure-Rust geometric vector store: fixed-dimension `f32` vectors with a flat typed
payload, k-nearest-neighbour queries under Cosine, Dot or Euclidean scoring, boolean payload filters, an in-house
HNSW index with tombstones and a filter planner, optional f16 / int8 storage with rescoring, and durable persistence
through a small `PointLog` trait (in-memory, PostgreSQL, redb). It also ships local text embedders (candle BERT,
Model2Vec static, a deterministic hash embedder) and a `VectorStore` adapter over Qdrant. It knows nothing about
daromadar; `daromadar-memory` (spec 15) is its only consumer in this repository.

## 1. Scope, non-goals, name

In scope (v1): the six crates in §2, everything in this file.

Non-goals:
- Not a full-text or lexical search engine (no tokenised text index, no BM25). Lexical recall belongs to
  `daromadar-memory`'s `LexicalIndex` on PostgreSQL (spec 15). The `Prefix` filter is a byte-prefix test on a payload
  string, not text search.
- Not a distributed or replicated database. One process owns a collection's in-memory index (brief §1 "ONE
  `daromadar serve` process per user"); no replica tailing [consult: codex Q3, agy Q3]. §14.4 defines how a writer
  detects foreign writes so it stays correct (collection incarnation, persisted replay floor, unconditional delete
  logging), which is not a replication feature.
- No sparse vectors, multi-vector points, named vectors, payload nesting, geo filters or product/binary quantization.
- No parallel (multi-threaded) graph construction in v1 (§12.6).

Name: `nuqta` was chosen by the owner (brief §1 D3). Known collision: an active ML project "Nuqta OCR" (PyPI
`nuqta-ocr`) uses the name, and the "nukta" spelling variant splits search; crates.io `nuqta` and `nuqta-core` were
free on 2026-11-29 [research: names Q3]. Publish the crates promptly once M3 lands (spec 11); quantized storage lands
with M3 (spec 11 decision 61), while `nuqta-qdrant` and the quantization recall matrix land in M8 (spec 11).

## 2. Crates and dependency rules

| crate | kind | contents | normal deps (names only; versions in spec 00) |
|---|---|---|---|
| `nuqta-core` | core | types (§3), validation (§4), `VectorStore` trait (§5), filter AST + evaluator (§7), distance kernels (§8), quantizers (§9), binary codecs (§10.5), `PointLog` trait + `MemPointLog` (§10), `ExactStore` oracle (§5.4), `Embedder` trait (§20.1), `Clock`, contract macros + testkit (§21, feature `testkit`), `copy_collection` helper (§5.5) | `serde`, `thiserror`, `async-trait`, `uuid` (serde), `half`, `roaring`, `sha2`; optional `wide` (feature `simd-wide`) |
| `nuqta-hnsw` | core-ish | `HnswStore<L: PointLog>` implementing `VectorStore`: graph (§11–12), planner (§13), writes/tombstones/compaction (§14), snapshots (§15), open/recovery (§16) | `nuqta-core`, `roaring`, `half`, `sha2`, `tokio` (feature `sync` only), `async-trait`, `thiserror` |
| `nuqta-embed` | core-ish | `CandleBert`, `StaticEmbedder` (Model2Vec format), `HashEmbedder`, model manifests, `Fetcher` + `ModelCache` traits, `FsModelCache`, test fixtures (feature `testkit`) (§20, layout §20.4) | `nuqta-core`, `sha2`, `serde_json`, `half`, `async-trait`; optional `candle-core`, `candle-nn`, `candle-transformers` (feature `candle`), `tokenizers` with `default-features = false, features = ["fancy-regex"]` (features `candle`, `model2vec`) |
| `nuqta-pg` | adapter | `PgPointLog` (§17), migrations for schema `nuqta` | `nuqta-core`, `sqlx` (postgres, runtime-tokio, tls via rustls/ring per spec 00), `sha2` |
| `nuqta-redb` | adapter | `RedbPointLog` (§18) | `nuqta-core`, `redb` |
| `nuqta-qdrant` | adapter | `QdrantStore` implementing `VectorStore` (§19) | `nuqta-core`, `qdrant-client` |

Rules (checked by `cargo xtask dag`, spec 00):
- No `nuqta-*` crate depends on `zaamin-*`, `silsila-*`, `tijori-*` or `daromadar-*`.
- `nuqta-core`, `nuqta-hnsw`, `nuqta-embed` have none of sqlx, redis, redb, qdrant-client, tonic, bollard, reqwest,
  hyper, axum, or tokio's `net`/`process`/`fs` features in their normal closure (brief §2). `nuqta-embed` reaches the
  network only through the injected `Fetcher` and the file system only through the injected `ModelCache`; the
  std-fs `FsModelCache` lives in `nuqta_embed::system` (brief §3 `system` module rule).
- `nuqta-embed` default features are empty (only `HashEmbedder`, the safetensors reader and the manifest/download code
  compile), so `cargo test -p daromadar-memory` does not build candle. `daromadar-daemon` enables `candle` and
  `model2vec`; Cargo unifies features across the packages selected in one build, so a workspace-wide fast-tier build
  compiles candle once, but no fast-tier test ever loads a real model file (§20.3).
- The `Embedder` trait, `EmbedderInfo`, `Pooling` and `EmbedError` live in `nuqta-core` (§20.1) and are NOT re-exported
  by `nuqta-embed`, so consumers have exactly one path, `nuqta_core::Embedder`. `daromadar-memory` therefore needs only
  `nuqta-core` as a normal dependency; it takes `nuqta-embed` as a dev-dependency for `HashEmbedder` (an R1 exception
  that spec 00 lists), and `daromadar-daemon` constructs the production embedders.
- Feature `testkit` of `nuqta-core` (the `contract` and `testkit` modules, both contract macros, `MemPointLog`'s fault
  hook, §21), feature `testkit` of `nuqta-hnsw` (`nuqta_hnsw::contract`, `assert_hnsw_store_contract!`, §21) and
  feature `testkit` of `nuqta-embed` (`tiny_bert()`, `MemModelCache`, §20.4) may be enabled only on dev edges. `testkit` is one of the `TEST_FEATURES` that spec 00 rule R8 keeps off shipped builds; nuqta uses no
  other test feature name.
- Dev edges stay inside the family (spec 00 §2 dev rule). Because spec 00 R2 also bans `redb` and `sqlx` from the dev
  closure of `nuqta-hnsw`, the `HnswStore<RedbPointLog>` and `HnswStore<PgPointLog>` contract runs live in the
  adapter crates: `nuqta-redb` and `nuqta-pg` take `nuqta-hnsw` (feature `testkit`, for the HS cases of §21) as a
  dev-dependency; `nuqta-hnsw` never takes an adapter as one.
- `tokenizers` must be built with `default-features = false, features = ["fancy-regex"]`; its defaults pull the C
  library Oniguruma (`onig`) and C++ (`esaxx_fast`) [research: vector Q4f]. `model2vec-rs` is NOT a dependency: both
  of its regex features force `tokenizers/esaxx_fast` and it pins an older `tokenizers` line [research: vector Q4f].
  Cargo features only add, so no other dependent's `default-features = false` could switch `esaxx_fast` back off once
  `model2vec-rs` enabled it; dropping the crate is the only fix. `StaticEmbedder` re-implements its inference (§20.2).
- The `safetensors` crate is NOT a dependency of `nuqta-embed` either: `StaticEmbedder` uses nuqta's own reader
  (§20.2). Crates that candle pulls in for `CandleBert` are transitive and fall under spec 00's licence and bans
  checks like any other.
- `hf-hub` is NOT a dependency (its 1.0 line pulls reqwest with aws-lc-rs, its 0.4/0.5 lines pull native-tls)
  [research: vector Q4g]. `fastembed`/`ort` are NOT dependencies [research: vector Q3a–Q3c].
- Every crate root: `#![forbid(unsafe_code)]`.

## 3. Core types (`nuqta-core`)

```rust
#![forbid(unsafe_code)]
use std::collections::BTreeMap;

/// External point id. Ordering = byte order of the UUID = u128 big-endian order. Text form: lowercase hyphenated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
pub struct PointId(pub uuid::Uuid);

/// Collection name: ^[a-z0-9][a-z0-9_.:-]{0,127}$ (validated by CollectionName::parse).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
pub struct CollectionName(String);
impl CollectionName { pub fn parse(s: &str) -> Result<Self, NuqtaError>; pub fn as_str(&self) -> &str; }

/// A dense vector. No invariant at construction; validated against a collection (§4).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Vector(pub Vec<f32>);

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum PayloadValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),          // finite only
    Str(String),
    StrList(Vec<String>),
    IntList(Vec<i64>),
}
/// Flat map; keys ^[A-Za-z_][A-Za-z0-9_]{0,63}$. BTreeMap gives canonical key order.
pub type Payload = BTreeMap<String, PayloadValue>;

#[derive(Debug, Clone, PartialEq)]
pub struct Point { pub id: PointId, pub vector: Vector, pub payload: Payload }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Metric { Cosine, Dot, Euclidean }

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Quantization {
    F32,
    /// Vectors stored only as IEEE binary16; no f32 originals are kept.
    F16,
    /// Per-vector symmetric absmax int8 codes (§9.2). `rescore = true` keeps f32 originals resident and
    /// rescoring the top ceil(k * oversampling) candidates with them. oversampling in [1.0, 8.0], default 2.0.
    Int8 { rescore: bool, oversampling: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HnswParams {
    pub m: u16,               // default 16, range 4..=64; layer-0 degree cap m0 = 2*m
    pub ef_construction: u16, // default 200, range m..=2000
    pub seed: u64,            // default 0x6e75_7174_6100_0001 ("nuqta" tag)
    pub max_level: u8,        // default 16, range 1..=32
}
impl Default for HnswParams { /* m 16, ef_construction 200, seed 0x6e75_7174_6100_0001, max_level 16 */ }

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum IndexKind { Exact, Hnsw(HnswParams) }

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum KeyIndexKind { Keyword /* Bool, Str, StrList */, Integer /* Int, IntList */ }

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyIndex { pub key: String, pub kind: KeyIndexKind }

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CollectionSpec {
    pub name: CollectionName,
    pub dimension: u32,             // 1..=4096, fixed per collection (no default; never assume 768)
    pub metric: Metric,
    pub quantization: Quantization,
    pub index: IndexKind,
    /// Embedder tag "<model_id>@<revision>" (§20.1) or None. Part of spec equality, so a collection can never mix
    /// embedders or dimensions [research: vector Q4-draft-models, Recommendations].
    pub embedder: Option<String>,
    /// Payload keys with in-memory posting lists (acceleration only; results identical with or without, §7.4).
    pub indexed_keys: Vec<KeyIndex>, // <= 16, unique keys, kept sorted by key
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Lsn(pub u64);            // 0 = "nothing"; first op of a collection = 1

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnsureOutcome { Created, Existed }

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadOptions { pub with_payload: bool, pub with_vector: bool }

#[derive(Debug, Clone, PartialEq)]
pub struct PointRecord { pub id: PointId, pub payload: Option<Payload>, pub vector: Option<Vector> }

#[derive(Debug, Clone, PartialEq)]
pub struct ScoredPoint { pub id: PointId, pub score: f32, pub payload: Option<Payload>, pub vector: Option<Vector> }

#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub vector: Vector,
    pub k: u32,                         // 1..=1000
    pub filter: Option<Filter>,
    pub ef: Option<u32>,                // HNSW beam width override, 1..=10_000; ignored by Exact
    pub score_threshold: Option<f32>,   // keep results with score >= threshold (finite)
    pub exact: bool,                    // force exact scan (same as IndexKind::Exact for this query)
    pub read: ReadOptions,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScrollPage { pub points: Vec<PointRecord>, pub next: Option<PointId> }

pub trait Clock: Send + Sync + 'static { fn now_ms(&self) -> i64; }
pub mod system { /* SystemClock: #[allow(clippy::disallowed_methods)] SystemTime::now, per brief §3 */ }

#[derive(Debug, thiserror::Error)]
pub enum NuqtaError {
    #[error("collection not found: {0}")]                    CollectionNotFound(String),
    #[error("collection {0} exists with a different spec")]  SpecMismatch(String),
    #[error("invalid collection spec: {0}")]                 InvalidSpec(&'static str),
    #[error("invalid collection name")]                      InvalidCollectionName,
    #[error("point {index}: dimension {got}, expected {expected}")]
                                                             DimensionMismatch { index: usize, expected: u32, got: usize },
    #[error("point {index}: non-finite component at {pos}")] NonFinite { index: usize, pos: usize },
    #[error("point {index}: zero or out-of-range norm")]     BadNorm { index: usize },
    #[error("point {index}: invalid payload: {reason}")]     InvalidPayload { index: usize, reason: &'static str },
    #[error("duplicate point id at index {index}")]          DuplicateId { index: usize },
    #[error("batch of {got} exceeds limit {max}")]           BatchTooLarge { got: usize, max: usize },
    #[error("invalid filter: {0}")]                          InvalidFilter(&'static str),
    #[error("invalid query: {0}")]                           InvalidQuery(&'static str),
    #[error("unsupported by this backend: {0}")]             Unsupported(&'static str),
    #[error("capacity exceeded: {0}")]                       CapacityExceeded(&'static str),
    #[error("corrupt stored data: {0}")]                     Corrupt(&'static str),
    #[error("collection {0} was dropped or recreated")]      IncarnationChanged(String),
    #[error("replay below pruned floor {floor}")]            ReplayGap { floor: u64 },
    #[error("index lock poisoned; reopen the store")]        Poisoned,
    #[error("storage backend error: {0}")]                   Storage(String),
}
```

Error text rule: messages carry indexes, key names, counts and static reasons only, never payload values or vector
components (brief §3 errors). `Storage(String)` carries the backend's error kind/code, not query parameters.

## 4. Validation rules and limits

Validation lives in `nuqta_core::validate` and is called by every `VectorStore` impl (including `nuqta-qdrant`), so all
backends reject the same inputs with the same variants.

| subject | rule | error |
|---|---|---|
| collection name | `^[a-z0-9][a-z0-9_.:-]{0,127}$` | `InvalidCollectionName` |
| dimension | 1..=4096 | `InvalidSpec("dimension")` |
| HNSW params | ranges in §3 | `InvalidSpec("hnsw")` |
| Int8 oversampling | finite, 1.0..=8.0 | `InvalidSpec("oversampling")` |
| indexed_keys | ≤ 16, valid key syntax, unique | `InvalidSpec("indexed_keys")` |
| embedder tag | 1..=256 bytes, printable ASCII, contains exactly one `@` | `InvalidSpec("embedder")` |
| batch size (upsert/delete/get) | 1..=4096 items (0 items is a no-op `Ok`) | `BatchTooLarge` |
| vector length | == dimension | `DimensionMismatch` |
| vector components | all finite | `NonFinite` |
| vector components of a point in an `F16` collection with metric Dot or Euclidean | \|x_i\| ≤ 65,504 (`f16::MAX`; Cosine stores unit-norm components) | `NonFinite` (Decision 38) |
| vector norm² (computed in f64) | ≤ 1e30 for all metrics; additionally > 0 for Cosine | `BadNorm` |
| ids in one batch | unique | `DuplicateId` (index of the second occurrence) |
| payload keys | ≤ 64 keys, `^[A-Za-z_][A-Za-z0-9_]{0,63}$` | `InvalidPayload{reason:"key"}` |
| payload strings | ≤ 8192 bytes each (UTF-8 by type) | `InvalidPayload{reason:"string"}` |
| payload lists | ≤ 256 elements | `InvalidPayload{reason:"list"}` |
| payload floats | finite | `InvalidPayload{reason:"float"}` |
| encoded payload (§10.5) | ≤ 65,536 bytes | `InvalidPayload{reason:"size"}` |
| query k | 1..=1000 | `InvalidQuery("k")` |
| query ef | 1..=10,000 if set | `InvalidQuery("ef")` |
| query vector | same rules as a point vector (index reported as 0) | as above |
| score_threshold | finite if set | `InvalidQuery("score_threshold")` |
| scroll limit | 1..=1000 | `InvalidQuery("limit")` |
| filter | §7.3 | `InvalidFilter` |

A batch is validated completely before anything is written: one invalid item rejects the whole batch and the store is
unchanged.

## 5. `VectorStore` trait

`async_trait` (object safety needed: `daromadar-memory` holds `Arc<dyn VectorStore>`).

```rust
#[async_trait::async_trait]
pub trait VectorStore: Send + Sync + 'static {
    async fn ensure_collection(&self, spec: CollectionSpec) -> Result<EnsureOutcome, NuqtaError>;
    async fn drop_collection(&self, name: &CollectionName) -> Result<bool, NuqtaError>;
    async fn collection(&self, name: &CollectionName) -> Result<Option<CollectionSpec>, NuqtaError>;
    async fn list_collections(&self) -> Result<Vec<CollectionSpec>, NuqtaError>;   // sorted by name

    async fn upsert(&self, c: &CollectionName, points: Vec<Point>) -> Result<(), NuqtaError>;
    async fn delete(&self, c: &CollectionName, ids: &[PointId]) -> Result<u64, NuqtaError>;
    async fn get(&self, c: &CollectionName, ids: &[PointId], read: ReadOptions)
        -> Result<Vec<Option<PointRecord>>, NuqtaError>;
    async fn query(&self, c: &CollectionName, q: Query) -> Result<Vec<ScoredPoint>, NuqtaError>;
    async fn count(&self, c: &CollectionName, filter: Option<&Filter>) -> Result<u64, NuqtaError>;
    async fn scroll(&self, c: &CollectionName, filter: Option<&Filter>, after: Option<PointId>,
                    limit: u32, read: ReadOptions) -> Result<ScrollPage, NuqtaError>;
}
```

### 5.1 Method semantics

| method | semantics |
|---|---|
| `ensure_collection` | Validate spec. Absent → create empty, `Created`. Present with an equal spec (all fields, `==`) → `Existed`. Present with any difference → `SpecMismatch`. Never alters an existing collection. |
| `drop_collection` | Removes the collection, all points, snapshots. `true` if it existed, `false` otherwise (not an error). |
| `upsert` | Validate (§4). Cosine vectors are L2-normalised (§6.2) before storage. Each point is inserted or, if the id exists, REPLACED entirely: new vector, new payload (no payload merge; keys absent in the new payload are gone). After `Ok`, every point in the batch is visible to all later calls. Durable once `Ok` returns (for a durable `PointLog`). |
| `delete` | Removes existing ids; missing ids are ignored; duplicate ids in input count once. Returns the number of points that existed and were removed (for an `HnswStore` sharing its log with other writers, §14.1 defines the count). |
| `get` | Output has the same length and order as `ids`; `None` for missing. Duplicate input ids yield duplicate outputs. `vector` is the STORED form (§6.3). |
| `query` | Validate; empty collection or no matching point → `Ok(vec![])`. Returns at most `k` results, sorted by (score desc, id asc), after applying `filter` and then `score_threshold` (the threshold removes results from the top-k; it never causes more points to be searched). |
| `count` | Exact number of live points matching `filter` (all live points if `None`). |
| `scroll` | Live points matching `filter` with id > `after` (or from the start), in ascending id order, at most `limit`; `next` = id of the last returned point if more matching points may follow, else `None`. A full scroll returns each point present for the whole scroll exactly once; points inserted or deleted during a scroll may or may not appear. |

Calls on a missing collection return `CollectionNotFound` (except `drop_collection`, `collection`).

### 5.2 Visibility and concurrency (contract level)

- Read-your-writes within one store handle: once `upsert`/`delete` returns `Ok`, subsequent calls on the same handle
  observe it.
- A concurrent `query` during an `upsert` batch may observe any prefix of the batch (batch atomicity is a durability
  property of the log, not a visibility property).
- All methods are safe to call concurrently from many tasks.

### 5.3 Determinism

For a given build, the same sequence of calls on a fresh store returns identical results, including scores to the bit
(§8, §12.6). No method reads a clock or randomness except `Clock::now_ms` for metadata timestamps.

### 5.4 `ExactStore` (oracle)

`nuqta_core::ExactStore` is an in-memory `VectorStore` that ignores `index` and `quantization` (always f32, always a
full scan with the §8 kernels), stores points in a `BTreeMap<PointId, (Vector, Payload)>` per collection, and uses the
shared filter evaluator. It is the correctness oracle for every other implementation (contract tests §21, recall gate
§22) [research: vector Q2-verdict; consult: codex Part 1 specs/02 "Keep the exact oracle"]. Not durable.

### 5.5 `copy_collection` helper

`nuqta_core::copy_collection(src: &dyn VectorStore, dst: &dyn VectorStore, name, batch: u32) -> Result<CopyReport>`:
`ensure_collection` on dst with src's spec, scroll src with vectors+payloads, upsert into dst, then compare
`count(None)` on both and a full id-set digest (SHA-256 over ascending ids); mismatch → `CopyReport.parity = false`.
`pub struct CopyReport { pub copied: u64, pub src_count: u64, pub dst_count: u64, pub parity: bool }`. A dst that
already holds the collection with an equal spec is upserted into (idempotent re-run after a crash); a different spec
→ `SpecMismatch`. `copy_collection` never drops anything.
Vectors copied are the source's stored form (§6.3), so copying out of an F16 or `Int8 {rescore: false}` collection
carries that rounding; `Int8 {rescore: true}` carries the f32 originals. Because dst is created with src's spec and
spec equality includes `quantization` and `index` (§5.1), `copy_collection` moves a collection between backends
unchanged; it never changes quantization, index parameters or embedder. Backend cutover (backfill, parity, atomic
switch) is orchestrated by `daromadar-memory` [consult: codex Part 1 specs/02].

### 5.6 How daromadar uses these choices (informative; spec 15 §8.6 owns it)

nuqta stays daromadar-agnostic; this table only records what spec 15 §8.6 configures so the two specs agree.

| `daromadar.toml` key (spec 15 §14 owns the names and defaults) | nuqta effect |
|---|---|
| each memory index generation | one collection named `daromadar.mem.<workspace_id>.g<generation_no>`: `metric = Cosine`, `embedder = Some(info.tag())`, `dimension = info.dims`, `indexed_keys` = `kind`, `ns`, `state`, `ws` (all `Keyword`) |
| `memory.vector.quantization = "f32" \| "f16" \| "int8"` (default `"f32"`), `memory.vector.int8_rescore` (`true`), `memory.vector.int8_oversampling` (`2.0`) | `Quantization::F32` / `F16` / `Int8 { rescore, oversampling }` |
| `memory.vector.index = "hnsw" \| "exact"`, `memory.vector.hnsw_m` (16), `memory.vector.hnsw_ef_construction` (200) | `IndexKind::Hnsw(HnswParams { m, ef_construction, seed and max_level from HnswParams::default() })` or `IndexKind::Exact` |
| `memory.vector.ef_search` (optional) | `Query.ef`; omitted = `HnswStoreConfig.default_ef_search` |
| `memory.vector_backend = "hnsw" \| "qdrant"` | `HnswStore<L>` (§11–16) or `QdrantStore` (§19) with spec 10's `[qdrant]` table |
| `memory.point_log = "pg" \| "redb"` (only with `"hnsw"`) | `L = PgPointLog` (§17) or `RedbPointLog` (§18) on `<data>/<memory.redb_dir>/nuqta.redb` |

A change of embedder tag, quantization, index kind or HNSW parameters is a new `CollectionSpec`, so it is a new
generation that spec 15 backfills from its own source records (re-embedding as needed) and then cuts over. A change of
backend or point log alone keeps the spec: spec 15 runs `copy_collection(previous, configured, name, 500)`, and on
`parity` drops the collection from the previous store; otherwise it falls back to a new generation.

`daromadar-memory` sees only `Arc<dyn VectorStore>` and may not depend on `nuqta-hnsw` (spec 15 §1), so the
maintenance calls of §14.3 (`maintenance_status`, compaction, `snapshot`) are made by `daromadar-daemon`, which builds
the concrete `HnswStore` (§14.3 "Host maintenance loop").

## 6. Scores, metrics, ordering

### 6.1 Score convention (external, all backends)

Higher is better, always.

| metric | stored vector | score |
|---|---|---|
| `Cosine` | unit-normalised | `dot(q̂, x̂)` = cosine similarity, in [-1, 1] |
| `Dot` | as given | `dot(q, x)` |
| `Euclidean` | as given | `-sqrt(Σ (q_i - x_i)²)` (negative L2 distance) |

Internally the index ranks by a "distance" where lower is better: `-dot` for Cosine/Dot, squared L2 for Euclidean;
squared L2 is converted to the external score only for returned results (monotone, so order is preserved).

Every internal squared-L2 distance is ≥ 0 by construction (the int8 approximation is clamped, §9.2), so the external
Euclidean score is never NaN. A returned score is always finite.

### 6.2 Cosine pre-normalisation

`normalize(v)`: `n = sqrt(Σ v_i² computed in f64)`; `v_i := (v_i as f64 / n) as f32`. Applied at ingest (stored and
logged in normalised form) and to every query vector. Norm zero → `BadNorm`. This makes Cosine a plain dot product at
query time.

### 6.3 Stored form returned by `get`/`scroll`/`with_vector`

| quantization | returned vector |
|---|---|
| F32 | stored f32 (normalised for Cosine) |
| F16 | f16 values widened to f32 |
| Int8 {rescore: true} | f32 originals (normalised for Cosine) |
| Int8 {rescore: false} | dequantised `scale * q_i` |

### 6.4 Ordering and ties

Final results are sorted by `(score desc, PointId asc)` using `f32::total_cmp` on score. Inside the index, heaps order
by `(distance asc, slot asc)`. Scores of tied candidates are compared bit-exactly; there is no epsilon.

## 7. Filter AST and evaluation

### 7.1 Types

```rust
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct Filter {
    pub must: Vec<Condition>,
    pub should: Vec<Condition>,
    pub min_should: Option<u32>,   // None = 1 when should is non-empty
    pub must_not: Vec<Condition>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Condition {
    Eq { key: String, value: Scalar },
    In { key: String, values: Vec<Scalar> },
    RangeI64 { key: String, gt: Option<i64>, gte: Option<i64>, lt: Option<i64>, lte: Option<i64> },
    RangeF64 { key: String, gt: Option<f64>, gte: Option<f64>, lt: Option<f64>, lte: Option<f64> },
    Prefix { key: String, prefix: String },
    IsNull { key: String },
    HasKey { key: String },
    HasId { ids: Vec<PointId> },
    Nested(Box<Filter>),
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Scalar { Bool(bool), Int(i64), Str(String) }   // no Float equality: use RangeF64
```

### 7.2 Semantics

`matches(filter, payload, id) -> bool`:
- `must`: every condition true (empty → true).
- `should`: if empty → true; else at least `min_should.unwrap_or(1)` conditions true.
- `must_not`: no condition true (empty → true).
- Result = must ∧ should ∧ must_not. The empty `Filter` matches every live point.

Field conditions against the stored value `v = payload.get(key)`:

| condition | true iff | missing key | type mismatch |
|---|---|---|---|
| `Eq{Bool b}` | `v == Bool(b)` | false | false |
| `Eq{Int i}` | `v == Int(i)` or `v = IntList` containing `i` | false | false (incl. `Float(i as f64)`) |
| `Eq{Str s}` | `v == Str(s)` or `v = StrList` containing `s` | false | false |
| `In{values}` | `Eq{x}` true for at least one `x` in `values` | false | false |
| `RangeI64` | `v = Int(n)` with n within all given bounds, or `v = IntList` with at least one element within | false | false (Float never matches) |
| `RangeF64` | `v = Float(x)` with x within all given bounds, or ... | false | false (Int never matches) |
| `Prefix{p}` | `v = Str(s)` with `s.as_bytes().starts_with(p.as_bytes())`, or `StrList` with at least one such element | false | false |
| `IsNull` | `v == Null` | false | false |
| `HasKey` | key present (any value, including `Null` and empty lists) | false | — |
| `HasId{ids}` | point id ∈ ids | — | — |
| `Nested(f)` | `matches(f, payload, id)` | per inner | per inner |

Consequences stated explicitly (contract-tested): `must_not: [Eq{k, v}]` matches points that lack `k`; an empty list
never satisfies `Eq`/`In`/`Range`/`Prefix`; a range with lower > upper is valid and matches nothing; `Prefix` with an
empty prefix matches every `Str` and every non-empty `StrList`. Keys should hold one type across a collection; nuqta
does not enforce it, but `nuqta-qdrant` parity depends on it (§19.4).

### 7.3 Filter validation

`InvalidFilter` when: nesting depth > 8; total condition count > 256; `In.values` empty or > 1024; `HasId.ids` empty or
> 4096; `min_should` set while `should` is empty, or `min_should` = 0, or > `should.len()`; a range with no bound, any
NaN/infinite f64 bound, or both `gt` and `gte` (or `lt` and `lte`) set; invalid key syntax; `Prefix.prefix` > 8192
bytes.

### 7.4 Evaluator and key indexes

`nuqta_core::filter::Evaluator` evaluates a validated filter to a `RoaringBitmap` of internal slots given a
`SlotSource` (iterator over `(slot, &PointId, &Payload)` of live points) and optional `KeyIndexes`:
- `KeyIndexes` holds, per `indexed_keys` entry: `Keyword` → `BTreeMap<KeywordKey, RoaringBitmap>` (KeywordKey =
  `Bool | Str`), `Integer` → `BTreeMap<i64, RoaringBitmap>`; plus a `has_key: RoaringBitmap`. List values post every
  element.
- A condition on an indexed key with a compatible kind is answered from postings (`Eq`, `In`, `RangeI64` via
  `BTreeMap::range`, `HasKey`, `Prefix` via `range(prefix..)` on Str keys while the prefix matches). Everything else
  falls back to per-point evaluation. `must_not` = live ∖ union. Mixed filters combine bitmaps.
- Property test: for random payloads and random filters, `evaluate(with indexes) == evaluate(without) ==
  {slot | matches(...)}`.

## 8. Distance kernels (`nuqta_core::kernels`)

Safe Rust only; no `std::simd` (nightly-only on stable 1.100.1 [research: vector Q8a]); no runtime CPU dispatch
(calling a `#[target_feature]` function requires unsafe, impossible under `forbid(unsafe_code)` [research: vector
Q8b]); no `f32::algebraic_*` (its docs say results may differ even within one program run [research: vector Q8c]).

```rust
pub fn dot_f32(a: &[f32], b: &[f32]) -> f32;
pub fn l2sq_f32(a: &[f32], b: &[f32]) -> f32;
pub fn dot_f16_f32(stored: &[half::f16], q: &[f32]) -> f32;   // widen each f16 with f16::to_f32
pub fn l2sq_f16_f32(stored: &[half::f16], q: &[f32]) -> f32;
pub fn dot_i8(a: &[i8], b: &[i8]) -> i32;                     // widening to i32; |sum| <= 4096*127*127 < 2^31
pub fn norm_sq_f64(a: &[f32]) -> f64;                         // validation and normalisation only
```

f32 kernels: 8 independent accumulators over `chunks_exact(8)` (`acc[j] += a[8c+j] * b[8c+j]`, separate multiply and
add, no `mul_add`), then a fixed reduction `((acc0+acc1)+(acc2+acc3))+((acc4+acc5)+(acc6+acc7))`, then the remainder
added sequentially. This is deterministic for a given build; a naive single-accumulator loop does not vectorise its
float reduction [research: vector Q8c]. The i8 kernel is a plain widening loop (integer reductions vectorise
[research: vector Q8c]).

Optional feature `simd-wide`: the same lane structure with `wide::f32x8` (8 lanes = the 8 accumulators, multiply then
add, same final reduction), so results are bit-identical to the scalar path; a test asserts bit equality on random
inputs. `wide` selects instructions at compile time, so AVX/AVX2 is used only when the crate is built with e.g.
`RUSTFLAGS="-C target-cpu=x86-64-v3"`; a default x86_64 build uses the SSE2 baseline [research: vector Q8b].
Distributed binaries are built for the baseline; users may rebuild with `-C target-cpu=native`. Snapshots stay valid
across such rebuilds because they store data, not kernel output.

Tests compare kernel results to an f64 reference with relative tolerance 1e-5, never bit equality with the reference.

## 9. Quantization

### 9.1 F16

Storage = `half::f16` per component (round-to-nearest-even via `f16::from_f32`); no f32 copy is kept. Graph
construction, traversal, exact scan and returned scores all use the f16 values (widened). Halves vector RAM. Qdrant's
documentation gives no recall figure for float16 and warns that embeddings dominated by a few large values do not
cancel rounding errors [research: vector Q7a]; nuqta's F16 recall is therefore a measured gate (§22), not a claim.

### 9.2 Int8: per-vector symmetric absmax (decision)

For a vector `x` (normalised first if Cosine):

```
s = max_i |x_i| / 127            (s = 0 when x = 0, possible for Dot/Euclidean only; then all codes are 0)
q_i = clamp(round(x_i / s), -127, 127) as i8      (f32::round: half away from zero); q_i = 0 when s = 0
stored: codes q (dimension bytes), scale s (f32), norm_sq = Σ x_i² of the f32 vector (f32)
```

Approximate distances (query quantised the same way, once per query):
- dot ≈ `s_q * s_x * dot_i8(q_q, q_x)`; Cosine/Dot distance = `-dot`.
- Euclidean squared ≈ `max(0.0, norm_sq_q + norm_sq_x - 2 * dot)` (norms exact, from f32). int8 rounding can make
  the raw value negative (e.g. x = q = [1.0, 0.5] gives −0.0079); it is clamped before ranking and before §6.1's
  `-sqrt`.

Justification: per-vector scaling needs no training data, is defined for the first point of an empty collection, never
drifts as the corpus changes and needs no recalibration or rebuild; a collection-level `[min, max]` calibration is
undefined on an empty collection and clips on drift [consult: agy Part 1 specs/02, agy Q4]. Qdrant instead calibrates
per collection with a quantile (examples use 0.99, "1% of extreme values will be excluded") [research: vector Q7b].
The cost of absmax is that one outlier component coarsens that vector's grid (worst-case per-component error `s/2`);
rescoring with f32 originals removes this error from the final ranking.

### 9.3 Oversampling and rescoring

With `Int8 { rescore: true, oversampling }`: the index retrieves `k_eff = ceil(k * oversampling)` candidates (ef is
raised to at least `k_eff`) using int8 distances, computes exact f32 scores for those candidates only, sorts by §6.4
and truncates to `k`. Default oversampling 2.0, the value Qdrant's request examples use [research: vector Q7c].
Rescoring only reranks retrieved candidates; it cannot recover a neighbour the quantized search missed [consult: codex
Part 1 specs/02]. Qdrant does not rescore int8 by default [research: vector Q7b]; nuqta defaults `rescore = true`
because the originals are resident.

With `rescore: false`: f32 originals are not kept; scores returned are the int8 approximations (documented as
approximate); the exact-scan path also uses int8.

Graph construction uses the highest-fidelity representation present (f32 originals for Int8 rescore, else codes);
traversal uses codes.

### 9.4 Memory per point (vectors only; graph adds about `(2m + m/(m-1)) * 4` bytes, payload extra)

| quantization | bytes per point | 100k × 384 |
|---|---|---|
| F32 | 4d | 153.6 MB |
| F16 | 2d | 76.8 MB |
| Int8 rescore | 5d + 8 | 192.8 MB |
| Int8 no rescore | d + 8 | 39.2 MB |

So int8 with rescoring reduces the traversal working set, not resident memory; total RSS is reported by the recall
gate (§22) [consult: codex Part 1 specs/02 "measure ... total resident memory"].

## 10. `PointLog` — durable storage

The HNSW index is in memory and derived; the `PointLog` is the durable source of truth for one store.

### 10.1 Trait

```rust
#[derive(Debug, Clone, PartialEq)]
pub enum PointOp { Upsert(Point), Delete(PointId) }   // Upsert vectors are already in stored f32 form (§6.2)

#[derive(Debug, Clone, PartialEq)]
pub struct LoggedOp { pub lsn: Lsn, pub op: PointOp }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendReceipt { pub incarnation: u64, pub first: Lsn, pub last: Lsn }

#[derive(Debug, Clone, PartialEq)]
pub struct CollectionRecord {
    pub spec: CollectionSpec,
    pub incarnation: u64,      // assigned by create_collection; strictly increasing per log
    pub head_lsn: Lsn,
    pub replay_floor: Lsn,     // Lsn(0) at creation; raised only by prune_tombstones
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotMeta { pub lsn: Lsn, pub len: u64, pub sha256: [u8; 32], pub created_at_ms: i64 }

#[async_trait::async_trait]
pub trait PointLog: Send + Sync + 'static {
    async fn create_collection(&self, spec: &CollectionSpec, created_at_ms: i64) -> Result<EnsureOutcome, NuqtaError>;
    async fn get_collection(&self, name: &CollectionName) -> Result<Option<CollectionRecord>, NuqtaError>;
    async fn list_collections(&self) -> Result<Vec<CollectionRecord>, NuqtaError>;     // sorted by name
    async fn drop_collection(&self, name: &CollectionName) -> Result<bool, NuqtaError>;

    /// Atomic: all ops or none. ops get consecutive lsns head+1..=head+n. Ids unique within ops, else
    /// DuplicateId and nothing is written. Empty ops → Err(InvalidQuery("empty append")).
    /// `incarnation` ≠ the collection's current one → IncarnationChanged, nothing written.
    async fn append(&self, c: &CollectionName, incarnation: u64, ops: &[PointOp]) -> Result<AppendReceipt, NuqtaError>;
    /// Ops with lsn > after, ascending lsn, at most `limit` (1..=10_000). COLLAPSED: only the latest op per
    /// point is guaranteed to be present (earlier superseded ops may be absent).
    /// `incarnation` ≠ current → IncarnationChanged; 0 < after < replay_floor → ReplayGap { floor }.
    async fn read_since(&self, c: &CollectionName, incarnation: u64, after: Lsn, limit: u32)
        -> Result<Vec<LoggedOp>, NuqtaError>;
    async fn head_lsn(&self, c: &CollectionName) -> Result<Lsn, NuqtaError>;

    async fn put_snapshot(&self, c: &CollectionName, meta: &SnapshotMeta, blob: &[u8]) -> Result<(), NuqtaError>;
    async fn list_snapshots(&self, c: &CollectionName) -> Result<Vec<SnapshotMeta>, NuqtaError>; // desc lsn
    async fn read_snapshot(&self, c: &CollectionName, lsn: Lsn) -> Result<Option<Vec<u8>>, NuqtaError>;
    async fn delete_snapshots_before(&self, c: &CollectionName, lsn: Lsn) -> Result<u64, NuqtaError>;
    /// Physically removes Delete records with lsn <= up_to and sets replay_floor := max(replay_floor, up_to),
    /// both in one transaction. Returns how many records were removed.
    async fn prune_tombstones(&self, c: &CollectionName, up_to: Lsn) -> Result<u64, NuqtaError>;
}
```

Incarnation and replay-floor rules (every backend, contract cases PL05, PL07, PL09):
- `create_collection` of an absent collection assigns an `incarnation` strictly greater than any earlier incarnation
  of any collection in that log (including dropped ones), and sets `replay_floor = Lsn(0)`. `Existed` and
  `SpecMismatch` leave the record unchanged.
- `append` and `read_since` check, in this order: collection absent → `CollectionNotFound`; `incarnation` ≠ the
  record's → `IncarnationChanged(name)`; for `read_since` only, `0 < after < replay_floor` → `ReplayGap { floor }`
  (`after = 0` is always allowed). A refused call has no effect.
- The incarnation and floor checks run in the same transaction (append) or read snapshot (read_since) as the write or
  read itself, so a concurrent drop, re-create or prune is either fully before or fully after the call.
- `prune_tombstones(up_to)` sets `replay_floor := max(replay_floor, up_to)` in the same transaction that deletes the
  rows. The floor never decreases within one incarnation.

### 10.2 Collapse semantics (the replay property)

Let `S(x)` be the logical point set after all ops with lsn ≤ x. For every `x` with `x = 0` or
`replay_floor ≤ x ≤ head`, applying (in order) the ops returned by paging `read_since(incarnation, x, ·)` to `S(x)`
yields `S(head)`, where applying `Upsert(p)` sets `p` and `Delete(id)` removes `id` if present (a `Delete` of an absent
id is a no-op). An implementation may therefore keep only the latest record per point (both pg and redb do), or keep
full history. Corollaries: `read_since(Lsn(0))` paged to the end, skipping deletes, is the full current point set;
deletes with lsn ≤ x are not needed for replay from x. Below the floor, deletes may be missing, so `read_since`
refuses with `ReplayGap`. Replay from 0 never needs deletes, so it is always allowed.

Other rules: lsns are strictly increasing in commit order per collection (a reader never later sees a smaller lsn
appear below its cursor — the defect of Gemini's `BIGSERIAL` tailing [consult: codex Q3, agy Part 1 specs/02]);
`create_collection` after `drop_collection` starts again at head 0 and replay_floor 0 with a new, strictly greater
incarnation (§10.1); `put_snapshot` requires `meta.lsn ≤ head`, `meta.len
== blob.len()`, `meta.sha256 == SHA-256(blob)` (else `InvalidQuery`/`Corrupt`), and replaces a snapshot with the same
lsn; `read_snapshot` returns the exact bytes; on any backend error the method returns `Storage` and has no effect.

### 10.3 Retention

`HnswStore` keeps the newest `snapshot.keep` (default 2) snapshots; after writing one it calls
`delete_snapshots_before(oldest kept lsn)` and `prune_tombstones(oldest kept lsn)`. If snapshots are disabled,
recovery is always a full rebuild, which never needs Delete records, so they are pruned up to `applied_lsn` after each
compaction. Every prune raises the collection's persisted `replay_floor` (§10.1), so another handle whose
`applied_lsn` is below it gets `ReplayGap` and reloads (§14.4) instead of silently missing the pruned deletes. Kept
snapshots all have lsn ≥ the floor, so they stay usable for open (§16).

### 10.4 `MemPointLog`

In `nuqta-core`: `Arc<Mutex<MemState>>` (clones share one log, so tests can open two stores on it);
`MemState { colls: BTreeMap<CollectionName, MemColl>, next_incarnation: u64 /* log-wide, starts at 1 */ }`;
`MemColl { record /* CollectionRecord incl. incarnation and replay_floor */, latest: BTreeMap<PointId, (Lsn,
PointOp)>, by_lsn: BTreeMap<Lsn, PointId>, snapshots: BTreeMap<Lsn, (SnapshotMeta, Vec<u8>)> }`. `create_collection`
takes `next_incarnation` and increments it; `append`, `read_since` and `prune_tombstones` apply the §10.1 incarnation
and floor rules under the same lock acquisition as the operation itself. Has an injectable
fault hook (`fail_next(op_kind)`, compiled only under `cfg(any(test, feature = "testkit"))`, §2) used by tests to
prove atomicity and error paths. Passes the PointLog contract.

### 10.5 Binary codecs (`nuqta_core::codec`, version 1, little-endian)

Used by the pg/redb rows and snapshots. Decoding is strict: unknown version or tag, trailing bytes, unsorted or
duplicate keys, invalid UTF-8, or non-finite floats → `Corrupt`.

```
vector   := dim × f32 LE                                   (length checked against the collection dimension)
payload  := u8 ver=1 | u16 n | n × (u16 klen | key | u8 tag | value)   keys strictly ascending by bytes
  tag 0 Null | 1 Bool: u8 0/1 | 2 Int: i64 | 3 Float: f64 | 4 Str: u32 len, bytes
      | 5 StrList: u32 n, n × (u32 len, bytes) | 6 IntList: u32 n, n × i64
spec     := u8 ver=1 | u16 nlen | name | u32 dimension | u8 metric(0 cos,1 dot,2 euclid)
            | u8 quant(0 f32,1 f16,2 int8) [int8: u8 rescore, f32 oversampling]
            | u8 index(0 exact,1 hnsw) [hnsw: u16 m, u16 ef_construction, u64 seed, u8 max_level]
            | u8 has_embedder [u16 len, bytes] | u16 nkeys, nkeys × (u16 len, key, u8 kind)
```

Little-endian is chosen for nuqta codecs (native on all targets); key encodings in redb use big-endian integers so
lexicographic order equals numeric order (§18). A proptest asserts `decode(encode(x)) == x` and that every
non-canonical byte string is rejected.

## 11. `nuqta-hnsw`: in-memory structure

```rust
pub struct HnswStore<L: PointLog> {
    log: L,
    clock: std::sync::Arc<dyn Clock>,
    config: HnswStoreConfig,
    collections: std::sync::RwLock<BTreeMap<CollectionName, std::sync::Arc<CollectionHandle>>>,
}
struct CollectionHandle {
    write_gate: tokio::sync::Mutex<()>,          // serialises log append + apply per collection
    index: std::sync::RwLock<CollectionIndex>,   // readers: query/get/count/scroll; writer: apply
}
struct CollectionIndex {
    spec: CollectionSpec,
    incarnation: u64,                            // from the CollectionRecord at open / ensure_collection / reload;
                                                 // passed to every append and read_since (§10.1)
    applied_lsn: Lsn,
    slots: Vec<SlotMeta>,                        // slot (u32) -> SlotMeta
    by_id: BTreeMap<PointId, u32>,               // live points only; BTreeMap gives scroll order
    live: roaring::RoaringBitmap,                // live slots
    tombstones: u64,                             // slots.len() - live.len()
    vectors: VectorArena,
    graph: Option<Graph>,                        // None for IndexKind::Exact
    key_indexes: KeyIndexes,
    ops_since_snapshot: u64,
    visited_pool: std::sync::Mutex<Vec<VisitedSet>>,
}
struct SlotMeta { id: PointId, lsn: Lsn, level: u8, payload: Option<Payload> /* None once tombstoned */ }
struct VectorArena {                             // flat, slot-major, `dimension` stride
    f32: Option<Vec<f32>>, f16: Option<Vec<half::f16>>, i8: Option<Vec<i8>>,
    scale: Option<Vec<f32>>, norm_sq: Option<Vec<f32>>,
}
struct Graph {
    entry: Option<u32>, top_level: u8,
    layer0: Vec<u32>, layer0_len: Vec<u16>,      // fixed m0 capacity per slot
    upper: BTreeMap<u32, Vec<Vec<u32>>>,         // slot -> levels 1..=level neighbour lists (cap m)
}
```

Slots are dense `u32`, assigned in apply order; a slot is never reused until compaction renumbers. Reaching
`u32::MAX - 1` slots → `CapacityExceeded("slots")` (compaction resolves it). Determinism rule: no `HashMap`/`HashSet`
iteration may influence any output; use `BTreeMap`, `Vec` or Roaring. `VisitedSet` is an epoch-stamped `Vec<u32>`
reused from the pool (O(1) membership, O(1) reset).

```rust
pub struct HnswStoreConfig {
    pub default_ef_search: u32,          // 64
    pub max_batch: usize,                // 4096
    pub planner: PlannerConfig,          // §13
    pub compaction: CompactionConfig,    // tombstone_ratio 0.20, min_tombstones 1000
    pub snapshot: SnapshotConfig,        // every_ops 10_000, keep 2, chunk_bytes 4 MiB, enabled true
}
```

## 12. HNSW algorithm

### 12.1 Level assignment (seeded, order-independent)

```
mL = 1 / ln(m)
h  = splitmix64(seed ^ splitmix64(id_hi64 ^ splitmix64(id_lo64)))     // id = PointId as u128, big-endian halves
u  = ((h >> 11) as f64 + 1.0) / 2^53                                    // u in (0, 1]
level = min(floor(-ln(u) * mL), max_level)
```

`splitmix64` is implemented in `nuqta-core` (the standard constants 0x9E3779B97F4A7C15, 0xBF58476D1CE4E5B9,
0x94D049BB133111EB, shifts 30/27/31); no `rand` dependency. The level is computed once on insert and stored (snapshots
carry it), never recomputed. Level depends only on (seed, id), so rebuilds in any order give each point the same level.

### 12.2 Distances

`dist(a, b)` = internal distance (§6.1) using: construction — highest-fidelity representation (§9.3); query traversal —
query f32 vs stored F32/F16, or int8 codes for Int8. All heaps use `(dist, slot)` with `total_cmp` then slot.

### 12.3 `search_layer`

```
search_layer(q, entries, ef, layer, eligible: Fn(slot)->bool, budget: &mut Budget) -> Result<Vec<(dist,slot)>, Aborted>
  visited := entries; C := min-heap(entries); W := max-heap(entries ∩ eligible)
  while let Some((dc, c)) = C.pop_min():
      if W.len() >= ef and dc > W.peek_max().dist: break
      for e in neighbours(c, layer) in stored order:
          if visited.insert(e):
              d := dist(q, e); budget.charge(1)?            // Aborted when budget exceeded
              if W.len() < ef or d < W.peek_max().dist:
                  C.push((d, e))
                  if eligible(e): W.push((d, e)); if W.len() > ef: W.pop_max()
  return W sorted ascending
```

Tombstoned and filtered-out nodes are traversed (navigation) but never enter `W` [research: vector
Q2-qdrant-lucene].

### 12.4 Neighbour selection (HNSW heuristic)

```
select(base, candidates, M) // candidates sorted by (dist to base, slot), tombstoned slots excluded
  R := []; discarded := []
  for (d, e) in candidates:
      if R.iter().all(|r| d < dist(e, r)): R.push(e) else discarded.push(e)
      if R.len() == M: return R
  for e in discarded: if R.len() == M: break; R.push(e)          // keepPrunedConnections = true
  return R
```

extendCandidates = false. keepPrunedConnections = true is chosen because tombstones and filters remove nodes from
results and a fuller layer 0 keeps the graph navigable; this is a tunable checked by the recall gate.

### 12.5 Insert (slot s, level L)

```
if graph empty or live.is_empty(): entry = s; top_level = L; return   // live is checked before s is added (§14.2 order);
                                                                       // earlier tombstoned slots stay orphaned until compaction or rebuild
ep := [entry]
for lc in (L+1 ..= top_level).rev(): ep := [search_layer(q, ep, 1, lc, |_| true, ∞)[0]]   // navigation only: tombstones are
                                                                       // valid waypoints, and entries ⊆ W so the result is never empty
for lc in (0 ..= min(L, top_level)).rev():
    W := search_layer(q, ep, ef_construction, lc, |_| true, ∞)
    cap := if lc == 0 { 2m } else { m }
    N := select(s, W without tombstones, m)            // m neighbours chosen on every layer
    set neighbours(s, lc) := N
    for n in N: add s to neighbours(n, lc); if len > cap: neighbours(n, lc) := select(n, sorted(neighbours(n,lc)), cap)
    ep := W
if L > top_level: entry = s; top_level = L
```

The upper-layer descent ignores liveness, like query descent (§12.7). The entry point is never moved when it is
tombstoned, because tombstoned slots keep their edges (§14.2). It is reset only when an insert finds no live slot.

### 12.6 Determinism and build mode

All inserts into one collection are applied single-threaded under the index write lock, in log order. Given the same
spec (including seed), the same op sequence and the same build, the graph is identical; a test compares the snapshot
bytes of two independent builds. Rebuild (§14.3, §16) inserts live points in ascending lsn order. A parallel bulk build
is out of scope for v1 (hnsw_rs's parallel insert is exactly what makes its graphs irreproducible [research: vector
Q1e]).

### 12.7 Query on the graph (unfiltered or filtered)

```
ep := entry; for lc in (1..=top_level).rev(): ep := greedy(q, ep, lc)        // ef = 1, filter ignored
ef_eff := max(query.ef or default_ef_search, k_eff)
layer 0: mode Navigate (§13) → search_layer(q, [ep], ef_eff, 0, allowed, budget)
         mode Acorn  (§13) → acorn_search(q, ep, ef_eff, allowed, budget)
take top k_eff, plus every candidate whose distance equals the k_eff-th (Decision 39) → rescore (Int8 rescore)
     → sort §6.4 → truncate k → threshold → attach payload/vector
```

## 13. Filter planner

```rust
pub struct PlannerConfig {
    pub mode: PlannerMode,          // Auto | ForceExact | ForceGraph (ForceGraph: tests/benchmarks only)
    pub exact_max_allowed: u64,     // 1000
    pub exact_max_ratio: f64,       // 0.01
    pub acorn_below_ratio: f64,     // 0.30
}
```

Per query (`n_slots` = graph nodes including tombstones):

| step | rule |
|---|---|
| 1 | `allowed` = live if no filter, else `evaluate(filter) ∧ live` (§7.4). |allowed| = 0 → return `[]`. |
| 2 | Exact scan if any of: `IndexKind::Exact`, `query.exact`, mode `ForceExact`, and under `Auto` only (Decision 41) `|allowed| ≤ max(k_eff, exact_max_allowed)` or `|allowed| / n_slots < exact_max_ratio`. These defaults are hannoy's `linear_below` 1000 / ratio 0.01 [research: vector Q2-arroy-hannoy, Q2-qdrant-lucene]. |
| 3 | Otherwise graph search; layer-0 mode `Acorn` if a filter is present and `|allowed| / n_slots < acorn_below_ratio`, else `Navigate`. |
| 4 | Budget = `|allowed| + 1` distance evaluations (Lucene's visited limit [research: vector Q2-qdrant-lucene]). Exceeded → abandon, run exact scan over `allowed`. |
| 5 | Graph returned fewer than `min(k, |allowed|)` results → run exact scan over `allowed`. |

Steps 4–5 are disabled under `ForceGraph`. Exact scan: compute the score of every slot in `allowed` with the
highest-fidelity representation (§9.3), keep a bounded top-k heap by §6.4. The result is exact for that
representation.

`acorn_search` (ACORN-1 two-hop expansion [research: vector Q2-qdrant-lucene]) is `search_layer` with a different
neighbourhood function and with `C` and `W` restricted to allowed nodes (the entry point may be non-allowed: it is
expanded but never added to `W`):

```
acorn_neighbours(c):           // deterministic order, capped at m0 = 2m
  out := []
  for n in neighbours(c, 0): if allowed(n) and n ∉ out: out.push(n)
  for n in neighbours(c, 0): if !allowed(n): for t in neighbours(n, 0): if allowed(t) and t ∉ out: out.push(t)
      (stop as soon as out.len() == m0)
```

Qdrant's per-payload extra graph edges are not built (too complex for this engine) [research: vector
Q2-qdrant-lucene]. `count` and `scroll` never use the graph.

## 14. Writes, tombstones, compaction, concurrency

### 14.1 Write path (upsert / delete)

```
validate (§4) → normalise (Cosine) → acquire write_gate (async)
ops := upserts as PointOp::Upsert;
       deletes: one PointOp::Delete for every distinct requested id, whether or not it is live in this handle's index
       (the local index may be stale)
if ops empty → release, return
if log.head_lsn(c) > applied_lsn → catch_up(c, head) (§14.4)                 // freshness check before writing
receipt := log.append(c, incarnation, ops).await?    // durable first; on Err nothing changed
if receipt.first != applied_lsn + 1 → catch_up(c, receipt.first − 1), then apply(ops, lsns)
else apply(ops, lsns)                                // apply runs under the index write lock
release write_gate
```

`apply` takes the std write lock per op (readers interleave between ops; §5.2) and skips any op whose lsn ≤
`applied_lsn` (a reload during catch-up may already have replayed it). Apply cannot fail except by capacity or
poisoning; a poisoned lock makes every later call return `Poisoned` (the owner reopens the store, which rebuilds from
the log).

`delete` returns the number of requested ids live in the index immediately before their Delete is applied. A Delete
of a non-live id is a no-op in apply (§10.2). The freshness check makes this the number of ids that existed when no
other writer commits to one of those ids between the check and the append; if one does, the collapsed log (§10.2) can
hide that write from catch-up and the count is best effort, while the log and every handle's index stay correct.

On `IncarnationChanged` from `append`, the handle reloads (§14.4) and returns `CollectionNotFound` if the collection
is gone. Otherwise it retries the call once against the reloaded index, with spec validation repeated; if the
reloaded spec differs from the spec the call was validated against (a SpecMismatch with the new spec), the call
returns `SpecMismatch` without writing. The same applies when catch-up after a successful append finds that the
receipt's incarnation is no longer current (the write landed in a dropped incarnation).

### 14.2 Apply semantics

- Upsert of a new id: new slot, store representations, key-index postings, graph insert (§12.5), `live.insert`.
- Upsert of an existing id whose stored-form vector is bit-identical to the new one: payload-only update in place
  (postings updated, slot lsn updated, no graph change).
- Upsert of an existing id with a different vector: tombstone the old slot, then insert as new.
- Delete: tombstone the slot. Tombstone = `live.remove`, payload dropped, postings removed, `by_id.remove`; the vector
  and graph edges remain for navigation and are excluded from results and from new neighbour selection. Delete of an
  id that is not live: no index change (only `applied_lsn` advances).
- `applied_lsn := lsn`; `ops_since_snapshot += 1`.

### 14.3 Compaction

`needs_compaction` = `tombstones ≥ compaction.min_tombstones` and `tombstones / slots.len() ≥
compaction.tombstone_ratio` (defaults 1,000 and 0.20; the ratio is the Gemini draft's value, kept as a tunable). Runtime-agnostic
three-phase API (the CPU-heavy phase is synchronous so the caller can run it on a blocking thread):

```rust
impl<L: PointLog> HnswStore<L> {
    pub fn maintenance_status(&self, c: &CollectionName) -> Result<MaintenanceStatus, NuqtaError>;
    pub fn prepare_compaction(&self, c: &CollectionName) -> Result<CompactionJob, NuqtaError>; // clone live set at applied_lsn X (read lock)
    // CompactionJob::build(self) -> BuiltIndex   — sync, no locks; inserts live points in ascending lsn order
    pub async fn finish_compaction(&self, built: BuiltIndex) -> Result<CompactionReport, NuqtaError>;
        // write_gate; read_since(job incarnation, X) paged → apply to built; swap under write lock; snapshot if enabled.
        // ReplayGap or IncarnationChanged → the job is discarded and the handle reloads (§14.4)
    pub async fn snapshot(&self, c: &CollectionName) -> Result<SnapshotMeta, NuqtaError>;
    pub async fn refresh(&self, c: &CollectionName) -> Result<u64, NuqtaError>; // catch_up to log head
}
pub struct MaintenanceStatus { pub live: u64, pub tombstones: u64, pub applied_lsn: Lsn,
    pub ops_since_snapshot: u64, pub needs_compaction: bool, pub needs_snapshot: bool }
```

The build of a replacement runs off-lock with catch-up before publication [consult: codex Q4]. `needs_snapshot` =
`snapshot.enabled` and `ops_since_snapshot ≥ snapshot.every_ops`. nuqta never schedules maintenance itself; the
host that owns the concrete `HnswStore` does.

Host maintenance loop (normative for any host; daromadar's host is `daromadar-daemon`, §5.6): on a fixed interval
(daromadar: 60 s, no config key), for each collection in `list_collections`, call
`maintenance_status`; if `needs_compaction`, run `prepare_compaction` → `CompactionJob::build` on a blocking thread →
`finish_compaction` (which snapshots); else if `needs_snapshot`, call `snapshot`. At most one compaction per
collection runs at a time (a second `prepare_compaction` while one is outstanding → `InvalidQuery("compaction in
progress")`). Errors are logged and retried on the next tick; they never affect queries.

### 14.4 Concurrency model

`std::sync::RwLock` per collection for the index plus a `tokio::sync::Mutex` write gate; whole-index copy-on-write with
`ArcSwap` is not used (an O(N) clone per write) [consult: agy Q4; plan §02]. Queries hold the read lock for their whole
duration and are CPU-bound; a caller that cannot accept a block of that length on an async worker calls them from a
blocking thread (nuqta-hnsw has no tokio `rt` feature and does not spawn).
`catch_up(c, target)`: page `read_since(incarnation, applied_lsn)` up to `target`, applying each op. `ReplayGap` or
`IncarnationChanged` → reload. It runs from the write path's freshness check, when `append` reveals that another
handle or process wrote to the log (`receipt.first != applied_lsn + 1`), and from `refresh` (target = head).

Reload: re-read the `CollectionRecord`. If it is absent, remove the handle. Otherwise build a fresh `CollectionIndex`
as §16 open does for one collection (newest valid snapshot with lsn ≥ `replay_floor`, then replay; else rebuild from
`Lsn(0)`), with the record's incarnation, replaying up to the catch-up target; a `ReplayGap` during that replay
(a concurrent prune) → retry once from a re-read record. Swap the new index in under the index write lock.

This keeps every handle correct when other handles or processes write, compact, prune, drop or recreate the same log;
a handle sees foreign writes only on its next write or `refresh`. It is not replication.

## 15. Snapshot format (version 1)

A snapshot is a self-contained image of one `CollectionIndex` at `applied_lsn`, including tombstoned slots (their
vectors are needed for navigation), so loading it and replaying `read_since(snapshot_lsn)` reproduces the original
in-memory state exactly.

```
magic        8 bytes  "NUQTASN\x01"
format       u16      = 1
header_len   u32
header       spec codec (§10.5) | u64 snapshot_lsn | u32 slot_count | u64 live_count
             | u32 entry_slot (u32::MAX = none) | u8 top_level | u8 kernel_flags (bit0 simd-wide; informational)
slots        slot_count × (16-byte id | u64 lsn | u8 level | u8 flags bit0=tombstone)
vectors      per representation present, in this order: f32 (slot_count×d×4) | f16 (slot_count×d×2)
             | i8 (slot_count×d) | scale (slot_count×4) | norm_sq (slot_count×4)
graph        (absent for Exact) layer0: slot_count × (u16 len | len × u32) ; upper: u32 count, count × (u32 slot,
             u8 levels, levels × (u16 len | len × u32))
payloads     live_count × (u32 slot | u32 len | payload codec)
trailer      32 bytes SHA-256 of all preceding bytes
```

All integers little-endian. Writing: serialise under the read lock into a `Vec<u8>`, compute SHA-256, call
`put_snapshot`. Loading verifies, in order: length ≥ minimum, magic, format = 1, trailer digest, spec equals the
collection's spec, `snapshot_lsn ≤ head`, every count and length consistent, neighbour slots < slot_count. Any failure
→ the snapshot is rejected with a reason (logged by the caller through `OpenReport`), the next older snapshot is tried,
and finally a rebuild from the log; a bad snapshot never fails `open`. Unknown future format versions are rejected the
same way.

## 16. Open and recovery

```rust
impl<L: PointLog> HnswStore<L> {
    pub async fn open(log: L, clock: Arc<dyn Clock>, config: HnswStoreConfig) -> Result<(Self, OpenReport), NuqtaError>;
}
pub struct OpenReport { pub collections: Vec<CollectionOpen> }
pub struct CollectionOpen { pub name: CollectionName, pub source: OpenSource /* Snapshot{lsn} | Rebuilt | Empty */,
    pub rejected_snapshots: Vec<(Lsn, &'static str)>, pub replayed_ops: u64, pub elapsed_ms: i64 /* via Clock */ }
```

For each collection from `list_collections`: try snapshots newest first (§15), skipping any with lsn < the record's
`replay_floor` as rejected (reason "below replay floor"); on success replay `read_since(incarnation, lsn)` paged;
otherwise rebuild: page `read_since(incarnation, Lsn(0))`, skip deletes, insert in ascending lsn. Every replay passes
the record's incarnation, and the index stores it (§11). A `ReplayGap` during snapshot replay (a concurrent prune)
→ retry that collection once from a re-read record. `open` is eager for all collections. `ensure_collection` on the
store writes `create_collection` to the log first, then reads the `CollectionRecord` and creates the empty in-memory
index with its incarnation; `drop_collection` drops in the log first, then removes the handle.

## 17. `nuqta-pg` — PostgreSQL `PointLog`

Schema `nuqta`, own migration table, runtime `sqlx::query` with binds only (brief §3). The migration interface has the
same shape as zaamin-pg's (spec 01 §10.1) and daromadar-store-pg's (spec 13 §3.3), so the orchestrator (spec 13 §3.4,
spec 10 §5.2) treats every schema alike:

```rust
// nuqta-pg
pub struct PgPointLog { /* pool */ }
impl PgPointLog { pub fn new(pool: sqlx::PgPool) -> Self; }
pub const SCHEMA: &str = "nuqta";
pub const EXPECTED_VERSION: i32 = 1;                       // highest embedded migration
pub async fn migrate(owner: &sqlx::PgPool) -> Result<MigrationReport, MigrateError>;
pub async fn check_schema(app: &sqlx::PgPool) -> Result<SchemaStatus, MigrateError>;
pub struct MigrationReport { pub applied: Vec<i32>, pub already: Vec<i32> }
pub struct SchemaStatus { pub db_version: i32, pub expected: i32 }
#[derive(Debug, thiserror::Error)]
pub enum MigrateError {                    // each variant carries an #[error("…")] message in the style of spec 13 §3.3
    ChecksumMismatch { version: i32 }, DatabaseAhead { db: i32, binary: i32 }, Gap { missing: i32 },
    Sql { version: i32, sqlstate: String }, Unavailable,
}
```

`migrate` runs on ONE connection taken from the owner pool:
1. `SELECT pg_advisory_lock(hashtextextended('nuqta._migrations', 0))` (spec 13 §3.4 per-schema key convention; it
   nests inside spec 10's outer `MIGRATE_LOCK_KEY` when daromadar's orchestrator calls it).
2. Bootstrap outside the numbered files, autocommit, idempotent: `CREATE SCHEMA IF NOT EXISTS nuqta;` and
   `CREATE TABLE IF NOT EXISTS nuqta._migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL, checksum BYTEA
   NOT NULL, applied_at_ms BIGINT NOT NULL);`.
3. Read applied rows. Applied version > `EXPECTED_VERSION` → `DatabaseAhead`; recorded checksum (SHA-256 of the file
   bytes, CRLF → LF) ≠ embedded → `ChecksumMismatch`; non-contiguous set → `Gap`. In all three cases nothing is
   applied.
4. For each embedded file `crates/nuqta-pg/migrations/NNNN_<name>.sql` (`include_str!`) not yet applied, in order:
   `BEGIN` → execute (`sqlx::raw_sql`; same **Probe** as spec 13 §3.3) → insert `(version, name, checksum,
   applied_at_ms = (extract(epoch from clock_timestamp())*1000)::bigint)` → `COMMIT`. A failure rolls back that file
   and stops.
5. `pg_advisory_unlock(...)`; return the report.

`check_schema` runs as the app role and returns `db_version = max(version)` (0 if the schema or table is absent).
The migrations create no roles and nuqta-pg defines no grant routine: daromadar's orchestrator applies spec 13 §4.3's
generic engine rule to schema `nuqta` (USAGE on the schema, DML on all tables, USAGE/SELECT on sequences, then
INSERT/UPDATE/DELETE revoked on `nuqta._migrations`), which is exactly what `PgPointLog` needs; its USAGE on sequences
is granted with the other grants and covers `nuqta.incarnation_seq`, which `create_collection`'s `nextval` needs.
Another host grants the same set itself. `0001_init.sql` has not shipped, so the incarnation and replay-floor columns
are part of it and `EXPECTED_VERSION` stays 1.

```sql
-- 0001_init.sql (schema nuqta and nuqta._migrations already exist: migrate step 2)
CREATE SEQUENCE nuqta.incarnation_seq;               -- create_collection inserts nextval('nuqta.incarnation_seq')

CREATE TABLE nuqta.collections (
    name           TEXT    PRIMARY KEY CHECK (name ~ '^[a-z0-9][a-z0-9_.:-]{0,127}$'),
    spec           BYTEA   NOT NULL,                 -- spec codec v1
    dimension      INTEGER NOT NULL CHECK (dimension BETWEEN 1 AND 4096),
    metric         TEXT    NOT NULL CHECK (metric IN ('cosine','dot','euclidean')),
    incarnation    BIGINT  NOT NULL,
    head_lsn       BIGINT  NOT NULL DEFAULT 0 CHECK (head_lsn >= 0),
    replay_floor   BIGINT  NOT NULL DEFAULT 0 CHECK (replay_floor >= 0),
    created_at_ms  BIGINT  NOT NULL
);

CREATE TABLE nuqta.points (
    collection     TEXT    NOT NULL REFERENCES nuqta.collections(name) ON DELETE CASCADE,
    point_id       UUID    NOT NULL,
    lsn            BIGINT  NOT NULL CHECK (lsn > 0),
    deleted        BOOLEAN NOT NULL,
    vector         BYTEA,                            -- dimension × f32 LE; NULL iff deleted
    payload        BYTEA,                            -- payload codec v1; NULL iff deleted
    PRIMARY KEY (collection, point_id),
    CHECK ((deleted AND vector IS NULL AND payload IS NULL)
        OR (NOT deleted AND vector IS NOT NULL AND payload IS NOT NULL))
);
CREATE UNIQUE INDEX points_collection_lsn ON nuqta.points (collection, lsn);

CREATE TABLE nuqta.snapshots (
    collection     TEXT    NOT NULL REFERENCES nuqta.collections(name) ON DELETE CASCADE,
    lsn            BIGINT  NOT NULL,
    chunk_no       INTEGER NOT NULL CHECK (chunk_no >= 0),
    chunk_count    INTEGER NOT NULL CHECK (chunk_count > 0),
    total_len      BIGINT  NOT NULL,
    sha256         BYTEA   NOT NULL CHECK (octet_length(sha256) = 32),
    created_at_ms  BIGINT  NOT NULL,
    data           BYTEA   NOT NULL,
    PRIMARY KEY (collection, lsn, chunk_no),
    CHECK (chunk_no < chunk_count)
);
```

Payloads and vectors are `BYTEA` with nuqta's codec, not `JSONB`: JSONB normalises numbers to `numeric`, so a `Float`
with an integral value (e.g. 1e15) would read back as an integer and change filter results. No SQL ever filters on
payloads; filtering happens in memory.

Statements (one transaction each):

```sql
-- append(c, incarnation, ops): lock the collection row until commit, so lsn order == commit order
UPDATE nuqta.collections SET head_lsn = head_lsn + $2 WHERE name = $1 AND incarnation = $8 RETURNING head_lsn;
--   no row → re-select by name: absent → CollectionNotFound, present → IncarnationChanged (rollback, nothing written)
INSERT INTO nuqta.points (collection, point_id, lsn, deleted, vector, payload)
SELECT $1, t.id, t.lsn, t.deleted, t.vector, t.payload
FROM UNNEST($3::uuid[], $4::bigint[], $5::bool[], $6::bytea[], $7::bytea[]) AS t(id, lsn, deleted, vector, payload)
ON CONFLICT (collection, point_id) DO UPDATE
  SET lsn = EXCLUDED.lsn, deleted = EXCLUDED.deleted, vector = EXCLUDED.vector, payload = EXCLUDED.payload;

-- read_since(c, incarnation, after, limit): one REPEATABLE READ transaction
SELECT incarnation, replay_floor FROM nuqta.collections WHERE name = $1;
--   none → CollectionNotFound; incarnation ≠ $inc → IncarnationChanged; 0 < after < replay_floor → ReplayGap{floor}
SELECT point_id, lsn, deleted, vector, payload FROM nuqta.points
WHERE collection = $1 AND lsn > $2 ORDER BY lsn LIMIT $3;

-- create_collection: INSERT (..., incarnation = nextval('nuqta.incarnation_seq'), replay_floor = 0, ...)
--   ON CONFLICT (name) DO NOTHING; then SELECT spec and compare bytes → Created/Existed/SpecMismatch
-- drop_collection: DELETE FROM nuqta.collections WHERE name = $1   (cascade)
-- put_snapshot: DELETE same (collection, lsn); INSERT chunks of config.chunk_bytes (default 4 MiB)
-- list_snapshots: complete snapshots only (count(chunk_no) = chunk_count), ORDER BY lsn DESC
-- read_snapshot: SELECT data ORDER BY chunk_no; verify total_len and sha256 → else Corrupt
-- prune_tombstones: one transaction:
--   UPDATE nuqta.collections SET replay_floor = GREATEST(replay_floor, $2) WHERE name = $1;   -- none → CollectionNotFound
--   DELETE FROM nuqta.points WHERE collection = $1 AND deleted AND lsn <= $2
```

Decoded rows are validated (vector length = 4 × dimension, payload codec) → `Corrupt` on violation. One `append`
(≤ 4096 ops) runs the `INSERT … UNNEST` in sub-statements of at most 512 rows inside the same transaction, so the
append stays atomic while each statement stays bounded (≤ 512 × (16 KiB vector + 64 KiB payload)).

## 18. `nuqta-redb` — redb `PointLog`

`RedbPointLog::new(Arc<redb::Database>)`; the same file may host other engines' tables (all nuqta tables are prefixed
`nuqta_`). All tables are `TableDefinition<&[u8], &[u8]>` with hand-built keys; no `Option<&str>`-style value encodings
(their encoding changed in redb 5 [research: deps Q3-redb]). `cp(name)` = `u8 len | name bytes`.

| table | key | value |
|---|---|---|
| `nuqta_meta` | `b"incarnation_seq"` | `u64 LE` (last incarnation assigned in this file) |
| `nuqta_collections` | `name bytes` | `u64 incarnation LE | u64 head_lsn LE | u64 replay_floor LE | i64 created_at_ms LE | spec codec` |
| `nuqta_points` | `cp(name) | 16-byte id` | `u64 lsn LE | u8 deleted | [vector | payload codec]` |
| `nuqta_points_by_lsn` | `cp(name) | u64 lsn BE` | `16-byte id` |
| `nuqta_snapshots` | `cp(name) | u64 lsn BE` | `u64 len | 32-byte sha256 | i64 created_at_ms | u32 chunk_count` |
| `nuqta_snapshot_chunks` | `cp(name) | u64 lsn BE | u32 chunk BE` | chunk bytes (≤ 4 MiB) |

Each trait method is one redb transaction (`create_collection`: increment `nuqta_meta.incarnation_seq` and write the
collection row with that incarnation and replay_floor 0; `append`: check the incarnation, update head, for each op
remove the old `points_by_lsn` entry of that id, write `points` and `points_by_lsn`, commit; `prune_tombstones`: raise
`replay_floor` and remove the Delete rows). `read_since` runs in one read transaction: check incarnation and floor
(§10.1), then range `points_by_lsn` from `cp | (after+1) BE`.
redb's file format is stable and 5.0 is current; a future redb major may need a copy-migration [research: deps
Q3-redb]. Tests use `redb::backends::InMemoryBackend` with `Builder::create_with_backend` [research: deps Q3-redb].

## 19. `nuqta-qdrant` — `VectorStore` over Qdrant gRPC

`QdrantStore::connect(QdrantConfig { url, api_key: Option<String>, collection_prefix: String /* "nuqta_" */,
timeout_ms: u64 })`. qdrant-client needs tonic and prost but no build-time `protoc` [research: deps Q1-other-majors].
**Probe:** qdrant-client's TLS feature selection must not pull aws-lc-rs or native-tls (brief §1 one `ring` provider);
local Qdrant on loopback uses plaintext gRPC. The api key is supplied by the composition root and never logged;
daromadar reads it from the file named by `qdrant.api_key_file` and takes `url` from the same `[qdrant]` table
(spec 10 §9.2).

### 19.1 Collections and spec storage

Qdrant has no place for nuqta's full spec (seed, index kind, embedder tag), so the adapter keeps a reserved collection
`<prefix>_meta` (vector size 1) with one point per nuqta collection: id = the first 16 bytes of
SHA-256("nuqta-meta:" + name) read as a UUID, payload `{spec: <spec codec bytes base64>}`. `ensure_collection`
compares against it. Qdrant collection name = `prefix + name` (**Probe:** Qdrant's allowed name characters accept
`.` and `:`; otherwise map them to `_` and keep the mapping injective by rejecting nuqta names that would collide).

| nuqta | Qdrant |
|---|---|
| dimension, metric | vectors config `size`, `distance` Cosine / Dot / Euclid |
| `F16` | vector datatype float16 [research: vector Q7a] |
| `Int8 {rescore, oversampling}` | scalar quantization int8, quantile 0.99 [research: vector Q7b]; search params `quantization.rescore`, `quantization.oversampling` |
| `Hnsw {m, ef_construction}` | hnsw config `m`, `ef_construct` |
| `Hnsw.seed`, `max_level` | not supported (stored in meta only) |
| `Exact` | every query sets search params `exact = true` |
| `query.ef` | search params `hnsw_ef` |

**Probe:** the exact qdrant-client field names above (`ScalarQuantization`, `Datatype::Float16`, `MinShould`,
`SearchParams { hnsw_ef, exact, quantization }`) at the pinned version.

### 19.2 Ids, payloads, scores

- `PointId` ↔ Qdrant UUID point id (string form).
- `PayloadValue` ↔ Qdrant `Value`: Null ↔ null, Bool ↔ bool, Int ↔ integer, Float ↔ double, Str ↔ string, lists ↔
  list values. **Probe:** a `Float` with an integral value (e.g. 2.0) reads back as double, not integer.
- Vectors: Cosine vectors are normalised by the adapter before upload (so `get` returns the §6.3 form); **Probe:**
  Qdrant returns the stored vector unchanged for Cosine collections.
- Scores: Cosine and Dot pass through; Euclid: `score = -qdrant_score`. **Probe:** Qdrant's Euclid score is the
  non-squared L2 distance ordered ascending.
- `score_threshold` is applied client-side after re-sorting (identical to §5.1); results are re-sorted by §6.4.
- `get` aligns Qdrant's found-points list to the input order with `None` for missing; `count` uses exact counting;
  `scroll` uses Qdrant scroll with `offset = after` successor semantics (**Probe:** Qdrant scroll order for UUID ids
  equals nuqta's byte order; if not, the adapter returns `Unsupported("scroll order")` and the contract case is
  capability-gated).

### 19.3 Filter mapping

| nuqta | Qdrant |
|---|---|
| `must` / `must_not` | `must` / `must_not` |
| `should`, `min_should = None` | `should` |
| `should`, `min_should = Some(n)` | `min_should { conditions, min_count: n }` (no plain `should`) |
| `Eq{Bool/Int/Str}` | field match bool / integer / keyword |
| `In` | match any (keywords or integers); mixed-type `In` → split into a nested `should` |
| `RangeI64` / `RangeF64` | range (f64 bounds) |
| `Prefix` | `Unsupported("prefix")` in v1 |
| `IsNull` | is_null condition |
| `HasKey` | `must_not: [is_empty]` |
| `HasId` | has_id condition |
| `Nested` | nested filter condition |

### 19.4 Parity limits (documented, capability-gated in the contract)

1. `Prefix` unsupported.
2. Qdrant range matches any numeric value, so a key holding both `Int` and `Float` values filters differently; i64
   bounds beyond ±2^53 lose precision as f64.
3. `HasKey` maps to NOT is_empty, which differs for keys holding `Null` or an empty list (**Probe:** Qdrant
   `is_empty`/`is_null` definitions).
4. Ties at the k-boundary: Qdrant's order among equal scores is unspecified, so the SET returned at the boundary may
   differ from nuqta; the adapter re-sorts what it receives.
5. Scores differ in low bits (different kernels); contract tolerance 1e-4.
6. Int8 quantization uses Qdrant's quantile calibration, not §9.2; recall differs.
7. No seeded determinism; no snapshots/PointLog (Qdrant is its own persistence).

## 20. `nuqta-embed`

### 20.1 `Embedder` trait (in `nuqta-core`)

Synchronous and object-safe: inference is CPU-bound, so callers run it on a blocking thread; the trait stays
runtime-agnostic.

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pooling { Cls, Mean, Hash }

#[derive(Debug, Clone, PartialEq)]
pub struct EmbedderInfo {
    pub model_id: String,          // e.g. "BAAI/bge-small-en-v1.5"
    pub revision: String,          // pinned commit hash (40 hex) or "1" for HashEmbedder
    pub dims: u32,
    pub pooling: Pooling,
    pub normalized: bool,          // outputs unit-norm
    pub query_prefix: String,      // prepended by embed_query
    pub passage_prefix: String,    // prepended by embed_passages
    pub max_tokens: u32,           // truncation length
    pub recommended_metric: Metric,
}
impl EmbedderInfo { pub fn tag(&self) -> String /* "{model_id}@{revision}" → CollectionSpec.embedder */; }

pub trait Embedder: Send + Sync {
    fn info(&self) -> &EmbedderInfo;
    fn embed_passages(&self, texts: &[&str]) -> Result<Vec<Vector>, EmbedError>;   // len == texts.len()
    fn embed_query(&self, text: &str) -> Result<Vector, EmbedError>;
}

#[derive(Debug, thiserror::Error)]
pub enum EmbedError {
    #[error("empty input at index {0}")]          EmptyInput(usize),     // empty or whitespace-only
    #[error("batch of {0} exceeds 256")]          BatchTooLarge(usize),
    #[error("model unavailable: {0}")]            ModelUnavailable(&'static str),
    #[error("digest mismatch for {file}")]        DigestMismatch { file: String },
    #[error("download failed: {0}")]              Fetch(String),
    #[error("model load failed: {0}")]            Load(String),
    #[error("inference failed: {0}")]             Inference(String),
}
```

Output vectors always have length `dims`, are finite, and are L2-normalised when `normalized`. Texts are never
included in errors. Texts longer than `max_tokens` after tokenisation are truncated (not an error).

### 20.2 Built-in embedders

| impl | feature | model | dims | pooling | licence / size |
|---|---|---|---|---|---|
| `CandleBert` | `candle` | `BAAI/bge-small-en-v1.5` (default) | 384 | CLS, then L2 normalise | MIT, 133 MB [research: vector Q5] |
| `StaticEmbedder` | `model2vec` | `minishlab/potion-retrieval-32M` (small/fast) | 512 | mean of token vectors, normalise | MIT, 129 MB [research: vector Q4c, Q5] |
| `StaticEmbedder` | `model2vec` | `minishlab/blink-8M` (smallest) | 256 | mean, normalise | MIT, 31 MB [research: vector Q4c] |
| `HashEmbedder` | always | `nuqta/hash-v1` | configurable (default 64) | feature hashing | own code |

Quality context (not a gate): MTEB retrieval bge-small 51.68 vs potion-retrieval-32M 35.06 on the same (v1) benchmark;
blink-8M's 38.86 is from MTEB(eng, v2) at 256 dims and is not comparable [research: vector Q4c]. candle runs
BERT-architecture models on CPU with default features and no MKL/Accelerate [research: vector Q4a]. The brief fixes
bge-small as default (brief §1); consultants differed (codex preferred Model2Vec potion-base-8M first [consult: codex
Q5]; agy preferred candle + bge-small [consult: agy Q5]).

`CandleBert`: files `config.json`, `tokenizer.json`, `model.safetensors`; candle `bert` module (`BertModel`), CPU
device, F32; tokenise with truncation at 512 and padding to the batch's longest sequence; attention mask applied; take
the hidden state of token 0 (CLS); L2 normalise; batch ≤ 32 per forward pass. `query_prefix` for bge-small-en-v1.5 is
"Represent this sentence for searching relevant passages: " and `passage_prefix` is empty — **Probe:** confirm the
exact instruction string on the model card at the pinned revision. **Probe:** candle's `BertModel::forward` signature
and the safetensors-from-bytes loader name at the pinned candle version; how to bound candle's CPU thread count.

`StaticEmbedder` (own Model2Vec inference, replacing `model2vec-rs` §2): parse `model.safetensors` with nuqta's own
safetensors reader (8-byte LE header length, JSON header via `serde_json`, raw little-endian tensor data; dtypes F32
and F16 supported, others → `Load`), tokenise with `tokenizers` (no special tokens added), average the embedding rows
of the token ids, L2 normalise. **Probe:** the Model2Vec file names, embedding tensor name, whether unknown/pad tokens
are skipped, and the `normalize` flag in `config.json`; step P records golden vectors for 32 fixed texts into
`crates/nuqta-embed/testdata/probes/model2vec_golden.json` (computed by an independent port of the reference
implementation's inference, Decision 37), and the integration test requires cosine ≥ 0.9999 per text. Settled by
PE-1 (Decision 37): both built-in models keep one F32 tensor `embeddings` in `model.safetensors`, tokenise with a
WordPiece `tokenizer.json`, set `"normalize": true`, and the reference drops the unknown-token id before the mean;
the runner's constructors `StaticEmbedder::potion_retrieval_32m` and `StaticEmbedder::blink_8m` use these facts.

`HashEmbedder { dims }`: lowercase; tokens = maximal runs of Unicode alphanumerics; features = each token plus each
character 3-gram of `"^" + token + "$"`; for each feature `h = fnv1a64(feature bytes)`, `idx = h % dims`, `sign =
if h >> 63 == 1 { -1.0 } else { 1.0 }`, `v[idx] += sign`; if all-zero (no alphanumerics) → `EmptyInput`; L2 normalise.
`query_prefix`/`passage_prefix` empty. Deterministic across platforms; used by every fast-tier test that needs
embeddings. Not for production retrieval.

### 20.3 Model files: pinning, download, cache

```rust
pub struct ModelFile { pub path: &'static str, pub sha256: &'static str /* 64 hex */, pub size: u64 }
pub struct ModelManifest { pub model_id: &'static str, pub revision: &'static str /* 40 hex */,
    pub files: &'static [ModelFile], pub dims: u32, pub licence: &'static str }
pub const BGE_SMALL_EN_V1_5: ModelManifest;  pub const POTION_RETRIEVAL_32M: ModelManifest;  pub const BLINK_8M: ModelManifest;

/// Origins a Fetcher must allow: the resolve host plus the hosts it redirects file downloads to.
pub const MODEL_ORIGINS: &[&str];   // "https://huggingface.co" + the redirect origins recorded in step P

#[async_trait::async_trait]
pub trait Fetcher: Send + Sync {
    /// GET url, following redirects only within MODEL_ORIGINS; Err if the body exceeds max_bytes.
    /// Implemented by the composition root with its HTTP client.
    async fn get(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>, EmbedError>;
}
pub trait ModelCache: Send + Sync {
    fn read(&self, model_id: &str, revision: &str, path: &str) -> Result<Option<Vec<u8>>, EmbedError>;
    fn write_atomic(&self, model_id: &str, revision: &str, path: &str, bytes: &[u8]) -> Result<(), EmbedError>;
}
pub async fn ensure_model(m: &ModelManifest, cache: &dyn ModelCache, fetcher: Option<&dyn Fetcher>)
    -> Result<ModelFiles, EmbedError>;
```

`ensure_model`, per file: read from cache → if present and SHA-256 matches → use; if present and mismatched → treat as
absent. Absent: no fetcher → `ModelUnavailable("not cached")`; else `fetcher.get(url, size)` with url
`https://huggingface.co/{model_id}/resolve/{revision}/{path}` (**Probe:** the resolve URL form serves the exact file
bytes at a commit hash), verify size and SHA-256 (`DigestMismatch` on failure, nothing written), `write_atomic`.
**Probe:** the origins the resolve URL redirects to for each pinned file (for example a separate download/CDN host);
step P records them in `MODEL_ORIGINS`, and the integrity guarantee rests on the SHA-256 pin, not on the origin set.
daromadar's `Fetcher` is the egress HTTP client with `EgressPurpose::ModelDownload { origins }`, `origins` =
`MODEL_ORIGINS` (spec 06), which follows redirects only inside that set.
`FsModelCache { root }` (in `nuqta_embed::system`) stores `root/<model_id with "/" → "__">/<revision>/<path>`, writing
`<path>.partial`, fsync, rename. daromadar passes `<data>/models/` (brief §3). Models are never downloaded in the fast
or slow tiers. The manifests' `revision`, `sha256` and `size` values are recorded in build step P (**Probe:** each
model's pinned commit and file digests); a fast test fails while any manifest still holds a placeholder (all-zero
digest or revision).

### 20.4 Source layout and coverage

| file | contents | compiled when | coverage |
|---|---|---|---|
| `src/lib.rs` | module declarations, re-exports of nuqta-embed's own types | always | Fast95 |
| `src/hash.rs` | `HashEmbedder` | always | Fast95 |
| `src/manifest.rs` | `ModelFile`, `ModelManifest`, the three manifest constants, `MODEL_ORIGINS` | always | Fast95 |
| `src/fetch.rs` | `Fetcher`, `ModelCache`, `ensure_model`, `ModelFiles` | always | Fast95 |
| `src/safetensors.rs` | own safetensors reader (§20.2) | always | Fast95 |
| `src/pool.rs` | pooling, L2 normalisation, prefix application, batch checks shared by both runners | always | Fast95 |
| `src/testkit.rs` | `tiny_bert()`, tiny Model2Vec fixture, `MemModelCache` | `cfg(any(test, feature = "testkit"))` | Fast95 |
| `src/system.rs` | `FsModelCache` | always | excluded with all `system` modules (spec 00) |
| `src/candle_bert.rs` | `CandleBert` runner | feature `candle` | `COVERAGE_EXEMPT_FILES` |
| `src/static_embedder.rs` | `StaticEmbedder` runner | feature `model2vec` | `COVERAGE_EXEMPT_FILES` |

The two runner files are the `nuqta-embed` entries of spec 00's `COVERAGE_EXEMPT_FILES`, with reason "feature-gated
model runners; checked against real model files in the integration tier (golden vectors)". They are still exercised
in the fast tier on the tiny fixtures whenever their features are on (§Tests); the exemption only keeps the crate's
95 % gate from depending on which features a given build unifies. Every other file of the crate must reach the gate
on its own, so logic that needs neither candle nor `tokenizers` (mean/CLS pooling over plain `f32` rows, L2
normalisation, prefix application, batch-size checks) lives in `src/pool.rs`, not in the runner files; the runners
keep only model loading, tokenizer calls and the forward pass.

## 21. Contract macros

Feature `testkit` of `nuqta-core` (dev edges only, spec 00 R8) exposes `nuqta_core::contract::{vector_store,
point_log}` (one `pub async fn` per case) and two macros that expand to a module of `#[tokio::test]` functions, so every backend runs the same cases:

```rust
nuqta_core::assert_vector_store_contract!(hnsw_mem, async { HnswStore::open(MemPointLog::new(), clock(), cfg()).await.unwrap().0 }, VectorStoreCaps::FULL);
nuqta_core::assert_vector_store_contract!(hnsw_mem_exact, async { /* same */ }, VectorStoreCaps::FULL, IndexKind::Exact);
nuqta_core::assert_point_log_contract!(mem, async { MemPointLog::new() });

pub struct VectorStoreCaps { pub prefix_filter: bool, pub null_and_has_key_exact: bool,
    pub tie_cut_by_id: bool, pub scroll_by_id: bool, pub score_tolerance: f32 }
// FULL = all true, tolerance 1e-5;  QDRANT = prefix/null_has_key/tie_cut false, scroll per probe, tolerance 1e-4
```

The optional fourth argument of `assert_vector_store_contract!` is the `IndexKind` the cases put into their specs
(default `IndexKind::Hnsw(HnswParams::default())`) and the optional fifth the `Quantization` (default `F32`), so a
backend runs the contract once per index kind and quantization (Decision 40).

Feature `testkit` of `nuqta-hnsw` (dev edges only, like nuqta-core's) exposes `nuqta_hnsw::contract::hnsw_store` and
`nuqta_hnsw::assert_hnsw_store_contract!(name, async { log_factory })`, where the factory returns a closure that opens
a new `L` handle on ONE shared underlying log (a `MemPointLog` clone, `PgPointLog::new(pool.clone())`,
`RedbPointLog::new(db.clone())`), so the HS cases can run two `HnswStore`s on one log. nuqta-core cannot host these
cases because it does not depend on `nuqta-hnsw`.

Each case creates its own uniquely named collection (`contract-<case>-<n>`) so cases may run concurrently against one
backend. Vector store cases (VS), point log cases (PL) and HnswStore cases (HS):

| id | case |
|---|---|
| VS01 | ensure creates; second identical ensure → `Existed`; differing spec (each field) → `SpecMismatch` |
| VS02 | invalid specs rejected (dim 0/4097, bad name, m 3, oversampling 0.5/NaN, duplicate indexed key) |
| VS03 | every method on a missing collection → `CollectionNotFound`; drop missing → `false` |
| VS04 | drop removes points; re-create is empty |
| VS05 | upsert/get roundtrip per metric × quantization (payload equal; vector equal within stored-form fidelity §6.3) |
| VS06 | overwrite replaces vector and whole payload; old keys gone; old vector no longer matches |
| VS07 | dimension mismatch / NaN / Inf / BadNorm (Cosine zero; norm² > 1e30) reject the whole batch; count unchanged |
| VS08 | duplicate id in batch → `DuplicateId{index}`; batch > max → `BatchTooLarge`; empty batch → Ok no-op |
| VS09 | invalid payload (key syntax, NaN float, long string, long list, size) rejected |
| VS10 | delete counts existing only; missing ignored; duplicate input once; deleted absent from get/query/count/scroll |
| VS11 | empty collection: query `[]`, count 0, scroll `{[], None}` |
| VS12 | score convention: hand-computed scores for Cosine/Dot/Euclidean within tolerance |
| VS13 | Cosine scaling invariance; `get` returns unit-norm vectors for Cosine |
| VS14 | ties: identical vectors under different ids return in ascending id order (gated by `tie_cut_by_id` for the boundary cut) |
| VS15 | k > live returns all live; `score_threshold` removes results only; `with_payload`/`with_vector` flags honoured |
| VS16 | filter truth table on a fixed 24-point fixture: each §7.2 row incl. missing key, type mismatch, lists, empty list, `must_not` on missing key — query, count and scroll agree with the expected id sets |
| VS17 | `min_should`, nested filters, `HasId`, `Prefix` (gated), `IsNull`/`HasKey` (gated) |
| VS18 | invalid filters (§7.3 each rule) and invalid queries (k 0/1001, ef 0, NaN threshold, bad query vector) |
| VS19 | scroll pagination: limit 7 over 50 points, deletes between pages, each surviving point exactly once, ascending |
| VS20 | `get` alignment: mixed present/missing/duplicate ids |
| VS21 | concurrency: 8 tasks upserting disjoint ids while 8 tasks query; final count and get correct |
| VS22 | differential: 200 seeded random op sequences vs `ExactStore`; get/count/scroll identical, exact queries identical within tolerance |
| PL01 | create/get/list; identical create `Existed`; differing spec `SpecMismatch` |
| PL02 | append assigns consecutive lsns from head+1; receipt incarnation/first/last; head_lsn |
| PL03 | append to missing collection → `CollectionNotFound`; duplicate ids → `DuplicateId`, nothing written; empty → error |
| PL04 | read_since ascending, limit and paging; deletes appear as `Delete` |
| PL05 | replay property §10.2 for every x in {0} ∪ [replay_floor, head] on a seeded op sequence (with and without a prior prune) |
| PL06 | vector bytes bit-exact roundtrip incl. -0.0 and subnormals; payload roundtrip all value types |
| PL07 | drop cascades points and snapshots; re-create starts at head 0 and replay_floor 0; re-create gets a strictly greater incarnation; append/read_since with the old incarnation → `IncarnationChanged`, nothing written |
| PL08 | snapshots: put/list (desc)/read exact bytes; same lsn replaces; lsn > head rejected; bad digest rejected; multi-chunk (> chunk size) |
| PL09 | delete_snapshots_before; prune_tombstones removes only deletes ≤ lsn and keeps replay property for x ≥ lsn; replay_floor = max of up_to values; read_since(0 < after < floor) → `ReplayGap`; read_since(0) still allowed |
| PL10 | two handles appending concurrently: unique, strictly increasing lsns; read_since sees all |
| PL11 | (fakes with fault hook only) failed append leaves head and contents unchanged |
| HS-foreign-prune | stores A and B on one log; A applies point P; B deletes P, snapshots twice and prunes; `A.refresh()` → P absent in get/count/query |
| HS-foreign-delete | B inserts X; A (not refreshed) `delete([X])` returns 1, and X is absent from A, from B after refresh, and from a reopened store |
| HS-recreate | A at applied_lsn 500; B drops, recreates with a different dimension, and writes exactly 500 ops; `A.upsert` → reloads and returns `SpecMismatch` (or `CollectionNotFound` if B dropped without recreating) per §14.1, and A never holds old-incarnation points |

Run matrix (crate that hosts the run in parentheses, §2 dev-edge rule): fast tier — `ExactStore`, `MemPointLog`
(nuqta-core), `HnswStore<MemPointLog>` with Exact and Hnsw specs, all quantizations, plus the HS cases (nuqta-hnsw),
`RedbPointLog`, `HnswStore<RedbPointLog>` and the HS cases on `InMemoryBackend` (nuqta-redb). Integration tier —
`PgPointLog`, `HnswStore<PgPointLog>` and the HS cases (nuqta-pg), `RedbPointLog` on a temp file (nuqta-redb),
`QdrantStore` with `VectorStoreCaps::QDRANT` (nuqta-qdrant).

## 22. Recall gate (slow tier)

Runs as `::slow::` tests in `nuqta-hnsw` (brief §11), built with `opt-level = 2` for `nuqta-core` and `nuqta-hnsw`
through `[profile.dev.package.nuqta-core]` / `[profile.dev.package.nuqta-hnsw]` entries in spec 00's workspace
manifest (`package."*"` covers only non-member dependencies) (debug builds of the full matrix are too slow
[consult: agy Q4]); held-out queries, selectivity buckets, a recall
denominator for fewer than ten eligible points, timing and RSS as codex required [consult: codex Q4].

Protocol:
1. Data (`nuqta_core::testkit::clustered`, SplitMix64-driven, Box–Muller normals): N = 10,000 points, d = 128,
   64 cluster centres uniform on the unit sphere, point = centre + N(0, 0.15²) per component; for Dot, each point is
   additionally scaled by a factor uniform in [0.5, 1.5]. Seed `0x5EED_0001`. Ids = UUIDs from the same stream.
2. Payload per point i: `bucket: Int(i mod 100)` (indexed Integer), `tag: Str("t{i mod 8}")` (indexed Keyword),
   `cluster: Int(c)`, `flag: Bool(i mod 3 == 0)`.
3. Queries: Q = 200 held-out vectors from the same generator (seed `0x5EED_0002`), never inserted.
4. Filters: F0 none; F1 broad `RangeI64 bucket < 50` (50 %); F2 combined `must[RangeI64 bucket < 60, Eq tag in
   {t0..t3} via In] ∧ must_not[Eq flag true]` (≈ 20 %); F3 selective `RangeI64 bucket < 5` (5 %, ACORN path).
5. Index: `Hnsw { m: 16, ef_construction: 200, seed: 42, max_level: 16 }`, ef = 64, k = 10, planner `ForceGraph` (so
   recall measures the graph, not the exact fallback); then the same queries under `Auto` must score ≥ the
   `ForceGraph` value for that cell.
6. Tombstone phase: delete a seeded 30 % of points, rerun F0 and F1 (no compaction).
7. Ground truth: `ExactStore` with the same filter, f32. recall@10 per query = |returned ∩ truth| / min(10, |allowed|),
   where a returned id also counts as a hit if its exact f32 score ≥ the exact 10th score − 1e-6 (tie tolerance);
   cell recall = mean over queries.
8. Matrix: {Cosine, Dot, Euclidean} × {F32, F16, Int8 rescore oversampling 2.0} × {F0, F1, F2, F3, F0-after-delete,
   F1-after-delete} = 54 cells. The test prints a table (recall, p50/p95 query µs, build ms, RSS bytes of the index via
   `size_of`-based accounting) and writes it to `target/nuqta-recall.json`.

Initial thresholds (gate fails below):

| cell group | F32 | F16 | Int8 rescore |
|---|---|---|---|
| F0, F1 | ≥ 0.95 | ≥ 0.95 and ≥ F32 − 0.01 | ≥ 0.94 and ≥ F32 − 0.02 |
| F2 | ≥ 0.93 | ≥ F32 − 0.01 | ≥ F32 − 0.02 |
| F3 (ACORN) | ≥ 0.90 | ≥ F32 − 0.01 | ≥ F32 − 0.02 |
| after 30 % deletes | ≥ 0.93 | ≥ F32 − 0.01 | ≥ F32 − 0.02 |

These replace the draft's unsourced "<0.1 % recall delta" with measured relative gates [research: vector Q7a,
Recommendations]. Ratchet: after the first green run on the reference machine, any absolute threshold more than 0.03
below the measured value is raised to measured − 0.02 and committed; thresholds are never lowered without a recorded
decision in this spec. The tuning defaults (§11 `HnswStoreConfig`, §12.4 keepPrunedConnections, §13 planner
constants) stay as written; the recall matrix and spec 15's retrieval evaluation may change them, and every change is
recorded under "Decisions taken in this spec" with the measured table that justified it (Decision 27).

Fast-tier smoke (debug build, ≤ 100 ms): N = 300, d = 32, Cosine F32, F0 and F1, recall@10 ≥ 0.90 [consult: agy Q4].

## 23. Benchmark targets

Targets, not guarantees; machine: the dev machine (Intel Mac, macOS 26.7.3, brief §4c), release build, baseline
target CPU, single query thread. Measured by `cargo run --release -p nuqta-hnsw --example bench` and
`-p nuqta-embed --example bench --features candle,model2vec`; results recorded in `docs/bench/nuqta.md`.

| benchmark | target |
|---|---|
| exact scan, 100k × 384 f32, k = 10 | p50 ≤ 25 ms |
| HNSW query, 100k × 384 f32, m 16, ef 64, k 10, unfiltered | p50 ≤ 2 ms, recall@10 ≥ 0.95 |
| HNSW build, 100k × 384 f32, m 16, ef_construction 200, single thread | ≤ 180 s |
| snapshot load + replay 0 ops, 100k × 384 | ≤ 3 s (excluding log read time) |
| `CandleBert` bge-small, short texts (≈ 16 tokens), batch 32 | ≥ 2,000 texts/min [research: vector Q4a proposal] |
| `StaticEmbedder` potion-retrieval-32M, short texts, one thread | ≥ 50,000 texts/s (README reports 1.13M/s on other hardware [research: vector Q4c]) |

No primary-source throughput figure exists for candle bge-small on Intel x86_64 [research: vector Open questions].

## Tests

Fast tier (`cargo nextest run --workspace --lib`, no network/DB/containers/models):
- `nuqta-core`: validation table (one test per §4 row); codec roundtrip + rejection proptests (§10.5); kernel vs f64
  reference proptests, remainder lengths 0..=17, `simd-wide` bit-equality; normalisation; int8 quantize/dequantize
  error bound `|x_i − s q_i| ≤ s/2`; int8 Euclidean known-answer test with x = q = [1.0, 0.5] (raw approximation
  −0.0079, clamped to 0, score −0.0); proptest that no-rescore Euclidean scores are finite and ≤ 0 for random vectors,
  including identical query/stored pairs; filter evaluator truth table (§7.2) and indexed-vs-scan property (§7.4); filter
  validation (§7.3); `ExactStore` contract; `MemPointLog` contract incl. PL11; `copy_collection` parity true/false;
  splitmix64 known-answer vectors; level distribution test (10^5 ids: fraction at level ≥ 1 within ±10 % of 1/m).
- `nuqta-hnsw`: contract over `HnswStore<MemPointLog>` for Exact and Hnsw × {F32, F16, Int8 rescore, Int8
  no-rescore}; maintenance (`needs_snapshot` threshold, second `prepare_compaction` rejected while one is outstanding); planner routing table (each §13 step forced by a fixture, asserted
  through a `PlanTrace` debug output); visited-budget fallback; fewer-than-k fallback; ACORN neighbour order; heuristic
  selection on a hand-built 2-D fixture; tombstone navigation (entry point deleted, still correct); insert after the
  single top-layer node is deleted (no panic, and the new point is reachable through the graph without the §13 step 5
  fallback, asserted via `PlanTrace`); overwrite of the only point with a different vector (the new slot becomes the
  entry, and a following insert links to it); delete all points, then insert (the entry is reset, and the graph serves
  the query without fallback); the determinism snapshot-bytes test repeated over these three sequences; payload-only
  update keeps slot; overwrite tombstones old slot; compaction trigger thresholds and three-phase compaction with
  writes during build (result equals ExactStore under ForceExact); determinism (two builds → identical snapshot
  bytes); snapshot write/load equality (queries bit-identical before/after reopen); corrupt snapshot (flipped byte,
  truncated, wrong magic, future version, spec mismatch) → falls back to older snapshot, then rebuild, `OpenReport`
  reasons; foreign-write catch-up (two stores on one `MemPointLog`: the HS cases HS-foreign-prune, HS-foreign-delete
  and HS-recreate of §21, plus `delete` of a non-live id logs a `Delete` and returns 0); poisoned lock → `Poisoned`; capacity error path
  via a test-only slot limit; recall smoke (§22).
- `nuqta-embed`: `HashEmbedder` known-answer vectors, empty input, determinism; `ensure_model` with fake `Fetcher` +
  `MemModelCache` (cached hit, cached-but-corrupt refetch, digest mismatch writes nothing, oversize, no fetcher →
  `ModelUnavailable`); manifest placeholder test; own safetensors reader (valid, truncated, bad header, unsupported
  dtype); `pool.rs` (CLS and mean pooling, normalisation, prefix application, batch limit 256); `StaticEmbedder` and
  `CandleBert` (feature-gated) on tiny generated fixtures (`testkit::tiny_bert()`:
  hidden 8, 1 layer, WordLevel tokenizer JSON, SplitMix weights; tensor names as candle's bert module expects —
  **Probe:** names), checking shape, normalisation, prefix application, truncation and batch equality
  (`embed_passages([a,b])[0] == embed_passages([a])[0]` within 1e-6).
- `nuqta-redb`: PointLog contract, `HnswStore<RedbPointLog>` vector-store contract (Hnsw, F32 and Int8 rescore) and
  the HS cases on `InMemoryBackend`; key encoding order tests.
- `nuqta-pg`, `nuqta-qdrant`: pure mapping functions only (filter → Qdrant condition tree, score conversion, id and
  payload conversion, collection name mapping, SQL parameter building, migration file checksum with CRLF → LF).
- `nuqta-embed`: `MODEL_ORIGINS` contains `https://huggingface.co` and only `https` origins.

Slow tier (`::slow::`): recall gate (§22); proptest with 10,000 cases for codec and filter; 5,000-op random
differential HnswStore vs ExactStore with interleaved compaction and reopen; crash-point fuzzing with `MemPointLog`
fault hook at every append (reopen equals ExactStore replay of committed ops).

Integration tier (env-gated per spec 11's rule: the engine-local name first, then the workspace name —
`NUQTA_IT_PG_URL` → `DAROMADAR_IT_PG_URL`, `NUQTA_IT_QDRANT_URL` → `DAROMADAR_IT_QDRANT_URL`, `NUQTA_IT_MODELS_DIR` →
`DAROMADAR_IT_MODELS_DIR`; `NUQTA_IT_REQUIRED=1` or `DAROMADAR_IT_REQUIRED=1` turns a missing service into a
failure; the models directory holds pre-downloaded, digest-pinned files in the `FsModelCache` layout of §20.3 and is
never filled by a test; `cargo xtask it-setup` fills it from the manifests of §20.3 (spec 11 §5.3). A set directory
that lacks a pinned file, or holds one failing its size or SHA-256 pin, fails the test: `ensure_model` with
`fetcher = None` returns `ModelUnavailable` (a file failing its pin counts as absent, §20.3; `DigestMismatch` arises
only on the fetch path), asserted as a failure, never as a skip):
- `PgPointLog` contract; migration idempotence, `ChecksumMismatch`, `DatabaseAhead`, `Gap`; `check_schema` as an app
  role holding only spec 13 §4.3's generic grants; `PgPointLog` works with exactly those grants (including `nextval`
  on `nuqta.incarnation_seq`); `HnswStore<PgPointLog>` contract and the HS cases; kill-and-reopen
  (drop pool mid-sequence) equals committed state; concurrent appends from two pools (PL10) prove lsn/commit order;
  100 MB multi-chunk snapshot.
- `RedbPointLog` on a temp file: contract; reopen after process-style drop.
- `QdrantStore` contract with `VectorStoreCaps::QDRANT`; parity run of VS16 fixture recording which rows differ; each
  **Probe** in §19 becomes an assertion here.
- `CandleBert` with the real bge-small files: golden vectors (step P fixture, cosine ≥ 0.999); `StaticEmbedder`
  golden vectors (cosine ≥ 0.9999); real-embedding recall report on a fixed corpus (report only in v1).

## Out of scope for v1

- Parallel/multi-threaded HNSW build; disk-resident (mmap) vectors; product/binary quantization; Qdrant-style
  payload-aware extra edges; sparse or multi-vector points.
- fastembed/ONNX Runtime and tract-onnx embedders (tract is a possible later route for ONNX-only models [research:
  vector Q4b]); multilingual models (opt-in later: multilingual-e5-small via candle needs "query: "/"passage: "
  prefixes [research: vector Q6]).
- usearch, hnsw_rs, diskann backends (watch items) [research: vector Q2-usearch, Q2-diskann].
- Multi-process replicas of one collection.

## Decisions taken in this spec

1. Own HNSW in `nuqta-hnsw`; no `hnsw_rs` (no deletion, hard-coded seed 397, lifetime-bound reload, unconditional
   mmap-rs) [research: vector Q1a, Q1e, Q1-lifetime, Q1-deps, Q2-verdict]. codex suggested wrapping a pinned `hnsw_rs`
   [consult: codex Q4]; agy and the research favour own code [consult: agy Q4]; the plan chose own code.
2. `IndexKind::Exact` exists so the "exact first" milestone ships on the same store and persistence.
3. Level = function of (seed, PointId) via SplitMix64, not an RNG stream; no `rand`/`rand_chacha` dependency.
4. keepPrunedConnections = true, extendCandidates = false; tombstones excluded from neighbour selection.
5. Planner constants: exact if |allowed| ≤ max(k_eff, 1000) or ratio < 1 %; ACORN below 30 % allowed ratio; visited
   budget |allowed|+1; fewer-than-k fallback. The 30 % ACORN switch is this spec's choice, validated by the gate.
6. Int8 = per-vector symmetric absmax (justified §9.2); rescore default on, oversampling 2.0; F16 stores no originals.
7. Euclidean score = −L2 (non-squared), per the brief's assignment; codex suggested negative squared L2 [consult: codex
   Part 1 specs/02].
8. Filter additions: `HasId` and `Nested`; no Float equality; strict typing (Int vs Float never cross-match); list
   values match if any element matches.
9. `get` returns `Vec<Option<PointRecord>>` aligned to input; `delete` returns count of existing points; duplicate ids
   in an upsert batch are an error; empty batch is a no-op.
10. Batch visibility is not atomic for concurrent readers; durability is atomic per append.
11. `PointLog` with collapse semantics; pg/redb keep one row per point; lsn allocated under the collection row lock
    (commit order = lsn order).
12. Vectors and payloads stored as nuqta binary codec in `BYTEA`, not `JSONB` (numeric normalisation would change
    types).
13. Snapshots are self-contained (include tombstoned vectors), SHA-256 trailer, format version 1, chunked 4 MiB; keep 2.
14. Concurrency: per-collection `std::sync::RwLock` + `tokio::sync::Mutex` write gate; no whole-index `ArcSwap`.
15. Foreign-write catch-up on append/refresh, made safe by collection incarnation, a persisted replay floor and
    unconditional delete logging (correctness, not replication).
16. `Embedder` is synchronous; lives in `nuqta-core` and is not re-exported by `nuqta-embed` (one path:
    `nuqta_core::Embedder`); `nuqta-embed` default features empty. `daromadar-memory` needs `nuqta-embed` only as a
    dev-dependency (`HashEmbedder`); spec 00 lists that R1 exception.
17. `StaticEmbedder` re-implements Model2Vec inference (own safetensors reader); neither `model2vec-rs` (forces
    `tokenizers/esaxx_fast`, which no other dependent can switch off because features only add [research: vector
    Q4f]) nor the `safetensors` crate is a dependency.
18. `ModelCache` trait injected alongside `Fetcher`; `FsModelCache` in `nuqta_embed::system`.
19. All embedders reject empty/whitespace-only text with `EmptyInput`.
20. Qdrant adapter keeps specs in a reserved `<prefix>_meta` collection; `Prefix` unsupported there.
21. redb adapter contract runs in the fast tier on `InMemoryBackend` (in-process, no I/O).
22. Integration env vars `NUQTA_IT_*` with fallback to `DAROMADAR_IT_*`; the models variable is
    `NUQTA_IT_MODELS_DIR` → `DAROMADAR_IT_MODELS_DIR` (spec 11's name), replacing `NUQTA_IT_MODEL_DIR`.
23. No new crates beyond the six in brief §2.
24. Test-only code (`contract`, `testkit`, contract macros, `MemPointLog::fail_next`, nuqta-embed's `testkit`) sits
    behind a feature named `testkit`, enabled on dev edges only; spec 00 R8 checks `testkit` as well as `test-util`.
25. `nuqta-embed` file layout fixed (§20.4); only `src/candle_bert.rs` and `src/static_embedder.rs` are coverage-exempt,
    and shared pooling/normalisation code is kept out of them in `src/pool.rs`.
26. `HnswParams` implements `Default` with the §3 defaults. `copy_collection` never changes a spec; a quantization or
    embedder change is a new collection generation, a backend change alone is a copy (§5.5–5.6, owned by spec 15
    §8.6).
27. Tuning defaults (HNSW parameters, `default_ef_search`, keepPrunedConnections, planner constants, recall
    thresholds) stay as written; the slow-tier recall matrix and spec 15's retrieval evaluation may change them, and
    each change is recorded here (resolution B3). No change recorded yet.
28. `nuqta-pg` exposes `SCHEMA`, `EXPECTED_VERSION`, `migrate`, `check_schema` and `MigrateError` with the same shape
    as zaamin-pg and daromadar-store-pg; its advisory-lock key is spec 13 §3.4's `hashtextextended('nuqta._migrations',
    0)` (replacing the earlier fixed `0x6e75_7174_615f_6d67`), and the bootstrap of the schema and `_migrations` table
    runs outside the numbered files. nuqta defines no grant routine; spec 13 §4.3's generic engine rule applies
    (resolution A14).
29. The `HnswStore<RedbPointLog>` and `HnswStore<PgPointLog>` contract runs are hosted by `nuqta-redb` and `nuqta-pg`
    (dev edge to `nuqta-hnsw`), so `nuqta-hnsw`'s dev closure has no `redb` or `sqlx` (spec 00 R2).
30. Maintenance (compaction, snapshots) is scheduled by the host that owns the concrete `HnswStore`; in daromadar that
    is `daromadar-daemon` on a fixed 60 s tick, because `daromadar-memory` holds only `Arc<dyn VectorStore>` (§14.3).
31. Model downloads are allowed only from `MODEL_ORIGINS` (Hugging Face resolve host plus probe-recorded redirect
    origins), which daromadar passes as `EgressPurpose::ModelDownload { origins }` (spec 06); integrity rests on the
    SHA-256 pin.
32. `PointLog::append` and `read_since` take the collection `incarnation`; `CollectionRecord` carries `incarnation`
    and `replay_floor`; new errors `IncarnationChanged` and `ReplayGap`. pg gets `nuqta.incarnation_seq` and two
    columns in the unshipped `0001_init.sql` (`EXPECTED_VERSION` stays 1); redb gets the `nuqta_meta` table (§10.1,
    §17, §18).
33. The HnswStore write path runs a `head_lsn` freshness check (catch-up when the log head is ahead) before every
    append, in addition to the receipt check. Without it a stale handle could not count a delete of a point another
    writer inserted, because the collapsed log hides the superseded insert (§10.2); the HS-foreign-delete case depends
    on it. The cost is one `head_lsn` read per write. Under a concurrent foreign write to the same ids the `delete`
    count is best effort (§14.1).
34. `nuqta-hnsw` gets a `testkit` feature exposing `assert_hnsw_store_contract!` (cases HS-*, two stores on one log),
    run by `nuqta-hnsw`, `nuqta-redb` and `nuqta-pg` (§21); dev edges only (spec 00 R8).
35. HNSW insert (§12.5): the upper-layer descent ignores liveness, like query descent, so a tombstoned entry with no
    neighbours never yields an empty candidate list; the entry point is reset only when an insert finds no live slot,
    never merely because it is tombstoned (a reviewer's "move the entry whenever it is not live" was not adopted:
    tombstoned slots keep their edges and stay valid waypoints).
36. The int8 Euclidean approximation is clamped at 0 (§9.2), so no score is NaN.
37. Probe PE-1 (2026-12-03) settled the model manifests (§20.3) from downloads of the pinned commits:
    `BAAI/bge-small-en-v1.5@5c38ec7c405ec4b44b94cc5a9bb96e735b38267a`,
    `minishlab/potion-retrieval-32M@6fc8051fab2a1e0ee76689cf08c853792ac285e7` and
    `minishlab/blink-8M@54c84674b9493639220a4762db2ce261a61daa4d`, three files each (`config.json`, `tokenizer.json`,
    `model.safetensors`), with sizes and SHA-256 in `nuqta_embed::manifest`. The resolve URL at a commit hash serves
    that commit's bytes (the response names the commit; the large files' Hub LFS SHA-256 equals the local digest).
    Small files redirect within `https://huggingface.co`; the `model.safetensors` files redirect to
    `https://us.aws.cdn.hf.co`, so `MODEL_ORIGINS` holds both (observed from the dev machine; the pin, not the origin,
    carries integrity, Decision 31). Model2Vec facts (§20.2): one F32 tensor `embeddings` (63,091 × 512 and
    30,000 × 256), no `weights` or `mapping` tensor, a WordPiece tokenizer whose `[UNK]` has id 1 (potion) and 0
    (blink), `"normalize": true`, and blink sets `"max_length": 8192` (potion none, so model2vec's default 512
    applies); model2vec 0.11.0 tokenises without special tokens and drops the unknown-token id before the mean. Changed
    from the text before: the golden vectors are not from the model2vec package, which is not installed on the dev
    machine (step P installs nothing), but from an independent standard-library port of model2vec 0.11.0's encode
    (tokenizer steps ported from tokenizers 0.23.2; `crates/nuqta-embed/testdata/probes/model2vec_golden.py`, run
    with `python3 -I` on the pinned files); the Rust `StaticEmbedder` reproduces all 64 vectors at cosine
    ≥ 0.9999 in the integration tier. model2vec 0.11.0's `encode` runs in its Rust backend, model2vec-rs 0.5.1, whose
    source (read on 2026-12-03) tokenises without special tokens, truncates the ids to `max_length`, skips the
    unknown-token id, averages the rows and L2-normalises, as the port does; for texts longer than
    `max_length × median token length` characters it also cuts the text first, which none of the 32 texts reaches. A later run of the package itself may replace the file. `CandleBert` has no
    golden vectors yet; its integration test checks shape, normalisation, the query prefix and a ranking sanity case.
38. `F16` collections reject a stored component outside ±65,504 (§4) with `NonFinite { index, pos }`, because
    `f16::from_f32` turns it into ±infinity, which breaks §6.1's finite scores (inf·0 is NaN) and makes every
    snapshot of the index fail its checks. The other choice, saturating to ±65,504, was not taken: it would change
    the stored vector silently. The rule is in `nuqta_core::validate`, so every backend, `ExactStore` included,
    rejects the same points; query vectors are not affected (they stay f32). VS07 checks it.
39. The graph path keeps the candidates tied with the k_eff-th before the final sort (§12.7). Heaps order by
    (distance, slot) (§6.4), so cutting at exactly k_eff would cut a run of equal distances by slot, that is by
    insertion order, while `HnswStore` declares `VectorStoreCaps::FULL` (`tie_cut_by_id`). With the ties kept, the
    §6.4 sort cuts them by id. Ties beyond the beam (`ef`) stay out, as any approximate search may miss them. The
    contract also runs once with the small-allowed and ratio rules of §13 step 2 turned off, so the graph path, not
    only the exact scan, answers it (`nuqta-hnsw`'s `hnsw_index_graph_planner` run).
40. `assert_vector_store_contract!(name, factory, caps)` takes an optional fourth argument, the `IndexKind` the cases
    put into their specs (default `Hnsw(HnswParams::default())`), and an optional fifth, the `Quantization` (default
    `F32`), because the run matrix (§21, §Tests) runs the `HnswStore` contract for Exact and Hnsw × {F32, F16, Int8
    rescore, Int8 no-rescore} and the cases build their own specs (VS05 and VS07 still build their quantized specs
    themselves). Under F16 and Int8 without rescoring the cases compare against stored-form fidelity instead of bit
    equality: a vector component within half an f16 ulp or half an int8 code step of its input (VS05's bounds), a
    score within the backend tolerance plus 2·10⁻³ (F16) or 0.25 (Int8 without rescoring, approximate by §9.3) times
    max(1, |exact score|), a Cosine norm within 10⁻³ or 10⁻² of 1; VS22's exact queries there require every result
    to be a matching point with its exact score within that tolerance and no point missing whose exact score beats
    the worst result's by more than twice it. F32 and Int8 with rescoring keep the exact checks.
41. §13 step 2's small-allowed rule (`|allowed| ≤ max(k_eff, exact_max_allowed)`) applies under `Auto` only, like
    the ratio rule; the text marked only the ratio rule. `ForceGraph` exists so that the recall gate measures the
    graph (§22 step 5), and §22's selective filter F3 leaves 500 allowed points, fewer than `exact_max_allowed`, so
    with the rule on, its `ForceGraph` cells would measure the exact scan. `IndexKind::Exact`, `query.exact` and
    `ForceExact` still choose the exact scan in every mode.

## Changes from the Gemini draft

- Renamed `suraagh` → `nuqta` (brief §1 D3); `munshid`/`munshi` references removed.
- `hnsw_rs` + `ArcSwap` replaced by an own HNSW with `RwLock` (reasons in Decision 1) [research: vector Q1a, Q1e,
  Q1-lifetime; consult: agy Part 1 specs/02].
- fastembed/ORT with bge-base / multilingual-e5-base (768 d) replaced by candle + bge-small-en-v1.5 (384 d) default,
  Model2Vec static options and a hash test embedder; no ONNX Runtime (no x86_64 macOS binaries since 1.24, ort-sys has
  no x86_64-apple-darwin row) [research: vector Q3a, Q3b, Q3c, Q4-draft-models]; embedder moved out of the index
  crate into `nuqta-embed` [consult: agy Q5, codex Q5].
- Dimension is per collection (no 768 assumption); embedder tag part of the spec [research: vector Q4-draft-models].
- `PointId(Uuid)` kept; `Vector`, `Payload` gained `Null` and `IntList`; untagged serde (Int/Float ambiguity) replaced
  by tagged serde and a binary codec.
- Score convention made explicit and uniform (higher is better; Euclidean −L2; draft mixed "1 − dot" and squared L2 in
  comments) [consult: codex Part 1 specs/02].
- Filter AST: added the missing `Prefix` [consult: agy Part 1 specs/02], plus `min_should`, `IsNull`, `HasKey`,
  `HasId`, nesting, exact missing-key and type-mismatch semantics, validation rules.
- Planner: draft's "< 10 % selectivity → exact" replaced by the hannoy/Lucene-derived rules, ACORN-1 two-hop, visited
  budget and fewer-than-k fallbacks [research: vector Q1b, Q2-qdrant-lucene].
- Quantization: unsourced "< 0.1 % recall delta" removed [research: vector Q7a]; per-collection `[min, max]` int8
  calibration (undefined on an empty collection) replaced by per-vector absmax [consult: agy Q4]; rescoring defined
  precisely (needs resident originals; reranks candidates only) [research: vector Q7b, Q7c; consult: codex Part 1
  specs/02]; memory table added.
- Persistence: `suraagh_points` with `BIGSERIAL seq_no` and Valkey-notified replica tailing removed (sequences commit
  out of order; replicas dropped) [research: priorart B3c via brief §1; consult: codex Q3, agy Q3]; replaced by the
  `PointLog` trait, schema `nuqta` with lsn under row lock and its own migrator (spec 13 §3.4 convention), redb
  layout, versioned checksummed snapshots. Writers sharing one log stay correct through collection incarnations, a
  persisted replay floor and unconditional delete logging (§10.1, §14.4), which the draft's tailing lacked.
- Distance kernels specified (safe, deterministic, optional `wide`; no `std::simd`) [research: vector Q8a–Q8c].
- Recall gate moved to the slow tier with an exact protocol, held-out queries, tie-tolerant recall and ratcheted
  thresholds; fast-tier smoke added [consult: agy Q4, codex Q4]. Draft's single "≥ 0.95 everywhere" replaced.
- Qdrant adapter: "1:1 translation" claim replaced by an explicit mapping and parity-limits list.
- "Seamless hot-swapping" to Qdrant replaced by `copy_collection` with a parity report and a cutover that
  `daromadar-memory` runs (spec 15 §8.6); a quantization change is a new collection generation, not a swap (§5.5–5.6).
- Embedder trait kept in the core crate as in the draft, but with one import path (`nuqta_core::Embedder`, no
  re-export) and test-only code behind a dev-only `testkit` feature (§2).
- Contract macro split into `assert_vector_store_contract!` and `assert_point_log_contract!` with enumerated cases.

## Open questions

1. Qdrant parity items marked **Probe** in §19 (Euclid score form, `is_null`/`is_empty` semantics, scroll order for
   UUIDs, integral-double roundtrip, collection-name characters, TLS features).
2. Whether eager `open` of all collections is acceptable for startup time at the 10^6-point end of the personal-scale
   range, or the host needs lazy per-collection open.
