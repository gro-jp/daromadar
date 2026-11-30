//! Decoding of `zaamin.*` rows into the zaamin-core record types, and integer conversions.
//!
//! Unknown enum strings, wrong digest lengths and out-of-range integers are `ZaaminError::Corrupt`: the DDL checks
//! make them impossible unless the schema was changed by hand. A schedule row is the exception: what cannot be read in
//! it is named in the record, so that one bad row stops neither the listing nor the other schedules.

use sqlx::Row;
use sqlx::postgres::PgRow;
use zaamin_core::cron::ScheduleRecord;
use zaamin_core::{
    EntryKind, EntryState, JournalEntry, MisfirePolicy, PromiseRecord, PromiseSettlement,
    PromiseState, RunFailure, RunId, RunRecord, RunStatus, ScheduleId, ScheduleSpec, StepFailure,
    WaitKind, WorkerId, WorkflowKey, ZaaminError,
};

use crate::error::TxError;

/// The column list of [`run_record`].
pub(crate) const RUN_COLS: &str = "run_id, workflow_name, workflow_version, status, wait_kind, wait_ref, priority, \
     idempotency_key, input, input_digest, output, failure, block_detail, labels, parent_run_id, parent_promise, \
     cancel_with_parent, schedule_id, scheduled_for_ms, next_wake_at_ms, lease_epoch, incarnation, lease_worker_id, \
     lease_expires_at_ms, claim_count, reclaim_count, cancel_requested_at_ms, cancel_reason, created_at_ms, \
     updated_at_ms, started_at_ms, finished_at_ms";

/// The column list of [`journal_entry`].
pub(crate) const ENTRY_COLS: &str = "seq, kind, name, input_hash, state, attempt, output, failure, retry_at_ms, \
     wake_at_ms, started_at_ms, recorded_at_ms, lease_epoch";

/// The column list of [`promise_record`].
pub(crate) const PROMISE_COLS: &str = "run_id, name, state, value, value_digest, deadline_at_ms, created_by_run, \
     created_at_ms, settled_at_ms, settled_by";

/// The column list of [`schedule_record`].
pub(crate) const SCHEDULE_COLS: &str = "schedule_id, name, cron_expr, time_zone, workflow_name, workflow_version, \
     input, priority, misfire_policy, misfire_grace_ms, max_catchup, enabled, next_tick_ms, last_tick_ms, \
     skipped_ticks, labels, created_at_ms, updated_at_ms";

/// `u32` → `INTEGER` (journal positions, attempts, versions).
pub(crate) fn to_i32(what: &'static str, v: u32) -> Result<i32, ZaaminError> {
    i32::try_from(v).map_err(|_| ZaaminError::InvalidName { what })
}

/// `u64` → `BIGINT` (durations).
pub(crate) fn to_i64(what: &'static str, v: u64) -> Result<i64, ZaaminError> {
    i64::try_from(v).map_err(|_| ZaaminError::InvalidName { what })
}

/// `INTEGER` → `u32`.
pub(crate) fn from_i32(what: &'static str, v: i32) -> Result<u32, ZaaminError> {
    u32::try_from(v).map_err(|_| ZaaminError::Corrupt { what })
}

/// `BIGINT` → `u64`.
pub(crate) fn from_i64(what: &'static str, v: i64) -> Result<u64, ZaaminError> {
    u64::try_from(v).map_err(|_| ZaaminError::Corrupt { what })
}

/// `BYTEA` of length 32 → digest.
pub(crate) fn digest32(what: &'static str, v: &[u8]) -> Result<[u8; 32], ZaaminError> {
    <[u8; 32]>::try_from(v).map_err(|_| ZaaminError::Corrupt { what })
}

/// A JSONB column decoded into `T`.
pub(crate) fn from_json<T: serde::de::DeserializeOwned>(
    what: &'static str,
    v: Option<serde_json::Value>,
) -> Result<Option<T>, ZaaminError> {
    v.map(|v| serde_json::from_value(v).map_err(|_| ZaaminError::Corrupt { what }))
        .transpose()
}

/// A value encoded as JSON for a JSONB column.
pub(crate) fn to_json<T: serde::Serialize>(
    what: &'static str,
    v: &T,
) -> Result<serde_json::Value, ZaaminError> {
    serde_json::to_value(v).map_err(|e| ZaaminError::codec(what, &e))
}

/// Registered keys as the two parallel arrays of `unnest($1::text[], $2::int[])`; an invalid key (name rules,
/// version above `WorkflowKey::MAX_VERSION`) is `InvalidName`, as in every store.
pub(crate) fn key_arrays(keys: &[WorkflowKey]) -> Result<(Vec<String>, Vec<i32>), ZaaminError> {
    zaamin_core::validate_keys(keys)?;
    let names = keys.iter().map(|k| k.name.clone()).collect();
    let versions = keys
        .iter()
        .map(|k| to_i32("workflow_version", k.version))
        .collect::<Result<_, _>>()?;
    Ok((names, versions))
}

