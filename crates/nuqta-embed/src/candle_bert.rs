//! `CandleBert` (feature `candle`, spec 02 §20.2): a BERT-architecture model run with candle on the CPU in F32.
//!
//! Files `config.json`, `tokenizer.json`, `model.safetensors`; tokenise with truncation at `max_tokens` and padding to
//! the batch's longest sequence; the attention mask is applied; the hidden state of token 0 (CLS) is taken and L2
//! normalised; at most 32 texts per forward pass. This file keeps only model loading, tokenizer calls and the forward
//! pass (pooling and checks are in `pool.rs`); it is coverage-exempt (spec 00 §9.2, spec 02 §20.4) and checked against
//! the real model files in the integration tier.
//!
//! Settled from the candle 0.11.1 source (probe PZ-02-10): `VarBuilder::from_buffered_safetensors(Vec<u8>, DType,
//! &Device)`, `BertModel::load(vb, &Config)` and `BertModel::forward(&input_ids, &token_type_ids,
//! Some(&attention_mask))`; candle's CPU thread count follows `RAYON_NUM_THREADS` (`candle_core::utils::
//! get_num_threads`), so the host bounds it through the process environment.

use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::bert::{BertModel, Config};
use nuqta_core::{EmbedError, Embedder, EmbedderInfo, Metric, Pooling, Vector};
use tokenizers::{PaddingParams, PaddingStrategy, Tokenizer, TruncationParams};

use crate::fetch::ModelFiles;
use crate::pool::{apply_prefix, check_batch, cls_pool, finish};

/// Texts per forward pass.
pub const FORWARD_BATCH: usize = 32;

/// The query instruction of `BAAI/bge-small-en-v1.5` as spec 02 §20.2 states it; the exact string at the pinned
/// revision is confirmed by probe PZ-02-9.
pub const BGE_QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";

/// A candle BERT embedder.
pub struct CandleBert {
    info: EmbedderInfo,
    model: BertModel,
    tokenizer: Tokenizer,
    device: Device,
}

impl std::fmt::Debug for CandleBert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CandleBert")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

fn load_err(what: &'static str) -> EmbedError {
    EmbedError::Load(what.to_owned())
}

impl CandleBert {
    /// Loads the model from verified files; `info.dims` must equal the model's hidden size.
    ///
    /// # Errors
    ///
    /// `Load` for a bad config, tokenizer or weights.
    pub fn load(files: &ModelFiles, info: EmbedderInfo) -> Result<Self, EmbedError> {
        let config: Config = serde_json::from_slice(files.require("config.json")?)
            .map_err(|_| load_err("config.json"))?;
        if u32::try_from(config.hidden_size).ok() != Some(info.dims) {
            return Err(load_err("hidden size differs from dims"));
        }
        let device = Device::Cpu;
        let vb = VarBuilder::from_buffered_safetensors(
            files.require("model.safetensors")?.to_vec(),
            DType::F32,
            &device,
        )
        .map_err(|_| load_err("model.safetensors"))?;
        let model = BertModel::load(vb, &config).map_err(|_| load_err("bert weights"))?;
        let mut tokenizer = Tokenizer::from_bytes(files.require("tokenizer.json")?)
            .map_err(|_| load_err("tokenizer.json"))?;
        let max_length = usize::try_from(info.max_tokens).unwrap_or(usize::MAX);
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length,
                ..TruncationParams::default()
            }))
            .map_err(|_| load_err("tokenizer truncation"))?;
        tokenizer.with_padding(Some(PaddingParams {
            strategy: PaddingStrategy::BatchLongest,
            ..PaddingParams::default()
        }));
        Ok(Self {
            info,
            model,
            tokenizer,
            device,
        })
    }

    /// `BAAI/bge-small-en-v1.5` (384 dimensions, CLS pooling, normalised, 512 tokens).
    ///
    /// # Errors
    ///
    /// As [`CandleBert::load`].
    pub fn bge_small(files: &ModelFiles) -> Result<Self, EmbedError> {
        let info = EmbedderInfo {
            model_id: files.model_id.clone(),
            revision: files.revision.clone(),
            dims: 384,
            pooling: Pooling::Cls,
            normalized: true,
            query_prefix: BGE_QUERY_PREFIX.to_owned(),
            passage_prefix: String::new(),
            max_tokens: 512,
            recommended_metric: Metric::Cosine,
        };
        Self::load(files, info)
    }

    fn forward(&self, texts: &[String]) -> Result<Vec<Vector>, EmbedError> {
        let infer = |_| EmbedError::Inference("forward pass".into());
        let enc = self
            .tokenizer
            .encode_batch(texts.to_vec(), true)
            .map_err(|_| EmbedError::Inference("tokenizer".into()))?;
        let rows = enc.len();
        let seq = enc.first().map_or(0, |e| e.get_ids().len());
        let flat = |f: &dyn Fn(&tokenizers::Encoding) -> &[u32]| -> Vec<u32> {
            enc.iter().flat_map(|e| f(e).to_vec()).collect()
        };
        let ids =
            Tensor::from_vec(flat(&|e| e.get_ids()), (rows, seq), &self.device).map_err(infer)?;
        let types = Tensor::from_vec(flat(&|e| e.get_type_ids()), (rows, seq), &self.device)
            .map_err(infer)?;
        let mask = Tensor::from_vec(flat(&|e| e.get_attention_mask()), (rows, seq), &self.device)
            .map_err(infer)?;
        let hidden = self
            .model
            .forward(&ids, &types, Some(&mask))
            .map_err(infer)?;
        let cls = hidden
            .narrow(1, 0, 1)
            .and_then(|t| t.squeeze(1))
            .and_then(|t| t.to_vec2::<f32>())
            .map_err(infer)?;
        let dims = usize::try_from(self.info.dims).unwrap_or(0);
        cls.into_iter()
            .map(|row| {
                finish(
                    cls_pool(&row, dims).unwrap_or_default(),
                    dims,
                    self.info.normalized,
                )
            })
            .collect()
    }

    fn embed_with_prefix(&self, prefix: &str, texts: &[&str]) -> Result<Vec<Vector>, EmbedError> {
        check_batch(texts)?;
        let prefixed: Vec<String> = texts.iter().map(|t| apply_prefix(prefix, t)).collect();
        let mut out = Vec::with_capacity(texts.len());
        for chunk in prefixed.chunks(FORWARD_BATCH) {
            out.extend(self.forward(chunk)?);
        }
        Ok(out)
    }
}

