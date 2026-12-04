# 09 — Console, CLI and API

This spec defines the two human surfaces of daromadar v1 and the API they share. `daromadar-console` serves
the loopback web console (Axum + Maud + HTMX 2 + SSE) and the versioned JSON + SSE API under `/api/v1`.
`daromadar-cli` is the `daromadar` binary, and this spec is the single list of its commands (brief §13): commands
whose behaviour another spec owns appear here with their flags, daemon requirement and exit codes, and point to that
spec. Every subcommand marked `api` in §9.3 is a client of `/api/v1`; the setup, operations and offline-verification
commands (`no`) work without a running daemon. There are no chat integrations (D1). `/api/v1` is designed so that a
future mobile client can use it without breaking changes.

---

## 1. Scope, crates and module layout

| crate | depends on (normal deps) | never depends on |
|---|---|---|
| `daromadar-console` | `daromadar-types`, axum, tower, tower-http (adds the `sensitive-headers` feature, §2.2), maud (`axum` feature), serde, serde_json, sha2, base64, zeroize, async-trait, thiserror, tokio (`net`, `sync`, `time`), tracing | any adapter crate (`*-pg`, `*-redb`, `daromadar-store-pg`), `daromadar-runtime` internals, engine crates |
| `daromadar-cli` | workspace crates: exactly `daromadar-types`, `daromadar-console` (only for the `wire` module: DTOs + SSE decoder), `daromadar-daemon` (for `serve` and every offline command through `daromadar_daemon::offline`, below) and, optional and enabled only by feature `scripted-cli`, `daromadar-providers` (module `daromadar_providers::scripted`, for the `daromadar-scripted-cli` binary target, `required-features = ["scripted-cli"]`, spec 11 §3.4 and decision 7); this is the set spec 00 §2 row 32 allows (spec 00 also permits adapter crates under rule R5; this spec uses none directly). Feature `age` (in `default`) forwards `daromadar-daemon/age`, which enables tijori-core's optional `age` feature for `backup create` encryption and `restore` (spec 04, spec 10); external: clap, reqwest (the workspace line of spec 00: no default features, `rustls-no-provider`, `json`, `stream`; plain HTTP to loopback only), rustls (the workspace line: `ring` provider, no aws-lc-rs; used only by `system::tls`, below), rpassword, tokio, serde_json, jiff | `daromadar-audit`, `daromadar-policy`, `daromadar-store-pg` and every other library crate directly (they are reached only through `daromadar-daemon`); `daromadar-providers` in any build without `scripted-cli` |

