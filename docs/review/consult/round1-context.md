# Context: facts gathered so far (2026-11-29)

These are facts, not conclusions. They were read from local `--help` output or fetched from primary sources today by
a research pass. They have NOT yet been independently re-verified, so treat a fact as "reported" and correct it if
you know better (say what your source is).

## 1. Environment

- Development machine: Intel Mac (x86_64-apple-darwin), macOS 26, 16 threads, 64 GB RAM.
- Rust: rustc / cargo 1.100.1 stable. Not installed yet: cargo-deny, cargo-llvm-cov, cargo-nextest.
- No container runtime installed (no docker, podman, colima, orbstack). Homebrew is present.
- PostgreSQL 14 client and server are installed through Homebrew, not running. No Valkey, no ClickHouse.
- Vendor CLIs installed and logged in: Claude Code 2.1.332, codex-cli 0.172.0, Antigravity CLI (agy) 1.5.18.
- The directory /Volumes/data/munshi holds only CLAUDE.md, README.md, specs/00..11 and a PDF of the design chat.
  No code exists yet. It is not a git repository yet.

## 2. Decisions the owner already made (in the design chat that produced the specs)

Re-open one only if you see a serious flaw, and then say so plainly.

- Rust; `MIT OR Apache-2.0`; no BUSL / SSPL / AGPL / GPL components; "pure Rust, do one thing well" crates.
- Self-built standalone engines instead of Restate, Qdrant-as-default, a graph DB, or Vault/OpenBao:
  `zaamin` (durable execution on PostgreSQL), a vector engine (name open: `nuqta` or `qurb`; `suraagh` in the specs is
  a placeholder), `silsila` (bi-temporal graph memory), `tijori` (secret vault).
- PostgreSQL for state; ClickStack (ClickHouse + OTel collector + HyperDX UI) for telemetry; Cedar for policy;
  OCI containers + Playwright for the sandbox; Axum + Maud + HTMX + SSE web console; one Cargo workspace.
- Must work with the owner's monthly subscriptions through the official CLIs (claude, codex, agy), never by
  extracting OAuth tokens. 100% auditability of tool calls and token usage.
- Unix-philosophy crate split, close to 100% unit-test coverage.

## 3. Claude Code 2.1.332 (official docs at code.claude.com/docs, local `claude --help`)

- `--tools ""` removes all built-in tools (MCP tools unaffected). The spec's
  `--disallowedTools "Bash,Edit,Write,WebFetch,WebSearch"` leaves Read, Glob, Grep, Agent, Skill, NotebookEdit,
  Task*, Cron*, Workflow and others available.
