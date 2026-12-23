# M2 plan, version 2: end-to-end slice

Written 2026-12-04 for the M2 orchestrator. It replaces `PLAN.md` and answers every point of `CRITIC.md`.

Sources:
- Specs 05, 11, 14 and 16 from the `specs/step-p-results` worktree at HEAD 857749f, plus the uncommitted edits in that
  worktree (draft spec 11 decision 63, spec 05 decision 72 refinement, spec 14 decisions 63 and 64,
  spec 00 PZ-00-7, spec 09 decision 56). These edits are another session's work in progress. The plan names them
  "draft" wherever it depends on them.
- All other specs from `main` at 5b59edf.
- `xtask/probes.toml`, `xtask/redteam.toml` and `xtask/src/crates.rs` as they are in `step-p-results`.

Nothing in any repository was changed to write this plan.

## 0. Summary

M2 is about 177,000 lines of Rust, SQL and tests (85k code, 92k tests) in 12 crates plus xtask. Version 2
cuts it into **47 work packages**. Each package fits in one agent session: at most about 5,000 lines of code and
tests. The packages run in **12 build waves (W0 to W11)** of at most 4 packages each. A close wave (W12) follows.
Every package is a local branch. It lands in the integration branch `m2-slice` by rebase and fast-forward. One pull
request, `M2: end-to-end slice`, goes from `m2-slice` to `main` at the close.

What changed from version 1:
- The packages are smaller. Version 1 had 24 packages, and 15 of them were over 6,000 lines. Version 2 has 47
  packages, each under 5,000 lines (§6, sizes in each entry).
- The entry rules follow the owner decisions of 2026-12-03 and 2026-12-04 (§2). O1 is gone. Four Claude probes block
  only the close, and the plan builds the cautious side of each.
- The group Z probes that blocked the start are settled before wave 0 (E3). Version 1 settled them inside packages,
  which spec 11 §3.2 does not allow.
- Interfaces that version 1 left unfrozen are now frozen: the audit event catalogue and checkpoint types (P02), the
  `Router` signatures and `TERMS_QUOTE_SETS` (P05), and the runtime seams `PolicyPort` and `RoutePort` (P06).
- The order is fixed. Each test sits in the package that has all the code it needs, and each crash point has one
  owning package (§4.6).
- The lists are explicit: spec 13's contract cases (Appendix A), spec 12's test suites (Appendix B) and the scripted
  CLI scenarios (Appendix C), each marked M2 or deferred.
- The traceability table covers every spec 11 §3.4 Deliverable and Exit item, every M2 SEC row and every spec 12
  crash-matrix row (§12).

Schedule length: 47 packages on 4 slots need at least 12 waves, and the schedule reaches that bound (§7). The longest
dependency chain is the runtime: P06 → P09/P10/P11 → P13/P14/P15 → P17/P18 → P21/P22/P23 → P25 → P34 → P41 → P45 to
P47. It has two waves of slack, because store-pg starts in wave 2. The packages with no slack are the late daemon and
CLI ones (P30, P33, P37, P38, P39, then P41, P42, P44), so P33 and P39 take any slot that frees early.

Owner questions still open: O2 to O11 (§10.1). Ask O2, O4, O5 and O11 before wave 0. Ask O3, O6, O7 and O8 before
the first package that needs each answer.

## 1. Starting point (checked 2026-12-04)

| item | state |
|---|---|
| `main` | 5b59edf. M0 and M1 are done. `daromadar-types` has 6.7k lines, `zaamin-core` 28.5k, `zaamin-pg` 9.8k. Every M2 crate is a 2-line skeleton |
| `specs/step-p-results` | HEAD 857749f, 19 commits ahead of `origin/main` and 1 behind, so it needs a rebase before its pull request. The commits a782415 (`:close` consumers), 3150d2d (P-CL-20 `confirmed`, P-SYS-01 `changed`) and 857749f (M2 starts before PC-4, PC-8, PC-9 and PR-16-08) are committed. Uncommitted, being edited now: specs 00, 05, 09, 11, 14, 16, and xtask `invariants.rs`, `probes.rs`, `probes/registry.rs`, `lib.rs`. The edits add draft spec 11 decision 63 (the 11 group Z probes settled from sources and a local PostgreSQL 18.7 test) and the probe part of `cargo xtask invariants --milestone` |
| worktrees | `m3-nuqta-core`, `m3-silsila-core`, `m3-tijori-core` (18 ahead, 0 behind `origin/main`) and `step-p-results`. All four build slots are taken |
| tijori-core | `m3-tijori-core` has `Scrubber`, `register_ephemeral` and `stream()` in `crates/tijori-core/src/scrub/`. M2 reaches them through `daromadar-tools` (spec 00 R6) and from `daromadar-daemon` |
| probes C and M | P-CL-20 is `confirmed`: the gate stays after the prompt (spec 05 decision 80). P-SYS-01 is `changed`, and its Linux half is done (`p_sys_01_records_the_linux_formats`, spec 05 decision 81). PC-4, PC-8, PC-9 and PR-16-08 are `pending` with consumer `M2:close`. PC-2 is `confirmed`, but its fixture directory does not exist |
| probes Z, consumer `M2` | Committed state: 11 are `pending` (PZ-00-7, PZ-07-2, PZ-07-3, PZ-09-1, PZ-09-11, PZ-13-2 to PZ-13-5, PZ-14-2, PZ-16-1). Draft decision 63 settles all 11. PZ-07-1 and PZ-07-4 (`m4-policy`) and PZ-13-6 (`m4-memory`) are `pending`, and M2 code would use them (E3) |
| fixture directories | Exist: claude PC-1, 3, 5, 6, 7, 10, 11, 12, 14, P-CL-10, P-CL-19; mcp `claude-2.1.332`, `rmcp-3.12.0`. Missing: PC-2. P-CL-20 has no fixture on purpose (spec 11 decision 62) |
| xtask | `invariants` is a stub, plus the draft probe part. `schema-snapshot` is a stub. `RELEASE_CHECK_ENABLED = false`. `redteam.toml` has 51 M2 rows and `closed = ["M0", "M1"]`. SEC-DSP-03's tests exist. `crates.rs`: otel is `M4`, inactive |
| toolchains | 1.100.1 (pinned), 1.94 (MSRV), 1.97.1, stable |
| PostgreSQL | 18 is installed locally, 16 is not. There is no container runtime. CI's `integration (PostgreSQL 16)` job covers 16 |
| fast tier | 4.821 s recorded on 2026-12-01 at load 5.13, so the figure is not judged. The budget is 5 s total, before M2 adds about 1,500 tests |
| disk | A worktree's `target/` is about 10 GB |

## 2. Owner decisions already taken, and how the plan applies them

| date | decision | where it lands in this plan |
|---|---|---|
| 2026-12-03 (spec 05 decision 72, spec 14 decision 63) | Suppose an init's `agents`, `plugins`, `skills` or `slash_commands` only lack entries, nothing is extra, and every other checked field is right. Then the gate stays closed and the next `assistant` or `result` line decides. If that line is the CLI's own `authentication_failed` line, the end is `AuthRequired`: the turn is stopped, not counted, and the provider stays certified. Model output is a `LockdownViolation`, and so is an extra entry. The draft decision 63 adds two details. `user`, `rate_limit_event`, `system/*` and `command_lifecycle` lines are read past. If `apiKeySource` is also `none` against another baseline, row 3 decides (`AuthRequired`) | P24 builds spec 05 §5.5 rule 2 row 2 and the SEC-LOCK-13 (e) cases: `claude_logged_out_after_init` with the baseline's agents, the same with `web-fetch` missing then `authentication_failed` (`AuthRequired`, also after a `user` acknowledgement, a `rate_limit_event` and a `system` line, and with row 3's fault), then model output or `tool_use` (violation), then an extra agent (violation). P23 tests the runtime side (`missing_init_evidence_is_no_violation`: `AuthRequired` → `Reroute`, no `stop_violation`). The spec 11 §3.4 Exit wording that contradicted this is fixed in the draft (spec fix S37) |
| 2026-12-04 (spec 11 decision 62, spec 05 decision 82, spec 16 decision 68) | M2 starts now. PC-4, PC-8, PC-9 and PR-16-08 run later, when the usage limit allows, 4 turns (35 to 39 of 40). They must be run and settled before M2 closes. A `not-run` status needs a new owner decision. A `refuted` or `changed` result that changes an M2 exit test goes back to the owner (G3). Until then M2 builds the cautious side | Cautious side. **P08**: the published schemas carry no `format` and no `propertyNames`. `artifact_read.artifact_id` loses `format: uuid`, and the handler still checks the UUID. A `propertyNames` takes §5.4.18's fallback; no M2 tool uses one. The goldens `tools_list.json` and `catalog_digest` match this. **P15**: `max_result_chars` stays 45 000 and nothing sets or relies on the 50 000 cap. The boot check `≤ 50 000` stays. **P24**: `mcp.json` still carries the generated `timeout` (spec 16 §4.4), but no code or test relies on Claude honouring it. **P30**: spec 16 §10's boot check `approval.inline_wait < 50s`. **P47 and the close**: SEC-LOCK-12 keeps every canary of its spec 14 row. **Close wave**: step Z1 runs the four probes, and package F1 applies a passing or failing result (§8) |

## 3. Before wave 0: entry steps

| step | what | who | blocks |
|---|---|---|---|
| E1 | The owner answers the open questions (§10.1) one at a time with `/ask`. Before wave 0: O2 (slots), O4 (ControlStore scope), O5 (scope the specs force), O11 (process). The others before the package that needs each: O7 before P23 (wave 5), O3 before P30, O6 before P31, O8 before P27, O9 after wave 4, O10 any time | owner, orchestrator | wave 0 |
| E2 | Finish the in-flight work in `step-p-results`: specs 00, 05, 09, 11, 14, 16 (draft decision 63), the probe part of `invariants`, and the registry results of the 11 Z probes. Commit it. Commit the scrubbed PC-2 capture (`cargo xtask fixtures scrub`, read before commit; raw recordings can hold personal data), or record why PC-2 keeps no fixture. Rebase on `origin/main`, open the pull request, review, merge, wait for the release run | the session that owns `step-p-results` | E4, E7 |
| E3 | Settle the remaining group Z probes that M2 code will use, from primary sources and with no quota, the same way draft decision 63 did. **PZ-07-1**: the `cedarschema` spelling of `ipaddr` and the `entity X = { … }` form, by parsing spec 07 §3's exact text with the pinned `cedar-policy` in a scratch crate. P12's schema test S1 needs it. **PZ-07-4**: on a Deny caused by a forbid, `Diagnostics::reason()` lists the satisfied forbids. P12's test E3 needs it. **PZ-13-6**: a `STORED` generated column with `to_tsvector` and a constant `regconfig` is immutable, checked on local PostgreSQL 18 plus the PostgreSQL 16 manual. Migration 0008 needs it if O5 brings all nine migrations into M2. Record each result line with its source. A result that differs from the spec updates the owning spec first. Then `cargo xtask probes list` must print no `blocked: M2 cannot start` line. If a PostgreSQL 16 half cannot be settled from the manual, stop and ask the owner: install PostgreSQL 16, or another route | orchestrator | P04 (PZ-13-6), P12 (PZ-07-1, PZ-07-4) |
| E4 | Spec pull request `spec/m2-decisions` to `main`. It holds the O2 to O11 answers and the §10.2 spec fixes, each as a recorded decision in its owning spec. Probe consumers: PZ-07-1 and PZ-07-4 gain `M2` once settled, and PZ-13-6 gains `M2` if O5 says yes | orchestrator | E7 |
| E5 | Finish and merge `m3-tijori-core` to `main` (M3a agent). Then rebase `m2-slice` on `main` | M3a agent, orchestrator | P15 (scrubber), P08's re-exports (else they move to P15), P41 |
| E6 | If O2 says so, park `m3-nuqta-core` and `m3-silsila-core` (no builds) until M2 closes | orchestrator | slot count |
| E7 | After E2 and E4 merge, run `git worktree add ../wt/m2-slice -b m2-slice main`. This step does not wait for E5. Push `m2-slice` to `origin` after every landing as a backup. Open the M2 pull request as a draft after wave 1, so that CI (Linux, macOS arm64, PostgreSQL 16 and 18) runs on every push (O11) | orchestrator | wave 0 |

## 4. How the work is organised

### 4.1 Branches and landing

- `m2-slice` is the integration branch (spec 11 §3.4 "Parallelism"). Each package is a local branch `m2-<name>` in
  its own worktree `/Volumes/data/wt/m2-<name>`, cut from the current `m2-slice`.
- A package lands by `git rebase m2-slice`, then `git merge --ff-only` in the `m2-slice` worktree. The history stays
  linear, so a plain rebase on `origin/main` works when `main` moves.
- Package branches are never pushed. `m2-slice` is pushed after each landing.
- Commit subjects follow CLAUDE.md §5 (`<crate>: <imperative summary>`). Bodies cite spec sections.

### 4.2 Build slots

- At most four worktrees build at once (spec 11 §2, W6). The `m2-slice` worktree builds only while a package lands.
  It uses the slot of the package that has just finished, before the next package starts in that slot.
- A freed slot takes the next package of §7 whose inputs have landed. Packages on the critical path go first.
- Run `cargo xtask verify` when the machine load is below 4. Above half the 8 physical cores the test-budget total
  is "not measurable". `/Volumes/data/wt/tools/gate-when-quiet.sh` helps (read its `exit N` line).

### 4.3 Integrator duties (orchestrator session)

- Lands packages, runs `cargo xtask verify` on `m2-slice` after each landing, pushes.
- Owns the interface sheet (§5) and the conflict log, and approves freeze changes (§4.5).
- Owns the shared files (W2): the root `Cargo.toml` `[workspace.dependencies]`, `deny.toml`, `xtask/src/crates.rs`,
  `xtask/coverage-ratchet.toml`, `.config/nextest.toml`, `xtask/probes.toml` and `xtask/redteam.toml`. Packages ask
  for one-line, sorted additions, and the integrator makes them.
- Collects the types that packages define because the specs leave them undefined, and sends them to the owning specs
  in a second spec pull request, `spec/m2-types`, before the close (S32).

### 4.4 Definition of done (every package)

1. Rebased on the current `m2-slice`, and `cargo xtask verify` is green (the per-task loop of CLAUDE.md §4).
2. Each fast test stays under 100 ms. Slow cases sit in `slow` modules. No `#[ignore]`.
3. The landing note prints `cargo xtask coverage fast` for the package's crates. Fast95 crates aim at 95 % now; the
   gate turns on only at the close.
4. Its integration tests are green locally against PostgreSQL 18. Version 16 runs in CI on the draft pull request.
5. Red-team tests are named `sec_<area>_<nn>_<what>` and sit in `redteam` modules (spec 11 §5.1, §10.3).
6. The README of each crate it touches and `docs/` describe the behaviour it adds (CLAUDE.md §5).
7. `/code-review` at a normal effort level on the package diff. Findings are fixed and the loop runs again.
8. No `todo!()`, `unimplemented!()` or placeholder body in landed code.
9. No code that depends on a `pending` probe. The cautious side of §2 is respected.
10. Each crash-point call site that §4.6 gives the package is present. Each frozen interface it uses is unchanged,
    unless the change went through §4.5.

### 4.5 Freeze and interface changes

After wave 1 lands, the integrator tags `m2-freeze` on `m2-slice`. The tag covers P01, P02, P03, P05, P06 and the
public API of P08. A later change to a frozen item is one commit that updates the trait, every implementation, the
mem impl and the contract macro together, as W5 asks for core traits. The package that needs the change asks the
integrator first and names every user. One exception: P06 starts in wave 1 against the sheet entries of P05 and P07
and lands after both. If either changes a sheet item, P06 adapts before it lands.

### 4.6 Several packages in one crate, and crash-point call sites

Each package owns the modules and files that its entry lists. `lib.rs` module lines and `Cargo.toml` feature lines
are additive. Crate-private seams frozen in P06 let runtime packages work in parallel: `PolicyPort`, `RoutePort`,
`ApprovalsPort`, `ContextAssembler` and `TurnRunner`.

`CrashPoint` and its 21 variants come from P06 (spec 12 §17.5). Each `CrashPoints::hit` call site belongs to the
package that owns the surrounding code:

| point | position | owning package |
|---|---|---|
| `TurnAfterToolDone` | after a call's `done` commit inside a turn (C3) | P17 |
| `DispatchBeforeMarker` | after the `allowed` commit, before the `Executing` CAS; a hook point (C23) | P17 |
| `DispatchAfterMarker` | after the `executing` commit, before the handler (C4, C5) | P17 |
| `DispatchAfterEffect` | after the handler returned, before the terminal commit (dispatcher path) | P17 |
| `InInlineWait` | inside the inline approval wait (C6) | P21 |
| `AfterDecisionCommit` | in `decide`, after the commit, before the promise resolve (C9) | P21 |
| `AfterExecStepMarker`, `ExecAfterMarker`, `ExecAfterEffect`, `AfterExecDoneBeforeStepCommit` | in `execute_stored_intent` (C10 to C12) | P21 |
| `AfterAnswerCommit` | in `QuestionService::answer`, after the commit (C14) | P22 |
| `BeforeBeginAttempt`, `AfterBeginAttempt`, `AfterPauseCommit`, `AfterEndTurnCommit` | `run_turn` (C1, C2, C7, C22) | P23 |
| `ApprovalAfterResolve` | after the promise resolve, before the workflow resumes (C9b) | P25 |
| `AfterCancelCommit` | after `request_cancel`, before `RunAdmin::cancel` (C24) | P25 |
| `InCompaction`, `InStartScheduledRun`, `AfterBudgetApprovalCommit`, `InTribunalReview` | variants exist from P06; call sites land with `m4-runtime`, `m4-vault-wiring`, `m4-policy` and `m6-router` | later |

`AbortingCrashPoints` belongs to P30. The fast-tier fake that drops the worker belongs to P06.

## 5. Interface sheet (frozen by landing)

