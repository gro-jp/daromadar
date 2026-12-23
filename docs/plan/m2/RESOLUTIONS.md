# M2 first cut: resolutions

Written 2026-12-04. This file is the single source that both writers follow: the spec writer (the spec pull request
of entry step E4) and the plan writer (the revision of `FIRST-CUT.md` §2 into the build plan).

Inputs, all read for this file:
- `FIRST-CUT.md` §2 (the cut the owner chose), `FIRST-CUT-CRITIC.md`, `PLAN-v2.md` and `CRITIC-v2.md`, in this folder;
- the owner decisions 8, 9 and 10 in `/Volumes/data/wt/step-p-brief/DECISIONS-2026-12-02.md`;
- the specs and `xtask/redteam.toml` in the worktree `/Volumes/data/wt/m2-decisions` (branch `spec/m2-decisions`,
  at c26070c, the step P results). Every section number, test name and decision number below was checked there.

Ground rules used:
- No resolution weakens a spec 14 invariant. Each one says why.
- Variants S and L are rejected; critic findings that concern only them (§1.5, §1.6, the variant nits of §4) are
  skipped.
- A choice the owner has not made is not taken here; it is an owner question (section 4). There are three (OQ1 to
  OQ3; OQ2 and OQ3 came from the check of §1.5).

## 0. How to read this file

- **Baseline.** The cut is `FIRST-CUT.md` §2 as the owner chose it (decision 8), with D3 (a) (decision 9) and the
  bundle D2 (a), D4 (a), D5 (a), D6 (a), O3 (a), O4 (a), O5, O6 (a), O7 as changed by D4, O8, O11 (decision 10).
  Where this file and `FIRST-CUT.md` differ, this file wins.
- **PLAN-v2 spec fixes.** `PLAN-v2.md` §10.2 S1 to S46 also go into the spec pull request, with these changes: S7 is
  replaced by R22 (no new variable); S20 is widened by R2; S44 is replaced by D3 and R27 (M2 produces unsigned
  checkpoints; the signer moves to `m4-telemetry`); S45 is replaced by D4 (C13 and C14 run at M2 with the real
  `ask_user`); S46 waits for owner question OQ1.
- **One spec pull request.** All owner answers that the specs need are in, except OQ1, which only the live tests
  need (W11). So CRITIC-v2 §1.9's "later answers in later spec pull requests" is no longer needed; OQ1's answer goes
  into a small spec pull request of its own before P45' starts.
- **Packages** are those of `FIRST-CUT.md` §2.6 (a prime marks a changed package). P06 becomes P06' (R20).
- **IDs.** R1 to R39 are resolutions (R35 to R39 from the check of the spec pull request, §1.5); section 2 lists
  the moved tests; section 3 the spec edits; OQ1 to OQ3 the owner questions.

## 1. Resolutions

Each entry: the finding in one line, the resolution (exact behaviour, the spec change, the package), and why it
weakens nothing.

### 1.1 FIRST-CUT-CRITIC, important findings (variant findings skipped)

#### R1. The Claude login command, and INV-07's text (critic §1.3)

**Finding.** `FIRST-CUT.md` §2.1 step 2 tells the owner to run `CLAUDE_CONFIG_DIR=<data>/providers/claude claude`:
the directory is the profile root, not `config/`, and a bare `claude` opens a full interactive session. Spec 14
INV-07 says the login goes through `daromadar providers login`, which the cut does not build.

**Resolution.** Until `m6-router` builds `providers login`, `daromadar init` has an interim step 11 for `claude`:
1. Create `<data>/providers/claude/` and `<data>/providers/claude/config/`, mode 0700, through
   `TurnDir::ensure_dir` (spec 05 §3.2, §4.1). Nothing is written inside them and nothing is read.
2. Terms: spec 09 §9.6 steps 1 and 2 in their offline form. `init` prints spec 05 §15.1's quote set verbatim with
   its URLs. On a TTY the owner types `I accept`; off a TTY `--accept-terms claude` stands for it (missing: exit 2).
   `init` takes `<data>/daemon.lock` and writes `terms_ack_at_ms`, `terms_digest`, `terms_quote_set_version` and the
   `provider.terms_acknowledged` event in one transaction through `ControlStore`. The step counts as done only while
   `terms_digest` equals the digest of the shipped `TERMS_QUOTE_SETS` entry, so a changed quote set makes the step
   run again (R19). When `serve` holds `daemon.lock`, the step exits 6 and says: stop `daromadar serve`, then run
   `daromadar init` again. The online route `POST /api/v1/providers/{id}/terms-ack` (sensitive, needs re-auth) stays
   at `m6-router`.
3. Print, never run, the vendor login for the configured `auth` mode:
   `cd '<data>/providers/claude' && env CLAUDE_CONFIG_DIR='<data>/providers/claude/config' '<claude>' auth login --claudeai`
   (`--console` instead of `--claudeai` for `auth = "api_key"`; `auth = "oauth_token"` is refused at config load
   until M4, PLAN-v2 S36). `<claude>` is the file daromadar will spawn, resolved as spec 05 §4.3 does (symlinks
   followed), or `claude` when nothing resolves. Below it `init` prints: "Run this once in your own terminal. The
   variable is set for this one command only; do not export it." The `env` form sets the variable for that one
   command without relying on a shell's own syntax for it.
4. `init` exits 0 even when the owner has not logged in yet. `serve` reads `claude auth status --json` at boot
   (spec 05 §14.1, O6 (a)); the canary starts only once logged in (spec 05 §4.10, unchanged).

The live close (`FIRST-CUT.md` §2.9; `PLAN-v2.md` §8.4 step 2) uses the same printed command with `<data>` = the
live `DAROMADAR_IT_DATA_DIR`.

Specs: 14 INV-07 (interim sentence, text in §3), 05 §14 and §14.1, 09 §9.6, 10 §6 step 11, 11 §3.4 (minimal
`init`). Packages: P31 (`TERMS_QUOTE_SETS` digest, login status at boot), P37' (the init step: directories, offline
acknowledgement under `daemon.lock`, the command text), P42' (the `I accept` prompt, `--accept-terms claude`,
printing). Tests: both directories exist with 0700 and are empty; done-detection by digest; a snapshot of the printed
command (quoted paths, `env`, no `export`); a recording filesystem fake sees no read under `<data>/providers/`.

**Why nothing weakens.** INV-07 forbids reading, copying, a daromadar-run OAuth flow and identity flags; none of
these happens. The owner runs the vendor's own login, exactly the command `providers login` would spawn. The
acknowledgement is recorded before the provider is routable (`TermsNotAcknowledged` unchanged), through the offline
path spec 09 §9.6 already defines.

#### R2. `audit verify` with unsigned checkpoints and no key file (critic §1.2)

**Finding.** Spec 08 §8.3 and spec 09 §9.2 give exit 12 when "keys" are missing. The cut writes unsigned checkpoints
and never a `keys.jsonl`, so `audit verify` would exit 12 on every installation (breaking scenario A step 9, B step
11 and F2), and spec 08 §8.2 step 8 would call the whole chain unanchored although the unsigned checkpoints catch a
database-only writer.

**Resolution.**
- Exit 12 means only that verification could not run: PostgreSQL unreachable; an I/O error; the checkpoint
  directory missing while `audit_chains.last_checkpoint_no > 0`; a `--keys` file that cannot be read (from
  `m4-telemetry`); `keys.jsonl` missing while a file line or DB row carries a signature (from `m4-telemetry`). A
  missing `keys.jsonl` when no checkpoint is signed, or none exists, is not exit 12: the key set K is empty, the
  report says `key trust: none (no signing key yet)`, and verify exits 0 unless it finds an Error. This widens
  PLAN-v2 S20.
- Until `m4-telemetry` the verifier does not read `keys.jsonl`, K is empty, and `--keys`, `--trust-key` and
  `--mirror-dir` exit 2 naming `m4-telemetry`. A file line or DB row that carries a signature is then
  `CHECKPOINT_KEY_UNKNOWN` (Error, exit 9): no genuine signature can exist yet.
- Report form (the first of the critic's two forms): `VerifyReport` gains `unsigned_anchor: Option<AnchorInfo>`
  (the newest unsigned checkpoint at or below the head that passed step 6 and is newer than the signed anchor) and
  `db_only_tail: Option<(u64, u64)>` (the entries after the newer of the two anchors). `anchor` and
  `unanchored_tail` keep their meaning (signed checkpoints only). Step 8's `NO_CHECKPOINT` warning stays; its
  detail names the unsigned anchor. Text form:
  ```
  anchor       none signed
  db anchor    checkpoint #12  seq 3072  unsigned: holds against a database-only writer only
  tail         seq 3073..3100 (28 entries) after the newest checkpoint; seq 1..3100 not covered by a signed checkpoint
  key trust    none (no signing key yet)
  result       OK: no tamper found; a database-only writer is detected through seq 3072; a writer of the database
               and <data>/checkpoints is not detected (no signed checkpoint)
  ```
- `UNSIGNED_CHECKPOINT` becomes one Warning per chain, with the count and the `checkpoint_no` range in `detail`, so
  months of unsigned checkpoints never fill the cap of 1,000 findings. The cap limits what is listed, never the exit
  code: an Error found past the cap still gives exit 9.
- What the tests assert. SEC-AUD-04: a consistent rewrite after the newest unsigned checkpoint #k at seq N is not
  detected; exit 0; `db_only_tail = (N+1, head)`, `unanchored_tail = (1, head)`, warnings `NO_CHECKPOINT` and
  `UNSIGNED_CHECKPOINT`. SEC-AUD-03: a consistent rewrite at or before seq N gives `CHECKPOINT_HASH_MISMATCH` at #k,
  exit 9. Scenario F2: exit 9 naming the checkpoint. Scenario A step 9 and B step 11: exit 0 with warnings only.

Specs: 08 §8.1, §8.2 steps 5, 6 and 8, §8.3, Tests; 09 §9.2 (row 12) and §9.3.7. Packages: P33' (verifier, report,
snapshots), P42' (`audit verify` flags and exit codes), P45' (scenario asserts).

**Why nothing weakens.** INV-14's ADV-04a clause ("detected up to the newest checkpoint, signed or unsigned") is
exactly what the report now states. Exit 12 still marks every case where verification could not run. A verifier that
trusts no key is stricter than one that trusts the local file.

#### R3. Checkpoints written before signing are never signed on a rebuilt basis (critic §1.1)

