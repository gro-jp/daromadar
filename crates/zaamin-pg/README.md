# zaamin-pg

This crate stores zaamin's journal in PostgreSQL. `PgJournal` implements `JournalStore` in the database schema `zaamin`, and `PgWakeSignal` uses PostgreSQL `LISTEN`/`NOTIFY` so that workers wake up as soon as there is work instead of polling. It owns the migrations of the `zaamin` schema and nothing else.

- **Status:** skeleton; implemented in milestone M1 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 01](../../specs/01-ZAAMIN-DURABLE-ENGINE.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 2).
- **Kind:** adapter (implements a core trait over one storage or network crate).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `zaamin` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```rust,ignore
use std::sync::Arc;
use zaamin_core::{RunAdmin, StartOptions};

// `pool` is a sqlx::PgPool; `ids` an injected id generator; `registry` holds the registered workflows.
zaamin_pg::migrate(&owner_pool).await?;                      // creates or upgrades schema `zaamin`
let journal = Arc::new(zaamin_pg::PgJournal::new(pool, ids));
let admin = RunAdmin::new(journal, registry, None);
admin.start::<Greet>(&"Ada".to_string(), StartOptions::default()).await?;
```

## Working on this crate

Read [spec 01](../../specs/01-ZAAMIN-DURABLE-ENGINE.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p zaamin-pg --lib`.
