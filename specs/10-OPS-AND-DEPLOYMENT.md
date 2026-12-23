# 10 — Operations and Deployment

This spec defines how daromadar is installed, started, checked, backed up, upgraded and removed on a single user's
machine. It covers the supported platforms, the role of each infrastructure service, per-platform install routes with
licences, the infrastructure-only compose file, PostgreSQL bootstrap with least-privilege roles, the `daromadar init`
and `daromadar doctor` flows, launchd and systemd units, the consolidated `daromadar.toml` reference, and log handling.
Sandbox and browser containers are not part of the compose file: `daromadar serve` creates them (spec 06).

## 1. Supported platforms and process model

| platform | arch | service manager | container runtime (supported) | notes |
|---|---|---|---|---|
| macOS 14 or later | x86_64 (Intel) | launchd user agent | Colima (MIT) [research: sandbox Q7a] | Homebrew is Tier-3 on Intel macOS 26: use the non-Homebrew routes in §3.2 [brief §4c] |
| macOS 14 or later | aarch64 (Apple silicon) | launchd user agent | Colima; Docker Desktop or OrbStack as bring-your-own only while doctor's sandbox network self-test passes (§3.3) | Homebrew route §3.3 |
| Linux with systemd | x86_64, aarch64 | `systemd --user` | Docker Engine ≥ 25.0.5, or rootless Podman ≥ 5.8 | Docker ≥ 25.0.5 because internal networks stop forwarding external DNS from that release [research: sandbox Q1c] |

Not supported in v1: Podman machine on Intel macOS (Podman 6 "has removed support for Intel-based Macs"
[research: sandbox Q7b]), Apple `container` ("You need a Mac with Apple silicon", no Docker Engine API
[research: sandbox Q7e]), Rancher Desktop and Lima without Colima (refused by spec 06's preflight), Windows,
multi-host deployment.

Process model:
- ONE `daromadar serve` process per OS user [brief §1]. It runs as that user, inside the user's login session (§7),
  because the vendor CLIs it spawns keep their logins in the OS keychain: Claude keys its macOS Keychain entry to
  `CLAUDE_CONFIG_DIR` [research: claude skeptic gaps], and agy fails with `Error: failed to retrieve token: secret
  keyring is locked` when the keychain is locked [research: agy Q1c].
- The daemon connects to infrastructure over loopback TCP, to the container runtime over its Unix socket (§3.5), and
  listens only on loopback: console + `/api/v1` on `127.0.0.1:3939`, MCP on `127.0.0.1:<ephemeral>/mcp`, the egress
  proxy on `127.0.0.1:3128` (macOS, rootless Podman) or the uplink network's bridge gateway IP:3128 (Linux Docker)
  [brief §3; spec 06 §3.5].
- The CLI (`daromadar <cmd>`) talks to the daemon over the local API using `<data>/local-api.token`; `init`, `doctor`,
  `infra render`, `db *`, `backup`, `restore`, `service`, `config upgrade` and `uninstall` also work when the daemon is
  stopped. Their flags and exit codes are listed in spec 09 §9 (the CLI owner); this spec defines what they do.
- Exit codes used in this spec are spec 09 §9.2's, plus the two `serve`-only codes 75 (EX_TEMPFAIL) and 78
  (EX_CONFIG) that the service units depend on (§7.3).

## 2. Services and their roles

| service | needed? | used for | daemon behaviour when absent | min version | default address |
|---|---|---|---|---|---|
| PostgreSQL | REQUIRED | system of record: schemas `zaamin`, `nuqta`, `silsila`, `tijori`, `daromadar` [brief §3] | refuses to start (exit 75, §7.3) | 16 (18.7 recommended; 19.0 GA 2026-11-19) [research: clickstack Q6b] | `127.0.0.1:5432` |
| container runtime | REQUIRED for sandbox and browser tools | `workspace_*` and `browser_*` tools (spec 06) | starts degraded: those tools are removed from the catalog served to providers, doctor reports `container.*` as fail | Docker Engine 25.0.5 / Podman 5.8 / Colima (tested 0.10.3) | Unix socket (§3.5) |
| ClickHouse | optional, recommended | typed analytics tables (spec 08) + `otel_*` tables + embedded ClickStack UI | starts normally; the `telemetry_outbox` consumer pauses; PostgreSQL stays authoritative [brief §1; consult: codex Q15; consult: agy Q15] | 26.2 (embedded UI) [research: clickstack C4] | `127.0.0.1:8123` (HTTP + UI) |
| OpenTelemetry collector (`otelcol-contrib`) | optional, recommended | receives OTLP http-proto spans/logs/metrics, writes `otel_*` tables | span exporter drops batches after its retry budget; no effect on runs | tested 0.165.0 [research: clickstack recommendations] | `127.0.0.1:4318` |
| Qdrant | optional | `nuqta-qdrant` vector backend (`memory.vector_backend = "qdrant"`) | if configured but unreachable: memory recall fails closed with a typed error, runs continue | pinned at build step P (**Probe:** server version compatible with `qdrant-client` 1.20 [research: deps Q1-other-majors]) | `127.0.0.1:6333` / `6334` |
| Valkey | optional | `zaamin-valkey` wake hints only (`wake.backend = "valkey"`) | falls back to PostgreSQL LISTEN/NOTIFY + poll; nothing requires it [brief §1] | 9.2.1 [research: clickstack Q6a] | `127.0.0.1:6379` |

Not used, and never to be added to the stack: MongoDB in any form (every official ClickStack image except the
UI embedded in ClickHouse bundles MongoDB 4.0.5, SSPL [research: clickstack C1, C2, C3]), Redis 8 or later (RSALv2 /
SSPLv1 / AGPLv3 [research: clickstack Q6a]), the full HyperDX app.

daromadar needs no PostgreSQL extensions (assumption: specs 02, 13 and 15 use core PostgreSQL only).

Port inventory (all bound to `127.0.0.1` on the host; nothing on `0.0.0.0` or `::`):

| port | owner | published by compose |
|---|---|---|
| 3939 | daromadar console + `/api/v1` | n/a |
| ephemeral | daromadar MCP `/mcp` | n/a |
| 3128 | daromadar egress proxy (spec 06 §3.5: on `127.0.0.1` for macOS and rootless Podman, on the uplink gateway IP for Linux Docker) | n/a |
| 5432 | PostgreSQL | yes |
| 8123 | ClickHouse HTTP + embedded UI | yes |
| 9000 | ClickHouse native | NO (compose-internal only) |
| 4318 | collector OTLP/HTTP | yes |
| 4317 | collector OTLP/gRPC | NO: the daemon uses http-proto, no tonic [research: clickstack Q4b] |
| 13133 | collector health_check | yes |
| 6333, 6334 | Qdrant HTTP, gRPC | yes (profile `qdrant`) |
| 6379 | Valkey | yes (profile `valkey`) |

On Linux, containers on a Docker internal network can reach "host services listening on that bridge address
(including services listening on "any" host address, `0.0.0.0` or `::`)" [research: sandbox Q1b]. A natively installed
service bound to `0.0.0.0` is therefore reachable from sandbox containers. Every native install below sets loopback-only
listening, and doctor check `exposure.bridge` (§8) verifies it.

## 3. Install routes

### 3.1 daromadar itself

v1 is built from source: `cargo build --release -p daromadar-cli` (Rust ≥ 1.94, components `clippy rustfmt
llvm-tools-preview` for development [research: deps Q0-msrv]); copy `target/release/daromadar` to `~/.local/bin/`.
Binary packages (.pkg, .deb, Homebrew tap) are out of scope for v1. Infrastructure templates (§4) are embedded in the
binary with `include_str!` so `daromadar infra render` works without the source tree.

### 3.2 macOS Intel (x86_64)

Homebrew on Intel macOS 26 has no bottles for `postgresql@18`, `postgresql@17`, `valkey`, `lima`, `docker`, and only
a `sonoma` bottle for `colima`; source builds are refused with the old Xcode selected [brief §4c]. Use:

| component | route A (recommended) | route B | licence |
|---|---|---|---|
| PostgreSQL ≥ 16 | compose service `postgres` inside Colima (§4) | Postgres.app or the official macOS installer binaries (**Probe:** current Intel builds and offered majors) | PostgreSQL License (**Probe:** confirm text at postgresql.org) |
| ClickHouse ≥ 26.2 | compose service `clickhouse` | Homebrew cask `clickhouse` (prebuilt, Intel variants, 26.11.5.8) or `curl https://clickhouse.com/ \| sh` which maps Darwin x86_64 to `DIR="macos"` [research: clickstack Q5] | Apache-2.0 [research: clickstack C5] |
| collector | compose service `otel-collector` | `otelcol-contrib_0.165.0_darwin_amd64.tar.gz` from the opentelemetry-collector-releases GitHub release [research: clickstack Q5]; verify against the release checksum file (**Probe:** checksum asset name) | Apache-2.0 components [research: clickstack C5] |
| Colima + Lima | release binaries: Colima v0.10.3 (MIT), Lima v2.3.0 (Apache-2.0) from their GitHub releases [research: sandbox Q7a, Q7c] (**Probe:** asset names, and that `colima start --vm-type vz` needs no QEMU) | Homebrew `colima` (sonoma bottle only) | MIT / Apache-2.0 |
| docker CLI + compose plugin | static `docker` binary from download.docker.com and the `docker-compose` v2 release binary installed as a CLI plugin (**Probe:** URLs and plugin path `~/.docker/cli-plugins/`) | none | Apache-2.0 (**Probe**) |
| Qdrant, Valkey | compose profiles `qdrant`, `valkey` | none (no Intel bottle for valkey [brief §4c]) | see §14 |

Colima notes:
- Socket: `$HOME/.colima/default/docker.sock`; `export DOCKER_HOST="unix://$HOME/.colima/default/docker.sock"`
  [research: sandbox Q7a]. Colima "requires macOS 13 or newer" [research: sandbox Q7a].
- Lima uses VZ by default on macOS ≥ 13.5 [research: sandbox Q7a]; Colima's own default `--vm-type` on Intel was not
  confirmed [research: sandbox open questions] → `daromadar infra render` prints `colima start --vm-type vz --cpu 4
  --memory 8 --disk 60` (**Probe:** flag names on 0.10.3).
- The daemon's egress proxy on host `127.0.0.1:3128` is reached from the VM as `host.lima.internal`; Lima forwards the
  host loopback by default [research: sandbox Q1d] (**Probe:** from Colima specifically).
- Ports published by compose as `127.0.0.1:<p>:<p>` bind the VM's loopback; Lima forwards them to the macOS loopback
  (**Probe:** forwarding of loopback-published ports and of `/run/secrets` file modes through Colima mounts).
- If PostgreSQL runs inside Colima, Colima must be running before `daromadar serve` can start; the daemon waits up to
  `db.startup_wait` and then exits 75 so launchd retries (§7.3). Colima start at login is the user's choice (a
  LaunchAgent running `colima start`); daromadar does not manage the VM.

Existing Homebrew PostgreSQL 14 on the dev machine is below the minimum (16) and end-of-life; do not point daromadar at
it [consult: codex Part 1 specs/10].

### 3.3 macOS Apple silicon (aarch64)

Homebrew: `brew install postgresql@18 colima docker docker-compose valkey` and `brew install --cask clickhouse`;
collector from the `darwin_arm64` release asset (**Probe:** asset exists for 0.165.0). Or use the compose file in
Colima as on Intel.

Docker Desktop and OrbStack are accepted as bring-your-own runtimes (found through socket discovery, §3.5, and
classified `ByoDocker` by spec 06 §3.5, or forced with `sandbox.platform = "byo-docker"`) only with an explicit
`sandbox.relay_target` (`"ip:port"`) and an explicit `egress.bind` (no `"auto"`: there is no verified default host
mapping, spec 06 §3.5, §4; without them the runtime is refused at preflight), and only while
doctor's sandbox network self-test (`container.relay`, §8.1) passes: direct egress from a sandbox is blocked, the relay
reaches the daemon proxy, and the host services of §2 are unreachable from the sandbox. If any of the three fails,
the runtime is refused and the sandbox and browser tools stay disabled (resolution B9; spec 06 owns the preflight).
daromadar never requires them (Docker Desktop is free only for personal use, education, non-commercial open source and
companies with fewer than 250 employees AND less than $10 million revenue; OrbStack "is a closed-source product" and
needs a paid licence for commercial use [research: sandbox Q7d]). Rancher Desktop stays unsupported (spec 06 §3.5).

### 3.4 Linux (x86_64, aarch64)

| component | route A | route B |
|---|---|---|
| PostgreSQL ≥ 16 | distribution package or the PostgreSQL project's apt/yum repository (**Probe:** package names per distro) | compose service |
| container runtime | Docker Engine ≥ 25.0.5, or rootless Podman ≥ 5.8 with its user socket enabled | — |
| ClickHouse ≥ 26.2 | compose service | official packages or the curl installer (**Probe:** Linux route) |
| collector | compose service | `otelcol-contrib` linux release package (**Probe:** asset names) |
| Qdrant, Valkey | compose profiles | distro `valkey` package ≥ 9.2 |

Native PostgreSQL on Linux: set `listen_addresses = 'localhost'` and `pg_hba.conf` lines `host daromadar
daromadar_owner,daromadar_app 127.0.0.1/32 scram-sha-256` and the same for `::1/128`.

### 3.5 Container runtime socket discovery

Resolved once at startup by `daromadar-daemon::runtime::discover_socket` and passed to the OCI driver (spec 06). First
match wins [research: sandbox recommendations]:

1. `sandbox.runtime_socket` in `daromadar.toml` (non-empty).
2. `DOCKER_HOST` (only `unix://` accepted; `tcp://` is rejected: no remote engines in v1).
3. The active docker context: `currentContext` in `~/.docker/config.json`, its endpoint `Host` from
   `~/.docker/contexts/meta/<sha256(name)>/meta.json` (**Probe:** file layout).
4. `$HOME/.colima/default/docker.sock` [research: sandbox Q7a].
5. `/var/run/docker.sock`.
6. `$XDG_RUNTIME_DIR/podman/podman.sock` (Linux; **Probe:** path; bollard supports Podman as a first-class runtime
   [research: sandbox Q2b]).

```rust
pub enum SocketSource { Config, DockerHostEnv, DockerContext { name: String }, Colima, DefaultDocker, PodmanRootless }
pub struct RuntimeSocket { pub path: std::path::PathBuf, pub source: SocketSource }
pub trait FsProbe: Send + Sync { fn is_socket(&self, p: &std::path::Path) -> bool; fn read_to_string(&self, p: &std::path::Path) -> std::io::Result<String>; }
pub fn discover_socket(cfg: &SandboxConfig, env: &dyn daromadar_types::paths::EnvSource, fs: &dyn FsProbe) -> Option<RuntimeSocket>;
```

### 3.6 Sandbox images

The daemon never builds or pulls the workspace, browser or relay images (spec 06 §13). The operator builds them from
the repository's `containers/` directory against the engine found by §3.5:

```bash
cargo xtask images build        # spec 11 §3.1 xtask list; builds containers/{workspace,browser,relay} (spec 06 §13)
```

and records each image's tag and local image id in `daromadar.toml` (spec 06 §15 owns the keys):

```toml
[sandbox.images]
workspace = { tag = "daromadar/workspace:1", id = "sha256:<local image id>" }
browser   = { tag = "daromadar/browser:1",   id = "sha256:<local image id>" }
relay     = { tag = "daromadar/relay:1",     id = "sha256:<local image id>" }
```

Spec 06's preflight and doctor `container.images` compare the recorded ids with the engine's images; a missing or
different image disables the sandbox and browser tools (fail closed). After an upgrade that changes `containers/`,
rebuild and update the ids. The images live in the engine's store (inside the Colima VM on macOS), so recreating the
VM means rebuilding them.

## 4. The compose file (infrastructure only)

Location: every infrastructure template lives under `deploy/` in the repository (`deploy/compose.yaml`,
`deploy/otelcol/config.yaml`, `deploy/otelcol/config.native.yaml`, `deploy/clickhouse/users.d/daromadar.xml`,
`deploy/clickhouse/config.d/daromadar.xml`, `deploy/valkey/valkey.conf`) and is embedded in the binary. This spec owns
these files; spec 00's repository tree lists `deploy/` (and no compose file or collector config under `containers/` or
`config/`; `containers/` holds only spec 06's image sources).

```
daromadar infra render [--out <dir>] [--update]
```

`infra render` (default `--out <config>/infra/`) writes the templates and a `secrets/` directory (mode 0700, files
0600) of fresh random credentials (32 bytes from `OsEntropy`, base64url). It never overwrites existing secrets.
`clickhouse/users.d/daromadar.xml`, `clickhouse/config.d/daromadar.xml` and `otelcol/*.yaml` are rendered 0644: they
hold no secret (only SHA-256 hashes and `${file:}` references), and the container users must be able to read them.
`valkey/valkey.conf` stays 0600 (it holds the password). `infra render` reads the owner's uid and gid with
`std::os::unix::fs::MetadataExt::{uid,gid}` from the `<config>/infra/secrets` directory it has just created and writes
them as literal numbers into the `user:` lines of the `otel-collector` and `valkey` services. It does not use
`${UID}` interpolation, because shells do not export `UID`.
`--update` rewrites the templates from the binary's embedded copies (keeping secrets and any `daromadar.toml` value).
It is the only command that renders infrastructure config; specs 08 and 14 refer to it.

Secret files (all 0600, directories 0700; relative `*_file` keys in `daromadar.toml` resolve against `<config>`, §9.2):

| file | written by | content | used by | inside compose as |
|---|---|---|---|---|
| `<config>/secrets/pg-owner.pass` | `init` step 4 | `daromadar_owner` password | `db migrate`, `backup`, `restore`, `serve` only with `db.migrate_on_start = "auto"` | — |
| `<config>/secrets/pg-app.pass` | `init` step 4 | `daromadar_app` password | `serve`, CLI commands reading PG directly (`audit verify`) | — |
| `<config>/infra/secrets/pg-superuser.pass` | `infra render` | compose `pgadmin` password | `init --infra compose` (bootstrap only) | `/run/secrets/pg_superuser_password` |
| `<config>/infra/secrets/clickhouse-writer.pass` | `infra render` | `daromadar_writer` password | collector, outbox consumer, audit purge of `otel_*` (spec 08) | `/run/secrets/clickhouse_writer_password` |
| `<config>/infra/secrets/clickhouse-reader.pass` | `infra render` | `daromadar_reader` password | `daromadar stats` queries, console analytics, ClickStack UI login | — (only its SHA-256 goes into `users.d`) |
| `<config>/infra/secrets/otlp-bearer.token` | `infra render` | collector bearer token | collector `bearertokenauth`; daemon OTLP exporter (`telemetry.otlp_token_file`) | `/run/secrets/otlp_bearer_token` |
| `<config>/infra/secrets/valkey.pass` | `infra render` | Valkey `requirepass` | `zaamin-valkey` | `/run/secrets/valkey_password` |
| `<config>/infra/secrets/qdrant.key` | `infra render` | Qdrant API key | `nuqta-qdrant` | via `qdrant.env` |
| `<config>/infra/secrets/qdrant.env` | `infra render` | `QDRANT__SERVICE__API_KEY=<content of qdrant.key>` | compose `env_file` | env of the `qdrant` service |

The compose `secrets:` names (`clickhouse_writer_password`, …) are only the in-container mount names
`/run/secrets/<name>`; on the host every secret has exactly one path, the one in the first column.

