# daromadar-tools

Defines every tool the model can call (name, JSON schema, annotations, risk class), the handlers that carry them out, and the result shaping that trims and labels output. Handlers can only be run with a permit that the dispatcher mints after the policy check, so no code path skips the gate.

- **Status:** skeleton; implemented in milestone M2 (first tools), extended in M4 and M5 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 16](../../specs/16-MCP-SERVER-AND-TOOLS.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 25).
- **Kind:** lib (a daromadar runtime library that may do I/O).
- **Licence:** MIT OR Apache-2.0.

## Working on this crate

Read [spec 16](../../specs/16-MCP-SERVER-AND-TOOLS.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-tools --lib`.
