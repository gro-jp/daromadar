# silsila-core

silsila (سلسلہ, "chain, lineage") is a graph memory where every fact ("Ada works at Acme") carries two time axes:
when it was true in the world (**valid time**) and which revision of the store believed it (**transaction time**).
You can ask what is true now, what was true at a past moment, and what the store believed at a past revision about
any moment. A newer fact closes the older versions it contradicts instead of deleting them, so every past answer can
be reproduced.

This crate holds everything that is not storage:

- the data model (nodes, predicates, fact versions, revisions, namespaces) and its validated names;
- the write planner (assert, correct, end, retract) and the ticketed redaction of stored content;
- `Graph` and `Space`, the in-memory index arena per namespace, temporal queries and the commit protocol;
- personalised PageRank by forward push, and a power-iteration reference;
- the `GraphStore` trait, `MemGraphStore` (an in-memory store) and the value `codec` that `silsila-redb` uses;
- `system::SystemClock` and `system::UuidV7Gen`, the production clock and id generator;
- behind the `testkit` feature: `SimulatedClock`, `SeqIdGen`, the store contract `assert_graph_store_contract!`,
  `MemGraphStore` fault injection, the synthetic fixture generator and the benchmark workloads.

It does no network, database, process or file I/O. `silsila-pg` (PostgreSQL) and `silsila-redb` (an embedded redb
file) are the durable stores; they follow in milestone M3b.

- **Status:** implemented (milestone M3a, [spec 11 §3.5](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)); pre-1.0, so
  the API may still change between minor versions.
- **Defined by:** [spec 03](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md) (the normative text; this README explains it).
- **Licence:** MIT OR Apache-2.0. **MSRV:** Rust 1.94.
- **Standalone:** silsila never depends on daromadar or on another engine.

## Contents

