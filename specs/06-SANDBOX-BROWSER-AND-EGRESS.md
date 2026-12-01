# 06 — Sandbox, Browser and Egress

This spec defines how daromadar runs model-directed code and a web browser away from the host, and how every byte those
sandboxes send to a network is checked. It covers three crates — `daromadar-sandbox` (container lifecycle, the
`SandboxDriver` trait and its OCI, Seatbelt and mock implementations, the Playwright MCP bridge), `daromadar-egress`
(the forward proxy, the address policy and the daemon-side `HttpClient` behind the `http_request` tool) and
`daromadar-relay` (a fixed-destination TCP forwarder) — plus the three container images. The design goal is that a
sandbox has exactly one way out, the daemon's proxy, and that the proxy decides per connection with the run's policy
and taint.

## 1. Scope and position in the crate DAG

| crate | kind | depends on (daromadar / engines) | main I/O crates | depended on by |
|---|---|---|---|---|
| `daromadar-egress` | app | `daromadar-types`, `tijori-core` (`Vault::use_secret` with `HttpHeaderSink` / `BasicAuthSink` in `VaultHeaderProvider`, §7.3) | `tokio` (net), `tokio-util` (`sync::CancellationToken` for holder leases, §6.1), `hyper`, `hyper-util`, `reqwest` (`rustls-no-provider` + ring), `url` | `daromadar-sandbox`, `daromadar-tools`, `daromadar-runtime` (implements `ConnectAuthorizer`), `daromadar-daemon` |
| `daromadar-sandbox` | app | `daromadar-types`, `daromadar-egress` (registry types), `tijori-core` (`Scrubber`, scoped scrub patterns, `BrowserFillTarget`) | `bollard`, `tokio` (process on macOS for Seatbelt; `sync`, `time` for the in-process locks), `tokio-util` (`CancellationToken`, §12.1) | `daromadar-tools`, `daromadar-daemon` |
| `daromadar-relay` | binary | none | `std` only (no tokio, no crates) | built into the relay image |

Rules:
- `daromadar-egress` never depends on `daromadar-policy` or `daromadar-runtime`. Policy and taint reach the proxy and
  the `HttpClient` through the `ConnectAuthorizer` trait (§6.6), implemented in `daromadar-runtime` (module
  `egress_auth`, which spec 12 adds to its crate layout) and wired in `daromadar-daemon`. `daromadar-runtime` therefore
  declares `daromadar-egress` (spec 00 and spec 12 §1 list the edge).
- `daromadar-runtime` does NOT declare `daromadar-sandbox`: the runtime declares `daromadar-egress` and
  `daromadar-memory`; `tijori-core` and `daromadar-sandbox` are reached only through `daromadar-tools` (spec 00 R6;
  brief §2: only `daromadar-tools` declares egress, sandbox, memory and tijori-core together). The runtime names no
  sandbox type (spec 12 §17.3, resolution A8). Lifecycle hooks: the runtime calls its own `RunLifecycle` port
  (spec 12 §17.3), which `daromadar-daemon` implements by calling `SandboxManager`'s `SandboxLifecycle` methods
  (§12.1); the runtime neither calls nor imports `SandboxLifecycle`, through a `daromadar-tools` re-export or
  otherwise. Volume trust: `SandboxTrustStore` (§12.2) is called only by `SandboxManager` and is implemented by
  `daromadar-daemon` over spec 13's `ControlStore` (`VolumeTrustStore`, `RunStore`), so the runtime neither calls nor
  implements it. The runtime's own volume-taint writes go through spec 13 directly: `transition_call(…, Executing {
  volume_taint })` for tainted writes/execs (§12.2) and `record_workspace_connection` from `before_first_byte`
  (§6.6). `SandboxLocks` is not a port: it is an in-process struct inside `daromadar-sandbox` (§12.1) that the
  runtime never sees.
- `daromadar-providers` does not depend on `daromadar-egress` (spec 05 uses an injected `ModelHttpClient`); the daemon
  adapts that trait to `HttpClient` with `EgressPurpose::Provider` (§7.1).
- The sandbox and the egress crate never hold vault plaintext outside a tijori sink closure, except the outgoing header
  value between the closure and the socket write (§7.3, §14.5).
- Fast-tier tests of both crates use in-memory streams (`tokio::io::duplex`), scripted resolvers and the
  `MockSandboxDriver`. No sockets, no Docker, no DNS (brief §11).
- Repository layout: `containers/workspace/Dockerfile`, `containers/browser/Dockerfile`,
  `containers/browser/seccomp.json`, `containers/relay/Dockerfile`, `crates/daromadar-{sandbox,egress,relay}/`.

Out of this spec: tool schemas and MCP annotations (spec 16), Cedar schema and presets (spec 07), DDL of
`daromadar.*` (spec 13), ClickHouse `egress_events` DDL and every audit `event_type` string (spec 08), install routes
for Colima/Docker/Podman (spec 10), the run/turn workflow that calls the sandbox lifecycle hooks (spec 12), vault
internals and the scrubber API (spec 04), the `http_request` and `browser_fill_secret` argument schemas and the
untrusted wrapper format (spec 16).

## 2. Security requirements (local numbering; spec 14 maps them to INV-…)

| id | requirement |
|---|---|
| SBX-1 | A sandbox container has no default route and no DNS for external names. Its only reachable peer is its own relay. |
| SBX-2 | A relay forwards to one fixed `ip:port` (the daemon proxy) and nowhere else. |
| SBX-3 | The proxy authenticates every connection to one registered sandbox and to the run currently holding it; unknown → 407, no holder → 403; and closes every open connection when the holder that authenticated it is cleared or replaced. |
| SBX-4 | The proxy resolves names itself, validates every resolved address, and dials only a validated address. No second resolution. |
| SBX-5 | Loopback, link-local/metadata and the daemon's own networks are unreachable from sandboxes, even through the operator allowlist. |
| SBX-6 | Workspace and browser containers never share a network. |
| SBX-7 | No container gets the runtime socket, host bind mounts, published ports, `ipc: host`, added capabilities or privileged mode. |
| SBX-8 | The Chromium sandbox is on and verified at session start; failure is fatal for the session. |
| SBX-9 | The model never reaches `browser_evaluate`, `browser_run_code_unsafe`, file upload, tracing, video or network-inspection tools. |
| SBX-10 | Vault plaintext reaches the browser only inside `browser_fill_secret`, after origin checks, and never appears in a tool result, log, trace, span or audit row. Traces, HAR and video are never enabled in v1. |
| SBX-11 | Sandbox environment variables never contain a vault secret (checked by the scrubber before container create/exec). |
| SBX-12 | Per-container proxy and relay tokens are registered with the scrubber for the container's lifetime, so a model that prints its environment sees `[REDACTED:ephemeral:proxy:<sandbox_id>]`, never the token (INV-02). |
| SBX-13 | Taint cannot be laundered through a persistent project volume: a volume written by a tainted run, or used by a workspace container that received network bytes, carries a durable taint record, and any later run that mounts it is tainted with `FILE_FROM_NETWORK` before its first workspace tool call (spec 14 INV-10). |
| SBX-14 | The `http_request` tool never follows redirects; only daemon purposes with fixed origin sets may (§7.4). |

## 3. Network topology per platform

### 3.1 Common elements

- One **internal network per sandbox container**: `dmr-net-<sandbox_id>` (`internal: true`, IPv6 off). A workspace
  container (one per run) and a browser container (one per profile) therefore never share a network (SBX-6). Docker's
  ICC question between workspace and browser does not arise [research: sandbox Q1e].
- One **relay container per sandbox network**: `dmr-relay-<sandbox_id>`, attached to that sandbox network (alias
  `egress`) and to the shared **uplink network** `dmr-uplink`. Sandboxes reach the proxy as `egress:3128`; the
  embedded DNS still resolves container names and aliases on internal networks [research: sandbox Q1c].
- **Embedded DNS does not resolve external names on internal-only networks, by design**: Docker since 25.0.5 does not
  forward them (CVE-2024-29018) and Podman/aardvark-dns answers `NXDOMAIN` [research: sandbox Q1c]. Every tool must use
  the proxy by hostname; tools that resolve first or ignore proxy settings fail closed. Docker Engine ≥ 25.0.5 is
  required (checked in §4).
- **No published ports.** The daemon controls containers only through the runtime API (create, attach, exec) over the
  runtime socket [research: sandbox Q1f, Q2a].
- The daemon proxy listens only on the address in §3.5, never on `0.0.0.0`/`::` (brief §3).
- On Linux an internal network still lets containers reach host services on its gateway IP, including services bound to
  `0.0.0.0` [research: sandbox Q1b]. Sandbox networks are therefore created with gateway mode `isolated`
  (`com.docker.network.bridge.gateway_mode_ipv4=isolated`, `…_ipv6=isolated`), which "can only be used when the network
  is also created with … `--internal`" and assigns no address to the bridge [research: sandbox Q1b]. The minimum engine
  version for `isolated` is not documented → **Probe:** P-SBX-01.

### 3.2 Linux, Docker Engine (rootful or rootless dockerd)

```
 host (Linux)                                                      internet
 ┌───────────────────────────────────────────────┐                    ▲
 │ daromadar serve                                │                    │ dials validated IPs
 │   egress proxy  listen <uplink-gw-ip>:3128 ────┼────────────────────┘
 │   console 127.0.0.1:3939, MCP 127.0.0.1:<eph>  │
 │        ▲  docker.sock (bollard: create/attach/exec only)
 └────────┼──────────────────────────────────────┘
          │ TCP to gateway IP (uplink is internal, gateway NOT isolated)
 ┌────────┴──────────── dmr-uplink (internal:true, enable_icc=false) ─────────────────┐
 │   dmr-relay-<A>  ──target <uplink-gw-ip>:3128        dmr-relay-<B>                 │
 └───────┬─────────────────────────────────────────────────┬───────────────────────────┘
 ┌───────┴──── dmr-net-<A> (internal, gw isolated) ┐ ┌──────┴── dmr-net-<B> (internal, gw isolated) ┐
 │  alias egress:3128 → relay A                     │ │  alias egress:3128 → relay B                 │
 │  dmr-ws-<A>  workspace (run R1)                  │ │  dmr-br-<B>  browser (profile "default")     │
 └──────────────────────────────────────────────────┘ └──────────────────────────────────────────────┘
```

- The uplink is itself `internal: true` (no default route) with the normal gateway, so relays can reach only the
  gateway IP, where the proxy listens [research: sandbox Q1b]. Relays have no internet route on Linux.
- Gateway IP: read from `NetworkInspect.IPAM.Config[0].Gateway` after the uplink is created; the proxy binds there.
- If the engine rejects gateway mode `isolated`, the daemon refuses to create sandbox networks unless
  `sandbox.allow_reachable_gateway = true`; then `daromadar doctor` prints the host firewall rule the operator must add
  (INPUT on the bridge interface: drop all) [research: sandbox Q1b]. Default: refuse.

### 3.3 Linux, rootless Podman

```
 host (Linux, user session)
 ┌─────────────────────────────────────────────┐
 │ daromadar serve                             │
 │   egress proxy listen 127.0.0.1:3128 (Probe P-SBX-05)
 │        ▲  $XDG_RUNTIME_DIR/podman/podman.sock (Docker-compatible API)
 └────────┼────────────────────────────────────┘
          │ pasta host mapping 169.254.1.2 → host [research: sandbox Q1d]
 ┌────────┴───── rootless netns ──────────────────────────────────────────┐
 │ dmr-uplink (normal bridge; NOT internal: must reach the pasta mapping)  │
 │   dmr-relay-<A> target 169.254.1.2:3128                                 │
 │ dmr-net-<A> (--internal: no default route, IP forwarding off)           │
 │   dmr-ws-<A>                                                            │
 └─────────────────────────────────────────────────────────────────────────┘
```

- Podman `--internal`: "IP forwarding is disabled on the bridge interface" and "No default route will be added"
  [research: sandbox Q1a]. Gateway mode `isolated` is a Docker option; on rootless Podman the bridge lives in the
  rootless network namespace, so whether a sandbox can reach host addresses through it is **Probe:** P-SBX-05.
- Podman maps `host.containers.internal` via host-gateway and, with pasta, `--map-guest-addr 169.254.1.2` by default
  [research: sandbox Q1d]. Whether a connection to 169.254.1.2 arrives at a proxy bound to host `127.0.0.1` is
  **Probe:** P-SBX-05; `egress.bind` is configurable for this platform. If the probe fails the sandbox subsystem
  stays disabled and `doctor` reports why.
- The uplink has a NAT route on this platform: relays could reach the internet if compromised (accepted residual
  risk, §5, recorded in spec 14).

### 3.4 macOS (Intel and Apple silicon), Colima

```
 macOS host                                                         internet
 ┌──────────────────────────────────────────────┐                    ▲
 │ daromadar serve                               │                    │
 │   egress proxy listen 127.0.0.1:3128 ─────────┼────────────────────┘
 │   (Seatbelt listener 127.0.0.1:3129, only if sandbox.driver=seatbelt)
 │        ▲ ~/.colima/default/docker.sock        │
 └────────┼──────────────────────────────────────┘
          │ Lima user-mode network: 192.168.5.2 = host.lima.internal = host loopback
 ┌────────┴─────────────── Colima Linux VM (Docker Engine) ──────────────────────┐
 │ dmr-uplink (normal NAT bridge, enable_icc=false)                               │
 │   dmr-relay-<A> target 192.168.5.2:3128                                         │
 │ dmr-net-<A> (internal, gw isolated)       dmr-net-<B> (internal, gw isolated)   │
 │   dmr-ws-<A>                                dmr-br-<B>                          │
 └─────────────────────────────────────────────────────────────────────────────────┘
```

- Lima's user-mode network exposes the host as `192.168.5.2` / `host.lima.internal`, and reachability "includes services
  that listen only on the host's `127.0.0.1`" [research: sandbox Q1d]. This is brief §12's probe: **Probe:** P-SBX-03.
- The bridge gateway of every network lives inside the VM, not on the macOS host [research: sandbox Q1e], so a relay on
  a NAT bridge is required. Whether an internal-only container can reach 192.168.5.2 is unverified and must fail:
  **Probe:** P-SBX-04.
- The relay is given the IP literal `192.168.5.2:3128` (no DNS inside the relay); `sandbox.relay_target` overrides it.
- Colima is the supported runtime on Intel macOS: MIT licence, Intel and Apple silicon support, macOS 13+, socket at
  `$HOME/.colima/default/docker.sock` [research: sandbox Q7a]. Podman 6 dropped Intel Macs and Apple `container` needs
  Apple silicon [research: sandbox Q7b, Q7e].
- The uplink has a NAT route inside the VM: a compromised relay could reach the internet (accepted residual risk, §5,
  recorded in spec 14).

### 3.5 Platform table

| platform (`Platform`) | proxy listen (`egress.bind = "auto"`, `egress.port = 3128`) | relay target | sandbox network options | uplink options | probes |
|---|---|---|---|---|---|
| `LinuxDocker` | uplink gateway IP `:3128` | `<uplink-gw-ip>:3128` | `internal`, gw v4/v6 `isolated`, `enable_ipv6=false` | `internal`, normal gateway, `enable_icc=false` | P-SBX-01, -02 |
| `LinuxPodmanRootless` | `127.0.0.1:3128` | `169.254.1.2:3128` | `--internal`, `ipv6=false` | normal bridge | P-SBX-02, -05 |
| `MacColima` | `127.0.0.1:3128` | `192.168.5.2:3128` | `internal`, gw v4/v6 `isolated`, `enable_ipv6=false` | normal NAT bridge, `enable_icc=false` | P-SBX-03, -04 |
| `ByoDocker` | explicit `egress.bind` (no `"auto"`) | explicit `sandbox.relay_target` (no `"auto"`) | as `MacColima` | normal NAT bridge, `enable_icc=false` | P-SBX-21 |

`egress.bind` is `"auto"` (the address in this table) or an explicit IP address; the port is always `egress.port`
(default 3128), and the relay target port follows it unless `sandbox.relay_target` names both. `0.0.0.0` and `::` are
rejected at config load (brief §3). These are spec 10 §9.2's key names.

Bring-your-own runtimes (`ByoDocker`): a Docker Desktop or OrbStack engine (recognised from `GET /info`, or forced
with `sandbox.platform = "byo-docker"`) is accepted only with an explicit `sandbox.relay_target` and an explicit
`egress.bind` (there is no verified default host mapping), and only while the preflight isolation self-test (§4:
relay round trip passes, direct egress blocked, host services unreachable; spec 10 doctor check `container.relay`)
passes. A failed
self-test refuses the sandbox subsystem; `daromadar doctor` reports the failing path. Their host mappings are
unverified [research: sandbox Q1d, Q7c, Q7d, open questions], which is why the self-test, not the platform name,
decides. Unsupported in v1 (refused at preflight): Rancher Desktop, Lima without Colima, Podman machine on macOS,
Apple `container`.

## 4. Runtime socket and preflight (`daromadar-sandbox::oci::preflight`)

Socket discovery is spec 10 §3.5 (`daromadar-daemon::runtime::discover_socket`, first hit wins: `sandbox.runtime_socket`,
`DOCKER_HOST` with `unix://` only, the active docker context, `$HOME/.colima/default/docker.sock`,
`/var/run/docker.sock`, `$XDG_RUNTIME_DIR/podman/podman.sock` [research: sandbox recommendations, Q2b, Q7a]). The
daemon passes the resulting `RuntimeSocket` to the OCI driver; this crate does no discovery of its own. `tcp://` is
refused because bollard is built without TLS. The docker-context metadata layout is **Probe:** P-SBX-15.

```rust
pub enum Platform { LinuxDocker, LinuxPodmanRootless, MacColima, ByoDocker }

pub struct PlatformReport {
    pub platform: Platform,
    pub socket: String,                 // unix path actually used
    pub engine: EngineKind,             // Docker | Podman
    pub engine_version: String,         // from GET /version
    pub api_version: String,
    pub rootless: bool,                 // GET /info SecurityOptions contains "name=rootless" (Probe P-SBX-20)
    pub kernel: String,
    pub gateway_isolated_supported: bool,
    pub proxy_listen: std::net::SocketAddr,
    pub relay_target: std::net::SocketAddr,
}
```

Classification: `sandbox.platform = "byo-docker"`, or a Docker Desktop / OrbStack engine recognised from `GET /info`
`OperatingSystem` (**Probe:** P-SBX-21) → `ByoDocker`, which then requires explicit `relay_target` and `egress.bind`
(missing → `UnsupportedPlatform` naming both keys; a Podman engine is never `ByoDocker`); host OS `macos` + socket
under `~/.colima/` → `MacColima`; host OS `linux` + Docker → `LinuxDocker`; host OS `linux` + Podman + rootless →
`LinuxPodmanRootless`; anything else (Rancher Desktop, Lima without Colima, Podman machine) →
`SandboxError::UnsupportedPlatform`. Preflight checks (all fail closed; results feed `daromadar doctor` checks
`container.engine` and `container.relay`, spec 10 §8.1):

| check | failure |
|---|---|
| Docker engine version ≥ 25.0.5 [research: sandbox Q1c] | `EngineTooOld` |
| pinned images present with the pinned image ids (§13) | `ImageMissing` / `ImageIdMismatch` |
| uplink network exists or can be created with the §3.5 options | `NetworkOptionUnsupported{option}` |
| proxy listener bound on the §3.5 address | `ProxyBindFailed` |
| relay round trip: start a throwaway relay + sandbox pair; from the sandbox, `GET http://daromadar.invalid/selftest` through `egress:3128` with that sandbox's credentials; the proxy answers this reserved name itself with 204 after authentication, without resolving or dialing | `RelayUnreachable` |
| negative egress test from the throwaway sandbox: direct TCP to `1.1.1.1:443`, to the gateway IP, to `192.168.5.2` (Colima) and a DNS query for an external name all fail | `SandboxNotIsolated{path}` |
| host-services test from the throwaway sandbox: TCP connect to the gateway IP and to the host mapping (the relay target IP) on each host-service port of spec 10 §2: 5432 (PostgreSQL), 8123 (ClickHouse HTTP), 4318 (collector OTLP/HTTP), 13133 (collector health_check), 6333 and 6334 (Qdrant), 6379 (Valkey), 3939 (console), plus the proxy port (`egress.port`); every connect must fail (spec 10 `container.relay` (c)); required on every platform, and the deciding check for `ByoDocker` | `SandboxNotIsolated{path}` (path names the address and port that answered) |

Preflight runs at daemon start (after orphan reaping, §12.5) and on `daromadar sandbox status` (CLI, spec 09).

## 5. `daromadar-relay`

A static binary, `std` only, run as the entrypoint of the relay image (§13.3).

```
daromadar-relay --listen 0.0.0.0:3128 --target <ip>:<port> --allow-peer <cidr> [--max-conns 256]
env: DAROMADAR_RELAY_ID=<uuid>, DAROMADAR_RELAY_TOKEN=<base64url 32 bytes>
```

Behaviour:
1. Parse arguments by hand (no clap). `--target` must be an IP literal with port; no DNS code exists in the binary.
2. Accept TCP on `--listen`. Drop any peer whose address is not inside `--allow-peer` (the sandbox network's subnet,
   read by the daemon from `NetworkInspect` before the relay starts). This keeps other uplink members out.
3. Per accepted connection: connect to `--target` with a 5 s timeout; write the preamble
   `DAROMADAR-RELAY/1 <relay_id> <relay_token>\r\n`; then copy bytes in both directions with one thread per
   direction; on EOF from one side call `shutdown(Write)` on the other; close both when both directions end.
4. At most `--max-conns` concurrent connections; excess connections are closed immediately.
5. Logs one line per connection to stderr (peer, bytes each way, duration). Never logs payload bytes.
6. Exit codes: 2 bad arguments, 1 listener failure. No other modes, no shell, no config file.

Accepted residual risk (resolution B9; recorded in spec 14): on Colima, rootless Podman and `ByoDocker` the uplink has
a NAT route, so a compromised relay process could reach the internet. Mitigation: the relay parses nothing from the sandbox (it forwards opaque bytes), runs `FROM scratch` as
uid 65532 with a read-only rootfs and no capabilities (§9.1), and accepts only peers from its own sandbox subnet.

## 6. Egress proxy (`daromadar-egress::proxy`)

### 6.1 Listeners and identity

| listener (`ListenerKind`) | address | preamble | `Proxy-Authorization` |
|---|---|---|---|
| `Relay` | §3.5 `egress.bind`:`egress.port` | required (relay id + token) | required for workspace sandboxes; for browser sandboxes per `egress.browser_identity` |
| `Seatbelt` | `127.0.0.1:<egress.seatbelt_port>` (default 3129), only when `sandbox.driver = "seatbelt"` | none | required |

- Credentials: each sandbox container gets `sandbox_id` (UUIDv7 via `IdGen`) and a 32-byte token from `Entropy`,
  base64url. Each relay gets its own id and token. The proxy stores only SHA-256 of tokens and compares in constant time.
  Tokens live in memory only and change whenever a container is recreated. Because the workspace token sits in the
  container's environment (§9.1), where `workspace_exec env` or `cat /proc/self/environ` can print it, every token is
  registered with the vault scrubber for the container's lifetime (§12.4, SBX-12).
- `Proxy-Authorization: Basic base64(<sandbox_id>:<token>)`. Workspace containers get it through `HTTP_PROXY` userinfo
  (§9.1). The browser credential never goes on a command line (spec 14 INV-19): it arrives on the container's stdin at
  launch and is written to a 0600 file on a tmpfs mount, and `--proxy-server` carries only `egress:3128` (§14.1).
  Whether the pinned `@playwright/mcp` accepts proxy credentials through an option separate from `--proxy-server`
  is **Probe:** P-SBX-06. `egress.browser_identity = "basic+relay"` (default) requires both; `"relay"` accepts relay
  identity alone for browser sandboxes (each browser network holds exactly one container, so the relay identifies it)
  and is the mode used when P-SBX-06 finds no separate credential option.
- Relay preamble: read at most 256 bytes until `\n` within 2 s; malformed, unknown relay or wrong token → close without
  reply. The relay's registered sandbox must equal the sandbox named in `Proxy-Authorization` when both are present,
  otherwise 403 `identity_mismatch`.
- Holder: the `SandboxRegistry` records which operation (§12.1) currently holds each sandbox. No holder → 403
  `no_active_run`. Clearing or replacing a holder revokes its lease: every connection authenticated under that lease
  is closed at once, so no connection outlives the operation that opened it (this also stops browser background
  traffic between turns, including tunnels opened during the previous turn).

