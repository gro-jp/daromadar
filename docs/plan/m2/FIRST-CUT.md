# M2 first cut: proposal

Written 2026-12-04 for the owner, who asked for a smaller first cut of M2 that they can install and use soon.

Sources: specs 00, 05, 07, 08, 09, 11, 12, 14 and 16 from `/Volumes/data/wt/step-p-results` (HEAD c26070c), the
other specs from `main` (5b59edf), `PLAN-v2.md` and `CRITIC-v2.md` in this folder, `xtask/redteam.toml` (51 M2 rows)
and three independent cut proposals (called P1 "safe ask slice", P2 "M2-lean" and P3 "M2-U" below). Nothing in any
repository was changed. Sizes are PLAN-v2's package sizes minus the parts deferred, plus the parts added; they are
estimates, about ±15 % for the recommended cut and ±30 % for the new work of variant L.

## 0. Summary

| | recommended cut | variant S (smaller) | variant L (larger) |
|---|---|---|---|
| idea | PLAN-v2 reordered per CRITIC-v2, the parts nobody can use yet deferred, `ask_user` and unsigned audit checkpoints added | the recommended cut without `ask_user`, without checkpoints and without the inline approval wait | the recommended cut plus web reading with `http_request` |
| lines | about 171k (81k code, 90k tests) | about 164k (78k, 86k) | about 187k (87k, 100k) |
| PLAN-v2 for comparison | 177k (85k, 92k) | | |
| packages | 45, plus F1 if needed | 45 (several smaller) | 50 |
| build waves on 4 slots | 12 (W0 to W11), then the close | 12 (11 only with zero-slack packing) | 13 |
| realistic waves (one slip each) | 13 | 12 | 14 to 15 |
| calendar | about 2 to 3 weeks (§2.9) | about the same; at most half a day shorter | about 1 day longer |
| SEC rows moved out of M2 | 1 of 51 (SEC-DSP-04) | 3 (plus 2 split) | 1; 8 rows and half of SEC-EGR-07 pulled in from M4 and M5 |
| Claude tools in a release build | `ask_user`, `notify_user`, `artifact_read` | `notify_user`, `artifact_read` | the same three plus `http_request` |
| approvals in a release build | none can be granted; nothing asks | the same | `http_request` writes and new hosts after taint ask, and can only be denied |

The plain answer:
- Your list (`ask` with Claude, MCP tools only, one dispatcher, owner approval, at most once across crashes, a
  tamper-evident audit chain, `runs`, PostgreSQL, macOS and Linux) is the core of M2. It is about 95 % of PLAN-v2.
  A cut that keeps all of it cannot be much smaller without weakening an invariant.
- The calendar is set by the runtime dependency chain and by 4 build slots, not by scope. Every cut needs 11 to 13
  build waves. Cutting 13 % more (all approvals) would save under one wave.
- In a release build, no approval can be granted before `m4-vault-wiring`: an Allow decision needs the control-MAC key
  `K_ctl` from the vault (spec 14 INV-21). `daromadar approve --once` exits 8 there. Only `--deny` works.
- No tool of the spec 16 catalogue that acts on the outside world fits without the vault (M4) or the sandbox (M5).
  The first cut is a governed, audited, crash-safe Claude assistant that works from its own knowledge and from what
  you paste in, and that can ask you questions. The approval path is built and proven, but you see it work only in a
  dev build, on the dev-only tool `dev_effect_append`.
- The cheapest real tool beyond that is `http_request` for reading web pages (variant L). It needs the egress
  `HttpClient` (part of `m5-egress`, not the sandbox) and the taint step-up (part of `m4-policy`, not the vault).

Recommendation: the recommended cut, named M2, closed by the pull request `M2: end-to-end slice`. Then a small M2b
(Claude session resume, the legacy MCP era and SSE responses), run beside M3b and M4. Variant L is the right next
step if you want web reading before M4 and M5; it can also follow the cut as its own milestone.

## 1. What the owner asked for, and what the specs force

### 1.1 The requirement list

1. Install and run `daromadar ask "<task>"` on the owner's Claude subscription (`claude` 2.1.332 certified, Sonnet as
   the canary model).
2. Claude has daromadar's MCP tools only (INV-06 init gate, INV-07 no vendor credentials).
3. Every side effect passes the one dispatcher (INV-05), with owner approval through `daromadar approve` (INV-08).
4. At most once across crashes; an unknown outcome is never retried (INV-09).
5. A tamper-evident audit chain and `daromadar audit verify` (INV-14).
6. `daromadar runs`.
7. PostgreSQL; macOS and Linux.

### 1.2 Facts that shape every cut

- **INV-21.** Grants, approval decisions and policy versions carry a MAC under `K_ctl`, which comes only from the
  unsealed vault. While sealed, an Allow decision is refused (spec 09 §7.2, exit 8), a grant is never a candidate,
  and a `policy.toml` that differs from the built-in `balanced` sets the sealed hold (spec 07 §9.5). A release build
  without the vault is sealed for good. A file key in `<data>` for release builds (PLAN-v2 O3 (b)) would weaken
  INV-21 against a writer of the database and `<data>` (ADV-04b), so no cut uses it. Dev builds use
  `DevControlMacKey` (O3 (a)).
- **Nothing asks in a release build.** Under `balanced`, `ask_user`, `notify_user` (action `interact`) and
  `artifact_read` are allowed by `bal-local-read`. `dev_effect_append` is compiled only with `dev-tools`.
- **Real tools.** Walking the spec 16 §5.2 catalogue:

  | rows | tools | what they need |
  |---|---|---|
  | 1 to 4 | `memory_*` | M3b adapters and `m4-memory` (Allow, no vault) |
  | 5 | `vault_list_handles` | the vault |
  | 6 | `http_request` | the egress `HttpClient` (INV-17, `m5-egress`) and the taint step-up (INV-11, `m4-policy`). Without them a tainted run could reach any host. Without the vault its asks can only be denied |
  | 7 to 17 | `browser_*` | the M5 sandbox and browser |
  | 18 to 24 | `workspace_*` | the M5 sandbox |
  | 25 to 27 | `schedule_*` | schedule rows MAC'd under `K_ctl` (the vault), zaamin cron; `schedule_manage` asks under `balanced` |
  | 28 | `ask_user` | nothing new: its runtime path is already in M2 (P10, P22, P25) |
  | 29, 30 | `notify_user`, `artifact_read` | already in M2 |
  | 31 | `dev_effect_append` | dev builds only |

  A host-file or shell tool outside the catalogue is not an option. It would bypass the sandbox, let the model read
  `<data>/local-api.token`, the bearer that decides approvals without a password (spec 14 R-20, D8), and need a
  spec 16 change.
- **The calendar is chain-bound.** The runtime chain is P06 → mem store → dispatcher core → dispatcher pipeline →
  approvals, questions and turn attempt → workflow → recovery → daemon wiring → acceptance. That is 10 waves at
  least. The daemon wiring package needs about 38 packages before it, which is 10 waves of 4 slots. Removing scope
  that is not on the chain changes the wave count by at most one.

### 1.3 Spec disagreements to report (CLAUDE.md §7)