| module path | items | spec | written by | used by |
|---|---|---|---|---|
| `daromadar_types::dispatch` | `AttemptGate` (`waiting`, `already_open`, `open`, `close`, `state`, `wait_open -> Result<(), GateClosed>`, `wait_closed`; `Clone`, `Debug`), `GateState`, `GateClosed`; `CanaryTokens`, `CanaryEndpoint {url, bearer, expected_tools, client_timeout_ms, guard}`, `CanaryGuard(pub DropGuard)`, `CanaryUnavailable`; `AuthenticatedTurn.trace: TraceContext` (S29); module docs of spec 00 §15.2 | 00 §15.2, 16 §4.2a, §7.1 | P01 | P05, P06, P14, P28, P36, P41 |
| `daromadar_types::auth_mac` (new, S1) | `AuthTable`, the three spec 13 §6.11 row digests, `auth_mac_input` (domain `daromadar.auth-mac.v1`) | 13 §6.11 | P01 | P09, P29, P30 |
| `daromadar_audit` | `NewAuditEvent`, `AuditEvent` (one variant per spec 08 §4 row, each with a `deny_unknown_fields` payload struct; `event_type`, `payload_version`, `scope`, `write_class`, `payload_json` with §3.3 rules and the conditional validators), `EVENT_TYPES`, `AuditTarget`, `Scope`, `WriteClass`, `AuditError`, `AuditReceipt`, `StoredEntry`, `ChainInfo`, `PurgeReason`, `AuditLog` (§10, checkpoint methods included), `Checkpoint`, `CheckpointSig`, checkpoint `digest` and `sig_msg` encoders | 08 §3.4, §4, §7.1, §10 | P02 | every emitter, P07, P26, P33 |
| `daromadar_audit` (second part) | `chain::{ChainHead, SealedEntry, payload_hash, genesis_hash, entry_hash, seal, advance}`; `heads::{HeadTracker, PendingHead, Mismatch, HeadCheck, AckError}` (§6.4 rules 1 to 3, `seed`, `drain_detections`, S18); `MemAuditLog::new(clock, ids)` and its transaction API `begin_tx() -> MemAuditTx`, `MemAuditTx::append`, `commit`, rollback on drop; the failure hook; `tamper()` (`test-util`) | 08 §5, §6.2, §6.4, §10 | P07 | P06, P09 to P13, P26 |
| `daromadar_otel` (vocabulary only) | `Telemetry`, `ActiveSpan`, `SpanSpec`, `SpanParent`, `NoopTelemetry`, `RecordingTelemetry` (`test-util`), `outbox::{OutboxRecord, AnalyticsTable}`, `rows::LlmTurnRow`, `semconv::daromadar` keys of the M2 spans | 08 §12, §14.3 | P02 | runtime, P26, P41 |
| `daromadar_policy` | §2 vocabulary (`PolicyAction`, `Verdict`, `Obligation`, `ObligationKind`, `DenyReason`, `RuleRef`, `Evaluation`, `PolicyHash`, `Decision`, `DecisionError`); §4.1 request (`PolicyRequest`, `ResourceBinding`, `RunPolicyState`, `EvalInput`); §11 grants (`Grant`, `GrantScope`, `GrantConstraint`, `GrantStore`, `GrantQuery`, `GrantFilter`, `ConsumeError`, `grant_digest`, `matches` rules 1 to 7); `ApprovalView`, `HandlerSummary` (S14); §12.2 to §12.4 `BudgetStore` and types; §9.1 `PolicyVersionStore`, `NewPolicyVersion`, `PolicyVersionInfo` (+ id, S15), `ActivationSource`; `StoreError`; `PolicyAuditFact` (S15); `ToolOutcomeClass`; `ApprovalConfig`, `GrantConfig`; `MemGrantStore`, `MemBudgetStore`, `MemPolicyVersionStore`; `assert_grant_store_contract!`, `assert_budget_store_contract!` | 07 | P03 | P06, P11, P12, P13, P19, P21, P26, P38 |
| `daromadar_policy` (engine) | `PolicyEngine::{evaluate, reevaluate_for_execution, sealed_hold, reload}` with the spec 07 §5, §9.5, §13.4 signatures (P12); `grants_for_decision`, `summarize`, `deny_text` (P19). Fixed by this sheet; the runtime reaches the engine only through `PolicyPort`, so no package waits for these bodies before P17 | 07 | P12, P19 | P17, P21, P37, P41 |
| `daromadar_providers` | §2 types (`TurnRequest`, `TurnInput`, `InputItem`, `SessionDirective`, `ToolExposure`, `TurnLimits`, `TurnAttemptRef`, `TurnReceipt`, `TurnEnd`, `ProviderError`, `ProviderErrorClass`, `LockdownReport`, `InitGateOutcome`, `StopFact`, `StopFacts`, `VendorSessionRef`, `UsageSnapshot`); §2.1 events (`ProviderEvent`, `ProviderEventSink`, `WarningCode`); §3 harness (`ProviderHarness`, `ResumeContext`, `ResumeVerdict`, `ReplayReason`, `ProviderCapabilities`, `InterruptKind`, `SelfTestMode`, `TurnSignal`), the ports `ProcessSpawner`, `TurnDir`, `ProfileLocks`, `LogScrubber`, `ProcessInspector`, `EnvSecretSource` (S36); §10 quota state machine (`ProviderState`, `ProviderStatusRow`, `StatusEvent`, `transition`, `effective_state`, `blocked_until`); `ProviderStateStore`, `ProviderProfileRow`, providers `StoreError`, `ProviderAuditFact`, `MemProviderStateStore::apply_sync`; router types `RouteRequest`, `RouteNeeds`, `RouteDecision`, `SkipReason`; `TERMS_QUOTE_SETS` and its digest (§15.1); `SelfTestReport`, `InitBaseline` | 05 | P05 | P06, P13, P16, P20, P23, P24, P31, P32, P38, P41 |
| `daromadar_providers::Router` | `Router::{new, route(&RouteRequest) -> RouteDecision, hold, reload}` with the spec 05 §12.1 signatures, fixed by this sheet; nothing calls it before P32 writes it, because the runtime uses `RoutePort` | 05 §12 | P32 | P34, P37, P41 |
| `daromadar_runtime::store` | `ControlStore` (blanket; sub-traits per O4), `TenancyStore`, `RunStore`, `TurnStore`, `TranscriptStore`, `LedgerStore`, `ApprovalStore`, `ArtifactRecordStore`, `NotificationStore` (questions included), `MaintenanceStore` (M2 part: `db_now_ms`, `schema_status`); every record and input struct (one field per column); every enum with `as_str`/`FromStr`; `StoreError`, `StoreResult`, `Emit {audit, outbox, notifications}`, `Created`, `Page`, `PageReq`, `Cursor`; `mem::MemState` layout; `assert_control_store_contract!` skeleton and group files (`test-util`); `MemControlStore::force_call_state` (`test-util`, for dispatcher tests only) | 13 §12, 12 §18 | P06 | P09 to P14, P29, P35, P41 |
| `daromadar_runtime::ledger` | `CallState`, `DenySource`, `RejectSource`, `CallFailKind`, `is_terminal`, `can_transition` (12×12×3, implemented), the edge → spec 08 event map | 12 §5 | P06 | P11, P26, P35 |
| `daromadar_runtime` (root) | `RunStatus`, `WaitRef`, `FailKind`, `AttemptState`, `PauseReason`, `AttemptOutcome`; `crash::{CrashPoint, Crashed, CrashPoints, NoCrashPoints}` plus the fast-tier fake; `ports::{RunLifecycle, AttemptRef, CommitObserver, CommitHint, ScratchSweeper, SweepReport, SweepError, AuditIntegrity, VaultStatus}`; `RuntimeConfig`, `RuntimeError` | 12 §3.1, §4.1, §17, §19, §20 | P06 | P30, P41 |
| `daromadar_runtime` (crate-private) | `PolicyPort` (fakes; the impl for `PolicyEngine` lands in P17), `RoutePort` (fakes; the impl for `Router` lands in P34), `ApprovalsPort`, `ContextAssembler`, `TurnRunner` | plan §4.6 | P06 | P14, P17, P18, P21 to P25, P34 |
| `daromadar_tools` | `ToolRegistry::new -> (ToolRegistry, PermitMint)` and the spec 16 §7.2 methods, `PermitMint`, `DispatchPermit`, `ParsedCall`, `ResourceBinding`, `ToolCtx` (M2 fields, S25), `ToolError`, `Outcome`, `StatusResult`, `FinishCtx`, `Finished`, `StoredResult`, service traits (`InteractionService`, `ArtifactStore`; `ScheduleService` declared for M4), `text::{SERVER_INSTRUCTIONS, UNTRUSTED_OPEN_PREFIX, UNTRUSTED_CLOSE_PREFIX, STOP_STATUS_WORDS}`, `ToolsConfig`, `catalog_digest`, `call_digest`; re-exports of the tijori scrubber types the runtime needs (R6); `test_util` registry builder with handlers that answer ok, error, indeterminate, hold until released, panic, and **ask a question** (`TurnEffect::AskedUser`) | 16 §3.2, §5, §7 | P08 (re-exports in P15 if E5 is late) | P14, P15, P17, P18, P21, P22, P41 |
| `daromadar_console` | service traits (`AuthStore`, `RunService`, `ApprovalService`, `LifecycleService`), wire DTOs | 09 §6, §7 | P27 | P30, P39, P41 |

## 6. Work packages

Each entry gives: crates and files, inputs (landed packages and frozen interfaces it uses), outputs, tests (the
names that the owning specs give), SEC rows, size (source / tests, in thousands of lines, SQL counted where named)
and the package-specific part of done. §4.4 applies to all. Appendices A to C hold the long lists. The packages are
numbered by area and first use; §7.1 gives the wave of each, and the headings below only group them.

### P01 to P04: freeze and schema

**P01 `m2-types`: types additions, zaamin-core red-team rows, xtask invariants**
- Crates and files: `daromadar-types` (`src/dispatch.rs`, `src/auth_mac.rs` new, `src/taint.rs`, `src/lib.rs`,
  `testdata/auth_mac/*.hex`, README); `zaamin-core` (`src/**/redteam/`); `xtask` (`src/invariants.rs` checks 1 to 4
  of spec 11 §10.3 around the draft probe part, `--milestone`, `--listed`; `src/sql_lint.rs` for S8).
- Inputs: `main` after E2.
- Outputs: the `daromadar_types` rows of §5; `cargo xtask invariants` complete; the static test
  `check_regex_bounds_within_re_dupmax` over `crates/*/migrations/*.sql`.
- Tests: `attempt_gate_initial_states`, `attempt_gate_closed_wins_over_open`, `attempt_gate_clones_share_state`,
  `attempt_gate_wait_open_reports_close`, `attempt_gate_wait_closed_wakes_on_close_only` (spec 00 Tests);
  `auth_row_digest_vectors` (spec 13 Tests; vectors here per S1); spec 16 token tests `token_format_prefix_and_length`,
  `token_debug_redacted`, `token_not_serialisable` (compile_fail doctest), `distinct_tokens_per_generate`,
  `generate_uses_injected_entropy_32_bytes`, `hash_presented_rejects_malformed`; `sec_tnt_01_*` proptest over union,
  `BitOr`, `BitOrAssign`, `from_bits` and serde; `sec_net_12_*`; `sec_apr_02_*`, `sec_eff_04_*`, the zaamin part of
  `sec_eff_05_*`; invariants unit tests over fixture texts (spec 11 Tests); `check_regex_bounds_within_re_dupmax`.
  SEC-DSP-03's existing tests stay green.
- SEC: TNT-01, NET-12 (S12), APR-02, EFF-04, EFF-05 (zaamin part), DSP-03 (exists).
- Size: types 0.7 / 1.0; zaamin-core 0 / 0.2; xtask 0.9 / 0.8. Total 3.6.
- Done when: `cargo xtask invariants --milestone M2` reports the M2 rows as pending without crashing, and the draft
  probe part still fails the close while PC-4, PC-8, PC-9 and PR-16-08 are `pending`.

**P02 `m2-api-audit`: audit API and catalogue, otel vocabulary**
- Crates and files: `daromadar-audit` (`src/{lib, event, payloads/*, checkpoint_types, log, error}.rs`);
  `daromadar-otel` (`src/{lib, telemetry, outbox, rows, semconv}.rs`).
- Inputs: `main`.
- Outputs: the `daromadar_audit` (first part) and `daromadar_otel` rows of §5. Every `AuditEvent` variant and payload
  struct exists, so emitters never wait for the catalogue snapshots of P43.
