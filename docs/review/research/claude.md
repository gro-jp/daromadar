# Research track: Claude Code headless mode as a supervised subprocess

Read-only fact-check of the Gemini-drafted specs, run on 2026-11-29 against primary sources.
Each decision-critical finding was then re-checked by an independent skeptic agent;
its verdict and any correction are shown under the finding. Findings are research notes,
not decisions: the decisions are in the specs.

## Summary

All findings come from live primary sources fetched today (code.claude.com docs, support.claude.com, anthropic.com legal pages, local `claude --help` for 2.1.332). I ran no `claude -p` sessions (read-only), so behaviours the docs do not state are marked unverifiable.

Headline corrections to the draft:
1. TOOL LOCKDOWN IS WRONG. `--disallowedTools "Bash,Edit,Write,WebFetch,WebSearch"` leaves Read, Agent, Skill, NotebookEdit, Monitor, Workflow, Cron*, Task* and others. Use `--tools ""` (removes all built-ins; MCP tools unaffected). `EndConversation` stays while any MCP tool exists.
2. CONFIG LEAKAGE: without `--bare`, `-p` loads hooks, skills, plugins, MCP servers, auto memory and CLAUDE.md like an interactive session. `--strict-mcp-config` only covers MCP. `--safe-mode` also turns off hooks and "MCP servers", so it likely conflicts with the one-MCP-server design (not verified for `--mcp-config`).
3. USAGE PARSING: per-assistant-message `usage.output_tokens` is a `message_start` placeholder. Read output tokens and cost from the `result` message; prefer `modelUsage`. `total_cost_usd` is a client-side list-price estimate, not subscription billing.
4. RATE LIMITS are a structured `rate_limit_event` (`rate_limit_info.status`, `resetsAt`), plus `system/api_retry` and `error: "rate_limit"` on assistant messages — not a banner to scrape.
5. LONG-BLOCKING MCP CALLS: HTTP servers get a 60 s per-request timer to first response byte and a 5-minute idle abort by default. Waiting on a human inside a tool call will fail unless a per-server `timeout` is set.
6. `defer` EXISTS (v2.1.89, 2026-04-01): `-p` only, single tool call per turn, resume with `-p --resume`; transcripts are swept after 30 days by default.
7. POLICY: official pages say `claude -p` and the Agent SDK signed in with a plan "still draw from your subscription limits" (the separate-credit change announced for June 2026 was paused). `claude setup-token` is documented "for CI and scripts" and "Requires a Claude subscription". Limits: OAuth is for "ordinary use"; plan limits "assume ordinary, individual usage"; no routing other people's requests through plan credentials. No sentence explicitly blesses a 24/7 personal agent daemon.
8. FORWARD RISK: docs say `--bare` "will become the default for `-p` in a future release", and bare mode never reads OAuth.

Flag roles (verified):
| Flag | Effect |
| `--tools ""` | removes all built-in tools; MCP unaffected |
| `--restricted` | removes code-running tools + WebFetch, ignores user/project/local settings; `--settings`, flag-passed hooks/plugins/MCP still apply |
| `--safe-mode` | disables CLAUDE.md, skills, plugins, hooks, MCP servers, custom commands/agents, auto memory; auth normal |
| `--setting-sources` | selects user/project/local sources; does not cover managed settings, `~/.claude.json`, auto memory, claude.ai connectors |
| `--strict-mcp-config` | only `--mcp-config` servers (also drops plugin servers and claude.ai connectors) |
| `--disable-slash-commands` | "Disable all skills and commands for this session" |

## Findings

### Q1a — Draft: `--disallowedTools "Bash,Edit,Write,WebFetch,WebSearch"` removes all built-in tools.

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

The tools reference lists many more built-ins than the five named: `Agent`, `AskUserQuestion`, `CronCreate/Delete/List`, `EndConversation`, `EnterPlanMode`, `EnterWorktree`, `ExitPlanMode`, `Glob`, `Grep`, `LSP`, `ListAgents`, `ListMcpResourcesTool`, `Monitor`, `NotebookEdit`, `PushNotification`, `Read`, `ReadMcpResourceTool`, `RemoteTrigger`, `SendMessage`, `Skill`, `TaskCreate/Get/List/Update/Stop`, `TodoWrite`, `ToolSearch`, `Workflow`, `Write`, and others. CLI reference for `--tools`: "Restrict which built-in tools Claude can use. Use `""` to disable all, `"default"` for the default set, or tool names like `"Bash,Edit,Read"` ... The flag doesn't affect MCP tools; to deny those too, use `--disallowedTools "mcp__*"`. A list that omits `EndConversation` doesn't remove it; `""` removes it only when no MCP tools remain". Agent SDK custom-tools page: "`tools: []` | Availability | All built-ins are removed. Claude can only use your MCP tools." For `--disallowedTools`: "A bare tool name removes the matching tools from Claude's context".

**Spec impact proposed:** Replace the `--disallowedTools` list with `--tools ""`. State that `EndConversation` remains while MCP tools exist. Have the daemon assert on the `system/init` event that `tools` contains only `mcp__<server>__*` names (plus `EndConversation`) and abort otherwise.

Sources: https://code.claude.com/docs/en/cli-reference.md; https://code.claude.com/docs/en/tools-reference.md; https://code.claude.com/docs/en/agent-sdk/custom-tools.md; local: claude --help (2.1.332)

### Q1b — What `--restricted`, `--safe-mode`, `--setting-sources`, `--strict-mcp-config`, `--disable-slash-commands` each do, and which combination fits subscription OAuth (no `--bare`).

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

`--restricted` (v2.1.248): "Restricted mode for evaluation harnesses: removes WebFetch and built-in tools that run commands or code. Hooks, plugins, and MCP servers you pass with flags can still run commands ... loads only managed settings and `--settings`, and refuses `bypassPermissions`". It does not say CLAUDE.md, skills or auto memory are off.
`--safe-mode` (v2.1.169): "CLAUDE.md, skills, plugins, hooks, MCP servers, custom commands and agents, output styles, workflows ... LSP servers, and auto memory do not load. Authentication, model selection, built-in tools, and permissions work normally, which differs from `--bare`."
`--strict-mcp-config`: "Skip the MCP servers configured in places such as `.mcp.json`, `~/.claude.json`, or a plugin, and load the ones you pass with `--mcp-config`." SDK equivalent also ignores "claude.ai connectors".
`--disable-slash-commands`: "Disable all skills and commands for this session".
`--setting-sources`: "Comma-separated list of setting sources to load (`user`, `project`, `local`)".
Headless page: "Without [--bare], `claude -p` discovers and loads them as an interactive session would, including anything configured in the working directory or `~/.claude`."

**Spec impact proposed:** Specify: `claude -p --tools "" --mcp-config <file> --strict-mcp-config --allowedTools "mcp__<server>__*" --restricted --disable-slash-commands --settings <json> --system-prompt-file <file> --session-id <uuid> --input-format stream-json --output-format stream-json --verbose`, plus the env kill-switches in Q1d. Do not use `--bare` (no OAuth). Do not rely on `--safe-mode` until Q1c is tested.

