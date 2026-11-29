# 03 — `silsila`: Standalone Pure-Rust Bi-Temporal Graph Memory Engine

`silsila` (سلسلہ — Unbroken Chain & Temporal Lineage) is a standalone pure-Rust bi-temporal property graph engine (`MIT OR Apache-2.0`) designed for verifiable agent memory, automatic contradiction invalidation, `<200µs` Personalized PageRank spreading activation, and millisecond-accurate `as_of` time-travel debugging.

**Strict Unix Boundary:** `silsila` has **zero** dependency on `suraagh` or any vector database. Semantic seed lookup + graph activation are composed cleanly in `crates/munshi-memory` (~350 LoC).

---

## 1. Bi-Temporal Data Model (`crates/silsila-core`)

Every directed fact edge tracks **two independent time axes** plus full ClickStack audit lineage:
1. **Valid Time (`valid_from_ms`, `valid_until_ms`):** When the fact was true in the real world.
2. **Transaction / Ledger Time (`recorded_at_ms`, `invalidated_at_ms`):** When the agent learned the fact and when a newer contradicting fact superseded it.

```rust
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct NodeId(pub uuid::Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EdgeId(pub uuid::Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cardinality {
    FunctionalSingle, // e.g., `deployed_version`, `current_employer`, `primary_email` -> auto-invalidates old active edge!
    MultiValued,      // e.g., `speaks_language`, `maintains_repo` -> coexists unless explicitly invalidated
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: NodeId,
    pub workspace_id: uuid::Uuid,
    pub kind: String,           // e.g., "Person", "Service", "Repo", "Vendor", "Preference"
    pub canonical_name: String, // Normalized entity key per (workspace_id, kind)
    pub summary: String,
    pub attributes: BTreeMap<String, serde_json::Value>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub source_trace_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BiTemporalEdge {
    pub id: EdgeId,
    pub workspace_id: uuid::Uuid,
    pub src: NodeId,
    pub predicate: String,
    pub dst: NodeId,
    pub cardinality: Cardinality,
    pub weight: f32,                 // Confidence [0.0, 1.0]
    pub properties: BTreeMap<String, serde_json::Value>,
    pub valid_from_ms: i64,
    pub valid_until_ms: Option<i64>, // None = still valid in real world
    pub recorded_at_ms: i64,
    pub invalidated_at_ms: Option<i64>, // None = still believed active in ledger
    pub invalidated_by: Option<EdgeId>,
    pub source_trace_id: String,
    pub source_run_id: Option<uuid::Uuid>,
}
```

### Bi-Temporal Contradiction Invalidation Rule
Never execute destructive `DELETE` on historical facts. When `assert_fact` inserts a new edge `(src, predicate, new_dst)` with `Cardinality::FunctionalSingle`:
- Any currently active edge `(src, predicate, old_dst)` where `old_dst != new_dst` and `invalidated_at_ms.is_none()` has its `valid_until_ms` set to `new_edge.valid_from_ms`, `invalidated_at_ms = now_ms`, and `invalidated_by = Some(new_edge.id)` atomically in the same transaction.
- If `old_dst == new_dst`, boost/refresh `weight` and update `recorded_at_ms` idempotently without creating duplicate active edges.

### Time-Travel Predicate (`is_visible_at`)
- **Live Recall Mode (`TemporalQuery::ActiveAt { valid_ms }`):**
  `edge.invalidated_at_ms.is_none() && edge.valid_from_ms <= valid_ms && edge.valid_until_ms.map_or(true, |u| valid_ms < u)`
- **Audit Post-Mortem Mode (`TemporalQuery::LedgerAsOf { ledger_ms, valid_ms }`):**
  Reconstructs the **exact belief graph** the agent held at `ledger_ms`:
  `edge.recorded_at_ms <= ledger_ms && edge.invalidated_at_ms.map_or(true, |inv| ledger_ms < inv) && edge.valid_from_ms <= valid_ms && edge.valid_until_ms.map_or(true, |u| valid_ms < u)`

---

## 2. Hot Arena & `<200µs` Personalized PageRank (`silsila-core`)

