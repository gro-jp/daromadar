# zaamin-core

zaamin runs long, multi-step jobs ("workflows") so that they survive crashes and restarts. Every step's result is written to a journal; after a restart the workflow is replayed from the journal instead of redoing work that already finished. This crate holds the rules of that model: steps, promises that a person or another program resolves later (for example an approval), durable timers, keyed locks and cron schedules. It defines the `JournalStore` and `WakeSignal` traits that storage back ends implement, ships an in-memory journal (`MemJournal`) and, behind the `testkit` feature, a contract test macro that every back end must pass. It does no network, database or file I/O.

- **Status:** skeleton; implemented in milestone M1 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 01](../../specs/01-ZAAMIN-DURABLE-ENGINE.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 1).
- **Kind:** core (pure domain logic; no network, database, process or file I/O).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `zaamin` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```rust,ignore
use zaamin_core::{Workflow, WorkflowContext, WorkflowError, StepOptions};

struct Greet;

#[async_trait::async_trait]
impl Workflow for Greet {
    type Input = String;
    type Output = String;
    const NAME: &'static str = "greet";
    const VERSION: u32 = 1;

    async fn run(&self, ctx: &mut WorkflowContext, name: String) -> Result<String, WorkflowError> {
        // A journaled step: it runs once; after a crash its stored result is replayed.
        // The outer `?` handles an interrupt (crash, cancel); `composed` is the step's own result.
        let composed = ctx
            .step("compose", &name, StepOptions::default(), |_step| async { Ok("hello".to_string()) })
            .await?;
        // A durable timer: the wait survives a restart of the process.
        ctx.sleep("pause", 60_000).await?;
        Ok(format!("{} {name}", composed.unwrap_or_default()))
    }
}
```

## Working on this crate

Read [spec 01](../../specs/01-ZAAMIN-DURABLE-ENGINE.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p zaamin-core --lib`.
