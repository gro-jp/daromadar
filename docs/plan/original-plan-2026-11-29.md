# Plan: daromadar — verify Gemini's specs, rewrite them, then build and test

## Context

Gemini drafted 12 specs + CLAUDE.md + README for a self-hosted personal agent and four standalone Rust engines
(`zaamin` durable execution, a vector index, `silsila` bi-temporal graph memory, `tijori` vault). No code exists; the
directory is not a git repo. You asked to read everything, verify each spec, keep what both models agree on, replace
what can be done better, update specs + CLAUDE.md + README, then build and test — asking you where your input is
needed and consulting codex and agy throughout.

Done so far (all read-only):
- Read the full 40-page chat and all 14 files; inspected `claude` 2.1.332, `codex` 0.172.0, `agy` 1.5.18.
- Primary-source fact-check: 10 tracks, each re-checked by an independent skeptic.
- Independent reviews by codex (gpt-6.2-astra/ultra) and agy (gemini-4-carbon/high):
  the consult answer files (kept outside the repository; the reviewed answers are in `docs/review/consult/`).
- Five decisions from you (section 1).

**Verdict.** The architecture and the choices you made are sound and stay. The specs are not buildable as written:
codex, agy and I independently found the same blockers, several facts are invented or stale, and the parts that make
it an agent (run loop, transcript, control-plane schema) are not specified at all.

## 1. Your decisions

| # | Question | Your answer | Effect |
|---|---|---|---|
| 1 | Chat channels in v1 | "initial version ship local pc only (mac and linux). no integration with other chat apps. later let us build our own mobile app dedicated for this purpose" | Surfaces = CLI + web console on loopback. No Telegram/Slack/Discord/webhook; no `-channels` crate. The console's HTTP + SSE API stays clean and authenticated so a mobile app can attach later. |
| 2 | App name | "daromadar (Recommended)" | `munshi` → `daromadar` everywhere. One binary `daromadar`; the daemon is `daromadar serve`. Crates `daromadar-*`. |
| 3 | Vector library name | "nuqta (Recommended)" | `suraagh-*` → `nuqta-*`; spec `02-NUQTA-VECTOR-ENGINE.md`. |
| 4 | Antigravity subscription | "go with agy like we are using it in /consult basically agy binary . option 2?" (read as option 2, subscription on, your risk) | `agy` is a first-class subscription provider through the unmodified binary in headless print mode. The spec quotes Google's Terms and FAQ and labels this as your accepted risk. Each provider has `enabled`, `allow_unattended`, `auth = subscription \| api_key`. |
| 6 | Installs blocked on the dev machine (Homebrew had no prebuilt packages for it) | "I'll fix it (Recommended)" | The owner fixes the build toolchain; then Homebrew installs poppler, postgresql@18, lima/colima, valkey. Needed before M1 integration tests (PostgreSQL 18). |
| 7 | Unattended runs hitting ASK | "Ask, short expiry (Recommended)" | Scheduled/followup runs park on an approval card; unattended TTL 12 h, interactive 72 h; on expiry the action is not taken and the run reports it. |
| 8 | CLI approvals and password | "Never from the CLI" | The local API token alone authorises every approval from the CLI, including AlwaysAllowScoped. Recorded in spec 14 as an owner-accepted residual risk (a same-user process that reads the token file can approve). Console re-auth rules unchanged. |
| 9 | htmx 0BSD licence | "Accept 0BSD (Recommended)" | 0BSD allowed for vendored front-end assets only (htmx 2.0.11 + SSE extension), listed in THIRD-PARTY; the crate allowlist is unchanged. |
| 5 | v1 scope | "Everything in the specs" | redb, Qdrant and Valkey adapters, f16/int8 quantization, tribunal and a raw-API provider are all in v1. Build order still puts a working end-to-end slice first. |

Defaults I am taking (all three reviewers agree; say so at approval if you disagree):
- **PostgreSQL `LISTEN/NOTIFY` is the default wake signal.** Valkey is built in v1 as an optional adapter
  (`zaamin-valkey`), not a requirement.
- **One `daromadar serve` process.** Gemini's multi-worker replica sync is dropped: it loses rows (sequence numbers
  commit out of order) and the daemon must sit where the CLIs are logged in anyway. Leases stay for crash recovery.
- **ClickStack = the UI embedded in ClickHouse ≥ 26.2 plus an OTel collector.** Every other official ClickStack image,
  including the `clickstack-local` Gemini chose, ships MongoDB (SSPL), which your license rule excludes. The embedded
  UI has no saved dashboards or alerts; the console's analytics page covers that.
- **Local embeddings = candle + `bge-small-en-v1.5` (384-d, pure Rust).** `fastembed`/ONNX Runtime has had no Intel-Mac
  binaries since ORT 1.24. model2vec is the small/fast option.
