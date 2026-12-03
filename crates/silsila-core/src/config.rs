//! Configuration (spec 03 §12). silsila reads no files and no environment; the host passes this struct.

use crate::limits::{MAX_OPS_PER_BATCH, MAX_QUERY_LIMIT, MAX_TEXT_LITERAL_BYTES};
use crate::view::Direction;

/// PPR defaults (D-03-6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PprDefaults {
    /// Restart probability, `(0, 1)`. Default 0.5.
    pub alpha: f64,
    /// Push threshold, `(0, 1)`. Default 1e-4.
    pub epsilon: f64,
    /// Max adjacency entries examined. Default 10,000.
    pub work_cap: u64,
    /// Default `Both`.
    pub direction: Direction,
    /// Default 100.
    pub max_results: usize,
}

impl Default for PprDefaults {
    fn default() -> Self {
        Self {
            alpha: 0.5,
            epsilon: 1e-4,
            work_cap: 10_000,
            direction: Direction::Both,
            max_results: 100,
        }
    }
}

/// Engine configuration. The limits can be lowered, never raised: values above the constants of
/// [`crate::limits`] are clamped.
#[derive(Debug, Clone, PartialEq)]
pub struct SilsilaConfig {
    /// Default 10,000.
    pub max_ops_per_batch: usize,
    /// Default 16,384.
    pub max_text_literal_bytes: usize,
    /// Default 10,000.
    pub max_query_limit: usize,
    /// Append attempts per write before `Contention`. Default 3.
    pub write_retries: u32,
    /// PPR defaults.
    pub ppr_defaults: PprDefaults,
}

impl Default for SilsilaConfig {
    fn default() -> Self {
        Self {
            max_ops_per_batch: MAX_OPS_PER_BATCH,
            max_text_literal_bytes: MAX_TEXT_LITERAL_BYTES,
            max_query_limit: MAX_QUERY_LIMIT,
            write_retries: 3,
            ppr_defaults: PprDefaults::default(),
        }
    }
}

impl SilsilaConfig {
    /// The configuration with every limit clamped to its constant.
    #[must_use]
    pub(crate) fn clamped(mut self) -> Self {
        self.max_ops_per_batch = self.max_ops_per_batch.min(MAX_OPS_PER_BATCH);
        self.max_text_literal_bytes = self.max_text_literal_bytes.min(MAX_TEXT_LITERAL_BYTES);
        self.max_query_limit = self.max_query_limit.min(MAX_QUERY_LIMIT);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_only_lowered() {
        let cfg = SilsilaConfig {
            max_ops_per_batch: 20_000,
            max_text_literal_bytes: 10,
            max_query_limit: usize::MAX,
            ..SilsilaConfig::default()
        }
        .clamped();
        assert_eq!(cfg.max_ops_per_batch, MAX_OPS_PER_BATCH);
        assert_eq!(cfg.max_text_literal_bytes, 10);
        assert_eq!(cfg.max_query_limit, MAX_QUERY_LIMIT);
        assert_eq!(cfg.write_retries, 3);
        assert_eq!(cfg.ppr_defaults, PprDefaults::default());
    }
}
