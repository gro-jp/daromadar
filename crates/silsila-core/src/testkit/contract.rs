//! The `GraphStore` contract (spec 03 §8.1): [`ContractEnv`], the cases and
//! [`assert_graph_store_contract!`](crate::assert_graph_store_contract).
//!
//! Every case is an `async fn(&ContractEnv)` in [`cases`]; the macro generates one `#[tokio::test]` per case, each
//! evaluating the factory expression once. The same cases run against `MemGraphStore` in this crate's fast tier,
//! against `RedbGraphStore` (silsila-redb) and against `PgGraphStore` (silsila-pg, integration tier), so every
//! store agrees on the store-level rules of spec 03 §8.
//!
//! Usage (the calling crate needs `tokio` with the `macros` and `rt` features; the factory may also yield
//! `Option<ContractEnv>`, where `None` skips the case, e.g. when an integration database is not configured):
//!
//! ```text
//! silsila_core::assert_graph_store_contract!(mem, async {
//!     silsila_core::testkit::ContractEnv {
//!         store: std::sync::Arc::new(silsila_core::MemGraphStore::new()),
//!         nonce: "t1".into(),
//!     }
//! });
//! ```

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::sync::Arc;

use crate::model::{
    Cardinality, Confidence, EpochMs, F64, FactObject, FactVersionBody, FactVersionId, Interval,
    Literal, NamespaceId, NamespaceName, NamespaceRecord, NodeId, NodeKey, NodeKind, NodeRecord,
    PredicateDef, PredicateName, Provenance, RedactionMark, Rev, RevisionInfo, RevisionKind,
    ValueType, VersionCause,
};
use crate::store::{AppendOutcome, CreateOutcome, GraphStore, RevisionBatch};

/// What a store under contract test provides. Every case names its namespaces `ct-<case>-<nonce>` and filters
/// `list_namespaces` by the nonce, so cases may share one database.
#[derive(Clone)]
pub struct ContractEnv {
    /// The store under test.
    pub store: Arc<dyn GraphStore>,
    /// Makes namespace names unique per run: lowercase letters and digits, at most 32 bytes.
    pub nonce: String,
}

impl Debug for ContractEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContractEnv")
            .field("nonce", &self.nonce)
            .finish_non_exhaustive()
    }
}

/// Creation time of every contract namespace: 2026-01-01T00:00:00Z.
pub const CONTRACT_T0: i64 = 1_767_225_600_000;

fn ok<T, E: Debug>(r: Result<T, E>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what}: {e:?}"),
    }
}

fn fnv(s: &str, seed: u64) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325 ^ seed, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// A namespace record `ct-<case><tag>-<nonce>` with an id derived from the name.
fn record(env: &ContractEnv, case: &str, tag: &str) -> NamespaceRecord {
    let name = format!("ct-{case}{tag}-{}", env.nonce);
    let mut attributes = BTreeMap::new();
    attributes.insert("case".to_owned(), case.to_owned());
    NamespaceRecord {
        id: NamespaceId(uuid::Uuid::from_u64_pair(fnv(&name, 1), fnv(&name, 2))),
        name: ok(NamespaceName::new(name), "namespace name"),
        created_at_ms: EpochMs(CONTRACT_T0),
        attributes,
    }
}

async fn create(env: &ContractEnv, case: &str, tag: &str) -> NamespaceRecord {
    let rec = record(env, case, tag);
    let out = ok(env.store.create_namespace(&rec).await, "create_namespace");
    assert_eq!(out, CreateOutcome::Created, "fresh namespace {}", rec.name);
    rec
}

fn uid(n: u64) -> uuid::Uuid {
    uuid::Uuid::from_u128(0x5151_0000_0000_7000_8000_0000_0000_0000 | u128::from(n))
}

fn vid(n: u64) -> FactVersionId {
    FactVersionId(uid(n))
}

fn nid(n: u64) -> NodeId {
    NodeId(uid(n))
}

fn pname(s: &str) -> PredicateName {
    ok(PredicateName::new(s), "predicate name")
}

fn node(n: u64, rev: u64, key: &str) -> NodeRecord {
    NodeRecord {
        id: nid(n),
        kind: ok(NodeKind::new("Thing"), "kind"),
        key: ok(NodeKey::new(key), "key"),
        created_rev: Rev(rev),
        redacted_rev: None,
    }
}

fn pred(name: &str, rev: u64, card: Cardinality, vt: ValueType) -> PredicateDef {
    PredicateDef {
        name: pname(name),
        cardinality: card,
        value_type: vt,
        description: format!("contract predicate {name}"),
        defined_rev: Rev(rev),
    }
}

fn info(rev: u64, t: i64) -> RevisionInfo {
    RevisionInfo {
        rev: Rev(rev),
        committed_at_ms: EpochMs(t),
        kind: RevisionKind::Write,
        source_id: "contract".into(),
        idempotency_key: None,
        attributes: BTreeMap::new(),
    }
}

fn batch(ns: &NamespaceRecord, rev: u64) -> RevisionBatch {
    let t = CONTRACT_T0 + i64::try_from(rev).unwrap_or(0) * 10;
    RevisionBatch::empty(ns.id, info(rev, t))
}

