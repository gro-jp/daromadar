# Research track: Antigravity CLI (agy) as a supervised subprocess

Read-only fact-check of the Gemini-drafted specs, run on 2026-11-29 against primary sources.
Each decision-critical finding was then re-checked by an independent skeptic agent;
its verdict and any correction are shown under the finding. Findings are research notes,
not decisions: the decisions are in the specs.

## Summary

Official docs are NOT thin: antigravity.google publishes per-page markdown (append .md), an llms.txt index, a settings JSON schema, and a 100-release CLI changelog. All quotes below were read live on 2026-11-29. No sessions were started, no login, no prompts; only `agy --help`-style commands were run locally.

Headline: the draft's "ToS guardrail" is built on a distinction Google does not state. The primary texts draw a different line: official unmodified agy used directly (terminal, ACP code editors, own scripts/CI) versus "Wrapping `agy` inside third-party coding agents or applications", which the FAQ says "is not supported under consumer plans". The Terms call third-party access "a breach of this Agreement" and "grounds for suspension or termination". Nothing in the docs says "human-directed ACP is fine"; nothing singles out unattended loops. A daemon that spawns `agy acp` and injects its own MCP server sits on the contested side whether or not a human initiated the run. Forum answers conflict (one staff-flagged post says a local coordinator is permitted; later non-staff "Regular" replies say outer harnesses are not).

| Area | Draft | Verdict |
|---|---|---|
| Succeeded Gemini CLI "June 2026" | partly | Announced/available May 19, 2026; Gemini CLI stopped serving consumer plans June 18, 2026 |
| `agy acp` exists, ACP v1 stdio | yes | Confirmed, but only since v1.5.0 (Nov 4, 2026) with fixes in nearly every release since |
| One MCP server in session/new | yes, with a catch | HTTP servers need `--process-per-session` |
| Token usage over ACP | unclear | Spec v1 has no token usage in PromptResponse; only context-window `usage_update`. Full token usage is documented for `-p --output-format json|stream-json` |
| Lockdown via settings keys | no such key | No setting removes built-in tools; use permission deny rules, `toolPermission: "strict"`, PreToolUse hooks, or a custom agent `tools` list |
| Default mode | not in draft | Since v1.5.7 default is `auto` (auto-approves workspace edits and sandboxed commands), headless included |
| ToS guardrail wording | invented in part | See Q7 findings |

Not verified (needs a live probe by the operator): the exact `initialize` response of `agy acp` (loadSession, mcpCapabilities, promptCapabilities, `_meta`), the shape in which ACP reports per-turn token usage, ACP error codes for quota, and what `--include-default-customizations=false` removes.

Outside this track: the relayed request also asked to install pdftoppm and noted "qurb" as a name for the vector DB library. This step is read-only, so nothing was installed and the name was not checked.

## Findings

### Q1a — Antigravity CLI "succeeded Gemini CLI in June 2026".

- **Verdict:** partially_correct (confidence high)

Google Developers Blog post "An important update: Transitioning Gemini CLI to Antigravity CLI" is dated "MAY 19, 2026" (authors: a Group Product Manager and a Principal Engineer). It announces "a brand-new terminal experience: Antigravity CLI", available from that date, with no "1:1 feature parity right out of the gate". June 18, 2026 is the cutoff, not the launch: Gemini CLI and Gemini Code Assist IDE extensions "will stop serving requests for Google AI Pro and Ultra" and free individual use ends. "Gemini CLI will remain accessible via paid Gemini and Gemini Enterprise Agent Platform API keys." The official CLI changelog lists v1.0.0 "Initial release of Antigravity CLI" under the date "January 1, 2026", but v1.0.0 through v1.0.3 all carry that same date and v1.0.4 is "June 1, 2026", so the January date looks like a placeholder. Migration doc: "Antigravity CLI preserves backward compatibility with the core developer-experience constructs popularized by Gemini CLI" (GEMINI.md, AGENTS.md, ~/.gemini paths, `agy plugin import gemini`).

**Spec impact proposed:** Reword to: "Antigravity CLI (agy) was announced and released on 2026-05-19 as the replacement for Gemini CLI; Gemini CLI stopped serving Google AI Pro/Ultra and free individual accounts on 2026-06-18 and remains usable only with paid API keys."

Sources: https://developers.googleblog.com/en/an-important-update-transitioning-gemini-cli-to-antigravity-cli/; https://antigravity.google/docs/changelog.md; https://antigravity.google/docs/cli/gcli-migration.md

### Q1b — Which plans or subscriptions include Antigravity CLI.

- **Verdict:** new_info (confidence high)

Plans page: "All plans receive the following baseline features: ... Access to all product features, such as scheduled tasks and the CLI". Free and Google AI Plus: "A meaningful quota, refreshed weekly". Paid Google AI Pro: "A high, generous quota, refreshed every five hours until the weekly limit is reached". Google AI Ultra: "The highest, most generous quota, refreshed every five hours" plus "The highest weekly rate limits". "Google Workspace plans don't include Antigravity plans or higher rate limits"; a Workspace account gets "a limited starter quota". Not supported: "Bring-your-own-key (BYOK) or bring-your-own-endpoint for additional rate limits". Overages use purchased AI credits, controlled by the `useG1Credits` setting (default `false`). Quota is work-based: "the rate limits correlate with the amount of work done by the agent" and "Usage limits for this service are subject to modification."

