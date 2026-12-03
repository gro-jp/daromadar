# Contributing to daromadar

Thank you for your interest in daromadar. This guide explains how to help, how to set up a development machine, how
the code is built and tested, and how a change gets from your branch into `main`.

## Status

daromadar is **pre-alpha**. The specification suite (`specs/00` to `specs/16`) is complete and reviewed. Milestone M0
(workspace scaffold and quality gates) is in the tree: the Cargo workspace with all 32 crates plus `xtask`,
`daromadar-types` implemented and tested, the `cargo xtask` tooling and the GitHub workflows. Every other crate is
still an empty skeleton. Next come M1 (the `zaamin` durable engine) and M2 (the first end-to-end slice). **There is
nothing to use yet:** the `daromadar` and `tijori` programs only answer `--version`.

The `cargo` and `cargo xtask` commands in this guide work today unless they are labelled with a later milestone.
A few `cargo xtask` subcommands exist already but are stubs that print `not yet implemented (milestone <Mn>)` and
exit 0 until their milestone; [`xtask/README.md`](xtask/README.md) lists which.

### Where the specs came from

The first draft of the specs came out of a design chat with another AI model. That draft was then:

1. fact-checked against primary sources ([`docs/review/research/`](docs/review/research/)),
2. reviewed by two independent AI reviewers ([`docs/review/consult/`](docs/review/consult/)),
3. rewritten, with every change and owner decision recorded in
   [`docs/review/REVIEW-2026-11-29.md`](docs/review/REVIEW-2026-11-29.md).

If a spec statement looks odd, the review record usually says why it is there. The owner decisions D1 to D11 (scope,
names, accepted risks) are in §3 of that file. Please do not reopen them in a pull request. If you think one is
wrong, open an issue that explains why.

## Ways to help now

The scaffold (M0) exists, so besides spec reviews, fact checks and documentation fixes you can now pick up a
milestone task. Open issues are at <https://github.com/gro-jp/daromadar/issues>. To ask a question, open an issue
with the label `question`. Before you start on a milestone, search the issues for its tracking issue and comment
there, so that nobody builds the same thing twice.

