//! `HnswStoreConfig` (spec 02 §11) and its parts: planner (§13), compaction (§14.3), snapshots (§10.3, §15).

/// How the planner chooses between exact scan and graph search (§13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlannerMode {
    /// The §13 rules.
    Auto,
    /// Always scan exactly.
    ForceExact,
    /// Always search the graph, without the budget and fewer-than-k fallbacks (tests and benchmarks only).
    ForceGraph,
}

/// Planner constants (§13; defaults are hannoy's `linear_below` 1000 / ratio 0.01 and this spec's 30 % ACORN
/// switch).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlannerConfig {
    /// Routing mode.
    pub mode: PlannerMode,
    /// Exact scan when `|allowed| ≤ max(k_eff, exact_max_allowed)`.
    pub exact_max_allowed: u64,
    /// Exact scan when `|allowed| / n_slots < exact_max_ratio` (Auto only).
    pub exact_max_ratio: f64,
    /// ACORN layer-0 search when a filter is present and `|allowed| / n_slots < acorn_below_ratio`.
    pub acorn_below_ratio: f64,
}

impl Default for PlannerConfig {
    fn default() -> Self {
        Self {
            mode: PlannerMode::Auto,
            exact_max_allowed: 1000,
            exact_max_ratio: 0.01,
            acorn_below_ratio: 0.30,
        }
    }
}

/// When a collection needs compaction (§14.3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompactionConfig {
    /// `tombstones / slots ≥ tombstone_ratio` (default 0.20).
    pub tombstone_ratio: f64,
    /// `tombstones ≥ min_tombstones` (default 1000).
    pub min_tombstones: u64,
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            tombstone_ratio: 0.20,
            min_tombstones: 1000,
        }
    }
}

/// Snapshot policy (§10.3, §15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotConfig {
    /// `needs_snapshot` once `ops_since_snapshot ≥ every_ops` (default 10,000).
    pub every_ops: u64,
    /// Snapshots kept (default 2, at least 1).
    pub keep: usize,
    /// Chunk size for logs that chunk snapshot blobs (default 4 MiB; informational for nuqta-hnsw).
    pub chunk_bytes: usize,
    /// Snapshots on (default true).
    pub enabled: bool,
}

impl Default for SnapshotConfig {
    fn default() -> Self {
        Self {
            every_ops: 10_000,
            keep: 2,
            chunk_bytes: 4 * 1024 * 1024,
            enabled: true,
        }
    }
}

/// Configuration of an [`HnswStore`](crate::HnswStore).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HnswStoreConfig {
    /// HNSW beam width when a query sets none (default 64).
    pub default_ef_search: u32,
    /// Largest upsert/delete/get batch (default 4096).
    pub max_batch: usize,
    /// Planner constants.
    pub planner: PlannerConfig,
    /// Compaction thresholds.
    pub compaction: CompactionConfig,
    /// Snapshot policy.
    pub snapshot: SnapshotConfig,
}

impl Default for HnswStoreConfig {
    fn default() -> Self {
        Self {
            default_ef_search: 64,
            max_batch: 4096,
            planner: PlannerConfig::default(),
            compaction: CompactionConfig::default(),
            snapshot: SnapshotConfig::default(),
        }
    }
}