**Spec impact proposed:** State that the CLI is on every plan including free; quota is a shared 5-hour plus weekly budget on Pro/Ultra and weekly on free. Keep `useG1Credits` false so the daemon never spends paid credits silently.

Sources: https://antigravity.google/docs/plans.md; https://antigravity.google/docs/faq.md; https://antigravity.google/docs/cli/credits.md

### Q1c — How auth works and where credentials are stored.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Install doc: the CLI "attempts to access your operating system's native secure keyring (such as Apple Keychain, Linux Secret Service/dbus, or Windows Credential Manager)". Troubleshooting names the macOS Keychain item `Antigravity CLI`. Settings live in `~/.gemini/antigravity-cli/settings.json`, written "readable only by your user (`0600`)". Headless: "Headless mode uses your cached credentials... a run that isn't already authenticated exits with an `authentication required` error instead of hanging." ACP: "requests fail with the error `Authentication required` (code `-32000`)"; method IDs are `oauth-personal`, `oauth-business`, `gemini-api-key`, `agent-platform`, `terminal-login`. API key needs both `"modelProvider": "gemini"` and `GEMINI_API_KEY`: "Only setting a `GEMINI_API_KEY` environment variable on its own has no effect." ADC uses `AGY_ADC_AUTH=true`. A locked keychain yields `Error: failed to retrieve token: secret keyring is locked`, which matters for a daemon started outside a login session.

**Spec impact proposed:** Spec the credential as OS-keyring held by agy, never read by the daemon. Add a failure mode for locked keychain under launchd. Document the API-key path (`modelProvider: gemini` + `GEMINI_API_KEY`) as the alternative auth that avoids the consumer-plan policy question.

Sources: https://antigravity.google/docs/install.md; https://antigravity.google/docs/cli/troubleshooting.md; https://antigravity.google/docs/ide/extensions/acp.md; https://antigravity.google/docs/cli/headless.md

### Q2a — `agy acp` speaks ACP (JSON-RPC 2.0 over stdio); protocol version and advertised capabilities.