/// Decodes a row selected with [`RUN_COLS`].
pub(crate) fn run_record(r: &PgRow) -> Result<RunRecord, TxError> {
    let status = RunStatus::parse(&r.try_get::<String, _>("status")?)?;
    let wait_kind = r
        .try_get::<Option<String>, _>("wait_kind")?
        .map(|s| WaitKind::parse(&s))
        .transpose()?;
    Ok(RunRecord {
        run_id: RunId(r.try_get("run_id")?),
        workflow: WorkflowKey {
            name: r.try_get("workflow_name")?,
            version: from_i32("workflow_version", r.try_get("workflow_version")?)?,
        },
        status,
        wait_kind,
        wait_ref: r.try_get("wait_ref")?,
        priority: r.try_get("priority")?,
        idempotency_key: r.try_get("idempotency_key")?,
        input: r.try_get("input")?,
        input_digest: digest32("input_digest", &r.try_get::<Vec<u8>, _>("input_digest")?)?,
        output: r.try_get("output")?,
        failure: from_json::<RunFailure>("run_failure", r.try_get("failure")?)?,
        block_detail: r.try_get("block_detail")?,
        labels: r.try_get("labels")?,
        parent_run_id: r
            .try_get::<Option<uuid::Uuid>, _>("parent_run_id")?
            .map(RunId),
        parent_promise: r.try_get("parent_promise")?,
        cancel_with_parent: r.try_get("cancel_with_parent")?,
        schedule_id: r
            .try_get::<Option<uuid::Uuid>, _>("schedule_id")?
            .map(ScheduleId),
        scheduled_for_ms: r.try_get("scheduled_for_ms")?,
        next_wake_at_ms: r.try_get("next_wake_at_ms")?,
        lease_epoch: r.try_get("lease_epoch")?,
        incarnation: r.try_get("incarnation")?,
        lease_worker_id: r
            .try_get::<Option<String>, _>("lease_worker_id")?
            .map(WorkerId),
        lease_expires_at_ms: r.try_get("lease_expires_at_ms")?,
        claim_count: from_i32("claim_count", r.try_get("claim_count")?)?,
        reclaim_count: from_i32("reclaim_count", r.try_get("reclaim_count")?)?,
        cancel_requested_at_ms: r.try_get("cancel_requested_at_ms")?,
        cancel_reason: r.try_get("cancel_reason")?,
        created_at_ms: r.try_get("created_at_ms")?,
        updated_at_ms: r.try_get("updated_at_ms")?,
        started_at_ms: r.try_get("started_at_ms")?,
        finished_at_ms: r.try_get("finished_at_ms")?,
    })
}

/// Decodes a row selected with [`ENTRY_COLS`].
pub(crate) fn journal_entry(r: &PgRow) -> Result<JournalEntry, TxError> {
    Ok(JournalEntry {
        seq: from_i32("seq", r.try_get("seq")?)?,
        kind: EntryKind::parse(&r.try_get::<String, _>("kind")?)?,
        name: r.try_get("name")?,
        input_hash: digest32("input_hash", &r.try_get::<Vec<u8>, _>("input_hash")?)?,
        state: EntryState::parse(&r.try_get::<String, _>("state")?)?,
        output: r.try_get("output")?,
        attempt: from_i32("attempt", r.try_get("attempt")?)?,
        failure: from_json::<StepFailure>("step_failure", r.try_get("failure")?)?,
        retry_at_ms: r.try_get("retry_at_ms")?,
        wake_at_ms: r.try_get("wake_at_ms")?,
        started_at_ms: r.try_get("started_at_ms")?,
        recorded_at_ms: r.try_get("recorded_at_ms")?,
        lease_epoch: r.try_get("lease_epoch")?,
    })
}

/// Decodes a row selected with [`PROMISE_COLS`].
pub(crate) fn promise_record(r: &PgRow) -> Result<PromiseRecord, TxError> {
    let state = PromiseState::parse(&r.try_get::<String, _>("state")?)?;
    Ok(PromiseRecord {
        run_id: RunId(r.try_get("run_id")?),
        name: r.try_get("name")?,
        state,
        settlement: PromiseSettlement::from_stored(state, r.try_get("value")?)?,
        deadline_at_ms: r.try_get("deadline_at_ms")?,
        created_by_run: r.try_get("created_by_run")?,
        created_at_ms: r.try_get("created_at_ms")?,
        settled_at_ms: r.try_get("settled_at_ms")?,
        settled_by: r.try_get("settled_by")?,
    })
}