```rust
pub struct SandboxRegistry { /* RwLock<HashMap<SandboxId, Entry>>, RwLock<HashMap<RelayId, RelayEntry>> */ }

pub struct SandboxIdentity {
    pub sandbox_id: SandboxId, pub kind: SandboxKind, pub workspace_id: WorkspaceId,
    pub project_volume: Option<String>,   // `dmr-proj-…` name when a workspace container mounts a project volume (§12.2)
}
pub enum SandboxKind { Workspace, Browser }
/// One turn attempt (brief §4b), or one post-turn `exec:{id}` execution of an approved intent (brief §6.2).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct RunHolder { pub run_id: RunId, pub op: HolderOp }
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum HolderOp {
    Turn { turn_id: TurnId, attempt: u32 },
    Exec { call_id: CallId },
}
impl RunHolder { pub fn turn_id(&self) -> Option<TurnId>; }   // Some for HolderOp::Turn, None for Exec

impl SandboxRegistry {
    pub fn register_sandbox(&self, id: SandboxIdentity, token_sha256: [u8; 32]);
    pub fn register_relay(&self, relay_id: RelayId, token_sha256: [u8; 32], serves: SandboxId);
    pub fn unregister_sandbox(&self, id: &SandboxId);           // also drops its relay entry (and revokes its lease)
    /// A value different from the current one first cancels the current lease token (closing every connection
    /// authenticated under it), then installs the new holder with `generation + 1` and a fresh token.
    pub fn set_holder(&self, id: &SandboxId, holder: Option<RunHolder>);
    pub fn authenticate(&self, listener: ListenerKind, preamble: Option<&RelayPreamble>,
                        basic: Option<&BasicCredentials>) -> Result<Authenticated, AuthError>;
}
pub struct Authenticated { pub identity: SandboxIdentity, pub holder: RunHolder, pub lease: HolderLease }
/// Each registry holder entry carries a monotonically increasing `generation: u64` and a
/// `tokio_util::sync::CancellationToken`; `authenticate` hands out a clone of both.
pub struct HolderLease { pub generation: u64, pub revoked: tokio_util::sync::CancellationToken }
pub enum AuthError { MissingCredentials, BadCredentials, UnknownRelay, IdentityMismatch, NoActiveRun }
```

Every connection task selects on `lease.revoked.cancelled()` for its whole life (tunnel copy loop and absolute-form
upstream request/response alike), so revocation does not wait for idle timeout, lifetime or EOF.

`SandboxId` and `RelayId` are UUID newtypes. Decision: `SandboxId` is added to `daromadar-types` (it appears in
egress events and the call ledger's resource binding); `RelayId` stays private to `daromadar-egress`.

### 6.2 Request handling

The listener speaks HTTP/1.1 only (hyper server, `max_buf_size` = `egress.max_header_size`, default `"64KiB"`). Two
request forms are accepted; everything else gets 400.

| form | accepted when | upstream |
|---|---|---|
| `CONNECT host:port` (authority-form) | port in `egress.allowed_ports` | raw TCP tunnel to a validated address; the proxy never terminates TLS |
| absolute-form `GET http://host[:port]/path` (any method) | scheme `http`, port in `egress.allowed_ports` | one fresh TCP connection to a validated address per request, `Connection: close`, request re-serialised by hyper client conn |

Absolute-form rules: `https://` absolute-form → 400 (clients must CONNECT); `Host` header, if present, must equal the
URI authority (case-insensitive, default port elided) else 400; hop-by-hop headers (`Connection`, `Keep-Alive`,
`Proxy-Connection`, `Proxy-Authorization`, `TE`, `Trailer`, `Upgrade`) are removed before forwarding; a request with
`Upgrade` → 403 `upgrade_not_supported`; a request carrying both `Content-Length` and `Transfer-Encoding` → 400. Each
request on a kept-alive client connection is authorised separately (method and path are visible here, unlike CONNECT
[consult: codex Part 1 specs/06]).

CONNECT state machine (per connection):

| state | event | next | action |
|---|---|---|---|
| `Accepted` | preamble ok / not required | `Parsing` | |
| `Accepted` | preamble bad or timeout | `Closed` | close silently, event `auth_failed` |
| `Parsing` | request line + headers | `Authenticating` | |
| `Authenticating` | `AuthError` | `Closed` | 407 (`Missing/BadCredentials`, header `Proxy-Authenticate: Basic realm="daromadar"`) or 403 (others) |
| `Authenticating` | ok | `Resolving` | normalise host (§6.3), check port |
| `Resolving` | resolver error | `Closed` | 502 `dns_failure` |
| `Resolving` | addresses | `Classifying` | one resolver call, result kept |
| `Classifying` | any address blocked (§6.4) | `Closed` | 403 `blocked_address` or `mixed_resolution` |
| `Classifying` | all eligible | `Authorizing` | pick the dial candidates (first 2 addresses in resolver order); build `ConnectRequest` |
| `Authorizing` | `Deny` for any candidate | `Closed` | 403 `policy_denied` |
| `Authorizing` | `Ask` for any candidate | `Closed` | 403 `approval_required` (the proxy never waits) |
| `Authorizing` | `Allow` for every candidate | `PreFirstByte` | `ConnectAuthorizer::before_first_byte(req)` (durable taint, §6.6) |
| `PreFirstByte` | error | `Closed` | 503 `taint_record_failed` |
| `PreFirstByte` | ok | `Dialing` | dial the authorised candidates in order, at most 2 attempts, `egress.connect_timeout` each |
| `Dialing` | all attempts fail | `Closed` | 502 `upstream_unreachable` |
| `Dialing` | connected | `Tunnel` | reply `200 Connection Established` |
| `Tunnel` | EOF both / idle timeout / lifetime / cap | `Closed` | close, event with byte counts |
| `Tunnel` | holder lease revoked (§6.1) | `Closed` | close both halves at once, event reason `holder_revoked` with byte counts |

Absolute-form follows the same states, with `Tunnel` replaced by "forward one request, stream one response"; a
revoked lease aborts the in-flight upstream request and response. A lease revoked in any earlier state closes the
connection without a dial (and without a 200).

Denial responses carry `X-Daromadar-Deny: <code>` and a one-line plain-text body naming the code and, for
`approval_required`, telling the user to grant the host from the console. Bodies never contain secrets, tokens, paths
or query strings.

### 6.3 Host normalisation and DNS

1. Parse with `url::Host::parse` (WHATWG rules), so `2130706433`, `0x7f.1`, `0177.0.0.1` and `127.1` all become
   `127.0.0.1` before classification; IDNs become ASCII (punycode); lowercase; strip one trailing dot. The same parsed
   value is used for policy, events and dialing.
2. Reject userinfo in the CONNECT authority, empty hosts, ports 0 or missing (CONNECT), and hosts longer than 253 bytes.
3. IP literal hosts skip DNS and go straight to §6.4.
4. Names are resolved once per connection by the injected `Resolver`. The default `SystemResolver` (module `system`)
   calls `tokio::net::lookup_host`. Containers cannot resolve external names (§3.1); Chromium defers resolution to an
   HTTP proxy: "name resolution is always deferred to the proxy" [research: sandbox Q3e].
5. DNS rebinding defence: the address set returned by that single call is validated as a whole and the dial uses only
   addresses from it [research: priorart A1b; consult: codex Q14]. Nothing re-resolves the name for this connection.
   If any address in the set is blocked, the connection is denied (`mixed_resolution` when public addresses were also
   present), so a name that answers with both a public and a private address cannot be used to reach the private one.

```rust
#[async_trait::async_trait]
pub trait Resolver: Send + Sync {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<std::net::IpAddr>, ResolveError>;
}
#[async_trait::async_trait]
pub trait Dialer: Send + Sync {
    async fn dial(&self, addr: std::net::SocketAddr, timeout_ms: u64) -> std::io::Result<BoxedIo>;
}
pub type BoxedIo = std::pin::Pin<Box<dyn Io>>;
pub trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin {}
```

### 6.4 Address policy (`daromadar-egress::ip`)

One address-class table for the whole workspace: the two tables below are the content of
`daromadar_types::netblocks` (pure data plus an own CIDR matcher over `u32`/`u128` via `Ipv4Addr::to_bits` /
`Ipv6Addr::to_bits`, no external crate). `daromadar-egress` uses it for the connect-time check, and spec 07's
guardrail generator reads the same table to emit `guard-blocked-ip`, so the Cedar guardrail and the proxy cannot
drift. Spec 07's former `BUILTIN_BLOCKED_CIDRS` constant and its `policy.toml blocked_cidrs` key are replaced by this
table and the single operator key `egress.extra_blocked_cidrs` (host-name blocking stays spec 07's
`blocked_domains`).

```rust
// daromadar-types::netblocks
pub struct BlockedRange { pub cidr: &'static str, pub name: &'static str, pub overridable: Overridable }
pub enum Overridable { Never, DaemonScopeOnly, Yes }
pub static BLOCKED_V4: &[BlockedRange];
pub static BLOCKED_V6: &[BlockedRange];
pub static OUTSIDE_GLOBAL_UNICAST_V6: BlockedRange;                             // step (3) below; not in BLOCKED_V6
pub fn builtin_block(ip: std::net::IpAddr) -> Option<&'static BlockedRange>;   // after the IPv6 steps below

// daromadar-egress::ip
pub enum AddrClass { Public, Blocked(&'static BlockedRange), OperatorAllowed(AllowRuleId) }
pub enum Scope { Sandbox, Daemon }
pub fn classify(ip: std::net::IpAddr, port: u16, scope: Scope, cfg: &AddressPolicy) -> AddrClass;
```

Evaluation order for IPv6: (1) `::ffff:0:0/96` → extract the IPv4 address, classify it with the IPv4 table, dial it
as IPv4; (2) `64:ff9b::/96` → blocked unless `egress.allow_nat64 = true`, in which case the embedded IPv4 address must
classify `Public`; (3) anything outside `2000::/3` → blocked (all other IPv6 space is special-purpose or unallocated);
(4) the sub-blocks of `2000::/3` below → blocked. Then the operator allowlist (§6.5) may turn `Blocked` into
`OperatorAllowed` if the range's `overridable` permits it for the scope.

The `name` column is `BlockedRange::name`, verbatim: one row per range, every name unique and kebab-case. An IPv6
address outside `2000::/3` that no row covers (step 3) is reported as `outside-global-unicast-v6` (cidr `2000::/3`, `Never`;
`daromadar_types::netblocks::OUTSIDE_GLOBAL_UNICAST_V6`, matched by complement and not a row of `BLOCKED_V6`).

IPv4 blocked ranges:

| range | name | what and why | overridable |
|---|---|---|---|
| `0.0.0.0/8` | `this-network` | this network (RFC 1122): `connect()` to `0.0.0.0` reaches the local host | Never |
| `10.0.0.0/8` | `private-10` | private (RFC 1918): LAN and container subnets | Yes |
| `100.64.0.0/10` | `shared-address-space` | shared address space / CGNAT (RFC 6598): provider-internal addresses; overlay VPNs also use it | Yes |
| `127.0.0.0/8` | `loopback` | loopback: daemon console/API on `127.0.0.1:3939`, MCP server, Colima host loopback | DaemonScopeOnly |
| `169.254.0.0/16` | `link-local` | link-local (RFC 3927): cloud metadata `169.254.169.254`; pasta host map `169.254.1.2` [research: sandbox Q1d] | Never |
| `172.16.0.0/12` | `private-172-16` | private (RFC 1918): Docker default bridge subnets | Yes |
| `192.0.0.0/24` | `ietf-protocol-assignments` | IETF protocol assignments (RFC 6890): special-purpose, not global | Never |
| `192.0.2.0/24` | `documentation-test-net-1` | documentation TEST-NET-1 (RFC 5737): never legitimately routed | Never |
| `198.51.100.0/24` | `documentation-test-net-2` | documentation TEST-NET-2 (RFC 5737): never legitimately routed | Never |
| `203.0.113.0/24` | `documentation-test-net-3` | documentation TEST-NET-3 (RFC 5737): never legitimately routed | Never |
| `192.88.99.0/24` | `6to4-relay-anycast` | 6to4 relay anycast (RFC 7526, deprecated): tunnels into other address spaces | Never |
| `192.168.0.0/16` | `private-192-168` | private (RFC 1918): home LAN; Lima host address `192.168.5.2` is the relay target on Colima [research: sandbox Q1d] | Yes |
| `198.18.0.0/15` | `benchmarking` | benchmarking (RFC 2544): not global | Never |
| `224.0.0.0/4` | `multicast` | multicast: no unicast TCP service | Never |
| `240.0.0.0/4` | `reserved` | reserved, includes broadcast `255.255.255.255`: not routable | Never |

IPv6 blocked ranges:

| range | name | what and why | overridable |
|---|---|---|---|
| `::/128` | `unspecified` | unspecified: may reach the local host | Never |
| `::1/128` | `loopback-v6` | loopback: local daemon services | DaemonScopeOnly |
| `::ffff:0:0/96` | `ipv4-mapped` | IPv4-mapped: re-checked as IPv4 (step 1), never a bypass; `builtin_block` never returns this row | (as IPv4) |
| `::/96` | `ipv4-compatible` | IPv4-compatible (deprecated, RFC 4291): embeds IPv4 | Never |
| `64:ff9b::/96` | `nat64` | NAT64 well-known prefix (RFC 6052): a NAT64 gateway translates to the embedded IPv4, which may be private or metadata | via `allow_nat64` only |
| `64:ff9b:1::/48` | `nat64-local-use` | local-use NAT64 (RFC 8215): same, operator-defined mapping | Never |
| `100::/64` | `discard-only` | discard-only (RFC 6666): not a service | Never |
| `2001::/32` | `teredo` | Teredo (RFC 4380): tunnel with an embedded (obfuscated) IPv4 endpoint | Never |
| `2001:2::/48` | `benchmarking-v6` | benchmarking (RFC 5180): not global | Never |
| `2001:10::/28` | `orchid` | ORCHID, the deprecated first version (RFC 7343): non-routable identifiers | Never |
| `2001:20::/28` | `orchid-v2` | ORCHIDv2 (RFC 7343): non-routable identifiers | Never |
| `2001:db8::/32` | `documentation-v6` | documentation (RFC 3849): not routed | Never |
| `2002::/16` | `6to4` | 6to4 (RFC 3056): embeds an IPv4 address in bits 16–47; deprecated relay path | Never |
| `fc00::/7` | `unique-local` | unique local (RFC 4193): IPv6 LAN | Yes |
| `fe80::/10` | `link-local-v6` | link-local: local segment | Never |
| `fec0::/10` | `site-local` | site-local (deprecated, RFC 3879): local | Never |
| `ff00::/8` | `multicast-v6` | multicast: no unicast TCP service | Never |

Additionally `egress.extra_blocked_cidrs` (operator list, e.g. the host's own public addresses) is blocked with
`Never`, and the uplink subnet and every `dmr-net-*` subnet are blocked with `Never` (the proxy learns them from the
sandbox manager).

### 6.5 Operator allowlist

```toml
[[egress.allow_cidrs]]
cidr   = "100.100.10.0/24"     # e.g. a tailnet service
ports  = [443]
scope  = "sandbox"             # "sandbox" | "daemon" | "both"
reason = "home lab API"
```

- Config load rejects: prefixes shorter than /8 (IPv4) or /32 (IPv6); any `sandbox`/`both` entry overlapping a
  `Never` or `DaemonScopeOnly` range (so a sandbox can never reach host loopback or metadata, SBX-5); entries without
  `reason`.
- `daemon` scope covers daemon-originated `HttpClient` purposes (§7), e.g. `127.0.0.1/32` port 11434 for an
  `api:ollama` provider.
- An allowlisted address is still subject to the per-connection policy check (§6.6). The `ConnectRequest` carries the
  `AllowRuleId`, and the authorizer sets spec 07's context attribute `operator_allowlisted = true` for it. Spec 07's
  generated `guard-blocked-ip` has an `unless { context has operator_allowlisted && context.operator_allowlisted }`
  only on the forbid covering `Overridable::Yes` ranges; `Never` and `DaemonScopeOnly` ranges are forbidden without
  that exception (spec 07 §7.1 adds the attribute and splits the forbid). Default list: empty.

### 6.6 Per-connection policy and taint (`ConnectAuthorizer`)

```rust
#[async_trait::async_trait]
pub trait ConnectAuthorizer: Send + Sync {
    /// One call per dial candidate (`req.ip`) of each proxy connection or each HttpClient request; the proxy and
    /// HttpClient dial only candidates that got Allow, and HttpClient never reuses a connection (§7.1).
    async fn authorize(&self, req: &ConnectRequest) -> ConnectDecision;
    /// Called once per connection after every candidate got Allow, before the 200 reply / first upstream byte.
    /// Must be durable when it returns Ok.
    async fn before_first_byte(&self, req: &ConnectRequest) -> Result<(), AuthorizerError>;
}

pub struct ConnectRequest {
    pub workspace_id: WorkspaceId,
    pub holder: RunHolder,
    pub source: ConnSourceTag,                 // Workspace | Browser | DaemonTool | Provider (spec 07 ConnSource)
    pub sandbox_id: Option<SandboxId>,         // None for DaemonTool / Provider (HttpClient, §7)
    pub project_volume: Option<String>,        // from SandboxIdentity (§6.1); workspace only
    pub origin: String,                        // spec 07 §4.4 form: CONNECT host:443 → https://host, host:p → https://host:p,
                                               // absolute-form → http://host[:port], HttpClient → the request URL's origin;
                                               // IPv6 hosts bracketed (`[v6]:443` → `https://[v6]`)
    pub host: String,                          // normalised (§6.3)
    pub port: u16,
    pub ip: std::net::IpAddr,                  // the candidate that will be dialled, already classified
    pub http_method: Option<String>,           // absolute-form and HttpClient only (upper-case)
    pub allow_rule: Option<AllowRuleId>,       // operator allowlist match (§6.5)
    pub provider: Option<ProviderId>,          // source Provider only
    pub trace: TraceContext,
}
pub enum ConnectDecision {
    Allow { rule_ids: Vec<String> },
    Ask { reason: String },
    Deny { reason: String },
}
```

`ConnSourceTag` mirrors spec 07's `ConnSource` one to one; `daromadar-egress` cannot name the policy type, so the
runtime maps it. Spec 07 owns the Cedar schema; this spec only fills it.

Implemented by `daromadar-runtime` (module `egress_auth`, spec 12 §1). For each call it:

1. Loads `RunPolicyState` (taint, `tainted_at_ms`, `trusted_origins`, `workspace_origins`) for `holder.run_id`, the
   budget view and the
   candidate grants (`GrantStore::candidates`, spec 07 §11.5) — the same inputs the dispatcher uses.
2. Builds spec 07's `EvalInput { request, run, budget, grants, now_ms }` with
   `request = PolicyRequest { workspace_id, actor_id: <run's actor>, run_id, turn_id: holder.turn_id(),
   call_id: None, tool: None, action: PolicyAction::EgressConnect, binding, call_digest: None, provider }` and
   `binding = ResourceBinding::Connection { origin, ip, source, method: http_method, provider_origin,
   operator_allowlisted: allow_rule.is_some() }`. The Cedar resource is therefore `Origin::"<origin>"` with parent
   `Host::"<host>"`, and the context attributes are exactly spec 07 §3's names: `source`, `origin`, `host`, `port`,
   `ip`, `http_method` (only when present), `provider_origin` (source `provider` only: the origin is listed for that
   provider in routing.toml), `operator_allowlisted` (added to `Ctx` by spec 07), plus the shared run facts
   (`taint`, `tainted`, `destination_trusted`, …). The trusted-set fact is not passed by this crate:
   `destination_trusted` is computed by spec 07 from `RunPolicyState.trusted_origins` (§10.4 there) and the active
   policy's `[trust].tool_origins`, and, for `source = workspace` only, `[trust].origins` and `workspace_origins`
   (B11, below).
3. Calls `PolicyEngine::evaluate_connection(&input)` and maps `ConnVerdict`:
   `Allow{evaluation}` → `Allow { rule_ids: evaluation.determining ids }`;
   `Refuse{evaluation, card}` with `evaluation.verdict = Ask(_)` → `Ask { reason }` (spec 07 §14.2 opens or bumps the
   egress card from `card`; the proxy answers 403 `approval_required`, it cannot hold a live connection for a human);
   `Refuse{…}` with `Verdict::Deny(_)` → `Deny { reason }` (403 `policy_denied`).

Taint rules (`before_first_byte`):
- Workspace sandbox (and Seatbelt): extends the run's taint with `TaintSet::FILE_FROM_NETWORK` durably before any
  upstream byte enters the sandbox, because those bytes can reach the model later through `workspace_exec` output
  [consult: codex Q13 "Mark taint durably before releasing external bytes to a model"]. In the same `ControlStore`
  transaction it unions `FILE_FROM_NETWORK` into the project volume's trust record when `project_volume` is set
  (§12.2, SBX-13). In the same transaction, if the run's taint is still empty when this transaction runs (checked
  under the run lock by spec 13 §10.5 `record_workspace_connection`, so the first connection to commit is the one
  that sets `FILE_FROM_NETWORK`), its origin is appended to `runs.workspace_origins`
  (`RunPolicyState.workspace_origins`, spec 07 §10.4 class 5, resolution B11; only grows, never inherited by derived
  runs). The proxy passes no taint flag: the decision is made at commit time by the store. That set is consulted
  only for later workspace-source connections of this run: spec 07's `destination_trusted` counts `trusted_origins ∪
  workspace_origins` for `egress_connect` with `source = workspace` and ignores `workspace_origins` for every other
  action. So the origin that set `FILE_FROM_NETWORK` stays usable for further WORKSPACE traffic in that run without
  a step-up; a second connection that was authorised while the run was clean but commits after the tainting one
  proceeds, but its origin is not recorded, so a later connection to that host is stepped up (spec 07 §10.4 class 5,
  T7). Any other new host, and every non-workspace use of those origins, is stepped up. The origin never enters
  `trusted_origins` (spec 07 §10.4 class 4: this connection taints the run).
  `[trust].origins` defaults include the common package registries (spec 07, resolution B11). They make a
  destination trusted only for `egress_connect` with `source = workspace` (spec 07 §10.4 class 3w), never for
  tool-level `http_request`/`browser_navigate` destinations.
- Browser sandbox: nothing durable is needed (no-op returning Ok). Browser taint (`TaintSet::BROWSER`) is applied by
  the dispatcher when a browser tool result is released to the model (brief §6.1 step 8), because page bytes reach the
  browser, not the model; browser sub-resource origins never enter the trusted set (spec 07 §10.4).
- `DaemonTool` / `Provider` (HttpClient, §7): no-op; the dispatcher taints the run with `HTTP | WEB` when the
  `http_request` result is released (spec 07 §10.1).
- Step-up scope (resolution B12): spec 07 §10.3 and §14.3 apply the taint step-up to `source = workspace`
  connections only; browser-container connections get guardrails and preset/user rules but no step-up
  (model-directed destinations are stepped up at the tool layer: `browser_navigate`/`browser_back` as
  `browser_read`, interaction and fills), and `daemon_tool` was already checked as `http_get`/`http_mutate` at
  dispatch. `FILE_FROM_NETWORK` stays per container and per project volume.

### 6.7 Limits and timeouts

Defaults are in §15 `[egress]`: ports `[80, 443]` for both request forms; 10 s per dial attempt (at most 2 attempts);
tunnel closed after 120 s without bytes in either direction or 30 min total; more than 64 concurrent connections per
sandbox → 429 `too_many_connections`; request head ≤ 64 KiB. Timers use `tokio::time`; fast-tier tests run with paused time (`#[tokio::test(start_paused = true)]`), timestamps come
from the injected `Clock`.

### 6.8 Egress events

Every connection or absolute-form request, allowed or not, produces one `EgressEvent`. The proxy and `HttpClient`
emit through one injected port, implemented by `daromadar-daemon` over spec 08's `OutboxWriter` and `AuditLog`:

```rust
#[async_trait::async_trait]
pub trait EgressSink: Send + Sync {
    /// Telemetry row; never blocks (bounded channel, capacity 4096). false = dropped.
    fn record(&self, ev: EgressEvent) -> bool;
    /// Audit append with spec 08 §4.7's strings and payloads. A failure is counted and logged; it never changes the
    /// connection's outcome (all three events are `after`-class).
    async fn audit(&self, ev: EgressAudit) -> Result<(), EgressSinkError>;
}
pub enum EgressAudit {
    Denied { /* spec 08 §4.7 `egress.denied` payload */ },
    /// The daemon's sink fills spec 08's `before_taint` = the run's `tainted_at_ms` is null or later than
    /// `allowed_at_ms` (the proxy no longer receives a taint flag from the authorizer, §6.6).
    HostContacted { run_id: RunId, host: String, port: u16, purpose: PurposeTag, allowed_at_ms: i64 },
    EventsDropped { dropped: u64, window_ms: u64 },
}
```

The channel is drained into `daromadar.telemetry_outbox` (spec 13) and from there into ClickHouse `egress_events`
(spec 08 §15.1 rule 2: enqueued through `OutboxWriter`); one OTel span `daromadar.egress.request` per event (span S8
and attribute names: spec 08). On channel overflow or a failed enqueue the event is dropped and the counter
`daromadar.egress.events_dropped` increments; at most once per minute, while the count is non-zero, one
`egress.events_dropped` audit event (sys/after, payload `dropped:u64`, `window_ms:u64`) is written. Policy-relevant
facts (taint, volume trust, workspace origins) never depend on this port; they go through `before_first_byte`.

```rust
pub struct EgressEvent {
    pub event_id: uuid::Uuid,                 // IdGen
    pub started_at_ms: i64, pub ended_at_ms: i64,
    pub workspace_id: Option<WorkspaceId>, pub run_id: Option<RunId>,
    pub turn_id: Option<TurnId>, pub call_id: Option<CallId>,
    pub sandbox_id: Option<SandboxId>,
    pub purpose: PurposeTag,                  // sandbox_workspace | sandbox_browser | seatbelt | tool_http | provider | model_download
    pub via: ViaTag,                          // connect | http | client
    pub method: Option<String>,               // http/client only
    pub host: String, pub port: u16,
    pub resolved_ip: Option<std::net::IpAddr>,// the dialed address
    pub addr_class: String,                   // "public" | "blocked:<name>" | "allowlisted:<rule>"
    pub verdict: VerdictTag,                  // allow | ask_denied | deny | auth_failed | error
    pub reason: Option<String>,               // deny / error code
    pub rule_ids: Vec<String>,
    pub status_code: Option<u16>,             // absolute-form and client only
    pub bytes_up: u64, pub bytes_down: u64, pub duration_ms: u64,
    pub trace_id: Option<String>,
}
```

URL paths and query strings are not recorded (they can carry data and secrets); the host is. The outbox row maps
`via` → spec 08 `kind` (`connect`, `http`; `client` rows use `http`) and `verdict` → `allow | deny` with the code in
`deny_reason` (`ask_denied` becomes `deny` + `approval_required`).

Audit (spec 08 §4.7 owns the strings and payloads): one `egress.denied` event per refused connection or request
(`verdict` `deny | ask_denied | auth_failed`); one `egress.host_contacted` event for the first allowed connection of a
run to a host (`before_taint` = the run's taint was empty when it was allowed, filled by the daemon's sink from
`allowed_at_ms`), deduplicated in memory per (run, host)
inside `daromadar-egress`, so a daemon restart may repeat it once; other allowed connections are telemetry only.
Proxy code → spec 08 `reason`:

| proxy code(s) | `egress.denied.reason` |
|---|---|
| `blocked_address` | `private_address` |
| `mixed_resolution` | `dns_rebind` |
| `dns_failure` | `dns_failure` |
| `policy_denied` with determining rule `guard-blocked-host` | `blocked_domain` |
| `policy_denied` (other), `port_not_allowed`, `upgrade_not_supported`, `too_many_connections` | `policy_deny` |
| `approval_required` | `ask_required` |
| `auth_failed`, `missing/bad credentials`, `identity_mismatch`, `no_active_run` | `unauthenticated` |

### 6.9 Errors

```rust
#[derive(Debug, thiserror::Error)]
pub enum EgressError {
    #[error("blocked address range {range}")]            BlockedAddress { range: &'static str },
    #[error("name resolved to a blocked address")]       MixedResolution,
    #[error("port {0} not allowed")]                     PortNotAllowed(u16),
    #[error("dns failure")]                              Dns,
    #[error("policy denied: {0}")]                       PolicyDenied(String),
    #[error("approval required: {0}")]                   ApprovalRequired(String),
    #[error("proxy authentication failed")]              Auth(AuthError),
    #[error("upstream connection failed (request sent: {sent})")] Upstream { sent: bool },
    #[error("origin not in the fixed origin set")]       OriginNotAllowed,
    #[error("malformed request: {0}")]                   Malformed(&'static str),
    #[error("response exceeds {limit} bytes")]           ResponseTooLarge { limit: u64 },
    #[error("redirect not followed: {0}")]               RedirectStopped(&'static str),
    #[error("secret injection refused: {0}")]            SecretRefused(&'static str),
    #[error("timeout")]                                  Timeout,
}
```

Messages carry codes and range names only, never header values, bodies or URLs with query strings (brief §3).

## 7. `HttpClient` — the `http_request` path and daemon egress

### 7.1 Construction

No reqwest hook carries policy: `reqwest::dns::Resolve::resolve(&self, name: Name)` receives only a host name (an
explicit URL port overrides any port in the resolved addresses), so it cannot know the purpose, run, call, method,
port or scope, and it never sees which candidate gets dialled. `ReqwestHttpClient` therefore runs the egress checks
itself, once per request and once per followed hop (§7.4), before any transport work and before any byte, and never
reuses a connection. In this order:

1. Parse and normalise the URL (§6.3 steps 1-2); check scheme, port and headers (§7.2); for `Provider` and
   `ModelDownload` check that the origin is in `FixedOrigins` (otherwise `OriginNotAllowed`, no resolver call).
2. For an IP literal, use that address (no resolver call). Otherwise call `Resolver::resolve(host, port)` exactly once.
3. Run `ip::classify(ip, port, scope_of(purpose), cfg)` over the whole address set; any blocked address denies the
   request (§6.3 step 5: `BlockedAddress` / `MixedResolution`).
4. Choose the dial candidates: the first 2 addresses in resolver order, as §6.2.
5. Run the purpose's connect check once per candidate, with THIS request's `http_method`, holder and source. For
   `ToolCall`, and for `Provider` with a run, this is `ConnectAuthorizer::authorize` with a full `ConnectRequest`:
   `workspace_id` and `holder` from the purpose, `source`, `origin`, `host`, `port`, the candidate `ip`,
   `http_method`, `allow_rule`, `provider`. `Ask` or `Deny` on any candidate refuses the request.
6. Await `before_first_byte` (a no-op for `DaemonTool`/`Provider`, §6.6).
7. Hand the request and the candidates that got `Allow` to `HttpTransport::send(req, pinned: &[SocketAddr])`.

The production transport sends the request on a connection that belongs to this request alone. It builds a one-shot
`reqwest::Client` from a shared template: one `rustls::ClientConfig` (ring provider installed by the daemon, crate
feature `rustls-no-provider` [research: deps Q1-http, Q2-openssl-paths]) shared through `use_preconfigured_tls`,
`no_proxy()`, `redirect(Policy::none())` (redirects are handled by our own loop, §7.4), `pool_max_idle_per_host(0)`,
`Accept-Encoding: identity` (no decompression in v1, so no decompression bombs), HTTP/1.1 and HTTP/2 by ALPN. It uses
`resolve_to_addrs(host, pinned)` and a `dns_resolver` that fails every name with `EgressError::Dns`, so the client can
dial only authorised addresses and reqwest never resolves a name. The URL keeps the original host, so `Host` /
`:authority`, TLS SNI and certificate verification use the original name. The one-shot client, and with it the
connection, is dropped when the response body ends, is truncated (§7.5) or is dropped. No connection is ever reused by
another request, purpose, run, workspace, call or method, and an HTTP/2 connection carries exactly one stream.
`EgressEvent.resolved_ip` = `Response::remote_addr()`; a remote address outside `pinned` aborts with
`EgressError::Upstream { sent: true }`.

The trait-level seam for tests is `HttpTransport` (one request plus its pinned addresses → one response stream); the
fast tier uses a scripted transport.

```rust
#[async_trait::async_trait]
pub trait HttpClient: Send + Sync {          // spec 16 ToolServices.http is Arc<dyn HttpClient>
    async fn execute(&self, purpose: EgressPurpose, req: OutboundRequest) -> Result<HttpOutcome, EgressError>;
    /// `EgressPurpose::Provider` only (any other purpose → `EgressError::Malformed("streaming not allowed")`).
    /// The full connect check, `ConnectAuthorizer` with `source = Provider` for the given `RunHolder`, redirect
    /// policy `Never` and secret injection all run before the first byte, exactly as for `execute`. Dropping the
    /// body stream aborts the upstream request (and drops the one-shot client).
    async fn execute_streaming(&self, purpose: EgressPurpose, req: OutboundRequest)
        -> Result<HttpStreamOutcome, EgressError>;
}
pub struct HttpStreamOutcome {
    pub status: u16, pub headers: Vec<(String, String)>,     // response headers minus Set-Cookie
    pub body: std::pin::Pin<Box<dyn futures::Stream<Item = Result<bytes::Bytes, EgressError>> + Send>>,
    pub location: Option<String>,                            // Location of a returned (unfollowed) 3xx, as sent
}
#[async_trait::async_trait]
pub trait HttpTransport: Send + Sync {
    /// Sends one request on a fresh connection dialled only to `pinned`; never resolves a name.
    async fn send(&self, req: TransportRequest, pinned: &[std::net::SocketAddr]) -> Result<TransportResponse, EgressError>;
}
pub struct ReqwestHttpClient { /* transport, resolver, connect: Arc<dyn ConnectAuthorizer>,
                                  secrets: Arc<dyn SecretHeaderProvider>, address policy, cfg: HttpClientConfig */ }

pub enum EgressPurpose {
    /// The `http_request` tool (spec 16 §9.3). Scope Sandbox. Connect check: ConnectAuthorizer, source DaemonTool.
    ToolCall { workspace_id: WorkspaceId, holder: RunHolder, call_id: CallId },
    /// `api:*` provider traffic (spec 05 ModelHttpClient, adapted by the daemon). Scope Daemon, `origins` from
    /// routing.toml. With `run = Some`, also ConnectAuthorizer, source Provider; the daemon builds that `RunHolder`
    /// as `RunHolder { run_id, op: HolderOp::Turn { turn_id, attempt } }` from spec 05's `ModelHttpRequest.run`
    /// (run_id, turn_id, attempt).
    Provider { provider: ProviderId, origins: FixedOrigins, run: Option<(WorkspaceId, RunHolder)> },
    /// Model files (spec 02 `Fetcher`). Scope Daemon, `origins` = `nuqta_embed::MODEL_ORIGINS` (spec 02 §20.3). No run, no Cedar
    /// (spec 07 §14.1: daemon traffic outside a run uses a fixed allowlist plus the address table).
    ModelDownload { origins: FixedOrigins },
}
pub struct FixedOrigins(pub std::collections::BTreeSet<String>);   // exact spec 07 §4.4 origins

pub enum RedirectPolicy {
    Never,                                   // a 3xx is returned as the response, with its Location
    WithinFixedOrigins { max: u8 },          // follow GET/HEAD hops whose origin is in the purpose's FixedOrigins
}
impl EgressPurpose {
    /// ToolCall → Never; Provider → Never; ModelDownload → WithinFixedOrigins { max: egress.http_client.max_redirects }.
    /// Any request with `vault_header` → Never, whatever the purpose.
    pub fn redirect_policy(&self, req: &OutboundRequest, cfg: &HttpClientConfig) -> RedirectPolicy;
}

pub struct OutboundRequest {
    pub method: http::Method,
    pub url: url::Url,
    pub headers: Vec<(http::HeaderName, http::HeaderValue)>, // model-supplied, filtered (§7.2)
    pub body: bytes::Bytes,
    pub vault_header: Option<VaultHeaderSpec>,                // from spec 16's model-facing `vault_auth` (§9.3 table)
    pub max_response_bytes: u64,  // ToolCall: spec 16 [tools.http] limit; others: egress.http_client.max_response_size
    pub timeout_ms: u64,          // ToolCall: the per-call value spec 16 bounds; others: egress.http_client.request_timeout
                                  // (execute_streaming: idle timeout between chunks, §7.5)
    pub stream_deadline_ms: Option<u64>, // execute_streaming only: overall cap = the turn deadline the caller passes
}
/// Built by spec 16 §9.3 from `vault_auth {handle, scheme, header_name?}`:
/// bearer → (authorization, Bearer), basic → (authorization, Basic), header → (header_name, Raw).
pub struct VaultHeaderSpec { pub handle: String /* vault://ns/key */, pub header: http::HeaderName, pub scheme: HeaderScheme }
pub enum HeaderScheme { Bearer, Basic, Raw }

#[async_trait::async_trait]
pub trait SecretHeaderProvider: Send + Sync {
    /// Asks tijori for the credential for exactly this target and inserts the delivered header into `headers`
    /// inside the sink closure. Never returns the value. The one implementation wired by the daemon is
    /// `VaultHeaderProvider` (§7.3); tests may use a scripted one.
    async fn apply(&self, ws: WorkspaceId, spec: &VaultHeaderSpec, target: &tijori_core::HttpTarget,
                   correlation: Option<&str>, headers: &mut http::HeaderMap) -> Result<(), SecretApplyError>;
}

pub struct HttpOutcome {
    pub status: u16, pub headers: Vec<(String, String)>,     // response headers minus Set-Cookie
    pub body: bytes::Bytes, pub body_truncated: bool, pub total_body_bytes: u64,
    pub final_url: url::Url,
    pub location: Option<String>,                            // Location of a returned (unfollowed) 3xx, as sent
    pub hops: Vec<HopRecord>,                                // followed hops (ModelDownload only)
    pub stopped_redirect: Option<StoppedRedirect>,           // { location_origin, reason }
}
```

Connect check per purpose (per request and per followed hop, after that request's own resolution and
classification, once per dial candidate, before any byte; the dial is pinned to the Allow candidates as above):
`ToolCall` → `ConnectAuthorizer::authorize` with `source = DaemonTool`, `origin` = request origin, `http_method`;
`Provider` with a run → the origin must be in `origins`, then `ConnectAuthorizer` with `source = Provider`; `Provider`
without a run and `ModelDownload` → the origin must be in `origins` (no Cedar). `Ask` and `Deny` both refuse the
request before a byte is sent (`EgressError::ApprovalRequired` / `PolicyDenied`). There is no separate hop
authorizer: the tool-call check lives in the runtime's `ConnectAuthorizer` (the dispatcher already evaluated
`http_get`/`http_mutate` for the bound origin), and the daemon purposes need only their fixed origin sets, so
`daromadar-tools` never calls the policy crate.

