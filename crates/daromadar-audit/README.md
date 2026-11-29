# daromadar-audit

Every important action daromadar takes is written to an audit log whose entries are chained by SHA-256 hashes, so a changed or deleted entry is detected. Signed Ed25519 checkpoints let you prove the log's state at a point in time. This crate holds the event model, the chain, the verifier and the `AuditLog` trait with an in-memory implementation.

- **Status:** skeleton; implemented in milestone M2 (signed checkpoints in M4) ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 08](../../specs/08-AUDIT-AND-TELEMETRY.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 18).
- **Kind:** pure (a daromadar crate held to the core rule: no network, database, process or file I/O).
- **Licence:** MIT OR Apache-2.0.

## Working on this crate

Read [spec 08](../../specs/08-AUDIT-AND-TELEMETRY.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-audit --lib`.
