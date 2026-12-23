# Design brief: what step P changes in the specs (2026-12-01)
Worktree: /Volumes/data/wt/step-p-findings (branch spec/step-p-findings). Specs only; no code.
Facts F1-F7 and the questions: /Volumes/data/wt/consult-step-p/codex/question.txt. Consultants' answers:
/Volumes/data/wt/consult-step-p/{codex,agy}/answer.md (useful for exact places; where they differ, THIS brief decides).

## D-A AttemptGate (spec 00 §15.2 + spec 16 §7.1 vocabulary; `daromadar_types::dispatch`)
`AttemptGate` is a cloneable handle, one per turn attempt, made of two tokio-util CancellationTokens (`opened`,
`closed`; tokio-util is already a dependency of daromadar-types). States: Waiting → Open → Closed. Closed wins over
Open and is final; `open()` after `close()` does nothing. API: `waiting()`, `already_open()` constructors, `open()`,
`close()`, `state()`, `async wait_open(limit via the caller's Clock/timeout) -> Result<(), GateClosed>`. The runtime makes
it, gives it to the harness in `TurnRequest` and keeps it in the `AttemptRegistry` entry. It starts Waiting for providers
whose capabilities report a tool inventory at init (claude, agy), Open for codex and api:*.
Binding rules:
1. Only the harness opens it, synchronously in the stdout reader, when the init gate (05 §5.5/§7.5) passed.
2. The harness closes it synchronously BEFORE the first signal of any stop: Graceful step 1 (SIGINT) and 4, Kill step 1,
   lockdown violation (05 §4.6), deadline and idle stops, pause-grace expiry, shutdown, the post-result reap. No database
   write stands in front of a signal. The runtime also closes it at run cancel and lease loss.
3. The dispatcher checks it first (12 §6.2 step 1), again before each admitting CAS (Requested→Allowed, Allowed→Executing,
   and inline Approved path), and once right before `ToolRegistry::execute`. Closed → `ERROR unavailable`; a row that is
   already `allowed` → failed(Interrupted); a row already `executing` whose handler was never started → failed(Interrupted),
   a proven non-start, never indeterminate. The last check is the linearization point: a call that passed it counts as
   started before the stop. (Deliberately not a lock held across SQL, as codex suggested.)
   CallState edges that do not exist yet must be added or the existing ones reused; say which.
4. Closed keeps the AttemptRegistry entry, marked closed, until the durable revocation committed (end_turn,
   abandon_turn or revoke_turn_token), so `RuntimeCredentials::lookup` answers None (401) and never falls through to the
   database. A database outage therefore cannot re-admit. The runtime persists the revocation right after the signal,
   with retry. `AttemptRevocations::attempt_ended` is called at close too.
