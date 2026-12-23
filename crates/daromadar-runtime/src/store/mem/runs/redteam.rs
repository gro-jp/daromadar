//! Red-team row of spec 14 §10 that the mem run store proves in the fast tier (spec 11 §5.1, §10): SEC-TNT-02,
//! called directly on the inherent methods. Spec 14 places the row in the control-store contract: its contract case
//! is `store::contract::runs::sec_tnt_02_smaller_taint_set_leaves_stored_set_unchanged`, which runs on both stores
//! once `assert_control_store_contract!` runs on them (P13' for this store, P29' for PostgreSQL, whose `runs_guard`
//! trigger refuses a shrinking update besides).

use daromadar_types::TaintSet;
use serde_json::json;

use super::super::tenancy::testkit::*;
use crate::store::{Emit, RunStatus, RunStatusChange, TaintState};

/// SEC-TNT-02: writing a smaller taint set leaves the stored set unchanged (spec 14 INV-10): no bit is cleared, the
/// first `tainted_at_ms` stays, nothing is written and no event is appended; a status change keeps the taint too.
#[tokio::test]
async fn sec_tnt_02_smaller_taint_set_leaves_stored_set_unchanged() {
    let store = store().await;
    store
        .create_run(new_run(1, 1), vec![], Emit::none())
        .await
        .unwrap();
    let wide = TaintSet::WEB
        .union(TaintSet::BROWSER)
        .union(TaintSet::FILE_FROM_NETWORK);
    store
        .add_run_taint(run_id(1), wide, T0 + 1, Emit::none())
        .await
        .unwrap();
    let kept = TaintState {
        taint: wide,
        tainted_at_ms: Some(T0 + 1),
    };
    for smaller in [
        TaintSet::EMPTY,
        TaintSet::WEB,
        TaintSet::BROWSER.union(TaintSet::FILE_FROM_NETWORK),
    ] {
        let emit = Emit::audit([ws_event(run_id(1))]);
        let after = store.add_run_taint(run_id(1), smaller, T0 + 9, emit).await;
        assert_eq!(after.unwrap(), kept);
    }
    let row = store.run(ws(1), run_id(1)).await.unwrap();
    assert_eq!((row.taint, row.tainted_at_ms), (wide, Some(T0 + 1)));
    assert_eq!(chain_types(&store, 1).await, ["audit.chain_created"]);
    let running = RunStatusChange {
        from: vec![RunStatus::Queued],
        to: RunStatus::Running,
        wait: None,
        fail_kind: None,
        blocked_reason: None,
        status_detail: json!({}),
        now: T0 + 10,
    };
    let row = store
        .set_run_status(run_id(1), running, Emit::none())
        .await
        .unwrap();
    assert_eq!((row.taint, row.tainted_at_ms), (wide, Some(T0 + 1)));
}