impl Embedder for CandleBert {
    fn info(&self) -> &EmbedderInfo {
        &self.info
    }

    fn embed_passages(&self, texts: &[&str]) -> Result<Vec<Vector>, EmbedError> {
        self.embed_with_prefix(&self.info.passage_prefix, texts)
    }

    fn embed_query(&self, text: &str) -> Result<Vector, EmbedError> {
        self.embed_with_prefix(&self.info.query_prefix, &[text])?
            .pop()
            .ok_or(EmbedError::Inference("no output".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::tiny_bert;

    fn dot(a: &Vector, b: &Vector) -> f32 {
        a.0.iter().zip(&b.0).map(|(x, y)| x * y).sum()
    }

    #[test]
    fn tiny_bert_shapes_normalisation_and_batches() {
        let (files, info) = tiny_bert();
        let e = CandleBert::load(&files, info).unwrap();
        let v = e.embed_passages(&["alpha beta", "gamma"]).unwrap();
        assert_eq!(v.len(), 2);
        for x in &v {
            assert_eq!(x.0.len(), 8);
            assert!((dot(x, x) - 1.0).abs() < 1e-5);
        }
        let single = e.embed_passages(&["alpha beta"]).unwrap();
        for (a, b) in v[0].0.iter().zip(&single[0].0) {
            assert!((a - b).abs() < 1e-6, "batch equality");
        }
        assert!(format!("{e:?}").contains("CandleBert"));
    }

    #[test]
    fn tiny_bert_prefix_and_truncation() {
        let (files, info) = tiny_bert();
        let e = CandleBert::load(&files, info).unwrap();
        let q = e.embed_query("beta").unwrap();
        let p = e.embed_passages(&["beta"]).unwrap().remove(0);
        assert!(
            q.0.iter().zip(&p.0).any(|(a, b)| (a - b).abs() > 1e-4),
            "the query prefix changes the input"
        );
        let long = e
            .embed_passages(&["alpha beta gamma delta alpha beta gamma delta alpha beta"])
            .unwrap();
        let cut = e
            .embed_passages(&["alpha beta gamma delta alpha beta gamma delta"])
            .unwrap();
        for (a, b) in long[0].0.iter().zip(&cut[0].0) {
            assert!(
                (a - b).abs() < 1e-6,
                "texts beyond max_tokens are truncated"
            );
        }
        assert!(matches!(
            e.embed_passages(&[" "]),
            Err(EmbedError::EmptyInput(0))
        ));
    }

    #[test]
    fn load_rejects_bad_files() {
        let (files, info) = tiny_bert();
        let wrong_dims = EmbedderInfo {
            dims: 9,
            ..info.clone()
        };
        assert!(matches!(
            CandleBert::load(&files, wrong_dims),
            Err(EmbedError::Load(_))
        ));
        let broken = ModelFiles::from_parts("x", "1", [("config.json".to_owned(), b"{".to_vec())]);
        assert!(matches!(
            CandleBert::load(&broken, info),
            Err(EmbedError::Load(_))
        ));
    }
}
