# Critique of the M2 plan (PLAN.md)

Checked 2026-12-04 against spec 11 §3.4 and §10.2, `xtask/redteam.toml`, spec 12 §10.2 and §17.5, and the Tests
sections of specs 00, 05, 12, 13 and 16. Specs 05, 11, 14 and 16 were read at `specs/step-p-results` HEAD
(857749f); the others on `main` (5b59edf). Nothing else was changed.

## Verdict

The coverage is good. Every spec 11 §3.4 Deliverable and Exit item maps to a package. All 51 M2 rows of §10.2 are
placed, and they match `redteam.toml`. The crash rows that are left out are left out on purpose and listed under O7.
Four things must be fixed before the plan can drive agents:

1. **Stale inputs.** Three spec commits landed after the plan's snapshot (400cfbc). They answer O1 and change W2.1,
   W2.4, W3.4 and §7.7.
2. **Too large.** 15 of the 24 packages are over about 6,000 lines.
3. **Entry blocker.** 11 pending Z-group probes with consumer `M2` stop M2 from starting. `probes list` reports
   this, and nothing in the plan clears it.
4. **Order.** About 10 dependency and freeze gaps (§D below).

## A. Stale against the specs at step-p-results HEAD (a782415, 3150d2d, 857749f)

- **O1 is already decided.** Spec 11 decision 62, spec 05 decision 82 and spec 16 decision 68 (owner, 2026-12-04)
  say M2 starts now. PC-4, PC-8, PC-9 and PR-16-08 now have consumer `M2:close`. Remove O1, and rewrite E3, §7.7 and
  the "Depends: E3" line of W3.4.
- **P-CL-20 is `confirmed`.** The gate stays after the prompt (decision 80). W3.4's "keep prompt-first as one
  strategy so a P-CL-20 change stays local" is no longer needed.
- **P-SYS-01 is `changed`, and its Linux half is done.** The test `p_sys_01_records_the_linux_formats` is in
  `xtask/src/probes/run/flow_tests.rs`. W2.4's "P-SYS-01 Linux half: a Linux-only test" is redundant. Instead,
  `OsProcessInspector` must follow decision 81:
  - on Linux it reads the three `/proc` entries and spawns nothing;
  - `exe` of a script wrapper is its interpreter;
  - `start_time` is field 22, counted after the last `)`.
- **E2 is mostly done.** The dirty xtask files are committed (a782415). The branch is now 19 commits ahead and
  1 behind `origin/main`, so it needs a rebase before its PR.
- **W2.1 must build the cautious side now, not wait for PR-16-08 and PC-9:**
  - published schemas carry no `propertyNames` and no `format`;
  - `artifact_read.artifact_id` drops its `format: uuid`, and the handler still checks it;
  - `propertyNames` uses the §5.4.18 fallback;
  - `max_result_chars` stays at 45 000, and nothing uses the 50 000 cap;
  - the goldens (`tools_list.json`, `catalog_digest`) reflect this.
  
  Add a close-time follow-up for the case where PR-16-08 passes: regenerate the goldens, add a changelog line to
  spec 16 §5.3, and update the B0 twin.
- **§7.8 must say the live SEC-LOCK-12 run keeps every canary of its row** (PC-4 is pending; spec 11 §3.4 Exit,
  live row).
- **New timing bound (spec 05 §4.8, decision 82):** while PC-8 is pending, "every Claude call that M2 serves …
  answers within the 60 s default, an inline approval of at most 20 s … included". This conflicts with:
  - S28's `hold_ms` range of 0..=120000;
  - C21 and SEC-EFF-05, which need `hold_ms` > `runtime.reconcile_interval` (default 60 s).
  
  Fix: the scenarios that hold a call set a short `reconcile_interval` (for example 2 s), so that hold < 60 s. Or
  state that `hold_ms` above 60 s is used only with the scripted CLI. Also state where `approval.inline_wait` is
  bounded to 20 s for Claude.

## B. Missing