- **Vault unseal is manual by default.** Runs that need a secret park durably and you are notified; OS-keychain
  auto-unseal is opt-in.
- **Default policy preset "balanced".** Mutations ask; shell inside the sandbox is allowed; once a run has read
  untrusted content, reaching a new domain asks. A "strict" preset ships alongside.

## 2. What stays (all three reviewers agree with Gemini)

Rust, `MIT OR Apache-2.0`, `cargo deny`, `#![forbid(unsafe_code)]` · own PostgreSQL durable engine (journal + replay,
durable promises, timers, cron, keyed locks, `SKIP LOCKED`) · zero-I/O `*-core` + thin adapters + one contract-test
macro per engine · injected time/ids/entropy/subprocess I/O · supervisor that is also the only MCP server, official
CLIs only, no token extraction · vault with `vault://` handles, closure-style receiver, per-secret DEK,
XChaCha20-Poly1305 + Argon2id, pin checked before decrypt and bound in AAD, in-vault TOTP, output scrubber · Cedar
with forbid-overrides, ALLOW/ASK/DENY, four approval answers, taint flag · containers on an internal network behind
one SSRF-blocking egress proxy, ARIA snapshots · PostgreSQL + ClickHouse/OTel, hash-chained audit, the three
retrospective queries · Axum + Maud + HTMX + SSE console, no Node in the control plane · daemon on the host,
infrastructure in containers · one Cargo workspace, engines built in parallel worktrees, golden wire transcripts.

## 3. What changes (B = blocker, M = major)

**00 Workspace** — M: no hard-coded versions (every pin is stale: sqlx 0.9, redb 5, OTel 0.33, RustCrypto 0.11
line, cedar 4.15, bollard 0.21); resolve at scaffold, MSRV ≥ 1.94. M: `deny.toml` contradicts CLAUDE.md (MPL-2.0);
real tree needs named exceptions (`CDLA-Permissive-2.0` for the CA bundle), explicit denies (`BUSL-1.1`, `SSPL-1.0`,
GPL family), one TLS provider (`ring`), `chrono` → `jiff` (RUSTSEC-2026-0543). M: DAG lint checks a transitive rule
with `--no-deps`; replace with `xtask dag` + cargo-deny `wrappers`. M: per-crate migrations with own version tables;
no compile-time SQL macros. Add `clippy.toml` `disallowed-methods` so rule 1.3 is compiler-enforced.

**01 zaamin** — B: `awakeable()` returns the id only together with the value, so the approval card can never be sent
→ named, run-scoped promises: create → hand out id → wait; a resolve may arrive first. B: no fencing → lease epoch on
every write, DB clock only. B: "never re-executes" is false for a step in flight → state the real guarantee
(committed steps never re-run; attempts are at-least-once) and add at-most-once steps with a start marker and an
`Indeterminate` outcome. M: timeouts that nobody wakes, no lock release/hand-off, no cancel, no workflow version, no
cron misfire policy, sleep recomputed on replay. Drop "~900 lines", "<2 ms", the Restate feature flag.

**02 nuqta** — M: `hnsw_rs` has no deletion, a hard-coded seed, mmap baggage → exact search first (it is also the
oracle), then our own HNSW (seeded, tombstones, filter planner with exact fallback, f32/f16/int8 + rescoring). M:
embedder out of the index crate. M: `RwLock`, not whole-index `ArcSwap`. M: recall matrix moves to the slow tier.
Fix filter AST, score convention, dimension per collection (not 768).

**03 silsila + memory** — B: the contradiction rule overwrites the old edge, which breaks exact time travel and hides
"what was true last year" → append-only fact versions on two axes; the only in-place write closes `tx_to` once;
tested on the full grid against a naive oracle. B: memory writes always allowed → provenance + trust label on every
fact; writes from tainted runs are quarantined and never carry authority. M: cardinality per predicate, not per
assertion; literal objects. M: "<200 µs" contradicts 20 power iterations over 500k edges → forward-push PPR, benchmark
instead of promise. M: graph is the source of truth, vector index is derived and rebuildable; add PostgreSQL
full-text recall and free-text notes.

**04 tijori** — B: a database writer can roll a secret back to an older, looser pin → authenticated version heads,
old DEKs destroyed. M: random master key + key slots (passphrase, keychain, age) instead of passphrase-derived KEK.
M: length-prefixed AAD with purpose labels. M: fill checks frame, field type and form target, not only `page.url()`;
no wildcards on shared-hosting suffixes; no credential across redirects. M: the scrubber keeps every secret in memory
— say so, write the threat model, call it an **LLM-blind** vault (not "zero-knowledge"); stateful stream scrubbing.