fn body(id: u64, subject: u64, p: &str, object: FactObject, rev: u64) -> FactVersionBody {
    FactVersionBody {
        id: vid(id),
        subject: nid(subject),
        predicate: pname(p),
        object,
        valid: Interval::since(EpochMs(0)),
        tx_from: Rev(rev),
        confidence: Confidence::ONE,
        evidence_count: 1,
        evidence_at_ms: EpochMs(CONTRACT_T0),
        cause: VersionCause::Asserted,
        prior: None,
        provenance: Provenance::new("e1"),
        redaction: None,
    }
}

fn text(s: &str) -> FactObject {
    FactObject::Literal(Literal::Text(s.to_owned()))
}

async fn append(env: &ContractEnv, b: &RevisionBatch) {
    let out = ok(env.store.append_revision(b).await, "append_revision");
    assert_eq!(
        out,
        AppendOutcome::Appended,
        "append of revision {}",
        b.info.rev.0
    );
}

async fn head(env: &ContractEnv, ns: &NamespaceRecord) -> Rev {
    ok(env.store.head(ns.id).await, "head")
}

fn is_integrity<T: Debug>(r: &Result<T, crate::StoreError>) -> bool {
    matches!(r, Err(crate::StoreError::Integrity(_)))
}

/// Revision 1 of most cases: predicates `label` (Functional, text) and `link` (Multi, node), nodes 1..=3.
fn setup_batch(ns: &NamespaceRecord) -> RevisionBatch {
    let mut b = batch(ns, 1);
    b.predicates = vec![
        pred("label", 1, Cardinality::Functional, ValueType::Text),
        pred(
            "link",
            1,
            Cardinality::Multi,
            ValueType::Node { kind: None },
        ),
    ];
    b.nodes = vec![node(1, 1, "one"), node(2, 1, "two"), node(3, 1, "three")];
    b
}

/// The redacted form of `b`: literal object, source id and the attributes in `keys` replaced by the marker.
fn redacted(b: &FactVersionBody, rev: u64, keys: &[&str]) -> FactVersionBody {
    let mut r = b.clone();
    let object = matches!(b.object, FactObject::Literal(_));
    if let FactObject::Literal(l) = &b.object {
        r.object = FactObject::Literal(l.placeholder(crate::DEFAULT_MARKER));
    }
    r.provenance.source_id = crate::DEFAULT_MARKER.into();
    for k in keys {
        if let Some(v) = r.provenance.attributes.get_mut(*k) {
            *v = crate::DEFAULT_MARKER.into();
        }
    }
    r.redaction = Some(RedactionMark {
        rev: Rev(rev),
        object,
        source_id: true,
        attribute_keys: keys.iter().map(|k| (*k).to_owned()).collect(),
    });
    r
}

fn redaction_batch(ns: &NamespaceRecord, rev: u64) -> RevisionBatch {
    let mut b = batch(ns, rev);
    b.info.kind = RevisionKind::Redaction {
        ticket_id: "T-1".into(),
        reason: "contract redaction".into(),
    };
    b
}

fn redacted_node(n: &NodeRecord, rev: u64) -> NodeRecord {
    NodeRecord {
        key: ok(
            NodeKey::new(format!("{}:{}", crate::DEFAULT_MARKER, n.id)),
            "key",
        ),
        redacted_rev: Some(Rev(rev)),
        ..n.clone()
    }
}

/// Setup of the redaction cases: rev 1 the usual setup plus a node with a secret key, rev 2 a text version with
/// secret provenance, rev 3 closes it, rev 4 redacts it (and the node). Returns (namespace, original body,
/// original secret node, redaction batch).
async fn redaction_setup(
    env: &ContractEnv,
    case: &str,
    secret: &str,
) -> (NamespaceRecord, FactVersionBody, NodeRecord, RevisionBatch) {
    let ns = create(env, case, "").await;
    let mut b1 = setup_batch(&ns);
    let secret_node = node(9, 1, &format!("key {secret}"));
    b1.nodes.push(secret_node.clone());
    append(env, &b1).await;
    let mut v1 = body(10, 1, "label", text(&format!("text {secret}")), 2);
    v1.provenance.source_id = format!("src {secret}");
    v1.provenance
        .attributes
        .insert("a".into(), format!("attr {secret}"));
    v1.provenance.attributes.insert("b".into(), "keep".into());
    let mut b2 = batch(&ns, 2);
    b2.inserts = vec![v1.clone()];
    append(env, &b2).await;
    let mut b3 = batch(&ns, 3);
    b3.closes = vec![v1.id];
    append(env, &b3).await;
    let mut r4 = redaction_batch(&ns, 4);
    r4.redacted = vec![redacted(&v1, 4, &["a"])];
    r4.redacted_nodes = vec![redacted_node(&secret_node, 4)];
    let out = ok(env.store.redact(&r4).await, "redact");
    assert_eq!(out, AppendOutcome::Appended);
    (ns, v1, secret_node, r4)
}

/// The contract cases, one `async fn(&ContractEnv)` each (generated tests call them by name).
#[doc(hidden)]
pub mod cases {
    use super::*;

