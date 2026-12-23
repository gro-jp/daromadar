# M2 build plan, version 3: the first cut

Written 2026-12-04 for the lead (the orchestrator session) that builds M2. It is the plan for the cut the owner
chose: `FIRST-CUT.md` §2, the "recommended cut" (owner decision 8), with unsigned audit checkpoints (decision 9) and
the bundle of recommended answers (decision 10). Every resolution in `RESOLUTIONS.md` is applied here.

Sources, all in `/Volumes/data/wt/m2-plan/` unless a path is given:
- `FIRST-CUT.md` §2 (the cut), `FIRST-CUT-CRITIC.md` (its critique), `RESOLUTIONS.md` (R1 to R39, the moved-test table,
  the spec edits, owner questions OQ1 to OQ3; R35 to R39 come from the check of the spec branch, §1.5);
- `PLAN-v2.md` (package details, test-name lists, appendices) and `CRITIC-v2.md`;
- `/Volumes/data/wt/step-p-brief/DECISIONS-2026-12-02.md` (owner decisions 1 to 10);
- the specs and `xtask/redteam.toml` in `/Volumes/data/wt/m2-decisions` (branch `spec/m2-decisions`: c26070c plus
  RESOLUTIONS §3's edits, 8e3d4c7 to ec86827, and the fixes of the first check of that diff, a31ede6).

Precedence: the specs as merged by entry step E4 win over every plan file; report a conflict, never pick silently
(CLAUDE.md §7). Among the plan files: this file, then `RESOLUTIONS.md`, then `FIRST-CUT.md`, then `PLAN-v2.md`.
Where a package entry below says "PLAN-v2 list", it means the test list of the same package in `PLAN-v2.md` §6,
changed only as the entry says.

Nothing in any repository was changed to write this plan. No build or test ran.

## 0. Summary

| item | value |
|---|---|
| what M2 is | a governed, audited, crash-safe Claude assistant: `ask`, `answer`, `runs`, `approve`, `audit verify`, on PostgreSQL, macOS and Linux; tools `ask_user`, `notify_user`, `artifact_read` (and `dev_effect_append` in dev builds) |
| size | about 82.35k lines of source and 92.5k of tests, 174.85k in all (`RESOLUTIONS.md` §5 and §1.5) |
| packages | 46 build packages, plus F1 (only if step Z1 needs it) and D1 (user documentation, no code) |
| waves | 12 build waves of 4 slots (W0 to W11), then the close; plan for 13 (one slip) |
| calendar | about 2 to 3 weeks, of which about 1.5 weeks of building (§4.5) |
| entry | E2, E4 and E7 before W0; E3 before W1 (PZ-13-6) and W3 (PZ-07-1, PZ-07-4); E5 before W3 (§2). E4 is in progress: it holds RESOLUTIONS §3 and the check fixes, not yet PLAN-v2 S1 to S46, the E3 results or §9 item 5, and it merges only after its merge gate (§2) |
| owner questions open | OQ4 (cedar-policy brings in the banned `chrono`) before P12 starts, best before E4 merges; OQ5 (confirm the stricter SEC-CRD-08 pass criterion) before E4 merges; O9 at the end of W4 (only if the fast tier is over budget); OQ3 (the dev-build key from `m4-vault-wiring` on) before that worktree, not needed for M2; the G4 quota points (§8). OQ1 and OQ2 are answered (owner decisions 12 and 11) |
| SEC rows | 50 at M2 (SEC-DSP-04 moved to M6), each mapped to a package (Appendix A) |

Changes from `FIRST-CUT.md` §2.6 and §2.7 that this plan makes, each for a reason given where it applies:
1. The audit catalogue tests (the old P43) leave P33' again as **P43'** in W10's free slot. P33' sits on a no-slack
   position and was at the 5k limit; the catalogue tests feed nothing before the close (§3.3, W10).
2. P37' gains input P38' (the terms step of R1 writes `provider_profiles`), with a fallback that keeps the store-pg
   chain's slack (§3.3, W9).
3. F1 moves from the close into W11. A documentation package **D1** runs in the close, after P45' and P46' land,
   because it describes their developer docs (§3.3, W11).
4. `AuditLog` stays whole, as spec 08 §10 and FIRST-CUT §2.4 item 6 say: `purge_payload` and `PurgeReason` get real
   mem (P07') and PostgreSQL (P26) bodies, the verifier checks purge records (spec 08 §8.2 step 4, P33'), and
   contract case 9 and spec 08's "Purge" cases run at M2. Only the leak purge of spec 08 §9.2 is at `m4-telemetry`
   (RESOLUTIONS R35). No re-entry into the frozen trait is needed there.
5. Nine spec 16 tests that assert ledger rows, grants or permits run in `daromadar-runtime` against the real
   dispatcher (three in P17', six in P21'), as CRITIC-v2 §2.2 and §2.3 asked and spec 16's location note now says
   (§3.3).
6. Agents run no gates. The lead runs `cargo xtask verify` at each landing and the full and release gates in quiet
   windows (§5, §6).

## 1. Scope

### 1.1 What M2 delivers

**Release build** (from the release workflow after the merge, or built from source; macOS arm64 or x86_64, Linux
x86_64 or aarch64; PostgreSQL 16 or later):

1. `daromadar init [--db-admin-url <url>] [--accept-terms claude]` creates the directories (0700), the templates
   (`daromadar.toml`, `policy.toml` = `balanced`, a claude-only `routing.toml` with no `resume` key for claude), the
   roles and database, the migrations, the workspace and owner, `<data>/auth-mac.key`, `local-api.token` with its
   row, `<data>/checkpoints/audit/`, and `<data>/providers/claude/` with its `config/` directory (0700, empty). It
   prints the Claude terms quote set and records the acknowledgement offline (`I accept` on a TTY, or
   `--accept-terms claude`), under `<data>/daemon.lock` (R1).
2. `init` prints, and never runs, the vendor login for the owner to run once:
   `cd '<data>/providers/claude' && env CLAUDE_CONFIG_DIR='<data>/providers/claude/config' '<claude>' auth login --claudeai`,
   with the note that the variable is set for this one command only and is never exported (R1).
3. `daromadar serve` runs in a terminal (no service install until `m7-ops`). At start it checks permissions, the
   schema and the `claude` version, reads `claude auth status --json`, and runs one Sonnet canary turn when one is
   due. It refuses to start (exit 78) when `policy.toml` compiles to another policy than the built-in `balanced`
   (R8), when `<data>/dev/` exists (R10), or when `routing.toml` sets `[providers.claude] resume = true` (R11).
4. `daromadar ask "<task>"` (or `ask -`) prints a run id. Claude has no built-in tools. It has exactly three
   daromadar tools: `ask_user` (asks you and ends its turn), `notify_user`, `artifact_read`.
5. `daromadar runs list`, `runs show <run> [--transcript|--ledger|--usage]`, `runs cancel <run>`, `runs resume <run>`
   (resets a tripped error breaker, R4). `runs show` prints the open question, the run's notifications, and one
   next-step line for the run's wait: `answer`, `approve`, `runs resume` or `runs cancel`, "log in again and restart
   `serve`", or the quota reset time (R33).
6. `daromadar answer <run> "<text>"` starts the next turn with your answer.
7. Kill the daemon at any time, even with `kill -9`, and start it again. Runs continue. A call cut off by a crash
   ends `failed` and is never repeated by itself. "Outcome unknown" appears only for the dev build's
   `dev_effect_append` (R18).
8. `daromadar audit verify` runs offline and exits 0 with warnings when it finds no tamper. It finds an edited,
   inserted or deleted audit row. With the unsigned checkpoints it also finds a consistent rewrite by someone who can
   change only the database, up to the newest checkpoint. History written before signing exists (until
   `m4-telemetry`) is never protected against someone who can also change `<data>/checkpoints/`, also not after
   signing arrives; the report says so (R2, R3).
9. `daromadar db migrate [--status]`.
10. On SIGHUP, `serve` reopens its logs and re-reads `policy.toml` and `routing.toml`; a changed valid file stops the
    daemon with exit 78 and "start `daromadar serve` again to load it" (R9).

Limits of the release build: no approval can be granted (`approve --once` exits 8, vault sealed, INV-21; `--deny`
works); nothing asks, because no release tool needs an approval; `policy.toml` cannot be customised until
`m4-vault-wiring`; every run stops at 200,000 charged tokens, and every turn replays the transcript, so long runs reach
that cap sooner (R17); a quota hit parks runs until the reset; after a logout you log in again with the printed
command and restart `serve` (R19).

**Dev build** (`--features dev-tools`, `[dev] tools = true`, a permanent "development build" notice, its own data
directory and database, R10): adds `dev_effect_append` and `DevControlMacKey` under `<data>/dev/`, so the owner can
see the whole approval path with the real `claude`.

**Not possible yet:** files, shell, web, memory, schedules, secrets, `codex`, `agy`, API models, `ask --continue`,
console pages, `runs watch`, `notifications`, `doctor`, backups, vendor-session resume.

The full kept list is `FIRST-CUT.md` §2.2 with R1 to R39 applied. In short: INV-05 (one dispatcher, steps 1 to 9),
INV-06 and INV-07 (prompt-first init gate, certification, the canary, the profile never read), INV-08 and INV-21
(approvals of kind `tool`, the inline wait, `exec:{id}`, decision MACs, sealed key in release builds), INV-09 (the
ledger, the duplicate matrix, reconcilers, cancel fences), INV-10 and INV-12 (taint, wrapping, scrubbing, spill at
45 000 characters), INV-14 (chain, head tracking, unsigned checkpoints, the offline verifier), INV-15 and INV-22
(loopback listeners, perimeter, per-turn bearers, `local-api.token`, `auth_mac`), INV-20 (hard budgets, the
breaker).

### 1.2 What moves out of M2

The full table is `RESOLUTIONS.md` §2.1 (60 rows), with §2.2 (moved back in) and §2.3 (kept although a draft moved
them). By destination:

| to | what | RESOLUTIONS §2.1 rows |
|---|---|---|
| M2b `m2b-claude-resume` | vendor-session resume: spec 05 §4.11 conditions 1 to 9, `--resume` argv, `ResumeContext` filling, `prior_usage_snapshot`, PC-7 resume deltas, five spec 12 resume tests, the resume half of `live::real_cli_paused_turn`, spec 05's live "real resume"; claude's default flips to true | 19, 27 to 30, 35 |
| M2b `m2b-mcp` | MCP legacy era, SSE response mode, keep-alives, progress; their tests and replays (`v1-initialize`, `sse-90s`, the legacy and progress parts of `rmcp-3.12.0`) | 7, 8, 36 to 41 |
| `m4-telemetry` | spans and S13, outbox producers, `LlmTurnRow`, checkpoint signing, `keys.jsonl`, `--trust-key`, mirror, ClickHouse copy, the leak purge (spec 08 §9.2; `purge_payload` itself is M2), `audit acknowledge`, §8.4 quick check, vectors A8, A9, A11, the otel fast tests, outbox assertions of contract cases | 13 to 15, 42, 47 to 55, 60 |
| `m4-policy` | policy reload (also SIGHUP), soft-threshold approvals, C19, spec 07 B2, L2, V2, V3 sealed-reload half | 10, 56, 58 |
| `m4-vault-wiring` | the vault, release-build Allow, `waiting_unseal`, C16, V3 unseal half, the schedules half of spec 09 46o | 9, 57, 59 |
| `m4-runtime` | continuation runs and the parent taint source, and the child-run parts of three context tests | 20 to 24 |
| `m4-memory` | spec 16 `live::it_live_clients` | 43 |
| `m5-egress`, `m5-browser`, `m5-sandbox` | SEC-CRD-05 proxy half, `call_digest_url_normalised_host_and_port`, `rebind_with_changed_document_id_gives_binding_changed`, `disabled_groups_removed_order_kept` | 4, 44, 45, 46 |
| `m6-router` | the in-process tool path, SEC-DSP-04, SEC-EFF-03 case (a), SEC-VND-02's `providers login` path, multi-provider routing, router hold and reload, failover, the API-path test parts | 1, 2, 5, 6, 12, 16, 17, 25, 26, 31 to 34 |
| `m7-console`, `m7-ops` | owner notes, `runs watch`, `notifications`; SEC-CRD-02's doctor half | 3, 18 |
| M8 release gate | spec 05's `live` tier for `claude` beyond the M2 live list (written at M2) | 11 |

Moved back into M2: crash rows C13 and C14 in the integration tier (`ask_user` ships); spec 12
`breaker_open_waits_for_resume` and `question_then_breaker_distinct_status_steps` (the resume path ships).

### 1.3 Interim behaviours (until the owning milestone)

| behaviour at M2 | ends with | source |
|---|---|---|
| claude `resume` defaults to false; `resume = true` is a `routing.toml` error (exit 78) | M2b | R11 |
| release `serve` refuses a non-built-in `policy.toml` (exit 78) instead of parking runs | `m4-vault-wiring` | R8 |
| `DevControlMacKey` only in dev builds (which key dev builds use afterwards is OQ3) | `m4-vault-wiring` | R8 |
| release `serve` refuses `<data>/dev/` | never: a permanent rule, because dev builds keep `<data>/dev/effects.log` (spec 07 §9.5, spec 10 §7.3) | R10 |
| each soft run-token threshold acts as a hard limit, at tool-call time and at turn start | `m4-policy` | R29 |
| `preset = "strict"`, `overrides` and a non-empty `cedar_files` are `policy.toml` load errors naming `m4-policy` (exit 78); `[lint]` loads without effect; taint step-up only for `dev_effect` | `m4-policy` | spec 07 §6.1, §10.3 (second check) |
| the migration pass, `status` and `plan` use only `zaamin` and `daromadar`, whatever the memory and vault store keys say | `m4-memory`, `m4-vault-wiring` | spec 10 §5.2 (second check) |
| `policy.toml` and `routing.toml` read at boot; SIGHUP with a changed valid file stops `serve` (exit 78) | `m4-policy`, `m6-router` | R9 |
| `audit.checkpoint_mirror_dir` refused at config load; `init --checkpoint-mirror-dir`, `audit verify --keys`, `--trust-key`, `--mirror-dir` exit 2 | `m4-telemetry` | R2, R3 |
| `mcp.sse_keep_alive`, `mcp.progress_interval` refused at config load; a legacy-era request gets 400 and -32600 | M2b | R14 |
| `routing.toml` accepts only `claude`; `auth = "oauth_token"` refused | `m6-router`, M4 | RESOLUTIONS §3 spec 05 item 2 |
| the terms step and the printed login command live in `init` | `m6-router` (`providers login`) | R1, R19 |
| the four Claude probes' cautious side: results stay at most 45 000 characters, no reliance on the per-server timeout, no `format` or `propertyNames` in published schemas, SEC-LOCK-12 keeps every canary | step Z1 and F1 (§6) | decision 7 |

## 2. Entry steps before wave 0

State on 2026-12-04: `main` is 5b59edf. PR #22 (`specs/step-p-results`) and the three M3a pull requests #19, #20,
#21 are drafts. `spec/m2-decisions` holds RESOLUTIONS §3's edits (8e3d4c7 to ec86827) and the fixes of the first
check of that diff (a31ede6, RESOLUTIONS §1.5); `redteam.toml` already moves SEC-DSP-04 to M6. PLAN-v2 §10.2 S1 to
S46, the E3 results and §9 item 5 are not in it yet.
PZ-07-1, PZ-07-4 and PZ-13-6 are `pending` with consumers `m4-policy` and `m4-memory`.

| step | what | who | blocks |
|---|---|---|---|
| E1 | Owner decisions. Done: decisions 8, 9 and 10 cover D1 to D6, O2 to O8, O10 and O11; decision 11 answers OQ2 and decision 12 answers OQ1. Still open: OQ4 (cedar-policy and `chrono`; first, best before E4 merges, at the latest before P12 starts), OQ5 (the SEC-CRD-08 pass criterion; before E4 merges), O9 (end of W4, only if over budget), OQ3 (before `m4-vault-wiring`; may wait), OQ6 (the console password before `m7-console`; before `m4-policy`; may wait), the G4 quota points of §6 | owner, asked by the lead one question at a time | E4 (OQ5, and OQ4 if it rides in E4), P12 (OQ4) |
| E2 | Merge PR #22 (`specs/step-p-results`): commit the scrubbed PC-2 fixture or record why PC-2 keeps none (CRITIC-v2 §4.2); rebase on `origin/main`; `cargo xtask verify --full` in its worktree (it changes xtask code); push; self-review (`gh pr diff`, `/code-review` at a normal level); mark ready; CI green; squash merge; wait for the release run | lead | E4, E7 |
| E3 | Settle PZ-07-1 (the `cedarschema` spelling of `ipaddr` and `entity X = { … }`, by parsing spec 07 §3's text with cedar-policy 4.15.0 in a scratch crate outside the workspace), PZ-07-4 (`Diagnostics::reason()` lists the satisfied forbids on a forbid Deny, from the 4.15.0 source), PZ-13-6 (a `STORED` generated `to_tsvector` column with a constant `regconfig`, on local PostgreSQL 18 plus the PostgreSQL 16 manual). No quota. Record each result with its source; add consumer `M2`; a result that differs from a spec changes that spec first. A PostgreSQL 16 half the manual cannot settle goes to the owner (install 16, or another route) | lead or spec writer | P04' (PZ-13-6), P12 (PZ-07-1, PZ-07-4) |
| E4 | Spec pull request `spec/m2-decisions`: every edit of `RESOLUTIONS.md` §3, `PLAN-v2.md` §10.2 S1 to S46 as changed by RESOLUTIONS §0 (S7 replaced by R22, S20 widened by R2, S44 replaced by D3 and R27, S45 replaced by D4, S46 waiting for OQ1), the E3 results, and the gaps of §9 below. After E2 merges, rebase with `git rebase --onto origin/main c26070c spec/m2-decisions`. Run `cargo xtask verify` (it changes `redteam.toml` and `probes.toml`); `cargo xtask probes list` prints no `blocked: M2 cannot start` line; self-review; CI; squash merge; release run. **Merge gate** (below) | spec writer (in progress in `/Volumes/data/wt/m2-decisions`); the lead merges | E7 |
| E5 | Merge PR #20 (`m3-tijori-core`): rebase on `origin/main`, `verify --full`, CI, ready, squash merge, release run. Do it before E7 if its gate is green on the entry day, so `m2-slice` needs no rebase for it | lead | P15' (W3), P41' |
| E6 | PRs #21 (nuqta) and #19 (silsila): O2 is moot (decision 10); they take no build slot, only gate time. Merge them on the entry day after E5 if their gates are green, else after M2 merges. Never rebase `m2-slice` mid-wave for them | lead | nothing in M2 |
| E7 | `git -C /Volumes/data/daromadar fetch origin`, then `git -C /Volumes/data/daromadar worktree add /Volumes/data/wt/m2-slice -b m2-slice origin/main`. Tag the base `m2-green` (local, lightweight). Push `m2-slice` to `origin` as a backup. Create the landing log `/Volumes/data/wt/m2-plan/landing-log.md` and the conflict log beside it | lead | W0 |

**E4 merge gate.** A check of the branch on 2026-12-04 found it held RESOLUTIONS §3 only; spot checks for S1, S3 to
S6, S12, S14, S17, S18, S23, S24, S28, S35, S36 and S41 found nothing. The W0 packages P01, P02', P03 and P08' read
these texts and would stop on every conflict (§5.2: "stop and report; do not pick"). So E4 merges only when all of
this holds:
1. RESOLUTIONS §3 and §1.5 (R35 to R39) are in (done in a31ede6).
2. Every PLAN-v2 §10.2 entry S1 to S46 is in, as RESOLUTIONS §0 changes them (S7 → R22, S20 widened by R2, S44 → D3
   and R27, S45 → D4, S46 waits for OQ1). At least these spot checks find their text: S1 `daromadar_types::auth_mac`
   in spec 00; S3 `touch_api_token` in spec 13 §12; S4 the `AuditError` → `StoreError` mapping in spec 08 §6.3 and
   spec 13 §12; S5 `daromadar_types::usage::Usage` in `AttemptEnd`; S6 `connect_pool` and `PgPool` in spec 13 §3.3
   and spec 10 §5.4; S12 spec 14 §10's locations (SEC-NET-12 in `daromadar-types`, SEC-CRD-03 in
   `daromadar-providers`, SEC-CRD-04 tier "F, I"), matching Appendix A (P01, P24', F and I); S14 `ApprovalView`; S17
   the compiler version constant `daromadar-policy-compiler/1`; S18 `seed` and `drain_detections`; S23 `dev_build`
   in `GET /api/v1/health`; S24 the `VaultStatus` port; S28 `hold_ms`; S35 the `mcp.shutdown_grace` boot check; S36
   the canon domains `daromadar.provider.{argv,config,system-prompt,terms}.v1`; S41 the migrated template database.
3. The E3 results are in, with consumer `M2` on PZ-07-1, PZ-07-4 and PZ-13-6 (S22), or E3's own spec pull request
   has merged first.
4. §9 item 5 is in (items 1 to 4 are, in a31ede6).
5. OQ2 is answered, and the spec text of spec 08's first-cut decision and spec 14 decision 65 matches the answer.
6. A fresh check of the full diff `c26070c..spec/m2-decisions` (the same check that produced RESOLUTIONS §1.5) finds
   no important finding. Fix and re-check until it does not.
7. OQ5 is answered and spec 14 decision 65's SEC-CRD-08 bullet matches the answer. OQ4 is answered and its text is
   in (spec 00 §6, §12, the "Not used" line and a decision bullet quoting the answer, with `deny.toml` and the root
   `Cargo.toml` comment changed in the same pull request; option A's text is ready in `E3-RESULTS.md`), or E4 merges
   with spec 00's open question on cedar-policy and `chrono` and the answer goes to `main` in its own spec pull
   request before P12 starts.

Order of the entry day (the machine is quiet; no agent builds): E2 → E4 (E3 feeds it, in parallel) → E5 → E6 if time
allows → E7 → start W0. Each merge waits for its release run (owner decision D11). Every `verify --full` runs alone
(`/Volumes/data/wt/tools/gate-when-quiet.sh <worktree> <log>`; read its `exit N` line, because the script exits 0
either way).

If E3 is not settled when E4 is ready, E4 merges without it and E3 goes to `main` in its own spec pull request before
P04' starts (PZ-13-6) and before P12 starts (PZ-07-1, PZ-07-4). No code depends on a `pending` probe (CLAUDE.md
rule 5).

## 3. Packages

### 3.1 Rules for every package

**Definition of done** (PLAN-v2 §4.4, adapted to agents that run no gates):
1. The branch is cut from `m2-green` and touches only the package's own modules, their `testdata/`, its tests, the
   crate README and `docs/`, plus additive sorted one-line entries in shared files (spec 11 §4 W2).
2. The scoped checks of §5.1 pass in the package worktree. The lead's `cargo xtask verify` passes on `m2-slice` after
   the landing (§5.3).
3. Each fast test stays under 100 ms alone. Heavy cases sit in modules named `slow`. No `#[ignore]`.
4. Integration tests of the package pass against local PostgreSQL 18. Version 16 runs in CI on the draft pull
   request (O10).
5. Red-team tests are named `sec_<area>_<nn>_<what>` and sit in modules named `redteam`; a row tested through a
   contract macro also has a literal `sec_*` test (CRITIC-v2 §4.3).
6. The README of each touched crate and `docs/` describe the added behaviour; user-facing commands stay labelled
   "planned (available from milestone M2)" until the close.
7. `/code-review` at a normal level on the package diff; real findings fixed; scoped checks re-run.
8. No `todo!()`, `unimplemented!()` or placeholder body. No code depends on a `pending` probe. The cautious side of
   §1.3 holds.
9. Every crash-point call site the package owns is present; every frozen interface it uses is unchanged unless the
   change went through §5.4.
10. Each named test's needs were checked against landed code at the start; a test that needs a later package was
    reported, never stubbed.

**Frozen interfaces.** PLAN-v2 §5 is the interface sheet, with these changes for the cut:
- `daromadar_audit`: typed `AuditEvent` variants only for events the cut emits; `EVENT_TYPES` complete (R28);
  `AuditLog` whole as spec 08 §10, `purge_payload` and `PurgeReason` included (R35); checkpoint `digest` encoder;
  `CheckpointSig` as stored data; no `sig_msg`.
- `daromadar_audit` second part: `HeadTracker` without the acknowledge path and `AckError` (R13).
- `daromadar_otel`: `outbox::{OutboxRecord, AnalyticsTable}` and `setup::{init, TelemetryGuard}` with the local
  layers only (spec 08 §11 "By milestone"; fourth check).
- `daromadar_policy` engine: `PolicyEngine::{evaluate, reevaluate_for_execution, sealed_hold}`; no `reload`.
- `daromadar_policy` stores (P03): `BudgetStore::settle_orphans(scope, cfg, now)` takes the `BudgetConfig`, like
  `reconcile`, so both can record the interim soft-threshold `budget.breaker_open` (R36, spec 07 §12.2, §12.3).
- `daromadar_providers`: `ToolExposure` without `InProcess`; `ResumeContext` with `resume_enabled` (R11);
  `Router::{new, route}` only.
- `daromadar_runtime`: `RunService::{start, cancel, resume}`; `NewRun.taint_source` with the variant M2 uses only
  (R15); `Emit.outbox` exists with no producer. Store traits without the methods and kinds whose feature comes
  later (spec 13 §12 "By milestone", fourth check): no `ApprovalStore::expire_stale_egress_cards` and no
  `RunStore::record_workspace_connection` (`m5-egress`); `create_approval` and `NewApproval` have the tool form only
  (egress at `m5-egress`, budget at `m4-policy`); `set_run_status` has no egress-card close; the periodic
  reconciler runs no egress expiry (spec 12 §10.3).
- `daromadar_tools`: catalogue rows `ask_user`, `notify_user`, `artifact_read`, `dev_effect_append`; `test_util`
  handlers with a selectable tool class (CRITIC-v2 §2.7) and a question handler; scrubber re-exports in P15'.
- `daromadar_console`: service traits with `answer` and `resume`; `RunDetail` with `open_question`, `wait` and
  `notifications` (R33).

**Later re-entries into frozen code** (each a spec 11 W5 change in the owning milestone: trait, every impl, mem impl
and contract macro in one branch): outbox producers and spans (`m4-telemetry`);
soft-threshold approvals and reload (`m4-policy`); `NewRun`'s parent taint source (`m4-runtime`);
`ToolExposure::InProcess` and `Router::{hold, reload}` (`m6-router`); resume conditions (M2b). The `agent_run`
journal shape stays final (`maybe_compact` and `verify_control_rows` are no-op steps), so runs started at M2 need no
workflow version bump.

**Crash-point call sites** (PLAN-v2 §4.6, ids updated): `TurnAfterToolDone`, `DispatchBeforeMarker`,
`DispatchAfterMarker`, `DispatchAfterEffect` → P17'; `InInlineWait`, `AfterDecisionCommit`, `AfterExecStepMarker`,
`ExecAfterMarker`, `ExecAfterEffect`, `AfterExecDoneBeforeStepCommit` → P21'; `AfterAnswerCommit` → P22';
`BeforeBeginAttempt`, `AfterBeginAttempt`, `AfterPauseCommit`, `AfterEndTurnCommit` → P23'; `ApprovalAfterResolve`,
`AfterCancelCommit` → P25'. `InCompaction`, `InStartScheduledRun`, `AfterBudgetApprovalCommit`, `InTribunalReview`
exist as variants from P06'; their call sites come later. `AbortingCrashPoints` → P30'; the fast-tier fake → P06'.

**Base reading for every package**: `CLAUDE.md`; spec 00; spec 14; spec 11 §1, §3.4 (with both "Placed later"
lists: a test named there is not an M2 test, even where an older plan list names it), §5 to §7, §10; this file §0,
§1, §3.1 and the package entry; the `RESOLUTIONS.md` items the entry names; for every spec listed in the entry, also
its Tests, Decisions and Open questions sections.

### 3.2 Package table

Sizes are source / tests in thousands of lines (RESOLUTIONS §5 applied; ±15 %). Slack is how many waves the package
may slip before it delays P41' (W10) or the scenarios (W11), if a slot were free; §4.2 explains why a slip costs a
wave anyway unless another package finishes early.

| id | name | crate(s) | wave | size | inputs | slack |
|---|---|---|---|---|---|---|
| P01 | types | daromadar-types, zaamin-core, xtask | W0 | 1.6 / 2.0 | main after E2, E4 | 2 |
| P02' | api-audit | daromadar-audit, daromadar-otel | W0 | 1.95 / 0.45 | main | 1 |
| P03 | api-policy | daromadar-policy | W0 | 2.15 / 2.0 | main | 1 |
| P08' | tools-api | daromadar-tools | W0 | 2.15 / 2.35 | main | 3 |
| P04' | pg-schema | daromadar-store-pg, xtask | W1 | 2.95 / 1.5 | main, E3 | 3 |
| P05' | api-providers | daromadar-providers | W1 | 2.2 / 1.5 | P01 | 2 |
| P06' | api-runtime | daromadar-runtime | W1 | 3.9 / 0.8 | P02', P03; lands after P05', P07' | 1 |
| P07' | audit-mem | daromadar-audit | W1 | 1.6 / 2.1 | P02' | 1 |
| P09' | mem-tenancy-runs | daromadar-runtime | W2 | 1.75 / 1.65 | P06', P07', P01 | 1 |
| P10' | mem-turns-questions | daromadar-runtime | W2 | 1.65 / 1.35 | P06', P07' | 1 |
| P11' | mem-ledger | daromadar-runtime | W2 | 1.9 / 2.0 | P06', P07', P03 | 1 |
| P27' | console-api | daromadar-console | W2 | 2.15 / 2.4 | main | 5 |
| P12 | policy-engine | daromadar-policy | W3 | 2.2 / 2.25 | P03, E3 | 2 |
| P13' | mem-approvals-cancel | daromadar-runtime | W3 | 1.6 / 3.0 | P09', P10', P11', P05' | 1 |
| P15' | tools-results | daromadar-tools | W3 | 1.65 / 3.1 | P08', E5 | 1 |
| P16 | providers-cli | daromadar-providers | W3 | 2.7 / 1.6 | P05' | 2 |
| P14' | dispatch-core | daromadar-runtime | W4 | 2.0 / 2.8 | P09' to P11', P13', P15', P01 | 1 |
| P18' | context | daromadar-runtime | W4 | 1.65 / 1.9 | P09', P10', P08', P15', P05' | 2 |
| P19' | policy-compiler | daromadar-policy | W4 | 1.75 / 1.55 | P12 | 2 |
| P20' | claude-stream | daromadar-providers | W4 | 1.5 / 2.05 | P16, P05' | 2 |
| P17' | dispatch-pipeline | daromadar-runtime | W5 | 1.85 / 2.8 | P13', P14', P15', P03, P12 | 1 |
| P24' | claude-gate | daromadar-providers | W5 | 1.75 / 2.4 | P20', P16, P05', P01 | 2 |
| P26 | pg-core-audit | daromadar-store-pg | W5 | 1.25 / 2.85 | P04', P07', P06', P03, P05' | 1 |
| P30' | daemon-base | daromadar-daemon | W5 | 2.55 / 2.5 | P04', P09', P27', P19' | 3 |
| P21' | approvals | daromadar-runtime | W6 | 1.85 / 2.9 | P17', P13', P19' | 1 |
| P22' | questions-integrity | daromadar-runtime | W6 | 1.1 / 1.6 | P17', P10' | 1 |
| P23' | turn-attempt | daromadar-runtime | W6 | 1.9 / 1.7 | P17', P18', P05' | 1 |
| P29' | pg-control-a | daromadar-store-pg | W6 | 2.95 / 1.0 | P26, P09', P10', P01 | 1 |
| P25' | workflow | daromadar-runtime | W7 | 1.8 / 2.9 | P21', P22', P23', P18' | 1 |
| P31 | claude-cert | daromadar-providers | W7 | 1.9 / 2.8 | P24', P05', P01 | 1 |
| P32' | providers-routing | daromadar-providers | W7 | 0.7 / 0.85 | P05' | 1 |
| P35' | pg-ledger-approvals | daromadar-store-pg | W7 | 2.0 / 1.45 | P29', P11', P13', P14' | 1 |
| P28' | mcp-perimeter | daromadar-mcp | W8 | 1.45 / 2.1 | P01 | 0 |
| P33' | audit-verify | daromadar-audit | W8 | 1.7 / 2.05 | P07', P02' | 0 |
| P34a' | recovery | daromadar-runtime | W8 | 1.8 / 1.6 | P25', P32' | 1 |
| P38' | pg-policy-provider-stores | daromadar-store-pg | W8 | 1.65 / 1.15 | P26, P35', P03, P05', P13' | 1 (with the P37' fallback) |
| P36' | mcp-server | daromadar-mcp | W9 | 1.3 / 1.85 | P28' | 0 |
| P37' | daemon-init-serve | daromadar-daemon | W9 | 2.75 / 2.4 | P30', P29', P32', P31, P19', P33', P38' | 0 |
| P39' | cli-client | daromadar-cli | W9 | 2.15 / 2.0 | P27' | 0 |
| P40' | scripted-cli | daromadar-providers, daromadar-cli | W9 | 2.15 / 0.5 | P24' | 0 |
| P41' | daemon-wiring | daromadar-daemon | W10 | 2.75 / 1.9 | P34a', P37', P35', P38', P36', P31, P24', P15', P12, P27' | 0 |
| P42' | cli-offline-harness | daromadar-cli, xtask | W10 | 1.85 / 1.6 | P36', P37', P39', P40' | 0 |
| P34b | replay-matrix | daromadar-runtime | W10 | 0 / 2.4 | P34a' | 1 |
| P43' | audit-catalog | daromadar-audit | W10 | 0.2 / 1.2 | P02', P07', P26 | 1 |
| P45' | acceptance-live | daromadar-cli | W11 | 0 / 4.65 | P41', P42', P40'; OQ1 | 0 |
| P46' | crash-matrix | daromadar-cli | W11 | 0 / 3.0 | P41', P42', P40', P34a' | 0 |
| F1 | probe-followup | as the results need | W11 | under 1.0 | Z1 results, P36' | — |
| D1 | docs-m2 | `docs/` only | close | Markdown | every package, P45' and P46' landed | — |

Totals of the 46 build packages: about 82.35k source, 92.5k tests, 174.85k in all (RESOLUTIONS §1.5 added about
0.35k source and 1.0k tests). F1 and D1 are not counted.

### 3.3 Package entries

Each entry: crates and content, inputs, what to read completely (beyond §3.1's base reading), tests, SEC rows, done.
File lists are PLAN-v2 §6's for the same package unless the entry adds modules.

#### Wave 0

**P01 types** (W0; 1.6 / 2.0)
- Crates: `daromadar-types` (`dispatch`, new `auth_mac`, `taint`, `testdata/auth_mac/`); `zaamin-core` (red-team
  modules only); `xtask` (`invariants`, `sql_lint`).
- Content: as PLAN-v2 P01: `AttemptGate`, `GateState`, `GateClosed`; `CanaryTokens`, `CanaryEndpoint`,
  `CanaryGuard`, `CanaryUnavailable`; `AuthenticatedTurn.trace`; the three `auth_mac` row digests and vectors (S1);
  `cargo xtask invariants` checks 1 to 4 of spec 11 §10.3 with `--milestone` and `--listed`, around the existing
  probe part; `check_regex_bounds_within_re_dupmax` over `crates/*/migrations/*.sql`.
- Inputs: `main` after E2 and E4.
- Read: spec 00 §10, §15.1, §15.2, §15.5; spec 13 §6.10, §6.11; spec 16 §4.1, §4.2a; spec 01 §5.1, §5.2, §5.6.
- Tests: the PLAN-v2 P01 list.
- SEC: TNT-01, NET-12, APR-02, EFF-04, EFF-05 (zaamin part); DSP-03's existing tests stay green.
- Done: plain `cargo xtask invariants` exits 0 and lists the M2 rows without a test as pending; `--milestone M2`
  exits 1 and names each M2 row whose test is missing and each of PC-4, PC-8, PC-9 and PR-16-08 while pending
  (CRITIC-v2 §4.4); it reads the 50 M2 rows of `redteam.toml` after E4 and finds test names literally in `redteam`
  modules.

**P02' api-audit** (W0; 1.95 / 0.45)
- Crates: `daromadar-audit` (`lib`, `event`, `payloads/*`, `checkpoint_types`, `log`, `error`); `daromadar-otel`
  (`lib`, `outbox`, `setup` with the local log layers only; the crate stays inactive in `crates.rs`).
- Content: spec 08 §3.4 types and the whole §10 trait, `purge_payload` and `PurgeReason` included (§3.1, R35). Typed
  variants for the events the cut emits: all of spec 08 §4.1, §4.3 and §4.6; the M2 rows of §4.2 and §4.4 (not
  `provider.aux_lockdown_violation`, `session.resume_failed`, `provider.failover`, `context.compacted`,
  `control.mac_rekeyed`); `data.redacted`, `api.token_issued`, `auth.mac_invalid`, `daemon.started`, `daemon.stopped`,
  `audit.chain_created`, `audit.checkpoint_written`, `audit.checkpoint_signed` (contract case 8), `audit.payload_purged`
  (`purge_payload`, contract case 9; R35), `audit.head_mismatch`, `audit.verification_failed`. The agent confirms each
  against its emitter in specs 05, 07, 12 and 13 and lists the final set in its report; P43' snapshots exactly that set.
  `EVENT_TYPES` lists every §4 row (R28). `Checkpoint`, `CheckpointSig` and the checkpoint `digest` encoder.
  `OutboxRecord`, `AnalyticsTable`. `daromadar_otel::setup::init` with only the local layers of spec 08 §11 "By
  milestone" (fourth check): the JSON file layer over a writer the daemon passes (spec 10 §12's size-based writer in
  the daemon's `system` module) and the human stderr layer, at `log.level`; no exporter, no `tracing_opentelemetry`
  layer, no log bridge; it returns only the guard, whose `shutdown` returns `Ok(())` at once. P37' calls it in
  `serve` step 4.
- Inputs: `main`.
- Read: spec 08 §3, §4, §5.5, §7.1, §9.1, §10, §11 (with "By milestone"), §15.1; spec 10 §9.2 `[log]`, §12; spec 13
  §6.6, §6.7.
- Tests: the PLAN-v2 P02 list without `sig_msg`; vectors A6 and A7 byte-exact (R27); `EVENT_TYPES` sorted, unique
  and equal to the set of §4 rows (R28); `setup` writes JSON lines to an in-memory writer and filters by level, and
  `TelemetryGuard::shutdown` returns at once.
- SEC: none.
- Done: an emitter can build every M2 event with typed fields; `EVENT_TYPES` equals the §4 rows.

**P03 api-policy** (W0; 2.15 / 2.0)
- Crate: `daromadar-policy` (vocabulary, request, grants, matches, approval view, budget, versions, errors, facts,
  `mem/*`, `contract/*`).
- Content: as PLAN-v2 P03. The mem `BudgetStore` includes `reset_error_breaker` with its `budget.breaker_reset` fact
  (R4 relies on it). `settle_orphans` takes `cfg: &BudgetConfig` (spec 07 §12.3), and the mem `reconcile` and
  `settle_orphans` record the interim `budget.breaker_open {kind: run_tokens, value: tokens_used, limit: t}` in the
  call that first makes `tokens_used ≥ t` for the lowest soft threshold `t` (spec 07 §12.2, R36).
- Inputs: `main`.
- Read: spec 07 §1, §2, §4.1, §9.1, §9.5, §11, §12, §13.2, §15; spec 00 §15.5; spec 13 §6.2, §6.10; RESOLUTIONS
  R4, R36.
- Tests: the PLAN-v2 P03 list; `assert_budget_store_contract!` gains `soft_threshold_breaker_open_once` (spec 07
  Tests, R36).
- SEC: none.
- Done: the runtime mem store can delegate the three policy stores without stubs.

**P08' tools-api** (W0; 2.15 / 2.35)
- Crate: `daromadar-tools` (catalogue, schemas, registry, permit, parse, digest, ctx, error, outcome, services, text,
  `test_util`, `testdata/tools_list.json`, `testdata/args/**`).
- Content: as PLAN-v2 P08, plus the `ask_user` catalogue row (D4). Published schemas carry no `format` and no
  `propertyNames` (decision 7); `artifact_read.artifact_id` loses `format: uuid` (the handler still checks the UUID).
  `test_util`: handlers that answer ok, error, indeterminate, hold until released (with a selectable tool class for
  the SEC-EFF-05 variants), panic, and ask a question. The scrubber re-exports move to P15'.
- Inputs: `main`.
- Read: spec 16 §1, §3.2 (the `SERVER_INSTRUCTIONS` text), §5, §6.6 (the constants in `text`), §7.1 to §7.3, §7.5,
  §10; spec 07 §4.2, §4.4.
- Tests: the PLAN-v2 P08 list, with `catalog_has_30_tools_in_table_order` at M2's count (spec 16 §5.3: three tools,
  four with `dev-tools` and `[dev] tools = true`); without `call_digest_url_normalised_host_and_port` (`m5-egress`),
  `rebind_with_changed_document_id_gives_binding_changed`, `browser_secret_binding_ancestors_top_first` and
  `workspace_and_browser_handlers_pass_ctx_holder` (`m5-browser`; spec 11 §3.4 "Placed later").
- SEC: DSP-01, DSP-02, APR-07.
- Done: the dispatcher can parse, bind, digest and execute through a permit with the `test_util` handlers; the
  goldens hold no `format` and no `propertyNames`.

#### Wave 1

**P04' pg-schema** (W1; 2.95 / 1.5)
- Crates: `daromadar-store-pg` (the nine migrations verbatim from spec 13 §6.1 to §6.9, `sql/{bootstrap, grants,
  snapshot}.sql`, migrator, bootstrap, grants, exports, `tests/support/mod.rs`, integration tests,
  `testdata/schema.snapshot`); `xtask` (`schema_snapshot`).
- Content: as PLAN-v2 P04, with R22 instead of S7: the test `migrate_from_empty_matches_snapshot` always writes the
  actual dump to `concat!(env!("CARGO_TARGET_TMPDIR"), "/schema.snapshot.actual")`; `cargo xtask schema-snapshot
  [--check]` runs it with `DAROMADAR_IT_REQUIRED=1` and finds the target directory with `cargo metadata`; no new
  variable. Spec 11 §3.1 now cites the Cargo reference for `CARGO_TARGET_TMPDIR` (`<target dir>/tmp` while no
  `build.build-dir` is set).
  The template database (S41) and every test database get unique names (crate, process id, counter; retry on SQLSTATE
  42P04), and bootstrap tolerates roles that already exist, so parallel worktrees on one PostgreSQL server never
  collide.
- Inputs: `main`; E3 (PZ-13-6).
- Read: spec 13 §1 to §6, §15; spec 10 §5; spec 11 §3.1 (`schema-snapshot` row), §5.3, §5.4; spec 00 §11.5;
  RESOLUTIONS R22.
- Tests: the PLAN-v2 P04 list, plus the fixture-migration case of spec 11 Tests (a migration that changes a column
  without a regenerated snapshot fails `--check`; CRITIC-v2 §2.5).
- SEC: none.
- Done: `cargo xtask schema-snapshot --check` passes on PostgreSQL 18; every migration applies.

**P05' api-providers** (W1; 2.2 / 1.5)
- Crate: `daromadar-providers` (types, events, harness, ports, quota, state, router API, terms, reports).
- Content: as PLAN-v2 P05 without `ToolExposure::InProcess` and without resume filling; `ResumeContext` carries
  `resume_enabled` (R11); `Router::{new, route}` signatures only; `TERMS_QUOTE_SETS` and its digest.
- Inputs: P01.
- Read: spec 05 §1, §2, §3, §4.10 (report and baseline types), §4.11, §10, §12.1, §14.4, §15.1; spec 00 §15.3.
- Tests: the PLAN-v2 P05 list.
- SEC: none.
- Done: `MemProviderStateStore::apply_sync` decertifies under a caller's lock with one `ProviderAuditFact`.

**P06' api-runtime** (W1; 3.9 / 0.8)
- Crate: `daromadar-runtime` (store traits, records, inputs, enums, errors, mem state layout, contract skeleton,
  ledger table, crash seam, ports, config, errors, seams).
- Content: as PLAN-v2 P06 with the §3.1 sheet changes: `ControlStore` sub-traits per O4 (a), in the M2 shape of spec
  13 §12 "By milestone" (`MaintenanceStore` with `db_now_ms` and `schema_status` only; no `HousekeepingStore`,
  `ScheduleStore`, `SkillStore` or `VolumeTrustStore` at M2); `RuntimeError::NotResumable` (spec 12 §20);
  `ApprovalsPort` with the decision bus; `VaultStatus` port; all 21 `CrashPoint` variants and the fast-tier fake;
  `Emit {audit, outbox, notifications}` with no outbox producer.
- Inputs: P02', P03; the sheet entries of P05' and P07'. Starts in W1, lands after P05' and P07' and adapts to any
  change of theirs first.
- Read: spec 12 §1, §3.1, §3.2, §4.1, §5, §17, §18, §19, §20; spec 13 §7, §12, §13; spec 08 §4.3.
- Tests: the PLAN-v2 P06 list.
- SEC: none.
- Done: `m2-freeze` can be tagged.

**P07' audit-mem** (W1; 1.6 / 2.1)
- Crate: `daromadar-audit` (chain, heads, mem, after queue, config, contract, `testdata/golden/*.json`).
- Content: as PLAN-v2 P07, with `MemAuditLog::purge_payload` (spec 08 §9.1, R35) and without the acknowledge path
  (R13). Detection, the in-memory hold, the restart seed and spec 08 §6.4 rules 1 to 3 stay.
- Inputs: P02'.
- Read: spec 08 §5, §6.2 to §6.4, §9.1, §10, §19; RESOLUTIONS R13, R27, R35.
- Tests: vectors A1 to A5b and A10; seal and advance; `HeadTracker` rules 1 to 3 without the `AckError` cases;
  `assert_audit_log_contract!(MemAuditLog)` cases 1 to 10 (case 11 is P43'); case 9's store assertions here (the five
  purge columns, the redacted payload, `PayloadAlreadyTampered`, `prior_purge_seq`, the `(target_seq, scan_id)`
  repeat), its verify assertions added by P33' with the verifier; the failure hook.
- SEC: none.
- Done: the mem control store can apply `Emit.audit` inside its own lock through `MemAuditTx`.

#### Wave 2

**P09' mem-tenancy-runs** (W2; 1.75 / 1.65)
- Crate: `daromadar-runtime` (`store/mem/{tenancy, runs, transcript, maintenance}`, matching contract files).
- Content: as PLAN-v2 P09; `create_run` takes only `taint_source = None` (R15). Cases that need another group's
  methods go to P13'.
- Inputs: P06', P07', P01.
- Read: spec 13 §6.1, §6.3, §6.11, §7.3, §10.2, §10.3, §12, §13; spec 12 §3.3, §12, §18; spec 09 §3.1, §3.7;
  RESOLUTIONS R15.
- Tests: Appendix A of PLAN-v2 for the tenancy, runs and transcript groups, without `derived_run_inherits_taint`
  (`m4-runtime`) and without cross-group cases; literal `sec_tnt_02_*` and `sec_crd_04_*` tests in `redteam`.
- SEC: CRD-04 (F), TNT-02.
- Done: the single-group tenancy, run and transcript cases pass on `MemControlStore`.

**P10' mem-turns-questions** (W2; 1.65 / 1.35)
- Crate: `daromadar-runtime` (`store/mem/{turns, notifications, questions, artifacts}`, matching contract files).
- Content: as PLAN-v2 P10 without the `llm_turns` outbox row. Cross-group cases go to P13'.
- Inputs: P06', P07'.
- Read: spec 13 §6.3, §6.5, §7.2, §12, §13; spec 12 §4.1, §4.2, §8.1, §11.5, §18.
- Tests: Appendix A of PLAN-v2 for turns, notifications, questions and artifacts, without cross-group cases and
  without outbox assertions.
- SEC: none.
- Done: those single-group cases pass.

**P11' mem-ledger** (W2; 1.9 / 2.0)
- Crate: `daromadar-runtime` (`store/mem/{ledger, orphans, policy, force}`, matching contract files, the
  approval-decision digest builder).
- Content: as PLAN-v2 P11, plus the approval-decision.v1 digest builder of spec 12 §17.6 (CRITIC-v2 §1.5).
  Cross-group cases go to P13'.
- Inputs: P06', P07', P03.
- Read: spec 12 §5, §6.2, §7.5, §17.6; spec 13 §6.4, §6.10, §7.1, §9, §12, §13; spec 08 §6.4; spec 07 §11.5, §11.6.
- Tests: the PLAN-v2 P11 list without cross-group cases; `insert_call_request_scoped_ids_are_distinct` stays (R6);
  `control_row_digest_vectors` for approval-decision.v1.
- SEC: AUD-07.
- Done: every single-group ledger case passes on mem.

**P27' console-api** (W2; 2.15 / 2.4)
- Crate: `daromadar-console`.
- Content: as PLAN-v2 P27, plus `POST /api/v1/runs/{id}/answer` (D4), `POST /api/v1/runs/{id}/resume` (R4: 202
  `RunSummary`, 409 `not_resumable`), `RunDetail.open_question`, `RunDetail.wait` and `RunDetail.notifications`
  (newest 100, trust-labelled; R33); service traits with `answer` and `resume`.
- Inputs: `main`.
- Read: spec 09 §2, §3.7, §3.9, §6, §7, §11; spec 12 §3.3, §8.1; spec 14 INV-15, INV-22; RESOLUTIONS R4, R33.
- Tests: the PLAN-v2 P27 list; spec 09 46d (the answer endpoint part), 46o (resume half; the `--with-schedules` half
  moves to `m4-vault-wiring`); spec 09 test 54's `run_detail_wait_and_notifications` (the `RunDetail` part) and the
  API half of `refused_flags_name_their_milestone`: an `allow_for_run` or `always_allow_scoped` decision gets 422
  `decision_not_offered` with `details.milestone = "m4-policy"` (spec 09 §7.1, §7.2; owner decision 10, O8).
- SEC: none.
- Done: every endpoint the M2 CLI calls exists.

#### Wave 3

**P12 policy-engine** (W3; 2.2 / 2.25)
- Crate: `daromadar-policy` (schema, entities, context, engine, load, hash, sealed, re-evaluation, `cedar/*`).
- Content: as PLAN-v2 P12 without `reload`; step 2 of spec 07 §5.1 treats each `soft_run_tokens` threshold as hard
  (R29). Step 0: add `cedar-policy` and run `cargo deny check` and `cargo xtask dag` on the resolved tree; a banned
  transitive crate stops the package (spec 00 change first).
  The `chrono` that cedar-policy 4.15.0 always brings in fails step 0 until OQ4's answer is on `main` (spec 00's
  open question on cedar-policy and `chrono`); do not start P12 before then. `load` refuses `preset = "strict"`,
  `overrides` and `cedar_files` with `UntilM4Policy` (spec 07 §6.1, §8.3); `needs_step_up` has its `DevEffect` arm
  (spec 07 §10.3).
- Inputs: P03; E3 (PZ-07-1, PZ-07-4); OQ4 answered and on `main`.
- Read: spec 07 §1 to §5, §6.1, §8, §9.3, §9.5, §10.3, §12.2, §13.4, §15; spec 00's open questions; RESOLUTIONS R29;
  the results of PZ-07-1 to PZ-07-4.
- Tests: the PLAN-v2 P12 list without L2, L1, E4's raw-file case, E1 row 18 and S2's `strict` half (all `m4-policy`,
  spec 07 Tests placement), with S3's `dev_effect` step-up case; E4 and E1 row 2 at M2, their erroring forbid built
  by a crate-internal `#[cfg(test)]` constructor from Cedar text (spec 07 Tests placement); `until_m4_policy_refusals`;
  the tool-call half of `soft_threshold_acts_as_hard_until_m4_policy`.
- SEC: none.
- Done: the daemon can build a `PolicyEngine` from a stored version.

**P13' mem-approvals-cancel** (W3; 1.6 / 3.0)
- Crate: `daromadar-runtime` (`store/mem/{approvals, cancel, abandon}`, `provider_facts`, matching contract files).
- Content: as PLAN-v2 P13, plus every cross-group case of P09' to P11' (CRITIC-v2 §1.1) and the spec 12 §18 cases
  `waiting_status_requires_wait_ref`, `recheck_basis_stale_writes_nothing`,
  `run_fence_refuses_insert_approval_and_allow`, `admitting_cas_fenced_by_cancel`, `cancel_closes_allowed_rows`,
  `end_turn_stores_step_result` (CRITIC-v2 §2.1); the spec 05 "Audit strings" test (S36).
- Inputs: P09', P10', P11', P05'.
- Read: spec 12 §7, §8.1, §16, §18; spec 13 §6.4, §7, §9.1, §12, §13; spec 05 §10.3, §16.
- Tests: as above, without the outbox assertions of RESOLUTIONS §2 row 60.
- SEC: none.
- Done: `assert_control_store_contract!(MemControlStore::new_for_tests)` runs every M2 case.

**P15' tools-results** (W3; 1.65 / 3.1)
- Crate: `daromadar-tools` (result, shape, spill, untrusted, scrub, render, fixed texts, config, handlers
  `ask_user`, `notify_user`, `artifact_read`, `dev_effect_append`, `mem_artifacts`, goldens).
- Content: as PLAN-v2 P15, plus the `ask_user` handler, the tijori scrubber re-exports, and every `[tools]` key of
  spec 16 §10 parsed and validated from M2 (R16). `max_result_chars` default 45 000.
- Inputs: P08'; E5 (`tijori_core::Scrubber`).
- Read: spec 16 §6, §9.7, §9.8, §10; spec 04 §12; spec 12 §8.1.
- Tests: the PLAN-v2 P15 list; the `ask_user` handler cases; `outnode_strings_scrubbed_before_spill` with a test
  scrub pattern (R16); the `daromadar-tools::config` cases, among them
  `workspace_exec_max_timeout_at_or_above_backstop_rejected` and `http_max_timeout_at_or_above_backstop_rejected`.
- SEC: INJ-09 (tools half).
- Done: no default, template or acceptance config of M2 sets `max_result_chars` above 45 000; only the boot-rejection
  test `max_result_chars_over_50000_rejected_at_boot` uses a larger value.

**P16 providers-cli** (W3; 2.7 / 1.6)
- Crate: `daromadar-providers` (`cli/*`, `system`, `fakes/*`).
- Content: as PLAN-v2 P16, including `TurnDir::ensure_dir`, which `init` uses for the profile directories (R1).
- Inputs: P05'.
- Read: spec 05 §3.2, §4.1 to §4.9, decision 81; spec 00 §5, §13.
- Tests: the PLAN-v2 P16 list.
- SEC: none (its spawn paths feed SEC-VND-02 in P31).
- Done: a fake CLI can be spawned, framed, stopped and reaped on the fakes and on the real `system` module.

#### Wave 4

**P14' dispatch-core** (W4; 2.0 / 2.8)
- Crate: `daromadar-runtime` (`registry/*`, `credentials`, `dispatch/{hold, limits, duplicates, join}`).
- Content: as PLAN-v2 P14. It waits for P13' and P15' (CRITIC-v2 §1.2).
- Inputs: P09' to P11', P13', P15', P01.
- Read: spec 12 §6.1, §6.2, §11.5; spec 16 §4.2, §4.3, §6.8, §7.4; spec 05 §4.6a; RESOLUTIONS R6, R24.
- Tests: the PLAN-v2 P14 list (`ended_attempt_token_rejected` is one of C17's fast tests, R24).
- SEC: EFF-03 (runtime half, cases (b) to (i); (b) with a fake MCP client that sends no per-call id; case (a) at
  `m6-router`, R6).
- Done: the duplicate matrix passes with policy, approval, grant, budget and handler fakes that panic if called.

**P18' context** (W4; 1.65 / 1.9)
- Crate: `daromadar-runtime` (`context/*`, `system_rules_v1.txt`, `transcript`, `sessions`).
- Content: spec 12 §11 without §11.6, §12, and §13 for replay only: no parent listing, no `LlmTurnRow`; the
  `ended_cleanly` rule kept (R12); condition 0 of the resume verdict honoured.
- Inputs: P09', P10', P08', P15', P05'.
- Read: spec 12 §11.1 to §11.5, §12, §13; spec 16 §3.2 (the instructions twin), §6.3; spec 05 §4.11; RESOLUTIONS
  R11, R12.
- Tests: the context, sessions and taint suites of PLAN-v2 Appendix B, without
  `late_parent_result_taints_child_before_prompt`, `cancelled_parent_owed_calls_in_child_prompt`,
  `derived_run_inherits_taint` (`m4-runtime`), the child-run parts of `failed_turn_not_in_history` and
  `turn_input_holds_no_result_text`, `abandoned_api_effect_reported_after_paused_attempt` and the API-call case of
  `terminal_mcp_result_owes_until_proven` (`m6-router`), the five resume tests of RESOLUTIONS §2 row 19 (M2b) and
  `llm_turns_purpose_values` (`m4-telemetry`). Kept: `end_turn_writes_run_vendor_session`,
  `no_vendor_session_replays_without_verdict`, `ended_cleanly_false_after_recovery_or_interrupt`,
  `ended_cleanly_never_raised_by_runtime`.
- SEC: INJ-06, INJ-09 (runtime half).
- Done: `ContextAssembler` is the real one, not the P06' fake.

**P19' policy-compiler** (W4; 1.75 / 1.55)
- Crate: `daromadar-policy` (compile, presets, guardrails, decision grants, summarize, deny text, breaker).
- Content: as PLAN-v2 P19 without `reload`; `check_turn_start` returns `Deny`, never `NeedsApproval`, when a soft
  threshold is met (R29).
- Inputs: P12.
- Read: spec 07 §6.1 to §6.4, §7.1, §7.2, §8, §11.3, §11.4, §12.1, §12.2, §12.6, §13.2, §13.6; RESOLUTIONS R29.
- Tests: spec 07 G1, G4 to G6, A1 to A4, B1 and B3 to B7 (B2 to `m4-policy`); the turn-start half of
  `soft_threshold_acts_as_hard_until_m4_policy`; the `balanced` and guardrail snapshots (the `strict` snapshot,
  C3 and C2's override cases at `m4-policy`, spec 07 Tests placement).
- SEC: none.
- Done: `init`'s `policy.toml` (`balanced`) compiles to the built-in hash (S38).

**P20' claude-stream** (W4; 1.5 / 2.05)
- Crate: `daromadar-providers` (`cli/claude/{stream, refusal, result, usage, rate_limits}`, `usage`,
  `testdata/golden/claude/`).
- Content: as PLAN-v2 P20 without resume deltas; the mapping of `claude_error_result_before_init_session.jsonl` to
  `SessionUnavailable` stays (R5). Fixtures only from the committed, scrubbed files under `crates/*/testdata/`.
- Inputs: P16, P05'.
- Read: spec 05 §5.5 (rule 5), §5.6, §9.2, §10.2, §17; spec 11 §9; RESOLUTIONS R5.
- Tests: the PLAN-v2 P20 list without the PC-7 resume-delta case and `claude_resume_cumulative_usage` (M2b).
- SEC: INJ-11 (provider half).
- Done: every PC-* capture parses to its expected event sequence.

#### Wave 5

**P17' dispatch-pipeline** (W5; 1.85 / 2.8)
- Crate: `daromadar-runtime` (`dispatch/{mod, steps, binding, outcome, hints}`).
- Content: as PLAN-v2 P17 without spans: steps 1 to 6 and 8, step 7 through `ApprovalsPort`, `impl PolicyPort for
  PolicyEngine`, the step 4c audit hold, `TurnSignal`, commit hints, its crash points.
- Inputs: P13', P14', P15', P03, P12.
- Read: spec 12 §6.2, §7.5, §17.6; spec 07 §5, §13.4; spec 16 §6.7, §7.4, §8.2.
- Tests: the PLAN-v2 P17 list without the two `ask_user` tests (to P22'); plus spec 16
  `cancel_between_allowed_and_executing_mints_no_permit`, `cancel_after_executing_marker_does_not_abort_effect` and
  `identical_sibling_call_not_covered_by_once_grant`, run here against the real dispatcher and the mem store
  (CRITIC-v2 §2.2, §2.3; spec 16's location note); spec 12 `audit_integrity_counts_as_policy_denied` (the audit hold
  and the breaker are M2 code; PLAN-v2 had placed it later).
- SEC: EFF-06 (variant A), LOCK-13 (dispatcher cases).
- Done: one or more tests per spec 12 §6.2 step pass (spec 11 §3.4 Exit).

**P24' claude-gate** (W5; 1.75 / 2.4)
- Crate: `daromadar-providers` (`cli/claude/{argv, env, files, input, gate, stop, resume, capabilities}`,
  `redteam/*`, snapshots).
- Content: as PLAN-v2 P24, with `resume_verdict` for condition 0 only (R11) and the end mapping of
  `SessionUnavailable` (R5). `mcp.json` still carries the generated `timeout`; no code or test relies on Claude
  honouring it.
- Inputs: P20', P16, P05', P01.
- Read: spec 05 §4.6, §4.6a, §4.7, §4.11, §5.1 to §5.5; spec 16 §4.4, §4.5; spec 14 INV-06, INV-07, R-01;
  RESOLUTIONS R5, R11.
- Tests: the PLAN-v2 P24 list without resume conditions 1 to 9, the idle boundary and the `--resume` argv snapshot
  (M2b); plus condition 0 for `sessions.resume = false` and for a provider with `resume = false`.
- SEC: LOCK-01, LOCK-05, LOCK-06, LOCK-13 (provider half), VND-01, CRD-01, CRD-03, EFF-07 (provider half).
- Done: the Claude harness runs a scripted turn end to end on the fakes.

**P26 pg-core-audit** (W5; 1.25 / 2.85)
- Crate: `daromadar-store-pg` (pool, tx, locks, notify, codec, audit, audit log; integration tests for audit,
  privileges, constraints, triggers).
- Content: as PLAN-v2 P26; `PgAuditLog` implements the whole trait with checkpoint storage, `purge_payload` included
  (spec 08 §9.1 in one transaction: the guarded five-column update of spec 13's `audit_payloads` and the
  `audit.payload_purged` append; R35).
- Inputs: P04', P07', P06', P03, P05'.
- Read: spec 13 §6.6, §8, §9; spec 08 §5, §6.1, §6.3, §6.4, §7.4, §9.1, §10; RESOLUTIONS R27, R35.
- Tests: the PLAN-v2 P26 list; contract cases 1 to 10 on pg (case 9's verify half arrives with P33', and the lead
  runs the pg contract again when P33' lands); the integration test "golden vectors A1 to A7 reproduced by
  `PgAuditLog`" (R27).
- SEC: none.
- Done: a chain written by `PgAuditLog` is byte-identical to the same chain from `MemAuditLog`.

**P30' daemon-base** (W5; 2.55 / 2.5)
- Crate: `daromadar-daemon` (config, dev guard, exit codes, auth, control MAC, crash, migrate, `system/*`,
  `redteam/crd`).
- Content: as PLAN-v2 P30, plus: config refusals of `mcp.sse_keep_alive`, `mcp.progress_interval` (M2b) and
  `audit.checkpoint_mirror_dir` (R3); the dev build guard with the `<data>/dev/` dimension (R10); the release boot
  refusal of R8 as a pure function over build kind, key availability, compiled hash and built-in hash (P37' calls
  it); the permissions message naming the path, the fix and `daromadar doctor --fix` labelled "planned (available
  from milestone M7)" (R21); `SealedControlMacKey` and `DevControlMacKey` (O3 (a)); in a dev build the permission
  check also covers `<data>/dev/` and `<data>/dev/control-mac.key` (spec 09 §10 step 2); the `auth.rows` failure text
  labels `init --reset-password --rotate-token` as planned (spec 10 §8.1).
- Inputs: P04', P09', P27', P19'.
- Read: spec 09 §3.1, §3.7, §9.2, §10, §11; spec 10 §5.2, §5.4, §7.3, §9; spec 00 §3.4, §11.6; spec 16 §10; spec 08
  §19; spec 07 §9.5; RESOLUTIONS R3, R8, R10, R21.
- Tests: the PLAN-v2 P30 list; the guard table with the `<data>/dev/` dimension; each refused key; the R8 refusal
  table; the R21 message as spec 09 test 54's `unsafe_permissions_message_labels_doctor_planned`.
- SEC: CRD-02 (serve half).
- Done: `serve` refuses a bad `<data>` layout with exit 78 naming the path. If the package passes about 5.3k lines,
  the R8 refusal table moves to P37'.

#### Wave 6

**P21' approvals** (W6; 1.85 / 2.9)
- Crate: `daromadar-runtime` (`approvals/*`, `dispatch/step7`, `exec`).
- Content: as PLAN-v2 P21: spec 12 §7 with the inline wait, decision MAC sign and verify, `execute_stored_intent`,
  step 7, its crash points.
- Inputs: P17', P13', P19'.
- Read: spec 12 §7, §17.6; spec 07 §11.3, §11.4, §13; spec 16 §6.6, §7.4, §8.2.
- Tests: the PLAN-v2 P21 list; the integrity tests that need exec or inline (`audit_mismatch_blocks_approved_effect_exec`,
  `approval_mac_tampered_fails_reeval_blocked`, `inline_approval_mac_not_valid_denied_policy_recheck`,
  `decide_allow_while_sealed_refused_deny_allowed`, `effect_marker_refused_on_detecting_tx_fails_reeval_blocked`,
  `blocked_by_per_7_5_step`; CRITIC-v2 §1.5); spec 16 `approved_inline_binding_changed_is_denied_policy_recheck`,
  `approved_post_turn_binding_changed_is_failed`,
  `recheck_basis_stale_retries_then_inline_allowed_failed_reeval_blocked`,
  `recheck_basis_stale_retries_then_post_turn_failed_reeval_blocked`,
  `inline_once_grant_consumption_failure_is_allowed_failed_grant_unavailable` and
  `cancel_during_inline_approval_keeps_pending_approval`, against the real dispatcher (spec 16's location note).
- SEC: APR-01, APR-04, APR-09.
- Done: an inline `AllowOnce` executes once in the turn, and a parked one executes once in `exec:{id}`.

**P22' questions-integrity** (W6; 1.1 / 1.6)
- Crate: `daromadar-runtime` (`questions`, `interaction`, `integrity`, `resume`).
- Content: `InteractionService::{ask, notify}`, `QuestionService::answer`, the sealed pause, `AfterAnswerCommit`,
  `verify_control_rows` (returns `Verified` for runs without skill or schedule), and `RunService::resume` as a
  function P25' assembles into `RunService` (R4: `NotResumable` unless `waiting_user` on `resume:*`; commit
  `reset_error_breaker` first, then resolve the promise). No owner notes.
- Inputs: P17', P10'.
- Read: spec 12 §3.3, §8, §9.1, §17.6; spec 07 §12.6; spec 16 §9.7; RESOLUTIONS R4.
- Tests: the questions suite of PLAN-v2 P22 without `approved_question_after_turn_is_awaited` and
  `answer_timeout_emits_question_expired` (to P25'); the remaining integrity cases (`audit_mismatch_denies_effect_only`,
  `audit_hold_checked_before_policy_evaluation`, `row_digests_use_spec13_domains`,
  `run_without_skill_or_schedule_never_touches_vault`) without `acknowledged_mismatch_reenables_effects`
  (`m4-telemetry`); `ask_user_commits_executing_and_is_never_aborted` and
  `record_question_error_repeated_until_definite` with the real `ask_user` handler; spec 12
  `run_service_resume` (every other status and wait key; reset before resolve; a repeat after a crash between them).
- SEC: none.
- Done: one question per turn and questions after the turn behave as spec 12 §8.1 says.

**P23' turn-attempt** (W6; 1.9 / 1.7)
- Crate: `daromadar-runtime` (`turn/*`, `sink`, `testkit/scripted_harness` under `#[cfg(test)]`).
- Content: as PLAN-v2 P23 with the MCP path of `ScriptedHarness` only.
- Inputs: P17', P18', P05'.
- Read: spec 12 §4, §10.1, §11.5, §17.3; spec 05 §3.1, §4.6a, §4.9; spec 16 §4.3.
- Tests: the PLAN-v2 P23 list without `api_and_mcp_paths_same_rows` (`m6-router`) and without the seven tests that
  need P21', P22' or P25' (`error_result_before_init_retries_replay`, `missing_init_evidence_is_no_violation`,
  `no_same_provider_retry_before_init_passed`, `refusal_seen_fails_run_whatever_class`,
  `end_of_turn_waits_for_unstarted_calls`, `call_pauses_attempt_before_spawned_event`,
  `refusal_outranks_pending_approval_and_question`; all to P25', CRITIC-v2 §1.4).
- SEC: EFF-07 (runtime interleavings), LOCK-13 (attempt cases), INJ-11 (runtime half), CRD-05 (token half and
  `on_turn_end`).
- Done: an attempt closes its gate before every stop signal and owes the receipts spec 12 §11.5 lists.

**P29' pg-control-a** (W6; 2.95 / 1.0)
- Crate: `daromadar-store-pg` (`control/{tenancy, runs, transcript, turns, notifications, questions, artifacts,
  maintenance}`, codecs, the S43 row-inspection and tamper helper under `test-util`).
- Content: as PLAN-v2 P29. Cross-group cases go to P35'.
- Inputs: P26, P09', P10', P01.
- Read: spec 13 §6.1, §6.3, §6.5, §8, §9, §12, §13.
- Tests: the single-group cases of those groups on PostgreSQL, the auth-row case included;
  `message_seq_concurrent_gapless`; `pause_race_first_wins`; literal `sec_crd_04_*` in
  `tests/integration/redteam/crd.rs`.
- SEC: CRD-04 (I), TNT-02 (pg).
- Done: those cases pass on PostgreSQL 18.

#### Wave 7

**P25' workflow** (W7; 1.8 / 2.9)
- Crate: `daromadar-runtime` (`workflow/*`, `runs`, `lifecycle`).
- Content: spec 12 §9 and §9.1 `agent_run` version 1 (full step sequence), `call!`, the `on_provider_error` table
  with single-provider routes (a `Reroute` excludes the only provider, then `NoEligibleProvider`) and the
  `SessionUnavailable` row (R5); `RunService::{start, cancel, resume}` and the terminal transaction; its crash points.
- Inputs: P21', P22', P23', P18'.
- Read: spec 12 §3, §9, §9.1, §16; spec 01 §4, §5, §6; spec 05 §12.3, §4.11; RESOLUTIONS R4, R5, R30.
- Tests: the workflow suite of PLAN-v2 Appendix B without `quota_reroute_replays_transcript`,
  `transient_backoff_then_reroute`, `failover_emits_provider_failover` and the reroute half of
  `lockdown_violation_settles_approvals_then_reroutes` (`m6-router`), and without `owner_note_delivered_next_turn`
  (`m7-console`); plus the seven tests from P23' and the two from P22'; `call_factory_reinvocable`;
  `run_ended_called_on_cancel_and_finish`. If it passes about 5k lines, the overflow goes to P34b (CRITIC-v2 §3.1).
- SEC: none (LOCK-13 case (h) runtime retry is asserted here through spec 12's tests).
- Done: a run completes, pauses, resumes after approval, waits on a question and fails as spec 12 §9.1 says, on
  `MemJournal`.

**P31 claude-cert** (W7; 1.9 / 2.8)
- Crate: `daromadar-providers` (`cli/claude/{login, health}`, `certify`, `enroll`, `redteam/vnd`).
- Content: as PLAN-v2 P31: login status, certification, the Sonnet canary (O6 (a)); the terms check counts as done
  only while `terms_digest` equals the digest of the shipped `TERMS_QUOTE_SETS` entry (R1, R19); the login command
  text of spec 05 §14.5 step 3, built in `cli/claude/login` beside the command `providers login` will spawn, which
  P37' prints (R38); spec 05's claude `live` module in this crate's integration target (`tests/integration/live/`),
  written and compiled with `--all-features` now, run at M8 (R38).
- Inputs: P24', P05', P01.
- Read: spec 05 §4.10, §14.1, §14.4, §14.5, §15.1, Tests (live tier); spec 16 §4.2a; spec 14 INV-06, INV-07;
  RESOLUTIONS R1, R19, R31, R38.
- Tests: the PLAN-v2 P31 list without the profile-lock and terms cases that run `providers login` or the `terms-ack`
  route (`m6-router`); the digest-mismatch case; the providers half of spec 05's interim enrollment cases (the
  command snapshot with quoted paths, a `'` inside a path, the `env` form, no `export`, `--console` for `api_key`,
  `claude` when nothing resolves).
- SEC: LOCK-07, VND-02 (M2 scope of R31: every spawn and the `claude auth status` call, with a recording
  filesystem fake; `init`'s profile directories belong to P37'), VND-03.
- Done: a due canary certifies a fresh profile on the fakes and persists the certified pair.

**P32' providers-routing** (W7; 0.7 / 0.85)
- Crate: `daromadar-providers` (`routing`, `router`).
- Content: the claude-only `routing.toml` schema, the pure `decide()`, `Router::route`. Claude's `resume` defaults
  to false; `resume = true` is a validation error naming M2b (R11); another provider id or kind is a validation
  error naming M6; `auth = "oauth_token"` is refused until M4.
- Inputs: P05'.
- Read: spec 05 §4.11, §11, §12.1, §12.2; RESOLUTIONS R11.
- Tests: routing validation; the single-provider Router rows (`WaitUntil`, `WaitForLogin`, each claude `SkipReason`,
  `TermsNotAcknowledged`); `claude_resume_defaults_false_until_m2b`, `claude_resume_true_refused_until_m2b`. Not the
  multi-provider rows, sticky order, reserve, `Held`, `hold`, failover rows or the slow fuzz (`m6-router`).
- SEC: none.
- Done: the `routing.toml` that `init` writes parses and routes to `claude`.

**P35' pg-ledger-approvals** (W7; 2.0 / 1.45)
- Crate: `daromadar-store-pg` (`control/{ledger, approvals, cancel, abandon}`; integration tests control_b,
  concurrency, credentials, `redteam/eff`).
- Content: as PLAN-v2 P35, plus the cross-group cases of P29'. `abandon_after_stop_violation_decertifies` on pg goes
  to P38' (CRITIC-v2 §1.7).
- Inputs: P29', P11', P13', P14'.
- Read: spec 13 §6.4, §6.10, §7.1, §9, §12, §13; spec 12 §5, §7, §16, §18; spec 16 §4.3.
- Tests: the PLAN-v2 P35 list (`it_token_lookup_pg` is C17's pg test, R24).
- SEC: EFF-06 (store part), EFF-07 (I).
- Done: `assert_control_store_contract!(PgControlStore::connect_fresh)` passes except P38's groups.

#### Wave 8

**P28' mcp-perimeter** (W8; 1.45 / 2.1)
- Crate: `daromadar-mcp` (config, perimeter, guard, auth, canary, watch, metrics, `system`).
- Content: as PLAN-v2 P28 without the S13 span and counters; era detection refuses every legacy-era request with
  HTTP 400 and JSON-RPC -32600 and dispatches nothing (R14).
- Inputs: P01.
- Read: spec 16 §1, §2.1 to §2.4, §3.1, §3.4, §4.1 to §4.3, §8.1, §10; spec 09 §2; spec 14 INV-15; RESOLUTIONS R14.
- Tests: the PLAN-v2 P28 list; the `daromadar-mcp::config` cases; new `legacy_request_refused_400_32600` (an
  `initialize`, a `2025-11-25` header, no protocol version); `ended_turn_lookup_none_401` (C17, R24).
- SEC: NET-01, NET-02, NET-03, NET-04, NET-11.
- Done: a bad token gets 401, a foreign Origin 403 and a legacy request 400 through `oneshot`.

**P33' audit-verify** (W8; 1.7 / 2.05)
- Crate: `daromadar-audit` (`checkpoint`, `verify/*`, `report`, the checkpoint writer).
- Content: the verifier of spec 08 §8.2 for unsigned checkpoints with R2's rules: K empty, no `keys.jsonl` read;
  a signed line or row is `CHECKPOINT_KEY_UNKNOWN`; `VerifyReport.unsigned_anchor` and `db_only_tail`; the text
  form; `UNSIGNED_CHECKPOINT` one warning per chain; the 1,000-finding cap never changes the exit code; the exit-12
  rules. The purge checks of spec 08 §8.2 step 4 in full (R35). The checkpoint
  writer and cadence of §7.3 and §7.4 (file line first, then the row and `audit.checkpoint_written`), the
  `CheckpointFileStore` port, `MemCheckpointStore`, startup reconciliation of file lines. No signer.
- Inputs: P07', P02'.
- Read: spec 08 §3.4, §7, §8, §9.1, §19; RESOLUTIONS R2, R3, R27, R28, R35.
- Tests: the M2 part of spec 08's verifier fast list; `verify_unsigned_checkpoints_without_keys_exit_0`,
  `verify_signed_line_before_signing_is_key_unknown`, `unsigned_checkpoint_warning_aggregated`; the verifier
  proptest; non-detection of a tail rewrite; cadence and startup reconciliation; literal `sec_aud_01_*` to
  `sec_aud_04_*` in `redteam`. SEC-AUD-03: a consistent rewrite at or before seq N gives `CHECKPOINT_HASH_MISMATCH`
  at #k, exit 9. SEC-AUD-04: a rewrite after #k is not detected, exit 0, `db_only_tail = (N+1, head)`,
  `unanchored_tail = (1, head)`, warnings `NO_CHECKPOINT` and `UNSIGNED_CHECKPOINT`. Spec 08's "Purge" verifier
  cases, and the verify assertions of contract case 9 added to the shared macro (R35).
- SEC: AUD-01, AUD-02, AUD-03, AUD-04.
- Done: `audit verify` runs offline on a chain with unsigned checkpoints and no key file and exits 0 with warnings.

**P34a' recovery** (W8; 1.8 / 1.6)
- Crate: `daromadar-runtime` (`recovery`, `reconciler`, `shutdown`, `builder`, `route_port`).
- Content: as PLAN-v2 P34's recovery half: spec 12 §10.1 and §10.3 (the startup pass before the MCP listener, the
  periodic pass, orphan repair, the scratch sweep, `drain_calls`), the builder, `impl RoutePort for Router`. The
  reconciler resolves `provider:{n}` waits whose route would now succeed (R19).
- Inputs: P25', P32'.
- Read: spec 12 §10, §16, §17.3, §17.5; spec 05 §12.1; RESOLUTIONS R19, R24, R30.
- Tests: the termination and reconciler suite of PLAN-v2 Appendix B (without `reconciler_expires_stale_egress_cards`,
  `followup_with_deleted_parent_starts_without_parent` and the M5 cases); the three credentials tests PLAN-v2 put in
  P34; C18's fast test; `budget_rejected_ends_attempt_not_started`, `max_turns_counts_turn_after_crash_once`.
- SEC: EFF-05 (C20 repair), EFF-06 (variants B and C).
- Done: the reconciler and recovery suites pass in the fast tier.

**P38' pg-policy-provider-stores** (W8; 1.65 / 1.15)
- Crate: `daromadar-store-pg` (grants, budget, versions, provider state; integration tests).
- Content: as PLAN-v2 P38, including the provider-profile write of the terms columns with its
  `provider.terms_acknowledged` event in `save_profile`'s transaction (R1), `abandon_after_stop_violation_decertifies`
  on pg without its outbox assertion, and the pg `BudgetStore`'s interim soft-threshold `budget.breaker_open` in
  `reconcile` and `settle_orphans` (R36).
- Inputs: P26, P35', P03, P05', P13'.
- Read: spec 07 §9.1, §9.5, §11.5, §11.6, §12.2, §12.3; spec 05 §10, §14.4, §14.5; spec 13 §6.2, §6.10, §9, §12,
  §14; RESOLUTIONS R1, R36.
- Tests: the PLAN-v2 P38 list; `soft_threshold_breaker_open_once` on pg (R36).
- SEC: none.
- Done: both contract macros pass on PostgreSQL 18; CI shows them on 16.

#### Wave 9

**P36' mcp-server** (W9; 1.3 / 1.85)
- Crate: `daromadar-mcp` (modern era, `rmcp_server`, backend, encode, inflight, deadline, replay harness).
- Content: as PLAN-v2 P36 for the modern era (2026-07-28) and JSON responses only.
- Inputs: P28'.
- Read: spec 16 §2.4, §2.5, §3.1, §3.3, §3.4, §5.3, §6.1, §7.4, §8, §13; RESOLUTIONS R14.
- Tests: the Eras, Calls and modes, vendor call id and Cancellation lists of spec 16 without the legacy and SSE
  tests of RESOLUTIONS §2 rows 36 to 41; `modern_disconnect_cancels` (JSON half); `waiting_gate_serves_discover_and_list`;
  the seven modern `claude-2.1.332` replays (`destructive-dropped`, `destructive-sigterm`, `echo`, `forbidden-403`,
  `sigint`, `sigterm-repeat`, `unauthorized-401`) and the modern exchanges of `rmcp-3.12.0`;
  `canary_bearer_lists_and_never_dispatches` for every catalogue tool; `it_loopback_server_conformance` without its
  SSE, keep-alive and legacy fixtures; slow `fuzz_perimeter_random_bodies_no_panic`.
- SEC: DSP-05, EFF-03 (mcp half), LOCK-13 (mcp half).
- Done: every modern PM-1 request sequence replays through `oneshot`.

**P37' daemon-init-serve** (W9; 2.75 / 2.4)
- Crate: `daromadar-daemon` (`serve`, `signals`, `health`, `startup_checks`, `log`, `offline/{init, steps,
  templates, audit_verify, running}`, `FsCheckpointStore`, `test_util` re-export of the S43 helper).
- Content: as PLAN-v2 P37, plus: `init` creates `<data>/checkpoints/audit/` and the profile directories, takes the
  offline terms step under `daemon.lock` (exit 6 while `serve` holds it) with `load_profile`, then one
  `ProviderStateStore::save_profile` call that keeps every other column (spec 05 §14.5, decision 86), and prints the
  login command text that P31 builds (R1, R38); in a dev build step 6 also creates `<data>/dev/` and
  `<data>/dev/control-mac.key` (spec 10 §6); without an admin URL step 4 prints the bootstrap script itself (spec 10
  §6); the daemon's `StoresConfig` lists only `zaamin` and `daromadar` (spec 10 §5.2);
  the cut's templates (no `resume` key for claude); boot refusals of R8, R10 and R11; boot reads `claude auth
  status --json` (R19); SIGHUP as R9 says.
- Inputs: P30', P29', P32', P31, P19', P33', P38'. If P38' is late, the terms step is written against the
  `ProviderStateStore` trait and tested on the mem store, and P42' wires the pg store.
- Read: spec 09 §9.6, §10; spec 10 §6, §7.3; spec 05 §4.1, §4.3, §14.1, §14.4, §15.1; spec 08 §7.3, §7.4; spec 07
  §9.2, §9.5; RESOLUTIONS R1, R8, R9, R11, R19, R38.
- Tests: the PLAN-v2 P37 list; R1's tests (both directories 0700 and empty; done-detection by digest; a snapshot of
  the command: quoted paths, `env`, no `export`; a recording filesystem fake sees no read under
  `<data>/providers/`); one daemon test per SIGHUP case of R9 (unchanged, broken file, changed policy, changed
  routing: exit code, no admission after the signal, gates closed, no `unseal:*` wait key); spec 09 test 54's
  `serve_refuses_non_builtin_policy_in_release_build`, `sighup_interim` and
  `startup_reads_claude_login_before_self_test`; the daemon half of spec 05's interim enrollment cases.
- SEC: VND-02 (`init`'s profile directories, the `daromadar-daemon` part until `m6-router`: a recording
  `MemTurnDir` sees no read under `<data>/providers/` and no spawn of the vendor binary; spec 05 Tests, spec 14 §10).
- Done: `init` then `serve --check` succeed on a fresh database with no `ToolRegistry` built. If the package passes
  about 5.3k lines, its SIGHUP part moves to P41' (RESOLUTIONS §5).

**P39' cli-client** (W9; 2.15 / 2.0)
- Crate: `daromadar-cli` (main, lib, cli, client, token, render, sanitise, time, `commands/{ask, approve, runs,
  answer}`, `system/tls`).
- Content: as PLAN-v2 P39, plus `answer`, `runs cancel`, `runs resume` (exit 6 on `not_resumable`), the `runs show`
  lines of R4 and R33, and every flag of a later milestone refused with exit 2 naming it (spec 09 §9.3 as edited by
  E4).
- Inputs: P27'.
- Read: spec 09 §1, §7.3, §9.1 to §9.3; RESOLUTIONS R4, R33.
- Tests: spec 09 tests 39, 40, 40b, 41, 42, 43, 46d (CLI part), 46e, 46o (resume half), 47, 52, 53 for these
  commands; test 54's `run_detail_wait_and_notifications` (the `runs show` lines) and
  `refused_flags_name_their_milestone` (the CLI flags of `ask`, `approve`, `runs` and `audit verify`).
- SEC: none.
- Done: every M2 run command works against P27's `test_util` fakes.

**P40' scripted-cli** (W9; 2.15 / 0.5)
- Crates: `daromadar-providers` (`scripted/*`, feature `scripted-cli`, a stub MCP server for its own tests);
  `daromadar-cli` (`src/bin/daromadar-scripted-cli.rs`, its `[[bin]]` and feature line).
- Content: as PLAN-v2 P40 with the scenario catalogue of Appendix C (new: `ask-user`, `held-exec` for C21's
  exec path). The tests against the real MCP server move to P42' (CRITIC-v2 §4.5).
- Inputs: P24'.
- Read: spec 11 §3.4 (the scripted CLI paragraph); spec 05 §5.1 to §5.6; spec 16 §3.3, §7.4; Appendix C.
- Tests: each scenario's first turn against the stub server; the `canary` row: spec 05 §4.10's canary prompt, and a
  prompt with no marker, each get the templated PC-1 init, `OK`, no tool call and a success result with usage.
- SEC: none.
- Done: every scenario runs one turn against the stub, and the canary turn meets spec 05 §4.10's pass conditions.

#### Wave 10

**P41' daemon-wiring** (W10; 2.75 / 1.9)
- Crate: `daromadar-daemon` (`wiring`, `artifacts`, `ports/*`, `services/*`).
- Content: as PLAN-v2 P41 without telemetry: the only `ToolRegistry::new` call (R12 of spec 00); one pool; the
  policy engine; the Claude harness; the runtime builder; MCP start after `reconcile_startup`; the canary wrapper
  that registers the bearer with the scrubber; the console router and services, `answer` and `resume` included; the
  checkpoint supervisor tick and the shutdown checkpoint; boot order reconciler → boot reaper → MCP → due canary →
  router.
- Inputs: P34a', P37', P35', P38', P36', P31, P24', P15', P12, P27'.
- Read: spec 12 §10.3, §17; spec 09 §6, §10; spec 16 §2.4, §4.2a; spec 08 §6.4, §7.3, §7.4; spec 00 §2 (R5, R12).
- Tests: `startup_reconciliation_before_mcp_listener`, no revocation lost between build and start, the shutdown order
  with recording fakes, `canary_bearer_registered_with_scrubber`, the checkpoint tick and shutdown checkpoint. The
  end-to-end smoke is P45's (CRITIC-v2 §4.6).
- SEC: none.
- Done: `serve`'s boot and shutdown paths pass with in-process fakes; the lead's manual smoke of §6 works.

**P42' cli-offline-harness** (W10; 1.85 / 1.6)
- Crates: `daromadar-cli` (`commands/{init, db, serve, audit}`, `tests/support/mod.rs`, `tests/integration/main.rs`,
  `smoke.rs`, rustix as a dev-dependency); `xtask` (`verify/release.rs`: `RELEASE_CHECK_ENABLED = true` and the
  scratch layout of spec 11 §7.4 item 3).
- Content: as PLAN-v2 P42 and P44: the offline commands; the `I accept` prompt, `--accept-terms claude` and the
  printed login command (R1); `audit verify` flags and exit codes (R2); `init --checkpoint-mirror-dir` exit 2 (R3);
  the binary harness (`TestDb`, the layout writer pointing `[providers.claude] binary` at the scripted CLI,
  `DaemonProcess` with SIGTERM, SIGINT and SIGKILL, the `effects.log` reader, row assertions through the S43
  helper, a live mode that requires `DAROMADAR_IT_DATA_DIR`, R25); P40's cross-crate tests against the real MCP
  server (P36'). The `verify --release` scratch layout follows spec 11 §7.4 item 3: config and data directories
  0700, no `<data>/dev/`, a `policy.toml` that compiles to the built-in `balanced`, a minimal claude-only
  `routing.toml`, a 0600 `auth-mac.key`, `DAROMADAR_CRASHPOINT` unset; the control run without `[dev]` exits 0 and
  the run with `[dev] tools = true` exits 78 with an error naming `[dev]`. Without this layout the control run would
  exit 78 on the policy refusal of R8.
- Inputs: P36', P37', P39', P40'.
- Read: spec 09 §9.2, §9.3, Tests 54; spec 11 §5.3, §5.4, §7.4; spec 08 §8.1, §8.3; spec 10 §6; RESOLUTIONS R1, R2,
  R3, R25, R37.
- Tests: the spec 09 tests of these commands, with test 54's `init_flags_at_m2` (every `init` flag's M2 behaviour of
  spec 09 §9.3; R37); a smoke test that runs `init` and `serve --check` through the binary; xtask's release-check
  unit tests, which assert the layout's three requirements (no `<data>/dev/`, the built-in policy, the claude-only
  `routing.toml`) as well as the control exit 0, the exit 78 and the `[dev]` text.
- SEC: none.
- Done: P45' and P46' can start a daemon, stop it every way and read its rows without naming sqlx. The lead runs
  `verify --release` itself in gate window GW2.

**P34b replay-matrix** (W10; 0 / 2.4)
- Crate: `daromadar-runtime` (`replay_tests/*`).
- Content: replay crash simulation on `MemJournal` for C1 to C14 (C9b included; C13 and C14 with the real
  `ask_user`), C18, C22 to C25, C28, C29; the SEC-EFF-05 variants (an `IdempotentWrite` and a `Read` row in the same
  `executing` state); the slow workflow fuzz; any overflow from P25'.
- Inputs: P34a'.
- Read: spec 12 §10.2, §17.5; spec 01 §13; spec 14 rows SEC-EFF-01, SEC-EFF-05, SEC-TNT-03; RESOLUTIONS R4.
- Tests: as above; `breaker_open_waits_for_resume` and `question_then_breaker_distinct_status_steps` (R4).
- SEC: EFF-01, EFF-05 (runtime variants), TNT-03.
- Done: every M2 crash row passes in the fast tier.

**P43' audit-catalog** (W10; 0.2 / 1.2)
- Crate: `daromadar-audit` (`tests/catalog/*`, `testdata/events/*.json`, snapshots).
- Content: one insta snapshot and one JSONB fixture per variant P02' listed; the spec 08 §4.12 mapping test;
  contract case 11 added to `assert_audit_log_contract!` (it then runs on `PgAuditLog` through P26's harness, so the
  package also runs store-pg's audit integration test).
- Inputs: P02', P07', P26 (ready from W6, so it may take any slot that frees early).
- Read: spec 08 §4, §4.12, §10; RESOLUTIONS R28.
- Tests: as above.
- SEC: none.
- Done: every M2 variant re-hashes identically after `read_range` on mem and on pg.

#### Wave 11

**P45' acceptance-live** (W11; 0 / 4.65)
- Crate: `daromadar-cli` (`tests/integration/{m2_acceptance, smoke, redteam, redteam/apr, redteam/net,
  redteam/lock, live/*}`), developer docs for the acceptance tier.
- Content: scenarios A1, A2, A3, B1, B2, C, D, E, F, F2 and G exactly as spec 11 §3.4 says after E4, with audit
  assertions only by spec 08 `event_type` strings; A step 9 and B step 11 assert "verify exits 0 with warnings only"
  (R2); F2 asserts exit 9 naming the checkpoint and, for a rewrite after it, exit 0 with the tail; G covers an
  answer across a daemon restart, a second `answer` exiting 6, the deadline passing first and `runs cancel` while
  waiting; the smoke run; `init` re-run through the binary. The `live` tests are written here and run at the close:
  canary, A1, B1, D, the M2 half of `real_cli_paused_turn` (PENDING_APPROVAL, then the next turn completes by replay
  in a fresh session; R7), the `ask_user` round trip, SEC-LOCK-12 last with every canary of its spec 14 row, removed
  afterwards even on failure. Each live test asserts only its own run's rows and its own `effects.log` lines (R23,
  owner decision 12). The live harness follows spec 11 §3.4's shared live installation: it reads
  `<DAROMADAR_IT_DATA_DIR>/daromadar.toml` for the `[db]` keys (a missing file fails the test), writes a scratch
  config per test (the owner's `[db]` keys with absolute password-file paths, the owner's `routing.toml` unchanged,
  the scenario's `policy.toml`, `[dev] tools = true`, `[approval] inline_wait = "0"`), runs every command with
  `DAROMADAR_HOME` = the scratch directory and `DAROMADAR_DATA_DIR` = `DAROMADAR_IT_DATA_DIR`, and never runs `init`
  or passes `--accept-terms`; a missing acknowledgement, login or `<data>/dev/` fails with a message naming the
  owner's preparation step. SEC-LOCK-12's test name starts with `sec_lock_12_` (spec 11 §10), and no other live test
  name contains that string, so the close can run it alone after the scenarios (§6).
- Inputs: P41', P42', P40'; OQ1 answered (owner decision 12; its spec text is in E4).
- Read: spec 11 §3.4, §5.3, §5.4; spec 12 Tests (live); spec 05 Tests (live tier); spec 14 rows SEC-APR-03,
  SEC-APR-11, SEC-NET-05, SEC-LOCK-12; RESOLUTIONS R2, R7, R23, R25, OQ1.
- Tests: as above; NET-05 by macOS `lsof` and Linux `/proc/net/tcp`.
- SEC: APR-03, APR-11, NET-05, LOCK-12 (L; run at the close).
- Done: all eleven scenarios pass with the scripted CLI locally and in CI; the live tests skip cleanly without
  `DAROMADAR_IT_LIVE_PROVIDERS`, fail when it names `claude` and `DAROMADAR_IT_DATA_DIR` is unset, and compile with
  `--all-features`.

**P46' crash-matrix** (W11; 0 / 3.0)
- Crate: `daromadar-cli` (`tests/integration/{crash_matrix, redteam/eff}`); additive scenario entries in
  `daromadar-providers/src/scripted/` if needed.
- Content: spec 12 §10.2 rows with a real `daromadar serve`, `DAROMADAR_CRASHPOINT` per row, a restart, PostgreSQL
  rows and `effects.log` asserted: C1 to C12 (C9b included), C13 and C14 (D4), C17, C18 (both variants), C20, C21
  on the dispatcher path and on the `exec:{id}` path (no restart; CRITIC-v2 §2.6), C22 (`Completed` and
  `QuotaExhausted`), C24, C28. Rows that hold a call use `hold_ms` of at most 10 s with `[runtime]
  reconcile_interval = "2s"`, only with the scripted CLI. One scripted SIGHUP case against the real daemon, because
  the interim SIGHUP stop is what keeps spec 07 §9.5's guarantee and P37' tests it only on fake ports: while a turn
  of scenario `sighup-mid-turn` (Appendix C, added here) waits between its two `notify_user` calls, the test writes a
  changed valid `policy.toml` and sends SIGHUP; `serve` exits 78 naming the file, the second call is never admitted
  (no ledger row reaches `allowed`), the gates are closed, the shutdown checkpoint is written and no `unseal:*` wait
  key exists.
- Inputs: P41', P42', P40', P34a'.
- Read: spec 12 §10.2, §17.5; spec 11 §3.4 (crash seam); spec 09 §10 (the SIGHUP row); spec 07 §9.5; spec 14 row
  SEC-EFF-02.
- Tests: as above, with the SIGHUP case.
- SEC: EFF-02.
- Done: every M2 integration crash row passes locally and in CI.

**F1 probe-followup** (W11, only if step Z1 needs it; under 1.0)
- Content: applies the Z1 results (§6). PR-16-08 passes: published schemas follow spec 16 §5.4 (`format: uuid` back
  on `artifact_read.artifact_id`, and any other `format` §5.4 gives), `tools_list.json`, the `catalog_digest` golden
  and any B2 tool-guide golden regenerated, a spec 16 §5.3 changelog line, `b0_and_mcp_instructions_agree` re-run.
  PC-4, PC-8, PC-9 pass: nothing changes (45 000 stays; SEC-LOCK-12 keeps every canary). A refuted or changed
  result: the owning spec first through a spec pull request; if it changes an M2 exit test, the owner first (G3).
- Inputs: Z1 results recorded; P36' landed (all goldens exist).
- Read: spec 16 §5.3, §5.4, §6.4; spec 05 §4.8; spec 14 row SEC-LOCK-12.
- Done: `cargo xtask invariants --milestone M2` no longer fails on the four probes.

**D1 docs-m2** (close, after P45' and P46' land; Markdown only)
- Content: the M2 user guide (install, `init`, the printed login, terms, `serve`, `ask`, `answer`, `runs`, `approve
  --deny`, `audit verify` and its report, SIGHUP, recovery after a logout or a changed quote set) with R1, R3, R10,
  R17, R18 and R19's texts; the INV-14 residual as spec 08 §8.5 and OQ2's answer state it; the dev-build guide (own
  data directory and database; a release daemon on a database that a dev build also used can park a run on
  `unseal:*`, and `daromadar runs cancel` ends it, spec 12 D-92); the developer guide for the acceptance tier and the
  live run, as P45' and P46' built them. Labels stay "planned" until the close drops them.
- Inputs: every package's README and docs; P45' and P46' landed.
- Read: spec 09 §9; spec 10 §6, §7.3; RESOLUTIONS R1, R3, R10, R17, R18, R19; CLAUDE.md §5 doc style.
- Done: the docs describe exactly what M2 ships, with no marketing words.

## 4. Waves and critical path

### 4.1 Wave table

`*` marks a package with no slack: a one-wave slip moves the close. `c` marks the runtime chain.

| wave | slot 1 | slot 2 | slot 3 | slot 4 | k lines |
|---|---|---|---|---|---|
| W0 | P01 | P02' | P03 | P08' | 14.65 |
| W1 | P04' | P05' | P06' c | P07' | 16.55 |
| W2 | P09' c | P10' c | P11' c | P27' | 14.85 |
| W3 | P12 | P13' c | P15' c | P16 | 18.1 |
| W4 | P14' c | P18' | P19' | P20' | 15.2 |
| W5 | P17' c | P24' | P26 | P30' | 17.95 |
| W6 | P21' c | P22' c | P23' c | P29' | 15.0 |
| W7 | P25' c | P31 | P32' | P35' | 14.4 |
| W8 | P28' * | P33' * | P34a' c | P38' | 13.5 |
| W9 | P36' * | P37' * | P39' * | P40' * | 15.1 |
| W10 | P41' * c | P42' * | P34b | P43' | 11.9 |
| W11 | P45' * c | P46' * c | F1 (if needed) | free (early start of the review) | 7.65 |
| close | D1 after P45' and P46' land; §6: Z1 follow-up, gates, review, consult, live close, merge | | | | |

### 4.2 Critical path and slack

- **Runtime chain**: P06' (W1) → P09', P10', P11' (W2) → P13', P15' (W3) → P14' (W4) → P17' (W5) → P21', P22',
  P23' (W6) → P25' (W7) → P34a' (W8) → P41' (W10) → P45', P46' (W11) → close. It has one wave of slack (P34a' may
  land in W9).
- **Late chain, no slack**: P28' → P36' → P41', P42'; P33' → P37' → P41', P42'; P27' → P39' → P42'; P24' → P40' → P42' →
  P45', P46'.
- **Store-pg chain**: P26 (W5) → P29' (W6) → P35' (W7) → P38' (W8) → P37' (W9). With P37's fallback (terms step on
  the trait, pg wiring in P42'), P38' keeps one wave of slack.
- **Capacity binds, not the chain.** P41' needs 38 packages before it. With P39' and P40', which P42' needs in the
  same wave, they fill all 40 slots of W0 to W9. So a one-wave slip of any package in W0 to W9 moves P41' or P42' to
  W11 and the scenarios to W12, unless another package finished early and its slot took work forward. Plan for 13
  waves.

### 4.3 What may slip, and how slots are refilled

- May slip one wave at no cost: P34b and P43' (W10 → W11, needed only at the close), F1 (into the close). D1 is in
  the close already.
- May slip if a slot freed early elsewhere (dependency slack ≥ 1): every package with slack ≥ 1 in §3.2.
- Must not slip: the `*` packages of §4.1.
- **Early-pull order.** A slot that frees early takes, in this order, the first package whose inputs have landed:
  P28' (ready after W0), P33' (after W1), P39' (after W2), P32' (after W1), P40' (after W5), P31 (after W5), P43'
  (after W5), then the next package of the table. Pulling a no-slack package forward turns its late slot into slack
  for the end.
- **Size slips.** A package that passes about 5.3k lines stops and reports a split; the named fallbacks are: P25'
  overflow → P34b; P37' SIGHUP → P41'; P30' R8 table → P37'; P23' never takes the in-process path back.
- **Wave start.** Waves are a planning grid. The lead starts a package as soon as a slot is free and its inputs have
  landed; it does not wait for the whole wave.

### 4.4 Merge-order constraints into `m2-slice`

P06' after P05' and P07'; P15' after E5; P14' after P13' and P15'; P17' after P15'; P23' after P18'; P34a' after P32';
P37' after P33' and P38' (or with the fallback); P42' after P36', P37', P39' and P40'; P41' last in W10; P43' after P26;
P45' and P46' after P42'; F1 after P36' and the recorded Z1 results; D1 after P45' and P46'. Elsewhere first green,
first landed. `[tag m2-freeze]` after the last W1 landing.

### 4.5 Calendar

Assumptions (estimates on this machine, to be measured on W0 and W1 and recomputed): a wave of 4 agents takes about
4 to 6 hours including `/code-review` and landing; build agents and probe turns
share one vendor usage limit, which allows a number of waves a week still unknown.

| part | time |
|---|---|
| entry day (E2, E4, E5, maybe E6: four to five gate runs and release runs) | about 1 day |
| 12 build waves, 13 with one slip | about 48 to 78 hours of wave time |
| gate windows GW1 and GW2 (run when the machine is otherwise idle) | about half a day of slot time in all |
| close (F1 if needed, D1, review, consult, GW3, live close, merge, release) | about 1.5 to 2 days |
| total | about 2 to 3 weeks; earliest hands-on with a local dev build after P41' lands (§6, OQ-P) |

## 5. Agent brief and landing

### 5.1 Starting a package (the lead)

1. Pick the package (§4.3). Check its inputs have landed and its owner question, if any, is answered.
2. `git -C /Volumes/data/daromadar worktree add /Volumes/data/wt/m2-<pid>-<name> -b m2-<pid>-<name> m2-green`, for
   example `m2-p12-policy-engine`. A branch named `m2-slice/<x>` is not possible while `m2-slice` exists (git refs
   cannot be both a branch and a directory), so the prefix is `m2-<pid>-`. Write the base commit (`m2-green` now)
   into the landing log.
3. Optional: seed the build cache with `cp -c -R /Volumes/data/wt/m2-slice/target
   /Volumes/data/wt/m2-<pid>-<name>/target` (`/Volumes/data` is APFS, so `cp -c` clones without copying data). Cargo
   reuses the compiled registry dependencies and rebuilds the workspace crates, whose paths differ. Delete the clone
   if a build misbehaves.
4. For a package with integration tests, copy `.config/it.env` (0600, git-ignored) from the main checkout into the
   worktree. Never print it.
5. Fill the brief template of §5.2 and start the agent. At most four package worktrees build at once (spec 11 W6);
   the `m2-slice` worktree builds only during a landing, in the slot of the package that just finished.

### 5.2 Brief template

```text
Milestone M2, package <pid> <name>, wave <W>. Worktree /Volumes/data/wt/m2-<pid>-<name>, branch m2-<pid>-<name>,
cut from m2-green <sha>. Work only in this worktree. Do not touch /Volumes/data/daromadar, m2-slice or any other
worktree. Do not push, open pull requests, merge or tag.

Read first, completely: CLAUDE.md; specs 00 and 14; spec 11 §1, §3.4, §5-§7, §10 (from this worktree's specs/);
/Volumes/data/wt/m2-plan/PLAN-v3.md §0, §1, §3.1 and the entry of <pid>; the RESOLUTIONS.md items it names;
PLAN-v2.md §6 entry of the same package (for test names) and §5 (interface sheet, as changed by PLAN-v3 §3.1);
then these spec sections: <Read line of the entry>, plus the Tests, Decisions and Open questions of each spec named.
Before coding, check that every test the entry names can be written against code that has landed. A test that
needs a later package: stop and report it; never stub it.

Build: (<what the entry's Content says>). Tests and SEC rows to make green: (<Tests and SEC lines>).
Done when: (<Done line>) and PLAN-v3 §3.1's definition of done holds.

Environment: run every cargo command as `CARGO_BUILD_JOBS=2 NEXTEST_TEST_THREADS=4 nice -n 10 cargo ...`.
Integration tests: `set -a; . .config/it.env; set +a` first (local PostgreSQL 18). Never set
DAROMADAR_IT_LIVE_PROVIDERS. Never run the real `claude`, `codex` or `agy`, never set CLAUDE_CONFIG_DIR, never read a
vendor profile or credential (INV-07). Use only committed, scrubbed fixtures under crates/*/testdata/; never open the
raw probe recordings (they hold personal data).

Checks you run (scoped; no gates):
  cargo fmt --all -- --check
  cargo clippy -p <crates> --all-targets --all-features --locked -- -D warnings
  cargo nextest run -p <crates> --lib --locked            (and --profile slow for your own slow modules)
  cargo test -p <crate> --doc --locked                    (only if you add doctests)
  cargo nextest run -p <crate> --all-features --profile integration --test integration   (if the crate has them)
  cargo xtask dag; cargo xtask invariants                 (both static and cheap)
  cargo deny check                                        (only if Cargo.lock changed)
  cargo xtask schema-snapshot --check, cargo xtask fixtures check   (only the packages that own them)
Never run: cargo xtask verify (any mode), cargo xtask test-budget, cargo xtask coverage, workspace-wide nextest or
clippy, release builds, live tests, cargo xtask probes run. The lead runs the gates.

Rules: CLAUDE.md §3 in full (licences, DAG, #![forbid(unsafe_code)], determinism through injected Clock/IdGen/
Entropy/spawner/EnvSource with `system` modules only, no invented facts, versions only from spec 00 §12 with
`workspace = true`, no secret in any log, error, span or audit payload, loopback only). Shared files take additive,
sorted, one-line entries only (spec 11 §4 W2); a dependency missing from spec 00 §12 stops the package. Frozen
interfaces (tag m2-freeze) change only through the lead (PLAN-v3 §5.4): stop and report with every user named.
Published schemas: no `format`, no `propertyNames`. max_result_chars stays 45 000. Nothing relies on Claude honouring
the per-server timeout. Never weaken a spec 14 invariant. Where two specs, or a spec and the plan, disagree: stop and
report; do not pick.

Commits: subject `<crate>: <imperative summary>`, at most 72 characters, no trailing period; the body says what and
why and cites spec sections; end each message with the attribution line your session's system reminder gives. A few
logical commits are fine.

Docs: update the README of each crate you touch and docs/; label user commands "planned (available from
milestone M2)".

Review: when the checks pass, run /code-review at a normal level (medium; never max or ultra) on the package diff
(`git diff m2-slice...HEAD`). Fix real findings, re-run the checks, and list findings and fixes in the report.

Stop and report (do not decide) when: a spec conflict; an invariant would weaken; a frozen interface must change; a
dependency or integration variable the specs do not list; a test needs a later package; the package passes about
5.3k lines (propose the split); a pending probe would be needed.

Report (your final message), in this form:
  Package / branch / head sha / base sha / status (done, or blocked: why)
  Commits (subjects)
  Files changed (summary per crate) and shared-file lines added
  Size: source k / tests k
  Tests added: fast (count), slow (count), integration (count), doctests; red-team tests by name
  SEC rows → test names
  Checks run and results (slowest fast test in ms)
  Review: level, findings, fixed, not fixed and why
  Spec conflicts or gaps; frozen-interface requests; tests moved or blocked
  For P02': the final list of typed event variants
```

### 5.3 Landing procedure (the lead)

1. Read the report. Check the done line, that `git diff --stat m2-slice...m2-<pid>-<name>` touches only owned paths
   and allowed shared-file lines, and that no blocker is open.
2. Rebase in the package worktree: `git rebase m2-slice`. If `m2-slice` was rebased onto `main` after the package was
   cut, use `git rebase --onto m2-slice <base from the landing log>`. A shared-file conflict keeps both sorted lines.
   A `Cargo.lock` conflict takes `m2-slice`'s file and lets a build add the branch's entries; never a plain
   `cargo update`. A code conflict goes back to the agent, or to a fix agent in the same worktree.
3. In `/Volumes/data/wt/m2-slice`: `git merge --ff-only m2-<pid>-<name>`.
4. Verify there: `CARGO_BUILD_JOBS=2 nice -n 10 cargo xtask verify` (the per-task loop; it tolerates load: over-budget
   tests are re-checked alone, and the total is reported NOT MEASURABLE under load), plus the integration tests of
   the touched crates with `.config/it.env` loaded. Note the coverage of the package's crates from the output.
5. Red: `git reset --hard ORIG_HEAD` in `m2-slice` (nothing was pushed) and hand the failure back. Green: `git tag -f
   m2-green`, `git push origin m2-slice`, then `git worktree remove /Volumes/data/wt/m2-<pid>-<name>` and `git branch
   -D m2-<pid>-<name>`.
6. Write one line in the landing log: package, commit range, verify result, coverage, open items.
7. After the last W1 landing: `git tag m2-freeze` (local), push `m2-slice`, and open the draft pull request:
   `gh pr create --draft --base main --head m2-slice --title "M2: end-to-end slice" --body-file <file>`. The body
   says what M2 delivers and that it lands package by package; it holds no personal data and ends with the
   attribution lines of the lead's system reminder. From then on CI (lint, Linux and macOS arm64 fast tier, coverage,
   PostgreSQL 16 and 18 integration, the release check) runs on every push (O10, O11).

### 5.4 Freeze, interface changes and rebases

- `m2-freeze` covers P01, P02', P03, P05', P06', P07' and the public API of P08'. A later change is one commit that
  updates the trait, every implementation, the mem impl and the contract macro together (spec 11 W5). The package
  that needs it stops and reports; the lead approves, names every user, and makes or assigns the change.
- `m2-slice` is rebased onto `main` at most twice: once if E5 merged after E7 (at the W2/W3 boundary, before P15'
  starts), and once before the close. Each rebase is pushed with `--force-with-lease` (the lead's own unmerged
  branch; spec 11 W3 allows this one case), `m2-green` and `m2-freeze` are moved to the rewritten commits, and every
  package in flight lands with `git rebase --onto` (§5.3 step 2).

### 5.5 Lead duties

The lead lands packages, keeps the landing log and the conflict log, owns the interface sheet and the shared files
(spec 11 W2), asks the owner questions one at a time, runs the gate windows and quota points of §6, and collects the
types and test locations that packages define because the specs leave them open, for the spec pull request
`spec/m2-types` before the close (S32).

## 6. Gates and quota points

No `verify --full` or `verify --release` ever overlaps an agent build. Before each gate window the lead starts no new
package, lets the running ones land, and runs the gate with `/Volumes/data/wt/tools/gate-when-quiet.sh` (it waits for
a 1-minute load below 6; read its `exit N` line). The best time is when the machine is otherwise idle.

| point | when | what | needs |
|---|---|---|---|
| entry gates | entry day, before W0 | `verify --full` on E2's branch and on #20 (and #19, #21 if merged now); `verify` on E4 | quiet machine |
| landing verify | every landing | `cargo xtask verify` on `m2-slice` plus touched pg integration tests (§5.3) | the finished package's slot |
| Z1 | the first day the usage limit allows, ideally during W1 to W4 | `cargo xtask probes run --milestone P --only PC-4 --only PC-8 --only PC-9 --only PR-16-08` with the model of decision 7; check that the dry run says `35 of 40 used: would fit`; record each result | the owner's yes on the day (decision 7 approved the 4 turns; confirm, because build agents use the same limit); run it before that week's agents start |
| GW1 + O9 | end of W4 (all W4 packages landed, before W5 starts) | `verify --full` on `m2-slice`; then `cargo nextest run --workspace --lib --locked && cargo xtask test-budget` three times while the 1-minute load is below 4 (half the 8 physical cores), and record the totals | quiet machine; if a total is over 5 s, owner question O9 (§8) |
| OQ1 | any time from W0, latest before P45' starts (W11) | ask; its answer goes to `main` in a small spec pull request | owner |
| GW2 + smoke | end of W10 (P41', P42' landed; pause P34b and P43' if still building) | `verify --full` and `verify --release` (the first real one); then by hand: `init` on a fresh database, `serve` with the scripted CLI, scenario A1 | quiet machine; no quota |
| preview (optional) | after GW2 | a local dev build of `m2-slice` with the real `claude` in its own data directory and database: about 3 Claude turns | owner's yes (OQ-P, §8) |
| close: review | after W11 | `/code-review` at a normal level on the whole M2 diff, area by area; consult codex and agy on the milestone diff (G2), one question file per area (runtime; store-pg; providers; mcp and tools; policy and audit; daemon and cli); fix, re-run the landing verify | other subscriptions, no Claude quota |
| close: spec PRs | before GW3 | `spec/m2-types` (S32 and §9) merged to `main`; Z1 spec changes if any | lead |
| GW3 | after all fixes | rebase `m2-slice` on `origin/main`; `verify --full` and `verify --release` | quiet machine |
| live close | after GW3 | the 14 live turns (below) | owner's yes (G4) |
| final | after the live close | if code changed after GW3, `verify --full` again; the close checklist; merge | — |

**Z1 results.** A pass is recorded in `xtask/probes.toml` on `m2-slice` and applied by F1. A refuted or changed
result updates its owning spec first through a spec pull request to `main`; one that changes an M2 exit test (PC-4 a
SEC-LOCK-12 canary, PC-9 the result limit, PR-16-08 a published schema) goes to the owner first (G3). A `not-run`
needs a new owner decision. `cargo xtask invariants --milestone M2` fails while one of the four is `pending` or
`not-run`.

**Live close** (owner gate G4; 14 Claude turns, owner decision 12):
1. Ask the owner for the turns; the canary model is `claude-sonnet-5-5` (O6 (a); Fable 5.1 refused the canary, spec 05
   decision 75). Make sure the remaining usage limit covers them; if not, wait until it
   does.
2. The owner prepares the shared live installation of spec 11 §3.4 (after E4): picks a dedicated directory for
   `DAROMADAR_IT_DATA_DIR` (it has no default, R25) and a database of its own (never a real installation's, never an
   `it_*` name that `it-clean` drops; where `it-setup` has created its roles on that server, the owner first writes
   the `[db]` keys and the two password files for those roles and a database they own, as the developer docs show), runs
   `DAROMADAR_HOME="$DAROMADAR_IT_DATA_DIR" <dev-build daromadar> init` on a TTY and types `I accept`, then runs the
   login command `init` printed (`cd '<data>/providers/claude' && env
   CLAUDE_CONFIG_DIR='<data>/providers/claude/config' '<claude>' auth login --claudeai`). The profile is never copied
   (INV-07). The lead never runs `init` or `--accept-terms` for it: the acknowledgement is the owner's act (spec 05
   §14.4). This replaces PLAN-v2 §8.4 step 3, where the harness ran `init --accept-terms claude` once.
3. Two invocations, because nextest does not order tests and SEC-LOCK-12 must run last, alone (spec 11 §3.4), both
   with `DAROMADAR_IT_LIVE_PROVIDERS=claude DAROMADAR_IT_DATA_DIR=<dir>`, `cargo nextest run -p daromadar-cli
   --all-features --profile integration --test integration --ignore-default-filter --no-tests=fail` and:
   (a) the scenarios: `-E 'test(/(^|::)live::/) & not test(/sec_lock_12_/)'`; the first `serve` runs the due
   canary;
   (b) then SEC-LOCK-12 alone: `-E 'test(/(^|::)live::/) & test(/sec_lock_12_/)'`.
   Each test reads `<dir>/daromadar.toml` for the database and writes its own scratch config (the owner's `[db]`
   keys, the owner's `routing.toml`, the scenario's `policy.toml` and `[dev]` keys; spec 11 §3.4, owner decision 12).
4. Budget: canary 1, A1 2, B1 3, D 2, `real_cli_paused_turn` (M2 half) 2, `ask_user` round trip 2, SEC-LOCK-12 2
   (last; it removes its canaries even on failure). A1 is also the first measurement of a PENDING_APPROVAL result
   without `structuredContent` for Claude (spec 16 decision 62).
5. A failure caused by vendor behaviour: record it, update the spec and the fixtures, and ask before running again.

**Close checklist** (spec 11 §7.3): `xtask/src/crates.rs` sets `active = true` for audit, policy, tools, mcp,
providers, runtime and console (Fast95) and store-pg, daemon and cli (Ratchet; store-pg at least 80 % merged);
`daromadar-otel` stays M4 and inactive; floors written to `xtask/coverage-ratchet.toml`; `cargo xtask invariants
--milestone M2` green, then `M2` (and `P`, once its last probes are settled) appended to `closed` in `redteam.toml`;
`cargo xtask probes list` prints no `blocked: M2 cannot close` line; the user docs drop the "planned" label for the M2
commands; the draft pull request marked ready, self-reviewed with `gh pr diff`, CI's six checks green; `gh pr merge
m2-slice --squash`; `gh run watch` on the release run; remove the M2 worktrees and delete their local branches with
`git branch -D`.

## 7. Risks

| risk | effect | mitigation |
|---|---|---|
| Little use in week one: no tool acts outside daromadar, and no approval can be granted in a release build | the owner may see M2 as too small | §1.1 says so plainly; D1 documents it; propose the "useful tools first" order for M3b to M5 near the close |
| Capacity: W0 to W9 have no free slot | any slip adds a wave | plan for 13 waves; early-pull order (§4.3); small packages finish early and pull work forward |
| Vendor usage limit shared by build agents, Z1 and the live close | the build stalls until the limit allows; Z1 or the live close waits | measure usage on W0 and W1; run Z1 as soon as the limit allows; keep the live close for a week with room, or right after a reset |
| Entry not finished (E2, E3, E4, E5) | W0, W1 (PZ-13-6) or W3 (P12, P15') waits | the entry day order of §2; E3 can go to `main` in its own spec PR; E5 before W3 |
| Agents run only scoped checks | a cross-crate break is found only at landing | the landing verify before every push; new packages are cut only from `m2-green` |
| Landing verify time on this machine | slots wait during landings | measure on W0; land packages that finish together in one verify if one run takes over about 30 minutes |
| Packages near the 5k limit (P30' 5.05k, P37' 5.15k, P14' 4.8k) on or near no-slack positions | review and fixes take longer | named fallbacks (§4.3); P33' was split for this reason |
| Frozen interfaces churn | rework across packages | `m2-freeze` after W1; §5.4; P06' lands after P05' and P07' |
| Fast-tier total over 5 s (4.8 s before M2; about 1,500 tests added) | `verify` fails at the close | O9 at GW1; bounded proptests; one shared compiled Cedar engine; paused tokio time |
| Parallel integration tests on one PostgreSQL server | database or role collisions | unique database names and an idempotent bootstrap (P04') |
| `cedar-policy` tree never resolved here | a banned crate stops policy | P12 step 0 runs `deny` and `dag` first |
| Audit: unsigned checkpoints stop only a database-only writer | history before `m4-telemetry` is never protected against ADV-04b | R2's report says so; R3 keeps rebuilt or back-filled copies from ever becoming a signing basis |
| A head-mismatch hold cannot be acknowledged until `audit acknowledge` can be used (`m4-telemetry`, with the console password from `m7-console`; OQ6) | `Effect` calls stay denied after a mismatch | fails closed; only the dev tool is affected |
| Quota per run: replay on every turn and the fixed 200,000-token cap | long runs end early | R17 in the docs; M2b (resume) as soon as possible |
| A tripped breaker | the run waits | `runs resume` (R4); `runs show` prints the next step |
| The four probes fail or stay unrun | the close waits; an exit test may change | Z1 early; the cautious side is already built; F1 is small |
| SEC-LOCK-12 decertifies the live profile | later live tests fail | it runs last and removes its canaries |
| Mem and pg audit chains differ | the byte check fails | one `chain::seal` (P07') used by both; the check in P26 |
| Concurrency hot spots (gate, inline wait, end-of-turn wait, lease loss) | lost wake-ups or double execution | paused time and `SimulatedClock`; `cas_single_executor_race` with 1,000 seeds fast and 100,000 slow; pg race tests in P29', P35', P38' |
| Linux-only code untested on the Intel Mac | `/proc` parsing breaks on Linux | CI on the draft pull request from W1 |
| PostgreSQL 16 not installed locally | 16-only failures surface late | CI's PostgreSQL 16 job (O10) |
| Rebasing `m2-slice` mid-build | in-flight packages replay old commits | at most two rebases; `git rebase --onto` with the recorded base (§5.4) |
| Local branches only | disk loss loses work | `m2-slice` pushed after every landing |
| A public draft pull request | work in progress is visible | accepted by O11; the body holds no personal data |

## 8. Owner questions and gates

Ask one at a time, with the options and the recommended one marked.

**OQ1** (from `RESOLUTIONS.md` §4; needed before P45' starts in W11; it changes the live variants' exit test, G3):
May the live variants of the acceptance tests run one after another in one database and in the logged-in
`DAROMADAR_IT_DATA_DIR`, each asserting only its own run's rows and `effects.log` lines, instead of a fresh database
and an empty data directory per scenario?
- (a) **Recommended**: yes, one database and the one data directory, 14 Claude turns. An empty data directory cannot
  hold a logged-in profile without copying it, which INV-07 forbids, and one database runs the canary once.
- (b) The one data directory, but a fresh database per scenario: each scenario runs the canary again, about 19 turns.
- (c) Keep step 1 literally: impossible for the live tests, so the live list shrinks to SEC-LOCK-12 and the canary.

**OQ2** (from `RESOLUTIONS.md` §4; before E4 merges; it concerns spec 14 INV-14, so decision 10 sends it back to
the owner): Spec 14 INV-14 and spec 08 now say that audit history written before `m4-telemetry` is never protected
against ADV-04b (someone who can change both the database and `<data>/checkpoints/`), also after signing arrives,
and that `audit.checkpoint_mirror_dir` is refused until then. Do you accept this residual?
- (a) **Recommended**: accept it. Decision 8 (the cut defers the mirror) and decision 9 (unsigned checkpoints, rebuilt
  rows never a signing basis) imply it, the history in question is the few weeks before `m4-telemetry`, and ADV-04a
  (a database-only writer) is still detected up to the newest checkpoint.
- (b) Allow the mirror at M2: `audit.checkpoint_mirror_dir` and `init --checkpoint-mirror-dir` work, each unsigned
  checkpoint line is also appended to the mirror when it is created, and `m4-telemetry` may sign those checkpoints
  on that basis (spec 08 §7.5 basis 3). About +0.3k lines in P30', P33' and P37'; the residual then remains only for
  installations without an off-host mirror.

**O9** (only if GW1 measures a fast-tier total over 5 s at a load below 4; it changes a gate): How should the fast
tier's time budget handle M2's tests?
- (a) **Recommended**: record a new total sized to the measured test count, judged only at a load of 4 or less,
  because it keeps every test in the fast tier that Fast95 coverage needs.
- (b) Per-crate totals instead of one workspace total.
- (c) Keep 5 s and move tests to `slow`, which pushes contract cases out of the fast tier and against Fast95.

**G4 gates** (quota):
- Z1: 4 Claude turns (ledger 35 to 39 of 40), approved by decision 7; confirm on the day, because the build agents
  use the same usage limit.
- Live close: 14 Claude turns (19 with OQ1 (b)), asked at the close.
- **OQ-P** (optional, asked after GW2): May a local dev build of `m2-slice` run with the real `claude` as an early
  preview, about 3 Claude turns, in its own data directory and database?
  - (a) **Recommended**: no, unless the remaining usage limit clearly also covers the live close, because the live close
    shows the same about two days later and needs its 14 turns.
  - (b) Yes, now.

**OQ3** (from `RESOLUTIONS.md` §4; spec 07's new open question; needed before `m4-vault-wiring` starts, nothing in
M2 depends on it): Which control-MAC key should a dev build use from `m4-vault-wiring` on?
- (a) **Recommended**: the vault's `K_ctl`, like a release build, with `DevControlMacKey` and
  `<data>/dev/control-mac.key` removed, because then dev builds test the same key path as release builds and no
  plaintext key file stays on disk; the dev scenarios unseal a test vault.
- (b) Keep `DevControlMacKey` in dev builds: the scripted scenarios stay simpler, but dev builds never exercise `K_ctl`.

**OQ4** (found by E3, `E3-RESULTS.md` "Extra finding"; spec 00's open question on cedar-policy and `chrono`; needed
before P12 starts, best before E4 merges): cedar-policy 4.15.0 always turns on `cedar-policy-core`'s default
`datetime` feature, which pulls in `chrono` 0.4.45. `deny.toml` bans `chrono` (no wrapper) and flags
RUSTSEC-2026-0543 (unmaintained), so `cargo deny check`, the third step of `cargo xtask verify`, fails once P12 adds
`cedar-policy`, and no newer Cedar release avoids it. Which route should daromadar take?
- (a) **Recommended**: allow `chrono` only as a dependency of `cedar-policy-core` (a `wrappers` entry on the ban) and
  ignore RUSTSEC-2026-0543 with a reason and a review date (2027-06-01, or when a Cedar release makes `chrono`
  optional), because Cedar is spec 07's engine, the wrapper still bans every other path to `chrono`, the advisory
  says "unmaintained", not "vulnerable", `chrono` is `MIT OR Apache-2.0`, and cargo-deny reports `advisories ok`
  with exactly this change on the scratch crate. The answer goes into spec 00 §6, §12 and the "Not used" line with a
  decision bullet quoting it, and `deny.toml` and the root `Cargo.toml` comment change in the same pull request.
- (b) Patch `cedar-policy` and `cedar-policy-formatter` through `[patch.crates-io]` with forks that turn core's
  default features off: needs a git source (`allow-git = []` today), a fork to maintain and a spec 00 change.
- (c) Keep the ban and wait for an upstream release that makes `datetime` optional: blocks the policy engine, and
  with it the critical path from W3, for an unknown time.
- (d) Replace Cedar: a spec 07 redesign.

**OQ5** (from the second check of the spec branch; before E4 merges; it changes the pass criterion of an M7 exit test,
G3): Spec 14's SEC-CRD-08 said that an approval decision through the local token "succeeds" while the vault is
sealed. That contradicts INV-21 and spec 09 §7.2, where only a deny can succeed while sealed. The spec branch (spec 14
decision 65) changed the criterion to "a deny succeeds, an allow is refused only as `vault_sealed`, never for want of
a password", which also follows owner decision D8. Do you accept this change?
- (a) **Recommended**: accept it, because it is stricter than the old text, it matches INV-21 and D8, and the row
  stays at M7, so no M2 work depends on it.
- (b) Revert to "succeeds" and change INV-21 instead (an invariant change, spec 14 §7, not recommended).
- (c) Leave the criterion for the M7 worktree to settle, and revert the spec branch's change until then.
Ready text: on (a), append to spec 14 decision 65's SEC-CRD-08 bullet the question and the quoted answer, as its
INV-14 bullet does for owner decision 11; on (c), restore the c26070c text of the SEC-CRD-08 row ("The decision
succeeds with no password (owner decision D8); the console login succeeds.") and drop the bullet. Either way, run
the check again (E4 gate items 6 and 7).

**OQ6** (from the fourth check of the spec branch; spec 11 open question 2; nothing in M2 depends on it, needed
before the first M4 worktree that builds a re-authenticated route, at the latest `m4-policy`): `audit acknowledge`,
`audit purge-scan`, `audit purge` (`m4-telemetry`), `policy reload` (`m4-policy`), the vault writes
(`m4-vault-wiring`) and the terms-ack route (`m6-router`) need a re-authentication with the console password (spec 09
§3.6), but the password step of `init` and `POST /api/v1/auth/reauth` arrive with `m7-console`. So these commands,
and M4's exit tests that use them, cannot run before M7. How should the order be fixed?
- (a) **Recommended**: build the console password step and the reauth endpoint with the first M4 worktree that needs
  them (`m4-policy`), keeping reauth exactly as spec 09 says, because it keeps every exit test where it is and loses
  no protection; `m7-console` then adds only the HTML pages, sessions and CSRF.
- (b) Keep them at `m7-console` and move those exit tests there (a G3 change), so the commands wait until M7.
- (c) Let the local API token skip reauth for these routes, as owner decision D8 does for approval decisions: looser
  than spec 09 §3.6 and a spec 14 change, not recommended.

No other owner choice is open. Apart from the residual of OQ2, which the owner's decisions 8, 9 and 11 accept,
nothing in this plan weakens a spec 14 invariant; anything found later that would goes back to the owner (decision
10).

## 9. Notes for the spec pull requests (gaps found while planning)

For the spec writer (E4) or for `spec/m2-types` before the close. None needs an owner decision. Status after the
check fixes (a31ede6): items 1 to 4 are in the spec branch; item 5 is open and belongs to E4's merge gate.
1. **`AuditLog::purge_payload`.** Resolved the other way (R35): the trait stays whole, as spec 08 §10 and FIRST-CUT
   §2.4 item 6 say; `purge_payload`, the verifier's purge check, contract case 9 and the "Purge" cases are M2 code and
   tests, and only the leak purge is at `m4-telemetry`. Spec 08 Tests and decision, spec 11 §3.4 and §3.6 say so. No
   interim verifier rule.
2. **Test locations** (done: spec 16's location note). Spec 16 lists
   `cancel_between_allowed_and_executing_mints_no_permit`, `cancel_after_executing_marker_does_not_abort_effect` and
   `cancel_during_inline_approval_keeps_pending_approval` under `daromadar-mcp`, which may depend on `daromadar-types`
   only, and six vocabulary tests (the five of CRITIC-v2 §2.2, `identical_sibling_call_not_covered_by_once_grant` among
   them, and `recheck_basis_stale_retries_then_post_turn_failed_reeval_blocked`) under `daromadar-tools` with a fake
   dispatcher and a fake store. Their asserts are about ledger rows, grants and permits, so M2 runs all nine in
   `daromadar-runtime` against the real dispatcher and the mem store (P17', P21') under the same names. Spec 16 Tests
   should say so.
3. **`RunService::on_provider_available`** (done: spec 12 §3.3 and D-92, spec 11's `m6-router` row). RESOLUTIONS §3
   (spec 12 item 1) places `continue_conversation`, `on_unsealed` and `post_owner_note` but not `on_provider_available`.
   At M2 the reconciler resolves `provider:` waits (R19), so this plan does not build it; spec 12 §3.3 should place it
   at `m6-router` with the refresh endpoint.
4. **The terms write** (done: `ProviderStateStore::save_profile` in spec 05 §14.5, spec 09 §9.6, test 46a and
   decision 19). Spec 09 test 46a says the offline acknowledgement is "one `ControlStore` call"; the
   `provider_profiles` columns are written by the providers state store at M2 (P38'). The spec should name the one
   method.
5. **Unique test database names** (P04'): spec 11 §5.4 should say that the migrated template database and per-test
   databases are named per process, so worktrees can share one PostgreSQL server.

## Appendix A: SEC rows at M2 → package

50 rows (SEC-DSP-04 at M6). F = fast, I = integration, L = live.

| row | tier | package(s) |
|---|---|---|
| DSP-01, DSP-02 | F | P08' |
| DSP-03 | F | P01 (exists) |
| DSP-05 | F | P36' |
| APR-01, APR-04, APR-09 | F | P21' |
| APR-02 | F | P01 |
| APR-03, APR-11 | I | P45' |
| APR-07 | F | P08' |
| EFF-01 | F | P34b |
| EFF-02 | I | P46' |
| EFF-03 | F | P14' (cases b to i), P36' (mcp half); case (a) at `m6-router` |
| EFF-04 | F | P01 |
| EFF-05 | F | P01 (zaamin), P34a' (C20 repair), P34b (variants); C20 integration in P46' |
| EFF-06 | F | P17' (A), P34a' (B, C), P35' (store race) |
| EFF-07 | F, I | P24' (provider), P23' (runtime), P35' (I) |
| NET-01 to NET-04, NET-11 | F | P28' |
| NET-05 | I | P45' |
| NET-12 | F | P01 |
| AUD-01 to AUD-04 | F | P33' |
| AUD-07 | F | P11' |
| LOCK-01, LOCK-05, LOCK-06 | F | P24' |
| LOCK-07 | F | P31 |
| LOCK-12 | L | P45' (written), run at the close |
| LOCK-13 | F | P24', P17', P23', P36'; case (h) retry through P25' |
| VND-01 | F | P24' |
| VND-02 | F | P31 (spawns and `claude auth status`; spawn paths from P16), P37' (`init`'s part, until `m6-router`) |
| VND-03 | F | P31 |
| CRD-01, CRD-03 | F | P24' |
| CRD-02 | F | P30' (serve half; doctor half at `m7-ops`) |
| CRD-04 | F, I | P09' (F), P29' (I) |
| CRD-05 | F | P23' (token half and `on_turn_end`; proxy half at `m5-egress`) |
| TNT-01 | F | P01 |
| TNT-02 | F | P09' (mem), P29' (pg) |
| TNT-03 | F | P34b |
| INJ-06 | F | P18' |
| INJ-09 | F | P15', P18' |
| INJ-11 | F | P20', P23' |

## Appendix B: spec 12 crash matrix → package

| row | call site | fast test | integration |
|---|---|---|---|
| C1, C2, C7 | P23' | P34b replay | P46' |
| C3 | P17' | P34b replay | P46'; scenario C in P45' |
| C4, C5 | P17' | P34b replay | P46' |
| C6 | P21' | P34b replay | P46' |
| C8 | none | P34b replay | P46'; scenario A in P45' |
| C9 | P21' | P34b replay | P46' |
| C9b | P25' | P34b replay | P46' |
| C10 to C12 | P21' | P34b replay | P46'; scenario B in P45' |
| C13 | none (`answer:{q}`) | P34b replay with the real `ask_user` | P46' (D4) |
| C14 | P22' | P34b replay | P46' (D4) |
| C15 | `m4-runtime` | | |
| C16 | `m4-vault-wiring` | | |
| C17 | none | `ended_attempt_token_rejected` (P14'), `startup_reconciler_abandons_open_attempts_before_listener` (P34a'), `ended_turn_lookup_none_401` (P28'); pg `it_token_lookup_pg` (P35') | P46' |
| C18 | none | P34a' | P46' (both variants) |
| C19 | `m4-policy` | | |
| C20 | none | P34a' | P46' |
| C21 | none | P34a' | P46' (dispatcher and `exec:{id}` paths, no restart) |
| C22 | P23' | P25' `finished_attempt_not_rerun`; P34b replay | P46' |
| C23 | P17' (hook) | P17'; P34b replay | fast only |
| C24 | P25' | P34a' `undelivered_cancel_delivered_by_reconciler` | P46' |
| C25 | none | P34a' | fast only |
| C26, C27 | `m6-router` | | |
| C28 | none | P34a' | P46' |
| C29 | none | P17' `insert_after_end_turn_refused`; P34b replay | fast only |

## Appendix C: scripted CLI scenarios (owned by P40')

PLAN-v2 Appendix C, with four additions. Each scenario is chosen by `[[scenario:<name>]]` in the task prompt; each
turn's behaviour comes from its input (first turn, receipt, denial, outcome-unknown notice, or an answer). The
scripted variants run `daromadar init --accept-terms claude` in their own scratch installation, and their first
`serve` runs the due canary against the `canary` row (spec 11 §3.4, fourth check).

| scenario | behaviour | used by |
|---|---|---|
| `approve-once` | turn 1 calls `dev_effect_append {"line":"hello"}`; on a receipt it says done; on a denial it acknowledges the feedback; on an outcome-unknown notice it does not repeat | A1, A2, B1, B2, D; C8 to C12, C18 |
| `inline-approve` | as `approve-once`, waiting inside turn 1 | A3 |
| `notify-then-continue` | calls `notify_user`, then continues; a new attempt lists the completed call | C; C3; C5 |
| `paused-second-call` | after a PENDING_APPROVAL, a second tool call in the same turn | E |
| `text-only` | final text, no tool | C1, C2, F, F2 |
| `effect-in-turn` | an allowed `dev_effect_append` on the dispatcher path, optional `hold_ms` | C4, C21 (dispatcher path), C28 |
| `inline-wait-crash` | an Ask that waits inline (`inline_wait = "20s"`) | C6 |
| `pause-then-wait` | pauses and parks on a never-decided approval | C7, C24 |
| `held-exec` | `approve-once` with `hold_ms` on the `exec:{id}` path | C20, C21 (`exec:{id}` path) |
| `ask-user` (new; spec 11 §3.4 scenario G's marker) | turn 1 calls `ask_user`; the turn with the answer gives final text that quotes it | G (restart, second answer, deadline, cancel); C13, C14 |
| `sighup-mid-turn` (new, added by P46') | turn 1 calls `notify_user`, waits until a marker file the test names exists (at most 10 s), then calls `notify_user` again | P46' SIGHUP case |
| `result-completed`, `result-quota` | a completed result; a result with 429 and a `rejected` rate-limit event | C22 |
| `orphan-child` | keeps running after the daemon dies and repeats its call with the old token | C17 |
| `call-before-init`, `init-held-back`, `drop-and-resend`, `sigterm-resend` | the step P orderings of spec 11 §3.4 (F1 to F5) | P40' tests; available to P45' and P46' |
| `canary` (new, fourth check; no marker) | chosen when the prompt is spec 05 §4.10's canary prompt or has no marker: the templated PC-1 init, `OK`, no tool call, a success result with usage | the due canary at every scripted scenario's first `serve`; P40' tests |
