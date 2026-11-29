# Research track: Container sandbox networking, Playwright hardening, runtimes

Read-only fact-check of the Gemini-drafted specs, run on 2026-11-29 against primary sources.
Each decision-critical finding was then re-checked by an independent skeptic agent;
its verdict and any correction are shown under the finding. Findings are research notes,
not decisions: the decisions are in the specs.

## Summary

Checked against primary sources (docs.docker.com, docs.podman.io, lima-vm.io, the Colima, Lima, Apple container and Codex repos, playwright.dev, and the playwright-core 1.65.1 and @playwright/mcp 0.0.86 published code, plus the crates.io, npm and MCR registries) on 2026-11-29. The machine this ran on is x86_64 with macOS 26.7.3.

The overall design holds up. Six points need changing in the spec:

(1) **Linux: the relay is optional, and host exposure is the real risk.** Containers on a Docker internal network can reach host services on the bridge gateway IP, including anything the host binds to 0.0.0.0. The daemon proxy can bind that bridge IP directly. You need gateway mode "isolated" (or host firewall rules) plus a relay if you want to close off the host.

(2) **Embedded DNS does not resolve external names.** Since Engine 25.0.5 it does not forward external lookups for containers that are only on internal networks, and Podman answers NXDOMAIN. Everything must use the proxy by hostname.

(3) **Playwright turns the Chromium sandbox off by default** ("chromiumSandbox ... Defaults to `false`"). The official MCP image also runs `--no-sandbox`. The worker must pass `chromiumSandbox: true`, together with Playwright's seccomp profile. That profile also allows ptrace unconditionally.

(4) **`--ipc=host` shares the host's IPC namespace.** Use `--shm-size` (for example 1–2 GB) with a private IPC namespace instead.

(5) **Ref-based snapshots are now public API.** `ariaSnapshot({mode:'ai'})` emits `[ref=eN]` and `page.getByRef('eN')` (v1.64) resolves it, internally the `aria-ref=` selector. In AI mode, elements that are aria-hidden but visible are still included. Input values, including password fields, appear in the snapshot text.

(6) **Traces and HAR have no masking at all.** Trace DOM snapshots store every input/textarea `.value`. "recordHar/trace masking" does not exist. The only masking anywhere is the screenshot `mask` option and the MCP server's own response-text redaction.

Versions: Playwright 1.65.1 (Apache-2.0), images `mcr.microsoft.com/playwright:v1.65.1-noble` (also jammy and resolute). @playwright/mcp 0.0.86 (Apache-2.0), image `mcr.microsoft.com/playwright/mcp`. bollard 0.21.1 (Apache-2.0, supports Podman). chromiumoxide 0.9.1 (MIT OR Apache-2.0, tokio only). playwright-rs 0.21.1 (Apache-2.0, pre-1.0, wraps the Node driver).

| Runtime | License | Intel Mac | Docker-compatible socket |
|---|---|---|---|
| Colima v0.10.3 | MIT | yes | `$HOME/.colima/default/docker.sock` |
| Lima v2.3.0 | Apache-2.0 | yes (no Intel-specific caveat in docs) | through a template (path unverified) |
| Rancher Desktop v1.25.0 | Apache-2.0 | yes (x86_64 with VT-x, macOS 13+) | path unverified |
| Podman 6 (v6.2.1) | Apache-2.0 | **dropped**; Podman 5.8 gets fixes until about June 2027 | path unverified |
| Docker Desktop | proprietary; free for personal use and companies with <250 employees AND <$10M revenue | yes | `/var/run/docker.sock` only if enabled in settings |
| OrbStack | closed source; paid for commercial use | separate Intel build; macOS 14+ | `/var/run/docker.sock` symlink |
| Apple `container` 1.7.1 | — | **no** ("You need a Mac with Apple silicon") | — |

sandbox-exec is marked DEPRECATED in its man page, but Codex (`/usr/bin/sandbox-exec`, deny-default profile) and Claude Code (Seatbelt plus a host proxy reached via HTTP(S)_PROXY) both depend on it. It is fine as a dev-only driver. Using the official MCP server as a supervised MCP-over-stdio backend is feasible and probably less work than writing your own worker.

## Findings

### Q1a — A bridge network with internal:true has no direct WAN/LAN route

- **Verdict:** confirmed (confidence high)

docker network create reference: "Containers on an internal network may communicate between each other, but not with any other network, as no default route is configured and firewall rules are set up to drop all traffic to or from other networks." Engine 25.0.0 notes: "Containers connected only to internal networks will now have no default route set, making the `connect` syscall fail-fast." Compose: "`internal`, when set to `true`, lets you create an externally isolated network." Podman --internal (bridge): "IP forwarding is disabled on the bridge interface instead of setting up a firewall." / "No default route will be added to the container."

Sources: https://docs.docker.com/reference/cli/docker/network/create/; https://docs.docker.com/engine/release-notes/25.0/; https://docs.docker.com/reference/compose-file/networks/; https://docs.podman.io/en/latest/markdown/podman-network-create.1.html

### Q1b — On an internal network the host itself is not reachable (implicit in the draft)

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

docker network create: "Communication with the gateway IP address (and thus appropriately configured host services) is possible, and the host may communicate with any container IP directly." Port-publishing doc: "containers in the network can access host services listening on that bridge address (including services listening on "any" host address, `0.0.0.0` or `::`)." Also: "Mode `isolated` can only be used when the network is also created with CLI flag `--internal`" and "No address is assigned to the bridge when the network is created with gateway mode `isolated`." The driver option is com.docker.network.bridge.gateway_mode_ipv4 / _ipv6. Engine 25.0.4: "Restore IP connectivity between the host and containers on an internal bridge network." The docs fetched did not state the minimum engine version for 'isolated'.

**Spec impact proposed:** On Linux, state that internal-network containers can reach every host service bound to the bridge IP or 0.0.0.0. Either create the sandbox networks with com.docker.network.bridge.gateway_mode_ipv4=isolated (and _ipv6) and keep the relay, or keep the gateway and bind the daemon proxy ONLY to that bridge IP, plus host firewall rules (nftables/iptables INPUT on the bridge interface) allowing only tcp/3128. Never bind the proxy to 0.0.0.0.

Sources: https://docs.docker.com/reference/cli/docker/network/create/; https://docs.docker.com/engine/network/port-publishing/; https://docs.docker.com/engine/network/drivers/bridge/; https://docs.docker.com/engine/release-notes/25.0/

