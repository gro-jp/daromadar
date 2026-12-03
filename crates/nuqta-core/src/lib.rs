//! Vector types, filters, distance kernels, quantizers and the exact reference store for nuqta.
//!
//! nuqta is a standalone, embeddable, pure-Rust vector store (spec 02). This crate holds the shared pieces: the
//! types (§3), validation (§4), the [`VectorStore`] trait (§5), the filter AST and evaluator (§7), the distance
//! kernels (§8), the scalar quantizers (§9), the binary codecs (§10.5), the [`PointLog`] trait with
//! [`MemPointLog`] (§10), the exact oracle [`ExactStore`] (§5.4), [`copy_collection`] (§5.5), the [`Embedder`]
//! trait (§20.1) and the injected [`Clock`]. The contract cases and macros and other test support sit behind the
//! feature `testkit` (§21). It does no network, database, process or file I/O.
#![forbid(unsafe_code)]

mod clock;
pub mod codec;
#[cfg(any(test, feature = "testkit"))]
pub mod contract;
mod copy;
mod embed;
mod error;
mod exact;
pub mod filter;
pub mod kernels;
mod log;
pub mod quant;
pub mod rng;
pub mod score;
mod store;
pub mod system;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;
mod types;
pub mod validate;

pub use clock::Clock;
pub use copy::{CopyReport, copy_collection};
pub use embed::{EmbedError, Embedder, EmbedderInfo, Pooling};
pub use error::NuqtaError;
pub use exact::ExactStore;
pub use filter::{Condition, Filter, Scalar};
pub use log::{
    AppendReceipt, CollectionRecord, LogOpKind, LoggedOp, MAX_READ_LIMIT, MemPointLog, PointLog,
    PointOp, SnapshotMeta,
};
pub use store::VectorStore;
pub use types::{
    CollectionName, CollectionSpec, EnsureOutcome, HnswParams, IndexKind, KeyIndex, KeyIndexKind,
    Lsn, Metric, Payload, PayloadValue, Point, PointId, PointRecord, Quantization, Query,
    ReadOptions, ScoredPoint, ScrollPage, Vector, is_valid_payload_key,
};
