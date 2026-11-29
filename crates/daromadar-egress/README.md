# daromadar-egress

All network traffic from sandboxes and tools leaves through this crate's forward proxy, which resolves names itself, blocks private and metadata addresses, and asks the policy before each new connection. Its HTTP client can add a secret header from the vault at the last moment, so the secret never passes through the model.

- **Status:** skeleton; implemented in milestone M5 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 06](../../specs/06-SANDBOX-BROWSER-AND-EGRESS.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 22).
- **Kind:** lib (a daromadar runtime library that may do I/O).
- **Licence:** MIT OR Apache-2.0.

## Working on this crate

Read [spec 06](../../specs/06-SANDBOX-BROWSER-AND-EGRESS.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-egress --lib`.
