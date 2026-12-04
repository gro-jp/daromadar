# Running the live probes (step P)

This chapter is for the owner of a daromadar installation. It explains how to check the facts about a vendor CLI that
the specs could not verify, what that costs, and what to do with the results. The rules are in
[spec 11 §3.2 and §9](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md). If this page and the spec differ, the spec
wins.

Today the runner covers two groups: **C** (the Claude CLI, `claude` 2.1.332) and **M** (how the CLI talks to our MCP
server). The Codex, Antigravity and API groups (X, A, API) follow before milestone M6.

## What a probe is

A probe is one question about something we do not control: "does `--restricted` really stop a `CLAUDE.md` from being
loaded?", "does the CLI wait 25 seconds for a tool call?". The specs mark each such fact with `**Probe:**`. The registry
[`xtask/probes.toml`](../../xtask/probes.toml) lists every probe once, with its status and the milestones that wait for
it. Code must not depend on a probe that is still `pending`.

```bash
cargo xtask probes list            # every probe, and which milestones pending probes block
cargo xtask probes list --check    # is every marker in the specs mapped to a probe?
```

The milestones that wait for a probe are its `consumers`. A consumer `M2` means that M2 cannot start while the probe is
`pending`. A consumer `M2:close` means that M2 may start, but cannot close until the probe has actually run: `pending`
blocks the close, and so does `not-run` (leaving such a probe out needs an owner decision that removes the consumer).
`probes list` prints `blocked: M2 cannot close while pending: …` (or `… while not run: …`) for it. This works for
branch names too (`m6-codex:close`, `m3-nuqta-core:close`).

The milestone close checklist enforces it (spec 11 §7.3 item 5):

```bash
cargo xtask invariants --milestone M2   # exits 1 and names each probe while one keeps M2 from closing
```

It fails while a probe whose consumers name the milestone or one of its branches (`m2-…` for M2) is `pending`, or one
named with `:close` is `not-run`. The same command also fails while a red-team row placed at that milestone has no
test (see [the red-team check](red-team-check.md)).

A probe run does four things:

1. It starts a small MCP server on 127.0.0.1 with a fresh token. The server offers four test tools (`probe_echo`,
   `probe_sleep`, `probe_big`, `probe_effect`) and logs every request. PR-16-11 alone gets a fifth one,
   `probe_slow_effect`, and in one of its turns the server drops the connection of that call. PR-16-08 alone gets the
   schema tools: every input schema that [spec 16 §5.4](../../specs/16-MCP-SERVER-AND-TOOLS.md) publishes, as a tool
   named `probe_schema_<tool>` that does nothing and returns a fixed text.
2. It starts the CLI with the exact command line, environment and files that
   [spec 05 §4 and §5](../../specs/05-PROVIDERS-AND-ROUTING.md) prescribe, sends one short prompt and records
   everything.
3. For the lockdown probes (PC-1, PC-4) it first plants **canaries**: instruction files, a skill, a hook, a memory
   file and an MCP server entry that an unlocked CLI would load and that name themselves when they are loaded. They go
   into the dedicated profile directory and the turn directory's parent, never into your real home. Existing files are
   never read or overwritten; their canary is skipped and the verdict says so. The canaries are removed afterwards.
   A file that took the place of a canary meanwhile (the CLI or you saved one over it), or that was written to, is
   not deleted: the run names it, and you look whether canary text is still in it.
   Two canaries cannot be planted without writing the vendor's own state files: an MCP server in the profile's
   `.claude.json`, and a plugin. They are always listed as skipped, so PC-1 and PC-4 always end in `needs-human`, and
   you decide what their silence is worth.
4. It compares the recording with what the specs assume and prints a verdict: `pass`, `fail` or `needs-human`.

The runner records what the CLI does. It never assumes the answer, and it never changes `xtask/probes.toml`.

## What it costs: the quota cap

A probe that sends a prompt is a real model turn on your subscription. Each prompt is under 200 characters, but the
turns count against your plan's limits.

| selection | turns reserved |
|---|---|
| group C (21 probes) | 20 |
| group M (13 probes) | 6 |
| `--only PC-4 --only PC-8 --only PC-9 --only PR-16-08 --only P-CL-20` | 5 |
| `--only PC-4 --only PC-8 --only PC-9 --only PR-16-08` | 4 |

