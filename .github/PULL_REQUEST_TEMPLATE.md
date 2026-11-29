## Summary

<!-- What does this change do, and why? Two to five sentences. Name the milestone and deliverable if there is one
(for example "M1, zaamin-core: lease fencing"). -->

## Linked spec sections

<!-- The spec sections this change implements or changes, for example "spec 01 §5.5", "spec 11 §3.3".
If the change departs from a spec, the spec is updated in this pull request with an entry under "Decisions taken". -->

- 

Fixes # <!-- delete this line if there is no issue -->

## How it was tested

<!-- Which tests you added or changed, by tier (fast / slow / integration / live), and which services you ran the
integration tier against. -->

## Checklist

Tick each line, or replace the box with "n/a" and a short reason.

Docs- or spec-only pull request (or any pull request before M0, when there is no Cargo workspace yet): tick only the
"Docs and data" section and write "n/a: docs only" under "Gates" and "Tests".

### Gates (spec 11 §7, `specs/11-BUILD-PLAN-AND-QUALITY-GATES.md`)

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`
- [ ] `cargo deny check`
- [ ] `cargo xtask dag`
- [ ] Fast tier: `cargo nextest run --workspace --lib --locked` and `cargo xtask test-budget`
- [ ] Coverage: `cargo xtask coverage fast`; every active `Fast95` crate at 95 % lines or more, no `Ratchet` floor
      lowered without a recorded reason
- [ ] `cargo xtask verify` green (runs the full loop in `CONTRIBUTING.md`, including the lines above)
- [ ] `cargo xtask verify --full` green, if this pull request closes a milestone or touches an adapter, a migration
      or integration tests

### Tests

- [ ] New tests are in the right tier: fast tests have no I/O and no real sleeps; slow tests are in a `slow` module;
      integration tests are in `tests/integration.rs` and skip cleanly when their `DAROMADAR_IT_*` variable is unset;
      container tests are in a `containers` module, vendor-CLI and paid-API tests in a `live` module
- [ ] Security tests for spec 14 rows are in a `redteam` module and named after the lowercase id (`sec_<area>_<nn>_…`)
- [ ] No exit test was skipped or weakened

### Rules

- [ ] No new workspace dependency edge outside spec 00 §2, or spec 00 is updated in this pull request
- [ ] No dependency or tool version is hard-coded outside spec 00 §12 and the workspace manifest
- [ ] Every new crate root has `#![forbid(unsafe_code)]`; no clock, id, randomness, environment or process calls
      outside `system` modules
- [ ] New `**Probe:**` items are registered in `xtask/probes.toml`; probe results are recorded, and refuted or changed
      results are folded into the owning spec
- [ ] Probe fixtures were produced by `cargo xtask fixtures scrub` and pass `cargo xtask fixtures check`

### Docs and data

- [ ] Docs updated for any behaviour change: owning spec, user docs or `README.md`, and the crate `README.md` with
      examples that compile and run
- [ ] Commands for features that do not exist yet are labelled "planned (available from milestone Mx)"
- [ ] No secrets, tokens, personal data, e-mail addresses or local machine paths in code, fixtures, docs or commit
      messages
- [ ] No vendor behaviour, version number or performance figure stated without a source

## Notes for the reviewer

<!-- Anything that needs special attention: merge order (spec 11 §4, W4), shared files touched, open questions,
spec conflicts found. -->
