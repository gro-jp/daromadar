# xtask

Repository tooling for the daromadar workspace. You run it through Cargo from anywhere inside the repository:

```sh
cargo xtask --help          # list every subcommand
cargo xtask verify          # the per-task verification loop (spec 11 §7.1)
```

`cargo xtask` is an alias defined in `.cargo/config.toml` (`run --package xtask --locked --`), so it always builds
this crate with the committed `Cargo.lock`. xtask is tooling, not shipped code: it may spawn `cargo`, `git`, `rustup`
and `curl`, read environment variables and open sockets, it is outside the crate-graph closure rules, and it has no
coverage gate (spec 00 §9.1, spec 11 §3.1).

- **Status:** every M0 subcommand and step P's `probes server` and `probes run` are implemented (the "status"
  column below). The others are stubs that print
  `xtask <name>: not yet implemented (milestone <Mn>)` and exit 0, so `verify` and the CI workflows can already call
  them; each one's milestone replaces its stub.
- **Defined by:** [spec 00 §9](../specs/00-WORKSPACE-AND-CRATE-DAG.md) (what each subcommand does) and
  [spec 11 §3.1](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) (when it arrives and who runs it); row 33 of spec 00 §2
  lists its dependencies.
- **Licence:** MIT OR Apache-2.0. Not published to crates.io.

## Subcommands

