# daromadar-runtime

The heart of daromadar: the durable `agent_run` workflow on zaamin, model turns, the ledger of tool calls, approvals, context assembly, skills, schedules and crash recovery. It holds the single `ToolDispatcher` implementation through which every side effect passes.

- **Status:** skeleton; implemented in milestone M2 (completed in M4) ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 12](../../specs/12-AGENT-RUNTIME.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 28).
- **Kind:** lib (a daromadar runtime library that may do I/O).
- **Licence:** MIT OR Apache-2.0.

## Working on this crate

Read [spec 12](../../specs/12-AGENT-RUNTIME.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-runtime --lib`.
