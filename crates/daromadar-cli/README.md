# daromadar-cli

The `daromadar` command. It talks to the local daemon through the `/api/v1` API and runs `serve` and the offline commands through `daromadar-daemon`. In this skeleton only `daromadar --version` works.

- **Status:** skeleton; implemented in milestone M2 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 09](../../specs/09-CONSOLE-CLI-AND-API.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 32).
- **Kind:** binary (has `src/main.rs`; all logic lives in `src/lib.rs`).
- **Licence:** MIT OR Apache-2.0.

## Try the skeleton

```sh
cargo build -p daromadar-cli
./target/debug/daromadar --version    # prints "daromadar 0.0.0" in a local build, exit status 0
./target/debug/daromadar anything     # prints a not-implemented notice, exit status 2 (USAGE)
```

## Working on this crate

Read [spec 09](../../specs/09-CONSOLE-CLI-AND-API.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-cli --lib`.