`system/init` needs a prompt: in all 13 sessions of the first run (2026-11-30) that got a prompt, `claude` 2.1.332
printed nothing before its first message, and the 5 started without one printed nothing for a minute. So PC-3 and PC-12
are one short turn each and PM-2 is two (spec 11 decision 57). Only PR-16-01b still starts without a prompt and ends
without `system/init`: the request log answers its question.

Every turn is counted in `<data>/probes/turns.toml` under a milestone label (`--milestone`, default `P`). `<data>` is
daromadar's data directory (step 1), so the count stays with the profile whose quota it counts: every worktree uses
the same one, and `cargo clean` does not reset it. The count is written **before** the CLI starts, so a crash counts
too much and never too little. If the count plus the selected probes would pass `--max-turns` (default 40 per label),
the command exits with status 1 and starts nothing. Only you raise the cap, on the command line. Some probes reserve a
turn they do not use (P-CL-07, P-CL-13, usually the second one of PC-2, and
P-CL-19's `missing-session` if the CLI reports the error before it gets the prompt), so the real number of
turns is at most the reserved one. `--milestone` accepts only real labels (`P`, `M0` to `M8`, or a branch that the
registry names), because every label has a count of its own. Two runs cannot go on at the same time, not even from two
worktrees: the second one is refused. A run with another data directory (a rehearsal) is refused too while one of the
same worktree goes on, because the captures of both are in `target/probes/`.

Earlier versions counted in `target/probes/turns.toml` of the repository. If that file still exists, `probes run`
refuses, also with `--dry-run`, because its turns would be forgotten. Move it:

```bash
mkdir -p -m 700 "$DATA/probes"                         # $DATA: see step 1
mv target/probes/turns.toml "$DATA/probes/turns.toml"
rm -f target/probes/turns.lock target/probes/turns.toml.lock
```

If `$DATA/probes/turns.toml` exists already (from another worktree), do not overwrite it. Add the old file's numbers
under `[counts]` to it, copy its `[[run]]` entries over, and delete the old file. The directory must have mode 0700; a
run refuses it if other users can enter it.

A missing ledger counts as 0. An existing one must hold a count: an empty file, an empty `[counts]` and a key that a
ledger does not have (a typo such as `[count]`) are errors, so that a slip of the editor does not start again at zero.

Using a subscription CLI through tooling also carries vendor-terms risk. Read
[spec 14 §9](../../specs/14-THREAT-MODEL.md) first.

## Step 1: log the dedicated profile in

The probes use their own Claude profile, separate from the one in `~/.claude`. `<data>` is daromadar's data directory:
`~/Library/Application Support/daromadar` on macOS, `~/.local/share/daromadar` on Linux, or what `DAROMADAR_DATA_DIR`
says.

```bash
DATA="$HOME/Library/Application Support/daromadar"        # macOS; see above for Linux
mkdir -p "$DATA/providers/claude/config"
chmod 700 "$DATA/providers/claude/config"
CLAUDE_CONFIG_DIR="$DATA/providers/claude/config" claude
```

In the CLI, type `/login`, finish the login in the browser, then `/exit`. This is the vendor's own login. It creates
its own credentials for this profile, and on macOS its own Keychain entry. daromadar and xtask never read, copy or
print them; they only pass `CLAUDE_CONFIG_DIR`. Do not copy credentials from another profile, and do not make the
directory a symlink to `~/.claude`: a run refuses symlinks in `providers/claude/config`, `run` and `probes`, and every
path that leads into your real `~/.claude`, `~/.codex` or `~/.gemini`. That goes for the entries of the profile too
(`projects`, `settings.json`, `skills`, `plugins`, `todos`, `.claude.json`, `.credentials.json`), because the CLI writes
there, and for the directories below `target/probes/raw/`, which may not be symlinks at all. A run also refuses what it
cannot compare: a path with `..`, a symlink that leads nowhere, and everything while `HOME` is not set.

Then check the version. The specs are written for 2.1.332:

```bash
claude --version
```

## Step 2: dry run

```bash
cargo xtask probes run C --dry-run
```

This prints every command line, every environment variable and every file of the group, and at the end the number of
turns, how many are used already and whether the cap allows them. It starts nothing, writes nothing, counts nothing and
does not look into the profile directory. Read the output and check:

- the first word of each `argv:` line is the `claude` you expect. By default it is the first `claude` on your `PATH`;
  `--cli-bin <file>` names another one. A path that is missing or not executable is an error. Nothing else is tried.
  Name the versioned file with `--cli-bin` (for example `~/.local/share/claude/versions/2.1.332`): `~/.local/bin/claude`
  is a symlink that the installer moves to a new version, and once moved between two runs (spec 05 §4.3, P-CL-12).
  daromadar itself runs the resolved file for the same reason.
- `CLAUDE_CONFIG_DIR` is the dedicated profile.
- the last line reads `20 turn(s) to reserve`.

Tokens are shown as `REDACTED`.

## Step 3: run

```bash
cargo xtask probes run C --milestone P      # at most 20 turns, about 20 minutes
cargo xtask probes run M --milestone P      # reads group C's captures, so run it second; at most 6 turns
```

One probe alone, or a few:

```bash
cargo xtask probes run --only PC-1 --milestone P
cargo xtask probes run --only PC-6 --only PC-7 --milestone P     # PC-7 resumes PC-6's session
cargo xtask probes run --only PC-7 --milestone P                 # the session of an earlier PC-6 run
```

The five turns that the owner approved on 2026-12-02 (spec 11 decision 59) are one command. Check it with `--dry-run`
first: each probe must say `1 turn(s) reserved`, and with the count of that day (30 of 40) the last line reads
`dry run: 5 probe(s), 5 turn(s) to reserve under milestone P, 30 of 40 used: would fit; nothing was spawned`. Name the
versioned file, the target of the `claude` link on your `PATH`, and not the link itself, so that an update of the link
during the run cannot change the binary (owner decision of 2026-12-02).

```bash
cargo xtask probes run --milestone P --cli-bin <versioned claude 2.1.332 file> --model claude-sonnet-5-5 \
  --only PC-4 --only PC-8 --only PC-9 --only PR-16-08 --only P-CL-20 --dry-run
```

Those five turns ran on 2026-12-03 and all met the plan's weekly limit after init (count 35 of 40). Only P-CL-20 was
answered. The owner let M2 start anyway (spec 11 decision 62): PC-4, PC-8, PC-9 and PR-16-08 have the consumer
`M2:close` and run again after the weekly reset, before M2 closes. They must actually run: `not-run` does not let M2
close, and a `refuted` or `changed` result that changes an M2 exit test goes back to the owner first. The same command
without `--only P-CL-20` reserves 4 turns, and its dry run should say `35 of 40 used: would fit`. If the count is not
35, find out which turns were counted before you go on.

If your plan's limit for the default model is used up, every turn ends in a limit error. `--model <model>` (for example
`--model claude-sonnet-5-5`) names another one for all turns of the run. Run PC-6, PC-7 and P-CL-10 with the same model.
The same helps when the default model refuses a prompt: on 2026-11-30 a vendor safety classifier stopped Fable 5.1 in 4
of 10 turns (`system/model_refusal_fallback` in `stdout.jsonl`), and the fallback model's reply then answers nothing.