Sources: https://code.claude.com/docs/en/cli-reference.md; https://code.claude.com/docs/en/headless.md; https://code.claude.com/docs/en/agent-sdk/typescript.md; https://code.claude.com/docs/en/changelog.md

### Q1c — Does `--safe-mode` also disable servers passed via `--mcp-config` and hooks passed via `--settings`?

- **Verdict:** unverifiable (confidence low) — decision-critical
- **Skeptic re-check:** unverifiable

Docs list "MCP servers" and "hooks" among what safe mode disables without distinguishing flag-supplied ones. Related statements: "Managed settings policy still applies, including policy-configured hooks ...; managed plugins, managed skills, managed CLAUDE.md, and policy-configured MCP servers do not." Settings reference says status line and file suggestion are "Narrowed to managed settings ... when you start Claude Code with `--safe-mode`". Changelog: "Fixed `claude --bg --safe-mode` sessions stopping at startup to ask about project MCP servers that safe mode never starts". By contrast `--restricted` explicitly says "Hooks, plugins, and MCP servers you pass with flags can still run commands". I did not run a session to test because this track is read-only. The wording suggests safe mode would disable the daemon's own MCP server and any `--settings` hook, but that is inference.

**Spec impact proposed:** Do not put `--safe-mode` in the spec. Add a pre-implementation test: run `claude -p --safe-mode --mcp-config ... --output-format stream-json --verbose` and inspect `mcp_servers` in `system/init`.

<details><summary>Skeptic evidence</summary>

The CLI reference row and the env-vars `CLAUDE_CODE_SAFE_MODE` row both say MCP servers and hooks "do not load", and neither separates servers passed with `--mcp-config` or hooks passed with `--settings`. I found no statement either way in debug-your-config, troubleshooting or mcp.md. I did not run a session to test it, because that would create session files and use the subscription. The finding's advice (keep it out of the spec until tested) is sound. Extra fact: the env-vars row says "Directly spawned child processes inherit the variable", so a daemon started under safe mode would pass it to its children.

</details>

Sources: https://code.claude.com/docs/en/cli-reference.md; https://code.claude.com/docs/en/env-vars.md; https://code.claude.com/docs/en/settings-reference.md; https://code.claude.com/docs/en/debug-your-config.md; https://code.claude.com/docs/en/changelog.md

### Q1d — No user or project configuration leaks in (CLAUDE.md, user settings, hooks, plugins, skills, other MCP servers, auto memory).

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

`--setting-sources` / SDK `settingSources` do not cover everything. Agent SDK page, "What settingSources does not control": managed policy settings load regardless; "`~/.claude.json` global config | Always read | Relocate with `CLAUDE_CONFIG_DIR`"; "Auto memory at `~/.claude/projects/<project>/memory/` | Loaded into the system prompt at session start ... | Set `autoMemoryEnabled: false` in settings, or `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`"; "claude.ai MCP connectors | Loaded when the session authenticates with your claude.ai login. Not loaded when `CLAUDE_CODE_OAUTH_TOKEN` holds a token from `claude setup-token` ... | Set `strictMcpConfig: true`, `disableClaudeAiConnectors: true` in settings, or `ENABLE_CLAUDEAI_MCP_SERVERS=false`". Env vars: `CLAUDE_CODE_DISABLE_CLAUDE_MDS` — "Set to `1` to prevent loading any CLAUDE.md memory files into context, including user, project, and auto memory files". Multi-tenant advice: "set `settingSources: []` plus `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`". The CLI form of an empty `--setting-sources` value is not documented; `--restricted` documents the same effect ("ignores user, project and local settings files").