### 7.2 Request rules

- Schemes `http`/`https` only; ports per `egress.allowed_ports` unless an allowlist rule with matching scope names the
  port.
- Model-supplied headers: the request-header rules are spec 16 §5.4.6's (it owns the tool's behaviour); the client
  enforces the same set as a second layer: reject `Host`, `Connection`, `Content-Length`, `Transfer-Encoding`,
  `Upgrade`, `TE`, `Trailer`, `Proxy-*`, `Cookie`, `Authorization` (and the `vault_header.header` name) when
  `vault_header` is set, and any header whose
  value contains `\r` or `\n`. At most 32 headers, 8 KiB total.
- Full method, path and query are visible to policy here (unlike CONNECT); `call_digest` binds them (brief §6.1).
  Because `ToolCall` never follows redirects (§7.4), the only origin the request contacts is the one bound in
  `call_digest`.

### 7.3 Vault header injection (`VaultHeaderProvider`, over tijori's sealed sinks)

tijori's sinks are sealed unit structs (spec 04 §11.1: "only tijori-core implements Sink"); nothing in this crate
implements a tijori trait. `VaultHeaderProvider { vault: Arc<tijori_core::Vault> }` implements
`SecretHeaderProvider::apply` as:

```rust
let req = UseRequest { scope: scope_for(ws), handle: Handle::parse(&spec.handle)?,
                       target: target.clone(),            // HttpTarget { url, method } of THIS request
                       correlation: correlation.map(str::to_owned) };
let insert = async |d: HeaderDelivery| -> Result<(), SecretApplyError> {
    // Name check on the delivered header (never on the value). tijori-core does not depend on `http`, so
    // `d.name` is a string; both names are lowercase, and the comparison is between `http::HeaderName`s.
    let name = http::HeaderName::from_bytes(d.name.as_str().as_bytes())
        .map_err(|_| SecretApplyError::HeaderMismatch)?;
    if name != spec.header { return Err(SecretApplyError::HeaderMismatch); }   // d dropped, zeroized
    let mut v = http::HeaderValue::from_bytes(d.value.expose().as_bytes())
        .map_err(|_| SecretApplyError::InvalidHeaderValue)?;
    v.set_sensitive(true);                                 // not HPACK-indexed, redacted in Debug
    headers.insert(name, v);
    Ok(())
};
let outer = match spec.scheme {
    HeaderScheme::Bearer | HeaderScheme::Raw => vault.use_secret(HttpHeaderSink, req, insert).await,
    HeaderScheme::Basic => vault.use_secret(BasicAuthSink, req, insert).await,
};
// outer: TijoriError (handle/origin/reason codes only); inner: the closure's own result
outer.map_err(SecretApplyError::from_tijori)?
```