### Q1c — Embedded DNS behaviour on internal networks: can containers still resolve external names?

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Docker 25.0.5 (CVE-2024-29018): "Do not forward requests to external DNS servers for a container that is only connected to an 'internal' network. Previously, requests were forwarded if the host's DNS server was running on a loopback address, like systemd's 127.0.0.53." General: "The embedded DNS server address is `127.0.0.11`." Podman/aardvark-dns with --internal: "aardvark-dns will only resolve container names with this option enabled. Other queries will be answered with `NXDOMAIN`."

**Spec impact proposed:** State that containers cannot resolve external names (they only see container names) and that this is intended. All tools must use the proxy by hostname (CONNECT host:port), with DNS resolved by the daemon. Tools that ignore proxy env vars or resolve before connecting will fail closed. Require Docker Engine >= 25.0.5.

Sources: https://docs.docker.com/engine/release-notes/25.0/; https://docs.docker.com/engine/network/; https://docs.podman.io/en/latest/markdown/podman-network-create.1.html

### Q1d — host.docker.internal / host-gateway / host.lima.internal / host.containers.internal semantics per platform

- **Verdict:** new_info (confidence medium) — decision-critical
- **Skeptic re-check:** weakened

Docker run: "The `--add-host` flag supports a special `host-gateway` value that resolves to the internal IP address of the host." "It's conventional to use `host.docker.internal` as the hostname referring to `host-gateway`." Docker Desktop: `host.docker.internal` "Resolves to the internal IP address of your host"; `gateway.docker.internal` "Resolves to the gateway IP of the Docker VM". Lima user-mode network: host at 192.168.5.2 = `host.lima.internal`; reachability "includes services that listen only on the host's `127.0.0.1`" (can be disabled with networkOpts.hostLoopback:false, VZ only). Podman: host-gateway "is also used by Podman to automatically add the `host.containers.internal` and `host.docker.internal` hostnames to `/etc/hosts`"; with pasta, "--map-guest-addr 169.254.1.2 is passed by default" and "--no-map-gw is also assumed by default". No official Colima document states its host.docker.internal mapping; a third-party summary says 192.168.5.2, and a ddev PR reported a regression.