**Spec impact proposed:** Add to the spawn spec: env `CLAUDE_CODE_DISABLE_CLAUDE_MDS=1`, `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, `ENABLE_CLAUDEAI_MCP_SERVERS=false`, a dedicated `CLAUDE_CONFIG_DIR`, an empty dedicated cwd, and unset `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN`. Verify `skills`, `slash_commands`, `plugins`, `agents`, `mcp_servers` in `system/init` on every start.

Sources: https://code.claude.com/docs/en/agent-sdk/claude-code-features.md; https://code.claude.com/docs/en/env-vars.md; https://code.claude.com/docs/en/permissions.md

### Q1e — MCP tools are named `mcp__<server>__<tool>`; allow-rule syntax to pre-approve all tools of one server in -p mode.

- **Verdict:** confirmed (confidence high)

Permissions page: "To match every tool from an MCP server, write `mcp__<server>__*`. To match one tool, write its full name, `mcp__<server>__<tool>`." Also "`mcp__puppeteer` matches any tool provided by the `puppeteer` server". "Allow rules accept tool-name globs only after a literal `mcp__<server>__` prefix ... An unanchored allow glob such as `"*"`, `"B*"`, or `"mcp__*"` is skipped and doesn't auto-approve anything." Server-name caveats: characters such as `.` or spaces become `_`; for a server name containing `__` or ending in `_` use the wildcard form. Settings files skip any `mcp__` rule with parentheses. Default mode: "In Claude Code v2.1.302 or later, `claude -p` and Agent SDK runs with no permission mode set start in Manual mode ... Calls needing approval are denied unless you approve them with an allow rule, hook, `canUseTool` callback, or `--permission-prompt-tool`." Hook matchers differ: they use regex, `mcp__memory__.*` ("The `.*` is required").

**Spec impact proposed:** Add `--allowedTools "mcp__munshi__*"` and name the server with only letters, digits and single hyphens (no `.`, spaces, `__`, trailing `_`). Note that hook matchers need `mcp__munshi__.*`.

Sources: https://code.claude.com/docs/en/permissions.md; https://code.claude.com/docs/en/permission-modes.md; https://code.claude.com/docs/en/hooks.md

### Q1f — With `--tools ""`, are MCP tools still presented directly to the model (tool search)?

- **Verdict:** new_info (confidence high)

MCP page: "Tool search is enabled by default: MCP tools are deferred and discovered on demand." and "If you deny `ToolSearch` or leave it out of `--tools`, MCP tools load upfront instead, but a request can still carry a placeholder `defer_loading` entry." `ENABLE_TOOL_SEARCH=false`: "All MCP tools loaded upfront, no deferral". Per-server `alwaysLoad: true` "is available on all server types" and keeps a server's tools in context.

**Spec impact proposed:** Set `ENABLE_TOOL_SEARCH=false` (or `"alwaysLoad": true` on the server entry) so the daemon's tool list is deterministic.

Sources: https://code.claude.com/docs/en/mcp.md; https://code.claude.com/docs/en/env-vars.md

### Q2a — stream-json output: top-level message types and subtypes.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

The TypeScript reference defines `SDKMessage` as a union of 40 members. Verified discriminators: `type:"system"` with `subtype` `"init"`, `"compact_boundary"`, `"status"`, `"api_retry"`, `"permission_denied"`, `"plugin_install"`, `"control_request_progress"`, `"model_refusal_fallback"`, `"model_refusal_no_fallback"`; `type:"assistant"`; `type:"user"` (including replays with `isReplay: true`); `type:"result"` with `subtype` `"success"`, `"error_max_turns"`, `"error_during_execution"`, `"error_max_budget_usd"`, `"error_max_structured_output_retries"`; `type:"rate_limit_event"`; `stream_event` (only with `--include-partial-messages`; docs filter on `.type == "stream_event"` and `.event.delta.type`). Other union members exist (hook_started/progress/response, tool progress, task_*, auth status, prompt_suggestion, session_state_changed, informational, conversation reset and more); I did not read each one's type string. `system/init` fields: `session_id, apiKeySource, claude_code_version, cwd, tools[], mcp_servers[{name,status,source?}], model, permissionMode, slash_commands[], output_style, skills[], plugins[], plugin_errors?, mcp_server_errors?, capabilities?`. Docs: "Find each `result` message by `type`, because a message such as a task notification can follow a result and start another turn."

**Spec impact proposed:** Make the parser tolerant: dispatch on `type` then `subtype`, ignore unknown values, and use `capabilities` from `system/init` for feature detection rather than version comparison.

Sources: https://code.claude.com/docs/en/agent-sdk/typescript.md; https://code.claude.com/docs/en/headless.md

### Q2b — Draft: parse `usage.input_tokens`, `usage.cache_read_input_tokens`, `usage.cache_creation_input_tokens`, `usage.output_tokens`, `total_cost_usd`.

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Field names exist. Assistant messages carry `message.usage` (BetaUsage: `input_tokens, output_tokens, cache_creation_input_tokens, cache_read_input_tokens, cache_creation{ephemeral_5m_input_tokens, ephemeral_1h_input_tokens}, ...`). Caveats from the cost-tracking page: "Per-step `output_tokens` is a placeholder" — "the message's `output_tokens` is only the count the API had reported at `message_start`"; "all messages in that turn share the same ID, so deduplicate by ID to avoid double-counting." Result fields: `duration_ms, duration_api_ms, is_error, api_error_status?, num_turns, result, stop_reason, total_cost_usd, usage, modelUsage, permission_denials, terminal_reason?, deferred_tool_use?, session_id`. "`usage`: main agent loop only ... and is per-turn in streaming-input sessions. Prefer `modelUsage`". `modelUsage[model]` uses camelCase: `inputTokens, outputTokens, cacheReadInputTokens, cacheCreationInputTokens, costUSD, contextWindow, maxOutputTokens`. "In streaming-input sessions the totals are cumulative across turns, so read the latest result rather than summing". Cost: "The `total_cost_usd` and `costUSD` fields are client-side estimates, not authoritative billing data." Costs page: for Pro/Max/Ultra "the session cost figure isn't relevant for billing purposes."

**Spec impact proposed:** Rewrite the accounting section: output tokens and cost come only from `result`; input and cache tokens per step come from assistant `message.usage` deduplicated by `message.id`; `modelUsage` and `total_cost_usd` are cumulative per process (take the latest, do not sum) and include totals restored on `--resume`. Label USD as an estimated list-price equivalent.

Sources: https://code.claude.com/docs/en/agent-sdk/cost-tracking.md; https://code.claude.com/docs/en/agent-sdk/typescript.md; https://code.claude.com/docs/en/costs.md

### Q2c — Draft: detect "rate-limit banners (status: 429 / 5-hour window reset timestamp)".

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

There is a structured event, not a banner. TypeScript: `SDKRateLimitEvent = { type: "rate_limit_event"; rate_limit_info: { status: "allowed" | "allowed_warning" | "rejected"; resetsAt?: number; utilization?: number; errorCode?: "credits_required"; canUserPurchaseCredits?; hasChargeableSavedPaymentMethod?; overageEnabled? }; uuid; session_id }`. Python models more: `resets_at` ("Unix timestamp when the rate limit window resets"), `rate_limit_type` in `"five_hour", "seven_day", "seven_day_opus", "seven_day_sonnet", "overage"`, `overage_status`, `overage_resets_at`, plus `raw`. The wire names of those extra fields are not shown. Also: `system/api_retry` with `attempt, max_retries, retry_delay_ms, error_status, error` (categories include `rate_limit`, `overloaded`, `billing_error`); assistant message `error: 'rate_limit'` ("A 429 against your quota is `'rate_limit'`"); result `api_error_status`. Human text: "You've hit your session limit · resets 3:45pm", "You've hit your weekly limit · resets Mon 12:00am". Unattended waiting: `CLAUDE_CODE_RETRY_WATCHDOG=1` and `CLAUDE_CODE_RETRY_WATCHDOG_MAX_USAGE_LIMIT_WAIT_MS` ("the longest time ... one request waits for your plan's usage limit ... to reset").

**Spec impact proposed:** Replace banner scraping with: handle `rate_limit_event` (`status == "rejected"` plus `resetsAt` epoch seconds means park the provider until reset; `allowed_warning` plus `utilization` means throttle), and treat assistant `error == "rate_limit"` or result `is_error` with `api_error_status == 429` as confirmation. Capture one real event to fix the wire names of the window-type field before coding against it.

Sources: https://code.claude.com/docs/en/agent-sdk/typescript.md; https://code.claude.com/docs/en/agent-sdk/python.md; https://code.claude.com/docs/en/headless.md; https://code.claude.com/docs/en/errors.md

### Q2d — How context compaction is signalled.

- **Verdict:** new_info (confidence high)

`SDKStatusMessage = { type: "system"; subtype: "status"; status: "compacting" | null; permissionMode?; uuid; session_id }` and `SDKCompactBoundaryMessage = { type: "system"; subtype: "compact_boundary"; uuid; session_id; compact_metadata: { trigger: "manual" | "auto"; pre_tokens: number } }`. "A `compact_boundary` message only arrives when compaction ran." `PreCompact` / `PostCompact` hook events exist. Local help shows `--autocompact <auto|tokens>` ("Auto-compact window size (auto, or at least 100k tokens)"). `modelUsage` includes "internal calls such as compaction".

**Spec impact proposed:** Add handling for `system/status` (`compacting`) and `system/compact_boundary` (record `trigger`, `pre_tokens`). The daemon should treat its own stores as the source of truth because compaction rewrites model context.

Sources: https://code.claude.com/docs/en/agent-sdk/typescript.md; https://code.claude.com/docs/en/agent-sdk/claude-code-features.md; local: claude --help (2.1.332)

### Q3a — stream-json INPUT schema for user turns over stdin and multi-turn keep-alive.

- **Verdict:** partially_correct (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

Docs define the message object but give no standalone wire spec for the CLI. `SDKUserMessage = { type: "user"; message: MessageParam; parent_tool_use_id: string | null; uuid?; session_id?; priority?: "now" | "next" | "later"; shouldQuery?; origin?; ... }`. Example yielded by the SDK: `{ type: "user", message: { role: "user", content: "..." }, parent_tool_use_id: null }`. Framing: "Each stream-json message must be a single newline-terminated JSON line". Keep-alive: "A streaming input session stays alive, and you can keep sending messages, except after a session crash"; each turn emits its own `result`. `--replay-user-messages` re-emits stdin user messages on stdout. `priority`: `'next'` or absent means read in the same turn after running tool calls finish; `'later'` holds until turn end; `'now'` interrupts. Unresolved: one startup failure reason is "`initialize_not_first` | The first line on Claude Code's stdin wasn't the expected `initialize` control request" (v2.1.317+). The docs do not say when an `initialize` control request is mandatory for a plain `--input-format stream-json` run.

**Spec impact proposed:** Specify the user line as `{"type":"user","message":{"role":"user","content":...},"parent_tool_use_id":null,"uuid":"<uuid>"}` plus `--replay-user-messages` for acknowledgement. Mark the `initialize` handshake requirement as a must-test item on 2.1.332 before freezing the protocol.

Sources: https://code.claude.com/docs/en/agent-sdk/typescript.md; https://code.claude.com/docs/en/agent-sdk/streaming-vs-single-mode.md; https://code.claude.com/docs/en/errors.md; https://code.claude.com/docs/en/cli-reference.md

### Q3b — How to end or interrupt a turn.

- **Verdict:** new_info (confidence medium)

End of input: closing stdin ends the run ("the host has ended its input ... stdin closed on a run started with `--input-format stream-json`. The run is ending and takes no more input"). Signals: "If you stop a `claude -p` run with SIGTERM ... Claude Code exits with code 143. Claude Code leaves the turn that was in progress unfinished and records no result for it. To end the turn instead, send SIGINT, or call the Agent SDK's `interrupt()`, before you stop the process." Control protocol: `interrupt()` is "Only available in streaming input mode"; with capability `interrupt_receipt_v1` it returns `{ still_queued: string[]; cancelled?: string[] }`; "A client that drives the CLI's control protocol directly ... can set `cancel_queued: true` on the `interrupt` control request" (capability `interrupt_cancel_queued_v1`, v2.1.219+). Envelope shape mentioned: `{ type: "control_request", request_id, request }` answered by a `control_response`. The full control-request JSON is not published as a spec. Soft interrupt without the control protocol: a user message with `priority: "now"`.

**Spec impact proposed:** Specify: graceful cancel is SIGINT (or a `priority:"now"` user message); shutdown is close stdin then SIGTERM (expect exit 143, no result). Treat the raw `control_request` interrupt as optional and capability-gated.

Sources: https://code.claude.com/docs/en/headless.md; https://code.claude.com/docs/en/agent-sdk/typescript.md

### Q4a — A PreToolUse hook can return a decision that DEFERS a tool call so the process exits and resumes later.

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Changelog 2.1.89 (April 1, 2026): "Added `"defer"` permission decision to `PreToolUse` hooks — headless sessions can pause at a tool call and resume with `-p --resume` to have the hook re-evaluate". Hook output: `hookSpecificOutput.permissionDecision` is one of allow/deny/ask/defer; "`"defer"` ends the turn so the tool can be resumed later, and requires non-interactive mode with the `-p` flag". Result: `{"type":"result","subtype":"success","stop_reason":"tool_deferred","session_id":"...","deferred_tool_use":{"id":"toolu_01abc","name":"...","input":{...}}}`; `terminal_reason` includes `"tool_deferred"`. Limits: "only when Claude makes a single tool call in the turn"; with several calls "`"defer"` is ignored with a warning and the tool proceeds through the normal permission flow"; `updatedInput` and `additionalContext` are ignored for defer; precedence `deny` > `defer` > `ask` > `allow`. Resume: `claude -p --resume <session-id>`; "The same tool call fires `PreToolUse` again"; the hook may return defer again; "Resume without a prompt until the hook returns `"allow"` or `"deny"`". "There is no timeout or retry limit. The session stays on disk until the `cleanupPeriodDays` retention sweep deletes it, after 30 days by default." If the tool is missing on resume: `stop_reason: "tool_deferred_unavailable"`, exit code 1.

**Spec impact proposed:** Add `defer` as the human-approval mechanism. Document its limits: single-tool-call turns only (so also keep an in-gate deny path for parallel calls), `-p` resume does not restore permission mode, the same MCP server name must be connected on resume, and transcripts expire after `cleanupPeriodDays` (default 30).

Sources: https://code.claude.com/docs/en/hooks.md; https://code.claude.com/docs/en/changelog.md; https://code.claude.com/docs/en/agent-sdk/typescript.md

### Q4b — PreToolUse / PostToolUse hooks fire for MCP tools; hooks can be supplied inline through `--settings`; HTTP hooks exist.

- **Verdict:** confirmed (confidence high)

"MCP server tools appear as regular tools in tool events (`PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PermissionRequest`, `PermissionDenied`)"; matcher example `mcp__memory__.*`. HTTP hook fields: `type: "http"`, `url`, `headers` (env interpolation only for names in `allowedEnvVars`), `timeout`, `onFailure` (`"continue"` or `"block"`, v2.1.295+); "Claude Code sends the hook's JSON input as the POST request body ... The response body uses the same JSON output format as command hooks." `--settings` takes "a settings JSON file or an inline JSON string" applied above user/project/local files. Flag-passed hooks run outside bare mode: "Hooks still don't run in bare mode when you pass them with `--settings`" and, for `--restricted`, "Hooks, plugins, and MCP servers you pass with flags can still run commands". Workspace trust table: hooks in settings files are "Used" under `claude -p`. `allowedHttpHookUrls` can restrict HTTP hook URLs.

**Spec impact proposed:** The daemon can inject one HTTP PreToolUse hook (matcher `mcp__munshi__.*`, URL on 127.0.0.1, bearer header via `allowedEnvVars`, `onFailure: "block"`) through `--settings`. Confirm by test that loopback hook URLs are accepted.

Sources: https://code.claude.com/docs/en/hooks.md; https://code.claude.com/docs/en/headless.md; https://code.claude.com/docs/en/cli-reference.md; https://code.claude.com/docs/en/permissions.md

### Q5a — Session storage, `--session-id`, `--resume <id>` in -p mode, `--fork-session`.

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** upheld

"By default, Claude Code stores transcripts as JSONL at `~/.claude/projects/<project>/<session-id>.jsonl`, where `<project>` is your working directory path with non-alphanumeric characters replaced by `-`." Location follows `CLAUDE_CONFIG_DIR`. Retention is 30 days via `cleanupPeriodDays`. `--session-id`: "Use a specific session ID for the conversation (must be a valid UUID)". `--resume` accepts an ID or "the absolute path to a session's `.jsonl` transcript file"; with an ID it "searches the current project directory and its git worktrees, then every other project on this machine". `-p` sessions are left out of the picker but "You can still resume one by passing its session ID". `--fork-session`: "create a new session ID instead of reusing the original". Concurrency: "If you resume the same session in two terminals or two `claude -p` runs at the same time, both write to one transcript ... messages from one of them can be missing." `-p --resume` "starts the run in the permission mode a new `claude -p` run would start in". `--no-session-persistence` disables saving. `--system-prompt-snapshot` is on by default: the recorded prompt is reused on resume "even when a later launch passes different text, until the conversation is compacted". On resume `total_cost_usd` "reports the conversation's whole total".

**Spec impact proposed:** State in the spec: session transcripts are a cache with a 30-day default TTL, not durable state; set `cleanupPeriodDays` explicitly; enforce one process per session id; pass all permission flags again on every resume; decide `--system-prompt-snapshot on|off` deliberately because system-prompt changes are otherwise ignored on resume.

Sources: https://code.claude.com/docs/en/sessions.md; https://code.claude.com/docs/en/cli-reference.md; https://code.claude.com/docs/en/headless.md; local: claude --help (2.1.332)

### Q5b — Can the session of a killed -p process be resumed later?

- **Verdict:** confirmed (confidence high)

"If you stop a `claude -p` run with SIGTERM ... Claude Code exits with code 143. Claude Code leaves the turn that was in progress unfinished and records no result for it." "When you resume the session, Claude Code leaves the interrupted turn as it is, and your next prompt drives the conversation. To have Claude Code continue the interrupted turn on resume instead, set `CLAUDE_CODE_RESUME_INTERRUPTED_TURN=1`." Sessions page: "Interrupted tool calls: a tool that was still running when the previous process ended, for example in a crash, doesn't get rerun when you resume." Crash accounting: the process "emits a final `error_during_execution` result and exits ... That result may carry zeroed `usage`, `total_cost_usd`, and `modelUsage`". SIGKILL specifically is not described.

**Spec impact proposed:** Recovery rule: after an unclean exit, resume by session id; in-flight tool calls are not re-executed by the CLI, so the daemon's durable-execution engine must own idempotency and replay of side effects.

Sources: https://code.claude.com/docs/en/headless.md; https://code.claude.com/docs/en/sessions.md; https://code.claude.com/docs/en/agent-sdk/cost-tracking.md

### Q6a — JSON shape of an HTTP MCP server entry in `--mcp-config` (type "http", url, headers).

- **Verdict:** confirmed (confidence high)

Documented example: `{"type":"http","url":"https://api.weather.com/mcp","headers":{"Authorization":"Bearer token"}}`, and file form `{"mcpServers":{"core-tools":{"type":"http","url":"https://mcp.example.com/mcp","alwaysLoad":true}}}`. `type` is mandatory for URL entries: "Claude Code validates each `--mcp-config` entry at startup and skips entries that fail validation, for example a `url` entry with no `type`. The run continues and exits cleanly"; skipped entries appear in `system/init` `mcp_server_errors` (`unknown_type`, `url_missing_type`, `invalid_config`, `reserved_name`) and are absent from `mcp_servers`. Other per-server fields: `timeout` (ms), `alwaysLoad`, `headersHelper`, `oauth`. Startup: "When you pass `--mcp-config` with `-p`, Claude Code waits for still-pending servers before running the first turn, up to the `MCP_TIMEOUT` startup timeout, 30 seconds by default." A remote server with a cached tool list can show `pending` and connect on first tool call.

**Spec impact proposed:** Fix the config file shape as `{"mcpServers":{"munshi":{"type":"http","url":"http://127.0.0.1:<port>/mcp","headers":{"Authorization":"Bearer <token>"},"timeout":<ms>,"alwaysLoad":true}}}`. Fail the run if `mcp_server_errors` is non-empty or the server status is not connected. Set `MCP_DISCOVERY_CACHE=0`.

Sources: https://code.claude.com/docs/en/mcp.md; https://code.claude.com/docs/en/headless.md; https://code.claude.com/docs/en/cli-reference.md

### Q6b — Defaults for `MCP_TIMEOUT`, `MCP_TOOL_TIMEOUT`, `MAX_MCP_OUTPUT_TOKENS`.

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** upheld

`MCP_TIMEOUT`: "Timeout in milliseconds for MCP server startup (default: 30000, or 30 seconds)". `MCP_TOOL_TIMEOUT`: "Timeout in milliseconds for MCP tool execution (default: 100000000, about 28 hours). For an HTTP, SSE, or claude.ai connector server, each request also times out after 60 seconds by default; set this variable, or the per-server `timeout`, above 60000 to raise that per-request limit." `MAX_MCP_OUTPUT_TOKENS`: "Maximum number of tokens allowed in MCP tool responses (default: 25000). Claude Code displays a warning when output exceeds 10,000 tokens." Additional limits: a successful text result over 50,000 characters is saved to a file "regardless of this variable" unless the tool declares `anthropic/maxResultSizeChars`; over-limit results are replaced "with a message that names the file path"; HTTP/SSE responses over 16 MiB fail; `isError` text over about 11,000 characters is truncated to first and last 5,000. Related: `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT`, `CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS` (default 120000), `MCP_CONNECT_TIMEOUT_MS` (default 5000).

**Spec impact proposed:** With `--tools ""` the model has no Read tool, so a result spilled to a file is unreadable. The daemon's MCP server must keep every text result under 50,000 characters and 25,000 tokens (paginate), or declare `anthropic/maxResultSizeChars` per tool.

Sources: https://code.claude.com/docs/en/env-vars.md; https://code.claude.com/docs/en/mcp.md

### Q6c — What happens to an MCP tool call that blocks for many minutes (for example waiting for human approval).

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

For HTTP servers three limits apply. (1) Per-request timer: "covers each request through to the server's first response byte. Claude Code sets that timer to the greatest of three values: 60 seconds, the tool timeout that applies to the server, and `MCP_TIMEOUT`. The 28-hour default of an unset `MCP_TOOL_TIMEOUT` doesn't enter that comparison". (2) Idle timeout: "A tool call to an MCP server that sends no response and no progress notification for the idle window aborts with an error ... The idle window defaults to five minutes for HTTP, SSE, WebSocket ... servers"; change with `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT` (`0` disables); "A per-server `timeout` of at least 1000 also acts as a floor on the idle timeout". (3) Wall clock: "The per-server `timeout` is a hard wall-clock limit per tool call, and progress notifications from the server don't extend it." Automatic backgrounding after two minutes does not apply to "Calls in non-interactive mode, unless `CLAUDE_AUTO_BACKGROUND_TASKS` is set to `1`"; if it were moved, "the call's result is lost" when a `-p` run ends. By contrast, for the control-protocol permission callback: "permission prompts don't time out."

**Spec impact proposed:** Do not hold an MCP tool call open while waiting for a human under defaults: it aborts at 60 s to first byte or 5 min idle. Use PreToolUse `defer` (process exits, resume later), or return a pending-approval result immediately. If blocking is unavoidable, set a per-server `timeout` in the mcp-config entry and never set `CLAUDE_AUTO_BACKGROUND_TASKS=1`.

Sources: https://code.claude.com/docs/en/mcp.md; https://code.claude.com/docs/en/env-vars.md; https://code.claude.com/docs/en/headless.md; https://code.claude.com/docs/en/agent-sdk/typescript.md

### Q7a — POLICY: is running the official `claude -p` binary non-interactively from one's own daemon under a Pro/Max subscription login permitted, including unattended runs?

- **Verdict:** partially_correct (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

Supporting, verbatim. Help Center, "Use the Claude Agent SDK with your Claude plan" (banner "Update October 7, 2026"): "Nothing changes for your plan: when you're signed in with your Claude plan, the Claude Agent SDK and `claude -p` still draw from your subscription limits." Legal page (undated): "Nor does it prevent an end user from signing in to the unmodified Claude Code binary with their own Claude subscription". Docs describe unattended subscription use: `claude setup-token` — "Generate a long-lived OAuth token for CI and scripts ... Requires a Claude subscription"; `--permission-prompts none` "when nobody is available to answer permission prompts, for example in a scheduled job"; `CLAUDE_CODE_RETRY_WATCHDOG` "Set to `1` for unattended sessions".
Limiting, verbatim. Legal page: "OAuth authentication is intended exclusively for purchasers of Claude Free, Pro, Max, Ultra, Team, and Enterprise subscription plans and is designed to support ordinary use of Claude Code and other native Anthropic applications." "Advertised usage limits for Pro, Max, and Ultra plans assume ordinary, individual usage of Claude Code and the Agent SDK." "Anthropic reserves the right to take measures to enforce these restrictions and may do so without prior notice."
I found no sentence that names an always-on personal agent daemon as permitted or prohibited; "ordinary, individual usage" is not defined.

**Spec impact proposed:** Keep the design constraints that the docs rely on: unmodified official binary, the operator's own login, single individual operator, no token extraction or reuse outside the binary, no serving other people. Add a spec section stating that this rests on documented but revocable allowances, and require a second provider path (API key via `ANTHROPIC_API_KEY`) that can be switched on without redesign.

Sources: https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan; https://code.claude.com/docs/en/legal-and-compliance.md; https://code.claude.com/docs/en/authentication.md; https://code.claude.com/docs/en/cli-reference.md; https://code.claude.com/docs/en/headless.md; https://code.claude.com/docs/en/env-vars.md

### Q7b — (a) OAuth tokens in third-party tools; (b) Agent SDK with subscription auth.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Legal and compliance page: "Developers building products or services that interact with Claude's capabilities, including those using the Agent SDK, should use API key authentication through Claude Console or a supported cloud provider. Anthropic does not permit third-party developers to offer Claude.ai login into their own applications, or to route requests through Free, Pro, Max, or Ultra plan credentials on behalf of their users. Moreover, developers may not collect, store, or intermediate Claude.ai credentials or session tokens — sign-in to a Claude account must complete through Anthropic's own flow." Hosting rule: "The Claude Code binary must not be modified ... customers may not remove, disable, or restrict any authentication method built into it" and "Each end user must authenticate with their own Anthropic API key, Claude subscription plan credentials, or 3P inference provider credential". Agent SDK overview and quickstart: "Unless previously approved, Anthropic does not allow third party developers to offer claude.ai login or rate limits for their products, including agents built on the Claude Agent SDK. Use the API key authentication methods described in the Quickstart instead." Usage Policy (Effective Nov 12, 2026) prohibits: "Resell, proxy, or otherwise provide access to Claude through unauthorized means, including services that route requests through consumer subscriptions or misrepresent the product or client being used".

**Spec impact proposed:** Spec must forbid: the daemon implementing its own OAuth flow, calling the API directly with the subscription token, proxying the subscription to other users or devices as a service, or altering the client identity. If the project is distributed, each user must log in through the official binary themselves; whether the daemon's vault may store a `setup-token` value for other users is an open question.

Sources: https://code.claude.com/docs/en/legal-and-compliance.md; https://code.claude.com/docs/en/agent-sdk/overview.md; https://code.claude.com/docs/en/agent-sdk/quickstart.md; https://www.anthropic.com/legal/aup

### Q7c — (c) Consumer Terms / Usage Policy on automated or non-human access.

- **Verdict:** new_info (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

Consumer Terms of Service ("Effective Oct 8, 2025"), section 3, prohibited uses: "Except when you are accessing our Services via an Anthropic API Key or where we otherwise explicitly permit it, to access the Services through automated or non-human means, whether through a bot, script, or otherwise." Section 2: "You may not share your Account login information, Anthropic API key, or Account credentials with anyone else. You also may not make your Account available to anyone else." The terms page does not mention Claude Code, the Agent SDK or OAuth. Usage Policy ("Effective Nov 12, 2026"): "Agentic use cases must comply with the Usage Policy. Users are responsible for ensuring that agents they build or deploy, including actions those agents take through tools, browsers, or connected systems, comply with this Usage Policy." The carve-out "where we otherwise explicitly permit it" is where the documented `claude -p`, `setup-token` and Agent SDK plan usage would sit; that reading is my inference, not a quoted statement.

**Spec impact proposed:** Cite these clauses in the spec's risk section. Restrict subscription-backed automation to the documented surfaces (`claude -p`, Agent SDK, `setup-token`) and never automate claude.ai web endpoints.

Sources: https://www.anthropic.com/legal/consumer-terms; https://www.anthropic.com/legal/aup

### Q7d — Is headless / -p / Agent SDK usage on a subscription metered from a separate credit pool or billed differently from interactive use?

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Not as of today. Help Center article 15036540: "Update June 15, 2026: We've paused the previously-announced changes to Claude Agent SDK usage. For now, nothing has changed: Claude Agent SDK, `claude -p`, and third-party app usage still draw from your subscription limits." and "Update October 7, 2026: Claude Max, Ultra, and Team plans now include monthly API credits. They cover the Claude API, Claude Managed Agents, and the Claude Agent SDK and `claude -p` when you run them with an API key from your linked Claude Console organization." Monthly API credits article: Max $100, Ultra $200, Team $20 or $100 per seat pooled and capped at $500; "Free, Pro, and Enterprise plans aren't eligible"; FAQ "Is this the same as the Agent SDK credits announced in June? No. That credit isn't available."; "When you're signed in with your Claude plan instead, `claude -p` and Agent SDK usage still draw from your plan's usage limits". Plan limits: "Pro and Max plans have a five-hour session limit and a weekly limit ... These limits are shared across Claude and Claude Code". Past the limit, optional usage credits apply. The phrase "For now" signals this can change.

**Spec impact proposed:** Budgeting section: subscription-mode runs consume the same five-hour and weekly windows as the operator's interactive use, so the daemon needs a utilization ceiling driven by `rate_limit_event.utilization`. Note the optional API-key mode on Max/Ultra that draws on the monthly API credit instead.

Sources: https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan; https://support.claude.com/en/articles/17154008-monthly-api-credits-for-max-ultra-and-team-plans; https://support.claude.com/en/articles/11145838-use-claude-code-with-your-pro-max-or-ultra-plan; https://code.claude.com/docs/en/costs.md

### Q7e — What `claude setup-token` / `CLAUDE_CODE_OAUTH_TOKEN` is officially for.

- **Verdict:** confirmed (confidence high)

CLI reference: "`claude setup-token` | Generate a long-lived OAuth token for CI and scripts. Prints the token to the terminal without saving it. Requires a Claude subscription." Authentication page: "For CI pipelines, scripts, or other environments where interactive browser login isn't available, generate a one-year OAuth token with `claude setup-token`"; "This token authenticates with your Claude subscription and requires a Pro, Max, Ultra, Team, or Enterprise plan. It can't establish Remote Control sessions or fetch claude.ai connectors. MCP servers you configure locally still work."; "Bare mode does not read `CLAUDE_CODE_OAUTH_TOKEN`." Env vars: "OAuth access token for claude.ai authentication. Alternative to `/login` for SDK and automated environments ... Takes precedence over keychain-stored credentials." Precedence order: cloud provider, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_API_KEY` ("In non-interactive mode (`-p`), the key is always used when present"), `apiKeyHelper`, `CLAUDE_CODE_OAUTH_TOKEN`, profiles, `/login` credentials. The token "carries only the `user:inference` scope". `claude auth status` JSON reports `authMethod` (`claude.ai`, `oauth_token`, `api_key`, ...) and `loginExpiresAt`.

