# Handoff: state of the work on 2026-12-23

This file lets anyone, a developer or a new Claude Code session on any machine, pick up the work where it paused on
2026-12-23. The owner paused the work to reboot the development machine and asked for every piece of work in flight
to be finished, committed, pushed and, where it was ready, merged into `main`.

Read in this order: section 1 (what and why), section 2 (where things stand), section 4 (what to do next). On a new
machine, do the setup of sections 8.1 to 8.4 before section 4. Sections 5 to 9 are reference. The specs in [`specs/`](../../specs/) stay the source of truth; this file and the plan files in
this folder point into them.

## 1. The goal and the milestones

daromadar is a self-hosted personal AI agent for macOS and Linux. It drives the official command-line tools of the
owner's AI subscriptions (Claude first; Codex and agy from M6). Every action the model wants to take passes a policy
check and, where the policy asks, the owner's approval; secrets stay in a vault the model never sees; web and file work
runs in a container sandbox (from M5); everything is written to a tamper-evident audit log. Four parts are built as
standalone Rust engines: zaamin (durable execution), nuqta (vector index), silsila (bi-temporal graph memory) and
tijori (vault).

| milestone | what it delivers | state on 2026-12-23 |
|---|---|---|
| M0 | workspace, gates, CI, automatic releases | done (on `main`) |
| step P | live probes of how Claude really behaves; results in the specs and `xtask/probes.toml` | done except the 4 probes of step Z1, which must pass before M2 closes (section 6.2) |
| M1 | zaamin (durable execution) in memory and on PostgreSQL | done (on `main`) |
| **M2** | **the first usable version: `daromadar init`, `serve`, `ask`, `runs`, `answer`, `audit verify`, `db migrate`, with Claude, crash-safe and audited; text only (owner decision 8)** | **in progress: 17 of 46 packages built; 11 on branch `m2-slice`, 6 more on `m2-slice-w3a` waiting for one fix (section 2.2)** |
| M2b | Claude session resume, the older MCP protocol revision, SSE responses | after M2 |
| M3 | tijori, silsila and nuqta cores (built, in draft PRs #19 to #21), then their storage adapters | cores built, not merged |
| M4 | memory, full policy, vault wiring, signed checkpoints, telemetry | not started |
| M5 | egress proxy, container sandbox, browser | not started |
| M6 | Codex and agy providers, routing, quotas, tribunal, API providers | not started |
| M7 | web console, operations commands | not started |
| M8 | remaining adapters, quantization, full security suite, docs; this is version 1 | not started |

M2 in plain words: you install daromadar, run `init` once, start `serve`, and `ask` Claude to do something. The run is
durable: if the daemon is killed, it resumes after a restart and never repeats an action whose outcome is unknown. M2's
tools are daromadar's own `ask_user`, `notify_user` and `artifact_read`, plus the dev-only `dev_effect_append`; file,
shell, web and browser tools come with M4 and M5. `approve --once` exits with code 8 at M2 (no tool asks for approval
yet). The full list is PLAN-v3 §1.1.

Work was paused from 2026-12-05 to 2026-12-22 (nothing ran in that time); this is why the dates in the plan files
jump.

## 2. Where things stand

### 2.1 Repository and pull requests

| item | state |
|---|---|
| `main` | `5b59edf` (release v0.0.16), unchanged since 2026-12-04 |
| PR #24 `fix/serde-json-advisories` | open, ready to merge: `verify --full` green (22 of 22) and five of the six CI checks green; the sixth, `test (macos-26)`, never got a GitHub runner (section 9.2). A lockfile-only update: serde_json 1.0.154 to 1.0.157 (RUSTSEC-2026-0649, -0650, -0659, published 2026-12-06) and serde 1.0.229 (yanked) to 1.0.230. Until it is on `main`, `cargo deny check` fails on every branch, and `main`'s nightly `integration-full` job failed every day from 2026-12-07 (UTC). |
| PR #22 `specs/step-p-results` | open draft, rebased onto #24 and pushed (head `fd348a3`). Its `verify --full` of 2026-12-23 passed fmt, clippy, deny, dag, the invariants and the fast tier, then failed `test-budget` on two tests (`xtask fixtures::tests::run_check_on_the_repository` 104 and 121 ms alone, `zaamin-core worker::tests_scenarios::promise_deadline_times_out_by_polling_only` 102 and 110 ms alone, the second one unchanged on `main`) while the machine's 1-minute load was between 30 and 120. Run the gate again on a quiet machine; if the first test is still over 100 ms there, move it to the `slow` module like its sibling `run_scrub_on_the_repository` (`43dffb1`); #23's gate (below) ran the same code and passed `test-budget`, which points to load. Merge condition from PLAN-v3 E2 still open: `xtask/probes.toml` names `crates/daromadar-providers/testdata/probes/claude/PC-2` as PC-2's fixture, but that directory does not exist; commit the scrubbed PC-2 fixture or record why PC-2 keeps none, before merging. Content: the step P results in the specs, the probe tooling and the scrubbed fixtures (entry step E2 of PLAN-v3). |
| PR #23 `spec/m2-decisions` | open draft, rebased onto #22 and pushed (head `1e5be49`; the same 42 commits and the same diff as before). Its `verify --full` of 2026-12-23 passed steps 1 to 14 of 22 (fmt, clippy, deny, dag, invariants, fast tier, `test-budget` with a total of 4.77 s and every test within 100 ms alone, coverage, doctests, slow tier, MSRV) at a load of about 120, and was stopped at step 15 to lower the load; run it again in full. After #22 is squash-merged, #23 still carries #22's commits: rebase it with `git rebase --onto origin/main fd348a3 spec/m2-decisions`, check that the PR base is `main`, run `verify --full`, push with `--force-with-lease`. Content: the M2 spec changes and owner decisions 8 to 14 (entry step E4). |
| PR #25 `docs/m2-handoff` | this file, the plan files, and the status lines in README and CLAUDE.md (docs only) |
| PR #19 `m3-silsila-core` | draft. Built and reviewed. Needs the #24 lockfile change, then `verify --full`. Known issue: `concurrent_writers_produce_gapless_revisions_and_whole_reads` took 87 to 123 ms alone at a 1-minute load of 8; spec 03 fixes its size (8 writers x 100), so it needs a measurement on a quiet machine or a faster write path, not a smaller test. |
| PR #20 `m3-tijori-core` | draft. Built and reviewed. **M2 needs it**: P15' uses `tijori_core::Scrubber` (entry step E5). Needs the #24 lockfile change, then `verify --full`, then merge, then a rebase of `m2-slice` onto `main` (PLAN-v3 §5.4) before P15' starts. Lead answers on its `age` advisories: [lead-answers-2026-12-03.md](lead-answers-2026-12-03.md). |
| PR #21 `m3-nuqta-core` | draft. Built and reviewed. Needs the #24 lockfile change, then `verify --full`. Not needed by M2. |

### 2.2 The M2 integration branch `m2-slice`

- `m2-slice` is on GitHub at `b79b9ec`: the 11 packages that had landed by 2026-12-04, plus the spec commits listed
  below and the lockfile change `5ca5dc9`.
- **`m2-slice-w3a`** (on GitHub, `6d6fa26`) is `m2-slice` plus the six W3a packages, rebased and merged by the
  lead on 2026-12-23. Every merge step compiled, but `cargo xtask verify` failed at clippy, so `m2-slice` was not moved
  (PLAN-v3 §5.3: a red landing is reset). The cause is a feature interaction, not a bug in the packages:
  `cedar-policy-core` 4.15.0, which P12 brings in, turns on serde_json's `preserve_order` feature. With it,
  `serde_json::Map` is an insertion-ordered `IndexMap` instead of a sorted `BTreeMap`. Two effects: (1) the console's
  `ApiFailure` (it holds an `ApiError` with a `details` map) grows to 144 bytes and clippy's `result_large_err` fails
  on every function that returns `Result<_, ApiFailure>` (22 errors in `api/approvals.rs`, `api/runs.rs` and
  `http/extract.rs` of `daromadar-console`); (2) JSON maps keep insertion order in every build that
  links cedar (the workspace-wide test run, the daemon) but sorted order in a build without it, so golden files or
  digests made from a `serde_json::Map` could differ between `cargo test -p <crate>` and the workspace run. Spec 00
  says nothing about `preserve_order` (R9 covers only `arbitrary_precision`), and spec 16 depends on it being off:
  §6.1 says a `serde_json::Map` keeps its keys sorted on the wire, §6.2 renders the text mirror in that order, and
  decision 66 records that turning `preserve_order` on "was not chosen". A daemon that links cedar breaks §6.1. See
  section 4 step 2 for the fix.
- It was cut from `18492f1`, a commit of the spec branch `spec/m2-decisions` as it was on 2026-12-04 (before #22 and
  #23 were rebased on 2026-12-23). It carries the content of #22 and #23 already, plus the cherry-picks `c61a142` (of
  #23's old `1a149e5`) and `fa72ac0` (of #22's old `43dffb1`). PLAN-v3 §5.4 allows two rebases of `m2-slice` onto
  `main`, one of them kept for GW3. Use the first one only after #24, #22, #23 and #20 are all merged (section 4 step
  3): `git rebase --onto origin/main 18492f1 m2-slice` (and the same for `m2-slice-w3a`, or rebase the fixed
  `m2-slice` only). `c61a142`, `fa72ac0` and the lockfile commit `5ca5dc9` should come out empty and be dropped.
  Push with `--force-with-lease`.
- Spec commits that exist only on `m2-slice` (they reach `main` with the M2 merge unless a spec PR takes them
  earlier): `a0969db`, `9615030` (spec 05 `certify()`, spec 13 `abandon_turn`, spec 11 §5.4 test database names, spec
  12 D-97/D-98, spec 08 §10 `AuditLogContractEnv`), `f5ba939` (fixture check for spec 08 vector UUIDs, spec 11 decision
  73), `7e0ea6f` (console listens on 127.0.0.1 only, spec 09 decision 62; spec 08 test sizes; spec 00 `subtle` row),
  `8b67713` (psm and stacker allowed under R7, owner decision 15), `0edb60a` (`Router::route` returns a `Result`,
  spec 05 decision 89), `b79b9ec` (`record_tool_outcome` is the only writer of `consecutive_tool_errors`, spec 13).
  `5ca5dc9` is the same lockfile change as #24.
- Tags: `m2-green` marks the last landing whose verify passed; it is a local tag at `1c6a1ac` (the W2a verify). The
  P05' certify follow-up (`8a44d16`, `e43a811`), P06b (`67c6fbd`..`c7803ce`) and the later spec commits landed after
  it without a verify, so `b79b9ec` itself has never had a green `cargo xtask verify`. Recreate it on another machine with `git tag m2-green 1c6a1ac`. `m2-freeze` (PLAN-v3 §5.3 step 7) has not been set yet: set it when
  the next verify on `m2-slice` is green, then open the draft PR `M2: end-to-end slice` from `m2-slice` so CI's
  PostgreSQL 16 job starts running on it.

### 2.3 M2 packages

Landed in `m2-slice` (11): P01 types, P02' api-audit, P03 api-policy, P08' tools-api, P04' pg-schema, P05'
api-providers, P06' api-runtime (as P06'a and P06b), P07' audit-mem, P27' console-api, P28' mcp-perimeter, P33'
audit-verify.

