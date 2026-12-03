//! The point-log cases PL01–PL10 (spec 02 §21). PL11 (fault hook) runs only against fakes with a hook, beside
//! `MemPointLog`.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use super::{coll_name, ok, payload, pid, point};
use crate::error::NuqtaError;
use crate::log::{LoggedOp, PointLog, PointOp, SnapshotMeta};
use crate::rng::SplitMix64;
use crate::types::{
    CollectionName, CollectionSpec, EnsureOutcome, IndexKind, Lsn, Metric, Payload, PayloadValue,
    PointId,
};

fn spec(case: &str, n: u32, dimension: u32) -> CollectionSpec {
    CollectionSpec::new(coll_name(case, n), dimension, Metric::Dot, IndexKind::Exact)
}

async fn created(log: &dyn PointLog, s: &CollectionSpec) -> u64 {
    assert_eq!(
        ok(log.create_collection(s, 1_000).await, "create"),
        EnsureOutcome::Created
    );
    ok(log.get_collection(&s.name).await, "get")
        .unwrap_or_else(|| panic!("record missing"))
        .incarnation
}

fn up(n: u128, v: &[f32]) -> PointOp {
    PointOp::Upsert(point(n, v, Payload::new()))
}

fn del(n: u128) -> PointOp {
    PointOp::Delete(pid(n))
}

async fn read_all(
    log: &dyn PointLog,
    c: &CollectionName,
    inc: u64,
    after: Lsn,
    page: u32,
) -> Vec<LoggedOp> {
    let mut out: Vec<LoggedOp> = Vec::new();
    let mut cursor = after;
    loop {
        let ops = ok(log.read_since(c, inc, cursor, page).await, "read_since");
        let Some(last) = ops.last() else { return out };
        cursor = last.lsn;
        out.extend(ops);
    }
}

#[track_caller]
fn assert_err(
    r: Result<impl std::fmt::Debug, NuqtaError>,
    want: impl Fn(&NuqtaError) -> bool,
    what: &str,
) {
    match r {
        Err(e) if want(&e) => {}
        other => panic!("{what}: unexpected {other:?}"),
    }
}

fn meta(lsn: u64, blob: &[u8]) -> SnapshotMeta {
    SnapshotMeta {
        lsn: Lsn(lsn),
        len: u64::try_from(blob.len()).unwrap_or(0),
        sha256: Sha256::digest(blob).into(),
        created_at_ms: 5,
    }
}

/// PL01: create/get/list; identical create → `Existed`; differing spec → `SpecMismatch`.
pub async fn pl01_create_get_list(log: &dyn PointLog) {
    let a = spec("pl01", 0, 3);
    let b = spec("pl01", 1, 2);
    created(log, &b).await;
    let inc_a = created(log, &a).await;
    let rec = ok(log.get_collection(&a.name).await, "get").unwrap_or_else(|| panic!("missing"));
    assert_eq!(
        (
            rec.spec.clone(),
            rec.head_lsn,
            rec.replay_floor,
            rec.created_at_ms
        ),
        (a.clone(), Lsn(0), Lsn(0), 1_000)
    );
    assert_eq!(
        ok(log.create_collection(&a, 2_000).await, "again"),
        EnsureOutcome::Existed
    );
    let other = CollectionSpec {
        dimension: 4,
        ..a.clone()
    };
    assert_err(
        log.create_collection(&other, 0).await,
        |e| matches!(e, NuqtaError::SpecMismatch(_)),
        "mismatch",
    );
    let after = ok(log.get_collection(&a.name).await, "get").unwrap_or_else(|| panic!("missing"));
    assert_eq!(
        (after.incarnation, after.created_at_ms, after.spec),
        (inc_a, 1_000, a.clone())
    );
    let all = ok(log.list_collections().await, "list");
    assert!(all.windows(2).all(|w| w[0].spec.name < w[1].spec.name));
    let mine: Vec<CollectionName> = all
        .into_iter()
        .map(|r| r.spec.name)
        .filter(|n| n.as_str().starts_with("contract-pl01-"))
        .collect();
    assert_eq!(mine, vec![a.name.clone(), b.name.clone()]);
    assert_eq!(
        ok(log.get_collection(&coll_name("pl01", 9)).await, "absent"),
        None
    );
}

