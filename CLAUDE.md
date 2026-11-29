# CLAUDE.md — rules for coding agents in this repository

This file loads at session start. It is short on purpose: it tells you where the rules live and which ones never
bend. The specs in `specs/` are the source of truth; this file points into them and does not replace them.

## 1. What this repository is

daromadar is a self-hosted personal AI agent for macOS and Linux. It drives the official command-line tools of the
owner's AI subscriptions (`claude`, `codex`, `agy`) and optional API providers (Anthropic, OpenAI-compatible such as
Ollama). Every action the model wants to take passes a policy gate, owner approvals, an LLM-blind secret vault, an
isolated container sandbox with a browser, and a tamper-evident audit log. Memory is a bi-temporal knowledge graph
plus vector and full-text recall. The v1 surfaces are the `daromadar` CLI and a web console on `127.0.0.1` (no chat
apps, D1). Four engines are standalone crates that never depend on daromadar or on each other: **zaamin** (durable
execution on PostgreSQL), **nuqta** (vector index), **silsila** (bi-temporal graph memory), **tijori** (LLM-blind
vault). The Cargo workspace has 33 members: 32 crates plus `xtask` ([spec 00 §2](specs/00-WORKSPACE-AND-CRATE-DAG.md)).
Licence: `MIT OR Apache-2.0`.

**Status: pre-alpha.** The specification suite (00–16) is complete and reviewed. No code exists yet: there is no
`Cargo.toml`, no `crates/` and no `xtask/`. Work starts with milestone M0 (scaffold and gates), then M1 (zaamin), then
M2 (first end-to-end slice); see [spec 11 §2](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md). The commands below apply
from M0 on. In user-facing docs, label every `daromadar` command "planned (available from milestone Mx)" until it works.

Provenance: the first draft of the specs came from a design chat with another AI model. It was fact-checked against
primary sources (`docs/review/research/`), reviewed by two independent AI reviewers (`docs/review/consult/`), and
rewritten. The record is [docs/review/REVIEW-2026-11-29.md](docs/review/REVIEW-2026-11-29.md).

## 2. Spec map

| file | topic | crates it owns |
|---|---|---|
| [00](specs/00-WORKSPACE-AND-CRATE-DAG.md) | workspace, crate map, DAG rules R1–R12, `clippy.toml`, `deny.toml`, toolchain, `canon`, conventions, verified dependency lines | `daromadar-types`, `xtask`, all manifests |
| [01](specs/01-ZAAMIN-DURABLE-ENGINE.md) | durable execution: journal, promises, timers, locks, cron | `zaamin-core`, `zaamin-pg`, `zaamin-valkey` |
| [02](specs/02-NUQTA-VECTOR-ENGINE.md) | vector types, filters, own HNSW, quantization, embedders | `nuqta-core`, `nuqta-hnsw`, `nuqta-embed`, `nuqta-pg`, `nuqta-redb`, `nuqta-qdrant` |
| [03](specs/03-SILSILA-BITEMPORAL-GRAPH.md) | bi-temporal facts, temporal queries, forward-push PPR | `silsila-core`, `silsila-pg`, `silsila-redb` |
| [04](specs/04-TIJORI-VAULT.md) | envelope crypto, origin pins, typed sinks, TOTP, scrubber | `tijori-core`, `tijori-pg`, `tijori-redb`, `tijori-cli` |
| [05](specs/05-PROVIDERS-AND-ROUTING.md) | vendor CLI harnesses, API providers, router, quotas | `daromadar-providers` |
| [06](specs/06-SANDBOX-BROWSER-AND-EGRESS.md) | containers, Playwright MCP bridge, egress proxy, relay | `daromadar-sandbox`, `daromadar-egress`, `daromadar-relay`, `containers/` |
| [07](specs/07-POLICY-APPROVALS-AND-BUDGETS.md) | Cedar policy, presets, obligations, grants, taint, budgets | `daromadar-policy` |
| [08](specs/08-AUDIT-AND-TELEMETRY.md) | audit hash chain, checkpoints, OTel, ClickHouse, `stats` | `daromadar-audit`, `daromadar-otel` |
| [09](specs/09-CONSOLE-CLI-AND-API.md) | web console, `/api/v1`, the full CLI command list, exit codes (§9.2) | `daromadar-console`, `daromadar-cli` |
| [10](specs/10-OPS-AND-DEPLOYMENT.md) | install routes, compose, services, `init`, `doctor`, backup, `daromadar.toml` | `daromadar-daemon` (ops), `deploy/` |
| [11](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) | milestones M0–M8 and step P, test tiers, coverage, CI, fixtures, red-team placement | process for all crates |
| [12](specs/12-AGENT-RUNTIME.md) | runs, turns, call ledger, approvals, crash recovery, skills, tribunal | `daromadar-runtime` |
| [13](specs/13-CONTROL-PLANE-SCHEMA.md) | `daromadar.*` DDL, roles, `ControlStore` | `daromadar-store-pg` |
| [14](specs/14-THREAT-MODEL.md) | assets, adversaries, invariants INV-01…21, security test catalogue `SEC-*` | applies to every crate |
| [15](specs/15-MEMORY.md) | remember, recall, forget, timeline, quarantine | `daromadar-memory` |
| [16](specs/16-MCP-SERVER-AND-TOOLS.md) | MCP server, protocol eras, auth, tool schemas, dispatch vocabulary | `daromadar-mcp`, `daromadar-tools` |

