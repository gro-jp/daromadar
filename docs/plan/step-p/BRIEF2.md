# Round 2 decisions (these override BRIEF.md). All findings: /Volumes/data/wt/step-p-brief/findings.txt. Fix every one.
R1 Closed gate before/during startup: as the adversary's fix says. Harness selects on wait_closed in slot/lock waits, checks
   state before spawn and before the prompt write; closed → Interrupted (cause of the runtime's stop), nothing spawned or
   written; interrupt() latches for a queued turn. Once Closed by anyone: missing-server/missing-tool/mcp_server_errors
   evidence is no violation; extra tools/servers/plugins and foreign tool_use still are.
R2 Duplicate lookup BEFORE the concurrency cap; duplicates and joins do not count against the cap but have their own bound of 8
   per attempt; beyond it `ERROR unavailable`, NOT retryable. A rate_limited answer to Claude is given only for an id without a row.
R3 orphan repair also covers `executing` rows of finished/abandoned attempts in non-terminal runs with no InflightCalls entry,
   never an open exec:{id}; at startup before workers claim runs, and periodically. Same class mapping; C-row; contract tests.
R4 AttemptRegistry entry is removed only when the durable revocation committed AND execute_turn returned; scratch sweep and 10.1
   use that; lease-loss waits for both execute_turn and InflightCalls::drained.
R5 join: take the handle first, then read the row; re-read after None.
R6 Enter ActiveCalls in step 1 before reading the gate; re-check the gate right before insert_call (Closed → unavailable, no row).
   insert_call also refuses under the run lock an attempt that is finished, abandoned or revoked (StaleState attempt_ended).
R7 Every row a gate rule ends (denied(AttemptAbandoned), failed(Interrupted)) owes a receipt whatever the end; `receipt` flag on
   CallTransition::Denied too; line for "approved but not executed: the turn was stopped, ask again".
R8 Result before init: `assistant` or a success `result` before init = violation. An error result before init (is_error or a
   non-success subtype), and an exit, closes the gate, stores nothing, and ends with the error's class (SessionUnavailable,
   AuthRequired, ProcessFailed). Say that what Claude prints for a failed --resume or a logged-out profile was not measured, and
   name it as a question in the spec 05 §17 P-CL-10 row text and spec 11 (no new marker; next tool change).
R9 Refusal ranks directly after LockdownViolation in 12 §4.4: the run fails as Refused, no further turn, no failover; its pending
   approvals and questions are closed by the existing rule for a run that ends failed (describe it, executes nothing);
   already started handlers settle. Specs 05, 12, 14 agree; combined case in SEC-INJ-11.
R10 Startup limit: new routing.toml key `defaults.startup_timeout` = "30s", from the prompt write to system/init, for providers with
   reports_tool_inventory; replaces the idle_timeout choice. R-01 and the owner-decision entry state the bound: until init or at most
   that limit the prompt runs ungated. R-01 also says the self-test meets an update first only if the version check noticed it
   before the next turn. Missing init / output before init / second differing init also apply to agy (05 §7.5, INV-06 words).
R11 F1 wording as in spec 05 §5.5 (no 14-of-14 for discover). Spec 11 decision 55 holds the one list F1..F7 with "one run each"
   limits; other specs cite it. No private data.
R12 One list of stops: spec 05 §4.6a; specs 12, 14, 16 refer to it; add ProtocolError row and refusal marker to §4.7 mapping.
R13 05 §5.5 rule 4 limited to stops that begin before init (usage still counted, stream watch still applies).
R14 A `user` line with any block that is not tool_result sets ended_cleanly = false.
R15 Audit: spec 08 turn.finished.gate gains `failed` and `not_reached`; tool_call.pending_approval reason gains `attempt_ended`
   (both enums, schema tests, and any CHECK in spec 13); spec 07 §12.6 sentence fixed.
R16 Everything else: do as the finding's fix says. Keep re-wraps minimal: restore unchanged paragraphs.
