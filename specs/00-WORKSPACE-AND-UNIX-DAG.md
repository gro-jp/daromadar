# 00 — Cargo Workspace, Unix-Philosophy Crate DAG & License Gate

## 1. Directory & Crate Topology

```text
munshi/
├── CLAUDE.md
├── Cargo.toml
├── deny.toml
├── rust-toolchain.toml
├── docker-compose.yml
├── config/
│   ├── munshi.example.toml
│   ├── policy.example.toml
│   ├── routing.example.toml
│   └── clickstack-otel.yaml
├── migrations/
│   ├── postgres/
│   │   ├── 0001_zaamin_durable.sql
│   │   ├── 0002_suraagh_vectors.sql
│   │   ├── 0003_silsila_bitemporal_graph.sql
│   │   ├── 0004_tijori_vault.sql
│   │   └── 0005_munshi_control_plane.sql
│   └── clickhouse/
│       └── 0001_munshi_audit_telemetry.sql
└── crates/
    ├── zaamin-core/         # Zero-IO durable state machine, journal & lock traits, MemJournal
    ├── zaamin-pg/           # Postgres SKIP LOCKED + Valkey wake implementation
    ├── suraagh-core/        # Zero-IO VectorStore trait, DistanceMetric, Quantization, BruteForceOracle
    ├── suraagh-hnsw/        # Pure-Rust HNSW + SIMD distance + fastembed local ONNX embedder
    ├── suraagh-pg/          # Postgres persistence for suraagh-hnsw snapshots/WAL
    ├── suraagh-redb/        # Embedded single-file redb persistence for standalone CLI users
    ├── suraagh-qdrant/      # Drop-in scale-out Qdrant gRPC adapter implementing VectorStore
    ├── silsila-core/        # Zero-IO petgraph + ArcSwap bi-temporal arena & PageRank
    ├── silsila-pg/          # Stock Postgres append-only graph store + Valkey delta sync
    ├── silsila-redb/        # Embedded single-file redb graph store
    ├── tijori-core/         # Zero-IO XChaCha20-Poly1305 KEK/DEK, AAD domain pin, TOTP, Scrubber
    ├── tijori-pg/           # Postgres ciphertext store with optimistic version rotation
    ├── tijori-redb/         # Embedded redb ciphertext store + age backup import/export
    ├── tijori-cli/          # Standalone `tijori` binary for secret & TOTP management
    ├── munshi-types/        # Shared IDs, Clock/IdGen/StdioTransport traits, workspace context
    ├── munshi-otel/         # OTLP GenAI span/log emitter for ClickStack + hash-chain digest
    ├── munshi-policy/       # Cedar v4 policy engine + policy.toml compiler + token budgets
    ├── munshi-memory/       # Thin ~350 LoC mediator combining Arc<dyn VectorStore> + Arc<dyn GraphEngine>
    ├── munshi-mcp/          # Internal JSON-RPC 2.0 MCP tool server & capability token verifier
    ├── munshi-providers/    # claude stream-json, codex app-server, agy acp & HTTP fallback harnesses
    ├── munshi-sandbox/      # SandboxDriver, bollard OCI containers, Playwright driver, egress proxy
    ├── munshi-harm/         # Axum + Maud + HTMX 2 + SSE web console (zero JS build step)
    ├── munshi-channels/     # Telegram, Slack Socket Mode, Discord Gateway, Webhook adapters
    ├── munshi-cli/          # `munshi` operator CLI binary
    └── munshid/             # `munshid` supervisor daemon binary
```

---

## 2. Root `Cargo.toml` Specification