Built, reviewed, fixed and merged on `m2-slice-w3a`, waiting for the `preserve_order` fix (6, wave W3a of
2026-12-23): P16 providers-cli, P32' providers-routing, P12 policy-engine, P11' mem-ledger, P09' mem-tenancy-runs,
P10' mem-turns-questions. Each W3a package was built by an agent, reviewed by an
independent agent and fixed; what they reported is in [m2/w3a-agent-reports.md](m2/w3a-agent-reports.md). Their
branches (`m2-p<nn>-<name>`) are on GitHub as they were before the landing rebase; the rebased and merged commits are
on `m2-slice-w3a`.

Not started (29): see the matrix in section 5.

In flight: nothing. The spin-down let every agent finish.

## 3. What happened on 2026-12-23

- Found that `cargo deny check` failed everywhere because of three serde_json advisories and a yanked serde; opened
  #24 and put the same change on `m2-slice` (`5ca5dc9`).
- GitHub's macOS arm64 runners had a capacity shortage: the required `test (macos-26)` check of #24 was cancelled
  again and again with "The job was not acquired by Runner of type hosted even after multiple attempts" before it
  ran, from about 04:50 UTC on. The owner chose to keep waiting with no rule change (owner decision 16): the lead
  re-ran the job every 20 minutes and merges #24, then #25, as soon as GitHub runs it. Check
  `gh pr list --repo gro-jp/daromadar` for what is still open.
