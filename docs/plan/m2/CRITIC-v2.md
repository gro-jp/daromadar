# Critique of the M2 plan, version 2 (PLAN-v2.md)

Checked 2026-12-04 against spec 11 §3.4 and §10.2 (M2 row), `xtask/redteam.toml` (51 M2 rows), spec 12 §10.2,
§17.5 and §18, and the Tests sections of specs 05, 12, 13 and 16. Specs and registry were read in
`/Volumes/data/wt/step-p-results` at HEAD a157c9b. That tree is now clean and 21 commits ahead of `origin/main`.
This file lists only what is still missing, misordered or too large. Covered items are not repeated.

## 1. Misordered: tests that sit before the code they need

1. **The mem store packages of wave 2 depend on each other.** P09, P10 and P11 run in parallel. The contract
   cases run through `dyn ControlStore`, and the same cases run on pg, so their setup cannot write `MemState`
   directly. The cross-group cases:
   - P11's ledger cases need `create_run` (P09) and `begin_turn`, `end_turn` and `revoke_turn_token` (P10).
     `insert_call_refused_for_ended_attempt` also needs `abandon_turn` (P13).
   - P10's `token_lookup_live_states` and `turns_used_counts_turn_after_abandoned_attempt` need `abandon_turn`
     (P13). `change_seq_per_run` and `revoke_turn_token_without_token` need `insert_call` (P11).
   - The transcript and receipt cases of P09 and P10 need ledger rows (P11), and some also need `abandon_turn`
     (P13): `owed_receipts_until_delivered`, `end_turn_clears_only_delivered`,
     `failed_turn_reowes_reported_receipts` and `end_turn_receipts_by_end_kind`.

   The pg side has the same problem: P29's turn and transcript cases need P35's ledger and abandon methods.
   **Fix:** move every cross-group case to P13 (mem) and P35 (pg), or run P09 → P10 → P11 in series.
   Refs: Appendix A, §6 P09 to P11, P29, §7.1 wave 2.

2. **P14 needs P13 and P15.** Both sit in wave 3 beside P14.
   - The duplicate answers use spec 16 fixed texts, `render_stored`, fresh untrusted wrapping and the scrubber
     (spec 12 §6.2 duplicate table). P15 writes these. The affected tests are
     `duplicate_answer_per_state`, `duplicate_rendered_with_fresh_nonce_and_current_redactions` and
     `duplicate_mismatch_is_conflict_and_discloses_nothing`.
   - `duplicate_denied_sources` reads feedback through `ApprovalStore::approval`, and a `pending_approval` answer
     needs an approval row. Both come from P13.
   - `registry_entry_removed_after_revocation_and_attempt_task_ended` covers "end, abandon, revoke". Abandon is P13.

   §7.3 makes P14 wait for P15 only when the scrubber re-exports move. **Fix:** P14 waits for P13 and P15 in every
   case. P14 then moves to wave 4 and P17 to wave 5, which uses one of the runtime chain's two waves of slack.

3. **P17's two `ask_user` tests need P22.** The tests are `ask_user_commits_executing_and_is_never_aborted` and
   `record_question_error_repeated_until_definite`. Both exercise `InteractionService::ask` → `record_question`
   (spec 12 §8.1, D-79). P22 implements that path, and P22 comes after P17. **Fix:** move both tests to P22.

4. **P23 has tests that need P21, P22 and P25.** P23's inputs are only P17, P18 and P05.
   - These tests assert the results of the §9.1 `on_provider_error` table (`RetryReplay`, `Reroute`, `Backoff`,
     `Fail(Refused)`), and P25 writes that table: `error_result_before_init_retries_replay`,
     `missing_init_evidence_is_no_violation`, `no_same_provider_retry_before_init_passed` and
     `refusal_seen_fails_run_whatever_class`.
   - These tests need P21's inline wait and its parking on a gate close, and P22's question path:
     `end_of_turn_waits_for_unstarted_calls`, `call_pauses_attempt_before_spawned_event` and
     `refusal_outranks_pending_approval_and_question`.

   The `on_provider_error` dependency is the same one CRITIC §C raised for W2.2. It moved with the tests and is
   still open. **Fix:** split these tests out, or make P23 wait for P21 and P22 and move the `on_provider_error`
   assertions to P25.

5. **Spec 12 §17.6 integrity code has two owners and a cycle.**
   - P22 claims "digest builder, sign and verify, the hold at 4c and at 7.5 step 0".
   - P17 also builds the 4c audit hold.
   - P11 (`control_row_digest_vectors`) and P13 (`allow_decision_mac_verifies_after_decide`) need the
     approval-decision.v1 digest earlier.
   - P21's `decide` and `execute_stored_intent` step 0 sign and verify with it.
   - P22's integrity tests need P21's exec and inline paths: `audit_mismatch_blocks_approved_effect_exec`,
     `approval_mac_tampered_fails_reeval_blocked`, `inline_approval_mac_not_valid_denied_policy_recheck`,
     `decide_allow_while_sealed_refused_deny_allowed`, `effect_marker_refused_on_detecting_tx_fails_reeval_blocked`
     and `blocked_by_per_7_5_step`.

   P21 and P22 run in parallel in wave 5. **Fix:** put the digest builder in P11, the sign and verify in P21, and
   the integrity tests that need exec or inline in P21 or later. Refs: Appendix B (integrity row), §6 P17, P21, P22.

