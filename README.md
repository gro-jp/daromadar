# Munshi — Architecture & Claude Code CLI Build Suite

This archive contains the complete, implementation-ready specification suite for **Munshi** and its four standalone pure-Rust engines (`zaamin`, `suraagh`, `silsila`, `tijori`), dual-licensed under **`MIT OR Apache-2.0`**.

## Suite Architecture at a Glance

| Engine / Component | Responsibility | Default Backend | Scale-Out / Optional Backend | License |
|---|---|---|---|---|
| **`zaamin`** | Durable execution journal, awakeables, cron timers, virtual-object locks | PostgreSQL (`SKIP LOCKED`) + Valkey wake | Optional `--features engine-restate` | `MIT OR Apache-2.0` |
| **`suraagh`** | Geometric vector DB (`Cosine`/`Dot`/`L2`, `f32`/`f16`/`i8`, payload filter, HNSW) | Pure-Rust `hnsw_rs` + `fastembed` (`pg` / `redb` persistence) | `--features qdrant` (`qdrant-client` gRPC) | `MIT OR Apache-2.0` |
| **`silsila`** | Bi-temporal property graph, contradiction invalidation, `<200µs` PageRank | In-RAM `petgraph` + `ArcSwap` backed by PostgreSQL / `redb` | Partitioned workspace graphs | `MIT OR Apache-2.0` |
| **`tijori`** | Zero-knowledge KEK/DEK vault, AAD domain pinning, TOTP, stdout scrubber | `XChaCha20-Poly1305` + `Argon2id`/`age` on Postgres / `redb` | Optional `OpenBao` read-through | `MIT OR Apache-2.0` |
| **`munshi`** | Subscription CLI multiplexer (`claude`/`codex`/`agy`), MCP bus, Cedar policy, OCI/Playwright sandbox, ClickStack OTel, HARM web console | Axum + Maud + HTMX 2 + SSE + Bollard + ClickStack | Multi-worker horizontal `munshid` | `MIT OR Apache-2.0` |

## How to Feed This Suite to Claude Code CLI

1. **Initialize a clean repository and unpack this zip:**
   ```bash
   mkdir munshi && cd munshi
   git init
   unzip ../munshi-architecture-specs.zip -d .
   ```

2. **(Optional) Rename `suraagh` Before Building:**
   If you prefer a different geometric vector-space name (e.g., `jihat`, `faza`, `samt`, `abaad`, `nuqta`, `mehwar`, `qurbat`), run this one-liner from the repo root before starting Phase 0:
   ```bash
   NEW_VEC="jihat" # or faza, samt, nuqta, abaad
   NEW_VEC_UPPER=$(echo "$NEW_VEC" | tr '[:lower:]' '[:upper:]')
   find . -name "*.md" -exec perl -pi -e "s/suraagh/${NEW_VEC}/g; s/Suraagh/$(perl -e 'print ucfirst(shift)' $NEW_VEC)/g; s/SURAAGH/${NEW_VEC_UPPER}/g" {} +
   mv specs/02-SURAAGH-VECTOR-ENGINE.md "specs/02-${NEW_VEC_UPPER}-VECTOR-ENGINE.md"
   ```

3. **Run Sequential or Parallel Fleet Build:**
   Open `specs/11-PHASED-CLAUDE-CODE-PROMPTS.md` and paste the Phase 0 prompt into `claude` (Claude Code automatically loads `CLAUDE.md` at startup). Phases 1–4 (`zaamin`, `suraagh`, `silsila`, `tijori`) have zero cross-dependencies and can be built concurrently in four separate `git worktree` directories by parallel CLI workers.