- Rebased #22 onto #24 and #23 onto #22. #22's `verify --full` failed only at `test-budget` under a very high machine
  load; #23's gate passed 14 of 22 steps and was stopped to lower the load (section 2.1). Both rebased branches are
  pushed.
- Ran wave W3a (P12, P09', P10', P11', the P32' follow-up, the P16 review) and merged all six onto `m2-slice-w3a`;
  verify found the `preserve_order` interaction (section 2.2).
- Settled one spec conflict (spec 13 `Done` vs `record_tool_outcome`, commit `b79b9ec`) and made the lead decisions in
  section 7.1.
- Published the plan files in this folder.

## 4. What to do next, in order

0. **On a new machine**, do the setup of sections 8.1 to 8.4 first.
1. **Start the machine's test services.** The PostgreSQL test server does not start by itself after a reboot
   (section 8.4).
2. **Fix the `preserve_order` interaction on `m2-slice-w3a`** (section 2.2). cedar-policy-core 4.15.0 cannot be
   used without the feature (owner decision 14 chose Cedar), so builds that link it will have insertion-ordered maps.
   This touches two specs: spec 00 (dependency features) and spec 16 (§6.1, §6.2, decision 66, which rely on sorted
   maps). Treat it under CLAUDE.md §7: write the options down, take the lead decision only if no owner choice is
   involved, record it in both specs, and tell the owner. The options:
   - (a) make every order-sensitive output sort its keys itself (spec 16's `render_text`, golden files, anything
     digested; `daromadar-types::canon` already sorts), so behaviour no longer depends on the feature; and
   - (b) in addition, turn the feature on explicitly so tests and binaries agree (`features = ["preserve_order"]` on
     the root `serde_json` row). A workspace-level feature also reaches the engine crates' manifests, so check that
     against spec 00's rules for the engines before choosing it.
   The lead's first reading: (a) is needed in any case; (b) is optional. Then shrink the console error (box
   `ApiError.details` or the error) so clippy passes, run the whole fast and slow tiers, and `cargo xtask verify`.
   When green: fast-forward `m2-slice` to the fixed branch, tag `m2-green`, push, then delete `m2-slice-w3a` locally
   and on GitHub, and the six `m2-p*` backup branches on GitHub (`git push origin --delete m2-slice-w3a
   m2-p09-mem-tenancy-runs m2-p10-mem-turns-questions m2-p11-mem-ledger m2-p12-policy-engine m2-p16-providers-cli
   m2-p32-providers-routing`).
3. **Finish the merges**, one at a time, each followed by its release run (CLAUDE.md §5 step 7; owner decision 16):
   #24 and #25 if `gh pr list` still shows them open (re-run a cancelled macOS job; it never ran a test); then #22
   (rebase on `main`, its PC-2 condition, `verify --full` on a quiet machine); then #23 (the `--onto` rebase of
   section 2.1, `verify --full`); then #20 (tijori-core, entry step E5: rebase on `main`, `verify --full`). Only then
   **rebase `m2-slice` onto `main` once** (section 2.2), run `cargo xtask verify`, tag `m2-green` and `m2-freeze`,
   push, and open the draft PR `M2: end-to-end slice` (PLAN-v3 §5.3 step 7). #19 and #21 can merge any time after
   #24; M2 does not need them.
4. **Make the spec edits the lead decided** (section 7.1) in one small `spec/...` pull request, or on `m2-slice`
   with a decision entry each.