/// PL02: append assigns consecutive lsns from head+1; receipt incarnation/first/last; `head_lsn`.
pub async fn pl02_append_lsns(log: &dyn PointLog) {
    let s = spec("pl02", 0, 2);
    let inc = created(log, &s).await;
    let r = ok(
        log.append(
            &s.name,
            inc,
            &[up(1, &[1.0, 0.0]), up(2, &[0.0, 1.0]), del(3)],
        )
        .await,
        "append",
    );
    assert_eq!((r.incarnation, r.first, r.last), (inc, Lsn(1), Lsn(3)));
    assert_eq!(ok(log.head_lsn(&s.name).await, "head"), Lsn(3));
    let r = ok(
        log.append(&s.name, inc, &[up(1, &[2.0, 0.0])]).await,
        "append",
    );
    assert_eq!((r.first, r.last), (Lsn(4), Lsn(4)));
    assert_eq!(ok(log.head_lsn(&s.name).await, "head"), Lsn(4));
    let rec = ok(log.get_collection(&s.name).await, "get").unwrap_or_else(|| panic!("missing"));
    assert_eq!(rec.head_lsn, Lsn(4));
}

/// PL03: append to a missing collection → `CollectionNotFound`; duplicate ids → `DuplicateId` with nothing
/// written; empty ops → error; a stale incarnation → `IncarnationChanged`.
pub async fn pl03_append_rejections(log: &dyn PointLog) {
    let s = spec("pl03", 0, 2);
    assert_err(
        log.append(&s.name, 1, &[up(1, &[1.0, 0.0])]).await,
        |e| matches!(e, NuqtaError::CollectionNotFound(_)),
        "missing",
    );
    assert_err(
        log.head_lsn(&s.name).await,
        |e| matches!(e, NuqtaError::CollectionNotFound(_)),
        "head missing",
    );
    assert_err(
        log.read_since(&s.name, 1, Lsn(0), 10).await,
        |e| matches!(e, NuqtaError::CollectionNotFound(_)),
        "read missing",
    );
    let inc = created(log, &s).await;
    ok(
        log.append(&s.name, inc, &[up(9, &[1.0, 0.0])]).await,
        "seed",
    );
    let dup = [up(1, &[1.0, 0.0]), del(2), del(1)];
    assert_err(
        log.append(&s.name, inc, &dup).await,
        |e| matches!(e, NuqtaError::DuplicateId { index: 2 }),
        "duplicate",
    );
    assert_err(
        log.append(&s.name, inc, &[]).await,
        |e| matches!(e, NuqtaError::InvalidQuery(_)),
        "empty",
    );
    assert_err(
        log.append(&s.name, inc + 1000, &[up(1, &[1.0, 0.0])]).await,
        |e| matches!(e, NuqtaError::IncarnationChanged(_)),
        "stale incarnation",
    );
    assert_err(
        log.read_since(&s.name, inc + 1000, Lsn(0), 10).await,
        |e| matches!(e, NuqtaError::IncarnationChanged(_)),
        "stale read",
    );
    assert_eq!(ok(log.head_lsn(&s.name).await, "head"), Lsn(1));
    assert_eq!(read_all(log, &s.name, inc, Lsn(0), 10).await.len(), 1);
}

/// PL04: `read_since` is ascending, honours `limit` and pages; deletes appear as `Delete`.
pub async fn pl04_read_since_paging(log: &dyn PointLog) {
    let s = spec("pl04", 0, 1);
    let inc = created(log, &s).await;
    let ops: Vec<PointOp> = (1..=10)
        .map(|i| {
            if i % 4 == 0 {
                del(i)
            } else {
                up(i, &[i as f32])
            }
        })
        .collect();
    ok(log.append(&s.name, inc, &ops[..6]).await, "append 1");
    ok(log.append(&s.name, inc, &ops[6..]).await, "append 2");
    let all = read_all(log, &s.name, inc, Lsn(0), 3).await;
    assert_eq!(all.len(), 10);
    for (i, op) in all.iter().enumerate() {
        assert_eq!(op.lsn, Lsn(i as u64 + 1));
        assert_eq!(op.op, ops[i]);
    }
    let page = ok(log.read_since(&s.name, inc, Lsn(4), 2).await, "page");
    assert_eq!(
        page.iter().map(|o| o.lsn).collect::<Vec<_>>(),
        vec![Lsn(5), Lsn(6)]
    );
    assert!(ok(log.read_since(&s.name, inc, Lsn(10), 5).await, "past head").is_empty());
    assert!(matches!(page[0].op, PointOp::Upsert(_)));
    let d = ok(log.read_since(&s.name, inc, Lsn(3), 1).await, "delete op");
    assert_eq!(d[0].op, del(4));
}