5. A handler already started: unchanged 16 §8.2 rules (Read aborted; IdempotentWrite/Effect run to their end and are
   reported in the next turn's receipts). Undelivered answers owe a receipt.
6. Waiting: server/discover and tools/list are served. A tools/call waits for Open for at most `mcp.init_gate_wait`
   (default "5s", a new daromadar.toml key, spec 10 §9.2 table too if such keys are listed there), before parse, bind and
   ledger; on Closed or timeout `ERROR unavailable`, no ledger row. Reason for holding instead of refusing: stdout and HTTP
   are two channels, an early arrival proves nothing. The wait counts against max_concurrent_calls_per_turn and max_call.
7. The in-memory gate complements, and does not replace, the run-lock fence in the admitting CAS.

## D-B Init gate after the prompt (spec 05 §4.6, §5.4, §5.5, §17 P-CL-01; spec 14 INV-06, R-01, SEC-LOCK-01)
OWNER DECISION 2026-12-01, question: may INV-06 be reworded for Claude, since Claude reports its tools only after it
gets the message (14 of 14 sessions)? Answer: "Reword, gate the calls (Recommended)". Record it in spec 14's decisions with
the accepted risk: if a Claude update brought back a built-in tool, the vendor would already have the prompt and that tool
could act with the owner's user rights in the moment before the kill.
New INV-06 rule for Claude: the prompt is written first; until `system/init` passed the gate, no tools/call is executed
and no model output is accepted (assistant or result before init = violation; not stored, not streamed). Failure or no
init within the existing startup limit → close gate, SIGTERM, LockdownViolation, uncertified, prompt_sent = true, usage
reconciled. Exactly one init per process start; a second, differing init is a violation. R-01 names the window. No
throwaway first message. Keep the statement that a pre-prompt gate would be preferred if a later version offers one, and
note P-CL-02/PC-2 (initialize control request) stays the place to find out. agy: unchanged except it uses the same gate.
CLAUDE.md's INV-06 line and docs/architecture.md (lines about P-CL-01) must stay true.

## D-C Duplicate calls (spec 12 §5.2 §6.2, 13 §12, 16 §7.4 step 5, 14 INV-09 SEC-EFF-03, 00 §15.2)
Claude: `vendor_call_id` = `params._meta["claudecode/toolUseId"]`, chosen by the attempt's provider (never by client
headers). Required: 1..=128 bytes of [A-Za-z0-9_-]; missing or malformed → JSON-RPC −32602, no ledger row, warning with a
reason code only. Codex and agy: still None until probes (PX-10, PA-10) show a key. JSON-RPC ids are never used.
Lookup happens after parse() and BEFORE bind() (a repeat after the page changed must not fail in bind or change the
digest). Match requires same tool and same normalized arguments as stored (`tool`, `normalized_args`; a row whose
arguments were redacted cannot be compared → mismatch). Mismatch → `ERROR conflict`, not retryable, nothing disclosed, first row
untouched. The unique index still decides a race: a losing insert re-reads and takes the Duplicate path.
Duplicate never allocates a call_seq, opens an approval, consumes a grant, evaluates policy, runs a handler or counts an
outcome. Responses for a match:
| state | response |
| requested, allowed, executing, approved (inline) | join: wait for the row's terminal or pending state in this process (bounded by the new request's own deadline and cancel), then answer as below; joining never cancels the original when its own connection drops. No in-process owner: executing Effect → INDETERMINATE, everything else → ERROR unavailable, not retryable |
| pending_approval | PENDING_APPROVAL with the existing ids |
| done, failed with stored result | stored result rendered again with a fresh nonce and current redactions |
| failed without result | by fail_kind (agy's table) |
| denied | PAUSED / DENIED / unavailable by deny source |
| rejected, expired, cancelled, approved (post-turn) | DENIED with owner / expired / cancelled; approved post-turn → PENDING_APPROVAL text saying it is approved and will run after the turn if 16 §6.6 has such a status, else ERROR unavailable |
| indeterminate | INDETERMINATE with the original id |
Invalid arguments, bind errors and rate limits leave no row and reserve no id, as today. The disconnect of a duplicate's
connection never cancels the original (16 §8.1).
Set `browser_navigate` idempotentHint to false if the 16 §5.2 table has it true and the tool is not safe to repeat (check
the reason there; update its golden mention).

## D-D Stop mapping (spec 05 §4.7, §5.6; 12 §4.3, §4.4)
Our SIGINT + `error_during_execution`/`aborted_tools`/exit 0 → `Interrupted{Graceful}` (our deadline or idle stop →
ProviderError{Timeout}; pause grace as §4.9), never ProcessFailed. Our SIGTERM + 143 and no result: Kill →
Interrupted{Kill}; lockdown → LockdownViolation. A LockdownViolation ranks FIRST in 12 §4.4, above pending approvals:
approvals opened in that attempt stay durable and pending but the outcome is the violation; say precisely what the run does
(retry/failover rule of 05 §12.3 applies; the pending approvals are handled as for any attempt that ended with pending
calls) — check for conflict with INV-08 and 12 §7 and describe it, do not weaken either.
Claude does not send notifications/cancelled on SIGINT or SIGTERM (F5): the specs must not rely on it.

## D-E StructuredOutput (spec 05 §3.1, §5.1, §5.5, §13, §17 P-CL-11/18)
Claude never gets `--json-schema` (capability structured_output = false for claude); §13's prompt fallback is the path.
Tool-less turns stay `tools == []`, `mcp_servers == []`, and any tool_use is a violation. PC-14 refuted the
assumption; say so.

## D-F Refusal fallback (spec 05 §4.11, §5.4, §5.6, §12.3, §13; 12 §13; 14 INV-12 if needed)
On `system/model_refusal_fallback` or `_no_fallback`: close gate, SIGINT, end = ProviderError{Refusal} even if a success
result follows; text after the marker is not accepted; ended_cleanly = false; no failover; tribunal reviewer abstains; usage
of all models counted; calls already admitted settle normally. Input ack only for `user` lines with isReplay and our uuid;
any other `user` line without tool_result is dropped, never stored as owner input, and sets ended_cleanly = false.
`system/informational`, `command_lifecycle` are known and ignored.

## D-G Tests to name (specs 14 catalogue, 11/12/05 test lists; check xtask/redteam.toml rules for new ids)
SEC-LOCK-13 (pre-init hold, timeout, violation; pre-init assistant), SEC-EFF-07 (gate closed before signal; repeat with the
same id and with a fresh id refused; executing Effect's receipt; stalled database), SEC-EFF-03 widened (Claude duplicate
state matrix, mismatch, malformed ids, join), SEC-INJ-11 (refusal then success; injected user line). Take the next free id
if one is taken. Fast-tier names in the owning specs. Update xtask/redteam.toml only if new ids must be listed there.

## D-H Probes (spec 11 §3.2, spec 05 §17, spec 16 §13, probes.toml question/method only, NO status change)
PC-3 and PC-12: init needs a prompt, so each is one short turn. PM-2: needs one prompt (the CLI's report of a failed
server appears in init); turns 2. PC-14: row keeps its question; note what was found goes to the status PR. PR-16-11 widened:
also a destructive, non-idempotent tool on SIGTERM, and a dropped connection (method; turns estimate 2). Changing
`turns`/method in probes.toml must not break xtask tests (a plan may not start more turns than reserved; recipes are checked
by tests), and the plan code is changed in a later PR, so say "method changes with the next tool change".

## Style
Plain short sentences, same style as the specs, no marketing. Every changed section stays consistent with the rest; each
spec gets an entry under "Decisions taken in this spec" (next number) citing F-numbers as "step P, 2026-11-30". Do not edit
a spec that another writer owns. Never touch **Probe:** marker text in a way that breaks its `contains` mapping in
xtask/probes.toml (run `cargo xtask probes list --check` in the worktree at the end and fix mapping for your spec only).
No personal data, no session ids, no local paths of the owner.
