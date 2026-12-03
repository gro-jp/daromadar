//! Limits (spec 03 §3). `SilsilaConfig` can lower the batch, literal and query limits, never raise them.

/// Text literal size in bytes.
pub const MAX_TEXT_LITERAL_BYTES: usize = 16_384;
/// Ops per write batch.
pub const MAX_OPS_PER_BATCH: usize = 10_000;
/// Query `limit`.
pub const MAX_QUERY_LIMIT: usize = 10_000;
/// PPR seeds.
pub const MAX_PPR_SEEDS: usize = 1_024;
/// PPR `max_results`.
pub const MAX_PPR_RESULTS: usize = 10_000;
/// Versions or nodes listed in one redaction request (each list).
pub const MAX_REDACT_TARGETS: usize = 1_024;
/// Redaction targets after `Expand::SameObject`.
pub const MAX_REDACT_EXPANDED: usize = 10_000;
/// `source_id` of a batch, a revision or a provenance.
pub const MAX_SOURCE_ID_BYTES: usize = 256;
/// Idempotency key.
pub const MAX_IDEMPOTENCY_KEY_BYTES: usize = 256;
/// Predicate description.
pub const MAX_DESCRIPTION_BYTES: usize = 1_024;
/// Provenance attribute entries.
pub const MAX_PROVENANCE_ATTRIBUTES: usize = 32;
/// Provenance attribute key.
pub const MAX_PROVENANCE_KEY_BYTES: usize = 64;
/// Provenance attribute value.
pub const MAX_PROVENANCE_VALUE_BYTES: usize = 1_024;
/// Redaction ticket id.
pub const MAX_TICKET_ID_BYTES: usize = 128;
/// Redaction reason.
pub const MAX_REASON_BYTES: usize = 256;
/// Redaction marker.
pub const MAX_MARKER_BYTES: usize = 64;
