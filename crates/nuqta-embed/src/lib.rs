//! Embedder implementations for nuqta: candle BERT, static Model2Vec and a hashing embedder.
//!
//! The `Embedder` trait itself lives in `nuqta-core` and is not re-exported here, so consumers have one path,
//! `nuqta_core::Embedder` (spec 02 §2). With default features this crate holds [`HashEmbedder`], the pinned model
//! manifests and [`MODEL_ORIGINS`], the injected [`Fetcher`] and [`ModelCache`] with [`ensure_model`], nuqta's own
//! safetensors reader and the pooling helpers (spec 02 §20). It reaches the network only through the injected
//! `Fetcher` and the file system only through the injected `ModelCache`; the std-fs cache is
//! [`system::FsModelCache`].
#![forbid(unsafe_code)]

#[cfg(feature = "candle")]
mod candle_bert;
mod fetch;
mod hash;
mod manifest;
pub mod pool;
pub mod safetensors;
#[cfg(feature = "model2vec")]
mod static_embedder;
pub mod system;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;

#[cfg(feature = "candle")]
pub use candle_bert::{BGE_QUERY_PREFIX, CandleBert, FORWARD_BATCH};
pub use fetch::{Fetcher, ModelCache, ModelFiles, ensure_model, sha256_hex};
pub use hash::{HASH_DEFAULT_DIMS, HASH_MAX_TOKENS, HASH_MODEL_ID, HashEmbedder, fnv1a64};
pub use manifest::{
    BGE_SMALL_EN_V1_5, BLINK_8M, MANIFESTS, MODEL_ORIGINS, ModelFile, ModelManifest,
    POTION_RETRIEVAL_32M,
};
#[cfg(feature = "model2vec")]
pub use static_embedder::{StaticEmbedder, StaticLayout};
