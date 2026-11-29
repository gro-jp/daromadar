# tijori-cli

The `tijori` command: a standalone secret vault you can use without daromadar. It stores secrets in a redb file or in PostgreSQL, can keep an unlock key in the operating system's keychain, and is the only program allowed to print a secret back to the owner (`tijori reveal`, terminal only).

- **Status:** skeleton; implemented in milestone M3 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 04](../../specs/04-TIJORI-VAULT.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 16).
- **Kind:** binary (has `src/main.rs`; all logic lives in `src/lib.rs`).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `tijori` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Try the skeleton

```sh
cargo build -p tijori-cli
./target/debug/tijori --version    # prints "tijori 0.0.0" in a local build, exit status 0
./target/debug/tijori anything     # prints a not-implemented notice, exit status 2 (USAGE)
```

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```sh
tijori init                      # create a vault and its first key slot
tijori put vault://github/token  # store a secret (value read without echo)
tijori list                      # handles and metadata, never values
```

## Working on this crate

Read [spec 04](../../specs/04-TIJORI-VAULT.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p tijori-cli --lib`.