Rules (enforced by `cargo xtask lint-deploy`, a text check, spec 00 §9.1; `lint-deploy` runs in `cargo xtask verify`
and in CI's `lint` job, spec 11 §8.1):
- every `ports:` entry starts with `127.0.0.1:`;
- no `:latest`, no floating major tags; at release every `image:` carries `@sha256:<digest>` (digests resolved at build
  step P by `cargo xtask images pin`, which rewrites the file and also writes the same resolved digests into the
  `image:` and `pg_image:` entries of `.github/workflows/ci.yml` and `nightly.yml`, so `cargo xtask ci-images --check`
  stays green, spec 11 §8) [consult: codex Part 1 specs/10];
- no literal password, no `${VAR:-default}` fallback for credentials; credentials only via `secrets:` or mounted files;
- `otel-collector` and `valkey` carry a numeric `user:` (`"<uid>:<gid>"`, digits only);
- no sandbox, browser, relay or daromadar service in this file.

On Linux, bind-mounted secrets and files keep their host owner and mode 0600. The collector image runs as uid 10001
and valkey drops to uid 999, so both run as the owner's uid (`user:`). Valkey writes nothing to `/data` (`save ""`,
`appendonly no`). Postgres needs no `user:`: its entrypoint reads `POSTGRES_PASSWORD_FILE` as root before dropping
privileges. The `user:` lines are rendered on every platform; on macOS their effect through Colima's mounts is part of
the Colima mount **Probe** of §3.2.

**Probe:** (Linux file permissions) on Linux Docker Engine with the rendered compose file (secrets 0600, owner uid
1000), confirm three things:
- without `user:`, otel-collector (uid 10001) and valkey (uid 999) fail with Permission denied, and with the rendered
  `user: "<uid>:<gid>"` they start and their healthchecks pass;
- whether Compose honours long-syntax `uid`/`gid`/`mode` for file-based secrets; if it does, that may replace `user:`
  for the collector;
- postgres starts with `POSTGRES_PASSWORD_FILE` at 0600 without `user:`.

```yaml
name: daromadar-infra

x-logging: &logging
  driver: json-file
  options: { max-size: "10m", max-file: "3" }

networks:
  infra:
    driver: bridge

volumes:
  pg_data: {}
  ch_data: {}
  ch_logs: {}
  qdrant_data: {}
  valkey_data: {}

secrets:
  pg_superuser_password:      { file: ./secrets/pg-superuser.pass }
  clickhouse_writer_password: { file: ./secrets/clickhouse-writer.pass }
  otlp_bearer_token:          { file: ./secrets/otlp-bearer.token }
  valkey_password:            { file: ./secrets/valkey.pass }

services:
  postgres:
    image: postgres:18.7-trixie                      # [research: clickstack Q6b]; digest pinned at step P
    restart: unless-stopped
    environment:
      POSTGRES_USER: pgadmin
      POSTGRES_PASSWORD_FILE: /run/secrets/pg_superuser_password   # Probe: _FILE convention of the official image
      POSTGRES_INITDB_ARGS: "--auth-host=scram-sha-256 --auth-local=scram-sha-256 --encoding=UTF8"
    secrets: [pg_superuser_password]
    ports: ["127.0.0.1:5432:5432"]
    volumes: ["pg_data:/var/lib/postgresql"]        # Probe: data path of the 18.x image
    shm_size: 256m
    networks: [infra]
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U pgadmin -d pgadmin"]
      interval: 5s
      timeout: 3s
      retries: 20
    logging: *logging

  clickhouse:
    image: clickhouse/clickhouse-server:26.8.50.9   # LTS [research: clickstack C4]; Probe: embedded UI present in image
    restart: unless-stopped
    ulimits: { nofile: { soft: 262144, hard: 262144 } }
    ports: ["127.0.0.1:8123:8123"]                  # HTTP + embedded ClickStack UI; 9000 stays internal
    volumes:
      - ch_data:/var/lib/clickhouse
      - ch_logs:/var/log/clickhouse-server
      - ./clickhouse/users.d/daromadar.xml:/etc/clickhouse-server/users.d/daromadar.xml:ro
      - ./clickhouse/config.d/daromadar.xml:/etc/clickhouse-server/config.d/daromadar.xml:ro
    networks: [infra]
    healthcheck:
      test: ["CMD-SHELL", "wget -qO- http://127.0.0.1:8123/ping | grep -q Ok"]
      interval: 5s
      timeout: 3s
      retries: 30
    logging: *logging

  otel-collector:
    image: otel/opentelemetry-collector-contrib:0.165.0   # Probe: image name/tag; version per [research: clickstack recommendations]
    user: "<owner_uid>:<owner_gid>"                 # literal numbers written by infra render (§4); reads the 0600 secrets
    restart: unless-stopped
    command: ["--config=/etc/otelcol/config.yaml"]
    volumes: ["./otelcol/config.yaml:/etc/otelcol/config.yaml:ro"]
    secrets: [otlp_bearer_token, clickhouse_writer_password]
    ports: ["127.0.0.1:4318:4318", "127.0.0.1:13133:13133"]
    depends_on: { clickhouse: { condition: service_healthy } }
    networks: [infra]
    logging: *logging

  qdrant:
    profiles: ["qdrant"]
    image: qdrant/qdrant:PINNED_AT_STEP_P           # lint fails while this placeholder remains at release
    restart: unless-stopped
    env_file: ./secrets/qdrant.env                  # QDRANT__SERVICE__API_KEY=<random>  (Probe: env key)
    ports: ["127.0.0.1:6333:6333", "127.0.0.1:6334:6334"]
    volumes: ["qdrant_data:/qdrant/storage"]
    networks: [infra]
    logging: *logging

  valkey:
    profiles: ["valkey"]
    image: valkey/valkey:9.2.1-alpine               # [research: clickstack Q6a]
    user: "<owner_uid>:<owner_gid>"                 # literal numbers written by infra render (§4); reads 0600 valkey.conf
    restart: unless-stopped
    command: ["valkey-server", "/etc/valkey/valkey.conf"]
    secrets: [valkey_password]
    volumes: ["valkey_data:/data", "./valkey/valkey.conf:/etc/valkey/valkey.conf:ro"]
    ports: ["127.0.0.1:6379:6379"]
    networks: [infra]
    healthcheck:
      test: ["CMD-SHELL", "REDISCLI_AUTH=$$(cat /run/secrets/valkey_password) valkey-cli ping | grep -q PONG"]  # Probe: REDISCLI_AUTH
      interval: 5s
      timeout: 3s
      retries: 20
    logging: *logging
```

Rendered support files (templates in `deploy/`, values filled by `infra render`):

`otelcol/config.yaml` — the only collector configuration in the suite (spec 08 §16 refers to it and owns what the
daemon exports: traces and logs, no metrics). Upstream contrib with the ClickHouse exporter, because the ClickStack
collector image expects an OpAMP server URL from the full UI [research: clickstack Q5, open questions]. Bearer auth
is always configured, because upstream otelcol has none by default [research: clickstack Q2b] and an unauthenticated
OTLP endpoint lets any local process inject spans and logs into ClickHouse. The daemon's OTLP exporter
(`daromadar-otel`, spec 08) sends `authorization: Bearer <content of telemetry.otlp_token_file>`. Exporter and
extension key names are **Probe** items (`otelcol-contrib validate --config` on the pinned version).

```yaml
extensions:
  health_check: { endpoint: 0.0.0.0:13133 }
  bearertokenauth: { filename: /run/secrets/otlp_bearer_token }
receivers:
  otlp:
    protocols:
      http: { endpoint: 0.0.0.0:4318, auth: { authenticator: bearertokenauth } }   # no gRPC receiver
processors:
  memory_limiter: { check_interval: 1s, limit_mib: 512 }
  batch: { timeout: 5s, send_batch_size: 8192 }
exporters:
  clickhouse:
    endpoint: tcp://clickhouse:9000?dial_timeout=10s
    database: default                 # otel_* tables in `default`, as ClickStack expects [research: clickstack Q2a]
    username: daromadar_writer
    password: ${file:/run/secrets/clickhouse_writer_password}
    create_schema: true
    traces_table_name: otel_traces
    logs_table_name: otel_logs
    ttl: 720h                         # 30 days (spec 08 §18)
    timeout: 10s
    retry_on_failure: { enabled: true, initial_interval: 5s, max_interval: 30s, max_elapsed_time: 300s }
    sending_queue: { enabled: true, queue_size: 1000 }
service:
  extensions: [health_check, bearertokenauth]
  pipelines:
    traces: { receivers: [otlp], processors: [memory_limiter, batch], exporters: [clickhouse] }
    logs:   { receivers: [otlp], processors: [memory_limiter, batch], exporters: [clickhouse] }
```

`otelcol/config.native.yaml` — the same file for route B of §3.2 (native `otelcol-contrib`): endpoints
`127.0.0.1:4318` and `127.0.0.1:13133`, exporter `tcp://127.0.0.1:9000?dial_timeout=10s`, bearer token and writer
password read from `<config>/infra/secrets/otlp-bearer.token` and `clickhouse-writer.pass`. Nothing binds `0.0.0.0` on
the host.

`clickhouse/users.d/daromadar.xml` — removes the passwordless `default` user and defines exactly two users with
`password_sha256_hex`. The privileges are spec 08 §16.3's, copied here; where they differ, spec 08 wins:

| user | used by | privileges |
|---|---|---|
| `daromadar_writer` | collector exporter; daemon outbox consumer; spec 08 startup migrator (`telemetry.clickhouse.manage_schema`) and leak purge | `CREATE TABLE, CREATE VIEW, INSERT, SELECT ON default.*` (`CREATE VIEW` for the exporter's materialized views, `create_schema: true`); `ALTER DELETE ON default.otel_traces, default.otel_logs` (leak purge, spec 08 §9.2); `CREATE DATABASE ON daromadar_analytics.*` (that database only); `CREATE TABLE, INSERT, SELECT, ALTER ADD COLUMN ON daromadar_analytics.*`; `ALTER MODIFY TTL ON daromadar_analytics.llm_turns, daromadar_analytics.tool_calls, daromadar_analytics.egress_events, daromadar_analytics.approvals` (the four TTL tables only). Nothing else: no `ALTER` (wide), `ALTER DELETE`, `ALTER UPDATE`, `ALTER MODIFY TTL` on any other table, `TRUNCATE` or `DROP` on `daromadar_analytics.*` |
| `daromadar_reader` | `daromadar stats`, the console analytics page (through the daemon), `audit verify` comparisons (spec 08), the owner's ClickStack UI login | `SELECT ON daromadar_analytics.*, default.otel_traces, default.otel_logs` |

The writer cannot remove rows from `daromadar_analytics`. The reason is `daromadar_analytics.audit_checkpoints`: that
copy is one of the external anchors of the audit chain (spec 08), and the writer password is held by the collector
and the outbox consumer. A stolen writer credential must not be able to truncate the copy. `ALTER MODIFY TTL` is not
granted on `audit_checkpoints`, because a TTL deletes rows. `daromadar stats rebuild` re-enqueues rows and never
truncates (spec 08 §15.3).

`clickhouse/config.d/daromadar.xml` sets `listen_host` to `0.0.0.0` inside the container (the host side is
loopback-published) and, for a native install, `127.0.0.1`. **Probe:** the `<grants>` syntax in users.d, in
particular whether `ALTER MODIFY TTL` (per table) and `ALTER ADD COLUMN` can be granted on the pinned ClickHouse
without the wider `ALTER` (spec 08 §16.3), and which credentials the embedded UI asks for.

**Probe:** (collector schema and grants) on the pinned otelcol-contrib 0.165.0 with ClickHouse 26.8, run with
`create_schema: true` as a user holding only `CREATE TABLE, INSERT, SELECT ON default.*`. Record whether start fails on
`CREATE MATERIALIZED VIEW default.otel_traces_trace_id_ts_mv` (privilege error, needs `CREATE VIEW`). List every object
`create_schema` creates, and confirm it issues no `CREATE DATABASE` for `default`.

`valkey/valkey.conf` (rendered 0600, it contains the password) — `requirepass <content of valkey.pass>`,
`protected-mode yes`, `appendonly no`, `save ""` (wake hints need no persistence).

Commands:

```bash
daromadar infra render                       # writes <config>/infra/ (+ secrets), prints the next commands
docker compose -f <config>/infra/compose.yaml up -d                      # postgres, clickhouse, otel-collector
docker compose -f <config>/infra/compose.yaml --profile qdrant --profile valkey up -d   # optional services
```

`infra render` also writes the matching `daromadar.toml` keys (`db.url`, `telemetry.*` including
`telemetry.clickhouse.*`, `qdrant.*`, `valkey.*`, password file paths) unless they are already set.

## 5. PostgreSQL bootstrap, migrations and grants

Two roles [brief §3]: `daromadar_owner` owns the database and every schema and runs migrations; `daromadar_app` is the
daemon's runtime role (DML only). A superuser (`pgadmin` in compose, or the local admin of a native install) is used
once: by `daromadar init` when given `--db-admin-url`, or by the user running the script that
`daromadar db bootstrap-sql` prints.

Ownership. Spec 13 owns the `daromadar` schema's DDL, `sql/bootstrap.sql`, `sql/grants.sql` (`apply_grants`) and the
order of the migration orchestrator (spec 13 §3.4). No engine ships a grant routine for the daromadar host: the
engine schemas `zaamin`, `nuqta`, `silsila` and `tijori` get spec 13 §4.3's generic rule (resolution A14). This section
owns when and how operations run them: the commands, the credentials, the outer advisory lock and the pre-migration
dump. Where this section and spec 13 disagree on a statement, spec 13 wins.

### 5.1 Bootstrap (superuser, once)

The statements are spec 13 §4.2's `sql/bootstrap.sql`. `init --db-admin-url` executes them over the admin connection
(passwords inserted as literals with `quote_literal` semantics: single quotes doubled, and the `E''` form when a
backslash occurs; generated passwords are base64url, so neither occurs in practice; the renderer is golden-tested).
`daromadar db bootstrap-sql` prints the same statements as a `psql` script that reads the passwords from the 0600 files
instead of printing them:

```sql
\set ON_ERROR_STOP on
\set owner_pw `cat '<config>/secrets/pg-owner.pass'`
\set app_pw   `cat '<config>/secrets/pg-app.pass'`
CREATE ROLE daromadar_owner LOGIN PASSWORD :'owner_pw';
CREATE ROLE daromadar_app   LOGIN PASSWORD :'app_pw';
CREATE DATABASE daromadar OWNER daromadar_owner;
\connect daromadar
REVOKE ALL ON DATABASE daromadar FROM PUBLIC;
GRANT CONNECT ON DATABASE daromadar TO daromadar_app;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
ALTER ROLE daromadar_app IN DATABASE daromadar SET search_path = '';
ALTER ROLE daromadar_app IN DATABASE daromadar SET statement_timeout = '30s';
ALTER ROLE daromadar_app IN DATABASE daromadar SET idle_in_transaction_session_timeout = '60s';
```

`bootstrap-sql` generates the two password files first if they do not exist. The new roles get PostgreSQL's default
attributes (`NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS`); doctor `db.roles` checks them. The
database takes template1's encoding; doctor `db.encoding` fails unless it is `UTF8` (the compose image initialises
with `--encoding=UTF8`, §4).

There are no `ALTER DEFAULT PRIVILEGES`. A table that a later migration creates has no `daromadar_app` privileges
until the grant pass of §5.2 gives it exactly what its owning spec lists, so a missing grant fails closed and a new
append-only table (spec 13) is never DML-writable by default.

### 5.2 Migration and grant pass

Run by `daromadar db migrate`, by `init` step 5, by `restore` step 4, and by `serve` only when
`db.migrate_on_start = "auto"` (default `"check"`, §7.3). Always as `daromadar_owner`, using `db.owner_url` +
`db.owner_password_file`. The pass is implemented once, in `daromadar-daemon::migrate` (the composition root is the
only crate allowed to depend on every adapter, brief §2), and the CLI calls it.

1. Outer lock: on a dedicated owner connection (not taken from the pool the migrators use), poll
   `SELECT pg_try_advisory_lock($1)` with `MIGRATE_LOCK_KEY: i64 = 0x6461_726f_6d61_6472` (ASCII "daromadr") every
   500 ms for up to 60 s, else `LockTimeout`. It is held for the whole pass, so the CLI and the daemon never run
   passes concurrently.
2. `status` + `plan` (below). `SchemaTooNew` stops here. If the plan applies migrations to a database that already
   has applied migrations, `backup.pre_migration` is true and `pg_dump` is on PATH, write the pre-migration dump to
   `<backup.dir>/pre-migration-<UTC ts>/` (format and encryption rule of §10.2) first; `pg_dump` missing, or no
   `backup.age_recipient` → warn and continue without the dump.
3. Spec 13 §3.4's orchestrator, in this order, stopping at the first error. Every per-schema migrator takes its own
   advisory lock (key defined by its owning spec) on its own connection; those locks nest inside the outer lock,
   which every caller takes first, so the nesting cannot deadlock. The calls run one after another, so the owner pool
   needs one connection besides the outer-lock connection.

| order | call | condition | owner |
|---|---|---|---|
| 1 | `zaamin_pg::migrate` | always | spec 01 |
| 2 | `nuqta_pg::migrate` | `memory.point_log = "pg"` | spec 02 |
| 3 | `silsila_pg` migrate entry point | `memory.graph_store = "pg"` | spec 03 |
| 4 | `PgVaultStore::migrate` | `vault.store = "pg"` | spec 04 |
| 5 | `daromadar_store_pg::migrate` | always | spec 13 |
| 6 | spec 13 §4.3 generic engine rule for `zaamin`, then `nuqta`, `silsila`, `tijori` | `zaamin` always; the others when that schema was migrated in rows 2–4 | spec 13 |
| 7 | `daromadar_store_pg::apply_grants(owner, "daromadar_app")` (`sql/grants.sql`) | always | spec 13 |

4. Release the outer lock (also on error: the connection is closed, which drops it).

Rows 6–7 (spec 13 §3.4 step 6) run on every pass, also when no migration was pending, and are idempotent. They are
the only source of `daromadar_app` privileges in every schema.

At M2 (spec 11 §3.4) the pass runs rows 1, 5, 6 (schema `zaamin` only) and 7. The `nuqta` and `silsila` adapters
are wired by `m4-memory` and the `tijori` one by `m4-vault-wiring`. Until then the daemon builds its `StoresConfig`
with `zaamin` and `daromadar` only, whatever `memory.point_log`, `memory.graph_store` and `vault.store` say: these
keys parse and validate with their defaults (§9.2) but nothing reads them, and the M2 template leaves them out. So
`run_pass` skips rows 2 to 4, and `status` and `plan` list only those two schemas, which keeps `serve` from exiting
78 under `db.migrate_on_start = "check"` for schemas that M2 neither migrates nor links. Each key takes effect with
its adapter: the first pass of that milestone's binary migrates the schemas its value selects. A value set before
then is that first choice, not a change: spec 15 §8.6 refuses a `graph_store` that differs from the recorded one, and
nothing is recorded before `m4-memory`.

### 5.3 Invariants checked by doctor (`db.roles`)

- `daromadar_app` and `daromadar_owner` are not superuser and have no `CREATEDB`, `CREATEROLE`, `REPLICATION`,
  `BYPASSRLS`;
- `daromadar_app` owns no schema, cannot `CREATE` in any of the five schemas or in `public`, cannot `INSERT`,
  `UPDATE` or `DELETE` any `<schema>._migrations`, and has an empty `search_path` in database `daromadar`;
- `daromadar_app` has no `UPDATE`, `DELETE` or `TRUNCATE` on `daromadar.audit_events` and no `DELETE` on any
  `daromadar.audit_*` table (spec 13 §4.3 append-only grants).

### 5.4 Interfaces

```rust
// daromadar-daemon::migrate
pub const MIGRATE_LOCK_KEY: i64 = 0x6461_726f_6d61_6472;
pub struct SchemaStatus { pub schema: &'static str, pub applied: Option<i64>, pub embedded_latest: i64 }
pub enum MigratePlan { UpToDate, Apply(Vec<&'static str>), SchemaTooNew { schema: &'static str, db: i64, binary: i64 } }
pub struct PassReport { pub applied: Vec<(&'static str, Vec<i64>)>, pub pre_migration_dump: Option<PathBuf>, pub grants_applied: Vec<&'static str> }
pub async fn status(app_pool: &daromadar_store_pg::PgPool, stores: &StoresConfig) -> Result<Vec<SchemaStatus>, MigrateError>;
pub fn plan(status: &[SchemaStatus]) -> MigratePlan;
pub async fn run_pass(owner: &OwnerConnector, stores: &StoresConfig, backup: &BackupConfig) -> Result<PassReport, MigrateError>;
#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
  #[error("schema {schema} is at {db}, binary knows {binary}")] SchemaTooNew { schema: &'static str, db: i64, binary: i64 },
  #[error("owner credentials missing")] OwnerCredentialsMissing,
  #[error("migration of schema {schema} failed")] Migrate { schema: &'static str, source: Box<dyn std::error::Error + Send + Sync> },
  #[error("grant pass for schema {schema} failed")] Grants { schema: &'static str, source: Box<dyn std::error::Error + Send + Sync> },
  #[error("database: {0}")] Db(String),
  #[error("migration lock not acquired within 60 s")] LockTimeout,
}
```

