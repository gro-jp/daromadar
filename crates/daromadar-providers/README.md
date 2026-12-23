# daromadar-providers

Runs one model turn at a time through the official command-line tools of the owner's AI subscriptions (`claude`, `codex`, `agy`) or through an API provider, parses their output streams and token usage, and routes turns between providers when a quota runs out.

- **Status:** in progress in milestone M2 (Claude), complete in M6 (Codex, agy, API providers, multi-provider routing) ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Built so far: the turn types, the events, the `ProviderHarness` trait and the process and filesystem ports, the quota state machine, the provider profile row with the `ProviderStateStore` trait (certification included) and its in-memory store, the profile digests, the audit facts, the self-test report and init baseline types, the router's request and decision types, the Claude terms quote set with its digest, the shared CLI machinery with the `system` module (spawning, framing, the interrupt ladder, the timers, the boot reaper), the claude-only `routing.toml` (schema, validation, template) and the `Router` with the pure `decide` function. The Claude adapter (stream parser, init gate) comes next in M2. `testdata/probes/claude/` holds the scrubbed captures of build step P (one directory per probe, spec 11 §9), which the parser and init-gate tests will replay.
- **Defined by:** [spec 05](../../specs/05-PROVIDERS-AND-ROUTING.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 27). It depends on `daromadar-types` only.
- **Kind:** lib (a daromadar runtime library that may do I/O; only its `system` module does).
- **Licence:** MIT OR Apache-2.0.

## What is in the crate