`VaultHeaderProvider`'s closure writes no audit record. The vault's `UseGate` (spec 04 §11.2 step 9, spec 08 §4.5)
commits `vault.secret_used` (with the secret's `version`) before the closure runs; when that `before` append fails,
tijori returns `AuditUnavailable`, the closure never runs, no header is inserted and no connection is opened.

```rust
#[derive(Debug, thiserror::Error)]
pub enum SecretApplyError {
    #[error("vault refused: {0}")]                Vault(&'static str),   // a code from the table below
    #[error("delivered header name differs")]     HeaderMismatch,
    #[error("delivered value is not a valid header value")] InvalidHeaderValue,
}
impl SecretApplyError {
    pub fn from_tijori(e: tijori_core::TijoriError) -> Self;   // table below; never copies the error's text
    pub fn code(&self) -> &'static str;                     // Vault(c) → c; "header_mismatch"; "invalid_header_value"
}
impl From<tijori_core::TijoriError> for SecretApplyError { /* from_tijori */ }   // used by `Handle::parse(..)?`
impl From<SecretApplyError> for EgressError { /* EgressError::SecretRefused(e.code()) */ }
```

`EgressError::SecretRefused(code)` carries exactly one of these strings (spec 16 §9.3 keys on `"sealed"` and
`"audit_unavailable"` versus every other code; the list is closed and a unit test enumerates it):

| `TijoriError` (spec 04 §20) / local cause | code | spec 16 §9.3 result |
|---|---|---|
| `Sealed`, `Quarantined(_)` | `sealed` | VAULT_SEALED (the run parks as `waiting_unseal`) |
| `Uninitialized` | `vault_uninitialized` | DENIED `vault_pin` |
| `InvalidHandle` | `invalid_handle` | DENIED `vault_pin` |
| `NotFound` | `not_found` | DENIED `vault_pin` |
| `Tombstoned` | `tombstoned` | DENIED `vault_pin` |
| `KindMismatch{..}` | `kind_mismatch` | DENIED `vault_pin` |
| `TargetRejected{..}` | `target_rejected` | DENIED `vault_pin` |
| `PinViolation{..}` | `pin_mismatch` | DENIED `vault_pin` |
| `FieldRejected{..}` | `field_rejected` | DENIED `vault_pin` |
| `AccessTokenExpired` | `access_token_expired` | DENIED `vault_pin` |
| `Integrity(_)` | `integrity` | DENIED `vault_pin` |
| `AuditUnavailable` | `audit_unavailable` | ERROR `audit_unavailable` (not `vault_pin`; the run does not park) |
| any other variant (`Limits`, `Store`, `Entropy`, …) | `vault_error` | DENIED `vault_pin` |
| `SecretApplyError::HeaderMismatch` | `header_mismatch` | DENIED `vault_pin` |
| `SecretApplyError::InvalidHeaderValue` | `invalid_header_value` | DENIED `vault_pin` |

`Quarantined` maps to `sealed` because both need the owner at `unseal` (spec 04 §5) and parking the run is correct for
both; the quarantine reason is shown by `vault status`, not in the tool result.

1. `HttpTarget.url` is the request URL without query and fragment (`scheme://host[:port]/path`), so path-prefix pins
   work and query strings never reach tijori events; `method` is the upper-case method.
2. tijori checks state, head, kind × sink and pins BEFORE unwrapping (spec 04 §11.2); a pin mismatch never touches
   ciphertext and maps to `EgressError::SecretRefused("pin_mismatch")` — the scripted vault in tests records no
   decrypt.
3. Residual: after the closure the value lives in the outgoing `HeaderMap` (a `bytes::Bytes` copy, not zeroized) until
   the request is written and the map dropped. This is trusted daemon memory, as with tijori's own heap (spec 04 N8).
4. No redirect is ever followed with `vault_header` set (§7.4), so the header goes to exactly one target (spec 04
   §19 host obligation 1).
5. The response body goes through the stream scrubber in the dispatcher (brief §6.1 step 8), which catches servers
   that echo the credential.
6. Audit ordering: a failing `UseGate` (the `vault.secret_used` `before` append fails) → `SecretRefused
   ("audit_unavailable")`, no header inserted and no connection opened (the transport sees no request); a fast-tier
   test asserts both.

### 7.4 Redirects

- `EgressPurpose::ToolCall` follows no redirects at all. A 3xx is returned as the response: `status`, `location` (as
  sent by the server) and the allowlisted headers; spec 16 §5.4.6 shows it to the model as `http_status` + `location`.
  The model then issues a new `http_request`, which gets its own `call_digest`, policy evaluation and, if needed,
  approval. An `AllowOnce`/`AllowForRun` approval bound to one origin therefore never contacts another (SBX-14).
- `Provider` follows none either: API endpoints answer directly, and a 3xx is returned to the adapter (spec 05 treats
  it as a provider error).
- `ModelDownload` follows `GET`/`HEAD` redirects up to `egress.http_client.max_redirects` (default 5), because a model
  host may answer with a redirect to a separate download host; `origins` = `nuqta_embed::MODEL_ORIGINS` (spec 02
  §20.3: the Hugging Face origin plus the redirect origins recorded by a step-P probe).
  Each hop is re-checked in full: URL parse, scheme/port, origin ∈ `FixedOrigins`, resolve + classify (§6.3–6.4)
  and dial pinned to the hop's own validated addresses on a fresh one-shot connection (§7.1).
  A hop outside the set, a blocked address, more than `max` hops, or an `https` → `http` downgrade stops the chain and
  returns the 3xx with `stopped_redirect = { location_origin, reason }` (path and query are not echoed).
- A request carrying `vault_header` uses `RedirectPolicy::Never` regardless of purpose.

### 7.5 Response handling

- Body read as a stream up to the request's `max_response_bytes`; excess sets `body_truncated` and stops reading. The
  `http_request` handler sets it from spec 16's `[tools.http]` limit (that key governs the tool); the
  `egress.http_client.max_response_size` default (`"10MiB"`) applies only to the daemon purposes when their caller
  passes no value of its own.
- `execute_streaming` (`Provider` only): exceeding `max_response_bytes` yields `Err(EgressError::ResponseTooLarge
  { limit })` as the stream's final item instead of setting `body_truncated`; `timeout_ms` is an idle timeout
  between chunks, plus an overall cap equal to the turn deadline passed by the caller (`stream_deadline_ms`).
- `Set-Cookie` dropped from returned headers; no cookie jar.
- Text larger than the 50,000-character tool result limit becomes an artifact (brief §5, spec 16); binary bodies become
  artifacts.
- `http_request` results are untrusted content: spec 16's shaper wraps them on the way out and the dispatcher extends
  taint with `HTTP | WEB` (spec 07 §10.1).
- A connection lost after the request bytes were written on an Effect-class method is reported as
  `EgressError::Upstream` with `sent: true`, which spec 16 maps to `Indeterminate`; before sending → `sent: false`.

## 8. `SandboxDriver` trait and shared types (`daromadar-sandbox::driver`)

```rust
#[async_trait::async_trait]          // object-safe: the manager holds Arc<dyn SandboxDriver>
pub trait SandboxDriver: Send + Sync + 'static {
    fn kind(&self) -> DriverKind;                                  // Oci | Seatbelt | Mock
    fn caps(&self) -> DriverCaps;                                  // { networks, browser, file_ops, attach }
    async fn preflight(&self) -> Result<PlatformReport, SandboxError>;
    async fn ensure_network(&self, spec: &NetworkSpec) -> Result<NetworkRef, SandboxError>;
    async fn remove_network(&self, net: &NetworkRef) -> Result<(), SandboxError>;
    async fn ensure_volume(&self, spec: &VolumeSpec) -> Result<VolumeRef, SandboxError>;
    async fn remove_volume(&self, vol: &VolumeRef) -> Result<(), SandboxError>;
    async fn create(&self, spec: &ContainerSpec) -> Result<ContainerRef, SandboxError>;
    async fn connect_network(&self, c: &ContainerRef, net: &NetworkRef, aliases: &[String]) -> Result<(), SandboxError>;
    /// Must be called before `start` for containers created with `open_stdin`.
    async fn attach(&self, c: &ContainerRef) -> Result<StdioChannel, SandboxError>;
    async fn start(&self, c: &ContainerRef) -> Result<(), SandboxError>;
    async fn exec(&self, c: &ContainerRef, req: ExecRequest) -> Result<ExecOutcome, SandboxError>;
    async fn inspect(&self, c: &ContainerRef) -> Result<ContainerState, SandboxError>;
    async fn stop(&self, c: &ContainerRef, grace_ms: u64) -> Result<(), SandboxError>;
    async fn remove(&self, c: &ContainerRef) -> Result<(), SandboxError>;
    async fn list_owned(&self, owner: &InstallId) -> Result<Vec<OwnedResource>, SandboxError>;
}

pub struct ExecRequest {
    pub argv: Vec<String>,            // no shell unless argv[0] is one
    pub cwd: String,                  // absolute, inside the sandbox
    pub env: Vec<(String, String)>,   // merged over the container env; checked by SBX-11
    pub stdin: Option<bytes::Bytes>,  // written then half-closed
    pub timeout_ms: u64,              // always set by the caller; > 0 (see below)
    pub kill_grace_ms: u64,           // default 5_000
    pub max_capture_bytes: usize,     // per stream, default sandbox.workspace.max_capture ("1MiB")
    pub max_drain_bytes: u64,         // per stream, default 64 MiB; beyond → kill
}
pub struct ExecOutcome { pub exit: ExecExit, pub stdout: Captured, pub stderr: Captured, pub duration_ms: u64 }
pub enum ExecExit { Code(i64), TimedOut, OutputLimitKilled, KilledByRestart, Lost }
pub struct Captured { pub bytes: bytes::Bytes, pub total_bytes: u64, pub truncated: bool }

pub struct StdioChannel {
    pub stdin: std::pin::Pin<Box<dyn tokio::io::AsyncWrite + Send>>,
    pub output: std::pin::Pin<Box<dyn futures::Stream<Item = Result<StdioFrame, SandboxError>> + Send>>,
}
pub enum StdioFrame { Stdout(bytes::Bytes), Stderr(bytes::Bytes) }
```

Exec timeout ownership: this crate has no exec-timeout key. `workspace_exec` passes the per-call `timeout_ms` that
spec 16 validated against `[tools.workspace_exec]` (default 120 s, maximum 480 s, and boot fails unless the maximum
is below `mcp.client_timeout − 60 s`, the 540 s server backstop of spec 16 §8.3). The other exec callers (the file
primitives §9.5, spec 16's list/glob/grep execs, the browser self-test §14.6) pass that table's default. The driver rejects `timeout_ms = 0` with
`SandboxError::Protocol("zero timeout")` and otherwise trusts the caller. With the §9.3 deadline
(`timeout_ms + kill_grace_ms + 2000`) the worst case is 480 + 5 + 2 = 487 s, plus the 2 s restart escalation, still
below the 540 s backstop, so an exec never outlives its MCP call.

```rust

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("runtime unavailable: {0}")]          RuntimeUnavailable(String),
    #[error("unsupported platform")]               UnsupportedPlatform,
    #[error("engine too old: {0}")]                EngineTooOld(String),
    #[error("image missing: {0}")]                 ImageMissing(String),
    #[error("image id mismatch for {0}")]          ImageIdMismatch(String),
    #[error("network option unsupported: {0}")]   NetworkOptionUnsupported(&'static str),
    #[error("sandbox not isolated: {0}")]          SandboxNotIsolated(&'static str),
    #[error("tty stream where none expected")]     UnexpectedTty,
    #[error("stream protocol: {0}")]               Protocol(&'static str),
    #[error("secret value in sandbox environment")] SecretInSandboxEnv,
    #[error("reserved environment variable: {0}")] ReservedEnv(&'static str),
    #[error("lock busy: {key}")]                   LockBusy { key: String, held_by: RunId },
    #[error("holder revoked")]                     HolderRevoked,   // handle op or lock acquire by a holder whose turn/exec ended (§12.1)
    #[error("trust record: {0}")]                  TrustStore(&'static str),   // SandboxTrustStore failure (§12.2)
    #[error("forbidden")]                          Forbidden,                  // mark_volume_trusted by a non-owner (§12.2)
    #[error("unsupported on driver {driver}: {op}")] Unsupported { driver: &'static str, op: &'static str },
    #[error("chromium sandbox inactive")]          ChromiumSandboxInactive,
    #[error("browser tool schema drift")]          McpSchemaMismatch,
    #[error("browser session lost")]               BrowserSessionLost,
    #[error("runtime api: {0}")]                   Api(String),   // status + endpoint, no bodies
}
```

The deadline and capture logic is one pure-ish function shared by all drivers, so the mock covers it:

```rust
pub async fn collect_output<S>(frames: S, deadline: tokio::time::Instant, caps: &ExecCaps)
    -> CollectResult where S: futures::Stream<Item = Result<StdioFrame, SandboxError>> + Unpin;
pub enum CollectResult { Finished(Collected), DeadlineReached(Collected), DrainLimit(Collected), StreamError(SandboxError, Collected) }
```

## 9. OCI driver (`daromadar-sandbox::oci`, bollard)

bollard is Apache-2.0, supports Docker and Podman, default features without TLS [research: sandbox Q2b; deps
Q1-other-majors]. All Docker API field names below are the Engine API names; the builder `ContainerSpec::to_create_body`
is a pure function with golden tests.

### 9.1 Container hardening

| HostConfig / Config field | workspace `dmr-ws-<sid>` | browser `dmr-br-<sid>` | relay `dmr-relay-<sid>` |
|---|---|---|---|
| `User` | `10001:10001` | the image's non-root user, numeric (image `USER node` [research: sandbox Q9a]; uid: **Probe:** P-SBX-18) | `65532:65532` |
| `ReadonlyRootfs` | true | true | true |
| `Tmpfs` | `/tmp` `rw,nosuid,nodev,size=1g`; `/home/agent` `rw,nosuid,nodev,size=256m` | `/tmp` `rw,nosuid,nodev,noexec,size=512m`; image home dir `rw,nosuid,nodev,size=256m`; `/run/daromadar` `rw,nosuid,nodev,noexec,size=64k,mode=0700,uid=<browser uid>` (proxy credential file, §14.1) | none |
| `CapDrop` / `CapAdd` | `["ALL"]` / none | `["ALL"]` / none | `["ALL"]` / none |
| `SecurityOpt` | `no-new-privileges:true` (runtime default seccomp) | `no-new-privileges:true`, `seccomp=<inline JSON §9.2>` | `no-new-privileges:true` |
| `Privileged`, `Devices`, `Binds` | false, none, none | false, none, none | false, none, none |
| `Mounts` | volume → `/workspace` (§12.2) | profile volume → `/profile` | none |
| `IpcMode` / `ShmSize` | `private` / default | `private` / 1 GiB (`sandbox.browser.shm_size`) — never `host` [research: sandbox Q3b] | `private` |
| `PidsLimit` | 256 | 512 | 32 |
| `Memory` = `MemorySwap` | 2 GiB | 2 GiB | 64 MiB |
| `NanoCpus` | 2e9 | 2e9 | 2.5e8 |
| `Init` | true (reaps zombies) | false (image entrypoint uses `tini -s` [research: sandbox Q3c]) | false |
| `NetworkMode` | `dmr-net-<sid>` | `dmr-net-<sid>` | `dmr-net-<sid>` + `connect_network(dmr-uplink)` before start |
| `PortBindings`, `PublishAllPorts` | none, false | none, false | none, false |
| `LogConfig.Type` | `none` | `none` (stdout carries MCP traffic) | `json-file`, `max-size=1m`, `max-file=1` |
| `OpenStdin`/`AttachStdin`/`StdinOnce`/`Tty` | false/false/false/false | true/true/false/false | false/false/false/false |
| `Env` | proxy vars below, `HOME=/home/agent`, `LANG=C.UTF-8`, `PATH=…` | none beyond image defaults (the proxy credential arrives on stdin at launch and lives only in `/run/daromadar`, §14.1; never in `Cmd` or `Env`) | `DAROMADAR_RELAY_ID`, `DAROMADAR_RELAY_TOKEN` |
| `Hostname` | `workspace` | `browser` | `relay` |
| `RestartPolicy` / `AutoRemove` | `no` / false | `no` / false | `no` / false |
| `Labels` | `daromadar.owner=<install_id>`, `daromadar.kind`, `daromadar.workspace`, `daromadar.run` (workspace), `daromadar.profile` (browser), `daromadar.sandbox`, `daromadar.spec=1` | same | same |

Workspace proxy environment (both cases, because tools differ in which they read):
`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `http_proxy`, `https_proxy`, `all_proxy` =
`http://<sandbox_id>:<token>@egress:3128`; `NO_PROXY=` and `no_proxy=` empty. The browser does not use environment
variables; its proxy is passed explicitly (§14.1) [research: sandbox Q3e].

The model can read these variables (`workspace_exec env`, `/proc/self/environ`), so the token they carry is
registered with the scrubber before the container is created (§12.4, SBX-12); printed proxy settings come back as
`http://<sandbox_id>:[REDACTED:ephemeral:proxy:<sandbox_id>]@egress:3128`. The token alone would let a process reach
the proxy only from inside that sandbox's network (the relay preamble and peer filter bind it, §5, §6.1), but it is
still a daromadar credential and must not reach transcripts, the vendor or telemetry (spec 14 INV-02).

Whether `LogConfig.Type = none` leaves attach streams working on Docker and Podman is **Probe:** P-SBX-11.
Before `create` and before every `exec`, all `Env` values are run through `tijori_core::Scrubber` detection against
the vault secrets; a hit aborts with `SecretInSandboxEnv` (SBX-11). The six proxy variables are set by the manager
itself and excluded from that check by name; an `ExecRequest.env` entry that names one of them, or `NO_PROXY` /
`no_proxy`, is refused with `SandboxError::ReservedEnv` (the model cannot redirect or disable the proxy settings per
exec). Volume sizes are not quota-limited by local volumes; the manager reads `GET /system/df`
every 10 minutes and notifies the owner above `sandbox.workspace.volume_warn` (default `"10GiB"`).

### 9.2 Browser seccomp profile

`containers/browser/seccomp.json` = Playwright's `seccomp_profile.json` (defaultAction `SCMP_ACT_ERRNO`; allows
`clone`, `setns`, `unshare` without `CAP_SYS_ADMIN` for Chromium's user-namespace sandbox) with the unconditional
`ptrace` allow (minKernel 4.8) removed [research: sandbox Q3a, Q3c]. A unit test loads the upstream file from
`testdata/` and asserts the transform removes exactly the `ptrace` rule. The JSON is embedded with `include_str!` and
passed inline as `seccomp=<json>` in `SecurityOpt`; inline passing on Podman's compat API is **Probe:** P-SBX-16.
Chromium still starting with `ptrace` removed is part of P-SBX-08.

### 9.3 Exec protocol (workspace commands, file operations, browser self-test)

1. `POST /containers/{id}/exec`: `AttachStdin = stdin.is_some()`, `AttachStdout = true`, `AttachStderr = true`,
   `Tty = false`, `Privileged = false`, `User = "10001:10001"` (workspace), `WorkingDir = cwd`, `Env`, `Cmd`:
   `["/usr/bin/timeout", "--signal=TERM", "--kill-after=<grace_s>s", "<timeout_s>s", …argv]` for workspace commands.
   GNU `timeout` signalling the child's process group and exiting 124 on timeout is **Probe:** P-SBX-14.
2. `POST /exec/{id}/start` with `Detach = false`, `Tty = false` (bollard `start_exec` → attached output stream + input
   writer).
3. If `stdin` is set: write it, then shut down the write half. Half-close behaviour on Docker, Colima and Podman is
   **Probe:** P-SBX-12 [research: sandbox open questions].
4. Read frames. With `Tty = false` the stream is multiplexed: `header := [8]byte{STREAM_TYPE, 0, 0, 0, SIZE1, SIZE2,
   SIZE3, SIZE4}`; bollard demultiplexes into `LogOutput::{StdOut, StdErr, StdIn, Console}` [research: sandbox Q2a].
   `Console` (TTY mode) → `UnexpectedTty`. Frames do not align with lines or messages; consumers reassemble.
5. Deadline = `timeout_ms + kill_grace_ms + 2000`. Capture up to `max_capture_bytes` per stream, keep draining (so the
   process never blocks on a full pipe) up to `max_drain_bytes`, then stop reading and treat as `OutputLimitKilled`.
6. After the stream ends or the deadline passes: `GET /exec/{id}/json` → `ExitCode`, `Running`. Exit 124 →
   `TimedOut`. If `Running` is still true after the deadline, the manager restarts the container (stop with 2 s grace,
   start) and returns `KilledByRestart`; tmpfs content is lost, volumes persist. A dropped stream with no exit code →
   `Lost`.
7. Raw bytes are returned to the caller; scrubbing happens in the dispatcher and untrusted wrapping in spec 16's
   shaper (per `workspace_trust`, §12.2) before anything reaches the model (brief §6.1 step 8). `Effect`-class callers map `Lost`/`KilledByRestart` to the ledger as
   `failed` with outcome text; a daemon crash mid-exec is `indeterminate` (brief §4).

### 9.4 Attach protocol (browser MCP server over container stdio)

1. Create with `OpenStdin = true`, `AttachStdin/Stdout/Stderr = true`, `StdinOnce = false`, `Tty = false`
   [research: sandbox Q2a].
2. `POST /containers/{id}/attach?stream=1&stdin=1&stdout=1&stderr=1&logs=0` BEFORE `start`, so no early output is lost
   [research: sandbox Q2a].
3. `start`. stdout carries newline-delimited JSON-RPC only; the MCP stdio rule is "Messages are delimited by newlines,
   and MUST NOT contain embedded newlines" and "The server MUST NOT write anything to its stdout that is not a valid MCP
   message" [research: mcp Q8a].
4. Line reassembly across frames with a 32 MiB maximum line (screenshots are base64); longer → `Protocol("line too
   long")`, session killed.
5. stderr → 64 KiB ring buffer, scrubbed on read, shown only in `daromadar sandbox status` diagnostics, never to the
   model.
6. Stream end while the container runs → session lost: stop + remove the container; the in-flight call fails with
   `BrowserSessionLost` (an `Effect` call in flight → `failed`, outcome unknown, surfaced to the model as "outcome
   unknown, check before repeating"). The next browser call recreates the container on the same profile volume.

### 9.5 Workspace file operations (OCI only)

The workspace tools reach the container through `WorkspaceHandle` (§12.1), which offers three primitives: `exec`
(§9.3), `read_file` and `write_file`. Spec 16 §9.5 owns the tool behaviour: path normalisation, line windowing, the
edit algorithm, and the argv and output parsers of `workspace_list_dir`, `workspace_glob` and `workspace_grep` (run
through `exec`). User-supplied values are passed only as separate argv elements, never interpolated into a shell
string (`workspace_exec` itself is `["/bin/sh", "-c", command]`, spec 16). The handle re-checks every path it receives
with spec 16's rule (absolute, lexically normal, equal to `/workspace` or under `/workspace/`, no NUL, ≤ 4096 bytes)
and refuses anything else with `SandboxError::Protocol("path")`. Symlinks are resolved inside the container: the
container filesystem is the boundary.

| primitive | argv | daemon-side processing |
|---|---|---|
| `read_file(path, max_bytes)` | `["/usr/bin/head", "-c", "<max_bytes + 1>", "--", path]` | `truncated` = more than `max_bytes` bytes arrived; bytes beyond `max_bytes` dropped |
| `write_file(path, bytes, create_dirs)` | `["/bin/sh", "-c", S, "sh", path]`, stdin = bytes, with S = `mkdir -p -- "$(dirname -- "$1")" && cat > "$1.dmr-tmp" && mv -f -- "$1.dmr-tmp" "$1"` (the `mkdir` clause only when `create_dirs`) | non-zero exit → `SandboxError::Api` with the exit code |

## 10. Seatbelt dev driver (`daromadar-sandbox::seatbelt`, macOS only)

A development convenience for running `workspace_exec` without Colima. It is weaker than containers, uses a deprecated
API ("sandbox-exec – execute within a sandbox (DEPRECATED)") and is the pattern Codex and Claude Code use (deny-default
SBPL profile, network only to a local proxy) [research: sandbox Q8].

- Enabled only by `sandbox.driver = "seatbelt"`; `#[cfg(target_os = "macos")]`. The console and `doctor` show a
  permanent "weaker sandbox" warning.
- Capabilities: `workspace_exec` only. Every other workspace tool and every browser tool returns
  `SandboxError::Unsupported { driver: "seatbelt", op }`. Chromium's own macOS sandbox nests poorly under Seatbelt
  [research: sandbox Q8].
- Layout: `<data>/seatbelt/<sandbox_id>/{workspace,home,tmp}`; removed when the run ends (run-scoped only; project
  volumes are not supported on this driver).
- Spawn (module `system`, `tokio::process::Command::new` allowed there): `/usr/bin/sandbox-exec -p <PROFILE>
  -D WORKSPACE=<abs> -D HOME_DIR=<abs> -D TMP_DIR=<abs> /bin/sh -c <command>` (`-p`, `-D key=value` per the local man
  page), `env_clear()`, then `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, `HOME`, `TMPDIR`, `LANG`, and the six proxy
  variables pointing at `http://<sandbox_id>:<token>@127.0.0.1:<egress.seatbelt_port>` (token registered with the
  scrubber as in §12.4). The port in the profile's `network-outbound` rule below is the same `egress.seatbelt_port`
  (a validated `u16` from config, substituted when the profile text is built; never model input).
  `process_group(0)`; on timeout the driver
  sends `TERM` then `KILL` to the group via `/bin/kill -s <SIG> -- -<pgid>` (no `unsafe`).
- Profile outline (SBPL; parameters via `(param "…")`, the form the system profiles in `/usr/share/sandbox` use; the
  network filter form `(remote ip "localhost:<port>")` also appears there):

```scheme
(version 1)
(deny default)
(allow process-fork)
(allow process-exec (subpath "/bin") (subpath "/usr/bin") (subpath "/usr/sbin") (subpath "/usr/libexec"))
(allow signal (target same-sandbox))
(allow sysctl-read)
(allow file-read* (literal "/") (subpath "/usr") (subpath "/bin") (subpath "/sbin") (subpath "/System")
                  (subpath "/Library/Developer/CommandLineTools") (subpath "/private/etc") (subpath "/dev"))
(allow file-read* file-write* (subpath (param "WORKSPACE")) (subpath (param "HOME_DIR")) (subpath (param "TMP_DIR")))
(allow file-write-data (literal "/dev/null"))
(allow network-outbound (remote ip "localhost:3129"))   ; 3129 = egress.seatbelt_port, substituted at build
```

  The user's real home directory is not readable. No DNS (the mDNSResponder socket is not allowed), so tools must use
  the proxy. The final allow list (mach services, `/opt/homebrew`, timezone data) is settled by **Probe:** P-SBX-17,
  which also confirms that a direct `curl https://example.com --noproxy '*'` and reading `~/.ssh` fail.

## 11. `MockSandboxDriver` (`daromadar-sandbox::mock`, also behind feature `mock` for other crates' tests)

```rust
pub struct MockSandboxDriver { /* Mutex<State>, Arc<dyn Clock> */ }
impl MockSandboxDriver {
    pub fn new(clock: Arc<dyn Clock>) -> Self;
    pub fn script_exec(&self, matcher: ArgvMatcher, script: MockExec);
    pub fn script_attach(&self, container_name: &str, transcript: McpTranscript); // scripted server lines
    pub fn fail_next(&self, op: MockOp, err: SandboxError);
    pub fn calls(&self) -> Vec<MockCall>;                    // every trait call with arguments, in order
    pub fn resources(&self) -> Vec<OwnedResource>;           // simulated containers/networks/volumes
}
pub struct MockExec {
    pub frames: Vec<(u64 /* delay ms */, StdioFrame)>,
    pub exit: Option<i64>,                                   // None = never exits (timeout tests)
    pub expect_stdin: Option<bytes::Bytes>,
    pub console_frame: bool,                                 // emit a TTY frame (protocol error test)
}
```

The mock runs `collect_output` (§8) over its scripted frames, applies `tokio::time::sleep` delays (deterministic under
paused time), emulates the in-container `timeout` (exit 124 when `exit = None` and the timeout elapses) and the restart
escalation, records `create` bodies for golden comparison, and keeps a simulated resource list for reaper tests.
`McpTranscript` fixtures come from probe P-SBX-07 recordings (`crates/daromadar-sandbox/testdata/probes/`).

## 12. Lifecycle (`daromadar-sandbox::manager::SandboxManager`)

### 12.1 Interfaces with the runtime

```rust
/// Implemented by SandboxManager. Called only by daromadar-daemon's implementation of the runtime's
/// `RunLifecycle` port (spec 12 §17.3), which maps `AttemptRef { workspace_id, run_id, turn_id, attempt }` to
/// `RunHolder { run_id, op: HolderOp::Turn { turn_id, attempt } }` and a post-turn `exec:{id}` step to
/// `RunHolder { run_id, op: HolderOp::Exec { call_id } }`. The runtime never names this trait.
#[async_trait::async_trait]
pub trait SandboxLifecycle: Send + Sync {
    async fn on_turn_end(&self, holder: &RunHolder);     // attempt ended or lease lost: revoke, close, drain, release
    /// Post-turn `exec:{id}` finished: release its locks, clear its holders (same four steps as on_turn_end).
    async fn on_exec_end(&self, holder: &RunHolder);
    async fn on_run_parked(&self, run: RunId);           // run entered waiting_* / sleeping: start idle-stop timers
    async fn on_run_terminal(&self, run: RunId);         // completed / failed / cancelled: remove run-scoped resources
}

impl SandboxLifecycle for SandboxManager { /* … */ }
impl SandboxManager {
    pub fn new(driver: Arc<dyn SandboxDriver>, registry: Arc<SandboxRegistry>, locks: SandboxLocks,
               trust: Arc<dyn SandboxTrustStore>, scrubber: tijori_core::Scrubber, clock: Arc<dyn Clock>,
               entropy: Arc<dyn Entropy>, ids: Arc<dyn IdGen>, cfg: SandboxConfig) -> Self;
    pub async fn workspace(&self, ws: WorkspaceId, holder: &RunHolder, vol: VolumeChoice, run_taint: TaintSet)
        -> Result<WorkspaceHandle, SandboxError>;                    // §12.2 trust rules run here
    /// Spec 16 §9.5 and spec 07 §10.1 call this (resolution A8); it lives here, not on SandboxDriver.
    pub async fn workspace_trust(&self, ws: WorkspaceId, run: RunId) -> Result<WorkspaceTrust, SandboxError>;
    /// Pure: `Project(p)` → `Some("dmr-proj-<ws>-<p>")`, `Run` → None (run volumes need no record). Spec 16's
    /// `ToolRegistry::volume_mark` uses it to name the volume the dispatcher marks (§12.2).
    pub fn volume_name(ws: WorkspaceId, vol: &VolumeChoice) -> Option<String>;
    pub async fn browser(&self, ws: WorkspaceId, profile: &ProfileName, holder: &RunHolder) -> Result<BrowserSessionHandle, SandboxError>;
    /// `daromadar sandbox volume mark-trusted <project>` (spec 09; re-auth there), §12.2.
    pub async fn mark_volume_trusted(&self, ws: WorkspaceId, project: &ProjectName, by: ActorId, via: ClearVia)
        -> Result<(), SandboxError>;
    pub async fn reap_orphans(&self) -> Result<ReapReport, SandboxError>;
    pub async fn status(&self) -> SandboxStatus;
}
pub enum VolumeChoice { Run, Project(ProjectName) }       // ProjectName/ProfileName: ^[a-z0-9][a-z0-9_-]{0,62}$

/// The workspace tools' surface (spec 16 §9.5). Taking a handle sets the sandbox holder (§12.4). Every operation of
/// a `WorkspaceHandle` or `BrowserSessionHandle` takes an `OpGuard` counted per holder for its whole duration, and
/// fails with `SandboxError::HolderRevoked` once its holder is revoked.
impl WorkspaceHandle {
    pub async fn exec(&self, req: ExecRequest) -> Result<ExecOutcome, SandboxError>;                  // §9.3
    pub async fn read_file(&self, path: &str, max_bytes: u64) -> Result<Captured, SandboxError>;      // §9.5
    pub async fn write_file(&self, path: &str, bytes: bytes::Bytes, create_dirs: bool) -> Result<(), SandboxError>;
}
```

`daromadar-tools` holds `Arc<SandboxManager>` (spec 16 `ToolServices.sandbox`), not a bare `SandboxDriver`: the driver
has no registry, holders, locks or volume trust state. The daemon's `RunLifecycle` implementation calls the hooks at
the points spec 12 §17.3 lists: `on_turn_end` at §4.2 step 10 (attempt finished), at §4.3 when the gate closed
after lease loss or a panic of the attempt task (before the re-run step waits for the handlers), and at §10.1 steps 3
and 4a (an earlier attempt abandoned, or finished before its step committed); `on_exec_end` when a post-turn `exec:{id}`
step returns; `on_run_parked` on every §3.2 transition into `waiting_approval`, `waiting_user`, `waiting_quota`,
`waiting_unseal` or `sleeping`; `on_run_terminal` at `finish:{n}` and on §16 cancellation. A missed call is harmless for
safety: without a holder the proxy refuses traffic (SBX-3), idle timers stop containers, and the periodic reaper (§12.5)
removes resources of terminal runs.

**Ending a holder.** `on_turn_end(holder)` and `on_exec_end(holder)` run four ordered steps and are idempotent:
1. Mark the holder revoked, so later `WorkspaceHandle` / `BrowserSessionHandle` operations by it, and taking a new
   handle with it, fail with
   `SandboxError::HolderRevoked`; and `locks.revoke(holder)`, so that no handler of it that still waits for a lock gets
   one after step 4.
2. `registry.set_holder(sid, None)` for each sandbox it holds, which revokes its lease and closes its tunnels and
   in-flight absolute-form requests (§6.1, §6.2).
3. Wait until that holder's `OpGuard` count reaches 0, at most `sandbox.drain_timeout` (default `"30s"`). On timeout,
   terminate: a workspace exec is killed by restarting the container (§9.3 step 6); a browser session is stopped and
   removed through §9.4 step 6, so the in-flight call ends `BrowserSessionLost`.
4. Only then `locks.release_all(holder)`, which hands the locks to waiters.

**Locks (in-process).** There is one `daromadar serve` per user (brief §1), and no sandbox survives a daemon restart
(§12.5), so sandbox locks are an in-process structure in `daromadar-sandbox` (module `locks`), not zaamin keyed
locks. zaamin locks are workflow-context operations (spec 01: `ctx.lock`/`ctx.unlock`), cannot be taken from inside a
step closure such as `turn:{n}` or `exec:{id}`, park the run on contention instead of timing out, and have no external
acquire API; none of that fits a lock that a tool handler takes inside a turn.

```rust
pub struct SandboxLocks { /* tokio::sync::Mutex<HashMap<LockKey, LockState>> */ }
// The table also keeps the revoked holders; they are checked and set under the same mutex.
struct LockState { holder: RunHolder, waiters: std::collections::VecDeque<(RunHolder, tokio::sync::oneshot::Sender<()>)> }
pub struct LockKey(String);   // "sandbox:browser:<workspace_id>:<profile>" | "sandbox:project:<workspace_id>:<project>"

impl SandboxLocks {
    pub fn new() -> Self;
    /// Re-entrant for the same holder. FIFO among waiters. Waits at most `wait_ms` (tokio::time::timeout),
    /// then Err(LockBusy { key, held_by }) without side effects. A revoked holder gets Err(HolderRevoked), also when
    /// it is revoked while it waits or already holds the key.
    pub async fn acquire(&self, key: &LockKey, holder: &RunHolder, wait_ms: u64) -> Result<(), SandboxError>;
    pub async fn release(&self, key: &LockKey, holder: &RunHolder);      // hands the lock to the next live waiter
    /// on_turn_end / on_exec_end step 1: removes the holder's queued waiters (they fail HolderRevoked) and refuses its
    /// later acquires. Locks it already holds stay held until release_all. Idempotent.
    pub async fn revoke(&self, holder: &RunHolder);
    pub async fn release_all(&self, holder: &RunHolder) -> Vec<LockKey>;  // on_turn_end / on_exec_end step 4
    pub async fn snapshot(&self) -> Vec<(LockKey, RunHolder, usize /* waiters */)>;   // `sandbox status`
}
```

Rules:
- A lock is held for at most one holder operation (a turn attempt or a post-turn `exec:{id}`): acquired on the first
  use of the browser profile or project volume inside it, released by `on_turn_end` / `on_exec_end` (§12.1 "Ending a
  holder", step 4). Run-scoped volumes need no lock.
- `HolderOp::Exec` and `HolderOp::Turn` holders of the same run are distinct holders under the normal FIFO.
- A waiter whose oneshot receiver was dropped (its call was cancelled) is skipped on hand-over, and so is a waiter of a
  revoked holder. A lock handed over before the revocation is held, so step 4 releases it.
- If the lock is held by an earlier attempt of the same run and turn, the requester runs that holder's `on_turn_end`
  (revoke, close, drain or terminate) and only then takes the lock; it never takes over while the earlier holder's
  `OpGuard`s are live.
- The lock table is lost on restart. That is safe: the reaper removes every owned container at boot before any run
  resumes (§12.5), so no stale holder can still act on a sandbox.
- CLI commands that touch sandboxes (`sandbox status`, `sandbox volume rm`, `sandbox volume mark-trusted`,
  `sandbox browser reset`, spec 09) go through the daemon's local API and take the same lock (busy → spec 09's
  `resource_in_use`). With the daemon stopped no run can act on a sandbox (the proxy is down; orphans are reaped at
  the next boot), so `sandbox volume rm` talks to the runtime API directly and fails if an orphan container still
  mounts the volume. No PostgreSQL advisory lock is used.
- Busy: the tool fails with `LockBusy` naming the holder run after `sandbox.lock_wait` (default `"10s"`).
- `SandboxLocks` is a concrete struct, private to the sandbox manager's composition; no crate outside
  `daromadar-sandbox` implements or calls it (the daemon constructs it and passes it to `SandboxManager::new`).

### 12.2 Volumes

| choice | volume name | lifetime | lock |
|---|---|---|---|
| `Run` (default) | `dmr-ws-<run_id>` | removed when the run is terminal | none |
| `Project(p)` | `dmr-proj-<workspace_id>-<p>` | persistent; `daromadar sandbox volume rm` (spec 09) | `sandbox:project:…` |
| browser profile `p` | `dmr-prof-<workspace_id>-<p>` | persistent; holds cookies and logged-in sessions — secret-bearing [consult: codex Q9]; removed by `daromadar sandbox browser reset <p>` (spec 09) | `sandbox:browser:…` |

The workspace image creates `/workspace` owned by 10001 so a fresh named volume inherits that ownership: **Probe:**
P-SBX-13. Profiles named `ephemeral` use `--isolated` instead of a volume (§14.1). Browser profile volumes are
unencrypted at rest in the runtime's volume store in v1 (accepted residual risk, resolution B9, recorded in spec 14);
the mitigation is the reset command and the `ephemeral` profile.

**Project-volume trust record (SBX-13).** A project volume outlives the run that wrote it. Without a record, a
tainted run (browser-tainted, or one whose container fetched files) could write attacker text into
`dmr-proj-<ws>-<p>`, and a later clean run would read it unwrapped and stay untainted — free to open new hosts and
exec without step-up. Spec 14 decision 2 / INV-10 require `FILE_FROM_NETWORK` for "workspace files written by
tainted runs or fetched from the network". Therefore every project volume has a durable taint record:

```rust
/// Implemented by daromadar-daemon over ControlStore (spec 13 table `daromadar.sandbox_volumes`, §6.9 there;
/// `VolumeTrustStore`, `RunStore`). Called only by SandboxManager. All writes are durable when they return Ok.
#[async_trait::async_trait]
pub trait SandboxTrustStore: Send + Sync {
    async fn volume_taint(&self, ws: WorkspaceId, volume: &str) -> Result<TaintSet, SandboxError>;
    /// Extends the run's taint (only grows; spec 07 §10.2 ordering).
    async fn taint_run(&self, run: RunId, bits: TaintSet) -> Result<(), SandboxError>;
    /// Deletes the record together with the volume (`sandbox volume rm`).
    async fn forget_volume(&self, ws: WorkspaceId, volume: &str) -> Result<(), SandboxError>;
    /// `sandbox volume mark-trusted` (spec 13 `VolumeTrustStore::mark_volume_trusted`): taint → 0, sets
    /// `marked_trusted_*`, appends spec 08's `sandbox.volume_marked_trusted`, in ONE transaction; `by` must be the
    /// enabled owner. Owner re-auth is checked by spec 09 before the call.
    async fn mark_volume_trusted(&self, ws: WorkspaceId, volume: &str, by: ActorId, via: ClearVia)
        -> Result<(), SandboxError>;
    /// false for a terminal or unknown run (reaper, §12.5).
    async fn run_is_active(&self, run: RunId) -> Result<bool, SandboxError>;
}
pub enum ClearVia { Console, Cli, Api }      // spec 08 `sandbox.volume_marked_trusted.via`
pub struct WorkspaceTrust { pub network_touched: bool, pub volume_taint: TaintSet }
impl WorkspaceTrust { pub fn untrusted(&self) -> bool { self.network_touched || !self.volume_taint.is_empty() } }
```

The daemon's implementation maps each method onto spec 13's `ControlStore` (this table replaces the one formerly in
spec 12 §17.4):

| `SandboxTrustStore` method | spec 13 call | notes |
|---|---|---|
| `volume_taint` | `VolumeTrustStore::volume_trust` | |
| `taint_run` | `RunStore::add_run_taint` | |
| `forget_volume` | `VolumeTrustStore::forget_volume` | |
| `mark_volume_trusted` | `VolumeTrustStore::mark_volume_trusted` | appends `sandbox.volume_marked_trusted { via }` in the same transaction; a non-owner `by` → `SandboxError::Forbidden` (not `TrustStore`) |
| `run_is_active` | `RunStore::run` | false for a terminal or unknown run |

Store errors → `SandboxError::TrustStore(<method name>)` (e.g. `TrustStore("taint_run")`); the store's error text is
never copied.

The record is spec 13's `daromadar.sandbox_volumes` (§6.9 there: `taint` only grows except the owner clear to 0;
the row is deleted only by `forget_volume` with the volume). It lives in PostgreSQL only; volume labels are written
at creation and are not used for trust.

Rules (each durable BEFORE the effect):

| when | action | by |
|---|---|---|
| `workspace(…, Project(p), run_taint)` with the volume's record non-empty | `taint_run(run, FILE_FROM_NETWORK)` before the handle is returned, i.e. before any exec or file read on the volume, because an exec can run attacker-written scripts even before the model reads a file | `SandboxManager` |
| `workspace_write_file`, `workspace_edit_file` or `workspace_exec` on a project volume while the run's taint is non-empty | union the run's taint into the volume record in the same transaction that commits the call's `executing` marker (spec 16 `ToolRegistry::volume_mark` names the volume via `SandboxManager::volume_name`; spec 13 `transition_call`) | dispatcher (spec 12) |
| first allowed proxy connection of the workspace container (§6.6 `before_first_byte`) | union `FILE_FROM_NETWORK` into the volume record in the same transaction as the run taint | the runtime's `ConnectAuthorizer` |

`workspace_trust(ws, run)` returns `network_touched` (the egress proxy allowed any connection from this run's
workspace container) and the current `volume_taint`. Spec 16 §9.5 wraps the content fields of every workspace tool
result as untrusted and adds `FILE_FROM_NETWORK` to the result taint when `untrusted()` is true. Run volumes need no
record: they die with the run, whose own taint already covers them.

Clearing a record (resolution B9): `daromadar sandbox volume mark-trusted <project>` (spec 09; owner re-auth) calls
`SandboxManager::mark_volume_trusted`, which takes the project lock (busy → `LockBusy`, spec 09 `resource_in_use`)
and calls `SandboxTrustStore::mark_volume_trusted`, which appends `sandbox.volume_marked_trusted` (spec 08 §4.9
payload `volume_name`, `previous_taint_bits`, `last_tainted_by_run_id?`, `via`) in the clearing transaction. Runs
that already gained `FILE_FROM_NETWORK` from the volume
keep it (taint only grows); the next run that mounts the volume starts clean unless a tainted write marks it again.
`sandbox volume rm` removes the volume and its record.

### 12.3 Sandbox state machine (one per container; workspace and browser)

| state | event | next | action |
|---|---|---|---|
| `Absent` | first use | `Creating` | mint tokens → register them with the scrubber (§12.4) → ensure network → relay (create, connect uplink, start) → volume (project: §12.2 trust rule) → container create → (browser: attach) → start → register credentials |
| `Creating` | error | `Absent` | remove partial resources, error to caller |
| `Creating` | started (+ browser self-test §14.6 passed) | `Running` | |
| `Running` | idle ≥ `idle_stop_after` and no lock holder | `Stopped` | stop container (relay keeps running) |
| `Running` | exec stuck past deadline | `Running` | restart (§9.3 step 6) |
| `Running` / `Stopped` | run terminal (workspace) | `Removing` | |
| `Stopped` | use | `Running` | start (browser: re-attach before start, new MCP session) |
| `Running` | attach stream lost (browser) | `Removing` | §9.4 step 6 |
| `Removing` | done | `Absent` | remove container, relay, network; unregister credentials and `remove_ephemeral` their scrub patterns; run-scoped volume if run terminal |
| any | daemon start | `Absent` | reaper (§12.5) |

Defaults: `sandbox.workspace.idle_stop_after = "10m"`, `sandbox.browser.idle_stop_after = "15m"`.

### 12.4 Credentials and holders

On `Creating` the manager mints sandbox and relay tokens (§6.1), stores their hashes in `SandboxRegistry`, and passes
the plaintext only into the container spec. Before the container spec is built it registers each token with the vault
scrubber (spec 04 §12.1):

```rust
let sb  = scrubber.register_ephemeral(&format!("proxy:{sandbox_id}"), sandbox_token.clone(), i64::MAX);
let rel = scrubber.register_ephemeral(&format!("proxy-relay:{relay_id}"), relay_token.clone(), i64::MAX);
// kept in the registry entry; `remove_ephemeral(sb)` / `remove_ephemeral(rel)` on unregister (§12.3 Removing, reaper)
```

The tokens are 43-character base64url strings, above the scrubber's 8-byte minimum; the raw pattern also matches
inside the `http://<id>:<token>@egress:3128` URL form, and the base64 alignment variants match the
`Proxy-Authorization: Basic base64(<id>:<token>)` form. Expiry is explicit removal rather than a clock deadline,
because the container lifetime is not known at creation; a restart drops every ephemeral pattern together with every
container (§12.5). The same registration applies to Seatbelt sandboxes.

On lock acquire (browser, project volume) or on the first workspace use by the operation's holder (run volume; a turn
attempt or a post-turn `exec:{id}`) it calls `registry.set_holder(sid, Some(holder))`; `on_turn_end` / `on_exec_end`
clear it as §12.1 "Ending a holder" states (revoke, close, drain, then release). The workspace container of a run is
held by that run whenever one of its holder operations is active.

