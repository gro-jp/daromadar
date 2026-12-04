# daromadar-tools

Defines every tool the model can call (name, JSON schema, annotations, risk class), the handlers that carry them out, and the result shaping that trims and labels output. Handlers can only be run with a permit that the dispatcher mints after the policy check, so no code path skips the gate.

- **Status:** in progress in milestone M2 ([spec 11 §3.4](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). The catalog, the argument parser, the call digest, the permit gate, the service ports and the test doubles exist. Result shaping, scrubbing, the four catalog handlers and the registry constructor `ToolRegistry::new` follow in the next M2 package; memory, vault, schedule, HTTP, browser and workspace tools follow in M4 and M5.
- **Defined by:** [spec 16](../../specs/16-MCP-SERVER-AND-TOOLS.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 25).
- **Kind:** lib (a daromadar runtime library that may do I/O).
- **Licence:** MIT OR Apache-2.0.

## What is here

| module | contents | spec |
|---|---|---|
| `catalog` | `ToolSpec` per tool, `ToolCatalog::build(&ToolsConfig)`, descriptors for `tools/list`, `expected_tools`, `catalog_digest` | 16 §5 |
| `schemas/*.json` | the published argument schemas | 16 §5.4 |
| `schemas` (module) | the JSON Schema subset the tools use and its validator (defaults applied; fails closed on any keyword it cannot enforce) | 16 §5.3 |
| `parse` | `ParsedCall`, `TypedArgs`, the per-tool argument structs, `ParseEnv`, RFC 3339 normalisation | 16 §7.3, §7.5 |
| `binding` | `ResourceBinding` and its value types `Origin`, `HttpMethod`, `VaultHandle`, `WorkspacePath` | 16 §7.3 |
| `digest` | the call digest `daromadar.call.digest.v1` | 16 §7.5 |
| `permit`, `registry` | `DispatchPermit`, `PermitMint`, `ToolRegistry` (parse, bind, digest, summary, execute) | 16 §7.2, 14 INV-05 |
| `ctx`, `error` | `ToolCtx`, `ToolError`, `ToolErrorKind` | 16 §7.3 |
| `services` | `ToolServices`, the ports `InteractionService` and `ArtifactStore` | 16 §9.7, §9.8 |
| `outcome`, `result` | `Outcome`, `StatusResult`, `ToolOutput`, `FinishCtx`, `Finished`, `StoredResult` | 16 §6, §7.2 |
| `text` | `SERVER_INSTRUCTIONS`, the untrusted markers, `STOP_STATUS_WORDS` | 16 §3.2 |
| `config` | `ToolsConfig` with spec 16 §10's defaults | 16 §10 |
| `test_util` | test registry builder and service fakes (feature `test-util`) | 16 §9 |

### The catalog at M2

In a release build the model sees three tools: `ask_user` (asks the owner and ends the turn), `notify_user` and `artifact_read`. A build with the cargo feature `dev-tools` lists a fourth, `dev_effect_append`, when `daromadar.toml` has `[dev] tools = true`. It appends one line to `<data>/dev/effects.log`, the test recipient of the M2 acceptance scenarios. The published schemas leave out `format` and `propertyNames` until probe PR-16-08 has run (spec 16 §5.3); `artifact_read` checks that `artifact_id` is a UUID itself.

The schema validator in `schemas` evaluates every keyword the schemas use except `pattern`, `format` and `propertyNames`, which need a regular-expression engine or a format table. A tool whose schema uses one of these three checks it in its parser, and the catalog test `every_hand_checked_keyword_has_a_hand_check` lists each such use (at M2 only the `line` pattern of `dev_effect_append`). Any other keyword, or a bound that is not a whole number, makes the argument fail closed ("has a schema this tool does not support"), and a catalog test checks that no published schema has such a part.

`testdata/tools_list.json` holds the exact bytes of the `tools/list` tool array for the default configuration, and a test in `catalog` pins the catalog digest. Any change to a schema, a title, a description or an annotation regenerates both and adds a line to the changelog in spec 16 §5.3.

The tool titles are not fixed by spec 16; the M2 titles are "Ask the owner", "Notify the owner", "Read an artifact" and "Append to the dev effects log".

### The permit gate

A handler runs only through `ToolRegistry::execute(permit, call, binding, ctx)`. The permit names one call id and one call digest; `execute` refuses with `PermitMismatch`, without entering the handler, when either differs. `DispatchPermit` and `PermitMint` have private fields and no public constructor, `Default` or `Clone`; the handler trait is crate-private. Compile-fail doctests in `src/redteam.rs` prove this (SEC-DSP-01). Stable rustdoc does not check the error code a `compile_fail` block names, so the same file has one ordinary doctest that compiles the allowed forms over the same paths: a renamed item fails that test instead of letting a compile-fail block pass for the wrong reason.

### Testing with the registry

The `test_util` module (feature `test-util`) builds a `ToolRegistry` and its `PermitMint` over test tools whose class, Cedar action, binding and behaviour the test chooses: answer ok, fail, end indeterminate, hold until released, panic, or ask the owner a question through `InteractionService`. Each test tool records the call ids it ran with, so a test can assert that a handler was never entered.

```rust
use daromadar_tools::test_util::{Behaviour, TestRegistry, TestTool};
use daromadar_types::ToolClass;

let tr = TestRegistry::build(vec![
    TestTool::new("test_hold").class(ToolClass::Effect).behaviour(Behaviour::Hold),
]);
// tr.registry: parse, bind, ToolRegistry::call_digest, then tr.mint.mint(call_id, digest) and execute.
// tr.probe("test_hold").hold().release() lets a held call finish.
```

## Working on this crate

Read [spec 16](../../specs/16-MCP-SERVER-AND-TOOLS.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p daromadar-tools --lib`. The dev tool, its binding variant and its parser are compiled under `cfg(any(test, feature = "dev-tools"))`, so the unit tests (and the fast tier, which runs without `--all-features`) always cover `dev_effect_append`; a library build without the feature still has no dev row, which the doctest on `ToolCatalog::build` checks. The slow tier (`--profile slow`) holds the call-digest proptest. The doctests, compile-fail ones included, run with `cargo test -p daromadar-tools --doc`.

Red-team tests sit in `src/tests/redteam/` (SEC-DSP-02, SEC-APR-07) and `src/redteam.rs` (SEC-DSP-01).
