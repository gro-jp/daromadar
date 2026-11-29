# nuqta-embed

An embedder turns text into a vector. This crate provides three, all in pure Rust: `CandleBert` (a small BERT model run with candle, feature `candle`), `StaticEmbedder` (Model2Vec-style static embeddings, feature `model2vec`) and `HashEmbedder` (a deterministic, model-free embedder for tests). Model files are fetched through an injected `Fetcher` and checked against pinned SHA-256 digests. With default features it has no heavy dependencies and does no I/O.

- **Status:** skeleton; implemented in milestone M3 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 6).
- **Kind:** core-ish (pure logic with larger compute dependencies; no network or database I/O).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `nuqta` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```rust,ignore
use nuqta_core::Embedder;
use nuqta_embed::HashEmbedder;

let embedder = HashEmbedder::new(384);                 // deterministic; for tests
let vectors = embedder.embed(&["first text", "second text"]).await?;
```

## Working on this crate

Read [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p nuqta-embed --lib`.