6. **Two P22 question tests need the exec path and the workflow.**
   - `approved_question_after_turn_is_awaited` needs `exec:{id}` (P21) and a kill-and-replay variant (P25/P34).
   - `answer_timeout_emits_question_expired` ("also on replay") needs the `answer:{q}` timer in `agent_run` (P25).

   P22's inputs are only P17 and P10. **Fix:** move both tests to P25.

7. **P35 needs P38's provider-state writes.** On pg, `abandon_after_stop_violation_decertifies` writes the
   `uncertified` row, `provider.status_changed`, the outbox row and NOTIFY in the abandon transaction (spec 13
   cases, spec 12 §18 `abandon_turn`). P38 writes that logic, two waves after P35. **Fix:** move the pg provider-row
   writer into P35, or move the case to P38.

8. **P44 needs P42 and P40.** P44's smoke test runs `init` and `serve --check` through the binary, but those
   commands come from P42, and §7.3 merges P44 before P42. P44's layout writer also points at
   `CARGO_BIN_EXE_daromadar-scripted-cli`, which P40 builds, and P40 is not among P44's inputs.

9. **E7 waits for answers that come later.** E7 blocks wave 0 and waits for E4. E4 "holds the O2 to O11 answers",
   but E1 asks O3, O6, O7 and O8 only before P23, P27, P30 and P31. **Fix:** E4 carries O2, O4, O5, O11 and the
   §10.2 fixes, and each later answer goes in its own spec pull request before the package that needs it. This is
   what is left of CRITIC §D "E7 waits for E4".

## 2. Missing

1. **Spec 12 §18 contract cases.** Spec 12 Tests says the control-store contract runs "spec 13's cases plus the
   section 18 cases". Appendix A uses only spec 13's names. Not placed:
   - M2: `waiting_status_requires_wait_ref`, `recheck_basis_stale_writes_nothing`,
     `run_fence_refuses_insert_approval_and_allow`, `admitting_cas_fenced_by_cancel`, `cancel_closes_allowed_rows`,
     `end_turn_stores_step_result`.
   - Later: `upsert_skill_digest_recomputable`, `admit_tick_one_start_under_skip`,
     `egress_card_expired_then_replaced`.

   Place them, or record in §10.2 that each one equals a spec 13 case (`set_run_status_wait_ref`,
   `executing_recheck_basis_stale`, `run_fence`, the two `*_refused_after_cancel` cases,
   `end_turn_persists_step_result`).

2. **Spec 16 dispatch-vocabulary tests (daromadar-tools, fake dispatcher).** No package holds these M2-relevant
   tests:
   - `identical_sibling_call_not_covered_by_once_grant`
   - `approved_inline_binding_changed_is_denied_policy_recheck`
   - `approved_post_turn_binding_changed_is_failed`
   - `recheck_basis_stale_retries_then_inline_allowed_failed_reeval_blocked`
   - `inline_once_grant_consumption_failure_is_allowed_failed_grant_unavailable`

   These are neither placed nor deferred:
   - `call_digest_url_normalised_host_and_port`
   - `rebind_with_changed_document_id_gives_binding_changed`
   - `outnode_strings_scrubbed_before_spill`
   - `disabled_groups_removed_order_kept`
   - the `daromadar-tools::config` half of the configuration list (P28 takes "the configuration list", but it is
     the mcp crate).

   Refs: §6 P08, P15, P28.

3. **Spec 16 cancellation tests in the wrong crate.** P36 takes "the Cancellation lists", but some of these tests
   assert ledger rows, permits and promises: `cancel_between_allowed_and_executing_mints_no_permit` (fake store,
   `failed(interrupted)`, no permit), `cancel_after_executing_marker_does_not_abort_effect` and
   `cancel_during_inline_approval_keeps_pending_approval`. `daromadar-mcp` depends on `daromadar-types` only (spec
   00 row 26). Say which of these run in mcp against a fake dispatcher, and give the store-backed ones to P17 or P21.

4. **Live tests neither placed nor deferred:**
   - spec 05's integration tier `live` for `claude`: every §17 probe against the installed binary, the lockdown
     red-team prompts, real resume and real SIGINT;
   - spec 16 `live::it_live_clients` (it calls `memory_recall`, so it needs M4).

   Say whether each is written at M2 and whether it counts in the §8.4 budget of 12 turns.

5. **Spec 11 Tests, integration tier.** "`schema-snapshot --check` fails after a migration changes a column without
   regenerating the snapshot (fixture migration)" is not in P04.

6. **C21 on the `exec:{id}` path.** Spec 12 §10.2 runs C21 on both the dispatcher path and the `exec:{id}` path.
   Appendix C maps C21 only to `effect-in-turn`, and P46 lists "C21 (no restart)". Add the `held-exec` variant.