    /// Second create with the same name → `Existing(record)` with the original id.
    pub async fn create_idempotent(env: &ContractEnv) {
        let rec = create(env, "create_idempotent", "").await;
        let mut again = rec.clone();
        again.id = NamespaceId(uid(99));
        again.attributes.insert("other".into(), "x".into());
        let out = ok(env.store.create_namespace(&again).await, "second create");
        assert_eq!(out, CreateOutcome::Existing(rec.clone()));
        let found = ok(env.store.namespace_by_name(&rec.name).await, "by name");
        assert_eq!(found, Some(rec.clone()));
        let listed: Vec<NamespaceRecord> = ok(env.store.list_namespaces().await, "list")
            .into_iter()
            .filter(|r| r.name.as_str().ends_with(&format!("-{}", env.nonce)))
            .collect();
        assert!(listed.contains(&rec));
        assert!(
            listed.windows(2).all(|w| w[0].name < w[1].name),
            "sorted by name"
        );
        assert_eq!(head(env, &rec).await, Rev(0));
        let missing = ok(
            NamespaceName::new(format!("ct-missing-{}", env.nonce)),
            "name",
        );
        assert_eq!(
            ok(env.store.namespace_by_name(&missing).await, "by name"),
            None
        );
        let unknown = NamespaceId(uid(98));
        assert!(matches!(
            env.store.head(unknown).await,
            Err(crate::StoreError::NamespaceNotFound(_))
        ));
        assert!(matches!(
            env.store.load_namespace(unknown).await,
            Err(crate::StoreError::NamespaceNotFound(_))
        ));
        assert!(matches!(
            env.store.revisions_since(unknown, Rev(0), 1).await,
            Err(crate::StoreError::NamespaceNotFound(_))
        ));
    }

    /// Revisions 1..=5 append; `load_namespace` round-trips every field.
    pub async fn append_sequence(env: &ContractEnv) {
        let ns = create(env, "append_sequence", "").await;
        let thing = ok(NodeKind::new("Thing"), "kind");
        let mut batches = Vec::new();
        let mut b1 = batch(&ns, 1);
        b1.info.idempotency_key = Some("seq-1".into());
        b1.info.attributes.insert("k".into(), "v ✓".into());
        b1.predicates = vec![
            pred("b", 1, Cardinality::Functional, ValueType::Bool),
            pred("f", 1, Cardinality::Functional, ValueType::Float),
            pred("i", 1, Cardinality::Multi, ValueType::Int),
            pred(
                "n",
                1,
                Cardinality::Multi,
                ValueType::Node { kind: Some(thing) },
            ),
            pred("s", 1, Cardinality::Functional, ValueType::Text),
            pred("t", 1, Cardinality::Functional, ValueType::Time),
        ];
        b1.nodes = vec![node(1, 1, "ünïcødé ✓ 日本"), node(2, 1, "two")];
        batches.push(b1);
        let mut b2 = batch(&ns, 2);
        let mut v1 = body(10, 1, "n", FactObject::Node(nid(2)), 2);
        v1.valid = Interval {
            from: EpochMs(i64::MIN),
            to: Some(EpochMs(i64::MAX)),
        };
        v1.confidence = ok(Confidence::new(0.25), "confidence");
        v1.evidence_count = 3;
        v1.provenance.attributes.insert("run".into(), "r-1".into());
        v1.provenance
            .attributes
            .insert("trust".into(), "untrusted ✓".into());
        let v2 = body(11, 1, "s", text("ünïcødé ✓ 日本 \u{1F600}"), 2);
        let float = Literal::Float(ok(F64::new(1.5e-300), "f64"));
        let v3 = body(12, 1, "f", FactObject::Literal(float), 2);
        let v4 = body(13, 1, "i", FactObject::Literal(Literal::Int(i64::MIN)), 2);
        let mut v4b = body(14, 1, "i", FactObject::Literal(Literal::Int(i64::MAX)), 2);
        v4b.valid = Interval {
            from: EpochMs(-5),
            to: Some(EpochMs(7)),
        };
        let v5 = body(
            15,
            1,
            "t",
            FactObject::Literal(Literal::Time(EpochMs(i64::MAX))),
            2,
        );
        let v6 = body(16, 2, "b", FactObject::Literal(Literal::Bool(true)), 2);
        b2.inserts = vec![v1, v2.clone(), v3, v4, v4b, v5, v6];
        batches.push(b2);
        let mut b3 = batch(&ns, 3);
        b3.closes = vec![v2.id];
        let mut v7 = body(17, 1, "s", text("ünïcødé"), 3);
        v7.cause = VersionCause::Trimmed;
        v7.prior = Some(v2.id);
        v7.valid = Interval {
            from: EpochMs(0),
            to: Some(EpochMs(10)),
        };
        b3.inserts = vec![v7];
        batches.push(b3);
        let mut b4 = batch(&ns, 4);
        b4.nodes = vec![node(3, 4, "three")];
        b4.info.source_id = "other source".into();
        batches.push(b4);
        let mut b5 = batch(&ns, 5);
        let zero = Literal::Float(ok(F64::new(-0.0), "f64"));
        let mut v8 = body(18, 2, "f", FactObject::Literal(zero), 5);
        v8.cause = VersionCause::Corrected;
        b5.inserts = vec![v8];
        batches.push(b5);
        for b in &batches {
            append(env, b).await;
        }
        assert_eq!(head(env, &ns).await, Rev(5));
        let snap = ok(env.store.load_namespace(ns.id).await, "load");
        assert_eq!(snap.record, ns);
        assert_eq!(snap.head, Rev(5));
        let mut revisions = snap.revisions.clone();
        revisions.sort_by_key(|r| r.rev);
        let expect: Vec<RevisionInfo> = batches.iter().map(|b| b.info.clone()).collect();
        assert_eq!(revisions, expect);
        let mut preds = snap.predicates.clone();
        preds.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(preds, batches[0].predicates);
        let mut nodes = snap.nodes.clone();
        nodes.sort_by_key(|n| n.id);
        let mut expect_nodes: Vec<NodeRecord> =
            batches.iter().flat_map(|b| b.nodes.clone()).collect();
        expect_nodes.sort_by_key(|n| n.id);
        assert_eq!(nodes, expect_nodes);
        let mut versions = snap.versions.clone();
        versions.sort_by_key(|(b, _)| b.id);
        let mut expect_versions: Vec<(FactVersionBody, Option<Rev>)> = batches
            .iter()
            .flat_map(|b| b.inserts.clone())
            .map(|b| {
                let to = (b.id == v2.id).then_some(Rev(3));
                (b, to)
            })
            .collect();
        expect_versions.sort_by_key(|(b, _)| b.id);
        assert_eq!(versions, expect_versions);
        let floats: Vec<u64> = versions
            .iter()
            .filter_map(|(b, _)| match &b.object {
                FactObject::Literal(Literal::Float(f)) => Some(f.get().to_bits()),
                _ => None,
            })
            .collect();
        assert_eq!(floats, vec![1.5e-300f64.to_bits(), 0.0f64.to_bits()]);
    }

