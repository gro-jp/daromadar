# daromadar developer guide

This guide is for contributors and for people who want to use one of the four engines in their own Rust project.
It explains the code base in plain language and points to the spec that owns each detail.

> **Status: pre-alpha.** Milestones M0 (workspace scaffold and gates) and M1 (`zaamin`) are done: the zaamin
> chapter, [zaamin.md](zaamin.md), describes working code. The rest of this page is the table of contents written
> ahead of the code; each chapter is written when the milestone that ships its subject closes. Code and commands in
> the sections still marked "planned" are the **planned API** taken from the specs; names can still change during
> implementation, and the spec of the milestone that implements them wins.

For the contribution process (pull requests, review, gates, development environment) read
[CONTRIBUTING.md](../../CONTRIBUTING.md) first. For the big picture read [Architecture](../architecture.md).

## Chapters

| # | chapter | planned file | available from |
|---|---|---|---|
| 1 | [Repository tour](#1-repository-tour) | `repository-tour.md` | M0 |
| 2 | [Building and testing](#2-building-and-testing) | `building-and-testing.md` | M0 |
| 3 | [Writing a provider adapter](#3-writing-a-provider-adapter) | `provider-adapter.md` | M2 (Claude), complete in M6 |
| 4 | [Adding a tool](#4-adding-a-tool) | `adding-a-tool.md` | M2 |
| 5 | [Writing policies](#5-writing-policies-cedar-and-policytoml) | `policies.md` | M2 (minimal), complete in M4 |
| 6 | [Using the engines standalone](#6-using-the-engines-standalone) | one file per engine: [`zaamin.md`](zaamin.md) (**available**, M1); `tijori.md`, `silsila.md`, `nuqta.md` planned | M1 (zaamin, done), M3a/M3b (tijori, silsila, nuqta), M8 (Qdrant, Valkey, quantization) |
| 7 | [Probes and fixtures](#7-probes-and-fixtures): [Running the live probes (step P)](running-live-probes.md), [The red-team check](red-team-check.md) | [`running-live-probes.md`](running-live-probes.md) (**available**, groups C and M), [`red-team-check.md`](red-team-check.md) (**available**, M2) | step P (after M0) |
| 8 | [Release process](#8-release-process) | `release-process.md` | M0 (automatic releases), crates.io part in M8 |
| 9 | [Docs conventions](#9-docs-conventions) | `docs-conventions.md` | now |
| 10 | [The control-plane schema: migrations, roles and grants](control-plane-schema.md) | [`control-plane-schema.md`](control-plane-schema.md) (**available**, schema part of M2) | M2 |
| 11 | [The local API (`/api/v1`)](local-api.md) | [`local-api.md`](local-api.md) (**available**, the M2 routes) | M2 |

Apart from [`zaamin.md`](zaamin.md), [`running-live-probes.md`](running-live-probes.md),
[`red-team-check.md`](red-team-check.md) and [`control-plane-schema.md`](control-plane-schema.md), the chapter files
do not exist yet. The sections below describe what each one will cover.

### 1. Repository tour

Planned (the tree exists from milestone M0).

One Cargo workspace with 33 members: 32 crates plus the `xtask` tooling crate. The chapter will walk the tree of
[spec 00 §1](../../specs/00-WORKSPACE-AND-CRATE-DAG.md#1-repository-tree) and explain the crate kinds and the one
rule that shapes everything: the four engines never depend on each other or on any `daromadar-*` crate.

```text
crates/
├── zaamin-core  zaamin-pg  zaamin-valkey                       durable execution
├── nuqta-core  nuqta-hnsw  nuqta-embed  nuqta-pg  nuqta-redb  nuqta-qdrant    vectors
├── silsila-core  silsila-pg  silsila-redb                      bi-temporal graph
├── tijori-core  tijori-pg  tijori-redb  tijori-cli             vault
└── daromadar-types  -audit  -otel  -policy  -memory  -egress  -sandbox  -relay
    -tools  -mcp  -providers  -runtime  -store-pg  -console  -daemon  -cli     the application
```

| kind | rule (spec 00 §2) |
|---|---|
| core | pure domain logic; no network, database, process or file I/O in its normal dependencies |
| core-ish | the same rule, with heavier compute dependencies (`nuqta-hnsw`, `nuqta-embed`) |
| pure | a `daromadar-*` crate held to the core rule (for example `daromadar-policy`, `daromadar-memory`) |
| lib, adapter, binary, root | may do I/O; an adapter implements one core trait over one I/O crate |

It will also cover: the `system` module, the only place allowed to read the clock, generate random ids or spawn
processes (everything else gets `Clock`, `IdGen` and `Entropy` injected, so tests are deterministic);
`#![forbid(unsafe_code)]` in every crate; why `daromadar-memory` is the only crate that holds both the graph and
the vector engine; and how `cargo xtask dag` enforces rules R1–R12 on the full resolved dependency graph.

### 2. Building and testing

Planned (available from milestone M0). The process and the commands live in
[CONTRIBUTING.md](../../CONTRIBUTING.md); this chapter explains why the gates are shaped the way they are.

Development environment: Rust stable through `rust-toolchain.toml` (1.100.1), MSRV 1.94, edition 2024;
`cargo-deny`, `cargo-llvm-cov` and `cargo-nextest`; PostgreSQL 16 or newer for integration tests; a container
runtime (Colima on macOS, Docker Engine or rootless Podman on Linux) for sandbox tests.

Gates every change passes (spec 11 owns the details):

| gate | command |
|---|---|
| formatting | `cargo fmt --all -- --check` |
| lints | `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` |
| licences, bans, sources | `cargo deny check` |
| crate DAG | `cargo xtask dag` |
| fast-tier tests | `cargo nextest run --workspace --lib --locked` |
| coverage | at least 95 % of lines on every crate that runs without external services (gate `Fast95`, spec 11 §6.1) |

The full, ordered list that `cargo xtask verify` runs is in
[CONTRIBUTING.md](../../CONTRIBUTING.md#the-verification-loop); this table is the short form.

From M0 on, three GitHub Actions workflows exist ([spec 11 §8](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)).
`.github/workflows/ci.yml` runs the same gates on every pull request and every push to `main`: lint (formatting,
clippy, `cargo deny check`, `cargo xtask dag`, asset licences), the fast tier on Linux and macOS arm64, the per-crate
coverage gate on Linux, and from M1/M2 on the integration tier on Linux with a PostgreSQL 16 or newer service.
`.github/workflows/nightly.yml` runs on a daily schedule and on manual dispatch: the slow tier, and the full
integration job with a fresh advisory database. `.github/workflows/release.yml` makes the releases (see
[§8](#8-release-process)). There are no free Intel macOS runners, so Intel Macs are verified locally. A pull request
is merged only when CI is green.

`cargo xtask verify` runs the per-task loop in a fixed order and stops at the first failure; `--full` adds the slow
tier, the MSRV check, the integration tier with merged coverage and the fixture and probe checks; `--release`
checks that the shipped binaries contain no test or dev code. The chapter will explain the test tiers:

| tier | what runs | rule |
|---|---|---|
| fast | unit tests, in-memory contract runs, bounded property tests, golden transcripts | no network, databases, containers or real sleeps; budget 100 ms per test and about 5 s warm in total, checked by `cargo xtask test-budget` |
| slow | large property tests, real Argon2id parameters, crash fuzzing, recall matrix | modules named `slow`; nightly and before a milestone closes |
| integration | real PostgreSQL, redb files, Qdrant, Valkey, ClickHouse, containers; live vendor CLIs in `live` modules | skips cleanly when its service variable is unset |

The fast-tier budget is checked from the JUnit report of the parallel run, where a busy machine makes every test
look slow. So `cargo xtask test-budget` does not fail a test for one slow parallel time:

- A test over 100 ms in the parallel run is re-run alone (nextest profile `budget-recheck`, one test at a time).
- If it is still over 100 ms, it runs alone once more. It fails only when the faster of the two runs is over
  100 ms. Load only adds time, so the faster run is the better measure; a really slow test is slow both times.
- The 5 s total is not judged when the machine was already busy: the 1-minute load average above half the number
  of physical cores (above 4 on an 8-core Mac; exactly 4 is still judged). Once outside work holds about half the
  CPU, the total measures the cores that are left, not the tests. `cargo xtask verify` reads the load once, before
  it builds anything, and prints it. A busy machine turns the total into a `NOT MEASURABLE` warning instead of a
  failure. Right after another heavy build, the load can still count as busy; re-run on a quiet machine to check
  the total.
- In CI (`CI` set) none of this applies: raw times against 300 ms, no re-run, and CI does not check the total. The
  timed run has `RUST_BACKTRACE=0`, because a test that panics on purpose takes ten times as long when it prints a
  backtrace. Do the same when you set the variable yourself.

A test that is over budget moves to a module named `slow` or gets faster; there is no allowlist
([spec 11 §5.2](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)).

Live tests never run in CI. `DAROMADAR_IT_LIVE_PROVIDERS` names the providers they may use (a comma list of
`claude`, `codex`, `agy`, `api:<name>`); every entry except the free, local `api:ollama` uses the owner's quota or API
credit, so ask the owner first (spec 11 G4). The `integration` profile's default filter excludes them, and nextest intersects that filter with `-E`, so a plain
`-E 'test(/(^|::)live::/)'` selects nothing and still passes. The live gate therefore drops the default filter and
fails when nothing matches ([spec 11 §5.2](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)):

```bash
DAROMADAR_IT_LIVE_PROVIDERS=api:ollama cargo nextest run --workspace --all-features --profile integration --test integration \
  --ignore-default-filter -E 'test(/(^|::)live::/)' --no-tests=fail
```

It will also explain the contract-test macro every engine core ships (for example
`zaamin_core::assert_journal_contract!`), which runs the same cases against the in-memory store in the fast tier and
against each real adapter in the integration tier.

### 3. Writing a provider adapter

Planned (the Claude adapter in milestone M2; Codex, Antigravity and API providers in M6).

A provider adapter implements `ProviderHarness` from `daromadar-providers`
([spec 05 §3.1](../../specs/05-PROVIDERS-AND-ROUTING.md#31-providerharness)):

```rust
// Planned API (spec 05 §3.1), shortened.
#[async_trait::async_trait]
pub trait ProviderHarness: Send + Sync {
    fn id(&self) -> &ProviderId;
    fn capabilities(&self) -> ProviderCapabilities;
    async fn health(&self) -> HealthReport;                      // no model call, no quota use
    async fn login_status(&self) -> Result<LoginStatus, ProviderError>;
    async fn self_test(&self, mode: SelfTestMode) -> Result<SelfTestReport, ProviderError>;
    fn resume_verdict(&self, prior: &VendorSessionRef, ctx: &ResumeContext) -> ResumeVerdict;
    async fn execute_turn(&self, req: TurnRequest, sink: &dyn ProviderEventSink)
        -> Result<TurnReceipt, ProviderError>;
    async fn interrupt(&self, turn: TurnAttemptRef, kind: InterruptKind) -> Result<bool, ProviderError>;
}
```

Built so far (milestone M2): the shared CLI machinery in `daromadar-providers` (`cli` and `system` modules). A CLI
adapter implements `CliProtocol` (its argv, environment additions, generated files and input line, and how it reads
each stdout and stderr line), and `CliMachinery` runs the rest of the spawn sequence of
[spec 05 §4.4](../../specs/05-PROVIDERS-AND-ROUTING.md#44-spawn-sequence-all-cli-providers): the slot and the profile
lock, the per-call directory, the spawn, framing, the timers, the interrupt ladder and the cleanup, also when the
caller drops the future. The crate [README](../../crates/daromadar-providers/README.md) lists the rules; fast tests
use the `fakes` module (`ScriptedSpawner`, `MemTurnDir` and the others) on tokio's paused clock.

The chapter will cover the two tool paths (a CLI reaches daromadar's tools over the loopback MCP server; an API
provider gets an in-process `ToolDispatcher`), the spawn recipe for a vendor CLI (dedicated profile directory,
scrubbed environment, empty per-turn directory, per-turn bearer token), the lockdown gate that rejects a turn when the
CLI exposes any built-in tool, parsing the stream into events and normalised usage, error and quota classification,
and certification: a self-test re-runs whenever the vendor binary's version or hash changes. Rules that are not
negotiable: use the unmodified official binary, never read, copy or store vendor credentials, and ship the vendor's
terms quote set for the login screen (spec 05, spec 14 INV-06, INV-07).

What exists so far (milestone M2, in progress): the trait above with every type it names, the process and filesystem
ports a harness spawns and writes through, the quota state machine (`daromadar_providers::quota::transition`), the
`ProviderStateStore` trait with its in-memory store and the `assert_provider_state_store_contract!` macro (feature
`test-util`) that a PostgreSQL store runs, the audit facts a harness returns, and the Claude terms quote set with its
pinned digest. A store records its audit facts as `ProviderAuditFact` data in the transaction of each change; the
crate never builds an audit event itself, because it depends on `daromadar-types` only. A passed canary is stored
with one call, `ProviderStateStore::certify`: the certified version and binary, the init baseline, the status change
out of `uncertified` and the `provider.version_certified` fact are written together or not at all (spec 05 §3.3,
§4.10).

The MCP server a CLI talks to (`daromadar-mcp`, spec 16) has its front door so far: the perimeter checks path,
method, `Host`, `Origin`, the per-turn bearer, content type, size and JSON shape in that order, and refuses a
request of the legacy MCP era with 400 until milestone M2b. Bearers are verified through the runtime's
`TurnCredentials` behind a small cache that `McpAttemptWatch` clears when an attempt or run ends; canary bearers for
the self-test live in memory only and can never be dispatched. The rmcp server behind the perimeter and the tool
backend follow in the next M2 package. The crate README lists the checks and their answers.

### 4. Adding a tool

Planned (available from milestone M2, when the first tools ship).

A tool is a `ToolSpec` entry in the `daromadar-tools` catalog plus a handler
([spec 16 §5](../../specs/16-MCP-SERVER-AND-TOOLS.md#5-tool-catalog)). The chapter will go through the steps in order:

1. Name it (`^[a-z][a-z0-9_]{0,40}$`) and write its JSON input schema in `schemas/<name>.json`.
2. Choose its `ToolClass` (for example `Read`, `IdempotentWrite`, `Effect`) and its Cedar action, and add the action
   and its per-tool mapping to spec 07.
3. Set all four MCP annotations explicitly (read-only, destructive, idempotent, open-world).
4. Write the handler and its `ApprovalSummary`, the text the owner sees on an approval card (handles, never values).
5. Add the row to spec 16's catalog table and any security invariant it touches to spec 14.
6. Update the golden test that pins the catalog digest.

What exists so far (milestone M2, in progress): the catalog with `ask_user`, `notify_user`, `artifact_read` and the
dev-only `dev_effect_append`, their schemas, the argument parser, the call digest and the permit gate. Each tool
also has valid and invalid argument fixtures under `crates/daromadar-tools/testdata/args/<tool>/`, and the bytes of
the `tools/list` array are pinned in `crates/daromadar-tools/testdata/tools_list.json`; a new tool adds its
fixtures and regenerates that file. Until probe PR-16-08 has run, a published schema uses no `format` and no
`propertyNames` keyword; the handler checks what such a keyword would say. The built-in schema validator does not
evaluate `pattern`, `format` or `propertyNames`: a tool that uses one checks it in its parser and adds a row to the
catalog test `every_hand_checked_keyword_has_a_hand_check`. Any other keyword the validator does not know makes the
call fail closed, and a catalog test rejects such a schema. The crate
[README](../../crates/daromadar-tools/README.md) lists the modules.

It will explain why a tool never runs on its own: every call goes through the dispatcher pipeline (schema check,
call digest, ledger row, policy, approval, then execution), and every result passes the secret scrubber before it
reaches a model (spec 12 §6, spec 14 INV-05).

### 5. Writing policies: Cedar and `policy.toml`

Planned. Milestone M2 brings a Cedar evaluator for the M2 actions, the `policy.toml` compiler with the `balanced`
preset and the guardrails, AllowOnce grants (an approval that lets exactly one call run), token budgets with
reservations (each soft threshold acts as a hard limit until M4), and policy versions whose rows carry a control MAC
(a keyed checksum that a database writer cannot forge). The store traits, their in-memory stores and their contract
tests are already in the crate; see the [daromadar-policy README](../../crates/daromadar-policy/README.md).
Milestone M4 adds the `strict` preset, `overrides`, raw `.cedar` files, the other grant kinds, taint step-up beyond
the dev-only `dev_effect` action, the trusted host set, budget approvals at soft thresholds and `policy reload`
(spec 07, [spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)).

The evaluator is in the crate now; the compiler and the daemon wiring follow in M2. Until M4, three `policy.toml`
features are refused when the file is read, each with an error that names `m4-policy`: `preset = "strict"`, a rule
with `overrides`, and a non-empty `cedar_files` list. `daromadar serve` will then refuse to start with exit code 78
(planned, available from milestone M2). A `[lint]` table loads, but has no effect yet. Also until M4, each
`soft_run_tokens` threshold works as a hard limit: a tool call is denied once the run's charged and reserved tokens
reach the lowest threshold (200,000 with the defaults), and no approval is offered for it (spec 07 §12.2).

Most owners write `policy.toml`; daromadar compiles it to Cedar. A rule has an `id`, a list of Cedar `actions`, an
`effect` (`allow`, `ask` or `forbid`), a `reason` shown on cards, and optional conditions such as `domains`,
`methods`, `paths`, `handles`, `triggers` or `tainted` (spec 07 §6):

```toml
# Planned format (spec 07 §6.2)
[[rules]]
id = "linear-api"
actions = ["http_mutate"]
effect = "allow"
reason = "Owner trusts Linear issue creation"
domains = ["api.linear.app"]
methods = ["POST"]
```

The chapter will cover the two presets (`balanced`, the default, and `strict`), the guardrails that no rule can
disable or override, carving an exception out of an `ask` rule with `overrides`, raw `.cedar` files for advanced
cases, and the commands for working safely: `daromadar policy check --file` (compile without activating),
`policy reload --dry-run` (see the diff), `policy explain <call-id>` (why a past call was decided the way it was) and
`policy suggest` (rules that would reduce approval friction, never applied automatically). It will also explain that
memory and model output can never change policy.

### 6. Using the engines standalone

zaamin is **available** (milestone M1): read [zaamin.md](zaamin.md). The other engines are planned: M3a (the tijori, silsila and nuqta cores) and M3b (their storage adapters and `tijori-cli`; see
[spec 11 §2](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md#2-milestone-overview)); `nuqta-qdrant`, `zaamin-valkey`
and f16/int8 quantization in M8).

Each engine is a set of `MIT OR Apache-2.0` crates with no dependency on daromadar or on the other engines. The
`*-core` crate holds the logic, an in-memory store and a contract-test macro; adapter crates add PostgreSQL, redb or
Qdrant storage. One chapter file per engine will show setup, the main operations and testing your own code against
the in-memory store. The examples below are **planned API sketches** from the specs, shortened, and will become
runnable examples in each crate's README.

#### zaamin (ضامن, "guarantor"): durable execution

**Available (M1).** The full chapter is [zaamin.md](zaamin.md); the API references are the
[zaamin-core](../../crates/zaamin-core/README.md) and [zaamin-pg](../../crates/zaamin-pg/README.md) READMEs, whose
examples are doctests. The sketch below is kept as a short preview.

Workflows are ordinary async Rust. Each context operation is journaled, so a run survives a crash and resumes by
replay. A committed step never runs again; a named promise parks the run with no compute until something resolves it
([spec 01 §4–§5, §8](../../specs/01-ZAAMIN-DURABLE-ENGINE.md#5-workflowcontext-api)).

```rust
// zaamin-core API (M1); a complete, runnable version is in crates/zaamin-core/README.md.
use zaamin_core::{AttemptError, Deadline, Settlement, StepCtx, StepOptions, Workflow, WorkflowContext, WorkflowError};

struct SendInvoice;

#[async_trait::async_trait]
impl Workflow for SendInvoice {
    type Input = String;   // invoice id
    type Output = bool;    // sent?
    const NAME: &'static str = "send_invoice";
    const VERSION: u32 = 1;

    async fn run(&self, ctx: &mut WorkflowContext, invoice: String) -> Result<bool, WorkflowError> {
        // Park until a human answers, at most 12 hours. `?` passes on suspension, cancellation and crashes.
        let approved = ctx.await_promise::<bool>("approval", Deadline::After(12 * 3_600_000)).await?;
        if !matches!(approved, Settlement::Resolved(true)) {
            return Ok(false);
        }
        // A step: retried until it commits, never re-run after its result is committed.
        let sent = ctx
            .step("send", &invoice, StepOptions::default(), |s: StepCtx| async move {
                // call the mail API with s.idempotency_key, so a repeated attempt is deduplicated
                Ok::<bool, AttemptError>(true)
            })
            .await?;
        Ok(sent.is_ok())
    }
}

// Elsewhere, for example in an HTTP handler, after authenticating the caller:
// resolver.resolve(&run_id, "approval", &true, "console:owner").await?;
```

Runs are started with `RunAdmin::start::<SendInvoice>(…)` and executed by a `Worker` over any `JournalStore`:
`MemJournal` in tests, `PgJournal` from `zaamin-pg` in production.

#### nuqta (نقطہ, "point"): vector index

A `VectorStore` with Cosine, Dot and Euclidean metrics, payload filters and an own HNSW index that is deterministic
for the same seed and insert order ([spec 02 §3, §5, §16](../../specs/02-NUQTA-VECTOR-ENGINE.md#5-vectorstore-trait)).

```rust
// Planned API (spec 02). Crates: nuqta-core, nuqta-hnsw; nuqta-pg or nuqta-redb for persistence.
use nuqta_core::{CollectionName, CollectionSpec, Condition, Filter, HnswParams, IndexKind, MemPointLog, Metric,
                 PayloadValue, Point, PointId, Quantization, Query, ReadOptions, Scalar, Vector, VectorStore};
use nuqta_hnsw::HnswStore;

// `clock` is an Arc<dyn Clock>; `config` holds the HnswStoreConfig tuning defaults of spec 02 §11.
let (store, _report) = HnswStore::open(MemPointLog::new(), clock, config).await?;

let docs = CollectionName::parse("docs")?;
store.ensure_collection(CollectionSpec {
    name: docs.clone(), dimension: 3, metric: Metric::Cosine, quantization: Quantization::F32,
    index: IndexKind::Hnsw(HnswParams::default()), embedder: None, indexed_keys: vec![],
}).await?;

let payload = [("lang".to_string(), PayloadValue::Str("en".into()))].into_iter().collect();
store.upsert(&docs, vec![Point { id: PointId(id), vector: Vector(vec![0.1, 0.9, 0.0]), payload }]).await?;

let hits = store.query(&docs, Query {
    vector: Vector(vec![0.1, 0.8, 0.1]), k: 5,
    filter: Some(Filter { must: vec![Condition::Eq { key: "lang".into(), value: Scalar::Str("en".into()) }],
                          ..Default::default() }),
    ef: None, score_threshold: None, exact: false,
    read: ReadOptions { with_payload: true, with_vector: false },
}).await?;   // sorted by score, then id
```

Local embedders (`nuqta-embed`: a candle BERT model, a static Model2Vec-format model, and a hash embedder for tests)
implement the `nuqta_core::Embedder` trait and download models only through an injected `Fetcher` with SHA-256
pinning.

#### silsila (سلسلہ, "chain, lineage"): bi-temporal graph memory

Facts about entities on two time axes: when a fact was true in the world (valid time) and which revision of the store
believed it (transaction time). Old versions are closed, not edited (the one exception is a ticketed redaction of
content), so any past view can be reproduced
([spec 03 §4–§5](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md#4-write-operations)).

```rust
// Planned API (spec 03). Crates: silsila-core; silsila-pg or silsila-redb for persistence.
// `person`, `org`, `employer`, `sara`, `acme` and `people` are validated names (NodeKind, PredicateName, NodeKey,
// NamespaceName); spec 03 §3 defines their checked constructors.
let graph = Graph::new(Arc::new(MemGraphStore::new()), clock, ids, cfg);
let space = graph.space(graph.create_namespace(&people, BTreeMap::new()).await?).await?;

space.write(WriteBatch {
    source_id: "example".into(), idempotency_key: None, attributes: BTreeMap::new(),
    ops: vec![
        Op::DefinePredicate { name: employer.clone(), cardinality: Cardinality::Functional,
                              value_type: ValueType::Node { kind: None }, description: "works for".into() },
        Op::Assert {
            subject: NodeRef::Ensure { kind: person.clone(), key: sara.clone() },
            predicate: employer.clone(),
            value: NewValue {
                object: FactObjectRef::Node(NodeRef::Ensure { kind: org.clone(), key: acme.clone() }),
                confidence: Confidence::default(),   // 1.0
                provenance: Provenance { source_id: "note-1".into(), attributes: BTreeMap::new() },
            },
            valid: Interval::since(EpochMs(t0)),
        },
    ],
}).await?;

// "What did the store believe at revision 1 about time t?"
let page = space.facts(&FactQuery {
    subject: Some(sara_id), predicate: Some(employer), object: None,
    view: TemporalView::as_of_rev(Rev(1), ValidView::At(EpochMs(t))), limit: 10,
})?;
```

`Space::ppr` runs Personalized PageRank (local forward push) over any such view; its timing figures in the spec are
benchmark targets, not guarantees.

#### tijori (تجوری, "strongbox"): LLM-blind secret vault

Programs that act for a language model give it opaque handles (`vault://<namespace>/<key>`). Plaintext exists only
inside a closure that receives a typed delivery, after the target has been checked against the secret's pins
([spec 04 §5, §11, §12](../../specs/04-TIJORI-VAULT.md#11-typed-sinks-and-the-use-path)).

```rust
// Planned API (spec 04). Crates: tijori-core; tijori-pg or tijori-redb for storage.
let vault = Vault::open(cfg, deps).await?;   // VaultConfig, VaultDeps { store, checkpoints, clock, entropy, … }
vault.unseal(UnsealInput::Passphrase { slot: None, passphrase },
             UnsealOptions { accept_rollback: false, accept_missing_checkpoint: false }).await?;

let status = vault.use_secret(
    HttpHeaderSink,
    UseRequest {
        scope: ScopeId::DEFAULT,
        handle: Handle::parse("vault://github/api-token")?,
        target: HttpTarget { url: "https://api.github.com/user".into(), method: "GET".into() },
        correlation: None,
    },
    // `send_with_header` stands for your own HTTP client code; the value is wiped when the closure returns.
    async |h: HeaderDelivery| send_with_header(&h.name, h.value.expose()).await,
).await?;   // pins are checked before decryption: another origin fails with PinViolation

// Anything that goes back to a model passes the stream scrubber first.
let (safe_text, _hits) = vault.scrubber().scrub_str(&tool_output);
```

The standalone `tijori` binary (`tijori-cli`, milestone M3b) offers the same vault from a terminal, including
`tijori exec --env NAME=<handle> -- <program>`, which injects secrets with a matching `env:NAME` pin as environment
variables and scrubs the program's output.

### 7. Probes and fixtures

Step P runs after M0 alongside M1. The chapter [Running the live probes (step P)](running-live-probes.md) is written
and covers the Claude and MCP groups (C and M). The Codex and Antigravity groups follow before M6.

Facts about the vendor CLIs that the specs mark `**Probe:**` are confirmed against the installed binaries before code
depends on them. The chapter covers the registry `xtask/probes.toml` (one entry per probe, with status
`pending`, `confirmed`, `refuted`, `changed` or `not-run`, and in `consumers` the milestones or branches a
pending entry blocks; `cargo xtask probes list --check` rejects a pending entry that blocks nothing),
`cargo xtask probes server` (a small MCP test server on
loopback), `cargo xtask probes run` and its quota cap (default 40 model turns per milestone, raised only by the
owner), the canary technique for proving a CLI loads no user configuration, and how a refuted probe updates the
owning spec before any code relies on it. Fixtures: `cargo xtask fixtures scrub` turns a raw capture into a committed
fixture with ids, tokens, paths, e-mail addresses and timestamps replaced; `cargo xtask fixtures check` fails on
anything that looks personal or like a credential, and on any hidden file (vendor profile files are dotfiles);
captured files are never edited by hand (spec 11 §3.2, §9).

### 8. Release process

Planned (the release workflow arrives in milestone M0; crates.io publishing is prepared in M8). Owner decisions D10
and D11; [spec 11 §8](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) owns the workflow steps and
[spec 00 §4.1](../../specs/00-WORKSPACE-AND-CRATE-DAG.md#41-versioning-and-release-stamping-owner-decisions-d10-d11)
the version rules.

How a change reaches a release (D10): the canonical repository is `gro-jp/daromadar`. Every change is a branch from an
up-to-date `main`, pushed, opened as a pull request, self-reviewed, fixed, green in CI, squash-merged, and then its
branch is deleted (GitHub deletes the head branch; delete the local one too). A ruleset blocks direct pushes, force
pushes and deletion of `main`, and GitHub refuses the merge until the six CI checks pass on a branch that is up to
date with `main`; version tags `v*` cannot be deleted or moved. Parallel milestone work may use git worktrees, but
each worktree branch lands through its own pull request; rebase it on `main` before merging if `main` moved. The
pull request that completes a milestone's exit criteria closes the milestone and is titled `M<n>: <summary>`.

Every merge to `main` starts `.github/workflows/release.yml` (D11). Release runs share one concurrency group and a
running release is never cancelled, so releases happen one at a time and two releases never get the same number.
GitHub keeps at most one waiting run per group, though: when several pull requests merge in quick succession, a newer
waiting run replaces an older one. So a release is not made for every merge. A release covers every merge since the
previous tag, and its notes list all of those pull requests.

1. `cargo xtask next-version` takes the highest tag matching `vA.B.C` (each part 0–99) and adds one to the last part.
   A part above 99 becomes 0 and carries into the part before it; no tag gives v0.0.1. Examples: v0.0.1 → v0.0.2,
   v0.0.99 → v0.1.0, v0.99.99 → v1.0.0; after v99.99.99 the job fails (sequence exhausted).
2. A commit whose version tag already has its GitHub Release is not released again, so re-running the workflow is
   harmless. If the tag exists but its Release does not (the last step failed after pushing the tag), a re-run
   finishes that Release under the existing tag instead of stopping early or taking a new number.
3. `cargo xtask set-version <x.y.z>` stamps the version into the runner's checkout only (see Versioning below), so
   `daromadar --version` and `tijori --version` report it ([spec 11 §3.1](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)
   says what the M0 skeleton binaries print before their milestones implement them). Nothing is pushed back to `main`;
   there are no version-bump commits.
4. The release gates run: `cargo xtask verify`, and from M2 on also `cargo xtask verify --release`.
5. Binaries are built for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin` and
   `x86_64-apple-darwin`, one cargo invocation per package. Each target is packed as
   `daromadar-<version>-<target>.tar.gz` with the binaries that exist at that milestone, `LICENSE-MIT`,
   `LICENSE-APACHE` and `README.md`, plus one `SHA256SUMS` file. The binaries are `daromadar` (package
   `daromadar-cli`) and `tijori` (package `tijori-cli`); spec 00 declares these names as explicit `[[bin]]` targets,
   because cargo would otherwise name them after the packages.
6. The annotated tag `v<version>` is created on the merged commit, with a GitHub Release of the same name. Its notes
   are the title and body of every pull request merged since the previous tag (the pull requests associated with the
   commits in `git log <previous-tag>..<sha>`), plus the list of artifacts and checksums. Releases are normal
   releases, not pre-releases; the README states that the project is pre-alpha.

The first release, v0.0.1, is the merge of the M0 scaffold pull request (the first buildable workspace). The
specs-only commits before it are not released.

Versioning: the repository always holds `0.0.0`, in `[workspace.package] version` and in the `version` of every
internal path dependency; every crate takes `version.workspace = true`. Never edit these by hand. Only the release
workflow (and the later publish job) runs `cargo xtask set-version`, which rewrites the workspace version, every
internal dependency requirement and the members' `Cargo.lock` entries together. A local build reports `0.0.0`.

The chapter will describe how a crate is published to crates.io, one crate at a time, once it is functional: no
placeholder crates (crates.io does not allow name squatting), and only with the owner's token. This is not part of the
release workflow. It is a later, separate `publish` job gated on a `CARGO_REGISTRY_TOKEN` secret and an explicit
per-crate allowlist, using the same computed version. The four engine families are kept publishable from the start
(`publish = true`, path plus version dependencies, no `daromadar-*` dependencies); `daromadar-*` crates and `xtask`
set `publish = false` (spec 00 R10) until the owner adds one to the allowlist. The CHANGELOG format will be written
here before the first crates.io publish. The chapter will also cover what release notes must state: database
migrations are forward-only, a dropped workflow version must be named (runs that need it park as `VersionMissing`),
and `config_version` changes ship with `daromadar config upgrade` (spec 10 §11).

### 9. Docs conventions

Available now; a separate file follows when the first chapter is written.

- **Specs are normative.** Guides explain and link; they never restate a rule differently. If you change behaviour,
  change the spec first, then the guide, in the same pull request.
- **Every pull request that changes behaviour updates the docs.** Reviewers check for it before merge.
- **Be honest about status.** A command or API that does not exist yet is labelled "planned (available from
  milestone Mx)", with the milestone from spec 11. No invented version numbers, release dates or benchmark figures;
  timing numbers from the specs are called targets.
- **Plain, concrete language.** Short sentences. Explain a term on first use or link the
  [glossary](../glossary.md). No marketing words, no emoji, no exclamation marks.
- **Prefer structure.** Tables, numbered steps and small diagrams in fenced `text` blocks.
- **Links are relative** inside the repository. No personal names, e-mail addresses or local machine paths.
- **Cite evidence the way the specs do**: `[research: <track> <id>]`, `[consult: <reviewer> Q<n>]`.
- **Security reports** go through GitHub private vulnerability reporting, never through an issue
  ([SECURITY.md](../../SECURITY.md)).
