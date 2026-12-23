# M2 plan: end-to-end slice

Written 2026-12-04 for the M2 orchestrator. Sources: spec 11 §3.4 (M2), the six reader digests of this
workflow, and the repository state checked today. Specs 05, 11, 14 and 16 are read from the
`specs/step-p-results` worktree (commit 400cfbc); the others from `main` (5b59edf). Nothing in any repository was
changed to write this plan.

## 0. Summary

M2 is about 160,000 lines of Rust, SQL and tests (roughly half code, half tests), spread over 12 crates plus
xtask. The plan cuts it into 4 freeze packages (wave 0) and 20 work packages (waves 1 to 5), then a close wave.
At most 4 packages build at once. Every package is a local branch that lands in `m2-slice` by rebase and
fast-forward. One pull request, `M2: end-to-end slice`, goes from `m2-slice` to `main` at the close.

The critical path runs through the runtime: runtime API (W0.4) → mem control store (W1.3, W1.4) → dispatcher (W2.2)
→ turn attempt (W3.2) → workflow and recovery (W4.1) → daemon wiring (W5.1) → acceptance and crash matrix (W5.3,
W5.4) → close (W6). Store-pg and providers run on two side chains of the same length or shorter.

Eleven owner decisions are needed (§9.1). Three of them block work: the control-MAC key at M2 (O3; without a key,
scenarios A, B, C and D cannot pass as specified), the ControlStore scope (O4; it changes an exit test), and
Claude enrollment at M2 (O6; without it no scripted or live run can route to `claude`). About 40 smaller spec gaps
have a proposed fix that needs no new owner choice (§9.2). They go into one spec pull request before code starts.

What "usable" means at M2: the owner can run `daromadar ask`, Claude answers through daromadar's MCP server with
the full gate, ledger, approval, audit and crash-recovery machinery, and `notify_user` and `artifact_read` are the
tools. Real tools (memory, HTTP, browser) arrive at M4 and M5. A dev build can be tried locally from `m2-slice` as
soon as W5.1 has landed (§7.1), before the M2 release.

## 1. Starting point (checked 2026-12-04)

