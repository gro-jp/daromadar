//! `HashEmbedder` (spec 02 §20.2): deterministic feature hashing for tests; not for production retrieval.
//!
//! Lowercase; tokens = maximal runs of Unicode alphanumerics; features = each token plus each character 3-gram of
//! `"^" + token + "$"`; for each feature `h = fnv1a64(feature bytes)`, `idx = h % dims`,
//! `sign = if h >> 63 == 1 { -1.0 } else { 1.0 }`, `v[idx] += sign`; an all-zero vector (no alphanumerics) →
//! `EmptyInput`; L2 normalise. Prefixes are empty.

use nuqta_core::{EmbedError, Embedder, EmbedderInfo, Metric, Pooling, Vector};

use crate::pool::{check_batch, finish};

/// The model id of [`HashEmbedder`].
pub const HASH_MODEL_ID: &str = "nuqta/hash-v1";
/// Default output dimension.
pub const HASH_DEFAULT_DIMS: u32 = 64;
/// Tokens used per text; later tokens are truncated.
pub const HASH_MAX_TOKENS: u32 = 512;

/// FNV-1a, 64 bit.
#[must_use]
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The feature-hashing embedder.
#[derive(Debug, Clone)]
pub struct HashEmbedder {
    info: EmbedderInfo,
}

impl Default for HashEmbedder {
    fn default() -> Self {
        Self::new(HASH_DEFAULT_DIMS)
    }
}

impl HashEmbedder {
    /// An embedder with `dims` outputs (at least 1).
    #[must_use]
    pub fn new(dims: u32) -> Self {
        Self {
            info: EmbedderInfo {
                model_id: HASH_MODEL_ID.into(),
                revision: "1".into(),
                dims: dims.max(1),
                pooling: Pooling::Hash,
                normalized: true,
                query_prefix: String::new(),
                passage_prefix: String::new(),
                max_tokens: HASH_MAX_TOKENS,
                recommended_metric: Metric::Cosine,
            },
        }
    }

    /// The raw (unnormalised) feature counts of `text`.
    #[must_use]
    pub fn counts(&self, text: &str) -> Vec<f32> {
        let dims = usize::try_from(self.info.dims).unwrap_or(1);
        let dims_u64 = u64::from(self.info.dims);
        let mut v = vec![0.0f32; dims];
        let lower = text.to_lowercase();
        let max = usize::try_from(self.info.max_tokens).unwrap_or(usize::MAX);
        let tokens = lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
            .take(max);
        let mut add = |feature: &str| {
            let h = fnv1a64(feature.as_bytes());
            let idx = usize::try_from(h % dims_u64).unwrap_or(0);
            v[idx] += if h >> 63 == 1 { -1.0 } else { 1.0 };
        };
        for tok in tokens {
            add(tok);
            let wrapped: Vec<char> = std::iter::once('^')
                .chain(tok.chars())
                .chain(std::iter::once('$'))
                .collect();
            for w in wrapped.windows(3) {
                add(&w.iter().collect::<String>());
            }
        }
        v
    }

    fn embed_one(&self, index: usize, text: &str) -> Result<Vector, EmbedError> {
        let v = self.counts(text);
        if v.iter().all(|x| *x == 0.0) {
            return Err(EmbedError::EmptyInput(index));
        }
        finish(v, usize::try_from(self.info.dims).unwrap_or(1), true)
    }
}

impl Embedder for HashEmbedder {
    fn info(&self) -> &EmbedderInfo {
        &self.info
    }

    fn embed_passages(&self, texts: &[&str]) -> Result<Vec<Vector>, EmbedError> {
        check_batch(texts)?;
        texts
            .iter()
            .enumerate()
            .map(|(i, t)| self.embed_one(i, t))
            .collect()
    }

    fn embed_query(&self, text: &str) -> Result<Vector, EmbedError> {
        check_batch(&[text])?;
        self.embed_one(0, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a64_known_answers() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    /// Expected counts computed independently (a Python reimplementation of §20.2) for dims = 8.
    #[test]
    fn known_answer_vectors() {
        let e = HashEmbedder::new(8);
        assert_eq!(
            e.counts("Hello"),
            vec![0.0, 0.0, -1.0, -1.0, 0.0, 0.0, 2.0, 0.0]
        );
        assert_eq!(
            e.counts("hello world"),
            vec![1.0, 0.0, -1.0, 2.0, 0.0, -1.0, 2.0, -1.0]
        );
        assert_eq!(
            e.counts("Grüße, Welt!"),
            vec![-1.0, 1.0, 0.0, 1.0, 1.0, -1.0, 1.0, 1.0]
        );
        let v = e.embed_query("Hello").unwrap().0;
        let want = [
            0.0,
            0.0,
            -0.408_248_3,
            -0.408_248_3,
            0.0,
            0.0,
            0.816_496_6,
            0.0,
        ];
        for (a, b) in v.iter().zip(want) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn empty_inputs_and_batches() {
        let e = HashEmbedder::default();
        assert_eq!(e.info().dims, 64);
        assert_eq!(e.info().tag(), "nuqta/hash-v1@1");
        assert!(matches!(e.embed_query(""), Err(EmbedError::EmptyInput(0))));
        assert!(matches!(
            e.embed_query("  \n"),
            Err(EmbedError::EmptyInput(0))
        ));
        assert!(
            matches!(e.embed_query("!!! ..."), Err(EmbedError::EmptyInput(0))),
            "no alphanumerics"
        );
        assert!(matches!(
            e.embed_passages(&["ok", "?"]),
            Err(EmbedError::EmptyInput(1))
        ));
        assert!(matches!(
            e.embed_passages(&vec!["x"; 257]),
            Err(EmbedError::BatchTooLarge(257))
        ));
        assert_eq!(HashEmbedder::new(0).info().dims, 1);
    }

    #[test]
    fn deterministic_normalised_and_batch_equal() {
        let e = HashEmbedder::new(32);
        let a = e.embed_passages(&["alpha beta", "gamma"]).unwrap();
        let b = e.embed_passages(&["alpha beta"]).unwrap();
        assert_eq!(a[0], b[0]);
        assert_eq!(e.embed_query("alpha beta").unwrap(), a[0]);
        for v in &a {
            assert_eq!(v.0.len(), 32);
            let n: f64 = v.0.iter().map(|x| f64::from(*x).powi(2)).sum();
            assert!((n - 1.0).abs() < 1e-6);
        }
        assert_ne!(a[0], a[1]);
        assert_eq!(
            e.embed_query("ALPHA, beta!").unwrap(),
            a[0],
            "case and punctuation do not matter"
        );
    }

    #[test]
    fn truncates_at_max_tokens() {
        let e = HashEmbedder::new(16);
        let long: String = (0..600).map(|i| format!("w{i} ")).collect();
        let first: String = (0..512).map(|i| format!("w{i} ")).collect();
        assert_eq!(
            e.embed_query(&long).unwrap(),
            e.embed_query(&first).unwrap()
        );
    }
}
