# daromadar-otel

Sets up logging and tracing, exports spans over OTLP/HTTP to a local OpenTelemetry collector, defines the GenAI attribute names (token counts, cache use, latency) and the ClickHouse tables and queries behind `daromadar stats`.

- **Status:** skeleton; implemented in milestone M4 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 08](../../specs/08-AUDIT-AND-TELEMETRY.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 19).
- **Kind:** lib (a daromadar runtime library that may do I/O).
- **Licence:** MIT OR Apache-2.0.

## Working on this crate

Read [spec 08](../../specs/08-AUDIT-AND-TELEMETRY.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-otel --lib`.
