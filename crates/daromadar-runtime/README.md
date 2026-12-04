# daromadar-runtime

The heart of daromadar: the durable `agent_run` workflow on zaamin, model turns, the ledger of tool calls, approvals, context assembly, skills, schedules and crash recovery. It holds the single `ToolDispatcher` implementation through which every side effect passes.

- **Status:** in progress in milestone M2 (completed in M4) ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Built so far: the interface that the rest of the crate is written against: spec 13's store traits with their records, inputs (`AttemptEnd` included) and enums, the store error, `MemControlStore` with its state layout and the one transaction its write methods run in, the store contract macro (empty groups), the call ledger's transition table, the crash-injection seam, the ports the daemon implements (with `AuditIntegrity` implemented for spec 08's `HeadTracker`), the crate-private seams to the router, context assembly and the provider harnesses, the configuration and the error type. The `ControlStore` trait impls of `MemControlStore`, the dispatcher, approvals, questions, turns, context assembly, the `agent_run` workflow and recovery come next in M2.
- **Defined by:** [spec 12](../../specs/12-AGENT-RUNTIME.md); the store traits by [spec 13 §12](../../specs/13-CONTROL-PLANE-SCHEMA.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 28).
- **Kind:** lib (a daromadar runtime library that may do I/O; this crate itself does no network, process or file I/O and reaches those through ports the daemon implements).
- **Licence:** MIT OR Apache-2.0.

## What is in the crate

| module | what it holds | spec |
|---|---|---|
| `store` | the `ControlStore` blanket trait in its M2 shape (`TenancyStore`, `RunStore`, `TurnStore`, `TranscriptStore`, `LedgerStore`, `ApprovalStore`, `ArtifactRecordStore`, `NotificationStore`, `MaintenanceStore`, plus spec 07's `GrantStore`, `BudgetStore`, `PolicyVersionStore`); `Emit`, `Created`, `Page`, `PageReq`, `Cursor` | 13 §12 |
| `store::records` | one struct per M2 table with exactly its columns (`RunRecord`, `TurnRecord`, `CallRecord`, `ApprovalRecord`, `NotificationRecord`, …), `TurnAuth`, and the outcome types of the store methods | 13 §6, §12 |
| `store::inputs` | the inputs of the store methods (`NewRun`, `NewAttempt`, `AttemptEnd`, `NewCall`, `CallTransition`, `RecheckBasis`, `NewApproval`, `DecideApproval`, `WaitRef`, …) | 13 §12, 12 §3 to §8 |
| `store::enums` | every text enum of the M2 tables, each with `as_str`, `FromStr`, serde and `NAMES` (the list spec 13's `CHECK` must equal) | 13 §2 |
| `store::error` | `StoreError`, `SchemaMismatch`, and the mapping of an audit append's error | 13 §12 |
| `store::mem` | `MemControlStore` (module `control`: its parts, constructors and transaction, and which M2 package adds which trait impl) and `MemState`: its tables, one `BTreeMap` each (the outbox a list), and spec 07's mem store states | 13 §12, 12 §18 |
| `store::contract` | `assert_control_store_contract!` and one empty group per store area (feature `test-util`) | 13 Tests |
| `ledger` | `CallState`, `DenySource`, `RejectSource`, `CallFailKind`, table 5.2 (`TRANSITIONS`, `can_transition`) with the spec 08 event of each move | 12 §5 |
| `crash` | `CrashPoint` (all 21 points), `Crashed`, `CrashPoints`, `NoCrashPoints`, and `ScriptedCrashPoints`, the fast-tier fake (feature `test-util`) | 12 §17.5 |
| `ports` | `RunLifecycle`, `AttemptRef`, `CommitObserver`, `CommitHint`, `ScratchSweeper`, `SweepReport`, `SweepError`, `AuditIntegrity` (implemented for `daromadar_audit::HeadTracker`), `VaultStatus` | 12 §17 |
| `config` | `RuntimeConfig`: the `[questions]`, `[context]`, `[schedule]`, `[tribunal]` and `[runtime]` tables and `[daemon] max_concurrent_turns` | 12 §19 |
| `error` | `RuntimeError` (with `NotResumable`, which `runs resume` maps to exit 6) | 12 §20 |

The crate root also re-exports spec 05's `StopFact` and `StopFacts`, the two sticky flags of an attempt (spec 12 §4.1), and `AttemptEnd` and `MemControlStore`.

Crate-private seams let the parts of the runtime be built in parallel: `PolicyPort` (the policy engine as the dispatcher sees it), `ApprovalsPort` (dispatcher step 7), `DecisionBus` (the in-process wake-up of an inline approval wait), and for `run_turn` (spec 12 §4.2) `RoutePort` (spec 05's router: `RouteRequest` in, `RouteDecision` out), `ContextAssembler` (step 5: the system prompt, spec 05's `TurnInput` and `SessionDirective`, the input digest and context manifest of the attempt) and `TurnRunner` (the routed provider's harness: capabilities, `execute_turn`, `interrupt`; implemented for spec 05's `Harnesses`).

## How the pieces behave

- **The ledger has one table.** `can_transition(from, to, class)` reads `ledger::TRANSITIONS`, which is spec 12's table 5.2. Both stores call it before every write of a call row, and spec 13's `call_transition_ok` trigger is the same table in SQL. Each row names the audit event of the move (`tool_call.<target state>`) and the events that may share its transaction (`approval.expired`, `approval.cancelled`, `approval.requested`, `grant.consumed`). There is no verdict and no settle event.
- **Records follow the columns.** A record has one field per column of its table, with the column's name (`NULL` → `Option`, 32-byte digests → `[u8; 32]`, text enums → Rust enums, JSON → `serde_json::Value`). A lookup that joins `actors.role` returns it as one extra field. `Debug` of a credential hides its password hash.
- **The store traits grow by milestone.** At M2 the blanket `ControlStore` has no schedule, skill, volume or housekeeping trait, `create_approval` takes only the tool form, and there is no egress-card method. Each joins in the worktree that builds its feature, with both stores and the contract cases in one branch. `TurnStore::revoke_turn_token` takes spec 05's `StopFacts`, and `TurnStore::end_turn` takes `AttemptEnd`, whose vendor sessions are spec 05's `VendorSessionRef`; `AttemptEnd::not_started(now)` is the end of an attempt whose budget reservation was refused.
- **The mem store writes all or nothing.** Every write method of `MemControlStore` runs in `MemControlStore::transact`: under the state lock it computes its change, then its `Emit` is appended to the audit chains (`ws` events to the workspace's chain, `sys` events to every chain) and its notifications and outbox rows are checked against spec 13's keys and `CHECK`s; only when all of that passed are the rows written and the audit transaction committed. A failed append (spec 13 §12's mapping; SQLSTATE `XX000` for the mem log's own storage failures) writes nothing. Locks are taken in one order: the state, then the audit log, then (in `abandon_turn`) the provider state store. The `ControlStore` trait impls of `MemControlStore` land with the packages that own their behaviour (the table in `store::mem::control`); the contract macro's constructor `new_for_tests` wraps `MemControlStore::for_tests` once the last one has landed.
- **A new run is always fresh at M2.** `NewRun.taint_source` has the one source M2 uses, `TaintSource::None`; the continuation and schedule sources arrive with the milestones that create such runs, and every store must then handle them (the enum is exhaustive on purpose).
- **Crash points fire once.** `ScriptedCrashPoints::arm` makes the next hit of a point return `Err(Crashed)`, so a fast test drops its worker and replays; `hook` runs a closure at a point and returns `Ok`, for interleavings such as an owner's cancel between two dispatcher transactions. Production wires `NoCrashPoints`.
- **The contract macro is ready for cases.** `assert_control_store_contract!(ctor)` expands one module `control_store_contract` with a submodule per group and one `#[tokio::test]` per case, so its names never clash with the calling module's. A case is `pub async fn <case>(env: &ContractEnv)` in its group file plus one line in that group's macro; `ContractEnv` gives the store and the control-MAC key it was built with, which a case can seal.

## Working on this crate

Read [spec 12](../../specs/12-AGENT-RUNTIME.md) and [spec 13 §12](../../specs/13-CONTROL-PLANE-SCHEMA.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-runtime --lib`.