    /// Appending revision 3 when the head is 1 → `RevisionConflict { expected: 2, actual: 1 }`, nothing written.
    pub async fn cas_conflict(env: &ContractEnv) {
        let ns = create(env, "cas_conflict", "").await;
        append(env, &setup_batch(&ns)).await;
        let mut b3 = batch(&ns, 3);
        b3.nodes = vec![node(4, 3, "four")];
        let r = env.store.append_revision(&b3).await;
        assert!(
            matches!(
                r,
                Err(crate::StoreError::RevisionConflict {
                    expected: Rev(2),
                    actual: Rev(1)
                })
            ),
            "{r:?}"
        );
        let mut b1 = setup_batch(&ns);
        b1.nodes = vec![node(5, 1, "five")];
        assert!(matches!(
            env.store.append_revision(&b1).await,
            Err(crate::StoreError::RevisionConflict { .. })
        ));
        assert_eq!(head(env, &ns).await, Rev(1));
        let snap = ok(env.store.load_namespace(ns.id).await, "load");
        assert_eq!(snap.revisions.len(), 1);
        assert_eq!(snap.nodes.len(), 3);
    }

    /// The same key twice → `Duplicate { rev }`; a different batch with a used key → `Duplicate` too.
    pub async fn idempotency_key(env: &ContractEnv) {
        let ns = create(env, "idempotency_key", "").await;
        let mut b1 = setup_batch(&ns);
        b1.info.idempotency_key = Some("key-1".into());
        append(env, &b1).await;
        let again = ok(env.store.append_revision(&b1).await, "retry");
        assert_eq!(again, AppendOutcome::Duplicate { rev: Rev(1) });
        let mut other = batch(&ns, 2);
        other.info.idempotency_key = Some("key-1".into());
        other.nodes = vec![node(4, 2, "four")];
        let dup = ok(env.store.append_revision(&other).await, "different batch");
        assert_eq!(dup, AppendOutcome::Duplicate { rev: Rev(1) });
        assert_eq!(head(env, &ns).await, Rev(1));
        let mut b2 = batch(&ns, 2);
        b2.info.idempotency_key = Some("key-2".into());
        append(env, &b2).await;
        let mut b3 = batch(&ns, 3);
        b3.nodes = vec![node(4, 3, "four")];
        append(env, &b3).await;
        let snap = ok(env.store.load_namespace(ns.id).await, "load");
        assert_eq!(snap.nodes.len(), 4);
        assert_eq!(snap.head, Rev(3));
    }

    /// `committed_at_ms` lower than the head's → `RevisionConflict`; equal → accepted.
    pub async fn time_monotone(env: &ContractEnv) {
        let ns = create(env, "time_monotone", "").await;
        let mut b1 = setup_batch(&ns);
        b1.info.committed_at_ms = EpochMs(CONTRACT_T0 + 100);
        append(env, &b1).await;
        let mut b2 = batch(&ns, 2);
        b2.info.committed_at_ms = EpochMs(CONTRACT_T0 + 99);
        assert!(matches!(
            env.store.append_revision(&b2).await,
            Err(crate::StoreError::RevisionConflict { .. })
        ));
        assert_eq!(head(env, &ns).await, Rev(1));
        b2.info.committed_at_ms = EpochMs(CONTRACT_T0 + 100);
        append(env, &b2).await;
        assert_eq!(head(env, &ns).await, Rev(2));
    }