**Probes and entry**
- **Formal entry blocker.** By spec 11 §3.2, a milestone cannot start while a probe with that consumer is
  `pending`, and `probes list` prints a "blocked: M2 cannot start" line. These 11 probes are pending with consumer
  `M2`: PZ-00-7, PZ-07-2, PZ-07-3, PZ-09-1, PZ-09-11, PZ-13-2, PZ-13-3, PZ-13-4, PZ-13-5, PZ-14-2, PZ-16-1. The plan
  settles them inside packages, which is not allowed, and E5 adds more plain `M2` consumers (PZ-07-1, PZ-07-5,
  PZ-13-6). E5 should do one of two things:
  - settle the cheap ones before wave 0 (docs.rs and `cargo tree` checks; the PostgreSQL 16 ones through a CI job);
  - re-point each consumer to its package branch (`m2-policy`, `m2-store-pg-base`, …) or to `M2:close`, with the
    reason recorded.
- **Probes with no owning package:**
  - PZ-14-2 (where managed settings live; used by the init gate): belongs in W3.4;
  - PZ-16-1 (no chrono, feature names at the pinned version): belongs in W4.2, for rmcp.

**Named tests in the spec Tests sections that no package holds**
- spec 12 integration `live::real_cli_paused_turn` (Claude at M2; spec 11 §5.3 lists it under the live variable).
  Add it to W5.3 and to the §7.8 turn budget.
- spec 16 integration `it_token_lookup_pg`. It runs `TurnCredentials` over the PostgreSQL `TurnStore` and covers
  C17's 401 after a restart. store-pg may depend on runtime, so it fits W3.3, which then needs W2.2.
- spec 13 integration `control_mac_tamper_pg`. Its grant and approved-approval parts are M2 code.
- spec 13 probe-as-test `generated_tsvector_column`. W2.3 settles PZ-13-6 and O5 applies 0008_memory, but the
  test is not in the list.
- spec 12 dispatcher tests outside the plan's range "`stale_binding_…` … `commit_hint_…`":
  - `cancel_closes_allowed_read_and_discards_result`
  - `cancel_during_inline_wait_fenced` (needs W3.1)
  - `ordinary_allow_with_once_discharge_is_internal_error`
  - `sealed_hold_mid_attempt_pauses_vault_sealed`
- spec 12 gate tests not named:
  - `gate_starts_waiting_only_with_tool_inventory`, `turn_finished_gate_values` (W3.2)
  - `gate_closed_after_execute_began_runs_to_end`, `gate_moves_retried_while_store_down_answer_not_delayed`,
    `insert_after_cancel_before_gate_close_refused` (W2.2)
- other spec 12 tests not named:
  - `cancel_before_prompt_not_counted_in_turns_used` (attempt task)
  - `lockdown_violation_after_question_sets_also_asked` (outcome)
  - `grant_revoked_between_settle_and_exec_across_restart_not_executed` (fast C18; needs W3.1 and W4.1)
- spec 16 `outcome_class_per_status`. It lives in daromadar-runtime and belongs in W2.2.
- spec 16 token tests in `daromadar-types::dispatch`. The existing tests have other names (`token_format_and_hash`,
  `token_never_prints`). The missing names are:
  - `token_format_prefix_and_length`, `token_debug_redacted`
  - `token_not_serialisable` (a compile_fail doctest)
  - `distinct_tokens_per_generate`, `generate_uses_injected_entropy_32_bytes`
  
  Add them to W0.1.
- spec 05 "Audit strings". S36 moves it to runtime, but no runtime package lists it. Use W0.4 (against
  `EVENT_TYPES`) or W3.2.
- spec 05 Terms cases (acceptance writes the three profile columns and `provider.terms_acknowledged`; a quote-set
  bump makes the router skip). They are needed if O6 (a) brings `init --accept-terms` into M2: W3.4 and W4.3.
- spec 05 slow tier: 10,000-event fixture replays and router fuzz against a naive reference. Put them in W3.4 and
  W2.4.
- spec 13 `insert_call_request_scoped_ids_are_distinct`. This contract case is the real M2 part of the "request-scoped
  API call ids" exit gap (W1.4).

**Lists the plan leaves to guesswork**
- **The M2 subset of spec 13's ~150 contract cases.** O4 decides it, but W1.3, W1.4 and W3.3 need the explicit list
  (in or deferred per case). The same holds for spec 12's workflow suite (it mixes M2 tests with compaction, budget,
  breaker, unseal and failover tests) and for the fast replay rows.