The offline commands (spec 10's `init`, `doctor`, `db`, `service`, `backup`, `restore`, `uninstall`, `infra`,
`config upgrade`, and this spec's `audit verify`, `audit pubkey` (without `--repin`), `policy check --file`, the offline terms
acknowledgement of §9.6 and the owner-role step of `audit purge --physical`, §9.3.7, which also needs the running
daemon for its second half) call library functions in `daromadar_daemon::offline`, for example
`offline::audit_verify(&Dirs, &DaromadarConfig, AuditVerifyArgs) -> Result<Vec<VerifyReport>, OfflineError>` (spec 08
§8 verifier; one report per chain, because `--all` verifies every workspace's chain) and `offline::policy_check_file(&Path) -> Result<PolicyCompileReport, OfflineError>` (spec 07 §9.2). The
daemon crate is the composition root and already depends on `daromadar-audit`, `daromadar-policy` and
`daromadar-store-pg`, so the CLI needs no direct edge to them. The hidden hook command of §9.3.8 calls
`daromadar_providers::agy::hook::decide` through a re-export in `daromadar-daemon` in the same way, and touches no
other part of the daemon crate.

The console never touches the database. All data comes through the service traits in §6. `daromadar-daemon` (the
composition root) implements those traits by delegating to `daromadar-runtime`, `daromadar-policy`,
`daromadar-memory`, `tijori-core`, `daromadar-audit` and `daromadar-otel`. This keeps the console crate testable
with in-memory fakes and inside the fast tier.

```
crates/daromadar-console/
  src/lib.rs            #![forbid(unsafe_code)]; pub fn router(), pub async fn serve()
  src/config.rs         ConsoleConfig (+ validation: loopback only)
  src/services.rs       Caller, ServiceError, service traits (§6)
  src/auth/             password.rs, session.rs, csrf.rs, reauth.rs, token.rs, layer.rs
  src/http/             host_guard.rs, headers.rs, errors.rs, fragment.rs (HX-Request handling)
  src/pages/            layout.rs + one module per page (§5); partials only through maud::html!
  src/api/              v1 handlers, one module per resource group (§7)
  src/sse/              feed.rs (resume/lag algorithm), html.rs, json.rs
  src/wire/             DTOs (serde), ApiError, sse::Decoder — the only module the CLI uses
  src/assets.rs         include_bytes! of vendored files + SRI constants
  assets/               htmx.min.js, htmx-ext-sse.js, app.css, VENDORED.toml
  src/test_util.rs      #[cfg(any(test, feature = "test-util"))] FakeServices, FakeAuthStore, FakeFeed
                        (feature `test-util` is in spec 00's TEST_FEATURES, so R8 keeps it off shipped builds)
crates/daromadar-cli/
  src/main.rs           fn main() -> std::process::ExitCode { system::tls::install_ring_provider() /* spec 00 §13;
                        Err is fatal: message on stderr, exit 1 */; daromadar_cli::entry() }
  src/lib.rs            Cli (clap derive), run(cli, &mut dyn Io, &dyn ApiClient) -> Result<Outcome, CliError>
  src/client.rs         ApiClient trait + HttpApiClient (reqwest) + reconnecting SSE reader
  src/render/           human tables, JSON/NDJSON writers, terminal sanitiser
  src/cmd/              one module per command group (§9)
  src/system.rs         the only module allowed to spawn processes / read env / read TTY passwords; also holds
                        `system::tls::install_ring_provider() -> Result<(), TlsInitError>` (runs
                        `rustls::crypto::ring::default_provider().install_default()`, spec 00 §13)
```

reqwest is built with `rustls-no-provider`, so `HttpApiClient` construction fails while no rustls provider is
installed, even though the CLI only speaks plain HTTP to loopback. `main` therefore installs the ring provider before
`entry()` runs any command. `serve` runs inside the same process and does not install the provider again: a second
`install_default` returns `Err`. Tests that build an `HttpApiClient` call the same helper first.

The console uses `Clock`, `IdGen` and `Entropy` from `daromadar-types` for all time, ids and random tokens. There
are no direct `SystemTime::now`, `Uuid::now_v7` or `getrandom` calls (brief §3).

## 2. Network binding, origin and response headers

### 2.1 Listener

- `console.listen` defaults to `127.0.0.1:3939` (brief §3). This spec owns the key (§11); spec 10 §9.2 lists it, and
  there is no `console.bind`. Config validation REJECTS any address other than `127.0.0.1` (any port), the
  only address spec 14 INV-15 lets the console bind; the error is `ConfigError::NonLoopbackListen`. v1 has no TLS and no remote
  access. Remote/mobile access needs TLS and device tokens (§3.8) and is out of scope.
- The canonical origin is `http://127.0.0.1:<port>`. A request whose `Host` is `localhost:<port>` or
  `[::1]:<port>` gets `308` to the same path on the canonical origin before any cookie is set, so the session cookie
  only ever exists for the host `127.0.0.1` (see §3.4 for why).
- Host guard (every route, including static files and health): `Host` must equal one of
  `127.0.0.1:<port>`, `localhost:<port>`, `[::1]:<port>`. Anything else gets `421 Misdirected Request` with an
  empty body. This is the DNS-rebinding defence the MCP spec mandates for local servers, applied here by analogy
  [research: mcp Q1i].

### 2.2 Security headers (every response)

| header | value |
|---|---|
| `Content-Security-Policy` | `default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'` |
| `X-Content-Type-Options` | `nosniff` |
| `X-Frame-Options` | `DENY` |
| `Referrer-Policy` | `no-referrer` |
| `Cross-Origin-Opener-Policy` | `same-origin` |
| `Cross-Origin-Resource-Policy` | `same-origin` |
| `Permissions-Policy` | `camera=(), microphone=(), geolocation=(), clipboard-read=()` |
| `Cache-Control` | `no-store` on every authenticated route; `public, max-age=31536000, immutable` on `/static/*` (file names carry the version) |
| `Vary` | `HX-Request` on every page route (§4.2) |

No CORS headers are ever sent, so cross-origin scripts cannot read any response. Request bodies are capped at
`console.max_body_size` (default `"1MiB"`). `/api/v1/vault/*`, `/vault/*` and `/api/v1/audit/purge-scan` are
capped at 64 KiB; `/api/v1/memory/import` alone may take up to 16 MiB. Request tracing
records method, matched route template, status and latency. It never records bodies or query strings.
`Authorization`, `Cookie`, `Set-Cookie` and `X-Daromadar-Reauth` are marked sensitive (**Probe:** the exact tower-http
0.6 layer name for sensitive headers — settled `changed` 2026-12-04, PZ-09-1, decision 56: the layer is
`tower_http::sensitive_headers::SetSensitiveHeadersLayer::new(headers)`, applied to requests and responses, and it
exists only with tower-http's `sensitive-headers` feature, which `daromadar-console` adds in its own manifest).

## 3. Authentication and sessions

### 3.1 Owner account (created by `daromadar init`)

v1 has exactly one human actor per workspace: the owner (`TrustLevel::Owner`). `daromadar init` creates the
default workspace (`daromadar.workspaces`), the owner actor (`daromadar.actors`, handle `owner`) and the owner's console
credential (`daromadar.console_credentials`). Spec 13 owns the DDL and the column names; this spec owns the
semantics. This spec uses these columns: `credential_id`, `actor_id`, `login_name` (`owner`), `phc`,
`failed_attempts`, `locked_until_ms`, `updated_at_ms`, `auth_mac`.

Authentication rows carry an integrity MAC. `console_credentials`, `console_sessions` and `api_tokens` each have an
`auth_mac` column. It is keyed by `K_auth`, the key in `<data>/auth-mac.key` (0600, owner UID). Spec 14 INV-22
defines the key. Spec 13 owns the columns and the digest of each row's MAC'd fields. The key lives in the data
directory, not in the vault, so login works while the vault is sealed. A database writer who cannot read `<data>/`
(spec 14 ADV-04a) cannot insert or edit a row that the console accepts as authority. A row whose `auth_mac` does not
verify confers nothing. Each such failure records the audit event `auth.mac_invalid` (spec 08), with the table and
row id only.

- The password must be 12–1024 bytes of UTF-8. `init` prompts twice with no echo (rpassword). Non-interactive mode
  reads it from `--password-file <path>`, and the file must be mode 0600.
- The console password is separate from the vault passphrase (spec 04). `init` asks for both and refuses a vault
  passphrase equal to the console password (spec 10 §6 step 7). Sealing the vault must not depend on the console
  password, and the reverse holds too.
- Forgotten password: `daromadar init --reset-password`, which connects as `daromadar_owner` through `db.owner_url` +
  `db.owner_password_file` (spec 10 §9.2) or through `--db-admin-url`. Proof of authority is holding that role and
  being able to read `<data>/auth-mac.key` (owner UID). The reset writes the new `phc` with its `auth_mac`. All
  sessions are revoked.

### 3.2 Password hashing

Argon2id PHC strings (`argon2` crate). Default parameters are `m_cost = 65536 KiB, t_cost = 3, p_cost = 1`, with a
16-byte salt from `Entropy`. They are configurable under `[console.password_hash]` and recorded in the PHC string.
This is a project decision, not a cited standard. Verification runs in `tokio::task::spawn_blocking`. Hashing sits
behind a trait so that fast tests use cheap parameters (brief §11):

```rust
pub trait PasswordHasher: Send + Sync {
    fn hash(&self, password: &SecretInput, salt: [u8; 16]) -> Result<String, AuthError>; // PHC string
    fn verify(&self, password: &SecretInput, phc: &str) -> Result<bool, AuthError>;
}
/// Write-only secret from a request body or TTY: Deserialize only, no Debug/Display/Serialize, zeroized on drop.
pub struct SecretInput(zeroize::Zeroizing<String>);
```

### 3.3 Login, logout, throttling

- `GET /login` renders a form with `username` (prefilled `owner`, for password managers) and `password`.
  `POST /login` is protected by a pre-session double-submit token. The `daromadar_login_csrf` cookie (random 32 bytes,
  HttpOnly, SameSite=Strict, Max-Age=600) must equal the hidden field `_csrf`, and the Origin rule of §3.5 applies.
- Throttling, per credential: after `console.login_max_failures` (5) consecutive failures
  `locked_until_ms = now + min(2^(n-5) s, console.login_max_lock)` (default `"15m"`). While
  locked, login returns the same generic failure page without evaluating the password. A success resets the counter.
  The credential counter and its lock apply only to unauthenticated `POST /login`. A lock never affects existing
  sessions, API tokens, re-authentication or unseal. Re-authentication (`/reauth`, the console `reauth_password`
  field, `POST /api/v1/auth/reauth`) has its own counter per session or API token, held in daemon memory. After
  `console.login_max_failures` consecutive failures on a console session, that session is revoked
  (`BusEvent::SessionRevoked`, audit `console.session_revoked`). On an API token, further reauth on that token is
  locked for `min(2^(n-5) s, console.login_max_lock)`. `/vault/unseal` and `POST /api/v1/vault/unseal` are throttled
  only by spec 04's unseal throttle. `init --reset-password` clears the login counter.
- Row integrity: login and every reauth verify `console_credentials.auth_mac` under `K_auth` (§3.1) before the PHC is
  evaluated. If it does not verify, they return the generic failure, record `auth.mac_invalid` and evaluate no
  password. A password change (`POST /settings/password`, `POST /api/v1/auth/password`, `init --reset-password`)
  writes the new `phc` together with its new `auth_mac`.
- On success: a new session (§3.4) is created. Any session cookie the request carried is revoked first (no fixation).
  The response is `303` to `next`, which must be a same-origin relative path starting with `/` and not `//`; otherwise
  it goes to `/`.
- `POST /logout` (CSRF-checked) revokes the session, clears the cookie and closes its SSE streams
  (`BusEvent::SessionRevoked`).
- Audit events: spec 08 owns every `event_type` string (spec 14 INV-14). This spec emits exactly spec 08 §4.10's rows
  (all `sys/tx`, in the transaction that changes the named row): `console.login_succeeded`, `console.login_failed`,
  `console.logout`, `console.reauth_succeeded`, `console.reauth_failed` (console form and `POST
  /api/v1/auth/reauth`), `console.session_revoked`, `console.password_changed`, `api.token_issued` (init and
  rotation) and `api.token_revoked`, plus `auth.mac_invalid` (§3.1; table and row id), with spec 08's payloads.
  Payloads contain ids and codes only, never passwords or
  tokens.

### 3.4 Session cookie

- Session secret: 32 bytes from `Entropy`, sent as base64url (no padding) in cookie `daromadar_session`.
  `daromadar.console_sessions` stores `token_hash = SHA-256(secret)`, never the secret. Row fields used here (spec 13
  column names): `session_id`, `actor_id`, `workspace_id`, `token_hash`, `created_at_ms`, `last_seen_at_ms`,
  `idle_expires_at_ms`, `expires_at_ms` (the absolute expiry), `reauth_at_ms` (nullable), `revoked_at_ms`
  (nullable), `user_agent` (truncated to 200 chars, display only), `auth_mac`. Nothing CSRF-related is stored: the
  CSRF token is derived from the session secret (§3.5), so spec 13 has no CSRF column.
- Row integrity: a session row is created with `auth_mac` under `K_auth` (§3.1) over its immutable fields plus
  `reauth_at_ms`. `AuthStore::mark_reauth` (spec 13 `mark_session_reauth`) rewrites the MAC together with
  `reauth_at_ms`. A row returned by `AuthStore::session_by_hash` (spec 13 `session_by_token_hash`) confers a `Caller`
  only if its MAC verifies. Otherwise the request is treated as unauthenticated and `auth.mac_invalid` is recorded.
  The workspace and actor of the `Caller` come only from the MAC'd fields.
- Attributes: `HttpOnly; SameSite=Strict; Path=/; Max-Age=<absolute lifetime>`, plus `Secure` when
  `console.cookie_secure = true` (default `false`). No `Domain` attribute, so the cookie is host-only.
- Lifetimes: idle `console.session_idle` (default `"12h"`), absolute `console.session_absolute` (default `"7d"`).
  `last_seen_at_ms` is written at most once per 60 s per session.
- Why `Secure` is off on loopback: `Secure` stops a cookie from travelling over an unencrypted network path. Here the
  path is the loopback interface, which no network attacker can observe. The attackers that matter on loopback are
  other local processes and other local web pages. `Secure` stops neither. HttpOnly, SameSite, the CSRF token, the
  Host guard and the Origin check address those. When TLS arrives (mobile, post-v1), `cookie_secure` becomes
  mandatory and the cookie is renamed `__Host-daromadar_session`. **Probe:** current Chrome, Firefox and Safari
  accept and send a `Secure` cookie on `http://127.0.0.1`. If all do, the default can flip to `true` with no other
  change.
- Cookies are not isolated by port (RFC 6265 §8.5; **Probe:** confirm in target browsers). Any other web server on
  `127.0.0.1` receives the console cookie when the owner's browser visits it. Mitigations: the cookie lives only on
  the host `127.0.0.1` (the localhost redirect in §2.1), and the docs tell users to open other local UIs on
  `localhost`. The ClickStack UI link `telemetry.clickhouse.ui_url` (spec 08's `[telemetry.clickhouse]` table, §19)
  defaults to `http://localhost:8123`, so
  the owner's browser never sends `daromadar_session` to ClickHouse, whose HTTP logs could store it. Config loading
  logs a warning, and `daromadar doctor` reports `warn` (spec 10 check `clickstack.url`), when that URL's host is
  `127.0.0.1`.
  Other ports on the same IP are the same *site*, so SameSite=Strict does not stop requests from them. That is why
  §3.5 is mandatory.

### 3.5 CSRF

Every unsafe-method request (`POST`, `PUT`, `PATCH`, `DELETE`) to an HTML route must pass both checks below.
Failure returns `403` with code `csrf_failed`, and the attempt is logged with no body.

1. Origin: if `Origin` is present it must be `http://127.0.0.1:<port>` exactly (also `http://localhost:<port>`
   before the redirect, for the login form only). If `Origin` is absent, `Sec-Fetch-Site`, when present, must be
   `same-origin`.
2. Token: `X-CSRF-Token` header (HTMX) or `_csrf` form field (no-JS form) equals
   `csrf(session) = base64url(SHA-256("daromadar-csrf-v1" || session_secret))`, compared in constant time. The token
   is derived, not stored: it is rendered into `<meta name="csrf-token">`, and `<body hx-headers='{"X-CSRF-Token": "…"}'>`
   makes HTMX send it on every request.

`/api/v1` is not cookie-authenticated (§3.7), so it needs no CSRF token. It does require
`Content-Type: application/json` on bodies (rejecting `text/plain` / form posts with `415`) and rejects a request
carrying `Cookie` but no `Authorization` with `401`.

### 3.6 Re-authentication for sensitive actions

A sensitive action needs a fresh proof of the owner password, made within `console.reauth_window` (default `"5m"`)
[consult: codex specs/09 review — "Require owner reauthentication for durable grants and vault changes"]. This
spec owns the key and its value; spec 14 (decision 10, SEC-APR-10) refers to it rather than defining its own.

| sensitive action | console route | API route |
|---|---|---|
| decide `AlwaysAllowScoped` (creates a permanent grant) | `POST /approvals/{id}/decision` | — (the local API token authorises every decision without reauth; owner decision D8) |
| vault create / rotate / change pins / delete / TOTP enrolment | `POST /vault/secrets…` | `PUT/POST/DELETE /api/v1/vault/secrets/…` |
| vault rekey (spec 04 §4.6; with `rotate_host_root` it re-MACs control rows, spec 07 §9.5) | — | `POST /api/v1/vault/rekey` |
| vault rollback acceptance (unseal a quarantined vault with `accept_rollback` / `accept_missing_checkpoint`, spec 04 §5, §9.6) | — (the console shows the quarantine banner and the CLI command) | `POST /api/v1/vault/unseal` with either flag `true` |
| policy activation (reload with diff applied, incl. the policy part of a config reload) | `POST /policies/reload` | `POST /api/v1/policy/reload`, `POST /api/v1/config/reload` (`dry_run=false`) |
| skill registration / update (its declared domains enter the trusted host set, spec 07 §10.4) | — | `POST /api/v1/skills`, `POST /api/v1/skills/{name}/update` |
| vendor-terms acknowledgement (owner's risk decision, D4) | — | `POST /api/v1/providers/{id}/terms-ack` |
| audit leak purge scan / purge, audit head acknowledgement (spec 08 §6.4, §9) | — | `POST /api/v1/audit/purge-scan`, `POST /api/v1/audit/purge`, `POST /api/v1/audit/acknowledge` |
| audit signing-key repin after `KEY_FILE_MISMATCH` (spec 08 §7.2) | — | `POST /api/v1/audit/pubkey/repin` |
| memory import, functional predicate registration (spec 15 §5) | — | `POST /api/v1/memory/import`, `POST /api/v1/memory/predicates` |
| clear a project volume's taint record (`sandbox volume mark-trusted`, spec 06 §12.2) | — | `POST /api/v1/sandbox/volumes/project/{name}/mark-trusted` |
| password change | `POST /settings/password` | `POST /api/v1/auth/password` |
| local API token rotation | `POST /settings/token/rotate` | `POST /api/v1/auth/tokens/local/rotate` |

Not sensitive: seal, revoke a grant, revoke a session, deny, deny all pending, AllowOnce, AllowForRun, cancel a run,
remove a skill, reset a browser profile, remove a project volume, annotate an indeterminate call. These only reduce
authority, act within an existing run, or destroy only daromadar-owned state.

CLI and API-token approval decisions never require the password (owner decision D8): `POST
/api/v1/approvals/{id}/decision` authenticated with the `local_cli` token needs no re-authentication for any
decision (`allow_once`, `allow_for_run`, `always_allow_scoped`, `deny`). `api.reauth_extra` defaults to `[]` and
has no `approval_any` value; v1 accepts only `[]`. Console re-authentication rules are unchanged: deciding
`AlwaysAllowScoped` on the console form stays sensitive. The only other `/api/v1` caller kind, a `device` token, is
not built in v1 and can never decide `AlwaysAllowScoped` (§3.8).

- Console: a sensitive form contains a `reauth_password` field (`type=password`, `autocomplete=current-password`)
  unless the session's `reauth_at_ms` is within the window. The server verifies it before acting, then sets
  `reauth_at_ms`. A wrong password returns the form with an error, counts toward the session's reauth counter
  (§3.3), and performs no action.
- API: `POST /api/v1/auth/reauth {password}` returns `{reauth_token, expires_at_ms}`. The token is 32 random bytes,
  bound to the calling API token id, held in daemon memory only (lost on restart), and valid for the window. It is
  sent as `X-Daromadar-Reauth: <token>`. A missing or stale token on a sensitive route returns `401` with code
  `reauth_required`. The CLI asks for the password on the TTY when it gets that code (§9.5).

### 3.7 Local API token (CLI)

- File `<data>/local-api.token` (brief §3), mode 0600, inside a 0700 data directory. Content:
  `dmd1_<base64url(32 random bytes)>\n`. The prefix lets secret scanners recognise it.
- `daromadar.api_tokens` row (spec 13 column names): `token_id`, `workspace_id`, `actor_id`, `kind` (`local_cli` |
  `device`, the latter reserved; spec 13 uses the same two values), `name`, `token_hash = SHA-256(token)`,
  `display_prefix` (the first 8 characters after `dmd1_`, display only), `scopes` (`["owner"]` in v1),
  `created_at_ms`, `last_used_at_ms`, `expires_at_ms` (NULL for `local_cli`), `revoked_at_ms`, `auth_mac` (§3.1;
  written with the row by `init` and by rotation).
- Written by `init` and by token rotation. The write is atomic: create a temp file in the same directory with mode
  0600 (`OpenOptionsExt::mode`), write, `fsync`, rename, `fsync` the directory. On rotation the old token is revoked
  after the new file is in place. `serve` creates a token only if none is active and the file is missing, and never
  rotates silently.
- Auth: `Authorization: Bearer <token>`. The server hashes the token and compares it in constant time with the
  in-memory hash of the current `<data>/local-api.token` (v1 accepts only `local_cli` tokens). The daemon loads that hash at startup and replaces it in the
  same step that writes a rotated file. It then looks up the row by `token_hash` (unique index), verifies its
  `auth_mac` under `K_auth` (spec 14 INV-22, §3.1), and checks it is not revoked or expired. The `Caller`'s
  workspace, actor and role come only from the MAC'd fields. Any mismatch is 401, and a MAC failure also records
  `auth.mac_invalid`. A `device` token (reserved, §3.8) would be accepted only on a verified `auth_mac`.
  `last_used_at_ms` is written at most once per 60 s.
- CLI checks before use: the path is a regular file (`symlink_metadata`, not a symlink), `mode & 0o077 == 0`, and the
  file's uid equals the data directory's uid. Failure → exit 4 with a message naming the fix (`chmod 600 …`). The
  daemon applies the stricter startup rule of §10 step 2 (refuse to start, exit 78) to the same file.
- Threat note (spec 14): the token file lets any same-user process drive the API. That is the reason the §3.6 actions
  need the password even from the CLI, except approval decisions, including `--always`, which the token authorises
  (D8); spec 14 records this as an owner-accepted residual risk: any same-user process that can read
  `<data>/local-api.token` can approve actions, including permanent grants. Vendor CLIs run with native file tools removed (spec 05), and the egress proxy
  blocks loopback destinations (spec 06), so a model cannot normally reach the file or the API. The Codex read-only
  sandbox read surface is a residual risk recorded in spec 14.

### 3.8 Mobile device tokens (reserved design, not built in v1)

- `api_tokens.kind = 'device'`, `scopes` drawn from `runs:read`, `runs:write`, `approvals:decide`,
  `notifications:read`. `expires_at_ms` is mandatory (default 90 d, renewable).
- Pairing (post-v1): the console calls `POST /api/v1/devices/pair/start` (sensitive) and shows a one-time 8-character
  code valid for 5 min. The device calls `POST /api/v1/devices/pair/complete {code, device_name, device_public_key}`
  and receives a device token. Later requests can be signed with the device key.
- A device token can never decide `AlwaysAllowScoped`, touch the vault or edit policy. Those stay on the owner's
  machine [consult: codex Q16 — "Keep approval resolution and vault administration on an authenticated human
  interface"].
- v1 does not mount `/api/v1/devices/*`. Those paths return `404`. The `/api/v1` shapes in §7 are what the mobile
  client will use.

### 3.9 Caller and authorization

Every authenticated request becomes a `Caller` (§6). Every service call checks that the object's `workspace_id`
equals `caller.workspace_id`. On a mismatch the result is `404 not_found`, not `403`, so existence is not leaked. v1
has no roles. Multi-user later adds membership rows (spec 13), not schema changes here.

## 4. Console architecture

### 4.1 Router and middleware order

```rust
pub fn router(state: ConsoleState) -> axum::Router;
pub async fn serve(
    listener: tokio::net::TcpListener,
    router: axum::Router,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), ConsoleError>;
```

Layers, outermost first: request id + trace span → host guard (§2.1) → security headers (§2.2) → body limit →
route split:

| group | paths | auth layer |
|---|---|---|
| public | `/static/*`, `/api/v1/health`, `GET/POST /login` | none (login has its own token, §3.3) |
| HTML | every page and form route of §5, `/events`, `/runs/{id}/events` | session cookie → `Caller`. If missing or invalid: no `HX-Request` → `303 /login?next=<path>`; with `HX-Request` → `401` plus `HX-Redirect: /login` (**Probe:** htmx 2 acts on `HX-Redirect` for a 4xx; if not, use `200`). Then CSRF (§3.5) on unsafe methods |
| API | `/api/v1/*` except health | Bearer token (§3.7); JSON content type on bodies; reauth check per route (§3.6) |

### 4.2 Full page vs fragment

- A page route renders the full layout (`layout::shell(title, nav, flash, main)`) unless the request has
  `HX-Request: true` and does not have `HX-History-Restore-Request: true`. In that case it returns only the `#main`
  fragment, preceded by a `<title>` element. Every page response carries `Vary: HX-Request`.
- Navigation links: `a href="/runs" hx-get="/runs" hx-target="#main" hx-push-url="true"`. Without JS the plain
  `href` works.
- Panel routes (sub-fragments refreshed alone, e.g. `/runs/{id}/ledger`) answer `HX-Request` with the panel. Without
  it they answer `303` to the parent page.
- Mutating form routes: with `HX-Request` → `200` and the updated fragment. Without → `303` to the page (POST/redirect/GET).
  Both paths are tested (§Tests).
- Errors on HTML routes keep their real status (`401/403/404/409/410/422/423/500`) and carry `HX-Retarget: #flash`
  and `HX-Reswap: innerHTML` with a flash fragment. The htmx config (§4.4) sets `responseHandling` so these are
  swapped (**Probe:** `responseHandling` syntax in the vendored htmx 2 version).

### 4.3 Maud conventions

- Pages are functions `fn page(ctx: &PageCtx, data: &T) -> maud::Markup`, and partials are
  `fn partial(...) -> Markup`. There are no string templates.
- `PreEscaped` is allowed in `assets.rs` (none needed) and `pages/layout.rs` (only for the static htmx-config JSON
  literal). A fast test scans `src/` and fails on any other occurrence.
- No `style=` attributes, inline `<script>` or `on*=` attributes. The CSP blocks them, and a test checks rendered
  HTML for them (§Tests). Styling is classes from `app.css`.
- No first-party JavaScript in v1. Interactivity is HTMX attributes, the SSE extension and `hx-confirm` only.

### 4.4 Vendored assets, SRI and htmx config

- `assets/htmx.min.js` and `assets/htmx-ext-sse.js` (the SSE extension is a separate file in htmx 2) are vendored
  byte-for-byte. `assets/VENDORED.toml` records, per file, the upstream URL, version, SHA-384 and licence.
  The vendored files are htmx 2.0.11 and its SSE extension, licence 0BSD (verified from the upstream LICENSE and npm
  metadata). 0BSD is accepted for vendored front-end assets only (owner decision D9). Each file is listed in the
  repository `THIRD-PARTY` notice, and `cargo xtask asset-licences` (spec 00 §9) checks that every `VENDORED.toml`
  entry names a licence in {0BSD, or a deny.toml allowlist licence} and has a `THIRD-PARTY` entry. The Rust-crate
  allowlist in deny.toml is unchanged. **Probe:** the published SHA-384 hashes of the two files at scaffold (the
  htmx-config keys are probed below).
- Served at `/static/htmx-<version>.min.js` and `/static/htmx-ext-sse-<version>.js` via `include_bytes!`. Tags:
  `<script src="/static/htmx-2.0.11.min.js" integrity="sha384-…" defer></script>`. The SRI strings are `const`s
  in `assets.rs`. A fast test recomputes SHA-384 over the embedded bytes and compares it with both the const and
  `VENDORED.toml`.
- `<meta name="htmx-config">` (the agy review flagged that the default indicator styles break under this CSP
  [consult: agy specs/09 review]):

```json
{"includeIndicatorStyles":false,"allowEval":false,"allowScriptTags":false,"selfRequestsOnly":true,
 "historyCacheSize":0,"responseHandling":[{"code":"204","swap":false},{"code":"...","swap":true}]}
```

  `includeIndicatorStyles` and `allowEval` come from [consult: agy specs/09 review]. **Probe:** the other keys
  exist with these meanings in the vendored version. `historyCacheSize: 0` plus `hx-history="false"` on `<body>`
  keeps page snapshots out of `localStorage`, because pages can show sensitive metadata.

### 4.5 Escaping untrusted output

- All dynamic text is rendered with Maud's escaping `(expr)`, both in text and in attribute values.
- Untrusted content (assistant text, tool results, browser snapshots, memory items whose `MemoryTrust` is
  `Quarantined` (spec 16 trust `"untrusted"`, spec 15 §7.6), skill bodies, provider error strings) is rendered as plain text inside `<pre class="untrusted" hx-disable>`. That turns
  off HTMX processing inside it (**Probe:** `hx-disable` semantics in htmx 2). v1 renders no Markdown or HTML, and
  untrusted URLs are not auto-linked.
- Notifications and `ask_user` questions carry `trust` and `source_taint` (spec 13 `daromadar.notifications`, set by
  spec 12 from the run's taint when the row is written). A row with `trust = untrusted` (any taint bit set) is
  rendered in `pre.untrusted` under the fixed label "From a run that read untrusted content. Do not paste passwords
  or codes here." Its title and body are never auto-linked, and the dashboard, the notification list, the Question
  panel, the CLI `notifications` / `answer` output (sanitised, §9.1) and the SSE fragments all show the label (spec 14
  INV-12, SEC-INJ-03). `owner` and `daemon` rows are rendered as escaped plain text without the label.
- `hx-*`, `sse-*`, `href` and `action` attribute values are built only from validated ids (UUID newtypes, vault
  handles matching the brief §4 regex, provider ids from the configured set). They are never built from free text.
- What is shown was already scrubbed before persistence (tool output by the dispatcher, brief §6.1 step 8; transcript
  by spec 12). The console never receives plaintext secrets, so it has nothing to scrub. The §Tests secret-sweep
  checks this end to end.
- The console shows only what providers expose: transcript messages and any reasoning summaries a provider emits.
  It shows no "live thoughts" [consult: codex specs/09 review — "Display only provider-exposed
  messages/summaries"].
- Artifact content is never served inline from the console origin. `/api/v1/artifacts/{id}/content` always sends
  `Content-Type: application/octet-stream`, `Content-Disposition: attachment` and `nosniff`. An HTML artifact therefore
  cannot run script in the console origin.

## 5. Pages

Every page shows the vault-sealed banner and the pending-approval badge, both fed by the global SSE stream (§8).

| route | purpose | data shown | actions | live |
|---|---|---|---|---|
| `/` dashboard | what needs me now | runs in `running` / `waiting_*` / `sleeping`, counts per run status, pending approvals (oldest 5), provider quota gauges, vault state, audit status chip, unread notifications, recent runs (10) | quick ask form (prompt, provider select from enabled providers, skill select), seal vault, open approval | `/events` |
| `/runs` | find runs | paged table: run id, title, status, origin (`TriggerOrigin`), provider(s), skill, taint chips, created/updated, pending approvals, token totals | filters (status, origin, provider, since), new run form | `/events` (row status) |
| `/runs/{id}` run detail | inspect one run | header (status, origin, skill, taint set, provider chain used, attempts, trace id with link to the ClickStack UI); **Transcript** panel (`messages` by `seq`, trust-labelled, untrusted rendered per §4.5; the receipts of a `turn_input` are joined from the ledger, spec 12 §11.5); **Ledger** panel (`tool_calls`: call id, tool, `ToolClass`, state, short `call_digest`, timing, scrubbed result summary ≤ 2,000 chars with artifact link). `indeterminate` rows are highlighted with the text "Outcome unknown — check before doing it again." [research: priorart A1f] and show the owner annotation if any. **Approvals** panel (cards for this run); **Usage** panel (per turn attempt: provider, model, `input_tokens`, `cached_input_tokens`, `output_tokens`, `reasoning_tokens` shown as "n/a" when NULL, `source`, latency, compaction flag, cost labelled "list-price estimate" [consult: codex specs/05 review]); **Question** panel when `waiting_user` (trust-labelled per §4.5); **Artifacts** list | cancel (confirm), resume (only when the run waits on `resume:{n}` after the error breaker opened, spec 12), answer question, decide approvals, "deny all pending" (one feedback line, confirm; spec 12 §7.4), annotate an `indeterminate` call ("it happened" / "it did not happen" + note; changes no state, shown in the next receipt, spec 12 §5), follow-up prompt (creates a `Followup` run) | `/runs/{id}/events` |
| `/approvals` | approval queue | pending cards across runs, oldest first; tab "decided (7 d)" | the four decisions per card, "ask tribunal" | `/events` |
| `/approvals/{id}` | one approval | the full card | decisions | `/events` |
| `/memory` | memory explorer | tabs: **Recall** (query, k, as-of transaction time, valid-at time → hits with kind fact/note, text, trust label, provenance: source run + cited message, per-ranker scores and fused score, quarantined flag); **Timeline** (entity → fact versions with `valid_from/valid_to`, `tx_from/tx_to`, state current/superseded/closed, source; two pickers "as known at" (tx) and "true at" (valid)); **Review** (spec 15 §10 queue: items from tainted runs and inferred items, source run, taint, hints, the `Trusted` items an approval would close); **Notes**; **Index** (generations and job counts, spec 15 §8.5) | remember (owner-authored note), forget (reason; closes versions or hides notes, never deletes history), restore, approve / edit and approve / reject / confirm a review item (superseding a `Trusted` item asks twice, spec 15 §10.1) | none (request/response) |
| `/vault` | LLM-blind vault admin | sealed state (and, when quarantined, a red banner naming the `QuarantineReason` and the command `daromadar vault unseal --accept-rollback`; acceptance is CLI/API only, §3.6), key slot kinds, last vault checkpoint counter and time, secrets table per namespace: handle, kind, pins, current version, updated. Rekey is CLI/API only (`vault rekey`, §3.6). Never a value, seed or TOTP code: no console page or API route returns a stored value; reading one back is only spec 04's `tijori reveal` (CLI, interactive TTY and a freshly typed passphrase) | unseal (passphrase), seal, create (handle, kind, value as `type=password autocomplete=off`, pins), rotate, edit pins, delete (tombstone), TOTP enrolment | `/events` (sealed state) |
| `/policies` | policy view | active version, preset, source digest, loaded at, policy list (id, effect, `@ask` reason, summary), guardrail forbids, budget settings | check form (tool + args JSON + optional run id + taint → verdict, obligations, determining policy ids, matching grants), "reload policy.toml" (dry-run diff → confirm, sensitive) | none |
| `/grants` | grants | active grants (scope `run`/`permanent`, obligation kind, rule id, action, resource constraint, created from approval, created/expires), toggle "show revoked". While the vault is sealed a banner says "Grants cannot be verified while the vault is sealed; matching calls ask again" (control-row MAC, spec 13) | revoke (confirm) | none |
| `/schedules` | schedules | name, cron, time zone, next tick, end time (if set), overlap mode (`skip` / `queue` / `allow`), state (including `finished` once the end time has passed), last tick result + run link, misfire policy, provider/skill. Warning when no provider in the chain has `allow_unattended = true` (spec 05) | create (with optional end time and overlap mode, `CreateSchedule` §7.2), delete | none |
| `/providers` | provider health | per provider: enabled, `auth` mode, `allow_unattended`, login state + checked at, installed CLI version vs certified version (spec 05), vendor-terms acknowledgement (time, and "re-acknowledge" when the shipped quote set's digest differs from `terms_digest`), quota state (status, utilization, resets at), last self-test and last failed canary (ok / findings / version / differences), a static note for `agy` that subscription use is the owner's accepted risk (D4, spec 14 register) | refresh status, run self-test, hold/release. Login and terms acknowledgement are NOT done in the browser: the page shows the commands `daromadar providers login <id>` and `daromadar providers terms <id> --accept` | `/events` |
| `/skills` | skills | name, version/digest, source path, declared domains, allowed tools, enabled, approved by/at, provenance (spec 12, spec 13 `skills`) | view body (escaped plain text). Registration is CLI-only (`skills add|update`, §9.3), because it reads files from the owner's disk | none |
| `/analytics` | retrospective analytics | panels from spec 08 §17's reports (`usage`, `cache`, `loops`, `approvals`, `quota`) via `/api/v1/stats/{report}` (ClickHouse). When ClickHouse is unreachable: banner + `usage` with `source=pg` (PostgreSQL `turns` totals) + telemetry outbox backlog (`/api/v1/stats/backlog`) | link "Open ClickStack UI" (`telemetry.clickhouse.ui_url`, spec 08 §19, default `http://localhost:8123` [research: clickstack C4]) | none |
| `/audit` | audit integrity | per chain: head seq + hash, latest signed checkpoint (seq, hash, time, file), last verification (time, result `ok` / `mismatch{first_bad_seq}` / `checkpoint_missing` / `checkpoint_ahead` / `deferred_sealed`). An unacknowledged `audit.head_mismatch` shows a red banner (also on the dashboard chip): "Effect tools are blocked (`audit_integrity`) and checkpoint signing is suspended until you run `daromadar audit verify` and `daromadar audit acknowledge`" (spec 08 §6.4) | verify now (background job), export link. Acknowledgement is CLI/API only (sensitive, §3.6) | `/events` |
| `/settings` | settings | effective config summary (read-only; config holds no secrets), data/config/log directories, versions, sessions list, local API token (created, last used; never the value), device tokens section "not available in v1" | change password, revoke session, rotate local token | none |

Approval card content (same in console, API and CLI): the tool handler's `ApprovalSummary` (spec 16 §7.3: `title` and
`details` key/value pairs, handles never values, rendered as escaped text), tool and Cedar action, normalised arguments as scrubbed JSON
(first 4 KiB, then an artifact link), resource binding (e.g. the exact origin), `call_digest`, run + turn attempt,
run taint, obligations (`RuleAsk{rule_id}` with its `@ask` reason, `TaintStepUp` with taint flags, `SoftBudget` with
used/limit), tribunal advisory verdicts if any (labelled advisory, brief §7), created at, `expires_at_ms` if set.
Expiry semantics belong to spec 07; prior art expires only cards raised by background runs [research: priorart A4].
For `AlwaysAllowScoped` the card shows the exact grant that will be created: obligation kind, rule id, action,
resource constraint. The owner cannot widen it in v1. A "yes" runs exactly the shown action once, on the shown
resource [research: priorart A1f]. Every decision submits `expected_call_digest`, so a card that changed underneath
the owner is rejected (`409 digest_mismatch`).

## 6. Service traits (console ↔ daemon)

All traits use `async_trait` (object-safe, held as `Arc<dyn …>`). `daromadar-daemon` implements them, and
`daromadar_console::test_util` (feature `test-util`) provides fakes.

```rust
pub struct ConsoleState {
    pub cfg: Arc<ConsoleConfig>,
    pub auth: Arc<dyn AuthStore>,
    pub svc: Services,
    pub feed: Arc<dyn EventFeed>,
    pub hasher: Arc<dyn PasswordHasher>,
    pub clock: Arc<dyn daromadar_types::Clock>,
    pub ids: Arc<dyn daromadar_types::IdGen>,
    pub entropy: Arc<dyn daromadar_types::Entropy>,
}

pub struct Services {
    pub runs: Arc<dyn RunService>,          pub approvals: Arc<dyn ApprovalService>,
    pub policy: Arc<dyn PolicyService>,     pub vault: Arc<dyn VaultService>,
    pub memory: Arc<dyn MemoryService>,     pub schedules: Arc<dyn ScheduleService>,
    pub providers: Arc<dyn ProviderService>, pub skills: Arc<dyn SkillService>,
    pub audit: Arc<dyn AuditService>,       pub analytics: Arc<dyn AnalyticsService>,
    pub artifacts: Arc<dyn ArtifactService>, pub notifications: Arc<dyn NotificationService>,
    pub sandbox: Arc<dyn SandboxService>,   pub doctor: Arc<dyn DoctorService>,
    pub lifecycle: Arc<dyn LifecycleService>,
}

#[derive(Clone, Debug)]
pub struct Caller {
    pub workspace_id: WorkspaceId,
    pub actor_id: ActorId,
    pub via: CallerVia,
    pub reauth_fresh: bool,   // set by the auth layer; services re-check for sensitive ops
    pub trace: TraceContext,
}
#[derive(Clone, Debug)]
pub enum CallerVia { Session { session_id: SessionId }, ApiToken { token_id: ApiTokenId } }

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("not found")] NotFound,
    #[error("conflict: {0:?}")] Conflict(ConflictKind),
    #[error("expired")] Expired,
    #[error("validation failed on {field}: {reason}")] Validation { field: &'static str, reason: &'static str },
    #[error("vault sealed")] VaultSealed,
    #[error("denied by policy")] PolicyDenied { rule_id: Option<String> },
    #[error("re-authentication required")] ReauthRequired,
    #[error("verification failed")] VerifyFailed,   // audit acknowledge --restore: an Error finding other than the superseded checkpoints (spec 08 §8.6)
    #[error("unavailable: {0}")] Unavailable(Dependency),     // Postgres, ClickHouse, Provider, Sandbox
    #[error("internal error {error_id}")] Internal { error_id: String }, // details only in the log
}
#[derive(Debug, Clone, Copy)]
pub enum ConflictKind { AlreadyDecided, DigestMismatch, AlreadyExists, RunTerminal, NoOpenQuestion, ProviderBusy,
                        TermsChanged, ResourceInUse, NotIndeterminate, ScanExpired,
                        NotResumable,        // runs resume: the run is not waiting on `resume:{n}` (spec 12)
                        NotLatestDetection,  // audit acknowledge: found_seq is not the latest unresolved detection (spec 08 §6.4)
                        NothingSuperseded,   // audit acknowledge --restore: M ≤ N on every chain in scope (spec 08 §8.6 step 1)
                        VaultQuarantined }   // unseal without the acceptance flag on a quarantined vault (spec 04 §5)
```

`Validation.reason` is a `&'static str`, so no user or secret text can reach an error message (brief §3).

```rust
#[async_trait] pub trait RunService: Send + Sync {
    async fn create(&self, c: &Caller, req: CreateRun, idempotency_key: Option<String>) -> Result<(RunSummary, bool /*created*/), ServiceError>;
    async fn list(&self, c: &Caller, q: RunQuery) -> Result<Page<RunSummary>, ServiceError>;
    async fn get(&self, c: &Caller, run: RunId) -> Result<RunDetail, ServiceError>;
    async fn transcript(&self, c: &Caller, run: RunId, after_seq: u64, limit: u32) -> Result<Vec<TranscriptEvent>, ServiceError>;
    /// The last `limit` transcript rows in `seq` order, and snapshot_seq = the largest `seq` among them (0 if none).
    /// Used for the HTML stream's snapshot panel (§8.3 step 3).
    async fn transcript_tail(&self, c: &Caller, run: RunId, limit: u32) -> Result<(Vec<TranscriptEvent>, u64 /*snapshot_seq*/), ServiceError>;
    async fn tool_calls(&self, c: &Caller, run: RunId, page: PageReq) -> Result<Page<ToolCallView>, ServiceError>;
    async fn usage(&self, c: &Caller, run: RunId) -> Result<RunUsage, ServiceError>;
    /// with_schedules: also cancel the schedules the run owns (spec 12 §16 step 5; spec 08 `run.finished.with_schedules`).
    async fn cancel(&self, c: &Caller, run: RunId, reason: Option<String>, with_schedules: bool) -> Result<RunSummary, ServiceError>;
    /// spec 12 RunService::resume: resets the consecutive-error breaker (spec 07 §12.6) and resolves `resume:{n}`.
    /// NotResumable unless the run is `waiting_user` on a `resume:{n}` promise.
    async fn resume(&self, c: &Caller, run: RunId) -> Result<RunSummary, ServiceError>;
    /// Turn-attempt and ledger rows of the run whose `version` (spec 13 §9.5 `change_seq`) is > after_version,
    /// ordered by version (spec 13 `rows_changed_since`), each in its current state.
    async fn rows_changed_since(&self, c: &Caller, run: RunId, after_version: u64, limit: u32) -> Result<Vec<RunRowView>, ServiceError>;
    /// question_id is the NotificationId of the run's open question (spec 13 §6.5); the daemon resolves the zaamin
    /// promise `answer:<notification_id>` (spec 12 §8). NoOpenQuestion if it is not the run's open question.
    async fn answer(&self, c: &Caller, run: RunId, question_id: NotificationId, text: String) -> Result<(), ServiceError>;
    /// Owner note on an `indeterminate` call (spec 12 §5); NotIndeterminate for any other state. Changes no state.
    async fn annotate_call(&self, c: &Caller, run: RunId, call: CallId, a: OwnerAnnotation) -> Result<ToolCallView, ServiceError>;
}
pub struct OwnerAnnotation { pub verdict: AnnotationVerdict /* Happened | DidNotHappen */, pub note: Option<String> }
pub enum RunRowView { Attempt(AttemptView), ToolCall(ToolCallView) }   // both carry `version`
#[async_trait] pub trait ApprovalService: Send + Sync {
    async fn list(&self, c: &Caller, q: ApprovalQuery) -> Result<Page<ApprovalView>, ServiceError>;
    async fn get(&self, c: &Caller, id: ApprovalId) -> Result<ApprovalView, ServiceError>;
    /// First decision wins (zaamin promise first-write-wins, brief §6.3). Same decision repeated → Ok(same view).
    async fn decide(&self, c: &Caller, id: ApprovalId, req: DecisionRequest) -> Result<DecisionResult, ServiceError>;
    async fn request_tribunal(&self, c: &Caller, id: ApprovalId, providers: Option<Vec<ProviderId>>) -> Result<String, ServiceError>;
    /// "Deny all pending" for one run (spec 12 §7.4): decides every approval of `run` that is still `pending` with
    /// `Deny{feedback}`, each with its own current `call_digest`; approvals decided meanwhile are skipped. Returns the
    /// number denied.
    async fn deny_all_pending(&self, c: &Caller, run: RunId, feedback: String) -> Result<u32, ServiceError>;
}
#[async_trait] pub trait PolicyService: Send + Sync {
    async fn active(&self, c: &Caller) -> Result<PolicyView, ServiceError>;
    async fn policy_text(&self, c: &Caller, policy_id: &str) -> Result<PolicyText, ServiceError>;
    async fn check(&self, c: &Caller, req: PolicyCheckRequest) -> Result<PolicyCheckResult, ServiceError>; // no side effects
    async fn compiled(&self, c: &Caller) -> Result<String /*cedar_text of the active version*/, ServiceError>;
    /// The stored decision of a past call and the policy version text that made it (spec 07 §9.1), with
    /// `text_status` from spec 07 §9.5: Verified (MAC valid), Unverified (MAC not valid; shown as "unverified") or
    /// BuiltinSealed (the NULL-MAC built-in bundle; shown as "built-in (vault sealed)").
    async fn explain(&self, c: &Caller, call: CallId) -> Result<PolicyExplanation, ServiceError>;
    async fn suggestions(&self, c: &Caller) -> Result<Vec<PolicySuggestion>, ServiceError>; // spec 07 friction module; never applied
    /// spec 07 `ReloadError::VaultSealed` (activation while sealed) → ServiceError::VaultSealed; nothing is recorded
    /// and the active snapshot stays. A dry run works while sealed.
    async fn reload(&self, c: &Caller, dry_run: bool) -> Result<PolicyReloadResult, ServiceError>;
    async fn grants(&self, c: &Caller, q: GrantQuery) -> Result<Page<GrantView>, ServiceError>;
    async fn revoke_grant(&self, c: &Caller, id: GrantId, reason: Option<String>) -> Result<GrantView, ServiceError>;
}
#[async_trait] pub trait VaultService: Send + Sync {
    async fn status(&self, c: &Caller) -> Result<VaultStatus, ServiceError>;
    /// UnsealSlot::Passphrase(SecretInput) | Keychain. `opts` maps 1:1 to spec 04 `UnsealOptions`; either flag true
    /// is sensitive (§3.6) and is refused with Validation{field:"accept_rollback"} for the keychain slot (spec 04 §5:
    /// acceptance needs a passphrase or age slot). A quarantined vault without the matching flag → Conflict(VaultQuarantined).
    async fn unseal(&self, c: &Caller, slot: UnsealSlot, opts: UnsealOpts) -> Result<VaultStatus, ServiceError>;
    async fn seal(&self, c: &Caller) -> Result<VaultStatus, ServiceError>;
    async fn list(&self, c: &Caller, namespace: Option<String>) -> Result<Vec<SecretMeta>, ServiceError>;
    async fn get_meta(&self, c: &Caller, handle: &VaultHandle) -> Result<SecretMeta, ServiceError>;
    async fn create(&self, c: &Caller, handle: VaultHandle, kind: String, value: SecretInput, pins: Vec<PinSpec>, allow_wildcard: bool) -> Result<SecretMeta, ServiceError>;
    async fn rotate(&self, c: &Caller, handle: &VaultHandle, value: SecretInput) -> Result<SecretMeta, ServiceError>;
    async fn set_pins(&self, c: &Caller, handle: &VaultHandle, pins: Vec<PinSpec>, allow_wildcard: bool) -> Result<SecretMeta, ServiceError>;
    async fn delete(&self, c: &Caller, handle: &VaultHandle) -> Result<(), ServiceError>;
    /// Attaches TOTP to an existing `web-login` secret as a new version (tijori `cas_replace` with the same username,
    /// password and pins plus the TotpConfig, spec 04 §8.1). There is no TOTP-only kind: another kind →
    /// Validation{field:"kind"}; missing handle → NotFound; tijori `VersionConflict` (a concurrent rotation) → Conflict(DigestMismatch).
    async fn enrol_totp(&self, c: &Caller, handle: &VaultHandle, seed: TotpSeedInput, verify_code: String) -> Result<SecretMeta, ServiceError>;
    /// Owner rekey, spec 04 §4.6. Requires Unsealed (VaultSealed otherwise); a quarantined vault → Conflict(VaultQuarantined).
    /// The daemon builds RekeyOptions itself: export_previous is ALWAYS [daromadar.control-mac/v1, daromadar.audit-checkpoint-sign/v1] (never caller-supplied).
    /// With rotate_host_root it runs spec 07 §9.5 'Host-root rotation' steps 1-4 (ControlStore::remac_rows per table, control.mac_rekeyed) and the spec 08 §7.2 checkpoint-key endorsement from RekeyReport.previous_subkeys before returning, then zeroizes them.
    /// Audit vault.rekeyed (spec 08 §4.5).
    async fn rekey(&self, c: &Caller, req: RekeyRequest) -> Result<RekeyView, ServiceError>;
}
pub struct UnsealOpts { pub accept_rollback: bool, pub accept_missing_checkpoint: bool }   // both false by default
/// passphrases: the passphrase slots to keep; empty with no other slot left → Validation (spec 04 §4.6).
pub struct RekeyRequest { pub full: bool, pub rotate_host_root: bool, pub passphrases: Vec<(SlotId, SecretString)> }
pub struct RekeyView { pub status: VaultStatus, pub rotated_host_root: bool, pub remac: Vec<(ControlTable, u32)>, pub checkpoint_key_endorsed: bool }
#[async_trait] pub trait MemoryService: Send + Sync {
    async fn recall(&self, c: &Caller, req: RecallRequest) -> Result<Vec<MemoryHit>, ServiceError>;
    async fn remember(&self, c: &Caller, req: RememberRequest) -> Result<String /*item_id*/, ServiceError>;
    /// ended_at_ms Some → spec 15 ForgetMode::Ended{ended_at_ms}; None → Retract
    async fn forget(&self, c: &Caller, item_id: &str, reason: Option<String>, ended_at_ms: Option<i64>) -> Result<(), ServiceError>;
    async fn timeline(&self, c: &Caller, q: TimelineQuery) -> Result<TimelineView, ServiceError>;
    async fn review_queue(&self, c: &Caller, page: PageReq) -> Result<Page<ReviewItemView>, ServiceError>;
    /// spec 15 ReviewDecision: Approve | Reject | EditAndApprove(RememberRequest) | Confirm
    async fn review(&self, c: &Caller, item_id: &str, d: ReviewDecisionRequest) -> Result<(), ServiceError>;
    async fn restore(&self, c: &Caller, item_id: &str) -> Result<String /*item_id*/, ServiceError>;
    async fn predicates(&self, c: &Caller) -> Result<Vec<PredicateView>, ServiceError>;
    async fn register_predicate(&self, c: &Caller, def: PredicateDefRequest) -> Result<(), ServiceError>;
    async fn import(&self, c: &Caller, ndjson: bytes::Bytes, file_sha256: [u8; 32]) -> Result<ImportReportView, ServiceError>;
    async fn export(&self, c: &Caller, include_history: bool) -> Result<BoxStream<'static, Result<serde_json::Value, ServiceError>>, ServiceError>;
    async fn reindex(&self, c: &Caller, req: ReindexRequest) -> Result<IndexStatusView, ServiceError>; // start | cancel | retry_dead
    async fn index_status(&self, c: &Caller) -> Result<IndexStatusView, ServiceError>;
}
#[async_trait] pub trait ScheduleService: Send + Sync {
    async fn list(&self, c: &Caller) -> Result<Vec<ScheduleView>, ServiceError>;
    async fn create(&self, c: &Caller, req: CreateSchedule) -> Result<ScheduleView, ServiceError>;
    async fn delete(&self, c: &Caller, id: &str) -> Result<(), ServiceError>;
}
#[async_trait] pub trait ProviderService: Send + Sync {
    async fn list(&self, c: &Caller) -> Result<Vec<ProviderView>, ServiceError>;
    async fn get(&self, c: &Caller, id: &ProviderId) -> Result<ProviderView, ServiceError>;
    async fn refresh(&self, c: &Caller, id: &ProviderId) -> Result<ProviderView, ServiceError>;
    /// spec 05 §4.10 self_test: Static, or Static then Canary (spends a little quota).
    /// One report per call, at its end. `accept_changes`: owner certification after a violation (spec 05 §4.10). Without
    /// `canary` → `Validation { field: "accept_changes" }`, nothing is run. `c` gives the audited actor and `via`.
    async fn self_test(&self, c: &Caller, id: &ProviderId, canary: bool, accept_changes: bool)
        -> Result<String /*self_test_id*/, ServiceError>;
    /// hold=true: no new turns start on this provider; resolves when in-flight turns finished (ProviderBusy after 60 s).
    async fn hold(&self, c: &Caller, id: &ProviderId, hold: bool) -> Result<ProviderView, ServiceError>;
    /// The verbatim quote set shipped for this provider (spec 05 §15) and its digest.
    async fn terms(&self, c: &Caller, id: &ProviderId) -> Result<TermsView, ServiceError>;
    /// Stores terms_ack_at_ms, terms_digest and terms_quote_set_version together (spec 13 provider_profiles CHECK,
    /// spec 05 §14.4) and audits provider.terms_acknowledged in the same transaction.
    /// TermsChanged if terms_digest is not the digest of the currently shipped quote set.
    async fn ack_terms(&self, c: &Caller, id: &ProviderId, terms_digest: [u8; 32], quote_set_version: u32) -> Result<ProviderView, ServiceError>;
}
#[async_trait] pub trait SkillService: Send + Sync {
    async fn list(&self, c: &Caller) -> Result<Vec<SkillMeta>, ServiceError>;
    async fn get(&self, c: &Caller, name: &str) -> Result<SkillDetail, ServiceError>;
    /// Parses and registers a SKILL.md (spec 12 §14): stores the version, enables it, audits the registration.
    async fn register(&self, c: &Caller, source_path: String, content: String) -> Result<SkillMeta, ServiceError>;
    /// Disables the skill for new runs; running runs keep their pinned (name, version, digest).
    async fn remove(&self, c: &Caller, name: &str) -> Result<SkillMeta, ServiceError>;
}
#[async_trait] pub trait AuditService: Send + Sync {
    async fn status(&self, c: &Caller) -> Result<AuditStatus, ServiceError>;
    async fn start_verify(&self, c: &Caller) -> Result<String /*job_id*/, ServiceError>;
    async fn export(&self, c: &Caller, q: AuditExportQuery) -> Result<BoxStream<'static, Result<AuditExportRow, ServiceError>>, ServiceError>;
    async fn checkpoint(&self, c: &Caller) -> Result<AuditStatus, ServiceError>;                 // spec 08 §7.3
    async fn acknowledge(&self, c: &Caller, found_seq: u64) -> Result<AuditStatus, ServiceError>; // spec 08 §6.4
    /// spec 08 §8.6 restore acceptance; scope None = every chain. VaultSealed while sealed,
    /// Conflict(NothingSuperseded) when no chain has checkpoints beyond its restored head, VerifyFailed on any other Error finding.
    async fn accept_restore(&self, c: &Caller, scope: Option<WorkspaceId>) -> Result<AuditStatus, ServiceError>;
    /// spec 08 §7.2 `KEY_FILE_MISMATCH` recovery (sensitive, §3.6): rewrites keys.jsonl to the entries whose
    /// endorsement chain ends at the derived key, appends audit.signing_key_pinned { repinned: true, dropped_entries }
    /// and resumes signing. VaultSealed while sealed.
    async fn repin_signing_key(&self, c: &Caller) -> Result<RepinView /*key_id, public_key, dropped_entries*/, ServiceError>;
    async fn purge_scan(&self, c: &Caller, req: PurgeScanRequest) -> Result<PurgeScanView, ServiceError>; // spec 08 §9.2
    async fn purge(&self, c: &Caller, scan_id: String, reason: PurgeReason) -> Result<PurgeReportView, ServiceError>;
    /// spec 08 §9.2 step 4: the CLI ran rewrite_redacted_tables as daromadar_owner; appends the second
    /// audit.leak_purge_completed { physical_removal: rewritten_pg }. NotFound unless the scan's latest
    /// audit.leak_purge_completed says pending_owner (read from the chain, so no 1-hour scan lifetime applies).
    async fn purge_physical_done(&self, c: &Caller, scan_id: String) -> Result<PurgeReportView, ServiceError>;
}
pub enum PurgeScanRequest { Handle(VaultHandle), Value(SecretInput) }   // Value: from a no-echo prompt only
#[async_trait] pub trait AnalyticsService: Send + Sync {
    /// spec 08 §17 reports: usage | cache | loops | approvals | quota. Unavailable(ClickHouse) when it is down,
    /// except `usage` with source = Pg, which reads PostgreSQL `turns` totals.
    async fn report(&self, c: &Caller, name: StatsReport, params: StatsParams) -> Result<AnalyticsTable, ServiceError>;
    async fn backlog(&self, c: &Caller, dead: bool) -> Result<BacklogView, ServiceError>;           // PostgreSQL only
    async fn rebuild(&self, c: &Caller, table: Option<String>, since_ms: Option<i64>) -> Result<u64 /*rows enqueued*/, ServiceError>;
    async fn retry_dead(&self, c: &Caller) -> Result<u64, ServiceError>;
}
#[async_trait] pub trait SandboxService: Send + Sync {            // spec 06
    async fn status(&self, c: &Caller) -> Result<SandboxStatusView, ServiceError>;   // runs spec 06's preflight
    async fn volumes(&self, c: &Caller) -> Result<Vec<VolumeView>, ServiceError>;
    /// ResourceInUse while a run holds the volume's or profile's lock (spec 06 volume locks).
    async fn remove_project_volume(&self, c: &Caller, project: &str) -> Result<(), ServiceError>;
    async fn reset_browser_profile(&self, c: &Caller, profile: &str) -> Result<(), ServiceError>;
    /// Clears the project volume's taint record (spec 06 §12.2) and audits `sandbox.volume_marked_trusted`;
    /// sensitive (§3.6). ResourceInUse while a run holds the volume's lock.
    async fn mark_volume_trusted(&self, c: &Caller, project: &str) -> Result<VolumeView, ServiceError>;
}
#[async_trait] pub trait ArtifactService: Send + Sync {
    async fn meta(&self, c: &Caller, id: ArtifactId) -> Result<ArtifactMeta, ServiceError>;
    async fn open(&self, c: &Caller, id: ArtifactId, range: Option<(u64, u64)>) -> Result<BoxStream<'static, Result<bytes::Bytes, ServiceError>>, ServiceError>;
}
#[async_trait] pub trait NotificationService: Send + Sync {
    async fn list(&self, c: &Caller, unread_only: bool, page: PageReq) -> Result<Page<NotificationView>, ServiceError>;
    async fn mark_read(&self, c: &Caller, id: NotificationId) -> Result<(), ServiceError>;
}
#[async_trait] pub trait DoctorService: Send + Sync {
    async fn checks(&self, c: &Caller) -> Result<Vec<DoctorCheck>, ServiceError>; // check catalogue: spec 10
}
#[async_trait] pub trait LifecycleService: Send + Sync {
    fn health(&self) -> Health;          // Starting | Ok | Degraded(Vec<Dependency>) | Stopping
    fn meta(&self) -> MetaView;          // versions, boot_id, started_at_ms, dev_build (feature dev-tools)
    async fn rotate_local_token(&self, c: &Caller) -> Result<ApiTokenId, ServiceError>;
    /// Same as SIGHUP (§10): re-reads routing.toml and policy.toml; dry_run returns the diffs only.
    async fn reload_config(&self, c: &Caller, dry_run: bool) -> Result<ConfigReloadResult, ServiceError>;
}

// The daemon's adapter holds K_auth (§3.1). It writes `auth_mac` on every insert and on every change of a MAC'd
// field (set_password, insert_session, mark_reauth, token issue/rotation), and verifies it on every read. A read
// row whose MAC fails is returned as None after the adapter records `auth.mac_invalid`, so the console never
// builds a Caller from an unverified row. FakeAuthStore can inject a MAC failure for tests.
#[async_trait] pub trait AuthStore: Send + Sync {   // daemon adapts spec 13's ControlStore to this
    async fn owner_credential(&self, ws: WorkspaceId) -> Result<Option<CredentialRow>, ServiceError>;
    async fn record_login_failure(&self, actor: ActorId, locked_until_ms: Option<i64>) -> Result<u32, ServiceError>;
    async fn reset_login_failures(&self, actor: ActorId) -> Result<(), ServiceError>;
    async fn set_password(&self, actor: ActorId, phc: String, now_ms: i64) -> Result<(), ServiceError>;
    async fn insert_session(&self, row: SessionRow) -> Result<(), ServiceError>;
    async fn session_by_hash(&self, token_hash: [u8; 32]) -> Result<Option<SessionRow>, ServiceError>;
    async fn touch_session(&self, id: SessionId, last_seen_ms: i64, idle_expires_ms: i64) -> Result<(), ServiceError>;
    async fn mark_reauth(&self, id: SessionId, at_ms: i64) -> Result<(), ServiceError>;
    async fn revoke_session(&self, id: SessionId, at_ms: i64) -> Result<(), ServiceError>;
    async fn revoke_sessions_except(&self, actor: ActorId, keep: Option<SessionId>, at_ms: i64) -> Result<u32, ServiceError>;
    async fn list_sessions(&self, actor: ActorId) -> Result<Vec<SessionRow>, ServiceError>;
    async fn token_by_hash(&self, token_hash: [u8; 32]) -> Result<Option<ApiTokenRow>, ServiceError>;
    async fn touch_token(&self, id: ApiTokenId, at_ms: i64) -> Result<(), ServiceError>;
}
```

Every id newtype used here (`WorkspaceId`, `ActorId`, `RunId`, `CallId`, `ApprovalId`, `GrantId`, `ArtifactId`,
`SessionId`, `ApiTokenId`, `NotificationId`, `ScheduleId`) is defined in `daromadar-types`, as spec 13 §12 decides;
`daromadar-console::wire` defines none of its own. `VaultHandle` is validated against the brief §4 regex at
deserialisation.

## 7. `/api/v1`

### 7.1 Conventions

- Versioning: the path prefix `/api/v1`. Within v1 changes are additive only: new fields, endpoints and event types.
  Clients ignore unknown fields and unknown SSE event types. `GET /api/v1/meta` reports `api_version: 1`.
- Ids are lowercase hyphenated UUID strings. Times are `*_ms` integers (ms since the Unix epoch). Enums are snake_case
  strings. Usage fields are nullable, with a `source` (`reported | derived | unavailable`, brief §10).
- Pagination: `?limit=` (default 50, max 200) and `?cursor=` (opaque base64url). Responses carry
  `{"items": [...], "next_cursor": "…" | null}`.
- `POST /api/v1/runs` honours `Idempotency-Key` (1–64 chars `[A-Za-z0-9_-]`). A repeat with the same key returns the
  same run with `200` instead of `201`. The CLI sends a fresh UUIDv7 per invocation so that an HTTP retry never creates
  two runs. Storage: a unique `(workspace_id, client_request_id)` on `daromadar.runs` (spec 13).
- Error body: `{"error":{"code":"<code>","message":"<fixed text>","error_id":"<uuid>"|null,"details":{…}}}`.

| code | HTTP | CLI exit | meaning |
|---|---|---|---|
| `unauthenticated` | 401 | 4 | missing/invalid/revoked token or session |
| `reauth_required` | 401 | 4 | sensitive action without fresh reauth (§3.6) |
| `csrf_failed` / `forbidden_origin` | 403 | 4 | HTML routes only |
| `not_found` | 404 | 5 | includes other-workspace objects |
| `conflict` (`details.kind`: `already_decided`, `digest_mismatch`, `already_exists`, `run_terminal`, `no_open_question`, `provider_busy`, `terms_changed`, `resource_in_use`, `not_indeterminate`, `scan_expired`, `not_resumable`, `not_latest_detection`, `nothing_superseded`, `vault_quarantined`) | 409 | 6 | |
| `verify_failed` | 409 | 9 | `audit acknowledge --restore` refused: the verifier reported an Error finding other than those about the superseded checkpoints (spec 08 §8.6 step 2); nothing changed |
| `expired` | 410 | 13 | approval expired |
| `unsupported_media_type` | 415 | 1 | body not JSON |
| `validation_failed` (`details.field`) | 422 | 2 | |
| `decision_not_offered` (`details.milestone`) | 422 | 2 | an approval decision kind that this build does not offer yet; until `m4-policy`, `allow_for_run` and `always_allow_scoped` (§7.2) |
| `vault_sealed` | 423 | 8 | vault data routes and the control-MAC writes of §7.2 (Allow* decisions, policy activation: message "unseal the vault to activate a policy", spec 07 §9.2) |
| `policy_denied` | 403 | 7 | e.g. a schedule the owner policy forbids |
| `rate_limited` | 429 (`Retry-After`) | 4 | login/reauth/unseal throttle |
| `payload_too_large` | 413 | 2 | |
| `unavailable` (`details.dependency`) | 503 | 12 | PG, ClickHouse (e.g. a `stats` report), provider, sandbox, daemon stopping |
| `internal` | 500 | 1 | details only in the daemon log under `error_id` |

### 7.2 Endpoints

Auth column: `—` none, `T` bearer token, `R` token + fresh reauth (§3.6).

At M2 (spec 11 §3.4, decision 57) the API is the subset the CLI needs, among it `POST /api/v1/runs/{run_id}/cancel`,
`…/resume` and `…/answer`. A decision of kind `allow_for_run` or `always_allow_scoped` gets 422
`decision_not_offered` (`details.milestone = "m4-policy"`, the message naming `m4-policy`) until `m4-policy`, and
nothing is written; the routes of later milestones are added with them.

| method | path | auth | request | response |
|---|---|---|---|---|
| GET | `/api/v1/health` | — | | `{"status":"starting\|ok\|degraded\|stopping"}`; a build with feature `dev-tools` adds `"dev_build":true` (absent in a release build), the surface of spec 00 §3.4's "development build" notice that the CLI and the acceptance tests read until the console and `doctor` exist |
| GET | `/api/v1/meta` | T | | `{"daemon_version","api_version":1,"schema_versions":{"daromadar":n,"zaamin":n,…},"boot_id","started_at_ms","workspace_id","console_url","dev_build":bool}` |
| POST | `/api/v1/auth/reauth` | T | `{"password"}` | `{"reauth_token","expires_at_ms"}` |
| GET | `/api/v1/auth/sessions` | T | | `{"items":[{"session_id","created_at_ms","last_seen_at_ms","user_agent","current":false}]}` |
| POST | `/api/v1/auth/sessions/{session_id}/revoke` | T | | 204 |
| POST | `/api/v1/auth/password` | R | `{"new_password"}` | 204 (all sessions revoked) |
| POST | `/api/v1/auth/tokens/local/rotate` | R | | `{"token_id","path"}` (new value only in the file) |
| GET | `/api/v1/doctor` | T | | `{"checks":[DoctorCheck]}` |
| POST | `/api/v1/config/reload` | T if `dry_run`, else R | `{"dry_run":true}` | `{"routing":{"changed":bool,"errors":[]},"policy":PolicyReloadResult}` (same as SIGHUP, §10) |
| POST | `/api/v1/runs` | T | `{"prompt","provider"?,"skill"?,"continue_run_id"?,"title"?,"trusted_origins"?:["https://…"]}` (+`Idempotency-Key`) | 201/200 `RunSummary` |
| GET | `/api/v1/runs` | T | `?status=&origin=&provider=&since_ms=&limit=&cursor=` | `Page<RunSummary>` |
| GET | `/api/v1/runs/{run_id}` | T | | `RunDetail` |
| GET | `/api/v1/runs/{run_id}/transcript` | T | `?after_seq=0&limit=200` | `{"items":[TranscriptEvent],"next_after_seq"}` |
| GET | `/api/v1/runs/{run_id}/tool-calls` | T | `?limit=&cursor=` | `Page<ToolCallView>` |
| POST | `/api/v1/runs/{run_id}/tool-calls/{call_id}/annotation` | T | `{"verdict":"happened\|did_not_happen","note"?}` | `ToolCallView`; 409 `not_indeterminate` |
| GET | `/api/v1/runs/{run_id}/usage` | T | | `{"turns":[TurnUsage],"totals":UsageTotals}` |
| GET | `/api/v1/runs/{run_id}/events` | T | `Last-Event-ID`, `?rows_after_version=` (§8.3) | SSE (§8) |
| POST | `/api/v1/runs/{run_id}/cancel` | T | `{"reason"?,"with_schedules":false}` | 202 `RunSummary` |
| POST | `/api/v1/runs/{run_id}/resume` | T | | 202 `RunSummary`; 409 `not_resumable` (spec 12 `RunService::resume`, spec 07 §12.6) |
| POST | `/api/v1/runs/{run_id}/answer` | T | `{"question_id","text"}` (`question_id` = the open question's `notification_id`) | 202; 409 `no_open_question` |
| POST | `/api/v1/runs/{run_id}/approvals/deny-all` | T | `{"feedback"}` | `{"denied":n}` |
| GET | `/api/v1/events` | T | `Last-Event-ID` (workspace audit `seq`) | SSE global (§8) |
| GET | `/api/v1/approvals` | T | `?state=pending\|decided\|all&run_id=&limit=&cursor=` | `Page<ApprovalView>` |
| GET | `/api/v1/approvals/{approval_id}` | T | | `ApprovalView` |
| POST | `/api/v1/approvals/{approval_id}/decision` | T (no reauth for any decision, D8) | `DecisionRequest` | `{"approval":ApprovalView,"grant_id"?}`; 409 / 410 |
| POST | `/api/v1/approvals/{approval_id}/tribunal` | T | `{"providers"?:[…]}` | 202 `{"tribunal_id"}` |
| GET | `/api/v1/grants` | T | `?scope=run\|permanent&run_id=&include_revoked=false` | `Page<GrantView>` |
| POST | `/api/v1/grants/{grant_id}/revoke` | T | `{"reason"?}` | `GrantView` |
| GET | `/api/v1/policy` | T | | `PolicyView` |
| GET | `/api/v1/policy/policies/{policy_id}` | T | | `{"policy_id","text","annotations":{}}` |
| GET | `/api/v1/policy/compiled` | T | | `{"policy_version_id","cedar_text"}` |
| GET | `/api/v1/policy/explain/{call_id}` | T | | `{"call_id","verdict","rule_ids":[],"obligations":[],"grants":[],"policy_version_id","policy_text","text_status":"verified\|unverified\|builtin_sealed"}` (spec 07 §9.5) |
| GET | `/api/v1/policy/suggestions` | T | | `{"items":[{"rule_toml","evidence":[approval_id]}]}` |
| POST | `/api/v1/policy/check` | T | `{"tool","args":{},"run_id"?,"taint"?:["web",…]}` | `PolicyCheckResult` |
| POST | `/api/v1/policy/reload` | T if `dry_run`, else R | `{"dry_run":true}` | `{"version"?,"diff":{"added":[],"removed":[],"changed":[]},"errors":[]}` |
| GET | `/api/v1/vault/status` | T | | `VaultStatus` |
| POST | `/api/v1/vault/unseal` | T; R when `accept_rollback` or `accept_missing_checkpoint` is `true` | `{"slot":"passphrase","passphrase"}` \| `{"slot":"keychain"}`, plus `"accept_rollback":false`, `"accept_missing_checkpoint":false` (spec 04 `UnsealOptions`; either `true` with `slot: keychain` → 422 `accept_rollback`) | `VaultStatus`; 409 `vault_quarantined` when the vault is quarantined and the matching flag is not set |
| POST | `/api/v1/vault/seal` | T | | `VaultStatus` |
| POST | `/api/v1/vault/rekey` | R | `{"full":false,"rotate_host_root":false,"passphrases":[{"slot_id","passphrase"}]}` | `RekeyView`; 423 `vault_sealed`; 409 `vault_quarantined`; 422 `passphrases` when no slot would remain |
| GET | `/api/v1/vault/secrets` | T | `?namespace=` | `{"items":[SecretMeta]}` |
| GET | `/api/v1/vault/secrets/{ns}/{key}` | T | | `SecretMeta` |
| PUT | `/api/v1/vault/secrets/{ns}/{key}` | R | `{"kind":"bearer\|api-key\|basic\|web-login\|oauth2\|opaque","header"?,"value","pins":[PinSpec],"allow_wildcard":false}` (create only; kind names of spec 04 §8.1, `header` only and required for `api-key`; at least one pin, spec 04 §10.1) | 201 `SecretMeta`; 409 if exists; 422 `pins` for zero pins |
| POST | `/api/v1/vault/secrets/{ns}/{key}/rotate` | R | `{"value"}` | `SecretMeta` |
| POST | `/api/v1/vault/secrets/{ns}/{key}/pins` | R | `{"pins":[PinSpec],"allow_wildcard":false}` | `SecretMeta` |
| DELETE | `/api/v1/vault/secrets/{ns}/{key}` | R | | 204 |
| POST | `/api/v1/vault/secrets/{ns}/{key}/totp` | R | `{"otpauth_uri"}` \| `{"secret_base32","algorithm","digits","period_s"}`, plus `"verify_code"` (no pins: the new version keeps the secret's pins) | 200 `SecretMeta` (new version of the existing `web-login` secret, spec 04 §8.1 `cas_replace`); 404; 422 `verify_code`, or `kind` when the secret is not `web-login` |
| POST | `/api/v1/memory/recall` | T | `{"query","k":10,"as_of_ms"?,"valid_at_ms"?,"include_quarantined":false}` | `{"items":[MemoryHit]}` |
| POST | `/api/v1/memory/remember` | T | `{"text","kind":"note\|fact","subject"?,"predicate"?,"object"?,"valid_from_ms"?}` | 201 `{"item_id"}` |
| POST | `/api/v1/memory/forget` | T | `{"item_id","reason"?,"ended_at_ms"?}` | 204; 422 `ended_at` when `ended_at_ms` is given for a target that is not a fact version (spec 15 §9.1) |
| GET | `/api/v1/memory/timeline` | T | `?entity=&predicate=&as_of_ms=&valid_at_ms=` | `TimelineView` |
| GET | `/api/v1/memory/review` | T | `?run_id=&kind=&inferred=&limit=&cursor=` | `Page<ReviewItemView>` (spec 15 §10.2 `ReviewItem`) |
| POST | `/api/v1/memory/review/{item_id}/decision` | T | `{"decision":"approve\|reject\|confirm\|edit","replacement"?:RememberRequest}` | 204 |
| POST | `/api/v1/memory/restore` | T | `{"item_id"}` | 201 `{"item_id"}` |
| GET | `/api/v1/memory/predicates` | T | | `{"items":[PredicateView]}` |
| POST | `/api/v1/memory/predicates` | R | `{"name","cardinality":"functional\|multi","object":"node\|text","description"?}` (spec 15 §11.5, spec 03 `Cardinality`) | 201; 409 `already_exists` on a conflicting definition |
| POST | `/api/v1/memory/import` | R | `application/x-ndjson` body of spec 15 `ImportRecord`s (cap 16 MiB), header `X-Content-SHA256` | `ImportReportView` |
| GET | `/api/v1/memory/export` | T | `?include_history=false` | `application/x-ndjson` stream of spec 15 `ExportRecord`s |
| GET | `/api/v1/memory/index` | T | | `IndexStatusView` |
| POST | `/api/v1/memory/reindex` | T | `{"action":"start\|cancel\|retry_dead","model"?}` | 202 `IndexStatusView` |
| GET | `/api/v1/schedules` | T | | `{"items":[ScheduleView]}` |
| POST | `/api/v1/schedules` | T | `CreateSchedule`: `{"name","cron","tz","prompt","provider"?,"skill"?,"misfire":"skip\|run_once\|run_all","end_at_ms"?,"overlap"?:"skip\|queue\|allow"}`. `end_at_ms` (spec 16's `end_at`, as ms per §7.1) is cron only. `overlap` defaults to `schedule.default_overlap`. Both are validated as in spec 16 §5.4.25 | 201 `ScheduleView` (carries `end_at_ms`, `overlap` and `state`, which can be `finished`); 422 `end_at` or `overlap` when spec 16 §5.4.25's validation fails (`end_at` without `cron` included) |
| DELETE | `/api/v1/schedules/{schedule_id}` | T | | 204 |
| GET | `/api/v1/providers` | T | | `{"items":[ProviderView]}` |
| GET | `/api/v1/providers/{provider_id}` | T | | `ProviderView` |
| POST | `/api/v1/providers/{provider_id}/refresh` | T | | `ProviderView` |
| POST | `/api/v1/providers/{provider_id}/self-test` | T | `{"canary":true,"accept_changes":false}` | 202 `{"self_test_id"}` (result via SSE `provider` and `ProviderView.last_self_test`, matched by `last_self_test.self_test_id`). `accept_changes` absent = `false`; `accept_changes: true` with `canary: false` → 422 `validation_failed` (`details.field = "accept_changes"`), nothing is run |
| POST | `/api/v1/providers/{provider_id}/hold` | T | `{"hold":true}` | `ProviderView`; 409 `provider_busy` |
| GET | `/api/v1/providers/{provider_id}/terms` | T | | `TermsView` |
| POST | `/api/v1/providers/{provider_id}/terms-ack` | R | `{"terms_digest":"sha256:…","quote_set_version"}` | `ProviderView`; 409 `terms_changed` |
| GET | `/api/v1/skills` | T | | `{"items":[SkillMeta]}` |
| GET | `/api/v1/skills/{name}` | T | | `SkillDetail` |
| POST | `/api/v1/skills` | R | `{"source_path","content"}` (SKILL.md text, cap 256 KiB) | 201 `SkillMeta`; 409 `already_exists` (same name and version) |
| POST | `/api/v1/skills/{name}/update` | R | `{"source_path","content"}` | `SkillMeta` (new version) |
| POST | `/api/v1/skills/{name}/remove` | T | | `SkillMeta` (`enabled:false`) |
| GET | `/api/v1/stats/{report}` | T | `report` = `usage\|cache\|loops\|approvals\|quota`; spec 08 §17.5 parameters as query string (`since_ms`, `until_ms`, `by`, `min_turns`, `min_repeats`, `min_failures`, `min_asks`, `provider`); `usage` also `source=clickhouse\|pg` (default `clickhouse`) | `{"columns":[…],"rows":[[…]]}`; 503 `unavailable{dependency:"clickhouse"}` when ClickHouse is down (not for `source=pg`) |
| GET | `/api/v1/stats/backlog` | T | `?dead=false` | `BacklogView` (PostgreSQL `telemetry_outbox`) |
| POST | `/api/v1/stats/rebuild` | T | `{"table"?,"since_ms"?}` | 202 `{"rows_enqueued"}` |
| POST | `/api/v1/stats/retry-dead` | T | | `{"rows_reset"}` |
| GET | `/api/v1/audit/status` | T | | `AuditStatus` |
| POST | `/api/v1/audit/verify` | T | | 202 `{"job_id"}` (result via SSE `audit`) |
| GET | `/api/v1/audit/export` | T | `?from_seq=&to_seq=&include_payloads=false` | `application/x-ndjson` stream of `AuditExportRow` |
| POST | `/api/v1/audit/checkpoint` | T | `{"workspace_id"?}` | `AuditStatus` |
| POST | `/api/v1/audit/acknowledge` | R | `{"workspace_id","found_seq"}` (head mismatch, spec 08 §6.4) \| `{"restore":true,"workspace_id"}` or `{"restore":true,"all_workspaces":true}` (restore acceptance, spec 08 §8.6) | `AuditStatus` (hold cleared, signing resumed; for `restore`, superseded checkpoints archived and checkpoint `M+1` signed); 409 `not_latest_detection`; for `restore`: 423 `vault_sealed`, 409 `nothing_superseded`, 409 `verify_failed` |
| POST | `/api/v1/audit/pubkey/repin` | R | | `{"key_id","public_key","dropped_entries"}` (spec 08 §7.2: rewrites `keys.jsonl` with the entries whose endorsement chain ends at the derived key, appends `audit.signing_key_pinned { repinned: true, dropped_entries }`, resumes signing); 423 `vault_sealed` |
| POST | `/api/v1/audit/purge-scan` | R | `{"handle":"vault://…"}` \| `{"value"}` (`SecretInput`, 64 KiB cap), `"all_workspaces"?:false` | `{"scan_id","expires_at_ms","counts":{…},"locations":[{"table","key","column"}]}` (no values, no ranges, no digests) |
| POST | `/api/v1/audit/purge` | R | `{"scan_id","reason":"leaked_secret\|personal_data\|operator"}` \| `{"scan_id","physical_done":true}` (spec 08 §9.2 step 4, after the CLI's owner-role rewrite) | `{"counts":{…,"stale"},"backups_older_than_purge":[path],"physical_removal","message"|null}`. `counts.stale` = scan locations left unpurged in this pass (spec 08 §9.2 defines when a location is stale); when it is non-zero, `message` tells the owner to run `purge-scan` again. 409 `scan_expired`; `physical_done`: 404 unless the scan's latest `audit.leak_purge_completed` says `pending_owner` |
| GET | `/api/v1/sandbox/status` | T | | `SandboxStatusView` (preflight results, engine, images, running containers, scrubbed stderr ring of the browser bridge) |
| GET | `/api/v1/sandbox/volumes` | T | | `{"items":[VolumeView]}` (project volumes and browser profiles) |
| DELETE | `/api/v1/sandbox/volumes/project/{name}` | T | | 204; 409 `resource_in_use` |
| POST | `/api/v1/sandbox/volumes/project/{name}/mark-trusted` | R | | `VolumeView` (taint empty); 409 `resource_in_use` |
| POST | `/api/v1/sandbox/browser-profiles/{name}/reset` | T | | 204; 409 `resource_in_use` |
| GET | `/api/v1/artifacts/{artifact_id}` | T | | `ArtifactMeta` |
| GET | `/api/v1/artifacts/{artifact_id}/content` | T | `Range` (bytes) | octet-stream, attachment, `X-Content-SHA256` |
| GET | `/api/v1/notifications` | T | `?unread=true&limit=&cursor=` | `Page<NotificationView>` |
| POST | `/api/v1/notifications/{id}/read` | T | | 204 |
| * | `/api/v1/devices/*` | — | reserved (§3.8) | 404 in v1 |

Vault routes other than `status`, `unseal` and `seal` return `423 vault_sealed` while the vault is sealed, because
authenticated secret heads need the head key (spec 04). Secret `value`, `passphrase`, `password` and
`secret_base32` fields deserialise into `SecretInput`, are zeroized after use, and never appear in any response, log
or error. No route returns a stored secret value (spec 04 `tijori reveal` is CLI-only and never reached through the
daemon).

Authority-bearing control rows (grants, approval decisions, schedules, policy versions, skill enablement) carry a MAC
keyed from tijori `derive_subkey("daromadar.control-mac/v1")` (spec 13 owns the columns, spec 07 and 12 the checks).
Writing one needs the key, so while the vault is sealed these routes return `423 vault_sealed` without acting:
approval `decision` with `allow_once`, `allow_for_run` or `always_allow_scoped` (spec 12 §7.3: the decision and its
grants cannot be MAC'd), `policy/reload` and `config/reload` with `dry_run=false` when the policy changed (spec 07
`ReloadError::VaultSealed`; message "unseal the vault to activate a policy"; nothing is recorded and the active
version stays), `POST /schedules`, and `POST /skills` / `skills/{name}/update`. A `deny` decision and `deny-all`
need no MAC (a denial authorises nothing, spec 12 §7.3) and work while sealed, as do revoking a grant, deleting a
schedule and removing a skill, which reduce authority. The console disables the affected buttons and shows the
unseal form.

### 7.3 DTO sketches (`daromadar_console::wire`)

```json
RunSummary   {"run_id","title","status":"queued|running|waiting_approval|waiting_user|waiting_quota|waiting_unseal|sleeping|completed|failed|cancelled",
              "origin":"interactive|scheduled|followup|api","skill":null,"providers_used":["claude"],"taint":["web"],
              "pending_approvals":0,"created_at_ms","updated_at_ms","usage":UsageTotals}
RunDetail    RunSummary + {"attempts":[AttemptView],
              "open_question":{"question_id":"<notification_id>","text","options":[],"trust":"owner|daemon|untrusted",
                               "asked_at_ms","deadline_ms"|null}|null,
              "wait":{"key","deadline_ms"|null}|null,              // spec 13 runs.wait_key, wait_deadline_ms
              "notifications":[NotificationView],                  // newest 100 of the run, labelled (§4.5)
              "trace_id"|null,"last_seq","artifacts":[ArtifactMeta]}
TranscriptEvent {"seq","turn_no","attempt","kind":"<spec 12 kind>","trust":"owner|daemon|trusted_tool|untrusted",
              "text"|null,"call_id"|null,"approval_id"|null,"artifact_id"|null,"truncated":false,"created_at_ms"}
ToolCallView {"call_id","turn_no","attempt","tool","class":"read|idempotent_write|effect",
              "state":"requested|denied|pending_approval|allowed|approved|executing|done|failed|indeterminate|rejected|expired|cancelled",
              "deny_source":"policy|approval|policy_recheck|…"|null,"fail_kind":"handler|reeval_blocked|binding_changed|…"|null,
              "call_digest":"sha256:…","resource":"https://api.example.com"|null,"result_summary"|null,"artifact_id"|null,
              "owner_annotation":{"verdict":"happened|did_not_happen","note"|null,"at_ms"}|null,
              "requested_at_ms","finished_at_ms"|null,"version"}
TurnUsage    {"turn_no","attempt","provider","model","input_tokens"|null,"cached_input_tokens"|null,"output_tokens"|null,
              "reasoning_tokens"|null,"source":"reported|derived|unavailable","latency_ms","compacted":false,"cost_estimate_usd"|null,
              "version"}                                     // the turn attempt row's change_seq, as AttemptView
ApprovalView {"approval_id","run_id","call_id","state":"pending|approved|rejected|expired|cancelled","tool","action",
              "summary":{"title","details":[["key","value"]]},"args_display","args_truncated":false,"resource"|null,"call_digest","taint":[],
              "obligations":[{"kind":"rule_ask","rule_id","reason"},{"kind":"taint_step_up","taint":["web"]},
                             {"kind":"soft_budget","budget","used","limit"}],
              "always_scope":{"obligation_kind","rule_id"|null,"action","resource_constraint"},
              "tribunal":[{"provider","verdict":"approve|reject|abstain","summary"}],
              "created_at_ms","expires_at_ms"|null,
              "decided":{"decision","by_actor_id","at_ms","feedback"|null,"grant_id"|null,"audit_seq"}|null}
DecisionRequest {"decision":"allow_once|allow_for_run|always_allow_scoped|deny","feedback"|null,"expected_call_digest"}
GrantView    {"grant_id","scope":"run|permanent","run_id"|null,"obligation_kind","rule_id"|null,"action",
              "resource_constraint","approval_id","created_at_ms","expires_at_ms"|null,"revoked_at_ms"|null}
VaultStatus  {"sealed":true,"quarantine":"rollback_detected|checkpoint_missing|checkpoint_invalid|vault_mac_invalid|head_mac_invalid|unknown_slot|slot_set_changed"|null,
              "key_slots":["passphrase","keychain"],"secret_count"|null,"checkpoint":{"counter","at_ms"}|null}
SecretMeta   {"handle":"vault://github/token","kind":"bearer|api-key|basic|web-login|oauth2|opaque","pins":[PinSpec],
              "current_version","created_at_ms","updated_at_ms","totp":{"algorithm":"sha1|sha256|sha512","digits","period_s"}|null}
PinSpec      {"origin":"https://host[:port]","path_prefix"|null} | {"env":"NAME"}      // spec 04 §10.1 Origin | EnvVar
AttemptView  {"turn_no","attempt","provider","outcome","started_at_ms","ended_at_ms"|null,"version"}
ProviderView {"provider_id","enabled","auth":"subscription|api_key","allow_unattended","cli_version"|null,
              "version_status":"certified|uncertified|unsupported","login":{"state":"logged_in|logged_out|unknown","checked_at_ms"},
              "terms":{"acknowledged_at_ms"|null,"current":bool}|null,       // null for api:* providers
              "quota":{"status":"allowed|allowed_warning|rejected|unknown","utilization"|null,"resets_at_ms"|null},
              "held":false,"last_self_test":SelfTest|null,
              "last_failed_canary":SelfTest|null}                             // what --accept-changes would accept
SelfTest     {"self_test_id","ok","at_ms","kind":"static|canary","version"|null,"binary_sha256":"sha256:…"|null,
              "differences":[{"field":"skills|agents|slash_commands|api_key_source","change":"added|removed","name"}],
              "findings":[…]}
TermsView    {"provider_id","quote_set_version","text","terms_digest":"sha256:…","label":"owner's risk decision D4, not vendor policy"|null,
              "acknowledged_at_ms"|null,"acknowledged_digest"|null}
NotificationView {"notification_id","run_id"|null,"kind","severity":"info|warning|action_required","title","body",
              "trust":"owner|daemon|untrusted","source_taint":["web",…],"read_state":"unread|read|dismissed",
              "response_state":"open|answered|expired|cancelled"|null,"created_at_ms"}
DoctorCheck  {"id","title","status":"pass|warn|fail|skip","detail","fix"|null}
```

`DoctorCheck.status` uses spec 10's `CheckStatus` values (`pass | warn | fail | skip`). `TermsView.text` is spec 05
§15's verbatim quote set for that vendor, compiled into `daromadar-providers`; `terms_digest = SHA-256` of exactly
that text (spec 05 §14.4). `NotificationView.kind` values are spec 13's. `ProviderView.last_self_test.self_test_id`
is the id returned by `POST …/self-test`, stored in spec 05's `SelfTestReport`, i.e. in the `provider_profiles`
`last_selftest_report` jsonb, so a client can tell its own self-test result from an earlier one. `last_failed_canary` is
spec 05's `last_failed_canary_report`. The names in `differences` come from the vendor and are shown as escaped plain
text.

`ToolCallView.deny_source` and `fail_kind` carry spec 13's `tool_calls` CHECK values unchanged (spec 12 owns their
meaning): a failed post-approval re-check is `failed` with `reeval_blocked` or `binding_changed`, an inline re-check
failure is `denied` with `policy_recheck`, and `rejected` is only ever the owner's decision. A scrubber hit shows as
`[REDACTED:<handle>]` in `result_summary` and does not change `state` (spec 16 §7.4).

`AttemptView.version` and `ToolCallView.version` are the row's `change_seq` (spec 13 §9.5): per run, unique and
increasing in commit order across both tables. A client keeps, per row, the copy with the larger `version` (§8.1).

`DecisionRequest.feedback` is required to be non-null for `deny` (an empty string is allowed and stored as NULL).
`TranscriptEvent.kind` values are defined by spec 12. A `turn_input` row stores receipts as references; `text` is
rendered with spec 12 §11.5's join and current redactions, and `trust` is `untrusted` when a joined part is. Consoles and the
CLI render unknown kinds as generic rows.

## 8. Server-sent events

### 8.1 Streams

| stream | HTML (cookie) | JSON (token) | content |
|---|---|---|---|
| run | `GET /runs/{id}/events` | `GET /api/v1/runs/{id}/events` | transcript events of one run (durable, resumable by `messages.seq`) + state events for that run (ledger rows, turn attempts, approvals, usage; ledger and attempt objects carry `version` = their `change_seq`, spec 13 §9.5, and the snapshot refreshes them) |
| global | `GET /events` | `GET /api/v1/events` | state events for the workspace: runs, approvals, vault, providers, audit, notifications (durable changes resumable by the workspace audit chain `seq`) |

Resume cursors (no new table): the run stream resumes from `daromadar.messages.seq` of that run; the global stream
resumes from `daromadar.audit_events.seq` of the caller's workspace chain (spec 08 §3; `sys` events are fanned out to
every workspace chain, so vault, provider and authentication changes are in it). Ledger and turn rows are not
replayed event by event. Every `tool_call`, `usage` and attempt object, live or in a `snapshot`, carries `version` =
the row's `change_seq` (spec 13 §9.5), and a client keeps, per row, the copy with the larger `version`, so a live
fetch and a snapshot can arrive in either order without an older copy overwriting a newer one. On every (re)connect
the `snapshot` carries the current rows; a JSON client that still holds rows may pass `?rows_after_version=<largest
version it holds>`, and the snapshot's `tool_calls` and `attempts` then contain only the rows changed since
(`RunService::rows_changed_since`, backed by spec 13 `LedgerStore::rows_changed_since`, pages of 200). v1 streams no ephemeral deltas (partial assistant text, reasoning); if one is added within v1 it carries no
`id`, is never resumed, and a reconnecting client relies on the snapshot and the committed transcript rows.

### 8.2 Event types

| event | id | data (JSON stream; the HTML stream carries the rendered fragment instead) | stream |
|---|---|---|---|
| `hello` | none | `{"api_version":1,"boot_id","stream":"run\|global","resumed_from"|null}` | both |
| `snapshot` | none | run: `{"run":RunDetail,"approvals":[ApprovalView],"tool_calls":[latest 50],"usage"}`; global: `{"active_runs":[RunSummary],"pending_approvals":{"count","oldest":[…5]},"vault_sealed","providers":[ProviderView],"unread_notifications"}` | both |
| `transcript` | `<seq>` | `TranscriptEvent` | run |
| `run_status` | none | `RunSummary` | both |
| `tool_call` | none | `ToolCallView` | run |
| `approval` | none | `ApprovalView` | both |
| `usage` | none | `TurnUsage` | run |
| `notification` | none | `NotificationView` | global |
| `vault` | none | `VaultStatus` | global |
| `provider` | none | `ProviderView` | global |
| `audit` | none | `AuditStatus` (also after a verify job) | global |
| `cursor` | `<audit seq>` | `{"audit_seq"}`: every durable change up to this workspace chain `seq` has been delivered as state events | global |
| `resync` | none | `{"reason":"lagged\|gap\|reconnect"}`, always followed by `snapshot` (+ transcript catch-up) | both |
| `end` | none | `{"status"}`. The run reached a terminal status; the server closes the stream | run |
| `auth_expired` | none | `{}`. Session or token expired or revoked; stream closes | both |
| `shutdown` | none | `{}`. The daemon is stopping; clients reconnect later | both |

Only `transcript` (run stream) and `cursor` (global stream) events carry an `id`. Under the SSE processing model the
last-event-id buffer is updated only by events that carry an `id` field, so state events leave the resume cursor
alone (WHATWG HTML server-sent events;
**Probe:** confirm with Chrome, Firefox and Safari `EventSource`). State events are idempotent snapshots of one
object. A client applies them by replacing that object, so order between different objects does not matter and
duplicates are harmless.

### 8.3 Ordering, resume and lag

Sources: (a) `daromadar.messages` rows for the run ordered by `seq`. Spec 13 allocates `seq` per run under the run's
row lock in the inserting transaction, so `seq` order equals commit order within a run. (b) `daromadar.audit_events`
of the workspace chain ordered by `seq`, gapless under the chain-head row lock (spec 08 §6), so `seq` order equals
commit order within a workspace. (c) The in-process bus
`tokio::sync::broadcast::Sender<BusEvent>` (capacity `console.sse_channel_capacity`, default 1024). The daemon
publishes to it: `daromadar-runtime` cannot name console types, so after each commit it calls spec 12's
`CommitObserver::committed(CommitHint)` (spec 12 §17.2), and the daemon's implementation maps each hint 1:1 onto a
`BusEvent` (`Transcript`, `Run` → `RunChanged`, `ToolCall` → `ToolCallChanged`, `Approval` → `ApprovalChanged`,
`Usage` → `UsageChanged`, `Notification`); the vault, provider, audit, session and token events come from the
daemon's own services. The audit appender publishes `AuditChanged{ws}` for every chain it appends to after the append
commits, including `before`/`after`-queue appends and `sys` fan-out appends. Publishing only after the commit follows
Codex: "Queue the card after commit" [consult: codex Q10].

```rust
pub enum BusEvent {
    Transcript { ws: WorkspaceId, run: RunId, seq: u64 },
    RunChanged { ws: WorkspaceId, run: RunId },
    ToolCallChanged { ws: WorkspaceId, run: RunId, call: CallId },
    ApprovalChanged { ws: WorkspaceId, run: RunId, approval: ApprovalId },
    UsageChanged { ws: WorkspaceId, run: RunId },
    Notification { ws: WorkspaceId, id: NotificationId },
    VaultChanged { ws: WorkspaceId }, ProviderChanged { provider: ProviderId },
    AuditChanged { ws: WorkspaceId }, SessionRevoked { session: SessionId }, TokenRevoked { token: ApiTokenId },
    Shutdown,
}
#[async_trait] pub trait EventFeed: Send + Sync {
    fn subscribe(&self) -> tokio::sync::broadcast::Receiver<BusEvent>;
    /// Current head `seq` of the caller's workspace audit chain.
    async fn audit_head(&self, c: &Caller) -> Result<u64, ServiceError>;
    /// Audit events of the caller's workspace with `after < seq <= after + limit`, mapped by the daemon to the console
    /// object each one changed (from the header `run_id` and the id fields of spec 08 §4 payloads). Events that
    /// change no console object map to `ObjectRef::None` but still advance the cursor.
    async fn changes_since(&self, c: &Caller, after: u64, limit: u32) -> Result<Vec<AuditChange>, ServiceError>;
}
pub struct AuditChange { pub seq: u64, pub object: ObjectRef }
pub enum ObjectRef {
    Run(RunId), Approval(ApprovalId), Notification(NotificationId), Grant(GrantId), Schedule(ScheduleId),
    Provider(ProviderId), Vault, Audit, None,
}
```

Bus events carry ids only. Each connection fetches current rows through the services, so a stream never shows data
the caller may not read and never shows stale copies.

Run-stream algorithm (`sse::feed::RunStream`, a pure state machine driven by an injected service and receiver, unit
tested without timing):

1. Authenticate. Load the run (`404` if absent or in another workspace). Then `rx = feed.subscribe()`. Subscription
   happens BEFORE any read, so nothing committed after the read can be missed.
2. `cursor` = `Last-Event-ID` parsed as `u64` (an invalid value is treated as absent), or `?after_seq=` for the
   JSON stream, or `0` for the JSON stream. The HTML stream ignores `Last-Event-ID` and `?after_seq=` for transcript
   purposes: its cursor is always set from the snapshot (step 3).
3. Emit `hello`, then `snapshot`, then catch-up: `transcript(run, cursor, 200)` repeated until empty. Each row is
   emitted as `transcript` with `id: seq`, and `cursor = seq`. In the HTML stream the `snapshot` transcript panel is
   read after `subscribe` as `transcript_tail(run, 200)`, which returns the rows and `snapshot_seq` (the largest `seq`
   in the panel, or 0 if it is empty). `cursor = snapshot_seq` before catch-up, so catch-up emits only rows with
   `seq > snapshot_seq`.
4. Live loop over `rx.recv()`:
   - `Transcript{seq}` with `seq <= cursor` → drop (duplicate of catch-up).
   - `Transcript{seq}` with `seq > cursor` → read `transcript(run, cursor, 200)` and emit what is returned. This fills
     any gap from out-of-order publishing. PostgreSQL is authoritative and the bus is only a hint.
   - `RunChanged` / `ToolCallChanged` / `ApprovalChanged` / `UsageChanged` for this run → first drain every
     immediately available message with `try_recv` and coalesce by object id, then fetch and emit each changed object
     once.
   - Other workspaces' or runs' events → drop.
   - `Err(Lagged(_))` → emit `resync{reason:"lagged"}`, a new `snapshot`, then catch-up from `cursor` as in step 3.
     In the HTML stream, `cursor` is reset to the new snapshot's `snapshot_seq` before catch-up. The same reset
     applies on every other path that emits a `snapshot` in the HTML stream.
   - `SessionRevoked` / `TokenRevoked` matching the caller → `auth_expired` and close. `Shutdown` → `shutdown` and close.
   - After a `run_status` with a terminal status and a final catch-up → `end` and close.
5. Every `console.sse_auth_recheck` (default `"60s"`), and on every 100th event, the session or token is re-validated
   (expiry, revocation). On failure → `auth_expired` and close.

Global-stream algorithm (`sse::feed::GlobalStream`, same pure state-machine style):

1. Authenticate; `rx = feed.subscribe()` (before any read); `head = feed.audit_head()`.
2. Emit `hello` and `snapshot` (always: it carries the non-resumable state, such as unread notifications from
   `notify_user`, which are not audited).
3. `cursor` = `Last-Event-ID` parsed as `u64`. Absent or invalid → `cursor = head`, emit `cursor{head}`. If
   `cursor > head` (another database or a restore) or `head − cursor > console.sse_resume_max` (default 1000) →
   `resync{reason:"gap"}` (the snapshot already sent stands) and `cursor = head`, emit `cursor{head}`. Otherwise
   catch up: `changes_since(cursor, 500)` repeated until empty; collect the distinct `ObjectRef`s of each page, fetch
   each object once through the services and emit it as its state event (`run_status`, `approval`, `notification`,
   `vault`, `provider`, `audit`; `Grant` and `Schedule` refs emit nothing in v1 and only advance the cursor), then
   emit `cursor{last seq of the page}`.
4. Live loop: for a bus event that names an object (`RunChanged`, `ApprovalChanged`, `Notification`,
   `ProviderChanged`, `VaultChanged`), first coalesce with `try_recv` as in the run stream. Then fetch each named
   object once through the services and emit its state event directly, without an id. Then run the same catch-up
   from `cursor`. `AuditChanged` and other events run the catch-up only. State events are idempotent (§8.2), so
   emitting an object both directly and from catch-up is harmless. The `cursor` event still advances only through
   audit catch-up. A `notify_user` notification, which has no audit event, therefore reaches the stream only through
   the direct fetch. `Err(Lagged(_))` →
   `resync{lagged}`, a new `snapshot`, then catch-up from `cursor`. Revocation, `Shutdown` and the auth recheck as in
   the run stream.

The stream starts with a `retry: 3000` field. A keep-alive comment `: ping` goes out every `console.sse_keepalive`
(default `"15s"`) via axum's `KeepAlive`. Limits: `console.sse_max_per_caller` (default 16) concurrent streams per
session or token, and 64 in total. Above that → `429 rate_limited`. Multi-line data (HTML fragments) is split into
several `data:` lines by the encoder, and a fast test round-trips it through `wire::sse::Decoder`.

### 8.4 HTML stream specifics

- The run detail page uses `hx-ext="sse" sse-connect="/runs/{id}/events"`. Child elements use
  `sse-swap="transcript"` with `hx-swap="beforeend"` (append rows), and `sse-swap="run_status"` / `tool_call` /
  `approval` / `usage` with `hx-swap="innerHTML"`. In the HTML stream a state event carries the whole re-rendered
  panel (ledger bounded to the last 200 calls). There are no out-of-band swaps, so idempotency does not depend on
  OOB handling inside the SSE extension.
- `resync` / `snapshot` in the HTML stream carry the complete transcript panel (last 200 events plus a
  "load earlier" link to `/runs/{id}/transcript?before_seq=`), which replaces the panel. A reconnect therefore
  converges even if the extension reconnects with a fresh `EventSource` and no `Last-Event-ID` (**Probe:** htmx-ext-sse
  reconnect behaviour in the vendored version). The panel's `snapshot_seq` sets the stream cursor (§8.3 step 3), so
  no row with `seq <= snapshot_seq` is ever appended after the panel it belongs to. Allocating `seq` under the run row
  lock makes this gap-free.
- HTML in SSE data is rendered by the same Maud partials as the page, so §4.5 escaping applies.

## 9. CLI reference (`daromadar`)

### 9.1 Global behaviour

| global flag | env (read in config loading only) | meaning |
|---|---|---|
| `--config-dir <dir>` | `DAROMADAR_CONFIG_DIR` | config directory override (`daromadar.toml`, `policy.toml`, `routing.toml`, `secrets/`) |
| `--data-dir <dir>` | `DAROMADAR_DATA_DIR` | data directory override (token file, artifacts, provider profiles) |
| `--api-url <url>` | `DAROMADAR_API_URL` | default `http://<console.listen>`. Must be a loopback `http://` URL, else exit 2 |
| `--password-file <path>` | | owner password for reauth (§9.5), mode 0600; read only by commands that hit a sensitive route |
| `--json` | | machine output (below) |
| `--no-color` | `NO_COLOR` | plain output |
| `--utc` | | show times in UTC instead of the local zone (jiff) |
| `-q, --quiet` | | only essential output (ids) |

- Directories: the CLI calls spec 00 §11.6's `daromadar_types::paths::resolve`, the one resolver the daemon also
  uses, with its one override set (`DAROMADAR_CONFIG_DIR`, `DAROMADAR_DATA_DIR`, `DAROMADAR_LOG_DIR` over
  `DAROMADAR_HOME` over the OS defaults). `--config-dir` and `--data-dir` add no new override: `system.rs` builds the
  resolver's `EnvSource` so that a flag replaces the variable of the same name, and a relative path is
  `PathsError::RelativePath` (exit 2). `daromadar.toml` is always `<config>/daromadar.toml`.

- Output modes. Human: aligned tables and short lines. `--json`: one JSON document per invocation on stdout
  (exactly the `/api/v1` DTO, or `{"items":[…]}` for lists). Streaming commands (`runs watch`, `ask --watch`,
  `logs -f`, `audit export`, `memory export`, `notifications --follow`) print NDJSON, one `{"event","id"|null,"data"}` per line.
  Errors go to stderr: `{"error":{"code","message","exit_code"}}` in JSON mode, or one line `error: <message>`.
- Time arguments accept RFC 3339, `now`, or a relative `-<n>(s|m|h|d|w)`, all parsed with jiff.
- Terminal sanitiser (all human output of untrusted text, i.e. transcript, tool results, memory, skill bodies):
  C0 controls except `\n` and `\t`, DEL, C1 controls and the bidi controls U+202A–U+202E and U+2066–U+2069 are
  replaced by visible `\u{…}` escapes. ESC can therefore never reach the terminal. Untrusted blocks are prefixed
  with `│ ` and, with colour, dimmed.
- Reconnect: SSE commands reconnect with backoff 0.5 s × 2 up to 10 s, sending `Last-Event-ID`. On `shutdown` they
  print "daemon stopping; waiting" and keep retrying for up to 5 min.

### 9.2 Exit codes

This table is canonical for every `daromadar` command. Specs that own a command's behaviour (spec 08 for
`audit verify` and `stats`, spec 10 for `serve`, `doctor`, `init`, `backup` and `restore`) reference these codes and
define none of their own.

| code | name | when |
|---|---|---|
| 0 | OK | success; `policy check` verdict Allow; `doctor` with every check `pass` or `skip`; `audit verify` with no Error finding |
| 1 | ERROR | unexpected or internal error; a vendor login that failed (§9.6); an `init` step failure not listed below; a failed `pg_restore`, migration or switch in `restore` (installation unchanged or reverted, spec 10 §10.3) |
| 2 | USAGE | bad arguments (clap); invalid config read by a client command; validation failure; a non-interactive invocation that lacks a required input (`--accept-terms`, `--password-file`, `--yes` for a destructive step); `backup create` without `backup.age_recipient` and without `--unencrypted`; `restore` of an encrypted backup without `--age-identity`, or without `--db-admin-url`; `vault unseal --accept-rollback` / `--accept-missing-checkpoint` together with `--keychain` |
| 3 | DAEMON_UNREACHABLE | an `api` command cannot connect to `daromadar serve` at the API URL (connection refused or 5 s timeout). Used for nothing else |
| 4 | AUTH | token file missing or bad permissions, token rejected, reauth failed, throttled |
| 5 | NOT_FOUND | |
| 6 | CONFLICT | already decided, digest mismatch, already exists, resource in use, run not resumable, `audit acknowledge --seq` not the latest unresolved detection, `audit acknowledge --restore` with nothing superseded, vault quarantined (unseal without `--accept-rollback`); another `serve` holds the lock or the port; an offline command that must not run beside the daemon (`db migrate`, `db rotate-passwords`, `restore`, a pending `init` migration, `backup create` with redb stores) found it running; `restore` found another session connected to database `daromadar`; `db migrate` `LockTimeout` (another pass holds the outer lock); provider profile lock held by another login or vendor process after the hold drained (`providers login`, §9.6 step 4) |
| 7 | DENIED | policy denied; `policy check` verdict Deny |
| 8 | VAULT_SEALED | `423 vault_sealed`, including the control-MAC routes of §7.2 (e.g. `approve --once`, `--run` or `--always` while sealed; `policy reload`, `config reload` activating a changed policy while sealed, spec 07 `ReloadError::VaultSealed`, message "unseal the vault to activate a policy") |
| 9 | VERIFY_FAILED | `audit verify` found tamper evidence (at least one Error finding, spec 08 §8.3); `audit acknowledge --restore` refused because of an Error finding other than the superseded checkpoints (`409 verify_failed`, spec 08 §8.6); `doctor` has any `fail`; `providers self-test` did not pass, or its result was not observed before `--timeout`; `backup verify` found a hash mismatch or an unreadable dump; `restore`: its `backup verify` pass failed or a staged file's hash did not match |
| 10 | RUN_UNSUCCESSFUL | a watched run ended `failed` or `cancelled` |
| 11 | NEEDS_HUMAN | `ask --watch --exit-on-wait` hit `waiting_approval` / `waiting_user`; `policy check` verdict Ask; `init` printed SQL or a command that the owner must run first (bootstrap SQL without `--db-admin-url`, `docker compose up` for `--infra compose`) |
| 12 | UNAVAILABLE | dependency down (503), daemon stopping; `audit verify` could not run (spec 08 §8.3: PostgreSQL unreachable; an I/O error; the checkpoint directory missing while a checkpoint exists; a `--keys` file that cannot be read, or `keys.jsonl` missing while a checkpoint carries a signature, both from `m4-telemetry`; a missing `keys.jsonl` with no signed checkpoint is not exit 12); a `stats` report while ClickHouse is unavailable (the message includes the PostgreSQL outbox backlog); an offline command whose PostgreSQL, compose infrastructure or container runtime does not answer, or PostgreSQL older than 16 |
| 13 | EXPIRED | approval expired (410); purge scan expired |
| 14 | WARNINGS | `doctor`: no `fail` but at least one `warn` |
| 75 | TEMPFAIL | `serve` only: PostgreSQL still unreachable after `db.startup_wait`, or the migration lock timed out (`LockTimeout`) under `db.migrate_on_start = "auto"` (EX_TEMPFAIL; the service units restart, spec 10 §7.3) |
| 78 | CONFIG | `serve` (incl. `serve --check`): config parse or validation error, unknown key, `config_version` too new, unsafe permissions on `<data>` or a secret file (§10 step 2), lowering `RLIMIT_CORE` to 0 failed (spec 10 §7; §10 step 2), schema newer than the binary (`SchemaTooNew`), migrations pending with `db.migrate_on_start = "check"`, and under `"auto"` owner credentials missing (`OwnerCredentialsMissing`) or a failed migration pass. Until `m4-vault-wiring`: a release build whose `policy.toml` is not the built-in `balanced` (spec 07 §9.5). Until `m4-policy` / `m6-router`: SIGHUP found a changed, valid `policy.toml` / `routing.toml` (§10). Until M2b and `m6-router`: the interim `routing.toml` and `[mcp]` errors that name their milestone (spec 05 §11, spec 16 §3.5). Also `db migrate`, `init` and `restore` on `SchemaTooNew` (`restore`: from the manifest preflight or the staging pass, nothing changed). EX_CONFIG: spec 10's systemd unit sets `RestartPreventExitStatus=78`, so a bad config does not restart-loop |
| 130 | INTERRUPTED | SIGINT during a foreground command. The run continues in the daemon; `watch` only detaches |

Codes 75 and 78 exist because spec 10's launchd and systemd units key their restart policy on them; only the
commands named in their rows use them. A client command that reads an invalid config exits 2.

The hidden hook command `daromadar provider-hook agy-pre-tool-use` (§9.3.8) is excluded from this table. It always
exits 0, and its decision is the JSON line it prints.

### 9.3 Commands

Daemon column: `no` = works without a running daemon; `api` = needs `/api/v1`; `R` after `api` = the command hits a
sensitive route and asks for the owner password (§3.6, §9.5). "Owner" names the spec that defines the command's
semantics; this table fixes its name, flags, daemon requirement and exit codes.

#### 9.3.1 Setup and operations

| command | flags / args | daemon | behaviour, output, exit (owner) |
|---|---|---|---|
| `init` | `--non-interactive`; `--db-admin-url <url>` (env `DAROMADAR_DB_ADMIN_URL`; superuser URL used once for roles and database, never written to disk); `--infra compose\|native\|external`; `--providers <id,…>` \| `--no-providers`; `--accept-terms <id,…>` (non-interactive terms acknowledgement, §9.6); `--install-service`; `--start`; `--download-models`; `--age-recipient <recipient>`; `--keychain-slot`; `--checkpoint-mirror-dir <dir>` (sets `audit.checkpoint_mirror_dir`; interactive `init` offers it and warns when the directory is on the same volume as `<data>`, spec 08 §7.5); `--password-file <p>`, `--vault-passphrase-file <p>` (both 0600); `--preset balanced\|strict`; `--reset-password`; `--rotate-token`; `--yes` | no | The idempotent step engine of spec 10 §6: dirs (0700), config templates (never overwritten), infra, DB roles and database, migrations and grants (as `db migrate`), workspace and owner actor, console password (§3.1), vault, audit genesis, seal, providers (`providers login` §9.6 + self-test), models, service unit, doctor. This spec adds: `local-api.token` is written (§3.7) when no active local token exists or with `--rotate-token`; `--reset-password` runs only the password step (§3.1) and revokes all sessions; `--preset` picks the `policy.toml` template. At M2 (spec 11 §3.4, decision 57) `init` runs the minimal step list of spec 11 §3.4 with the interim Claude step of spec 05 §14.5 (`--accept-terms claude` off a TTY). Its flags at M2: accepted are `--db-admin-url`, `--accept-terms claude`, `--providers claude`, `--no-providers` (skips the interim Claude step), `--preset balanced` and `--yes` (no M2 step asks for a confirmation, so it changes nothing); each other flag exits 2 before any step runs, with a message naming its milestone: `--accept-terms` or `--providers` naming `codex` or `agy` (M6, `m6-codex`, `m6-agy`), `--preset strict` (`m4-policy`), `--vault-passphrase-file`, `--age-recipient` and `--keychain-slot` (`m4-vault-wiring`), `--checkpoint-mirror-dir` (`m4-telemetry`), `--password-file`, `--reset-password` and `--rotate-token` (`m7-console`), `--non-interactive`, `--infra`, `--install-service`, `--start` and `--download-models` (`m7-ops`; `--non-interactive` acts only in steps 3 and 14, spec 10 §6). The interim Claude step adds two exits at M2 (spec 05 §14.5): off a TTY without `--accept-terms claude` it exits 2, and while `serve` holds `<data>/daemon.lock` it exits 6 and says to stop `daromadar serve` and run `daromadar init` again; neither records an acknowledgement. Exit: 0; 11 bootstrap SQL or the compose command printed for the owner to run; 12 PostgreSQL / infra / container runtime not answering, or PostgreSQL < 16; 6 a migration is pending while the daemon runs; 78 `SchemaTooNew`; with `--non-interactive` the doctor result (9 / 14); 1 any other step failure (spec 10) |
| `serve` | `--check` (validate config and permissions, then exit 0 or 78), `--log-level <lvl>` | no | foreground daemon, §10 |
| `doctor` | `--live` (also run provider self-tests; spends a little quota; delegated to the daemon when it runs), `--only <id-prefix>`, `--skip <check-id>` (repeatable), `--timeout <dur>` (default `5s`), `--fix` (repair file and directory modes and other offline-fixable findings, then re-check) | no (partial) | Local checks plus daemon checks (`GET /api/v1/doctor`) when reachable; catalogue in spec 10 §8.1. Output: table id / status / summary / fix. Exit 0 all `pass`/`skip`; 14 any `warn` and no `fail`; 9 any `fail` (spec 10) |
| `infra render` | `--out <dir>` (default `<config>/infra/`), `--update` (rewrite compose and templates, never secrets) | no | writes the compose file, collector / ClickHouse / Valkey configs and fresh secrets (never overwrites a secret), sets the matching `daromadar.toml` keys, prints the next commands (spec 10 §4) |
| `db bootstrap-sql` | | no | prints, for a superuser to run, the role and database statements (spec 10 §5; statements and `search_path = ''` from spec 13 §4.2) with freshly generated role passwords, which are written to `secrets/pg-owner.pass` and `secrets/pg-app.pass` (0600) if absent. The only bootstrap command name; `init --db-admin-url` runs the same statements itself (spec 10) |
| `db migrate` | `--status` (print applied vs embedded version per schema; change nothing) | no | Runs spec 13's migration orchestrator as `daromadar_owner` (`db.owner_url`): `zaamin`, `nuqta`, `silsila`, `tijori`, `daromadar` migrations, the engine-schema grants and then `grants.sql` (spec 13 §3.4 step 6), inside spec 10's outer advisory lock. Exit 6 while the daemon runs, and 6 on `LockTimeout` (another pass holds the outer lock); 78 `SchemaTooNew`; 12 PostgreSQL unreachable (spec 10 §5, spec 13 §3.4) |
| `db rotate-passwords` | `--role owner\|app\|both` (default `both`); no `--db-admin-url` | no | spec 10 §5.5: each selected role connects with its current password and changes its own with `ALTER ROLE CURRENT_USER WITH PASSWORD …` (no superuser needed), then its 0600 password file is replaced atomically (temp file 0600, `fsync`, rename, as in §3.7). Exit 6 while the daemon runs; 12 PostgreSQL unreachable |
| `service install\|uninstall\|start\|stop\|status` | `--component daromadar\|clickhouse\|otelcol` (default `daromadar`) | no | renders and manages the launchd agent / systemd user unit (spec 10 §7). `status` exits 0 when loaded and running, else 12 |
| `backup create` | `--out <dir>`, `--include-secrets`, `--include-artifacts`, `--unencrypted` | no | spec 10 §10.2 (`pg_dump` is online). Encrypts every backup file to the `age` recipient in `backup.age_recipient` (spec 10). Without that key and without `--unencrypted` it refuses with exit 2 and prints why and how to set the key. Exit 6 when redb stores are configured and the daemon runs |
| `backup verify` | `<dir>`, `--age-identity <file>` (0600) | no | recompute the stored-file hashes; with `--age-identity` also decrypt, check `plain_sha256` and run `pg_restore --list`. An encrypted backup verified without an identity checks only the ciphertext and says "ciphertext verified, contents not checked" (exit 0). Exit 9 on mismatch or an unreadable dump (spec 10 §10.2) |
| `backup list` / `backup prune` | | no | list backups / keep the newest `backup.keep` (spec 10 §10.2) |
| `restore` | `<backup-dir>`, `--db-admin-url <url>` (required: a staging database is always created), `--keep-current-checkpoints` (default) \| `--use-backup-checkpoints`, `--age-identity <path>` (0600; required for an encrypted backup), `--yes` | no | spec 10 §10.3: restores into a staging database and staged files, checks them, then switches by rename, keeping the previous database as `daromadar_pre_restore_<ts>`. Handles encrypted and unencrypted backups (the manifest says which). When an older database meets newer kept checkpoints (the default `--keep-current-checkpoints`), the vault is then quarantined until the owner runs `vault unseal --accept-rollback` (§9.3.4, spec 10 §10.3 step 5). A leftover staging or `daromadar_pre_restore_<ts>` database is reported by doctor check `db.restore_leftover` (spec 10 §8.1). Exit 2 for an encrypted backup without `--age-identity` or a missing `--db-admin-url`; 6 while the daemon runs, or when another session is connected to database `daromadar`; 9 when `backup verify` fails or a staged file's hash does not match; 78 `SchemaTooNew` (from the manifest preflight or the staging pass; nothing changed); 1 a failed `pg_restore`, migration or switch (installation unchanged or reverted) |
| `uninstall` | `--keep-data`, `--purge`, `--db-admin-url <url>`, `--yes` | no | spec 10 §13; every destructive step asks unless `--yes`, and the checkpoint-deletion prompt names the directory |
| `config upgrade` | `--dry-run` | no | rewrites `daromadar.toml` to the binary's `config_version`, keeps `daromadar.toml.bak` (spec 10 §11.1) |
| `config reload` | `--dry-run`, `--yes` | api (R if the policy changed) | `POST /api/v1/config/reload`, the same effect as SIGHUP (§10): prints the `routing.toml` result and the policy dry-run diff; activating a changed policy asks for confirmation (unless `--yes`) and the password, as `policy reload` (spec 05, spec 07 §9.2). While the vault is sealed a changed policy is not activated: "unseal the vault to activate a policy", exit 8 |
| `logs` | `-f/--follow`, `--level <lvl>`, `--since <time>`, `--run <run-id>` | no | reads the daemon's JSON log files in the log dir (file naming and rotation: spec 10 §12); human-formatted or raw with `--json` |
| `version` | | no (partial) | CLI version + commit; daemon version, api_version and schema versions if reachable; never fails because the daemon is down |

#### 9.3.2 Runs, questions and approvals

| command | flags / args | daemon | behaviour, output, exit (owner) |
|---|---|---|---|
| `ask` | `<prompt>` or `-` (stdin), `--provider <id>`, `--skill <name>`, `--trust <origin>` (repeatable; exact `https://host[:port]` origin added to the run's trusted host set as `trusted_origins`, spec 07 §10.4), `--continue <run-id>` (Followup run), `--title <t>`, `--watch`, `--exit-on-wait` | api | `POST /runs` with `Idempotency-Key`. Without `--watch`: prints run id, exit 0. With `--watch`: as `runs watch`. Exit 0 on `completed`, 10 on failed/cancelled, 11 with `--exit-on-wait`. At M2 (decision 57): `<prompt>`, `-` and `--title`; `--provider` other than `claude` (M6), `--skill`, `--continue` (`m4-runtime`), `--trust` (`m4-policy`), `--watch` and `--exit-on-wait` (`m7-console`) exit 2 naming their milestone |
| `answer` | `<run-id>`, `<text>` or `-` | api | `GET` run → `open_question` (prints the question, sanitised and trust-labelled per §4.5) → `POST …/answer` with `question_id` = the question's `notification_id` (spec 13 §6.5, spec 12 §8); exit 6 `no_open_question` |
| `runs list` | `--status <s>` (repeatable), `--origin <o>`, `--provider <id>`, `--since <time>`, `--limit <n>` (default 20), `--cursor <c>` | api | table: id (short), status, origin, title, providers, updated, pending approvals |
| `runs show` | `<run-id>`, `--transcript`, `--ledger`, `--usage`, `--all` | api | header + selected sections; untrusted text sanitised; the transcript shows receipts as joined text (§7). It lists the run's notifications and, for a run that waits, one next-step line from `RunDetail.wait.key`: `answer:` → the `daromadar answer` command with the question; `approval:` → `daromadar approve`; `resume:` → the `breaker_open` notification and "continue with `daromadar runs resume <run-id>`, or end with `daromadar runs cancel <run-id>`"; `provider:` → log in again (the command `init` printed, spec 05 §14.5) and restart `serve`; `quota:` → the reset time; `backoff:` → "retrying by itself after a provider error", with no command (the timer stores no deadline, spec 12 §9.1's listing); `unseal:` → `daromadar vault unseal`, and until `m4-vault-wiring`, where only a release daemon on a database that a dev build also used can reach it (spec 12 D-92), "this run cannot continue before milestone m4-vault-wiring; end it with `daromadar runs cancel <run-id>`" |
| `runs watch` | `<run-id>`, `--no-prompt`, `--exit-on-wait` | api | subscribes to the run stream; prints transcript and state changes; interactive approval prompt (§9.4) on a TTY unless `--no-prompt`; exits on `end` with 0/10 |
| `runs cancel` | `<run-id>`, `--reason <text>`, `--with-schedules`, `--yes` | api | confirm prompt on a TTY unless `--yes`; `--with-schedules` also cancels the schedules the run owns (spec 12 §16 step 5; recorded as `run.finished.with_schedules`, spec 08) and the prompt lists them; prints new status. `--with-schedules` arrives with `m4-vault-wiring` and exits 2 naming it before |
| `runs resume` | `<run-id>` | api | `POST /runs/{id}/resume` → spec 12 `RunService::resume`: resets the consecutive-error breaker (spec 07 §12.6) of a run waiting on `resume:{n}` and lets it continue; prints the new status. Exit 6 `not_resumable` when the run is not waiting on a resume |
| `runs annotate` | `<run-id>`, `<call-id>`, exactly one of `--happened` \| `--did-not-happen`, `--note <text>` | api | owner annotation of an `indeterminate` call (spec 12 §5); changes no state; shown in the next receipt. Exit 6 `not_indeterminate` |
| `approve` | `<approval-id>` and exactly one of `--once` \| `--run` \| `--always` \| `--deny <FEEDBACK>`; `--yes` | api | Fetches the card and prints it. If it is no longer `pending`, prints the recorded decision and exits 6 without sending. Otherwise sends `DecisionRequest` with `expected_call_digest` from the fetched card. `--always` prints the exact grant to be created and asks for confirmation (unless `--yes`); no password is asked for any decision (owner decision D8, §3.6). There is no separate `deny` command: `--deny <FEEDBACK>` is the only deny form (spec 11's acceptance steps use it). Exit 6 already decided / digest mismatch (prints the winning decision), 13 expired, 8 `--once` / `--run` / `--always` while the vault is sealed (spec 12 §7.3; `--deny` still works). At M2 `--run` and `--always` exit 2 naming `m4-policy` (decision 57) |
| `approvals list` | `--all` (include decided), `--run <run-id>`, `--limit <n>` | api | table: id, run, tool, resource, obligations, age, expires |
| `approvals show` | `<approval-id>` | api | full card (§5) |
| `approvals tribunal` | `<approval-id>`, `--provider <id>` (repeatable) | api | requests an advisory tribunal review; prints tribunal id |
| `approvals deny-all` | `<run-id>`, `--feedback <text>` (required), `--yes` | api | "deny all pending" for one run (spec 12 §7.4): lists the pending cards, confirms on a TTY unless `--yes`, then `POST /runs/{id}/approvals/deny-all`; prints the number denied. Exit 2 without `--yes` off a TTY |

#### 9.3.3 Policy and grants

| command | flags / args | daemon | behaviour, output, exit (owner) |
|---|---|---|---|
| `policy check` | `<tool>`, `--args <json>` or `--args-file <p>`, `--run <run-id>`, `--taint <flag,…>`; or `--file <path>` alone | api; `--file`: no | With `<tool>`: verdict, obligations, determining policies, grants considered; exit 0 Allow, 11 Ask, 7 Deny. With `--file`: compiles and loads the `policy.toml` without activating (spec 07 §9.2) and prints errors or the hash; exit 0, or 2 on errors |
| `policy list` | | api | active version, preset, policy ids + effect + ask reason |
| `policy show` | `<policy-id>` \| `--compiled` | api | one policy's Cedar text + annotations, or the active version's full compiled `cedar_text` (spec 07 §9.2) |
| `policy explain` | `<call-id>` | api | the stored verdict of a past call, its obligations and grants, and the text of the policy version that decided it (spec 07 §9.1). The text is labelled per spec 07 §9.5: "unverified" when the version row's MAC is not valid (including while the vault is sealed), "built-in (vault sealed)" for the built-in bundle |
| `policy suggest` | | api | policy-friction suggestions as `policy.toml` snippets with their evidence approvals (spec 07 friction module); never applied |
| `policy reload` | `--dry-run`, `--yes` | api (R unless `--dry-run`) | always computes the dry-run diff first and prints it (works while sealed); without `--dry-run` asks for confirmation (unless `--yes`) and the password, then activates. While the vault is sealed activation is refused (spec 07 `ReloadError::VaultSealed`): prints "unseal the vault to activate a policy", nothing is recorded, the active version stays; exit 8 |
| `grants list` | `--all` (include revoked), `--run <run-id>`, `--permanent` | api | table: id, scope, obligation kind, rule id, action, resource constraint, source approval, created, expires, last used (spec 07 §11.5) |
| `grants revoke` | `<grant-id>`, `--reason <text>` | api | takes effect at the next evaluation (spec 07 §11.5) |

#### 9.3.4 Vault

| command | flags / args | daemon | behaviour, output, exit (owner) |
|---|---|---|---|
| `vault status` | | api | sealed, quarantine reason (if any), key slots, secret count, checkpoint |
| `vault unseal` | `--keychain` (use the keychain slot), else prompt for the passphrase (no echo) or `--passphrase-file <p>` (0600); `--accept-rollback`, `--accept-missing-checkpoint` (each only with the passphrase prompt or `--passphrase-file`, never with `--keychain`: clap conflict, exit 2) | api (R with either accept flag) | Sends `UnsealOptions` (spec 04 §5) in `POST /vault/unseal`; both flags default to false. A quarantined vault without the matching flag → prints the `QuarantineReason`, the spec 04 §9.6 limits ("restoring a legitimate backup looks exactly like an attack") and the command to accept, exit 6 `vault_quarantined`. `--accept-rollback` (after a legitimate restore, spec 10 §10.3 step 5) and `--accept-missing-checkpoint` ask for confirmation and the owner password (§3.6), then re-baseline the vault checkpoint counter (spec 04 §9.6). Exit 4 wrong passphrase or throttled |
| `vault seal` | | api | |
| `vault set` | `<handle>`, `--kind bearer\|api-key\|basic\|web-login\|oauth2\|opaque` (spec 04 §8.1 names), `--header <name>` (`api-key` only, required there), `--pin <origin\|env:NAME>` (repeatable, at least one; `env:NAME` pins are the only way to use `EnvVarSink`, spec 04 §10.1), `--path-prefix <origin>=<prefix>` (origin pins only), `--allow-wildcard`, `--from-stdin` (value from stdin), `--pins-only` (existing handle: replace pins, no value) | api R | Creates a secret: value prompted twice with no echo unless `--from-stdin`. Never echoes the value. Exit 6 if it exists (use `rotate`); exit 2 with zero pins. The only command name for storing a secret (spec 05's API-key setup uses it) |
| `vault rotate` | `<handle>`, `--from-stdin` | api R | new version; old wrapped DEKs destroyed (spec 04) |
| `vault list` | `--namespace <ns>` | api | handle, kind, pins, version, updated |
| `vault rm` | `<handle>`, `--yes` | api R | tombstone |
| `vault totp` | `<handle>` (an existing `web-login` secret), one of `--uri-stdin` (otpauth URI) \| `--secret-stdin` (base32) with `--algorithm sha1\|sha256\|sha512 --digits 6\|8 --period 30` | api R | then prompts "current code from your authenticator" and sends `verify_code`; the TOTP config is added to the `web-login` secret as a new version that keeps its pins (spec 04 §8.1 `cas_replace`; there is no TOTP-only kind); prints the new version; never prints the seed or codes. Exit 5 unknown handle; 2 not a `web-login` secret or a wrong code |
| `vault rekey` | `--full`, `--rotate-host-root`, `--passphrase-file <p>` (0600, repeatable per kept passphrase slot; else no-echo prompt per slot), `--yes` | api R | `POST /api/v1/vault/rekey`. Prompts for each passphrase slot to keep. With `--rotate-host-root` it prints that the daemon re-signs control rows and endorses the new audit checkpoint key (spec 07 §9.5, spec 08 §7.2), then prints the per-table re-MAC counts and the endorsement. Use this command instead of the standalone `tijori rekey` for a daromadar vault. Exit 8 sealed, 6 quarantined, 4 reauth failed, 2 no slot would remain |

#### 9.3.5 Memory

| command | flags / args | daemon | behaviour, output, exit (owner: spec 15) |
|---|---|---|---|
| `memory recall` | `<query>`, `-k <n>` (default 10), `--as-of <time>`, `--valid-at <time>`, `--include-quarantined` | api | hits with kind, trust, provenance, fused score; untrusted text sanitised |
| `memory remember` | `<text>` or `-`, `--fact <subject>/<predicate>/<object>`, `--valid-from <time>` | api | prints item id (owner-authored, trust `trusted`, spec 15 `MemoryTrust::Trusted`) |
| `memory forget` | `<item-id>`, `--reason <text>`, `--ended-at <time>` (end of validity instead of retraction) | api | spec 15 §9. `--ended-at` is sent as `ended_at_ms`; exit 2 on 422 `ended_at` (the target is not a fact version) |
| `memory restore` | `<item-id>` | api | undoes a retraction (spec 15 §9) |
| `memory timeline` | `<entity>`, `--predicate <p>`, `--as-of <time>`, `--valid-at <time>` | api | fact versions table (valid and transaction intervals) |
| `memory review` | none | api | interactive queue on a TTY: shows each review item with hints and conflicts, `[a]pprove [e]dit [r]eject [c]onfirm [s]kip [q]uit`; `e` reads the replacement text; approving over a `Trusted` item asks twice (spec 15 §10). Off a TTY: exit 2 (use the subcommands) |
| `memory review list` | `--run <run-id>`, `--kind fact\|note\|entity_summary\|forget_proposal`, `--inferred` | api | the queue as a table (spec 15 §11.5 `review_queue`) |
| `memory review approve` / `memory review reject` | `<item-id>…` (one or more), `--run <run-id>` | api | decides the listed items (spec 15 `review`); approving over a `Trusted` item asks for confirmation on a TTY, else exit 2 |
| `memory review confirm` | `<item-id>` | api | confirms an item (spec 15 §10) |
| `memory predicates list` | | api | name, cardinality, value type, description, registered by |
| `memory predicates add` | `<name>`, `--cardinality functional\|multi`, `--object node\|text`, `--description <text>` | api R | owner registration of a predicate (spec 15 §5, §11.5); exit 6 on a conflicting definition (spec 03 `PredicateConflict`) |
| `memory reindex` | `--workspace <id>`, `--model <model_id>`, `--cancel`, `--retry-dead`, `--status` | api | spec 15 §8.5 |
| `memory import` | `<file.jsonl>` | api R | sends the JSON Lines file of spec 15 import records with its SHA-256 (the digest is recorded as the source); prints the import report |
| `memory export` | `-o, --out <file>`, `--include-history`, `--force` | api | JSON Lines of spec 15 export records; refuses to overwrite without `--force` |

#### 9.3.6 Schedules, providers, skills, sandbox

| command | flags / args | daemon | behaviour, output, exit (owner) |
|---|---|---|---|
| `schedule add` | `<name>`, `--cron <expr>`, `--tz <IANA>` (default: system zone via jiff), `--prompt <text>` or `--prompt-file <p>`, `--provider <id>`, `--skill <name>`, `--misfire skip\|run-once\|run-all` (default skip), `--end-at <time>` (cron only; sent as `end_at_ms`), `--overlap skip\|queue\|allow` (default `schedule.default_overlap`) | api | `POST /api/v1/schedules` (`CreateSchedule`, validated as in spec 16 §5.4.25); prints schedule id, end time, overlap mode and the next 3 ticks before the end time (spec 12 §15). Exit 2 on a validation error (422 `end_at` / `overlap`) |
| `schedule list` | | api | table: id, name, cron, time zone, next tick, end time, overlap, state (`finished` after the end time) |
| `schedule rm` | `<schedule-id\|name>`, `--yes` | api | |
| `providers list` | | api | id, enabled, auth, unattended, login, version status, terms, quota |
| `providers status` | `[<id>]`, `--refresh` | api | detail, incl. last self-test findings and terms acknowledgement |
| `providers self-test` | `<id>`, `--static` (skip the canary turn, which spends a little quota), `--accept-changes` (not with `--static`; accept the skills, agents and slash commands that the last failed canary listed for the changed binary, spec 05 §4.10), `--timeout <dur>` (default `5m`) | api | spec 05 §4.10 self-test. The CLI opens `GET /api/v1/events` before the POST. It waits for a `provider` event for `<id>` whose `last_self_test.self_test_id` equals the returned `self_test_id`. It also polls `GET /api/v1/providers/{id}` every 5 s for the same match. It stops after `--timeout`; on timeout it prints `self-test result not observed` and exits 9. Prints findings and `differences`; exit 0 passed, 9 not passed. The only name for this command (not `probe` or `test`) |
| `providers login` | `<id>`, `--oauth-token` (claude only), `--accept-terms` (non-TTY), `--timeout <dur>` (self-test wait, default `5m`) | no (uses api if up) | §9.6. Takes the provider profile lock `<data>/run/provider-<id>.lock` for the login (exit 6 when it is held) |
| `providers terms` | `<id>`, `--accept`, `--accept-terms` (non-TTY) | api (R with `--accept`) | prints the verbatim quote set and the acknowledgement state; `--accept` runs the acknowledgement step of §9.6 without a new login (needed after a release changes the quoted text, spec 05 §14.4) |
| `providers hold` | `<id>`, `--release` | api | stop starting new turns on the provider (waits for in-flight turns, 409 `provider_busy` after 60 s) or release it |
| `skills list` | | api | |
| `skills show` | `<name>` | api | metadata + body (sanitised plain text) |
| `skills add` | `<path>` (a `SKILL.md` file or the directory holding it) | api R | the CLI reads the file and sends `{source_path, content}`; the daemon parses and registers it (spec 12 §14), enabled; prints name, version, digest, declared domains, allowed tools. Exit 2 on a parse error (`SkillError` code printed), 6 if that name and version exist |
| `skills update` | `<name>`, `--path <p>` (default: the stored source path) | api R | re-reads the file and registers it as a new version; running runs keep their pinned digest |
| `skills remove` | `<name>`, `--yes` | api | disables the skill for new runs; history is kept |
| `sandbox status` | | api | spec 06 preflight results, engine and version, pinned images, running containers, scrubbed browser-bridge stderr diagnostics |
| `sandbox volume list` | | api | project volumes and browser profiles with size and lock holder |
| `sandbox volume rm` | `<project>`, `--yes` | api | removes `dmr-proj-<workspace>-<project>` (spec 06); exit 6 `resource_in_use` while a run holds its lock |
| `sandbox volume mark-trusted` | `<project>`, `--yes` | api R | clears the project volume's taint record without deleting the volume (spec 06 §12.2), so later runs mounting it are not tainted `FILE_FROM_NETWORK`; prints the bits being cleared and asks for confirmation (unless `--yes`) and the password; audit `sandbox.volume_marked_trusted` (spec 08). Exit 6 `resource_in_use` while a run holds its lock |
| `sandbox browser reset` | `<profile>`, `--yes` | api | deletes the browser profile volume (cookies and logged-in sessions) so the next use starts empty (spec 06); exit 6 while in use |

#### 9.3.7 Audit, statistics, artifacts, notifications

| command | flags / args | daemon | behaviour, output, exit (owner) |
|---|---|---|---|
| `audit verify` | `--workspace <uuid>` \| `--all`, `--from-checkpoint <n>`, `--checkpoint-dir <path>`, `--mirror-dir <path>` (default `audit.checkpoint_mirror_dir`), `--keys <keys.jsonl>`, `--trust-key <public_key_hex>` (the full 64-hex public key, repeatable; a 16-hex `key_id` is a usage error, exit 2), `--no-compare-clickhouse`, `--json` (global flag) | no | spec 08 §8.1 owns the flag list (there is no `--compare-clickhouse`: comparison with ClickHouse is on by default whenever `telemetry.clickhouse.enabled = true`). Runs IN the CLI process against PostgreSQL (app role from config), the checkpoint directory and the mirror (spec 08 §8 verifier), so it works while the daemon is down. Prints the per-chain report, including the key-trust source and, with unsigned checkpoints, what they cover (spec 08 §8.3); a ClickHouse or mirror source that is not configured is reported `disabled`, with no finding (spec 08 §8.1). Exit 0 no Error finding; 9 tamper evidence; 12 could not verify (spec 08 §8.3 lists the cases; a missing `keys.jsonl` with no signed checkpoint is not one). Until `m4-telemetry`, `--mirror-dir`, `--keys` and `--trust-key` exit 2 naming it (spec 08 §8.1) |
| `audit export` | `--from-seq`, `--to-seq`, `--include-payloads`, `-o <file>`, `--force` | api | NDJSON; refuses to overwrite without `--force` |
| `audit checkpoint` | `--workspace <id>` | api | writes a checkpoint now (spec 08 §7.3) |
| `audit acknowledge` | `--workspace <id>`, `--seq <found_seq>` \| `--restore` (with `--workspace <id>` or `--all`; clap: `--restore` conflicts with `--seq`, `--all` requires `--restore`) | api R | Without `--restore`: resolves an `audit.head_mismatch` after `audit verify` passed (spec 08 §6.4). Until then `Effect` tool calls are denied with reason `audit_integrity` (Read and IdempotentWrite tools keep working) and checkpoint signing is suspended; the acknowledgement clears that Effect-tool hold and signing resumes. Exit 6 `not_latest_detection` when `--seq` is not the latest unresolved detection. `--restore` accepts a legitimate PostgreSQL restore per spec 08 §8.6 (`POST /api/v1/audit/acknowledge {restore:true}`, vault unsealed; spec 10 §10.3 step 5 runs it after `vault unseal --accept-rollback`): archives the superseded checkpoints and signs a new one. Exit 8 sealed, 6 `nothing_superseded`, 9 `verify_failed` (another Error finding; nothing changed) |
| `audit pubkey` | `--keys <path>` (default `<data>/checkpoints/audit/keys.jsonl`), `--repin` (clap: conflicts with `--keys`) | no; `api R` with `--repin` | Without `--repin`: prints each pinned signing key: key id, public key hex, pinned at, endorsement (spec 08 §7.2), offline. With `--repin`: `POST /api/v1/audit/pubkey/repin` (vault unsealed; rewrites `keys.jsonl`, appends `audit.signing_key_pinned { repinned: true, dropped_entries }`, resumes signing), the only way to clear `KEY_FILE_MISMATCH`; prints the pinned key and the number of dropped entries. Exit 8 while sealed, 4 reauth failed |
| `audit purge-scan` | `--handle vault://ns/key` \| `--value-from-prompt` (no-echo prompt; never argv or env), `--workspace <id>` \| `--all` | api R | spec 08 §9.2 scan; prints `scan_id`, expiry and counts per location, never values. `--handle` needs the vault unsealed (exit 8) |
| `audit purge` | `--scan <scan_id>`, `--reason leaked_secret\|personal_data\|operator`, `--yes` \| `--physical --scan <scan_id>` (clap: `--physical` conflicts with `--reason`) | api R | applies the scan; prints counts (including `stale`), `physical_removal` and the backups older than the purge that still hold the value. When `counts.stale` is non-zero it prints "N locations were not purged (stale); run `daromadar audit purge-scan` again". Exit 13 when the scan expired. `--physical` is spec 08 §9.2 step 4's pending-owner step (`memory.graph_store = "pg"`): it checks the API first (exit 3 if the daemon is unreachable), runs `silsila_pg::rewrite_redacted_tables` in the CLI process as `daromadar_owner` through `daromadar_daemon::offline` (§1; `db.owner_url`, password from `db.owner_password_file` or a no-echo prompt, as `db migrate` does), then `POST /api/v1/audit/purge {scan_id, physical_done:true}`. Exit 5 when the scan is not pending the owner step; 12 when PostgreSQL does not answer |
| `stats usage` | `--since <dur\|time>` (default `7d`), `--by provider\|model\|skill\|day`, `--workspace <id>`, `--source clickhouse\|pg` (default `clickhouse`) | api | spec 08 §17.5 `usage` report; `--source pg` reads PostgreSQL `turns` totals and works while ClickHouse is down |
| `stats cache` | `--since` (default `30d`), `--min-turns <n>` (default 5) | api | prompt-cache efficiency per provider and skill (spec 08 §17.1) |
| `stats loops` | `--since` (default `7d`), `--min-repeats <n>` (default 3), `--min-failures <n>` (default 3) | api | wasteful tool loops (spec 08 §17.2) |
| `stats approvals` | `--since` (default `30d`), `--min-asks <n>` (default 10) | api | approval friction per rule (spec 08 §17.3) |
| `stats quota` | `--provider <id>` | api | quota burn and reset forecast (spec 08 §17.4) |
| `stats backlog` | `--dead` | api | telemetry outbox backlog from PostgreSQL (spec 08 §15) |
| `stats rebuild` | `--table llm_turns\|tool_calls\|approvals\|audit_checkpoints`, `--since <time>` | api | re-enqueues snapshots (spec 08 §15.3) |
| `stats retry-dead` | | api | resets dead outbox rows (spec 08 §15) |
| `artifacts get` | `<artifact-id>`, `-o <path>`, `--force` | api | Writes bytes to `<path>`, or to stdout only when stdout is not a TTY or the artifact is `text/*`. Verifies `X-Content-SHA256` |
| `notifications` | `--unread`, `--follow`, `--mark-read` | api | list; `--follow` uses the global stream; untrusted rows carry the §4.5 label |

All `stats` reports print aligned tables (null as `–`) or, with `--json`, the `{"columns","rows"}` body. `--since`
accepts spec 08's forms (`7d`, `12h`, RFC 3339) as well as the §9.1 time forms. Every report except `usage --source
pg` and `backlog` exits 12 while ClickHouse is unavailable.

#### 9.3.8 Internal commands (hidden)

These commands are hidden: clap `hide = true`, not shown in `--help` and not documented for owners. Vendor CLIs run
them as hooks that spec 05 writes into a per-turn directory.

| command | flags / args | daemon | behaviour, output, exit (owner) |
|---|---|---|---|
| `provider-hook agy-pre-tool-use` | none; one JSON object on stdin | no (never contacts it) | agy's `PreToolUse` hook command (spec 05 §7.3). It reads one JSON object (max 1 MiB) from stdin. It calls `daromadar_providers::agy::hook::decide`, reached through a re-export in `daromadar-daemon`, so the CLI gains no direct edge to `daromadar-providers` (§1). It prints exactly one JSON decision line (spec 05 §7.3) and exits 0. It opens no socket, reads no config, data dir, vault or DB, and never prompts. Oversized, unreadable or unparsable input prints the deny line. Excluded from the §9.2 exit-code table |

**Probe:** P-AG-07 / PA-5 (agy 1.5.18, one `-p` turn under spec 05's recipe with the `type: command` hook and
matcher `.*`) records five things:
- (a) whether the hook fires for a built-in tool (`run_command` / `view_file`) and for `mcp_daromadar_<tool>`;
- (b) the exact stdin JSON, including `toolCall.name`, `toolCall.args` and the server-name key of a `call_mcp_tool`
  call;
- (c) whether stdout `{"decision":"deny"}` blocks the tool, and what `step_update` or stderr output follows;
- (d) whether stdout `{"decision":"allow"}` lets the daromadar MCP call proceed under
  `toolPermission:"request-review"` + `mcp(daromadar/*)`, and whether it leaves a settings deny rule in force;
- (e) what agy does when the hook exits non-zero, prints invalid JSON or exceeds its timeout (fail-open or
  fail-closed).

If (e) shows that agy fails open, agy stays `uncertified` until a layer that fails closed is found, and the step watch
remains the only backstop. The same probe run also checks P-AG-06, that `agentMode:""` yields
`init.permission_mode == "request-review"`, and P-AG-05, that strict mode soft-denies allowlisted MCP calls when agy
runs headless. Spec 05 owns these probes; this command's stdin parsing follows the fixture they record.

### 9.4 Interactive approval in `watch`

When a run stream delivers an `approval` in state `pending` and stdout and stdin are TTYs (and no `--no-prompt`),
the CLI prints the card and asks `[o]nce  [r]un  [a]lways  [d]eny  [s]kip >`. `a` prints the grant scope and asks
for confirmation (no password, D8). `d` asks for one line of feedback. `s` keeps watching. A `409 already_decided` (decided elsewhere)
prints the winning decision and continues. Without a TTY the CLI prints the card and the exact `daromadar approve`
command, then continues (or exits 11 with `--exit-on-wait`).

### 9.5 Reauth in the CLI

On `401 reauth_required` (or proactively for the commands marked `R` in §9.3) the CLI reads the password from the
TTY (rpassword, no echo) or from `--password-file <p>` (0600; a global flag that only these commands read). It calls
`POST /api/v1/auth/reauth`, then repeats the request once with `X-Daromadar-Reauth`. The reauth token lives only in
process memory. Without a TTY or password file → exit 4.

### 9.6 `providers login <id>`

`providers login`, `providers terms` and the `terms-ack` and `hold` routes arrive with `m6-router` (spec 11 §3.4).
Until then, inside `init`, steps 1 and 2 below run in their offline form for `claude` only, and `init` prints the
vendor login command instead of running steps 3 to 7 (spec 05 §14.5, decision 57).

Runs the vendor's own login inside daromadar's dedicated profile (brief §7), after the vendor-terms acknowledgement
that D4 and spec 05 §14.4 require. Spec 05 §14 owns the vendor commands; this section owns the sequence. The CLI
spawns the vendor binary with inherited stdio from `system.rs`. daromadar never reads the resulting credentials.
The login mode follows the provider's `auth` setting in `routing.toml` (spec 05).

Profile environment: every vendor command below runs with exactly the profile variable that spec 05 §4.1 sets for
that provider's turns (`CLAUDE_CONFIG_DIR` for `claude`, `CODEX_HOME` for `codex`, `HOME` for `agy`), with the value
spec 05 §4.1 defines. This spec does not restate the paths; the CLI gets them through `daromadar_daemon::offline`
(§1) from the same spec 05 profile code the per-turn spawn uses, so a login is always visible to the turns. The CLI
creates the profile directory 0700 before spawning (Codex requires `CODEX_HOME` to exist [research: codex Q3c]).

| provider / mode | command run (profile env of spec 05 §4.1) | source |
|---|---|---|
| `claude`, `subscription` | `claude auth login --claudeai` under spec 05 §4.1's `CLAUDE_CONFIG_DIR` (credentials and the macOS Keychain entry are keyed to that dir) | spec 05 §14.1 (local `claude auth login --help` 2.1.332); [research: claude, "Gaps the skeptic found" — dedicated `CLAUDE_CONFIG_DIR`] |
| `claude`, `api_key` | `claude auth login --console` under the same `CLAUDE_CONFIG_DIR` (the vendor's flow stores the credential) | spec 05 §14.1 |
| `claude --oauth-token` | the owner runs `claude setup-token` (prints a token without saving it); the CLI reads the pasted token with no echo and stores it via `PUT /api/v1/vault/secrets/providers/claude-oauth-token` (kind `bearer`, spec 04 `BearerToken`; single pin `env:CLAUDE_CODE_OAUTH_TOKEN`, no origin pin, so only `EnvVarSink` can use it), with reauth | [research: claude Q7e]; spec 05 §14.1 |
| `codex`, `subscription` | `codex login --device-auth -c cli_auth_credentials_store="file"` under spec 05 §4.1's `CODEX_HOME`; fallback `codex login -c cli_auth_credentials_store="file"` (browser). Every codex command run against the profile carries the same `-c cli_auth_credentials_store="file"` pin (spec 05 owns `codex login status` and the app-server quota probe). **Probe:** P-CX-11 (extended): `codex login status -c cli_auth_credentials_store="file"` and `codex app-server -c cli_auth_credentials_store="file"` both find the device-auth login stored in the profile's `auth.json` (spec 05 §4.1's `CODEX_HOME`, `<data>/providers/codex/home/`), and no macOS Keychain item is created during login, status or the app-server probe | [research: codex Q3c, Q8b]; spec 05 §14.2 |
| `codex`, `api_key` | `codex login --with-api-key -c cli_auth_credentials_store="file"` under the same `CODEX_HOME`; the CLI prompts with no echo and pipes the key to codex's stdin; daromadar does not store it | spec 05 §14.2 |
| `agy`, `subscription` | interactive `agy` (TUI sign-in) or `agy acp --login` under spec 05 §4.1's profile `HOME`. **Probe:** P-AG-02, which of the two persists a login that `agy -p` under the same `HOME` finds; whether that `HOME` isolates it from the owner's own `Antigravity CLI` Keychain item is spec 05's P-AG-01 [research: agy Q1c]. If P-AG-01 shows isolation is impossible, the owner is asked at that point (spec 05); this spec does not pre-decide a fallback | spec 05 §14.3 |
| `agy`, `api_key` | no vendor login: `daromadar vault set vault://providers/gemini-api-key --kind opaque --pin env:GEMINI_API_KEY` (spec 04 `Opaque`, env-only; injected through `EnvVarSink` as `GEMINI_API_KEY`) | spec 05 §14.3 |
| `api:<name>` | no vendor binary: prompts for the API key and stores it at the provider's vault handle pinned to its API origin (handle naming: spec 05) | brief §7 |

Sequence:

1. **Terms** (CLI providers `claude`, `codex`, `agy`). Skipped when `terms_digest` already equals the digest of the
   shipped quote set. Otherwise the CLI prints that vendor's quote set verbatim, with its URLs (`TermsView.text`,
   spec 05 §15; from `GET /api/v1/providers/{id}/terms` when the daemon is reachable, else the identical copy
   compiled into `daromadar-providers`). For `agy` the block is headed "Owner's risk decision D4, not Google policy"
   (brief D4). On a TTY the owner must type `I accept` exactly (after trimming surrounding whitespace); any other
   input aborts with exit 1 and the provider stays unroutable (`TermsNotAcknowledged`, spec 05). Without a TTY,
   `--accept-terms` stands for the typed acceptance, and its absence exits 2.
2. **Record the acknowledgement.** Daemon reachable: `POST /api/v1/providers/{id}/terms-ack {terms_digest,
   quote_set_version}` (sensitive, so the password is asked, §9.5); `409 terms_changed` (a newer release shipped
   other text) repeats step 1. Daemon not reachable (for example inside `init`): the CLI takes `<data>/daemon.lock`
   for the rest of the command, so no daemon can start, and (through `daromadar_daemon::offline`, §1) writes
   `terms_ack_at_ms`, `terms_digest` and `terms_quote_set_version` to `provider_profiles` (the same three columns
   spec 05 §14.4 stores online; spec 13's CHECK requires them together) with one
   `ProviderStateStore::save_profile` call after a `load_profile`, so the other columns keep their values (spec 05
   §3.3, §14.5; spec 13 §6.2), which writes the
   `provider.terms_acknowledged` audit event (spec 08, payload `provider_id`, `terms_digest`, `quote_set_version`) in
   the same transaction. The daemon seeds its audit head
   from the database at its next start (spec 08 §6.4), so this append is not a foreign append.
3. **Hold.** If the daemon is reachable: `POST /providers/{id}/hold {hold:true}`, which stops new routing and waits
   for in-flight turns to finish (OpenAI documents that one `auth.json` copy should serve one serialized job stream
   [research: codex Q8b]). An in-flight turn holds its slot and the shared (claude, agy) or exclusive (codex)
   profile lock until its child is reaped (spec 05 §4.4 steps 1 and 9), so the drain also frees the lock. On `409
   provider_busy` (turns still running after 60 s, spec 05 §12.4) the CLI releases the hold and exits 6; it has
   not taken the lock yet. Daemon not reachable: no hold.
4. **Profile lock.** Only after the hold has resolved: take `<data>/run/provider-<id>.lock` exclusively
   (`std::fs::File::try_lock`, spec 05 §4.4/§14), whether or not the daemon is reachable. `WouldBlock` (another
   login, a second daemon instance, or a vendor process outside the drained turns) → release the hold (if taken) and
   exit 6 CONFLICT "provider profile in use". The hold stops new routing; the lock is what guarantees no daemon
   vendor process (including one started after a daemon restart) runs beside the login. Keep the lock until the
   step 5 login child has exited and been waited for (also on failure, via drop guard). This order matters: taking
   the lock before the hold would make any in-flight turn's shared lock fail step 4 at once, and a turn that had
   its slot but not yet the lock would poll for it while holding the slot, so the hold's drain would time out.
5. **Login.** Spawn the row's command and wait.
6. **Release.** First the profile lock, once the login child has exited and been waited for; then the hold, `POST
   …/hold {hold:false}`. Both are released even when login fails (drop guards plus best-effort release).
7. **Refresh and self-test.** Daemon reachable: `POST …/refresh`, then `POST …/self-test {canary:true}` (spec 05
   §14.4). The CLI opens `GET /api/v1/events` before the POST. It waits for a `provider` event for `<id>` whose
   `last_self_test.self_test_id` equals the returned `self_test_id`. It also polls `GET /api/v1/providers/{id}` every
   5 s for the same match. It stops after `--timeout` (default 5 min); on timeout it prints `self-test result not
   observed` and exits 9. On a match it prints login state and self-test findings (a skipped canary is the finding
   `canary_skipped:<reason>`, spec 05 §4.10: not passed, exit 9). Daemon not reachable: skip;
   the daemon's startup self-test (§10 step 10) or `init` (spec 10 §6 step 11) runs it.

Exit: 0 login succeeded and the self-test passed (or was deferred); 1 vendor login failed or terms declined; 2
non-interactive without `--accept-terms`; 6 the hold got `409 provider_busy` (step 3) or the provider profile lock
is held after the hold resolved (step 4); 9 the self-test did not pass or its result was not observed (step 7). `daromadar providers terms <id> --accept`
runs steps 1–2 alone.

## 10. `daromadar serve` lifecycle

`serve` runs in the foreground and never daemonises. launchd and systemd user units, restart policy and log capture
are in spec 10; the exit codes below are the ones spec 10 §7.3 relies on (§9.2). Startup order (composition in
`daromadar-daemon`):

| # | step | failure |
|---|---|---|
| 1 | load and validate `daromadar.toml` (unit-string durations and sizes, `deny_unknown_fields`, `config_version`, loopback-only `console.listen`), `policy.toml`, `routing.toml`. Until `m4-vault-wiring` a release build also compiles `policy.toml` and refuses to start when it compiles to another hash than the built-in `balanced`; the message names the file and `m4-vault-wiring` (spec 07 §9.5). A release build also refuses the dev build guard's inputs: a `[dev]` table, `DAROMADAR_CRASHPOINT`, or an existing `<data>/dev/` (spec 11 §3.4) | exit 78 |
| 2 | lower `RLIMIT_CORE` (soft and hard) to 0 through `rustix::process::setrlimit` (spec 10 §7: no core dumps of a process that may hold the unsealed vault key). Create missing dirs with 0700. Then check `<data>`, `<data>/checkpoints/` (and its subdirectories), `<config>/secrets/`, `<config>/infra/secrets/`, `local-api.token`, `<data>/auth-mac.key` and every file in those secret directories, and in a dev build (feature `dev-tools`) also `<data>/dev/` and `<data>/dev/control-mac.key`, the key of `DevControlMacKey` that confers Allow decisions there (spec 07 §9.5): each must be owned by the daemon's uid and have `mode & 0o077 == 0`; the dev key must also exist and be exactly 32 bytes, else the message names `daromadar init` (spec 10 §6 step 6). Any group- or other-accessible entry refuses startup, naming the path and the fix (`chmod` and, for ownership, `chown`, and `daromadar doctor --fix` offline, labelled "planned (available from milestone M7)" until `m7-ops` builds it) (spec 14 decision 14; spec 10 `dirs.perms` reports this as `fail`) | exit 78 (unsafe permissions, or lowering `RLIMIT_CORE` failed); exit 1 if a dir cannot be created |
| 3 | exclusive lock `<data>/daemon.lock` (`std::fs::File::try_lock`; **Probe:** available at the workspace MSRV 1.94) | exit 6 "already running" |
| 4 | tracing + OTel (spec 08): JSON log file in the log dir + human stderr. Until `m4-telemetry` only these local layers (spec 08 §11 "By milestone"): no OTLP export, and the `[telemetry]` keys have no effect | continue without OTLP if the collector is down |
| 5 | connect PostgreSQL as the app role; retry with backoff for up to `db.startup_wait` (default `"60s"`) | exit 75 |
| 6 | PostgreSQL advisory lock for the daromadar database (one `serve` per database, brief §1) | exit 6 |
| 7 | compare each schema's applied migration version with the binary's. Ahead (`SchemaTooNew`) → exit 78. Behind with `db.migrate_on_start = "check"` (default, spec 10 §9.2 and §7.3): log "run `daromadar db migrate`" and exit 78, so `serve` never runs owner-role DDL unless the owner opts in. Behind with `"auto"` (opt-in): pre-migration dump if `backup.pre_migration`, then the `db migrate` orchestrator as `daromadar_owner` (spec 10 §7.3 and §11.1, spec 13 §3.4) | exit 78 (too new; behind under `check`; under `auto`: owner credentials missing or the migration pass failed); exit 75 when the migration lock times out under `auto` (`LockTimeout`, restarted) |
| 8 | vault starts sealed (keychain auto-unseal only if opted in, spec 04) | sealed is not an error |
| 9 | build services; run the startup reconciliation of spec 12 §10.3 (it ends every attempt, token, reservation and orphaned call that the previous process left); only then start the MCP server on an ephemeral loopback port (spec 16) | exit 1; exit 75 when the reconciliation cannot reach the database |
| 10 | startup self-tests: spec 10 §8.2 (`Required` and `Degrades` checks), provider self-tests (spec 05), sandbox preflight (spec 06). Until `m6-router` only `claude`: `serve` first reads `claude auth status --json` into `provider_profiles.login_status` (spec 05 §14.1, §14.5), then runs the self-test and a due canary | a `Required` failure exits with spec 10 §7.3's code; otherwise mark the provider / feature unavailable; health `degraded` |
| 11 | bind the console listener `console.listen` | exit 6 "port in use" |
| 12 | ensure an active local API token + file (§3.7) | exit 1 |
| 13 | write `<data>/daemon.json` (0600): `{pid, version, api_version, console_url, mcp_port, boot_id, started_at_ms}` | exit 1 |
| 14 | start workers: zaamin worker (it claims the in-flight runs; step 9 already reconciled them), the periodic reconciler (spec 12 §10.3), cron, telemetry outbox exporter, audit checkpointer | |
| 15 | health `ok` or `degraded`; systemd `READY=1` (spec 10 §7.2); log `ready console_url=… mcp_port=…` | |

`/api/v1/health` answers `starting` from step 11 until step 15.

| signal | action |
|---|---|
| SIGINT / SIGTERM | health `stopping`; `POST /api/v1/runs` → 503; SSE streams get `shutdown`; start no new attempt, `exec:{id}` claim or auxiliary model call (spec 12 §4.2 step 6); wait for in-flight turns up to `daemon.shutdown_grace` (default `"30s"`, spec 10 §9.2) while the MCP server and the zaamin worker go on, so that the turns keep their tools and their leases; then the runtime closes the gate of every attempt left, and of any that still appears, and calls `interrupt(Kill)` (spec 12 §4.3): vendor subprocess terminated (SIGTERM, SIGKILL after 5 s). Only then, at the same time, stop the MCP server (`mcp.shutdown_grace`) and fire the zaamin worker's shutdown signal: it stops claiming, waits `zaamin.shutdown_grace`, drops what is left and releases the leases. Interrupted turns re-run as a new attempt after restart, with receipts (brief §6.2). Flush outbox/OTel (bounded 5 s), remove `daemon.json`, release locks, exit 0 |
| second SIGINT / SIGTERM | exit 130 immediately. Leases expire on their own and the recovery path handles the rest |
| SIGHUP (policy from `m4-policy`, routing from `m6-router`) | reload `policy.toml` + `routing.toml` (same validation as `policy reload`; a failed reload keeps the active version and logs the errors; while the vault is sealed a changed policy is not activated, spec 07 `ReloadError::VaultSealed`, and the log says "unseal the vault to activate a policy"); reopen log files. `daromadar config reload` does the same through the API |
| SIGHUP, until `m4-policy` (policy) and `m6-router` (routing) | reopen log files and read `policy.toml` and `routing.toml` again. Both unchanged (same compiled `PolicyHash`, same `routing.toml` digest): log "nothing to reload" and go on. A file that fails to parse, validate or compile: log the errors and keep what was loaded at boot (spec 07 §9.3). A file that changed and is valid: log that reload arrives with `m4-policy` (policy) or `m6-router` (routing), then stop at once with the SIGTERM sequence above and `daemon.shutdown_grace` taken as 0: no new attempt, `exec:{id}` claim or tool call is admitted, every gate is closed, vendor processes are interrupted, the shutdown checkpoint is written; exit 78 with "policy.toml changed; start `daromadar serve` again to load it" (or routing.toml), plus spec 07 §9.5's refusal text when a release build would refuse the new policy. This SIGHUP never sets the sealed hold, whose `unseal:*` waits nothing could wake before `m4-vault-wiring`; interrupted turns re-run as new attempts after the restart, with receipts. `config reload` arrives with `m6-router` |

## 11. Configuration keys

The format rule is spec 10 §9.2's: every table has `deny_unknown_fields`; durations are strings with a unit
(`ms|s|m|h|d`) and sizes are strings with `B|KiB|MiB|GiB`, both parsed by `daromadar_types::config`; key names carry
no `_ms`, `_s` or `_bytes` suffix. After parsing, the console holds durations as `u64` milliseconds (brief §3). This
spec owns the semantics and defaults of the keys below; spec 10 §9.2 lists the same keys in its `daromadar.toml`
reference. Keys used here but owned elsewhere: `db.startup_wait`, `db.migrate_on_start` and `daemon.shutdown_grace`
(spec 10), `[telemetry]` and `[telemetry.clickhouse]` (spec 08; there is no top-level `[clickhouse]` table), among
them `telemetry.clickhouse.ui_url` (default
`http://localhost:8123`), the target of the console's "Open ClickStack UI" link (§3.4, §5). The console reads that
key and defines no telemetry key of its own. `backup.age_recipient` and `audit.checkpoint_mirror_dir` (specs 10 and
08) are read by `backup create` and set by `init`.

```toml
[console]
listen = "127.0.0.1:3939"          # loopback only (validated, §2.1); there is no `bind` key
cookie_secure = false              # see §3.4
session_idle = "12h"
session_absolute = "7d"
reauth_window = "5m"               # the only re-auth window; spec 14 refers to it
max_body_size = "1MiB"
sse_channel_capacity = 1024
sse_keepalive = "15s"
sse_auth_recheck = "60s"
sse_max_per_caller = 16
sse_resume_max = 1000              # global stream: largest audit-seq gap caught up on reconnect (§8.3)
login_max_failures = 5
login_max_lock = "15m"

[console.password_hash]            # Argon2id; recorded in each PHC string
m_cost_kib = 65536
t_cost = 3
p_cost = 1

[api]
reauth_extra = []                  # v1 accepts only []; there is no approval_any option (owner decision D8)
```

## Tests

### Fast tier (`cargo nextest run --workspace --lib`; no network, no DB; `FakeServices`, `FakeAuthStore`, `FakeFeed`, `FixedClock`, `SeqIdGen`, `SeqEntropy`, cheap `PasswordHasher`)

Router tests use `tower::ServiceExt::oneshot` against `router(state)`. SSE tests drive `RunStream` with scripted
inputs and assert sequences, never durations.

1. `fragment_vs_full_page`: for every page route, a request without `HX-Request` gets `<html>` + nav. With
   `HX-Request: true` it gets the `#main` fragment and no `<html>`. With `HX-History-Restore-Request: true` it gets the
   full page. All carry `Vary: HX-Request`.
2. `panel_routes_redirect_without_hx`: `/runs/{id}/ledger` without `HX-Request` → 303 to `/runs/{id}`.
3. `form_routes_both_modes`: each mutating route returns 303 without HX and 200 with a fragment with HX.
4. `unauthenticated_html_redirects`: GET → 303 `/login?next=`. With HX → 401 + `HX-Redirect`.
5. `csrf_authenticated_missing_token` / `csrf_authenticated_wrong_token` / `csrf_authenticated_good_token`: with a
   valid session cookie, POST `/approvals/{id}/decision` without a token → 403 `csrf_failed`, with another session's
   token → 403, with the right token → 200. This is distinct from the unauthenticated test
   [consult: codex specs/09 review].
6. `csrf_origin_mismatch`: valid session + token, `Origin: http://127.0.0.1:8123` → 403. `Sec-Fetch-Site: cross-site`
   → 403.
7. `login_csrf_double_submit`: login without the matching `daromadar_login_csrf` → 403.
8. `cookie_attributes`: `Set-Cookie` has `HttpOnly`, `SameSite=Strict`, `Path=/`, no `Domain`. With
   `cookie_secure = true` it also has `Secure`.
9. `session_fixation`: login with an existing cookie revokes the old session.
10. `session_idle_and_absolute_expiry`: advance `FixedClock` past each limit → 303 to login.
11. `login_throttle`: 5 failures → lock. During the lock even the right password fails. After the lock it succeeds and
    resets the counter. A locked `/login` does not block reauth or unseal on an existing session or token.
11a. `reauth_throttle_per_session`: 5 failed reauths on one console session revoke only that session
    (`SessionRevoked`, `console.session_revoked`); another session and the API token keep working. On an API token,
    5 failed `POST /api/v1/auth/reauth` lock further reauth on that token only (429 `rate_limited`).
11b. `auth_rows_mac_verified` (spec 14 INV-22): a `console_credentials`, `console_sessions` or `api_tokens` row whose
    `auth_mac` does not verify under `K_auth` → login returns the generic failure without evaluating the PHC, the
    session cookie or bearer token → 401, and `auth.mac_invalid` is recorded once per failure. A bearer token whose
    row is valid but whose hash differs from the in-memory hash of the current `local-api.token` → 401. A row inserted
    with a copied `auth_mac` from another row, or with an edited `workspace_id` / `actor_id` / `scopes`, → 401.
    `mark_reauth` and a password change rewrite the MAC, and the row still verifies afterwards.
12. `reauth_required_console`: vault create without `reauth_password` on a stale session → form with error and no
    `VaultService::create` call. With the right password → call made and `reauth_at_ms` set. Within the window, no
    password is needed. After the window (clock advanced), it is needed again.
13. `reauth_required_api`: each R route without `X-Daromadar-Reauth` → 401 `reauth_required`. With a token from
    `/auth/reauth` → ok. A token bound to another API token id → 401. An expired one → 401.
14. `api_auth`: missing / malformed / unknown / revoked / expired bearer → 401. Cookie-only on `/api/v1` → 401. Good
    token → 200. `last_used_at_ms` is written at most once per 60 s.
15. `api_content_type`: POST with `text/plain` → 415.
16. `host_guard`: `Host: evil.example:3939` → 421 on every route group, including `/static` and health.
    `Host: localhost:3939` → 308 to `127.0.0.1`.
17. `non_loopback_listen_rejected`: `ConsoleConfig` validation rejects `console.listen = "0.0.0.0:3939"`,
    `"192.168.1.2:3939"`, `"127.0.0.5:4000"` and `"[::1]:3939"` with `NonLoopbackListen` and accepts
    `"127.0.0.1:<port>"`; `console.bind` is an unknown-key error.
18. `security_headers_everywhere`: CSP (exact string), nosniff, frame-options, `no-store` on authenticated responses,
    `immutable` on static.
19. `no_inline_script_style_handlers`: render every page and partial with fixtures. Rendered HTML contains no
    `<script>` without `src`, no ` style=`, no ` on[a-z]+=`.
20. `pre_escaped_allowlist`: source scan finds `PreEscaped` only in the allowlisted files.
21. `sri_matches_embedded_assets`: SHA-384 of the embedded bytes equals the consts and `VENDORED.toml`.
22. `untrusted_output_escaped`: transcript, tool result, memory item, skill body, provider error and approval args
    containing `<script>alert(1)</script>`, `"><img src=x onerror=1>`, `hx-get="/vault"` and `{{7*7}}` appear only
    escaped, inside `pre.untrusted[hx-disable]`. Same for the HTML SSE fragments.
22a. `untrusted_notifications_labelled`: a `notify_user` notification and an `ask_user` question with
    `trust = untrusted` render inside `pre.untrusted` with the fixed label on the dashboard, the notification list,
    the Question panel and the HTML SSE fragment; a URL in their text is not a link. `owner`/`daemon` rows carry no
    label. The CLI `notifications` and `answer` output shows the label and sanitises the text.
23. `no_secret_bytes_anywhere` (secret sweep): seed the fake vault with three secrets of different kinds (incl. a TOTP
    seed). Seed the fake transcript and ledger with the scrubbed placeholders the dispatcher would store. Drive every
    GET page, every panel, every `/api/v1` GET, the HTML and JSON SSE streams and the responses to vault create,
    rotate and TOTP enrolment. Assert that no body contains the raw value, its standard/URL-safe base64 in all three
    alignments, hex, percent-encoding or JSON-escaped form, nor the TOTP code for the fixed clock.
24. `vault_sealed_423`: sealed fake → list/create/TOTP enrolment → 423. Status, unseal and seal work.
25. `approval_decision_rules`: digest mismatch → 409 `digest_mismatch`. Second different decision → 409
    `already_decided` with the winner. Same decision repeated → 200. Expired → 410. Deny without `feedback` key → 422.
    Other-workspace approval → 404.
26. `idempotent_run_create`: the same `Idempotency-Key` twice → one run; 201 then 200.
27. `artifact_content_headers`: octet-stream, attachment, nosniff, `X-Content-SHA256`, even for an HTML artifact.
28. `error_bodies_have_no_input_echo`: validation errors on vault and login routes never contain submitted values.
29. `sse_order_contiguous`: scripted bus `Transcript{3}`, `Transcript{1}`, `Transcript{2}` with the store holding 1..3
    → client receives ids 1, 2, 3 exactly once, in order.
30. `sse_subscribe_before_read`: an event committed between snapshot read and catch-up is delivered exactly once.
31. `sse_last_event_id_resume` (JSON stream): connect with `Last-Event-ID: 3` while the store holds 1..5 → `hello`, `snapshot`, 4, 5,
    then live 6. Invalid `Last-Event-ID` → treated as absent.
32. `sse_lag_resync`: force `RecvError::Lagged` → `resync{lagged}`, `snapshot`, catch-up from the cursor, no duplicate
    ids.
33. `sse_state_events_have_no_id` and `sse_state_coalescing`: 10 `ToolCallChanged` for one call queued → one
    `tool_call` event.
34. `sse_auth_expiry_and_revocation`: `SessionRevoked` for the caller → `auth_expired` then close. Clock past expiry at
    recheck → `auth_expired`.
35. `sse_workspace_isolation`: events of another workspace or run are never emitted.
36. `sse_terminal_end` and `sse_shutdown`.
36a. `sse_global_resume_from_audit_seq`: fake chain head 20, `Last-Event-ID: 12`, changes 13..20 touching one run
    twice, one approval and the vault → `hello`, `snapshot`, one `run_status`, one `approval`, one `vault`, then
    `cursor{20}` with `id: 20`; a live change 21 announced by `RunChanged` → the `run_status` state event (emitted
    directly, and possibly again from catch-up) then `cursor{21}`. No `Last-Event-ID` → `snapshot` and `cursor{20}`,
    no catch-up.
36b. `sse_global_gap_resync`: `Last-Event-ID` greater than the head, or more than `sse_resume_max` behind →
    `resync{gap}` and `cursor{head}`, no catch-up; an `ObjectRef::None` change advances the cursor without a state event.
36c. `sse_global_direct_object_events`: a `ProviderChanged` whose change is not yet in the audit chain (a `sys/after`
    event still queued) → a `provider` state event is emitted at once and the `cursor` does not move; the later
    `AuditChanged` → catch-up and `cursor{n}`. Ten `ProviderChanged` for one provider queued → one `provider` event. A
    `VaultChanged` and a `Notification` for a `notify_user` row are emitted the same way.
36d. `html_stream_no_duplicate_rows`: the store holds `seq` 1..250. A fresh HTML connect → the snapshot panel holds
    51..250 and catch-up emits nothing; a row 251 committed between `subscribe` and the tail read appears once (in the
    panel or from catch-up, never both).
    A reconnect with `Last-Event-ID: 10` → the header is ignored, the panel holds the last 200 and no row is appended
    twice. A forced `Lagged` → new panel, cursor reset to its `snapshot_seq`. Across all three, every `seq` is rendered
    exactly once in the final panel.
37. `sse_multiline_roundtrip`: a multi-line HTML fragment encodes into several `data:` lines and decodes identically.
38. `sse_connection_limit`: the 17th stream for one caller → 429.
39. CLI `parse_*`: `Cli::try_parse_from` for every command and flag in §9.3.1–§9.3.8 (one case per row, incl. the
    spec 10 operations commands, `stats` subcommands, `audit` subcommands, `sandbox`, `skills add|update|remove`,
    `memory reindex|import|export|predicates add|review list|approve|reject|confirm`, `policy
    explain|suggest|show --compiled`, `grants list|revoke`, `ask --trust` repeated, `approvals deny-all`, `sandbox
    volume mark-trusted`, `backup create --unencrypted`, `backup verify --age-identity`, `restore --age-identity`,
    `init --checkpoint-mirror-dir`, `db rotate-passwords --role owner|app|both`, `runs cancel --with-schedules`,
    `runs resume`, `vault unseal --accept-rollback [--accept-missing-checkpoint] [--passphrase-file]`,
    `vault set --pin env:NAME`, `audit verify --trust-key <64 hex> --mirror-dir --no-compare-clickhouse`,
    `audit acknowledge --restore --all|--workspace`, `audit purge --physical --scan`, `vault rekey --full
    --rotate-host-root`, `memory forget <id> --ended-at <time>`, `schedule add --end-at <time> --overlap queue`,
    `providers self-test --timeout 2m`, `providers login --timeout 2m`, `restore <dir> --db-admin-url <url>`,
    `provider-hook agy-pre-tool-use`). `restore <dir>` without `--db-admin-url` fails to parse, and
    `provider-hook` does not appear in `--help` output. `audit acknowledge --restore
    --seq 3`, `audit acknowledge --all` without `--restore` and `audit purge --physical --reason operator` fail to
    parse.
    `approve` requires exactly one of `--once/--run/--always/--deny`. `--deny` requires a value. `approvals deny-all`
    requires `--feedback`. `policy check` rejects `<tool>` together with `--file`. `vault unseal --accept-rollback
    --keychain` fails to parse. `vault totp --pin` fails to parse. Removed names (`providers probe`,
    `providers test`, `vault put`, `policy grants`, `deny`, `memory predicates add --functional`,
    `audit verify --compare-clickhouse`, `db rotate-passwords --db-admin-url`) fail to parse.
40. CLI `exit_code_mapping`: every API error code → the §7.1 exit code. Connection refused → 3. `stats cache` with a
    503 `unavailable{clickhouse}` → 12; `stats usage --source pg` in the same state → 0.
40a. `doctor_exit_aggregation`: check results all pass/skip → 0; one warn → 14; one warn + one fail → 9.
40b. `audit_verify_exit_mapping`: report without Error findings → 0; one Error finding → 9; PostgreSQL unreachable,
    missing checkpoint directory or missing keys file → 12.
41. CLI `token_file_checks`: mode 0644 → exit 4. Symlink → exit 4. Wrong uid → exit 4 (tempdir fixtures).
42. CLI `json_output_golden` (insta snapshots) for `runs list`, `approvals show`, `vault list`, `providers list`,
    `stats usage`, `stats loops`, `audit pubkey`, errors.
43. CLI `terminal_sanitiser`: ESC, CSI sequences, C1 and bidi controls become visible escapes. `\n` and `\t` are kept.
44. CLI `watch_prompt_flow` with a fake `Io` and `ApiClient`: pending approval → `o` → decision sent with the card's
    digest; `a` → grant scope printed and confirmed, no password asked and no reauth call (D8); 409 → winner printed,
    watching continues.
45. CLI `reauth_retry_once`: 401 `reauth_required` → one reauth + one retry; a second 401 → exit 4.
46. CLI `providers_login_hold_release`: the recorded call order is hold, then profile lock, then spawn; fake spawner
    fails → hold released anyway, after the profile lock, which is released only once the child has been waited for.
46s. CLI `providers_login_profile_lock`: two concurrent `providers login codex` (tempdir data dir, fake spawner that
    blocks) → the second exits 6 "provider profile in use", releases its hold and spawns nothing; a login with the
    daemon unreachable still takes `<data>/run/provider-codex.lock`; `409 provider_busy` on the hold → the lock was
    never attempted, hold released, exit 6. Login while a turn is in flight: a fake daemon whose hold resolves only
    after a simulated `claude` turn drops its shared lock on the same tempdir lock file → the login's exclusive
    `try_lock` succeeds after the drain, the login runs, exit 0.
46t. CLI `self_test_waits_for_matching_id`: a `provider` event with an older `last_self_test.self_test_id` is ignored;
    the event with the returned id ends the wait (exit 0 passed / 9 not passed); with no event, the 5 s poll of
    `GET /api/v1/providers/{id}` finds the match; neither within `--timeout` (fake clock) → `self-test result not
    observed`, exit 9.
46t2. `self_test_accept_changes_needs_canary`: `accept_changes: true` with `canary: false` → 422, the fake harness is not
    called; without the field `accept_changes` is `false`; `--accept-changes --static` → exit 2.
46u. `vault_rekey_route`: without reauth → 401 `reauth_required`; sealed → 423 (CLI exit 8); quarantined → 409
    `vault_quarantined` (exit 6); with `rotate_host_root` → the fake `VaultService` receives `export_previous`
    containing both labels, and the response carries one `remac` entry per `ControlTable`; a request that would leave
    no slot → 422 `passphrases` (exit 2).
46v. `memory_forget_ended_at`: `{"item_id","ended_at_ms"}` → `MemoryService::forget` called with `Some(ended_at_ms)`;
    without it → `None`; the fake returning `Validation{field:"ended_at"}` → 422 `ended_at` (CLI exit 2).
46w. `schedule_create_end_and_overlap`: `CreateSchedule` with `end_at_ms` and `overlap: "queue"` reaches
    `ScheduleService::create` unchanged; without `overlap` the daemon default applies; an invalid `overlap` → 422
    `overlap`; a `ScheduleView` in state `finished` renders on `/schedules` with its end time.
46x. `purge_reports_stale`: a fake `purge` result with `counts.stale = 2` → the API body carries it and the CLI
    prints the "run `daromadar audit purge-scan` again" line; with `stale = 0` no such line. The purge-scan body has
    only `table`, `key`, `column` per location.
46y. CLI `agy_hook_command`: the hidden command with a fixture stdin from the P-AG-07 probe → exactly one JSON line on
    stdout and exit 0; a 1 MiB + 1 byte input, invalid JSON and a closed stdin → the deny line, exit 0; the command
    opens no socket and reads no file (fake `Io` fails the test on any file or network access).
46z. CLI `restore_exit_mapping` (fake offline layer): missing `--db-admin-url` → 2; another session on `daromadar` →
    6; staged file hash mismatch → 9; `SchemaTooNew` → 78 with nothing changed; failed `pg_restore` → 1.
46a. CLI `providers_login_terms`: digest not yet acknowledged → quote set printed (for `agy` with the D4 heading);
    input `I accept` → `terms-ack` sent with the shown text's SHA-256 before the vendor spawn; input `yes` → exit 1,
    no spawn, no ack; non-TTY without `--accept-terms` → exit 2; `409 terms_changed` → text re-fetched and asked
    again; digest already current → no prompt. Daemon unreachable → the ack (`terms_ack_at_ms`, `terms_digest`,
    `terms_quote_set_version`, all three non-NULL) and the `provider.terms_acknowledged` event are written in one
    `ProviderStateStore::save_profile` call while `daemon.lock` is held.
46b. `terms_ack_route`: `POST /api/v1/providers/{id}/terms-ack` without reauth → 401 `reauth_required`; with a digest
    other than the shipped quote set's → 409 `terms_changed`; correct → `ProviderView.terms.current = true`.
46c. `skills_add_requires_reauth` and `skills_remove_does_not`; `skills add` with an unknown front-matter key →
    exit 2 with the `SkillError` code.
46d. `answer_uses_notification_id`: `answer` posts `open_question.question_id` (a `NotificationId`); a stale id →
    409 `no_open_question` → exit 6.
46e. `approve_already_decided_card`: fetched card not `pending` → prints the decision, sends nothing, exit 6.
46f. `deny_all_pending`: a run with three pending approvals, one decided concurrently → `{"denied":2}`; the decided
    one keeps its decision; route needs no reauth.
46g. `mark_trusted_requires_reauth`: `POST …/mark-trusted` without reauth → 401 `reauth_required`; with reauth →
    `VolumeView` with empty taint and `SandboxService::mark_volume_trusted` called once; a locked volume → 409
    `resource_in_use` → CLI exit 6.
46h. `control_mac_routes_sealed`: with a sealed fake vault, `allow_once` / `allow_for_run` /
    `always_allow_scoped` decisions, policy reload (`dry_run=false`, changed policy), schedule create and skill
    register → 423 `vault_sealed` and no state change (the policy reload error carries "unseal the vault to activate
    a policy"); a `deny` decision, `deny-all`, a policy dry run, grant revoke, schedule delete and skill remove →
    success; CLI `approve --once` and `policy reload --yes` in that state → exit 8, `approve --deny x` → exit 0.
46k. `vault_unseal_rollback_acceptance`: quarantined fake vault → unseal without flags → 409 `vault_quarantined`
    (CLI exit 6, message names the reason and `--accept-rollback`); `accept_rollback: true` without reauth → 401
    `reauth_required`; with reauth and the passphrase slot → `VaultService::unseal` called with
    `UnsealOpts { accept_rollback: true, .. }` and `VaultStatus.quarantine = null`; with `slot: keychain` → 422
    `accept_rollback`. A plain unseal (both flags false) needs no reauth.
46l. `totp_enrol_attaches_to_web_login`: enrolment on a `web-login` secret → 200 `SecretMeta` with
    `current_version` + 1, the same pins and `totp` set; on a `bearer` secret → 422 `kind`; unknown handle → 404; a
    body with `pins` → 422 (unknown field).
46m. `pin_spec_wire`: `{"env":"CLAUDE_CODE_OAUTH_TOKEN"}` and `{"origin":"https://a.example","path_prefix":null}`
    round-trip; a body with both keys or with zero pins → 422.
46n. `row_versions`: snapshot holding a `tool_call` with `version` 7 and a later live `tool_call` for the same row with
    `version` 5 → the fake JSON client keeps version 7; `?rows_after_version=7` → the snapshot's `tool_calls` and
    `attempts` contain only rows with `version > 7`, taken from `rows_changed_since`.
46o. `runs_resume_and_cancel_with_schedules`: `POST /runs/{id}/resume` on a run waiting on `resume:{n}` → 202 and
    `RunService::resume` called once; on any other run → 409 `not_resumable` (CLI exit 6). `runs cancel
    --with-schedules` sends `with_schedules: true`. The resume half runs from M2; the
    `--with-schedules` half at `m4-vault-wiring` (at M2 the flag exits 2 naming it).
46p. `audit_acknowledge_conflict_and_explain_labels`: acknowledge with a `found_seq` other than the latest
    unresolved detection → 409 `not_latest_detection` → CLI exit 6. `acknowledge {restore:true}` without reauth →
    401 `reauth_required`; with reauth: sealed fake vault → 423 (exit 8), `NothingSuperseded` → 409
    `nothing_superseded` (exit 6), `VerifyFailed` → 409 `verify_failed` (exit 9), success → `AuditService::accept_restore`
    called once with `None` for `--all`. `purge {physical_done:true}` → `purge_physical_done` called once; a scan not
    pending the owner step → 404 (exit 5); CLI `audit purge --physical` with the daemon unreachable → exit 3 and the
    owner-role rewrite never called. `policy explain` of a call decided by a version
    whose MAC is invalid prints "unverified"; by the built-in bundle prints "built-in (vault sealed)".
46q. `cli_always_without_reauth` (D8): `POST /api/v1/approvals/{id}/decision` with the `local_cli` token and each of
    `allow_once`, `allow_for_run`, `always_allow_scoped` and `deny`, with no `X-Daromadar-Reauth` → 200 (for
    `always_allow_scoped` a `grant_id` is returned) and the reauth endpoint is never called; CLI `approve --always
    --yes` sends one request and reads no password (fake `Io` fails the test on a password read). A console session
    whose `reauth_at_ms` is older than the window posting `always_allow_scoped` to `/approvals/{id}/decision` still gets
    the reauth form and no `ApprovalService::decide` call. `api.reauth_extra = ["approval_any"]` is a config
    validation error (78 in `serve`).
46r. `repin_requires_reauth`: `POST /api/v1/audit/pubkey/repin` without `X-Daromadar-Reauth` → 401
    `reauth_required` and no `AuditService::repin_signing_key` call; with reauth and a sealed fake vault → 423 (CLI
    exit 8); with reauth and an unsealed fake → called once, response carries `dropped_entries`. CLI `audit pubkey`
    without `--repin` makes no API call (daemon down → still exit 0); `audit pubkey --repin` with a failed reauth →
    exit 4.
46i. `auth_audit_strings`: login success/failure, logout, console and API reauth, session revoke, password change,
    token rotation emit exactly the spec 08 §4.10 `event_type` strings, with no password or token bytes in payloads.
46j. `backup_requires_recipient_or_unencrypted`: no `backup.age_recipient` and no `--unencrypted` → exit 2 before
    any dump starts; `restore` of an encrypted fixture without `--age-identity` → exit 2.
47. CLI `api_url_must_be_loopback`: `--api-url http://10.0.0.1:3939` → exit 2.
48. `serve` startup state machine (daemon crate, fakes): invalid config, unknown key or `_ms` integer duration → 78;
    `<data>`, `local-api.token`, `auth-mac.key` or a file in `secrets/` with mode 0640 / 0604 → 78 naming the path; a fake
    `setrlimit(RLIMIT_CORE, 0)` that fails → 78 before the lock is taken; lock held → 6;
    port in use → 6; schema ahead → 78; schema behind with no `migrate_on_start` key (default `"check"`) or with
    `"check"` → 78 with the `daromadar db migrate` hint and the migrator never called; behind with `"auto"` →
    migrator called once, then ready; `"auto"` with a failing migration pass or missing owner credentials → 78;
    `"auto"` with `LockTimeout` → 75; DB never up → 75 after
    `db.startup_wait` (simulated clock); SIGTERM path emits `shutdown` on open streams and removes `daemon.json`;
    `startup_reconciliation_before_mcp_listener` (a fake reconciler that fails keeps the port closed).
49. `config_unit_strings`: `[console]` defaults round-trip; `session_idle = "12h"` → 43 200 000 ms;
    `reauth_window = "5m"` → 300 000 ms; `max_body_size = "1MiB"` → 1 048 576; `session_idle_ms = 43200000` →
    unknown-key error.
50. `ui_url_cookie_host_warning`: `[telemetry.clickhouse] ui_url = "http://127.0.0.1:8123"` loads with a
    warning; the default `http://localhost:8123` loads without one; `telemetry.clickstack_url` and a top-level
    `[clickhouse]` table (e.g. `[clickhouse] ui_url = …`) are unknown-key errors (78 in `serve`).
51. CLI `providers_login_profile_env`: with a fake spawner, `providers login claude|codex|agy` spawns with exactly the
    profile variable and value that spec 05 §4.1's per-turn spawn uses for that provider (one shared function, compared
    by equality, not by a copied path literal), and the profile directory exists with mode 0700 before the spawn.
52. CLI `global_dir_flags_use_resolver`: `--data-dir /x` gives the same `Dirs` as `DAROMADAR_DATA_DIR=/x`; the flag
    wins over the variable and over `DAROMADAR_HOME`; `--data-dir rel/x` → exit 2.
53. CLI `ring_provider_installed_before_client_build` (one process per test under nextest, so the process-default
    provider starts empty): before `system::tls::install_ring_provider()`, `rustls::crypto::CryptoProvider::get_default()`
    is `None`; after it returns `Ok`, it is `Some` and `HttpApiClient::new` for `http://127.0.0.1:3939` succeeds; a second
    call returns `Err`. A source check on `src/main.rs` asserts that `install_ring_provider` is called before
    `daromadar_cli::entry`.
54. First cut of M2 (decision 57; each until the milestone it names):
    - `run_detail_wait_and_notifications`: `RunDetail.wait` equals the run's `wait_key` and `wait_deadline_ms` (null
      when the run waits on nothing); `notifications` lists the run's notifications newest first, at most 100,
      trust-labelled (§4.5); `runs show` prints the next-step line for each wait-key prefix (`answer:`, `approval:`,
      `resume:`, `provider:`, `quota:`, `backoff:`, and `unseal:` with M2's `runs cancel` text, one case each for
      `unseal:{n}` and `unseal:exec:{id}:{u}`) and nothing for a run that does not wait.
    - `refused_flags_name_their_milestone`: `ask --continue`, `--skill`, `--trust`, `--watch`, `--exit-on-wait` and
      `--provider codex`; `approve --run` and `--always`; `init --rotate-token` and `--checkpoint-mirror-dir`; `runs
      cancel --with-schedules`; `audit verify --keys`, `--trust-key` and `--mirror-dir`: each exits 2 before any
      request, with a message naming its milestone; `POST …/decision` with `allow_for_run` or `always_allow_scoped`
      → 422 `decision_not_offered` with `details.milestone = "m4-policy"`, and the approval stays `pending`.
    - `init_flags_at_m2`: every `init` flag of §9.3's M2 list, one case each: the accepted flags run (`--no-providers`
      creates no profile directory, records no terms and prints no login command; `--yes` changes nothing); each
      refused flag, alone and beside accepted ones, exits 2 before step 1 with a message naming its milestone, and
      nothing is created.
    - `serve_refuses_non_builtin_policy_in_release_build` (daemon crate, release configuration of the test): a
      `policy.toml` that compiles to another hash than the built-in `balanced` → 78 naming the file and
      `m4-vault-wiring`, before any listener binds; the built-in file → ready, sealed. `<data>/dev/` present → 78
      naming the directory.
    - `sighup_interim` (daemon crate, one case each): both files unchanged → "nothing to reload", the daemon goes on;
      a broken `policy.toml` → errors logged, boot policy kept; a changed valid `policy.toml` → no attempt,
      `exec:{id}` claim or tool call admitted after the signal, every gate closed, the shutdown checkpoint written,
      exit 78 naming the file; a changed valid `routing.toml` → the same naming that file; in no case is an
      `unseal:*` wait key written.
    - `unsafe_permissions_message_labels_doctor_planned`: the step 2 refusal names the path, the `chmod` (or `chown`)
      fix and `daromadar doctor --fix` with "planned (available from milestone M7)" until `m7-ops`.
    - `startup_reads_claude_login_before_self_test`: step 10 reads `claude auth status --json` into
      `provider_profiles.login_status` before the self-test, and a logged-out profile starts no canary.

### Slow tier

- `argon2_real_params`: login, reauth and password change with default parameters (`slow` module).
- `proptest_sse_codec`: arbitrary UTF-8 payloads (incl. `\r`, `\n`, `:`) round-trip through the encoder and decoder.
- `proptest_escaping`: arbitrary strings rendered in text and attribute positions never produce a parsable tag or
  attribute (checked with a small HTML tokenizer in dev-dependencies).
- `proptest_run_stream`: random interleavings of bus events, lags and catch-up pages always yield a strictly
  increasing, gap-free (relative to the store) id sequence.

### Integration tier (`tests/`, `DAROMADAR_IT_PG_URL`)

The CLI scenarios below live in `daromadar-cli`'s integration target (`crates/daromadar-cli/tests/`), the only package
that gets `CARGO_BIN_EXE_daromadar` (spec 11 §5.1); they drive the `daromadar-scripted-cli` fake vendor binary
(spec 11 §3.4). The console-only cases live in `daromadar-daemon`'s integration target.

- `session_persists_across_restart` and `token_auth_against_pg` with `daromadar-store-pg`.
- `global_sse_resume_against_pg`: watch `/api/v1/events`, disconnect, decide an approval and finish a run through the
  API, reconnect with the last `cursor` id → the approval and run state events arrive once, followed by
  `cursor{head}` equal to `daromadar.audit_chains.head_seq`.
- `sse_resume_across_daemon_restart`: watch, stop the daemon mid-run, restart, reconnect with `Last-Event-ID`, receive
  the remaining transcript exactly once.
- `cli_end_to_end_fake_provider`: `daromadar init` (temp dirs, test DB) → `serve` → `ask --watch` with
  `daromadar-scripted-cli` as the provider binary → pending approval → `daromadar approve --once` from a second process → run completes → exit 0.
- `m2_acceptance_via_cli` (spec 11 M2): request a tool → approval persisted → stop `serve` → restart →
  `daromadar approve` → effect runs once → receipt visible in `runs show --ledger`; crash variant shows
  `indeterminate` with the "Outcome unknown" text.
- `audit_verify_cli_offline`: daemon stopped; `daromadar audit verify` passes, then fails (exit 9) after a test
  tampers with one `audit_events` row; with the checkpoint directory removed it exits 12.
- `providers_login_offline_ack`: daemon stopped; `providers login claude --accept-terms` with a fake vendor binary →
  `provider_profiles.terms_ack_at_ms`, `terms_digest` and `terms_quote_set_version` set (the spec 13 CHECK holds)
  and `daromadar audit verify` passes afterwards; `serve` then starts
  without an `audit.head_mismatch`.

## Out of scope for v1

- Chat channels of any kind (Telegram, Slack, Discord, webhooks) (D1).
- Non-loopback listening, TLS, device pairing and device tokens (§3.8 design reserved).
- Multiple human users, roles and membership UI.
- Markdown or HTML rendering of model output; first-party JavaScript; browser-based vendor login.
- Editing Cedar or `policy.toml` text in the browser (the console checks, diffs and activates the file).

## Decisions taken in this spec

1. The console depends only on its own service traits (§6). `daromadar-daemon` implements them, so
   `daromadar-console` has no adapter or runtime-internal dependency and is fully fast-tier testable.
2. `/api/v1` accepts only bearer tokens and HTML routes accept only session cookies. No CSRF on the API; JSON content
   type is enforced.
3. Canonical console origin `http://127.0.0.1:3939`. `localhost` / `[::1]` get a 308 redirect before cookies.
   Host-guard 421 on the console (spec 16 keeps 403 for MCP). Non-loopback `console.listen` is a config error.
4. `Secure` cookie flag defaults off on loopback HTTP (§3.4 rationale), `cookie_secure` config, mandatory once TLS
   exists.
5. The CSRF token is derived from the session secret (`SHA-256("daromadar-csrf-v1" || secret)`), not stored. Origin /
   Sec-Fetch-Site check in addition.
6. The login form uses a double-submit pre-session token.
7. Argon2id default parameters `m=65536 KiB, t=3, p=1` (project choice). Login throttle with exponential lock up to
   15 min.
8. Sensitive-action table (§3.6), one re-auth window `console.reauth_window = "5m"` owned by this spec (spec 14
   refers to it). API reauth tokens live in memory and are bound to the API token. CLI and API-token approval
   decisions never need the password, `--always` / `always_allow_scoped` included (owner decision D8): the local API
   token authorises them, `api.reauth_extra` defaults to `[]` and has no `approval_any` value, and spec 14 records the
   same-user token-reader risk as owner-accepted. In the console, deciding `AlwaysAllowScoped` stays sensitive. Skill
   registration, vendor-terms acknowledgement, audit purge / acknowledge, audit signing-key repin, memory import,
   functional-predicate registration, `sandbox volume mark-trusted` and `vault rekey` are sensitive too.
9. Local API token format `dmd1_<base64url 32 bytes>`, SHA-256 hash stored. Atomic 0600 write. CLI permission checks.
   `serve` never rotates silently.
10. Every id newtype (incl. `SessionId`, `ApiTokenId`, `NotificationId`) comes from `daromadar-types` (spec 13 §12);
    `daromadar-console::wire` defines none. Spec 13 owns the auth column names (`phc`, `expires_at_ms`,
    `display_prefix`); `api_tokens.kind` is `local_cli | device`; no CSRF column, because the token is derived.
11. SSE resume uses existing rows only: the run stream's `transcript` ids are `messages.seq`; the global stream's
    `cursor` ids are the workspace audit chain `seq`, and reconnecting replays the objects changed since that `seq`
    (bounded by `console.sse_resume_max`). State events are id-less idempotent snapshots; ledger and turn rows are
    refreshed by the snapshot sent on every connect. Resume = subscribe first, then PostgreSQL catch-up; the bus is a
    wake-up only. Lag → `resync` + snapshot. No ephemeral deltas in v1; any later one is never resumed.
12. The HTML SSE stream re-renders whole panels (no OOB swaps). It re-sends the last 200 transcript events on every
    connect as the snapshot panel (`transcript_tail`), ignores `Last-Event-ID` for the transcript, and sets its cursor
    to the panel's `snapshot_seq`, so it does not depend on the SSE extension preserving `Last-Event-ID` and never
    appends a row the panel already holds.
13. No first-party JavaScript in v1. htmx config includes `historyCacheSize: 0` and `responseHandling` that swaps
    error fragments. The vendored htmx 2.0.11 and SSE extension are 0BSD, accepted for vendored front-end assets only
    (owner decision D9): listed in `THIRD-PARTY` and checked by `cargo xtask asset-licences`; deny.toml is unchanged.
14. Untrusted content rendered as escaped plain text in `pre.untrusted[hx-disable]`. Artifacts are always served as
    attachments.
15. Every approval decision carries `expected_call_digest`. Mismatch → 409. First decision wins. A repeated identical
    decision is idempotent.
16. §9.3 lists every CLI command of the suite, grouped §9.3.1–§9.3.8 (§9.3.8: hidden internal commands), including those whose semantics specs 05, 06,
    07, 08, 10, 12 and 15 own. Added beyond the original assignment: `answer`, `approvals show|tribunal`,
    `notifications`, `ask --continue`, `vault set --pins-only`, `runs annotate`, `providers terms|hold`,
    `sandbox volume list`, `skills remove`, `memory restore|predicates list`, `config reload`, `approvals deny-all`
    (spec 12's "deny all pending"), `sandbox volume mark-trusted` (sensitive), `backup create --unencrypted`,
    `backup verify --age-identity`, `restore --age-identity`, `init --checkpoint-mirror-dir`, `runs resume`,
    `runs cancel --with-schedules`, `vault unseal --accept-rollback|--accept-missing-checkpoint` (sensitive),
    `audit acknowledge --restore` (spec 08 §8.6, sensitive), `audit pubkey --repin` (spec 08 §7.2, sensitive) and
    `audit purge --physical` (spec 08 §9.2 step 4,
    owner role in the CLI process, then the daemon API), `vault rekey` (spec 04 §4.6, sensitive), `schedule add
    --end-at|--overlap`, `providers self-test --timeout`, `providers login --timeout` and the hidden
    `provider-hook agy-pre-tool-use`. The
    `memory` rows use spec 15 §11.5's forms
    (`review list|approve|reject|confirm`, `predicates add --cardinality functional|multi --object node|text`).
17. One name per command where specs disagreed: `providers self-test` (not `probe` / `test`), `vault set` (not
    `put`), `grants list|revoke` (spec 07's names, replacing `policy grants|revoke`), `approve --deny <FEEDBACK>` (no
    `deny` command), `db bootstrap-sql` (not `db bootstrap`), `init --db-admin-url` (not `--owner-db-url`).
    `policy check --file` is the offline compile check of spec 07 §9.2. `stats` is spec 08's report family over
    `/api/v1/stats/{report}`; PostgreSQL totals are `stats usage --source pg`; the separate PG `stats` command and
    `/api/v1/analytics/{query}` are gone.
18. Exit-code table (§9.2) is canonical for every command, incl. `policy check` 0/11/7. Added 14 WARNINGS, 75
    TEMPFAIL and 78 CONFIG. `doctor` 0/14/9, `audit verify` 0/9/12, `stats` with ClickHouse down 12, `serve` 78 for
    config / permissions / a failed `RLIMIT_CORE` lowering / `SchemaTooNew` / pending migrations under `check` / a
    failed `auto` migration pass or missing owner credentials (spec 10 §7.3), and 75 for PostgreSQL unreachable or an
    `auto` migration `LockTimeout` (restarted by the units). `audit acknowledge --restore` 0/8/6/9 (spec 08 §8.6). `init` uses 12 for PostgreSQL
    older than 16 (a dependency that cannot serve, not a usage error).
19. `providers login` = terms acknowledgement (typed `I accept`, or `--accept-terms`), then hold (drains in-flight
    turns), the provider profile lock (decision 50), vendor login, release (lock, then hold), refresh, canary self-test.
    Without a daemon the CLI records the acknowledgement with one `ProviderStateStore::save_profile` call (its audit
    event in the same transaction) while holding `daemon.lock`, writing the same three columns as the online path
    (`terms_ack_at_ms`, `terms_digest`, `terms_quote_set_version`).
20. Vault metadata routes return 423 while sealed.
21. TOTP enrolment is verified by the owner typing the current code from their authenticator. The console never
    renders seeds or generated codes, so it needs no QR generation. Enrolment attaches TOTP to an existing
    `web-login` secret as a new version that keeps its pins (spec 04 §8.1 `cas_replace`); it takes no pins and
    answers 200, because there is no TOTP-only kind.
22. `daemon.lock` file lock plus PostgreSQL advisory lock. `<data>/daemon.json` discovery file. SIGHUP (and
    `config reload`) reloads policy and routing. `db.migrate_on_start` defaults to `"check"` (spec 10 owns the key):
    a behind schema makes `serve` exit 78 with "run `daromadar db migrate`"; only the opt-in `"auto"` makes `serve`
    migrate on start as `daromadar_owner`.
23. The console password and the vault passphrase are separate secrets, and `init` refuses equal values (spec 10).
    `init --reset-password` uses the owner DB role plus read access to `<data>/auth-mac.key` as proof (decision 45).
24. The ClickStack UI link reads `telemetry.clickhouse.ui_url` from spec 08's `[telemetry.clickhouse]` table (default
    `http://localhost:8123`, a different cookie host from the console); this spec defines no `[telemetry]` or
    `[clickhouse]` key, and `telemetry.clickstack_url` does not exist. A `127.0.0.1` host draws a config warning and
    doctor check `clickstack.url` reports `warn`.
25. `serve` refuses to start (exit 78) when `<data>`, `<data>/checkpoints`, a secrets directory, `local-api.token`,
    `<data>/auth-mac.key` or any secret file is group- or other-accessible (spec 14 decision 14).
26. Config keys follow spec 10 §9.2: unit strings, no `_ms` suffix (`console.session_idle = "12h"`,
    `console.reauth_window = "5m"`); `console.listen`, not `console.bind`; `db.startup_wait` and
    `daemon.shutdown_grace` are spec 10's keys.
27. `ask_user` question id = the question's `notification_id` (spec 13 §6.5); `answer` resolves
    `answer:<notification_id>`. Notifications and questions from tainted runs render with the untrusted label.
28. Audit events of this spec use spec 08's strings only: the nine §4.10 rows (`console.login_succeeded` …
    `api.token_revoked`; there is no `auth.event`), `auth.mac_invalid`, `provider.terms_acknowledged`,
    `sandbox.volume_marked_trusted`, `vault.rekeyed` and `control.mac_rekeyed` (from `vault rekey`), and the
    acknowledgement form of `audit.head_mismatch` (written by spec 08's `acknowledge`).
29. `daromadar-cli`'s workspace deps are exactly `daromadar-types`, `daromadar-console` (`wire`),
    `daromadar-daemon` and, optional behind feature `scripted-cli` only, `daromadar-providers` (for the
    `daromadar-scripted-cli` binary target, spec 11 decision 7; `scripted-cli` is a `TEST_FEATURES` member, so R8
    keeps the edge off shipped builds). This is the set spec 00 §2 row 32 allows. Default feature `age` forwards
    `daromadar-daemon/age` (tijori-core's optional `age` feature) for backup encryption. The offline commands
    (`audit verify`, `audit pubkey` without `--repin`, `policy check --file`, the offline terms acknowledgement, the owner-role step of
    `audit purge --physical`, and spec 10's setup commands) run through library functions in
    `daromadar_daemon::offline`, so there is no direct CLI edge to
    `daromadar-audit`, `daromadar-policy` or `daromadar-store-pg`.
30. The console's fakes (`FakeServices`, `FakeAuthStore`, `FakeFeed`) live in `daromadar_console::test_util` behind
    feature `test-util`, a `TEST_FEATURES` member (spec 00 §3.4, R8), so no shipped build can enable them.
31. `providers login` runs every vendor login with the profile variable of spec 05 §4.1 (`CLAUDE_CONFIG_DIR`,
    `CODEX_HOME`, `HOME`), taken from the same code as the per-turn spawn; this spec does not restate the paths.
32. CLI directory flags are `--config-dir` and `--data-dir`, which feed spec 00 §11.6's one resolver as its
    `DAROMADAR_CONFIG_DIR` / `DAROMADAR_DATA_DIR` values. There is no `--config <file>` flag and no
    `DAROMADAR_CONFIG` variable: `daromadar.toml` is always `<config>/daromadar.toml`.
33. While the vault is sealed, routes that would write a control-MAC row (`allow_once` / `allow_for_run` /
    `always_allow_scoped` decisions, policy activation, schedule creation, skill registration/update) return
    `423 vault_sealed` (CLI exit 8); policy activation carries spec 07's message "unseal the vault to activate a
    policy". Routes that only reduce authority (a `deny` decision and `deny-all`, which need no MAC per spec 12 §7.3,
    grant revoke, schedule delete, skill remove, cancel) keep working. The console shows grants as not in effect while
    sealed, and `policy explain` labels stored text "unverified" or "built-in (vault sealed)" (spec 07 §9.5).
34. No console page or API route ever returns a stored secret value; `tijori reveal` (spec 04) is the only read-back
    path and is CLI-only.
35. An unacknowledged `audit.head_mismatch` is shown as a blocking banner (Effect tools denied with
    `audit_integrity`, spec 08); acknowledgement is `daromadar audit acknowledge` (sensitive), never a console button.
36. `backup create` refuses without `backup.age_recipient` unless `--unencrypted`; `restore` takes `--age-identity`
    for encrypted backups.
37. Approval cards include the tool's `ApprovalSummary` (spec 16) and the ledger view carries `deny_source` /
    `fail_kind`, so a failed re-check (`reeval_blocked`, `binding_changed`) is distinguishable from an owner
    rejection. The summary is read from `daromadar.approvals.card` (scrubbed, spec 13).
38. Vault rollback acceptance is `vault unseal --accept-rollback [--accept-missing-checkpoint]` and the matching
    `POST /api/v1/vault/unseal` fields (spec 04 `UnsealOptions`, both false by default). It is sensitive (owner
    password, §3.6), refused with the keychain slot (spec 04 §5), not offered in the console, and the only way out of
    a quarantined vault after a legitimate restore (spec 10 §10.3 step 5). `VaultStatus.quarantine` names the reason;
    a plain unseal of a quarantined vault is `409 vault_quarantined`.
39. Wire `PinSpec` has two forms, `{"origin","path_prefix"}` and `{"env"}` (spec 04 §10.1); `vault set --pin` takes
    `<origin|env:NAME>` and at least one pin; `--kind` uses spec 04 §8.1's names. The Claude OAuth token is `bearer`
    pinned `env:CLAUDE_CODE_OAUTH_TOKEN`; the agy API key is `opaque` pinned `env:GEMINI_API_KEY` (spec 05 §14).
40. Ledger and turn-attempt objects carry `version` = spec 13's `change_seq`; clients keep the larger version, and
    the JSON run stream accepts `?rows_after_version=` so a reconnect fetches only changed rows (resolution A15).
41. `runs resume` / `POST /runs/{id}/resume` expose spec 12 `RunService::resume` (error-breaker reset, spec 07
    §12.6); `runs cancel --with-schedules` exposes spec 12 §16 step 5. New conflict kinds `not_resumable`,
    `not_latest_detection` (spec 08 §6.4 acknowledge), `nothing_superseded` (spec 08 §8.6 restore acceptance) and
    `vault_quarantined`, all exit 6; new error code `verify_failed` (409, exit 9) for a refused restore acceptance.
42. The console bus is fed by the daemon from spec 12's `CommitObserver` hints; the runtime never names `BusEvent`.
43. `db rotate-passwords` follows spec 10 §5.5 (`--role owner|app|both`, each role changes its own password, no admin
    URL); `db migrate` exits 6 on `LockTimeout` and applies the engine-schema grants and then `grants.sql` (spec 13
    §3.4 step 6; engines ship no grant routine, resolution A14).
44. `daromadar-cli` depends on `rustls` (ring provider only) and its `main` calls `system::tls::install_ring_provider()`
    before `entry()` (spec 00 §13), because reqwest's `rustls-no-provider` build cannot construct a client without an
    installed provider. With this the §1 dependency list matches spec 00 §2 row 32 (resolution A13).
45. Authentication rows (`console_credentials`, `console_sessions`, `api_tokens`) carry `auth_mac` under `K_auth`
    from `<data>/auth-mac.key` (spec 14 INV-22), a key outside the database and outside the vault, so login still
    works while sealed. A database writer (spec 14 ADV-04a) therefore cannot mint a session or token by SQL alone.
    The bearer token is also compared with the in-memory hash of the current `local-api.token`. `serve` refuses to
    start when `auth-mac.key` is group- or other-accessible (exit 78). `init --reset-password` needs the owner DB role
    and read access to that key. The daemon's `AuthStore` adapter computes and verifies the MACs, so
    `daromadar-console` never holds `K_auth`.
46. The login lock applies only to unauthenticated `POST /login`. Re-authentication has its own counter per session
    or API token: too many failures revoke the session, or lock reauth on that token. Unseal has only spec 04's
    throttle. So a failed-login flood cannot lock the owner out of an existing session, the CLI or unseal.
47. The global stream emits objects named by bus events (`RunChanged`, `ApprovalChanged`, `Notification`,
    `ProviderChanged`, `VaultChanged`) directly as id-less state events, then catches up from the audit chain.
    Changes whose audit event is written later (`sys/after`, e.g. `provider.self_test`) therefore reach clients at
    once. The audit appender publishes `AuditChanged` after every committed append, and `cursor` advances only
    through audit catch-up. `providers self-test` and `providers login` step 6 match the result by
    `last_self_test.self_test_id`, poll `GET /api/v1/providers/{id}` every 5 s as a fallback, and exit 9 when nothing
    is observed before `--timeout`.
48. `vault rekey` / `POST /api/v1/vault/rekey` is the daemon's rekey entry point (sensitive). The daemon always
    passes both host-key labels (`daromadar.control-mac/v1`, `daromadar.audit-checkpoint-sign/v1`) in
    `export_previous`. With `--rotate-host-root` it re-MACs the control rows (spec 07 §9.5) and endorses the new
    checkpoint key (spec 08 §7.2) before returning. The standalone `tijori rekey` is not the path for a daromadar
    vault.
49. `memory forget --ended-at` reaches spec 15's `ForgetMode::Ended` through `ended_at_ms` on
    `MemoryService::forget` and `POST /api/v1/memory/forget`; without it the mode is `Retract`.
50. `providers login` takes the provider profile lock `<data>/run/provider-<id>.lock` (spec 05 §4.4/§14) for the
    whole vendor login, whether or not the daemon is reachable, and exits 6 when the lock is held. It takes the lock
    only after the daemon hold has resolved (in-flight turns drained, which frees their shared or exclusive locks);
    lock first would deadlock against in-flight turns. The daemon hold only stops new routing. The lock is released
    after the login child has been waited for, and then the hold.
51. `restore` always restores into a staging database and staged files, then switches by rename and keeps the
    previous database as `daromadar_pre_restore_<ts>` (spec 10 §10.3), so `--db-admin-url` is required. A
    `SchemaTooNew` backup exits 78 with nothing changed; a failed `pg_restore`, migration or switch exits 1 with the
    installation unchanged or reverted.
52. `audit purge` reports `counts.stale` and tells the owner to scan again when it is non-zero; the scan response
    stays `{table,key,column}` locations only (no ranges or digests).
53. Schedule creation (`CreateSchedule`, console, API and `schedule add`) takes an optional `end_at_ms` (cron only)
    and `overlap` (`skip|queue|allow`, default `schedule.default_overlap`), validated as in spec 16 §5.4.25; the
    API uses `end_at_ms` for spec 16's `end_at`, following §7.1's `*_ms` time convention. `/schedules` and
    `schedule list` show the end time, the overlap mode and the state `finished`.
54. Hidden command `daromadar provider-hook agy-pre-tool-use` (§9.3.8) is agy's `PreToolUse` hook. It is a pure
    stdin-to-stdout decision through `daromadar_providers::agy::hook::decide`, reached through a re-export in
    `daromadar-daemon` so the CLI gains no direct edge to `daromadar-providers`. It always exits 0 and is outside the
    §9.2 table. Bad input yields the deny line. Its agy behaviour is **Probe** P-AG-07 / PA-5.
55. `serve` reconciles before it starts the MCP listener (§10 step 9), so no token of the previous process is ever
    served. On shutdown the turns drain for `daemon.shutdown_grace` before the MCP server and zaamin stop: a lost lease
    would kill turns that still have time, and an MCP server that stopped first would look to the vendor client like a
    failed server (spec 05 §4.6a).
56. PZ-09-1 is `changed` (2026-12-04, tower-http 0.6.11 source, the newest 0.6 release; spec 11 decision 63). The
    sensitive headers of §2.2 are marked with `tower_http::sensitive_headers::SetSensitiveHeadersLayer::new(headers)`
    (request and response; `SetSensitiveRequestHeadersLayer` and `SetSensitiveResponseHeadersLayer` exist for one
    side). The module is compiled only with tower-http's `sensitive-headers` feature, which the workspace line (`trace`,
    `set-header`, `limit`) does not enable. `daromadar-console` adds it in its own manifest, because a member adds the
    features it needs and the workspace list stays a minimal floor (spec 00 §4). The feature has no dependencies, so no
    crate is added.
57. First cut of M2 (2026-12-04; spec 11 decision 64). Owner decisions 8 ("Recommended cut (Recommended)"), 9 ("Follow
    spec 08: unsigned (Recommended)") and 10 ("Accept the bundle (Recommended)"; the bundle's items that touch this
    spec: `ask_user`, `answer` and the answer endpoint at M2; the interim behaviours; Claude enrollment through
    `init`; the CLI and API scope, with `ask --watch`, SSE and `init --rotate-token` at `m7-console` and `approve
    --run` and `--always` refused until `m4-policy`). What this spec records, each until the milestone it names:
    - §7.2, §9.3: `POST /api/v1/runs/{id}/answer`, `…/resume` and `…/cancel`, and the commands `answer`, `runs
      cancel` and `runs resume`, exist from M2. `runs resume` is how the owner resets a tripped error breaker (spec 07
      §12.6), so no run is stranded on `resume:{n}`; it is the owner's decision through the authenticated local API
      (INV-20, INV-22), and no tool can call it (SEC-APR-07).
    - §7.3: `RunDetail` gains `wait` and `notifications`, so `runs show` can print the run's notifications and one
      next step for every wait a run can enter at M2 (spec 12 D-92).
    - §9.2: row 78 gains the release boot refusal of a non-built-in `policy.toml` (`m4-vault-wiring`), the interim
      SIGHUP stop (`m4-policy`, `m6-router`) and the interim configuration errors; row 12 for `audit verify` follows
      spec 08 §8.3, so a missing `keys.jsonl` with no signed checkpoint is not exit 12.
    - §9.3: flags of later milestones exit 2 naming their milestone (`ask --continue`, `--skill`, `--trust`, `--watch`,
      `--exit-on-wait`, a provider other than `claude`; `approve --run`, `--always`; `init --rotate-token`,
      `--checkpoint-mirror-dir` and the other `init` flags of later steps that §9.3 lists; `runs cancel
      --with-schedules`; `audit verify --keys`, `--trust-key`,
      `--mirror-dir`); the API answers an `allow_for_run` or `always_allow_scoped` decision with 422
      `decision_not_offered` (`details.milestone`), the code that the bundle of owner decision 10 of 2026-12-04
      names (decision 60).
    - §9.6: inside `init`, steps 1 and 2 run in their offline form for `claude`; steps 3 to 7 arrive with
      `m6-router` (spec 05 §14.5).
    - §10: step 1 refuses a non-built-in `policy.toml` in a release build and the dev build guard's inputs; step 2's
      message labels `daromadar doctor --fix` as planned until M7 (the refusal is unchanged); step 10 reads `claude
      auth status` before the self-tests; the interim SIGHUP row stops `serve` on a changed valid file instead of
      reloading it. Each is at least as strict as the final rule: a stop admits nothing, and spec 07 §9.5's demand
      that a sealed daemon never runs on a policy looser than the changed file holds.
    - Tests: 46o is split (its `--with-schedules` half at `m4-vault-wiring`); test 54 is new, with
      `init_flags_at_m2` among its cases.
58. Interface fixes found while planning M2 (2026-12-04; spec 11 decision 65; no owner choice). (1) §7.2: `GET
    /api/v1/health` carries `"dev_build": true` in a build with feature `dev-tools` (the field is absent otherwise),
    and `GET /api/v1/meta` carries `dev_build`, because spec 00 §3.4's "development build" notice needs a surface
    before the console banner (`m7-console`) and `doctor` (`m7-ops`, spec 10 §8.1 `build.dev`) exist; spec 11 §3.4's
    scenario A step 1 asserts it there. (2) §1: `offline::audit_verify` returns one `VerifyReport` per chain, as
    `--all` needs. (3) §9.3.7: an unconfigured ClickHouse or mirror is reported `disabled` with no finding (spec 08
    §8.1). Nothing here changes authentication or an exit code.
59. Fixes from a second check of the M2 spec changes (2026-12-04; spec 11 decision 68; no owner choice). (1) §10 step
    2: in a dev build the start-up permission check also covers `<data>/dev/` and `<data>/dev/control-mac.key`, which
    must exist and be exactly 32 bytes. The key confers Allow decisions in a dev build (spec 07 §9.5), so it gets the
    same check as `auth-mac.key`; spec 10 §6 step 6 now creates it. A dev build only gains a refusal (exit 78); a
    release build is unchanged. (2) §9.6 step 2: the offline acknowledgement reads the profile row before its one
    `save_profile` call, so certification and login data survive a re-acknowledgement (spec 05 §14.5).
60. Fixes from a third check of the M2 spec changes (2026-12-04; spec 11 decision 69). (1) §7.1, §7.2, test 54: an
    `allow_for_run` or `always_allow_scoped` decision gets 422 `decision_not_offered` (`details.milestone`), a new
    error code, instead of `validation_failed`. Owner decision 10 of 2026-12-04 ("Accept the bundle (Recommended)")
    accepted the planning item that names this code: "`approve --run` and `--always` refused at M2 with API 422
    `decision_not_offered` and CLI exit 2 naming M4". Decision 57 had departed from it to avoid a new code. A new
    code is an additive change within v1 (§7.1). (2) §9.3 `runs show`: next-step lines for `backoff:` (the run
    retries by itself; its timer stores no deadline) and `unseal:` (`daromadar vault unseal`; until
    `m4-vault-wiring`, where only a release daemon on a database that a dev build also used can reach it, `daromadar
    runs cancel`), so every wait key a run can enter at M2 has a line (spec 12 D-92); test 54 covers both. (3) §9.3
    `init`: the row names the two exits that spec 05 §14.5's interim Claude step adds: 2 off a TTY without
    `--accept-terms claude`, and 6 while `serve` holds `daemon.lock`. No authentication rule changes.
61. Fixes from a fourth check of the M2 spec changes (2026-12-04; spec 11 decision 70; no owner choice). (1) §10 step
    4: until `m4-telemetry` `serve` sets up only the local log layers (the JSON file and stderr), with no OTLP export,
    as spec 08 §11's new "By milestone" paragraph says; before, no M2 crate was given the job. (2) Decision 57 said
    that `approve --run` and `--always` are refused "until M4", while §7.2 and §9.3 name `m4-policy`, the M4
    worktree that builds those decisions; decision 57 now names `m4-policy` too, as does spec 11 decision 64, so test
    54's message check has one milestone to look for. The planning item quoted in decision 60 keeps its words. (3)
    Decision 57's citation of owner decision 10's bundle carries its date. No route, exit code or authentication rule
    changes.
62. `console.listen` accepts only `127.0.0.1` with a port (2026-12-04, found while building M2's API; no owner
    choice). §2.1 had allowed any loopback address (`127.0.0.0/8`, `::1`), while spec 14 INV-15 says the console binds
    `127.0.0.1` only and §2.1's own Host guard redirects every other loopback name to that canonical origin. The
    stricter text of spec 14 wins; test 17 covers `127.0.0.5` and `::1`. This narrows what is accepted and loosens
    nothing.


## Changes from the Gemini draft

- `munshi-harm` / `munshid` / `munshi` CLI → `daromadar-console`, `daromadar serve`, `daromadar` (D2).
- §2 "Pluggable Messaging Channels" (`ChannelAdapter`, Telegram, Slack Socket Mode, Discord, webhooks) deleted (D1).
  Codex's blocker on callback authority and agy's missing sender allowlist are moot
  [consult: codex specs/09 review; consult: agy specs/09 review].
- Added the versioned `/api/v1` JSON + SSE API as the CLI's only interface and the future mobile contract (D1).
- SSE: Gemini's `tokio::sync::broadcast` of HTML partials had no authentication, ids or lag handling. It is now
  authenticated, carries `seq` ids, resumes from PostgreSQL and resnapshots after lag
  [consult: codex specs/09 review; consult: agy specs/09 review].
- Added the htmx config `includeIndicatorStyles:false`, `allowEval:false` so HTMX works under the CSP
  [consult: agy specs/09 review].
- "Live streaming LLM thoughts" removed. Only provider-exposed messages and summaries are shown
  [consult: codex specs/09 review].
- "<1ms server rendering" removed (no latency promises, brief §0).
- The test "SSE … within <10ms" was replaced by ordering, resume and lag tests that do not depend on timing (plan §3 "09 Console").
- The CSRF test is now run against an authenticated session with a bad token, separately from unauthenticated access
  [consult: codex specs/09 review].
- Re-authentication added for permanent grants, vault changes, policy activation and token/password changes
  [consult: codex specs/09 review].
- Web components `<munshi-trace-viewer>` and `<munshi-totp-qr>` removed (no first-party JS). The trace link goes to
  the embedded ClickStack UI [research: clickstack C4].
- `Role::Admin/Operator/Viewer` and "every table has workspace_id and actor_id" removed. Tenancy follows from keys
  and parents in spec 13 [consult: codex specs/09 review].
- Run statuses `Running/SuspendedAwakeable/FailedTerminal` → brief §4 statuses. `awakeable_id` → `approval_id`.
- `munshi approve --mode once|run|scoped|deny` → `--once|--run|--always|--deny "feedback"`.
  `vault set --domain` → `--pin <origin>` (exact origins, brief §9).
- "Swapping the approval card to its signed audit receipt" → the card shows the decision and its audit seq. Signing
  happens on chain checkpoints, not per event (brief §10).
- Quick launcher `@tribunal` removed as a provider. The tribunal is advisory on approval cards (brief §7).
- The HTMX licence claim ("Zero-BSD") and version "v2.0.x" were not carried over as facts. The version (2.0.11) and
  licence (0BSD) were verified upstream and the owner accepted 0BSD for vendored front-end assets only (D9, §4.4).
- Added: `daromadar doctor`, `init`, `serve` lifecycle, exit codes, JSON output, terminal sanitisation, the
  token-file design and reserved device tokens.
- `munshi stats` and the HARM analytics tab (Gemini spec 08 §4 retrospective queries) → `daromadar stats
  usage|cache|loops|approvals|quota|…`, spec 08's reports over `/api/v1/stats/{report}`, shared with `/analytics`.
- The Gemini draft had no vendor-terms step; `providers login` now records the owner's acknowledgement of the
  verbatim quotes as the owner's risk decision (D4) [research: agy Q7a–Q7d; research: claude Q7a, Q7b].

## Open questions

1. Deep-link format of the embedded ClickStack UI for a single trace id (v1 links to the UI root and shows the trace id
   to copy).
