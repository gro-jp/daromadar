//! The `Embedder` trait (spec 02 §20.1). It lives here, not in `nuqta-embed`, so consumers have exactly one path,
//! `nuqta_core::Embedder`.

use crate::types::{Metric, Vector};

/// How token vectors become one text vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pooling {
    /// The first token's hidden state.
    Cls,
    /// The mean of the token vectors.
    Mean,
    /// Feature hashing (`HashEmbedder`).
    Hash,
}

/// What an embedder produces.
#[derive(Debug, Clone, PartialEq)]
pub struct EmbedderInfo {
    /// For example `"BAAI/bge-small-en-v1.5"`.
    pub model_id: String,
    /// Pinned commit hash (40 hex) or `"1"` for `HashEmbedder`.
    pub revision: String,
    /// Output dimension.
    pub dims: u32,
    /// Pooling.
    pub pooling: Pooling,
    /// Outputs are unit-norm.
    pub normalized: bool,
    /// Prepended by `embed_query`.
    pub query_prefix: String,
    /// Prepended by `embed_passages`.
    pub passage_prefix: String,
    /// Truncation length in tokens.
    pub max_tokens: u32,
    /// The metric collections of this embedder should use.
    pub recommended_metric: Metric,
}

impl EmbedderInfo {
    /// `"{model_id}@{revision}"`, the value of `CollectionSpec.embedder`.
    #[must_use]
    pub fn tag(&self) -> String {
        format!("{}@{}", self.model_id, self.revision)
    }
}

/// A text embedder. Synchronous: inference is CPU-bound, so callers run it on a blocking thread.
pub trait Embedder: Send + Sync {
    /// What this embedder produces.
    fn info(&self) -> &EmbedderInfo;
    /// One vector per text, `len == texts.len()`, with the passage prefix applied.
    ///
    /// # Errors
    ///
    /// [`EmbedError::EmptyInput`] for an empty or whitespace-only text, [`EmbedError::BatchTooLarge`] above 256
    /// texts, and the runner's own errors.
    fn embed_passages(&self, texts: &[&str]) -> Result<Vec<Vector>, EmbedError>;
    /// One vector for a query, with the query prefix applied.
    ///
    /// # Errors
    ///
    /// As [`Embedder::embed_passages`].
    fn embed_query(&self, text: &str) -> Result<Vector, EmbedError>;
}

/// Embedder errors. Texts are never included.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EmbedError {
    /// Empty or whitespace-only text at this index.
    #[error("empty input at index {0}")]
    EmptyInput(usize),
    /// More than 256 texts.
    #[error("batch of {0} exceeds 256")]
    BatchTooLarge(usize),
    /// The model files are not available.
    #[error("model unavailable: {0}")]
    ModelUnavailable(&'static str),
    /// A fetched file failed its SHA-256 or size pin.
    #[error("digest mismatch for {file}")]
    DigestMismatch {
        /// The file's path inside the model.
        file: String,
    },
    /// The download failed.
    #[error("download failed: {0}")]
    Fetch(String),
    /// The model files could not be loaded.
    #[error("model load failed: {0}")]
    Load(String),
    /// Inference failed.
    #[error("inference failed: {0}")]
    Inference(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_and_messages() {
        let info = EmbedderInfo {
            model_id: "nuqta/hash-v1".into(),
            revision: "1".into(),
            dims: 64,
            pooling: Pooling::Hash,
            normalized: true,
            query_prefix: String::new(),
            passage_prefix: String::new(),
            max_tokens: 512,
            recommended_metric: Metric::Cosine,
        };
        assert_eq!(info.tag(), "nuqta/hash-v1@1");
        let cases = [
            (EmbedError::EmptyInput(2), "empty input at index 2"),
            (EmbedError::BatchTooLarge(300), "batch of 300 exceeds 256"),
            (
                EmbedError::ModelUnavailable("not cached"),
                "model unavailable: not cached",
            ),
            (
                EmbedError::DigestMismatch {
                    file: "model.safetensors".into(),
                },
                "digest mismatch for model.safetensors",
            ),
            (
                EmbedError::Fetch("status 404".into()),
                "download failed: status 404",
            ),
            (
                EmbedError::Load("header".into()),
                "model load failed: header",
            ),
            (
                EmbedError::Inference("shape".into()),
                "inference failed: shape",
            ),
        ];
        for (e, text) in cases {
            assert_eq!(e.to_string(), text);
        }
    }
}