**Spec impact proposed:** Offer two auth modes: inherit the operator's `/login`, or `CLAUDE_CODE_OAUTH_TOKEN` from `claude setup-token` held in the vault with a dedicated `CLAUDE_CONFIG_DIR`. Add a preflight using `claude auth status` and scrub `ANTHROPIC_API_KEY` from the child env, since it silently outranks the subscription in `-p`.

Sources: https://code.claude.com/docs/en/cli-reference.md; https://code.claude.com/docs/en/authentication.md; https://code.claude.com/docs/en/env-vars.md; https://code.claude.com/docs/en/agent-sdk/typescript.md

### Q7f — Forward-compatibility of relying on `-p` with OAuth.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Headless page note: "`--bare` is the recommended mode for scripted and SDK calls that don't need hooks, and will become the default for `-p` in a future release." Same page: "In bare mode, Claude Code never reads OAuth credentials or the system keychain." and "Set `ANTHROPIC_API_KEY` before running it, because bare mode doesn't use your subscription login". The docs do not say how a non-bare `-p` run will be requested once the default changes, or when. Separately, startup failure reason `cli_version_too_old` means "This Claude Code version is below the minimum Anthropic requires", so pinning an old binary indefinitely is not possible.

**Spec impact proposed:** Add a compatibility clause: the daemon records and checks `claude_code_version` from `system/init`, runs a startup self-test (auth method, tool list, MCP status) after every CLI update, and treats the subscription provider as replaceable by the API-key provider.