| module | what it holds | spec 05 |
|---|---|---|
| `types` | `TurnRequest` (one turn attempt), `TurnInput`, `ToolExposure` (the MCP endpoint of a CLI turn), `TurnReceipt`, `TurnEnd`, `ProviderError` and its classes, `LockdownReport`, `VendorSessionRef`, `UsageSnapshot`, `ProviderKind`, `AuthMode` | §2 |
| `events` | `ProviderEvent`, `ProviderEventSink`, `WarningCode`, `InitSnapshot` (the checked fields of a Claude `system/init`) | §2.1 |
| `harness` | `ProviderHarness`, `ProviderCapabilities` (which also makes an attempt's gate), `ResumeContext` and `ResumeVerdict`, `LoginStatus` and its two profile columns, `TurnSignal`, `HealthReport` | §3.1, §4.9, §14.4 |
| `ports` | `ProcessSpawner`, `TurnDir`, `ProfileLocks`, `LogScrubber`, `ProcessInspector`, `EnvSecretSource` | §3.2 |
| `quota` | `QuotaWindow`, `ProviderState`, `RateLimitObservation`, `ProviderStatusRow`, `StatusEvent`, `transition` (the §10.3 table), `effective_state`, `blocked_until` | §10 |
| `state` | `ProviderProfileRow` (one field per `provider_profiles` column), `ProviderStateStore` (with `certify`, the one write of a certification), `MemProviderStateStore`, `config_digest`, `baseline_digest`, `certifies` | §3.3, §4.4, §4.10 |
| `facts` | `ProviderAuditFact`: what the harness and the store cause, as data, for the runtime to turn into audit events | §16 |
| `reports` | `SelfTestReport`, `BaselineDifference`, `InitBaseline` (the claude baseline; codex and agy arrive with M6) | §4.10 |
| `router` | `Router` (`route`, which returns a store failure as an error, never as a decision), `decide` (the pure §12.2 algorithm) | §12 |
| `router_api` | `RouteRequest`, `RouteNeeds`, `RouteDecision`, `SkipReason`, `Harnesses` | §12.1 |
| `routing` | `RoutingConfig::parse` (every §11 rule of the claude-only file; all problems with key path, line and column), `TEMPLATE` (the file `init` writes, `config/routing.example.toml`), `resume_enabled`, `ProviderConfig::snapshot` | §11 |
| `terms` | `TERMS_QUOTE_SETS` (the Claude quote set of §15.1, version 1), `terms_digest`, `terms_acknowledged` | §4.4, §14.4, §15 |
| `contract` | `assert_provider_state_store_contract!` (feature `test-util`) | Tests |
| `cli` | the shared CLI machinery: `CliMachinery` (one per CLI provider) runs one attempt for an adapter's `CliProtocol`; `profile` (profile directories, the profile lock), `env` (the child environment allowlist), `turn_dir` (the per-call scratch directory and `child.pid`), `binary` (candidates, change detection, `--version`), `stream` (framing), `stop` (stop causes and the interrupt ladder), `reaper` (the boot reaper) | §4 |
| `system` | `TokioProcessSpawner`, `FsTurnDir`, `FsProfileLocks`, `OsProcessInspector`, `resolve_binary`: the only code that spawns, signals or touches the filesystem | §3.2, §4.3 |
| `fakes` | `ScriptedSpawner`, `MemTurnDir`, `MemProfileLocks`, `FakeProcessInspector`, `PatternLogScrubber`, `TokioClock` (feature `test-util`) | §3.2, Tests |

The vendor-session resume (`resume = true` for claude, spec 05 §4.11 conditions 1 to 9) arrives with M2b; until then
`ResumeContext.resume_enabled` is false for claude and every turn replays. The in-process tool path of the API
providers (`ToolExposure::InProcess`), `Router::hold` and routing reload arrive with `m6-router`.

## How routing works

- **`routing.toml` holds only `claude` until `m6-router`.** `RoutingConfig::parse` reads the file at boot and checks
  every rule of spec 05 §11 that applies to it. Three interim errors name the milestone that lifts them: another
  provider id or kind (M6; also for an id that a chain or `tribunal.reviewers` names without a table), `[providers.claude] resume = true` (M2b) and `auth = "oauth_token"` (M4, the token
  lives in the vault). Removed key names from earlier drafts (`turn_timeout_ms`, `mcp_tool_timeout_ms`, …) are
  errors that name their replacement; any other unknown key is an error too.
- **Errors never quote values.** Each error names the key path and the line and column, and says what was expected.
  It never repeats the value it rejected, because a value typed into the wrong key may be a secret (spec 10 §9.2).
  The file is parsed into toml's spanned tree and walked by hand for that reason: serde's own messages quote the
  value. Every problem in the file is reported, sorted by position.
- **Claude never resumes a vendor session before M2b.** The template sets `[sessions] resume = true` and leaves out
  claude's own `resume` key, whose default is false until M2b, so `RoutingConfig::resume_enabled` is false and
  every turn replays the transcript. After the M2b upgrade the same file resumes without an edit.
- **`decide` is a pure function.** It takes the configuration, the harness capabilities, the profile rows, the status
  rows, the held set and the request, with `now` from the request. It walks the role's chain and skips a provider
  for the first reason that applies, in the order of §12.2: excluded, disabled (`enabled = false`, or a stored state
  that is still `disabled` because §10.3's `config on` has not moved the row to `uncertified` yet), held, terms not
  acknowledged for the shipped quote set, unattended not allowed, a missing capability, not certified (the status
  row, a certified pair that is absent or differs from the resolved binary, or a baseline without an
  `apiKeySource` for the configured auth mode), keyring locked, logged out, vault sealed, exhausted, backing off,
  or over the reserve. With nothing eligible it waits for the earliest reset (`WaitUntil`, never at or before now),
  then for the vault, then for a login, and otherwise fails the run (`NoEligibleProvider`).
- **`Router::route` reads the store once per call.** It loads the status rows and the profiles of the configured
  providers through `ProviderStateStore`, then runs `decide`. It returns `Result<RouteDecision, StoreError>`: a
  store failure is returned as `Err` and never turned into a decision (spec 05 decision 89). Spec 12 retries the
  step after a store failure (`Unavailable`, `Backend`) but ends the run on `NoEligibleProvider`, so a short
  database outage must not look like a routing answer.

## How the state behaves

- **Quota state is per row and needs no timer.** `provider_status` holds one row per quota window plus a `provider`
  row for provider-wide states (login, certification, backoff, disabled). A row whose reset or backoff time has
  passed reads as `available`; the next event for it writes it back. The provider's state is its worst row. A
  rejection without a reset time blocks the window for 15 minutes, doubling up to 4 hours (both from
  `routing.toml`), and a successful turn resets that exponent. Transient errors back off 2 s, doubling up to 5
  minutes.
- **A lockdown violation is sticky.** It makes the provider `uncertified`. Until a canary passes, the row keeps
  `last_error_class = lockdown_violation` and the violation's time through every other event (auth failures,
  config drift, Static self-tests, a login, switching the provider off and on), so the canary it needs stays due.
  For an API provider a passed Static self-test is enough.
- **An auth failure logs a CLI provider out.** `apply` sets `provider_profiles.login_status` to `logged_out` (or
  `keyring_locked`) in the same change.
- **Every change records its audit facts.** `apply` records `provider.status_changed` for each row whose state
  changed (a row whose state stays, such as a second violation on an `uncertified` row that only moves
  `observed_at_ms`, records none); `save_profile` records `provider.terms_acknowledged` when the three terms columns
  change and `provider.login_changed` when the login state or the auth mode changes (`unknown` records nothing). The mem store
  keeps them for `facts()` and `drain_facts()`. `MemProviderStateStore::apply_sync` returns them instead, for spec
  13's `MemControlStore`, which decertifies a provider from `abandon_turn` under its own lock and appends the facts
  in its own transaction. `apply_sync_with` takes that append as a closure and writes the rows only if it
  succeeds, so a failed audit append leaves the provider rows as they were.
- **A certification is one write.** `certify(row, event, now_ms, fact)` saves the profile row with the new certified
  pair, `init_baseline` and self-test columns, applies the passed self-test to the status rows and records the
  caller's `provider.version_certified` fact, all in one change or none of it (spec 05 §3.3, §4.10). It refuses a
  fact that is not a `VersionCertified` for the row's provider and certified pair (`certifies`) with SQLSTATE 23514,
  like a row that breaks a `CHECK`, and writes nothing then. The fact carries `baseline_digest`, the
  `daromadar.provider.baseline.v1` digest of the provider id and the stored baseline's JSON (`baseline_digest`, spec
  05 §4.4); `config_digest` is the same kind of digest over the `routing.toml` snapshot.
