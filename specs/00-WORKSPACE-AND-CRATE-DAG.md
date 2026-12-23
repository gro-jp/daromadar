# 00 — Workspace and Crate DAG

This spec fixes the shape of the repository: the directory tree, the 33 workspace crates and what each may depend on,
the rules that keep the four engines (`zaamin`, `nuqta`, `silsila`, `tijori`) independent of each other and of
`daromadar-*`, and the tooling that enforces those rules mechanically (`cargo xtask dag`, `cargo-deny`, clippy). It
also owns the root `Cargo.toml`, `clippy.toml`, `deny.toml`, `rust-toolchain.toml`, the `canon` binary encoding used
for hashing, the shared vocabulary in `daromadar-types` (§15: `TaintSet` bits, the dispatch traits, the usage type,
the blocked-address table, the control-row MAC port, the turn-attempt reference), the cross-cutting conventions (time, ids, errors, async, directories, ports) and the
table of verified dependency lines. Spec 11 owns `.config/nextest.toml`, the `.github/workflows/` text, the coverage commands and the milestone
order. Versions appear only in §12; every manifest in this spec says `version = "<pin at scaffold>"`.

## 1. Repository tree

```text
daromadar/
├── Cargo.toml                  # workspace manifest (§4)
├── Cargo.lock                  # committed; every cargo command in `cargo xtask verify` and in CI uses --locked
├── rust-toolchain.toml         # §7
├── clippy.toml                 # §5
├── deny.toml                   # §6
├── .cargo/config.toml          # [alias] xtask = "run --package xtask --locked --"
├── .config/nextest.toml        # text owned by spec 11 §5.2 (§8)
├── .github/workflows/          # delivered in M0; text owned by spec 11 §8 (owner decisions D10, D11)
│   ├── ci.yml                  # pull_request + push to main: lint, fast tier, coverage, later integration
│   ├── nightly.yml             # schedule + workflow_dispatch: slow tier, integration-full with fresh advisories
│   ├── release.yml             # push to main: next version (§4.1), stamp, gates, per-package builds, tag + GitHub Release
│   └── scripts/                # release.yml's shell logic (version tags, notes range, publish state, "Latest" flag)
│                               # and its fake-gh tests, test.sh, run by ci.yml's lint job (spec 11 §8.2)
├── LICENSE-MIT
├── LICENSE-APACHE
├── THIRD-PARTY                 # notices for vendored non-Rust files (htmx 2.0.11 + SSE extension, 0BSD; spec 09 §4.4)
├── CLAUDE.md
├── README.md
├── specs/                      # 00–16 (this suite)
├── docs/
│   └── review/                 # REVIEW-2026-11-29.md, research/<track>.md
├── config/                     # example configs, copied by `daromadar init` (spec 09/10)
│   ├── daromadar.example.toml
│   ├── policy.balanced.toml
│   ├── policy.strict.toml
│   ├── routing.example.toml
│   └── skills/<name>/SKILL.md  # bundled example skills (spec 12)
├── deploy/                     # spec 10: embedded in the binary, written out by `daromadar infra render`
│   ├── compose.yaml            # infrastructure only: PostgreSQL, ClickHouse, collector, optional Qdrant/Valkey
│   └── …                       # otelcol/config.yaml, clickhouse/, valkey/ templates (spec 10 §4)
├── containers/                 # spec 06 owns the image contents
│   ├── relay/Dockerfile        # runs daromadar-relay
│   ├── workspace/Dockerfile
│   └── browser/{Dockerfile,seccomp.json}   # @playwright/mcp image
├── xtask/                      # cargo xtask subcommands (§9)
│   ├── Cargo.toml
│   ├── coverage-ratchet.toml   # spec 11 §6.3
│   ├── probes.toml             # spec 11 §3.2
│   ├── redteam.toml            # spec 11 §10.2 (red-team placement)
│   └── src/{main.rs,lib.rs,crates.rs,dag/,coverage.rs,fixtures.rs,invariants.rs,lint_deploy.rs,version.rs,models.rs,…}
└── crates/
    ├── zaamin-core/  zaamin-pg/  zaamin-valkey/
    ├── nuqta-core/  nuqta-hnsw/  nuqta-embed/  nuqta-pg/  nuqta-redb/  nuqta-qdrant/
    ├── silsila-core/  silsila-pg/  silsila-redb/
    ├── tijori-core/  tijori-pg/  tijori-redb/  tijori-cli/
    └── daromadar-types/  daromadar-audit/  daromadar-otel/  daromadar-policy/  daromadar-memory/
        daromadar-egress/  daromadar-sandbox/  daromadar-relay/  daromadar-tools/  daromadar-mcp/
        daromadar-providers/  daromadar-runtime/  daromadar-store-pg/  daromadar-console/
        daromadar-daemon/  daromadar-cli/
```

Per-crate layout (every crate):

```text
crates/<crate>/
├── Cargo.toml
├── src/lib.rs                   # every crate; first line after docs: #![forbid(unsafe_code)]
├── src/main.rs                  # binary crates only: thin, calls into src/lib.rs (§2 "binary"); also forbid(unsafe_code)
├── src/system/ | src/system.rs  # the ONLY place allowed to call disallowed methods (§5); optional
├── migrations/NNNN_<name>.sql   # pg adapters only; embedded with include_str!, own schema + <schema>._migrations
├── testdata/                    # fixtures; testdata/probes/ holds live-probe captures (brief §12)
├── tests/integration/main.rs    # integration tier target named `integration` (adapters, binaries); submodules beside it
└── tests/support/mod.rs         # shared harness, included via #[path = "../support/mod.rs"]
```

A crate root behaves as a `mod.rs` file whatever its name, so `mod pg;` in `tests/integration/main.rs` resolves to
`tests/integration/pg.rs` (a root named `tests/integration.rs` would look for `tests/pg.rs` and fail with E0583).
Cargo discovers `tests/integration/main.rs` as the test target `integration`, so `--test integration` selects it.
Submodule paths used by other specs (`tests/integration/<name>.rs`, `tests/integration/redteam/<area>.rs`,
`tests/support/canary.rs`) resolve under this layout.

There is no top-level `migrations/` directory: each PostgreSQL adapter owns and migrates only its own schema
(`zaamin`, `nuqta`, `silsila`, `tijori`, `daromadar`) with its own `<schema>._migrations` table (brief §3).

## 2. Crate map and allowed dependencies

Kinds: **core** = pure domain logic, no network/DB/process/filesystem I/O in the normal closure; **core-ish** = same
rule, but larger compute dependencies; **pure** = daromadar crate held to the core rule (see Decisions);
**lib** = daromadar runtime library that may do I/O; **adapter** = implements a core trait over one I/O crate;
**binary** = has `src/main.rs`. Every binary crate also has `src/lib.rs`, which holds all its logic and its
`#[cfg(test)]` unit and red-team tests, and `src/main.rs` only calls into it. Reason: the fast tier and coverage run
`--lib` only (spec 11 §5, §6.3), so tests in `main.rs` would never run. **root** = composition root (library).

"Allowed workspace deps" is exhaustive for `[dependencies]` and `[build-dependencies]`; `cargo xtask dag` rule R1
rejects any other workspace edge. `[dev-dependencies]` may add only the crate's own family (engines) or crates already
in its normal set plus `*-core` contract macros, and never an adapter outside its own family. The one named exception
(`DEV_EXCEPTIONS` in `xtask/src/dag/rules.rs`) is `daromadar-memory` → `nuqta-embed` with `default-features = false`,
for `HashEmbedder` in fast tests (spec 02 §2, spec 15). `daromadar-memory` also has an optional normal edge to
`nuqta-embed` (`default-features = false`), enabled only by its own feature `test-util`. That edge counts for R1 and is
allowed only from that feature (`TEST_FEATURE_EDGES` in `xtask/src/dag/rules.rs`); R8 keeps it out of shipped builds,
and with default features off `nuqta-embed` is I/O-free, so R2 holds. `daromadar-tools` and `daromadar-runtime` get
`MemoryService` fakes only through a dev edge `daromadar-memory = { workspace = true, features = ["test-util"] }`.
"Notable external crates" lists the crates the owning spec may
use; general-purpose crates (`serde`, `serde_json`, `thiserror`, `tracing`, `async-trait`, `futures`, `bytes`,
`uuid`) are allowed everywhere and not repeated.