/// A logical point set: id → (vector bits, payload).
type State = BTreeMap<PointId, (Vec<u32>, Payload)>;

fn apply(st: &mut State, op: &PointOp) {
    match op {
        PointOp::Upsert(p) => {
            st.insert(
                p.id,
                (
                    p.vector.0.iter().map(|x| x.to_bits()).collect(),
                    p.payload.clone(),
                ),
            );
        }
        PointOp::Delete(id) => {
            st.remove(id);
        }
    }
}

/// Appends a seeded op sequence; returns `S(x)` for every x in 0..=head.
async fn seeded_history(log: &dyn PointLog, c: &CollectionName, inc: u64, seed: u64) -> Vec<State> {
    let mut g = SplitMix64::new(seed);
    let mut states = vec![State::new()];
    let mut cur = State::new();
    for _ in 0..12 {
        let n = 1 + g.below(4);
        let mut ops = Vec::new();
        let mut used = std::collections::BTreeSet::new();
        for _ in 0..n {
            let id = u128::from(g.below(8));
            if !used.insert(id) {
                continue;
            }
            ops.push(if g.below(3) == 0 {
                del(id)
            } else {
                up(
                    id,
                    &[g.next_f32(), f32::from(u8::try_from(id).unwrap_or(0))],
                )
            });
        }
        ok(log.append(c, inc, &ops).await, "append");
        for op in &ops {
            apply(&mut cur, op);
            states.push(cur.clone());
        }
    }
    states
}

async fn check_replay(
    log: &dyn PointLog,
    c: &CollectionName,
    inc: u64,
    states: &[State],
    floor: u64,
) {
    let head = states.len() - 1;
    let xs = std::iter::once(0).chain(usize::try_from(floor).unwrap_or(0).max(1)..=head);
    for x in xs {
        let mut st = states[x].clone();
        for op in read_all(log, c, inc, Lsn(x as u64), 3).await {
            assert!(op.lsn.0 > x as u64);
            apply(&mut st, &op.op);
        }
        assert_eq!(st, states[head], "replay from {x}");
    }
}

/// PL05: the replay property of §10.2 for every x in {0} ∪ [replay_floor, head] on a seeded op sequence.
pub async fn pl05_replay_property(log: &dyn PointLog) {
    let s = spec("pl05", 0, 2);
    let inc = created(log, &s).await;
    let states = seeded_history(log, &s.name, inc, 0x9E11).await;
    check_replay(log, &s.name, inc, &states, 0).await;
}

/// PL05 after a prune: the property still holds for every x ≥ the floor, and from 0.
pub async fn pl05_replay_property_after_prune(log: &dyn PointLog) {
    let s = spec("pl05", 1, 2);
    let inc = created(log, &s).await;
    let states = seeded_history(log, &s.name, inc, 0x9E12).await;
    let floor = (states.len() as u64 - 1) / 2;
    ok(log.prune_tombstones(&s.name, Lsn(floor)).await, "prune");
    check_replay(log, &s.name, inc, &states, floor).await;
}