- **The store mirrors the database.** `save_profile` refuses a row that breaks one of spec 13's `CHECK`s with SQLSTATE
  23514 and writes nothing (for example `api_key` on `claude` or `codex` with a vault handle, or `oauth_token` without
  one); `apply` refuses a status row of a provider without a profile with 23503, and a utilization outside 0..=1
  or a `seven_day_model:` label outside `[A-Za-z0-9._-]{1,64}` with 23514. The contract macro runs the same cases
  against this store and against `daromadar-store-pg`, `certify_is_one_transaction` included.
- **Terms count only for the shipped text.** A provider's acknowledgement is current only while its stored
  `terms_digest` equals the digest of the quote set this build ships (`daromadar.provider.terms.v1` over the provider
  id, the set's version and the quotes in order). A changed quote set bumps its version, so the owner acknowledges
  again: until `m6-router` by running `daromadar init` again (planned, available from milestone M2).

## How the CLI machinery behaves

A provider adapter describes one attempt (argv, environment additions, generated files, the input line) and reads
each stdout and stderr line; `CliMachinery` does the rest of spec 05 §4.4:

- **One slot, one lock, one budget.** An attempt waits for the provider's slot (`max_concurrent_turns`, first come
  first served), then for the profile lock `<data>/run/provider-<name>.lock` (shared for claude and agy, exclusive
  for codex; tried every 250 ms). Both waits share `slot_wait` (10 minutes by default); after it the attempt fails
  with `Busy`. The lock and then the slot are released only after the child was reaped.