- **The fast replay rows.** Spec 12 Tests lists C1–C16, C18, C19 and C22–C29. With O7, M2's set is C1–C12 (C9b
  included), C18, C20, C21, C22, C23, C24, C25, C28 and C29. Each should be named with its in-process test, for
  example `finished_attempt_not_rerun` (C22) and `undelivered_cancel_delivered_by_reconciler` (C24).
- **C9b (`ApprovalAfterResolve`, one of spec 11's four seam points)** is not named in W5.4's "C1–C12". Name it.
- **The store-pg `test-util` row-inspection and tamper helper (S43)** has no owning package, yet W5.3 (scenario F,
  row asserts) and W5.4 (C18 grant revoke) depend on it. Give it to W3.3.
- **Scripted-CLI scenarios for the crash matrix.** W4.2's catalogue is "the one named in spec 11 §3.4", which covers
  only the acceptance scenarios. W5.4 needs scenarios for C1–C12, C17, C18, C20–C22, C24 and C28, and cannot add
  them, because the module belongs to W4.2. Either list them in W4.2 or give W5.4 the right to add scenarios.
- **A question-producing handler in tools `test_util`.** `ask_user` is not in the M2 catalogue, but these tests need
  such a handler: W3.1's question suite, SEC-EFF-07 (j), `end_of_turn_waits_for_unstarted_calls`,
  `ask_user_commits_executing_and_is_never_aborted` and `record_question_error_repeated_until_definite`. W2.1's
  builder lists only ok, error, indeterminate, hold and panic.
- **Live harness.** §7.8 omits `DAROMADAR_IT_DATA_DIR` (spec 11 §5.3: the logged-in profile lives there; INV-07
  forbids copying it). Every acceptance scenario starts on a fresh database, so certification is lost and each
  live scenario may run the canary again. That is 3–4 extra turns against the ~12-turn budget. Plan one shared
  database for the live run, or budget the canaries.

## C. Wrongly assigned

- **Tests in W2.2 that need code from later packages:**
  - from the attempt task (W3.2): `stop_signals_before_any_store_call` (run cancel and lease loss),
    `end_of_turn_waits_for_unstarted_calls` (step 10, plus questions from W3.1);
  - from the credentials list: `no_attempt_starts_during_shutdown_drain`,
    `shutdown_sweep_between_begin_turn_and_execute_turn`, `call_pauses_attempt_before_spawned_event`,
    `client_init_before_spawned_event_authenticates`, `max_concurrent_turns_limits_live_attempts`,
    `run_ended_called_on_cancel_and_finish` (W3.2 or W4.1);
  - `no_exec_claim_or_auxiliary_call_during_shutdown_drain` (W3.1 and W4.1);
  - `startup_reconciler_abandons_open_attempts_before_listener` (W4.1 or W5.1).
- **`completed_turn_drains_unreported_calls` and `lockdown_violation_audited_once`** are in spec 12's workflow list
  (`agent_run` on MemJournal) but sit in W3.2, which has no workflow. Move them to W4.1, or split them.
- **`cancel_between_allowed_and_marker_fails_interrupted` (C23)** is a dispatcher-list test. It is fine in W4.1 only
  if the C23 hook exists in W2.2's code (see §D).
- **"request-scoped API call ids → W2.2"**: the dispatcher does not mint API ids. The M2 part is the store case
  (W1.4); the API loop is M6.
- **SEC-CRD-05 (proxy half deferred to M5), SEC-CRD-03 (moved from runtime to providers) and SEC-NET-12 (moved from
  mcp to types)** all differ from spec 14's row. S12 covers CRD-03 and NET-12 but not CRD-05's partial pass. Add
  CRD-05 to S12 or O7 (G3).

## D. Order and freeze gaps

- **E7 waits for E4.** E7 creates `m2-slice` only after `m3-tijori-core` is merged, which blocks wave 0. But §2's
  table says E4 blocks only W2.1, W2.2 and W5.1. Drop E4 from E7, and rebase `m2-slice` on `main` once E4 merges,
  before W2.1 starts.
- **The checkpoint types are not frozen.** Spec 08 §10's `AuditLog` trait has `put_checkpoint`,
  `set_checkpoint_signature` and `checkpoints`, which take `Checkpoint` and `CheckpointSig`. Contract case 7 tests
  them. W0.2 freezes the trait without these types, and W1.1 defines them only in its late part. Move both struct
  shapes into W0.2, so that W1.1's early part and W2.3's `PgAuditLog` compile.
- **`Router` is neither frozen nor a dependency.** Spec 12 §4.2 step 3 calls `Router::route` inside `run_turn`
  (W3.2), and W4.1 uses it too. W0.3 freezes only the router's types, and neither package depends on W2.4. Freeze a
  `Router` API (or a runtime-side port) in W0.3, or add W2.4 as a dependency of W3.2 and W4.1.
- **W4.3 is missing dependencies.** Its init terms step and `serve` startup check ("claude self-test") need W3.4
  (`TERMS_QUOTE_SETS`, login status). The `routing.toml` template that init writes must parse with W2.4's schema.
- **R6 and the scrubber.** By spec 00 R6, `daromadar-runtime` may not depend on `tijori-core`; it reaches the
  scrubber through re-exports in `daromadar-tools`. W2.1's early API list (end of §4) must include those
  re-exports. E4's "runtime needs tijori-core" should read "tools".
- **Crash-point call sites.** W4.1 has "crash points at every §10.2 position", but most `CrashPoints::hit` calls
  sit in code that other packages own (§3.6 module ownership):
  - W2.2: `DispatchAfterMarker`, `DispatchAfterEffect`, `DispatchBeforeMarker`, and `TurnAfterToolDone` if it sits
    at the terminal commit;
  - W3.1: `InInlineWait`, `AfterDecisionCommit`, `AfterAnswerCommit`, `AfterExecStepMarker`, `ExecAfterMarker`,
    `ExecAfterEffect`, `AfterExecDoneBeforeStepCommit`;
  - W3.2: `BeforeBeginAttempt`, `AfterBeginAttempt`, `AfterPauseCommit`, `AfterEndTurnCommit`;
  - W4.1: `ApprovalAfterResolve`, `AfterCancelCommit`.
- **`it_token_lookup_pg`** (§B) in W3.3 needs W2.2's `RuntimeCredentials`.
- **Wave 0 runs in series, not in parallel.** W0.2 and W0.3 need W0.1, and W0.4's `Emit` and `abandon_turn` types
  need W0.2 and W0.3 compiled. So wave 0 takes three package lengths. Start W4.4 and the MCP part of W4.2 in the
  idle wave-0 slots, not only in waves 1 and 2.

## E. Too large for one session (more than about 6,000 lines, by the plan's own sizes)

| package | plan size | suggested split |
|---|---|---|
| W1.1 audit | 4.2k / 3.8k + ~115 snapshots | (a) catalog: variants, payloads, snapshots, §4.12; (b) mem log, contract, verifier, after queue, checkpoint model. Drop `KeyFile`, `CheckpointFileStore` and endorsement: spec 11 says checkpoints are deferred, and AUD-03 needs only a model, a mem store and a test signer |
| W1.2 policy | 4.0k / 4.0k | (a) mem stores (early), Cedar schema, evaluate, load and hash, sealed hold, re-evaluate; (b) `policy.toml` compiler, `balanced`, guardrails, `grants_for_decision`, `summarize`, `deny_text` |
| W1.3 mem-a | 3.5k / 3.5k | (a) tenancy, runs, transcript; (b) turns, notifications, artifacts, maintenance |
| W1.4 mem-b | 3.5k / 3.5k | (a) ledger, orphans, HeadTracker cases; (b) approvals, cancel and failure cascades, `abandon_turn`, policy delegation |
| W2.1 tools | 3.5k / 4.5k + 25 goldens | (a) API, registry, permits, digest, parse (early landing); (b) results, shaping, scrub, goldens, handlers |
| W2.2 dispatch | 4.0k / 5.0k | (a) registries, credentials, gate hold, call limits; (b) pipeline steps and the duplicate matrix |
| W2.3 store-pg base | 2.2k + 1.65k SQL / 4.0k + xtask 0.6k | (a) migrations, migrator, bootstrap and grants, snapshot, privilege, constraint and trigger tests; (b) pool, transactions, locks, codecs, audit append, `PgAuditLog` and its contract |
| W2.4 providers-cli | 4.1k / 3.0k | (a) `routing.toml` and the router (pure); (b) spawn, stream, stop, timers, reaper, `system`, fakes |
| W3.1 approvals | 2.8k / 3.5k | borderline: keep as one, or move §8 questions and §17.6 integrity out |
| W3.2 turn | 4.5k / 6.0k | (a) attempt task, stop and outcome, sink, ScriptedHarness; (b) context B0/B2/B4/B5 and receipts, sessions, transcript render, `LlmTurnRow` |
| W3.3 store-pg control | 7.5k / 3.0k | (a) tenancy, runs, transcript, turns, notifications, artifacts; (b) ledger, approvals, grants, budget, versions, provider state, concurrency, redteam, S43 helper |
| W3.4 providers-claude | 5.0k / 5.0k + fixtures | (a) argv, env and files, parser, init gate, fixtures; (b) stop mapping, refusal, resume verdict, login and terms, certification and canary |
| W4.1 workflow | 4.0k / 5.0k | (a) `agent_run`, `call!`, RunService; (b) recovery, reconciler, lifecycle, builder, crash replay |
| W4.2 mcp + scripted | 5.1k / 5.2k | (a) mcp perimeter, auth, config, canary; (b) mcp eras, backend, replay; (c) scripted CLI |
| W4.3 daemon core | 5.0k / 4.0k | (a) config, dev guard, offline init, migrate, K_auth and AuthStore, control-MAC keys; (b) serve state machine, signals, `system`, health, exit codes |

That gives about 33 packages. Per §3.2 the critical path still runs through the runtime, which now has about
9 packages.

## F. Other

- **Spec 11 §3.4 says "Checkpoints are deferred (no vault until M4)", but SEC-AUD-03 (M2) needs a checkpoint.** The
  plan builds the full checkpoint machinery without naming this conflict. Record it, and keep only what AUD-03 needs
  (see the W1.1 row above).
- **Where the dev-build notice goes (S23).** Spec 11 §3.4 says `/api/v1/health` shows the notice, and acceptance
  step A1-1 checks it. The plan puts it only in `GET /meta`. Put it in `/health` too, or record the change.
- **INV-22.** W4.3 should state and test that a `local_cli` bearer is compared with `<data>/local-api.token`, not only
  that a failing `auth_mac` yields no `Caller`.
- **Memory dev edges.** Spec 12's fast tier and spec 16's handler tests name `daromadar_memory::MemoryService::
  in_memory_for_tests`, but memory is a skeleton at M2. State that runtime and tools add no memory dev edge at M2,
  and that B3 renders empty.
- **`daromadar-otel`** stays `M4` and inactive in `xtask/src/crates.rs`, although W0.2 adds code to it. Fine, but
  say so, so that §7.5 item 3 does not miss it by accident.
- **§1 facts to refresh:** `step-p-results` is now clean and 19 commits ahead; P-CL-20 and P-SYS-01 are no longer
  pending; the fixture directories for PC-1, 3, 5, 6, 7, 10, 11, 12, 14 and P-CL-10, 19 and the mcp replay
  directories exist, and PC-2's does not.

## Checks that passed

- **Spec 11 §3.4 Deliverables:** every crate row, minimal `init`, `dev_effect_append`, the seam,
  `AbortingCrashPoints`, both scripted drivers and the xtask items map to a package. The changes in scope (auth-MAC
  check location, all nine migrations, presets and budgets) are raised as S1, O5 and O7.
- **Spec 11 §3.4 Exit:** every fast, integration, red-team, release and live item appears in §10.1 with a package.
- **§10.2 red-team placement:** 51 rows, the same set as `redteam.toml`. Tier and crate agree with spec 14, apart
  from the moves already noted (S12, CRD-05).
- **Crash matrix:** the rows left out (C13, C14, C16, C19 to M4; C15, C26, C27 already later) are raised under O7.
  The spec 11 and spec 12 disagreement over C26's tier is noted there.
- **Acceptance policy:** spec 07 §6.2 `[[rules]]` is inside W1.2's compiler scope, so `actions = ["dev_effect"],
  effect = "ask"` is expressible without overrides.
- **`notify_user` is IdempotentWrite**, so C5 can run in the integration tier.