Rules for reading:
- Read the owning spec of a crate **completely** before touching that crate. Always read this file, spec 00, spec 14
  and spec 11 §1, §5–§7 first; spec 11 §11 gives the read order per milestone.
- Spec 14's invariants apply to every crate, whatever spec owns it.
- Each spec ends with "Tests", "Decisions taken in this spec" and "Open questions". Check them before you design.

## 3. Non-negotiable rules

Each rule names the spec that owns it. If the spec and this file ever differ, the spec wins and you report the gap. The one known
exception is the PR flow in §5 (owner instruction A2, not yet in spec 11).

1. **Licences** (spec 00 §6, R10, R11). Every workspace crate is `license = "MIT OR Apache-2.0"`, inherited from the
   workspace. Dependencies must pass the `deny.toml` allowlist: `MIT`, `Apache-2.0`, `Apache-2.0 WITH LLVM-exception`,
   `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Unicode-3.0`, `Zlib`, `CC0-1.0`. GPL/LGPL/AGPL, `BUSL-1.1` and `SSPL-1.0`
   are never allowed, not even as an exception; `MPL-2.0` only as a named, reasoned single-crate exception. The
   banned-crate list (OpenSSL, native-tls, aws-lc, chrono, fastembed/ORT, and others) is in spec 00 §6. `0BSD` is
   accepted only for vendored front-end files (htmx and its SSE extension), listed in `THIRD-PARTY` and checked by
   `cargo xtask asset-licences` (owner decision D9). A Rust crate under 0BSD is still denied.
2. **Crate DAG** (spec 00 §2–§3). Engines (`zaamin-*`, `nuqta-*`, `silsila-*`, `tijori-*`) never depend on another
   engine family or on `daromadar-*`. Core, core-ish and pure crates do no network, database, process or filesystem
   I/O (R2, R3). Only `daromadar-memory` holds both graph and vector (R4). Adapters are wired only by the composition
   roots (R5). Tool handlers are reachable only through the dispatcher (R12). The allowed edges in spec 00 §2 are
   exhaustive. `cargo xtask dag` checks R1–R12; cargo-deny `[bans]` wrappers back them up.
3. **No unsafe code** (spec 00 R10, §13). Every crate root starts with `#![forbid(unsafe_code)]` before any item.
4. **Determinism** (spec 00 §5, §11). `clippy.toml` `disallowed-methods` bans direct clock reads, UUID generation,
   OS randomness, process spawning, environment reads and blocking sleeps. Only a module named `system` may call them,
   with `#[allow(clippy::disallowed_methods)]` on the item and a `// SYSTEM:` comment saying why. Everything else gets
   `Clock`, `IdGen`, `Entropy`, a process spawner or `EnvSource` injected. Timestamps are `i64` epoch milliseconds;
   `chrono` is not used.
5. **No invented facts** (spec 11 §3.2, G6). Facts about external tools, crates, protocols and vendor terms come from
   `docs/review/research/` or are verified. Anything unverified is a `**Probe:**` item registered in
   `xtask/probes.toml` and settled in step P before code depends on it. A refuted probe updates the owning spec first.
   Timing figures are budgets or targets on a named machine, never guarantees.
6. **Versions** (spec 00 §12). Dependency versions come only from spec 00 §12's "line to use" column, written once in
   the root `[workspace.dependencies]`; crate manifests say `workspace = true`. A dependency not in that table needs a
   spec 00 change first.
