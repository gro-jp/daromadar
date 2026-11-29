# Research track: MCP server and ACP client protocol requirements

Read-only fact-check of the Gemini-drafted specs, run on 2026-11-29 against primary sources.
Each decision-critical finding was then re-checked by an independent skeptic agent;
its verdict and any correction are shown under the finding. Findings are research notes,
not decisions: the decisions are in the specs.

## Summary

The biggest correction: the current MCP revision is 2026-07-28, not 2025-11-25. It is a stateless redesign. It removes initialize/notifications/initialized, Mcp-Session-Id, the GET stream, SSE resumability and ping. It adds a mandatory server/discover, per-request _meta (protocolVersion and clientCapabilities), required Mcp-Method/Mcp-Name headers, resultType on every result, and required ttlMs/cacheScope on tools/list. Tasks became an extension. The three clients are on different eras today:

| Client | Revision negotiated (verified) | Bearer/header config | Tool-call timeout default | Output/image |
|---|---|---|---|---|
| Claude Code | v2 runtime (default on recent builds) probes 2026-07-28 and falls back to initialize. The v1 runtime's revision is not stated. | `--header "Authorization: Bearer …"` / .mcp.json `{"type":"http","url","headers"}` with `${VAR}` expansion, or headersHelper; per-server `timeout` (ms) | Wall clock about 28h (MCP_TOOL_TIMEOUT=100000000). HTTP per-request first-byte timer 60s. Idle 5 min for HTTP (30 min stdio), reset by progress. Auto-background after 2 min. | MAX_MCP_OUTPUT_TOKENS=25000 (warn at 10k). Text over 50,000 chars goes to a file. PNG/JPEG/GIF/WebP shown inline. |
| Codex CLI | Default `Legacy`: initialize with 2025-06-18. Feature `mcp_2026_07_28` is UnderDevelopment and off by default. | `url`, `bearer_token_env_var` (env var name), `http_headers`, `env_http_headers`, `http_headers_helper` | `tool_timeout_sec`=60, `startup_timeout_sec`=10. Timer pauses during elicitation. | Per-tool `output_token_limit`. Images pass through only if the model accepts image input. |
| Antigravity CLI | Not documented (unverifiable) | `serverUrl` (`url` also works) + `headers`; Streamable HTTP only | 180s per call, 300s connect. One `timeoutSeconds` field sets both; -1 turns both off. | Not documented |

Streamable HTTP basics are confirmed in both eras:
- A request may be answered with a single application/json body or an SSE stream.
- A notification gets 202 with no body.
- Origin must be validated, with 403 for a bad Origin; bind to 127.0.0.1.
- Pagination is optional (omit nextCursor).
- JSON-RPC batching was removed in 2025-06-18.
- GET and DELETE may return 405.

Authorization is OPTIONAL in the spec, so a static bearer token is acceptable. All three clients can send custom headers.

rmcp is at 3.12.0 (Apache-2.0, MSRV 1.88). It has had three major versions in 2026 and implements both 2026-07-28 and 2025-11-25-and-earlier. It exposes a tower `StreamableHttpService` that mounts on axum. Origin validation is off by default.

ACP is protocol version 1 (an integer); v2 is in Preview. session/new takes `mcpServers`: stdio is always supported; http/sse need `agentCapabilities.mcpCapabilities`. HTTP `headers` is a required array of {name,value}. Stable v1 has a `usage_update` session update (context used/size/cost); per-turn token usage in PromptResponse is UNSTABLE. The `agent-client-protocol` crate is at 5.6.1 after five major versions since June 2026.

## Findings

### Q1a — Latest MCP specification revision as of late 2026 (draft likely assumes 2025-11-25 or 2025-06-18).

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Versioning page: "The **current** protocol version is **2026-07-28**." Changelog for 2026-07-28 (vs 2025-11-25), major changes: "Remove protocol-level sessions and the `Mcp-Session-Id` header"; "Make MCP stateless: remove the `initialize`/`notifications/initialized` handshake. Every request now carries its protocol version and client capabilities in `_meta`"; "Add `server/discover`: servers MUST implement this RPC"; "Replace the HTTP GET endpoint ... with `subscriptions/listen`"; "Remove `ping`, `logging/setLevel`..."; "Move experimental tasks ... into an official extension (`io.modelcontextprotocol/tasks`)"; MRTR `InputRequiredResult` replaces server-initiated requests; "All results now carry a required `resultType` field"; "Remove SSE stream resumability". Minor: "Require standard MCP request headers (`Mcp-Method`, `Mcp-Name`)"; "Require `ttlMs` and `cacheScope` fields on results returned by `server/discover`, `tools/list`...". Error codes: HeaderMismatch -32020, MissingRequiredClientCapability -32021, UnsupportedProtocolVersion -32022. Terminology: "Legacy: protocol versions that establish a session with an `initialize` handshake (`2025-11-25` and earlier)."

**Spec impact proposed:** Replace any reference to 2025-11-25/2025-06-18 as 'latest' with: current = 2026-07-28 (stateless, server/discover). Spec must explicitly choose: legacy-only (initialize, 2025-06-18..2025-11-25), modern-only, or dual-era server. Modern-only is NOT viable today because Codex defaults to legacy (see Q1b).

Sources: https://modelcontextprotocol.io/specification/versioning; https://modelcontextprotocol.io/specification/2026-07-28/changelog; https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning

### Q1b — Which MCP revisions Claude Code, Codex CLI and Antigravity CLI negotiate.