| What | How |
|---|---|
| Review the specs | Read a spec against the ones it depends on. Report contradictions, gaps, unclear wording and claims without a source. Open an issue that names the file and section (for example "spec 07 §9.5"). Small wording fixes can go straight to a pull request. |
| Check facts | Specs cite research findings as `[research: <track> <id>]`. If a vendor document, a crate version or a licence has changed since, say so and link the primary source. |
| Run probes (from step P) | Facts nobody could verify from documentation are marked `**Probe:**` in the specs. Step P checks them against the real vendor CLIs (see [Probes](#probes)). Probes use your own subscription quota and logins, so this is strictly opt-in. |
| Pick a milestone task (from M0) | [Spec 11 §3](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) lists each milestone's deliverables and exit tests. Comment on the matching issue, or open one, before you start, so two people do not build the same thing. |
| Test the setup notes | The platform notes below come from spec 10 and contain probe items (for example port forwarding through Colima). If a step fails on your machine, open an issue with your OS, architecture and the exact error. |

## Development setup

Start by forking <https://github.com/gro-jp/daromadar> on GitHub and cloning your fork (see
[Pull-request process](#pull-request-process), step 0). Then install the tools below.

You need:

| Tool | Why | Available from |
|---|---|---|
| Rust via `rustup` | `rust-toolchain.toml` pins the toolchain (1.100.1). The declared MSRV (minimum supported Rust version) is 1.94. Edition 2024. | M0 |
| C compiler | `ring`, the single TLS crypto provider, compiles C and assembly ([spec 00 §13](specs/00-WORKSPACE-AND-CRATE-DAG.md)). The M0 workspace has no `ring` yet and builds without one; install it now anyway | M2 |
| `cargo-deny`, `cargo-llvm-cov`, `cargo-nextest` | licence and dependency checks, coverage, test runner (`cargo xtask install-tools`) | M0 |
| PostgreSQL 16 or later | integration tests of the `*-pg` adapters | M1 |
| A container runtime | sandbox, egress and browser tests (tests in `containers` modules) | M5 |

PostgreSQL and the container runtime are only needed for the integration tier. The fast tier needs neither.

### macOS (Intel and Apple silicon)

1. **Install the Xcode Command Line Tools** (they provide the C compiler):

   ```bash
   xcode-select --install
   ```

   If an old full Xcode is selected and builds fail, update Xcode or run `sudo xcode-select --reset`.

2. **Install Rust with rustup** (see <https://rustup.rs>):

   ```bash
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   ```

3. **Let the repository pick the toolchain.** From M0 on, `rust-toolchain.toml` selects the toolchain and lists the
   components `rustfmt`, `clippy` and `llvm-tools-preview`. Inside the repository, run:

   ```bash
   rustup toolchain install                               # the toolchain named in rust-toolchain.toml
   rustup component add clippy rustfmt llvm-tools-preview # no-op if already present
   rustup show                                            # confirm the active toolchain
   rustup toolchain install 1.94 --profile minimal        # for the MSRV check in `verify --full`
   ```

4. **Install the cargo tools** at the exact versions of [spec 00 §12](specs/00-WORKSPACE-AND-CRATE-DAG.md)
   (cargo-deny 0.22.2, cargo-llvm-cov 0.9.2, cargo-nextest 0.9.152), plus the 1.94 toolchain for the MSRV check:

   ```bash
   cargo xtask install-tools
   ```

   It runs `cargo install --locked <tool> --version <pinned>` for each tool and
   `rustup toolchain install 1.94 --profile minimal`, and skips anything already installed at the pinned version,
   so it is safe to run again. The first run compiles the three tools, which takes several minutes.

5. **Check that the workspace builds:**

   ```bash
   cargo build --workspace --all-targets --locked
   ./target/debug/daromadar --version     # daromadar 0.0.0
   ./target/debug/tijori --version        # tijori 0.0.0
   cargo xtask verify                     # the per-task verification loop (see below)
   ```

6. **Install PostgreSQL 16 or later** (needed from M1 for integration tests).

   - **Apple silicon:** `brew install postgresql@18`, then start it with `brew services start postgresql@18`.
   - **Intel:** Homebrew places Intel macOS 26 in Tier 3, its lowest support level. On this platform it has no
     prebuilt packages ("bottles") for `postgresql@18` or `postgresql@17`
     ([spec 10 §3.2](specs/10-OPS-AND-DEPLOYMENT.md)). Use one of these instead:
     - Postgres.app or the official macOS installer binaries (spec 10 route B; current Intel builds are a probe
       item), or
     - PostgreSQL in a container on Colima (spec 10 route A). The project's compose file arrives with milestone M7
       (`m7-ops`). Until then, run a test container yourself, for example:

       ```bash
       docker run -d --name daromadar-it-pg -e POSTGRES_PASSWORD=it \
         -p 127.0.0.1:5432:5432 postgres:18
       ```

       Spec 10 marks forwarding of loopback-published ports through Colima as a probe item. If it does not work for
       you, please open an issue.
   - Do not point tests at an older PostgreSQL that may already be installed (14 is end-of-life and below the
     minimum).
   - Whatever route you use, make sure PostgreSQL listens on loopback only (`listen_addresses = 'localhost'`).

7. **Install a container runtime** (needed from M5). On macOS the supported runtime is Colima.

   - **Apple silicon:** `brew install colima docker docker-compose`.
   - **Intel:** Homebrew has only an older (sonoma) bottle for Colima and none for Lima or Docker. Use the Colima
     and Lima release binaries from their GitHub releases, plus the static `docker` CLI and the compose plugin
     (spec 10 §3.2 lists the routes and versions).
   - Start the VM. Spec 10 gives this command; the flag names are a probe item:

     ```bash
     colima start --vm-type vz --cpu 4 --memory 8 --disk 60
     ```

   - The socket is `$HOME/.colima/default/docker.sock`.
   - On Apple silicon, Docker Desktop and OrbStack are accepted only as "bring your own" runtimes, under the
     conditions in spec 10 §3.3. They are not needed for development.

### Linux (x86_64, aarch64)

1. Install a C compiler (`gcc` or `clang`) and the usual build tools from your distribution.
2. Install Rust with rustup and the cargo tools, as in macOS steps 2 to 5.
3. **PostgreSQL 16 or later:** use the distribution package, or the PostgreSQL project's apt or yum repository if your
   distribution ships an older major. Check with `psql --version`. Set `listen_addresses = 'localhost'`
   ([spec 10 §3.4](specs/10-OPS-AND-DEPLOYMENT.md)).

   Examples for steps 1 and 3 (package names differ between distributions and releases; spec 10 lists them as a
   probe item):

   ```bash
   # Debian or Ubuntu
   sudo apt install build-essential postgresql

   # Fedora (the server package needs a one-time initdb before its first start)
   sudo dnf install gcc postgresql-server
   sudo postgresql-setup --initdb
   sudo systemctl start postgresql
   ```

4. **Container runtime:** Docker Engine 25.0.5 or later, or rootless Podman 5.8 or later with its user socket enabled.
   Docker 25.0.5 is the minimum because internal networks stop forwarding external DNS from that release.

### A database role for integration tests

`DAROMADAR_IT_PG_URL` must point to a role that can create databases. `cargo xtask it-setup` (roles from M0, test
databases from M1) creates the `daromadar_owner` and `daromadar_app` test roles. Some tests create roles, so on a
development machine the simplest choice is a local superuser that exists only for tests. Never use a database that
holds data you care about.

1. **Create the test role.** Run the command as a user that is already a PostgreSQL superuser:

   ```bash
   # Homebrew: your macOS user is the superuser of the Homebrew cluster
   psql -d postgres -c "CREATE ROLE daromadar_it LOGIN SUPERUSER PASSWORD 'it'"

   # Linux distribution package: the superuser is the `postgres` system user
   sudo -u postgres psql -c "CREATE ROLE daromadar_it LOGIN SUPERUSER PASSWORD 'it'"
   ```

2. **Point the tests at it:**

   ```bash
   export DAROMADAR_IT_PG_URL=postgres://daromadar_it:it@127.0.0.1:5432/postgres
   ```

The test container from macOS step 6 already has a superuser `postgres` with password `it`, so on that route you can
skip step 1 and use `postgres://postgres:it@127.0.0.1:5432/postgres` instead. CI uses the same container URL.

## Repository layout

The tree below is the layout of [spec 00 §1](specs/00-WORKSPACE-AND-CRATE-DAG.md). M0 created the workspace files,
`.github/`, `xtask/` and a skeleton for every crate. Entries marked "later" do not exist yet; where a milestone is
named, that milestone adds them.

```text
daromadar/
├── Cargo.toml, Cargo.lock      workspace manifest (explicit member list) and the committed lockfile
├── rust-toolchain.toml         pinned toolchain and components
├── clippy.toml, deny.toml      lint and licence/dependency rules
├── .config/nextest.toml        test tiers (text owned by spec 11 §5.2)
├── LICENSE-MIT, LICENSE-APACHE, THIRD-PARTY (later: m7-console)
├── .github/                    pull-request template and three workflows, all from M0 (spec 11 §8):
│                               workflows/ci.yml (checks on every pull request and push to `main`),
│                               workflows/nightly.yml (slow tier and full integration run, daily and on demand),
│                               workflows/release.yml (one release at a time, started by each push to `main`)
├── specs/                      00–16, the specification suite
├── docs/review/                review record, research and consultant answers
├── config/                     example configs copied by `daromadar init` (later)
├── deploy/                     infrastructure compose file and templates, spec 10 (later: m7-ops)
├── containers/                 relay, workspace and browser images, spec 06 (later: M5)
├── xtask/                      repository tooling (`cargo xtask …`); its README lists every subcommand
└── crates/
    ├── zaamin-core  zaamin-pg  zaamin-valkey
    ├── nuqta-core  nuqta-hnsw  nuqta-embed  nuqta-pg  nuqta-redb  nuqta-qdrant
    ├── silsila-core  silsila-pg  silsila-redb
    ├── tijori-core  tijori-pg  tijori-redb  tijori-cli
    └── daromadar-*             types, audit, otel, policy, memory, egress, sandbox, relay, tools,
                                mcp, providers, runtime, store-pg, console, daemon, cli
```

That is 32 crates under `crates/` plus `xtask`. The four engines (`zaamin`, `nuqta`, `silsila`, `tijori`) are
standalone: they never depend on each other or on `daromadar-*`. Each engine has a `*-core` crate with no network,
database, process or filesystem I/O, and thin adapter crates (`*-pg`, `*-redb`, …) that implement its traits.
[Spec 00 §2](specs/00-WORKSPACE-AND-CRATE-DAG.md) lists every crate and the dependencies it is allowed to have.

Inside each crate:

```text
crates/<crate>/
├── Cargo.toml
├── src/lib.rs | src/main.rs   #![forbid(unsafe_code)] right after the module docs
├── src/system/ | system.rs    the only place allowed to touch the clock, OS randomness, env or processes
├── migrations/NNNN_<name>.sql PostgreSQL adapters only; each adapter owns its own schema
├── testdata/                  fixtures; testdata/probes/ holds scrubbed probe captures
└── tests/
    ├── integration/main.rs    the crate's single integration test target (cargo names it `integration`);
    │                          its submodules are files beside it (`mod pg;` → tests/integration/pg.rs)
    └── support/mod.rs         the shared harness, declared in main.rs with
                               `#[cfg(test)] #[path = "../support/mod.rs"] mod support;`
```

There is no `tests/integration.rs`: a root file of that name cannot hold `mod pg;` submodules under
`tests/integration/` (rustc error E0583). [Spec 11 §5.1](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) has the full rules.

## Building and testing

All commands in this section are available from M0 unless marked otherwise.

### Test tiers

| Tier | Command | What runs | Not allowed | Budget |
|---|---|---|---|---|
| Fast | `cargo nextest run --workspace --lib` | unit tests, in-memory contract tests, bounded property tests, golden-transcript parsers, fast red-team rows | network, database servers or files, containers, model downloads, real sleeps, reading `$HOME` | 5 s warm in total on the reference dev machine; 100 ms per test |
| Slow | `cargo nextest run --workspace --lib --profile slow` | recall matrices, large property tests, real Argon2id parameters, crash fuzzing | network, databases, containers | none per test; run nightly (`nightly.yml`) and by `cargo xtask verify --full` |
| Integration | `cargo nextest run --workspace --all-features --profile integration --test integration` | each crate's `tests/integration/main.rs` (target `integration`, submodules beside it, harness in `tests/support/mod.rs`) against real PostgreSQL, redb files, Qdrant, Valkey, ClickHouse, the collector, the container runtime and model files | — | 60 s per test |

Placement rules ([spec 11 §5.1](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)):

- A slow test lives in a module named `slow` inside the crate's `#[cfg(test)]` tree. Never use `#[ignore]`.
- Integration submodules are named per backend (`pg`, `redb`, `qdrant`, `valkey`, `clickhouse`). Tests that need
  the container runtime go in a `containers` module. Tests that drive a real vendor CLI or a paid API go in a `live`
  module.
- Security tests from the [spec 14](specs/14-THREAT-MODEL.md) catalogue live in a `redteam` module, and their names
  start with the lowercase id, for example `sec_apr_03_…`.
- Proptest regression files are committed.

The budgets are targets on the reference dev machine (an Intel Mac), not guarantees. A test over budget moves to a
`slow` module or gets faster; there is no allowlist.

### The verification loop

Run this before every push. `cargo xtask verify` runs the same list, in this order, and stops at the first failure:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo deny check
cargo xtask asset-licences     # a stub until vendored assets exist (m7-console)
cargo xtask dag                # crate dependency rules R1–R12 of spec 00 §3
cargo xtask lint-deploy        # a stub until deploy/compose.yaml exists (m7-ops)
cargo xtask invariants         # spec 14 ids vs red-team tests; a stub before M2
cargo nextest run --workspace --lib --locked
cargo xtask test-budget        # every fast test within 100 ms (slow ones re-run alone), the whole tier within 5 s
cargo xtask coverage fast      # per-crate 95 % line gate (Fast95); runs the llvm-cov commands itself
```

The last step cleans the coverage build and rebuilds the workspace with instrumentation, so the first `verify` of
a session takes a few minutes; the steps before it take well under a minute on a warm build. `verify` prints a
summary table with each step's result and time. `cargo xtask verify --ci` runs what the CI `lint`, `test` and
`coverage` jobs run (the list above with CI's per-test budget of 300 ms, plus the doctests and the MSRV check), for
reproducing a CI failure locally.

`cargo xtask verify --full` adds doctests, the slow tier, the MSRV check (`cargo +1.94 check …`), a planted-violation
check of the DAG tooling (it copies the workspace to a temporary directory, adds a forbidden dependency and expects
`cargo xtask dag` and `cargo deny` to fail), `cargo xtask it-setup`, the integration tier with merged coverage, and
the fixture, probe, CI-image and schema checks ([spec 11 §7.2](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)).
Settings for the integration services can live in `.config/it.env` (see below). It is required on the dev machine
before every pull request that changes code is merged, including after CI exists, because CI cannot run the Intel
Mac build or the live tests (spec 11 G1). From M2 on, `cargo xtask verify --release` also checks that shipped
binaries contain no test or dev features.

### Coverage

Every crate that runs without external services must reach **at least 95 % line coverage from the fast tier
alone** (gate `Fast95`). Adapters and binaries are measured in a merged fast + integration run and may never drop
below their recorded floor (gate `Ratchet`). The gates are per crate, so one well-covered crate cannot hide another.
`system` modules are excluded from the fast gate and measured in the merged run.

`cargo xtask coverage fast` runs these four steps; the last one alone, with `--input`, only evaluates an existing
report:

```bash
cargo llvm-cov clean --workspace
cargo llvm-cov nextest --workspace --lib --no-report
cargo llvm-cov report --lcov --output-path target/coverage/fast.lcov
cargo xtask coverage fast --input target/coverage/fast.lcov
```

It prints one row per crate. Skeleton crates are reported as "not gated until its milestone"; a milestone switches
its crates on in `xtask/src/crates.rs` when it closes. The merged commands and the ratchet rules are in
[spec 11 §6](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md).

### Running integration tests

Integration tests skip themselves unless their service variable is set. A skipped test prints
`SKIP <service>: <VAR> unset` and passes. The common variables:

| Variable | Needed by | Example value |
|---|---|---|
| `DAROMADAR_IT_PG_URL` | every `*-pg` adapter, `daromadar-store-pg`, daemon and CLI tests | `postgres://daromadar_it:it@127.0.0.1:5432/postgres` (see [A database role for integration tests](#a-database-role-for-integration-tests)) |
| `DAROMADAR_IT_DOCKER_HOST` | every test in a `containers` module | `unix://$HOME/.colima/default/docker.sock` |
| `DAROMADAR_IT_CLICKHOUSE_URL` | `daromadar-otel`, daemon tests | `http://127.0.0.1:8123` |
| `DAROMADAR_IT_QDRANT_URL`, `DAROMADAR_IT_VALKEY_URL` | `nuqta-qdrant`, `zaamin-valkey` | service URL |
| `DAROMADAR_IT_MODELS_DIR` | `nuqta-embed` real-model tests | a directory for the pinned embedding models (about 300 MB); `cargo xtask it-setup` fills it |
| `DAROMADAR_IT_REQUIRED` | all | `1` turns a skip into a failure |
| `DAROMADAR_IT_KEEP` | debugging | `1` keeps test databases and containers |

[Spec 11 §5.3](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) is the single, complete list. A test that needs a new
variable adds a row there first. redb tests need no variable; they always run, in a temporary directory.

```bash
export DAROMADAR_IT_PG_URL=postgres://daromadar_it:it@127.0.0.1:5432/postgres
cargo xtask it-setup                                          # creates the test roles (idempotent; needs psql)
                                                              # and, with DAROMADAR_IT_MODELS_DIR set, the model cache (needs curl)
cargo nextest run --workspace --all-features --profile integration --test integration     # from M1
cargo nextest run -p zaamin-pg --all-features --profile integration --test integration    # one crate (from M1)
cargo xtask it-clean                                          # drops leftover test databases
```

Without `DAROMADAR_IT_PG_URL`, `it-setup` skips the PostgreSQL step with a notice. With `DAROMADAR_IT_MODELS_DIR`
set, it downloads every file of nuqta-embed's pinned models (bge-small-en-v1.5, potion-retrieval-32M, blink-8M) from
Hugging Face with `curl`, checks each file's size and SHA-256 against the pin in `crates/nuqta-embed/src/manifest.rs`,
and keeps only files that match. A second run downloads nothing. The tests themselves never download: a set models
directory that lacks a pinned file, or holds one that fails its pin, fails the real-model tests.

You can keep these values in `.config/it.env`, which is git-ignored and loaded by `cargo xtask verify --full`. If a
variable is set but its service is unreachable, the test fails: a configured service that is down is an error.

The engines are published standalone, so their tests first look for `<ENGINE>_IT_<SERVICE>_URL` (for example
`ZAAMIN_IT_PG_URL`) and then fall back to the `DAROMADAR_IT_*` name.

**Live tests** drive the real `claude`, `codex` or `agy` CLIs, or a paid API. They run only for the providers listed
in `DAROMADAR_IT_LIVE_PROVIDERS` (for example `claude` or `api:ollama`), never in CI, and they spend your own
subscription quota or API credit. A CLI provider also needs its profile logged in under `DAROMADAR_IT_DATA_DIR`
(default: the platform data directory). Select them explicitly with the live gate from
[spec 11 §5.2](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md):

```bash
DAROMADAR_IT_LIVE_PROVIDERS=claude \
  cargo nextest run --workspace --all-features --profile integration --test integration \
  --ignore-default-filter -E 'test(/(^|::)live::/)' --no-tests=fail
```

Both extra flags are needed. The `integration` profile's `default-filter` excludes `::live::` tests, and nextest
intersects it with `-E`, so without `--ignore-default-filter` the command selects nothing; without `--no-tests=fail`
it then exits 0 and looks like a pass.

### Probes

A probe checks one `**Probe:**` fact against the installed vendor CLIs and saves the scrubbed wire transcript as a
test fixture. `cargo xtask probes list` prints the registry (`xtask/probes.toml`) and the milestones that pending
probes block; `cargo xtask probes list --check` checks that every marker in the specs is mapped. Probes are run with
`cargo xtask probes run` (groups C and M; the other groups follow before M6).
[Running the live probes](docs/developer-guide/running-live-probes.md) describes every step, starting with
`cargo xtask probes run C --dry-run`, which spends nothing. The rules:

- You log the dedicated profile in yourself, through the vendor's own login flow. Tooling never reads, copies or
  prints vendor credentials.
- Every model turn counts against a cap (40 per milestone by default). Only you can raise it, explicitly, on the
  command line.
- Raw captures stay under `target/probes/raw/`. Only output of `cargo xtask fixtures scrub` is committed.
  `cargo xtask fixtures check` rejects home paths, e-mail addresses, tokens and real ids. It also rejects every
  hidden file under `testdata/probes/` and `testdata/golden/`: vendor profile files such as `.claude.json` or
  `.codex/auth.json` are dotfiles and hold OAuth tokens, so never copy one into the tree.
- Using a subscription CLI through tooling carries vendor-terms risk. [Spec 14 §9](specs/14-THREAT-MODEL.md) records
  the vendors' text. Read it before you run probes on your own account.

## Code rules in short

The specs are the full rules. These are the ones that most often trip up a change:

| Rule | Detail | Where |
|---|---|---|
| Licence | Every crate is `MIT OR Apache-2.0`. Dependencies must pass `deny.toml`. GPL, LGPL, AGPL, BUSL and SSPL are never allowed. MPL-2.0 only as a named per-crate exception with a reason. | [spec 00 §6](specs/00-WORKSPACE-AND-CRATE-DAG.md) |
| Crate graph | Only the dependency edges listed in spec 00 §2 are allowed, and `cargo xtask dag` enforces them. Engines never depend on another engine or on `daromadar-*`. Core crates stay free of I/O. Adding an edge means changing spec 00 in the same pull request. | [spec 00 §2–§3](specs/00-WORKSPACE-AND-CRATE-DAG.md) |
| No unsafe | `#![forbid(unsafe_code)]` in every crate root. | spec 00 §3 (R10) |
| Determinism | No direct calls to the system clock, `Uuid::new_v4`, OS randomness, environment variables, process spawning or blocking sleeps. Inject `Clock`, `IdGen`, `Entropy` or the process spawner instead. Only `system` modules may call the real thing, with `#[allow(clippy::disallowed_methods)]` and a `// SYSTEM:` comment. | [spec 00 §5, §11](specs/00-WORKSPACE-AND-CRATE-DAG.md) |
| Errors | One `thiserror` enum per crate, `#[non_exhaustive]`. Messages never contain secret material, prompt text or tool output. Secrets are named only by their `vault://` handle. No `unwrap` or `expect` outside tests. | [spec 00 §11.3](specs/00-WORKSPACE-AND-CRATE-DAG.md) |
| Versions | Dependency and tool versions appear only in the verified-lines table of spec 00 §12 and in the workspace manifest that follows it. Crates use `workspace = true` dependencies. The project's own version is `0.0.0` in the repository (`[workspace.package] version`; crates take `version.workspace = true`; internal path dependencies carry `version = "0.0.0"`). Never edit it by hand: the release job rewrites it at build time with `cargo xtask set-version <v>` (see [Releases](#releases)). | [spec 00 §12](specs/00-WORKSPACE-AND-CRATE-DAG.md), [spec 11 §8](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) |
| No invented facts | Do not state vendor behaviour, version numbers, limits or performance figures without a source. Timing numbers are budgets or benchmark targets on a named machine, never guarantees. | [spec 11 §1](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) (G6) |
| Probe items | A fact you cannot verify from documentation is marked `**Probe:**` and gets an entry in `xtask/probes.toml`. Code must not depend on a probe that is still `pending`. A refuted or changed result updates the owning spec first. | [spec 11 §3.2](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) |
| Specs win | If your change departs from a spec, change the spec in the same pull request and add an entry under its "Decisions taken" heading. If two specs disagree, do not pick one silently: open an issue. | [spec 11 §11](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) |

Coding agents working in this repository follow [`CLAUDE.md`](CLAUDE.md) and the agent workflow in spec 11 §11. If
you use an AI assistant, you are still responsible for every line you submit.

## Documentation rule

Documentation is part of the change, not a follow-up. A pull request that changes behaviour also updates:

- the spec that owns the behaviour, if the behaviour is specified there;
- the user-facing docs and `README.md`, if users or operators see the change;
- the crate's `README.md`, with examples that actually compile and run. Doctests are the usual way to keep them
  honest.

Commands for features that do not exist yet are labelled "planned (available from milestone Mx)".

## Pull-request process

The canonical repository is <https://github.com/gro-jp/daromadar>, default branch `main` (owner decision D10,
[spec 11 G1 and §4](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Every change, from maintainers too, goes through a
pull request that is reviewed before it is merged. A repository ruleset ("main: pull requests only") blocks direct
pushes, force pushes and deletion of `main`, and the repository allows squash merges only. The same ruleset
requires the six CI checks (`lint`, `test (ubuntu-24.04)`, `test (macos-26)`, `coverage`,
`integration (PostgreSQL 16)` and `integration (PostgreSQL 18)`) to pass, and the branch must be up to date with
`main`: if `main` moved after you opened the pull request, rebase on it and push again before it can be merged.
A second ruleset ("release tags: never deleted or moved") protects the version tags `v*`, so a published version
always points at the commit it was built from. Never force-push any shared branch either.

0. **Fork and clone** (once). Fork <https://github.com/gro-jp/daromadar> on GitHub, then:

   ```bash
   git clone https://github.com/<your-account>/daromadar.git
   cd daromadar
   git remote add upstream https://github.com/gro-jp/daromadar.git
   ```

   Maintainers may push branches (never `main`) to the main repository directly and skip the fork.
1. **Open or find an issue** for anything larger than a small fix, so the approach can be agreed first.
2. **Create a branch** from an up-to-date `main`. With a fork:

   ```bash
   git fetch upstream
   git switch -c <branch> upstream/main
   ```

   Branch names:
   - milestone work uses the branch name from spec 11 §3, for example `m1-zaamin` or `m4-policy`. Parallel milestone
     work may use one git worktree per branch (spec 11 §4), but each worktree branch still lands through its own pull
     request;
   - other work uses `<kind>/<short-topic>`, with kind one of `fix`, `docs`, `spec` or `tooling` and a kebab-case
     topic, for example `docs/linux-setup`.
3. **Keep it small.** One deliverable per pull request, small enough to review in one sitting. A branch edits only
   its own crates, their `testdata/` and their tests. Shared files (the root `Cargo.toml`, `deny.toml`,
   `.config/nextest.toml`, the files in `xtask/` that list crates, probes or red-team rows) take additive,
   one-line-per-entry, alphabetically sorted changes only.
4. **Run the verification loop** (`cargo xtask verify`) and fix every failure, then push the branch. Never skip or
   weaken an exit test. Changing one requires a spec change recorded under "Decisions taken".
5. **Open the pull request.** The template has a checklist; fill in every line, or say why it does not apply. Link
   the spec sections the change implements.
6. **Review.** Every pull request is reviewed before merge: a maintainer reviews a contributor's pull request, and a
   maintainer's own pull request is self-reviewed (read the full diff, for example `git diff main...HEAD`; for code,
   also run an AI code review at a normal effort level). The ruleset itself requires no approvals, so this step is a
   rule of the project, not a button. Answer every comment, either with a change or with a reason, and fix what the
   review finds.
7. **Wait for CI to be green** (from M0, when CI exists). Before a pull request that changes code is merged, a
   maintainer also runs `cargo xtask verify --full` locally, because CI cannot run the Intel Mac build or the live
   tests (spec 11 G1).
8. **Rebase on `main`** (`git fetch upstream && git rebase upstream/main` with a fork) if `main` moved, so `main`
   stays green. Merge order is the pull-request order. Where a particular order is required (for example an engine
   core before its adapters), spec 11 §4 (W4) lists it.
9. **Squash merge.** The pull request title becomes the commit subject on `main` and the pull request body becomes
   the commit message.
10. **Delete the branch.** GitHub deletes the head branch automatically on merge; delete your local branch too
    (`git switch main && git branch -D <branch>`; `-D` because a squash merge leaves the branch's own commits
    unmerged).

From milestone M0 on, CI ([spec 11 §8](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md), `.github/workflows/ci.yml`) runs on
every pull request and every push to `main`: lint (`fmt`, `clippy`, `cargo deny check`, `cargo xtask dag`, `cargo
xtask asset-licences`, `lint-deploy`, `invariants`, and the MSRV check with Rust 1.94), the fast tier with its time
budget and the doctests on Linux x86_64 and macOS arm64, and the per-crate coverage gate on Linux. The integration job
runs on Linux against PostgreSQL 16 and 18 service containers; until M1 adds the first integration target it has
nothing to run and passes. A separate workflow, `.github/workflows/nightly.yml`, runs daily and on manual dispatch:
the slow tier on Linux and macOS, and a full integration run with a fresh advisory database. `ci.yml` has no schedule.
GitHub offers no free Intel macOS runners, so the Intel Mac is verified locally with `cargo xtask verify --full`. Live
tests never run in CI.

### Releases

Every push to `main` (that is, every merged pull request) starts `.github/workflows/release.yml`, which builds and
releases automatically ([spec 11 §8.2](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md); owner decision D11):

- **Version sequence.** Versions count up one step per release, starting at v0.0.1: v0.0.1, v0.0.2, … v0.0.99, then
  v0.1.0, and so on; v0.99.99 is followed by v1.0.0. Each part rolls over at 99. The release job finds the highest
  existing tag of the form `vA.B.C` (each part 0 to 99) and adds one to the last part; with no such tag it starts at
  v0.0.1. After v99.99.99 the sequence is exhausted and the job fails. The rule is `cargo xtask next-version`, which
  has unit tests for these cases.
- **One at a time.** Release runs share one concurrency group, so they never overlap and two releases never get the
  same number. GitHub keeps at most one running and one waiting run per group, and a newer waiting run replaces the
  older one. So when several pull requests merge in quick succession, a release can cover more than one merge: each
  release covers every merge since the previous version tag.
- **Re-runs.** The job checks for a GitHub Release, not only for a tag. A commit that already has a version tag and
  its GitHub Release is not released again. A commit whose tag was pushed but whose Release was never created (the
  last step failed) gets that missing Release on a re-run, under the same tag. Re-running the job is therefore safe.
- **No bump commits.** The repository version stays `0.0.0`. The job rewrites the version in its own checkout with
  `cargo xtask set-version <v>` before building, so `daromadar --version` and `tijori --version` report the release
  number (`CARGO_PKG_VERSION`). This holds from v0.0.1 on: even the M0 skeleton `main` of each CLI answers
  `--version` by printing that number and exiting 0. Nothing is pushed back to `main`.
- **Gates.** The job runs `cargo xtask verify --ci` before building (from M2 on, `cargo xtask verify --release` too).
- **Artifacts.** For each target (Linux and macOS, x86_64 and aarch64) a `daromadar-<version>-<target>.tar.gz` holds
  the binaries that exist at that milestone, `LICENSE-MIT`, `LICENSE-APACHE` and `README.md`. The binaries are
  `daromadar`, built from `daromadar-cli`, and `tijori`, built from `tijori-cli`. Each crate declares its binary
  name explicitly (`[[bin]] name = "daromadar"` or `name = "tijori"`, `path = "src/main.rs"`; spec 00 rows 32 and
  16), so the files are not named after the package. A `SHA256SUMS` file lists their checksums.
- **Tag and notes.** The job creates the annotated tag `v<version>` on the merged commit and a GitHub Release of the
  same name. The release notes are the title and body of every pull request merged since the previous version tag
  (the pull requests associated with the commits in `git log <previous-tag>..<commit>`), plus the list of artifacts
  and checksums, so write the pull request description for readers of the release.
- **Normal releases.** Releases are not marked as pre-releases. The README states that the project is pre-alpha.
- **First release.** v0.0.1 is the merge of the M0 scaffold pull request, the first buildable workspace. The
  specs-only commits before it are not released.
- **crates.io.** Publishing crates is not part of this workflow yet. It comes later as a separate job, gated on a
  `CARGO_REGISTRY_TOKEN` secret the owner provides and an explicit per-crate allowlist, once crates work.

## Commit messages

Because pull requests are squash-merged, the pull request title and description become the commit on `main`, and
also part of the notes of the release that includes the merge. Write them with that in mind.

```text
<area>: <imperative summary, at most 72 characters>

Why the change is needed and what it does, wrapped at 72 columns.
Spec sections: spec 01 §5.5, spec 11 §3.3.
Fixes #<issue>
```

- `<area>` is a crate name (`zaamin-core`), or `specs`, `docs`, `xtask` or `ci`.
- A milestone closes with the pull request that completes its exit criteria; that pull request's title (and so its
  commit subject) uses `M<n>: <summary>` (spec 11 §4, §7.3).
- Use the imperative mood: "add lease fencing", not "added lease fencing". No trailing period.
- No secrets, tokens, personal data or local machine paths in messages.

## Licensing of contributions

daromadar is dual-licensed under the MIT licence ([`LICENSE-MIT`](LICENSE-MIT)) and the Apache License, Version 2.0
([`LICENSE-APACHE`](LICENSE-APACHE)). Contributions are accepted under the same terms ("inbound = outbound"),
following the Rust project's convention:

> Licensed under either of
>
> - Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
> - MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)
>
> at your option.
>
> Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you,
> as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

Only submit work you have the right to license this way. Vendored non-Rust files (such as the htmx front-end
assets) keep their own licences and are listed in the `THIRD-PARTY` notice.

## Security issues

Please do not report vulnerabilities in public issues. See [`SECURITY.md`](SECURITY.md).

## Code of conduct

Be respectful and constructive with everyone in this project. Maintainers may edit or remove comments, commits,
issues and other contributions that do not meet this standard.
