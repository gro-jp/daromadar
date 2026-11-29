# 08 — 100% Auditability: PostgreSQL Hash-Chain Ledger & ClickStack Telemetry

Every single LLM token, cache hit, compaction event, MCP tool call, Cedar policy verdict, `tijori` capability check, Playwright action, and egress packet is logged with correlated W3C `trace_id` and `span_id` across **PostgreSQL** (operational summaries + tamper-evident SHA-256 hash chain) and **ClickStack** (columnar ClickHouse + OpenTelemetry Collector + ClickStack/HyperDX UI).

---

## 1. SSPL-Free ClickStack Architecture

- **Dev / Single-Node Sovereign Mode:** `clickhouse/clickstack-local:latest` — runs ClickHouse (`Apache-2.0`), OTel Collector (`Apache-2.0`), and ClickStack UI (`MIT`) in local mode **with zero MongoDB**.
- **Cluster / Multi-User Persistent Mode (`--profile cluster-clickstack`):** Runs `clickhouse/clickhouse-server:25.3` (`Apache-2.0`) + `clickhouse/clickstack-otel-collector` (`Apache-2.0`) + `clickhouse/clickstack-app` (`MIT`) with `MONGO_URI` pointed at **`ghcr.io/ferretdb/ferretdb:2` (`Apache-2.0`)** backed by our existing PostgreSQL 17 instance—100% SSPL-free.

---

## 2. ClickHouse Analytical Schema (`migrations/clickhouse/0001_munshi_audit_telemetry.sql`)

In addition to standard OTel `otel_traces` and `otel_logs` ingested by ClickStack, `munshi` creates dedicated typed MergeTree analytical tables (populated via ClickHouse Materialized Views from OTel spans or direct async batch insert) for zero-lag self-improvement queries:

```sql
CREATE DATABASE IF NOT EXISTS munshi_audit;

-- 1. Granular Per-Turn LLM Token & Subscription Burn Ledger
CREATE TABLE IF NOT EXISTS munshi_audit.llm_turns (
    recorded_at          DateTime64(3, 'UTC'),
    workspace_id         UUID,
    run_id               UUID,
    step_seq             UInt32,
    trace_id             FixedString(32),
    span_id              FixedString(16),
    provider             LowCardinality(String), -- 'claude_cli' | 'codex_app_server' | 'agy_acp' | 'api_fallback'
    model_name           LowCardinality(String),
    role_route           LowCardinality(String),
    skill_name           LowCardinality(String),
    skill_version        LowCardinality(String),
    trigger_origin       LowCardinality(String),
    input_tokens         UInt64,
    cached_input_tokens  UInt64,
    cache_write_tokens   UInt64,
    output_tokens        UInt64,
    reasoning_tokens     UInt64,
    compacted            UInt8,
    latency_ms           UInt32,
    ttft_ms              UInt32,
    shadow_usd_micros    UInt64,
    outcome              LowCardinality(String), -- 'ok' | 'quota_429' | 'timeout' | 'error'
    redacted_prompt      String CODEC(ZSTD(3)),
    redacted_completion  String CODEC(ZSTD(3))
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(recorded_at)
ORDER BY (workspace_id, provider, recorded_at, run_id);

-- 2. 100% MCP Tool Call, Policy & Vault Lineage
CREATE TABLE IF NOT EXISTS munshi_audit.mcp_tool_calls (
    recorded_at          DateTime64(3, 'UTC'),
    workspace_id         UUID,
    run_id               UUID,
    step_seq             UInt32,
    trace_id             FixedString(32),
    span_id              FixedString(16),
    tool_name            LowCardinality(String),
    policy_verdict       LowCardinality(String), -- 'ALLOW' | 'ASK_APPROVED' | 'ASK_DENIED' | 'DENY'
    matched_rule_id      String,
    approver_actor_id    Nullable(String),
    approval_wait_ms     UInt64,
    vault_handle_used    Nullable(String),       -- Handle ONLY, never plaintext!
    tainted_context      UInt8,
    execution_ms         UInt32,
    exit_status          Int32,
    is_error             UInt8,
    redacted_args_json   String CODEC(ZSTD(3)),
    redacted_result_json String CODEC(ZSTD(3))
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(recorded_at)
ORDER BY (workspace_id, tool_name, recorded_at, run_id);

-- 3. Sandbox Network Egress & Playwright Trace Index
CREATE TABLE IF NOT EXISTS munshi_audit.egress_and_browser_events (
    recorded_at          DateTime64(3, 'UTC'),
    workspace_id         UUID,
    run_id               UUID,
    trace_id             FixedString(32),
    event_kind           LowCardinality(String), -- 'http_egress' | 'ssrf_blocked' | 'vault_domain_violation' | 'playwright_step'
    dest_host            String,
    resolved_ip          String,
    http_method          LowCardinality(String),
    verdict              LowCardinality(String),
    bytes_tx             UInt64,
    bytes_rx             UInt64,
    duration_ms          UInt32,
    playwright_trace_ref Nullable(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(recorded_at)
ORDER BY (workspace_id, event_kind, recorded_at);
```

---

## 3. Tamper-Evident PostgreSQL Audit Chain (`0005_munshi_control_plane.sql`)

Every critical state transition (`RunStarted`, `PolicyVerdict`, `HumanApproval`, `VaultUse`, `RunCompleted`) also appends a compact row to `munshi_audit_chain` in PostgreSQL where:
```text
entry_hash = SHA256(prev_entry_hash || seq_no || recorded_at_ms || workspace_id || run_id || event_type || canonical_payload_json)
```
`munshi audit verify` recomputes the entire SHA-256 chain from genesis (`0000...0000`) and fails loudly if any historical operational audit row was altered or deleted.

---

## 4. Built-In Retrospective Optimization Queries (`munshi stats` & HARM Analytics Tab)

Ship pre-wired queries in `munshi-otel::analytics` surfacing actionable self-improvement insights:
1. **Prompt-Cache Efficiency Score:** `sum(cached_input_tokens) / nullIf(sum(input_tokens + cached_input_tokens), 0)` broken down by `provider` and `skill_name` (flags skills breaking prefix cache determinism).
2. **Wasteful Tool-Loop Detector:** Lists `(skill_name, tool_name)` pairs with `is_error = 1` retry chains `>= 2`, ranked by wasted tokens so skills/prompts can be tightened.
3. **Policy Friction Report:** Ranks `ASK_APPROVED` rules approved 100% of the time (`count >= 10, ask_denied = 0`) as candidates for scoped Cedar `permit` promotion.
