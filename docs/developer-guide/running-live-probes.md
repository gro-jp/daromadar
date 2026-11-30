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

A probe run does four things:

1. It starts a small MCP server on 127.0.0.1 with a fresh token. The server offers four test tools (`probe_echo`,
   `probe_sleep`, `probe_big`, `probe_effect`) and logs every request.
2. It starts the CLI with the exact command line, environment and files that
   [spec 05 §4 and §5](../../specs/05-PROVIDERS-AND-ROUTING.md) prescribe, sends one short prompt and records
   everything.
3. For the lockdown probes (PC-1, PC-4) it first plants **canaries**: instruction files, a skill, a hook, a memory
   file and an MCP server entry that an unlocked CLI would load and that name themselves when they are loaded. They go
   into the dedicated profile directory and the turn directory's parent, never into your real home. Existing files are
   never read or overwritten; their canary is skipped and the verdict says so. The canaries are removed afterwards.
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
| group C (19 probes) | 16 |
| group M (13 probes) | 1 |

Every turn is counted in `target/probes/turns.toml` under a milestone label (`--milestone`, default `P`). The count is
written **before** the CLI starts, so a crash counts too much and never too little. If the count plus the selected
probes would pass `--max-turns` (default 40 per label), the command exits with status 1 and starts nothing. Only you
raise the cap, on the command line. Some probes reserve a turn they do not use (P-CL-07, P-CL-13, usually the second
one of PC-2), so the real number of turns is at most the reserved one. `--milestone` accepts only real labels (`P`,
`M0` to `M8`, or a branch that the registry names), because every label has a count of its own. Two runs cannot go on
at the same time: the second one is refused.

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
directory a symlink to `~/.claude`: a run refuses symlinks in `providers/claude/config` and `run`, and every path that
leads into your real `~/.claude`, `~/.codex` or `~/.gemini`.

Then check the version. The specs are written for 2.1.332:

```bash
claude --version
```

## Step 2: dry run

```bash
cargo xtask probes run C --dry-run
```

This prints every command line, every environment variable and every file of the group, and at the end the number of
turns and whether the cap allows them. It starts nothing, writes nothing, counts nothing and does not look into the
profile directory. Read the output and check:

- the first word of each `argv:` line is the `claude` you expect. By default it is the first `claude` on your `PATH`;
  `--cli-bin <file>` names another one. A path that is missing or not executable is an error. Nothing else is tried.
- `CLAUDE_CONFIG_DIR` is the dedicated profile.
- the last line reads `16 turn(s) to reserve`.

Tokens are shown as `REDACTED`.

## Step 3: run

```bash
cargo xtask probes run C --milestone P      # at most 16 turns, several minutes
cargo xtask probes run M --milestone P      # reads group C's captures, so run it second; one turn
```

One probe alone, or a few:

```bash
cargo xtask probes run --only PC-1 --milestone P
cargo xtask probes run --only PC-6 --only PC-7 --milestone P     # PC-7 resumes PC-6's session
```

Do not use the same profile in another `claude` while a run is in progress. The run holds the profile's lock
(`<data>/run/provider-claude.lock`), which daromadar respects, but a `claude` you start yourself does not.

Each probe prints one line, for example:

```text
PC-12 pass --no-chrome accepted with the full recipe (init arrived)
```

| verdict | meaning |
|---|---|
| `pass` | the recording answers the question and matches the spec |
| `fail` | the recording answers the question and contradicts the spec. This is a result, not an error of the tool |
| `needs-human` | a recording you have to read, an incomplete run, or a question one run cannot answer. `turn not completed: …` means a login, plan-limit or server problem: run the probe again |

You can stop a run with Ctrl-C (or SIGTERM, or by closing the terminal). It stops the CLI and everything the CLI started,
removes the token file and the canaries, keeps what was recorded, and exits with status 130. The turn stays counted.

Only `kill -9` or a power loss leaves something behind: a running `claude`, `mcp.json` in the turn directory (its token is
worthless once the run has ended, because the server is gone) and the canaries. The canaries of PC-1 and PC-4 are the files
the dry run lists; delete the ones whose text contains `canary` (in any case), and the directory
`<data>/run/probe-<id>-<timestamp>/`. If you forget, the next run skips those canaries and names them.

## Step 4: where the output is

Everything lands under `target/probes/`, which git ignores.

```text
target/probes/
├── turns.toml                        the turn count per milestone label
├── server/server-<timestamp>.jsonl   the MCP server's request log
└── raw/<id>/<timestamp>/
    ├── verdict.toml                  verdict, summary, evidence
    ├── claude_resume_cumulative_usage.jsonl   (PC-7 only) PC-6's stdout, then PC-7's
    ├── meta.toml
    └── <variant>/                    one started CLI ("main", "sigint", …)
        ├── argv.json  env.json  stdin.jsonl  stdout.jsonl  stderr.log
        ├── exit.toml                 exit, signals, timings, notes of the runner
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

Read every scrubbed file before you commit it. The check finds known shapes of personal data; it cannot know everything.
Never edit a captured file by hand: if something is left in it, fix the scrub rule and scrub again.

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
  tested.
- PC-8: a 25 s call shows that a call above the inline wait completes. It does not show that the per-server `timeout` is
  honoured, because the default timer is 60 s.
- PC-13: only `--effort low` is run.
- PM-2 also stands for PR-16-05, which asks about **every** client, and PR-16-07 asks for each client's view. The run
  covers Claude only and puts Claude's answer in the summary. Do not set either entry to `confirmed` before the Codex and
  Antigravity groups have run.
- PM-1, PR-16-02, PR-16-03 and PR-16-09 stay `needs-human` until the Codex and Antigravity captures exist.
- PC-5, PC-11, P-CL-07, P-CL-12 and P-SYS-01 record formats or events. Read the evidence in `verdict.toml`.

Then run the checks and open a pull request with the fixtures, the registry entries and any spec changes:

```bash
cargo xtask probes list --check
cargo xtask fixtures check
```

## How the tooling itself is tested

No test starts a vendor CLI. Unit tests use a scripted process spawner. The end-to-end tests
(`xtask/src/probes/run/e2e.rs`, slow tier) run `probes run` against the shell script
`xtask/testdata/probes-fake-cli/claude`, which talks to the real probe server with `curl`. The script is always passed
with `--cli-bin`, the data directory is temporary, and the only `claude` on the test's `PATH` is a decoy that must never
run. One of them stops a run in the middle of a turn with each signal and checks that nothing is left behind.

```bash
cargo nextest run -p xtask --lib                  # fast tier
cargo nextest run -p xtask --lib --profile slow   # includes the end-to-end tests
```