| subcommand | what it does | milestone | status |
|---|---|---|---|
| `dag [--target <triple>]... [--json]` | checks the crate dependency rules R1–R12 (spec 00 §3) and that `src/crates.rs` matches the workspace members; output format and fixtures: [testdata/dag/README.md](testdata/dag/README.md) | M0 | implemented |
| `coverage {fast\|merged\|ratchet} [--input <lcov>]` | per-crate line-coverage gates from LCOV (spec 11 §6); without `--input` it runs the llvm-cov commands itself | M0 | implemented |
| `coverage-merged-ci` | CI integration job: merged coverage plus the ratchet check; skips the integration run while no crate has an `integration` target | M0 | implemented |
| `test-budget [--max-ms <n>] [--total-s <n>]` | fast-tier time budget from nextest JUnit (defaults 100 ms per test, 5 s in total). A test over 100 ms in the parallel run is re-run alone in the nextest profile `budget-recheck`; if it is still over, it runs alone once more. It fails only when the faster of the two runs is over 100 ms. The total is not judged when the 1-minute load was already above half the physical cores, for example above 4 on 8 cores (`verify` samples it before it builds anything); it then prints `NOT MEASURABLE` as a warning. With `CI` set, the old rule applies: raw times, no re-run, no load check (CI passes `--max-ms 300 --total-s 0`) | M0 | implemented |
| `verify [--ci] [--full] [--release]` | the verification loop; `--release` checks shipped binaries | M0 (`--release`: M2) | implemented (`--release` reports "skipped until M2") |
| `fixtures {scrub [<raw-dir> --out <fixture-dir>]\|check}` | scrub captured fixtures; check them for leaked data | M0 | implemented |
| `probes {list [--check]\|server [--log <file>] [--token-file <file>] [--port <n>] [--allowed-origin <origin>]…\|run [<group>] [--only <id>]… [--milestone <id>] [--max-turns <n>] [--data-dir <dir>] [--cli-bin <file>] [--dry-run]}` | live-probe registry, probe MCP server and probe runner; `run` spends subscription quota (capped; only the owner starts it). See [Probes](#probes) | M0 (`list`), P (`server`, `run`) | implemented for groups C and M; groups X, A and API follow before M6 |
| `it-setup`, `it-clean` | integration roles, databases and the model cache; cleanup | M0, M1, M3 | roles implemented; databases M1, models M3 |
| `next-version` | prints the next release tag (`v0.0.1` first, each part 0–99 without a leading zero; other tags are ignored) | M0 | implemented |
| `tag-version <tag>` | prints the version of a canonical release tag (`v0.1.9` → `0.1.9`); any other tag fails with exit 1 and prints nothing on standard output (release workflow) | M0 | implemented |
| `set-version [--check] <x.y.z>` | stamps a release version into the checkout (release workflow only); `--check` stamps a temporary copy instead and checks its lockfile, leaving this checkout untouched (CI `lint` job) | M0 | implemented |
| `install-tools` | installs cargo-deny, cargo-llvm-cov, cargo-nextest and the 1.94 toolchain; skips what is already installed | M0 | implemented |
| `ci-images --check` | CI service images match `deploy/compose.yaml`; a no-op until that file exists | M0 | implemented |
| `invariants [--milestone <Mn>] [--listed]` | spec 14 ids against the red-team tests | M2 | stub |
| `schema-snapshot [--check]` | `daromadar` schema snapshot for migration review | M2 | stub |
| `images {build\|pin}` | build container images; pin digests in the compose file | M5 (`build`), M7 (`pin`) | stubs |
| `lint-deploy [--release]` | text checks on `deploy/compose.yaml` | M7 | stub |
| `asset-licences` | vendored front-end licences against owner decision D9 | M7 | stub |

Exit status: 0 on success (including stubs), 1 when a check fails, 2 for a usage error (unknown subcommand or bad
flag, reported by clap), 130 when a signal stopped `probes run`.

## Probes

A probe checks one fact the specs could not verify against the installed vendor CLI. How to run them, step by step, is
in [Running the live probes (step P)](../docs/developer-guide/running-live-probes.md). In short:

```sh
cargo xtask probes list                      # the registry and what pending probes block
cargo xtask probes list --check              # the registry against the specs
cargo xtask probes run C --dry-run           # every argv, environment, file and the turn total; spawns nothing
cargo xtask probes run C --milestone P       # spends quota: only the owner starts it
cargo xtask probes server                    # the probe MCP server alone, in the foreground
```

`probes run` takes a group (`C` or `M`), `--only <id>` (repeatable, aliases work) or both. Other arguments:

| argument | default | meaning |
|---|---|---|
| `--milestone <id>` | `P` | label the turns are counted under in `target/probes/turns.toml`: `P`, `M0` to `M8`, or a branch named in a registry entry's `consumers` |
| `--max-turns <n>` | 40 | cap for that label; a selection that would pass it exits 1 and spawns nothing |
| `--data-dir <dir>` | `DAROMADAR_DATA_DIR`, `DAROMADAR_HOME`, else the OS default (spec 00 §11.6) | profiles are read by the CLI from `<data>/providers/<cli>/`; turn directories are `<data>/run/probe-<id>-<timestamp>/`. Refused: `..`, a symlink at the profile or run directory, anything that leads into `~/.claude`, `~/.codex` or `~/.gemini` |
| `--cli-bin <file>` | `claude` on `PATH` | the binary to drive; a missing or non-executable file is an error, never a reason to look on `PATH` |
| `--dry-run` | off | print only: nothing is spawned, written or counted, and the profile directory is not read |

Files a run writes, all 0600 in 0700 directories and all git-ignored:

| path | content |
|---|---|
| `target/probes/raw/<id>/<timestamp>/<variant>/` | argv, environment, stdin, stdout, stderr, exit and timings, server-log slice, generated files (token replaced), canaries, `meta.toml`; the full layout is in `src/probes/run/capture.rs` |
| `target/probes/raw/<id>/<timestamp>/verdict.toml` | the automatic check: `pass`, `fail` or `needs-human`, a one-line summary and the evidence |
| `target/probes/server/server-<timestamp>.jsonl` | the probe server's request log (every credential-like value is `REDACTED`) |
| `target/probes/server/server-<timestamp>.effects` | one line per `probe_effect` call |
| `target/probes/turns.toml` | the turn ledger |
| `target/probes/turns.lock`, `target/probes/turns.toml.lock` | one `probes run` at a time; one ledger writer at a time |
| `<data>/run/provider-claude.lock` | the profile lock (spec 05 §4.4), held exclusively during a run |

A run stopped by Ctrl-C, SIGTERM or SIGHUP stops the CLI's process group, removes the token file and the canaries, keeps
the capture so far and exits 130.

`probes server` in the foreground writes its bearer token to `--token-file` (0600, default
`target/probes/server/token-<timestamp>-<pid>`) and never prints it. The file must not exist; it is removed when the server
stops (Ctrl-C, SIGTERM, SIGHUP). `--log`, `--port` and `--allowed-origin` set the
log file, the port on 127.0.0.1 (0 = any free port) and accepted `Origin` values (none by default). When a call is
answered over SSE, the log entry holds the messages the tool handler sent, not the bytes on the wire: xtask has no
stream crate to copy them from. For a tool the variant wants streamed, the entry also says how the server tried to open the
stream (`sse`) and when the response head went out (`head_ms`).

The tests never start a vendor CLI. They use a fake spawner, or the script `testdata/probes-fake-cli/claude` with an
explicit `--cli-bin`, a temporary data directory and a decoy `claude` on `PATH` that must not run
(`src/probes/run/e2e.rs`). `testdata/probes-checks/` holds synthetic captures for the checks.

## Code layout

- `src/main.rs` only calls `xtask::main_entry()`.
- `src/lib.rs` defines the clap command line and dispatches each subcommand to its module: `dag`, `coverage`,
  `test_budget`, `verify`, `fixtures`, `probes`, `it`, `version`, `tools`, `ci_images`, `invariants`,
  `schema_snapshot`, `images`, `lint_deploy`, `asset_licences`. Each module exposes `pub fn run(..) ->
  anyhow::Result<()>` and keeps its unit tests next to the code.
- `src/crates.rs` is the crate table of spec 11 §6.2: every workspace crate with its kind, coverage gate,
  implementing milestone and `active` flag, plus `COVERAGE_EXEMPT_FILES`. `dag` checks it against the members and
  spec 00 §2's kinds, `coverage` gates by it, and each milestone sets its crates `active = true` when it closes.
- `src/root.rs` finds the repository root that every other module resolves its paths against. It uses the
  `CARGO_MANIFEST_DIR` that `cargo run` (and so `cargo xtask`) sets when xtask starts, if that names an `xtask`
  directory with a `Cargo.toml` inside a directory with a `Cargo.toml`. Otherwise it falls back to the path xtask
  was compiled from. The runtime value matters because cargo can reuse a binary built in another copy of the
  workspace, for example a worktree that shares `CARGO_TARGET_DIR`, or the copy that `verify --full` plants a
  violation in. The compile-time path then names the wrong tree.
- `src/output.rs` is the only place that prints (the workspace denies `print_stdout` and `print_stderr` elsewhere).
- `testdata/` holds the recorded `cargo metadata`/`cargo tree` output and synthetic graphs of the `dag` tests, and
  `testdata/disallowed/`, a crate outside the workspace that calls seven disallowed methods. The slow-tier test
  `tests::slow::clippy_rejects_the_disallowed_methods_fixture` runs `cargo clippy` on it with the repository's
  `clippy.toml` and expects one `disallowed_methods` error per call.

- `src/probes/`: `registry`, `markers` and `deps` (`probes list`); `server` (the probe MCP server; the only code that
  uses rmcp and axum, spec 00 row 33); `recipes` (the vendor command lines of spec 05), `guard` (path checks), `canary`,
  `quota` and `run` (the runner: process spawning, signals, captures, self-test); `checks` (one evaluator and one run plan per probe).

Unit tests run with the fast tier: `cargo nextest run -p xtask --lib`; the slow ones with
`cargo nextest run -p xtask --lib --profile slow`.
