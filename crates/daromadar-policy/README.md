# daromadar-policy

Decides for every tool call whether it is allowed, needs the owner's approval, or is denied. Policies are written in Cedar (generated from simple presets in `policy.toml`); the crate also handles grants ("allow this for the rest of the run"), stricter rules once a run has read untrusted content (taint), and token budgets. It defines the `GrantStore`, `BudgetStore` and `PolicyVersionStore` traits.

- **Status:** skeleton; implemented in milestone M2 (minimal) and M4 (complete) ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 07](../../specs/07-POLICY-APPROVALS-AND-BUDGETS.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 20).
- **Kind:** pure (a daromadar crate held to the core rule: no network, database, process or file I/O).
- **Licence:** MIT OR Apache-2.0.

## Working on this crate

Read [spec 07](../../specs/07-POLICY-APPROVALS-AND-BUDGETS.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-policy --lib`.
