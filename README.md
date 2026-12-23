# daromadar

daromadar is a personal AI agent that you run on your own Mac or Linux computer. You give it a task in plain
language. It uses the AI subscriptions you already pay for (Claude Code, OpenAI Codex, Google Antigravity) to work
the task out. Every action it wants to take is checked against a policy first, and for actions that matter, such as
filling in a password, clicking "submit" or sending data, the default policy asks you before anything happens.

> **Status: pre-alpha. There is nothing to use yet.** The design is written down and reviewed, and the code is being
> built milestone by milestone. The workspace compiles, but the two programs it builds only print their version.
> Every other command on this page is the *planned* interface and is labelled with the milestone that is meant to
> deliver it. See [Status](#status) and [Building from source](#building-from-source).

What makes it different:

| feature | what it means |
|---|---|
| **Runs locally** | The agent, its memory, its secret vault and its records live on your computer. You use it from a terminal or a web page served only on your own machine (`127.0.0.1`). There is no cloud service run by this project. |
| **Uses your subscriptions through the vendors' own tools** | It runs the official, unmodified command-line tools `claude`, `codex` and `agy`, logged in through each vendor's own sign-in flow. It does not extract or copy the logins those tools store. API keys (Anthropic, or any OpenAI-compatible service such as a local Ollama) are also supported. |
| **Asks before acting** | Every action the AI wants to take goes through a policy that answers *allow*, *ask* or *deny*. On *ask*, you see exactly what will happen and decide. |
| **Keeps secrets from the AI** | Passwords, API keys and one-time-code seeds sit in an encrypted vault. The AI only ever sees a name for a secret, like `vault://portal/login`, never the value. |
| **Records every tool call, decision and approval** | These are written to a hash-chained, tamper-evident audit log you can verify yourself. |

## Contents

- [Is daromadar for you?](#is-daromadar-for-you)
- [Status](#status)
- [Building from source](#building-from-source)
- [What you will be able to do](#what-you-will-be-able-to-do)
- [How it works](#how-it-works)
- [Safety model in plain words](#safety-model-in-plain-words)
- [Supported platforms and requirements (planned)](#supported-platforms-and-requirements-planned)
- [The four engines](#the-four-engines)
- [Planned quick start](#planned-quick-start)
- [Documentation map](#documentation-map)
- [Contributing](#contributing)
- [Licence](#licence)
- [Name](#name)
- [Acknowledgements](#acknowledgements)

## Is daromadar for you?

daromadar v1 serves one person on one computer. It is built from source and set up from a terminal.

daromadar v1 is for you if:

- you use macOS or Linux;
- you are comfortable in a terminal: building a Rust program, running PostgreSQL and editing TOML configuration files;
- you already pay for Claude, ChatGPT/Codex or Antigravity, or have an API key or a local Ollama;
- you want every risky action to ask you first.

It is not for you yet if:

- you want an app you download and click;
- you use Windows;
- you want to use it from your phone or from a chat app such as Slack (a mobile app is planned later).

Nothing useful can be installed today. To follow progress, watch the repository on GitHub.

## Status

daromadar is **pre-alpha**. Today the repository holds:

- a complete specification suite of 17 documents in [`specs/`](specs/) (00 to 16), which says what every part does and
  how each part is tested;
- the review record of how that suite was checked and rewritten, in [`docs/review/`](docs/review/);
- the working plans, the owner's decisions and the handoff notes for the build, in [`docs/plan/`](docs/plan/README.md);
- the user, developer and contributor documentation in [`docs/`](docs/) and the root (this README,
  [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md), [CLAUDE.md](CLAUDE.md));
- the licence files;
- from milestone M0: the Cargo workspace with all 32 crates plus the `xtask` tool. `daromadar-types` (the shared
  vocabulary: ids, clock, taint, canonical encoding, paths) is implemented and tested. The repository tooling
  `cargo xtask` and the GitHub workflows run the automatic checks (formatting, lints, licences, dependency rules,
  tests, coverage) and the releases;
- from milestone M1: the first engine, **zaamin** (durable execution), in memory
  ([`zaamin-core`](crates/zaamin-core/README.md)) and on PostgreSQL ([`zaamin-pg`](crates/zaamin-pg/README.md)). It is
  a Rust library that you can use in your own project; the [zaamin chapter](docs/developer-guide/zaamin.md) of the
  developer guide explains it. The other crates are empty shells that their milestones fill in.

There is no working agent yet: the `daromadar` and `tijori` programs only answer `--version`, and no performance
figure exists. Releases start with milestone M0: from then on every change merged into `main` is built and
published automatically as the next version, beginning at v0.0.1. Until M2 those releases contain the same two
version-only programs.

How the specifications came about: the first draft was written in a design chat with another AI model. That draft was
fact-checked against primary sources (vendor documentation, licences, upstream code; see
[`docs/review/research/`](docs/review/research/)), reviewed by two independent AI reviewers
([`docs/review/consult/`](docs/review/consult/)), and then rewritten. The record of what changed and why, including
the owner's decisions D1 to D11, is [`docs/review/REVIEW-2026-11-29.md`](docs/review/REVIEW-2026-11-29.md).

### What comes next

The build order is fixed in [spec 11](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md). A small working path through the
whole system (M2) comes before breadth.

In short: M2 is the first version you could try from a terminal, with Claude only; the web console arrives in M7.
Technical terms in the table (crate, taint, tribunal, redb, Valkey and others) are explained in the
[glossary](docs/glossary.md).

| milestone | in plain words |
|---|---|
| M0 | Set up the project skeleton: every crate as an empty shell, and the automatic checks (formatting, lints, licences, dependency rules, test tiers, coverage). |
| P | Live probes: confirm, against the real vendor tools, the facts the specs mark as "Probe", and record their output as test fixtures. Uses a small amount of subscription quota. |
| M1 | Build zaamin, the durable-execution engine, first in memory and then on PostgreSQL. |
| M2 | The first end-to-end slice: ask a task through Claude, a tool call waits for your approval, the approval survives a restart of the daemon (the background program `daromadar serve` that does the work), and the action runs exactly once. If the daemon crashes between doing an action and recording it, the action is shown as "outcome unknown" and is not repeated. |
| M3 | Build the cores of tijori, silsila and nuqta in parallel, then their PostgreSQL and redb storage adapters and the standalone `tijori` command-line tool. |
| M4 | Long-term memory, the full policy (presets, taint, budgets), the vault inside the daemon, signed audit checkpoints, telemetry and analytics, schedules, questions to you, skills and follow-up runs. |
| M5 | The egress proxy, the container sandbox and the browser. |
| M6 | Codex and Antigravity providers, routing between providers, quotas and failover, the review tribunal, and the API-key providers. |
| M7 | The web console, and the operations commands (`doctor`, infrastructure setup, background service, backup and restore, uninstall). |
| M8 | Optional Qdrant and Valkey adapters, vector quantization, the full security test suite, and documentation. |

M0 and M1 are done. Step P is done except four probes that run before M2 closes. M2 is in progress on the branch
`m2-slice`: 17 of its 46 packages had been built by 2026-12-23. The working plan, the record of what has landed and the
notes for picking the work up are in [`docs/plan/`](docs/plan/README.md); start with
[`docs/plan/HANDOFF.md`](docs/plan/HANDOFF.md).

## Building from source

You can build the workspace today, for example to follow development or to start contributing. Expect nothing more
than this:

```bash
git clone https://github.com/gro-jp/daromadar && cd daromadar
rustup toolchain install                 # the toolchain pinned in rust-toolchain.toml
cargo build --workspace --locked
./target/debug/daromadar --version       # prints: daromadar 0.0.0
./target/debug/tijori --version          # prints: tijori 0.0.0
```

What you need: `git` and Rust installed with rustup (<https://rustup.rs>). Inside the repository,
`rustup toolchain install` installs the toolchain that `rust-toolchain.toml` pins (Rust 1.100.1 with `rustfmt`,
`clippy` and `llvm-tools-preview`). `cargo build` then downloads the dependency versions recorded in the committed
`Cargo.lock`; `--locked` makes it stop with an error instead of changing that file.

What you get: the two programs answer `--version` and nothing else. Any other command prints "not implemented yet"
and exits with status 2. A local build always reports version `0.0.0`; only the release workflow stamps a real
version (v0.0.1 and later) into the programs it builds. The background program (`daromadar serve`), the vault and
every command in the [planned quick start](#planned-quick-start) arrive with the milestones named there.

To run the same checks as a contributor (formatting, lints, licences, dependency rules, tests, coverage), see
[Building and testing](CONTRIBUTING.md#building-and-testing) in CONTRIBUTING.md.

## What you will be able to do

These are examples of the kind of task daromadar is designed for. None of them works yet. The approval behaviour
described is that of the default policy preset, `balanced` ([spec 07](specs/07-POLICY-APPROVALS-AND-BUDGETS.md) §7).

**"Check my supplier portal for the latest invoice and summarise it for me."**
The agent opens the portal in a browser that runs in an isolated container. Reading pages is allowed. After it has
read a web page, it asks before opening any other site you did not name. To log in, it asks the vault to fill
in your stored username and password. You get an approval card saying "Fills a stored credential into a web page",
with the exact site. If you approve, daromadar types the password into
the page itself; the AI never sees it. A one-time code from the vault can be filled the same way. Clicks and form
submissions also ask. The summary comes back as text in the run (a run is one task from start to finish).

**"Every Monday at 9:00, summarise my GitHub notifications."**
You create a schedule with `daromadar schedule add` (planned, available from milestone M4). Your GitHub token is stored in the vault and pinned
to `https://api.github.com`, so it can only ever be sent there. Each Monday a run starts on its own. Reading with the
token is allowed until the run has read outside content; after that, each further request that uses the token asks
you first. Approvals for runs you did not start yourself expire after 12 hours: if you do not answer, the action is
not taken and the run says so in its summary. Scheduled runs only use a provider you have marked as allowed to run
unattended; the shipped configuration leaves this off for all three subscription providers. To make this work you
mark one provider as allowed to run unattended, by setting `allow_unattended = true` for it in `routing.toml`, or use
an API-key provider.

**"Remember that the rent is due on the 3rd." Later: "What did I tell you about the rent in March?"**
Memory keeps facts on two time axes: when something was true, and when daromadar learned it. It can answer "what is
true now", "what was true then" and "what did you believe then". Facts that a run writes after reading web pages or
files are held in a review queue until you approve them.

**"Download this data file and run my analysis script on it."**
Commands run inside a workspace container started for the run, not on your computer directly. The container can reach
the internet only through daromadar's proxy, which checks each connection. Once the run has downloaded something,
running further commands asks you first.

### How approval works

When the policy says *ask*, daromadar shows an approval card in the web console and in the CLI. The card shows the
tool, the exact target (for example the exact web origin) and the arguments, with secrets shown only by their
handles. You answer in one of four ways:

| answer | effect |
|---|---|
| once | run exactly this action, once |
| for this run | allow matching actions for the rest of this task |
| always | create a long-lived, narrowly scoped rule (expires after 90 days by default); the card shows the exact rule first |
| deny | do not run it; your one-line feedback goes back to the AI |

The card is tied to a fingerprint of the action. If the action changed after you looked at it, your answer is
refused. While a run waits for you it uses no compute, and the wait survives restarts. Approvals for runs you started
expire after 72 hours. To approve an action the vault must be unlocked ("unsealed"), because approvals are signed with
a key kept in the vault; after a restart, run `daromadar vault unseal` first (planned, available from milestone M4).

The [user guide](docs/user-guide/README.md) describes what using daromadar will be like, chapter by chapter, with the
milestone for each.

## How it works

MCP (Model Context Protocol) is the standard way the vendors' command-line tools call outside tools. daromadar's daemon is
the only tool server the vendor tool is given. The vendor tool's own built-in tools (file access, shell) are switched
off as far as each tool allows. This is checked at the start of every turn where the tool reports its tool list
(claude, agy), and by watching its event stream throughout the turn (all three; codex reports no list)
([spec 05](specs/05-PROVIDERS-AND-ROUTING.md) §4.6, §6.5).

Words used in the diagram:

- **provider**: the AI tool that does the thinking;
- **egress proxy**: the one gate through which containers reach the internet;
- **relay**: a tiny forwarder from each container to that gate;
- **telemetry**: usage and cost statistics.

More terms are explained in the [glossary](docs/glossary.md).

```text
   you
    │  terminal: daromadar …            browser: http://127.0.0.1:3939
    ▼                                    ▼
 ┌──────────────────────── daromadar serve (on your computer) ────────────────────────┐
 │                                                                                    │
 │  runtime ──► provider: claude | codex | agy (official CLI), or an API key          │
 │    │              │                                                                │
 │    │              │ tool calls over MCP (local only)                               │
 │    │              ▼                                                                │
 │    │         tool server ──► policy: allow / ask / deny ──► approval card ──► you  │
 │    │              │                                                                │
 │    │              ▼                                                                │
 │    │         tools: browser, workspace, HTTP, memory, schedules, questions         │
 │    │                                                                               │
 │  zaamin (durable runs)   tijori (vault)   memory: silsila + nuqta + full-text      │
 │  audit chain             egress proxy     telemetry                                │
 └────────────┬──────────────────────┬────────────────────────────────────────────────┘
              │                      │
              ▼                      ▼
   PostgreSQL (all state)    containers: workspace (per run), browser
   ClickHouse (optional)       └─► relay ─► egress proxy ─► internet
```

### Life of a task

1. **You ask.** You type a task with `daromadar ask "…"` (planned, available from milestone M2) or in the console
   (planned, from M7). daromadar starts a *run*: a durable record of the task that survives crashes and restarts.
2. **A provider thinks.** daromadar starts the chosen vendor tool (for example `claude`) in a separate profile and an
   empty working folder, and passes it your task plus relevant remembered facts. The model works out what to do.
3. **It calls daromadar's tools.** To act, the model calls a daromadar tool over MCP, such as `browser_navigate` or
   `http_request`. This is the only route daromadar gives it for acting on anything.
4. **Policy decides.** Every call is checked against your policy before anything happens: *allow*, *ask* or *deny*.
   Once a run has read outside content (a web page, a downloaded file), it is marked "tainted", and riskier actions
   start to ask even if they were allowed before.
5. **You approve.** On *ask*, an approval card appears in the console and the CLI. You answer once, for this run,
   always, or deny. If you answer within about 20 seconds, the task carries on in the same step; otherwise it pauses
   safely and continues after you decide.
6. **It runs, isolated, and is recorded.** The action runs in a container or through daromadar's own checked HTTP
   client. The result is scanned for secret values before the model sees it. The call, the decision and the outcome go
   into the audit chain, and useful facts go into memory with a note of where they came from.

## Safety model in plain words

- **The AI proposes; only you authorise.** Instructions come only from you, your schedules, your installed skills and
  your approvals. Text on web pages, in files or in memory is treated as data, never as instructions.
- **Secrets stay out of the AI's view.** The vault (tijori) releases a secret only to daromadar's own code, only for a
  destination the secret is pinned to (for example one exact website), and only through a fixed route such as "fill
  this password field" or "add this header". As a second layer, output is scanned and known secret values are
  replaced with `[REDACTED:<handle>]`. That scan is a safety net, not a guarantee.
- **Containers have one way out.** The workspace and browser containers can reach the network only through
  daromadar's proxy, which checks every connection and by default blocks your computer, your local network and other
  private addresses.
- **The log is tamper-evident.** Audit events form a hash chain, and signed checkpoints are kept outside the database.
  `daromadar audit verify` (planned, available from milestone M2) shows whether history was changed, provided an
  attacker cannot also rewrite those external checkpoints.
- **Crashes do not repeat side effects.** Reads, and writes that are safe to repeat, may be done again after a crash.
  An action with side effects whose outcome is unknown after a crash is shown as "outcome unknown" and is never
  retried on its own.

What it does not protect against, stated in [spec 14](specs/14-THREAT-MODEL.md):

- Malware or other programs running as your own user account. For example, any such program that can read the local
  CLI token file can approve actions, because CLI approvals need no password (owner decision D8, an accepted risk).
- The vendor tools run on your computer as you. Their lockdown is enforced by how daromadar starts and checks them,
  not by an operating-system sandbox.
- Whatever goes into a prompt (your task, recalled memory, tool results) is sent to the vendor you chose. Use a local
  model through Ollama if that matters to you.
- Vendor terms can change. Google's published Antigravity terms say that using third-party software to access the
  service may lead to suspension; using the `agy` subscription is the owner's accepted risk (decision D4), and the
  quote is shown to you before you log in. Each provider can be switched to API-key mode or turned off.

The system model, trust boundaries, invariants and residual risks are in [spec 14](specs/14-THREAT-MODEL.md). A
shorter tour of the components is in [docs/architecture.md](docs/architecture.md).

## Supported platforms and requirements (planned)

| | requirement |
|---|---|
| Operating system | macOS 14 or later (Intel or Apple silicon), or Linux with systemd (x86_64 or aarch64). Windows is not supported. |
| daromadar itself | Built from source with Rust 1.94 or later ([spec 10](specs/10-OPS-AND-DEPLOYMENT.md) §3.1); installer packages (.pkg, .deb, Homebrew tap) are out of scope for v1. |
| Database | PostgreSQL 16 or later (required). It holds all state. |
| Containers | Required for the sandbox and browser tools: Colima on macOS; Docker Engine 25.0.5 or later, or rootless Podman 5.8 or later, on Linux. Without one, daromadar runs without those tools. |
| Model provider | At least one of: `claude`, `codex` or `agy` installed and logged in through the vendor's own flow, or an API key (Anthropic, or an OpenAI-compatible endpoint such as Ollama). |
| Optional | ClickHouse 26.2 or later plus an OpenTelemetry collector (usage analytics); Qdrant (alternative vector store); Valkey (alternative wake-up signal for waiting runs). |
| Recommended | Full-disk encryption (FileVault or LUKS): transcripts and memory are stored in PostgreSQL unencrypted. |

Details, including install routes per platform, are in [spec 10](specs/10-OPS-AND-DEPLOYMENT.md).

## The four engines

daromadar is built on four engines. Each is a separate group of Rust crates under `MIT OR Apache-2.0`, has no
dependency on the others or on daromadar, and can be used on its own. This is checked automatically by
`cargo xtask dag`. The engines are kept publishable; publishing to crates.io is outside v1 scope in the specs
([spec 00](specs/00-WORKSPACE-AND-CRATE-DAG.md), [spec 11](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)) and is the
owner's decision. Nothing is published yet.

| engine | meaning (Urdu) | what it does | crates | spec |
|---|---|---|---|---|
| **zaamin** | ضامن, "guarantor" | Durable execution on PostgreSQL: workflows that survive crashes and resume by replaying a journal; named promises (used for approvals), timers, cron schedules and keyed locks. | `zaamin-core`, `zaamin-pg`, `zaamin-valkey` | [01](specs/01-ZAAMIN-DURABLE-ENGINE.md) |
| **nuqta** | نقطہ, "point" | Vector index: nearest-neighbour search (Cosine, Dot, Euclidean) with payload filters, its own HNSW index, optional f16/int8 storage, local text embedders, storage on PostgreSQL or redb, and a Qdrant adapter. | `nuqta-core`, `nuqta-hnsw`, `nuqta-embed`, `nuqta-pg`, `nuqta-redb`, `nuqta-qdrant` | [02](specs/02-NUQTA-VECTOR-ENGINE.md) |
| **silsila** | سلسلہ, "chain, lineage" | Bi-temporal graph memory: facts with valid time and transaction time, time-travel queries, and Personalized PageRank to find related facts. | `silsila-core`, `silsila-pg`, `silsila-redb` | [03](specs/03-SILSILA-BITEMPORAL-GRAPH.md) |
| **tijori** | تجوری, "strongbox" | LLM-blind secret vault: envelope encryption (XChaCha20-Poly1305, Argon2id), secrets pinned to destinations, typed release routes, built-in TOTP codes, and an output scrubber. | `tijori-core`, `tijori-pg`, `tijori-redb`, `tijori-cli` | [04](specs/04-TIJORI-VAULT.md) |

Each engine has a `*-core` crate with the logic and no network, database or file access, and thin adapter crates for
storage. The rest of the system is the `daromadar-*` crates (runtime, policy, providers, tools, MCP server, sandbox,
egress, audit, telemetry, memory, console, CLI); all of it is one Cargo workspace of 32 crates plus the `xtask` tool.
[Spec 00](specs/00-WORKSPACE-AND-CRATE-DAG.md) has the full crate map and dependency rules.

## Planned quick start

> **Planned. None of this works yet.** The commands come from [spec 09](specs/09-CONSOLE-CLI-AND-API.md) §9 and
> [spec 10](specs/10-OPS-AND-DEPLOYMENT.md) §3 and §6. The milestone after each step is when it is planned to
> become available.

0. **Before you start** (planned). You will need, as listed in
   [Supported platforms and requirements](#supported-platforms-and-requirements-planned):

   - Rust, installed with rustup (the repository pins its toolchain in `rust-toolchain.toml`);
   - PostgreSQL 16 or later, running on `127.0.0.1`;
   - the `claude` command-line tool, installed (Codex, Antigravity and API keys arrive in M6);
   - optionally a container runtime, for the sandbox and browser tools (from M5).

1. **Get the code, build and install** (planned, available from milestone M2):

   ```bash
   git clone https://github.com/gro-jp/daromadar && cd daromadar
   cargo build --release -p daromadar-cli
   mkdir -p ~/.local/bin
   cp target/release/daromadar ~/.local/bin/
   ```

   If `~/.local/bin` is not on your `PATH`, add it in your shell's start-up file (for example
   `export PATH="$HOME/.local/bin:$PATH"` in `~/.zshrc` or `~/.bashrc`).

2. **Set up** (planned: minimal from M2, the full guided setup from M7). PostgreSQL must already be running. `init`
   creates the folders and config files, sets up the database, creates the vault and the console password, logs in to
   providers (from M7) and runs a health check. Each step can be re-run safely. The first time, give it an
   administrator connection so it can create daromadar's database roles; it uses that connection once and does not
   store it. Without one, `init` stops and tells you how to print the SQL to run yourself.

   ```bash
   daromadar init --db-admin-url "postgres://<admin-user>@127.0.0.1:5432/postgres"
   ```

3. **Log in to a provider** (planned, available from milestone M6). This runs the vendor's own sign-in inside a
   profile reserved for daromadar. You are first shown the vendor's terms and type `I accept`.

   ```bash
   daromadar providers login claude
   ```

   Before M6, the Claude profile is logged in by hand through the vendor's own flow, inside daromadar's profile
   folder (planned, M2; [spec 11](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) §3). The documented steps arrive with M2.

   ```bash
   CLAUDE_CONFIG_DIR=<data>/providers/claude claude
   # then type /login inside claude
   ```

   `<data>` is daromadar's data folder: `~/Library/Application Support/daromadar` on macOS,
   `~/.local/share/daromadar` on Linux.

4. **Start the daemon** (planned, available from milestone M2). The daemon is the background program that does the
   work. Leave this terminal open, and use a second terminal for the next steps.

   ```bash
   daromadar serve
   ```

   From M4, unlock the vault in the second terminal:

   ```bash
   daromadar vault unseal
   ```

   From M7 you can instead install the daemon as a background service that starts on its own:

   ```bash
   daromadar service install
   daromadar service start
   ```

5. **Ask** (planned: the `ask` command from M2; at M2 it can only use a test tool. Memory, HTTP and schedule tools
   arrive in M4, the browser and workspace in M5.)

   ```bash
   daromadar ask "Explain what a cron expression is"
   ```

6. **Approve** (planned: `approve --once` and `--deny` from M2, `--run` and `--always` from M4, the console from M7).
   When a run needs you, it waits. Open `http://127.0.0.1:3939/approvals`, or use the CLI:

   ```bash
   daromadar approve <approval-id> --once      # or --run, --always, --deny "reason"
   ```

   Two more ways to see approval cards are planned, but spec 11 has not yet assigned them a milestone:
   `daromadar ask "…" --watch` prints each card as it appears and the exact `daromadar approve` command, and on a
   terminal asks `[o]nce [r]un [a]lways [d]eny [s]kip` ([spec 09](specs/09-CONSOLE-CLI-AND-API.md) §9.4);
   `daromadar approvals list` lists the pending approvals.

7. **Check** (planned: `runs` and `audit verify` from M2, `doctor` from M7).

   ```bash
   daromadar runs show <run-id>
   daromadar audit verify
   daromadar doctor
   ```

## Documentation map

| document | for |
|---|---|
| [docs/README.md](docs/README.md) | index of all documentation |
| [docs/user-guide/README.md](docs/user-guide/README.md) | what using daromadar will be like, chapter by chapter, with the milestone for each |
| [docs/developer-guide/README.md](docs/developer-guide/README.md) | the code base, planned engine APIs, adding tools and providers |
| [docs/architecture.md](docs/architecture.md) | a tour of the components and how they fit together |
| [docs/glossary.md](docs/glossary.md) | the terms used here and in the specs |
| [specs/](specs/) | the full specification suite, 00 to 16 (00 workspace and crate map, 11 build plan, 14 threat model) |
| [CONTRIBUTING.md](CONTRIBUTING.md) | how to set up a development environment and propose a change |
| [SECURITY.md](SECURITY.md) | how to report a vulnerability |
| [docs/review/](docs/review/) | how the specifications were checked: research, independent reviews, owner decisions |

## Contributing

Contributions are welcome. Every change goes through a pull request that is reviewed before it is merged, and
branches are deleted after merging. Each change must pass `cargo fmt --check`, `cargo clippy` with warnings as errors,
`cargo deny check`, `cargo xtask dag`, the fast test tier (`cargo nextest`) and a line-coverage gate of at least 95 %
on the crates that run without external services. A pull request that changes behaviour also updates the docs.

Development uses Rust stable pinned by `rust-toolchain.toml`, edition 2024, with a minimum supported Rust version of
1.94. Integration tests need PostgreSQL 16 or later; sandbox tests need a container runtime. Details are in
[CONTRIBUTING.md](CONTRIBUTING.md) and [spec 11](specs/11-BUILD-PLAN-AND-QUALITY-GATES.md). The
[developer guide](docs/developer-guide/README.md) explains the code base, the planned engine APIs and how to add
tools and providers.

To report a security problem, please do not open a public issue. Use GitHub's private vulnerability reporting on this
repository (Security tab, then "Report a vulnerability"). See [SECURITY.md](SECURITY.md).

## Licence

daromadar and all four engines are dual-licensed under [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE), copyright
"The daromadar contributors". This means you may use, change and share the code under the terms of either licence,
whichever suits you.

Every Rust dependency must also carry a permissive licence; this is checked by `cargo deny`. The one exception, for
vendored web files only, is htmx and its SSE extension under 0BSD (owner decision D9), which will be listed in a
`THIRD-PARTY` notice.

## Name

*daromadar* comes from the Urdu *dār-o-madār* (دارومدار), "dependence, reliance": the thing something rests on. The
hope is modest: a tool you can rely on to help run the small affairs of your day, while every decision that matters
stays with you.

## Acknowledgements

daromadar builds on the work of many open-source projects, among them the Rust language and toolchain, Tokio, sqlx,
Axum, Maud, htmx, Cedar, the RustCrypto crates, candle, rmcp, bollard, Playwright MCP, PostgreSQL, ClickHouse,
OpenTelemetry, Colima and Lima. It drives the command-line tools Claude Code (Anthropic), Codex (OpenAI) and
Antigravity CLI (Google). Naming these projects and vendors does not imply that any of them endorses or is affiliated
with daromadar.
