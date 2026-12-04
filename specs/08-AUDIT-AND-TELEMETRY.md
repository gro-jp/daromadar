# 08 — Audit and Telemetry

This spec defines two crates. `daromadar-audit` is the audit event model: a per-workspace SHA-256 hash chain in
PostgreSQL, signed checkpoints kept outside the database, the verifier, and the purge procedure for leaked data.
`daromadar-otel` covers OpenTelemetry tracing to a local collector, the GenAI attribute constants, the ClickHouse
analytics schema fed from the PostgreSQL `telemetry_outbox`, the analytics queries, and `daromadar stats`.
PostgreSQL is the system of record. ClickHouse and the trace pipeline are derived views. They can be lost and rebuilt,
and the agent keeps working without them.

## 1. Scope, crates and dependencies

| crate | contains | I/O |
|---|---|---|
| `daromadar-audit` | `AuditEvent` catalog (§4), payload validation and the `canon` encodings of payload, entry, genesis and checkpoint (§5), chain sealing (§5), `HeadTracker` (§6.4), checkpoint model and signing (§7), `Verifier` (§8), purge model (§9), `AuditLog` trait, `MemAuditLog`, `assert_audit_log_contract!` (§10) | none (pure; checkpoint file I/O goes through the injected `CheckpointFileStore` trait) |
| `daromadar-otel` | tracer/logger setup (§11), `Telemetry` trait + `OtelTelemetry` + `RecordingTelemetry` (§12), `semconv::genai` constants (§13), ClickHouse DDL files + row structs (§14), outbox consumer (§15), collector requirements (§16), analytics SQL + forecast math (§17) | OTLP export via `opentelemetry-otlp` (blocking reqwest client, SDK threads); ClickHouse HTTP via `ClickHouseHttpSink` in module `system` |

The normalised usage type is not in either crate. It lives in `daromadar_types::usage` (§13.3), because
`daromadar-providers`, `daromadar-policy`, `daromadar-otel`, `daromadar-runtime` and `daromadar-store-pg` all use it
and spec 00 allows none of them to depend on `daromadar-otel` except store-pg. This spec fixes the field names and
semantics. Spec 05 owns the per-vendor conversion into it.

PostgreSQL implementations (`PgAuditLog`, outbox source/writer, the in-transaction appender) live in
`daromadar-store-pg` (spec 13), which owns the DDL of `daromadar.audit_chains`, `audit_events`, `audit_payloads`,
`audit_checkpoints` and `telemetry_outbox`. This spec defines what those tables mean, which columns they need and
which invariants they hold (§5.4, §15.1). Spec 13's DDL follows these definitions.

Dependencies (versions only in spec 00's verified dependency table; samples use `workspace = true`):

```toml
# crates/daromadar-audit/Cargo.toml
[dependencies]
daromadar-types = { workspace = true }   # ids, canon, Clock, IdGen, Entropy, TaintSet
sha2            = { workspace = true }   # SHA-256
ed25519-dalek   = { workspace = true }   # Ed25519 sign/verify; same crate tijori-core uses (spec 00 rows 13, 18)
zeroize         = { workspace = true }
serde           = { workspace = true, features = ["derive"] }
serde_json      = { workspace = true }
thiserror       = { workspace = true }
async-trait     = { workspace = true }
hex             = { workspace = true }
base64          = { workspace = true }
parking_lot     = { workspace = true }   # MemAuditLog mutex (§6.2); spec 00 row 18
# no `ring`: it is only the rustls provider (spec 00)

# crates/daromadar-otel/Cargo.toml
[dependencies]
daromadar-types       = { workspace = true }
opentelemetry         = { workspace = true }
opentelemetry_sdk     = { workspace = true }   # features: ["trace", "logs"]
opentelemetry-otlp    = { workspace = true }   # default-features = false, features = ["http-proto", "reqwest-blocking-client", "trace", "logs"]
opentelemetry-appender-tracing = { workspace = true }
tracing               = { workspace = true }
tracing-subscriber    = { workspace = true }
tracing-opentelemetry = { workspace = true }
reqwest               = { workspace = true }   # async, for ClickHouse HTTP; no TLS feature needed on loopback
serde, serde_json, thiserror, async-trait, tokio = { workspace = true }
```

- OTel family: opentelemetry / `_sdk` / `-otlp` 0.33 with tracing-opentelemetry 0.34 are the compatible set
  [research: clickstack Q4a] [research: deps Q1-otel]. Upgrade the whole family together.
- `http-proto` + `reqwest-blocking-client` avoids tonic and protoc. The SDK's batch processors export on
  SDK-owned threads, so the blocking client is the documented choice [research: clickstack Q4b].
- No OTLP TLS feature is enabled. `reqwest-rustls` would bring aws-lc-rs [research: deps Q1-otel], and the
  collector is on loopback. **Probe:** `cargo tree -e features -i opentelemetry-otlp` shows no `rustls`,
  `aws-lc-rs` or `native-tls` edge, and cargo-deny `[bans]` passes.
- Metrics are not exported in v1. The typed ClickHouse tables (§14) take their place.
- `opentelemetry-semantic-conventions` is NOT used at all (spec 00 §12 lists it as not used, and neither Cargo.toml
  above declares it). Its `gen_ai.*` keys still carry the pre-move names (`gen_ai.system`, `cache_creation`), all
  deprecated behind `semconv_experimental` [research: clickstack Q4c]. Every attribute key daromadar sets, including
  the three resource keys of §11, is an own constant in `daromadar_otel::semconv`.
- Ed25519 comes from `ed25519-dalek`, the crate spec 00 assigns to `daromadar-audit` (row 18 deps: `sha2`,
  `ed25519-dalek`, `zeroize`, `hex`, `base64`, `parking_lot`) and that `tijori-core` already uses for vault
  checkpoints (spec 04), so the workspace has one Ed25519 implementation and the audit crate adds no crate to the
  tree. Spec 00's verified-lines row for `ed25519-dalek` names `tijori-core, daromadar-audit`. `daromadar-audit` does
  not depend on `ring`; in spec 00 `ring` is the workspace's rustls crypto provider only (brief §1). API used:
  `SigningKey::from_bytes(&[u8; 32])`, `Signer::sign`, `SigningKey::verifying_key()`,
  `VerifyingKey::from_bytes(&[u8; 32])`, `VerifyingKey::verify_strict(msg, &Signature)`. **Probe:** these names on
  the version pinned in spec 00's verified lines, with feature `zeroize` only (settled `changed`: 3.0.0 has these
  names and no `std` feature, spec 00 §12).

## 2. Guarantees and non-guarantees

| property | statement |
|---|---|
| Integrity | The audit chain is **tamper-evident against an attacker who cannot also rewrite the external checkpoint**. Any change, insertion, deletion or reordering at or below the latest signed checkpoint's `seq` is detected by `daromadar audit verify`. |
| Unanchored tail | Events after the latest signed checkpoint can be rewritten or truncated by a database writer without detection. The verifier reports the tail's length. Checkpoint cadence (§7.3) bounds it. Unsigned checkpoints (written while the vault is sealed) protect only against a database-only writer (spec 14 ADV-04a), not against one who can also rewrite `<data>/checkpoints/` (ADV-04b). |
| Key trust | Signatures prove authorship only relative to a trusted public key. Without `--trust-key` or an external `--keys` file, `daromadar audit verify` trusts the local `keys.jsonl`, which ADV-04b can replace. The ClickHouse copy and the mirror carry the public key too, and verify compares them by default (§8.2). |
| Atomicity | Every state transition that the catalog marks `tx` commits in the same PostgreSQL transaction as its audit event. If the audit append fails, the transition fails. An effect whose `tool_call.executing` event cannot be committed never runs. |
| Before-use | Events marked `before` (secret use, approved-intent execution) commit before the action proceeds. If the commit fails, the action is denied. |
| Content | Audit payloads and spans never contain secret values, prompt text, model output or tool output. They carry handles, digests, sizes, codes and scrubbed, truncated arguments (§3.3). |
| Truthfulness | The chain proves that rows were not altered after they were written. It does not prove that the writer (the daemon) told the truth. A compromised daemon writes false events. |
| Analytics | ClickHouse tables are eventually consistent, deduplicated views. Duplicates are possible before merges, so queries use `FINAL` (§14). An outage delays analytics only. |
| Traces | Spans are diagnostic and can be dropped: queue full, collector down, crash. They are never used for accounting or audit. |

Spec 14 lists these as invariants and places the residual risks in its risk register.

## 3. Audit event model

### 3.1 Header (hashed)

Every chain entry carries these fields. All of them are covered by `entry_hash`:

| field | type | notes |
|---|---|---|
| `chain_id` | `Uuid` | one chain per workspace (`audit_chains.workspace_id` unique) |
| `seq` | `u64` (PG `BIGINT`, ≤ `i64::MAX`) | gapless from 1, assigned under the chain-head row lock |
| `recorded_at_ms` | `i64` | monotonic per chain: `max(clock_now, head_recorded_at_ms)` |
| `event_type` | `&'static str` | `^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$`, ≤ 64 bytes, from §4 only. Spec 13's `audit_events` CHECK must use exactly this regex (the first segment contains `_`, e.g. `tool_call`) |
| `run_id` | `Option<RunId>` | |
| `actor_id` | `Option<ActorId>` | the owner actor, or the workspace's daemon actor (spec 13 `actors`) for daemon-originated events |
| `payload_hash` | `[u8; 32]` | §5.2 |
| `prev_hash` | `[u8; 32]` | genesis hash for `seq = 1` |
| `entry_hash` | `[u8; 32]` | §5.3 |

### 3.2 Scope and write class