- Hold an immutable `petgraph::stable_graph::StableDiGraph<GraphNode, BiTemporalEdge>` inside `arc_swap::ArcSwap<GraphSnapshot>`.
- Readers acquire a wait-free `Arc` guard with zero mutex contention; writers clone-on-write or apply delta batches and atomically swap the snapshot pointer.
- **Personalized PageRank (`spreading_activation`):**
  - Input: `workspace_id`, seed weights ` Vec<(NodeId, f32)>`, `TemporalQuery`, damping `alpha = 0.85`, `max_iters = 20`, `epsilon = 1e-5`, recency half-life decay.
  - Traverses both outgoing and incoming visible edges (weighted by `edge.weight * recency_factor`) and returns ranked `(NodeId, f32)` + top supporting `BiTemporalEdge` triples packed strictly up to `max_context_tokens` (estimated at `chars / 4 + 4` per triple, sorted deterministically by score so prompt prefixes stay cache-friendly!).

---

## 3. PostgreSQL Schema (`migrations/postgres/0003_silsila_bitemporal_graph.sql`)

```sql
CREATE TABLE silsila_nodes (
    node_id         UUID PRIMARY KEY,
    workspace_id    UUID NOT NULL,
    kind            TEXT NOT NULL,
    canonical_name  TEXT NOT NULL,
    summary         TEXT NOT NULL,
    attributes_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    source_trace_id TEXT NOT NULL,
    seq_no          BIGSERIAL NOT NULL,
    created_at_ms   BIGINT NOT NULL,
    updated_at_ms   BIGINT NOT NULL,
    UNIQUE (workspace_id, kind, canonical_name)
);

CREATE TABLE silsila_edges (
    edge_id             UUID PRIMARY KEY,
    workspace_id        UUID NOT NULL,
    src_node_id         UUID NOT NULL REFERENCES silsila_nodes(node_id),
    predicate           TEXT NOT NULL,
    dst_node_id         UUID NOT NULL REFERENCES silsila_nodes(node_id),
    cardinality         TEXT NOT NULL CHECK (cardinality IN ('FunctionalSingle', 'MultiValued')),
    weight              REAL NOT NULL CHECK (weight >= 0.0 AND weight <= 1.0),
    properties_json     JSONB NOT NULL DEFAULT '{}'::jsonb,
    valid_from_ms       BIGINT NOT NULL,
    valid_until_ms      BIGINT,
    recorded_at_ms      BIGINT NOT NULL,
    invalidated_at_ms   BIGINT,
    invalidated_by      UUID REFERENCES silsila_edges(edge_id),
    source_trace_id     TEXT NOT NULL,
    source_run_id       UUID,
    seq_no              BIGSERIAL NOT NULL
);

CREATE INDEX idx_silsila_edges_active
    ON silsila_edges (workspace_id, src_node_id, predicate)
    WHERE invalidated_at_ms IS NULL;

CREATE INDEX idx_silsila_edges_delta ON silsila_edges (workspace_id, seq_no);
```

---

## 4. `crates/munshi-memory`: Thin Hybrid Mediator (~350 LoC)

`munshi-memory` bridges `Arc<dyn suraagh_core::VectorStore>`, `Arc<dyn suraagh_core::Embedder>`, and `Arc<SilsilaEngine>`:
1. **`remember_fact`:** Upserts nodes & bi-temporal edge in `silsila`, embeds node/fact text via `Embedder`, and upserts the vector + `{ workspace_id, node_id, kind }` payload into `suraagh`.
2. **`recall_context(query_text, token_budget, temporal_mode)`:**
   - Embeds `query_text` -> queries `suraagh` for top-20 seed `NodeId`s filtered by `workspace_id`.
   - Passes seed `(NodeId, similarity_score)` into `silsila::spreading_activation` to surface 1–3 hop structurally linked facts that share zero surface words with the query.
   - Formats deterministic Markdown context block citing `[trace:<source_trace_id>]` on every asserted fact.

---

## 5. Unit & Property Test Requirements (95%+ Coverage)

1. **Contradiction & Time-Travel Property Test (`proptest`):** Apply 200 sequential `FunctionalSingle` updates across random timestamps `t_1 < t_2 < ... < t_200`. Assert that for EVERY intermediate timestamp `t_k`, `LedgerAsOf { ledger_ms: t_k, valid_ms: t_k }` returns **at most one** active edge per `(src, predicate)` and matches the exact historical state before `t_{k+1}` was recorded.
2. **PageRank Convergence & Workspace Isolation:** Prove probability mass sums to `1.0 ± 1e-4`, converges in `<= 20` iterations on cyclic graphs, and **zero** edges/nodes from `workspace_b` ever leak into `workspace_a` recalls.