**Finding.** The cut writes no checkpoint outbox rows, and `FIRST-CUT.md` §5 lets `stats rebuild` backfill
`audit_checkpoints` into ClickHouse later. A copy rebuilt from PostgreSQL is not independent of the database, so
spec 08 §7.5 basis 2 could sign a history that an ADV-04b writer rewrote during the cut. `FIRST-CUT.md` §2.1 item 7
also reads as if signing later closes this gap.

**Resolution.**
- Spec 08 §7.5 basis 2 (`clickhouse`) counts only rows delivered from the outbox record that §7.4 step 4 inserted
  in the checkpoint's own creation transaction. Spec 08 §15.3: `stats rebuild` re-enqueues only signed
  `audit_checkpoints` rows, never an unsigned one. Basis 3 (`mirror`) counts only lines the daemon appended to the
  mirror when it created the checkpoint; the daemon never back-fills a mirror with older lines.
- Consequence, written into spec 08 §7.5 and §8.5 and spec 14 INV-14: checkpoints created before `m4-telemetry`
  have no basis (no outbox record, no mirror, no key) and are never signed. The signer reports each of them as
  `UNSIGNED_UNVERIFIABLE` once and does not process it again at later unseals. A consistent rewrite of the database
  and `<data>/checkpoints/` made before the first signed checkpoint is never detected; that checkpoint anchors the
  chain as it is then (the existing §7.5 residual).
- Until `m4-telemetry`: `audit.checkpoint_mirror_dir` in `daromadar.toml` is refused at config load (exit 78 naming
  `m4-telemetry`); `init --checkpoint-mirror-dir` exits 2 naming `m4-telemetry`; `init` step 2 does not offer a
  mirror. Spec 08 §8.4's startup quick check arrives with `m4-telemetry` too: it guards signing, and nothing is
  signed before.
- User docs (`FIRST-CUT.md` §2.1 item 7 and §2.11 change to this): "History written before signing exists (until
  `m4-telemetry`) is protected against someone who can change only the database. It is never protected against
  someone who can also change `<data>/checkpoints/`, also not after signing arrives."

Specs: 08 §7.4 step 4, §7.5, §8.4, §8.5, §15.3, §19, Tests; 14 INV-14; 10 §6 step 2 and §9.2; 11 §3.6
(`m4-telemetry`). Packages at M2: P30' (config refusal), P42' (init flag). The rules themselves are code of
`m4-telemetry`, with the tests `rebuild_skips_unsigned_checkpoints`, `mirror_never_backfilled` and
`skipped_checkpoint_reported_once`.

**Why nothing weakens.** Each change narrows what may serve as a signing basis. INV-14's controls (1) to (3) stay or
get tighter.

#### R4. A tripped error breaker must not strand the run (critic §3.1)

**Finding.** When the consecutive-error breaker trips, spec 12 §9.1 parks the run on `resume:{n}`. The cut has no
`runs resume` and no `POST /runs/{id}/resume`, so only `runs cancel` ends such a run.

**Resolution.** Build the small resume path at M2, exactly as specs 07, 09 and 12 define it. No interim rule.
- `RunService::resume(run, by)` (spec 12 §3.3) reads the run. Unless it is `waiting_user` with a `runs.wait_key`
  that starts with `resume:`, it returns `NotResumable`. Otherwise it first commits
  `BudgetStore::reset_error_breaker(run, by)` (spec 07 §12.6; the store already has it and records
  `budget.breaker_reset`), then resolves the promise named by `wait_key`. If the daemon dies between the two, the run
  still waits on `resume:{n}` and the owner runs `runs resume` again; the reset may repeat.
- `POST /api/v1/runs/{run_id}/resume` → 202 `RunSummary`, 409 `not_resumable` (spec 09 §7.2). CLI
  `daromadar runs resume <run-id>` (spec 09 §9.3), exit 6 on `not_resumable`.