7. **SEC-EFF-05 variants.** Spec 14's row also requires an IdempotentWrite row and a Read row in the same
   `executing` state. P34 lists only "EFF-05 (runtime part)". P08's `test_util` hold handler needs a selectable
   class for these variants.

## 3. Too large

1. **P34 (1.8 / 3.0, total 4.8).** It holds about 28 termination and reconciler tests and about 20 replay
   crash-simulation rows on `MemJournal`, each a full `agent_run` with `ScriptedHarness`. It also holds three
   credentials tests, C18, two budget tests and the workflow fuzz. That is about 55 test lines per test, which looks
   low for these. Split the replay crash simulation (Appendix B row) into its own package after P34.
2. **P23 (5.0) and P25 (4.8).** P23's fallback moves the InProcess path and `api_and_mcp_paths_same_rows` into
   P25, which would push P25 over 5.0. The tests of §1.3, §1.4 and §1.6 above also have to move into one of the
   two. Plan the overflow package now instead of "if it grows".

## 4. Other

1. **§0 sources are stale.** Specs 07, 08, 12 and 13 differ in `step-p-results` (committed), not only 05, 11, 14
   and 16. The changes:
   - P-CL-05 is confirmed. Claude token fields are `CumulativeSession` and are differenced on resume (spec 08 §9.2
     and §9.3 table, spec 12 §13).
   - `thinkingTokens` goes to `reasoning_output_tokens` (spec 13 `turns`).
   - The `rate_limit_*` columns of `llm_turns` hold the worst window (spec 08 §14.3).

   P10, P18 (`LlmTurnRow::from_turn`), P20 and P29 depend on these lines. Specs 00 and 09 differ as well.
2. **§1 and E2 are stale.** The draft is now committed as 57d83b4 (the probe part of `invariants`) and a157c9b
   (decision 63, the 11 Z probes settled). The worktree is clean, 21 ahead and 1 behind. E2 still has to: commit
   the PC-2 fixture or record its absence, rebase, open the pull request and merge.
3. **Some red-team rows are tested only through contract macros.** These are SEC-TNT-02
   (`assert_control_store_contract!`), the F tier of SEC-CRD-04 (mem) and SEC-AUD-01 (audit contract). A case that
   a macro expands outside a `redteam` path is not found by the text-only check 3 of spec 11 §10.3. P09, P29 and
   P33 should name literal `sec_tnt_02_*`, `sec_crd_04_*` and `sec_aud_01_*` tests in `redteam` modules. The
   alternative is that P01's tool learns to read the macros.
4. **P01's "done" line is wrong.** With `--milestone M2`, the M2 rows are required, so a missing test fails; it is
   not "pending" (spec 11 §10.3). Plain `invariants` reports them as pending.
5. **P40's tests cannot reach the MCP server.** The tests run "against the loopback server". But
   `daromadar-providers` may depend on `daromadar-types` only (spec 00 row 27 and the note after the table), and
   `it_loopback_server_conformance` is an mcp test, not a server that other crates can reuse. Put the cross-crate
   test in `daromadar-cli` (P44 or P45), or use a stub server inside providers.
6. **P41's smoke test cannot reach the scripted CLI.** P41 wants "a daemon-level smoke run of A1" and "a scripted
   turn runs end to end". `CARGO_BIN_EXE_daromadar-scripted-cli` exists only for the tests of `daromadar-cli`
   (spec 11 §3.4). The daemon test needs an in-process fake spawner, or the smoke moves to P44 or P45.
7. **Two §10.2 entries are owner questions, not spec fixes.**
   - S7 adds a new variable, `DAROMADAR_SCHEMA_SNAPSHOT_WRITE`, as a new row in spec 11 §5.3. CLAUDE.md §7 makes a
     new integration variable an owner question.
   - S46 changes step 1 of scenario A (a fresh database and an empty data dir) for the live exit tests, which
     makes it a G3 question.
8. **§12.4, row C17.** The "fast test" column names `it_token_lookup_pg`, which is an integration test.
9. **§8.4 and S46: the live data dir.** The live run writes `daromadar.toml`, the keys and `effects.log` into
   `DAROMADAR_IT_DATA_DIR`, and SEC-LOCK-12 plants canaries in its profile. Spec 11 §5.3's default for that
   variable is the platform data dir. Require it to be set explicitly to a dedicated directory.

## 5. CRITIC.md points not fully closed

- **§C, tests needing later code:** moved, but P14, P17, P22 and P23 still have such tests (§1.2 to §1.6 above).
- **§D, E7 waits for E4:** renumbered, but still blocks wave 0 through the answers asked later (§1.9 above).
- **§B, question-producing handler:** added in P08, but the tests that use it in P17 need P22 (§1.3 above).
- All other CRITIC.md points are handled, or declined in §11.2 with reasons that hold. The Taint APIs already exist
  on `main`, so wave 0 does run in parallel.
