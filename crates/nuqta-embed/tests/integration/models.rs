//! Real-model tests: every pinned manifest is complete in the models directory, the Model2Vec runners reproduce the
//! golden vectors of probe PE-1 (cosine ≥ 0.9999, spec 02 §20.2), and `CandleBert` runs bge-small-en-v1.5.

use nuqta_core::EmbedError;
use nuqta_embed::system::FsModelCache;
use nuqta_embed::{MANIFESTS, ModelFiles, ModelManifest, ensure_model};

use crate::support::Service;

/// The verified files of `m` from the models directory; `ensure_model` without a fetcher, so a missing file or one
/// failing its size or SHA-256 pin is `ModelUnavailable` and fails the test (spec 11 §5.3: never a skip).
async fn cached(dir: &str, m: &ModelManifest) -> ModelFiles {
    match ensure_model(m, &FsModelCache::new(dir), None).await {
        Ok(f) => f,
        Err(e @ EmbedError::ModelUnavailable(_)) => panic!(
            "{}@{}: {e} (a set models directory must hold every pinned file)",
            m.model_id, m.revision
        ),
        Err(e) => panic!("{}: {e}", m.model_id),
    }
}

#[tokio::test]
async fn every_pinned_manifest_is_complete() {
    let dir = crate::it_require!(Service::Models);
    for m in MANIFESTS {
        let files = cached(&dir, m).await;
        for f in m.files {
            assert_eq!(
                files.get(f.path).map(<[u8]>::len),
                usize::try_from(f.size).ok()
            );
        }
    }
}

#[cfg(feature = "model2vec")]
mod model2vec {
    use nuqta_core::{Embedder, Vector};
    use nuqta_embed::{BLINK_8M, POTION_RETRIEVAL_32M, StaticEmbedder};
    use serde_json::Value;

    use super::cached;
    use crate::support::Service;

    const GOLDEN: &str = include_str!("../../testdata/probes/model2vec_golden.json");

    fn cosine(a: &[f32], b: &[f64]) -> f64 {
        let dot: f64 = a.iter().zip(b).map(|(x, y)| f64::from(*x) * y).sum();
        let na: f64 = a.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>().sqrt();
        let nb: f64 = b.iter().map(|y| y.powi(2)).sum::<f64>().sqrt();
        dot / (na * nb)
    }

    fn check(e: &StaticEmbedder, golden: &Value, model_id: &str) {
        let texts: Vec<&str> = golden["texts"]
            .as_array()
            .expect("texts")
            .iter()
            .map(|t| t.as_str().expect("text"))
            .collect();
        assert_eq!(texts.len(), 32, "spec 02 §20.2: 32 fixed texts");
        let model = golden["models"]
            .as_array()
            .expect("models")
            .iter()
            .find(|m| m["model_id"] == model_id)
            .expect("golden model");
        let got: Vec<Vector> = e.embed_passages(&texts).expect("embed");
        for (i, (v, want)) in got
            .iter()
            .zip(model["vectors"].as_array().expect("vectors"))
            .enumerate()
        {
            let want: Vec<f64> = want
                .as_array()
                .expect("vector")
                .iter()
                .map(|x| x.as_f64().expect("number"))
                .collect();
            assert_eq!(v.0.len(), want.len(), "{model_id} text {i}: dims");
            let c = cosine(&v.0, &want);
            assert!(c >= 0.9999, "{model_id} text {i}: cosine {c}");
        }
        // Model2Vec models take no prefixes: a query embeds like a passage.
        assert_eq!(
            e.embed_query(texts[1]).expect("query"),
            got[1],
            "{model_id}: no query prefix"
        );
    }

    #[tokio::test]
    async fn static_embedders_match_the_golden_vectors() {
        let dir = crate::it_require!(Service::Models);
        let golden: Value = serde_json::from_str(GOLDEN).expect("golden json");
        let potion =
            StaticEmbedder::potion_retrieval_32m(&cached(&dir, &POTION_RETRIEVAL_32M).await)
                .expect("load potion-retrieval-32M");
        check(&potion, &golden, "minishlab/potion-retrieval-32M");
        let blink =
            StaticEmbedder::blink_8m(&cached(&dir, &BLINK_8M).await).expect("load blink-8M");
        check(&blink, &golden, "minishlab/blink-8M");
        assert_eq!(potion.info().tag(), POTION_RETRIEVAL_32M.tag());
        assert_eq!(blink.info().tag(), BLINK_8M.tag());
    }
}

#[cfg(feature = "candle")]
mod candle {
    use nuqta_core::{Embedder, Vector};
    use nuqta_embed::{BGE_QUERY_PREFIX, BGE_SMALL_EN_V1_5, CandleBert};

    use super::cached;
    use crate::support::Service;

    fn dot(a: &Vector, b: &Vector) -> f32 {
        a.0.iter().zip(&b.0).map(|(x, y)| x * y).sum()
    }

    /// No reference vectors exist for bge-small yet (spec 02 §Tests asks for golden vectors at cosine ≥ 0.999);
    /// this checks shape, normalisation, the query prefix and that a matching passage ranks first.
    #[tokio::test]
    async fn bge_small_runs_on_the_real_files() {
        let dir = crate::it_require!(Service::Models);
        let e =
            CandleBert::bge_small(&cached(&dir, &BGE_SMALL_EN_V1_5).await).expect("load bge-small");
        assert_eq!(e.info().tag(), BGE_SMALL_EN_V1_5.tag());
        assert_eq!(e.info().query_prefix, BGE_QUERY_PREFIX);
        let passages = [
            "Paris is the capital and largest city of France.",
            "The cat sat on the mat.",
            "Photosynthesis converts light energy into chemical energy.",
        ];
        let p = e.embed_passages(&passages).expect("passages");
        for v in &p {
            assert_eq!(v.0.len(), 384);
            assert!((dot(v, v) - 1.0).abs() < 1e-4);
        }
        let q = e
            .embed_query("What is the capital of France?")
            .expect("query");
        let scores: Vec<f32> = p.iter().map(|v| dot(&q, v)).collect();
        assert!(
            scores[0] > scores[1] && scores[0] > scores[2],
            "the matching passage ranks first: {scores:?}"
        );
        let single = e.embed_passages(&passages[..1]).expect("single");
        assert!(
            single[0]
                .0
                .iter()
                .zip(&p[0].0)
                .all(|(a, b)| (a - b).abs() < 1e-5),
            "batch equality"
        );
    }
}