PC-7 and P-CL-10 need a PC-6 run with a session id and a result. They take the newest one that ended well; a run that
failed, was stopped or left an empty directory does not hide an earlier good one. If there is none, the command refuses
before it starts or counts anything. PC-7 compares the totals of PC-6's turn with its own, so it runs before P-CL-10
and refuses a PC-6 session to which an earlier PC-7 or P-CL-10 added a turn: run PC-6 again, in the same command or
before. The same when it cannot tell, because the directory of such a run is empty or cannot be read, or its capture
had to be kept in the data directory. If the CLI
updates itself during a run, the run ends before the next turn is counted, the capture of a turn during which it changed
is marked incomplete, and P-CL-12, if it was selected, still runs and records the change. If PC-6 is part of the same command and fails, PC-7 and P-CL-10 are left out, no
turn is counted for them, the other probes run, and the command ends with status 1. The probes without a turn of their
own (PC-5, PM-1, PR-16-01 and others) read the run that this command made of each probe they depend on, or else the
newest whole run. The command says so when that is not the newest run, or when there is none. Only runs of the same CLI
binary (its SHA-256) and the same data directory count: after an update of the CLI, or after a rehearsal with a fake
one, run PC-1 or PC-6 again. The newest run is the one with the latest time in its name, so a run is refused when the
clock is behind the newest one.

