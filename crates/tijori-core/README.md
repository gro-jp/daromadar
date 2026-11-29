# tijori-core

tijori keeps secrets (API keys, passwords, TOTP seeds) so that an AI model never sees them. Secrets are encrypted with XChaCha20-Poly1305 under per-secret keys, which are themselves encrypted under a master key unlocked by a password (Argon2id) or other key slots. Code refers to a secret only by a handle such as `vault://github/token`. A secret leaves the vault only through a typed "sink" (for example "put it in the Authorization header of a request to this pinned origin"), and a streaming scrubber removes any secret value that shows up in output anyway. This crate holds all of that plus the `VaultStore` trait, an in-memory store and the contract test macro (feature `testkit`). Its optional features: `age` (age key slots and backups), `fs` (a file checkpoint store) and `reveal` (only for the standalone `tijori` CLI).

- **Status:** skeleton; implemented in milestone M3 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 04](../../specs/04-TIJORI-VAULT.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 13).
- **Kind:** core (pure domain logic; no network, database, process or file I/O).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `tijori` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```rust,ignore
use tijori_core::{Vault, HttpHeaderSink};

let vault = Vault::open(config, deps).await?;            // store, clock, entropy, KDF runner
vault.unseal(password_input, Default::default()).await?;
// The closure gets the header to send; the plaintext is zeroized when it returns.
vault.use_secret(HttpHeaderSink, request, async |header| send_with(header)).await?;
```

## Working on this crate

Read [spec 04](../../specs/04-TIJORI-VAULT.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p tijori-core --lib`.