5. **P15'** can start once step 3 has brought #20 into `m2-slice`.
6. **Start the next wave** with the workflow script (section 8.7), at most 4 packages building at once. In the order
   that unblocks the most:
   - **P13'** mem-approvals-cancel: all inputs built (on `m2-slice-w3a` until step 2). It also ports the P09'–P11' contract cases (section 7.1).
   - **P19'** policy-compiler: input P12 built. Feeds the daemon (P30') and approvals (P21').
   - **P20'** claude-stream: input P16 built. Heads the Claude harness chain (P24', P31, P40').
   - **P26** pg-core-audit: ready. Heads the store-pg chain (P29', P35', P38', P37').
   - **P15'** tools-results: once E5 (#20) is in.
   - Fillers when a slot is free: **P36'** mcp-server and **P39'** cli-client (both ready).
7. **Ask the owner** the questions of section 6.1 when their moment comes, one at a time, with the recommended option
   marked. The first one that will come up is the Claude version (section 9.2).

The critical path is the runtime chain: P13' and P15', then P14', P17', P21'/P22'/P23', P25', P34a', P41',
P45'/P46', then the close. It is 8 package steps long after W3a.

## 5. The M2 package matrix

Sources: [m2/PLAN-v3.md](m2/PLAN-v3.md) §3.2 (package table), §3.3 (entries), §4.1 (waves), §4.2 (critical path).
"Ready" counts package inputs only; entry-step inputs (E3, E5) are named in the inputs column.

| id | name | crate(s) | wave | inputs | state |
|---|---|---|---|---|---|
| P01 | types | daromadar-types, zaamin-core, xtask | W0 | main | landed |
| P02' | api-audit | daromadar-audit, daromadar-otel | W0 | main | landed |
| P03 | api-policy | daromadar-policy | W0 | main | landed |
| P08' | tools-api | daromadar-tools | W0 | main | landed |
| P04' | pg-schema | daromadar-store-pg, xtask | W1 | main; E3 | landed |
| P05' | api-providers | daromadar-providers | W1 | P01 | landed |
| P06' | api-runtime | daromadar-runtime | W1 | P02', P03 | landed (P06'a + P06b) |
| P07' | audit-mem | daromadar-audit | W1 | P02' | landed |
| P09' | mem-tenancy-runs | daromadar-runtime | W2 | P06', P07', P01 | built; on `m2-slice-w3a` |
| P10' | mem-turns-questions | daromadar-runtime | W2 | P06', P07' | built; on `m2-slice-w3a` |
| P11' | mem-ledger | daromadar-runtime | W2 | P06', P07', P03 | built; on `m2-slice-w3a` |
| P27' | console-api | daromadar-console | W2 | main | landed |
| P12 | policy-engine | daromadar-policy | W3 | P03; E3; owner decisions 14, 15 | built; on `m2-slice-w3a` |
| P13' | mem-approvals-cancel | daromadar-runtime | W3 | P09', P10', P11', P05' | **ready** |
| P15' | tools-results | daromadar-tools | W3 | P08'; **E5** (tijori-core, PR #20) | blocked by E5 |
| P16 | providers-cli | daromadar-providers | W3 | P05' | built; on `m2-slice-w3a` |
| P14' | dispatch-core | daromadar-runtime | W4 | P09'–P11', P13', P15', P01 | waits |
| P18' | context | daromadar-runtime | W4 | P09', P10', P08', P15', P05' | waits for P15' |
| P19' | policy-compiler | daromadar-policy | W4 | P12 | **ready** |
| P20' | claude-stream | daromadar-providers | W4 | P16, P05' | **ready** |
| P17' | dispatch-pipeline | daromadar-runtime | W5 | P13', P14', P15', P03, P12 | waits |
| P24' | claude-gate | daromadar-providers | W5 | P20', P16, P05', P01 | waits for P20' |
| P26 | pg-core-audit | daromadar-store-pg | W5 | P04', P07', P06', P03, P05' | **ready** |
| P30' | daemon-base | daromadar-daemon | W5 | P04', P09', P27', P19' | waits for P19' |
| P21' | approvals | daromadar-runtime | W6 | P17', P13', P19' | waits |
| P22' | questions-integrity | daromadar-runtime | W6 | P17', P10' | waits |
| P23' | turn-attempt | daromadar-runtime | W6 | P17', P18', P05' | waits |
| P29' | pg-control-a | daromadar-store-pg | W6 | P26, P09', P10', P01 | waits for P26 |
| P25' | workflow | daromadar-runtime | W7 | P21', P22', P23', P18' | waits |
| P31 | claude-cert | daromadar-providers | W7 | P24', P05', P01 | waits |
| P32' | providers-routing | daromadar-providers | W7 | P05' | built; on `m2-slice-w3a` |
| P35' | pg-ledger-approvals | daromadar-store-pg | W7 | P29', P11', P13', P14' | waits |
| P28' | mcp-perimeter | daromadar-mcp | W8 | P01 | landed |
| P33' | audit-verify | daromadar-audit | W8 | P07', P02' | landed |
| P34a' | recovery | daromadar-runtime | W8 | P25', P32' | waits |
| P38' | pg-policy-provider-stores | daromadar-store-pg | W8 | P26, P35', P03, P05', P13' | waits |
| P36' | mcp-server | daromadar-mcp | W9 | P28' | **ready** (filler) |
| P37' | daemon-init-serve | daromadar-daemon | W9 | P30', P29', P32', P31, P19', P33', P38' (may start without P38') | waits |
| P39' | cli-client | daromadar-cli | W9 | P27' | **ready** (filler) |
| P40' | scripted-cli | daromadar-providers, daromadar-cli | W9 | P24' | waits |
| P41' | daemon-wiring | daromadar-daemon | W10 | P34a', P37', P35', P38', P36', P31, P24', P15', P12, P27' | waits |
| P42' | cli-offline-harness | daromadar-cli, xtask | W10 | P36', P37', P39', P40' | waits |
| P34b | replay-matrix | daromadar-runtime | W10 | P34a' | waits |
| P43' | audit-catalog | daromadar-audit | W10 | P02', P07', P26 | waits for P26 |
| P45' | acceptance-live | daromadar-cli | W11 | P41', P42', P40' | waits |
| P46' | crash-matrix | daromadar-cli | W11 | P41', P42', P40', P34a' | waits |
| F1 | probe-followup (only if Z1 needs it) | as needed | W11 | Z1 results, P36' | not counted |
| D1 | docs-m2 | `docs/` only | close | every package | not counted |

How M2 closes (PLAN-v3 §6, spec 11 §3.4 and §7.3):
- **Gate windows**: GW1 (end of W4: `verify --full`, then the fast-tier total measured three times at a load below 4;
  owner question O9 if it is over 5 s), GW2 (end of W10: `verify --full`, the first real `verify --release`, a manual
  `init` and `serve` with the scripted CLI, scenario A1), GW3 (after the review and spec write-backs: rebase on
  `main`, `verify --full` and `verify --release`).
- **Acceptance**: scenarios A1, A2, A3, B1, B2, C, D, E, F, F2 and G of spec 11 §3.4 pass with the scripted CLI
  locally and in CI (P45'); every M2 crash row passes (P34b fast, P46' integration); all 50 M2 SEC rows green and
  `cargo xtask invariants --milestone M2` green.
- **Review**: `/code-review` at a normal level, area by area, then the consult round with codex and agy on the M2
  diff (one question file per area: runtime; store-pg; providers; mcp and tools; policy and audit; daemon and cli).
- **Spec write-backs** merged to `main` before GW3 (section 6.3).
- **Live close**: 14 Claude turns (owner decision 12) after the owner prepares the live installation (section 6.1).
- **Close checklist** (PLAN-v3 §6): `active = true` in `xtask/src/crates.rs` for the M2 crates, ratchet floors in
  `coverage-ratchet.toml`, `M2` appended to `closed` in `xtask/redteam.toml`, no "blocked: M2 cannot close" line in
  `cargo xtask probes list`, `P` also appended to `closed` once Z1 is settled, the docs drop "planned" for the M2
  commands, then the `M2: ...` PR is reviewed, merged
  and released.

## 6. Open items

### 6.1 Owner decisions still to come

Ask them one at a time when their moment comes, with the options and the recommended one marked (CLAUDE.md §7).

| id | when | question | recommended |
|---|---|---|---|
| Claude version | before Z1 and the live close | Claude Code updated itself: the `claude` on PATH is now 2.1.355. 2.1.332, the version step P certified, is still installed on the original machine (`~/.local/share/claude/versions/2.1.332`) but not on a new one. Run Z1 and the live close on 2.1.332 through `--cli-bin` (as owner decision 3 pins the binary), or on the current version (spec 05 §4.10 certifies a new version)? | decide with the owner at that time; pinning 2.1.332 keeps step P's results directly comparable, the current version is what the owner will actually run |
| Z1 | before M2 closes, ideally early | May the lead run the 4 probe turns (ledger 35 to 39 of 40)? Each run needs a fresh yes (spec 11 G4). | yes, early, so a refuted result can still change the plan |
| O9 | GW1, only if the fast-tier total is over 5 s at a load below 4 | (a) a new total sized to the measured test count, judged only at load 4 or below; (b) per-crate totals; (c) keep 5 s and move tests to `slow` | (a) (PLAN-v3 §8) |
| OQ-P (optional) | after GW2 | May a local dev build run with the real `claude` as an early preview (about 3 turns)? | no, so that the Claude turns stay reserved for the live close |
| live close | at the close | 14 Claude turns; the owner prepares a dedicated data directory and database, runs `init` on a terminal, types `I accept` and logs in. The lead never runs `init` or accepts the terms for the owner. | — |
| OQ3, OQ6 | before M4 | not needed for M2; see PLAN-v3 §8 | — |

Already answered: owner decisions 1 to 16 in [owner-decisions.md](owner-decisions.md).

### 6.2 Probes owed (step Z1)

All four are `pending` with consumers `["M2:close"]` in `xtask/probes.toml`:

| id | question |
|---|---|
| PC-4 | `--restricted` plus the environment switches stop CLAUDE.md, user skills, plugins and auto memory |
| PC-8 | the per-server `timeout` in a `--mcp-config` file is honoured (one 75 s call) |
| PC-9 | a 49,000-character tool result reaches the model intact |
| PR-16-08 | Claude accepts every published schema (`propertyNames`, `format`, `pattern`, `additionalProperties: false`) |

Command (follow [running-live-probes.md](../developer-guide/running-live-probes.md)): first
`cargo xtask probes run --milestone P --dry-run --cli-bin <versioned claude file> --model claude-sonnet-5-5 --only PC-4
--only PC-8 --only PC-9 --only PR-16-08`, which must print `35 of 40 used: would fit`, then the same without
`--dry-run`. The model is the one of owner decision 7; `--cli-bin` pins the binary (owner decision 3; see the Claude
version question in 6.1). The turn ledger is `<data>/probes/turns.toml` in the daromadar data directory, not in the
repository: on a new machine, carry it over (or recreate it with 35 turns used under label P), and the owner logs in
to the probe profile again (step 1 of the live-probe guide). Until they pass, the cautious choices of owner decision 7 stay: tool results at most
45,000 characters, no reliance on the per-server timeout, no `propertyNames` or `format` in published schemas.
`cargo xtask invariants --milestone M2` fails while any of the four is pending.

### 6.3 Spec write-backs before M2 closes

Collected in [m2/spec-m2-types-notes.md](m2/spec-m2-types-notes.md), the last column of
[m2/landing-log.md](m2/landing-log.md) and [m2/w3a-agent-reports.md](m2/w3a-agent-reports.md). They go into one
`spec/m2-types` pull request (PLAN-v3 S32) merged before GW3. The main groups:
- types the packages defined that the specs only name (spec 00 §15.7 auth-row field structs, spec 08 §11 telemetry
  setup, spec 16 §2.4 `McpServerParts.entropy`, spec 13 `MigrateError`);
- store conventions from W3a: the constraint names for input rules without a DDL name (`runs_taint_source`,
  `put_turn_input`, `put_summary`, `end_turn_not_started_vendor_session`, `end_turn_not_started_outbox`,
  `record_question_turn`), the `receipts` key of a stored turn input, the redaction content shape, the
  `record_question` check order, the `once_grant` stale-state entity, and the other P10' items;
- policy (P12): the policy hash domain `daromadar.policy` in spec 00 §10.4 and the `daromadar.policy-config.v1`
  record, the `op` fact taken from the tool name (spec 07 §4.1), truth-table rows 14 and 15 placed at m4-policy for
  their SoftBudget values, `destination_trusted` computed from M2;
- providers: rustix and tempfile rows in spec 00 §12 still say "Probe" (their facts are settled: rustix 1.1.6,
  features std and process, safe API only; tempfile 3.27.0, dev-only).

### 6.4 Items handed from landed packages to later ones

The full list is in the landing log and the agent reports. The ones the next wave meets first:
- **P13'**: the approval store, `request_cancel`, `abandon_turn`, `new_for_tests`, the thin `impl XStore for
  MemControlStore` blocks, and running `assert_control_store_contract!`; plus porting the P09'–P11' cases into the
  contract groups (section 7.1) and closing the `runs_policy_version_id_fkey` check with
  `store::mem::policy::policy_version_exists`. Closing that check means the testkit `new_run` fixture (a
  `PolicyVersionId` with no row) must record a policy version first.
- **P17'**: adds `PolicyPort::reevaluate_for_execution`, its fake and `impl PolicyPort for PolicyEngine` in one change
  (section 7.1).
- **P19'**: everything of the P12/P19' split that P12 did not build (landing log, row "P12/P19' split").
- **P34a'** (the router adapter): wrap `daromadar_providers::Router` in the runtime's `RoutePort` with the error mapping
  in the P32' report; the `Corrupt` variant needs a spec decision first (section 7.2).
- **P29'** (pg control store): return exactly the same constraint names and error values as the mem store (section
  6.3).
- **P35'** (pg ledger): match the mem ledger: `StaleState { entity: "once_grant" }` for a once grant that cannot be
  consumed, a stored `Failed` result labelled `untrusted`, and `volume_taint` refused with
  `Constraint { name: "sandbox_volumes" }` until m5-sandbox (P11' report).

This list names the items the next wave meets first; the agent reports and the landing log hold the full list.

## 7. Decisions

### 7.1 Lead decisions of 2026-12-23 (no owner choice; none weakens an invariant or an exit test)

1. Spec 13 `CallTransition::Done` writes only `runs.taint`; `BudgetStore::record_tool_outcome` is the only writer of
   `runs.consecutive_tool_errors`. Spec 13 said both, which would count every tool error twice. Done: `b79b9ec`.
2. Spec 05 decision 89: `Router::route` returns `Result<RouteDecision, StoreError>`; the runtime's `RoutePort` passes
   the error on as `RuntimeError::Store`. Done: `0edb60a` and P32'.
3. The P09'–P11' store cases were written as direct tests of the inherent methods; **P13' ports them into the
   contract groups** when it adds the trait impls and `new_for_tests`, so they run at once and coverage does not drop.
   If P13' needs `ContractEnv` to expose the audit, outbox and notification rows for the cases that assert them, it
   proposes the change and the lead decides (ContractEnv is a frozen interface).
4. `end_turn` with `run_vendor_session = None`: **follow spec 13 (store NULL, so the next turn replays)**. Spec 13
   owns the trait and replay is the safe default; the mem store already does this. To do: edit spec 12 §4.1 (the
   `AttemptEnd` comment "None leaves it unchanged") and spec 12 §18 (the `end_turn` row) to match, with a decision
   entry.
5. `PolicyPort::reevaluate_for_execution` is added by **P17'** (dispatch-pipeline), together with its fake and the
   `PolicyEngine` impl, as one spec 11 W5 change.
6. The mem store's missing `runs_policy_version_id_fkey` check is closed by **P13'** with P11's
   `policy_version_exists` (a read with no side effects).
7. P12 is about 5.55k lines, just over the 5.3k mark; it was landed whole because everything in it was built and
   reviewed.

### 7.2 Decisions still open for the lead (spec work, then ask the owner only if a choice is theirs)

- **Policy facts on the mem audit chain** (P11' report): spec 07 §15 keeps `PolicyAuditFact`s in lists on the mem
  stores, while the pg store turns them into audit events in the same transaction, and spec 13 says both chains hash
  alike. Needed: a spec 13 §12 / spec 08 §4.4 write-back that says MemControlStore converts facts the same way, fixes
  the chain and actor of `policy.activated` and of a `control.mac_invalid` on `policy_versions`, and assigns the one
  fact-to-event mapping to a package (for example P13', next to the provider fact mapping).
- **`daromadar_providers::StoreError::Corrupt`** has no counterpart in the runtime's `StoreError` (P32' report).
  Options: a spec write-back naming the mapping (recommended by the agent), `Constraint`, or `Backend{XX001}`.
- **P09' choices to confirm for pg parity** (create_run with an id that exists in another workspace returns
  `AlreadyExists`; `set_run_status` accepts a non-terminal status to itself with another `status_detail`): see the
  P09' report.
- **Optional P09' request**: a pre-append step in `MemControlStore::transact` so that `bootstrap_workspace`'s `Emit`
  rows are checked after the workspace rows exist (cannot happen at M2).
- **P10' item to confirm**: `end_turn` sets `runs.usage_incomplete` for every outcome except `not_started` with
  unavailable usage, including `interrupted` with `prompt_sent = false` (spec 13 exempts only `not_started`).
- **The `preserve_order` decision** of section 4 step 2.

## 8. Resuming on another machine

The original machine is an 8-core Intel Mac. Its paths (`/Volumes/data/daromadar` for the main checkout,
`/Volumes/data/wt/<branch>` for the worktrees) appear in the plan files and the workflow scripts; map them to your own
folders.

### 8.1 Prerequisites

| what | version | source |
|---|---|---|
| OS | macOS 14 or later (Intel or Apple silicon), or Linux (x86_64, aarch64) | spec 10 §1 |
| git and the GitHub CLI `gh` | a `gh` logged in to the `gro-jp` account (`gh auth token --user gro-jp`) | — |
| C compiler | Xcode Command Line Tools, or gcc/clang (`ring` needs one) | CONTRIBUTING.md |
| Rust via rustup | 1.100.1 with rustfmt, clippy, llvm-tools-preview; 1.94 for the MSRV check | `rust-toolchain.toml`, spec 00 §7 |
| cargo-deny, cargo-llvm-cov, cargo-nextest | 0.22.2, 0.9.2, 0.9.152 (`cargo xtask install-tools`) | `xtask/src/tools.rs` |
| PostgreSQL | 16 or later (18 on the original); `psql` on `PATH` | spec 11 §5.3 |
| zsh | the helper scripts use `#!/bin/zsh` | `docs/plan/tools/` |
| Claude Code | runs the package workflows | `docs/plan/m2/workflows/` |

The vendor CLIs (`claude`, `codex`, `agy`) are not needed to build: package agents never run them. Live probes and
live tests need the owner's yes and follow
[docs/developer-guide/running-live-probes.md](../developer-guide/running-live-probes.md). On an Intel Mac, Homebrew
has no PostgreSQL 17 or 18 bottles for macOS 26; use Postgres.app, the official installer or a source build.

### 8.2 Clone and worktrees

One checkout of `main`; every other branch gets its own worktree next to it (spec 11 §4).

```bash
git clone https://github.com/gro-jp/daromadar && cd daromadar      # the main checkout
REPO=$PWD; WT=$REPO/../wt; mkdir -p "$WT"
git worktree add --track -b m2-slice "$WT/m2-slice" origin/m2-slice
git -C "$WT/m2-slice" tag m2-green 1c6a1ac
git worktree add --track -b m2-slice-w3a "$WT/m2-slice-w3a" origin/m2-slice-w3a      # section 4 step 2
git worktree add --track -b docs/m2-handoff "$WT/docs-m2-handoff" origin/docs/m2-handoff  # until #25 is merged
git worktree add "$WT/step-p-results" specs/step-p-results     # #22, for its gate
git worktree add "$WT/m2-decisions" spec/m2-decisions          # #23
git worktree add "$WT/m3-tijori-core" m3-tijori-core           # #20 (E5)
```

Until #25 is merged, `docs/plan/` exists only on the `docs/m2-handoff` branch: read and update the plan files there,
and point the workflow script's plan paths at that worktree (package worktrees cut from `m2-green` do not have
`docs/plan/`). On the original machine the worktrees are `/Volumes/data/wt/m2-slice`, `/Volumes/data/wt/m2-p<nn>-<name>`,
`/Volumes/data/wt/step-p-results`, `/Volumes/data/wt/m2-decisions`, `/Volumes/data/wt/fix-serde-json`,
`/Volumes/data/wt/docs-m2-handoff` and one per engine branch.

Package branches are named `m2-<pid>-<name>`: the id in lowercase without the prime (`P32'` becomes
`m2-p32-providers-routing`). For a new package: `git -C "$REPO" worktree add "$WT/m2-<pid>-<name>" -b
m2-<pid>-<name> m2-green`, write its base sha into the landing log, and copy `.config/it.env` into it. A build cache
can be seeded with `cp -c -R "$WT/m2-slice/target" "$WT/<new>/target"` (APFS clone; on Linux `cp -R
--reflink=auto`).

From now on, keep the landing log and the other plan files up to date in `docs/plan/` and publish them through a
`docs/...` pull request. The copies under `/Volumes/data/wt/m2-plan/` on the original machine are no longer the
current ones.

### 8.3 Toolchain

```bash
cd "$WT/m2-slice"
rustup toolchain install           # 1.100.1 and its components
cargo xtask install-tools          # the three cargo tools at their pinned versions, plus toolchain 1.94
cargo build --workspace --all-targets --locked
```

### 8.4 PostgreSQL test server and `.config/it.env`

One server, used only for tests, serves every worktree: data directory `$WT/.pgdata-it`, address 127.0.0.1:55432.

```bash
PGBIN=<bin directory of PostgreSQL 18>
"$PGBIN/initdb" -D "$WT/.pgdata-it" -U postgres -A scram-sha-256 --pwprompt     # once
"$PGBIN/pg_ctl" -D "$WT/.pgdata-it" -l "$WT/.pgdata-it/server.log" -o "-p 55432 -c listen_addresses=127.0.0.1" start
```

The server does not start by itself after a reboot; run the `pg_ctl ... start` line again (`pg_ctl ... status` shows
whether it runs). On the original machine `PGBIN` is `/usr/local/opt/postgresql@18/bin` and the data directory is
`/Volumes/data/wt/.pgdata-it`.

Each worktree has an untracked, git-ignored `.config/it.env` (mode 0600) with one line,
`DAROMADAR_IT_PG_URL=postgres://<role>:<password>@127.0.0.1:55432/postgres`. Write it with an editor; never print or
commit it; copy it into each new worktree with `install -m 600`. The role must be able to create databases and roles
(CONTRIBUTING.md). Check the setup with `set -a; . .config/it.env; set +a`, then `cargo xtask it-setup` and the
store-pg integration tests. `cargo xtask verify --full` loads the file itself and fails if the server is missing.

### 8.5 Verification

| when | command |
|---|---|
| after every task and every landing | `cargo xtask verify` (the ten steps of CLAUDE.md §4); while agents build, prefix `CARGO_BUILD_JOBS=2 nice -n 10` |
| before merging a code PR | `cargo xtask verify --full` on the rebased branch (22 steps) |
| milestone close | `cargo xtask verify --release` |

Under load, `test-budget` re-runs each over-budget test alone and reports the 5 s total as "not measurable" when the
1-minute load at the start was above half the physical cores; the total is judged only on a quiet machine.

### 8.6 Helper scripts in [tools/](tools/)

| script | usage | what it does |
|---|---|---|
| `gate-when-quiet.sh` | `[Q1=.. Q5=..] gate-when-quiet.sh <worktree> <log>` | sources the worktree's `.config/it.env`, waits up to 3 h for the 1- and 5-minute loads to fall below Q1/Q5 (default 6/9), runs `verify --full` into the log, prints `exit N` and the summary. It exits 0 even when the gate fails: read the `exit N` line |
| `budget-when-quiet.sh` | `<worktree> [max-minutes]` | waits for a load below 3/4, runs a fresh fast tier, then `cargo xtask test-budget` (for GW1 and O9) |
| `wait-checks.sh` | `<pr>` | waits for the six CI checks of a PR |
| `wait-release.sh` | `<merge sha>` | waits for the release run of a merge |

They read the load with macOS `sysctl -n vm.loadavg` (on Linux use `/proc/loadavg`), expect cargo in
`$HOME/.cargo/bin`, and use `GH_TOKEN=$(gh auth token --user gro-jp)` for the repository `gro-jp/daromadar`. The
thresholds suit 8 physical cores.

### 8.7 Running package agents

[m2/workflows/m2-wave2.js](m2/workflows/m2-wave2.js) is a Claude Code Workflow script: for each package it runs an
implementing agent, an independent read-only review, and a fix pass. Before using it, change the `/Volumes/data/...`
paths in it (`grep -n /Volumes/data` lists them): the worktree root, the plan files (now in `docs/plan/m2/`) and the
main checkout. The script does not create worktrees.

Arguments: `{ base, wave, limit, pkgs: [{ pid, name, crates, extra?, task?, skipImpl?, light?, head? }] }`. `base`
is the `m2-slice` commit the worktrees were cut from; `limit` (default 4) is how many packages build at once (spec 11
W6); `extra` appends the lead's decisions to the brief; `task` replaces the default build instructions (for
follow-ups); `skipImpl` runs only review and fix; `light` does not count against the limit. Agents run cargo as
`CARGO_BUILD_JOBS=2 NEXTEST_TEST_THREADS=4 nice -n 10 cargo ...`, run only scoped checks, commit on their branch, and
never push, merge, tag, run gates, live tests or probes. Workflow agents cannot receive messages while they run;
decisions they ask for go into the next brief.