A probe that cannot run costs nothing: that its captures have a place, that its canaries can be planted and that the
session is there is checked before its turns are counted.

Do not use the same profile in another `claude` while a run is in progress. The run holds the profile's lock
(`<data>/run/provider-claude.lock`), which daromadar respects, but a `claude` you start yourself does not.

Each probe prints one line, for example:

```text
PC-13 needs-human --effort low accepted; no init or result field shows the applied effort; only low was exercised
```

| verdict | meaning |
|---|---|
| `pass` | the recording answers the question and matches the spec |
| `fail` | the recording answers the question and contradicts the spec. This is a result, not an error of the tool |
| `needs-human` | a recording you have to read, an incomplete run, or a question one run cannot answer. `turn not completed: …` means a login, plan-limit, network or server problem, or a CLI that something else killed: run the probe again |

A verdict is never `pass` or `fail` because of something outside the question. These are always `needs-human`:

- The turn failed for a login, a plan limit, an overload or another API error, also when the tool call had run.
- The CLI did not start, or something stopped it, also a signal from elsewhere in PC-10. A record with a gap
  (`incomplete` in `exit.toml`) is named in the summary.
- The probe server answered with an error of its own, not in time or not at all: a tool call in PC-8, PC-9 and PR-16-04,
  the connection in PC-1 and PR-16-01.
- The model chose other parameters than the prompt asked for: another size in PC-9, another duration in PC-8, PC-10
  or PR-16-04, not two calls in PC-6, no call in PR-16-01. The summary says which. Run the probe again.
