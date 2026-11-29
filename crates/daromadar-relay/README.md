# daromadar-relay

A tiny program that runs inside the relay container and forwards TCP connections to exactly one fixed destination: the egress proxy. Sandbox containers have no other way out. It uses only the Rust standard library.

- **Status:** skeleton; implemented in milestone M5 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 06](../../specs/06-SANDBOX-BROWSER-AND-EGRESS.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 24).
- **Kind:** binary (has `src/main.rs`; all logic lives in `src/lib.rs`).
- **Licence:** MIT OR Apache-2.0.

## Working on this crate

Read [spec 06](../../specs/06-SANDBOX-BROWSER-AND-EGRESS.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-relay --lib`.
