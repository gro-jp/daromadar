# nuqta-embed

An embedder turns text into a vector. The `Embedder` trait lives in `nuqta-core` (`nuqta_core::Embedder`); this
crate provides the implementations and the model download code:

- `CandleBert` (feature `candle`): a BERT model such as `BAAI/bge-small-en-v1.5` run with candle on the CPU (CLS
  pooling, L2-normalised, up to 32 texts per forward pass);
- `StaticEmbedder` (feature `model2vec`): Model2Vec-style static embeddings (look up each token's row in an embedding
  table, average, L2-normalise), with nuqta's own inference;
- `HashEmbedder`: a deterministic, model-free embedder (feature hashing of words and letter triples). Every fast test
  that needs embeddings uses it. It is not meant for real retrieval.
- the pinned model manifests (`BGE_SMALL_EN_V1_5`, `POTION_RETRIEVAL_32M`, `BLINK_8M`) and `MODEL_ORIGINS`;
- `ensure_model`, which loads model files from an injected `ModelCache` or downloads them through an injected
  `Fetcher`, and accepts a file only when its size and SHA-256 match the manifest;
- `system::FsModelCache`, the cache on disk (`<root>/<model id with / → __>/<revision>/<file>`, written atomically);
- nuqta's own safetensors reader and the pooling helpers the model runners share.

With default features it has no heavy dependencies and does no I/O of its own: the network only through the
`Fetcher` you pass, the file system only through the `ModelCache` you pass.

- **Status:** implemented in milestone M3 ([spec 11 §3.5](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)); the
  milestone is not closed yet. Pre-1.0, so the API may still change. The three manifests are pinned to one commit
  each, with the size and SHA-256 of every file (probe PE-1, 2026-12-03). `StaticEmbedder::potion_retrieval_32m` and
  `StaticEmbedder::blink_8m` load the two Model2Vec models (a custom model takes a `StaticLayout`), and
  `CandleBert::bge_small` loads bge-small-en-v1.5. Both runners are tested on tiny generated models in the unit
  tests and on the real pinned files in the integration tests, where the Model2Vec runners must reproduce the golden
  vectors in `testdata/probes/model2vec_golden.json` (cosine ≥ 0.9999).
- **Defined by:** [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md) §20; [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) row 6.
- **Kind:** core-ish. **Licence:** MIT OR Apache-2.0 (the model files carry their own licences). **MSRV:** Rust 1.94.

## Example

```rust
use nuqta_core::Embedder;
use nuqta_embed::HashEmbedder;

let embedder = HashEmbedder::new(64);
let vectors = embedder.embed_passages(&["first text", "second text"])?;
assert_eq!(vectors[0].0.len(), 64);
```

Texts that are empty or contain no letters or digits are rejected (`EmbedError::EmptyInput`); at most 256 texts per
call.

## Working on this crate

Read [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and
[CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests run with `cargo nextest run -p nuqta-embed --lib`; they never
read a real model file and never use the network (`MemModelCache`, `MapFetcher` and the `tiny_bert()` fixture behind
the `testkit` feature). Add `--features candle,model2vec,testkit` to run the runner tests; the first build compiles
candle and takes several minutes.

The integration tests read the real model files from a directory you name; they never download. Fill it once
(about 300 MB, with `curl`; each file is checked against its pinned size and SHA-256), then run them:

```bash
DAROMADAR_IT_MODELS_DIR=$PWD/target/it-models cargo xtask it-setup
NUQTA_IT_MODELS_DIR=$PWD/target/it-models cargo nextest run -p nuqta-embed --all-features --profile integration --test integration
```

Without the variable the model tests print `SKIP models: …` and pass; with it set, a missing or corrupt file fails
them.
