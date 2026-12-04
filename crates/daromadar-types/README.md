# daromadar-types

The shared vocabulary of the daromadar crates. Many daromadar crates need the same small
types, but they may not depend on each other (spec 00 §2). Those types live here instead: id
newtypes (`RunId`, `TurnId`, …), the injected `Clock` / `IdGen` / `Entropy` traits, `TrustLevel`,
the `TaintSet` bits, tool classes, trigger origins, provider ids, the `canon` binary encoding (every
hash, signature and MAC goes through it), error kinds, the directory resolver, config value
parsers, the tool-dispatch vocabulary (with the per-attempt `AttemptGate` and the canary port),
normalised token usage, the blocked-address table, the control-row MAC port and the
authentication-row digests.

Every `daromadar-*` crate depends on it. The engines (`zaamin`, `nuqta`, `silsila`, `tijori`)
never do. Apart from its small `system` module (wall clock, UUIDv7, process environment), it does
no network, database, process or file I/O.

- **Status:** implemented in milestone M0 ([spec 11 §3.1](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)); M2
  adds `AttemptGate`, the `CanaryTokens` port, `AuthenticatedTurn.trace` and the `auth_mac` module
  ([spec 11 §3.4](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)).
- **Defined by:** [spec 00](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) row 17, §10 (canon), §11
  (time, ids, errors, directories) and §15 (taint, dispatch, usage, netblocks, control MAC,
  `RunAttemptRef`, `auth_mac`). Other specs own the meaning of some modules: spec 16 owns `dispatch`,
  spec 08 owns `usage`, spec 06 owns the `netblocks` contents, spec 07 owns `control_mac`, spec 13
  owns the `auth_mac` digests, and spec 10 owns the config value rule.
- **Kind:** pure: a daromadar crate held to the core rule (no I/O outside `system`).
- **Licence:** MIT OR Apache-2.0.

## Using it

Inside the workspace:

```toml
[dependencies]
daromadar-types = { workspace = true }

[dev-dependencies]
# SimulatedClock, SeededIdGen, SeededEntropy, FakeControlMacKey. Dev edges only (rule R8).
daromadar-types = { workspace = true, features = ["test-util"] }
```

The most used items are re-exported at the crate root: `daromadar_types::{RunId, TurnId, …,
Clock, IdGen, Entropy, EpochMs, TaintSet, TrustLevel, TriggerOrigin, ToolClass, ProviderId,
TraceContext, ErrorKind, HasErrorKind, Usage, RawUsage}`.

## A tour with examples

Every Rust block below is compiled and run by `cargo test -p daromadar-types --doc`.

### Ids

Every id is a newtype over a UUIDv7. It prints and serialises as a lowercase hyphenated string.
Parsing accepts any case but only the hyphenated form. New ids come from an injected `IdGen`,
never from `Uuid::now_v7()` directly.

```rust
use daromadar_types::{RunId, TurnId, RunAttemptRef};

let run: RunId = "0190F3A2-7B1C-7DEF-8000-0123456789AB".parse()?;
assert_eq!(run.to_string(), "0190f3a2-7b1c-7def-8000-0123456789ab");
assert_eq!(serde_json::to_string(&run)?, "\"0190f3a2-7b1c-7def-8000-0123456789ab\"");
assert!("0190f3a27b1c7def80000123456789ab".parse::<RunId>().is_err()); // simple form rejected

// One turn attempt, without depending on the runtime (spec 00 §15.6).
let attempt = RunAttemptRef { run_id: run, turn_id: TurnId::from_uuid(uuid::Uuid::nil()), attempt: 1 };
assert_eq!(attempt.attempt, 1);
# Ok::<(), Box<dyn std::error::Error>>(())
```

The ids defined here: `WorkspaceId`, `ActorId`, `RunId`, `TurnId`, `CallId`, `ApprovalId`,
`GrantId`, `ArtifactId`, `SandboxId`, `NotificationId`, `ScheduleId`, `ReservationId`,
`MessageId`, `SessionId`, `ApiTokenId`, `CredentialId`, `PolicyVersionId`, `SkillId`, `ChainId`.
There are also two digest newtypes, `SkillDigest` and `RulesDigest` (32 bytes, shown as hex). A
crate that needs a private id (for example `RelayId` in `daromadar-egress`) uses the exported
`daromadar_types::define_id!` macro.