**05 Providers + MCP** — B: `--disallowedTools "Bash,Edit,Write,WebFetch,WebSearch"` leaves `Read`, `Glob`, `Agent`,
`Skill` live on the host → `--tools ""`, `--strict-mcp-config`, `--restricted`, env switches, empty read-only cwd,
dedicated config dir, and **abort unless `system/init` lists only our tools**; equivalent verified recipes for codex
(feature flags + read-only sandbox + `default_tools_approval_mode="approve"`) and agy (strict permissions + deny
rules + hook). B: ASK cannot "dehydrate" a live CLI turn (clients abort a silent call: Claude 60 s, Codex 60 s, agy
180 s) → hold at most 20 s, then return *pending approval*, end the turn, park durably, execute exactly the approved
hash-pinned action daemon-side, start a new turn with the receipt. M: per-call intent/receipt ledger so a crashed
turn never silently repeats an effect. M: transports = the documented print modes (`claude -p`, `codex exec --json`,
`agy -p`), one process per turn; `codex app-server` is "experimental … isn't supported for production workloads" and
`agy acp` is four weeks old with no token usage. M: usage fields nullable, never invented (Claude reports no
reasoning tokens); structured `rate_limit_event`, not banner scraping. M: no Unix socket (no client speaks it); MCP
via pinned `rmcp`, legacy + 2026-07-28 revisions, Origin/Host checks. Antigravity "interactive-only" rule deleted
(decision 4).

**06 Sandbox** — M: workspace container per run, browser per profile, separate internal networks. M: no `ipc: host`;
Chromium sandbox explicitly on (Playwright defaults it off). M: control over container stdio via the Docker API; a
relay of our own with per-container proxy token; on Linux `gateway_mode=isolated` (internal networks can otherwise
reach host services). M: official Playwright MCP server in the container, daemon as its MCP client and policy proxy.
M: "trace masking" does not exist → no recording around fills; traces treated as secret-bearing. Colima (MIT) is the
runtime on this Intel Mac; Podman 6 dropped Intel.

**07 Policy** — M: `@ask` is ambiguous when several permits match → explicit obligation precedence (DENY on any
forbid/error; collect ASK obligations from all matching permits + taint + soft budget; only a grant covering that
exact obligation discharges it). M: tainted GET to any URL is an exfiltration path → see preset. Budgets in code;
`blocked_shell_binaries` is a lint, not a guardrail; approvals bound to a digest of tool + arguments + account.

**08 Audit** — M: `SHA256(a‖b‖c)` without delimiters, unanchored → canonical encoding, chain per workspace, HMAC with
a vault-derived key, signed head checkpoints kept outside the database, payload hashed separately so a leaked secret
can be purged. M: PostgreSQL is the system of record; ClickHouse is fed from a PostgreSQL outbox, one writer per
table; the agent keeps working when ClickHouse is down. GenAI attribute names pinned to `semantic-conventions-genai`.

**09 Console** — channels removed (decision 1); SSE authenticated with event ids and resync; assert order not timing;
add `daromadar doctor`. **10 Ops** — compose = infrastructure only, pinned tags, least-privilege DB role, no default
passwords, launchd/systemd units, backup/restore. **11 Build plan** — replaced by section 5.

**CLAUDE.md gates** — "<2 s for the whole workspace" and "95% via `--workspace --lib`" cannot hold with Argon2id,
recall tests, proptest and network adapters → fast tier (warm, no I/O, seconds) + slow tier + integration tier; ≥95%
line coverage on core and pure crates, adapters measured in the integration job and ratcheted.