/// PL06: vector bytes roundtrip bit-exactly, including -0.0 and subnormals; payloads of every value type
/// roundtrip.
pub async fn pl06_bit_exact_roundtrip(log: &dyn PointLog) {
    let s = spec("pl06", 0, 5);
    let inc = created(log, &s).await;
    let v = [
        -0.0f32,
        f32::from_bits(1),
        f32::MIN_POSITIVE / 2.0,
        f32::MAX,
        -1.5e-38,
    ];
    let p = payload(&[
        ("n", PayloadValue::Null),
        ("b", PayloadValue::Bool(false)),
        ("i", PayloadValue::Int(i64::MIN)),
        ("f", PayloadValue::Float(-0.0)),
        ("g", PayloadValue::Float(2.0)),
        ("s", PayloadValue::Str("ü\u{0}x".into())),
        ("sl", PayloadValue::StrList(vec![String::new(), "z".into()])),
        ("il", PayloadValue::IntList(vec![i64::MAX, -1])),
        ("e", PayloadValue::StrList(vec![])),
    ]);
    let op = PointOp::Upsert(point(1, &v, p));
    ok(
        log.append(&s.name, inc, std::slice::from_ref(&op)).await,
        "append",
    );
    let got = ok(log.read_since(&s.name, inc, Lsn(0), 10).await, "read");
    let PointOp::Upsert(back) = &got[0].op else {
        panic!("expected upsert")
    };
    let PointOp::Upsert(orig) = &op else {
        panic!("expected upsert")
    };
    assert_eq!(
        back.vector
            .0
            .iter()
            .map(|x| x.to_bits())
            .collect::<Vec<_>>(),
        v.iter().map(|x| x.to_bits()).collect::<Vec<_>>()
    );
    assert_eq!(back.payload, orig.payload);
    // Float(2.0) stays a Float, -0.0 keeps its sign.
    assert!(matches!(back.payload.get("g"), Some(PayloadValue::Float(x)) if *x == 2.0));
    assert!(matches!(back.payload.get("f"), Some(PayloadValue::Float(x)) if x.is_sign_negative()));
}

/// PL07: drop cascades points and snapshots; a re-create starts at head 0 and floor 0 with a strictly greater
/// incarnation; append/read_since with the old incarnation → `IncarnationChanged`, nothing written.
pub async fn pl07_drop_and_recreate(log: &dyn PointLog) {
    let s = spec("pl07", 0, 1);
    let inc = created(log, &s).await;
    ok(
        log.append(&s.name, inc, &[up(1, &[1.0]), del(2)]).await,
        "append",
    );
    let blob = b"snapshot".to_vec();
    ok(
        log.put_snapshot(&s.name, &meta(2, &blob), &blob).await,
        "snapshot",
    );
    ok(log.prune_tombstones(&s.name, Lsn(1)).await, "prune");
    assert!(ok(log.drop_collection(&s.name).await, "drop"));
    assert!(!ok(log.drop_collection(&s.name).await, "drop again"));
    assert_eq!(ok(log.get_collection(&s.name).await, "gone"), None);
    // A different spec is fine after a drop.
    let s2 = spec("pl07", 0, 3);
    let inc2 = created(log, &s2).await;
    assert!(inc2 > inc, "incarnation {inc2} not above {inc}");
    let rec = ok(log.get_collection(&s2.name).await, "get").unwrap_or_else(|| panic!("missing"));
    assert_eq!((rec.head_lsn, rec.replay_floor), (Lsn(0), Lsn(0)));
    assert!(ok(log.read_since(&s2.name, inc2, Lsn(0), 10).await, "empty").is_empty());
    assert!(ok(log.list_snapshots(&s2.name).await, "no snapshots").is_empty());
    assert_err(
        log.append(&s2.name, inc, &[up(1, &[1.0, 2.0, 3.0])]).await,
        |e| matches!(e, NuqtaError::IncarnationChanged(_)),
        "old incarnation append",
    );
    assert_err(
        log.read_since(&s2.name, inc, Lsn(0), 10).await,
        |e| matches!(e, NuqtaError::IncarnationChanged(_)),
        "old incarnation read",
    );
    assert_eq!(ok(log.head_lsn(&s2.name).await, "head"), Lsn(0));
    // Incarnations grow across collections too.
    let other = created(log, &spec("pl07", 1, 1)).await;
    assert!(other > inc2);
}

