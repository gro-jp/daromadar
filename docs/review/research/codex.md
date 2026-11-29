# Research track: Codex CLI as a supervised subprocess

Read-only fact-check of the Gemini-drafted specs, run on 2026-11-29 against primary sources.
Each decision-critical finding was then re-checked by an independent skeptic agent;
its verdict and any correction are shown under the finding. Findings are research notes,
not decisions: the decisions are in the specs.

## Summary

Sources checked: the protocol Rust source at tag rust-v0.172.0 (raw.githubusercontent.com), the live docs (developers.openai.com/codex now redirects to learn.chatgpt.com/docs), the Sign in with ChatGPT (SIWC) docs, and local `--help` output. The GitHub releases feed shows 0.174.0-alpha.9 as the newest build, so the live docs may be a little ahead of 0.172.

Overall: the draft's method and notification names are correct. Five things need fixing.
(1) Token usage is nested: `params.tokenUsage.{total,last}.{totalTokens,inputTokens,cachedInputTokens,cacheWriteInputTokens,outputTokens,reasoningOutputTokens}` plus `modelContextWindow`.
(2) The wire format leaves out the `"jsonrpc":"2.0"` field.
(3) "Immediately deny native approval callbacks" is not a lockdown. Under read-only sandbox plus `on-request`, read commands run with no approval request, and under `never` no requests are sent at all. Native tools have to be removed through config: `features.shell_tool=false` removes exec_command/write_stdin, and `web_search="disabled"`, `features.view_image=false`, `features.image_generation=false`, `features.apps=false`, `features.plugins=false`, `features.multi_agent=false`, `features.memories=false`, `features.hooks=false`, `features.goals=false`, `features.sleep_tool=false`, `skills.bundled.enabled=false` and `skills.include_instructions=false` cover the rest. `apply_patch` is registered from the model catalog (`model_info.apply_patch_tool_type`) and no feature flag turns it off, so file-change approvals still have to be declined. There is no single "disable all native tools" switch.
(4) Under `approval_policy="never"` with a non-full-access sandbox, MCP tool calls are not auto-approved. Set `default_tools_approval_mode="approve"` on the daemon's own MCP server.
(5) Policy and stability. The docs say "The app-server command is experimental and isn't supported for production workloads." They also say app-server auth "has never been permitted for commercial or hosted services" and recommend that local/open-source apps move to Sign in with ChatGPT plan-usage ("token sharing"), which has its own Codex app-server recipe. A personal, non-commercial, local daemon may keep using Codex's own login, but that is tolerated, not endorsed.

Also new: the experimental `dynamicTools` on `thread/start` (server request `item/tool/call`) lets the daemon serve its own tools over stdio without running an MCP HTTP server.

| Draft claim | Verdict |
|---|---|
| `initialize` → `thread/start` → `turn/start` | Confirmed; the client must also send the `initialized` notification |
| `item/agentMessage/delta`, `item/reasoning/summaryTextDelta`, `thread/tokenUsage/updated`, `turn/completed` | Names confirmed; token-usage shape is wrong (nested) |
| JSON-RPC 2.0 | Partly; the `jsonrpc` field is omitted on the wire |
| Deny native callbacks = lockdown | Refuted |
| ChatGPT-plan login for a self-built daemon | Tolerated for local non-commercial use; SIWC is the endorsed path |

## Findings

### Q1a — Transport: daemon spawns `codex app-server --listen stdio://` and speaks JSON-RPC 2.0 over JSONL.

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Docs: "`codex app-server` supports bidirectional communication using JSON-RPC 2.0 messages (with the `"jsonrpc":"2.0"` header omitted on the wire)." "`stdio` (`--listen stdio://`, default): newline-delimited JSON (JSONL)." Local help: `--listen <URL>` accepts `stdio://` (default), `unix://`, `unix://PATH`, `ws://IP:PORT`, `off`; `--stdio` is equivalent. Requests carry `method`, `params`, `id`; notifications leave out `id`. The docs also say: "The app-server command is experimental and isn't supported for production workloads."

**Spec impact proposed:** State that messages are JSON-RPC-2.0-shaped but have no `jsonrpc` field. The codec must not require it on input and should not send it.

Sources: https://learn.chatgpt.com/docs/app-server.md; https://learn.chatgpt.com/docs/mcp-server.md; local: codex app-server --help

### Q1b — Handshake: initialize (clientInfo, capabilities, experimental opt-in) then initialized.

- **Verdict:** confirmed (confidence high)

v1.rs @0.172: `InitializeParams { client_info: ClientInfo{name, title?, version}, capabilities?: InitializeCapabilities }`. Capabilities (camelCase): `experimentalApi`, `optOutNotificationMethods`, `requestAttestation`, `mcpServerOpenaiFormElicitation`, `explicitGatewayOauth`, `requiredHumanApproval` (needs experimentalApi), `extensions`. `InitializeResponse { userAgent, codexHome, platformFamily, platformOs }`. Docs: "Requests sent before initialization receive a `Not initialized` error, and repeated `initialize` calls on the same connection return `Already initialized`." Experimental use without opt-in is rejected with "<descriptor> requires experimentalApi capability". Docs: "Use `clientInfo.name` to identify your client for the OpenAI Compliance Logs Platform."

**Spec impact proposed:** Spell out: initialize{clientInfo:{name:"munshi",title,version},capabilities:{experimentalApi:true (only if dynamicTools/permissions are used), optOutNotificationMethods:[...]}} → wait for result → send {method:"initialized"}.

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/v1.rs; https://learn.chatgpt.com/docs/app-server.md#initialization

### Q1c — thread/start params: cwd, model, approval policy, sandbox/permission profile, config overrides, base/developer instructions, ephemeral.

- **Verdict:** confirmed (confidence high)

