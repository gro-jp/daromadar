# 05 — Subscription CLI Multiplexer (`claude`, `codex`, `agy`) & Internal MCP Bus

`munshi` works out of the box with monthly **Claude Pro/Max**, **ChatGPT Plus/Pro (`codex`)**, and **Google Antigravity (`agy`)** subscriptions **without ever extracting keychain OAuth tokens or spoofing vendor HTTP APIs**.

---

## 1. Architectural Inversion: `munshid` as Supervisor + Local MCP Server

1. Before launching any CLI turn, `munshid` mints a short-lived, single-run capability token (`mcp_run_tok_<hmac>`) bound to `(workspace_id, run_id, step_seq, trace_id)` and exposes an internal MCP endpoint (`http://127.0.0.1:<ephemeral_or_bound_port>/mcp` + Unix socket `/run/munshi/mcp.sock`).
2. `munshid` spawns the chosen subscription CLI subprocess with **its native unmonitored bash/file/web tools disabled or restricted**, pointing `--mcp-config` / MCP server config exclusively at `munshid`'s MCP server.
3. Consequently, **100% of browser actions, shell commands, HTTP calls, memory recalls, and secret uses** re-enter `munshid` over MCP, passing deterministically through:
   `MCP Auth -> Cedar Policy Gate (ALLOW / ASK / DENY) -> Tijori Domain Injector -> Sandbox Execution -> Tijori Output Scrubber -> ClickStack Span`.

---

## 2. Native First-Party Wire Adapters (`crates/munshi-providers`)

Every adapter implements a unified `ProviderHarness` trait over an injectable `StdioTransport` (enabling 100% deterministic unit tests using recorded JSONL transcripts):

```rust
#[async_trait::async_trait]
pub trait ProviderHarness: Send + Sync + 'static {
    fn provider_id(&self) -> ProviderKind; // ClaudeCli, CodexAppServer, AgyAcp, ApiFallback
    async fn health_check(&self) -> Result<ProviderHealth, ProviderError>;
    async fn execute_turn(
        &self,
        req: TurnRequest,
        event_sink: &mut (dyn FnMut(ProviderStreamEvent) + Send),
    ) -> Result<TurnReceipt, ProviderError>;
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenUsageLedger {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub compacted: bool,
    pub estimated_usd_micros: u64, // API-equivalent shadow cost for ROI & waste auditing
}
```

### 2.1 Claude Code CLI Adapter (`ClaudeCliHarness`)
- **Command:**
  ```bash
  claude -p     --input-format stream-json     --output-format stream-json     --verbose     --mcp-config /tmp/munshi-run-<id>/mcp.json     --strict-mcp-config     --disallowedTools "Bash,Edit,Write,WebFetch,WebSearch"
  ```
  *(All execution routes through `munshi__*` MCP tools so nothing bypasses Cedar policy or ClickStack!)*
- **Protocol Parsing:**
  - Stream user prompt JSON line on `stdin`, close or keep open per turn mode.
  - Parse newline-delimited JSON events (`system`, `assistant`, `user` tool results, `result`) from `stdout`.
  - Extract `usage.input_tokens`, `usage.cache_read_input_tokens`, `usage.cache_creation_input_tokens`, `usage.output_tokens`, `total_cost_usd`, and detect rate-limit banners (`status: 429` / 5-hour window reset timestamp) into `ProviderError::QuotaExhausted { reset_at_ms }`.

### 2.2 OpenAI Codex CLI Adapter (`CodexAppServerHarness`)
- **Command:** `codex app-server --listen stdio://` (with one-shot fallback `codex exec --json` when stateless execution is requested).
- **Protocol Parsing (JSON-RPC 2.0 over JSONL `stdio`):**
  1. Send `initialize` request with client info `munshid/0.1.0` and MCP server configuration pointing to `munshid`.
  2. Send `thread/start` -> receive `threadId`.
  3. Send `turn/start` with compiled system/memory context + task prompt.
  4. Consume streaming notifications: `item/agentMessage/delta`, `item/reasoning/summaryTextDelta`, `thread/tokenUsage/updated` (capturing `inputTokens`, `cachedInputTokens`, `outputTokens`, `reasoningOutputTokens`), and `turn/completed`.
  5. Any native command/file approval callback emitted by `codex app-server` is immediately denied if outside `munshi` MCP tools, enforcing single-chokepoint governance.

