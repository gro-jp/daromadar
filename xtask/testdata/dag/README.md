# `cargo xtask dag` — crate-graph rules and their test fixtures

`cargo xtask dag` keeps the workspace's crate graph the shape spec 00 says it must have: the four engines
(`zaamin`, `nuqta`, `silsila`, `tijori`) never depend on each other or on `daromadar-*`, the core crates stay free
of network and database code, test-only features never reach a shipped binary, and tool handlers can only be
reached through the dispatcher. The rules are R1–R12 of
[spec 00 §3.1](../../../specs/00-WORKSPACE-AND-CRATE-DAG.md); this directory holds the fixtures its unit tests run on.

## Running it

```sh
cargo xtask dag                                  # all four targets of spec 00 GRAPH_TARGETS
cargo xtask dag --target aarch64-unknown-linux-gnu   # one target (repeatable)
cargo xtask dag --json                           # machine-readable output
```

- Exit status 0: no rule is violated. Exit status 1: at least one violation (or Cargo failed).
- It runs offline against the committed `Cargo.lock` (`--locked --offline`); it never changes it and never
  touches the network. If Cargo reports a missing package, prefetch with `cargo fetch --locked` first.
- Targets need no installed standard library: `cargo metadata --filter-platform`, `cargo tree --target` and
  `rustc --print cfg --target` all work without one.
- `cargo xtask verify` runs it after `cargo deny check` (spec 11 §7.1); CI's lint job runs it too.

On the skeleton workspace a run takes a few seconds: five `cargo metadata` calls, four `rustc --print cfg` calls
and no `cargo tree` call. `cargo tree` runs only when the unified graph shows a possible problem.

## Reading the output

One line per finding, on standard output:

```text
DAG-R2 zaamin-core [x86_64-apple-darwin] normal: forbidden crate `reqwest` via zaamin-core -> reqwest 0.13.5
DAG-R1 nuqta-hnsw: undeclared workspace edge nuqta-hnsw -> silsila-core (dev): engine crates never depend on another family or on daromadar-*
warning (unified-only) DAG-R2 nuqta-core [aarch64-apple-darwin] dev: forbidden crate `hyper` via …
```

- `DAG-<rule>` is the rule id (`R1` … `R12`, or `MAP` when the member list, spec 00 §2's crate map and
  `xtask/src/crates.rs` `CRATES` differ, or a `CRATES` kind differs from its spec 00 §2 row).
- Then the crate the finding is about. Findings on a resolved graph add the target triple in brackets and the
  closure kind (`normal`, `dev`, `build`); findings on a declared edge name the kind inside the message
  (`(dev)`, `(normal, optional)`).
- `via a -> b 1.0.0 -> c 2.0.0` is the shortest dependency path that reaches the problem.
- `warning (unified-only)`: the workspace-wide graph (all members, all features unified) shows the problem, but
  Cargo's resolution for that one crate (`cargo tree -p <crate>`) does not. Another member brings it in. This
  does not fail the run; it is a hint that the crate is one feature flag away from the problem.

`--json` prints one array; every element has `rule`, `crate`, `target`, `kind`, `path`, `severity` and
`message`.

The summary line (members, targets, `cargo tree` runs, counts) goes to standard error.

## What each rule wants, and the usual fix