7. **Security invariants** (spec 14 §7). A change that weakens one needs an edit to spec 14 first. The ten you will
   meet most:
   - INV-01: the model never sees a plaintext secret, in any prompt, tool result, transcript or vendor session.
   - INV-02: secrets never appear in errors, spans, logs, audit payloads, telemetry rows or artifacts.
   - INV-03: a secret is released only through a typed sink to its pinned origin.
   - INV-05: every side effect passes the one `ToolDispatcher`; policy runs first and fails closed.
   - INV-06: a provider turn runs only with daromadar's MCP tools; the init gate aborts it otherwise.
   - INV-07: vendor credentials are never read, copied or stored; vendor binaries are never modified.
   - INV-08: an approval binds one call digest, comes only from the owner, and executes once.
   - INV-09: effects run at most once across crashes; an unknown outcome is never retried automatically.
   - INV-10: a run's taint only grows, and is persisted before the untrusted bytes reach the model.
   - INV-12: untrusted content is data, delivered only inside tool results with provenance and size bounds.
   The others (INV-04, INV-11, INV-13 to INV-21) are just as binding; read them in spec 14.
8. **Secrets** (spec 14 INV-01, INV-02, INV-19; spec 00 §11.3). No secret value in prompts, tool arguments, logs,
   error messages, span attributes or audit payloads. Refer to secrets only by `vault://` handle. daromadar's own
   tokens and passwords never go on a command line. The output scrubber is defence in depth, not a guarantee.
9. **Loopback only** (spec 00 §11.7, spec 14 INV-15). Nothing binds `0.0.0.0`.
10. **Vendor CLIs** (spec 11 G5). Use them only through the recipes in spec 05 and spec 11 §3.2. The owner logs in;
    you never read, copy or print vendor credentials.

## 4. Verification loop and test tiers

Run after every task (spec 11 §7.1; `cargo xtask verify` runs exactly this list, in this order, and stops at the
first failure):

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo deny check
cargo xtask asset-licences     # no-op until vendored assets exist (m7-console)
cargo xtask dag                # crate dependency rules R1–R12 of spec 00 §3
cargo xtask lint-deploy        # no-op until deploy/compose.yaml exists (m7-ops)
cargo xtask invariants         # spec 14 ids vs red-team tests; a stub before M2
cargo nextest run --workspace --lib --locked
cargo xtask test-budget
cargo xtask coverage fast
```

The comments give the milestone each stub or no-op waits for (spec 11 §3.1 table). Before a milestone closes, run
`cargo xtask verify --full` (adds doctests, slow tier, MSRV check on 1.94, integration tier, merged coverage and more,
spec 11 §7.2); from M2 on also `cargo xtask verify --release` (spec 11 §7.4). CI (GitHub Actions) and the automatic
release flow arrive with M0 (owner decision D11, spec 11 §8): every merge to `main` is built and released as the next
version (v0.0.1, v0.0.2, … each part rolling over at 99). Until CI runs, `verify --full` on the dev machine is the gate,
and the Intel Mac is always verified locally (GitHub has no free Intel macOS runners).

| tier | how to run | rules |
|---|---|---|
| fast | `cargo nextest run --workspace --lib` | no network, database, containers, model downloads, real sleeps or `$HOME`; ≤ 5 s warm in total, 100 ms per test |
| slow | `cargo nextest run --workspace --lib --profile slow` | tests in a module named `slow`; never `#[ignore]` |
| integration | `cargo xtask it-setup`, then `cargo nextest run --workspace --all-features --profile integration --test integration` | one `tests/integration.rs` per crate; skips unless its `DAROMADAR_IT_*` variable is set (spec 11 §5.3); `DAROMADAR_IT_REQUIRED=1` turns a skip into a failure |
| live | add `-E 'test(/(^|::)live::/)'` and set `DAROMADAR_IT_LIVE_PROVIDERS` | uses the owner's quota or API credit: ask first (spec 11 G4); never in CI |

Red-team tests live in modules named `redteam` and start with the lowercase SEC id, for example `sec_apr_03_…`
(spec 11 §5.1, §10). Coverage: every `Fast95` crate needs ≥ 95 % lines from the fast tier alone, measured per crate
by `cargo xtask coverage fast` (commands in spec 11 §6.3). Adapters and binaries are on a ratchet that never drops.

Dev environment: Rust from `rust-toolchain.toml` (1.100.1), MSRV 1.94, edition 2024; cargo-deny, cargo-llvm-cov and
cargo-nextest via `cargo xtask install-tools`; a C compiler for `ring`; PostgreSQL ≥ 16 for integration tests; a
container runtime for sandbox tests (Colima on macOS, Docker Engine or rootless Podman on Linux; spec 10 §1).

## 5. Change process

After `main` is published on GitHub, every change goes through a pull request (owner instruction A2 of 2026-11-29,
the publication decision; [CONTRIBUTING.md](CONTRIBUTING.md) describes the same flow for human contributors):

1. Branch from an up-to-date `main`. Milestone work uses the branch names of spec 11 §3 (for example `m1-zaamin`)
   and may run in a worktree (spec 11 §4); other work uses `<kind>/<short-topic>`, with kind one of `fix`, `docs`,
   `spec` or `tooling` (for example `docs/linux-setup`).