### 8.8 Landing a package (PLAN-v3 §5.3)

```bash
cd "$WT/m2-<pid>-<name>" && git rebase m2-slice
cd "$WT/m2-slice" && git merge --ff-only m2-<pid>-<name>
CARGO_BUILD_JOBS=2 nice -n 10 cargo xtask verify
# red: git reset --hard ORIG_HEAD and hand the failure back; green:
git tag -f m2-green
GH_TOKEN=$(gh auth token --user gro-jp) git -c credential.helper= \
  -c 'credential.helper=!f() { echo username=gro-jp; echo "password=$GH_TOKEN"; }; f' push origin m2-slice
```

Then remove the package worktree and branch (`git worktree remove "$WT/m2-<pid>-<name>"`, `git branch -D
m2-<pid>-<name>`; PLAN-v3 §5.3 step 5) and add a row to [m2/landing-log.md](m2/landing-log.md). Rebase conflicts: shared lists (module lists, re-exports,
README rows) keep both sides' lines in sorted order; `Cargo.lock` takes `m2-slice`'s file and lets a build add the
branch's entries; a code conflict goes back to an agent.

### 8.9 Pull requests and releases

Every change goes through a pull request (CLAUDE.md §5): branch from `main`, keep it to one topic, run `verify --full`
on the rebased branch for code, self-review (`gh pr diff`, then `/code-review` at a normal level), wait for the six
required checks, squash-merge, then wait for that merge's release run before the next merge. Use the gro-jp token per
command (`GH_TOKEN=$(gh auth token --user gro-jp) gh ...`). Never push to
`main`; force-push only your own unmerged branch, with `--force-with-lease`.

