# 06 — OCI Sandbox, Playwright Browser Sidecar & Deterministic Rust Egress Proxy

Untrusted webpages, PDFs, and emails contain indirect prompt injections. `munshi` isolates all code execution and browser rendering inside unprivileged OCI containers (`Docker` or rootless `Podman` via `bollard`, `Apache-2.0`) attached to an **`internal: true` zero-internet network**, forcing 100% of outbound packets through `munshi-egress`.

---

## 1. Two-Zone Network & Container Topology

```text
[Trusted Control Plane: munshid]
   ├── Policy Gate (Cedar) + Tijori Vault + ClickStack OTel
   ├── Bollard OCI Controller
   └── munshi-egress (HTTP/HTTPS Proxy listening ONLY on sandbox bridge)
            ▲
            │ (ONLY route out of internal: true network)
   ┌────────┴────────────────────────────────────────┐
   │  Isolated OCI Subnet (internal: true, no WAN)   │
   │  ┌────────────────────┐  ┌────────────────────┐ │
   │  │ munshi-workspace   │  │ munshi-browser     │ │
   │  │ cap-drop=ALL       │  │ Playwright Apache2 │ │
   │  │ non-root uid 10001 │  │ ARIA + .zip Traces │ │
   │  └────────────────────┘  └────────────────────┘ │
   └─────────────────────────────────────────────────┘
```

### Container Hardening Spec (`bollard` CreateContainerOptions)
- `cap_drop = ["ALL"]`
- `security_opt = ["no-new-privileges:true"]`
- `readonly_rootfs = true` (with tmpfs `/tmp` `nosuid,nodev,noexec` and bounded `/workspace` volume)
- `pids_limit = 256`, `memory = 2_147_483_648` (configurable), CPU quota enforced
- Environment sets `HTTP_PROXY=http://munshi-egress:3128`, `HTTPS_PROXY=http://munshi-egress:3128`, `NO_PROXY=""`

---

## 2. Deterministic Egress Firewall & SSRF Blocker (`munshi-sandbox::egress`)

Every outbound request from `munshi-workspace`, `munshi-browser`, or `http_fetch` resolves DNS **inside `munshi-egress` on the control plane** (defeating DNS-rebinding attacks!) and checks EVERY resolved `IpAddr` BEFORE `TcpStream::connect`:

### Hard-Blocked IP Ranges (Non-Overridable by LLM)
- IPv4 Loopback (`127.0.0.0/8`), RFC1918 Private (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`), Link-Local & Cloud Metadata (`169.254.0.0/16` — blocks AWS/GCP/Cloud metadata `169.254.169.254`), CGNAT (`100.64.0.0/10`), Multicast/Broadcast.
- IPv6 Loopback (`::1`), Unique Local (`fc00::/7`), Link-Local (`fe80::/10`), IPv4-mapped IPv6 (`::ffff:0:0/96` re-checked against IPv4 rules!).
-*(Operators may explicitly allowlist a specific internal service CIDR in `munshi.toml`, evaluated by Cedar policy, default empty.)*

Every allowed or denied connection emits an `munshi.egress` span to ClickStack recording `run_id`, `trace_id`, `dest_host`, `resolved_ip`, `method`, `policy_verdict`, `bytes_tx`, `bytes_rx`, and `duration_ms`.

---

## 3. Playwright Sidecar & Token-Efficient ARIA Snapshots

`munshi-browser` runs an Apache-2.0 Playwright worker script (~250 lines inside `containers/playwright-worker/`) communicating with `munshid` over a dedicated internal control channel:

1. **ARIA Accessibility-Tree Snapshots (`browser_snapshot_aria`):**
   - Calls Playwright's `locator('body').ariaSnapshot()` and annotates interactive elements with deterministic ref IDs (`[ref=e14] button "Sign in"`).
   - Cuts LLM token burn by **75–90%** vs. raw DOM HTML while stripping hidden CSS `display:none` prompt-injection traps (`munshid` wraps returned page content in `<untrusted_web_data url="...">...</untrusted_web_data>` tags).
2. **LLM-Blind `browser_fill_secret` + TOTP:**
   - When the agent invokes `browser_fill_secret(ref_id: "e12", vault_handle: "vault://github/login", field: "password_or_totp")`, `munshid` inspects `page.url()` directly from the Playwright session (cannot be spoofed by the LLM!), calls `tijori.use_for_domain(..., current_page_url, ...)`, fills the DOM element over the internal Playwright channel with `recordHar/trace` masking enabled, and never echoes the value.
3. **Visual Audit Traces (`.zip`):**
   - Every browser run records a Playwright `.zip` trace (`screenshots: true, snapshots: true`).
   - On step completion, `munshid` parses action timings/metadata into ClickStack (`playwright_traces` table) and exposes trace artifacts in the HARM console keyed by `trace_id`.

---

## 4. `SandboxDriver` Trait & Unit Tests (95%+ Coverage)

```rust
#[async_trait::async_trait]
pub trait SandboxDriver: Send + Sync + 'static {
    async fn exec_command(&self, ctx: &SandboxExecReq) -> Result<CommandOutput, SandboxError>;
    async fn browser_action(&self, ctx: &BrowserActionReq) -> Result<BrowserActionResp, SandboxError>;
}
```
- **Unit Tests (`cargo test --lib`):**
  1. Exhaustive CIDR/DNS-rebinding unit tests verifying `127.0.0.1`, `169.254.169.254`, `10.0.0.1`, `192.168.1.1`, `::1`, `fe80::1`, and `::ffff:169.254.169.254` are deterministically blocked with `EgressError::ForbiddenPrivateIp`.
  2. `MockSandboxDriver` testing command timeout termination, stdout truncation caps, `tijori` output scrubbing on leaked environment strings, and `browser_fill_secret` rejecting URL redirects from `login.github.com` to `evil.example.com`.