The daemon never names `sqlx` (spec 00 §3.3): the pool type `PgPool` and `connect_pool` (one pool for the app role,
shared by every pg adapter), the connection settings (`PgConfig`, built from `[db]`), the outer lock of §5.2 step 1
(`OuterMigrationLock`), the §5.1 bootstrap (`run_bootstrap`) and the generic engine grants of row 6
(`apply_engine_grants`) are `daromadar-store-pg` exports (spec 13 §3.3); `OwnerConnector` wraps the owner's
`PgConfig`. The `SchemaStatus` above is this module's per-schema row; spec 13's single-schema type is
`SchemaVersion`.

`status` reads each used schema's `<schema>._migrations` as the app role (every grant routine leaves `SELECT` on it)
and compares with the adapter's embedded migration list. A schema whose migrator reports "database ahead" (spec 13
`DatabaseAhead`, or the engine's equivalent) maps to `SchemaTooNew`. Errors carry no SQL text with literals and no
password.

### 5.5 `db` commands

```
daromadar db bootstrap-sql
daromadar db migrate [--status]
daromadar db rotate-passwords [--role owner|app|both]
```

- `bootstrap-sql`: §5.1. Needs no database connection.
- `migrate`: the §5.2 pass. Refuses while the daemon holds `<data>/daemon.lock` (exit 6, CONFLICT), because a running
  daemon checked the schema only at its start. `SchemaTooNew` → exit 78; PostgreSQL unreachable → exit 12;
  `LockTimeout` (another pass running) → exit 6 (spec 09 §9.2). `--status` changes nothing: it prints `status` per schema (applied vs embedded), the `plan`, and the grant
  routines a pass would run. To skip the pre-migration dump, set `backup.pre_migration = false`.
- `rotate-passwords` (`--role` default `both`; no admin URL needed): daemon stopped (exit 6 otherwise). Each role changes its own password
  (`ALTER ROLE CURRENT_USER WITH PASSWORD …`, which PostgreSQL allows a role to do for itself), then the new value
  replaces the file atomically (write `<file>.tmp` 0600, `fsync`, rename). The ClickHouse, collector, Valkey and Qdrant secrets under `<config>/infra/secrets/`
  are rotated by deleting the file, running `infra render --update` (which generates the missing secret and re-renders
  the files that embed it) and restarting the compose services.

## 6. `daromadar init`

```
daromadar init [--non-interactive] [--yes] [--db-admin-url <url>] [--infra compose|native|external]
               [--preset balanced|strict] [--password-file <p>] [--vault-passphrase-file <p>]
               [--providers claude,codex,agy] [--no-providers] [--install-service] [--start] [--download-models]
               [--age-recipient <recipient>] [--keychain-slot] [--checkpoint-mirror-dir <dir>]
               [--accept-terms <id,…>] [--reset-password] [--rotate-token]
```

`--db-admin-url` (env `DAROMADAR_DB_ADMIN_URL`) is the superuser URL for step 4; it is used once and never written to
disk. `--password-file` / `--vault-passphrase-file` (0600 files) replace the prompts for non-interactive use.
`--reset-password`, `--rotate-token` and `--accept-terms` are spec 09's (console password reset; local API token
rotation; non-interactive vendor-terms acknowledgement, spec 09 §9.6). Spec 09 §9.3 lists this command with the union
of these flags.

By milestone (spec 11 §3.4; decision of 2026-12-04 below): M2 builds the step engine with steps 1 (also creating
`<data>/checkpoints/audit/`), 2 (the M2 templates: `policy.toml` = the built-in `balanced`, a claude-only
`routing.toml` without a `resume` key for claude, spec 05 §11; no mirror offer, because `audit.checkpoint_mirror_dir`
is refused until `m4-telemetry`), 4, 5, 6 (without the console password, which arrives with `m7-console`; in a
dev-tools build with `<data>/dev/` and its control-MAC key), 10 and an
interim step 11 for `claude` (spec 05 §14.5: the profile directories, the terms acknowledgement offline, and the
vendor login command printed for the owner to run). Steps 7 and 9 arrive with `m4-vault-wiring`, step 8 (the first
signed checkpoint, after step 7) with `m4-telemetry`, step 11 in full with `m6-router` (`providers login`), and steps
3, 12, 13 and 14 with `m7-ops` (spec 11 §3.4: the remaining steps). Their flags exit 2 naming the milestone until
then; spec 09 §9.3 lists every flag's M2 behaviour.

Every step detects whether it is already done and skips it, so `init` can be re-run after a failure. Prompts use
`rpassword` [research: deps Q7-support-crates]; secrets typed by the user are held in `zeroize` buffers and never
logged. Failure exit codes are spec 09 §9.2's; the failed step number and the remediation are always printed.

| # | step | done-detection | failure behaviour |
|---|---|---|---|
| 1 | detect platform; resolve dirs (§9.1); create config, data, logs, `data/{providers,artifacts,models,checkpoints,run}`, `config/secrets` with mode 0700 | dirs exist with mode 0700 | exit 1; an existing dir or secret file with a looser mode is tightened (`init` is a repair path, `serve` refuses, §7.3) and reported |
| 2 | write `daromadar.toml`, `policy.toml` (preset `--preset`, default `balanced`, spec 07), `routing.toml` (spec 05) from embedded templates, 0600. When `daromadar.toml` is created: offer `audit.checkpoint_mirror_dir` (spec 08 §19; a directory on another volume than `<data>`, e.g. removable or synced storage; `--checkpoint-mirror-dir`; empty answer = unset, doctor `audit.mirror` then warns) and, with `--age-recipient`, set `backup.age_recipient` to the same recipient (§10.2) | file exists (never overwritten; a newer template is written next to it as `<name>.new`) | exit 1 |
| 3 | `--infra compose`: run `infra render` (§4) and print the `docker compose up` command; wait until `db.url` answers (`--non-interactive`: up to 120 s) | `<config>/infra/compose.yaml` exists and `db.url` answers | not answering after the wait → exit 11 (NEEDS_HUMAN) with the command to run; container runtime not answering → exit 12 |
| 4 | bootstrap (§5.1) using `--db-admin-url` (compose: `pgadmin` + `infra/secrets/pg-superuser.pass`); write `secrets/pg-owner.pass`, `secrets/pg-app.pass` (0600) first. Without an admin URL: write the two password files if absent, print the §5.1 `psql` script itself (the text `daromadar db bootstrap-sql` prints once `m7-ops` builds that command) with the line that runs it as a superuser, and stop | owner and app can connect; `server_version_num ≥ 160000` | no admin URL → exit 11 (NEEDS_HUMAN); unreachable → exit 12; version < 16 → exit 12 with message (spec 09 §9.2) |
| 5 | migration and grant pass (§5.2) | `migrate::plan` = `UpToDate` and the grant pass succeeded | exit 6 if the daemon holds the lock; `SchemaTooNew` → exit 78; otherwise exit 1 |
| 6 | first, if it is missing, create `<data>/auth-mac.key`: 32 bytes from `Entropy`, mode 0600, written atomically (`<file>.tmp` 0600, `fsync`, rename); its content is K_auth, the key that MACs the authentication rows (`auth_mac` of `api_tokens`, `console_sessions`, `console_credentials`; spec 13 owns the columns, spec 09 §3.1 the MAC input and verification). The key is outside the database so that a database writer without `<data>/` (spec 14 ADV-04a) cannot mint or edit a token, session or credential. Then `ControlStore::bootstrap_workspace` (spec 13: workspace `default`, owner and daemon actors, console credential MAC'd under K_auth, audit chain genesis); the console owner password is prompted twice (≥ 12 characters) and hashed as spec 09 §3.2 defines. init records no policy version: a non-built-in row needs the control MAC, which does not exist before step 7. The daemon's boot load records it (spec 07 §9.2, §9.5). In a binary built with `dev-tools` (spec 11 §3.4) the step also creates `<data>/dev/` (0700) and, if it is missing, `<data>/dev/control-mac.key`: 32 bytes from `Entropy`, 0600, written atomically in the same way; its content is the key of `DevControlMacKey` (spec 07 §9.5). A release build never creates `<data>/dev/` | `auth-mac.key` exists (32 bytes, 0600); owner actor + credential row exist; in a dev build also `<data>/dev/control-mac.key` (32 bytes, 0600) | exit 1 |
| 7 | create the vault (spec 04): random master key, `passphrase` slot (Argon2id, production parameters); passphrase prompted twice, ≥ 12 characters, must differ from the console password; optional `age` slot (`--age-recipient`, cargo feature) and `keychain` slot (`--keychain-slot`, opt-in); write the first vault checkpoint to `<data>/checkpoints/` | `tijori.vaults` row for the workspace | exit 1 |
| 8 | first signed audit checkpoint (spec 08; needs the unsealed vault from step 7) | a checkpoint for the chain exists | exit 1 |
| 9 | seal the vault (drop the master key) | — | — |
| 10 | write `<data>/local-api.token` (0600) if no active local token exists, or replace it with `--rotate-token` (spec 09 §3.7); the `local_cli` `api_tokens` row is MAC'd under K_auth (step 6) | active token row (MAC verifies under K_auth) + file | exit 1 |
| 11 | providers (default: those whose binary is on PATH): create the provider's profile root and vendor directory of spec 05 §4.1 (0700; daromadar writes no file inside them), run `daromadar providers login <name>` (the vendor's own flow inside that profile [brief §7]), then `daromadar providers self-test <name>` (spec 05 §4.10); the `daromadar.provider_profiles` row is written by spec 05's code | row exists and the provider is certified | warn and continue; the provider stays `uncertified` (spec 05) |
| 12 | `--download-models`: fetch the configured embedder model into `<data>/models/` with SHA-256 pin (spec 02 `nuqta-embed`) | file present, hash matches | warn; memory indexing waits for the model |
| 13 | `--install-service`: render and install the unit (§7); `--start` also starts it | unit file present and identical | warn |
| 14 | run `daromadar doctor` and print its table | — | with `--non-interactive`, exit with doctor's code (0 / 14 / 9, §8) |

Exit codes of `init` are spec 09 §9.2's: 0; 11 SQL or a command printed for the owner to run; 12 PostgreSQL, compose
infrastructure or container runtime not answering, or PostgreSQL < 16; 6 a migration is pending while the daemon
runs; 78 `SchemaTooNew`; with `--non-interactive` doctor's 9 / 14; 1 any other step failure.

Vendor login commands run by step 11 (spec 05 owns details; until `m6-router` step 11 prints the Claude command for
the owner to run instead, spec 05 §14.5): Claude through the official binary with
`CLAUDE_CONFIG_DIR=<profile>` (or the `claude setup-token` mode, whose token becomes a vault secret [brief §7;
research: claude Q7e]); Codex with `CODEX_HOME=<data>/providers/codex/home codex login --device-auth -c
cli_auth_credentials_store="file"` (spec 05 §14.2) [research: codex Q3c, Q8b]; agy through its own sign-in with the
profile isolation that spec 05 settles (**Probe:** HOME override vs keychain [brief §7]).

**Probe:** (P-CX-11, extended) confirm that `codex login status -c cli_auth_credentials_store="file"` and `codex
app-server -c cli_auth_credentials_store="file"` both find the device-auth login stored in
`<data>/providers/codex/home/auth.json`, and that no macOS Keychain item is created during login, status or the
app-server probe.

## 7. Service units

`daromadar service install|uninstall|start|stop|status` renders and manages the unit. Rendering is pure
(`daromadar-daemon::service`) and golden-tested; only the `system` module calls `launchctl` / `systemctl`.

```rust
pub struct UnitParams { pub binary: PathBuf, pub dirs: daromadar_types::paths::Dirs, pub daromadar_home: Option<PathBuf>, pub path_env: String, pub home: PathBuf, pub stop_timeout_s: u64 }
pub fn render_launchd_plist(p: &UnitParams) -> String;
pub fn render_systemd_user_unit(p: &UnitParams) -> String;
```