    /// Closing an already closed or unknown version → `Integrity`, whole batch rolled back.
    pub async fn close_only_current(env: &ContractEnv) {
        let ns = create(env, "close_only_current", "").await;
        let mut b1 = setup_batch(&ns);
        b1.inserts = vec![
            body(10, 1, "link", FactObject::Node(nid(2)), 1),
            body(11, 1, "link", FactObject::Node(nid(3)), 1),
        ];
        append(env, &b1).await;
        let mut b2 = batch(&ns, 2);
        b2.closes = vec![vid(10)];
        append(env, &b2).await;
        for closes in [vec![vid(10)], vec![vid(77)], vec![vid(11), vid(11)]] {
            let mut b3 = batch(&ns, 3);
            b3.closes = closes;
            b3.nodes = vec![node(4, 3, "four")];
            b3.inserts = vec![body(12, 4, "link", FactObject::Node(nid(1)), 3)];
            let r = env.store.append_revision(&b3).await;
            assert!(is_integrity(&r), "{r:?}");
        }
        assert_eq!(head(env, &ns).await, Rev(2));
        let snap = ok(env.store.load_namespace(ns.id).await, "load");
        assert_eq!(snap.nodes.len(), 3);
        let mut versions = snap.versions;
        versions.sort_by_key(|(b, _)| b.id);
        let state: Vec<(FactVersionId, Option<Rev>)> =
            versions.iter().map(|(b, t)| (b.id, *t)).collect();
        assert_eq!(state, vec![(vid(10), Some(Rev(2))), (vid(11), None)]);
    }

    /// After a close, `load_namespace` shows `tx_to = Some(rev)` and no other field changed.
    pub async fn tx_to_written_once(env: &ContractEnv) {
        let ns = create(env, "tx_to_written_once", "").await;
        let mut b1 = setup_batch(&ns);
        let mut v = body(10, 1, "label", text("hello"), 1);
        v.provenance.attributes.insert("x".into(), "y".into());
        v.confidence = ok(Confidence::new(0.5), "confidence");
        b1.inserts = vec![v.clone()];
        append(env, &b1).await;
        let mut b2 = batch(&ns, 2);
        b2.closes = vec![v.id];
        append(env, &b2).await;
        let snap = ok(env.store.load_namespace(ns.id).await, "load");
        assert_eq!(snap.versions, vec![(v, Some(Rev(2)))]);
    }

    /// Subject, object or predicate from another namespace, or not yet created → `Integrity`.
    pub async fn references_closed(env: &ContractEnv) {
        let a = create(env, "references_closed", "").await;
        let b = create(env, "references_closed", "-b").await;
        append(env, &setup_batch(&a)).await;
        let mut bb = batch(&b, 1);
        bb.predicates = vec![
            pred(
                "link",
                1,
                Cardinality::Multi,
                ValueType::Node { kind: None },
            ),
            pred(
                "only_b",
                1,
                Cardinality::Multi,
                ValueType::Node { kind: None },
            ),
        ];
        bb.nodes = vec![node(50, 1, "b-node")];
        append(env, &bb).await;
        let bad = [
            body(10, 50, "link", FactObject::Node(nid(1)), 2), // subject of B
            body(10, 1, "link", FactObject::Node(nid(50)), 2), // object of B
            body(10, 1, "only_b", FactObject::Node(nid(2)), 2), // predicate of B
            body(10, 4, "link", FactObject::Node(nid(1)), 2),  // subject not yet created
        ];
        for v in bad {
            let mut b2 = batch(&a, 2);
            b2.inserts = vec![v];
            let r = env.store.append_revision(&b2).await;
            assert!(is_integrity(&r), "{r:?}");
        }
        let mut prior = body(10, 1, "link", FactObject::Node(nid(2)), 2);
        prior.prior = Some(vid(500));
        let mut b2 = batch(&a, 2);
        b2.inserts = vec![prior];
        assert!(
            is_integrity(&env.store.append_revision(&b2).await),
            "unknown prior"
        );
        assert_eq!(head(env, &a).await, Rev(1));
        // A node created in the same batch may be referenced.
        let mut b2 = batch(&a, 2);
        b2.nodes = vec![node(4, 2, "four")];
        b2.inserts = vec![body(10, 4, "link", FactObject::Node(nid(1)), 2)];
        append(env, &b2).await;
    }

    /// With no redaction, `revisions_since(0, n)` equals the appended batches.
    pub async fn revisions_since_exact(env: &ContractEnv) {
        let ns = create(env, "revisions_since_exact", "").await;
        let mut batches = vec![setup_batch(&ns)];
        let mut b2 = batch(&ns, 2);
        b2.info.idempotency_key = Some("k2".into());
        b2.inserts = vec![
            body(10, 1, "link", FactObject::Node(nid(2)), 2),
            body(11, 1, "label", text("x"), 2),
        ];
        batches.push(b2);
        let mut b3 = batch(&ns, 3);
        b3.closes = vec![vid(10)];
        let mut trimmed = body(12, 1, "link", FactObject::Node(nid(2)), 3);
        trimmed.cause = VersionCause::Trimmed;
        trimmed.prior = Some(vid(10));
        trimmed.valid = Interval {
            from: EpochMs(0),
            to: Some(EpochMs(5)),
        };
        b3.inserts = vec![trimmed];
        batches.push(b3);
        let mut b4 = batch(&ns, 4);
        b4.predicates = vec![pred("later", 4, Cardinality::Multi, ValueType::Int)];
        b4.nodes = vec![node(4, 4, "four")];
        b4.closes = vec![vid(11), vid(12)];
        batches.push(b4);
        for b in &batches {
            append(env, b).await;
        }
        let all = ok(
            env.store.revisions_since(ns.id, Rev(0), 100).await,
            "since 0",
        );
        assert_eq!(all, batches);
        let mid = ok(env.store.revisions_since(ns.id, Rev(1), 2).await, "since 1");
        assert_eq!(mid, batches[1..3].to_vec());
        let none = ok(
            env.store.revisions_since(ns.id, Rev(4), 10).await,
            "since head",
        );
        assert!(none.is_empty());
    }

