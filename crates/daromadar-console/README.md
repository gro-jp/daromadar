# daromadar-console

The local web console on 127.0.0.1 (runs, approvals, memory review, vault handles, policies, analytics) and the `/api/v1` HTTP API that the `daromadar` CLI uses. Pages are rendered on the server with Maud and updated live with HTMX and server-sent events.

- **Status:** the `/api/v1` subset of milestone M2 is implemented (planned (available from milestone M2) for users: the daemon that serves it lands later in M2). The web pages, sessions and live streams arrive in milestone M7 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)).
- **Defined by:** [spec 09](../../specs/09-CONSOLE-CLI-AND-API.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 30).
- **Kind:** lib (a daromadar runtime library that may do I/O).
- **Licence:** MIT OR Apache-2.0.

## What is here (milestone M2)

The crate never touches the database. Every datum comes through its service traits, which `daromadar-daemon` implements, so the crate depends on `daromadar-types` only and all of its tests run in the fast tier on in-memory fakes.

| module | contents |
|---|---|
| `router()` | the axum router: Host guard, security headers, body cap, request tracing, bearer layer, the M2 routes |
| `serve()` | serves the router on a loopback listener the daemon bound, until shutdown |
| `config` | `ConsoleConfig` (`[console]`) and `ApiConfig` (`[api]`); a non-loopback `console.listen` is refused |
| `services` | `RunService`, `ApprovalService`, `LifecycleService`, `AuthStore`, `Caller`, `ServiceError` |
| `auth::token` | the local API token: format `dmd1_` + 43 base64url characters, `token_hash` = SHA-256 of that text |
| `wire` | the request and response shapes, shared with the CLI |
| `test_util` | `FakeServices`, `FakeAuthStore`, `FakeConsole` (feature `test-util`, never in a shipped build) |

Routes at M2 (spec 09 §7.2): `GET /api/v1/health` (no token; `"dev_build": true` only in a development build), `GET /api/v1/meta`, `POST` and `GET /api/v1/runs`, `GET /api/v1/runs/{id}`, `…/transcript`, `…/tool-calls`, `…/usage`, `POST …/cancel`, `…/resume`, `…/answer`, `GET /api/v1/approvals`, `GET /api/v1/approvals/{id}`, `POST /api/v1/approvals/{id}/decision`. Until `m4-policy` the decisions `allow_for_run` and `always_allow_scoped` get 422 `decision_not_offered`.

Rules every request meets, in order: the `Host` header must be `127.0.0.1:<port>` (`localhost` and `[::1]` get a 308 redirect there, anything else 421); every answer carries the security headers of spec 09 §2.2; every route except health needs `Authorization: Bearer <local-api.token>`, checked against the token row the daemon verified (spec 14 INV-22); a body must be `application/json` (415 otherwise) and at most `console.max_body_size` (413). Error answers have a fixed message per code and never echo a submitted value.

The developer guide chapter [The local API](../../docs/developer-guide/local-api.md) explains the routes, the error codes and how to test against the fakes.

## Working on this crate

Read [spec 09](../../specs/09-CONSOLE-CLI-AND-API.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` (router tests in `src/tests.rs`) and run with `cargo nextest run -p daromadar-console --lib`.
