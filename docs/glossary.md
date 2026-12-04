# Glossary

Terms you meet in the daromadar docs and specifications, in alphabetical order. Each entry links to the spec that
owns the term; that spec is the authority. For how the pieces fit together, read the
[architecture overview](architecture.md).

daromadar is pre-alpha: the specifications are complete and reviewed, and the zaamin engine exists as a Rust library,
but the agent itself is not installable or runnable yet.
Commands named below are the planned interface from [spec 09](../specs/09-CONSOLE-CLI-AND-API.md) and the build
plan in [spec 11](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md); each is labelled with the milestone it is planned
for.

[A](#a) · [B](#b) · [C](#c) · [D](#d) · [E](#e) · [F](#f) · [G](#g) · [H](#h) · [I](#i) · [J](#j) · [K](#k) ·
[L](#l) · [M](#m) · [N](#n) · [O](#o) · [P](#p) · [Q](#q) · [R](#r) · [S](#s) · [T](#t) · [U](#u) · [V](#v) ·
[W](#w) · [X](#x) · [Z](#z)

---

## A

**Actor.** The principal a run acts for and who may decide approvals. In v1 each workspace has one owner actor and
one daemon actor; only the owner can decide. See [spec 12 §2](../specs/12-AGENT-RUNTIME.md).

**`agent_run`.** The zaamin workflow that carries one run from start to finish: it pins the run's rules and skill,
then loops over compaction and turns, parks on approvals and questions, and finishes the run. See
[spec 12 §9.1](../specs/12-AGENT-RUNTIME.md).

**`allow_unattended`.** A per-provider switch in `routing.toml`. Only providers with `allow_unattended = true` serve
scheduled and follow-up runs; the shipped templates set it to `false` for `claude`, `codex` and `agy`. See
[spec 05 §11](../specs/05-PROVIDERS-AND-ROUTING.md).

**API key.** A secret string that an API provider (Anthropic, or an OpenAI-compatible endpoint) issues so that calls
are billed per use instead of through a subscription. For daromadar's API providers the key is a vault secret pinned
to the provider's address and added to each request by trusted daemon code, so a model never sees it. When `claude`
or `codex` is set to use an API key, the vendor's own login stores it. See
[spec 05](../specs/05-PROVIDERS-AND-ROUTING.md) and [spec 04](../specs/04-TIJORI-VAULT.md).

**Approval.** A pending decision by the owner. Kinds: `tool` (one exact tool call), `budget` (a soft budget threshold
at the start of a turn) and `egress` (a refused network connection). The four answers are allow once, allow for this
run, always allow (scoped), and deny with feedback. See [spec 12 §7](../specs/12-AGENT-RUNTIME.md) and
[spec 07 §13](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md).

**Approval card.** What the owner sees for an approval, the same in console, CLI and API: the tool, the normalised
arguments, the exact resource, the call digest, the run's taint, the obligations and any tribunal advice. A decision
carries the digest the owner saw, so a changed card is rejected. See [spec 09 §5](../specs/09-CONSOLE-CLI-AND-API.md).

**Artifact.** A large tool result or file stored outside the transcript, under `<data>/artifacts/`, and read by the
model with the `artifact_read` tool. Artifacts keep the taint of the result they came from. See
[spec 16 §6.4](../specs/16-MCP-SERVER-AND-TOOLS.md).

**Attempt.** One execution of a turn. If the daemon crashes during a turn, that attempt is abandoned and attempt 2 of
the same turn starts with receipts for everything attempt 1 did. Each attempt of a CLI provider has its own MCP bearer
token. See [spec 12 §4](../specs/12-AGENT-RUNTIME.md).

**Audit chain.** A per-workspace SHA-256 hash chain of security-relevant events in PostgreSQL, written in the same
transaction as the change it records. With signed checkpoints kept outside the database it is tamper-evident against
an attacker who cannot also rewrite those checkpoints. See [spec 08](../specs/08-AUDIT-AND-TELEMETRY.md) and
[spec 14 INV-14](../specs/14-THREAT-MODEL.md).

**Audit integrity hold.** The state a workspace enters when the daemon finds that someone else appended to its audit
chain. `Effect` tools are denied until the owner runs `daromadar audit verify` (planned, available from milestone
M2) and `daromadar audit acknowledge` (planned, available from milestone M4); read and idempotent tools keep
working. See [spec 08 §6.4](../specs/08-AUDIT-AND-TELEMETRY.md).

## B

**`balanced`.** The default policy preset. Reads, local writes and shell commands inside the sandbox are allowed;
HTTP requests that change state, browser clicks and typing, filling a stored credential and managing schedules ask
first. See [spec 07 §7.2](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md). Compare **strict**.

**Bi-temporal.** Storing facts on two independent time axes: valid time (when the fact was true in the world) and
transaction time (when the store believed it). This lets silsila answer "what was true at t" and "what did we believe
at revision r" without losing history. See [spec 03 §2](../specs/03-SILSILA-BITEMPORAL-GRAPH.md).

**Budget.** Limits on tokens, turns and consecutive tool errors per run. Crossing a hard limit is Deny; crossing a soft
threshold asks the owner. Each turn attempt reserves tokens before it starts. See
[spec 07 §12](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md).

## C

**Call.** One tool invocation proposed by the model; the unit of the call ledger. See
[spec 12 §2](../specs/12-AGENT-RUNTIME.md).

**Call digest.** A SHA-256 fingerprint of a call: tool name, normalised arguments and resource binding, in a canonical
encoding. Approvals and once-grants are bound to it, and it is recomputed just before an approved call runs. See
[spec 16 §7.5](../specs/16-MCP-SERVER-AND-TOOLS.md).

**Call ledger.** The table `daromadar.tool_calls`, one row per call, with a state machine (`requested`, `allowed`,
`executing`, `done`, `failed`, `indeterminate`, `pending_approval`, `approved`, `denied`, `rejected`, `expired`,
`cancelled`). The ledger, not the vendor's stream, defines what happened. See
[spec 12 §5](../specs/12-AGENT-RUNTIME.md).

**`canon`.** daromadar's canonical binary encoding, used wherever bytes are hashed or signed so that the same value
always gives the same digest. See [spec 00 §10](../specs/00-WORKSPACE-AND-CRATE-DAG.md).

**Cedar.** An open-source policy language, used through the Rust crate `cedar-policy`. daromadar compiles
`policy.toml` and the presets into Cedar rules; a forbid always wins, and any evaluation error is treated as Deny. See
[spec 07 §3](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md).

**Checkpoint.** A signed record of the state of a chain at a point, kept outside the database in
`<data>/checkpoints/`. Audit checkpoints anchor the audit chain; vault checkpoints detect a rolled-back vault. Audit
checkpoints are unsigned until milestone M4 (`m4-telemetry`); an unsigned one detects only a writer of the database.
See [spec 08 §7](../specs/08-AUDIT-AND-TELEMETRY.md) and [spec 04 §9.5](../specs/04-TIJORI-VAULT.md).

**CLI.** Command-line interface: a program you use by typing commands in a terminal. Here it means two things:
daromadar's own `daromadar` command, which talks to the daemon over `/api/v1` with the local API token (see
[spec 09](../specs/09-CONSOLE-CLI-AND-API.md)), and the vendor CLIs `claude`, `codex` and `agy`, which daromadar
runs to get model turns (see [spec 05](../specs/05-PROVIDERS-AND-ROUTING.md)).

**ClickHouse.** An open-source database built for analytics over large tables (Apache-2.0). It is optional: when
configured, it receives traces and usage rows from the telemetry outbox and the OpenTelemetry collector, and
`daromadar stats` (planned, available from milestone M4) queries it. PostgreSQL stays the system of record. See
[spec 08 §14](../specs/08-AUDIT-AND-TELEMETRY.md) and [spec 10](../specs/10-OPS-AND-DEPLOYMENT.md).

**ClickStack.** Here: the observability UI embedded in the ClickHouse server binary (version 26.2 or later) plus an
OpenTelemetry collector. Other official ClickStack images bundle MongoDB (SSPL), which the licence rule excludes. See
[spec 08 §16](../specs/08-AUDIT-AND-TELEMETRY.md).

**Colima.** See **Container runtime**.

**Compaction.** Summarising the oldest turns of a run when the context grows too large, with a tool-less model call.
The summary is stored in the transcript and labelled as model-written. See
[spec 12 §11.6](../specs/12-AGENT-RUNTIME.md).

**Composition root.** The one crate that wires everything together: `daromadar-daemon`. It reads the configuration,
picks the adapters and is the only place that constructs the tool registry. See
[spec 00 §2](../specs/00-WORKSPACE-AND-CRATE-DAG.md).

**Container runtime.** A container is a group of processes with its own file system and network, started from an
image and kept apart from the rest of the computer. A container runtime is the software that runs containers.
daromadar's sandbox needs one: Colima on macOS (it runs Docker Engine inside a small Linux virtual machine), and
Docker Engine or rootless Podman on Linux. See [spec 06 §3](../specs/06-SANDBOX-BROWSER-AND-EGRESS.md) and
[spec 10](../specs/10-OPS-AND-DEPLOYMENT.md).

**Contract test.** A reusable test macro shipped with a trait, run against the in-memory implementation in the fast
tier and against every real adapter in the integration tier, for example `assert_journal_contract!`,
`assert_vector_store_contract!`, `assert_graph_store_contract!` and `assert_vault_store_contract!`. See
[spec 11 §5](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md).

**Control-row MAC.** An HMAC on rows that carry owner authority (grants, approval decisions, schedules, policy versions,
skill enablement), under a key derived from the vault. A row whose MAC fails confers nothing; while the vault is
sealed such rows cannot be verified or written. See [spec 14 INV-21](../specs/14-THREAT-MODEL.md).

**Core crate.** An engine or application crate that does no network, database, process or file I/O, for example
`zaamin-core` or `tijori-core`. Time, ids and randomness are injected, so its tests are deterministic. See
[spec 00 §2–§3](../specs/00-WORKSPACE-AND-CRATE-DAG.md).

**Coverage gates.** The share of code lines that tests run, checked per crate. `Fast95`: crates that run without
external services need at least 95 % line coverage from the fast tier alone. `Ratchet`: crates that need PostgreSQL,
Valkey, Qdrant or similar need at least 80 % from fast and integration tests together when their milestone closes,
and afterwards never less than a recorded floor that only goes up unless lowered with a written reason. See
[spec 11 §6](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md).

**Crate.** Rust's unit of code that is built and published together: a library or a program, described by its own
`Cargo.toml`. daromadar is one Cargo workspace of about 32 crates. See
[spec 00 §2](../specs/00-WORKSPACE-AND-CRATE-DAG.md) for the map.

**Cron expression.** A short text that describes repeating times, such as `0 9 * * 1-5` for 09:00 on weekdays. zaamin
evaluates it in a named time zone; daromadar rejects schedules that fire more often than every 5 minutes by default.
See [spec 01 §12](../specs/01-ZAAMIN-DURABLE-ENGINE.md) and [spec 12 §15](../specs/12-AGENT-RUNTIME.md).

## D

**D1–D11.** The owner decisions recorded in the [review record](review/REVIEW-2026-11-29.md) §3: local-only v1 (D1),
the names (D2, D3), the `agy` subscription as the owner's accepted risk (D4), full v1 scope (D5), unattended approvals
with a 12-hour expiry (D7), CLI approvals without a password as an accepted risk (D8), 0BSD for the vendored htmx
files only (D9), the public monorepo with every change through a pull request (D10), and automatic sequential
releases from v0.0.1 (D11). D6 was the sixth owner answer, about setting up the development machine rather than the
design, so it has no design effect.

**Daemon.** The long-running daromadar process, started as `daromadar serve` (planned, available from milestone M2).
One per user; it hosts the console, the
API, the runtime, the MCP server, the vault, the egress proxy and the audit writer. See
[spec 09 §10](../specs/09-CONSOLE-CLI-AND-API.md) and [spec 10 §7](../specs/10-OPS-AND-DEPLOYMENT.md).

**DAG rules.** The rules that keep the crate graph acyclic and layered, checked by `cargo xtask dag` (planned,
available from milestone M0): engines never depend on each other or on daromadar, cores do no I/O, adapters are
chosen only at the top. See
[spec 00 §3](../specs/00-WORKSPACE-AND-CRATE-DAG.md).

**Data directory (`<data>`).** Where daromadar keeps files: provider profiles, per-turn scratch, artifacts, models,
checkpoints and `local-api.token`. Created with mode 0700. See
[spec 00 §11.6](../specs/00-WORKSPACE-AND-CRATE-DAG.md).

**Digest.** A SHA-256 fingerprint over canonical bytes. The specs use several: the call digest, the skill digest, the
rules digest and the policy hash. A digest pins an exact version, so a change is detected. See
[spec 00 §10](../specs/00-WORKSPACE-AND-CRATE-DAG.md).

**Dispatcher.** See **ToolDispatcher**.

**Docker Engine.** See **Container runtime**.

**Durable promise.** A named promise in zaamin, addressed by run id and name. A workflow waits on it with no compute;
it may be resolved before the workflow waits, and the first settlement wins. Approvals and questions are delivered to
runs this way. See [spec 01 §5.2](../specs/01-ZAAMIN-DURABLE-ENGINE.md).

## E

**Effect.** The tool class for actions that may change something outside daromadar and are not safe to repeat
blindly (for example a state-changing HTTP request or a browser click). If the daemon dies while an Effect runs, the
call becomes `indeterminate`. Compare **Read** and **IdempotentWrite**. See
[spec 16 §5.2](../specs/16-MCP-SERVER-AND-TOOLS.md).

**Egress proxy.** The forward proxy inside the daemon that is the only network route for sandbox containers. It
resolves names itself, checks every address against blocked ranges, asks policy per connection and connects to the
address it checked. See [spec 06 §6](../specs/06-SANDBOX-BROWSER-AND-EGRESS.md).

**Embedder.** A component that turns text into a vector for similarity search (the `Embedder` trait in `nuqta-core`).
`nuqta-embed` provides `bge-small-en-v1.5` through candle (the default), a Model2Vec static embedder and a
deterministic hash embedder for tests. See [spec 02 §20](../specs/02-NUQTA-VECTOR-ENGINE.md).

**Engine.** One of the four standalone crate families: zaamin, nuqta, silsila and tijori. Each is `MIT OR Apache-2.0`
and usable without daromadar. See [spec 00](../specs/00-WORKSPACE-AND-CRATE-DAG.md).

**Envelope encryption.** Encrypting data with one key and then encrypting that key with another. In tijori each
secret version is encrypted with its own random data key (DEK); the data keys are wrapped with a key derived from
the vault's master key; and the master key is wrapped once per key slot. Changing a passphrase therefore re-wraps
only the master key, not every secret. See [spec 04 §4](../specs/04-TIJORI-VAULT.md).

## F

**Fact.** A memory item stored in silsila: subject, predicate and object with a valid interval, a transaction interval
and provenance. A changed fact is never edited; its version is closed and a new one is written. See
[spec 15 §2](../specs/15-MEMORY.md) and [spec 03 §3](../specs/03-SILSILA-BITEMPORAL-GRAPH.md).

**Fast tier.** See **Tier**.

**Fast95.** See **Coverage gates**.

**Fixture.** Saved input or recorded output that a test replays, so the test runs without the real system. Examples
are scrubbed wire transcripts of a vendor CLI captured during step P, and hand-written golden transcripts. Fixtures
must not contain tokens, e-mail addresses or local paths; `cargo xtask fixtures check` (planned, available from
milestone M0) enforces this. See
[spec 11 §9](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md).

**Follow-up run.** A run started by a one-shot schedule that the model created with `schedule_create`; it continues
the creating run and inherits its taint. It counts as unattended. Your own reply to a finished run also starts a new
linked run (a continuation), which inherits the taint as well. See
[spec 12 §3.3, §15](../specs/12-AGENT-RUNTIME.md).

## G

**Grant.** A stored owner decision that later discharges a matching obligation without asking again. Scopes: once (one
exact call digest), run, or permanent. A grant never overrides a Deny or a guardrail. See
[spec 07 §11](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md).

**Guardrail.** A built-in Cedar forbid rule that is always loaded and cannot be disabled, overridden or discharged:
blocked address ranges (loopback, private networks, cloud metadata and others), blocked host names such as
`*.internal`, and the secret pin rules. See [spec 07 §7.1](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md).

## H

**Hash chain.** A list of records where each record stores a hash (a fingerprint) of its own contents together with
the previous record's hash. Changing or removing an earlier record breaks every later link, so tampering shows. The
audit chain is one. See [spec 08 §5](../specs/08-AUDIT-AND-TELEMETRY.md).

**Headless mode.** Running a program without an interactive screen. daromadar runs each vendor CLI in its documented
headless print mode (for example `agy -p`), one process per turn, and the sandbox browser is headless Chromium. See
[spec 05](../specs/05-PROVIDERS-AND-ROUTING.md) and [spec 06](../specs/06-SANDBOX-BROWSER-AND-EGRESS.md).

**HMAC.** See **MAC**.

**HNSW.** Hierarchical Navigable Small World, a graph-based index for fast approximate nearest-neighbour search.
`nuqta-hnsw` is daromadar's own implementation, with tombstones for deletes and a planner that falls back to an exact
scan for narrow filters. See [spec 02 §11–§13](../specs/02-NUQTA-VECTOR-ENGINE.md).

## I

**IdempotentWrite.** The tool class for writes that are safe to repeat, such as writing a workspace file or a memory
item. If the daemon dies while one runs, the call is marked failed and the receipt says it is safe to repeat. See
[spec 16 §5.2](../specs/16-MCP-SERVER-AND-TOOLS.md).

**Indeterminate.** The ledger state "outcome unknown": an Effect call was executing when the process died. It is
terminal, never retried automatically, reported to the owner, and the model is told not to repeat it without asking.
The owner may annotate whether it happened. See [spec 12 §5.2](../specs/12-AGENT-RUNTIME.md).

**Init gate.** The check at the start of every vendor CLI turn that the only callable tools are daromadar's MCP tools,
using what the CLI reports about itself (for Claude, its `system/init` event). A failure stops the process; if the CLI
reported something that must not be there, the provider is also marked uncertified and the owner is notified. See [spec
05 §4.6](../specs/05-PROVIDERS-AND-ROUTING.md) and [spec 14 INV-06](../specs/14-THREAT-MODEL.md).

**Inline wait.** A short wait (default 20 seconds) inside a turn for the owner to decide an approval, so a quick
decision does not cost a new turn. If no decision arrives, the call is parked and the turn ends. See
[spec 12 §7.2](../specs/12-AGENT-RUNTIME.md).

**Integration tier.** See **Tier**.

## J

**Journal.** zaamin's durable record of a workflow's context operations (steps, promises, timers, locks, journaled
reads), stored in PostgreSQL. Replaying the journal lets a run resume after a crash. See
[spec 01](../specs/01-ZAAMIN-DURABLE-ENGINE.md).

## K

**Key slot.** One way to open the tijori vault's master key: a passphrase (Argon2id), an opt-in OS keychain entry, or
an `age` identity. Any one slot opens the vault. See [spec 04 §4](../specs/04-TIJORI-VAULT.md).

**Keyed lock.** A zaamin lock on a string key: at most one run holds it, and waiters get it in FIFO order. See
[spec 01 §5.5](../specs/01-ZAAMIN-DURABLE-ENGINE.md).

## L

**Lease.** A zaamin worker's time-limited claim on a run, measured by the database clock. A worker whose lease expired
or was taken over cannot commit (fencing). See [spec 01 §2](../specs/01-ZAAMIN-DURABLE-ENGINE.md).

**LLM-blind.** Describes tijori: the language model never sees a secret's plaintext, only its handle. Plaintext reaches
only trusted daemon code inside a typed sink, at a pinned destination. See [spec 04](../specs/04-TIJORI-VAULT.md) and
[spec 14 INV-01](../specs/14-THREAT-MODEL.md).

**Local API token.** The bearer token in `<data>/local-api.token` (mode 0600) that the CLI uses for `/api/v1`. It
authorises every CLI approval decision without a password (owner decision D8, residual risk R-20). See
[spec 09 §3.7](../specs/09-CONSOLE-CLI-AND-API.md).

**Lockdown.** The per-provider recipe that removes a vendor CLI's built-in tools (files, shell, web search, plugins)
so it can use only daromadar's tools, plus the checks that prove it. It is application-level defence for one
certified CLI version, not an OS sandbox. See [spec 05 §4.6](../specs/05-PROVIDERS-AND-ROUTING.md).

**Loopback (`127.0.0.1`).** A network address that reaches only the same computer. The console listens on
`127.0.0.1:3939` by default and refuses any address that is not loopback, so v1 has no remote access; the MCP server
and the OpenTelemetry collector also listen only on loopback. Sandbox containers, in turn, are blocked from reaching
loopback addresses. See [spec 09 §2.1](../specs/09-CONSOLE-CLI-AND-API.md).

## M

**MAC.** Message authentication code: a short tag computed from some data and a secret key. Without the key nobody
can change the data and produce a matching tag, so a changed record is detected. HMAC is a common MAC built from a
hash function; daromadar uses HMAC-SHA256. See **Control-row MAC** and [spec 04 §4](../specs/04-TIJORI-VAULT.md).

**MCP.** Model Context Protocol, an open protocol through which an AI client calls tools on a server. daromadar's
MCP server (`daromadar-mcp`) is the only one the vendor CLIs may use; it listens on `127.0.0.1` on a port chosen at
boot, at path `/mcp`. See [spec 16](../specs/16-MCP-SERVER-AND-TOOLS.md).

**Memory trust.** The label on every memory item: `Trusted` (written or confirmed by the owner), `AgentInferred`
(written by a clean run) or `Quarantined` (from a tainted run or untrusted evidence). Only `Trusted` items enter the
prompt as background facts. See [spec 15 §4](../specs/15-MEMORY.md).

**Milestone.** A unit of the build plan: M0 (scaffold) to M8, plus step P (live probes). M2 is the first end-to-end
slice. See [spec 11 §2](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md).

**MSRV.** Minimum supported Rust version: the oldest Rust compiler the code must still build with, 1.94 for
daromadar. Day-to-day work uses the newer toolchain pinned in `rust-toolchain.toml`, and a separate check builds
with 1.94. See [spec 00 §7](../specs/00-WORKSPACE-AND-CRATE-DAG.md).

## N

**nuqta** (نقطہ, "point"). The standalone vector engine: fixed-dimension vectors with payload filters, its own HNSW
index, optional f16 and int8 storage, durable point logs on PostgreSQL or redb, local embedders and a Qdrant adapter.
See [spec 02](../specs/02-NUQTA-VECTOR-ENGINE.md).

## O

**Obligation.** A reason why an allowed call still needs the owner: an `@ask` rule (`RuleAsk`), taint step-up
(`TaintStepUp`) or a soft budget threshold (`SoftBudget`). Each obligation can be discharged by a matching grant; any
that remain make the verdict Ask. See [spec 07 §2, §5](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md).

**OpenTelemetry (OTel).** An open standard for traces, logs and metrics. The daemon exports spans, including one per
model turn with token counts, over OTLP (the OpenTelemetry protocol, here HTTP) to a local collector, which stores
them in ClickHouse. See [spec 08 §11–§13](../specs/08-AUDIT-AND-TELEMETRY.md).

**Origin.** The scheme, host and port of a URL, such as `https://example.com`. Pins, trusted hosts and browser fill
checks compare exact origins. See [spec 04 §10](../specs/04-TIJORI-VAULT.md).

**Outbox.** The PostgreSQL table `daromadar.telemetry_outbox`. Rows are written in the same transaction as the state
they describe and later delivered to ClickHouse by a single consumer, so analytics can lag but not contradict the
system of record. See [spec 08 §15](../specs/08-AUDIT-AND-TELEMETRY.md).

**Owner.** The one person daromadar works for. Only the owner, through an authenticated surface, or owner-written
configuration carries authority. See [spec 14 §6.1](../specs/14-THREAT-MODEL.md).

## P

**Pin.** A rule stored with a secret that names where it may be used, by default an exact `https://host[:port]`
origin (or an environment variable name for `env:` pins). tijori checks the pin before decrypting, and the pin is
bound into the ciphertext's authenticated data. See [spec 04 §10](../specs/04-TIJORI-VAULT.md).

**Podman.** See **Container runtime**.

**PostgreSQL.** An open-source relational database server. It is daromadar's one required service (version 16 or
later) and the system of record: zaamin's journal, runs, the call ledger and the audit chain live there. nuqta,
silsila and tijori can use it or redb. See [spec 13](../specs/13-CONTROL-PLANE-SCHEMA.md) and
[spec 10](../specs/10-OPS-AND-DEPLOYMENT.md).

**PPR.** Personalized PageRank: a score for each node of a graph by how close it is to a set of seed nodes, computed by
a random walk that keeps returning to the seeds. silsila computes it by local forward push; memory recall uses it to
find facts connected to the ones a search found. See [spec 03 §7](../specs/03-SILSILA-BITEMPORAL-GRAPH.md) and
[spec 15 §7.2](../specs/15-MEMORY.md).

**Preset.** A ready-made policy: `balanced` (default) or `strict`, compiled to Cedar from `policy.toml`. See
[spec 07 §7](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md).

**Probe.** A check against the real thing. Step P of the build plan runs live probes against the real vendor CLIs and
MCP clients to confirm the lockdown recipes and capture wire transcripts as test fixtures; a "**Probe:**" note in a
spec marks a fact that must be confirmed that way before it is relied on. See
[spec 11 §3.2](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md).

**Provider.** A source of model turns. Subscription CLIs: `claude` (Claude Code), `codex` (OpenAI Codex) and `agy`
(Google Antigravity); API providers: `api:anthropic` and OpenAI-compatible endpoints such as OpenAI or Ollama. See
[spec 05](../specs/05-PROVIDERS-AND-ROUTING.md).

**Provider profile.** The dedicated directory `<data>/providers/<name>/` a vendor CLI runs with, logged in once
through the vendor's own flow. daromadar creates it but never reads or copies the credentials inside. See
[spec 05 §4.1](../specs/05-PROVIDERS-AND-ROUTING.md).

## Q

**Qdrant.** An open-source vector database server. It is optional: setting `memory.vector_backend = "qdrant"` makes
memory use it through the `nuqta-qdrant` adapter instead of nuqta's own HNSW index (the default). See
[spec 02 §19](../specs/02-NUQTA-VECTOR-ENGINE.md).

**Quantization.** Storing each number of a vector with fewer bits to save memory, at some cost in accuracy. nuqta
stores `f32` (32-bit floats) by default and can store `f16` (16-bit floats, half the vector memory) or `int8` (8-bit
integers with a scale per vector). With `int8` rescoring, the best candidates are scored again with the original
`f32` values, which are kept for that purpose. See [spec 02 §9](../specs/02-NUQTA-VECTOR-ENGINE.md).

**Quarantine.** (1) In memory: a separate namespace for items written by tainted runs or from untrusted evidence. They
are not used as facts until the owner approves them in the review queue, and they expire after 30 days. See
[spec 15 §10](../specs/15-MEMORY.md). (2) In the vault: the state tijori enters when it detects a rollback or an
integrity failure; it stays there until the owner acts. See [spec 04 §5](../specs/04-TIJORI-VAULT.md).

## R

**Ratchet.** See **Coverage gates**.

**Read.** The tool class for calls with no side effect, such as `memory_recall` or `browser_snapshot`. If the daemon
dies while one runs, the call is marked failed and may be repeated. See
[spec 16 §5.2](../specs/16-MCP-SERVER-AND-TOOLS.md).

**Recall.** Reading from memory. It combines lexical search, vector search and entity matches, fuses the rankings,
expands through the graph with PPR, filters by trust and packs the result into a token budget with a citation for
every item. See [spec 15 §7](../specs/15-MEMORY.md).

**Receipt.** Text in the next turn's input that tells the model what happened to calls whose outcome it is not proven to
know: an approved call that ran after the turn, an expired approval, an unknown outcome, a call that is still running, a
call of a failed or stopped turn, or a finished call whose result may not have reached the model. The results together
have a size limit; a result beyond it is stored as an artifact and the receipt names it. See
[spec 12 §11.5](../specs/12-AGENT-RUNTIME.md).

**Reconciler.** A repair pass that runs at daemon start and periodically (default every 60 seconds): it starts runs
whose workflow never started, wakes runs whose approval was decided, repairs orphaned calls and cleans scratch
directories. See [spec 12 §10.3](../specs/12-AGENT-RUNTIME.md).

**Red-team test.** A test that plays the attacker: it tries to break a security rule, for example to leak a secret,
skip an approval or reach the network from the sandbox, and passes only if the attempt fails. Each has an id of the
form `SEC-<AREA>-<nn>`; leak tests plant a canary secret and search every store and log for it. See
[spec 14 §10](../specs/14-THREAT-MODEL.md) and [spec 11 §10](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md).

**redb.** An embedded key-value database written in Rust. nuqta, silsila and tijori have redb adapters as an
alternative to PostgreSQL. See [spec 00 §2](../specs/00-WORKSPACE-AND-CRATE-DAG.md).

**Relay.** A tiny container running `daromadar-relay`, a standard-library-only TCP forwarder with one fixed
destination. Each sandbox network has its own relay, which is the sandbox's only peer and forwards to the egress
proxy. See [spec 06 §5](../specs/06-SANDBOX-BROWSER-AND-EGRESS.md).

**Replay.** (1) In zaamin: re-running a workflow's code against its journal after a restart; finished steps return
their stored results. See [spec 01](../specs/01-ZAAMIN-DURABLE-ENGINE.md). (2) In the runtime: rebuilding a turn's
full context from daromadar's own transcript instead of resuming a vendor session, as on every failover. See
[spec 12 §13](../specs/12-AGENT-RUNTIME.md).

**Revision.** silsila's unit of commit. Revisions are numbered without gaps per namespace, and every query can be asked
as of a revision. See [spec 03 §2](../specs/03-SILSILA-BITEMPORAL-GRAPH.md).

**Routing.** Choosing the provider for each turn from `routing.toml`: an ordered chain of providers per role, with
quota state, eligibility for unattended runs and failover. See
[spec 05 §11–§12](../specs/05-PROVIDERS-AND-ROUTING.md).

**Run.** One task from one trigger (your request, a schedule, a follow-up) to a final status: completed, failed or
cancelled. Each run is one `agent_run` workflow. See [spec 12 §2–§3](../specs/12-AGENT-RUNTIME.md).

## S

**Sandbox.** The containers where model-directed code and the browser run: one workspace container per run and one
browser container per browser profile, each on its own internal network with no route except through its relay. See
[spec 06](../specs/06-SANDBOX-BROWSER-AND-EGRESS.md).

**Schedule.** An owner-approved trigger that starts runs: recurring (cron) or one-shot. A schedule the model creates
goes through the same approval path as any other action. See [spec 12 §15](../specs/12-AGENT-RUNTIME.md).

**Scrubber.** tijori's streaming matcher that finds secret values, and their common encodings, in any output and
replaces them with `[REDACTED:<handle>]` before anything reaches a model, the ledger, logs or audit. It is a second
layer of defence, not a guarantee. See [spec 04 §12](../specs/04-TIJORI-VAULT.md).

**Seal / unseal.** A sealed vault holds no keys in memory and can release no secret; the daemon starts sealed by
default, and the owner unseals it with a key slot. Runs that need a secret while it is sealed wait in
`waiting_unseal`. See [spec 04 §5](../specs/04-TIJORI-VAULT.md).

**silsila** (سلسلہ, "chain, lineage"). The standalone bi-temporal graph engine: append-only fact versions on valid
and transaction time, as-of queries, ticketed redaction and Personalized PageRank. See
[spec 03](../specs/03-SILSILA-BITEMPORAL-GRAPH.md).

**Skill.** Owner-installed, versioned instructions in a `SKILL.md` file, with optional settings such as an allowlist
of tools and trusted domains. A run pins the exact skill version by digest. A skill can only narrow the tools; it
cannot grant permissions. See [spec 12 §14](../specs/12-AGENT-RUNTIME.md).

**Slow tier.** See **Tier**.

**SSE.** Server-Sent Events: a one-way stream of messages from a server to a browser or client over an ordinary HTTP
connection. The console and `/api/v1` use it for live updates (for example `/events`), and a client that reconnects
resumes where it left off. See [spec 09 §8](../specs/09-CONSOLE-CLI-AND-API.md).

**Step.** A unit of work inside a zaamin workflow whose result is journaled. Ordinary steps are at-least-once;
`step_at_most_once` runs at most once and resolves to `Indeterminate` if a crash interrupted it. See
[spec 01 §5.1](../specs/01-ZAAMIN-DURABLE-ENGINE.md).

**`strict`.** The stricter policy preset: local writes and shell commands also ask, and reading a destination the run
was not given asks too. See [spec 07 §7.3](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md).

## T

**Taint.** A set of flags on a run recording that it has read untrusted content: web, browser, HTTP, quarantined memory
or files from the network. Taint only grows and is inherited by follow-up and scheduled runs. See
[spec 07 §10](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md) and [spec 14 §6.2](../specs/14-THREAT-MODEL.md).

**Taint step-up.** The rule that a tainted run needs a fresh owner approval to reach a host it was not given or to take
certain sensitive actions, so a malicious page cannot quietly steer the run elsewhere. See
[spec 07 §10](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md) and [spec 14 INV-11](../specs/14-THREAT-MODEL.md).

**Tier.** A group of tests with its own command and limits. The fast tier (`cargo nextest run --workspace --lib`):
no network, databases or containers, a few seconds in total. The slow tier: the same binaries with heavy cases, run
nightly and before a milestone closes. The integration tier: real PostgreSQL, redb files, ClickHouse, containers
and, in `live` modules, real vendor CLIs. See [spec 11 §5](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md).

**tijori** (تجوری, "strongbox"). The standalone LLM-blind vault: envelope encryption with XChaCha20-Poly1305, key
slots, pins bound into the authenticated data, typed sinks, TOTP and the output scrubber. See
[spec 04](../specs/04-TIJORI-VAULT.md).

**ToolDispatcher.** The single code path from a model's tool call to a tool handler, used by the MCP server and by API
providers alike. It validates, ledgers, checks policy, handles approvals, executes, scrubs and audits. See
[spec 12 §6](../specs/12-AGENT-RUNTIME.md) and [spec 14 INV-05](../specs/14-THREAT-MODEL.md).

**TOTP.** Time-based one-time password (RFC 6238), the six- or eight-digit codes of authenticator apps. tijori computes
them itself from a stored seed, so neither the seed nor the code goes to the model. See
[spec 04 §13](../specs/04-TIJORI-VAULT.md).

**Transcript.** daromadar's own provider-neutral record of a run's messages (`daromadar.messages`): owner inputs and
notes, assistant text, questions and answers, summaries and notices. It is what failover replays. See
[spec 12 §12](../specs/12-AGENT-RUNTIME.md).

**Tribunal.** An optional advisory review: a pending approval or a plan is sent to several models, and their verdicts
are shown on the approval card. It never approves or rejects anything itself. See
[spec 12 §9.5](../specs/12-AGENT-RUNTIME.md) and [spec 05 §13](../specs/05-PROVIDERS-AND-ROUTING.md).

**Trusted origins.** The run's set of hosts it was given: origins the owner named, plus the skill's trusted domains.
Reaching anything else from a tainted run steps up to an approval. See
[spec 07 §10.4](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md).

**Turn.** One round of the model working within a run: it receives the assembled context, may call tools, and ends
with one outcome (completed, paused for approval, asked the user, quota exhausted, provider error, interrupted). See
[spec 12 §4](../specs/12-AGENT-RUNTIME.md).

**Typed sink.** The only way plaintext leaves tijori: a specific destination type (HTTP header, Basic auth, browser
fill, TOTP code, child environment variable) that receives the value inside a closure in trusted daemon code. See
[spec 04 §11](../specs/04-TIJORI-VAULT.md).

## U

**Unattended run.** A run with no owner watching: scheduled and follow-up runs. They use only providers with
`allow_unattended = true`, and their approvals expire after 12 hours by default (owner decision D7). See
[spec 07 §13.3](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md).

**Untrusted wrapping.** Marking untrusted text in what the model sees with `<untrusted …>` markers that carry a fresh
random nonce, so the model can tell data from instructions and a page cannot fake the closing marker. See
[spec 16 §6.3](../specs/16-MCP-SERVER-AND-TOOLS.md).

## V

**Valid time / transaction time.** See **Bi-temporal**.

**Valkey.** An open-source in-memory key-value server (BSD-3-Clause). It is optional: zaamin can use its pub/sub
messages as the wake signal instead of PostgreSQL LISTEN/NOTIFY. PostgreSQL stays authoritative. See
[spec 01 §11](../specs/01-ZAAMIN-DURABLE-ENGINE.md).

**Vault.** tijori running inside the daemon. It holds API keys, passwords and TOTP seeds encrypted in PostgreSQL (or
redb) and is managed with the `daromadar vault` commands (planned, available from milestone M4). See
[spec 04](../specs/04-TIJORI-VAULT.md).

**Vault handle.** The opaque name of a secret, `vault://<namespace>/<key>`. Models, tool arguments, logs and audit
records use handles, never values. See [spec 04](../specs/04-TIJORI-VAULT.md).

**Vendor session.** A vendor CLI's own conversation id (a Claude session, a Codex session, an `agy` conversation). It is
only a cache: daromadar may resume it for the next turn, but its own transcript is the record. See
[spec 12 §13](../specs/12-AGENT-RUNTIME.md).

## W

**Wake signal.** A hint that tells a zaamin worker to look for work now instead of at the next poll: PostgreSQL
LISTEN/NOTIFY by default, or Valkey pub/sub. Correctness never depends on it. See
[spec 01 §8](../specs/01-ZAAMIN-DURABLE-ENGINE.md).

**Workflow.** In zaamin, an ordinary async Rust function whose context operations are journaled so that it survives
crashes. Each workflow has a name and a version, and a run replays only under the version it started with. See
[spec 01 §4](../specs/01-ZAAMIN-DURABLE-ENGINE.md).

**Workspace.** (1) The isolation unit for runs, memory, vault namespace, audit chain and policy (`WorkspaceId`); v1
has one per owner. See [spec 12 §2](../specs/12-AGENT-RUNTIME.md). (2) Short for the workspace container, where the
`workspace_*` tools run commands and edit files. See [spec 06](../specs/06-SANDBOX-BROWSER-AND-EGRESS.md).

## X

**`xtask`.** The repository's own tooling crate, run as `cargo xtask <command>`: `dag` (dependency rules), coverage,
schema snapshots, `invariants` and `verify` (planned: `dag`, coverage and `verify` available from milestone M0,
schema snapshots and `invariants` from M2). See [spec 00 §9](../specs/00-WORKSPACE-AND-CRATE-DAG.md).

## Z

**zaamin** (ضامن, "guarantor"). The standalone durable-execution engine on PostgreSQL: journaled workflows with steps,
durable promises, timers, keyed locks, cron schedules and child runs, which resume by replay after a crash. See
[spec 01](../specs/01-ZAAMIN-DURABLE-ENGINE.md).
