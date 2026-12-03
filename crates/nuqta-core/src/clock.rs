//! The injected clock (spec 02 §3, spec 00 §11.1). nuqta reads time only for metadata timestamps
//! (`created_at_ms`, `OpenReport` durations, §5.3).

/// Milliseconds since the Unix epoch.
pub trait Clock: Send + Sync + 'static {
    /// The current time in ms since the Unix epoch.
    fn now_ms(&self) -> i64;
}
