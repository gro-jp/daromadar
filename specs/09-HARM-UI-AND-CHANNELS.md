# 09 — HARM Web Console (`HTMX 2` + `Axum` + `Rust` + `Maud` + `SSE`) & Messaging Channels

Zero Node.js, zero Webpack/Vite, zero React state drift in the control plane. `munshi-harm` compiles HTML views directly into the `munshid` static Rust binary using **Maud** macros, **HTMX 2** (`hx-get`, `hx-post`, `hx-target`, `hx-swap`, `hx-ext="sse"`), semantic CSS variables, and minimal progressive Vanilla JS WebComponents (`<munshi-trace-viewer>`, `<munshi-totp-qr>`).

---

## 1. HARM Routes & Maud Partial Architecture (`crates/munshi-harm`)

Every route checks `HX-Request: true` header: if absent, wraps the Maud partial inside `layout::shell(...)`; if present, returns ONLY the minimal HTML fragment for instant `<1ms` server rendering.

| Route | Method | Responsibility |
|---|---|---|
| `/` | `GET` | Live Command Deck: active runs, pending human approvals badge, 3-provider quota gauges (`claude` / `codex` / `agy`), quick task launcher (`@claude`, `@codex`, `@agy`, `@tribunal`). |
| `/runs` | `GET` / `POST` | List runs with status filters (`Running`, `SuspendedAwakeable`, `Completed`, `FailedTerminal`) and launch new durable workflows. |
| `/runs/{run_id}` | `GET` | Live Run Inspector: step-by-step `zaamin` replay journal, live streaming LLM thoughts, ARIA/screenshot browser preview, token & cache hit bar, and deep-link button (`Open Trace in ClickStack -> trace_id`). |
| `/runs/{run_id}/events` | `GET (SSE)` | `text/event-stream` broadcasting `thought_delta`, `tool_call`, `approval_required`, `step_completed`, and `token_meter` HTML partials via `tokio::sync::broadcast`. |
| `/approvals/{awakeable_id}/resolve` | `POST` | HTMX action resolving `AllowOnce`, `AllowForRun`, `AlwaysAllowScoped`, or `Deny`, atomically swapping the approval card to its signed audit receipt. |
| `/memory` | `GET` / `POST` | Interactive `silsila` + `suraagh` Explorer: live hybrid recall tester, bi-temporal entity timeline (`as_of` datetime picker showing active vs. invalidated historical facts with `[trace_id]` links). |
| `/vault` | `GET` / `POST` | `tijori` Strongbox UI: unseal/seal toggle, create/rotate write-only secrets, configure `allowed_domains` pins, and test TOTP setup (values are write-only; GET never renders secret bytes). |
| `/policies` | `GET` / `POST` | View compiled Cedar rules, token circuit-breaker thresholds, and revoke or promote scoped rules. |
| `/analytics` | `GET` | ClickStack-powered retrospective dashboard: token & cache burn by subscription, wasteful tool-loop leaderboard, and `munshi_audit_chain` integrity status. |

### Vendored Static Assets
Embed `htmx.min.js` (v2.0.x, Zero-BSD license) and `htmx-ext-sse.js` directly via `include_bytes!` with SHA-384 `Subresource Integrity` and strict `Content-Security-Policy: default-src 'self'; script-src 'self'; connect-src 'self'` headers—zero CDN phone-home!

---

## 2. Pluggable Messaging Channels (`crates/munshi-channels`)

All chat integrations implement a single bidirectional trait and work **behind NAT / home-lab firewalls with zero open inbound ports** (using outbound long-polling or WebSocket gateways):

```rust
#[async_trait::async_trait]
pub trait ChannelAdapter: Send + Sync + 'static {
    fn channel_kind(&self) -> &'static str; // "cli" | "web" | "telegram" | "slack_socket" | "discord" | "webhook"
    async fn start(&self, ingress_tx: mpsc::Sender<InboundChannelEvent>, shutdown: watch::Receiver<bool>) -> Result<(), ChannelError>;
    async fn send_message(&self, target: &ChannelTarget, msg: OutboundMessage) -> Result<MessageRef, ChannelError>;
    async fn send_approval_card(&self, target: &ChannelTarget, card: ApprovalCard) -> Result<MessageRef, ChannelError>;
}
```

### Day-1 Adapters
1. **`munshi` CLI (`crates/munshi-cli`):**
   - `munshi ask "check latest invoice in portal and draft summary"`
   - `munshi runs list` / `munshi runs watch <run_id>`
   - `munshi approve <awakeable_id> --mode once|run|scoped|deny`
   - `munshi vault unseal` / `munshi vault set vault://github/token --domain api.github.com`
   - `munshi audit verify` / `munshi stats`
2. **Telegram Bot Adapter:** Outbound long-polling (`getUpdates`) + inline keyboard buttons (`Allow Once`, `Allow Run`, `Deny`) mapped to HMAC-verified callback data resolving `zaamin` awakeables from mobile.
3. **Slack Socket Mode Adapter:** Outbound WebSocket connection using App-Level Token (`xapp-...`, stored in `tijori`!) rendering Block Kit approval cards with zero public webhook exposure.
4. **Discord Gateway Adapter:** Outbound WebSocket gateway + Interaction Button components for run triggers and approvals.
5. **Authenticated Inbound/Outbound Webhook Adapter:** HMAC-SHA256 verified JSON ingress (`POST /webhooks/{hook_id}`) automatically tagged `tainted_untrusted_input = true`.

---

## 3. Single-Owner Bootstrap + Multi-Tenant Schema Readiness

- On first boot (`munshi init`), creates default `workspace_id` (`019...` UUIDv7) and owner `actor_id` secured by `Argon2id` password + HttpOnly `SameSite=Strict` session cookie (with CSRF token header bound to HTMX `hx-headers`).
- Every table across `zaamin`, `suraagh`, `silsila`, `tijori`, `munshi-policy`, and ClickStack requires `workspace_id` and `actor_id` from Day 1 so adding household or team members (`Role::Admin`, `Role::Operator`, `Role::Viewer`) requires zero schema migrations.

---

## 4. HARM & Channel Unit Tests (95%+ Coverage)

- Use `tower::ServiceExt::oneshot` against the Axum `Router` (wired to in-memory `MemJournal`, `ExactBruteForceStore`, `SilsilaEngine<MemGraphStore>`, and `TijoriVault<MemSecretStore>`) to assert:
  - Full-page vs. `HX-Request: true` partial rendering.
  - CSRF rejection on unauthenticated `POST /approvals/{id}/resolve`.
  - SSE stream emitting `approval_required` followed by `step_completed` within `<10ms` when resolved.
  - Zero secret plaintext bytes appearing anywhere in `/vault` or `/runs/{id}` HTML responses.
