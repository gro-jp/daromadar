# daromadar-providers

Runs one model turn at a time through the official command-line tools of the owner's AI subscriptions (`claude`, `codex`, `agy`) or through an API provider, parses their output streams and token usage, and routes turns between providers when a quota runs out.

- **Status:** in progress in milestone M2 (Claude), complete in M6 (Codex, agy, API providers, multi-provider routing) ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Built so far: the turn types, the events, the `ProviderHarness` trait and the process and filesystem ports, the quota state machine, the provider profile row with the `ProviderStateStore` trait (certification included) and its in-memory store, the profile digests, the audit facts, the self-test report and init baseline types, the router's request and decision types, and the Claude terms quote set with its digest. The CLI machinery (spawning, the stream parser, the init gate), the Claude adapter, certification and the `Router` come next in M2. `testdata/probes/claude/` holds the scrubbed captures of build step P (one directory per probe, spec 11 §9), which the parser and init-gate tests will replay.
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
| `router_api` | `RouteRequest`, `RouteNeeds`, `RouteDecision`, `SkipReason`, `Harnesses` | §12.1 |
| `terms` | `TERMS_QUOTE_SETS` (the Claude quote set of §15.1, version 1), `terms_digest`, `terms_acknowledged` | §4.4, §14.4, §15 |
| `contract` | `assert_provider_state_store_contract!` (feature `test-util`) | Tests |

The vendor-session resume (`resume = true` for claude, spec 05 §4.11 conditions 1 to 9) arrives with M2b; until then
`ResumeContext.resume_enabled` is false for claude and every turn replays. The in-process tool path of the API
providers (`ToolExposure::InProcess`), `Router::hold` and routing reload arrive with `m6-router`.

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
