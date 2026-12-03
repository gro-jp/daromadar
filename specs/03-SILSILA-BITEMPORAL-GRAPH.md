# 03 — silsila Bi-Temporal Graph Engine

`silsila` is a standalone, permissively licensed (`MIT OR Apache-2.0`) Rust engine that stores facts about entities on
two independent time axes: valid time (when a fact was true in the world) and transaction time (which revision of the
store believed it). It answers "what is true now", "what was true at t", "what did we believe at revision r about time
t", and runs Personalized PageRank (local forward push) over any such view. This spec covers `silsila-core`,
`silsila-pg` and `silsila-redb`; how daromadar composes silsila with vectors, notes and context packing is spec 15.

## 1. Scope, crates and boundaries

| crate | kind | contents | normal (non-dev) dependencies |
|---|---|---|---|
| `silsila-core` | core | data model, validation, write planner, ticketed redaction (§4.8), in-memory arena, temporal queries, forward-push PPR + power-iteration reference, `GraphStore` trait, `MemGraphStore`, value codec, `testkit` (feature), `assert_graph_store_contract!` | `serde` (feature `serde`, default on), `thiserror`, `uuid` (`serde`; `v7` only for the `system` module), `async-trait`, `tokio` (feature `sync` only) |
| `silsila-pg` | adapter | `PgGraphStore: GraphStore` on PostgreSQL schema `silsila`; `migrate`, `check_schema`, `rewrite_redacted_tables` (§9.3) | `silsila-core`, `sqlx` (postgres, tokio runtime, rustls via `ring`, `uuid`, `json`), `serde_json`, `async-trait` |
| `silsila-redb` | adapter | `RedbGraphStore: GraphStore` on one redb file (or redb's in-memory backend) | `silsila-core`, `redb`, `async-trait`, `tokio` (feature `rt` for `spawn_blocking`) |

Rules (spec 00 enforces them with `cargo xtask dag`):
- No silsila crate depends on `zaamin-*`, `nuqta-*`, `tijori-*` or `daromadar-*`. silsila has no notion of runs,
  workspaces, actors, taint or trust levels. Provenance is generic: a `source_id: String` and opaque string attributes
  that a host fills (spec 15 puts its trust label and run id there).
- `silsila-core` performs no I/O. It never calls `SystemTime::now`, `Instant::now` or `Uuid::now_v7` outside the module
  `silsila_core::system` (`SystemClock`, `UuidV7Gen`, each with `#[allow(clippy::disallowed_methods)]`).
- Every crate root has `#![forbid(unsafe_code)]`. Versions come from the workspace (`workspace = true`); spec 00 holds
  the verified dependency lines.
- `testkit` is a test-only feature. It holds the contract macro, the fixture generator and `MemGraphStore` fault
  injection (`Fault`, `inject_once`, all under `cfg(any(test, feature = "testkit"))`). Only dev-dependency edges may
  enable it; spec 00 rule R8 rejects a normal or build edge that enables `testkit`, as it does for the other test
  feature names. `MemGraphStore` itself is not behind the feature, because hosts use it in their own fast tests.
- `petgraph` is NOT used (decision D-03-1): the arena needs versioned edges, literal objects, temporal filtering and a
  canonical iteration order that is stable across reloads; a plain index arena gives all of that without a graph crate,
  and it removes the risk of someone enabling petgraph's `dot_parser` feature, which pulls GPL-2.0-or-later
  `dot-parser` [research: deps Q2-license-sweep]. `arc-swap` is not used either (§6.2).

Prior art read, not depended on: Graphiti (Apache-2.0, Python) mutates the contradicted old edge in place, setting
`invalid_at` and `expired_at`, and its search does not exclude expired edges by default [research: priorart C1];
SQL:2011-style system versioning, XTDB and Datomic close the old version in system time and keep it, and reproducible
as-of needs a commit-ordered basis [research: priorart C2]; young Rust crates `grit-core` + `nacre-core` (a Graphiti
port), `minigraf`, `aletheiadb`, `kremory` exist but are 2026-vintage with very few downloads, and `raphtory` is
GPL-3.0 [research: priorart C4].

## 2. Concepts and invariants

| term | meaning |
|---|---|
| namespace | one independent graph. Every node, predicate, fact version and revision belongs to exactly one namespace. There is no API that reads or writes across namespaces; isolation holds by construction (separate arenas, composite keys in storage). A namespace is addressed by its `NamespaceName`, which the host chooses, and by its `NamespaceId`, which the engine generates in `Graph::create_namespace`. A host cannot supply its own id. |
| node | an entity with an immutable identity: `kind` + canonical `key` (unique per namespace) and a `NodeId`. Nodes are never deleted. Everything mutable about a node (name, summary, any attribute) is a fact with a literal object, so it is versioned like any fact. |
| predicate | a named relation registered per namespace with a cardinality (`Functional` or `Multi`) and a value type. Immutable once defined. |
| fact version | one row: subject node, predicate, object (node or typed literal), valid interval `[valid_from, valid_to)`, transaction interval `[tx_from_rev, tx_to_rev)`, confidence, evidence counter, provenance. |
| revision | the unit of commit. Revisions are numbered `1, 2, 3, …` per namespace with no gaps, in commit order; revision 0 is the empty namespace. Each revision has a `committed_at_ms` timestamp, non-decreasing in revision order. |
| current | a version with `tx_to_rev = None`, i.e. believed by the head revision. |
| redaction | a revision of kind `Redaction` that replaces stored content (a literal object, provenance values, a node key) with a marker, under a host ticket (§4.8). It changes no identity, interval or visibility. |

Invariants (each is a test oracle in §Tests; numbering is stable for cross-spec reference):
- **SIL-1 Append-only.** A fact version, node, predicate or revision row is never deleted. Exactly two in-place writes
  exist in the whole engine: (a) closing a fact version, where `tx_to_rev` goes from `None` to `Some(r)` exactly once
  with `r > tx_from_rev`; (b) a ticketed redaction (§4.8), which replaces the content fields of a fact version or the
  key of a node exactly once and records the redaction revision on the row. Every other field of every row is
  immutable after insert [research: priorart C2].
- **SIL-2 Commit-ordered basis.** Revisions are allocated under the namespace write serialisation and committed in
  allocation order; `rev` is gapless; `committed_at_ms(r) ≤ committed_at_ms(r+1)`. Transaction-time queries use
  revisions, never wall-clock comparisons; time → revision is a lookup (§5.2) [research: priorart C2].
- **SIL-3 Half-open intervals.** Both axes are half-open: `valid_from ≤ t < valid_to` and `tx_from ≤ r < tx_to`, with
  `None` meaning +∞. Empty intervals never exist (`valid_to > valid_from`, `tx_to > tx_from`).
- **SIL-4 Functional disjointness.** For a `Functional` predicate, at every revision r and every valid instant t, at most
  one version of `(subject, predicate)` is visible.
- **SIL-5 Same-object separation.** At every revision r, the visible versions of one `(subject, predicate, object)` have
  pairwise disjoint and non-adjacent valid intervals (no duplicate current versions; touching intervals are merged).
  Object identity follows `same_object` (§4.3): a version whose object was redacted equals no other version.
- **SIL-6 Reproducibility.** The answer to any query at `AsOfRev(r)` never changes after revision r is committed, no
  matter what later revisions do, with one exception: content redacted by a later revision reads as its marker at
  every revision (SIL-9). Which versions and nodes are visible, and their ids, intervals, confidence and evidence,
  never change. View-scoped reads report the transaction end as believed at the resolved revision: every
  `FactVersion` returned by `facts`, `timeline`, `neighbours` (in `Edge.fact`) and `induced_facts` carries
  `tx_to = None`, because a version visible at r has `r < tx_to` by definition. The stored close revision is reported
  only by the unscoped reads `history`, `scan_versions` and `revision_changes`. They are not `TemporalView` queries and
  are outside SIL-6.
- **SIL-7 Referential closure.** A version's subject, object node and predicate exist in the same namespace and were
  created at or before the version's `tx_from_rev`.
- **SIL-8 Determinism.** Given the same store contents, every query and PPR call returns bit-identical results, whether
  the arena was built by live writes or by loading from any `GraphStore`.
- **SIL-9 Redaction.** A redaction revision changes only content fields (the literal object value, `source_id`,
  selected provenance attribute values, a node key) and the redaction mark. For every view, the set of visible version
  ids and node ids is the same with or without the redaction at every revision before the first later write that
  names redacted content, and at every revision if no such write follows. A write names redacted content when an op
  on a `(subject, predicate)` that holds a redacted version uses a replaced value or the marker as its object,
  selector value or `source_id`, or when an op uses a replaced node key or a `<marker>:<node id>` key. Such a write
  plans against the replacement, not the old value: a redacted object equals nothing (D-03-17) and the old key no
  longer resolves (§4.8), so it may create versions or nodes that an engine without the redaction would not
  (D-03-27). After revision k redacts content, no read API, no `revisions_since` batch and no `load_namespace`
  snapshot returns that content, for any revision. Versions copied later from a redacted version (`Trimmed`, `Ended`
  remainders) carry the marker and the mark.

## 3. Data model (`silsila-core::model`)

```rust
#![forbid(unsafe_code)]
use std::collections::BTreeMap;

/// Milliseconds since the Unix epoch. Valid time and timestamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EpochMs(pub i64);

/// Commit-ordered revision number within one namespace. 0 = empty namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rev(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)] pub struct NamespaceId(pub uuid::Uuid);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)] pub struct NodeId(pub uuid::Uuid);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)] pub struct FactVersionId(pub uuid::Uuid);

/// Validated names. Constructors return SilsilaError::InvalidName.
pub struct NamespaceName(String);   // ^[a-z0-9][a-z0-9_.:-]{0,127}$  ('/' is not allowed; hosts use '.' or ':')
pub struct PredicateName(String);   // ^[a-z][a-z0-9_.:-]{0,127}$
pub struct NodeKind(String);        // ^[A-Za-z][A-Za-z0-9_.:-]{0,63}$
pub struct NodeKey(String);         // 1..=512 bytes UTF-8, no control chars; host normalises (case, whitespace)

/// Valid-time interval [from, to). to = None means +infinity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Interval { pub from: EpochMs, pub to: Option<EpochMs> }
impl Interval {
    pub fn new(from: EpochMs, to: Option<EpochMs>) -> Result<Self, SilsilaError>; // to > from else InvalidInterval
    pub fn since(from: EpochMs) -> Self;                       // [from, +inf)
    pub fn contains(&self, t: EpochMs) -> bool;               // from <= t && to.map_or(true, |u| t < u)
    pub fn overlaps(&self, o: &Interval) -> bool;             // non-empty intersection
    pub fn touches(&self, o: &Interval) -> bool;              // overlaps || self.to == Some(o.from) || o.to == Some(self.from)
    pub fn contains_interval(&self, o: &Interval) -> bool;
    pub fn hull(&self, o: &Interval) -> Interval;             // smallest interval covering both
    /// Parts of self outside `cut`: (left = [self.from, cut.from) if non-empty, right = [cut.to, self.to) if non-empty).
    pub fn minus(&self, cut: &Interval) -> (Option<Interval>, Option<Interval>);
}

/// Finite f64; -0.0 normalised to 0.0; Eq/Ord via total_cmp. NaN and ±inf rejected (InvalidLiteral).
#[derive(Debug, Clone, Copy)] pub struct F64(f64);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Literal { Bool(bool), Int(i64), Float(F64), Text(String), Time(EpochMs) }

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FactObject { Node(NodeId), Literal(Literal) }    // Ord: Node < Literal, then by value

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cardinality { Functional, Multi }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueType { Node { kind: Option<NodeKind> }, Bool, Int, Float, Text, Time }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PredicateDef {
    pub name: PredicateName,
    pub cardinality: Cardinality,
    pub value_type: ValueType,
    pub description: String,        // <= 1024 bytes, informational
    pub defined_rev: Rev,           // set by the engine
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRecord {
    pub id: NodeId, pub kind: NodeKind,
    pub key: NodeKey,                 // after a node redaction: "<marker>:<node id>" (§4.8)
    pub created_rev: Rev,
    pub redacted_rev: Option<Rev>,    // Some(k): the key was replaced by redaction revision k
}

/// Generic provenance. silsila never interprets attributes.
/// Limits are checked on every write: violation -> OpError::TooLarge { field: "provenance" }.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Provenance {
    pub source_id: String,                       // 1..=256 bytes, e.g. a host event id
    pub attributes: BTreeMap<String, String>,    // <= 32 entries, key 1..=64 bytes, value <= 1024 bytes
}

/// Which content of a fact version a redaction replaced. Present only on redacted versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactionMark {
    pub rev: Rev,                     // the Redaction revision that replaced the content
    pub object: bool,                 // literal object replaced by its placeholder (§4.8)
    pub source_id: bool,              // provenance.source_id replaced by the marker
    pub attribute_keys: Vec<String>,  // sorted; provenance attribute keys whose values were replaced
}

/// Confidence in [0, 1], finite. Default 1.0.
#[derive(Debug, Clone, Copy, PartialEq)] pub struct Confidence(f32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionCause {
    Asserted,    // new value from Assert
    Corrected,   // new value from Correct
    Reaffirmed,  // same object + interval, new evidence or confidence
    Merged,      // same object, union of touching/overlapping versions plus the new assertion
    Trimmed,     // remainder of a version cut by Assert/Correct
    Ended,       // remainder of a version cut by End
}

/// Immutable part of a fact version.
#[derive(Debug, Clone, PartialEq)]
pub struct FactVersionBody {
    pub id: FactVersionId,
    pub subject: NodeId,
    pub predicate: PredicateName,
    pub object: FactObject,
    pub valid: Interval,
    pub tx_from: Rev,
    pub confidence: Confidence,
    pub evidence_count: u32,       // >= 1
    pub evidence_at_ms: EpochMs,   // committed_at of the revision that last supplied evidence; inherited by remainders
    pub cause: VersionCause,
    pub prior: Option<FactVersionId>, // version this one was derived from (Trimmed/Ended/Reaffirmed/Merged)
    pub provenance: Provenance,
    pub redaction: Option<RedactionMark>, // None unless redacted (§4.8); copied into Trimmed/Ended remainders
}

/// Shared body + close field. View-scoped reads (§5.3) return it with `tx_to` projected to `None`. `history`,
/// `scan_versions` and `revision_changes` return the stored value. A redaction swaps the shared body (§6.3).
#[derive(Debug, Clone, PartialEq)]
pub struct FactVersion { pub body: std::sync::Arc<FactVersionBody>, pub tx_to: Option<Rev> }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevisionKind {
    Write,                                        // produced by Space::write (§4)
    Redaction { ticket_id: String, reason: String }, // produced by Space::redact (§4.8)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionInfo {
    pub rev: Rev,
    pub committed_at_ms: EpochMs,
    pub kind: RevisionKind,
    pub source_id: String,
    pub idempotency_key: Option<String>,          // <= 256 bytes
    pub attributes: BTreeMap<String, String>,     // opaque, host-defined
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceRecord {
    pub id: NamespaceId,
    pub name: NamespaceName,
    pub created_at_ms: EpochMs,
    pub attributes: BTreeMap<String, String>,     // immutable, opaque
}

pub trait Clock: Send + Sync { fn now_ms(&self) -> i64; }
pub trait IdGen: Send + Sync { fn new_uuid(&self) -> uuid::Uuid; }
```

Limits (constants in `silsila_core::limits`, overridable through `SilsilaConfig` only downward): text literal ≤ 16,384
bytes; ops per batch ≤ 10,000; query `limit` ≤ 10,000; PPR seeds ≤ 1,024; redaction targets ≤ 1,024 per request and
≤ 10,000 after expansion. Error messages carry ids, predicate names and op indexes only, never literal values, node
keys, provenance values or redaction reasons (a host may store sensitive text there).

Only these fields can be redacted (§4.8): a fact version's literal object, its `provenance.source_id`, its provenance
attribute values, and a node's `key`. Revision `source_id`, `idempotency_key` and `attributes`, predicate
descriptions, node kinds and namespace attributes cannot be redacted. They are labels: hosts must not put content
there.

Value-type check on every write: `Node{kind: Some(k)}` requires the object node's kind to equal `k`; literal variants
must match exactly (`Int` does not accept `Float`). Mismatch → `OpError::ValueTypeMismatch`.

## 4. Write operations

### 4.1 Batch and operation types

```rust
pub struct WriteBatch {
    pub source_id: String,                         // who/what is writing (stored on the revision)
    pub idempotency_key: Option<String>,           // batch-level dedupe, unique per namespace
    pub attributes: BTreeMap<String, String>,      // stored on the revision
    pub ops: Vec<Op>,
}

pub enum NodeRef {
    Id(NodeId),
    Key { kind: NodeKind, key: NodeKey },          // must exist (or be created earlier in this batch)
    Ensure { kind: NodeKind, key: NodeKey },       // create if missing (same as an EnsureNode op)
}

pub enum ObjectSelector { Any, Exactly(FactObjectRef) }
pub enum FactObjectRef { Node(NodeRef), Literal(Literal) }

pub struct NewValue { pub object: FactObjectRef, pub confidence: Confidence, pub provenance: Provenance }

pub enum Op {
    DefinePredicate { name: PredicateName, cardinality: Cardinality, value_type: ValueType, description: String },
    EnsureNode { kind: NodeKind, key: NodeKey },
    /// "subject predicate object holds over `valid`" (belief added).
    Assert { subject: NodeRef, predicate: PredicateName, value: NewValue, valid: Interval },
    /// Bounded correction: over `valid`, the matching values are replaced by `with` (or removed if None).
    Correct { subject: NodeRef, predicate: PredicateName, replace: ObjectSelector,
              with: Option<NewValue>, valid: Interval },
    /// Validity ended: the matching value(s) stopped being true at `at` (history before `at` is kept).
    End { subject: NodeRef, predicate: PredicateName, object: ObjectSelector, at: EpochMs },
    /// Belief withdrawn: these versions should never have been believed. Closes them with no remainder.
    Retract { versions: Vec<FactVersionId> },
    /// Belief withdrawn for every current version of (subject, predicate[, object]) over all valid time.
    RetractMatching { subject: NodeRef, predicate: PredicateName, object: ObjectSelector },
}

pub struct WriteResult {
    pub rev: Rev,                 // new revision, or the existing head if nothing changed, or the original rev on dedupe
    pub changed: bool,            // a revision with at least one row change was appended
    pub deduplicated: bool,       // idempotency_key already committed; no planning was done
    pub ops: Vec<OpOutcome>,      // empty when deduplicated
}

pub struct OpOutcome {
    pub node: Option<NodeId>,                 // EnsureNode / resolved subject
    pub closed: Vec<FactVersionId>,           // sorted
    pub inserted: Vec<FactVersionId>,         // sorted
    pub no_op: bool,
}
```

The difference between the three removal operations is visible in queries and is the point of the design:

| operation | meaning | current view, valid time before the change | `AsOfRev(earlier)` view |
|---|---|---|---|
| `End{at}` | stopped being true at `at` | still visible for `t < at` | unchanged |
| `Correct{with: None}` over `[a,b)` | was not true during `[a,b)` | invisible inside `[a,b)`, visible outside | unchanged |
| `Retract` / `RetractMatching` | never should have been believed | invisible at every valid time | unchanged |

### 4.2 Batch execution model

1. **Dedupe.** If `idempotency_key` is `Some(k)` and the arena's key index has `k` → return
   `WriteResult{rev: original, deduplicated: true, changed: false, ops: []}` without planning.
2. **Batch time.** `t = max(clock.now_ms(), committed_at_ms(head))`; `rev = head + 1`. Every inserted version gets
   `tx_from = rev`; versions carrying new evidence get `evidence_at_ms = t`.
3. **Plan sequentially.** Ops run in order against an overlay of the arena (base state + changes planned so far in this
   batch). Later ops see earlier ops' nodes, predicates, inserts and closes. Any op error aborts the whole batch:
   `SilsilaError::Op{ index, error }`; nothing is appended.
4. **Self-cancellation.** If an op closes a version that was inserted earlier in the same batch, that insert is removed
   from the batch instead of being closed (it would have the empty transaction interval `[rev, rev)`, which SIL-3
   forbids). Any later insert whose `prior` pointed at the removed version takes the removed version's `prior`.
5. **Canonicalise.** Inserts sorted by `FactVersionId`, closes sorted by `FactVersionId`, new nodes by `NodeId`, new
   predicates by name.
6. **Empty batches.** If the plan has no row changes: with no idempotency key → return
   `WriteResult{rev: head, changed: false}` and append nothing; with a key → append a revision row with no other rows
   (so a retry of the same key is recognised).
7. **Commit** (§4.5), then **apply** to the arena (§6.3).

### 4.3 The overwrite primitive

`Assert` and `Correct` are both defined by one primitive. `cur(s,p)` is the current versions of `(s,p)` in the overlay.

```
overwrite(s, p, sel, I, new: Option<NewValue>, cause_new):
  o = new.map(|n| resolve(n.object))
  // 1. victims: other values inside I
  victims = { v in cur(s,p) : matches(sel, v) && v.valid.overlaps(I) && !(o.is_some() && same_object(v, o)) }
  for v in victims (sorted by version id):
      close(v)
      (left, right) = v.valid.minus(I)
      for part in [left, right] if Some:
          insert(copy_of(v) with valid = part, cause = Trimmed, prior = v.id,
                 tx_from = rev, id = new id)           // confidence, evidence, evidence_at, provenance,
                                                        // redaction mark kept
  // 2. the new value
  if let Some(n) = new:
      S = { v in cur(s,p) : same_object(v, o) && v.valid.touches(I) }   // after step 1
      if S == {V} && V.valid.contains_interval(I):
          if n.provenance.source_id == V.provenance.source_id && n.confidence == V.confidence:
              no-op
          else:
              close(V)
              insert(V with id = new, cause = Reaffirmed, prior = V.id, confidence = n.confidence,
                     provenance = n.provenance, evidence_at_ms = t,
                     evidence_count = V.evidence_count + (source_id differs ? 1 : 0))
      else if S is empty:
          insert(new version: valid = I, cause = cause_new, prior = None, evidence_count = 1, evidence_at_ms = t)
      else:
          U = hull(I, every v.valid in S)
          close every v in S
          insert(new version: valid = U, cause = Merged, prior = (v in S with smallest valid.from).id,
                 evidence_count = 1 + sum(v.evidence_count for v in S), confidence = n.confidence,
                 provenance = n.provenance, evidence_at_ms = t)
```

`matches(Any, _) = true`; `matches(Exactly(x), v) = same_object(v, resolve(x))`;
`same_object(v, o) = v.object == o && !v.redaction.as_ref().map_or(false, |m| m.object)`. A version whose object was
redacted therefore matches no selector except `Any`, is never merged or reaffirmed, and is never equal to another
redacted version, even when both hold the same placeholder. The `object` filter of `FactQuery` uses `same_object` too.
A new value built from a `NewValue` never carries a redaction mark; only copies (`Trimmed`, `Ended`) inherit one.

Why SIL-4 and SIL-5 hold after `overwrite`: step 1 removes every other value from `I` (functional case, §4.4) and keeps
remainders, which are sub-intervals of versions that were already separated; step 2 merges every same-object version
touching `I`, so the result is separated; `U \ I` was covered by same-object versions, so no other value is current
there.

### 4.4 Rules per operation

| op | rule |
|---|---|
| `DefinePredicate` | New name → insert with `defined_rev = rev`. Existing name with identical cardinality, value type and description → no-op. Any difference → `OpError::PredicateConflict` (predicates are immutable; use a new name to change semantics). |
| `EnsureNode` / `NodeRef::Ensure` | Existing `(kind, key)` → that node (no-op). Else insert `NodeRecord{id: ids.new_uuid(), created_rev: rev}`. `NodeRef::Key` that does not resolve → `OpError::UnknownNode`. `NodeRef::Id` of a node not in this namespace → `OpError::UnknownNode` (namespace isolation). |
| `Assert`, Functional | `overwrite(s, p, Any, valid, Some(value), Asserted)`: overlapping current versions with a different object are closed and their parts outside `valid` re-inserted as `Trimmed`; then the same-object rule. A later-starting (future-dated) version of another value that overlaps `valid` is also replaced inside `valid`. To assert a value only until a known change, pass a bounded `valid`. |
| `Assert`, Multi | `overwrite(s, p, Exactly(value.object), valid, Some(value), Asserted)`; step 1 has no victims (its only candidates have the same object), so only the same-object rule applies. Other values coexist. |
| `Correct`, `with: Some(n)` | Functional: `replace` must be `Any`, else `OpError::SelectorNotAllowed` (replacing one value while another stays current would break SIL-4). Then `overwrite(s, p, Any, valid, Some(n), Corrected)`. Multi: `overwrite(s, p, replace, valid, Some(n), Corrected)`. |
| `Correct`, `with: None` | `overwrite(s, p, replace, valid, None, _)`: matching versions are removed inside `valid` only; outside parts are re-inserted as `Trimmed`. |
| `End` | For each current version `v` of `(s,p)` with `matches(object, v)` and `v.valid.contains(at)`: close `v`; if `v.valid.from < at` insert `v` with `valid = [v.valid.from, at)`, `cause = Ended`, `prior = v.id` (confidence, evidence, provenance and redaction mark kept). Versions starting after `at` are untouched. No matching version → no-op (so a repeated `End` is idempotent). |
| `Retract` | Each id must exist in this namespace (else `OpError::UnknownVersion`). Current → close, no remainder. Already closed → no-op. |
| `RetractMatching` | Close every current version of `(s,p)` with `matches(object, ·)`, all valid time, no remainders. None → no-op. |

Subject must resolve to a node; `predicate` must be defined (`OpError::UnknownPredicate`); object must satisfy the value
type; `valid` comes from `Interval::new` and is never empty.

### 4.5 Worked examples

Example A (the case that the Gemini rule gets wrong [consult: codex Q6]). Functional predicate `employer`.
Rev 1: `Assert(p, employer, A, [0, ∞))`. Rev 10: `Assert(p, employer, B, [5, ∞))`.

| version | object | valid | tx | cause | prior |
|---|---|---|---|---|---|
| v1 | A | [0, ∞) | [1, 10) | Asserted | – |
| v2 | A | [0, 5) | [10, ∞) | Trimmed | v1 |
| v3 | B | [5, ∞) | [10, ∞) | Asserted | – |

| query | answer | Gemini draft rule |
|---|---|---|
| `AsOfRev(2)`, valid 8 | A (v1) | nothing (v1 was rewritten) |
| `Current`, valid 3 | A (v2) | nothing (v1 invalidated) |
| `Current`, valid 8 | B (v3) | B |

Example B (bounded correction). Rev 1: `Assert(s, p, A, [0, ∞))`. Rev 2: `Correct(s, p, Any, with B, [3, 6))`.
Result: v1 closed at 2; v2 `A [0,3)` Trimmed; v3 `A [6,∞)` Trimmed; v4 `B [3,6)` Corrected. Valid 4 → B; valid 7 → A;
`AsOfRev(1)` valid 4 → A.

Example C (end vs retract). Rev 1: `Assert(s, p, A, [0, ∞))`. Rev 2: `End(s, p, Exactly(A), at 7)` → v2 `A [0,7)` Ended;
valid 3 → A, valid 8 → nothing. Alternative rev 2: `Retract([v1])` → valid 3 → nothing at `Current`, A at `AsOfRev(1)`.

Example D (re-assertion). Rev 1: `Assert(s, p, A, [0, ∞), source "e1", conf 0.8)`. Then:
same source and confidence → no-op, no revision; source "e2", conf 0.9 → rev 2: v1 closed, v2 Reaffirmed
`[0, ∞)`, evidence 2, conf 0.9, provenance e2, prior v1; `Assert(s, p, A, [−5, 2))` → Merged `[−5, ∞)`.

### 4.6 Idempotency and evidence

- Batch level: a committed `idempotency_key` is never applied twice (arena key index + unique constraint in every
  store). A host that retries a failed write must reuse the key.
- Op level: `EnsureNode`, identical `DefinePredicate`, re-`End`, re-`Retract`, and a contained re-assertion with the same
  `source_id` and confidence are no-ops. A contained re-assertion from a different source or with a different confidence
  creates a revision (`Reaffirmed`) that changes no visible (valid × revision) answer except the version's confidence,
  provenance, evidence count and `evidence_at_ms`.
- `evidence_count` counts assertions folded into a version. It is a heuristic counter, not a set of sources; the full
  list of sources is the `prior` chain plus each revision's `source_id`.

### 4.7 Concurrency and the commit protocol

Writes to the same `(namespace, subject, predicate)` must be serialised, because every rule in §4.4 reads the current
versions it replaces. v1 serialises all writes per namespace (a superset of that requirement; one daemon process per
user, brief §1) [consult: codex Q7]:

```
Space::write(batch):
  let _w = self.writer.lock().await;          // tokio::sync::Mutex<()>, one per namespace
  if self.needs_resync { self.catch_up().await? }
  for attempt in 0..cfg.write_retries (default 3):
      let plan = { let a = self.arena.read(); plan(&a, &batch, clock, ids)? };   // no lock held across await
      match store.append_revision(&plan.batch).await {
          Ok(AppendOutcome::Appended)        => { self.arena.write().apply(&plan.batch)?; return Ok(plan.result) }
          Ok(AppendOutcome::Duplicate{rev})  => { self.catch_up().await?; return Ok(dedup(rev)) }
          Err(StoreError::RevisionConflict{..}) => { self.catch_up().await?; continue }   // another process wrote
          Err(e) => { self.needs_resync = true; return Err(e.into()) }    // outcome unknown: resync before next write
      }
  Err(SilsilaError::Contention)
catch_up(): loop { batches = store.revisions_since(ns, head, 256).await?; if empty break; apply each in order }
```

- Readers never wait for I/O: the arena lock is held only while planning (read) and applying (write), both in memory.
- A store error after an unknown outcome (for example, the connection dropped during COMMIT) leaves the arena behind
  or in step; `catch_up` reconciles before the next write, and the caller's retry with the same idempotency key returns
  `deduplicated: true` if the first attempt had committed.
- The store checks `rev == head + 1` atomically (compare-and-set), so a second process (an admin CLI against the same
  database) cannot interleave silently.

### 4.8 Redaction (ticketed, admin path)

A host can store sensitive text by mistake, in a text literal, in provenance or in a node key, and must be able to
remove it without breaking history. Redaction is the only way to remove stored content. It is a separate API, not an
`Op`, so `Space::write` can never redact. The engine has no notion of actors. The host makes it admin-only by
deciding who may call it: spec 15 calls it only from its purge procedure, with a ticket created after owner
re-authentication. The engine never sees the sensitive value. The host names the versions and nodes to redact, and the
engine replaces the WHOLE content of the selected fields with a marker. It does not replace substrings.

```rust
/// Host reference for one redaction, recorded on the redaction revision.
pub struct RedactTicket {
    pub id: String,        // ^[A-Za-z0-9_.:-]{1,128}$, e.g. a host audit event id; also the pg session guard (§9.2)
    pub reason: String,    // 1..=256 bytes, no control chars; must not contain the redacted value (host duty)
    pub marker: String,    // 1..=64 bytes UTF-8, no control chars; replacement text, e.g. "[redacted]"
}
pub const DEFAULT_MARKER: &str = "[redacted]";

pub enum AttrSelector { None, All, Only(BTreeSet<String>), AllExcept(BTreeSet<String>) }
pub struct RedactFields { pub object: bool, pub source_id: bool, pub attributes: AttrSelector }
impl RedactFields { pub const ALL: RedactFields; }        // object, source_id, AttrSelector::All

pub enum Expand {
    Exact,        // only the listed versions
    SameObject,   // default: every version of the listed versions' (subject, predicate) with the same object,
                  // in any tx state; this covers the copies made by Trimmed / Ended / Reaffirmed / Merged
}

pub struct RedactRequest {
    pub ticket: RedactTicket,
    pub source_id: String,                     // stored on the redaction revision
    pub idempotency_key: Option<String>,       // same dedupe as WriteBatch
    pub versions: Vec<FactVersionId>,          // <= 1,024
    pub expand: Expand,
    pub fields: RedactFields,
    pub nodes: Vec<NodeId>,                    // node keys to redact, <= 1,024
}

pub struct RedactResult {
    pub rev: Rev,                              // the redaction revision, or head if nothing changed, or the original on dedupe
    pub changed: bool,
    pub deduplicated: bool,
    pub redacted_versions: Vec<FactVersionId>, // sorted
    pub redacted_nodes: Vec<NodeId>,           // sorted
    pub already_redacted: Vec<FactVersionId>,  // sorted; targets that carried a mark already (left unchanged)
    pub already_redacted_nodes: Vec<NodeId>,
}

impl Space {
    pub async fn redact(&self, req: RedactRequest) -> Result<RedactResult, SilsilaError>;
    /// Shorthand: one version, Expand::SameObject, RedactFields::ALL, no nodes, source_id = ticket.id,
    /// idempotency_key = Some(format!("redact:{}:{}", ticket.id, version)).
    pub async fn redact_version(&self, version: FactVersionId, ticket: RedactTicket) -> Result<RedactResult, SilsilaError>;
}
```

Host entry point. silsila has one redaction API. Hosts call
`Space::redact_version(&self, version: FactVersionId, ticket: RedactTicket) -> Result<RedactResult, SilsilaError>`.
Spec 08 §9.2 and spec 15 §9.3 use exactly this name and signature: the marker and the reason travel inside
`RedactTicket`, not as separate arguments. `Space::redact(RedactRequest)` is the general form that `redact_version`
is defined by. It is for node keys and explicit field or expansion choices; daromadar does not need it, because its
node keys are digests (spec 15 §6.1). `GraphStore::redact` (§8) is the store-level commit that both call, and hosts
never call it directly.

Replacement rules:

| field | replaced by |
|---|---|
| `Literal::Text(_)` object (`fields.object`) | `Literal::Text(marker)` |
| `Literal::Int` / `Float` / `Bool` / `Time` object (`fields.object`) | the type's placeholder `Int(0)`, `Float(0.0)`, `Bool(false)`, `Time(EpochMs(0))`, so the predicate's value type still holds; the mark tells readers the value is a placeholder |
| `FactObject::Node(_)` object | not replaced (a node id carries no content); `mark.object = false`. Redact the node's key instead |
| `provenance.source_id` (`fields.source_id`) | `marker` |
| selected provenance attribute values | `marker`; keys are kept |
| node key (listed in `nodes`) | `format!("{marker}:{node_id}")`; it stays unique per `(namespace, kind)`. The old key no longer resolves; a later `Ensure` with the old key creates a NEW node |

Execution (same writer lock, resync rule, retries and CAS as §4.7):
1. Validate the ticket, the limits and `source_id` (`SilsilaError::InvalidRedaction{ field }`). Dedupe by
   `idempotency_key` as in §4.2 step 1.
2. Resolve targets. Every listed version and node must exist in this namespace, else `SilsilaError::Op{ index,
   error: UnknownVersion | UnknownNode }`, where `index` counts `versions` first, then `nodes`. Apply `Expand`: for
   `SameObject`, each listed version that is not yet redacted adds every unredacted version of its `(subject,
   predicate)` whose stored object equals its stored object (plain `==`, any tx state). More than 10,000 targets after
   expansion → `BatchTooLarge`.
3. For each target in id order: a version or node that already has a mark goes to `already_redacted*` and is left
   unchanged (a redaction is final). Otherwise the engine builds the redacted body (same id, subject, predicate, object
   kind, valid, tx_from, confidence, evidence, cause, prior) with `redaction = Some(RedactionMark{ rev, .. })`. The mark
   lists exactly the fields that were replaced. A target where no field would change (a node-object version with
   `source_id: false` and no attribute selected) is skipped.
4. No change: return as in §4.2 step 6 (with an idempotency key, an empty `Redaction` revision is appended).
5. Commit with `GraphStore::redact` (§8): one revision of kind `Redaction{ ticket_id, reason }`, with
   `committed_at_ms = max(clock.now_ms(), committed_at_ms(head))`. Then apply it to the arena (§6.3).

What redaction does not do:
- It does not close or retract anything. Visibility in every view is unchanged (SIL-9). A host that also wants the
  fact gone from views retracts it in a separate `write`, before or after.
- It does not search content. The host finds candidate versions and nodes itself, for example by matching
  `scan_versions` and `scan_nodes` output in its own memory (spec 15's scan hook). The engine never receives the
  sensitive value.
- It does not remove bytes that a backend keeps physically: old PostgreSQL row versions, WAL and backups, or freed redb
  pages. §9.3 and §10.3 give the backend steps. Results that a reader cloned before the redaction keep the old `Arc`
  body until the reader drops them.

## 5. Queries

### 5.1 Views and the visibility predicate

```rust
pub enum TxView { Current, AsOfRev(Rev), AsOfTime(EpochMs) }
pub enum ValidView { At(EpochMs), Overlapping(Interval), All }
pub struct TemporalView { pub tx: TxView, pub valid: ValidView }

impl TemporalView {
    pub fn current(now: EpochMs) -> Self;                  // { Current, At(now) } — the caller supplies now
    pub fn valid_at(t: EpochMs) -> Self;                   // { Current, At(t) }
    pub fn as_of_rev(r: Rev, valid: ValidView) -> Self;
    pub fn as_of_time(tx_time: EpochMs, valid: ValidView) -> Self;
}

/// Resolution: Current -> head; AsOfRev(r) -> r (r > head => SilsilaError::RevisionInFuture);
/// AsOfTime(t) -> rev_at_time(t).
pub fn visible(v: &FactVersion, r: Rev, valid: &ValidView) -> bool {
    let b = &v.body;
    let tx_ok = b.tx_from <= r && v.tx_to.map_or(true, |to| r < to);
    let valid_ok = match valid {
        ValidView::At(t) => b.valid.contains(*t),
        ValidView::Overlapping(i) => b.valid.overlaps(i),
        ValidView::All => true,
    };
    tx_ok && valid_ok
}
```

A node is visible at revision r iff `created_rev ≤ r`. A predicate definition is visible iff `defined_rev ≤ r`. Queries
never read a clock: "now" is always an argument.

### 5.2 Revision ↔ time

- `rev_at_time(t) = max { r : committed_at_ms(r) ≤ t }`, or `Rev(0)` if none. Binary search over the arena's revision
  list (non-decreasing timestamps, SIL-2). Several revisions may share one millisecond; as-of-time then includes all of
  them, and callers that need finer resolution pass `AsOfRev`.
- `time_of_rev(r) = committed_at_ms(r)`; `Rev(0)` has `namespace.created_at_ms`.

### 5.3 Read API (`Space`, synchronous, takes the arena read lock per call)

```rust
pub struct FactQuery {
    pub subject: Option<NodeId>,
    pub predicate: Option<PredicateName>,
    pub object: Option<FactObject>,
    pub view: TemporalView,
    pub limit: usize,                       // 1..=10_000
}
pub struct FactPage { pub facts: Vec<FactVersion>, pub truncated: bool, pub rev: Rev }

pub enum Direction { Out, In, Both }
pub struct NeighbourQuery {
    pub node: NodeId, pub direction: Direction, pub predicates: Option<Vec<PredicateName>>,
    pub view: TemporalView, pub limit: usize,
}
pub struct Edge { pub fact: FactVersion, pub other: NodeId, pub direction: Direction /* Out or In */ }
pub struct EdgePage { pub edges: Vec<Edge>, pub truncated: bool, pub rev: Rev }

pub enum NodeLookup { Id(NodeId), Key { kind: NodeKind, key: NodeKey } }
pub struct VersionCursor { pub tx_from: Rev, pub id: FactVersionId }
pub struct RevisionChanges { pub info: RevisionInfo, pub nodes: Vec<NodeRecord>, pub predicates: Vec<PredicateDef>,
                             pub closed: Vec<FactVersionId>, pub inserted: Vec<FactVersion>,
                             pub redacted: Vec<FactVersion>, pub redacted_nodes: Vec<NodeRecord> } // Redaction revisions only
pub struct NodeCursor { pub created_rev: Rev, pub id: NodeId }
pub struct SpaceStats { pub head: Rev, pub nodes: u64, pub predicates: u64, pub versions: u64, pub current_versions: u64 }

impl Space {
    pub fn id(&self) -> NamespaceId;
    pub fn record(&self) -> NamespaceRecord;
    pub fn head(&self) -> Rev;
    pub fn revision(&self, rev: Rev) -> Option<RevisionInfo>;
    pub fn rev_at_time(&self, t: EpochMs) -> Rev;
    pub fn predicate(&self, name: &PredicateName) -> Option<PredicateDef>;
    pub fn predicates(&self) -> Vec<PredicateDef>;                                  // sorted by name
    pub fn node(&self, lookup: &NodeLookup, tx: TxView) -> Result<Option<NodeRecord>, SilsilaError>;
    /// current / valid-at / as-of-revision / as-of-time / both axes: all through `view`.
    pub fn facts(&self, q: &FactQuery) -> Result<FactPage, SilsilaError>;
    /// Every version ever written for the subject (optionally one predicate), any tx state, with the stored `tx_to`.
    pub fn history(&self, subject: NodeId, predicate: Option<&PredicateName>) -> Result<Vec<FactVersion>, SilsilaError>;
    /// The valid-time timeline believed at `tx`: visible versions with ValidView::All (or Overlapping(window)).
    pub fn timeline(&self, subject: NodeId, tx: TxView, window: Option<Interval>) -> Result<Vec<FactVersion>, SilsilaError>;
    pub fn neighbours(&self, q: &NeighbourQuery) -> Result<EdgePage, SilsilaError>;
    /// Visible node-object facts whose subject and object are both in `nodes` (supporting edges for a node set).
    pub fn induced_facts(&self, nodes: &[NodeId], view: TemporalView, limit: usize) -> Result<FactPage, SilsilaError>;
    pub fn revision_changes(&self, rev: Rev) -> Result<RevisionChanges, SilsilaError>;
    /// All versions in (tx_from, id) order, for host-side reindexing and export.
    pub fn scan_versions(&self, after: Option<VersionCursor>, limit: usize) -> Vec<FactVersion>;
    /// All nodes in (created_rev, id) order, for host-side scans (e.g. finding keys to redact) and export.
    pub fn scan_nodes(&self, after: Option<NodeCursor>, limit: usize) -> Vec<NodeRecord>;
    pub fn ppr(&self, req: &PprRequest) -> Result<PprResult, SilsilaError>;                 // §7
    pub fn ppr_reference(&self, req: &PprRequest, tol: f64, max_iter: u32) -> Result<PprReference, SilsilaError>;
    pub fn stats(&self) -> SpaceStats;
    pub async fn write(&self, batch: WriteBatch) -> Result<WriteResult, SilsilaError>;      // §4
    pub async fn redact(&self, req: RedactRequest) -> Result<RedactResult, SilsilaError>;  // §4.8
    pub async fn redact_version(&self, version: FactVersionId, ticket: RedactTicket) -> Result<RedactResult, SilsilaError>;
    pub async fn refresh(&self) -> Result<Rev, SilsilaError>;                               // catch_up, returns head
}
```

Query rules:
- `facts` requires `subject` or an `object` of kind `Node`; otherwise `SilsilaError::QueryTooBroad` (use
  `scan_versions` for bulk). Unknown ids return an empty page, not an error (a missing node simply has no facts).
- Ordering is part of the contract (SIL-8): `facts`, `timeline`, `induced_facts` order by
  `(predicate, valid.from, object, id)`; `history` by `(tx_from, id)`; `neighbours` by `(direction Out before In,
  predicate, other, id)`.
- Projection (SIL-6): `facts`, `timeline`, `neighbours` and `induced_facts` filter with `visible(v, r, valid)` on the
  stored version, then return `FactVersion{ body: v.body.clone(), tx_to: None }`. A caller that needs the stored close
  revision calls `history` or `scan_versions`.
- Every page reports the resolved `rev`; a caller that needs several consistent reads passes `TxView::AsOfRev(page.rev)`
  to the next calls.

Cost model (for the implementer, not a promise): `facts` with `subject` + `predicate` at `Current` reads the
`current_sp` index (§6.1), O(versions of (s,p)); any other view reads `by_subject` / `by_object` and filters with
`visible`, O(history of the node).

## 6. In-memory arena (`silsila-core::arena`)

### 6.1 Structure

`silsila_core::Graph` is the engine's entry point type. There is no `Engine` type. A host holds one `Arc<Graph>`,
resolves each namespace by name once (`create_namespace` is idempotent by name and returns the engine-generated
`NamespaceId`; `lookup_namespace` finds an existing one), keeps the ids, and gets one `Arc<Space>` per namespace from
`Graph::space`. For example, spec 15 names its two namespaces per workspace `daromadar.<workspace_id>.main` and
`daromadar.<workspace_id>.quarantine`, which is 57 bytes for a hyphenated UUID and valid under `NamespaceName`.

```rust
pub struct Graph {                      // engine entry point
    store: Arc<dyn GraphStore>, clock: Arc<dyn Clock>, ids: Arc<dyn IdGen>, cfg: SilsilaConfig,
    spaces: std::sync::RwLock<HashMap<NamespaceId, Arc<Space>>>,
}
impl Graph {
    pub fn new(store: Arc<dyn GraphStore>, clock: Arc<dyn Clock>, ids: Arc<dyn IdGen>, cfg: SilsilaConfig) -> Self;
    /// Idempotent by name: same attributes -> existing id; different attributes -> NamespaceConflict.
    pub async fn create_namespace(&self, name: &NamespaceName, attributes: BTreeMap<String, String>) -> Result<NamespaceId, SilsilaError>;
    pub async fn lookup_namespace(&self, name: &NamespaceName) -> Result<Option<NamespaceId>, SilsilaError>;
    pub async fn list_namespaces(&self) -> Result<Vec<NamespaceRecord>, SilsilaError>;   // sorted by name
    /// Loads the namespace on first use (store.load_namespace) and caches it.
    pub async fn space(&self, ns: NamespaceId) -> Result<Arc<Space>, SilsilaError>;
    pub fn evict(&self, ns: NamespaceId);                                                 // drop the cached arena
}

pub struct Space {
    shared: Arc<GraphShared>,           // store, clock, ids, cfg
    writer: tokio::sync::Mutex<()>,
    arena: std::sync::RwLock<Arena>,
    needs_resync: std::sync::atomic::AtomicBool,
}

struct Arena {
    record: NamespaceRecord,
    revisions: Vec<RevisionInfo>,                     // index = rev - 1
    idem: HashMap<String, Rev>,
    predicates: BTreeMap<PredicateName, (PredIx, PredicateDef)>,
    nodes: Vec<NodeRecord>,                           // NodeIx(u32) = position; key changes only by redaction
    node_by_id: HashMap<NodeId, NodeIx>,
    node_by_key: HashMap<(NodeKind, NodeKey), NodeIx>,
    bodies: Vec<Arc<FactVersionBody>>,                // VerIx(u32) = position; order (tx_from, id); an Arc is
                                                      // swapped only by redaction (SIL-1 b)
    tx_to: Vec<Option<Rev>>,                          // parallel to bodies; closed once (SIL-1 a)
    ver_by_id: HashMap<FactVersionId, VerIx>,
    by_subject: Vec<Vec<VerIx>>,                      // per NodeIx, every version, VerIx order
    by_object: Vec<Vec<VerIx>>,                       // per NodeIx, every version with object Node(n), VerIx order
    current_sp: HashMap<(NodeIx, PredIx), Vec<VerIx>>,// current versions, sorted by (valid.from, id)
    cur_out: Vec<Vec<VerIx>>,                         // per NodeIx, current node-object versions as subject, sorted by id
    cur_in: Vec<Vec<VerIx>>,                          // per NodeIx, current node-object versions as object, sorted by id
}
```

`HashMap` iteration order is never observable: every output is sorted as specified in §5.3 and §7.

### 6.2 Locking

One `std::sync::RwLock<Arena>` per namespace (no lock is ever held across an `.await`), one async writer mutex per
namespace, and a registry lock that is held only to look up or insert a `Space`. Whole-graph copy-on-write with
`ArcSwap` (the Gemini draft) is replaced: cloning a 100k-node / 500k-edge arena on every write costs linear time and
memory [consult: codex Q7] [consult: agy Q7]. Version bodies are `Arc`-shared, so readers clone results cheaply.

### 6.3 Applying a revision

`Arena::apply(&mut self, b: &RevisionBatch) -> Result<(), SilsilaError>` (used by live writes, `catch_up` and `load`):
1. Require `b.rev == head + 1` and `b.committed_at_ms ≥ committed_at_ms(head)`, else `SilsilaError::Corrupt`.
2. Push `RevisionInfo`; record the idempotency key.
3. Insert predicates, then nodes (in `NodeId` order; new `NodeIx` per node, empty adjacency vectors).
4. For each close: require the version current; set `tx_to[ix] = Some(rev)`; remove from `current_sp`, `cur_out`,
   `cur_in`.
5. For each insert (already sorted by id): push body with `tx_to = None`; append `VerIx` to `by_subject`, and to
   `by_object` for node objects; insert into `current_sp` at its sorted position and into `cur_out` / `cur_in` by binary
   search on id.
6. `debug_assert!` SIL-4/SIL-5 for every `(s,p)` touched (always on in tests).
7. Redaction revisions (`info.kind = Redaction`; steps 3–5 have nothing to do). For each redacted body: require the
   version to exist; if its arena body already equals the batch body, skip (a batch reconstructed after the
   redaction already carried the redacted content); else require the arena body to be unredacted and to differ only
   in content fields, then replace the `Arc` at its `VerIx`. Indexes do not change, because redaction changes no
   subject, predicate, object node, interval or tx field. For each redacted node: the same equality check; else
   replace the key and move its `node_by_key` entry. Any other difference → `SilsilaError::Corrupt`.

Because inserts within a revision are applied in id order and revisions in rev order, `VerIx` order equals
`(tx_from, id)` whether the arena was built live or loaded (SIL-8).

### 6.4 Loading

`store.load_namespace(ns)` returns a `NamespaceSnapshot` (§8). The loader sorts everything itself (it never relies on
database row order): revisions by rev, nodes by `(created_rev, id)`, versions by `(tx_from, id)`; builds the indexes;
then validates: gapless revisions, monotone timestamps, SIL-1 shape (`tx_to > tx_from`, `tx_to ≤ head`; every
`redaction.rev` and node `redacted_rev` names a `Redaction` revision ≤ head; a mark whose rev is later than the
version's `tx_from` belongs to an in-place redaction, an earlier one to an inherited copy), SIL-3, SIL-7, and
SIL-4/SIL-5 at the head revision. Any failure → `SilsilaError::Corrupt{ namespace, detail }` (detail names
ids only). Full historical SIL-4/SIL-5 validation over every revision is the slow-tier `verify` routine
(`Space::verify_history()`), not part of every load.

## 7. Personalized PageRank (`silsila-core::ppr`)

### 7.1 Graph view, weights and transitions

- Nodes: visible nodes. Edges: visible fact versions (under `req.view`) whose object is `FactObject::Node`. Literal
  facts are not edges (they would turn common values into hubs [consult: agy Q6]).
- Direction: `Out` follows subject → object; `In` follows object → subject; `Both` (default) follows each edge in both
  directions (a self-loop then appears twice).
- Edge weight `w(e) = pw(e.predicate) × c(e) × rec(e)`:
  - `pw` = `req.predicate_weights.get(p)` or `1.0`; `0.0` excludes the predicate; values must be finite and ≥ 0.
  - `c(e) = e.confidence` if `req.use_confidence` (default true), else 1.
  - `rec(e) = max(min_factor, 0.5^(age / half_life_ms))` with `age = max(0, now_ms − e.evidence_at_ms)` when
    `req.recency = Some(Recency{ now_ms, half_life_ms, min_factor })` (now supplied by the caller; `half_life_ms > 0`,
    `0 ≤ min_factor ≤ 1`, default `min_factor = 0.1`); `1.0` when `recency` is `None`. Using `evidence_at_ms`, not
    `tx_from`, means trimming a version does not make it look fresh.
  - Edges with `w ≤ 0` are dropped and do not count toward degree.
- `W(u) = Σ w` over u's kept incident edges in the chosen direction; transition `P(u→v) = Σ_{e:u→v} w(e) / W(u)`.
- Dangling node (`W(u) = 0`): its outgoing mass returns to the seed distribution `s` (so the walk restarts at the seeds).

### 7.2 Request and result

```rust
pub struct PprRequest {
    pub seeds: Vec<(NodeId, f64)>,                    // finite, >= 0; merged by id; normalised to sum 1
    pub view: TemporalView,
    pub alpha: f64,                                   // restart probability, (0, 1); damping = 1 - alpha. Default 0.5
    pub epsilon: f64,                                 // push threshold, (0, 1). Default 1e-4
    pub work_cap: u64,                                // max adjacency entries examined. Default 10_000
    pub direction: Direction,                         // default Both
    pub predicate_weights: BTreeMap<PredicateName, f64>,
    pub use_confidence: bool,                         // default true
    pub recency: Option<Recency>,
    pub max_results: usize,                           // default 100, <= 10_000
}
pub struct Recency { pub now_ms: EpochMs, pub half_life_ms: u64, pub min_factor: f64 }

pub struct PprResult {
    pub scores: Vec<(NodeId, f64)>,      // sorted by score desc, then NodeId asc; at most max_results; only score > 0
    pub residual_total: f64,             // sum of remaining residual = exact L1 error bound (§7.4)
    pub mass_settled: f64,               // sum of all settled scores (not only the returned top)
    pub pushes: u64,
    pub work: u64,                       // adjacency entries examined (<= work_cap)
    pub truncated: bool,                 // stopped by work_cap before the threshold condition held
    pub unknown_seeds: Vec<NodeId>,      // not in this namespace or not visible at the view's revision
    pub rev: Rev,
}
pub struct PprReference { pub scores: Vec<(NodeId, f64)>, pub iterations: u32, pub converged: bool, pub rev: Rev }
```

Defaults: `alpha = 0.5` follows HippoRAG / HippoRAG 2, which run PPR with damping 0.5 on knowledge graphs of about 50k–
200k nodes [research: priorart C3a] (decision D-03-6); `epsilon = 1e-4` [consult: agy Q7]; `work_cap = 10_000`
[consult: codex Q7]. Invalid parameters → `SilsilaError::InvalidPprParams{ field }`. If no seed survives, the result is
empty with `residual_total = 0` (not an error).

### 7.3 Forward push (the live algorithm)

Weighted local push in the style of Andersen–Chung–Lang [research: priorart C3b], non-lazy, with a FIFO queue and a
degree-normalised threshold:

```
deg_hint(u)  = number of index entries scanned to build u's neighbour list:
               Current view: |cur_out[u]| (Out) / |cur_in[u]| (In) / both (Both)
               other views:  the entries of by_subject[u] / by_object[u] / both with tx_from <= rev (the
                             resolved revision); a version inserted after rev is never scanned or counted (D-03-26)
thresh(u)    = epsilon * max(deg_hint(u), 1)

p = {}, r = {}                                   // HashMap<NodeIx, f64>; never iterated unsorted
for (u, s_u) in seeds (sorted by NodeId): r[u] += s_u
queue = seeds in NodeId order (FIFO), each once
while let Some(u) = queue.pop_front():
    in_queue.remove(u)
    if r[u] < thresh(u): continue
    if work + deg_hint(u) > work_cap: truncated = true; break
    work += deg_hint(u)
    nbrs = neighbour_list(u)                     // cached per call; entries (v, w) in canonical order:
                                                 //   Out list (by version id), then In list (by version id)
    pushes += 1
    ru = r[u]; r[u] = 0
    p[u] += alpha * ru
    W = sum of w in nbrs
    if W == 0:                                   // dangling: back to the seeds
        for (s, s_s) in seeds: add(s, (1 - alpha) * ru * s_s)
    else:
        for (v, w) in nbrs: add(v, (1 - alpha) * ru * w / W)
add(v, x): r[v] += x; if r[v] >= thresh(v) && !in_queue(v): queue.push_back(v)
finish: residual_total = sum of r in NodeId order; mass_settled = sum of p in NodeId order;
        scores = p sorted (score desc, NodeId asc), filtered > 0, truncated to max_results
```

Determinism (SIL-8): single-threaded, f64, fixed seed order, FIFO queue, canonical neighbour order, sums in NodeId order.
No `HashMap` iteration reaches the output.

Reproducibility (SIL-6): at `AsOfRev(r)` and `AsOfTime` every input of the push (neighbour lists, `deg_hint`,
`thresh`, the work counted against `work_cap`) depends only on the versions with `tx_from ≤ r`, and which of them are
visible at r is fixed once r is committed. The same as-of request therefore returns a bit-identical `PprResult`
(scores, residual, pushes, work, `truncated`) after any later revision (D-03-26). Spec 15 §7.1 and D32 rely on this:
recall step 5 runs `Space::ppr` with the recall's view, and an as-of recall must be reproducible.

Literature bound: ACL push work does not depend on graph size; the exact bound in the paper (`O(1/(εα))` vs
`O(d/(εα))`) was not verified [research: priorart C3b]. This spec relies only on the invariants in §7.4 and on
benchmarks (§10), not on a complexity bound.

### 7.4 Invariants of the push (provable, tested)

Let `M'` be the column-stochastic transition matrix of §7.1 with dangling columns replaced by `s`, and
`G = α (I − (1−α) M')⁻¹` (non-negative, columns sum to 1). The exact PPR vector is `π = G s`.
- Every push keeps `p + G r = π` (each push adds `α r_u e_u` to p and replaces `r_u e_u` by `(1−α) r_u M' e_u`). Hence
  `p ≤ π` componentwise, and `‖π − p‖₁ = Σ r = residual_total` exactly.
- Mass: `mass_settled + residual_total = 1` (up to float rounding; tests use 1e-9).
- Ranking guarantee usable by hosts: if `π(u) − residual_total > π(w)` then `p(u) > p(w)`.
- On normal termination (`truncated = false`) every node satisfies `r(v) < thresh(v)`.

### 7.5 Reference implementation (power iteration)

`ppr_reference` computes `x_{k+1} = α s + (1−α) (Σ_{u: W(u)>0} x_k(u) P(u,·) + (Σ_{u dangling} x_k(u)) s)` from
`x_0 = s` over the same view, weights and direction, densely over the nodes reachable from the seeds (BFS in canonical
order), until `‖x_{k+1} − x_k‖₁ < tol` (default `1e-12`) or `max_iter` (default 100,000). It is the oracle for tests
and is available to hosts for offline or batch work [research: priorart C3b recommendation]. It is not used on the
interactive path: about 20 passes over 500k edges are roughly 10⁷ edge visits per query [consult: codex Q7], and damping
0.85 gives no general 20-iteration guarantee at tolerance 1e-5 [consult: codex Q7].

## 8. `GraphStore` trait and `MemGraphStore` (`silsila-core::store`)

```rust
pub struct RevisionBatch {                    // one atomic append; also what revisions_since returns
    pub namespace: NamespaceId,
    pub info: RevisionInfo,                   // rev, committed_at_ms, kind, source_id, idempotency_key, attributes
    // kind = Write: only these four may be non-empty
    pub predicates: Vec<PredicateDef>,        // defined_rev == info.rev, sorted by name
    pub nodes: Vec<NodeRecord>,               // created_rev == info.rev, sorted by id
    pub closes: Vec<FactVersionId>,           // sorted
    pub inserts: Vec<FactVersionBody>,        // tx_from == info.rev, sorted by id (stored with tx_to = None)
    // kind = Redaction: only these two may be non-empty
    pub redacted: Vec<FactVersionBody>,       // full redacted bodies, redaction.rev == info.rev, tx_from < info.rev, sorted by id
    pub redacted_nodes: Vec<NodeRecord>,      // full records with the new key, redacted_rev == info.rev, sorted by id
}
pub struct NamespaceSnapshot {
    pub record: NamespaceRecord, pub head: Rev,
    pub revisions: Vec<RevisionInfo>, pub predicates: Vec<PredicateDef>, pub nodes: Vec<NodeRecord>,
    pub versions: Vec<(FactVersionBody, Option<Rev>)>,     // body + tx_to; any order
}
pub enum AppendOutcome { Appended, Duplicate { rev: Rev } }
pub enum CreateOutcome { Created, Existing(NamespaceRecord) }

#[async_trait::async_trait]
pub trait GraphStore: Send + Sync {
    /// Insert the namespace, or return the existing record with the same name (caller compares attributes).
    async fn create_namespace(&self, ns: &NamespaceRecord) -> Result<CreateOutcome, StoreError>;
    async fn namespace_by_name(&self, name: &NamespaceName) -> Result<Option<NamespaceRecord>, StoreError>;
    async fn list_namespaces(&self) -> Result<Vec<NamespaceRecord>, StoreError>;       // sorted by name
    async fn head(&self, ns: NamespaceId) -> Result<Rev, StoreError>;
    /// Atomically: dedupe by idempotency key -> Duplicate; require info.rev == head + 1 and
    /// committed_at_ms >= head's committed_at_ms (else RevisionConflict); require every close to be a current version
    /// of this namespace and every reference closed under SIL-7 (else Integrity); write everything or nothing.
    /// Rejects info.kind = Redaction or non-empty redacted fields (Integrity).
    async fn append_revision(&self, batch: &RevisionBatch) -> Result<AppendOutcome, StoreError>;
    /// Atomically append a Redaction revision (§4.8): same dedupe, CAS and time rules as append_revision; require
    /// info.kind = Redaction, only the redacted fields non-empty, every target present in this namespace and not yet
    /// redacted, and each new body / record equal to the stored one except in content fields and the mark (else
    /// Integrity); write everything or nothing.
    async fn redact(&self, batch: &RevisionBatch) -> Result<AppendOutcome, StoreError>;
    /// Consistent snapshot of the whole namespace at its head.
    async fn load_namespace(&self, ns: NamespaceId) -> Result<NamespaceSnapshot, StoreError>;
    /// Batches for revisions (after, after + limit], each reconstructed as appended, except that content redacted
    /// by a later revision is returned redacted (SIL-9).
    async fn revisions_since(&self, ns: NamespaceId, after: Rev, limit: u32) -> Result<Vec<RevisionBatch>, StoreError>;
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("namespace {0:?} not found")] NamespaceNotFound(NamespaceId),
    #[error("revision conflict: expected head {expected:?}, found {actual:?}")] RevisionConflict { expected: Rev, actual: Rev },
    #[error("integrity violation: {0}")] Integrity(String),          // ids only, never values
    #[error("unsupported storage format version {0}")] UnsupportedFormat(u32),
    #[error("corrupt record: {0}")] Corrupt(String),
    #[error("backend error: {0}")] Backend(String),                  // driver message, sanitised to exclude bind values
}
```

`async_trait` is used because the engine holds `Arc<dyn GraphStore>` (brief §3). `revisions_since` reconstructs a
batch from row columns: `inserts` = versions with `tx_from = rev` (with `tx_to` cleared), `closes` = versions with
`tx_to = rev`, `nodes` = `created_rev = rev`, `predicates` = `defined_rev = rev`, `redacted` = versions with
`redaction.rev = rev` and `tx_from < rev`, `redacted_nodes` = nodes with `redacted_rev = rev`. No separate change log
exists. Rows are read as they are now, so a batch for a revision earlier than a redaction already carries the redacted
content and mark (SIL-9: the store never returns redacted content). Applying such batches and then the redaction batch
gives the same arena, because §6.3 step 7 skips bodies that are already equal.

`MemGraphStore` (`silsila_core::MemGraphStore`): `std::sync::Mutex<BTreeMap<NamespaceId, MemNs>>`, same checks as
PostgreSQL (CAS, unique keys, SIL-7 references, current-only closes, once-only ticketed redaction, all-or-nothing),
plus test fault injection, which applies to `append_revision` and `redact` alike:

```rust
impl MemGraphStore { pub fn new() -> Self; pub fn append_count(&self) -> u64; }   // count covers both append paths
#[cfg(any(test, feature = "testkit"))]
pub enum Fault { FailBeforeCommit, FailAfterCommit /* commits, then returns Err(Backend) */, Conflict }
#[cfg(any(test, feature = "testkit"))]
impl MemGraphStore { pub fn inject_once(&self, f: Fault); }
```

### 8.1 Contract macro

`silsila_core::assert_graph_store_contract!(suite_ident, factory_expr)` (feature `testkit`) expands to a module of
`#[tokio::test]` functions. `factory_expr` is an `async` expression evaluated once per case, yielding
`ContractEnv { store: Arc<dyn GraphStore>, nonce: String }`; every case names its namespaces `ct-<case>-<nonce>` and
filters `list_namespaces` by the nonce, so cases may share one database. Cases:

| case | asserts |
|---|---|
| `create_idempotent` | second create with the same name → `Existing(record)` with the original id |
| `append_sequence` | revs 1..=5 append; `head` = 5; `load_namespace` round-trips every field (incl. attributes, provenance, f64 bits, i64 extremes, unicode text) |
| `cas_conflict` | appending rev 3 when head is 1 → `RevisionConflict{expected: 2, actual: 1}`-shaped error and nothing written |
| `idempotency_key` | same key twice → `Duplicate{rev}`; a different batch with a used key → `Duplicate` too (key wins) |
| `time_monotone` | `committed_at_ms` lower than head's → `RevisionConflict`; equal → accepted |
| `close_only_current` | closing an already closed or unknown version → `Integrity`, whole batch rolled back |
| `tx_to_written_once` | after close, `load_namespace` shows `tx_to = Some(rev)`; no other field changed |
| `references_closed` | subject / object / predicate from another namespace or not yet created → `Integrity` |
| `revisions_since_exact` | with no redaction in the namespace, `revisions_since(0, n)` equals the appended batches (canonical order), including a version inserted at rev a and closed at rev b |
| `empty_revision` | a batch with only revision info appends and is returned by `revisions_since` |
| `isolation` | two namespaces with identical kinds/keys/predicates: loads never mix rows |
| `large_batch` | 5,000 inserts + 5,000 closes in one batch are atomic (fault `FailBeforeCommit` analogue for real stores: a constraint violation on the last row) |
| `redact_replaces_content` | a `Redaction` batch for a text-literal version (inserted at rev 2, closed at rev 3) and a node: `head` + 1; `load_namespace` shows the marker in the object and the selected provenance values, the mark, the node's new key and `redacted_rev`, the revision's kind with `ticket_id` and `reason`; id, subject, predicate, object kind, valid, `tx_from`, `tx_to`, confidence, evidence, cause and prior unchanged |
| `redact_once` | a second `redact` naming an already redacted version or node → `Integrity`, nothing written |
| `redact_rules` | CAS conflict → `RevisionConflict`; used idempotency key → `Duplicate`; a body that changes a non-content field (valid, subject, object kind) → `Integrity`; an unknown version or one from another namespace → `Integrity` |
| `redact_kind_separation` | `append_revision` with kind `Redaction` or non-empty `redacted` → `Integrity`; `redact` with non-empty `inserts` → `Integrity` |
| `redact_revisions_since` | `revisions_since(0, n)` after a redaction: rev 2's batch carries the redacted body; the redaction batch lists the redacted body and node; replaying all batches into a fresh arena equals `load_namespace` |
| `redact_no_content_left` | after redaction, a byte search over every `load_namespace` and `revisions_since` result (debug-formatted) finds no occurrence of the original text, key or attribute value |

Run against `MemGraphStore` (fast tier), `RedbGraphStore::in_memory()` (fast tier), `RedbGraphStore` on a temp file and
`PgGraphStore` (integration tier).

## 9. `silsila-pg`

### 9.1 DDL (schema `silsila`, PostgreSQL ≥ 16)

Bootstrap. `migrate` runs these statements in autocommit before any numbered file (§9.3). Both are idempotent, and
they are not part of `0001_init`:

```sql
CREATE SCHEMA IF NOT EXISTS silsila;
CREATE TABLE IF NOT EXISTS silsila._migrations (
    version        INT PRIMARY KEY,
    name           TEXT NOT NULL,
    checksum       BYTEA NOT NULL,          -- SHA-256 of the migration text
    applied_at_ms  BIGINT NOT NULL
);
```

Migration `crates/silsila-pg/migrations/0001_init.sql`:

```sql
CREATE TABLE silsila.namespaces (
    namespace_id          UUID PRIMARY KEY,
    name                  TEXT NOT NULL UNIQUE CHECK (name ~ '^[a-z0-9][a-z0-9_.:-]{0,127}$'),
    created_at_ms         BIGINT NOT NULL,
    attributes            JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(attributes) = 'object'),
    head_rev              BIGINT NOT NULL DEFAULT 0 CHECK (head_rev >= 0),
    head_committed_at_ms  BIGINT NOT NULL
);

CREATE TABLE silsila.revisions (
    namespace_id     UUID NOT NULL REFERENCES silsila.namespaces (namespace_id),
    rev              BIGINT NOT NULL CHECK (rev >= 1),
    committed_at_ms  BIGINT NOT NULL,
    kind             TEXT NOT NULL DEFAULT 'write' CHECK (kind IN ('write', 'redaction')),
    redact_ticket    TEXT CHECK (redact_ticket IS NULL OR redact_ticket ~ '^[A-Za-z0-9_.:-]{1,128}$'),
    redact_reason    TEXT CHECK (redact_reason IS NULL OR octet_length(redact_reason) BETWEEN 1 AND 256),
    source_id        TEXT NOT NULL CHECK (length(source_id) BETWEEN 1 AND 256),
    idempotency_key  TEXT CHECK (idempotency_key IS NULL OR length(idempotency_key) BETWEEN 1 AND 256),
    attributes       JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(attributes) = 'object'),
    PRIMARY KEY (namespace_id, rev),
    UNIQUE (namespace_id, idempotency_key),         -- NULLs are distinct, so keyless revisions never collide
    CHECK ((kind = 'redaction') = (redact_ticket IS NOT NULL)),
    CHECK ((kind = 'redaction') = (redact_reason IS NOT NULL))
);

CREATE TABLE silsila.predicates (
    namespace_id  UUID NOT NULL,
    name          TEXT NOT NULL CHECK (name ~ '^[a-z][a-z0-9_.:-]{0,127}$'),
    cardinality   TEXT NOT NULL CHECK (cardinality IN ('functional', 'multi')),
    value_type    TEXT NOT NULL CHECK (value_type IN ('node', 'bool', 'int', 'float', 'text', 'time')),
    node_kind     TEXT CHECK (node_kind IS NULL OR value_type = 'node'),
    description   TEXT NOT NULL DEFAULT '',
    defined_rev   BIGINT NOT NULL,
    PRIMARY KEY (namespace_id, name),
    FOREIGN KEY (namespace_id, defined_rev) REFERENCES silsila.revisions (namespace_id, rev)
);

CREATE TABLE silsila.nodes (
    namespace_id  UUID NOT NULL,
    node_id       UUID NOT NULL,
    kind          TEXT NOT NULL CHECK (kind ~ '^[A-Za-z][A-Za-z0-9_.:-]{0,63}$'),
    key           TEXT NOT NULL CHECK (octet_length(key) BETWEEN 1 AND 512),
    created_rev   BIGINT NOT NULL,
    redacted_rev  BIGINT CHECK (redacted_rev IS NULL OR redacted_rev > created_rev),
    PRIMARY KEY (namespace_id, node_id),
    UNIQUE (namespace_id, kind, key),
    FOREIGN KEY (namespace_id, created_rev) REFERENCES silsila.revisions (namespace_id, rev),
    FOREIGN KEY (namespace_id, redacted_rev) REFERENCES silsila.revisions (namespace_id, rev)
);

CREATE TABLE silsila.fact_versions (
    namespace_id      UUID NOT NULL,
    version_id        UUID NOT NULL,
    subject_id        UUID NOT NULL,
    predicate         TEXT NOT NULL,
    object_kind       TEXT NOT NULL CHECK (object_kind IN ('node', 'bool', 'int', 'float', 'text', 'time')),
    object_node_id    UUID,
    object_bool       BOOLEAN,
    object_int        BIGINT,
    object_float      DOUBLE PRECISION,
    object_text       TEXT,
    object_time_ms    BIGINT,
    valid_from_ms     BIGINT NOT NULL,
    valid_to_ms       BIGINT,
    tx_from_rev       BIGINT NOT NULL,
    tx_to_rev         BIGINT,
    confidence        REAL NOT NULL CHECK (confidence >= 0 AND confidence <= 1),
    evidence_count    INT NOT NULL CHECK (evidence_count >= 1),
    evidence_at_ms    BIGINT NOT NULL,
    cause             TEXT NOT NULL CHECK (cause IN ('asserted','corrected','reaffirmed','merged','trimmed','ended')),
    prior_version_id  UUID,
    source_id         TEXT NOT NULL CHECK (length(source_id) BETWEEN 1 AND 256),
    provenance        JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(provenance) = 'object'),
    -- redaction mark (§4.8); all NULL / false / empty unless redacted
    redacted_rev      BIGINT,
    redacted_object   BOOLEAN NOT NULL DEFAULT false,
    redacted_source   BOOLEAN NOT NULL DEFAULT false,
    redacted_keys     TEXT[] NOT NULL DEFAULT '{}',
    PRIMARY KEY (namespace_id, version_id),
    FOREIGN KEY (namespace_id, redacted_rev)     REFERENCES silsila.revisions (namespace_id, rev),
    CHECK ((redacted_rev IS NULL) = (NOT redacted_object AND NOT redacted_source AND cardinality(redacted_keys) = 0)),
    CHECK (NOT redacted_object OR object_kind <> 'node'),
    -- composite FKs: a version can only reference rows of its own namespace
    FOREIGN KEY (namespace_id, subject_id)       REFERENCES silsila.nodes (namespace_id, node_id),
    FOREIGN KEY (namespace_id, object_node_id)   REFERENCES silsila.nodes (namespace_id, node_id),
    FOREIGN KEY (namespace_id, predicate)        REFERENCES silsila.predicates (namespace_id, name),
    FOREIGN KEY (namespace_id, tx_from_rev)      REFERENCES silsila.revisions (namespace_id, rev),
    FOREIGN KEY (namespace_id, tx_to_rev)        REFERENCES silsila.revisions (namespace_id, rev),
    FOREIGN KEY (namespace_id, prior_version_id) REFERENCES silsila.fact_versions (namespace_id, version_id),
    -- intervals (SIL-3)
    CHECK (valid_to_ms IS NULL OR valid_to_ms > valid_from_ms),
    CHECK (tx_to_rev IS NULL OR tx_to_rev > tx_from_rev),
    -- exactly one object column, matching object_kind
    CHECK (num_nonnulls(object_node_id, object_bool, object_int, object_float, object_text, object_time_ms) = 1),
    CHECK ((object_kind = 'node')  = (object_node_id IS NOT NULL)),
    CHECK ((object_kind = 'bool')  = (object_bool    IS NOT NULL)),
    CHECK ((object_kind = 'int')   = (object_int     IS NOT NULL)),
    CHECK ((object_kind = 'float') = (object_float   IS NOT NULL)),
    CHECK ((object_kind = 'text')  = (object_text    IS NOT NULL)),
    CHECK ((object_kind = 'time')  = (object_time_ms IS NOT NULL)),
    CHECK (object_float IS NULL OR object_float NOT IN ('NaN'::float8, 'Infinity'::float8, '-Infinity'::float8)),
    CHECK (object_text IS NULL OR octet_length(object_text) <= 16384)
);

CREATE INDEX fact_versions_current_sp ON silsila.fact_versions (namespace_id, subject_id, predicate)
    WHERE tx_to_rev IS NULL;
CREATE INDEX fact_versions_object ON silsila.fact_versions (namespace_id, object_node_id)
    WHERE object_node_id IS NOT NULL;
CREATE INDEX fact_versions_tx_from ON silsila.fact_versions (namespace_id, tx_from_rev);
CREATE INDEX fact_versions_tx_to ON silsila.fact_versions (namespace_id, tx_to_rev) WHERE tx_to_rev IS NOT NULL;
CREATE INDEX fact_versions_redacted ON silsila.fact_versions (namespace_id, redacted_rev) WHERE redacted_rev IS NOT NULL;
CREATE INDEX nodes_redacted ON silsila.nodes (namespace_id, redacted_rev) WHERE redacted_rev IS NOT NULL;
```

`redacted_rev` is set on the row redacted in place (`redacted_rev > tx_from_rev`) and copied into the rows of later
`Trimmed` / `Ended` remainders (`redacted_rev < tx_from_rev`).

**Probe:** PostgreSQL treats `NaN` as equal to `NaN` in comparisons, so the `NOT IN ('NaN'::float8, …)` check rejects
NaN; covered by the integration test `pg_rejects_non_finite_float`.

### 9.2 Append-only guards (same migration)

```sql
CREATE FUNCTION silsila.reject_change() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  RAISE EXCEPTION 'silsila: % on %.% is not allowed (append-only)', TG_OP, TG_TABLE_SCHEMA, TG_TABLE_NAME
    USING ERRCODE = 'integrity_constraint_violation';
END $$;

CREATE TRIGGER revisions_append_only  BEFORE UPDATE OR DELETE ON silsila.revisions
  FOR EACH ROW EXECUTE FUNCTION silsila.reject_change();
CREATE TRIGGER predicates_append_only BEFORE UPDATE OR DELETE ON silsila.predicates
  FOR EACH ROW EXECUTE FUNCTION silsila.reject_change();

-- true iff this transaction set silsila.redact_ticket to the ticket of redaction revision (ns, rev)
CREATE FUNCTION silsila.redaction_ticket_ok(ns UUID, r BIGINT) RETURNS boolean LANGUAGE sql STABLE AS $$
  SELECT EXISTS (SELECT 1 FROM silsila.revisions v
                  WHERE v.namespace_id = ns AND v.rev = r AND v.kind = 'redaction'
                    AND v.redact_ticket = current_setting('silsila.redact_ticket', true))
$$;

-- nodes: the only allowed UPDATE is one ticketed key redaction (SIL-1 b)
CREATE FUNCTION silsila.nodes_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION 'silsila: DELETE on nodes is not allowed' USING ERRCODE = 'integrity_constraint_violation';
  END IF;
  IF OLD.redacted_rev IS NULL AND NEW.redacted_rev IS NOT NULL
     AND (to_jsonb(NEW) - ARRAY['key', 'redacted_rev']) IS NOT DISTINCT FROM (to_jsonb(OLD) - ARRAY['key', 'redacted_rev'])
     AND silsila.redaction_ticket_ok(NEW.namespace_id, NEW.redacted_rev) THEN
    RETURN NEW;
  END IF;
  RAISE EXCEPTION 'silsila: nodes allow only one ticketed key redaction' USING ERRCODE = 'integrity_constraint_violation';
END $$;
CREATE TRIGGER nodes_guard BEFORE UPDATE OR DELETE ON silsila.nodes
  FOR EACH ROW EXECUTE FUNCTION silsila.nodes_guard();

-- fact_versions: exactly two allowed UPDATEs (SIL-1): (a) close tx_to_rev once; (b) one ticketed redaction
CREATE FUNCTION silsila.fact_versions_guard() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
  content_cols CONSTANT text[] := ARRAY['object_bool', 'object_int', 'object_float', 'object_text', 'object_time_ms',
                                        'source_id', 'provenance',
                                        'redacted_rev', 'redacted_object', 'redacted_source', 'redacted_keys'];
BEGIN
  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION 'silsila: DELETE on fact_versions is not allowed' USING ERRCODE = 'integrity_constraint_violation';
  END IF;
  -- (a) close
  IF OLD.tx_to_rev IS NULL AND NEW.tx_to_rev IS NOT NULL
     AND (to_jsonb(NEW) - 'tx_to_rev') IS NOT DISTINCT FROM (to_jsonb(OLD) - 'tx_to_rev') THEN
    RETURN NEW;
  END IF;
  -- (b) redaction: content columns only (object_kind, intervals, tx columns, identity unchanged), once, with ticket
  IF OLD.redacted_rev IS NULL AND NEW.redacted_rev IS NOT NULL AND NEW.redacted_rev > NEW.tx_from_rev
     AND (to_jsonb(NEW) - content_cols) IS NOT DISTINCT FROM (to_jsonb(OLD) - content_cols)
     AND silsila.redaction_ticket_ok(NEW.namespace_id, NEW.redacted_rev) THEN
    RETURN NEW;
  END IF;
  RAISE EXCEPTION 'silsila: fact_versions allow only one tx_to_rev close or one ticketed redaction'
    USING ERRCODE = 'integrity_constraint_violation';
END $$;
CREATE TRIGGER fact_versions_guard BEFORE UPDATE OR DELETE ON silsila.fact_versions
  FOR EACH ROW EXECUTE FUNCTION silsila.fact_versions_guard();

-- namespaces: only head_rev / head_committed_at_ms advance, by exactly one revision, monotone time
CREATE FUNCTION silsila.namespaces_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION 'silsila: DELETE on namespaces is not allowed' USING ERRCODE = 'integrity_constraint_violation';
  END IF;
  IF NEW.head_rev <> OLD.head_rev + 1 OR NEW.head_committed_at_ms < OLD.head_committed_at_ms
     OR (to_jsonb(NEW) - 'head_rev' - 'head_committed_at_ms')
        IS DISTINCT FROM (to_jsonb(OLD) - 'head_rev' - 'head_committed_at_ms') THEN
    RAISE EXCEPTION 'silsila: invalid namespace head update' USING ERRCODE = 'integrity_constraint_violation';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER namespaces_head_only BEFORE UPDATE OR DELETE ON silsila.namespaces
  FOR EACH ROW EXECUTE FUNCTION silsila.namespaces_guard();
```

The session setting `silsila.redact_ticket` is set only by `PgGraphStore::redact`, transaction-locally (§9.3). It
guards against accidental or ad-hoc UPDATEs and ties every redacted row to a redaction revision that names the same
ticket. It is not an access control: any session with UPDATE privilege can set it. Access control is the host's role
design.

Roles and grants. The migration creates no roles and issues no grants, and `silsila-pg` defines no grant routine.
Under daromadar, step 6 of spec 13 §3.4 applies spec 13 §4.3's generic engine rule to schema `silsila`: `USAGE` on
the schema, `SELECT, INSERT, UPDATE, DELETE` on its tables, `USAGE, SELECT` on its sequences, and no
`INSERT, UPDATE, DELETE` on `silsila._migrations`. The append-only property does not depend on those grants. The
triggers above reject every `DELETE` and every `UPDATE` other than the close, the ticketed redaction and the head
advance, whatever privileges the role holds. A standalone host that wants least privilege can grant column-level
`UPDATE` instead: `GRANT INSERT, SELECT ON ALL TABLES IN SCHEMA silsila`, `GRANT UPDATE (tx_to_rev) ON
silsila.fact_versions`, `GRANT UPDATE (head_rev, head_committed_at_ms) ON silsila.namespaces`, and, for redaction,
`GRANT UPDATE (object_bool, object_int, object_float, object_text, object_time_ms, source_id, provenance,
redacted_rev, redacted_object, redacted_source, redacted_keys) ON silsila.fact_versions` and
`GRANT UPDATE (key, redacted_rev) ON silsila.nodes`.

### 9.3 `PgGraphStore`

```rust
// silsila-pg
pub struct PgGraphStore { pool: sqlx::PgPool }
impl PgGraphStore {
    pub async fn connect(pool: sqlx::PgPool) -> Result<Self, StoreError>;   // app role; does not migrate
}
pub const SCHEMA: &str = "silsila";
pub const EXPECTED_VERSION: i32 = 1;                                        // highest embedded migration
pub async fn migrate(owner: &sqlx::PgPool) -> Result<MigrationReport, MigrateError>;   // owner role; idempotent
pub async fn check_schema(app: &sqlx::PgPool) -> Result<SchemaStatus, MigrateError>;  // app role; read-only
pub async fn rewrite_redacted_tables(owner: &sqlx::PgPool) -> Result<(), StoreError>; // owner role; VACUUM (FULL)
pub struct MigrationReport { pub applied: Vec<i32>, pub already: Vec<i32> }
pub struct SchemaStatus { pub db_version: i32, pub expected: i32 }
#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
    #[error("migration {version} checksum differs from the applied one")] ChecksumMismatch { version: i32 },
    #[error("database schema silsila {db} is newer than this binary ({binary})")] DatabaseAhead { db: i32, binary: i32 },
    #[error("applied migrations are not contiguous: missing {missing}")] Gap { missing: i32 },
    #[error("migration {version} failed: SQLSTATE {sqlstate}")] Sql { version: i32, sqlstate: String },
    #[error("database unavailable")] Unavailable,
}
```

The migration API has the same shape as `zaamin-pg` (spec 01 §10.1) and follows spec 13 §3.4. `migrate` takes ONE
connection from the owner pool and, on it:
1. `SELECT pg_advisory_lock(hashtextextended('silsila._migrations', 0))`. Under daromadar's orchestrator this lock
   nests inside spec 10's outer migration lock (different keys).
2. Runs the bootstrap of §9.1.
3. Reads the applied rows. An applied version > `EXPECTED_VERSION` → `DatabaseAhead`. A recorded checksum different
   from the embedded file's → `ChecksumMismatch`. A non-contiguous set → `Gap`. In these cases nothing is applied.
4. For each embedded `crates/silsila-pg/migrations/NNNN_<name>.sql` not yet applied, in order: `BEGIN`, execute the
   file (`sqlx::raw_sql`; same **Probe** as spec 13 §3.3), insert `(version, name, checksum, applied_at_ms)`, `COMMIT`.
   `applied_at_ms` is `(extract(epoch from clock_timestamp())*1000)::bigint`. A failure rolls back that file and
   stops.
5. `pg_advisory_unlock(...)`, then returns the report.

`check_schema` returns `db_version = max(version)` from `silsila._migrations` (0 if the schema or table is absent).
The host compares it with `EXPECTED_VERSION` (spec 13 §3.4 startup rule, spec 10 §5.4 `status`).

All statements use runtime `sqlx::query` with binds (no compile-time macros, brief §3).

`append_revision` (one transaction, `READ COMMITTED`):
```sql
-- 1. dedupe
SELECT rev FROM silsila.revisions WHERE namespace_id = $1 AND idempotency_key = $2;       -- row -> Duplicate{rev}
-- 2. CAS on the head; the row lock serialises writers per namespace and makes commit order = rev order (SIL-2)
UPDATE silsila.namespaces SET head_rev = $3, head_committed_at_ms = $4
 WHERE namespace_id = $1 AND head_rev = $3 - 1 AND head_committed_at_ms <= $4;
-- 0 rows -> SELECT head_rev ...; ROLLBACK; RevisionConflict{expected: $3 - 1, actual}
-- (a unique violation on (namespace_id, idempotency_key) in step 3 from a racing writer -> ROLLBACK; re-run step 1)
-- 3. rows
INSERT INTO silsila.revisions (...) VALUES (...);
INSERT INTO silsila.predicates (...) SELECT * FROM UNNEST(...);          -- chunks of 1,000 rows
INSERT INTO silsila.nodes (...) SELECT * FROM UNNEST(...);
UPDATE silsila.fact_versions SET tx_to_rev = $3
 WHERE namespace_id = $1 AND version_id = ANY($5) AND tx_to_rev IS NULL;  -- rows_affected must equal closes.len()
INSERT INTO silsila.fact_versions (...) SELECT * FROM UNNEST(...);
COMMIT;
```
A mismatch in step 3's close count, an FK violation or a CHECK violation → `ROLLBACK` and `StoreError::Integrity`
(message built from ids, not from the driver's bind values). Every other driver error → `StoreError::Backend`.
`committed_at_ms` is supplied by the engine (§4.2), not read from the database clock: revision timestamps are data,
not lease deadlines, and the CAS keeps them monotone.

`redact` (one transaction, `READ COMMITTED`):
```sql
SELECT set_config('silsila.redact_ticket', $ticket, true);                -- true = local to this transaction
-- 1. dedupe and 2. CAS on the head: exactly as append_revision
-- 3. rows
INSERT INTO silsila.revisions (namespace_id, rev, committed_at_ms, kind, redact_ticket, redact_reason,
                               source_id, idempotency_key, attributes)
     VALUES ($1, $3, $4, 'redaction', $ticket, $reason, ...);
UPDATE silsila.fact_versions f
   SET object_bool = u.object_bool, object_int = u.object_int, object_float = u.object_float,
       object_text = u.object_text, object_time_ms = u.object_time_ms, source_id = u.source_id,
       provenance = u.provenance, redacted_rev = $3, redacted_object = u.redacted_object,
       redacted_source = u.redacted_source, redacted_keys = u.redacted_keys
  FROM UNNEST(...) AS u(version_id, object_bool, ...)
 WHERE f.namespace_id = $1 AND f.version_id = u.version_id AND f.redacted_rev IS NULL;  -- rows_affected = redacted.len()
UPDATE silsila.nodes n SET key = u.key, redacted_rev = $3
  FROM UNNEST(...) AS u(node_id, key)
 WHERE n.namespace_id = $1 AND n.node_id = u.node_id AND n.redacted_rev IS NULL;      -- rows_affected = redacted_nodes.len()
COMMIT;
```
Before step 3 the adapter reads the target rows `FOR UPDATE` and compares every non-content column with the batch
body. A difference, a row-count mismatch or a trigger rejection → `ROLLBACK` and `StoreError::Integrity`.

Physical removal on PostgreSQL. An UPDATE leaves the previous row version in the table file until it is vacuumed, and
in WAL and in backups. After a redaction for a leaked value, the host (spec 08 leak purge, spec 10 ops) runs, as the
owner role, `silsila_pg::rewrite_redacted_tables(owner)`, which executes `VACUUM (FULL) silsila.fact_versions` and
`VACUUM (FULL) silsila.nodes`, each in autocommit (`VACUUM` cannot run inside a transaction block). Both take an
exclusive lock for their duration, so `PgGraphStore` appends and loads wait meanwhile (arena reads do not).
**Probe:** confirm that `VACUUM FULL` writes new table files without the dead row versions and that a byte search of
the old relation files no longer finds the value after the rewrite (integration test `pg_redaction_physical`). WAL segments and backups are outside the
engine; the host's purge procedure handles them (spec 08 §9.2 step 6).

`load_namespace` and `revisions_since` run in one `REPEATABLE READ READ ONLY` transaction each, so the five tables are
read from one snapshot; `revisions_since` reads `head_rev` first and returns revisions `(after, min(after+limit, head)]`
using the `tx_from` / `tx_to` / `redacted` indexes.

## 10. `silsila-redb`

### 10.1 Layout

One redb database per host file (path chosen by the host), or `redb::backends::InMemoryBackend` via
`Builder::create_with_backend` for tests [research: deps Q3-redb]. All tables are `TableDefinition<&[u8], &[u8]>`
with silsila's own key encodings and value codec, so redb's built-in `Option<…>` encodings (changed in redb 5
[research: deps Q3-redb]) are never relied on.

| table | key | value |
|---|---|---|
| `silsila_meta` | `b"format"` | `u32 BE` = 1 |
| `silsila_ns` | `ns(16)` | codec `NamespaceRecord` + `head_rev u64` + `head_committed_at_ms i64` |
| `silsila_ns_name` | name bytes | `ns(16)` |
| `silsila_rev` | `ns(16) ‖ rev(8 BE)` | codec `RevisionInfo` (incl. `kind`, ticket id, reason) |
| `silsila_rev_key` | `ns(16) ‖ idempotency key bytes` | `rev(8 BE)` |
| `silsila_pred` | `ns(16) ‖ name bytes` | codec `PredicateDef` |
| `silsila_node` | `ns(16) ‖ node_id(16)` | codec `NodeRecord` (incl. `redacted_rev`) |
| `silsila_node_key` | `ns(16) ‖ len(kind) u16 BE ‖ kind ‖ key` | `node_id(16)` |
| `silsila_node_red` | `ns(16) ‖ redacted_rev(8 BE) ‖ node_id(16)` | empty |
| `silsila_fv` | `ns(16) ‖ version_id(16)` | codec `FactVersionBody` (incl. redaction mark) + `tx_to` (0 = none, else rev) |
| `silsila_fv_from` | `ns(16) ‖ tx_from(8 BE) ‖ version_id(16)` | empty |
| `silsila_fv_to` | `ns(16) ‖ tx_to(8 BE) ‖ version_id(16)` | empty |
| `silsila_fv_red` | `ns(16) ‖ redaction_rev(8 BE) ‖ version_id(16)` | empty; in-place redactions only (`tx_from < redaction_rev`) |

`ns(16)`, `node_id(16)`, `version_id(16)` are the UUID's 16 bytes. Every key starts with the namespace id, so a range
scan of one namespace can never return another namespace's rows.

### 10.2 Value codec (`silsila_core::codec`, shared so it is unit-tested in core)

`magic b"SL" ‖ codec_version u8 (=1) ‖ record_type u8`, then fields as `tag u8 ‖ len u32 BE ‖ bytes` in ascending tag
order; integers big-endian fixed width; strings UTF-8; `Option` absent = field omitted; maps as repeated `(key, value)`
field pairs sorted by key; `F64` as IEEE-754 bits; `Confidence` as `f32` bits. Unknown tags → `StoreError::Corrupt`.
`encode` then `decode` is the identity (proptest).

### 10.3 Operations

`RedbGraphStore::open(path) -> Result<Self, StoreError>`, `RedbGraphStore::in_memory() -> Result<Self, StoreError>`.
redb calls are synchronous and run in `tokio::task::spawn_blocking`. `append_revision` is one write transaction: read
`silsila_ns` head, check the idempotency key, check CAS and timestamp, check every reference (SIL-7) and every close
(exists, same namespace, `tx_to = 0`), write all rows and index entries, commit; any failed check aborts the transaction.
redb allows one write transaction at a time, which serialises appends. **Probe:** confirm that redb 5's default
durability fsyncs on commit and record the exact API in `crates/silsila-redb/testdata/probes/durability.md`.

`redact` is one write transaction with the same head, key and CAS checks. It requires each target to exist with no
mark and to match the batch body in every non-content field. It then overwrites the `silsila_fv` / `silsila_node`
values, deletes the old `silsila_node_key` entry, inserts the new one, and adds the `silsila_fv_red` /
`silsila_node_red` entries. Physical removal on redb: the overwritten value may stay in file pages that were freed but
not yet reused (to be confirmed by the probe below). `RedbGraphStore::compact(&self) -> Result<bool, StoreError>` wraps redb's
compaction (`compact(CompactionMode)` in redb 5 [research: deps Q3-redb]), and hosts call it after a redaction for a
leaked value. **Probe:** confirm the exact redb 5 compaction signature, and confirm that after compaction a byte search
of the file no longer finds the overwritten value (integration test `redb_redaction_physical`). If it is still found,
the fallback is a copy-migration into a fresh file through the trait, as for a major-version upgrade below.
`format` other than 1 → `StoreError::UnsupportedFormat`. A future redb major version may need a copy-migration
(open with the old crate version, re-append through the trait) [research: deps Q3-redb].

## 11. Errors (`silsila-core`)

```rust
#[derive(Debug, thiserror::Error)]
pub enum SilsilaError {
    #[error("namespace {0:?} not found")] NamespaceNotFound(NamespaceId),
    #[error("namespace name exists with different attributes")] NamespaceConflict,
    #[error("invalid name for {field}")] InvalidName { field: &'static str },
    #[error("invalid interval")] InvalidInterval,
    #[error("op {index}: {error}")] Op { index: usize, error: OpError },
    #[error("batch has {0} ops, over the limit")] BatchTooLarge(usize),
    #[error("revision {0:?} is after the head")] RevisionInFuture(Rev),
    #[error("query needs a subject or a node object")] QueryTooBroad,
    #[error("invalid PPR parameter {field}")] InvalidPprParams { field: &'static str },
    #[error("write contention after retries")] Contention,
    #[error("invalid redaction request: {field}")] InvalidRedaction { field: &'static str }, // ticket, marker, reason, limits
    #[error("corrupt namespace {namespace:?}: {detail}")] Corrupt { namespace: NamespaceId, detail: String },
    #[error(transparent)] Store(#[from] StoreError),
}

#[derive(Debug, thiserror::Error)]
pub enum OpError {
    #[error("unknown predicate {0}")] UnknownPredicate(String),
    #[error("predicate {0} already defined differently")] PredicateConflict(String),
    #[error("unknown node")] UnknownNode,
    #[error("unknown fact version {0:?}")] UnknownVersion(FactVersionId),
    #[error("object does not match the value type of {0}")] ValueTypeMismatch(String),
    #[error("selector not allowed for functional predicate {0}")] SelectorNotAllowed(String),
    #[error("invalid literal")] InvalidLiteral,
    #[error("invalid confidence")] InvalidConfidence,
    #[error("value too large: {field}")] TooLarge { field: &'static str },
}
```

## 12. Configuration

```rust
pub struct SilsilaConfig {
    pub max_ops_per_batch: usize,      // default 10_000
    pub max_text_literal_bytes: usize, // default 16_384
    pub max_query_limit: usize,        // default 10_000
    pub write_retries: u32,            // default 3
    pub ppr_defaults: PprDefaults,     // alpha 0.5, epsilon 1e-4, work_cap 10_000, direction Both, max_results 100
}
```
silsila reads no files and no environment; the host passes this struct (spec 15 maps its `daromadar.toml` keys, the
`[memory.ppr]` table of spec 10 §9.2, onto `PprDefaults`).

The tuning defaults (`alpha`, `epsilon`, `work_cap` here; §7.2) stay as written for v1. The slow-tier PPR checks
(§Tests) and spec 15's retrieval evaluation may change them. When that happens, the new value and the measurement
behind it are recorded in this spec (D-03-6).

## 13. Benchmarks (targets, not guarantees)

Fixture: `silsila_core::testkit::fixture::synthetic(FixtureSpec{ seed: 42, nodes: 100_000, node_edges: 500_000,
literal_facts: 200_000, predicates: 20 (5 functional), batch_ops: 1_000 })`, generated with an in-crate SplitMix64
PRNG (no `rand` dependency), preferential-attachment degree distribution, valid intervals spread over 5 years, 10 % of
facts later ended or corrected (so history and closed versions exist). Bench binaries live in
`crates/silsila-core/benches/` with `harness = false` and time with `std::time::Instant` under
`#[allow(clippy::disallowed_methods)]` (no bench framework dependency, decision D-03-9). Machine: the dev machine
(Intel Mac, macOS 26.7.3, brief §4c). Every target below is a benchmark target to be confirmed or revised after the
first measurement; none is a promise. `cargo bench -p silsila-core --features testkit --bench silsila` runs them and
prints a Markdown section; a full-fixture release run appends it, with the machine named
(`-- --machine "<name>"`), to `docs/bench/silsila.md`, the record of every measurement (decision D-03-25).

| benchmark | target |
|---|---|
| `ppr_push_current`: 20 seeds, `Current`/`At(now)`, α 0.5, ε 1e-4, cap 10,000 | warm p95 ≤ 20 ms [consult: codex Q7]; report p50 (sub-millisecond p50 is plausible but unverified [research: priorart C3b]) |
| `ppr_push_as_of`: same at `AsOfRev(head / 2)` | report only |
| `ppr_reference`: power iteration on the fixture | report only (expected far slower; offline use) |
| `facts_current_sp`: one (subject, predicate) at `Current` | warm p95 ≤ 50 µs |
| `facts_as_of`: one subject, `AsOfRev(head / 2)`, `ValidView::All` | report only |
| `write_100_asserts`: plan + apply, `MemGraphStore` | p95 ≤ 5 ms |
| `load_redb`: `load_namespace` + arena build of the fixture | ≤ 10 s |
| `load_pg`: same from PostgreSQL (integration machine) | ≤ 20 s |
| arena resident memory after load | report only |

The `ppr_push_*` benches also report top-20 agreement with `ppr_reference` (overlap ratio) and `truncated` rate.

## Tests

Fast tier (`cargo nextest run --workspace --lib`, no database, no files outside redb's in-memory backend; ≥ 95 % line
coverage for `silsila-core` and `silsila-redb` (spec 11 §6.1 `Fast95`, `silsila-redb` measured from its
`InMemoryBackend` lib tests); `silsila-pg` is a `Ratchet` crate measured in the integration job):

1. Model: `Interval::{new, contains, overlaps, touches, minus, hull}` exhaustive over small domains incl. `None` ends;
   `F64` rejects NaN/±inf and normalises −0.0; name regexes accept/reject tables; `Confidence` bounds.
2. Codec: proptest round-trip for every record type; unknown tag → `Corrupt`; field order canonical (same value → same
   bytes).
3. Worked examples §4.5 A–D as unit tests, asserting exact rows (object, valid, tx, cause, prior, evidence).
4. Per-op rules: each row of §4.4 incl. `SelectorNotAllowed`, `PredicateConflict`, `UnknownNode` for a `NodeId` of
   another namespace, value-type mismatch (incl. `Node{kind}` mismatch), no-op outcomes, `End` on future-dated
   versions untouched, `Retract` of closed version no-op.
5. Batch semantics: in-batch node/predicate creation used by later ops; self-cancellation (insert then close in one
   batch → no row, prior rewired); error at op k aborts whole batch (store `append_count` unchanged); empty batch with
   and without key.
6. **Full-grid oracle property test** (`proptest`, 256 cases fast / 10,000 slow). Domain: valid cells `0..16`
   (`to = None` ≡ end of domain), 3 subjects, predicates {2 Functional (one Node-typed, one Int), 1 Multi Node-typed},
   objects {3 nodes, ints 0..3}; sequences of 1..40 batches of 1..4 ops drawn from Assert / Correct (with and without
   value, bounded and unbounded) / End / Retract (ids picked from the engine's current versions) /
   RetractMatching, with 20 % exact duplicates of an earlier op, retroactive intervals (starting before every existing
   one) and future-dated intervals (starting after all others); clock advances 0..3 ms per batch (equal timestamps
   occur). The naive oracle keeps, per revision, a cell map `(s, p, t) → set of objects` with the cell semantics:
   Functional Assert/Correct-with-value sets `{o}` on `I`; Multi Assert adds `o` on `I`; Correct removes matching
   (≠ new) on `I` then adds new; End removes the object from `at` to the end of its contiguous run containing `at`;
   Retract by id removes the object on that version's interval; RetractMatching removes it on all cells. Assertions,
   for every revision `r ∈ 0..=head` and every cell `t`: `facts(s, p, AsOfRev(r), At(t))` objects = oracle; for every
   ms `m` in the clock range: `rev_at_time(m)` = oracle max rev with time ≤ m and `AsOfTime(m)` answers equal
   `AsOfRev(rev_at_time(m))`; oracle cells changed ⇒ `changed = true`, `changed = false` ⇒ cells unchanged; SIL-1 (diff
   of all rows before/after each batch: only `tx_to None → Some(rev)`), SIL-3, SIL-4 and SIL-5 at every revision
   (`verify_history`), SIL-6 (the full serialized `FactPage` / `EdgePage` / timeline answers at `AsOfRev(r)`, recorded
   right after r and compared field by field including `tx_to`, equal the answers at the end, with redaction markers
   as the only allowed difference).
7. Reload determinism: after each generated sequence, build a second `Graph` over the same `MemGraphStore`; every grid
   answer, `history`, `scan_versions` and a PPR result are bit-identical (SIL-8).
8. Commit protocol with `MemGraphStore` faults: `FailBeforeCommit` → error, arena unchanged, retry succeeds;
   `FailAfterCommit` → error, `needs_resync`, retry with the same key → `deduplicated: true` and arena equals store;
   `Conflict` (simulated foreign writer appending through a second `Graph`) → `catch_up` then success; persistent
   conflict → `Contention` after `write_retries`.
9. Concurrency: 8 tasks × 100 writes to one namespace on a multi-thread runtime → revs gapless, final state equals a
   sequential replay of the committed batches in rev order; readers running concurrently always observe a whole
   revision (no partial batch visible).
10. Namespace isolation: two namespaces with identical kinds, keys, predicates and facts; writes to A never change any
    answer or PPR in B; seeds from B passed to A appear in `unknown_seeds`; `NodeRef::Id` from B in an A batch →
    `UnknownNode`.
11. PPR mass and bounds (random graphs ≤ 200 nodes, random weights/confidences/directions/views, incl. cycles,
    self-loops, dangling nodes, isolated seeds): `|mass_settled + residual_total − 1| ≤ 1e-9`; vs `ppr_reference`
    (tol 1e-14): `p ≤ π + 1e-12` componentwise and `|‖π − p‖₁ − residual_total| ≤ 1e-9`; ranking guarantee of §7.4;
    with ε = 1e-12 and no cap: `max |π − p| ≤ 1e-9`; untruncated runs satisfy `r(v) < thresh(v)` for all v.
12. PPR behaviour: work cap → `truncated`, `work ≤ work_cap`; determinism (two calls bit-identical; reload
    bit-identical); `Out` vs `In` vs `Both` on a directed chain; isolated seed keeps all settled mass;
    `predicate_weights` 0 excludes; recency lowers older edges and respects `min_factor`; literal facts never become
    nodes; edges closed at rev r used at `AsOfRev(r−1)` but not at `Current`; a run at `AsOfRev(r)` or `AsOfTime` is
    bit-identical, `work` included, before and after later revisions add edges around the seeds, close an edge and
    add a literal (`as_of_ppr_is_unchanged_by_later_writes`, D-03-26); unknown seeds reported; invalid params →
    `InvalidPprParams`.
13. Queries: ordering contracts of §5.3; `QueryTooBroad`; `RevisionInFuture`; `timeline` window; `induced_facts`;
    `revision_changes` equals the appended batch; `scan_versions` pagination covers every version exactly once;
    `as_of_projection_hides_later_close`: insert V at rev 2. Record `facts`, `timeline`, `neighbours` and
    `induced_facts` at `AsOfRev(2)`. Close V at rev 3. The same four answers are bit-identical (`tx_to = None`), and
    `history` shows `tx_to = Some(3)`.
14. Loader validation: hand-corrupted snapshots (gap in revs, `tx_to ≤ tx_from`, two overlapping current functional
    versions, dangling subject) → `Corrupt`.
15. `assert_graph_store_contract!(mem, …)` on `MemGraphStore`; `assert_graph_store_contract!(redb_mem, …)` on
    `RedbGraphStore::in_memory()`.
16. Redaction rules (§4.8): each row of the replacement table (text marker; Int/Float/Bool/Time placeholders; node
    object not replaced; `source_id`; `AttrSelector::{None, All, Only, AllExcept}`; node key becomes
    `<marker>:<node id>` and the old key no longer resolves, a later `Ensure` with it creates a new node);
    `Expand::SameObject` covers `Trimmed`, `Ended`, `Reaffirmed` and `Merged` copies in any tx state and nothing of
    another `(subject, predicate)`; `Expand::Exact` covers only the listed ids; already redacted targets are reported and
    unchanged; unknown or foreign ids → `Op{ index, UnknownVersion | UnknownNode }`; invalid ticket id, marker or reason
    → `InvalidRedaction`; over-limit expansion → `BatchTooLarge`; idempotency key retry → `deduplicated`;
    `redact_version` equals the expanded `redact` call; `revision(rev).kind` is `Redaction{ ticket_id, reason }`.
17. Redaction semantics: after redacting a text version, a functional `Assert` overlapping it closes it and its
    `Trimmed` remainders carry the marker and mark; an `End` remainder does too; a Multi `Assert` of the original text
    overlapping the redacted interval creates a new separate version (never merged, SIL-5 under `same_object`);
    `Exactly(original text)` and the `FactQuery` object filter never match a redacted version; two redacted versions
    with the same placeholder never merge; PPR results on node-object edges are bit-identical before and after a
    provenance-only redaction.
18. **Redaction property test** (`proptest`, 128 cases fast / 2,000 slow): a random sequence as in item 6 with text
    literals drawn from a small set that contains one canary string. At a random point, redact every version whose
    text or provenance holds the canary (found by `scan_versions`) and every node whose key holds it (found by
    `scan_nodes`), with `Expand::SameObject`. The sequence then continues without naming redacted content (SIL-9):
    its text literals and the sources of its text facts come from a second small set, disjoint from the first and
    from the marker; nodes are named by id; its duplicates repeat only ops made after the redaction (D-03-27); facts
    of the other predicates keep their pools, since none of them holds the canary. Assertions: (a) SIL-9: for every
    revision r and grid cell, the visible version ids equal those of a twin engine that ran the same sequence without
    the redaction (the twin's revisions after the redaction point shift by one, and the test maps revisions
    accordingly); (b) no read API at any revision, no `revisions_since` batch and no `load_namespace` snapshot holds the
    canary, including remainders created after the redaction; (c) reload determinism (item 7) holds; (d)
    `verify_history` passes.
19. `MemGraphStore` faults on `redact`: `FailBeforeCommit` → arena unchanged and retry succeeds; `FailAfterCommit` →
    retry with the same key → `deduplicated`, arena equals store.

Slow tier (`slow` nextest profile, tests under `::slow::`):
1. Oracle property test (item 6) with 10,000 cases, valid domain `0..64`, 6 subjects, sequences up to 200 batches.
2. PPR on the 100k / 500k fixture: mass check, `p ≤ π` vs `ppr_reference` (tol 1e-12), ranking guarantee, reported top-20
   agreement.
3. `verify_history` on the full fixture.
4. Bench smoke: each benchmark of §13 runs once at 1 % fixture size to keep the bench code compiling and correct.
5. Redaction property test (fast item 18) with 2,000 cases.

Integration tier (`tests/` targets; `SILSILA_IT_PG_URL`, falling back to `DAROMADAR_IT_PG_URL`;
`SILSILA_IT_REQUIRED=1` or `DAROMADAR_IT_REQUIRED=1` turns a missing service into a failure (spec 11 §5.3); redb
tests need no variable):
1. `assert_graph_store_contract!(pg, …)` against PostgreSQL ≥ 16 after `silsila_pg::migrate`; migrations
   idempotent and checksum-verified (`ChecksumMismatch` on an edited applied file, `DatabaseAhead` on a recorded
   version above `EXPECTED_VERSION`); `check_schema` as an app role reports 0 before and `EXPECTED_VERSION` after;
   with spec 13 §4.3's generic grants applied to an app role, that role's `DELETE` and non-permitted `UPDATE`s are
   still rejected by the triggers (`pg_generic_grants_append_only`).
2. `assert_graph_store_contract!(redb_file, …)` on a temp-dir file; reopen after drop preserves everything.
3. pg guards: direct SQL `UPDATE` of any non-`tx_to_rev` column, second close, `DELETE` on any table, head update that
   skips a revision → rejected by triggers; cross-namespace FK insert rejected; `pg_rejects_non_finite_float`.
   Redaction guards (`pg_redaction_guards`): UPDATE of `object_text` or `nodes.key` without `silsila.redact_ticket` →
   rejected; with a ticket that differs from the revision's, or naming a `write` revision → rejected; a redaction
   UPDATE that also changes `valid_from_ms`, `object_kind` or `tx_to_rev` → rejected; a second redaction of the same
   row → rejected; closing an already redacted version → accepted.
3a. Physical removal probes: `pg_redaction_physical` (redact a canary, `rewrite_redacted_tables`, byte-search the
   relation files found through `pg_relation_filepath`, which needs a local server) and `redb_redaction_physical`
   (redact, `compact`, byte-search the file). Each records its result under `crates/silsila-*/testdata/probes/`.
4. Two `PgGraphStore` clients appending to one namespace concurrently: exactly one wins each rev; the loser gets
   `RevisionConflict`; `Graph::write` on both converges via `catch_up`.
5. Oracle property test (item 6) with 64 cases through `PgGraphStore` and redb-file stores, then reload and grid
   compare.
6. `load_pg` and `load_redb` timings on the fixture recorded (reported, gated only by the targets once confirmed).

## Out of scope for v1

- Node merge / entity resolution (`same_as` handling); a host may model aliases as facts.
- Deleting rows or namespaces. Removing stored content is done by redaction (§4.8), which is in scope.
- Redacting revision labels (`source_id`, `idempotency_key`, `attributes`), predicate descriptions, node kinds and
  namespace attributes (§3: hosts must not put content there).
- Content search inside the engine (hosts scan with `scan_versions` / `scan_nodes`).
- Removing values from PostgreSQL WAL or from backups (host procedure, spec 08 §9.2).
- Multi-process write throughput: correctness under several writers is covered by CAS, but only one writer process is
  expected (brief §1).
- Changing a predicate's cardinality or value type in place.
- Incremental snapshots of the arena on disk (load always rebuilds from the store).

## Decisions taken in this spec

- D-03-1 No `petgraph` and no `arc-swap`: an index arena behind `std::sync::RwLock`, `Arc`-shared version bodies.
- D-03-2 Node attributes are not a separate table: every mutable node property is a fact with a literal object, so the
  brief's five `silsila.` tables (namespaces, nodes, fact_versions, predicates, revisions) cover versioned attributes.
  Nodes hold only immutable identity (`kind`, `key`, `created_rev`).
- D-03-3 Predicate definitions are immutable (redefinition with differences is an error), which avoids versioning them.
- D-03-4 Writes are serialised per namespace (superset of per (namespace, subject, predicate)); the store enforces a
  compare-and-set on `head_rev`; conflicts trigger `catch_up` and up to 3 retries.
- D-03-5 Revision timestamps come from the injected engine `Clock`, clamped to be non-decreasing; the DB clock is not
  used for revisions.
- D-03-6 PPR defaults: α (restart) 0.5 following HippoRAG's damping 0.5, ε 1e-4, work cap 10,000 adjacency entries,
  direction `Both`, confidence weighting on, recency off unless the caller passes `now` and a half-life; recency anchor
  is `evidence_at_ms`. All three numeric defaults stay configurable (`PprRequest`, `PprDefaults`). They stay as
  written for v1. The slow-tier checks and spec 15's retrieval evaluation may change them, and the change is recorded
  here (§12). This settles the former open question 1 (resolution sheet B3).
- D-03-7 Functional `Assert` overrides every other value over its whole interval, including future-dated values; a
  bounded interval is the way to assert "until".
- D-03-8 Same-object versions are merged when they touch or overlap (SIL-5); a contained re-assertion from the same
  source with the same confidence is a no-op; otherwise it creates a `Reaffirmed` version.
- D-03-9 Benchmarks use `harness = false` binaries with `std::time::Instant`; no benchmark framework dependency.
- D-03-10 The contract macro, fixture generator and `MemGraphStore` fault injection live behind a `testkit` feature of
  `silsila-core`, which only dev edges may enable (spec 00 R8 covers `testkit`); redb's in-memory backend counts as
  fast tier.
- D-03-11 Integration tests read `SILSILA_IT_PG_URL`, falling back to `DAROMADAR_IT_PG_URL`, and
  `SILSILA_IT_REQUIRED`, falling back to `DAROMADAR_IT_REQUIRED`, so the engine can be tested standalone (spec 11
  §5.3 engine naming rule).
- D-03-12 Isolation unit is the namespace; the engine has no workspace column. A host maps its own tenants to
  namespace NAMES and resolves them with `Graph::create_namespace` (idempotent by name), keeping the engine-generated
  `NamespaceId`s. A host never supplies a `NamespaceId`. Names allow only `[a-z0-9_.:-]` (no `/`); spec 15 uses
  `daromadar.<workspace_id>.main` and `daromadar.<workspace_id>.quarantine`. The entry point type is `Graph` (there is no
  `Engine` type), and `Space` is the per-namespace handle.
- D-03-13 `GraphStore` uses `async_trait` (object safety); `Space` reads are synchronous.
- D-03-14 No crate added beyond the brief's `silsila-core`, `silsila-pg`, `silsila-redb`.
- D-03-15 Redaction is in v1 (was open question 1). The brief is silent; the decision follows brief §10, which requires a
  leaked secret to be purgeable without breaking history. `Space::redact` / `Space::redact_version` and
  `GraphStore::redact` append a `Redaction` revision that replaces the whole content of the selected fields (literal
  object, `provenance.source_id`, provenance attribute values, node key) with a host-chosen marker. Identity,
  intervals, tx revisions, confidence, evidence, cause and prior are kept, and visibility is unchanged (SIL-9).
  Redaction is final, at most once per version or node. It is the second permitted in-place write next to closing
  `tx_to` (SIL-1 b).
- D-03-16 Redaction is reachable only through its own API, never through `WriteBatch`. In silsila-pg the update
  triggers allow it only when the transaction-local setting `silsila.redact_ticket` equals the ticket stored on the
  redaction revision. This setting is an accident guard, not access control.
- D-03-17 Non-text literal objects are redacted to fixed per-type placeholders (`0`, `0.0`, `false`, epoch 0) so that the
  predicate's value type and the storage CHECKs still hold. The `RedactionMark` tells readers the value is a
  placeholder, and `same_object` treats a redacted object as equal to nothing, so a redacted version never merges,
  matches a selector or reappears through a later assertion.
- D-03-18 `Expand::SameObject` is the default, because remainders and merges copy the object and provenance into new
  versions. Redacting one version alone would leave copies behind.
- D-03-19 Physical removal is a separate host step: `silsila_pg::rewrite_redacted_tables` (`VACUUM (FULL)`, owner
  role) and `RedbGraphStore::compact`, both confirmed by probes. WAL and backups are the host's purge procedure
  (spec 08).
- D-03-20 `Space::scan_nodes` was added next to `scan_versions` so hosts can scan node keys (redaction discovery,
  export).
- D-03-21 The one host-facing redaction API is `Space::redact_version(version: FactVersionId, ticket: RedactTicket)`,
  with marker and reason inside the ticket (resolution sheet A9). Specs 08 and 15 use that exact name and signature.
  `Space::redact` is its general form, and `GraphStore::redact` is the store commit, which hosts do not call.
- D-03-22 `silsila-pg`'s migration API has the same shape as `zaamin-pg`'s: `SCHEMA`, `EXPECTED_VERSION`, free
  functions `migrate(owner)` and `check_schema(app)`, `MigrationReport`, `SchemaStatus` and `MigrateError`. It uses
  the per-schema advisory-lock key `hashtextextended('silsila._migrations', 0)`, and the bootstrap runs outside the
  numbered files (spec 13 §3.4, spec 10 §5.4). `rewrite_redacted_tables` is also a free function on the owner pool.
- D-03-23 `silsila-pg` defines no grant routine: daromadar applies spec 13 §4.3's generic engine rule to schema
  `silsila` (resolution sheet A14). The append-only guarantees come from the triggers of §9.2, not from grants.
- D-03-24 View-scoped reads project `tx_to` to `None` so that as-of answers are reproducible (SIL-6). Stored close
  revisions are exposed only through `history`, `scan_versions` and `revision_changes`. An explicit `Unknown` marker
  was rejected because it would still differ from the answer recorded at r. [consult: codex round2 #13]
- D-03-25 Benchmark results are recorded in `docs/bench/silsila.md`, as spec 02 §23 records nuqta's in
  `docs/bench/nuqta.md`; §13 named the targets but not where a measurement goes (M3a review, 2026-12-03). The bench
  binary appends one Markdown section per full-fixture release run (`--record` for a smaller run): the machine as
  named by `--machine`, the build profile, the fixture size, p50 and p95 per benchmark with its p95 target and
  whether the run met it, and the `truncated` rate and top-20 agreement of both `ppr_push_*` benches. A target that
  a recorded run confirms or revises is updated in §13. `load_redb` and `load_pg` (integration item 6) go to the
  same file.
- D-03-26 PPR at `AsOfRev(r)` and `AsOfTime` scans and counts only the index entries with `tx_from ≤ r` (§7.3
  `deg_hint`), so SIL-6 holds for `Space::ppr` as for every other read (M3a review round 3, 2026-12-03). The earlier
  text counted the whole `by_subject[u]` / `by_object[u]` lists, so `thresh`, the work charged to `work_cap` and with
  them the scores grew with versions inserted after r; that broke SIL-6 and spec 15 D32's reproducible as-of recall.
  Versions are positioned in `(tx_from, id)` order and both lists are in position order, so the entries that exist
  at r are a prefix found by binary search. The count is still "entries scanned", as the work cap needs: closed and
  invisible versions inside the prefix are scanned and counted, but their number is fixed once r is committed.
  Counting only the versions visible in the view was rejected: an as-of push could then scan any number of closed
  versions without charging them to `work_cap`. `Current` keeps its current indexes, so a run at `AsOfRev(head)` may
  differ from the same run at `Current`; both are deterministic (SIL-8).
- D-03-27 SIL-9's twin equality (same visible version and node ids with or without a redaction) is scoped to the
  revisions before the first later write that names redacted content, and fast item 18 continues its sequence without
  naming any; agent's choice (the lead, 2026-12-03), from the M3a review. As first written, SIL-9 promised equal ids
  at every revision, which D-03-17 and §4.8 rule out: after a redaction a re-asserted literal no longer merges with
  or matches the redacted version, a re-used source no longer makes a contained re-assertion a no-op (§4.3,
  D-03-8), and an `Ensure` with the old key creates a new node. Keeping equal ids would mean keeping the old value
  to compare against, which is what redaction exists to remove (INV-02). No engine code or test assertion changes:
  item 18 already used a disjoint suffix, items 16 and 17 test the re-assertion and old-key cases themselves, and
  every content guarantee of SIL-9 (no read, batch or snapshot returns redacted content, at any revision, including
  later remainders) holds without a scope.

## Changes from the Gemini draft

- Contradiction rule replaced. The draft set `valid_until_ms` and `invalidated_at_ms` on the old edge in place, which
  hides "what was true last year" from current queries and rewrites what was believed earlier; now old versions are
  closed in transaction time (`tx_to` set once) and trimmed remainders are inserted [research: priorart C1, C2]
  [consult: codex Q6] [consult: agy Q6].
- Transaction time is a commit-ordered revision counter with a time → revision map, not `recorded_at_ms` wall-clock
  stamps; `BIGSERIAL seq_no` delta tailing removed (sequences commit out of order) [research: priorart B3c, C2]
  [consult: codex Q3].
- Same-object re-assertion no longer overwrites `recorded_at_ms` and `weight`; it is a no-op or a new `Reaffirmed`
  version [consult: agy Part 1 specs/03].
- Cardinality moved from each edge to a per-namespace predicate registry; objects may be typed literals, not only nodes
  [consult: codex Q6] [consult: agy Q6].
- Retract (belief withdrawn), End (validity ended) and bounded Correct are distinct operations.
- `workspace_id` and `source_run_id` / `source_trace_id` removed from the engine: isolation is by namespace, provenance
  is a generic `source_id` + opaque attributes (engine purity, brief §2).
- Composite `(namespace_id, …)` foreign keys replace single-column FKs that let edges reference nodes of other
  workspaces; interval CHECKs and append-only triggers added [consult: codex Part 1 specs/03].
- "<200 µs PageRank" with 20 power iterations removed; forward push with ε, work cap and residual reporting is the live
  algorithm, power iteration is the reference; latency is a benchmark target on a named machine
  [research: priorart C3a, C3b] [consult: codex Q7] [consult: agy Q7].
- Whole-graph `ArcSwap` copy-on-write of a `petgraph::StableDiGraph` replaced by a per-namespace `RwLock` arena
  [consult: codex Q7] [consult: agy Q7].
- Token-budget packing (`chars / 4 + 4`, Markdown context block) and the graph/vector composition (draft §4) moved to
  spec 15; a character heuristic cannot enforce a token limit [consult: codex Part 1 specs/03].
- The draft's property test only checked the diagonal `ledger_ms = valid_ms`; replaced by the full (valid × revision)
  grid against a naive oracle, including retroactive, future-dated, bounded and duplicate operations
  [consult: codex Part 1 specs/03, Q6].
- Added `silsila-redb` and the `GraphStore` contract macro; tables live in schema `silsila` instead of `silsila_*` in
  the public schema (brief §3, §4b).
- "converges in ≤ 20 iterations" claim dropped: damping 0.85 gives no such guarantee at 1e-5 [consult: codex Q7].
- Names: `munshi-memory` → `daromadar-memory`, `suraagh` → `nuqta` (brief D2, D3).
- Added ticketed redaction (§4.8, SIL-9). The draft had no way to remove a value stored by mistake while keeping
  history. Specs 08 (leak purge) and 15 (memory purge) call `Space::redact_version` (brief §10).

## Open questions

None. The former open question 1 (PPR α default) is settled by D-03-6.
