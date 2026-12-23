# Round 5 decisions. Reviews: /Volumes/data/wt/consult-step-p-2/{codex,agy}/answer.md (read both). C=codex item, A=agy item.
Verify every item against the spec text first; if an item is wrong, say so and change nothing.
## Commit 1 (this change's own consequences; message "wip: step P findings, round 5")
C1 a capacity rejection is remembered for the attempt (bounded, in memory: id → rejected) and replayed to every delivery of that id.
C3 under the run lock, refuse new call inserts, approval creation and grant-producing decisions on terminal or cancelling runs.
C4 uncertified survives auth events; login status is tracked in its existing field; only a passed self-test clears it.
C8/A2/A7 violation only on affirmative evidence (extra tool/server/plugin/skill/agent, foreign tool_use, model output before
   init, a wrong checked value). No init by startup_timeout → same kill, closed gate, end = Timeout (not a violation, no
   uncertify). Only `daromadar` missing/failed → ToolTransportFailed. apiKeySource "none" alone → keep the gate closed, read until the
   terminal result or the limit, AuthRequired; any other wrong apiKeySource stays a violation. Update every place incl. spec 14 INV-06,
   SEC-LOCK-13, spec 12 4.2, spec 08 gate value (`not_reached`). Token expiry and shutdown: gates are closed before MCP stops
   answering. Owner decision (spec 14 decision 53) wording stays; its bound stays.
C11 two sticky flags instead of one stop_fact.
A6 spec 09 §10: startup reconciliation before the MCP listener; on shutdown turns drain for daemon.shutdown_grace before
   zaamin stops.
A9 record_question commits ask_user executing→done itself; drop the recovery special cases this makes needless.
A10 compare tool and arguments before any join.
A8 an owner-approved Read with the executing marker is not aborted by gate close or disconnect.
## Commit 2 (older gaps; message "wip: M2 spec gaps")
C2 (child run's taint ⊇ union of taints of rendered records, persisted before the prompt; INV-10), C5 (receipt owed at commit for every
terminal MCP result of an attempt unless delivery is proven by a later vendor message that contains the tool_result for that id; if simpler, always owed and deduplicated in
the input by id), C6, C7, C9, C10 (workspace_edit_file becomes Effect unless the call carries an enforced preimage digest; do the
simple reclassification), C12+A4 (LockdownReport in receipt/error; the runtime writes the audit event; turn-less calls get their own event),
A1, A3, A5 (canary token port), each with a decision entry and named tests. A11: do not change; note it under Open questions of spec 12.