2. Keep the change small and focused: one topic, only the crates your branch owns (spec 11 §4 W1). Shared files take
   additive, sorted, one-line entries only (W2). A core trait change updates the core, its contract macro and every
   adapter in one branch (W5).
3. Run the verification loop until it is green.
4. Self-review: read the whole diff (`git diff main...HEAD`), then run `/code-review` at a normal effort level
   (`max` or `ultra` only when the owner asks). Fix what it finds and run the loop again.
5. Open the PR with `gh pr create`. Merge with `gh pr merge --squash --delete-branch` once reviewed and green.
6. Never push to `main` directly after the first publish. Never force-push `main`.

Known gap: spec 11 G1, §4 and W3 still describe the earlier local-only flow (local commits, `git merge --ff-only`).
Owner instruction A2 replaces the merge step with the PR flow above; it is not yet recorded in spec 11. The first
PR after publishing records A2 as a decision in spec 11 §1 and §4; until then this section is the exception to
"the spec wins" in §3, and the W-rules of spec 11 §4 other than the merge mechanics still apply. A milestone still
runs implement → code review → consult (codex and agy on the milestone diff) → fix → close checklist (spec 11 G2,
§7.3).

Commit messages: subject `<area>: <imperative summary>` of at most 72 characters, no trailing period, where
`<area>` is a crate name (`zaamin-core`) or `specs`, `docs`, `xtask` or `ci`; a milestone close uses
`M<n>: <summary>` (spec 11 §7.3). The body says what changed and why, and cites spec sections (`spec 07 §9.5`).
With squash merges, the PR title becomes the commit subject, so write it the same way.

Documentation is part of the change. Every PR that changes behaviour updates the user and developer docs under
`docs/` and the README of each crate it touches, in the same PR. Doc style: plain, short sentences, jargon explained
or linked, no marketing words, no emoji.

Security problems are reported through GitHub private vulnerability reporting (Security tab, "Report a
vulnerability"), never in a public issue or PR.

## 6. Where things live

The tree below is the planned layout from spec 00 §1; M0 creates it.

| path | contents |
|---|---|
| `specs/` | specs 00–16 (do not edit without a recorded decision in the owning spec) |
| `docs/review/` | `REVIEW-2026-11-29.md`, `research/<track>.md` (verified facts), `consult/` (reviewer answers) |
| `crates/<crate>/` | `src/lib.rs` or `src/main.rs`, optional `src/system/`, `migrations/` (pg adapters only), `testdata/`, `tests/integration.rs` |
| `xtask/` | repository tooling; `probes.toml`, `redteam.toml`, `coverage-ratchet.toml`, `src/crates.rs` (gate list) |
| `config/` | example `daromadar.toml`, policy presets, `routing.toml`, bundled skills |
| `deploy/` | infrastructure-only `compose.yaml` and templates (spec 10) |
| `containers/` | relay, workspace and browser images (spec 06) |
| root | `Cargo.toml`, `Cargo.lock` (committed), `rust-toolchain.toml`, `clippy.toml`, `deny.toml`, `.cargo/config.toml`, `.config/nextest.toml`, `THIRD-PARTY`, `LICENSE-MIT`, `LICENSE-APACHE` |

Probe fixtures go to `crates/<crate>/testdata/probes/<cli>/<id>/`. Each PostgreSQL adapter owns its own schema and
`<schema>._migrations` table; there is no top-level `migrations/` directory (spec 00 §1, §11.5).

## 7. When to stop and ask the owner

The owner decisions in the review record §3 are fixed: D1 (local only, CLI and console, no chat apps), D2 and D3
(names), D4 (agy subscription use as the owner's accepted risk), D5 (full v1 scope), D7 (unattended approvals wait
12 h), D8 (CLI approvals need no password, accepted risk), D9 (0BSD for vendored htmx only), D10 (public monorepo
`gro-jp/daromadar`, every change through a pull request), D11 (automatic sequential releases from v0.0.1). D6 was an
environment answer, not a design decision. Do not reopen them.

Stop and ask when:
- two specs disagree, or a spec disagrees with this file (spec 11 §11): report it, do not pick one silently;
- an exit test would have to change or be weakened (spec 11 G3), or an invariant would be weakened (spec 14 §7);
- a step uses an owner gate (spec 11 G4): subscription quota, API spend, installing Colima, touching launchd or
  systemd, writing to the login keychain;
- you need a dependency, licence exception or new integration variable that the specs do not list;
- a choice is the owner's to make: product scope, naming, vendor-terms risk, publishing crates to crates.io,
  repository settings.

Ask one question at a time, give the options, and mark the one you recommend with the reason.