- **A closed gate starts nothing.** When the runtime closes the attempt's gate, or `interrupt` is called, while the
  attempt waits or starts, nothing more is started: no spawn, no prompt. A process that was already spawned gets the
  `Kill` ladder. The receipt says `Interrupted` with `prompt_sent = false`.
- **The per-call directory.** `<data>/run/<run_id>/<turn_no>-<attempt>-<turn_id>/` is created 0700 with a `tmp/`
  subdirectory (the child's `TMPDIR`). The generated files are written 0600 and removed when the attempt ends,
  token-bearing files first. `child.pid` records the child's pid, boot id, start time and executable, so the boot
  reaper never signals a reused pid. When that identity cannot be read right after the spawn, the attempt is
  stopped before the prompt: without the record a crash would leave a process that no reaper could stop. The scrubbed `stream.jsonl` and `stderr.log` stay until the daemon's scratch
  sweeper removes the directory.
- **The environment is an allowlist.** `PATH` (the system directories and the vendor binary's directory), `HOME`,
  `USER`, `LOGNAME`, `LANG`, `TERM=dumb`, `TMPDIR`, on Linux the two keyring variables, then the provider's own
  variables. The API-key variables and `CLAUDE_CODE_OAUTH_TOKEN` never reach a child this way.
- **Every signal closes the gate first.** All signals go through one function that closes the attempt's gate before
  it signals the process group, with nothing awaited in between, so a tool call that the vendor repeats after our
  stop is refused.
- **The ladders.** `Graceful`: SIGINT, wait up to `interrupt_grace` (10 s) for the result, close stdin, wait up to
  `kill_grace` (5 s), SIGTERM, wait `kill_grace`, SIGKILL. `Kill`: SIGTERM, wait `kill_grace`, SIGKILL. Before the
  init gate passed (claude, agy) every stop uses `Kill`.
- **Why it stopped decides the end.** The machinery records the cause of its stop before it signals, and that cause,
  not the vendor's result or exit status, decides how the attempt ends (`Timeout` for the deadline, idle and startup
  limits, `Interrupted` for a cancel, and so on). The first cause stands, except that a lockdown violation replaces
  any cause and a refusal replaces a timeout, a protocol error or an init failure. Once the vendor's result arrived,
  it decides the end: a later cancel only reaps the process.
- **Timers.** The turn deadline, the idle limit (no stdout line and no tool call in flight; a call waiting for an open
  gate does not count), the startup limit (no init 25 s after the prompt), the pause grace (30 s after the dispatcher
  told the model to end its turn) and, after the result, at most 10 s for the exit. They run on `tokio::time`, so the
  tests run them on tokio's paused clock.
- **A dropped `execute_turn` still cleans up.** The child, the slot and the lock belong to a task of the machinery.
  When the caller drops the future, or the adapter panics, that task closes the gate, runs the `Kill` ladder, reaps
  the child and releases everything; `interrupt(.., Kill)` waits for that. A generated file that was still being
  written when the future was dropped is written to the end and then removed, so the token file is never left
  behind.
- **The boot reaper.** At daemon start, before the first route, `reap_orphans` reads every `child.pid` under
  `<data>/run/` and signals a group only when the boot id, the start time and the executable all still match;
  anything else is deleted without a signal, except a record whose process could not be read, which is kept for the
  next start. A process that has ended but was not yet reaped by its parent (a zombie) counts as gone, so it gets no
  SIGKILL.
- **The binary is the file itself.** `system::resolve_binary` follows every symlink, so a vendor update that moves
  `~/.local/bin/claude` to another versioned file shows up as another resolved file (a version change).

## Working on this crate

Read [spec 05](../../specs/05-PROVIDERS-AND-ROUTING.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-providers --lib`. The golden digest of the Claude quote set is pinned in `src/terms/tests.rs`: a change to any quote must bump `quote_set_version` and update that value in the same change.
