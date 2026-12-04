# daromadar-audit

Every important action daromadar takes is written to an audit log whose entries are chained by SHA-256 hashes, so a changed or deleted entry is detected. Checkpoints kept outside the database let you prove the log's state at a point in time; from milestone M4 they are also signed with Ed25519. This crate holds the event model, the chain, the verifier and the `AuditLog` trait with an in-memory implementation.

- **Status:** in progress in milestone M2 (signed checkpoints in M4) ([spec 11 §3.4](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Done so far: the event model and its payload rules, the checkpoint data and its digest, the `AuditLog` trait, the hash chain, the head tracker, the in-memory log with its transaction API, the `after` queue, the `[audit]` settings, the store contract, the checkpoint writer (unsigned checkpoints, cadence, startup reconciliation) and the offline verifier with its report. Signing, `keys.jsonl`, the mirror and the ClickHouse comparison arrive with M4 (`m4-telemetry`).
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
| `chain::{payload_hash, genesis_hash, entry_hash, seal, advance}`, `SealedEntry`, `EntryHeader` | the hash chain: each entry's hash covers its header, its payload's hash and the previous entry's hash. The one implementation the in-memory log, the PostgreSQL store and the verifier use (golden vectors A1 to A5b and A10) | 08 §5.2, §5.3 |
| `head::{HeadTracker, PendingHead, Mismatch, HeadCheck, AppendOptions, PreparedAppend}` | detects an append made behind the daemon's back and then holds the workspace's `Effect` tools (the audit integrity hold). Also reachable as `heads::*` | 08 §6.4 |
| `MemAuditLog`, `MemAuditTx` | the in-memory log and its transaction API, which the in-memory control store uses to append inside its own lock | 08 §6.2, §10 |
| `AfterQueue`, `AfterEntry` | the bounded queue of best-effort (`after`) appends, retried with backoff for at most 5 minutes after each was queued; the daemon drives it | 08 §3.2, §6.3 |
| `AuditConfig`, `AuditConfigError` | the `[audit]` table of `daromadar.toml` | 08 §19 |
| `Checkpoint`, `CheckpointSig` | one checkpoint and its stored signature fields; `Checkpoint::digest()` is the checkpoint digest (golden vectors A6 and A7) | 08 §7.1 |
| `CheckpointWriter`, `Cadence`, `Trigger`, `WriteReport`, `ReconcileReport`, `CheckpointError` | creates the checkpoints of every chain: when one is due, the file line first, then the database row and `audit.checkpoint_written`; the checkpoint at shutdown; the startup repair of file lines a crash left without their row | 08 §7.3, §7.4 |
| `CheckpointFileStore`, `CheckpointLine`, `MemCheckpointStore` | the port to the checkpoint files (`<data>/checkpoints/audit/<workspace_id>.jsonl`; the daemon and the CLI implement it on disk), the JSON line format, and an in-memory store for tests | 08 §7.4 |
| `Verifier`, `verify_workspace`, `verify_all`, `VerifyOptions`, `VerifyError` | the offline verifier of `daromadar audit verify`: one pass over a chain, its checkpoint rows and its checkpoint file | 08 §8.1, §8.2 |
| `VerifyReport`, `Finding`, `FindingCode`, `Severity`, `AnchorInfo`, `KeyTrust`, `VerifyExit` | what the verifier found, what the checkpoints anchor, the text and `--json` forms, and the exit code (0, 9, 12 or 2) | 08 §8.3 |
| `AuditLog`, `AuditReceipt`, `StoredEntry`, `ChainInfo`, `ChainHead`, `PurgeReason` | the storage trait that the in-memory log and the PostgreSQL store implement, with `purge_payload` and the checkpoint methods | 08 §10 |
| `AuditError` | the one error type; its messages name rules, ids and sizes, never payload content | 08 §10 |
| `assert_audit_log_contract!`, `contract::AuditLogContractEnv` (feature `test-util`) | the store contract, cases 1 to 10 of spec 08 §10, run on `MemAuditLog` here and on PostgreSQL in `daromadar-store-pg` | 08 §10 |
| `MemAuditLog::{fail_next_appends, tamper, restart_tracker}`, `MemAuditTx::commit_deferred`, `MemTamper` (feature `test-util`) | test hooks: make appends fail, edit rows behind the log's back, simulate a restart, delay the commit report | 08 §6.2, §10 |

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

## Appending inside a transaction

A store method appends its audit events in the same transaction as the change they record (spec 08 §6.1). With the
in-memory log:

```rust,ignore
let mut tx = audit.begin_tx();                    // takes the log's lock; never hold it across `.await`
// ... apply the state change ...
tx.append(AuditTarget::Workspace(ws), events)?;   // seals the events; an error fails the whole transaction
tx.commit();                                      // applies the entries; dropping `tx` instead rolls back
```

Every append compares the stored chain head with the head the daemon last committed. If they differ, someone wrote
to the chain behind the daemon's back: an `audit.head_mismatch` event is written before the new events, and the
workspace enters the audit integrity hold. While the hold is on, `HeadTracker::hold(ws)` is true and an `Effect`
tool's `tool_call.executing` marker is refused with `AuditError::IntegrityHold`, so no such tool runs; `Read` and
`IdempotentWrite` tools keep working. Until `daromadar audit acknowledge` can be used (it arrives with milestone M4
and needs the console password that milestone M7 creates), nothing clears the hold.
A detection whose transaction rolls back is kept, and `HeadTracker::drain_detections` hands it to the daemon, which
writes it on its own. The PostgreSQL store runs the same steps through `HeadTracker::prepare_append`. Like
PostgreSQL's primary key on `(chain_id, seq)`, the in-memory log refuses an append whose sequence number is already
stored (`AuditError::Storage`); that happens only when someone moved the chain head back behind stored entries.

`purge_payload` replaces a payload that holds a leaked secret with a redacted copy (it must carry `"_purged": true`)
and records an `audit.payload_purged` event; the chain still verifies, because each entry's hash covers the
payload's hash, not the payload. A payload that no longer matches its hash is refused
(`AuditError::PayloadAlreadyTampered`), so tampering is never hidden by a purge.

## Checkpoints

A checkpoint records a chain's head (its sequence number and entry hash) outside the database, in
`<data>/checkpoints/audit/<workspace_id>.jsonl`, one JSON line per checkpoint. Each checkpoint also carries the
digest of the one before, so the checkpoints form their own chain. Someone who can change only the database cannot
rewrite history up to the newest checkpoint without the verifier noticing.

Until milestone M4 (`m4-telemetry`) every checkpoint is unsigned, and checkpoints written before then are never
signed later (spec 08 §7.5). They hold against someone who can change only the database. They do not hold against
someone who can also change `<data>/checkpoints/`, also not after signing arrives.

The daemon owns one `CheckpointWriter` (planned: `daromadar serve` drives it, available from milestone M2):

```rust,ignore
let mut writer = CheckpointWriter::new(log, files, tracker, clock, Cadence::from_config(&audit_cfg));
writer.reconcile_startup().await?;     // after the head tracker is seeded
writer.tick().await?;                  // every 30 s: a checkpoint where one is due
writer.shutdown().await?;              // clean shutdown, before the database pool closes
```

A checkpoint is due after `checkpoint_every_events` new events, or after `checkpoint_every` when the chain grew by
more than the last checkpoint's own `audit.checkpoint_written` event, so an idle chain is not checkpointed again.
That event alone never counts as growth, so a `checkpoint_every_events` below 2 acts as 2. The
checkpoint anchors the head the daemon last committed, never a fresh read of the database. If writing the database
row fails after the file line was written, the same checkpoint is stored at the next call, so a checkpoint number
never gets two different lines. At startup, file lines that a crash left without their row are inserted when they
chain to the database's checkpoints and name an entry at or below the database head; other lines stay in the file
for the verifier to report.

## Verifying the chain

`verify_workspace` checks one chain against its checkpoint rows and checkpoint file (planned: `daromadar audit
verify`, available from milestone M2, runs it in the CLI without the daemon):

```rust,ignore
let report = verify_workspace(&*log, &*files, ws, &VerifyOptions::default()).await?;
print!("{}", report.to_text());
std::process::exit(i32::from(report.exit().code()));
```

It recomputes the genesis, every link, entry hash and payload hash, checks purged payloads against their purge
records, and checks each checkpoint line: its digest, its link to the previous checkpoint, and that the entry it
anchors still has the same hash. It reports every finding in one pass (at most 1,000 listed per chain; the exit code
counts all of them). It may also run while the daemon appends: when the entries run past the chain head it read
first, it reads the chain row again (at most three times) and compares the entries with that later head, so events
appended during the check are not reported as `HEAD_MISMATCH`. With unsigned checkpoints the report looks like this:

```text
workspace 019b76da-…  chain 019b76da-…
  entries      1..28 checked
  head         seq 28  197a6c…21
  anchor       none signed
  db anchor    checkpoint #2  seq 22  unsigned: holds against a database-only writer only
  tail         seq 23..28 (6 entries) after the newest checkpoint; seq 1..28 not covered by a signed checkpoint
  key trust    none (no signing key yet)
  external     clickhouse: disabled; mirror: disabled
  findings     2 warnings (NO_CHECKPOINT, UNSIGNED_CHECKPOINT: 2 checkpoints, #1..#2)
  result       OK: no tamper found; a database-only writer is detected through seq 22; a writer of the database and <data>/checkpoints is not detected (no signed checkpoint)
```

Exit codes: 0 when there is no Error finding (warnings are fine), 9 when there is tamper evidence, 12 when
verification could not run (the store cannot be read, a checkpoint file cannot be read, or the checkpoint directory
is missing while the chain has checkpoints), 2 for bad arguments. Until M4, `--keys`, `--trust-key` and
`--mirror-dir` exit 2, and a signed checkpoint line or row is the Error `CHECKPOINT_KEY_UNKNOWN`, because no genuine
signature can exist yet. What the verifier cannot detect is written in [spec 08 §8.5](../../specs/08-AUDIT-AND-TELEMETRY.md):
most importantly, a consistent rewrite of the entries after the newest checkpoint.

## The `[audit]` settings

`AuditConfig` reads the `[audit]` table of `daromadar.toml` (planned: `daromadar serve` loads it, available from
milestone M2). Unknown keys are errors; durations and sizes are unit strings.

| key | default | meaning |
|---|---|---|
| `checkpoint_every_events` | `256` | a checkpoint is due when the chain has grown by this many events (a value below 2 acts as 2) |
| `checkpoint_every` | `"10m"` | a checkpoint is due when this much time has passed and the chain grew |
| `checkpoint_dir` | `""` | where checkpoint files go; empty means `<data>/checkpoints/audit` |
| `checkpoint_mirror_dir` | `""` | a second copy; any other value is refused until milestone M4 (`m4-telemetry`) |
| `max_payload_size` | `"16KiB"` | the largest event payload |
| `after_queue_max` | `1000` | how many best-effort events wait for a retry |

## Working on this crate

Read [spec 08](../../specs/08-AUDIT-AND-TELEMETRY.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-audit --lib`; the slow tier (`--profile slow`) adds the 64 × 10,000 append stress run, contract case 3, the verifier proptest with spec 08's full parameters (and its 10,000-case mutation run), 2,000 unsigned checkpoints, and a 1,000,000-entry chain, all of which take longer than the fast tier's 100 ms per test. The red-team rows SEC-AUD-01 to SEC-AUD-04 are in `src/redteam.rs`. The catalogue tests in `src/tests.rs` read spec 08 §4 itself, so a row added to the spec without a matching `EVENT_TYPES` entry makes them fail. Golden vectors live in `testdata/golden/`; the verify report's text and `--json` forms are compared with the golden files in `testdata/verify/` (when a change of the form is meant, the failing test prints the new output to copy into the file).

To run the store contract on another `AuditLog`, implement `contract::AuditLogContractEnv` and invoke the macro (with
the dev dependency `daromadar-audit = { workspace = true, features = ["test-util"] }`):

```rust,ignore
daromadar_audit::assert_audit_log_contract!(MyEnv::create(), runner = tokio_runner);
```

Each case must get a log that sees only the chains that case creates (its own database or schema, or the cases run
one at a time). Case 4 writes to every chain the log sees and other cases check exact sequence numbers, so cases
that share a database fail at random when they run in parallel.
