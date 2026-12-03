//! Test support (feature `testkit`, spec 02 §20.4): an in-memory [`ModelCache`] and a map-backed [`Fetcher`].
//! Only dev edges enable the feature (spec 00 R8). Nothing here touches the network or the file system.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use nuqta_core::EmbedError;

use crate::fetch::{Fetcher, ModelCache};

type Key = (String, String, String);

/// An in-memory model cache that counts writes.
#[derive(Debug, Default)]
pub struct MemModelCache {
    files: Mutex<BTreeMap<Key, Vec<u8>>>,
    writes: Mutex<u64>,
}

impl MemModelCache {
    /// An empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of `write_atomic` calls.
    #[must_use]
    pub fn writes(&self) -> u64 {
        *self.writes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ModelCache for MemModelCache {
    fn read(
        &self,
        model_id: &str,
        revision: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, EmbedError> {
        let key = (model_id.to_owned(), revision.to_owned(), path.to_owned());
        Ok(self
            .files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned())
    }

    fn write_atomic(
        &self,
        model_id: &str,
        revision: &str,
        path: &str,
        bytes: &[u8],
    ) -> Result<(), EmbedError> {
        let key = (model_id.to_owned(), revision.to_owned(), path.to_owned());
        self.files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, bytes.to_vec());
        *self.writes.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(())
    }
}

/// A fetcher serving fixed bodies by URL, enforcing `max_bytes` like a real client, and recording calls.
#[derive(Debug)]
pub struct MapFetcher {
    bodies: BTreeMap<String, Vec<u8>>,
    calls: Mutex<Vec<(String, u64)>>,
    enforce_limit: bool,
}

impl MapFetcher {
    /// A fetcher serving `bodies`.
    #[must_use]
    pub fn new(bodies: impl IntoIterator<Item = (String, Vec<u8>)>) -> Self {
        Self {
            bodies: bodies.into_iter().collect(),
            calls: Mutex::new(Vec::new()),
            enforce_limit: true,
        }
    }

    /// The same fetcher, but returning bodies above `max_bytes` too (a misbehaving client).
    #[must_use]
    pub fn without_limit(mut self) -> Self {
        self.enforce_limit = false;
        self
    }

    /// `(url, max_bytes)` of every call so far.
    #[must_use]
    pub fn calls(&self) -> Vec<(String, u64)> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait::async_trait]
impl Fetcher for MapFetcher {
    async fn get(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>, EmbedError> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((url.to_owned(), max_bytes));
        let body = self
            .bodies
            .get(url)
            .ok_or_else(|| EmbedError::Fetch("status 404".into()))?;
        if self.enforce_limit && u64::try_from(body.len()).unwrap_or(u64::MAX) > max_bytes {
            return Err(EmbedError::Fetch("body exceeds the size limit".into()));
        }
        Ok(body.clone())
    }
}

/// A tiny BERT fixture for the `CandleBert` runner (spec 02 §Tests): hidden size 8, one layer, two heads, a
/// WordLevel tokenizer over `alpha beta gamma delta q:` with whitespace splitting and no special tokens, SplitMix64
/// weights, `max_tokens` 8. Tensor names are those candle 0.11.1's `bert` module loads (probe PZ-02-11, settled from
/// its source). Returns the files and the matching `EmbedderInfo` (query prefix `"q: "`).
#[must_use]
pub fn tiny_bert() -> (crate::fetch::ModelFiles, nuqta_core::EmbedderInfo) {
    use crate::safetensors::{Dtype, write};
    let (h, inter, vocab, max_pos) = (8usize, 16usize, 7usize, 16usize);
    let mut g = nuqta_core::rng::SplitMix64::new(0x7171_B127);
    let mut rand = |n: usize| -> Vec<f32> { (0..n).map(|_| (g.next_f32() - 0.5) * 0.4).collect() };
    let ones = |n: usize| vec![1.0f32; n];
    let mut t: Vec<(String, Vec<usize>, Vec<f32>)> = vec![
        (
            "embeddings.word_embeddings.weight".into(),
            vec![vocab, h],
            rand(vocab * h),
        ),
        (
            "embeddings.position_embeddings.weight".into(),
            vec![max_pos, h],
            rand(max_pos * h),
        ),
        (
            "embeddings.token_type_embeddings.weight".into(),
            vec![2, h],
            rand(2 * h),
        ),
        ("embeddings.LayerNorm.weight".into(), vec![h], ones(h)),
        ("embeddings.LayerNorm.bias".into(), vec![h], rand(h)),
    ];
    let p = "encoder.layer.0.";
    for (name, out, inp) in [
        ("attention.self.query", h, h),
        ("attention.self.key", h, h),
        ("attention.self.value", h, h),
        ("attention.output.dense", h, h),
        ("intermediate.dense", inter, h),
        ("output.dense", h, inter),
    ] {
        t.push((format!("{p}{name}.weight"), vec![out, inp], rand(out * inp)));
        t.push((format!("{p}{name}.bias"), vec![out], rand(out)));
    }
    for ln in ["attention.output.LayerNorm", "output.LayerNorm"] {
        t.push((format!("{p}{ln}.weight"), vec![h], ones(h)));
        t.push((format!("{p}{ln}.bias"), vec![h], rand(h)));
    }
    let refs: Vec<(&str, Dtype, Vec<usize>, Vec<f32>)> = t
        .iter()
        .map(|(n, s, v)| (n.as_str(), Dtype::F32, s.clone(), v.clone()))
        .collect();
    let weights = write(&refs);
    let config = serde_json::json!({
        "vocab_size": vocab, "hidden_size": h, "num_hidden_layers": 1, "num_attention_heads": 2,
        "intermediate_size": inter, "hidden_act": "gelu", "hidden_dropout_prob": 0.0,
        "max_position_embeddings": max_pos, "type_vocab_size": 2, "initializer_range": 0.02,
        "layer_norm_eps": 1e-12, "pad_token_id": 0
    });
    let tokenizer = serde_json::json!({
        "version": "1.0", "truncation": null, "padding": null, "added_tokens": [], "normalizer": null,
        "pre_tokenizer": { "type": "WhitespaceSplit" }, "post_processor": null, "decoder": null,
        "model": {
            "type": "WordLevel",
            "vocab": { "[PAD]": 0, "[UNK]": 1, "alpha": 2, "beta": 3, "gamma": 4, "delta": 5, "q:": 6 },
            "unk_token": "[UNK]"
        }
    });
    let files = crate::fetch::ModelFiles::from_parts(
        "nuqta/tiny-bert",
        "1",
        [
            ("config.json".to_owned(), config.to_string().into_bytes()),
            (
                "tokenizer.json".to_owned(),
                tokenizer.to_string().into_bytes(),
            ),
            ("model.safetensors".to_owned(), weights),
        ],
    );
    let info = nuqta_core::EmbedderInfo {
        model_id: "nuqta/tiny-bert".into(),
        revision: "1".into(),
        dims: 8,
        pooling: nuqta_core::Pooling::Cls,
        normalized: true,
        query_prefix: "q: ".into(),
        passage_prefix: String::new(),
        max_tokens: 8,
        recommended_metric: nuqta_core::Metric::Cosine,
    };
    (files, info)
}

/// A tiny static (Model2Vec-style) fixture: a 7 × 4 F16 table whose rows for `alpha beta gamma delta` are unit
/// vectors, a WordLevel tokenizer with whitespace splitting, `[UNK]` (id 1) skipped, `max_tokens` 4 and query prefix
/// `"q: "`. The file and tensor names are the fixture's own (the real ones come from probe PE-1).
#[cfg(feature = "model2vec")]
#[must_use]
pub fn tiny_static() -> (
    crate::fetch::ModelFiles,
    crate::StaticLayout,
    nuqta_core::EmbedderInfo,
) {
    use crate::safetensors::{Dtype, write};
    let mut table = vec![0.0f32; 7 * 4];
    for (row, col) in [(2usize, 0usize), (3, 1), (4, 2), (5, 3)] {
        table[row * 4 + col] = 1.0;
    }
    table[6 * 4..].copy_from_slice(&[0.5, 0.5, 0.5, 0.5]);
    let weights = write(&[("table", Dtype::F16, vec![7, 4], table)]);
    let tokenizer = serde_json::json!({
        "version": "1.0", "truncation": null, "padding": null, "added_tokens": [], "normalizer": null,
        "pre_tokenizer": { "type": "WhitespaceSplit" }, "post_processor": null, "decoder": null,
        "model": {
            "type": "WordLevel",
            "vocab": { "[PAD]": 0, "[UNK]": 1, "alpha": 2, "beta": 3, "gamma": 4, "delta": 5, "q:": 6 },
            "unk_token": "[UNK]"
        }
    });
    let files = crate::fetch::ModelFiles::from_parts(
        "nuqta/tiny-static",
        "1",
        [
            ("weights.safetensors".to_owned(), weights),
            ("tok.json".to_owned(), tokenizer.to_string().into_bytes()),
        ],
    );
    let layout = crate::StaticLayout {
        weights_file: "weights.safetensors".into(),
        tokenizer_file: "tok.json".into(),
        tensor: "table".into(),
        skip_ids: vec![0, 1],
    };
    let info = nuqta_core::EmbedderInfo {
        model_id: "nuqta/tiny-static".into(),
        revision: "1".into(),
        dims: 4,
        pooling: nuqta_core::Pooling::Mean,
        normalized: true,
        query_prefix: "q: ".into(),
        passage_prefix: String::new(),
        max_tokens: 4,
        recommended_metric: nuqta_core::Metric::Cosine,
    };
    (files, layout, info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_bert_files_are_well_formed() {
        let (files, info) = tiny_bert();
        let st = crate::safetensors::SafeTensors::parse(files.get("model.safetensors").unwrap())
            .unwrap();
        assert_eq!(st.names().count(), 5 + 12 + 4);
        assert_eq!(
            st.tensor_f32("embeddings.word_embeddings.weight")
                .unwrap()
                .0,
            vec![7, 8]
        );
        let cfg: serde_json::Value =
            serde_json::from_slice(files.get("config.json").unwrap()).unwrap();
        assert_eq!(cfg["hidden_size"], 8);
        assert_eq!(info.dims, 8);
        let tok: serde_json::Value =
            serde_json::from_slice(files.get("tokenizer.json").unwrap()).unwrap();
        assert_eq!(tok["model"]["type"], "WordLevel");
    }
}