/// `value`, or the default with `field` noted in `bad` when it does not decode.
fn or_default<T: Default, E>(
    field: &'static str,
    value: Result<T, E>,
    bad: &mut Vec<&'static str>,
) -> T {
    value.unwrap_or_else(|_| {
        bad.push(field);
        T::default()
    })
}

/// Decodes a row selected with [`SCHEDULE_COLS`]. Fields that do not decode, and a spec that the store would not accept
/// today, are named in [`ScheduleRecord::unreadable`] instead of being errors.
pub(crate) fn schedule_record(r: &PgRow) -> Result<ScheduleRecord, TxError> {
    let mut bad = Vec::new();
    let version = r.try_get::<Option<i32>, _>("workflow_version")?;
    let policy = MisfirePolicy::parse(&r.try_get::<String, _>("misfire_policy")?);
    let grace = from_i64("misfire_grace_ms", r.try_get("misfire_grace_ms")?);
    let catchup = from_i32("max_catchup", r.try_get("max_catchup")?);
    let spec = ScheduleSpec {
        name: r.try_get("name")?,
        cron_expr: r.try_get("cron_expr")?,
        time_zone: r.try_get("time_zone")?,
        workflow_name: r.try_get("workflow_name")?,
        workflow_version: version.map(|v| {
            or_default(
                "workflow_version",
                from_i32("workflow_version", v),
                &mut bad,
            )
        }),
        input: or_default("input", r.try_get("input"), &mut bad),
        priority: r.try_get("priority")?,
        misfire_policy: or_default("misfire_policy", policy, &mut bad),
        misfire_grace_ms: or_default("misfire_grace_ms", grace, &mut bad),
        max_catchup: or_default("max_catchup", catchup, &mut bad),
        enabled: r.try_get("enabled")?,
        labels: or_default("labels", r.try_get("labels"), &mut bad),
    };
    match spec.validate() {
        Ok(()) => {}
        Err(ZaaminError::InvalidSchedule { field }) if bad.contains(&field) => {}
        Err(ZaaminError::InvalidSchedule { field }) => bad.push(field),
        Err(ZaaminError::InvalidName { .. }) => bad.push("workflow_name"),
        Err(ZaaminError::PayloadTooDeep { what, .. } | ZaaminError::NulCharacter { what }) => {
            bad.push(what);
        }
        Err(_) => bad.push("cron_expr"),
    }
    Ok(ScheduleRecord {
        schedule_id: ScheduleId(r.try_get("schedule_id")?),
        spec,
        next_tick_ms: r.try_get("next_tick_ms")?,
        last_tick_ms: r.try_get("last_tick_ms")?,
        // A counter only: a bad one is no reason not to fire.
        skipped_ticks: from_i64("skipped_ticks", r.try_get("skipped_ticks")?).unwrap_or(0),
        created_at_ms: r.try_get("created_at_ms")?,
        updated_at_ms: r.try_get("updated_at_ms")?,
        unreadable: bad,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn integer_conversions() {
        assert_eq!(to_i32("seq", 7), Ok(7));
        assert_eq!(
            to_i32("seq", u32::MAX),
            Err(ZaaminError::InvalidName { what: "seq" })
        );
        assert_eq!(to_i64("lease_ms", 5), Ok(5));
        assert!(to_i64("lease_ms", u64::MAX).is_err());
        assert_eq!(from_i32("seq", 3), Ok(3));
        assert_eq!(
            from_i32("seq", -1),
            Err(ZaaminError::Corrupt { what: "seq" })
        );
        assert_eq!(from_i64("n", 9), Ok(9));
        assert!(from_i64("n", -9).is_err());
    }

    #[test]
    fn digests_and_json() {
        assert_eq!(digest32("d", &[1; 32]), Ok([1; 32]));
        assert_eq!(
            digest32("d", &[1; 31]),
            Err(ZaaminError::Corrupt { what: "d" })
        );
        let f = StepFailure {
            code: "c".into(),
            message: "m".into(),
            attempts: 2,
        };
        let v = to_json("failure", &f).unwrap();
        assert_eq!(from_json::<StepFailure>("f", Some(v)).unwrap(), Some(f));
        assert_eq!(from_json::<StepFailure>("f", None).unwrap(), None);
        assert_eq!(
            from_json::<StepFailure>("f", Some(json!(3))),
            Err(ZaaminError::Corrupt { what: "f" })
        );
    }

    #[test]
    fn registered_key_arrays() {
        let keys = [
            WorkflowKey::new("a", 1).unwrap(),
            WorkflowKey::new("b", 2).unwrap(),
        ];
        assert_eq!(
            key_arrays(&keys).unwrap(),
            (vec!["a".to_owned(), "b".to_owned()], vec![1, 2])
        );
        let bad = [WorkflowKey {
            name: "a".into(),
            version: u32::MAX,
        }];
        assert!(key_arrays(&bad).is_err());
    }
}
