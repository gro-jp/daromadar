# daromadar-policy

Decides for every tool call whether it is allowed, needs the owner's approval, or is denied. Policies are written in
Cedar (generated from simple presets in `policy.toml`); the crate also handles grants ("allow this for the rest of the
run"), stricter rules once a run has read untrusted content (taint), and token budgets. It defines the `GrantStore`,
`BudgetStore` and `PolicyVersionStore` traits.

- **Status:** in progress in milestone M2 (minimal), complete in M4
  ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Built so far: the vocabulary, the policy request,
  grants with their digest and matching rules, budgets with reservations, policy versions, the audit facts, the three
  store traits with in-memory stores, the store contract macros, and the Cedar engine: the schema, reading
  `policy.toml`, loading a compiled bundle, the policy hash, evaluation, the sealed hold and the re-check before an
  approved call runs. The `policy.toml` compiler (the `balanced` preset, guardrails, grants for a decision, approval
  cards, the model's deny texts) comes next in M2.
- **Defined by:** [spec 07](../../specs/07-POLICY-APPROVALS-AND-BUDGETS.md); its place in the crate graph and the
  crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 20). The control-row
  MAC port it uses is `daromadar_types::control_mac` (spec 00 §15.5).
- **Kind:** pure (a daromadar crate held to the core rule: no network, database, process or file I/O).
- **Licence:** MIT OR Apache-2.0.

## What is in the crate

| module | what it holds | spec 07 |
|---|---|---|
| `action` | `PolicyAction`: the 16 Cedar action names, plus `dev_effect` with feature `dev-tools` | §2, §3 |
| `vocab` | `Verdict`, `Obligation`, `ObligationKind`, `DenyReason`, `BudgetKind`, `RuleRef`, `Evaluation`, `PolicyHash`, `Decision`, `DecisionError` | §2 |
| `request` | `PolicyRequest`, `ResourceBinding`, `NormOrigin`, `HandleView`, `RunPolicyState`, `EvalInput` | §4.1, §4.4, §5.2 |
| `grants` | `Grant`, `GrantScope`, `GrantConstraint` (with its JSON storage form), `grant_digest`, `GrantStore`, `GrantQuery`, `GrantFilter`, `GrantConfig` | §11 |
| `matches` | `matches(grant, obligation, input)`: when a grant discharges an obligation (rules 1 to 9) | §11.2 |
| `approval` | `ApprovalView`, `ApprovalKind`, `ApprovalState`, `HandlerSummary`, `ApprovalConfig` | §11.4, §13 |
| `budget` | `BudgetConfig`, `BudgetView`, `BudgetStore`, `ReserveRequest`, `AuxKey`, `OrphanScope`, `ChargedUsage`, `ToolOutcomeClass` | §12 |
| `versions` | `PolicyVersionStore`, `NewPolicyVersion`, `PolicyVersionInfo`, `StoredPolicyVersion`, `version_digest` | §9.1, §9.5 |
| `facts` | `PolicyAuditFact`: what the stores record in the transaction of each change | §15 |
| `error` | `StoreError`, `ConsumeError` | §2 |
| `mem` | `MemGrantStore`, `MemBudgetStore`, `MemPolicyVersionStore` and their state structs | §9.1, §11.5, §12.3 |
| `contract` | the store contract macros (feature `test-util`) | Tests |
| `schema` | `SCHEMA_TEXT`, `schema_text()`, `load_schema()`: the Cedar schema, with `dev_effect` only under `dev-tools` | §3 |
| `config` | `PolicyToml` (the parsed `policy.toml`), `PolicyConfig` (budgets, trust origins, lint list) and its canonical encoding | §6.1, §6.2, §8.4 |
| `bundle` | `CompiledBundle`, `load`, `PolicySnapshot`, `RuleMeta`, `PolicyLoadError` | §8.2, §8.3 |
| `hash` | `policy_hash`, `COMPILER_VERSION` | §8.4 |
| `engine` | `PolicyEngine` (`new`, `activate`, `mark_unavailable`, `evaluate`, the sealed hold), `PolicyState`, `is_sealed_hold` | §5, §9.3, §9.5 |
| `reeval` | `ReevalOutcome`, `PolicyEngine::reevaluate_for_execution` | §13.4 |
| `taint` | the step-up set (`needs_step_up`) and `destination_trusted` | §10.3, §10.4 |
| `entities`, `context` | the Cedar entities, context and request of one evaluation | §4.2, §4.3 |

## How the engine decides

- **One evaluation, seven steps** (spec 07 §5.1). `PolicyEngine::evaluate` denies with `PolicyUnavailable` while no
  policy is active or the sealed hold is set; with `HardBudget` when a hard limit is reached; with `EvaluationError`
  when Cedar reports any error (Cedar skips a rule whose condition fails, so an erroring forbid would otherwise stop
  protecting); with `Forbidden` (every satisfied forbid, sorted) or `NoPermit`. Otherwise each satisfied permit with
  `@ask` raises a `RuleAsk` obligation, a tainted run adds `TaintStepUp` for actions in the step-up set, and grants
  discharge matching obligations. Anything left is `Ask`; nothing left is `Allow`. A grant never turns a Deny into
  anything else. The result lists every rule that decided it.
- **Until `m4-policy` a soft token threshold is a hard limit** (spec 07 §12.2). When `tokens_used +
  tokens_reserved_open` reaches the lowest `soft_run_tokens` threshold, the call is `Deny(HardBudget{RunTokens})`
  with that threshold as the limit; no `SoftBudget` obligation is ever raised. With the `balanced` defaults every
  run stops at 200,000 charged tokens.
- **The step-up set at M2 holds only `dev_effect`** (spec 07 §10.3), the dev-only action of `dev_effect_append`. The
  other step-up rules and the trusted host set arrive with `m4-policy`.
- **It fails closed.** A fresh engine is `Unavailable`; `mark_unavailable` (a boot load error) makes it so again; the
  daemon never falls back to a stored version. A request whose binding does not fit its action, whose path,
  method or vault handle is not normalised, or a workspace file call whose tool is missing or belongs to the other
  action (so the `op` fact a `paths` rule reads would be absent), is `Deny(InvalidRequest)` with a fixed detail
  text, never with a value from the request. The schema check of Cedar refuses everything else that does not fit.
- **The two `PolicyUnavailable` denies differ in their hash.** With no active policy the evaluation carries
  `NO_POLICY_HASH` (all zeros); under the sealed hold it carries the active snapshot's hash. `is_sealed_hold`
  reads that rule, so the caller can write the audit detail `sealed_hold` (`SEALED_HOLD_DETAIL`) from the
  evaluation alone, without asking the engine again after the hold may have changed.
- **Evaluation is deterministic.** It reads no clock (`now_ms` is an input) and the same input gives the same
  `Evaluation`.
- **The re-check before an approved call runs** (spec 07 §13.4). `reevaluate_for_execution` gives `BindingChanged`
  when the recomputed call digest differs from the approved one, otherwise evaluates with the current policy:
  `Blocked` for a Deny, `NeedsNewApproval` for an Ask, and `Proceed` with the AllowOnce grants to consume. Input that
  is not the re-check of that approved tool approval (another call, the re-check flag unset) is `Blocked`.

## How `policy.toml` is read and loaded

- `PolicyToml::parse` reads the file text (the daemon reads the file; this crate does no I/O). Unknown keys anywhere
  are an error with line and column. Until `m4-policy`, `preset = "strict"`, a rule with `overrides` and a non-empty
  `cedar_files` are refused with an error that names `m4-policy`, so `daromadar serve` (planned, available from
  milestone M2) exits 78. A `[lint]` table loads and changes the policy hash but has no effect yet. Budgets and
  trust origins are checked here; rules are checked by the compiler.
- `CompiledBundle::new` takes the compiler's Cedar text, the `PolicyConfig` and the origin of every rule, and
  computes the policy hash: SHA-256 over the canonical encoding of the schema text of this build, the Cedar text, the
  `PolicyConfig` and `COMPILER_VERSION` (`daromadar-policy-compiler/1`, bumped by hand when the compiler's output
  changes). A dev build's schema has `dev_effect`, so a dev build and a release build never share a hash.
- `load` parses the Cedar text, refuses templates, a policy without `@id`, a duplicate `@id`, any annotation other
  than `@id`, `@ask` and `@reason`, `@ask` on a forbid and texts over 300 characters, and validates the policies
  strictly against the schema. `PolicyEngine::activate` makes the snapshot current; evaluations already running
  finish on the snapshot they started with.

## How the stores behave

- **Grants carry a control MAC.** `GrantStore::insert` computes each grant's `grant_digest` (canon domain
  `daromadar.grant.v1`) and asks the `ControlMacKey` for a MAC. While the vault is sealed the key gives none, so
  `insert` fails with `KeyUnavailable` and writes nothing. `candidates` recomputes the digest of every row it reads and
  returns only rows whose MAC verifies; while sealed it returns nothing, so a call that a grant would allow asks
  instead. A row that fails is skipped, reported once on the warning channel (`StoreError::Corrupt`) and, for a MAC
  failure, recorded once as `control.mac_invalid`. Revocation, consumption and the remaining uses are not covered by
  the MAC (spec 14 R-07).
