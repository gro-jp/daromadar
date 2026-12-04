# daromadar-policy

Decides for every tool call whether it is allowed, needs the owner's approval, or is denied. Policies are written in
Cedar (generated from simple presets in `policy.toml`); the crate also handles grants ("allow this for the rest of the
run"), stricter rules once a run has read untrusted content (taint), and token budgets. It defines the `GrantStore`,
`BudgetStore` and `PolicyVersionStore` traits.

- **Status:** in progress in milestone M2 (minimal), complete in M4
  ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Built so far: the vocabulary, the policy request,
  grants with their digest and matching rules, budgets with reservations, policy versions, the audit facts and the three
  store traits. The in-memory stores and the store contract macros come in the next change. The Cedar engine (schema, evaluation, the sealed
  hold) and the `policy.toml` compiler (the `balanced` preset, guardrails, grants for a decision, approval cards, the
  model's deny texts) come next in M2.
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

## Using it

```toml
[dependencies]
daromadar-policy = { workspace = true }
```

## Working on this crate

Read [spec 07](../../specs/07-POLICY-APPROVALS-AND-BUDGETS.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and
[CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with
`cargo nextest run -p daromadar-policy --lib` (add `--all-features` for the `dev-tools` cases). The grant digest
vectors GD1 and GD2 of spec 07 §11.6 are in `testdata/grant_digest/`.
