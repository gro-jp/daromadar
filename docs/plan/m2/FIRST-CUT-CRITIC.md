# Critique of the M2 first-cut proposal (FIRST-CUT.md)

Checked 2026-12-04 against:
- specs 05, 07, 08, 09, 11, 12, 14 and 16 in `/Volumes/data/wt/step-p-results`;
- `PLAN-v2.md` and `CRITIC-v2.md` in this folder;
- `xtask/redteam.toml` (51 M2 rows);
- the MCP fixtures under `crates/daromadar-mcp/testdata/probes/`.

Nothing in any repository was changed. Severity: **important** means fix it before the proposal goes to the owner.
**Minor** means a list or wording fix.

## 0. Verdict

| check | result |
|---|---|
| 1. No spec 14 invariant weakened | The recommended cut keeps a mechanism for every invariant its code touches (table in §1). Two places let a guarantee slip unless the proposal adds a rule. (a) The planned `stats rebuild` backfill would give cut-era checkpoints a ClickHouse signing basis that depends on the database (INV-14, §1.1). (b) Variant L has no connect authorizer (INV-17, INV-11, §1.5). Variant S falls short of INV-14's ADV-04a clause (§1.6). Two spec 14 statements describe mechanisms the cut changes, and §2.10 has no spec 14 entry for them: INV-07's login path and INV-21's sealed hold (§1.3, §1.4). |
| 2. Every moved exit test and SEC row listed | No. SEC-LOCK-13 (h) is broken by the `SessionUnavailable` deferral (§2.1). The SEC-EFF-03 (a) split is new, not inherited from PLAN-v2, and is missing from D5 (§2.2). The resume half of `live::real_cli_paused_turn` cannot run but is in the live close (§2.3). Several test names are unlisted (§2.4 to §2.9). "1 of 51 rows moved" understates this. |
| 3. The capability really works | The release path `ask` → turn → `ask_user` → `answer` → next turn → audit works on paper, with three blockers. The login command names the wrong directory (§1.3). `audit verify` exits 12, not 0, when unsigned checkpoints exist and there is no key file (§1.2). A tripped error breaker strands the run, because no resume command exists (§3.1). In the dev build, approval → effect → receipt traces through completely. |
| 4. Line counts consistent with PLAN-v2 | Yes. Recomputed from the package tables: PLAN-v2 84.85k + 92.0k = 176.85k (47 packages); the cut 81.1k + 89.6k = 170.7k (45 packages). Nits only (§4). |

## 1. Invariants

