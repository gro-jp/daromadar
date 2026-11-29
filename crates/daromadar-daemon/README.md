# daromadar-daemon

Builds the running system for `daromadar serve`: reads the configuration, connects the database, wires every crate together, runs start-up self-tests and supervises the workers. It also hosts the offline commands the CLI runs without a daemon (for example `audit verify`) and the operations surface (`doctor`, services, backups).

- **Status:** skeleton; implemented in milestone M2 (ops surface in M7) ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 10](../../specs/10-OPS-AND-DEPLOYMENT.md) and [spec 09](../../specs/09-CONSOLE-CLI-AND-API.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 31).
- **Kind:** root (the composition root that wires every other crate together).
- **Licence:** MIT OR Apache-2.0.

## Working on this crate

Read [spec 10](../../specs/10-OPS-AND-DEPLOYMENT.md) and [spec 09](../../specs/09-CONSOLE-CLI-AND-API.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-daemon --lib`.