- **Verdict:** partially_correct (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

Confirmed: "The server speaks ACP protocol version 1 over `stdio` and identifies itself as `Antigravity ACP Server`." Sessions: "The server supports loading, resuming, listing, and closing sessions... Resuming a session reopens the conversation without replaying its history." Prompts accept "Images and embedded resources". Maturity caveat: `agy acp` first shipped in v1.5.0 on "November 4, 2026", and v1.5.1 through v1.5.16 each list ACP fixes (hung turns, updates arriving after the prompt reply, wrong cwd, `-32603` returned instead of `-32002` for unknown sessions, 60-second stalls on subagent permission). The exact `initialize` result (loadSession, promptCapabilities, mcpCapabilities.http/sse, sessionCapabilities, `_meta`) is not published in the docs. I did not run a handshake because it would start the server and write logs. A forum poster states the server announces `antigravity.systemPrompt.append` in capability `_meta`; that is unverified.

**Spec impact proposed:** Pin a minimum agy version (at least 1.5.16) and have the daemon read capabilities from the live `initialize` response instead of hardcoding them. Mark the ACP provider as experimental; the server is under four weeks old.

Sources: https://antigravity.google/docs/ide/extensions/acp.md; https://antigravity.google/docs/changelog.md; https://agentclientprotocol.com/protocol/v1/initialization.md; https://discuss.ai.google.dev/t/202970

### Q2b — The daemon passes one MCP server in session/new; exact mcpServers entry shapes.

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

ACP v1 shapes. Stdio: `{"name":"filesystem","command":"/path/to/mcp-server","args":["--stdio"],"env":[{"name":"API_KEY","value":"secret123"}]}` (env is an array of name/value, command is an absolute path). HTTP: `{"type":"http","name":"api-server","url":"https://api.example.com/mcp","headers":[{"name":"Authorization","value":"Bearer token123"}]}` (headers also an array). "All Agents MUST support the stdio transport"; HTTP only when `mcpCapabilities.http` is true. agy-specific catch from the flag table: `--process-per-session` — "Serve each session from an isolated worker process. Required for HTTP MCP servers that your editor configures." agy's own config rejects legacy SSE: "The legacy HTTP+SSE transport and the `httpUrl` field aren't supported." Changelog fix: "prompts no longer fail when the ACP client passes an MCP server whose name contains spaces or other special characters".

**Spec impact proposed:** If the daemon's MCP server is HTTP, spawn `agy acp --process-per-session`; otherwise pass a stdio server. Use a simple ASCII server name. Never use the SSE variant.

Sources: https://agentclientprotocol.com/protocol/v1/session-setup.md; https://antigravity.google/docs/ide/extensions/acp.md; https://antigravity.google/docs/mcp.md; https://antigravity.google/docs/changelog.md

### Q2c — Is token usage exposed over ACP (prompt response or usage update)?

- **Verdict:** partially_correct (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

ACP v1 schema: `PromptResponse` has only `stopReason` (plus `_meta`). The stable `usage_update` carries context size, not token accounting: `used` ("Tokens currently in context"), `size` ("Total context window size in tokens"), optional `cost` {amount, currency}. Per-turn token usage is still a Draft RFD: "ACP does not currently define a stable token usage shape for completed prompt turns" and "This shape is not ready for Preview." agy side: v1.5.8 "Added context window usage updates to `agy acp` sessions... the value is sent when a session starts or is reloaded, after each model call, and after a model or thinking level change." v1.5.15 says an ACP turn "reports the combined token usage", but no doc gives the field or shape. Headless is fully documented: `usage` with `input_tokens`, `output_tokens`, `thinking_tokens`, `cache_read_tokens`, `total_tokens` in both `json` and `stream-json`.

**Spec impact proposed:** Do not promise per-turn token accounting on the ACP path. Spec it as: context-window `usage_update` guaranteed; token breakdown best-effort from whatever the probe shows; exact token accounting only on the `-p --output-format stream-json` path.

Sources: https://agentclientprotocol.com/protocol/v1/schema.md; https://agentclientprotocol.com/protocol/v1/prompt-turn.md; https://agentclientprotocol.com/rfds/end-turn-token-usage.md; https://antigravity.google/docs/changelog.md; https://antigravity.google/docs/cli/headless.md

### Q2d — session/prompt, session/update variants, request_permission, cancel, load, modes as implemented by agy.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

ACP v1 update discriminators: `user_message_chunk`, `agent_message_chunk`, `agent_thought_chunk`, `tool_call`, `tool_call_update`, `plan`, `available_commands_update`, `current_mode_update`, `config_option_update`, `session_info_update`, `usage_update`, plus capability-gated `notice`, `compaction_update`, `subagent_update`. Permission option kinds: `allow_once`, `allow_always`, `reject_once`, `reject_always`; reply with outcome `selected` + `optionId`, or `cancelled`. On `session/cancel` the client "MUST respond to all pending `session/request_permission` requests with the `cancelled` outcome" and the agent returns stop reason `cancelled`. agy specifics: modes `default`, `accept-edits`, `plan` (v1.5.0) and `auto` (v1.5.4); two config options, Model and Thinking level (`Low`, `Medium`, `High`, `Extra`, `Max`); "Sending a prompt while a turn runs steers that turn instead of starting a new one"; questions use ACP elicitation forms; a turn "stays open across background wake-ups" until background tasks finish; unknown session ID now returns `-32002`.

**Spec impact proposed:** The daemon must never send a second session/prompt on a session with a running turn (it steers instead of queueing). Handle `auto` appearing as a mode, tolerate unknown update variants, and expect a prompt to stay open while agy background tasks run.

Sources: https://agentclientprotocol.com/protocol/v1/schema.md; https://agentclientprotocol.com/protocol/v1/prompt-turn.md; https://antigravity.google/docs/ide/extensions/acp.md; https://antigravity.google/docs/changelog.md

### Q3 — Print-mode stream-json schema: events, result and usage fields, conversation id, error signals.

- **Verdict:** confirmed (confidence high)

Three events keyed by `event`: `init` (once; `conversation_id`, `init.cwd`, `init.tools`, `init.permission_mode`, optional `model`, `agent`, `json_schema`), `step_update` (`conversation_id`, `step_index`, `state` `ACTIVE`|`DONE`, `step_type` such as `user_input`, `agent_response`, `tool`, `checkpoint`, plus `tool_name`, `text_delta`, `duration_seconds`, `usage`, `tool_info`, `subagent_info`), and `result` ("same shape as `json`"): `conversation_id`, `status`, `response`, `error`, `duration_seconds`, `num_turns`, `structured_output`, `json_schema`, `usage`. Status values: `SUCCESS`, `ERROR`, `CANCELED`, `INTERRUPTED`, `INVALID`, `WAITING`, `RUNNING`. Changelog adds `finished_reason` (`print_timeout`, `interrupted`, `error`) and exit code `3` on `--print-timeout`. With `--input-format stream-json`, input is `{"event":"user","message":{"content":"..."}}`; `text` is the only block type; `usage`, `num_turns`, `duration_seconds` are "Cumulative over the session". Exit codes 1 and 2 on malformed or unsupported input.

**Spec impact proposed:** Copy this schema into the spec verbatim. Compute per-turn usage as the delta between consecutive `result.usage` values in streaming-input mode. Treat any `result.status` other than `SUCCESS` as failure and read `finished_reason`.

Sources: https://antigravity.google/docs/cli/headless.md; https://antigravity.google/docs/changelog.md

### Q3b — Headless permission behaviour when no human can approve.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

"Since `v1.5.7`, if `agentMode` isn't set, `agy -p` runs in `auto` mode where `auto` mode is available, and in `default` mode otherwise; pass `--mode` or set `agentMode` to pin a mode in CI pipelines." In auto mode, "workspace file edits and sandboxed or safe, reversible commands run automatically". Denials are silent to a naive caller: "Any tool action that requires approval it can't obtain in headless mode is soft-denied: the run continues, exits `0`, and prints a notice to `stderr` naming the tool and how to allow it." MCP tools default to Ask, so an un-allowlisted MCP tool is soft-denied in headless; grant with `"permissions": {"allow": ["mcp(server/*)"]}`. `init.permission_mode` reads `request-review` by default and `always-proceed` under `--dangerously-skip-permissions`.

**Spec impact proposed:** On the `-p` path, always pass explicit settings (agentMode "" and an allow rule for the daemon's MCP server). Parse stderr for soft-deny notices; exit code 0 does not mean tools ran.

Sources: https://antigravity.google/docs/cli/headless.md; https://antigravity.google/docs/permissions.md

### Q4a — Settings keys can restrict or remove built-in tools so only one MCP server's tools remain.

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

The published schema (https://antigravity.google/schemas/v1/settings.json) has 36 properties and none removes or disables built-in tools. What exists: (1) `permissions.allow|ask|deny` rules over seven actions: `read_file`, `write_file`, `read_url`, `execute_url`, `command`, `unsandboxed`, `mcp`; "Deny > Ask > Allow"; "Deny read implies deny write". (2) `toolPermission`: `"strict"` "asks before every tool action, including file reads, even if an allow rule matches. Deny rules apply in every mode." (3) `allowNonWorkspaceAccess` default `false`. (4) Hooks in `~/.gemini/config/hooks.json` or `<workspace>/.agents/hooks.json`: `PreToolUse` with a regex `matcher` on tool name and `"decision": "deny"` ("Hard blocks execution immediately"). (5) Custom agent frontmatter `tools`: "Explicit list of tools permitted for this subagent", selectable with `--agent`; a documented known issue says a misspelled tool name "may cause the subagent process to hang". Web search, sub-agents, scheduling and memory have no permission action of their own.

**Spec impact proposed:** Replace "lock down via settings keys" with a layered design: deny rules `command(*)`, `write_file(*)`, `read_url(*)`, `execute_url(*)`; a PreToolUse hook that denies every tool name except the MCP ones; an empty throwaway cwd; and treat the lockdown as defence in depth, not a guarantee, until tested.

Sources: https://antigravity.google/schemas/v1/settings.json; https://antigravity.google/docs/permissions.md; https://antigravity.google/docs/cli/reference.md; https://antigravity.google/docs/hooks.md; https://antigravity.google/docs/subagents.md

### Q4b — What --sandbox, --mode plan, --include-default-customizations=false and --disable-slash-commands do.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

`--sandbox`: "Turns the sandbox on for the session, overriding `settings.json`"; it confines terminal commands only (macOS `sandbox-exec`), with no network by default and `~/.ssh` and `.env` blocked. It does not restrict file-read or web tools, and has "no effect if the sandbox isn't available". `--mode plan`: "the CLI automatically prepends the `/plan` instruction prefix to your prompts"; this is a prompt prefix, not an enforcement boundary. `--disable-slash-commands`: "In headless mode (`-p`), sends prompts that start with `/` to the model as typed instead of running slash commands or skills"; print mode only. `--include-default-customizations`: appears only in local `agy acp --help` as "Include default customizations (default true)"; no public doc page mentions it, so its effect is unverifiable. Local check: `agy acp --help` lists no `--settings`, `--mode`, `--model` or `--effort` flag; those exist only on the top-level command.

**Spec impact proposed:** Remove any reliance on `--mode plan` or `--sandbox` as tool lockdown. On the ACP path the daemon cannot pass `--settings`; restrictions must come from the settings.json, hooks.json and workspace `.agents/` files that agy loads, or from an isolated `--app-data-dir`/`--gemini-dir` profile (untested).

Sources: https://antigravity.google/docs/sandbox.md; https://antigravity.google/docs/cli/modes.md; https://antigravity.google/docs/cli/reference.md; local: agy acp --help (1.5.18)

### Q4c — Can read-only built-in tools run without a permission request (host file disclosure risk)?

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Yes, inside the workspace. "Workspaces are auto-allowed: In standard operation, reading and writing files inside your active project directory is automatically allowed". `read_file` default fallback is "Ask (Auto-allowed in workspace)". Non-workspace files need approval while `allowNonWorkspaceAccess` is `false`. Lazy MCP loading itself depends on file reads: the agent "reads `<app-data-dir>/mcp/<serverName>/<toolName>.json` to inspect the tool's parameters and then invokes the tool through the built-in `call_mcp_tool` tool". Since v1.5.7 the default mode is `auto`, which also auto-approves workspace edits and sandboxed commands. Only `toolPermission: "strict"` forces a prompt before file reads. `--add-dir` and ACP `additionalDirectories` widen the workspace.

**Spec impact proposed:** Spawn agy with cwd set to an empty dedicated directory, never the operator's home or a repo. Set `toolPermission: "strict"` and `agentMode: ""`. Have the daemon reject every ACP permission request that is not for its own MCP server.

Sources: https://antigravity.google/docs/permissions.md; https://antigravity.google/docs/mcp.md; https://antigravity.google/docs/cli/reference.md

### Q5 — MCP settings schema for an http server with an Authorization header, tool-call timeouts, tool naming.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

File config (not settings.json): global `~/.gemini/config/mcp_config.json`, workspace `<workspace>/.agents/mcp_config.json`. Example: `{"mcpServers":{"my-remote-server":{"serverUrl":"https://api.example.com/mcp/","headers":{"Authorization":"Bearer YOUR_API_TOKEN"},"timeoutSeconds":600}}}`. "Remote MCP servers must use the Streamable HTTP transport. Set the server's endpoint in `serverUrl` (`url` also works)." `timeoutSeconds` default: "`180` per tool call, `300` to connect"; "A negative value, such as `-1`, turns both off". Timeout error text: `MCP tool call to server "sqlite-explorer" timed out after 3m0s`. Other keys: `enabledTools`, `disabledTools`, `tools.<toolName>.eager`, `disabled`, `cwd`, `oauth`, `authProviderType`. Naming: eager tools are declared as `mcp_<serverName>_<toolName>`; lazy tools (the default) go through `call_mcp_tool` with `ServerName`, `ToolName`, `Arguments`. Permission rule: `mcp(server/tool)`. CLI: `agy mcp add --header "Authorization: Bearer TOKEN" api https://example.com/mcp`.

**Spec impact proposed:** Set daemon-side tool timeouts below 180 s or raise `timeoutSeconds`. Expect tool calls to surface as `call_mcp_tool` in stream-json `tool_name`, not as the MCP tool's own name. Note that the ACP session/new shape has no field for `timeoutSeconds` or `eager`; the file config does.

Sources: https://antigravity.google/docs/mcp.md; https://antigravity.google/docs/cli/gcli-migration.md; local: agy mcp add --help (1.5.18)

### Q6 — Quota and rate-limit behaviour and how it is signalled.

- **Verdict:** partially_correct (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

Limits: models in a group "share a weekly limit and a five-hour limit" (/usage doc). Retry behaviour from the changelog: "when the model API asks the CLI to wait before retrying, the CLI now waits and retries for delays of up to 4 minutes... while spend-cap, prepaid-balance, and weekly quota errors now stop the turn right away"; "reaching your individual quota is reported right away instead of being retried". ACP: "a failed turn now reports its specific error, such as a model or quota error, instead of \"Agent execution terminated due to error.\""; retries are silent in ACP. No doc gives an ACP error code or a dedicated stream-json event for quota; the documented signal is `status: "ERROR"` plus the `error` string. Reset times: `-p "/usage"` prints quota "without starting an agent turn, spending quota or leaving a conversation behind", with UTC timestamps in piped and `--json` output. A staff-flagged forum post names the error `429 RESOURCE_EXHAUSTED`.

**Spec impact proposed:** Classify quota by matching the error string, not a code. Allow for a single model call blocking up to about 4 minutes on retry. Poll `agy -p "/usage" --output-format json` for reset times before dispatch. Never auto-retry on a quota error.

Sources: https://antigravity.google/docs/changelog.md; https://antigravity.google/docs/cli/commands/usage.md; https://antigravity.google/docs/cli/headless.md; https://discuss.ai.google.dev/t/186246

### Q7a — "Google's Antigravity docs explicitly support third-party clients connecting via agy acp for human-directed workflows."

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

The docs do support ACP clients: "Any ACP client can launch Antigravity CLI." and "Use Antigravity in any editor that supports the Agent Client Protocol", listing Zed, JetBrains, Android Studio, Xcode and a community VS Code extension, with `oauth-personal` among the sign-in methods. But the framing throughout is code editors, and the phrase "human-directed" (or any equivalent condition) appears nowhere in the ACP page, the FAQ or the Terms. Against it, the Terms say: "You must not abuse, harm, interfere with, or disrupt the Service. This includes, but is not limited to, using the Service in connection with products not provided by us. Using third party software, tools, or services to access the Service (e.g. using OpenClaw with Antigravity OAuth) is a breach of this Agreement." The docs never reconcile these two statements.

**Spec impact proposed:** Delete the phrase "explicitly support third-party clients ... for human-directed workflows". Replace with the two verbatim quotes and state that ACP is documented for code editors and that Google has not published a rule covering a personal agent daemon as the ACP client.

Sources: https://antigravity.google/docs/ide/extensions/acp.md; https://antigravity.google/docs/cli/acp.md; https://antigravity.google/terms

### Q7b — Docs mark "wrapping headless agy -p inside autonomous background loops on personal plans" and "automated multi-account rotation" as unsupported.

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

The real FAQ entry, in full: "Can I use Antigravity CLI headless mode in third-party coding agents or automate account switching? Antigravity CLI headless mode (`agy -p`) is intended for direct scripting and CI workflows. Wrapping `agy` inside third-party coding agents or applications, or automating account rotation, is not supported under consumer plans." Account rotation: confirmed. But the unsupported thing is wrapping agy "inside third-party coding agents or applications", not "autonomous background loops". It says `agy`, not only `agy -p`, so it plausibly covers `agy acp` too. Unattended use is not singled out anywhere: the headless page is titled for "scripts and CI", and the product ships `/schedule` ("recurring cron schedule") with "scheduled tasks" on all plans. The only unattended-specific guidance is a staff-flagged forum post: for "high-volume or continuous unattended background pipelines, we recommend using a Google AI Studio API key or Gemini Enterprise".

**Spec impact proposed:** Rewrite the guardrail rationale. The documented boundary is who wraps agy (a third-party agent or application), not whether a human started the run. "Human-initiated only" may still be a sensible conservative rule, but it must be labelled as the project's own risk choice, not as Google's stated policy.

Sources: https://antigravity.google/docs/faq.md; https://antigravity.google/docs/cli/headless.md; https://antigravity.google/docs/plans.md; https://discuss.ai.google.dev/t/186246

### Q7c — Enforcement: violations risk suspension.

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Terms: "Such actions may be grounds for suspension or termination of your Antigravity and/or Gemini CLI accounts." FAQ ("Why can't I use third-party software (such as Claude Code, OpenClaw, or OpenCode) with my Antigravity login?"): "Using third-party software, tools, or services to access Antigravity is a violation of our Terms of Service and severely degrades the experience for legitimate product users. Such actions can result in suspension or termination of your account. To use a third-party coding agent with Gemini, we recommend using a Gemini Enterprise or Google AI Studio API key." The CLI changelog shows enforcement is live: "Improved the sign-in error shown to accounts blocked for a Terms of Service violation, which now includes a link to submit an appeal." Note the FAQ uses "not supported" for the headless-wrapping entry and "violation" for the third-party-software entry; these are different strengths.

**Spec impact proposed:** Keep the suspension warning, quoted verbatim with URLs. Add that the account at risk is the operator's whole Google Antigravity/Gemini CLI access, and that the operator must opt in explicitly.

Sources: https://antigravity.google/terms; https://antigravity.google/docs/faq.md; https://antigravity.google/docs/changelog.md

### Q7d — Is the draft's distinction (ACP human-directed fine; unattended -p loops unsupported) actually stated anywhere?

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** weakened

Not in any primary text. It resembles a blend of forum answers, which contradict each other. 2026-10-07, staff-and-moderator-flagged account: running unmodified agy from "your own script, a local coordinator, or another local coding assistant (such as Claude Code)" is permitted if no tokens are extracted and use is single-user. 2026-09-25, non-staff "Regular": wrapping `agy -p` in an MCP server for third-party agents "is not permitted". 2026-11-13: connecting `agy acp` "as a model backend inside a third-party coding agent or autonomous harness... is not permitted on consumer `oauth-personal` logins". 2026-11-16: a commercial plugin launching `agy acp` and adding its own MCP server via session/new is "not permitted". 2026-11-20: permitted "only in a thin client where Antigravity is the agent"; an outer harness that "injects system instructions, serialized tool definitions, replayed cross-model context, or automated loops is not permitted on `oauth-personal`". A client author then pointed out that none of those terms appear in the Terms, FAQ or ACP page; that challenge had no reply as of the fetch.

**Spec impact proposed:** Mark the Antigravity-under-subscription provider as policy-contested and off by default. The munshi design (daemon as ACP client, own MCP server injected, possible system-prompt shaping) matches the pattern the most recent forum replies call not permitted on `oauth-personal`. Offer `gemini-api-key` or `agent-platform` auth as the supported configuration.

**Skeptic correction:** No primary text states the draft's distinction; that part is right. But the forum evidence is overstated as authoritative. Per the Discourse JSON API, only the 2026-10-07 reply (user chunduriv: staff=true, moderator=true, group tfteam, flair google) is staff-flagged, and it is the PERMISSIVE one: it allows unmodified agy started by "your own script, a local coordinator, or another local coding assistant (such as Claude Code)". The restrictive replies of 2026-09-25 (Ambati_Rajendra), 2026-11-13, 2026-11-16 and 2026-11-20 (all Rebbanpalli_Naveen) come from accounts with staff=false and moderator=false, user_title "Regular" and trust level 3, not marked as Google staff. Treat them as unofficial community interpretations, while noting they align with the FAQ's "not supported" wording. Keeping the provider off by default and offering API-key auth remains a sound conservative choice.

<details><summary>Skeptic evidence</summary>

I fetched each thread at https://discuss.ai.google.dev/t/<id>.json and inspected the post fields staff, moderator, primary_group_name, flair_name and user_title. The quoted phrases are verbatim. 200200: "connecting agy acp as a model backend inside a third-party coding agent or autonomous harness ... is not permitted on consumer oauth-personal logins". 202970: "permitted only in a thin client where Antigravity is the agent" and "injects system instructions, serialized tool definitions, replayed cross-model context, or automated loops is not permitted on oauth-personal". After the client author's 2026-11-23 challenge in 202970, the only posts are a community opinion and another question; Rebbanpalli_Naveen has not replied.

</details>

Sources: https://discuss.ai.google.dev/t/186246; https://discuss.ai.google.dev/t/184829; https://discuss.ai.google.dev/t/200200; https://discuss.ai.google.dev/t/200702; https://discuss.ai.google.dev/t/202970

### Q7e — Local agy 1.5.18 matches the documented CLI surface.

- **Verdict:** partially_correct (confidence high)

Local `agy --version` prints `1.5.18`; the public changelog's newest CLI entry is v1.5.16 ("November 24, 2026", marked Latest), so docs lag the binary by two releases. Top-level flags match the reference table. `agy acp --help` additionally shows undocumented or internal flags: `--include-default-customizations`, `--app-data-dir` (default `antigravity-cli`), `--gemini-dir` (default `.gemini`), `--cli_dir_name`, `--cloud_code_endpoint` (default `https://daily-cloudcode-pa.googleapis.com`), `--override_user_agent_name`, `--worker` ("Serve a single session for an ACP front process (internal)"), `--stdio`. The documented ACP flag table lists only `--add-dir`, `--agent`, `--sandbox`, `--dangerously-skip-permissions`, `--process-per-session`, `--ide-mcp-port`, `--login`, `--log-file`, `--disable-telemetry`. ACP logs go to `~/.gemini/antigravity-cli/log/acp-*.log`. The CLI self-updates in the background unless `AGY_CLI_DISABLE_AUTO_UPDATE=true`.

**Spec impact proposed:** Use only the documented ACP flags. Do not depend on `--include-default-customizations`, `--app-data-dir` or `--gemini-dir` without a test. Record the agy version per run, since background auto-update can change behaviour between runs.

Sources: local: agy --version; agy acp --help; agy --help (1.5.18); https://antigravity.google/docs/ide/extensions/acp.md; https://antigravity.google/docs/cli/troubleshooting.md

## Recommendations from this track

- Rewrite the ToS guardrail section from the primary quotes (Terms paragraph on third-party software; FAQ entries on third-party software and on headless mode). Drop the claim that Google documents a human-directed-versus-unattended distinction; if the project keeps a human-initiated-only rule, label it as its own conservative choice.
- Make the Antigravity subscription provider opt-in and off by default, with a first-run notice quoting the suspension sentence. Offer API-key auth (`modelProvider: gemini` plus `GEMINI_API_KEY`, or ACP auth method `gemini-api-key` / `agent-platform`) as the configuration Google itself recommends for third-party agents.
- Reconsider ACP versus headless as the transport. The `-p --input-format stream-json --output-format stream-json` path has a fully documented schema, exact token usage, accepts `--settings`, `--mode`, `--model` and `--json-schema`, and has been stable longer. `agy acp` is under four weeks old, takes none of those flags, and has no documented token accounting. ACP's advantages are interactive permission requests and session-scoped MCP injection.
- Before freezing the spec, have the operator run one manual probe outside the daemon: send `initialize` to `agy acp` and record the full response (protocolVersion, agentCapabilities, mcpCapabilities, sessionCapabilities, authMethods, `_meta`), then one prompt to capture the prompt response and any usage fields. Put the captured JSON in the spec as a fixture.
- Design lockdown as layers and test each: empty dedicated cwd; `agentMode: ""`; `toolPermission: "strict"`; deny rules for `command(*)`, `write_file(*)`, `read_url(*)`, `execute_url(*)`; allow rule `mcp(<server>/*)`; a PreToolUse hook that denies every tool name outside the MCP set; daemon-side rejection of any ACP permission request not for its own server. Verify that lazy MCP loading still works when file reads are restricted, since it reads schema files from disk.
- Pin a minimum agy version, log the version on every run, and consider `AGY_CLI_DISABLE_AUTO_UPDATE=true` for the daemon's environment so behaviour does not change mid-flight.
- Set `useG1Credits` to false explicitly, never retry on quota errors, keep runs sequential, and query `agy -p "/usage" --output-format json` for reset times before dispatch.
- If the daemon's MCP server is HTTP, launch `agy acp --process-per-session`; plan for the 180-second default MCP tool-call timeout.

## Open questions left by this track

- Exact `initialize` response of `agy acp` 1.5.18 (loadSession, promptCapabilities, mcpCapabilities.http/sse, sessionCapabilities, `_meta` such as the reported `antigravity.systemPrompt.append`). Not published; not probed because it would start the server and write logs.
- In what field `agy acp` reports per-turn token usage (the v1.5.15 changelog says a turn "reports the combined token usage" but gives no shape), and whether `usage_update` includes `cost`.
- ACP error codes and messages for quota exhaustion, rate limiting and model errors; only `-32000` (Authentication required) and `-32002` (unknown session) are documented.
- What `--include-default-customizations=false` actually removes (built-in skills and agents, default rules?). It appears only in local help text.
- Whether `agy acp` honours `agentMode`, `toolPermission` and `permissions` from settings.json exactly as the TUI does, and whether an isolated `--app-data-dir` / `--gemini-dir` profile still finds the keyring login.
- Whether a custom agent with a `tools` allowlist, selected via `agy acp --agent`, can still call `call_mcp_tool` for session-injected MCP servers, and whether session-injected servers can be made eager.
- Whether web search (`search_web`), `schedule`, sub-agent invocation and memory can be blocked by anything other than a PreToolUse hook; they have no permission action.
- Google's authoritative position on a personal, single-user daemon acting as ACP client with its own MCP server under `oauth-personal`. Forum answers conflict and the latest request for a written source (2026-11-23) was unanswered when fetched.
- The true first public release date of Antigravity CLI v1.0.0; the changelog's "January 1, 2026" for v1.0.0 through v1.0.3 looks like a placeholder against the May 19, 2026 announcement.
- Relayed request items outside this read-only track were not acted on: installing pdftoppm, and the note that "qurb" may suit the vector DB library (name availability not checked here).

## Gaps the skeptic found

- Forum authority is inverted: the only staff- and moderator-flagged reply (2026-10-07, thread 186246) is the permissive one. It allows an unmodified agy launched by a local coordinator or Claude Code for single-user use, provided no tokens are extracted, and recommends an API key for 'high-volume or continuous unattended background pipelines'. Every 'not permitted' reply comes from an account that is not staff-flagged (user_title 'Regular'). The FAQ entry naming Claude Code contradicts the staff reply; when that FAQ entry was added could not be verified.
- The Terms also contain an 'AI Agents' clause that contemplates autonomous use within the Service: 'goal-oriented AI systems or workflows that perform actions or tasks on your behalf in a supervised or autonomous manner that you may create, orchestrate, or initiate within the Service', and the user is responsible for supervision. This bears on the 'human-initiated only' rule: autonomy is not itself banned, and the restriction targets third-party software accessing the Service (https://antigravity.google/terms).
- Lockdown conflicts with lazy MCP loading. By default the agent must read `<app-data-dir>/mcp/<serverName>/<toolName>.json` and then call the built-in `call_mcp_tool`. A `read_file(*)` deny, `toolPermission: strict`, or a PreToolUse hook that allows only `mcp_*` names will block or prompt on these steps unless tools are marked `"eager": true`. That setting exists only in mcp_config.json, not in the ACP session/new shape. Hook matchers target built-in tool names such as `run_command` and `view_file` (https://antigravity.google/docs/mcp.md, https://antigravity.google/docs/hooks.md).
- hooks.md says 'Hooks in `~/.gemini/antigravity-cli/settings.json` aren’t loaded', yet the settings schema still lists a `hooks` property. CLI hooks must go in `~/.gemini/config/hooks.json` or `<workspace>/.agents/hooks.json`.
- In the settings schema, `agentMode` defaults to `auto`. Auto 'needs the terminal sandbox, and isn't available for business or enterprise accounts', so the effective default mode differs between oauth-personal and oauth-business or agent-platform auth.
- The published changelog's newest CLI entry is v1.5.16 (November 24, 2026); it does not mention 1.5.17 or 1.5.18. The locally installed 1.5.18 behaviour is therefore undocumented, and pinning 'at least 1.5.16' rests on docs that lag the binary.
- Local `agy acp --help` (1.5.18) shows undocumented internal flags: `--override_user_agent_name`, `--cloud_code_endpoint` (default https://daily-cloudcode-pa.googleapis.com), `--worker`, `--use_stubby_auth`, `--is_google3_workspace`, `--cli_dir_name`. The daemon must never use the user-agent override or the endpoint override; either would look like client spoofing under the Terms.
- The docs contradict each other on client gating. The ACP page says 'Third-party models are only offered to JetBrains IDEs (including JetBrains Air), Android Studio, Android Performance Analyzer, Zed, and Xcode', while changelog v1.5.1 says agy acp now offers 'every model available to your account to every ACP client'. This shows agy inspects client identity, and the clientInfo the daemon sends may matter.
- On the GEMINI_API_KEY path, `/usage`, `/quota` and `/credits` have no account quota and exit with code 2 in `-p` runs (v1.5.11), so quota polling only works on subscription or OAuth auth.
- Headless `--print-timeout`: when it cuts a turn short the run exits with code 3 and prints an `AGY_ERROR` line (v1.5.0). Without it, `-p` waits for background tasks to finish, which matters for daemon supervision timeouts.
- `agy mcp add` writes to the operator's global `~/.gemini/config/mcp_config.json`. The daemon should pass its MCP server through ACP session/new, or an isolated `--gemini-dir`/`--app-data-dir`, rather than mutate the operator's config.
