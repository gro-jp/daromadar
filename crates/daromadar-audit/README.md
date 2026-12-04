# daromadar-audit

Every important action daromadar takes is written to an audit log whose entries are chained by SHA-256 hashes, so a changed or deleted entry is detected. Checkpoints kept outside the database let you prove the log's state at a point in time; from milestone M4 they are also signed with Ed25519. This crate holds the event model, the chain, the verifier and the `AuditLog` trait with an in-memory implementation.

- **Status:** in progress in milestone M2 (signed checkpoints in M4) ([spec 11 §3.4](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Done so far: the event model and its payload rules, the checkpoint data and its digest, and the `AuditLog` trait. The hash chain, the head tracker, the in-memory log and the verifier follow in later M2 packages.
- **Defined by:** [spec 08](../../specs/08-AUDIT-AND-TELEMETRY.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 18).
- **Kind:** pure (a daromadar crate held to the core rule: no network, database, process or file I/O).
- **Licence:** MIT OR Apache-2.0.

## What is in the crate today

| item | what it is | spec |
|---|---|---|
| `EVENT_TYPES` | the sorted list of every audit event type of spec 08 §4 (114 names). It is complete from M2, also for event types that no code writes yet, so the database check and the verifier know every name from the start | 08 §3.4 |
| `AuditEvent` | one event with its typed payload. Only the 55 event types that M2 writes have a variant (`TYPED_EVENT_TYPES`); the others get theirs with the code that first writes them | 08 §3.4, §4 |
| `NewAuditEvent`, `AuditTarget`, `Scope`, `WriteClass` | what an emitter hands to the store: the event, the run and actor of the header, and which chains it goes to | 08 §3.2, §3.4 |
| `payloads::*` | one struct per typed event, with exactly the fields of its §4 row (`deny_unknown_fields`), and the shared objects `Evaluation`, `AuditUsage` and the grant constraint | 08 §4 |
| `payload::{validate, normalise, cap_text, cut_to, check_size}` | the payload rules: a JSON object, no floating-point numbers, U+0000 replaced (two keys that would become equal are an error), owner feedback cut to 1 KiB, tool arguments cut to 8 KiB, and the size limit `audit.max_payload_size` | 08 §3.3, §5.2 |
| `Checkpoint`, `CheckpointSig` | one checkpoint and its stored signature fields; `Checkpoint::digest()` is the checkpoint digest (golden vectors A6 and A7) | 08 §7.1 |
| `AuditLog`, `AuditReceipt`, `StoredEntry`, `ChainInfo`, `ChainHead`, `PurgeReason` | the storage trait that the in-memory log and the PostgreSQL store implement, with `purge_payload` and the checkpoint methods | 08 §10 |
| `AuditError` | the one error type; its messages name rules, ids and sizes, never payload content | 08 §10 |

How an emitter builds an event:

```rust,ignore
use daromadar_audit::{AuditEvent, NewAuditEvent, payloads::RunStatusChanged};

let event = NewAuditEvent {
    event: AuditEvent::from(RunStatusChanged {
        run_id,
        from: "running".into(),
        to: "waiting_approval".into(),
        reason_code: "approval_pending".into(),
    }),
    run_id: Some(run_id),
    actor_id: Some(daemon_actor),
};
let stored = event.event.payload_json()?; // the JSON object that is stored and hashed
```

`payload_json` checks the row's conditional rules (for example `tool_call.failed` needs `blocked_by` exactly when
`error_class` is `reeval_blocked`) and fails with `AuditError::PayloadNotCanonical` naming the rule.

For `tool_call.requested`, pass the scrubbed arguments whole. When their canonical encoding is larger than 8 KiB,
`payload_json` cuts them (`ToolCallRequested::with_capped_args`) and sets `args_truncated: true`. The cut is the same
every time: object keys are kept in byte order while they fit, the first one that does not fit is cut, and the
rest are dropped.

## Working on this crate

Read [spec 08](../../specs/08-AUDIT-AND-TELEMETRY.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-audit --lib`. The catalogue tests in `src/tests.rs` read spec 08 §4 itself, so a row added to the spec without a matching `EVENT_TYPES` entry makes them fail. Golden vectors live in `testdata/golden/`.