### 12.5 Orphan reaping

At daemon start, before preflight: list containers, networks and volumes labelled `daromadar.owner=<install_id>`
(install id = UUID in `<data>/install-id`):
- every owned container (workspace, browser, relay) → stop (2 s) and remove; no container survives a daemon restart, so
  no stale credentials exist;
- every `dmr-net-*` network → remove; `dmr-uplink` is kept unless its options differ from §3.5 (then recreated);
- `dmr-ws-<run_id>` volumes whose run is terminal or unknown (`SandboxTrustStore::run_is_active` = false) → remove;
  project and profile volumes are kept.
A periodic reaper (every 10 min) repeats the volume and container rules for runs that ended while removal failed.
Resources without the owner label are never touched.

## 13. Images (Dockerfile outlines)

Images are built by the operator from `containers/` (spec 10 gives the commands); the daemon never builds images. Each
image is pinned in `daromadar.toml` by tag and local image id (`sandbox.images.<role> = { tag, id = "sha256:…" }`) and
verified at preflight. Base images are pinned by digest; `<DIGEST>` placeholders are filled at build step P.

### 13.1 Workspace

```dockerfile
FROM ubuntu:24.04@sha256:<DIGEST>
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates coreutils findutils grep sed bash git curl jq ripgrep python3 python3-venv tini \
    && rm -rf /var/lib/apt/lists/*
RUN groupadd -g 10001 agent && useradd -u 10001 -g 10001 -d /home/agent -s /bin/bash agent \
    && mkdir -p /workspace /home/agent && chown 10001:10001 /workspace /home/agent
USER 10001:10001
WORKDIR /workspace
ENTRYPOINT ["/bin/sleep", "infinity"]     # idle main process; work happens through exec
```

No `sudo`, no package manager usable at runtime (read-only rootfs). Tools that need network use the proxy variables.

### 13.2 Browser

```dockerfile
FROM mcr.microsoft.com/playwright/mcp:v0.0.86@sha256:<DIGEST>
# Upstream ENTRYPOINT is tini … node /app/cli.js --headless --browser chromium --no-sandbox [research: sandbox Q3c, Q9a]
COPY --chmod=0555 dmr-launch /usr/local/bin/dmr-launch   # §14.1 credential launcher
ENTRYPOINT ["/usr/bin/tini", "-s", "--"]
CMD ["node", "/app/cli.js"]                # replaced by the daemon (§14.1); --no-sandbox is never passed
```

`containers/browser/dmr-launch` (used only with `egress.browser_identity = "basic+relay"`, §14.1):

```sh
#!/bin/sh
set -eu
umask 077
IFS= read -r line                                  # first stdin line from the bridge: the credential document
printf '%s\n' "$line" > /run/daromadar/proxy.json  # tmpfs, 0600, browser uid (§9.1)
unset line
exec node /app/cli.js "$@"                         # stdin continues as the MCP channel
```

`@playwright/mcp` 0.0.86 is Apache-2.0, depends on `playwright` `1.66.0-alpha-2026-11-18`, and its image supports
headless Chromium only [research: sandbox Q9a]. It is pre-1.0 with tool and flag churn, hence the exact pin, the schema
fingerprint (§14.2) and the probes. Paths `/usr/bin/tini`, `/bin/sh` and `/app/cli.js` and the user are **Probe:**
P-SBX-18.
Playwright's own guidance: "It is not recommended to use this Docker image to visit untrusted websites" and the MCP
README: "Playwright MCP is **not** a security boundary" [research: sandbox Q3a, Q9a]; the boundary is the container,
the seccomp profile, the Chromium sandbox and the proxy.

### 13.3 Relay

```dockerfile
FROM rust:<pinned>@sha256:<DIGEST> AS build
WORKDIR /src
COPY . .
RUN rustup target add <arch>-unknown-linux-musl \
 && cargo build --release --locked -p daromadar-relay --target <arch>-unknown-linux-musl
FROM scratch
COPY --from=build /src/target/<arch>-unknown-linux-musl/release/daromadar-relay /daromadar-relay
USER 65532:65532
ENTRYPOINT ["/daromadar-relay"]
```

`<arch>` = `x86_64` or `aarch64`, matching the VM/host. No shell, no libc, no CA store.

## 14. Playwright MCP bridge (`daromadar-sandbox::playwright`)

The official `@playwright/mcp` server runs inside the browser container; the daemon is its MCP client over container
stdio and the policy proxy between the model and it [research: sandbox Q9e]. The model never talks to the server.

### 14.1 Server launch flags

Passed as `Cmd` at create time (flag names from [research: sandbox Q9b]). `Cmd` is `["/usr/local/bin/dmr-launch",
<flags>]` when `egress.browser_identity = "basic+relay"` and `["node", "/app/cli.js", <flags>]` when it is `"relay"`.
No credential ever appears in `Cmd`, `Env` or a process argv (spec 14 INV-19; resolution B8).

Credential delivery (`basic+relay` only): after `attach` and `start` (§9.4), the bridge writes one line to the
container's stdin before `initialize`: a JSON document holding the proxy username (`sandbox_id`) and password (the
token) in the form the server's separate credential option reads; `dmr-launch` stores it in
`/run/daromadar/proxy.json` (0600, tmpfs) and passes its path with that option. Which option the pinned server
offers for proxy credentials apart from `--proxy-server` userinfo, and the document's exact shape, are **Probe:**
P-SBX-06. If the probe finds none, `egress.browser_identity` must be `"relay"`: no credential file, no launcher, and
the proxy identifies the browser by its relay alone (§6.1). The line is never logged and the bridge registers the
token with the scrubber before sending it (§12.4).

| flag | value | why |
|---|---|---|
| `--headless` | | image supports headless only |
| `--browser` | `chromium` | |
| `--sandbox` | | Playwright turns the Chromium sandbox off by default ("Defaults to `false`") [research: sandbox Q3c] |
| `--proxy-server` | `http://egress:3128` (host:port only, no userinfo) | explicit proxy, not env vars [research: sandbox Q3e] |
| credential option | path `/run/daromadar/proxy.json` (`basic+relay` only) | **Probe:** P-SBX-06 names the option |
| `--user-data-dir` | `/profile/chromium` | persistent profile on the profile volume; `--isolated` instead for profile `ephemeral` |
| `--output-dir` | `/tmp/mcp-output` | tmpfs; never exported |
| `--block-service-workers` | | service workers outlive pages and fetch on their own [consult: codex Q14] |
| `--codegen` | `none` | reduces the generated-code section (still stripped in §14.4) |
| `--image-responses` | `allow` | needed for `browser_screenshot` |
| `--timeout-action` / `--timeout-navigation` | `5000` / `60000` | upstream defaults, set explicitly |
| `--viewport-size` | `1280x800` | bounds screenshot size; flag existence **Probe:** P-SBX-10 |

