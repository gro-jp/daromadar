# tijori-pg

Stores tijori's encrypted records in the PostgreSQL schema `tijori`. The database only ever sees ciphertext and metadata; keys stay in the vault process.

- **Status:** skeleton; implemented in milestone M3 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 04](../../specs/04-TIJORI-VAULT.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 14).
- **Kind:** adapter (implements a core trait over one storage or network crate).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `tijori` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```rust,ignore
let store = tijori_pg::PgVaultStore::new(pool);
store.migrate().await?;                                  // as the owner role
let vault = tijori_core::Vault::open(config, deps_with(store)).await?;
```

## Working on this crate

Read [spec 04](../../specs/04-TIJORI-VAULT.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p tijori-pg --lib`.
