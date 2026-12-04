//! Tracing, OTLP export, GenAI span attributes and ClickHouse analytics for daromadar.
#![forbid(unsafe_code)]
//!
//! Spec 08 owns this crate (§11–§17). Until `m4-telemetry` it holds only what M2 needs (spec 08 §11 and §15.1 "By
//! milestone"):
//!
//! | module | contents |
//! |---|---|
//! | [`outbox`] | [`outbox::OutboxRecord`] and [`outbox::AnalyticsTable`], the record type of spec 13's `Emit.outbox` (§14.3) |
//! | [`setup`] | [`setup::init`] with the local log layers only: the JSON log file and the human stderr layer (§11) |
//!
//! No exporter, no `tracing_opentelemetry` layer, no log bridge, no `Telemetry` handle and no outbox producer exist
//! before `m4-telemetry`.

pub mod outbox;
pub mod setup;