**Spec impact proposed:** Add a per-platform table. Linux Docker: relay uses extra_hosts 'host.docker.internal:host-gateway'; the proxy binds the docker0/bridge IP (or the internal network's gateway IP if not isolated). Docker Desktop Mac: relay targets host.docker.internal; the proxy can bind 127.0.0.1 (verify). Colima/Lima: relay targets host.lima.internal / 192.168.5.2; the proxy can bind 127.0.0.1, because Lima forwards host loopback by default. Podman: host.containers.internal (pasta maps 169.254.1.2). Make the target configurable and probe it at startup.

**Skeptic correction:** Confirmed: docker run docs say --add-host supports host-gateway and that host.docker.internal is the convention; Docker Desktop doc says host.docker.internal "Resolves to the internal IP address of your host gateway" (the finding says 'of your host'; current wording is 'your host gateway') and gateway.docker.internal resolves to the gateway IP of the Docker VM; Lima doc says host IP 192.168.5.2 is the loopback of the host and reachable as host.lima.internal; Podman doc says host-gateway is used to add host.containers.internal and host.docker.internal to /etc/hosts, and --map-guest-addr 169.254.1.2 is passed by default. Unverified: Colima's mapping, whether the proxy can bind 127.0.0.1 on Docker Desktop, and whether host.docker.internal is reachable from an internal-only container on Desktop. The spec recommendations that the proxy 'can bind 127.0.0.1' on Docker Desktop/Colima are therefore unverified and should be probed at startup rather than asserted.

<details><summary>Skeptic evidence</summary>

Re-fetched docker run, Docker Desktop networking how-tos, Lima user-mode network and Podman run pages; quotes match apart from the wording noted. I did not fetch the Colima docs or ddev PR, and the hostLoopback:false option was not re-checked.

</details>

Sources: https://docs.docker.com/reference/cli/docker/container/run/; https://docs.docker.com/desktop/features/networking/networking-how-tos/; https://lima-vm.io/docs/config/network/user/; https://docs.podman.io/en/latest/markdown/podman-run.1.html; https://github.com/ddev/ddev/pull/6031

### Q1e — A tiny dual-homed relay container forwarding :3128 to the host proxy is the correct pattern

- **Verdict:** partially_correct (confidence medium) — decision-critical
- **Skeptic re-check:** unverifiable

Docker docs describe joining multiple networks (frontend on a bridge with external access, backend on an --internal network) as the standard topology, but publish no specific 'single egress proxy' recipe. The usual realisation is a proxy container on both networks. With the proxy on the HOST: on Linux the relay is unnecessary unless you use gateway_mode isolated, because the gateway IP already reaches host services. On Docker Desktop, Colima and Lima the bridge gateway lives inside the Linux VM, not on the macOS host, so a relay on a normal (NAT) bridge that dials host.docker.internal / host.lima.internal is needed. Whether host.docker.internal is reachable from an internal-only container on Desktop was not verified; it is probably not, since there is no default route. The relay must be a pure TCP forwarder (socat/minimal Rust) to a single fixed destination, so the daemon still enforces policy. Separate concern: ICC on the shared internal network lets the workspace container reach the browser container (e.g. a debugging port).

**Spec impact proposed:** Keep the relay, but specify it as a fixed-destination TCP forwarder with read-only rootfs, cap_drop ALL and no shell. Make it mandatory on macOS VMs and on Linux when gateway_mode=isolated. Put workspace and browser on SEPARATE internal networks (each with the relay), or set com.docker.network.bridge.enable_icc=false, so they cannot reach each other. Add a proxy auth token per container so the daemon can tell which sandbox is calling.

<details><summary>Skeptic evidence</summary>

This finding is a design assessment, not a citable fact. I confirmed its building blocks: internal networks drop traffic to other networks, and the gateway IP stays reachable (Q1b). I did not find or verify the docs wording about multi-network frontend/backend topology, the Desktop/Colima claim that the bridge gateway lives inside the VM, or that ICC lets workspace reach browser (enable_icc was not fetched). The finding itself marks Desktop reachability of host.docker.internal from an internal-only container as unverified, and I could not test it.

</details>

Sources: https://docs.docker.com/engine/network/; https://docs.docker.com/reference/cli/docker/network/create/; https://docs.docker.com/engine/network/drivers/bridge/

### Q1f — Port publishing for containers attached only to an internal network

- **Verdict:** unverifiable (confidence low)

None of the fetched Docker pages (network create, bridge driver, port-publishing, packet filtering) states whether -p works for internal-only containers. The host can reach container IPs directly on Linux ("the host may communicate with any container IP directly"), which removes the need to publish ports on Linux. On macOS VMs container IPs are not reachable from the macOS host.

**Spec impact proposed:** Do not design anything that relies on published ports for sandbox containers; use the Docker API stdio channel instead (see Q2).

Sources: https://docs.docker.com/reference/cli/docker/network/create/; https://docs.docker.com/engine/network/port-publishing/

### Q2a — A control channel over Docker API attach/exec stdio (bollard) works for a container with no routable network

- **Verdict:** confirmed (confidence high)

Docker Engine API ContainerAttach: "This endpoint hijacks the HTTP connection to transport `stdin`, `stdout`," and "stderr". When TTY is disabled "the HTTP Content-Type header is set to application/vnd.docker.multiplexed-stream ... The stream consists of a series of frames, each containing a header and a payload." "header := [8]byte{STREAM_TYPE, 0, 0, 0, SIZE1, SIZE2, SIZE3, SIZE4}". With a TTY the stream is raw and not multiplexed. Query params logs/stream/stdin/stdout/stderr all default to false. bollard demuxes the frames into LogOutput::{StdErr, StdOut, StdIn, Console} (Console = TTY mode). Microsoft's own playwright-mcp docs run the server over stdio with `docker run -i --rm --init ...`.

**Spec impact proposed:** Specify: create the container with tty=false, open_stdin=true, attach_stdin=true, stdin_once=false. Attach BEFORE start, or use logs=true, so early output is not lost. Use stdout for JSON-RPC only and stderr for logs. Frame messages with newline-delimited JSON (MCP stdio) or length prefixes, because demux frames do not align with message boundaries. Handle reconnect and detach (detachKeys) and container restart. Never use TTY: it echoes input, translates CRLF and merges streams.

Sources: https://docs.docker.com/reference/api/engine/version/v1.47.yaml; https://docs.rs/bollard/latest/bollard/container/enum.LogOutput.html; https://github.com/microsoft/playwright-mcp

### Q2b — bollard works with Podman's socket; current version and license

- **Verdict:** confirmed (confidence medium)

crates.io: bollard max_stable_version 0.21.1 (published 2026-08-16), license "Apache-2.0", repo github.com/fussybeaver/bollard. README: "This library supports both Docker and Podman as first-class container runtimes", with "automatic socket discovery for rootless Podman" and `Docker::connect_with_podman_defaults()`. API schema: "latest `1.52` documentation schema". Podman's compat attach handler (containers_attach.go) exists, but its source carries a TODO saying parameter parsing may differ from Docker's. No specific bollard+Podman attach bug was found.

**Spec impact proposed:** Pin bollard 0.21.x. Add integration tests for attach and stdin half-close against Docker Engine, Colima and rootless Podman 5.8/6. Note that Podman 6 has no Intel Mac support (Q7).

Sources: https://crates.io/api/v1/crates/bollard; https://github.com/fussybeaver/bollard; https://sources.debian.org/src/libpod/4.3.1%2Bds1-8%2Bdeb12u1/pkg/api/handlers/compat/containers_attach.go

### Q3a — Official Playwright Docker guidance for untrusted sites: non-root, seccomp profile, --ipc=host, --init, SYS_ADMIN

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

playwright.dev/docs/docker: "It is not recommended to use this Docker image to visit untrusted websites." "Using `--ipc=host` is recommended when using Chromium." The "`--init` Docker flag is recommended to avoid special treatment for processes with PID=1." "For web scraping or crawling, we recommend to create a separate user inside the Docker container" (examples use `--user pwuser`). Seccomp: `--security-opt seccomp=seccomp_profile.json`, a file "needed to run Chromium with sandbox". SYS_ADMIN is suggested only for odd launch errors "when developing locally". The repo's seccomp_profile.json has defaultAction SCMP_ACT_ERRNO and unconditionally allows ['clone','setns','unshare'] and also ['ptrace'] (minKernel 4.8). Dockerfile.noble creates pwuser but sets no USER line (runs as root by default).

**Spec impact proposed:** Cite the official warning. Run as a non-root uid (pwuser or a custom image), use --init, apply a custom seccomp profile derived from Playwright's (consider removing the unconditional ptrace allow), and never add SYS_ADMIN.

Sources: https://playwright.dev/docs/docker; https://raw.githubusercontent.com/microsoft/playwright/main/utils/docker/seccomp_profile.json; https://raw.githubusercontent.com/microsoft/playwright/main/utils/docker/Dockerfile.noble

### Q3b — Browser container uses ipc: host

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

docker run: "host" | "Use the host system's IPC namespace." versus "private" | "Own private IPC namespace." and `--shm-size` "Size of /dev/shm". Playwright recommends --ipc=host only to avoid running out of /dev/shm memory. Sharing the host (or VM) IPC namespace exposes SysV IPC and POSIX shm to and from the host, which is a real weakening for an untrusted-content sandbox. Docker docs carry no dedicated security warning; the only note is that namespaced sysctls are disallowed with --ipc=host.

**Spec impact proposed:** Replace 'ipc: host' with 'ipc: private' (or none plus tmpfs) and 'shm_size: 1gb' (tune 512m–2g). Alternatively launch Chromium with '--disable-dev-shm-usage' (writes to /tmp; needs a writable tmpfs under read-only rootfs).

Sources: https://docs.docker.com/reference/cli/docker/container/run/; https://playwright.dev/docs/docker

### Q3c — Chromium can keep its own sandbox enabled under cap_drop ALL + no-new-privileges with the seccomp profile

- **Verdict:** partially_correct (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

Playwright's profile exists to allow clone/setns/unshare without CAP_SYS_ADMIN, which Chromium's user-namespace sandbox needs (the default Docker profile ties these to CAP_SYS_ADMIN). This avoids the setuid helper, which no-new-privileges would break. BUT Playwright disables the sandbox by default: types.d.ts says `chromiumSandbox?: boolean` "Enable Chromium sandboxing. Defaults to `false`." The official MCP image's ENTRYPOINT is ["/usr/bin/tini","-s","--","node","/app/cli.js","--headless","--browser","chromium","--no-sandbox"]. No official doc explicitly confirms that the combination cap_drop ALL + no-new-privileges + this profile works. It also depends on the host or VM kernel allowing unprivileged user namespaces; Ubuntu 23.10+ AppArmor restrictions may block them (not verified).

**Spec impact proposed:** Require launch({ chromiumSandbox: true }) (or '--sandbox' for the MCP server). Add a startup self-test that fails closed if the sandbox is off (e.g. check chrome://sandbox, or that the renderer is in a separate user and pid namespace). Document the kernel or AppArmor userns prerequisite.

Sources: https://unpkg.com/playwright-core@1.65.1/types/types.d.ts; https://raw.githubusercontent.com/microsoft/playwright-mcp/main/Dockerfile; https://raw.githubusercontent.com/microsoft/playwright/main/utils/docker/seccomp_profile.json

### Q3d — Current Playwright version, image tag naming, license

- **Verdict:** new_info (confidence high)

npm playwright latest = 1.65.1, license Apache-2.0. The MCR tag list contains v1.65.1, v1.65.1-noble, v1.65.1-jammy, v1.65.1-resolute (each also -amd64/-arm64). The docs page still shows the example ":v1.64.1-noble - Playwright v1.64.1 release docker image based on Ubuntu 24.04 LTS (Noble Numbat)". Pattern: mcr.microsoft.com/playwright:v<version>-<ubuntu-codename>.

**Spec impact proposed:** Pin mcr.microsoft.com/playwright:v1.65.1-noble (by digest) and keep the npm 'playwright' version identical.

Sources: https://registry.npmjs.org/playwright/latest; https://mcr.microsoft.com/v2/playwright/tags/list; https://playwright.dev/docs/docker

### Q3e — Setting HTTP_PROXY/HTTPS_PROXY env in the browser container routes Chromium through the proxy; DNS behaviour

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** unverifiable

Playwright docs configure the proxy through launch or context options only: `chromium.launch({ proxy: { server: 'http://myproxy.com:3128', ... } })` and `browser.newContext({ proxy: ... })`. Env vars are not mentioned. The Playwright source turns the option into `--proxy-server=${proxy.server}` (+ `--proxy-bypass-list`). Chromium Linux proxy doc: outside GNOME/KDE, settings "can be configured using command-line flags or environment variables" (the man page has details). Chromium net/docs/proxy.md: "When using an HTTP proxy in Chrome, name resolution is always deferred to the proxy." With CONNECT, "the hostname of the target URL is sent to the proxy server in the clear". SOCKSv5: "name resolution is always done proxy side".

**Spec impact proposed:** For the browser, pass the proxy explicitly in launch options: proxy:{server:'http://relay:3128', bypass:''}. Do not rely on env vars. Keep HTTP(S)_PROXY env for the workspace container's tools. DNS then happens at the daemon, which fits the internal-network DNS behaviour in Q1c.

<details><summary>Skeptic evidence</summary>

I did not re-fetch Playwright network docs, the Chromium proxy docs, or the --proxy-server code path, so I could neither confirm nor refute. Supporting evidence that I did see: the MCP README documents --proxy-server and --proxy-bypass as explicit options, consistent with passing the proxy via launch options. The Chromium DNS-deferral quotes (net/docs/proxy.md) were not re-checked.

</details>

Sources: https://playwright.dev/docs/network; https://unpkg.com/playwright-core@1.65.1/lib/coreBundle.js; https://chromium.googlesource.com/chromium/src/+/HEAD/docs/linux/proxy_config.md; https://chromium.googlesource.com/chromium/src/+/HEAD/net/docs/proxy.md

### Q4a — Use locator('body').ariaSnapshot() annotated with [ref=e14] refs

- **Verdict:** partially_correct (confidence high)

locator.ariaSnapshot ("Added in: v1.49") options: boxes (v1.60), depth (v1.59), mode "ai"|"default" (v1.59), signal (v1.62), timeout. types.d.ts: mode "ai" "returns a snapshot optimized for AI consumption: including element references like `[ref=e2]` and snapshots of `<iframe>`s". page.ariaSnapshot also exists (v1.59), as does ariaSnapshotJSON. Plain ariaSnapshot() without mode:'ai' emits no refs. MCP docs: ref format "`e` followed by a number, optionally prefixed by a frame id (`e1`, `e15`, `f2e7`)", "Valid until the page changes". Stale ref error: "Ref <ref> not found in the current page snapshot. Try capturing new snapshot."

**Spec impact proposed:** Use page.ariaSnapshot({ mode: 'ai', depth?, boxes? }), not locator('body').ariaSnapshot(). Treat refs as valid only until the next snapshot or navigation.

Sources: https://playwright.dev/docs/api/class-locator#locator-aria-snapshot; https://playwright.dev/docs/api/class-page#page-aria-snapshot; https://unpkg.com/playwright-core@1.65.1/types/types.d.ts; https://playwright.dev/mcp/snapshots

### Q4b — A ref can be resolved back to a locator via an aria-ref=eN selector; public and stable enough for a custom worker

- **Verdict:** confirmed (confidence high)

Public API since v1.64: page.getByRef(ref) "Locate element by its aria ref. Refs like `[ref=e2]` are reported by page.ariaSnapshot() when called with the `"ai"` mode, and resolve against the latest snapshot taken in the element's frame." Example `await page.getByRef('e2').click();`. Implementation in playwright-core 1.65.1: `getByRef(ref) { return this.locator(`aria-ref=${ref}`); }`. The MCP backend calls `this.page.getByRef(param.target)`.

**Spec impact proposed:** Use page.getByRef() (public, v1.64+) instead of the internal 'aria-ref=' selector or _snapshotForAI. Require Playwright >= 1.64.

Sources: https://unpkg.com/playwright-core@1.65.1/types/types.d.ts; https://playwright.dev/docs/api/class-page; https://unpkg.com/playwright-core@1.65.1/lib/coreBundle.js

### Q4c — ARIA snapshot strips hidden (display:none / aria-hidden) prompt-injection text

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Source (generateAriaTree / toInternalOptions, playwright-core 1.65.1): default mode uses visibility "aria" (drops elements hidden for ARIA, i.e. display:none, visibility:hidden, aria-hidden). mode "ai" uses `visibility: "ariaOrVisible"`, so an element that is aria-hidden but visually rendered IS included, annotated with `aria-hidden`. Visibility means computeBox().visible (non-zero box); text nodes are kept if their range has width>0 and height>0. So opacity:0, off-screen, clipped, 1px and same-colour-as-background text are all still emitted. Also: for INPUT/TEXTAREA (except checkbox/radio/file) `result.children = [element.value]`, and type=password maps to role textbox, so field values (including passwords) appear in the snapshot.

**Spec impact proposed:** Drop the claim that snapshots strip hidden prompt-injection text. Say they drop display:none and visibility:hidden content only, and that in 'ai' mode they still include aria-hidden-but-visible content and every visually concealed trick. Treat all snapshot text as untrusted. Redact filled secret values (and password-field values) from snapshots before they reach the LLM.

Sources: https://unpkg.com/playwright-core@1.65.1/lib/coreBundle.js

### Q5a — Secrets are filled 'with recordHar/trace masking enabled'

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Playwright 1.65.1 has no masking or redaction option for tracing or HAR. The types only contain the screenshot `mask?: Array<Locator>` / `maskColor` options. recordHar options: content "omit"|"embed"|"attach", mode "full"|"minimal", urlFilter. Trace viewer docs: Network tab shows "request headers, response headers, request body and response body", and "Playwright captures a set of complete DOM snapshots for each action." The snapshotter source (snapshotterInjected.ts) does, for every INPUT/TEXTAREA, `attrs[kValueAttribute] = value2` with kValueAttribute = "__playwright_value_", with no password exception. The only 'redact' code in the bundle is the MCP layer's redactSecrets / redactUrlParams, which apply to MCP response text and saved files, not to traces or HAR.

**Spec impact proposed:** Remove the claim. Policy: stop tracing (tracing.stop / stopChunk) and HAR, or never enable them, on contexts where secrets are filled. Alternatively run secret steps in a separate context with no tracing, HAR or video. Treat any trace/HAR/video as secret-bearing (encrypt at rest, short retention). Post-process HAR to strip request bodies and Authorization/Cookie headers. Mask screenshots with `mask` locators. Never log fill arguments.

Sources: https://unpkg.com/playwright-core@1.65.1/types/types.d.ts; https://unpkg.com/playwright-core@1.65.1/lib/coreBundle.js; https://playwright.dev/docs/trace-viewer

### Q5b — Traces record the value passed to locator.fill()

- **Verdict:** partially_correct (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

Confirmed from source: the input's resulting value is stored in DOM snapshots (__playwright_value_). The trace action log also records API call parameters (the trace viewer shows each action's locator and call details); I did not separately confirm from docs that the fill `value` argument appears in the call parameters. HAR stores request bodies for POSTed forms in mode full (docs-level statement not fetched; based on the HAR format). Videos and screencasts show password fields as masked dots only if the page uses type=password; TOTP or text fields show plaintext.

**Spec impact proposed:** Assume traces, HAR and video all contain secrets once a fill happens in a recorded context (see Q5a).

Sources: https://unpkg.com/playwright-core@1.65.1/lib/coreBundle.js; https://playwright.dev/docs/trace-viewer

### Q6a — Rust Playwright clients vs a small Node worker

- **Verdict:** new_info (confidence high)

crates.io: playwright-rs 0.21.1 (updated 2026-11-19, Apache-2.0, github.com/padamson/playwright-rust). README: "Pre-1.0, API stabilizing", "a thin JSON-RPC client to the same server playwright-python, playwright-java and playwright-dotnet use" (it still needs the Node driver over stdio). Badge shows Playwright 1.65.1. Its README does not mention ariaSnapshot or getByRole. The older crate 'playwright' (octaltree) is 0.0.20, last updated 2022-08-20, so it is abandoned.

**Spec impact proposed:** Inside the container, prefer the Node worker (or the official MCP server, Q9). Any Rust client still ships Node and the driver into the container, so it would only move the RPC boundary.

Sources: https://crates.io/api/v1/crates/playwright-rs; https://github.com/padamson/playwright-rust; https://crates.io/api/v1/crates/playwright

### Q6b — Pure-Rust CDP route (chromiumoxide)

- **Verdict:** new_info (confidence medium)

crates.io: chromiumoxide 0.9.1 (updated 2026-02-25), license "MIT OR Apache-2.0". README: "The current API still lacks some functionality", "chromiumoxide only supports the tokio runtime". The repo showed about 45 open issues and 21 open PRs, with no GitHub Releases. Compared with Playwright it lacks: actionability auto-waiting, Playwright's AI ARIA snapshot with refs and getByRef, tracing (.zip) and trace viewer, HAR recording, locator engines (getByRole and friends), Firefox and WebKit, and the proxy/context plumbing. These gaps are inferred from the README's silence and Playwright's own features; the crate has CDP Accessibility domain access only.

**Spec impact proposed:** Keep chromiumoxide out of v1. Mention it only as a fallback, not the primary path.

Sources: https://crates.io/api/v1/crates/chromiumoxide; https://github.com/mattsse/chromiumoxide

### Q7a — Colima on Intel macOS (license, x86_64, VZ vs QEMU, socket)

- **Verdict:** confirmed (confidence high)

LICENSE: "MIT License". README: "Support for Intel and Apple Silicon macOS, and Linux." FAQ: "Colima supports and works on both Intel and Apple Silicon Macs." and "Colima requires macOS 13 or newer" (also requires Lima and QEMU). Latest release tag v0.10.3. Socket: "Docker socket is located at `$HOME/.colima/default/docker.sock`" (v0.4.0+); `export DOCKER_HOST="unix://$HOME/.colima/default/docker.sock"`. Lima: "Starting with Lima v1.0, Lima will use VZ by default on macOS (>= 13.5)". The Colima README lists vz and krunkit (krunkit and GPU features are Apple Silicon only). Colima's default vmType was not stated in the fetched docs.

**Spec impact proposed:** Make Colima (MIT) the recommended permissive runtime on Intel Mac. In bollard, use connect_with_socket("$HOME/.colima/default/docker.sock") or honour DOCKER_HOST and docker contexts.

Sources: https://github.com/abiosoft/colima; https://raw.githubusercontent.com/abiosoft/colima/main/docs/FAQ.md; https://raw.githubusercontent.com/abiosoft/colima/main/LICENSE; https://lima-vm.io/docs/config/vmtype/; https://github.com/abiosoft/colima/releases/latest

### Q7b — Podman with podman machine supports Intel Mac (Apache-2.0)

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Podman Desktop blog: Podman v6.0.0 "has removed support for Intel-based Macs, and will no longer publish an installer." Maintainers will "extend upstream support of the v5.8 series of releases until the 2nd week of June in 2027" (CVE and critical fixes only). Latest upstream tag v6.2.1. The repo moved to github.com/podman-container-tools/podman. Per secondary reporting, Podman 6 also changes the default macOS machine provider to libkrun.

**Spec impact proposed:** Remove Podman machine as a supported Intel-Mac runtime, or limit it to Podman 5.8 until about June 2027. Keep rootless Podman as a supported Linux runtime.

Sources: https://podman-desktop.io/blog/intel-mac-podman-6-transition; https://github.com/podman-container-tools/podman/releases/latest

### Q7c — Lima / Rancher Desktop on Intel Mac

- **Verdict:** confirmed (confidence high)

Lima LICENSE: Apache License 2.0, latest v2.3.0. Rancher Desktop LICENSE: Apache License 2.0, latest v1.25.0. Install docs: "macOS 13 (Ventura) or higher" and "Apple Silicon (aarch64) or Intel (x86_64) CPU with VT-x." Rancher Desktop's socket path (~/.rd/docker.sock) was not confirmed in the fetched docs.

**Spec impact proposed:** List Lima (docker template) and Rancher Desktop (moby engine) as alternative permissive runtimes, discovered via DOCKER_HOST or docker context.

Sources: https://raw.githubusercontent.com/lima-vm/lima/master/LICENSE; https://raw.githubusercontent.com/rancher-sandbox/rancher-desktop/main/LICENSE; https://docs.rancherdesktop.io/getting-started/installation/

### Q7d — Docker Desktop and OrbStack licensing and Intel support

- **Verdict:** new_info (confidence high)

Docker Desktop is free for "Small businesses (fewer than 250 employees AND less than $10 million in annual revenue)", "Personal use", "Education", "Non-commercial open source projects". Mac install docs list 'Mac with Intel chip' requirements with no deprecation notice, and support "the current and two previous major macOS releases". Settings: "Allow the default Docker socket to be used" "Creates `/var/run/docker.sock"`; "the default Docker socket isn't created" by default. OrbStack FAQ: "OrbStack is a closed-source product"; personal use free; "You must purchase a license for freelance, business, and commercial use" ($8/user/month); separate Intel and Apple Silicon builds; macOS 14.0+; /var/run/docker.sock symlink when admin access is granted.

**Spec impact proposed:** Support them as BYO runtimes through socket or context discovery; do not bundle or require them.

Sources: https://docs.docker.com/subscription/desktop-license/; https://docs.docker.com/desktop/setup/install/mac-install/; https://docs.docker.com/desktop/settings-and-maintenance/settings/; https://docs.orbstack.dev/faq

### Q7e — Apple's 'container' tool on Intel

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

apple/container README: "You need a Mac with Apple silicon to run `container`." and it "is designed to run on macOS 26 or later". Latest tag 1.7.1. It also does not expose a Docker Engine API socket (not verified, but nothing in the README suggests one).

**Spec impact proposed:** Exclude Apple container from the Intel-Mac target. If kept at all, make it a separate future driver for Apple Silicon.

Sources: https://raw.githubusercontent.com/apple/container/main/README.md; https://github.com/apple/container/releases/latest

### Q8 — sandbox-exec/Seatbelt as a dev-only macOS sandbox driver; how Codex and Claude Code use it

- **Verdict:** confirmed (confidence high)

Local `man sandbox-exec` (macOS 26.7.3): "sandbox-exec – execute within a sandbox (DEPRECATED)" ... "Developers who wish to sandbox an app should instead adopt the App Sandbox feature". The binary is still present at /usr/bin/sandbox-exec. Codex (codex-rs/sandboxing/src/seatbelt.rs): `MACOS_PATH_TO_SEATBELT_EXECUTABLE: &str = "/usr/bin/sandbox-exec"`, includes seatbelt_base_policy.sbpl ("(deny default)", "inspired by Chrome's sandbox policy") plus a separate network policy and proxy and unix-socket allowances. Claude Code docs: "macOS: uses Seatbelt for sandbox enforcement"; "Network: No direct route out. Connections go through a proxy on your machine that checks each host against your allowed domains"; directs commands via `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`; "the Seatbelt sandbox framework by default blocks connections other than the one to the sandbox proxy"; built on `@anthropic-ai/sandbox-runtime`.

**Spec impact proposed:** Add a 'seatbelt' dev-only driver: a deny-default SBPL profile, write access only to the workspace, network limited to localhost:<daemon proxy port>, and invoke via the absolute path /usr/bin/sandbox-exec. Mark it deprecated-API and weaker than containers. It is not for the Playwright browser of untrusted sites, because Chromium's own macOS sandbox nests poorly.

Sources: man sandbox-exec (local); https://raw.githubusercontent.com/openai/codex/main/codex-rs/sandboxing/src/seatbelt.rs; https://raw.githubusercontent.com/openai/codex/main/codex-rs/sandboxing/src/seatbelt_base_policy.sbpl; https://code.claude.com/docs/en/sandboxing

### Q9a — Official Playwright MCP server: version, license, Docker image

- **Verdict:** new_info (confidence high)

npm @playwright/mcp latest 0.0.86 (published 2026-11-18), license Apache-2.0. package.json depends on "playwright": "1.66.0-alpha-2026-11-18". The MCP backend now ships inside playwright-core (lib/tools, coreBundle.js). Image: `mcr.microsoft.com/playwright/mcp` (tags up to v0.0.86). README: "The Docker implementation only supports headless chromium at the moment." Dockerfile: `USER ${USERNAME}` (node), ENTRYPOINT tini ... "--headless", "--browser", "chromium", "--no-sandbox". README: "Playwright MCP is **not** a security boundary."

**Spec impact proposed:** If adopted, pin @playwright/mcp by exact version and image digest. It is 0.0.x, so expect tool and flag churn.

Sources: https://registry.npmjs.org/@playwright/mcp; https://raw.githubusercontent.com/microsoft/playwright-mcp/main/package.json; https://mcr.microsoft.com/v2/playwright/mcp/tags/list; https://raw.githubusercontent.com/microsoft/playwright-mcp/main/Dockerfile; https://github.com/microsoft/playwright-mcp

### Q9b — CLI options --isolated, --user-data-dir, --storage-state, --proxy-server, --proxy-bypass, --allowed-origins, --blocked-origins, --caps, --save-trace, --save-session, --output-dir, --secrets, --no-sandbox, --headless, --browser, --executable-path, --cdp-endpoint, --init-script, --image-responses, snapshot/vision modes

- **Verdict:** partially_correct (confidence high)

Present in the README (descriptions paraphrased by the fetch tool except where quoted): --isolated "keep the browser profile in memory, do not save it to disk"; --user-data-dir (profile dir, temp if unset); --storage-state (for isolated sessions); --proxy-server; --proxy-bypass; --allowed-origins "semicolon-separated list of TRUSTED origins ... Important: *does not* serve as a security boundary and *does not* affect redirects"; --blocked-origins ("Blocklist is evaluated before allowlist", also not a security boundary); --caps "vision, pdf, devtools" (the tool list also references config, network, storage, testing caps); --save-session; --output-dir; --secrets "path to a file containing secrets in the dotenv format"; --no-sandbox / --sandbox; --headless (default headed); --browser; --executable-path; --cdp-endpoint (+ --cdp-header, --cdp-timeout); --init-script and --init-page; --image-responses allow|omit|only; --snapshot-mode "full" or "none"; --snapshot-boxes; --codegen typescript|python|java|csharp|none; --redact-url-params; --timeout-action (5000) / --timeout-navigation (60000); --host / --port / --allowed-hosts; --shared-browser-context; --grant-permissions; --ignore-https-errors; --block-service-workers. NOT present: --save-trace. Tracing is done by browser_start_tracing / browser_stop_tracing under --caps=devtools. There is no separate 'vision mode' flag; vision is a capability (--caps=vision → coordinate tools).

**Spec impact proposed:** Fix any spec references to --save-trace or a vision mode flag. Use --caps for optional tool groups.

Sources: https://github.com/microsoft/playwright-mcp; https://raw.githubusercontent.com/microsoft/playwright-mcp/main/README.md

### Q9c — Tool list and result format: does a fill/type result echo typed text or generated code?

- **Verdict:** new_info (confidence high)

Core tools: browser_click, browser_close, browser_console_messages, browser_drag, browser_drop, browser_emulate_media, browser_evaluate, browser_file_upload, browser_fill_form, browser_find, browser_handle_dialog, browser_hover, browser_navigate, browser_navigate_back, browser_network_request(s), browser_press_key, browser_resize, browser_run_code_unsafe ("RCE-equivalent"), browser_select_option, browser_snapshot, browser_take_screenshot, browser_type, browser_wait_for, browser_tabs. Optional groups: storage/cookies, network routing, devtools (tracing, video), vision (mouse xy), pdf, testing. browser_type params: element, target (ref or selector), text, submit, slowly. Results are markdown sections such as "Ran Playwright code" (generated code, rendered in the --codegen language) and a page snapshot. Source: for a non-secret, the action text is the literal typed text, so it IS echoed in the generated code. For a secret name, `addAction({ ..., text: secret.isSecret ? `SECRET_${name}` : text })`, and the code is rewritten to `process.env['NAME']`. The follow-up snapshot can contain the field value (Q4c), which redactSecrets replaces when the value matches a configured secret.

**Spec impact proposed:** If the daemon fills secrets through MCP, it must either use --secrets names or post-filter every tool result (code section and snapshot) for the literal value.

Sources: https://raw.githubusercontent.com/microsoft/playwright-mcp/main/README.md; https://unpkg.com/playwright-core@1.65.1/lib/coreBundle.js

### Q9d — How --secrets works and what it masks

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Config: secrets loaded via dotenv (`options.secrets = dotenvFileLoader(e.PLAYWRIGHT_MCP_SECRETS_FILE)` or --secrets). The LLM passes the secret NAME as the text. `lookupSecret(name)` returns the real value when the name exists, and `locator.fill(secret.value)` / pressSequentially is called. `redactSecrets(text)` does `text.replaceAll(secretValue, `<secret>${secretName}</secret>`)` on response text, console log lines and files the server writes. Generated code substitutes SECRET_NAME with process.env lookups. Schema doc: "It is a convenience and not a security feature". It does NOT affect Playwright traces, videos or HAR (core-level, Q5a), and the secret values must sit in a file inside the browser container.

**Spec impact proposed:** Do not rely on --secrets as the security mechanism. Prefer the daemon resolving vault secrets just-in-time and calling browser_type itself (never LLM-visible), then redacting the literal value from all results. Or extend the worker with a dedicated 'fill_secret(ref, handle)' RPC whose value is never echoed.

Sources: https://unpkg.com/playwright-core@1.65.1/lib/coreBundle.js; https://raw.githubusercontent.com/microsoft/playwright-mcp/main/README.md

### Q9e — Feasibility: daemon as MCP client to the official server over docker-attached stdio, exposing a filtered tool subset and doing secret fills itself

- **Verdict:** new_info (confidence medium) — decision-critical

Feasible. stdio transport over `docker run -i` is the documented container usage. The entrypoint and args can be overridden (e.g. remove --no-sandbox, add --sandbox, --isolated, --proxy-server=http://relay:3128, --snapshot-mode, --codegen none, --image-responses omit, --caps limited). The tool surface is enumerated by tools/list, so the daemon can whitelist (block browser_run_code_unsafe, browser_evaluate, file_upload, storage/network caps). Gains: maintained ref and snapshot logic (getByRef, iframe refs, stale-ref errors), multi-tab support, waits and settle timeouts, console and network inspection, URL-param redaction, no 250-line worker to maintain. Losses: a 0.0.x pre-1.0 contract with churn; less control over snapshot post-processing and over tracing granularity (tracing is all-or-nothing per session via tools); the image runs --no-sandbox by default; secrets handling is 'not a security feature'; --allowed-origins is not a boundary (so proxy enforcement stays mandatory); the result text format is not a stable schema.

**Spec impact proposed:** Offer two options. Option A (recommended for v1): official @playwright/mcp in the hardened browser container, daemon-side MCP client with a tool allowlist, a result redactor and JIT secret fills. Option B: a custom worker built on page.ariaSnapshot({mode:'ai'}) and page.getByRef(). Either way, enforce egress at the daemon proxy, never in Playwright.

Sources: https://github.com/microsoft/playwright-mcp; https://raw.githubusercontent.com/microsoft/playwright-mcp/main/Dockerfile; https://unpkg.com/playwright-core@1.65.1/lib/coreBundle.js

## Recommendations from this track

- Rewrite the networking section per platform. On Linux, use internal networks with gateway_mode_ipv4/ipv6=isolated plus a fixed-destination relay, or bind the daemon proxy to the bridge IP only, with firewall rules. On Docker Desktop, Colima and Lima, a relay on a NAT bridge dialling host.docker.internal / host.lima.internal is required.
- Give the workspace and browser containers separate internal networks (or set enable_icc=false), so a compromised shell cannot reach the browser's debugging port and vice versa.
- Pass the browser proxy explicitly in Playwright launch or context options, and set chromiumSandbox:true. Keep HTTP(S)_PROXY / ALL_PROXY / NO_PROXY env only for the workspace tools. Add a startup self-test that the Chromium sandbox is active and that direct egress fails.
- Replace ipc:host with a private IPC namespace plus shm_size (or --disable-dev-shm-usage with a tmpfs /tmp), because rootfs is read-only.
- Treat traces, HAR, video and ARIA snapshots as secret-bearing. Disable recording around secret fills, and redact literal secret values (and password-field values) from every snapshot or result before it reaches the LLM or logs.
- Use page.ariaSnapshot({mode:'ai'}) and page.getByRef() (public since 1.64). Pin Playwright 1.65.x, and use the same version for the npm package and the mcr.microsoft.com/playwright:v1.65.1-noble image (pinned by digest).
- Use runtime discovery for bollard: DOCKER_HOST → active docker context → $HOME/.colima/default/docker.sock → /var/run/docker.sock → Podman defaults. On Intel Macs, document Colima (MIT) as the primary permissive runtime and drop Podman 6 and Apple container.
- Keep the Seatbelt driver strictly dev-only and workspace-only, using the Codex and Claude Code pattern (deny default, proxy-only network).

## Open questions left by this track

- Is host.docker.internal reachable from a container attached ONLY to an internal network on Docker Desktop for Mac and on Colima? Not verified; probably not. Test before deciding whether the relay is optional on macOS.
- What is the minimum Docker Engine version for gateway_mode 'isolated'? The fetched docs did not state it.
- Can ports be published for containers attached only to an internal network? Not documented in the fetched pages.
- Does the Chromium user-namespace sandbox work inside Colima's VZ/QEMU guest and on Ubuntu 24.04+ hosts with AppArmor's unprivileged-userns restriction, when combined with cap_drop ALL + no-new-privileges + Playwright's seccomp profile? Needs an empirical test.
- Docker-compatible socket paths for Rancher Desktop (~/.rd/docker.sock?) and Podman machine 5.8 on macOS (podman-mac-helper / /var/run/docker.sock) were not confirmed from primary docs.
- Colima's default --vm-type on Intel macOS 26 (vz or qemu) and the current host.docker.internal mapping were not confirmed from official Colima docs.
- Does a Playwright trace store the raw `value` argument of locator.fill() in its action-parameter log? DOM-snapshot value capture is confirmed from source; the call-parameter capture was not separately verified.
- Does Podman's compat attach endpoint behave like Docker's for long-lived bidirectional stdin with tty=false (including half-close)? No primary documentation was found.

## Gaps the skeptic found

- Q9 option list: the README (fetched live) has many options the findings did not enumerate. Relevant: --allowed-origins and --blocked-origins are documented as 'does not serve as a security boundary and does not affect redirects' (so they cannot replace the daemon proxy as policy). --isolated is 'keep the browser profile in memory'. --storage-state, --user-data-dir, --proxy-server and --proxy-bypass, --cdp-endpoint, --init-script, --init-page, --image-responses (allow|omit|only), --snapshot-mode (full|none), --snapshot-boxes, --output-dir, --save-session, --secrets, --redact-url-params, --sandbox and --no-sandbox, --block-service-workers, --allow-unrestricted-file-access, --caps (documented values vision, pdf, devtools, but the tool sections also show config, network, storage and testing caps), --host (default localhost), --allowed-hosts, --idle-timeout, --shared-browser-context. There is NO --save-trace flag in the current README; tracing is exposed as tools (start/stop trace recording under the devtools section, plus browser_start_video/browser_stop_video), so the brief's '--save-trace' option appears stale.
- Versions and licences not covered by the findings but checked: @playwright/mcp latest on npm is 0.0.86 (Apache-2.0); official image name is mcr.microsoft.com/playwright/mcp; playwright-core 1.65.1 is Apache-2.0; bollard 0.21.1 is Apache-2.0 (crates.io max_stable_version); chromiumoxide 0.9.1 is Apache-2.0 (the MIT/Apache dual licence is not shown by the crates.io field I read) and crates.io shows updated_at 2026-02-25 for both crates' records (a crate-level timestamp, not necessarily the last release); Colima is MIT, Lima is Apache-2.0. The Playwright docs page still shows the v1.64.1-noble image tag while the npm package is 1.65.1, so the image tag should be taken from the release, not the docs page.
- Internal-network semantics not examined by the findings: Docker's docs say internal networks have no default route and firewall rules drop traffic to or from other networks, but the findings did not cover Docker Desktop/Colima VM-level behaviour, rootless Podman (pasta/slirp4netns) internal networks, or Podman's Docker-API compatibility with bollard (Q2). Q2 (bollard attach/exec demux, TTY, buffering) and Q6 (Rust Playwright clients) and Q8 (sandbox-exec / Seatbelt, Codex CLI and Claude Code use) have no findings at all in this batch; the track is incomplete for them.
- Q4 ref mechanism: the bundle contains an 'aria-ref' selector part and a parser branch (`selectorPart("aria-ref", ...)`, validation 'Invalid frame in aria-ref selector'), so ref-to-locator resolution via aria-ref=eN exists in the 1.65.1 core. Refs in ai mode are assigned only to interactable elements (refs: "interactable") with a module-level counter (lastRef), so refs are only valid for the snapshot that produced them and the mechanism is an internal 'ai' mode, not a documented stable selector. The findings did not state this.
- Q3c nuance: no-new-privileges blocks setuid helpers, and Chromium's user-namespace sandbox needs unprivileged userns on the host/VM kernel; Playwright's seccomp profile allows clone/setns/unshare unconditionally but also allows ptrace (minKernel 4.8) without a CAP_SYS_PTRACE condition, which the finding correctly flags.
- Q7: Colima (MIT) and Lima (Apache-2.0) licences confirmed from LICENSE files, but Intel/x86_64 support, VZ vs QEMU, socket paths, Docker Desktop licensing terms and OrbStack Intel support were not covered by the findings and I did not confirm them (my OrbStack docs fetch returned nothing relevant).
