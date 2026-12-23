# Brief: change the probe tool so that five probes can be repeated with a method that works

Worktree: /Volumes/data/wt/probes-prompt-first (branch tooling/probes-prompt-first, based on b4a2a7d). Work only there.
Read first, in the worktree: CLAUDE.md; specs/11 §3.2 (probes, quota, decisions 53-55), specs/05 §5.5, §17, specs/16 §13,
specs/14 INV-06/INV-07; xtask/src/probes/{checks/plan.rs,run.rs,recipes.rs,server.rs,server/,checks/claude.rs,checks/mcp.rs}
and their tests. Claude sends `system/init` only after the first stdin line (decision 55), so `InitOnly` without a prompt
never sees init; the run of 2026-11-30 shows this (its raw captures stay off the repository and are never
copied or quoted).

HARD RULES
- Never run `probes run`, `claude`, `codex` or `agy`, and never open vendor credentials or profile directories
  (~/.claude, ~/.codex, ~/.gemini, ~/Library/Application Support/daromadar/providers, keychain). Only fakes in tests.
- Do not commit, push, switch branches or touch other checkouts. Never weaken an existing check, budget or test; an
  evaluator's existing Fail/NeedsHuman rules may change only where the new method forces it, and you list each one.
- Export PATH="$HOME/.cargo/bin:$PATH"; build with `nice -n 10` and `-j 3` (keep the machine responsive; do
  not kill processes you did not start). Do not run `verify --full`; run fmt, clippy -p xtask, nextest -p xtask --lib, `cargo xtask probes
  list --check`.

WHAT TO BUILD
1. PC-3: one `Method::Turn` with a short prompt that is useful whether or not the server is there (1 turn). If
   `InitThenTurnIfServerConnected` has no user left, remove it with its code and tests.
2. PC-12: one `Method::Turn { PROMPT_OK }` with `--no-chrome` (registry turns 1). Keep the Pass/Fail meaning of spec 05
   P-CL-16; a pass now also needs a successful result.
3. PM-2: two turns (registry turns 2), `wrong-token` and `forbidden`, prompt PROMPT_OK, and the child is watched for
   PM2_OBSERVE_MS after init before stdin is closed, also after `result`, so a later retry or OAuth loop is in the log. A
   written prompt is no longer a reason for NeedsHuman; a missing init now is. All loop, 404, foreign-request and
   outside-reason rules stay. PR-16-01b stays InitOnly unless you find it decides nothing; then say so, do not change it.
4. PR-16-11 (registry turns 2): two own variants. (a) SIGTERM during a slow call of a tool that the server announces
   with `destructiveHint: true, idempotentHint: false, readOnlyHint: false`; (b) the same call, and the server drops the
   TCP connection without an answer while the call runs. Do not add a fifth tool to the normal tool list (PC-1, PR-16-08
   and the goldens depend on four); make it a per-variant switch of the probe server. The evaluator keeps its scan of all
   Claude captures, and adds per variant: how many `tools/call` with the same name and arguments came, their JSON-RPC ids
   and `_meta["claudecode/toolUseId"]`, the time after the signal or drop, and whether the precondition (call seen, then
   signal / drop) held. Always NeedsHuman; it records facts. `consumers` stay.
5. P-CL-10's two additions (missing session, logged-out profile) become variants of a NEW probe id (next free P-CL-nn,
   check all specs and probes.toml; 2 turns, consumers = ["M2"]), so that P-CL-10 itself is not run again: P-CL-10 goes
   back to its original question and method. `missing-session`: `--resume <fresh random uuid>`; `logged-out`: the normal
   recipe with CLAUDE_CONFIG_DIR = a new empty mode-700 temp directory of the run that is removed afterwards, and with
   every auth variable absent from the child environment; the runner must fail before the spawn if the directory is not
   new and empty or any auth variable would be inherited. Each writes PROMPT_OK. Evaluator (NeedsHuman, facts): the order
   of `system/init` and `result`, `apiKeySource`, the error class and text head (scrubbed by the existing code), exit
   status. Say in your report whether the quota/guard/lock code assumes the dedicated profile, and how you kept INV-07.
6. Registry (`turns`, `method`), spec 11 §3.2 rows, spec 05 §17 and §5.5 references, spec 16 §13 row, in the same
   change. Remove the "method changes with the next tool change" notes. Markers must match (`probes list --check`). Add
   one decision (specs 05/11/16, next free numbers) that says what changed and why. No status changes.
7. Update `docs/` only where they describe these probes.

Report: files changed, every evaluator rule that changed (before/after), commands run with their result, what you could
not check, open questions. Max 80 lines.