| rule | what it checks | usual fix |
|---|---|---|
| R1 | every workspace edge is in the crate's row of spec 00 §2; dev edges add only the crate's own engine family, its normal set or `*-core` crates; `daromadar-memory → nuqta-embed` only as listed | remove the edge, or move the code to a crate that may have it; never "fix" it by editing the tables in `xtask/src/dag/rules/mod.rs` without the spec change |
| R2 | core, core-ish and pure crates reach no I/O crate (`sqlx`, `redis`, `redb`, `reqwest`, `hyper`, `axum`, …), not even in tests | put the I/O behind a trait in the core crate and implement it in an adapter |
| R3 | in those crates `tokio` resolves without `net`, `process`, `fs`, `full` | ask only for `sync`, `time`, `rt`, `macros` |
| R4 | only `daromadar-memory` declares both `silsila-core` and `nuqta-core` | go through `daromadar-memory` |
| R5 | adapters (`*-pg`, `*-redb`, `nuqta-qdrant`, `zaamin-valkey`, `daromadar-store-pg`) are dependencies of the daemon, the CLI or (tijori) `tijori-cli` only | wire the adapter in the daemon and pass a trait object down |
| R6 | only `daromadar-tools` (and the daemon) declares egress, sandbox, memory and `tijori-core` together; the runtime never declares sandbox or `tijori-core` | use the re-exports of `daromadar-tools` |
| R7 | only `ring` builds native code (`cc`, `cmake`, `bindgen`, `pkg-config`, `vcpkg` build edges) | pick the pure-Rust feature of the dependency (spec 00 §13) |
| R8 | `test-util`, `testkit`, `mock`, `dev-tools`, `scripted-cli` only on dev edges or from other test features, never from `default` or any other feature outside that list (in the crate's own `[features]` too: `clock-support = ["test-util"]` fails); `tijori-core/reveal` only from `tijori-cli` | enable the feature in `[dev-dependencies]` |
| R9 | `serde_json` never gets `arbitrary_precision` under the CLI or the daemon | drop the feature; it changes `canon` digests |
| R10 | licence `MIT OR Apache-2.0`, `version`/`rust-version`/`edition`/`license` from the workspace, `[lints] workspace = true`, `#![forbid(unsafe_code)]` at the top of every lib and bin root, `publish = false` on `daromadar-*` and `xtask` | copy the member manifest template of spec 00 §4 |
| R11 | `deny.toml` licence exceptions never allow GPL/LGPL/AGPL, BUSL-1.1, SSPL-1.0 or `0BSD` (D9: 0BSD only for vendored front-end assets); an MPL-2.0 exception names one crate and has a `# reason:` comment on the line before | remove the exception; find another crate |
| R12 | only the runtime and the daemon declare `daromadar-tools`; `ToolRegistry::new` only in `crates/daromadar-daemon/src/wiring.rs` (or `src/wiring/`) and in `daromadar-tools` itself; `clippy.toml` disallows it, without `allow-invalid` | call tools through the dispatcher |

## How the check works

1. `cargo metadata --all-features --locked --offline` gives every member's declared dependencies (all kinds, all
   `[target.*]` tables, optional ones included) and `[features]` tables: R1, R4, R5, R6, R8, R12a.
2. For each target, `cargo metadata --filter-platform <triple>` gives the resolved graph. Edge kinds whose
   `cfg(..)` does not hold for the triple (from `rustc --print cfg`) are dropped. From it the normal, dev and
   build closures of each crate are computed: R2, R7, R12a.
3. Every hit of step 2, and every crate whose unified feature set could break R3, R8(d) or R9, is checked again
   with `cargo tree -p <crate> --target <triple> --all-features --locked --offline` (`--edges normal`, `normal,dev`, or
   `-i <helper>` for R7). That is what `cargo build -p <crate>` would really build.
4. Member manifests, crate roots, `crates/*/src/**/*.rs`, `deny.toml` and `clippy.toml` are read as text: R10,
   R11, R12b, R12c. `ToolRegistry::new` inside `//` comments does not count.

Code: `xtask/src/dag/` — `model.rs` (graph types and closures), `load.rs` (Cargo and file input), `rules/`
(`mod.rs` holds the constant tables, `declared.rs`, `resolved.rs` and `text.rs` the rules), `report.rs` (output).

## The fixtures in this directory

- `graphs/*.json` — synthetic workspaces, one file per rule (R4–R6 share one), plus `redteam-sec-vlt-09.json`
  for spec 14's SEC-VLT-09. The SEC-DSP-03 red-team tests reuse cases of `r12-dispatcher-only.json`.
- `metadata/` — real `cargo metadata`, `cargo tree` and `rustc --print cfg` output recorded from a four-crate
  probe workspace, with local paths replaced by `/ws/…` and `/cargo/registry/src/…`. `load.rs`'s parser tests
  read them.

