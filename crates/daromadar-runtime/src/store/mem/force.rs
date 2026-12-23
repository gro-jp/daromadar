//! `MemControlStore::force_call_state` (spec 13 §12, spec 00 §3.4): a test helper for the dispatcher tests that need
//! a ledger row in a given state. Compiled under `cfg(test)` and feature `test-util` only.
#![cfg(any(test, feature = "test-util"))]

use daromadar_types::CallId;

use super::control::MemControlStore;
use crate::ledger::CallState;
use crate::store::error::{StoreError, StoreResult};
use crate::store::records::CallRecord;

impl MemControlStore {
    /// Sets the call's `state` without the §7.1 checks (no table check, no fence, no CAS, no `CHECK`, no audit event)
    /// and gives the row the next `change_seq` of its run, as every update does. The other columns stay as they are,
    /// so the caller sets up whatever the state it forces implies. `NotFound { entity: "tool_call" }` for an unknown
    /// call.
    pub fn force_call_state(&self, call: CallId, state: CallState) -> StoreResult<CallRecord> {
        let mut st = self.state();
        let run_id = st
            .calls
            .get(&call)
            .map(|c| c.run_id)
            .ok_or(StoreError::NotFound {
                entity: "tool_call",
            })?;
        let seq = st.runs.get_mut(&run_id).map(|r| {
            r.last_change_seq = r.last_change_seq.saturating_add(1);
            r.last_change_seq
        });
        let row = st.calls.get_mut(&call).ok_or(StoreError::NotFound {
            entity: "tool_call",
        })?;
        row.state = state;
        if let Some(seq) = seq {
            row.change_seq = seq;
        }
        Ok(row.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use daromadar_types::CallId;
    use daromadar_types::control_mac::FakeControlMacKey;

    use crate::ledger::CallState;
    use crate::store::contract::CONTRACT_MAC_KEY;
    use crate::store::fixtures::{self, run_id, turn_id, uuid};
    use crate::store::{MemControlStore, StoreError};

    #[test]
    fn force_call_state_skips_every_check() {
        let store = MemControlStore::for_tests(Arc::new(FakeControlMacKey::new(CONTRACT_MAC_KEY)));
        let call = CallId::from_uuid(uuid(70));
        {
            let mut st = store.state();
            let mut run = fixtures::run(run_id(50));
            run.last_change_seq = 4;
            st.runs.insert(run.run_id, run);
            st.calls
                .insert(call, fixtures::call(call, run_id(50), turn_id(60), None));
        }
        // requested → done is not in table 5.2; the helper sets it anyway.
        let row = store.force_call_state(call, CallState::Done).unwrap();
        assert_eq!((row.state, row.change_seq), (CallState::Done, 5));
        assert_eq!(store.state().runs[&run_id(50)].last_change_seq, 5);
        assert_eq!(store.state().calls[&call].state, CallState::Done);
        assert!(matches!(
            store.force_call_state(CallId::from_uuid(uuid(71)), CallState::Allowed),
            Err(StoreError::NotFound {
                entity: "tool_call"
            })
        ));
    }
}