- **An AllowOnce grant serves one call.** It matches only the call whose approval created it, only in the re-check
  right before that call runs (`EvalInput.execution_recheck`), and `consume_once` needs that call's id. A sibling call
  with identical arguments never uses it (spec 14 INV-08).
- **Budgets reserve before a turn and settle after it.** `try_reserve` succeeds only while
  `used + open + tokens <= hard_limit`. `reconcile`, `release` and `settle_orphans` close a reservation once; repeats
  change nothing. Each change records its audit fact (`budget.reserved`, `budget.reconciled`, `budget.breaker_open`,
  `budget.breaker_reset`). `budget.breaker_open` names the counter `observed` and the limit it met `limit`. A
  release charges nothing and moves no counter, so its `budget.reconciled` has no `soft_crossed` and
  `hard_reached = false`, even on a run already past its limit (spec 07 §15). Until `m4-policy` the lowest soft
  threshold also opens the `run_tokens` breaker when `tokens_used` first meets it (spec 07 §12.2).
- **Policy versions are recorded per hash.** `record_and_activate` is idempotent on the policy hash, records
  `policy.activated` only when the active row changes, MACs the row (the built-in bundle's row has none) and refuses
  with `KeyUnavailable` while sealed. A stored row is made active again only when its MAC verifies, or when it is the
  built-in bundle's row and the request is for the built-in bundle. A row without a MAC counts as the built-in
  bundle's only when its hash and its Cedar text both equal the request's; any other such row is never activated
  and is recorded once as `control.mac_invalid`. A row whose MAC no longer verifies reads `Invalid`. The event's
  `preset` is `balanced` or `strict` as in `policy.toml`, and `custom` for `none` (`activated_preset`).
- **Grant constraints have one text form.** `GrantConstraint` serialises with `kind` first and its other fields in
  spec 07 §11.6's order, whatever features `serde_json` is built with.

The mem stores keep their state behind one mutex. Their state structs are public so that the runtime's
`MemControlStore` can keep them under its own lock and apply the same rules in the same critical section.

## Using it

```toml
[dependencies]
daromadar-policy = { workspace = true }

[dev-dependencies]
# The contract macros and the mem stores' tamper hooks. Dev edges only (rule R8).
daromadar-policy = { workspace = true, features = ["test-util"] }
```

A store implementation proves it follows spec 07 by running the three contracts. Each case gets a fresh environment
that provides the store, the fixture rows (workspace, owner, runs, calls, turn attempts), direct row edits for the MAC
cases, and the facts the store recorded:

```text
daromadar_policy::assert_grant_store_contract!(async { Some(MyGrantEnv::new()) });
daromadar_policy::assert_budget_store_contract!(MyBudgetEnv::create(), runner = tokio_runner);
daromadar_policy::assert_policy_version_store_contract!(MyVersionEnv::create(), runner = tokio_runner);
```

The default runner is a small executor for stores that need no I/O reactor; a PostgreSQL store passes a runner that
builds a tokio runtime. An environment that returns `None` skips the case.

## Working on this crate

Read [spec 07](../../specs/07-POLICY-APPROVALS-AND-BUDGETS.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and
[CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with
`cargo nextest run -p daromadar-policy --lib`. The dev-only action `dev_effect` is compiled in this crate's own unit
tests as well as under the feature `dev-tools`, so the fast tier covers it; the doctests (`cargo test -p
daromadar-policy --doc`) check that a build without the feature has neither the action nor its schema line. The
engine's tests build policies from Cedar text with a crate-internal constructor, so they do not wait for the
compiler. The P1 property test runs 32 cases per property in the fast tier and 10,000 in the slow tier
(`--profile slow`), which also checks that its rule-switching shortcut gives the same verdicts as loading each rule
set on its own. The Cedar schema is in `src/cedar/`. The grant digest vectors GD1 and GD2 of spec 07 §11.6 are in
`testdata/grant_digest/`.
