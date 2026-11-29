# 02 — `suraagh`: Standalone Pure-Rust Geometric Vector Database

`suraagh` (سراغ — Latent Trace / Vector Signal) is a **pure geometric vector database engine** (`MIT OR Apache-2.0`), NOT an Elasticsearch-style full-text search server. It does one thing well: high-dimensional vector storage, metric distance computation (`Cosine`, `Dot`, `Euclidean`), `f32`/`f16`/`Int8` scalar quantization, typed payload metadata filtering, HNSW graph navigation, and seamless hot-swapping to external **Qdrant** (`suraagh-qdrant`) via a shared `VectorStore` trait.

---

## 1. Crate Split

- **`crates/suraagh-core` (`0` I/O):** `VectorStore` & `Embedder` traits, `PointId`, `PointStruct`, `DistanceMetric`, `QuantizationConfig`, typed `PayloadFilter` AST (`Must`, `Should`, `MustNot`, `Eq`, `In`, `Range`, `Prefix`), Roaring-bitmap filter evaluator, scalar quantizer (`f32 <-> f16` via `half`, `f32 <-> i8` quantile calibration), and `ExactBruteForceStore` (100%-exact ground-truth mathematical oracle).
- **`crates/suraagh-hnsw`:** Pure-Rust in-process HNSW engine (`hnsw_rs` + `ArcSwap` + Roaring filter bitmaps) plus optional `fastembed` (`Apache-2.0`) local ONNX CPU embedding provider (`BAAI/bge-base-en-v1.5` / `multilingual-e5-base`) so subscription CLI users need zero external embedding API keys.
- **`crates/suraagh-pg` & `crates/suraagh-redb`:** Durable WAL + segment snapshot persistence for `suraagh-hnsw` (stock PostgreSQL `BYTEA`/`JSONB` tables for multi-worker `munshid`; single-file `redb` for standalone embedded CLI users).
- **`crates/suraagh-qdrant`:** Implements `suraagh_core::VectorStore` over `qdrant-client` gRPC (`Apache-2.0`), translating `PayloadFilter` and `PointStruct` 1:1 to Qdrant protobufs when corpus scale exceeds millions of points.

---

## 2. Core Rust Types & Trait (`crates/suraagh-core`)

```rust
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PointId(pub uuid::Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DistanceMetric {
    Cosine,    // L2-normalized inner product: 1.0 - dot(a, b)
    Dot,       // Raw inner product
    Euclidean, // Squared L2 distance
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VectorQuantization {
    F32,        // 4 bytes/dim, exact precision
    F16,        // 2 bytes/dim, ~50% RAM savings, <0.1% recall delta
    Int8Scalar, // 1 byte/dim with per-collection [min, max] calibration + f32 top-K rescoring
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionSpec {
    pub name: String,
    pub dimensions: usize,
    pub metric: DistanceMetric,
    pub quantization: VectorQuantization,
    pub hnsw_m: usize,              // Default: 16
    pub hnsw_ef_construction: usize,// Default: 200
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PayloadValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    StrArray(Vec<String>),
}

pub type Payload = BTreeMap<String, PayloadValue>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointStruct {
    pub id: PointId,
    pub vector: Vec<f32>,
    pub payload: Payload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FieldCondition {
    Eq { key: String, value: PayloadValue },
    In { key: String, values: Vec<PayloadValue> },
    RangeI64 { key: String, gte: Option<i64>, lte: Option<i64> },
    RangeF64 { key: String, gte: Option<f64>, lte: Option<f64> },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PayloadFilter {
    pub must: Vec<FieldCondition>,
    pub should: Vec<FieldCondition>,
    pub must_not: Vec<FieldCondition>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryPoints {
    pub collection: String,
    pub vector: Vec<f32>,
    pub top_k: usize,
    pub ef_search: usize, // Default: 64
    pub score_threshold: Option<f32>,
    pub filter: Option<PayloadFilter>,
    pub with_payload: bool,
    pub with_vector: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoredPoint {
    pub id: PointId,
    pub score: f32, // Normalized similarity (higher = closer for Cosine & Dot; -L2 for Euclidean)
    pub payload: Option<Payload>,
    pub vector: Option<Vec<f32>>,
}

#[async_trait::async_trait]
pub trait VectorStore: Send + Sync + 'static {
    async fn ensure_collection(&self, spec: CollectionSpec) -> Result<(), SuraaghError>;
    async fn drop_collection(&self, name: &str) -> Result<(), SuraaghError>;
    async fn upsert_points(&self, collection: &str, points: Vec<PointStruct>) -> Result<(), SuraaghError>;
    async fn delete_points(&self, collection: &str, ids: &[PointId]) -> Result<usize, SuraaghError>;
    async fn get_points(&self, collection: &str, ids: &[PointId]) -> Result<Vec<PointStruct>, SuraaghError>;
    async fn query_points(&self, query: QueryPoints) -> Result<Vec<ScoredPoint>, SuraaghError>;
    async fn count_points(&self, collection: &str, filter: Option<&PayloadFilter>) -> Result<u64, SuraaghError>;
}

#[async_trait::async_trait]
pub trait Embedder: Send + Sync + 'static {
    fn dimensions(&self) -> usize;
    fn model_id(&self) -> &str;
    async fn embed_passages(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SuraaghError>;
    async fn embed_query(&self, text: &str) -> Result<Vec<f32>, SuraaghError>;
}
```