## 9. Rules and known issues

### 9.1 Rules that hold in every session

- `CLAUDE_CONFIG_DIR` is never exported globally; it goes only on the single daromadar command that needs it (owner
  rule).
- Never read, copy or print vendor credentials (`~/.claude`, `~/.codex`, `~/.gemini`, the keychain; INV-07). Never
  open raw probe recordings; they hold personal data. Use only the scrubbed fixtures under `crates/*/testdata/`.
- No personal data of the owner in commits, pull requests, fixtures or requests to outside services.
- Owner gates (spec 11 G4) need a fresh yes each time, with the count stated first: Claude turns (probes, preview,
  live tests), API spend, installing Colima, launchd or systemd, writing to the login keychain.
- Stop and ask when two specs disagree on something that is the owner's choice, when an exit test or invariant would
  weaken, or for an unlisted dependency, licence exception, integration variable, repository setting or scope change.
  One question at a time, with the recommended option marked.
- Never weaken a gate; never re-run a failing test hoping it passes by luck (a CI job that never got a runner is not a
  test failure and may be re-run). Never stop processes this session did not start.

### 9.2 Known issues and risks

- **Claude version**: see section 6.1. The installed Claude Code updates itself; spec 05's certification and canary
  handle a new version, and `--cli-bin` can pin a versioned binary for probes.
- **GitHub macOS arm64 capacity**: on 2026-12-23 the required `test (macos-26)` check could not get a runner for
  hours. A cancelled job with that message has not run any test; re-run it later.
- **Fast-tier total budget** (5 s): on branch `specs/step-p-results` (1,338 tests) a fast-tier run on a quiet
  machine on 2026-12-23 took 4.01 s (nextest's junit report). `m2-slice` already had 2,041 tests at W2a and took 8.07 s
  at a load of 17 (not judged). Owner question O9 is close to certain at GW1.
- **Machine load**: full gates run best when the machine is otherwise idle (section 8.6).
- **silsila test timing** (PR #19): see section 2.1.

### 9.3 Estimate

29 of 46 M2 packages remain, in about 8 more waves of up to 4 packages on the critical path, then the close (gates,
review and consult round, spec write-backs, the live close). With the lead running continuously on one shared
machine, that is roughly 1.5 to 2.5 weeks of work to a usable M2. Version 1 (M8) is several weeks after that.