- Without `--bare`, `claude -p` loads user/project settings, hooks, skills, plugins, MCP servers, CLAUDE.md and auto
  memory like an interactive session. `--bare` never reads OAuth, so it cannot be used with a subscription login.
  `--restricted` removes code-running tools and WebFetch and ignores user/project/local settings files.
  `--strict-mcp-config` loads only `--mcp-config` servers. Env switches exist: `CLAUDE_CODE_DISABLE_CLAUDE_MDS=1`,
  `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, `ENABLE_CLAUDEAI_MCP_SERVERS=false`, `CLAUDE_CONFIG_DIR`.
- MCP tools are named `mcp__<server>__<tool>`; allow rule `mcp__<server>__*`. HTTP MCP entry:
  `{"mcpServers":{"x":{"type":"http","url":"...","headers":{"Authorization":"Bearer ..."},"timeout":<ms>}}}`.
- MCP tool-call limits for HTTP servers: 60 s to first response byte and a 5-minute idle abort by default, unless a
  per-server `timeout` is set. Text results over 50,000 characters are spilled to a file (unreadable when built-in
  tools are removed). `MAX_MCP_OUTPUT_TOKENS` default 25,000.
- stream-json output: `system/init` (lists tools, mcp_servers, skills, plugins), `assistant`, `user`, `result`,
  `rate_limit_event` (`rate_limit_info.status` allowed | allowed_warning | rejected, `resetsAt`, `utilization`),
  `system/compact_boundary`, `system/api_retry`. Per-assistant-message `output_tokens` is a placeholder; totals come
  from the `result` message (`usage`, `modelUsage`, `total_cost_usd` is a client-side list-price estimate). No
  separate reasoning-token field.
- A `PreToolUse` hook may return `permissionDecision: "defer"` (since 2.1.89): in `-p` mode the process ends the
  turn with `stop_reason: "tool_deferred"` and the same tool call is re-evaluated on `claude -p --resume <id>`.
  Works only when the turn contains a single tool call. Hooks fire for MCP tools and can be passed inline with
  `--settings`. Session transcripts are kept 30 days by default.
- Policy (verbatim quotes reported): "when you're signed in with your Claude plan, the Claude Agent SDK and
  `claude -p` still draw from your subscription limits"; `claude setup-token`: "Generate a long-lived OAuth token for
  CI and scripts ... Requires a Claude subscription"; "OAuth authentication ... is designed to support ordinary use of
  Claude Code and other native Anthropic applications"; "Advertised usage limits for Pro, Max, and Ultra plans assume
  ordinary, individual usage"; "Anthropic does not permit third-party developers to offer Claude.ai login into their
  own applications, or to route requests through Free, Pro, Max, or Ultra plan credentials on behalf of their users."
  Docs also say `--bare` "will become the default for `-p` in a future release".

## 4. Antigravity CLI (agy) 1.5.18 (official docs at antigravity.google/docs, local `agy --help`)

- `agy acp` is an ACP v1 stdio server, first shipped in v1.5.0 on 2026-11-04. HTTP MCP servers passed in
  `session/new` need `agy acp --process-per-session`. `agy acp` takes no `--settings`, `--mode` or `--model` flag.
- ACP v1 `PromptResponse` carries only `stopReason`; the stable `usage_update` reports context-window use, not token
  accounting. Print mode (`agy -p --output-format stream-json`, optional `--input-format stream-json`) documents
  `usage` with `input_tokens`, `output_tokens`, `thinking_tokens`, `cache_read_tokens`, `total_tokens`.
- No settings key removes built-in tools. Available controls: permission rules (`read_file`, `write_file`,
  `read_url`, `execute_url`, `command`, `unsandboxed`, `mcp`; deny > ask > allow), `toolPermission: "strict"`,
  PreToolUse hooks with `"decision": "deny"`, custom-agent `tools` lists. File reads inside the workspace (cwd) are
  auto-allowed. Since v1.5.7 headless default mode is `auto`. Default MCP tool-call timeout 180 s.
- Policy (verbatim quotes reported). Terms: "Using third party software, tools, or services to access the Service
  (e.g. using OpenClaw with Antigravity OAuth) is a breach of this Agreement. Such actions may be grounds for
  suspension or termination of your Antigravity and/or Gemini CLI accounts." FAQ: "Antigravity CLI headless mode
  (`agy -p`) is intended for direct scripting and CI workflows. Wrapping `agy` inside third-party coding agents or
  applications, or automating account rotation, is not supported under consumer plans." The ACP docs say "Any ACP
  client can launch Antigravity CLI" and list code editors. No primary text draws a line between human-initiated and
  unattended use. API-key auth exists (`modelProvider: gemini` + `GEMINI_API_KEY`).

## 5. Codex CLI 0.172.0 (local `codex --help` only so far; web research still running)

- `codex app-server` is marked "[experimental]"; `--listen stdio://` is the default; `generate-json-schema` exists.
- `codex exec` has `--json`, `-s read-only|workspace-write|danger-full-access`, `--ephemeral`,
  `--ignore-user-config`, `--ignore-rules`. `codex mcp add <name> --url <URL> --bearer-token-env-var <VAR>` exists.
- `codex features list` shows stable, default-on features including `shell_tool`, `unified_exec`, `view_image`,
  `image_generation`, `browser_use`, `computer_use`, `apps`, `plugins`, `hooks`, `skill_search`; they can be toggled
  with `--disable <FEATURE>` / `-c features.<name>=false`.

## 6. Names (registries checked today)

| name | crates.io (name, -core) | other findings |
|---|---|---|
| munshi | free (also munshid, munshi-cli) | npm taken (dormant); GitHub handle taken (empty); .dev/.io/.ai registered, .sh not; ~1300 GitHub repos match (surname/title); several small "Munshi" AI-assistant repos and an org `munshi-ai` |
| daromadar | free (also daromadard, daromadar-cli) | free on npm, PyPI, GitHub handle, all four TLDs; zero GitHub repos; 9 letters; daemon would be `daromadard` |
| nuqta | free | "Nuqta OCR" (Arabic OCR model, PyPI `nuqta-ocr`, ~22 stars); `nukta` spelling variant; .dev/.io/.ai registered |
| qurb | free | active Rust project "QurbSpace" (~32 stars) ships a binary named `qurb` and unpublished workspace crates `qurb-cli`, `qurb-engine`, `qurb-storage`, `qurb-sync`, ...; qurb.dev / qurb.sh not registered |
| zaamin | free | no notable collision |
| silsila | free | npm and PyPI hold a 0.0.1 placeholder "Agent framework for MCP built on Temporal" |
| tijori | free | PyPI taken; "Tijori Finance" is an Indian fintech brand; many small vault projects use the name |