| item | state |
|---|---|
| `main` | 5b59edf; M0 and M1 done; `daromadar-types` 6.7k lines, `zaamin-core` 28.5k, `zaamin-pg` 9.8k; every M2 crate is a 2-line skeleton |
| `specs/step-p-results` | 16 commits ahead of `main`, not merged; `xtask/src/probes.rs`, `probes/registry.rs`, `probes/run.rs` modified and not committed |
| worktrees | `m3-nuqta-core` (22 commits), `m3-silsila-core` (17), `m3-tijori-core` (17), `step-p-results`: all four build slots are taken |
| tijori-core | `m3-tijori-core` already has `Scrubber`, `register_ephemeral` and `stream()` (`crates/tijori-core/src/scrub/`), which tools, runtime and daemon need at M2 |
| probes, groups C and M | pending: PC-4, PC-8, PC-9, P-CL-20, PR-16-08 (the five Sonnet 5.5 turns the owner approved on 2026-12-02, with "M2 starts only after the 5 turns"); P-SYS-01 pending for its Linux half; PC-2 is `confirmed` on the branch but its fixture directory does not exist |
| probes, group Z with consumer M2 | pending: PZ-00-7, PZ-07-2, PZ-07-3, PZ-09-1, PZ-09-11, PZ-13-2, PZ-13-3, PZ-13-4, PZ-13-5, PZ-14-2, PZ-16-1 |
| xtask | `invariants` is a 38-line stub; `schema-snapshot` is a stub; `RELEASE_CHECK_ENABLED = false`; `redteam.toml` has the 51 M2 rows and `closed = ["M0", "M1"]`; SEC-DSP-03's tests already exist |
| types | `AttemptGate`, `GateState`, `GateClosed` and the `Canary*` types do not exist; `McpToken::generate(&dyn Entropy)` exists |
| PostgreSQL | 18 installed locally; 16 is not (CI's `integration (PostgreSQL 16)` job covers it) |
| fast tier | 4.821 s recorded on 2026-12-01 (load 5.13, so not judged) against the 5 s total budget, before M2 adds roughly 1,500 tests |
| disk | a worktree's `target/` is about 10 GB |

## 2. Before wave 0: entry steps

| step | what | who | blocks |
|---|---|---|---|
| E1 | Owner answers O1 to O11 (§9.1), one question at a time with `/ask`. O3, O4, O6 first. | owner, orchestrator | E5, wave 0 |
| E2 | Commit or drop the three dirty xtask files in `step-p-results`, then merge its PR (specs 05, 11, 14, 16 and the probe registry). | orchestrator | E5, m2-slice |
| E3 | Run the five approved probe turns (PC-4, PC-8, PC-9, PR-16-08, P-CL-20) with `cargo xtask probes run`, judge them, record results in `xtask/probes.toml`; a refuted probe updates its owning spec first (CLAUDE.md rule 5). Commit the scrubbed PC-2 capture (`cargo xtask fixtures scrub`, read before commit; raw recordings can hold personal data). Settle P-SYS-01's Linux half through a CI Linux run (no quota). Append `P` to `closed` when P closes. | owner (quota), orchestrator | per O1: before wave 0, or at the latest PR-16-08 and PC-9 before W2.1 finishes, PC-4, PC-8 and P-CL-20 before W3.4 starts |
| E4 | Finish and merge `m3-tijori-core` to `main` (it holds the `Scrubber`). | M3a agent | W2.1, W2.2, W5.1 |
| E5 | Spec pull request `spec/m2-decisions` to `main`: the O1–O11 answers and the §9.2 fixes, each as a recorded decision in its owning spec; `xtask/probes.toml` consumer changes (PZ-07-1, PZ-07-5, PZ-13-6 to M2). | orchestrator | m2-slice |
| E6 | Park `m3-nuqta-core` and `m3-silsila-core` (no builds) until M2 closes, if O2 says so. | orchestrator | slot count |
| E7 | `git worktree add ../wt/m2-slice -b m2-slice main` once E2, E4 and E5 are merged. Push `m2-slice` to `origin` after every landing (backup), and open the M2 pull request as a draft after wave 1 so CI (Linux, macOS arm64, PostgreSQL 16 and 18) runs on every push (O11). | orchestrator | wave 0 |

## 3. How the work is organised

### 3.1 Branches and landing

- The integration branch is `m2-slice` (spec 11 §3.4 "Parallelism"). Each package is a local branch `m2-<package>`
  in its own worktree `/Volumes/data/wt/m2-<package>`, cut from the current `m2-slice`.
- A package lands by `git rebase m2-slice`, then `git merge --ff-only` in the `m2-slice` worktree. The history of
  `m2-slice` stays linear, so it can be rebased on `origin/main` with a plain rebase when `main` moves (W3).
- Package branches are never pushed. `m2-slice` is pushed after each landing.
- Commit subjects follow CLAUDE.md §5 (`<crate>: <imperative summary>`), bodies cite spec sections.

### 3.2 Build slots

- At most four worktrees build at once (spec 11 §2, W6). The `m2-slice` worktree builds only while landing. It
  uses the slot of the package that has just finished, before the next package starts in that slot.
- A freed slot takes the next package whose dependencies have landed, in this priority order: runtime chain
  (W0.4, W1.3, W1.4, W2.2, W3.2, W3.1, W4.1, W5.1), then store chain (W2.3, W3.3, W4.3), then providers chain
  (W0.3, W2.4, W3.4), then W2.1, then fillers that depend on wave 0 only (W4.2 mcp, W4.4 console), then wave 5.
- Run `cargo xtask verify` when the machine load is below 4 (the test-budget total is "not measurable" above
  half the 8 physical cores); `/Volumes/data/wt/tools/gate-when-quiet.sh` helps (read its `exit N` line).

### 3.3 Integrator duties (orchestrator session)

- Lands packages, runs `cargo xtask verify` on `m2-slice` after each landing, pushes.
- Owns the interface sheet (§4) and the conflict log; approves freeze changes (§3.5).
- Collects types that packages define because the specs leave them undefined, and sends them to the owning specs
  in a second spec pull request `spec/m2-types` before the close (§9.2 S32).
- Owns the shared files (W2): root `Cargo.toml` `[workspace.dependencies]`, `deny.toml`, `xtask/src/crates.rs`,
  `xtask/coverage-ratchet.toml`, `.config/nextest.toml`, `xtask/probes.toml`, `xtask/redteam.toml`. Packages ask
  for one-line, sorted additions; the integrator makes them.

### 3.4 Definition of done for a package

1. Rebased on the current `m2-slice`; `cargo xtask verify` (the per-task loop of CLAUDE.md §4) green.
2. Its fast tests stay under 100 ms each; slow cases sit in `slow` modules; no `#[ignore]`.
3. `cargo xtask coverage fast` for its crates printed in the landing note; Fast95 crates aim at ≥ 95 % now,
   although the gate turns on only at the close.
4. Its integration tests green locally against PostgreSQL 18 (16 runs in CI on the draft PR).
5. Red-team tests named `sec_<area>_<nn>_<what>` in `redteam` modules (spec 11 §5.1, §10.3).
6. Crate README and `docs/` updated for the behaviour it adds (CLAUDE.md §5).
7. `/code-review` at a normal effort level on the package diff; findings fixed; loop re-run.
8. No change to a frozen interface without §3.5.

### 3.5 Freeze and interface changes

After wave 0 lands, the integrator tags `m2-freeze` on `m2-slice`. A later change to a frozen item is made in one
commit on `m2-slice` (or in the package that needs it, landed first) that updates the trait, every
implementation, the mem impl and the contract macro together, as W5 asks for core traits. The package that needs
the change asks the integrator first and names every user.

### 3.6 Several packages in one crate

Runtime (6 packages), providers (4), store-pg (2) and daromadar-cli (3) are each worked on by several packages.
Each package owns named modules (listed in §5); `lib.rs` module lines and `Cargo.toml` feature lines are additive.
The internal seams that let runtime packages work in parallel are crate-private traits frozen in W0.4
(`ApprovalsPort`, `ContextAssembler`, `TurnRunner`).

## 4. Wave 0: interfaces frozen first

| module path | items | spec | written by | used by |
|---|---|---|---|---|
| `daromadar_types::dispatch` | `AttemptGate` (`waiting`, `already_open`, `open`, `close`, `state`, `async wait_open -> Result<(), GateClosed>`, `async wait_closed`; two `CancellationToken`s; `Clone`, `Debug`), `GateState {Waiting, Open, Closed}`, `GateClosed` | 00 §15.2, 16 §7.1 | W0.1 | providers, runtime, mcp, daemon |
| `daromadar_types::dispatch` | `CanaryTokens: Send + Sync + 'static { fn open(&self, &ProviderId, expires_at_ms: i64) -> Result<CanaryEndpoint, CanaryUnavailable> }`, `CanaryEndpoint {url, bearer: McpToken, expected_tools, client_timeout_ms, guard}`, `CanaryGuard(pub DropGuard)`, `CanaryUnavailable`; `AuthenticatedTurn` gains `trace: TraceContext` (S29) | 16 §4.2a | W0.1 | mcp, providers, daemon |
| `daromadar_types::auth_mac` (new) | `AuthTable`, the three spec 13 §6.11 row digests, `auth_mac_input` (domain `daromadar.auth-mac.v1`) | 13 §6.11, S1 | W0.1 | runtime contract, store-pg tests, daemon |
| `daromadar_policy` (crate root re-exports; module paths as spec 07 gives them) | vocabulary (§2): `PolicyAction`, `Verdict`, `Obligation`, `ObligationKind`, `DenyReason`, `RuleRef`, `Evaluation`, `PolicyHash`, `Decision`, `DecisionError`; request (§4.1): `PolicyRequest`, `ResourceBinding`, `RunPolicyState`, `EvalInput`; grants (§11): `Grant`, `GrantScope`, `GrantConstraint`, `GrantStore`, `GrantQuery`, `GrantFilter`, `ConsumeError`, `grant_digest` (implemented, vectors GD1 and GD2); `ApprovalView` and `HandlerSummary` (new, S14); budget (§12.2–§12.4): `BudgetStore` and its types; versions (§9.1): `PolicyVersionStore`, `NewPolicyVersion`, `PolicyVersionInfo` (+ id, S15), `ActivationSource`; `StoreError`; `PolicyAuditFact` (S15); `ToolOutcomeClass` (§12.6); `ApprovalConfig`, `GrantConfig` | 07 | W0.2 | runtime, store-pg, daemon |
| `daromadar_audit` | `NewAuditEvent`, `AuditTarget`, `Scope`, `WriteClass`, `EVENT_TYPES` (all 114 strings, sorted), `AuditError` (8 variants), `AuditReceipt`, `StoredEntry`, `ChainInfo`, `PurgeReason`, `AuditLog` trait (§10); `chain::{ChainHead, SealedEntry, payload_hash, genesis_hash, entry_hash, seal, advance}` implemented with vectors A1–A5b and A10; `heads::{HeadTracker, PendingHead, Mismatch, HeadCheck, AckError}` implemented (§6.4 rules 1–3, `seed` with the latest `audit.head_mismatch`, `drain_detections`, S18) | 08 §3.4, §5, §6.4, §10 | W0.2 | runtime, store-pg, daemon |
| `daromadar_otel` (vocabulary only, no SDK) | `Telemetry`, `ActiveSpan`, `SpanSpec`, `SpanParent`, `NoopTelemetry`, `RecordingTelemetry` (feature `test-util`), `outbox::{OutboxRecord, AnalyticsTable}`, `rows::LlmTurnRow`, `semconv::daromadar` keys of the M2 spans | 08 §12, §14.3 | W0.2 | runtime, store-pg, daemon |
| `daromadar_providers` | `types` (§2: `TurnRequest`, `TurnInput`, `InputItem`, `SessionDirective`, `ToolExposure`, `TurnLimits`, `TurnAttemptRef`, `TurnReceipt`, `TurnEnd`, `ProviderError`, `ProviderErrorClass`, `LockdownReport`, `InitGateOutcome`, `StopFact`, `StopFacts`, `VendorSessionRef`, `UsageSnapshot`), `events` (§2.1: `ProviderEvent`, `ProviderEventSink`, `WarningCode`), `harness` (§3.1–§3.3: `ProviderHarness`, `ResumeContext`, `ResumeVerdict`, `ReplayReason`, `ProviderCapabilities`, `InterruptKind`, `SelfTestMode`, `TurnSignal` §4.9, the ports `ProcessSpawner`, `TurnDir`, `ProfileLocks`, `LogScrubber`, `ProcessInspector`, `EnvSecretSource` (S36)), `usage` (§9.2, implemented), `quota` (§10, implemented: parser, `ProviderState`, `ProviderStatusRow`, `StatusEvent`, `transition`, `effective_state`, `blocked_until`), `state` (`ProviderStateStore`, `ProviderProfileRow`, providers `StoreError`, `ProviderAuditFact` (S36), `MemProviderStateStore` with `apply_sync`), router types (`RouteRequest`, `RouteNeeds`, `RouteDecision`, `SkipReason`), report types (`SelfTestReport`, `InitBaseline`) | 05 | W0.3 | runtime, store-pg, daemon, cli |
| `daromadar_runtime::store` | `ControlStore` (blanket, supertrait list per O4), `TenancyStore`, `RunStore`, `TurnStore`, `TranscriptStore`, `LedgerStore`, `ApprovalStore`, `ArtifactRecordStore`, `NotificationStore`, `MaintenanceStore` (M2 subset), every record and input struct (one field per column), every enum with `as_str`/`FromStr`, `StoreError`, `StoreResult`, `Emit {audit, outbox, notifications}`, `Created`, `Page`, `PageReq`, `Cursor`; `mem::MemState` layout; `assert_control_store_contract!` skeleton and group files (feature `test-util`) | 13 §12, 12 §18 | W0.4 | store-pg, daemon |
| `daromadar_runtime::ledger` | `CallState`, `DenySource`, `RejectSource`, `CallFailKind`, `is_terminal`, `can_transition` (12×12×3, implemented), edge → spec 08 event map | 12 §5 | W0.4 | store-pg (trigger values, drift test) |
| `daromadar_runtime` (root) | `RunStatus`, `WaitRef`, `FailKind`, `AttemptState`, `PauseReason`, `AttemptOutcome`; `crash::{CrashPoint, Crashed, CrashPoints, NoCrashPoints}`; `ports::{RunLifecycle, AttemptRef, CommitObserver, CommitHint, ScratchSweeper, SweepReport, SweepError, AuditIntegrity, VaultStatus}`; `RuntimeConfig`, `RuntimeError` | 12 §3.1, §4.1, §17, §19, §20 | W0.4 | daemon |
| `daromadar_runtime` (crate-private) | `ApprovalsPort`, `ContextAssembler`, `TurnRunner` seams | plan §3.6 | W0.4 | W2.2, W3.1, W3.2, W4.1 |

Not frozen in wave 0, frozen by an early landing of their own package instead: the `daromadar_tools` public API
(W2.1 lands it first: `ToolRegistry` methods of spec 16 §7.2, `PermitMint`, `DispatchPermit`, `ParsedCall`,
`ResourceBinding`, `ToolCtx`, `ToolError`, `Outcome`, `StatusResult`, `FinishCtx`, `Finished`, `StoredResult`,
the service traits, `text::*`, the `test_util` builder) and the `daromadar_console` traits and wire DTOs (W4.4).

## 5. Work packages

Sizes are lines of Rust (and SQL where named), source / tests. "Lands first" marks an early partial landing that
other packages wait for.

### Wave 0: freeze

**W0.1 `m2-types`: types additions, xtask invariants, zaamin-core red-team rows**
- Files: `crates/daromadar-types/src/{dispatch.rs, auth_mac.rs (new), taint.rs, lib.rs}`, `README.md`,
  `testdata/auth_mac/*.hex`; `xtask/src/invariants.rs`; `crates/zaamin-core/src/**/redteam/`.
- Deliverables: T1 `AttemptGate`, `GateState`, `GateClosed` (spec 00 §15.2, no new dependency, tests poll by hand
  with `std::task::Waker::noop` and `pin!`); T2 `CanaryTokens` and its types (spec 16 §4.2a); T3 dispatch docs
  (closed `AttemptRegistry` entry answers `Ok(None)` and never reaches the store; an expired entry closes its gate
  first; `attempt_ended` also at gate close; module table; spec 00 §15.2, spec 16 §4.2–§4.3); `auth_mac` digests
  (S1); `AuthenticatedTurn.trace` (S29); T4 SEC-TNT-01 proptest over union, `BitOr`, `BitOrAssign`, `from_bits`
  and serde round trips. xtask `invariants` checks 1–4, `--milestone`, `--listed` (spec 11 §10.3). zaamin-core
  red-team tests for SEC-APR-02, SEC-EFF-04 and the zaamin part of SEC-EFF-05 (spec 14 §10).
- Tests: `attempt_gate_initial_states`, `attempt_gate_closed_wins_over_open`, `attempt_gate_clones_share_state`,
  `attempt_gate_wait_open_reports_close`, `attempt_gate_wait_closed_wakes_on_close_only`; auth digest vectors;
  `taint::tests::redteam::tnt::sec_tnt_01_*`; `sec_net_12_*` on `McpToken::generate`; invariants unit tests over
  fixture texts; `sec_apr_02_*`, `sec_eff_04_*`, `sec_eff_05_*` (zaamin part). SEC-DSP-03's existing xtask tests
  stay green.
- SEC: TNT-01, NET-12, APR-02, EFF-04, EFF-05 (zaamin part), DSP-03 (exists).
- Depends: E5. Size: types 0.6k / 0.8k; xtask 0.6k / 0.5k; zaamin-core tests 0.2k.

**W0.2 `m2-api-core`: policy, audit and otel interfaces**
- Files: `crates/daromadar-policy/src/{lib.rs, vocab.rs, request.rs, grants.rs, approval.rs, budget.rs,
  versions.rs, error.rs, facts.rs}`; `crates/daromadar-audit/src/{lib.rs, event.rs (types and EVENT_TYPES only),
  chain.rs, heads.rs, log.rs, error.rs}`, `testdata/golden/*.json`; `crates/daromadar-otel/src/{lib.rs,
  telemetry.rs, outbox.rs, rows.rs, semconv.rs}`.
- Deliverables: the policy, audit and otel rows of §4. Audit chain core (spec 08 §5.1–§5.3, §5.5) and
  `HeadTracker` (§6.4) are implemented in full because both mem and pg use them.
- Tests: `grant_digest` vectors GD1, GD2 (spec 07 §11.6); audit vectors A1–A5b, A10 with a `canon::decode`
  re-derivation; seal/advance; HeadTracker rules 1–3; `EVENT_TYPES` sorted and unique.
- Depends: W0.1. Size: 3.0k / 1.2k.

**W0.3 `m2-api-providers`: providers interfaces, usage, quota state machine, mem state store**
- Files: `crates/daromadar-providers/src/{lib.rs, types.rs, events.rs, harness.rs, usage.rs, quota.rs, state.rs,
  router_types.rs, reports.rs}`.
- Deliverables: the providers row of §4; spec 05 §9.2 usage rules 1–4 (Claude mapping); §10.2 rate-limit parser;
  §10.1, §10.3, §10.4 state machine with lazy expiry, cooldowns and sticky `uncertified`; `MemProviderStateStore`
  mirroring spec 13's `provider_profiles` CHECKs.
- Tests: every §10.3 cell, `uncertified_survives_auth_failure_and_login`; usage (Claude rows, PC-6 thinking,
  PC-7 delta, rules 3 and 4); rate limits (PC-5 cases, window mapping, overage); profile-row CHECK mirror.
- Depends: W0.1. Size: 3.0k / 2.0k.

**W0.4 `m2-api-runtime`: runtime store contract, ledger, crash seam, ports**
- Files: `crates/daromadar-runtime/Cargo.toml`, `src/{lib.rs, store/mod.rs, store/records.rs, store/inputs.rs,
  store/enums.rs, store/error.rs, store/mem/mod.rs, store/contract/mod.rs, ledger.rs, crash.rs, ports.rs,
  config.rs, error.rs, seams.rs}`.
- Deliverables: the runtime rows of §4. Ledger table in full (spec 12 §5.1, §5.2). `CrashPoint` with all 21
  variants, snake_case serde (spec 12 §17.5). `MemState` with one `BTreeMap` per table under one `std` mutex,
  never held across an await. Contract macro skeleton: one `#[tokio::test]` per case, `ctor: async fn(Arc<dyn
  ControlMacKey>) -> Arc<dyn ControlStore>`, group files for W1.3 and W1.4.
- Tests: `ledger::table_exhaustive`, `ledger::audit_event_per_edge` (against `EVENT_TYPES`), enum `as_str`/`FromStr`
  round trips, crash fake.
- Depends: W0.2, W0.3 (lands after both; starts on day one against §4). Size: 4.0k / 0.8k.

Wave 0 merge order: W0.1 → W0.2 → W0.3 → W0.4, then tag `m2-freeze`.

### Wave 1: audit, policy, mem control store

**W1.1 `m2-audit`**
- Files: `crates/daromadar-audit/src/{event.rs (variants), payloads/*.rs, mem.rs, contract.rs, checkpoint.rs,
  verify/*.rs, after_queue.rs, config.rs}`, `testdata/`, snapshots.
- Lands first: `MemAuditLog::new(clock, ids)` with sys fan-out, the transaction API that `MemControlStore` uses
  under its own lock, the failure hook, `tamper()` under `test-util`, purge (§9.1), and
  `assert_audit_log_contract!` (11 cases, §10).
- Then: the full catalog, one `AuditEvent` variant per spec 08 §4 row, payload structs with
  `deny_unknown_fields`, the §3.3 rules, the conditional validators, the §4.12 mapping test, one insta snapshot per
  variant, JSONB round-trip fixtures; checkpoint model (§7.1, §7.2: `Checkpoint`, `CheckpointSig`, digest,
  `sig_msg`, `CheckpointSigner`, `key_id`, `KeyFile`, endorsement, `CheckpointFileStore`, `MemCheckpointStore`,
  vectors A6–A9); verifier (§8.1–§8.3, §8.5: steps 1–8, 26 finding codes, text and JSON, exit mapping 0/9/12/2,
  `--trust-key` parsing, NO_CHECKPOINT rule of S20); after queue as a pure structure (S19); `AuditConfig` (§19).
- Tests: spec 08 fast list in M2 scope; verifier proptest (256 cases, bounded); non-detection of a tail rewrite.
- SEC: AUD-01, AUD-02, AUD-03, AUD-04 (`tests::redteam::aud::sec_aud_0N_*`).
- Depends: W0.2. Size: 4.2k / 3.8k plus about 115 snapshots.

**W1.2 `m2-policy`**
- Step 0: add `cedar-policy` to the crate; run `cargo deny check` and `cargo xtask dag` (R2, R3, R7) on the
  resolved tree. If a transitive crate fails, stop and report (spec 00 change first).
- Settle PZ-07-1, PZ-07-2, PZ-07-3, PZ-07-5 (and PZ-07-4 if `Forbidden` is classified at M2) in
  `xtask/probes.toml` before code depends on them.
- Lands first: `MemGrantStore`, `MemBudgetStore`, `MemPolicyVersionStore` (MAC rules of §9.5),
  `assert_grant_store_contract!`, `assert_budget_store_contract!`, the version cases.
- Then: Cedar schema with `dev_effect` under `dev-tools` (§3); entities and context (§4); `PolicyEngine` and
  `evaluate` steps 1–7 including the hard budget (§5); load and hash with a fixed compiler constant (S17); boot
  fail-closed and the sealed hold (§9.3, §9.5); `reevaluate_for_execution` over `ApprovalView` (§13.4);
  `policy.toml` compiler (§6.1–§6.4), `balanced` (§7.2), guardrails (§7.1) with snapshot files; `matches` rules
  1–7 and `grants_for_decision` for `AllowOnce` and `Deny` (others `NotOffered` at M2, O8); `summarize` over
  `HandlerSummary`, `ApprovalConfig`, `GrantConfig`, `deny_text` (S16), breaker mapping (§12.6); `reload`,
  `builtin_balanced`, `version_digest` (§9.1, §9.2, §8.2).
- Tests: spec 07 S1–S3, C1, C2, E1 (rows 1–9, 16–20), E3, E4, E6, L1, L2, V1, G1, G4–G6, A1–A4, B1–B7 without
  the soft-threshold and budget-approval parts. A shared compiled engine (`OnceLock`) keeps tests under 100 ms.
- Depends: W0.2. Size: 4.0k / 4.0k.

**W1.3 `m2-runtime-mem-a`: tenancy, runs, transcript, turns, notifications, artifacts**
- Files: `crates/daromadar-runtime/src/store/mem/{tenancy, runs, transcript, turns, notifications, artifacts,
  maintenance}.rs`, `src/store/contract/{same}.rs`, `testdata/control_mac/auth_row_*.hex`.
- Deliverables (spec 13 §12, §13 semantics; spec 12 §18): `bootstrap_workspace` (credential optional, S2),
  API tokens (auth_mac stored verbatim, at most one live `local_cli`), `touch_api_token` (S3), sessions and
  credentials; `create_run` dedupes and inherits taint; `set_run_status` CAS and replay without emit;
  `add_run_taint`, `add_trusted_origins`; transcript with gapless seq, `put_turn_input`, redaction;
  `begin_turn`, `mark_turn_running`, `set_turn_paused`, `revoke_turn_token`, `end_turn` (receipt rules (d) and
  (f), `turns_used`, `step_result`, NotStarted rules, `llm_turns` outbox row); notifications and questions;
  artifacts; `db_now_ms`, `schema_status`.
- Tests: the contract cases of these groups, including the auth-row case (a forged row, an edited MAC'd field and
  a row copied to another id never verify under the §6.11 digests with a test key) and
  `auth_rows_store_and_return_mac`.
- SEC: TNT-02 (contract), CRD-04 (F part: hashes only).
- Depends: W0.4; W1.1 early landing. Size: 3.5k / 3.5k.

**W1.4 `m2-runtime-mem-b`: ledger, approvals, cascades, policy delegation**
- Files: `crates/daromadar-runtime/src/store/mem/{ledger, approvals, cancel, abandon, policy}.rs`,
  `src/store/contract/{same}.rs`, `testdata/control_mac/approval_decision_*.hex`.
- Deliverables: `insert_call` (run fence, attempt fence before dedupe, `Duplicate` writes nothing),
  `transition_call` (table check, cancellation and attempt fences, `RecheckBasis` CAS, once-grant consumption,
  receipts, head-detection refusal for Effect markers, `change_seq`), orphan scan and repair; approvals (create,
  egress-card rules kept for M5, park, decide with MAC passthrough and `KeyUnavailable`, settle, reapprove,
  promise reconcilers); `request_cancel` sweep (spec 12 §16 step 1); `set_run_status` failed/completed cascades;
  `abandon_turn` (ledger repair, decertification through `MemProviderStateStore::apply_sync` under the same lock);
  `GrantStore`, `BudgetStore`, `PolicyVersionStore` by delegation; every `Emit` applied through `MemAuditLog`'s
  transaction API in the same lock, never on replay.
- Tests: contract cases `run_fence`, `run_fence_refuses_insert_approval_and_allow`,
  `insert_call_refused_for_ended_attempt`, `executing_refused_after_cancel`, `allowed_refused_after_cancel`,
  `admitting_cas_fenced_by_cancel`, `orphan_executing_calls_lists_qualifying_rows_only`,
  `repair_orphan_executing_listed_ids_only`, `abandon_after_stop_violation_decertifies`,
  `failed_cas_appends_no_audit_and_no_outbox`, the HeadTracker cases (`head_mismatch_survives_rollback`,
  `rolled_back_append_no_false_mismatch`, `commit_report_race`, `effect_marker_refused_on_detecting_tx`),
  `control_row_digest_vectors` for approval-decision.v1, a small model-based proptest (large one in `slow`).
- SEC: AUD-07 (`sec_aud_07_*` with the MemAuditLog failure hook).
- Depends: W0.4; W1.1 and W1.2 early landings; W1.3 lands first. Size: 3.5k / 3.5k.

Wave 1 merge order: W1.1 (early part) → W1.2 (early part) → W1.1 → W1.2 → W1.3 → W1.4.

### Wave 2: tools, dispatcher, store-pg base, provider CLI machinery

**W2.1 `m2-tools`**
- Lands first: the public API (see end of §4) and the `test_util` registry builder with scriptable handlers
  (ok, error, indeterminate, hold until released, panic).
- Deliverables: WP-T1 catalog rows `notify_user`, `artifact_read`, `dev_effect_append` (feature `dev-tools`,
  registered only with `[dev] tools = true`), schemas with the exact descriptions, `descriptors`,
  `expected_tools`, `catalog_digest`, `text::{SERVER_INSTRUCTIONS, UNTRUSTED_OPEN_PREFIX, UNTRUSTED_CLOSE_PREFIX,
  STOP_STATUS_WORDS}`, `ToolsConfig` with `[dev]` and `dev_log_path` (S27) (spec 16 §3.2, §5.1–§5.4, §10);
  WP-T2 `ToolRegistry::new -> (ToolRegistry, PermitMint)`, permit check before the handler, parse framework,
  `call_digest` and binding sub-domains (CD1, CD2), M2 `ToolCtx` (S25) (§7.2, §7.3, §7.5); WP-T3 results,
  three-pass scrubbing through `tijori_core::Scrubber`, shaper and spill, `render_wire`, every §6.6 fixed text
  (§6.1–§6.4, §6.6, §7.4); WP-T4 service traits, `MemArtifactStore`, the three handlers, `hold_ms` (S28)
  (§5.4.29–§5.4.31, §9.6–§9.8).
- Inputs from probes: PR-16-08 (schemas Claude accepts) and PC-9 (49,000-character result) before schemas and
  `max_result_chars` are final.
- Tests: spec 16 tools fast list (registry, digest, results, every golden text, shaping, spill, untrusted, scrub,
  handlers); slow proptests (`proptest_shape_never_exceeds_limits`, spill round trip, wrap cannot be closed,
  digest distinctness); `testdata/tools_list.json`, catalog digest with and without dev.
- SEC: DSP-01 (`#[cfg(doctest)] pub mod redteam`, `sec_dsp_01_permit_not_constructible`), DSP-02, APR-07,
  INJ-09 (tools half).
- Depends: W0.1, E4 (tijori-core on `main`). Size: 3.5k / 4.5k plus about 25 goldens.

**W2.2 `m2-runtime-dispatch`**
- Files: `crates/daromadar-runtime/src/{dispatch/*.rs, registry/*.rs, credentials.rs}`.
- Deliverables: spec 12 §6 steps 1–6 and 8 (step 7 through `ApprovalsPort`, filled by W3.1): gate entry and hold
  up to `mcp.init_gate_wait`, duplicate lookup before bind, call limits (slots, 8 duplicate places, 256
  remembered rejections with overflow flag), bind and digest, gate check then `insert_call`, paused, skill scope
  (no skills at M2: always in scope), audit hold, policy, deny, the two Allow CASes with `InflightCalls` entered
  before the Executing CAS, last gate check with no await before execute, permit, shaper, one terminal
  transaction, `record_tool_outcome`; gate-rule table with receipts owed; duplicate answer table and join
  protocol; tools-to-policy binding conversion (DevLog under the runtime's `dev-tools`, S26); `TurnSignal`
  publishing; spans S4, S5, S6 and S9 of spec 08 §12 under the S2 span; commit hints. §6.1 registries (`AttemptRegistry`,
  `ActiveCalls`, `InflightCalls`, RAII guards, removal rule). Credentials: per-attempt `McpToken`, TTL
  `turn_timeout + mcp.token_grace`, ephemeral scrub pattern, `RuntimeCredentials` (registry first, a closed entry
  never reaches the store, expiry closes the gate first), `AttemptRevocations` calls.
- Tests: the dispatcher list of spec 12 Tests (`stale_binding_returns_unavailable` … `commit_hint_after_each_commit`,
  at least one per step 1–9); gate tests (`closed_gate_refuses_before_parse`,
  `waiting_call_held_then_dispatched_once`, `waiting_call_times_out_unavailable_no_row`,
  `waiting_call_ends_on_close_and_on_cancel`, `gate_closed_at_each_check`,
  `gate_closed_between_marker_and_execute_is_failed_interrupted`, `gate_closed_during_bind_writes_no_row`,
  `stop_signals_before_any_store_call`, `end_of_turn_waits_for_unstarted_calls`); the duplicate matrix
  (`duplicate_answer_per_state` … `same_id_in_other_attempt_is_new_call`); credentials suite.
- SEC: EFF-03 (runtime half), LOCK-13 (dispatcher cases).
- Depends: W1.3, W1.4, W1.2, W2.1 early landing. Size: 4.0k / 5.0k.

**W2.3 `m2-store-pg-base`**
- Files: `crates/daromadar-store-pg/{Cargo.toml, migrations/0001..0009_*.sql, sql/{bootstrap.sql, grants.sql,
  snapshot.sql}, src/{lib.rs, migrate.rs, pool.rs, bootstrap.rs, grants.rs, error.rs, tx.rs, locks.rs, notify.rs,
  codec.rs, audit.rs, audit_log.rs}, testdata/schema.snapshot, tests/support/mod.rs, tests/integration/{main.rs,
  pg.rs, migrate.rs, privileges.rs, constraints.rs, triggers.rs, probes.rs, snapshot.rs}}`;
  `xtask/src/{schema_snapshot.rs, sql_lint.rs}`.
- Deliverables: manifest (sqlx, tokio time; fix S10); the nine migrations verbatim (spec 13 §6.1–§6.9; O5),
  file-name rule and no-transaction header (§3.1); bootstrap renderer with name validation and quoting
  (§4.2, spec 10 §5.1); `grants.sql` and `apply_grants`, the generic engine grant rule `apply_engine_grants`
  (§4.3, §3.4); `migrate` (pattern of `crates/zaamin-pg/src/migrate.rs`; advisory lock, refusals, CRLF checksum,
  `raw_sql` in a transaction), `check_schema`; exports for the daemon (S6): `PgPool`, `PgConfig`, `connect_pool`
  (password from its file, never in a URL, argv, log or error), `OuterMigrationLock`, `run_bootstrap`; SQLSTATE
  mapping (§12); transaction runner with 3 retries on 40001/40P01; lock helpers and the §9.1 order; NOTIFY helpers;
  base codecs. Audit writes: `audit::append_in_tx` (heads locked last, ascending chain id, database clock, `chain::seal`,
  HeadTracker check/begin, refusal of an Effect marker under detection, `PendingHead::committed` after COMMIT) and
  `PgAuditLog` (whole `AuditLog` including checkpoint methods, streaming reader for the offline verifier). Then
  `testdata/schema.snapshot` and `cargo xtask schema-snapshot [--check]` (S7). Regex-bound check in xtask (S8). Harness with a
  migrated template database (S41). Settle probes PZ-13-2 to PZ-13-6 and PZ-00-7.
- Tests: fast `schema_enum_drift` (runtime, policy, providers, audit, otel enums), `grant_constraint_json_roundtrip`,
  migrator unit tests, bootstrap golden, `check_regex_bounds_within_re_dupmax` (xtask); integration
  `migrate_is_idempotent`, `checksum_mismatch_refuses`, `database_ahead_refuses`, `concurrent_migrators_serialise`,
  `daromadar_migrates_without_engine_schemas`, `startup_check_mode_refuses_behind_schema`,
  `startup_auto_mode_migrates`, `privilege_matrix`, `constraint_catalogue`, `guard_triggers`, app role cannot run
  DDL, probes as tests (`set_null_column_list_on_composite_fk`, `fk_cascade_and_set_null_without_child_privileges`,
  `identity_insert_sequence_privilege`, `row_column_name_unquoted`, `raw_sql_multi_statement_in_tx`),
  `migrate_from_empty_matches_snapshot`, `assert_audit_log_contract!(PgAuditLog)`.
- Depends: W0.2, W0.4 (enums), W1.1 early landing (MemAuditLog for the mem-vs-pg byte check). Size: 2.2k Rust +
  1.65k SQL / 4.0k; xtask 0.4k / 0.2k.

**W2.4 `m2-providers-cli`: routing, router, CLI machinery, system module**
- Files: `crates/daromadar-providers/src/{routing.rs, router.rs, cli/mod.rs, cli/spawn.rs, cli/stream.rs,
  cli/stop.rs, cli/timers.rs, cli/reaper.rs, system.rs, fakes/*.rs}`.
- Deliverables: `routing.toml` schema with every §11 rule; pure `decide()` and `Router {route, hold, reload}`
  (§12.1, §12.2, §12.4; O5); profile root, environment allowlist, turn dir (§4.1, §4.2); binary resolution to the
  versioned file and change detection (§4.3); spawn steps 1–9 with an owning task that survives a dropped
  `execute_turn` (§4.4); framing (§4.5); one signal function that closes the gate first, ladders, stop-cause table
  (§4.6a, §4.7); timers, pause grace, interrupt latch (§4.8, §4.9); boot reaper (§4.4, decision 26);
  `system.rs` (`TokioProcessSpawner`, `FsTurnDir`, `FsProfileLocks`, `OsProcessInspector`; settle the rustix
  Probe row of spec 00 §12); fakes (`ScriptedSpawner`, `MemTurnDir`, `MemProfileLocks`, `FakeProcessInspector`,
  `PatternLogScrubber`). Timers on tokio paused time plus `SimulatedClock` (S36).
- Tests: boot reaper table, filesystem seam, interrupt ladder timings, routing validation, router table, profile
  lock sharing and hold drain, the generic `closed_gate_*` slot and lock cases, split-safe scrubbing, a held call
  does not suspend the idle timer. P-SYS-01 Linux half: a Linux-only test that runs in CI.
- Depends: W0.3. Size: 4.1k / 3.0k.

Wave 2 merge order: W2.1 (early part) → W2.3 → W2.4 → W2.1 → W2.2 (first green first merged except W2.1's API
before W2.2).

### Wave 3: approvals, turn attempt, store-pg control, Claude adapter

**W3.1 `m2-runtime-approvals`**
- Files: `crates/daromadar-runtime/src/{approvals/*.rs, questions.rs, integrity.rs, dispatch/step7.rs}`.
- Deliverables: spec 12 §7.1–§7.6: `ApprovalService::open` (kind `tool`; `budget` and `egress` later), inline wait
  over a decision bus with a 1 s store poll, `park_call_for_approval`, `decide` (owner only, approval-decision.v1
  MAC with `settled_at_ms = now`, `grants_for_decision`, bus, `approval:<id>` resolve including `RunTerminal` and
  `RunNotFound`, `mark_promise_resolved`), `deny_all_pending`, `approval_settle`, `execute_stored_intent` (step 0
  MAC and audit hold, reparse, bind, digest, `reevaluate_for_execution`, `RecheckBasis` compare-and-retry up to 3,
  once-grant consumption in the Executing transaction, `ExecOutcome` variants, `on_exec_end` on every path),
  step 7 wiring into the dispatcher. §8: `InteractionService::{ask, notify}`, `QuestionService::answer`,
  `post_owner_note`, the sealed pause (§8.3). §17.6 integrity: digest builder, sign and verify, the hold at 4c and
  at 7.5 step 0, `verify_control_rows` returning Verified for runs without skill or schedule.
- Tests: approvals suite, questions suite (`concurrent_questions_one_served`,
  `approved_question_after_turn_is_awaited`), integrity suite, `gate_closed_parks_inline_wait`,
  `closed_gate_opens_no_approval`, `cas_single_executor_race` (1,000 seeds fast, 100,000 slow).
- SEC: APR-01, APR-04, APR-09.
- Depends: W2.2, W2.1, W1.2. Size: 2.8k / 3.5k.

**W3.2 `m2-runtime-turn`**
- Files: `crates/daromadar-runtime/src/{turn/*.rs, sessions.rs, context/*.rs, transcript.rs, sink.rs, outbox_rows.rs,
  system_rules_v1.txt}`, `src/testkit/scripted_harness.rs` (`#[cfg(test)]`).
- Deliverables: spec 12 §4.1–§4.4 `run_turn` steps 0–10 in an owned task (drop guard, panic catch, stop order,
  revoke retries 250 ms doubling to 10 s, outcome derivation first match wins, lockdown audit in `end_turn`'s
  `Emit`, NotStarted on reservation refusal); the `ProviderEventSink`; §13 sessions (`ResumeContext`, replay when
  no vendor session, `prior_usage_snapshot` on Resume only, the runtime only clears `ended_cleanly`,
  `SessionUnavailable` → `RetryReplay`); §11 and §12 context without §11.6 (B0 rules text and `RulesDigest`, B2
  tool guide, B4 history with fresh 16-byte nonces, B5 receipts with the 13 line formats, the 20 % bound with
  artifact spill and `find_by_call`, STILL RUNNING list, failed turns re-owe, parent listing with `add_run_taint`
  before `begin_turn`; B1 and B3 render empty); the transcript render function for the console (S39);
  `LlmTurnRow::from_turn` and `from_auxiliary` (spec 08 §14.3); `ScriptedHarness` covering the MCP path through
  `TurnCredentials` and the dispatcher, and the InProcess path.
- Tests: attempt-task suite (`lease_loss_drops_step_future_closes_gate_and_releases_entry`,
  `harness_panic_releases_entry`, `panic_in_step_10_commits_kept_attempt_end`,
  `shutdown_before_prompt_leaves_attempt_open`, `refusal_survives_end_turn_unavailable`,
  `stop_facts_survive_restart`); stop mapping and outcome (`lockdown_violation_outranks_pending_approval`,
  `refusal_outranks_pending_approval_and_question`, `refusal_seen_fails_run_whatever_class`,
  `prompt_first_gate_failure_reconciles_usage`, `closed_before_prompt_releases_reservation`,
  `missing_init_evidence_is_no_violation`, `no_same_provider_retry_before_init_passed`,
  `error_result_before_init_retries_replay`); receipts gaps (`terminal_mcp_result_owes_until_proven`,
  `failed_turn_reowes_receipts`, `completed_turn_drains_unreported_calls`,
  `gate_rows_owe_receipts_after_completed_turn`, `late_parent_result_taints_child_before_prompt`,
  `lockdown_violation_audited_once`); sessions; context (`b0_and_mcp_instructions_agree` against
  `daromadar_tools::text::SERVER_INSTRUCTIONS`, S39); `api_and_mcp_paths_same_rows`.
- SEC: DSP-04, EFF-07 (runtime interleavings), INJ-06, INJ-09 (runtime half), INJ-11 (runtime half), LOCK-13
  (attempt cases), CRD-05 (token half; the proxy half arrives with M5 through `RunLifecycle::on_turn_end`).
- Depends: W2.2, W0.3; W3.1 for `ApprovalsPort` (works on a fake until it lands). Size: 4.5k / 6.0k.

**W3.3 `m2-store-pg-control`**
- Files: `crates/daromadar-store-pg/src/{control.rs, codec/*.rs, tenancy.rs, runs.rs, transcript.rs, turns.rs,
  ledger.rs, approvals.rs, notifications.rs, artifacts.rs, maintenance.rs, grants.rs, budget.rs, versions.rs,
  provider_state.rs}`, `tests/integration/{control.rs, concurrency.rs, redteam/{crd.rs, eff.rs}}`.
- Deliverables: `PgControlStore::new(pool, mac, heads, ids)` implementing every M2 sub-trait (O4), spec 07's three
  traits (MAC verification, `Corrupt{grant_id}` rows skipped, `record_and_activate` with the advisory lock and
  `policy.activated` in the same transaction, budget reservation under the run lock), and `ProviderStateStore`
  (state machine run in Rust on the locked row, `provider.status_changed` with outbox and NOTIFY, certification
  facts converted to audit events in the same transaction, S36). Every statement schema-qualified. `StoreError`
  to `daromadar_policy::StoreError` and providers `StoreError` mappings. `connect_fresh` for tests.
- Tests: `assert_control_store_contract!(PgControlStore::connect_fresh)` including the auth-row case, spec 07's
  grant, budget and version macros, the provider-state cases, `grant_constraint_roundtrip_matches_mem`,
  `orchestrator_applies_engine_grants_then_grants_sql`, the concurrency set
  (`chain_append_8_concurrent_gapless`, `message_seq_concurrent_gapless`, `decide_race_one_applied`,
  `park_vs_decide_race`, `pause_race_first_wins`, `reserve_race_respects_limit`, `once_grant_race_one_use`,
  `cancel_vs_executing_race`).
- SEC: CRD-04 (I: `tests/integration/redteam/crd.rs::sec_crd_04_*`), EFF-06 (store part), EFF-07 (I:
  `tests/integration/redteam/eff.rs::sec_eff_07_*`: `revoke_turn_token` durable and idempotent, `insert_call`
  refuses an ended or revoked attempt, a stalled database re-admits nothing), TNT-02 (contract on pg).
- Coverage: the store-pg ratchet floor is ≥ 80 % merged at the close (spec 11 §6.1).
- Depends: W2.3, W1.3, W1.4, W1.2, W0.3. Size: 7.5k / 3.0k.

**W3.4 `m2-providers-claude`**
- Files: `crates/daromadar-providers/src/{cli/claude.rs, login.rs, certify.rs, redteam/*.rs}`,
  `testdata/golden/claude/<name>/`, `testdata/probes/claude/PC-2/`.
- Deliverables: spec 05 §5.1–§5.3 argv, env and files (`mcp.json` byte-exact against spec 16 §4.4; never
  `--json-schema`, `--bare`, `--safe-mode`, `--betas`, `--dangerously-skip-permissions`; `--no-chrome` and
  `--effort` only from `confirmed_flags`, S36); §5.4 input; §5.5 init gate rules 1–5 with decision 72; §5.6 stream
  mapping, refusal rule and result classification; §4.11 `resume_verdict` (10 conditions); capabilities;
  §14.1, §14.4, §15.1 login status, `TERMS_QUOTE_SETS`, health; §4.10 certification: `self_test(Static)`,
  `self_test(Canary)` through `CanaryTokens`, candidate expectations, due-ness, `SelfTestReport`, `InitBaseline`,
  `canary_due`. About 11 captured and 25 synthetic golden fixtures, each with `meta.toml`, passing
  `cargo xtask fixtures check`. Applies PC-4, PC-8 and P-CL-20 results (keep "prompt first, then gate" as one
  strategy inside `claude.rs`, so a P-CL-20 change stays local).
- Tests: parser on every PC-* fixture, every ≤ 4 KiB fixture re-fed split at every byte boundary, parser never
  panics (proptest); every init violation fixture rejected; the step P provider tests (init and gate, quota and
  results, `closed_gate_*`, attempt gate, stop mapping, refusal and user lines, `claude_never_passes_json_schema`,
  lockdown report and canary tests) by the names of spec 05 Tests; argv, env and file snapshots.
- SEC: LOCK-01, LOCK-05, LOCK-06, LOCK-07, LOCK-13 (provider half), VND-01, VND-02, VND-03 (with the
  `EnvSecretSource` fake, S36), CRD-01, CRD-03 (moved here, S12), EFF-07 (provider half: gate closed before the
  first `signal_group`, with a store and a sink that never return), INJ-11 (provider half).
- Depends: W2.4, W0.1, E3 (PC-4, PC-8, P-CL-20). Size: 5.0k / 5.0k plus fixtures.

Wave 3 merge order: first green first merged; W3.1 before W3.2 if both are ready.

### Wave 4: workflow, MCP and scripted CLI, daemon core, console API

**W4.1 `m2-runtime-workflow`**
- Files: `crates/daromadar-runtime/src/{workflow/*.rs, runs.rs, recovery.rs, reconciler.rs, lifecycle.rs,
  builder.rs}`.
- Deliverables: spec 12 §9 and §9.1 `agent_run` version 1 with the full step sequence (`maybe_compact` and
  `verify_control_rows` as no-op steps so the journal shape stays final), `call!` exactly as specified,
  `on_provider_error` table, `register_workflows`; §3 and §16 `RunService` (start, `continue_conversation`, cancel,
  resume, `on_unsealed`, `on_provider_available`), the terminal transaction; §10.1 and §10.3 attempt recovery,
  startup pass (before the MCP listener and before the worker claims runs), periodic pass, orphan repair,
  engine-terminal repair, scratch sweep through its port, `drain_calls`; crash points at every §10.2 position;
  `reconcile_startup`, `reconcile_periodic`, `begin_shutdown`; the runtime builder the daemon calls (deadline
  helper instead of a zaamin-core `From` impl, S39).
- Tests: workflow suite; `call_factory_reinvocable` (two-step workflow, `String` argument, reused
  `Arc<Runtime>`, first step `Retryable` once, `assert_send` on `AgentRun::body`'s future); crash replay on
  `MemJournal` for the M2 rows; fast crash rows C21 (in-process), C23
  (`cancel_between_allowed_and_marker_fails_interrupted`), C25 (`orphan_repair_only_listed_ids`), C29
  (`insert_after_end_turn_refused`); termination and reconciler suite
  (`orphan_of_ended_attempt_repaired_in_live_run`).
- SEC: EFF-01, EFF-05 (runtime part), EFF-06 (runtime part: both commit orders, crash between `request_cancel`
  and `RunAdmin::cancel`, paged orphan scan with limit 1), TNT-03.
- Depends: W3.1, W3.2. Size: 4.0k / 5.0k.

**W4.2 `m2-mcp-scripted`: MCP server and the scripted Claude CLI**
- Files: `crates/daromadar-mcp/src/**`, `tests/integration/main.rs`, synthetic fixtures;
  `crates/daromadar-providers/src/scripted/*.rs` (feature `scripted-cli`);
  `crates/daromadar-cli/src/bin/daromadar-scripted-cli.rs` and its `[[bin]]` and feature lines.
- MCP deliverables (spec 16): WP-M1 `McpConfig` with boot validation (§10, §2.1), `McpHttpServer::start` binding
  from a `system` module (§2.4); WP-M2 perimeter checks 1–11 and the response guard (§2.3, §8.1), S13 span and
  counters with mcp-owned constants (§11, S29); WP-M3 `AuthCache`, `McpCanaryTokens`, `McpAttemptWatch` (§4.2,
  §4.2a, §4.3); WP-M4 legacy and modern eras with the legacy header check before rmcp, `RmcpServer` on rmcp
  =3.12.0 with two services, the dispatch in its own task (§2.4, §2.5, §3); WP-M5 `DaromadarBackend` (§5.3,
  §7.4), result encoding by principal (§6.1, decision 62), canary self-test error passed in as data (S30),
  in-flight registry and cancellation, deadline without dropping the task (S31) (§8.1–§8.3); WP-M6 replay harness
  over `testdata/probes/claude-2.1.332` and `rmcp-3.12.0` with `tower::ServiceExt::oneshot`, synthetic fixtures,
  `it_loopback_server_conformance`.
- Scripted CLI deliverables (spec 11 §3.4, decision 55 F1–F5): answers `--version` and `auth status --json`;
  accepts the spec 05 argv; prints nothing until the first stream-json user line; `server/discover` and
  `tools/list` before and after that line; templated PC-1 init (S36); echo, assistant, user and result lines;
  `tools/call` with `_meta["claudecode/toolUseId"]`; SIGINT → `error_during_execution`/`aborted_tools`, exit 0;
  SIGTERM → exit 143, optionally re-sending the call with the same tool-use id and a new JSON-RPC id; never
  `notifications/cancelled`; call before init, init held back, dropped connection re-sent, orphan outliving the
  daemon (C17); scenario by `[[scenario:<name>]]`, turn behaviour from the input; `McpTransport` trait with the
  reqwest implementation in the bin (S36). Scenario catalogue named in spec 11 §3.4 (S36).
- Tests: spec 16 mcp fast list (perimeter, eras, calls and modes, cancellation, tokens and auth, config), the
  `replay_claude_2_1_332_*` set, `replay_placeholder_token_authenticates`, the Claude id tests
  (`claude_tool_use_id_becomes_vendor_call_id` … `duplicate_has_own_inflight_entry_and_cancel_signal`), the step P
  tests (`waiting_gate_serves_discover_and_list`, `closed_gate_is_401_while_store_row_is_unrevoked`,
  `closed_gate_is_401_while_store_is_down`, `attempt_ended_at_gate_close_then_again_after_commit_is_idempotent`,
  `token_valid_while_attempt_starting`), canary tests (`canary_bearer_lists_and_never_dispatches`,
  `canary_bearer_dead_after_guard_drop_and_expiry`, `canary_hash_never_in_auth_cache_or_store_lookup`,
  `canary_second_open_ends_first`, `canary_open_before_listener_is_err`); slow `fuzz_perimeter_random_bodies_no_panic`;
  scripted CLI against the loopback server.
- SEC: DSP-05, NET-01, NET-02, NET-03, NET-04, NET-11, EFF-03 (mcp half), LOCK-13 (mcp half).
- Depends: W0.1 (mcp); W3.4 (scripted argv). May start in any earlier free slot. Size: mcp 3.5k / 4.8k; scripted
  1.6k / 0.4k.

**W4.3 `m2-daemon-core`**
- Files: `crates/daromadar-daemon/src/{config.rs, dev_guard.rs, serve.rs, signals.rs, migrate.rs, offline/*.rs,
  auth.rs, health.rs, exit.rs, crash.rs, control_mac.rs, system/*.rs, redteam/crd.rs}`,
  `tests/integration/{main.rs, init.rs, migrate.rs, auth.rs, audit_verify.rs}`.
- Deliverables: config loader for the M2 tables with `deny_unknown_fields` and value-free errors (spec 10 §9.2,
  spec 09 §11), the init template restricted to what it parses; dev build guard as a pure function (spec 00 §3.4);
  `serve` steps 1–15 with M2 reductions and `--check` (spec 09 §10, spec 10 §7.3), signals and shutdown order;
  `migrate` per spec 10 §5.4 (pass runs zaamin and daromadar only at M2, S38); `offline::init` with the M2 steps
  (dirs, templates, bootstrap, migration pass, `auth-mac.key`, `bootstrap_workspace`, `local-api.token` and its
  row, the Claude terms step of O6, the dev control-MAC key of O3), `db_migrate`, `audit_verify` returning
  `Vec<VerifyReport>` (S38), `daemon_running`; K_auth module and the AuthStore logic that never yields a `Caller`
  from a failing row (spec 09 §3.1, §3.7, INV-22); startup checks subset (S38); `system` (`OsEntropy`, setrlimit,
  permission checks, file lock with PZ-09-11, rotating log writer); one `ExitCode` enum (spec 09 §9.2);
  `AbortingCrashPoints` (dev-tools); `SealedControlMacKey` and `DevControlMacKey` (O3).
- Tests: spec 10 init engine and `migrate::plan`/`run_pass` lists, bootstrap golden, dev guard table (with and
  without dev-tools × `[dev]` × `DAROMADAR_CRASHPOINT`), serve state machine (spec 09 test 48), config tests;
  integration: `init` re-run changes nothing, privilege and no-op and concurrent-migrate cases
  (`DAROMADAR_IT_PG_ADMIN_URL`), `token_auth_against_pg`, a SQL-forged `api_tokens` row gets 401,
  `audit_verify_cli_offline` at the library level.
- SEC: CRD-02 (serve half, O7).
- Depends: W3.3 (tenancy), W2.3, W1.1, W1.2. Size: 5.0k / 4.0k.

**W4.4 `m2-console-api`**
- Files: `crates/daromadar-console/src/{lib.rs, router.rs, auth.rs, guard.rs, services.rs, wire/*.rs, error.rs,
  test_util.rs}`.
- Deliverables: spec 09 §3, §6, §7 M2 subset: router, `ConsoleConfig` (non-loopback refused), host guard and
  security headers (INV-15), bearer auth over `AuthStore`, 415 on non-JSON, §7.1 error mapping, service traits
  (`AuthStore`, `RunService`, `ApprovalService`, `LifecycleService`), wire DTOs, endpoints `GET /health`,
  `GET /meta` (with `dev_build`, S38), `POST` and `GET /runs`, `GET /runs/{id}`, `/transcript`, `/tool-calls`,
  `/usage`, `POST /runs/{id}/cancel` (O5), `GET /approvals`, `GET /approvals/{id}`,
  `POST /approvals/{id}/decision`; settle PZ-09-1.
- Tests: `tower` oneshot tests per endpoint and error; Fast95 at the close.
- Depends: W0.1. May start in any earlier free slot. Size: 1.8k / 2.0k.

Wave 4 merge order: W4.4 → W4.2 → W4.3 → W4.1 (first green first merged).

### Wave 5: wiring, CLI, acceptance, crash matrix

**W5.1 `m2-daemon-wiring`**
- Files: `crates/daromadar-daemon/src/{wiring.rs, ports/*.rs, services/*.rs, artifacts.rs}`.
- Deliverables: the only `ToolRegistry::new` call (`#[allow(clippy::disallowed_methods)]`, `// COMPOSITION ROOT:`,
  R12); one pool for every pg adapter; `PgControlStore`, `PgAuditLog` and zaamin-pg sharing it; policy engine;
  Claude harness on the `system` implementations with `PgProviderStateStore`; runtime builder; MCP start after
  `reconcile_startup` with a late-bound `AttemptRevocations` (`OnceLock`); canary wrapper that registers the bearer
  with the scrubber; console router; ports (`ScratchSweeper` over the turn-dir layout, `RunLifecycle` no-op,
  `CommitObserver`, `LogScrubber` over `Scrubber::stream`, `AuditIntegrity` over a `HeadTracker` seeded at start,
  `VaultStatus` sealed); `ArtifactStore` adapter over `ArtifactRecordStore` and `<data>/artifacts/` (S40); console
  service implementations; boot order reconciler → boot reaper → MCP → due canary → router; shutdown order.
- Tests: `startup_reconciliation_before_mcp_listener`, no revocation lost between build and start, shutdown order
  with recording fakes, `canary_bearer_registered_with_scrubber`, a smoke run of scenario A1 (§7.1).
- Depends: W4.1, W4.2, W4.3, W4.4, W3.3, W3.4, W2.1. Size: 2.5k / 1.8k.

**W5.2 `m2-cli`**
- Files: `crates/daromadar-cli/src/{main.rs, lib.rs, cli.rs, commands/*.rs, client.rs, token.rs, render.rs,
  system/tls.rs}`, `Cargo.toml` features (`dev-tools`, S26; default `age`), `README.md`, user docs.
- Deliverables: spec 09 §1, §9.1–§9.3 M2 subset: ring provider installed first, clap tree with the global flags,
  `init`, `db migrate [--status]`, `serve [--check] [--log-level]`, `ask`, `approve` (exactly one decision flag;
  `--run` and `--always` refused at M2, O8), `runs list`, `runs show`, `runs cancel` (O5), `audit verify`;
  `HttpApiClient` (reqwest `rustls-no-provider`, PZ-00-7), token-file checks, exit mapping, `--json`, terminal
  sanitiser, time parsing. `runs show` lists pending approvals with their ids (no `approvals` command at M2).
- Tests: spec 09 tests 39, 40, 40b, 41, 42, 43, 46e, 47, 52, 53.
- Depends: W4.4, W4.3. Size: 2.9k / 2.4k.

**W5.3 `m2-acceptance`**
- Files: `crates/daromadar-cli/tests/support/mod.rs`, `tests/integration/{main.rs, m2_acceptance.rs,
  redteam.rs, redteam/{apr.rs, net.rs, lock.rs}}`, developer docs for the acceptance tier.
- Deliverables: harness (spec 11 §5.4: `TestDb`, layout writer with `[providers.claude] binary` pointing at
  `CARGO_BIN_EXE_daromadar-scripted-cli`, `DaemonProcess` with SIGTERM, SIGINT and SIGKILL through a rustix
  dev-dependency (S42), `effects.log` reader, row assertions through store-pg's `test-util` helper (S43), tamper
  helper for F); scenarios A1, A2, A3, B1, B2, C, D, E, F; `init` re-run through the binary; a `live` submodule
  with A1, B1 and D for the real `claude`.
- SEC: APR-03, APR-11, NET-05 (macOS `lsof` and Linux `/proc/net/tcp`), LOCK-12 (`redteam::lock::live::sec_lock_12_*`,
  run at the live close).
- Depends: W5.1, W5.2, W4.2. Size: 3.0k tests.

**W5.4 `m2-crash-matrix`**
- Files: `crates/daromadar-cli/tests/integration/{crash_matrix.rs, redteam/eff.rs}`.
- Deliverables: spec 12 §10.2 rows with a real `daromadar serve`, `DAROMADAR_CRASHPOINT` per row, restart, PG
  rows and `effects.log` asserted: C1–C12, C17, C18 (policy-tightening variant; the grant-revoke variant if the
  store test helper can revoke), C20, C21 (no restart), C22 (Completed and QuotaExhausted), C24, C28 (O7).
- SEC: EFF-02 (real kill variants of SEC-EFF-01: failed reporting turn, committed but lost response, handler
  still running at turn end).
- Depends: W5.1, W5.3 harness, W2.1 `hold_ms`. Size: 2.0k tests.

Wave 5 merge order: W5.2 → W5.1 → W5.3 → W5.4.

### Package sizes by wave

| wave | packages | source / tests (k lines) |
|---|---|---|
| 0 | W0.1–W0.4 | 11 / 5.5 |
| 1 | W1.1–W1.4 | 15 / 15 |
| 2 | W2.1–W2.4 | 15.5 / 17 (incl. 1.65k SQL) |
| 3 | W3.1–W3.4 | 20 / 17.5 |
| 4 | W4.1–W4.4 | 16 / 16 |
| 5 | W5.1–W5.4 | 5.5 / 9 |
| total | 24 | about 83 / 80 |

With O4 (b) instead of (a), add about 4k source and 3k tests across W1.3, W1.4 and W3.3.

## 6. Waves, slots and merge order

| wave | slot 1 | slot 2 | slot 3 | slot 4 | wave ends when |
|---|---|---|---|---|---|
| 0 | W0.1 types | W0.2 api-core | W0.3 api-providers | W0.4 api-runtime | tag `m2-freeze` |
| 1 | W1.1 audit | W1.2 policy | W1.3 mem-a | W1.4 mem-b | mem contract green on MemControlStore |
| 2 | W2.1 tools | W2.2 dispatch | W2.3 store-pg base | W2.4 providers-cli | dispatcher suite green |
| 3 | W3.1 approvals | W3.2 turn | W3.3 store-pg control | W3.4 providers-claude | pg contract green on PG 18 |
| 4 | W4.1 workflow | W4.2 mcp + scripted | W4.3 daemon core | W4.4 console API | runtime and daemon core landed |
| 5 | W5.1 wiring | W5.2 cli | W5.3 acceptance | W5.4 crash matrix | scenarios and matrix green |
| 6 | close (§7.5–§7.9) | | | | M2 merged |

Slots roll: W0.1 and W4.4 are short, so their slots take the next ready package early (W1.1 after W0.1).
W4.4 and the MCP part of W4.2 depend on wave 0 only, so they can start as fillers whenever a slot frees in
wave 1 or 2; the scripted CLI part of W4.2 waits for W3.4.

Merge order into `m2-slice`:
W0.1, W0.2, W0.3, W0.4, [m2-freeze], W1.1-early, W1.2-early, W1.1, W1.2, W1.3, W1.4, W2.1-early, W2.3, W2.4,
W2.1, W2.2, W3.1, W3.4, W3.3, W3.2, W4.4, W4.2, W4.3, W4.1, W5.2, W5.1, W5.3, W5.4. Inside a wave, first green
first merged is fine where no arrow in §5 says otherwise. `m2-slice` is rebased on `origin/main` whenever M3 work
lands on `main`, and at the latest before W6.

## 7. Integration, acceptance and close

### 7.1 Smoke and preview (after W5.1 lands)

`daromadar init` on a fresh database, `serve` with the scripted CLI, scenario A1 by hand. This is the first point
where the whole chain runs. From here the owner can try a dev build of `m2-slice` with the real `claude` locally
(it costs quota; ask first, G4). It is not a release.

### 7.2 Acceptance (W5.3)

Scenarios A1, A2, A3, B1, B2, C, D, E, F with `daromadar-scripted-cli`, exactly as the spec 11 §3.4 tables say,
assertions on audit events only by spec 08 `event_type` strings; `init` re-run changes nothing. Red-team I rows
APR-03, APR-11, NET-05.

### 7.3 Crash matrix (W5.4)

The M2 integration rows of §5 W5.4 plus the fast rows C21 (in-process), C23, C25 and C29 from W4.1. C13, C14 and
C16 move to `m4-vault-wiring`, C19 to `m4-policy`, C15 to `m4-runtime`, C26 and C27 to `m6-router` (O7).

### 7.4 Red-team and invariants

All 51 M2 rows (§10.2) have their tests; `cargo xtask invariants --milestone M2` and `--listed` green.

### 7.5 Gates

1. `cargo xtask verify --full` with PostgreSQL 18 locally and `DAROMADAR_IT_REQUIRED=1` (doctests, slow tier, MSRV
   1.94 check, planted violation, merged coverage, `invariants --listed`, `schema-snapshot --check`,
   `fixtures check`, probes check); PostgreSQL 16 through CI on the draft PR (O10).
2. `RELEASE_CHECK_ENABLED = true` in `xtask/src/verify/release.rs` with `serve --check` working on xtask's
   scratch layout (which gains a 0600 `auth-mac.key`, S38); `cargo xtask verify --release` green: no
   `TEST_FEATURES` member in the default closure of `daromadar-cli`, `tijori-cli`, `daromadar-daemon`; separate
   release builds; the `[dev]` differential.
3. Coverage: `active = true` in `xtask/src/crates.rs` for audit, policy, tools, mcp, providers, runtime, console
   (Fast95), store-pg, daemon, cli (ratchet; store-pg ≥ 80 %); floors written to `xtask/coverage-ratchet.toml`.
4. `cargo xtask test-budget`: per test ≤ 100 ms; the total per O9.

### 7.6 Review and consult

- `/code-review` at a normal level on the whole M2 diff, area by area (each package was already reviewed).
- Consult codex and agy on the milestone diff (G2, spec 11 §7.3 item 4), one question file per area (runtime,
  store-pg, providers, mcp and tools, policy and audit, daemon and cli). Fix, re-run the loop.

### 7.7 Probes before the close

PC-4, PC-8, PC-9 and PR-16-08, and P-CL-20 (the fifth approved turn), are settled: confirmed, changed or refuted
with the owning spec updated first, the result and the scrubbed fixture committed. Latest points: PR-16-08 and
PC-9 before W2.1 lands (schemas, result limit), PC-4, PC-8 and P-CL-20 before W3.4 starts (recipe, `mcp.json`
timeout, gate strategy). PC-2's fixture committed; P-SYS-01's Linux half settled in CI. Probe registry and
fixtures current for any CLI version seen during M2 (§7.3 item 5).

### 7.8 Live close (owner gate G4, about 12 Claude turns)

1. Ask the owner for the quota and confirm the canary model (O6; recommended `claude-sonnet-5-5`, since Fable 5.1
   refused the canary prompt 2 of 2 times, spec 05 decision 75).
2. The owner logs the daromadar profile in with a per-command `CLAUDE_CONFIG_DIR=<data>/providers/claude claude`
   (never an exported variable).
3. `daromadar init --accept-terms claude`; `serve` runs the canary once (1 turn) and stores the certified pair, so
   restarts do not repeat it.
4. `DAROMADAR_IT_LIVE_PROVIDERS=claude cargo nextest run -p daromadar-cli --all-features --profile integration
   --test integration --ignore-default-filter -E 'test(/(^|::)live::/)' --no-tests=fail`: A1, B1, D (about 2 to 3
   turns each) and SEC-LOCK-12 (1 to 2). A1 is also the first measurement of a PENDING_APPROVAL result without
   `structuredContent` for Claude (spec 16 decision 62).
5. A failure caused by vendor behaviour: record it, update the spec and fixtures, ask before re-running.

### 7.9 Close checklist and pull request

`M2` (and `P`, and any closed M3a) appended to `closed` in `xtask/redteam.toml`; user docs drop the "planned"
label for the M2 commands; `spec/m2-types` merged; `m2-slice` rebased on `origin/main`, `verify --full` and
`verify --release` green; the draft PR renamed `M2: end-to-end slice` and marked ready; self-review with
`gh pr diff`; CI's six checks green; `gh pr merge m2-slice --squash`; watch the release run (`gh run watch`); remove
the M2 worktrees and local branches (`git branch -D`).

## 8. Risks

| risk | effect | mitigation |
|---|---|---|
| Size (about 160k lines) against "usable soon" | weeks of work with 4 slots | O4 (a) saves about 7k; defer SSE and `--watch` (O8); park M3a nuqta and silsila (O2); per-package reviews keep the close short |
| Critical path through the runtime | everything waits on W0.4 → W1.3/W1.4 → W2.2 → W3.2 → W4.1 → W5.1 | runtime packages get slot priority; split mem store in two; crate-private seams let W3.1, W3.2 and W4.1 overlap |
| Frozen interfaces churn | rework across 3–5 packages | wave 0 freeze with the §3.5 protocol; tools and console freeze by early landing |
| Fast-tier total (5 s; 4.8 s before M2) | `verify` fails locally once M2 adds about 1,500 tests | O9: measure after wave 2, decide with numbers; bounded proptests; shared compiled Cedar engine; paused tokio time everywhere |
| Integration tier time | about 170 contract cases × 2 PostgreSQL versions, each creating a database; scenarios start `serve` twice | migrated template database (S41); persisted certification so restarts skip the canary; keep each test under the 60 s slow-timeout |
| `cedar-policy` tree never resolved here | a banned crate, licence or build edge stops policy | W1.2 step 0 runs deny and dag before any code; spec 00 change first if it fails |
| tijori-core not merged in time | tools, runtime credentials and daemon scrubber cannot compile | E4 before wave 2; W2.1 is not started before it |
| Pending probes change the design | P-CL-20 may move the gate before the prompt; PR-16-08 may reject a schema keyword; PC-9 may lower the result limit | run them first (O1); keep the gate strategy inside `claude.rs` |
| Canary model, live close | no certified `claude`, M2 cannot close | O6 decides the model before W6 |
| Mem and pg audit chains differ | byte-identical chain check fails | one `chain::seal` in W0.2 used by both; mem-vs-pg check in W2.3 |
| Concurrency hot spots (gate, `ActiveCalls`, inline wait, end-of-turn wait, lease loss) | rare lost wakeups or double execution | deterministic harnesses on paused time and `SimulatedClock`; `cas_single_executor_race` 1,000 seeds fast and 100,000 slow; pg race tests in W3.3 |
| HeadTracker on rollback and retry paths | false holds or lost detections | `PendingHead` dropped on every rollback path; the four HeadTracker contract cases on mem and pg |
| Deadlocks from lock order | stuck transactions | the §9.1 order in one helper; `abandon_turn` and multi-run paths reviewed against it |
| Linux-only code untested on the Intel Mac | `/proc` parsing and listener checks break on Linux | draft PR from wave 1 runs Linux CI on every push |
| PostgreSQL 16 not installed locally | 16-only failures surface late | draft PR CI (O10) |
| Local branches only | disk loss loses work | push `m2-slice` after every landing |
| Machine load | 4 parallel builds on 8 cores make test-budget totals unmeasurable | run verify when the load is below 4; land between builds |
| Huge final diff | review and consult quality | per-package review; consult by area |
| Schema drift between guard triggers and Rust state machines | silent divergence | `schema_enum_drift`; `call_transition_ok` values checked against `can_transition` |
| sqlx 0.9 and rmcp 3.12 behaviour | array binds, jsonb round trips; rmcp legacy and disconnect quirks | probes as tests in W2.3; rmcp workarounds behind the `McpServer` seam (spec 16 §2.5) |

## 9. Spec conflicts and resolutions

Reader references: R1 types and store-pg, R2 runtime, R3 providers, R4 mcp and tools, R5 policy and audit, R6
daemon, cli and acceptance (with each reader's conflict numbers).

### 9.1 Owner decisions (ask one at a time, in this order)

| id | question | options (recommended first) | why it is the owner's | readers |
|---|---|---|---|---|
| O3 | Control-MAC key at M2 | (a) dev builds only: `DevControlMacKey` over `<data>/dev/control-mac.key` (0600, created by `init` in a dev-tools build); release builds wire a sealed key, "exactly as when sealed" as spec 11 §3.4 says. Every M2 scenario runs on a dev build anyway, because `dev_effect_append` is the only approvable tool and is dev-only. (b) an interim file key for release builds too (spec 14 INV-21 edit, rows re-MAC'd at `m4-vault-wiring`). (c) bring the vault into M2. | touches INV-21; blocks A, B, C, D, APR-03, APR-11 | R1 C3, R2, R5, R6 1 and 15 |
| O4 | ControlStore scope | (a) the blanket `ControlStore` grows by milestone: M2 = Tenancy, Run, Turn, Transcript, Ledger, Approval, ArtifactRecord, Notification, Maintenance (`db_now_ms`, `schema_status`) plus `GrantStore`, `BudgetStore`, `PolicyVersionStore`; `ScheduleStore` joins at `m4-vault-wiring`, `SkillStore` at `m4-runtime`, `VolumeTrustStore` at `m5-sandbox`, a second maintenance trait (gc, consistency report, redact matches, control rows, remac rows) at M4; contract cases move with them. No stub code; each later milestone adds trait, mem, pg and cases in one branch (W5). (b) the full `ControlStore` at M2 (about 7k more lines). | changes the scope of an exit test (G3) | R1 C2, R2 |
| O6 | Claude enrollment at M2 | (a) `init` shows spec 05 §15.1's quote set and records the acknowledgement (`--accept-terms claude` when non-interactive); `serve` reads `claude auth status --json` at boot and runs the canary when due; certification, terms and baseline persist in `provider_profiles`; the owner logs in with a per-command `CLAUDE_CONFIG_DIR`; canary model `models.default = "claude-sonnet-5-5"` (spec 05 open question 1). (b) wait for `m6-router`'s `providers login`, `terms`, `self-test` (then no scripted or live run can route to `claude` at M2). | vendor terms acknowledgement; quota | R3 C3, C4; R6 10 |
| O1 | Start rule and the five approved turns | (a) run PC-4, PC-8, PC-9, PR-16-08 and P-CL-20 now, as decided on 2026-12-02 and as spec 11 §3.4's entry says; (b) start waves 0 and 1 now (nothing in them depends on these results) and run the turns before W2.1 lands at the latest, recorded as an exception to the entry criterion. | reverses an owner decision; quota | R3 risk 1 |
| O2 | Build slots and M3a | (a) merge `m3-tijori-core` first (M2 needs its `Scrubber`), park `m3-nuqta-core` and `m3-silsila-core` without builds until M2 closes; (b) keep M3a building beside M2 (spec 11 §2's schedule), leaving M2 one or two slots, about twice as long. | schedule priority between milestones | R4, R6 |
| O5 | Scope the specs force on M2 (one confirmation) | Yes: all nine migrations (grants.sql names every table; FKs reach `policy_versions`, `skills`, `artifacts`; PZ-13-6 moves to M2); `BudgetStore`, `PolicyVersionStore` and reservations without budget approvals or soft thresholds; the `policy.toml` compiler with `balanced` and guardrails (no strict, overrides, raw `.cedar`, lint), so `init`'s policy loads; provider tables, `ProviderStateStore` and the router's `decide`; the otel vocabulary without the exporter; the artifacts table and adapter; `runs cancel` and `POST /api/v1/runs/{id}/cancel` (crash rows C20, C21, C24). | product scope at M2 | R1 C1; R2 budgets, router, otel, artifacts; R3 C3; R4; R5; R6 13, 19 |
| O7 | Exit-test placement changes (G3) | Yes: crash rows C13, C14, C16 to `m4-vault-wiring`, C19 to `m4-policy`, spec 12's `crash_matrix` list aligned; SEC-CRD-02's `doctor` half to `m7-ops`; the auth-row exit item reads "the store returns `auth_mac` and the joined role verbatim; the daemon's AuthStore never yields a `Caller` from a failing row" (tested in W1.3, W3.3 and W4.3); with O4 (a), later sub-trait cases move with them. | changes exit tests | R2, R6 6, 13, 14; R1 C4 |
| O8 | CLI and API scope | `ask --watch` and SSE deferred to `m7-console` (yes); `approve --run` and `--always` refused at M2 with API 422 `decision_not_offered` and CLI exit 2 naming M4 (yes); `init --rotate-token` deferred (needs a combined revoke-and-create store method). | product scope | R6 11, 12; R1 C15; R5 |
| O9 | Fast-tier total budget | Measure after wave 2. If over 5 s: (a) record a new total sized to the test count, judged at load ≤ 4; (b) per-crate totals; (c) keep 5 s and move tests to `slow`, which would push contract cases out of the fast tier and work against Fast95. | changes a gate | fast-tier measurement of 2026-12-01; R2, R5 risks |
| O10 | PostgreSQL 16 locally | rely on CI's PostgreSQL 16 job through the draft PR; install `postgresql@16` (source build on Intel) only if CI finds a 16-only failure. | software on the owner's machine | spec 11 §3.4 exit |
| O11 | Process | draft PR from `m2-slice` after wave 1 (public repository: the draft is visible); packages land by rebase and fast-forward after a normal `/code-review` each; spec decisions go to `main` through `spec/m2-decisions` before code; one M2 PR at the close. | repository practice | plan §3 |

### 9.2 Spec fixes to record (no new owner choice; listed in `spec/m2-decisions` for the owner to see)

| id | conflict | proposed fix | specs |
|---|---|---|---|
| S1 | auth_mac verification location; digests have no home (R1 C4, R6 6) | store returns verbatim, daemon verifies; digests in new `daromadar_types::auth_mac` | 00 §15, 13 §6.11, 11 §3.4 (with O7) |
| S2 | `bootstrap_workspace` always writes a console credential (R1 C5, R6 7) | credential optional; `m7-console` adds it idempotently | 13 §12, §13 |
| S3 | no `touch_api_token` (R6 8) | add it to `TenancyStore` | 13 §12 |
| S4 | `ControlStoreError::Audit` does not exist (R1 C6) | ChainNotFound → NotFound{audit_chain}; PayloadNotCanonical, PayloadTooLarge → Constraint{audit_payload}; Storage → Unavailable or Backend; IntegrityHold → StaleState{audit_chain} | 08 §6.3, 13 §12 |
| S5 | `AttemptEnd.usage` typed `daromadar_providers::Usage` (R1 C7) | `daromadar_types::usage::Usage` | 13 §12 |
| S6 | daemon may not name sqlx but needs pool, locks, bootstrap, engine grants (R1 C9, C14; R6) | store-pg exports `PgPool`, `PgConfig`, `connect_pool`, `OuterMigrationLock`, `run_bootstrap`, `apply_engine_grants` (a LISTEN `EventListener` later, with SSE); spec 10 §5.4 takes `&daromadar_store_pg::PgPool`; store-pg's `SchemaStatus` renamed `SchemaVersion` | 13 §3.3, 10 §5.4 |
| S7 | `schema-snapshot` has no mechanism (R1 C10) | catalog query `sql/snapshot.sql`; xtask runs the store-pg test; write mode by new variable `DAROMADAR_SCHEMA_SNAPSHOT_WRITE=1` | 11 §3.1, §5.3; 13 Tests |
| S8 | regex-bound check home (R1 C11) | xtask fast test over `crates/*/migrations/*.sql` | 13 Tests, 11 §3.4 |
| S9 | which feature exposes contract macros (R1 C12) | macros, `tamper`, `RecordingTelemetry` under `test-util`; mem impls always compiled (like `MemJournal`); `PgAuditLog` and `PgControlStore` both exist | 00 §3.4, 13 §12 |
| S10 | dependency rows (R1 C13; R3 C7; R4) | row 29 adds tokio (time); row 27 adds tokio rt (and io-std, signal for scripted); `futures-core` → `futures`; Router uses `RwLock<Arc<_>>` (no arc-swap row change); row 25 adds tokio and uuid; row 28 adds tokio | 00 §2, §12; 05 §1, §12.1 |
| S11 | `local_cli` rotation vs unique index (R1 C15) | deferred with `--rotate-token` (O8) | 11 §3.4 |
| S12 | SEC locations (R1 C16; R2; R3 C15; R4) | CRD-04 tier "F, I"; EFF-07's I test in store-pg `tests/integration/redteam/eff.rs`; CRD-03 in daromadar-providers; NET-12 in daromadar-types | 14 §10 |
| S13 | `CancelSignal` fields (R1 C17; R4) | spec follows the code (private fields, methods) | 00 §15.2 |
| S14 | `ApprovalRecord` in policy signatures is a crate cycle (R2, R5); two `ApprovalSummary` types | policy-owned `ApprovalView`; `summarize` takes `HandlerSummary` | 07 §11.4, §13.2, §13.4 |
| S15 | missing fields (R5) | `PolicyVersionInfo.policy_version_id`; `PolicyActivated` gains id, `toml_digest`, `previous_version_id`; `ControlMacInvalid` gains `status` | 07 §9, §15 |
| S16 | `deny_text` needs a snapshot that `PolicyUnavailable` lacks (R5) | `Option<&PolicySnapshot>`; guardrails by the `guard-` prefix | 07 §13.6 |
| S17 | undefined compiler version in the policy hash (R5) | fixed constant `daromadar-policy-compiler/1`, bumped by hand | 07 §8.4 |
| S18 | HeadTracker seeding and detection channel (R5) | `seed(head, latest_head_mismatch)`, `drain_detections()`; MemAuditLog transaction API named | 08 §6.2, §6.4 |
| S19 | after-queue owner (R5) | pure structure in daromadar-audit, driven by the daemon | 08 §3.2, §6.3 |
| S20 | `audit verify` exits 12 with no checkpoints (R5, R6 2) | no keys and no checkpoints anywhere → NO_CHECKPOINT warning, exit 0; ClickHouse source reported disabled when not configured | 08 §8.3, 09 §9.2, §9.3.7 |
| S21 | vector A11 is an otel function (R5) | move to daromadar-otel | 08 Tests |
| S22 | probe consumers (R5) | PZ-07-1, PZ-07-5 (PZ-07-4 if used), PZ-13-6 gain M2 | probes.toml |
| S23 | dev-build notice has no surface (R6 4) | `meta.dev_build: true` and a start-up warning; doctor check id at M7 | 09 §7.2, 10 §8.1 |
| S24 | no vault-state port (R2) | `VaultStatus` port in runtime; daemon wires "sealed" until M4 | 12 §4.2, §17 |
| S25 | ToolCtx and ToolServices name sandbox, memory, egress, vault types (R2, R4) | M2 versions without them; fields and tools re-exports added at M4 and M5 | 16 §7.3, §9; 12 §6; 00 row 25 |
| S26 | dev-tools in runtime and cli (R4; R6 18) | runtime gets `dev-tools` (DevLog arm), forwarded by the daemon; cli gets `dev-tools = ["daromadar-daemon/dev-tools"]` | 00 §3.4 |
| S27 | `[dev] crashpoint` rejected by spec 16's table; no dev log path (R4) | spec 16 §10 lists `crashpoint`; `ToolsConfig.dev_log_path` set from `Dirs` | 16 §10, §5.4.31 |
| S28 | `dev_effect_append` has no `hold_ms` (R2, R4, R6 3) | optional integer 0..=120000, default 0, dev-only; position relative to the append as spec 12 C20, C21, C28 assume (spec 12 states it) | 16 §5.4.31, 11 §3.4, 12 §10.2 |
| S29 | span constants and S13 parent (R4) | mcp keeps its own S13 keys, a daemon test compares them with `daromadar_otel::semconv`; `AuthenticatedTurn.trace` | 08 §12, 16 §4.2, §11, 00 §15.2 |
| S30 | canary self-test error text in mcp (R4) | the daemon passes the rendered text as data | 16 §4.2a, §6.6 |
| S31 | `timeout(max_call)` would drop an executing Effect (R4) | signal ServerDeadline, wait for the dispatcher's answer up to 60 s more, never drop the task | 16 §7.4, §8.2 |
| S32 | undefined types in specs 05, 07, 16 (R3 C13; R4; R5) | defined by their packages; collected into `spec/m2-types` before the close | 05, 07, 16 |
| S33 | catalog goldens assume 30 tools (R4) | goldens regenerated per milestone; changelog line in spec 16 §5.3 per added tool | 16 Tests, §5.3; 05 Tests |
| S34 | fixture format fields (R4) | spec 16 §13 documents `seq`, `request_seq`, `auth`, `status` and the Host-port normalisation | 16 §13 |
| S35 | `mcp.shutdown_grace` bound not checked (R4) | boot check `< daemon.shutdown_grace` | 16 §10 |
| S36 | providers gaps (R3 C2, C5, C6, C8–C14, C16, C18) | canon domains `daromadar.provider.{argv,config,system-prompt,terms}.v1`; cost micros rounded half to even, resume deltas on micros; audit-strings test moves to runtime; `ProviderAuditFact` list on `apply` and `save_profile`, converted by store-pg; `CONFIRMED_FLAGS` table copied into `init_baseline` by the canary; tokio paused time plus `SimulatedClock`; `EnvSecretSource` port (setup-token refused at config load until M4; `VaultHandle` at M6); `McpTransport` trait for the scripted CLI; templated PC-1 init and `auth status`; scenario catalogue in spec 11 §3.4; PC-2 fixture committed | 05, 11 §3.4 |
| S37 | logged-out init wording (R2; R3 C1) | spec 11 §3.4 and decision 60 follow spec 05 decision 72 and spec 14 decision 63 (owner decision of 2026-12-03) | 11 §3.4 |
| S38 | daemon gaps (R6 5, 9, 16, 17, 19, 20, 21) | pass runs zaamin and daromadar only at M2; xtask scratch layout gains a 0600 `auth-mac.key`; startup checks: platform, dirs.perms, config, db.reachable, db.version, db.encoding, db.schema.*, auth.rows, claude self-test; `audit_verify` returns a `Vec`; init's `policy.toml` = `balanced`, compiling to the built-in hash; per-test databases use the configured-URL path, bootstrap tested once with the admin URL; `closed` gets `P` when P closes | 10 §5.2, §6, §8; 09 §1; 11 §7.4, §10.3 |
| S39 | runtime nits (R2) | `DispatchRequest` quote gains `progress`; `ToolCtx` gains `exec_after_turn`; §7.5 says `reparse`; deadline helper instead of a zaamin `From`; lease-loss `StepCtx::cancel` is the drop guard, not an owner cancel; B0 golden reads `daromadar_tools::text`; transcript render function named; spec 16 §4.4 keeps `stream.jsonl` and `stderr.log` until retention as spec 12 §10.3 says | 12, 16 §4.4 |
| S40 | `ArtifactStore` implementer (R4) | the daemon (spec 00's port list edited) | 00 §2 |
| S41 | integration time (R1 risk) | store-pg harness clones a migrated template database | 11 §5.4 |
| S42 | signals from tests (R6 risk) | rustix as a dev-dependency of daromadar-cli | 00 row 32 |
| S43 | cli tests cannot name sqlx (R6) | store-pg `test-util` row-inspection and tamper helper | 00 §3.3, 13 Tests |

## 10. Traceability

### 10.1 Spec 11 §3.4 Exit list → package

| exit item | package(s) |
|---|---|
| fast: dispatcher step tests, brief §6.1 steps 1–9 | W2.2 (step 7 cases in W3.1) |
| fast: ledger state machine table tests | W0.4 |
| fast: `assert_control_store_contract!` on the mem impl | W1.3, W1.4 (macro skeleton W0.4) |
| fast: `assert_audit_log_contract!` on the mem impl | W1.1 |
| fast: control-store contract auth-row case | W0.1 digests, W1.3 case; "no Caller" in W4.3 (O7) |
| fast: `call_factory_reinvocable` | W4.1 |
| fast: `check_regex_bounds_within_re_dupmax` | W2.3 (xtask, S8) |
| fast: Claude parser on every PC-* fixture | W3.4 |
| fast: init gate rejects each canary or violation fixture | W3.4 |
| fast, step P: `AttemptGate` states | W0.1 |
| fast, step P: a call before init is held, served, or `unavailable` without a row | W2.2; mcp half W4.2 |
| fast, step P: model output before init is a violation; error result, missing init, lost server, logged-out init are not (decision 72) | W3.4 (S37) |
| fast, step P: a gate closed before or during startup sends no prompt and is no violation | W3.4; runtime half W3.2 |
| fast, step P: gate closed before every stop signal, no write in front | W3.4; runtime half W3.2 |
| fast, step P: dispatcher gate checks before insert, at each admitting CAS, before the handler | W2.2 |
| fast, step P: Claude duplicate matrix | W2.2; mcp half W4.2 |
| fast, step P: run fence of the store | W1.4 (pg in W3.3) |
| fast, step P: every row a closed gate ends owes a receipt | W3.2 |
| fast, step P: attempt task outlives a dropped step; sticky stop facts | W3.2 |
| fast, step P: stop mapping | W3.4, W3.2 |
| fast, step P: repair of `executing` rows of ended attempts | W1.4 (store), W4.1 (reconciler) |
| fast, step P: refusal markers and injected user lines | W3.4, W3.2 |
| fast, step P: Claude never gets `--json-schema` | W3.4 |
| fast, step P gaps: receipts until delivery proven, receipts of failed turns, drain of unreported calls | W3.2 |
| fast, step P gaps: one question per turn, questions after the turn | W3.1 |
| fast, step P gaps: taint of rendered parent records | W3.2 |
| fast, step P gaps: the lockdown report | W3.4 (report), W3.2 (audited once) |
| fast, step P gaps: canary port and certification expectation | W0.1 (types), W4.2 (`McpCanaryTokens`), W3.4 (certification), W5.1 (scrub wrapper) |
| fast, step P gaps: request-scoped API call ids | W2.2 (the API loop itself is M6) |
| fast: MCP replays PM-1 through oneshot; 401 bad token; 403 foreign Origin | W4.2 |
| fast: `init` step engine and `migrate::plan` tests | W4.3 |
| fast: dev build guard table | W4.3 |
| integration: both contract macros on store-pg, PostgreSQL 16 and 18 | W2.3 (`PgAuditLog`), W3.3 (`PgControlStore`); 16 via CI |
| integration: `schema-snapshot --check` | W2.3 |
| integration: `init` re-run changes nothing | W4.3 (library), W5.3 (binary) |
| integration: scenarios A1, A2, A3, B1, B2, C, D, E, F with the scripted CLI | W5.3 (scripted CLI W4.2) |
| integration: crash matrix rows M2 builds, C22, C24, C28 included | W5.4; fast rows C21, C23, C25, C29 in W4.1 |
| integration: pg control-store contract repeats the auth-row case | W3.3 |
| red-team: every M2 row green; `invariants --milestone M2` green | §10.2; invariants in W0.1; run in W6 |
| release: `cargo xtask verify --release` green | W4.3 (`serve --check`), W6 (flag flip) |
| live: A1, B1, D with the real `claude`; SEC-LOCK-12 for `claude` | W5.3 (tests), W6 (run, owner gate) |
| deliverable: `testdata/schema.snapshot`, `cargo xtask schema-snapshot` | W2.3 |
| deliverable: `xtask invariants`, `schema-snapshot`, `verify --release` | W0.1, W2.3, W6 |
| deliverable: minimal `init`, `AbortingCrashPoints`, dev build guard, `migrate` | W4.3 |
| deliverable: console `/api/v1` subset with local-API token auth | W4.4, W5.1 |

### 10.2 SEC rows placed at M2 (spec 11 §10.2) → package

| row | tier | package | test location |
|---|---|---|---|
| DSP-01 | F | W2.1 | tools `#[cfg(doctest)] pub mod redteam`, `sec_dsp_01_permit_not_constructible` |
| DSP-02 | F | W2.1 | tools `tests::redteam::dsp` |
| DSP-03 | F | W0.1 (exists) | `xtask/src/dag/rules/tests/redteam/` |
| DSP-04 | F | W3.2 | runtime, ScriptedHarness InProcess |
| DSP-05 | F | W4.2 | mcp |
| APR-01 | F | W3.1 | runtime |
| APR-02 | F | W0.1 | zaamin-core redteam |
| APR-03 | I | W5.3 | cli `tests/integration/redteam/apr.rs` |
| APR-04 | F | W3.1 | runtime |
| APR-07 | F | W2.1 | tools |
| APR-09 | F | W3.1 | runtime |
| APR-11 | I | W5.3 | cli `tests/integration/redteam/apr.rs` |
| EFF-01 | F | W4.1 | runtime crash injection on `MemJournal` |
| EFF-02 | I | W5.4 | cli `tests/integration/redteam/eff.rs` |
| EFF-03 | F | W2.2 + W4.2 | runtime and mcp |
| EFF-04 | F | W0.1 | zaamin-core redteam |
| EFF-05 | F | W4.1 + W0.1 | runtime (C20 logic), zaamin-core part; C20 integration in W5.4 |
| EFF-06 | F | W4.1 + W3.3 | runtime (C23–C25), store-pg `cancel_vs_executing_race` |
| EFF-07 | F, I | W3.4 + W3.2 (F), W3.3 (I) | providers, runtime; store-pg `tests/integration/redteam/eff.rs` |
| NET-01 | F | W4.2 | mcp |
| NET-02 | F | W4.2 | mcp |
| NET-03 | F | W4.2 | mcp |
| NET-04 | F | W4.2 | mcp |
| NET-05 | I | W5.3 | cli `tests/integration/redteam/net.rs` |
| NET-11 | F | W4.2 | mcp |
| NET-12 | F | W0.1 | types `dispatch` (S12) |
| AUD-01 | F | W1.1 | audit |
| AUD-02 | F | W1.1 | audit |
| AUD-03 | F | W1.1 | audit |
| AUD-04 | F | W1.1 | audit |
| AUD-07 | F | W1.4 | runtime, MemAuditLog failure hook |
| LOCK-01 | F | W3.4 | providers |
| LOCK-05 | F | W3.4 | providers (env builder from W2.4) |
| LOCK-06 | F | W3.4 | providers |
| LOCK-07 | F | W3.4 | providers (router from W2.4) |
| LOCK-12 | L | W5.3, run in W6 | cli `tests/integration/redteam/lock.rs`, `live` |
| LOCK-13 | F | W3.4 + W2.2 + W3.2 + W4.2 | providers, runtime, mcp |
| VND-01 | F | W3.4 | providers |
| VND-02 | F | W3.4 | providers |
| VND-03 | F | W3.4 | providers, `EnvSecretSource` fake (S36) |
| CRD-01 | F | W3.4 | providers |
| CRD-02 | F | W4.3 | daemon `redteam::crd` (serve half; doctor half at M7, O7) |
| CRD-03 | F | W3.4 | providers (S12) |
| CRD-04 | F, I | W1.3 (F), W3.3 (I) | runtime mem contract; store-pg `tests/integration/redteam/crd.rs` |
| CRD-05 | F | W3.2 | runtime (token half; proxy half at M5) |
| TNT-01 | F | W0.1 | types `taint::tests::redteam::tnt` |
| TNT-02 | F | W1.3 (pg in W3.3) | runtime contract |
| TNT-03 | F | W4.1 | runtime |
| INJ-06 | F | W3.2 | runtime |
| INJ-09 | F | W2.1 + W3.2 | tools and runtime |
| INJ-11 | F | W3.4 + W3.2 | providers and runtime |

51 rows, matching `xtask/redteam.toml`.