    /// A batch with only revision info appends and is returned by `revisions_since`.
    pub async fn empty_revision(env: &ContractEnv) {
        let ns = create(env, "empty_revision", "").await;
        let mut b1 = batch(&ns, 1);
        b1.info.idempotency_key = Some("only-key".into());
        append(env, &b1).await;
        assert_eq!(head(env, &ns).await, Rev(1));
        let all = ok(env.store.revisions_since(ns.id, Rev(0), 10).await, "since");
        assert_eq!(all, vec![b1]);
    }

    /// Two namespaces with identical kinds, keys, predicates and ids: loads never mix rows.
    pub async fn isolation(env: &ContractEnv) {
        let a = create(env, "isolation", "").await;
        let b = create(env, "isolation", "-b").await;
        let mut ba = setup_batch(&a);
        ba.inserts = vec![body(10, 1, "label", text("in a"), 1)];
        let mut bb = setup_batch(&b);
        bb.inserts = vec![body(10, 1, "label", text("in b"), 1)];
        append(env, &ba).await;
        append(env, &bb).await;
        let mut ba2 = batch(&a, 2);
        ba2.closes = vec![vid(10)];
        append(env, &ba2).await;
        let sa = ok(env.store.load_namespace(a.id).await, "load a");
        let sb = ok(env.store.load_namespace(b.id).await, "load b");
        assert_eq!(sa.record, a);
        assert_eq!(sb.record, b);
        assert_eq!(sa.head, Rev(2));
        assert_eq!(sb.head, Rev(1));
        assert_eq!(sa.versions, vec![(ba.inserts[0].clone(), Some(Rev(2)))]);
        assert_eq!(sb.versions, vec![(bb.inserts[0].clone(), None)]);
        assert_eq!(sa.nodes.len(), 3);
        assert_eq!(sb.nodes.len(), 3);
        let since_b = ok(env.store.revisions_since(b.id, Rev(0), 10).await, "since b");
        assert_eq!(since_b, vec![bb]);
    }

    /// 5,000 inserts + 5,000 closes in one batch are atomic: a violation on the last row writes nothing.
    pub async fn large_batch(env: &ContractEnv) {
        let ns = create(env, "large_batch", "").await;
        append(env, &setup_batch(&ns)).await;
        let n = 5_000u64;
        let mut b2 = batch(&ns, 2);
        b2.inserts = (0..n)
            .map(|i| {
                let mut v = body(1_000 + i, 1, "link", FactObject::Node(nid(2)), 2);
                let from = i64::try_from(i).unwrap_or(0) * 2;
                v.valid = Interval {
                    from: EpochMs(from),
                    to: Some(EpochMs(from + 1)),
                };
                v
            })
            .collect();
        append(env, &b2).await;
        let mut b3 = batch(&ns, 3);
        b3.closes = (0..n).map(|i| vid(1_000 + i)).collect();
        b3.inserts = (0..n)
            .map(|i| {
                let mut v = body(10_000 + i, 1, "link", FactObject::Node(nid(3)), 3);
                let from = i64::try_from(i).unwrap_or(0) * 2;
                v.valid = Interval {
                    from: EpochMs(from),
                    to: Some(EpochMs(from + 1)),
                };
                v
            })
            .collect();
        if let Some(last) = b3.inserts.last_mut() {
            last.subject = nid(4); // not a node of this namespace
        }
        assert!(is_integrity(&env.store.append_revision(&b3).await));
        assert_eq!(head(env, &ns).await, Rev(2));
        let snap = ok(env.store.load_namespace(ns.id).await, "load");
        assert_eq!(snap.versions.len(), 5_000);
        assert!(snap.versions.iter().all(|(_, t)| t.is_none()));
        if let Some(last) = b3.inserts.last_mut() {
            last.subject = nid(1);
        }
        append(env, &b3).await;
        assert_eq!(head(env, &ns).await, Rev(3));
        // Every row of revision 3 was written: its first and last closes are no longer current, and its first and
        // last inserts exist and are current (probed with closes instead of a 10,000-row load).
        for closed in [vid(1_000), vid(1_000 + n - 1)] {
            let mut b4 = batch(&ns, 4);
            b4.closes = vec![closed];
            let r = env.store.append_revision(&b4).await;
            assert!(is_integrity(&r), "{r:?}");
        }
        let mut b4 = batch(&ns, 4);
        b4.closes = vec![vid(10_000), vid(10_000 + n - 1)];
        append(env, &b4).await;
    }