Never passed: `--no-sandbox`, `--caps` (so no vision, pdf, devtools/tracing/video tool groups), `--save-session`,
`--secrets`, `--storage-state`, `--allow-unrestricted-file-access`, `--grant-permissions`, `--ignore-https-errors`,
`--cdp-endpoint`, `--port`/`--host` (stdio only), `--shared-browser-context`, `--init-script`/`--init-page`,
`--allowed-origins`/`--blocked-origins` (documented as "*does not* serve as a security boundary and *does not* affect
redirects" — the proxy enforces instead). There is no `--save-trace` flag; tracing exists only as devtools tools
[research: sandbox Q9b]. Config validation rejects any attempt to add these through `sandbox.browser.extra_args`.

### 14.2 MCP client

A minimal hand-written client (`mcp_client.rs`) over the `StdioChannel`, legacy lifecycle:

1. `initialize` with `protocolVersion` = the newest legacy revision we support (`2025-11-25`), `capabilities = {}`,
   `clientInfo = {name: "daromadar", version}`; accept a server answer in {`2025-03-26`, `2025-06-18`, `2025-11-25`}.
   The revision the pinned server actually negotiates is **Probe:** P-SBX-07.
2. `notifications/initialized`.
3. `tools/list` (follow `nextCursor`). Compute `schema_sha256` = SHA-256 over the canonical JSON (sorted keys) of the
   `name` + `inputSchema` of every tool in the §14.3 mapping. Mismatch with `sandbox.browser.expected_schema_sha256`
   (recorded by P-SBX-07 for the pinned image) → `McpSchemaMismatch`, session refused (fail closed).
   `sandbox.browser.allow_schema_drift = true` downgrades this to a warning for development only.
4. `tools/call`: one in flight per session (a mutex; page state is shared). Integer request ids. Per-call timeout:
   navigation 75 s, others 30 s. On timeout send `notifications/cancelled {requestId, reason}`; if no response within
   5 s, kill the session.
5. Server-to-client requests (`roots/list`, `sampling/createMessage`, `elicitation/create`, anything else): reply
   JSON-RPC error `-32601`. `notifications/tools/list_changed` → re-list and re-fingerprint; mismatch kills the session.
   Other notifications are dropped.
6. Logging: method names, ids, durations and sizes only; params and results are never logged. Calls issued by
   `browser_fill_secret` are flagged `LogPolicy::Silent` (not even sizes).

### 14.3 Tool mapping and blocked tools

The bridge maps our tools (brief §5, schemas in spec 16) to server tools. Parameter names follow the server's
`inputSchema` (e.g. `browser_type` takes `element`, `target`, `text`, `submit`, `slowly` [research: sandbox Q9c]);
the fingerprint in §14.2 pins them.

| our tool | server tool | bridge notes |
|---|---|---|
| `browser_navigate` | `browser_navigate` | URL scheme `http`/`https` only; `file:`, `chrome:`, `javascript:`, `data:` refused |
| `browser_snapshot` | `browser_snapshot` | ARIA snapshot, AI mode (§14.4) |
| `browser_click` | `browser_click` | target = ref from the latest snapshot |
| `browser_type` | `browser_type` | plain text only; rejected if the text contains an active secret (scrubber detection) |
| `browser_select_option` | `browser_select_option` | |
| `browser_press_key` | `browser_press_key` | |
| `browser_wait_for` | `browser_wait_for` | time capped at 30 s |
| `browser_tabs` | `browser_tabs` | actions `list`, `select`, `close` only |
| `browser_back` | `browser_navigate_back` | |
| `browser_screenshot` | `browser_take_screenshot` | JPEG if the schema allows a type (**Probe:** P-SBX-10); raw intake cap `sandbox.browser.max_screenshot_size` (`"1536KiB"`), before spec 16 §6.5 re-encodes to its model-facing cap `tools.screenshot.max_size` (`"800KiB"`); refused for the rest of a session that has had a fill (§14.5) |
| `browser_fill_secret` | daemon procedure §14.5 | uses `browser_evaluate` (fixed inspector v3, the guarded submit script, the field-clear script) and `browser_type { submit: false }` daemon-side |

The bridge is exposed to `daromadar-tools` (spec 16 `ToolServices.browser`) as:

```rust
/// Which browser session a call addresses. The bridge opens/locks it through SandboxManager::browser (§12.1).
pub struct BrowserScope { pub workspace_id: WorkspaceId, pub holder: RunHolder, pub profile: ProfileName }

#[async_trait::async_trait]
pub trait PlaywrightBridge: Send + Sync {
    /// One mapped tool call (rows above), post-processed per §14.4.
    async fn call(&self, s: &BrowserScope, op: BrowserOp) -> Result<BrowserToolResult, SandboxError>;
    async fn page_state(&self, s: &BrowserScope) -> Result<PageState, SandboxError>;
    async fn frame_origin(&self, s: &BrowserScope, r: &ElementRef) -> Result<String, SandboxError>;
    /// Origin of the entry before the current one in the bridge's observed per-tab history, or None when unknown.
    async fn back_target(&self, s: &BrowserScope) -> Result<Option<String>, SandboxError>;
    /// Origin of the frame that holds keyboard focus (focused-frame script, §14.5), or None when the focus chain
    /// reaches a cross-origin frame.
    async fn focused_frame_origin(&self, s: &BrowserScope) -> Result<Option<String>, SandboxError>;
    /// Runs the fixed inspector v3 (§14.5) on `r`; builds the binding and the tijori fill target.
    async fn inspect_field(&self, s: &BrowserScope, r: &ElementRef, role: tijori_core::FieldRole)
        -> Result<FieldInspection, SandboxError>;
    /// Daemon-only (LogPolicy::Silent): re-inspects and compares with `expect`, types `value` into `r` with
    /// `submit: false`, re-inspects, and only when `submit` sends the guarded submit script (§14.5 step 6); discards
    /// every server response. Called only from inside the tijori sink closure (spec 16
    /// `VaultAccess::with_browser_fill`).
    async fn fill_secret(&self, s: &BrowserScope, r: &ElementRef, expect: &BrowserSecretBinding,
                         value: &[u8], submit: bool) -> Result<FillReport, SandboxError>;
}
pub enum BrowserOp {                    // one variant per spec 16 §9.4 bridge operation
    Navigate { url: url::Url }, Snapshot,
    Click { r: ElementRef, element: String, button: Option<String>, double: bool },
    TypeText { r: ElementRef, element: String, text: String, submit: bool, slowly: bool },
    Select { r: ElementRef, element: String, values: Vec<String> },
    PressKey { key: String },
    WaitFor { text: Option<String>, text_gone: Option<String>, time_ms: Option<u64> },
    Tabs { action: TabAction, index: Option<u32> },     // TabAction::{List, Select, Close}
    Back,
    Screenshot { full_page: bool, r: Option<ElementRef> },
}
/// Spec 16 §9.4's shape. `document_id` per B13 (§14.5).
pub struct PageState { pub url: String, pub title: String, pub tab_index: u32, pub document_id: String,
                       pub snapshot: Option<String> }
pub struct ElementRef(String);          // spec 16 pattern ^(f[0-9]+)?e[0-9]+$
```

`BrowserScope.profile` is the run's browser profile (default `"default"`; `"ephemeral"` uses `--isolated`).

**Per-tab history (`back_target`).** The bridge keeps, per tab, a list of the top-level URLs it has observed (each
`Navigate`, and each server result or bridge operation showing a page URL different from the last one seen for that
tab, the same observations that bump `document_id`, §14.5). A successful `Back` pops one entry. The list is marked
`uncertain` (`back_target` returns None) when the tab was opened by the page, after a tab-index shift, or after any
`Back` whose resulting URL was not the popped entry. Entries a page creates with no bridge result in between
(pushState, script navigation) are not observable, so `back_target` is a prediction that the handler checks after the
call (spec 16 §9.4).

Daemon-only server tools: `browser_evaluate` (fixed scripts in §14.5 only: the field inspector v3, the guarded submit
script, the field-clear script and the focused-frame script), `browser_handle_dialog` (dialogs are
dismissed automatically and reported in the result text), `browser_close` (teardown). Never called by anyone:
`browser_run_code_unsafe` ("RCE-equivalent"), `browser_file_upload`, `browser_fill_form`, `browser_drag`,
`browser_drop`, `browser_hover`, `browser_resize`, `browser_emulate_media`, `browser_console_messages`,
`browser_network_request(s)`, `browser_find`, and every storage/cookie, network-routing, devtools, vision, pdf and
testing tool [research: sandbox Q9c]. Unknown tool names from `tools/list` are ignored and counted.

### 14.4 Result post-processing (every server result, in order)

1. Content items: keep `text` and `image` (PNG/JPEG); drop everything else (resource links, embedded resources).
2. Text sections: the server returns markdown sections such as "Ran Playwright code" and a page snapshot [research:
   sandbox Q9c]. Keep only an allowlist of section headings (page URL/title, open tabs, snapshot, modal state, result,
   error); drop "Ran Playwright code" (it echoes literal typed text [research: sandbox Q9c]), console messages, and every
   unknown section (counted). Exact headings are pinned by P-SBX-07 fixtures.
3. Redact: run the vault `Scrubber` stream (every active vault secret and ephemeral pattern) over the remaining text,
   then the session's `ScopedScrubber` (§14.5 step 6), which holds the short values typed in an open fill window.
   Snapshots include input values, password fields included [research: sandbox Q4c].
4. Return `BrowserToolResult { origin, title, untrusted_text, images, notes }` to the tool handler, unwrapped. The
   result is stored unwrapped with its trust (spec 12); spec 16's shaper applies the untrusted wrapper on the way out,
   with spec 16 §6.3's markers (`<untrusted source="browser" nonce="…">` … `</untrusted nonce="…">`) and a fresh
   16-byte (128-bit) nonce from `Entropy` per result; a body occurrence of the closing marker is escaped there. The
   dispatcher applies the 50,000-character limit (spill to artifact) and extends run taint with `BROWSER | WEB`
   (spec 07 §10.1; brief §6.1 step 8).
5. Snapshot semantics stated to the model and in docs: AI mode emits `[ref=eN]` refs valid until the page changes
   [research: sandbox Q4a]; it drops `display:none` / `visibility:hidden` content, but it **includes** aria-hidden yet
   visible elements and all visually concealed text (opacity 0, off-screen, clipped, 1 px, same colour as background)
   [research: sandbox Q4c]. Snapshots do not strip prompt-injection text; all of it is untrusted data.

### 14.5 `browser_fill_secret`

Arguments (spec 16 §5.4.17 owns the schema and names): `ref`, `element`, `handle`, `component`
(`secret` | `username` | `totp`, default `secret`), `submit` (bool, default false). Mapping to tijori:

| `component` | `tijori_core::FieldRole` | sink | delivered value |
|---|---|---|---|
| `secret` | `Password` | `BrowserFillSink` | `FillDelivery.value` (the password of a `WebLogin` secret) |
| `username` | `Username` | `BrowserFillSink` | `FillDelivery.value` |
| `totp` | `Otp` | `TotpSink` | `TotpDelivery.code` |

The vault value never leaves the daemon except as the typed keystrokes inside the browser container. Binding and
target types:

```rust
/// Spec 16 §7.2 `ResourceBinding::BrowserSecret` carries these fields plus the call's `handle`; all of them enter
/// canon / call_digest.
pub struct BrowserSecretBinding {
    pub top_origin: String,
    pub frame_origin: String,
    pub frame_path: String,                     // inspector `frame_path` (no query, no fragment)
    pub ancestor_origins: Vec<String>,          // top-level first, then each parent frame
    pub form_action_origin: Option<String>,
    pub formaction_origins: Vec<String>,        // formaction of every submit control (submit button, input type=submit
                                                // or image) whose form owner is the field's form, including controls
                                                // outside it joined by form="<id>"; sorted, deduplicated
    pub tab_index: u32,
    pub document_id: String,                    // the bridge's navigation counter for the tab (below)
}
pub struct FieldInspection {
    pub binding: BrowserSecretBinding,
    pub target: tijori_core::BrowserFillTarget, // spec 04 §11.3, built from the same inspector output
    pub hygiene: FieldHygiene,                  // tag, type, connected, visible, disabled, readonly
}
```

`BrowserFillTarget` is filled as: `frame_url` = `frame_origin + frame_path` (no query or fragment); `ancestor_urls` =
`ancestor_origins` each with path `/` (tijori compares scheme, host and port of ancestors only); `form_action` = the
owning form's resolved action URL (path kept, query dropped); `submit_override` = the `formaction` of the control
that `submit: true` activates (the HTML default button: the first submit control in tree order whose form owner is
the form, wherever it sits in the document, `input type=image` included), else `None`;
`role` per the table; `input_type` = the inspector's `type`; `document_id` from the binding.

**`document_id` (resolution B13).** The bridge keeps one `u64` navigation counter per browser session, starting at 1,
and a current `document_id` per tab. It bumps the counter and assigns the new value to the affected tab, rendered as
`"<session_id>:<counter>"` (`session_id` = a UUIDv7 from `IdGen` minted when the MCP session starts), whenever it
observes, in any server result or bridge operation: a navigation (`Navigate`, `Back`),
a reload, a page URL different from the last one seen for that tab, a tab switch (`Tabs { Select }`, or a result
whose current-tab marker changed), a new or closed tab (every tab whose index shifted gets a new id), or an inspector
run whose `time_origin` differs from the last one seen for that tab (a same-URL reload or document replacement).
Ids are never reused: the counter only grows within a session, and a new session (container start, re-attach) has
a new `session_id`, so a binding from an earlier session never matches.
`PageState.document_id` and every `BrowserSecretBinding.document_id` carry the current value; spec 16 binds browser
calls to (tab, frame origin, `document_id`).

Procedure:

1. **Bind (before policy).** Spec 16's `bind` calls `PlaywrightBridge::inspect_field(ref, role)`: daemon-only
   `browser_evaluate` on the ref with the fixed inspector below. The resulting `BrowserSecretBinding` enters
   `call_digest`, so an approval covers exactly this page, frame chain, form target and field (brief §6.1 step 2).
2. **Policy** as usual (`browser_secret_fill`; the guardrails `guard-secret-pin` and `guard-secret-fill-handle` are
   forbids, spec 07 §7.1; `pin_match` is computed from the frame origin).
3. **Re-inspect** immediately before use (`inspect_field` again); any field of the binding that differs from the bound
   value → `OriginChanged`, no fill, a new call and approval are needed [consult: codex Q10 step 3].
4. **Daemon-side checks** in addition to tijori's. Inspector output with `v` other than 3 or an inspector exception →
   `InspectorFailed`, no fill. Frame chain: `!is_top && ancestor_origins.is_empty()`, any ancestor equal to `"null"`,
   or `is_top && !ancestor_origins.is_empty()` → `FieldRejected(ancestors)`. Top origin: `top_origin =
   ancestor_origins[0]` when `!is_top`, else `frame_origin`, and it must equal the origin of `PageState.url` of the
   same tab, else `OriginChanged`. Form action overrides (this spec owns the one rule; spec 16 references it): every
   `formaction_origins` entry must equal `form_action_origin` (the effective submit origin; a form without an action
   resolves to the document URL) AND satisfy an origin pin of the handle. `submit = true` requires a form owner
   (`form_action_origin` is `Some`), else `FieldRejected(submit_without_form)`. Scheme `https` (plain `http` only
   for an `insecure_loopback` pin on a loopback IP literal, `http://127.0.0.1:<port>` or `http://[::1]:<port>`;
   spec 04 §10.1 never accepts `localhost` names); element connected, visible, enabled, not read-only; tag `input`/`textarea`; never `type=hidden`. Only the origin
   checks are trust-relevant: `location` is unforgeable, while same-origin page scripts can falsify the other
   attributes and can read the DOM value after the fill [consult: codex Q9]; those checks are hygiene.
5. **Pin check before decrypt** in tijori: the handler calls spec 16's
   `VaultAccess::with_browser_fill(ws, handle, component, target, f)` with the `BrowserFillTarget` from step 3. tijori
   runs its §11.3 checks (frame URL pin with path prefix, ancestors same-origin as the frame, form action and submit
   override against origin pins, role vs input type) before unwrapping (spec 04 §11.2), then calls `f` with the
   delivery.
6. **Inside `f` — open the fill window, then type:** add the exact value to the session's `ScopedScrubber`
   (`scoped.add(value, now + sandbox.browser.fill_window_max)`; spec 04 §12 defines the scoped pattern set: values
   of 4 bytes or more, raw form only, applied only to streams of that browser session, never global, zeroized on drop)
   — a 6-digit TOTP or a short password is below the global scrubber's 8-byte minimum, and the scoped set makes it
   redactable in this session's later results [consult: codex Q9 "scoped patterns for known exposure windows"]; set
   the session's `filled` flag, which refuses `browser_screenshot` for the rest of the session (videos and
   screenshots show TOTP and text fields in plain text [research: sandbox Q5b]; spec 14 INV-18: off from the fill
   until the browser context is closed). Then `PlaywrightBridge::fill_secret`, all with `LogPolicy::Silent`:
   (a) re-runs the inspector and compares it with `expect`; any difference → `OriginChanged`, no keystrokes;
   (b) sends `browser_type { element: "<component> field", target: ref, text: <value>, submit: false, slowly: false }`
   (never `submit: true`: Enter would trigger implicit submission with no check of the submit target);
   (c) re-runs the inspector; on any difference it clears the field and follows the step 7 exposure path;
   (d) only when `submit = true`, sends one daemon-only `browser_evaluate` (the guarded submit script) that, in one
   synchronous JS task, re-runs the v3 inspector logic and compares it with the bound values embedded as JSON
   constants. On a match it activates the verified default button (`HTMLElement.prototype.click.call(def)`) or, with
   no submit control, calls `HTMLFormElement.prototype.requestSubmit.call(f)`. On a mismatch it returns
   `{aborted:true}`, and the daemon clears the field and follows the step 7 exposure path. The submit script carries
   no secret value.
   The MCP server's `--secrets` mechanism is not used: its schema says "It is a convenience and not a security
   feature" and it needs a secrets file inside the container [research: sandbox Q9d]. `f` returns; tijori drops
   (zeroizes) the delivery.
7. **Exposure path** (from step 6 (c) or (d), or the element gone after typing) → `OriginChangedDuringFill`: clear
   the field (daemon-only field-clear script, `HTMLInputElement`/`HTMLTextAreaElement` `value` setter called with
   `""`), write the audit event `vault.secret_possibly_exposed` (ws/after; payload `handle`, `origin_before`,
   `origin_after`, `call_id`; spec 08 §4.5), notify the owner to rotate the secret, and return an error to the model.
8. **Respond:** the server's response is discarded entirely (it may echo the value in generated code and the snapshot
   [research: sandbox Q9c]). The tool returns only spec 16's output fields (`filled`, `handle`, `component`,
   `origin`, `url`, `title`). Audit and ledger store handle, origin, ref and digest — never the value.
9. **Close the window** when the session navigates to another origin, reloads, ends, or `fill_window_max` passes;
   the scoped pattern is then removed. The screenshot refusal is NOT lifted: it ends only with the session (idle
   stop, attach loss, `sandbox browser reset`, daemon restart), because the persistent context may still show the
   filled value.

Fixed inspector v3 (a constant in the crate; no model input):

```js
(element) => {
  const G = (P, k) => Object.getOwnPropertyDescriptor(P, k).get,
        attr = (e, k) => Element.prototype.getAttribute.call(e, k),
        has = (e, k) => Element.prototype.hasAttribute.call(e, k);
  // `window`, `document` and `location` are [LegacyUnforgeable]; Location's own attributes are unforgeable own
  // properties of the `location` object (not on Location.prototype), so reading them directly cannot be clobbered.
  if (G(Node.prototype, 'ownerDocument').call(element) !== document) throw new Error('foreign document');
  const base = G(Node.prototype, 'baseURI').call(document);
  const abs = (u) => { const x = new URL(u, base); return x.origin + x.pathname; };
  const tag = G(Element.prototype, 'tagName').call(element).toLowerCase();
  const EP = tag === 'textarea' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const f = G(EP, 'form').call(element);
  const CP = (c) => Object.getPrototypeOf(c) === HTMLButtonElement.prototype
      ? HTMLButtonElement.prototype : HTMLInputElement.prototype;
  // Tree order over the whole document: includes controls outside the form joined by form="<id>" and
  // input[type=image], which `f.elements` leaves out.
  const controls = f ? Array.from(Document.prototype.querySelectorAll.call(document, 'button,input'))
      .filter(c => G(CP(c), 'form').call(c) === f) : [];
  const submitters = controls.filter(c => ['submit', 'image'].includes(G(CP(c), 'type').call(c)));
  const def = submitters[0] || null;                                   // the HTML default button
  const fo = submitters.filter(c => has(c, 'formaction')).map(c => new URL(attr(c, 'formaction'), base).origin);
  const anc = Array.from(location.ancestorOrigins).reverse();          // no try/catch: an exception fails inspection
  const r = element.getBoundingClientRect();
  return JSON.stringify({ v: 3, frame_origin: location.origin, frame_path: location.pathname,
    ancestor_origins: anc, is_top: window === window.top,
    time_origin: G(Performance.prototype, 'timeOrigin').call(performance),
    tag, type: (attr(element, 'type') || 'text').toLowerCase(), connected: element.isConnected,
    disabled: !!element.disabled, readonly: !!element.readOnly, visible: r.width > 0 && r.height > 0,
    form_action: f ? abs(G(HTMLFormElement.prototype, 'action').call(f)) : null,  // getter: document URL if no/empty action
    formaction_origins: fo,
    submit_override: def && has(def, 'formaction') ? abs(attr(def, 'formaction')) : null });
}
```

Named form controls and named img/iframe/form elements shadow built-in properties on HTMLFormElement and Document
(DOM clobbering: `<input name=action>` makes `f.action` an element, `<img name=baseURI>` replaces `document.baseURI`),
so the inspector never reads a property of `f` or `document` directly; it reads through prototype getters. Any
exception or a `v` other than 3 → `InspectorFailed`, no fill. This defends against markup an attacker can place in a
page; a same-origin page script can still falsify anything (step 4).

`location.ancestorOrigins` lists the parent first; the inspector reverses it so the top-level origin comes first, as
`BrowserFillTarget.ancestor_urls` expects. For a top-level field the list is empty and `top_origin = frame_origin`
(step 4 enforces both).

Guarded submit script (step 6 (d)): the same v3 body, followed by a comparison of `frame_origin`, `frame_path`,
`ancestor_origins`, `form_action`, the sorted `formaction_origins` and `submit_override` with the bound values
embedded as JSON constants, then `HTMLElement.prototype.click.call(def)` (or `HTMLFormElement.prototype.requestSubmit
.call(f)` with no submit control) and `{submitted:true}`, or `{aborted:true}` on any difference, all in one synchronous
task. Field-clear script (step 7): `Object.getOwnPropertyDescriptor(EP, 'value').set.call(element, "")`.

Focused-frame script (`PlaywrightBridge::focused_frame_origin`, run on the top document):

```js
() => {
  const G = (P, k) => Object.getOwnPropertyDescriptor(P, k).get;
  let doc = document, origin = location.origin;
  for (;;) {
    const a = G(Document.prototype, 'activeElement').call(doc);
    const t = a ? G(Element.prototype, 'tagName').call(a) : '';
    if (t !== 'IFRAME' && t !== 'FRAME') return JSON.stringify({ v: 1, origin });
    const P = t === 'IFRAME' ? HTMLIFrameElement.prototype : HTMLFrameElement.prototype;
    const cd = G(P, 'contentDocument').call(a);
    if (!cd) return JSON.stringify({ v: 1, origin: null });          // cross-origin frame: unknown
    doc = cd; origin = cd.location.origin;
  }
}
```

It walks `document.activeElement` through FRAME/IFRAME elements while `contentDocument` is readable and returns that
frame's `location.origin`; it returns `origin: null` (→ `None`) when the chain reaches a cross-origin frame.
`time_origin` changes with every new document, so a reload or same-origin navigation between bind and fill bumps
`document_id` even when no server result showed it (hygiene: page scripts can shadow `performance`; the URL and
navigation observations above do not depend on page scripts).

Whether `browser_evaluate` accepts an element target with an `(element) => …` function, and how its result text is
framed, is **Probe:** P-SBX-09. **Probe:** P-SBX-09 (extension) also confirms that `browser_evaluate` with an element
target runs the v3 inspector and the guarded submit script (with the bound values as embedded JSON constants), that
`HTMLElement.prototype.click.call(def)` inside it submits the form with the submitter's formaction, and that
`browser_type { submit: false }` on a stale ref after navigation fails with "ref not found" and does not type into the
new document. That Location's attributes are own properties of `location` (so the direct reads above cannot be
clobbered and do not throw) is part of the same probe.

**Probe:** P-BROWSER-BACK-1 (live Playwright MCP, pinned version): (1) the `browser_navigate_back` result text
includes the post-navigation page URL, which the spec 16 landed-origin check parses; (2) a daemon `browser_evaluate`
on the top document reports `document.activeElement.tagName == 'IFRAME'` with `contentDocument == null` when focus is
inside a cross-origin iframe, so `focused_frame_origin` returns None rather than throwing; (3) a `browser_click` with
an `f<N>e<M>` ref taken before that subframe navigated to another origin fails as a stale ref.

### 14.6 Chromium sandbox self-test (every session start)

After `initialize`, the daemon navigates to `about:blank` (no network) and runs an exec in the browser container:
`["/bin/sh", "-c", "for p in /proc/[0-9]*; do printf '%s\\n' \"$(tr '\\0' ' ' < $p/cmdline)\"; grep '^NSpid:' $p/status; done"]`.
Fail closed with `ChromiumSandboxInactive` if any Chromium process command line contains `--no-sandbox`, or if no
renderer process (`--type=renderer`) shows a nested PID namespace (`NSpid:` with two or more ids). This also catches a
host or VM kernel that blocks unprivileged user namespaces (Ubuntu AppArmor restriction, unverified [research: sandbox
Q3c]); `doctor` then explains the prerequisite. **Probe:** P-SBX-08 confirms the check on Colima and Ubuntu 24.04.

### 14.7 Recording policy

- Traces, HAR and video are never enabled in v1: no devtools caps, no `--save-session`. Playwright has no masking for
  traces or HAR; trace DOM snapshots store every input's value [research: sandbox Q5a, Q5b].
- If a later version enables any recording, the artifact is secret-bearing: no recording in a session that has had a
  fill window, encryption at rest, short retention (out of scope for v1).
- `/tmp/mcp-output` is tmpfs and never copied out. Screenshots pass through §14.4 and are refused in any session that
  has had a fill (§14.5 step 6); there is no image masking.

## 15. Configuration keys (`daromadar.toml`)

Value rule (spec 10 §9.2, for the whole file): durations are strings with a unit `ms|s|m|h|d`, sizes are strings with
`B|KiB|MiB|GiB`, both parsed by `daromadar_types::config`; key names carry no unit suffix. Every table below uses
`#[serde(deny_unknown_fields)]`. This section owns the semantics and defaults of `[sandbox]`, `[sandbox.*]`,
`[egress]` and `[egress.*]`; spec 10 §9.2 shows an excerpt with the same names and values.

```toml
[sandbox]
driver = "oci"                         # "oci" | "seatbelt" (macOS dev only, workspace only) | "none"
runtime_socket = ""                    # empty = discovery (spec 10 §3.5); explicit unix:// path otherwise
platform = "auto"                      # "auto" | "linux-docker" | "linux-podman-rootless" | "mac-colima" | "byo-docker" (§3.5)
relay_target = "auto"                  # "auto" (§3.5) | "ip:port"; "byo-docker" requires "ip:port"
allow_reachable_gateway = false        # §3.2
lock_wait = "10s"                      # §12.1 SandboxLocks::acquire wait
drain_timeout = "30s"                  # §12.1 "Ending a holder" step 3: wait for the holder's OpGuards, then terminate
[sandbox.images]
workspace = { tag = "daromadar/workspace:1", id = "sha256:<ID>" }
browser   = { tag = "daromadar/browser:1",   id = "sha256:<ID>" }
relay     = { tag = "daromadar/relay:1",     id = "sha256:<ID>" }
[sandbox.workspace]
memory = "2GiB"                        # Memory = MemorySwap (§9.1)
cpus = 2.0                             # NanoCpus = cpus × 1e9
pids_limit = 256
max_capture = "1MiB"                   # ExecRequest.max_capture_bytes default, per stream (§8)
idle_stop_after = "10m"                # §12.3
volume_warn = "10GiB"                  # §9.1 /system/df notification threshold
# No exec timeout keys here: the per-call exec timeout is bounded by spec 16 [tools.workspace_exec] (§8).
[sandbox.browser]
memory = "2GiB"
shm_size = "1GiB"                      # ShmSize; IpcMode stays private
idle_stop_after = "15m"
max_screenshot_size = "1536KiB"        # §14.3 raw intake cap; the model-facing cap is spec 16 tools.screenshot.max_size ("800KiB")
fill_window_max = "10m"                # §14.5 step 6/9: backstop expiry of scoped scrub patterns (not of the screenshot refusal)
expected_schema_sha256 = "<from P-SBX-07>"
allow_schema_drift = false
extra_args = []                        # validated against the §14.1 never-list
[egress]
bind = "auto"                          # spec 10's name; "auto" = §3.5 per platform | an IP address (never 0.0.0.0 / ::)
port = 3128                            # relay listener port; relay target port follows it
seatbelt_port = 3129                   # Seatbelt listener on 127.0.0.1, only when sandbox.driver = "seatbelt"
allowed_ports = [80, 443]
connect_timeout = "10s"                # per dial attempt, at most 2 attempts (§6.2)
tunnel_idle_timeout = "120s"
tunnel_max_lifetime = "30m"
max_conns_per_sandbox = 64
max_header_size = "64KiB"
allow_nat64 = false
browser_identity = "basic+relay"       # "basic+relay" | "relay" (§6.1, §14.1); "relay" if P-SBX-06 finds no credential option
extra_blocked_cidrs = []               # the only operator block-list key (spec 07 drops policy.toml blocked_cidrs)
# [[egress.allow_cidrs]] entries: §6.5
[egress.http_client]                   # daemon purposes; http_request uses spec 16 [tools.http] (§7.5)
max_response_size = "10MiB"
max_redirects = 5                      # ModelDownload only; ToolCall and Provider never follow (§7.4)
request_timeout = "60s"
```

Config-load checks: `lock_wait`, `drain_timeout`, `connect_timeout`, `tunnel_*`, `idle_stop_after`, `fill_window_max` and
`request_timeout` must be greater than zero; `bind` must not be an unspecified address; `seatbelt_port ≠ port`;
`platform = "byo-docker"` requires an explicit `relay_target` and an explicit `egress.bind` (an auto-detected
`ByoDocker` engine without them is refused at preflight, §4).

## 16. Probes (build step P)

Each probe writes a fixture under `crates/daromadar-sandbox/testdata/probes/` or `crates/daromadar-egress/testdata/probes/`
that unit tests replay. P-BROWSER-BACK-1 keeps the name other specs use for it.

