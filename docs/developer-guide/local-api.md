# The local API (`/api/v1`)

> **Status:** the milestone M2 subset is implemented in `daromadar-console`. The daemon that serves it, and the
> `daromadar` commands that call it, are planned (available from milestone M2). The web console pages, sessions and
> live event streams arrive with milestone M7.

The `daromadar` command talks to the running daemon over a small JSON API on your own machine,
`http://127.0.0.1:3939/api/v1`. [Spec 09](../../specs/09-CONSOLE-CLI-AND-API.md) defines it; this page explains the
part that exists.

## Who can call it

- It listens only on a loopback address (`127.0.0.1` by default). `console.listen` with any other address is a
  configuration error, and the listener is checked again when it starts serving (spec 14 INV-15).
- The `Host` header must be `127.0.0.1:<port>`. `localhost:<port>` and `[::1]:<port>` are redirected there with
  `308`; any other value, or none, gets `421 Misdirected Request`. This stops DNS-rebinding attacks from web pages.
- Every route except `GET /api/v1/health` needs `Authorization: Bearer <token>`, where the token is the content of
  `<data>/local-api.token` (`dmd1_` followed by 43 base64url characters). The daemon compares its SHA-256 with the
  hash of that file and checks the row's integrity MAC before the console accepts it (spec 14 INV-22). A token that is
  missing, malformed, unknown, revoked or expired gets `401 unauthenticated`. A cookie alone is never enough.
- A request body must be `Content-Type: application/json` (otherwise `415`) and at most `console.max_body_size`
  (default `"1MiB"`, otherwise `413`). Request bodies refuse unknown keys.

## Routes at M2

| method and path | answer |
|---|---|
| `GET /api/v1/health` | `{"status":"starting\|ok\|degraded\|stopping"}`; a development build adds `"dev_build":true` |
| `GET /api/v1/meta` | daemon version, API version 1, schema versions, boot id, your workspace, the console URL, `dev_build` |
| `POST /api/v1/runs` | starts a run: `{"prompt": "…"}`; send a fresh `Idempotency-Key` so a retry never starts two runs (201, then 200) |
| `GET /api/v1/runs` | runs, newest first; filters `status`, `origin`, `provider`, `since_ms`; pages with `limit` (1–200, default 50) and `cursor` |
| `GET /api/v1/runs/{id}` | the run with its attempts, open question, `wait` (what it waits on), its newest 100 notifications and artifacts |
| `GET /api/v1/runs/{id}/transcript` | rows after `after_seq`, at most `limit` (default 200), and `next_after_seq` for the next call |
| `GET /api/v1/runs/{id}/tool-calls`, `…/usage` | the call ledger, the token usage |
| `POST /api/v1/runs/{id}/cancel` | `202` with the run |
| `POST /api/v1/runs/{id}/resume` | `202` with the run, after the consecutive-error breaker stopped it; `409 not_resumable` otherwise |
| `POST /api/v1/runs/{id}/answer` | `{"question_id","text"}` answers the open question (`question_id` is `open_question.question_id`); `409 no_open_question` for any other id |
| `GET /api/v1/approvals`, `GET /api/v1/approvals/{id}` | approval cards (`state=pending` by default) |
| `POST /api/v1/approvals/{id}/decision` | `{"decision","feedback","expected_call_digest"}`; `deny` needs `feedback`; `allow_for_run` and `always_allow_scoped` get `422 decision_not_offered` until milestone `m4-policy` |

## Errors

Every error answer is `{"error":{"code","message","error_id","details"}}`. The message is a fixed text for the code;
no submitted value, secret or prompt text ever appears in it. `details` names a field (`validation_failed`), a
conflict kind (`conflict`), a milestone (`decision_not_offered`) or a dependency (`unavailable`). The codes and their
HTTP statuses are spec 09 §7.1's; `daromadar_console::wire::ErrorCode` lists them.

## Testing against the fakes

`daromadar_console::test_util` (feature `test-util`, a dev-dependency only) has `FakeConsole`: a router over
in-memory services with a fixed workspace, a simulated clock and one issued token. Drive it with
`tower::ServiceExt::oneshot`; no socket is opened.

```rust
use daromadar_console::test_util::FakeConsole;
use tower::ServiceExt;

let app = FakeConsole::new();
let req = axum::http::Request::get("/api/v1/runs")
    .header("host", "127.0.0.1:3939")
    .header("authorization", app.bearer())
    .body(axum::body::Body::empty())?;
let resp = app.router().oneshot(req).await?;
assert_eq!(resp.status(), 200);
```

`FakeServices` records every call (`calls()`), lets a test fail the next one (`fail_next`) and follows the rules of
the real services: the first approval decision wins, `resume` works only on a run waiting on `resume:{n}`, `answer`
only for the open question, and Allow decisions are refused while its vault is sealed.
