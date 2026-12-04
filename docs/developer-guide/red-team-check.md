# The red-team check: `cargo xtask invariants`

daromadar's security claims are numbered invariants (`INV-01` … `INV-22`) in
[spec 14](../../specs/14-THREAT-MODEL.md). Each one is proved by rows of spec 14 §10's security test catalogue
(`SEC-<AREA>-<nn>`). [Spec 11 §10.2](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md) says at which milestone each row
must pass, and `xtask/redteam.toml` holds the same placement as data. `cargo xtask invariants` checks that these
three agree and that every row that must pass has a test. It reads text only and builds nothing.

> **Status:** available from milestone M2. It runs in every `cargo xtask verify` (without `--milestone`), and the
> milestone close checklist runs it with `--milestone <Mn>`.

## Writing a red-team test

1. Find the row in spec 14 §10. Its **Tier** column says where the test goes: `F` (fast) and `S` (slow) under the
   crate's `src/`, `I` (integration) under the crate's `tests/`, `L` (live) under `tests/` inside a module named
   `live`. A row with several tiers needs a test in each place (the `L` tier of a mixed row such as `I, L` only from
   M8).
2. Put the test in a file with a `redteam` path component: a directory `redteam/` or a file `redteam.rs`. A test in
   any other file does not count, even if its module is called `redteam`.
3. Name the function after the lowercase id: `sec_apr_02` or `sec_apr_02_<what>`. A suffixed id has its own prefix
   (`sec_inj_02b_…` counts for SEC-INJ-02b, never for SEC-INJ-02).
4. Mark it `#[test]` or `#[tokio::test]` (a test inside `proptest! { … }` counts too). A `compile_fail` row is a
   doctest on an item named `sec_…` inside `#[cfg(doctest)] pub mod redteam` (file `src/redteam.rs` or
   `src/redteam/<area>.rs`).
5. A row tested through a contract macro also needs one literal `sec_…` test, because the check reads source text
   and cannot see what a macro expands to.

Example (`crates/daromadar-types/src/redteam/net.rs`, module `redteam::net`):

```rust
#[test]
fn sec_net_12_token_minted_from_injected_entropy_32_bytes() {
    // …
}
```

## What fails the check

| check | fails when |
|---|---|
| 1 | an `INV-NN` heading of spec 14 that no catalogue row cites in its Inv column, or a row that cites an invariant spec 14 does not define |
| 2 | a SEC id of spec 14 without a `[[row]]` in `redteam.toml`, a row whose id spec 14 does not define, a duplicate row, or a milestone that differs from spec 11 §10.2 |
| 3 | a required row without its test in a place its tiers need |
| 4 | a function or doctest item named `sec_*` in a red-team file that matches no SEC id (an orphan) |

A row is **required** when its milestone is listed in `redteam.toml`'s `closed` list, or when it is the milestone
named with `--milestone`. Other rows without a test are **pending**: the command prints the pending rows of the
earliest open milestone one per line, counts the rest per milestone, and still exits 0.

```bash
cargo xtask invariants                  # exit 0 unless checks 1 to 4 fail; lists pending rows
cargo xtask invariants --milestone M2   # also requires M2's rows and fails while a probe keeps M2 from closing
cargo xtask invariants --listed         # also asks cargo whether it builds every test it found
```

`--listed` (part of `cargo xtask verify --full`) runs `cargo nextest list --workspace --all-features` and the two
doctest list commands, and fails for a found test that cargo does not list: a test hidden by a `cfg` would otherwise
pass the text check without ever running.

The code is `xtask/src/invariants/` ([xtask README](../../xtask/README.md)).