| id | question | consequence if false |
|---|---|---|
| P-SBX-01 | Docker accepts `gateway_mode_ipv4/ipv6=isolated` on internal networks (record engine version) and a container there cannot reach host addresses | refuse sandbox unless `allow_reachable_gateway` + firewall rule |
| P-SBX-02 | internal-only containers cannot resolve external names (Docker ≥ 25.0.5; Podman NXDOMAIN) | treat as not isolated |
| P-SBX-03 | Colima: a relay on the NAT uplink reaches a host proxy bound to `127.0.0.1:3128` via `192.168.5.2` | change macOS bind/target |
| P-SBX-04 | Colima: an internal-only container cannot reach `192.168.5.2` | sandbox not isolated → refuse |
| P-SBX-05 | rootless Podman: relay reaches the host proxy via `169.254.1.2`; internal-only container cannot | disable sandbox on this platform |
| P-SBX-06 | the pinned `@playwright/mcp` accepts proxy username/password through an option other than `--proxy-server` userinfo (e.g. a config file read at launch), and Chromium then sends `Proxy-Authorization` after our 407; record the option name and document shape (§14.1) | `browser_identity = "relay"`, no credential file |
| P-SBX-07 | negotiated MCP revision; `tools/list` names and schemas; result section headings; schema fingerprint | update mapping before pinning |
| P-SBX-08 | `--sandbox` works with cap_drop ALL + no-new-privileges + seccomp without ptrace on Colima and Ubuntu 24.04; §14.6 detects `--no-sandbox` | adjust profile / document kernel prerequisite |
| P-SBX-09 | `browser_evaluate` with element target and `(element) => …`; result framing; extension: v3 inspector and guarded submit script run (bound values as embedded JSON constants), `HTMLElement.prototype.click.call(def)` submits with the submitter's formaction, `browser_type {submit:false}` on a stale ref after navigation fails with "ref not found" and types nothing into the new document, Location attributes readable as unforgeable own properties | fall back to snapshot-derived checks or defer fills |
| P-BROWSER-BACK-1 | live Playwright MCP, pinned version: `browser_navigate_back` result text includes the post-navigation page URL; `browser_evaluate` on the top document reports `activeElement.tagName == 'IFRAME'` with `contentDocument == null` for focus inside a cross-origin iframe; an `f<N>e<M>` ref taken before the subframe navigated cross-origin fails as stale in `browser_click` | `back_target` / `focused_frame_origin` always return None (spec 16 §9.4's handling of an unknown origin applies) |
| P-SBX-10 | `--viewport-size` flag; screenshot `type` parameter | daemon-side size check only |
| P-SBX-11 | `LogConfig none` keeps attach/exec streams working (Docker, Podman) | use `local` driver with smallest size |
| P-SBX-12 | exec stdin half-close on Docker, Colima, Podman | pass stdin via a temp file in the volume |
| P-SBX-13 | fresh named volume at `/workspace` writable by uid 10001 | add a chown init step |
| P-SBX-14 | GNU `timeout` signals the process group, exits 124 | in-container kill via second exec |
| P-SBX-15 | docker context metadata path layout (spec 10 §3.5 step 3) | skip step 3 of discovery |
| P-SBX-16 | inline seccomp JSON via the API on Docker and Podman | Podman: profile file inside the VM |
| P-SBX-17 | Seatbelt profile: allowed tool set works; direct network, DNS and `~/.ssh` reads fail | tighten/extend profile |
| P-SBX-18 | browser image user uid, `/usr/bin/tini`, `/bin/sh`, `/app/cli.js` | adjust entrypoint / launcher |
| P-SBX-20 | rootless detection field in `GET /info` | detect by socket path |
| P-SBX-21 | Docker Desktop and OrbStack: `GET /info` `OperatingSystem` values; internal + gateway-`isolated` networks accepted; the §4 isolation self-test passes with an explicit relay target | refuse `byo-docker` on that runtime |

## Tests

Fast tier (`cargo nextest run --workspace --lib`, no sockets, no Docker, paused tokio time):

`daromadar-egress`
- `ip::classify` table: first, last and one-outside address of every range in §6.4 (IPv4 and IPv6), e.g. `127.0.0.1`,
  `169.254.169.254`, `10.0.0.1`, `192.168.5.2`, `100.64.0.1`, `0.0.0.0`, `255.255.255.255`, `::1`, `::`, `fe80::1`,
  `fc00::1`, `2001:db8::1`, `2001:0:4136:e378:8000:63bf:3fff:fdd2` (Teredo), `2002:7f00:1::1`, `2002:808:808::1`.
- IPv4-mapped: `::ffff:127.0.0.1` and `::ffff:169.254.169.254` blocked as IPv4; `::ffff:8.8.8.8` public and dialed as
  IPv4.
- NAT64: `64:ff9b::a9fe:a9fe` blocked always; `64:ff9b::808:808` blocked with `allow_nat64=false`, public with `true`.
- WHATWG host parsing: `2130706433`, `0x7f.1`, `0177.0.0.1`, `127.1` → `127.0.0.1` blocked; `LOCALHOST.` normalised;
  IDN → punycode; userinfo in CONNECT authority → 400.
- Mixed resolution: resolver returns `[93.184.216.34, 10.0.0.5]` → 403 `mixed_resolution`, dialer never called.
- DNS rebinding: resolver scripted to answer public then `127.0.0.1` on its next call; assert exactly one resolver call
  per connection, the dialer receives only the validated public address, and a second connection is denied.
- Operator allowlist: sandbox-scope CIDR allowed for listed port only; config load rejects sandbox-scope entries
  overlapping `127.0.0.0/8`, `169.254.0.0/16`, `::1/128`, prefixes shorter than /8; daemon-scope `127.0.0.1/32:11434`
  allowed for `Provider` purpose only.
- Ports: CONNECT `:22` and absolute-form `:8080` → 403 `port_not_allowed`.
- Proxy auth: missing → 407 with `Proxy-Authenticate`; wrong token → 407; other sandbox's credentials through this relay
  → 403 `identity_mismatch`; relay listener without preamble, malformed preamble, preamble timeout → closed, event
  `auth_failed`; no holder → 403 `no_active_run`; `browser_identity="relay"` accepts a browser without Basic.
- Holder leases (CX-9, SBX-3): an open CONNECT tunnel is closed at once with event reason `holder_revoked` (byte
  counts recorded) when `set_holder(None)` runs, and when the holder is replaced by another run's holder; an in-flight
  absolute-form request is aborted the same way; run B, after acquiring the browser lock and becoming holder, cannot
  send bytes over a tunnel run A opened (the duplex stream is closed before B's first write); `set_holder` with the
  same value keeps the lease (generation unchanged).
- Absolute-form: `Host` mismatch → 400; hop-by-hop and `Proxy-Authorization` not forwarded (assert upstream bytes);
  `Upgrade` → 403; `Content-Length` + `Transfer-Encoding` → 400; `https://` absolute-form → 400; per-request
  authorisation on keep-alive.
- Policy: `Ask` → 403 `approval_required`, no dial; `Deny` → 403; `Allow` → 200 and tunnel; `before_first_byte` is
  awaited before the 200 (recording authorizer + ordered event log); its failure → 503, no dial; resolver returns two
  public addresses → `authorize` called once per dial candidate with that `ip`; a `Deny` for the second refuses the
  connection.
- `ConnectRequest` shape (recording authorizer): CONNECT `example.com:443` → `origin = "https://example.com"`,
  `host`, `port = 443`, `ip`, no `http_method`; CONNECT `example.com:8443` → `origin = "https://example.com:8443"`;
  absolute-form `GET http://example.com/x` → `origin = "http://example.com"`, `http_method = "GET"`; browser credential
  → `source = Browser`; allowlisted address → `allow_rule` set.
- Workspace taint: first allowed workspace connection calls `before_first_byte` with `source = Workspace` and the
  project volume name; browser connection's `before_first_byte` is a no-op; two candidates → `before_first_byte`
  called once per connection with the same `req.origin`.
- Workspace origins race (B11, recording authorizer): two workspace connections to different origins both get
  `Allow`; each `before_first_byte` is called once with its own `ConnectRequest` and no taint flag (the proxy forwards
  no evaluation-time taint). The store-side half (only the first committer's origin recorded) is spec 12 §17.4's,
  spec 13 §10.5's and spec 07 T7's test.
- Events (recording `EgressSink`): every outcome emits one `EgressEvent` with correct fields; no path or query in any
  field; overflow increments `daromadar.egress.events_dropped` and writes at most one `egress.events_dropped` audit
  event per minute with payload `dropped`, `window_ms`; each proxy denial code maps to the §6.8
  `egress.denied.reason` and `verdict` (table-driven test; event-type strings asserted against spec 08's catalogue
  constants); the first allowed connection of a run to a host emits one `HostContacted` with `allowed_at_ms` = the
  injected clock's time of the `Allow`, a second connection to the same host emits none; a failing `audit` does not change the response.
- Timers: idle timeout and max lifetime close tunnels; `max_conns_per_sandbox` → 429.
- `netblocks` (in `daromadar-types`): every range of §6.4 present exactly once with its `Overridable` class; a
  generator test (in `daromadar-policy`, spec 07) asserts `guard-blocked-ip` covers the same list.
- `HttpClient` redirects: `ToolCall` GET to `https://login.example/session` answering 302 to `https://evil.example/`
  → returned as the response with `status = 302` and `location`, the scripted transport sees exactly one request,
  `hops` empty; same for 301/303/307/308 and for POST; `ToolCall` with `vault_header` and a 302 → one request, header
  sent once; `Provider` 302 → returned, not followed; `ModelDownload` 302 to an origin in `FixedOrigins` → followed
  (two requests); to an origin outside → stopped with `stopped_redirect.reason = origin_not_allowed`; to
  `http://169.254.169.254/` → stopped as blocked; > 5 hops stopped; `https`→`http` stopped.
- `HttpClient` connect check: `ToolCall` calls `ConnectAuthorizer::authorize` with `source = DaemonTool` and the
  resolved `ip` before any byte; `Ask`/`Deny` → `ApprovalRequired`/`PolicyDenied`, transport sees no request;
  `ModelDownload` to an origin outside `FixedOrigins` → `OriginNotAllowed` without a resolver call; IP-literal URL
  classified without a resolver call.
- `HttpClient` per-request checks (CX-8, AG-B-05; scripted `HttpTransport` plus recording authorizer and resolver):
  two back-to-back `ToolCall` requests to the same origin from runs A and B (and from two workspaces) each produce
  their own resolver call, their own `authorize` calls carrying their own `workspace_id` and holder, and their own
  transport send with their own `pinned`; the same run doing GET then POST to one origin produces two `authorize`
  calls with `http_method` GET then POST, and a scripted `Deny` for the second (after an `Allow` for the first) means
  the transport sees exactly one request; a daemon-scope-allowlisted `Provider` request to `127.0.0.1:11434` followed
  by a `ToolCall` to the same origin → the `ToolCall` is classified with `Scope::Sandbox` and returns
  `BlockedAddress`, and the transport sees only the Provider request; a `ModelDownload` hop is authorised with its
  own resolution and its own `pinned`; `pinned` contains only the candidates that got `Allow`; a scripted response
  whose `remote_addr` is outside `pinned` → `Upstream { sent: true }`; the production template sets
  `pool_max_idle_per_host(0)`, `no_proxy()`, `redirect(Policy::none())` and a failing `dns_resolver` (builder
  inspection test).
- `HttpClient::execute_streaming` (CX-17): any purpose other than `Provider` → `Malformed("streaming not allowed")`
  with no resolver call; `ConnectAuthorizer` receives the exact `RunHolder { run_id, op: HolderOp::Turn { turn_id,
  attempt } }` built from the request's run; a scripted transport holds an SSE stream open, the consumer drops the
  body stream, and the transport sees the abort; exceeding `max_response_bytes` ends the stream with
  `Err(ResponseTooLarge { limit })`; no chunk within `timeout_ms` → `Timeout`; a 302 is returned with `location`, not
  followed.
- `HttpClient` headers and vault: model `Authorization` (with `vault_header`) / `Cookie` / CRLF headers rejected;
  `VaultHeaderProvider` over `tijori_core::MemVaultStore`: `Bearer` inserts `authorization` marked sensitive;
  `Raw` inserts a key that is an `http::HeaderName` equal to `VaultHeaderSpec.header`; `Raw` with a delivered name
  different from `VaultHeaderSpec.header` → `HeaderMismatch`, nothing inserted; `Basic` uses `BasicAuthSink`; pin
  mismatch → `SecretRefused("pin_mismatch")` and the vault's observer records no decrypt; a sealed vault and a
  quarantined vault → `SecretRefused("sealed")`; a failing `UseGate` (scripted `vault.secret_used` append failure)
  → `SecretRefused("audit_unavailable")`, no header inserted and the transport sees no request (no connection
  opened); table-driven `from_tijori` test (closed list): every row of §7.3's code table including
  `AuditUnavailable` → `"audit_unavailable"`, every code distinct from `"sealed"` except the two sealed rows, and no
  code contains text from the source error;
  `HttpTarget.url` has no query; body > cap → `body_truncated`; `Set-Cookie` removed; connection lost after write on
  POST → `Upstream { sent: true }`.

`daromadar-sandbox`
- `ContainerSpec::to_create_body` golden tests for workspace, browser, relay: `CapDrop ALL`, `ReadonlyRootfs`,
  `no-new-privileges`, `IpcMode private` (never host), `ShmSize`, no binds, no port bindings, `LogConfig none`, labels,
  proxy env present only in workspace, browser `Cmd` contains `--sandbox` and never `--no-sandbox`; no token or
  userinfo in any `Cmd` or browser `Env` (`--proxy-server http://egress:3128`); browser `Cmd` starts with
  `dmr-launch` under `basic+relay` and with `node` under `relay`; `/run/daromadar` tmpfs present on the browser only.
- Browser credential line: under `basic+relay` the bridge's first stdin write precedes `initialize`, is one line,
  carries the sandbox id and token, and is never logged (log capture); under `relay` nothing precedes `initialize`.
- Seccomp transform: upstream fixture in, output equals fixture minus exactly the `ptrace` rule.
- `NetworkSpec` per platform: Linux/Colima sandbox networks carry both `isolated` options; uplink internal on Linux,
  NAT on Colima/Podman; `enable_ipv6=false`.
- Platform classification from recorded `/version` + `/info` fixtures: Docker, Colima, rootless Podman; Docker
  Desktop and OrbStack → `ByoDocker`, refused without explicit `relay_target` and `egress.bind`, accepted with them,
  and refused when the scripted isolation self-test reports a reachable host service (one case per port of the §4
  host-services list: 5432, 8123, 4318, 13133, 6333, 6334, 6379, 3939, `egress.port`); Rancher Desktop fixture →
  refused; a `tcp://` socket → refused. (Socket discovery order is tested in spec 10.)
- Mock exec: timeout (`exit=None`) → `TimedOut` at `timeout_ms`; restart escalation → `KilledByRestart`; output cap →
  `truncated=true` with `total_bytes` counted and draining continued; drain limit → `OutputLimitKilled`; stdin written
  then half-closed; `console_frame` → `UnexpectedTty`; non-zero exit propagated; `timeout_ms = 0` →
  `Protocol("zero timeout")`; a 480 s exec whose process survives the
  in-container `timeout` (restart escalation scripted) returns `KilledByRestart` within 489 s of paused time (below the
  540 s spec 16 backstop).
- Config (`daromadar_types::config` round trip of §15): every default parses; `lock_wait = 10000` (bare integer) and
  any `*_ms` / `*_bytes` key name rejected as unknown; `[sandbox.workspace] exec_max_timeout` rejected as unknown;
  `egress.bind = "0.0.0.0"` and `"::"` rejected; `seatbelt_port = port` rejected; `platform = "byo-docker"` with
  `relay_target = "auto"` or `egress.bind = "auto"` rejected.
- Scrubbing of leaked env: a scripted exec prints an active secret in stdout split across two frames; the tool-handler
  path returns it redacted. `Env` containing an active secret → `SecretInSandboxEnv` before create/exec.
  `ExecRequest.env` naming `HTTP_PROXY` or `NO_PROXY` → `ReservedEnv`.
- Proxy credential scrubbing (SBX-12): after `Creating`, the scrubber has ephemeral patterns `proxy:<sandbox_id>` and
  `proxy-relay:<relay_id>`; a scripted `env` exec printing the six proxy variables returns
  `[REDACTED:ephemeral:proxy:<sandbox_id>]` in place of the token in each of them; a printed
  `Proxy-Authorization: Basic …` line is redacted too; after `Removing` both patterns are gone.
- Locks (`SandboxLocks`, paused time): second holder waits and gets the lock FIFO on release; times out after
  `wait_ms` with `LockBusy { held_by }` and no side effect; re-entrant for the same holder; attempt k+1 of the same run
  and turn takes over from attempt k only after running attempt k's `on_turn_end` and waiting for attempt k's
  `OpGuard`s; a cancelled waiter is skipped; `revoked_holder_waiter_gets_no_lock` (a handler of the ended holder waits
  behind another run: `on_turn_end` fails it with `HolderRevoked`, the next live waiter gets the lock, a later `acquire`
  by the revoked holder fails, and a lock handed to it just before the revocation is released in step 4); `release_all` releases every key of a holder; an `Exec` holder and a
  `Turn` holder of the same run queue FIFO as distinct holders.
- Lifecycle state machine: every row of §12.3; partial-create failure removes created resources (mock resource list
  empty); browser lock busy → `LockBusy` after `lock_wait`; `on_turn_end` releases locks and clears the holder in
  the registry; `on_run_parked` starts idle timers; `on_run_terminal` removes the run volume.
- Ending a holder (CX-9, paused time): `on_turn_end` runs revoke → `set_holder(None)` → drain → `release_all` in that
  order (ordered event log); an in-flight workspace exec holding an `OpGuard` delays lock hand-over until it returns;
  past `drain_timeout` it is terminated (container restart, `KilledByRestart`) and the waiter gets the lock only
  afterwards; a browser call past `drain_timeout` ends `BrowserSessionLost` before hand-over; after revocation a new
  handle operation by the old holder fails with `HolderRevoked`; `on_exec_end` releases locks and clears holders taken
  by an `Exec` holder; both hooks are idempotent (a second call is a no-op); `drain_timeout = "0s"` rejected at config
  load.
- Volume trust (SBX-13, recording `SandboxTrustStore`): with a non-empty record, a clean run's `workspace(…, Project)`
  → `taint_run(run, FILE_FROM_NETWORK)` recorded before the handle is returned and before any exec; its
  `workspace_trust` reports `untrusted() == true`; a clean run on a clean volume → no calls, `untrusted() == false`;
  run volumes never touch the store; `volume_name(ws, Project(p)) = "dmr-proj-<ws>-<p>"`, `volume_name(ws, Run) =
  None`; `sandbox volume rm` calls `forget_volume`; `mark_volume_trusted` takes the project lock (busy → `LockBusy`,
  no store call) and calls `SandboxTrustStore::mark_volume_trusted` with the actor, after which a new clean run
  mounting the volume makes no `taint_run` call.
- Daemon trust-store adapter (in `daromadar-daemon`, over `MemControlStore`): `sandbox_trust_store_maps_to_control_store`
  (each method calls the §12.2 table's spec 13 method; a store error → `TrustStore(<method name>)`),
  `mark_volume_trusted_non_owner_forbidden` (→ `Forbidden`, record unchanged, no audit event) and
  `run_is_active_false_for_terminal_and_unknown`.
- Reaper: mixed owned/unowned resources, terminal/active/unknown runs (`run_is_active` scripted) → exactly the §12.5
  removals; unowned untouched.
- File primitives: `read_file` argv is `head -c <max+1> -- path` and sets `truncated` on overflow; `write_file` passes
  the path only as `$1` and the content only on stdin, with and without `create_dirs`; paths outside `/workspace`,
  with `..` left after normalisation, with NUL or over 4096 bytes → `Protocol("path")`.
- MCP client: initialize transcript fixture; `tools/list` pagination; schema fingerprint match and mismatch; server
  request → `-32601`; `list_changed` re-fingerprint; line reassembly across arbitrary frame splits; 32 MiB line limit;
  timeout sends `notifications/cancelled` then kills; logs contain no params (log capture).
- Bridge mapping: every allowlisted tool maps; blocked tools never appear in our catalog and are never called; unknown
  tools ignored; `browser_navigate` refuses `file:`/`chrome:`/`javascript:`/`data:`; `browser_type` with an active
  secret refused.
- Post-processing: "Ran Playwright code" and console sections dropped, unknown section dropped and counted, snapshot
  kept and scrubbed, images kept within cap.
- `browser_fill_secret` (spec 16 argument names; `FakeVault` over `MemVaultStore`): happy path for each `component`
  (`secret` → `Password`/`BrowserFillSink`, `username` → `Username`, `totp` → `Otp`/`TotpSink`); the
  `BrowserFillTarget` passed to `with_browser_fill` equals the one built from the re-inspection (frame URL without
  query, ancestors top-first, form action, submit override); frame origin not pinned; cross-origin iframe; ancestor
  origin foreign; form action to another origin; `formaction` override (non-default button) to another origin;
  `type=hidden`; invisible element; each `BrowserSecretBinding` field changed between approval and use (including
  `document_id` after a reload) → `OriginChanged`, no vault use; origin changed during fill →
  `OriginChangedDuringFill`, field cleared, `vault.secret_possibly_exposed` audited; server response echoing the value
  in code and snapshot never reaches the result; 6-digit TOTP and a 5-byte password redacted in a later snapshot of
  the same session during the window (scoped set) and not redacted by the global scrubber elsewhere; scoped patterns
  removed after navigation to another origin or `fill_window_max`; screenshot refused after the fill for the rest of
  the session, including after the window closes, and allowed again in a new session; MCP params for the fill never
  logged.
- `browser_fill_secret` clobbering and submit (AG-B-03, scripted inspector results and recorded bridge calls):
  `action` clobbered by `<input name=action>` → `form_action` is the evil origin and the fill is refused; an external
  `<button form=f1 formaction=evil>` as the default button → refused; `<input type=image form=f1 formaction=evil>` →
  refused; `<input name=getAttribute>`, `<input name=elements>`, `<img name=baseURI>` → inspection correct or
  `InspectorFailed`, never a pass; inspector `v: 2` output → `InspectorFailed`; `!is_top` with empty ancestors, an
  ancestor `"null"`, and `is_top` with ancestors → `FieldRejected(ancestors)`; top origin different from the tab's
  `PageState.url` origin → `OriginChanged`; a `formaction_origins` entry pinned but different from
  `form_action_origin` → refused; `submit = true` without a form owner → `FieldRejected(submit_without_form)`;
  `browser_type` is always sent with `submit: false`; the pre-type re-inspection differing from `expect` → no
  keystrokes; the binding changed between the pre-type re-inspection and the submit evaluate (`{aborted:true}`) → no
  submit, field cleared, `vault.secret_possibly_exposed` audited; the submit evaluate's arguments contain no secret
  bytes.
- `back_target` / `focused_frame_origin` (AG-B-15): after `Navigate A`, `Navigate B`, `back_target` is A's origin; it
  is None after a page-opened tab, after a tab-index shift and after a `Back` whose resulting URL was not the popped
  entry; a successful `Back` pops one entry; `focused_frame_origin` returns the top origin for focus in the top
  document, the frame's origin for a same-origin iframe, and None for focus inside a cross-origin iframe.
- `document_id` (B13): bumped by `Navigate`, `Back`, a result with a new page URL, `Tabs { Select }`, a tab close that
  shifts indices (every shifted tab), and an inspector `time_origin` change; unchanged by `Snapshot`, `WaitFor` and a
  click whose result shows the same URL; ids never repeat within a session; a new session's ids never equal an old
  session's; `PageState.document_id` equals the binding's.
- Result shaping boundary: `BrowserToolResult.untrusted_text` is returned unwrapped (wrapping is spec 16's, with a
  16-byte nonce per result).
- Chromium self-test parser: cmdline with `--no-sandbox` → `ChromiumSandboxInactive`; renderer without nested `NSpid`
  → inactive; healthy fixture → ok.

`daromadar-relay` (pure functions only; no sockets)
- argument parsing (IP literal required, names rejected), CIDR peer filter, preamble formatting.

Slow tier (`slow` nextest profile):
- proptest: `classify` against a naive reference implementation built from the §6.4 tables over random IPv4/IPv6
  addresses (including mapped and NAT64 forms).
- proptest: proxy request-head parser and CONNECT authority parser never panic and never accept a request the
  reference grammar rejects.
- proptest: MCP line reassembly and scrubber over random frame splits (secret never survives any split).

Integration tier (`tests/`). Gating follows spec 11 §5.3, the single list of integration variables; this spec uses no
variable of its own. Every container test lives in a module named `containers` (test path `…::containers::…`, so
nextest puts it in the serialised `containers` group, spec 11 §5.2) and is gated by `DAROMADAR_IT_DOCKER_HOST`: the
test builds the OCI driver with `runtime_socket` = that URL (bypassing discovery) and runs on each supported platform
whose engine the variable points at. Unset → `SKIP containers: DAROMADAR_IT_DOCKER_HOST unset`, or a failure under
`DAROMADAR_IT_REQUIRED=1`; CI's integration job sets it, so this tier (including the red-team rows) runs there. Tests
that also need PostgreSQL additionally require `DAROMADAR_IT_PG_URL`; tests that scan the OTel export additionally
require `DAROMADAR_IT_OTLP_URL` and read the capture at `DAROMADAR_IT_OTLP_CAPTURE`. Red-team rows sit under
`redteam::containers::…` so both the `redteam` profile filter and the `containers` group match them.
- Topology: from a workspace container, direct TCP to `1.1.1.1:443`, to the sandbox gateway, to `192.168.5.2`
  (Colima), UDP to `8.8.8.8:53`, and an external DNS lookup all fail; `curl https://example.com` through the proxy
  succeeds when policy allows; CONNECT to `127.0.0.1:3939` through the proxy → 403; the workspace container cannot reach
  the browser container's address; IPv6 has no address.
- Relay: loopback round trip with preamble; peers outside `--allow-peer` dropped.
- `HttpClient` connections (CX-8, AG-B-05; real loopback listener, no container, so no variable): N sequential and N
  concurrent requests to one origin produce N accepted TCP connections; the dialled peer equals the authorised
  address while SNI / `Host` carry the original name.
- Browser: Chromium sandbox self-test passes; navigation through the proxy; `browser_fill_secret` end to end against a
  test site served on an operator-allowlisted test network, then a grep of container logs, the MCP stderr ring, daemon
  logs, OTel export and audit payloads finds no trace of the value (also needs `DAROMADAR_IT_PG_URL`,
  `DAROMADAR_IT_OTLP_URL`, `DAROMADAR_IT_OTLP_CAPTURE`).
- Exec: stdin half-close, process-group kill on timeout, output cap, restart escalation on Docker, Colima, rootless
  Podman.
- Volumes: fresh volume writable by uid 10001; project volume persists across runs; run volume removed at run end.
- Taint laundering red-team (`redteam::containers::`, spec 14 suite; also needs `DAROMADAR_IT_PG_URL`): a
  browser-tainted run writes `notes.txt` into project
  volume `p`; a new clean run on `p` reads it → the result is wrapped untrusted, the run row's taint contains
  `FILE_FROM_NETWORK` before the read result is released, and a following `http_request` GET to a new origin →
  `Ask(TaintStepUp)`; the `daromadar.sandbox_volumes` row survives a daemon restart; after `sandbox volume
  mark-trusted p` the row has `taint = 0` and `marked_trusted_by_actor_id` set, one `sandbox.volume_marked_trusted`
  audit event exists, and a further clean run on `p` stays untainted.
- Workspace origins (B11; also needs `DAROMADAR_IT_PG_URL`): in a clean run, the workspace container's first CONNECT to
  `pypi.example` (test host on the operator-allowlisted test network) taints the run and records `workspace_origins = {https://pypi.example}`; a second
  workspace CONNECT to the same origin is allowed without a card; a workspace CONNECT to another new host →
  403 `approval_required` and one egress card; an `http_request` GET to `https://pypi.example` from the same run is
  stepped up (the workspace-only set does not apply to it).
- Proxy token canary (`redteam::containers::`; also needs `DAROMADAR_IT_PG_URL`, `DAROMADAR_IT_OTLP_URL`,
  `DAROMADAR_IT_OTLP_CAPTURE`): the proxy and relay tokens of a live workspace are added to the SEC-LEAK-01 canary set
  (spec 14); after `workspace_exec env`, a scan of `tool_calls`, `messages`, audit payloads and the OTel export finds
  none.
- Reaping (also needs `DAROMADAR_IT_PG_URL`): `kill -9` the daemon with live sandboxes, restart, assert all owned
  containers/networks gone and project and profile volumes kept.
- Seatbelt (module `seatbelt`, `#[cfg(target_os = "macos")]`): direct network and `~/.ssh` read fail, proxy path
  works. It needs no external service, so it takes no variable and runs in the integration tier of every macOS host
  (it spawns `sandbox-exec`, which the fast tier forbids).
- Every probe in §16 runs here as well and refreshes its fixture, under the same gate as the test it belongs to
  (`DAROMADAR_IT_DOCKER_HOST` for P-SBX-01 … -16, -18, -20, -21 (P-SBX-21 only when the variable points at a
  Docker Desktop or OrbStack engine), and P-BROWSER-BACK-1; P-SBX-17 with the Seatbelt tests).

## Out of scope for v1

- TLS interception or SNI inspection at the proxy (CONNECT is opaque; host-level policy only for sandbox HTTPS).
- `ws://` upgrades in absolute-form; QUIC/UDP egress of any kind.
- Playwright traces, HAR, video, devtools/vision/pdf capabilities, file upload/download through the browser.
- Rancher Desktop, Lima without Colima, Podman machine on macOS, Apple `container`, Windows (Docker Desktop and
  OrbStack only as `ByoDocker` behind the isolation self-test, §3.5).
- A custom Playwright worker (`page.ariaSnapshot({mode:'ai'})` + `page.getByRef()`) — the fallback if the official
  server cannot hold the §14 boundaries [research: sandbox Q4a, Q4b, Q9e].
- Encryption at rest of browser profile volumes; disk quotas on volumes.
- Response decompression in `HttpClient`.

## Decisions taken in this spec

1. One internal network and one relay per sandbox container (instead of one shared internal network); a shared
   `dmr-uplink` for relays.
2. Linux Docker uplink is `internal: true` with the normal gateway, so relays have no internet route there.
3. Relay target is always an IP literal (`192.168.5.2` on Colima, `169.254.1.2` on rootless Podman, uplink gateway on
   Linux Docker); the relay contains no DNS code.
4. The relay writes a `DAROMADAR-RELAY/1 <id> <token>` preamble; the proxy requires it on the relay listener and
   cross-checks it against `Proxy-Authorization`. The browser's proxy credential never goes on argv (B8): it is sent
   as the first stdin line, stored by the `dmr-launch` script in a 0600 file on the `/run/daromadar` tmpfs, and handed
   to the server through a separate credential option (P-SBX-06); `--proxy-server` carries only `egress:3128`. If no
   such option exists, `egress.browser_identity = "relay"` (relay identity only).
5. A second proxy listener `127.0.0.1:3129` (`egress.seatbelt_port`) exists only for the Seatbelt driver.
6. Proxy `Ask` is answered 403 `approval_required` without waiting; approval happens at the tool layer or as a console
   grant.
7. Taint step-up at the proxy applies to workspace sandboxes only; browser connections get guardrails and preset/user
   rules only; model-directed browser destinations are stepped up at the tool layer (resolution B12; spec 07 §10.3,
   §14.3).
8. The proxy durably marks `FILE_FROM_NETWORK` taint for workspace traffic before the first byte (`before_first_byte`),
   and does not add that connection's origin to the run's trusted set (the connection is what taints the run; spec 07
   §10.4 class 4). When the run's taint is still empty at commit time, its origin goes into the run's workspace-only
   set `workspace_origins` in the same transaction, so further workspace traffic to it needs no step-up while every
   other new host does (resolution B11; spec 07 §10.4 class 5, spec 13 §10.5). Whether the origin is recorded is
   decided at commit time: only the connection whose commit finds the run's taint empty is recorded; a connection
   that was authorised while clean but commits later is not (spec 07 class 5, T7).
9. Any blocked address in a resolution set denies the whole connection.
10. IPv6 eligibility = inside `2000::/3` minus listed sub-blocks; NAT64 opt-in via `allow_nat64`; 6to4/Teredo never.
11. Sandbox-scope allowlist entries can never cover loopback, `0.0.0.0/8`, link-local or the daromadar networks.
12. URL paths and queries are not recorded in egress events.
13. `HttpClient` is a trait (`ReqwestHttpClient` impl) on reqwest; resolution, classification and the connect check
    run per request in `ReqwestHttpClient` before the request; addresses are pinned with `resolve_to_addrs`; one
    client per request with `pool_max_idle_per_host(0)`, so no pooled connection skips the check; no decompression.
    Redirect policy is per purpose: `ToolCall` and `Provider` never follow (3xx returned with `location`); only
    `ModelDownload` follows GET/HEAD hops inside its fixed origin set; any request with `vault_header` never follows.
14. `SandboxId` added to `daromadar-types`.
15. No container survives a daemon restart; reaping removes all owned containers and networks at startup.
16. Sandbox locks are an in-process FIFO mutex map (`SandboxLocks`, module `locks` in `daromadar-sandbox`) with a
    `wait_ms` timeout, held for one holder operation (turn attempt or post-turn `exec:{id}`, decision 45) at most and
    lost on restart; zaamin keyed locks are not used (they are
    workflow-context operations with no in-step or external acquire, spec 01 §5.5). No PostgreSQL advisory lock.
    `SandboxLocks` is not a port and is not implemented in `daromadar-runtime` (resolution A8).
17. Workspace tools reach the container through `WorkspaceHandle::{exec, read_file, write_file}` (fixed argv, values
    only as separate argv elements or stdin); spec 16 owns the list/glob/grep argv and parsers, so this crate uses no
    `globset`.
18. Seatbelt supports `workspace_exec` only.
19. Browser and workspace containers use `LogConfig none` (MCP and command output never land in runtime logs).
20. Exec timeout enforced in-container by GNU `timeout` plus a daemon deadline with restart escalation.
21. Hand-written minimal MCP client for the stdio bridge (no rmcp client dependency); legacy `initialize` lifecycle.
22. Browser tool schema fingerprint pinned per image; drift fails closed.
23. `browser_fill_secret` uses spec 16's argument names (`ref`, `element`, `handle`, `component`, `submit`), maps
    `component` → `FieldRole` (`secret`→Password, `username`→Username, `totp`→Otp), binds the full
    `BrowserSecretBinding` (top, frame and ancestor origins, form action and every `formaction` origin, tab, document
    id) into `call_digest`, passes a re-inspected `tijori_core::BrowserFillTarget` to `VaultAccess::with_browser_fill`,
    discards the server response entirely, and opens a fill window with a session `ScopedScrubber` (spec 04).
    Screenshots are refused from the fill until the browser session ends, not only during the window (spec 14
    INV-18).
24. Chromium sandbox verified via `/proc` command lines and nested `NSpid`, not only `chrome://sandbox`.
25. Images are built by the operator, pinned by base digest and local image id; the daemon never builds images.
26. Only `unix://` runtime sockets in v1; socket discovery is spec 10 §3.5's, this crate only receives the socket.
27. `ConnectAuthorizer` builds spec 07's `EvalInput` (action `egress_connect`, resource `Origin`, context names of
    spec 07 §3, `operator_allowlisted` for allowlist matches) and calls `evaluate_connection`; it is called once per
    dial candidate with the candidate's `ip`. The same authorizer is the connect check of the `http_request` tool
    (`source = daemon_tool`), so there is no `HopAuthorizer` trait and `daromadar-tools` never calls the policy; the
    authorizer is held by `ReqwestHttpClient`, not passed per call. For HttpClient the check runs on every request
    and hop, and the request's connection is never pooled or shared (§7.1); a reqwest resolver hook is not a policy
    point.
28. `daromadar-runtime` declares `daromadar-egress` (to implement `ConnectAuthorizer`) and `daromadar-memory`, never
    `daromadar-sandbox` or `tijori-core`, and names no sandbox type: it calls lifecycle hooks only through its own
    `RunLifecycle` port, which the daemon implements over `SandboxManager`'s `SandboxLifecycle` (resolution A8; spec
    00 R6, spec 12 §17.3), and it neither calls nor implements `SandboxTrustStore`, which `daromadar-daemon`
    implements over spec 13's `ControlStore` (the runtime's volume-taint writes are spec 13 `transition_call`
    `Executing { volume_taint }` and `record_workspace_connection`). Only `daromadar-tools` declares
    egress, sandbox, memory and tijori-core together (brief §2). `daromadar-providers` does not depend on
    `daromadar-egress`.
29. Vault header injection calls `Vault::use_secret(HttpHeaderSink | BasicAuthSink, UseRequest<HttpTarget>, closure)`
    and inserts `HeaderDelivery` into the outgoing `HeaderMap` inside the closure (`VaultHeaderProvider` in
    `daromadar-egress`, the one `SecretHeaderProvider` the daemon wires); no tijori trait is implemented outside
    tijori-core. The request field is `OutboundRequest.vault_header: Option<VaultHeaderSpec { handle, header,
    scheme: HeaderScheme::{Bearer, Basic, Raw} }>`, built by spec 16 §9.3 from its model-facing `vault_auth`
    argument (the names spec 16 already uses). The delivered header name (a string; tijori-core does not depend on
    `http`) is parsed into an `http::HeaderName` and compared with `spec.header`. The closure writes no audit
    record: tijori's `UseGate` commits `vault.secret_used` before the closure runs, and a failing gate
    (`AuditUnavailable` → `SecretRefused("audit_unavailable")`, rendered ERROR, not `vault_pin`, no park) means no
    header is inserted and no connection opened.
30. Per-container proxy and relay tokens are registered as scrubber ephemerals (`proxy:<sandbox_id>`,
    `proxy-relay:<relay_id>`) for the container's lifetime and removed on unregister; exec requests may not override
    the proxy variables.
31. Project volumes carry a durable taint record (spec 13 `daromadar.sandbox_volumes`, PostgreSQL only, only grows);
    mounting a tainted project volume taints the run with `FILE_FROM_NETWORK` before the first workspace tool call;
    writes/execs by tainted runs mark the volume in the transaction of the call's `executing` marker (dispatcher,
    spec 16 `volume_mark`, spec 13 `transition_call`); `workspace_trust` = `network_touched || volume_taint != 0`.
    The owner can clear a record with `daromadar sandbox volume mark-trusted <project>` (re-auth, audit
    `sandbox.volume_marked_trusted`, resolution B9); removing the volume also removes it.
