# daromadar-providers

Runs one model turn at a time through the official command-line tools of the owner's AI subscriptions (`claude`, `codex`, `agy`) or through an API provider, parses their output streams and token usage, and routes turns between providers when a quota runs out.

- **Status:** skeleton; implemented in milestone M2 (Claude) and M6 (Codex, agy, API providers, routing) ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and, in `testdata/probes/claude/`, the scrubbed captures of build step P (one directory per probe, spec 11 §9), which the M2 parser and init-gate tests replay.
- **Defined by:** [spec 05](../../specs/05-PROVIDERS-AND-ROUTING.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 27).
- **Kind:** lib (a daromadar runtime library that may do I/O).
- **Licence:** MIT OR Apache-2.0.

## Working on this crate

Read [spec 05](../../specs/05-PROVIDERS-AND-ROUTING.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-providers --lib`.