| # | crate | kind | responsibility (one line) | allowed workspace deps | notable external crates |
|---|---|---|---|---|---|
| 1 | `zaamin-core` | core | durable-execution model, journal/promise/timer/lock/cron semantics, `JournalStore` + `WakeSignal` traits, `MemJournal`, contract macro + simulator (feature `testkit`), simulated clock | — | `tokio` (sync, time, rt, macros), `croner`, `jiff`, `sha2`; `uuid` (v7) and `getrandom` in the `system` module only (feature `system`: `SystemClock`, `UuidV7Gen`, `OsEntropy`, `TokioSleeper`; spec 01 §2) |
| 2 | `zaamin-pg` | adapter | `JournalStore` on PostgreSQL, `WakeSignal` via LISTEN/NOTIFY | `zaamin-core` | `sqlx`, `tokio` |
| 3 | `zaamin-valkey` | adapter | `WakeSignal` via Valkey pub/sub | `zaamin-core` | `redis`, `tokio` |
| 4 | `nuqta-core` | core | vector types, `VectorStore`, filter AST + evaluator, distance kernels, scalar quantizers, `ExactStore`, `PointLog` + `MemPointLog`, `Embedder` trait, contract macros (feature `testkit`) | — | `half`, `roaring`, `sha2`, `wide` (optional feature `simd-wide`, §12) |
| 5 | `nuqta-hnsw` | core-ish | own HNSW `HnswStore<L: PointLog>`, filter planner, tombstones, compaction, snapshots | `nuqta-core` | `roaring`, `half`, `sha2`, `tokio` (sync only; spec 02 §2) |
| 6 | `nuqta-embed` | core-ish | `Embedder` impls: `CandleBert` (feature `candle`), `StaticEmbedder` with nuqta's own Model2Vec inference and safetensors reader (feature `model2vec`), `HashEmbedder`; model fetch via injected `Fetcher` + SHA-256 pinning; default features empty | `nuqta-core` | `candle-core`, `candle-nn`, `candle-transformers` (feature `candle`), `tokenizers` (features `candle`, `model2vec`), `sha2`, `half` |
| 7 | `nuqta-pg` | adapter | `PointLog` on PostgreSQL | `nuqta-core` | `sqlx`, `sha2` (migration checksums, spec 02 §2) |
| 8 | `nuqta-redb` | adapter | `PointLog` on redb | `nuqta-core` | `redb` |
| 9 | `nuqta-qdrant` | adapter | `VectorStore` over Qdrant gRPC | `nuqta-core` | `qdrant-client`, `tokio` |
| 10 | `silsila-core` | core | bi-temporal fact model, `RwLock` index arena, temporal queries, predicate registry, forward-push PPR, `GraphStore` + `MemGraphStore`, contract macro (feature `testkit`) | — | `tokio` (sync); no graph crate (spec 03 D-03-1: no `petgraph`, no `arc-swap`) |
| 11 | `silsila-pg` | adapter | `GraphStore` on PostgreSQL | `silsila-core` | `sqlx` |
| 12 | `silsila-redb` | adapter | `GraphStore` on redb | `silsila-core` | `redb`, `tokio` (rt, for `spawn_blocking`; spec 03 §1) |
| 13 | `tijori-core` | core | key hierarchy + slots, envelope crypto, AAD encoding, secret heads, origin pins, typed sinks, TOTP, stream scrubber, `VaultStore` + `MemVaultStore`, `KeychainBackend` trait + `MemKeychain`, contract macro + test fixtures (feature `testkit`); default-off features `age` (age key slots, export/import, backup encryption helper), `fs` (`system::FileCheckpointStore`) and `reveal` (`Vault::reveal`, spec 04 §11.1; `tijori-cli` only, R8(d)), spec 04 §1 | — | `chacha20poly1305`, `argon2`, `hkdf`, `hmac`, `sha2`, `sha1`, `ed25519-dalek`, `zeroize`, `aho-corasick`, `arc-swap`, `url`, `tokio` (sync), `getrandom` (system module only), `age` (feature `age`); no `keyring` (spec 04) |
| 14 | `tijori-pg` | adapter | `VaultStore` on PostgreSQL | `tijori-core` | `sqlx` |
| 15 | `tijori-redb` | adapter | `VaultStore` on redb | `tijori-core` | `redb` |
| 16 | `tijori-cli` | binary | standalone `tijori` CLI over redb or pg; binary target `[[bin]] name = "tijori" path = "src/main.rs"` (`autobins = false`, §4; `CARGO_BIN_EXE_tijori`); `system::OsKeychain`; enables `tijori-core` features `age`, `fs` and `reveal` (the only crate allowed to enable `reveal`, R8(d)); logic (clap `Cli`, command handlers, `system` module) in `src/lib.rs`, `src/main.rs` thin | `tijori-core`, `tijori-redb`, `tijori-pg` | `clap`, `rpassword`, `keyring`, `rustls`, `tokio`, `toml` |
| 17 | `daromadar-types` | pure | ids (brief §4 list plus every further id newtype other specs name, e.g. `SandboxId`, `NotificationId`, `ScheduleId`, `ReservationId`), `TraceContext`, `Clock`/`IdGen`/`Entropy` (traits; the `system` module has `SystemClock`, `UuidV7Gen` and `env::ProcessEnv` but no `OsEntropy`, which needs `getrandom` and lives in `daromadar-daemon`'s `system` module, row 31, §11.2), `TrustLevel`, `TaintSet` (§15.1), `ToolClass`, `TriggerOrigin`, `ProviderId`, `canon` (§10), `ErrorKind`, `paths` (§11.6), `config` value parsers (spec 10), `dispatch` (§15.2), `usage` (§15.3), `netblocks` (§15.4), `control_mac` (§15.5: `ControlTable`, `MacStatus`, the one trait `ControlMacKey`), `RunAttemptRef` in `ids` (§15.6), `auth_mac` (§15.7: `AuthTable`, the three authentication-row digests of spec 13 §6.11, `auth_mac_input`) | — | `sha2`, `base64` (`hash_presented`), `tokio-util` (`CancellationToken` only: `CancelSignal`, `AttemptGate`), `zeroize` (`McpToken`) |
| 18 | `daromadar-audit` | pure | audit event model, hash chain, Ed25519 checkpoints, verifier, `AuditLog` + mem impl | `daromadar-types` | `sha2`, `ed25519-dalek` (Ed25519, spec 08 §1; same crate as tijori-core), `zeroize`, `hex`, `base64`, `parking_lot`; no `ring` |
| 19 | `daromadar-otel` | lib | tracing/OTLP setup, `Telemetry` trait, GenAI attribute constants, ClickHouse DDL, outbox exporter, analytics queries | `daromadar-types` | `opentelemetry`, `opentelemetry_sdk`, `opentelemetry-otlp`, `opentelemetry-appender-tracing`, `tracing-subscriber`, `tracing-opentelemetry`, `reqwest` |
| 20 | `daromadar-policy` | pure | Cedar schema + evaluator, presets → Cedar, obligations, grants, taint step-up, budgets; `GrantStore`, `BudgetStore`, `PolicyVersionStore` traits + mem impls; verifies control MACs through `Arc<dyn ControlMacKey>` (§15.5) | `daromadar-types` | `cedar-policy`, `arc-swap`, `sha2`, `toml`, `url`, `async-trait` (spec 07 §1; no `hmac`, no `tokio`) |
| 21 | `daromadar-memory` | pure | remember/recall/forget/timeline over graph + vector + lexical + notes; `LexicalIndex`, `NoteStore`, `IndexJobStore` (spec 15 §12.3) + mem impls (`MemIndexJobStore`, …); takes `Arc<dyn nuqta_core::Embedder>`; module `test_util` (feature `test-util`): `MemoryService::in_memory_for_tests(clock, ids)` over `MemGraphStore`, `ExactStore`, the mem `NoteStore`/`LexicalIndex`/`IndexJobStore`, `MemAuditLog` and `HashEmbedder` | `daromadar-types`, `daromadar-audit`, `silsila-core`, `nuqta-core`, and `nuqta-embed` (optional, `default-features = false`, enabled only by this crate's feature `test-util`; `TEST_FEATURE_EDGES`); dev exception: `nuqta-embed`, default features off | `jiff`, `sha2` |
| 22 | `daromadar-egress` | lib | forward proxy (HTTP + CONNECT), DNS + IP policy over `daromadar_types::netblocks`, per-container proxy credentials, `HttpClient` with vault header injection; ports `ConnectAuthorizer` (implemented in runtime `egress_auth`), `SecretHeaderProvider` (implemented here by `VaultHeaderProvider`, spec 06 §7.3) and `EgressSink` (implemented by `daromadar-daemon`, spec 06 §6.8) | `daromadar-types`, `tijori-core` | `hyper`, `hyper-util`, `http`, `reqwest`, `rustls`, `tokio` (net), `url` |
| 23 | `daromadar-sandbox` | lib | `SandboxDriver`, OCI driver, Seatbelt dev driver, container specs, hand-written Playwright-MCP stdio client bridge, `SandboxManager`, `SandboxLocks` (in-process FIFO lock map, module `locks`; not a trait, not zaamin locks), the ports `SandboxLifecycle` and `SandboxTrustStore` (spec 06 §12.1, §12.2), `MockSandboxDriver` (feature `mock`) | `daromadar-types`, `daromadar-egress`, `tijori-core` | `bollard`, `tokio` (process via system module; sync, time for `SandboxLocks`); no `rmcp`, no `globset` (spec 06 decisions 17, 21) |
| 24 | `daromadar-relay` | binary | fixed-destination TCP forwarder inside the relay container; logic in `src/lib.rs`, socket setup in its `system` module, `src/main.rs` thin | — | none (std only) |
| 25 | `daromadar-tools` | lib | tool catalog (schemas, annotations, `ToolClass`, Cedar action), `ToolRegistry` + `PermitMint` (spec 14 INV-05), handlers, result shaper; `ScheduleService`, `InteractionService`, `ArtifactStore` service traits; re-exports `daromadar_types::dispatch` and the tijori scrubber types the runtime needs (R6); `ToolCtx` and `ToolServices` gain their memory, egress, sandbox and vault fields, and the matching re-exports, with the milestone that builds each (spec 16 §7.3, §9) | `daromadar-types`, `daromadar-memory`, `daromadar-egress`, `daromadar-sandbox`, `tijori-core` | `image` (png, jpeg; spec 16 §6.5), `jiff`, `url`, `zeroize`, `tokio` (sync, time), `uuid` |
| 26 | `daromadar-mcp` | lib | MCP server on loopback Streamable HTTP; perimeter auth (`AuthCache` over an injected `Arc<dyn TurnCredentials>`), protocol eras, `McpAttemptWatch` (implements `AttemptRevocations`: drops cache entries and cancels in-flight calls with `TokenRevoked`), in-flight call registry, maps calls to `Arc<dyn ToolDispatcher>`; serves `tools/list` from a `Vec<ToolDescriptor>` handed over by the daemon | `daromadar-types` | `rmcp` (server), `axum`, `tower`, `tokio` (net), `tokio-util`, `subtle`, `sha2`, `base64`, `zeroize` |
| 27 | `daromadar-providers` | lib | `ProviderHarness`, Claude/Codex/Antigravity CLI adapters, raw-API adapters over an injected `ModelHttpClient`, router, quotas; `ProviderStateStore` trait | `daromadar-types` | `tokio` (process, via system module; rt, io-util, time, sync, macros; io-std and signal only under feature `scripted-cli`), `futures`, `rustix` (process), `sha2`, `url`, `toml` |
| 28 | `daromadar-runtime` | lib | `agent_run` workflows, turns, call ledger, approvals, context assembly, transcript, skills, tribunal, schedules, `ControlStore` + mem impl; implements `ToolDispatcher` (the brief §6.1 pipeline), `TurnCredentials` (per-attempt token lookup over `ControlStore`, spec 16 §4.2), `ConnectAuthorizer` (module `egress_auth`; also the `http_request` connect check, spec 06 decision 27), `ScheduleService`, `InteractionService`; defines the `RunLifecycle` port (spec 12 §17.3, implemented by the daemon over `SandboxManager`); calls `AttemptRevocations` when an attempt's gate closes and after every attempt-ending or run-cancelling commit; the `CrashPoints` seam (§3.4) | `daromadar-types`, `daromadar-audit`, `daromadar-otel`, `daromadar-policy`, `daromadar-memory`, `daromadar-tools`, `daromadar-providers`, `daromadar-egress`, `zaamin-core` (never `daromadar-sandbox` or `tijori-core`: R6) | `tokio` (rt, sync, time, macros; spec 12 §1), `toml`, `sha2`, `base64` |
| 29 | `daromadar-store-pg` | adapter | PostgreSQL `ControlStore`, `AuditLog`, `NoteStore`, `LexicalIndex`, `IndexJobStore`, `GrantStore`, `BudgetStore`, `PolicyVersionStore`, `ProviderStateStore`, telemetry outbox; `daromadar` schema migrations | `daromadar-types`, `daromadar-runtime`, `daromadar-audit`, `daromadar-memory`, `daromadar-otel`, `daromadar-policy`, `daromadar-providers` | `sqlx`, `tokio` (time: the outer migration lock's poll, spec 13 §3.3) |
| 30 | `daromadar-console` | lib | Axum + Maud + HTMX 2 + SSE console and `/api/v1`; its own service traits (spec 09 §6, implemented by `daromadar-daemon`); `wire` module (DTOs + SSE decoder) shared with the CLI; fakes in module `test_util` under feature `test-util` (spec 09 §1) | `daromadar-types` | `axum`, `maud` (`axum` feature), `tower`, `tower-http`, `tokio` (net, sync, time), `sha2`, `base64`, `zeroize` |
| 31 | `daromadar-daemon` | root | composition root for `daromadar serve`: config, wiring (the only `ToolRegistry::new` call, R12), self-tests, supervision, signals; `system::OsKeychain`; `system::OsEntropy` (the production `daromadar_types::Entropy`, §11.2); `system` sets `RLIMIT_CORE` to 0 at `serve` start (spec 10 §7); egress → `ModelHttpClient` adapter (calls `HttpClient::execute_streaming` with `EgressPurpose::Provider`, building spec 06's `RunHolder` from `ModelHttpRequest.run: Option<RunAttemptRef>`, §15.6); implements `EgressSink` (over `OutboxWriter` + `AuditLog`, spec 06 §6.8) and `ControlMacKey` (HMAC-SHA256 under tijori `derive_subkey("daromadar.control-mac/v1")`, §15.5); `RunLifecycle` over `SandboxManager`'s `SandboxLifecycle`; `SandboxTrustStore` over spec 13's `VolumeTrustStore` and `RunStore` (spec 06 §12.2; mapping and tests moved from spec 12 §17.4); `offline` module for the CLI's offline commands; enables `tijori-core/fs`; default-off feature `age` = `["tijori-core/age"]` (backup/restore encryption, resolution B10); never `tijori-core/reveal` (R8(d)) | every crate except `daromadar-cli`, `daromadar-relay`, `tijori-cli`, `xtask` | `tokio` (full), `rustls`, `keyring`, `toml`, `rustix` (`process`; `setrlimit`), `hmac`, `sha2` (control MAC), `getrandom` (`system::OsEntropy` only) |
| 32 | `daromadar-cli` | binary | the `daromadar` binary (clap): binary target `[[bin]] name = "daromadar" path = "src/main.rs"` (`autobins = false`, §4; `CARGO_BIN_EXE_daromadar`); local-API client; `serve` and every offline command (including `audit verify` and `policy check --file`) delegate to `daromadar_daemon::offline` (spec 09 §1); binary target `daromadar-scripted-cli` (`required-features = ["scripted-cli"]`, spec 11 §3.4); default feature `age` = `["daromadar-daemon/age"]` (B4, B10) | `daromadar-daemon`, `daromadar-types`, `daromadar-console` (`wire` DTOs only), `daromadar-providers` (optional, enabled only by feature `scripted-cli`, for `daromadar_providers::scripted`), any adapter crate (R5 allowlist; spec 09 uses none directly) | `clap`, `reqwest`, `rpassword`, `rustls`, `tokio`, `jiff`; dev-dependency `rustix` (process: the integration tests send signals to the daemon they start, spec 11 §3.4) |
| 33 | `xtask` | binary | repository tooling (§9); subcommands and their tests in `src/lib.rs`, `src/main.rs` thin; `models` module provisions the integration model cache (§9.1 `it-setup`) by spawning `curl --proto '=https' --proto-redir '=https' -fL --max-filesize <size>` on `https://huggingface.co/{model_id}/resolve/{revision}/{path}`, writing `<path>.partial`, checking size and SHA-256, then renaming, in spec 02 §20.3's `FsModelCache` layout; no Rust HTTP client | `nuqta-embed` (`default-features = false`; reads the `ModelManifest` consts and `MODEL_ORIGINS` only) | `cargo_metadata` (tooling only), `toml`, `sha2`, and the tooling-only `clap`, `anyhow`, `regex`, `semver`, `toml_edit` (comment-preserving manifest edits) and `walkdir` (§12 rows marked "xtask only"); probe server only (`probes server` and `probes run`, spec 11 §3.2): `rmcp` (the workspace line's `server` + `transport-streamable-http-server` features), `tokio` (`rt`, `net`, `macros`, `time`, `signal`, `sync`) and `axum` |

Where shared vocabulary lives (decision, so that specs 05/07/08/12/13/16 import from one place):
- `daromadar-types`: ids, `TrustLevel`, `TaintSet`, `ToolClass`, `TriggerOrigin`, `ProviderId`; the dispatch-facing
  vocabulary `daromadar_types::dispatch` (`ToolDispatcher`, `DispatchRequest`, `TurnBinding`, `McpToken`,
  `TokenHash`, `AuthenticatedTurn`, `TurnCredentials`, `AttemptRevocations`, `CanaryTokens`, `ToolResult`, `ImagePart`,
  `TurnEffect`, `ToolDescriptor`, `CallOrigin`, `CancelSignal`, `AttemptGate`, `GateState`, `GateClosed`, §15.2;
  spec 16 §4.2 owns it); the normalised usage type `daromadar_types::usage` (§15.3); the blocked-address table
  `daromadar_types::netblocks` (§15.4); the control-row MAC port `daromadar_types::control_mac` (§15.5; `ControlMacKey`,
  used by `daromadar-policy`, `daromadar-runtime` and `daromadar-store-pg`, implemented by `daromadar-daemon`); the
  turn-attempt reference `RunAttemptRef` (§15.6, used by spec 05's `ModelHttpRequest.run`); the authentication-row
  digests `daromadar_types::auth_mac` (§15.7, used by the daemon's `AuthStore` adapter and the store tests).
  `daromadar-types` is the only workspace crate that `daromadar-providers`, `daromadar-mcp`, `daromadar-tools` and
  `daromadar-runtime` may all depend on, so the dispatcher trait must live here.
- `daromadar-policy`: `Verdict`, `Obligation`, `ObligationKind`, `Decision`, and the `GrantStore` / `BudgetStore` /
  `PolicyVersionStore` traits (spec 07; implemented by `daromadar-store-pg`).
- `daromadar-providers`: `ProviderHarness`, `ModelHttpClient`, `ProviderStateStore` (spec 05; the store is implemented
  by `daromadar-store-pg`, the HTTP client by a daemon adapter over `daromadar-egress`).
- `daromadar-sandbox`: `SandboxDriver`, `SandboxManager`, the `SandboxLocks` struct, and the ports
  `SandboxLifecycle` (implemented by `SandboxManager`, called only by the daemon's `RunLifecycle` implementation) and
  `SandboxTrustStore` (spec 06 §12.2; implemented by `daromadar-daemon`, called only by `SandboxManager`).
- `daromadar-egress`: `ConnectAuthorizer`, `SecretHeaderProvider`, `EgressSink`, `HttpClient` (spec 06 §6.6–§7.3).
- `daromadar-tools`: `ToolSpec`/`ToolCatalog`, `ToolHandler`, `ToolRegistry`, `PermitMint`, `DispatchPermit`.
- `daromadar-mcp`: `AuthCache`, `McpAttemptWatch` (the one `AttemptRevocations` implementation, spec 16 §4),
  `McpCanaryTokens` (implements `CanaryTokens`, spec 16 §4.2a).
- `daromadar-runtime`: the one `ToolDispatcher` implementation (brief §6.1, spec 12 §6), the one `TurnCredentials`
  implementation (spec 16 §4.2), `ControlStore`, `RunLifecycle`, `CrashPoints`.

Cycles are broken with ports (traits owned by the lower crate, implemented higher up):
- `daromadar-tools` defines `ScheduleService` and `InteractionService` (implemented in runtime) and `ArtifactStore`
  (implemented by `daromadar-daemon` over the artifacts directory and spec 13's `ArtifactRecordStore`, spec 16 §9.8).
- `daromadar-egress` defines `ConnectAuthorizer` (implemented in runtime module `egress_auth`, which calls
  `daromadar-policy`; it is also the connect check of the `http_request` tool, so there is no `HopAuthorizer`, spec 06
  decision 27), `SecretHeaderProvider` (implemented inside `daromadar-egress` by `VaultHeaderProvider` over
  tijori-core's sinks, spec 06 §7.3) and `EgressSink` (implemented by `daromadar-daemon` over spec 08's
  `OutboxWriter` and `AuditLog`, spec 06 §6.8).
- `daromadar-sandbox` defines `SandboxLifecycle` (implemented by its own `SandboxManager`) and `SandboxTrustStore`
  (implemented by `daromadar-daemon` over `ControlStore`). No sandbox port reaches the runtime, so the runtime never
  declares `daromadar-sandbox` (R6). The runtime never names
  `SandboxLifecycle`: it calls the sandbox hooks through its own `RunLifecycle` port (spec 12 §17.3), which the daemon
  implements by calling `SandboxManager`'s `SandboxLifecycle` methods (resolution A8). Sandbox locks are an
  in-process structure inside `daromadar-sandbox` (spec 06 §12.1), not zaamin keyed locks: zaamin locks are
  workflow-context operations with no in-step or external acquire API (spec 01 §5.5).
- `daromadar-types::dispatch` defines `ToolDispatcher` (implemented in runtime, called by `daromadar-mcp` and,
  through the `dispatcher: Arc<dyn ToolDispatcher>` field of `ToolExposure::InProcess { tools, catalog_digest,
  dispatcher, binding }` (spec 05 §2), by the raw-API providers), `TurnCredentials` (implemented in runtime over `ControlStore::turn_by_mcp_token`, called by the `daromadar-mcp` perimeter) and
  `AttemptRevocations` (implemented by `daromadar_mcp::McpAttemptWatch`, which the daemon hands to the runtime as
  `Arc<dyn AttemptRevocations>`; called by the runtime when an attempt's gate closes and after each attempt-ending or
  run-cancelling commit) and `CanaryTokens` (implemented by `daromadar_mcp::McpCanaryTokens`, handed by the daemon,
  behind a wrapper that registers the scrub pattern, to the CLI harnesses of `daromadar-providers`, which call it for
  `self_test(Canary)`; spec 16 §4.2a). The module also holds the plain type `AttemptGate` (§15.2), which the runtime
  makes and `daromadar-providers` opens and closes: the only way a harness's stop reaches the dispatcher without a crate
  edge.
- `daromadar-types::control_mac` defines `ControlMacKey` (implemented by `daromadar-daemon` over tijori
  `derive_subkey`, §15.5), so `daromadar-policy`, `daromadar-runtime` and `daromadar-store-pg` share one MAC port
  without depending on `tijori-core` (R6 keeps it out of the runtime).
- `nuqta-core` defines `Embedder` (implemented in `nuqta-embed`, consumed by `daromadar-memory` as
  `Arc<dyn Embedder>`).
- `daromadar-console` defines its service traits (spec 09 §6), implemented by `daromadar-daemon` over
  `daromadar-runtime`, `daromadar-policy`, `daromadar-memory`, `tijori-core`, `daromadar-audit` and
  `daromadar-otel`, so the console depends on `daromadar-types` only and its tests run in the fast tier on the
  `test_util` fakes (feature `test-util`).
- The CLI's offline commands are library functions in `daromadar_daemon::offline` (spec 09 §1), so the CLI has no
  edge to `daromadar-audit`, `daromadar-policy` or `daromadar-store-pg`.

There is no `ToolBridge` port.

```text
 daromadar-cli ──► daromadar-daemon ──► (all adapters, all libs; builds ToolRegistry, passes descriptors to mcp,
   │                     │               implements the console service traits, hosts `offline` for the CLI)
   └─► console (wire DTOs), types, providers (feature scripted-cli only), adapters (R5)
                         │
                         │        daromadar-store-pg ─► runtime, policy, providers, audit, memory, otel
                         ▼
                 daromadar-runtime ─► daromadar-tools ─► daromadar-memory ─► silsila-core, nuqta-core, audit
                   │  │  │  │  │            │  │  └──► daromadar-sandbox ─► daromadar-egress ─► tijori-core
                   │  │  │  │  │            │  └─────► daromadar-egress
                   │  │  │  │  │            └────────► tijori-core
                   │  │  │  │  └► daromadar-egress   (implements ConnectAuthorizer)
                   │  │  │  └───► daromadar-providers ─► daromadar-types only
                   │  │  └──────► daromadar-policy, daromadar-audit, daromadar-otel
                   │  └─────────► daromadar-memory
                   └────────────► zaamin-core
 daromadar-mcp ─────────────────► daromadar-types only (R12; ToolDispatcher and TurnCredentials arrive as
                                  Arc<dyn …> from the daemon; its McpAttemptWatch goes to the runtime the same way)
 daromadar-console ─────────────► daromadar-types only (service traits implemented by the daemon, spec 09 §6)

                 daromadar-types   (every daromadar-* crate depends on it; engines never do)
```

## 3. DAG rules and `cargo xtask dag`

### 3.1 Rules

| id | rule | graph examined |
|---|---|---|
| R1 | Every workspace→workspace edge is in the crate's allowed set (§2); dev edges follow the dev rule of §2 plus `DEV_EXCEPTIONS`. An entry of `TEST_FEATURE_EDGES = [("daromadar-memory", "nuqta-embed", "test-util")]` is allowed only as an `optional` normal edge with `default-features = false` that no `[features]` entry other than the named `TEST_FEATURES` member enables. `xtask`'s one edge (`nuqta-embed`, default features off, row 33) is checked like any other. Engine crates (`zaamin-*`, `nuqta-*`, `silsila-*`, `tijori-*`) never depend on another family or on `daromadar-*`. | declared deps, all kinds, all targets, optional included |
| R2 | The normal closure of every core, core-ish and pure crate (rows 1, 4, 5, 6, 10, 13, 17, 18, 20, 21) contains none of: `sqlx`, `sqlx-core`, `redis`, `redb`, `qdrant-client`, `tonic`, `bollard`, `reqwest`, `hyper`, `axum`, `rmcp`. Their dev closure contains none of these either (fast tier has no network). | resolved, per target |
| R3 | In those same crates, the resolved `tokio` feature set contains none of `net`, `process`, `fs`, `full`. | per-package feature resolution, per target |
| R4 | Only `daromadar-memory` declares (normal) both `silsila-core` and `nuqta-core`. | declared deps |
| R5 | Adapter crates (`*-pg`, `*-redb`, `nuqta-qdrant`, `zaamin-valkey`, `daromadar-store-pg`) are normal deps only of `daromadar-daemon`, `daromadar-cli`, or — inside the tijori family — `tijori-cli`. Dev edges to an adapter come only from crates of the same family or from those three. | declared deps |
| R6 | Apart from the composition root `daromadar-daemon`, only `daromadar-tools` declares all four of `daromadar-egress`, `daromadar-sandbox`, `daromadar-memory`, `tijori-core` (brief §2). `daromadar-runtime` declares `daromadar-egress` and `daromadar-memory` only, never `daromadar-sandbox` or `tijori-core`; it implements no sandbox port and reaches the tijori scrubber types through `daromadar-tools` re-exports, and never names `SandboxLifecycle` (resolution A8). | declared deps |
| R7 | Native build code: in any member's normal closure, a build edge to `cc`, `cmake`, `bindgen`, `pkg-config` or `vcpkg` is allowed only from a package in `NATIVE_ALLOW = ["psm", "ring", "stacker"]` (§13). Catches `onig_sys`, `esaxx-rs/cpp`, `aws-lc-sys`, `ort-sys` [research: vector Q4f]. | resolved, per target, build edges |
| R8 | Test and dev features stay off shipped builds. `TEST_FEATURES = ["test-util", "testkit", "mock", "dev-tools", "scripted-cli"]` (the same list as spec 11 §7.4). (a) No `[dependencies]` or `[build-dependencies]` entry names a `TEST_FEATURES` member in its `features`. (b) A `[features]` entry that enables `dep/<f>` or `dep?/<f>` with `f` in `TEST_FEATURES` is itself named in `TEST_FEATURES`. (c) No `default` feature reaches a `TEST_FEATURES` member, directly or through other features. (d) Restricted features: `RESTRICTED_FEATURES = [("tijori-core", "reveal", ["tijori-cli"])]`. Only the listed crates may enable the feature, in a dependency's `features` list (any edge kind) or in a `[features]` entry (`tijori-core/reveal`, `tijori-core?/reveal`); and the feature is absent from `tijori-core`'s resolved features in the normal and dev closure of every `daromadar-*` crate (spec 04 §11.1, resolution B4, spec 14 SEC-VLT-09). (e) A `[features]` entry not named in `TEST_FEATURES` does not reach a `TEST_FEATURES` member through the crate's own features (directly or through other features). With (a) and (b), a workspace crate's test feature is then enabled only by dev edges or by other test features, including across crates: `clock-support = ["test-util"]` fails (e) in the crate that defines it, so another crate's `default` or normal edge cannot reach `test-util` by enabling `clock-support`, while a dev edge that enables `test-util` passes. Until the M2 release check (§3.4) runs, (a)–(e) are the only gate. Details and the release check: §3.4. | declared deps + manifest `[features]`; per-package feature resolution for (d) |
| R9 | In the resolved closure of `daromadar-cli` and `daromadar-daemon`, `serde_json` does not have `arbitrary_precision` (it changes `Value` numbers and therefore `canon` digests, §10.5). | per-package feature resolution, per target |
| R10 | Every member: `license` = `MIT OR Apache-2.0`; `version`, `rust-version`, `edition` and `license` come from the workspace (`version.workspace = true`, §4.1); manifest has `[lints] workspace = true`; crate root files (lib/bin targets from metadata `targets[].src_path`) contain `#![forbid(unsafe_code)]` before any item. `publish = false` on `daromadar-*` and `xtask`. | manifests + source text |
| R11 | `deny.toml` sanity: no `[[licenses.exceptions]]` entry allows a GPL/LGPL/AGPL, BUSL-1.1, SSPL-1.0 or `0BSD` identifier (owner decision D9 accepts 0BSD for vendored front-end assets only, checked by `cargo xtask asset-licences`, §6, §9.1; never for a crate); any `MPL-2.0` exception names one crate and has a `reason` comment on the preceding line. | `deny.toml` text |
| R12 | Tool handlers are reachable only through the dispatcher (spec 14 INV-05, SEC-DSP-03). (a) Only `daromadar-runtime` and `daromadar-daemon` declare `daromadar-tools` (normal, build or dev); `daromadar-tools` is not in the normal closure of `daromadar-mcp` or `daromadar-providers`. (b) The text `ToolRegistry::new` occurs outside `crates/daromadar-tools/src/` only in `crates/daromadar-daemon/src/wiring.rs` (or `src/wiring/`), and inside `daromadar-tools` only in its definition and in its `test_util` module (feature `test-util`, kept out of shipped builds by R8). (c) `clippy.toml` lists `daromadar_tools::ToolRegistry::new` in `disallowed-methods` without `allow-invalid` (§5), so a rename of the constructor shows up as clippy's "does not refer to a reachable function" warning instead of silently dropping the guard. | declared deps, resolved normal closure, source text, `clippy.toml` text |

### 3.2 How `cargo xtask dag` checks them

`cargo xtask dag [--target <triple>]... [--json]`. With no `--target`, it runs every check for each triple in
`GRAPH_TARGETS = ["x86_64-apple-darwin", "aarch64-apple-darwin", "x86_64-unknown-linux-gnu",
"aarch64-unknown-linux-gnu"]` (the same list as `deny.toml [graph] targets`). It runs offline against the committed
lockfile (every `cargo metadata` and `cargo tree` call passes `--locked --offline`), so it expects every package to be
fetched already (`cargo fetch --locked`; the error says so when one is missing), and exits 1 on any violation.

1. **Declared graph (R1, R4, R5, R6, R8, R10, R12a).** `cargo_metadata::MetadataCommand::new().features(CargoOpt::AllFeatures)
   .other_options(["--locked", "--offline"])` (no `--no-deps`: the Gemini draft's `--no-deps` omits the resolved graph
   [consult: codex P1 specs/00]). For each workspace member, read `packages[].dependencies[]` (`name`, `kind` ∈
   {normal, dev, build}, `target`, `optional`, `features`). Edges whose `name` is a workspace member are the declared
   workspace graph. Optional and target-specific edges count: a forbidden edge is a violation even if disabled.
2. **Resolved graph per target (R2, R7, R12a closure part).** For each triple, run metadata again with
   `--filter-platform <triple>`; build a graph from `resolve.nodes[].deps[]`, keeping each edge's
   `dep_kinds[] { kind, target }`. Closures:
   - *normal closure(X)*: BFS from X following only edges that have a `dep_kind` with `kind = normal`.
   - *build closure(X)*: for every package P in normal closure(X), P's `kind = build` edges, then the normal closure
     of each build dependency (build scripts' own deps).
   - *dev closure(X)*: X's own `kind = dev` edges, then normal closure of each (dev deps of dependencies are never
     built).
   The resolve is unified over all members with `--all-features`, so it over-approximates a single crate's closure.
   A hit in step 2 is therefore confirmed by step 3 before it fails the run; an unconfirmed hit is printed as
   `warning (unified-only)`.
3. **Per-package feature resolution (R2 confirmation, R3, R8(d), R9).** For each checked crate C and triple T:
   `cargo tree -p C --target T --edges normal --all-features --locked --offline --prefix none --format "{p}|{f}"`
   (add `--edges dev` for the dev-closure part of R2 and R8(d); for R8(d) C ranges over every `daromadar-*`
   member). Parse each line into (package name, version, feature set).
   Cargo resolves features for the selected package only, so this is the closure that `cargo build -p C` would
   build. **Probe:** confirm on the scaffolded workspace that `cargo tree -p` reports per-package (not
   workspace-unified) features, and that `--filter-platform` / `--target` work for all four triples without the
   target's standard library installed.
4. **Manifest and source text (R8 `[features]`: (a)–(c) and (e), R10, R11, R12b, R12c).** Parse each member's `Cargo.toml` with the
   `toml` crate (lint opt-in and the `[features]` table are read from the manifest), read crate root files, scan
   `crates/*/src/**/*.rs` for `ToolRegistry::new`, parse `deny.toml` and `clippy.toml`.

Output, one line per violation, with the shortest path found by BFS parent links:

```text
DAG-R2 zaamin-core [x86_64-apple-darwin] normal: forbidden crate `reqwest` via zaamin-core -> foo 1.2.0 -> reqwest 0.13.5
DAG-R1 nuqta-hnsw: undeclared workspace edge nuqta-hnsw -> silsila-core (dev)
```

`--json` prints `[{ "rule": "R2", "crate": "...", "target": "...", "kind": "normal", "path": ["..."] }]`.

Implementation layout: `xtask/src/dag/{mod.rs, model.rs (Graph, EdgeKind), load.rs (metadata + cargo tree),
rules.rs (const tables: ALLOWED_DEPS, DEV_EXCEPTIONS, TEST_FEATURE_EDGES, CORE_SET, ADAPTERS, IO_CRATES, NATIVE_ALLOW, TEST_FEATURES,
RESTRICTED_FEATURES, TOOLS_DECLARERS, REGISTRY_CALL_SITES), report.rs}`. Rule functions take
an in-memory `Graph`, so they are unit-tested on synthetic graphs without running cargo (§Tests).

### 3.3 cargo-deny `[bans]` wrappers backing the rules

`cargo-deny` `wrappers` "allows specific crates to have a direct dependency on the banned crate but denies all
transitive dependencies on it" [research: deps Q5-cargo-deny]. Each I/O crate is banned with its adapter as the only
wrapper, so a second, independent tool rejects a stray direct edge (full table in §6):

| banned crate | wrappers | backs |
|---|---|---|
| `sqlx` | `zaamin-pg`, `nuqta-pg`, `silsila-pg`, `tijori-pg`, `daromadar-store-pg` | R2, R5 |
| `redis` | `zaamin-valkey` | R2, R5 |
| `redb` | `nuqta-redb`, `silsila-redb`, `tijori-redb` | R2, R5 |
| `qdrant-client` | `nuqta-qdrant` | R2, R5 |
| `tonic` | `qdrant-client` | R2 |
| `bollard` | `daromadar-sandbox` | R2 |
| `rmcp` | `daromadar-mcp`, `xtask` (probe server only) | R2 |
| `reqwest` | `daromadar-egress`, `daromadar-otel`, `daromadar-cli`, `opentelemetry-otlp`, `opentelemetry-http` | R2 |
| `axum` | `daromadar-console`, `daromadar-mcp`, `xtask` (probe server only) | R2 |
| `cedar-policy` | `daromadar-policy` | crate map |
| `candle-core` | `nuqta-embed`, `candle-nn`, `candle-transformers` | crate map |
| `keyring` | `tijori-cli`, `daromadar-daemon` | crate map |
| `rpassword` | `tijori-cli`, `daromadar-cli` | crate map |
| `age` | `tijori-core` | crate map |
| `cargo_metadata` | `xtask` | crate map |

The daemon and CLI never name `sqlx` directly: `daromadar-store-pg` exposes `connect_pool(&PgConfig) -> PgPool`
(a re-export of `sqlx::PgPool`), and the daemon passes clones of that one pool to every pg adapter's constructor. The
same crate exports `PgConfig`, `OuterMigrationLock`, `run_bootstrap` and `apply_engine_grants` for the migration pass
and `init` (spec 13 §3.3, spec 10 §5.4). Their tests do not name `sqlx` either: the row-inspection and tamper helper
that `daromadar-cli`'s integration tests use is `daromadar-store-pg`'s `test_util` module (feature `test-util`),
re-exported by `daromadar-daemon` under its own feature `test-util`, so the CLI reaches it through a crate already in
its normal set (spec 13 Tests).

### 3.4 Test and dev features (R8) and the release check

Feature names in `TEST_FEATURES` and where they are defined:

| feature | crate(s) | what it adds | owner |
|---|---|---|---|
| `test-util` | `daromadar-*` crates only: `daromadar-types`, `daromadar-tools`, `daromadar-console`, others as needed | `SimulatedClock`, seeded `IdGen`/`Entropy`, `daromadar_tools::test_util` registry builder, `daromadar_console::test_util` (`FakeServices`, `FakeAuthStore`, `FakeFeed`); the contract macros of the `daromadar-*` crates (`assert_control_store_contract!`, `assert_audit_log_contract!`, spec 07's and spec 05's), `MemAuditLog::tamper`, `RecordingTelemetry`, `MemControlStore::force_call_state`, `daromadar-store-pg`'s row-inspection and tamper helper and `daromadar-daemon`'s re-export of it. The mem impls themselves (`MemControlStore`, `MemAuditLog`, `MemGrantStore` and the others) are always compiled, because other crates' fast tests use them; only these helpers are behind the feature. Each item is also compiled under `cfg(test)` in its own crate | this spec, spec 16, spec 09 §1, spec 13 §12, spec 08 §10 |
| `testkit` | engine cores: `zaamin-core`, `nuqta-core`, `nuqta-embed`, `silsila-core`, `tijori-core` (resolution A10) | contract macros, fault-injecting stores, simulators, fixture generators, seeded clocks/ids/entropy, tijori's cheap KDF policy (`KdfPolicy::TestOnly`) | specs 01, 02, 03, 04 |
| `mock` | `daromadar-sandbox` | `MockSandboxDriver` for other crates' tests | spec 06 |
| `dev-tools` | `daromadar-daemon` (forwards to `daromadar-tools/dev-tools`, `daromadar-policy/dev-tools` and `daromadar-runtime/dev-tools`); `daromadar-cli` (`dev-tools = ["daromadar-daemon/dev-tools"]`, so a dev build is `cargo build -p daromadar-cli --features dev-tools`) | the `dev_effect_append` Effect tool (the only test-only tool; listed only with `[dev] tools = true`, spec 16 §5.2), Cedar action `dev_effect` (schema entry only under this feature), the runtime's `DevLog` arm of the conversion from `daromadar_tools::ResourceBinding` to the policy `ResourceBinding` (spec 07 §4.1, spec 16 §7.3), `AbortingCrashPoints` | specs 11, 12, 16, 07 |
| `scripted-cli` | `daromadar-providers` (module `scripted`: the fake vendor CLI logic) and `daromadar-cli` (enables `dep:daromadar-providers` + `daromadar-providers/scripted-cli`; binary target `daromadar-scripted-cli`, `src/bin/daromadar-scripted-cli.rs`, `required-features = ["scripted-cli"]`) | the scripted Claude-compatible CLI that the integration scenarios and spec 12's crash matrix spawn | spec 11 §3.4 |

There is no `test-provider` feature, no in-process `api:scripted` provider and no `CountingEffect` tool: fast-tier
workflow tests use spec 12's `#[cfg(test)]` `ScriptedHarness`, integration tests use `daromadar-scripted-cli`, and
the durable fake recipient is `dev_effect_append` (spec 11 §3.4, spec 12 §17.5). A new test or dev feature must be
added to `TEST_FEATURES` in the same change (an R8 fixture tests a feature named `testkit` on a normal edge).
Enabling them on dev edges, and `--all-features` in clippy, `cargo deny` and `xtask dag`, is allowed. Because
`daromadar-scripted-cli` is a `required-features` binary, `cargo build --release -p daromadar-cli` with default
features does not build it.

Crash injection has one seam: spec 12 §17.5's `CrashPoints` trait in `daromadar-runtime`
(`fn hit(&self, point: CrashPoint) -> Result<(), Crashed>`; spec 12 owns the `CrashPoint` list). Production wires
`NoCrashPoints` (always `Ok`); fast tests use a fake that returns `Err(Crashed)` for the armed point;
`AbortingCrashPoints` (calls `std::process::abort()` on the first `hit` of its armed point) exists only in
`daromadar-daemon` under `dev-tools` and is armed by `[dev] crashpoint = "<snake_case point>"` in `daromadar.toml` or
by `DAROMADAR_CRASHPOINT=<point>` (the environment value wins), read in config loading. No other crash variable
exists.

Daemon start-up guard (normative for `daromadar-daemon`):
- Built without `dev-tools`: if `daromadar.toml` has a `[dev]` table or `DAROMADAR_CRASHPOINT` is set, `daromadar serve`
  refuses to start, before any listener binds, with a configuration error naming the key (exit 78 CONFIG, spec 09
  §9.2).
- Built with `dev-tools`: the daemon starts, logs a warning at every start, the console shows a permanent "development
  build" banner on every page and `daromadar doctor` reports it as a warning (exit 14 WARNINGS when nothing fails;
  rendering owned by specs 09 and 10).

Release check, `cargo xtask verify --release` (spec 11 §7.4 owns the step list; this is the feature part it must
contain): for each shipped binary package (`daromadar-cli`, `tijori-cli`) and each triple in `GRAPH_TARGETS`, run
`cargo tree -p <pkg> --target <triple> -e features,normal,build --locked --prefix none --format "{p}|{f}"` with
default features only (no `--all-features`). It fails if any workspace package in that closure has a `TEST_FEATURES`
member enabled, or if `tijori-core` has `reveal` enabled in the closure of `daromadar-cli` (the same `cargo tree`
command is also run for `-p daromadar-daemon`, which must not have it either; R8(d)), then builds each shipped
package in its own invocation (`cargo build --release --locked -p daromadar-cli`, then `cargo build --release --locked
-p tijori-cli`; never one command naming both, because Cargo unifies features across the packages of one build and
would compile `tijori-core/reveal` into the daromadar binary). It is part of every milestone close from M2 on (spec 11
§7.3) and runs before packaging; the release workflow (`.github/workflows/release.yml`, spec 11 §8, owner decision
D11) runs it from M2 on and builds each release package in a separate invocation for the same reason.
**Probe:** the `cargo tree` `{f}` format prints per-package resolved features for the selected package (same probe as
§3.2 step 3).

## 4. Root `Cargo.toml`

```toml
[workspace]
resolver = "3"
members = [                      # explicit list, the only definition (resolution A11); no "crates/*" glob
    "crates/zaamin-core", "crates/zaamin-pg", "crates/zaamin-valkey",
    "crates/nuqta-core", "crates/nuqta-hnsw", "crates/nuqta-embed",
    "crates/nuqta-pg", "crates/nuqta-redb", "crates/nuqta-qdrant",
    "crates/silsila-core", "crates/silsila-pg", "crates/silsila-redb",
    "crates/tijori-core", "crates/tijori-pg", "crates/tijori-redb", "crates/tijori-cli",
    "crates/daromadar-types", "crates/daromadar-audit", "crates/daromadar-otel",
    "crates/daromadar-policy", "crates/daromadar-memory", "crates/daromadar-egress",
    "crates/daromadar-sandbox", "crates/daromadar-relay", "crates/daromadar-tools",
    "crates/daromadar-mcp", "crates/daromadar-providers", "crates/daromadar-runtime",
    "crates/daromadar-store-pg", "crates/daromadar-console", "crates/daromadar-daemon",
    "crates/daromadar-cli",
    "xtask",
]

[workspace.package]
version = "0.0.0"                # never bumped in the repository; stamped at release build time (§4.1)
edition = "2024"
rust-version = "1.94"            # sqlx 0.9 floor [research: deps Q0-msrv]
license = "MIT OR Apache-2.0"

[workspace.lints.rust]
unsafe_code = "forbid"
unused_must_use = "deny"
rust_2018_idioms = { level = "warn", priority = -1 }
unreachable_pub = "warn"
missing_debug_implementations = "warn"
unexpected_cfgs = { level = "warn", check-cfg = ['cfg(coverage)', 'cfg(coverage_nightly)'] }  # [research: deps Q5-llvm-cov-nextest]

[workspace.lints.clippy]
all = { level = "warn", priority = -1 }      # CI runs clippy with -D warnings
unwrap_used = "deny"
expect_used = "deny"
dbg_macro = "deny"
todo = "deny"
unimplemented = "deny"
print_stdout = "deny"                        # binaries allow it in their output module only
print_stderr = "deny"
disallowed_methods = "deny"
await_holding_lock = "deny"
mem_forget = "deny"                          # would skip zeroize-on-drop
cast_possible_truncation = "warn"
cast_sign_loss = "warn"

[workspace.lints.cargo]
# Cargo 1.100 warns about `[workspace.dependencies]` entries that no member uses yet. This table lists
# the full §12 set from M0 on, while most crates are still skeletons, so that warning is
# silenced. Unused dependencies declared by a member (`cargo::unused_dependencies`) still warn.
unused_workspace_dependencies = "allow"

[workspace.dependencies]
# ---- internal (path + version; `cargo xtask set-version` rewrites the version with the workspace version, §4.1) ----
zaamin-core        = { path = "crates/zaamin-core",          version = "0.0.0" }
zaamin-pg          = { path = "crates/zaamin-pg",            version = "0.0.0" }
zaamin-valkey      = { path = "crates/zaamin-valkey",        version = "0.0.0" }
nuqta-core         = { path = "crates/nuqta-core",           version = "0.0.0" }
nuqta-hnsw         = { path = "crates/nuqta-hnsw",           version = "0.0.0" }
nuqta-embed        = { path = "crates/nuqta-embed",          version = "0.0.0" }
nuqta-pg           = { path = "crates/nuqta-pg",             version = "0.0.0" }
nuqta-redb         = { path = "crates/nuqta-redb",           version = "0.0.0" }
nuqta-qdrant       = { path = "crates/nuqta-qdrant",         version = "0.0.0" }
silsila-core       = { path = "crates/silsila-core",         version = "0.0.0" }
silsila-pg         = { path = "crates/silsila-pg",           version = "0.0.0" }
silsila-redb       = { path = "crates/silsila-redb",         version = "0.0.0" }
tijori-core        = { path = "crates/tijori-core",          version = "0.0.0" }
tijori-pg          = { path = "crates/tijori-pg",            version = "0.0.0" }
tijori-redb        = { path = "crates/tijori-redb",          version = "0.0.0" }
daromadar-types    = { path = "crates/daromadar-types",      version = "0.0.0" }
daromadar-audit    = { path = "crates/daromadar-audit",      version = "0.0.0" }
daromadar-otel     = { path = "crates/daromadar-otel",       version = "0.0.0" }
daromadar-policy   = { path = "crates/daromadar-policy",     version = "0.0.0" }
daromadar-memory   = { path = "crates/daromadar-memory",     version = "0.0.0" }
daromadar-egress   = { path = "crates/daromadar-egress",     version = "0.0.0" }
daromadar-sandbox  = { path = "crates/daromadar-sandbox",    version = "0.0.0" }
daromadar-tools    = { path = "crates/daromadar-tools",      version = "0.0.0" }
daromadar-mcp      = { path = "crates/daromadar-mcp",        version = "0.0.0" }
daromadar-providers = { path = "crates/daromadar-providers",  version = "0.0.0" }
daromadar-runtime  = { path = "crates/daromadar-runtime",    version = "0.0.0" }
daromadar-store-pg = { path = "crates/daromadar-store-pg",   version = "0.0.0" }
daromadar-console  = { path = "crates/daromadar-console",    version = "0.0.0" }
daromadar-daemon   = { path = "crates/daromadar-daemon",     version = "0.0.0" }

# ---- async / general ----
tokio        = { version = "<pin at scaffold>", default-features = false }   # members add features; cores never net/process/fs
futures      = { version = "<pin at scaffold>", default-features = false, features = ["std", "async-await"] }
async-trait  = { version = "<pin at scaffold>" }
bytes        = { version = "<pin at scaffold>" }
serde        = { version = "<pin at scaffold>", features = ["derive"] }
serde_json   = { version = "<pin at scaffold>" }                             # never "arbitrary_precision" (R9)
toml         = { version = "<pin at scaffold>" }
thiserror    = { version = "<pin at scaffold>" }
tracing      = { version = "<pin at scaffold>" }

# ---- ids / time ----
uuid   = { version = "<pin at scaffold>", default-features = false, features = ["std", "v7", "serde"] }
jiff   = { version = "<pin at scaffold>", default-features = false, features = ["std", "tzdb-bundle-always"] }  # Probe: feature names
croner = { version = "<pin at scaffold>", default-features = false, features = ["std", "jiff"] }               # [research: deps Q7-support-crates]

# ---- data structures / sync ----
arc-swap    = { version = "<pin at scaffold>" }  # tijori-core, daromadar-policy (active snapshot, spec 07)
roaring     = { version = "<pin at scaffold>" }
half        = { version = "<pin at scaffold>" }
wide        = { version = "<pin at scaffold>" }  # optional nuqta-core kernel backend (feature simd-wide), off by default
parking_lot = { version = "<pin at scaffold>" }  # daromadar-audit MemAuditLog (spec 08); Probe: line
tokio-util  = { version = "<pin at scaffold>", default-features = false }  # CancellationToken (types, mcp); Probe: no extra features needed
hex         = { version = "<pin at scaffold>" }  # daromadar-audit digests as lowercase hex (spec 08); Probe: line
image       = { version = "<pin at scaffold>", default-features = false, features = ["png", "jpeg"] }  # daromadar-tools screenshots (spec 16 §6.5); Probe: feature names
# petgraph and slotmap are not used (spec 03 D-03-1)

# ---- vault crypto (RustCrypto 0.11 line, pure Rust) ----
chacha20poly1305 = { version = "<pin at scaffold>", default-features = false, features = ["alloc"] }  # Probe: no OS-rng feature in core
argon2           = { version = "<pin at scaffold>", default-features = false, features = ["alloc"] }  # Probe: raw hash_password_into only
hkdf             = { version = "<pin at scaffold>" }
hmac             = { version = "<pin at scaffold>" }      # tijori-core; daromadar-daemon control MAC (§15.5)
sha2             = { version = "<pin at scaffold>" }
sha1             = { version = "<pin at scaffold>" }      # TOTP SHA-1 only; Probe: line
ed25519-dalek    = { version = "3", default-features = false, features = ["zeroize"] }  # tijori-core, daromadar-audit; 3.x has no "std" feature (PZ-00-6)
zeroize          = { version = "<pin at scaffold>", features = ["derive"] }
subtle           = { version = "2" }                      # direct in daromadar-mcp (constant-time token compare)
getrandom        = { version = "<pin at scaffold>" }      # called only in `system` modules
base64           = { version = "<pin at scaffold>" }      # daromadar-types (hash_presented), daromadar-audit, daromadar-mcp, daromadar-runtime; not tijori-core (spec 04); Probe: line
ring             = { version = "<pin at scaffold>" }      # rustls provider only; Probe: default features
aho-corasick     = { version = "<pin at scaffold>" }
age              = { version = "<pin at scaffold>", default-features = false }  # tijori-core feature "age"; never the plugin feature (Probe: name)
url              = { version = "<pin at scaffold>" }      # >= 2.5.9 (RUSTSEC-2026-0592)

# ---- storage ----
sqlx = { version = "<pin at scaffold>", default-features = false, features = [
    "runtime-tokio", "tls-rustls-ring-native-roots", "postgres", "uuid", "json", "migrate",
] }                                                      # no "macros" (no compile-time queries), no chrono/time [research: deps Q1-sqlx]
redis         = { version = "<pin at scaffold>", default-features = false, features = ["tokio-comp"] }  # Probe: feature name
redb          = { version = "<pin at scaffold>" }
qdrant-client = { version = "<pin at scaffold>", default-features = false }  # Probe: which features gRPC-over-plaintext needs

# ---- embeddings (pure Rust; no MKL/Accelerate/ORT) ----
candle-core         = { version = "<pin at scaffold>", default-features = false }
candle-nn           = { version = "<pin at scaffold>", default-features = false }
candle-transformers = { version = "<pin at scaffold>", default-features = false }
tokenizers          = { version = "<pin at scaffold>", default-features = false, features = ["fancy-regex"] }  # [research: vector Q4f]
# model2vec-rs is NOT a dependency: both its regex features force tokenizers/esaxx_fast (C++) [research: vector Q4f];
# nuqta-embed's StaticEmbedder re-implements the inference with its own safetensors reader (spec 02 §20.4).

# ---- policy ----
cedar-policy = { version = "<pin at scaffold>" }   # default features (ipaddr, decimal, datetime); datetime pulls chrono through cedar-policy-core and cannot be turned off in 4.15.0; never partial-eval/tpe/protobufs

# ---- http / web / tls ----
rustls      = { version = "<pin at scaffold>", default-features = false, features = ["ring", "std", "tls12", "logging"] }  # Probe: line + features
reqwest     = { version = "<pin at scaffold>", default-features = false, features = ["rustls-no-provider", "http2", "json", "stream"] }
hyper       = { version = "<pin at scaffold>", features = ["http1", "server", "client"] }
hyper-util  = { version = "<pin at scaffold>", features = ["tokio"] }          # Probe: line
http        = { version = "<pin at scaffold>" }                                 # Probe: line
axum        = { version = "<pin at scaffold>" }                                 # no "ws": SSE needs none
tower       = { version = "<pin at scaffold>", features = ["util"] }
tower-http  = { version = "<pin at scaffold>", features = ["trace", "set-header", "limit"] }  # stay on the 0.6 line
maud        = { version = "<pin at scaffold>", features = ["axum"] }

# ---- MCP / containers ----
rmcp    = { version = "=<exact pin at scaffold>", default-features = false, features = [
    "server", "transport-streamable-http-server",
] }                                                 # server only (daromadar-mcp); default features pull chrono; Probe: feature names [research: mcp Q6a]
bollard = { version = "<pin at scaffold>" }         # defaults http + pipe, no TLS [research: deps Q1-other-majors]

# ---- telemetry ----
tracing-subscriber    = { version = "<pin at scaffold>", default-features = false, features = ["std", "fmt", "env-filter", "json", "registry"] }
opentelemetry         = { version = "<pin at scaffold>", default-features = false, features = ["trace", "logs"] }
opentelemetry_sdk     = { version = "<pin at scaffold>", default-features = false, features = ["trace", "logs"] }
opentelemetry-otlp    = { version = "<pin at scaffold>", default-features = false, features = [
    "http-proto", "reqwest-blocking-client", "trace", "logs",
] }                                                 # no grpc-tonic, no TLS (collector on loopback) [research: clickstack Q4b]; no metrics in v1 (spec 08 §1)
tracing-opentelemetry = { version = "<pin at scaffold>" }
opentelemetry-appender-tracing = { version = "<pin at scaffold>" }   # daromadar-otel log bridge (spec 08); Probe: line in the 0.33 family
# opentelemetry-semantic-conventions is NOT used: GenAI names are own constants [research: clickstack Q4c]

# ---- CLI / OS ----
clap      = { version = "<pin at scaffold>", features = ["derive", "env"] }
rpassword = { version = "<pin at scaffold>" }
keyring   = { version = "<pin at scaffold>" }
rustix    = { version = "<pin at scaffold>", default-features = false, features = ["std", "process"] }  # daromadar-providers process-group signals (spec 05); daromadar-daemon setrlimit(RLIMIT_CORE) (spec 10 §7); Probe: feature names

# ---- tooling / tests ----
cargo_metadata = { version = "<pin at scaffold>" }
proptest       = { version = "<pin at scaffold>" }
insta          = { version = "<pin at scaffold>", features = ["json"] }
tempfile       = { version = "<pin at scaffold>" }   # dev-only; Probe: line
# xtask-only tooling crates (§12 rows marked "xtask only"; no library crate depends on them)
anyhow    = { version = "<pin at scaffold>" }
regex     = { version = "<pin at scaffold>" }
semver    = { version = "<pin at scaffold>" }
toml_edit = { version = "<pin at scaffold>" }
walkdir   = { version = "<pin at scaffold>" }

[profile.dev.package."*"]
opt-level = 2                    # dependencies (argon2, candle, sha2) optimised in dev/test builds [consult: agy Q17]

[profile.dev.package.nuqta-core]
opt-level = 2                    # slow-tier recall matrix (spec 02 §22); "*" above does not cover workspace members

[profile.dev.package.nuqta-hnsw]
opt-level = 2

[profile.dev.package.xtask]
opt-level = 1                    # the fast tier's 100 ms per test (spec 11 §5.2); measured in spec 00's decisions

[profile.release]
lto = "thin"
```

Scaffold rule for `<pin at scaffold>`: replace with the caret requirement of the "line to use" column in §12 (for
example `"0.9"`), run `cargo generate-lockfile`, commit `Cargo.lock`. `rmcp` alone is pinned exactly (`=3.x.y`, the
version verified at scaffold) [research: mcp Q6a]. Resolver 3 prefers dependency versions compatible with
`rust-version` when resolving. Feature lists in `[workspace.dependencies]` are a floor that every member inherits, so
they stay minimal; members add features (`tokio = { workspace = true, features = ["sync", "time"] }`), and any
entry a member must use without default features sets `default-features = false` here, because a member cannot turn
defaults off again.

Member manifest template:

```toml
[package]
name = "zaamin-core"
description = "Deterministic durable-execution model and in-memory reference journal"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true
publish = true                 # false for daromadar-* and xtask

[lints]
workspace = true

[features]
testkit = []                   # contract macro, FaultyStore, simulator (spec 01); only dev edges may enable it (R8)

[dependencies]
serde = { workspace = true }
tokio = { workspace = true, features = ["sync", "time", "rt", "macros"] }

[dev-dependencies]
proptest = { workspace = true }
tokio = { workspace = true, features = ["sync", "time", "rt", "macros", "test-util"] }
```

Binary targets of the two shipped CLI packages (normative from the M0 skeleton on). Cargo names an inferred binary
after its package, so without these entries the binaries would be `daromadar-cli` and `tijori-cli`. Both packages set
`autobins = false` and list every binary target explicitly:

```toml
# crates/daromadar-cli/Cargo.toml (row 32)
[package]
name = "daromadar-cli"
autobins = false
# … the template's other keys

[[bin]]
name = "daromadar"             # the shipped binary; integration tests use CARGO_BIN_EXE_daromadar
path = "src/main.rs"

[[bin]]                        # added at its milestone, not in the M0 skeleton (spec 11 §3.1, §3.4)
name = "daromadar-scripted-cli"
path = "src/bin/daromadar-scripted-cli.rs"
required-features = ["scripted-cli"]
```

```toml
# crates/tijori-cli/Cargo.toml (row 16)
[package]
name = "tijori-cli"
autobins = false
# … the template's other keys

[[bin]]
name = "tijori"                # the shipped binary; integration tests use CARGO_BIN_EXE_tijori (spec 04 §18)
path = "src/main.rs"
```

`daromadar-relay` and `xtask` keep the inferred binary named after the package (the relay container runs
`daromadar-relay`, spec 06; `.cargo/config.toml` runs `xtask` by package). Every release from `v0.0.1` on ships
binaries that answer `--version`. Each CLI's M0 skeleton `src/main.rs` is therefore not an empty `fn main() {}`. It
uses std only: if the first argument is `--version`, it prints `<bin> <CARGO_PKG_VERSION>` (`daromadar 0.0.1`,
`tijori 0.0.1`, the same line clap's `--version` prints later) and exits 0; any other invocation prints a one-line
"not implemented yet" notice to stderr and exits 2 (USAGE, spec 09 §9.2). The crate's implementing milestone replaces it with the
thin clap caller of §2, which keeps the same `--version` output. The ring-provider exemption of §13 for skeleton
mains is unchanged.

### 4.1 Versioning and release stamping (owner decisions D10, D11)

- The repository always holds `version = "0.0.0"`: in `[workspace.package]` and in every internal
  `[workspace.dependencies]` entry. Members take `version.workspace = true`. Nothing bumps the version in a commit
  (no bump commits; the `main` ruleset admits changes only through pull requests, spec 11 §4).
- `cargo xtask next-version` (module `xtask/src/version.rs`, pure function `next_version(tags: &[&str]) ->
  Result<Version, VersionError>`, reading `git tag --list`) keeps only tags matching
  `^v(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)$` other than `v0.0.0`, and takes the highest by numeric order.
  The parts have no leading zeroes, so every version has exactly one tag spelling; `v0.0.0` (the repository's own
  version) is never a release tag; any other tag (`v0.01.0`, `v00.1.0`, `v0.0.0`, `v1.2`, …) is ignored. No tag gives
  `v0.0.1`. Otherwise it adds one to the last part; a part above 99 becomes 0 and carries into the part before it; a
  carry out of the first part fails with `VersionError::SequenceExhausted` (exit 1). Examples: `v0.0.1 → v0.0.2`,
  `v0.0.99 → v0.1.0`, `v0.99.99 → v1.0.0`, `v99.99.99 →` error. It prints the tag.
- `cargo xtask set-version <x.y.z>` checks that every part is in `0..=99` and has no leading zero (`0.01.0` is
  rejected) and that the version is not `0.0.0`, then rewrites, from the current workspace
  version to the new one: `[workspace.package] version`, the `version` of every internal `[workspace.dependencies]`
  entry (each entry whose `path` is under `crates/`; a path dependency must match its requirement, so both move
  together), the `version` of every workspace-member `[[package]]` entry in `Cargo.lock`, and every
  version-qualified reference `"<member> <from>"` inside a `Cargo.lock` `dependencies` array (Cargo writes that form
  when two packages share a name). Lockfile packages are selected by identity: a `[[package]]` without `source` whose
  name is a workspace member; a registry or git package or reference is never touched, even when its name or version
  matches. This keeps later `--locked` commands passing without network access. It edits the exact strings with
  `toml_edit`, which keeps comments and layout. It fails without writing if the number of rewritten occurrences
  differs from the expected count (1 + internal entries + members); the version-qualified references are not part
  of that count, because their number depends on name collisions, and are validated by the post-stamp check
  instead. It fails after writing if that check, `cargo metadata --locked --offline --no-deps`, fails or reports a
  member whose version is not the stamped one. Because members inherit the version (R10), a member manifest that
  writes its own `version` fails `cargo xtask dag` on the pull request instead of failing `set-version` in the
  release workflow.
- `cargo xtask set-version --check <x.y.z>` does the same in a temporary copy of the workspace (the checkout keeps
  `0.0.0`; nothing is built) and then runs a full `cargo metadata --locked --offline` in the copy, which compares
  the rewritten `Cargo.lock` with every manifest (it needs the crates in the local cache, `cargo fetch --locked`).
  `ci.yml`'s `lint` job runs it with `0.0.1` (spec 11 §8.1), so a change that would break the release stamp fails
  its pull request.
- `cargo xtask tag-version <tag>` prints the version of a release tag (`v0.1.9 → 0.1.9`) and nothing else; any
  other tag (non-canonical, `v0.0.0`) exits 1 with nothing on standard output. The release workflow uses it as the
  one reading of a tag (spec 11 §8.2).
- Only the release workflow (and the later publish job) runs `set-version`, in its own checkout, after
  `next-version`; nothing is pushed back (spec 11 §8 owns the workflow steps). A released `daromadar --version` or
  `tijori --version` prints the stamped version (`CARGO_PKG_VERSION`); a local build prints `0.0.0`. This holds from
  `v0.0.1` on, because the M0 skeleton mains already answer `--version` (§4, binary targets).
- crates.io publishing is not part of the release workflow. It is a later, separate `publish` job (spec 11 §8), gated
  on a `CARGO_REGISTRY_TOKEN` secret and an explicit per-crate allowlist, using the same computed version. R10's
  `publish = false` on `daromadar-*` and `xtask` stays until the owner adds such a crate to that allowlist, which
  changes R10 in the same pull request.

## 5. `clippy.toml`

Rule 1.3 of CLAUDE.md (determinism) is compiler-enforced. The only code allowed to call these methods sits in a module
named `system` (e.g. `system::SystemClock`, `system::OsEntropy`, `system::TokioProcessSpawner`,
`system::env::ProcessEnv`) with `#[allow(clippy::disallowed_methods)]` on the item and a `// SYSTEM:` comment stating
why. Configuration loading reads the environment through `system::env` like everything else.

```toml
allow-unwrap-in-tests = true
allow-expect-in-tests = true
allow-print-in-tests = true

disallowed-methods = [
  { path = "std::time::SystemTime::now",   reason = "inject a Clock (now_ms) so time is deterministic in tests" },
  { path = "std::time::Instant::now",      reason = "inject a Clock; monotonic reads only in `system` modules" },
  { path = "std::time::SystemTime::elapsed", reason = "reads the wall clock; inject a Clock" },
  { path = "std::time::Instant::elapsed",  reason = "reads the monotonic clock; inject a Clock (monotonic reads only in `system` modules)" },
  { path = "jiff::Timestamp::now",         reason = "inject a Clock" },
  { path = "jiff::ZonedDateTime::now",     reason = "inject a Clock" },  # jiff 1.x name of the 0.2 `Zoned`
  { path = "jiff::tz::TimeZone::system",   reason = "time zones come from an explicit IANA name (spec 01 CronExpr::parse); the host zone is read only in a system module" },
  { path = "jiff::tz::TimeZone::try_system", reason = "time zones come from an explicit IANA name (spec 01 CronExpr::parse); the host zone is read only in a system module" },
  { path = "uuid::Uuid::new_v4",           reason = "ids are UUIDv7 from an injected IdGen", allow-invalid = true },  # workspace uuid has no `v4` feature
  { path = "uuid::Uuid::now_v7",           reason = "use the injected IdGen so ids replay deterministically" },
  { path = "uuid::Uuid::new_v7",           reason = "use the injected IdGen (new_v7 draws OS randomness)" },
  { path = "uuid::Timestamp::now",         reason = "inject a Clock" },
  { path = "rand::thread_rng",             reason = "inject Entropy; deterministic in tests, OS CSPRNG in production", allow-invalid = true },  # rand 0.8 line only (age); gone in 0.10
  { path = "rand::rng",                    reason = "inject Entropy", allow-invalid = true },  # rand 0.10 feature `thread_rng`; off in the tree
  { path = "rand::random",                 reason = "inject Entropy", allow-invalid = true },  # thread-local RNG; rand 0.10 feature `thread_rng`
  { path = "rand::random_range",           reason = "inject Entropy", allow-invalid = true },  # rand 0.10 feature `thread_rng`
  { path = "rand::random_iter",            reason = "inject Entropy", allow-invalid = true },  # rand 0.10 feature `thread_rng`
  { path = "getrandom::fill",              reason = "only system::OsEntropy may read the OS CSPRNG" },
  { path = "getrandom::fill_uninit",       reason = "only system::OsEntropy may read the OS CSPRNG" },
  { path = "getrandom::u32",               reason = "only system::OsEntropy" },
  { path = "getrandom::u64",               reason = "only system::OsEntropy" },
  { path = "std::process::Command::new",   reason = "spawn through the injected process-spawner trait (golden transcripts)" },
  { path = "tokio::process::Command::new", reason = "spawn through the injected process-spawner trait", allow-invalid = true },  # tokio feature `process`; off in most crates
  { path = "std::env::var",                reason = "read the environment only in system::env (config loading)" },
  { path = "std::env::var_os",             reason = "read the environment only in system::env" },
  { path = "std::env::vars",               reason = "read the environment only in system::env" },
  { path = "std::env::vars_os",            reason = "read the environment only in system::env" },
  { path = "std::env::home_dir",           reason = "directories are resolved from injected env (§11.6)" },
  { path = "std::env::temp_dir",           reason = "reads TMPDIR; read the environment only in system::env" },
  { path = "std::env::current_dir",        reason = "reads the working directory; read the environment only in system::env" },
  { path = "std::thread::sleep",           reason = "use the injected clock/timer; blocking sleeps stall the runtime" },
  # Until daromadar-tools defines ToolRegistry::new (M2), clippy prints one non-fatal "does not refer to a
  # reachable function" warning for that crate. No `allow-invalid` on purpose: a later rename shows up
  # instead of silently dropping the R12 guard (spec 00 §5).
  { path = "daromadar_tools::ToolRegistry::new", reason = "only the daemon wiring module builds the registry and its PermitMint (R12, spec 14 INV-05)" },
]
```

The `std::env::var_os` … `std::thread::sleep` entries, the `elapsed`, `TimeZone`, `rand::random*`, `temp_dir` and
`current_dir` entries and the `ToolRegistry::new` entry go beyond the brief's list (see Decisions). `elapsed` reads
the clock as surely as `now` does (`SystemTime::UNIX_EPOCH.elapsed()` is a wall-clock read), so both
`std::time` types have their `elapsed` listed; `tokio::time::Instant::elapsed` stays allowed, like
`tokio::time::Instant::now` (below). jiff 1.x names its zoned type `ZonedDateTime` (0.2's `Zoned`); the host time
zone (`TimeZone::system`, `try_system`) is environment input, so zones come from an explicit IANA name. The
`rand::random*` entries carry `allow-invalid = true` because rand's `thread_rng` feature is off in the tree.
`std::env::args` and `args_os` are deliberately not listed: the M0 skeleton mains of `daromadar-cli` and `tijori-cli`
read `args_os()` directly, and clap, which replaces them, reads the arguments inside a dependency where the lint does
not apply. Until `daromadar-tools` defines `ToolRegistry::new` (M2), clippy prints one non-fatal "does not refer to a
reachable function" warning for that crate; the entry deliberately has no `allow-invalid`, so a later rename shows up
as that warning instead of silently dropping the R12 guard. `ToolRegistry::new` is the one disallowed method allowed outside a `system` module: its single
production call site is `crates/daromadar-daemon/src/wiring.rs` (or `src/wiring/`), with
`#[allow(clippy::disallowed_methods)]` and a `// WIRING:` comment; the only other site is the `test_util` module of
`daromadar-tools` (feature `test-util`). R12(b) checks the call sites by text, so a second `#[allow]` elsewhere fails
`cargo xtask dag` even though clippy would accept it. Observed with clippy 0.1.100: a configured path whose crate is
not a dependency of the crate being linted (e.g. `uuid` in `daromadar-relay`) is ignored. A path whose item is
missing because a feature is off (e.g. `uuid::Uuid::new_v4` without uuid's `v4` feature) gives a non-fatal "does not
refer to a reachable function" warning, which `-D warnings` does not turn into an error. Such feature-gated entries
carry `allow-invalid = true`. `allow-print-in-tests = true` lets tests print despite the `print_stdout` /
`print_stderr` deny lints (§4). `tokio::time::Instant::now` is deliberately not listed: spec 06 §6 uses `tokio::time`
under paused test time, which is already deterministic.

## 6. `deny.toml`

`cargo-deny` 0.22 no longer uses the `version` keys, and every licence that is not allowed is denied
[research: deps Q5-cargo-deny]. The file is validated with `cargo deny check` at scaffold; a key the installed
cargo-deny rejects is fixed and the fix recorded in the build log.

```toml
[graph]
targets = [
  "x86_64-apple-darwin",
  "aarch64-apple-darwin",
  "x86_64-unknown-linux-gnu",
  "aarch64-unknown-linux-gnu",
]                     # without this, wasm-only edges (webpki-root-certs) are checked too [research: deps Q2-webpki]
all-features = true   # clippy and xtask dag also run with --all-features
exclude-dev = false

[licenses]
confidence-threshold = 0.93
allow = [
  "MIT",
  "Apache-2.0",
  "Apache-2.0 WITH LLVM-exception",
  "BSD-2-Clause",
  "BSD-3-Clause",
  "ISC",
  "Unicode-3.0",
  "Zlib",
  "CC0-1.0",
]
# OR-expressions pass when one side is allowed: "Unlicense OR MIT" (jiff, memchr, aho-corasick), "Apache-2.0 OR BSL-1.0"
# (ryu), "MIT OR Apache-2.0 OR LGPL-2.1-or-later" (r-efi), "Apache-2.0 OR GPL-2.0-only" (self_cell)
# [research: deps Q2-license-sweep]. GPL/LGPL/AGPL-only, BUSL-1.1, SSPL-1.0, MPL-2.0 and 0BSD are denied by omission;
# R11 forbids exceptions for them (MPL-2.0 only as a named, reasoned exception; 0BSD never, because owner decision
# D9 accepts it for vendored front-end assets only, checked by `cargo xtask asset-licences`).

# Per-crate exceptions: add ONLY if the crate appears in the resolved graph, each with a reason.
# reason: CA bundle data; licence moved from MPL-2.0 to CDLA-Permissive-2.0 [research: deps Q2-webpki].
# Expected absent: sqlx uses native roots; rustls-platform-verifier pulls webpki-root-certs only on wasm32.
# [[licenses.exceptions]]
# name = "webpki-roots"
# allow = ["CDLA-Permissive-2.0"]
# [[licenses.exceptions]]
# name = "webpki-root-certs"
# allow = ["CDLA-Permissive-2.0"]

# ring 0.17.14 declares "Apache-2.0 AND ISC" and passes the allowlist [research: deps Q2-license-sweep]. If the
# version resolved at scaffold declares an "OpenSSL" term, add an exception for ring alone with this reason.

[licenses.private]
ignore = false        # our own crates are checked too (they are MIT OR Apache-2.0)

[bans]
multiple-versions = "warn"
wildcards = "deny"
allow-wildcard-paths = true
highlight = "all"
deny = [
  # ---- one TLS / crypto provider: ring [research: deps Q2-openssl-paths] ----
  { crate = "openssl-sys",     reason = "rustls with ring only" },
  { crate = "openssl",         reason = "rustls with ring only" },
  { crate = "native-tls",      reason = "rustls with ring only" },
  { crate = "aws-lc-rs",       reason = "single provider: ring; reqwest/fred/rcgen defaults pick aws-lc-rs" },
  { crate = "aws-lc-sys",      reason = "C build of aws-lc; single provider: ring" },
  { crate = "aws-lc-fips-sys", reason = "OpenSSL licence term; FIPS not used" },
  { crate = "ring", deny-multiple-versions = true, reason = "exactly one ring" },
  { crate = "rustls", deny-multiple-versions = true, reason = "one rustls, one installed CryptoProvider" },
  # ---- replaced or unmaintained ----
  { crate = "chrono",     use-instead = "jiff", wrappers = ["cedar-policy-core"], reason = "RUSTSEC-2026-0543 unmaintained [research: deps Q6-chrono]; only cedar-policy-core may use it (its default datetime feature, always on in cedar-policy 4.15.0)" },
  { crate = "chrono-tz",  use-instead = "jiff", reason = "chrono-bound" },
  { crate = "fred",       use-instead = "redis", reason = "MIT, no release or commit since 2025-02-27 [research: deps Q2-fred-license]" },
  { crate = "saffron",    reason = "licence field non-standard, depends on chrono [research: deps Q7-support-crates]" },
  { crate = "totp-rs",    reason = "own RFC 6238 implementation in tijori-core (spec 04)" },
  { crate = "hnsw_rs",    reason = "no deletion, hard-coded seed; own HNSW in nuqta-hnsw [research: vector Q1a, Q1e]" },
  # ---- licence traps ----
  { crate = "dirs",       reason = "pulls option-ext (MPL-2.0); directories computed in daromadar-types [research: deps Q2-webpki]" },
  { crate = "dirs-sys",   reason = "pulls option-ext (MPL-2.0)" },
  { crate = "directories", reason = "pulls dirs-sys/option-ext (MPL-2.0)" },
  { crate = "option-ext", reason = "MPL-2.0" },
  { crate = "dot-parser", reason = "GPL-2.0-or-later (petgraph feature dot_parser)" },
  # ---- native code / binary downloads ----
  { crate = "fastembed",  reason = "ONNX Runtime has no Intel-mac binaries since 1.24 [research: vector Q3a]" },
  { crate = "ort",        reason = "C++ ONNX Runtime" },
  { crate = "ort-sys",    reason = "C++ ONNX Runtime" },
  { crate = "hf-hub",     reason = "0.4/0.5 default native-tls, 1.0 pulls aws-lc-rs; nuqta-embed uses an injected Fetcher [research: vector Q4g]" },
  { crate = "onig_sys",   reason = "C Oniguruma; tokenizers uses fancy-regex [research: vector Q4f]" },
  { crate = "model2vec-rs", reason = "forces tokenizers/esaxx_fast (C++); StaticEmbedder re-implements it (spec 02) [research: vector Q4f]" },
  { crate = "intel-mkl-src",  reason = "C/Fortran binary; candle without mkl" },
  { crate = "accelerate-src", reason = "candle without accelerate" },
  # ---- DAG wrappers (§3.3) ----
  { crate = "sqlx",          wrappers = ["zaamin-pg", "nuqta-pg", "silsila-pg", "tijori-pg", "daromadar-store-pg"], reason = "DB I/O only in pg adapters" },
  { crate = "redis",         wrappers = ["zaamin-valkey"], reason = "Valkey I/O only in zaamin-valkey" },
  { crate = "redb",          wrappers = ["nuqta-redb", "silsila-redb", "tijori-redb"], reason = "file DB only in redb adapters" },
  { crate = "qdrant-client", wrappers = ["nuqta-qdrant"], reason = "Qdrant only in nuqta-qdrant" },
  { crate = "tonic",         wrappers = ["qdrant-client"], reason = "gRPC only under the Qdrant adapter; OTLP is http-proto" },
  { crate = "bollard",       wrappers = ["daromadar-sandbox"], reason = "container API only in the sandbox driver" },
  { crate = "rmcp",          wrappers = ["daromadar-mcp", "xtask"], reason = "MCP SDK behind our own traits; the sandbox's MCP client is hand-written (spec 06); xtask: probe server only" },
  { crate = "reqwest",       wrappers = ["daromadar-egress", "daromadar-otel", "daromadar-cli", "opentelemetry-otlp", "opentelemetry-http"], reason = "HTTP clients only where named; opentelemetry-http is otlp's reqwest-blocking-client transport" },
  { crate = "axum",          wrappers = ["daromadar-console", "daromadar-mcp", "xtask"], reason = "HTTP servers only where named; xtask: probe server only" },
  { crate = "cedar-policy",  wrappers = ["daromadar-policy"], reason = "policy engine behind daromadar-policy" },
  { crate = "candle-core",   wrappers = ["nuqta-embed", "candle-nn", "candle-transformers"], reason = "inference only in nuqta-embed" },
  { crate = "keyring",       wrappers = ["tijori-cli", "daromadar-daemon"], reason = "OS keychain only at composition roots" },
  { crate = "rpassword",     wrappers = ["tijori-cli", "daromadar-cli"], reason = "terminal prompts only in CLIs" },
  { crate = "age",           wrappers = ["tijori-core"], reason = "age key slot (optional feature)" },
  { crate = "cargo_metadata", wrappers = ["xtask"], reason = "tooling only" },
]
# Duplicate RustCrypto lines forced by age 0.12 (chacha20poly1305 ^0.10, hkdf ^0.12, hmac ^0.12, sha2 ^0.10, rand ^0.8)
# while sqlx-postgres 0.9 needs the 0.11/0.13/0.10 lines [research: deps Q1-rustcrypto].
skip = [
  { crate = "chacha20poly1305:<0.11", reason = "age 0.12" },
  { crate = "hkdf:<0.13",             reason = "age 0.12" },
  { crate = "hmac:<0.13",             reason = "age 0.12" },
  { crate = "sha2:<0.11",             reason = "age 0.12" },
  { crate = "rand:<0.10",             reason = "age 0.12; must resolve >= 0.8.6 (RUSTSEC-2026-0097)" },
]

[sources]
unknown-registry = "deny"
unknown-git = "deny"
allow-registry = ["https://github.com/rust-lang/crates.io-index"]
allow-git = []

[advisories]
unmaintained = "all"   # 0.22 defaults to "workspace"; "all" flags transitive chrono/humantime/paste [research: deps Q5-cargo-deny]
unsound = "all"
yanked = "deny"
# Every entry needs an id, a reason and an expiry (review) date (key name per the installed cargo-deny).
ignore = [
  { id = "RUSTSEC-2026-0543", reason = "chrono (unmaintained) reaches the tree only through cedar-policy-core's default datetime feature, which cedar-policy 4.15.0 always enables; the bans wrapper keeps every other path out; review by 2027-06-01 or when a cedar release makes chrono optional" },
  { id = "RUSTSEC-2024-0436", reason = "paste (unmaintained, archived, no patched version; proc-macro only) is a normal dependency of gemm 0.19 (candle-core) and tokenizers 0.23, both under nuqta-embed features candle/model2vec; review by 2027-06-01 or when candle/tokenizers move to pastey" },
]
```

`multiple-versions` stays `"warn"` (resolution B1). The `skip` entries document that these duplicates are known and
why; they come from the optional `age` feature, which only `tijori-cli` and (through `daromadar-daemon/age`)
`daromadar-cli` enable (resolution B4), and `all-features = true` makes cargo-deny see them in every run. They are
removed when `age` moves to the 0.11 RustCrypto line. The setting is revisited once, after the first real
`Cargo.lock` exists: if the duplicate list is short and stable, it moves to `"deny"` with the `skip` list kept.

The `[licenses]` allowlist covers Rust crates only and does not list `0BSD`. Vendored front-end files (htmx 2.0.11 and
its SSE extension, 0BSD) are outside cargo-deny's view. Owner decision D9 accepts 0BSD for those files only; they are
listed in the root `THIRD-PARTY` notice and checked by `cargo xtask asset-licences` (§9.1, spec 09 §4.4). A Rust
crate under 0BSD is still denied.

## 7. `rust-toolchain.toml` and MSRV

```toml
[toolchain]
channel = "1.100.1"
components = ["rustfmt", "clippy", "llvm-tools-preview"]
profile = "minimal"
```

- Development and CI build with the pinned toolchain (the dev machine has rustc 1.100.1, without clippy, rustfmt or
  llvm-tools installed [research: deps Q0-msrv]; rustup installs the listed components on first use).
- `rust-version = "1.94"` is the declared MSRV. `cargo xtask verify --full` runs `cargo +1.94 check --workspace
  --all-targets --all-features --locked` (the 1.94 toolchain is installed by `cargo xtask install-tools`); CI runs the
  same command where spec 11 §8 schedules it. Cargo 1.94 does not know the `[workspace.lints.cargo]` table of §4, so
  that check prints a harmless warning "unused manifest key `lints.cargo` (may be supported in a future version)"
  once per manifest (34 at M0: the root and every member); this is expected and does not fail the check.
  Clippy's `incompatible_msrv` lint reads `rust-version` and flags
  std APIs newer than 1.94. Consequence: `f32::algebraic_*` (stable since 1.98 [research: vector Q8c]) is not used;
  nuqta's f32 kernels keep deterministic multi-accumulator loops and the MSRV stays 1.94 (resolution B1).
  `std::simd` is nightly-only and is not used [research: vector Q8a].
- Tools installed outside the workspace: `cargo-deny` (0.22.2 needs rustc 1.95), `cargo-llvm-cov`, `cargo-nextest`
  (§12).

## 8. `.config/nextest.toml` and tier conventions

The full text of `.config/nextest.toml` (profiles `default`, `slow`, `integration`, JUnit output read by
`cargo xtask test-budget`, the `containers` and `live` test groups) is spec 11 §5.2; it is not repeated here. The
conventions every crate follows:

- FAST tier: `cargo nextest run --workspace --lib` (profile `default`); filter `not test(/::slow::/)`.
- SLOW tier: same binaries, `--profile slow`. Slow tests live in a module named `slow` inside the crate's
  `#[cfg(test)]` tree, so their names contain `::slow::`; never `#[ignore]`.
- INTEGRATION tier: one target per crate, `tests/integration/main.rs` (target `integration`), with submodules per
  backend (§1 per-crate layout); container tests in modules named `containers`, live vendor-CLI or paid-API tests in
  modules named `live` (excluded by the profile default filter; selected only with `--ignore-default-filter -E
  'test(/(^|::)live::/)'`, spec 11 §5.2).
- Integration targets skip themselves unless their variable is set. Spec 11 §5.3 is the single list of variables
  (`DAROMADAR_IT_PG_URL`, `DAROMADAR_IT_QDRANT_URL`, `DAROMADAR_IT_VALKEY_URL`, `DAROMADAR_IT_CLICKHOUSE_URL`,
  `DAROMADAR_IT_OTLP_URL`, `DAROMADAR_IT_DOCKER_HOST`, `DAROMADAR_IT_MODELS_DIR`, `DAROMADAR_IT_LIVE_PROVIDERS`, …);
  `DAROMADAR_IT_REQUIRED=1` turns a skip into a failure (brief §11). redb integration tests need no variable: they
  always run, in a temp dir.
- Security tests named by spec 14 (`SEC-*`) live in a module or file with a `redteam` path component (under
  `crates/*/src/`, `crates/*/tests/` or `xtask/src/`; in a binary crate, in `src/lib.rs`'s tree, §2) and their
  function names start with the lowercase id (`sec_dsp_03_…`), so `cargo xtask invariants` can find them and the
  selector `test(/(^|::)redteam::/)` (spec 11 §5.1, which owns it) matches them in both the fast and the integration
  tier.
- Integration tests that need the built `daromadar` binary (`CARGO_BIN_EXE_daromadar`: the crash matrix and the M2
  acceptance scenario) live in `daromadar-cli`'s integration target, the only package that gets that variable
  (resolution A12).

## 9. `cargo xtask`

### 9.1 Subcommands

xtask is tooling: it may spawn processes and open sockets (`#![allow(clippy::disallowed_methods)]` at its library and
binary roots with a comment), it is outside the closure rules (R2, R3, R9 do not list it; R1 checks its one workspace
edge, row 33, and R7 and R10 apply), and its coverage gate is `None`. All subcommands and their unit tests are in
`xtask/src/lib.rs`'s module tree; `src/main.rs` only parses arguments and calls into it (§2 "binary"). Spec 11 owns
each subcommand's milestone and the order inside `verify`.

| subcommand | does | owner |
|---|---|---|
| `dag [--target <triple>]… [--json]` | rules R1–R12 (§3) | this spec |
| `coverage fast\|merged\|ratchet --input <lcov>` | per-crate line coverage gates (§9.2) | spec 11 §6 |
| `test-budget [--max-ms] [--total-s]` | per-test and total fast-tier time budget from nextest JUnit | spec 11 §5.2 |
| `verify [--ci] [--full] [--release]` | the per-task loop (§14); `--full` (the full local gate; spec 11 §7) adds slow, integration, merged coverage, the MSRV check (§7) and the planted-violation check (§Tests); `--release` the release feature check (§3.4) | spec 11 §7 |
| `invariants [--milestone <Mn>] [--listed]` | parses `INV-NN` and `SEC-*` ids from `specs/14-THREAT-MODEL.md` and checks them against `xtask/redteam.toml`; fails if a required `SEC` id has no test in a `redteam` path component under `crates/*/src/`, `crates/*/tests/` or `xtask/src/` (spec 11 §10.3) whose name starts with the lowercase id | spec 11 §10.3, spec 14 |
| `asset-licences` | checks `crates/daromadar-console/assets/VENDORED.toml` licences against the D9 rule and the `THIRD-PARTY` notice | spec 09 §4.4 |
| `lint-deploy` | text checks on `deploy/compose.yaml` and its templates | spec 10 §4 |
| `images pin` | resolves and writes image digests into `deploy/compose.yaml` | spec 10 §4 |
| `ci-images --check` | CI image pins current | spec 11 |
| `schema-snapshot` | `daromadar` schema snapshot for migration review | spec 13 |
| `fixtures {scrub\|check}` | fixture scrubbing and freshness | spec 11 §9 |
| `probes {list [--check]\|server [--log <file>] [--token-file <file>] [--port <n>] [--allowed-origin <origin>]…\|run [<group>] [--only <id>]… [--milestone <id>] [--max-turns <n>] [--data-dir <dir>] [--cli-bin <file>] [--model <model>] [--dry-run]}` | live-probe registry (build step P); `run` refuses past the per-milestone turn cap (default 40, resolution B15); `run --dry-run` spawns nothing | spec 11 §3.1, §3.2 |
| `it-setup`, `it-clean` | integration databases and roles; with `DAROMADAR_IT_MODELS_DIR` set, the pinned embedding-model cache (download, then size and SHA-256 check; row 33) | spec 11 §5.3 |
| `next-version` | prints the next release tag from the existing tags (§4.1) | §4.1, spec 11 §8 |
| `tag-version <tag>` | prints the version of a canonical release tag, exit 1 for any other tag (§4.1) | §4.1, spec 11 §8 |
| `set-version [--check] <x.y.z>` | stamps the workspace version, internal dependency requirements and member lock entries (§4.1); `--check` stamps a temporary copy and checks its lockfile instead | §4.1, spec 11 §8 |
| `install-tools` | cargo-deny, cargo-llvm-cov, cargo-nextest at the §12 versions, and the 1.94 toolchain for the MSRV check | spec 11 §3.1 |

`verify` always runs `asset-licences` next to `cargo deny`, and `lint-deploy` and `invariants` after `dag` (order per
spec 11 §7.1). `asset-licences` applies the D9 rule: every `VENDORED.toml` entry names a licence that is `0BSD` or one
of the §6 `deny.toml` allowlist licences, and has a matching entry in the root `THIRD-PARTY` notice; otherwise it
exits 1 naming the file.

### 9.2 Coverage

Commands, LCOV input and the ratchet file are spec 11 §6.3: `cargo llvm-cov nextest --workspace --lib --no-report`,
`cargo llvm-cov report --lcov`, then `cargo xtask coverage fast --input target/coverage/fast.lcov`. xtask attributes
each LCOV `SF:` record to the crate whose `crates/<name>/src/` contains it and sums `LH`/`LF` per crate, then fails if
any active crate is below its gate. A single aggregate `--fail-under-lines` is not used because it would let one
well-covered crate hide another [research: deps Q5-llvm-cov-nextest]. Files matching `src/system\.rs` or `src/system/`
are excluded from the fast gate and measured in the merged report.

- `Fast95` (fast tier alone, ≥ 95 % lines; brief §11 "every crate that runs without external services"):
  `zaamin-core`, `nuqta-core`, `nuqta-hnsw`, `nuqta-embed`, `nuqta-redb`, `silsila-core`, `silsila-redb`,
  `tijori-core`, `tijori-redb`, `daromadar-types`, `daromadar-audit`, `daromadar-otel`, `daromadar-policy`,
  `daromadar-memory`, `daromadar-egress`, `daromadar-sandbox`, `daromadar-relay` (lib target; its `system` socket
  module excluded), `daromadar-tools`, `daromadar-mcp`, `daromadar-providers`, `daromadar-runtime`,
  `daromadar-console`.
- redb adapters are in `Fast95` because redb 5 ships `backends::InMemoryBackend` [research: deps Q3-redb]: their
  contract tests run in the fast tier on the in-memory backend and in the integration tier on a temp file.
- `Ratchet` (merged fast + integration, reported and never allowed to drop): `zaamin-pg`, `zaamin-valkey`,
  `nuqta-pg`, `nuqta-qdrant`, `silsila-pg`, `tijori-pg`, `tijori-cli`, `daromadar-store-pg`, `daromadar-daemon`,
  `daromadar-cli`, and all `system` modules.
- `None`: `xtask`.
- `nuqta-core` and `nuqta-hnsw` are built with `opt-level = 2` in test builds (§4 profiles). Their `Fast95`
  measurement stays valid: rustc's source-based coverage (`-C instrument-coverage`, used by cargo-llvm-cov) places
  its counters and region map before LLVM optimisation, and unused functions are still emitted as zero-count records.
  **Probe:** when `m3-nuqta-core` closes, run the fast-tier coverage of both crates once at `opt-level = 0` and once at
  `opt-level = 2` (the M0 skeletons have no lines or tests to measure, so the probe cannot run at scaffold). The
  `opt-level = 0` run needs a coverage-only profile in the root manifest, `[profile.coverage-o0]` with
  `inherits = "dev"` and `package.nuqta-core.opt-level = 0` (same for `nuqta-hnsw`), selected with
  `cargo llvm-cov nextest --cargo-profile coverage-o0` (forwarded to cargo's `--profile`). A flag or a variable does
  not work, as observed with cargo 1.100.1 and cargo-llvm-cov 0.9.2 on 2026-11-30: cargo-llvm-cov has no `--config`, a
  `cargo --config '…'` placed before an external subcommand (`llvm-cov`, `nextest`) is not passed on to it, and
  `CARGO_PROFILE_DEV_PACKAGE_NUQTA_CORE_OPT_LEVEL=0` leaves the package at `opt-level = 2`. If per-crate line coverage
  differs by more than 0.5 percentage points, spec 11 §6.3's fast coverage commands use that profile and the slow
  tier keeps the optimised one.
- `COVERAGE_EXEMPT_FILES` in xtask lists any further file with a reason. Expected entries:
  `crates/nuqta-embed/src/candle_bert.rs` and `crates/nuqta-embed/src/static_embedder.rs` (feature-gated model
  runners, checked against real model files in the integration tier; spec 02 §20.4). No others.

## 10. `canon` — canonical binary encoding (normative)

`daromadar-types::canon` is the only encoding daromadar hashes, signs or MACs (audit entries, checkpoints, call
digests, grant digests, control-row MACs). `serde_json` output is never hashed directly. tijori-core defines its own AAD encoding
(spec 04) because engines cannot depend on `daromadar-types`; it should use the same layout under its own magic.

### 10.1 Layout

```text
encoding      = magic version domain-field *field
magic         = %x44.52.43.4E                       ; "DRCN"
version       = %x01
domain-field  = %x00 len:u32be domain               ; tag 0 is reserved for the domain label
field         = tag:u8 len:u32be value              ; tag 1..=255, strictly increasing, each tag at most once
domain        = 1*64( %x61-7A / %x30-39 / "." / "_" / "-" )   ; e.g. "daromadar.audit.entry.v1"
```

A field whose `Option` is `None` is omitted; `Some(empty)` is present with `len = 0`, so the two never collide.
Maximum total size 16 MiB (`CanonError::TooLarge`). The size budget is checked while values are encoded, before a
`Set` or `Map` is sorted, so a `Set` or `Map` that is both too large and has a duplicate fails with `TooLarge`, not
`DuplicateElement` or `DuplicateKey`. Only the error differs; no accepted value encodes differently.

### 10.2 Value encodings

| type | value bytes | len |
|---|---|---|
| `Bool` | `0x00` / `0x01` | 1 |
| `U32` | big-endian | 4 |
| `U64` | big-endian | 8 |
| `I64` | big-endian two's complement (timestamps `EpochMs`) | 8 |
| `Bytes` | raw | n |
| `Str` | UTF-8 bytes, no normalisation | n |
| `Uuid` | 16 bytes, RFC 9562 byte order | 16 |
| `Digest` | 32 bytes | 32 |
| `Record` | nested `domain-field *field` (no magic/version) | n |
| `List<T>` | `count:u32be` then per element `len:u32be bytes` in the given order | n |
| `Set<T>` | as `List`, elements sorted by encoded bytes (lexicographic; a prefix sorts first); duplicate → `DuplicateElement` | n |
| `Map<K,V>` | `count:u32be` then per entry `klen:u32be k vlen:u32be v`, sorted by key bytes; duplicate → `DuplicateKey` | n |
| `Json` | `jv` below | n |

```text
jv = %x00                                  ; null
   / %x01 / %x02                           ; false / true
   / %x03 i64be                            ; number with as_i64() = Some
   / %x04 u64be                            ; number with as_i64() = None, as_u64() = Some
   / %x05 f64-bits-be                      ; any other number; -0.0 encoded as +0.0
   / %x06 len:u32be utf8                   ; string
   / %x07 count:u32be *jv                  ; array, in order
   / %x08 count:u32be *(klen:u32be key jv) ; object, sorted by key UTF-8 bytes
```

### 10.3 Rust API

```rust
pub mod canon {
    pub const MAGIC: [u8; 4] = *b"DRCN";
    pub const VERSION: u8 = 1;
    pub const MAX_LEN: usize = 16 * 1024 * 1024;

    #[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
    #[non_exhaustive]
    pub enum CanonError {
        #[error("tag order: {next} after {prev}")] TagOrder { prev: u8, next: u8 },
        #[error("tag 0 is reserved")]               ReservedTag,
        #[error("invalid domain label")]            BadDomain,
        #[error("encoding exceeds MAX_LEN")]        TooLarge,
        #[error("duplicate set element")]           DuplicateElement,
        #[error("duplicate map key")]               DuplicateKey,
        #[error("truncated input")]                 Truncated,
        #[error("bad magic")]                       BadMagic,
        #[error("unsupported version {0}")]         UnsupportedVersion(u8),
    }

    pub enum Value<'a> {
        Bool(bool), U32(u32), U64(u64), I64(i64),
        Bytes(&'a [u8]), Str(&'a str), Uuid(uuid::Uuid), Digest(&'a [u8; 32]),
        Record(Record), List(Vec<Value<'a>>), Set(Vec<Value<'a>>),
        Map(Vec<(Value<'a>, Value<'a>)>), Json(&'a serde_json::Value),
    }

    pub struct Record { /* encoded domain-field + fields */ }

    pub struct Encoder { /* buf: Vec<u8>, last_tag: u8 */ }
    impl Encoder {
        pub fn new(domain: &str) -> Result<Self, CanonError>;
        pub fn field(&mut self, tag: u8, v: Value<'_>) -> Result<&mut Self, CanonError>;
        pub fn opt_field(&mut self, tag: u8, v: Option<Value<'_>>) -> Result<&mut Self, CanonError>;
        pub fn finish(self) -> Vec<u8>;          // prepends MAGIC + VERSION
        pub fn finish_record(self) -> Record;    // for nesting
    }

    pub trait Canonical {
        const DOMAIN: &'static str;
        fn encode(&self, e: &mut Encoder) -> Result<(), CanonError>;
    }
    pub fn to_bytes<T: Canonical>(v: &T) -> Result<Vec<u8>, CanonError>;
    pub fn digest<T: Canonical>(v: &T) -> Result<[u8; 32], CanonError>;   // SHA-256(to_bytes(v))
    pub fn sha256(bytes: &[u8]) -> [u8; 32];

    /// Generic view for tests, fuzzing and the audit verifier's diagnostics.
    pub struct Decoded { pub domain: String, pub fields: Vec<(u8, Vec<u8>)> }
    pub fn decode(bytes: &[u8]) -> Result<Decoded, CanonError>;
}
```

### 10.4 Domains and versioning

Each owning spec defines its domain constants and tag tables with this API: spec 08 `daromadar.audit.entry.v1`,
`daromadar.audit.checkpoint.v1` (and its other audit domains); spec 16 `daromadar.call.digest.v1` with one
`daromadar.binding.<variant>.v1` record domain per `ResourceBinding` variant; spec 07 `daromadar.grant.v1`,
`daromadar.policy-version.v1` (row digest) and `daromadar.control-mac.v1` (the MAC envelope of §15.5); spec 13
§6.10 the control-row digests `daromadar.approval-decision.v1`, `daromadar.schedule.v1` and `daromadar.skill.v1`; spec
13 §6.11 the authentication-row digests `daromadar.api-token.v1`, `daromadar.console-session.v1`,
`daromadar.console-credential.v1` and the envelope `daromadar.auth-mac.v1` (implemented in §15.7); spec 05 the provider
digests `daromadar.provider.argv.v1`, `daromadar.provider.baseline.v1`, `daromadar.provider.config.v1`,
`daromadar.provider.system-prompt.v1` and `daromadar.provider.terms.v1` (spec 05 §4.4). Every
domain uses `Encoder::new(domain)` (the label is tag 0), numbers its fields from tag 1, writes optional fields with
`opt_field` (omitted when `None`), and encodes JSON only as `Value::Json` (`jv`). There is no second JSON or frame
encoding in the workspace. Adding, removing or retyping a field creates a new domain suffix (`.v2`); old domains stay
decodable for verification. Tags are never reused within a domain.

### 10.5 Determinism requirements

`serde_json` must not have `arbitrary_precision` anywhere in the shipped binary (R9), so every JSON number is i64,
u64 or f64. `serde_json::Value` cannot hold duplicate object keys; code that accepts raw JSON text with duplicate keys
rejects it before building a `Value` (spec 16).

A domain may restrict what it accepts (spec 08 rejects floats in audit payloads with `PayloadNotCanonical`; spec 16
rejects floats in normalised tool arguments). Such a rule is a validation step in the owning crate before encoding;
it never changes the bytes `canon` produces. Values with no canon type of their own use the next wider one: a `u16`
(for example `TaintSet` bits, §15.1) is encoded as `U32`.

### 10.6 Test vectors (`crates/daromadar-types/testdata/canon/*.hex`)

| id | input | hex | SHA-256 |
|---|---|---|---|
| V1 | `Encoder::new("test.empty")` | `4452434E01000000000A746573742E656D707479` (20 B) | `00d6c30266ca7e9d7458b841b87b726d383743183711c01e0d46f0d70326cd99` |
| V2 | `"test.fields"`: 1 `U64(1)`, 2 `Str("a")`, 3 `Bool(true)`, 4 `Bytes(&[])` | `4452434E01000000000B746573742E6669656C6473010000000800000000000000010200000001610300000001010400000000` (51 B) | `dd54802addcac2463e43b7b190f40a87185ec55ea190c30bcef757a1324de61a` |
| V3 | V2 with field 4 omitted (`None`) | `4452434E01000000000B746573742E6669656C647301000000080000000000000001020000000161030000000101` (46 B) | `68574eeb658e25c89ef149b458b4395f4e3bba34b84e3bda15cf483d7021d81c` |
| V4 | `"test.json"`: 1 `Json({"b":1,"a":[true,null]})` | `4452434E010000000009746573742E6A736F6E010000001F08000000020000000161070000000202000000000162030000000000000001` (55 B) | `bbbf1185ca5a25bff26c96552cdb34a77db8fd0d72bbabb699b25951ae19d802` |
| V5 | `"test.set"`: 1 `Set([Str("b"), Str("a")])` | `4452434E010000000008746573742E736574010000000E0000000200000001610000000162` (37 B) | `e617515f80343383d97726d8224df2afb73d1eb596b30117aafa095296c933ea` |

Required properties: V4 is identical for `{"a":[true,null],"b":1}`; V5 is identical for input order `["a","b"]`;
V2 ≠ V3. Error vectors: field 2 then field 1 → `TagOrder { prev: 2, next: 1 }`; tag 0 → `ReservedTag`; domain `""`,
`"Test"` or 65 bytes → `BadDomain`; `Set([Str("a"), Str("a")])` → `DuplicateElement`; `decode` of V1 truncated by
one byte → `Truncated`; first byte changed → `BadMagic`; version `0x02` → `UnsupportedVersion(2)`. Properties
(proptest): `decode(finish(e))` returns the written fields; any two distinct field lists produce distinct bytes.

## 11. Conventions

### 11.1 Time
Domain timestamps are `i64` milliseconds since the Unix epoch (`EpochMs(i64)` newtype in each core); durations are
`u64` ms. `chrono` is not used (RUSTSEC-2026-0543) [research: deps Q6-chrono]; `jiff` where calendars or time zones
are needed; `croner` with feature `jiff` for cron. sqlx has no jiff feature, and PostgreSQL columns are `BIGINT` ms, so
neither the sqlx `time` nor `chrono` feature is enabled. Each engine core defines its own clock; daromadar defines one
in `daromadar-types`; `daromadar-daemon` adapts one `system::SystemClock` to all of them:

```rust
pub trait Clock: Send + Sync + 'static {
    fn now_ms(&self) -> i64;
}
#[cfg(any(test, feature = "test-util"))]
pub struct SimulatedClock { /* AtomicI64 */ }
#[cfg(any(test, feature = "test-util"))]
impl SimulatedClock {
    pub fn new(start_ms: i64) -> Self;
    pub fn set_ms(&self, ms: i64);
    pub fn advance_ms(&self, delta_ms: u64);
}
```

PostgreSQL adapters compare lease expiries against the database clock,
`(extract(epoch from clock_timestamp())*1000)::bigint`, never the worker clock.

### 11.2 Ids and entropy
UUIDv7 from an injected generator, wrapped in newtypes, serialized as lowercase hyphenated strings:

```rust
pub trait IdGen: Send + Sync + 'static {
    fn new_id(&self) -> uuid::Uuid;              // v7
}
pub trait Entropy: Send + Sync + 'static {
    fn fill(&self, buf: &mut [u8]);
}
// daromadar-types: define_id!(RunId); expands to
// #[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)] pub struct RunId(uuid::Uuid);
// with Display (hyphenated lowercase), FromStr, serde as string, From<Uuid>, as_uuid().
```

`daromadar-types` defines the `Entropy` trait but no OS-backed implementation: it has no `getrandom` dependency
(row 17). The production `Entropy` of the daromadar crates is `system::OsEntropy` in the composition root
`daromadar-daemon` (row 31), which reads the OS CSPRNG (`getrandom::fill`) and is handed to every crate that needs
entropy; the engines' own cores carry theirs (`zaamin_core::system::OsEntropy`, spec 01; tijori-core's
`system::OsEntropy`, spec 04). Deterministic generators exist only under
`cfg(any(test, feature = "test-util"))` and R8 keeps that feature out of shipped binaries. Key material (vault master
key, DEKs, nonces) always comes from `Entropy`, so production keys come from the OS CSPRNG [consult: codex P1
specs/00]. No workspace crate depends on `rand` directly in v1; seeded randomness for HNSW levels and tests uses an
in-house SplitMix64/xoshiro generator so results do not change when a `rand` release changes `StdRng`.

### 11.3 Errors
`thiserror` enum per crate, `#[non_exhaustive]`. Messages never contain secret material, prompt text or tool
output; secrets are named only by `vault://` handle. `daromadar-types` provides the kind used for API status mapping:

```rust
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    InvalidInput, NotFound, Conflict, Unauthenticated, PermissionDenied,
    Sealed, QuotaExhausted, Unavailable, Timeout, Indeterminate, Internal,
}
pub trait HasErrorKind { fn kind(&self) -> ErrorKind; }
```

Engines do not use `ErrorKind`; daromadar crates map engine errors at their boundary.

### 11.4 Async
`tokio` everywhere. Traits used as `Arc<dyn Trait>` (stores, harnesses, drivers) use `#[async_trait]`; generic-only
traits use native `async fn`. Each owning spec states which one per trait. CPU-heavy or blocking work (Argon2id,
candle inference, redb transactions, OTel provider shutdown) runs in `tokio::task::spawn_blocking`.

### 11.5 PostgreSQL
One schema per crate family (`zaamin`, `nuqta`, `silsila`, `tijori`, `daromadar`); each adapter creates and migrates
only its own schema with `<schema>._migrations`. Timestamps `BIGINT` ms, ids `UUID`, JSON `JSONB`. No compile-time
query macros; runtime `sqlx::query` with binds, covered by integration tests. Roles `daromadar_owner` (migrations) and
`daromadar_app` (DML). Minimum PostgreSQL 16. **Probe:** whether sqlx 0.9's `Migrator` can use a per-schema table
name; if not, each adapter runs a 50-line migrator of its own (ordered embedded SQL + `<schema>._migrations`) and the
`migrate` feature is dropped. Spec 13 owns `daromadar.*` DDL; engine specs own theirs. Engine migrations create no
roles and no grants: `daromadar_app`'s privileges on the engine schemas come from spec 13 §4.3's generic grant rule,
run by the daromadar migration orchestrator as `daromadar_owner` (resolution A14).

### 11.6 Configuration and directories
Files: `daromadar.toml`, `policy.toml`, `routing.toml`, `skills/<name>/SKILL.md`. Directories are computed by
`daromadar_types::paths::resolve(os, &env)` from injected environment values (no `dirs`/`directories` crates). This
is the only resolver for daromadar: the CLI and the daemon (spec 10 §9.1) both call it. (`tijori-cli` is an engine
binary and resolves its own paths, spec 04.)

```rust
pub enum Os { MacOs, Linux }
pub trait EnvSource { fn get(&self, key: &str) -> Option<std::ffi::OsString>; }
pub struct Dirs { pub config: PathBuf, pub data: PathBuf, pub state: PathBuf, pub logs: PathBuf }
pub fn resolve(os: Os, env: &dyn EnvSource) -> Result<Dirs, PathsError>;   // PathsError::{NoHome, RelativePath{var}}
```

| | macOS | Linux |
|---|---|---|
| config | `$HOME/Library/Application Support/daromadar/` | `$XDG_CONFIG_HOME/daromadar` (default `$HOME/.config/daromadar`) |
| data | same as config | `$XDG_DATA_HOME/daromadar` (default `$HOME/.local/share/daromadar`) |
| state | same as config | `$XDG_STATE_HOME/daromadar` (default `$HOME/.local/state/daromadar`) |
| logs | `$HOME/Library/Logs/daromadar/` | `<state>/logs` |

Relative `XDG_*` values are ignored (fall back to the default). Overrides, read only through `EnvSource`, in order of
precedence (highest first):

| variable | effect |
|---|---|
| `DAROMADAR_CONFIG_DIR`, `DAROMADAR_DATA_DIR`, `DAROMADAR_LOG_DIR` | replace that one directory (operators, packaging, tests) |
| `DAROMADAR_HOME` | config, data and state = `$DAROMADAR_HOME`, logs = `$DAROMADAR_HOME/logs` (tests, second profiles) |
| none | the OS defaults in the table above |

`state` follows `data` when `DAROMADAR_DATA_DIR` is set on macOS (same directory) and stays on its XDG default on
Linux. One exception on Linux: when `DAROMADAR_LOG_DIR` is set and `state` has no source (no `DAROMADAR_HOME`, no
absolute `XDG_STATE_HOME`, no `HOME`), `state` = `data` (as on macOS) instead of `PathsError::NoHome`, so a service
unit's exported variables alone (`DAROMADAR_CONFIG_DIR`, `DAROMADAR_DATA_DIR`, `DAROMADAR_LOG_DIR`; spec 10 §7)
resolve. Without `DAROMADAR_LOG_DIR` the default `logs` needs `state`, so a missing `HOME` stays `NoHome`. An override
that is not an absolute path → `PathsError::RelativePath { var }` (unlike `XDG_*`, an explicit daromadar override is
never silently ignored). This table is the complete override set for the one resolver: spec 10 §9.1 lists the same
four variables with the same precedence, and a service unit that pins directories (spec 10 §7) exports only variables
from this table. No other daromadar directory variable exists. Inside data: `providers/<name>/` (`<name>` is a vendor
CLI `ProviderId`: `claude`, `codex` or `agy`; `Dirs::provider_dir` takes `&ProviderId`, not free text, and returns
`None` for an `api:<name>` provider, which has no profile directory, so the helper cannot resolve outside
`<data>/providers`), `artifacts/`, `models/`, `checkpoints/`, `run/` (per-turn scratch), `local-api.token`.
Directories are created `0700`; `local-api.token` and anything under `checkpoints/` is `0600`.

### 11.7 Ports (loopback only)
Console + local API `127.0.0.1:3939`. MCP server `127.0.0.1:<ephemeral>` at path `/mcp`, port chosen at boot and
written into per-turn client configs. Egress proxy: macOS `127.0.0.1:3128` (reached from the Colima VM as
`host.lima.internal`); Linux the relay network's bridge gateway IP `:3128`. Nothing binds `0.0.0.0`.

## 12. Verified dependency lines (2026-11-29)

Taken from the research record; "line to use" is the caret line written into `Cargo.toml` at scaffold. Rows marked
**Probe** were not covered by research and are confirmed at scaffold (version line, licence, features) before use.
Their `Cargo.toml` lines are scaffold pins: each such row is settled here (line, licence, MSRV, resolved version and
date) by the milestone that first uses the crate, before that milestone closes. Rows marked "xtask only" are tooling
dependencies of `xtask` alone (§9.1), never of a library crate; they were added at M0 for xtask's own code and
recorded here in the M0 review.

| crate | line to use | licence | MSRV | note |
|---|---|---|---|---|
| tokio | 1 (≥ 1.54.1) | MIT | 1.85 | RUSTSEC-2026-0384 hit 1.54.0 only; RUSTSEC-2026-0386 fixed ≥ 1.53.3 [research: deps Q6-advisories] |
| async-trait | 0.1 | MIT OR Apache-2.0 | — | 0.1.92 [research: deps summary] |
| futures | 0.3 | MIT OR Apache-2.0 | — | 0.3.34; also `daromadar-providers`' `ByteStream` type (spec 05 §3.3), instead of a separate `futures-core` line |
| serde / serde_json | 1.0 / 1.0 | MIT OR Apache-2.0 | — | 1.0.229 / 1.0.154 |
| toml | 1 | MIT OR Apache-2.0 | — | 1.2.3; 0.9 moved serde behind a default feature [research: deps Q1-other-majors] |
| thiserror | 2 | MIT OR Apache-2.0 | — | 2.0.21 |
| bytes | 1 | MIT | — | 1.12.2 |
| uuid | 1 | Apache-2.0 OR MIT | 1.89 | 1.29.3; features v7, serde |
| jiff | 1 | Unlicense OR MIT | — | 1.0.3; bundled tzdb [research: deps Q6-chrono] |
| croner | 5 | MIT | 1.85 | 5.0.1; `default-features = false, features = ["std","jiff"]` [research: deps Q7-support-crates] |
| url | 2 (≥ 2.5.9) | MIT OR Apache-2.0 | — | RUSTSEC-2026-0592 (`Url::origin` stack overflow) fixed in 2.5.9 |
| idna (transitive) | 1.1 | MIT OR Apache-2.0 | — | ICU4X deps are Unicode-3.0 |
| arc-swap | 1 | MIT OR Apache-2.0 | — | 1.9.5; tijori-core (spec 04), daromadar-policy (spec 07) |
| slotmap | not used | Zlib | — | spec 03 uses its own index arena (D-03-1) |
| roaring | 0.12 | MIT OR Apache-2.0 | 1.90 | breaking vs 0.10 |
| half | 2 | MIT OR Apache-2.0 | — | 2.7.1 |
| petgraph | not used | MIT OR Apache-2.0 | — | spec 03 D-03-1; its feature `dot_parser` pulls GPL `dot-parser` (still banned in §6); present only as a build-time dependency of `lalrpop` under `cedar-policy-core` |
| sqlx | 0.9 | MIT OR Apache-2.0 | 1.94 | 0.9.1; combined runtime+TLS features removed; use `runtime-tokio` + `tls-rustls-ring-native-roots` [research: deps Q1-sqlx] |
| redis | 1 | BSD-3-Clause | — | 1.8.3, active; replaces `fred` (MIT, dormant) [research: deps Q2-fred-license]; **Probe:** tokio feature name |
| redb | 5 | MIT OR Apache-2.0 | 1.90 | 5.0.0; `Option<&str>` encoding changed; chrono feature removed; `InMemoryBackend` for tests [research: deps Q3-redb] |
| qdrant-client | 1.20 | Apache-2.0 | — | needs tonic ^0.14.6 and prost ^0.14.3, no protoc [research: deps Q1-other-majors]; **Probe:** default features / TLS roots |
| chacha20poly1305 | 0.11 | Apache-2.0 OR MIT | 1.85 | aead ^0.6 [research: deps Q1-rustcrypto] |
| argon2 | 0.6 | MIT OR Apache-2.0 | 1.85 | password-hash ^0.6 |
| sha2 | 0.11 | MIT OR Apache-2.0 | 1.88 | 0.11.3 (0.11.2 was yanked on 2026-11-30) |
| hkdf / hmac | 0.13 / 0.13 | MIT OR Apache-2.0 | 1.85 | digest ^0.11.2 |
| rand (transitive only) | 0.10 (≥ 0.10.1) | MIT OR Apache-2.0 | 1.85 | RUSTSEC-2026-0097 fixed ≥ 0.10.1 / ≥ 0.8.6 |
| getrandom | 0.4 | MIT OR Apache-2.0 | 1.85 | 0.4.3 |
| age | 0.12 | MIT OR Apache-2.0 | — | 0.12.1; still requires chacha20poly1305 ^0.10, hkdf ^0.12, hmac ^0.12, sha2 ^0.10, rand ^0.8 → duplicate RustCrypto line (§6 skip); 0.12 unaffected by RUSTSEC-2024-0433 |
| zeroize | 1 | Apache-2.0 OR MIT | — | 1.9.2 |
| aho-corasick | 1 | Unlicense OR MIT | — | 1.1.5 |
| subtle (direct: daromadar-mcp, spec 16) | 2 | BSD-3-Clause | — | 2.6.1, no features (settled 2026-12-04 by its first user, daromadar-mcp at M2); licence from [research: deps Q2-license-sweep] |
| ring (rustls provider) | 0.17 (≥ 0.17.12) | Apache-2.0 AND ISC | — | 0.17.14 licence [research: deps Q2-license-sweep]; RUSTSEC-2025-0009 floor reported, not skeptic-checked [research: deps Q6-advisories]; no workspace crate calls ring's signature API |
| rustls | **Probe** | Apache-2.0 OR ISC OR MIT | — | licence from research; line and feature names at scaffold |
| cedar-policy | 4.15 | Apache-2.0 | 1.89 | 4.15.0; partial-eval/tpe experimental, not used; `protobufs` needs protoc; pulls chrono 0.4 through cedar-policy-core `datetime` (§6 wrapper) [research: deps Q4-cedar] |
| bollard | 0.21 | Apache-2.0 | — | 0.21.1; defaults http + pipe, no TLS; supports Podman [research: sandbox Q2b] |
| axum | 0.8 | MIT | — | 0.8.9; needs tower ^0.5.2, tower-http ^0.6.8 [research: deps Q1-http] |
| tower | 0.5 | MIT | — | 0.5.3 |
| tower-http | 0.6 | MIT | — | 0.6.11; 0.7.1 exists but axum and reqwest need ^0.6.8 |
| maud | 0.27 | MIT OR Apache-2.0 | — | 0.27.0; `axum` feature on axum-core ^0.5 |
| hyper | 1 | MIT | — | 1.13.0 |
| reqwest | 0.13 | MIT OR Apache-2.0 | — | 0.13.5; `rustls-tls` renamed `rustls`, default provider aws-lc-rs → use `rustls-no-provider` + installed ring provider [research: deps Q1-http] |
| opentelemetry, opentelemetry_sdk, opentelemetry-otlp | 0.33 | Apache-2.0 | 1.75 | 0.33.1; otlp `default-features = false` + http-proto + reqwest-blocking-client, no tonic, no protoc [research: clickstack Q4a, Q4b] |
| tracing-opentelemetry | 0.34 | MIT | — | needs opentelemetry ^0.33 |
| opentelemetry-semantic-conventions | not used | Apache-2.0 | — | GenAI names deprecated there; own constants pinned to semantic-conventions-genai v0.1.0 [research: clickstack Q4c] |
| tracing / tracing-subscriber | 0.1 / 0.3 | MIT | — | 0.1.44 / 0.3.23 |
| rmcp | exact `=3.x.y` (3.12.0 at research) | Apache-2.0 | 1.88 | three majors in 2026; pin exactly, wrap behind our trait; default features include chrono → `default-features = false`; Origin validation off by default [research: mcp Q6a] |
| candle-core / candle-nn / candle-transformers | 0.11 | MIT OR Apache-2.0 | — | 0.11.1; candle-core default features `[]` (no MKL/Accelerate/CUDA); pure-Rust `gemm` [research: vector Q4a] |
| tokenizers | 0.23 | Apache-2.0 | — | 0.23.2; `default-features = false, features = ["fancy-regex"]`; 1.0.0-rc.5 is a pre-release, not used [research: vector Q4f] |
| model2vec-rs | not used | MIT (crates.io shows "non-standard") | 1.88 | reason: its `onig` and `fancy-regex` features both force `tokenizers/esaxx_fast` (C++), and it depends on tokenizers ^0.21 [research: vector Q4c, Q4f]; spec 02 re-implements the inference; banned in §6 |
| wide (optional) | 1.7 | Zlib OR Apache-2.0 OR MIT | 1.89 | compile-time target features only; runtime AVX2 dispatch needs unsafe [research: vector Q8b] |
| clap | 4 | MIT OR Apache-2.0 | 1.85 | 4.6.10 |
| keyring | 4 | MIT OR Apache-2.0 | 1.88 | 4.2.0; split into keyring-core + per-platform stores; default "v1" = Apple keychain + Windows + zbus secret-service [research: deps Q7-support-crates] |
| rpassword | 7.5 | Apache-2.0 | — | 7.5.5 |
| rcgen (only if spec 06 needs local certs) | 0.14 | MIT OR Apache-2.0 | 1.88 | 0.14.10; default features use ring; never `aws_lc_rs`/`fips` |
| cargo_metadata | 0.23 | MIT | 1.86 | 0.23.1 |
| anyhow | 1 | MIT OR Apache-2.0 | 1.68 | 1.0.105; xtask only (error handling in the subcommands) |
| regex | 1 | MIT OR Apache-2.0 | 1.65 | 1.13.2; xtask only (probe markers, fixture scrub rules, CI image references) |
| semver | 1 | MIT OR Apache-2.0 | 1.68 | 1.0.28; xtask only (`version.rs`); also a dependency of `cargo_metadata` |
| toml_edit | 0.25 | MIT OR Apache-2.0 | 1.85 | 0.25.21; xtask only: comment-preserving edits (`set-version`, `fixtures`, the coverage ratchet, the planted-violation copy) |
| walkdir | 2 | Unlicense OR MIT | — | 2.5.1 (declared `Unlicense/MIT`); xtask only (tree walks); not an R2 crate: R2 is about network and database I/O, and xtask is outside the closure rules |
| proptest | 1 | MIT OR Apache-2.0 | 1.88 | 1.12.0 |
| insta | 1 | Apache-2.0 | — | 1.49.0 |
| ed25519-dalek (tijori-core, daromadar-audit) | 3 | BSD-3-Clause | 1.85 | 3.0.0; `default-features = false, features = ["zeroize"]` (3.x has no `std` feature; it is no_std + alloc); deps curve25519-dalek 5 (BSD-3-Clause), ed25519 3 and signature 3 (Apache-2.0 OR MIT), sha2 0.11, optional rand_core 0.10; **Probe:** `SigningKey::from_bytes`, `VerifyingKey::verify_strict` with features `std`, `zeroize` only (spec 08 §1) — settled `changed` 2026-11-29: the names exist, the feature list is `zeroize` only |
| sha1, hyper-util, http, tempfile | **Probe** | **Probe** | — | not in research |
| base64 | 0.23 | MIT OR Apache-2.0 | 1.71 | 0.23.1; daromadar-types (`hash_presented`), daromadar-audit, daromadar-mcp, daromadar-runtime; not tijori-core (spec 04) — settled 2026-11-30 from the M0 lockfile |
| tokio-util | 0.7 | MIT | 1.85 | 0.7.20; `CancellationToken` in daromadar-types and daromadar-mcp (spec 16 §7.1); `default-features = false`: its `default` is empty and it enables only tokio `sync` (no `net`/`fs`, R3) — settled 2026-11-30 from the M0 lockfile |
| image | **Probe** | **Probe** | — | not in research; `default-features = false`, features `png`, `jpeg` (spec 16 §6.5); check the licences of its codec dependencies and that none builds C (R7) |
| rustix | **Probe** | **Probe** | — | not in research; feature `process` for process-group signals (spec 05 §1), `setrlimit(RLIMIT_CORE)` in `daromadar-daemon` (spec 10 §7) and, as a dev-dependency of `daromadar-cli`, the signals its integration tests send to the daemon under test (spec 11 §3.4); safe API only; settled when the first crate adds it |
| hex | **Probe** | **Probe** | — | not in research; daromadar-audit lowercase hex digests (spec 08) |
| parking_lot | **Probe** | **Probe** | — | not in research; daromadar-audit `MemAuditLog` (spec 08 §6); `std::sync::Mutex` is the fallback if it adds nothing |
| opentelemetry-appender-tracing | **Probe** (expected 0.33 family) | **Probe** | — | not in research; daromadar-otel log bridge (spec 08 §1); upgrade with the OTel family [research: clickstack Q4a] |
| cargo-deny (tool) | 0.22 | MIT OR Apache-2.0 | 1.95 | 0.22.2 |
| cargo-llvm-cov (tool) | 0.9 | Apache-2.0 OR MIT | 1.87 | 0.9.2; `cargo llvm-cov nextest` |
| cargo-nextest (tool) | 0.9 | Apache-2.0 OR MIT | 1.91 | 0.9.152 |

Not used, with reason: `chrono` (except inside `cedar-policy-core`, see §6), `chrono-tz`, `cron` (hard chrono
dependency), `saffron`, `fred`, `fastembed`, `ort`, `hf-hub`, `hnsw_rs`, `totp-rs`, `dirs`/`directories`, `tokio-test` (tokio `test-util` covers it), `sqlx` macros
[research: deps Q1-other-majors, Q7-support-crates; vector Q1a, Q3a, Q4g]; `model2vec-rs`, `petgraph`, `slotmap`,
`safetensors` (spec 02 has its own reader), `bitflags` (`TaintSet` is a hand-rolled newtype, §15.1) and `globset`
(`workspace_glob` runs `rg --files --glob` inside the workspace container, spec 16; spec 06 decision 17).

## 13. Native code, TLS and what "pure Rust" means here

- **Our crates:** all workspace crates are Rust only and `#![forbid(unsafe_code)]`. That lint audits our code, not
  dependencies, which may use `unsafe` internally [consult: codex P1 CLAUDE.md].
- **Vault crypto:** `tijori-core` uses pure-Rust RustCrypto crates (`chacha20poly1305`, `argon2`, `hkdf`, `hmac`,
  `sha2`, `sha1`) and `ed25519-dalek`. It never calls `ring`. These crates contain internal `unsafe` (SIMD backends)
  but no C.
- **Audit signatures:** `daromadar-audit` signs and verifies checkpoints with `ed25519-dalek` (`SigningKey`,
  `verify_strict`; spec 08 §1), the same crate `tijori-core` already brings into the tree, so the workspace has one
  Ed25519 implementation. It does not use `ring` for signing. The seed comes from tijori's `derive_subkey`
  (brief §9); only the 32 seed bytes cross the crate boundary, never a key type.
- **ring has C and assembly.** It is the single rustls crypto provider for the workspace and is compiled with `cc`
  (a C compiler is required: Xcode Command Line Tools on macOS, gcc/clang on Linux). It is in `NATIVE_ALLOW` (R7).
  No OpenSSL, no native-tls, no aws-lc-rs [research: deps Q2-openssl-paths].
- **psm and stacker** (rust-lang/stacker, MIT OR Apache-2.0) are the other two `NATIVE_ALLOW` entries. Every
  `cedar-policy-core` release since 2.0 depends on `stacker`, which calls `psm`; `psm`'s build script assembles one
  architecture file (`x86_64.s` or `aarch_aapcs64.s`) with `cc` and links no system library, and `stacker` builds C
  only on Windows. Cedar uses `stacker::remaining_stack` to refuse a deeply nested policy or expression instead of
  overflowing the stack.
- **Provider installation:** every binary (`daromadar`, `tijori`) calls, first thing in `main`,
  `system::tls::install_ring_provider()` (from the crate's implementing milestone on; the M0 skeleton main of spec 11
  §3.1 and §4 here, which only answers `--version`, is exempt), which runs `rustls::crypto::ring::default_provider().install_default()`;
  an `Err` (another provider already installed) is a fatal startup error. Tests that build a TLS client call the same
  helper. **Probe:** reqwest with `rustls-no-provider` fails at client build when no provider is installed (expected),
  and sqlx `tls-rustls-ring-*` works with the process-default ring provider — settled `changed` 2026-12-04 (PZ-00-7):
  reqwest 0.13.5 does not return an error but panics when it builds a client (`Client::new`, `ClientBuilder::build`,
  also the blocking client) while no provider is installed, so the helper runs before the first client is built, in
  `main` and in every test that builds one; sqlx 0.9.1's `tls-rustls-ring-native-roots` builds its TLS configuration
  with its own `rustls::crypto::ring::default_provider()` (`ClientConfig::builder_with_provider`) and never reads the
  process default, so it works whether or not the helper ran.
- **OTLP exporter:** `opentelemetry-otlp`'s `reqwest-blocking-client` feature is `["reqwest/blocking",
  "opentelemetry-http/reqwest-blocking"]`, and `opentelemetry-http` 0.33.1 depends directly on `reqwest ^0.13.1`
  (optional, no default features; checked on crates.io in the round-2 review). So both `opentelemetry-otlp` and
  `opentelemetry-http` are direct parents of reqwest, and both are `[bans]` wrappers (§3.3, §6). No own
  `opentelemetry_http::HttpClient` is needed. **Probe:** at scaffold, `cargo tree -i reqwest -e features` shows no
  reqwest default feature (no aws-lc-rs `rustls`) under the OTel crates.
- **Tokenizers:** `tokenizers` with `default-features = false, features = ["fancy-regex"]` is pure Rust; `onig`
  builds C Oniguruma and `esaxx_fast` builds C++ [research: vector Q4f]. Cargo features only add, so once any
  dependent enables `esaxx_fast` no other dependent can turn it off. `model2vec-rs` enables it through both of its
  regex features, so it is not a dependency (spec 02 decision 17): `StaticEmbedder` re-implements Model2Vec inference
  with nuqta's own safetensors reader and the single `tokenizers` line above. R7 (no `cc` under `esaxx-rs` or
  `onig_sys`) and the `model2vec-rs`, `onig_sys` bans keep it that way.
- **OS bindings, not bundled C:** `libc`, `keyring` (macOS Security framework; Linux zbus), rustls-platform-verifier
  (reqwest's default verifier; uses the OS trust store). These link system libraries and are allowed.
- **Shipped artifacts are separate:** container images (spec 06) and model files (spec 02) carry their own licences;
  `cargo deny` checks only the Rust graph [consult: codex P1 CLAUDE.md].

## 14. Verification commands (every task)

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo deny check
cargo xtask asset-licences
cargo xtask dag
cargo xtask lint-deploy
cargo xtask invariants
cargo nextest run --workspace --lib --locked          # fast tier
cargo xtask test-budget
cargo xtask coverage fast --input target/coverage/fast.lcov   # after the llvm-cov commands of spec 11 §6.3
```

`cargo xtask verify` runs this list in this order (spec 11 §7.1 owns the order and the CI flags); `cargo xtask verify
--release` adds the §3.4 release check.

## 15. Shared vocabulary in `daromadar-types`

These modules exist so that crates which may not depend on each other (`daromadar-providers`, `daromadar-mcp`,
`daromadar-tools`, `daromadar-runtime`, `daromadar-policy`, `daromadar-otel`, `daromadar-egress`,
`daromadar-store-pg`, `daromadar-daemon`) share one definition. This spec fixes the type names, module paths and the values that must be
identical everywhere; the owning spec named in each subsection fixes the remaining semantics.

### 15.1 `TaintSet` (`daromadar_types::taint`)

```rust
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TaintSet(u16);                        // field private

impl TaintSet {
    pub const EMPTY: TaintSet             = TaintSet(0);
    pub const WEB: TaintSet               = TaintSet(1 << 0);   // 0x0001
    pub const BROWSER: TaintSet           = TaintSet(1 << 1);   // 0x0002
    pub const HTTP: TaintSet              = TaintSet(1 << 2);   // 0x0004
    pub const UNTRUSTED_MEMORY: TaintSet  = TaintSet(1 << 3);   // 0x0008
    pub const FILE_FROM_NETWORK: TaintSet = TaintSet(1 << 4);   // 0x0010
    pub const KNOWN_BITS: u16 = 0x001F;

    pub const fn bits(self) -> u16;
    /// Err if any bit outside KNOWN_BITS is set. The only way to build a TaintSet from stored data.
    pub fn from_bits(bits: u16) -> Result<TaintSet, UnknownTaintBits>;   // UnknownTaintBits { bits: u16 }
    pub const fn union(self, other: TaintSet) -> TaintSet;
    pub const fn contains(self, other: TaintSet) -> bool;
    pub const fn is_empty(self) -> bool;
    /// "web", "browser", "http", "untrusted_memory", "file_from_network", in bit order.
    pub fn names(self) -> impl Iterator<Item = &'static str>;
}
impl core::ops::BitOr for TaintSet { /* union */ }
impl core::ops::BitOrAssign for TaintSet { /* union */ }
// No remove, no BitAnd/Not: a run's taint only grows (brief §4).
```

- The bit values above are normative for every stored copy: `runs.taint`, `memory_notes.taint` (spec 13, integer
  columns whose triggers enforce `taint = taint | bits`), audit `taint_after` (spec 08), fixtures and the API.
- serde: the integer `bits`; deserialisation goes through `from_bits`, so unknown bits are a decode error everywhere.
  `canon` encodes it as `U32(bits as u32)` (§10.5).
- Bit values are never reused or reassigned. A new taint kind takes the next free bit (`1 << 5` next) and extends
  `KNOWN_BITS`; it is listed in brief §4's vocabulary first.

### 15.2 Dispatch vocabulary (`daromadar_types::dispatch`)

Spec 16 §4.2 and §7.1 own this module's definitions (`AttemptGate` is defined here); this section fixes the names, the
module path and who implements what. `ToolDispatcher` is implemented once by `daromadar-runtime` (brief §6.1, spec 12
§6) and called by
`daromadar-mcp` (spec 16 §7) and by the raw-API providers through the `dispatcher` field of
`ToolExposure::InProcess { tools, catalog_digest, dispatcher: Arc<dyn ToolDispatcher>, binding }` (spec 05 §2,
§3.4). `TurnCredentials` is implemented once by `daromadar-runtime` and called by the `daromadar-mcp` perimeter;
`AttemptRevocations` is implemented once by `daromadar-mcp` and called by `daromadar-runtime`. `CanaryTokens`
(`CanaryEndpoint`, `CanaryGuard`, `CanaryUnavailable`; spec 16 §4.2a) is implemented by `daromadar-mcp` and called by
`daromadar-providers`. `daromadar-tools`
re-exports the module so handler code imports one path.

```rust
#[async_trait::async_trait]
pub trait ToolDispatcher: Send + Sync + 'static {
    /// Brief §6.1 steps 2–9 for an already-authenticated caller. Never panics; every failure is a ToolResult.
    async fn dispatch(&self, req: DispatchRequest) -> ToolResult;
}

pub struct DispatchRequest {
    pub binding: TurnBinding,                         // from the MCP token, or the API provider's in-process turn
    pub tool: String,                                 // catalog name; the dispatcher resolves its ToolSpec
    pub arguments: serde_json::Map<String, serde_json::Value>,
    /// Dedupe key with the turn attempt (brief §6.1 step 3), set by the caller from the attempt's provider, never
    /// from a client header: api:* the tool-use id scoped to its model request, `r{i}:{id}`, or `r{i}#{k}` for an
    /// unusable id (spec 05 §8.1); claude `_meta["claudecode/toolUseId"]`, required
    /// (spec 16 §7.4 step 5); codex and agy None until a probe shows a key. A JSON-RPC id is never used.
    pub vendor_call_id: Option<String>,
    pub origin: CallOrigin,
    pub progress: Option<Arc<dyn ProgressHook>>,
    pub cancel: CancelSignal,
}

pub struct TurnBinding {
    pub workspace_id: WorkspaceId, pub actor_id: ActorId, pub run_id: RunId, pub turn_id: TurnId,
    pub turn_no: u32, pub attempt: u32, pub provider: ProviderId,
}

pub struct McpToken(/* zeroizing String, redacted Debug */);
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TokenHash(pub [u8; 32]);
impl McpToken {
    pub fn generate(entropy: &dyn Entropy) -> (McpToken, TokenHash);   // the only constructor; the runtime mints
    pub fn expose(&self) -> &str;                                       // provider config writers only
}
pub fn hash_presented(presented: &str) -> Option<TokenHash>;           // format check + base64url decode + SHA-256

pub struct AuthenticatedTurn {
    pub binding: TurnBinding, pub token_hash: TokenHash, pub expires_at_ms: i64,
    /// The attempt's S2 span context (spec 08 §12.2), from the runtime's AttemptRegistry. None when the lookup
    /// fell through to the store (after a restart) and always None until `m4-telemetry` builds spans; daromadar-mcp
    /// then opens S13 without a parent.
    pub trace: Option<TraceContext>,
}
pub struct CredentialLookupError;                                       // store unreachable; carries no detail

#[async_trait::async_trait]
pub trait TurnCredentials: Send + Sync + 'static {
    /// Implemented by daromadar-runtime: its AttemptRegistry first, then ControlStore::turn_by_mcp_token (spec 13). A
    /// registry entry whose AttemptGate is Closed is Ok(None) and never falls through to the store (the entry stays
    /// until the durable revocation committed and execute_turn returned, spec 12 §6.1). Otherwise Some only when the
    /// turns row has this hash, its state is 'starting', 'running' or 'paused' (resolution A2), mcp_token_revoked_at_ms is
    /// NULL and the token is unexpired by the store clock (a cache compares now_ms < expires_at_ms; an
    /// expired registry entry has its gate closed before Ok(None)). A store failure is Err, never Ok(None).
    /// Called by daromadar-mcp's AuthCache.
    async fn lookup(&self, h: &TokenHash, now_ms: i64) -> Result<Option<AuthenticatedTurn>, CredentialLookupError>;
}

/// Implemented by daromadar_mcp::McpAttemptWatch (handed to the runtime by the daemon). The runtime calls
/// attempt_ended when the attempt's AttemptGate closes, and again AFTER the commit that ends an attempt (end_turn,
/// abandon_turn) or revokes its token (revoke_turn_token); it calls run_ended AFTER the commit that cancels a run
/// (request_cancel). Idempotent, non-blocking: removes AuthCache entries and cancels in-flight calls with
/// CancelReason::TokenRevoked.
pub trait AttemptRevocations: Send + Sync + 'static {
    fn attempt_ended(&self, turn_id: TurnId);
    fn run_ended(&self, run_id: RunId);
}

/// Cloneable; every clone is the same signal. The fields are private; the methods are the only access.
#[derive(Clone, Debug, Default)]
pub struct CancelSignal { token: tokio_util::sync::CancellationToken, reason: Arc<std::sync::OnceLock<CancelReason>> }
impl CancelSignal {
    pub fn new() -> CancelSignal;                       // not cancelled
    pub fn cancel(&self, reason: CancelReason);         // the first reason wins; later calls only re-cancel
    pub fn reason(&self) -> Option<CancelReason>;       // Some once cancelled
    pub fn is_cancelled(&self) -> bool;
    pub async fn cancelled(&self);                      // completes once cancelled; cancel safe
    pub fn token(&self) -> &tokio_util::sync::CancellationToken;   // for tokio::select! with other futures
}
pub enum CancelReason { ClientCancelled, ClientDisconnected, TokenRevoked, ServerDeadline, Shutdown }

/// Whether tool calls of one turn attempt are admitted: Waiting → Open → Closed. Cloneable; every clone is the same
/// gate. Closed wins over Open and is final. Made of two CancellationTokens (`opened`, `closed`), so it needs no lock,
/// and open/close/state are synchronous and callable from any thread.
#[derive(Clone, Debug)]
pub struct AttemptGate { opened: tokio_util::sync::CancellationToken, closed: tokio_util::sync::CancellationToken }
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GateState { Waiting, Open, Closed }
#[derive(Copy, Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the turn attempt's gate is closed")]
pub struct GateClosed;
impl AttemptGate {
    pub fn waiting() -> AttemptGate;
    pub fn already_open() -> AttemptGate;
    pub fn open(&self);                               // no effect after close(); idempotent
    pub fn close(&self);                              // from Waiting or Open; idempotent
    pub fn state(&self) -> GateState;                 // reads `closed` first
    /// Ok once Open, Err once Closed. No time limit of its own: the caller wraps it in its timeout
    /// (`mcp.init_gate_wait`, spec 16) and cancel. Cancel safe. `closed.run_until_cancelled(opened.cancelled())`,
    /// then state() decides, because that helper prefers the inner future when both tokens fire.
    pub async fn wait_open(&self) -> Result<(), GateClosed>;
    pub async fn wait_closed(&self);                  // returns once Closed; cancel safe
}

/// What daromadar-mcp needs for initialize / tools/list, as data. Built by the daemon from
/// daromadar_tools::ToolCatalog and handed to daromadar-mcp at construction (R12: mcp never sees ToolSpec).
pub struct ToolDescriptor {
    pub name: String,
    pub title: String,
    pub description: String,
    pub input_schema: serde_json::Value,              // a JSON object
    pub annotations: ToolAnnotations,                 // all four hints, always explicit (brief §5)
    pub latency: ToolLatency,                         // Fast | Slow
}
pub struct ToolAnnotations { pub read_only: bool, pub destructive: bool, pub idempotent: bool, pub open_world: bool }
pub enum ToolLatency { Fast, Slow }
```

Also in this module, with the fields and semantics of spec 16: `ToolResult`, `ToolContent`, `ImagePart`,
`ResultStatus` and `TurnEffect` (spec 16 §6.1), `CallOrigin` and `McpEra` (spec 16 §3, §7.1), `ProgressHook`
(spec 16 §7.1). The token format (`dmcp_` + base64url of 32 entropy bytes) and the token lifecycle are spec 16 §4.1
and §4.3. Any id these types name is a `daromadar_types::ids` newtype. Bearer authentication (brief §6.1 step 1)
happens in the MCP perimeter (`AuthCache` → `TurnCredentials::lookup`); the durable token hash on
`daromadar.turns` (`mcp_token_hash`, `mcp_token_revoked_at_ms`) is the source of truth and the in-memory cache only
a shortcut. The token exists from `begin_turn` on, so it is accepted while the attempt is `starting` (no window in
which the first request gets 401). The dispatcher re-checks that `binding` is the run's live attempt on every call
(spec 12 §6). Handler execution behind the
dispatcher goes through `daromadar_tools::ToolRegistry::execute` with a `DispatchPermit` (spec 14 INV-05, R12).

`AttemptGate` rules (spec 14 INV-06, INV-09; one gate per turn attempt):
- The runtime makes it, passes it to the harness in `TurnRequest` (spec 05 §2) and keeps a clone in the attempt's
  `AttemptRegistry` entry (spec 12 §6.1). It is not part of `TurnBinding` or `DispatchRequest`: the dispatcher reads
  it from the registry by `binding.turn_id`. It starts `waiting()` for providers whose capabilities report a tool
  inventory at init (claude, agy) and `already_open()` for codex and `api:*`.
- Only the harness opens it, synchronously in its stdout reader, when the init gate passed (spec 05 §5.5, §7.5).
- The harness closes it synchronously before the first signal of any stop (the list is spec 05 §4.6a's); the runtime
  closes it at run cancel, lease loss, shutdown and token expiry too. A harness that finds it closed while the turn is
  queued or starting sends no prompt (spec 05 §4.4; `wait_closed`, `state`). No database write stands between the close
  and the signal. The runtime observes the close with `wait_closed`, calls `AttemptRevocations::attempt_ended` and
  persists the revocation, with retry. Between the close and that call a warm perimeter cache can still let a request
  in; the dispatcher refuses it.
- The dispatcher checks it first, before each admitting CAS, and once right before `ToolRegistry::execute` (spec 12
  §6.2). That last check is the linearization point. While it is `Waiting`, a `tools/call` waits for at most
  `mcp.init_gate_wait` before parse, bind and ledger.
- It complements the run-lock fence of the admitting CAS and does not replace it. It is memory only: after a restart
  the startup reconciler's revocation does its work (spec 12 §10.3).

### 15.3 Normalised usage (`daromadar_types::usage`)

One type for one turn attempt's token usage, produced by `daromadar-providers` (spec 05 owns the per-vendor mapping)
and consumed by `daromadar-policy` budgets (spec 07), `daromadar-otel` spans and ClickHouse rows (spec 08),
`daromadar-runtime` and the `daromadar.turns` columns (spec 13).

```rust
pub enum UsageSource { Reported, Derived, Unavailable }
pub struct UsageField { pub value: Option<u64>, pub source: UsageSource }   // value is None iff source = Unavailable

pub struct Usage {
    pub input_tokens: UsageField,             // all input tokens, including cache reads and cache writes
    pub cache_read_input_tokens: UsageField,
    pub cache_write_input_tokens: UsageField,
    pub output_tokens: UsageField,            // all output tokens, including reasoning
    pub reasoning_output_tokens: UsageField,
    pub total_tokens: UsageField,
    pub cost_estimate_usd_micros: UsageField, // list-price estimate, never billing
    pub context_window: UsageField,
    pub raw: serde_json::Value,               // the vendor's usage object(s), verbatim
}
// also here (spec 08 §13.3 owns the semantics): Usage::source(), Usage::uncached_input_tokens(), RawUsage,
// CacheAccounting, ReasoningAccounting, normalise(raw, cache, reasoning, source), delta(now, prev)
```

- Field names follow the GenAI semantic conventions of brief §10 (`gen_ai.usage.cache_read.input_tokens`, …). Every
  consumer uses these names: spec 13 `turns` columns, spec 08 span attributes and rows, spec 07 budget inputs.
  Uncached input is derived, never stored separately: `input_tokens − cache_read_input_tokens −
  cache_write_input_tokens`.
- The vendor-independent helpers of spec 08 §13.3 (`normalise`, `delta` for cumulative vendor counters,
  `CacheAccounting`, `ReasoningAccounting`, `RawUsage`) live in this module, so providers and otel share them.
  Spec 05 §9.1 and spec 08 §13.3 carry the same field list; if they ever differ, spec 08 wins.

### 15.4 Blocked address classes (`daromadar_types::netblocks`)

One table of address ranges that sandboxes and daemon tools may not reach, read by `daromadar-egress` at connect time
(spec 06 §6.4) and by `daromadar-policy`'s generator of the Cedar guardrail `guard-blocked-ip` (spec 07 §7.1).

```rust
pub struct BlockedRange { pub cidr: &'static str, pub name: &'static str, pub overridable: Overridable }
pub enum Overridable { Never, DaemonScopeOnly, Yes }
pub static BLOCKED_V4: &[BlockedRange];       // spec 06 §6.4 IPv4 table, verbatim
pub static BLOCKED_V6: &[BlockedRange];       // spec 06 §6.4 IPv6 table, verbatim
pub fn builtin_block(ip: std::net::IpAddr) -> Option<&'static BlockedRange>;   // after spec 06's IPv6 steps
```

- Names, contents and the IPv6 evaluation order (`::ffff:0:0/96` mapped to IPv4, `64:ff9b::/96` NAT64, everything
  outside `2000::/3` blocked) are spec 06 §6.4's; the CIDR matcher is in-house over `Ipv4Addr::to_bits` /
  `Ipv6Addr::to_bits` (no external crate). The scope-aware `classify` with the operator allowlist lives in
  `daromadar-egress::ip`, not here. Spec 07 keeps no copy of the list.
- One operator key adds ranges: `egress.extra_blocked_cidrs` in `daromadar.toml` (spec 06); host names are blocked by
  spec 07's `blocked_domains`. An operator allowlist entry can lift only a range marked `Overridable::Yes`; the
  Cedar context carries `operator_allowlisted` for that case (spec 07), never for `Never` or `DaemonScopeOnly`
  ranges.

### 15.5 Control-row MAC port (`daromadar_types::control_mac`)

One port for the MAC on authority-bearing control rows (resolution B7): `daromadar.grants` and
`daromadar.policy_versions` (spec 07 §9.5), approval decisions, `schedules` and skill enablement (spec 12 §17.6, row
digests in spec 13 §6.10). Spec 07 §9.5 owns the definition below; this section fixes the module path and who
implements what. There is exactly one trait in this module.

```rust
pub enum ControlTable { Grants, PolicyVersions, Approvals, Schedules, Skills }
// as_str(): "grants", "policy_versions", "approvals", "schedules", "skills" (the Str of MAC tag 1)
pub enum MacStatus { Valid, Invalid, Missing, KeyUnavailable }

pub trait ControlMacKey: Send + Sync {
    /// HMAC-SHA256(K_ctl, canon encoding with domain "daromadar.control-mac.v1": 1 Str table name,
    /// 2 Digest row_digest). None while the vault is sealed.
    fn mac(&self, table: ControlTable, row_digest: &[u8; 32]) -> Option<[u8; 32]>;
    /// Constant-time comparison. KeyUnavailable while sealed (checked first); Missing when `mac` is None.
    fn verify(&self, table: ControlTable, row_digest: &[u8; 32], mac: Option<&[u8; 32]>) -> MacStatus;
}

/// The canon bytes the HMAC covers (domain "daromadar.control-mac.v1", tags 1 and 2 as above); used by the daemon's
/// implementation and by test fakes, so every implementation MACs the same input.
pub fn mac_input(table: ControlTable, row_digest: &[u8; 32]) -> Vec<u8>;
```

- `K_ctl = Vault::derive_subkey(HostKeyLabel::parse("daromadar.control-mac/v1"))` (spec 04 §6). The one production
  implementation is in `daromadar-daemon` (HMAC-SHA256 with `hmac` + `sha2`, comparison through the `hmac` crate's
  constant-time verify); it derives the key at unseal and zeroizes it at seal. Engines and `daromadar-types` never
  compute the HMAC.
- Users: `daromadar-policy` (`GrantStore`, `PolicyVersionStore` mem impls), `daromadar-store-pg` (their PostgreSQL
  impls) and `daromadar-runtime` (approval, schedule and skill MACs). All receive `Arc<dyn ControlMacKey>` from the
  daemon; none of them depends on `tijori-core` for it.
- `row_digest` is `canon::digest` of a per-table domain: `daromadar.grant.v1` (the grant digest) and
  `daromadar.policy-version.v1` (spec 07), `daromadar.approval-decision.v1`, `daromadar.schedule.v1` and
  `daromadar.skill.v1` (spec 13 §6.10). These domains and `daromadar.control-mac.v1` are listed in §10.4.
- There is no second MAC trait (no `ControlMac` with `sign`/`verify` over raw canon bytes and no `ControlMacError`):
  spec 12's approval, schedule and skill MACs call `ControlMacKey::mac` / `verify` with the spec 13 §6.10 row digest,
  and a sealed vault shows up as `None` / `MacStatus::KeyUnavailable`.

### 15.6 Turn-attempt reference (`daromadar_types::ids::RunAttemptRef`)

One plain value that names one turn attempt, for crates that must say "this HTTP request belongs to that attempt"
without depending on each other. Its first user is spec 05's `ModelHttpRequest.run: Option<RunAttemptRef>` (`Some`
for turns, `None` for traffic outside a run).

```rust
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct RunAttemptRef { pub run_id: RunId, pub turn_id: TurnId, pub attempt: u32 }
```

- The fields equal spec 06's `RunHolder { run_id, turn_id, attempt }` one to one. `daromadar-providers` cannot name
  `RunHolder` (it depends on `daromadar-types` only, §2), so the daemon's `ModelHttpClient` adapter builds the
  `RunHolder` from this value. It calls `HttpClient::execute_streaming` (spec 06 §7) with `EgressPurpose::Provider {
  provider, origins, run: run.map(|r| (workspace_id, RunHolder { run_id: r.run_id, turn_id: r.turn_id, attempt:
  r.attempt })) }`, taking `workspace_id` from `ModelHttpRequest.workspace_id`.
- It is not a replacement for spec 12's `AttemptRef` (which also carries `workspace_id`) or for `TurnBinding` (§15.2).

### 15.7 Authentication-row digests (`daromadar_types::auth_mac`)

Spec 13 §6.11 owns the digests and the MAC envelope of the authentication rows (`api_tokens`, `console_sessions`,
`console_credentials`; spec 14 INV-22). This module is their one implementation, so the daemon's `AuthStore` adapter
(spec 09 §6), the control-store contract cases and the PostgreSQL tests compute the same bytes.

```rust
pub enum AuthTable { ApiTokens, ConsoleSessions, ConsoleCredentials }
// as_str(): "api_tokens", "console_sessions", "console_credentials" (the Str of envelope tag 1)

/// One struct per table, one field per row of spec 13 §6.11's table, in its tag order (`?` fields are Option).
pub struct ApiTokenFields<'a> { /* token_id, workspace_id, actor_id, role, kind, token_hash, scopes, created_at_ms, expires_at_ms? */ }
pub struct ConsoleSessionFields<'a> { /* session_id, workspace_id, actor_id, role, token_hash, created_at_ms, expires_at_ms, reauth_at_ms? */ }
pub struct ConsoleCredentialFields<'a> { /* credential_id, workspace_id, actor_id, role, login_name, phc, updated_at_ms */ }

pub fn api_token_digest(f: &ApiTokenFields<'_>) -> [u8; 32];                   // domain daromadar.api-token.v1
pub fn console_session_digest(f: &ConsoleSessionFields<'_>) -> [u8; 32];       // domain daromadar.console-session.v1
pub fn console_credential_digest(f: &ConsoleCredentialFields<'_>) -> [u8; 32]; // daromadar.console-credential.v1;
                                                                               // field 6 is SHA-256 of `phc`
/// The canon bytes the HMAC covers: domain "daromadar.auth-mac.v1", 1 Str table, 2 Digest row_digest.
pub fn auth_mac_input(table: AuthTable, row_digest: &[u8; 32]) -> Vec<u8>;
```

- No HMAC is computed here: `daromadar-types` has no `hmac` dependency and never holds `K_auth`. The daemon computes
  `HMAC-SHA256(K_auth, auth_mac_input(..))` and compares in constant time (spec 09 §3.1), as it does for
  `ControlMacKey` (§15.5).
- Test vectors: `crates/daromadar-types/testdata/auth_mac/*.hex`, checked by `auth_row_digest_vectors` (spec 13
  Tests), one fixed row per domain (the session with and without `reauth_at_ms`) plus the envelope.
- The four domains are listed in §10.4.

## Tests

Fast tier (`xtask` and `daromadar-types` unit tests; xtask's tests are in its `src/lib.rs` tree, so `--lib` runs
them):
- `dag::rules` on synthetic `Graph` fixtures (`xtask/testdata/dag/graphs/*.json`), one passing and one failing case
  per rule R1–R12, including: optional sibling-engine dep (R1 fails); `daromadar-memory` → `nuqta-embed` as a dev edge
  with default features off (R1 passes), as a non-optional normal edge (R1 fails), as an optional normal edge with
  default features off enabled only by `test-util` (R1 passes, R8 passes), and as an optional edge also enabled by a
  non-test feature or with default features on (R1 fails); `daromadar-runtime` with a dev edge to `daromadar-memory`
  with `features = ["test-util"]` (passes); `xtask` → `nuqta-embed` with default features off (R1 passes) and
  `xtask` → `daromadar-types` (R1 fails); `daromadar-providers` → `daromadar-egress`
  (R1 fails); `tokio/net` reached only through a dev edge of a core (R3 passes, R2 dev check still runs); unified-only
  hit not confirmed by per-package features (warning, exit 0); the same forbidden crate as a unified-only hit in the
  normal closure and a confirmed hit in the dev closure (R2 fails: the unconfirmed normal hit does not hide the dev
  one); `cc` build edge under `ring` (passes) and under
  `esaxx-rs` (fails); `daromadar-runtime` declaring egress and memory (R6 passes), additionally `tijori-core` (R6
  fails), additionally `daromadar-sandbox` (R6 fails); `daromadar-cli` declaring `daromadar-daemon`,
  `daromadar-types`, `daromadar-console` and an optional `daromadar-providers` enabled only by `scripted-cli` (R1
  passes, R8 passes), additionally `daromadar-audit` or `daromadar-policy` (R1 fails); `daromadar-console`
  declaring `daromadar-types` only (R1 passes), additionally `daromadar-runtime` (R1 fails);
  `test-util` on a normal edge, `testkit` on a normal edge, a `default` feature reaching `dev-tools`, a `default`
  feature of `daromadar-cli` reaching `scripted-cli`, and a `[features]` entry `foo = ["daromadar-sandbox/mock"]` or
  `bar = ["daromadar-console/test-util"]` whose name is not in `TEST_FEATURES` (R8 fails each); a crate with
  `clock-support = ["test-util"]` whose feature another crate's `default` (or normal edge) enables (R8(e) fails), and
  the same `test-util` enabled only by a dev edge (R8 passes); `tijori-cli`
  enabling `tijori-core/testkit` on a normal edge (R8 fails) and `tijori-core/age` (R8 passes); `tijori-cli`
  enabling `tijori-core/reveal` (R8(d) passes); `tijori-core` resolved with `reveal` in the dev closure of a
  `daromadar-*` crate in a recorded `cargo tree` fixture (R8(d) fails);
  `serde_json/arbitrary_precision` in the cli closure (R9 fails); missing `#![forbid(unsafe_code)]` or
  `[lints] workspace = true` (R10 fails); a member with its own `version = "0.0.0"` instead of
  `version.workspace = true` (R10 fails); `GPL-3.0` in a licence exception (R11 fails); `0BSD` in a licence exception
  (R11 fails).
- `dag::rules::tests::redteam::sec_dsp_03_*` (spec 14 SEC-DSP-03): `daromadar-mcp` → `daromadar-tools` (R12a fails);
  `daromadar-providers` reaching `daromadar-tools` transitively (R12a fails); `ToolRegistry::new` in a file of
  `daromadar-console` (R12b fails); the same call in `daromadar-daemon/src/wiring.rs` (passes); `clippy.toml`
  without the `ToolRegistry::new` entry (R12c fails).
- `dag::rules::tests::redteam::sec_vlt_09_*` (spec 14 SEC-VLT-09): a fixture workspace where `daromadar-daemon`
  declares `tijori-core` with `features = ["reveal"]`, and one where `daromadar-daemon` has a default-off
  `[features]` entry `reveal = ["tijori-core/reveal"]` that `daromadar-cli` enables (R8(d) fails each, on the
  manifest check and on the resolved-feature check).
- `dag::load` parsing of recorded `cargo metadata` and `cargo tree` output fixtures (`xtask/testdata/dag/metadata/`).
- `dag::report` shortest-path output and `--json` shape.
- `verify --release` feature check on recorded `cargo tree -e features` fixtures: a closure with
  `daromadar-tools/dev-tools` fails; a closure with `daromadar-providers/scripted-cli` fails; a `daromadar-cli` or
  `daromadar-daemon` closure with `tijori-core/reveal` fails; a `tijori-cli` closure with `tijori-core/reveal` passes;
  a clean closure passes. The build step's command plan has one `cargo build --release --locked -p <pkg>` per shipped
  package and never one invocation naming both.
- `version::next_version`: no tags → `v0.0.1`; `v0.0.1 → v0.0.2`; `v0.0.99 → v0.1.0`; `v0.99.99 → v1.0.0`;
  `v99.99.99` → `SequenceExhausted`; non-matching tags (`v1.2`, `v0.0.100`, `v1.2.3-rc1`, `0.0.5`, `v0.01.0`,
  `v00.1.0`) and `v0.0.0` ignored; highest by numeric, not lexical, order (`v0.0.10` above `v0.0.9`).
- `version::set_version` on fixture `Cargo.toml` + `Cargo.lock` text: every expected occurrence rewritten, including
  a version-qualified `"<member> 0.0.0"` reference inside a `dependencies` array; registry `[[package]]` entries and
  references untouched, even one with a member's name or the same version; a part above 99, a leading zero
  (`0.01.0`) and `0.0.0` rejected; an occurrence count mismatch fails without writing.
- `models` (integration model cache): the `curl` argument vector for a manifest file (`--proto '=https'`,
  `--proto-redir '=https'`, `-fL`, `--max-filesize <size>`, the `resolve/{revision}/{path}` URL); a size or SHA-256
  mismatch leaves no file at the final path and removes `<path>.partial`; an already-cached, digest-matching file is
  not fetched again (spawner faked).
- `coverage` per-crate aggregation from a recorded LCOV fixture (spec 11 §6.3); threshold boundary 94.99 % fails,
  95.00 % passes; `system` and exempt-file filtering.
- `invariants` on a fixture threat-model text: a `SEC-*` id with a matching test in a `redteam` path component
  passes, one without fails (spec 11 §10.3).
- `canon`: vectors V1–V5 byte-exact and digest-exact; all error vectors in §10.6; permutation invariance of `Set`,
  `Map` and JSON objects; `-0.0` = `0.0`; i64/u64/f64 number tags; proptest round-trip and injectivity.
- `paths::resolve`: macOS and Linux defaults, `XDG_*` overrides, relative `XDG_*` ignored, `DAROMADAR_HOME`,
  `DAROMADAR_CONFIG_DIR`/`DATA_DIR`/`LOG_DIR` taking precedence over `DAROMADAR_HOME`, relative override →
  `RelativePath`, missing `HOME` → `NoHome`; Linux with all three per-directory overrides and no `HOME` resolves
  (`state` = `data`), and missing `HOME` without `DAROMADAR_LOG_DIR` is still `NoHome`; `provider_dir` of `claude`,
  `codex`, `agy` is one component below `<data>/providers`, and `None` for an `api:<name>` provider.
- `define_id!`: Display/FromStr round-trip, output always lowercase hyphenated (uppercase input
  parses, prints lowercase), serde as string.
- `TaintSet`: the five constants equal `0x01, 0x02, 0x04, 0x08, 0x10`; `from_bits(0x20)` and `from_bits(0x8000)` →
  `UnknownTaintBits`; serde round-trip as integer; unknown bits rejected by serde; `names()` order; union is
  monotone (proptest: `a | b` contains `a` and `b`).
- `netblocks::builtin_block`: every `BLOCKED_V4` / `BLOCKED_V6` entry parses and has a unique name; an
  IPv4-mapped IPv6 address is judged by the IPv4 table; an IPv6 address outside `2000::/3` is blocked (cases from
  spec 06 §6.4).
- `control_mac`: `ControlTable` names are exactly `grants`, `policy_versions`, `approvals`, `schedules`, `skills`;
  `mac_input` of a fixed (table, row digest) pair matches a stored vector (`testdata/canon/control_mac.hex`).
- `usage`: `value.is_none() == (source == Unavailable)` enforced by the constructor; derived uncached input never
  underflows (saturating, flagged `Derived`).
- `RunAttemptRef`: `Copy`, equality and hash over all three fields.
- `dispatch::AttemptGate`: `waiting()` and `already_open()` start in their state; `open()` then `close()` is `Closed`;
  `close()` then `open()` stays `Closed`; both calls are idempotent; a clone sees the change
  (`attempt_gate_initial_states`, `attempt_gate_closed_wins_over_open`, `attempt_gate_clones_share_state`); `wait_open`
  returns `Ok` at once when open, wakes on `open()`, returns `GateClosed` at once when closed and wakes with it on
  `close()`, also when `open()` and `close()` both happen before the waiter runs
  (`attempt_gate_wait_open_reports_close`); `wait_closed` wakes on `close()` only
  (`attempt_gate_wait_closed_wakes_on_close_only`). Polled by hand or on a current-thread runtime; no sleeps. This is
  the one list of `AttemptGate` tests; spec 16 refers to it.

Slow tier: none in this spec.

Integration tier (`cargo xtask verify --full` on the dev machine, real toolchain; CI's jobs per spec 11 §8):
- `cargo xtask dag` on the real workspace for all four targets passes.
- Planted-violation check (a `verify --full` step): copies the workspace to a temp dir, adds `reqwest` to
  `zaamin-core`, and asserts `cargo xtask dag` exits 1 with R2 and `cargo deny check bans` fails on the `reqwest`
  wrapper rule.
- `cargo deny check` (licenses, bans, sources, advisories) passes.
- `cargo xtask verify --release` passes on the real workspace.
- MSRV: `cargo +1.94 check --workspace --all-targets --all-features --locked`.
- Every binary starts with the ring provider installed (`daromadar --version`, `tijori --version` exit 0), from the
  crate's implementing milestone on (the skeleton mains of §4 are exempt, §13).
- Daemon start-up guard (§3.4): a build without `dev-tools` given a `[dev]` table, or `DAROMADAR_CRASHPOINT`, exits
  78 with the configuration error and never binds a port; the error text contains `[dev]` (or
  `DAROMADAR_CRASHPOINT` for the environment case), and the same otherwise valid layout without either exits 0
  (spec 11 §7.4 step 3 relies on both).
- Every crate's integration target compiles from `tests/integration/main.rs` (`cargo nextest list --workspace
  --tests --locked` lists `<crate>::integration` targets with their submodule test paths).
- `cargo xtask set-version 0.0.7` in a temp copy of the workspace, then `cargo metadata --locked --offline` and
  `cargo build --locked -p daromadar-cli` pass and `daromadar --version` prints `daromadar 0.0.7` (from M0 on: the
  skeleton main answers `--version`, §4).
- Binary target names: `cargo metadata --locked --no-deps` lists exactly one `bin` target `daromadar` for
  `daromadar-cli` (plus `daromadar-scripted-cli` with `required-features = ["scripted-cli"]` once it exists) and
  exactly one `bin` target `tijori` for `tijori-cli`; no `bin` target is named `daromadar-cli` or `tijori-cli`.
  `cargo build --release --locked -p daromadar-cli`, then `-p tijori-cli`, produce `target/release/daromadar` and
  `target/release/tijori`, the files the release workflow packages (spec 11 §8.2 step 5).
- `cargo xtask it-setup` with `DAROMADAR_IT_MODELS_DIR` set fills the cache in the `FsModelCache` layout and a
  second run downloads nothing; `nuqta-embed`'s real-model tests then find their files.

## Out of scope for v1

- Windows and wasm targets; cross-compiling beyond what the release workflow needs (`daromadar-relay` for the
  container's Linux target, spec 06; `x86_64-apple-darwin` built on the arm64 macOS runner, spec 11 §8).
- Publishing crates to crates.io inside the v1 release workflow (a later, separate `publish` job, §4.1; engine
  crates are kept publishable: path + version deps, own licence, no `daromadar-*` deps).
- sqlx compile-time query macros; `std::simd`; aws-lc-rs/FIPS; ONNX Runtime.

## Decisions taken in this spec

- `daromadar-types`, `daromadar-audit`, `daromadar-policy`, `daromadar-memory` are held to the core I/O rule ("pure"),
  beyond the brief's list.
- R2 also applies to the dev closure of core and pure crates, and `rmcp` is added to the forbidden-in-core list.
- Vocabulary homes: ids, `TrustLevel`, `TaintSet`, `ToolClass`, `TriggerOrigin`, `ProviderId`, the dispatch
  vocabulary (`daromadar_types::dispatch`), the usage type (`daromadar_types::usage`), the blocked-address table
  (`daromadar_types::netblocks`) and the control-row MAC port (`daromadar_types::control_mac`) in `daromadar-types`; `Verdict`, `Obligation`, `ObligationKind`, `Decision`,
  `GrantStore`, `BudgetStore`, `PolicyVersionStore` in `daromadar-policy`; `ProviderStateStore` and `ModelHttpClient`
  in `daromadar-providers`. These modules widen brief §2's one-line description of `daromadar-types`.
- `ToolDispatcher` is one `async_trait` trait in `daromadar_types::dispatch` with
  `dispatch(DispatchRequest) -> ToolResult`; `DispatchRequest.tool` is the tool name (`String`), not a `ToolSpec`
  reference. `daromadar-runtime` implements it; there is no `ToolBridge` port.
- R12: only `daromadar-runtime` and `daromadar-daemon` declare `daromadar-tools`. `daromadar-mcp` and
  `daromadar-providers` depend on `daromadar-types` only; the daemon hands `daromadar-mcp` a `Vec<ToolDescriptor>`
  built from the catalog and an `Arc<dyn ToolDispatcher>`. `daromadar_tools::ToolRegistry::new` is a disallowed
  method with one production call site, the daemon's `wiring` module. Together these enforce spec 14 SEC-DSP-03.
- Cycle-breaking ports: `ScheduleService`, `InteractionService`, `ArtifactStore` (tools → runtime);
  `ConnectAuthorizer` (egress → runtime module `egress_auth`; it is also the `http_request` connect check, so there is
  no `HopAuthorizer` and `daromadar-tools` needs no policy dependency; spec 06 decision 27), `SecretHeaderProvider`
  (implemented inside egress by `VaultHeaderProvider`) and `EgressSink` (egress → daemon, over `OutboxWriter` +
  `AuditLog`); `SandboxTrustStore` (implemented by `daromadar-daemon` over `ControlStore`, called only by
  `SandboxManager`; spec 06 §0, §12.2, decisions 28 and 43); `SandboxLifecycle` (implemented by `SandboxManager`, called only by the daemon's `RunLifecycle`
  implementation; the runtime never names it); the runtime's own `RunLifecycle` port (spec 12 §17.3, implemented by
  the daemon over `SandboxManager`, resolution A8); `ControlMacKey` (types; implemented by the daemon, used by
  policy, runtime and store-pg); `TurnCredentials` (types; implemented by `daromadar-runtime`, called by
  `daromadar-mcp`) and `AttemptRevocations` (types; implemented by `daromadar_mcp::McpAttemptWatch`, called by
  `daromadar-runtime` when an attempt's gate closes and after each attempt-ending or run-cancelling commit);
  `Embedder` in `nuqta-core`. Spec 16 §4.2
  is the single definition of the token types and both credential traits.
- `SandboxLocks` is an in-process FIFO lock map inside `daromadar-sandbox` (spec 06 §12.1), not a port and not
  zaamin keyed locks (spec 01 §5.5 has no in-step or external lock API).
- Allowed-dependency changes against the earlier draft: runtime + `daromadar-otel`, `daromadar-egress`,
  − `tijori-core`, never `daromadar-sandbox`; store-pg + `daromadar-policy`, `daromadar-providers`; memory +
  `daromadar-audit` (normal), `nuqta-embed` (dev exception) and an optional normal `nuqta-embed` edge
  (`default-features = false`) enabled only by memory's `test-util` feature (`TEST_FEATURE_EDGES`, R1), for
  `daromadar_memory::test_util::MemoryService::in_memory_for_tests`; xtask + `nuqta-embed` (default features off,
  manifest constants only) and `sha2`, for the integration model cache; sandbox + `daromadar-egress`, `tijori-core`; mcp =
  types only; providers = types only; console = types only (− runtime, policy, audit, otel; spec 09 §1 and
  decision 1); cli = daemon, types, console (`wire`), adapters (R5) and an optional `daromadar-providers` enabled
  only by feature `scripted-cli` (no audit or policy edge: offline commands go through `daromadar_daemon::offline`).
- R6: `daromadar-runtime` declares `daromadar-egress` and `daromadar-memory` only of the four; it reaches the
  scrubber types through `daromadar-tools` and implements no sandbox port.
- R6 exempts the composition root `daromadar-daemon`, which necessarily declares every library.
- `daromadar-providers` has no egress dependency; raw-API HTTP goes through the injected `ModelHttpClient`, adapted
  from `daromadar-egress` in the daemon (spec 05).
- `daromadar-daemon` is a library (composition root); the only daromadar binary package is `daromadar-cli`, whose
  shipped binary target is `daromadar`.
- The shipped binaries are named by explicit `[[bin]]` targets with `autobins = false`: `daromadar` in `daromadar-cli`
  and `tijori` in `tijori-cli` (§4). Cargo would otherwise name them after the packages, and the release archives,
  `CARGO_BIN_EXE_daromadar` (spec 11 §5.1, spec 12) and `CARGO_BIN_EXE_tijori` (spec 04 §18) depend on these names.
  The M0 skeleton mains of both CLIs answer `--version`, so `v0.0.1`, the first release, already reports its version
  (spec 11 §8.2 step 3).
- `daromadar-cli` may depend on `daromadar-daemon` (for `serve` and every offline command, including `audit verify`
  and `policy check --file`, through `daromadar_daemon::offline`, spec 09 §1), on `daromadar-types`, on
  `daromadar-console` for the `wire` module (`/api/v1` DTOs + SSE decoder), on adapter crates (R5), and (feature
  `scripted-cli` only) on `daromadar-providers` for the `daromadar-scripted-cli` binary target. It never declares
  `daromadar-audit` or `daromadar-policy`.
- `daromadar-console` depends on `daromadar-types` only; the daemon implements the console's service traits
  (spec 09 §6), which keeps the console fast-tier testable.
- `daromadar-store-pg` re-exports `PgPool` and `connect_pool`; one pool is shared by all pg adapters; no other
  daromadar crate names `sqlx`.
- `keyring` lives only in `tijori-cli` and `daromadar-daemon` (`system::OsKeychain`, implementing tijori-core's
  `KeychainBackend` trait); `tijori-core` has no `keychain` feature.
- `rmcp` is used only by `daromadar-mcp`, with features `server` and `transport-streamable-http-server`; the sandbox's
  Playwright MCP client is hand-written (spec 06).
- Ed25519: one implementation, `ed25519-dalek`, used by `tijori-core` (spec 04) and `daromadar-audit` (spec 08 §1,
  which owns the audit crypto). `ring` is in the workspace only as the rustls provider; no crate calls its
  signature API.
- `model2vec-rs` is not a dependency and is banned; `StaticEmbedder` re-implements Model2Vec inference (spec 02).
- ClickHouse is written over its HTTP interface with `reqwest` from `daromadar-otel`; the `clickhouse` crate is not
  used (not researched).
- DNS resolution in egress goes through a `Resolver` trait whose system impl uses `tokio::net::lookup_host`; no
  `hickory` (not researched).
- No direct `rand` dependency; in-house SplitMix64/xoshiro for seeded randomness. `TaintSet` is a hand-rolled `u16`
  newtype with fixed bits `WEB = 1<<0, BROWSER = 1<<1, HTTP = 1<<2, UNTRUSTED_MEMORY = 1<<3,
  FILE_FROM_NETWORK = 1<<4`; unknown bits are rejected on decode; bits are never reused; no `bitflags` dependency.
- `canon` is the only hashing encoding: per-domain restrictions (no floats in audit payloads or tool arguments) are
  validation steps, not alternative encodings; `u16` values encode as `U32`.
- `TEST_FEATURES = [test-util, testkit, mock, dev-tools, scripted-cli]` (identical to spec 11 §7.4) are kept off
  shipped builds by R8 and `cargo xtask verify --release`. Engine cores name their test feature `testkit`
  (zaamin-core, nuqta-core, nuqta-embed, silsila-core, tijori-core; resolution A10); `daromadar-*` crates use
  `test-util`, including `daromadar-console`'s fakes (`daromadar_console::test_util`, spec 09 §1); the earlier
  `testing` feature name is dropped. There is no
  `test-provider` or `test-tools` feature (no `api:scripted` provider, no `CountingEffect`; `dev_effect_append` is
  the only test-only tool). `scripted-cli` is a feature of `daromadar-providers` (module `scripted`) and of
  `daromadar-cli` (`required-features` binary `daromadar-scripted-cli`). A daemon built without `dev-tools` refuses
  `[dev]` and `DAROMADAR_CRASHPOINT`; a `dev-tools` build shows a permanent banner. One crash seam, spec 12 §17.5's
  `CrashPoints` (`NoCrashPoints` in production, `AbortingCrashPoints` in `daromadar-daemon` under `dev-tools`), armed
  only by `[dev] crashpoint` / `DAROMADAR_CRASHPOINT`.
- Extra disallowed methods: `std::env::var_os`, `vars`, `vars_os`, `home_dir`, `std::thread::sleep`,
  `daromadar_tools::ToolRegistry::new`, `jiff::Timestamp::now`, `jiff::ZonedDateTime::now` (jiff 1.x; the earlier
  `jiff::Zoned::now` named the 0.2 type and matched nothing), `jiff::tz::TimeZone::system` and `try_system`,
  `std::time::SystemTime::elapsed`, `std::time::Instant::elapsed`, `std::env::temp_dir`, `std::env::current_dir`,
  `rand::random`, `rand::random_range`, `rand::random_iter`, `uuid::Uuid::new_v7`, `uuid::Timestamp::now`,
  `getrandom::fill_uninit`, `getrandom::u32`, `getrandom::u64` (the `elapsed`, `TimeZone`, `temp_dir`, `current_dir`
  and `rand::random*` entries and the jiff rename were found in the M0 review: each let a pure crate read the clock,
  the host zone, the environment or a thread-local RNG past the lint); `uuid::Uuid::new_v4`, `rand::thread_rng`,
  `rand::rng`, `rand::random*` and `tokio::process::Command::new` carry `allow-invalid = true` (feature-gated items);
  `allow-print-in-tests = true`. `std::env::args`/`args_os` are not listed (the skeleton mains read `args_os()`, and
  clap reads them inside a dependency). `tokio::time::Instant::now` and `elapsed` are not listed (spec 06 §6 relies on
  tokio's paused test time). Observed clippy 0.1.100 behaviour for paths that do not resolve is recorded in §5 and
  replaces the earlier probe.
- Extra workspace lints: `expect_used = "deny"` (brief) plus `print_stdout`, `print_stderr`, `mem_forget`,
  `await_holding_lock`, `unimplemented`.
- `rust-toolchain.toml` pins `1.100.1`; MSRV 1.94 is checked by `cargo +1.94 check` inside `cargo xtask verify
  --full` (the full local gate) and by CI where spec 11 §8 schedules it (owner decision D11 makes CI part of M0).
- MSRV stays 1.94; `f32::algebraic_*` is not used and nuqta keeps deterministic multi-accumulator f32 loops
  (resolution B1).
- `[profile.dev.package."*"] opt-level = 2`, plus `opt-level = 2` for the workspace members `nuqta-core` and
  `nuqta-hnsw` so the slow-tier recall matrix (spec 02 §22) runs in reasonable time; their fast-tier coverage is
  measured on that optimised build. `xtask` has `opt-level = 1` (2026-11-30): on the dev machine (8 physical cores) the
  test that checks the probe registry against all specs takes 35 ms of CPU instead of 55 (it took 102 ms of wall time
  alone at a load of 37, against the fast tier's 100 ms). Most older tests of `xtask` gain little; the table tests of the
  step P evaluators took 60 to 94 ms of CPU without it and take up to about 40 ms with it (the quieter of two runs). No
  coverage gate covers `xtask`.
- `age` is a default-off feature of `tijori-core`; `tijori-cli` enables it by default, `daromadar-daemon` forwards
  it as its own default-off feature `age`, and `daromadar-cli` enables `daromadar-daemon/age` by default for
  encrypted backups (resolutions B4, B10). The `age` crate stays wrapped to `tijori-core` in `[bans]`, so backup
  encryption goes through a `tijori-core` helper, not a direct `age` edge in the daemon (spec 10 §10.2 confirms it;
  the `[bans]` wrapper list stays `tijori-core` only). `tijori-cli` enables `age`, `fs` and `reveal`;
  `daromadar-daemon` enables `fs`. `tijori-core`'s `fs` feature (spec 04) keeps its file I/O inside `system::FileCheckpointStore`, which is allowed for a core crate because R2/R3
  check crates and tokio features, and `system` modules are the sanctioned I/O location.
- OTel workspace features are `trace` + `logs` only (no `metrics`; spec 08 exports no metrics in v1).
- `canon` magic `DRCN`, version `0x01`, tag 0 = domain label, 16 MiB cap, JSON number tags, `-0.0` normalisation,
  domain-suffix versioning.
- One directory resolver, `daromadar_types::paths::resolve`; overrides `DAROMADAR_CONFIG_DIR`, `DAROMADAR_DATA_DIR`,
  `DAROMADAR_LOG_DIR` (per directory) over `DAROMADAR_HOME` (whole tree), and these four are the complete override set
  (spec 10 §9.1 repeats it; units export only these); Linux state default `~/.local/state/daromadar`, except that with
  `DAROMADAR_LOG_DIR` set and no source for `state` (no `DAROMADAR_HOME`, absolute `XDG_STATE_HOME` or `HOME`) `state`
  = `data`, so a unit's exported variables alone resolve (found in the M0 review: spec 10's unit test resolves the
  unit's environment without `HOME`); Linux logs `<state>/logs`; relative XDG values ignored, relative daromadar
  overrides rejected.
- redb adapters and `daromadar-relay` (lib target, `system` module excluded) are in the `Fast95` coverage gate.
- Spec 11 owns the `.config/nextest.toml` text and the coverage commands (LCOV, `coverage fast|merged|ratchet`); this
  spec keeps only the tier conventions. There is no `DAROMADAR_IT_REDB` variable.
- Per-crate coverage threshold computed by `cargo xtask coverage`, not one aggregate `--fail-under-lines`;
  `system` modules are excluded from the fast-tier measurement. `COVERAGE_EXEMPT_FILES` holds exactly the two
  `nuqta-embed` model runners (`src/candle_bert.rs`, `src/static_embedder.rs`; spec 02 §20.4, spec 11 §6.1).
- xtask subcommands are listed in §9.1, including `invariants`, `lint-deploy`, `asset-licences`, `images pin`,
  `schema-snapshot` and `verify --release`; `verify` runs `asset-licences`, `invariants` and `lint-deploy`.
- Vendored front-end licences (owner decision D9): 0BSD is accepted for vendored front-end assets only (htmx 2.0.11
  and its SSE extension, licence verified from the upstream LICENSE and npm metadata). Each such file has an entry in
  the root `THIRD-PARTY` notice, and `cargo xtask asset-licences` checks `VENDORED.toml` against that rule and the
  notice. The `deny.toml` crate allowlist is unchanged (§6).
- `multiple-versions = "warn"` with documented `skip` entries for the age-driven RustCrypto duplicates, revisited
  once after the first real lockfile (resolution B1); `deny-multiple-versions` for `ring` and `rustls`.
- `daromadar_types::netblocks` uses spec 06 §6.4's names (`BlockedRange`, `BLOCKED_V4`, `BLOCKED_V6`,
  `builtin_block`, `Overridable`); the scope-aware `classify` is in `daromadar-egress::ip`.
- `TurnCredentials::lookup` accepts attempts in states `starting`, `running` and `paused` with an unrevoked,
  unexpired durable hash (resolution A2).
- The workspace member list is explicit and is the only definition, as are rules R1–R12 (resolution A11).
- Compose file location `deploy/compose.yaml` (spec 10); container build files `containers/<image>/Dockerfile`
  (spec 06); example configs under `config/`.
- New direct dependencies recorded as **Probe** rows in §12: `tokio-util`, `image`, `rustix` (providers and, for
  `setrlimit(RLIMIT_CORE)`, the daemon), `hex`, `parking_lot`, `opentelemetry-appender-tracing`, plus direct
  `subtle`; `ed25519-dalek` (already a Probe row for tijori-core) gains `daromadar-audit` as a second user. `globset`
  is not used (spec 06 decision 17; `workspace_glob` runs `rg --glob` in the container, spec 16).
- R8(d) `RESTRICTED_FEATURES`: `tijori-core/reveal` may be enabled only by `tijori-cli` and must not appear in the
  normal or dev closure of any `daromadar-*` crate; `cargo xtask dag` checks manifests and resolved features, the
  release check also checks the `daromadar-cli` and `daromadar-daemon` closures (spec 04 §11.1, resolution B4, spec 14
  SEC-VLT-09). This extends R8 instead of adding an R13, so the rule set stays R1–R12 (resolution A11).
- `daromadar_types::control_mac` holds exactly one trait, spec 07 §9.5's `ControlMacKey` (with `ControlTable`,
  `MacStatus` and the `mac_input` helper), implemented by `daromadar-daemon` with HMAC-SHA256 over tijori
  `derive_subkey("daromadar.control-mac/v1")` (resolution B7). Spec 12's proposed `ControlMac { sign, verify }` +
  `ControlMacError` is not adopted: specs 07, 13 (§6.10) and 14 already use `ControlMacKey`, and two MAC traits for
  one key would split the envelope. The daemon gains `hmac` and `sha2`.
- `nuqta-core` and `nuqta-hnsw` coverage at `opt-level = 2`: source-based coverage counters are placed before
  optimisation, so `Fast95` is measured on the optimised build; probe PZ-00-2 compares opt-level 0 and 2 and
  falls back to a coverage-only cargo profile (`coverage-o0`) if they differ by more than 0.5 percentage points
  (§9.2). The probe runs when `m3-nuqta-core` closes, not at scaffold, because the M0 skeletons have no lines or
  tests to measure; and the fallback is a profile, not a `--config` override, because cargo-llvm-cov has no
  `--config`, cargo does not pass a global `--config` on to an external subcommand, and the per-package profile key
  has no working environment-variable form (all observed in the M0 review, 2026-11-30).
- Binary crates (`tijori-cli`, `daromadar-relay`, `daromadar-cli`, `xtask`) keep all logic and tests in
  `src/lib.rs`; `src/main.rs` is thin. The fast tier and coverage run `--lib` only, so tests in `main.rs` would never
  run (round-2 review AG-B-14).
- The M0 skeleton binaries (spec 11 §3.1: `fn main() {}` for `daromadar-relay`; the std-only `--version` main of §4
  for `daromadar-cli` and `tijori-cli`) are exempt from the ring-provider rule of §13 until the crate's implementing
  milestone, so spec 00 and spec 11 do not conflict.
- Integration target root is `tests/integration/main.rs` (target `integration`), with the shared harness in
  `tests/support/mod.rs`; `tests/integration.rs` cannot hold `mod pg;` submodules under `tests/integration/`
  (E0583). Live tests are selected only with `--ignore-default-filter -E 'test(/(^|::)live::/)'` (spec 11 §5.2).
- The release check and the release workflow build `daromadar-cli` and `tijori-cli` in separate cargo invocations,
  because one invocation unifies features and would compile `tijori-core/reveal` into `daromadar`.
- Versioning (owner decisions D10, D11, §4.1): the repository holds `0.0.0` everywhere; `cargo xtask next-version`
  computes the next `v{0-99}.{0-99}.{0-99}` tag (first `v0.0.1`) and `cargo xtask set-version` stamps the workspace
  version, internal dependency requirements and member `Cargo.lock` entries in the release job's checkout only; no
  bump commits; `.github/workflows/{ci.yml,nightly.yml,release.yml}` are in the tree from M0 (spec 11 §8 owns their
  text; the slow tier and `integration-full` run from `nightly.yml`, never from `ci.yml`);
  crates.io publishing is a later, separate job.
- `RunAttemptRef { run_id, turn_id, attempt }` lives in `daromadar_types::ids` (§15.6) for spec 05's
  `ModelHttpRequest.run`; the daemon's `ModelHttpClient` adapter maps it to spec 06's `RunHolder` and calls
  `HttpClient::execute_streaming`.
- `daromadar-memory` exposes `test_util::MemoryService::in_memory_for_tests(clock, ids)` behind its `test-util`
  feature, over an optional `nuqta-embed` edge (`default-features = false`) allowed only from that feature
  (`TEST_FEATURE_EDGES`); the dev exception for its own tests stays.
- `cargo xtask it-setup` provisions the pinned model cache for `DAROMADAR_IT_MODELS_DIR` with a spawned `curl`
  (https-only, size cap, SHA-256 check, `.partial` then rename); xtask gains `nuqta-embed` (manifest constants only)
  and `sha2`, and uses no Rust HTTP client.
- `opentelemetry-http` is a `reqwest` wrapper next to `opentelemetry-otlp` (it is otlp's `reqwest-blocking-client`
  transport and a direct parent of reqwest).
- `[advisories] ignore` holds `RUSTSEC-2024-0436` (`paste`, unmaintained, via `gemm`/candle-core and `tokenizers`)
  with a reason and a 2027-06-01 review date.
- No new crates beyond brief §2.
- `ed25519-dalek` is pinned to the 3 line (3.0.0, BSD-3-Clause, MSRV 1.85) with `default-features = false,
  features = ["zeroize"]`. §4 first listed `features = ["std", "zeroize"]`, but 3.x has no `std` feature (the crate
  is no_std + alloc), so probe PZ-00-6 (and spec 08's PZ-08-2) is recorded as `changed` in `xtask/probes.toml`; the
  API names spec 08 §1 uses exist in 3.0.0. §4 and the §12 row now carry the resolved line.
- `daromadar-types` has no `getrandom` dependency (row 17): it defines the `Entropy` trait, and its `system` module
  holds `SystemClock`, `UuidV7Gen` and `env::ProcessEnv` but no entropy source. The OS-backed `system::OsEntropy`
  for the daromadar crates is in the composition root `daromadar-daemon` (row 31 gains `getrandom`, system module
  only; §11.2), as M0 implemented it.
- The `xtask dag` fixtures live under `xtask/testdata/dag/` (`graphs/*.json` for the rule tests, `metadata/` for the
  recorded `cargo metadata` and `cargo tree` output), as M0 laid them out (§Tests).
- M0 review, rule and table changes (2026-11-30):
  - R10 also requires `version.workspace = true`. A member with its own `version` passed `cargo xtask dag` and the
    `0.0.0` check of CI, then failed `cargo xtask set-version` in the release workflow.
  - `set-version` also rewrites version-qualified member references inside `Cargo.lock` `dependencies` arrays,
    selecting lockfile packages by identity (sourceless, named like a member), and rejects leading zeroes and
    `0.0.0` (§4.1). `set-version --check` (run by CI's `lint` job) and `tag-version` are added, so a change that
    breaks the stamp fails its pull request, and the workflow reads a tag's version in one place.
  - Version tags are canonical: `^v(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)$` other than `v0.0.0`. The
    earlier `[0-9]{1,2}` parts accepted `v0.00.01`, whose spelling differs from the stamped `0.0.1`, so a resume of
    such a tag could never pass the `--version` check (spec 11 §8.2).
  - R8(e): a non-test feature must not reach a test feature of its own crate. (a)–(c) let
    `clock-support = ["test-util"]` carry a test feature into another crate's normal build.
  - R11 also forbids a `0BSD` licence exception: D9 accepts 0BSD for vendored front-end assets only.
  - `[workspace.lints.cargo] unused_workspace_dependencies = "allow"` is part of §4: Cargo 1.100 prints about 86
    "unused workspace dependency" warnings while most members are skeletons that do not use their §12 entries yet.
    Cargo 1.94 (the MSRV check, §7) warns once per manifest that it does not know the key; that is expected.
  - §12 gains the xtask-only rows `anyhow`, `regex`, `semver`, `toml_edit` and `walkdir`, which M0 used without a
    row. It settles `base64` and `tokio-util` from the M0 lockfile. The other **Probe** rows stay scaffold pins until
    the milestone that first uses each crate.
  - §5 gains the `elapsed`, `TimeZone`, `rand::random*`, `temp_dir` and `current_dir` entries, and the jiff 1.x
    name `ZonedDateTime::now`.
- Owner decision (2026-11-30), probe server dependencies of `xtask`. Question: may `xtask` depend on `rmcp`, `tokio`
  and `axum` for the step P probe server (spec 11 §3.2: "a minimal rmcp Streamable-HTTP server … like production"),
  or must it use a hand-written server? Owner's choice: "Allow them in xtask". Row 33 lists them as "probe server
  only": `rmcp` with the workspace line unchanged (`server` + `transport-streamable-http-server`, default features
  off), `tokio` with `rt`, `net`, `macros`, `time`, `signal`, `sync`, and `axum` from the workspace line. Only
  `xtask/src/probes/server*` and the runner that starts it use them. The `deny.toml` wrappers of `rmcp` and `axum`
  (§3.3, §6) add `xtask`, so a stray direct edge from any other crate still fails `cargo deny`. xtask stays outside
  the closure rules (§9.1), so R2 is unaffected.
- `AttemptGate` (step P, 2026-11-30, F1 and F3 of spec 11 decision 55; spec 14 decisions 53, 54) is a plain type in
  `daromadar_types::dispatch`, not a port: the harness and the dispatcher must share one synchronous switch, and
  `daromadar-types` is the only crate both `daromadar-providers` and `daromadar-runtime` see. A queued event
  (`ProviderEventSink`) could not close admission before a signal. It uses `tokio-util`'s `CancellationToken`, which
  row 17 already allows, so no dependency is added. It carries no timer; `wait_open` is bounded by its caller.
- `CanaryTokens` (spec 16 decision 59, spec 05 decision 64) is a port in `daromadar_types::dispatch`:
  `daromadar-providers` needs a self-test bearer from `daromadar-mcp`, and neither may depend on the other. No new crate
  edge or dependency.
- PZ-00-7 is `changed` (2026-12-04, from the source of reqwest 0.13.5 and sqlx-core 0.9.1; spec 11 decision 63):
  without an installed provider, reqwest's `rustls-no-provider` panics at client construction instead of failing
  with an error, and sqlx always uses its own ring provider. §13 says so. The rule is unchanged: every binary installs
  the ring provider first thing in `main`, so the panic is reached only by code that builds a client before it, and a
  test that builds a reqwest client calls the helper first. No dependency or feature changes.
- Interface fixes found while planning M2 (2026-12-04; spec 11 decision 65; no owner choice). (1) §15.7: the
  authentication-row digests of spec 13 §6.11 had no home; `daromadar_types::auth_mac` holds them and their vectors,
  so the daemon (which verifies, spec 09 §6) and every test share one implementation; §10.4 lists the four domains and
  spec 05's four provider digest domains. (2) §3.3: `daromadar-store-pg` exports the migration-pass functions too, and
  its row-inspection and tamper helper reaches the CLI's tests through `daromadar-daemon`'s `test-util` re-export, so
  no crate outside the adapters names `sqlx`. (3) §3.4: `test-util` covers the contract macros, `MemAuditLog::tamper`,
  `RecordingTelemetry`, `MemControlStore::force_call_state` and the store-pg helper, while the mem impls are always
  compiled; `dev-tools` is forwarded to `daromadar-runtime` (the `DevLog` binding arm) and defined on `daromadar-cli`,
  which forwards it to the daemon. (4) §2: rows 25, 27, 28 and 29 name the `tokio` features their specs already use
  (row 27 uses `futures` instead of `futures-core`, and spec 05's `Router` holds its config in an
  `RwLock<Arc<RoutingConfig>>`, because `arc-swap` is not in that row); row 25 names `uuid`; row 32 gains the
  dev-dependency `rustix` for the signals its integration tests send; `ArtifactStore` is implemented by the daemon,
  as spec 16 §9.8 and spec 13 §12 already said; row 25 says that `ToolCtx` and `ToolServices` gain their memory,
  egress, sandbox and vault fields with the milestones that build them. (5) §15.2: `CancelSignal` is written as the code
  has it (private fields, methods); `AuthenticatedTurn` gains `trace: Option<TraceContext>`, the parent of spec 08's
  S13 span. Every added dependency is a crate already in §12, and none is added to a core, core-ish or pure crate, so
  R2 and R3 hold; no rule R1 to R12 changes.
- cedar-policy and `chrono` (2026-12-04; spec 11 decisions 68 and 71): cedar-policy 4.15.0 enables cedar-policy-core's
  default `datetime` feature, which pulls in `chrono` 0.4 (RUSTSEC-2026-0543, unmaintained), and no 4.x release avoids
  it (found 2026-12-04 while settling PZ-07-1: `cedar-policy-core` has `default = ["ipaddr", "decimal", "datetime"]`,
  and `cedar-policy` and `cedar-policy-formatter` depend on it without `default-features = false`). `chrono` is allowed
  only as a dependency of `cedar-policy-core` (a `wrappers` entry on its §6 ban) and the advisory is ignored with a
  reason and a review date of 2027-06-01; every other path to `chrono` stays banned, and daromadar code never names it.
  Owner decision 14 of 2026-12-04, question: "The Cedar policy engine that daromadar's policy layer is built on
  (cedar-policy 4.15.0, the newest release) always pulls in the `chrono` date crate, which daromadar's dependency rules
  ban and flag as unmaintained (RUSTSEC-2026-0543). The policy package in M2's third round cannot build until this is
  settled. How should it be handled?"; answer: "Allow it only inside Cedar (Recommended)".
- §10.4 lists a fifth provider domain, `daromadar.provider.baseline.v1` (found while building M2, 2026-12-04; spec 05
  decision 88; no owner choice): spec 08's `provider.version_certified` carries a `baseline_digest`, which had no
  domain, so its encoding was unnamed. Spec 05 §4.4 defines it over the provider id and the stored `init_baseline`.
  It is a new domain with its own label, so no existing digest changes and no two kinds of value share an encoding.
- `subtle`'s §12 row, left "line and features at scaffold", is settled by its first user (daromadar-mcp at M2,
  2026-12-04): line 2, version 2.6.1 (already in `Cargo.lock`), no features; its licence was checked before.
- R7's `NATIVE_ALLOW` gains `psm` and `stacker` (2026-12-23). Every `cedar-policy-core` release since 2.0 has
  `stacker` as a required dependency; `stacker` and `psm` build native code with `cc` (`psm` assembles one
  architecture file and links no system library), so `cargo xtask dag` failed R7 as soon as `daromadar-policy` added
  Cedar. The build already needs a C compiler for `ring`, and the stack guard lets Cedar refuse a deeply nested policy
  instead of crashing. Every other native build stays banned. Owner decision 15 of 2026-12-23, question: "The Cedar
  policy engine (every release since 2.0) depends on `stacker` and `psm`, two small Rust-project crates (MIT OR
  Apache-2.0) that assemble a few lines of CPU assembly at build time so Cedar can refuse deeply nested policies
  instead of crashing on a stack overflow. daromadar's dependency rule R7 allows native build code only from `ring`, so
  the policy engine package (M2 round 3) is stopped. How should this be handled?"; answer: "Allow psm and stacker
  (Recommended)". `petgraph` also enters the tree, but only as a build-time dependency of `lalrpop` under
  `cedar-policy-core`; daromadar code still never uses it.

## Changes from the Gemini draft

- Names: `munshi-*` → `daromadar-*`, `munshid` → `daromadar serve` inside the single `daromadar` binary,
  `suraagh-*` → `nuqta-*`, `munshi-harm` → `daromadar-console` (D2, D3).
- Removed `munshi-channels` (no chat integrations in v1, D1). Added `zaamin-valkey`, `nuqta-embed`,
  `daromadar-audit`, `daromadar-egress`, `daromadar-relay`, `daromadar-tools`, `daromadar-runtime`,
  `daromadar-store-pg`, `daromadar-daemon`, `xtask`; the embedder moved out of the HNSW crate
  [consult: agy P1 specs/00].
- `resolver = "2"` → `"3"`; `rust-version` 1.85 → 1.94 (sqlx 0.9) [research: deps Q0-msrv].
- The workspace's own version is `0.0.0` in the repository and is stamped at release build time by `cargo xtask
  set-version` after `cargo xtask next-version` (owner decisions D10, D11; §4.1); there are no version-bump commits.
- All version numbers removed from manifests; current lines are in §12. Every Gemini pin was stale (sqlx 0.8,
  redb 2.4, OTel 0.28, RustCrypto 0.10 line, cedar 4.4, bollard 0.18, reqwest 0.12) [research: deps summary].
- sqlx `runtime-tokio-rustls` (removed in 0.9) → `runtime-tokio` + `tls-rustls-ring-native-roots`; dropped `chrono`
  and `macros` [research: deps Q1-sqlx].
- reqwest `rustls-tls` (renamed) → `rustls-no-provider` with an installed ring provider [research: deps Q1-http].
- opentelemetry-otlp: dropped `grpc-tonic`; http-proto only [research: clickstack Q4b].
- `chrono` → `jiff` + `croner` (RUSTSEC-2026-0543) [research: deps Q6-chrono].
- `fred` ("BSD-3") → `redis` (BSD-3-Clause); fred is MIT and dormant since 2025-02-27 [research: deps Q2-fred-license].
- `fastembed`/ONNX → candle plus nuqta's own Model2Vec static inference with pure-Rust tokenizers; the `model2vec-rs`
  crate is not used because it forces `tokenizers/esaxx_fast` [research: vector Q3a, Q4a, Q4f]; `hnsw_rs` → own HNSW
  [research: vector Q1a, Q1e]; `totp-rs` → own RFC 6238 (brief §9).
- Gemini's `petgraph` + `ArcSwap` graph arena → spec 03's own `RwLock` index arena (no graph crate).
- `deny.toml`: removed the global `MPL-2.0` allowance (contradicted CLAUDE.md) [consult: codex P1 specs/00]; removed
  the obsolete `version = 2`; added `[graph] targets`, explicit bans for OpenSSL/native-tls/aws-lc, DAG wrappers,
  `[advisories] unmaintained = "all"`, `[sources]` allowlist [research: deps Q2-webpki, Q5-cargo-deny]. agy's
  suggestion to allow an `OpenSSL` licence for ring is not taken: ring 0.17.14 declares "Apache-2.0 AND ISC"
  [research: deps Q2-license-sweep].
- DAG test via `cargo metadata --no-deps` in a daemon test → `cargo xtask dag` over the full resolved graph per
  target, with normal/dev/build edges and per-package features, plus cargo-deny wrappers [consult: codex P1 specs/00];
  added R12 so that MCP and providers cannot reach tool handlers except through the dispatcher.
- Top-level `migrations/` → per-crate migrations into per-family PG schemas.
- Added `clippy.toml` `disallowed-methods`, test tiers (nextest text in spec 11), `rust-toolchain.toml`, the `canon`
  encoding, the shared `daromadar-types` vocabulary and directory/port conventions.
- `IdGen::next_u128` → `IdGen::new_id() -> Uuid` (v7); added `Entropy`; `SimulatedClock` stays behind `test-util`,
  and every test/dev feature is kept out of shipped builds (R8, release check).
- `expect_used` raised from warn to deny (brief §3); members must opt into workspace lints (R10)
  [consult: codex P1 specs/00].

## Open questions

- Whether cargo-deny accepts the deprecated `MIT/Apache-2.0` slash form found in some transitive crates without a
  `[[licenses.clarify]]` entry [research: deps open questions]; answered by the first `cargo deny check`.