32. One address-class table (`daromadar_types::netblocks`, the §6.4 content) shared by the proxy and spec 07's Cedar
    guardrail generator; single operator key `egress.extra_blocked_cidrs`.
33. Audit strings and payloads are spec 08's: `egress.denied` (with the §6.8 reason mapping), `egress.host_contacted`
    (first allowed connection of a run to a host, in-memory dedupe), `egress.events_dropped` (§4.7),
    `vault.secret_possibly_exposed` (§4.5), `sandbox.volume_marked_trusted` (§4.9). Every other allowed
    connection is telemetry only. The proxy and `HttpClient` write through the `EgressSink` port (§6.8).
34. `PlaywrightBridge` trait defined here (call with `BrowserOp`, page_state, frame_origin, back_target,
    focused_frame_origin, inspect_field, fill_secret, all addressed by `BrowserScope`) as the surface spec 16's
    handlers use; `back_target` reads the bridge's observed per-tab history (a prediction spec 16 checks after the
    call) and `focused_frame_origin` is a fourth fixed §14.5 script; `daromadar-tools` holds
    `Arc<SandboxManager>` for the workspace tools.
35. Configuration keys follow spec 10 §9.2's value rule: durations and sizes are unit strings, no unit suffix in key
    names (`lock_wait`, `memory`, `idle_stop_after`, `connect_timeout`, `max_response_size`, …); CPU limit is
    `cpus` (a float), not `nano_cpus`. The proxy address keys are spec 10's `[egress] bind` + `port`, plus
    `seatbelt_port`; there is no `egress.listen`.
36. The sandbox has no exec-timeout keys. The per-call exec timeout is owned by spec 16's `[tools.workspace_exec]`
    (default 120 s, max 480 s, below `mcp.client_timeout − 60 s`); the driver takes the caller's value, rejects 0, and
    its worst-case deadline (timeout + grace + 2 s + restart) stays below the 540 s MCP backstop. Likewise the
    `http_request` response cap and timeout are spec 16's `[tools.http]`; `[egress.http_client]` covers only daemon
    purposes.
37. Integration gating uses only spec 11 §5.3 variables: container tests in `containers` modules gated by
    `DAROMADAR_IT_DOCKER_HOST` (plus `DAROMADAR_IT_PG_URL` / `DAROMADAR_IT_OTLP_URL` + `DAROMADAR_IT_OTLP_CAPTURE`
    where a test needs them); red-team rows under `redteam::containers::`; Seatbelt tests are macOS-only and take no
    variable. There is no `DAROMADAR_IT_CONTAINERS`.
38. Browser `document_id` (resolution B13) = `"<session_id>:<counter>"`, a per-session navigation counter assigned
    per tab and bumped on every navigation, reload, URL change, tab switch or tab-index shift the bridge observes.
39. `ByoDocker` platform (resolution B9): Docker Desktop and OrbStack (recognised from `/info` or forced with
    `sandbox.platform = "byo-docker"`) only with explicit `relay_target` and `egress.bind` and a passing isolation
    self-test (relay reachable, direct egress
    blocked, host services unreachable); refused otherwise. Relay internet routes (Colima, rootless Podman,
    `ByoDocker`) and unencrypted browser profile volumes are accepted residual risks recorded in spec 14.
40. New port `EgressSink` in `daromadar-egress` (telemetry row + audit append), implemented by the daemon over spec
    08's `OutboxWriter` and `AuditLog`; `SandboxTrustStore` gains `mark_volume_trusted` and `run_is_active` and loses
    `mark_volume` (volume marking moved into the dispatcher's `executing` transaction, as spec 16 §9.5 and spec 13
    `transition_call` do).
41. `ConnectDecision::Allow` carries no taint flag and `before_first_byte(req)` takes one argument; whether an origin
    enters `workspace_origins` is decided atomically at commit time by spec 13 §10.5 `record_workspace_connection`
    (spec 07 §10.4 class 5, spec 12 §17.4). Consequently `EgressAudit::HostContacted` carries `allowed_at_ms` and
    the daemon's `EgressSink` derives spec 08's `before_taint` from the run's `tainted_at_ms`.
42. `SecretApplyError { Vault(&'static str), HeaderMismatch, InvalidHeaderValue }` with a closed code table (§7.3);
    `Sealed` and `Quarantined` both map to `SecretRefused("sealed")`, the one code spec 16 §9.3 renders as
    VAULT_SEALED; `PinViolation` stays `"pin_mismatch"`.
43. `SandboxTrustStore` is implemented by `daromadar-daemon` over spec 13's `ControlStore` and called only by
    `SandboxManager`; the runtime names no sandbox type (spec 12 §17.3, A8). The method → spec 13 mapping table lives
    in §12.2 (moved from spec 12 §17.4); store errors → `SandboxError::TrustStore(<method name>)`, a non-owner
    `mark_volume_trusted` → the new `SandboxError::Forbidden`.
44. Model-download origins are `nuqta_embed::MODEL_ORIGINS` (spec 02 §20.3); daemon-side `http` fills require an
    `insecure_loopback` pin on a loopback IP literal (spec 04 §10.1), never a `localhost` name.
45. Holders are operations, not only turn attempts: `RunHolder { run_id, op: HolderOp::{Turn { turn_id, attempt },
    Exec { call_id }} }`. Each registry holder entry has a `generation` and a `CancellationToken` lease handed out in
    `Authenticated.lease`; clearing or replacing a holder revokes the lease and closes every connection authenticated
    under it (event reason `holder_revoked`). `on_turn_end` and the new `on_exec_end` run revoke → clear holders →
    drain `OpGuard`s (at most `sandbox.drain_timeout`, default `"30s"`, then terminate) → release locks, idempotently;
    attempt k+1 takes a lock over only through attempt k's `on_turn_end`. New `SandboxError::HolderRevoked`; new
    dependency `tokio-util` (MIT) in `daromadar-egress` and `daromadar-sandbox`.
46. `HttpClient::execute_streaming` (Provider only) returns `HttpStreamOutcome` with a body stream; all checks run
    before the first byte as for `execute`; dropping the stream aborts the request; over-cap → final
    `Err(ResponseTooLarge)`; `timeout_ms` is an idle timeout plus `OutboundRequest.stream_deadline_ms` (the caller's
    turn deadline) as an overall cap.
47. Fixed inspector v3 reads every DOM property of the form and document through captured prototype getters (DOM
    clobbering), finds submit controls by form owner over the whole document (`form="<id>"`, `input type=image`),
    and has no try/catch. `fill_secret` never sends `browser_type { submit: true }`; submission is a separate guarded
    evaluate that re-checks the binding and activates the verified default button in one synchronous task.
    Location attributes are read directly because they are unforgeable own properties of `location`, not prototype
    getters (P-SBX-09 extension). `submit = true` requires a form owner (`FieldRejected(submit_without_form)`).
48. `[trust].origins` (including the default package registries) make a destination trusted only for
    `egress_connect` with `source = workspace`; tool-level destinations use `trusted_origins` and `[trust]
    .tool_origins` (spec 07 §10.4 class 3w).
49. §6.4's `name` column is `BlockedRange::name` verbatim: one row per range with a unique kebab-case name
    (`private-10`, `private-172-16`, `private-192-168`, `documentation-test-net-1` … `-3`, `orchid`, `orchid-v2`,
    the `-v6` suffix where an IPv4 name repeats), as `daromadar_types::netblocks` implements it in M0. The earlier
    descriptive names repeated (`private` three times, `loopback`, `link-local`, `multicast`, `benchmarking` and
    `documentation` in both tables) and two rows held several ranges. Addresses outside `2000::/3` that no row
    covers report `outside-global-unicast-v6`.

## Changes from the Gemini draft

- Single `sandbox_internal` network with the missing `host-egress`/`munshi-egress` service → per-sandbox internal
  networks plus a defined relay container and uplink [consult: codex Part 1 specs/10, agy Part 1 specs/06; research:
  sandbox Q1e].
- Proxy bound to `127.0.0.1:3128` on every platform → per-platform bind; Linux internal networks reach host services on
  the gateway, so gateway mode `isolated` [research: sandbox Q1b].
- Containers "resolve DNS inside munshi-egress" implied but not stated → embedded DNS cannot resolve external names, by
  design [research: sandbox Q1c].
- Browser proxy via `HTTP_PROXY` env → explicit `--proxy-server` with host:port only, credential delivered off argv
  [research: sandbox Q3e; spec 14 INV-19].
- `ipc: host` → private IPC with `shm_size` [research: sandbox Q3b].
- Chromium sandbox unspecified (and off by Playwright default) → `--sandbox` plus a fail-closed self-test [research:
  sandbox Q3c].
- Custom ~250-line Playwright worker over an undefined "internal control channel" → official `@playwright/mcp` over
  container stdio via the runtime API [research: sandbox Q2a, Q9e; consult: codex Q14, agy Q14].
- `locator('body').ariaSnapshot()` and "stripping hidden `display:none` prompt-injection traps" → AI-mode snapshots,
  with the statement that visually hidden and aria-hidden-but-visible text is still included [research: sandbox Q4a,
  Q4c].
- "75–90% token savings" claim dropped (no source).
- `browser_fill_secret` "with recordHar/trace masking enabled" → no such masking exists; recording is never enabled and
  the fill has a defined window [research: sandbox Q5a, Q5b].
- `page.url()` as the only check → frame, ancestor and form-action origins read by a clobbering-safe inspector, pin
  check before decrypt, re-check after typing, and a separately guarded submit [consult: codex Q9; research:
  priorart A1c].
- Every browser run records a `.zip` trace and a `playwright_traces` table → dropped [research: sandbox Q5a].
- Hard-blocked list extended (0.0.0.0/8, documentation, benchmarking, reserved, NAT64, 6to4, Teredo, ORCHID, site-local)
  and each range justified; "defeating DNS rebinding" → resolve once, validate all, dial validated, mixed set denied
  [research: priorart A1b; consult: codex Q14].
- `SandboxDriver` with two methods → full lifecycle trait, mock and Seatbelt driver [research: sandbox Q8].
- Long-lived compose services `munshi-workspace` / `munshi-browser` with `restart: unless-stopped` and shared volumes →
  workspace per run, browser per profile, daemon-managed, orphan reaping [consult: codex Q14, agy Q14].
- `/var/run/docker.sock` assumed → discovery order with Colima and Podman (spec 10 §3.5); Colima on Intel macOS;
  Podman 6 and Apple `container` excluded on Intel; Docker Desktop / OrbStack only behind an isolation self-test
  [research: sandbox Q7a, Q7b, Q7e].
- `http_fetch` → `http_request` that never follows redirects (an approval bound to one origin never reaches another),
  vault header injection through tijori's sealed `HttpHeaderSink` / `BasicAuthSink` closures, response caps (brief §5;
  spec 16 §5.4.6).
- Implicit trust of persistent workspace state → durable per-volume taint record, so files written by tainted runs
  taint later readers (spec 14 INV-10).
- Proxy credentials in container environments were unprotected → registered with the scrubber (spec 14 INV-02).
- Egress logic moved from `munshi-sandbox::egress` into its own crate `daromadar-egress` (brief §2).
- `EgressError::ForbiddenPrivateIp` → `BlockedAddress { range }` / `MixedResolution`.
- Names: `munshi-*` → `daromadar-*`, `munshid` → `daromadar serve`.

## Open questions

None. The five round-1 questions are settled by the round-2 resolution sheet: relay internet route and unencrypted
profile volumes are accepted residual risks (B9), Docker Desktop / OrbStack are `ByoDocker` behind the isolation
self-test (B9), `sandbox volume mark-trusted` clears a volume record (B9), and question 5 (workspace egress in a clean
run) is resolved by B11: the origin of the connection whose commit sets `FILE_FROM_NETWORK` stays usable for that
run's workspace traffic (decided at commit time, §6.6, spec 07 §10.4 class 5). Facts still to confirm are the probes
in §16.