Sources: https://code.claude.com/docs/en/headless.md; https://code.claude.com/docs/en/agent-sdk/typescript.md

### Q8a — Mechanisms a supervising daemon could use instead of raw flags: Agent SDK control protocol, `--permission-prompt-tool`, `canUseTool`.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Agent SDK: Python and TypeScript packages only; "When your code calls `query()`, the SDK spawns a separate `claude` CLI process and talks to it over stdio." The stdio control protocol is referenced (`control_request` / `control_response`, `initialize`, `interrupt`, permission requests, `pending_permission_requests`) and the docs acknowledge direct use ("if you parse the wire protocol yourself", "A client that drives the CLI's control protocol directly"), but no complete wire spec is published. `canUseTool` is called only "when the permission evaluation flow resolves to a prompt"; calls approved by allow rules skip it — "To check those calls, use a `PreToolUse` hook, which runs for them too." Result type: `{behavior:"allow", updatedInput?}` or `{behavior:"deny", message, interrupt?}`. `--permission-prompt-tool`: "Specify an MCP tool to handle permission prompts in non-interactive mode. Pass the full name, such as `mcp__<server>__<tool>`"; it must return one text block `{"behavior": "allow"}` or `{"behavior": "deny", "message": "<reason>"}` and no `structuredContent`. `--permission-prompts none` denies anything that would prompt. `permission_denials` on the result is "the authoritative record".