```toml
[workspace]
resolver = "2"
members = [
    "crates/zaamin-core",
    "crates/zaamin-pg",
    "crates/suraagh-core",
    "crates/suraagh-hnsw",
    "crates/suraagh-pg",
    "crates/suraagh-redb",
    "crates/suraagh-qdrant",
    "crates/silsila-core",
    "crates/silsila-pg",
    "crates/silsila-redb",
    "crates/tijori-core",
    "crates/tijori-pg",
    "crates/tijori-redb",
    "crates/tijori-cli",
    "crates/munshi-types",
    "crates/munshi-otel",
    "crates/munshi-policy",
    "crates/munshi-memory",
    "crates/munshi-mcp",
    "crates/munshi-providers",
    "crates/munshi-sandbox",
    "crates/munshi-harm",
    "crates/munshi-channels",
    "crates/munshi-cli",
    "crates/munshid",
]

[workspace.package]
version = "0.1.0"
edition = "2024"
rust-version = "1.85"
license = "MIT OR Apache-2.0"
repository = "https://github.com/org/munshi"

[workspace.lints.rust]
unsafe_code = "forbid"
unused_must_use = "deny"

[workspace.lints.clippy]
all = { level = "deny", priority = -1 }
unwrap_used = "deny"
expect_used = "warn"
dbg_macro = "deny"
todo = "deny"

[workspace.dependencies]
# Async & Core
tokio = { version = "1.44", features = ["rt-multi-thread", "macros", "sync", "time", "process", "io-util", "net", "signal", "fs"] }
async-trait = "0.1"
futures = "0.3"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
toml = "0.8"
thiserror = "2.0"
bytes = "1.10"
uuid = { version = "1.15", features = ["v7", "serde"] }
chrono = { version = "0.4", default-features = false, features = ["std", "serde"] }
arc-swap = "1.7"
slotmap = { version = "1.0", features = ["serde"] }
roaring = "0.10"
half = { version = "2.4", features = ["serde"] }

# Storage & Cache (100% Permissive)
sqlx = { version = "0.8", default-features = false, features = ["runtime-tokio-rustls", "postgres", "uuid", "chrono", "json", "macros", "migrate"] }
fred = { version = "10.0", features = ["subscriber-client", "enable-rustls"] } # BSD-3 Valkey/Redis client
redb = "2.4"

# Vector & Graph Primitives
petgraph = { version = "0.7", features = ["serde-1"] }
hnsw_rs = "0.3"
fastembed = "4"
qdrant-client = "1.13"

# Crypto & Vault (100% RustCrypto MIT/Apache-2.0)
chacha20poly1305 = "0.10"
argon2 = "0.5"
age = "0.11"
zeroize = { version = "1.8", features = ["derive"] }
totp-rs = { version = "5.6", features = ["gen_secret", "otpauth"] }
aho-corasick = "1.1"
sha2 = "0.10"
hkdf = "0.12"
rand_core = "0.6"

# Policy, Sandbox, Web (HARM) & Observability
cedar-policy = "4.4"
bollard = "0.18"
axum = { version = "0.8", features = ["macros", "ws"] }
tower = { version = "0.5", features = ["util"] }
tower-http = { version = "0.6", features = ["trace", "compression-br", "fs", "set-header"] }
maud = { version = "0.27", features = ["axum"] }
hyper = { version = "1.6", features = ["full"] }
reqwest = { version = "0.12", default-features = false, features = ["rustls-tls", "json", "stream"] }
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter", "json"] }
opentelemetry = "0.28"
opentelemetry_sdk = { version = "0.28", features = ["rt-tokio"] }
opentelemetry-otlp = { version = "0.28", features = ["grpc-tonic", "http-proto", "logs", "metrics", "trace"] }
tracing-opentelemetry = "0.29"
clap = { version = "4.5", features = ["derive", "env"] }

# Dev & Property Testing
proptest = "1.6"
tokio-test = "0.4"
insta = { version = "1.42", features = ["json"] }
```

---

## 3. `deny.toml` (Automated Zero-Shady-License Gate)

```toml
[licenses]
version = 2
confidence-threshold = 0.93
allow = [
    "MIT",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Unicode-3.0",
    "Zlib",
    "CC0-1.0",
    "MPL-2.0", # Permitted ONLY if an optional leaf TLS root cert crate requires webpki-roots; prefer ring/aws-lc-rs ISC/Apache-2.0
]

[bans]
multiple-versions = "warn"
wildcards = "deny"
deny = [
    { name = "openssl-sys" }, # Enforce pure-Rust rustls across workspace
]

[sources]
unknown-registry = "deny"
unknown-git = "deny"
```

---

## 4. Strict Dependency-Direction Rules (Enforced by Architecture Test)

Add a workspace test in `crates/munshid/tests/dag_lint.rs` that invokes `cargo metadata --format-version 1 --no-deps` and asserts:
1. `zaamin-*` depends on **zero** `suraagh-*`, `silsila-*`, `tijori-*`, or `munshi-*` crates.
2. `suraagh-*` depends on **zero** `zaamin-*`, `silsila-*`, `tijori-*`, or `munshi-*` crates.
3. `silsila-*` depends on **zero** `zaamin-*`, `suraagh-*`, `tijori-*`, or `munshi-*` crates.
4. `tijori-*` depends on **zero** `zaamin-*`, `suraagh-*`, `silsila-*`, or `munshi-*` crates.
5. None of `zaamin-core`, `suraagh-core`, `silsila-core`, or `tijori-core` have `sqlx`, `fred`, `bollard`, `reqwest`, `hyper`, `axum`, or `qdrant-client` in their transitive dependency closure.

---

## 5. Deterministic Foundation Traits (`Clock`, `IdGen`, `Entropy`)

Each standalone `*-core` crate defines lightweight traits (with `SystemClock` / `SimulatedClock` implementations) so it remains publishable to `crates.io` with zero dependency on `munshi-types`:

```rust
pub trait Clock: Send + Sync + 'static {
    fn now_ms(&self) -> i64;
}

pub trait IdGen: Send + Sync + 'static {
    fn next_u128(&self) -> u128;
}
```

In `SimulatedClock` (shipped behind `#[cfg(any(test, feature = "test-utils"))]`), `advance_ms(delta: i64)` deterministically triggers timers, lease expirations, rate-limit window resets, and bi-temporal `as_of` boundaries without `tokio::time::sleep`.
