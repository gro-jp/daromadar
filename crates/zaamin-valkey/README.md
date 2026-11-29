# zaamin-valkey

An optional wake-up channel for zaamin workers over Valkey (a Redis-compatible server) pub/sub. PostgreSQL `LISTEN`/`NOTIFY` from `zaamin-pg` is the default; this crate is for setups that already run Valkey. If Valkey goes away, workers fall back to polling and still finish their runs.

- **Status:** skeleton; implemented in milestone M8 ([spec 11 §3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Today the crate contains only its manifest, a one-line `src/lib.rs` and an empty `testdata/` directory.
- **Defined by:** [spec 01](../../specs/01-ZAAMIN-DURABLE-ENGINE.md); its place in the crate graph and the crates it may depend on are in [spec 00 §2](../../specs/00-WORKSPACE-AND-CRATE-DAG.md) (row 3).
- **Kind:** adapter (implements a core trait over one storage or network crate).
- **Licence:** MIT OR Apache-2.0.
- **Standalone:** `zaamin` is one of the four engines. Its crates never depend on daromadar or on another engine, so they can be used on their own.

## Planned usage

**Planned, not implemented yet.** This sketch shows the intended shape of the API from the spec; names and signatures may still change and none of it compiles today.

```rust,ignore
// `client` is a redis::Client for the Valkey server.
let wake = std::sync::Arc::new(zaamin_valkey::ValkeyWakeSignal::new(client, "zaamin:wake"));
let journal = zaamin_pg::PgJournal::new(pool, ids).with_publisher(wake.clone());
```

## Working on this crate

Read [spec 01](../../specs/01-ZAAMIN-DURABLE-ENGINE.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` and run with `cargo nextest run -p zaamin-valkey --lib`.
