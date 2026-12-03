//! Bi-temporal property-graph memory for silsila: facts, temporal queries and personalised PageRank.
//!
//! Facts about entities are stored on two independent time axes: valid time (when a fact was true in the world)
//! and transaction time (which revision of the store believed it). Fact versions are append-only; the only
//! in-place writes are closing a version's `tx_to` once and one ticketed redaction (spec 03 SIL-1). This crate
//! holds the model, the write planner, the in-memory arena, temporal queries, forward-push PPR, the
//! [`GraphStore`] trait with [`MemGraphStore`], the value [`codec`] shared with `silsila-redb`, and (feature
//! `testkit`) the store contract `assert_graph_store_contract!`, the synthetic fixture and the benchmark workloads.
//! It does no network, database, process or file I/O.
#![forbid(unsafe_code)]

mod arena;
pub mod codec;
pub mod config;
mod error;
mod graph;
mod hash;
mod inject;
pub mod limits;
mod model;
mod ops;
mod plan;
mod ppr;
mod query;
mod redact;
pub mod store;
pub mod system;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;
mod view;

#[cfg(test)]
mod tests;

pub use config::{PprDefaults, SilsilaConfig};
pub use error::{OpError, SilsilaError, StoreError};
pub use graph::{Graph, Space};
pub use inject::{Clock, IdGen};
pub use model::{
    Cardinality, Confidence, EpochMs, F64, FactObject, FactVersion, FactVersionBody, FactVersionId,
    Interval, Literal, NamespaceId, NamespaceName, NamespaceRecord, NodeId, NodeKey, NodeKind,
    NodeRecord, PredicateDef, PredicateName, Provenance, RedactionMark, Rev, RevisionInfo,
    RevisionKind, ValueType, VersionCause,
};
pub use ops::{
    FactObjectRef, NewValue, NodeRef, ObjectSelector, Op, OpOutcome, WriteBatch, WriteResult,
};
pub use ppr::{PprReference, PprRequest, PprResult, Recency};
pub use query::{
    Edge, EdgePage, FactPage, FactQuery, NeighbourQuery, NodeCursor, NodeLookup, RevisionChanges,
    SpaceStats, VersionCursor,
};
pub use redact::{
    AttrSelector, DEFAULT_MARKER, Expand, RedactFields, RedactRequest, RedactResult, RedactTicket,
};
pub use store::{
    AppendOutcome, CreateOutcome, GraphStore, MemGraphStore, NamespaceSnapshot, RevisionBatch,
};
pub use view::{Direction, TemporalView, TxView, ValidView, visible};

/// The README's examples, compiled and run by `cargo test --doc`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