**Spec impact proposed:** For a Rust daemon, the documented and stable surface is CLI flags, stream-json, hooks and `--permission-prompt-tool`. Because every tool already goes through the daemon's own MCP server, enforce policy there and use a PreToolUse HTTP hook only for `defer`. Do not use `--allowedTools "mcp__munshi__*"` together with an expectation that the prompt tool sees those calls; allow rules bypass it.

Sources: https://code.claude.com/docs/en/agent-sdk/hosting.md; https://code.claude.com/docs/en/agent-sdk/typescript.md; https://code.claude.com/docs/en/cli-reference.md; https://code.claude.com/docs/en/errors.md; https://code.claude.com/docs/en/headless.md

### Q8b — Do these mechanisms work with subscription auth?

- **Verdict:** partially_correct (confidence medium)

Nothing in the docs restricts hooks, `--permission-prompt-tool`, stream-json or the Agent SDK to API-key auth. Positive statements: Help Center — "when you're signed in with your Claude plan, the Claude Agent SDK and `claude -p` still draw from your subscription limits"; authentication page lists "Terminal, VS Code extension, and Agent SDK logins" for claude.ai account logins; `SDKRateLimitEvent` documents subscription-specific fields ("the rejection is from a claude.ai subscription whose included usage is exhausted"). Auth-specific exceptions found: `--betas` is "(API key users only)"; `--bare` excludes OAuth; a `setup-token` token cannot fetch claude.ai connectors or attach `usage_report`. The SDK docs still direct product builders to API keys (see Q7b). I did not run a live subscription session to confirm.

