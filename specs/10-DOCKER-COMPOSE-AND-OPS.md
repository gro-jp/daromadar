# 10 — 100% Permissive `docker-compose.yml` & Operational Runbook

Every image in the default stack is OSI-permissive (`PostgreSQL`, `BSD-3-Clause` Valkey, `Apache-2.0` ClickHouse & OTel, `MIT` ClickStack UI, `Apache-2.0` Playwright, `MIT OR Apache-2.0` Munshi). **Zero BSL (`restate-server`) and zero SSPL (`mongodb`, `redis >= 7.4`) containers exist anywhere in this stack.**

---

## 1. Reference `docker-compose.yml`

```yaml
name: munshi

networks:
  control_net:
    driver: bridge
  sandbox_internal:
    driver: bridge
    internal: true # CRITICAL: Zero direct WAN or host LAN routing from sandbox containers!

volumes:
  pg_data:
  valkey_data:
  clickstack_data:
  workspace_vol:
  browser_profiles:
  qdrant_data:

services:
  postgres:
    image: postgres:17-alpine
    restart: unless-stopped
    environment:
      POSTGRES_USER: munshi
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD:-munshi_dev_only_change_me}
      POSTGRES_DB: munshi
    ports:
      - "127.0.0.1:5432:5432"
    volumes:
      - pg_data:/var/lib/postgresql/data
    networks:
      - control_net
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U munshi -d munshi"]
      interval: 5s
      timeout: 3s
      retries: 10

  valkey:
    image: valkey/valkey:8.1-alpine
    restart: unless-stopped
    command: ["valkey-server", "--save", "60", "1", "--loglevel", "warning"]
    ports:
      - "127.0.0.1:6379:6379"
    volumes:
      - valkey_data:/data
    networks:
      - control_net
    healthcheck:
      test: ["CMD", "valkey-cli", "ping"]
      interval: 5s
      timeout: 3s
      retries: 10

  # 100% SSPL-Free ClickStack Local (ClickHouse Apache-2.0 + OTel Collector Apache-2.0 + UI MIT, ZERO MongoDB)
  clickstack:
    image: clickhouse/clickstack-local:latest
    restart: unless-stopped
    ports:
      - "127.0.0.1:8080:8080"   # ClickStack / HyperDX Web UI
      - "127.0.0.1:4317:4317"   # OTLP gRPC receiver
      - "127.0.0.1:4318:4318"   # OTLP HTTP receiver
      - "127.0.0.1:8123:8123"   # ClickHouse HTTP SQL endpoint for munshi analytics
    volumes:
      - clickstack_data:/var/lib/clickhouse
    networks:
      - control_net

  # Isolated Agent Shell Workspace (Zero direct internet; routes strictly via munshid egress proxy)
  munshi-workspace:
    build:
      context: ./containers/workspace
    restart: unless-stopped
    user: "10001:10001"
    read_only: true
    cap_drop:
      - ALL
    security_opt:
      - no-new-privileges:true
    tmpfs:
      - /tmp:rw,noexec,nosuid,size=256m
    environment:
      HTTP_PROXY: http://host-egress:3128
      HTTPS_PROXY: http://host-egress:3128
    volumes:
      - workspace_vol:/workspace
    networks:
      - sandbox_internal

  # Isolated Apache-2.0 Playwright Browser Sidecar (Zero direct internet)
  munshi-browser:
    build:
      context: ./containers/playwright-worker
    restart: unless-stopped
    user: "pwuser"
    cap_drop:
      - ALL
    security_opt:
      - no-new-privileges:true
    ipc: host
    environment:
      HTTP_PROXY: http://host-egress:3128
      HTTPS_PROXY: http://host-egress:3128
    volumes:
      - browser_profiles:/profiles
    networks:
      - sandbox_internal

  # Optional Scale-Out Vector Engine (Enable ONLY when >2M vectors: `docker compose --profile qdrant up -d`)
  qdrant:
    profiles: ["qdrant"]
    image: qdrant/qdrant:v1.13.4
    restart: unless-stopped
    ports:
      - "127.0.0.1:6333:6333"
      - "127.0.0.1:6334:6334"
    volumes:
      - qdrant_data:/qdrant/storage
    networks:
      - control_net
```

---

## 2. Host vs. Container Execution Model for Subscription CLIs

Because `claude`, `codex`, and `agy` authenticate against the operator's local host subscription sessions (`~/.claude`, `~/.codex`, `~/.config/antigravity` or OS Keychain):
- **`munshid` runs natively on the host** (macOS or Linux systemd service) so it can spawn the official authenticated `claude`, `codex app-server`, and `agy acp` binaries cleanly under the user's real desktop/CLI login session.
- `munshid` connects to `127.0.0.1:5432` (Postgres), `127.0.0.1:6379` (Valkey), `127.0.0.1:4317`/`8123` (ClickStack), and `/var/run/docker.sock` (or rootless Podman socket) via `bollard` while binding `munshi-egress` onto a tiny bridge relay container (`host-egress`) bridging `sandbox_internal` solely to `munshid`'s Rust egress proxy!
- This gives you **authenticated host CLI subscriptions** + **hard-sandboxed container execution** simultaneously.

---

## 3. Master Config (`config/munshi.example.toml`)

```toml
[server]
bind_harm_ui = "127.0.0.1:3939"
bind_mcp_loopback = "127.0.0.1:0" # Ephemeral port per daemon boot

[storage]
postgres_url = "postgres://munshi:munshi_dev_only_change_me@127.0.0.1:5432/munshi"
valkey_url = "redis://127.0.0.1:6379"

[vector]
backend = "suraagh_hnsw" # Switch to "qdrant" anytime with zero code changes!
dimensions = 768
metric = "Cosine"
quantization = "F16"
embedder_model = "BAAI/bge-base-en-v1.5"
qdrant_grpc_url = "http://127.0.0.1:6334"

[telemetry]
otlp_grpc_endpoint = "http://127.0.0.1:4317"
clickhouse_http_url = "http://127.0.0.1:8123"
clickstack_ui_base_url = "http://127.0.0.1:8080"

[sandbox]
driver = "oci_bollard"
workspace_container = "munshi-munshi-workspace-1"
browser_container = "munshi-munshi-browser-1"
egress_bind = "127.0.0.1:3128"
```