/// PL08: snapshots: put/list (desc)/read exact bytes; the same lsn replaces; lsn > head rejected; bad digest
/// rejected; a multi-chunk blob (> 4 MiB) roundtrips.
pub async fn pl08_snapshots(log: &dyn PointLog) {
    let s = spec("pl08", 0, 1);
    let inc = created(log, &s).await;
    let c = &s.name;
    ok(
        log.append(c, inc, &(1..=5).map(|i| up(i, &[1.0])).collect::<Vec<_>>())
            .await,
        "append",
    );
    let a = b"alpha".to_vec();
    let b = b"bravo!".to_vec();
    ok(log.put_snapshot(c, &meta(2, &a), &a).await, "put 2");
    ok(log.put_snapshot(c, &meta(4, &b), &b).await, "put 4");
    let list = ok(log.list_snapshots(c).await, "list");
    assert_eq!(
        list.iter().map(|m| m.lsn).collect::<Vec<_>>(),
        vec![Lsn(4), Lsn(2)]
    );
    assert_eq!(list[0], meta(4, &b));
    assert_eq!(
        ok(log.read_snapshot(c, Lsn(2)).await, "read"),
        Some(a.clone())
    );
    assert_eq!(ok(log.read_snapshot(c, Lsn(3)).await, "read absent"), None);
    let a2 = b"alpha-2".to_vec();
    ok(log.put_snapshot(c, &meta(2, &a2), &a2).await, "replace");
    assert_eq!(ok(log.read_snapshot(c, Lsn(2)).await, "read"), Some(a2));
    assert_eq!(ok(log.list_snapshots(c).await, "list").len(), 2);
    assert_err(
        log.put_snapshot(c, &meta(6, &a), &a).await,
        |e| matches!(e, NuqtaError::InvalidQuery(_)),
        "lsn above head",
    );
    let mut bad = meta(3, &a);
    bad.sha256[0] ^= 1;
    assert_err(
        log.put_snapshot(c, &bad, &a).await,
        |e| matches!(e, NuqtaError::Corrupt(_) | NuqtaError::InvalidQuery(_)),
        "digest",
    );
    let mut short = meta(3, &a);
    short.len += 1;
    assert_err(
        log.put_snapshot(c, &short, &a).await,
        |e| matches!(e, NuqtaError::Corrupt(_) | NuqtaError::InvalidQuery(_)),
        "length",
    );
    assert_eq!(
        ok(log.read_snapshot(c, Lsn(3)).await, "nothing stored"),
        None
    );
    assert_err(
        log.list_snapshots(&coll_name("pl08", 9)).await,
        |e| matches!(e, NuqtaError::CollectionNotFound(_)),
        "missing",
    );
}

/// PL08 (multi-chunk part): a snapshot larger than the 4 MiB chunk size (§17) is stored and read back exactly. A
/// case of its own so that each stays inside the fast tier's per-test budget.
pub async fn pl08_snapshots_multi_chunk(log: &dyn PointLog) {
    let s = spec("pl08", 1, 1);
    let inc = created(log, &s).await;
    let c = &s.name;
    ok(log.append(c, inc, &[up(1, &[1.0])]).await, "append");
    let mut big = vec![0xA5u8; 4 * 1024 * 1024 + 17];
    big[0] = 1;
    big[4 * 1024 * 1024] = 2;
    ok(
        log.put_snapshot(c, &meta(1, &big), &big).await,
        "multi-chunk",
    );
    assert_eq!(
        ok(log.read_snapshot(c, Lsn(1)).await, "read big"),
        Some(big)
    );
}

