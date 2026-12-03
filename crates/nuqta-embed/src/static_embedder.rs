//! `StaticEmbedder` (feature `model2vec`, spec 02 §20.2): nuqta's own Model2Vec-style static inference (the
//! `model2vec-rs` crate is not a dependency). The embedding table is read with nuqta's safetensors reader (F32 or F16),
//! texts are tokenised with `tokenizers` without special tokens, the rows of the token ids are averaged and the result
//! is L2-normalised. This file is coverage-exempt (spec 00 §9.2) and checked against real model files in the
//! integration tier.
//!
//! The file names, the embedding tensor's name, which token ids are skipped and whether outputs are normalised are
//! facts of the published models that build step P confirms (probe PE-1). They are therefore inputs here
//! ([`StaticLayout`]), not constants; the model-specific constructors are added with the PE-1 results.

use nuqta_core::{EmbedError, Embedder, EmbedderInfo, Vector};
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