**New specs** — `12-AGENT-RUNTIME` (run/turn state machine, approvals, call ledger, transcript, context assembly,
skills, tribunal), `13-CONTROL-PLANE-SCHEMA` (the missing `0005`), `14-THREAT-MODEL`, plus `REVIEW-2026-11-29.md`
(what changed against Gemini's draft and why, with sources and vendor-terms quotes).

## 4. Target shape

Crates (about 30): `zaamin-{core,pg,valkey}` · `nuqta-{core,hnsw,embed,pg,redb,qdrant}` · `silsila-{core,pg,redb}` ·
`tijori-{core,pg,redb,cli}` · `daromadar-{types,audit,otel,policy,memory,egress,sandbox,mcp,providers,runtime,store-pg,console,cli}`
· `xtask`. Engines never depend on each other or on `daromadar-*`; `daromadar-memory` alone holds graph + vector.

Files touched by the rewrite: all of `specs/00..11` (02 renamed), new `specs/12..14` and the review record,
`CLAUDE.md`, `README.md`.

## 5. Steps after approval

**A. Housekeeping** — `brew install poppler` (pdftoppm) · `git init`, first commit = Gemini's originals, then local
commits per milestone (never pushed unless you ask) · `rustup component add clippy rustfmt llvm-tools-preview`;
install `cargo-deny`, `cargo-llvm-cov`, `cargo-nextest` · PostgreSQL 18 via Homebrew.

**A2. Publication (owner instruction, 2026-11-29)** — monorepo `gro-jp/daromadar` on GitHub (public, MIT OR
Apache-2.0; `gro-jp` is a user account, needs `gh auth login`). First push of `main` = reviewed specs + docs + licence
files; from then on every change is branch → PR → self-review → squash-merge → branch deleted. All tools are Rust
crates; crates.io publishing per crate once it works (no placeholders — crates.io forbids squatting; needs the owner's
token). Documentation is a deliverable of every milestone: user guide for non-developers, developer guide,
per-crate READMEs with runnable examples.

**A3. Releases (owner instruction, 2026-11-29)** — GitHub Actions: `ci.yml` (PRs + main: fmt, clippy, deny, dag,
fast tests, coverage; Linux + macOS arm64) and `release.yml` (every push to main, serialized by a concurrency group):
next version = latest `vA.B.C` tag + 1 in C, rolling over at 99 (v0.0.99 → v0.1.0 → … → v99.99.99), stamped into the
build (no bump commits), binaries for x86_64/aarch64 Linux and macOS with SHA-256 sums, tag + GitHub Release with
notes from the merged PR. First release v0.0.1 = the M0 scaffold merge (first buildable workspace). Spec 11 §8
(CI) gains this release section via the round-2 PR.

**B. Spec rewrite (workflow)** — one writer per spec from sections 1–3 and the research record → cross-spec
consistency review → consult round 2 (codex + agy red-team the rewritten suite) → fixes → CLAUDE.md and README last.
I report the result and continue into C; anything that turns out to be your decision comes back through /ask.

**P. Live probes (small subscription use)** — confirm each lockdown recipe by reading the real tool list from
`claude`, `codex exec` and `agy -p`; capture the wire transcripts that become test fixtures.

**C. Build — one workflow per milestone: implement → code review → consult → fix → gates**
- M0 scaffold, license/DAG/clippy gates, test tiers.
- M1 `zaamin-core` + contract macro → `zaamin-pg`.
- M2 **end-to-end slice**: control-plane store, MCP server, Claude provider, run loop with pending approvals and the
  call ledger, minimal policy, audit chain, `daromadar ask / approve / runs`. Acceptance: request a tool → approval
  persisted → stop the daemon → approve after restart → action runs once → receipt shown; then the same with a crash
  between effect and receipt (must surface as "outcome unknown", not repeat).
- M3 (parallel worktrees, alongside M1–M2) `tijori`, `silsila`, `nuqta` cores → pg adapters → redb adapters.
- M4 memory (graph + vector + full-text), full policy, audit export, OTel, ClickHouse with embedded ClickStack.
- M5 egress proxy, sandbox, browser (installs Colima, with your go-ahead at that point).
- M6 codex + agy providers, routing, quotas, failover, tribunal, raw-API provider.
- M7 web console. M8 `nuqta-qdrant`, `zaamin-valkey`, quantization matrix, prompt-injection suite, docs.

**D. Test** — gates after every milestone; integration suite against real PostgreSQL, redb, Qdrant, Valkey,
ClickHouse and containers; end-to-end scenarios with the three real CLIs; a red-team pass on the security invariants
(host-tool lockdown, taint/egress, memory poisoning, vault rollback, approval replay).

## 6. Verification

Every milestone: `cargo fmt --all -- --check` · `cargo clippy --workspace --all-targets --all-features -- -D warnings`
· `cargo deny check` · `cargo xtask dag` · fast-tier `cargo nextest run --workspace --lib` · coverage gate on core
and pure crates (`cargo llvm-cov`, ≥ 95% lines). Slow tier (recall matrix, heavy proptest, real KDF parameters, crash
fuzzing) and the integration tier run before a milestone is closed. End state: the M2 acceptance scenario and its
crash variant pass against all three providers, plus a browser task that fills a vault secret without the value
appearing in any transcript, trace, log or audit row.

## 7. Known risks

- Subscription access rests on vendor allowances that can change: Anthropic documents `claude -p` under a plan for
  "ordinary, individual usage" and says `--bare` (no subscription login) will become the `-p` default; OpenAI
  tolerates local/open-source use and recommends "Sign in with ChatGPT"; Google's terms read against decision 4.
  Each provider therefore has an API-key mode and an off switch.
- Host-CLI lockdown is verified application-level defence, not a kernel sandbox; the probes in step P and a startup
  self-test on every CLI update are what keep it honest.
- Full v1 scope is large (realistically 45–80k lines with tests); the milestone order keeps a working system from M2 on.
