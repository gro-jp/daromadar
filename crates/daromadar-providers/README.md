# daromadar-providers

Runs one model turn at a time through the official command-line tools of the owner's AI subscriptions (`claude`, `codex`, `agy`) or through an API provider, parses their output streams and token usage, and routes turns between providers when a quota runs out.

- **Status:** in progress in milestone M2 (Claude), complete in M6 (Codex, agy, API providers, multi-provider routing) ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Built so far: the turn types, the events, the `ProviderHarness` trait and the process and filesystem ports, the quota state machine, the provider profile row with the `ProviderStateStore` trait (certification included) and its in-memory store, the profile digests, the audit facts, the self-test report and init baseline types, the router's request and decision types, the Claude terms quote set with its digest, the claude-only `routing.toml` (schema, validation, template) and the `Router` with the pure `decide` function. The CLI machinery (spawning, the stream parser, the init gate) and the Claude adapter come next in M2. `testdata/probes/claude/` holds the scrubbed captures of build step P (one directory per probe, spec 11 §9), which the parser and init-gate tests will replay.
- **Defined by:** [spec 05](../../specs/05-PROVIDERS-AND-ROUTING.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 27). It depends on `daromadar-types` only.
- **Kind:** lib (a daromadar runtime library that may do I/O; only its `system` module will, once the CLI machinery arrives).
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

## Working on this crate

Read [spec 05](../../specs/05-PROVIDERS-AND-ROUTING.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-providers --lib`. The golden digest of the Claude quote set is pinned in `src/terms/tests.rs`: a change to any quote must bump `quote_set_version` and update that value in the same change.
