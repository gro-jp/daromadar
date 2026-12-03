# silsila: bi-temporal graph memory (developer guide, chapter 6c)

silsila (سلسلہ, "chain, lineage") is the engine behind daromadar's long-term memory of facts: who works where, which
project uses which tool, what the owner said about a topic and when. It is also a standalone library
(`MIT OR Apache-2.0`) that any Rust program can use. This chapter is for two readers:

- **people embedding silsila** in their own project: read [What you get](#1-what-you-get), [The mental
  model](#2-the-mental-model), [Getting started](#3-getting-started) and [Pitfalls](#8-pitfalls-and-how-to-spot-them);
- **contributors** changing silsila itself: read everything, then [spec 03](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md)
  in full before touching code.

> **Status:** `silsila-core` is available from milestone M3a. The durable stores `silsila-pg` and `silsila-redb`
> follow in M3b; until then `MemGraphStore` (in memory) is the only store. The crate README,
> [silsila-core](../../crates/silsila-core/README.md), is the API reference and has a complete, tested example.
> Spec 03 is the normative text when anything here disagrees.

## 1. What you get

| crate | what it is | I/O |
|---|---|---|
| `silsila-core` | the model, the write planner, `Graph` / `Space` with the in-memory arena, temporal queries, personalised PageRank, redaction, the `GraphStore` trait, `MemGraphStore`, the value codec, and (feature `testkit`) the store contract, fault injection, deterministic clock and ids, the fixture generator | none |
| `silsila-pg` | `PgGraphStore` on PostgreSQL schema `silsila`, with append-only triggers and its migrator (M3b) | PostgreSQL |
| `silsila-redb` | `RedbGraphStore` on one redb file (M3b) | file |

silsila never depends on daromadar or on another engine. `silsila-core` must stay free of network, database,
process and file I/O (spec 00 R2/R3, checked by `cargo xtask dag`), which is why the clock, the id generator and the
store are injected.

## 2. The mental model

### 2.1 Two time axes

Every fact version has a **valid interval** (when it was true in the world, chosen by the writer) and a
**transaction interval** (from the revision that inserted it to the revision that closed it, chosen by the engine).
A query picks a point or range on each axis: "what does the store believe now about last March" is
`{ tx: Current, valid: At(march) }`; "what did it believe at revision 40 about last March" is
`{ tx: AsOfRev(40), valid: At(march) }`.

Nothing is overwritten. When a new fact contradicts an old one, the old version is **closed** (its `tx_to` is set
once) and the parts of it that still hold are inserted again as new versions. The worked example of spec 03 §4.5:

```text
rev 1  Assert(p, employer, A, [0, ∞))
rev 10 Assert(p, employer, B, [5, ∞))      employer is Functional

version  object  valid    tx        cause     prior
v1       A       [0, ∞)   [1, 10)   Asserted  –
v2       A       [0, 5)   [10, ∞)   Trimmed   v1
v3       B       [5, ∞)   [10, ∞)   Asserted  –

AsOfRev(2), valid 8 → A (v1)      Current, valid 3 → A (v2)      Current, valid 8 → B (v3)
```

### 2.2 One primitive for assert and correct

`Assert` and `Correct` share one "overwrite" rule (spec 03 §4.3): first, every other value inside the new interval is
closed and its parts outside the interval are inserted again (`Trimmed`); then the new value is merged with any
version of the same object that touches the interval (`Merged`), or, if one version already covers the interval, it
is either left alone (same source and confidence: a no-op) or replaced by a `Reaffirmed` copy with the new evidence.
For a functional predicate "every other value" is every value; for a multi-valued one it is only the selected value.
That single rule is why functional predicates never hold two values at one instant (SIL-4) and why the same object
never appears in two touching versions (SIL-5).

`End` cuts the matching versions at one instant (history before it stays), `Correct` without a value removes the
matching values inside an interval, and `Retract` withdraws the belief entirely. Spec 03 §4.1 has the table of what
each looks like in queries.

### 2.3 The arena and the commit protocol

Each namespace is loaded into an in-memory index arena (spec 03 §6): version bodies in `(tx_from, id)` order behind
`Arc`s, a `tx_to` column, and indexes by subject, by object node, current versions per (subject, predicate) and
current edges in and out. Reads take a `std::sync::RwLock` for one call and never wait for I/O.

A write takes the namespace's async writer lock, plans the batch against the arena (read lock), appends it to the
store with a compare-and-set on the head revision, and only then applies it to the arena (write lock). A conflict
(another process appended first) makes the engine read the newer revisions with `revisions_since`, apply them and
plan again. A store error with an unknown outcome (the connection dropped during commit) marks the space for a
resynchronisation before the next write; the caller retries with the same idempotency key and gets
`deduplicated: true` if the first attempt had committed.

### 2.4 Determinism

Given the same store contents, every query and every PPR call returns bit-identical results (SIL-8), whether the
arena was built by live writes or loaded. The arena never lets hash-map order reach a result: every output is sorted
as the spec specifies, PPR runs single-threaded with a FIFO queue in canonical order and sums in node-id order.
Revision times come from the injected clock, clamped so they never go backwards.

As-of answers also stay the same after later writes (SIL-6), and that includes PPR. In an as-of view the push reads
the subject and object indexes only up to the last version written at or before the view's revision: version
positions follow `(tx_from, id)`, so that part is a prefix found by binary search. The degree that scales the push
threshold and the work charged to `work_cap` count only that prefix (spec 03 §7.3, D-03-26).

## 3. Getting started

Add `silsila-core` (and `tokio` for the async write path). The [crate README](../../crates/silsila-core/README.md#a-complete-example)
has a complete program that defines a predicate, asserts facts, queries both axes, reads the history and runs PPR.
In outline:

```rust,ignore
let graph = Graph::new(Arc::new(MemGraphStore::new()), Arc::new(SystemClock), Arc::new(UuidV7Gen), SilsilaConfig::default());
let space = graph.space(graph.create_namespace(&NamespaceName::new("people")?, BTreeMap::new()).await?).await?;
space.write(WriteBatch::new("importer", ops)).await?;            // one atomic revision
let page = space.facts(&FactQuery { subject: Some(id), predicate: None, object: None,
                                    view: TemporalView::valid_at(EpochMs(t)), limit: 100 })?;
let ranked = space.ppr(&space.ppr_request(vec![(id, 1.0)], TemporalView::valid_at(EpochMs(t))))?;
```

In tests, use `SimulatedClock` and `SeqIdGen` (feature `testkit`, in `[dev-dependencies]` only) so that times and
ids are the same on every run.

## 4. Code map (`crates/silsila-core/src`)

| file | contents |
|---|---|
| `model.rs` | ids, `EpochMs`, `Rev`, validated names, `Interval`, `F64`, `Literal`, `FactObject`, predicates, nodes, provenance, fact versions, revisions |
| `ops.rs` | `WriteBatch`, `Op`, `NodeRef`, selectors, `WriteResult` |
| `plan.rs` | the write planner: an overlay over the arena, the overwrite primitive, self-cancellation and canonical batches (§4.2–§4.4) |
| `redact.rs` | redaction requests and their planner (§4.8) |
| `arena.rs` | the index arena: applying revisions with their checks, loading a snapshot, `verify_history` (§6) |
| `query.rs` | the read API (§5.3) |
| `view.rs` | `TemporalView` and the visibility predicate (§5.1) |
| `ppr.rs` | forward push and the power-iteration reference (§7) |
| `graph.rs` | `Graph`, `Space` and the commit protocol (§4.7) |
| `store/` | the `GraphStore` trait, `RevisionBatch`, `MemGraphStore` and its fault injection, the redaction body checks (§8) |
| `codec.rs` | the value codec shared with `silsila-redb` (§10.2) |
| `hash.rs` | a small id hasher for maps keyed by engine-generated ids |
| `system.rs` | `SystemClock` and `UuidV7Gen`, the only code that reads the OS clock or draws UUIDv7s |
| `testkit/` | `SimulatedClock`, `SeqIdGen`, the store contract, the fixture generator, the bench workloads |
| `tests/` | the engine tests (below) |

## 5. Writing a new store

Implement `GraphStore` and run `silsila_core::assert_graph_store_contract!(name, async { ContractEnv { .. } })` in
your crate's tests. The contract (spec 03 §8.1) checks the store-level rules every store shares: idempotent namespace
creation, the compare-and-set on the head, idempotency keys, monotone commit times, closes only of current versions,
references inside the namespace, `revisions_since` reconstruction (redacted content returned redacted), all-or-nothing
batches and the redaction rules. A store keeps rows only: the engine rebuilds every index itself when it loads a
namespace, and validates what it loads (gapless revisions, monotone times, interval shapes, references, SIL-4 and
SIL-5 revision by revision). Use `silsila_core::codec` if your store keeps records as bytes.

## 6. Testing silsila itself

The fast tier (`cargo nextest run -p silsila-core --lib`) covers spec 03 fast items 1–19:

- **the full-grid oracle** (`tests/grid.rs`): 256 random op sequences, each run against the engine and against a naive
  oracle that keeps a set of objects per (subject, predicate, valid cell) for every revision. After every batch the
  current versions must cover exactly the oracle's cells, and the batch may change only what SIL-1 allows in any row
  (versions, nodes, predicates, revisions). At the end, an as-of read `facts(s, p, AsOfRev(r), At(t))` must equal
  the oracle for every revision r and every cell t, so the time-travel path is checked against the oracle, not only
  the current index; every answer recorded right after a revision must still be identical (SIL-6); `AsOfTime(m)`
  must answer like `AsOfRev(rev_at_time(m))` for every millisecond m; a second `Graph` loaded from the same store
  must answer bit-identically (SIL-8). Each case is its own test, so each stays inside the 100 ms budget;
- **the redaction property test** (same file): a random prefix with a canary string, a redaction of everything that
  holds it, a random suffix, compared with a twin engine that never redacted (SIL-9), and a byte search of every read,
  batch and snapshot for the canary. The suffix draws fresh literals and sources: a later write that named a
  redacted literal again would merge with the twin's original but not with the redacted copy (`same_object`,
  D-03-17), so the two engines would rightly differ. SIL-9 promises equal ids only until a write names redacted
  content (D-03-27); `tests/redaction.rs` covers the writes that do;
- worked examples, per-op rules and batch semantics (`tests/examples.rs`), the commit protocol under faults,
  concurrent writers and namespace isolation (`tests/protocol.rs`), queries and loader validation
  (`tests/queries.rs`), redaction rules and semantics (`tests/redaction.rs`), PPR bounds against the reference on
  random graphs and PPR behaviour, including an as-of run that must not change after later writes (`tests/ppr.rs`),
  the contract on `MemGraphStore` and the codec round trips.

The slow tier (`--profile slow`) runs 10,000 grid cases on a bigger domain, 2,000 redaction cases, PPR and
`verify_history` on the full 100k-node fixture, and every benchmark once at 1 %. The benchmarks themselves are
`cargo bench -p silsila-core --features testkit --bench silsila -- --machine "<machine>"`; a full run appends its
results to [docs/bench/silsila.md](../bench/silsila.md), the record of every measurement.

## 7. Design decisions worth knowing

- **No graph crate** (D-03-1): a plain index arena gives versioned edges, literal objects, temporal filtering and a
  stable iteration order; `petgraph` would add none of that and one of its features pulls a GPL crate.
- **Revisions, not timestamps, order transaction time** (SIL-2): a commit-ordered counter makes as-of queries
  reproducible; time maps to a revision by lookup.
- **Predicates are immutable** (D-03-3): changing semantics means a new name.
- **Writes are serialised per namespace** (D-03-4), with a compare-and-set in the store for a second process.
- **Redaction is its own API** (D-03-15, D-03-16): the only way to remove content, final, at most once per version or
  node, never part of a normal write.
- **View-scoped reads report `tx_to = None`** (D-03-24): an answer at revision `r` must not change when a later
  revision closes a version.

## 8. Pitfalls and how to spot them

| symptom | likely cause | fix |
|---|---|---|
| a new value replaced a future-dated one you wanted to keep | functional `Assert` overrides every other value over its whole interval (D-03-7) | pass a bounded `valid` interval to assert "until" |
| `SelectorNotAllowed` | `Correct` with a value and `Exactly(..)` on a functional predicate | use `ObjectSelector::Any`; replacing one value while another stays would break SIL-4 |
| a re-assertion created no revision | same object, same source, same confidence, interval already covered: a no-op by design | change the source or the confidence if the evidence is really new |
| `QueryTooBroad` | `facts` with neither a subject nor a node object | add a subject, or use `scan_versions` for bulk reads |
| two reads disagree | each call resolves `Current` on its own | pass `TxView::AsOfRev(page.rev)` from the first page to the next calls |
| a redacted value still matches nothing, even its placeholder | a redacted object equals no other value (`same_object`) | by design: redacted content can never be merged or selected again |
| the old key of a redacted node does not resolve | node keys are content and can be redacted | an `Ensure` with the old key creates a new node |
| `Contention` | another process kept appending to the same namespace | retry later; one writer process per store is the expected setup |

## 9. Where to read next

- [silsila-core README](../../crates/silsila-core/README.md): the API reference.
- [spec 03](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md): the normative text, including the PostgreSQL and redb
  layouts of the M3b stores.
- [spec 15](../../specs/15-MEMORY.md): how daromadar's memory composes silsila with vectors and notes.
