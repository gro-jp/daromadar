# daromadar-mcp

The Model Context Protocol (MCP) server that the vendor CLIs (`claude`, `codex`, `agy`) connect to for daromadar's tools. It listens on 127.0.0.1 only, checks a fresh bearer token for every model turn, and hands each call to the dispatcher.

- **Status:** skeleton; implemented in milestone M2 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 16](../../specs/16-MCP-SERVER-AND-TOOLS.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 26).
- **Kind:** lib (a daromadar runtime library that may do I/O).
- **Licence:** MIT OR Apache-2.0.

## Working on this crate

Read [spec 16](../../specs/16-MCP-SERVER-AND-TOOLS.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-mcp --lib`.