- The run is of another version of the CLI than 2.1.332, by `--version` or by `system/init`. The summary names it.
- PC-7 or P-CL-10 resumed a PC-6 session whose turn had failed, or another session, or the reply does not show that the
  conversation was restored (the prompts ask for the texts of PC-6's calls). P-CL-10 calls a session missing only within
  an hour of PC-6's turn, because the CLI deletes old ones.
- Something only looks like an answer: the word CANARY in a compound (PC-1, PC-4), a `NONE` that is not the end of the
  reply (PC-4), a request without the client's token (PM-1, PM-2: any program on your machine can send one).

A `fail` stays a `fail` when what was seen before the turn went wrong proves it: a violation in `system/init` (PC-1,
PC-3, PC-14, PM-2), a canary that was loaded (PC-1, PC-4), or requests in the server log (an `Origin` header in PM-1,
a retry loop that goes on in PM-2).

You can stop a run with Ctrl-C (or Ctrl-\, SIGTERM, or by closing the terminal). It stops the CLI and every process of
the CLI's process group, removes the token file and the canaries, keeps what was recorded, and exits with status 130.
The turn stays counted. A process that the CLI started in a process group of its own (a detached helper or an updater)
is not stopped, at the normal end of a run as well, and the run does not notice it. If you want to be sure, look for it
with `ps ax | grep <data>`.

What a turn printed is kept, whatever goes wrong after it, and also when nobody reads the command's output any more
(`probes run ... | head`). If the token file cannot be removed, the request log cannot be read or lost a line, the
server is gone or a file cannot be written, the recording is written first. Then the command stops with that error and
names the directory. If `target/` takes no files any more (a full disk, one that was unmounted), the recording goes to
`<data>/run/probe-<id>-<timestamp>/capture/`, and the error names that place. Read it:

- `could not remove the token-bearing file`: delete the file yourself. Its token is worthless once the command has ended.
- `canary: could not remove`: delete the files it names.
- `the capture is in … instead`: move that directory to `target/probes/raw/<id>/<timestamp>/`.
- Anything else: something is missing from the recording, and `exit.toml` lists it under `incomplete`. Other probes do not
  take such a recording for a whole one.

In all these cases no verdict was written. Run the probe again if you need one.

Only `kill -9` or a power loss leaves something behind: a running `claude`, `mcp.json` in the turn directory (its token is
worthless once the run has ended, because the server is gone) and the canaries. The canaries of PC-1 and PC-4 are the files
the dry run lists; delete the ones whose text contains `canary` (in any case), and the directory
`<data>/run/probe-<id>-<timestamp>/`. If you forget, the next run skips those canaries and names them.

## Step 4: where the output is

Everything but the turn count (`<data>/probes/turns.toml`) lands under `target/probes/`, which git ignores.

```text
target/probes/
├── run.lock                          one run of this worktree at a time
├── server/server-<timestamp>-<pid>.jsonl   the MCP server's request log
└── raw/<id>/<timestamp>/
    ├── verdict.toml                  verdict, summary, evidence
    ├── claude_resume_cumulative_usage.jsonl   (PC-7 only) PC-6's stdout, then PC-7's
    ├── meta.toml
    └── <variant>/                    one started CLI ("main", "sigint", …)
        ├── argv.json  env.json  stdin.jsonl  stdout.jsonl  stderr.log
        ├── exit.toml                 exit, signals, timings, notes of the runner, under `incomplete` what
        │                             is missing (normally nothing), under `source` the CLI binary's
        │                             SHA-256 and the data directory
        ├── server.jsonl              the MCP requests of this variant
        ├── canaries.toml             planted, skipped, and what was seen
        ├── turn-files/               the generated files, the token replaced by REDACTED
        └── meta.toml
```

The raw files are **not** scrubbed. They hold paths of your machine and account fields that the CLI printed. Never
commit them. The probe server's token is never in them, and the request log holds `REDACTED` for every value that looks
like a credential.

The turn directories `<data>/run/probe-<id>-<timestamp>/` stay after the run, without `mcp.json`, because PC-7 and
P-CL-10 resume a session from them. Delete them when the group is done. The same goes for
`<data>/providers/claude/config/projects/<turn directory>/`, which the CLI fills with the session's transcript; the run
says so when it leaves that directory in place.

## Step 5: turn a capture into a fixture

`cargo xtask fixtures scrub` replaces ids, tokens, home paths, e-mail addresses, host names and absolute times
([spec 11 §9](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) lists the rules). The registry's `fixture` key says where
the result goes. The target directory must be empty or missing, because a fixture is replaced whole:

```bash
cargo xtask fixtures scrub target/probes/raw/PC-1/<timestamp> \
  --out crates/daromadar-providers/testdata/probes/claude/PC-1
cargo xtask fixtures check
git diff --stat && less crates/daromadar-providers/testdata/probes/claude/PC-1/main/stdout.jsonl
```

PC-7's fixture is the file `claude_resume_cumulative_usage.jsonl` that its raw directory holds: the two streams of PC-6
and PC-7, scrubbed together, so that their session ids stay equal. Scrub PC-7's whole raw directory like PC-1's above; do
not build the file by hand.

For the MCP probes of group M the fixture is one request log per scenario
(`crates/daromadar-mcp/testdata/probes/<client>-<version>/<scenario>.jsonl`, spec 16 §13). Collect the logs first, then
scrub them together:

```bash
mkdir -p target/probes/raw/mcp-claude
cp target/probes/raw/PC-1/<timestamp>/main/meta.toml   target/probes/raw/mcp-claude/
cp target/probes/raw/PC-1/<timestamp>/main/server.jsonl target/probes/raw/mcp-claude/echo.jsonl
cargo xtask fixtures scrub target/probes/raw/mcp-claude \
  --out crates/daromadar-mcp/testdata/probes/claude-2.1.332
```

The request log holds `REDACTED` instead of the bearer. The scrubber writes the fixed placeholder bearer (`dmcp_` and
43 `A`) on the requests that authenticated, so that a replay of the fixture authenticates too.

For the rmcp self-test of PR-16-06 the directory is `crates/daromadar-mcp/testdata/probes/rmcp-<version>/`, with the
self-test's `stdout.jsonl` and the server log. PC-5 has no capture of its own: its fixture holds the whole streams of
other probes that carry `rate_limit_event`s, one of them a turn that met the weekly limit
(`claude_rate_limit_before_answer.jsonl`). Copy each stream into one directory with a `meta.toml` that says where it
came from, and scrub that directory, as for the request logs above.

Read every scrubbed file before you commit it. The check finds known shapes of personal data; it cannot know everything.
Never edit a captured file by hand: if something is left in it, fix the scrub rule and scrub again, or leave the capture
out. Two examples from step P (spec 11 decision 60):
- a limit notice (`You've hit your … limit · resets Dec 7 at 11am (<your zone>)`) names your time zone, in the
  `assistant` line and the `result`. Its local reset time, with the UTC times of the capture, gives your UTC offset too.
  Since `scrub_version` 2 the scrubber writes `resets LOCAL-TIME (TIME-ZONE)`, and `fixtures check` fails on a notice
  that still has either. Look at the notice anyway: a new wording may need a new rule.
- `claude auth status --json` when logged in holds your plan tier, subscription type and an organisation name built
  from your e-mail address. No rule removes these, so that capture stays out.

After a rule change, `cargo xtask fixtures scrub` without arguments scrubs every committed fixture again and writes the
new `scrub_version` into its `meta.toml`; `fixtures check` fails on a fixture with an older one.

## Step 6: write the result down

Edit the probe's entry in `xtask/probes.toml`:

```toml
status = "confirmed"      # confirmed | refuted | changed | not-run
result = "2026-12-01: init gate passes under the full recipe; planted canaries silent; baseline recorded; profile MCP server and plugin not proven"
```

`verdict.toml` has a one-line summary you can start from. A verdict never sets a status: you do.

- `confirmed`: the spec is right. Usually a `pass`, or a `needs-human` you have read.
- `refuted` or `changed`: update the owning spec **first** (with an entry under its "Decisions taken"), in the same pull
  request. No code may depend on the old text.
- `not-run`: you decided not to run it. Say why in `result`.

Things a verdict does not cover:

- PC-1 and PC-4: read `canaries.toml`. The instruction-file and skill canaries mean something only in PC-4, where the model
  is asked to quote them. The memory canary's file name (`MEMORY.md`) is not in the research record, so its silence is weak
  evidence. For the profile's MCP server and a plugin there is no canary at all: write in `result` that these two were not
  proven (owner decision, spec 11 decision 53).
- PC-3: the summary says whether `--safe-mode` drops the `--mcp-config` server. Whether it drops `--settings` hooks is not
  tested; the owner narrowed the question to the server (2026-12-02), so this half stays unmeasured.
- PC-8: the call is 75 s, answered in one JSON body. Without the per-server `timeout` the client would give up after
  60 s, so a `pass` shows that the `timeout` is honoured, and also that a call above the inline wait completes. A call
  of another length, or one answered as a stream, only shows the second part (the 25 s call of 2026-11-30 did that).
- PC-13: only `--effort low` is run. The probe stays pending until M6, which is the first milestone that sets an effort
  for Claude (owner decision 2026-12-02).
- PR-16-04: a 90 s streamed call that succeeds answers the question as the owner narrowed it (2026-12-02). Whether a
  keep-alive comment counts as the first byte is not measured.
- P-CL-07 (a plan limit in the middle of a turn) and P-CL-12 (an update in the background) are `not-run`: neither can be
  provoked. Look at them again when you first see such an event during a run.
- PC-14: with `--json-schema` a tool-less turn lists the tool `StructuredOutput`, so a `fail` is expected. Claude never
  gets the flag (spec 05 §13).
- PR-16-11: read the two variants in the evidence. `sigterm` is a SIGTERM during a destructive call, `dropped` a
  connection that the server closed during one. A variant whose precondition was not met (no call, or nothing interrupted
  it) says nothing. A second call with another `toolUseId` is the model's own, not a repeat of the client.
- P-CL-20: the `initialize` control request is the first stdin line, then the runner waits for `system/init` or the
  request's `control_response` (and 2 s more for init after the `control_response`), and then writes the prompt. The
  summary starts with the answer: `tools reported before the prompt: yes, via …` or `no`. It is always `needs-human`:
  read which came before the prompt and what each lists. The evidence names the keys of the `control_response`, never
  their values. The raw `stdout.jsonl` keeps the whole answer, which can name your account: read it before a fixture
  is made from it. In the run of 2026-12-03 its `account` held the login's e-mail address, an organisation name built
  from it and the subscription type. The scrubber replaces the address but keeps the subscription type, so that capture
  stays out, like the logged-in `auth status` capture.
- PR-16-08: the turn offers the 31 schema tools besides the four probe tools, and the prompt asks for one call that
  uses `propertyNames` (`env` of `workspace_exec`) and one that uses `format` (`artifact_id` of `artifact_read`). A
  `pass` needs every listed tool in `system/init`, both calls in the server log, a successful result and exit status 0.
  A `fail` is a listed tool missing from init, or an error that names a schema or a tool (for example
  `tools.20.custom.input_schema`) without a login, limit, overload or network problem to explain it.
- P-CL-19: `missing-session` resumes a session id that was made up. In `logged-out`, `CLAUDE_CONFIG_DIR` is a new, empty
  directory that the run makes under `<data>/run/` and removes, and no auth variable is passed. `HOME` stays yours, as in
  every turn; whether the CLI finds a login kept elsewhere under `HOME` was not researched. A turn that succeeds is
  reported as "did not ask its question", and so is one that met a plan limit or an API outage. daromadar itself reads no
  credential. After a SIGKILL or a power loss the directory can remain, as
  `<data>/run/probe-P-CL-19-<timestamp>/empty-profile-…/`; you may delete it. If it could not be removed at the end of the
  turn, the run says so and goes on.
- PM-2: a `pass` needs the whole watch of 15 s after `system/init` (`watch_complete` in `exit.toml`) and exit status 0. A
  loop is more than 5 requests that go on in one phase: before the prompt was written, or after it.
- PM-1, PM-2 (which also stands for PR-16-05), PR-16-07, PR-16-08 and PR-16-12 ask about Claude only. The same questions
  about Codex and Antigravity are the entries PX-10 and PA-10, which wait for those groups (before M6).
- PR-16-02, PR-16-03 and PR-16-09 stay `needs-human` until the Codex and Antigravity captures exist.
- PC-5, PC-11, P-CL-07, P-CL-12 and P-SYS-01 record formats or events. Read the evidence in `verdict.toml`.
- P-SYS-01 on Linux: nobody needs to run it by hand. The slow test `p_sys_01_records_the_linux_formats` runs its recipe
  in the nightly slow tier on `ubuntu-24.04` (or start the nightly workflow by hand). A green run means that field 22
  of `/proc/<pid>/stat` is a number, `/proc/<pid>/exe` is the wrapper's interpreter, the boot id is a UUID, and `ps`
  with `TZ=UTC LC_ALL=C` prints the start in UTC as `Www Mmm dd hh:mm:ss yyyy` and the wrapper's name as its command.
  A red run prints every record. The run of 2026-12-03 was green, and spec 05 §3.2 holds the formats. A green run
  keeps no raw text.
- P-CL-13 measures only captures whose turn succeeded and whose CLI did not exit before stdin was closed. How many it left out is in the evidence.

Then run the checks and open a pull request with the fixtures, the registry entries and any spec changes:

```bash
cargo xtask probes list --check
cargo xtask fixtures check
```

## How the tooling itself is tested

No test starts a vendor CLI. Unit tests use a scripted process spawner. The checks are tested on synthetic captures:
`xtask/src/probes/checks/outside_tests.rs` damages the captures of every check with login, plan-limit and API errors,
CLIs that do not start and interrupted runs, and requires `needs-human`. It also holds the right facts with the wrong
parameters, and for the probes that answer in their summary it requires that a damaged capture does not give that
answer. A new check needs its rows in that table, and an exception needs its reason there. The end-to-end tests
(`xtask/src/probes/run/e2e.rs`, slow tier) run `probes run` against the shell script
`xtask/testdata/probes-fake-cli/claude`, which talks to the real probe server with `curl`. The script is always passed
with `--cli-bin`, the data directory is temporary, and the only `claude` on the test's `PATH` is a decoy that must never
run. One of them stops a run in the middle of a turn with each signal and checks that nothing is left behind, another
one runs with nobody reading the output.

```bash
cargo nextest run -p xtask --lib                  # fast tier
cargo nextest run -p xtask --lib --profile slow   # includes the end-to-end tests
```