1. Spec 11 §3.4 says "Checkpoints are deferred (no vault until M4), exactly as when sealed". Spec 08 §7.5 says that
   while the vault is sealed, "checkpoints are still created and written unsigned, both to the file and to the DB".
   The two halves of spec 11's sentence disagree with each other through spec 08. The recommended cut follows spec 08:
   unsigned checkpoints at M2, signing at `m4-telemetry`. Decision D3 in §6.
2. SEC-CRD-08 (M7) says an approval decision through `local-api.token` "succeeds" while sealed. INV-21 and spec 09
   §7.2 allow only a deny while sealed. Not blocking for the cut, which follows INV-21. To be worded at M7.

## 2. Recommended cut

### 2.1 What the owner can do

**Release build** (from the release workflow after the merge, or built from source; macOS arm64 or x86_64, Linux
x86_64 or aarch64; PostgreSQL 16 or later):

1. `daromadar init [--db-admin-url <url>] [--accept-terms claude]` creates the directories (0700), the templates
   (`daromadar.toml`, `policy.toml` = `balanced`, a claude-only `routing.toml`), the roles and database, the
   migrations, the workspace and owner, `<data>/auth-mac.key`, `local-api.token` with its row, and
   `<data>/checkpoints/audit/`. It shows the Claude terms text and records your acknowledgement (O6 (a)).
2. You log Claude in once, into daromadar's own profile, with a per-command
   `CLAUDE_CONFIG_DIR=<data>/providers/claude claude`. daromadar never reads that profile (INV-07).
3. `daromadar serve` runs in a terminal (no service install until `m7-ops`). At start it checks permissions and the
   schema, checks the `claude` version, and runs one Sonnet canary turn when one is due.
4. `daromadar ask "<task>"` (or `ask -` to read the task from stdin) prints a run id. Claude has no built-in tools: no
   files, no shell, no web. It has exactly three daromadar tools:
   - `ask_user`: Claude asks you a question and ends its turn. `daromadar runs show <run>` shows the question and the
     command to answer; `daromadar answer <run> "<text>"` starts the next turn with your answer.
   - `notify_user`: a note from Claude, shown by `runs show`.
   - `artifact_read`: reads the rest of a long result. No tool in the cut returns one, so it is idle in practice.
5. `daromadar runs list`, `runs show <run> [--transcript|--ledger|--usage]` and `runs cancel <run>`. There is no live
   watch: you run `runs show` again to see progress.
6. Kill the daemon at any time, even with `kill -9`, and start it again. Runs continue. A call that was interrupted
   shows as "outcome unknown" and is never repeated by itself.
7. `daromadar audit verify` runs offline. It finds an edited, inserted or deleted audit row. Because the cut writes
   unsigned checkpoints to `<data>/checkpoints/audit/`, it also finds a consistent rewrite of the chain by someone who
   can write only the database (ADV-04a), up to the newest checkpoint. It does not protect against someone who can
   also write `<data>/checkpoints/` (ADV-04b) until signing arrives at `m4-telemetry`; the report says so.
8. `daromadar db migrate [--status]`.

Good uses: drafting, rewriting, explaining, planning, reviewing text or code you paste in, and longer tasks where
Claude asks you before it decides.