The tests live in `xtask/src/dag/rules/tests/` (`redteam/` holds the `sec_dsp_03_*` and `sec_vlt_09_*` tests)
and run in the fast tier: `cargo nextest run -p xtask --lib dag::`.

### Fixture case format

```json
{
  "rule": "one line saying what the file covers",
  "cases": [
    {
      "name": "unique, readable case name",
      "expect": ["R1"],
      "warnings": [],
      "contains": ["text that must appear in the printed lines"],
      "members": [
        {
          "name": "daromadar-memory",
          "deps": [{ "name": "nuqta-embed", "optional": true, "uses_default_features": false }],
          "features": { "test-util": ["dep:nuqta-embed"] }
        },
        { "name": "nuqta-embed" }
      ],
      "graphs": [
        {
          "target": "x86_64-apple-darwin",
          "packages": [{ "name": "tokio", "version": "1.54.1", "features": ["sync"] }],
          "edges": [["zaamin-core", "tokio", "normal"]]
        }
      ],
      "trees": [{ "crate": "zaamin-core", "edges": "normal", "output": "zaamin-core v0.0.0 (/ws/crates/zaamin-core)|\ntokio v1.54.1|sync\n" }],
      "parents": [{ "crate": "nuqta-embed", "of": "cc@1.2.0", "output": "0cc v1.2.0\n1esaxx-rs v0.1.10\n" }],
      "files": [{ "path": "crates/daromadar-console/src/x.rs", "text": "ToolRegistry::new()" }],
      "deny_toml": "…",
      "clippy_toml": null
    }
  ]
}
```

- `expect` and `warnings` are compared as **sets** with the rule ids the case produces, so a case also proves that
  no other rule fires. A passing case has `"expect": []`. Every file needs at least one passing and one failing
  case (the test enforces it).
- `members[].deps[]`: `name`, and optionally `kind` (`normal` default, `dev`, `build`), `rename`, `target`
  (`cfg(..)`), `optional`, `uses_default_features` (default `true`), `features`.
- Member defaults are conforming: a manifest with workspace inheritance and `[lints] workspace = true`, a
  `src/lib.rs` with `#![forbid(unsafe_code)]`, licence `MIT OR Apache-2.0`, `publishable` false for
  `daromadar-*` and `xtask`. Override with `manifest`, `roots`, `license`, `publishable`.
- `graphs[].edges` are `[from, to, kind]`; a package is `name` or `name@version`. Packages not listed in
  `packages` are created with version `1.0.0` (members `0.0.0`); the same pair listed twice with two kinds
  becomes one edge with both kinds. `target` defaults to `x86_64-apple-darwin`.
- `trees` and `parents` are recorded `cargo tree` output (`--prefix none --format "{p}|{f}"`, and
  `-i <name@version> --prefix depth --format "{p}"`). If a rule asks for one the case does not record, the test
  fails with "has no recorded cargo tree", so every per-package call is visible in the fixture.
- `deny_toml` / `clippy_toml` default to the repository's files; `null` means the file is missing.

### Adding a case

1. Pick the file of the rule, copy a neighbouring case, give it a new `name`.
2. Keep the workspace minimal: only the members the edge needs.
3. Run `cargo nextest run -p xtask --lib dag::rules::tests` and read the printed lines if it fails.
4. A new rule parameter (a new test feature, an allowed edge) is a spec 00 change first; then change the table in
   `xtask/src/dag/rules/mod.rs` and add one passing and one failing case here in the same pull request.

### Re-recording `metadata/`

The probe workspace has members `alpha` (lib and bin; normal dep `beta`; optional `delta` with default features
off; `gamma` both as a `cfg(windows)` normal dep and as a dev dep with feature `extra`; build dep `cfg-if`),
`beta`, `gamma` (feature `extra`) and `delta`. Record with `--all-features --locked`, then replace the probe
directory with `/ws` and the registry source directory with `/cargo/registry/src` before committing; the files
must not contain any local path.
