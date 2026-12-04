# daromadar-mcp

The Model Context Protocol (MCP) server that the vendor CLIs (`claude`, `codex`, `agy`) connect to for daromadar's tools. It listens on 127.0.0.1 only, checks a fresh bearer token for every model turn, and hands each call to the dispatcher.

- **Status:** in progress in milestone M2 ([spec 11 §3.4](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). The configuration, the perimeter, bearer verification with its cache, canary bearers, the revocation callbacks, the response guard and the listener exist. The rmcp server behind the perimeter, the tool backend, result encoding, the in-flight call registry, deadlines and the replay tests follow in the next M2 package. `testdata/probes/` holds the scrubbed request logs of build step P (Claude 2.1.332 in `claude-2.1.332/`, the rmcp self-test in `rmcp-3.12.0/`; spec 16 §13), which the replay tests use.
- **Defined by:** [spec 16](../../specs/16-MCP-SERVER-AND-TOOLS.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 26).
- **Kind:** lib (a daromadar runtime library that may do I/O).
- **Licence:** MIT OR Apache-2.0.

## What is here

| module | contents | spec |
|---|---|---|
| `config` | `McpConfig`, the `[mcp]` table of `daromadar.toml`, and its boot checks | 16 §10 |
| `perimeter` | the perimeter checks 1 to 11, the legacy-era refusal, `router` | 16 §2.3, §3.1, §3.2 |
| `auth` | `AuthCache`, `AuthContext`, `Principal`, `TokenKey`, the constant-time compare | 16 §4.2 |
| `canary` | `McpCanaryTokens`, in-memory bearers for the canary self-test | 16 §4.2a |
| `watch` | `McpAttemptWatch`, the runtime's revocation callbacks (`AttemptRevocations`) | 16 §4.3 |
| `guard` | the response guard, `InflightHooks` (what the perimeter tells the in-flight registry), `RequestInstance` | 16 §8.1 |
| `sdk` | the SDK seam: `McpServer`, `McpBackend`, `McpToolCall`, `McpCallOutcome`, `RequestMeta`, `Era`, `JsonRpcId` | 16 §2.4 |
| `server`, `system` | `McpHttpServer::start`, `McpHandle` (with `shutdown`), `McpEndpoint`, `McpServerParts`, `McpError` | 16 §2.1, §2.4, §8.1 |

### The perimeter

Every request passes these checks in order, before any MCP SDK code sees it; the first failure answers:

1. The path is exactly `/mcp`; anything else, `/.well-known/oauth-*` included, gets 404.
2. The method is `POST`; anything else gets 405 with `Allow: POST`.
3. `Host` is `127.0.0.1:<port>` or `localhost:<port>`; anything else gets 403 (`forbidden host`).
4. No `Origin` header, or one that is byte-equal to an entry of `mcp.allowed_origins` (empty by default); anything else gets 403 (`forbidden origin`).
5. `Authorization: Bearer <token>`: a live canary bearer, or a turn token that the runtime's `TurnCredentials` confirms. Every failure gets the same 401 with `WWW-Authenticate: Bearer error="invalid_token"` and an empty body; an unreachable credential store gets 503.
6. `Content-Type` is `application/json` (parameters allowed), else 415.
7. The body is at most `mcp.max_request_size`, read with a hard limit, else 413.
8. and 9. The body is one JSON value: an array (batch) gets 400 with JSON-RPC −32600, invalid JSON 400 with −32700.
10. A notification or a response gets 202 with an empty body; `notifications/cancelled` is passed to the in-flight registry first.
11. Otherwise the request is forwarded with its `AuthContext`, `RequestMeta` and `RequestInstance` in the extensions, and without its `Authorization` and `Mcp-Session-Id` headers.

Until milestone M2b only the modern protocol era (2026-07-28) is served. A request of the legacy era (an `initialize`, a request whose `MCP-Protocol-Version` header names another revision, or one that names no revision at all) gets 400 with JSON-RPC −32600 `unsupported MCP-Protocol-Version` and is never forwarded. Claude 2.1.332 uses the modern era.

Every response carries `Cache-Control: no-store`, and none carries `Mcp-Session-Id`. Refusals log a reason code only, never a header or a body.

### Bearers and revocation

`AuthCache` keeps positive lookups only, for at most `mcp.auth_cache_ttl` (5 s), up to `mcp.auth_cache_entries` (256, least recently used evicted). It compares the stored hash in constant time and checks the expiry against the injected clock. `McpAttemptWatch` drops the entries of an attempt or a run as soon as the runtime reports it ended, and cancels its in-flight calls through `InflightHooks`; a lookup that ran across such a report is answered but not cached. Canary bearers live in memory only, one per provider, until their guard is dropped or they expire; they never reach the cache or the store, and nothing under them is ever dispatched. The hash of an ended canary bearer is kept until the process exits, so it gets 401 from the registry and is never looked up either.

### Shutdown

`McpHandle::shutdown` ends every canary bearer and stops accepting connections. Open connections and calls in flight get `mcp.shutdown_grace` to finish. After that every call still in flight is cancelled with `Shutdown`, also one whose connection already closed, and a connection still open is dropped. When every connection closed and no call is in flight, it returns without waiting out the grace.

### Configuration

`McpConfig::validate` runs spec 16 §10's checks on `[mcp]`: the bind host must be the literal `127.0.0.1` (port 0 means a port chosen at boot), `client_timeout` at least 120 s, `auth_cache_ttl` at most 60 s, `init_gate_wait` from 1 s to 10 s, and `shutdown_grace` below `daemon.shutdown_grace`. `sse_keep_alive` and `progress_interval` are refused until M2b. `McpConfig::max_call_ms` is the derived server-side call bound, `client_timeout − 60 s`. Errors name the key and the rule, never the value.

## Working on this crate

Read [spec 16](../../specs/16-MCP-SERVER-AND-TOOLS.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-mcp --lib`; they drive the router with `tower::ServiceExt::oneshot`, without a socket. The shared fakes (`FakeCredentials`, which follows spec 16 §4.2's lookup rules over scripted rows and attempt gates, `RecordingHooks` and the recording inner service) are in `src/test_support.rs`. The red-team tests SEC-NET-01 to SEC-NET-04 and SEC-NET-11 are in `src/redteam/net.rs`. Binding the listener is the only operating-system access, in `src/system.rs`.