### 2.3 Google Antigravity CLI Adapter (`AgyAcpHarness`)
- **Command:** `agy acp` (Antigravity's official Agent Client Protocol JSON-RPC 2.0 server over `stdio`).
- **Protocol Parsing (ACP over JSON-RPC 2.0 `stdio`):**
  1. `initialize` (`protocolVersion: 1`, client capabilities).
  2. `session/new` passing `cwd` and `mcpServers: [{ name: "munshi", transport: ... }]`.
  3. `session/prompt` sending structured content blocks.
  4. Handle `session/update` notifications (`agent_thought_chunk`, `agent_message_chunk`, `tool_call`, `tool_call_update`, usage metadata) until prompt response resolves.
- **Built-In Antigravity ToS Guardrail (`allow_agy_unattended = false` default):**
  - `TriggerOrigin::InteractiveUser` (CLI, HARM Web UI, Telegram/Slack/Discord live message) -> `agy acp` **enabled**.
  - `TriggerOrigin::UnattendedCron` or `TriggerOrigin::AutonomousLoop` -> router automatically skips `agy acp` and routes to `codex`, `claude`, or `ApiFallback` (`Ollama` / Gemini API key / Anthropic API key), keeping personal Antigravity accounts safe from automated background-loop suspensions.

---

## 3. Declarative Role & Quota Router (`config/routing.example.toml`)

```toml
[defaults]
primary = "claude"
fallbacks = ["codex", "agy"]
unattended_cron_chain = ["codex", "claude", "ollama_local"]
on_all_quotas_exhausted = "sleep_until_earliest_reset" # Uses zaamin durable timer!

[roles.planning]
chain = ["claude", "codex", "agy"]

[roles.coding_and_shell]
chain = ["codex", "claude"]

[roles.deep_research]
chain = ["agy", "claude", "codex"]

[tribunal]
enabled_for_high_risk = false # Opt-in per skill or @tribunal tag
reviewers = ["claude", "codex", "agy"]
quorum = 2
```

### Seamless Cross-Vendor Mid-Run Failover
Because conversation turns, `silsila` graph memory, and `zaamin` step journals live in **PostgreSQL** (never trapped inside `~/.claude/projects` or `~/.codex/sessions`), if `claude` returns `QuotaExhausted { reset_at_ms }` on Turn 4:
1. `munshi-providers` marks slot `claude` on cooldown in Valkey until `reset_at_ms`.
2. Within the same `zaamin` workflow, Turn 4 transparently retries on `codex` with the deterministic transcript + `silsila` context compiled from `munshi` state!
3. If *all* configured providers are on cooldown, `ctx.sleep_until(earliest_reset_at_ms)` parks the run on a zero-compute `zaamin` timer and resumes automatically the second quota resets.

---

## 4. Exposed Internal MCP Tools (`crates/munshi-mcp`)

- `memory_recall`, `memory_remember`, `memory_invalidate`, `memory_timeline`
- `vault_list_handles` *(returns handles + allowed_domains ONLY, never secrets)*
- `http_fetch` *(supports `vault_handle` header/auth injection via `munshi-egress`)*
- `browser_navigate`, `browser_snapshot_aria`, `browser_click`, `browser_fill`, `browser_fill_secret` *(autofills `vault://` + optional 6-digit TOTP without LLM visibility)*, `browser_screenshot`
- `workspace_exec`, `workspace_read_file`, `workspace_write_file`
- `schedule_followup` *(creates a `zaamin` delayed run or cron)*

---

## 5. Golden Transcript Unit Tests (95%+ Coverage)

Store recorded real-world JSONL transcripts in `crates/munshi-providers/testdata/`:
- `claude_stream_ok.jsonl`, `claude_rate_limited_5h.jsonl`
- `codex_app_server_turn.jsonl`, `codex_quota_error.jsonl`
- `agy_acp_session.jsonl`
Test normal completion, partial UTF-8 chunk boundaries, subprocess crash (`SIGKILL`), malformed JSON recovery, `agy` unattended-cron rejection, and multi-provider failover into `zaamin` rate-limit sleep using `MockStdioTransport` + `SimulatedClock`.