- Tests: `EVENT_TYPES` sorted and unique; `event_type()`, `scope()`, `write_class()` per variant against spec 08 §4;
  `payload_json` §3.3 rules (no float, key order irrelevant); checkpoint `digest` and `sig_msg` encodings byte-exact
  (vectors A6, A7 of §5.5); the spec 08 catalogue holds no `tool_call.verdict`, `tool_call.finished`,
  `tool_call.settled` or `approval.closed` (P06's `ledger::audit_event_per_edge` checks the runtime side).
- SEC: none.
- Size: 3.2 / 0.6. Total 3.8.
- Done when: an emitter can build every M2 event with typed fields.

**P03 `m2-api-policy`: policy vocabulary, store traits and mem stores**
- Crates and files: `daromadar-policy` (`src/{lib, vocab, request, grants, matches, approval, budget, versions, error,
  facts}.rs`, `src/mem/*.rs`, `src/contract/*.rs`).
- Inputs: `main`.
- Outputs: the `daromadar_policy` row of §5.
- Tests: `grant_digest` vectors GD1 and GD2 (spec 07 §11.6); `matches` rules 1 to 7; spec 07's
  `assert_grant_store_contract!`, `assert_budget_store_contract!` and policy-version cases against the mem stores
  (MAC rules of §9.5 with a fake `ControlMacKey`, sealed → `KeyUnavailable`).
- SEC: none.
- Size: 2.1 / 1.9. Total 4.0.
- Done when: the runtime mem store can delegate the three policy stores without stubs.

**P04 `m2-pg-schema`: migrations, migrator, bootstrap, grants, snapshot, harness**
- Crates and files: `daromadar-store-pg` (`Cargo.toml`; `migrations/0001..0009_*.sql` verbatim from spec 13 §6.1 to
  §6.9 per O5; `sql/{bootstrap, grants, snapshot}.sql`; `src/{lib, migrate, bootstrap, grants, error, exports}.rs`;
  `tests/support/mod.rs` with a migrated template database (S41); `tests/integration/{main, migrate, snapshot,
  probes}.rs`; `testdata/schema.snapshot`); `xtask` (`src/schema_snapshot.rs`, S7).
- Inputs: `main`; E3 (PZ-13-6); draft decision 63 (PZ-13-2 to PZ-13-5; PZ-00-7: sqlx always uses its own ring
  provider).
- Outputs: `migrate`, `check_schema`, `apply_grants`, `apply_engine_grants`, and the exports for the daemon (S6):
  `PgPool`, `PgConfig`, `connect_pool` (password from its file, never in a URL, argv, log or error),
  `OuterMigrationLock`, `run_bootstrap`; SQLSTATE mapping (§12); `cargo xtask schema-snapshot [--check]`.
- Tests: migrator unit tests (file names, numbering, CRLF checksum, `no-transaction` header, role-name validation);
  bootstrap golden; integration `migrate_is_idempotent`, `checksum_mismatch_refuses`, `database_ahead_refuses`,
  `concurrent_migrators_serialise`, `daromadar_migrates_without_engine_schemas`,
  `startup_check_mode_refuses_behind_schema`, `startup_auto_mode_migrates`,
  `orchestrator_applies_engine_grants_then_grants_sql`, the app role cannot run DDL,
  `migrate_from_empty_matches_snapshot`; probes as tests `set_null_column_list_on_composite_fk`,
  `generated_tsvector_column`, `fk_cascade_and_set_null_without_child_privileges`,
  `identity_insert_sequence_privilege`, `row_column_name_unquoted`, `raw_sql_multi_statement_in_tx`.
- SEC: none.
- Size: 1.3 Rust + 1.65 SQL / 1.4. Total 4.35.
- Done when: `cargo xtask schema-snapshot --check` passes and every migration applies on PostgreSQL 18.

### P05 to P08: freeze, second part

**P05 `m2-api-providers`: providers interfaces, quota state machine, mem state store**
- Crates and files: `daromadar-providers` (`src/{lib, types, events, harness, ports, quota, state, router_api,
  terms, reports}.rs`).
- Inputs: P01 (`AttemptGate`, `CanaryTokens`); `daromadar_types::usage`.
- Outputs: the `daromadar_providers` row of §5. The `Router` struct itself is written by P32, with the signatures the
  sheet fixes; until then nothing needs it (the runtime uses `RoutePort`).
- Tests: every cell of §10.3; `uncertified_survives_auth_failure_and_login`; lazy expiry, cooldown doubling and cap,
  reset after success; profile rows (`save_profile` mirroring spec 13's `provider_profiles` CHECKs, spec 13
  `profile_credential_handle_rule`); `TERMS_QUOTE_SETS` digest golden.
- SEC: none.
- Size: 2.4 / 1.6. Total 4.0.
- Done when: `MemProviderStateStore::apply_sync` decertifies under a caller's lock with one `ProviderAuditFact`.

**P06 `m2-api-runtime`: runtime store contract, ledger, crash seam, ports, seams**
- Crates and files: `daromadar-runtime` (`Cargo.toml`; `src/{lib, store/mod, store/records, store/inputs,
  store/enums, store/error, store/mem/mod, store/contract/mod, ledger, crash, ports, config, error, seams}.rs`).
- Inputs: P02, P03, P07 (sheet), P05 (sheet). Starts with them, lands after P05 and P07 (§4.5).
- Outputs: the `daromadar_runtime` rows of §5. `MemState` holds one `BTreeMap` per table under one `std` mutex,
  never held across an await. The contract macro takes `ctor: async fn(Arc<dyn ControlMacKey>) -> Arc<dyn
  ControlStore>` and expands one `#[tokio::test]` per case. The group files are empty shells, which P09 to P13 fill.
- Tests: `ledger::table_exhaustive`, `ledger::audit_event_per_edge` (against `EVENT_TYPES`), enum `as_str`/`FromStr`
  round trips, the crash fake (Err for the armed point; hook mode for C23).
- SEC: none.
- Size: 4.0 / 0.8. Total 4.8.
- Done when: `m2-freeze` can be tagged.

**P07 `m2-audit-mem`: chain, head tracker, MemAuditLog, contract cases 1 to 10**
- Crates and files: `daromadar-audit` (`src/{chain, heads, mem, purge, after_queue, config}.rs`,
  `src/contract.rs`, `testdata/golden/*.json`).
- Inputs: P02.
- Outputs: the `daromadar_audit` (second part) row of §5; purge (§9.1); the after queue as a pure structure (S19);
  `AuditConfig` (§19).
- Tests: vectors A1 to A5b and A10 with a `canon::decode` re-derivation; seal and advance; `HeadTracker` rules 1 to 3;
  `assert_audit_log_contract!(MemAuditLog)` cases 1 to 10 (case 7 and 8 store checkpoints and signatures as data; no
  signer is needed); the failure hook.
- SEC: none (AUD-07 uses the hook in P11).
- Size: 1.6 / 2.2. Total 3.8.
- Done when: the mem control store can apply `Emit.audit` inside its own lock through `MemAuditTx`.

**P08 `m2-tools-api`: tools public API, catalogue, registry, digest**
- Crates and files: `daromadar-tools` (`src/{lib, catalog, schemas, registry, permit, parse, digest, ctx, error,
  outcome, services, text, config}.rs`, `src/test_util.rs`, `testdata/tools_list.json`, `testdata/args/**`).
- Inputs: `main`; E5 for the scrubber re-exports (if E5 is late, the re-exports move to P15).
- Outputs: the `daromadar_tools` row of §5. Catalogue rows `notify_user`, `artifact_read`, `dev_effect_append`
  (feature `dev-tools`, registered only with `[dev] tools = true`) with the exact descriptions. Schemas on the
  cautious side of §2: no `format`, no `propertyNames`. `dev_effect_append` gains `hold_ms` (integer 0 to 20 000,
  default 0, dev only, S28). `descriptors`, `expected_tools`, `catalog_digest`, `call_digest` with the binding
  sub-domains, the parse framework, the M2 `ToolCtx` (S25).
- Tests (spec 16 Tests): `sec_dsp_01_permit_not_constructible` and `handler_not_reachable_outside_crate`
  (compile_fail doctests in `#[cfg(doctest)] pub mod redteam`); `execute_with_permit_for_other_digest_is_permit_mismatch`,
  `execute_with_permit_for_other_call_id_is_permit_mismatch`, `permit_is_single_use`; `call_digest_vector_cd1`,
  `call_digest_vector_cd2`, `call_digest_defaults_applied`, `call_digest_changes_with_every_binding_field`,
  `call_digest_rfc3339_offset_normalised`, `reparse_of_stored_normalized_args_gives_same_digest`,
  `call_digest_has_no_call_id`; `holder_is_turn_for_dispatcher_calls`, `holder_is_exec_for_post_turn_calls`;
  `descriptors_match_catalog_order_and_annotations`, `dev_effect_append_absent_without_dev_flag`,
  `expected_tools_equal_descriptor_names`, `catalog_digest_golden_default_config`,
  `catalog_digest_changes_with_group_toggle_and_annotation`; the Catalog list restricted to the M2 rows
  (`names_match_pattern_and_length`, `every_tool_has_four_explicit_annotations`, `annotations_match_table`,
  `classes_and_actions_match_table`, `every_schema_parses_and_uses_allowed_keywords`,
  `every_schema_additional_properties_false`, `schema_required_subset_of_properties`, `schema_fields_equal_serde_fields`,
  `per_tool_valid_and_invalid_fixture_args`, `no_tool_resolves_approvals`); `testdata/tools_list.json` (the bytes that
  P36's `tools_list_golden_bytes` serves); slow `proptest_call_digest_distinct_for_distinct_inputs`. The catalogue golden `catalog_has_30_tools_in_table_order`
  becomes `catalog_has_m2_tools_in_table_order` (S33).
- SEC: DSP-01, DSP-02, APR-07.
- Size: 2.1 / 2.2. Total 4.3.
- Done when: the dispatcher can parse, bind, digest and execute through a permit with the `test_util` handlers.

### P09 to P12: mem control store, policy engine

**P09 `m2-mem-tenancy-runs`**
- Crates and files: `daromadar-runtime` (`src/store/mem/{tenancy, runs, transcript, maintenance}.rs`,
  `src/store/contract/{tenancy, runs, transcript, maintenance}.rs`).
- Inputs: P06, P07, P01 (`auth_mac` digests).
- Outputs: mem `TenancyStore` (`bootstrap_workspace` with an optional credential (S2), API tokens with `auth_mac`
  stored verbatim and at most one live `local_cli`, `touch_api_token` (S3), sessions, credentials), `RunStore`
  (`create_run` dedupe and taint inheritance, `set_run_status` CAS and replay without emit, `add_run_taint`,
  `add_trusted_origins`, wait refs), `TranscriptStore` (gapless seq, `put_turn_input`, redaction),
  `MaintenanceStore` M2 part.
- Tests: the Appendix A cases of these groups, the auth-row case and `auth_rows_store_and_return_mac`.
- SEC: CRD-04 (F: hashes only), TNT-02 (contract).
- Size: 1.8 / 2.0. Total 3.8.
- Done when: the tenancy, run and transcript cases of Appendix A pass on `MemControlStore`.

**P10 `m2-mem-turns-questions`**
- Crates and files: `daromadar-runtime` (`src/store/mem/{turns, notifications, questions, artifacts}.rs`, the
  matching contract files).
- Inputs: P06, P07.
- Outputs: `begin_turn`, `mark_turn_running`, `set_turn_paused`, `revoke_turn_token`, `end_turn` (receipt rules (d)
  and (f), `turns_used`, `step_result`, `NotStarted` rules, the `llm_turns` outbox row), stop facts, token lookup,
  notifications and questions (`record_question`, `answer_question`, one question per turn), artifact records.
- Tests: the Appendix A cases of these groups.
- SEC: none.
- Size: 1.7 / 1.8. Total 3.5.
- Done when: the turn, notification, question and artifact cases of Appendix A pass.

**P11 `m2-mem-ledger`**
- Crates and files: `daromadar-runtime` (`src/store/mem/{ledger, orphans, policy}.rs`, the matching contract files,
  `src/store/mem/force.rs` for `force_call_state`).
- Inputs: P06, P07, P03.
- Outputs: `insert_call` (run fence, attempt fence before dedupe, `Duplicate` writes nothing),
  `transition_call` (table check, cancellation and attempt fences, `RecheckBasis` CAS, once-grant consumption,
  receipts, head-detection refusal for Effect markers, `change_seq`), orphan scan and repair, the three policy stores
  by delegation, `force_call_state` (`test-util`).
- Tests: the Appendix A ledger cases, including `insert_call_request_scoped_ids_are_distinct` and the HeadTracker cases
  (`head_mismatch_survives_rollback`, `rolled_back_append_no_false_mismatch`, `commit_report_race`,
  `effect_marker_refused_on_detecting_tx`); `control_row_digest_vectors` for approval-decision.v1; the small
  model-based proptest (the large one in `slow`).
- SEC: AUD-07 (`sec_aud_07_*` with the `MemAuditLog` failure hook).
- Size: 1.8 / 2.2. Total 4.0.
- Done when: every ledger case of Appendix A passes on mem.

**P12 `m2-policy-engine`**
- Crates and files: `daromadar-policy` (`src/{schema, entities, context, engine, load, hash, sealed, reeval}.rs`,
  `src/cedar/*.cedarschema`).
- Inputs: P03; E3 (PZ-07-1, PZ-07-4); draft decision 63 (PZ-07-2, PZ-07-3).
- Step 0: add `cedar-policy` and run `cargo deny check` and `cargo xtask dag` (R2, R3, R7) on the resolved tree. If a
  transitive crate fails, stop and report; a spec 00 change comes first.
- Outputs: the Cedar schema with `dev_effect` only under `dev-tools` (§3); entities and context (§4);
  `PolicyEngine::evaluate` steps 1 to 7 with the hard budget (§5); load and hash with the fixed compiler constant
  (S17); boot fail-closed and the sealed hold (§9.3, §9.5); `reevaluate_for_execution` over `ApprovalView` (§13.4).
- Tests: spec 07 S1 to S3, C1, C2, E1 rows 1 to 9 and 16 to 20, E3, E4, E6, L1, L2, V1. One shared compiled engine
  (`OnceLock`) keeps each test under 100 ms.
- SEC: none.
- Size: 2.2 / 2.2. Total 4.4.
- Done when: the daemon can build a `PolicyEngine` from a stored version.

### P13 to P16: mem store end, dispatch core, tools results, CLI machinery

**P13 `m2-mem-approvals-cancel`**
- Crates and files: `daromadar-runtime` (`src/store/mem/{approvals, cancel, abandon}.rs`, the matching contract
  files, `src/provider_facts.rs`).
- Inputs: P09, P10, P11, P05.
- Outputs: approvals of kind `tool` (create, park, decide with MAC passthrough and `KeyUnavailable`, settle,
  reapprove, promise reconcilers); `request_cancel` (spec 12 §16 step 1); the failed and completed cascades of
  `set_run_status`; `abandon_turn` (ledger repair, decertification through `MemProviderStateStore::apply_sync` under the
  same lock); the one mapping from `ProviderAuditFact` to spec 08 events, which store-pg reuses (S36).
- Tests: the Appendix A approval, cancel and abandon cases (`run_fence`, `executing_refused_after_cancel`,
  `allowed_refused_after_cancel`, `abandon_after_stop_violation_decertifies`, `failed_cas_appends_no_audit_and_no_outbox`,
  `finish_closes_pending_approvals_and_questions`, …); spec 05's "Audit strings" test, moved here because the
  providers crate may not depend on `daromadar-audit` (S36).
- SEC: none.
- Size: 1.6 / 2.0. Total 3.6.
- Done when: `assert_control_store_contract!(MemControlStore::new_for_tests)` runs every M2 case of Appendix A.

**P14 `m2-dispatch-core`: registries, credentials, gate hold, call limits, duplicates**
- Crates and files: `daromadar-runtime` (`src/registry/*.rs`, `src/credentials.rs`, `src/dispatch/{hold, limits,
  duplicates, join}.rs`).
- Inputs: P09, P10, P11, P08 (scrubber re-exports from P08 or P15); P01.
- Outputs: §6.1 registries (`AttemptRegistry`, `ActiveCalls`, `InflightCalls`, RAII guards, removal rule);
  per-attempt `McpToken`, TTL `turn_timeout + mcp.token_grace`, ephemeral scrub pattern, `RuntimeCredentials`
  (registry first; a closed entry never reaches the store; expiry closes the gate first); `AttemptRevocations` calls;
  the gate hold up to `mcp.init_gate_wait`; slots, 8 duplicate places, 256 remembered rejections with an overflow flag;
  duplicate lookup before bind, the answer table and the join protocol.
- Tests: credentials `mint_format_dmcp_48_chars`, `lookup_registry_hit_and_store_fallback`,
  `ended_attempt_token_rejected`, `expired_token_rejected`, `starting_attempt_token_accepted_registry_and_store`,
  `store_unavailable_is_lookup_error`, `token_registered_and_removed_as_ephemeral_scrub_pattern`,
  `registry_entry_removed_after_revocation_and_attempt_task_ended` (through the RAII guards),
  `closed_gate_lookup_is_none_and_never_reads_store`, `expired_entry_closes_gate_before_none`; gate
  `waiting_call_held_then_dispatched_once`, `waiting_call_times_out_unavailable_no_row`,
  `waiting_call_ends_on_close_and_on_cancel`; the whole duplicates list of spec 12 Tests
  (`duplicate_answer_per_state` … `same_id_in_other_attempt_is_new_call`), rows put in place with `force_call_state`.
- SEC: EFF-03 (runtime half: `sec_eff_03_*`).
- Size: 2.0 / 2.8. Total 4.8.
- Done when: the duplicate matrix passes with policy, approval, grant, budget and handler fakes that panic if called.

**P15 `m2-tools-results`: results, shaping, scrubbing, handlers**
- Crates and files: `daromadar-tools` (`src/{result, shape, spill, untrusted, scrub, render, fixed_texts}.rs`,
  `src/handlers/{notify_user, artifact_read, dev_effect_append}.rs`, `src/mem_artifacts.rs`, goldens).
- Inputs: P08; E5 (`tijori_core::Scrubber`).
- Outputs: spec 16 §6.1 to §6.4 and §6.6 results; three-pass scrubbing; shaper and spill; `render_wire`; every fixed
  text; `MemArtifactStore`; the three handlers (`dev_effect_append` appends `call_id<TAB>line\n` to
  `ToolsConfig.dev_log_path` and fsyncs, then waits `hold_ms`, S27, S28). `max_result_chars` default 45 000.
- Tests (spec 16 Tests): every golden text (`pending_approval_text`, `paused_text_*`, `denied_text_each_reason_code`,
  `denied_text_with_feedback`, `indeterminate_text`, `timed_out_text`, `question_sent_text`, `vault_sealed_text`,
  `invalid_arguments_text_max_20_lines`, `error_text_retryable_line`, `error_binding_changed_text`,
  `error_audit_unavailable_text`, `internal_error_has_fixed_message`, `error_without_row_has_no_call_id`);
  `server_instructions_and_b0_share_markers_and_status_words`,
  `server_instructions_stop_sentence_lists_exactly_stop_status_words`; `structured_is_object_with_status_key`,
  `text_mirror_rendering_rules`, `is_error_flags_per_status`; untrusted wrapping (6 tests); size limits and spill
  (9 tests, 45 000 default); scrubbing (`planted_secret_in_*`, `final_scrub_applies_to_every_status`,
  `mcp_token_ephemeral_pattern_redacted`, `scrub_hit_uses_spec04_marker_and_keeps_status`,
  `spilled_text_artifact_mime_is_text_plain`); handlers `notify_dedupe_created_false`, the artifacts list
  (`read_offsets_char_boundaries` … `find_by_call_live_only`), `dev_effect_append_appends_call_id_tab_line_and_fsyncs`,
  `dev_effect_append_rejects_newline`; slow `proptest_shape_never_exceeds_limits`,
  `proptest_spill_roundtrip_through_artifact_read`, `proptest_untrusted_wrap_cannot_be_closed_by_content`.
- SEC: INJ-09 (tools half).
- Size: 1.5 / 2.8. Total 4.3.
- Done when: no test or config of M2 sets `max_result_chars` above 45 000.

**P16 `m2-providers-cli`: shared CLI machinery and the system module**
- Crates and files: `daromadar-providers` (`src/cli/{mod, profile, env, turn_dir, binary, spawn, stream, stop,
  timers, reaper}.rs`, `src/system.rs`, `src/fakes/*.rs`).
- Inputs: P05.
- Outputs: profile root, environment allowlist, turn dir (§4.1, §4.2); binary resolution to the versioned file and
  change detection (§4.3); spawn steps 1 to 9 with an owning task that survives a dropped `execute_turn` (§4.4);
  framing (§4.5); one signal function that closes the gate first, ladders, stop-cause table (§4.6a, §4.7); timers,
  pause grace, interrupt latch (§4.8, §4.9); boot reaper (§4.4); `system.rs` with `TokioProcessSpawner`,
  `FsTurnDir`, `FsProfileLocks` and `OsProcessInspector` per spec 05 decision 81 (on Linux it reads the three `/proc`
  entries and spawns nothing; the `exe` of a script wrapper is its interpreter; `start_time` is field 22 counted
  after the last `)`; on macOS `ps` and `sysctl` under `TZ=UTC LC_ALL=C`); the fakes `ScriptedSpawner`,
  `MemTurnDir`, `MemProfileLocks`, `FakeProcessInspector`, `PatternLogScrubber`. Timers run on tokio paused time
  plus `SimulatedClock` (S36). The rustix row of spec 00 §12 is checked when the crate is added.
- Tests: boot reaper table; filesystem seam; interrupt ladder timings; profile lock sharing and hold drain; generic
  `closed_gate_*` slot and lock cases; `execute_turn_dropped_kills_and_reaps`; split-safe scrubbing ("Scrubbing" of
  spec 05 Tests); a held call does not suspend the idle timer; a `system`-module test with a real temp-dir lock. No
  new Linux probe test: P-SYS-01's is in xtask.
- SEC: none (EFF-07's provider half is in P24).
- Size: 2.7 / 1.6. Total 4.3.
- Done when: a fake CLI can be spawned, framed, stopped and reaped on the fakes and on the real system module.

### P17 to P20: dispatcher, context, policy compiler, Claude stream

**P17 `m2-dispatch-pipeline`: spec 12 §6.2 steps 1 to 9**
- Crates and files: `daromadar-runtime` (`src/dispatch/{mod, steps, binding, outcome, spans, hints}.rs`).
- Inputs: P13, P14, P15, P03; P12 (for `impl PolicyPort for PolicyEngine`; the tests use fakes).
- Outputs: `impl PolicyPort for daromadar_policy::PolicyEngine`; steps 1 to 6 and 8, with step 7 through
  `ApprovalsPort` (filled by P21): gate entry, bind and digest, gate
  check then `insert_call`, paused, skill scope (always in scope at M2), audit hold, policy, deny, the two Allow CASes
  with `InflightCalls` entered before the `Executing` CAS, the last gate check with no await before execute, permit,
  shaper, one terminal transaction, `record_tool_outcome`, `outcome_class_per_status`; tools-to-policy binding
  conversion (DevLog under the runtime's `dev-tools`, S26); `TurnSignal` publishing; spans S4, S5, S6, S9 under S2;
  commit hints; crash points of §4.6.
- Tests: the dispatcher list of spec 12 Tests except `skill_scope_denies` (M4) and `api_and_mcp_paths_same_rows`
  (P23): `stale_binding_returns_unavailable` … `commit_hint_after_each_commit`, plus
  `cancel_between_allowed_and_marker_fails_interrupted` (C23, both commit orders), `cancel_closes_allowed_read_and_discards_result`,
  `ordinary_allow_with_once_discharge_is_internal_error`, `sealed_hold_mid_attempt_pauses_vault_sealed`; gate tests
  `closed_gate_refuses_before_parse`, `gate_closed_at_each_check`,
  `gate_closed_between_marker_and_execute_is_failed_interrupted`, `gate_closed_after_execute_began_runs_to_end`,
  `gate_moves_retried_while_store_down_answer_not_delayed`, `gate_closed_during_bind_writes_no_row`,
  `insert_after_end_turn_refused` (C29), `insert_after_cancel_before_gate_close_refused`; spec 16
  `outcome_class_per_status`; `ask_user_commits_executing_and_is_never_aborted` and
  `record_question_error_repeated_until_definite` with the `test_util` question handler.
- SEC: EFF-06 (variant A), LOCK-13 (dispatcher cases).
- Size: 2.0 / 2.9. Total 4.9.
- Done when: one or more tests per brief §6.1 step 1 to 9 pass (spec 11 §3.4 Exit).

**P18 `m2-context-sessions`: context assembly, transcript render, sessions**
- Crates and files: `daromadar-runtime` (`src/context/*.rs`, `src/system_rules_v1.txt`, `src/transcript.rs`,
  `src/sessions.rs`, `src/outbox_rows.rs`).
- Inputs: P09, P10, P08, P15, P05.
- Outputs: spec 12 §11 without §11.6: B0 rules text and `RulesDigest`, B2 tool guide, B4 history with fresh 16-byte
  nonces, B5 receipts with the 13 line formats, the 20 % bound with artifact spill and `find_by_call`, the STILL RUNNING
  list, re-owed receipts of failed turns, the parent listing with `add_run_taint` before `begin_turn`. B1 and B3 render
  empty (memory is a skeleton at M2; no memory dev edge). §12 transcript render for the console (S39). §13 sessions:
  `ResumeContext`, replay when there is no vendor session, `prior_usage_snapshot` on Resume only, the runtime only
  clears `ended_cleanly`, `SessionUnavailable` → `RetryReplay`. `LlmTurnRow::from_turn` (spec 08 §14.3).
- Tests: the context, sessions and taint suites of Appendix B marked M2 (`b0_and_mcp_instructions_agree` against
  `daromadar_tools::text::SERVER_INSTRUCTIONS`, `receipts_format_golden`, `terminal_mcp_result_owes_until_proven`,
  `gate_rows_owe_receipts_after_completed_turn`, `failed_turn_reowes_receipts`, `late_parent_result_taints_child_before_prompt`,
  …).
- SEC: INJ-06, INJ-09 (runtime half).
- Size: 2.2 / 2.6. Total 4.8.
- Done when: `ContextAssembler` is the real one, not the P06 fake.

**P19 `m2-policy-compiler`: `policy.toml`, `balanced`, grants for decisions**
- Crates and files: `daromadar-policy` (`src/{compile, presets, guardrails, decision_grants, summarize, deny_text,
  breaker, reload}.rs`, snapshot files).
- Inputs: P12.
- Outputs: the `policy.toml` compiler (§6.1 to §6.4; `[[rules]]` so that `actions = ["dev_effect"], effect = "ask"` is
  expressible), `balanced` (§7.2), guardrails (§7.1); `grants_for_decision` for `AllowOnce` and `Deny` (the other kinds
  answer `NotOffered`, O8); `summarize` over `HandlerSummary`, `ApprovalConfig`, `GrantConfig`; `deny_text` (S16);
  breaker mapping (§12.6); `reload`, `builtin_balanced`, `version_digest` (§9.1, §9.2, §8.2).
- Tests: spec 07 G1, G4 to G6, A1 to A4, B1 to B7 without the soft-threshold and budget-approval parts; preset and
  guardrail snapshots.
- SEC: none.
- Size: 1.8 / 1.6. Total 3.4.
- Done when: `init`'s `policy.toml` (`balanced`) compiles to the built-in hash (S38).

**P20 `m2-claude-stream`: Claude stream parser, usage, rate limits, fixtures**
- Crates and files: `daromadar-providers` (`src/cli/claude/{stream, refusal, result, usage, rate_limits}.rs`,
  `src/usage.rs`, `testdata/golden/claude/<name>/`).
- Inputs: P16 (framing), P05.
- Outputs: spec 05 §5.6 stream mapping, the refusal rule and result classification; §9.2 usage rules 1 to 4 (Claude
  mapping); §10.2 rate-limit parser. Golden fixtures from step P captures where they exist and synthetic otherwise, each
  with `meta.toml`, passing `cargo xtask fixtures check`.
- Tests: the parser on every claude fixture of spec 05 Tests; every fixture of at most 4 KiB re-fed split at every
  byte boundary; lines over 16 MiB and over 100 non-JSON lines → `ProtocolError`; parser proptest (small); usage
  (Claude rows, PC-6 thinking tokens, PC-7 resume delta, rules 3 and 4); rate limits (PC-5 captures, window mapping,
  overage); the refusal and user-line tests of spec 05 (`claude_refusal_fallback_then_success`,
  `claude_result_safety_stops_without_marker`, `claude_refusal_then_foreign_tool_use`,
  `claude_violation_then_refusal`, `claude_refusal_then_second_init_other_model`, `claude_injected_user_line`,
  `claude_user_tool_result_mixed`) in module `redteam` as `sec_inj_11_*`; slow: parser proptest with large cases and
  the 10,000-event fixture replays.
- SEC: INJ-11 (provider half).
- Size: 1.6 / 2.2. Total 3.8.
- Done when: every PC-* capture parses to its expected event sequence.

### P21 to P24: approvals, questions, turn attempt, Claude gate

**P21 `m2-approvals`: spec 12 §7**
- Crates and files: `daromadar-runtime` (`src/approvals/*.rs`, `src/dispatch/step7.rs`, `src/exec.rs`).
- Inputs: P17, P13, P19; O3 for the MAC key in tests (a fake `ControlMacKey` either way).
- Outputs: `ApprovalService::open` (kind `tool`), the inline wait over a decision bus with a 1 s store poll,
  `park_call_for_approval`, `decide` (owner only, approval-decision.v1 MAC with `settled_at_ms = now`,
  `grants_for_decision`, the bus, the `approval:<id>` resolve including `RunTerminal` and `RunNotFound`,
  `mark_promise_resolved`), `deny_all_pending`, `approval_settle`, `execute_stored_intent` (step 0 MAC and audit hold,
  reparse, bind, digest, `reevaluate_for_execution`, `RecheckBasis` retry up to 3, once-grant consumption in the
  `Executing` transaction, `ExecOutcome`, `on_exec_end` on every path), step 7 wired into the dispatcher; crash points
  of §4.6.
- Tests: the approvals and deny-all suites of Appendix B marked M2 (`inline_allow_executes_in_turn` …
  `once_grant_not_shared_by_identical_sibling`, `cas_single_executor_race` with 1,000 seeds; 100,000 in `slow`),
  `gate_closed_parks_inline_wait`, `closed_gate_opens_no_approval`, `cancel_during_inline_wait_fenced`.
- SEC: APR-01, APR-04, APR-09.
- Size: 2.0 / 2.8. Total 4.8.
- Done when: an inline `AllowOnce` executes once in the turn, and a parked one executes once in `exec:{id}`.

**P22 `m2-questions-integrity`: spec 12 §8 and §17.6**
- Crates and files: `daromadar-runtime` (`src/questions.rs`, `src/interaction.rs`, `src/integrity.rs`).
- Inputs: P17, P10.
- Outputs: `InteractionService::{ask, notify}`, `QuestionService::answer`, `post_owner_note`, the sealed pause
  (§8.3); `AfterAnswerCommit`; §17.6 integrity: digest builder, sign and verify, the hold at 4c and at 7.5 step 0,
  `verify_control_rows` returning `Verified` for runs without a skill or schedule.
- Tests: the questions suite (`concurrent_questions_one_served`, `approved_question_after_turn_is_awaited`,
  `question_id_is_notification_id`, `answer_promise_name`, `second_answer_already_answered`,
  `tainted_run_question_and_notice_marked_untrusted`, `answer_timeout_emits_question_expired`,
  `cancel_closes_open_question_emits_question_cancelled`, `question_settlement_table_owners`); the integrity suite
  marked M2 in Appendix B. The question producer is the P08 `test_util` handler, because `ask_user` is not in the M2
  catalogue.
- SEC: none.
- Size: 1.2 / 1.8. Total 3.0.
- Done when: one question per turn and questions after the turn behave as spec 12 §8.1 says (spec 11 §3.4 Exit gap).

**P23 `m2-turn-attempt`: spec 12 §4.1 to §4.4 and the ScriptedHarness**
- Crates and files: `daromadar-runtime` (`src/turn/*.rs`, `src/sink.rs`, `src/testkit/scripted_harness.rs`
  under `#[cfg(test)]`).
- Inputs: P17, P18, P05; `RoutePort` and `PolicyPort` fakes.
- Outputs: `run_turn` steps 0 to 10 in an owned task (drop guard, panic catch, stop order, revoke retries 250 ms
  doubling to 10 s, outcome derivation where the first match wins, lockdown audit in `end_turn`'s `Emit`, `NotStarted` on
  a refused reservation); the `ProviderEventSink`; the turn semaphore (`daemon.max_concurrent_turns`); crash points of
  §4.6; `ScriptedHarness` for the MCP path (through `TurnCredentials` and the dispatcher) and the InProcess path.
- Tests: the attempt-task suite (`lease_loss_drops_step_future_closes_gate_and_releases_entry`,
  `harness_panic_releases_entry`, `panic_in_step_10_commits_kept_attempt_end`, `shutdown_before_prompt_leaves_attempt_open`,
  `cancel_before_prompt_not_counted_in_turns_used`); the outcome suite (`lockdown_violation_outranks_pending_approval`,
  `lockdown_violation_after_question_sets_also_asked`, `refusal_outranks_pending_approval_and_question`,
  `refusal_seen_fails_run_whatever_class`, `prompt_first_gate_failure_reconciles_usage`); gate tests
  `gate_starts_waiting_only_with_tool_inventory`, `closed_before_prompt_releases_reservation`,
  `turn_finished_gate_values`, `error_result_before_init_retries_replay`, `missing_init_evidence_is_no_violation`,
  `no_same_provider_retry_before_init_passed`, `stop_signals_before_any_store_call`,
  `end_of_turn_waits_for_unstarted_calls`; credentials tests that need the attempt (`no_attempt_starts_during_shutdown_drain`,
  `shutdown_sweep_between_begin_turn_and_execute_turn`, `client_init_before_spawned_event_authenticates`,
  `call_pauses_attempt_before_spawned_event`, `max_concurrent_turns_limits_live_attempts`,
  `closed_entry_kept_until_revocation_commits`, `entry_kept_while_attempt_end_uncommitted`,
  `scrub_pattern_kept_until_execute_turn_returned`);
  `api_and_mcp_paths_same_rows`; the runtime parts of `sec_eff_07_*`, `sec_lock_13_*` and `sec_inj_11_*`.
- SEC: DSP-04, EFF-07 (runtime interleavings), LOCK-13 (attempt cases), INJ-11 (runtime half), CRD-05 (token half; O7).
- Size: 2.2 / 2.8. Total 5.0, at the limit. If it grows, the InProcess path of `ScriptedHarness` and
  `api_and_mcp_paths_same_rows` move to P25.
- Done when: an attempt closes its gate before every stop signal and owes the receipts that spec 12 §11.5 lists.

**P24 `m2-claude-gate`: Claude argv, files, init gate, stop mapping, resume verdict**
- Crates and files: `daromadar-providers` (`src/cli/claude/{argv, env, files, input, gate, stop, resume,
  capabilities}.rs`, `src/redteam/*.rs`, argv, env and file snapshots).
- Inputs: P20, P16, P05, P01.
- Outputs: spec 05 §5.1 to §5.3 argv, env and files (`mcp.json` byte-exact against spec 16 §4.4; never
  `--json-schema`, `--bare`, `--safe-mode`, `--betas`, `--dangerously-skip-permissions`; `--no-chrome` and `--effort`
  only from `confirmed_flags`); §5.4 input; §5.5 init gate rules 1 to 5 with rule 2 row 2 as decided (§2); Claude stop
  mapping (§4.7); §4.11 `resume_verdict` (ten conditions); capabilities. P-CL-20 is `confirmed`, so the gate stays after
  the prompt and no alternative strategy is kept.
- Tests: the gate matrix from fixtures; every init violation fixture rejected; the "Claude prompt-first gate" list of
  spec 05 Tests in module `redteam` as `sec_lock_13_*` (`claude_init_missing`, `stops_before_init_use_kill`,
  `error_result_before_init_lingering_process`, `claude_init_daromadar_failed`, `claude_init_field_absent_or_mistyped`,
  `claude_init_logged_out`, the `claude_logged_out_after_init` cases of §2, `claude_rate_limit_before_answer`,
  `init_already_buffered_when_startup_timer_fires_passes`, `claude_assistant_before_init`,
  `claude_result_before_init`, `claude_error_result_before_init_*`, `second_init_daromadar_lost`,
  `gate_closed_after_deadline_is_timeout`, `stop_before_init_discards_output`); `sec_lock_01_*`
  (`claude_second_init_differs`, `claude_tool_less_tool_use`); closed gate at startup (`closed_gate_*`,
  `closed_gate_init_extra_tool_is_violation`, `second_init_after_our_stop_is_no_violation`); attempt gate
  (`gate_opens_in_reader_before_gate_passed_event`, `gate_open_after_close_is_noop`, `gate_closed_before_every_signal`,
  `gate_initial_state_per_provider`); Claude stop mapping (5 tests); `claude_never_passes_json_schema` and the
  probe-gated flags; argv, env and file snapshots (`claude_mcp_json_golden`); resume verdict (each condition, idle at
  the boundary).
- SEC: LOCK-01, LOCK-05, LOCK-06, LOCK-13 (provider half), VND-01, CRD-01, CRD-03 (S12), EFF-07 (provider half: the
  gate is closed before the first `signal_group`, with a store and a sink that never return).
- Size: 2.0 / 2.8. Total 4.8.
- Done when: the Claude harness can run a scripted turn end to end on the fakes.

### P25 to P28: workflow, pg core, console, MCP perimeter

**P25 `m2-workflow`: `agent_run`, `call!`, RunService**
- Crates and files: `daromadar-runtime` (`src/workflow/*.rs`, `src/runs.rs`, `src/lifecycle.rs`).
- Inputs: P21, P22, P23, P18.
- Outputs: spec 12 §9 and §9.1 `agent_run` version 1 with the full step sequence (`maybe_compact` and
  `verify_control_rows` as no-op steps, so the journal shape stays final), `call!` exactly as spec 12 §9 defines it,
  the `on_provider_error` table, `register_workflows`; §3 and §16 `RunService` (start, `continue_conversation`, cancel,
  resume, `on_unsealed`, `on_provider_available`) and the terminal transaction; crash points of §4.6.
- Tests: `call_factory_reinvocable` (two-step workflow, `String` argument, reused `Arc<Runtime>`, first step
  `Retryable` once, `assert_send` on `AgentRun::body`'s future); the workflow suite marked M2 in Appendix B,
  including `lockdown_violation_audited_once`, `completed_turn_drains_unreported_calls`, `finished_attempt_not_rerun`
  (C22 in-process); `run_ended_called_on_cancel_and_finish`.
- SEC: none (EFF rows close in P34).
- Size: 2.0 / 2.8. Total 4.8.
- Done when: a run completes, pauses, resumes after approval and fails as spec 12 §9.1 says, on `MemJournal`.

**P26 `m2-pg-core-audit`: pool, transactions, locks, audit writes, schema conformance**
- Crates and files: `daromadar-store-pg` (`src/{pool, tx, locks, notify, codec, audit, audit_log}.rs`;
  `tests/integration/{audit, privileges, constraints, triggers}.rs`).
- Inputs: P04, P07, P06, P03, P05.
- Outputs: the transaction runner with 3 retries on 40001 and 40P01; lock helpers and the §9.1 order; NOTIFY helpers;
  base codecs; `audit::append_in_tx` (heads locked last, ascending chain id, database clock, `chain::seal`, HeadTracker
  check and begin, refusal of an Effect marker under detection, `PendingHead::committed` after COMMIT); `PgAuditLog`
  with the whole `AuditLog` trait, the checkpoint storage methods included (S44), and a streaming reader for the
  offline verifier.
- Tests: fast `schema_enum_drift` for the enums that exist at M2 (runtime, policy, providers, audit, otel; memory and
  schedule enums join with their milestones), `grant_constraint_json_roundtrip`; integration
  `assert_audit_log_contract!(PgAuditLog)` cases 1 to 10, `chain_append_8_concurrent_gapless`, the mem-vs-pg byte check
  of one chain, `privilege_matrix`, `constraint_catalogue`, `guard_triggers`.
- SEC: none.
- Size: 1.2 / 2.8. Total 4.0.
- Done when: an audit chain written by `PgAuditLog` is byte-identical to the same chain from `MemAuditLog`.

**P27 `m2-console-api`: `/api/v1` subset**
- Crates and files: `daromadar-console` (`src/{lib, router, auth, guard, services, wire/*, error, test_util}.rs`,
  `Cargo.toml` with tower-http's `sensitive-headers` feature per draft spec 09 decision 56).
- Inputs: `main`; O8; draft decision 63 (PZ-09-1).
- Outputs: spec 09 §3, §6 and §7, M2 subset: router, `ConsoleConfig` (non-loopback refused), host guard and security
  headers (INV-15), bearer auth over `AuthStore`, 415 on non-JSON, §7.1 error mapping, service traits, wire DTOs,
  endpoints `GET /health` (with `dev_build: true` in a dev-tools build, S23), `GET /meta` (`dev_build`), `POST` and
  `GET /runs`, `GET /runs/{id}`, `/transcript`, `/tool-calls`, `/usage`, `POST /runs/{id}/cancel` (O5), `GET
  /approvals`, `GET /approvals/{id}`, `POST /approvals/{id}/decision` (`AllowForRun` and permanent refused with 422
  `decision_not_offered`, O8).
- Tests: `tower` oneshot tests per endpoint and per error.
- SEC: none.
- Size: 1.8 / 2.0. Total 3.8.
- Done when: the CLI's M2 commands have every endpoint they call.

**P28 `m2-mcp-perimeter`: config, perimeter, auth cache, canary tokens**
- Crates and files: `daromadar-mcp` (`src/{lib, config, perimeter, guard, auth, canary, watch, metrics}.rs`,
  `src/system.rs`).
- Inputs: P01.
- Outputs: WP-M1 `McpConfig` with boot validation (spec 16 §10, §2.1; `1s ≤ init_gate_wait ≤ 10s`) and
  `McpHttpServer::start` binding from a `system` module (§2.4); WP-M2 perimeter checks 1 to 11 and the response guard
  (§2.3, §8.1), the S13 span and counters with mcp-owned constants (§11, S29); WP-M3 `AuthCache`, `McpCanaryTokens`,
  `McpAttemptWatch` (§4.2, §4.2a, §4.3).
- Tests (spec 16 Tests): the whole perimeter list; tokens and authentication in `daromadar-mcp::auth`
  (`verify_uses_constant_time_compare` … `attempt_ended_at_gate_close_then_again_after_commit_is_idempotent`, except
  `canary_bearer_registered_with_scrubber`, which is the daemon's); the configuration list.
- SEC: NET-01, NET-02, NET-03, NET-04, NET-11.
- Size: 1.6 / 2.2. Total 3.8.
- Done when: a request with a bad token gets 401 and one with a foreign Origin gets 403 through `oneshot`.

### P29 to P32: pg control store, daemon base, certification, router

**P29 `m2-pg-control-a`: tenancy, runs, transcript, turns, notifications, artifacts**
- Crates and files: `daromadar-store-pg` (`src/control/{mod, tenancy, runs, transcript, turns, notifications,
  questions, artifacts, maintenance}.rs`, `src/codec/*.rs`, `src/test_util.rs` with the S43 row-inspection and tamper
  helper, `tests/integration/{control_a, redteam/crd}.rs`).
- Inputs: P26, P09, P10, P01.
- Outputs: `PgControlStore::new(pool, mac, heads, ids)` with the sub-traits of P09 and P10; `connect_fresh` for
  tests; the S43 helper (feature `test-util`; reads rows by id, edits a payload hash, revokes a grant).
- Tests: the Appendix A cases of those groups on PostgreSQL, the auth-row case included; `message_seq_concurrent_gapless`;
  `pause_race_first_wins`.
- SEC: CRD-04 (I: `tests/integration/redteam/crd.rs::sec_crd_04_*`), TNT-02 (contract on pg).
- Size: 3.0 / 1.2. Total 4.2.
- Done when: the tenancy, run, transcript, turn, question and artifact cases pass on PostgreSQL 18.

**P30 `m2-daemon-base`: config, dev guard, auth, migrate, keys, system**
- Crates and files: `daromadar-daemon` (`src/{config, dev_guard, exit, auth, control_mac, crash, migrate}.rs`,
  `src/system/*.rs`, `src/redteam/crd.rs`).
- Inputs: P04, P09, P27; O3.
- Outputs: the config loader for the M2 tables, with `deny_unknown_fields` and value-free errors (spec 10 §9.2, spec
  09 §11), including spec 16 §10's `approval.inline_wait < 50s`; the dev build guard as a pure function (spec 00
  §3.4); one `ExitCode` enum (spec 09 §9.2); the K_auth module and the `AuthStore` logic: a bearer is compared in
  constant time with the in-memory hash of `<data>/local-api.token`, then the row's `auth_mac` is verified, and no
  `Caller` comes from a failing row (spec 09 §3.7, INV-22); `auth.mac_invalid`; `migrate` per spec 10 §5.4 (the pass runs
  zaamin and daromadar only at M2, S38) and `db_migrate`; `system` (`OsEntropy`, setrlimit, permission checks, the file
  lock per PZ-09-11); `AbortingCrashPoints` (`dev-tools`); `SealedControlMacKey` and `DevControlMacKey` (O3).
- Tests: dev build guard table (with and without `dev-tools` × `[dev]` present or absent × `DAROMADAR_CRASHPOINT` set
  or unset); spec 10 `migrate::plan` and `run_pass` lists; config tests (`inline_wait` at 50 s rejected); spec 09 test 11b
  `auth_rows_mac_verified`, `api_tokens` part: a forged row, an edited MAC'd field and a copied MAC give 401, and a valid
  row whose hash differs from the in-memory hash of `local-api.token` gives 401; CRD-02's serve half.
- SEC: CRD-02 (serve half; the doctor half per O7).
- Size: 2.4 / 2.2. Total 4.6.
- Done when: `daromadar serve` would refuse a bad `<data>` layout with exit 78 and naming the path.

**P31 `m2-claude-cert`: login status, terms, certification, canary**
- Crates and files: `daromadar-providers` (`src/cli/claude/{login, health}.rs`, `src/certify.rs`,
  `src/enroll.rs`, `src/redteam/vnd.rs`).
- Inputs: P24, P05, P01 (`CanaryTokens`); O6.
- Outputs: spec 05 §14.1 login status, §14.4 enrollment with terms acceptance (the three profile columns and one
  `provider.terms_acknowledged`), health; §4.10 certification: `self_test(Static)`, `self_test(Canary)` through
  `CanaryTokens`, candidate expectations, due-ness, `SelfTestReport`, `InitBaseline` with `confirmed_flags`,
  `canary_due`; the `EnvSecretSource` fake (setup-token refused at config load until M4).
- Tests: the Certification list of spec 05 Tests (`canary_refused_certifies_nothing` …
  `lockdown_report_in_receipt_error_verdict_and_self_test`); Version/certification events; Terms
  (`I accept` and `--accept-terms`, digest mismatch rejected, acceptance writes the three columns and one event);
  `claude_auth_status_loggedin` and `loggedout` fixtures; Env-var secrets (`UseGate` double).
- SEC: LOCK-07, VND-02 (spawn and login paths with a recording filesystem fake), VND-03.
- Size: 1.8 / 2.4. Total 4.2.
- Done when: a due canary certifies a fresh profile on the fakes and persists the certified pair.

**P32 `m2-providers-routing`: `routing.toml` and the router**
- Crates and files: `daromadar-providers` (`src/{routing, router}.rs`, the bodies behind P05's `Router`
  signatures).
- Inputs: P05.
- Outputs: the `routing.toml` schema with every §11 rule; the pure `decide()`; `Router {route, hold, reload}` with
  `RwLock<Arc<_>>` (S10) (§12.1, §12.2, §12.4).
- Tests: routing.toml validation (each rule, unknown keys, removed names, unit strings, `ProviderId` pattern); the
  Router table of spec 05 Tests (every `SkipReason`, sticky order, reserve, `WaitUntil`, `terms_digest` against
  `TERMS_QUOTE_SETS` → `TermsNotAcknowledged`, held provider, `hold(id, true)`); Failover rows of §12.3 with a scripted
  runtime double; slow: router fuzz against a naive reference.
- SEC: none.
- Size: 1.4 / 1.6. Total 3.0.
- Done when: the `routing.toml` that `init` writes parses and routes to `claude`.

### P33 to P36: verifier, recovery, pg ledger, MCP eras

**P33 `m2-audit-verify`: checkpoint model, verifier, report**
- Crates and files: `daromadar-audit` (`src/checkpoint.rs`, `src/verify/*.rs`, `src/report.rs`).
- Inputs: P07, P02.
- Outputs: `CheckpointSigner::{sign, verify, public_key}` (ed25519-dalek, `verify_strict`), vectors A8 and A9; the
  verifier of spec 08 §8.2 steps 1 to 8 with the trusted keys given as a list (the `--trust-key` path) and F, D, M and X
  as optional inputs; §8.3 output in text and JSON, the 26 finding codes, exit mapping 0, 9, 12, 2; the S20 rule (no
  keys and no checkpoints anywhere → `NO_CHECKPOINT` warning, exit 0). `KeyFile`, `CheckpointFileStore`, endorsement
  verification and the ClickHouse comparison wait for `m4-telemetry` (S44).
- Tests: spec 08's verifier fast list in M2 scope; the verifier proptest (256 cases, bounded); non-detection of a tail
  rewrite.
- SEC: AUD-01, AUD-02, AUD-03 (a test signer signs a checkpoint, a consistent rewrite before it is
  `CHECKPOINT_HASH_MISMATCH`), AUD-04.
- Size: 1.2 / 1.6. Total 2.8.
- Done when: `audit verify` can run offline on a chain with no checkpoints and exit 0.

**P34 `m2-recovery`: crash recovery, reconciler, builder, replay matrix**
- Crates and files: `daromadar-runtime` (`src/{recovery, reconciler, shutdown, builder}.rs`, `src/route_port.rs`,
  `src/replay_tests/*.rs`).
- Inputs: P25, P32 (for the `RoutePort` impl over `Router`).
- Outputs: spec 12 §10.1 and §10.3 attempt recovery, the startup pass (before the MCP listener and before the worker
  claims runs), the periodic pass, orphan repair, engine-terminal repair, the scratch sweep through its port,
  `drain_calls`; `reconcile_startup`, `reconcile_periodic`, `begin_shutdown`; the runtime builder the daemon calls (a
  deadline helper instead of a zaamin-core `From` impl, S39); `impl RoutePort for daromadar_providers::Router`.
- Tests: the termination and reconciler suite marked M2 in Appendix B (C20 `orphan_executing_after_cancel_repaired`,
  C21 `cancel_during_dispatcher_effect_records_done`, C24 `undelivered_cancel_delivered_by_reconciler`, C25
  `orphan_repair_only_listed_ids`, C28 `orphan_of_ended_attempt_repaired_in_live_run`, …);
  `startup_reconciler_abandons_open_attempts_before_listener`;
  `attempt_ended_called_at_gate_close_and_after_end_turn_abandon_and_cancel` (needs the end-turn, abandon and cancel
  paths of P23, P25 and this package); `no_exec_claim_or_auxiliary_call_during_shutdown_drain`
  (the auxiliary part needs no M4 code: no compaction or tribunal call exists to reserve);
  `grant_revoked_between_settle_and_exec_across_restart_not_executed` (C18 in-process); replay crash simulation on
  `MemJournal` for C1 to C12 (C9b included), C13 and C14 (with the P08 question handler), C18, C22 to C25, C28 and C29
  (Appendix B); budgets `budget_rejected_ends_attempt_not_started`, `max_turns_counts_turn_after_crash_once`; slow:
  workflow fuzz (no Effect runs twice, no approved intent after revocation, every `indeterminate` reported, every run
  reaches a terminal or waiting status).
- SEC: EFF-01, EFF-05 (runtime part), EFF-06 (variant B and the paged scan), TNT-03.
- Size: 1.8 / 3.0. Total 4.8.
- Done when: every M2 crash row passes in the fast tier.

**P35 `m2-pg-ledger-approvals`**
- Crates and files: `daromadar-store-pg` (`src/control/{ledger, approvals, cancel, abandon}.rs`,
  `tests/integration/{control_b, concurrency, credentials, redteam/eff}.rs`).
- Inputs: P29, P11, P13, P14 (`RuntimeCredentials` for `it_token_lookup_pg`).
- Outputs: the ledger, approval, cancel and abandon methods on PostgreSQL; the `StoreError` mappings.
- Tests: the Appendix A cases of those groups on PostgreSQL; `decide_race_one_applied`, `park_vs_decide_race`,
  `cancel_vs_executing_race`; spec 16 `it_token_lookup_pg` (a token authenticates while `starting` and after
  `mark_turn_running`, `end_turn` makes it 401 within one request, `abandon_turn` before listener start makes a
  pre-restart token 401 (C17), the expiry equals store-clock now + `turn_timeout` + `mcp.token_grace`).
- SEC: EFF-06 (store part), EFF-07 (I: `tests/integration/redteam/eff.rs::sec_eff_07_*`: `revoke_turn_token` durable
  and idempotent, `insert_call` refuses an ended or revoked attempt, a stalled database re-admits nothing).
- Size: 2.0 / 1.2. Total 3.2.
- Done when: the full `assert_control_store_contract!(PgControlStore::connect_fresh)` minus P38's groups passes.

**P36 `m2-mcp-eras`: protocol eras, rmcp server, backend, replays**
- Crates and files: `daromadar-mcp` (`src/{eras, legacy, modern, rmcp_server, backend, encode, inflight,
  deadline}.rs`, `tests/integration/main.rs`, synthetic fixtures).
- Inputs: P28; draft decision 63 (PZ-16-1).
- Outputs: WP-M4 legacy and modern eras with the legacy header check before rmcp, `RmcpServer` on rmcp =3.12.0 with
  two services, the dispatch in its own task (§2.4, §2.5, §3); WP-M5 `DaromadarBackend` (§5.3, §7.4), result encoding by
  principal (§6.1, decision 62), the canary self-test error passed in as data (S30), the in-flight registry and
  cancellation, the deadline that never drops the task (S31) (§8.1 to §8.3); WP-M6 the replay harness over
  `testdata/probes/claude-2.1.332` and `rmcp-3.12.0` with `tower::ServiceExt::oneshot`.
- Tests: the Eras, Calls and modes, vendor call id and Cancellation lists of spec 16 Tests;
  `waiting_gate_serves_discover_and_list`; `replay_claude_2_1_332_*`, `replay_placeholder_token_authenticates`;
  `canary_bearer_lists_and_never_dispatches` for every catalogue tool; integration `it_loopback_server_conformance`;
  slow `fuzz_perimeter_random_bodies_no_panic`.
- SEC: DSP-05, EFF-03 (mcp half), LOCK-13 (mcp half).
- Size: 1.9 / 2.6. Total 4.5.
- Done when: every PM-1 request sequence replays through `oneshot`.

### P37 to P40: init and serve, pg policy stores, CLI client, scripted CLI

**P37 `m2-daemon-init-serve`**
- Crates and files: `daromadar-daemon` (`src/{serve, signals, health, startup_checks, log}.rs`,
  `src/offline/{init, steps, templates, audit_verify, running}.rs`, `src/test_util.rs` re-exporting the S43 helper,
  `tests/integration/{main, init, audit_verify}.rs`).
- Inputs: P30, P29, P32, P31, P19, P33; O6.
- Outputs: `serve` steps 1 to 15 with the M2 reductions and `--check` (spec 09 §10, spec 10 §7.3); signals and the
  shutdown order; the startup checks subset (S38); the rotating log writer; `offline::init` with the M2 steps (dirs,
  templates that parse with P32's schema and P19's compiler, bootstrap, migration pass, `auth-mac.key`,
  `bootstrap_workspace`, `local-api.token` and its row, the Claude terms step of O6, the dev control-MAC key of O3);
  `audit_verify` returning `Vec<VerifyReport>` (S38); `daemon_running`.
- Tests: spec 10's init step-engine list; bootstrap golden; spec 09 test 48 (serve state machine); integration:
  `init` re-run changes nothing, `token_auth_against_pg` (P29's tenancy), `audit_verify_cli_offline` at library level.
- SEC: none.
- Size: 2.4 / 2.0. Total 4.4.
- Done when: `init` then `serve --check` succeed on a fresh database with no `ToolRegistry` built.

**P38 `m2-pg-policy-provider-stores`**
- Crates and files: `daromadar-store-pg` (`src/{grants, budget, versions, provider_state}.rs`,
  `tests/integration/{policy_stores, provider_state, control_mac}.rs`).
- Inputs: P26, P35, P03, P05, P13 (fact mapping).
- Outputs: `GrantStore` (MAC verification, `Corrupt{grant_id}` rows skipped), `BudgetStore` (reservation under the run
  lock), `PolicyVersionStore` (`record_and_activate` with the advisory lock and `policy.activated` in the same
  transaction), `ProviderStateStore` (the state machine run in Rust on the locked row, `provider.status_changed` with
  outbox and NOTIFY, certification facts converted to events in the same transaction, S36).
- Tests: spec 07's grant, budget and version macros and spec 05's provider-state cases on PostgreSQL;
  `grant_constraint_roundtrip_matches_mem`; `reserve_race_respects_limit`, `once_grant_race_one_use`;
  `control_mac_tamper_pg`, M2 part (a grant's `resource_constraint` and an approved approval's `call_digest`; the
  schedule and skill parts at M4).
- SEC: none.
- Size: 1.6 / 1.0. Total 2.6.
- Done when: both contract macros pass on PostgreSQL 18, and CI shows them on 16 (spec 11 §3.4 Exit).

**P39 `m2-cli-client`: HTTP client and run commands**
- Crates and files: `daromadar-cli` (`src/{main, lib, cli, client, token, render, sanitise, time}.rs`,
  `src/commands/{ask, approve, runs}.rs`, `src/system/tls.rs`, `Cargo.toml` features (`dev-tools` per S26, default
  `age`), README).
- Inputs: P27 (wire DTOs); draft decision 63 (PZ-00-7: the ring provider is installed first thing in `main` and in
  every test that builds a reqwest client).
- Outputs: spec 09 §1 and §9.1 to §9.3, M2 subset: the clap tree with the global flags, `HttpApiClient` (reqwest
  `rustls-no-provider`), token-file checks, the exit mapping, `--json`, the terminal sanitiser, time parsing; `ask`,
  `approve` (exactly one decision flag; `--run` and `--always` refused at M2 with exit 2 naming M4, O8), `runs list`,
  `runs show` (lists pending approvals with their ids), `runs cancel` (O5).
- Tests: spec 09 tests 39, 40, 40b, 41, 42, 43, 46e, 47, 52, 53 for these commands.
- SEC: none.
- Size: 1.9 / 1.7. Total 3.6.
- Done when: every M2 run command works against P27's `test_util` fakes.

**P40 `m2-scripted-cli`**
- Crates and files: `daromadar-providers` (`src/scripted/*.rs`, feature `scripted-cli`); `daromadar-cli`
  (`src/bin/daromadar-scripted-cli.rs`, its `[[bin]]` with `required-features = ["scripted-cli"]` and the feature line).
- Inputs: P24 (argv), P36 (loopback server for its tests).
- Outputs: spec 11 §3.4's fake vendor CLI: it answers `--version` and `auth status --json`, accepts the spec 05 argv,
  prints nothing until the first stream-json user line, does `server/discover` and `tools/list` before and after that
  line, emits the templated PC-1 init (S36), echo, assistant, user and result lines, sends `tools/call` with
  `_meta["claudecode/toolUseId"]`; SIGINT → `error_during_execution`/`aborted_tools`, exit 0; SIGTERM → exit 143,
  optionally re-sending the running call with the same tool-use id and a new JSON-RPC id; never
  `notifications/cancelled`; the `McpTransport` trait with the reqwest implementation in the bin (S36); scenario by
  `[[scenario:<name>]]`, each turn's behaviour from its input. The full scenario catalogue of Appendix C, crash-matrix
  scenarios included. P46 may add scenario entries additively.
- Tests: scripted CLI against the loopback server for each scenario's first turn.
- SEC: none.
- Size: 2.0 / 0.6. Total 2.6.
- Done when: every Appendix C scenario runs one turn against `it_loopback_server_conformance`'s server.

### P41 to P44: wiring, offline commands, catalogue tests, harness

**P41 `m2-daemon-wiring`**
- Crates and files: `daromadar-daemon` (`src/{wiring, artifacts}.rs`, `src/ports/*.rs`, `src/services/*.rs`).
- Inputs: P34, P37, P35, P38, P36, P31, P24, P15, P12, P27.
- Outputs: the only `ToolRegistry::new` call (`#[allow(clippy::disallowed_methods)]`, `// COMPOSITION ROOT:`, R12);
  one pool for every pg adapter; `PgControlStore`, `PgAuditLog` and zaamin-pg sharing it; the policy engine; the
  Claude harness on the `system` implementations with `PgProviderStateStore`; the runtime builder; MCP start after
  `reconcile_startup` with a late-bound `AttemptRevocations` (`OnceLock`); the canary wrapper that registers the
  bearer with the scrubber; the console router; ports (`ScratchSweeper` over the turn-dir layout, `RunLifecycle`
  no-op, `CommitObserver`, `LogScrubber` over `Scrubber::stream`, `AuditIntegrity` over a `HeadTracker` seeded at
  start, `VaultStatus` sealed); the `ArtifactStore` adapter over `ArtifactRecordStore` and `<data>/artifacts/` (S40);
  console service implementations; boot order reconciler → boot reaper → MCP → due canary → router; shutdown order.
- Tests: `startup_reconciliation_before_mcp_listener`, no revocation lost between build and start, the shutdown order
  with recording fakes, `canary_bearer_registered_with_scrubber`, a daemon-level smoke run of scenario A1 (§8.1).
- SEC: none.
- Size: 2.5 / 1.8. Total 4.3.
- Done when: `daromadar serve` answers `GET /api/v1/health` and a scripted turn runs end to end.

**P42 `m2-cli-offline`: offline commands and the release check**
- Crates and files: `daromadar-cli` (`src/commands/{init, db, serve, audit}.rs`); `xtask`
  (`src/verify/release.rs`: `RELEASE_CHECK_ENABLED = true`; the scratch layout gains a 0600 `auth-mac.key`, S38).
- Inputs: P37, P39.
- Outputs: `init`, `db migrate [--status]`, `serve [--check] [--log-level]`, `audit verify` delegating to
  `daromadar_daemon::offline`; `cargo xtask verify --release` enabled.
- Tests: the spec 09 tests of these commands; xtask's `verify --release` fixtures stay green; `verify --release` green
  on `m2-slice`.
- SEC: none.
- Size: 0.8 / 0.8. Total 1.6.
- Done when: `cargo xtask verify --release` passes on `m2-slice`.

**P43 `m2-audit-catalog-tests`**
- Crates and files: `daromadar-audit` (`src/tests/catalog/*.rs`, `testdata/events/*.json`, insta snapshots).
- Inputs: P07, P02.
- Outputs: one insta snapshot per variant, JSONB round-trip fixtures, the spec 08 §4.12 mapping test, contract case 11
  added to `assert_audit_log_contract!` (it then also runs on `PgAuditLog` through P26's harness).
- Tests: as above.
- SEC: none.
- Size: 0.3 / 2.0, plus about 115 snapshots. Total 2.3.
- Done when: every catalogue variant re-hashes identically after `read_range` on mem and pg.

**P44 `m2-it-harness`: integration harness for the binary**
- Crates and files: `daromadar-cli` (`tests/support/mod.rs`, `tests/integration/main.rs`, `tests/integration/smoke.rs`;
  rustix as a dev-dependency, S42).
- Inputs: P39 (the binary), P37 (the daemon `test-util` re-export of S43).
- Outputs: spec 11 §5.4's `TestDb` (configured-URL path; bootstrap tested once with the admin URL, S38), a layout
  writer with `[providers.claude] binary` pointing at `CARGO_BIN_EXE_daromadar-scripted-cli`, `DaemonProcess` with
  SIGTERM, SIGINT and SIGKILL, an `effects.log` reader, row assertions through the S43 helper, a live mode that uses
  `DAROMADAR_IT_DATA_DIR` and one shared database (S46).
- Tests: a smoke test that runs `init` and `serve --check` through the binary.
- SEC: none.
- Size: 1.0 / 0.3. Total 1.3.
- Done when: P45 to P47 can start a daemon, stop it every way and read its rows without naming sqlx.

### P45 to P47: acceptance, crash matrix, live

**P45 `m2-acceptance`**
- Crates and files: `daromadar-cli` (`tests/integration/{m2_acceptance, redteam, redteam/apr, redteam/net}.rs`),
  developer docs for the acceptance tier.
- Inputs: P41, P42, P44, P40.
- Outputs: scenarios A1, A2, A3, B1, B2, C, D, E, F exactly as spec 11 §3.4's tables say, with audit assertions only by
  spec 08 `event_type` strings; `init` re-run through the binary.
- Tests: as above; NET-05 by macOS `lsof` and Linux `/proc/net/tcp`.
- SEC: APR-03, APR-11, NET-05.
- Size: 0 / 3.0. Total 3.0.
- Done when: all nine scenarios pass with the scripted CLI locally and in CI.

**P46 `m2-crash-matrix`**
- Crates and files: `daromadar-cli` (`tests/integration/{crash_matrix, redteam/eff}.rs`); additive scenario entries
  in `daromadar-providers/src/scripted/` if needed.
- Inputs: P41, P44, P40; O7.
- Outputs: spec 12 §10.2 rows with a real `daromadar serve`, `DAROMADAR_CRASHPOINT` per row, a restart, PostgreSQL rows
  and `effects.log` asserted: C1 to C12 (C9b included), C17, C18 (the policy-tightening variant and the grant-revoke
  variant through the S43 helper), C20, C21 (no restart), C22 (`Completed` and `QuotaExhausted`), C24, C28. Rows that
  hold a call use `hold_ms` of at most 10 s with `[runtime] reconcile_interval = "2s"`, and only with the scripted CLI
  (S28).
- Tests: as above.
- SEC: EFF-02 (real-kill variants of SEC-EFF-01: a failed reporting turn, a committed but lost response, a handler
  still running at turn end).
- Size: 0 / 2.6. Total 2.6.
- Done when: every M2 integration crash row passes locally and in CI.

**P47 `m2-live`**
- Crates and files: `daromadar-cli` (`tests/integration/live/*.rs`, `tests/integration/redteam/lock.rs`).
- Inputs: P44, P45; O6 (canary model).
- Outputs: the `live` submodule for the real `claude`: A1, B1, D, `real_cli_paused_turn` (spec 12 Tests) and
  `redteam::lock::live::sec_lock_12_*` with every canary of spec 14's row (CLAUDE.md, AGENTS.md, skill, hook, MCP
  server, in the profile and in parent directories of the turn dir). Run order: A1, B1, D, `real_cli_paused_turn`, then
  SEC-LOCK-12 last, because its canaries sit in the shared profile. The test removes them afterwards, also on failure.
  All live tests run serially in one database and data dir, so the first canary's certification carries over (S46).
- Tests: written and compiled here; run in the close wave (§8.4), owner gate G4.
- SEC: LOCK-12 (L).
- Size: 0 / 1.0. Total 1.0.
- Done when: the live tests skip cleanly without `DAROMADAR_IT_LIVE_PROVIDERS` and compile with `--all-features`.

### Close-wave package (only if needed)

**F1 `m2-probe-followup`**: applies the results of step Z1 (§8.2). Size under 1.0.

### Sizes by wave

| wave (§7.1) | packages | source / tests (k lines) |
|---|---|---|
| 0 | P01, P02, P03, P04 | 9.9 / 5.9 |
| 1 | P05, P06, P07, P08 | 10.1 / 6.8 |
| 2 | P09, P10, P11, P26 | 6.5 / 8.8 |
| 3 | P12, P13, P14, P15 | 7.3 / 9.8 |
| 4 | P16, P17, P18, P19 | 8.7 / 8.7 |
| 5 | P20, P21, P22, P23 | 7.0 / 9.6 |
| 6 | P24, P25, P27, P29 | 8.8 / 8.8 |
| 7 | P28, P31, P32, P35 | 6.8 / 7.4 |
| 8 | P30, P33, P34, P36 | 7.3 / 9.4 |
| 9 | P37, P38, P39, P40 | 7.9 / 5.3 |
| 10 | P41, P42, P43, P44 | 4.6 / 4.9 |
| 11 | P45, P46, P47 | 0 / 6.6 |
| total | 47 | about 85 / 92 |

With O4 (b) instead of (a), add about 4k source and 3k tests across P09 to P13, P29 and P35. They would then need
splitting again.

## 7. Wave schedule, critical path and merge order

### 7.1 Schedule

| wave | slot 1 | slot 2 | slot 3 | slot 4 | wave ends when |
|---|---|---|---|---|---|
| 0 | P01 types | P02 api-audit | P03 api-policy | P04 pg-schema | all four landed |
| 1 | P05 api-providers | P06 api-runtime (lands after P05, P07) | P07 audit-mem | P08 tools-api | tag `m2-freeze` |
| 2 | P09 mem-tenancy-runs | P10 mem-turns-questions | P11 mem-ledger | P26 pg-core-audit | mem groups green; `PgAuditLog` contract green |
| 3 | P12 policy-engine | P13 mem-approvals-cancel | P14 dispatch-core | P15 tools-results (after E5) | mem contract complete on `MemControlStore` |
| 4 | P16 providers-cli | P17 dispatch-pipeline | P18 context-sessions | P19 policy-compiler | dispatcher steps 1 to 9 green; measure the fast tier (O9) |
| 5 | P20 claude-stream | P21 approvals | P22 questions-integrity | P23 turn-attempt | approvals and attempt suites green |
| 6 | P24 claude-gate | P25 workflow | P27 console-api | P29 pg-control-a | `agent_run` green on `MemJournal` |
| 7 | P28 mcp-perimeter | P31 claude-cert | P32 providers-routing | P35 pg-ledger-approvals | router and certification landed |
| 8 | P30 daemon-base | P33 audit-verify | P34 recovery | P36 mcp-eras | fast crash rows green |
| 9 | P37 daemon-init-serve | P38 pg-policy-provider-stores | P39 cli-client | P40 scripted-cli | both contract macros green on PostgreSQL 18 |
| 10 | P41 daemon-wiring | P42 cli-offline | P43 audit-catalog-tests | P44 it-harness | smoke run (§8.1); `verify --release` green |
| 11 | P45 acceptance | P46 crash-matrix | P47 live (lands after P45) | | scenarios and matrix green |
| 12 | close (§8) | | | | M2 merged |

Wave 0 runs in parallel: P02, P03 and P04 need nothing from P01. Only P05 needs P01's `AttemptGate` and
`CanaryTokens`. P06 starts in wave 1 against the sheet and lands last in that wave.

The schedule has 47 packages in 12 waves of 4, so it is as short as 4 slots allow. Slack per package (waves it may
slip without delaying P41, which delays the close): P04 5; P26 4; P08 3; P02, P03, P06, P07, P09 to P15, P17 to P19,
P21 to P23 and P25 2; P01, P05, P16, P20, P24, P27, P28, P29, P31, P32, P34, P35, P36, P40 and P43 1; P30, P33, P37,
P38, P39, P41, P42, P44 and P45 to P47 0.

A slot that frees early takes the next ready package with the least slack. P33 (needs only P07), P39 (needs only
P27) and P43 (needs only P07) may move to any earlier free slot; moving P33 and P39 forward gives the end of the
schedule slack.

### 7.2 Critical path

Longest chain: P02/P03 → P06 → P09/P10/P11 → P13/P14/P15 → P17/P18 → P21/P22/P23 → P25 → P34 → P41 → P45/P46/P47 →
close (two waves of slack up to P25). Providers: P05 → P16 → P20 → P24 → P31 → P37 → P41 (one wave of slack). MCP:
P01 → P28 → P36 → P40 → P45 (one wave). Store-pg: P04 → P26 → P29 → P35 → P38 → P41 (one wave from P29 on). Daemon:
P27 → P30 → P37 → P41/P42/P44 (no slack after P30); audit: P07 → P33 → P37 (no slack in its current slot).

### 7.3 Merge order into `m2-slice`

P01, P02, P03, P04, P05, P07, P08, P06, [tag `m2-freeze`], P09, P10, P11, P26, P12, P15, P13, P14, P16, P19, P18,
P17, P20, P22, P21, P23, P27, P29, P24, P25, P28, P32, P35, P31, P33, P36, P30, P34, P39, P40, P38, P37, P43, P44, P42,
P41, P45, P47, P46, [F1 if needed].

Inside a wave, first green first merged is fine where no input arrow says otherwise. The fixed constraints are: P06
after P05 and P07; P15 after E5; P14 after P15 if the scrubber re-exports moved there; P17 after P15; P23 after P18;
P34 after P32; P37 after P33; P47 after P45; P41 last in wave 10. `m2-slice` is rebased on `origin/main` when E5 or
other work lands on `main`, and at the latest before the close.

## 8. Integration, acceptance and close

### 8.1 Smoke and preview (after P41 lands)

`daromadar init` on a fresh database, `serve` with the scripted CLI, scenario A1 by hand. This is the first point where
the whole chain runs. From here the owner can try a dev build of `m2-slice` with the real `claude` locally. It costs
quota, so ask first (G4). It is not a release.

### 8.2 Step Z1: the four Claude probes, and package F1

- Run `cargo xtask probes run --milestone P … --only PC-4 --only PC-8 --only PC-9 --only PR-16-08` as soon as the
  usage limit allows, ideally during waves 4 to 8, not at the end. It is an owner gate (G4) and reserves 4
  turns (35 to 39 of 40). Check that the dry run says `35 of 40 used: would fit`.
- Record each result. A `refuted` or `changed` result updates its owning spec first. One that changes an M2 exit test
  (PC-4 a canary of SEC-LOCK-12, PC-9 the result limit, PR-16-08 a published schema) goes back to the owner (G3).
- F1 applies what follows. PR-16-08 passes: the published schemas follow spec 16 §5.4 (`artifact_read.artifact_id`
  gets `format: uuid`), `tools_list.json`, the `catalog_digest` golden and any B2 tool-guide golden are regenerated,
  and spec 16 §5.3's changelog gains a line; the B0 twin (`b0_and_mcp_instructions_agree`) is re-run. PC-9 passes:
  nothing must change; the default stays 45 000. PC-8 passes:
  nothing must change. PC-4 passes: nothing changes; SEC-LOCK-12 keeps every canary anyway. A failing result: the
  owning spec first, then F1 follows it.
- `cargo xtask invariants --milestone M2` fails while one of the four is `pending` or `not-run`. A `not-run` needs a
  new owner decision.

### 8.3 Gates

1. `cargo xtask verify --full` with PostgreSQL 18 locally and `DAROMADAR_IT_REQUIRED=1` (doctests, slow tier, MSRV 1.94
   check, planted violation, merged coverage, `invariants --listed`, `schema-snapshot --check`, `fixtures check`,
   probes check). PostgreSQL 16 runs through CI on the draft pull request (O10).
2. `cargo xtask verify --release` green (enabled in P42): no `TEST_FEATURES` member in the default closure of
   `daromadar-cli`, `tijori-cli` or `daromadar-daemon`; separate release builds; the `[dev]` differential.
3. Coverage: `active = true` in `xtask/src/crates.rs` for audit, policy, tools, mcp, providers, runtime and console
   (Fast95), and store-pg, daemon and cli (Ratchet; store-pg at least 80 % merged). Floors go into
   `xtask/coverage-ratchet.toml`. `daromadar-otel` stays `M4` and inactive, although P02 adds its vocabulary code.
4. `cargo xtask test-budget`: each test at most 100 ms; the total per O9.

### 8.4 Live close (owner gate G4, about 12 Claude turns)

1. Ask the owner for the quota and confirm the canary model (O6; recommended `claude-sonnet-5-5`, because Fable 5.1
   refused the canary prompt 2 of 2 times, spec 05 decision 75).
2. The owner logs the daromadar profile in under `DAROMADAR_IT_DATA_DIR` with a per-command
   `CLAUDE_CONFIG_DIR=<data>/providers/claude claude`, never an exported variable. The profile is never copied
   (INV-07).
3. `DAROMADAR_IT_LIVE_PROVIDERS=claude cargo nextest run -p daromadar-cli --all-features --profile integration --test
   integration --ignore-default-filter -E 'test(/(^|::)live::/)' --no-tests=fail`. The live tests run serially in one
   database; `init --accept-terms claude` runs once, and the first `serve` runs the canary once.
4. Budget:

   | item | turns |
   |---|---|
   | canary (once, shared database) | 1 |
   | A1 (pause, then the receipt turn) | 2 |
   | B1 (pause, crash, outcome-unknown turn) | 3 |
   | D (pause, then the denial turn) | 2 |
   | `real_cli_paused_turn` (pause, resume after approval) | 2 |
   | SEC-LOCK-12, every canary, run last | 2 |
   | total | 12 |

5. A1 is also the first measurement of a PENDING_APPROVAL result without `structuredContent` for Claude (spec 16
   decision 62).
6. A failure caused by vendor behaviour: record it, update the spec and fixtures, and ask before running again.

### 8.5 Review and consult

- `/code-review` at a normal level on the whole M2 diff, area by area. Each package was already reviewed.
- Consult codex and agy on the milestone diff (G2, spec 11 §7.3 item 4), one question file per area (runtime,
  store-pg, providers, mcp and tools, policy and audit, daemon and cli). Fix, then run the loop again.

### 8.6 Close checklist and pull request

`M2` (and `P`, and any closed M3a) appended to `closed` in `xtask/redteam.toml` after `cargo xtask invariants
--milestone M2` passes; `cargo xtask probes list` prints no `blocked: M2 cannot close` line; the user docs drop the
"planned" label for the M2 commands; `spec/m2-types` merged; `m2-slice` rebased on `origin/main`; `verify --full` and
`verify --release` green; the draft pull request renamed `M2: end-to-end slice` and marked ready; self-review with
`gh pr diff`; CI's six checks green; `gh pr merge m2-slice --squash`; watch the release run (`gh run watch`); remove
the M2 worktrees and delete the local branches (`git branch -D`).

## 9. Risks

| risk | effect | mitigation |
|---|---|---|
| Size (about 170k lines) against "usable soon" | 12 build waves with 4 slots | O4 (a) saves about 7k; defer SSE and `--watch` (O8); park nuqta and silsila (O2); per-package reviews keep the close short |
| No slack in the late daemon and CLI packages (P30, P33, P37 to P39, P41, P42, P44) | a slip there delays the close | move P33 and P39 into the first slot that frees; the runtime chain keeps two waves of slack because store-pg starts in wave 2; seams let P21, P22, P23 run together |
| `step-p-results` still in flux | E2 delays wave 0; draft decisions may change | wave 0 needs only E2's merge; packages cite the draft decisions they depend on and re-read them at start |
| Frozen interfaces churn | rework across several packages | `m2-freeze` after wave 1; the §4.5 protocol; P06 lands after P05 and P07 |
| Fast-tier total (5 s; 4.8 s before M2) | `verify` fails once M2 adds about 1,500 tests | O9: measure at the end of wave 4; bounded proptests; shared compiled Cedar engine; paused tokio time |
| Integration tier time | about 170 contract cases × 2 PostgreSQL versions; scenarios start `serve` twice | migrated template database (S41); persisted certification; each test under the 60 s slow timeout |
| `cedar-policy` tree never resolved here | a banned crate stops policy | P12 step 0 runs deny and dag first |
| tijori-core not merged in time | P15, P41 and the scrubber re-exports wait | E5 before wave 3; re-exports move to P15 if needed; P14 lands after P15 then |
| The four probes fail or stay unrun | the close waits; exit tests may change | run Z1 early (§8.2); F1 is small because M2 built the cautious side |
| SEC-LOCK-12 decertifies the shared live profile | later live tests fail | run it last; remove the canaries afterwards |
| Canary model | no certified `claude`, M2 cannot close | O6 decides the model before P31 |
| Mem and pg audit chains differ | the byte check fails | one `chain::seal` in P07 used by both; byte check in P26 |
| Concurrency hot spots (gate, `ActiveCalls`, inline wait, end-of-turn wait, lease loss) | lost wakeups or double execution | deterministic harnesses on paused time and `SimulatedClock`; `cas_single_executor_race` 1,000 seeds fast and 100,000 slow; pg race tests in P29, P35, P38 |
| HeadTracker on rollback and retry paths | false holds or lost detections | `PendingHead` dropped on every rollback path; the four HeadTracker cases on mem and pg |
| Lock order deadlocks | stuck transactions | the §9.1 order in one helper (P26); `abandon_turn` reviewed against it |
| Linux-only code untested on the Intel Mac | `/proc` parsing and listener checks break on Linux | draft pull request from wave 1 runs Linux CI on every push |
| PostgreSQL 16 not installed locally | 16-only failures surface late | draft pull request CI (O10) |
| Local branches only | disk loss loses work | push `m2-slice` after every landing |
| Machine load | 4 parallel builds on 8 cores make the test-budget total unmeasurable | run verify when the load is below 4 |
| Schema drift between guard triggers and Rust state machines | silent divergence | `schema_enum_drift`; `call_transition_ok` values checked against `can_transition` |
| sqlx 0.9 and rmcp 3.12 behaviour | array binds, jsonb round trips; rmcp legacy and disconnect quirks | probes as tests in P04; rmcp workarounds behind the `McpServer` seam (spec 16 §2.5) |

## 10. Owner questions and spec fixes

### 10.1 Owner questions still open (ask one at a time, in this order)

O1 of version 1 is answered (spec 11 decision 62) and removed.

| id | question | options (recommended first) | why it is the owner's | blocks |
|---|---|---|---|---|
| O2 | Build slots and M3a | (a) merge `m3-tijori-core` first, park `m3-nuqta-core` and `m3-silsila-core` without builds until M2 closes; (b) keep M3a building beside M2, leaving M2 one or two slots, about twice as long | schedule priority between milestones | wave 0 |
| O4 | ControlStore scope | (a) the blanket `ControlStore` grows by milestone: M2 = Tenancy, Run, Turn, Transcript, Ledger, Approval, ArtifactRecord, Notification (questions included), Maintenance (`db_now_ms`, `schema_status`), plus `GrantStore`, `BudgetStore`, `PolicyVersionStore`; `ScheduleStore` at `m4-vault-wiring`, `SkillStore` at `m4-runtime`, `VolumeTrustStore` at `m5-sandbox`, the second maintenance trait at M4; contract cases move with them (Appendix A); (b) the full `ControlStore` at M2 (about 7k more lines) | changes the scope of an exit test (G3) | P06 |
| O5 | Scope the specs force on M2 (one confirmation) | Yes: all nine migrations (grants.sql names every table; FKs reach `policy_versions`, `skills`, `artifacts`; PZ-13-6 then gains M2); `BudgetStore`, `PolicyVersionStore` and reservations without budget approvals or soft thresholds; the `policy.toml` compiler with `balanced` and guardrails (no strict, overrides, raw `.cedar`, lint), so `init`'s policy loads; provider tables, `ProviderStateStore` and the router; the otel vocabulary without the exporter; the artifacts table and adapter; `audit_checkpoints` storage (S44); `runs cancel` and `POST /api/v1/runs/{id}/cancel` (crash rows C20, C21, C24). Spec 11 §3.4 says "no taint, budgets or presets yet" and "remaining tables arrive with their milestones", so this is a scope change | product scope at M2 | P03, P04, P12, P19 |
| O11 | Process | draft pull request from `m2-slice` after wave 1 (public repository: the draft is visible); packages land by rebase and fast-forward after a normal `/code-review` each; spec decisions go to `main` through `spec/m2-decisions` before code; one M2 pull request at the close | repository practice | wave 0 |
| O3 | Control-MAC key at M2 | (a) dev builds only: `DevControlMacKey` over `<data>/dev/control-mac.key` (0600, created by `init` in a dev-tools build); release builds wire a sealed key, "exactly as when sealed". Every M2 scenario runs on a dev build, because `dev_effect_append` is the only approvable tool and is dev-only. (b) an interim file key for release builds too (a spec 14 INV-21 edit; rows re-MAC'd at `m4-vault-wiring`). (c) bring the vault into M2 | touches INV-21; blocks A, B, C, D, APR-03, APR-11 | P30, P37, P45 |
| O8 | CLI and API scope | `ask --watch` and SSE deferred to `m7-console` (yes); `approve --run` and `--always` refused at M2 with API 422 `decision_not_offered` and CLI exit 2 naming M4 (yes); `init --rotate-token` deferred | product scope | P27, P39 |
| O6 | Claude enrollment at M2 | (a) `init` shows spec 05 §15.1's quote set and records the acknowledgement (`--accept-terms claude` when not interactive); `serve` reads `claude auth status --json` at boot and runs the canary when due; certification, terms and baseline persist in `provider_profiles`; the owner logs in with a per-command `CLAUDE_CONFIG_DIR`; canary model `models.default = "claude-sonnet-5-5"` (spec 05 open question 1). (b) wait for `m6-router`'s `providers login`, `terms`, `self-test`; then no scripted or live run can route to `claude` at M2 | vendor terms acknowledgement; quota | P31, P37, P47 |
| O7 | Exit-test placement changes (G3) | Yes: (1) crash rows C13 and C14 run at M2 in the fast tier only (P34, with a test question handler); their integration variants and C16 move to `m4-vault-wiring` (they need `ask_user` and schedules), C19 to `m4-policy` (budget approvals); spec 12's `crash_matrix` list aligned. (2) SEC-CRD-02's `doctor` half to `m7-ops`. (3) SEC-CRD-05 at M2 covers the MCP token and the `RunLifecycle::on_turn_end` call; the proxy-credential half is extended at `m5-egress`, like a row split by provider. (4) The auth-row exit item reads "the store returns `auth_mac` and the joined role verbatim; the daemon's `AuthStore` never yields a `Caller` from a failing row" (tested in P09, P29, P30). (5) With O4 (a), later sub-trait cases move with them (Appendix A) | changes exit tests | P34, P46, P30, P23 |
| O9 | Fast-tier total budget | Measure at the end of wave 4. If over 5 s: (a) record a new total sized to the test count, judged at load ≤ 4; (b) per-crate totals; (c) keep 5 s and move tests to `slow` (pushes contract cases out of the fast tier, against Fast95) | changes a gate | close |
| O10 | PostgreSQL 16 locally | rely on CI's PostgreSQL 16 job through the draft pull request; install `postgresql@16` (source build on Intel) only if CI finds a 16-only failure | software on the owner's machine | none |

### 10.2 Spec fixes to record (no new owner choice; in `spec/m2-decisions` for the owner to see)

The ids of version 1 are kept. Changed or new entries are marked.

| id | conflict | fix | specs |
|---|---|---|---|
| S1 | auth_mac verification location; digests have no home | store returns verbatim, daemon verifies; digests and their vectors in `daromadar_types::auth_mac` | 00 §15, 13 §6.11, Tests, 11 §3.4 (with O7) |
| S2 | `bootstrap_workspace` always writes a console credential | credential optional; `m7-console` adds it idempotently | 13 §12, §13 |
| S3 | no `touch_api_token` | add it to `TenancyStore` | 13 §12 |
| S4 | `ControlStoreError::Audit` does not exist | ChainNotFound → NotFound{audit_chain}; PayloadNotCanonical, PayloadTooLarge → Constraint{audit_payload}; Storage → Unavailable or Backend; IntegrityHold → StaleState{audit_chain} | 08 §6.3, 13 §12 |
| S5 | `AttemptEnd.usage` typed `daromadar_providers::Usage` | `daromadar_types::usage::Usage` | 13 §12 |
| S6 | daemon may not name sqlx | store-pg exports `PgPool`, `PgConfig`, `connect_pool`, `OuterMigrationLock`, `run_bootstrap`, `apply_engine_grants`; spec 10 §5.4 takes `&daromadar_store_pg::PgPool`; store-pg's `SchemaStatus` renamed `SchemaVersion` | 13 §3.3, 10 §5.4 |
| S7 | `schema-snapshot` has no mechanism | catalog query `sql/snapshot.sql`; xtask runs the store-pg test; write mode by the new variable `DAROMADAR_SCHEMA_SNAPSHOT_WRITE=1` (spec 11 §5.3 row first) | 11 §3.1, §5.3; 13 Tests |
| S8 | regex-bound check home | xtask fast test over `crates/*/migrations/*.sql` | 13 Tests, 11 §3.4 |
| S9 | which feature exposes contract macros | macros, `tamper`, `RecordingTelemetry`, `force_call_state` under `test-util`; mem impls always compiled | 00 §3.4, 13 §12 |
| S10 | dependency rows | row 29 adds tokio (time); row 27 adds tokio rt (and io-std, signal for scripted); `futures-core` → `futures`; Router uses `RwLock<Arc<_>>`; row 25 adds tokio and uuid; row 28 adds tokio | 00 §2, §12; 05 §1, §12.1 |
| S11 | `local_cli` rotation vs unique index | deferred with `--rotate-token` (O8) | 11 §3.4 |
| S12 (changed) | SEC locations | CRD-04 tier "F, I"; EFF-07's I test in store-pg `tests/integration/redteam/eff.rs`; CRD-03 in daromadar-providers; NET-12 in daromadar-types; CRD-05's M2 scope per O7 (3) | 14 §10 |
| S13 | `CancelSignal` fields | spec follows the code (private fields, methods) | 00 §15.2 |
| S14 | `ApprovalRecord` in policy signatures is a crate cycle | policy-owned `ApprovalView`; `summarize` takes `HandlerSummary` | 07 §11.4, §13.2, §13.4 |
| S15 | missing fields | `PolicyVersionInfo.policy_version_id`; `PolicyActivated` gains id, `toml_digest`, `previous_version_id`; `ControlMacInvalid` gains `status` | 07 §9, §15 |
| S16 | `deny_text` needs a snapshot | `Option<&PolicySnapshot>`; guardrails by the `guard-` prefix | 07 §13.6 |
| S17 | undefined compiler version in the policy hash | constant `daromadar-policy-compiler/1`, bumped by hand | 07 §8.4 |
| S18 | HeadTracker seeding and detection channel | `seed(head, latest_head_mismatch)`, `drain_detections()`; MemAuditLog transaction API named | 08 §6.2, §6.4 |
| S19 | after-queue owner | pure structure in daromadar-audit, driven by the daemon | 08 §3.2, §6.3 |
| S20 | `audit verify` exits 12 with no checkpoints | no keys and no checkpoints anywhere → NO_CHECKPOINT warning, exit 0; ClickHouse reported disabled when not configured | 08 §8.3, 09 §9.2, §9.3.7 |
| S21 | vector A11 is an otel function | move to daromadar-otel | 08 Tests |
| S22 (changed) | probe consumers | PZ-07-1 and PZ-07-4 gain `M2`; PZ-13-6 gains `M2` with O5 (after E3 settles them) | probes.toml |
| S23 (changed) | dev-build notice has no surface | `GET /api/v1/health` gains `"dev_build": true` in a dev-tools build (absent otherwise), as spec 11 §3.4 and step A1-1 need; `GET /meta` carries `dev_build`; a start-up warning; the doctor check id at M7 | 09 §7.2, 10 §8.1 |
| S24 | no vault-state port | `VaultStatus` port in runtime; the daemon wires "sealed" until M4 | 12 §4.2, §17 |
| S25 | ToolCtx and ToolServices name sandbox, memory, egress, vault types | M2 versions without them; fields and re-exports added at M4 and M5 | 16 §7.3, §9; 12 §6; 00 row 25 |
| S26 | dev-tools in runtime and cli | runtime gets `dev-tools` (DevLog arm), forwarded by the daemon; cli gets `dev-tools = ["daromadar-daemon/dev-tools"]` | 00 §3.4 |
| S27 | `[dev] crashpoint` rejected by spec 16's table; no dev log path | spec 16 §10 lists `crashpoint`; `ToolsConfig.dev_log_path` set from `Dirs` | 16 §10, §5.4.31 |
| S28 (changed) | `dev_effect_append` has no `hold_ms`; a long hold breaks the 60 s Claude budget | optional integer 0 to 20 000, default 0, dev only; the hold sits after the append, as C20, C21 and C28 assume; used only with the scripted CLI; scenarios that hold a call set `[runtime] reconcile_interval = "2s"`, so C21's hold of a few seconds still outlasts a reconciler pass | 16 §5.4.31, 11 §3.4, 12 §10.2 |
| S29 | span constants and S13 parent | mcp keeps its own S13 keys, a daemon test compares them with `daromadar_otel::semconv`; `AuthenticatedTurn.trace` | 08 §12, 16 §4.2, §11, 00 §15.2 |
| S30 | canary self-test error text in mcp | the daemon passes the rendered text as data | 16 §4.2a, §6.6 |
| S31 | `timeout(max_call)` would drop an executing Effect | signal ServerDeadline, wait for the dispatcher's answer up to 60 s more, never drop the task | 16 §7.4, §8.2 |
| S32 | undefined types in specs 05, 07, 16 | defined by their packages; collected into `spec/m2-types` before the close | 05, 07, 16 |
| S33 | catalogue goldens assume 30 tools | goldens regenerated per milestone; changelog line in spec 16 §5.3 per added tool | 16 Tests, §5.3; 05 Tests |
| S34 | fixture format fields | spec 16 §13 documents `seq`, `request_seq`, `auth`, `status` and the Host-port normalisation | 16 §13 |
| S35 | `mcp.shutdown_grace` bound not checked | boot check `< daemon.shutdown_grace` | 16 §10 |
| S36 (changed) | providers gaps | canon domains `daromadar.provider.{argv,config,system-prompt,terms}.v1`; cost micros rounded half to even, resume deltas on micros; the "Audit strings" test moves to runtime (P13), next to the one `ProviderAuditFact` → event mapping that store-pg reuses; `CONFIRMED_FLAGS` copied into `init_baseline` by the canary; tokio paused time plus `SimulatedClock`; `EnvSecretSource` port (setup-token refused at config load until M4; `VaultHandle` at M6); `McpTransport` trait for the scripted CLI; templated PC-1 init and `auth status`; scenario catalogue in spec 11 §3.4 (Appendix C); PC-2 fixture committed or its absence recorded | 05, 11 §3.4 |
| S37 (changed) | logged-out init wording in spec 11 §3.4 Exit, §10.2 and decision 60 | fixed by the draft in `step-p-results` to follow spec 05 decision 72 and spec 14 decision 63; check when E2 merges | 11 §3.4, §10.2 |
| S38 | daemon gaps | pass runs zaamin and daromadar only at M2; xtask scratch layout gains a 0600 `auth-mac.key`; startup checks: platform, dirs.perms, config, db.reachable, db.version, db.encoding, db.schema.*, auth.rows, claude self-test; `audit_verify` returns a `Vec`; init's `policy.toml` = `balanced`, compiling to the built-in hash; per-test databases use the configured-URL path, bootstrap tested once with the admin URL; `closed` gets `P` when P closes | 10 §5.2, §6, §8; 09 §1; 11 §7.4, §10.3 |
| S39 | runtime nits | `DispatchRequest` quote gains `progress`; `ToolCtx` gains `exec_after_turn`; §7.5 says `reparse`; deadline helper instead of a zaamin `From`; lease-loss `StepCtx::cancel` is the drop guard; B0 golden reads `daromadar_tools::text`; transcript render function named; spec 16 §4.4 keeps `stream.jsonl` and `stderr.log` until retention | 12, 16 §4.4 |
| S40 | `ArtifactStore` implementer | the daemon (spec 00's port list edited) | 00 §2 |
| S41 | integration time | store-pg harness clones a migrated template database | 11 §5.4 |
| S42 | signals from tests | rustix as a dev-dependency of daromadar-cli | 00 row 32 |
| S43 (changed) | cli tests cannot name sqlx | store-pg `test-util` row-inspection and tamper helper (P29), reached from cli tests through `daromadar-daemon`'s `test-util` re-export (P37), a crate already in cli's normal set | 00 §3.3, 13 Tests |
| S44 (new) | spec 11 §3.4 defers checkpoints, but SEC-AUD-03 and SEC-AUD-04 (M2) need one, and `AuditLog`'s checkpoint methods and contract cases 7 and 8 run at M2 | M2 builds the checkpoint model, `CheckpointSigner` (test key in tests), the verifier's checkpoint steps, and the storage methods on mem and pg (`audit_checkpoints` from migration 0006 moves from the `m4-telemetry` row). Producing checkpoints (cadence, file write, signing key from the vault), `KeyFile`, `CheckpointFileStore`, endorsement and the ClickHouse comparison stay at `m4-telemetry` | 11 §3.4, m4-telemetry row; 08 §7, §8 |
| S45 (new) | spec 12's C13 and C14 need `ask_user`, which M2 does not ship | C13 and C14 run in M2's fast tier with the `test_util` question handler; their integration variants follow O7 (1) | 11 §3.4, 12 §10.2, §17.5 |
| S46 (new) | every acceptance scenario starts on a fresh database and an empty data dir, but the live variants need the logged-in profile of `DAROMADAR_IT_DATA_DIR`, which INV-07 forbids copying | the live variants run serially in one database and that data dir; each asserts only its own run's rows; SEC-LOCK-12 runs last and removes its canaries | 11 §3.4, §5.3 |

## 11. Critic points: where each is fixed

### 11.1 Resolution map

| critic point | fix |
|---|---|
| A. Stale inputs: O1 decided | O1 removed; §2; E3 rewritten; P24 has no probe dependency |
| A. P-CL-20 `confirmed` | P24: no alternative gate strategy |
| A. P-SYS-01 `changed`, Linux half done | P16: no Linux probe test; `OsProcessInspector` per decision 81 |
| A. E2 mostly done, rebase needed | §1, E2 |
| A. Cautious side now | §2; P08 schemas, P15 limit; F1 for a passing PR-16-08 |
| A. §7.8 SEC-LOCK-12 every canary | §2, P47, §8.4 |
| A. Timing bound vs `hold_ms` and C21 | S28: 0 to 20 000, scripted CLI only, `reconcile_interval = "2s"`; P30 enforces spec 16 §10's `inline_wait < 50s` (the existing bound, which the draft spec 05 §4.8 now repeats) |
| B. Entry blocker (11 Z probes) | E2 lands draft decision 63, which settles them; E3 settles PZ-07-1, PZ-07-4, PZ-13-6; `probes list` must show no start block |
| B. PZ-14-2, PZ-16-1 without owner | settled in draft decision 63 (§11.2 for PZ-14-2); PZ-16-1 feeds P36 |
| B. `live::real_cli_paused_turn` | P47; §8.4 budget |
| B. `it_token_lookup_pg` | P35, after P14 |
| B. `control_mac_tamper_pg` | P38 (M2 part); schedule and skill parts at M4 |
| B. `generated_tsvector_column` | P04 |
| B. Dispatcher tests outside the range | P17, except `cancel_during_inline_wait_fenced` (P21) |
| B. Gate tests not named | P23 (`gate_starts_waiting_only_with_tool_inventory`, `turn_finished_gate_values`); P17 (the other three) |
| B. Other spec 12 tests | P23 (`cancel_before_prompt_not_counted_in_turns_used`, `lockdown_violation_after_question_sets_also_asked`); P34 (C18 fast) |
| B. `outcome_class_per_status` | P17 |
| B. Token test names | P01 |
| B. Audit strings | P13 (§11.2) |
| B. Terms cases | P31 (acceptance), P32 (router skip); `TERMS_QUOTE_SETS` frozen in P05 |
| B. Slow tier: 10,000-event replays, router fuzz | P20, P32 |
| B. `insert_call_request_scoped_ids_are_distinct` | P11 |
| B. M2 subset of contract cases, workflow suite, replay rows | Appendices A and B |
| B. C9b | P25 (call site), P34 (fast), P46 (integration) |
| B. S43 helper owner | P29, re-exported by P37 |
| B. Crash-matrix scenarios | Appendix C, owned by P40; P46 may add entries |
| B. Question-producing handler | P08 `test_util` |
| B. Live harness | P44 live mode, S46, §8.4 |
| C. Tests needing later code | P23, P25, P34 take them (each entry lists them) |
| C. `completed_turn_drains_unreported_calls`, `lockdown_violation_audited_once` | P25 |
| C. C23 hook | call site in P17, test in P17 |
| C. Request-scoped API ids | P11 store case; API loop at M6 |
| C. CRD-05, CRD-03, NET-12 | S12; O7 (3) |
| D. E7 waits for E4 | E7 does not wait for E5 |
| D. Checkpoint types not frozen | P02 |
| D. `Router` neither frozen nor a dependency | P05 freezes the signatures; runtime uses `RoutePort` (P06); P34 implements it for `Router` after P32 |
| D. W4.3 missing dependencies | P37 needs P31, P32, P19 |
| D. R6 and the scrubber | P08 re-exports (P15 if E5 is late); E5 wording |
| D. Crash-point call sites | §4.6 |
| D. `it_token_lookup_pg` needs credentials | P35 needs P14 |
| D. Wave 0 in series | §7.1: P02 to P04 need nothing from P01 |
| E. Too large | 47 packages, each at most about 5,000 lines |
| F. Checkpoints deferred vs AUD-03 | S44; P33 |
| F. Dev-build notice in `/health` | S23; P27 |
| F. INV-22 | P30 test against the in-memory hash of `local-api.token` |
| F. Memory dev edges | P18: B1 and B3 empty, no memory dev edge; tests that need `MemoryService` deferred (Appendix B) |
| F. otel stays M4 | §8.3 item 3 |
| F. §1 facts | §1 |

### 11.2 Critic points not taken

1. **"PZ-14-2 belongs in W3.4."** Not taken. No M2 code reads where managed settings live. The init gate compares
   `system/init` with the baseline and rejects anything extra, whatever loaded it (spec 14 R-16). The only reader is
   the `doctor` check `providers.claude.managed_settings`, which lands in `m7-ops`. Draft decision 63 settles PZ-14-2
   from the Claude Code documentation anyway (spec 14 decision 64), so it needs no package.
2. **"Re-point each Z consumer to its package branch, or to `M2:close`."** Not taken as the main route. Package
   branches are local and never pushed, and the registry should name only branches that spec 11 §3 knows. Moving a
   start blocker to `M2:close` would let code depend on an unsettled fact, against CLAUDE.md rule 5, and extending
   decision 62's pattern is the owner's call. The probes are cheap to settle before wave 0 (E2, E3). Only a PostgreSQL
   16 half that the manual cannot settle goes to the owner.
3. **"W0.2 and W0.3 need W0.1, so wave 0 takes three package lengths."** The premise holds only for the providers
   interfaces. The audit, otel and policy interfaces (P02, P03) and the schema (P04) use nothing from P01. Wave 0 runs
   four packages in parallel, and only P05 waits for P01.
4. **"Put the audit-strings test in W0.4 (against `EVENT_TYPES`) or W3.2."** Placed in P13 instead. The test checks
   that every `ProviderAuditFact` maps to a catalogue string. That mapping is written once, in the runtime, where the
   mem store's `abandon_turn` first converts facts to events (P13), and store-pg reuses it (P38). The freeze package
   P06 has no facts to map yet.
5. **"Drop `KeyFile`, `CheckpointFileStore` and endorsement; AUD-03 needs a model, a mem store and a test signer."**
   Taken, with one addition the critic did not mention. The `AuditLog` trait's checkpoint storage methods and contract
   cases 7 and 8 still run at M2 on mem and on pg, because the trait is frozen whole and spec 11 §3.4 runs both contract
   macros on store-pg (S44). No `MemCheckpointStore` is needed: the verifier takes checkpoint lines as data.

## 12. Traceability

### 12.1 Spec 11 §3.4 Deliverables → package

| deliverable | package(s) |
|---|---|
| `daromadar-types`: `AttemptGate` in `dispatch` | P01 |
| store-pg: migrations | P04 |
| store-pg: `apply_grants` | P04 |
| store-pg: `ControlStore` for workspaces, actors, api_tokens, runs, turns, messages | P29 |
| store-pg: `ControlStore` for tool_calls, approvals | P35 |
| store-pg: grants (`GrantStore`), budgets, policy versions, provider state | P38 |
| store-pg: notifications | P29 |
| store-pg: `AuditLog` for audit_chains, audit_events, audit_payloads | P26 (contract case 11 by P43) |
| store-pg: `testdata/schema.snapshot` and `cargo xtask schema-snapshot` | P04 |
| store-pg: `api_tokens` carry `auth_mac` under K_auth; no `Caller` from a failing row | P09 (mem), P29 (pg), P30 (daemon verification, O7 (4)) |
| runtime: `agent_run` workflow | P25 |
| runtime: the `ToolDispatcher` implementation | P14, P17 (step 7 by P21) |
| runtime: call ledger | P06 (table), P11 (mem), P35 (pg) |
| runtime: approvals flow with `approval.inline_wait` | P21 |
| runtime: turn-attempt receipts | P23 (owed), P18 (rendered) |
| runtime: transcript | P09 (store), P18 (render) |
| runtime: minimal context assembly | P18 |
| runtime: `ControlStore` trait + mem impl + `assert_control_store_contract!` | P06 (trait, skeleton), P09, P10, P11, P13 (mem and cases) |
| runtime: crash-injection seam | P06 (trait, points, fake), §4.6 call sites, P30 (`AbortingCrashPoints`) |
| runtime: `call!` exactly as spec 12 §9; `call_factory_reinvocable` | P25 |
| policy: Cedar schema and evaluator for the M2 actions, fail-closed diagnostics | P12 |
| policy: `@ask` obligation collection, `AllowOnce` digest grants | P12, P19, P03 (`grant_digest`) |
| audit: event model, canonical encoding | P02 |
| audit: hash chain | P07 |
| audit: verifier | P33 |
| audit: `AuditLog` + mem impl + `assert_audit_log_contract!` | P02 (trait), P07 (mem, cases 1 to 10), P43 (case 11) |
| audit: checkpoints deferred | S44 (model and storage at M2, production at M4) |
| mcp: rmcp server (pinned) | P36 |
| mcp: per-turn bearer auth | P28 (cache), P14 (`TurnCredentials`) |
| mcp: Host/Origin checks | P28 |
| mcp: legacy and 2026-07-28 eras; depends on types only; descriptors as data | P36 |
| tools: `notify_user`, `artifact_read`, `dev_effect_append` | P08 (catalogue), P15 (handlers) |
| providers: `ProviderHarness` | P05 |
| providers: Claude spawn recipe | P16 (shared machinery), P24 (Claude argv, env, files) |
| providers: init gate | P24 |
| providers: stream parser, usage and rate-limit extraction | P20 |
| providers: startup self-test | P31 |
| providers: golden-transcript tests from P fixtures | P20, P24 |
| providers: `scripted` module behind `scripted-cli` | P40 |
| console: `/api/v1` endpoints with local-API token auth | P27, P30 (`AuthStore` logic), P41 (services) |
| daemon: `serve` | P37, P41 |
| daemon: `migrate` (outer lock, per-schema migrators, grant pass) | P30 (over P04) |
| daemon: dev build guard | P30 |
| daemon: `AbortingCrashPoints` | P30 |
| cli: `init`, `db migrate`, `serve`, `audit verify` | P42 (over P37, P30) |
| cli: `ask`, `approve`, `runs list`, `runs show` | P39 |
| cli: binary target `daromadar-scripted-cli` | P40 |
| xtask: `invariants` | P01 |
| xtask: `schema-snapshot` | P04 |
| xtask: `verify --release` | P42 |
| minimal `init` (dirs, templates, bootstrap, migration pass, workspace and owner, `auth-mac.key`, `local-api.token` and row) | P37 |
| `dev_effect_append` (Effect, `dev_effect`, feature `dev-tools`, `[dev] tools = true`, `effects.log` with fsync) | P08, P15, P12 (Cedar action), P19 (expressible rule) |
| crash-point table of spec 11 §3.4 (the nine variants) | §4.6 |
| `ScriptedHarness` | P23 |
| `daromadar-scripted-cli` behaviour (F1 to F5, scenarios, before-init cases) | P40 |
| acceptance scenarios A1, A2, B1, B2 | P45 |
| further acceptance tests A3, C, D, E, F | P45 |

### 12.2 Spec 11 §3.4 Exit → package

| exit item | package(s) |
|---|---|
| fast: dispatcher step tests for brief §6.1 steps 1 to 9 | P17 (step 7 cases in P21) |
| fast: ledger state machine table tests | P06 |
| fast: `assert_control_store_contract!` on mem | P09, P10, P11, P13 |
| fast: `assert_audit_log_contract!` on mem | P07, P43 |
| fast: control-store contract auth-row case | P01 (digests), P09 (case), P30 ("no Caller", O7 (4)) |
| fast: `call_factory_reinvocable` | P25 |
| fast: `check_regex_bounds_within_re_dupmax` | P01 |
| fast: Claude parser on every PC-* fixture | P20 |
| fast: init gate rejects each canary or violation fixture | P24 |
| fast, step P: `AttemptGate` states | P01 |
| fast, step P: a call before init is held, served after the gate opens, `unavailable` without a row on timeout or close | P14 (hold), P17 (gate checks), P36 (`waiting_gate_serves_discover_and_list`) |
| fast, step P: model output before init is a violation; an error result, a missing init, a lost server and a logged-out init with the baseline's inventory are not; lack-only lists per §2 | P24, P23 (runtime classes) |
| fast, step P: a gate closed before or during startup sends no prompt and is no violation | P24, P16 (generic), P23 |
| fast, step P: the gate is closed before every stop signal, no write in front | P24, P23 |
| fast, step P: dispatcher gate checks before insert, at each admitting CAS, before the handler | P17 |
| fast, step P: Claude duplicate matrix | P14, P36 (mcp half) |
| fast, step P: run fence of the store | P13 (mem), P35 (pg) |
| fast, step P: every row a closed gate ends owes a receipt | P17, P18 |
| fast, step P: attempt task outlives a dropped step; sticky stop facts | P23, P10 (store), P34 (`stop_facts_survive_restart`) |
| fast, step P: stop mapping | P24, P23 |
| fast, step P: repair of `executing` rows of ended attempts | P11 (store), P34 (reconciler) |
| fast, step P: refusal markers and injected user lines | P20, P23 |
| fast, step P: Claude never gets `--json-schema` | P24 |
| fast, gaps: receipts until delivery proven, receipts of failed turns, drain of unreported calls | P18, P25 |
| fast, gaps: one question per turn, questions after the turn | P22, P10 (store) |
| fast, gaps: taint of rendered parent records | P18 |
| fast, gaps: the lockdown report | P31 (report), P25 (audited once) |
| fast, gaps: canary port and certification expectation | P01, P28, P31, P41 |
| fast, gaps: request-scoped API call ids | P11 (the API loop is M6) |
| fast: MCP replays PM-1 through `oneshot`; 401 bad token; 403 foreign Origin | P36, P28 |
| fast: `init` step engine and `migrate::plan` tests | P37, P30 |
| fast: dev build guard table | P30 |
| integration: both contract macros on store-pg, PostgreSQL 16 and 18 | P26, P29, P35, P38 (16 in CI) |
| integration: `schema-snapshot --check` | P04 |
| integration: `init` re-run changes nothing | P37 (library), P45 (binary) |
| integration: scenarios A1, A2, A3, B1, B2, C, D, E, F | P45 |
| integration: crash matrix rows M2 builds, C22, C24, C28 included | P46; fast-only rows C23, C25, C29 in P17 and P34 |
| integration: pg contract repeats the auth-row case | P29 |
| red-team: every M2 row green, `invariants --milestone M2` green | §12.3; P01 (tool); close |
| release: `cargo xtask verify --release` green | P42, close |
| live: A1, B1, D with the real `claude`; SEC-LOCK-12 with every canary | P47 (tests), close §8.4 (run) |
| live: PC-4, PC-8, PC-9, PR-16-08 run and settled before the live close | Z1 and F1 (§8.2) |

### 12.3 SEC rows placed at M2 (spec 11 §10.2) → package

| row | tier | package | test location |
|---|---|---|---|
| DSP-01 | F | P08 | tools `#[cfg(doctest)] pub mod redteam`, `sec_dsp_01_permit_not_constructible` |
| DSP-02 | F | P08 | tools `redteam`, permit for another digest |
| DSP-03 | F | P01 (exists) | `xtask/src/dag/rules/tests/redteam/` |
| DSP-04 | F | P23 | runtime, `api_and_mcp_paths_same_rows` on the InProcess path |
| DSP-05 | F | P36 | mcp: unknown tool, invalid args with no `executing` row, canary bearer for every tool |
| APR-01 | F | P21 | runtime |
| APR-02 | F | P01 | zaamin-core redteam |
| APR-03 | I | P45 | cli `tests/integration/redteam/apr.rs` |
| APR-04 | F | P21 | runtime |
| APR-07 | F | P08 | tools catalogue `no_tool_resolves_approvals` |
| APR-09 | F | P21 | runtime |
| APR-11 | I | P45 | cli `tests/integration/redteam/apr.rs` |
| EFF-01 | F | P34 | runtime crash injection on `MemJournal` |
| EFF-02 | I | P46 | cli `tests/integration/redteam/eff.rs` |
| EFF-03 | F | P14 + P36 | runtime duplicate matrix; mcp half |
| EFF-04 | F | P01 | zaamin-core redteam |
| EFF-05 | F | P34 + P01 | runtime (C20 logic), zaamin-core part; C20 integration in P46 |
| EFF-06 | F | P17 + P34 + P35 | variant A (C23) in P17; variant B (C24) and the paged scan (C25) in P34; `cancel_vs_executing_race` in P35 |
| EFF-07 | F, I | P24 + P23 (F), P35 (I) | providers recorded signal order; runtime interleavings; store-pg `tests/integration/redteam/eff.rs` |
| NET-01 | F | P28 | mcp |
| NET-02 | F | P28 | mcp |
| NET-03 | F | P28 | mcp |
| NET-04 | F | P28 | mcp |
| NET-05 | I | P45 | cli `tests/integration/redteam/net.rs` |
| NET-11 | F | P28 | mcp |
| NET-12 | F | P01 | types `dispatch` (S12) |
| AUD-01 | F | P33 | audit |
| AUD-02 | F | P33 | audit |
| AUD-03 | F | P33 | audit, test signer (S44) |
| AUD-04 | F | P33 | audit |
| AUD-07 | F | P11 | runtime, `MemAuditLog` failure hook |
| LOCK-01 | F | P24 | providers fixtures |
| LOCK-05 | F | P24 | providers env builder (allowlist from P16) |
| LOCK-06 | F | P24 | providers per-turn dir |
| LOCK-07 | F | P31 | providers version vs last self-test |
| LOCK-12 | L | P47, run at the close | cli `tests/integration/redteam/lock.rs`, `live` |
| LOCK-13 | F | P24 + P17 + P23 + P36 | providers, runtime dispatcher and attempt, mcp |
| VND-01 | F | P24 | providers argv denylist |
| VND-02 | F | P31 | providers spawn and login paths, recording filesystem fake |
| VND-03 | F | P31 | providers `EnvSecretSource` fake (S36) |
| CRD-01 | F | P24 | providers argv vs token bytes |
| CRD-02 | F | P30 | daemon `redteam::crd` (serve half; doctor half per O7) |
| CRD-03 | F | P24 | providers per-turn config files (S12) |
| CRD-04 | F, I | P09 (F), P29 (I) | runtime mem contract; store-pg `tests/integration/redteam/crd.rs` |
| CRD-05 | F | P23 | runtime token half and `on_turn_end`; proxy half per O7 (3) |
| TNT-01 | F | P01 | types `taint` redteam |
| TNT-02 | F | P09 (pg in P29) | runtime contract |
| TNT-03 | F | P34 | runtime |
| INJ-06 | F | P18 | runtime |
| INJ-09 | F | P15 + P18 | tools and runtime |
| INJ-11 | F | P20 + P23 | providers and runtime |

51 rows, the same set as `xtask/redteam.toml`.

### 12.4 Spec 12 crash matrix → package

| row | crash point | call site | fast test | integration | note |
|---|---|---|---|---|---|
| C1 | `BeforeBeginAttempt` | P23 | P34 replay | P46 | |
| C2 | `AfterBeginAttempt` | P23 | P34 replay | P46 | |
| C3 | `TurnAfterToolDone` | P17 | P34 replay | P46; acceptance C in P45 | |
| C4 | `DispatchAfterMarker` (Effect) | P17 | P34 replay | P46 | |
| C5 | `DispatchAfterMarker` (IdempotentWrite, `notify_user`) | P17 | P34 replay | P46 | |
| C6 | `InInlineWait` | P21 | P34 replay | P46 | |
| C7 | `AfterPauseCommit` | P23 | P34 replay | P46 | |
| C8 | none (suspended on `approval:{id}`) | — | P34 replay | P46; acceptance A in P45 | |
| C9 | `AfterDecisionCommit` | P21 | P34 replay | P46 | |
| C9b | `ApprovalAfterResolve` | P25 | P34 replay | P46 | |
| C10 | `AfterExecStepMarker` | P21 | P34 replay | P46 | |
| C11 | `ExecAfterMarker`, `ExecAfterEffect` | P21 | P34 replay | P46; acceptance B1, B2 in P45 | |
| C12 | `AfterExecDoneBeforeStepCommit` | P21 | P34 replay | P46 | |
| C13 | none (suspended on `answer:{q}`) | — | P34 replay (question handler) | `m4-vault-wiring` | O7 (1), S45 |
| C14 | `AfterAnswerCommit` | P22 | P34 replay (question handler) | `m4-vault-wiring` | O7 (1), S45 |
| C15 | `InCompaction` | `m4-runtime` | `m4-runtime` | `m4-runtime` | spec 11 §3.4 |
| C16 | `InStartScheduledRun` | `m4-vault-wiring` | `m4-vault-wiring` | `m4-vault-wiring` | O7 (1) |
| C17 | none (orphan child) | — | P35 `it_token_lookup_pg` (401 after restart) | P46 (scripted orphan scenario) | |
| C18 | none (revoke or tighten while down) | — | P34 `grant_revoked_between_settle_and_exec_across_restart_not_executed` | P46 (both variants) | |
| C19 | `AfterBudgetApprovalCommit` | `m4-policy` | `m4-policy` | `m4-policy` | O7 (1) |
| C20 | none (cancel during exec, then kill) | — | P34 `orphan_executing_after_cancel_repaired` | P46 | SEC-EFF-05 |
| C21 | none (no death; hold past a reconciler pass) | — | P34 `cancel_during_dispatcher_effect_records_done` | P46, no restart | S28 |
| C22 | `AfterEndTurnCommit` (Completed, QuotaExhausted) | P23 | P25 `finished_attempt_not_rerun`; P34 replay | P46 | |
| C23 | `DispatchBeforeMarker` (hook) | P17 | P17 `cancel_between_allowed_and_marker_fails_interrupted`; P34 replay | fast only | spec 12 §17.5 |
| C24 | `AfterCancelCommit` | P25 | P34 `undelivered_cancel_delivered_by_reconciler` | P46 | |
| C25 | none (paged scan, limit 1) | — | P34 `orphan_repair_only_listed_ids` | fast only | |
| C26 | `InTribunalReview` | `m6-router` | `m6-router` | `m6-router` | spec 11 §3.4 |
| C27 | none | `m6-router` | `m6-router` | fast only | spec 11 §3.4 |
| C28 | none (held in-turn Effect, stop, death) | — | P34 `orphan_of_ended_attempt_repaired_in_live_run` (restart and panic) | P46 | S28 |
| C29 | none (insert after `end_turn`) | — | P17 `insert_after_end_turn_refused`; P34 replay | fast only | |

## Appendix A: spec 13 contract cases at M2

"M2" means the case runs on `MemControlStore` in the package named, and on `PgControlStore` in the matching pg package
(P29 for P09 and P10, P35 for P11 and P13, P38 for the policy and provider stores). "Later" names the milestone, under
O4 (a). With O4 (b), every "later" case that belongs to a store trait moves to M2.

| group | M2 (package) | later |
|---|---|---|
| tenancy | `bootstrap_creates_owner_daemon_chain`, `bootstrap_slug_unique`, `session_lookup_respects_expiry_idle_and_revocation`, `api_token_lookup_by_hash_and_single_local_cli`, `auth_rows_store_and_return_mac`, the auth-row case, `workspace_isolation_on_every_read` (P09) | — |
| runs | `create_run_dedupes_run_id_and_client_request_id`, `create_run_appends_initial_messages_from_seq_1`, `derived_run_inherits_taint` (continuation and followup origins), `runs_missing_engine_start_until_marked`, `list_runs_keyset_pagination_is_stable`, `set_run_status_cas_rejects_unexpected_from`, `terminal_run_status_is_final`, `replayed_status_change_is_noop_without_audit`, `taint_only_grows_and_tainted_at_set_once`, `set_run_status_wait_ref`, `waiting_status_rewritten_with_new_wait_key` (P09); `begin_turn_refused_after_cancel`, `cancel_undelivered_listed_until_marked` (P13) | `derived_run_inherits_taint` cron and one-shot variants (`m4-vault-wiring`) |
| turns | `attempt_numbering`, `turn_state_table_exhaustive`, `token_lookup_live_states`, `pause_first_wins`, `pause_from_starting`, `mark_running_after_pause_keeps_paused`, `end_turn_not_started_from_starting`, `turns_used_counts_turn_after_abandoned_attempt`, `end_turn_persists_step_result`, `end_turn_persists_run_vendor_session`, `stop_facts_sticky`, `revoke_turn_token_without_token`, `token_lookup_returns_actor_and_provider`, `change_seq_per_run` (P10) | — |
| ledger | `insert_call_allocates_gapless_call_seq`, `insert_call_dedupes_vendor_call_id_within_attempt_only`, `insert_call_request_scoped_ids_are_distinct`, `insert_call_duplicate_writes_nothing`, `insert_call_refused_for_ended_attempt`, `call_by_vendor_id_within_attempt_only`, `receipt_flag_sets_receipt_required`, `executing_to_failed_interrupted_every_class`, `close_moves_accepted_after_token_revoked`, `insert_call_reports_paused_attempt`, `call_transitions_match_table_exhaustively`, `ledger_table`, `idempotent_write_cannot_skip_executing`, `effect_call_cannot_finish_without_executing`, `approved_never_goes_to_done`, `reject_source_is_owner_only`, `done_extends_run_taint_in_same_commit`, `executing_consumes_once_grants_atomically`, `consume_once_rejects_other_call`, `once_grant_call_id_roundtrip`, `executing_refused_for_revoked_attempt`, `calls_for_turn_no_spans_attempts_in_order`, `executing_recheck_basis_stale`, `effect_marker_refused_on_detecting_tx`, `head_mismatch_survives_rollback`, `repair_orphan_executing_listed_ids_only`, `orphan_executing_calls_lists_qualifying_rows_only` (P11); `run_fence` (tool approvals only), `executing_refused_after_cancel`, `allowed_refused_after_cancel`, `abandon_repairs`, `abandon_after_stop_violation_decertifies`, `reapprove_call_atomic` (P13) | `run_fence` budget and egress kinds (`m4-policy`, `m5-egress`); `executing_records_volume_taint` (`m5-sandbox`) |
| transcript and receipts | `turn_input_idempotent`, `owed_receipts_until_delivered`, `end_turn_clears_only_delivered`, `failed_turn_reowes_reported_receipts`, `turn_input_replay_after_not_started`, `end_turn_receipts_by_end_kind`, `append_messages_gapless_and_since`, `redact_message_keeps_digest_and_increments_redaction_no`, `second_redaction_succeeds`, `redaction_without_increment_rejected` (P09, P10) | `summary_idempotent` (`m4-runtime`); `annotation_reowes_receipt` (`m4-runtime`); `redact_matches_cas_mismatch_stale`, `redact_matches_notification_body` (M4 maintenance) |
| questions and notifications | `record_question_ends_call`, `record_question_closed_on_terminal_run`, `one_question_per_turn`, `post_turn_question_leaves_turn_unchanged`, `record_question_pauses_and_labels_trust`, `answer_question_once`, `answer_after_deadline_closed`, `question_unresolved_promises_listed_until_marked`, `answer_on_terminal_run_closed`, `settle_question_emits_once`, `notification_trust_immutable` (P10); `cancel_closes_open_question` (P13) | `memory_review_notification_once_per_run` (`m4-memory`) |
| approvals | `one_pending_approval_per_call`, `decide_applies_once_and_identical_retry_returns_receipt`, `decide_conflicting_retry_is_conflict`, `decide_after_deadline_settles_expired`, `decide_digest_mismatch_rejected`, `decide_by_daemon_actor_rejected`, `decide_creates_one_grant_per_obligation`, `decide_leaves_ledger_untouched`, `park_after_decision_returns_already_decided`, `decide_while_requested_leaves_ledger_to_inline_waiter`, `settle_execute_owner_reject_expire_cancel`, `reapprove_from_approved`, `inline_reapprove_from_requested`, `exec_recheck_outcomes_store_stamp`, `settle_expire_loses_to_timely_decision`, `allow_decision_mac_verifies_after_decide`, `settle_approval_idempotent`, `unresolved_promises_listed_until_marked`, `cancel_effects`, `finish_closes_pending_approvals_and_questions` (P13) | `budget_approval_shape`, `budget_approval_open_idempotent` (`m4-policy`); `one_pending_egress_card_per_origin_counts_attempts`, `egress_card_has_no_promise`, `stale_egress_card_expired_and_replaced`, `expire_stale_egress_cards_past_deadline_only`, `finish_cancels_pending_egress_cards` (`m5-egress`) |
| audit and emit | `emit_appends_gapless_chain_with_prev_hash`, `failed_cas_appends_no_audit_and_no_outbox`, `audit_per_mutation` (P09 to P13, each for its methods) | `gc_never_touches_audit_notes_or_outbox` (M4 maintenance) |
| budgets | `settle_orphans_scopes` (P13) | — |
| providers | `profile_credential_handle_rule` (P05 mem; P38 pg) | — |
| control MACs | `grant_insert_sealed_key_unavailable`, `grant_candidates_return_only_valid`, `policy_builtin_row_only_null_mac`, `approved_decision_requires_mac`, `sealed_authority_writes_key_unavailable` (decide, grant, policy activation, grant revoke, run cancel), `grant_source_approval_immutable_and_survives_run_gc` (immutability part), `policy_error_mapping`, `control_mac_unchanged_outside_remac` (grant, approval, policy version) (P11, P13; pg in P38) | the schedule parts, the run-gc part, `schedule_and_skill_mac_stored_and_returned`, `schedule_mac_immutable` (M4); `remac_rows_rewrites_listed_rows_only`, `remac_emits_sys_event` (`m4-policy`) |
| schedules | — | all schedule and tick cases (`m4-vault-wiring`) |
| skills | — | `skill_digest_lookup`, `skill_enable_change_emits_enabled_changed` (`m4-runtime`) |
| workspace connections, volumes | — | `workspace_connection_records_origin_only_when_clean` (`m5-egress`); `mark_volume_trusted_owner_only` (`m5-sandbox`) |
| notes, lexical, index jobs | — | all (`m4-memory`) |
| static and unit | `schema_enum_drift` (M2 enums, P26), `control_row_digest_vectors` approval-decision (P11), `auth_row_digest_vectors` (P01), `check_regex_bounds_within_re_dupmax` (P01), `grant_constraint_json_roundtrip` (P26), migrator unit tests (P04), model-based proptest (P11; slow) | schedule and skill digest vectors, memory and schedule enums in the drift test (M4) |
| integration only | `grant_constraint_roundtrip_matches_mem` (P38), the migrate list and `orchestrator_applies_engine_grants_then_grants_sql` (P04), `privilege_matrix`, `constraint_catalogue`, `guard_triggers` (P26), `control_mac_tamper_pg` M2 part (P38), concurrency `chain_append_8_concurrent_gapless` (P26), `message_seq_concurrent_gapless`, `pause_race_first_wins` (P29), `decide_race_one_applied`, `park_vs_decide_race`, `cancel_vs_executing_race` (P35), `reserve_race_respects_limit`, `once_grant_race_one_use` (P38), probes as tests (P04) | `gc_deletes_parent_of_followup`, `remac_rows_pg`, `admit_tick_serializes_concurrent_ticks`, lexical, GC (M4); `outbox_two_consumers_no_double_claim`, `outbox_late_commit_not_lost`, `outbox_version_monotonic_per_entity` (`m4-telemetry`; M2 only inserts outbox rows) |

## Appendix B: spec 12 test suites at M2

| suite | M2 (package) | later |
|---|---|---|
| ledger, control_store_contract | P06, P09 to P13 | — |
| credentials | P14 (registry-level); the attempt-dependent ones in P23; `attempt_ended_called_at_gate_close_and_after_end_turn_abandon_and_cancel`, `no_exec_claim_or_auxiliary_call_during_shutdown_drain`, `startup_reconciler_abandons_open_attempts_before_listener` in P34; `run_ended_called_on_cancel_and_finish` in P25 | — |
| gate | P14 (held calls), P17 (dispatcher checks, C29), P21 (`gate_closed_parks_inline_wait`, `closed_gate_opens_no_approval`), P23 (attempt-level) | — |
| attempt task | P23 | — |
| duplicates | P14 (all) | — |
| outcome | P23 (all) | — |
| dispatcher | P17 (all except below); `api_and_mcp_paths_same_rows` in P23; `cancel_during_inline_wait_fenced` in P21 | `skill_scope_denies` (`m4-runtime`) |
| integrity | `audit_mismatch_denies_effect_only`, `audit_mismatch_blocks_approved_effect_exec`, `acknowledged_mismatch_reenables_effects`, `decide_allow_while_sealed_refused_deny_allowed`, `approval_mac_tampered_fails_reeval_blocked`, `inline_approval_mac_not_valid_denied_policy_recheck`, `audit_hold_checked_before_policy_evaluation`, `row_digests_use_spec13_domains` (approval-decision), `run_without_skill_or_schedule_never_touches_vault`, `effect_marker_refused_on_detecting_tx_fails_reeval_blocked`, `blocked_by_per_7_5_step` (P22, the exec parts with P21) | `exec_while_sealed_waits_unseal_then_runs_once`, schedule and skill cases, `skill_enable_change_audits_enabled_changed` (M4) |
| approvals | `inline_allow_executes_in_turn`, `inline_deny_returns_feedback`, `inline_timeout_pending_and_pause`, `sibling_inline_waits_end_on_pause`, `inline_zero_means_immediate_pending`, `cas_single_executor_race`, `decide_after_deadline_db_clock_expired`, `decide_by_daemon_actor_rejected`, `decide_leaves_ledger_untouched`, `decide_digest_uses_passed_now`, `decide_on_terminal_run_marks_promise_resolved`, `exec_reevaluates_with_fresh_grants`, `reeval_needs_new_approval_reapproves`, `once_grant_consumed_with_executing_marker`, `inline_approved_read_passes_executing`, `once_grant_consumption_failure_fails_reeval_blocked`, `exec_uses_stored_args`, `reapprove_uses_reapprove_call`, `ttl_from_spec07_by_unattended_predicate`, both `recheck_basis_stale_retries_*`, `sibling_taint_between_eval_and_cas_seen`, `dispatcher_plain_allow_stale_basis_reevaluates`, `once_grant_not_shared_by_identical_sibling` (P21); `grant_revoked_between_settle_and_exec_across_restart_not_executed` (P34) | `allow_for_run_creates_run_grant`, `always_allow_creates_permanent_grant_not_cedar_text` (`m4-policy`, O8); `budget_approval_parks_and_resumes`, `budget_approval_reused_on_turn_step_rerun` (`m4-policy`); `egress_card_no_promise`, `stale_egress_card_expired_and_replaced`, `finish_cancels_pending_egress_cards` (`m5-egress`); `inline_approve_then_page_navigates_binding_changed` (`m5-browser`) |
| workflow | `lockdown_violation_settles_approvals_then_reroutes`, `lockdown_violation_question_keeps_retry_input`, `refusal_with_pending_approval_fails_run`, `lockdown_violation_audited_once` (turn cases), `completed_turn_drains_unreported_calls` (the M2 routes), `completed_single_turn`, `paused_then_approved_receipt_next_turn`, `paused_then_rejected_feedback_next_turn`, `asked_user_answer_next_turn`, `ask_user_timeout_notice`, `approvals_and_question_same_attempt`, `quota_reroute_replays_transcript`, `wait_until_sleeps_until_reset`, `wait_for_login_route`, `transient_backoff_then_reroute`, `error_table_covers_every_spec05_class`, `max_turns_fails`, `budget_abort`, `cancel_while_waiting_approval`, `owner_note_delivered_next_turn`, `version_missing_blocks`, `failover_emits_provider_failover`, `step_signatures_match_spec01`, `every_wait_writes_its_wait_key`, `approval_queue_parks_before_each_await`, `finished_attempt_not_rerun`, `cancel_before_park_interrupts` (P25, two `ScriptedHarness` providers where a reroute is needed) | `expired_unattended`, `wait_for_unseal_route`, `unseal_wait_and_notice`, `exec_unseal_wake_sets_running_before_retry`, `on_unsealed_resolves_exact_wait_key`, `sealed_policy_hold_parks_before_turn` (`m4-vault-wiring`); `context_overflow_compacts_once`, `cached_cap_exceeded_forces_compaction_and_replay` (`m4-runtime`); `breaker_open_waits_for_resume`, `question_then_breaker_distinct_status_steps` (`m4-policy`); the reviewer and compaction parts of `lockdown_violation_audited_once` (M4, M6) |
| termination and reconciler | all except below (P34) | `reconciler_expires_stale_egress_cards` (`m5-egress`); `followup_with_deleted_parent_starts_without_parent` (`m4-runtime`); `cancel_with_executing_workspace_handler_drains_before_lock_handover`, `next_run_cannot_reuse_previous_run_browser_tunnel` (M5) |
| budgets on crash | — | `aux_reservation_crash_settled` (C15, C26), `attempt_settlement_spares_live_aux` (C27) (M4, M6) |
| replay crash simulation | C1 to C12 (C9b), C13, C14, C18, C22 to C25, C28, C29 (P34) | C15 (`m4-runtime`), C16 (`m4-vault-wiring`), C19 (`m4-policy`), C26, C27 (`m6-router`) |
| questions | all (P22) | — |
| taint | `derived_run_inherits_taint` (continuation), `late_parent_result_taints_child_before_prompt` (P18) | followup, cron and one-shot variants (M4) |
| context | `block_order_and_stable_prefix`, `b0_and_mcp_instructions_agree`, `nonce_fresh_per_rendered_result`, `history_rewraps_untrusted_results`, `estimate_is_conservative`, `receipts_format_golden`, `terminal_mcp_result_owes_until_proven`, `gate_rows_owe_receipts_after_completed_turn`, `receipt_and_history_show_result_once`, `turn_input_holds_no_result_text`, `receipts_bounded_and_complete`, `cancelled_parent_owed_calls_in_child_prompt`, `failed_turn_not_in_history`, `failed_turn_reowes_receipts`, `abandoned_api_effect_reported_after_paused_attempt`, `stopped_process_owes_receipts_when_paused`, `executing_call_listed_still_running_and_stays_owed`, `history_excludes_abandoned_attempts`, `tool_names_bare_in_guide` (P18) | `b3_instruction_channel_trusted_only` (`m4-memory`); `compaction_threshold`, `summary_idempotent`, `overflow_never_loops` (`m4-runtime`) |
| sessions | all (P18) | — |
| deny all | all (P21) | — |
| budgets | `budget_rejected_ends_attempt_not_started`, `max_turns_counts_turn_after_crash_once` (P34), `llm_turns_purpose_values` (`turn`, P18) | `auxiliary_reservation_has_no_turn`, the `compaction` and `tribunal_review` purposes, `audit_integrity_counts_as_policy_denied` (M4, M6) |
| skills, schedules, egress_auth, run sandbox, tribunal | — | M4, M5, M6 |
| red-team | `sec_eff_03_*` (P14), `sec_eff_07_*` runtime (P23), `sec_lock_13_*` runtime (P17, P23), `sec_inj_11_*` runtime (P23) | — |
| slow | `cas_single_executor_race` 100,000 seeds (P21), workflow fuzz (P34) | — |
| integration | `crash_matrix.rs` M2 rows (P46), `m2_acceptance.rs` (P45), `live::real_cli_paused_turn` for `claude` (P47) | C13, C14, C16, C19 integration (O7); C26 (`m6-router`); codex and agy paused turns (M6) |

## Appendix C: scripted CLI scenario catalogue (owned by P40)

Each scenario is chosen by `[[scenario:<name>]]` in the task prompt. Each turn's behaviour comes from its input: first
turn, receipt present, denial present, or outcome-unknown notice present.

| scenario | behaviour | used by |
|---|---|---|
| `approve-once` | turn 1 calls `dev_effect_append {"line":"hello"}`; on a receipt it says done; on a denial it acknowledges the feedback; on an outcome-unknown notice it does not repeat | A1, A2, B1, B2, D; C8 to C12, C18 |
| `inline-approve` | as `approve-once`, waiting inside turn 1 | A3 |
| `notify-then-continue` | calls `notify_user`, then continues; a new attempt lists the completed call | C; C3; C5 |
| `paused-second-call` | after a PENDING_APPROVAL, a second tool call in the same turn | E |
| `text-only` | final text, no tool | C1, C2, F |
| `effect-in-turn` | an allowed `dev_effect_append` on the dispatcher path (policy permit), optional `hold_ms` | C4, C21, C28 |
| `inline-wait-crash` | an Ask that waits inline (`inline_wait = "20s"`) | C6 |
| `pause-then-wait` | pauses and parks on a never-decided approval | C7, C24 |
| `held-exec` | `approve-once` with `hold_ms` on the `exec:{id}` path | C20 |
| `result-completed`, `result-quota` | a completed result; a result with 429 and a `rejected` rate-limit event | C22 |
| `orphan-child` | keeps running after the daemon dies and repeats its call with the old token | C17 |
| `call-before-init`, `init-held-back`, `drop-and-resend`, `sigterm-resend` | the step P orderings of spec 11 §3.4 (F1 to F5) | P40 tests; available to P45 and P46 |