`path_env` is computed at install time: the directories of the resolved `claude`, `codex`, `agy` binaries, then
`/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin` (macOS) or `/usr/local/bin:/usr/bin:/bin` (Linux), de-duplicated.
`dirs` is the install-time result of `daromadar_types::paths::resolve` (§9.1). Every unit exports spec 00 §11.6's
per-directory overrides with these absolute paths: `DAROMADAR_CONFIG_DIR = dirs.config`, `DAROMADAR_DATA_DIR =
dirs.data`, `DAROMADAR_LOG_DIR = dirs.logs`. They take precedence over `DAROMADAR_HOME` and the `XDG_*` defaults, so the
service resolves the same config, data and log directories as the installing shell. This holds even when the service
manager's environment lacks the shell's `XDG_*` or `DAROMADAR_*` values. `daromadar_home` is set only when
`DAROMADAR_HOME` was set at install time. The unit then also exports it, and it decides `state` only; on Linux,
`state` is otherwise just the parent of the default logs directory, and the exported `DAROMADAR_LOG_DIR` replaces
that. `service install` re-renders the unit when the resolved directories change; doctor `service.unit` compares the
unit's three paths with the current resolution and warns on a mismatch. The daemon never inherits other variables
into provider children (spec 05 builds each child's environment explicitly).

`stop_timeout_s` = `daemon.shutdown_grace` + max(`mcp.shutdown_grace`, `zaamin.shutdown_grace`) + 15 s, computed at
install time (60 s with the defaults): the shutdown sequence (§7.3, spec 09 §10) waits up to `daemon.shutdown_grace` for
in-flight turns, then gives vendor subprocesses 5 s between SIGTERM and SIGKILL, then stops the MCP server and zaamin at
the same time, then flushes for at most 5 s; the extra 5 s is margin. `service install`
re-renders the unit when the value changes.

Core dumps are off for the daemon, because it holds the unsealed vault key and decrypted secrets in memory (spec 04
§19 item 8): both units set the core limit to 0, and `daromadar serve` itself lowers `RLIMIT_CORE` (soft and hard) to
0 at startup, before the vault can be unsealed, through `rustix::process::setrlimit` in its `system` module (safe API;
covers a `serve` started by hand from a shell). Lowering a limit is always permitted; if the call fails anyway,
`serve` exits 78 (§7.3).

### 7.1 macOS: launchd user agent

File `~/Library/LaunchAgents/daromadar.serve.plist`, label `daromadar.serve`.

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>daromadar.serve</string>
  <key>ProgramArguments</key><array><string>/Users/USER/.local/bin/daromadar</string><string>serve</string></array>
  <key>EnvironmentVariables</key><dict>
    <key>PATH</key><string>PATH_ENV</string>
    <key>DAROMADAR_CONFIG_DIR</key><string>CONFIG_DIR</string>
    <key>DAROMADAR_DATA_DIR</key><string>DATA_DIR</string>
    <key>DAROMADAR_LOG_DIR</key><string>LOG_DIR</string>
    <!-- only when UnitParams.daromadar_home is set: <key>DAROMADAR_HOME</key><string>…</string> -->
  </dict>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>ProcessType</key><string>Standard</string>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ExitTimeOut</key><integer>STOP_TIMEOUT_S</integer>
  <key>SoftResourceLimits</key><dict><key>NumberOfFiles</key><integer>4096</integer><key>Core</key><integer>0</integer></dict>
  <key>HardResourceLimits</key><dict><key>Core</key><integer>0</integer></dict>
  <key>Umask</key><integer>63</integer>
  <key>StandardOutPath</key><string>LOG_DIR/launchd.out.log</string>
  <key>StandardErrorPath</key><string>LOG_DIR/launchd.err.log</string>
</dict></plist>
```

`CONFIG_DIR`, `DATA_DIR` and `LOG_DIR` stand for `dirs.config`, `dirs.data` and `dirs.logs` (defaults
`/Users/USER/Library/Application Support/daromadar`, the same, and `/Users/USER/Library/Logs/daromadar`);
`STOP_TIMEOUT_S` is `UnitParams.stop_timeout_s`; the renderer XML-escapes every substituted value.

- `LimitLoadToSessionType = Aqua`: the agent runs only in the GUI login session, where the login keychain is unlocked
  (agy keyring and Claude's per-config-dir Keychain entry, §1).
- `KeepAlive.SuccessfulExit = false`: restart after a crash or a non-zero exit, not after a clean stop (exit 0).
  launchd has no equivalent of systemd's `RestartPreventExitStatus`, so exit 78 is retried every `ThrottleInterval`
  (10 s); each attempt logs the same error and `daromadar service status` shows the last exit code.
- `Umask` 63 = 0077. `ExitTimeOut` = `stop_timeout_s` (§7). `Core` 0 in both limit dictionaries disables core dumps
  (**Probe:** launchd honours `Core` in `HardResourceLimits` for user agents on macOS 14 and 26).
- Commands used by `service` (**Probe:** on macOS 14 and 26): `launchctl bootstrap gui/<uid> <plist>`,
  `launchctl kickstart -k gui/<uid>/daromadar.serve`, `launchctl bootout gui/<uid>/daromadar.serve`,
  `launchctl print gui/<uid>/daromadar.serve`.
- Optional native-service agents rendered by `daromadar service install --component clickhouse|otelcol` for route B
  of §3.2: labels `daromadar.clickhouse` (`clickhouse server --config-file <data>/clickhouse/config.xml`) and
  `daromadar.otelcol` (`otelcol-contrib --config <config>/infra/otelcol/config.native.yaml`), same keys as above minus
  `LimitLoadToSessionType`.

### 7.2 Linux: systemd user unit

File `~/.config/systemd/user/daromadar.service`:

```ini
[Unit]
Description=daromadar personal agent daemon
StartLimitIntervalSec=300
StartLimitBurst=5

[Service]
Type=notify
NotifyAccess=main
ExecStart=%h/.local/bin/daromadar serve
Environment=PATH=PATH_ENV
Environment=DAROMADAR_CONFIG_DIR=CONFIG_DIR
Environment=DAROMADAR_DATA_DIR=DATA_DIR
Environment=DAROMADAR_LOG_DIR=LOG_DIR
EnvironmentFile=-CONFIG_DIR/daromadar.env
# only when UnitParams.daromadar_home is set: Environment=DAROMADAR_HOME=…
Restart=on-failure
RestartSec=5s
RestartPreventExitStatus=78
TimeoutStopSec=STOP_TIMEOUT_S
KillMode=mixed
UMask=0077
NoNewPrivileges=yes
LimitNOFILE=4096
LimitCORE=0

[Install]
WantedBy=default.target
```

- `CONFIG_DIR`, `DATA_DIR`, `LOG_DIR` are `dirs.config`, `dirs.data`, `dirs.logs`, quoted with systemd's
  specifier and quoting rules (`%` doubled; values with spaces in double quotes); `STOP_TIMEOUT_S` is
  `UnitParams.stop_timeout_s` (plain seconds). The optional `daromadar.env` holds
  variables such as `DAROMADAR_LOG`. It must not set the three directory variables: `daromadar.env` lives in the
  config directory, so a value there could not move the directory that holds the file. Doctor `service.unit` warns
  if it does.
- `Type=notify`: the daemon sends `READY=1` after the startup self-tests (§8.2) and `STOPPING=1` on shutdown, via the
  `NOTIFY_SOCKET` datagram socket (std `UnixDatagram`, in the daemon's `system` module; no extra crate).
- `KillMode=mixed`: SIGTERM to the daemon, which interrupts its provider children itself; SIGKILL to leftovers after
  the timeout.
- Without a login session (`loginctl enable-linger`), the Secret Service may be unavailable: Codex uses its file
  credential store in the dedicated profile [research: codex Q3c]; agy and the `keychain` vault slot may fail
  (**Probe**); the vault then stays sealed and runs park in `waiting_unseal`.
- Logs: stderr goes to the journal (`journalctl --user -u daromadar`); file logs as in §12.

### 7.3 Daemon lifecycle contract

| condition | daemon action | exit code |
|---|---|---|
| config parse/validation error, unknown key, `config_version` too new | log, exit | 78 (EX_CONFIG; not restarted by systemd) |
| until `m4-vault-wiring`: a release build whose `policy.toml` compiles to another hash than the built-in `balanced` (spec 07 §9.5) | log the file and `m4-vault-wiring`, exit | 78 |
| a release build (without `dev-tools`) finds a `[dev]` table, `DAROMADAR_CRASHPOINT` or an existing `<data>/dev/` (spec 11 §3.4 dev build guard; a dev build uses its own data directory and database) | log the key or directory and the rule, exit | 78 |
| `<data>`, `<data>/checkpoints`, `<config>/secrets`, `<config>/infra/secrets`, `local-api.token`, `auth-mac.key` or any secret file of §4 is missing (`auth-mac.key`), group- or other-accessible, or not owned by the user (doctor `dirs.perms` fail; spec 14); in a dev build the same for `<data>/dev/` and `<data>/dev/control-mac.key` (missing, or not exactly 32 bytes, also refuses) | log the path, the `chmod` (or `chown`) fix and `daromadar doctor --fix` (labelled "planned (available from milestone M7)" until `m7-ops`; missing `auth-mac.key` or dev control-MAC key: `daromadar init`), exit | 78 |
| lowering `RLIMIT_CORE` to 0 fails (§7) | log, exit | 78 |
| `SchemaTooNew` (database newer than binary) | log, exit | 78 |
| PostgreSQL unreachable at start | retry with backoff for `db.startup_wait`, then exit | 75 (EX_TEMPFAIL; restarted) |
| migrations pending, `db.migrate_on_start = "check"` (default) | log "run `daromadar db migrate`", exit | 78 |
| migrations pending, `"auto"` | load owner credentials (missing → `OwnerCredentialsMissing`, exit 78); run the §5.2 pass (pre-migration dump, outer lock, migrations, grants); continue | — (owner credentials missing or a failed migration or grant pass: 78, not restarted; `LockTimeout`, i.e. a `db migrate` holds the outer lock: 75, restarted by the units, and systemd's `StartLimitBurst` ends a loop; spec 09 §9.2, §10 step 7) |
| schema up to date | run the grant pass only if `"auto"`; otherwise nothing (the app role cannot run it) | — |
| optional service down | start degraded, report in `/api/v1` health (spec 09) | — |
| vault sealed (default after start) | start; secret-needing runs park `waiting_unseal` [brief §1]; if `policy.toml` compiles to a different hash than built-in balanced, every run parks `waiting_unseal` until unseal (spec 07 §9.5 sealed hold; from `m4-vault-wiring`, before which a release build refuses to start, row above) | — |
| SIGTERM / SIGINT | spec 09 §10 owns the sequence; in order: stop accepting runs and starting attempts, approved executions and auxiliary model calls; wait for in-flight turns up to `daemon.shutdown_grace`; close the gate of every turn left and terminate its vendor subprocess (SIGTERM, SIGKILL after 5 s; those turns re-run as new attempts after restart); stop the MCP server and the zaamin worker (which stops claiming and releases its leases); write final audit checkpoints (spec 08 §7.3); flush the outbox consumer's in-flight batch; `TelemetryGuard::shutdown(5 s)` (`force_flush` then `shutdown_with_timeout` inside `spawn_blocking` [research: clickstack Q4d], spec 08 §11; until `m4-telemetry` the guard holds no provider and returns at once, spec 08 §11 "By milestone"); the unit stop timeout covers the whole sequence (§7) | 0 |
| SIGHUP, or `daromadar config reload` (spec 09) | reload `policy.toml` and `routing.toml` (new `policy_versions` row, spec 07; routing per spec 05); `daromadar.toml` changes need a restart. Policy reload from `m4-policy`, routing reload and `config reload` from `m6-router` | — |
| SIGHUP until then (spec 09 §10's interim row) | reopen logs and read both files again: unchanged → go on; broken → log, keep the boot version; changed and valid → stop at once (no admission, gates closed, shutdown checkpoint) | 78 for a changed valid file, so the unit does not restart it with the old policy; `daromadar serve` loads the new file when started again |

## 8. `daromadar doctor`

```
daromadar doctor [--json] [--live] [--fix] [--only <id-prefix>] [--skip <check-id>]... [--timeout 5s]
```

Exit code (spec 09 §9.2 owns the numbers, resolution A4; doctor does not reuse 1 ERROR or 2 USAGE for check results): 0 if every
check is `pass` or `skip`; 14 (`WARNINGS`) if the worst result is `warn`; 9 (`VERIFY_FAILED`) if any check is
`fail`. `--live` additionally runs the provider self-tests (`daromadar providers self-test`, spec 05 §4.10), which
spend a small amount of subscription quota; without it, the last stored result is shown. When the daemon is running,
provider live probes are delegated to it (the self-test endpoint of spec 09) so a profile is never used by two
processes at once. `--fix` repairs what can be repaired offline without data loss: directory and secret-file modes
and ownership-preserving `chmod` (`dirs.perms`), and re-running the grant pass of §5.2 when owner credentials are
present (`db.roles`); it never migrates, deletes or rotates anything.

```rust
// daromadar-daemon::health
pub enum CheckStatus { Pass, Warn, Fail, Skip }
pub struct CheckResult { pub id: &'static str, pub status: CheckStatus, pub summary: String, pub remediation: Option<String>, pub elapsed_ms: u64 }
#[async_trait::async_trait]
pub trait Check: Send + Sync { fn id(&self) -> &'static str; fn startup(&self) -> StartupRole; async fn run(&self, cx: &CheckContext) -> CheckResult; }
pub enum StartupRole { Required, Degrades, DoctorOnly }
pub struct CheckContext { /* dirs, loaded config, optional pools, runtime socket, clock, process spawner, fs probe */ }
pub async fn run_all(checks: &[Box<dyn Check>], cx: &CheckContext, filter: Option<&str>) -> Vec<CheckResult>;
```

Summaries never contain secrets, passwords, tokens or prompt text (brief §3).

### 8.1 Check list

| id | what | pass | warn | fail | startup role |
|---|---|---|---|---|---|
| `platform` | OS, arch, macOS ≥ 14 / systemd present | supported | — | unsupported | Required |
| `build.dev` | the binary was built with feature `dev-tools` (spec 00 §3.4) | release build | dev build ("development build"; it must use its own data directory and database, §7.3) | — | DoctorOnly; until `doctor` exists (`m7-ops`) `serve` logs the same warning at every start and `GET /api/v1/health` carries `"dev_build": true` (spec 09 §7.2) |
| `dirs.perms` | config, data, logs, `<config>/secrets`, `<config>/infra/secrets`, `<data>/checkpoints` exist, owned by the user, mode 0700; `local-api.token`, `auth-mac.key` and every secret file of §4 0600 | ok | — | missing, not owned by the user, or group/other-accessible (spec 14; `--fix` repairs the mode) | Required |
| `auth.rows` | every live `daromadar.api_tokens`, `daromadar.console_sessions` and `daromadar.console_credentials` row verifies its `auth_mac` under K_auth (`<data>/auth-mac.key`, §6 step 6); live = not revoked and not expired | all verify | — | any row fails (forged or edited by a database writer, or K_auth replaced, e.g. after a restore from another host: run `daromadar init --reset-password --rotate-token`; until `m7-console` builds those flags the text labels them "planned (available from milestone M7)" and says to put back the `<data>/auth-mac.key` that wrote the rows if it was replaced); the summary gives counts per table, never token or hash values | Required |
| `config` | parse + validate `daromadar.toml`, `policy.toml`, `routing.toml` | ok | `.new` template pending | invalid | Required |
| `db.reachable` | connect as `daromadar_app` within `db.connect_timeout` | ok | — | error | Required |
| `db.version` | `server_version_num` | ≥ 180000 | 160000–179999 | < 160000 | Required |
| `db.roles` | §5.3 invariants | all hold | — | any violated | Required |
| `db.encoding` | `pg_encoding_to_char(encoding)` of database `daromadar` | `UTF8` | — | other | Required |
| `db.schema.<s>` | applied vs embedded migration version per schema | equal | behind (`daromadar db migrate` pending; `serve` exits 78 unless `db.migrate_on_start = "auto"`) | ahead (`SchemaTooNew`) | Required |
| `db.notify` | LISTEN/NOTIFY round trip on a probe channel | < 1 s | — | none received | Degrades |
| `db.restore_leftover` | leftovers of `daromadar restore` (§10.3): `daromadar_pre_restore_*` or `daromadar_restore_*` databases, `*.pre-restore-*` paths, an unfinished `<data>/restore-*.journal` | none | any exists (summary names them; an unfinished journal: re-run `daromadar restore` to complete or reverse the swap; retained previous installation: `DROP DATABASE` / delete once satisfied, they hold an older vault ciphertext and key slots) | — | DoctorOnly |
| `clock.db_skew` | `(extract(epoch from clock_timestamp())*1000)::bigint` vs host clock | ≤ 2 s | ≤ 30 s | > 30 s (leases use the DB clock, TOTP uses the host clock) | Degrades |
| `clock.ntp` | Linux: `timedatectl show -p NTPSynchronized`; macOS: skip | yes | no | — | DoctorOnly |
| `clickhouse` | `GET /ping`, `SELECT version()` ≥ 26.2, `daromadar_writer` + `daromadar_reader` auth, `default` user rejected, spec 08 tables in `daromadar_analytics` present | ok | disabled in config (`telemetry.clickhouse.enabled = false`: skip) | unreachable / old / `default` user accepted | Degrades |
| `clickhouse.grants` | `SHOW GRANTS` as `daromadar_writer` and as `daromadar_reader`, compared with the §4 users table. Doctor reads the grants and never runs `TRUNCATE` or `DELETE` to test them: if the grant were present, the test would destroy the checkpoint copy (the statement itself is tried only in the integration tier) | grants equal the §4 table | disabled in config (skip) | the writer holds `TRUNCATE`, `DROP`, `ALTER DELETE`, `ALTER UPDATE` or a wide `ALTER` on `daromadar_analytics.*`, or holds `ALTER MODIFY TTL` on `daromadar_analytics.*` or on `audit_checkpoints`, or lacks `CREATE VIEW ON default.*`, or the reader holds anything beyond `SELECT` (**Probe:** `SHOW GRANTS` output format on the pinned ClickHouse) | Degrades |
| `clickstack.url` | host of `telemetry.clickhouse.ui_url` | not `127.0.0.1` (default `localhost`) | host is `127.0.0.1`: the owner's browser would send the console cookie `daromadar_session` to ClickHouse, whose HTTP logs may store it (spec 09 §3.4) | — | DoctorOnly |
| `otel.collector` | `GET :13133/` health; POST empty OTLP traces export with bearer → 2xx; without bearer → 401 | ok | disabled (skip) | unreachable, or accepts unauthenticated | Degrades |
| `outbox.lag` | oldest undelivered `daromadar.telemetry_outbox` row age; count of dead rows (spec 08 §15) | < 5 min and no dead rows | < 24 h, or any dead row (`daromadar stats retry-dead`) | ≥ 24 h | DoctorOnly |
| `container.socket` | discovery (§3.5) | found (prints source) | — | none | Degrades |
| `container.engine` | engine `/version` and spec 06 §4 platform classification: Docker ≥ 25.0.5 (also inside Colima), rootless Podman ≥ 5.8; Docker Desktop / OrbStack (or `sandbox.platform = "byo-docker"`) classified as bring-your-own | ok | bring-your-own runtime with explicit `sandbox.relay_target` and `egress.bind` (acceptance decided by `container.relay`) | too old; unsupported runtime (Rancher Desktop, Lima without Colima, Podman machine); bring-your-own with `sandbox.relay_target` or `egress.bind` left `"auto"` (refused at preflight, spec 06 §3.5; set both) | Degrades |
| `container.images` | workspace/browser/relay images present with the ids recorded in `[sandbox.images]` (§3.6, spec 06 §13) | ok | — | missing or id mismatch (rebuild with `cargo xtask images build`; sandbox tools disabled) | Degrades |
| `container.relay` | the sandbox network self-test (spec 06 §4 preflight): (a) a throwaway sandbox reaches the daemon proxy through its relay; (b) direct egress from it fails (public address, external DNS); (c) host services are unreachable from it (gateway IP / host mapping on the §2 ports, including 5432, 8123, 4318, 3939) | (a), (b), (c) hold | — | any fails: the sandbox stays disabled; a bring-your-own runtime (Docker Desktop, OrbStack) is refused (resolution B9) | Degrades |
| `container.browser_sandbox` | spec 06 Chromium-sandbox self-test in the browser image | active | — | inactive | Degrades |
| `exposure.bridge` | Linux: TCP connect from the host to `<bridge gateway IP>:<port>` for 5432, 8123, 4318, 13133, 6333, 6334, 6379, 3939 | all refused | — | any accepted | Degrades |
| `egress.bind` | resolved proxy bind address | loopback / bridge IP | — | `0.0.0.0` or `::` | Required |
| `providers.<id>.binary` | resolved binary, `--version`, SHA-256 (spec 05 §4.3) | found; version and SHA-256 equal `provider_profiles.certified_version` / `certified_binary_sha256` | changed: provider `uncertified`, self-test pending (§11.3) | missing while enabled | Degrades |
| `providers.<id>.login` | Claude: `claude auth status` JSON `authMethod` [research: claude Q7e]; Codex: `codex login status -c cli_auth_credentials_store="file"` with `CODEX_HOME=<data>/providers/codex/home`; agy: **Probe** (non-quota status command; else `--live` only) | logged in | unknown | logged out | DoctorOnly |
| `providers.<id>.selftest` | `provider_status.state` and `provider_profiles.certified_at_ms` (spec 05 §4.10); `--live` re-runs `self_test(Canary)` | certified for the current binary | never certified | `uncertified` after a failed self-test or lockdown violation | DoctorOnly |
| `providers.<id>.reserve` | spec 05 §10.4: routing.toml `allow_unattended` and `reserve_utilization` for a provider that reports no utilization: codex with `quota_probe = "none"`, or agy without a `/usage` observation newer than `usage_poll_max_age` | reserve enforceable, or `allow_unattended = false`, or `reserve_utilization = 1.0` | `allow_unattended = true` with `reserve_utilization < 1.0` on such a provider (exit 14) | — | DoctorOnly |
| `providers.agy.global_config` | the owner's global `~/.gemini/config/mcp_config.json` and `~/.gemini/config/hooks.json` (spec 14 R-03; agy may load them [research: agy Q4a, Q5]) | absent or empty | either declares a server or hook | — | DoctorOnly |
| `providers.claude.managed_settings` | presence of Claude managed (enterprise) settings, which apply whatever flags are passed (spec 14 R-16) (**Probe:** location per OS) | none | present (summary names the file) | — | DoctorOnly |
| `providers.<id>.terms` | `provider_profiles.terms_ack_at_ms` and `terms_digest` against the release's quote set (spec 05 §14.4) | acknowledged, digest current | — | enabled but never acknowledged, or digest stale after a terms-text change: the provider is not routable until `providers login` repeats the terms step | DoctorOnly |
| `vault.state` | vault exists; slots by kind; sealed or unsealed (from daemon if running) | exists, passphrase slot present | sealed with runs in `waiting_unseal`, or the sealed policy hold is set (spec 07 §9.5) | missing | DoctorOnly |
| `vault.checkpoint` | latest file in `<data>/checkpoints/` vs DB counter (spec 04) | equal | DB ahead (checkpoint stale) | DB behind (rollback suspected) | Degrades |
| `audit.checkpoint` | latest audit checkpoint vs chain head (fast; full via `daromadar audit verify`, spec 08); the summary prints the unanchored tail (entries after the newest signed checkpoint) and its age (spec 14 R-08) | consistent, tail younger than 24 h | checkpoint deferred while sealed, or tail older than 24 h | mismatch / truncation | Degrades |
| `audit.integrity` | unresolved `audit.head_mismatch` per chain (spec 08 §6.4): while one is open, new `Effect` tool calls are denied with reason `audit_integrity` (calls already `allowed` or `approved` end `failed(reeval_blocked)` with `blocked_by = audit_integrity`, spec 12 §17.6) and checkpoint signing is suspended (resolution B6) | none open | — | open: run `daromadar audit verify`, then `daromadar audit acknowledge --workspace <id> --seq <found_seq>` (re-auth) | DoctorOnly |
| `audit.mirror` | `audit.checkpoint_mirror_dir` (spec 08 §19): set, exists, writable, owned by the user, and on a different volume (`st_dev`) than `<data>` | all hold | unset, or on the same volume as `<data>` (resolution B6; spec 08 §7.5 uses it as a signing basis only outside `<data>`) | set but missing or not writable | DoctorOnly |
| `disk.free` | free space on the volumes holding data and logs | ≥ 5 GiB | ≥ 1 GiB | < 1 GiB | Degrades |
| `disk.encryption` | full-disk encryption of the volume holding `<data>` (macOS FileVault, Linux LUKS / dm-crypt; **Probe:** detection method per OS); the summary also prints the sizes of `<data>/providers/*` and `<data>/artifacts` (spec 14 R-15) | on | off or unknown | — | DoctorOnly |
| `models.embedder` | configured model file present and SHA-256 matches (spec 02) | ok | missing | hash mismatch | Degrades |
| `service.unit` | unit installed, points at this binary, loaded/running; its `DAROMADAR_CONFIG_DIR`, `DAROMADAR_DATA_DIR`, `DAROMADAR_LOG_DIR` equal the current resolution (§7); `daromadar.env` sets none of them; the unit sets the core limit to 0 (`Core` 0 in both plist limit dictionaries, `LimitCORE=0`; spec 04 §19 item 8) | ok | not installed; directory mismatch (re-run `daromadar service install`); `daromadar.env` sets a directory variable; core limit missing or not 0 in the installed unit (re-run `daromadar service install`) | points at another binary | DoctorOnly |
| `api.health` | `GET http://<console.listen>/api/v1/health` with the local token (spec 09) | ok | daemon not running | unhealthy | DoctorOnly |
| `runs.parked` | counts of runs `waiting_unseal`, `waiting_quota`, and runs parked as `VersionMissing` [brief §6.3] | zero `VersionMissing` | any parked | — | DoctorOnly |

### 8.2 Startup self-tests

`daromadar serve` runs every check whose role is `Required` or `Degrades` before it reports ready (systemd `READY=1`).
A `Required` failure exits (codes in §7.3). A `Degrades` failure disables the dependent feature and is reported by the
health endpoint until a periodic re-check (every 60 s) passes.

By milestone (spec 11 §3.4). A check runs at start from the milestone that builds what it checks; `doctor` itself
arrives with `m7-ops`. At M2 `serve` runs the `Required` checks `platform`, `dirs.perms`, `config`, `db.reachable`,
`db.version`, `db.roles`, `db.encoding`, `db.schema.zaamin`, `db.schema.daromadar` and `auth.rows`, then the
`claude` steps of spec 09 §10 step 10 (binary resolution, `claude auth status`, and the canary when one is due),
which cover `providers.claude.binary`. `egress.bind` arrives with `m5-egress`, and the `Degrades` checks with the
milestones of their subjects: `audit.checkpoint` with `m4-telemetry`, beside spec 08 §8.4's quick check; `db.notify`,
`clock.db_skew` and `disk.free` with `m7-ops`, which builds the health page and `doctor` that report them. None of
the deferred `Degrades` checks guards an invariant: each only reports a degraded feature.

## 9. Configuration reference (`daromadar.toml`)

### 9.1 Paths

Directories come from the one resolver of spec 00 §11.6, `daromadar_types::paths::resolve(os, &env) -> Dirs { config,
data, state, logs }` (in `daromadar-types` because the CLI and the daemon both need it; no `dirs`/`directories`
crates [brief §3]). This spec defines no second resolver. Copied here for operators:

| | macOS | Linux |
|---|---|---|
| config | `~/Library/Application Support/daromadar/` | `$XDG_CONFIG_HOME/daromadar` (default `~/.config/daromadar`) |
| data | same directory as config | `$XDG_DATA_HOME/daromadar` (default `~/.local/share/daromadar`) |
| state | same directory as config | `$XDG_STATE_HOME/daromadar` (default `~/.local/state/daromadar`) |
| logs | `~/Library/Logs/daromadar/` | `<state>/logs` (default `~/.local/state/daromadar/logs`) |

Overrides are spec 00 §11.6's, read only through `EnvSource`, highest precedence first:

| variable | effect |
|---|---|
| `DAROMADAR_CONFIG_DIR`, `DAROMADAR_DATA_DIR`, `DAROMADAR_LOG_DIR` | replace that one directory; the §7 units always export all three |
| `DAROMADAR_HOME` | config, data and state = `$DAROMADAR_HOME`, logs = `$DAROMADAR_HOME/logs` (tests, second profiles) |
| none | the defaults in the table above |

On macOS `state` follows `data` when `DAROMADAR_DATA_DIR` is set; on Linux it stays on its XDG default, with one
exception (spec 00 §11.6): when `DAROMADAR_LOG_DIR` is set and `state` has no source (no `DAROMADAR_HOME`, no absolute
`XDG_STATE_HOME`, no `HOME`), `state` = `data`, so the three variables a §7 unit exports resolve on their own. Without
`DAROMADAR_LOG_DIR` a missing `HOME` stays `PathsError::NoHome`. An override that is not an absolute path is an error
(`PathsError::RelativePath { var }`; `serve` exits 78, the CLI exits 2).
Relative `XDG_*` values are ignored. Relative paths in `daromadar.toml` resolve against `<config>` for `*_file` keys and against
`<data>` for stores and directories (`vault.redb_path`, `memory.redb_dir`, `providers.dir`, `backup.dir`). Provider
profile directories `<data>/providers/<name>/` exist only for the vendor CLI providers (`claude`, `codex`, `agy`):
`Dirs::provider_dir` takes a `ProviderId` and returns none for an `api:<name>` provider, which has no profile
directory (spec 00 §11.6).

### 9.2 Keys and defaults

Parsing: `serde` + `toml` with `#[serde(deny_unknown_fields)]` on every table. One value rule for the whole file,
followed by every spec that defines keys: durations are strings with a unit `ms|s|m|h|d` (`"0"` allowed where noted),
sizes are strings with `B|KiB|MiB|GiB`, both parsed by `daromadar_types::config` (no `humantime`: unmaintained
[research: deps Q6-chrono]); key names carry no unit suffix (no `_ms`, `_s`, `_days`, `_bytes`). The owning spec named
in each table's comment defines its keys' semantics and defaults; where this table and an owning spec disagree, the
owning spec wins and this table is corrected in cross-spec review. Tables marked "excerpt" have further keys in the
owning spec. Sizes use binary units only: `"800KB"` or `"10MB"` is a parse error, so a limit that must be an exact
decimal byte count is written in `B` (`"800000B"`).

A parse or value error names the key path and the line and column (`daemon.max_concurrent_turns at line 4 column
24: …`) and never quotes the offending text: the loader does not show the `toml` crate's source snippet, because the
snippet echoes the value, which may be a secret pasted into the wrong key (`daromadar_types::config::ConfigValueError`
follows the same rule).

Tables defined only in their owning spec and not repeated below (each also `deny_unknown_fields`): `[audit]`
(spec 08 §19); `[api]`, `[console.password_hash]` (spec 09 §11); `[questions]`, `[context]`, `[schedule]`,
`[tribunal]`, `[runtime]` (spec 12 §19); `[dev]` (specs 11 and 16).

Keys refused at load until their milestone (spec 11 §3.4; a value set in the file is a configuration error naming the
milestone, exit 78 for `serve`; the M2 template leaves them out, and the defaults below apply once they are
accepted): `mcp.sse_keep_alive` and `mcp.progress_interval` until M2b (`m2b-mcp`, spec 16 §3.5);
`audit.checkpoint_mirror_dir` with a non-empty value until `m4-telemetry` (spec 08 §19). `routing.toml` has its own
interim errors (spec 05 §11).

```toml
config_version = 1                      # daemon refuses higher values (exit 78)

[daemon]                                # this spec owns the table; max_concurrent_turns semantics are spec 12 §19's
workspace = "default"
shutdown_grace = "30s"                  # wait for in-flight turns on SIGTERM (spec 09 §10); zaamin.shutdown_grace and
                                        # mcp.shutdown_grace must be smaller and start after it; unit stop timeout: §7
health_recheck = "60s"
max_concurrent_turns = 2                # integer >= 1; spec 12 §19 owns semantics (live agent_run turn attempts across runs)
                                        # concurrent runs are bounded by zaamin.max_concurrent_runs (spec 01 §9.1), not here

[zaamin]                                # spec 01 §9.1 owns these keys and defaults; the daemon maps them onto WorkerConfig
max_concurrent_runs = 8                 # runs executing at once in this worker; parked runs hold no slot
claim_batch = 8
lease = "30s"                           # WorkerConfig.lease_ms
renew_every = "10s"                     # <= lease / 2
poll_interval = "1s"                    # applies with either wake backend; not repeated in [wake]
inline_backoff_max = "2s"               # "0" allowed (spec 01 §9.1)
max_reclaims = 20
sweep_batch = 100
retention = "30d"                       # "0" = keep forever (None)
retention_every = "1h"
heartbeat_every = "10s"
shutdown_grace = "10s"                  # < daemon.shutdown_grace; starts after the turns ended
payload_max = "1MiB"                    # WorkerConfig.payload_max_bytes

[console]                               # spec 09 §11 owns these keys (excerpt)
listen = "127.0.0.1:3939"               # must be loopback; anything else is a config error in v1 (resolution A5)
session_idle = "12h"
session_absolute = "7d"
reauth_window = "5m"                    # spec 09 §3.6; spec 14 refers to this key

[mcp]                                   # spec 16 §10 owns these keys and defaults
bind = "127.0.0.1:0"                    # the one bind key (no `port`); host must be loopback; port 0 = chosen at boot
                                        # the path is fixed at /mcp and is not a key (spec 16 §10)
allowed_origins = []                    # exact Origin values accepted when an Origin header is present
max_request_size = "4MiB"
client_timeout = "600s"                 # written into the per-turn client configs (spec 05, spec 16 §4.5)
                                        # max call time = client_timeout - 60s (derived, not a key)
sse_keep_alive = "15s"
progress_interval = "30s"
max_concurrent_calls_per_turn = 8
init_gate_wait = "5s"                   # longest hold of a tools/call before the init gate opened (spec 16 §7.1); 1s..=10s
token_grace = "60s"                     # token expiry = turn start + routing.toml defaults.turn_timeout + token_grace (spec 05 §4.8, spec 16 §4.1)
auth_cache_entries = 256
auth_cache_ttl = "5s"
shutdown_grace = "15s"                  # < daemon.shutdown_grace; starts after the turns ended

[tools]                                 # spec 16 §10 (excerpt)
browser = true
workspace = true
max_result_chars = 45000                # boot fails if > 50000
max_error_chars = 10000

[tools.screenshot]
max_edge_px = 1280
jpeg_quality = 75
max_size = "800KiB"                     # 819,200 bytes; spec 16 owns the value

[tools.http]
default_timeout = "30s"
max_timeout = "120s"
max_response_size = "10MiB"

[tools.workspace_exec]                  # the only bound on a workspace_exec call's timeout (spec 06 has no exec timeout keys)
default_timeout = "120s"
max_timeout = "480s"                    # boot fails unless < mcp.client_timeout - 60s

[approval]                              # spec 07 §13.3 owns these keys
inline_wait = "20s"                     # "0" = off [brief §1]
ttl_interactive = "72h"                 # tool and budget approvals raised by interactive and api runs (owner decision D7)
ttl_unattended = "12h"                  # tool and budget approvals raised by unattended runs: scheduled and followup (spec 07)
                                        # (owner decision D7)
egress_card_ttl = "1h"

[grants]                                # spec 07 §11.5 owns
permanent_ttl = "90d"                   # AlwaysAllowScoped grant expiry; "0" = no expiry

[suggest]                               # spec 07 §15 owns (policy-friction suggestions)
min_approvals = 5
window = "30d"

[policy]                                # spec 07
file = "policy.toml"

[routing]                               # spec 05
file = "routing.toml"

[db]                                    # §5, §7.3; spec 13 §3.4 refers to this table
url = "postgres://daromadar_app@127.0.0.1:5432/daromadar"
password_file = "secrets/pg-app.pass"
owner_url = "postgres://daromadar_owner@127.0.0.1:5432/daromadar"   # db migrate, backup, restore; serve only with "auto"
owner_password_file = "secrets/pg-owner.pass"
migrate_on_start = "check"              # check | auto ; check = serve exits 78 when a schema is behind
sslmode = "disable"                     # disable | require | verify-full ; non-loopback hosts require verify-full
pool_max = 16                           # app pool; one extra dedicated connection for LISTEN (spec 13)
pool_min = 2
connect_timeout = "5s"
startup_wait = "60s"

[wake]                                  # spec 01 §10.8, §11
backend = "pg"                          # pg | valkey ; the poll interval is zaamin.poll_interval

[valkey]                                # used only when wake.backend = "valkey"
url = "redis://127.0.0.1:6379/0"
password_file = "infra/secrets/valkey.pass"

[telemetry]                             # spec 08 owns semantics (excerpt)
enabled = true
otlp_endpoint = "http://127.0.0.1:4318" # http-proto
otlp_token_file = "infra/secrets/otlp-bearer.token"   # sent as `authorization: Bearer …`; required by the collector
service_name = "daromadar"
capture_content = "no_content"          # no_content | event_only (spec 08 ContentCapture); never content in spans by default [brief §10]
sample_ratio = 1.0
export_timeout = "10s"
batch_max_queue = 4096
batch_max_export = 512
batch_delay = "5s"
export_logs = true

[telemetry.clickhouse]                  # spec 08 owns semantics (resolution A5: the ClickHouse table is [telemetry.clickhouse])
ui_url = "http://localhost:8123"        # console "Open ClickStack UI" link only; `localhost`, not 127.0.0.1: spec 09 §3.4,
                                        # doctor clickstack.url
enabled = true
url = "http://127.0.0.1:8123"
writer_user = "daromadar_writer"        # outbox consumer, schema management, otel_* purge
writer_password_file = "infra/secrets/clickhouse-writer.pass"
reader_user = "daromadar_reader"        # stats and console analytics queries
reader_password_file = "infra/secrets/clickhouse-reader.pass"
otel_database = "default"
analytics_database = "daromadar_analytics"
manage_schema = true
analytics_ttl = "400d"

[outbox]                                # spec 08 §15 owns semantics and these defaults; spec 13 §11 refers to them
batch_size = 500
poll_interval = "2s"
lease = "30s"
max_backoff = "5m"
max_attempts = 12                       # then dead
max_pending_rows = 1000000
retain_delivered = "24h"

[vault]                                 # spec 04
store = "pg"                            # pg | redb
redb_path = "vault.redb"                # data-relative, used when store = "redb"
auto_unseal = "none"                    # none | keychain (opt-in [brief §1])
checkpoint_dir = "checkpoints"

[sandbox]                               # spec 06 §15 owns these keys (excerpt; also [sandbox.images], [sandbox.browser])
driver = "oci"                          # oci | seatbelt (macOS dev only, workspace only) | none
runtime_socket = ""                     # empty = discovery (§3.5)
platform = "auto"                       # auto | linux-docker | linux-podman-rootless | mac-colima | byo-docker (spec 06 §3.5)
relay_target = "auto"                   # auto | "ip:port"; byo-docker (incl. auto-detected Docker Desktop / OrbStack)
                                        # requires "ip:port" and an explicit egress.bind (§3.3)
lock_wait = "10s"

[sandbox.workspace]                     # excerpt; no exec timeout keys: the per-call timeout is bounded by [tools.workspace_exec]
memory = "2GiB"
idle_stop_after = "10m"

[egress]                                # spec 06 §15 owns these keys (excerpt); spec 06 uses the same `bind` + `port`
bind = "auto"                           # auto = spec 06 §3.5 per platform (127.0.0.1 or the uplink gateway IP); never 0.0.0.0 or ::
                                        # byo-docker requires an explicit IP (spec 06 §3.5)
port = 3128
allowed_ports = [80, 443]
connect_timeout = "10s"

[egress.http_client]                    # excerpt
max_response_size = "10MiB"

# [memory.*]: spec 15 §14 owns every key; copied here in full (unit strings, spec 02 model ids).
# A key marked "generation" creates a new index generation, "migration" starts a backend migration (spec 15 §8).
[memory]
enabled = true
graph_store = "pg"                      # pg | redb ; decides whether the silsila schema is migrated (§5.2); a change is refused
vector_backend = "hnsw"                 # hnsw | qdrant (migration)
point_log = "pg"                        # pg | redb ; nuqta PointLog under hnsw; decides whether the nuqta schema is migrated (§5.2) (migration)
redb_dir = "stores"                     # data-relative; holds silsila.redb and nuqta.redb when redb is selected

[memory.embedder]
model_id = "BAAI/bge-small-en-v1.5"     # | "minishlab/potion-retrieval-32M" | "minishlab/blink-8M" (spec 02 §20.2) [brief §1] (generation)
threads = 0                             # 0 = embedder default

[memory.vector]                         # spec 02 CollectionSpec
quantization = "f32"                    # f32 | f16 | int8 (generation)
int8_rescore = true                     # int8 only (generation)
int8_oversampling = 2.0                 # int8 only, 1.0..=8.0 (generation)
index = "hnsw"                          # hnsw | exact (generation)
hnsw_m = 16                             # 4..=64 (generation)
hnsw_ef_construction = 200              # m..=2000 (generation)

[memory.recall]
rrf_k = 60
k_lexical = 50
k_vector = 50
k_entity = 20
max_seeds = 20
graph_top_nodes = 30
max_hydrate = 200
max_items = 40
default_budget_tokens = 1500
max_budget_tokens = 8000
max_item_tokens = 300
vector_min_similarity = 0.30
leg_timeout = "2s"
ryw_max_jobs = 32
ryw_max = "2s"

[memory.ppr]                            # empty = spec 03 defaults; optional keys alpha, epsilon, work_cap

[memory.write]
max_writes_per_run = 50
max_quarantined_per_run = 20
max_note_chars = 8000
max_literal_chars = 1000

[memory.quarantine]
expire_after = "30d"

[memory.index]
worker_batch = 32
lease = "60s"
max_attempts = 8
backoff_base = "1s"
backoff_max = "10m"
poll_interval = "1s"
reconcile_interval = "10m"
embed_cache_entries = 4096

[qdrant]                                # used only when memory.vector_backend = "qdrant"
url = "http://127.0.0.1:6334"
api_key_file = "infra/secrets/qdrant.key"

[providers]                             # spec 05; per-provider settings (incl. on_version_change) are in routing.toml
dir = "providers"                       # data-relative
version_check_interval = "15m"          # how often the binaries' (path, size, mtime) are re-checked (spec 05 §4.3; §11.3 here)
                                        # quota_probe, resume and other per-provider keys are routing.toml's (spec 05)

[log]                                   # §12
level = "info"                          # overridden by DAROMADAR_LOG (EnvFilter syntax)
format = "json"                         # json | text
dir = ""                                # empty = platform logs dir (§9.1)
max_file_size = "50MiB"
max_files = 10
stderr = "auto"                         # auto = on under systemd/launchd stdout capture, off on a TTY

[retention]                             # GC rules: run_scratch, artifacts here; the rest spec 13 §11
run_scratch = "7d"                      # <data>/run/<run>/<turn_no>-<attempt>-<turn_id>/ (attempt = 0 for auxiliary calls,
                                        # spec 05 §4.1) removed after the run ends + this, including
                                        # the kept stream.jsonl / stderr.log (spec 05 §4.1: no providers.raw_stream_retention key)
artifacts = "90d"                       # spec 16 artifacts
index_jobs = "7d"
sessions = "30d"
notifications = "90d"
budget_reservations = "90d"             # closed daromadar.budget_reservations rows (spec 13 §11)
runs = "0"                              # "0" = keep terminal runs forever
# telemetry_outbox retention is outbox.retain_delivered (spec 08), not a [retention] key

[backup]                                # §10
dir = ""                                # empty = <data>/backups
keep = 7
pre_migration = true                    # dump before a migration pass applies anything (needs pg_dump on PATH)
age_recipient = ""                      # age X25519 recipient (age1…); empty = `backup create` refuses unless --unencrypted (§10.2)
```

## 10. Backup and restore

### 10.1 What exists and where it goes

| item | location | in `daromadar backup` | keep offline separately | notes |
|---|---|---|---|---|
| PostgreSQL (all five schemas) | database `daromadar` | yes: `pg.dump` | — | contains the vault ciphertext AND the key slots; the passphrase-wrapped master key is protected only by the passphrase + Argon2id against offline guessing |
| vault + audit checkpoints | `<data>/checkpoints/` | yes (copy) | YES: copy the newest files elsewhere after each backup | rollback of the DB is detectable only up to the last checkpoint kept outside it [brief §9, §10] |
| authentication MAC key K_auth | `<data>/auth-mac.key` | yes in an encrypted backup (`auth-mac.key.age`); in an `--unencrypted` backup only with `--include-secrets` | — | without it every `api_tokens`, `console_sessions` and `console_credentials` row of the restored database fails its MAC (doctor `auth.rows`), and the owner runs `daromadar init --reset-password --rotate-token` (§10.3) |
| vault passphrase | the owner's memory / password manager | NO | YES | never stored next to the backup |
| `age` identity (vault age slot and/or `backup.age_recipient`) | owner's choice | NO | YES | without it an encrypted backup cannot be restored |
| config | `daromadar.toml`, `policy.toml`, `routing.toml`, `skills/` | yes: `config/` | — | |
| DB / service passwords | `<config>/secrets/`, `<config>/infra/secrets/` | only with `--include-secrets` | — | regenerable (`daromadar db rotate-passwords`) |
| redb stores (if configured) | `<data>/stores/`, `vault.redb` | yes, daemon must be stopped | — | copying a live redb file is not supported |
| artifacts | `<data>/artifacts/` | with `--include-artifacts` | — | may hold untrusted content and secret-bearing browser traces (spec 06) |
| provider profiles | `<data>/providers/` | NO | — | hold vendor credentials; re-login instead. Codex warns that "only one machine or serialized job stream will use a given `auth.json` copy" [research: codex Q8b] |
| models, run scratch | `<data>/models/`, `<data>/run/` | NO | — | re-downloadable / disposable |
| ClickHouse | volumes | NO | — | derived analytics; PostgreSQL is the system of record [brief §1] |

### 10.2 `daromadar backup`

```
daromadar backup create [--out <dir>] [--include-secrets] [--include-artifacts] [--unencrypted]
daromadar backup verify <dir> [--age-identity <file>]
daromadar backup list | prune
```

Encryption (resolution B10). The dump holds the vault ciphertext, the key slots, transcripts, the call ledger and audit
payloads, so `create` encrypts by default:
- `backup.age_recipient` set (an age X25519 recipient `age1…`; plugin recipients are rejected at config load): every
  stored file except `manifest.json` is written as `<name>.age`, encrypted to that recipient as it is produced.
  `pg_dump` writes to stdout and the stream goes straight into the encryptor, so no plaintext dump touches the disk.
  The encryption is spec 04's `age` helper in tijori-core (feature `age`, enabled through `daromadar-daemon/age`, which
  `daromadar-cli` turns on by default; spec 00 rows 31–32). A binary built without that feature refuses an encrypted
  `create` with exit 2.
- `backup.age_recipient` empty: `create` refuses with exit 2 and prints why (the dump carries the passphrase-wrapped
  master key and every transcript), unless `--unencrypted` is given; then it writes plaintext files and prints the same
  warning.
- The identity that decrypts the backup is kept offline (§10.1). If the vault also has an `age` slot for the same
  recipient (`init --age-recipient` sets both, §6), whoever holds the identity holds both; that is the intended
  recovery path.

`create` writes `<dir>/daromadar-backup-<UTC yyyymmddThhmmssZ>/` (0700, files 0600):
- `pg.dump[.age]` = `pg_dump --format=custom --no-password --schema=zaamin --schema=nuqta --schema=silsila
  --schema=tijori --schema=daromadar --dbname=<owner url>` (password via `PGPASSFILE` pointing at a temporary 0600
  file, never argv); online and consistent (pg_dump uses one snapshot).
- `checkpoints/`, `config/`, `auth-mac.key` (always when encrypted; with `--unencrypted` only under
  `--include-secrets`, because a plaintext copy would let whoever reads the backup and can write the database mint
  tokens), optional `secrets/`, `artifacts/`, `stores/` (each file `.age` when encrypted).
- `manifest.json`, always plaintext; it holds no secret (versions, counters, hashes, the public recipient):

```json
{ "format": 1, "created_at_ms": 0, "daromadar_version": "x.y.z", "pg_server_version_num": 180007,
  "schemas": { "zaamin": 0, "nuqta": 0, "silsila": 0, "tijori": 0, "daromadar": 0 },
  "vault_checkpoint_counter": 0, "audit_checkpoints": [{ "chain_id": "uuid", "seq": 0 }],
  "encryption": { "scheme": "age-x25519", "recipient": "age1…" },
  "files": [{ "path": "pg.dump.age", "sha256": "hex", "bytes": 0, "plain_sha256": "hex" }] }
```

`encryption` is `null` and `plain_sha256` absent for an `--unencrypted` backup; `sha256` and `bytes` always describe
the stored file. `verify` recomputes every stored-file hash. With `--age-identity` (an X25519 identity file, mode
0600) it also decrypts each file as a stream, checks `plain_sha256`, and runs `pg_restore --list` on the decrypted
dump read from stdin (**Probe:** `pg_restore --list` on a non-seekable custom-format stream). An encrypted backup
verified without an identity reports "ciphertext verified, contents not checked" and exits 0; a mismatch exits 9.
`backup.keep` most recent backups are retained by `prune`. Scheduling is left to the user (a launchd agent or systemd
timer running `daromadar backup create && daromadar backup prune`).

The pre-migration dump of §5.2 follows the same rule: encrypted to `backup.age_recipient` when set; when it is empty,
the dump is skipped with a warning that names the key and `daromadar backup create --unencrypted`.

### 10.3 `daromadar restore`

```
daromadar restore <backup-dir> --db-admin-url <url> [--age-identity <file>] [--yes]
                  [--keep-current-checkpoints | --use-backup-checkpoints]
```

Restore stages everything, checks it, and only then switches. Nothing live (database `daromadar`, config, secrets,
stores, artifacts, checkpoints, `auth-mac.key`) is changed before step 7; any failure before step 7 drops the staging
database, deletes the staging directory and leaves the installation as it was ("cleanup" below).

1. Preflight. Refuse while the daemon runs (exit 6). Run `backup verify` (with `--age-identity` when given; exit 9 on
   failure). An encrypted backup (`manifest.encryption` not `null`) without `--age-identity` → exit 2.
   `--db-admin-url` is always required (the owner role has no `CREATEDB`, §5.3); without it → exit 2, naming the flag.
   Compatibility check from `manifest.schemas`: any schema version greater than the binary's embedded latest →
   `SchemaTooNew`, exit 78, nothing changed. An unknown `manifest.format` → exit 9.
2. Staging database. First drop any leftover `daromadar_restore_*` database from an interrupted restore (it was never
   live; confirmation prompt). Then, over the admin connection, create the roles if missing and database
   `daromadar_restore_<UTC ts>` OWNER `daromadar_owner`, applying spec 13 §4.2's per-database statements (`REVOKE ALL
   ON DATABASE … FROM PUBLIC`, `GRANT CONNECT … TO daromadar_app`, `REVOKE CREATE ON SCHEMA public FROM PUBLIC`, the
   `ALTER ROLE daromadar_app IN DATABASE … SET` lines) to that name.
3. `pg_restore --no-owner --role=daromadar_owner --exit-on-error --single-transaction` into the staging database (the
   owner URL with that database name), reading `pg.dump` from the file, or the decrypted stream of `pg.dump.age` from
   stdin (**Probe:** `--single-transaction` restore of a custom-format dump from stdin). Any error, including an
   `age_decrypt_with` error, which aborts `pg_restore` (spec 04 §17.2) → cleanup, exit 1. ACLs in the dump are
   restored too (role names are fixed), but nothing relies on them.
4. Run the §5.2 pass against the staging database (pre-migration dump skipped): it migrates a backup older than the
   binary and always re-applies the grants of spec 13 §3.4 step 6, so the app role ends with exactly spec 13's grants
   (§4.3 generic engine rule plus `grants.sql`), whatever the dump held. Then check the result: `migrate::plan` =
   `UpToDate`; doctor `db.roles`, `db.encoding` and `db.schema.<s>` evaluated against the staging database; applied
   versions ≥ `manifest.schemas`. `SchemaTooNew` → exit 78; any other failure → exit 1; cleanup either way.
5. Stage files. Decrypt or copy `config/`, `auth-mac.key` and `secrets/`, `stores/`, `artifacts/` when present, plus
   the backup's `checkpoints/` under `--use-backup-checkpoints`, into `<data>/restore-staging-<ts>/` (0700, files
   0600). Check every file against `plain_sha256` (`sha256` when unencrypted); a failure → cleanup, exit 9.
6. Confirmation prompt (skipped with `--yes`). It names the database and the paths that will be kept as the previous
   installation. Refuse with exit 6 if `pg_stat_activity` shows any session on database `daromadar` other than the
   admin connection.
7. Switch. First, in one admin transaction: `ALTER DATABASE daromadar RENAME TO daromadar_pre_restore_<ts>` (skipped
   when absent), then `ALTER DATABASE daromadar_restore_<ts> RENAME TO daromadar`. Database ACLs and `ALTER ROLE … IN
   DATABASE` settings follow the renamed database. Then, for each staged path, rename the live path to
   `<path>.pre-restore-<ts>` and the staged one into place, recording each move in `<data>/restore-<ts>.journal`
   (`fsync` before each rename). A failure in the file swap reverses the recorded moves and the database renames,
   then exits 1. An interrupted swap is reported by doctor (`db.restore_leftover`) and completed or reversed by the
   next `restore`.
8. Checkpoints, applied to the checkpoint set now in place: default `--keep-current-checkpoints` kept the newer files
   already in `<data>/checkpoints/`. Restoring an older database against newer checkpoints is then reported as a
   suspected rollback (doctor `vault.checkpoint`, `audit.checkpoint`). The vault stays quarantined until the owner
   accepts the restore with `daromadar vault unseal --accept-rollback`, which needs a passphrase or age slot, never the
   keychain slot, and re-baselines the vault counter (spec 04 §9.6). On the audit side, `daromadar audit verify`
   reports `CHECKPOINT_EXTERNAL_AHEAD` against the ClickHouse copy or the mirror, which spec 08 §8.2 defines as the
   intended rollback signal; the owner then runs `daromadar audit acknowledge --restore --all` after
   `vault unseal --accept-rollback` (it needs an unsealed vault; spec 08 §8.6, spec 09 §9.3.7).
   `--use-backup-checkpoints` (fresh machine) installed the backup's copies instead. Then run `daromadar doctor`.
   Authentication rows: when the backup carried no `auth-mac.key` (an `--unencrypted` backup without
   `--include-secrets`) and the host's K_auth differs from the one the restored rows were MAC'd under, doctor
   `auth.rows` fails for every row; restore detects this and tells the owner to run `daromadar init --reset-password
   --rotate-token` (new console credential and local token MAC'd under the host's key; all sessions revoked). Then
   providers: log in again (`daromadar providers login <name>`).
9. Print the retained `daromadar_pre_restore_<ts>` database, the `*.pre-restore-<ts>` paths and the `DROP DATABASE`
   statement that removes the database once the owner is satisfied. They hold an older vault ciphertext and key
   slots.

## 11. Upgrades

### 11.1 daromadar binary

Default (`db.migrate_on_start = "check"`): `daromadar service stop` → replace the binary → `daromadar db migrate`
(pre-migration dump when `backup.pre_migration` and `pg_dump` is on PATH, then the §5.2 pass) →
`daromadar service start`. If the owner starts the new binary before migrating, `serve` exits 78 with
"run `daromadar db migrate`" (§7.3), and systemd does not restart it.

With `"auto"`, `service start` alone is enough: `serve` runs the same §5.2 pass, pre-migration dump included, before
it reports ready. `"auto"` makes `serve` load the owner credentials, so it is opt-in.

In both modes:
- ahead (database newer than the binary): exit 78 (`SchemaTooNew`); downgrades are done by restoring a backup.
  Migrations are forward-only (no down migrations).
- Workflow code: a release keeps every `(name, version)` workflow registered that may still have live runs; a run
  whose version is missing parks as `VersionMissing` instead of replaying with the wrong code [brief §6.3]; doctor
  `runs.parked` lists them. Release notes must state any workflow version that was dropped.
- `config_version` bumps ship with `daromadar config upgrade [--dry-run]` (rewrites `daromadar.toml` to the new
  version, keeps `daromadar.toml.bak`, prints the diff; `--dry-run` prints the diff only).

### 11.2 Infrastructure

- PostgreSQL major upgrade: the user's tool (`pg_upgrade`, or `daromadar backup create` → new server →
  `daromadar restore`). daromadar only enforces ≥ 16.
- Compose images: bump pins in `deploy/compose.yaml` (`cargo xtask images pin`, which updates the CI workflows' service
  images with the same digests, §4), ship a new binary, then
  `daromadar infra render --update` (rewrites compose and config templates, never secrets) and `docker compose pull &&
  docker compose up -d`. ClickHouse `otel_*` tables are created by the collector exporter; daromadar's typed tables
  are migrated by spec 08's code.
- Sandbox images (spec 06 §13) are built locally and pinned by tag and image id in `[sandbox.images]` (§3.6); after
  an upgrade that changes `containers/`, rebuild with `cargo xtask images build` and update the ids; doctor
  `container.images` reports missing or different ones.

### 11.3 Vendor CLI version changes

Spec 05 §4.3 and §4.10 own the semantics; this section is the operator's view. The daemon resolves each provider
binary at startup and re-checks its `(path, size, mtime)` every `providers.version_check_interval`; on a change it
recomputes the SHA-256 and reads `claude --version`, `codex --version`, `agy --version` (observed on the dev machine:
`2.1.332 (Claude Code)`, `codex-cli 0.172.0`, `1.5.18`). When the version or SHA-256 differs from
`provider_profiles.certified_version` / `certified_binary_sha256` (spec 13 columns):
1. the provider moves to `uncertified` (spec 05 `ProviderState::Uncertified`) and the router stops routing to it;
   audit `provider.version_changed`;
2. with `on_version_change = "self_test"` (routing.toml, per provider, the default) the daemon runs
   `self_test(Canary)`; on pass the new version and SHA-256 become certified (audit `provider.version_certified`,
   notification `provider_certified`); on fail, or with `"disable"`, it stays `uncertified` and the owner is notified
   (`provider_degraded`, or `provider_lockdown_failed` for a violation) to run `daromadar providers self-test <name>` after checking the release.

Auto-update: agy's spawn environment sets `AGY_CLI_DISABLE_AUTO_UPDATE=true` [brief §7; research: agy
recommendations]; equivalent switches for Claude and Codex are **Probe** items. Version changes are detected either
way.

## 12. Logs

| source | macOS | Linux | rotation |
|---|---|---|---|
| daemon structured log (JSON lines, `tracing`) | `~/Library/Logs/daromadar/daromadar.log` | `<state>/logs/daromadar.log` (default `~/.local/state/daromadar/logs/daromadar.log`) | own size-based writer: at `log.max_file_size` rename to `.1` … keep `log.max_files` |
| daemon stderr | `launchd.err.log` / `launchd.out.log` (pre-logger output and panics) | journald | the daemon renames `launchd.*.log` to `.1` at start if > 10 MiB; journald rotates itself |
| per-turn provider stderr (scrubbed by the vault scrubber before writing, spec 05) | `<data>/run/<run>/<turn_no>-<attempt>-<turn_id>/stderr.log` (`attempt = 0` for auxiliary calls, spec 05 §4.1) | same | removed with the turn dir after `retention.run_scratch` |
| CLI | stderr only | stderr only | — |
| compose services | `docker compose logs <svc>` | same | json-file `max-size 10m`, `max-file 3` (§4) |
| vendor CLIs' own logs | inside `<data>/providers/<name>/` where the profile isolation puts them (spec 05) | same | vendor-managed |

Rules: log records never contain secret values, passwords, tokens, prompt text or tool output [brief §3]; they carry
`trace_id`/`span_id`, `run_id`, `turn_id`, `call_id` where known. The own rotating writer lives in the daemon's
`system` module (no `tracing-appender`: it rotates by time, not size). `DAROMADAR_LOG` overrides `log.level`.

## 13. Uninstall

```
daromadar uninstall [--keep-data] [--purge] [--db-admin-url <url>]
```

Order (each step reported; `--keep-data` stops after step 3):
1. `daromadar service stop`; remove the plist / unit (`launchctl bootout`, `systemctl --user disable --now`).
2. Remove the containers, networks and volumes daromadar created, selected by the label
   `daromadar.owner=<install_id>` (install id in `<data>/install-id`, spec 06 §12.5); unlabelled resources are never
   touched. `--keep-data` keeps project and browser-profile volumes.
3. Remove the binary path from the printed instructions (the CLI does not delete itself).
4. `--purge`: log out each provider profile through its vendor command (**Probe:** `claude auth logout`; `codex
   logout`) so tokens are revoked server-side where the vendor supports it; then delete `<data>/providers/`. Remove the
   Keychain items the vendor CLIs created for those profiles and daromadar's own `keychain` vault-slot item.
5. `--purge` with `--db-admin-url`: `DROP DATABASE daromadar;`, `DROP DATABASE` for every `daromadar_pre_restore_*`
   and `daromadar_restore_*` database (§10.3), then `DROP ROLE daromadar_app; DROP ROLE daromadar_owner;`. Without it,
   print that SQL.
6. `--purge`: `docker compose -f <config>/infra/compose.yaml down -v` if the infra was rendered by daromadar.
7. `--purge`: delete config, data and log directories, last `<data>/checkpoints/` (after a confirmation prompt that
   names it: deleting checkpoints removes rollback detection for any surviving backup).

## 14. Licences of services and images

The licence allowlist and `cargo deny` gate apply to the Rust dependency graph [brief §11]. For the service stack the
rule is: no BUSL-1.1, SSPL or AGPL service in the default or optional stack. Container images contain GPL/LGPL
userland (Debian, Ubuntu or Alpine base packages); those are separate programs run in containers, not linked into
daromadar, and are acceptable. QEMU (GPL-2.0-only per its Homebrew metadata) is not needed with Colima's `vz` VM type
(**Probe**).

| component | licence | role |
|---|---|---|
| PostgreSQL | PostgreSQL License (**Probe**) | required |
| ClickHouse server | Apache-2.0 [research: clickstack C5] | optional |
| ClickStack UI embedded in ClickHouse | MIT [research: clickstack C5] | optional |
| otelcol-contrib | Apache-2.0 components [research: clickstack C5] | optional |
| Valkey | BSD-3-Clause; the "BSL-1.0" in its Homebrew metadata is the Boost licence [research: clickstack Q6a] | optional |
| Qdrant server | **Probe** (client crate is Apache-2.0 [research: deps table]) | optional |
| Colima / Lima | MIT / Apache-2.0 [research: sandbox Q7a, Q7c] | runtime |
| Podman | Apache-2.0 [research: sandbox table] | runtime (Linux) |
| Docker Engine / CLI | Apache-2.0 (**Probe**) | runtime |
| Playwright / `@playwright/mcp` images | Apache-2.0 [research: sandbox Q3d, Q9a] | sandbox (spec 06) |
| Docker Desktop, OrbStack | proprietary / closed source [research: sandbox Q7d] | bring-your-own only |
| MongoDB (in clickstack-local, clickstack-all-in-one, clickstack app compose) | SSPL [research: clickstack C1, C2] | EXCLUDED |
| Redis ≥ 8 | RSALv2 / SSPLv1 / AGPLv3 [research: clickstack Q6a] | EXCLUDED |

## Tests

Fast tier (`daromadar-daemon`, `daromadar-cli`, `xtask`; no network, no database, no containers):
- directory resolution is tested in `daromadar-types` (spec 00 §11.6); here: unit rendering and relative-path
  resolution use the resolved `Dirs`; both units export `DAROMADAR_CONFIG_DIR`, `DAROMADAR_DATA_DIR` and
  `DAROMADAR_LOG_DIR` with the install-time `Dirs` (also when the installing shell set only `DAROMADAR_HOME` or only
  `XDG_*`), and `DAROMADAR_HOME` only when it was set; a path with a space or `%` is escaped in the plist and quoted in
  the systemd unit; `resolve` over the rendered unit's environment alone yields the install-time config, data and log
  dirs.
- config: every default in §9.2 round-trips; unknown key rejected; `config_version = 2` rejected; duration and size
  parser (valid units, `"0"`, overflow, negative, missing unit, decimal `"800KB"` rejected, `"800000B"` accepted,
  `"800KiB"` = 819,200 bytes); a key with a unit suffix (`inline_wait_ms`, `mcp.client_timeout_ms`,
  `memory.recall.leg_timeout_ms`) rejected as unknown; the removed names `console.bind`, `mcp.port`, `mcp.path`,
  `telemetry.clickstack_url`, a top-level `[clickhouse]` table, `retention.budget`, `wake.poll_interval`,
  `daemon.max_concurrent_runs` and `sandbox.workspace.exec_max_timeout` rejected as unknown;
  `daemon.max_concurrent_turns` is accepted, defaults to 2, and `0` is rejected (exit 78);
  `tools.screenshot.max_size` defaults to 819,200 bytes; non-loopback `console.listen` and `mcp.bind` rejected;
  `mcp.init_gate_wait` defaults to `5s` and is rejected outside 1 s to 10 s (spec 16 §10);
  `telemetry.clickhouse.ui_url` defaults to `http://localhost:8123`; `capture_content` accepts only
  `no_content|event_only`; `db.migrate_on_start` defaults to `check`; `backup.age_recipient` accepts empty or an
  `age1…` X25519 recipient and rejects anything else; `[grants] permanent_ttl` (`"0"` accepted) and `[suggest]
  min_approvals`, `window` load with spec 07's defaults; `sandbox.platform = "byo-docker"` with `relay_target` or
  `egress.bind` left `"auto"` is rejected (spec 06 §15); relative path resolution for `*_file` keys.
- `[zaamin]` → `WorkerConfig`: every default maps to spec 01's struct defaults (durations to ms, `payload_max` to
  bytes); `retention = "0"` → `None`; `renew_every = "20s"` with `lease = "30s"` → exit 78; `zaamin.shutdown_grace`
  ≥ `daemon.shutdown_grace` → exit 78; `mcp.shutdown_grace` ≥ `daemon.shutdown_grace` → exit 78 (spec 16 §10); a
  duration that overflows `u64` ms → exit 78.
- `[memory.embedder] model_id` default equals spec 02 §20.2's default model id (`BAAI/bge-small-en-v1.5`),
  and every listed option is a model id in spec 02's manifest (fixture shared with spec 02).
- `discover_socket`: each precedence level with a fake `FsProbe`; `tcp://` DOCKER_HOST rejected; none found.
- `render_launchd_plist` and `render_systemd_user_unit`: golden files (`insta`); `path_env` de-duplication; core
  limit 0 in both (`Core` in both plist limit dictionaries, `LimitCORE=0`); stop timeout = §7's sum (60 s default,
  90 s for a 60 s turn wait, 65 s for `mcp.shutdown_grace = "20s"`).
- bootstrap renderer: golden output of the executed statements (literal quoting: quote and backslash cases) and of
  the `bootstrap-sql` psql script (no password in it; the two `\set` lines read the password files); statement set equals spec
  13 §4.2 (fixture shared with spec 13's tests).
- `migrate::plan`: up to date, behind (ordered schemas, skipped absent PG engines per `memory.point_log`,
  `memory.graph_store`, `vault.store`), ahead → `SchemaTooNew`. Until `m4-memory` and `m4-vault-wiring` (§5.2):
  `stores_config_m2_lists_zaamin_and_daromadar_only` builds the daemon's `StoresConfig` from a `daromadar.toml`
  without the three keys, with all three set to `pg` and with all three set to `redb`, and each time `status` (fake
  `_migrations` reads) and `plan` name only `zaamin` and `daromadar`, and `run_pass` with fake migrators calls rows
  1, 5, 6 (`zaamin` only) and 7.
- `run_pass` with fake migrators and a recording connection: order of §5.2 step 3 (migrations 1–5, then the generic
  engine rule for `zaamin` and each migrated engine schema, then `apply_grants`); no engine-specific grant routine is
  called (resolution A14); grant routines run when nothing is pending; outer lock taken before any per-schema call and released
  on error; lock not acquired within 60 s → `LockTimeout`; pre-migration dump only when something is pending on a
  non-empty database, and skipped with a warning when `backup.age_recipient` is empty.
- lifecycle table §7.3: each condition maps to the stated exit code (fake checks), including a 0644 `local-api.token`
  → 78, a missing or 0644 `auth-mac.key` → 78, in a dev build a missing, 0644 or 16-byte `<data>/dev/control-mac.key`
  and a 0755 `<data>/dev/` → 78, a fake `auth.rows` failure → 78, pending migrations with `"check"` → 78, a failing
  fake `setrlimit` → 78, and under `"auto"` a failing fake migrator or missing `pg-owner.pass` → 78 and a fake
  `LockTimeout` → 75 (spec 09 §9.2).
- shutdown order with recording fakes: stop accepting → wait for turns (bounded by `daemon.shutdown_grace`; MCP
  serving and the zaamin worker running meanwhile, no new attempt, `exec:{id}` claim or auxiliary call) → gates closed →
  subprocess SIGTERM/SIGKILL → MCP server and zaamin stopped, leases released → final checkpoints → outbox flush →
`TelemetryGuard::shutdown`.
- doctor: status aggregation → exit code 0 / 14 / 9; `--only` and `--skip` filters; `--fix` changes only modes and
  the grant pass; thresholds of `db.version`, `clock.db_skew`, `disk.free`, `outbox.lag`; `clickstack.url` warns for
  `http://127.0.0.1:8123` and passes for the default; `audit.mirror` warns when unset and when the mirror's `st_dev`
  equals `<data>`'s (fake fs), fails when it is set but missing; `service.unit` warns on a fixture plist without
  `Core` in `HardResourceLimits` and a systemd unit without `LimitCORE=0`; `audit.integrity` fails on an open fake head mismatch and
  passes after a resolving event; `providers.<id>.reserve` warns for `allow_unattended = true` with
  `reserve_utilization = 0.8` on codex with `quota_probe = "none"`, passes for the same on codex with
  `quota_probe = "app_server"`, and warns for agy whose latest `/usage` observation is older than `usage_poll_max_age`; `providers.agy.global_config` warns on a fixture with one server and passes on
  `{}`; `container.relay` fails a bring-your-own runtime when any of (a)–(c) fails; `auth.rows` passes on rows MAC'd
  under the fake K_auth and fails on an `api_tokens` row inserted without a valid MAC, on a `console_credentials` row
  whose hash was edited, and on every row after K_auth is replaced (revoked or expired rows are ignored);
  `db.restore_leftover` warns on a fake `daromadar_pre_restore_*` database, a `*.pre-restore-*` path and an unfinished
  journal, and passes when none exists; `vault.state` warns when the sealed policy hold is set; `StartupRole` handling (Required
  fail → exit, Degrades → feature disabled); summaries contain no configured secret (scrubber assertion with planted
  values).
- init step engine with in-memory stores (each case from the milestone of its step, §6; at M2
  `--checkpoint-mirror-dir` exits 2 naming `m4-telemetry`, and step 11 is spec 05 §14.5's interim step,
  whose cases spec 05 lists): idempotent re-run skips completed steps; failure at step N leaves steps < N
  intact and exits with the code in §6 (11 for compose not answering and for a missing admin URL, 12 for PostgreSQL
  15, 78 for `SchemaTooNew`); passphrase equal to console password rejected; minimum lengths; `--age-recipient` sets
  `backup.age_recipient`; `--checkpoint-mirror-dir` sets `audit.checkpoint_mirror_dir`; step 6 creates
  `<data>/auth-mac.key` (32 bytes from the fake `Entropy`, 0600, via temp file + rename) before the credential row is
  written, keeps an existing key on re-run, and the credential and `local_cli` token rows verify under it; with
  `dev-tools` it also creates `<data>/dev/` (0700) and `<data>/dev/control-mac.key` (32 bytes, 0600, via temp file +
  rename) and keeps an existing key on re-run, and without `dev-tools` it creates no `<data>/dev/`; init
  writes no `policy_versions` row; step 11 creates the spec 05 §4.1 profile root and vendor directory (0700) and writes
  no file inside them; the Codex login and status commands carry `-c cli_auth_credentials_store="file"` and
  `CODEX_HOME=<data>/providers/codex/home` (fake spawner).
- backup manifest: build, hash verification, tamper detection; restore refuses while a fake daemon is running;
  `auth-mac.key` is in every encrypted backup and in an `--unencrypted` one only with `--include-secrets`.
- restore step engine over fake PG and a recording fs: no drop, rename or overwrite of a live object (database
  `daromadar`, config, secrets, stores, artifacts, checkpoints, `auth-mac.key`) happens before every check of steps
  1–6 passes; missing `--db-admin-url` → exit 2 naming the flag; `manifest.schemas` above the embedded latest → 78
  before any database is created; unknown `manifest.format` → 9; a failure at each of steps 2–6 drops the staging
  database and directory; a leftover `daromadar_restore_*` database is dropped before a new one is created; a session
  on `daromadar` other than the admin connection → exit 6; a fault in the file swap reverses the journal's moves and
  the database renames; a backup without `auth-mac.key` restored onto a host with a different key prints the
  `daromadar init --reset-password --rotate-token` instruction.
- backup encryption (test identity, in-memory streams): `create` without `backup.age_recipient` and without
  `--unencrypted` → exit 2 and nothing written; with a recipient every stored file except `manifest.json` is `.age`,
  no plaintext file is created (recording fs), and `plain_sha256` matches the decrypted bytes; `verify` without
  identity checks ciphertext only, with identity also plaintext (a flipped plaintext byte → exit 9); `restore` of an
  encrypted backup without `--age-identity` → exit 2; a plugin recipient is rejected at config load.
- provider binary change (fake spawner) → `uncertified` → canary pass → `certified_version` / `certified_binary_sha256`
  updated; fail or `on_version_change = "disable"` → stays `uncertified` + notification.
- log writer: rotation at size, keeps `max_files`, never exceeds the limit by more than one record.
- `cargo xtask lint-deploy`: fixtures with `0.0.0.0` port, `:latest`, missing digest (release mode), literal password,
  `PINNED_AT_STEP_P` (release mode), and an `otel-collector` or `valkey` service without a numeric `user:` each fail;
  the shipped `deploy/compose.yaml` passes in dev mode.
- `infra render` (temp dir, fake uid/gid source): the `user:` lines of `otel-collector` and `valkey` carry the uid and
  gid of the created `secrets/` directory as literal numbers (no `${UID}`); `users.d`, `config.d` and `otelcol/*.yaml`
  are 0644, `valkey.conf` and every secret file 0600.

Slow tier:
- init end-to-end with real Argon2id parameters against in-memory stores.

Integration tier (env-gated; `DAROMADAR_IT_REQUIRED=1` turns missing services into failures):
- `DAROMADAR_IT_PG_ADMIN_URL` (PostgreSQL 16 and 18): bootstrap; after the §5.2 pass the app role cannot
  `CREATE TABLE` in any schema, cannot write any `_migrations`, has an empty `search_path`, can DML engine tables,
  can `INSERT` but not `UPDATE`/`DELETE` `daromadar.audit_events`, can LISTEN/NOTIFY; doctor `db.roles` passes;
  re-running bootstrap and the pass is a no-op; a table created by the owner outside the grant routines is not
  readable by the app role (no default privileges); concurrent `db migrate` from two processes serializes on the outer
  lock and neither deadlocks on the per-schema locks.
- backup → restore round trip into a fresh database, once encrypted to a test recipient and once `--unencrypted`:
  row counts and schema versions equal; after restore the app role's privileges equal those after a fresh pass (no
  `DELETE` on audit tables); after the encrypted round trip doctor `auth.rows` passes (the backup's `auth-mac.key` was
  restored); restoring an older dump with newer checkpoints → `vault.checkpoint` fail, a plain
  unseal is refused, and `vault unseal --accept-rollback` with the passphrase re-baselines the vault; `audit verify`
  then exits 9 (`CHECKPOINT_EXTERNAL_AHEAD`) until `audit acknowledge --restore --all`, after which it exits 0.
- restore against a populated destination: (a) a backup whose manifest and `_migrations` are at N+1 → exit 78, live
  row counts, files and checkpoints byte-identical, no staging database left; (b) a dump containing a failing
  statement → exit 1, and a truncated `pg.dump.age` → exit 1 (or 9 when `backup verify` catches it first), live
  database and files unchanged, staging dropped; (c) a fault injected during the file swap → database renames and
  files reverted; (d) success → the previous database is retained as `daromadar_pre_restore_<ts>` and doctor
  `db.restore_leftover` warns.
- auth rows (`DAROMADAR_IT_PG_ADMIN_URL`): an `api_tokens` row inserted by SQL with a token hash the attacker chose and
  no valid `auth_mac` is rejected by the local API (401) and makes doctor `auth.rows` fail.
- upgrade: database at N-1 with `"check"` → `serve` exits 78, `db migrate` migrates to N with a pre-migration dump,
  `serve` then starts; with `"auto"` `serve` migrates itself; database at N+1 → exit 78.
- `DAROMADAR_IT_COMPOSE=1` (run on Linux Docker Engine, with `--profile valkey`): `infra render` + `docker compose
  --profile valkey up -d` → all healthchecks pass, including the collector's and valkey's with the rendered 0600
  secret files and `valkey.conf`; every published port is
  bound to 127.0.0.1 only; unauthenticated access fails for PostgreSQL, ClickHouse (`default` user gone), OTLP (401),
  Valkey and Qdrant; `daromadar_reader` cannot `INSERT`; `daromadar_writer` can `ALTER TABLE default.otel_logs DELETE
  WHERE …` and `ALTER TABLE daromadar_analytics.llm_turns MODIFY TTL …`; `daromadar_writer` gets a privilege error for
  `TRUNCATE TABLE daromadar_analytics.audit_checkpoints`, `ALTER TABLE daromadar_analytics.audit_checkpoints DELETE
  WHERE 1`, `DROP TABLE daromadar_analytics.audit_checkpoints`, `ALTER TABLE daromadar_analytics.audit_checkpoints
  MODIFY TTL toDateTime(created_at) + INTERVAL 0 SECOND` and `CREATE OR REPLACE TABLE
  daromadar_analytics.audit_checkpoints …`, and the row count is unchanged afterwards; doctor `clickhouse.grants` passes
  on the rendered users file and fails on a fixture users file that grants the writer `TRUNCATE`, and on one that grants
  `ALTER MODIFY TTL ON daromadar_analytics.*`; spans sent by `daromadar-otel` with `telemetry.otlp_token_file` arrive in `default.otel_traces`;
  `daromadar doctor` reports no `fail` apart from provider checks.
- Linux Docker: `exposure.bridge` detects a deliberately `0.0.0.0`-bound test listener.
- `DAROMADAR_IT_DOCKER_HOST`: `container.relay` (a)–(c) pass on the supported runtime; a test listener on a host
  service port reachable from the sandbox makes (c) fail.
- `DAROMADAR_IT_SERVICE=1` (a machine with a user session, spec 11 §5): install, start, `READY=1`/launchd running,
  the running daemon's `RLIMIT_CORE` is 0, stop within the stop timeout, uninstall.

## Out of scope for v1

- Binary packages and installers (.pkg, .deb, .rpm, Homebrew tap); Windows; multi-host, HA or Kubernetes deployment.
- Non-loopback console or API access, TLS termination for remote clients (the future mobile client needs a separate
  design).
- The full HyperDX/ClickStack app with persistence and alerting (needs MongoDB or untested FerretDB
  [research: clickstack C3]).
- ClickHouse backups (derived data, §10.1).
- Managing the Colima VM lifecycle.

## Decisions taken in this spec

- Compose contains infrastructure only (postgres, clickhouse, otel-collector; profiles qdrant, valkey). All
  infrastructure templates live under `deploy/` (compose, otelcol, clickhouse, valkey), are embedded in the binary and
  rendered only by `daromadar infra render` with generated secrets; spec 00's repository tree follows.
- Collector = upstream `otelcol-contrib` with the ClickHouse exporter and `bearertokenauth` always on (traces and logs
  pipelines only), not the ClickStack collector image (it expects an OpAMP server). This file is the suite's only
  collector configuration; spec 08 refers to it. The daemon sends the bearer token from `telemetry.otlp_token_file`.
- `otel_*` tables live in ClickHouse database `default` (ClickStack's default); daromadar's typed tables live in
  `daromadar_analytics` (spec 08). ClickHouse users are exactly `daromadar_writer` (collector, outbox, schema,
  `ALTER DELETE` on `otel_*` for leak purge) and `daromadar_reader` (stats, console analytics, UI login); the
  `default` user is removed. Their privileges are spec 08 §16.3's. On `daromadar_analytics.*` the writer has only
  `CREATE TABLE, INSERT, SELECT, ALTER ADD COLUMN`, plus `ALTER MODIFY TTL` on the four TTL tables only (`llm_turns`,
  `tool_calls`, `egress_events`, `approvals`), plus `CREATE DATABASE` for that database; on `default.*` it also has
  `CREATE VIEW` (the exporter's materialized views). It has no wide `ALTER`, `ALTER DELETE/UPDATE`, `TRUNCATE`, `DROP`,
  or `MODIFY TTL` on `audit_checkpoints` (a TTL deletes rows), so a leaked writer credential cannot remove rows from
  the `audit_checkpoints` copy. The reader has `SELECT` on `daromadar_analytics.*` and the two `otel_*` tables
  only. Doctor `clickhouse.grants` checks this by reading `SHOW GRANTS`, never by trying a destructive statement. The
  integration tier tries `TRUNCATE`, `ALTER … DELETE`, `DROP`, `MODIFY TTL` and `CREATE OR REPLACE TABLE` on
  `audit_checkpoints` as the writer and expects a privilege error.
- Compose `otel-collector` and `valkey` run as the owner's numeric uid:gid (`user:`, literal numbers rendered by
  `infra render` from the `secrets/` directory's owner), so on Linux they can read the 0600 bind-mounted secrets;
  `cargo xtask lint-deploy` requires the line. Non-secret rendered files (`users.d`, `config.d`, `otelcol/*.yaml`) are
  0644; `valkey.conf` stays 0600.
- Secret files: one host path per secret (§4 table): `<config>/secrets/pg-{owner,app}.pass`,
  `<config>/infra/secrets/{pg-superuser,clickhouse-writer,clickhouse-reader,valkey}.pass`, `otlp-bearer.token`,
  `qdrant.key` (+ derived `qdrant.env`). Compose secret names are in-container mount names only.
- Pinned versions: postgres 18.7-trixie, clickhouse-server 26.8.50.9 (LTS), otelcol-contrib 0.165.0, valkey 9.2.1;
  Qdrant tag and all digests are filled at build step P; `cargo xtask lint-deploy` and `cargo xtask images pin` are
  new xtask subcommands.
- OTLP gRPC port 4317 is not published (daemon uses http-proto).
- Privileges: no `ALTER DEFAULT PRIVILEGES`. The §5.2 pass runs spec 13's orchestrator (engine migrations, then
  spec 13 §4.3's generic engine rule for `zaamin` and every migrated engine schema, resolution A14, then
  `apply_grants`) on every pass, so the app role holds exactly the grants the owning specs list and a new table is not
  DML-accessible by default. The outer advisory lock `0x6461_726f_6d61_6472` serialises whole passes; each schema's
  own migration lock nests inside it.
- Bootstrap statements are spec 13 §4.2's (`search_path = ''` for the app role, `IN DATABASE` settings). One
  command pair everywhere: `daromadar db bootstrap-sql` (prints a psql script that reads the password files) and
  `daromadar init --db-admin-url` (executes it); `daromadar db migrate` runs the pass.
- The pass lives in `daromadar-daemon::migrate` (composition root); the CLI calls it.
- DB and service passwords live in 0600 files under `<config>/secrets/` and `<config>/infra/secrets/` (not in the
  vault: the vault is stored in the database and is sealed at boot).
- `[db]` is the one config table for PostgreSQL in every spec (spec 13 uses it). `db.migrate_on_start = "check"` by
  default: `serve` never runs owner-role DDL unless the owner opts into `"auto"`; both paths take a pre-migration dump
  when `backup.pre_migration` and `pg_dump` is available.
- launchd label `daromadar.serve`, `LimitLoadToSessionType = Aqua`; systemd `Type=notify` implemented with std
  `UnixDatagram`; `serve` exit codes 78 (config, schema too new, schema behind with `"check"`, too-open secret
  permissions, core limit not lowered, and under `"auto"` a failed migration pass or missing owner credentials; not
  restarted by systemd) and 75 (DB unreachable, or an `"auto"` `LockTimeout`; restarted). Both are in spec 09 §9.2
  (its 78 row and §10 step 2 list the `RLIMIT_CORE` failure); this spec defines no other codes.
- `dirs.perms` treats a group- or other-accessible `<data>`, checkpoint dir, secret dir, `local-api.token`,
  `auth-mac.key` or secret file as `fail`, so `serve` refuses to start (spec 14); `doctor --fix` and `init` repair
  modes offline.
- Authentication rows are bound to a key outside the database (CX-6): `init` step 6 creates `<data>/auth-mac.key`
  (K_auth, 32 bytes from `Entropy`, 0600, atomic write) if missing, before the owner credential and the `local_cli`
  token row are written, and both carry an `auth_mac` under it (spec 09 §3.1, spec 13). Doctor `auth.rows`
  (Required) checks every live `api_tokens`, `console_sessions` and `console_credentials` row, so a database writer
  without `<data>/` (spec 14 ADV-04a) cannot mint a token, session or credential. The key is in every encrypted
  backup (in an `--unencrypted` one only with `--include-secrets`); a restore that leaves the rows under a different
  key tells the owner to run `daromadar init --reset-password --rotate-token`.
- `init` records no policy version (AG-B-04): a non-built-in `policy_versions` row needs the control MAC, which does
  not exist before the vault is created in step 7; the daemon's boot load records it (spec 07 §9.2, §9.5). While the
  vault is sealed and `policy.toml` compiles to a different hash than built-in balanced, every run parks
  `waiting_unseal` until unseal (spec 07 §9.5 sealed hold), so a sealed boot never runs with a looser policy than the
  file; §7.3 and doctor `vault.state` (warn) state it.
- Restore is stage-then-switch (CX-20): the dump is restored into `daromadar_restore_<ts>`, migrated, granted and
  checked there, files are staged under `<data>/restore-staging-<ts>/` and hash-checked, and only then are the
  database renamed and the files swapped under a fsync'd journal. Any failure before the switch leaves the
  installation unchanged. `--db-admin-url` is always required (the owner role has no `CREATEDB`); `--yes` skips the
  confirmation. The previous database (`daromadar_pre_restore_<ts>`) and paths (`*.pre-restore-<ts>`) are retained
  until the owner drops them; doctor `db.restore_leftover` warns while they exist, and `uninstall --purge` drops the
  databases.
- Per-turn scratch directories are `<data>/run/<run>/<turn_no>-<attempt>-<turn_id>/` (`attempt = 0` for auxiliary
  calls such as tribunal reviewers, spec 05 §4.1), so parallel auxiliary calls of one turn never collide (AG-B-08).
- Provider profiles (AG-M-06): `init` creates spec 05 §4.1's profile root and vendor directory and writes no file
  inside them. Every Codex login and status command is pinned to the file credential store with `-c
  cli_auth_credentials_store="file"` and `CODEX_HOME=<data>/providers/codex/home` (spec 05 §14.2).
- SIGHUP and `daromadar config reload` reload `policy.toml` and `routing.toml` only.
- Health checks, socket discovery, the migration pass, service rendering and the size-based log writer live in
  `daromadar-daemon` (modules `health`, `runtime`, `migrate`, `service`, `system`); `daromadar-cli` uses them.
  Directory resolution is spec 00's `daromadar_types::paths::resolve` with spec 00's override set:
  `DAROMADAR_CONFIG_DIR`, `DAROMADAR_DATA_DIR`, `DAROMADAR_LOG_DIR` (per directory) over `DAROMADAR_HOME` (whole
  tree). Linux logs are `<state>/logs`; on Linux, when `DAROMADAR_LOG_DIR` is set and `HOME` is missing (no
  `DAROMADAR_HOME`, no absolute `XDG_STATE_HOME`), `state` = `data` instead of `NoHome`.
- The launchd and systemd units always export `DAROMADAR_CONFIG_DIR`, `DAROMADAR_DATA_DIR` and `DAROMADAR_LOG_DIR`
  with the install-time resolution, and `DAROMADAR_HOME` only when it was set then. The service therefore uses the
  installer's directories even though launchd and systemd do not pass the shell's `XDG_*` values. `daromadar.env`
  must not set the directory variables, and doctor `service.unit` warns on a mismatch.
- Config value rule for every spec: durations and sizes are unit strings parsed by `daromadar_types::config`, and key
  names carry no unit suffix. Sizes accept only `B|KiB|MiB|GiB`, so an exact decimal limit would be written in `B`
  (`"800000B"`); `tools.screenshot.max_size` is spec 16's `"800KiB"` (819,200 bytes). Key names follow the owning
  spec for its tables (`console.*` spec 09, `approval.*`, `grants.*`, `suggest.*` spec 07, `zaamin.*` spec 01, `mcp.*`/`tools.*` spec 16,
  `sandbox.*`/`egress.*` spec 06, `memory.*` spec 15, `retention.*` beyond `run_scratch`/`artifacts` spec 13,
  `daemon.max_concurrent_turns` spec 12, `[audit]`, `[telemetry]`, `[telemetry.clickhouse]` and `[outbox]` spec 08)
  and this spec for the file layout and `[db]`, `[daemon]`, `[wake]`, `[valkey]`, `[qdrant]`, `[providers]`, `[log]`,
  `[retention] run_scratch|artifacts`, `[backup]`. `[outbox]` defaults (24 h delivered retention, 12 attempts) and
  the 400-day analytics TTL are spec 08's. The outbox table is `[outbox]` (not `[telemetry.outbox]`).
- Concurrency: `[zaamin] max_concurrent_runs` (default 8, spec 01) bounds concurrent runs; `[daemon]
  max_concurrent_turns` (default 2, spec 12 §19 and D-30) bounds live `agent_run` turn attempts across runs (the
  process-wide turn semaphore `run_turn` takes before `begin_turn`). This spec owns the `[daemon]` table and lists
  the key; spec 12 owns its semantics. `[daemon]` has no `max_concurrent_runs`. The `[zaamin]` table carries spec
  01's `WorkerConfig` keys as unit strings, and the poll interval is `zaamin.poll_interval`, not `wake.poll_interval`.
- Bind keys: `console.listen` (resolution A5; spec 09 owns it, `console.bind` is rejected), `mcp.bind =
  "127.0.0.1:0"` (one key; there is no `mcp.port`, and no `mcp.path`: the path is fixed at `/mcp`, spec 16 §10) and
  `egress.bind` + `egress.port` (the same names in spec 06). MCP token expiry is turn start + routing.toml
  `defaults.turn_timeout` (spec 05 §11) + `mcp.token_grace`. The workspace exec timeout is bounded only by
  `[tools.workspace_exec] max_timeout` (480 s, below `mcp.client_timeout − 60 s`); `[sandbox.workspace]` has no exec
  timeout keys.
- `mcp.init_gate_wait` (`"5s"`) is spec 16's key: how long an early `tools/call` is held until the provider's init gate
  passed. It exists because Claude reports its tools only after the prompt (step P, 2026-11-30, F1 of spec 11 decision
  55; spec 16 decision 52).
- `[memory.embedder] model_id` uses spec 02's full model ids (`BAAI/bge-small-en-v1.5` default,
  `minishlab/potion-retrieval-32M`, `minishlab/blink-8M`). The `[memory.*]` tables are spec 15 §14's, copied in full.
- `[retention] budget_reservations` (spec 13 §11's name) for closed budget reservations.
- `[approval]` TTLs follow spec 07 §13.3: `ttl_interactive` (72 h) for approvals raised by interactive and api runs,
  `ttl_unattended` (12 h) for scheduled and followup runs (followup is unattended, as in spec 05's
  `reserve_utilization`). Defaults per owner decision D7: an `Ask` verdict in an unattended run waits on an approval
  card for `ttl_unattended`; on expiry the action is not taken and the ledger row goes `pending_approval → expired`
  (spec 12 §7.1). There is no `schedule.on_ask` key in v1.
- ClickHouse settings are one table, `[telemetry.clickhouse]` (spec 08 owns it, resolution A5), and the console's
  ClickStack UI link is `telemetry.clickhouse.ui_url`, default `http://localhost:8123` (spec 09 §3.4). There is no
  top-level `[clickhouse]` table and no `telemetry.clickstack_url`. Doctor `clickstack.url` warns when the link's host
  is `127.0.0.1`.
- Provider version tracking uses spec 05's certification columns (`certified_version`, `certified_binary_sha256`)
  and state `uncertified`; `on_version_change` lives in routing.toml, not in `daromadar.toml`.
- Backups (resolution B10): `backup create` encrypts every stored file except the plaintext `manifest.json` to
  `backup.age_recipient` (per-file `.age` streams, no tar, no plaintext on disk) through tijori-core's `age` helper;
  without a recipient it refuses (exit 2) unless `--unencrypted`. `verify` checks ciphertext hashes, and plaintext
  hashes plus `pg_restore --list` when given `--age-identity`; `restore` takes `--age-identity` for encrypted backups.
  The pre-migration dump follows the same rule and is skipped with a warning when no recipient is set.
  `init --age-recipient` sets both the vault age slot and `backup.age_recipient`. `auth-mac.key` is part of every
  encrypted backup. Restore keeps newer local
  checkpoints by default so an older database is flagged as a rollback; the vault side is accepted with
  `vault unseal --accept-rollback` (spec 04 §9.6), then the audit side with `audit acknowledge --restore --all`
  (spec 08 §8.6).
- Doctor exit codes are spec 09's (resolution A4): 0 pass, 14 worst is warn, 9 any fail (0/1/2 would collide with
  spec 09's 1 ERROR and 2 USAGE). Provider live probes are opt-in (`--live`) because they spend subscription quota.
  `init` exit codes are spec 09 §9.2's mapping (11 something printed for the owner to run, including the compose
  command when PostgreSQL does not answer yet; 12 not answering or PostgreSQL < 16; 6; 78; 9/14; 1) and the failed
  step is printed.
- Doctor checks added for other specs' requirements: `auth.rows` (spec 14 ADV-04a; CX-6), `db.restore_leftover`
  (§10.3), `audit.mirror` and `audit.integrity` (resolution B6; this spec's
  §8.1 owns the check id `audit.integrity`, and spec 08 §6.4's hold table and spec 14 INV-14 use it; the earlier name
  `audit.head` is retired), `container.relay` as the
  bring-your-own acceptance test for Docker Desktop and OrbStack, which also need explicit `sandbox.relay_target` and
  `egress.bind` (resolution B9, spec 06 §3.5),
  `providers.<id>.reserve` (spec 05 §10.4), `providers.agy.global_config` (spec 14 R-03),
  `providers.claude.managed_settings` (spec 14 R-16), `disk.encryption` with profile-dir sizes (spec 14 R-15), and the
  unanchored-tail age in `audit.checkpoint` (spec 14 R-08). `container.images` treats a missing image as fail: images
  are built locally (§3.6), never pulled.
- `init` offers `audit.checkpoint_mirror_dir` when it creates `daromadar.toml` (`--checkpoint-mirror-dir` for
  non-interactive use).
- Sandbox images are built with `cargo xtask images build` and recorded in `[sandbox.images]` by tag and local image
  id (spec 06 §13, §15); the daemon never builds or pulls them.
- Core dumps are disabled for the daemon (spec 04 §19 item 8): `Core` 0 / `LimitCORE=0` in the units and
  `RLIMIT_CORE` lowered to 0 by `serve` itself through `rustix` (new dependency edge `daromadar-daemon` → `rustix`,
  feature `process`); failure exits 78. Doctor `service.unit` warns when the installed unit lacks the core limit.
  Doctor does not probe the running daemon's limit: `serve` cannot run unless it lowered both the soft and the hard
  limit to 0, and an unprivileged process cannot raise its hard limit again, so a running daemon's limit is 0 by
  construction (the integration tier checks it).
- Unit stop timeout (`ExitTimeOut`, `TimeoutStopSec`) = `daemon.shutdown_grace` + the larger of `mcp.shutdown_grace` and
  `zaamin.shutdown_grace` + 15 s, because spec 09 §10's shutdown waits up to the grace for turns, then 5 s for
  subprocess kill, then stops the MCP server and zaamin, then 5 s for the telemetry flush. zaamin's own grace runs after
  the turn wait: stopped earlier, it would drop the steps of turns that still have time (2026-12-01).
  `daemon.shutdown_grace` is the in-flight-turn wait, not a whole-process budget.
- `db migrate` has one flag, `--status` (spec 09's); `--dry-run` and `--no-pre-migration-dump` are dropped
  (`backup.pre_migration = false` skips the dump). `db rotate-passwords [--role owner|app|both]` needs no admin URL:
  each role changes its own password.
- `lint-deploy` runs in `cargo xtask verify` and in CI's `lint` job (spec 11 §8.1; owner decisions D10, D11 replace
  resolution B15's "CI optional" part).
- CLI subcommands specified here (`init`, `doctor`, `infra render`, `db bootstrap-sql`, `db migrate`,
  `db rotate-passwords`, `service install|uninstall|start|stop|status [--component]`, `backup create|verify|list|prune`,
  `restore`, `uninstall`, `config upgrade`) must appear in spec 09's command list with these flags; `cargo xtask
  lint-deploy` and `cargo xtask images pin` belong in spec 11's xtask list and ops milestone.
- First cut of M2 (2026-12-04; spec 11 decision 64). Owner decisions 8 ("Recommended cut (Recommended)"), 9 ("Follow
  spec 08: unsigned (Recommended)") and 10 ("Accept the bundle (Recommended)"; the bundle's items that touch this
  spec: `DevControlMacKey` in dev builds only, the interim behaviours, and Claude enrollment through `init`). (1) §6:
  M2 builds the step
  engine with steps 1 (also `<data>/checkpoints/audit/`), 2 (the M2 templates, no mirror offer), 4, 5, 6, 10 and an
  interim step 11 for `claude` that records the terms offline and prints the vendor login command instead of running
  `providers login` (spec 05 §14.5); the other steps arrive with their milestones, step 8 (the first signed checkpoint)
  with `m4-telemetry` after `m4-vault-wiring`'s step 7. (2) §7.3: a release build refuses to start on a non-built-in
  `policy.toml` until `m4-vault-wiring` (spec 07 §9.5), and for good on the dev build guard's inputs, `<data>/dev/`
  included, because a dev build must use its own data directory and database; the unsafe-permissions message labels
  `daromadar doctor --fix` as planned until M7; a SIGHUP that finds a changed valid file stops the daemon with exit 78
  instead of reloading it (spec 09 §10). (3) §9.2: `mcp.sse_keep_alive` and `mcp.progress_interval` are refused at load
  until M2b, and a non-empty `audit.checkpoint_mirror_dir` until `m4-telemetry`. Every interim row refuses or stops
  where the final one would act, so none is looser.
- Interface fixes found while planning M2 (2026-12-04; spec 11 decision 65; no owner choice). (1) §5.4: the
  migration module takes `daromadar_store_pg::PgPool` and uses `daromadar-store-pg`'s exports for the outer lock, the
  bootstrap and the engine grants, so the daemon never names `sqlx` (spec 00 §3.3, spec 13 §3.3). (2) §5.2: at M2 the
  pass migrates and grants `zaamin` and `daromadar` only, because no other engine adapter is wired yet. (3) §8.2: the
  checks `serve` runs at start at M2 are named; every `Required` check whose subject M2 builds runs, `db.roles`
  included, and the `Degrades` checks arrive with their subjects. (4) §8.1: `build.dev` reports a dev build; until
  `doctor` exists the start-up warning and `GET /api/v1/health`'s `dev_build` carry the notice (spec 09 §7.2).
  (5) Tests: `mcp.shutdown_grace ≥ daemon.shutdown_grace` exits 78, as the template comment already required
  (spec 16 §10). No startup check that guards an invariant is dropped; the deferred ones only report a degraded
  feature, and `egress.bind` has nothing to check before `m5-egress` binds the proxy.
- Fixes from a second check of the M2 spec changes (2026-12-04; spec 11 decision 68; no owner choice). (1) §5.2:
  item (2) above said that the conditions of rows 2 to 4 are false at M2 because the template sets none of their keys
  to `pg`, but `memory.point_log`, `memory.graph_store` and `vault.store` default to `pg` (§9.2), so leaving them out
  made the conditions true, and `status` and `plan` would have listed schemas M2 never migrates (exit 78 under
  `"check"`). Until `m4-memory` and `m4-vault-wiring` the daemon's `StoresConfig` lists only `zaamin` and
  `daromadar`, whatever the keys say; the keys keep their defaults and take effect with their adapters, so an M2
  installation needs no edit and makes no early choice of store. A test covers it (Tests, `migrate::plan`).
  (2) §6 step 6, §7.3: no step created `<data>/dev/` or the dev control-MAC key that spec 07 §9.5 says `init`
  creates, and no start-up check covered them, although that key confers Allow decisions in a dev build. In a
  dev-tools build step 6 now creates both atomically (0700 and 0600, 32 bytes), and §7.3's permission row refuses a
  missing, short or group-accessible key and a group-accessible `<data>/dev/` (spec 09 §10 step 2). A release build
  never creates `<data>/dev/`. Each change adds a refusal; nothing becomes looser.
  (3) §6 step 4, §8.1 `auth.rows`: both messages named commands that do not work at M2 (`db bootstrap-sql` arrives
  with `m7-ops`; `init --reset-password` and `--rotate-token` exit 2 until `m7-console`), and `auth.rows` is a
  `Required` start check at M2. Step 4 now prints the bootstrap script itself, which needs no new command, and the
  `auth.rows` text labels the two flags as planned and gives the remedy that works at M2. The checks themselves do
  not change.
- Fixes from a fourth check of the M2 spec changes (2026-12-04; spec 11 decision 70; no owner choice). §7.3's
  SIGTERM row calls `TelemetryGuard::shutdown`, but until `m4-telemetry` `daromadar-otel::setup` builds only the local
  log layers (spec 08 §11 "By milestone"), so the guard holds no provider and returns at once. The row says so; the
  order of the sequence and its exit code do not change. The log file and its size-based writer (§12) are in use from
  M2.

## Changes from the Gemini draft

- Sandbox (`munshi-workspace`) and browser (`munshi-browser`) services removed from compose: the daemon creates
  disposable per-run containers on separate internal networks (spec 06) [consult: codex Part 1 specs/10; consult: agy
  Part 1 specs/10; research: sandbox Q1e]. This also removes `ipc: host` [research: sandbox Q3b] and the undefined
  `host-egress` service the workers pointed at.
- `clickhouse/clickstack-local:latest` removed: it bundles MongoDB 4.0.5 (SSPL) with auth disabled, so the "zero
  MongoDB / zero SSPL" headline was false [research: clickstack C1]. Replaced by clickhouse-server ≥ 26.2 with the
  embedded ClickStack UI plus a standalone collector [research: clickstack C4, Q5]. UI port 8080 gone (UI is on 8123).
- `POSTGRES_PASSWORD:-munshi_dev_only_change_me` fallback and the password in `postgres_url` removed; single superuser
  role replaced by `daromadar_owner` / `daromadar_app` [consult: codex Part 1 specs/10].
- `postgres:17-alpine` → `postgres:18.7-trixie`, minimum 16 [research: clickstack Q6b]; `valkey:8.1-alpine` → 9.2.1 in
  an optional profile [research: clickstack Q6a; brief §1]; `qdrant:v1.13.4` → pinned at step P (not verified).
- OTLP gRPC 4317 no longer exposed [research: clickstack Q4b]; all images to be digest-pinned.
- "Host vs container execution model" rewritten: `munshid` → `daromadar serve` as a user LaunchAgent / systemd user
  unit; dedicated provider profiles instead of the user's `~/.claude`, `~/.codex`; `codex app-server` and `agy acp`
  are not used [brief §1, §7; research: codex Q7, agy Q2a]; `/var/run/docker.sock` replaced by socket discovery
  [research: sandbox recommendations].
- Config sample replaced by the full `daromadar.toml` reference: 384-dim `bge-small-en-v1.5` instead of 768-dim
  bge-base via ONNX [brief §1; research: vector Q3a–Q3c]; `suraagh_hnsw` → `memory.vector_backend = "hnsw"`;
  `bind_harm_ui` → `console.listen`; `bind_mcp_loopback` → `mcp.bind`; `egress_bind` → `egress.bind` + `egress.port`;
  `clickstack_ui_base_url = "http://127.0.0.1:8080"` →
  `telemetry.clickhouse.ui_url = "http://localhost:8123"` (port 8123 because the UI is embedded in ClickHouse
  [research: clickstack C4]; `localhost` so the console cookie on `127.0.0.1` is not sent to ClickHouse, spec 09 §3.4).
- The Gemini draft had one superuser connection and no grant model; v1 has two roles and a grant pass that re-applies
  the owning specs' grants after every migration (no default privileges), so append-only audit tables stay
  append-only for the app role [consult: codex Part 1 specs/10].
- The "every image is OSI-permissive" claim replaced by §14: images contain GPL userland; the gate is no BUSL/SSPL/AGPL
  services.
- Added: Intel-Mac non-Homebrew install routes [brief §4c], PostgreSQL bootstrap, `daromadar init`, launchd/systemd
  units (core dumps off), `daromadar doctor`, backup/restore (age-encrypted by default because the dump carries the
  passphrase-wrapped master key, resolution B10; restore stages and checks everything before it touches the live
  database or files), an authentication MAC key outside the database (`<data>/auth-mac.key`), upgrades, logs,
  uninstall.

## Open questions

- Which ClickHouse credentials does the embedded ClickStack UI use in the browser, and does it find the `otel_*` tables
  in `default` without manual source setup? Decides whether `daromadar_reader` needs to be typed into the UI.
- Is Postgres.app (or another signed, permissive binary distribution) still available for Intel macOS 26 with
  PostgreSQL ≥ 16? If not, route A (PostgreSQL inside Colima) is the only Intel route, which ties daemon start to the VM.
- Do Colima/Lima forward ports published on the VM's `127.0.0.1` to the macOS loopback, and do compose `secrets:` files
  keep usable modes through Colima's host mounts? Both affect whether the compose route works unchanged on macOS.