### Time, ids and randomness are injected

CLAUDE.md rule 1.3 says domain code never reads the wall clock, makes ids or draws random bytes
by itself, and `clippy.toml` enforces it. Code takes these traits instead:

```rust
use std::sync::Arc;
use daromadar_types::{Clock, IdGen, RunId, clock::V7IdGen};

/// A service that stamps and names things; it never calls SystemTime::now or Uuid::now_v7.
struct Recorder { clock: Arc<dyn Clock>, ids: Arc<dyn IdGen> }

impl Recorder {
    fn record(&self) -> (RunId, i64) {
        (RunId::generate(self.ids.as_ref()), self.clock.now_ms())
    }
}

// In a test, any deterministic implementation will do:
struct Fixed(i64);
impl Clock for Fixed { fn now_ms(&self) -> i64 { self.0 } }
struct Zeros;
impl daromadar_types::Entropy for Zeros { fn fill(&self, buf: &mut [u8]) { buf.fill(0) } }

let clock: Arc<dyn Clock> = Arc::new(Fixed(1_767_225_600_000));
let ids = Arc::new(V7IdGen::new(clock.clone(), Arc::new(Zeros)));
let r = Recorder { clock, ids };
let (id, at) = r.record();
assert_eq!(at, 1_767_225_600_000);
assert_eq!(id.as_uuid().get_version_num(), 7);
```

In production the composition root wires `daromadar_types::system::SystemClock` and
`system::UuidV7Gen` (or `V7IdGen` over the daemon's OS entropy source). With the `test-util`
feature you get ready-made doubles:

```rust
# #[cfg(feature = "test-util")] {
use daromadar_types::{Clock, IdGen, SeededIdGen, SimulatedClock};
let clock = SimulatedClock::new(0);
clock.advance_ms(30_000);
assert_eq!(clock.now_ms(), 30_000);
let ids = SeededIdGen::new(42);          // same seed, same ids, every run
assert_eq!(ids.new_id(), SeededIdGen::new(42).new_id());
# }
```

### `canon`: the one encoding that is hashed, signed or MAC'd

`serde_json` output is never hashed. Everything that is hashed, signed or MAC'd (audit entries,
call digests, grant digests, control-row MACs) is first encoded with `canon`, so the same value
always gives the same bytes on every machine. An encoding is `"DRCN"`, version `0x01`, a domain
label (tag 0), then fields with strictly increasing tags. A `None` field is left out, so it never
collides with `Some(empty)`. JSON object keys are sorted, `-0.0` becomes `0.0`, and sets and maps
are sorted by their encoded bytes.

```rust
use daromadar_types::canon::{self, Canonical, CanonError, Encoder, Value};

/// How an owning spec defines a domain: a domain label, then fields numbered from 1.
struct Greeting<'a> { text: &'a str, count: u64, note: Option<&'a str> }

impl Canonical for Greeting<'_> {
    const DOMAIN: &'static str = "example.greeting.v1";
    fn encode(&self, e: &mut Encoder) -> Result<(), CanonError> {
        e.field(1, Value::Str(self.text))?
            .field(2, Value::U64(self.count))?
            .opt_field(3, self.note.map(Value::Str))?;
        Ok(())
    }
}

let g = Greeting { text: "hello", count: 2, note: None };
let bytes = canon::to_bytes(&g)?;
let digest = canon::digest(&g)?;            // SHA-256 of the bytes
assert_eq!(digest, canon::sha256(&bytes));
let decoded = canon::decode(&bytes)?;
assert_eq!(decoded.domain, "example.greeting.v1");
assert_eq!(decoded.field(3), None);

// Mistakes are errors, never silent:
let mut e = Encoder::new("example.order.v1")?;
e.field(2, Value::Bool(true))?;
assert_eq!(e.field(1, Value::Bool(true)).unwrap_err(), CanonError::TagOrder { prev: 2, next: 1 });
# Ok::<(), CanonError>(())
```

Rules for domain owners (spec 00 §10.4): a domain never changes. Adding, removing or retyping a
field means a new domain suffix (`.v2`). Tags are never reused. A `u16` encodes as `U32`. The
byte-exact test vectors V1 to V5 of spec 00 §10.6 live in
[`testdata/canon/`](testdata/canon/) and are checked by the unit tests.