1. [Concepts](#concepts)
2. [Guarantees](#guarantees)
3. [A complete example](#a-complete-example)
4. [Writing facts](#writing-facts)
5. [Reading: views and queries](#reading-views-and-queries)
6. [Personalised PageRank](#personalised-pagerank)
7. [Redaction](#redaction)
8. [Storage, the contract and the codec](#storage-the-contract-and-the-codec)
9. [Configuration and limits](#configuration-and-limits)
10. [Testing your code](#testing-your-code)
11. [Benchmarks](#benchmarks)
12. [Limitations](#limitations)
13. [Working on this crate](#working-on-this-crate)

## Concepts

| term | meaning |
|---|---|
| namespace | One independent graph. Nothing reads or writes across namespaces. The host picks its name (`[a-z0-9][a-z0-9_.:-]{0,127}`); the engine generates its id. |
| node | An entity with a fixed identity: a `kind` and a `key` (unique per namespace and kind) and a `NodeId`. Nodes are never deleted. Everything that changes about a node is a fact. |
| predicate | A named relation, registered once per namespace with a cardinality (`Functional`: at most one value at a time; `Multi`: many) and a value type (a node, optionally of one kind, or `Bool`, `Int`, `Float`, `Text`, `Time`). Immutable. |
| fact version | One row: subject, predicate, object (a node or a typed literal), a valid interval `[from, to)`, a transaction interval `[tx_from, tx_to)`, confidence, an evidence counter and provenance. |
| revision | The unit of commit. Revisions are numbered 1, 2, 3, … per namespace without gaps; each has a commit time that never goes backwards. Revision 0 is the empty namespace. |
| current | A version with `tx_to = None`: the head revision believes it. |
| view | A point or range on both axes: `TxView` (`Current`, `AsOfRev(r)`, `AsOfTime(t)`) and `ValidView` (`At(t)`, `Overlapping(interval)`, `All`). |

Times are `EpochMs` (milliseconds since the Unix epoch, `i64`). Intervals are half-open; `to = None` means "no end".

## Guarantees

The invariants of [spec 03 §2](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md#2-concepts-and-invariants), in short:

- **Append-only (SIL-1).** No row is ever deleted. The only in-place writes are closing a version (`tx_to` goes from
  `None` to the closing revision, once) and one ticketed redaction per version or node.
- **Commit-ordered revisions (SIL-2).** Revisions are gapless and committed in order; transaction-time questions use
  revision numbers, and a time is mapped to a revision by lookup (`rev_at_time`).
- **No empty intervals (SIL-3).**
- **One value at a time for functional predicates (SIL-4)**, at every revision and every valid instant.
- **No duplicate versions (SIL-5).** Versions of the same subject, predicate and object never overlap or touch; the
  engine merges them.
- **Reproducible past answers (SIL-6).** A query at `AsOfRev(r)` returns the same versions with the same fields
  forever after `r`; the only exception is content that a later redaction replaced. View-scoped reads report
  `tx_to = None` (what was believed at `r`); `history`, `scan_versions` and `revision_changes` report the stored
  close revision. PPR at `AsOfRev(r)` or `AsOfTime` is reproducible too, down to its `work` count.
- **Referential closure (SIL-7)** and **determinism (SIL-8):** the same store contents give bit-identical answers and
  PPR scores, whether the arena was built by live writes or loaded from a store.
- **Redaction (SIL-9)** changes content only, never which versions or nodes are visible. A later write that names
  the redacted content again (the old literal, source or node key) is planned against the marker, so it can create
  versions or nodes that an engine without the redaction would not (spec 03 D-03-27).

What silsila does not do: delete rows or namespaces, merge entities, search content, or remove bytes a storage back
end keeps physically (old PostgreSQL row versions, WAL, backups; see spec 03 §9.3 and §10.3).

## A complete example

```rust
use std::collections::BTreeMap;
use std::sync::Arc;

use silsila_core::system::{SystemClock, UuidV7Gen};
use silsila_core::{
    Cardinality, EpochMs, FactObject, FactObjectRef, FactQuery, Graph, Interval, MemGraphStore,
    NamespaceName, NewValue, NodeKey, NodeKind, NodeLookup, NodeRef, Op, PredicateName,
    Provenance, Rev, SilsilaConfig, TemporalView, TxView, ValidView, ValueType, WriteBatch,
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let graph = Graph::new(
        Arc::new(MemGraphStore::new()),
        Arc::new(SystemClock),
        Arc::new(UuidV7Gen),
        SilsilaConfig::default(),
    );
    let ns = graph
        .create_namespace(&NamespaceName::new("people")?, BTreeMap::new())
        .await?;
    let space = graph.space(ns).await?;

    let person = NodeKind::new("Person")?;
    let org = NodeKind::new("Org")?;
    let employer = PredicateName::new("employer")?;
    let ada = NodeRef::Ensure { kind: person, key: NodeKey::new("ada")? };
    let works_at = |org_key: &str, from: i64| -> Result<Op, silsila_core::SilsilaError> {
        Ok(Op::Assert {
            subject: ada.clone(),
            predicate: employer.clone(),
            value: NewValue::new(
                FactObjectRef::Node(NodeRef::Ensure { kind: org.clone(), key: NodeKey::new(org_key)? }),
                Provenance::new("note-1"),
            ),
            valid: Interval::since(EpochMs(from)),
        })
    };

    // Revision 1: "employer" is functional (one employer at a time); Ada works at Acme from t = 0.
    let r1 = space
        .write(WriteBatch::new(
            "example",
            vec![
                Op::DefinePredicate {
                    name: employer.clone(),
                    cardinality: Cardinality::Functional,
                    value_type: ValueType::Node { kind: Some(org.clone()) },
                    description: "works for".into(),
                },
                works_at("acme", 0)?,
            ],
        ))
        .await?;
    // Revision 2: from t = 5 she works at Beta. The Acme version is closed and a trimmed copy [0, 5) is inserted.
    space.write(WriteBatch::new("example", vec![works_at("beta", 5)?])).await?;

    let ada_id = r1.ops[1].node.ok_or("no subject")?;
    let org_id = |key: &str| -> Result<_, Box<dyn std::error::Error>> {
        let lookup = NodeLookup::Key { kind: org.clone(), key: NodeKey::new(key)? };
        Ok(space.node(&lookup, TxView::Current)?.ok_or("no node")?.id)
    };
    let (acme, beta) = (org_id("acme")?, org_id("beta")?);
    let employer_in = |view: TemporalView| -> Result<Vec<FactObject>, silsila_core::SilsilaError> {
        let page = space.facts(&FactQuery {
            subject: Some(ada_id),
            predicate: Some(employer.clone()),
            object: None,
            view,
            limit: 10,
        })?;
        Ok(page.facts.into_iter().map(|f| f.body.object.clone()).collect())
    };

    // What is true at valid time 8, and at valid time 3?
    assert_eq!(employer_in(TemporalView::valid_at(EpochMs(8)))?, vec![FactObject::Node(beta)]);
    assert_eq!(employer_in(TemporalView::valid_at(EpochMs(3)))?, vec![FactObject::Node(acme)]);
    // What did revision 1 believe about valid time 8? Acme: the old answer is still reproducible.
    let as_of_1 = TemporalView::as_of_rev(Rev(1), ValidView::At(EpochMs(8)));
    assert_eq!(employer_in(as_of_1)?, vec![FactObject::Node(acme)]);
    // Every version ever written, with the revision that closed it.
    let history = space.history(ada_id, Some(&employer))?;
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].tx_to, Some(Rev(2)));

    // Personalised PageRank from Ada over the graph as it is at valid time 8.
    let ppr = space.ppr(&space.ppr_request(vec![(ada_id, 1.0)], TemporalView::valid_at(EpochMs(8))))?;
    assert_eq!(ppr.scores[0].0, ada_id);
    assert!(ppr.scores.iter().any(|(n, _)| *n == beta));
    assert!(ppr.scores.iter().all(|(n, _)| *n != acme), "Acme is not linked at t = 8");
    Ok(())
}
```

A host keeps one `Arc<Graph>`, resolves each namespace by name once with `create_namespace` (idempotent by name;
different attributes give `NamespaceConflict`) or `lookup_namespace`, and gets one `Arc<Space>` per namespace from
`Graph::space`, which loads it from the store on first use and caches it (`evict` drops the cache).

## Writing facts

A `WriteBatch` is one atomic revision: a `source_id` (stored on the revision), an optional `idempotency_key` and a
list of ops. Ops run in order against the arena plus everything planned earlier in the batch, so later ops see the
nodes, predicates, inserts and closes of earlier ones. Any op error aborts the whole batch
(`SilsilaError::Op { index, error }`) and nothing is written.

| op | meaning |
|---|---|
| `DefinePredicate` | Register a predicate. Repeating an identical definition is a no-op; any difference is `PredicateConflict`. |
| `EnsureNode` (or `NodeRef::Ensure`) | Create the node if its kind and key are new. `NodeRef::Key` must resolve; `NodeRef::Id` must be a node of this namespace (`UnknownNode`). |
| `Assert` | "subject predicate object holds over `valid`". Functional: other values inside `valid` are closed and their outside parts kept as `Trimmed` copies, including later-starting values. Multi: other values stay. A same-object version that touches `valid` is merged (`Merged`), or, when it already contains `valid`, left alone (same source and confidence) or replaced by a `Reaffirmed` copy. |
| `Correct` | Bounded correction over `valid`: the selected values are replaced by `with`, or removed when `with` is `None`. A functional predicate with a value needs `ObjectSelector::Any`. |
| `End` | The selected values stopped being true at `at`: history before `at` is kept as an `Ended` copy. |
| `Retract` / `RetractMatching` | The belief is withdrawn: the versions are closed with no remainder. |

The three ways to remove a value differ in what queries see:

| op | current view, valid time before the change | as of an earlier revision |
|---|---|---|
| `End { at }` | still visible for `t < at` | unchanged |
| `Correct { with: None }` over `[a, b)` | invisible inside `[a, b)`, visible outside | unchanged |
| `Retract` / `RetractMatching` | invisible at every valid time | unchanged |

`WriteResult` gives the revision, `changed` (a revision with row changes was appended), `deduplicated` (the key was
already committed: nothing was planned) and per op the resolved node, the versions closed and inserted, and `no_op`.
A batch with no row changes appends nothing, unless it has an idempotency key: then an empty revision records the
key, so a retry is recognised. Retry a failed write with the same key: if the first attempt had committed, the retry
returns `deduplicated: true`.

Writes to one namespace are serialised by an async lock. Reads never wait for I/O: the arena is read under a
`std::sync::RwLock` that a writer holds only while applying a committed revision in memory. The store checks
`rev == head + 1` atomically, so a second process writing to the same store (an admin tool) is detected; the engine
then catches up with `revisions_since` and plans again, up to `write_retries` times (`Contention` after that). A
store error with an unknown outcome marks the space for a resynchronisation before its next write.

## Reading: views and queries

Every read is synchronous and takes the arena read lock for one call. "Now" is always an argument; queries never
read a clock.

| method | returns |
|---|---|
| `facts(&FactQuery)` | Visible versions of a subject (optionally one predicate and one object) or of a node object, ordered by predicate, valid start, object, id. Needs a subject or a node object (`QueryTooBroad`). |
| `timeline(subject, tx, window)` | The valid-time timeline believed at `tx`, optionally only versions overlapping `window`. |
| `neighbours(&NeighbourQuery)` | Node-object facts out of and into a node: out-edges before in-edges, then predicate, other node, id. |
| `induced_facts(nodes, view, limit)` | Visible node-object facts with both ends in a node set. |
| `history(subject, predicate)` | Every version ever written, with the stored `tx_to`, in `(tx_from, id)` order. |
| `revision_changes(rev)` | What one revision appended: nodes, predicates, closes, inserts, and for a redaction the redacted rows. |
| `scan_versions` / `scan_nodes` | Every version (in `(tx_from, id)` order) or node (in `(created_rev, id)` order), paged by a cursor. |
| `node`, `predicate(s)`, `revision`, `rev_at_time`, `time_of_rev`, `head`, `stats` | Lookups and counts. |

Pages report the revision they were resolved at (`page.rev`); pass `TxView::AsOfRev(page.rev)` to later calls to read
one consistent state. `AsOfRev(r)` after the head is `RevisionInFuture`. Unknown ids give empty results, not errors.

## Personalised PageRank

`Space::ppr` scores nodes by their closeness to a set of seed nodes, over the graph of one view: visible nodes, and
visible facts whose object is a node (literal facts are not edges). It uses forward push in the style of
Andersen–Chung–Lang with a FIFO queue and a degree-scaled threshold, so its work depends on the neighbourhood of the
seeds, not on the graph size. `Space::ppr_request(seeds, view)` builds a request with the configured defaults:

| field | default | meaning |
|---|---|---|
| `alpha` | 0.5 | restart probability (damping = 1 − alpha), as HippoRAG uses |
| `epsilon` | 1e-4 | push threshold per unit of degree |
| `work_cap` | 10,000 | adjacency entries examined at most; `truncated` reports a stop by the cap |
| `direction` | `Both` | `Out` follows subject → object, `In` the reverse |
| `predicate_weights` | empty (1.0 each) | 0.0 excludes a predicate |
| `use_confidence` | true | multiply edge weights by fact confidence |
| `recency` | `None` | `Recency { now_ms, half_life_ms, min_factor }` halves an edge's weight per half-life since its last evidence, down to `min_factor` |
| `max_results` | 100 | at most 10,000 |

The result holds the scores (highest first, then by node id), `residual_total` (the exact L1 distance to the true
PPR vector), `mass_settled`, `pushes`, `work`, `truncated`, the seeds that are unknown at the view, and the resolved
revision. A useful consequence of the error bound: if a node's true score exceeds another's by more than
`residual_total`, the push ranks it higher too. In an as-of view (`AsOfRev(r)`, `AsOfTime`) the push reads and counts
only versions written at or before `r`, so the same request gives the same result, `work` included, however many
revisions follow (spec 03 D-03-26). `ppr_reference` computes the same vector by power iteration; it is
the test oracle and suits offline work, not the interactive path.

## Redaction

Redaction removes stored content without breaking history, for example a secret written into a fact by mistake. It is
not an op: only `Space::redact_version(version, ticket)` and its general form `Space::redact(RedactRequest)` can do
it, so a normal write never redacts. The host decides who may call them. The engine never receives the sensitive
value: the host names the versions (found, for example, with `scan_versions`) and nodes, and the engine replaces the
whole content of the selected fields with the ticket's marker.

| field | replaced by |
|---|---|
| text object | the marker |
| `Int` / `Float` / `Bool` / `Time` object | `0`, `0.0`, `false`, epoch 0 (the mark says it is a placeholder) |
| node object | not replaced (redact the node's key instead) |
| `provenance.source_id`, selected attribute values | the marker |
| node key | `"<marker>:<node id>"`; the old key no longer resolves, and a later `Ensure` with it creates a new node |

`redact_version` uses `Expand::SameObject`: it also covers every unredacted version of the same subject and
predicate with the same object, in any transaction state, because trims, ends, merges and reaffirmations copy the
object and provenance. The redaction is one revision of kind `Redaction { ticket_id, reason }`; identities,
intervals, transaction revisions, confidence and evidence stay, and so does visibility. A redaction is final; a
redacted object matches no selector and never merges with another version. Copies made later (`Trimmed`, `Ended`)
keep the marker and the mark.

## Storage, the contract and the codec

`GraphStore` is the storage trait (`async_trait`, so the engine can hold `Arc<dyn GraphStore>`): namespace creation
and lookup, `head`, `append_revision` and `redact` (atomic, with an idempotency check and a compare-and-set on the
head), `load_namespace` (a consistent snapshot) and `revisions_since` (the batches after a revision, with content
redacted by later revisions already redacted). `MemGraphStore` implements it in memory with the same checks as the
PostgreSQL store; hosts use it in their own fast tests.

A store implementation proves itself with the contract (feature `testkit`):

```rust,ignore
silsila_core::assert_graph_store_contract!(my_store, async {
    silsila_core::testkit::ContractEnv {
        store: std::sync::Arc::new(MyStore::open_for_tests().await),
        nonce: "run1".into(), // namespaces are named ct-<case>-<nonce>, so cases can share one database
    }
});
```

It expands to one `#[tokio::test]` per case of [spec 03 §8.1](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md#81-contract-macro):
idempotent create, sequences and round trips, compare-and-set conflicts, idempotency keys, monotone time, closing
only current versions, referential closure, `revisions_since`, empty revisions, isolation, a 5,000-row atomic batch
and the redaction rules. The factory may also yield `Option<ContractEnv>`; `None` skips the case (for an unconfigured
integration database).

`silsila_core::codec` is the byte encoding `silsila-redb` stores ([spec 03 §10.2](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md#102-value-codec-silsila_corecodec)):
`encode` and `decode` for `NamespaceRecord`, `RevisionInfo`, `PredicateDef`, `NodeRecord` and `FactVersionBody`.
The encoding is canonical (the same value always gives the same bytes) and decoding rejects anything else with
`StoreError::Corrupt`.

## Configuration and limits

`SilsilaConfig` is passed in by the host; silsila reads no files and no environment.

| field | default | note |
|---|---|---|
| `max_ops_per_batch` | 10,000 | can only be lowered |
| `max_text_literal_bytes` | 16,384 | can only be lowered |
| `max_query_limit` | 10,000 | can only be lowered |
| `write_retries` | 3 | append attempts before `Contention` |
| `ppr_defaults` | see above | alpha, epsilon, work cap, direction, max results |

Fixed limits (`silsila_core::limits`): 1,024 PPR seeds, 1,024 versions and 1,024 nodes listed per redaction and
10,000 targets after expansion, 256-byte source ids and idempotency keys, provenance of at most 32 attributes (keys
1–64 bytes, values up to 1,024 bytes). Error messages carry ids, predicate names and op indexes only, never literal
values, node keys, provenance values or redaction reasons.

## Testing your code

With the `testkit` feature (enable it only in `[dev-dependencies]`; `cargo xtask dag` rejects it elsewhere):

- `SimulatedClock::new(start_ms)` and `SeqIdGen::new()` make writes, times and ids deterministic;
- `MemGraphStore::inject_once(Fault::FailBeforeCommit | FailAfterCommit | Conflict)` fails the next append or
  redaction, to test your retry and idempotency handling;
- `testkit::fixture::synthetic(&FixtureSpec { .. })` generates write batches of a reproducible synthetic graph
  (preferential-attachment edges, literal facts, later ends and corrections);
- `testkit::SplitMix64` is the seedable generator behind it.

## Benchmarks

`benches/silsila.rs` times the workloads of [spec 03 §13](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md#13-benchmarks-targets-not-guarantees)
on the 100,000-node / 500,000-edge fixture:

```sh
cargo bench -p silsila-core --features testkit --bench silsila -- --machine "<machine>"   # full fixture
cargo bench -p silsila-core --features testkit --bench silsila -- 10                      # 10 % of it
```

The binary prints a Markdown section with p50, p95 and the target of each benchmark. A full-fixture run also
appends that section to [docs/bench/silsila.md](../../docs/bench/silsila.md), where every measurement is recorded
with the machine named (decision D-03-25); `--record` appends a smaller run too. The targets (PPR push p95 ≤ 20 ms,
one subject and predicate at `Current` p95 ≤ 50 µs, 100 asserts p95 ≤ 5 ms on the dev machine) are targets to
confirm, not guarantees. A slow-tier test runs every workload once at 1 % so the bench code keeps working.

## Limitations

- One writer process per store is expected; several are correct (compare-and-set) but not fast.
- The whole namespace lives in memory once loaded; loading rebuilds the arena from the store.
- No entity resolution, no content search, no deletion; predicates cannot change their cardinality or value type.

## Working on this crate

Read [spec 03](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and
[CONTRIBUTING.md](../../CONTRIBUTING.md). The developer guide chapter [silsila.md](../../docs/developer-guide/silsila.md)
explains the design.

- Fast tier: `cargo nextest run -p silsila-core --lib`. It holds the full-grid oracle property test (an as-of
  read at every revision and valid cell against a naive oracle), the redaction property test against a twin engine,
  the contract on `MemGraphStore`, the PPR bounds against the power-iteration reference on random graphs, and the
  codec round trips.
- Slow tier: `cargo nextest run -p silsila-core --lib --profile slow` (10,000 grid cases on a bigger domain, 2,000
  redaction cases, PPR and `verify_history` on the full fixture, the bench smoke).
- Coverage: the fast tier alone must cover at least 95 % of the lines (spec 11 §6.1, `Fast95`).