- **Verdict:** new_info (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

Claude Code docs: "The v1 runtime is built on MCP TypeScript SDK 1.x. The v2 runtime is the same code on MCP TypeScript SDK 2.0, which adds MCP protocol revision 2026-07-28." v2 is the default on recent versions (v2.1.232+ with feature flags, v2.1.274+ otherwise). "On v2, Claude Code also: Asks HTTP, stdio, and claude.ai connector servers whether they support the newer revision and uses it with those that do... connects to every other server as v1 does." Env: MCP_PROTOCOL_NEGOTIATION=`legacy`|`auto`; MCP_SDK_GENERATION=`v1`|`v2`. Codex (openai/codex main, codex-rs/rmcp-client/src/protocol_mode.rs): `#[default] Legacy` -> `ProtocolVersion::V_2025_06_18`, `ClientLifecycleMode::Initialize`. `V20260728` -> `Auto { preferred_versions: [V_2026_07_28], legacy_version: Some(V_2025_06_18) }`. In codex-rs/features/src/lib.rs, `mcp_2026_07_28` is `Stage::UnderDevelopment, default_enabled: false`. Antigravity MCP docs (CLI tab) say nothing about the protocol version.

**Spec impact proposed:** State: the server MUST support the legacy initialize handshake and accept protocolVersion 2025-06-18 (Codex default) through 2025-11-25. Modern 2026-07-28 support is optional or phase 2. Claude Code v2 probes modern first and falls back. Antigravity's revision: unverifiable, so test empirically.

Sources: https://code.claude.com/docs/en/mcp; https://code.claude.com/docs/en/env-vars; https://raw.githubusercontent.com/openai/codex/main/codex-rs/rmcp-client/src/protocol_mode.rs; https://raw.githubusercontent.com/openai/codex/main/codex-rs/features/src/lib.rs; https://antigravity.google/docs/mcp?tab=cli

### Q1c — A server may answer a POSTed request with a single application/json body instead of an SSE stream.

- **Verdict:** confirmed (confidence high)

2025-11-25 transports: "If the input is a JSON-RPC request, the server MUST either return `Content-Type: text/event-stream`, to initiate an SSE stream, or `Content-Type: application/json`, to return one JSON object. The client MUST support both these cases." 2026-07-28 says the same: "the server MUST return either `Content-Type: application/json` (a single JSON object) or `Content-Type: text/event-stream` (an SSE response stream). The client MUST support both." The client MUST send `Accept` listing both types. 2026-07-28: "servers SHOULD include the `X-Accel-Buffering: no` header" on SSE responses; SSE comment keep-alives (`:\r\n`) are encouraged.

**Spec impact proposed:** Allow application/json for fast tools. Use SSE for long or blocking tools, because Claude Code's 60s per-request timer counts to the first response byte (see Q3c).

Sources: https://modelcontextprotocol.io/specification/2025-11-25/basic/transports; https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http

### Q1d — Initialize result fields and the initialized notification (202).

- **Verdict:** confirmed (confidence high)

2025-11-25 lifecycle: the server MUST respond with `protocolVersion`, `capabilities`, `serverInfo` (name, version; optional title, description, icons, websiteUrl), and optional `instructions`. Negotiation: "If the server supports the requested protocol version, it MUST respond with the same version. Otherwise, the server MUST respond with another protocol version it supports. This SHOULD be the latest version supported by the server." The client then sends `{"jsonrpc":"2.0","method":"notifications/initialized"}`; per the transport rules a notification gets "HTTP status code 202 Accepted with no body." Session ID is optional: "A server ... MAY assign a session ID at initialization time". In 2026-07-28 initialize is removed; a modern-only server "SHOULD name the protocol versions it supports in any error it returns to an `initialize` request".

**Spec impact proposed:** Legacy path: initialize -> echo the client's version if it is in {2025-03-26, 2025-06-18, 2025-11-25}, else return 2025-11-25. Capabilities `{"tools":{}}`. No Mcp-Session-Id (stateless). notifications/* -> 202 empty.

Sources: https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle; https://modelcontextprotocol.io/specification/2025-11-25/basic/transports

### Q1e — tools/list pagination is optional.

- **Verdict:** confirmed (confidence high)

Pagination page: the response includes "An optional `nextCursor` field if more results exist". Clients "SHOULD: Treat a missing `nextCursor` as the end of results". New in 2026-07-28: ListToolsResult has required `resultType`, `ttlMs: number`, `cacheScope: "public" | "private"` (no `?`). "Servers SHOULD return tools in a deterministic order". "MUST NOT vary per-connection".

**Spec impact proposed:** Return all ~20 tools in one page, in a fixed order. If the modern era is supported, add resultType:"complete", ttlMs and cacheScope:"private".

Sources: https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/pagination; https://modelcontextprotocol.io/specification/2026-07-28/schema; https://modelcontextprotocol.io/specification/2026-07-28/server/tools

### Q1f — tools/call result shape: content, structuredContent, isError.

- **Verdict:** confirmed (confidence high)

CallToolResult (2026-07-28 schema): `resultType: string; content: ContentBlock[]; structuredContent?: unknown; isError?: boolean`. isError: "Any errors that originate from the tool SHOULD be reported inside the result object, with `isError` set to true, not as an MCP protocol-level error response... any errors in finding the tool... should be reported as an MCP error response." Unknown tool example: JSON-RPC error -32602. Input validation errors are Tool Execution Errors (isError) per SEP-1303 (2025-11-25). "For backwards compatibility, a tool that returns structured content SHOULD also return the serialized JSON in a TextContent block." If outputSchema is given: "Servers MUST provide structured results that conform to this schema." 2026-07-28 allows structuredContent to be any JSON value; 2025-11-25 required an object.

**Spec impact proposed:** Specify: argument validation failures -> isError:true with a text explanation. Unknown tool -> -32602. Always mirror structuredContent as a JSON text block. Keep structuredContent an object for legacy clients.

Sources: https://modelcontextprotocol.io/specification/2026-07-28/schema; https://modelcontextprotocol.io/specification/2026-07-28/server/tools; https://modelcontextprotocol.io/specification/2025-11-25/changelog

### Q1g — ping handling.

- **Verdict:** partially_correct (confidence high)

2025-11-25 ping: "The receiver MUST respond promptly with an empty response: {\"jsonrpc\":\"2.0\",\"id\":\"123\",\"result\":{}}". 2026-07-28 changelog: "Remove `ping`, `logging/setLevel`, and `notifications/roots/list_changed`."

**Spec impact proposed:** Answer ping with {} on the legacy path. Note it no longer exists in 2026-07-28.

Sources: https://modelcontextprotocol.io/specification/2025-11-25/basic/utilities/ping; https://modelcontextprotocol.io/specification/2026-07-28/changelog

### Q1h — GET may return 405; DELETE behaviour; Mcp-Session-Id and MCP-Protocol-Version headers.

- **Verdict:** confirmed (confidence high)

2025-11-25, GET: "The server MUST either return `Content-Type: text/event-stream` in response to this HTTP GET, or else return HTTP 405 Method Not Allowed". DELETE: "The server MAY respond to this request with HTTP 405 Method Not Allowed". Session ID is MAY. MCP-Protocol-Version: "if the server does not receive an MCP-Protocol-Version header ... the server SHOULD assume protocol version 2025-03-26"; "If the server receives a request with an invalid or unsupported MCP-Protocol-Version, it MUST respond with 400 Bad Request." 2026-07-28: "HTTP GET or DELETE to the MCP endpoint: respond with 405"; "An Mcp-Session-Id header on a request: ignore it". Every POST MUST carry MCP-Protocol-Version, which must match _meta, else 400 HeaderMismatch (-32020). Mcp-Method is required on all requests; Mcp-Name on tools/call. Unknown method -> "404 Not Found and a JSON-RPC error with code -32601". Header names are case-insensitive.

**Spec impact proposed:** GET/DELETE -> 405. Never mint Mcp-Session-Id. Missing MCP-Protocol-Version -> treat as 2025-03-26. Unsupported value -> 400. If the modern era is supported: validate Mcp-Method/Mcp-Name against the body and return 404/-32601 for unknown methods.

Sources: https://modelcontextprotocol.io/specification/2025-11-25/basic/transports; https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http

### Q1i — Origin validation / DNS-rebinding guidance for localhost servers.

- **Verdict:** confirmed (confidence high)

Both revisions: "Servers MUST validate the `Origin` header on all incoming connections to prevent DNS rebinding attacks. If the `Origin` header is present and invalid, servers MUST respond with HTTP 403 Forbidden. The HTTP response body MAY comprise a JSON-RPC error response that has no id"; "When running locally, servers SHOULD bind only to localhost (127.0.0.1)"; "Servers SHOULD implement proper authentication for all connections." The 403 clarification was added in 2025-11-25 (PR #1439).

**Spec impact proposed:** Bind 127.0.0.1. Accept a missing Origin (CLI clients). Reject any present Origin not in the allowlist with 403. Also validate Host is 127.0.0.1:<port> or localhost:<port> (rmcp does this by default).

Sources: https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http; https://modelcontextprotocol.io/specification/2025-11-25/changelog

### Q1j — JSON-RPC batching status.

- **Verdict:** confirmed (confidence high)

2025-06-18 changelog: "Remove support for JSON-RPC batching (PR #416)". 2025-11-25 and 2026-07-28: "The body of the POST request MUST be a single JSON-RPC request, notification, or response" (2026-07-28: request or notification only; "The client MUST NOT send JSON-RPC responses").

**Spec impact proposed:** Reject JSON arrays with 400. Do not implement batching.

Sources: https://modelcontextprotocol.io/specification/2025-06-18/changelog; https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http

### Q2a — A static 'Authorization: Bearer <token>' is acceptable for a local server; OAuth is optional.

- **Verdict:** confirmed (confidence high)

Authorization (2026-07-28): "Authorization is OPTIONAL for MCP implementations. When supported: Implementations using an HTTP-based transport SHOULD conform to this specification. Implementations using an STDIO transport SHOULD NOT follow this specification, and instead retrieve credentials from the environment." The transport page says only "Servers SHOULD implement proper authentication". If you implement the OAuth profile, then "MCP servers MUST implement OAuth 2.0 Protected Resource Metadata" and "Invalid or expired tokens MUST receive an HTTP 401 response"; a static token sits outside that profile. Codex `auth` key: "Auth fallback for HTTP servers after bearer tokens and headers", default `oauth`. This suggests a 401 can trigger an OAuth attempt in clients (exact behaviour unverified).

**Spec impact proposed:** Keep the static per-run bearer token. Compare in constant time. Serve 404 for /.well-known/oauth-* and send no WWW-Authenticate resource_metadata on 401, so clients do not start OAuth discovery. Document that this deliberately does not follow the OAuth profile.

Sources: https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization; https://learn.chatgpt.com/docs/config-file/config-reference

### Q2b — All three clients support custom headers or bearer tokens for HTTP servers (exact config shapes).

- **Verdict:** confirmed (confidence high)

Claude Code: `claude mcp add --transport http secure-api https://api.example.com/mcp --header "Authorization: Bearer your-token"`. In .mcp.json: `{"mcpServers":{"x":{"type":"http","url":"...","headers":{"Authorization":"Bearer ${API_KEY}"}}}}`, with `${VAR}` / `${VAR:-default}` expanded in url/headers. "A JSON entry that has a url but no type is a configuration error." Also `headersHelper` (a command that prints JSON headers). Codex config.toml: `[mcp_servers.x] url = "..." bearer_token_env_var = "ENV_NAME" http_headers = {...} env_http_headers = {...}`; `http_headers_helper` (local HTTP servers only). Antigravity (`~/.gemini/config/mcp_config.json` or `<workspace>/.agents/mcp_config.json`): `{"mcpServers":{"x":{"serverUrl":"https://.../mcp/","headers":{"Authorization":"Bearer YOUR_API_TOKEN"}}}}`; "`url` also works"; "The legacy HTTP+SSE transport and the `httpUrl` field aren't supported."

**Spec impact proposed:** Write per-client config generators. Claude Code: headers with ${MUNSHI_MCP_TOKEN} plus a `timeout` field. Codex: bearer_token_env_var="MUNSHI_MCP_TOKEN" and tool_timeout_sec. Antigravity: literal header value (env expansion not documented), so the file must be rewritten each run, or use a stable token.

Sources: https://code.claude.com/docs/en/mcp; https://learn.chatgpt.com/docs/extend/mcp?surface=cli; https://learn.chatgpt.com/docs/config-file/config-reference; https://antigravity.google/docs/mcp?tab=cli

### Q3a — Progress notifications and cancellation for long-running calls.

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Progress (schema): `ProgressNotificationParams { progressToken; progress: number; total?; message? }`. The request `_meta.progressToken`: "If specified, the caller is requesting out-of-band progress notifications... The receiver is not obligated". 2025-11-25 lifecycle: "Implementations MAY choose to reset the timeout clock when receiving a progress notification... SHOULD always enforce a maximum timeout". Cancellation differs by era. Legacy (2025-11-25): "Disconnection SHOULD NOT be interpreted as the client cancelling its request. To cancel, the client SHOULD explicitly send an MCP CancelledNotification." Modern HTTP (2026-07-28): "Closing the SSE response stream MUST be treated by the server as cancellation of that request"; stdio still uses `notifications/cancelled`.

**Spec impact proposed:** Make cancellation era-aware. Legacy: a dropped stream does not cancel; handle notifications/cancelled (POST -> 202). Modern: stream close = cancel. Pending approvals must stay durable in the daemon whichever happens. Send notifications/progress only when the request carried a progressToken.

Sources: https://modelcontextprotocol.io/specification/2026-07-28/schema; https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle; https://modelcontextprotocol.io/specification/2025-11-25/basic/transports; https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http

### Q3b — A 'tasks' feature exists for long-running calls.

- **Verdict:** partially_correct (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

2025-11-25 added "experimental support for tasks ... polling and deferred result retrieval (SEP-1686)". 2026-07-28 moved it to the extension `io.modelcontextprotocol/tasks`: "replaces the blocking `tasks/result` method with polling via `tasks/get` and a new `tasks/update`... removes `tasks/list`". Results use `resultType: "task"`; the server must "Never return a task to a client that did not declare support." Claude Code: "MCP tasks require Claude Code v2.1.304 or later", and only when "The server is an HTTP, stdio, or claude.ai connector server connected on protocol revision 2026-07-28". Codex: no task support found (default legacy). Antigravity: not documented.

**Spec impact proposed:** Do not depend on MCP tasks for approvals. Use a portable pattern instead: the approval-gated tool returns a handle quickly (e.g. {status:"pending", approval_id}), plus a `wait_for_approval(approval_id, max_wait_s<=50)` / `get_approval_status` tool. Tasks can be a later optimisation for Claude Code on 2026-07-28 only.

Sources: https://modelcontextprotocol.io/specification/2025-11-25/changelog; https://modelcontextprotocol.io/extensions/tasks/overview; https://modelcontextprotocol.io/extensions/client-matrix; https://code.claude.com/docs/en/mcp

### Q3c — Claude Code timeouts: MCP_TIMEOUT / MCP_TOOL_TIMEOUT defaults.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

env-vars: "MCP_TIMEOUT | Timeout in milliseconds for MCP server startup (default: 30000, or 30 seconds)". "MCP_TOOL_TIMEOUT | ... (default: 100000000, about 28 hours). For an HTTP, SSE, or claude.ai connector server, each request also times out after 60 seconds by default; set this variable, or the per-server `timeout`, above 60000 to raise that per-request limit." mcp docs: the per-request timer "covers each request through to the server's first response byte" and is set to "the greatest of three values: 60 seconds, the tool timeout that applies to the server, and MCP_TIMEOUT". Per-server `timeout` "is a hard wall-clock limit per tool call, and progress notifications from the server don't extend it." Idle: "A tool call ... that sends no response and no progress notification for the idle window aborts... defaults to five minutes for HTTP ... and to 30 minutes for stdio" (CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT; a per-server timeout >=1000 is a floor). Auto-background: "still running after two minutes moves to a background task" (CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS=120000).

**Spec impact proposed:** For Claude Code HTTP: either open the SSE response immediately (first byte < 60s) and send progress or other data at least every 5 minutes, or set per-server `timeout` (ms) in the generated .mcp.json, which raises both the per-request timer and the idle floor. Safe limit with no config: about 60s for application/json responses; up to 5 min with SSE opened immediately.

Sources: https://code.claude.com/docs/en/env-vars; https://code.claude.com/docs/en/mcp

### Q3d — Codex tool_timeout_sec default and behaviour.

- **Verdict:** confirmed (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

Codex docs: "`tool_timeout_sec`: Timeout (seconds) for the server to run a tool. Default: `60`." "`startup_timeout_sec` ... Default: `10`." (`startup_timeout_ms` alias.) Code (codex-rs/rmcp-client/src/rmcp_client.rs): an `ElicitationPauseState` and `active_time_timeout` pause the tool timer while an elicitation is pending. No progress-based timer reset was found in rmcp_client.rs (searched for 'progress': no matches).

**Spec impact proposed:** With default config, a blocking call in Codex must finish in under 60s. The generated config should set tool_timeout_sec (e.g. 900) if the design keeps blocking calls; otherwise use the handle+poll pattern with waits of 50s or less.

Sources: https://learn.chatgpt.com/docs/extend/mcp?surface=cli; https://learn.chatgpt.com/docs/config-file/config-reference; https://raw.githubusercontent.com/openai/codex/main/codex-rs/rmcp-client/src/rmcp_client.rs

### Q3e — Antigravity CLI tool-call timeout.

- **Verdict:** new_info (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

Antigravity MCP docs (CLI tab): "Field: `timeoutSeconds` (integer). Defaults: 300 seconds to connect and list tools, and 180 seconds per tool call. A positive value replaces both limits. A negative value, such as -1, turns both off. 0 or unset keeps the defaults." Error text: "MCP tool call to server \"sqlite-explorer\" timed out after 3m0s". Per-tool `tools.<toolName>.background`: "always" | "off". Whether progress resets the timer is not documented.

**Spec impact proposed:** Antigravity default safe blocking time is under 180s. The config generator may set timeoutSeconds (e.g. 900) or -1. Consider `background: "always"` for approval tools.

Sources: https://antigravity.google/docs/mcp?tab=cli

### Q3f — Longest safe blocking time for one tool call per client.

- **Verdict:** new_info (confidence medium) — decision-critical
- **Skeptic re-check:** weakened

From Q3c–Q3e, with default configs: Claude Code HTTP is 60s to the first response byte (SSE headers count), then a 5-minute idle window reset by progress, and about 28h wall clock. Codex is 60s total (paused during elicitation). Antigravity is 180s. All three are configurable: Claude Code per-server `timeout` / MCP_TOOL_TIMEOUT / CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT; Codex `tool_timeout_sec`; Antigravity `timeoutSeconds` (-1 = off). The MCP tasks overview says: "Many clients and transport intermediaries impose timeouts that make this impractical beyond a few seconds."

**Spec impact proposed:** Set the portable ceiling for any single blocking tools/call to 50s or less. Human-approval waits use a handle + bounded long-poll tool. Generated client configs may raise timeouts, but correctness must not depend on that.

**Skeptic correction:** Defaults per the docs: Claude Code over HTTP has a 60s per-request timer to the first response byte, then a 5 min idle window reset by progress or response data, and a wall-clock limit of about 28h (MCP_TOOL_TIMEOUT). Codex is a fixed 60s with no progress reset (paused only during client elicitation). Antigravity is 180s per call. The Claude Code figures that a streamed SSE call can run to 5 min and that SSE headers count as the first byte are inferences from the docs ('first response byte', 'no response and no progress notification'), not explicit statements. Treat 'up to 5 min with SSE' as unverified and test it with a real client. The 50s portable ceiling is a sound design choice but a recommendation, not a documented limit.

<details><summary>Skeptic evidence</summary>

Each underlying default was re-confirmed in Q3c-Q3e. The 'SSE headers count as first byte' and '5 min with SSE opened immediately' conclusions appear in no primary source I fetched. The tasks overview line 'Many clients and transport intermediaries impose timeouts that make this impractical beyond a few seconds' is confirmed verbatim.

</details>

Sources: https://code.claude.com/docs/en/env-vars; https://learn.chatgpt.com/docs/config-file/config-reference; https://antigravity.google/docs/mcp?tab=cli; https://modelcontextprotocol.io/extensions/tasks/overview

### Q4a — Claude Code MAX_MCP_OUTPUT_TOKENS default and image support.

- **Verdict:** confirmed (confidence high)

"MAX_MCP_OUTPUT_TOKENS | Maximum number of tokens allowed in MCP tool responses (default: 25000). Claude Code displays a warning when output exceeds 10,000 tokens." "A successful text result longer than 50,000 characters from a tool without that annotation is saved to a file regardless of this variable." Per-tool override: `_meta["anthropic/maxResultSizeChars"]` up to "a hard ceiling of 500,000 characters"; "Tools that return image data are still subject to the token limit." Images: "When an MCP tool returns a PNG, JPEG, GIF, or WebP image, Claude sees the image inline... may be scaled down or compressed"; the original is saved to tool-results (v2.1.283+).

**Spec impact proposed:** Cap text tool output at 50,000 characters or less (or set anthropic/maxResultSizeChars). Return screenshots as `{type:"image",data:<base64>,mimeType:"image/png"}`, downscaled so they stay within the 25k-token budget.

Sources: https://code.claude.com/docs/en/env-vars; https://code.claude.com/docs/en/mcp

### Q4b — Codex and Antigravity output size limits and image support.

- **Verdict:** partially_correct (confidence medium)

Codex: `mcp_servers.<id>.tools.<tool>.output_token_limit` is a "Token budget for one MCP tool's output, before the standard 20% serialization allowance" (no default stated; it "overrides the model's default truncation budget"). Top-level `tool_output_token_limit` is a "Token budget for storing individual tool/function outputs in history." Codex code (core/src/mcp_tool_call.rs) passes images only if the model supports image input, else substitutes "<image content omitted because you do not support image input>"; structured_content and is_error pass through. Antigravity: the docs give no output limits or image handling.

**Spec impact proposed:** Always pair image content with a short text description and a file path, so clients that drop images still get usable output.

Sources: https://learn.chatgpt.com/docs/config-file/config-reference; https://raw.githubusercontent.com/openai/codex/main/codex-rs/core/src/mcp_tool_call.rs; https://antigravity.google/docs/mcp?tab=cli

### Q5a — Tool annotations (readOnlyHint, destructiveHint, openWorldHint) and which clients honour them.

- **Verdict:** new_info (confidence high)

Spec ToolAnnotations defaults: readOnlyHint false; destructiveHint true; idempotentHint false; openWorldHint true. "Clients should never make tool use decisions based on ToolAnnotations received from untrusted servers." Claude Code: `idempotentHint` lets it repeat a pending call once on a new connection; `readOnlyHint`: "the tool changes nothing. Claude Code also runs the tool's calls in parallel with other read-only calls." `_meta["anthropic/requiresUserInteraction"]: true` forces a prompt on every call. Codex code: `requires_mcp_tool_approval`: readOnly -> no approval; otherwise `destructive_hint.unwrap_or(true) || open_world_hint.unwrap_or(true)`. The `writes` mode "prompts for tools that aren't marked read-only". Antigravity: annotations not documented; "unconfigured MCP tools run in Ask mode".

**Spec impact proposed:** Set all four hints explicitly on every tool. Set openWorldHint:false on local-only tools; otherwise Codex `auto` mode prompts because of the default true. Mark idempotent tools so Claude Code can retry them. Consider anthropic/requiresUserInteraction on secret-vault tools.

Sources: https://modelcontextprotocol.io/specification/2026-07-28/schema; https://code.claude.com/docs/en/mcp; https://raw.githubusercontent.com/openai/codex/main/codex-rs/core/src/mcp_tool_call.rs; https://antigravity.google/docs/mcp?tab=cli

### Q5b — outputSchema and elicitation support in the clients.

- **Verdict:** partially_correct (confidence medium)

Spec: "Clients SHOULD validate structured results against this schema." Claude Code elicitation: "Claude Code displays an interactive dialog in the terminal"; it declares `elicitation: {form: {}, url: {}}` on 2026-07-28 connections and on 2025-11-25-and-older connections to user-configured stdio/sse/http/ws servers (v2.1.287+). Codex: rmcp_client.rs has an ElicitationClientService and an `Elicitation` enum (form plus an OpenAI-specific form), so elicitation is handled. Antigravity: not documented. How each client uses outputSchema was not found in the docs.

**Spec impact proposed:** Do not use MCP elicitation for human approval. It needs server-to-client requests (legacy) or MRTR (modern), and Antigravity support is unknown. Keep approvals in munshi's own UI/channel. outputSchema is optional: if you provide it, structuredContent must conform.

Sources: https://code.claude.com/docs/en/mcp; https://raw.githubusercontent.com/openai/codex/main/codex-rs/rmcp-client/src/rmcp_client.rs; https://modelcontextprotocol.io/specification/2026-07-28/server/tools

### Q6a — Official Rust SDK rmcp: version, license, cadence, breaking changes, axum support, client/child-process support, dependency weight.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** weakened

crates.io: max_version 3.12.0 (2026-11-26), license Apache-2.0, rust_version 1.88, edition 2024, about 56.4M downloads. Major versions: 1.0.0 2026-03-03, 2.0.0 2026-06-29, 3.0.0 2026-07-28. Nineteen releases from 3.0.0 to 3.12.0 in four months. README: "implements the stable MCP `2026-07-28` specification while remaining fully compatible with the `2025-11-25` release and earlier". "Migrating to 3.x? See the migration guide". Server: `StreamableHttpService` "is a Tower service — mount it on any router": `axum::Router::new().route_service("/mcp", service)`; `.with_json_response(true)`; `.with_legacy_session_mode(false)`. Config defaults: `allowed_hosts: ["localhost","127.0.0.1","::1"]`; `allowed_origins: vec![]`, which "disables Origin validation for backward compat" unless `enforce_origin_validation`; sse_keep_alive 15s. Client: feature `transport-child-process` (`TokioChildProcess`, process-wrap). Default features: base64, chrono, macros, server (schemars, rmcp-macros, pastey, uuid). HTTP server adds rand, http, http-body(-util), bytes, sse-stream, tokio-stream, tower-service. Core always pulls serde_json, tokio, futures, indexmap, tracing, sha2, jiff, unicode-normalization. axum is only a dev-dependency. Codex pins `rmcp = { git ..., version = "=3.6.0" }`.

**Spec impact proposed:** If adopting rmcp: pin an exact version (=3.x.y), wrap it behind a munshi-owned trait, enable only server + transport-streamable-http-server (+client, transport-child-process if needed), and turn on Origin enforcement explicitly. Budget for a major upgrade every ~3–4 months.

**Skeptic correction:** The core facts check out against crates.io and the repo: rmcp 3.12.0 (2026-11-26), Apache-2.0, rust_version 1.88, edition 2024, about 56.4M downloads, majors 1.0.0 2026-03-03, 2.0.0 2026-06-29, 3.0.0 2026-07-28. Omitted or misleading detail: StreamableHttpServerConfig defaults legacy_session_mode=true (it mints sessions) and json_response=false. The json_response doc reads 'When true and legacy_session_mode is false, the server prefers' a JSON body, so a plain application/json reply needs both settings. enforce_origin_validation is a builder method, not a field. Origin validation is off by default (allowed_origins empty), requests without an Origin header still pass, and allowed_hosts defaults to localhost, 127.0.0.1 and ::1. The 'nineteen releases in four months' and the dependency-weight breakdown were not independently counted. Codex pins rmcp 3.6.0 with default-features = false and a git rev.

<details><summary>Skeptic evidence</summary>

crates.io API: max_version 3.12.0, created 2026-11-26T14:58:07Z, Apache-2.0, rust_version 1.88, major release dates as stated. Workspace Cargo.toml: version 3.12.0, members include conformance, edition 2024. crates/rmcp/Cargo.toml: default = [base64, chrono, macros, server]; sha2, jiff, unicode-normalization, indexmap, futures are unconditional dependencies. tower.rs: defaults quoted above. README: 'implements the stable MCP 2026-07-28 specification' and remains compatible with 2025-11-25 and earlier. It names StreamableHttpService as a Tower service to mount on axum, and describes with_json_response(true) with fallback to SSE if a handler emits a notification first. Codex Cargo.toml line 496: rmcp git rev b11a40d..., version =3.6.0, default-features=false.

</details>

Sources: https://crates.io/api/v1/crates/rmcp; https://raw.githubusercontent.com/modelcontextprotocol/rust-sdk/main/Cargo.toml; https://raw.githubusercontent.com/modelcontextprotocol/rust-sdk/main/crates/rmcp/Cargo.toml; https://raw.githubusercontent.com/modelcontextprotocol/rust-sdk/main/README.md; https://raw.githubusercontent.com/modelcontextprotocol/rust-sdk/main/crates/rmcp/src/transport/streamable_http_server/tower.rs; https://raw.githubusercontent.com/openai/codex/main/codex-rs/Cargo.toml

### Q6b — Hand-roll a minimal tools-only server on axum versus rmcp; concrete compatibility risks of hand-rolling.

- **Verdict:** new_info (confidence medium) — decision-critical
- **Skeptic re-check:** weakened

Facts behind the risks: (1) Clients are in different eras: Codex defaults to initialize/2025-06-18; Claude Code v2 probes 2026-07-28 then falls back. (2) Fallback rule: "If the body is empty or is not a recognized modern JSON-RPC error, fall back to initialize". A modern error such as 404/-32601 ("modern servers ... unknown method") stops the fallback, so a legacy server that answers server/discover with -32601 can be misread as modern. (3) Cancellation semantics are opposite between eras (Q3a). (4) Modern adds server/discover, Mcp-Method/Mcp-Name validation with base64 `=?base64?...?=` decoding, resultType, ttlMs/cacheScope, -32020/-32021/-32022 codes. (5) Legacy MCP-Protocol-Version: missing -> assume 2025-03-26; unsupported -> 400. (6) JSON-RPC ids may be strings or numbers. (7) Origin 403, Host check. (8) Clients may POST JSON-RPC responses or notifications -> 202. rmcp ships both eras plus JSON responses and has a `conformance` workspace member.

**Spec impact proposed:** Recommendation: hand-rolling is viable and easy to test deterministically if scoped to the LEGACY era only (initialize + tools/list + tools/call + ping + 202 notifications, stateless, application/json or SSE). Add a hard rule: any POST whose MCP-Protocol-Version header is 2026-07-28, or whose body has no prior initialize and carries `_meta.io.modelcontextprotocol/protocolVersion`, gets HTTP 400 with an EMPTY body. That triggers spec-defined fallback to initialize. Never return -32601/-32022 to server/discover. Add CI interop tests against real clients plus the rmcp client. Revisit modern support (or switch to rmcp) when Codex enables mcp_2026_07_28 by default.

**Skeptic correction:** The spec facts hold: on HTTP a 400 whose body is empty or not a recognized modern JSON-RPC error makes the client fall back to initialize, while a recognized modern error (-32022 / -32020 / -32021) stops the fallback. A missing MCP-Protocol-Version is assumed to be 2025-03-26, an unsupported one gets 400, a bad Origin gets 403, and POST bodies are single messages (no batching) with 202 for notifications. The recommended hand-roll rule is plausible but not spec-mandated or tested here. The spec says the 400 body SHOULD be inspected and, if not a recognized modern error, the client falls back. It does not guarantee every client implementation does that (Claude Code v2's actual probe behaviour was not verified). Claiming a legacy-only hand-roll is 'viable' is a judgement call. Also for 2025-11-25 a legacy server may return 405 for GET and DELETE, and an unknown or missing session ID is a 400/404 only if the server issues sessions.

<details><summary>Skeptic evidence</summary>

2026-07-28 streamable-http Backward Compatibility: 'If the body is empty or is not a recognized modern JSON-RPC error, fall back to initialize'. Versioning page compatibility matrix: Dual-era client with a Legacy server 'works' via fallback; Legacy client with a Modern-only server fails with 400. 2025-11-25 transports confirm: single JSON-RPC message per POST, request answered with SSE or application/json, notification/response gets 202, GET may return 405, DELETE may return 405, Origin 403. 2026-07-28 also says a modern server should return 405 for GET/DELETE.

</details>

Sources: https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http; https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning; https://raw.githubusercontent.com/openai/codex/main/codex-rs/rmcp-client/src/protocol_mode.rs; https://raw.githubusercontent.com/modelcontextprotocol/rust-sdk/main/Cargo.toml

### Q7a — ACP current protocol version and core methods.

- **Verdict:** confirmed (confidence high)

Schema `ProtocolVersion`: "type": "integer", "format": "uint16"; "This version is only bumped for breaking changes." Docs examples use `1`. Negotiation: "If the Agent supports the requested version, it MUST respond with the same version." schema/v1/meta.json `"version": 1`. agentMethods: initialize, authenticate, session/new, session/load, session/set_mode, session/set_config_option, session/prompt, session/cancel, session/list, session/delete, session/resume, session/close, logout. clientMethods: session/request_permission, session/update, fs/write_text_file, fs/read_text_file, terminal/create, terminal/output, terminal/release, terminal/wait_for_exit, terminal/kill, elicitation/create, elicitation/complete. protocolMethods: `$/cancel_request`. Overview: baseline agent methods are initialize, authenticate, session/new, session/prompt; baseline client method is session/request_permission; fs/* and terminal/* are optional behind clientCapabilities. Rust SDK README: "Protocol v2 (in Preview)".

**Spec impact proposed:** Target ACP protocolVersion 1. As the ACP client, munshi must implement session/request_permission and session/update. It implements fs/* and terminal/* only if it advertises them; recommend advertising fs:false/terminal:false at first.

Sources: https://raw.githubusercontent.com/agentclientprotocol/agent-client-protocol/main/schema/v1/schema.json; https://raw.githubusercontent.com/agentclientprotocol/agent-client-protocol/main/schema/v1/meta.json; https://agentclientprotocol.com/protocol/overview; https://agentclientprotocol.com/protocol/initialization; https://raw.githubusercontent.com/agentclientprotocol/rust-sdk/main/README.md

### Q7b — How MCP servers are passed in session/new (stdio always; http/sse behind agent capabilities).

- **Verdict:** confirmed (confidence high)

Schema McpServer anyOf: http (`"type":"http"`, "Only available when the Agent capabilities indicate `mcp_capabilities.http` is true"), sse (`"type":"sse"`), stdio ("All Agents MUST support this transport", no `type`). McpServerHttp required: ["name","url","headers"], with headers an array of HttpHeader {name, value}. McpServerStdio required: ["name","command","args","env"], with command an "Absolute path to the MCP server executable" and env an array of EnvVariable {name, value}. McpCapabilities {http: bool default false, sse: bool default false}, under agentCapabilities.mcpCapabilities. session/new params: cwd, mcpServers. session/load requires `loadSession`; resume/close require sessionCapabilities.

**Spec impact proposed:** Use exact JSON: `{"type":"http","name":"munshi","url":"http://127.0.0.1:PORT/mcp","headers":[{"name":"Authorization","value":"Bearer …"}]}` when mcpCapabilities.http is true. Otherwise use `{"name":"munshi","command":"/abs/path/munshi-mcp-bridge","args":[],"env":[{"name":"MUNSHI_MCP_TOKEN","value":"…"}]}`.

Sources: https://raw.githubusercontent.com/agentclientprotocol/agent-client-protocol/main/schema/v1/schema.json; https://agentclientprotocol.com/protocol/session-setup

### Q7c — Token usage is part of ACP.

- **Verdict:** partially_correct (confidence high)

Stable v1 SessionUpdate includes `usage_update`: "Context window and cost update for the session." UsageUpdate requires used ("Tokens currently in context") and size ("Total context window size in tokens"), with optional cost. Stable PromptResponse has only `stopReason` and `_meta`. In schema.unstable.json, PromptResponse has `usage`, and `Usage` is "**UNSTABLE** ... may be removed or changed at any point. Token usage information for a prompt turn" (totalTokens, inputTokens, outputTokens, thoughtTokens, cachedReadTokens…).

**Spec impact proposed:** Treat per-turn token accounting as optional or unstable. Record usage_update (context used/size/cost) when sent. Do not require per-turn input/output tokens from ACP agents.

Sources: https://raw.githubusercontent.com/agentclientprotocol/agent-client-protocol/main/schema/v1/schema.json; https://raw.githubusercontent.com/agentclientprotocol/agent-client-protocol/main/schema/v1/schema.unstable.json

### Q7d — Rust crate agent-client-protocol (version, license, maturity) versus hand-rolled JSON-RPC types.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

crates.io agent-client-protocol: max 5.6.1 (2026-11-25), Apache-2.0, 95 versions, about 6.8M downloads, repo agentclientprotocol/rust-sdk. Majors: 1.0.0 2026-06-24, 2.0.0 2026-07-23, 3.0.0 2026-10-06, 5.0.0 2026-11-02 (five majors in about five months). 5.6.1 deps include agent-client-protocol-schema =1.22.0, anyhow, futures, futures-concurrency, serde, serde_json, tracing, uuid, rustc-hash. Schema crate agent-client-protocol-schema 1.22.0 (2026-11-23, Apache-2.0) is still in 1.x. README: crates for Client/Agent/Proxy/Conductor roles; "Protocol v2 (in Preview)"; `Client.v1()` selects stable v1.

**Spec impact proposed:** Prefer depending only on `agent-client-protocol-schema` (pinned) for serde types, with a hand-rolled ~newline-JSON-RPC stdio loop for deterministic tests. Avoid the high-churn `agent-client-protocol` runtime crate, or pin it exactly if used.

Sources: https://crates.io/api/v1/crates/agent-client-protocol; https://crates.io/api/v1/crates/agent-client-protocol-schema; https://crates.io/api/v1/crates/agent-client-protocol/5.6.1/dependencies; https://raw.githubusercontent.com/agentclientprotocol/rust-sdk/main/README.md

### Q8a — A tiny stdio-to-HTTP bridge binary is a standard approach; stdout must carry only JSON-RPC.

- **Verdict:** confirmed (confidence high)

Spec stdio (2026-07-28 and 2025-11-25): "Messages are delimited by newlines, and MUST NOT contain embedded newlines." "The server MUST NOT write anything to its stdout that is not a valid MCP message." "The server MAY write UTF-8 strings to stderr for any logging". "Servers SHOULD exit promptly when their standard input is closed". Modern stdio cancellation: "the client MUST send a notifications/cancelled". Dual-era stdio clients probe with `server/discover` first. A widely used bridge exists: npm `mcp-remote` 0.17.2, MIT, "Remote proxy for Model Context Protocol, allowing local-only clients to connect to remote servers". Claude Code stdio: 30-minute idle window and "Stdio and WebSocket servers have no per-request timer". Claude Code "can skip asking a stdio server for 7 days". Codex stdio goes modern only with CODEX_MCP_PROTOCOL_VERSION=2026-07-28.

**Spec impact proposed:** The bridge is a pure line-oriented pass-through: read stdin lines, POST each to 127.0.0.1 with the bearer token, write responses/SSE `data:` payloads as single lines to stdout, and log only to stderr. Map notifications/cancelled to aborting the HTTP request. Exit on stdin EOF. Make it era-agnostic, i.e. forward server/discover and initialize unchanged. Note that stdio gets more lenient Claude Code timeouts.

Sources: https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio; https://modelcontextprotocol.io/specification/2025-11-25/basic/transports; https://registry.npmjs.org/mcp-remote/latest; https://code.claude.com/docs/en/env-vars; https://raw.githubusercontent.com/openai/codex/main/codex-rs/rmcp-client/src/protocol_mode.rs

## Recommendations from this track

- Rewrite the MCP section around eras. Current = 2026-07-28 (stateless). Legacy = 2025-11-25 and earlier (initialize). Make the server legacy-era first: Codex defaults to initialize with 2025-06-18, and Claude Code falls back to legacy when a modern probe gets a 4xx with an empty or non-modern body.
- Do not let one tools/call block on human approval. Return an approval handle immediately and expose a bounded long-poll tool (wait 50s or less) plus a status tool. Default timeouts are 60s (Codex tool_timeout_sec; Claude Code HTTP first-byte timer), 180s (Antigravity) and a 5-minute idle window (Claude Code HTTP).
- Still generate client configs with generous timeouts as defence in depth: Claude Code .mcp.json per-server "timeout" in ms; Codex tool_timeout_sec; Antigravity timeoutSeconds.
- For any call that may run past a few seconds, answer with text/event-stream immediately (headers flushed, X-Accel-Buffering: no), send SSE comment keep-alives, and send notifications/progress when a progressToken is present.
- Make cancellation era-aware. Legacy: a disconnect is NOT a cancel; notifications/cancelled is. Modern HTTP: closing the stream IS a cancel. Approval state must live in the daemon's durable store, independent of the HTTP request.
- Set explicit tool annotations on every tool: readOnlyHint, destructiveHint, idempotentHint, openWorldHint=false for local tools. Codex treats a missing destructiveHint/openWorldHint as true and prompts. Claude Code uses readOnlyHint for parallelism and idempotentHint for retry.
- Security: bind 127.0.0.1, require the bearer token with a constant-time compare, validate Host (127.0.0.1:port / localhost:port), and 403 any present Origin not on the allowlist. Serve no OAuth .well-known metadata. If using rmcp, call enforce_origin_validation, because rmcp's Origin check is off by default.
- Keep text results to 50,000 characters or less (Claude Code persists larger results to a file; MAX_MCP_OUTPUT_TOKENS default 25000). Return screenshots as downscaled PNG/JPEG image content plus a text fallback with the file path, because Codex drops images for models without image input.
- If rmcp is adopted, pin it exactly (=3.x.y; Codex itself pins =3.6.0 from git) and isolate it behind a munshi trait. It has had three major versions in 2026. For ACP, depend on the pinned agent-client-protocol-schema types rather than the fast-moving agent-client-protocol runtime (five majors since June 2026).
- Pass munshi's MCP server to ACP agents as {type:"http",name,url,headers:[{name:"Authorization",value:"Bearer …"}]} only when agentCapabilities.mcpCapabilities.http is true. Otherwise pass the stdio bridge with an absolute command path and env as an array of {name,value}.

## Open questions left by this track

- Which MCP revision does Antigravity CLI negotiate, and does it support images, elicitation, tool annotations, progress notifications or output limits? Its MCP docs (tab=cli) cover none of these. Test empirically.
- Does Antigravity expand environment variables inside `headers` in mcp_config.json? Not documented. This decides whether a per-run token needs a config rewrite on every run.
- Which protocol revision does Claude Code's v1 runtime (TS SDK 1.x) send in initialize? The docs do not name it.
- Does Claude Code attach a progressToken to tools/call requests? Without one, the server cannot send progress notifications to reset the 5-minute HTTP idle window. Docs do not say whether SSE comment keep-alives count as activity.
- Does Codex reset tool_timeout_sec on progress notifications? No such logic was found in codex-rs/rmcp-client/src/rmcp_client.rs (searched for 'progress': no matches), and the docs say nothing.
- When a client gets 401 from munshi's static-bearer server, does it start OAuth discovery? Codex `auth` defaults to `oauth` as a fallback. The exact behaviour of each client is unverified.
- The extension client matrix page rendered with empty cells, so per-client Tasks support could not be read from it. Claude Code's own docs confirm tasks support on 2026-07-28 (v2.1.304+).
- Which agent the daemon drives over ACP, and whether it advertises mcpCapabilities.http, was not specified and could not be checked.
- The default per-tool output truncation budget in Codex for MCP tools is not stated in the config reference ('overrides the model's default truncation budget').

## Gaps the skeptic found

- Q2 (auth) not covered by the findings. Spec 2025-11-25 authorization: 'Authorization is OPTIONAL for MCP implementations'. HTTP transports SHOULD follow the OAuth spec, but a static bearer is not forbidden. The server must not serve /.well-known/oauth-protected-resource or WWW-Authenticate resource_metadata hints unless it wants clients to start OAuth. Client config shapes: Claude Code .mcp.json {"type":"http","url":...,"headers":{"Authorization":"Bearer ${VAR}"}} (env expansion supported; a url entry without type is read as stdio, which is a config error); `claude mcp add --transport http --header "Authorization: Bearer ..."`. Codex config.toml mcp_servers.<id>: bearer_token_env_var, http_headers, env_http_headers. Antigravity CLI mcp_config.json: serverUrl plus headers {"Authorization":"Bearer ..."}; remote servers must use Streamable HTTP; legacy SSE and the httpUrl field are not supported; it auto-runs OAuth/PKCE via CIMD or DCR for servers that support it, which a static-bearer server should avoid triggering.
- Q4 (output limits, images) not covered. Claude Code: MAX_MCP_OUTPUT_TOKENS default 25000, warning above 10,000 tokens, text results over 50,000 characters are saved to a file, tools may declare anthropic/maxResultSizeChars, and image content is still subject to the token variable. Codex and Antigravity output limits and image handling: not documented on the pages fetched (Antigravity page says nothing about output size or image content).
- Q5 (annotations, outputSchema, elicitation) not covered by the findings. The Antigravity MCP page does not mention annotations, elicitation or progress. The 2026-07-28 changelog notes that elicitation moves to MRTR (InputRequiredResult) and that notifications/elicitation/complete is removed. Roots, Sampling and Logging are Deprecated in 2026-07-28. Not verified: whether Claude Code or Codex honour readOnlyHint/destructiveHint/openWorldHint or outputSchema.
- Q1 details not covered: 2025-11-25 transports say GET must return text/event-stream or 405, DELETE may return 405, the POST client Accept header lists both application/json and text/event-stream, and the body must be a single JSON-RPC message (batching not allowed). The changelog for 2025-11-25 says input-validation errors should be tool execution errors (isError) rather than protocol errors, and 2026-07-28 says servers SHOULD return tools/list in deterministic order and requires ttlMs/cacheScope on tools/list results (modern era only). I did not verify tools/list pagination optionality, ping's legacy requirement text, or the initialize result field list.
- ACP (Q7) details not in the findings, verified. Protocol version is a single integer, currently 1 (docs under /protocol/v1/; examples use protocolVersion 1), and the agent must reply with the same version if it supports it, else its latest. Methods: agent side initialize, authenticate, session/new, session/prompt, optional session/load (needs loadSession capability), session/set_mode, logout, and session/cancel as a notification. Client side session/request_permission (baseline), fs/read_text_file and fs/write_text_file, terminal/create|output|release|wait_for_exit|kill, elicitation/create, and the session/update notification. mcpServers entries in session/new: stdio {name, command (absolute path), args, env[{name,value}]}; http {type:"http", name, url, headers[{name,value}]} requires agentCapabilities.mcpCapabilities.http; sse {type:"sse", ...} requires mcpCapabilities.sse (deprecated by MCP). Token usage is in the protocol as a session/update 'usage_update' variant {used, size, cost{amount,currency}?}, optional for agents, and is not in the session/prompt response, which carries only stopReason.
- rmcp Q6 details not covered: the rmcp client with transport-child-process (process-wrap) was not verified beyond the Cargo.toml feature listing. Alternatives to rmcp were not researched. Axum is not a rmcp dependency (hyper/tower-service/http are). The ACP rust-sdk offers an agent-client-protocol-rmcp integration crate.
- Q8 (stdio-to-HTTP bridge) not covered. The only thing verified is the stdio transport rule in 2025-11-25: the server MUST NOT write anything to stdout that is not a valid MCP message, messages are newline-delimited with no embedded newlines, and stderr may carry logs. Note Antigravity CLI docs say remote servers must use Streamable HTTP, so Claude Code, Codex and Antigravity all support HTTP and a bridge is only a fallback.
- Claude Code behaviours that affect the design: v2 runtime is the default on recent versions and probes modern first (MCP_PROTOCOL_NEGOTIATION=legacy disables); per-server `timeout` in .mcp.json is a hard wall-clock limit not extended by progress; values below 1000 are ignored.