---

## 3. Filtered HNSW & Soft-Delete Tombstone Design (`suraagh-hnsw`)

1. **Dimension & NaN Validation:** Reject any `PointStruct` where `vector.len() != spec.dimensions` or any coordinate is `!x.is_finite()` (`SuraaghError::InvalidVector`).
2. **Cosine Pre-Normalization:** On `DistanceMetric::Cosine`, normalize vectors to unit length (`||v||_2 = 1.0`) at ingest time so inner product equals cosine similarity in a single pass.
3. **Roaring Bitmap Pre/Post Filtering:**
   - Maintain inverted `RoaringBitmap` postings for indexed payload fields (`workspace_id`, `entity_kind`, `valid_active`) plus a `deleted_tombstones: RoaringBitmap`.
   - When `PayloadFilter` selectivity `< 10%` of collection size, execute exact SIMD-friendly distance scan directly over the matching `RoaringBitmap` internal IDs (faster and 100% recall vs. sparse HNSW hops).
   - When selectivity `>= 10%`, traverse HNSW with `FilterT` predicate rejecting tombstoned or filtered-out internal IDs, and compact tombstones asynchronously when `deleted_ratio > 0.20`.
4. **Two-Stage Quantized Rescoring:** When `Int8Scalar` or `F16` is enabled, gather `2 * top_k` candidates using quantized coordinates, then rescore exact top-K if full precision vectors are cached on storage.

---

## 4. PostgreSQL Persistence Schema (`migrations/postgres/0002_suraagh_vectors.sql`)

```sql
CREATE TABLE suraagh_collections (
    name                TEXT PRIMARY KEY,
    dimensions          INTEGER NOT NULL,
    metric              TEXT NOT NULL,
    quantization        TEXT NOT NULL,
    spec_json           JSONB NOT NULL,
    created_at_ms       BIGINT NOT NULL
);

CREATE TABLE suraagh_points (
    collection          TEXT NOT NULL REFERENCES suraagh_collections(name) ON DELETE CASCADE,
    point_id            UUID NOT NULL,
    seq_no              BIGSERIAL NOT NULL,
    vector_bytes        BYTEA NOT NULL, -- Little-endian IEEE-754 f32 bytes
    payload_json        JSONB NOT NULL,
    deleted             BOOLEAN NOT NULL DEFAULT FALSE,
    updated_at_ms       BIGINT NOT NULL,
    PRIMARY KEY (collection, point_id)
);

CREATE INDEX idx_suraagh_points_delta ON suraagh_points (collection, seq_no);
```
Multiple `munshid` workers tail `seq_no > local_watermark` on Valkey notification (`suraagh:delta:<collection>`) so in-memory HNSW indices stay converged across replicas without external Qdrant.

---

## 5. Mathematical & Contract Unit Tests (95%+ Coverage)

1. **`assert_vector_store_contract!`:** Runs identical test suites against `ExactBruteForceStore`, `HnswVectorStore<MemPersistence>`, `HnswVectorStore<RedbPersistence>`, `HnswVectorStore<PgPersistence>`, and `QdrantVectorStore`.
2. **Recall@10 Mathematical Gate:** On 5,000 deterministic pseudo-random clustered 128-dim vectors (`ChaCha8Rng` fixed seed), `HnswVectorStore` (`F32`, `F16`, and `Int8Scalar`) MUST achieve **Recall@10 >= 0.95** against `ExactBruteForceStore` across `Cosine`, `Dot`, and `Euclidean` metrics, both unfiltered and with `PayloadFilter` (`must` + `must_not` + `RangeI64`).
3. **Edge-Case Unit Tests:** Zero-norm vector rejection on Cosine, NaN/Inf rejection, dimension mismatch rejection, idempotent point overwrite (`upsert` replacing old vector & payload cleanly), delete tombstone exclusion, and empty collection queries.
