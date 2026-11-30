//! Write history of a test database (spec 01 §Tests "Lock-order stress"): triggers record every row change of the
//! journal, the locks, their waiters and the promises at the moment it is made, together with the run row a journal
//! write was made under. The checks replay that history, so they see what the final tables no longer show: a stale
//! write accepted in between, a key handed on out of order, a settlement that was overwritten.
//!
//! Rows are recorded in the writing transaction (a rolled-back write leaves none). Changes of one key are made under
//! its advisory lock, changes of one run's journal and promises under its row lock, both held until the commit, so
//! the order of `seq` is the commit order for one key and for one run.

use std::collections::{BTreeMap, VecDeque};

use serde_json::Value;
use sqlx::Executor;

use super::env::PgEnv;

/// The history table and its triggers (installed by the owner; the app role only runs the trigger function).
const INSTALL: [&str; 6] = [
    "CREATE TABLE zaamin_test.history (seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, tbl TEXT NOT NULL, \
     op TEXT NOT NULL, was JSONB, now JSONB, owner JSONB)",
    "CREATE FUNCTION zaamin_test.record() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path = '' AS \
     $$ DECLARE owner JSONB; BEGIN \
       IF TG_TABLE_NAME = 'steps' AND TG_OP <> 'DELETE' THEN \
         SELECT pg_catalog.to_jsonb(x) INTO owner FROM (SELECT r.status, r.lease_epoch, r.lease_worker_id, \
           r.lease_expires_at_ms, zaamin.now_ms() AS now_ms FROM zaamin.runs r WHERE r.run_id = NEW.run_id) x; \
       END IF; \
       INSERT INTO zaamin_test.history (tbl, op, was, now, owner) VALUES (TG_TABLE_NAME, TG_OP, \
         pg_catalog.to_jsonb(OLD), pg_catalog.to_jsonb(NEW), owner); \
       RETURN NULL; END $$",
    "CREATE TRIGGER history AFTER INSERT OR UPDATE OR DELETE ON zaamin.steps \
     FOR EACH ROW EXECUTE FUNCTION zaamin_test.record()",
    "CREATE TRIGGER history AFTER INSERT OR UPDATE OR DELETE ON zaamin.locks \
     FOR EACH ROW EXECUTE FUNCTION zaamin_test.record()",
    "CREATE TRIGGER history AFTER INSERT OR UPDATE OR DELETE ON zaamin.lock_waiters \
     FOR EACH ROW EXECUTE FUNCTION zaamin_test.record()",
    "CREATE TRIGGER history AFTER INSERT OR UPDATE OR DELETE ON zaamin.promises \
     FOR EACH ROW EXECUTE FUNCTION zaamin_test.record()",
];

/// Starts recording.
pub async fn install(env: &PgEnv) {
    for stmt in INSTALL {
        env.owner.execute(stmt).await.expect("history");
    }
}

/// One recorded row change.
#[derive(Debug, Clone)]
struct Change {
    seq: i64,
    tbl: String,
    op: String,
    was: Value,
    now: Value,
    owner: Value,
}

async fn changes(env: &PgEnv, tbl: &str) -> Vec<Change> {
    type Row = (
        i64,
        String,
        String,
        Option<Value>,
        Option<Value>,
        Option<Value>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT seq, tbl, op, was, now, owner FROM zaamin_test.history WHERE tbl LIKE $1 ORDER BY seq",
    )
    .bind(tbl)
    .fetch_all(&env.owner)
    .await
    .expect("history rows");
    rows.into_iter()
        .map(|(seq, tbl, op, was, now, owner)| Change {
            seq,
            tbl,
            op,
            was: was.unwrap_or(Value::Null),
            now: now.unwrap_or(Value::Null),
            owner: owner.unwrap_or(Value::Null),
        })
        .collect()
}

fn text(v: &Value, field: &str) -> String {
    v[field]
        .as_str()
        .unwrap_or_else(|| panic!("{field} in {v}"))
        .to_owned()
}

fn int(v: &Value, field: &str) -> i64 {
    v[field]
        .as_i64()
        .unwrap_or_else(|| panic!("{field} in {v}"))
}

/// What the writes of the journal showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Writes {
    /// Journal rows written.
    pub total: usize,
    /// Journal rows written by an owner that had reclaimed the run.
    pub reclaimed: usize,
}

/// Invariant 3 (spec 01 §13.3): every journal write was made by the run's owner at that moment: the run was running,
/// the write carries the run's epoch, the lease had not expired, and epochs never went back.
pub async fn check_writes(env: &PgEnv) -> Writes {
    let mut out = Writes {
        total: 0,
        reclaimed: 0,
    };
    let mut last: BTreeMap<String, i64> = BTreeMap::new();
    for c in changes(env, "steps").await {
        assert_ne!(c.op, "DELETE", "a journal row went away: {c:?}");
        let epoch = int(&c.now, "lease_epoch");
        assert_eq!(text(&c.owner, "status"), "running", "{c:?}");
        assert_eq!(epoch, int(&c.owner, "lease_epoch"), "stale write: {c:?}");
        assert!(
            int(&c.owner, "lease_expires_at_ms") > int(&c.owner, "now_ms"),
            "write under an expired lease: {c:?}"
        );
        let last = last.entry(text(&c.now, "run_id")).or_insert(0);
        assert!(epoch >= *last, "epoch went back from {last}: {c:?}");
        *last = epoch;
        out.total += 1;
        out.reclaimed += usize::from(epoch > 1);
    }
    out
}