    /// A `Redaction` batch replaces content and records the mark, the ticket and the node key; nothing else
    /// changes.
    pub async fn redact_replaces_content(env: &ContractEnv) {
        let (ns, v1, secret_node, r4) =
            redaction_setup(env, "redact_replaces_content", "s3cr3t").await;
        assert_eq!(head(env, &ns).await, Rev(4));
        let snap = ok(env.store.load_namespace(ns.id).await, "load");
        let Some((stored, tx_to)) = snap.versions.iter().find(|(b, _)| b.id == v1.id).cloned()
        else {
            panic!("version missing");
        };
        assert_eq!(tx_to, Some(Rev(3)));
        assert_eq!(stored, r4.redacted[0]);
        assert_eq!(stored.object, text(crate::DEFAULT_MARKER));
        assert_eq!(stored.provenance.source_id, crate::DEFAULT_MARKER);
        assert_eq!(
            stored.provenance.attributes.get("a").map(String::as_str),
            Some(crate::DEFAULT_MARKER)
        );
        assert_eq!(
            stored.provenance.attributes.get("b").map(String::as_str),
            Some("keep")
        );
        let kept = FactVersionBody {
            object: v1.object.clone(),
            provenance: v1.provenance.clone(),
            redaction: None,
            ..stored.clone()
        };
        assert_eq!(kept, v1, "only content fields and the mark changed");
        let n = snap.nodes.iter().find(|n| n.id == secret_node.id).cloned();
        assert_eq!(n, Some(r4.redacted_nodes[0].clone()));
        let rev4 = snap
            .revisions
            .iter()
            .find(|r| r.rev == Rev(4))
            .map(|r| r.kind.clone());
        assert_eq!(
            rev4,
            Some(RevisionKind::Redaction {
                ticket_id: "T-1".into(),
                reason: "contract redaction".into()
            })
        );
    }

    /// A second redaction of the same version or node → `Integrity`, nothing written.
    pub async fn redact_once(env: &ContractEnv) {
        let (ns, v1, secret_node, _) = redaction_setup(env, "redact_once", "once").await;
        let mut again = redaction_batch(&ns, 5);
        again.redacted = vec![redacted(&v1, 5, &["a", "b"])];
        assert!(is_integrity(&env.store.redact(&again).await));
        let mut again = redaction_batch(&ns, 5);
        again.redacted_nodes = vec![redacted_node(&secret_node, 5)];
        assert!(is_integrity(&env.store.redact(&again).await));
        assert_eq!(head(env, &ns).await, Rev(4));
    }

    /// CAS, dedupe, non-content changes and unknown or foreign targets.
    pub async fn redact_rules(env: &ContractEnv) {
        let ns = create(env, "redact_rules", "").await;
        let other = create(env, "redact_rules", "-b").await;
        let mut b1 = setup_batch(&ns);
        let v = body(10, 1, "label", text("x"), 1);
        b1.inserts = vec![v.clone()];
        append(env, &b1).await;
        let mut ob = setup_batch(&other);
        ob.inserts = vec![body(77, 1, "label", text("y"), 1)];
        append(env, &ob).await;
        let mut b2 = batch(&ns, 2);
        b2.info.idempotency_key = Some("used".into());
        append(env, &b2).await;
        let mut r = redaction_batch(&ns, 9);
        r.redacted = vec![redacted(&v, 9, &[])];
        assert!(matches!(
            env.store.redact(&r).await,
            Err(crate::StoreError::RevisionConflict {
                expected: Rev(8),
                actual: Rev(2)
            })
        ));
        let mut r = redaction_batch(&ns, 3);
        r.info.idempotency_key = Some("used".into());
        r.redacted = vec![redacted(&v, 3, &[])];
        let dup = ok(env.store.redact(&r).await, "dup");
        assert_eq!(dup, AppendOutcome::Duplicate { rev: Rev(2) });
        let mut changed_valid = redacted(&v, 3, &[]);
        changed_valid.valid = Interval::since(EpochMs(1));
        let mut changed_subject = redacted(&v, 3, &[]);
        changed_subject.subject = nid(2);
        let mut changed_kind = redacted(&v, 3, &[]);
        changed_kind.object = FactObject::Literal(Literal::Int(0));
        let foreign = redacted(&body(77, 1, "label", text("y"), 1), 3, &[]);
        let unknown = redacted(&body(78, 1, "label", text("y"), 1), 3, &[]);
        for bad in [
            changed_valid,
            changed_subject,
            changed_kind,
            foreign,
            unknown,
        ] {
            let mut r = redaction_batch(&ns, 3);
            r.redacted = vec![bad];
            let out = env.store.redact(&r).await;
            assert!(is_integrity(&out), "{out:?}");
        }
        let mut r = redaction_batch(&ns, 3);
        r.redacted_nodes = vec![redacted_node(&node(50, 1, "nope"), 3)];
        assert!(is_integrity(&env.store.redact(&r).await), "unknown node");
        assert_eq!(head(env, &ns).await, Rev(2));
        let mut r = redaction_batch(&ns, 3);
        r.redacted = vec![redacted(&v, 3, &[])];
        let done = ok(env.store.redact(&r).await, "valid redaction");
        assert_eq!(done, AppendOutcome::Appended);
    }

