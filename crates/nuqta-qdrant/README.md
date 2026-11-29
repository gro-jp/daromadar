# nuqta-qdrant

An optional `VectorStore` that keeps vectors in an external Qdrant server instead of nuqta's own index. It passes the same contract tests as the built-in stores, so callers can switch without code changes.

- **Status:** skeleton; implemented in milestone M8 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 9).
- **Kind:** adapter (implements a core trait over one storage or network crate).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `nuqta` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```rust,ignore
// `client` is a qdrant_client::Qdrant connected to the server's gRPC port.
let store = nuqta_qdrant::QdrantStore::new(client);
store.upsert(&name, points).await?;
```

## Working on this crate

Read [spec 02](../../specs/02-NUQTA-VECTOR-ENGINE.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p nuqta-qdrant --lib`.
