# CLAUDE.md — Munshi Workspace Constitution & Engineering Rules

You are implementing **Munshi** (`munshi` CLI + `munshid` daemon) alongside four standalone, Unix-philosophy, pure-Rust open-source engines:
1. **`zaamin`** — Deterministic durable execution, replay journal, zero-compute human-approval promises (`Awakeable`), timers, and keyed locks (`MIT OR Apache-2.0`).
2. **`suraagh`** — Pure-Rust geometric vector database (`HNSW`, `Cosine`/`Dot`/`Euclidean` metrics, `f32`/`f16`/`i8` quantization, metadata payload filtering, local ONNX embeddings, and optional `Qdrant` gRPC adapter) (`MIT OR Apache-2.0`).
3. **`silsila`** — Pure-Rust bi-temporal property graph memory (`petgraph` + `ArcSwap`, automatic contradiction invalidation, `as_of(t)` time-travel, and `<200µs` Personalized PageRank) (`MIT OR Apache-2.0`).
4. **`tijori`** — Pure-Rust zero-knowledge capability secret vault (`XChaCha20-Poly1305` KEK/DEK envelope encryption, `Argon2id` + `age` unseal, AAD domain-pinning, native RFC 6238 TOTP, and `aho-corasick` streaming output scrubber) (`MIT OR Apache-2.0`).

Read the relevant specification in `specs/` completely before writing or modifying any crate.

---

## 1. Non-Negotiable Invariants

### 1.1 License Purity (`MIT OR Apache-2.0` Only)
- Every crate in this repository MUST set `license = "MIT OR Apache-2.0"` in `Cargo.toml`.
- Zero BSL (no `restate-server`, no `surrealdb`, no HashiCorp `vault`), zero SSPL (no `mongodb`, no post-7.2 `redis`, no `falkordb`), zero AGPL/GPL/LGPL crates in the dependency graph.
- Allowed transitive licenses enforced by `cargo deny check licenses`:
  `MIT`, `Apache-2.0`, `Apache-2.0 WITH LLVM-exception`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Unicode-3.0`, `Zlib`, `CC0-1.0`.
- Before finishing any phase, run `cargo deny check licenses bans sources`.

### 1.2 Unix Philosophy & Strict Crate DAG
- **Do one thing and do it well.**
- **Zero lateral coupling across sibling engines:** `zaamin-*`, `suraagh-*`, `silsila-*`, and `tijori-*` MUST NEVER depend on one another or on `munshi-*`.
- Every engine splits into:
  - `*-core`: Pure domain logic, traits, state machines, deterministic algorithms, and in-memory reference/contract implementations. **Zero network/socket/DB I/O** (`no tokio::net`, `no sqlx`, `no reqwest`, `no bollard`).
  - `*-pg` / `*-redb` / `*-qdrant` / `*-hnsw`: Thin adapter crates implementing `*-core` traits.
- `munshi-memory` is the ONLY thin composition crate permitted to hold both `Arc<dyn silsila_core::GraphEngine>` and `Arc<dyn suraagh_core::VectorStore>`.

### 1.3 Memory Safety & Determinism
- Every workspace crate MUST declare `#![forbid(unsafe_code)]` in `src/lib.rs` / `src/main.rs`.
- Never call `SystemTime::now()`, `Utc::now()`, `Uuid::new_v4()`, or spawn raw OS processes directly inside domain logic. Inject `Clock`, `IdGenerator`, `EntropySource`, and `StdioTransport` traits from `*-core` so 100% of timeouts, cron ticks, rate-limit failovers, and CLI wire streams execute deterministically in unit tests.

### 1.4 95–100% Unit Test Coverage Gate
- Unit tests (`cargo test --workspace --lib`) MUST execute in **under 2 seconds** with **zero Docker containers or network access**.
- Every `*-core` crate MUST ship a reusable **Contract Test Macro** (e.g., `zaamin_core::assert_journal_contract!`, `suraagh_core::assert_vector_store_contract!`, `silsila_core::assert_graph_store_contract!`, `tijori_core::assert_vault_store_contract!`) run against both the in-memory fake in `cargo test --lib` and the real Postgres/redb/Qdrant adapters in `cargo test --test integration`.
- Enforce minimum **95% line coverage** across workspace library crates via:
  ```bash
  cargo llvm-cov --workspace --lib --fail-under-lines 95
  ```

### 1.5 100% Auditability & Zero-Knowledge Credentials
- Every LLM turn (`claude`, `codex`, `agy`, or fallback API) MUST emit exact `input_tokens`, `cached_input_tokens`, `output_tokens`, `reasoning_tokens`, latency, compaction flags, and cost estimates to **ClickStack** (via OTLP) and the PostgreSQL operational run summary.
- Every MCP tool call MUST pass through `munshi-policy` (`ALLOW` / `ASK` / `DENY`) BEFORE execution and pass its output through `tijori-core::SecretScrubber` BEFORE returning to any LLM or trace sink.
- Raw secret values MUST NEVER enter LLM prompts, tool arguments, error strings, or ClickStack span attributes—LLMs interact strictly with opaque `vault://<namespace>/<key>` capability handles.

---

## 2. Standard Verification Loop (Run After Every Task)

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo deny check
cargo test --workspace --lib
cargo llvm-cov --workspace --lib --fail-under-lines 95
```

---

## 3. Specification Map

- `specs/00-WORKSPACE-AND-UNIX-DAG.md` — Cargo workspace, crate DAG, `deny.toml`, shared traits.
- `specs/01-ZAAMIN-DURABLE-ENGINE.md` — Durable execution, journal, awakeables, timers, locks.
- `specs/02-SURAAGH-VECTOR-ENGINE.md` — Geometric vector DB, HNSW, quantization, Qdrant adapter.
- `specs/03-SILSILA-BITEMPORAL-GRAPH.md` — Bi-temporal graph arena, PageRank, contradiction decay.
- `specs/04-TIJORI-CAPABILITY-VAULT.md` — Envelope crypto, domain pinning, TOTP, output scrubber.
- `specs/05-SUBSCRIPTION-MULTIPLEXER-AND-MCP.md` — `claude`, `codex app-server`, `agy acp`, MCP bus.
- `specs/06-SANDBOX-PLAYWRIGHT-AND-EGRESS.md` — OCI sidecars, Playwright ARIA/traces, egress proxy.
- `specs/07-POLICY-APPROVALS-AND-BUDGETS.md` — Cedar policy engine, `zaamin` approvals, token caps.
- `specs/08-AUDIT-LEDGER-AND-CLICKSTACK.md` — ClickStack ClickHouse DDL, OTel GenAI spans, SQL hash chain.
- `specs/09-HARM-UI-AND-CHANNELS.md` — Axum + Maud + HTMX 2 + SSE console & chat adapters.
- `specs/10-DOCKER-COMPOSE-AND-OPS.md` — SSPL/BSL-free `docker-compose.yml` & operational runbook.
- `specs/11-PHASED-CLAUDE-CODE-PROMPTS.md` — Step-by-step & parallel `git worktree` build prompts.