### `TaintSet`: what a run has been exposed to

Each bit is fixed forever (`WEB = 0x01`, `BROWSER = 0x02`, `HTTP = 0x04`,
`UNTRUSTED_MEMORY = 0x08`, `FILE_FROM_NETWORK = 0x10`). A run's taint only grows: there is no way
to remove a bit. Stored data is read through `from_bits`, which rejects unknown bits.

```rust
use daromadar_types::TaintSet;
let mut taint = TaintSet::EMPTY;
taint |= TaintSet::BROWSER | TaintSet::WEB;
assert_eq!(serde_json::to_string(&taint)?, "3");
assert_eq!(taint.names().collect::<Vec<_>>(), ["web", "browser"]);
assert!(serde_json::from_str::<TaintSet>("64").is_err());   // unknown bit
# Ok::<(), serde_json::Error>(())
```

### Small enums stored as text

`TrustLevel`, `TriggerOrigin`, `ToolClass`, `ErrorKind`, `ResultStatus`, `UsageSource` and
`ControlTable` all store as fixed snake_case strings. Each has `as_str()`, `FromStr`, serde, and
`NAMES` (the list that spec 13's `CHECK` constraints must equal).

```rust
use daromadar_types::{ToolClass, TriggerOrigin, TrustLevel};
assert_eq!(TrustLevel::NAMES, ["owner", "daemon", "trusted_tool", "untrusted"]);
assert_eq!("idempotent_write".parse::<ToolClass>()?, ToolClass::IdempotentWrite);
assert!(TriggerOrigin::Scheduled.is_unattended());
let err = "webhook".parse::<TriggerOrigin>().unwrap_err();
assert_eq!(err.to_string(), "invalid TriggerOrigin: expected one of interactive, scheduled, followup, api");
# Ok::<(), daromadar_types::error::ParseEnumError>(())
```

`ProviderId` is a checked string: `claude`, `codex`, `agy` or `api:<name>`, where `<name>`
matches `^[a-z0-9][a-z0-9_-]{0,62}$`.

### Directories: `paths::resolve`

This is the one resolver for config, data, state and log directories. The CLI and the daemon both
call it; no `dirs` crate is used. The environment is passed in, so tests never read `$HOME`.

```rust
use daromadar_types::paths::{self, MapEnv, Os, PathsError};

let env = MapEnv::new().with("HOME", "/Users/example");
let dirs = paths::resolve(Os::MacOs, &env)?;
assert_eq!(dirs.config.to_str(), Some("/Users/example/Library/Application Support/daromadar"));
assert_eq!(dirs.logs.to_str(), Some("/Users/example/Library/Logs/daromadar"));

// DAROMADAR_HOME moves everything (tests, second profiles); per-directory overrides win over it.
let env = MapEnv::new().with("DAROMADAR_HOME", "/tmp/profile").with("DAROMADAR_LOG_DIR", "/var/log/dm");
let dirs = paths::resolve(Os::Linux, &env)?;
assert_eq!(dirs.data.to_str(), Some("/tmp/profile"));
assert_eq!(dirs.logs.to_str(), Some("/var/log/dm"));

// An override must be absolute; it is never silently ignored.
let env = MapEnv::new().with("DAROMADAR_DATA_DIR", "relative/dir");
assert_eq!(paths::resolve(Os::Linux, &env), Err(PathsError::RelativePath { var: "DAROMADAR_DATA_DIR" }));
# Ok::<(), PathsError>(())
```

In production pass `&daromadar_types::system::env::ProcessEnv` and `Os::current()`.

| | macOS | Linux |
|---|---|---|
| config | `~/Library/Application Support/daromadar` | `$XDG_CONFIG_HOME/daromadar` (default `~/.config/daromadar`) |
| data | same as config | `$XDG_DATA_HOME/daromadar` (default `~/.local/share/daromadar`) |
| state | same as data | `$XDG_STATE_HOME/daromadar` (default `~/.local/state/daromadar`) |
| logs | `~/Library/Logs/daromadar` | `<state>/logs` |

### Config values: durations and sizes

Every config file follows one value rule (spec 10 §9.2). A duration is a string with a unit:
`ms`, `s`, `m`, `h` or `d`. A size is a string with a binary unit: `B`, `KiB`, `MiB` or `GiB`.
Key names carry no unit suffix.

```rust
use daromadar_types::config::{ByteSize, DurationMs};

#[derive(serde::Deserialize)]
struct Mcp { client_timeout: DurationMs, max_request_size: ByteSize }

let cfg: Mcp = serde_json::from_str(r#"{"client_timeout": "600s", "max_request_size": "4MiB"}"#)?;
assert_eq!(cfg.client_timeout.as_ms(), 600_000);
assert_eq!(cfg.max_request_size.bytes(), 4 * 1024 * 1024);

// Bare numbers, missing units, decimal units and spaces are all errors:
assert!(serde_json::from_str::<Mcp>(r#"{"client_timeout": 600, "max_request_size": "4MiB"}"#).is_err());
assert!("30".parse::<DurationMs>().is_err());
assert!("10MB".parse::<ByteSize>().is_err());
assert!("30 min".parse::<DurationMs>().is_err());
# Ok::<(), serde_json::Error>(())
```

### Tool dispatch and per-turn tokens

`dispatch` holds the trait every tool call goes through (`ToolDispatcher`, implemented once by
the runtime) and its data types. It also holds the per-turn MCP token. A token is `dmcp_` plus 32
random bytes in base64url: 48 characters. Only its SHA-256 is ever stored. The token is zeroed when
dropped and never printed.

```rust
use daromadar_types::Entropy;
use daromadar_types::dispatch::{hash_presented, CancelReason, CancelSignal, McpToken};

struct Zeros;
impl Entropy for Zeros { fn fill(&self, buf: &mut [u8]) { buf.fill(0) } }

let (token, hash) = McpToken::generate(&Zeros);     // production: the OS entropy source
assert_eq!(format!("{token:?}"), "dmcp_***");      // never leaks into logs
assert_eq!(hash_presented(token.expose()), Some(hash));
assert_eq!(hash_presented("dmcp_short"), None);

let cancel = CancelSignal::new();
cancel.cancel(CancelReason::TokenRevoked);
assert_eq!(cancel.reason(), Some(CancelReason::TokenRevoked));
```

Each turn attempt has one `AttemptGate`: `Waiting`, then `Open`, then `Closed`. The runtime makes it,
the provider harness opens it when Claude's init check passed and closes it before it stops the
process, and the dispatcher admits a tool call only while it is open. `Closed` is final; a late open
changes nothing. The gate needs no lock and no runtime, and it has no timer of its own: whoever waits
on it bounds the wait.

```rust
use daromadar_types::dispatch::{AttemptGate, GateState};

let gate = AttemptGate::waiting();
let dispatcher_view = gate.clone();   // every clone is the same gate
gate.open();
assert_eq!(dispatcher_view.state(), GateState::Open);
gate.close();
gate.open();                          // too late: closed wins
assert_eq!(dispatcher_view.state(), GateState::Closed);
```

The canary self-test needs a bearer without a turn. `CanaryTokens` (implemented by the MCP server)
mints one in memory; dropping its `CanaryGuard` ends it at once, and every tool call under it gets a
fixed self-test error instead of running.

### Token usage

The `Usage` type means the same thing for every provider. `input_tokens` includes cache reads
and writes, and `output_tokens` includes reasoning. Every number says where it came from
(`Reported`, `Derived` or `Unavailable`). Normalisation never invents a number.

```rust
use daromadar_types::usage::{delta, normalise, CacheAccounting, RawUsage, ReasoningAccounting, UsageSource};

let now = RawUsage { input: Some(1_500), output: Some(300), ..RawUsage::default() };
let before = RawUsage { input: Some(1_000), output: Some(100), ..RawUsage::default() };
let turn = delta(&now, &before).expect("counters only grow");       // cumulative → per turn
let usage = normalise(&turn, CacheAccounting::InputIncludesCache,
                      ReasoningAccounting::OutputIncludesReasoning, UsageSource::Derived);
assert_eq!(usage.input_tokens.value, Some(500));
assert_eq!(usage.cache_read_input_tokens.value, None);     // not reported, so not invented
assert_eq!(usage.source(), UsageSource::Derived);
```

### Blocked addresses

This is one table of address ranges that sandboxes and daemon tools may not reach. The egress
proxy and the policy guardrails both read it, so they cannot drift apart.

```rust
use daromadar_types::netblocks::{builtin_block, Overridable};
let ip = "169.254.169.254".parse().unwrap();               // cloud metadata
assert_eq!(builtin_block(ip).map(|r| r.overridable), Some(Overridable::Never));
assert_eq!(builtin_block("192.168.1.10".parse().unwrap()).map(|r| r.overridable), Some(Overridable::Yes));
assert!(builtin_block("9.9.9.9".parse().unwrap()).is_none());
```

### Control-row MACs

Rows that grant authority (grants, policy versions, approvals, schedules, skills) carry a MAC.
Stores and the runtime see only the `ControlMacKey` trait. The daemon implements it with an
HMAC under a vault-derived key, and every implementation MACs the bytes of `mac_input`.

```rust
use daromadar_types::control_mac::{mac_input, ControlTable};
let bytes = mac_input(ControlTable::Schedules, &[0u8; 32]);
assert_eq!(&bytes[..4], b"DRCN");
```

### Authentication-row digests

The console's credential and session rows and the API token rows carry an `auth_mac`: an HMAC under
a key in `<data>/auth-mac.key`, so someone who can write to the database but not to `<data>/` cannot
forge a login. `auth_mac` computes the row digests and the bytes the HMAC covers; the daemon holds
the key and computes the HMAC. Every MAC'd field is bound, so an edited or copied row no longer
verifies.

```rust
use daromadar_types::auth_mac::{auth_mac_input, console_session_digest, AuthTable, ConsoleSessionFields};
use daromadar_types::{ActorId, SessionId, WorkspaceId};
use uuid::Uuid;

let session = ConsoleSessionFields {
    session_id: SessionId::from_uuid(Uuid::from_u128(1)),
    workspace_id: WorkspaceId::from_uuid(Uuid::from_u128(2)),
    actor_id: ActorId::from_uuid(Uuid::from_u128(3)),
    role: "owner",
    token_hash: &[9; 32],
    created_at_ms: 1_767_225_600_000,
    expires_at_ms: 1_767_268_800_000,
    reauth_at_ms: None,
};
let input = auth_mac_input(AuthTable::ConsoleSessions, &console_session_digest(&session));
assert_eq!(&input[..4], b"DRCN");
```

The vectors in [`testdata/auth_mac/`](testdata/auth_mac/) were computed outside Rust and are
checked byte-exact by `auth_row_digest_vectors`.

### Errors

Each crate has its own `thiserror` enum. At API boundaries an error is reduced to an `ErrorKind`
through `HasErrorKind`. Messages in this crate never echo secrets, tokens or untrusted input:
parse errors name the type and the expected format. The config errors echo at most 64 characters,
because config values are owner-written and never secret.

## Working on this crate

Read [spec 00](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) completely first, then
[CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md).

```bash
cargo nextest run -p daromadar-types --lib                 # fast tier (unit tests next to the code)
cargo nextest run -p daromadar-types --lib --profile slow  # slow tests (16 MiB canon boundary, SEC-TNT-01 with 8192 cases)
cargo test -p daromadar-types --doc                        # README and doc examples
cargo clippy -p daromadar-types --all-targets --all-features -- -D warnings
cargo llvm-cov -p daromadar-types --lib --ignore-filename-regex 'src/system\.rs' --summary-only
```

Red-team tests of spec 14 §10 that test this crate's code (SEC-TNT-01, SEC-NET-12) live in
`src/redteam/` and are named after their row (`sec_tnt_01_…`), so `cargo xtask invariants` finds them
([the red-team check](../../docs/developer-guide/red-team-check.md)).

The crate is in the `Fast95` coverage gate: at least 95 % of lines must be covered by the fast tier.
`src/system.rs` is excluded from that gate and measured in the merged report.

Rules that keep stored data valid:

- A `TaintSet` bit is never reused or reassigned. A new kind takes the next free bit (`1 << 5`)
  and extends `KNOWN_BITS`.
- A canon domain never changes. Changing a field means a new `.vN` domain, and old domains stay
  decodable.
- A stored enum string never changes. Each variant names its string explicitly, so renaming a Rust
  variant changes nothing on disk.
- `netblocks` content follows spec 06 §6.4. Change the spec first; spec 07's guardrail snapshot
  changes with it.
- New dependencies must be allowed by spec 00 row 17 (`sha2`, `base64`, `tokio-util`, `zeroize`,
  plus the general-purpose crates).
