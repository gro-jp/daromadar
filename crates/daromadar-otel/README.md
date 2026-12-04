# daromadar-otel

Sets up logging and tracing, exports spans over OTLP/HTTP to a local OpenTelemetry collector, defines the GenAI attribute names (token counts, cache use, latency) and the ClickHouse tables and queries behind `daromadar stats`.

- **Status:** M2 part done; the crate is implemented in milestone M4 (`m4-telemetry`) ([spec 11 §3.4](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Until then it holds only what M2 needs, listed below, and stays inactive in the coverage gate list (`xtask/src/crates.rs`).
- **Defined by:** [spec 08](../../specs/08-AUDIT-AND-TELEMETRY.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 19).
- **Kind:** lib (a daromadar runtime library that may do I/O).
- **Licence:** MIT OR Apache-2.0.

## What is in the crate today

| item | what it is | spec |
|---|---|---|
| `outbox::OutboxRecord`, `outbox::AnalyticsTable` | one row of the telemetry outbox, the record type that store methods take in `Emit.outbox`. No code writes one before `m4-telemetry` | 08 §14.3, §15.1 |
| `setup::init`, `setup::subscriber`, `setup::LogConfig`, `setup::LogFormat`, `setup::TelemetryGuard` | the local log layers: the log file (JSON lines by default) and the human stderr output, both at `log.level` | 08 §11 "By milestone" |

How the daemon sets up logging (`daromadar serve` step 4, spec 09 §10; planned, available from milestone M2):

```rust,ignore
use daromadar_otel::setup::{init, LogConfig, LogFormat};

let cfg = LogConfig { filter: "info".into(), file_format: LogFormat::Json }; // DAROMADAR_LOG or log.level
let guard = init(&cfg, rotating_file_writer, Some(scrubbing_stderr_writer))?;
// … run …
guard.shutdown(std::time::Duration::from_secs(5)).await?; // returns at once until m4-telemetry
```

Both writers are passed in by the daemon: the file writer is the size-based rotating writer of
[spec 10 §12](../../specs/10-OPS-AND-DEPLOYMENT.md), and either writer can run every line through the vault scrubber
before it is written. This crate never opens a file or the process's stderr itself. There is no OTLP exporter yet,
and the `[telemetry]` keys of `daromadar.toml` have no effect until `m4-telemetry`.

## Working on this crate

Read [spec 08](../../specs/08-AUDIT-AND-TELEMETRY.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-otel --lib`.
