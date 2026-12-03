//! `StaticEmbedder` (feature `model2vec`, spec 02 §20.2): nuqta's own Model2Vec-style static inference (the
//! `model2vec-rs` crate is not a dependency). The embedding table is read with nuqta's safetensors reader (F32 or F16),
//! texts are tokenised with `tokenizers` without special tokens, the rows of the token ids are averaged and the result
//! is L2-normalised. This file is coverage-exempt (spec 00 §9.2) and checked against real model files in the
//! integration tier.
//!
//! The file names, the embedding tensor's name, which token ids are skipped and whether outputs are normalised are
//! facts of the published models, confirmed by build step P (probe PE-1, 2026-12-03) against the pinned files and
//! the model2vec 0.11.0 source: both built-in models keep an F32 table named `embeddings` in `model.safetensors`
//! (no `weights` or `mapping` tensor), use a WordPiece `tokenizer.json`, and set `"normalize": true` in
//! `config.json`; model2vec tokenises without special tokens and drops the tokenizer's unknown-token id before
//! averaging, and its default `max_length` is the config's `max_length` or else 512. [`StaticLayout`] keeps these
//! facts as inputs, and [`StaticEmbedder::potion_retrieval_32m`] and [`StaticEmbedder::blink_8m`] fill them.

use nuqta_core::{EmbedError, Embedder, EmbedderInfo, Metric, Pooling, Vector};
use tokenizers::{Tokenizer, TruncationParams};

use crate::fetch::ModelFiles;
use crate::pool::{apply_prefix, check_batch, finish, mean_of_rows};
use crate::safetensors::SafeTensors;

/// Where a static model keeps its parts (confirmed per model by probe PE-1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticLayout {
    /// The safetensors file holding the embedding table.
    pub weights_file: String,
    /// The tokenizer JSON file.
    pub tokenizer_file: String,
    /// The name of the `vocab × dims` embedding tensor.
    pub tensor: String,
    /// Token ids left out of the mean (for example unknown or padding tokens).
    pub skip_ids: Vec<u32>,
}

/// A static (lookup-and-average) embedder.
pub struct StaticEmbedder {
    info: EmbedderInfo,
    table: Vec<f32>,
    tokenizer: Tokenizer,
    skip_ids: Vec<u32>,
}

impl std::fmt::Debug for StaticEmbedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticEmbedder")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl StaticEmbedder {
    /// Loads the table and tokenizer named by `layout`; `info.dims` must equal the table's second dimension.
    ///
    /// # Errors
    ///
    /// `Load` for a missing or malformed file or a shape that does not match `info.dims`.
    pub fn load(
        files: &ModelFiles,
        layout: &StaticLayout,
        info: EmbedderInfo,
    ) -> Result<Self, EmbedError> {
        let st = SafeTensors::parse(files.require(&layout.weights_file)?)?;
        let (shape, table) = st.tensor_f32(&layout.tensor)?;
        let dims = usize::try_from(info.dims).unwrap_or(0);
        if shape.len() != 2 || shape[1] != dims || shape[0] == 0 {
            return Err(EmbedError::Load("embedding table shape".into()));
        }
        let mut tokenizer = Tokenizer::from_bytes(files.require(&layout.tokenizer_file)?)
            .map_err(|_| EmbedError::Load("tokenizer".into()))?;
        let max_length = usize::try_from(info.max_tokens).unwrap_or(usize::MAX);
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length,
                ..TruncationParams::default()
            }))
            .map_err(|_| EmbedError::Load("tokenizer truncation".into()))?;
        tokenizer.with_padding(None);
        Ok(Self {
            info,
            table,
            tokenizer,
            skip_ids: layout.skip_ids.clone(),
        })
    }

    fn built_in(
        files: &ModelFiles,
        dims: u32,
        unk_id: u32,
        max_tokens: u32,
    ) -> Result<Self, EmbedError> {
        let layout = StaticLayout {
            weights_file: "model.safetensors".into(),
            tokenizer_file: "tokenizer.json".into(),
            tensor: "embeddings".into(),
            skip_ids: vec![unk_id],
        };
        let info = EmbedderInfo {
            model_id: files.model_id.clone(),
            revision: files.revision.clone(),
            dims,
            pooling: Pooling::Mean,
            normalized: true,
            query_prefix: String::new(),
            passage_prefix: String::new(),
            max_tokens,
            recommended_metric: Metric::Cosine,
        };
        Self::load(files, &layout, info)
    }

    /// `minishlab/potion-retrieval-32M` (512 dimensions, mean pooling, normalised, `[UNK]` = id 1 skipped,
    /// 512 tokens: its `config.json` sets no `max_length`, so model2vec's default applies). No prefixes.
    ///
    /// # Errors
    ///
    /// As [`StaticEmbedder::load`].
    pub fn potion_retrieval_32m(files: &ModelFiles) -> Result<Self, EmbedError> {
        Self::built_in(files, 512, 1, 512)
    }

    /// `minishlab/blink-8M` (256 dimensions, mean pooling, normalised, `[UNK]` = id 0 skipped, 8,192 tokens from
    /// its `config.json`). No prefixes.
    ///
    /// # Errors
    ///
    /// As [`StaticEmbedder::load`].
    pub fn blink_8m(files: &ModelFiles) -> Result<Self, EmbedError> {
        Self::built_in(files, 256, 0, 8192)
    }

    fn embed_one(&self, index: usize, text: &str) -> Result<Vector, EmbedError> {
        let enc = self
            .tokenizer
            .encode(text, false)
            .map_err(|_| EmbedError::Inference("tokenizer".into()))?;
        let ids: Vec<u32> = enc
            .get_ids()
            .iter()
            .copied()
            .filter(|i| !self.skip_ids.contains(i))
            .collect();
        let dims = usize::try_from(self.info.dims).unwrap_or(0);
        let mean = mean_of_rows(&self.table, dims, &ids).ok_or(EmbedError::EmptyInput(index))?;
        finish(mean, dims, self.info.normalized)
    }

    fn embed_with_prefix(&self, prefix: &str, texts: &[&str]) -> Result<Vec<Vector>, EmbedError> {
        check_batch(texts)?;
        texts
            .iter()
            .enumerate()
            .map(|(i, t)| self.embed_one(i, &apply_prefix(prefix, t)))
            .collect()
    }
}