    /// `append_revision` never takes redaction content and `redact` never takes writes.
    pub async fn redact_kind_separation(env: &ContractEnv) {
        let ns = create(env, "redact_kind_separation", "").await;
        let mut b1 = setup_batch(&ns);
        let v = body(10, 1, "label", text("x"), 1);
        b1.inserts = vec![v.clone()];
        append(env, &b1).await;
        let as_write = redaction_batch(&ns, 2);
        assert!(
            is_integrity(&env.store.append_revision(&as_write).await),
            "kind Redaction"
        );
        let mut write_with_redacted = batch(&ns, 2);
        write_with_redacted.redacted = vec![redacted(&v, 2, &[])];
        assert!(is_integrity(
            &env.store.append_revision(&write_with_redacted).await
        ));
        let mut redact_with_insert = redaction_batch(&ns, 2);
        redact_with_insert.inserts = vec![body(11, 1, "label", text("z"), 2)];
        assert!(is_integrity(&env.store.redact(&redact_with_insert).await));
        let mut redact_as_write = batch(&ns, 2);
        redact_as_write.redacted = vec![redacted(&v, 2, &[])];
        assert!(is_integrity(&env.store.redact(&redact_as_write).await));
        assert_eq!(head(env, &ns).await, Rev(1));
    }

    /// `revisions_since` after a redaction returns redacted content everywhere, and replaying it equals a load.
    pub async fn redact_revisions_since(env: &ContractEnv) {
        let (ns, v1, secret_node, r4) =
            redaction_setup(env, "redact_revisions_since", "hidden").await;
        let all = ok(env.store.revisions_since(ns.id, Rev(0), 100).await, "since");
        assert_eq!(all.len(), 4);
        assert_eq!(
            all[1].inserts,
            vec![r4.redacted[0].clone()],
            "rev 2 carries the redacted body"
        );
        assert_eq!(all[2].closes, vec![v1.id]);
        let n = all[0]
            .nodes
            .iter()
            .find(|n| n.id == secret_node.id)
            .cloned();
        assert_eq!(
            n,
            Some(r4.redacted_nodes[0].clone()),
            "rev 1 carries the redacted node"
        );
        assert_eq!(all[3], r4);
        let mut replay = crate::arena::Arena::new(ns.clone());
        for b in &all {
            ok(replay.apply(b), "replay");
        }
        let snap = ok(env.store.load_namespace(ns.id).await, "load");
        let loaded = ok(crate::arena::Arena::load(snap), "arena load");
        assert_eq!(
            replay.scan_versions(None, usize::MAX),
            loaded.scan_versions(None, usize::MAX)
        );
        assert_eq!(
            replay.scan_nodes(None, usize::MAX),
            loaded.scan_nodes(None, usize::MAX)
        );
        assert_eq!(replay.revisions, loaded.revisions);
        assert_eq!(replay.stats(), loaded.stats());
    }

    /// After a redaction no load or batch holds the original text, key or attribute value.
    pub async fn redact_no_content_left(env: &ContractEnv) {
        let secret = "zq7canaryzq7";
        let (ns, _, _, _) = redaction_setup(env, "redact_no_content_left", secret).await;
        let snap = ok(env.store.load_namespace(ns.id).await, "load");
        let since = ok(env.store.revisions_since(ns.id, Rev(0), 100).await, "since");
        let dump = format!("{snap:?}{since:?}");
        assert!(!dump.contains(secret), "the redacted value is still stored");
        assert!(dump.contains(crate::DEFAULT_MARKER));
    }
}

/// Runs one case with the environment the factory produced (`None` skips). Called by the code
/// [`assert_graph_store_contract!`](crate::assert_graph_store_contract) generates.
pub async fn run_case<F, Fut>(env: Option<ContractEnv>, case: F)
where
    F: FnOnce(ContractEnv) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    if let Some(env) = env {
        case(env).await;
    }
}

/// Generates one `#[tokio::test]` per listed case inside a module named by the caller.
#[doc(hidden)]
#[macro_export]
macro_rules! __graph_store_contract_cases {
    ($suite:ident, $factory:expr; $($case:ident),+ $(,)?) => {
        mod $suite {
            #[allow(unused_imports)]
            use super::*;
            $(
                #[::tokio::test]
                async fn $case() {
                    let env: ::core::option::Option<$crate::testkit::ContractEnv> =
                        ::core::convert::Into::into($factory.await);
                    $crate::testkit::contract::run_case(env, |env| async move {
                        $crate::testkit::contract::cases::$case(&env).await;
                    })
                    .await;
                }
            )+
        }
    };
}

/// Generates the store contract of spec 03 §8.1 as one `#[tokio::test]` per case in a module `$suite`.
///
/// `$factory` is an `async` expression evaluated once per case, yielding a
/// [`ContractEnv`](crate::testkit::ContractEnv) (or `Option<ContractEnv>`; `None` skips the case).
#[macro_export]
macro_rules! assert_graph_store_contract {
    ($suite:ident, $factory:expr) => {
        $crate::__graph_store_contract_cases!($suite, $factory;
            create_idempotent, append_sequence, cas_conflict, idempotency_key, time_monotone,
            close_only_current, tx_to_written_once, references_closed, revisions_since_exact,
            empty_revision, isolation, large_batch, redact_replaces_content, redact_once, redact_rules,
            redact_kind_separation, redact_revisions_since, redact_no_content_left,
        );
    };
}
