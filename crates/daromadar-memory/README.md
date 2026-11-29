# daromadar-memory

The agent's long-term memory: remember, recall, forget and timeline. It combines silsila (facts over time), nuqta (similar-meaning search), a full-text index and plain notes, and quarantines memories that came from untrusted sources until the owner reviews them. It is the only crate allowed to use both the graph and the vector engine.

- **Status:** skeleton; implemented in milestone M4 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 15](../../specs/15-MEMORY.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 21).
- **Kind:** pure (a daromadar crate held to the core rule: no network, database, process or file I/O).
- **Licence:** MIT OR Apache-2.0.

## Working on this crate

Read [spec 15](../../specs/15-MEMORY.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-memory --lib`.