/// What the history of the keys showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grants {
    /// Keys taken while free.
    pub free: usize,
    /// Keys handed to a waiter.
    pub hand_offs: usize,
    /// Hand-offs while at least one more run waited.
    pub contended_hand_offs: usize,
    /// Waiters that left without the key (cancelled).
    pub left: usize,
}

/// Invariant 4 (spec 01 §13.3): replays the history of every key. A free key is taken only when nobody waits; a held
/// key goes to its oldest remaining waiter and is freed only when nobody waits; waiter order is arrival order.
pub async fn check_grants(env: &PgEnv) -> Grants {
    #[derive(Default)]
    struct Key {
        holder: Option<String>,
        waiters: VecDeque<String>,
        last_order: i64,
    }
    let mut keys: BTreeMap<String, Key> = BTreeMap::new();
    let mut out = Grants {
        free: 0,
        hand_offs: 0,
        contended_hand_offs: 0,
        left: 0,
    };
    for c in changes(env, "lock%").await {
        let row = if c.op == "DELETE" { &c.was } else { &c.now };
        let k = keys.entry(text(row, "lock_key")).or_default();
        match (c.tbl.as_str(), c.op.as_str()) {
            ("lock_waiters", "INSERT") => {
                let run = text(row, "waiter_run_id");
                assert!(
                    k.holder.as_ref().is_some_and(|h| *h != run),
                    "a wait for a key nobody else holds: {c:?}"
                );
                let order = int(row, "waiter_order");
                assert!(
                    order > k.last_order,
                    "waiter order is not arrival order: {c:?}"
                );
                k.last_order = order;
                assert!(!k.waiters.contains(&run), "waits twice: {c:?}");
                k.waiters.push_back(run);
            }
            ("lock_waiters", "DELETE") => {
                let run = text(row, "waiter_run_id");
                let at = k.waiters.iter().position(|w| *w == run);
                k.waiters.remove(at.expect("a waiter that was recorded"));
                if k.holder.as_ref() != Some(&run) {
                    out.left += 1;
                }
            }
            ("locks", "INSERT") => {
                assert_eq!(k.holder, None, "granted while held: {c:?}");
                assert!(k.waiters.is_empty(), "granted past its waiters: {c:?}");
                k.holder = Some(text(row, "holder_run_id"));
                out.free += 1;
            }
            ("locks", "UPDATE") => {
                assert_eq!(
                    k.holder.as_ref(),
                    Some(&text(&c.was, "holder_run_id")),
                    "{c:?}"
                );
                let to = text(row, "holder_run_id");
                assert_eq!(
                    k.waiters.front(),
                    Some(&to),
                    "not handed to the oldest waiter of {:?}: {c:?}",
                    k.waiters
                );
                k.holder = Some(to);
                out.hand_offs += 1;
                out.contended_hand_offs += usize::from(k.waiters.len() > 1);
            }
            ("locks", "DELETE") => {
                assert_eq!(k.holder, Some(text(row, "holder_run_id")), "{c:?}");
                assert!(k.waiters.is_empty(), "freed past its waiters: {c:?}");
                k.holder = None;
            }
            other => panic!("unexpected change {other:?} (history row {})", c.seq),
        }
    }
    for (key, k) in keys {
        assert_eq!(
            (k.holder, k.waiters.len()),
            (None, 0),
            "{key} after the last run"
        );
    }
    out
}

/// What the history of the promises showed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settlements {
    /// Promises settled, by final state.
    pub by_state: BTreeMap<String, usize>,
}

/// Invariant 5 (spec 01 §13.3): a promise is settled at most once, and nothing of its settlement changes afterwards.
pub async fn check_settlements(env: &PgEnv) -> Settlements {
    const SETTLEMENT: [&str; 6] = [
        "state",
        "value",
        "value_digest",
        "deadline_at_ms",
        "settled_at_ms",
        "settled_by",
    ];
    let mut out = Settlements {
        by_state: BTreeMap::new(),
    };
    for c in changes(env, "promises").await {
        assert_ne!(c.op, "DELETE", "a promise went away: {c:?}");
        if c.op == "UPDATE" && text(&c.was, "state") != "pending" {
            for f in SETTLEMENT {
                assert_eq!(c.was[f], c.now[f], "{f} of a settled promise: {c:?}");
            }
        } else if text(&c.now, "state") != "pending" {
            *out.by_state.entry(text(&c.now, "state")).or_default() += 1;
        }
    }
    out
}