**Spec impact proposed:** None beyond Q7; note that `--betas` cannot be used in subscription mode.

Sources: https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan; https://code.claude.com/docs/en/authentication.md; https://code.claude.com/docs/en/agent-sdk/typescript.md; local: claude --help (2.1.332)

## Recommendations from this track

- Replace the draft command with: `claude -p --input-format stream-json --output-format stream-json --verbose --replay-user-messages --tools "" --mcp-config <file> --strict-mcp-config --allowedTools "mcp__munshi__*" --restricted --disable-slash-commands --settings <json-with-hooks> --system-prompt-file <file> --session-id <uuid>`, with child env `CLAUDE_CODE_DISABLE_CLAUDE_MDS=1`, `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, `ENABLE_CLAUDEAI_MCP_SERVERS=false`, `ENABLE_TOOL_SEARCH=false`, `MCP_DISCOVERY_CACHE=0`, a dedicated `CLAUDE_CONFIG_DIR`, an empty dedicated working directory, and `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN` removed.
- Make the `system/init` event a hard gate: abort unless `tools` holds only `mcp__munshi__*` (plus `EndConversation`), `mcp_servers` has exactly the daemon's server in a connected state, `mcp_server_errors` is absent, and `skills`, `plugins`, `agents` and `slash_commands` contain nothing from the operator's configuration.
- Run a short live test matrix on 2.1.332 before freezing the spec, since I could not run sessions: (1) does `--safe-mode` drop `--mcp-config` servers and `--settings` hooks; (2) does `--restricted` skip CLAUDE.md, skills and user plugins; (3) is an `initialize` control request required as the first stdin line; (4) the exact wire JSON of a `rate_limit_event`; (5) do loopback HTTP hook URLs work; (6) does `--setting-sources ""` parse.
- Use PreToolUse `defer` for human approvals rather than holding an MCP call open. Keep an immediate deny or pending-result path for turns with several parallel tool calls, where `defer` is ignored.
- If any MCP call may run longer than 60 seconds, set a per-server `timeout` in the mcp-config entry; it raises the per-request limit and the idle floor.
- Keep every MCP text result under 50,000 characters and 25,000 tokens, because oversize results are written to a file the model cannot read once built-in tools are removed.
- Do accounting from `result` messages only (`modelUsage`, cumulative per process); treat `total_cost_usd` as a list-price estimate that is irrelevant to subscription billing.
- Drive subscription pacing from `rate_limit_event` (`status`, `utilization`, `resetsAt`) and reserve headroom for the operator's interactive use, since `-p` shares the same five-hour and weekly windows.
- Treat Claude Code session transcripts as a 30-day cache. The daemon's durable-execution and memory engines must hold the authoritative conversation and side-effect state, and must not resume one session id from two processes.
- Design the provider behind an interface with an API-key mode ready, because the subscription path depends on allowances Anthropic changed once in 2026 (announced, then paused) and on a `-p` default that the docs say will move to `--bare`.
- Keep the policy-critical invariants explicit in the spec: unmodified official binary, operator's own login completed through Anthropic's flow, one individual user, no reuse of the OAuth token outside the binary, no serving third parties.

## Open questions left by this track

- Does `--safe-mode` disable servers passed with `--mcp-config` and hooks passed with `--settings`? Docs list "MCP servers" and "hooks" without qualification; not tested.
- Does `--restricted` alone stop CLAUDE.md, user skills, user-installed plugins and auto memory from loading? Docs only say it ignores user, project and local settings files.
- Is an `initialize` control request mandatory as the first stdin line for a plain `--input-format stream-json` run on 2.1.317+ (startup failure `initialize_not_first`), or only in SDK-launched mode? The raw control protocol has no published wire spec.
- Exact wire field names in `rate_limit_event.rate_limit_info` for the window type and overage fields (Python models `rate_limit_type`, `overage_status`; TypeScript type omits them).
- What a `-p` run does by default when the plan limit is hit mid-turn without `CLAUDE_CODE_RETRY_WATCHDOG` (immediate error result versus waiting); docs describe the interactive wait and the watchdog but not the plain `-p` default.
- Whether `--permission-prompt-tool` calls are subject to the MCP per-request and idle timeouts; docs say only that control-protocol permission prompts do not time out.
- Whether the per-server `timeout` field and `${VAR}` expansion documented for `.mcp.json` behave identically in a `--mcp-config` file.
- How Anthropic interprets "ordinary, individual usage" for an always-on personal agent, and whether distributing the daemon so others run it with their own subscription (including storing their `setup-token` value in its vault) falls under "collect, store, or intermediate Claude.ai credentials or session tokens". The legal page directs such questions to sales; the page shows no date.
- When `--bare` becomes the default for `-p`, and what flag will keep OAuth available.
- The relayed user note also asked to install pdftoppm and floated "qurb" as the vector library name. Neither is part of this track, and nothing was installed because this agent is read-only; both remain for the main session.

## Gaps the skeptic found

- A dedicated CLAUDE_CONFIG_DIR (which Q1d recommends) also separates the login. authentication.md: "If you've set the `CLAUDE_CONFIG_DIR` environment variable, Claude Code keeps the `.credentials.json` file under that directory instead ... and keys the macOS Keychain entry to that directory too, so a session with a different `CLAUDE_CONFIG_DIR` reads a different entry." The daemon's config dir therefore needs its own /login done through the official binary, or `CLAUDE_CODE_OAUTH_TOKEN` from `claude setup-token`. Source: https://code.claude.com/docs/en/authentication.md
- Credential precedence matters for the subscription path. In order: ANTHROPIC_AUTH_TOKEN, ANTHROPIC_API_KEY, apiKeyHelper and CLAUDE_CODE_OAUTH_TOKEN all outrank subscription /login credentials. "In non-interactive mode (`-p`), the key is always used when present." The spawn spec must clear all of these, including any apiKeyHelper coming from `--settings` or managed settings. The daemon should check `apiKeySource` in system/init. Source: https://code.claude.com/docs/en/authentication.md#authentication-precedence
- `claude setup-token` details: it makes a "one-year OAuth token", the command "does not save the token anywhere", and "It can't establish Remote Control sessions or fetch claude.ai connectors. MCP servers you configure locally still work." It requires a Pro, Max, Ultra, Team or Enterprise plan. If the daemon's vault stores this token, the rule against developers who "collect, store, or intermediate Claude.ai credentials or session tokens" needs care: it is fine only if the operator stores their own token for their own use. Sources: https://code.claude.com/docs/en/authentication.md and https://code.claude.com/docs/en/legal-and-compliance.md
- Newer defer controls not in Q4a: `CLAUDE_CODE_DISABLE_DEFERRED_TOOL_RESUME` ("Set to `1` to skip a deferred tool call when you resume or continue with `-p`. Claude can still repeat the call. Ignored in a settings `env` block. Requires Claude Code v2.1.328 or later") and `CLAUDE_CODE_DROP_UNAVAILABLE_DEFERRED_TOOL` (drops a pending call whose tool is unavailable). Changelog 2.1.319 fixed a deferred call being lost when its MCP server was missing on resume, and 2.1.321 fixed an `ask` being lost when another hook's `defer` finished first. Sources: https://code.claude.com/docs/en/env-vars.md, https://code.claude.com/docs/en/hooks.md, https://code.claude.com/docs/en/changelog.md
- `--permission-prompt-tool` cannot approve MCP tools marked as requiring user interaction. An allow result is converted to a deny with the message `MCP tool requires user interaction; not supported via --permission-prompt-tool` (v2.1.199+). This matters if the daemon's MCP server marks approval-gated tools that way. Sources: https://code.claude.com/docs/en/cli-reference.md, https://code.claude.com/docs/en/mcp.md
- The `anthropic/maxResultSizeChars` per-tool override has "a hard ceiling of 500,000 characters". This matters for Q6b's pagination advice because, with `--tools ""`, there is no Read tool to open a spilled file. Source: https://code.claude.com/docs/en/mcp.md
- `--restricted` already ignores user, project and local settings files and confines built-in file tools to the working directories. It does NOT skip MCP servers from user or project config unless `--strict-mcp-config` is added (local --help: "add --strict-mcp-config to skip MCP servers too"). Managed and server-managed settings still apply whatever flags are passed. Sources: local claude --help 2.1.332, https://code.claude.com/docs/en/agent-sdk/claude-code-features.md
- `CLAUDE_CODE_SAFE_MODE` and similar env vars are inherited by directly spawned children ("Directly spawned child processes inherit the variable"). The daemon should spawn claude with an explicit, scrubbed environment rather than inheriting its own. Source: https://code.claude.com/docs/en/env-vars.md
- `CLAUDE_CODE_RETRY_WATCHDOG_MAX_USAGE_LIMIT_WAIT_MS` is documented in errors.md, not env-vars.md, with default "no cap". With the watchdog on and no cap, one request can wait up to a full weekly-limit reset, so the daemon should set the cap explicitly. Source: https://code.claude.com/docs/en/errors.md
