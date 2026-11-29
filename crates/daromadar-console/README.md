# daromadar-console

The local web console on 127.0.0.1 (runs, approvals, memory review, vault handles, policies, analytics) and the `/api/v1` HTTP API that the `daromadar` CLI uses. Pages are rendered on the server with Maud and updated live with HTMX and server-sent events.

- **Status:** skeleton; implemented in milestone M2 (API subset) and M7 (web console) ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 09](../../specs/09-CONSOLE-CLI-AND-API.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 30).
- **Kind:** lib (a daromadar runtime library that may do I/O).
- **Licence:** MIT OR Apache-2.0.

## Working on this crate

Read [spec 09](../../specs/09-CONSOLE-CLI-AND-API.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-console --lib`.
