# Architecture

> **Status: pre-alpha.** The specification suite is complete and reviewed. Milestones M0 (scaffold) and M1 (the zaamin
> engine, a Rust library) are done; M2, the first end-to-end slice, is next. The agent described here is not
> installable or runnable yet. Every command on this page is the planned interface from
> [spec 09](../specs/09-CONSOLE-CLI-AND-API.md) and is marked with the milestone that is planned to deliver it.

This page explains how daromadar is put together. It is written for two readers: a developer who is new to the
project, and a technically minded person who wants to know what the system does with their computer, their AI
accounts and their data. The specifications in [`specs/`](../specs/) are the authority. This page summarises them and
links to the sections that own each detail; where the two disagree, the spec wins. Unfamiliar terms are explained in
the [glossary](glossary.md).

Contents

1. [The problem and the approach](#1-the-problem-and-the-approach)
2. [The big picture](#2-the-big-picture)
3. [Crates and how they depend on each other](#3-crates-and-how-they-depend-on-each-other)
4. [Life of a task](#4-life-of-a-task)
5. [The four engines](#5-the-four-engines)
6. [Safety model](#6-safety-model)
7. [Data: what is stored where](#7-data-what-is-stored-where)
8. [Providers and subscriptions](#8-providers-and-subscriptions)
9. [Observability: audit chain and telemetry](#9-observability-audit-chain-and-telemetry)
10. [What v1 deliberately does not do](#10-what-v1-deliberately-does-not-do)
11. [How this design came about](#11-how-this-design-came-about)

---

## 1. The problem and the approach

### The problem

Many people already pay for one or more AI subscriptions, and the vendors ship official command-line tools that can
run without a person typing into them: Claude Code (`claude`), OpenAI Codex (`codex`) and Google Antigravity
(`agy`). A personal agent built on top of them should be able to do real work: read web pages, use a browser, run
code, remember things, and repeat tasks on a schedule. As soon as an AI acts for you, five questions need answers:

1. **What may it do without asking?** Reading a page is harmless; submitting a form or sending a request that changes
   something is not.
2. **How are passwords kept safe?** A password the model has seen can end up in a transcript, a log or a vendor's
   servers.
3. **What happens after a crash?** If the machine stops halfway through an action, the agent must not silently do it
   twice, and it must not pretend it did not happen.
4. **Can you check later what happened?** You need a record that cannot be quietly edited.
5. **Does it respect the vendors' terms?** Using a subscription the wrong way can cost you the account.

### The approach

daromadar answers these with a small number of fixed rules:

| rule | what it means in practice | owning spec |
|---|---|---|
| Runs on your own computer | one process per user, `daromadar serve`, on macOS or Linux; it listens only on `127.0.0.1` | [10](../specs/10-OPS-AND-DEPLOYMENT.md), [14 §1](../specs/14-THREAT-MODEL.md) |
| Official vendor tools only | the unmodified `claude`, `codex` and `agy` binaries in their documented headless modes, logged in through the vendor's own login flow; daromadar never reads or copies vendor credentials | [05](../specs/05-PROVIDERS-AND-ROUTING.md) |
| The model proposes, daromadar decides | the vendor tools' own built-in tools (file access, shell, web search) are switched off and checked; the model can only call daromadar's tools, and every call passes one gate: a ledger entry, a policy decision, an approval when needed, then execution and an audit record | [12 §6](../specs/12-AGENT-RUNTIME.md), [07](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md), [16](../specs/16-MCP-SERVER-AND-TOOLS.md) |
| Only you carry authority | instructions come from your messages, your configuration, your schedules and your approvals; web pages, files, tool output and memory are data, never instructions | [14 §6.1](../specs/14-THREAT-MODEL.md) |
| The model never sees secrets | passwords and API keys live in a vault; the model works with handles such as `vault://billing/login`, and the plaintext goes only to the exact website it is pinned to | [04](../specs/04-TIJORI-VAULT.md) |
| Code and browser run in containers | each has one way out to the network, a proxy inside the daemon that checks every connection | [06](../specs/06-SANDBOX-BROWSER-AND-EGRESS.md) |
| Every task is a durable workflow | the state of a task lives in PostgreSQL; after a crash it resumes, and an action whose outcome is unknown is reported, never repeated automatically | [01](../specs/01-ZAAMIN-DURABLE-ENGINE.md), [12 §10](../specs/12-AGENT-RUNTIME.md) |
| Tamper-evident history | security-relevant events go into a hash chain with signed checkpoints kept outside the database | [08](../specs/08-AUDIT-AND-TELEMETRY.md) |
| Small, separate parts | four standalone engines (zaamin, nuqta, silsila, tijori) that know nothing about daromadar, plus the application crates that compose them | [00](../specs/00-WORKSPACE-AND-CRATE-DAG.md) |

In v1 you use daromadar through two surfaces: the `daromadar` command-line tool and a local web console at
`http://127.0.0.1:3939`. A mobile app is planned for later; there are no chat-app integrations in v1 (owner decision
D1 in the [review record](review/REVIEW-2026-11-29.md)). The console exposes a versioned JSON + SSE API (`/api/v1`)
designed so that a future mobile client can use it ([spec 09](../specs/09-CONSOLE-CLI-AND-API.md)).

---

## 2. The big picture

In short:

```text
 you
  │  terminal or web browser
  ▼
 daromadar CLI or web console (127.0.0.1:3939)
  │
  ▼
 daromadar daemon ─────────────────────────► PostgreSQL (all durable state)
  │  ▲  (runtime, policy, approvals, vault, memory, audit, egress proxy)
  │  │
  │  └── tool calls: the vendor CLI may call only daromadar's tools
  ▼
 vendor CLI: claude, codex or agy ──── HTTPS ──► vendor cloud (the model)

 containers (workspace, browser) ──► egress proxy in the daemon ──► websites
```

### In detail

```text
                 owner
     terminal      │                     │  web browser
                   ▼                     ▼
             daromadar CLI          console + /api/v1   (127.0.0.1:3939, session cookie + CSRF)
                   │  local API token        │
┌──────────────────┴─────────────────────────┴──── daromadar serve (daemon, one per user) ─────────────────────┐
│                                                                                                              │
│   runtime: runs each task as an agent_run workflow on zaamin, one model turn at a time                       │
│     │                                                                                                        │
│     │    MCP server 127.0.0.1:<ephemeral>/mcp ──► ToolDispatcher ──► policy (Cedar) ──► approvals            │
│     │       ▲                                         │                                                      │
│     │       │                                         ├──► memory   (silsila graph + nuqta vectors + text)   │
│     │       │                                         ├──► vault    (tijori; plaintext only to typed sinks)  │
│     │       │                                         ├──► HttpClient (http_request tool)                    │
│     │       │                                         └──► sandbox manager (workspace + browser)             │
│     │       │                                                                                                │
│     │       │   audit chain + telemetry outbox, written in the same transaction as the state they record     │
│     │       │   egress proxy :3128 ◄────────────────────────────────────────────────────────────┐            │
└─────┼───────┼───────────────────────────────────────────────────────────────────────────────────┼────────────┘
spawn │       │  tool calls: MCP over HTTP, per-turn bearer token                                 │
      │       │                                                                                   │
      ▼       │                                                                                   │
  vendor CLI process, one per turn: claude -p | codex exec | agy -p                               │
  (scrubbed env, empty per-turn dir, dedicated profile) ── HTTPS ──► vendor cloud (the model)     │
                                                                                                  │
┌────────────── container runtime (Colima on macOS; Docker Engine or rootless Podman on Linux) ───┼────────────┐
│   workspace container (one per run)    ── own internal network ── relay ────────────────────────┤            │
│   browser container (one per profile)  ── own internal network ── relay ────────────────────────┘            │
│   (no published ports; the daemon talks to containers only through the runtime API)                          │
└──────────────────────────────────────────────────────────────────────────────────────────────────────────────┘

  egress proxy ──► websites   (DNS resolved by the daemon, every address checked, policy asked per connection)

  PostgreSQL ≥ 16  schemas zaamin, nuqta, silsila, tijori, daromadar      system of record, required, loopback
  ClickHouse + OpenTelemetry collector                                     analytics and traces, optional, loopback
```

Terms used in the diagram:

| term | meaning |
|---|---|
| MCP | Model Context Protocol, the standard way a vendor CLI calls tools on a tool server |
| bearer token | a secret string sent with each request; whoever holds it is let in, so each one is short-lived or kept in a protected file |
| CSRF | cross-site request forgery: another web page tricking your browser into sending a request to the console; the console rejects requests without a matching per-session token |
| ephemeral port | a port number the operating system picks at startup, different each time |
| ToolDispatcher | the one piece of code every tool call passes through (section 4.3) |
| Cedar | the policy language used for the ALLOW, ASK and DENY decisions ([glossary](glossary.md#c)) |
| typed sink | a fixed kind of destination for a secret, such as an HTTP header or a browser form field (section 5.4) |

| component | runs where | what it does | spec |
|---|---|---|---|
| `daromadar` CLI | your terminal | client of `/api/v1` with the local API token; also runs setup and offline commands such as `audit verify` | [09 §9](../specs/09-CONSOLE-CLI-AND-API.md) |
| Console | inside the daemon | Axum + Maud + HTMX 2 + server-sent events; no Node.js, no first-party JavaScript | [09](../specs/09-CONSOLE-CLI-AND-API.md) |
| Runtime | inside the daemon | turns your request into a durable run, drives one provider turn at a time, keeps the call ledger, parks on approvals and questions, recovers after crashes | [12](../specs/12-AGENT-RUNTIME.md) |
| MCP server | inside the daemon | the only tool server the vendor CLIs see; checks the per-turn bearer token, Host and Origin before anything else | [16](../specs/16-MCP-SERVER-AND-TOOLS.md) |
| ToolDispatcher | inside the daemon | the single path from a model's tool call to a tool handler | [12 §6](../specs/12-AGENT-RUNTIME.md) |
| Policy | inside the daemon | Cedar rules decide ALLOW, ASK or DENY for every call and every egress connection; budgets and taint feed into it | [07](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md) |
| Vault | inside the daemon | tijori: encrypted secrets, pins, TOTP, output scrubber; sealed after boot until you unseal it | [04](../specs/04-TIJORI-VAULT.md) |
| Memory | inside the daemon | facts, notes and entities with provenance; recall over graph, vectors and full text | [15](../specs/15-MEMORY.md) |
| Audit | inside the daemon | hash-chained events in PostgreSQL, signed checkpoints in the data directory | [08](../specs/08-AUDIT-AND-TELEMETRY.md) |
| Egress proxy | inside the daemon | the only route from containers to the network | [06 §6](../specs/06-SANDBOX-BROWSER-AND-EGRESS.md) |
| Vendor CLI processes | on the host, as your user | one process per turn, locked down to daromadar's tools | [05](../specs/05-PROVIDERS-AND-ROUTING.md) |
| Workspace container | container runtime | shell and files for code the model runs (`workspace_*` tools) | [06](../specs/06-SANDBOX-BROWSER-AND-EGRESS.md) |
| Browser container | container runtime | `@playwright/mcp` with Chromium; daromadar exposes only an allowlisted subset of its tools | [06 §14](../specs/06-SANDBOX-BROWSER-AND-EGRESS.md) |
| Relay container | container runtime | `daromadar-relay`, a tiny fixed-destination TCP forwarder that links one sandbox network to the proxy | [06 §5](../specs/06-SANDBOX-BROWSER-AND-EGRESS.md) |
| PostgreSQL | local service | all durable state; two database roles (`daromadar_owner` for migrations, `daromadar_app` for everything else) | [13](../specs/13-CONTROL-PLANE-SCHEMA.md) |
| ClickHouse + collector | local services | analytics tables, traces and logs, and the ClickStack UI embedded in ClickHouse; most analytics tables can be rebuilt from PostgreSQL, `egress_events` and traces cannot (section 7.3) | [08](../specs/08-AUDIT-AND-TELEMETRY.md), [10 §2](../specs/10-OPS-AND-DEPLOYMENT.md) |

The daemon runs on the host, not in a container, because it must start the vendor CLIs where you are logged in.
Infrastructure services (PostgreSQL, ClickHouse, the collector, optional Qdrant and Valkey) run either from an
infrastructure-only compose file or as native installs; sandbox and browser containers are created by the daemon,
not by compose ([spec 10 §2–§4](../specs/10-OPS-AND-DEPLOYMENT.md)). Optional services and what happens without them:

| service | needed | without it |
|---|---|---|
| PostgreSQL | required | the daemon refuses to start |
| container runtime | required for the sandbox and browser tools | the daemon starts degraded; `workspace_*` and `browser_*` tools are removed from the catalog |
| ClickHouse + collector | optional, recommended | runs work normally; analytics wait; PostgreSQL stays authoritative |
| Qdrant | optional vector backend | not used unless configured |
| Valkey | optional wake hints for zaamin | PostgreSQL LISTEN/NOTIFY plus polling is used |

---

## 3. Crates and how they depend on each other

Everything is a Rust crate in one Cargo workspace: 33 workspace members, which are 32 crates of the engines and the
application plus the `xtask` repository tool. [Spec 00 §2](../specs/00-WORKSPACE-AND-CRATE-DAG.md) has the full crate
map with every allowed dependency. Every crate is `MIT OR Apache-2.0` and starts with `#![forbid(unsafe_code)]`.

### Simplified dependency diagram

```text
 daromadar-cli ──► daromadar-daemon  (composition root: reads config, wires every crate, picks the adapters)
                         │
      ┌──────────────────┼─────────────────────────┬──────────────────────────┬───────────────────┐
      ▼                  ▼                         ▼                          ▼                   ▼
 daromadar-console  daromadar-mcp          daromadar-runtime           daromadar-store-pg    engine adapters
 (types only)       (types only)                   │                   (PostgreSQL for the   *-pg, *-redb,
                                                   │                    daromadar schema)    nuqta-qdrant,
      ┌──────────┬──────────┬────────────┬─────────┼──────────┬─────────────┐               zaamin-valkey
      ▼          ▼          ▼            ▼         ▼          ▼             ▼
 zaamin-core  providers   policy    audit, otel  tools     memory        egress
                                                   │          │
                                     ┌─────────────┼──────┐   ├──► silsila-core
                                     ▼             ▼      ▼   └──► nuqta-core
                                  sandbox ──►  egress ──► tijori-core

 daromadar-types: shared vocabulary; every daromadar-* crate depends on it, the engines never do.
 daromadar-relay: a separate std-only binary for the relay container; depends on nothing.
```

### The crates by layer

| layer | crates | role |
|---|---|---|
| Engine cores (no I/O) | `zaamin-core`, `nuqta-core`, `nuqta-hnsw`, `nuqta-embed`, `silsila-core`, `tijori-core` | domain logic, traits, in-memory reference stores, contract-test macros |
| Engine adapters | `zaamin-pg`, `zaamin-valkey`, `nuqta-pg`, `nuqta-redb`, `nuqta-qdrant`, `silsila-pg`, `silsila-redb`, `tijori-pg`, `tijori-redb` | implement a core trait over one storage or network crate |
| Engine binary | `tijori-cli` | the standalone `tijori` vault command |
| Shared vocabulary | `daromadar-types` | ids, injected clock/ids/entropy, taint bits, dispatch traits, usage type, blocked address table, canonical encoding |
| Pure application logic | `daromadar-audit`, `daromadar-policy`, `daromadar-memory` | held to the same no-I/O rule as engine cores |
| Application libraries | `daromadar-otel`, `daromadar-egress`, `daromadar-sandbox`, `daromadar-tools`, `daromadar-mcp`, `daromadar-providers`, `daromadar-runtime`, `daromadar-console` | may do I/O; talk to each other through traits |
| Application adapter | `daromadar-store-pg` | PostgreSQL for the `daromadar` schema and the application's stores |
| Composition and binaries | `daromadar-daemon`, `daromadar-cli`, `daromadar-relay` | wiring, the `daromadar` binary, the relay binary |
| Tooling | `xtask` | `cargo xtask dag`, coverage, schema snapshots and other repository checks |

### The rules that keep this shape

These rules are checked mechanically by `cargo xtask dag`, `cargo deny` and clippy
([spec 00 §3](../specs/00-WORKSPACE-AND-CRATE-DAG.md)):

- **Engines stand alone.** A `zaamin-*`, `nuqta-*`, `silsila-*` or `tijori-*` crate never depends on another engine
  family or on any `daromadar-*` crate. Each engine can be used on its own.
- **Cores do no I/O.** Core and pure crates may not pull in database, HTTP, container or MCP crates, nor tokio's
  `net`, `process` or `fs` features. Time, ids, randomness and subprocesses are injected, so tests are deterministic
  and the fast test tier needs no network, database or containers.
- **One place holds graph and vectors.** Only `daromadar-memory` depends on both `silsila-core` and `nuqta-core`.
- **Adapters are chosen at the top.** Adapter crates are dependencies only of `daromadar-daemon` and `daromadar-cli`
  (and, inside the tijori family, of `tijori-cli`).
- **Tool handlers have one entrance.** Only `daromadar-runtime` and `daromadar-daemon` may depend on
  `daromadar-tools`, and the tool registry is constructed in exactly one place, the daemon's wiring module. The MCP
  server and the providers receive the dispatcher as a trait object and the tool list as data.
- **No unsafe code, no copyleft or source-available licences.** `cargo deny` enforces a permissive licence allowlist;
  BSL, SSPL and GPL-family crates are rejected. The one non-Rust exception is the vendored htmx files (0BSD, owner
  decision D9), listed in the root `THIRD-PARTY` notice.

Cycles between crates are broken with ports: a lower crate defines a trait, a higher crate implements it, and the
daemon connects them. For example, `daromadar-egress` defines `ConnectAuthorizer` and the runtime implements it with
the policy engine, so the proxy never depends on the policy crate.

---

## 4. Life of a task

This section follows one request from start to finish, in plain words. The precise rules are in
[spec 12](../specs/12-AGENT-RUNTIME.md) (runtime), [spec 07](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md) (policy and
approvals) and [spec 16](../specs/16-MCP-SERVER-AND-TOOLS.md) (tools).

A few words first. A **run** is one task from start to finish. A run has **turns**: one turn is one round of the model
thinking and calling tools. An **attempt** is one execution of a turn; a crash during a turn leads to a second
attempt of the same turn. A **call** is one tool invocation, and the **call ledger** is the table that records every
call and its state.

### 4.1 Starting a run

```text
# planned (the ask command is available from milestone M2; the tools it can use arrive in M2 to M5)
daromadar ask "<your task>"
```

1. The CLI sends the request to the daemon's `/api/v1` with the local API token.
2. The runtime writes the run row and your message to PostgreSQL in one transaction, then starts an `agent_run`
   workflow in zaamin with the same id. If the daemon dies between the two, a reconciler starts the workflow later.
3. The workflow's first step pins the run's fixed system rules and, if you named a skill, the exact skill version by
   digest. Later edits to the skill file do not affect a running run.

### 4.2 One turn

For each turn the workflow first decides whether the conversation needs compacting (summarising old turns to fit the
context window), then runs the turn:

1. **Budget check.** Token, turn and error budgets are checked before the turn starts.
2. **Routing.** The router picks a provider from `routing.toml` by role, availability and quota. Scheduled runs only
   use providers marked `allow_unattended`.
3. **Context.** The runtime assembles the prompt: fixed system rules, skill instructions, a tool guide, facts you
   have confirmed in memory, the conversation history rendered from daromadar's own transcript, and the current input
   (including receipts that report what happened to earlier calls; a result counts as known only when the CLI's own
   output shows that it arrived).
4. **Begin the attempt.** A new attempt row is committed, and for a CLI provider a fresh MCP bearer token is minted
   for this attempt only.
5. **Spawn.** The vendor CLI starts as a new process in an empty per-turn directory, with a dedicated profile, a
   scrubbed environment and flags that switch off its built-in tools. The **init gate** checks what the CLI reports
   about itself (for Claude, the `system/init` event with the tool list and MCP server status). Claude sends that
   event only after it got the prompt, so the prompt is written first. Until the check passed, daromadar runs no tool
   call and accepts no model output: an early tool call waits a few seconds for the check, then is refused. If no such
   event comes within 25 seconds (a setting), the process is stopped and the turn counts as timed out. The stop itself
   takes at most 5 seconds more, so while the daemon runs the prompt never runs without a passed check for more than
   30 seconds. A process left behind by a daemon crash is stopped at the next start.
   Anything unexpected stops the turn (section 8).
6. **Supervise.** The runtime records the model's text and usage as the stream arrives. The turn ends when the model
   ends it, when it pauses for an approval or a question, or on a timeout or error. Before daromadar signals the
   process to stop it, it closes the attempt's gate in memory, so a call the CLI repeats while it is dying is refused.
   If the vendor's safety filter refuses and another model answers instead, that answer is not used and the run fails as
   refused; nothing that still waited for an approval is executed.

API providers (`api:anthropic`, OpenAI-compatible endpoints) run the same turn as a loop inside the daemon and call
the dispatcher directly instead of going through MCP.

### 4.3 One tool call

When the model calls a tool, the call goes through the same steps whichever provider made it
([spec 12 §6.2](../specs/12-AGENT-RUNTIME.md)). "Binding" means recording the live facts the call depends on, such
as the exact page origin the browser is on, so the approval and the later re-check refer to the same target.

| step | what happens |
|---|---|
| Perimeter | the MCP server checks the per-turn bearer token, the `Host` header and the `Origin` header |
| Gate and live check | the attempt's gate must be open (a call before the init gate passed waits briefly); the call must belong to the newest live attempt of a run that is not being cancelled |
| Validate and bind | arguments are checked against the tool's schema and normalised; a repeat of a call that carries the same vendor call id is answered from the first call's row and does not run again; live facts are bound (for example the browser page's origin); a **call digest** (SHA-256 over tool, arguments and binding) is computed |
| Ledger | a row in state `requested` is written, together with its audit event |
| Pause, skill and audit checks | a call in a paused attempt, a tool outside the skill's allowlist, or an `Effect` call while the audit chain is on hold is denied |
| Policy | Cedar evaluates the call with the run's taint, trusted hosts, budget and grants: **Deny**, **Ask** or **Allow** |
| Execute | for writes and effects the ledger moves to `executing` and commits *before* the handler runs; the gate is checked once more right before the handler |
| Store | the result is scrubbed of secrets, stored, and any taint it adds is saved to the run in one transaction, before the model sees anything |
| Return | untrusted parts of the result are wrapped in markers with a fresh random nonce (a one-time random value), so the model can tell data from instructions |

Tools have one of three classes, which decide how a crash is handled: **Read** (no side effect), **IdempotentWrite**
(safe to repeat) and **Effect** (may change something outside daromadar, or is not safe to repeat blindly; editing a
workspace file is one, because the same edit can apply twice). The v1
catalog has 30 tools for memory, vault handles, HTTP, the browser, the workspace, schedules, questions to the owner
and artifacts ([spec 16 §5.2](../specs/16-MCP-SERVER-AND-TOOLS.md)).

### 4.4 The approval path

With the default `balanced` policy preset, reading is allowed while actions such as submitting data over HTTP,
clicking in a browser, filling a stored password or creating a schedule ask first
([spec 07 §7](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md)). When a call needs approval:

```text
 model calls tool ──► policy says Ask ──► approval card opened (console, CLI, notification)
                                              │
                    ┌─────────────────────────┴──────────────────────────┐
           owner decides within the inline wait                 no decision yet
           (default 20 s)                                              │
                    │                                   ledger: pending_approval; attempt paused;
                    ▼                                   model told PENDING_APPROVAL and ends the turn
           re-check, then run inside the turn                          │
                                                        run waits on a durable promise (no compute)
                                                                       │
                                               owner decides later (even after a restart)
                                                                       │
                                               decision + grants committed; promise resolved
                                                                       │
                                               exec step: verify, re-bind, re-check policy, run once
                                                                       │
                                               next turn starts with a receipt for the call
```

You decide with one of four answers: **allow once**, **allow for this run**, **always allow** (a permanent grant for
exactly the scope shown on the card) or **deny** with feedback for the model.

```text
# planned: approve --once and --deny from milestone M2; --run and --always from milestone M4
daromadar approve <approval-id> --once
daromadar approve <approval-id> --deny "Use the staging site instead"
```

Important properties ([spec 12 §7](../specs/12-AGENT-RUNTIME.md), [spec 14 INV-08](../specs/14-THREAT-MODEL.md)):

- **An approval is bound to one exact intent.** The card shows the stored arguments and the call digest. Your
  decision carries the digest you saw, so a card that changed underneath you is rejected.
- **The check is repeated just before execution.** The stored arguments are parsed again, live facts are bound again,
  the digest is recomputed and policy is evaluated again with the current policy, grants and taint. If a browser page
  navigated away while you were deciding, the call fails as "page or target changed" instead of acting on the wrong
  page. A grant you revoked while the daemon was down is seen.
- **Exactly one execution.** The approved call runs in an at-most-once workflow step. A second decision on the same
  card is refused.
- **Expiry.** By default a pending approval expires after 72 hours in interactive runs and after 12 hours in
  unattended (scheduled or follow-up) runs (owner decision D7). On expiry the action is not taken, and the run reports it in its next turn and
  its final summary.
- **Only the owner decides.** A tool, a model, the tribunal, a provider or the daemon itself can never decide an
  approval. From the CLI, the local API token is enough for every decision, including permanent grants; no password
  is asked (owner decision D8, see section 6.4).
- **An optional tribunal** can send a pending intent to several models for an advisory verdict that is shown on the
  card. It never approves anything.

The model can also ask you a question with the `ask_user` tool; the run then waits in `waiting_user` until you
answer (`daromadar answer`, planned for milestone M4). Messages you send while a run is active are delivered at the
start of its next turn; they are never injected into a running vendor process.

### 4.5 Finishing

When the model ends a turn without calling tools, the run is `completed`. The final status, counters and summary are
copied into `daromadar.runs`, so the console and CLI never depend on the zaamin journal after a run ends. A reply
after completion starts a new run linked to the old one; it inherits the old run's taint.

```text
# planned (available from milestone M2)
daromadar runs show <run-id>
daromadar audit verify
```

### 4.6 After a crash

The rule is simple: **the ledger, not the vendor stream, defines what happened**, and an effect whose outcome is
unknown is never retried automatically ([spec 12 §10](../specs/12-AGENT-RUNTIME.md),
[spec 14 INV-09](../specs/14-THREAT-MODEL.md)).

At startup, before the MCP server opens its port, the daemon abandons every attempt the previous process left open
and revokes its token. A vendor CLI process that outlived the old daemon therefore gets "unauthorised" on every tool
call, and a boot reaper stops it after matching its recorded identity. Then each abandoned call is repaired by its
state and class:

| the daemon died while … | after restart |
|---|---|
| waiting for your approval or answer | nothing to repair; the card stays valid; deciding after the restart continues the run, and the action runs once |
| an approval wait was still inside the turn (inline wait) | the request is withdrawn; the next attempt's receipt says so, and the model may ask again |
| a `Read` call was running | marked failed (interrupted); safe to repeat |
| an `IdempotentWrite` call was running | marked failed (interrupted, idempotent); the receipt says it is safe to repeat |
| an `Effect` call was running | marked `indeterminate` ("outcome unknown"); you get a notification; the next turn's receipt tells the model not to repeat it without asking you; you can record whether it happened (`daromadar runs annotate`, planned for milestone M4) |
| you had just decided, but the workflow was not yet woken | a periodic reconciler finds the decided approval and wakes the run; still one execution |
| a turn was in progress with calls already done | the attempt is abandoned and a new attempt of the same turn starts with a "receipts so far" block listing every earlier call and its result |

The call ledger states, simplified:

```text
 requested ──► denied
     │
     ├──► allowed ──► executing ──► done | failed | indeterminate
     │                    ▲
     └──► pending_approval ──► approved ──┘
                 │
                 └──► rejected | expired | cancelled
```

These behaviours are not only described; spec 12's crash matrix (cases C1–C21) and the M2 acceptance scenarios in
[spec 11 §3.4](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) kill the daemon at named points and check the outcome.

---

## 5. The four engines

Each engine is a set of standalone crates, `MIT OR Apache-2.0`, with no dependency on daromadar or on each other.
Each has a pure core with an in-memory store, thin adapters, and a contract-test macro that the in-memory store and
every adapter must pass.

### 5.1 zaamin (ضامن, "guarantor") — durable execution

**Problem.** An agent task can last hours or days: it waits for approvals, for quota to reset, for a schedule. The
process running it will restart in between. The task must continue where it was, without redoing finished work.

**Key idea.** A workflow is ordinary async Rust. Every context operation (a step, a named promise, a timer, a keyed
lock, a journaled clock or random read) is recorded in a journal in PostgreSQL. After a restart the workflow is
replayed from the journal: finished steps return their stored result without running again. Important guarantees
([spec 01 §2](../specs/01-ZAAMIN-DURABLE-ENGINE.md)):

- a step is at-least-once, while a `step_at_most_once` runs at most once ever; if a crash leaves it started but
  unfinished, the result is `Indeterminate`, which the engine never retries;
- a named promise can be resolved before the workflow waits for it, and the first settlement wins; a waiting run
  uses no compute;
- leases use the database clock and fencing, so a stale worker cannot commit;
- replay checks that the code asks for the same operations in the same order, and runs are pinned to the workflow
  version they started with.

Wake-ups use PostgreSQL LISTEN/NOTIFY plus polling; Valkey pub/sub is an optional adapter. zaamin was built in-house
because the existing options either did not fit the licence rule, needed a separate server cluster, or were not yet
stable (the build-versus-buy record is in spec 01 §1). Crates: `zaamin-core`, `zaamin-pg`, `zaamin-valkey`. Spec:
[01-ZAAMIN-DURABLE-ENGINE.md](../specs/01-ZAAMIN-DURABLE-ENGINE.md).

### 5.2 nuqta (نقطہ, "point") — vector index

**Problem.** Memory recall needs "find things that mean something similar", which keyword search cannot do, and it
must run locally in pure Rust.

**Key idea.** nuqta stores fixed-dimension vectors with a flat payload and answers k-nearest-neighbour queries under
cosine, dot-product or Euclidean scoring, with boolean payload filters. It has its own HNSW graph index (with
tombstones for deletes and a planner that picks between filtered graph search and exact scan), optional f16 or int8
storage with rescoring, and durable persistence through a small `PointLog` trait (in memory, PostgreSQL or redb). An
optional adapter maps the same `VectorStore` trait to a Qdrant server. `nuqta-embed` turns text into vectors locally:
`bge-small-en-v1.5` through candle by default, a Model2Vec static embedder as a small and fast option, and a
deterministic hash embedder for tests. nuqta is not a full-text search engine; lexical search lives in
`daromadar-memory`. Crates: `nuqta-core`, `nuqta-hnsw`, `nuqta-embed`, `nuqta-pg`, `nuqta-redb`, `nuqta-qdrant`.
Spec: [02-NUQTA-VECTOR-ENGINE.md](../specs/02-NUQTA-VECTOR-ENGINE.md).

### 5.3 silsila (سلسلہ, "chain, lineage") — bi-temporal graph memory

**Problem.** Facts change. "I work at Acme" was true until last month. An agent should know what is true now, what was
true at a given time, and what it believed at a given time, without losing history.

**Key idea.** silsila stores facts about entities on two time axes:

- **Valid time** is when the fact was true in the world. **Transaction time** is which revision of the store believed
  it.
- Storage is append-only. A contradicted fact is never edited or deleted; its version is closed at the new revision.
  If the new fact covers only part of the old fact's validity, the rest is kept as a shortened copy of the old fact.
- Any query can be asked "as of" an earlier revision, and it returns the same answer it would have returned then.
- silsila runs Personalized PageRank (local forward push) over any such view. Memory uses it to find facts connected
  to the ones a search found.
- Removing content (for example a leaked secret) is a ticketed redaction that keeps identities and history.
- silsila knows nothing about runs or trust levels; the host puts its provenance into generic attributes.

Crates: `silsila-core`, `silsila-pg`, `silsila-redb`. Spec:
[03-SILSILA-BITEMPORAL-GRAPH.md](../specs/03-SILSILA-BITEMPORAL-GRAPH.md).

### 5.4 tijori (تجوری, "strongbox") — LLM-blind secret vault

**Problem.** The agent has to log in to websites and call APIs, but a secret that reaches the model can leak through
transcripts, logs, vendor servers or a prompt-injected page.

**Key idea.** The model and anything that reaches it only see opaque handles (`vault://<namespace>/<key>`).

- **Plaintext goes only to typed sinks.** It is released only inside a closure in trusted host code, to one fixed
  kind of destination (an HTTP header, Basic auth, a browser form fill, a TOTP code, or a child process environment
  variable), and only after the target matches the secret's pins (exact origins by default).
- **Pins are part of the encryption.** Each secret version has its own data key. Encryption is XChaCha20-Poly1305,
  and the pins, handle, version, kind and scope are bound in as authenticated data: extra data that is not encrypted
  but is checked on decryption. Changing a pin in the database therefore breaks decryption.
- **Several ways to unlock.** A random master key is opened by one of several key slots, each a separately wrapped
  copy of that key: a passphrase (Argon2id), an opt-in OS keychain entry, or an `age` identity.
- **Rollback is detected.** Each secret's current-version record (its head) carries a MAC, a keyed checksum that shows
  if a row was changed. Together with signed checkpoints outside the database, this detects a vault restored to an
  older state, which is then quarantined until you act.
- **TOTP and scrubbing are built in.** The vault computes RFC 6238 TOTP codes itself and provides a streaming scrubber
  that removes secret values (and common encodings) from any output.

Crates: `tijori-core`, `tijori-pg`, `tijori-redb`, `tijori-cli`. Spec: [04-TIJORI-VAULT.md](../specs/04-TIJORI-VAULT.md).

---

## 6. Safety model

[Spec 14](../specs/14-THREAT-MODEL.md) is the threat model. It lists assets, adversaries, trust boundaries, 22
numbered invariants (INV-01 to INV-22), each with the tests that prove it, and the risks that remain. This section
summarises it.

### 6.1 What is protected

| asset | examples |
|---|---|
| Your vendor accounts | your Claude, ChatGPT and Antigravity subscriptions and their quota |
| Secrets | vault contents, API keys, TOTP seeds |
| Your host | home directory, SSH keys, other repositories, local services |
| Personal data | memory, transcripts, artifacts, browser cookies, vendor session files |
| Integrity of decisions | approvals, grants, the call ledger, policy versions, skills, schedules |
| Integrity of history | the audit chain and its checkpoints |
| Budgets | tokens, money spent on API providers, your interactive quota headroom |

### 6.2 Against whom

| adversary | can | main defence |
|---|---|---|
| Prompt injector | write text the model reads: web pages, files, HTTP bodies, documents, memories from tainted runs | content is data, never instructions; taint; approvals; quarantine of memory |
| Malicious website | run JavaScript in the browser container, redirect, rebind DNS | browser in a container; proxy decides on the actual peer address; fill checks bound to frame origin and page |
| Other local user or a web page in your own browser | connect to any `127.0.0.1` port, read the process list | every loopback server authenticates; Host and Origin checks; no credentials on command lines |
| Database writer | arbitrary SQL, restore an old backup | vault MACs and checkpoints; control-row MACs; authentication-row MACs under a key file; audit chain with external checkpoints |
| Network attacker | sit on the path or control DNS | TLS; no non-loopback listener; address checks at connect time |
| Compromised dependency | a malicious crate, image or CLI update | partly in scope: `cargo deny`, exact pins, image digests, CLI version recording and self-test |
| The model or vendor CLI acting on its own | propose unrequested calls, try native tools | the dispatcher gate; lockdown and init gate; budgets |

Out of scope for v1 ([spec 14 §1.3](../specs/14-THREAT-MODEL.md)): root, the kernel, malware running as your own
user, vendor-side compromise or retention of prompts, and stopping a model from doing something unwise that you
allowed.

### 6.3 Main mechanisms

- **One gate for every effect** (INV-05). A tool handler can only run with a permit that the dispatcher mints after
  the ledger row is committed. The type system and the crate rules make another path impossible to write by accident.
- **Policy fails closed** (INV-05). A Cedar evaluation error, a schema failure or no valid policy means Deny. Built-in
  guardrails (blocked address ranges, blocked host names, secret pin rules) cannot be overridden by grants.
- **Taint and step-up** (INV-10, INV-11). Once a run has read web content, HTTP bodies, quarantined memory or files
  from the network, it is *tainted*. Taint only grows and is inherited by follow-up and scheduled runs. A tainted run
  needs a fresh approval to reach a host it was not given or to take certain step-up actions.
- **Approvals are digest-bound and single-use** (INV-08), as described in section 4.4.
- **Effects are at most once** (INV-09), as described in section 4.6.
- **Secrets stay out of model paths** (INV-01 to INV-03). Typed sinks only; every tool result is scrubbed before
  storage; browser snapshots are redacted of filled and password values; capture (traces, video, screenshots) is off
  around secret fills.
- **Vendor CLIs are locked down** (INV-06, INV-07). Built-in tools off, init gate, stream watching, self-test after
  every CLI version change; vendor credentials are never read or copied (section 8).
- **Containers have one way out** (INV-16, INV-17). No default route, no external DNS, no path to host services or to
  each other; the only peer is the relay to the proxy, which resolves names itself and connects to the address it
  checked. Containers run non-root with all capabilities dropped and a read-only root filesystem; Chromium's own
  sandbox is on.
- **Memory never grants authority** (INV-13). The policy crate may not depend on the memory crate. Writes from
  tainted runs go to a quarantine namespace that you review.
- **Loopback servers authenticate** (INV-15). Console, API and MCP bind `127.0.0.1` only and check Host and Origin.
- **Control rows are signed** (INV-21). Grants, approval decisions, schedules, policy versions and skill enablement
  carry a MAC under a key derived from the vault; a row that fails the check confers nothing.
- **Authentication rows are signed too** (INV-22). API tokens, console sessions and the console password row carry an
  `auth_mac` under `K_auth`, 32 random bytes in `<data>/auth-mac.key` (mode 0600, readable while the vault is sealed).
  The `local_cli` token is accepted only when it matches the current `<data>/local-api.token` file, never on the
  strength of a database row alone. A row whose MAC fails authenticates nothing, so editing the database cannot make
  someone the owner.
- **Audit is tamper-evident** (INV-14), see section 9.

### 6.4 Residual risks, honestly

These risks remain in v1 ([spec 14 §8](../specs/14-THREAT-MODEL.md)). Three of them contain risks the owner
accepted explicitly (the window in R-01, R-17 for `agy`, and R-20).

| id | risk in plain words | what limits it |
|---|---|---|
| R-01 | The vendor CLI runs as your user on the host. The lockdown is application-level (flags, gate, stream checks), not a kernel sandbox; a lockdown regression or a CLI exploit could reach your files. Claude reports its tools only after it got the prompt, so a built-in tool that an update brought back could act until the kill that follows a failed check has ended the process, or for at most 30 seconds (25 seconds to the limit and 5 for the kill) while the daemon runs when the check never comes; after a daemon crash, until the next start stops the process (owner decision of 2026-12-01). | init gate, empty per-turn directory, dedicated profile, self-test on a version change that daromadar noticed before the turn, a canary-file probe |
| R-02 | `codex exec` reports no tool inventory, and some of its tools cannot be removed by flag; its read-only sandbox can still read the disk. | full override list, read-only sandbox, a fail-closed allowlist on its event stream, probes |
| R-03 | `agy` may load your global Antigravity MCP and hook configuration. | hook denies other servers; `daromadar doctor` (planned, available from milestone M7) warns; probes |
| R-04, R-05 | Scripts on a website where a password was filled can read it, and a logged-in session can act anywhere on that site. | exact-origin pins, frame and form checks, one-operation check-and-fill, per-site browser profiles |
| R-06 | The scrubber cannot catch everything: very short secrets outside a fill window, unusual encodings, images. | typed sinks keep plaintext out of model paths by construction; the scrubber is a second layer |
| R-07, R-08 | A database writer can change the parts the MACs do not cover, and can rewrite events after the newest checkpoint. | checkpoints outside the database, the ClickHouse copy and an optional mirror directory; `audit verify` (planned, available from milestone M2) reports the unanchored tail |
| R-10 | Prompt injection can still steer the model inside actions you allow, or try to talk you into approving. | cards built from the stored intent, untrusted labels, the `strict` preset, advisory tribunal |
| R-12 | Data can still leave through allowed channels, such as requests to a host you trusted. | trusted hosts are exact origins; tainted runs step up for new hosts |
| R-14 | Prompts leave your machine: every prompt goes to the provider that runs the turn. | per-provider on/off switch; a local OpenAI-compatible model (for example Ollama) is possible; prompts carry handles, never secrets |
| R-15, R-19 | Vendor session files, browser profiles and artifacts are stored unencrypted by daromadar. | disk encryption is a deployment assumption; `daromadar doctor` (planned, M7) checks it |
| R-17 | **Vendor terms.** Accounts can be restricted or suspended, and allowances can change without notice. For `agy` this is the owner's accepted risk (decision **D4**). | section 8; API-key mode and an off switch per provider |
| R-18 | On Colima, rootless Podman and bring-your-own runtimes the relay container itself has an internet route. | the relay is std-only, fixed-destination and parses nothing; sandboxes behind it have no route |
| R-20 | **Any process running as your user that can read `local-api.token` can approve pending actions, including permanent grants**, because CLI approvals need no password. This is the owner's accepted risk (decision **D8**). | the file is mode 0600 in a 0700 directory and the daemon refuses to start otherwise; vendor CLIs run without native file tools; containers cannot reach loopback; `--always` shows the exact grant and asks for confirmation; every decision is audited |

---

## 7. Data: what is stored where

### 7.1 PostgreSQL

PostgreSQL (version 16 or later) is the system of record. One database holds five schemas; each engine adapter
migrates only its own schema, and no foreign key crosses a schema boundary
([spec 13](../specs/13-CONTROL-PLANE-SCHEMA.md)).

| schema | contents | spec |
|---|---|---|
| `zaamin` | workflow runs, journal steps, promises, timers, locks, cron schedules, workers; terminal runs are deleted after a retention period (default 30 days) | [01](../specs/01-ZAAMIN-DURABLE-ENGINE.md) |
| `nuqta` | vector collections, points, snapshots | [02](../specs/02-NUQTA-VECTOR-ENGINE.md) |
| `silsila` | namespaces, nodes, predicates, fact versions, revisions (append-only) | [03](../specs/03-SILSILA-BITEMPORAL-GRAPH.md) |
| `tijori` | the vault record, key slots, secret heads, encrypted secret versions, checkpoint copies | [04](../specs/04-TIJORI-VAULT.md) |
| `daromadar` | 29 tables: workspaces and actors, console credentials and sessions, API tokens, policy versions, provider profiles and status, skills, runs, turn attempts, transcript messages, the call ledger, approvals, grants, budget reservations, schedules, artifacts, notifications, the audit chain and payloads, the telemetry outbox, memory notes and index state, sandbox volume trust | [13 §5](../specs/13-CONTROL-PLANE-SCHEMA.md) |

As an alternative backend, nuqta, silsila and tijori can store their data in redb files under the data directory
instead of PostgreSQL.

### 7.2 Files on your machine

Directories follow the platform conventions ([spec 00 §11.6](../specs/00-WORKSPACE-AND-CRATE-DAG.md)). On macOS
config and data share `~/Library/Application Support/daromadar/`; on Linux they follow the XDG defaults
(`~/.config/daromadar`, `~/.local/share/daromadar`). Directories are created with mode 0700.

| location | contents |
|---|---|
| config directory | `daromadar.toml`, `policy.toml`, `routing.toml`, `skills/<name>/SKILL.md`, database and service passwords under `secrets/` and `infra/secrets/` |
| `<data>/providers/<name>/` | the dedicated vendor CLI profiles; the vendor's own login stores its credentials here or in the OS keychain; daromadar never opens them |
| `<data>/run/` | per-turn scratch directories; after a turn only the scrubbed `stream.jsonl` and `stderr.log` are kept, and the whole directory is removed a while after the run ends (default 7 days) |
| `<data>/artifacts/` | large tool results and files kept outside the transcript |
| `<data>/models/` | downloaded embedding models, pinned by SHA-256 |
| `<data>/checkpoints/` | vault checkpoints; audit checkpoints (signed, or unsigned while the vault is sealed and signed after unseal); and `audit/keys.jsonl`, the pinned public signing keys; the signing key itself is derived from the unsealed vault and never stored ([spec 08 §7.2](../specs/08-AUDIT-AND-TELEMETRY.md)) |
| `<data>/local-api.token` | the CLI's bearer token, mode 0600; the daemon authenticates the CLI against this file, not against the database |
| `<data>/auth-mac.key` | `K_auth`, the key that signs authentication rows (INV-22), mode 0600, created by `init`; kept outside `<data>/checkpoints/` |
| container volumes | per-run workspace volumes, persistent project volumes, browser profile volumes (cookies and logged-in sessions) |
| log directory | the daemon's JSON log files |

### 7.3 ClickHouse

ClickHouse holds derived data only: typed analytics tables (`llm_turns`, `tool_calls`, `approvals`, `egress_events`,
`audit_checkpoints`) in the database `daromadar_analytics`, plus the OpenTelemetry trace and log tables. It is fed from
the PostgreSQL outbox. `llm_turns`, `tool_calls`, `approvals` and `audit_checkpoints` can be rebuilt with
`daromadar stats rebuild` (planned, available from milestone M4); `egress_events` and traces cannot
([spec 08 §15.3](../specs/08-AUDIT-AND-TELEMETRY.md)). ClickHouse is not part of `daromadar backup`
([spec 10 §10.1](../specs/10-OPS-AND-DEPLOYMENT.md)).

### 7.4 What leaves your machine

daromadar runs locally, but an AI agent cannot work without sending prompts to a model. This is the complete picture:

| what | goes to | when |
|---|---|---|
| prompts: your task, owner-confirmed memory, conversation history, scrubbed tool results | the provider chosen for the turn (through its official CLI, or to the API endpoint you configured) | every turn |
| summaries of older turns | the provider in the `summarizer` role | when a conversation is compacted |
| a pending action's description | several providers | only when the tribunal is enabled for that kind of action, or you request a review |
| web requests | the websites the agent visits, through the egress proxy or the daemon's HTTP client | when policy (and, if needed, you) allow it |
| embedding model downloads | a fixed set of download origins | when models are downloaded, for example during setup |
| the vendor CLI's own traffic | the vendor | login and turns |

What does not leave: vault plaintext never goes into a prompt; telemetry goes only to the collector and ClickHouse on
loopback (the specs define no remote telemetry endpoint, and OTLP to a remote collector is out of scope for v1). Backups
are written where you choose and are encrypted to an `age` recipient unless you explicitly ask for an unencrypted one.

---

## 8. Providers and subscriptions

A **provider** is a source of model turns. v1 has three subscription CLIs and two kinds of API provider
([spec 05](../specs/05-PROVIDERS-AND-ROUTING.md)).

### 8.1 How the official CLIs are driven

Each turn starts one new process of the unmodified vendor binary in its documented headless print mode. The process
gets a dedicated profile directory under `<data>/providers/<name>/` (logged in once through the vendor's own flow), an
explicit scrubbed environment, an empty per-turn working directory, and a per-turn configuration that points it at
daromadar's MCP server with a per-turn bearer token. The CLI is the MCP client; daromadar is the only MCP server it
may use.

| provider | turn command | how native tools are switched off | how that is verified |
|---|---|---|---|
| `claude` | `claude -p` with stream-json input and output | `--tools ""`, `--strict-mcp-config`, `--allowedTools "mcp__daromadar__*"`, restricted mode, slash commands off, own settings and system prompt files | init gate on `system/init`: tools only daromadar's (plus `EndConversation`), the MCP server is exactly daromadar and connected, no extra skills, plugins or agents, the expected auth source |
| `codex` | `codex exec --json` | read-only sandbox, user config and rules ignored, strict config, a long list of `-c` overrides that disable shell, web search, plugins, agents, memories and other features | Codex reports no tool inventory, so the recipe is confirmed by probes and every event in the stream is checked against an allowlist that fails closed |
| `agy` | `agy -p` with stream-json input and output | settings file, slash commands off, `--sandbox` for terminal commands, a hook that denies every non-daromadar tool | checks on the reported tool list, and every step in the stream must have an allowlisted type |
| `api:anthropic`, `api:<name>` | an in-process loop in the daemon (Anthropic Messages, or OpenAI-compatible Chat Completions such as OpenAI or Ollama) | no vendor process; only daromadar's tools are offered | not needed |

If a check finds something that must not be there (an extra tool, server or plugin, a wrong value), the process group is
stopped, the provider is marked uncertified, an audit event and a notification are written, and the router moves on. If
the CLI's report is only missing or says that daromadar's server did not connect or that nobody is logged in, the turn
is stopped in the same way (a logged-out turn runs to its own error) and nothing of it is accepted, but the provider
keeps its certification. After any change of a CLI's version, the provider is not used again until a
self-test passes. The guarantee daromadar makes is that every daromadar-dispatched effect is mediated; the CLI
lockdown is verified application-level defence for one certified binary version, not an OS sandbox (residual risk
R-01).

### 8.2 Routing, quotas and failover

`routing.toml` defines roles (for example `general` (the default), `planning`, `unattended`, plus `summarizer` for
compaction; [spec 05 §11](../specs/05-PROVIDERS-AND-ROUTING.md), [spec 12 §11.6](../specs/12-AGENT-RUNTIME.md)) and an
ordered chain of providers per role. The router skips providers that are disabled, out of quota or not certified, and fails over on quota exhaustion
or provider errors. Failover always replays daromadar's own transcript to the next provider; vendor session ids,
vendor reasoning text and vendor-side summaries never cross. Unattended runs (schedules and follow-ups) use only
providers with `allow_unattended = true`, and the shipped templates set it to `false` for all three subscription CLIs,
so unattended subscription use is an explicit edit you make.
Until milestone M6 (`m6-router`) the file holds only `claude`: a re-route after an error finds no other provider and
the run fails, waits for the quota reset, or waits for a login ([spec 05 §11, §12.3](../specs/05-PROVIDERS-AND-ROUTING.md)).

On a quota error the router moves to the next eligible provider. If every provider is exhausted, the run waits in
`waiting_quota` until the earliest reported reset (or a cooldown when no reset time is known) and then continues.
daromadar does not use vendor retry watchdogs ([spec 05 §5.2, §10.3, §12.3](../specs/05-PROVIDERS-AND-ROUTING.md)).

### 8.3 Vendor terms

daromadar is designed to stay within what each vendor documents, but it cannot make that promise for you. The exact
vendor text, the mitigations and the owner's decisions are in the vendor-terms risk register
([spec 14 §9](../specs/14-THREAT-MODEL.md)) and in [spec 05 §15](../specs/05-PROVIDERS-AND-ROUTING.md). In short:

- **Anthropic (`claude`).** Anthropic documents that `claude -p` signed in with a plan draws from the subscription,
  and states that advertised limits assume "ordinary, individual usage"; an always-on personal daemon is not named
  either way. Anthropic also says `--bare` (which never reads OAuth credentials) will become the default for `-p` in
  a future release.
- **OpenAI (`codex`).** OpenAI recommends API keys for automation and says one `auth.json` copy should have one
  consumer. daromadar uses `codex exec` only, a dedicated `CODEX_HOME` with its own login, and at most one `codex`
  process per profile; `codex app-server` is used only as an optional, off-by-default quota probe.
- **Google (`agy`), owner decision D4.** Google's Terms and FAQ state that using third-party software to access the
  service is a breach and that wrapping `agy` inside third-party applications is not supported under consumer plans,
  with suspension or termination as possible consequences. The owner chose to use the `agy` subscription anyway,
  through the unmodified binary in documented headless print mode, as an accepted risk. This is the owner's decision,
  not Google's policy, and the docs label it that way.

Mitigations common to all three: unmodified binaries, login only through the vendor's flow, one owner and no
account rotation, no identity-altering flags, an API-key mode and an off switch per provider. Before a vendor login
starts, `daromadar providers login <id>` (planned, available from milestone M6) prints the relevant vendor quotes
verbatim and requires a typed acceptance, which is recorded; without it the provider is not routable.

---

## 9. Observability: audit chain and telemetry

daromadar keeps two separate records. They answer different questions and have different guarantees
([spec 08 §2](../specs/08-AUDIT-AND-TELEMETRY.md)).

| | audit chain | telemetry |
|---|---|---|
| question it answers | what happened, and has the record been altered? | how is the system behaving: usage, cost, latency, friction? |
| where | PostgreSQL (`audit_events`, `audit_payloads`), checkpoints in `<data>/checkpoints/`, an optional mirror directory, a copy of checkpoints in ClickHouse | OpenTelemetry spans and logs to the local collector; typed analytics rows to ClickHouse through the PostgreSQL outbox |
| written | in the same transaction as the state change it records; if the audit append fails, the change does not commit | after the fact; spans may be dropped |
| integrity | a per-workspace SHA-256 hash chain with Ed25519-signed checkpoints; tamper-evident against an attacker who cannot also rewrite the external checkpoint | none; diagnostic and statistical only, never used for accounting or audit |
| content | handles, digests, sizes, codes and scrubbed, truncated arguments; never secret values, prompt text or model output | fixed attribute names, no argument values; prompt and completion content is not put in spans by default |
| if lost | detectable by `daromadar audit verify` | rebuilt from PostgreSQL, or simply missing; runs are unaffected |

Each LLM turn records normalised usage: input tokens (including cache reads and writes), cached input tokens, output
tokens (including reasoning), reasoning tokens where the vendor reports them, latency, a compaction flag and a
list-price cost estimate. A field the vendor does not report is stored as unavailable rather than guessed.

`daromadar audit verify` (planned, available from milestone M2) runs in the CLI process against PostgreSQL and the
checkpoint files, so it works while the daemon is down. While the daemon runs, events it appends during the check
are not reported as tamper. It exits 0 when it finds no tamper (warnings allowed), 9 when
it finds tamper evidence and 12 when it could not run. Until milestone M4 (`m4-telemetry`) the daemon writes its
checkpoints unsigned, and those checkpoints are never signed later: they detect someone who changed only the
database, up to the newest checkpoint, but not someone who can also change `<data>/checkpoints/`. The report says
so, with the newest checkpoint and the entries after it that only the database protects
([spec 08 §7.5, §8.3](../specs/08-AUDIT-AND-TELEMETRY.md)). If the daemon itself notices that someone else appended to its
audit chain, the workspace enters an **audit integrity hold**: `Effect` tools are denied until you verify and
acknowledge, while read and idempotent tools keep working.

ClickStack here means the observability UI embedded in the ClickHouse server binary (version 26.2 or later) plus an
OTel collector. Every other official ClickStack image bundles MongoDB, which is SSPL-licensed and therefore excluded.
The embedded UI has no saved dashboards or alerting, so saved reports are the `daromadar stats` queries (planned,
available from milestone M4) and the console's analytics page (planned, available from milestone M7): usage,
prompt-cache efficiency, wasteful tool loops, approval friction per rule, and quota forecasts.

---

## 10. What v1 deliberately does not do

Each spec has an "Out of scope for v1" section. The main items:

- **No chat-app integrations and no remote access.** No Telegram, Slack, Discord or webhooks; nothing listens outside
  `127.0.0.1`; no TLS for remote clients. A mobile app needs its own design and review later.
- **One user, one daemon.** No multi-user workspaces, no roles beyond the owner, no multi-process or multi-host
  deployment, no high availability.
- **No Windows.** macOS and Linux only; no binary installers or packages in v1.
- **No kernel sandbox around the vendor CLIs.** The lockdown is application-level (R-01).
- **No vendor transports other than headless print modes.** No `codex app-server` or `agy acp` for turns, no Claude
  `defer` hook approvals, no multiple accounts per vendor or account rotation.
- **No automatic memory extraction.** Memory is written explicitly by you or by the model through a tool; no
  background consolidation, no entity merging.
- **No automatic retry of uncertain effects.** You annotate an "outcome unknown" call instead.
- **No parallel turns or sub-agents within a run**, and no steering of a running turn.
- **No TLS interception at the proxy.** HTTPS from the sandboxes is checked by host, not by content.
- **No browser traces, HAR files, video or file transfer through the browser.**
- **No encryption at rest beyond the vault.** Database rows, artifacts and browser profiles rely on disk encryption.
- **No protection against malware running as your own user, root, or the kernel.**
- **No performance guarantees.** Benchmark numbers in the specs are targets to be measured, not promises.

---

## 11. How this design came about

The first draft of the specifications was produced in a design chat with another AI model. It was then fact-checked
against primary sources in ten research tracks ([docs/review/research/](review/research/)), reviewed independently by
two AI reviewers ([docs/review/consult/](review/consult/)), and rewritten into the current suite of 17 specs. The
[review record](review/REVIEW-2026-11-29.md) explains what was kept, what changed and why, lists the facts in the draft
that were wrong or invented, and records the owner decisions D1 to D11. If a design choice here looks surprising, the
review record and the "Decisions taken in this spec" section at the end of each spec are the places to look.

Implementation follows the milestone plan in [spec 11](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md): a scaffold with
the quality gates (M0), zaamin (M1), a working end-to-end slice with Claude, approvals, the ledger and the audit chain
(M2), then breadth (M3 to M8). After the repository's `main` branch is published, every change goes through a reviewed
pull request, and every pull request that changes behaviour updates these docs.