/// PL09: `delete_snapshots_before`; `prune_tombstones` removes only deletes ≤ lsn and keeps the replay property for
/// x ≥ lsn; the floor is the max of the `up_to` values; `read_since(0 < after < floor)` → `ReplayGap`;
/// `read_since(0)` is still allowed.
pub async fn pl09_prune_and_floor(log: &dyn PointLog) {
    let s = spec("pl09", 0, 1);
    let inc = created(log, &s).await;
    let c = &s.name;
    // lsn 1..=7: up 1, up 2, del 3 | del 1, up 3, del 2 | del 9
    ok(
        log.append(c, inc, &[up(1, &[1.0]), up(2, &[2.0]), del(3)])
            .await,
        "append",
    );
    ok(
        log.append(c, inc, &[del(1), up(3, &[3.0]), del(2)]).await,
        "append",
    );
    ok(log.append(c, inc, &[del(9)]).await, "append");
    for l in [2, 4, 6] {
        let blob = vec![u8::try_from(l).unwrap_or(0); 3];
        ok(log.put_snapshot(c, &meta(l, &blob), &blob).await, "put");
    }
    assert_eq!(
        ok(
            log.delete_snapshots_before(c, Lsn(4)).await,
            "delete before"
        ),
        1
    );
    assert_eq!(
        ok(log.list_snapshots(c).await, "list")
            .iter()
            .map(|m| m.lsn.0)
            .collect::<Vec<_>>(),
        vec![6, 4]
    );
    assert_eq!(ok(log.delete_snapshots_before(c, Lsn(4)).await, "again"), 0);
    // Delete records with lsn <= 5: only del 1 (lsn 4); del 3 (lsn 3) was superseded by up 3, del 2 is lsn 6.
    let removed = ok(log.prune_tombstones(c, Lsn(5)).await, "prune");
    assert_eq!(removed, 1);
    let rec = ok(log.get_collection(c).await, "get").unwrap_or_else(|| panic!("missing"));
    assert_eq!(rec.replay_floor, Lsn(5));
    let ops = read_all(log, c, inc, Lsn(0), 10).await;
    assert!(
        ops.iter()
            .all(|o| !(matches!(o.op, PointOp::Delete(_)) && o.lsn.0 <= 5)),
        "deletes <= 5 pruned"
    );
    assert!(
        ops.iter().any(|o| o.op == del(2)),
        "delete above the floor kept"
    );
    // A lower prune never lowers the floor.
    ok(log.prune_tombstones(c, Lsn(2)).await, "lower prune");
    let rec = ok(log.get_collection(c).await, "get").unwrap_or_else(|| panic!("missing"));
    assert_eq!(rec.replay_floor, Lsn(5));
    match log.read_since(c, inc, Lsn(3), 10).await {
        Err(NuqtaError::ReplayGap { floor }) => assert_eq!(floor, 5),
        other => panic!("expected ReplayGap, got {other:?}"),
    }
    assert!(log.read_since(c, inc, Lsn(5), 10).await.is_ok());
    assert!(log.read_since(c, inc, Lsn(0), 10).await.is_ok());
    // Replay from the floor: S(5) = {3}; ops after 5: del 2 (lsn 6), del 9 (lsn 7).
    let after = read_all(log, c, inc, Lsn(5), 10).await;
    assert_eq!(
        after.iter().map(|o| o.op.clone()).collect::<Vec<_>>(),
        vec![del(2), del(9)]
    );
    assert_err(
        log.prune_tombstones(&coll_name("pl09", 9), Lsn(1)).await,
        |e| matches!(e, NuqtaError::CollectionNotFound(_)),
        "missing",
    );
}

/// PL10: two handles appending concurrently get unique, strictly increasing lsns, and `read_since` sees every op.
pub async fn pl10_concurrent_handles<L: PointLog + Clone>(log: &L) {
    let s = spec("pl10", 0, 1);
    let inc = created(log, &s).await;
    let other = log.clone();
    let c = &s.name;
    let run = |l: L, base: u128| async move {
        let mut lsns = Vec::new();
        for i in 0..25u128 {
            let r = ok(
                l.append(c, inc, &[up(base + i, &[1.0])]).await,
                "concurrent append",
            );
            assert_eq!(r.first, r.last);
            lsns.push(r.first.0);
        }
        lsns
    };
    let (a, b) = futures::future::join(run(log.clone(), 0), run(other, 1000)).await;
    assert!(a.windows(2).all(|w| w[0] < w[1]) && b.windows(2).all(|w| w[0] < w[1]));
    let mut all: Vec<u64> = a.into_iter().chain(b).collect();
    all.sort_unstable();
    assert_eq!(all, (1..=50).collect::<Vec<_>>());
    let ops = read_all(log, c, inc, Lsn(0), 7).await;
    assert_eq!(ops.len(), 50);
    assert!(ops.windows(2).all(|w| w[0].lsn < w[1].lsn));
}