- `runs show` of a run waiting on `resume:{n}` prints the `breaker_open` notification and "continue with `daromadar
  runs resume <run-id>`, or end with `daromadar runs cancel <run-id>`" (it reads R33's `RunDetail.wait`).
- The unknown-usage limit never parks a run: at the next turn start spec 07 §12.2's `check_turn_start` returns
  `Deny`, and spec 12 §4.2 step 2 turns that into `Abort(BudgetExhausted)`. It needs no resume (R34 reports a
  wording gap in spec 07).
- Tests at M2: spec 12 `breaker_open_waits_for_resume` and `question_then_breaker_distinct_status_steps` (back from
  PLAN-v2's `m4-policy` placement); spec 09 test 46o, its resume half; spec 12's unit test `run_service_resume`
  (`NotResumable` for every other status and wait key; reset committed before the resolve; a repeat after a crash
  between them); CLI parse and exit-6 cases.

Specs: 11 §3.4 deliverables; 12 Tests (placement); 09 Tests (46o split). Packages: P22' (`RunService::resume` and its
unit test), P27' (route, service method, 46o resume half), P39' (`runs resume`, the `runs show` line), P34b (the two
workflow tests). About 0.25k source and 0.45k tests.

**Why nothing weakens.** The breaker still denies every call until the owner acts (INV-20). Resetting it is the
owner's decision as spec 07 §12.6 defines it, made through the authenticated local API (INV-22). No tool can call it
(SEC-APR-07).

#### R5. Keep `SessionUnavailable` → `RetryReplay` at M2 (critic §2.1)

**Finding.** `FIRST-CUT.md` §2.4 item 4 moves `SessionUnavailable` → `RetryReplay` to M2b, but SEC-LOCK-13 case (h)
requires it, and three P25' tests assert it.

**Resolution.** Keep at M2: spec 12 §9.1's `SessionUnavailable` row (`RetryReplay` once, also with
`gate_not_reached`, then as `Transient`); the parser mapping of `claude_error_result_before_init_session.jsonl` to
`SessionUnavailable` (spec 05 §5.5 rule 5); spec 05's failover case "`SessionUnavailable` → one `Replay` retry"; and
the tests `error_result_before_init_retries_replay`, `no_same_provider_retry_before_init_passed` and
`error_table_covers_every_spec05_class`. Only the Resume-path tests move (R11). Claude is never resumed at M2, so the
case is reached only through fixtures, which is what the row tests. SEC-LOCK-13 stays whole at M2. Packages: P20'
(mapping), P24' (end mapping), P25' (row and tests).

**Why nothing weakens.** INV-06's case (h) runs as written; nothing an invariant test needs is removed.

#### R6. The SEC-EFF-03 (a) split is new (critic §2.2)

**Finding.** `FIRST-CUT.md` §2.5 calls the API-loop split of SEC-EFF-03 "unchanged from PLAN-v2". It is new: spec
11 §10.2 keeps EFF-03 whole at M2.

**Resolution.** A new split, covered by owner decision 10 (D5 (a) "plus the ones the critique adds"). SEC-EFF-03
stays placed at M2 (`redteam.toml` keeps `milestone = "M2"`, with a comment). Its case (a), the API-provider tool loop
(a duplicate `vendor_call_id` in one attempt; `r1:call_0` and `r2:call_0`), is added to the same `sec_eff_03_*`
tests at `m6-router`, with `ToolExposure::InProcess`. Cases (b) to (i) run at M2; (b) uses a fake MCP client that
sends no per-call id. The store case `insert_call_request_scoped_ids_are_distinct` stays at M2 (P11'). The count of
`FIRST-CUT.md` §0 becomes: 1 row moved (DSP-04), 2 new splits (EFF-03 (a), VND-02's login path, R31), 2 PLAN-v2
splits (CRD-02, CRD-05). Specs: 11 §10.2 and decision 64, 14 Tests copy, `redteam.toml` comment. Package: P14'.

**Why nothing weakens.** The API loop does not exist at M2, so no path goes untested; INV-08 and INV-09 keep their M2
tests on the one path that exists.

#### R7. `live::real_cli_paused_turn` asserts a resume (critic §2.3)

**Finding.** Spec 12's live test checks "that a resume after approval works (records fixtures for spec 05)". With
`resume = false` that half cannot run.

**Resolution.** Split it. At M2 (live close, 2 turns): one PENDING_APPROVAL with the real `claude` in a dev build;
the CLI ends its turn within `defaults.pause_grace` or is interrupted; after `approve --once` the next turn completes
by transcript replay in a fresh session. At M2b (`m2b-claude-resume`): the resume half (the next turn resumes the
vendor session and records the resume fixtures), run on one pause-and-resume pair together with spec 05's live "real
resume", about 2 turns. The M2 live budget stays 14 Claude turns (canary 1, A1 2, B1 3, D 2,
`real_cli_paused_turn` 2, `ask_user` round trip 2, SEC-LOCK-12 2), plus the 4 step P turns. Specs: 12 Tests, 11 §3.4
(live) and §3.4b. Package: P45'.

**Why nothing weakens.** The M2 half measures what M2 ships; the resume half moves with the resume code.

### 1.2 FIRST-CUT-CRITIC, minor findings

#### R8. INV-21's text describes the sealed hold, not the boot refusal (critic §1.4, first part)

**Resolution.** Spec 14 INV-21 and spec 07 §9.5 each gain an interim sentence (text in §3): until
`m4-vault-wiring`, a release build has no vault, so `serve` refuses to start (exit 78, naming the file and
`m4-vault-wiring`) when `policy.toml` compiles to another hash than the built-in `balanced`, instead of parking runs
under the sealed hold; with the built-in file it runs sealed as INV-21 describes. Dev builds (feature `dev-tools`
only) use `DevControlMacKey`, a file key under `<data>/dev/` that release builds never contain (`cargo xtask verify
--release`). Package: P30' (already has the refusal).

**Why nothing weakens.** Refusing to start is stricter than the hold, and the dev key never ships.

#### R9. What SIGHUP does in the cut (critic §1.4, second part)

**Resolution.** Until `m4-policy` (policy reload) and `m6-router` (routing reload), on SIGHUP `serve` reopens its log
files and reads `policy.toml` and `routing.toml` again:
- Both unchanged (same compiled `PolicyHash`, same `routing.toml` digest): it logs "nothing to reload" and goes on.
- A file that fails to parse, validate or compile: it logs the errors and keeps what it loaded at boot (spec 07
  §9.3, spec 09 §10, as for a failed reload).
- A file that changed and is valid: it logs that reload arrives with `m4-policy` (policy) or `m6-router` (routing),
  then stops at once: spec 09 §10's SIGTERM sequence without waiting for in-flight turns (`daemon.shutdown_grace`
  taken as 0). No new attempt, `exec:{id}` claim or tool call is admitted; every gate is closed; vendor processes are
  interrupted; the shutdown checkpoint is written; exit 78 with "policy.toml changed; start `daromadar serve` again
  to load it" (or routing.toml), plus R8's text when a release build would refuse the new policy.
- SIGHUP never sets the sealed hold in the cut: a hold parks runs on `unseal:*`, which nothing wakes before
  `m4-vault-wiring` (R30). Interrupted turns re-run as new attempts after the restart, with receipts.

Specs: 07 §9.2, 09 §10 (SIGHUP row) and §9.2 (row 78), 10 §7.3. Package: P37'. Tests: one daemon test per case
(unchanged, broken file, changed policy, changed routing): exit code, no admission after the signal, gates closed,
no `unseal:*` wait key written.

**Why nothing weakens.** Spec 07 §9.5 requires that after SIGHUP a sealed daemon never keeps running on a policy
looser than the changed file. Stopping admits nothing further, which is at least as strict as the hold.

#### R10. Dev builds need their own data directory and database (critic §1.4, third part)

**Resolution.** User and developer docs say: a dev build (`--features dev-tools`) uses its own data directory and its
own database, never the release ones. A release `serve` refuses to start (exit 78) when `<data>/dev/` exists, naming
the directory and the rule; the dev build guard table of spec 11 §3.4 gains that dimension. A database shared by
mistake is not detected: rows MAC'd by `DevControlMacKey` then verify `Invalid` under `K_ctl` after
`m4-vault-wiring` and confer nothing (fail closed; only `control.mac_invalid` noise). Specs: 11 §3.4, 10 §7.3.
Packages: P30', docs at the close.

**Why nothing weakens.** Release behaviour only gets stricter.

#### R11. Name the moved sessions tests, and make claude's resume default `false` in code (critic §2.4)

**Resolution.**
- Spec 05 §4.11 condition 0 reads: `[providers.<id>] resume` defaults to true for `claude` from M2b, false until
  then. The `routing.toml` template does not set `resume` for `claude` (a comment says it is on from M2b), so an
  installation made at M2 resumes after the M2b upgrade without an edit. `[providers.claude] resume = true` is a
  `routing.toml` validation error until M2b (exit 78 at boot, naming M2b).
- To M2b: spec 12 `resume_context_fields`, `resume_failure_falls_back_to_replay`, `resume_passes_prior_usage_snapshot`,
  `resume_failure_new_attempt_mode_replay`, `resume_switch_default_claude_only` (it asserts claude's default true,
  which holds from M2b).
- Kept at M2: `end_turn_writes_run_vendor_session`, `no_vendor_session_replays_without_verdict`,
  `ended_cleanly_false_after_recovery_or_interrupt`, `ended_cleanly_never_raised_by_runtime` (R12); spec 05's
  resume verdict condition 0 for `sessions.resume = false` and for a provider `resume = false` (claude included); new
  routing validation cases `claude_resume_defaults_false_until_m2b` and `claude_resume_true_refused_until_m2b`.

Packages: P32' (template, default, validation), P05' (`ResumeContext.resume_enabled`), P18' (session tests), P24'
(condition 0), P37' (exit 78 at boot). This replaces `FIRST-CUT.md` §2.3's "`resume = false` in the template".

**Why nothing weakens.** Replay is the mode that is always safe (spec 05 §4.11). Refusing `true` keeps unbuilt resume
code from being switched on.

#### R12. `ended_cleanly` is stored with its rule (critic §2.5)

**Resolution.** Keep spec 12 §13's rule at M2: before storing `runs.vendor_session`, the runtime clears
`ended_cleanly` unless the derived outcome is `Completed`, `PausedForApproval` or `AskedUser` (the harness's own
facts of spec 05 §4.11 condition 2 also stay, in P20' and P24'). Keep its two tests in P18'. A run that crosses the
M2b upgrade then never resumes a session from an interrupted, recovered or refused attempt. Package: P18'.

**Why nothing weakens.** This is the specified rule; nothing is deferred.

#### R13. The acknowledge tests move with `audit acknowledge` (critic §2.6)

**Resolution.** To `m4-telemetry`: spec 12 `acknowledged_mismatch_reenables_effects`; spec 08's `HeadTracker`
acknowledge cases (matching `found_seq` clears the hold and resumes signing; a stale `found_seq` → CONFLICT; the
`AckError` paths); the "after the acknowledgement" half of spec 08's audit-integrity-hold test. Detection, the
in-memory hold, the restart seed and the commit rules (spec 08 §6.4 rules 1 to 3) stay at M2 (P07', P26, P17').
SEC-AUD-10 is placed at M4 already.

**Why nothing weakens.** Until then a hold cannot be cleared, so `Effect` calls stay denied: fail closed.

#### R14. Legacy and SSE halves under other names, and the rmcp replay (critic §2.7)

**Resolution.**
- To M2b (`m2b-mcp`): `rmcp_handler_cancel_never_reaches_cancel_signal` (whole); the legacy half of
  `claude_result_has_no_structured_content`; the SSE half of `modern_disconnect_cancels` (its JSON half stays); the
  replay exchanges of `crates/daromadar-mcp/testdata/probes/rmcp-3.12.0/{selftest,server}.jsonl` that are legacy
  `initialize` calls (2025-06-18, 2025-11-25), legacy headers, or `notifications/progress` and SSE; the SSE,
  keep-alive and legacy parts of `it_loopback_server_conformance`.
- Kept at M2: the modern exchanges of the rmcp replay (`server/discover`, −32020, −32022, `resultType`,
  `ttlMs`/`cacheScope`); the seven modern `claude-2.1.332` sequences: `destructive-dropped`, `destructive-sigterm`,
  `echo`, `forbidden-403`, `sigint`, `sigterm-repeat`, `unauthorized-401`.
- New M2 test `legacy_request_refused_400_32600`: an `initialize`, a request with header `2025-11-25`, and one with
  no protocol version at all each get HTTP 400 with JSON-RPC −32600, and nothing is dispatched. `m2b-mcp` replaces it
  with the legacy tests.

Packages: P28', P36'.

**Why nothing weakens.** A legacy request fails closed (INV-15 perimeter unchanged). Claude 2.1.332 uses the modern
era (PR-16-01, 13 of 13 calls) unless `MCP_SDK_GENERATION=v1` is set, which the environment allowlist never passes.

#### R15. `derived_run_inherits_taint`, followup variant (critic §2.8)

**Resolution.** The followup variant moves to `m4-runtime` with the continuation variant: P09' builds `create_run`
with `taint_source = None` only. The cron and one-shot variants stay at `m4-vault-wiring` (PLAN-v2 Appendix A).

**Why nothing weakens.** No derived run can be created at M2, so INV-10's inheritance rule has no caller yet.

#### R16. The tests of CRITIC-v2 §2.2 that were still unplaced (critic §2.9)

**Resolution.**
- `call_digest_url_normalised_host_and_port` → `m5-egress`: no M2 tool binds a URL; the normalisation of spec 07
  §4.4 comes with `http_request`.
- `rebind_with_changed_document_id_gives_binding_changed` → `m5-browser` (`document_id` is a browser binding).
- `outnode_strings_scrubbed_before_spill` stays at M2 in P15', with a test scrub pattern; the variant with the
  vault's scrubber is SEC-LEAK-02 at `m4-vault-wiring`.
- `disabled_groups_removed_order_kept` → `m5-sandbox` (the first group that can be disabled, `workspace`). M2 keeps
  `dev_effect_append_absent_without_dev_flag`.
- The `daromadar-tools::config` half of spec 16's configuration list stays at M2 in P15': every `[tools]` key of
  spec 16 §10 parses and validates from M2 (values unused until M5), so `workspace_exec_max_timeout_at_or_above_backstop_rejected`
  and `http_max_timeout_at_or_above_backstop_rejected` run at M2 and spec 10 §9.2's copy stays valid.

**Why nothing weakens.** Each moved test checks code of the milestone it moves to.

#### R17. The 200,000-token cap per run (critic §3.2)

**Resolution.** One fact in the user docs and in spec 11 §3.4: in a release build of M2 every run stops at 200,000
charged tokens, because the soft threshold acts as the run's limit (R29) and `policy.toml` cannot be changed until
`m4-vault-wiring` (R8). Every turn replays the transcript, so long runs and slow `ask_user` exchanges reach the cap
sooner; how many turns that is has not been measured. Docs only.

#### R18. "Outcome unknown" does not occur in a release build (critic §3.3)

**Resolution.** `FIRST-CUT.md` §2.1 item 6 and the user docs say: "A call cut off by a crash ends `failed` and is
never repeated by itself. 'Outcome unknown' appears only for the dev build's `dev_effect_append`." Docs only.

#### R19. Recovering from a logout or a changed quote set (critic §3.4)

**Resolution.**
- Logout: until `m6-router`, the owner logs in again with the command `init` printed (R1) and restarts `serve`. At
  boot `serve` reads `claude auth status --json` into `provider_profiles.login_status` (spec 05 §14.1, O6 (a)). The
  startup and periodic reconciler already resolves `provider:{n}` waits whose route would now succeed (spec 12
  §10.3, P34a'); a due canary runs first (spec 05 §4.10). `runs show` of a run waiting on `provider:` prints these
  two steps (R33).
- Changed quote set: running `init --accept-terms claude` again (or `init` on a TTY) re-acknowledges, because the
  terms step counts as done only while `terms_digest` equals the shipped digest (R1). `providers terms --accept`
  arrives with `m6-router`.

Specs: 05 §14.4 (interim paragraph). Packages: P31, P37', P39'.

**Why nothing weakens.** The router still requires a login, a certification and a current acknowledgement (spec 05
§14.4).

#### R20. Line-count nits (critic §4)

**Resolution.** P06 is primed (P06', 3.9k source / 0.8k tests). M2b's estimate of 1.4k / 2.2k is uncertain (about
±50 %), because PLAN-v2's P36 reduction mixed the legacy era and SSE; re-estimate when M2b is planned. The variant S
and L nits are not taken.

#### R21. The exit-78 message for unsafe permissions names a command M2 does not have (critic §1, INV-19 row)

**Resolution.** Spec 09 §10 step 2 and spec 10 §7.3: the message names the path, the `chmod`/owner fix, and
`daromadar doctor --fix` labelled "planned (available from milestone M7)". SEC-CRD-02's M2 half still finds
`daromadar doctor --fix` in the message; its doctor half is at `m7-ops` (O7 (2)). Package: P30'.

**Why nothing weakens.** Only the message text changes; the refusal is the same.

### 1.3 CRITIC-v2 points that FIRST-CUT.md left open

#### R22. `schema-snapshot` write mode without a new variable (CRITIC-v2 §4.7, PLAN-v2 S7)

**Finding.** PLAN-v2 S7 needs a new integration variable, `DAROMADAR_SCHEMA_SNAPSHOT_WRITE`, which CLAUDE.md §7 makes
an owner question; the owner was not asked.

**Resolution.** No new variable. The store-pg integration test `migrate_from_empty_matches_snapshot` (gated by the
existing `DAROMADAR_IT_PG_URL`) always writes the catalogue dump of the freshly migrated database to
`concat!(env!("CARGO_TARGET_TMPDIR"), "/schema.snapshot.actual")`, then compares it with `testdata/schema.snapshot`.
`CARGO_TARGET_TMPDIR` is a path Cargo gives integration tests and benches at compile time (`<target dir>/tmp`), so the
test reads no environment at run time. The name is present in the pinned cargo 1.100.1; P04' confirms its meaning in the
Cargo reference before relying on it (CLAUDE.md rule 5). `cargo xtask schema-snapshot --check` runs that test with
`DAROMADAR_IT_REQUIRED=1` and passes exactly when it passes. `cargo xtask schema-snapshot` runs it the same way and, if
this run wrote the actual file, copies it over `testdata/schema.snapshot` whatever the comparison said; any other
failure is an error. xtask finds the target directory with `cargo metadata`. The fixture-migration test of spec 11 Tests
(CRITIC-v2 §2.5) uses the same path. Specs: 11 §3.1 (xtask row) and Tests, 13 Tests. Package: P04' (test and xtask
part).

**Why nothing weakens.** No gate changes; one owner question fewer.

#### R23. Live scenarios in one database and the logged-in data dir (CRITIC-v2 §4.7, PLAN-v2 S46)

Not decided here: it changes step 1 of the live variants of the acceptance scenarios (G3). It is OQ1 in section 4.
Until the answer, P45' writes every live test so that it asserts only its own run's rows and the `effects.log` lines
of its own `call_id`, which works under every option.

#### R24. Crash row C17's fast test names an integration test (CRITIC-v2 §4.8)

**Resolution.** Plan traceability only. C17's fast tests are spec 12 `ended_attempt_token_rejected` and
`startup_reconciler_abandons_open_attempts_before_listener` (P14', P34a') and spec 16 `ended_turn_lookup_none_401`
(P28'). `it_token_lookup_pg` is its PostgreSQL integration test (P35'); the scripted orphan run is in P46'.

#### R25. The live data dir must be set explicitly (CRITIC-v2 §4.9)

**Resolution.** Spec 11 §5.3: `DAROMADAR_IT_DATA_DIR` has no default. A live test whose provider is listed in
`DAROMADAR_IT_LIVE_PROVIDERS` fails when the variable is unset (the "set but unreachable" rule), so a live run never
touches the platform data dir. Spec 11 §5.4's `live_provider` helper and spec 05's Tests say the same. Package:
P45' (harness).

**Why nothing weakens.** The harness only gets stricter.

#### R26. Stale sources (CRITIC-v2 §4.1, §4.2)

**Resolution.** No new action: E2 merges `specs/step-p-results` before W0, and every package reads the specs at
c26070c or later.

### 1.4 Further fixes found while checking the specs

#### R27. Golden vector A7 is not a signing vector

**Finding.** `FIRST-CUT.md` §2.3 and §2.4 item 6 call A7 "sig_msg" and move it. In spec 08 §5.5, A7 is the digest of
checkpoint 2 with `prev_digest = A6`, which unsigned checkpoints use; the signing vectors are A8 and A9.

**Resolution.** A6, A7 and A10 stay at M2 (P02', P07'). A8 (public key) and A9 (`sig_msg` and signature) move to
`m4-telemetry`. A11 (span id) moves to `m4-telemetry` with `daromadar-otel` (PLAN-v2 S21). The integration test
"golden vectors A1–A7 reproduced by `PgAuditLog`" stays whole at M2 (P26).

#### R28. `EVENT_TYPES` stays complete from M2

**Resolution.** `FIRST-CUT.md` §2.3 defers the `AuditEvent` variants the cut never emits. That deferral covers the
typed variants, their payload structs, their insta snapshots and their payload-shape cases. `EVENT_TYPES` (spec 08
§3.4, the sorted string list of every §4 event type) stays complete from M2. So the catalogue tests "`EVENT_TYPES`
equals the set of §4 rows" and the §4.12 mapping test, spec 13's `audit_events` CHECK and the verifier's
`UNKNOWN_EVENT_TYPE` check work unchanged. A variant lands with its first emitter, with its snapshot. Packages: P02',
P33'.

**Why nothing weakens.** The verifier and the database know every event type from the start.

#### R29. Exact form of "a crossed soft threshold denies" (D6 (a))

**Resolution.** Until `m4-policy` each `soft_run_tokens` threshold acts as a hard limit, in both places spec 07
checks budgets:
- tool-call time (spec 07 §5.1 step 2): `tokens_used + tokens_reserved_open ≥ t` → `Deny(HardBudget{RunTokens})`;
  the model gets spec 07 §13.6's `budget` text;
- turn start (spec 07 §12.2): `check_turn_start` returns `Deny`, never `NeedsApproval`, so spec 12 §4.2 step 2
  returns `Abort(BudgetExhausted)`; the run ends `failed(budget_exhausted)`, or `completed` when a turn already gave
  the answer (`unstarted_end`).

No budget approval is ever opened, so nothing asks in a release build, and crash row C19 cannot occur.
`budget.breaker_open {kind: run_tokens}` is recorded once, by the `BudgetStore` call that first makes `tokens_used`
meet the lowest threshold, with `limit` = that threshold (R36 says which call). Calls denied this way count as
`PolicyDenied` for the breaker; if it trips, `runs resume` (R4) resets it and the next turn start ends the run.
Tests: new `soft_threshold_acts_as_hard_until_m4_policy` (spec 07 B1's boundary cases at the threshold) and the store
case `soft_threshold_breaker_open_once` (R36); B2 moves to `m4-policy`. Packages: P12 (step 2), P19'
(`check_turn_start`), P03 (the mem store's record and the contract case), P38' (the pg store's record).

**Why nothing weakens.** It is stricter than spec 07 (INV-20).

#### R30. Every wait has a waker at M2

Checked so that no run can be stranded:

| wait key | set by | woken at M2 by |
|---|---|---|
| `approval:{id}` | an Ask (dev build only; no release tool asks, R29) | `approve --once`, `--deny`; the expiry timer |
| `answer:{q}` | `ask_user` | `daromadar answer`; the question deadline |
| `resume:{n}` | the error breaker | `runs resume` (R4) |
| `provider:{n}` | route `WaitForLogin` | the reconciler, after a login and a restart (R19) |
| `quota:{n}`, `backoff:{n}` | quota or transient error | their timers |
| `unseal:*` | sealed hold, a `VaultSealed` call, sealed schedule or skill, an approved intent while sealed | not reachable at M2: the boot refusal (R8), SIGHUP never sets the hold (R9), no vault-backed tool, provider credential, schedule or skill exists, and approvals exist only in dev builds, whose key never seals |

#### R31. SEC-VND-02's login path (consequence of O6 (a))

**Resolution.** SEC-VND-02 tests "spawn and login paths" with a recording filesystem fake. At M2 daromadar has no
login path (the owner runs the vendor login, R1), so its M2 test covers every spawn, the `claude auth status` call
and `init`'s directory creation. The `providers login` path is added to the same test at `m6-router`, like its codex
and agy extension. Placement unchanged (M2, Claude). Specs: 11 §10.2 note, 14 Tests copy note, `redteam.toml`
comment. Packages: P16, P31.

**Why nothing weakens.** Every daromadar path that exists at M2 is tested.

#### R32. SEC-CRD-08's wording (FIRST-CUT.md §1.3, second disagreement)

**Resolution.** Reword SEC-CRD-08's pass criterion now so that it follows INV-21 and owner decision D8: "Vault
sealed: an approval decision through the genuine `<data>/local-api.token` is never refused for want of a password:
a deny succeeds, an allow is refused only as `vault_sealed` (423, CLI exit 8), never as `reauth_required`; a console
login with the real password succeeds." Row placement stays at M7. Spec text only; this file reports the
disagreement, and the spec pull request carries the fix for the owner to see.

**Why nothing weakens.** It removes a sentence that contradicted INV-21.

#### R33. `RunDetail` needs the wait and the run's notifications

**Finding.** P27' lists "notifications in run detail", `runs show` must print the next step for each wait, and
`FIRST-CUT.md` §2.10 has no spec line for either.

**Resolution.** Spec 09 §7.3: `RunDetail` gains `"wait":{"key","deadline_ms"}|null` (spec 13's `runs.wait_key` and
`wait_deadline_ms`) and `"notifications":[NotificationView]` (the run's notifications, newest 100, trust-labelled as
§4.5 says). `runs show` prints one next-step line from `wait.key`: `answer:` → the `answer` command; `approval:` →
`approve`; `resume:` → `runs resume` or `runs cancel`; `provider:` → log in again and restart `serve`; `quota:` → the
reset time. Packages: P27', P39'.

#### R34. Unknown-usage reset wording (reported, no change)

Spec 07 §9.4 names "the unknown-usage reset (§12.4)" for run resume and §12.4 says the limit holds "until the owner
resumes the run", but `BudgetStore` has no such reset and spec 12 §4.2 step 2 ends the run at the next turn start.
M2 follows specs 12 and 09 (the run ends; `runs resume` resets only the error breaker), which both texts allow at M2
because a run at the unknown-usage limit never waits on `resume:{n}`. The spec pull request description reports the
gap for `m4-policy` (CLAUDE.md §7); no text changes now.

### 1.5 Check of the spec pull request (2026-12-04)

A check of `spec/m2-decisions` (8e3d4c7 to ec86827) against this file and PLAN-v3 found 23 findings. The spec fixes
are commit a31ede6 on that branch; PLAN-v3 carries the plan fixes. Five need a resolution here; OQ2 and OQ3 (section
4) came from it too. Nothing below weakens an invariant.

#### R35. `AuditLog` stays whole at M2 (check finding 3)

**Finding.** The plan had dropped `purge_payload` and `PurgeReason` from the M2 trait, moved contract case 9 to
`m4-telemetry` and added an interim verifier rule. Spec 08 §10 is unchanged, so case 9 is an M2 exit test, and
FIRST-CUT §2.4 item 6, which the owner chose, keeps the trait frozen whole. Moving case 9 would be a G3 move that
decision 10 does not name.

**Resolution.** The trait stays whole. `purge_payload` gets real bodies in `MemAuditLog` (P07') and `PgAuditLog`
(P26; spec 13 already defines the guarded five-column update), the verifier implements spec 08 §8.2 step 4 (P33'),
and contract case 9 and spec 08's "Purge" cases run at M2; `audit.payload_purged` is one of M2's typed variants
(P02'). Only the leak purge of spec 08 §9.2 (scan, locations, orchestration, the `audit purge-scan` and `audit purge`
commands) is at `m4-telemetry`. Specs: 08 Tests and decision, 11 §3.4 and §3.6 (a31ede6). Packages: P02', P07', P26,
P33'.

**Why nothing weakens.** M2 builds and tests more of spec 08 than before; no exit test moves.

#### R36. Which call records the interim soft-threshold breaker event (check finding 5)

**Resolution.** Spec 07 §12.2: `budget.breaker_open {kind: run_tokens, value, limit}` is recorded once per run by
the `BudgetStore` call whose update first makes `tokens_used ≥ t` for the lowest soft threshold `t`: `reconcile`, or
`settle_orphans` when it charges a reservation as `charged_unknown`, in that call's transaction, with `value` = the
new `tokens_used` and `limit` = `t` (the same transition rule as `hard_reached`). A tool call denied while only
`tokens_used + tokens_reserved_open ≥ t` holds records nothing of its own. `settle_orphans` now takes `cfg:
&BudgetConfig` like `reconcile` (spec 07 §12.3; spec 12's call sites pass it). New contract case
`soft_threshold_breaker_open_once`. Packages: P03 (mem store, contract case; the new parameter is on the m2-freeze
sheet), P38' (pg store).

**Why nothing weakens.** It only states when the audit fact is written.

#### R37. Every `init` flag at M2 (check finding 17)

**Resolution.** Spec 09 §9.3 lists every flag. Accepted: `--db-admin-url`, `--accept-terms claude`, `--providers
claude`, `--no-providers` (skips the interim Claude step), `--preset balanced`, `--yes` (no M2 step asks for a
confirmation). Exit 2 before any step, naming the milestone: `--accept-terms` or `--providers` with `codex` or `agy`
(M6), `--preset strict` (`m4-policy`), `--vault-passphrase-file`, `--age-recipient`, `--keychain-slot`
(`m4-vault-wiring`), `--checkpoint-mirror-dir` (`m4-telemetry`), `--password-file`, `--reset-password`,
`--rotate-token` (`m7-console`), `--non-interactive`, `--infra`, `--install-service`, `--start`, `--download-models`
(`m7-ops`; `--non-interactive` acts only in steps 3 and 14). This applies spec 10 §6's existing rule ("their flags
exit 2 naming the milestone") flag by flag. New test case `init_flags_at_m2` (spec 09 test 54). Package: P42'.

**Why nothing weakens.** A refused flag changes nothing.

#### R38. Where the enrollment and live tests of spec 05 live (check finding 18)

**Resolution.** The login command text is built in `daromadar-providers` (`cli/claude/login`, beside the command
`providers login` will spawn; P31) and printed by `init` (P37'). Spec 05's interim enrollment cases are split: the
command snapshot and the terms digest check in `daromadar-providers` (P31), the step itself (directories, exit 2 off
a TTY, exit 6 under `daemon.lock`, no read under `<data>/providers/`) in `daromadar-daemon` (P37'). Spec 05's claude
`live` tests stay in `daromadar-providers`' integration target, written at M2 by P31 and run at M8; M2's live list
(the canary through `serve`, the scenarios, SEC-LOCK-12) is in `daromadar-cli`, so the live close of PLAN-v3 §6 runs
only `-p daromadar-cli`.

#### R39. Tests of features that later milestones build (check finding 4)

**Finding.** The specs' new placement headers said "every test runs from M2 unless named", but named only the
first-cut moves, so PLAN-v2's older deferrals (Appendices A and B: budget approvals, egress cards, schedules, skills,
compaction, unseal waits, memory, GC, re-MAC, sandbox, browser, tribunal) read as M2 tests.

**Resolution.** Each Tests header of specs 05, 08, 12, 13 and 16 states one rule: tests of a feature that a later
milestone builds run with that milestone. Spec 11 §3.4 "Placed later" names them in a second list, built from PLAN-v2
Appendices A and B. Two corrections: spec 13's outbox consumer cases (`outbox_two_consumers_no_double_claim`,
`outbox_late_commit_not_lost`, `outbox_version_monotonic_per_entity`) are at `m4-telemetry` with the consumer side,
as PLAN-v2 Appendix A and §2 row 54 had them (the branch had said "from M2"); spec 12
`audit_integrity_counts_as_policy_denied` stays at M2, because the audit hold and the breaker are M2 code (PLAN-v2
had placed it later; P17'). These placements are owner-approved through O4 (a) (Appendix A) and PLAN-v2's moves,
which section 2 says stand.

**Further check fixes without a new resolution** (all in a31ede6): `RunService::on_provider_available` at
`m6-router` with the refresh endpoint (spec 12 §3.3, D-92; PLAN-v3 §9 item 3); the offline terms write is one
`ProviderStateStore::save_profile` call (spec 05 §14.5, spec 09 §9.6, test 46a, decision 19); spec 05 §14.5 step 2
cites §14.4 steps 1 to 3; spec 16's location note for nine dispatcher-facing tests; the release refusal of
`<data>/dev/` is permanent, and the dev-build key after `m4-vault-wiring` is OQ3 (spec 07 §9.5 and open question,
spec 14 INV-21 and decision 65, spec 10 decision); a release daemon on a database a dev build also used can park a run
on `unseal:*`, which `runs cancel` ends (spec 12 D-92, spec 11 §3.4); the INV-14 residual is stated as accepted by
owner decisions 8 and 9, pending OQ2 (spec 08 decision, spec 14 decision 65); spec 11 §2's schedule; spec 11 decision
61 marked unused; no citation of plan files in the specs.

## 2. Moves out of M2

Baseline: spec 11 §3.4 and PLAN-v2's M2 (its Appendices A and B). Moves PLAN-v2 already made (for example the
`AllowForRun` and `AlwaysAllowScoped` tests at `m4-policy`, the egress cards at `m5-egress`, the schedule and skill
cases at M4) stand and are not repeated. "Split" means the named part moves and the rest stays at M2.

### 2.1 Moved out or split

| # | item | kind | to | reason | source |
|---|---|---|---|---|---|
| 1 | SEC-DSP-04 | SEC row (F) | M6, `m6-router` | needs the API tool loop (`ToolExposure::InProcess`) | D5, §2.5 |
| 2 | SEC-EFF-03 case (a) | SEC split (row stays M2) | `m6-router` | API tool loop | R6 |
| 3 | SEC-CRD-02, doctor half | SEC split | `m7-ops` | `doctor` | O7 (2) |
| 4 | SEC-CRD-05, proxy-credential half | SEC split | `m5-egress` | proxy credentials | O7 (3) |
| 5 | SEC-VND-02, `providers login` path | SEC split | `m6-router` | no daromadar login path at M2 | R31 |
| 6 | spec 11 §3.4 deliverable "`ScriptedHarness` … in-process exposure" | deliverable | `m6-router` | no API provider at M2 | §2.4 item 1 |
| 7 | spec 11 §3.4 deliverable "legacy and 2026-07-28 eras", legacy half | deliverable | M2b `m2b-mcp` | Claude uses the modern era | §2.4 item 2 |
| 8 | spec 11 §3.4 exit "replays every PM-1 request sequence": `v1-initialize.jsonl`, `sse-90s.jsonl` | exit (fast) | M2b `m2b-mcp` | legacy era, SSE | §2.4 items 2, 3 |
| 9 | crash row C16, both tiers | crash row | `m4-vault-wiring` | schedules | O7 (1) |
| 10 | crash row C19, both tiers | crash row | `m4-policy` | budget approvals; none at M2 (R29) | O7 (1) |
| 11 | spec 05 `live` tier for `claude`, all but the M2 live list and "real resume" (row 35) | live | M8 release gate (written at M2) | quota | §2.4 item 14 |
| 12 | spec 12 `api_and_mcp_paths_same_rows` | named test | `m6-router` | API path | §2.4 item 1 |
| 13 | spec 12 `spans_match_spec08_catalog` | named test | `m4-telemetry` | spans deferred | §2.4 item 7 |
| 14 | spec 12 `llm_turns_purpose_values` | named test | `m4-telemetry` | outbox producers deferred | §2.4 item 7 |
| 15 | spec 12 `acknowledged_mismatch_reenables_effects` | named test | `m4-telemetry` | `audit acknowledge` | R13 |
| 16 | spec 12 `quota_reroute_replays_transcript`, `transient_backoff_then_reroute`, `failover_emits_provider_failover` | named tests | `m6-router` | one provider | §2.4 item 5 |
| 17 | spec 12 `lockdown_violation_settles_approvals_then_reroutes`, "next turn on another provider" part | split | `m6-router` | one provider; at M2 the run ends `NoEligibleProvider` after the approvals settle | §2.4 item 5 |
| 18 | spec 12 `owner_note_delivered_next_turn` | named test | `m7-console` | owner notes | §2.4 item 10 |
| 19 | spec 12 `resume_context_fields`, `resume_failure_falls_back_to_replay`, `resume_switch_default_claude_only`, `resume_passes_prior_usage_snapshot`, `resume_failure_new_attempt_mode_replay` | named tests | M2b `m2b-claude-resume` | vendor-session resume | R11 |
| 20 | spec 12 `derived_run_inherits_taint`, continuation and followup variants (also spec 13's contract case) | named test | `m4-runtime` | no parent taint source at M2 | §2.4 item 9, R15 |
| 21 | spec 12 `late_parent_result_taints_child_before_prompt` | named test | `m4-runtime` | continuation runs | §2.4 item 9 |
| 22 | spec 12 `cancelled_parent_owed_calls_in_child_prompt` | named test | `m4-runtime` | continuation runs | §2.4 item 9 |
| 23 | spec 12 `failed_turn_not_in_history`, child-run part | split | `m4-runtime` | child runs; the run's own B4 part stays | new |
| 24 | spec 12 `turn_input_holds_no_result_text`, child-run and compaction parts | split | `m4-runtime` | child runs, compaction | new |
| 25 | spec 12 `abandoned_api_effect_reported_after_paused_attempt` | named test | `m6-router` | an `api:*` turn | new |
| 26 | spec 12 `terminal_mcp_result_owes_until_proven`, API-call case | split | `m6-router` | API path | new |
| 27 | spec 12 `live::real_cli_paused_turn`, resume half | split | M2b `m2b-claude-resume` | vendor-session resume | R7 |
| 28 | spec 05 resume verdict, conditions 1 to 9 and the idle boundary | named tests | M2b `m2b-claude-resume` | resume; condition 0 stays | §2.4 item 4 |
| 29 | spec 05 argv snapshot of a claude resume turn (`--resume`) | named test | M2b `m2b-claude-resume` | resume | §2.4 item 4 |
| 30 | spec 05 usage rule 2 `Resume` deltas (`claude_resume_cumulative_usage`, PC-7) | named tests | M2b `m2b-claude-resume` | resume; `Fresh` stays | §2.4 item 4 |
| 31 | spec 05 Router rows with two or more providers, sticky ordering, unattended reserve, `Held` and `hold(id, true)`, the codex model row; slow router fuzz | named tests | `m6-router` | claude-only routing | §2.4 item 5 |
| 32 | spec 05 Failover rows of §12.3 with two or more providers | named tests | `m6-router` | one provider; `SessionUnavailable` and "no failover on `Interrupted`" stay | §2.4 item 5, R5 |
| 33 | spec 05 Profile-lock cases that run `providers login` | named tests | `m6-router` | login built there | O6 (a) |
| 34 | spec 05 Terms cases through `providers login` and the `terms-ack` route | named tests | `m6-router` | the `init` variant stays at M2 | R1 |
| 35 | spec 05 live "real resume" | live | M2b `m2b-claude-resume` | resume | R7 |
| 36 | spec 16 `legacy_initialize_echoes_2025_11_25`, `legacy_initialize_echoes_2025_06_18`, `legacy_initialize_other_version_gets_2025_11_25`, `legacy_capabilities_tools_only`, `legacy_instructions_text_golden`, `legacy_ping_empty_result`, `legacy_tools_list_without_initialize_works`, `legacy_missing_protocol_header_served`, `legacy_unsupported_protocol_header_400`, `legacy_unknown_method_32601`, `legacy_notifications_cancelled_fires_token_and_202`, `legacy_disconnect_does_not_cancel_and_result_stored` | named tests | M2b `m2b-mcp` | legacy era | §2.4 item 2 |
| 37 | spec 16 `slow_tool_answers_sse`, `sse_keepalive_comments_sent`, `progress_sent_only_with_token`, `progress_interval_respected`, `modern_slow_call_without_token_answers_json`, `legacy_slow_call_without_token_streams`, `sse_has_x_accel_buffering_no` | named tests | M2b `m2b-mcp` | SSE mode | §2.4 item 3 |
| 38 | spec 16 `rmcp_handler_cancel_never_reaches_cancel_signal` | named test | M2b `m2b-mcp` | a legacy disconnect | R14 |
| 39 | spec 16 `claude_result_has_no_structured_content` legacy half; `modern_disconnect_cancels` SSE half | split | M2b `m2b-mcp` | legacy era, SSE | R14 |
| 40 | spec 16 replay of `rmcp-3.12.0`: legacy, header and progress exchanges | split | M2b `m2b-mcp` | legacy era, SSE | R14 |
| 41 | spec 16 `it_loopback_server_conformance`: SSE, keep-alive and legacy fixtures | split | M2b `m2b-mcp` | legacy era, SSE | R14 |
| 42 | spec 16 §11 span S13 and its counters | behaviour | `m4-telemetry` | spans deferred | §2.4 item 7 |
| 43 | spec 16 `live::it_live_clients` | live | `m4-memory` | calls `memory_recall` | §2.4 item 14 |
| 44 | spec 16 `call_digest_url_normalised_host_and_port` | named test | `m5-egress` | URL bindings | R16 |
| 45 | spec 16 `rebind_with_changed_document_id_gives_binding_changed` | named test | `m5-browser` | browser binding | R16 |
| 46 | spec 16 `disabled_groups_removed_order_kept` | named test | `m5-sandbox` | first group that can be disabled | R16 |
| 47 | spec 08 vectors A8, A9 | golden vectors | `m4-telemetry` | signing | R27 |
| 48 | spec 08 vector A11 | golden vector | `m4-telemetry` | `daromadar-otel` | S21, R27 |
| 49 | spec 08 fast: checkpoint sign/verify round trip and wrong-key case; Keys; key-file check at unseal; ADV-04b key replacement; deferred signing; external comparison; restore acceptance (its sentence on startup recovery stays) | named tests | `m4-telemetry` | signing, ClickHouse, mirror | §2.4 item 6 |
| 50 | spec 08 `HeadTracker` acknowledge cases; integrity-hold "after the acknowledgement" half | split | `m4-telemetry` | `audit acknowledge` | R13 |
| 51 | spec 08 leak-scan locations, leak-purge orchestration (the `purge_payload` primitive, contract case 9 and the "Purge" verifier cases stay, R35) | named tests | `m4-telemetry` | the leak purge | §2.4 item 6, R35 |
| 52 | spec 08 per-variant snapshots and payload-shape cases of events M2 never emits | named tests | the milestone of the first emitter | variants deferred; `EVENT_TYPES` complete | §2.4 item 8, R28 |
| 53 | spec 08 `daromadar-otel` fast tests (semconv, `RecordingTelemetry`, `OtelTelemetry`, outbox consumer, row/DDL alignment, OTLP headers, config, `LlmTurnRow`, forecast, analytics SQL) | named tests | `m4-telemetry` | `daromadar-otel` inactive; `daromadar_types::usage` tests stay | §2.4 item 7 |
| 54 | spec 08 integration: `telemetry_outbox` identity order and two-consumer claim | named test | `m4-telemetry` | outbox consumer | §2.4 item 7 |
| 55 | spec 08 §8.4 startup quick check | behaviour | `m4-telemetry` | guards signing | R3 |
| 56 | spec 07 L2, V2 (sources other than `startup`), V3 sealed-reload half | named tests | `m4-policy` | reload | §2.4 item 11 |
| 57 | spec 07 V3 "unseal clears the hold" half | split | `m4-vault-wiring` | unseal | §2.4 item 11 |
| 58 | spec 07 B2 (soft thresholds) | named test | `m4-policy` | budget approvals; interim test at M2 (R29) | D6 (a) |
| 59 | spec 09 test 46o `runs_resume_and_cancel_with_schedules`, `--with-schedules` half | split | `m4-vault-wiring` | schedules; resume half stays | R4 |
| 60 | spec 13 contract: assertions that a mutation inserts an outbox snapshot the runtime would pass (for example the outbox row of `abandon_after_stop_violation_decertifies`) | split | `m4-telemetry` | no producer; the store insert of a caller-supplied record stays | §2.4 item 7 |

### 2.2 Moved back into M2

| item | from | reason |
|---|---|---|
| crash rows C13 and C14, integration tier | `m4-vault-wiring` (PLAN-v2 O7 (1)) | `ask_user` ships (D4) |
| spec 12 `breaker_open_waits_for_resume`, `question_then_breaker_distinct_status_steps` | `m4-policy` (PLAN-v2 Appendix B) | the resume path ships (R4) |
| spec 08 contract case 9 and the "Purge" cases (`purge_payload`, the verifier's purge check) | `m4-telemetry` (an early plan reading of FIRST-CUT §2.4 item 6) | the trait stays whole (R35) |
| spec 12 `audit_integrity_counts_as_policy_denied` | M4 (PLAN-v2 Appendix B) | the audit hold and the breaker are M2 code (R39) |

### 2.3 Kept at M2 although a draft moved them

SEC-LOCK-13 whole (R5); SEC-AUD-03 and SEC-AUD-04 (unsigned checkpoints, D3); vectors A6, A7, A10 and the
integration "A1–A7 by `PgAuditLog`" (R27); the `SessionUnavailable` row and its tests (R5); the `ended_cleanly` rule
and its two tests (R12); `outnode_strings_scrubbed_before_spill` and the `daromadar-tools::config` tests (R16).

## 3. Spec edits for the spec pull request

This merges `FIRST-CUT.md` §2.10 with the resolutions. These edits are 8e3d4c7 to ec86827 on `spec/m2-decisions`;
the check of §1.5 added a31ede6. Decision numbers are the next free ones in
`spec/m2-decisions` at c26070c. Specs 07, 08, 10 and 13 keep unnumbered decision lists; each gets one new bullet.

### Spec 05 (new decision 83)

1. §4.11 condition 0: `[providers.claude] resume` defaults to false until M2b and to true from M2b; `true` is a
   validation error until M2b (exit 78, names M2b). (R11)
2. §11: the M2 `routing.toml` template is claude-only and sets no `resume` key for claude (a comment says it is on
   from M2b); another provider id or kind is a validation error naming M6 until `m6-router`; `auth = "oauth_token"`
   is refused until M4 (PLAN-v2 S36). (FIRST-CUT §2.10, R11)
3. §12.3, §12.4: until `m6-router` a `Reroute` excludes the only provider and the next route is
   `NoEligibleProvider`; `hold` arrives with `m6-router`. (FIRST-CUT §2.3)
4. §14, §14.1, §14.4: interim paragraph: `init`'s terms step (spec 09 §9.6 steps 1 and 2, offline form), the
   printed login command of R1 with its exact text, re-acknowledgement by re-running `init`, and recovery after a
   logout (log in again, restart `serve`; the reconciler resolves `provider:{n}`). (R1, R19)
5. Tests: resume verdict split (condition 0 at M2, conditions 1 to 9 at M2b); the two new routing validation cases;
   resume argv and usage deltas at M2b; multi-provider Router and Failover rows at `m6-router`; profile-lock and
   terms cases through `providers login` at `m6-router`; live "real resume" at M2b; the `SessionUnavailable` case
   stays. (R5, R7, R11, §2)
6. Decision 83: records items 1 to 5, citing owner decisions 8 and 10.

### Spec 07 (one new bullet)

1. §9.2 and §9.4: `reload` (CLI, API, console, SIGHUP) arrives with `m4-policy`; until then SIGHUP follows spec 09
   §10's interim row. (R9)
2. §9.5: interim sentence of R8 (release boot refusal; `DevControlMacKey` in dev builds only). (R8)
3. §5.1 step 2 and §12.2: until `m4-policy` each soft threshold acts as a hard limit, at tool-call time and at turn
   start. (R29)
4. Tests: L2, V2 (sources other than `startup`) and V3's sealed-reload half at `m4-policy`; V3's unseal half at
   `m4-vault-wiring`; B2 at `m4-policy`; new `soft_threshold_acts_as_hard_until_m4_policy`. (§2, R29)
5. Decisions: one bullet recording items 1 to 4.

### Spec 08 (one new bullet)

1. §4 and §3.4: typed variants land with their first emitter; `EVENT_TYPES` is complete from M2. (R28)
2. §7 introduction and §7.4 step 4: from M2 the daemon creates unsigned checkpoints by §7.3 to §7.5 (writer, cadence,
   file line first, then the DB row and `audit.checkpoint_written`, the shutdown checkpoint, startup reconciliation);
   the outbox record of step 4 is written from `m4-telemetry`. (D3)
3. §7.5: basis 2 only from rows delivered from the creation-time outbox record; basis 3 only from lines appended at
   creation, never back-filled; checkpoints created before `m4-telemetry` are never signed and are reported
   `UNSIGNED_UNVERIFIABLE` once. (R3)
4. §8.1 to §8.3: K is empty and `--keys`, `--trust-key`, `--mirror-dir` exit 2 until `m4-telemetry`; a signed line
   before then is `CHECKPOINT_KEY_UNKNOWN`; `VerifyReport` gains `unsigned_anchor` and `db_only_tail`; the new text
   form; `UNSIGNED_CHECKPOINT` aggregated per chain; the cap never changes the exit code; the exit-12 rules of R2.
   (R2)
5. §8.4: the startup quick check arrives with `m4-telemetry`. (R3)
6. §8.5: a row for history written before signing exists: ADV-04a detected through the newest unsigned checkpoint;
   ADV-04b never. (R3)
7. §15: producers from `m4-telemetry`; §15.3: `stats rebuild` re-enqueues only signed `audit_checkpoints` rows. (R3)
8. §19: `audit.checkpoint_mirror_dir` is refused at config load until `m4-telemetry`. (R3)
9. Tests: vector placement (A6, A7, A10 at M2; A8, A9, A11 at `m4-telemetry`); the moves of §2; new tests
   `verify_unsigned_checkpoints_without_keys_exit_0`, `verify_signed_line_before_signing_is_key_unknown`,
   `unsigned_checkpoint_warning_aggregated` (M2) and `rebuild_skips_unsigned_checkpoints`,
   `mirror_never_backfilled`, `skipped_checkpoint_reported_once` (`m4-telemetry`). (R2, R3, R27)
10. Decisions: one bullet recording items 1 to 9, citing owner decision 9.

### Spec 09 (new decision 57)

1. §7.2: `POST /api/v1/runs/{id}/answer` and `POST /api/v1/runs/{id}/resume` exist from M2. (D4, R4)
2. §7.3: `RunDetail` gains `wait` and `notifications`. (R33)
3. §9.2: row 78 gains "a release build whose `policy.toml` is not the built-in `balanced`, until `m4-vault-wiring`"
   and "SIGHUP found a changed `policy.toml` or `routing.toml`, until `m4-policy` / `m6-router`"; row 12 for
   `audit verify` as R2 defines it. (R2, R8, R9)
4. §9.3: `answer`, `runs cancel` and `runs resume` at M2; flags of later milestones exit 2 naming their milestone
   (`ask --continue`, `--skill`, `--trust`, `--watch`, `--exit-on-wait`, a provider other than `claude`; `approve
   --run`, `--always`; `init --rotate-token`, `--checkpoint-mirror-dir`; `audit verify --keys`, `--trust-key`,
   `--mirror-dir`); the `runs show` next-step line. (FIRST-CUT §2.2, R2, R3, R4, R33)
5. §9.6: interim note: inside `init`, steps 1 and 2 run in their offline form; steps 3 to 7 arrive with
   `m6-router`. (R1)
6. §10: step 1 boot refusal (R8); step 2 message (R21); step 10 self-tests for `claude` only, after reading `claude
   auth status`; the SIGHUP row of R9.
7. Tests: 46o split; new cases for `runs resume`, the `RunDetail` fields and the refused flags.
8. Decision 57: records items 1 to 7, citing owner decisions 8 and 10.

### Spec 10 (one new bullet)

1. §6: the M2 steps: 1 (also `<data>/checkpoints/audit/`), 2 (the M2 templates; no mirror offer), 4, 5, 6, 10 and
   the interim 11; steps 3, 7, 8, 9, 12, 13 and 14 with their milestones (step 8, the first signed checkpoint, after
   `m4-vault-wiring`'s step 7). (FIRST-CUT §2.10, R1, R3)
2. §7.3: interim rows: the release boot refusal (vault-sealed row), the SIGHUP row, the `<data>/dev/` guard, the
   permissions message. (R8, R9, R10, R21)
3. §9.2: keys refused at load until their milestone: `mcp.sse_keep_alive` and `mcp.progress_interval` (M2b),
   `audit.checkpoint_mirror_dir` (`m4-telemetry`). (FIRST-CUT §2.3, R3)
4. Decisions: one bullet recording items 1 to 3.

### Spec 11 (new decision 64)

1. §2: M2 is the first cut (live quota about 14 Claude turns); new row M2b (depends on M2; runs beside M3b and M4;
   no owner gate; about 2 Claude turns); M5 and M6 also depend on `m2b-mcp`; diagram and schedule text. (FIRST-CUT
   §2.10)
2. §3.1: the `schema-snapshot` mechanism of R22.
3. §3.4 Deliverables: `daromadar-audit` unsigned checkpoints instead of "Checkpoints are deferred"; `daromadar-mcp`
   modern era and JSON only; `daromadar-tools` adds `ask_user`; `daromadar-providers` without vendor-session resume
   (condition 0, default false) and claude-only routing; `daromadar-policy` per O5 (Cedar, guardrails, `balanced`,
   compiler §6.1 to §6.4, `grants_for_decision` `AllowOnce` and `Deny`, budgets and the breaker; no reload; the soft
   threshold of R29); `daromadar-runtime` without the in-process path, continuation runs, owner notes, spans or
   outbox producers, with `RunService::resume`; `daromadar-console` adds the answer and resume routes and the
   `RunDetail` fields; `daromadar-cli` adds `answer`, `runs cancel`, `runs resume`; `daromadar-store-pg` all nine
   migrations with the `ControlStore` sub-traits of O4 (a); `daromadar-otel` only `OutboxRecord` and
   `AnalyticsTable`; the minimal `init` with the checkpoints directory and the interim step 11. (FIRST-CUT §2.10,
   O5, R1, R4, R29)
4. §3.4 scripted-drivers table: `ScriptedHarness` covers the MCP path only until `m6-router`.
5. §3.4 acceptance: new scenario F2 (a consistent SQL rewrite before an unsigned checkpoint: exit 9 naming it; a
   rewrite after it only: exit 0 with the tail reported) and G (an `ask_user` question answered across a daemon
   restart; a second `answer` exits 6; variants: the deadline passes first, `runs cancel` while waiting); A step 9
   and B step 11 "verify exits 0 with warnings only". (FIRST-CUT §2.2, R2)
6. §3.4 exit: fast, integration, red-team and live lists follow §2 of this file (C13 and C14 integration in; C16 and
   C19 out; the seven modern replays; 14 live turns).
7. §3.4 dev build guard: the `<data>/dev/` dimension. (R10)
8. New §3.4b M2b: entry M2 merged; branches `m2b-claude-resume` (spec 05 §4.11 conditions 1 to 9, `--resume` argv,
   `ResumeContext`, `prior_usage_snapshot`, PC-7 deltas, spec 12 §13's resume path, claude's default flipped to
   true; tests of §2 rows 19, 27 to 30, 35) and `m2b-mcp` (spec 16 §3.2 legacy era, §3.5 SSE, keep-alives, progress;
   the two config keys accepted; tests of §2 rows 7, 8, 36 to 41); no SEC row, so no `redteam.toml` entry and no
   `closed` label; M2b ends when both pull requests have merged; `m2b-mcp` lands before `m5-egress`, `m6-codex` and
   `m6-agy`. Probe consumers stay `M2` (all settled); xtask's label parser knows `M0`…`M8` and `mN-<branch>`, so a
   later probe that names M2b needs the parser changed first.
9. §3.6: `m4-vault-wiring` loses `ask_user` and `answer`, and replaces the release boot refusal by the sealed hold,
   `waiting_unseal` parking and `RunService::on_unsealed`; `m4-telemetry` gains signing from then on (R3), `keys.jsonl`,
   `--trust-key`, the mirror, the ClickHouse copy, the §8.4 quick check, purge, `audit acknowledge` with the tests of
   R13, the outbox producers, the store's outbox consumer side, the `stats rebuild` backfill (never of unsigned
   checkpoints) and the spans; `m4-policy` gains reload (also SIGHUP), soft-threshold approvals (ends R29) and C19;
   `m4-runtime` gains continuation runs and the parent taint source. (FIRST-CUT §2.10, R3, R13)
10. §3.7 to §3.9: `m5-egress` entry adds `m2b-mcp`; `m6-router` gains the in-process path, SEC-DSP-04, SEC-EFF-03
    (a), SEC-VND-02's login path, multi-provider routing, router hold, reload (ends R9's routing part) and failover,
    and its entry adds `m2b-mcp`; `m7-console` gains owner notes (runtime part as its own branch), `runs watch`,
    `ask --watch`, `notifications`; `m7-ops` gains SEC-CRD-02's doctor half. (FIRST-CUT §2.10, R6, R31)
11. §5.3: no new variable (R22); `DAROMADAR_IT_DATA_DIR` has no default (R25).
12. §10.2: M2 row "DSP-01 … 03, 05"; M6 row adds DSP-04; notes for the splits EFF-03 (a) at M6, VND-02 login path
    at M6, CRD-02 doctor half at M7, CRD-05 proxy half at M5. (D5, R6, R31, O7)
13. Tests (spec 11's own): the fixture-migration case of `schema-snapshot --check` uses R22's path. (R22)
14. Decision 64: records owner decisions 8, 9 and 10 (the cut, D3 (a), the bundle), M2b, the moves of §2, the new
    splits, and that no new integration variable is added.

### Spec 12 (new decision D-92)

1. §3.3: at M2 `RunService` has `start`, `cancel` and `resume`; `continue_conversation` and `on_unsealed` arrive
   with `m4-runtime` and `m4-vault-wiring`, `on_provider_available` with `m6-router` (a31ede6), `post_owner_note`
   with `m7-console`; until `m4-runtime` `create_run`
   takes only `taint_source = None`. (FIRST-CUT §2.3, R4, R15)
2. §10.2 and §17.5: C13 and C14 integration at M2; C16 at `m4-vault-wiring`; C19 at `m4-policy`. (D4, O7)
3. §13: replay only until M2b; the `ended_cleanly` rule applies from M2. (R11, R12)
4. §17.2: outbox records and spans from `m4-telemetry`. (FIRST-CUT §2.3)
5. §8.2: owner notes at `m7-console`.
6. Tests: placements of §2 (rows 12 to 27), the breaker tests at M2 (§2.2), the `live::real_cli_paused_turn` split.
   (R4, R7)
7. D-92: records items 1 to 6 and R30's wait table.

### Spec 13 (one new bullet)

1. Tests: `derived_run_inherits_taint` continuation and followup variants at `m4-runtime`; the outbox assertions of §2
   row 60 at `m4-telemetry`; `migrate_from_empty_matches_snapshot` writes the actual dump under `CARGO_TARGET_TMPDIR`.
   (R15, R22)
2. Decisions: one bullet recording item 1.

### Spec 14 (new decision 65)

1. INV-07, after "Login happens through `daromadar providers login <name>` …": "Until `m6-router` builds `providers
   login` (spec 11 §3.4), `daromadar init` takes the terms step of spec 05 §14.4 and records the acknowledgement
   offline (spec 09 §9.6 steps 1 and 2), creates the profile root and its `config/` directory (0700), and prints the
   vendor's own login command (spec 05 §14.1: `CLAUDE_CONFIG_DIR=<data>/providers/claude/config claude auth login
   --claudeai`, set for that one command) for the owner to run in their terminal. daromadar does not run it, does not
   read its output and reads nothing in the profile." (R1)
2. INV-14: control (2) reads "…or whose digest matches a ClickHouse or mirror copy written when the checkpoint was
   created (never one rebuilt or back-filled later)"; and a new sentence: "Checkpoints created before signing exists
   (until `m4-telemetry`, spec 11 §3.4) are never signed; history written then is protected against ADV-04a up to
   the newest checkpoint and never against ADV-04b." (R3)
3. INV-21, after the sealed-hold sentence: "Until `m4-vault-wiring` a release build has no vault: `serve` refuses to
   start (exit 78) when `policy.toml` compiles to another hash than the built-in `balanced`, which is stricter than
   the hold; with the built-in file it runs sealed as described. Dev builds (feature `dev-tools` only, never in a
   release build) use `DevControlMacKey`, a file key under `<data>/dev/`." (R8)
4. §10 SEC-CRD-08 pass criterion: the wording of R32. (R32)
5. Tests copy: M2 row without DSP-04; M6 row with DSP-04; notes for the splits EFF-03 (a), VND-02 login path,
   CRD-02 doctor half, CRD-05 proxy half. (D5, R6, R31, O7)
6. Decision 65: records items 1 to 5 and states that no invariant is weakened (each item restates a mechanism or
   tightens it).

### Spec 16 (new decision 69)

1. §3.1 and §3.2: until M2b only the modern era is served; a request classified Legacy gets HTTP 400 with JSON-RPC
   −32600 and is never dispatched. (R14)
2. §3.5: SSE response mode, keep-alives and progress at M2b; until then every result is JSON and the two config keys
   are refused. (FIRST-CUT §2.3)
3. §5.2 and §5.3: the M2 catalogue is rows 28 to 31 (`ask_user`, `notify_user`, `artifact_read`,
   `dev_effect_append`); a §5.3 changelog line for `ask_user` at M2; goldens are regenerated per milestone (PLAN-v2
   S33). (D4)
4. §10: every `[tools]` key parses and validates from M2. (R16)
5. §11: span S13 and its counters at `m4-telemetry`.
6. Tests: the moves of §2 (rows 36 to 46), the new `legacy_request_refused_400_32600`, the replay list of R14. (R14,
   R16)
7. Decision 69: records items 1 to 6.

### `xtask/redteam.toml`

1. SEC-DSP-04 `milestone = "M6"`; comments on SEC-EFF-03 ("case (a) extended at M6"), SEC-CRD-02 ("doctor half at
   M7"), SEC-CRD-05 ("proxy half at M5") and SEC-VND-02 ("`providers login` path extended at M6"). (D5, R6, R31,
   O7)

## 4. Owner questions

**OQ1.** May the live variants of the acceptance tests (A1, B1, D, `real_cli_paused_turn`, the `ask_user` round
trip, SEC-LOCK-12) run one after another in one database and in the logged-in `DAROMADAR_IT_DATA_DIR`, each asserting
only its own run's rows and `effects.log` lines, instead of a fresh database and an empty data directory per scenario?
- (a) **Recommended**: yes, one database and the one data dir, 14 Claude turns. An empty data dir cannot hold a
  logged-in profile without copying it, which INV-07 forbids, and one database runs the canary once.
- (b) The one data dir, but a fresh database per scenario: each scenario runs the canary again, about 19 Claude
  turns.
- (c) Keep step 1 literally: impossible for the live tests, so the live list would shrink to SEC-LOCK-12 and the
  canary.

Needed before P45' starts (W11). It changes the exit test of the live variants (G3) and was not in decision 10's
bundle. Until it is answered, P45' writes the live tests so that each works under every option (R23).

**OQ2.** Spec 14 INV-14 and spec 08 now say that audit history written before `m4-telemetry` is never protected
against ADV-04b (someone who can change both the database and `<data>/checkpoints/`), also after signing arrives,
and that `audit.checkpoint_mirror_dir` is refused until then. Do you accept this residual?
- (a) **Recommended**: accept it. Decisions 8 (the cut defers the mirror) and 9 (unsigned checkpoints, rebuilt rows
  never a signing basis) imply it, the history in question is the few weeks before `m4-telemetry`, and ADV-04a is
  still detected up to the newest checkpoint.
- (b) Allow the mirror at M2, so lines appended at creation give `m4-telemetry` a basis to sign those checkpoints
  (spec 08 §7.5 basis 3); about +0.3k lines in P30', P33' and P37'.

Needed before E4 merges. It concerns INV-14, so decision 10 sends it back to the owner, and at c26070c a configured
mirror would have given these checkpoints a signing basis.

**OQ3.** Which control-MAC key should a dev build use from `m4-vault-wiring` on (spec 07's new open question)?
- (a) **Recommended**: the vault's `K_ctl`, like a release build, with `DevControlMacKey` and
  `<data>/dev/control-mac.key` removed: dev builds then test the release key path and keep no plaintext key file.
- (b) Keep `DevControlMacKey` in dev builds: simpler scripted scenarios, but dev builds never exercise `K_ctl`.

Needed before `m4-vault-wiring` starts; nothing in M2 depends on it.

## 5. Plan impact

| package | adds | about (k lines, source / tests) |
|---|---|---|
| P02' | complete `EVENT_TYPES` (R28) | +0.05 / +0.05 |
| P12, P19' | soft threshold as hard limit (R29) | +0.05 / +0.1 |
| P15' | `[tools]` keys, scrub-before-spill test (R16) | +0.05 / +0.1 |
| P18' | `ended_cleanly` rule kept (R12) | +0.03 / +0.1 |
| P20', P24', P25' | `SessionUnavailable` kept (R5) | +0.03 / +0.1 |
| P22' | `RunService::resume` (R4) | +0.08 / +0.12 |
| P27' | resume route, `RunDetail.wait` and `notifications`, 46o half (R4, R33) | +0.1 / +0.15 |
| P28', P36' | legacy refusal test, modern rmcp replay (R14) | +0.02 / +0.1 |
| P30' | `<data>/dev/` guard, message, mirror key refusal (R3, R10, R21) | +0.03 / +0.08 |
| P31 | terms digest check, boot login read (R1, R19) | +0.03 / +0.05 |
| P32' | claude resume default and validation (R11) | +0.02 / +0.05 |
| P33' | two-level anchor, aggregated warning, empty K, exit rules (R2) | +0.15 / +0.25 |
| P34b | two breaker workflow tests (R4) | 0 / +0.2 |
| P37' | interim `init` step 11, SIGHUP rule (R1, R9) | +0.15 / +0.2 |
| P39' | `runs resume`, the `runs show` line (R4, R33) | +0.05 / +0.1 |
| P42' | `init` prompt and printing, `audit verify` flags (R1, R2) | +0.05 / +0.1 |
| P45' | live split, verify asserts (R2, R7) | 0 / +0.05 |

Total: about +0.9k source and +1.9k tests, so about 82.0k source and 91.5k tests, 173.5k in all (`FIRST-CUT.md`:
170.7k). The waves do not change: every addition sits in a package's own wave, and P25' on the runtime chain does
not grow. P37' grows to about 5.15k and P33' to about 5.0k; if P37' grows further during the build, its SIGHUP part
moves to P41' (W10).

The check of §1.5 adds: P03 +0.05 / +0.1 (R36), P07' +0.1 / +0.1 and P26 +0.05 / +0.05 and P33' +0.05 / +0.1 (R35),
P38' +0.05 / +0.05 (R36), P31 +0.05 / +0.35 (R38: the command text and the providers live module), P17' 0 / +0.05
(R39), P42' 0 / +0.1 (R37), P46' 0 / +0.1 (the scripted SIGHUP case). About +0.35k source and +1.0k tests: about
82.35k source and 92.5k tests, 174.85k in all. In PLAN-v3's package sizes no package passes 5.3k lines, and the waves
do not change; D1 moves into the close, after P45' and P46'.