- **Scope** `ws`: appended to the run's or object's workspace chain. Scope `sys` covers daemon-wide events: daemon
  start/stop, vault seal state, provider profiles and status (one per installation, spec 05), console and API
  authentication, the egress drop counter, the per-table control-row re-MAC of a host-root rotation
  (`control.mac_rekeyed`, one transaction across every workspace's rows). A `sys` event is appended to EVERY workspace
  chain in one transaction, locking chain heads in ascending `chain_id` order. Each copy has its own seq. A `sys`
  event raised while no chain exists yet (e.g. `vault.created` during `daromadar init`) stays in the `after` queue
  and is appended right after `audit.chain_created` of the first chain.
- **Write class:**
  - `tx`: same transaction as the state change it records.
  - `before`: standalone append that must commit before the action proceeds; on failure the action is denied.
  - `after`: best-effort append after the fact, retried from a bounded in-memory queue (1,000 events, 5 min). When
    the queue overflows, the dropped count is logged and shown by `daromadar doctor`. The queue is a pure structure
    in `daromadar-audit` (`after::AfterQueue`: push, the entries due at a given time by the §6.3 backoff, the drop
    counter; no task, no clock of its own). The daemon owns the one instance and drives it: it takes the due entries
    with its injected `Clock`, appends them through `AuditLog::append` and publishes `AuditChanged` after each commit.
- Every committed `before` / `after`-queue append and every `sys` fan-out append publishes `AuditChanged { ws }` on
  the daemon bus for each chain written (§6.3, spec 09 §8.3).

### 3.3 Payload rules

1. A payload is a JSON object produced by `serde` from the typed variant (§3.4). Allowed value kinds: null, bool,
   integers in `i64`/`u64`, strings, arrays, objects. **No floating-point numbers.** Fractions are stored as integer
   permille or micros. This is a validation rule applied before hashing (§5.2): spec 00's `jv` encoding can encode
   floats, but an audit payload that contains one is rejected with `AuditError::PayloadNotCanonical("float")`.
2. Ids are canonical lowercase hyphenated UUID strings. Digests are lowercase hex. Times are `i64` ms. Taint fields
   (`taint_bits`, `taint_after`, …) are the `u16` value of `daromadar_types::TaintSet` with the bit values spec 00
   assigns (`WEB = 1<<0`, `BROWSER = 1<<1`, `HTTP = 1<<2`, `UNTRUSTED_MEMORY = 1<<3`, `FILE_FROM_NETWORK = 1<<4`).
   Model-supplied free text (forget reasons, question text, answers) is never stored; its SHA-256 hex is.
3. Strings have U+0000 replaced by U+FFFD before hashing, because PostgreSQL JSONB rejects it.
4. Tool arguments (`args`) are the normalised arguments after `tijori-core` stream scrubbing. They are truncated to
   8 KiB of canonical bytes, with `args_truncated: true` set when cut. Owner feedback text is scrubbed and capped at
   1 KiB. No other free text is allowed in payloads.
5. Canonical payload size limit: `audit.max_payload_size` (default `"16KiB"`, a spec 10 §9.2 size string).
   Builders truncate the designated truncatable fields (`args`, `feedback`) first, then return
   `AuditError::PayloadTooLarge`.
6. A compile-time list of forbidden field names is checked by a test (§Tests): `secret`, `value`, `plaintext`,
   `password`, `token`, `prompt`, `completion`, `output`, `result_text`.

### 3.4 Rust types

```rust
// daromadar-audit/src/event.rs
/// The one draft type for audit events. Every `ControlStore` method (spec 13 `Emit.audit`), spec 12's runtime and
/// every other emitter use it. Specs 12 and 13 formerly called it `AuditDraft`; that name is not used.
pub struct NewAuditEvent {
    pub event: AuditEvent,
    pub run_id: Option<RunId>,
    pub actor_id: Option<ActorId>,
}

pub enum AuditTarget { Workspace(WorkspaceId), AllWorkspaces }   // AllWorkspaces = scope `sys`

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", content = "payload")]            // used for fixtures only; the stored JSON is the payload object
#[non_exhaustive]
pub enum AuditEvent {
    // Exactly one variant per row of §4.1–§4.11, named by the CamelCase of its event_type with the dots removed
    // (`tool_call.pending_approval` → ToolCallPendingApproval, `memory.review.approved` → MemoryReviewApproved),
    // each wrapping a payload struct of the same name:
    RunCreated(RunCreated), RunStatusChanged(RunStatusChanged), /* … */
    AuditVerificationFailed(AuditVerificationFailed),
}

impl AuditEvent {
    pub fn event_type(&self) -> &'static str;      // §4 column 1
    pub fn payload_version(&self) -> u16;          // 1 for every type in v1 (encoded as canon U32, §5.2)
    pub fn scope(&self) -> Scope;                  // Ws | Sys
    pub fn write_class(&self) -> WriteClass;       // Tx | Before | After
    pub fn payload_json(&self) -> Result<serde_json::Value, AuditError>; // §3.3 rules applied
}
pub const EVENT_TYPES: &[&str];                   // every event_type of §4, sorted; used by tests and the verifier
```

Each payload struct is `#[serde(deny_unknown_fields)]`, and its fields are exactly those in §4. Adding a field means
bumping that type's `payload_version`, and the verifier accepts every version it knows. An emitter that needs an
event not in §4 gets it added here first; no other spec defines event_type strings (spec 14 INV-14).

By milestone: `EVENT_TYPES` lists every §4 row from M2, so spec 13's `audit_events` CHECK, the verifier's
`UNKNOWN_EVENT_TYPE` check and the catalogue tests work unchanged from the start. A typed `AuditEvent` variant, its
payload struct, its insta snapshot and its payload-shape cases land with the first emitter of that event (spec 11
§3.4 lists what M2 emits); until then no code can append it.

## 4. Audit event catalog

Legend: scope `ws`/`sys`; class `tx`/`before`/`after`. "tx with" names the spec 13 table whose change shares the
transaction. `?` = optional (omitted when absent; serde `skip_serializing_if = "Option::is_none"`).

Common payload objects, referenced by name below:

- `evaluation` — the summary of one spec 07 `Evaluation`: `verdict` (`allow|ask|deny`), `deny_reason?` (spec 07
  `DenyReason`, snake_case), `rule_ids[]` (ALL determining policies), `obligations[]{kind: rule_ask|taint_step_up|
  soft_budget, rule_id?}` (raised), `discharged[]{kind, rule_id?, grant_id}`, `policy_version_id`, `policy_hash`,
  `taint_bits`, `budget{tokens_used:u64, tokens_reserved_open:u64, turns:u32}`. There is no separate
  `policy.evaluated` event: the evaluation is recorded in the payload of the event that records its outcome
  (§4.12).
- `usage` — `{input_tokens?, cache_read_input_tokens?, cache_write_input_tokens?, output_tokens?,
  reasoning_output_tokens?, source}`: the values of `daromadar_types::usage::Usage` (§13.3) with its record-level
  source.
- `mem` — `{item_kind: fact|note|entity, mem_id, namespace: main|quarantine}` (spec 15 ids).
- `constraint` — a spec 07 `GrantConstraint` in its closed serde form (spec 07 §11.6: `{"kind": call_digest|origin|
  handle_at_origin|binary|path|path_prefix|memory_scope|schedule_op|any_resource, …}`), copied verbatim from the
  `grants.constraint` column. Spec 07 owns the kinds and fields; this spec does not restate them.

### 4.1 Runs (spec 12)

| event_type | scope/class | tx with | payload |
|---|---|---|---|
| `run.created` | ws/tx | `runs` insert | `run_id`, `trigger_origin` (`interactive\|scheduled\|followup\|api`), `role`, `skill?{name,version,digest}`, `task_digest` (SHA-256 hex of task text), `parent_run_id?`, `schedule_id?`, `workflow{name,version}` |
| `run.status_changed` | ws/tx | `runs` update (non-terminal statuses) | `run_id`, `from`, `to` (run status vocabulary, brief §4), `reason_code` |
| `run.status_repaired` | ws/tx | `runs` update by the reconciler | `run_id`, `from`, `to`, `engine_state` (the zaamin terminal state, or `missing` when the zaamin row is gone, e.g. deleted by spec 01 retention), `fail_kind?` (e.g. `engine_terminal`) |
| `run.finished` | ws/tx | `runs` terminal update, including `request_cancel` | `run_id`, `status` (`completed\|failed\|cancelled`), `turns:u32`, `tool_calls:u32`, `error_class?`, `with_schedules?:bool` (cancel only). For a cancel, the header `actor_id` is the canceller |

### 4.2 Turn attempts and provider turns (spec 12, spec 05)

| event_type | scope/class | tx with | payload |
|---|---|---|---|
| `turn.started` | ws/tx | `turns` insert (`TurnStore::begin_turn`) | `turn_id`, `turn_no:u32`, `attempt:u16`, `provider_id`, `provider_version`, `transport` (`cli\|api`), `auth_mode` (`subscription\|oauth_token\|api_key\|none`), `model?`, `session_mode` (`resume\|replay`, spec 13 `turns.session_mode`; `replay` = a new vendor session built from the full context, spec 05 `SessionDirective::Fresh`; a first turn is always `replay`), `receipts_injected:u32` |
| `turn.finished` | ws/tx | `turns` update (`TurnStore::end_turn`) | `turn_id`, `end` (spec 13 `AttemptOutcome` in snake_case: `completed\|paused_for_approval\|asked_user\|quota_exhausted\|provider_error\|interrupted\|not_started`; `not_started` = the attempt ended before any spawn because its budget reservation was `Rejected`, spec 12 §4.2 step 7), `provider_error_class?`, `gate` (`passed\|failed\|not_reached\|not_applicable`, from spec 05 `TurnReceipt.init_gate`; `failed` = a violation with `phase = init_gate`, also one after a pass; `not_reached` = a provider with an inventory whose attempt ended before the gate passed without such a violation: by a stop, a timeout (the startup limit included), an error, an exit, an init without a connected `daromadar` or with a logged-out profile (spec 05 §5.5 rule 2), or an `Err`; `not_applicable` = codex and `api:*`, which report no inventory, spec 05 §6.5; always `not_applicable` for `not_started`), `usage` (for `not_started`: every count absent, `source = unavailable`), `duration_ms:u64`, `compactions:u32`, `native_denials:u32`, `vendor_session_id_digest?`, `resets_at_ms?`. A `not_started` end carries no `llm_turns` outbox record (§15.1 rule 1) |
| `turn.abandoned` | ws/tx | `turns` update + ledger repair (`TurnStore::abandon_turn`, once per open attempt in recovery) | `turn_id`, `attempt:u16`, `repaired_calls:u32`, `indeterminate_calls:u32` |
| `provider.lockdown_violation` | ws/tx | the `turns` update that ends the attempt, once: `TurnStore::end_turn` (from the attempt's `LockdownReport`, spec 05 §2), or `TurnStore::abandon_turn` when `stop_violation` is set (spec 12 §10.1) | `turn_id`, `provider_id`, `provider_version` (from `abandon_turn`: `provider_profiles.cli_version`), `phase` (`init_gate\|mid_stream\|unknown`; `unknown` only from `abandon_turn`), `prompt_sent:bool` (from `abandon_turn` always `true`: not known, assumed), `violations[]` (codes: `unknown` (only, and alone, from `abandon_turn`), `unexpected_tool:<name>`, `mcp_server_missing`, `mcp_server_error` (these two only beside another code, unless the error names a foreign server; spec 05 §4.6), `extra_skill`, `extra_plugin`, `api_key_source_mismatch`, `native_item:<type>`, `baseline_mismatch`). The provider's move to `uncertified` is a separate `provider.status_changed` |
| `provider.aux_lockdown_violation` | sys/after | — | the same for a provider call without a `turns` row, written by its caller when the call returned (the runtime for `review` and `compaction`, the writer of `provider.self_test` for `canary`): `purpose` (`review\|compaction\|canary`), `call_turn_id?` (the auxiliary `turn_id`, spec 05 §13, absent for `canary`), `run_id?`, `provider_id`, `provider_version`, `phase` (`init_gate\|mid_stream`), `prompt_sent:bool`, `violations[]`. The caller also pushes the owner notification `provider_lockdown_failed` |
| `session.resume_failed` | ws/tx | `turns` update (`TurnStore::end_turn` of the `resume` attempt that ended `provider_error`/`SessionUnavailable`; the `RetryReplay` attempt that follows is a new `turns` row with `session_mode = replay`, spec 12 §9.1; `session_mode` itself is immutable) | `turn_id`, `provider_id`, `reason_code` |
| `provider.failover` | ws/tx | `turns` insert + `runs.current_provider_id` update (`TurnStore::begin_turn` of the first attempt on the new provider) | `run_id`, `turn_no:u32`, `from_provider`, `to_provider`, `reason` (`quota_exhausted\|provider_error\|lockdown_violation\|auth_required\|uncertified\|terms_not_acknowledged`) |
| `context.compacted` | ws/tx | `messages` insert, kind `summary` (`put_summary`) | `run_id`, `message_id`, `covers_from_turn:u32`, `covers_to_turn:u32`, `est_tokens_before:u64`, `est_tokens_after:u64`, `summarizer_provider_id`, `taint_bits` |

### 4.3 Tool calls and questions (brief §6.1; spec 12 ledger; spec 16)

One event per call-ledger transition. The event type names the state the row moves to (brief §4 states), so spec
12's transition table (§5.2, the owner of the ledger; spec 13 §7.1 and its `call_transition_ok` trigger are generated
from it) maps one-to-one. Every move goes through `LedgerStore::transition_call` (spec 13 §12), which appends the
event in the same transaction.

Where the execution re-check (spec 07's pre-execution check, spec 12 §7.5) is recorded: `approval_settle:{id}`
(`settle_approval`) runs no policy evaluation (spec 12 §7.4 step 2), so `tool_call.approved` and `tool_call.rejected`
carry none. The re-check runs inside `exec:{id}` after `approved`, or inline in the dispatcher when the owner decides
inside the inline wait, and its `evaluation` goes on the event of its outcome:

| re-check result | from `requested` (inline decision) | from `approved` (`exec:{id}`) |
|---|---|---|
| `Proceed` | `tool_call.allowed` (then `tool_call.executing` for IdempotentWrite/Effect) | `tool_call.executing` |
| `Blocked` | `tool_call.denied { reason: policy_recheck, recheck: blocked }` | `tool_call.failed { error_class: reeval_blocked }` |
| `BindingChanged` / digest mismatch | `tool_call.denied { reason: policy_recheck, recheck: binding_changed \| digest_mismatch }` | `tool_call.failed { error_class: binding_changed }` |
| `NeedsNewApproval` | `tool_call.pending_approval { from: requested, reason: needs_new_approval }` | `tool_call.pending_approval { from: approved, reason: needs_new_approval }` with the new `approval_id` |

`Proceed` whose once-grant consumption then fails in the `executing` transaction (a grant used or revoked meanwhile,
spec 12 §7.5 step 4) is `tool_call.failed { error_class: reeval_blocked, blocked_by: grant_unavailable }`, from
`allowed` (inline) or from `approved` (`exec:{id}`). An `Effect` marker refused by the audit integrity hold (§6.4
rule 3) is `tool_call.failed { error_class: reeval_blocked, blocked_by: audit_integrity }` from the same two states.

`blocked_by` values, one per blocking step (spec 12 §7.5 maps each step to its value):

| `blocked_by` | step |
|---|---|
| `control_mac` | §7.5 step 0: the approval row's control MAC is `Invalid` or `Missing` (post-turn path; the inline path records `tool_call.denied { reason: policy_recheck }`) |
| `audit_integrity` | §7.5 step 0 audit hold for an `Effect` call, or an `Effect` `executing` marker refused under the hold (§6.4 rule 3) |
| `policy` | §7.5 steps 3–4: the step-3 re-check returned `Blocked` (the event carries that `evaluation`) |
| `grant_unavailable` | §7.5 step 4: the once-grant consumption in the `executing` transaction failed |

| event_type | scope/class | tx with | payload |
|---|---|---|---|
| `tool_call.requested` | ws/tx | `tool_calls` insert (`insert_call`) | `call_id`, `turn_id`, `tool`, `tool_class` (`read\|idempotent_write\|effect`), `call_digest`, `vendor_call_id?`, `resource_binding` (string, e.g. origin or path), `args` (§3.3), `args_truncated:bool` |
| `tool_call.denied` | ws/tx | `tool_calls` → `denied` | `call_id`, `reason` (spec 12 `DenySource` in snake_case: `policy\|approval\|policy_recheck\|turn_paused\|skill_scope\|audit_integrity\|attempt_abandoned\|run_cancelled`; `audit_integrity` = the §6.4 hold, checked by the dispatcher before policy evaluation, so it carries no `evaluation`), `evaluation?` (when `reason = policy`, and for `policy_recheck` when a policy evaluation ran), `recheck?` (`blocked\|binding_changed\|digest_mismatch`; only when `reason = policy_recheck`), `approval_id?`, `feedback?` (§3.3, when `reason = approval`) |
| `tool_call.allowed` | ws/tx | `tool_calls` → `allowed` | `call_id`, `evaluation` (the step-5 evaluation, or the inline re-check when decided within the inline wait), `approval_id?` (decided within the inline wait) |
| `tool_call.pending_approval` | ws/tx | `tool_calls` → `pending_approval` | `call_id`, `approval_id` (for `from = approved`: the NEW approval), `from` (`requested\|approved`), `reason` (`inline_wait_elapsed\|client_cancelled\|sibling_paused\|needs_new_approval\|attempt_ended`; `attempt_ended` = the attempt's gate closed during the inline wait, spec 12 §7.2; only with `from = requested`), `evaluation?` (only `needs_new_approval`: the re-check that raised the new obligations), `previous_approval_id?` (only `from = approved`) |
| `tool_call.approved` | ws/tx | `tool_calls` → `approved` (`settle_approval`) | `call_id`, `approval_id`. No `evaluation`: settling runs no policy evaluation |
| `tool_call.rejected` | ws/tx | `tool_calls` → `rejected` (`settle_approval`) | `call_id`, `approval_id`, `reason` (`owner`; spec 12 `RejectSource` has no other value) |
| `tool_call.expired` | ws/tx | `tool_calls` → `expired` | `call_id`, `approval_id` |
| `tool_call.cancelled` | ws/tx | `tool_calls` → `cancelled` | `call_id`, `approval_id?` |
| `tool_call.executing` | ws/tx | `tool_calls` → `executing` (committed BEFORE the effect; `CallTransition::Executing` with `consume_once`) | `call_id`, `tool_class` (`read\|idempotent_write\|effect`, from the ledger row; the appender reads it for §6.4 rule 3), `approval_id?`, `consumed_grant_ids[]`, `evaluation?` (the `Proceed` re-check when executing an approved intent in `exec:{id}`; absent on the dispatcher path, whose evaluation is on `tool_call.allowed`) |
| `tool_call.done` | ws/tx | `tool_calls` → `done` (`transition_call`, `Done`) | `call_id`, `is_error:bool`, `result_digest`, `result_chars:u32`, `artifact_id?`, `exec_ms:u64`, `taint_after`, `vault_handles[]` |
| `tool_call.failed` | ws/tx | `tool_calls` → `failed` | `call_id`, `error_class` (spec 12 `CallFailKind` in snake_case: `handler\|timeout\|client_cancelled\|interrupted\|interrupted_idempotent\|vault_sealed\|binding_changed\|reeval_blocked`), `tool_error?` (only `error_class = handler`: spec 16 `ToolErrorKind` in snake_case, e.g. `upstream`, `permit_mismatch`, `internal`), `blocked_by?` (only `reeval_blocked`, and then required: `policy\|control_mac\|audit_integrity\|grant_unavailable`, the blocking step per the table above; `grant_unavailable` = the once-grant consumption in the `executing` transaction failed, spec 12 §7.5 step 4), `evaluation?` (only `reeval_blocked` with `blocked_by = policy`: the re-check), `result_digest?`, `exec_ms?`, `taint_after`, `vault_handles[]` |
| `tool_call.indeterminate` | ws/tx | `tool_calls` → `indeterminate` | `call_id`, `detected_in_attempt:u16` |
| `tool_call.annotated` | ws/tx | `tool_calls` update (`annotate_call`) | `call_id`, `annotation` (spec 12 `OwnerAnnotation` kind, snake_case), `note_digest?` |
| `question.asked` | ws/tx | `notifications` insert (kind `question`) + `messages` insert, kind `question`, with the call's `tool_call.done` (`NotificationStore::record_question`) | `notification_id` (= the question id; promise `answer:<notification_id>`, spec 12 §8.1), `call_id` (the `ask_user` call = `notifications.source_call_id`), `turn_id`, `text_digest`, `options:u32`, `deadline_ms?` |
| `question.answered` | ws/tx | `messages` insert, kind `answer` + `notifications` → answered (`NotificationStore::answer_question`) | `notification_id`, `call_id`, `message_id`, `via` (`console\|cli\|api`), `answer_digest` |
| `question.expired` | ws/tx | `notifications` → expired (`NotificationStore::settle_question` with `QuestionSettlement::Expired`, from spec 12 §8.1 `answer_settle:{q}` on `TimedOut`) | `notification_id`, `call_id`, `deadline_ms` |
| `question.cancelled` | ws/tx | `notifications` → cancelled (spec 13 `request_cancel`, which closes every `open` question of the run in its own transaction, spec 12 §16 step 1; the terminal transaction of a run that ends failed with an open question, spec 12 §4.4; `QuestionSettlement::Cancelled`) | `notification_id`, `call_id`, `reason_code` (`run_cancelled\|run_finished`) |

### 4.4 Approvals, grants, budgets, policy (spec 07, spec 12)

| event_type | scope/class | tx with | payload |
|---|---|---|---|
| `approval.requested` | ws/tx | `approvals` insert | `approval_id`, `kind` (`tool\|budget\|egress`, the values of spec 13's `approvals.kind` CHECK), `call_id?`, `call_digest?`, `tool?`, `egress_origin?` (kind `egress` only), `previous_approval_id?` (a re-approval from `approved`, spec 12 §5.2), `obligations[]`, `expires_at_ms?`, `inline_wait_ms:u64` |
| `approval.decided` | ws/tx | `approvals` decided | `approval_id`, `decision` (`allow_once\|allow_for_run\|always_allow_scoped\|deny`), `via` (`console\|cli\|api`), `inline:bool`, `wait_ms:u64`, `grant_id?`, `feedback?` (§3.3), `tribunal?{verdict,quorum}` |
| `approval.expired` | ws/tx | `approvals` → `expired` (`settle_approval`; for kind `egress` also the stale-card settle inside `create_approval` and `expire_stale_egress_cards`, called by spec 12 §10.3's reconciler; spec 13 §13) | `approval_id`, `expires_at_ms` |
| `approval.cancelled` | ws/tx | `approvals` → `cancelled` (including the run's pending egress cards, and the pending approvals of a run that ends failed, closed in the run's terminal transaction, spec 12 §3.2) | `approval_id`, `reason_code` (`run_cancelled\|attempt_abandoned\|superseded\|run_finished`; `run_finished` = a pending egress card of a run that completed or failed, or a pending approval of a run that ended failed, such as after a refusal) |
| `grant.created` | ws/tx | `grants` insert | `grant_id`, `grant_digest` (spec 07 §11.6, 64 hex), `scope` (`once\|run\|permanent`, spec 07 `GrantScope`), `run_id?` (`once`/`run`), `once_call_id?` (scope `once` only, and then required: the call the grant was approved for), `obligation_kind` (`rule_ask\|taint_step_up\|soft_budget`), `rule_id?`, `action` (Cedar action name), `constraint` (common object above), `soft_threshold?:u64`, `taint_snapshot?` (TaintSet bits), `max_uses?:u32`, `expires_at_ms?`, `created_from_approval?`, `created_by` (actor id) |
| `grant.revoked` | ws/tx | `grants` revoked | `grant_id`, `reason_code` |
| `grant.consumed` | ws/tx | `grants` consumed (`consume_once`, same tx as `tool_call.executing`) | `grant_id`, `call_id` |
| `budget.reserved` | ws/tx | `budget_reservations` insert | `reservation_id`, `turn_id?`, `turn_no?:u32`, `attempt?:u16`, `aux_key?:string`, `provider_id`, `tokens:u64`. The three turn fields are all present for a turn attempt's reservation and all absent for an auxiliary reservation (compaction, tribunal review; spec 12 D-10, spec 13 `budget_reservations.turn_id` NULL). `aux_key` is present iff the three turn fields are absent: the auxiliary reservation's key, `compact:<n>`, `tribunal:approval:<id>` or `tribunal:plan:<message_id>` (spec 07 §12.3) |
| `budget.reconciled` | ws/tx | `budget_reservations` → terminal | `reservation_id`, `state` (`reconciled\|released\|charged_unknown`), `charged_tokens:u64`, `cache_read_input_tokens?`, `usage_source`, `soft_crossed?:u64`, `hard_reached:bool` |
| `budget.breaker_open` | ws/tx | `runs` budget counters | `kind` (`run_tokens\|turns\|consecutive_tool_errors\|unknown_usage`), `observed:u64`, `limit:u64` |
| `budget.breaker_reset` | ws/tx | `runs` budget counters (`reset_error_breaker`) | `kind` |
| `control.mac_invalid` | ws/after | — (emitted by the read that detects it: `GrantStore`, `PolicyVersionStore` and `ControlStore` reads; spec 07 §9.5, spec 13 §6.10, spec 14 INV-21) | `table` (`grants\|policy_versions\|approvals\|schedules\|skills`, spec 07 `ControlTable`), `row_id` (uuid), `status` (`invalid\|missing`, spec 07 `MacStatus`). Recorded once per row per daemon process; never while the MAC key is unavailable (sealed vault: `KeyUnavailable` is not a finding) |
| `control.mac_rekeyed` | sys/tx | the `remac_rows` transaction of one table (spec 13 `ControlStore::remac_rows`, §6.10 host-root rotation step 3; spec 07 §9.5 step 3; spec 12 §17.6; spec 14 INV-21, SEC-POL-06) | `table` (`grants\|policy_versions\|approvals\|schedules\|skills`, spec 07 `ControlTable`), `rows:u32` (MACs rewritten in that transaction; 0 when no row of the table verified `Valid` under the previous key). One event per table per rotation, written by `daromadar-daemon`. Scope `sys`: one `remac_rows` transaction covers the rows of every workspace, and `policy_versions` is installation-wide; each chain's copy carries that workspace's daemon actor in the header |
| `policy.activated` | ws/tx | `policy_versions` insert/activate | `policy_version_id`, `version_no:u32`, `preset` (`balanced\|strict\|custom`), `policy_hash` (new Cedar hash), `previous_policy_hash?`, `toml_digest`, `previous_version_id?`, `source` (`startup\|cli\|console\|api\|sighup`), `validation_warnings:u32` |

### 4.5 Vault (spec 04, spec 06). Handles only, never values

| event_type | scope/class | payload |
|---|---|---|
| `vault.created` | sys/after | `vault_id`, `slot_kind` (the first slot; `CommitOp::Init`) |
| `vault.unsealed` | sys/after | `vault_id`, `slot_kind` (`passphrase\|keychain\|age`), `slot_id` |
| `vault.unseal_failed` | sys/after | `vault_id`, `slot_kind`, `reason_code` (`bad_passphrase\|slot_corrupt\|kdf_params_rejected\|keychain_unavailable`), mapped from spec 04's `UnsealFailReason` as spec 04 §19 item 11 states: `BadCredential` → `bad_passphrase`, `SlotCorrupt` and `AgeDecrypt` → `slot_corrupt`, `KdfParamsOutOfBounds` → `kdf_params_rejected`, `KeychainUnavailable` → `keychain_unavailable` |
| `vault.sealed` | sys/after | `vault_id`, `reason` (`manual\|shutdown\|idle_timeout`) |
| `vault.secret_used` | ws/**before** (committed by daromadar's `UseGate::before_use` (spec 04 §11.2 step 9), which tijori awaits after verification and before any delivery exists. `version` is the `UseRecord.version` that tijori supplies, never a separate lookup. On failure tijori releases nothing and `vault.use_denied { reason: audit_unavailable }` follows. The same rule covers `leak_scan`: `Vault::leak_matcher` awaits the gate before it builds the matcher, so a failed append builds no matcher and the scan is refused; spec 04 §19 item 10) | `handle`, `version:u64` (widened from tijori's `u32`), `sink` (`http_header\|basic_auth\|browser_fill\|totp\|env_var\|oauth2_refresh\|leak_scan`: spec 04's `Sink::NAME` strings, plus `leak_scan` for `Vault::leak_matcher`, §9.2), `origin` (`""` for `leak_scan`), `call_id?` |
| `vault.use_denied` | ws/after | `handle`, `reason` (`pin_mismatch\|sealed\|quarantined\|unknown_handle\|tombstoned\|kind_mismatch\|target_rejected\|field_rejected\|integrity\|head_mac_invalid\|policy\|audit_unavailable`), `requested_origin?`, `call_id?`. Spec 04 `UseDenyReason` maps to the snake_case name, except `PinViolation` → `pin_mismatch` and `NotFound` → `unknown_handle`; `audit_unavailable` is spec 04's `UseDenyReason::AuditUnavailable` (the `UseGate` append failed); `policy` is a daromadar-side denial |
| `vault.secret_written` | ws/after | `handle`, `version`, `kind`, `pins[]` |
| `vault.secret_rotated` | ws/after | `handle`, `old_version`, `new_version` |
| `vault.secret_deleted` | ws/after | `handle`, `tombstoned_version` |
| `vault.rollback_detected` | sys/before (blocks unseal) | `vault_id`, `checkpoint_counter:u64`, `db_counter:u64` |
| `vault.rollback_accepted` | sys/after | `vault_id`, `counter:u64` (the re-baselined counter), `slot_kind` (passphrase or age; spec 04 refuses keychain) |
| `vault.integrity_alarm` | sys/after | `vault_id`, `handle?`, `what` (spec 04 `IntegrityAlarm.what`, a code) |
| `vault.checkpoint_write_failed` | sys/after | `vault_id`, `counter:u64` |
| `vault.key_slots_changed` | sys/after | `vault_id`, `op` (`add\|remove\|change_passphrase`; `CommitOp::SlotAdd`, `SlotRemove`, `ChangePassphrase`), `slot_id`, `slot_kind` |
| `vault.rekeyed` | sys/after | `vault_id`, `full:bool`, `rotate_host_root:bool` (`CommitOp::Rekey`; with `rotate_host_root` the checkpoint key changes, §7.2) |
| `vault.imported` | sys/after | `vault_id`, `entries:u32` (`CommitOp::Import`) |
| `vault.secret_possibly_exposed` | ws/after | `handle`, `origin_before`, `origin_after`, `call_id` (spec 06 §14 `OriginChangedDuringFill`; the owner is notified to rotate) |

`CheckpointWritten` and `ScrubberRebuilt` have no audit event (spec 04 §19). `vault.created` and the other `sys`
vault events are appended through the bounded `after` queue (§3.2), because `VaultObserver::on_event` is synchronous
and not a durability point (spec 04 §19 item 10).

### 4.6 Providers (spec 05). Scope `sys`: profiles are per installation

| event_type | scope/class | tx with | payload |
|---|---|---|---|
| `provider.login_changed` | sys/tx | `provider_profiles` update | `provider_id`, `state` (`logged_in\|logged_out\|login_failed\|keyring_locked\|api_key_set\|api_key_removed`), `auth_mode` (`subscription\|oauth_token\|api_key\|none`) |
| `provider.terms_acknowledged` | sys/tx | `provider_profiles` (`terms_ack_at_ms`, `terms_digest`) | `provider_id`, `terms_digest`, `quote_set_version` |
| `provider.status_changed` | sys/tx | `provider_status` row `(provider_id, quota_window)` | `provider_id`, `window` (`five_hour\|seven_day\|seven_day_model:<m>\|overage\|api\|unknown\|provider`; `provider` is the row for provider-wide states such as `auth_required`, `uncertified`, `disabled` and `backoff`, spec 05 §10.1, spec 13 `provider_status`), `from`, `to` (spec 05 `ProviderState`: `available\|warning\|exhausted\|backoff\|auth_required\|uncertified\|disabled`), `last_error_class?`, `utilization_permille?:u16`, `resets_at_ms?`, `backoff_until_ms?` |
| `provider.version_changed` | sys/after | — | `provider_id`, `old_version?`, `new_version`, `binary_sha256` |
| `provider.self_test` | sys/after | — | `provider_id`, `kind` (`static\|canary`), `passed:bool`, `version`, `binary_sha256`, `failures[]` (codes) |
| `provider.version_certified` | sys/tx | `provider_profiles` (`certified_version`, `certified_binary_sha256`, `certified_at_ms`, `init_baseline`) and the `provider_status` change out of `uncertified`, in one `ProviderStateStore::certify` (spec 05 §3.3) | `provider_id`, `version`, `binary_sha256`, `baseline_digest` (spec 05 §4.4, domain `daromadar.provider.baseline.v1`), `differences[]` (`{field, change, name}`, what the new baseline accepted; spec 05 §4.10), `owner_accepted:bool` (`--accept-changes` took effect), `actor_id?` (the owner who started the self-test; absent for an automatic one), `via` (`console\|cli\|api\|daemon`). Notification `provider_certified` |

### 4.7 Egress (spec 06)

| event_type | scope/class | payload |
|---|---|---|
| `egress.denied` | ws/after (unauthenticated client: every chain is wrong, so it is logged only) | `run_id?`, `call_id?`, `sandbox_id?`, `purpose`, `host`, `port:u16`, `method?`, `verdict` (`deny\|ask_denied\|auth_failed`), `reason` (`blocked_domain\|private_address\|policy_deny\|ask_required\|dns_failure\|dns_rebind\|unauthenticated`), `rule_ids[]`, `resolved_ip?` |
| `egress.host_contacted` | ws/after | `run_id`, `host`, `port:u16`, `purpose`, `before_taint:bool` (first allowed contact of this host by this run) |
| `egress.events_dropped` | sys/after | `dropped:u64`, `window_ms:u64` (at most one per minute) |

### 4.8 Memory (spec 15)

Payloads carry ids, trust and `content_sha256`, never item content (§3.3 rule 4). The content lives in its canonical
row, where purge (§9) can remove it. "tx with" for facts is the silsila write that spec 15 §13.1 defines.

| event_type | scope/class | tx with | payload |
|---|---|---|---|
| `memory.remembered` | ws/tx | `memory_notes` / silsila write | `mem`, `trust`, `source_run_id?`, `call_id?`, `content_sha256` |
| `memory.quarantined` | ws/tx | same | `mem`, `source_run_id`, `call_id?`, `taint_bits`, `content_sha256` |
| `memory.unchanged` | ws/after | — | `mem`, `call_id?`, `reason` (`same_fact\|same_note`) |
| `memory.forgotten` | ws/tx | same | `mem`, `mode` (`retract`), `reason_digest`, `call_id?` |
| `memory.ended` | ws/tx | same | `mem`, `ended_at_ms`, `call_id?` |
| `memory.forget_proposed` | ws/tx | same | `mem`, `call_id?`, `reason_digest` |
| `memory.restored` | ws/tx | same | `mem`, `from_mem_id` |
| `memory.review.approved` | ws/tx | same | `mem`, `new_mem_id` |
| `memory.review.rejected` | ws/tx | same | `mem` |
| `memory.review.edited` | ws/tx | same | `mem`, `new_mem_id`, `content_sha256` |
| `memory.review.confirmed` | ws/tx | same | `mem` |
| `memory.expired` | ws/tx | same | `mem`, `created_at_ms` |
| `memory.purged` | ws/tx | same | `mem`, `scan_id?`, `revisions:u32` |
| `memory.predicate.registered` | ws/tx | silsila predicate registry | `predicate`, `cardinality`, `registered_by` (`run\|owner`) |
| `memory.generation.created` | ws/tx | index generation row | `generation_no:u32`, `model_id`, `dims:u32` |
| `memory.generation.activated` | ws/tx | same | `generation_no:u32`, `previous_generation_no?:u32` |
| `memory.generation.failed` | ws/tx | same | `generation_no:u32`, `reason_code` |

### 4.9 Schedules, skills, sandbox volumes, redaction (spec 12, spec 06)

| event_type | scope/class | tx with | payload |
|---|---|---|---|
| `sandbox.volume_marked_trusted` | ws/tx | `daromadar.sandbox_volumes` update, taint → 0 (spec 13 `VolumeTrustStore::mark_volume_trusted`; `daromadar sandbox volume mark-trusted <name>`, owner re-auth; spec 06 §12.2, spec 09 §9.3.6) | `volume_name`, `cleared_taint_bits` (the TaintSet bits the update cleared), `last_tainted_by_run_id?`, `via` (`console\|cli\|api`, spec 06 `ClearVia`). Header `actor_id` = the owner who cleared it |
| `schedule.created` | ws/tx | `schedules` insert | `schedule_id`, `kind` (`cron\|once\|followup`), `cron?`, `tz?`, `at_ms?`, `skill?{name,version}`, `created_by_call?`, `instruction_digest` |
| `schedule.changed` | ws/tx | `schedules` update | `schedule_id`, `change` (`cancelled\|paused\|resumed`) |
| `skill.registered` | ws/tx | `skills` insert | `name`, `version`, `digest`, `enabled:bool` |
| `skill.enabled_changed` | ws/tx | `skills` update (`SkillStore::set_skill_enabled`, spec 13; disabling via `daromadar skills remove`, re-enabling, spec 09) | `name`, `version`, `digest`, `enabled:bool` (the new value), `via` (`console\|cli\|api`). Header `actor_id` = the owner |
| `data.redacted` | ws/tx | the redacted row | `table` (`messages\|tool_calls\|notifications\|artifacts`), `row_id`, `column?`, `reason` (`leaked_secret\|personal_data\|operator`), `scan_id?`. Emitted by spec 13's `TranscriptStore::redact_message`, `LedgerStore::redact_call` and `HousekeepingStore::redact_matches` (which covers messages, tool_calls and notifications), and by the artifact rewrite (§9.2). Never for `memory_notes`: notes are purged whole and write `memory.purged` (spec 15 §9.3) |

### 4.10 Console and API authentication (spec 09)

All `sys/tx`, in the transaction that changes the named row. There are two exceptions, each stated in its row: API
reauth success (`before`) and `auth.mac_invalid` (`after`). Payloads hold ids and codes only.

| event_type | tx with | payload |
|---|---|---|
| `console.login_succeeded` | `console_sessions` insert | `credential_id`, `session_id` |
| `console.login_failed` | `console_credentials` (`failed_attempts`) | `credential_id`, `reason_code` (`bad_password\|locked`), `locked_until_ms?` |
| `console.logout` | `console_sessions` revoke | `session_id` |
| `console.reauth_succeeded` | `console_sessions` (`reauth_at_ms`) for a console session; for API reauth (`POST /api/v1/auth/reauth`, whose reauth token lives in daemon memory only, spec 09 §3.6) no row changes, so the event is a standalone append committed before the reauth token is returned (class `before`) | `session_id?`, `token_id?` (exactly one is set: `session_id` for the console form, `token_id` = the calling API token for API reauth) |
| `console.reauth_failed` | `console_credentials` (`failed_attempts`) | `session_id?`, `token_id?` (exactly one, as above), `reason_code` |
| `console.session_revoked` | `console_sessions` revoke | `session_id`, `reason_code` (`password_changed\|reset\|owner\|expired`) |
| `console.password_changed` | `console_credentials` update | `credential_id`, `via` (`console\|api\|init_reset`) |
| `api.token_issued` | `api_tokens` insert | `token_id`, `kind`, `expires_at_ms?` |
| `api.token_revoked` | `api_tokens` revoke | `token_id`, `reason_code` |
| `auth.mac_invalid` | — (class **`after`**, scope `sys`: emitted by the authentication read that finds an authentication row whose integrity binding does not verify; specs 09 and 13 own the check and what the request gets. Counterpart of `control.mac_invalid` (§4.4) for the authentication tables, which a database writer (spec 14 ADV-04a) could otherwise edit to mint a token, session or credential) | `table` (`api_tokens\|console_sessions\|console_credentials`), `row_id` (uuid), `status` (`invalid\|missing`). Recorded once per row per daemon process, and raises an `audit_alert` notification (spec 13 notification kind) |

### 4.11 Daemon and audit's own events

| event_type | scope/class | tx with | payload |
|---|---|---|---|
| `daemon.started` | sys/after | — | `daromadar_version`, `config_digest`, `policy_version_id?` |
| `daemon.stopped` | sys/after | — | `reason` (`sigterm\|sigint\|fatal`) |
| `audit.chain_created` | ws/tx (seq 1) | `audit_chains` insert | `chain_id`, `workspace_id`, `format_version:u16` (= 1) |
| `audit.checkpoint_written` | ws/tx | `audit_checkpoints` insert | `checkpoint_no:u64`, `seq`, `entry_hash`, `digest`, `signed:bool`, `key_id?` |
| `audit.checkpoint_signed` | ws/tx | `audit_checkpoints` signature columns set | `checkpoint_no`, `key_id`, `deferred_ms:u64`, `basis` (`process_memory\|clickhouse\|mirror`, §7.5; until `m4-telemetry` always `process_memory`, §10 "By milestone") |
| `audit.checkpoint_sign_skipped` | ws/tx | — | `checkpoint_no`, `code` (`UNSIGNED_UNVERIFIABLE`) |
| `audit.signing_key_pinned` | sys/after | — | `key_id`, `public_key`, `endorsed_by?`, `repinned:bool`, `dropped_entries:u32` |
| `audit.payload_purged` | ws/tx | `audit_payloads` redaction | `target_seq`, `target_payload_hash` (the original `audit_events.payload_hash`), `prior_purge_seq?` (seq of the previous `audit.payload_purged` of the same `target_seq`; absent on the first purge), `redacted_payload_hash` (`payload_hash(event_type, payload_version, redacted)` of the target entry, §9.1), `reason` (`leaked_secret\|personal_data\|operator`), `scan_id?` |
| `audit.leak_purge_completed` | ws/after | — | `scan_id`, `handle?`, `counts{audit_payloads,messages,tool_calls,notifications,memory_notes,memory_facts,artifacts,outbox,clickhouse_traces,stale:u32}` (`stale` = locations not written because the content changed after the scan, §9.2 step 4), `physical_removal` (`not_needed\|compacted_redb\|rewritten_pg\|pending_owner`, §9.2 step 4). A later `audit purge --physical` appends a second one for the same `scan_id` with `physical_removal = rewritten_pg` and all counts 0 |
| `audit.head_mismatch` | ws/tx (appended with the next event; appended alone in its own transaction when that transaction does not commit or is a refused `Effect` marker, §6.4 rules 2–3; the acknowledgement is its own transaction) | — | `expected_seq`, `expected_hash`, `found_seq`, `found_hash`. Detection: `expected_* ≠ found_*`, header actor = daemon actor. Acknowledgement (§6.4): `expected_* = found_*` = the acknowledged `found_*`, header actor = the owner |
| `audit.restore_accepted` | ws/tx | `audit_chains.last_checkpoint_no` update (§8.6 step 4) | `kept_checkpoint_no:u64` (N), `superseded_from_no:u64` (N+1), `superseded_to_no:u64` (M), `superseded_max_seq:u64`, `restored_head_seq:u64`, `restored_head_hash`, `superseded_last_digest` (digest of checkpoint M as the external copies hold it), `sources[]` (`file\|mirror\|clickhouse`: where superseded rows were found). Header actor = the owner |
| `audit.verification_failed` | ws/after | — | `first_bad_seq?`, `code` (§8.3 finding code, or `KEY_FILE_MISMATCH`, §7.2) |

### 4.12 Event names used elsewhere

Every event string the other specs name maps to exactly one row above. Specs 05, 06, 07, 09, 11, 12, 13, 14, 15 and
16 use only the left-hand strings of §4.1–§4.11. Where they wrote a different name, the right-hand column says what to
use. Their audit-event tests assert the canonical strings (§Tests, catalog cases).

| name used in | as written there | canonical event (this spec) |
|---|---|---|
| spec 05 §16 | `provider.turn_started` | `turn.started` (carries `provider_id`, `provider_version`, `auth_mode`) |
| spec 05 §16 | `provider.turn_ended` | `turn.finished` |
| spec 05 §4.6, §16 | `provider.lockdown_violation` | same (row in §4.2) |
| spec 05 §10.3, §16 | `provider.status_changed` | same; `to` uses spec 05's `ProviderState` values |
| spec 05 §12, §16 | `provider.failover` | same (row in §4.2) |
| spec 05 §16 | `provider.version_changed`, `provider.version_certified`, `provider.self_test`, `provider.login_changed`, `provider.terms_acknowledged` | same (rows in §4.6) |
| spec 08 draft | `provider.auth_changed`, `provider.binary_changed` | `provider.login_changed`, `provider.version_changed` |
| spec 11 RT-LOCK-1 | `provider.init_rejected` | `provider.lockdown_violation` with `phase = init_gate` |
| spec 14 R-02, SEC-LOCK-04 | `provider.native_tool_attempt` | `provider.lockdown_violation` with `phase = mid_stream`, violation `native_item:<type>` |
| spec 08 draft | `turn.init_gate_failed` | `provider.lockdown_violation` |
| spec 06 §6.8 | `egress_events_dropped`; payload field `count` | `egress.events_dropped`; the field is `dropped` |
| spec 06 (open question), resolution B9 | volume "mark trusted" audit event | `sandbox.volume_marked_trusted` (row in §4.9) |
| spec 06 §12.2, spec 09 §9.3.6, spec 13 `mark_volume_trusted` | `sandbox.volume_marked_trusted` | same (row in §4.9; the cleared bits are `cleared_taint_bits`) |
| spec 07 §9.5, §15; spec 13 §6.10; spec 14 INV-21 | `control.mac_invalid` | same (row in §4.4) |
| specs 09, 13, 14 (authentication rows, ADV-04a) | `auth.mac_invalid` | same (row in §4.10; scope `sys`, class `after`) |
| spec 07 §9.5 step 3, §15; spec 04 §19; spec 12 §17.6; spec 13 §6.10, §13 `remac_rows`; spec 14 INV-14, INV-21, SEC-POL-06 | `control.mac_rekeyed { table, rows }` | same (row in §4.4; scope `sys`) |
| spec 04 §19 item 11 | `VaultEvent` → event table; "requested of spec 08" `vault.created`, `vault.rollback_accepted`, `vault.integrity_alarm`, `vault.checkpoint_write_failed`, `vault.key_slots_changed`, `vault.rekeyed`, `vault.imported` | same (rows in §4.5) |
| spec 12 §6.2 step 4c, spec 14, spec 16 | `denied(AuditIntegrity)`, `deny_source = audit_integrity` | `tool_call.denied { reason: audit_integrity }` (§4.3, §6.4) |
| spec 08 draft, earlier spec 07 draft (`DenyReason::AuditIntegrity`, `EvalInput.audit_hold`; deleted, spec 07 §13.6) | `tool_call.denied { reason: policy, evaluation.deny_reason: audit_integrity }` | `tool_call.denied { reason: audit_integrity }`; the hold is a dispatcher check, not a policy evaluation, and no `DenyReason` names it |
| spec 12 §5.2, §7.5 | `failed(ReevalBlocked)` for a failed once-grant consumption | `tool_call.failed { error_class: reeval_blocked, blocked_by: grant_unavailable }` (§4.3) |
| spec 13 `set_skill_enabled` (`emit`), spec 12 §14, spec 09 `skills remove` | skill disable / re-enable | `skill.enabled_changed` (row in §4.9) |
| spec 13 §13 (egress cards), spec 12 §3.2 `finish:{n}` | stale egress card expired; pending egress card of a finished run, and the pending approvals of a run that ended failed | `approval.expired`; `approval.cancelled { reason_code: run_finished }` (§4.4) |
| spec 06 §6.8 | "first allowed contact of a host by a run" | `egress.host_contacted` |
| spec 06 §6.8 | deny / ask_denied | `egress.denied` with `verdict` |
| spec 06 §14 (secret fill, step 8) | `secret_possibly_exposed` | `vault.secret_possibly_exposed` |
| spec 07 §15 | `policy.evaluated` | no separate event: `evaluation` object inside `tool_call.denied/allowed/pending_approval/executing/failed` (§4.3 re-check table); egress decisions in `egress.denied` |
| spec 07 §9.2, §15 | `policy.activated` | same (row in §4.4) |
| spec 08 draft | `policy.version_activated` | `policy.activated` |
| spec 07 §15 | `approval.requested`, `approval.decided`, `approval.expired`, `grant.created`, `grant.revoked`, `grant.consumed`, `budget.reserved`, `budget.reconciled`, `budget.breaker_open` | same (rows in §4.4) |
| spec 08 draft | `approval.closed` | `approval.expired` / `approval.cancelled` |
| spec 08 draft (spec 07 open question) | `grant.created` with `resource{kind, value}` | `grant.created` with the full `constraint` object and `grant_digest` (§4.4) |
| spec 09 §3.3 | `auth.event` with `kind` `login_succeeded\|login_failed\|logout\|reauth_succeeded\|reauth_failed\|session_revoked\|password_changed` | `console.<kind>` (rows in §4.10), scope `sys`, class `tx` (not `after`) |
| spec 09 §3.3 | `auth.event` with `kind` `api_token_created`, `api_token_revoked` | `api.token_issued`, `api.token_revoked` (rows in §4.10) |
| spec 12 §4.2, §10.1 | `turn.attempt_started`, `turn.attempt_finished`, `turn.attempt_abandoned` | `turn.started`, `turn.finished`, `turn.abandoned` |
| spec 12 §5.2 | `tool_call.denied`, `.allowed`, `.pending_approval`, `.approved`, `.rejected`, `.expired`, `.cancelled`, `.done`, `.failed` | same (rows in §4.3) |
| spec 12 §5.2 (earlier draft) | `tool_call.verdict`, `tool_call.finished`, `tool_call.settled` | the §4.3 row named by the target state of each transition (`settled` for `approved → pending_approval` is `tool_call.pending_approval { from: approved }`); spec 12 D-33 emits none of the three |
| spec 12 D-33 | `tool_call.pending_approval.reason = reapproval` | `reason = needs_new_approval` (covers both re-approval edges: inline `NeedsNewApproval` and `approved → pending_approval`) |
| spec 08 draft | `tool_call.verdict`, `tool_call.finished` | the per-state rows of §4.3 |
| spec 16 §7.2 | `tool_call.permit_mismatch` | `tool_call.failed { error_class: handler, tool_error: permit_mismatch }` |
| spec 12 §16 | `run.cancelled` | `run.finished` with `status = cancelled` |
| spec 12 §10.3 | `run.status_repaired` | same (row in §4.1) |
| spec 12 §5.2, §7.5 | `approval.cancelled`, `approval.expired` | same (rows in §4.4) |
| spec 12 §8 | `question.asked`, `question.answered` | same (rows in §4.3) |
| spec 12 §3.2, §8.1 `answer_settle:{q}`, §16 step 1; spec 13 `set_run_status`, `settle_question`, `request_cancel` | question expired / cancelled (`QuestionSettlement::Expired`, `Cancelled`) | `question.expired`, `question.cancelled { reason_code: run_cancelled\|run_finished }` (rows in §4.3) |
| spec 12 §4.2 step 7, spec 13 `end_turn` (`AttemptOutcome::NotStarted`) | attempt ended before spawn (budget reservation rejected) | `turn.finished { end: not_started }` (§4.2) |
| spec 12 (`TurnOutcome::AskedUser { question_id }`) | payload field `question_id` | the payload field is `notification_id` (the same `NotificationId` value, named after `notifications.notification_id`, spec 09's answer route and resolution A3); `call_id` is the `ask_user` call |
| spec 12 §15 | `schedule.created` | same; cancel/pause/resume are `schedule.changed` |
| spec 12 §14 | `skill.registered` | same (row in §4.9); a later disable / re-enable is `skill.enabled_changed` |
| spec 12 §11.6 | `context.compacted` | same (row in §4.2) |
| spec 12 §13 | `session.resume_failed` | same (row in §4.2) |
| spec 12 §12 | "an audit event whose payload names the row" (redaction; `TranscriptStore::redact_message`, `LedgerStore::redact_call`) | `data.redacted` |
| spec 08 draft | `data.redacted` named `redact_call_payload`; `table = memory_notes` | spec 13's `LedgerStore::redact_call`; `memory_notes` is not a `data.redacted` table (notes are purged whole: `memory.purged`) |
| spec 15 §15 | `memory.remembered` … `memory.generation.failed` (17 names) | same (rows in §4.8) |
| spec 08 draft, spec 15 draft | `memory.quarantine_decided` | `memory.review.approved` / `memory.review.rejected` |
| spec 15 draft | `memory.confirmed`, `memory.predicate_registered`, `memory.generation_changed` | `memory.review.confirmed`, `memory.predicate.registered`, `memory.generation.created` / `memory.generation.activated` |
| spec 08 draft | `schedule.changed{change: created}` | `schedule.created` |
| spec 13 | `call.requested` (CHECK comment example) | `tool_call.requested` |
| specs 12, 13 | type `AuditDraft` | `NewAuditEvent` |

## 5. Canonical encoding and chain rules

### 5.1 Encoding

Every hashed or signed byte string in this spec is a `daromadar_types::canon` encoding (spec 00 §10, normative). No
other layout is used. Each encoding is built with `canon::Encoder::new(<domain>)`: the domain label goes in tag 0,
fields use tags 1, 2, 3 … in increasing order, and an `Option` that is `None` is written with `opt_field` and is
therefore omitted (spec 00 §10.1). Value types are spec 00's: `Uuid` (16 bytes), `U32`, `U64`, `I64`, `Str`, `Bytes`,
`Digest` (32 bytes) and `Json` (`jv`). canon has no 16-bit type, so `u16` values (`payload_version`) are widened and
encoded as `U32`. Distinct domains keep an entry hash from colliding with a payload hash or a checkpoint digest.

| domain | used for | defined in |
|---|---|---|
| `daromadar.audit.payload.v1` | `payload_hash` | §5.2 |
| `daromadar.audit.genesis.v1` | `genesis_hash` | §5.3 |
| `daromadar.audit.entry.v1` | `entry_hash` | §5.3 |
| `daromadar.audit.checkpoint.v1` | checkpoint `digest` | §7.1 |
| `daromadar.audit.checkpoint-sig.v1` | Ed25519 signed message | §7.1 |
| `daromadar.audit.key-endorse.v1` | key endorsement message | §7.2 |
| `daromadar.otel.span.v1` | deterministic run root span id | §12.2 |

### 5.2 Payload validation and `payload_hash`

The payload is encoded as one `Value::Json` field, so spec 00's `jv` rules apply: object keys sorted by UTF-8 bytes,
arrays in order, integers as i64 or u64. Key order of the input does not matter, because JSONB reorders keys and a
payload read back from JSONB must re-hash to the same value. Before encoding, `daromadar_audit::payload::validate`
walks the value and rejects any number for which `as_i64()` and `as_u64()` are both `None` with
`AuditError::PayloadNotCanonical("float")` (§3.3 rule 1). It also applies the U+0000 rule (§3.3 rule 3). `jv`'s
float tag `0x05` therefore never occurs in an audit hash.

```rust
// daromadar-audit/src/chain.rs
pub fn payload_hash(event_type: &str, version: u16, payload: &serde_json::Value) -> Result<[u8; 32], AuditError> {
    payload::validate(payload)?;                                   // floats → PayloadNotCanonical("float")
    let mut e = canon::Encoder::new("daromadar.audit.payload.v1")?;
    e.field(1, Value::Str(event_type))?
     .field(2, Value::U32(u32::from(version)))?
     .field(3, Value::Json(payload))?;
    Ok(canon::sha256(&e.finish()))
}
```

### 5.3 `entry_hash` and genesis

```rust
pub fn genesis_hash(chain_id: Uuid, ws: WorkspaceId, created_at_ms: i64) -> [u8; 32] {
    // Encoder::new("daromadar.audit.genesis.v1")
    //   .field(1, Uuid(chain_id)).field(2, Uuid(ws)).field(3, I64(created_at_ms))  → SHA-256(finish())
}
pub fn entry_hash(h: &EntryHeader) -> [u8; 32] {
    // Encoder::new("daromadar.audit.entry.v1")
    //   .field(1, Uuid(chain_id))
    //   .field(2, U64(seq))
    //   .field(3, I64(recorded_at_ms))
    //   .field(4, Str(event_type))
    //   .opt_field(5, run_id.map(Uuid))          // omitted when None
    //   .opt_field(6, actor_id.map(Uuid))        // omitted when None
    //   .field(7, Digest(payload_hash))
    //   .field(8, Digest(prev_hash))             → SHA-256(finish())
}
```

The tag tables above are frozen for these domains. A change of any field creates a `.v2` domain, and the verifier
keeps the `.v1` code (spec 00 §10.4).

`prev_hash(1) = genesis_hash`; `prev_hash(n) = entry_hash(n-1)`. `audit_chains.genesis_hash` is stored and
recomputed by the verifier.

```rust
// daromadar-audit/src/chain.rs — the single implementation used by MemAuditLog and daromadar-store-pg
pub struct ChainHead { pub chain_id: Uuid, pub workspace_id: WorkspaceId, pub seq: u64,
                       pub hash: [u8; 32], pub recorded_at_ms: i64 }
pub struct SealedEntry { pub seq: u64, pub recorded_at_ms: i64, pub event_type: &'static str,
                         pub run_id: Option<RunId>, pub actor_id: Option<ActorId>,
                         pub payload_version: u16, pub payload: serde_json::Value,
                         pub payload_hash: [u8; 32], pub prev_hash: [u8; 32], pub entry_hash: [u8; 32] }

// genesis_hash, payload_hash and entry_hash as in §5.2–§5.3
/// Pure: computes seq = head.seq + 1, recorded_at = max(now_ms, head.recorded_at_ms), hashes.
pub fn seal(head: &ChainHead, ev: &NewAuditEvent, now_ms: i64) -> Result<SealedEntry, AuditError>;
pub fn advance(head: &ChainHead, e: &SealedEntry) -> ChainHead;
```

### 5.4 Table invariants (DDL in spec 13)

Spec 13 implements exactly these columns and rules.

- `audit_chains`: one row per workspace, holding `chain_id`, `workspace_id` (unique), `genesis_hash`, `created_at_ms`,
  `head_seq`, `head_hash`, `head_recorded_at_ms`, `last_checkpoint_no BIGINT NOT NULL DEFAULT 0`,
  `last_checkpoint_seq BIGINT NOT NULL DEFAULT 0`, `last_checkpoint_at_ms BIGINT NULL` (NULL iff
  `last_checkpoint_no = 0`; the time base of the `audit.checkpoint_every` rule, §7.3).
- `audit_events`: PK `(chain_id, seq)`, unique `(chain_id, seq, payload_hash)` (target of the payload FK) and unique
  `(chain_id, seq, entry_hash)` (target of the checkpoint FK), holding the header fields plus `entry_hash`. The
  `event_type` CHECK is the §3.1 regex. Append-only: `daromadar_app` is granted INSERT/SELECT only, and a trigger
  rejects UPDATE/DELETE (spec 13).
- `audit_payloads`: PK `(chain_id, seq)`, FK `(chain_id, seq, payload_hash)` → `audit_events` (so the stored hash
  equals the event's), holding `payload_hash bytea NOT NULL`, `payload_version smallint NOT NULL`, `payload jsonb NOT
  NULL`, `purged_at_ms bigint NULL`, `purge_seq bigint NULL`, `purge_reason text NULL`, `purged_by_actor_id uuid
  NULL`. `daromadar_app` has column UPDATE on `payload`, `purged_at_ms`, `purge_seq`, `purge_reason` and
  `purged_by_actor_id` only. A guard trigger allows a change only when `NEW.purge_seq > coalesce(OLD.purge_seq,
  OLD.seq)`, all five purge columns are set together (none NULL) and the new payload carries `"_purged": true`; it
  rejects any other change. A payload can therefore be purged again by a later scan, each time with a newer
  `audit.payload_purged` record, but never rolled back to an older record or edited outside a purge. The payload is
  never set to NULL: a purge writes the redacted JSON (§9.1).
- `audit_checkpoints`: PK `(chain_id, checkpoint_no)`, holding `seq`, `entry_hash`, `entry_recorded_at_ms`,
  `created_at_ms`, `prev_digest bytea NULL` (NULL only for `checkpoint_no = 1`; every later checkpoint carries a
  digest; for the restore checkpoint after `N = 0` it is the chain's `genesis_hash`, §8.6), `digest bytea NOT NULL`,
  `public_key bytea NULL` (32 bytes), `key_id text NULL` (16 lowercase hex), `signed_at_ms bigint NULL`, `signature
  bytea NULL` (64 bytes), with `CHECK ((public_key, key_id, signed_at_ms, signature) all NULL or all NOT NULL)` and FK
  `(chain_id, seq, entry_hash)` → `audit_events`; plus `exported_at_ms bigint NULL`, set once by store-pg's
  `mark_delivered` when the ClickHouse copy is delivered (informational; the verifier never trusts it).
  `daromadar_app` may INSERT, and may UPDATE only the four signature columns, once, from all-NULL to all-set, and
  `exported_at_ms` once (guard trigger). Every other column is immutable.

### 5.5 Test vectors (`crates/daromadar-audit/testdata/golden/*.json`)

Inputs: `chain_id = 01937a2e-0000-7000-8000-000000000001`, `workspace_id = 01937a2e-0000-7000-8000-000000000002`,
`run_id = …-000000000003`, `actor_id = …-000000000004` (same prefix), `T0 = 1764000000000`. The vectors were computed
with an independent model of spec 00 §10 that reproduces spec 00's V1–V4 vectors. The implementation must match them.

| id | input | SHA-256 |
|---|---|---|
| A1 | `genesis_hash(chain, ws, T0)` | `b8a9961c7937d451f1c4e5e02bf96d940948834a2ba39622eee9b240b5421444` |
| A2 | `payload_hash("audit.chain_created", 1, {"chain_id":chain,"workspace_id":ws,"format_version":1})`; identical for any key order | `7cb87644aaf456a461bc199c8b578ad11523db2aea2e8a052ddd67695d47e8a4` |
| A3 | `entry_hash` seq 1, `recorded_at_ms = T0`, `audit.chain_created`, run/actor `None`, A2, prev = A1 | `543c66d0f5b6e54bca778156de109d443b1fcc99c54b4f44006b3c469de5a68b` |
| A4 | `payload_hash("run.status_changed", 1, {"run_id":run,"from":"running","to":"waiting_approval","reason_code":"approval_pending"})` | `c43cbbfacf588d4c19d9c72eede429a81947f18188539cc925a309b9296697b4` |
| A5 | `entry_hash` seq 2, `T0+5`, `run.status_changed`, run, actor, A4, prev = A3 | `64795acdc9c63fe2264d01c1bf99d390fb28cd1df6113ba0add4a9201f3fa088` |
| A5b | A5 with `run_id = None` (field 5 omitted) | `bc65ec4955f555dfd0266f4fdab2b2a4c2b2fd5e6cd866f3a538b3e0614ec8e6` |
| A6 | checkpoint digest: no 1, seq 2, entry A5, `entry_recorded_at_ms = T0+5`, `created_at_ms = T0+10`, `prev_digest = None` (§7.1) | `99e1cc37cc7ac3362517ce542603efb12b6fc669157a664229c61a6ce57cd0af` |
| A7 | checkpoint digest: no 2, seq 2, entry A5, `T0+5`, `created_at_ms = T0+20`, `prev_digest = A6` | `9c3eff139237ac03d5eadd9e724fe3c5a240b9a31199405fb23062780e5eaeda` |
| A8 | Ed25519 public key of test seed `32 × 0x42`; `key_id` = first 8 bytes of its SHA-256 | public key `2152f8d19b791d24453242e15f2eab6cb7cffa7b6a5ed30097960e069881db12`, `key_id` `3097e2dee2cb4a34` |
| A9 | `sig_msg(A6, key_id A8, signed_at_ms = T0+30)` (106 bytes) and its signature with the A8 seed | SHA-256 of `sig_msg` `2f07451d04765157355ce365eb9d1effb3bc539d453340b42309cc34a357dcba`; signature `3f74dd5b5326ef6b3e9219802ff73143f8ce3b527b83986c0843aabacb3e39813caeaa18880e12dcd3a4a32237a0e7702b6394b50e06c6cd7c6adcdf34be8000` |
| A10 | `payload_hash("x.y", 1, {"a":1.5})` | `Err(PayloadNotCanonical("float"))` |
| A11 | root span id of `run_id` (§12.2): first 8 bytes of the SHA-256 | `61654599cc2733b4` |

Ed25519 signatures are deterministic (RFC 8032), so A9 is exact.

## 6. Append protocol

### 6.1 PostgreSQL (`daromadar-store-pg`)

Inside the transaction that owns the state change, and AFTER every other row lock that transaction takes:

```sql
SELECT chain_id, workspace_id, head_seq, head_hash, head_recorded_at_ms
  FROM daromadar.audit_chains WHERE workspace_id = $1 FOR UPDATE;      -- AllWorkspaces: ORDER BY chain_id FOR UPDATE
SELECT (extract(epoch from clock_timestamp())*1000)::bigint;            -- database clock (brief §3)
-- Rust: sealed = chain::seal(&head, &ev, db_now) for each event in order; head = advance(..)
INSERT INTO daromadar.audit_events (chain_id, seq, recorded_at_ms, event_type, run_id, actor_id,
                                    payload_hash, prev_hash, entry_hash) VALUES (...);
INSERT INTO daromadar.audit_payloads (chain_id, seq, payload_hash, payload_version, payload) VALUES (...);
UPDATE daromadar.audit_chains SET head_seq=$, head_hash=$, head_recorded_at_ms=$ WHERE chain_id=$;
```

Rules:
1. **Lock ordering.** The chain-head lock is always the last lock taken, and when there are several chains they are
   taken in ascending `chain_id`. Every `ControlStore` transaction method follows this order, so the chain head
   cannot take part in a deadlock cycle.
2. Several events in one call get consecutive seqs in the given order.
3. Unique `(chain_id, seq)` makes a fork impossible even if the lock were bypassed.
4. `ControlStore` mutation methods (spec 13) take `audit: Vec<NewAuditEvent>` and `outbox: Vec<OutboxRecord>`
   (spec 13's `Emit { audit, outbox, notifications }`) and call `daromadar_store_pg::audit::append_in_tx(&mut tx, target, events)`. That helper is the only
   PG code that writes these tables. It returns the `PendingHead` of each chain it appended to (§6.4); the method
   calls `PendingHead::committed()` after `COMMIT` succeeds and drops it otherwise. A refused `Effect` marker
   (§6.4 rule 3) is `Err(AuditError::IntegrityHold)`.
5. A chain is created lazily, in the transaction that creates the workspace: genesis is computed, and the
   `audit.chain_created` event becomes seq 1.

### 6.2 In-memory (`MemAuditLog`)

A `parking_lot::Mutex<BTreeMap<WorkspaceId, MemChain>>` (or `std::sync::Mutex`) uses the injected `Clock` for
`now_ms` and the same `chain::seal`. `MemControlStore` (spec 13) holds the same mutex while it applies its state
change, so mem atomicity matches PG. It uses the same `HeadTracker` protocol: `committed()` when the change is
applied, drop when an injected failure (test hook) aborts it, so the §6.4 rules are tested in the fast tier.

The transaction API that `MemControlStore` uses is named, so both crates code against one shape:

```rust
impl MemAuditLog {
    /// Takes the mutex; the guard lives in the transaction. Never held across `.await`.
    pub fn begin_tx(&self) -> MemAuditTx<'_>;
}
impl MemAuditTx<'_> {
    /// Like `append_in_tx` (§6.1 rule 4): seals in order, keeps the `PendingHead` of each chain written, returns the
    /// receipts. `IntegrityHold` as in §6.4 rule 3.
    pub fn append(&mut self, target: AuditTarget, events: Vec<NewAuditEvent>) -> Result<Vec<AuditReceipt>, AuditError>;
    /// Applies the sealed entries and calls `committed()` on every `PendingHead`.
    pub fn commit(self);
}
// Dropping a MemAuditTx without commit() discards its entries and drops its PendingHeads (the rollback path).
```

### 6.3 Failure behaviour

| class | append fails → |
|---|---|
| `tx` | the whole transaction rolls back and the transition does not happen; the store method returns spec 13 §12's mapping of the `AuditError` (`ChainNotFound` → `NotFound { entity: "audit_chain" }`; `PayloadNotCanonical`, `PayloadTooLarge` → `Constraint { name: "audit_payload" }`; `Storage` → `Unavailable` or `Backend`; `IntegrityHold` → `StaleState { entity: "audit_chain" }`, §6.4 rule 3) |
| `before` | the action is denied. For vault use the append runs in `UseGate::before_use` (spec 04 §11.2 step 9), before tijori builds any delivery (and, for `leak_scan`, before `Vault::leak_matcher` builds the matcher): tijori returns `UseDenyReason::AuditUnavailable`, the tool gets `VaultUseDenied{reason: audit_unavailable}`, no header, fill, keystroke or child environment is written, and the denial is queued as `after` |
| `after` | queued in memory; retried with backoff 1 s → 30 s for at most 5 min; then dropped with a counter |

Console change notification: every committed `before` append and every committed `after`-queue append, and every
`sys` fan-out append, calls the daemon's bus publisher with `AuditChanged { ws }` for each chain written (spec 09
§8.3), so the console's global stream picks up events that change no control-plane row (e.g. `provider.self_test`).
The publish happens after the commit and never before; a failed append publishes nothing.

### 6.4 Head tracking (detects foreign appends)

Only the daemon appends audit events. CLI commands that change state call the daemon API (spec 09). The
`HeadTracker` (in `daromadar-audit`) keeps, per chain, the expected head: the `(seq, entry_hash)` the daemon last
committed. At each append, `append_in_tx` (§6.1 rule 4) compares the locked DB head with the tracker:

- equal → normal append;
- different → append `audit.head_mismatch` (expected vs found) first, then the requested events, in the same
  transaction, and the workspace enters the **audit integrity hold** below.

The expected head changes only once the transaction's outcome is known, by these rules:

1. **The expected head changes only after commit.** `append_in_tx` returns a `PendingHead` (chain, the head it
   sealed, the detection if any, a ticket number). The store method calls `PendingHead::committed()` after its
   transaction commits; dropping it uncommitted (rollback, commit error, a 40001/40P01 retry whose `Emit` is
   recomputed) leaves the expected head unchanged. This holds for normal appends and for detections. Because the
   chain-head lock is held until commit, at most one sealed head per chain is in flight; the tracker records it
   with its ticket at seal time. When the next appender takes the lock and finds the DB head equal to the in-flight
   head, that transaction has committed (only a commit makes it visible), so the tracker promotes it before
   comparing; this removes the window between a commit and its `committed()` call, and a late `committed()` or
   drop for an older ticket is a no-op. A DB head equal to neither the expected nor the in-flight head is a
   mismatch.
2. **The hold starts at detection, in memory.** On a mismatch, `hold(ws)` becomes true immediately, before the
   transaction commits, and stays true until a committed acknowledgement. If the detecting transaction does not
   commit, the expected head is still the old one, so the next append detects the same foreign append again; in
   addition the drop of an uncommitted detecting `PendingHead` queues a standalone append of `audit.head_mismatch`
   alone (the tracker keeps the detection until the daemon takes it with `drain_detections()`; the daemon appends
   it in its own transaction, retried with the §6.3 `after` backoff), so the detection reaches the
   chain even when no other append follows. A detection is therefore never lost to a rollback, and a rolled-back
   normal append never produces a false mismatch.
3. **No `Effect` marker commits under a detection or a hold.** A transaction whose events include
   `tool_call.executing` with `tool_class = effect` is refused when its append detects a mismatch or `hold(ws)` is
   already true: `append_in_tx` returns `AuditError::IntegrityHold`, the store method rolls back and returns
   `StoreError::StaleState { entity: "audit_chain", expected: vec!["no_audit_hold"], actual: "audit_hold".into() }`
   (spec 13), and the detection, if this transaction made one, is appended in its own transaction (rule 2). The
   marker and its `grant.consumed` rows are not committed and the handler never starts. The caller then takes the
   hold path in a new transaction: the dispatcher (from `allowed`) and `exec:{id}` (from `approved`) record
   `tool_call.failed { error_class: reeval_blocked, blocked_by: audit_integrity }`, the `failed(ReevalBlocked)`
   edges of spec 12 §5.2. (A call still in `requested` is caught earlier, by dispatcher step 4c or the inline 7.5
   check: `tool_call.denied { reason: audit_integrity }`.) This closes the window between the 4c / §7.5 step 0
   check and the marker commit. `IdempotentWrite` and `Read` markers are not refused.

**Audit integrity hold (fails closed for `Effect` tools).** While a workspace's chain has an unresolved
`audit.head_mismatch`:

| what | behaviour |
|---|---|
| `Effect` tool calls | denied before execution, by the dispatcher, before policy evaluation (spec 12 §6.2 step 4c; spec 07 §13.6). Dispatcher path (and an inline decision re-checked in the dispatcher): `tool_call.denied { reason: audit_integrity }` with no `evaluation` (spec 12 `DenySource::AuditIntegrity`; the model sees `reason_code` `audit_integrity`, spec 16). Approved intent in `exec:{id}`: the execution check (spec 12 §7.5) blocks it, recorded as `tool_call.failed { error_class: reeval_blocked, blocked_by: audit_integrity }` (resolution A17). An `Effect` `executing` marker that reaches the store under a detection or the hold is refused (rule 3) and ends the same way |
| `Read` and `IdempotentWrite` tool calls | unaffected |
| checkpoint signing for that chain | suspended (§7.5); checkpoint creation continues unsigned |
| owner | console security notification and CLI notification; `daromadar doctor` reports `fail` for check `audit.integrity` (spec 10 §8.1 owns the check id) |

The hold is derived from the chain, so it survives a restart: at startup, and after every append of an
`audit.head_mismatch`, the daemon reads the latest `audit.head_mismatch` of each chain; the hold is on when it is a
detection (`expected_* ≠ found_*`), and also while a detection is pending in memory and not yet committed (rule 2).
It is cleared only by the owner, after `daromadar audit verify` passes, with
`daromadar audit acknowledge --workspace <id> --seq <found_seq>` (spec 09 §9.3.7; daemon API, owner re-authentication
required). Only a committed detection can be acknowledged. The `found_seq` names the detection being acknowledged; a `found_seq` that does not match the latest
unresolved detection is refused with `CONFLICT` (exit 6), and the daemon runs the §8.4 quick check first and refuses
the acknowledgement while it reports an Error finding. The acknowledgement appends a second `audit.head_mismatch`
whose `expected_*` and `found_*` both equal the acknowledged `found_*`, with the owner's actor id in the header. The
daemon treats that event as "resolved" once it commits: the hold ends and signing resumes. Spec 12 §17.6 reads the
hold through its `AuditIntegrity::effects_suspended(ws) -> bool` port; `daromadar-runtime`, which defines that trait
and depends on `daromadar-audit`, implements it for `HeadTracker` as `self.hold(ws)` (true from an
`audit.head_mismatch` detection, committed or pending, until the owner's committed acknowledging event). Spec 07 has
no audit-hold policy input and no `DenyReason` for it (spec 07 §13.6): the deny is the dispatcher's (row above).

```rust
// daromadar-audit/src/head.rs
pub struct HeadTracker { /* per chain: expected head, in-flight (ticket, sealed head), hold, pending detection */ }
#[must_use]
pub struct PendingHead { /* chain, ticket, sealed head, detection: Option<Mismatch> */ }
pub struct Mismatch { pub expected_seq: u64, pub expected_hash: [u8; 32], pub found_seq: u64, pub found_hash: [u8; 32] }
pub enum HeadCheck { Match, Mismatch(Mismatch) }

impl HeadTracker {
    /// Startup: the expected head, and the hold from the chain's latest `audit.head_mismatch` (a detection when its
    /// expected_* ≠ found_*; resolved when equal; None when the chain has none).
    pub fn seed(&self, head: &ChainHead, latest_head_mismatch: Option<&Mismatch>);
    /// Under the chain-head lock: promotes an in-flight head equal to `db_head` (rule 1), then compares.
    pub fn check(&self, ws: WorkspaceId, db_head: &ChainHead) -> HeadCheck;
    /// Records the sealed head as in flight; on a detection sets the hold at once (rule 2).
    pub fn begin(&self, ws: WorkspaceId, sealed: &ChainHead, detection: Option<Mismatch>) -> PendingHead;
    pub fn hold(&self, ws: WorkspaceId) -> bool;
    pub fn acknowledge(&self, ws: WorkspaceId, found_seq: u64) -> Result<(), AckError>;   // NotLatestDetection → CONFLICT
    /// The detections of dropped uncommitted `PendingHead`s (rule 2), oldest first. The daemon drains them and
    /// queues each `audit.head_mismatch` as a standalone `after` append (§6.3); the tracker keeps the hold set.
    pub fn drain_detections(&self) -> Vec<(WorkspaceId, Mismatch)>;
}
impl PendingHead {
    pub fn committed(self);        // after COMMIT: expected head := sealed head (no-op for a stale ticket)
}
impl Drop for PendingHead { /* uncommitted: expected head unchanged; a detection is kept for drain_detections() */ }
```

By milestone (spec 11 §3.4): `HeadTracker::acknowledge` and `AckError` arrive with `m4-telemetry`, together with
`daromadar audit acknowledge`, its API route and the §8.4 quick check that the acknowledgement runs first. From M2
the tracker has the rest of the interface above: detection, rules 1 to 3, the hold, `seed` and `drain_detections`.
Until `audit acknowledge` can be used (it arrives with `m4-telemetry`, and its route needs a re-authentication with
the console password, which `m7-console` creates; spec 09 §3.6) nothing clears a hold once it is set, so `Effect`
calls stay denied on that chain (fail closed); the hold still survives a restart, because `seed` reads it from the
chain.

On startup the tracker is seeded from the DB head. It is then verified against the latest signed checkpoint (§8.4
quick check). Checkpoints are always built from the tracker's committed expected head (§7.4), never from a fresh read
of the DB head or from an in-flight head, so a checkpoint created by this process anchors exactly what this process
committed or adopted.

## 7. Checkpoints

By milestone (spec 11 §3.4, owner decision 9 of 2026-12-04): from M2 the daemon creates unsigned checkpoints by
§7.3 to §7.5, exactly as while the vault is sealed, because a release build has no vault until `m4-vault-wiring`: the
writer and its cadence, the file line first, then the DB row and `audit.checkpoint_written`, the checkpoint at clean
shutdown, and the startup reconciliation of §7.4 step 5. Signing (§7.2's key, `keys.jsonl`, deferred signing), the
mirror, the outbox record of §7.4 step 4 and so the ClickHouse copy arrive with `m4-telemetry`, which signs after
`m4-vault-wiring`'s unseal. Checkpoints created before then have no signing basis and are never signed (§7.5, §8.5).

### 7.1 Format

```rust
pub struct Checkpoint {
    pub chain_id: Uuid,
    pub workspace_id: WorkspaceId,
    pub checkpoint_no: u64,             // 1, 2, 3 … per chain
    pub seq: u64,                       // anchored entry
    pub entry_hash: [u8; 32],
    pub entry_recorded_at_ms: i64,
    pub created_at_ms: i64,
    pub prev_digest: Option<[u8; 32]>,  // digest of checkpoint_no - 1; None only for checkpoint 1; every later
                                        // checkpoint carries a digest; for the restore checkpoint after N = 0 it is
                                        // the chain genesis_hash (§8.6)
    pub signature: Option<CheckpointSig>,
}
pub struct CheckpointSig { pub public_key: [u8; 32], pub key_id: [u8; 8], pub signed_at_ms: i64, pub sig: [u8; 64] }
```

```rust
// digest = SHA-256(finish()) of
Encoder::new("daromadar.audit.checkpoint.v1")
    .field(1, Uuid(chain_id)).field(2, Uuid(workspace_id))
    .field(3, U64(checkpoint_no)).field(4, U64(seq))
    .field(5, Digest(entry_hash)).field(6, I64(entry_recorded_at_ms)).field(7, I64(created_at_ms))
    .opt_field(8, prev_digest.map(Digest));                 // omitted only for checkpoint 1; every later checkpoint
                                                            // carries one (genesis_hash for the restore checkpoint
                                                            // after N = 0, §8.6)

// sig_msg = finish() of (the bytes are signed directly, not hashed first)
Encoder::new("daromadar.audit.checkpoint-sig.v1")
    .field(1, Digest(digest)).field(2, Bytes(key_id)).field(3, I64(signed_at_ms));

sig    = Ed25519(signing_key, sig_msg)        // ed25519-dalek; verification uses verify_strict
key_id = SHA-256(public_key)[0..8]            // a lookup label only, never a trust anchor (§7.2)
```

The digest does not include the signature or the key. Checkpoints therefore form their own hash chain, which stays
stable when a checkpoint is signed later than it was written. Vectors A6–A9 (§5.5) cover both encodings.

### 7.2 Signing key

- Seed: `CheckpointKeySource::signing_seed()` returns `Some(Zeroizing<[u8; 32]>)` while the vault is unsealed and
  `None` while it is sealed. The daemon implements it with tijori's
  `Vault::derive_subkey(&HostKeyLabel::parse("daromadar.audit-checkpoint-sign/v1")?)` (spec 04 §6; the label matches
  spec 04's `^[a-z0-9][a-z0-9._-]{0,63}/v[0-9]{1,4}$`; spec 04 has no `HostKeyLabel::new`). The seed becomes an `ed25519_dalek::SigningKey` and is never stored.
  There is one key per installation, used for every chain.
- Pinning: on the first unseal after installation, the public key is appended to
  `<data>/checkpoints/audit/keys.jsonl` (mode 0600) as
  `{"key_id":"<hex16>","public_key":"<hex64>","pinned_at_ms":…,"endorsed_by":null,"endorsement":null}`, and
  `audit.signing_key_pinned` is appended. When `audit.checkpoint_mirror_dir` is set, the daemon writes the same file
  there after every change.
- **Check on every unseal.** After each unseal, before signing anything, the daemon derives the public key and checks
  `keys.jsonl`: (a) every line parses and its `key_id` equals `SHA-256(public_key)[0..8]`; (b) every endorsement
  present verifies; (c) the last entry's `public_key` equals the derived key; (d) the mirror copy, if configured,
  equals the local file; (e) when ClickHouse is reachable, every distinct `public_key` in
  `daromadar_analytics.audit_checkpoints` for this installation's chains appears in the file. Any failure →
  `audit.verification_failed { code: KEY_FILE_MISMATCH }` on every chain, signing suspended for every chain, and an
  owner notification (console and CLI). `daromadar audit pubkey --repin` (`POST /api/v1/audit/pubkey/repin`, a
  spec 09 §3.6 sensitive action; daemon API, vault unsealed, owner re-authentication; exit codes per spec 09 §9.2:
  8 while sealed, 4 when reauth fails; spec 09 §9.3 lists the flag) is the only way to clear it, and resolves it: it rewrites the file atomically (temp file, rename, directory fsync) with the entries whose endorsement chain ends
  at the derived key, drops the rest, appends `audit.signing_key_pinned { repinned: true, dropped_entries }` and
  resumes key-related suspension.
- Export: every signed checkpoint carries its `public_key` in the file line, the DB row, the ClickHouse copy and the
  mirror, so an external copy shows which key signed it even if `keys.jsonl` is replaced.
- `daromadar audit pubkey` prints the full public key (64 hex) and its `key_id`. The owner keeps a copy off the
  machine and passes it to `verify --trust-key <public_key_hex>`. `--trust-key` takes the full key, never a `key_id`:
  a `key_id` is a 64-bit truncation and only selects a key.
- Key change: `derive_subkey` output is stable across a vault rekey and changes only with spec 04's
  `rekey(RekeyOptions { rotate_host_root: true, .. })` (§4.6). The daemon always passes the label above in
  `RekeyOptions.export_previous`, so `RekeyReport.previous_subkeys` returns the old seed and the new key is endorsed:
  `endorsement = Ed25519(old,
  Encoder::new("daromadar.audit.key-endorse.v1").field(1, Bytes(new_public_key)).field(2, I64(pinned_at_ms))
  .finish())`. A host_root change without the old seed (e.g. `tijori` CLI rekey outside the daemon) pins the new key
  unendorsed, and the verifier reports `KEY_CHANGE_UNENDORSED` unless the new key is given with `--trust-key`.

```rust
pub trait CheckpointKeySource: Send + Sync {
    fn signing_seed(&self) -> Option<zeroize::Zeroizing<[u8; 32]>>;
}
pub struct CheckpointSigner { /* holds no key material between calls */ }
impl CheckpointSigner {
    pub fn sign(&self, cp: &Checkpoint, seed: &[u8; 32], signed_at_ms: i64) -> Result<CheckpointSig, AuditError>;
    pub fn verify(cp: &Checkpoint, public_key: &[u8; 32]) -> Result<(), AuditError>;
    pub fn public_key(seed: &[u8; 32]) -> Result<[u8; 32], AuditError>;
}
pub struct KeyFile { pub entries: Vec<KeyEntry> }
impl KeyFile {
    pub fn parse(lines: &[String]) -> Result<Self, AuditError>;
    /// (a)–(c) of the unseal check; (d) and (e) are done by the daemon with the mirror and ClickHouse inputs.
    pub fn check_against(&self, derived_public_key: &[u8; 32]) -> Result<(), KeyFileError>;
    pub fn repinned(&self, derived_public_key: &[u8; 32], now_ms: i64) -> (KeyFile, u32 /* dropped */);
}
```

### 7.3 Cadence

A checkpoint is created for a chain when any of these holds:
- `head_seq − last_checkpoint_seq ≥ audit.checkpoint_every_events` (default 256);
- `audit.checkpoint_every` (default `10m`) has elapsed since the last checkpoint and
  `head_seq > last_checkpoint_seq + 1` (the `+1` ignores the previous checkpoint's own `audit.checkpoint_written`
  event, so an idle chain does not checkpoint itself forever);
- clean shutdown (SIGTERM/SIGINT), before the database pool closes;
- `daromadar audit checkpoint [--workspace <id>]` (daemon API).

Timers use the injected `Clock`, which the daemon's supervisor ticks every 30 s.

### 7.4 Write order and storage

1. Take the head `(seq, entry_hash, recorded_at_ms)` from the `HeadTracker` (§6.4): the head this process last
   committed or adopted.
2. Build `Checkpoint { checkpoint_no = last + 1, prev_digest = digest(last) }` and record
   `(chain_id, checkpoint_no) → digest` in the in-memory `CreatedCheckpoints` set (kept for the life of the process).
   If `signing_seed()` is `Some` and signing is not suspended, sign it.
3. **External first:** append one JSON line to `<data>/checkpoints/audit/<workspace_id>.jsonl` (opened `O_APPEND`,
   0600, `fsync` file; directory fsync on create). If `audit.checkpoint_mirror_dir`
   is set (from `m4-telemetry`, §19), append the same line
   there too. Line format:
   `{"format":1,"chain_id":"…","workspace_id":"…","checkpoint_no":12,"seq":3072,"entry_hash":"<hex>",
   "entry_recorded_at_ms":…,"created_at_ms":…,"prev_digest":"<hex>|null","digest":"<hex>",
   "public_key":"<hex>|null","key_id":"<hex>|null","signed_at_ms":…|null,"sig":"<base64>|null"}`
4. In one PG transaction: insert `daromadar.audit_checkpoints` (PK `(chain_id, checkpoint_no)`), update
   `audit_chains.last_checkpoint_no`, `last_checkpoint_seq` and `last_checkpoint_at_ms` (= the checkpoint's
   `created_at_ms`; spec 13 `put_checkpoint`), append `audit.checkpoint_written`, and insert the
   `audit_checkpoints` outbox record (ClickHouse copy, §14.2). The outbox record is written from
   `m4-telemetry` on; a checkpoint created before has none, and none is added for it later (§15.3).
5. Crash between 3 and 4: at startup, file entries missing from the DB are inserted (idempotent on the PK) when
   their `(seq, entry_hash)` exists in `audit_events` and their `checkpoint_no` is `last_checkpoint_no + 1`. They are
   not in the new process's `CreatedCheckpoints`, so §7.5 signs them only with an external basis. File entries beyond
   the DB head (an older database restored under newer checkpoints, spec 10) are never inserted; they stay as
   findings until the owner accepts the restore (§8.6). A DB checkpoint
   missing from the file means the file was truncated or replaced; the verifier reports `CHECKPOINT_FILE_MISSING`.

File I/O sits behind `trait CheckpointFileStore { fn append(&self, ws, line: &str) -> io::Result<()>; fn read_all(&self,
ws) -> io::Result<Vec<String>>; fn read_keys(&self) -> …; fn append_key(&self, line) -> …; fn replace_keys(&self,
lines) -> …; fn supersede(&self, ws, from_no: u64, to_no: u64) -> io::Result<()> /* §8.6 step 3 */; fn
read_superseded(&self, ws) -> io::Result<Vec<String>> }`, with `FsCheckpointStore` (daemon, CLI; one instance for `<data>/checkpoints/audit`, one for the
mirror) and `MemCheckpointStore` (tests).

### 7.5 Deferred signing while sealed

- While the vault is sealed, checkpoints are still created and written unsigned, both to the file and to the DB.
- On `vault.unsealed`, after the key check of §7.2, the `CheckpointSigner` task processes each chain's unsigned
  checkpoints in `checkpoint_no` order. A checkpoint is signed only if it has a **basis**, tried in this order:
  1. `process_memory`: `CreatedCheckpoints` holds `(chain_id, checkpoint_no)` with the same digest. A held digest
     that differs from the DB row or the file line is tamper evidence: `audit.verification_failed
     { code: CHECKPOINT_DB_MISMATCH }`, signing suspended for the chain.
  2. `clickhouse`: the ClickHouse copy (§14.2, all rows for that `checkpoint_no`, read with the reader user) exists
     and every row has the same digest as the DB row and the file line. Only rows delivered from the outbox
     record that §7.4 step 4 inserted in the checkpoint's own creation transaction count. A copy rebuilt
     from PostgreSQL is not independent of the database, so `stats rebuild` never re-enqueues an unsigned
     checkpoint (§15.3), and every ClickHouse row of an unsigned checkpoint comes from that record.
  3. `mirror`: `audit.checkpoint_mirror_dir` is set, lies outside `<data>`, and its line for that `checkpoint_no`
     has the same digest. Only lines that the daemon appended to the mirror when it created the checkpoint count;
     the daemon never back-fills a mirror with older lines.
  Without a basis the checkpoint is left unsigned and the signer moves on to the next one. If a basis can still
  appear, because the checkpoint's outbox record is still pending (neither delivered nor dead, §15.2), or because
  ClickHouse or the mirror could not be read, nothing is appended and the signer tries the checkpoint again at the
  next unseal: a lagging ClickHouse copy is normal (§8.2 step 7). Otherwise no basis can ever appear (§7.4 step 4,
  §15.3: nothing writes a creation-time copy later), and the signer appends `audit.checkpoint_sign_skipped { code:
  UNSIGNED_UNVERIFIABLE }`. A dead record counts as one whose basis cannot appear: it stays in PostgreSQL, where
  ADV-04b could edit it together with the DB rows and the file line before `stats retry-dead` sends it again, so a
  ClickHouse row that arrives after a retry is never a basis for a checkpoint already reported. Each checkpoint is
  reported once: at a later unseal the signer passes over a checkpoint for which the chain already holds
  `audit.checkpoint_sign_skipped`. A database-and-file writer (ADV-04b) can rewrite unsigned checkpoints together with
  the DB tail, so a checkpoint whose digest nothing outside `<data>` and the DB confirms is never signed. Like every
  PostgreSQL row, a pending record can still be edited by ADV-04b before delivery; that window ends when the record is
  delivered, or at the first unseal that finds it dead.
- Checkpoints created before `m4-telemetry` (spec 11 §3.4) have no basis: no process that could sign them held their
  digest, they have no outbox record and no mirror line, and no key existed. They are never signed; the first unseal
  of a signing daemon reports each as `UNSIGNED_UNVERIFIABLE` once (a later unseal, if ClickHouse or the mirror cannot
  be read at the first). A consistent rewrite of the database and `<data>/checkpoints/` made before the first signed
  checkpoint is therefore never detected: that checkpoint anchors the chain as it is then (the residual below; §8.5).
  Only such a writer could make one of these checkpoints look as if it had a basis (for example with an outbox row it
  inserted), and the result is that same residual.
- With a basis, the signer also verifies the chain segment from the last signed checkpoint to the checkpoint's
  `seq` and checks that the DB row, the file line and the recomputed entry hash agree. Then it signs: a new file
  line (same `checkpoint_no`, signature fields filled; readers take the signed line), `set_checkpoint_signature` (PG
  update of the four signature columns, `audit.checkpoint_signed { deferred_ms, basis }`, and an outbox record so the
  ClickHouse copy gains the signed row).
- If the segment fails verification, nothing more is signed for that chain. `audit.verification_failed` is
  appended, signing is suspended, and the owner is notified.
- Suspension (here, §6.4 or §7.2) leaves checkpoint *creation* running, unsigned.
- Residual, stated in §8.5: a checkpoint this process creates also anchors entries committed before the process
  started. If those were rewritten consistently while the daemon was stopped, the next signature anchors the
  rewritten history. The startup comparison with the ClickHouse copy (§8.4) catches this only when the earlier
  unsigned checkpoints reached ClickHouse.

## 8. Verification: `daromadar audit verify`

### 8.1 Command

```
daromadar audit verify [--workspace <uuid> | --all] [--from-checkpoint <n>] [--checkpoint-dir <path>]
                       [--mirror-dir <path>] [--keys <keys.jsonl>] [--trust-key <public_key_hex>]...
                       [--no-compare-clickhouse] [--json]
```

The command runs in `daromadar-cli` directly against PostgreSQL (role `daromadar_app`, read-only queries), the
checkpoint directory and, by default, ClickHouse (user `daromadar_reader`, §16.3). It does **not** require the daemon
or an unsealed vault, so it works while the daemon is stopped or suspect. The default `--checkpoint-dir` is
`<data>/checkpoints/audit`; the default `--mirror-dir` is `audit.checkpoint_mirror_dir`. `--from-checkpoint <n>`
starts at a verified checkpoint for speed: it skips the recomputation of earlier entries but still checks them for
gaps.

Key trust, in order: `--trust-key` keys (full 32-byte public keys, repeatable), then `--keys <file>` (a copy the owner
keeps off the machine), then the local `keys.jsonl`. With only the local file, the report says
`key trust: local keys.jsonl (trust on first use; a data-dir writer can replace it)`. When
no key is given and no `keys.jsonl` exists, the key set K is empty and the report says `key
trust: none (no signing key yet)`; that is not an error while no checkpoint is signed.

Until `m4-telemetry` (spec 11 §3.4) the verifier reads no `keys.jsonl`, no mirror and no ClickHouse copy: K is empty,
both external sources are reported `disabled`, and `--keys`, `--trust-key` and `--mirror-dir` exit 2 (USAGE) with a
message naming `m4-telemetry`. A file line or DB row that carries a signature is then `CHECKPOINT_KEY_UNKNOWN` (an
Error, exit 9): no genuine signature can exist yet.

ClickHouse comparison is on by default whenever `telemetry.clickhouse.enabled = true`. `--no-compare-clickhouse`
turns it off for offline use; the report then says so. A source that is not configured (`telemetry.clickhouse.enabled
= false`, or no `audit.checkpoint_mirror_dir` and no `--mirror-dir`) is reported `disabled`, with no finding; only a
configured source that cannot be reached is `unavailable` with an `EXTERNAL_UNAVAILABLE` Warning. A chain with no
checkpoint at all and no key gets the `NO_CHECKPOINT` Warning of §8.2 step 8 and exits 0 when nothing else is wrong.
The flag list above is normative for spec 09 §9.3's `audit verify` row (there is no `--compare-clickhouse` flag,
and `--trust-key` takes the full 64-hex public key, §7.2).

### 8.2 Algorithm (`daromadar_audit::verify::Verifier`, pure, streaming)

```
input: chain row C, entries E[1..] streamed in seq order (pages of 10,000, joined with payloads),
       file checkpoints F (parsed lines, signed line preferred per checkpoint_no), DB checkpoints D,
       mirror checkpoints M (optional), external checkpoints X (ClickHouse rows, ALL rows, not FINAL; optional),
       keys K (trust order of §8.1)
1. genesis := genesis_hash(C.chain_id, C.workspace_id, C.created_at_ms); assert == C.genesis_hash   else GENESIS_MISMATCH
2. prev := genesis; expect := 1; last_t := i64::MIN
   for e in E:
     e.seq == expect                 else SEQ_GAP (e.seq > expect) / SEQ_DUPLICATE (e.seq < expect)
     e.prev_hash == prev             else PREV_HASH_MISMATCH
     e.recorded_at_ms >= last_t      else TIME_REGRESSION
     if payload row missing           -> PAYLOAD_MISSING
     elif payload.purge_seq is set    -> record pending purge check (seq, e.payload_hash, purge_seq)
     else payload_hash(e.event_type, payload_version, payload) == e.payload_hash  else PAYLOAD_HASH_MISMATCH
     recompute entry_hash == e.entry_hash  else ENTRY_HASH_MISMATCH
     event_type not in EVENT_TYPES -> warning UNKNOWN_EVENT_TYPE (still hashed)
     prev := e.entry_hash; expect += 1; last_t := e.recorded_at_ms
3. head: C.head_seq == expect-1 && C.head_hash == prev   else HEAD_MISMATCH
4. purge checks: for each purged seq s, walk the records r := purge_seq, then r := E[r].payload.prior_purge_seq
   until it is absent. Each r must be an entry at seq r > s of type audit.payload_purged with
   payload.target_seq == s and payload.target_payload_hash == hex(E[s].payload_hash)    else PURGE_WITHOUT_RECORD
   (each prior_purge_seq must also be lower than the record that names it)              else PURGE_WITHOUT_RECORD
   payload_hash(E[s].event_type, payload_version, stored payload)
       == E[purge_seq].payload.redacted_payload_hash (the newest record)                else PURGED_PAYLOAD_MISMATCH
5. keys: parse K (empty when no key is given and no keys.jsonl exists, and always empty before m4-telemetry, §8.1);
   each non-first key either endorsed by an earlier key (verify endorsement) or given by --trust-key
   else KEY_CHANGE_UNENDORSED
6. checkpoints, in checkpoint_no order over F:
     digest recomputes; prev_digest == digest(n-1)      else CHECKPOINT_CHAIN_BROKEN
     checkpoint_no contiguous from 1                     else CHECKPOINT_CHAIN_BROKEN
       (exception: the jump N → M+1 of a valid audit.restore_accepted, where prev_digest == digest(N), §8.6;
        digest(0) := C.genesis_hash, so for N = 0 the jump checkpoint's prev_digest is the genesis hash)
     signed: public_key ∈ K, key_id matches it, signature verifies
                                                         else CHECKPOINT_KEY_UNKNOWN / CHECKPOINT_BAD_SIGNATURE
     unsigned: counted; one warning UNSIGNED_CHECKPOINT per chain (count and checkpoint_no range in detail)
     cp.seq > head seq                                   -> CHECKPOINT_BEYOND_HEAD   (truncation)
     else E[cp.seq].entry_hash == cp.entry_hash && recorded_at matches  else CHECKPOINT_HASH_MISMATCH
   D vs F: every D row equals its F line            else CHECKPOINT_DB_MISMATCH
           D row absent from F                      -> CHECKPOINT_FILE_MISSING
7. external copies, for each source S in (M, X) that is configured:
     S unreachable or unreadable                        -> warning EXTERNAL_UNAVAILABLE (source named in detail)
     S rows inside the superseded range of a valid audit.restore_accepted
                                                         -> warning SUPERSEDED_BY_RESTORE; compared only with the
                                                            superseded/ archive (§8.6), not with E, F or D
     any S row with checkpoint_no > max(F ∪ D) or seq > head seq
                                                         -> CHECKPOINT_EXTERNAL_AHEAD
     any S row whose digest differs from F/D for the same checkpoint_no, or two S rows for one checkpoint_no
       with different digests                            -> CHECKPOINT_EXTERNAL_MISMATCH
     any signed S row whose public_key ∉ K                -> KEY_EXTERNAL_MISMATCH
     S rows missing for checkpoints in F                  -> no finding (the copy lags; count reported)
8. anchor := latest signed, valid checkpoint found in F, D, M or X (an external signed checkpoint beyond F/D is
   already an Error by step 7); tail := (anchor.seq+1 ..= head_seq)
   no signed checkpoint at all -> warning NO_CHECKPOINT (whole chain unanchored; detail names the unsigned anchor)
   unsigned_anchor := newest unsigned checkpoint at or below the head that passed step 6 and is newer than anchor
   db_only_tail := (newer of anchor and unsigned_anchor).seq+1 ..= head_seq
```

Step 7 is what makes deletion of the newest local checkpoint files visible: the ClickHouse copy or the mirror still
holds them, and verify fails with `CHECKPOINT_EXTERNAL_AHEAD`. The guarantee needs ClickHouse or the mirror to be
reachable; when neither is, verify passes with the `EXTERNAL_UNAVAILABLE` warning, and spec 14 states that condition.
A legitimate PostgreSQL restore from an older backup (spec 10) also produces `CHECKPOINT_EXTERNAL_AHEAD`; that is the
intended rollback signal, and the owner accepts it with `daromadar audit acknowledge --restore` (§8.6).

The verifier reports every finding in one pass rather than stopping at the first error, capped at 1,000 findings
per chain. The cap limits what is listed, never the exit code: an Error found past the cap still gives exit 9.
Benchmark target: ≥ 50,000 entries/s on the dev Intel Mac (brief §4c), release build, local PostgreSQL.

### 8.3 Output and exit codes

```rust
pub struct VerifyReport {
    pub chain_id: Uuid, pub workspace_id: WorkspaceId,
    pub entries_checked: u64, pub head_seq: u64, pub head_hash: [u8; 32],
    pub purged_payloads: u64,
    pub anchor: Option<AnchorInfo>,            // checkpoint_no, seq, signed_at_ms, key_id, source (file|db|mirror|clickhouse)
    pub unanchored_tail: Option<(u64, u64)>,   // after `anchor` (signed checkpoints only)
    pub unsigned_anchor: Option<AnchorInfo>,   // newest unsigned checkpoint passing step 6, newer than `anchor`
    pub db_only_tail: Option<(u64, u64)>,      // after the newer of `anchor` and `unsigned_anchor`
    pub pending_checkpoints: u32,
    pub key_trust: KeyTrust,                   // TrustKeyArgs | ExternalFile | LocalFile | None (K empty)
    pub external: Vec<ExternalSourceReport>,   // per source: compared | unavailable | disabled, rows, lag
    pub findings: Vec<Finding>,
}
pub struct Finding { pub severity: Severity /* Error | Warning */, pub code: FindingCode, pub seq: Option<u64>,
                     pub checkpoint_no: Option<u64>, pub detail: String /* codes and numbers only, never payload text */ }
pub enum FindingCode { GenesisMismatch, SeqGap, SeqDuplicate, PrevHashMismatch, EntryHashMismatch,
    PayloadHashMismatch, PayloadMissing, PurgeWithoutRecord, PurgedPayloadMismatch, TimeRegression, HeadMismatch,
    CheckpointBadSignature, CheckpointKeyUnknown, CheckpointHashMismatch, CheckpointBeyondHead,
    CheckpointChainBroken, CheckpointFileMissing, CheckpointDbMismatch, CheckpointExternalAhead,
    CheckpointExternalMismatch, KeyExternalMismatch, KeyChangeUnendorsed,
    UnknownEventType, UnsignedCheckpoint, NoCheckpoint, ExternalUnavailable,
    SupersededByRestore }                                                       // last five: Warning
```

Text output (one block per chain):

```
workspace 01937a2e-…  chain 01937a2e-…
  entries      1..48213 checked (3 payloads purged)
  head         seq 48213  9f2c41…e1
  anchor       checkpoint #188  seq 48128  signed 2026-11-29T10:41:07Z  key 5a1c09d2e4f37b10 (file)
  tail         seq 48129..48213 (85 entries) not covered by a signed checkpoint
  key trust    local keys.jsonl (trust on first use; a data-dir writer can replace it)
  external     clickhouse: 188 checkpoints compared, 0 behind; mirror: disabled (not configured)
  findings     none
  result       OK: tamper-evident through seq 48128
```

With unsigned checkpoints only (as at M2, spec 11 §3.4):

```
workspace 01937a2e-…  chain 01937a2e-…
  entries      1..3100 checked
  head         seq 3100  4be0d7…a2
  anchor       none signed
  db anchor    checkpoint #12  seq 3072  unsigned: holds against a database-only writer only
  tail         seq 3073..3100 (28 entries) after the newest checkpoint; seq 1..3100 not covered by a signed checkpoint
  key trust    none (no signing key yet)
  external     clickhouse: disabled; mirror: disabled
  findings     2 warnings (NO_CHECKPOINT, UNSIGNED_CHECKPOINT: 12 checkpoints, #1..#12)
  result       OK: no tamper found; a database-only writer is detected through seq 3072; a writer of the database
               and <data>/checkpoints is not detected (no signed checkpoint)
```

`--json` prints a `VerifyReport` array with hex digests. Exit codes follow spec 09 §9.2: `0` no Error findings;
`9` (VERIFY_FAILED) at least one Error finding, i.e. tamper evidence; `12` (UNAVAILABLE) verification
could not run; `2` (USAGE) bad arguments. Exit 12 means only these: PostgreSQL unreachable; an I/O
error; the checkpoint directory missing while `audit_chains.last_checkpoint_no > 0`; a `--keys` file
that cannot be read; `keys.jsonl` missing while a file line or DB row carries a signature (the last
two from `m4-telemetry`, §8.1). A missing `keys.jsonl` when no checkpoint is signed, or none exists,
is not exit 12: K is empty and verify exits 0 unless it finds an Error. An unreachable ClickHouse
or mirror is a Warning, not exit 12.

### 8.4 Quick check

From `m4-telemetry` (spec 11 §3.6; it guards signing, and nothing is signed before), at daemon startup
and after every unseal, the daemon verifies, for each chain, the segment from the latest signed
checkpoint to the head, runs step 7 of §8.2 against ClickHouse and the mirror when they are reachable, and (after
unseal) runs the key check of §7.2. A failure appends `audit.verification_failed` and suspends signing. `daromadar
doctor` shows the result.

### 8.5 What is and is not detected

ADV-04a and ADV-04b are spec 14's adversaries: a database writer, and a database writer who can also delete or replace
files in `<data>/checkpoints/`.

| attack / fault | detected? |
|---|---|
| Edit any header field or payload of an entry at or below the anchor | yes: hash mismatch, or, if the attacker recomputed the whole suffix, `CHECKPOINT_HASH_MISMATCH` |
| Delete or insert an entry in the middle | yes: `SEQ_GAP`/`PREV_HASH_MISMATCH` (or a checkpoint mismatch after a full recompute) |
| Truncate the chain below the latest checkpoint | yes: `CHECKPOINT_BEYOND_HEAD` |
| Swap a payload for another one | yes: `PAYLOAD_HASH_MISMATCH` |
| Blank a payload while pretending it was purged | yes, unless the attacker also appends a matching purge event at the tail. That is a tail append, covered by the tail rows below |
| Edit a payload after a genuine purge | yes: `PURGED_PAYLOAD_MISMATCH` (the stored payload no longer hashes to the newest record's `redacted_payload_hash`), unless the attacker appends a new purge record at the tail (tail rows below) |
| Forge a checkpoint or signature without the key | yes: `CHECKPOINT_BAD_SIGNATURE` |
| ADV-04b deletes the newest local checkpoint lines (and DB rows) | yes when ClickHouse or the mirror is reachable: `CHECKPOINT_EXTERNAL_AHEAD`; otherwise only `EXTERNAL_UNAVAILABLE` |
| ADV-04b replaces `keys.jsonl` with its own key and re-signs a rewritten history | yes with `--trust-key`/`--keys` from an external copy (`CHECKPOINT_KEY_UNKNOWN`), or when the ClickHouse copy or mirror carries the real key (`KEY_EXTERNAL_MISMATCH`, `CHECKPOINT_EXTERNAL_MISMATCH`); the daemon detects it at the next unseal (`KEY_FILE_MISMATCH`, §7.2). **No** when verify trusts only the local file and no external copy is reachable |
| ADV-04b rewrites unsigned checkpoints together with the DB tail while the daemon runs sealed | yes at unseal: the held digest differs (`process_memory` basis, §7.5) |
| ADV-04b rewrites unsigned checkpoints from an earlier daemon process | not signed (`UNSIGNED_UNVERIFIABLE`) unless the ClickHouse copy or mirror confirms the digest; a mismatch there is `CHECKPOINT_EXTERNAL_MISMATCH` |
| ADV-04a injects an `audit_checkpoints` outbox row with a forged digest | yes: two ClickHouse rows for one `checkpoint_no` with different digests (`CHECKPOINT_EXTERNAL_MISMATCH`); the ClickHouse table never replaces rows (§14.2) |
| Append forged events at the tail while the daemon runs | at the daemon's next append (`audit.head_mismatch`, §6.4); `Effect` tools are then held until the owner acknowledges |
| Rewrite or truncate the unanchored tail while the daemon is stopped | **no** (reported as the tail length only); the next checkpoint the daemon signs then anchors the rewritten tail (§7.5 residual) |
| Roll back PostgreSQL AND the checkpoint file together to an older consistent state | yes when the ClickHouse copy or a mirror holds newer checkpoints (`CHECKPOINT_EXTERNAL_AHEAD`); **no** when neither is reachable |
| Attacker who holds the vault master key (can derive the signing seed) and DB write access | **no**: they can re-sign a rewritten history; external copies still expose a changed digest for an already exported checkpoint |
| Events the daemon never wrote (compromised daemon, crash before commit) | **no** |
| `tx`-class transitions without an audit event | not possible through `ControlStore`; direct SQL by `daromadar_owner` is out of model |
| ADV-04a or ADV-04b rolls back PostgreSQL and appends a forged `audit.restore_accepted` to hide it | yes: the acceptance counts only when the jump checkpoint after it is signed with a trusted key (§8.6), which needs the vault key; otherwise the superseded rows stay `CHECKPOINT_EXTERNAL_AHEAD` |
| History written before signing exists (checkpoints created before `m4-telemetry`, spec 11 §3.4): ADV-04a rewrites it consistently | yes through the newest unsigned checkpoint (`CHECKPOINT_HASH_MISMATCH`); entries after it are reported as `db_only_tail` only |
| The same history: ADV-04b rewrites it together with `<data>/checkpoints/` | **no**, also not after signing arrives: those checkpoints are never signed (§7.5), and the first signed checkpoint anchors the chain as it is then |

### 8.6 Accepting a legitimate PostgreSQL restore

`daromadar restore` of an older dump with the default `--keep-current-checkpoints` (spec 10 §10.3 step 5) leaves
the local checkpoint file, the mirror and the ClickHouse copy holding checkpoints newer than the restored database.
`audit verify` then reports `CHECKPOINT_BEYOND_HEAD` and `CHECKPOINT_EXTERNAL_AHEAD` (exit 9), the §8.4 quick check
suspends signing, and new checkpoints would reuse numbers the external copies already hold. That is the intended
rollback signal (§8.2). The owner who made the restore accepts it per chain with:

```
daromadar audit acknowledge --restore (--workspace <id> | --all)
```

The command is the daemon API's `POST /api/v1/audit/acknowledge` with `{"restore": true, "workspace_id": …}`
(spec 09 §9.3.7 lists `--restore` with `--workspace <id>` or `--all` beside the `--workspace`/`--seq` form; owner
re-authentication, spec 09 §3.6). It needs an unsealed vault, because it ends with a signed checkpoint: sealed →
`VAULT_SEALED` (exit 8); nothing superseded → `CONFLICT` (exit 6); another Error finding → `VERIFY_FAILED` (exit 9).
Spec 10 §10.3 step 5's order is therefore `vault unseal --accept-rollback` (spec 04) first, then
`daromadar audit acknowledge --restore --all`. Per chain the daemon:

1. Takes `N` = the restored `audit_chains.last_checkpoint_no` and `M` = the largest `checkpoint_no` in the file, the
   mirror and the ClickHouse copy (all rows). `M ≤ N`: nothing to accept, `CONFLICT` (exit 6).
2. Runs the verifier (§8.2). The restored chain must verify through its head (steps 1–5 clean), and every checkpoint
   numbered `≤ N` must agree across file, DB, mirror and ClickHouse with valid signatures. The only Error findings
   allowed are those about checkpoints `N+1 ..= M` (`CHECKPOINT_BEYOND_HEAD`, `CHECKPOINT_HASH_MISMATCH`,
   `CHECKPOINT_EXTERNAL_AHEAD`). Any other Error → refused with `VERIFY_FAILED` (exit 9) and nothing changes.
3. Archives the superseded lines: the file lines numbered `N+1 ..= M` are appended to
   `<data>/checkpoints/audit/superseded/<workspace_id>.jsonl` (0600, `fsync`), then the main file is rewritten
   without them (temp file, rename, directory fsync); the same in the mirror. ClickHouse rows stay, since no user
   may delete them (§16.3). `CheckpointFileStore` gains `supersede(ws, from_no, to_no) -> io::Result<()>` for this.
4. In one PG transaction appends `audit.restore_accepted` (§4.11; header actor = the owner) and sets
   `audit_chains.last_checkpoint_no = M` and `last_checkpoint_at_ms = coalesce(last_checkpoint_at_ms, <store clock
   now>)`, leaving `last_checkpoint_seq` unchanged (so the column stays non-NULL whenever `last_checkpoint_no > 0`,
   §5.4, also when `N = 0`).
5. Creates checkpoint `M+1` at once (§7.4) from the tracker head, which now includes the acceptance event, with
   `prev_digest = digest(N)` (the last checkpoint the restored database holds, not `M`), and signs it immediately
   (basis `process_memory`). `digest(0) := audit_chains.genesis_hash`: when the restored database holds no
   checkpoint (`N = 0`), checkpoint `M+1` has `prev_digest = genesis_hash`. The `audit.verification_failed`
   suspension of that chain ends and signing resumes.

Verifier rules for an accepted restore (they amend §8.2 steps 6 and 7). An `audit.restore_accepted` with
`kept_checkpoint_no = N` and `superseded_to_no = M` is **valid** when checkpoint `M+1` exists, has
`prev_digest = digest(N)` (with `digest(0) := audit_chains.genesis_hash`, so an acceptance with
`kept_checkpoint_no = 0` is valid only when checkpoint `M+1`'s `prev_digest` equals the chain's `genesis_hash`), is
signed with a key in K, and anchors a seq at or after the acceptance event. A valid
acceptance makes the jump `N → M+1` contiguous, and external rows numbered `N+1 ..= M` are not compared with the
chain: they are counted under the Warning `SUPERSEDED_BY_RESTORE` (range and count in `detail`) and, when the
`superseded/` archive is readable, compared with its lines (`CHECKPOINT_EXTERNAL_MISMATCH` on a difference). An
acceptance that is not valid grants nothing: the jump is `CHECKPOINT_CHAIN_BROKEN` and the rows stay
`CHECKPOINT_EXTERNAL_AHEAD`. Several restores give several disjoint ranges.

The archive keeps the evidence of the history that was rolled back; nothing deletes it (§18).

## 9. Purge procedure for leaked data

The vault scrubber is defence in depth (spec 04), so a value can still leak: a secret shorter than 8 bytes, a
transformed encoding, or a value the model obtained some other way. Purge removes the value from stored data and
keeps the chain verifiable.

### 9.1 Audit payload purge (primitive)

`AuditLog::purge_payload(ws, target_seq, redacted: serde_json::Value, reason, scan_id, by)` runs in one transaction:
0. Idempotency: if an `audit.payload_purged` record with the same `(target_seq, scan_id)` already exists (scan_id
   `Some`), return its receipt and change nothing.
1. Lock the payload row. Recompute `payload_hash(event_type, payload_version, current payload)`. If the payload is
   not yet purged (`purge_seq IS NULL`), compare it with `audit_events.payload_hash`; otherwise compare it with the
   `redacted_payload_hash` of the latest record (the one at `purge_seq`). A difference is refused with
   `AuditError::PayloadAlreadyTampered`, because a tampered row must not be laundered.
2. Append `audit.payload_purged { target_seq, target_payload_hash, prior_purge_seq, redacted_payload_hash, reason,
   scan_id }`, which gets seq `p`. `target_payload_hash` is always the original `audit_events.payload_hash`;
   `prior_purge_seq` is the current `purge_seq` (absent on the first purge); `redacted_payload_hash =
   payload_hash(event_type, payload_version, redacted)`.
3. Set `payload = redacted`, `purged_at_ms = now`, `purge_seq = p` (the newest record), `purge_reason = reason`,
   `purged_by_actor_id = by` (the five columns together, which the guard trigger requires, §5.4). The redacted
   payload is the current JSON with every matched location replaced as §9.2 step 4 states, and `"_purged": true`
   added. It stays JSONB and is never NULL.

A payload may be purged again by a later scan (a second leaked value, or a pattern form the first scan missed): the
new record names the previous one through `prior_purge_seq`, so the records of one entry form a chain that ends at
the entry itself. The hash chain is untouched, because `entry_hash` covers `payload_hash`, not the payload. The
verifier accepts the redacted payload through the purge records (§8.2 step 4).

### 9.2 Leak purge (orchestrated by the daemon, via spec 09 commands)

```
daromadar audit purge-scan (--handle vault://ns/key | --value-from-prompt) [--workspace <id>|--all]
daromadar audit purge --scan <scan_id> --reason leaked_secret|personal_data|operator [--yes]
daromadar audit purge --physical --scan <scan_id>      # pending owner step of step 4 (pg graph store only)
```

1. **Scan before rotating.** `--handle` reads the CURRENT version of the secret inside the vault (unsealed
   required). Rotation destroys old DEKs (spec 04), so after rotation the value is gone and `--value-from-prompt` is
   the only route. It reads the value from a no-echo prompt and never from argv or env.
2. The daemon builds a one-off matcher with the tijori-core scrubber pattern forms (raw, base64 standard and URL-safe
   in all alignments, percent-encoded, JSON-escaped; brief §9). Patterns live only for the scan and are zeroized
   after it. The daemon then scans, in PostgreSQL: `audit_payloads.payload`, `messages`, `tool_calls`
   (arguments/results), `notifications` (body), `memory_notes`, `telemetry_outbox.row`, `artifacts` (files under `<data>/artifacts`), and
   silsila fact literals and provenance attribute values through spec 15's memory scan hook. It never sends the value
   to ClickHouse. Sending it would put it into ClickHouse's query log.
   JSONB columns (`audit_payloads.payload`, `tool_calls.args`/`result`, `telemetry_outbox.row`) are scanned per
   decoded string leaf and per object key, not over `payload::text`, so offsets refer to the decoded string and JSON
   escaping cannot split a match. Non-string leaves (numbers, booleans) are scanned in their JSON text form. The scan
   records each match as a value-free location:
   ```rust
   pub struct MatchLocation {
       pub table: ScanTable,                    // audit_payloads | messages | tool_calls | notifications | memory_notes | outbox | artifacts | memory_facts
       pub key: RowKey,                         // primary key (for artifacts the artifact id; for memory the MemId)
       pub column: &'static str,
       pub json_path: Option<Vec<PathSeg>>,     // Some for JSONB columns: the leaf or key that matched
       pub ranges: Vec<(u32, u32)>,             // byte offsets [start, end) from tijori LeakMatch (spec 04 §12.8)
       pub content_sha256: [u8; 32],            // SHA-256 of the scanned column value (canonical JSON for JSONB) or file
   }
   pub enum PathSeg { Member(u32), Element(u32), MemberKey(u32) }
   // Member(i): the value of the i-th member in UTF-8 byte order of keys; Element(i): array index;
   // MemberKey(i): the key string of the i-th member itself (last segment only). Keys are addressed by ordinal,
   // never by name, so a path never holds a matched key.
   ```
   `ranges` are byte offsets into the decoded string (JSONB), or into the column text or the file bytes. A match in a
   non-string leaf is recorded with `ranges` covering the leaf; it is applied by replacing the whole leaf with the
   string `"[purged]"`.
3. The scan result is `scan_id` plus these locations and counts per table. It contains no values. It is held in
   daemon memory only, for 1 hour. The API returns only `{table, key, column}` per location (spec 09 unchanged).
4. `purge` applies the result. Every location is applied with compare-and-swap: under the row lock (or, for an
   artifact, with the file opened for rewrite), the daemon recomputes `content_sha256` of the current value. If it
   differs from the scanned one, nothing is written for that location, it is counted in `counts.stale`, and the purge
   output tells the owner to run `daromadar audit purge-scan` again. Otherwise each range is replaced with `[purged]`
   (string leaves, object keys, column text and text files; a redacted object key that becomes equal to a sibling key
   gets the suffix `#<ordinal>`), and non-string leaves are replaced whole as step 2 states:
   - audit payloads → §9.1 per row (the redacted JSON is built from the locations of that row);
   - control-plane rows → `ControlStore::redact_matches(scan_id, rows)` (spec 13; `messages` content, `tool_calls`
     arguments/results, `notifications` body), with one entry per row carrying its `MatchLocation`s: the ranges are
     replaced with `[purged]` under the same compare-and-swap, the row keeps a `redacted_at_ms` marker, and each row
     writes `data.redacted`. `memory_notes` rows are never substring-redacted;
     a matched note is purged whole by `MemoryService::purge` below and writes `memory.purged` (spec 15 §9.3);
   - memory → `MemoryService::purge(ticket, mem_id)` (spec 15 §9) per matched item. For facts it calls silsila's
     one host redaction API, `Space::redact_version(&self, version: FactVersionId, ticket: RedactTicket) ->
     Result<RedactResult, SilsilaError>` (spec 03 §4.8; marker and reason travel in `RedactTicket { id, reason,
     marker }`, which spec 15 builds from the purge ticket). It replaces the WHOLE literal object, the
     `provenance.source_id` and the provenance attribute values with the marker, in every version with the same
     object (`Expand::SameObject`), and appends a redaction revision, keeping identity and intervals. Each item
     writes `memory.purged`. Purge reports `audit.leak_purge_completed` only after spec 15 §9.3's index fence and
     dependent-document regeneration have finished for every generation that has a `VectorStore` collection or
     lexical partition;
   - physical removal of the redacted graph bytes, after the memory purges and only when at least one fact was
     redacted. A redaction overwrites values in place, so without this step the old bytes stay in freed redb pages
     or in dead PostgreSQL row versions (spec 03 §9.3, §10.3):
     - `memory.graph_store = "redb"`: the daemon, which holds the redb file open, calls
       `RedbGraphStore::compact()` (spec 03 §10.3) on the workspace's graph store.
     - `memory.graph_store = "pg"`: `silsila_pg::rewrite_redacted_tables(&owner_pool)` (spec 03 §9.3:
       `VACUUM (FULL)` of `silsila.fact_versions` and `silsila.nodes`; it needs `daromadar_owner` and takes an
       exclusive lock on each table while it runs, so graph appends and loads wait). The daemon opens a one-off
       owner pool (one connection, closed afterwards) from `db.owner_url` + `db.owner_password_file`, the same
       credentials the migration orchestrator uses (spec 13 §3.4, spec 10), when both are configured and readable.
       Otherwise the step is reported as pending (`physical_removal = pending_owner` in
       `audit.leak_purge_completed`, and in the purge output) and the owner completes it with
       `daromadar audit purge --physical --scan <scan_id>`. That command needs the daemon running (it checks the
       API first; exit 3 otherwise), connects in the CLI process as `daromadar_owner` through `db.owner_url` (the
       password from `db.owner_password_file`, or a no-echo prompt), as `db migrate` does, calls the same function,
       and then asks the daemon (`POST /api/v1/audit/purge`, `{scan_id, physical_done: true}`, re-auth) to append
       `audit.leak_purge_completed { scan_id, physical_removal: rewritten_pg }`. The daemon accepts a `scan_id`
       whose latest `audit.leak_purge_completed` says `pending_owner` (read from the chain, so it survives a restart
       and the 1-hour scan lifetime). Spec 09 §9.3.7 lists the flag (`audit purge --physical --scan <scan_id>`, run
       in the CLI process through `daromadar_daemon::offline`, then `POST /api/v1/audit/purge` with
       `physical_done: true`; exit 3 when the daemon is unreachable) and counts it among its offline-backed commands
       (spec 09 §1).
     The daemon's normal `daromadar_app` pool cannot run `VACUUM (FULL)` (it does not own the tables), which is why
     the pg case needs the owner role;
   - artifacts → the file is rewritten with replacements, or deleted when it is binary (spec 13 artifact store);
   - outbox → pending rows that match are deleted;
   - ClickHouse → for every `run_id` with a match, `DELETE FROM default.otel_traces WHERE TraceId = '<run trace
     hex>'` and the same for `default.otel_logs`, as `daromadar_writer` (the only user granted `ALTER DELETE` on
     those two tables, §16.3). Typed analytics tables hold no free text (§14), so they need nothing. **Probe:** lightweight `DELETE FROM` is supported on the pinned ClickHouse and removes the rows from
     `SELECT` results immediately;
   - finally `audit.leak_purge_completed` with counts (including `stale`) and `physical_removal`. A later scan may
     match rows that an earlier purge already redacted; they are purged again (§9.1).
5. Rotate the secret (spec 04) if that has not been done already.
6. Backups: PostgreSQL dumps and ClickHouse backups taken before the purge still contain the value. `daromadar
   audit purge` prints the backup directory listing older than the purge (spec 10 backup layout). The owner must
   delete or re-create those backups. The tool never deletes backups itself.

## 10. `AuditLog` trait, `MemAuditLog`, contract macro

```rust
#[async_trait::async_trait]            // object-safe: held as Arc<dyn AuditLog>
pub trait AuditLog: Send + Sync + 'static {
    /// Standalone append (`before` / `after` classes and tests). `tx` events go through ControlStore.
    async fn append(&self, target: AuditTarget, events: Vec<NewAuditEvent>) -> Result<Vec<AuditReceipt>, AuditError>;
    async fn ensure_chain(&self, ws: WorkspaceId) -> Result<ChainHead, AuditError>;
    async fn head(&self, ws: WorkspaceId) -> Result<ChainHead, AuditError>;
    async fn chain(&self, ws: WorkspaceId) -> Result<ChainInfo, AuditError>;          // genesis, created_at, last cp
    async fn read_range(&self, ws: WorkspaceId, from_seq: u64, limit: u32) -> Result<Vec<StoredEntry>, AuditError>;
    async fn put_checkpoint(&self, cp: &Checkpoint) -> Result<AuditReceipt, AuditError>; // idempotent on (chain, no)
    async fn set_checkpoint_signature(&self, chain_id: Uuid, no: u64, sig: &CheckpointSig) -> Result<AuditReceipt, AuditError>;
    async fn checkpoints(&self, ws: WorkspaceId, from_no: u64) -> Result<Vec<Checkpoint>, AuditError>;
    async fn purge_payload(&self, ws: WorkspaceId, target_seq: u64, redacted: serde_json::Value,
                           reason: PurgeReason, scan_id: Option<Uuid>, by: ActorId) -> Result<AuditReceipt, AuditError>;
    async fn workspaces(&self) -> Result<Vec<WorkspaceId>, AuditError>;
}

pub struct AuditReceipt { pub chain_id: Uuid, pub seq: u64, pub entry_hash: [u8; 32], pub recorded_at_ms: i64 }
pub struct StoredEntry { pub header: SealedEntryHeader, pub payload_version: u16, pub payload: serde_json::Value,
                         pub purged_at_ms: Option<i64>, pub purge_seq: Option<u64>,
                         pub purge_reason: Option<PurgeReason>, pub purged_by_actor_id: Option<ActorId> }

#[derive(thiserror::Error, Debug)]
pub enum AuditError {
    #[error("chain not found for workspace {0}")] ChainNotFound(WorkspaceId),
    #[error("payload not canonical: {0}")] PayloadNotCanonical(&'static str),
    #[error("payload too large: {0} bytes")] PayloadTooLarge(usize),
    #[error("payload already tampered at seq {0}")] PayloadAlreadyTampered(u64),
    #[error("checkpoint conflict at {chain_id}/{no}")] CheckpointConflict { chain_id: Uuid, no: u64 },
    #[error("signature error")] Signature,
    #[error("effect marker refused: audit integrity hold")] IntegrityHold,   // §6.4 rule 3; store → StaleState
    #[error("storage: {0}")] Storage(String),     // adapter message; never contains payload content
}
```

`MemAuditLog::new(clock: Arc<dyn Clock>, ids: Arc<dyn IdGen>)` implements the trait. It also exposes
`pub fn tamper(&self) -> MemTamper<'_>`, compiled only under `#[cfg(any(test, feature = "test-util"))]`. The handle
can edit, delete or truncate rows, which the verifier tests need.

`daromadar_audit::assert_audit_log_contract!($make_env)` (or `($make_env, runner = <path>)`) expands to a test module
`audit_log_contract` with one `#[test]` per case. `$make_env` is evaluated and awaited once per case, so each case gets
its own environment and its own log; its output is an `Option<E>` with `E: AuditLogContractEnv`, and `None` skips the
case (for example when the integration database is not configured). A PostgreSQL store needs more than a log and a
clock (a `workspaces` row for its foreign keys, a direct row edit), so the environment is a trait. The optional
`runner` names a `daromadar_audit::contract::Runner`, a `fn(CaseFuture<'_>)` that drives one case to completion. The
default, `daromadar_audit::contract::default_runner`, is a minimal executor without an I/O reactor, enough for
`MemAuditLog`; a PostgreSQL environment passes one that builds a tokio runtime. The macro, the trait and the cases
are compiled under `cfg(test)` and feature `test-util` (spec 00 §3.4).

```rust
// daromadar_audit::contract
pub type CaseFuture<'a> = Pin<Box<dyn Future<Output = ()> + 'a>>;
pub type Runner = fn(CaseFuture<'_>);

#[async_trait::async_trait]
pub trait AuditLogContractEnv: Send + Sync {
    /// The log under test, fresh for every case; it sees only the chains its own case creates.
    fn log(&self) -> Arc<dyn AuditLog>;
    /// A fresh workspace the log may create a chain for (PostgreSQL inserts the `workspaces` row).
    async fn workspace(&self) -> WorkspaceId;
    /// The next appends to `ws` read a clock `by_ms` earlier than the chain head's `recorded_at_ms` (case 5): the
    /// clock moves back, or, where the log reads the database clock, the stored `head_recorded_at_ms` moves forward.
    async fn clock_behind_head(&self, ws: WorkspaceId, by_ms: u64);
    /// Replaces the stored payload of entry `seq` of `ws` directly, keeping every hash and purge column, as a
    /// database writer would (case 9; spec 14 ADV-04a).
    async fn tamper_payload(&self, ws: WorkspaceId, seq: u64, payload: serde_json::Value);
}
```

Cases:

1. `ensure_chain` is idempotent; seq 1 is `audit.chain_created`; genesis recomputes.
2. A batch append gets consecutive seqs, and receipts match `read_range`.
3. 32 concurrent appenders × 50 events give a gapless sequence with a valid chain. This case is generated in the
   submodule `slow` of the test module (spec 11 §5.1): it took about 140 ms on `MemAuditLog` in a debug build on the
   dev machine, over the fast tier's 100 ms per test.
4. `AllWorkspaces` appends one copy per chain, and each copy verifies.
5. `recorded_at_ms` stays monotonic when the clock goes backwards.
6. A float in a payload is rejected; key order in a payload does not change the hash.
7. `put_checkpoint` is idempotent, and a different checkpoint with the same `no` returns `CheckpointConflict`; an
   unsigned checkpoint (all four signature fields `None`) is stored.
8. `set_checkpoint_signature` sets the signature fields once and appends `audit.checkpoint_signed`; a second call
   with a different signature returns `CheckpointConflict`; the digest, seq and entry hash never change.
9. `purge_payload` makes verify pass with `purged_payloads == 1` and sets all five purge columns; the stored payload
   is the redacted JSON, not NULL; purging a tampered payload gives `PayloadAlreadyTampered`; a second purge of the
   same seq with a different `scan_id` succeeds, its record carries `prior_purge_seq` = the first record's seq, and
   verify passes with two records; a repeat with the same `(target_seq, scan_id)` returns the existing receipt and
   appends nothing; a purged payload modified afterwards gives `PURGED_PAYLOAD_MISMATCH` on verify and
   `PayloadAlreadyTampered` on the next purge.
10. `read_range` paginates at boundaries.
11. JSONB round-trip: every catalog variant (fixture per type) re-hashes identically after `read_range`.

The macro runs against `MemAuditLog` in the fast tier (case 3 in the slow tier) and against `PgAuditLog` in
`daromadar-store-pg`'s integration tier, which runs every case, case 3 included.

By milestone (spec 11 §3.6): no code signs a checkpoint before `m4-telemetry` (§7), so at M2
`set_checkpoint_signature` takes no signing basis, while `audit.checkpoint_signed` (§4.11) requires `basis`.
`m4-telemetry` adds the basis (§7.5) as an argument of the method, as a spec 11 §4 W5 change: the trait, every
implementation and case 8 in one branch. Until then `MemAuditLog` records `basis = process_memory`, and so does
`PgAuditLog`; only tests call the method, and no daemon path does.

## 11. OTel tracing setup (`daromadar-otel::setup`)

```rust
pub struct TelemetryConfig {
    pub enabled: bool,                            // telemetry.enabled
    pub otlp_endpoint: String,                    // telemetry.otlp_endpoint, "http://127.0.0.1:4318"
    pub bearer_token: zeroize::Zeroizing<String>, // read from telemetry.otlp_token_file; sent as `authorization: Bearer …`
    pub export_timeout_ms: u64,                   // 10_000
    pub max_queue_size: usize,                    // 4096
    pub max_export_batch_size: usize,             // 512
    pub scheduled_delay_ms: u64,                  // 5_000
    pub export_logs: bool,                        // true
    pub log_level: tracing::Level,                // INFO
    pub capture_content: ContentCapture,          // telemetry.capture_content = "no_content" (default) | "event_only"
}
#[serde(rename_all = "snake_case")]
pub enum ContentCapture { NoContent, EventOnly }   // modelled on OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT values
pub struct ResourceInfo { pub service_version: &'static str, pub instance_id: Uuid /* <data>/instance-id */ }

pub struct TelemetryGuard { tracer: opentelemetry_sdk::trace::SdkTracerProvider,
                            logger: Option<opentelemetry_sdk::logs::SdkLoggerProvider> }

pub fn init(cfg: &TelemetryConfig, res: &ResourceInfo) -> Result<(TelemetryGuard, Arc<dyn Telemetry>), OtelError>;
impl TelemetryGuard {
    /// Called by daromadar-daemon on SIGTERM/SIGINT after the run loop has drained.
    pub async fn shutdown(self, timeout: Duration) -> Result<(), OtelError>;
}
```

- Exporter: `opentelemetry_otlp::SpanExporter::builder().with_http().with_protocol(Protocol::HttpBinary)
  .with_endpoint("<otlp_endpoint>/v1/traces").with_timeout(..).with_headers(..)`, and the same for `LogExporter`
  (`/v1/logs`). The headers map holds `authorization: Bearer <token>`, which the collector's `bearertokenauth`
  extension checks (§16.2) [research: clickstack Q2b]. It is wrapped in a `BatchSpanProcessor` / `BatchLogProcessor` with the queue and batch sizes above.
  **Probe:** builder method names and the full-URL endpoint convention against the pinned 0.33 crate (a compile
  test plus an integration test that sees one span arrive in the collector).
- Resource: `service.name` (`telemetry.service_name`, default `"daromadar"`), `service.version`, `service.instance.id`,
  plus `daromadar.semconv_genai = "0.1.0"`. The three `service.*` keys are own constants in
  `daromadar_otel::semconv::resource` (`SERVICE_NAME = "service.name"`, `SERVICE_VERSION = "service.version"`,
  `SERVICE_INSTANCE_ID = "service.instance.id"`); `opentelemetry-semantic-conventions` is not a dependency (§1).
- Sampler: always on (single user, low volume); `telemetry.sample_ratio` must be `1.0` in v1. No metrics provider.
- `tracing` integration: `tracing_subscriber::registry()` with (a) the local file/stderr fmt layer (spec 10 log
  paths), (b) `tracing_opentelemetry::layer()` for diagnostic spans at `log_level`, and (c)
  `opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge` when `export_logs`. Log records reach
  `otel_logs`. A `tracing` filter drops `opentelemetry*`, `reqwest` and `hyper` targets from the OTLP bridge, so
  export errors cannot feed back into the exporter.
- Shutdown: `shutdown()` runs `force_flush()` and then `shutdown_with_timeout(timeout)` for both providers inside
  `tokio::task::spawn_blocking`. A blocking client must not block a runtime worker [research: clickstack Q4d]. The
  global shutdown helper no longer exists, so the guard keeps the provider handles [research: clickstack Q4d]. Order
  on SIGTERM (spec 10 daemon section): stop accepting work, write final checkpoints (§7.3), flush the outbox
  consumer's in-flight batch, then `TelemetryGuard::shutdown(5 s)`. Spans still queued after the timeout are lost by
  design. The SDK reports success even when the final export failed until #3793 ships [research: clickstack Q4d], so
  the daemon does not treat the result as proof of delivery.
- `enabled = false`, a missing or unreadable `otlp_token_file`, or any other init failure: `NoopTelemetry` is
  installed, a warning is logged, and the daemon continues (`daromadar doctor` reports it). The token is never logged
  and never placed in a span or resource attribute.
- Collector down: the exporter fails, batches are dropped, and the SDK internal log is rate-limited by the filter
  above. Nothing else happens.

By milestone (spec 11 §3.4). At M2 `daromadar-otel::setup` builds only layer (a) of the `tracing` integration: the
JSON log file in the log directory, written through the daemon's size-based writer (spec 10 §12), and the human
stderr layer, both at `log.level` (spec 10 §9.2 `[log]`, overridden by `DAROMADAR_LOG`). There is no exporter, no
`tracing_opentelemetry` layer and no log bridge, so the crate needs only `tracing` and `tracing-subscriber` of the
dependencies in §1 until then. The `[telemetry]` keys of §19 parse and validate but have no effect. `init` returns
only the guard; the `Telemetry` handle of §12, `NoopTelemetry` and the OTel family arrive with `m4-telemetry`, whose
only caller of `init` is the daemon. The guard holds no provider (its private provider fields arrive with
`m4-telemetry`), so `TelemetryGuard::shutdown` returns `Ok(())` at once and the SIGTERM sequence keeps its order. How
`init` receives the writer and the `[log]` settings is defined by the code that first needs it and written back
before M2 closes (spec 11 §3.4).

## 12. Span catalog

### 12.1 `Telemetry` trait (what daromadar crates call)

```rust
pub trait Telemetry: Send + Sync + 'static {
    fn start(&self, spec: SpanSpec, parent: SpanParent) -> Box<dyn ActiveSpan>;
    /// For spans whose lifetime is not a live scope (durable approval waits, run root): explicit times.
    fn record(&self, spec: SpanSpec, parent: SpanParent, start_ms: i64, end_ms: i64, status: SpanStatus);
    fn content_event(&self, ev: ContentEvent, parent: SpanParent);   // no-op unless ContentCapture::EventOnly
}
pub trait ActiveSpan: Send {
    fn set(&mut self, attrs: Vec<Attr>);
    fn context(&self) -> TraceContext;                 // daromadar-types
    fn end(self: Box<Self>, status: SpanStatus);
}
pub struct SpanSpec { pub name: String, pub kind: SpanKind /* Internal|Client|Server */, pub attrs: Vec<Attr> }
pub enum SpanParent { Run(RunId), Context(TraceContext), None }
pub struct Attr { pub key: &'static str, pub value: AttrValue }
pub enum AttrValue { Str(String), I64(i64), Bool(bool), StrArray(Vec<String>) }
pub enum SpanStatus { Ok, Error { class: &'static str } }     // class only; never an error message with content
```

Implementations: `OtelTelemetry`, which uses the `opentelemetry` tracer API directly (`span_builder(..)
.with_kind(..).with_attributes(..).with_start_time(..)`, parent through `Context::with_remote_span_context`);
`NoopTelemetry`; and `RecordingTelemetry` (test-util), which records `SpanSpec`s and parents for assertions in
runtime/MCP tests.

### 12.2 Trace identity

- `trace_id = run_id` as 16 bytes, so one run gives one trace and the console links run → trace by id.
- Run root span id: the first 8 bytes of `SHA-256` of `Encoder::new("daromadar.otel.span.v1").field(1,
  Uuid(run_id)).field(2, Str("root")).finish()` (vector A11, §5.5), with the last byte
  forced to `0x01` if all bytes are zero. Children of the run use `SpanParent::Run(run_id)`, which becomes a remote
  parent context `(trace_id, root_span_id, sampled)`. The root span itself is emitted once, at run termination, with
  `record(start = run created_at, end = finished_at)`. **Probe:** the SDK honours an explicit span id from
  `SpanBuilder` (`with_span_id`). If it does not, the root span is omitted and children keep the virtual parent.
- Turn spans are kept in an in-memory map `turn_attempt_id → TraceContext`, held by spec 12's `AttemptRegistry`.
  The runtime's `ToolDispatcher` implementation looks up the parent of S4 `execute_tool` there, by the turn attempt
  that the per-turn bearer token (MCP) or the in-process API tool loop identifies. `daromadar-mcp` does not do the
  lookup: under spec 00 rule R12 and resolution A1 it depends on `daromadar-types` only for dispatch, so it passes
  the authenticated attempt to the dispatcher. Its own S13 span gets S2 as parent only through a `TraceContext`
  value (a `daromadar-types` type) handed to it with the authenticated attempt; without one, S13 has no parent.
  Vendor CLIs do not propagate trace context.

### 12.3 Catalog

| # | name | kind | parent | lifetime | attributes (GenAI constant → value; `daromadar.*` custom) |
|---|---|---|---|---|---|
| S0 | `invoke_agent {agent}` (run root) | Internal | none | recorded at run end | `gen_ai.operation.name=invoke_agent`, `gen_ai.agent.name` (skill name or `daromadar`), `gen_ai.conversation.id=run_id`, `daromadar.workspace.id`, `daromadar.run.id`, `daromadar.trigger.origin`, `daromadar.run.status`. No `gen_ai.agent.id`/`.version` and no cache-token attributes on this span; v0.1.0 removed them from internal agent spans [research: clickstack "Gaps the skeptic found"] |
| S1 | `daromadar.run.segment` | Internal | S0 | from claim of the workflow to park/finish | `daromadar.run.id`, `daromadar.run.segment_no`, `daromadar.run.park_reason` (status at park) |
| S2 | `daromadar.turn` | Internal | S1 | turn attempt | `daromadar.turn.id`, `daromadar.turn.no`, `daromadar.turn.attempt`, `daromadar.provider.id`, `daromadar.turn.outcome`, `daromadar.turn.receipts_injected` |
| S3 | `chat {model}` | Client | S2 | CLI: subprocess lifetime (one per turn attempt); API: one per model HTTP request | `gen_ai.operation.name=chat`, `gen_ai.provider.name` (§13.2), `gen_ai.request.model`, `gen_ai.response.model?`, `gen_ai.response.id?`, `gen_ai.conversation.id=run_id`, `gen_ai.usage.*` (§13.3; set only when known), `daromadar.usage.source`, `daromadar.provider.transport` (`cli\|api`), `daromadar.provider.version`, `daromadar.turn.compacted`, `daromadar.ratelimit.status?`, `daromadar.ratelimit.utilization_permille?` |
| S4 | `execute_tool {tool}` | Internal | S2 (by turn attempt; looked up by the runtime dispatcher, §12.2) | dispatch pipeline from step 2 to return | `gen_ai.operation.name=execute_tool`, `gen_ai.tool.name`, `gen_ai.tool.call.id` (= `call_id`), `daromadar.tool.class`, `daromadar.tool.call_digest`, `daromadar.policy.verdict`, `daromadar.policy.rule_ids` (array), `daromadar.tool.status`, `daromadar.tool.result_chars`, `daromadar.run.taint` |
| S5 | `daromadar.policy.evaluate` | Internal | S4 (or the egress span) | one evaluation | `daromadar.policy.action`, `daromadar.policy.verdict`, `daromadar.policy.rule_ids` (array), `daromadar.policy.obligations` (kinds array), `daromadar.policy.grants` (discharging grant ids, array), `daromadar.policy.hash` (hex), `daromadar.policy.version_id`, `daromadar.policy.deny_reason?` |
| S6 | `daromadar.approval.wait_inline` | Internal | S4 | inline wait ≤ `approval.inline_wait` | `daromadar.approval.id`, `daromadar.approval.outcome` (`decided\|timed_out`) |
| S7 | `daromadar.approval.wait` | Internal | S0 (`Run`) | recorded at decision/expiry, start = approval created | `daromadar.approval.id`, `daromadar.approval.decision`, `daromadar.approval.wait_ms` |
| S8 | `daromadar.egress.request` | Client | S4 when attributable to a call, else `Run`, else none | one proxied CONNECT or HTTP request | `server.address`, `server.port`, `http.request.method?`, `daromadar.egress.verdict`, `daromadar.egress.deny_reason?`, `daromadar.egress.bytes_up`, `daromadar.egress.bytes_down`. **Probe:** core semconv names `server.address`, `server.port`, `http.request.method` against semantic-conventions v1.45.0 |
| S9 | `daromadar.tool.handler` | Internal | S4 | handler execution (Effect: after the `executing` marker commits) | `daromadar.tool.exec_ms`, `daromadar.sandbox.container_ref?` |
| S10 | `daromadar.memory.recall` | Internal | S9 | recall | `daromadar.memory.view`, `daromadar.memory.channel`, `daromadar.memory.candidates`, `daromadar.memory.returned`, `daromadar.memory.untrusted_items`, `daromadar.memory.est_tokens`, `daromadar.memory.budget_tokens`, `daromadar.memory.truncated` (bool) |
| S11 | `daromadar.memory.remember` | Internal | S9 | one remember | `daromadar.memory.trust`, `daromadar.memory.diverted` (bool: written to quarantine) |
| S12 | `daromadar.memory.index_batch` | Internal | none (background indexing job, spec 15) | one worker batch | `daromadar.memory.jobs`, `daromadar.memory.failures`, `daromadar.memory.lag_ms` |
| S13 | `daromadar.mcp.request` | Server | S2 when the bearer token authenticates a turn attempt, else none | one HTTP request to `/mcp` (spec 16 §11) | `daromadar.mcp.method`, `daromadar.mcp.era`, `daromadar.mcp.protocol_version`, `http.response.status_code`, `daromadar.mcp.response_mode` (`json\|sse`), `gen_ai.tool.name?` (calls only), `daromadar.run.id?`, `daromadar.turn.no?`, `daromadar.turn.attempt?`, `daromadar.mcp.cancel_reason?`, `daromadar.mcp.reject_reason?` (`host\|origin\|auth\|auth_store\|method\|size\|batch`) |

Rules:
1. No prompt, completion, tool argument or tool result text in any attribute.
   `gen_ai.tool.call.arguments`, `gen_ai.tool.call.result`, `gen_ai.input.messages`, `gen_ai.output.messages` and
   `gen_ai.system_instructions` are never set on spans. These attributes are Opt-In in the conventions
   [research: clickstack Q3b].
2. With `ContentCapture::EventOnly`, the turn emits one log event `gen_ai.client.inference.operation.details`
   (parent S3) carrying `gen_ai.input.messages` / `gen_ai.output.messages` as structured AnyValue maps, never JSON
   strings, because v0.1.0 removed the JSON-string fallback [research: clickstack Q3a] [research: clickstack Q3c].
   The content comes from the daromadar transcript items of that turn after the tijori scrubber, truncated at
   64 KiB. The default is `NoContent` [research: clickstack Q3c].
3. Error status carries an error class code only.
4. Unknown usage values are omitted, never written as `0`.
5. Span names and attribute keys are constants in `daromadar_otel::semconv::daromadar` (custom),
   `semconv::genai` (§13.1) and `semconv::resource` (§11); no crate spells them inline. One exception: `daromadar-mcp`
   depends on `daromadar-types` only (spec 00 R12), so it keeps the S13 name and attribute keys as constants of its
   own (`daromadar_mcp::semconv`), and a fast test in `daromadar-daemon`, which sees both crates, asserts that each
   equals its `daromadar_otel::semconv::daromadar` counterpart. There are no OTel metrics in v1 (§1): counters other specs
   name (spec 16 §11 `daromadar.mcp.*`/`daromadar.tools.*`, spec 06 `daromadar.egress.events_dropped`) are
   in-process counters reported by `daromadar doctor` and the health API, or span attributes in this table. MCP
   requests rejected before authentication get an S13 span with `daromadar.mcp.reject_reason` and no parent.

## 13. GenAI attribute constants and usage normalisation

### 13.1 Constants module (pinned to `semantic-conventions-genai` v0.1.0)

The GenAI conventions moved to `open-telemetry/semantic-conventions-genai`. v0.1.0 is dated 2026-11-21, and every
attribute has "Status: Development" [research: clickstack Q3a]. All names live in one module, so a rename is one
edit.

```rust
// daromadar-otel/src/semconv/genai.rs
pub const SEMCONV_GENAI_VERSION: &str = "0.1.0";

pub const GEN_AI_PROVIDER_NAME: &str = "gen_ai.provider.name";       // replaces deprecated gen_ai.system
pub const GEN_AI_OPERATION_NAME: &str = "gen_ai.operation.name";
pub const GEN_AI_REQUEST_MODEL: &str = "gen_ai.request.model";
pub const GEN_AI_RESPONSE_MODEL: &str = "gen_ai.response.model";
pub const GEN_AI_RESPONSE_ID: &str = "gen_ai.response.id";
pub const GEN_AI_RESPONSE_FINISH_REASONS: &str = "gen_ai.response.finish_reasons";
pub const GEN_AI_REQUEST_REASONING_LEVEL: &str = "gen_ai.request.reasoning.level";
pub const GEN_AI_USAGE_INPUT_TOKENS: &str = "gen_ai.usage.input_tokens";                  // INCLUDES cache read + write
pub const GEN_AI_USAGE_OUTPUT_TOKENS: &str = "gen_ai.usage.output_tokens";                // INCLUDES reasoning
pub const GEN_AI_USAGE_CACHE_READ_INPUT_TOKENS: &str = "gen_ai.usage.cache_read.input_tokens";
pub const GEN_AI_USAGE_CACHE_WRITE_INPUT_TOKENS: &str = "gen_ai.usage.cache_write.input_tokens"; // was cache_creation
pub const GEN_AI_USAGE_REASONING_OUTPUT_TOKENS: &str = "gen_ai.usage.reasoning.output_tokens";
pub const GEN_AI_CONVERSATION_ID: &str = "gen_ai.conversation.id";
pub const GEN_AI_AGENT_ID: &str = "gen_ai.agent.id";
pub const GEN_AI_AGENT_NAME: &str = "gen_ai.agent.name";
pub const GEN_AI_AGENT_DESCRIPTION: &str = "gen_ai.agent.description";
pub const GEN_AI_AGENT_VERSION: &str = "gen_ai.agent.version";
pub const GEN_AI_TOOL_NAME: &str = "gen_ai.tool.name";
pub const GEN_AI_TOOL_TYPE: &str = "gen_ai.tool.type";
pub const GEN_AI_TOOL_DESCRIPTION: &str = "gen_ai.tool.description";
pub const GEN_AI_TOOL_CALL_ID: &str = "gen_ai.tool.call.id";
pub const GEN_AI_TOOL_CALL_ARGUMENTS: &str = "gen_ai.tool.call.arguments";   // opt-in; never set by daromadar
pub const GEN_AI_TOOL_CALL_RESULT: &str = "gen_ai.tool.call.result";         // opt-in; never set by daromadar
pub const GEN_AI_TOOL_DEFINITIONS: &str = "gen_ai.tool.definitions";
pub const GEN_AI_INPUT_MESSAGES: &str = "gen_ai.input.messages";             // opt-in; events only (EventOnly)
pub const GEN_AI_OUTPUT_MESSAGES: &str = "gen_ai.output.messages";           // opt-in; events only (EventOnly)
pub const GEN_AI_SYSTEM_INSTRUCTIONS: &str = "gen_ai.system_instructions";   // opt-in; never set

pub mod operation {
    pub const CHAT: &str = "chat";
    pub const GENERATE_CONTENT: &str = "generate_content";
    pub const EXECUTE_TOOL: &str = "execute_tool";
    pub const INVOKE_AGENT: &str = "invoke_agent";
    pub const CREATE_AGENT: &str = "create_agent";
    pub const INVOKE_WORKFLOW: &str = "invoke_workflow";
}
pub mod event {
    pub const INFERENCE_OPERATION_DETAILS: &str = "gen_ai.client.inference.operation.details";
    pub const INFERENCE_EXCEPTION: &str = "gen_ai.client.inference.exception";
}
```

Names and the "SHOULD be included in input_tokens" rule for cache tokens come from [research: clickstack Q3b]. The
`cache_write` and `provider.name` renames come from [research: clickstack Q3a] [research: clickstack Q3b]. Span name
formats follow the same finding: inference `{gen_ai.operation.name} {gen_ai.request.model}` (CLIENT), tool
`execute_tool {gen_ai.tool.name}` (INTERNAL), and agent `{gen_ai.operation.name} {gen_ai.agent.name}`.

### 13.2 `gen_ai.provider.name` values

| `ProviderId` | value | note |
|---|---|---|
| `claude`, `api:anthropic` | `anthropic` | **Probe:** well-known value list in v0.1.0 |
| `codex`, `api:openai` | `openai` | **Probe** |
| `agy` | `gcp.gemini` | **Probe** |
| other `api:<name>` | `<name>` | |

Our own `daromadar.provider.id` is always set as well, so analytics never depends on these values.

### 13.3 Normalised usage (one type, used everywhere: spans, `turns` row, budgets, ClickHouse)

The type lives in `daromadar_types::usage`, so providers (spec 05), policy budgets (spec 07), the runtime (spec 12),
store-pg (spec 13) and this crate share it. It replaces spec 05's `Usage` with `cached_input_tokens` /
`reasoning_tokens`, spec 07's `NormalisedUsage` and this spec's earlier `TurnUsage`. Field names follow the GenAI
attribute names of §13.1 (brief §10). Spec 05 owns the per-vendor conversion (its §9.2 table) into this type.

```rust
// daromadar-types/src/usage.rs
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageSource { Reported, Derived, #[default] Unavailable }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageField { pub value: Option<u64>, pub source: UsageSource }   // value None ⇔ source Unavailable

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: UsageField,             // INCLUSIVE of cache read + cache write (semconv)
    pub cache_read_input_tokens: UsageField,  // subset of input_tokens
    pub cache_write_input_tokens: UsageField, // subset of input_tokens
    pub output_tokens: UsageField,            // INCLUSIVE of reasoning (semconv)
    pub reasoning_output_tokens: UsageField,  // subset of output_tokens; Unavailable when the vendor reports none
    pub total_tokens: UsageField,
    pub cost_estimate_usd_micros: UsageField, // list-price estimate, never billing
    pub context_window: UsageField,
    pub raw: serde_json::Value,               // the vendor's usage object(s), verbatim, for recomputation
}
impl Usage {
    /// Record-level source for `turn.finished.usage.source` and ClickHouse `usage_source`:
    /// Unavailable if input_tokens and output_tokens are both Unavailable; else Derived if any field that has a
    /// value is Derived; else Reported.
    pub fn source(&self) -> UsageSource;
    /// input − cache_read − cache_write; None if input is None; a missing cache field counts as 0.
    pub fn uncached_input_tokens(&self) -> Option<u64>;
}

pub enum CacheAccounting { InputIncludesCache, InputExcludesCache }
pub enum ReasoningAccounting { OutputIncludesReasoning, OutputExcludesReasoning }
pub struct RawUsage { pub input: Option<u64>, pub cache_read: Option<u64>, pub cache_write: Option<u64>,
                      pub output: Option<u64>, pub reasoning: Option<u64>, pub total: Option<u64>,
                      pub cost_usd_micros: Option<u64> }   // vendor-reported list-price estimate (e.g. claude total_cost_usd)
/// Converts a vendor's counts to the inclusive semantics above; every present field gets `source`.
/// `cost_usd_micros` maps to `Usage.cost_estimate_usd_micros`.
pub fn normalise(raw: &RawUsage, cache: CacheAccounting, reasoning: ReasoningAccounting, source: UsageSource) -> Usage;
/// Per-turn value from cumulative counters, field by field, `cost_usd_micros` included; None if any field
/// decreased (spec 05 §9.2 rule 2 handles the reset).
pub fn delta(cumulative_now: &RawUsage, cumulative_prev: &RawUsage) -> Option<RawUsage>;
```

- `Reported`: taken from the vendor's final per-turn record.
- `Derived`: computed by differencing cumulative counters, by summing per-request records, or reconstructed from
  partial records.
- `Unavailable`: the field has no value. When every field is unavailable, this covers a killed process, or a crash
  result with zeroed usage, which Claude can emit [research: claude Q2b].
- Normalisation never invents a value. A field the vendor does not report stays `Unavailable`. Claude 2.1.332
  reports `thinkingTokens` per model, already inside `outputTokens` (spec 05 §9.2, probe P-CL-14); the research record
  had no such field (brief §7).
- Budgets (spec 07 §12.4) charge from this type: `charged = uncached_input_tokens + cache_write_input_tokens +
  output_tokens`. Reasoning is already inside `output_tokens` after normalisation and is not added again.

| provider | raw fields | cumulative? | accounting assumption |
|---|---|---|---|
| `claude` | `result.modelUsage[model]`: `inputTokens`, `outputTokens`, `cacheReadInputTokens`, `cacheCreationInputTokens` [research: claude Q2b], `thinkingTokens` (P-CL-14); `result.total_cost_usd` → `cost_usd_micros` | the token counts and `total_cost_usd` are cumulative over the session on resume (P-CL-05, confirmed 2026-11-30; [research: claude Q5a]) → `delta` on resumed turns; take the latest, never sum [research: claude Q2b] | `InputExcludesCache` (P-CL-14, 2026-11-30: `inputTokens` excludes the cache counts, so normalised input = input + cacheRead + cacheCreation), `OutputIncludesReasoning` (`outputTokens` includes `thinkingTokens`) |
| `codex` | `turn.completed.usage`: `input_tokens`, `cached_input_tokens`, `cache_write_input_tokens`, `output_tokens`, `reasoning_output_tokens` [research: codex Q6] | thread-cumulative total (a fresh exec thread = the turn; after resume, the difference against the stored same-thread snapshot, spec 05 §9.2 rule 2); all-zero usage stored as `Unavailable` (spec 05 §9.2 rule 4b) | `InputIncludesCache`, `OutputIncludesReasoning` **Probe** (both) |
| `agy` | `result.usage`: `input_tokens`, `output_tokens`, `thinking_tokens`, `cache_read_tokens`, `total_tokens` [research: agy Q2c] | yes, cumulative over the session [research: agy Q3] → `delta` | **Probe:** decide from `total_tokens` whether `input_tokens` includes `cache_read_tokens` and `output_tokens` includes `thinking_tokens`; record the answer as a fixture |
| `api:*` | adapter-specific | per request; summed per turn (`Derived` when summed) | declared per adapter (spec 05) |

The vendor field names in column 2 are wire names; only the normalised names above appear in daromadar's own types,
tables and attributes. Each probe writes fixtures under `crates/daromadar-providers/testdata/probes/` (brief §12).
`normalise` and `delta` have a unit-test table per provider in `daromadar-types`; spec 05's adapters test their
mapping into `RawUsage`.

P-CL-05 (spec 05 §17) ran two `claude -p` turns, the second with `--resume <id>`, and compared `result.modelUsage[*]`
token counts and `total_cost_usd` between them. Confirmed on 2.1.332 (2026-11-30, two resumes of one session): both
are cumulative across processes, so Claude's token fields are `CumulativeSession` and are differenced like its cost
(spec 05 §9.2 rule 2). The capture is the fixture `claude_resume_cumulative_usage.jsonl`. An error result with an empty
`modelUsage` gives no snapshot (spec 05 §9.2 rule 4).

Cost: `Usage.cost_estimate_usd_micros`, stored in ClickHouse as `est_cost_usd_micros` with `est_cost_source` =
`vendor_list_price` | `price_table` | `none`.
Claude's `total_cost_usd`/`costUSD` are "client-side estimates, not authoritative billing data", and for
subscription plans "the session cost figure isn't relevant for billing purposes" [research: claude Q2b]. The console
and `daromadar stats` label the column "est. list-price USD".

## 14. ClickHouse schema (database `daromadar_analytics`)

### 14.1 General rules

- DDL files: `crates/daromadar-otel/clickhouse/NNNN_<name>.sql`, applied in order by the daemon at startup when
  `telemetry.clickhouse.manage_schema = true`, as `daromadar_writer` (§16.3). Every statement is `IF NOT EXISTS`. The applied version goes into
  `daromadar_analytics.schema_migrations`. A newer schema than the binary knows → analytics degraded, nothing is
  dropped.
- **One writer per table:** only the outbox consumer (§15) writes these tables. No materialized view from
  `otel_traces` feeds them, because two paths into the same table would double count [consult: codex Q15]
  [consult: agy Q15].
- Dedupe (every table except `audit_checkpoints`): `ReplacingMergeTree(version)`, where `version` = the
  `telemetry_outbox.id` of the record (§15.1). The
  sorting key ends with the entity id and contains only immutable columns, so all versions of one entity collapse
  to the highest `version` and redelivered duplicates collapse too. The partition key uses only immutable columns,
  because rows in different partitions are never merged. Dedupe happens at merge time, so **analytics queries read
  with `FINAL`**. Data volume is small, so `FINAL` costs little.
- `audit_checkpoints` is a plain `MergeTree` and is never deduplicated or replaced. A database writer can enqueue an
  outbox row with a higher `id`; under `ReplacingMergeTree` that row would replace the genuine copy after a merge and
  erase the evidence the copy exists for. With `MergeTree` every delivered row stays, redelivered duplicates are
  identical apart from `event_id`/`version`, and the verifier reads all rows without `FINAL` and requires one digest
  per `checkpoint_no` (§8.2 step 7).
- No free-text columns (no prompts, args, results, URLs with paths). Identifiers, enums, counters, hosts, handles.
- Nullable usage columns plus `usage_source` (§13.3).
- Times are `DateTime64(3, 'UTC')`. The outbox encodes them as `"YYYY-MM-DD hh:mm:ss.mmm"` UTC strings.
  **Probe:** JSONEachRow accepts that format for `DateTime64(3,'UTC')` without extra settings.
- Enum-like columns are `LowCardinality(String)` carrying the brief's snake_case vocabulary.

### 14.2 `0001_init.sql`

```sql
CREATE DATABASE IF NOT EXISTS daromadar_analytics;

CREATE TABLE IF NOT EXISTS daromadar_analytics.schema_migrations
( version UInt32, name String, applied_at DateTime64(3, 'UTC') )
ENGINE = ReplacingMergeTree ORDER BY version;

-- one row per turn ATTEMPT (daromadar.turns row), or per auxiliary model call (spec 12 D-10: compaction, tribunal review)
CREATE TABLE IF NOT EXISTS daromadar_analytics.llm_turns
(
    workspace_id              UUID,
    turn_id                   UUID,                       -- daromadar.turns.id (attempt row); auxiliary: the call's own IdGen id
    run_id                    UUID,                       -- auxiliary: the parent run whose budget it charges
    turn_no                   UInt32,                     -- auxiliary: the turn_no it precedes or reviews
    attempt                   UInt16,                     -- auxiliary: 0
    purpose                   LowCardinality(String),     -- turn | compaction | tribunal_review (immutable)
    trace_id                  String,                     -- 32 hex = run_id
    started_at                DateTime64(3, 'UTC'),       -- immutable
    ended_at                  Nullable(DateTime64(3, 'UTC')),
    provider_id               LowCardinality(String),     -- claude | codex | agy | api:<name>
    provider_transport        LowCardinality(String),     -- cli | api
    provider_version          LowCardinality(String),
    model                     LowCardinality(String),     -- '' when not reported
    role                      LowCardinality(String),
    skill_name                LowCardinality(String),     -- '' = none
    skill_version             LowCardinality(String),
    trigger_origin            LowCardinality(String),
    outcome                   LowCardinality(String),     -- running | completed | paused_for_approval | asked_user | quota_exhausted | provider_error | interrupted (not_started attempts have no row, §15.1)
    provider_error_class      LowCardinality(String),
    input_tokens              Nullable(UInt64),           -- inclusive of cache read + write
    cache_read_input_tokens   Nullable(UInt64),
    cache_write_input_tokens  Nullable(UInt64),
    output_tokens             Nullable(UInt64),           -- inclusive of reasoning
    reasoning_output_tokens   Nullable(UInt64),
    usage_source              LowCardinality(String),     -- reported | derived | unavailable
    compacted                 UInt8,
    compaction_pre_tokens     Nullable(UInt64),
    latency_ms                Nullable(UInt32),
    ttft_ms                   Nullable(UInt32),
    tool_calls                UInt32,
    est_cost_usd_micros       Nullable(UInt64),
    est_cost_source           LowCardinality(String),     -- vendor_list_price | price_table | none
    rate_limit_status         LowCardinality(String),     -- '' | allowed | allowed_warning | rejected; the 4 rate_limit_* columns hold one observation of the turn's last event: the window with the worst status, ties by the highest utilization (one Claude event reports several windows, spec 05 §10.2)
    rate_limit_window         LowCardinality(String),     -- '' | spec 05 QuotaWindow: five_hour | seven_day | seven_day_model:<m> | overage | api | unknown
    rate_limit_utilization    Nullable(Float64),          -- 0..1
    rate_limit_resets_at      Nullable(DateTime64(3, 'UTC')),
    taint                     UInt16,
    event_id                  UUID,
    version                   UInt64
)
ENGINE = ReplacingMergeTree(version)
PARTITION BY toYYYYMM(started_at)
ORDER BY (workspace_id, started_at, turn_id)
TTL toDateTime(started_at) + INTERVAL 400 DAY;

-- one row per ledger entry (daromadar.tool_calls row)
CREATE TABLE IF NOT EXISTS daromadar_analytics.tool_calls
(
    workspace_id        UUID,
    call_id             UUID,
    run_id              UUID,
    turn_id             UUID,
    call_seq            UInt32,                     -- order within the turn attempt
    trace_id            String,
    requested_at        DateTime64(3, 'UTC'),       -- immutable
    finished_at         Nullable(DateTime64(3, 'UTC')),
    provider_id         LowCardinality(String),
    skill_name          LowCardinality(String),
    tool_name           LowCardinality(String),
    tool_class          LowCardinality(String),     -- read | idempotent_write | effect
    cedar_action        LowCardinality(String),
    call_digest         FixedString(64),
    status              LowCardinality(String),     -- requested | denied | pending_approval | allowed | approved | executing | done | failed | indeterminate | rejected | expired | cancelled
    verdict             LowCardinality(String),     -- '' | allow | ask | deny
    deny_reason         LowCardinality(String),
    rule_ids            Array(LowCardinality(String)),   -- ALL determining policies
    obligation_kinds    Array(LowCardinality(String)),   -- parallel to obligation_rule_ids
    obligation_rule_ids Array(LowCardinality(String)),   -- '' for taint_step_up / soft_budget
    grant_ids           Array(UUID),
    approval_id         Nullable(UUID),
    approval_wait_ms    Nullable(UInt64),
    vault_handles       Array(String),              -- handles only
    taint_before        UInt16,
    taint_after         UInt16,
    exec_ms             Nullable(UInt32),
    is_error            UInt8,
    result_chars        Nullable(UInt32),
    result_artifact     UInt8,
    error_class         LowCardinality(String),
    event_id            UUID,
    version             UInt64
)
ENGINE = ReplacingMergeTree(version)
PARTITION BY toYYYYMM(requested_at)
ORDER BY (workspace_id, requested_at, call_id)
TTL toDateTime(requested_at) + INTERVAL 400 DAY;

-- one row per proxied connection/request decision (append-only; version = 1)
CREATE TABLE IF NOT EXISTS daromadar_analytics.egress_events
(
    workspace_id   UUID,                 -- nil UUID when the client was not authenticated
    event_id       UUID,
    run_id         Nullable(UUID),
    call_id        Nullable(UUID),
    container_ref  LowCardinality(String),
    at             DateTime64(3, 'UTC'),
    kind           LowCardinality(String),   -- connect | http
    scheme         LowCardinality(String),
    host           String,                   -- host only; never path or query
    port           UInt16,
    method         LowCardinality(String),   -- '' for CONNECT
    resolved_ip    String,
    verdict        LowCardinality(String),   -- allow | deny
    deny_reason    LowCardinality(String),
    bytes_up       UInt64,
    bytes_down     UInt64,
    duration_ms    UInt32,
    trace_id       String,
    version        UInt64
)
ENGINE = ReplacingMergeTree(version)
PARTITION BY toYYYYMM(at)
ORDER BY (workspace_id, at, event_id)
TTL toDateTime(at) + INTERVAL 400 DAY;

-- one row per approval (daromadar.approvals row)
CREATE TABLE IF NOT EXISTS daromadar_analytics.approvals
(
    workspace_id        UUID,
    approval_id         UUID,
    run_id              UUID,
    approval_kind       LowCardinality(String),     -- tool | budget | egress (spec 13 approvals.kind)
    call_id             Nullable(UUID),             -- NULL for budget and egress approvals
    created_at          DateTime64(3, 'UTC'),       -- immutable
    decided_at          Nullable(DateTime64(3, 'UTC')),
    expires_at          Nullable(DateTime64(3, 'UTC')),
    tool_name           LowCardinality(String),
    cedar_action        LowCardinality(String),
    obligation_kinds    Array(LowCardinality(String)),
    obligation_rule_ids Array(LowCardinality(String)),
    status              LowCardinality(String),     -- pending | approved | rejected | expired | cancelled
    decision            LowCardinality(String),     -- '' | allow_once | allow_for_run | always_allow_scoped | deny
    decided_via         LowCardinality(String),     -- '' | console | cli | api
    inline              UInt8,
    wait_ms             Nullable(UInt64),
    grant_id            Nullable(UUID),
    feedback_given      UInt8,
    tribunal_verdict    LowCardinality(String),     -- '' | approve | reject | split
    taint               UInt16,
    event_id            UUID,
    version             UInt64
)
ENGINE = ReplacingMergeTree(version)
PARTITION BY toYYYYMM(created_at)
ORDER BY (workspace_id, created_at, approval_id)
TTL toDateTime(created_at) + INTERVAL 400 DAY;

-- copy of every audit checkpoint (§7); no TTL
CREATE TABLE IF NOT EXISTS daromadar_analytics.audit_checkpoints
(
    workspace_id          UUID,
    chain_id              UUID,
    checkpoint_no         UInt64,
    seq                   UInt64,
    entry_hash            FixedString(64),
    entry_recorded_at     DateTime64(3, 'UTC'),
    created_at            DateTime64(3, 'UTC'),
    prev_digest           String,              -- '' only for checkpoint 1; every later checkpoint carries a digest (genesis_hash for the restore checkpoint after N = 0, §8.6)
    digest                FixedString(64),
    public_key            String,              -- 64 hex, '' unsigned (§7.2 export)
    key_id                String,              -- '' unsigned
    signed_at             Nullable(DateTime64(3, 'UTC')),
    sig                   String,              -- base64, '' unsigned
    event_id              UUID,
    version               UInt64               -- outbox id; informational here, not a dedupe key
)
ENGINE = MergeTree                             -- never ReplacingMergeTree: rows are evidence (§14.1)
ORDER BY (workspace_id, chain_id, checkpoint_no, version);
```

The TTL value 400 (days) and the database name are substituted from `telemetry.clickhouse.analytics_ttl` and
`telemetry.clickhouse.analytics_database` when the migration is rendered. A
later change of the setting is applied with `ALTER TABLE … MODIFY TTL` by the startup migrator. The startup migrator
applies `MODIFY TTL` only to the four TTL tables (`llm_turns`, `tool_calls`, `egress_events`, `approvals`);
`audit_checkpoints` never gets a table or row TTL.

### 14.3 Row structs

`daromadar-otel::rows::{LlmTurnRow, ToolCallRow, EgressEventRow, ApprovalRow, AuditCheckpointRow}` are
`#[derive(Serialize)]` with field names identical to the columns, without `version`/`event_id`, which the consumer
injects. Builders such as `LlmTurnRow::from_turn(&TurnRecord, &RunRecord)` and `LlmTurnRow::from_auxiliary(..)`
(spec 12 D-10 calls, `purpose = compaction | tribunal_review`) live in `daromadar-runtime`, because they need spec 13 record
types. `daromadar-otel` defines only the structs and the `OutboxRecord` envelope, which is the
record type of spec 13's `Emit.outbox` (spec 13's earlier `OutboxDraft { event_id, kind, payload }` is this type):

```rust
#[serde(rename_all = "snake_case")]              // stored in telemetry_outbox.target as llm_turns, tool_calls, …
pub enum AnalyticsTable { LlmTurns, ToolCalls, EgressEvents, Approvals, AuditCheckpoints }
pub struct OutboxRecord {
    pub event_id: Uuid,              // IdGen; telemetry_outbox.event_id (UNIQUE)
    pub workspace_id: Option<WorkspaceId>, // telemetry_outbox.workspace_id; None for daemon-wide rows (unauthenticated egress)
    pub target: AnalyticsTable,      // telemetry_outbox.target
    pub entity_id: Uuid,             // turn_id / call_id / event_id / approval_id / chain_id; telemetry_outbox.entity_id
    pub row: serde_json::Value,      // the row struct serialised; telemetry_outbox.row
}
```

### 14.4 OTel tables

`otel_traces` and `otel_logs` are created by the collector's ClickHouse exporter in database `default`, which is
also the ClickStack collector's default database [research: clickstack Q2a]. Attributes are
`Map(LowCardinality(String), String)`, so typed values must be cast, e.g.
`toUInt64OrZero(SpanAttributes['gen_ai.usage.input_tokens'])` [research: clickstack Q2a]. daromadar never queries
`otel_*` for accounting. **Probe:** `SHOW CREATE TABLE default.otel_traces` on the pinned exporter version matches
the column names used by purge (§9.2: `TraceId`) and by the console's trace link.

## 15. Telemetry outbox consumer

### 15.1 Producer contract (semantics of `daromadar.telemetry_outbox`, DDL in spec 13)

Columns needed (spec 13 implements exactly these): `id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY`,
`event_id uuid NOT NULL UNIQUE`, `workspace_id uuid NULL` (FK `workspaces`; NULL for daemon-wide rows),
`target text NOT NULL` (CHECK in the five `AnalyticsTable` values),
`entity_id uuid NOT NULL`, `row jsonb NOT NULL`, `created_at_ms bigint NOT NULL`, `attempts int NOT NULL DEFAULT 0`,
`next_attempt_at_ms bigint NOT NULL`, `claimed_until_ms bigint NULL`, `delivered_at_ms bigint NULL`,
`dead_at_ms bigint NULL`, `last_error_class text NULL`. Index: `(id) WHERE delivered_at_ms IS NULL AND dead_at_ms IS
NULL`.

This spec owns the outbox consumer semantics, including the two numbers spec 13 §11/§15 and spec 10 reference rather
than define: delivered rows are kept **24 h** (`outbox.retain_delivered`), and a row goes dead after **12** rejected
attempts (`outbox.max_attempts`).

By milestone (spec 11 §3.4, §3.6): the table, `Emit.outbox` and the store's insert exist from M2, but no producer
passes a record before `m4-telemetry`, which adds the producers of rules 1 and 2, the consumer and the backfill of
§15.3. Rows that M2 wrote reach ClickHouse through that backfill, except unsigned checkpoints.

1. `turns`, `tool_calls` and `approvals` mutations insert a full-row snapshot in the SAME transaction (they pass
   `outbox` to the `ControlStore` method, §6.1 rule 4). The insert happens AFTER the entity row update, while that
   row is locked. A later snapshot of the same entity is therefore allocated a larger `id`, and `version = id`
   orders versions correctly. One exception: an `end_turn` with outcome `not_started` (no spawn, budget reservation
   rejected, §4.2) inserts no `llm_turns` record, because nothing ran and no usage exists; `llm_turns` therefore has no
   row for such an attempt. Auxiliary model calls (spec 12 D-10) have no `turns` row; the runtime inserts one
   `llm_turns` record (`purpose` ≠ `turn`) in the transaction that charges their usage to the parent run's budget.
2. The egress proxy and checkpoint writer enqueue through `trait OutboxWriter { async fn enqueue(&self, recs:
   Vec<OutboxRecord>) -> Result<(), OutboxError>; }`, which `daromadar-store-pg` implements. When the enqueue of an
   egress row fails, the row is dropped and counted; the connection decision is not affected.
3. Failing to write the outbox never fails a non-`tx` operation. For `tx` operations the outbox insert is part of
   the transaction (local PG), so it fails only when the transaction itself fails.

### 15.2 Consumer (`daromadar_otel::outbox::OutboxConsumer`)

```rust
#[async_trait::async_trait]
pub trait OutboxSource: Send + Sync {
    async fn claim(&self, limit: u32, lease_ms: u64) -> Result<Vec<ClaimedRecord>, OutboxError>; // DB clock
    async fn mark_delivered(&self, ids: &[i64]) -> Result<(), OutboxError>;
    async fn reschedule(&self, ids: &[i64], next_attempt_at_ms: i64, error_class: &str) -> Result<(), OutboxError>;
    async fn mark_dead(&self, id: i64, error_class: &str) -> Result<(), OutboxError>;
    async fn backlog(&self) -> Result<BacklogStats, OutboxError>;     // pending, dead, oldest_pending_ms per table
    async fn trim_pending(&self, target: AnalyticsTable, keep: u64) -> Result<u64, OutboxError>;
    async fn prune_delivered(&self, older_than_ms: i64) -> Result<u64, OutboxError>;
}
#[async_trait::async_trait]
pub trait AnalyticsSink: Send + Sync {
    async fn insert(&self, table: AnalyticsTable, rows: &[serde_json::Value]) -> Result<(), SinkError>;
    async fn query(&self, sql: &str, params: &[(&str, String)]) -> Result<Vec<serde_json::Value>, SinkError>;
    async fn ping(&self) -> Result<(), SinkError>;
}
pub enum SinkError { Transient(String), Rejected { http_status: u16, code: Option<u32> } }
pub struct ClaimedRecord { pub id: i64, pub event_id: Uuid, pub target: AnalyticsTable, pub entity_id: Uuid,
                           pub row: serde_json::Value, pub attempts: u32 }
```

Claim SQL (store-pg). There is no cursor: the consumer takes every undelivered row, so a row with a lower id that
commits late is still picked up. Gemini's `seq_no > watermark` tailing loses rows [research: priorart B3c].

```sql
UPDATE daromadar.telemetry_outbox SET claimed_until_ms = $now + $lease
 WHERE id IN (SELECT id FROM daromadar.telemetry_outbox
               WHERE delivered_at_ms IS NULL AND dead_at_ms IS NULL
                 AND next_attempt_at_ms <= $now
                 AND (claimed_until_ms IS NULL OR claimed_until_ms < $now)
               ORDER BY id LIMIT $limit FOR UPDATE SKIP LOCKED)
RETURNING id, event_id, target, entity_id, row, attempts;
```

Loop (one task in the daemon; Clock/Entropy injected):

```
loop:
  recs = source.claim(outbox.batch_size = 500, outbox.lease = 30 s)
  if recs.empty: sleep(outbox.poll_interval = 2 s) or wake on NOTIFY 'daromadar_outbox' hint; continue
  for (target, group) in recs.group_by(target):
     rows = group.map(|r| r.row + {"event_id": r.event_id, "version": r.id})
     match sink.insert(target, rows):
       Ok                      -> source.mark_delivered(ids)
       Err(Transient)          -> source.reschedule(ids, now + backoff(max attempts in group), "transient"); state = Degraded
       Err(Rejected) if n > 1  -> bisect: retry halves immediately (depth ≤ 16)
       Err(Rejected) if n == 1 -> attempts+1 >= outbox.max_attempts (12) ? mark_dead : reschedule
backoff(a) = min(1_000 * 2^a, outbox.max_backoff = 300_000) + entropy.u64() % 1_000     (ms)
every 60 s: stats = source.backlog(); if stats.pending > outbox.max_pending_rows: trim (below);
            prune_delivered(now - outbox.retain_delivered (24 h))
```

- **At-least-once:** a crash after `insert` and before `mark_delivered` re-sends the same rows with the same
  `(sorting key, version)`. `ReplacingMergeTree` collapses them, and `FINAL` queries never see the duplicate. In
  `audit_checkpoints` (MergeTree) the duplicate stays; it carries the same digest, so the verifier accepts it.
- **Insert transport** (`ClickHouseHttpSink`, module `system`): `POST {url}/?query=INSERT INTO
  daromadar_analytics.<table> FORMAT JSONEachRow` with an NDJSON body, using `async_insert=0` because batching is
  ours. Credentials go in the `X-ClickHouse-User` / `X-ClickHouse-Key` headers: user
  `telemetry.clickhouse.writer_user`, password read from `telemetry.clickhouse.writer_password_file` (§16.3). Connection errors, timeouts (10 s) and HTTP 5xx are
  `Transient`. Other non-2xx statuses are `Rejected`. **Probe:** the header names, and the status mapping of a malformed-row error, on the pinned ClickHouse.
- **Backlog limit:** when pending rows exceed `outbox.max_pending_rows` (default 1,000,000), the oldest pending rows are
  deleted until 90 % of the limit remains. `egress_events` rows go first, then `llm_turns`, `tool_calls`,
  `approvals`; `audit_checkpoints` rows are never trimmed. The trimmed count goes to the log, to `daromadar doctor`
  and to a console notification. Rows trimmed from `llm_turns`, `tool_calls` and `approvals` can be rebuilt (§15.3).
  Trimmed egress rows are lost.
- **ClickHouse down:** producers are unaffected. The consumer backs off up to 5 min between attempts, health
  reports `analytics: degraded (backlog N, oldest Xm)`, and runs, approvals and tools continue normally.
- **Dead rows** stay in PostgreSQL for inspection: `daromadar stats backlog --dead`. `daromadar stats retry-dead`
  resets them.

### 15.3 Rebuild

`daromadar stats rebuild [--table <t>] [--since <date>]` asks the daemon to re-enqueue snapshots of `turns`,
`tool_calls`, `approvals` and signed `audit_checkpoints` rows from PostgreSQL, in batches of 1,000.
It never re-enqueues an unsigned checkpoint: a copy rebuilt from PostgreSQL is not independent of
the database, and §7.5 must not take it as a signing basis. Because `version` is the
new outbox id, the rebuilt rows supersede older versions (in `audit_checkpoints` they are added beside the existing
rows with the same digest, §14.1). `egress_events` cannot be rebuilt, since PostgreSQL keeps
egress denials only as audit events and allowed connections not at all.

## 16. Collector configuration and the embedded ClickStack UI

### 16.1 Choice

The UI is the ClickStack UI embedded in the ClickHouse server binary since 26.2: "With ClickHouse 26.2, the
ClickStack observability UI is embedded directly in the binary. Install ClickHouse, open localhost:8123..."
[research: clickstack C4]. It needs no MongoDB and no collector; ingest uses a separate OTel collector
[research: clickstack C4]. Every other official ClickStack image bundles MongoDB, including `clickstack-local`
(MongoDB 4.0.5, which is SSPL) [research: clickstack C1] [research: clickstack C2] [research: clickstack C3]. The UI
itself is MIT [research: clickstack C5].

Documented limits of the embedded UI, quoted from [research: clickstack C4] and [research: clickstack C1b]:
- "not designed for production use";
- no Alerting;
- "dashboards and saved searches are not retained across sessions";
- no customizable query settings; no event patterns.

Consequences for daromadar: no alerting lives in ClickStack. Security notifications come from the daemon (console +
CLI, spec 09). Saved reports are the `daromadar stats` queries (§17) and the console analytics page (spec 09). The
embedded UI is used to browse `otel_traces` / `otel_logs` ad hoc. The ClickHouse version (≥ 26.2) and the install
route (native binary on Intel macOS, container on Linux) are pinned in spec 10 [research: clickstack Q5].

### 16.2 Collector requirements (spec 10 renders and runs it)

Spec 10 owns the collector file, the ClickHouse users and the secrets. `daromadar infra render` writes
`<config>/infra/otelcol/config.yaml` (container route) or `config.native.yaml` (native route), the ClickHouse users
file and `<config>/infra/secrets/` (spec 10 §4). The collector is upstream `otelcol-contrib` with the `clickhouse`
exporter. The ClickStack collector image expects OpAMP from the full UI, and running it standalone is untested
[research: clickstack "Open questions"]. Darwin amd64 release assets of otelcol-contrib exist [research: clickstack
Q5].

This spec requires of that file:

| requirement | why |
|---|---|
| OTLP HTTP receiver only, published on `127.0.0.1:4318`; no gRPC receiver; nothing bound to `0.0.0.0` on the host | the daemon exports http-proto (§11); loopback only (brief §3) |
| receiver `auth: { authenticator: bearertokenauth }`, token file `<config>/infra/secrets/otlp-bearer.token` | upstream otelcol-contrib has no auth unless configured, and ClickStack's own auth is not enforced in local mode [research: clickstack Q2b]. Without it any local process could inject spans and logs into ClickHouse |
| exporter `clickhouse` into database `default`, tables `otel_traces` and `otel_logs`, `create_schema: true`, `ttl: 720h`, user `daromadar_writer` | ClickStack's default database [research: clickstack Q2a]; purge (§9.2) and the console trace link use these table names; retention §18 |
| `memory_limiter` and `batch` processors; exporter `retry_on_failure` and `sending_queue` bounded | the collector is a diagnostic path and must not grow without bound |

The daemon reads the same token file (`telemetry.otlp_token_file`) and sends it as `authorization: Bearer <token>`
(§11). `daromadar doctor` fails the collector check if it accepts an export without the token (spec 10).

- **Probe:** `otelcol-contrib validate --config` accepts spec 10's rendered file on the pinned version (exporter key
  names `create_schema`, `ttl`; default table names `otel_traces`/`otel_logs`), `bearertokenauth` rejects a missing
  or wrong `authorization` header with 401, and the embedded UI finds `default.otel_traces` / `default.otel_logs`
  without manual source setup. If it needs setup, spec 10 documents the steps, because sources may not persist
  across sessions.

### 16.3 ClickHouse users and privileges (spec 10 creates them)

Spec 10's `clickhouse/users.d/daromadar.xml` removes the passwordless `default` user and defines two users. Their
passwords are in `<config>/infra/secrets/clickhouse-writer.pass` and `clickhouse-reader.pass` (0600), rendered by
`daromadar infra render` and read through `telemetry.clickhouse.writer_password_file` /
`telemetry.clickhouse.reader_password_file`. The
privileges this spec needs (table level):

| user | used by | privileges |
|---|---|---|
| `daromadar_writer` | collector exporter; outbox consumer; startup migrator (`manage_schema`); leak purge | `CREATE TABLE, CREATE VIEW, INSERT, SELECT ON default.*` (`CREATE VIEW` because `create_schema: true` creates the exporter's materialized view `otel_traces_trace_id_ts_mv` into `otel_traces_trace_id_ts`); `ALTER DELETE ON default.otel_traces, default.otel_logs` (purge, §9.2; `otel_traces_trace_id_ts` holds only TraceId/Start/End and needs no purge); `CREATE DATABASE ON daromadar_analytics.*`; `CREATE TABLE, INSERT, SELECT, ALTER ADD COLUMN ON daromadar_analytics.*`; `ALTER MODIFY TTL ON daromadar_analytics.llm_turns, daromadar_analytics.tool_calls, daromadar_analytics.egress_events, daromadar_analytics.approvals` only (the tables that carry a TTL, §14.2). Never `ALTER MODIFY TTL` on `audit_checkpoints`, on `schema_migrations` or database-wide: `MODIFY TTL` deletes rows. No `ALTER DELETE`, `ALTER UPDATE`, `TRUNCATE`, `DROP` or wide `ALTER` on `daromadar_analytics.*`, so the writer cannot remove a row of `audit_checkpoints` |
| `daromadar_reader` | analytics queries (§17), the console analytics page, `audit verify` and the §7.5/§8.4 comparisons, the embedded UI login | `SELECT ON daromadar_analytics.*, default.otel_traces, default.otel_logs` |

A migration that adds a TTL table adds it to this per-table `MODIFY TTL` list and to spec 10 §4 in the same change.

**Probe:** the `<grants>` syntax in users.d for `ALTER MODIFY TTL` / `ALTER ADD COLUMN` without the wider `ALTER`
grant on the pinned ClickHouse, and the exact objects `create_schema: true` creates on the pinned otelcol-contrib
(expected: `otel_traces`, `otel_traces_trace_id_ts`, `otel_traces_trace_id_ts_mv`, `otel_logs`; no `CREATE DATABASE`
for `default`). The writer's `default.*` grants must cover exactly these.

**Probe:** collector schema and grants. On the otelcol-contrib and ClickHouse versions pinned in spec 10, run with
`create_schema: true` as a user holding only `CREATE TABLE, INSERT, SELECT ON default.*`. Record whether start fails
on `CREATE MATERIALIZED VIEW default.otel_traces_trace_id_ts_mv` (privilege error, needs `CREATE VIEW`), list every
object `create_schema` creates, and confirm it issues no `CREATE DATABASE` for `default`.

Spec 10's users table grants exactly the rows above: the writer gets no plain `ALTER`, no database-wide or
`audit_checkpoints` `MODIFY TTL`, no `TRUNCATE` and no `DROP` on `daromadar_analytics.*` (`stats rebuild` re-enqueues
rows and never truncates, §15.3), because the writer credential is held by the collector and the outbox consumer, and
`audit_checkpoints` is one of the external anchors (§7.5, §8.2). Two checks confirm it: spec 10's `daromadar doctor`
check and the integration test below both run `TRUNCATE TABLE daromadar_analytics.audit_checkpoints` as
`daromadar_writer` and require a privilege error; the integration test also requires a privilege error for
`ALTER TABLE daromadar_analytics.audit_checkpoints MODIFY TTL …`.

The console's "Open ClickStack UI" link is `telemetry.clickhouse.ui_url`, default `http://localhost:8123`. It is
`localhost`, not `127.0.0.1`, because cookies are not isolated by port: the console session cookie set for `127.0.0.1`
would be sent with every request to `127.0.0.1:8123` (spec 09 §3.4). `daromadar doctor` warns when the host of
`ui_url` is `127.0.0.1` (spec 10 check `clickstack.url`).

## 17. Analytics queries and `daromadar stats`

Queries live as `.sql` files in `crates/daromadar-otel/analytics/` and are loaded with `include_str!`. They use
ClickHouse query parameters `{name:Type}`, sent as `param_<name>` on the HTTP request. User input is never
interpolated into SQL text. All of them read with `FINAL`.

### 17.1 Prompt-cache efficiency per provider and skill (`cache.sql`)

`input_tokens` already includes cache tokens [research: clickstack Q3b], so the ratio divides by `input_tokens` and
never adds the cache counts again. Turns that do not report cache data are counted, but kept out of the ratios.

```sql
SELECT provider_id, skill_name,
       count()                                                         AS turns,
       countIf(input_tokens IS NULL OR cache_read_input_tokens IS NULL) AS turns_without_cache_data,
       sumIf(input_tokens, ok)                                          AS sum_input,        -- aliases must not
       sumIf(cache_read_input_tokens, ok)                               AS sum_cache_read,   -- shadow column names
       sumIf(ifNull(cache_write_input_tokens, 0), ok)                   AS sum_cache_write,
       sum_cache_read / nullIf(sum_input, 0)                            AS cache_read_ratio,
       sum_cache_write / nullIf(sum_input, 0)                           AS cache_write_ratio,
       sum_input - sum_cache_read - sum_cache_write                     AS uncached_input_tokens
FROM (SELECT *, (input_tokens IS NOT NULL AND cache_read_input_tokens IS NOT NULL) AS ok
      FROM daromadar_analytics.llm_turns FINAL
      WHERE workspace_id = {ws:UUID} AND started_at >= fromUnixTimestamp64Milli({since_ms:Int64})
        AND outcome != 'running')
GROUP BY provider_id, skill_name
HAVING turns >= {min_turns:UInt32}
ORDER BY cache_read_ratio ASC NULLS LAST;
```

Output flags: when `cache_read_ratio < 0.3` for a skill with ≥ 20 turns, the report marks it "cache-unfriendly
prefix". The likely cause is a changing system prompt or tool list in the context assembly (spec 12).

### 17.2 Wasteful tool-loop detector (`loops.sql`)

A loop is either ≥ `min_repeats` calls with the same `call_digest` in one turn attempt, or ≥ `min_failures` failed or
denied calls of the same tool in one turn attempt.

```sql
WITH per_digest AS (
    SELECT turn_id, any(skill_name) AS d_skill, tool_name, call_digest,
           count() AS d_calls,
           countIf(status IN ('failed','denied','rejected') OR is_error = 1) AS d_failures
    FROM daromadar_analytics.tool_calls FINAL
    WHERE workspace_id = {ws:UUID} AND requested_at >= fromUnixTimestamp64Milli({since_ms:Int64})
    GROUP BY turn_id, tool_name, call_digest),
per_tool AS (
    SELECT turn_id, any(d_skill) AS p_skill, tool_name,
           max(d_calls) AS p_max_same_digest, sum(d_calls) - count() AS p_repeated,
           sum(d_failures) AS p_failures
    FROM per_digest GROUP BY turn_id, tool_name
    HAVING p_max_same_digest >= {min_repeats:UInt32} OR p_failures >= {min_failures:UInt32})
SELECT p.p_skill AS skill_name, p.tool_name AS tool,
       uniqExact(p.turn_id)       AS turns_affected,
       sum(p.p_repeated)          AS repeated_calls,
       sum(p.p_failures)          AS failed_calls,
       sum(t.output_tokens)       AS output_tokens_in_affected_turns,
       sum(t.input_tokens)        AS input_tokens_in_affected_turns
FROM per_tool AS p
LEFT JOIN (SELECT turn_id, input_tokens, output_tokens FROM daromadar_analytics.llm_turns FINAL
           WHERE workspace_id = {ws:UUID}) AS t ON t.turn_id = p.turn_id
GROUP BY p.p_skill, p.tool_name
ORDER BY repeated_calls + failed_calls DESC
LIMIT 50;
```

The token columns are the tokens of the affected turns. They show the size of the waste but are not additive across
rows, because one turn can loop on two tools. Defaults: `min_repeats = 3`, `min_failures = 3`.

### 17.3 Approval friction report (`approvals.sql`)

Every determining rule is counted, not one "matched rule" [consult: codex Part 1 specs/08]. A candidate means
"consider an `always_allow_scoped` grant or relaxing rule `<id>` in `policy.toml`". It never means generated Cedar
permit text (brief §4).

```sql
SELECT tool_name, kind AS obligation_kind, rule_id,
       count()                                        AS asks,
       countIf(decision = 'allow_once')               AS allow_once,
       countIf(decision = 'allow_for_run')            AS allow_for_run,
       countIf(decision = 'always_allow_scoped')      AS always_allow,
       countIf(decision = 'deny')                     AS denied,
       countIf(status = 'expired')                    AS expired,
       countIf(inline = 1)                            AS decided_inline,
       quantileExactIf(0.5)(wait_ms, wait_ms IS NOT NULL) AS median_wait_ms,
       (kind = 'rule_ask' AND asks >= {min_asks:UInt32} AND denied = 0 AND expired = 0) AS grant_candidate
FROM daromadar_analytics.approvals FINAL
ARRAY JOIN obligation_kinds AS kind, obligation_rule_ids AS rule_id
WHERE workspace_id = {ws:UUID} AND created_at >= fromUnixTimestamp64Milli({since_ms:Int64})
GROUP BY tool_name, obligation_kind, rule_id
ORDER BY grant_candidate DESC, asks DESC;
```

`taint_step_up` obligations are never grant candidates. A permanent grant cannot discharge a step-up that arises
after the grant (brief §8 rule 4).

### 17.4 Quota burn and reset forecast (`quota_points.sql` + `forecast.rs`)

Quota is per provider account, so this query has no workspace filter.

```sql
SELECT provider_id, rate_limit_window AS rl_window,
       toUnixTimestamp64Milli(ended_at)              AS t_ms,
       rate_limit_utilization                        AS u,
       toUnixTimestamp64Milli(rate_limit_resets_at)  AS reset_ms,
       ifNull(input_tokens, 0) + ifNull(output_tokens, 0) AS tokens,
       outcome
FROM daromadar_analytics.llm_turns FINAL
WHERE ended_at >= now64(3) - INTERVAL 8 DAY
ORDER BY provider_id, rl_window, t_ms;
```

The forecast math runs in Rust (`daromadar_otel::forecast`, pure) so that it is unit-testable:

```rust
pub struct Forecast { pub provider_id: String, pub window: String, pub utilization_now: Option<f64>,
    pub resets_at_ms: Option<i64>, pub burn_per_hour: Option<f64>, pub exhausts_at_ms: Option<i64>,
    pub verdict: ForecastVerdict, pub method: ForecastMethod }
pub enum ForecastVerdict { Ok, ExhaustsBeforeReset, Exhausted, InsufficientData }
pub enum ForecastMethod { Utilization, TokenHistory }
/// `reserve_utilization` is keyed by `provider_id` (routing.toml); a provider missing from the map uses 1.0.
pub fn forecast(points: &[QuotaPoint], now_ms: i64, reserve_utilization: &BTreeMap<String, f64>) -> Vec<Forecast>;
```

- **Utilization method** (providers that report utilization, e.g. Claude `rate_limit_event`
  `status`/`resetsAt`/`utilization` per window of `unifiedWindows` (spec 05 §10.2); `resetsAt` is in epoch seconds and
  normalised to ms by spec 05; window types such as `five_hour`, `seven_day` [research: claude Q2c] and the
  `seven_day_model:<x>` windows of spec 05 §10.2). A point belongs to one window. Take the points of the current window,
  i.e. those with the latest `reset_ms` (within ±60 s). Fit a least-squares slope over (t, u) when there are ≥ 3 points
  spanning ≥ 10 min. The limit is the provider's `reserve_utilization` (`routing.toml`, spec 05 §10.4: unattended runs
  stop at `u ≥ reserve_utilization`). If `u_last ≥ limit` the verdict is `Exhausted` and `exhausts_at = t_last`.
  Otherwise, if `slope <= 0.0` (or it is not finite), the verdict is `Ok` and `exhausts_at = None`. Otherwise
  `exhausts_at = t_last + (limit − u_last) / slope`, and the verdict is `ExhaustsBeforeReset` if `exhausts_at < reset`.
  `utilization` is a 0..1 fraction (P-CL-04, 2026-11-30 and 2026-12-01; spec 05 §10.2 still reads a value above 1 as a
  percentage).
- **Token-history method** (no utilization: codex, agy). From turns with `outcome = 'quota_exhausted'`, estimate the
  window capacity as the tokens consumed since the previous reset before that exhaustion, taking the median over the
  last 3 windows. The burn rate is the tokens per hour over the last 60 min. Fewer than one observed exhaustion →
  `InsufficientData`. agy quota is a 5-hour plus weekly budget on paid plans [research: agy Q1b], so the
  report keeps the estimates per window type when spec 05 supplies `rate_limit_window`, and uses one window
  otherwise.

### 17.5 `daromadar stats`

The CLI sends these through the daemon API, `/api/v1/stats/<report>` (spec 09).

```
daromadar stats usage     [--since 7d] [--by provider|model|skill|day] [--workspace <id>] [--json]
daromadar stats cache     [--since 30d] [--min-turns 5]
daromadar stats loops     [--since 7d] [--min-repeats 3] [--min-failures 3]
daromadar stats approvals [--since 30d] [--min-asks 10]
daromadar stats quota     [--provider <id>]
daromadar stats backlog   [--dead]
daromadar stats rebuild   [--table llm_turns|tool_calls|approvals|audit_checkpoints] [--since <date>]
daromadar stats retry-dead
```

- `usage` (`usage.sql`): turns, `turns_without_usage` (`usage_source = 'unavailable'`), the sums of the five token
  columns, and `est_cost_usd_micros` with the label "est. list-price USD", grouped as requested.
- `--since` accepts `<n>d|<n>h` or an RFC 3339 date (parsed with `jiff`). The default `--workspace` is the CLI's
  current workspace.
- Text output is aligned tables with null shown as `–`. `--json` prints rows as JSON arrays. Numbers are never
  formatted with locale separators in JSON.
- Exit codes follow spec 09 §9.2: `0` ok; `12` (UNAVAILABLE) analytics store unavailable (the message includes the
  outbox backlog from PostgreSQL); `2` (USAGE) bad arguments; `3` (DAEMON_UNREACHABLE) only when the daemon API
  itself cannot be reached.

## 18. Retention

| data | where | default retention | key |
|---|---|---|---|
| Audit events + payloads | PostgreSQL | forever (v1 never deletes; purge blanks payload substrings only) | — |
| Audit checkpoints | `<data>/checkpoints/audit/`, mirror, PG, ClickHouse | forever | — |
| Signing public keys | `<data>/checkpoints/audit/keys.jsonl` (+ mirror copy) | forever | — |
| Superseded checkpoint lines (accepted restores, §8.6) | `<data>/checkpoints/audit/superseded/` (+ mirror copy) | forever | — |
| Typed analytics tables | ClickHouse `daromadar_analytics` | 400 days (TTL; resolution B6) | `telemetry.clickhouse.analytics_ttl` |
| `audit_checkpoints` copy | ClickHouse | forever | — |
| `otel_traces`, `otel_logs` | ClickHouse `default` | 30 days (`ttl: 720h`) | collector config (spec 10) |
| Delivered outbox rows | PostgreSQL | 24 h | `outbox.retain_delivered` |
| Dead outbox rows | PostgreSQL | until `retry-dead` or manual delete | — |
| Pending outbox rows | PostgreSQL | until delivered, or trimmed above `outbox.max_pending_rows` | `outbox.max_pending_rows` |

## 19. Configuration (`daromadar.toml`)

Spec 10 §9.2 (the configuration reference that `daromadar infra render` fills in) copies these tables; where the copy
differs, this spec wins. Durations use spec 10's string form (`"2s"`, `"10m"`, `"24h"`). Paths without a leading `/` are relative to `<config>` for secrets and
to `<data>` for data directories. This spec owns the meaning and defaults of the keys below.

```toml
[audit]
checkpoint_every_events = 256
checkpoint_every        = "10m"
checkpoint_dir          = ""          # "" = <data>/checkpoints/audit
checkpoint_mirror_dir   = ""          # optional second copy; counts as a signing basis (§7.5) only outside <data>;
                                      # doctor warns (exit 14) when unset or on the data dir's volume; init offers it;
                                      # a non-empty value is refused at load (exit 78 naming m4-telemetry) until then
max_payload_size        = "16KiB"
after_queue_max         = 1000

[telemetry]
enabled          = true                                # OTLP traces/logs only; analytics are telemetry.clickhouse.enabled
otlp_endpoint    = "http://127.0.0.1:4318"             # http-proto
otlp_token_file  = "infra/secrets/otlp-bearer.token"   # required when enabled; sent as `authorization: Bearer …`
export_timeout   = "10s"
batch_max_queue  = 4096
batch_max_export = 512
batch_delay      = "5s"
export_logs      = true
log_level        = "info"
capture_content  = "no_content"                        # no_content | event_only (ContentCapture, §11)
service_name     = "daromadar"                         # resource attribute service.name
sample_ratio     = 1.0                                 # v1 accepts only 1.0 (config error otherwise): runs are traced whole

[telemetry.clickhouse]
ui_url               = "http://localhost:8123"         # console "Open ClickStack UI" link; localhost, not 127.0.0.1 (§16.3, spec 09 §3.4)
enabled              = true
url                  = "http://127.0.0.1:8123"
writer_user          = "daromadar_writer"
writer_password_file = "infra/secrets/clickhouse-writer.pass"
reader_user          = "daromadar_reader"
reader_password_file = "infra/secrets/clickhouse-reader.pass"
otel_database        = "default"
analytics_database   = "daromadar_analytics"           # substituted into the DDL files when rendered (§14.1)
manage_schema        = true
analytics_ttl        = "400d"

[outbox]
batch_size       = 500
poll_interval    = "2s"
lease            = "30s"
max_backoff      = "5m"
max_attempts     = 12
max_pending_rows = 1000000
retain_delivered = "24h"
```

`telemetry.capture_content` takes the `ContentCapture` values in snake_case; it is not a boolean.

This spec owns the `[audit]`, `[telemetry]`, `[telemetry.clickhouse]` and `[outbox]` tables (resolution A5). Every
ClickHouse key lives in `[telemetry.clickhouse]`; there is no top-level `[clickhouse]` table and no
`telemetry.clickstack_url` key. The console's "Open ClickStack UI" link (spec 09) and spec 10's `clickstack.url`
doctor check read `telemetry.clickhouse.ui_url`. With `deny_unknown_fields`, a top-level `[clickhouse]` table or a
`telemetry.clickstack_url` key is a config error (exit 78 for `serve`, spec 09 §9.2).

Sizes follow spec 10 §9.2's value rule: a string with `B|KiB|MiB|GiB`, parsed by `daromadar_types::config`, and no
unit suffix in the key name. `audit.max_payload_size` is therefore a size string (`"16KiB"` = 16,384 bytes); the
former `audit.max_payload_bytes` is an unknown key and a config error (exit 78 for `serve`).

The ClickHouse passwords and the OTLP token are kept in 0600 files rather than in tijori, so analytics keeps working
while the vault is sealed. They are infrastructure credentials, never visible to an LLM. `daromadar doctor` checks the
file modes (spec 10).

## Tests

Placement (spec 11 §3.4, decision of 2026-12-04 below): every test here runs from M2 unless it is marked with a later
milestone. Tests marked `m4-telemetry` need signing, the mirror, ClickHouse, the leak purge (§9.2), `audit
acknowledge` or `daromadar-otel`; tests of an `AuditEvent` variant run from the milestone of its first emitter (§3.4).
`AuditLog::purge_payload` (§9.1) and the verifier's purge check (§8.2 step 4) are M2 code, so contract case 9 and the
"Purge" cases below run from M2. Tests of any other feature that a later milestone builds run with that milestone;
spec 11 §3.4 "Placed later" names them.

### Fast tier (`cargo nextest run --workspace --lib`; no network, DB or containers)

`daromadar-audit`:
- Payload validation and hashing through `canon` `Value::Json`: key-order independence, nested objects, float
  rejection (`PayloadNotCanonical("float")`) at any depth, u64 above `i64::MAX`, U+0000 normalisation, empty array vs
  empty object distinct.
- Golden vectors A1–A11 of §5.5 in `testdata/golden/*.json` (inputs → expected hex), frozen: A1–A7 (A6 and A7
  are the checkpoint digests that unsigned checkpoints use) and A10 from M2; A8 and A9 (the signing key and
  `sig_msg`) at `m4-telemetry`; A11 (span id) at `m4-telemetry`, in `daromadar-otel`. A change of any encoding
  fails the test. A test also re-derives each hash with the generic `canon::decode` view and checks the domain label
  in tag 0 and the tag numbers of §5.2–§7.1.
- `seal`/`advance`: seq increments; `recorded_at` is clamped monotonic; omitting `run_id` (None) changes the hash
  (A5 vs A5b).
- Verifier (proptest; fast tier 32 cases over chains of 1..32 events, slow tier 256 cases over 1..500): random chains
  verify clean. Mutating any single header
  field or payload byte at a random seq yields a finding at that seq. Deleting a random middle entry → `SEQ_GAP`.
  Swapping two entries → `PREV_HASH_MISMATCH`.
- Checkpoints: (at `m4-telemetry`) with a fixed test seed, the
  round-trip sign/verify passes; wrong key → `CHECKPOINT_BAD_SIGNATURE`.
  From M2: full-suffix recompute after edit → `CHECKPOINT_HASH_MISMATCH`. Truncation below checkpoint →
  `CHECKPOINT_BEYOND_HEAD`. Broken `prev_digest` → `CHECKPOINT_CHAIN_BROKEN`. DB-only checkpoint →
  `CHECKPOINT_FILE_MISSING`.
- Documented non-detection (at `m4-telemetry`, because it needs a signed anchor): tail rewrite after the anchor
  passes with `unanchored_tail` reported. The test asserts this behaviour, so a change is visible. From M2 the same
  non-detection after an unsigned anchor is asserted by `verify_unsigned_checkpoints_without_keys_exit_0` below (a
  rewrite after seq N only, with `db_only_tail` reported) and by spec 11's scenario F2.
- Unsigned checkpoints with an empty key set (M2): `verify_unsigned_checkpoints_without_keys_exit_0` (no
  `keys.jsonl`, only unsigned checkpoints: exit 0, `key trust: none`, warnings `NO_CHECKPOINT` and
  `UNSIGNED_CHECKPOINT`, `unsigned_anchor` = the newest checkpoint #k at seq N, `db_only_tail` = (N+1, head),
  `unanchored_tail` = (1, head); a consistent rewrite at or before seq N gives `CHECKPOINT_HASH_MISMATCH` at #k and
  exit 9; one after seq N only is not detected and exits 0; no checkpoint at all and no checkpoint directory: exit 0;
  the directory missing while `last_checkpoint_no > 0`: exit 12); `verify_signed_line_before_signing_is_key_unknown`
  (a file line or DB row with signature fields: `CHECKPOINT_KEY_UNKNOWN`, exit 9; `--keys`, `--trust-key` and
  `--mirror-dir` exit 2 naming `m4-telemetry`); `unsigned_checkpoint_warning_aggregated` (unsigned
  checkpoints give one `UNSIGNED_CHECKPOINT` per chain with the count and range: 60 in the fast tier, 2,000 in the slow
  tier; and an Error found after the 1,000-finding cap still gives exit 9).
- Keys (at `m4-telemetry`): an unendorsed second key →
  `KEY_CHANGE_UNENDORSED`, and `--trust-key <public key>` clears it; a
  `--trust-key` given as a 16-hex `key_id` is a usage error. An endorsed key passes.
- Key file check at unseal (`KeyFile::check_against`; at `m4-telemetry`):
  matching file passes; a replaced last key, a bad `key_id`, a
  broken endorsement, a differing mirror copy, or a ClickHouse public key missing from the file → `KEY_FILE_MISMATCH`,
  signing suspended on every chain, and nothing but `KeyFile::repinned` (the `--repin` path) clears it; `--repin`
  drops the foreign entries, appends `audit.signing_key_pinned { repinned: true, dropped_entries }` and resumes
  signing. (The route's reauth and sealed-vault refusals are spec 09's tests, `repin_requires_reauth`.)
- ADV-04b key replacement (at `m4-telemetry`): replace `keys.jsonl`
  with an attacker key, rewrite the mem chain and re-sign every
  checkpoint → verify with only the local file passes (documented, asserted), with `--trust-key <real key>` fails
  with `CHECKPOINT_KEY_UNKNOWN`, and with a fake ClickHouse source holding the real key fails with
  `KEY_EXTERNAL_MISMATCH`.
- Deferred signing (at `m4-telemetry`) with `MemCheckpointStore`
  and a toggleable `CheckpointKeySource`. Sealed → unsigned lines.
  Unseal → signed in `checkpoint_no` order with correct `deferred_ms` and `basis = process_memory`. A tamper of the
  DB tail plus the unsigned file lines while sealed → not signed, `audit.verification_failed { CHECKPOINT_DB_MISMATCH }`
  appended. Unsigned checkpoints from a previous process (new signer instance, empty `CreatedCheckpoints`): with no
  external source → `audit.checkpoint_sign_skipped { UNSIGNED_UNVERIFIABLE }`, not signed; with a fake ClickHouse
  source holding equal digests → signed with `basis = clickhouse`; with a mirror inside `<data>` → not a
  basis. `rebuild_skips_unsigned_checkpoints` (`stats rebuild` re-enqueues the signed `audit_checkpoints`
  rows and none of the unsigned ones), `mirror_never_backfilled` (a mirror configured after checkpoints
  exist gets lines only for checkpoints created from then on, and an older checkpoint without a
  creation-time mirror line is skipped as `UNSIGNED_UNVERIFIABLE`), `skipped_checkpoint_reported_once`
  (checkpoints created by a process without signing, such as an M2 daemon, are skipped at the first
  unseal with one `audit.checkpoint_sign_skipped` each and not processed again at the next unseal; a
  checkpoint of a previous signing-capable process whose outbox record is still undelivered at the first
  unseal gets no event and is not signed, and at the next unseal, with its ClickHouse copy delivered, it
  is signed with `basis = clickhouse`; with ClickHouse unreachable at the first unseal, likewise; a checkpoint
  whose outbox record is dead at an unseal gets one `audit.checkpoint_sign_skipped`, and after `stats retry-dead`
  delivers its ClickHouse copy the next unseal still passes it over unsigned).
- External comparison (§8.2 step 7; at `m4-telemetry`) with a fake
  ClickHouse source and a mirror store: deleting the newest local
  checkpoint lines and DB rows → `CHECKPOINT_EXTERNAL_AHEAD` (exit 9); a changed digest → `CHECKPOINT_EXTERNAL_MISMATCH`;
  two ClickHouse rows for one `checkpoint_no` with different digests (injected outbox row) →
  `CHECKPOINT_EXTERNAL_MISMATCH`; a lagging copy → no finding; unreachable source → `EXTERNAL_UNAVAILABLE` warning,
  exit 0; `--no-compare-clickhouse` → source reported as disabled.
- Cadence with a simulated clock: 256 events trigger, 10 min with events triggers, an idle chain does not
  re-checkpoint, shutdown triggers.
- `HeadTracker`: a foreign append → `audit.head_mismatch` precedes the next event, signing is suspended and
  `hold(ws)` is true. A fresh tracker seeded from a chain whose latest
  `audit.head_mismatch` is a detection starts with the hold on (restart case). At `m4-telemetry` (with `audit
  acknowledge`): acknowledge with the matching `found_seq` appends the resolving `audit.head_mismatch`,
  clears the hold and resumes signing; a stale `found_seq` → `CONFLICT`; the `AckError` paths.
- `HeadTracker` commit rules (§6.4 rules 1–3): `daromadar-audit` tests `HeadTracker` directly with a local fake
  transaction driver only (seal, `begin`, `committed()` or drop, in-flight promotion, `IntegrityHold` for an `Effect`
  marker under a detection or the hold). The commit rules through `transition_call` run in the ControlStore contract
  (cases listed below).
- Audit integrity hold (with a fake `AuditIntegrity` over `HeadTracker`, and with spec 12's dispatcher in its own
  tests): under the hold an `Effect` call ends `tool_call.denied { reason: audit_integrity }` with no `evaluation`
  and no policy evaluation run, an approved `Effect` intent ends `tool_call.failed { error_class: reeval_blocked,
  blocked_by: audit_integrity }`, and `Read` / `IdempotentWrite` calls run normally; `effects_suspended(ws)` equals
  `hold(ws)` before the acknowledgement, and (at `m4-telemetry`) after it.
- Restore acceptance (§8.6; at `m4-telemetry`, except its last sentence on startup recovery, which runs
  from M2) with `MemAuditLog`, `MemCheckpointStore`, a fake ClickHouse source and a mirror: restore
  an older mem chain under newer checkpoints → verify exit 9 (`CHECKPOINT_BEYOND_HEAD`, `CHECKPOINT_EXTERNAL_AHEAD`);
  `acknowledge --restore` while sealed → `VAULT_SEALED`; with nothing superseded → `CONFLICT`; with an extra
  `PREV_HASH_MISMATCH` in the restored chain → refused, nothing changed; accepted → superseded lines moved to
  `superseded/`, `audit.restore_accepted` appended, checkpoint `M+1` signed with `prev_digest = digest(N)`, verify
  exit 0 with `SUPERSEDED_BY_RESTORE`, and the next checkpoint is `M+2`. `restore_accept_with_no_kept_checkpoint`:
  `N = 0`, `M ≥ 1` → both transactions commit (`last_checkpoint_at_ms` becomes non-NULL), checkpoint `M+1` is signed
  with `prev_digest = genesis_hash`, and verify is clean apart from the `SUPERSEDED_BY_RESTORE` warning; the same
  acceptance with a `prev_digest` other than `genesis_hash` → `CHECKPOINT_CHAIN_BROKEN`. A forged `audit.restore_accepted` (appended
  through the tamper handle, jump checkpoint unsigned or signed with an unknown key) → `CHECKPOINT_CHAIN_BROKEN` and
  `CHECKPOINT_EXTERNAL_AHEAD`. Startup recovery (§7.4 step 5) never inserts a file line beyond the DB head.
- Purge (from M2, with contract case 9; the leak purge that calls it is at `m4-telemetry`): a purged payload
  verifies via its record. Purge without record → `PURGE_WITHOUT_RECORD`. A record with the
  wrong `target_payload_hash`, or a `prior_purge_seq` chain that names a missing or non-purge entry →
  `PURGE_WITHOUT_RECORD`. Purging a tampered payload → `PayloadAlreadyTampered`. A second purge with a different
  `scan_id` succeeds and verifies with two records; the same `scan_id` dedupes (one record). A purged payload modified
  afterwards → `PURGED_PAYLOAD_MISMATCH`.
- Leak scan locations (§9.2 steps 2–4; at `m4-telemetry`): a JSONB
  payload with the value in a string leaf, in an object key, inside a
  JSON-escaped string and in a numeric leaf yields `MatchLocation`s with `json_path` and decoded-string `ranges`
  (the numeric leaf is replaced whole by `"[purged]"`); no `MatchLocation` field holds the value or a matched key;
  the API view holds only `{table, key, column}`; a row changed between scan and purge is counted `stale`, not
  written, and the output asks for a new `purge-scan`; `audit.leak_purge_completed.counts.stale` carries the count;
  `audit.leak_purge_completed` is not appended before the fake memory service reports the spec 15 §9.3 index fence
  and dependent-document regeneration done.
- Leak purge orchestration (§9.2; at `m4-telemetry`; fakes for
  memory, graph-store maintenance and owner pool): a fact match with
  `graph_store = "redb"` calls `compact()` once and records `physical_removal = compacted_redb`; with `"pg"` and
  owner credentials it calls `rewrite_redacted_tables` once (`rewritten_pg`); without them it records
  `pending_owner`, and `purge --physical --scan` later appends a second `audit.leak_purge_completed` with
  `rewritten_pg`; no fact match → `not_needed` and no call; a `memory_notes` match is purged whole (`memory.purged`),
  never through `redact_matches`; a `notifications` match goes through `redact_matches` and writes `data.redacted`
  with `table = notifications`.
- Catalog: every variant has a unique `event_type` matching the regex, a scope and a class; `EVENT_TYPES` equals the
  set of §4 rows (from M2, with every row); payload JSON contains no floats; an insta
  snapshot per variant (each with its variant, §3.4); no field name appears in the
  forbidden list (§3.3 rule 6).
- Catalog mapping (§4.12): a table test lists every left-hand string of §4.12 and asserts that it is either in
  `EVENT_TYPES` or mapped to one that is; the strings `tool_call.verdict`, `tool_call.finished`,
  `tool_call.settled`, `tool_call.permit_mismatch`, `auth.event`, `approval.closed`, `turn.init_gate_failed`,
  `provider.init_rejected`, `policy.evaluated`, `run.cancelled`, `memory.confirmed` and `memory.quarantine_decided`
  are NOT in `EVENT_TYPES`; `sandbox.volume_marked_trusted`, `audit.head_mismatch`, `audit.restore_accepted`,
  `control.mac_invalid`, `auth.mac_invalid` (scope `sys`, class `after`), `control.mac_rekeyed` (scope `sys`,
  class `tx`), `question.expired`,
  `question.cancelled`, `skill.enabled_changed` and the seven vault events added for spec 04 (`vault.created`, `vault.rollback_accepted`,
  `vault.integrity_alarm`, `vault.checkpoint_write_failed`, `vault.key_slots_changed`, `vault.rekeyed`,
  `vault.imported`) are. Specs 04, 05, 06, 07, 09, 12, 13, 14, 15 and 16 assert their emitted types against
  `EVENT_TYPES` in their own tests.
- Payload shapes (each case with its event's variant, §3.4): `grant.created`
  round-trips every spec 07 §11.6 constraint kind verbatim and carries `grant_digest`,
  and `once_call_id` is present iff `scope = once` (a `once` grant without it, or a `run`/`permanent` grant with it,
  is rejected);
  `question.asked`/`answered`/`expired`/`cancelled` require `notification_id` and `call_id`, `question.expired`
  requires `deadline_ms`, and `question.cancelled.reason_code` accepts only `run_cancelled` and `run_finished`;
  `turn.finished.gate` accepts exactly `passed`, `failed`, `not_reached` and `not_applicable`; `turn.finished.end`
  accepts every spec 13 `AttemptOutcome` value including `not_started`, and a `not_started` end with any usage count
  present or a `gate` other than `not_applicable` is rejected; `tool_call.failed.tool_error` is accepted only with
  `error_class = handler`, and `blocked_by` only with `error_class = reeval_blocked` (where it is required and
  accepts exactly `policy|control_mac|audit_integrity|grant_unavailable`; `evaluation` only with `policy`);
  `tool_call.executing` requires `tool_class`; `skill.enabled_changed` requires `enabled` and `via`;
  `approval.cancelled.reason_code` accepts `run_finished`; `budget.reserved` accepts the
  three turn fields all present without `aux_key`, or all absent with `aux_key` (`compact:<n>`,
  `tribunal:approval:<id>`, `tribunal:plan:<message_id>`), nothing in between; `console.reauth_succeeded`/`_failed` require
  exactly one of `session_id`, `token_id`; `console.password_changed.via` accepts `console|api|init_reset`;
  `control.mac_invalid` requires `table` in spec 07's `ControlTable` names and `status` in `invalid|missing`;
  `auth.mac_invalid` requires `table` in `api_tokens|console_sessions|console_credentials` and `status` in
  `invalid|missing`, its `AuditTarget` is `AllWorkspaces`, and a second detection of the same row in one process is
  not appended again;
  `control.mac_rekeyed` requires `table` in spec 07's `ControlTable` names and `rows`, and its `AuditTarget` is
  `AllWorkspaces` (one copy per chain);
  `vault.secret_used.sink` accepts every spec 04 `Sink::NAME` plus `leak_scan`; `vault.use_denied.reason` accepts the
  mapped name of every spec 04 `UseDenyReason` variant (a table test over the enum); `provider.status_changed.window`
  accepts `provider`; `data.redacted.table` rejects `memory_notes`.
- Ledger payloads (§4.3): `tool_call.denied.reason` accepts exactly spec 12's `DenySource` values (including
  `policy_recheck` and `audit_integrity`); `tool_call.rejected.reason` accepts only `owner`; `ToolCallApproved` has no `evaluation`
  field (deserialising a payload with one fails under `deny_unknown_fields`); `tool_call.pending_approval` with
  `from = approved` requires `previous_approval_id`, and its `reason` accepts exactly the five values of §4.3, with
  `attempt_ended` only for `from = requested`; `tool_call.failed.error_class` accepts exactly spec 12's
  `CallFailKind` values; `approval.requested.kind` accepts exactly `tool|budget|egress`. A table test walks every
  edge of spec 12 §5.2 (including `approved → pending_approval`) and asserts the event built for it is the §4.3 row
  of its target state.
- Before-class vault use (`UseGate` over a `MemAuditLog` with an injected append failure; spec 04's and spec 06's
  sink paths repeat it in their own tests): when the audit store fails before the first header, keystroke or
  child-environment write, the tool gets `audit_unavailable`, and no outbound request, fill or child spawn happens;
  `vault.use_denied { reason: audit_unavailable }` is queued as `after`. With the store working, the committed
  `vault.secret_used.version` equals the `UseRecord.version` even when a rotation commits between verification and
  delivery. `leak_scan` with a failing store builds no matcher.
- `assert_audit_log_contract!` with a `MemAuditLog` environment (§10; case 3 runs in the slow tier).
- Verify output: text and `--json` snapshots, kept as golden files under `testdata/verify/` and compared whole; exit
  codes 0 / 9 / 12 / 2 (spec 09 §9.2).

ControlStore contract cases this spec requires (`HeadTracker` commit rules through `transition_call`, §6.4 rules
1–3; spec 13's contract cases, run by `daromadar-runtime` on `MemControlStore` with its failure hook in the fast tier
and by `daromadar-store-pg` on PostgreSQL in its integration tier; spec 14 SEC-AUD-10 cites them):
- `head_mismatch_survives_rollback`: a foreign append, then a transaction that detects it and is rolled back →
  `hold(ws)` is true at once and stays true, the expected head is unchanged, the queued standalone
  `audit.head_mismatch` commits, and with that append disabled the next append detects the same foreign head again;
- `rolled_back_append_no_false_mismatch`: a normal append rolled back, then the next append → no
  `audit.head_mismatch`;
- `commit_report_race`: transaction A commits but its `committed()` runs only after transaction B has taken the
  chain lock → B promotes A's in-flight head and appends normally; A's late `committed()` is a no-op;
- `effect_marker_refused_on_detecting_tx`: a foreign append, then `transition_call(.., Executing)` for an `Effect`
  call → `StoreError::StaleState { entity: "audit_chain", .. }`, no `tool_call.executing` and no `grant.consumed`
  committed, `audit.head_mismatch` committed alone, and the caller's follow-up records
  `tool_call.failed { error_class: reeval_blocked, blocked_by: audit_integrity }`; the same with the hold already on
  (detection committed earlier) → refused the same way; an `IdempotentWrite` marker under the hold commits.

`daromadar-otel` (at `m4-telemetry`, except the `daromadar_types::usage` item, which runs from M2; until then the crate
holds only `OutboxRecord` and `AnalyticsTable` and is inactive in `xtask/src/crates.rs`):
- `semconv::genai` constants equal the strings listed in [research: clickstack Q3b] (a table test that fails if
  anyone edits one string without the other); `semconv::resource` constants equal `service.name`,
  `service.version`, `service.instance.id`, and `cargo xtask dag` (spec 00) finds no `opentelemetry-semantic-conventions`
  edge in the workspace.
- `daromadar_types::usage` (run in `daromadar-types`' fast tier): `normalise` table per provider (inclusive/exclusive
  cache, reasoning); `Unavailable` preserved; `normalise` maps `cost_usd_micros` to `cost_estimate_usd_micros`; the
  `delta` table has a cost column (`cost_usd_micros` is differenced like the token fields) and `delta` returns
  `None` on a decrease of any field, cost included; `cache_read ≤ input` after
  normalisation; `Usage::source()` rule; `uncached_input_tokens()` with missing cache fields.
- `RecordingTelemetry` scenario (simulated run with two turns, one approval, one egress denial) checks span names,
  kinds, parents and attribute keys against §12.3. No content attribute key appears with `NoContent`, and exactly
  one `gen_ai.client.inference.operation.details` event appears with `EventOnly`.
- `OtelTelemetry` with the SDK in-memory exporter: explicit start/end times are honoured; trace id = run id.
  **Probe:** in-memory exporter availability under the SDK's testing feature in 0.33.
- Outbox consumer with `MemOutboxSource` + `FakeSink` (simulated clock, seeded entropy):
  - delivered rows get marked;
  - transient errors follow the exact backoff sequence;
  - bisection isolates one poison row, which goes dead after `outbox.max_attempts` (12);
  - `prune_delivered` removes delivered rows older than 24 h and keeps younger ones;
  - crash between insert and mark → duplicate insert, and `FakeSink` with ReplacingMergeTree semantics yields one
    row per entity at the max version (MergeTree semantics for `audit_checkpoints`: both rows kept, same digest);
  - an out-of-order commit (lower id becomes visible later) is still delivered;
  - backlog trim order and the audit-checkpoint exemption;
  - sink down for 1 simulated hour → producers never error.
- Row/DDL alignment: parse the column names from the `.sql` files (simple tokenizer) and assert they equal the
  serde field names of each row struct plus `event_id`/`version`.
- DateTime64 string formatting from ms (epoch, leap-day, negative rejected).
- OTLP exporter headers: with a token file, every export carries `authorization: Bearer <token>`; a missing token
  file → `NoopTelemetry` and a warning; the token never appears in a log line or attribute.
- Config: `capture_content` accepts `no_content|event_only` and rejects booleans; `sample_ratio != 1.0` is a config
  error; durations parse in spec 10's string form; `[telemetry.clickhouse] ui_url` loads (default
  `http://localhost:8123`); a top-level `[clickhouse]` table and `telemetry.clickstack_url` are unknown-key errors;
  `audit.max_payload_size = "16KiB"` loads as 16,384 bytes, `"16KB"` is a parse error, and `audit.max_payload_bytes`
  is an unknown-key error.
- `LlmTurnRow` for an auxiliary call has `purpose = compaction | tribunal_review`, `attempt = 0` and its own `turn_id`.
- The S4-under-S2 parent check with the runtime dispatcher is not a `daromadar-otel` test (the crate cannot depend
  on `daromadar-runtime`): it is spec 12's `spans_match_spec08_catalog` (`RecordingTelemetry`), for both an MCP
  call and an API-provider call.
- Forecast: linear burn → exact `exhausts_at`; reserve 0.8 gives limit 0.8, not 0.2; reserve 1.0 gives limit 1.0;
  a provider missing from the reserve map uses 1.0; flat or negative slope gives `Ok` with `exhausts_at = None`;
  `u_last >= limit` gives `Exhausted`; fewer than 3 points → `InsufficientData`; token-history median.
- Analytics SQL: insta snapshots of each file; the parameter builder rejects unknown params.

### Slow tier (`slow` nextest profile)

- Proptest with 10,000 cases on verifier mutation detection; a 1,000,000-event mem chain verifies (also benchmarks
  the §8.2 target).
- Concurrent `MemAuditLog` stress: 64 tasks × 10,000 events, gapless.
- Contract case 3 on `MemAuditLog` (32 appenders × 50 events), from the `slow` submodule of
  `assert_audit_log_contract!` (§10).

### Integration tier (`tests/`, gated by env vars; `DAROMADAR_IT_REQUIRED=1` turns a missing service into a failure)

- `DAROMADAR_IT_PG_URL`:
  - `assert_audit_log_contract!` with a `PgAuditLog` environment and a tokio `runner` (§10), every case, case 3
    included;
  - 16 connections appending concurrently → gapless, verified;
  - a `ControlStore` transaction that locks a run row and appends audit events while another transaction appends to
    the same chain → no deadlock (lock-order test; in `daromadar-store-pg`'s integration target);
  - `daromadar_app` UPDATE/DELETE on `audit_events` → permission error or trigger rejection;
  - `audit_events` CHECK accepts every string of `EVENT_TYPES` (including `tool_call.*`, whose first segment has an
    underscore);
  - `audit_payloads` guard: an UPDATE of `payload` without `purge_seq`, a second purge whose `purge_seq` is not
    greater than the current one, an UPDATE that leaves one of the five purge columns NULL or drops `"_purged": true`,
    or `payload = NULL` → rejected; a second purge with a greater `purge_seq` and all five columns set succeeds;
    `audit_checkpoints` guard: changing `digest`/`seq`, or a second signature update → rejected; an
    unsigned insert (four signature columns NULL) succeeds; a partial signature → CHECK violation;
  - `telemetry_outbox` (at `m4-telemetry`): `id` is allocated by identity
    in commit-independent order; the claim SQL of §15.2 with two
    concurrent consumers never returns one row twice;
  - JSONB round-trip re-hash for every catalog fixture;
  - golden vectors A1–A7 reproduced by `PgAuditLog` for the fixture chain;
  - `daromadar audit verify` binary (in `daromadar-cli`'s integration target, spec 00 §8 / resolution A12) on a DB
    tampered with by SQL (as owner) → exit 9 with the expected code; with the database stopped → exit 12; on a
    fresh installation with unsigned checkpoints and no `keys.jsonl` → exit 0 (spec 11 §3.4 scenarios A, B and F2).
- `DAROMADAR_IT_CLICKHOUSE_URL`:
  - apply the migrations twice (idempotent);
  - insert every row struct, then insert the same rows again → `SELECT count() … FINAL` equals the entity count;
  - a higher `version` replaces the earlier one (ReplacingMergeTree tables); in `audit_checkpoints` both rows stay
    and `daromadar_writer` cannot `ALTER TABLE … DELETE`, `TRUNCATE TABLE daromadar_analytics.audit_checkpoints` or
    `DROP` it (privilege error), and `ALTER TABLE daromadar_analytics.audit_checkpoints MODIFY TTL
    toDateTime(created_at) + INTERVAL 0 SECOND` and `CREATE OR REPLACE TABLE daromadar_analytics.audit_checkpoints …`
    also get a privilege error, with the row count unchanged; `MODIFY TTL` succeeds on the four TTL tables and
    `ADD COLUMN` succeeds on every analytics table;
  - the collector with `create_schema: true` starts against a fresh ClickHouse as `daromadar_writer`, and
    `default.otel_traces_trace_id_ts_mv` exists afterwards;
  - `daromadar_reader` can `SELECT` from `daromadar_analytics.*`, `default.otel_traces` and `default.otel_logs`, and
    any `INSERT` by it fails;
  - verify against a real ClickHouse copy: delete the newest local checkpoint lines and DB rows → exit 9
    `CHECKPOINT_EXTERNAL_AHEAD` (spec 14 SEC-AUD-05);
  - TTL accepted;
  - the DateTime64 string format round-trips;
  - each analytics query on a fixture dataset returns the expected numbers (cache ratio with mixed null rows, a loop
    fixture, friction with two rules per approval);
  - lightweight `DELETE` on `otel_traces` (Probe §9.2);
  - restore acceptance (§8.6) with PostgreSQL and ClickHouse: restore an older dump of the fixture chain, verify →
    exit 9 `CHECKPOINT_EXTERNAL_AHEAD`; `audit acknowledge --restore` → verify exit 0 with `SUPERSEDED_BY_RESTORE`,
    while the ClickHouse rows of the superseded range are still present;
  - an HTTP GET on the `DAROMADAR_IT_CLICKHOUSE_URL` host returns the embedded UI (Probe §16.2).
- `DAROMADAR_IT_OTLP_URL` (collector OTLP/HTTP endpoint) with `DAROMADAR_IT_OTLP_CAPTURE` (path of the collector's
  file-exporter capture), the variables spec 11 §5.3 lists; there is no `DAROMADAR_IT_OTELCOL`:
  - the collector behind `DAROMADAR_IT_OTLP_URL` runs spec 10's rendered config (the CI step renders it), so the
    tests below exercise that config;
  - an OTLP export without the bearer token → 401; with it → 2xx;
  - a span from `OtelTelemetry` appears in the `DAROMADAR_IT_OTLP_CAPTURE` file with attribute
    `gen_ai.usage.input_tokens`; when `DAROMADAR_IT_CLICKHOUSE_URL` is also set, it also arrives in
    `default.otel_traces` with `SpanAttributes['gen_ai.usage.input_tokens']`;
  - SIGTERM path flushes within 5 s.
- End-to-end (spec 11 M4 acceptance): stop ClickHouse during a run → the run completes and the backlog grows;
  restart → the backlog drains; `stats usage` shows the turn once.

## Out of scope for v1

- Audit retention pruning (truncating an anchored chain prefix): v1 keeps audit rows forever.
- OTLP over TLS to a remote collector, and OTLP gRPC.
- OTel metrics export (`gen_ai.client.*` histograms).
- Full ClickStack app (dashboards, alerts): it requires MongoDB or an untested FerretDB setup
  [research: clickstack C3].
- Rebuilding `egress_events` from PostgreSQL.

## Decisions taken in this spec

- The entry hash is plain SHA-256 per brief §10, not HMAC. HMAC was suggested by the plan and [consult: agy Q15].
  Signed external checkpoints supply the keyed element, and the chain stays verifiable while the vault is sealed and
  by anyone holding only the public key.
- Ed25519 comes from `ed25519-dalek`, as spec 00 row 18 and its verified-lines row (`tijori-core, daromadar-audit`)
  list and as tijori-core already uses. `daromadar-audit` has no `ring` dependency; `ring` stays the rustls provider
  only (spec 00). SHA-256 comes from `sha2`. No new crypto crate.
- `ed25519-dalek` is used with feature `zeroize` only. §1 first said `std` and `zeroize`, but the pinned 3.0.0 has no
  `std` feature; probe PZ-08-2 is recorded as `changed` together with spec 00's PZ-00-6, and the API names of §1
  are unchanged.
- Every hashed or signed encoding is spec 00's `canon`: domain in tag 0, fields from tag 1, `None` omitted via
  `opt_field`, payload as one `Value::Json` (`jv`) field, `u16` widened to `U32`. Floats are rejected by payload
  validation before encoding, not by a separate encoding. The earlier own `cvalue` format is deleted. Test vectors
  A1–A11 (§5.5) are normative.
- Spec 08 owns every `event_type` string (§4, with the §4.12 mapping of names other specs used). Call-ledger events
  are one per target state (`tool_call.<state>`), matching brief §4 and spec 12's transition table, instead of a
  combined `tool_call.verdict`/`tool_call.finished`. Policy evaluations have no event of their own; the
  `evaluation` object is embedded in the outcome event. Turn attempts are `turn.started/finished/abandoned`; provider
  turn events of spec 05 are folded into them; every lockdown failure is `provider.lockdown_violation` with a
  `phase`. A cancel is `run.finished { status: cancelled }`.
- The ledger events follow spec 12 §5.2, which owns the call ledger (spec 07 §13.4 agrees; spec 13 §7.1 is
  generated from it). `settle_approval` evaluates no policy, so `tool_call.approved` carries no `evaluation` and
  `tool_call.rejected.reason` is `owner` only. The execution re-check's evaluation goes on the event of its outcome:
  `tool_call.allowed`/`executing` (Proceed), `tool_call.denied { reason: policy_recheck }` (inline) or
  `tool_call.failed { error_class: reeval_blocked | binding_changed }` (after approval), and
  `tool_call.pending_approval { from: approved, reason: needs_new_approval }` for a re-approval, which carries the
  new `approval_id` and `previous_approval_id`. `approval.requested.kind` is `tool|budget|egress` (spec 13 CHECK),
  and the ClickHouse `approvals` table gains `approval_kind` with a nullable `call_id`.
- "tx with" names spec 13's store methods: `TurnStore::begin_turn`, `end_turn`, `abandon_turn`,
  `LedgerStore::insert_call`/`transition_call`, `ApprovalStore::settle_approval`.
- The draft type is `NewAuditEvent` everywhere (specs 12 and 13 called it `AuditDraft`).
- Spec 06's unprefixed names become `egress.events_dropped` and `vault.secret_possibly_exposed`, so every
  event_type has a namespace and matches spec 13's CHECK regex.
- Memory audit payloads carry `content_sha256`, never content (spec 15 §15 said "plus content in `audit_payloads`";
  that is not done). Model-supplied text (forget reasons, questions, answers) is stored as a digest.
- The normalised usage type is `daromadar_types::usage::Usage` with spec 05's per-field `UsageField` and the GenAI
  names `cache_read_input_tokens`, `cache_write_input_tokens`, `reasoning_output_tokens`. It replaces spec 05's
  `Usage` field names, spec 07's `NormalisedUsage` and this spec's `TurnUsage`; `normalise`, `delta`,
  `CacheAccounting` and `ReasoningAccounting` live with it. This adds a `usage` module to `daromadar-types` (spec 00
  row 17 must list it).
- Checkpoint signing key label `daromadar.audit-checkpoint-sign/v1`, built with tijori `HostKeyLabel::parse`. The
  daemon passes it in `RekeyOptions.export_previous` on every host_root rotation, so the new key is endorsed by the
  old one.
- `keys.jsonl` is checked against the vault-derived key on every unseal; a mismatch suspends signing
  (`KEY_FILE_MISMATCH`). The public key is exported with every signed checkpoint (file, DB, ClickHouse, mirror).
  `--trust-key` takes a full public key, not a `key_id`.
- Deferred signing signs a checkpoint only with a basis outside the database and `<data>`: a digest held in this
  process's memory, the ClickHouse copy, or a mirror outside `<data>`; otherwise `UNSIGNED_UNVERIFIABLE`.
- Checkpoints are built from the `HeadTracker` head, not a fresh DB read.
- `audit verify` compares with ClickHouse and the mirror by default (`--no-compare-clickhouse` to skip); an external
  checkpoint ahead of or different from the local one is an Error; an unreachable source is a Warning.
- ClickHouse `audit_checkpoints` is a plain `MergeTree`, not `ReplacingMergeTree`, so an outbox row injected by a
  database writer cannot replace the genuine copy; the verifier reads all rows and requires one digest per
  checkpoint. This departs from brief §10's "ReplacingMergeTree dedupe" for this one table, for that reason.
- `audit_payloads` keeps a JSONB payload with `payload_hash`, `payload_version`, `purge_seq`, `purge_reason`,
  `purged_by_actor_id`; a purge writes redacted JSON, never NULL. A payload can be purged again by a later scan: the
  guard requires a strictly newer `purge_seq`, each `audit.payload_purged` names its predecessor
  (`prior_purge_seq`) and the hash of the payload it wrote (`redacted_payload_hash`), and the verifier walks that
  chain and checks the stored payload against the newest record (`PURGED_PAYLOAD_MISMATCH`). `AuditError::AlreadyPurged`
  is removed; a repeat with the same `(target_seq, scan_id)` returns the existing receipt. `audit_checkpoints` is keyed
  `(chain_id, checkpoint_no)` with nullable, set-once signature columns (§5.4).
- `telemetry_outbox` uses `id` identity (the ClickHouse version), `event_id` UNIQUE, `target`, `entity_id`, `row`;
  the record type is `OutboxRecord` (spec 13's `OutboxDraft` is this type). This spec owns the consumer numbers:
  delivered rows kept 24 h, dead after 12 attempts.
- Exit codes follow spec 09 §9.2: `audit verify` 0 / 9 (tamper evidence) / 12 (could not verify) / 2;
  `stats` 0 / 12 (analytics unavailable) / 2.
- The collector requires the bearer token (`bearertokenauth`, token file `<config>/infra/secrets/otlp-bearer.token`),
  which the OTLP exporter sends. Collector file, ClickHouse users and secrets are spec 10's (`daromadar infra
  render`); this spec lists only its requirements and the privileges it needs (writer without delete rights on
  `daromadar_analytics`, `MODIFY TTL` only per table on the four TTL tables because `MODIFY TTL` deletes rows, and
  `CREATE VIEW` on `default.*` for the exporter's `create_schema` materialized view; reader `SELECT` only). Spec 10's users table grants exactly §16.3's rows, and a doctor
  check plus an integration test require the writer's `TRUNCATE` of `audit_checkpoints` to fail.
- Config tables owned here: `[audit]`, `[telemetry]` (`otlp_token_file`, `capture_content = no_content |
  event_only`), `[telemetry.clickhouse]` (every ClickHouse key plus `ui_url`), `[outbox]`; durations and sizes as
  unit strings, so the payload limit is `audit.max_payload_size = "16KiB"` (the former `max_payload_bytes` is an
  unknown key).
  Following resolution A5, the UI link key is `telemetry.clickhouse.ui_url`, default `http://localhost:8123`; the
  former top-level `[clickhouse]` table and `telemetry.clickstack_url` key are removed (unknown keys), and specs 09
  and 10 read `telemetry.clickhouse.ui_url`. All ClickHouse keys moved into the same sub-table so there is one
  ClickHouse table, not two.
- The collector integration tests are gated by spec 11 §5.3's `DAROMADAR_IT_OTLP_URL` / `DAROMADAR_IT_OTLP_CAPTURE`;
  the earlier `DAROMADAR_IT_OTELCOL` is removed, because CI never set it and the tests skipped silently.
- `seq` starts at 1 with `audit.chain_created`; `prev_hash(1)` is the genesis hash. `chain_id` is distinct from
  `workspace_id`, mapping 1:1.
- Scope `sys` events are fanned out to every workspace chain in one transaction.
- Three write classes (`tx`, `before`, `after`). `vault.secret_used` and `tool_call.executing` must commit before the
  action; `vault.secret_used` commits in `UseGate::before_use` (spec 04 §11.2 step 9), with the `version` tijori
  supplies in `UseRecord`, for every sink including `leak_scan`.
- The chain-head lock is always taken last, with several chains locked in ascending `chain_id`.
- `HeadTracker` detects foreign appends while the daemon runs. Per resolution B6 a detection fails closed for
  `Effect` tools: the workspace enters the audit integrity hold, checked by the runtime dispatcher before policy
  evaluation (spec 12 §6.2 step 4c, `DenySource::AuditIntegrity`; spec 07 §13.6 says it is not a policy
  `DenyReason`), recorded as `tool_call.denied { reason: audit_integrity }` without an `evaluation`, and in
  `exec:{id}` as `tool_call.failed { error_class: reeval_blocked, blocked_by: audit_integrity }`. `Read` /
  `IdempotentWrite` keep working, checkpoint signing is suspended, and both last until the owner runs
  `daromadar audit acknowledge` (re-auth) after `audit verify` passes. Spec 12's `AuditIntegrity::effects_suspended`
  is implemented in `daromadar-runtime` for `HeadTracker` as `hold(ws)`. The earlier
  `tool_call.denied { reason: policy, evaluation.deny_reason: audit_integrity }` is replaced (specs 07, 12, 14, 16
  agree; spec 07 has no `audit_hold` input and no `DenyReason::AuditIntegrity`). The doctor check is spec 10 §8.1's
  `audit.integrity` (the earlier name `audit.head` is retired; spec 14 INV-14 uses the same id). The hold is derived from the chain (latest `audit.head_mismatch` is a detection), so it survives
  restarts. The acknowledgement stays a second `audit.head_mismatch` with equal expected/found fields rather than a
  new event type.
- `HeadTracker` changes its expected head only after the owning transaction commits (`PendingHead::committed()`; a
  dropped `PendingHead` changes nothing), and promotes an in-flight head it finds committed in the DB under the
  chain lock, so a commit-to-report gap gives no false mismatch. A detection sets the hold in memory at once and is
  appended alone if its transaction does not commit, so a rollback can neither lose a detection (fail-open) nor
  invent one. A transaction carrying an `Effect` `tool_call.executing` is refused (`AuditError::IntegrityHold` →
  spec 13 `StoreError::StaleState { entity: "audit_chain", .. }`) when it detects a mismatch or the hold is already
  on, closing the gap between the dispatcher's step 4c / §7.5 step 0 check and the marker commit; the caller records
  `tool_call.failed { reeval_blocked, blocked_by: audit_integrity }` (spec 12's `allowed`/`approved →
  failed(ReevalBlocked)` edges, which must list the hold as a cause). For this, `tool_call.executing` carries
  `tool_class`.
- `tool_call.failed.blocked_by` gains `grant_unavailable` (failed once-grant consumption, spec 12 §7.5 step 4) and is
  required whenever `error_class = reeval_blocked`; spec 12 §7.5 maps each step to its value (§4.3 table).
- Round-3 catalog additions: `skill.enabled_changed` (resolution B7 makes skill enablement authority-bearing; spec 13
  `set_skill_enabled`'s `emit`, spec 12 §14, spec 09 `skills remove`); `approval.cancelled.reason_code`
  `run_finished` for the pending egress cards that spec 12's `finish:{n}` transaction closes; `approval.expired` also
  covers spec 13's stale egress-card settle and `expire_stale_egress_cards`.
- `audit.checkpoint_mirror_dir` stays optional (resolution B6); `daromadar doctor` warns (exit 14) when it is unset
  or on the same volume as the data dir, and `daromadar init` offers it (spec 10). Analytics retention stays 400 days.
- Resolution A7's additions are in the catalog: `sandbox.volume_marked_trusted` (B9) is new; `grant.created` carries
  spec 07's full `constraint` object and `grant_digest`; the others (`turn.abandoned`, `question.*`,
  `run.status_repaired`, `skill.registered`, `context.compacted`, `session.resume_failed`, `grant.consumed`,
  `budget.breaker_open`, `egress.events_dropped`, `vault.secret_possibly_exposed`, `audit.head_mismatch`, the spec 15
  `memory.*` rows) were already rows. The round-2 additions are in the next bullets. `tool_call.settled`, also listed in A7, is not a row: spec 12's current text
  (§5.2 tests, D-33) emits no `tool_call.settled`, and the transition it named (`approved → pending_approval`) is
  `tool_call.pending_approval { from: approved }`, so a second name for one transition would break the
  one-event-per-transition rule. It stays in §4.12 as a mapped name.
- Question events use `notification_id` as the question id (resolution A3) and carry the `ask_user` `call_id`.
  Spec 12's request to name the field `question_id` was not taken: it is the same `NotificationId` value, spec 09's
  request and answer route use `notification_id`, and two names for one field would break the
  one-string-per-concept rule (§4.12 maps `question_id`).
- More catalog rows requested by other specs (A7): `control.mac_invalid` (ws/after; `table`, `row_id`, `status`
  `invalid|missing`, once per row per process; specs 07, 13, 14); the spec 04 vault events `vault.created`,
  `vault.rollback_accepted`, `vault.integrity_alarm`, `vault.checkpoint_write_failed`, `vault.key_slots_changed`,
  `vault.rekeyed`, `vault.imported` (all sys/after through the observer), plus the `oauth2_refresh` / `leak_scan`
  sinks and spec 04's remaining `UseDenyReason`s; `audit.restore_accepted` (§8.6). `vault.secret_used` is committed
  in `UseGate::before_use` (spec 04 §11.2 step 9; spec 04 §19 item 10), before any delivery exists, and its
  `version` is tijori's `UseRecord.version`. Committing inside the sink closure was dropped: the closure's delivery
  types carry no version, and a separate head lookup could record the wrong version across a rotation.
  `audit_unavailable` is now spec 04's `UseDenyReason::AuditUnavailable`. `tool_call.denied.reason` gains
  `audit_integrity`, `tool_call.failed` gains `blocked_by`, `run.status_repaired.engine_state` may be `missing`,
  `provider.failover` shares `TurnStore::begin_turn`'s transaction, `provider.status_changed.window` gains
  `provider`, `budget.reserved`'s turn fields are optional for auxiliary reservations, the console reauth events
  carry `session_id?` / `token_id?` (API reauth has no session and is a `before` append), and
  `console.password_changed.via` gains `api`. `sandbox.volume_marked_trusted` names its bits `cleared_taint_bits`
  (spec 09's wording) and keeps spec 06's `via`.
- Round-2 resolution-sheet catalog additions (A7):
  - `control.mac_rekeyed { table, rows }` for the host-root rotation's per-table `remac_rows` transaction (specs 04,
    07 §9.5, 12 §17.6, 13 §6.10, 14 INV-21 / SEC-POL-06 already emitted it). Two reviews asked for it, one as
    `ws/tx` and one as `sys/tx`; it is `sys/tx`, because one `remac_rows` transaction rewrites the rows of every
    workspace and `policy_versions` has no workspace, so a single-chain `ws` event could not name its chain.
  - `question.expired` (`settle_question` from `answer_settle:{q}`) and `question.cancelled { reason_code:
    run_cancelled }` (spec 13 `request_cancel` now closes the run's open questions in its transaction, spec 12 §16
    step 1), so every `notifications.response_state` transition has an event.
  - `turn.finished.end` gains `not_started` (spec 13 `AttemptOutcome::NotStarted`, the attempt whose budget
    reservation was rejected before spawn, spec 12 §4.2 step 7). It has no usage and no `llm_turns` record. The end
    vocabulary is spec 13's `AttemptOutcome`, not spec 05's harness `TurnEnd`.
  - `daromadar audit pubkey --repin` is reached through `POST /api/v1/audit/pubkey/repin` (spec 09 §3.6, §7.2,
    §9.3), the only way to clear `KEY_FILE_MISMATCH`.
- Cross-review round 3 (verified fixes):
  - `grant.created` gains `once_call_id?` (required iff `scope = once`): a once grant names the call it was approved
    for, because a sibling call with the same `call_digest` must not match it.
  - `budget.reserved` gains `aux_key?` (present iff the turn fields are absent; `compact:<n>`,
    `tribunal:approval:<id>`, `tribunal:plan:<message_id>`, spec 07 §12.3), so an auxiliary reservation is
    identifiable for recovery.
  - New `auth.mac_invalid` (sys/after; `table` `api_tokens|console_sessions|console_credentials`, `row_id`,
    `status`; once per row per process; `audit_alert` notification), the authentication-table counterpart of
    `control.mac_invalid`, because a database writer (ADV-04a) could otherwise mint a token, session or credential.
  - `turn.started.session_mode` is `resume|replay` (spec 13's CHECK); `fresh` was the spec 05 directive, not a mode.
    `session.resume_failed` shares `end_turn` of the failed `resume` attempt; the retry is a new `replay` attempt
    row, because `session_mode` is immutable.
  - Checkpoint writes set `last_checkpoint_at_ms`; a restore acceptance sets it when NULL; `digest(0) :=
    genesis_hash`, so a restore to a database without a checkpoint (`N = 0`) can be accepted.
  - `RawUsage` gains `cost_usd_micros` (normalised to `cost_estimate_usd_micros`, differenced by `delta`); Claude's
    `total_cost_usd` is cumulative over a resumed session while its token fields stay per process until P-CL-05
    passes (it passed on 2026-11-30: the token fields are cumulative too, spec 05 §9.2). Codex usage is a
    thread-cumulative total (spec 05 §9.2 rules 2 and 4b).
  - The quota forecast limit is the provider's `reserve_utilization` itself (spec 05 §10.4), passed per provider;
    `1 − reserve` was wrong. Flat or negative slopes give `Ok`, `u_last ≥ limit` gives `Exhausted`.
  - Committed `before` / `after` and `sys` fan-out appends publish `AuditChanged { ws }` (spec 09 §8.3).
  - ClickHouse writer: `CREATE VIEW` on `default.*` for the exporter's materialized view, and `MODIFY TTL` only per
    table on the four TTL tables, never on `audit_checkpoints` (`MODIFY TTL` deletes rows).
  - Test placement: `HeadTracker` commit rules through `transition_call` are ControlStore contract cases
    (`daromadar-runtime` on `MemControlStore`, `daromadar-store-pg` on PostgreSQL); the S4 parent check is spec 12's
    `spans_match_spec08_catalog`; the `audit verify` binary test is in `daromadar-cli`'s integration target
    (resolution A12).
- The resource keys `service.name`, `service.version`, `service.instance.id` are own constants in
  `daromadar_otel::semconv::resource`; `opentelemetry-semantic-conventions` is not used at all (spec 00 §12).
- The S4 parent lookup (`turn_attempt_id → TraceContext`, held by spec 12's `AttemptRegistry`) is done by the
  runtime's dispatcher, not by `daromadar-mcp`, which depends on `daromadar-types` only for dispatch (spec 00 R12,
  resolution A1).
- `tool_call.permit_mismatch` (spec 16) is `tool_call.failed { error_class: handler, tool_error: permit_mismatch }`;
  `tool_error` carries spec 16's `ToolErrorKind` for every handler failure, so no extra event type is needed.
- `llm_turns` gains a `purpose` column (`turn | compaction | tribunal_review`, the last named after spec 12's
  workflow) for spec 12 D-10 auxiliary model calls, which have no `turns` row; such rows use a fresh id as `turn_id`,
  the `turn_no` they precede or review, and `attempt = 0`.
- New spans S11 `daromadar.memory.remember`, S12 `daromadar.memory.index_batch` and the S10 attributes spec 15 asked
  for; S13 `daromadar.mcp.request` replaces spec 16's `mcp.request` (custom names carry the `daromadar.` prefix);
  spec 16's metrics become in-process counters, since v1 exports no OTel metrics.
- The `event_type` regex of §3.1 is the one spec 13's CHECK must use; spec 13's `^[a-z]+(\.[a-z_]+)+$` rejects every
  `tool_call.*` type. `audit_checkpoints` needs a `public_key` column (part of the set-once signature group); spec
  13's `exported_at_ms` is accepted as informational.
- Checkpoint digest excludes the signature, which allows deferred signing. Checkpoints form their own digest chain.
  The external file is written before the DB row. Files are at `<data>/checkpoints/audit/<workspace_id>.jsonl`,
  keys in `keys.jsonl`. The first key is trusted on first use. An optional mirror directory is supported.
- Cadence defaults: 256 events / 10 min / shutdown / on demand.
- `daromadar audit verify` runs in the CLI directly against PostgreSQL, files and (by default) ClickHouse, without
  the daemon or vault.
- Purge redacts substrings and keeps `payload_hash`. Scanning happens in PostgreSQL only; the secret is never sent to
  ClickHouse, and affected traces are deleted by run trace id. The scan keeps value-free `MatchLocation`s (JSON path
  by member ordinal, byte ranges from tijori `LeakMatch`, `content_sha256`) in daemon memory, because the matcher is
  zeroized before `purge` runs and the replacement cannot be recomputed later; JSONB is scanned per decoded string
  leaf and key, not as `payload::text`. `purge` applies each location by compare-and-swap on `content_sha256` and
  counts changed rows as `stale` instead of writing them. `audit.leak_purge_completed` waits for spec 15 §9.3's index
  fence and dependent-document regeneration. Memory facts are purged through spec 15's
  `MemoryService::purge`, which calls spec 03's one host redaction API,
  `Space::redact_version(version: FactVersionId, ticket: RedactTicket)` (spec 03 §4.8, resolution A9), replacing the
  literal object, `provenance.source_id` and the provenance attribute values. `memory_notes` are purged whole, never
  substring-redacted, so `data.redacted.table` is `messages|tool_calls|notifications|artifacts` (spec 13
  `redact_matches` covers the first three), and the scan includes `notifications`.
- Physical removal after a leak purge is part of the purge (§9.2 step 4), because a redaction overwrites in place and
  spec 14 SEC-MEM-09 byte-searches the silsila rows and the redb file: `RedbGraphStore::compact()` for the redb graph
  store (the daemon holds the file); `silsila_pg::rewrite_redacted_tables(owner_pool)` for the pg graph store, run by
  the daemon with `db.owner_url` credentials when they are configured and readable (the migration orchestrator's
  credentials), otherwise left as a pending owner step (`physical_removal = pending_owner`) that
  `daromadar audit purge --physical --scan <id>` completes from the CLI as `daromadar_owner` (through
  `daromadar_daemon::offline`, exit 3 without a running daemon). Spec 09 §9.3.7 lists the flag, and `audit
  acknowledge --restore (--workspace <id> | --all)` beside the `--workspace`/`--seq` form, with this spec's exit codes.
- A legitimate PostgreSQL restore is accepted with `daromadar audit acknowledge --restore` (§8.6, re-auth, vault
  unsealed): the superseded checkpoint lines move to `<data>/checkpoints/audit/superseded/`, the new event
  `audit.restore_accepted` is appended, and the next checkpoint `M+1` jumps over the superseded numbers with
  `prev_digest = digest(N)` and is signed at once; `digest(0) := audit_chains.genesis_hash`, so a restore to a
  database with no checkpoint (`N = 0`) also works, and the acceptance sets `last_checkpoint_at_ms` when it was
  NULL. The verifier honours the jump and skips the superseded external rows
  (Warning `SUPERSEDED_BY_RESTORE`) only when that checkpoint is signed with a trusted key, so a database writer cannot
  use a forged acceptance to hide a rollback. Checkpoint numbers are never reused, so ClickHouse rows (which nobody may
  delete) never collide. This answers spec 10 §10.3 step 5.
- `trace_id = run_id`, with a deterministic root span id. Approval waits are recorded spans with explicit times.
- The `Telemetry` trait wraps OTel so that runtime tests use `RecordingTelemetry`. GenAI spans use the OTel API
  directly, and `tracing-opentelemetry` only carries diagnostic spans.
- No metrics export. Logs are exported via `opentelemetry-appender-tracing`.
- Canonical usage semantics are the semconv ones: input includes cache, output includes reasoning. Adapters declare
  their accounting, and per-provider assumptions are probes.
- ClickHouse: dedupe uses `ReplacingMergeTree(version)` with `version = outbox id` and the entity id last in an
  immutable sorting key; queries use `FINAL`. The brief's "ReplacingMergeTree(event_id) dedupe" is implemented this
  way, because the engine parameter is a version column and the dedupe key is the sorting key. Each row still
  carries its `event_id`.
- The outbox carries full-row entity snapshots (upserts), not per-event deltas. The claim uses no watermark.
- Backlog trim order puts egress first, and checkpoints are never trimmed. `stats rebuild` restores the other tables.
- OTel tables stay in ClickHouse database `default` (the ClickStack convention). Typed tables are in
  `daromadar_analytics`.
- The collector is upstream `otelcol-contrib`, loopback only, bearer-authenticated.
- The ClickHouse passwords and OTLP token are in 0600 files, not in tijori, so analytics works while sealed.
- Retention: analytics 400 days, OTel 30 days, delivered outbox 24 h, audit forever.
- Forecast math runs in Rust (pure); SQL only fetches points.
- Approval friction suggests grants or `policy.toml` edits, never generated Cedar permit text.
- `egress_events` store the host only (no path or query).

- Step P additions (2026-11-30; F1 to F7 in spec 11 decision 55): `turn.finished.gate` gains `failed` and `not_reached`,
  because a Claude attempt ends after the prompt whether or not its init gate passed (spec 05 §5.5);
  `tool_call.pending_approval.reason` gains `attempt_ended` for an inline wait that the closed gate parks (spec 12
  §7.2); `run_finished` also closes the pending approvals and open questions of a run that ends failed, which a refusal
  makes possible (spec 12 §4.4).

- `provider.lockdown_violation` comes from the runtime in `end_turn` and from the store in `abandon_turn` (`phase = unknown`), and
  `provider.aux_lockdown_violation` is new for reviewer, compaction and canary calls, which have no `turns` row to share
  a transaction with (spec 12 D-90).

- First cut of M2 (2026-12-04; spec 11 decision 64). Owner decision 9, on whether M2 writes checkpoints before the vault
  exists: "Follow spec 08: unsigned (Recommended)"; owner decisions 8 ("Recommended cut (Recommended)") and 10 ("Accept
  the bundle (Recommended)") for the placements. (1) `EVENT_TYPES` is complete from M2; typed variants, their snapshots
  and payload-shape cases land with their first emitter (§3.4). (2) From M2 the daemon creates unsigned checkpoints by
  §7.3 to §7.5; the outbox record of §7.4 step 4, signing, the mirror and the ClickHouse copy arrive with `m4-telemetry`
  (§7). (3) A signing basis must be independent of the database and written when the checkpoint was created:
  `clickhouse` counts only rows from the creation-time outbox record, `mirror` only lines appended at creation, and
  `stats rebuild` never re-enqueues an unsigned checkpoint (§7.5, §15.3). So checkpoints created before `m4-telemetry`
  are never signed and are reported `UNSIGNED_UNVERIFIABLE` once; history written then is protected against ADV-04a up
  to the newest checkpoint and never against ADV-04b (§8.5, spec 14 INV-14 and decision 65). Before this, a copy that
  `stats rebuild` made from a database rewritten during that time could have served as a basis and signed the rewritten
  history. (4) `audit verify` without keys: K is empty, the report says so, and exit 12 means only that verification
  could not run, so a fresh installation with unsigned checkpoints exits 0 with warnings; until `m4-telemetry` `--keys`,
  `--trust-key` and `--mirror-dir` exit 2 and a signed line is `CHECKPOINT_KEY_UNKNOWN` (§8.1, §8.3). This replaces the
  earlier rule that `audit verify` exits 12 when it finds no key and no checkpoint. (5) `VerifyReport` gains
  `unsigned_anchor` and `db_only_tail`, so the report states what unsigned checkpoints cover (INV-14's ADV-04a clause)
  beside `anchor` and `unanchored_tail`, which keep their meaning; `UNSIGNED_CHECKPOINT` is one warning per chain, and
  the 1,000-finding cap never changes the exit code (§8.2, §8.3). (6) The §8.4 quick check and
  `audit.checkpoint_mirror_dir` arrive with `m4-telemetry` (§8.4, §19). (7) Tests: vectors A6, A7 and A10 stay at M2,
  A8, A9 and A11 move to `m4-telemetry` (A7 is a checkpoint digest, not a signing vector); signing, key,
  deferred-signing, external-comparison, restore-acceptance, acknowledge, leak-scan, leak-purge and `daromadar-otel`
  tests move to `m4-telemetry`; the `AuditLog` trait stays whole, so `purge_payload` (§9.1), the verifier's purge check
  (§8.2 step 4), contract case 9 and the "Purge" cases stay at M2; the new tests
  `verify_unsigned_checkpoints_without_keys_exit_0`, `verify_signed_line_before_signing_is_key_unknown` and
  `unsigned_checkpoint_warning_aggregated` run at M2, and `rebuild_skips_unsigned_checkpoints`,
  `mirror_never_backfilled` and `skipped_checkpoint_reported_once` at `m4-telemetry`. Items (1), (2), (4), (5) and (7)
  restate a mechanism or tighten it. Items (3) and (6) leave a residual: history written before `m4-telemetry` is never
  protected against ADV-04b, also after signing arrives, and the mirror that could have given its checkpoints a
  creation-time basis is refused until then. Owner decisions 8 (the cut, which defers the mirror) and 9 (unsigned
  checkpoints, with rebuilt rows never a signing basis) of 2026-12-04 implied that residual, and owner decision 11 of
  2026-12-04 accepted it explicitly. Question: "Audit history daromadar writes before milestone M4 (when checkpoint
  signing arrives) will stay unprotected forever against someone who can change both the database and daromadar's
  checkpoint folder in <data>/checkpoints/. Someone who can change only the database is still caught. Do you accept
  that for the M2 period?" Answer: "Accept it (Recommended)". So audit history written before `m4-telemetry` stays
  unprotected against ADV-04b (a writer of the database and `<data>/checkpoints/`), also after signing arrives;
  ADV-04a (a writer of the database only) is still detected up to the newest checkpoint; and
  `audit.checkpoint_mirror_dir` stays refused until `m4-telemetry`. Spec 14 INV-14 and decision 65 state the same.
- Interface fixes found while planning M2 (2026-12-04; spec 11 decision 65; no owner choice). (1) §6.3: a failed
  `tx` append returns spec 13 §12's mapping of `AuditError` to `StoreError`; the `ControlStoreError::Audit` named here
  never existed. (2) §6.4: `HeadTracker::seed` takes the chain's latest `audit.head_mismatch`, so the hold is seeded
  from the chain as the text already required, and `drain_detections()` is the channel through which the daemon
  appends the detection of a rolled-back transaction (rule 2); §6.2 names `MemAuditLog`'s transaction API
  (`begin_tx`, `MemAuditTx::append`, `commit`, rollback on drop), which `MemControlStore` uses. (3) §3.2: the `after`
  queue is a pure structure in this crate, driven by the daemon, so `daromadar-audit` stays free of tasks and clocks.
  (4) §8.1, §8.3: a source that is not configured is reported `disabled` with no finding, and a chain with no
  checkpoint and no key exits 0 with `NO_CHECKPOINT` (the exit-12 rule of item (4) above already said so). (5) §12
  rule 5: `daromadar-mcp` cannot depend on `daromadar-otel`, so it keeps its own S13 constants and a daemon test
  compares them with this crate's. Vector A11 is in `daromadar-otel` (Tests). None of this changes what the chain,
  the hold or the verifier detect.
- Fixes from a second check of the M2 spec changes (2026-12-04; spec 11 decision 68; no owner choice). §4.9's
  `data.redacted` row names `HousekeepingStore::redact_matches`: spec 13 §12 split its maintenance trait, and the leak
  purge's store method is now in the second one, which `m4-telemetry` adds with the leak purge. The event and its
  payload do not change.
- Fixes from a third check of the M2 spec changes (2026-12-04; spec 11 decision 69; no owner choice). (1) §7.5: the
  rule that each checkpoint is reported once and passed over afterwards covered every checkpoint. A checkpoint
  created after `m4-telemetry` whose ClickHouse copy still lagged at an unseal (normal, §8.2 step 7) would then never
  have been signed, which narrowed signing, and with it the protection against ADV-04b, beyond the residual that
  owner decision 11 of 2026-12-04 accepted. Now the signer appends `audit.checkpoint_sign_skipped` only when no basis
  can still appear, and passes over only those checkpoints at later unseals. A checkpoint whose outbox record still
  waits for delivery, or whose ClickHouse copy or mirror line could not be read, gets no event and is tried again at
  the next unseal. Checkpoints created before `m4-telemetry` are still reported once and never signed. Signing still
  needs a creation-time basis, so INV-14 is unchanged; `skipped_checkpoint_reported_once` gains the lagging case.
  (2) §6.4: the interface listing named `HeadTracker::acknowledge` and `AckError` without saying that they arrive
  with `m4-telemetry`, together with `audit acknowledge`, while their tests already moved there. A "By milestone"
  paragraph now says so; until then a hold, once set, stays set and `Effect` calls stay denied (fail closed; spec 11
  §3.4's interim table). (3) The first-cut bullet names the decisions of 2026-12-04 "owner decisions" with their
  date, so they are not read as decisions of this spec.
- Fixes from a fourth check of the M2 spec changes (2026-12-04; spec 11 decision 70; no owner choice). (1) §11: `serve`
  needs its log file and stderr at M2 (spec 09 §10 step 4), but §11 put the local layer inside `setup::init` and spec
  11 §3.4 gave `daromadar-otel` only `OutboxRecord` and `AnalyticsTable`, so no crate set up logging. A "By
  milestone" paragraph now says that at M2 `setup` builds only the local layers, with no exporter, no
  `tracing_opentelemetry` layer and no log bridge; the `[telemetry]` keys parse with no effect, `init` returns only
  the guard, and `TelemetryGuard::shutdown` returns at once. Nothing leaves the machine, so no invariant changes.
  (2) §7.5: a dead outbox record counted as one whose ClickHouse copy could still arrive, so a checkpoint could wait
  for a `stats retry-dead` for weeks while ADV-04b could edit the record in PostgreSQL. A dead record now counts as
  one whose basis cannot appear: the checkpoint is reported `UNSIGNED_UNVERIFIABLE` once, and a copy delivered after a
  retry is not a basis. §7.5 also states that a pending record can be edited before delivery, as every PostgreSQL row
  can. This only narrows what may serve as a basis; `skipped_checkpoint_reported_once` gains the dead case. (3) Tests:
  "Documented non-detection" needs a signed anchor, which M2 does not have, so it runs at `m4-telemetry`; the M2
  form with an unsigned anchor is already asserted by `verify_unsigned_checkpoints_without_keys_exit_0` and spec 11's
  scenario F2 (spec 14 SEC-AUD-04). (4) §6.4: the "By milestone" paragraph said that nothing clears a hold until
  `m4-telemetry`, but `audit acknowledge` is a re-authenticated route (spec 09 §3.6) and the console password exists
  only from `m7-console`. It now says "until `audit acknowledge` can be used", naming both; reauth is not dropped, so
  the interim rule stays fail closed.
- §4.4's `budget.breaker_open` row names its counter field `observed`, not `value`, so that every payload keeps §3.3
  rule 6 (no field named `value`); spec 07 §15 follows (2026-12-04, found while building the M2 catalogue).
- §4.6's `provider.version_certified` row names the `provider_status` change and `ProviderStateStore::certify`, the
  one transaction that writes the profile columns, the status change and the event (spec 05 §3.3, decision 88), and
  gives `baseline_digest` its canon domain `daromadar.provider.baseline.v1` (spec 05 §4.4). Found while building M2
  (2026-12-04; no owner choice): no store method could write all three, and the domain was unnamed. It makes an
  existing atomicity rule implementable and weakens nothing.
- Fixes found while building M2 (2026-12-04; no owner choice). (1) §10: the contract macro took a factory returning
  a log and a clock controller, which cannot give a PostgreSQL store the `workspaces` row its foreign keys need or the
  direct row edit of case 9. The macro now takes `$make_env`, an awaited `Option<E: AuditLogContractEnv>` (`None`
  skips a case), and an optional `runner`, with one environment and one log per case, as the built code does. Case 3
  (32 appenders × 50 events and a full chain check) runs in the generated `slow` submodule, because it took about
  140 ms on `MemAuditLog` in a debug build on the dev machine, over the fast tier's 100 ms per test; it runs
  unchanged, on `MemAuditLog` in the slow tier and on PostgreSQL in the integration tier. (2) §10, §4.11:
  `set_checkpoint_signature` has no signing basis, while `audit.checkpoint_signed` requires `basis`. A "By milestone"
  paragraph says that no code signs before `m4-telemetry`, which adds the basis to the method as one spec 11 §4 W5
  change (the trait, every implementation and case 8); until then an implementation records `process_memory`.
  Neither weakens a rule or an invariant: every contract case still runs on both stores, and no checkpoint is signed
  before a real basis exists (INV-14 as before).
- Test sizes and snapshots that fit the fast tier (2026-12-04, found while building M2's verifier; no owner choice):
  the verifier proptest runs 32 cases over chains of up to 32 events in the fast tier and the full 256 cases over
  1..500 in the slow tier, and `unsigned_checkpoint_warning_aggregated` uses 60 checkpoints in the fast tier and 2,000
  in the slow tier; at full size they took about 2 s and 465 ms, over spec 11 §5.1's 100 ms per test. Nothing is
  dropped: the full sizes still run before every milestone closes. Where this spec says "insta snapshot", a fast-tier
  test may keep the snapshot as a golden file under `testdata/` compared whole, because insta runs `cargo metadata` in
  each test process (about 115 ms on the dev machine).


## Changes from the Gemini draft

- Renamed: `munshi_audit` → `daromadar_analytics`, `munshi audit verify` → `daromadar audit verify`, `munshi stats`
  → `daromadar stats`, `munshi-otel` → `daromadar-otel`; the audit model moves into a new `daromadar-audit` crate
  (brief §2).
- Removed `clickstack-local:latest` "with zero MongoDB": it runs MongoDB 4.0.5 (SSPL) [research: clickstack C1].
  Removed the FerretDB "100% SSPL-free" cluster profile: it is not documented by ClickHouse and needs DocumentDB
  [research: clickstack C3] [consult: codex Part 1 specs/08]. Removed `clickstack-app`: the image does not
  exist [research: clickstack C3]. Replaced by the UI embedded in ClickHouse ≥ 26.2 plus a standalone collector
  [research: clickstack C4], with its limits stated.
- Hash chain: `SHA256(prev ‖ seq ‖ … ‖ canonical_payload_json)` without delimiters, over JSON, unanchored →
  spec 00's length-prefixed, domain-separated `canon` encoding, per-workspace chain with a gapless seq under a row lock, payload
  hashed separately so it can be purged, and signed external checkpoints [consult: codex Q15] [consult: agy Q15]
  [consult: agy Q19].
- "Fails loudly if any row was altered" → a stated detection table, including what is not detected (the unanchored
  tail, joint rollback, key holder) (brief §0 rule 6). A foreign append detected while the daemon runs pauses
  `Effect` tools until the owner acknowledges it.
- ClickHouse tables are no longer populated by "materialized views from OTel spans or direct insert" (two writers).
  One outbox consumer per table, at-least-once with dedupe; PostgreSQL is the system of record
  [consult: codex Q15] [consult: agy Q15].
- Usage columns are Nullable with `usage_source`, not `UInt64` zeros. Claude has no reasoning field; agy/Claude
  usage is cumulative [research: claude Q2b] [research: agy Q3] [consult: agy Part 1 CLAUDE.md blocker 1].
- The cache-efficiency formula `cached / (input + cached)` double counted: `input_tokens` already includes cached
  tokens under semconv [research: clickstack Q3b].
- `redacted_prompt`, `redacted_completion`, `redacted_args_json` and `redacted_result_json` columns were removed:
  minimal diagnostic fields only, and content is off by default [research: clickstack Q3c]
  [consult: codex Part 1 specs/08].
- `matched_rule_id String` → arrays of all determining rules and obligations [consult: codex Part 1 specs/08].
- Provider values `claude_cli | codex_app_server | agy_acp` → `ProviderId` `claude | codex | agy | api:<name>`.
  app-server and ACP are not used (brief §1).
- `FixedString(32)` trace ids kept as hex strings. Added `event_id`/`version`, `ReplacingMergeTree`, TTLs, and
  immutable partition/sort keys.
- The friction report no longer proposes "scoped Cedar permit promotion"; approvals create grants (brief §4).
- Added: quota burn/reset forecast, approvals table, audit_checkpoints copy, the GenAI constants pinned to
  `semantic-conventions-genai` v0.1.0 with the `cache_write` / `provider.name` renames [research: clickstack Q3a]
  [research: clickstack Q3b], OTLP http-proto without tonic [research: clickstack Q4b], and flush on SIGTERM
  [research: clickstack Q4d].
- "100% auditability" / "every egress packet" claims removed. Spans are diagnostic and may be dropped.
- Gemini's OTLP receiver on `127.0.0.1:4318` with no authentication → upstream otelcol-contrib with
  `bearertokenauth`; the OTLP exporter sends the token, because upstream otelcol has no auth unless configured
  [research: clickstack Q2b] (spec 10 renders it).
- Gemini put `event_type` into the hash input but never listed its values → one closed, typed catalog that every
  other spec uses (§4, §4.12). Its tool-call events follow spec 12's call ledger: one event per target state,
  including the re-approval edge `approved → pending_approval`, with the policy re-check recorded on the outcome
  event rather than on approval settlement.

## Open questions

None. The three round-1 questions were decided by resolution B6: `audit.head_mismatch` fails closed for `Effect`
tools (§6.4); the mirror directory stays optional with a `doctor` warning (§19); analytics retention stays 400 days
(§18).