impl Embedder for StaticEmbedder {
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
    use crate::testkit::tiny_static;

    #[test]
    fn tiny_static_model_averages_and_normalises() {
        let (files, layout, info) = tiny_static();
        let e = StaticEmbedder::load(&files, &layout, info).unwrap();
        let v = e.embed_passages(&["alpha beta", "gamma"]).unwrap();
        // Rows: alpha = [1, 0, 0, 0], beta = [0, 1, 0, 0] → mean [0.5, 0.5, 0, 0] → normalised.
        let h = std::f32::consts::FRAC_1_SQRT_2;
        assert!(
            v[0].0
                .iter()
                .zip([h, h, 0.0, 0.0])
                .all(|(a, b)| (a - b).abs() < 1e-6)
        );
        assert_eq!(
            e.embed_passages(&["alpha beta"]).unwrap()[0],
            v[0],
            "batch equality"
        );
        // Unknown words map to the skipped [UNK] id; a text of only unknown words is empty.
        assert_eq!(
            e.embed_passages(&["alpha zzz"]).unwrap()[0],
            e.embed_passages(&["alpha"]).unwrap()[0]
        );
        assert!(matches!(
            e.embed_passages(&["zzz"]),
            Err(EmbedError::EmptyInput(0))
        ));
        // The query prefix token "q:" adds its own row.
        assert_ne!(
            e.embed_query("alpha").unwrap(),
            e.embed_passages(&["alpha"]).unwrap()[0]
        );
        // Truncation at max_tokens (4): later words do not count.
        let long = e.embed_passages(&["alpha beta gamma delta gamma"]).unwrap();
        assert_eq!(
            long[0],
            e.embed_passages(&["alpha beta gamma delta"]).unwrap()[0]
        );
        assert!(format!("{e:?}").contains("StaticEmbedder"));
    }

    /// The built-in constructors on a stand-in with the PE-1 layout (`model.safetensors` with `embeddings`,
    /// `tokenizer.json`), the unknown-token id each model skips and the model's dims.
    #[test]
    fn built_in_constructors_use_the_pe1_layout() {
        use crate::safetensors::{Dtype, write};
        for (dims, unk) in [(512usize, 1u32), (256, 0)] {
            let mut table = vec![0.0f32; 3 * dims];
            table[(1 - unk as usize) * dims] = 1.0; // the other low id's row (never a token here)
            table[2 * dims + 1] = 1.0; // "alpha"
            let mut vocab = serde_json::Map::new();
            vocab.insert("[UNK]".into(), unk.into());
            vocab.insert("[PAD]".into(), (1 - unk).into());
            vocab.insert("alpha".into(), 2.into());
            let tokenizer = serde_json::json!({
                "version": "1.0", "truncation": null, "padding": null, "added_tokens": [], "normalizer": null,
                "pre_tokenizer": { "type": "WhitespaceSplit" }, "post_processor": null, "decoder": null,
                "model": { "type": "WordLevel", "vocab": vocab, "unk_token": "[UNK]" }
            });
            let files = ModelFiles::from_parts(
                "org/m",
                "r",
                [
                    (
                        "model.safetensors".to_owned(),
                        write(&[("embeddings", Dtype::F32, vec![3, dims], table)]),
                    ),
                    (
                        "tokenizer.json".to_owned(),
                        tokenizer.to_string().into_bytes(),
                    ),
                ],
            );
            let e = if dims == 512 {
                StaticEmbedder::potion_retrieval_32m(&files).unwrap()
            } else {
                StaticEmbedder::blink_8m(&files).unwrap()
            };
            let i = e.info();
            assert_eq!(usize::try_from(i.dims).unwrap(), dims);
            assert_eq!(i.max_tokens, if dims == 512 { 512 } else { 8192 });
            assert!(i.normalized && i.query_prefix.is_empty() && i.passage_prefix.is_empty());
            assert_eq!(
                (i.pooling.clone(), i.recommended_metric),
                (Pooling::Mean, Metric::Cosine)
            );
            assert_eq!(i.tag(), "org/m@r");
            // The unknown token is skipped; a text of only unknown words is empty.
            let v = e.embed_passages(&["alpha zzz"]).unwrap().remove(0);
            assert_eq!(v, e.embed_passages(&["alpha"]).unwrap().remove(0));
            assert_eq!(v.0[1], 1.0);
            assert!(matches!(
                e.embed_passages(&["zzz"]),
                Err(EmbedError::EmptyInput(0))
            ));
        }
    }

    #[test]
    fn load_checks_the_table_shape() {
        let (files, layout, info) = tiny_static();
        let wrong = EmbedderInfo {
            dims: 5,
            ..info.clone()
        };
        assert!(matches!(
            StaticEmbedder::load(&files, &layout, wrong),
            Err(EmbedError::Load(_))
        ));
        let missing = StaticLayout {
            tensor: "nope".into(),
            ..layout
        };
        assert!(matches!(
            StaticEmbedder::load(&files, &missing, info),
            Err(EmbedError::Load(_))
        ));
    }
}