| inv | what the recommended cut keeps | verdict |
|---|---|---|
| 01–04 | No vault and no secrets in the cut. MCP and canary bearers are registered as ephemeral scrub patterns (P14', P41'). Three-pass scrubbing (P15'). With spans deferred there is no span sink to leak into. | not weakened |
| 05 | One `ToolDispatcher`, steps 1 to 9, `DispatchPermit`, `ToolRegistry::new` only in wiring (R12). Policy runs before execution and again before an approved intent (spec 12 §7.5). No API path exists until `m6-router`. | not weakened |
| 06 | Prompt-first init gate with rule 2 row 2, the gate closed before every signal, stop mapping, boot reaper, certification and the Sonnet canary (P24', P31). | not weakened |
| 07 | Argv denylist, environment allowlist, `TurnDir` that cannot read profiles, terms acknowledged in `init`. | mechanism changed, see §1.3 |
| 08 | Call id and digest binding, owner-only decisions, `AllowOnce` bound to the call id, decision MAC, one execution in `exec:{id}` (P13', P21'). | not weakened |
| 09 | Ledger, duplicate matrix, `AttemptGate`, receipts until delivery is proven, reconcilers, cancel fences (P11', P14', P17', P34a'). | not weakened |
| 10 | Store method and triggers keep taint growing only. No derived runs exist in the cut (continuation, followup and schedules are deferred), so the inheritance rule has no caller. | not weakened |
| 11, 16–18 | No tool of the recommended cut reads untrusted content or opens a connection. | n/a (variant L: §1.5) |
| 12 | Untrusted wrapping with fresh nonces, and the trust columns on questions and notifications (P15', P18', P10'). | not weakened |
| 13 | No memory in the cut. | n/a |
| 14 | Hash chain, `HeadTracker` hold, unsigned checkpoints per spec 08 §7.5, which matches INV-14's ADV-04a clause. A head-mismatch hold cannot be acknowledged until `m4-telemetry`; that fails closed. | gaps §1.1, §1.2 |
| 15 | Loopback listeners, the perimeter, per-turn bearers. Legacy-era requests get 400 (fails closed). | not weakened |
| 19 | Per-turn files are 0600. `<data>/checkpoints` now exists and is in the boot permission check. The exit-78 message still names `doctor --fix`, which arrives only at `m7-ops` (open since PLAN-v2). | not weakened |
| 20 | Hard budgets and the breaker are kept. A crossed soft threshold denies, which is stricter than the spec. | not weakened (usability: §3.1, §3.2) |
| 21 | `SealedControlMacKey` in release builds. The built-in `balanced` row is written with a NULL MAC (spec 07 §9.5). The boot refusal is stricter than the sealed hold. | text change, see §1.4 |
| 22 | `local-api.token` hash held in memory; `auth_mac` under `K_auth`. | not weakened |

### 1.1 Important: cut-era checkpoints must never be signed on a basis rebuilt from the database (INV-14)

The cut defers every outbox producer, so spec 08 §7.4 step 4's `audit_checkpoints` outbox record is never written.
When a checkpoint is created, no ClickHouse copy exists. FIRST-CUT §5 then plans two things:
- `stats rebuild` backfills `audit_checkpoints` written by the cut. Spec 08 §15.3 rebuilds those rows from PostgreSQL.
- §7.5 signs the cut's unsigned checkpoints "only with a basis (process memory, ClickHouse or mirror)".

A ClickHouse copy built from PostgreSQL months later is not independent of the database. Suppose an ADV-04b writer
rewrote the database tail and the unsigned file lines consistently during the cut era. The backfill then creates
ClickHouse rows that match the rewrite, and §7.5 basis 2 signs the rewritten history. INV-14's control (2) only holds
because the ClickHouse copy is written when the checkpoint is created. An outbox row that waits weeks in PostgreSQL
for `m4-telemetry`'s consumer would have the same weakness.

Fix: in the spec 08 change of §2.10, state that checkpoints created before `m4-telemetry` are never signed on a
ClickHouse basis. Either rebuilt rows are no basis, or `stats rebuild` skips them; they stay `UNSIGNED_UNVERIFIABLE`.

Also say plainly in §2.1 item 7 and §2.11 that history written by the cut never gains protection against ADV-04b. The
first signed checkpoint after the unseal at `m4-telemetry` anchors whatever the chain holds then (the residual of spec
08 §7.5). Item 7 currently reads as if signing later closes the gap.

### 1.2 Important: `audit verify` with unsigned checkpoints and no key file

Spec 08 §8.3 and spec 09 §9.2 give exit 12 when the "checkpoint directory or keys" are missing. PLAN-v2 S20 covers
only "no keys and no checkpoints anywhere → `NO_CHECKPOINT`, exit 0". The cut writes checkpoints but never a key file,
because `keys.jsonl` is created on the first unseal (spec 08 §7.2).

As written, `audit verify` exits 12 on every installation of the cut. That breaks:
- scenario A step 9 and scenario B step 11, which assert that verify exits 0;
- scenario F2, whose exit 9 then depends on which error takes precedence.

The anchor is a second problem. Spec 08 §8.2 step 8 anchors only on signed checkpoints. The report therefore says
"`NO_CHECKPOINT`, whole chain unanchored", although the unsigned checkpoints do detect ADV-04a rewrites through step
6. SEC-AUD-04's "reports unanchored tail length" then reports the whole chain.

Fix: widen S20 in the spec 08 change. With no key file and only unsigned checkpoints, verify gives `UNSIGNED_CHECKPOINT`
and `NO_CHECKPOINT` warnings and exits 0 unless there is an Error. Then pick one of two report forms, and say which one
the SEC-AUD-04 test asserts:
- report "anchored against a database-only writer through seq N (unsigned checkpoint #k)";
- or keep the whole-chain tail and document it.

### 1.3 Important: the Claude login command, and INV-07's text

§2.1 step 2 (copied from PLAN-v2 §8.4) says `CLAUDE_CONFIG_DIR=<data>/providers/claude claude`. Spec 05 §4.1 gives:
- the profile root `<data>/providers/claude/`;
- the environment variable `CLAUDE_CONFIG_DIR=<data>/providers/claude/config`.

A login into the root leaves the directory that daromadar spawns Claude with logged out, so every turn ends
`AuthRequired`. On macOS the Keychain entry is keyed to the wrong path as well.

The command is also wrong. Spec 05 §14.1 uses `claude auth login --claudeai`. A bare `claude` opens a full interactive
Claude Code session, with built-in tools, in the owner's current directory. That session can write settings, hooks or
MCP entries into the profile. The init gate and SEC-LOCK-12 would catch them, but only by leaving the provider
uncertified.

Fix:
- `init` creates `<data>/providers/claude/config` with mode 0700.
- `init` prints `CLAUDE_CONFIG_DIR=<data>/providers/claude/config claude auth login --claudeai`.
- Fix PLAN-v2 §8.4 step 2 the same way.

INV-07's statement says "Login happens through `daromadar providers login <name>`", which also prints the terms. O6 (a)
moves the terms step into `init` and the login into the owner's shell. That does not weaken the invariant: daromadar
still reads nothing in the profile, and the router still requires the acknowledgement. But spec 14 needs an interim
line, and §2.10 has no spec 14 entry for it.

### 1.4 Minor: INV-21 text, SIGHUP, and the dev build's key

- **INV-21 text.** The boot refusal is stricter than the sealed hold, but INV-21's statement describes the hold ("a
  sealed hold parks every run in `waiting_unseal`"). Add the interim to spec 14 INV-21 in the spec pull request, not
  only to spec 07 §9.5.
- **SIGHUP.** Spec 07 §9.2 lists SIGHUP as a reload trigger, and the cut defers reload. Say what SIGHUP does in the
  cut. One option is to log the event and ignore it. The other is to set the hold when the file's hash changed, so a
  tightening edit is not silently ignored.
- **Dev build.** `DevControlMacKey` is a file in `<data>/dev/`, which is weaker than INV-21 against ADV-04b. O3 (a)
  accepts that for dev builds. §2.1's dev-build paragraph should tell the owner to use a separate data directory and
  database. Otherwise dev-MAC'd grants and approvals sit in the release database, verify `Invalid` at
  `m4-vault-wiring` and raise `control.mac_invalid`.

### 1.5 Important (variant L): no connect authorizer

Two specs make the authorizer part of every `http_request`:
- Spec 06 §7.1 step 5: `HttpClient` calls `ConnectAuthorizer::authorize` for each dial candidate.
- Spec 12 §17.4: `RuntimeConnectAuthorizer` (`daromadar-runtime`, module `egress_auth`) builds the `egress_connect`
  evaluation, calls `PolicyEngine::evaluate_connection`, and on Ask opens an `egress` approval card.

Packages L1 to L6 contain none of these:
- `egress_auth`;
- `evaluate_connection`;
- the `egress_connect` action with `bal-egress` for the `daemon_tool` source;
- the `EgressSink` for egress events;
- the egress card store path (PLAN-v2 Appendix A defers those cases to `m5-egress`).

A stub that always allows would weaken INV-17 ("every connection … is policy-evaluated") and drop guardrail forbids at
connect time. Add a package with the runtime `egress_auth` and the policy's `evaluate_connection`, where Ask either
counts as Deny or builds the card path, and size it.

Smaller points in variant L:
- The schema field to drop is `vault_auth`, not `vault_handle`.
- `url` carries `format: "uri"`, which the PR-16-08 cautious side removes from published schemas until the probe passes
  (spec 16 §5.3).
- "Egress outbox rows" contradicts "every outbox producer deferred". Egress rows also cannot be rebuilt later (spec 08
  §15.3).
- Tainted runs become reachable for the first time. SEC-INJ-02 and SEC-INJ-03 (an untrusted `ask_user` or
  `notify_user` labelled in the CLI) belong in the rows variant L pulls in.

### 1.6 Important (variant S): INV-14 for a database-only writer

INV-14 says a database-only writer (ADV-04a) is "detected up to the newest checkpoint, signed or unsigned". Variant S
writes no checkpoints, so a consistent rewrite is never detected. That follows spec 11's sentence, which FIRST-CUT §1.3
itself calls a disagreement with spec 08 §7.5. Under the hard rule, variant S needs one of two changes:
- a spec 14 edit first;
- or keeping unsigned checkpoints (about 2.2k lines back).

§3 should say this.

## 2. Moved exit tests and SEC rows

### 2.1 Important: SEC-LOCK-13 (h) needs `SessionUnavailable` → `RetryReplay`

§2.4 item 4 moves "`SessionUnavailable` → `RetryReplay`" to M2b. SEC-LOCK-13 case (h) is "an error `result` before
init: missing resume session, logged out, other". Its pass criterion is `SessionUnavailable`, `AuthRequired`,
`ProcessFailed`, and "only `SessionUnavailable` is retried on it in the turn, once, with `Replay`".

Three spec 12 tests assert this, and P25' keeps them: `error_result_before_init_retries_replay`,
`no_same_provider_retry_before_init_passed` and `error_table_covers_every_spec05_class`. §2.5 also keeps LOCK-13
whole.

Recommended fix: keep the `SessionUnavailable` row of spec 12 §9.1's error table and the parser mapping at M2. They need
no resume code, and a fixture drives them. Move only the Resume-path tests. The alternative is to list a LOCK-13 (h)
split under D5.

### 2.2 Important: the SEC-EFF-03 (a) split is new

§2.5 calls the API-loop split of EFF-03 "unchanged from PLAN-v2". It is not:
- spec 11 §10.2 places EFF-03 whole at M2 ("keeps its place");
- PLAN-v2 §12.3 lists no split;
- PLAN-v2's O7 asked only about CRD-02 and CRD-05.

The split follows from this cut's deferral of `ToolExposure::InProcess`, so it is new. Add it to D5, to the §2.10 change
of spec 11 §10.2, and to the `redteam.toml` note. The §0 summary then reads "1 row moved, 1 new split, 2 PLAN-v2
splits".

### 2.3 Important: `live::real_cli_paused_turn` asserts a resume

Spec 12 Tests says this live test measures "that a resume after approval works (records fixtures for spec 05)". With
`resume = false` that half cannot run, yet the test is in §2.9's live close (2 turns). Either list its resume half as
moving to M2b, beside spec 05's live "real resume", or keep resume.

### 2.4 Minor: name the sessions tests, and change claude's default

PLAN-v2 Appendix B put the whole sessions suite at M2 (P18). §2.4 item 4 names the moved tests only loosely ("the
`ended_cleanly` rule").

These should move to M2b:
- `resume_context_fields`
- `resume_failure_falls_back_to_replay`
- `resume_passes_prior_usage_snapshot`
- `resume_failure_new_attempt_mode_replay`
- `resume_switch_default_claude_only`
- the two `ended_cleanly_*` tests, unless §2.5's fix keeps them

These stay at M2:
- `end_turn_writes_run_vendor_session`
- `no_vendor_session_replays_without_verdict`

`resume_switch_default_claude_only` asserts that claude's default is `true`. §2.10 changes only the template. A
`routing.toml` without the key would therefore resume, by spec 05 §4.11's default, and then exit 78 under §2.3. Change
claude's default to `false` until M2b (spec 05 §4.11 condition 0 and B16), not just the template.

### 2.5 Minor: `ended_cleanly` stored without its rule

§2.3 keeps storing `ended_cleanly` and the vendor session ids. Meanwhile the runtime rule that clears the flag moves to
M2b (spec 12 §13: outcome, attempt 1, no interrupt). A run that crosses the M2b upgrade could then resume a session
from an interrupted or crash-recovered attempt.

Either keep the rule and its two tests (they are part of `end_turn`), or store `ended_cleanly = false` until M2b. The
harness's own refusal and foreign-user-line rule stays in P20' and P24', so SEC-INJ-11 is not affected.

### 2.6 Minor: the acknowledge tests

§2.3 moves `audit acknowledge` to `m4-telemetry`, but §2.4 does not list the tests that PLAN-v2 placed at M2:
- spec 12's `acknowledged_mismatch_reenables_effects` (P22);
- the `HeadTracker` acknowledge cases behind `AckError` (P07).

Spec 11's `m4-telemetry` exit already contains the acknowledge scenario, so this is a list fix.

### 2.7 Minor: legacy and SSE halves under other names

Item 2 takes every test named `legacy_*`. These tests have a legacy or SSE half under another name:
- `claude_result_has_no_structured_content` (runs in both eras);
- `rmcp_handler_cancel_never_reaches_cancel_signal` (a legacy disconnect);
- `modern_disconnect_cancels` (an SSE call).

PLAN-v2 P36 also replayed `testdata/probes/rmcp-3.12.0` (PR-16-06). Its `selftest.jsonl` and `server.jsonl` open with
legacy `initialize` calls at 2025-06-18 and 2025-11-25 and include a `notifications/progress`. The cut neither keeps nor
moves that replay. List each of these. The seven modern `claude-2.1.332` sequences are correct: 9 files minus
`v1-initialize` and `sse-90s`.

### 2.8 Minor: `derived_run_inherits_taint`, followup variant

PLAN-v2 Appendix A ran this case at M2 for "continuation and followup origins". Item 9 moves only the continuation
variant. With no parent taint source in `create_run` (P09'), the followup variant moves too, to `m4-runtime`.

### 2.9 Minor: CRITIC-v2 §2.2 is still open

These tests are still neither placed nor deferred:
- `call_digest_url_normalised_host_and_port` (variant L needs it);
- `rebind_with_changed_document_id_gives_binding_changed`;
- `outnode_strings_scrubbed_before_spill`;
- `disabled_groups_removed_order_kept`;
- the `daromadar-tools::config` half of the configuration list.

P17' cites §2.2, but places only the store-backed ones.

## 3. Capability trace

**Release build:**

| step | owner-facing action → components | spec | packages | status |
|---|---|---|---|---|
| 1 | `init`: directories, templates, roles, migrations, workspace and owner, `auth-mac.key`, `local-api.token` and its row, terms, `<data>/checkpoints/audit/` | 11 §3.4, 10 §6 | P37', P42' | works; add the profile directory (§1.3) |
| 2 | owner logs Claude in | 05 §4.1, §14.1 | — | **broken as written** (§1.3) |
| 3 | `serve`: permissions, schema, Claude version, canary when due; reconcile, then reaper, then MCP | 09 §10, 05 §4.10 | P37', P41', P31 | works |
| 4 | `ask` → `POST /runs` → `RunService::start` → `create_run` → `agent_run` | 12 §3, §9.1 | P39', P27', P25' | works |
| 5 | turn: claude-only route, reservation, `begin_turn`, bearer, spawn, prompt, init gate | 12 §4.2, 05 §4.4, §5.5 | P32', P23', P24' | works; full replay every turn |
| 6 | `tools/call` → perimeter → dispatcher steps 1 to 9 → Allow by `bal-local-read` | 16 §2.3, 12 §6.2, 07 §7.2 | P28', P36', P17' | works |
| 7 | `ask_user` → `record_question` (`done` and pause in one transaction) → QUESTION_SENT → pause → `end_turn` `AskedUser` | 12 §8.1 | P15', P22', P23' | works; questions need no `K_ctl` |
| 8 | `runs show` → `open_question`; `answer <run-id> <text>` → `POST /runs/{id}/answer` → resolves `answer:{q}` | 09 §9.3, §7 | P27', P39', P22' | works |
| 9 | next turn: replay with the answer and receipts → final text → `completed` | 12 §11.5, §9.1 | P18', P25' | works; token cap §3.2 |
| 10 | daemon killed: reconcilers, rows C1 to C14 | 12 §10 | P34a', P34b, P46' | works |
| 11 | audit chain, unsigned checkpoints, `audit verify` | 08 §6 to §8 | P26, P33', P37' | **exits 12 as written** (§1.2) |
| — | approval → effect | 07 §9.5, 12 §7.3 | — | nothing asks; `approve --once` exits 8; `--deny` works |

**Dev build** (`dev_effect_append`, `DevControlMacKey`, test policy with `@ask` on `dev_effect`): Ask → inline wait →
`approve --once` (decision MAC, `AllowOnce` grant) → re-check → `executing` → handler appends to `effects.log` →
`done` → receipt in the next turn → audit events. This works, and covers A1, A3, B and D with the real `claude`.

Verified claims:
- **No Allow in release builds.** A release build cannot grant an Allow (spec 07 §9.5; spec 12 §7.3 step 2; spec 09
  §9.2 exit 8), and a Deny needs no MAC.
- **Nothing asks.** `bal-local-read` covers `interact` and `artifact_read` (spec 07 §7.2).
- **Sealed release has a policy.** The built-in row is recorded with a NULL MAC (spec 07 §9.5).
- **Modern era only is safe for Claude 2.1.332.** PR-16-01 saw 13 of 13 calls in the modern era. Legacy happens only
  with `MCP_SDK_GENERATION=v1` (PR-16-01b), which the environment allowlist never passes.
- **The spec 11 / spec 08 disagreement and SEC-CRD-08's wording are real problems.**
- **SEC-AUD-03 works with unsigned checkpoints**, because spec 08 §8.2 step 6 checks `entry_hash` for unsigned lines
  too.
- **`http_request` is the cheapest outward tool.** Memory needs the M3 engines, schedules and the vault need `K_ctl`,
  and browser and workspace tools need the sandbox (spec 16 §5.2).

### 3.1 Important: a tripped breaker strands the run

The cut keeps the consecutive-error breaker and the unknown-usage limit (PLAN-v2 O5; spec 07 §12.6 and §12.4). When
either trips, spec 12 §9.1 parks the run in `waiting_user` on `resume:{n}` until `RunService::resume` is called. The cut
has:
- no `runs resume` command;
- no `POST /runs/{id}/resume` endpoint (spec 09);
- and PLAN-v2 Appendix B defers `breaker_open_waits_for_resume` to `m4-policy`.

So three `invalid_arguments` results in a row strand the run. `answer` exits 6 (`no_open_question`), and only `runs
cancel` ends the run. That is half-built. Fix it one of two ways:
- add the small resume path: CLI command, endpoint, `RunService::resume`, `reset_error_breaker`, and the test;
- or define an interim rule, for example a tripped breaker ends the run `BudgetDenied` as the soft threshold does, and
  list the moved test.

### 3.2 Minor: a fixed 200,000-token cap per run

Two rules combine into one fact:
- a crossed soft threshold denies (§2.3);
- release `serve` refuses any `policy.toml` other than the built-in `balanced` (§2.1).

So in a release build the owner cannot raise or remove `soft_run_tokens`: every run ends at 200,000 charged tokens.
Replay on every turn re-charges the transcript as uncached input or cache writes whenever the prompt cache misses (spec
07 §12.4; cache reads are not charged). Long `ask_user` exchanges with slow answers reach the cap sooner. How many
turns that is has not been measured. Say this in §2.1 and §2.11 as one fact.

### 3.3 Minor: "outcome unknown" does not occur in a release build

§2.1 item 6 says an interrupted call "shows as 'outcome unknown' and is never repeated by itself". No release tool is
an Effect:
- `notify_user` ends `failed(interrupted_idempotent)`;
- `ask_user` and `artifact_read` end `failed(interrupted)` (spec 12 §10.1, INV-09).

"Outcome unknown" appears only in a dev build, with `dev_effect_append`. Reword item 6.

### 3.4 Minor: recovering from a logout or a changed quote set

**Logout.** A logout or an expired login parks runs on `provider:{n}` (`WaitForLogin`). The wake-up is the refresh that
`providers login` calls (spec 05 §14.4, `POST /api/v1/providers/{id}/refresh`), and that arrives with `m6-router`. Say
what the owner does until then: log in again and restart `serve`. Then make sure boot reads `claude auth status` and
calls `on_provider_available`.

**Changed quote set.** A changed quote set makes the provider `TermsNotAcknowledged`, and `providers terms --accept`
also arrives only at M6. Say whether running `init --accept-terms claude` again re-acknowledges a changed digest.

## 4. Line counts

| | source | tests | total |
|---|---|---|---|
| PLAN-v2, sum of the 47 package entries | 84.85k | 92.0k | 176.85k |
| the cut, sum of the 45 package rows of §2.6 | 81.1k | 89.6k | 170.7k (claimed 81.1k / 89.6k / 170.7k) |
| removed / added (merged packages compared as pairs) | | | −12.1k / +5.95k (claimed about 12k / 5.5k) |
| variant L | 87.2k | 99.6k | 186.8k (claimed 87k / 100k / 187k) |

Structural checks:
- The wave sums of §2.7 match the package rows within 0.05k.
- P41' depends on exactly 38 packages. W0 to W9 hold those 38 plus P39' and P40', so the capacity argument holds.
- Every package's inputs land in an earlier wave; P06 lands after P05' and P07' in its own wave. The CRITIC-v2
  reorderings are applied.

Nits:
- P06 is not primed, but its size changes from 4.0k / 0.8k to 3.9k / 0.8k.
- The §0 row "realistic waves" gives variant S 12. That contradicts §3, which uses the same 45 packages, the same chain
  and "capacity, not size, sets the length". With one slip, variant S needs 13 waves, as the recommended cut does.
- Variant L adds SSE back at +0.6k / +0.9k. That equals the whole P36 reduction (−0.6k / −0.8k), which also removed the
  legacy era. Either the legacy era costs nothing, or the SSE figure is high. M2b's 1.4k / 2.2k uses the same split.

## 5. Fixes before the proposal goes to the owner, in order

1. §1.3: fix the login command and directory; `init` creates the profile directory; add an interim line to spec 14
   INV-07.
2. §1.2: define the verify exit code and anchor with unsigned checkpoints and no key file (spec 08 §8.2 step 8 and
   §8.3; widen S20).
3. §1.1: no ClickHouse signing basis from `stats rebuild` for cut-era checkpoints; state the ADV-04b gap in §2.1 and
   §2.11.
4. §3.1: add `runs resume`, or define the interim rule for a tripped breaker and the unknown-usage limit.
5. §2.1: keep `SessionUnavailable` → `RetryReplay` at M2, so SEC-LOCK-13 stays whole.
6. §2.2: add the SEC-EFF-03 (a) split to D5 and to the spec 11 §10.2 change.
7. §2.3: list the resume half of `real_cli_paused_turn` as moving; adjust the live budget.
8. §2.4 and §2.5: make claude's resume default `false` until M2b; name the moved sessions tests; handle `ended_cleanly`.
9. §1.4: interim line in spec 14 INV-21; say what SIGHUP does; a separate data directory for dev builds.
10. §1.5 and §1.6: add the connect-authorizer package to variant L and correct its schema notes; state variant S's
    INV-14 shortfall.
11. The minor list items (§2.6 to §2.9, §3.2 to §3.4) and the §4 nits.