ThreadStartParams @0.172 (camelCase): `model`, `modelProvider`, `serviceTier`, `cwd`, `approvalPolicy`, `approvalsReviewer`, `sandbox` (SandboxMode: `read-only`|`workspace-write`|`danger-full-access`), `permissions` (experimental: named profile id, can't be combined with `sandbox`), `config` (map<string,JSON>), `serviceName`, `baseInstructions`, `developerInstructions`, `ephemeral`, `environments` (experimental), `dynamicTools` (experimental), `historyMode` (experimental), `personality` (deprecated). The response includes `thread{id,sessionId,ephemeral,...}` and `instructionSources`, and the server emits `thread/started`. Docs: "If you mark an enabled MCP server as `required` in config and that server fails to initialize, `thread/start` and `thread/resume` fail".

**Spec impact proposed:** Use `baseInstructions` to replace the built-in Codex coding prompt and `developerInstructions` for the daemon persona. Log `instructionSources` and fail if it is non-empty, which proves no AGENTS.md was loaded.

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/v2/thread.rs; https://learn.chatgpt.com/docs/app-server.md#start-or-resume-a-thread

### Q1d — thread/resume, thread/fork, turn/start (input items, effort, output schema), turn/interrupt.

- **Verdict:** confirmed (confidence high)

`thread/resume {threadId, excludeTurns?}`. `thread/fork` copies history (`lastTurnId`, `ephemeral: true` for in-memory) and returns `forkedFromId`. TurnStartParams: `threadId`, `input: UserInput[]` (`{type:"text",text}`, `{type:"image",url}`, `{type:"localImage",path}`, `{type:"skill",...}`), `cwd`, `approvalPolicy`, `sandboxPolicy`, `permissions` (exp), `model`, `effort`, `summary`, `outputSchema` ("applies only to the current turn"), `toolOutput`, `serviceTier`. Overrides "become the defaults for later turns on the same thread". `turn/interrupt {threadId, turnId}` → `{}`; the turn then ends with `status: "interrupted"`. Also: `turn/steer {threadId,input,expectedTurnId}` and `thread/inject_items`. `thread/rollback` was removed; use `thread/revert`. Resume with a different provider returns -32600 `data.type=modelProviderMismatch`.

**Spec impact proposed:** Add turn/steer and thread/revert to the provider interface if needed. Note that `outputSchema` is per-turn only.

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/v2/turn.rs; https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/common.rs; https://learn.chatgpt.com/docs/app-server.md#turns

### Q1e — Streaming notifications: item/agentMessage/delta, item/reasoning/summaryTextDelta, turn/completed; item started/completed incl. MCP tool call items.

- **Verdict:** confirmed (confidence high)

common.rs @0.172 registers: `item/started`, `item/completed`, `item/agentMessage/delta`, `item/reasoning/summaryTextDelta`, `item/reasoning/summaryPartAdded`, `item/reasoning/textDelta`, `item/commandExecution/outputDelta`, `item/mcpToolCall/progress`, `item/plan/delta`, `turn/started`, `turn/completed`, `turn/diff/updated`, `turn/plan/updated`, `serverRequest/resolved`, `error`, `warning`, `configWarning`, `deprecationNotice`, `mcpServer/startupStatus/updated`, `account/rateLimits/updated`, `model/rerouted`. The `mcpToolCall` item has `id, server, tool, status, arguments, result, error, durationMs` (plus appContext/mcpAppUi/pluginId/readOnlyHint). The `dynamicToolCall` item has `{id, tool, arguments, status, contentItems?, success?, durationMs?}`. TurnStatus enum: `completed`|`interrupted`|`failed`|`inProgress`. Failures carry `turn.error {message, codexErrorInfo?, additionalDetails?}`. Docs: item/completed is "the authoritative state".

**Spec impact proposed:** Add TurnStatus values and treat only `completed` as success. Use item/completed as the source of truth, not concatenated deltas.

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/common.rs; https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/v2/turn.rs; https://learn.chatgpt.com/docs/app-server.md#events

### Q1f — thread/tokenUsage/updated with fields inputTokens, cachedInputTokens, outputTokens, reasoningOutputTokens.

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

thread.rs @0.172: `ThreadTokenUsageUpdatedNotification { threadId, turnId, tokenUsage: ThreadTokenUsage }`; `ThreadTokenUsage { total: TokenUsageBreakdown, last: TokenUsageBreakdown, modelContextWindow: number|null }`; `TokenUsageBreakdown { totalTokens, inputTokens, cachedInputTokens, cacheWriteInputTokens (serde default), outputTokens, reasoningOutputTokens }`. So the field names are right, but they sit two levels down. `total` is cumulative for the thread and `last` is the most recent request.

**Spec impact proposed:** Change the usage parser to read params.tokenUsage.last.* per request (or total.* for cumulative), and add totalTokens, cacheWriteInputTokens and modelContextWindow.

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/v2/thread.rs

### Q1g — Error signalling.

- **Verdict:** new_info (confidence high)

`error` notification: `{ error: TurnError{message, codexErrorInfo?, additionalDetails?}, willRetry: bool, threadId, turnId }`. Docs: "If `willRetry` is `true`, the server retries and the turn stays active." CodexErrorInfo @0.172 (camelCase): contextWindowExceeded, sessionBudgetExceeded, usageLimitExceeded, apiKeySpendLimitExceeded, projectSpendLimitExceeded, organizationSpendLimitExceeded, rateLimitExceeded, flexUnavailable, serverOverloaded, modelNotFound, policyCapacityUnavailable, inferenceHookDenied, cyberPolicy, bioPolicy, misalignmentPolicyViolation, tooManyDenials, httpConnectionFailed{httpStatusCode}, responseStreamConnectionFailed{..}, internalServerError, unauthorized, badRequest, threadRollbackFailed, sandboxError, responseStreamDisconnected{..}, responseTooManyFailedAttempts{..}, activeTurnNotSteerable{turnKind}, plus an untagged `other`. JSON-RPC errors: -32600 with `data.reason=serverShuttingDown`; -32001 "Server overloaded; retry later." (WebSocket).

**Spec impact proposed:** Map codexErrorInfo to provider error classes (usageLimitExceeded/rateLimitExceeded → backoff until resetsAt; unauthorized → re-auth; contextWindowExceeded → compact/new thread). Ignore errors with willRetry=true. Accept unknown variants.

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/v2/shared.rs; https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/v2/notification.rs; https://learn.chatgpt.com/docs/app-server.md#errors

### Q2a — Server-to-client requests the client must answer.

- **Verdict:** confirmed (confidence high)

common.rs @0.172 server requests: `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/tool/requestUserInput`, `mcpServer/elicitation/request`, `item/permissions/requestApproval`, `item/tool/call` (dynamic tools), `account/chatgptAuthTokens/refresh` (only for external-token auth mode), `attestation/generate` (only if `requestAttestation`). Docs: `account/chatgptAuthTokens/refresh` is sent "after an authorization error"; "Requests time out after about 10 seconds." With Codex-managed ChatGPT auth, Codex refreshes tokens itself and no refresh request is sent. Note the user-input request is named `item/tool/requestUserInput`, while the docs heading says `tool/requestUserInput`.

**Spec impact proposed:** Implement a default handler for every server request listed here, and respond with a JSON-RPC error to any unknown server request so the turn does not hang.

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/common.rs; https://learn.chatgpt.com/docs/app-server.md#approvals

### Q2b — "Any native command/file approval callback is immediately denied" — valid decline responses.

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

CommandExecutionApprovalDecision: `accept`, `acceptForSession`, `acceptWithExecpolicyAmendment{execpolicy_amendment}`, `applyNetworkPolicyAmendment{network_policy_amendment}`, `decline` ("User denied the command. The agent will continue the turn."), `cancel` ("User denied the command. The turn will also be immediately interrupted."). FileChangeApprovalDecision: `accept`, `acceptForSession`, `decline`, `cancel`. Responses are `{decision: ...}`. MCP elicitation: `{action:"decline"|"cancel", content:null}`. Permissions request: reply with `permissions` holding only the granted subset (empty = deny). Denying works mechanically, but it is not a lockdown: approval requests only appear for sandbox escalations. With a read-only sandbox, read-type commands run with no request at all, and under `never` no requests are sent.

**Spec impact proposed:** Keep the auto-deny handler as defence-in-depth only (`decline` to let the model recover, or `cancel` to abort). The main control must be removing the tools through config (see Q3).

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/v2/item.rs; https://learn.chatgpt.com/docs/app-server.md#approvals

### Q2c — Approval policy values and what each auto-runs.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** weakened

v2 AskForApproval @0.172: `untrusted`, `on-request`, `granular{sandbox_approval, rules, skill_approval, request_permissions, mcp_elicitations}` (experimental), `never`. No `on-failure`. Local `codex -a` lists only `on-request` ("The model decides when to ask the user for approval") and `never` ("Never ask for user approval Execution failures are immediately returned to the model"). Config reference: "`untrusted` is unsupported, and `on-failure` is deprecated; use `on-request` for interactive runs or `never` for non-interactive runs." Granular: `mcp_elicitations` — "When `true`, MCP elicitation prompts are allowed to surface instead of being auto-rejected." A new `approvalsReviewer` (`user`|`auto_review`) can send approvals to an AI reviewer subagent; keep it `user`.

**Spec impact proposed:** Use approvalPolicy `on-request` (so escalations reach the auto-deny handler) or `never`. Do not use `untrusted`. Set approvalsReviewer=`user` explicitly so `guardian_approval` (stable, default on) cannot auto-approve.

**Skeptic correction:** The values are correct. The wire enum still contains `untrusted`, but config docs say it is unsupported; `on-failure` is deprecated in config and absent from the v2 enum; `granular` is experimental. The rationale given for approvalsReviewer is overstated. The config reference says `approvals_reviewer` "Defaults to `user`; `auto_review` uses the reviewer subagent", so guardian_approval being on does not reroute approvals by itself. Setting it to `user` explicitly is harmless belt-and-braces. The wire enum also accepts the legacy alias `guardian_subagent`.

<details><summary>Skeptic evidence</summary>

shared.rs @0.172: AskForApproval is kebab-case with variants `untrusted` (serde rename on UnlessTrusted), `on-request`, `granular` (#[experimental("askForApproval.granular")] with sandbox_approval, rules, skill_approval, request_permissions, mcp_elicitations) and `never`. ApprovalsReviewer is `user` | `auto_review` (alias `guardian_subagent`). The config-reference quote "`untrusted` is unsupported, and `on-failure` is deprecated; use `on-request` for interactive runs or `never` for non-interactive runs." is verbatim. The granular mcp_elicitations quote is verbatim. Local `codex --help` `-a` lists only on-request and never. The config reference says approvals_reviewer "Defaults to `user`".

</details>

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/v2/shared.rs; https://learn.chatgpt.com/docs/config-file/config-reference.md; local: codex --help

### Q3a — Native tools can all be removed so only the MCP server's tools remain.

- **Verdict:** partially_correct (confidence medium) — decision-critical
- **Skeptic re-check:** weakened

From core/src/tools/spec_plan.rs @0.172:
- `add_shell_tools` returns early `if !features.enabled(Feature::ShellTool)`, so `features.shell_tool=false` removes exec_command and write_stdin. The `unified_exec` opt-out alone is "ignored" per the docs and falls back to one-shot exec.
- `view_image` is gated by `features.view_image`.
- `ApplyPatchHandler` is added whenever `model_info.apply_patch_tool_type.is_some()`. That comes from the model catalog, and no user feature flag controls it.
- MCP resource tools (list/read_mcp_resource*) are added whenever any MCP server is configured.
- The update_plan tool is added when `update_plan_enabled`.
- The hosted web search tool is controlled by `web_search` ("Use ... `"disabled"` to remove the tool"); the default is `"cached"`.
- Other switches in the config reference: `features.multi_agent` (spawn_agent etc.), `agents.enabled`, `features.image_generation`, `features.apps` (connectors), `features.plugins`, `features.memories`, `features.hooks`, `features.goals`, `features.sleep_tool`, `features.tool_suggest`, `features.browser_use`, `features.computer_use`, `features.in_app_browser`, `skills.bundled.enabled`, `skills.include_instructions`, `apps._default.enabled`.
No single switch disables all native tools.

**Spec impact proposed:** Replace the 'remove ALL native tools' claim with an explicit -c/--disable list (see recommendations). Note that apply_patch and the MCP resource helper tools stay. Add a startup self-test that checks the tool inventory (e.g. a probe turn or mcpServerStatus/list) and fails closed.

**Skeptic correction:** The main point stands: no single switch removes every native tool, and apply_patch is gated on `model_info.apply_patch_tool_type`, not on a feature flag. Three things need correcting. (1) There is a user-level lever: `model_catalog_json` ("Optional path to a JSON model catalog loaded on startup") supplies model_info. A custom catalog could, in principle, leave out apply_patch_tool_type and set shell_type to Disabled; add_shell_tools also returns early on `ConfigShellToolType::Disabled`. This is unverified in practice. (2) `features.image_generation`, `plugins`, `tool_suggest`, `sleep_tool`, `browser_use`, `computer_use` and `in_app_browser` are not documented under the user `config.toml` reference. Only some of them appear, and only in the admin `requirements.toml` section. They are still valid feature names (`codex features list`) and can be turned off with `--disable <FEATURE>`. (3) `features.unified_exec` docs say "User opt-outs are ignored", so shell_tool=false is the real off switch.

<details><summary>Skeptic evidence</summary>

In spec_plan.rs @rust-v0.172.0, add_shell_tools has `if !features.enabled(Feature::ShellTool) || matches!(context.model_info.shell_type, ConfigShellToolType::Disabled) { return; }`. add_mcp_resource_tools runs `if context.mcp.has_servers() || ...CodeModeOnly`. add_core_utility_tools has `if turn_context.config.update_plan_enabled { registry.add(PlanHandler) }` and `if context.model_info.apply_patch_tool_type.is_some() { registry.add(ApplyPatchHandler...) }`, and gates view_image on Feature::ViewImage. add_core_tool_sources returns early when `tool_policy.require_managed_sandbox` is set and the profile is not Managed. The registry also filters through `tool_policy.allows(...)`, an extension or managed policy I could not trace to a user setting. The `web_search` quote is verbatim: "default: `\"cached\"` ... or `\"disabled\"` to remove the tool". features.shell_tool reads "Enable command execution tools (stable; on by default)." features.multi_agent lists spawn_agent, send_input, resume_agent, wait_agent and close_agent.

</details>

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/core/src/tools/spec_plan.rs; https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/features/src/lib.rs; https://learn.chatgpt.com/docs/config-file/config-reference.md

### Q3b — Tightest alternative: read-only sandbox + approval policy; can host reads be restricted?

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Read access can be restricted. In app-server `sandboxPolicy` (turn/start): `{"type":"readOnly","access":{"type":"restricted","includePlatformDefaults":true,"readableRoots":[...]}}`, and workspaceWrite has `readOnlyAccess`. The default is `{ "type": "fullAccess" }`, so plain read-only can still read the whole disk. Permission profiles (beta; `permissions` field is experimental in app-server): `default_permissions` plus `[permissions.<name>.filesystem]` with values "read" | "write" | "deny" ("Use `"deny"` to deny reads for matching paths"), tokens `:minimal`, `:workspace_roots`; built-ins `:read-only`, `:workspace`, `:danger-full-access`. Admin-only: `permissions.filesystem.deny_read`. Docs: "Permission profiles do not compose with the older sandbox settings." These limits cover sandboxed commands, not MCP or app tools.

**Spec impact proposed:** As defence-in-depth behind shell_tool=false, send turn/start sandboxPolicy readOnly with access restricted to an empty scratch dir, and cwd set to an empty dedicated directory that is not a git repo.

Sources: https://learn.chatgpt.com/docs/app-server.md#sandbox-read-access-readonlyaccess; https://learn.chatgpt.com/docs/permissions.md; https://learn.chatgpt.com/docs/config-file/config-reference.md

### Q3c — Stop loading user ~/.codex/config.toml, AGENTS.md, rules, skills, plugins, other MCP servers while keeping the ChatGPT login.

- **Verdict:** new_info (confidence medium) — decision-critical
- **Skeptic re-check:** weakened

`codex app-server --help` has no `--ignore-user-config`. Only `codex exec` has it ("Do not load `$CODEX_HOME/config.toml`; auth still uses `CODEX_HOME`") and `--ignore-rules`. For app-server, the lever is `CODEX_HOME`: "Sets the root for Codex state, including config, auth, logs, sessions, skills ... If you set it, the directory must already exist." Global AGENTS.md is read from CODEX_HOME. Project AGENTS.md is found by walking from the project root to cwd. Project .codex config and MCP servers load "only for trusted projects". Auth: "`file` uses `CODEX_HOME/auth.json`"; on macOS it may be in the keyring (`cli_auth_credentials_store`: file|keyring|auto|ephemeral). The CI auth guide warns: "only one machine or serialized job stream will use a given `auth.json` copy". So copying the user's auth.json into a second CODEX_HOME that refreshes on its own is unsupported. `--strict-config` and `--print-startup-config` exist for checking.

**Spec impact proposed:** Run app-server with a dedicated CODEX_HOME (e.g. /var/lib/munshi/codex-home) that has a minimal config.toml. Log that home in once with its own login (`CODEX_HOME=... codex login --device-auth`, or `account/login/start {type:"chatgptDeviceCode"}` over RPC) and set `cli_auth_credentials_store="file"`. Do not share or copy ~/.codex/auth.json. Check `instructionSources == []` at thread start.

**Skeptic correction:** Mostly correct: app-server has no --ignore-user-config, so CODEX_HOME is the lever. The claim that copying auth.json is "unsupported" is overstated. The auth docs explicitly document "Fallback: Authenticate locally and copy your auth cache" for headless machines. What the CI guide restricts is concurrent use: "only one machine or serialized job stream will use a given `auth.json` copy". So a copy is a documented fallback, but the original and the copy must not both stay in active use and refresh independently. Also, the 'quote' "`file` uses `CODEX_HOME/auth.json`" is a paraphrase. The verbatim text is "`file` stores credentials in `auth.json` under `CODEX_HOME` (defaults to `~/.codex`)."

<details><summary>Skeptic evidence</summary>

Local `codex exec --help` says "--ignore-user-config  Do not load `$CODEX_HOME/config.toml`; auth still uses `CODEX_HOME`". `codex app-server --help` has no such flag. environment-variables.md lists CODEX_HOME for "CLI, IDE extension, app-server, installers": "Sets the root for Codex state, including config, auth, logs, sessions, skills, and standalone package metadata. If you set it, the directory must already exist." agents-md.md describes the global scope from the Codex home and the project scope walking from the project root down to cwd. mcp.md: project `.codex/config.toml` is "(trusted projects only)". The app-server thread response includes `instructionSources`. InitializeResponse @0.172 returns `codexHome`, which is useful for checking the dedicated home.

</details>

Sources: local: codex app-server --help; local: codex exec --help; https://learn.chatgpt.com/docs/config-file/environment-variables.md; https://learn.chatgpt.com/docs/agent-configuration/agents-md.md; https://learn.chatgpt.com/docs/auth/ci-cd-auth.md; https://learn.chatgpt.com/docs/auth.md

### Q4a — MCP streamable-HTTP config schema and defaults.

- **Verdict:** confirmed (confidence high)

`[mcp_servers.<id>]`: `url` ("Endpoint for an MCP streamable HTTP server"), `bearer_token_env_var` ("Environment variable name for a bearer token to send in `Authorization`"), `http_headers` (static map), `env_http_headers`, `http_headers_helper`, `auth` (`oauth` default | `chatgpt`), `enabled`, `required`, `startup_readiness` (`connection` default | `catalog`), `startup_timeout_sec` ("Default: `10`"), `tool_timeout_sec` ("Default: `60`"), `enabled_tools`, `disabled_tools` (applied after enabled_tools), `supports_parallel_tool_calls` (default false), `default_tools_approval_mode`, `tools.<tool>.approval_mode`, `tools.<tool>.output_token_limit`, `environment_id` (default `local`). Top-level `mcp_optional_startup_grace_ms` defaults to 1000. Docs: "If no credential source resolves, Codex can connect to the server without authentication."

**Spec impact proposed:** Set required=true, so a dead daemon MCP endpoint fails thread/start instead of silently giving a tool-less agent. Put the bearer token in an env var named by bearer_token_env_var, not on the argv.

Sources: https://learn.chatgpt.com/docs/extend/mcp.md; https://learn.chatgpt.com/docs/config-file/config-reference.md

### Q4b — Passing MCP config per process with -c.

- **Verdict:** confirmed (confidence medium)

app-server help: "-c, --config <key=value> Override a configuration value ... Use a dotted path (`foo.bar.baz`) to override nested values. The `value` portion is parsed as TOML." Example: `-c model="o3"`. So `-c 'mcp_servers.munshi.url="http://127.0.0.1:PORT/mcp"' -c 'mcp_servers.munshi.bearer_token_env_var="MUNSHI_MCP_TOKEN"' -c 'mcp_servers.munshi.required=true'` follows the documented syntax. `thread/start.config` (map<string,JSON>) also gives per-thread overrides. The SIWC doc shows the same multi `-c` pattern for app-server. Not tested end-to-end here.

**Spec impact proposed:** none (approach valid). Prefer a generated config.toml in the dedicated CODEX_HOME to keep argv short and readable.

Sources: local: codex app-server --help; https://developers.openai.com/siwc/token-sharing-open-source/codex-app-server.md

### Q4c — How MCP tool names appear to the model.

- **Verdict:** new_info (confidence medium)

codex-mcp/src/mcp/mod.rs @0.172: `MCP_TOOL_NAME_PREFIX="mcp"`, `MCP_TOOL_NAME_DELIMITER="__"` → `mcp__<server>__` prefix, sanitized to `^[a-zA-Z0-9_]` (other characters become `_`). The config struct has `prefix_mcp_tool_names` ("Whether model-visible MCP tool namespaces should keep the legacy `mcp__` prefix") and `non_prefixed_mcp_tool_servers`, so the model-visible form may be a namespace rather than a flat name. The app-server `mcpToolCall` item always reports `server` and `tool` separately.

**Spec impact proposed:** Don't hard-code model-visible names in prompts. Key tool routing and audit on item.server + item.tool. Keep server and tool names to [a-z0-9_].

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/codex-mcp/src/mcp/mod.rs

### Q4d — Do MCP tool calls require approval and how to pre-approve.

- **Verdict:** new_info (confidence medium) — decision-critical
- **Skeptic re-check:** weakened

AppToolApproval enum @0.172: `auto` (default), `prompt`, `writes`, `approve`. Docs: "The `writes` mode prompts for tools that aren't marked read-only." `mcp_permission_prompt_is_auto_approved`: returns true if `tool_approval_mode == Approve`. Otherwise, if `approval_policy != Never` it returns false (the prompt is shown). Under `Never` it auto-approves only for a Disabled/External profile or a managed profile with full disk write access. Docs: "Destructive app/MCP tool calls always require approval when the tool advertises a destructive annotation". MCP approvals go through elicitation (`mcpServer/elicitation/request`). Granular `mcp_elicitations=false` auto-rejects them.

**Spec impact proposed:** Set `mcp_servers.munshi.default_tools_approval_mode="approve"` and enforce the daemon's own approval and policy server-side. Otherwise, with read-only sandbox plus never/on-request, munshi's own tool calls may prompt or be auto-rejected. Also handle mcpServer/elicitation/request as a fallback.

**Skeptic correction:** The enum and the `approve` recommendation are correct, but the mechanism needs refining, based on mcp_tool_call.rs @0.172. (1) Under the default `auto` mode, an MCP tool needs approval unless it advertises readOnlyHint=true. Missing destructiveHint and openWorldHint both default to true. So unannotated munshi tools WILL require approval. (2) When approval is required and approval_policy is `never`, the call is denied with "MCP tool call requires approval, but approval policy is never". (3) The approval prompt goes through `mcpServer/elicitation/request` when the `tool_call_mcp_elicitation` feature is on (stable, default true locally). Otherwise it falls back to request_user_input (docs: `tool/requestUserInput`). (4) `approve` short-circuits before the annotation check, unless strict auto-review is on. That contradicts the docs' "always require approval" for destructive annotations. Alternatives to `approve`: annotate munshi tools readOnlyHint=true, or destructiveHint=false plus openWorldHint=false.

<details><summary>Skeptic evidence</summary>

mcp_types.rs: `enum AppToolApproval { #[default] Auto, Prompt, Writes, Approve }`. codex-mcp mod.rs: `mcp_permission_prompt_is_auto_approved` returns true for Approve, returns false if the policy is not Never, and otherwise checks Disabled/External or full-disk-write. mcp_tool_call.rs `requires_mcp_tool_approval` contains `destructive_hint.unwrap_or(true) || open_world_hint.unwrap_or(true)` and returns false on read_only_hint. `request_mcp_tool_user_approval` denies under Never. The `if tool_call_mcp_elicitation_enabled { ... request_mcp_server_elicitation ... } else { ... request_user_input ... }` branch selects the prompt path. Docs (mcp.md): "Supported values are `auto`, `prompt`, `writes`, and `approve`. The `writes` mode prompts for tools that aren't marked read-only." The security doc's full sentence ends with "(unless the tool advertises a read annotation, which takes priority)", which the finding truncated.

</details>

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/config/src/mcp_types.rs; https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/codex-mcp/src/mcp/mod.rs; https://learn.chatgpt.com/docs/extend/mcp.md; https://learn.chatgpt.com/docs/agent-approvals-security.md

### Q4e — Alternative to an HTTP MCP server: client-executed dynamic tools.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

`thread/start.dynamicTools` is experimental (needs `experimentalApi`). Specs: `DynamicToolFunctionSpec{name, description, inputSchema, deferLoading}` or namespace specs. The server sends request `item/tool/call` with `{threadId, turnId, callId, namespace?, tool, arguments}`. The client replies `{contentItems:[{type:"inputText",text}|{type:"inputImage",imageUrl}|...], success}`. Items show up as `dynamicToolCall`. Docs: "Codex persists these dynamic tools in the thread rollout metadata and restores them on `thread/resume`". Names must follow Responses API naming and "Avoid reserved namespace names used by built-in Codex tools."

**Spec impact proposed:** Assess dynamicTools as a replacement for the loopback MCP server, which has a bearer-token and port attack surface. Tradeoff: it is an experimental API. Keep MCP as the fallback.

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/v2/thread.rs; https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/v2/item.rs; https://learn.chatgpt.com/docs/app-server.md#dynamic-tool-calls-experimental

### Q5a — Rate-limit exhaustion signalling over app-server.

- **Verdict:** new_info (confidence high)

Notification `account/rateLimits/updated` and request `account/rateLimits/read` → `{rateLimits, rateLimitsByLimitId, rateLimitResetCredits}`. RateLimitSnapshot @0.172: `limitId, limitName, normalModelSlug, primary, secondary, credits{hasCredits,startedAtMs}, individualLimit, spendControlReached, planType, rateLimitReachedType`. RateLimitWindow: `usedPercent` (int), `windowDurationMins`, `resetsAt` ("Unix timestamp (seconds)"). rateLimitReachedType (snake_case): `rate_limit_reached`, `workspace_owner_credits_depleted`, `workspace_member_credits_depleted`, `workspace_owner_usage_limit_reached`, `workspace_member_usage_limit_reached`. A turn that hits the limit fails with codexErrorInfo `usageLimitExceeded` (or `rateLimitExceeded`). Also: `account/rateLimitResetCredit/consume`, `account/usage/read`. Pricing docs: Plus/Business have five-hour windows; "Pro plans currently have no five-hour limit"; "Weekly limits may also apply."

**Spec impact proposed:** Scheduler: subscribe to account/rateLimits/updated and pause scheduled jobs when usedPercent ≥ threshold or rateLimitReachedType != null, until min(resetsAt). On usageLimitExceeded, mark the provider exhausted, not failed.

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/v2/account.rs; https://learn.chatgpt.com/docs/app-server.md#6-rate-limits-chatgpt; https://learn.chatgpt.com/docs/pricing.md

### Q5b — Rate-limit signalling via `codex exec --json`.

- **Verdict:** new_info (confidence high)

exec_events.rs @0.172: `ThreadErrorEvent { message: String }` is the only payload of `error` and `turn.failed.error`. There is no structured code or reset time. Detecting the limit in exec mode means matching the message text (fragile).

**Spec impact proposed:** Fallback exec provider: treat any turn.failed/error as an opaque failure. Get limit state from app-server (account/rateLimits/read) before scheduling exec runs.

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/exec/src/exec_events.rs

### Q6 — `codex exec --json` event schema.

- **Verdict:** confirmed (confidence high)

exec_events.rs @0.172 ThreadEvent (tag `type`): `thread.started{thread_id}`, `turn.started{}`, `turn.completed{usage}`, `turn.failed{error{message}}`, `item.started{item}`, `item.updated{item}`, `item.completed{item}`, `error{message}`. Usage (snake_case): `input_tokens, cached_input_tokens, cache_write_input_tokens, output_tokens, reasoning_output_tokens`. Item = `{id, type, ...}` with type in `agent_message{text}`, `reasoning{text}`, `command_execution{command, aggregated_output, exit_code, status: in_progress|completed|failed|declined}`, `file_change{changes[{path,kind:add|delete|update}], status}`, `mcp_tool_call{server, tool, arguments, result{content, structured_content, _meta}, error{message}, status}`, `collab_tool_call`, `web_search{id,query,action,results?}`, `todo_list{items[{text,completed}]}`, `error{message}`. Docs sample matches. Flags: `--ephemeral`, `--ignore-user-config`, `--ignore-rules`, `--output-schema`, `-o/--output-last-message`, `resume --last|<SESSION_ID>`.

**Spec impact proposed:** Note exec uses snake_case and app-server uses camelCase. Add item.updated and turn.failed. exec has no dynamic tools, so the fallback must use the MCP server.

Sources: https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/exec/src/exec_events.rs; https://learn.chatgpt.com/docs/non-interactive-mode.md

### Q7 — Stability: what experimental means; version pinning/negotiation; per-release schema.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

The `codex app-server` help is tagged "[experimental]". Docs: "The app-server command is experimental and isn't supported for production workloads." WebSocket transport is "experimental and unsupported". Inside the protocol, methods and fields marked `#[experimental(...)]` are rejected unless `capabilities.experimentalApi=true`. There is no protocol-version field in InitializeParams or InitializeResponse; the only version signals are clientInfo.version and the server's `userAgent`. Docs: "Each output is specific to the Codex version you ran, so the generated artifacts match that version exactly" (`generate-ts --out`, `generate-json-schema --out [--experimental]`). Churn is real: `thread/rollback` was removed, the `codex mcp-server` command was removed, `untrusted` and `on-failure` were retired, and 0.174 alphas were shipping daily (Nov 24–27 2026).

**Spec impact proposed:** Pin the exact codex-cli version and refuse to start if `codex --version` differs. Generate the JSON Schema for that pin in CI and diff it on upgrade. Parse responses tolerantly (ignore unknown fields and variants). Use the stable surface only, unless dynamicTools/permissions are adopted on purpose.

Sources: local: codex app-server --help; https://learn.chatgpt.com/docs/mcp-server.md; https://learn.chatgpt.com/docs/app-server.md#message-schema; https://raw.githubusercontent.com/openai/codex/rust-v0.172.0/codex-rs/app-server-protocol/src/protocol/v1.rs; https://github.com/openai/codex/releases.atom

### Q8a — Policy: may a self-built harness drive Codex app-server with ChatGPT-plan auth?

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

App-server docs (Auth endpoints): "If you’ve built a local or open-source application using Codex app-server authentication, you can continue using it, though we recommend migrating to Sign in with ChatGPT so users have greater control over and visibility into their usage. ... App-server authentication has never been permitted for commercial or hosted services. We launched Sign in with ChatGPT to support these use cases". SIWC overview: "These docs explain ChatGPT plan usage for open-source and locally hosted apps. If you’re interested in offering it in a paid or remotely hosted app, complete the interest form". The SIWC Codex app-server page shows app-server run with `-c model_provider="openai_chatgpt_plan" ... env_key="ACCESS_TOKEN"` and says "No separate Codex sign-in is required." The app-server page also says: "If you are automating jobs or running Codex in CI, use the Codex SDK instead."

**Spec impact proposed:** Policy section: the daemon is personal, local and non-commercial, so Codex app-server auth is tolerated ("can continue using it"), with SIWC token-sharing as the recommended path. Forbid offering munshi as a hosted or multi-user service on this auth. Add a design option for SIWC (own OAuth client, ext_agent_host_id, ACCESS_TOKEN env, restart plus thread/resume on token renewal).

Sources: https://learn.chatgpt.com/docs/app-server.md#auth-endpoints; https://developers.openai.com/siwc/token-sharing-open-source.md; https://developers.openai.com/siwc/token-sharing-open-source/codex-app-server.md; https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations.md

### Q8b — Policy: unattended scheduled runs, headless login, copying auth.json.

- **Verdict:** new_info (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

Non-interactive docs: "API keys are the right default for automation"; ChatGPT-managed auth in CI is "advanced", for "trusted private infrastructure": "Do not use this workflow for public or open-source repositories." The CI guide's conditions include "only one machine or serialized job stream will use a given `auth.json` copy", and "the supported CI/CD strategy is not 'call the refresh API yourself.' It is 'run Codex and persist the updated `auth.json`.'" Auth docs (headless): "prefer device code authentication (beta)" (`codex login --device-auth`; must be enabled in ChatGPT security settings); fallback "Authenticate locally and copy your auth cache". OpenAI Terms of Use say users may not "Automatically or programmatically extract data or Output". That is a general clause; I found no Codex-specific statement on unattended scheduled personal runs. SIWC preview: "Host-specific usage attribution and revocation of ChatGPT plan access for transferred sessions are not yet available."

**Spec impact proposed:** Login with device-auth into the dedicated CODEX_HOME. Keep exactly one consumer per auth.json (one app-server process, or serialised use), and never run in parallel with the user's interactive Codex on the same file. Record in the spec that unattended scheduled use on plan auth is not explicitly endorsed or forbidden. Offer an API-key provider as the sanctioned automation fallback.

Sources: https://learn.chatgpt.com/docs/non-interactive-mode.md; https://learn.chatgpt.com/docs/auth/ci-cd-auth.md; https://learn.chatgpt.com/docs/auth.md; https://openai.com/policies/terms-of-use/; https://developers.openai.com/siwc/token-sharing-open-source/self-hosted-vms.md

## Recommendations from this track

- Lockdown recipe to verify at startup (all keys from the config reference or 0.172 source): `-c features.shell_tool=false -c web_search="disabled" -c features.view_image=false -c features.image_generation=false -c features.apps=false -c features.plugins=false -c features.multi_agent=false -c agents.enabled=false -c features.memories=false -c features.hooks=false -c features.goals=false -c features.sleep_tool=false -c features.tool_suggest=false -c features.browser_use=false -c features.computer_use=false -c features.in_app_browser=false -c skills.bundled.enabled=false -c skills.include_instructions=false -c history.persistence="none" -c approvals_reviewer="user" -c features.guardian_approval=false`, plus `--strict-config`. Check the result with `--print-startup-config`.
- Defence-in-depth for what can't be removed (apply_patch, MCP resource helpers): turn/start sandboxPolicy `{type:"readOnly",access:{type:"restricted",includePlatformDefaults:false?,readableRoots:[<empty scratch dir>]}}` (exact behaviour with includePlatformDefaults=false needs testing), cwd set to an empty non-git directory, approvalPolicy `on-request`, and auto-`decline` on item/fileChange/requestApproval and item/commandExecution/requestApproval.
- Use a dedicated CODEX_HOME owned by the daemon, with its own device-auth login and `cli_auth_credentials_store="file"`. Don't reuse or copy the operator's ~/.codex/auth.json while their interactive Codex is also refreshing it.
- Set `default_tools_approval_mode="approve"` and `required=true` on the munshi MCP server, and pass the bearer token through `bearer_token_env_var`. Or prototype experimental `dynamicTools` + `item/tool/call` to drop the HTTP MCP server entirely.
- Pin codex-cli to an exact version. On every upgrade, regenerate `codex app-server generate-json-schema --out <dir>` (run it in CI, not by this agent) and diff it. Treat the app-server as unsupported-for-production per OpenAI's own docs, and keep `codex exec --json` and an API-key provider as fallbacks.
- Fix the spec's usage parser to the nested `tokenUsage.{total,last}` shape. Add `cacheWriteInputTokens`, `totalTokens` and `modelContextWindow`, and handle `error.willRetry`.
- Track SIWC token-sharing (open-source/local apps) as the forward-compatible auth path. Note its preview limits: no hosted MCP/connectors, image generation, or tool_search via that route, and the `subscription_sharing_usage_limit_exceeded` (429) error.

## Open questions left by this track

- Is there a supported way to suppress `apply_patch` without a custom `model_catalog_json`? At 0.172 it is gated only by model_info.apply_patch_tool_type. Not verified whether a catalog override is honoured for the default OpenAI provider.
- Does `thread/start.environments: []` (experimental; "Empty disables environment access") actually remove shell, apply_patch and view_image from the tool list? In add_shell_tools @0.172 the environment count only changes the include_environment_id flag, so the runtime effect is unverified.
- What does `features.shell_tool=false` do to `thread/shellCommand` and `command/exec`? These are client-initiated RPCs, not model tools, so they should be unaffected, but this was not tested.
- Are user-level skills under paths outside CODEX_HOME (e.g. ~/.agents/skills) still discovered with a dedicated CODEX_HOME? Not confirmed from docs.
- With approvalPolicy `never` and a restricted read-only sandbox, are MCP tool calls in the default `auto` mode auto-rejected or run? The source shows they are not auto-approved; the exact rejection path was not traced.
- Which codex-cli release is the current stable (0.173.x)? The GitHub API was rate-limited; the atom feed showed only alphas up to 0.174.0-alpha.9. The live docs may describe a newer build than 0.172 (e.g. the docs say `untrusted` is unsupported, but the 0.172 protocol enum still has it).
- There is no explicit OpenAI statement on unattended scheduled personal runs on ChatGPT-plan auth through a self-built app-server client. Only the 'local/open-source can continue; never commercial/hosted' text and the general Terms clause were found.

## Gaps the skeptic found

- Q5 (rate limits) was not covered by any finding. Over app-server, plan-limit state arrives as the notification `account/rateLimits/updated` and the request `account/rateLimits/read`. The response contains `rateLimits` {limitId, limitName, primary/secondary {usedPercent, windowDurationMins, resetsAt (Unix seconds)}, rateLimitReachedType}, plus `rateLimitsByLimitId` and `rateLimitResetCredits`. A turn that fails on a limit ends with turn.status `failed` and `error.codexErrorInfo` = `usageLimitExceeded`. The `error` notification has `willRetry`. Other codexErrorInfo values are contextWindowExceeded, badRequest, unauthorized, sandboxError and {httpConnectionFailed:{httpStatusCode}}. Source: https://learn.chatgpt.com/docs/app-server.md
- Q6 (codex exec --json) was not covered. Docs: "Event types include `thread.started`, `turn.started`, `turn.completed`, `turn.failed`, `item.*`, and `error`." The usage example is `{"type":"turn.completed","usage":{"input_tokens":...,"cached_input_tokens":...,"output_tokens":...,"reasoning_output_tokens":...}}`. Field names are snake_case and flat, unlike app-server's camelCase nested total/last. Source: https://learn.chatgpt.com/docs/non-interactive-mode.md
- The draft spec's `turn/completed` handling must read `turn.status` values `completed` | `interrupted` | `failed`; failures carry `{ error: { message, codexErrorInfo?, additionalDetails? } }`. During graceful shutdown the server rejects new work with JSON-RPC error -32600 and data.reason `serverShuttingDown`.
- Under the default MCP approval mode `auto`, unannotated MCP tools require approval, because destructiveHint and openWorldHint default to true. With approval_policy `never` such calls are denied outright. So the daemon MUST either set `default_tools_approval_mode="approve"` on its server or annotate its tools readOnlyHint=true or destructiveHint=false plus openWorldHint=false. Otherwise its own tools will be blocked (mcp_tool_call.rs @0.172).
- `model_catalog_json` (user config, path to a JSON model catalog) is a possible lever for removing apply_patch and the shell, through apply_patch_tool_type and shell_type=Disabled, which spec_plan.rs gates on. It is unverified whether a user catalog can override these for ChatGPT-plan models.
- InitializeCapabilities @0.172 includes `optOutNotificationMethods` (suppress e.g. item/agentMessage/delta), `requiredHumanApproval` (experimental 'humanCommand' approvals) and `requestAttestation` (`attestation/generate` server requests). InitializeResponse returns `codexHome`, `platformFamily` and `platformOs`. The daemon can check `codexHome` to confirm it is using the dedicated CODEX_HOME.
- The docs name the user-input request inconsistently: `tool/requestUserInput` in the method list and app-tool approvals section, `item/tool/requestUserInput` in the serverRequest/resolved section. The codec should confirm the exact name from `generate-json-schema` for the pinned version.
- Dynamic tools (Q4e) do not go through the MCP approval path (AppToolApproval/annotations), so they avoid the auto-mode approval problem, but they are experimental.
- The finding set did not check the SIWC alternative's bearer path: with `model_provider=openai_chatgpt_plan` and `requires_openai_auth=false`, app-server sends `Authorization: Bearer <access_token>` to `https://api.openai.com/v1/responses`. This takes CODEX_HOME/auth.json out of the auth path entirely, but the app must restart app-server on token renewal.
