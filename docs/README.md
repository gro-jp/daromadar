# daromadar documentation

This page is the map of the documentation. It tells you where to start for what you want to do, and lists every
document in the repository with one line on what it covers.

> **Status: pre-alpha.** The specification suite is complete and reviewed. Milestones M0 (workspace scaffold) and M1
> (the `zaamin` engine, a Rust library: [zaamin chapter](developer-guide/zaamin.md)) are done; M2, the first end-to-end
> slice, is next. The agent itself is not installable or runnable yet. Every `daromadar` command shown in these
> documents is the planned interface and is labelled with the milestone in which it becomes available.

## Start here

| I want to … | Read, in this order |
|---|---|
| … use daromadar on my own computer | [README](../README.md) (what it is) → [User guide](user-guide/README.md) (the planned experience, chapter by chapter) → [Glossary](glossary.md) when a word is new |
| … contribute code, tests or docs | [CONTRIBUTING.md](../CONTRIBUTING.md) (process and gates) → [Developer guide](developer-guide/README.md) → [Architecture](architecture.md) → the spec for the crate you touch ([spec map](#specifications)) → [spec 11](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) (milestones, test tiers, coverage) |
| … use one engine in my own project | [Developer guide: using the engines standalone](developer-guide/README.md#6-using-the-engines-standalone) → the engine's spec: [zaamin](../specs/01-ZAAMIN-DURABLE-ENGINE.md), [nuqta](../specs/02-NUQTA-VECTOR-ENGINE.md), [silsila](../specs/03-SILSILA-BITEMPORAL-GRAPH.md), [tijori](../specs/04-TIJORI-VAULT.md) |
| … understand the security model | [Architecture](architecture.md) → [spec 14, threat model](../specs/14-THREAT-MODEL.md) (assets, adversaries, invariants, residual risks, vendor-terms register) → [spec 04, vault](../specs/04-TIJORI-VAULT.md) → [spec 07, policy and approvals](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md) → [spec 06, sandbox and egress](../specs/06-SANDBOX-BROWSER-AND-EGRESS.md) → [SECURITY.md](../SECURITY.md) (how to report a vulnerability) |
| … know why the design is like this | [Review record](review/REVIEW-2026-11-29.md) → [research tracks](review/research/README.md) → [independent AI reviews](#review-record-research-and-independent-reviews) → the "Decisions taken in this spec" and "Changes from the Gemini draft" sections at the end of each spec |

## What each document is for

| document | audience | what it holds |
|---|---|---|
| [README](../README.md) | everyone | what daromadar is, status, licence, where to go next |
| [Architecture](architecture.md) | users who want the big picture, contributors | the components, how a task flows through them, and where each one is specified |
| [Glossary](glossary.md) | everyone | short definitions of the terms used across the docs and specs (run, turn, approval, grant, taint, handle, pin, …) |
| [User guide](user-guide/README.md) | people who will run daromadar | the table of contents of the user guide: what each chapter will cover and the milestone in which it becomes available |
| [Developer guide](developer-guide/README.md) | contributors, people embedding an engine | the table of contents of the developer guide, with planned API examples for the four engines |
| [Specifications](#specifications) | contributors, reviewers | the normative design: 17 specs, `00` to `16` |
| [Review record and research](#review-record-research-and-independent-reviews) | anyone asking "why" | how the specs were checked and rewritten, the owner decisions D1–D11, the evidence behind each fact |
| [CONTRIBUTING.md](../CONTRIBUTING.md) | contributors | pull-request process, local gates, development environment |
| [SECURITY.md](../SECURITY.md) | security researchers, users | how to report a vulnerability privately (GitHub private vulnerability reporting) |
| [LICENSE-MIT](../LICENSE-MIT), [LICENSE-APACHE](../LICENSE-APACHE) | everyone | the licence: MIT OR Apache-2.0, at your option |

## How the documentation grows

- The specs are the source of truth. The guides explain them in plain language and never contradict them. If a
  guide and a spec disagree, the spec wins and the guide is a bug.
- User-guide and developer-guide chapters are written when the milestone that ships the feature closes. Until then,
  each guide's table of contents says what the chapter will cover and when.
- Every pull request that changes behaviour updates the affected docs in the same pull request (see
  [CONTRIBUTING.md](../CONTRIBUTING.md)).
- Milestone M8 adds the operator runbook, a README per engine crate and a CHANGELOG
  ([spec 11 §3.10](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)).

## Specifications

The specs live in [`specs/`](../specs/). Each one ends with the same closing sections: Tests, Out of scope for v1,
Decisions taken in this spec, Changes from the Gemini draft, and Open questions.

| spec | title | one line |
|---|---|---|
| [00](../specs/00-WORKSPACE-AND-CRATE-DAG.md) | Workspace and crate DAG | repository tree, the crate map with allowed dependencies, DAG rules checked by `cargo xtask dag`, lints, `deny.toml`, toolchain, shared conventions, verified dependency versions |
| [01](../specs/01-ZAAMIN-DURABLE-ENGINE.md) | zaamin durable engine | durable execution on PostgreSQL: journal and replay, steps, named promises, timers, keyed locks, cron, worker, contract tests |
| [02](../specs/02-NUQTA-VECTOR-ENGINE.md) | nuqta vector engine | vector index: `VectorStore` trait, filters, distance kernels, own HNSW, quantization, local embedders, PostgreSQL / redb / Qdrant adapters |
| [03](../specs/03-SILSILA-BITEMPORAL-GRAPH.md) | silsila bi-temporal graph | facts on two time axes (valid time and transaction time), append-only versions, time-travel queries, Personalized PageRank |
| [04](../specs/04-TIJORI-VAULT.md) | tijori vault | LLM-blind secret vault: key slots, envelope encryption, origin pins, typed sinks, TOTP, output scrubber, standalone `tijori` CLI |
| [05](../specs/05-PROVIDERS-AND-ROUTING.md) | Providers and routing | how `claude`, `codex` and `agy` are run as locked-down subprocesses, API providers, routing, quotas, failover, vendor terms |
| [06](../specs/06-SANDBOX-BROWSER-AND-EGRESS.md) | Sandbox, browser and egress | per-run containers, the browser container, the relay, and the egress proxy that is the only way out to the network |
| [07](../specs/07-POLICY-APPROVALS-AND-BUDGETS.md) | Policy, approvals and budgets | Cedar policy, `policy.toml` presets, the four approval answers, grants, taint step-up, token budgets |
| [08](../specs/08-AUDIT-AND-TELEMETRY.md) | Audit and telemetry | hash-chained audit log with signed checkpoints, OpenTelemetry, ClickHouse tables, usage and friction reports |
| [09](../specs/09-CONSOLE-CLI-AND-API.md) | Console, CLI and API | the web console on `127.0.0.1`, the `daromadar` command reference with exit codes, the `/api/v1` JSON + SSE API |
| [10](../specs/10-OPS-AND-DEPLOYMENT.md) | Operations and deployment | supported platforms, install routes, infrastructure compose file, `daromadar init`, `daromadar doctor`, service units, backup, upgrade, uninstall |
| [11](../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) | Build plan and quality gates | milestones M0–M8 and live-probe step P, test tiers, coverage gates, CI, fixtures, red-team suite |
| [12](../specs/12-AGENT-RUNTIME.md) | Agent runtime | the run and turn workflows, the call ledger, approvals, crash recovery, context assembly, skills, schedules, tribunal |
| [13](../specs/13-CONTROL-PLANE-SCHEMA.md) | Control-plane schema | every `daromadar.*` PostgreSQL table, migrations, grants, the `ControlStore` trait |
| [14](../specs/14-THREAT-MODEL.md) | Threat model | assets, adversaries, trust boundaries, security invariants, residual risks, vendor-terms risk register, security test catalogue |
| [15](../specs/15-MEMORY.md) | Memory | remember, recall, forget and timeline over graph, vector and full-text indexes; provenance, quarantine and the review queue |
| [16](../specs/16-MCP-SERVER-AND-TOOLS.md) | MCP server and tools | the loopback MCP server, per-turn tokens, protocol versions, and the schema and annotations of every tool |

## Review record, research and independent reviews

The first draft of the specs was produced in a design chat with another AI model, Google's Gemini; the specs and the
review record call it "the Gemini draft". That draft was fact-checked against primary sources, reviewed by two
independent AI reviewers, and rewritten into the current suite. The review files call these two reviewers
"consultants" and their reviews "consult" files. The review record explains what was kept, what changed and why, so
a contributor can follow the reasoning without the chat.

| document | what it holds |
|---|---|
| [review/REVIEW-2026-11-29.md](review/REVIEW-2026-11-29.md) | the review record: method, the owner decisions D1–D11, a verdict for every significant claim of the draft, the facts that were wrong, where the reviewers agreed and disagreed |
| [review/research/README.md](review/research/README.md) | index of the ten fact-check research tracks (names, `claude`, `agy`, `codex`, Rust dependencies, vector search, ClickStack, sandbox, prior art, MCP), each re-checked by an independent skeptic pass |
| [review/consult/round1-question.txt](review/consult/round1-question.txt) | the question both reviewers received |
| [review/consult/round1-context.md](review/consult/round1-context.md) | the context file of verified facts given to both reviewers |
| [review/consult/round1-codex.md](review/consult/round1-codex.md) | first independent review |
| [review/consult/round1-agy.md](review/consult/round1-agy.md) | second independent review |
| review/consult/ `round2-*`, `m0-*`, `m1-*` | the question and both answers of the later rounds: the rewritten specs, the M0 scaffold and the M1 engine |

Specs cite this material as `[research: <track> <id>]` and `[consult: <reviewer> Q<n>]`; the citation conventions
are in [§2.6 of the review record](review/REVIEW-2026-11-29.md#26-citation-conventions-in-this-file).

The owner decisions in short (the review record quotes them verbatim):

| # | decision |
|---|---|
| D1 | v1 runs on your own computer only (macOS and Linux). No chat-app integrations; a dedicated mobile app may come later |
| D2 | the application is named `daromadar` |
| D3 | the vector engine is named `nuqta` |
| D4 | the Antigravity (`agy`) subscription is used through the official binary as the project owner's accepted risk, not as Google's policy |
| D5 | v1 scope is everything in the specs; a working end-to-end slice is built first |
| D7 | an approval asked for by an unattended run (schedule, follow-up) waits up to 12 hours, then expires without acting |
| D8 | approval decisions made from the CLI need no password (an accepted risk, spec 14 R-20) |
| D9 | the 0BSD licence is accepted for the vendored htmx files only |