**What protects each run:** the init gate (only daromadar's tools exist), the one dispatcher and its call ledger,
Cedar policy that fails closed, loopback-only listeners with per-turn bearers, authentication anchored in
`local-api.token` and `auth-mac.key`, taint bookkeeping, untrusted wrapping and output scrubbing, the hard budgets of
`balanced` (500,000 tokens and 30 turns per run), and the audit chain.

**Approvals in a release build:** nothing asks. `daromadar approve <id> --once` would exit 8 (vault sealed);
`--deny` works. `policy.toml` must stay the built-in `balanced`: `serve` refuses to start (exit 78, naming the file
and `m4-vault-wiring`) if it compiles to another policy, because a sealed daemon could not activate it.

**Quota:** each `ask` uses at least one Claude turn. Every turn replays the transcript into a fresh Claude session
(vendor session resume comes with M2b), which uses more input tokens on multi-turn runs. A quota hit parks the run
until the reset (`waiting_quota`); there is no other provider to fall back to.

**Dev build** (`cargo build --features dev-tools`, `[dev] tools = true`, a permanent "development build" notice,
`DevControlMacKey` under `<data>/dev/`): adds `dev_effect_append`, which appends one line to
`<data>/dev/effects.log`, and a test policy that asks for it. With it you can watch the whole approval path with the
real Claude: PENDING_APPROVAL, `approve --once` bound to the call digest, one execution in `exec:{id}`, the receipt in
the next turn, approval inside the 20 s inline wait, deny with feedback, and a kill between effect and receipt that
ends "outcome unknown" and is never retried. This shows the guarantees; it is not a useful action.

**Not possible yet:** files, shell, web, memory across runs, schedules, secrets, `codex`, `agy`, API models,
follow-up runs (`ask --continue`), the console pages, `runs watch`, `notifications`, `doctor`, backups.

### 2.2 Kept (built and tested in the cut)

- **CLI:** `init` (spec 11 §3.4's minimal step engine plus the Claude terms step and the checkpoints directory),
  `db migrate [--status]`, `serve [--check]`, `ask` (with `-`), `answer` (pulled forward), `approve <id>
  --once|--deny <feedback>` (`--run` and `--always` exit 2 naming `m4-policy`), `runs list|show|cancel`,
  `audit verify`; the dev binary `daromadar-scripted-cli`. Flags of later milestones (`--continue`, `--skill`,
  `--trust`, `--watch`, `--exit-on-wait`, a provider other than `claude`) exit 2 naming their milestone.
- **INV-05:** one `ToolDispatcher`, spec 12 §6.2 steps 1 to 9; `DispatchPermit`; `ToolRegistry::new` only in the
  daemon wiring (R12); policy before execution and again before an approved intent (§7.5).
- **INV-06, INV-07:** Claude argv, env and files; the prompt-first init gate with rule 2 row 2 as decided (spec 05
  decision 72); stop mapping; boot reaper; the gate closed before every stop signal; certification and the Sonnet
  canary (O6 (a)); the vendor profile never read.
- **INV-08, INV-21:** approvals of kind `tool`, the inline wait (`inline_wait = "20s"` stays the default), the
  post-turn park, `exec:{id}` through `step_at_most_once`, `AllowOnce` grants bound to call id and digest, the
  approval-decision MAC, `reevaluate_for_execution`; `SealedControlMacKey` in release builds, `DevControlMacKey` in
  dev builds.
- **INV-09:** the call ledger with the full transition table, the Claude duplicate matrix, `AttemptGate` checks,
  receipts until delivery is proven, the crash seam with all its M2 call sites, startup and periodic reconcilers,
  orphan repair, run cancel with its fences.
- **INV-10, INV-12:** taint only grows (store and triggers); untrusted wrapping with fresh nonces; three-pass
  scrubbing with the `tijori-core` scrubber; spill to artifacts at 45 000 characters (cautious side of PC-9).
- **INV-14:** hash chain, `HeadTracker` with the Effect hold, `MemAuditLog` and `PgAuditLog`, the offline verifier,
  and **unsigned checkpoints** per spec 08 §7.3 to §7.5 (cadence, the file line first, then `audit_checkpoints` and
  `audit.checkpoint_written`, a checkpoint at clean shutdown, startup reconciliation of file lines).
- **INV-15, INV-22:** loopback-only MCP and API listeners, the Host and Origin perimeter, per-turn bearers, canary
  bearers, `local-api.token` checked in memory, `auth_mac` under `K_auth`.
- **MCP:** the modern era (2026-07-28), which `claude` 2.1.332 uses by default (PR-16-01); JSON responses; replays of
  the seven modern `claude-2.1.332` request sequences.
- **Policy:** Cedar schema and engine (fail closed), guardrails, `balanced`, the `policy.toml` compiler of spec 07
  §6.1 to §6.4, `grants_for_decision` (`AllowOnce`, `Deny`), `summarize`, `deny_text`, the sealed hold; budgets with
  reservations, the hard-budget step and the consecutive-error breaker (PLAN-v2 O5).
- **Store:** all nine spec 13 migrations verbatim, the schema snapshot, privilege matrix, constraint catalogue, guard
  triggers; `ControlStore` on mem and pg under one contract macro (O4 (a)); `GrantStore`, `BudgetStore`,
  `PolicyVersionStore`, `ProviderStateStore` on mem and pg; `Emit.outbox` and its insert (no producers, §2.3).
- **Providers:** Claude stream parser on every PC-* fixture, usage, rate limits, the quota state machine,
  `TERMS_QUOTE_SETS`; a claude-only `routing.toml` with the pure `decide()` and `Router::route`.
- **Tools:** `ask_user`, `notify_user`, `artifact_read`; `dev_effect_append` (dev only).
- **Proof:** acceptance A1, A2, A3, B1, B2, C, D, E, F, plus F2 (a consistent SQL rewrite before an unsigned
  checkpoint makes `audit verify` exit 9) and G (a question answered across a daemon restart, answer expiry, cancel
  while waiting); the spec 12 crash matrix in the fast tier and with a real daemon, C13 and C14 integration
  included; 50 of the 51 M2 SEC rows; `verify --release`; the live close.
- **Process (PLAN-v2):** integration branch `m2-slice`, rebase and fast-forward landing, `m2-freeze` after wave 1,
  `/code-review` per package, consult at the close, E2 to E7, and every CRITIC-v2 fix (§2.7 notes where).

### 2.3 Deferred (each lands whole in one place, never half-built)

| item | from (PLAN-v2) | to | state in the cut |
|---|---|---|---|
| In-process tool path of `ScriptedHarness`, `ToolExposure::InProcess`, `api_and_mcp_paths_same_rows` | P05, P23 | `m6-router` (API providers) | no API provider exists |
| Router `hold`, `reload`, multi-provider `routing.toml`, §12.3 failover, router fuzz, two-provider workflow tests | P32, P25 | `m6-router` | `routing.toml` accepts only `claude`; other kinds exit 78 naming M6 |
| Claude vendor-session resume: spec 05 §4.11 conditions 1 to 9, `--resume` argv, `ResumeContext` filling, `prior_usage_snapshot`, PC-7 resume deltas | P18, P20, P24 | M2b (`m2b-claude-resume`) | `[providers.claude] resume = false` in the template; `true` exits 78 naming M2b; condition 0 (replay) is complete; `ended_cleanly` and vendor session ids are still stored |
| MCP legacy era (initialize-based, PR-16-01b) | P36 | M2b (`m2b-mcp`) | a non-modern request gets 400 and JSON-RPC -32600 (fail closed); daromadar never sets `MCP_SDK_GENERATION` |
| MCP SSE response mode, keep-alives, progress (spec 16 §3.5) | P36, P28 | M2b (`m2b-mcp`), before `m5-egress` | no Slow tool exists; `mcp.sse_keep_alive` and `mcp.progress_interval` are refused at config load |
| Span call sites, semconv, `RecordingTelemetry`, the MCP S13 span and counters, `LlmTurnRow`, every outbox producer | P02, P10, P17, P18, P28, P41 | `m4-telemetry`, backfilled with `stats rebuild` (spec 08 §15.3) | `Emit.outbox` and the store insert exist with no producer; `daromadar-otel` gets only `OutboxRecord` and `AnalyticsTable` and stays inactive in `crates.rs` |
| Checkpoint signing: sig_msg (A7), `CheckpointSigner` (A8, A9), `KeyFile`, `keys.jsonl`, `--trust-key`, deferred signing on unseal, mirror, ClickHouse copy; audit payload purge; `audit acknowledge` | P02, P07, P33 | `m4-telemetry` (signing starts after `m4-vault-wiring`'s unseal) | checkpoints are unsigned; a line that carries a signature is reported as an error (no trusted key can exist yet); a head-mismatch hold has no acknowledge, so Effect tools stay denied (only the dev tool is affected) |
| `AuditEvent` variants and snapshots for events the cut never emits (vault, memory, egress, sandbox, schedule, skill, tribunal, console, signing) | P02, P43 | the milestone that first emits each | not in the enum yet |
| Continuation runs: `continue_conversation`, parent listing, parent taint source of `create_run` | P09, P18, P25 | `m4-runtime` (with `ask --continue`) | no surface calls them |
| Owner notes (`post_owner_note`) | P22, P25 | `m7-console` surface, runtime part as its own branch | no surface |
| `PolicyEngine::reload` (spec 07 §9.2) | P19 | `m4-policy` (with `policy reload`) | `policy.toml` is read at boot only |
| Budget approvals and soft thresholds | (PLAN-v2 left this open) | `m4-policy` | a crossed soft threshold (200,000 tokens by default) ends the run as a budget denial (fail closed, stricter than spec) |
| `waiting_unseal` parking, `on_unsealed`, the vault, release-build Allow decisions | m4-vault-wiring | unchanged | release `serve` refuses a non-built-in `policy.toml` (exit 78) instead of parking every run |
| SSE `/events`, `runs watch`, `ask --watch`, `notifications`, `approve --run/--always`, `init --rotate-token` | PLAN-v2 O8 | `m7-console`, `m4-policy` | `runs show` instead |
| C16, C19, SEC-CRD-02 doctor half, SEC-CRD-05 proxy half | PLAN-v2 O7 | `m4-vault-wiring`, `m4-policy`, `m7-ops`, `m5-egress` | unchanged from PLAN-v2 |

Pulled forward into the cut: `ask_user` (catalogue row, handler), `POST /api/v1/runs/{id}/answer`,
`RunDetail.open_question`, `daromadar answer`, the C13 and C14 integration rows (from `m4-vault-wiring`); unsigned
checkpoint production (from `m4-telemetry`).

### 2.4 Exit tests that move, and where to (G3: each is an owner decision)

1. `api_and_mcp_paths_same_rows` (SEC-DSP-04) and the spec 11 §3.4 deliverable "`ScriptedHarness` covering
   in-process exposure" → `m6-router`.
2. Spec 11 §3.4 deliverable "legacy and 2026-07-28 eras", legacy half: every spec 16 test named `legacy_*` outside
   §3.5 (among them `legacy_initialize_echoes_*`, `legacy_missing_protocol_header_served`,
   `legacy_tools_list_without_initialize_works`, `legacy_disconnect_does_not_cancel_and_result_stored`) and the PM-1
   replay of `v1-initialize.jsonl` → M2b.
3. Spec 16 §3.5 tests `slow_tool_answers_sse`, `sse_keepalive_comments_sent`, `progress_sent_only_with_token`,
   `progress_interval_respected`, `modern_slow_call_without_token_answers_json`,
   `legacy_slow_call_without_token_streams`, `sse_has_x_accel_buffering_no`, and the PM-1 replay of `sse-90s.jsonl`
   → M2b.
4. Spec 05 resume-verdict tests (conditions 1 to 9, idle exactly at `resume_max_idle`), the `--resume` argv
   snapshot, the PC-7 resume-delta usage case, and spec 12's sessions cases for Resume (`prior_usage_snapshot`, the
   `ended_cleanly` rule, `SessionUnavailable` → `RetryReplay`) → M2b. A condition-0 test stays.
5. Spec 05 Router table rows with more than one provider, §12.3 failover rows, `hold(id, true)`, the slow router
   fuzz; spec 12 `quota_reroute_replays_transcript`, `transient_backoff_then_reroute`,
   `failover_emits_provider_failover` and the reroute half of `lockdown_violation_settles_approvals_then_reroutes` →
   `m6-router`. Single-provider rows (`WaitUntil`, `WaitForLogin`, each claude `SkipReason`) stay.
6. Spec 08 vectors A7, A8, A9, the verifier's signature and key steps (`KeyFile`, `--trust-key`, endorsement),
   §7.5 deferred-signing tests, purge tests → `m4-telemetry`. (A6 and contract cases 7 and 8, `put_checkpoint` and
   `set_checkpoint_signature` as storage, stay: the `AuditLog` trait is frozen whole and unsigned checkpoints use
   them.)
7. Spec 08 vector A11, `LlmTurnRow::from_turn`, spec 12 `llm_turns_purpose_values`, the dispatcher span assertions
   (S2, S4 to S6, S9), spec 16 §11 S13 span and counters, the outbox-row parts of contract cases → `m4-telemetry`.
8. P43's per-variant snapshots and JSONB round trips for events the cut never emits → the milestone that first emits
   each. Contract case 11 stays.
9. Spec 11 §3.4 exit gap "taint of rendered parent records": `late_parent_result_taints_child_before_prompt`,
   `cancelled_parent_owed_calls_in_child_prompt`, contract case `derived_run_inherits_taint` (continuation variant)
   → `m4-runtime`.
10. Spec 12 `owner_note_delivered_next_turn` → `m7-console`.
11. Spec 07 reload cases (§9.2) → `m4-policy`.
12. Unchanged from PLAN-v2 O7: C16 integration → `m4-vault-wiring`; C19 → `m4-policy`; the auth-row exit wording of
    O7 (4).
13. Moved back in (reverses O7 (1) for two rows): C13 and C14 integration run at M2, because `ask_user` ships.
14. Placed (CRITIC-v2 §2.4): spec 05's `live` tier for `claude` is written at M2 under `live`; only the §2.9 live
    close list runs at M2, the rest at M8's release gate. Spec 16 `live::it_live_clients` → `m4-memory` (it calls
    `memory_recall`).

### 2.5 SEC rows that move

- **SEC-DSP-04** (F, daromadar-runtime) M2 → M6 (`m6-router`): the API-provider tool loop it tests is built there.
- Splits unchanged from PLAN-v2: SEC-CRD-02 doctor half → `m7-ops`; SEC-CRD-05 proxy-credential half →
  `m5-egress`; SEC-EFF-03's API-loop part (a) → M6 (a row split by provider).
- The other 50 rows stay at M2, SEC-AUD-03 and SEC-AUD-04 included: they now test real unsigned checkpoints.
- Each move needs spec 11 §10.2, the spec 14 Tests copy and `xtask/redteam.toml` changed first (invariants check 2).

### 2.6 Packages

Sizes are source / tests in thousands of lines. A prime (') marks a package changed from PLAN-v2.

| wave | package | content | inputs | size |
|---|---|---|---|---|
| W0 | P01 types | `AttemptGate`, `CanaryTokens`, `auth_mac` digests, taint; zaamin red-team rows; xtask `invariants` (done line per CRITIC-v2 §4.4) | main, E2 | 1.6 / 2.0 |
| W0 | P02' api-audit | audit API, only the events the cut emits; checkpoint type and digest (A6); `OutboxRecord` types only | main | 1.9 / 0.4 |
| W0 | P03 api-policy | policy vocabulary, grants, budgets, versions, mem stores, contract macros | main | 2.1 / 1.9 |
| W0 | P08' tools-api | catalogue with `ask_user`, `notify_user`, `artifact_read`, `dev_effect_append`; registry, permit, digest; `test_util` with a selectable class (CRITIC-v2 §2.7) | main | 2.15 / 2.35 |
| W1 | P04' pg-schema | nine migrations, migrator, bootstrap, grants, snapshot, plus the fixture-migration snapshot test (CRITIC-v2 §2.5) | main, E3 | 2.95 / 1.5 |
| W1 | P05' api-providers | providers interfaces without `InProcess` and resume filling; quota state machine; mem state store | P01 | 2.2 / 1.5 |
| W1 | P06 api-runtime | store contract skeleton, ledger table, crash seam, ports, seams (`ApprovalsPort` with the decision bus) | P02', P03; lands after P05', P07' | 3.9 / 0.8 |
| W1 | P07' audit-mem | chain, `HeadTracker`, `MemAuditLog`, contract cases 1 to 10; no purge | P02' | 1.5 / 2.0 |
| W2 | P09' mem-tenancy-runs | no parent taint source; literal `sec_tnt_02_*`, `sec_crd_04_*` (CRITIC-v2 §4.3); cross-group cases go to P13' | P06, P07', P01 | 1.75 / 1.65 |
| W2 | P10' mem-turns-questions | no outbox producer; cross-group cases go to P13' | P06, P07' | 1.65 / 1.35 |
| W2 | P11' mem-ledger | plus the approval-decision digest builder (CRITIC-v2 §1.5) | P06, P07', P03 | 1.9 / 2.0 |
| W2 | P27' console-api | `/api/v1` subset plus `POST /runs/{id}/answer`, `open_question`, notifications in run detail | main, O8 | 2.05 / 2.25 |
| W3 | P12 policy-engine | Cedar schema and engine, hard-budget step, sealed hold, `reevaluate_for_execution` | P03, E3 | 2.2 / 2.2 |
| W3 | P13' mem-approvals-cancel | plus every cross-group case of P09' to P11' and the spec 12 §18 cases (CRITIC-v2 §1.1, §2.1) | P09', P10', P11', P05' | 1.6 / 3.0 |
| W3 | P15' tools-results | results, shaping, scrubbing, spill; handlers incl. `ask_user`; scrubber re-exports | P08', E5 | 1.6 / 3.0 |
| W3 | P16 providers-cli | CLI machinery and `system` module | P05' | 2.7 / 1.6 |
| W4 | P14' dispatch-core | registries, credentials, gate hold, limits, duplicates (waits for P13' and P15', CRITIC-v2 §1.2) | P09' to P11', P13', P15', P01 | 2.0 / 2.8 |
| W4 | P18' context | B0 to B5, receipts, transcript render, sessions replay-only; no parent listing, no `LlmTurnRow` | P09', P10', P08', P15', P05' | 1.6 / 1.8 |
| W4 | P19' policy-compiler | compiler, `balanced`, guardrails, `grants_for_decision`, `summarize`, `deny_text`, breaker; no `reload` | P12 | 1.7 / 1.5 |
| W4 | P20' claude-stream | parser, usage, rate limits; no resume deltas | P16, P05' | 1.5 / 2.0 |
| W5 | P17' dispatch-pipeline | steps 1 to 9, `impl PolicyPort`; no spans; the two `ask_user` tests go to P22'; store-backed vocabulary and cancellation tests (CRITIC-v2 §2.2, §2.3) | P13', P14', P15', P03, P12 | 1.85 / 2.75 |
| W5 | P24' claude-gate | argv, files, init gate, stop mapping; resume condition 0 only | P20', P16, P05', P01 | 1.75 / 2.35 |
| W5 | P26 pg-core-audit | pool, transactions, locks, `PgAuditLog` with checkpoint storage | P04', P07', P06, P03, P05' | 1.2 / 2.8 |
| W5 | P30' daemon-base | config (refuses `resume = true`, non-claude providers, SSE keys), boot refusal of a non-built-in policy without a control-MAC key, dev guard, K_auth, `AuthStore`, migrate, control-MAC keys, `AbortingCrashPoints` | P04', P09', P27', O3 | 2.5 / 2.4 |
| W6 | P21' approvals | spec 12 §7 with the inline wait, plus decision MAC sign and verify and the integrity tests that need exec or inline (CRITIC-v2 §1.5) | P17', P13', P19' | 1.85 / 2.9 |
| W6 | P22' questions-integrity | ask, notify, answer, sealed pause, `verify_control_rows`, the two `ask_user` tests from P17'; no owner notes | P17', P10' | 1.0 / 1.5 |
| W6 | P23' turn-attempt | `run_turn`, MCP path of `ScriptedHarness`; tests needing P21', P22', P25' go to P25' (CRITIC-v2 §1.4) | P17', P18', P05' | 1.9 / 1.7 |
| W6 | P29' pg-control-a | tenancy, runs, transcript, turns, notifications, artifacts; cross-group cases go to P35' | P26, P09', P10', P01 | 2.95 / 1.0 |
| W7 | P25' workflow | `agent_run`, `call!`, `RunService`; single-provider error routes; tests moved from P22' and P23' (CRITIC-v2 §1.4, §1.6) | P21', P22', P23', P18' | 1.8 / 2.9 |
| W7 | P31 claude-cert | login status, terms, certification, Sonnet canary | P24', P05', P01, O6 | 1.8 / 2.4 |
| W7 | P32' providers-routing | claude-only `routing.toml`, pure `decide()`, `Router::route` | P05' | 0.7 / 0.8 |
| W7 | P35' pg-ledger-approvals | plus the cross-group cases of P29'; the decertify case goes to P38' (CRITIC-v2 §1.7) | P29', P11', P13', P14' | 2.0 / 1.45 |
| W8 | P28' mcp-perimeter | config, perimeter, auth cache, canary tokens; no S13 span | P01 | 1.45 / 2.05 |
| W8 | P33' audit-verify | verifier for unsigned checkpoints; checkpoint writer, cadence, `CheckpointFileStore`, `MemCheckpointStore`, startup reconciliation; literal `sec_aud_01_*`; catalogue snapshots for emitted events (was P43) | P07', P02' | 1.7 / 2.9 |
| W8 | P34a' recovery | recovery, reconcilers, shutdown, builder, `RoutePort` for `Router` | P25', P32' | 1.8 / 1.6 |
| W8 | P38' pg-policy-provider-stores | `GrantStore`, `BudgetStore`, `PolicyVersionStore`, `ProviderStateStore`, `abandon_after_stop_violation_decertifies` on pg | P26, P35', P03, P05', P13' | 1.6 / 1.1 |
| W9 | P36' mcp-server | modern era, rmcp server, backend, JSON only, seven replays | P28' | 1.3 / 1.8 |
| W9 | P37' daemon-init-serve | `serve`, signals, startup checks, `init` with the checkpoints dir and the cut's templates, `FsCheckpointStore` | P30', P29', P32', P31, P19', P33' | 2.6 / 2.2 |
| W9 | P39' cli-client | client, `ask`, `approve`, `runs`, `answer` | P27' | 2.1 / 1.9 |
| W9 | P40' scripted-cli | scenarios incl. ask-then-answer; a stub MCP server inside providers for its own tests (CRITIC-v2 §4.5) | P24' | 2.15 / 0.5 |
| W10 | P41' daemon-wiring | wiring, checkpoint supervisor tick and shutdown checkpoint, answer service; no telemetry | P34a', P37', P35', P38', P36', P31, P24', P15', P12, P27' | 2.75 / 1.9 |
| W10 | P42' cli-offline-harness | `init`, `db`, `serve`, `audit verify` commands, `verify --release`, the binary harness (was P44), P40's cross-crate tests (CRITIC-v2 §1.8, §4.5) | P37', P39', P40' | 1.8 / 1.4 |
| W10 | P34b replay-matrix | replay crash simulation on `MemJournal` (C1 to C14, C9b, C18, C22 to C25, C28, C29), EFF-05 variants, slow workflow fuzz, overflow from P25' (CRITIC-v2 §3.1) | P34a' | 0 / 2.2 |
| W11 | P45' acceptance-live | A1, A2, A3, B1, B2, C, D, E, F, F2, G; the smoke run (CRITIC-v2 §4.6); APR-03, APR-11, NET-05; the `live` tests (was P47), written here and run at the close | P41', P42', P40' | 0 / 4.6 |
| W11 | P46' crash-matrix | every M2 row with a real daemon, C13 and C14 included, C21 on both paths (CRITIC-v2 §2.6), EFF-02 | P41', P42', P40', P34a' | 0 / 2.9 |
| close | F1 probe-followup | applies PC-4, PC-8, PC-9, PR-16-08 results | Z1 | under 1.0 |

Totals: 45 packages; about 81.1k source and 89.6k tests, 170.7k in all (PLAN-v2: 47 packages, 176.9k). About 12k
lines are deferred and about 5.5k added (`ask_user` about 2.4k, checkpoints about 2.2k, CRITIC-v2's missing tests
about 1k). The largest packages are P30' (4.9k), P14' and P37' (4.8k each).

### 2.7 Waves and critical path

| wave | slot 1 | slot 2 | slot 3 | slot 4 | k lines |
|---|---|---|---|---|---|
| W0 | P01 | P02' | P03 | P08' | 14.4 |
| W1 | P04' | P05' | P06 | P07' | 16.4 |
| W2 | P09' | P10' | P11' | P27' | 14.6 |
| W3 | P12 | P13' | P15' | P16 | 17.9 |
| W4 | P14' | P18' | P19' | P20' | 14.9 |
| W5 | P17' | P24' | P26 | P30' | 17.6 |
| W6 | P21' | P22' | P23' | P29' | 14.8 |
| W7 | P25' | P31 | P32' | P35' | 13.9 |
| W8 | P28' | P33' | P34a' | P38' | 14.2 |
| W9 | P36' | P37' | P39' | P40' | 14.6 |
| W10 | P41' | P42' | P34b | free | 10.1 |
| W11 | P45' | P46' | free | free | 7.5 |
| W12 | close: Z1, F1, gates, review, consult, live close | | | | |

- Runtime chain: P06 (W1) → P09' to P11' (W2) → P13', P15' (W3) → P14' (W4) → P17' (W5) → P21' to P23' (W6) →
  P25' (W7) → P34a' (W8) → P41' (W10) → P45', P46' (W11). One wave of slack (P34a' may slip to W9).
- P15' sits in W3, so E5 (merge `m3-tijori-core`, PR #20) must land before W3, as PLAN-v2 assumed.
- Capacity binds, not the chain: P41' needs 38 packages before it, which fill W0 to W9 with P39' and P40'. Every
  slot of W0 to W9 is taken. A one-wave slip of any package there moves P41' to W11 and the close to W13. Plan for
  13 waves.
- An 11-wave schedule (P1's packing, 41 packages of mixed topics) is possible only with zero slack. Not recommended.

### 2.8 Entry steps (from PLAN-v2 §3, adjusted)

| step | what | blocks |
|---|---|---|
| E1 | owner decisions of §6, one at a time; D1 to D6 and PLAN-v2's O2, O4, O5, O11 before W0; O3, O6, O7, O8 before the package that needs each | W0 |
| E2 | merge `specs/step-p-results` (PR #22): record the PC-2 fixture or its absence, rebase, review, merge, wait for the release run | E4, E7 |
| E3 | settle PZ-07-1 and PZ-07-4 (P12) and PZ-13-6 (P04') from sources, no quota | P04', P12 |
| E4 | spec pull request `spec/m2-first-cut` with D1 to D6, O2, O4, O5, O11 and PLAN-v2's §10.2 fixes; later answers each in its own spec pull request before its package (CRITIC-v2 §1.9) | E7 |
| E5 | merge `m3-tijori-core` (PR #20), rebase `m2-slice` | P15' (W3), P41' |
| E6 | park `m3-nuqta-core` and `m3-silsila-core` without builds if O2 (a) | 4 slots |
| E7 | create `m2-slice` from `main`; draft pull request after W1 so CI runs PostgreSQL 16 and Linux | W0 |

### 2.9 Calendar

Assumptions: one wave of 4 agents takes about 4 to 6 hours including `/code-review` and landing; vendor usage
limits allow about 8 to 10 waves a week. The last figure is a guess:
measure it on W0 and W1 and recompute.

| part | time |
|---|---|
| entry E2 to E7 (E3 and E5 in parallel) | about 1 day, plus the owner's answers |
| 12 build waves, 13 with one slip | 48 to 78 hours of wave time |
| close: Z1 (4 turns, when the usage limit allows), F1, `verify --full` and `--release`, review, consult with codex and agy, live close | about 1.5 to 2 days of work, plus any wait for the usage limit |
| total | about 2 to 3 weeks of calendar, of which about 1.5 weeks of building |

- Without a binding usage limit the build waves fit in about 4 to 7 days.
- Earliest hands-on: a local dev build with the real `claude` once P41' lands (W10), about 80 % through. It costs
  quota, so it waits for your yes (G4). It is a preview, not a release.
- Live close quota (G4): canary 1, A1 2, B1 3, D 2, `real_cli_paused_turn` 2, `ask_user` round trip 2, SEC-LOCK-12
  2: **14 Claude turns**, plus the 4 step P turns of PC-4, PC-8, PC-9 and PR-16-08. The live tests run in a dedicated
  `DAROMADAR_IT_DATA_DIR` that you set (CRITIC-v2 §4.9).

### 2.10 Spec changes the cut needs (owner decisions; one spec pull request before W0)

- **Spec 11:** §2 (M2 is the first cut; a new row M2b, depending on M2, parallel with M3b and M4, about 2 Claude
  turns); §3.4 (deliverables: `ask_user`, `answer`; mcp modern era only; unsigned checkpoints instead of "Checkpoints
  are deferred"; policy without reload, soft threshold fails closed; claude without resume; claude-only routing; no
  otel spans; exit: the moves of §2.4, scenarios F2 and G, C13 and C14 integration, live budget 14 turns); a new
  §3.4b M2b; §3.6 (`m4-vault-wiring` loses `ask_user` and `answer` and removes the boot refusal; `m4-telemetry` gains
  signing of existing unsigned checkpoints, outbox producers and the `stats rebuild` backfill, spans; `m4-policy`
  gains reload and soft-threshold approvals; `m4-runtime` gains continuation runs); §3.8 (`m6-router` gains the
  in-process path, router hold, reload and failover); §3.9 (`m7-console` gains owner notes); §10.2 (SEC-DSP-04 at
  M6); a decision entry.
- **Spec 14:** the Tests copy of §10.2. **`xtask/redteam.toml`:** SEC-DSP-04 `milestone = "M6"`.
- **Spec 05:** the `routing.toml` template sets `[providers.claude] resume = false` until M2b; only `claude` loads
  until `m6-router`.
- **Spec 07:** §9.5, a release build without a control-MAC key refuses a non-built-in `policy.toml` at boot until
  `m4-vault-wiring`; §12.2, a crossed soft threshold denies until `m4-policy`; §9.2 reload at `m4-policy`.
- **Spec 08:** §7, unsigned production at M2 and signing at `m4-telemetry`; how the verifier reports a signed line
  before then; §15, producers and rebuild at `m4-telemetry`; the catalogue grows by milestone.
- **Spec 09:** `answer`, `POST /runs/{id}/answer` and `open_question` at M2; flags refused with their milestone.
- **Spec 10:** `init` creates `<data>/checkpoints/audit/`; the `serve` exit 78 case; the cut's template values.
- **Spec 12:** C13 and C14 integration at M2; the moved tests of §2.4; the soft-threshold rule.
- **Spec 16:** `ask_user` in the M2 catalogue (goldens and a §5.3 changelog line); legacy era and SSE at M2b.

### 2.11 Risks

- **Little use in week one.** No tool acts outside daromadar, and no approval can be granted in a release build.
  Accept this explicitly before the cut is called usable, or take variant L.
- **Schedule.** W0 to W9 have no free slot. Any slip adds a wave. E5 must land before W3; E3 before W1.
- **Quota.** Replay on every turn costs more input tokens until M2b. The soft threshold stops runs at 200,000
  tokens. A quota hit parks runs until the reset, with no failover until `m6-router`.
- **Audit.** Unsigned checkpoints stop a database-only writer, not one who can also write `<data>/checkpoints/`
  (ADV-04b), until signing; `verify` must say so. A head-mismatch hold cannot be acknowledged until `m4-telemetry`.
- **Policy.** You cannot customise `policy.toml` until `m4-vault-wiring`. `serve --check` and the user docs say why.
- **Later re-entry into frozen code** (each a W5 change: trait, every impl, mem impl and contract macro in one
  branch): outbox producers and spans (`m4-telemetry`), soft-threshold approvals and reload (`m4-policy`),
  `NewRun`'s parent taint source (`m4-runtime`), `ToolExposure::InProcess` and `Router::{hold, reload}`
  (`m6-router`), resume conditions (M2b). The `agent_run` journal shape stays final (`maybe_compact` and
  `verify_control_rows` stay as no-op steps), so runs started under the cut need no workflow version bump.
- **CRITIC-v2 placements** are fixed only by moving tests; each package re-checks its inputs when it starts.
- **Estimates.** Sizes of shrunk packages split PLAN-v2's figures by the share of the removed parts.

## 3. Variant S: smaller

The smallest cut that still meets every item of your list. Shown to make the floor visible; not recommended.

**Changes from the recommended cut:**
- No `ask_user` and no `answer`: they stay at `m4-vault-wiring`. C13 and C14 integration go there too (PLAN-v2 O7
  (1)); their fast replay keeps the test question handler.
- No checkpoints: spec 11 §3.4 as written. The verifier reports `NO_CHECKPOINT` (PLAN-v2 S20).
  `audit_checkpoints` storage and contract cases 7 and 8 move to `m4-telemetry` (reverses PLAN-v2 S44).
- No inline approval wait: `inline_wait` must be `"0"` (a value spec 07 already allows) until M2b.

**What you can do:** as in §2.1, but Claude cannot ask you anything mid-run, so it finishes on its own assumptions;
`audit verify` finds edits, insertions and deletions, but not a consistent rewrite of the whole chain; in a dev
build an approval always pauses the turn and the receipt comes in the next turn.

**Exit tests that move, in addition to §2.4:**
- SEC-AUD-03 and SEC-AUD-04 tests, vector A6, contract cases 7 and 8, scenario F2 → `m4-telemetry`.
- Scenario G and the `ask_user` dispatcher and workflow tests with the real handler → `m4-vault-wiring`; C13 and C14
  integration → `m4-vault-wiring`.
- Scenario A3, crash row C6 (fast and integration), spec 12 `inline_allow_executes_in_turn`,
  `inline_deny_returns_feedback`, `inline_timeout_pending_and_pause`, `sibling_inline_waits_end_on_pause`,
  `gate_closed_parks_inline_wait`, `cancel_during_inline_wait_fenced`, and spec 16
  `approved_inline_binding_changed_is_denied_policy_recheck`,
  `inline_once_grant_consumption_failure_is_allowed_failed_grant_unavailable` → M2b.

**SEC rows that move:** SEC-DSP-04 → M6; SEC-AUD-03 and SEC-AUD-04 → M4 (`m4-telemetry`). Split by feature (a new
pattern beside spec 11's split by provider, so an owner decision): the inline-wait variants of SEC-EFF-07 (c) ("in
the inline wait", "while an inline approval is being claimed") and of SEC-INJ-11 ("a call in its inline approval
wait at the marker") → M2b. 48 rows stay whole at M2.

**Packages:** the same 45 as §2.6, several smaller: P08', P15', P27', P39', P40', P41', P45', P46' (no `ask_user`,
about −2.4k); P33' 3.0k instead of 4.6k, and P07', P26, P37', P41' (no checkpoints, about −2.7k); P21', P34b, P45',
P46' (no inline wait, about −1.3k). About 78k source and 86k tests, 164k in all.

**Waves and calendar:** still 12 waves. P41' still needs about 38 packages before it, so capacity, not size, sets
the length. 11 waves need P1's packing (about 41 mixed-topic packages, zero slack). Smaller packages review a little
faster: at most about half a day saved.

**Spec changes:** those of §2.10 minus `ask_user` and checkpoints, plus spec 07's `inline_wait` template
value and the SEC splits.

**Still smaller, not offered:** dropping the approval path altogether would save about 22k lines more (P21', the
approval parts of 12 other packages, scenarios A, B, D, E, half the crash matrix, SEC-APR-01 to 04, 09, 11,
SEC-EFF-01, 02, 05). It fails item 3 of your list, the release build would behave the same, and it saves under one
wave, because P21' runs beside P22' and P23' on the chain.

## 4. Variant L: larger, with web reading

The recommended cut plus `http_request`, the first tool that reaches the outside world. It needs no sandbox, no
Colima and no vault.

**What you can do, in addition to §2.1:**
- "Summarise https://example.org/page", "compare these two documentation pages", "check the JSON at
  https://api.example.org/status". URLs in your task text are trusted origins (spec 07 §10.4 class 1); `ask --trust
  <origin>` adds more.
- An untainted run may fetch any public host once (`bal-net-read`). After any fetch the run is tainted, and a fetch
  to a host you did not name, or any POST, PUT, PATCH or DELETE, asks (INV-11).
- In a release build that approval cannot be granted (vault sealed): you `approve --deny "<why>"` and the run goes on
  with your feedback, or you cancel it. In a dev build you can approve it.
- Loopback, private, link-local, CGNAT and metadata addresses are always denied, after DNS, on the address actually
  dialled (INV-17). Redirects are returned, never followed.
- Bodies and headers come back wrapped as untrusted and scrubbed; bodies over 45 000 characters spill to an
  artifact, so `artifact_read` becomes useful.
- No credentials: the published `http_request` schema has no `vault_handle` until `m4-vault-wiring`.

**Kept beyond the recommended cut:** SSE response mode (back from M2b), the `daromadar-egress` `HttpClient` part
(resolver port, IP policy over the guardrail ranges, dial-the-checked-address, rustls, size limits, no redirects for
tool calls, egress audit events and outbox rows that wait for `m4-telemetry`'s consumer), spec 07 §10.3 step-up and
§10.4 trusted host set (classes 1, 3 and 4), `ask --trust`, the `http_request` handler. The forward proxy, relay and
per-container credentials stay at `m5-egress`.

**New packages (estimates ±30 %):**

| package | content | inputs | size |
|---|---|---|---|
| L1 egress-ip | resolver port and `system` resolver, IP policy and guardrail ranges, dialer | P01 | 1.5 / 2.0 |
| L2 egress-client | `HttpClient`, limits, no-redirect, egress events | L1 | 1.5 / 1.8 |
| L3 policy-stepup | `needs_step_up`, trusted host set, task-text URL extraction, grant rule 8 | P12, P19' | 1.0 / 1.8 |
| L4 tools-http | `http_request` handler, binding, normalisation (spec 07 §4.4), untrusted body, spill, catalogue goldens | P15', L2, L3 | 1.2 / 2.0 |
| (P36') | SSE mode, keep-alives, progress, `sse-90s.jsonl` replay | P28' | +0.6 / +0.9 |
| L6 web-acceptance | scenario H (named URL fetched; second host after taint → PENDING_APPROVAL; release: `--once` exits 8, `--deny` continues); a live fetch of a public page (+2 turns) | P41', P42' | 0.3 / 1.5 |

Totals: 50 packages, about 87k source and 100k tests, 187k in all. P41' then needs 42 packages before it, so 13
build waves (W0 to W12), 14 to 15 with slips: about one day more than the recommended cut.

**SEC rows pulled into the cut:** SEC-EGR-01, 02, 03, 11 (from M4) and SEC-EGR-05, 06, 10, 12 and the
`http_request` half of SEC-EGR-07 (from M5; its `ModelDownload` half stays). SEC-DSP-04 still moves to M6.
**Exit tests pulled in:** spec 06's `HttpClient` tests (SSRF table, redirect not followed), spec 07's step-up and
trusted-host-set tests, spec 16's `http_request` catalogue and binding tests, and §2.4 item 3 (SSE) stays at M2.

**Extra entry steps and decisions:** settle the group Z probes of the parts pulled forward (for example PZ-07-5,
Cedar `ipaddr` methods; the `hyper-util` line in spec 00 §12 is marked `Probe: line`); spec 06 must split the
`HttpClient` from the proxy; the integration test cannot use a loopback fixture site (guardrails deny loopback), so
it needs either a dev-tools-only fixture route that `verify --release` proves absent (a spec 06 change touching
INV-17, to review with care) or the live tier only; specs 07, 09, 11, 14 and 16 and `redteam.toml` for the rows
above.

**Risks:** a second security boundary (INV-11, INV-17) built under time pressure; asks that only deny in release
builds can confuse; egress outbox rows pile up until `m4-telemetry`. Variant L can also run as its own small
milestone right after the cut, which keeps the cut's date.

## 5. The rest of M2 (M2b) and how it lands

**M2b** holds what belongs to M2's own crates and has no later owner. Two branches, started after the cut merges,
running beside M3b and the M4 worktrees (they touch only `daromadar-mcp`, `daromadar-providers` and
`daromadar-runtime`), each closed by its own pull request:

| branch | content | tests | lands before |
|---|---|---|---|
| `m2b-claude-resume` | spec 05 §4.11 conditions 1 to 9, `--resume` argv, `ResumeContext`, `prior_usage_snapshot`, PC-7 deltas, spec 12 §13 resume path; the template flips to `resume = true` | §2.4 item 4; spec 05's live "real resume" (about 2 turns, G4) | as soon as possible (saves quota) |
| `m2b-mcp` | legacy era (spec 16 §3.2), SSE mode (§3.5) unless variant L took it | §2.4 items 2 and 3 | `m5-egress` (first Slow tool) and `m6-codex` / `m6-agy` |

About 1.4k source and 2.2k tests, 2 packages, one wave. M2b has no SEC row in the recommended cut (in variant S it
also takes the inline wait and the two row splits).

**Everything else folds into a milestone that already owns the area:**

| deferred item | lands in | how |
|---|---|---|
| outbox producers, spans, S13, `LlmTurnRow`, A11 | `m4-telemetry` | runtime and mcp call sites; `stats rebuild` backfills `turns`, `tool_calls`, `approvals` and `audit_checkpoints` written by the cut |
| checkpoint signing, `keys.jsonl`, `--trust-key`, mirror, ClickHouse copy, purge, `audit acknowledge` | `m4-telemetry`, after `m4-vault-wiring`'s unseal | §7.5 signs the cut's unsigned checkpoints only with a basis (process memory, ClickHouse or mirror); older ones stay `UNSIGNED_UNVERIFIABLE` |
| vault, unseal, release-build Allow decisions, `waiting_unseal`, `on_unsealed`, custom `policy.toml` | `m4-vault-wiring` | replaces the boot refusal by the sealed hold and parking |
| soft-threshold budget approvals, `policy reload`, grants of other kinds | `m4-policy` | W5 change to `run_turn`'s turn-start check |
| continuation runs, parent taint | `m4-runtime` | W5 change to `NewRun` and `create_run` |
| in-process tool path, SEC-DSP-04, router hold, reload, failover | `m6-router` | W5 change to `ToolExposure` and `Router` |
| owner notes | `m7-console` (runtime part as its own branch) | |
| `runs watch`, `ask --watch`, `notifications`, SSE | `m7-console` | |
| audit event variants of later features | the milestone that first emits each | additive enum variants with snapshots |

## 6. Owner decisions, in order (ask one at a time)

| id | question | options (recommended first) |
|---|---|---|
| D1 | Which first cut? | (a) the recommended cut, closing M2, with M2b after it; (b) variant L; (c) variant S; (d) PLAN-v2 unchanged |
| D2 | Accept that a release build has no approvable tool and cannot grant an Allow before `m4-vault-wiring` (INV-21), with approvals shown in a dev build under `DevControlMacKey`? (PLAN-v2 O3) | (a) yes, O3 (a); (b) bring the vault's `K_ctl` into the cut (tijori-pg, `init` vault step, unseal and seal, a vault-backed `ControlMacKey`, `waiting_unseal`; roughly 15k more, not sized by any plan, and still no approvable tool in a release build); a file key for release builds is not offered (it weakens INV-21) |
| D3 | Spec 11 §3.4 and spec 08 §7.5 disagree on checkpoints while sealed (§1.3). | (a) follow spec 08: unsigned checkpoints at M2, SEC-AUD-03 and 04 stay; (b) follow spec 11: no checkpoints, AUD-03 and 04 to `m4-telemetry` |
| D4 | Pull `ask_user`, `answer` and the answer endpoint forward from `m4-vault-wiring`, with C13 and C14 integration back at M2? | (a) yes; (b) no |
| D5 | Accept the G3 moves of §2.4 and SEC-DSP-04 → M6? | (a) yes; (b) keep any listed item at M2 (name it) |
| D6 | Interim behaviour until the owning milestone: claude `resume = false` (M2b); release `serve` exit 78 for a non-built-in `policy.toml` (`m4-vault-wiring`); soft threshold denies (`m4-policy`); `policy.toml` read at boot only | (a) all four; (b) discuss each |
| O2, O4 to O11 | PLAN-v2 §10.1 as written, with O5 "yes, without `reload`", O7 (1) changed by D4 | as PLAN-v2 recommends |
| S7, S46 | CRITIC-v2 §4.7: a new integration variable `DAROMADAR_SCHEMA_SNAPSHOT_WRITE`; scenario step 1 for the live tests | (a) accept both; (b) other route |
| G4 | live close: 14 Claude turns plus the 4 step P turns | asked at the close |

## 7. How the three proposals were grafted

| idea | from | taken |
|---|---|---|
| `ask_user` and `answer` pulled forward, C13 and C14 integration back | P1, P2, P3 | yes |
| unsigned checkpoints (keeps SEC-AUD-03 and 04, follows spec 08 §7.5) | P3 | yes |
| boot refusal of a non-built-in policy in a sealed release build | P3 | yes |
| defer legacy MCP era and SSE | P2, P3 | yes, to M2b |
| defer Claude resume | P2, P3 | yes, to M2b |
| defer otel spans and outbox producers, keep `Emit.outbox` | P1, P3 | yes |
| defer router failover, hold, reload; keep claude-only `Router::route` | P1, P2 | yes (P2's form) |
| defer continuation runs and owner notes | P2 | yes |
| defer policy reload | P1, P3 | yes |
| defer budgets | P1 | no: spec 12's C2 and C22 assert reservations, and the hard limits protect your quota |
| defer the inline wait | P2 | no: it would split SEC-EFF-07 and SEC-INJ-11 and move A3 and C6 for about 1.3k lines; it is in variant S |
| limit the `policy.toml` compiler | P1 | no: more G3 moves for about 0.6k |
| `notifications` command and polling `runs watch` | P3 | no: an interim transport that `m7-console` replaces; `runs show` lists notifications |
| web reading with `http_request` | none (all three ruled it out: its asks need the vault) | variant L: without the vault its asks can still be denied, so it fails closed |
