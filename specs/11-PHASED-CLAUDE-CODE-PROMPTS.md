# 11 — Phased TDD Build Plan & Ready-to-Paste Claude Code CLI Prompts

Every phase ends with deterministic green unit tests (`cargo test --workspace --lib` in `<2s`) and `cargo llvm-cov --workspace --lib --fail-under-lines 95`.

> **Parallel Fleet Acceleration:** Because **Phases 1, 2, 3, and 4** (`zaamin`, `suraagh`, `silsila`, `tijori`) share **zero** cross-dependencies after Phase 0 scaffolds the workspace, you can run **4 parallel `claude` / `codex` CLI workers in separate `git worktree` directories simultaneously** and merge them cleanly before Phase 5!

---

## Phase 0 — Workspace Scaffold, License Gate & DAG Enforcement

**Prompt for Claude Code CLI:**
```text
Read CLAUDE.md and specs/00-WORKSPACE-AND-UNIX-DAG.md completely.
1. Initialize the full 25-crate Cargo workspace structure, root Cargo.toml, deny.toml, rust-toolchain.toml, migrations/, and config/ example files.
2. Put `#![forbid(unsafe_code)]` in every crate's lib.rs / main.rs.
3. Implement `munshi-types` (deterministic Clock, SimulatedClock, IdGen, WorkspaceId, ActorId, TraceContext).
4. Implement `crates/munshid/tests/dag_lint.rs` verifying zero lateral dependencies between `zaamin-*`, `suraagh-*`, `silsila-*`, and `tijori-*`, and zero DB/network crates inside `*-core` crates.
5. Run `cargo check --workspace`, `cargo clippy --workspace -- -D warnings`, `cargo deny check`, and `cargo test --workspace`. Fix any issues before finishing.
```

---

## Parallel Wave (Phases 1–4 Can Run Concurrently in Separate Git Worktrees!)

```bash
# Optional parallel worktree setup after Phase 0 commit:
git worktree add ../munshi-wt-zaamin -b feat/zaamin
git worktree add ../munshi-wt-suraagh -b feat/suraagh
git worktree add ../munshi-wt-silsila -b feat/silsila
git worktree add ../munshi-wt-tijori  -b feat/tijori
```

### Phase 1 — `zaamin` Durable Execution Engine
```text
Read CLAUDE.md and specs/01-ZAAMIN-DURABLE-ENGINE.md completely.
1. Implement `zaamin-core`: RunStatus, RetryPolicy, JournalStore trait, WakeSignal trait, WorkflowContext (`step`, `awakeable`, `sleep_ms`, `with_lock`), non-determinism detection, cron schedule evaluator, `MemJournal`, and `assert_journal_contract!`.
2. Implement `zaamin-pg`: SQLx PostgreSQL `SKIP LOCKED` store + `fred` Valkey Pub/Sub wake notifier matching `0001_zaamin_durable.sql`.
3. Write unit tests + `proptest` multi-worker crash/replay fuzz tests in `zaamin-core` achieving >=95% line coverage (`cargo llvm-cov -p zaamin-core --lib --fail-under-lines 95`).
```

### Phase 2 — `suraagh` Standalone Geometric Vector Engine
```text
Read CLAUDE.md and specs/02-SURAAGH-VECTOR-ENGINE.md completely.
1. Implement `suraagh-core`: VectorStore & Embedder traits, DistanceMetric (`Cosine`, `Dot`, `Euclidean`), VectorQuantization (`F32`, `F16`, `Int8Scalar`), PayloadFilter + RoaringBitmap evaluator, `ExactBruteForceStore`, and `assert_vector_store_contract!`.
2. Implement `suraagh-hnsw` (pure-Rust HNSW + tombstones + two-stage quantized rescoring + `fastembed` local ONNX provider), `suraagh-redb`, `suraagh-pg`, and `suraagh-qdrant` (`qdrant-client` gRPC adapter).
3. Verify Recall@10 >= 0.95 against `ExactBruteForceStore` across all 3 distance metrics and quantizations, and verify >=95% unit coverage on `suraagh-core` and `suraagh-hnsw`.
```

### Phase 3 — `silsila` Bi-Temporal Property Graph Engine
```text
Read CLAUDE.md and specs/03-SILSILA-BITEMPORAL-GRAPH.md completely.
1. Implement `silsila-core`: GraphNode, BiTemporalEdge, Cardinality (`FunctionalSingle` auto-invalidation vs `MultiValued`), `petgraph` + `ArcSwap` arena, `TemporalQuery` (`ActiveAt` vs `LedgerAsOf` time-travel), `<200µs` Personalized PageRank spreading activation, deterministic token-budget context packer, `MemGraphStore`, and `assert_graph_store_contract!`.
2. Implement `silsila-redb` and `silsila-pg` matching `0003_silsila_bitemporal_graph.sql`.
3. Write `proptest` bi-temporal contradiction & time-travel invariants + PageRank convergence/isolation tests achieving >=95% line coverage on `silsila-core`.
```

### Phase 4 — `tijori` Zero-Knowledge Capability Vault
```text
Read CLAUDE.md and specs/04-TIJORI-CAPABILITY-VAULT.md completely.
1. Implement `tijori-core`: Argon2id + age X25519 KEK unseal, XChaCha20-Poly1305 per-secret DEK wrapping with canonical AAD domain binding, strict wildcard/HTTPS host verifier, RFC 6238 TOTP 6-digit generator, Zeroizing memory guards, and rolling `aho-corasick` + Base64 `SecretScrubber`.
2. Implement `tijori-redb`, `tijori-pg`, and standalone `tijori-cli`.
3. Write cryptographic KAT vectors, AAD tamper rejection, phishing subdomain rejection, and streaming scrubber unit tests achieving >=95% line coverage on `tijori-core`.
```

---

## Sequential Integration Wave (Phases 5–9)

### Phase 5 — `munshi-memory`, `munshi-policy` & `munshi-otel` (ClickStack + Hash Chain)
```text
Read specs/03-SILSILA-BITEMPORAL-GRAPH.md (Section 4), specs/07-POLICY-APPROVALS-AND-BUDGETS.md, and specs/08-AUDIT-LEDGER-AND-CLICKSTACK.md.
1. Implement `munshi-memory` combining `Arc<dyn VectorStore>`, `Arc<dyn Embedder>`, and `Arc<SilsilaEngine>` with zero leakage of HNSW/Qdrant internals.
2. Implement `munshi-policy`: `cedar-policy` v4 evaluator, `policy.toml` compiler, taint tracking (`tainted_untrusted_input`), token/error circuit breakers, `zaamin` awakeable integration, and scoped `permit` rule synthesis (proving `forbid` always overrides `permit`).
3. Implement `munshi-otel`: OTLP GenAI span/log emitter, ClickHouse DDL & retrospective analytics queries (`0001_munshi_audit_telemetry.sql`), and SHA-256 tamper-evident PostgreSQL `munshi_audit_chain` verifier.
4. Achieve >=95% unit test coverage across all three crates.
```

### Phase 6 — `munshi-sandbox` (OCI Sidecars, Playwright ARIA/Traces & Rust Egress Proxy)
```text
Read specs/06-SANDBOX-PLAYWRIGHT-AND-EGRESS.md completely.
1. Implement `munshi-sandbox`: `SandboxDriver` trait, `bollard` hardened container runner, Playwright worker client + container files (`containers/workspace` and `containers/playwright-worker`), ARIA snapshot wrapper (`<untrusted_web_data>`), `browser_fill_secret` + TOTP DOM injection via `tijori`, and `.zip` trace metadata indexer.
2. Implement deterministic Rust HTTP/CONNECT egress proxy blocking all RFC1918, loopback, link-local, IPv6 ULA, and `169.254.169.254` IPs after control-plane DNS resolution.
3. Achieve >=95% unit test coverage using `MockSandboxDriver` and exhaustive CIDR/DNS-rebinding/redirect-phishing test cases.
```

### Phase 7 — `munshi-mcp` & `munshi-providers` (`claude`, `codex app-server`, `agy acp`)
```text
Read specs/05-SUBSCRIPTION-MULTIPLEXER-AND-MCP.md completely.
1. Implement `munshi-mcp`: JSON-RPC 2.0 MCP server over loopback/Unix socket with per-run HMAC capability tokens, wiring every tool through `munshi-policy` -> execution -> `tijori` `SecretScrubber` -> `munshi-otel`.
2. Implement `munshi-providers`: `ClaudeCliHarness` (`stream-json` + `--strict-mcp-config`), `CodexAppServerHarness` (`codex app-server --listen stdio://` JSON-RPC 2.0), `AgyAcpHarness` (`agy acp` JSON-RPC 2.0 with unattended-cron ToS guardrail), `ApiFallbackHarness`, role/quota failover router, `zaamin` rate-limit sleep, and 3-model `tribunal`.
3. Achieve >=95% unit test coverage with golden JSONL wire transcripts and simulated quota-exhaustion failovers.
```

### Phase 8 — `munshi-harm` Web Console, `munshi-channels` & `munshi` / `munshid` Binaries
```text
Read specs/09-HARM-UI-AND-CHANNELS.md and specs/10-DOCKER-COMPOSE-AND-OPS.md completely.
1. Implement `munshi-harm`: Axum + Maud + vendored HTMX 2 + SSE live console (`/`, `/runs`, `/runs/{id}`, `/runs/{id}/events`, `/approvals/{id}/resolve`, `/memory`, `/vault`, `/policies`, `/analytics`) with Argon2id auth, CSRF protection, and strict CSP.
2. Implement `munshi-channels`: CLI, Web, Telegram long-polling, Slack Socket Mode, Discord Gateway, and HMAC Webhooks.
3. Wire `munshid` daemon supervisor and `munshi` CLI commands (`init`, `up`, `ask`, `runs`, `approve`, `vault`, `audit verify`, `stats`) plus `docker-compose.yml`.
4. Achieve >=95% unit coverage via `tower::ServiceExt::oneshot` HTML/SSE tests and channel mock harnesses.
```

### Phase 9 — End-to-End Integration & Final Audit Verification
```text
1. Run full workspace static & unit gates:
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets --all-features -- -D warnings`
   - `cargo deny check`
   - `cargo llvm-cov --workspace --lib --fail-under-lines 95`
2. Bring up `docker compose up -d postgres valkey clickstack` and run `cargo test --workspace --tests` verifying live PostgreSQL migrations, Valkey sub-2ms awakeable wakeups, ClickStack span/table ingestion, SHA-256 audit chain integrity, and Qdrant feature-flag parity.
```
