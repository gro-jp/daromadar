//! The error type (spec 02 §3). Messages carry indexes, key names, counts and static reasons only, never payload
//! values or vector components; `Storage` carries a backend error kind or code, not query parameters.

/// Every nuqta error.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum NuqtaError {
    /// The collection does not exist.
    #[error("collection not found: {0}")]
    CollectionNotFound(String),
    /// The collection exists with a different spec.
    #[error("collection {0} exists with a different spec")]
    SpecMismatch(String),
    /// A spec field is out of range.
    #[error("invalid collection spec: {0}")]
    InvalidSpec(&'static str),
    /// The collection name does not match its syntax.
    #[error("invalid collection name")]
    InvalidCollectionName,
    /// A vector has the wrong length.
    #[error("point {index}: dimension {got}, expected {expected}")]
    DimensionMismatch {
        /// Index of the point in its batch (0 for a query).
        index: usize,
        /// The collection dimension.
        expected: u32,
        /// The vector length.
        got: usize,
    },
    /// A vector component is NaN or infinite.
    #[error("point {index}: non-finite component at {pos}")]
    NonFinite {
        /// Index of the point in its batch.
        index: usize,
        /// Index of the component.
        pos: usize,
    },
    /// The squared norm is zero (Cosine) or above 1e30.
    #[error("point {index}: zero or out-of-range norm")]
    BadNorm {
        /// Index of the point in its batch.
        index: usize,
    },
    /// A payload breaks a rule of §4.
    #[error("point {index}: invalid payload: {reason}")]
    InvalidPayload {
        /// Index of the point in its batch.
        index: usize,
        /// `key`, `string`, `list`, `float` or `size`.
        reason: &'static str,
    },
    /// An id occurs twice in one batch.
    #[error("duplicate point id at index {index}")]
    DuplicateId {
        /// Index of the second occurrence.
        index: usize,
    },
    /// A batch is larger than the limit.
    #[error("batch of {got} exceeds limit {max}")]
    BatchTooLarge {
        /// Items in the batch.
        got: usize,
        /// The limit.
        max: usize,
    },
    /// A filter breaks a rule of §7.3.
    #[error("invalid filter: {0}")]
    InvalidFilter(&'static str),
    /// A query or call argument is out of range.
    #[error("invalid query: {0}")]
    InvalidQuery(&'static str),
    /// The backend does not support the request.
    #[error("unsupported by this backend: {0}")]
    Unsupported(&'static str),
    /// A capacity limit was reached.
    #[error("capacity exceeded: {0}")]
    CapacityExceeded(&'static str),
    /// Stored bytes failed decoding or verification.
    #[error("corrupt stored data: {0}")]
    Corrupt(&'static str),
    /// The collection was dropped or recreated since the caller read its incarnation.
    #[error("collection {0} was dropped or recreated")]
    IncarnationChanged(String),
    /// A replay was asked for below the pruned floor.
    #[error("replay below pruned floor {floor}")]
    ReplayGap {
        /// The collection's replay floor.
        floor: u64,
    },
    /// An index lock was poisoned by a panic.
    #[error("index lock poisoned; reopen the store")]
    Poisoned,
    /// The storage backend failed (kind or code only).
    #[error("storage backend error: {0}")]
    Storage(String),
}

#[cfg(test)]
mod tests {
    use super::NuqtaError;

    #[test]
    fn messages_carry_no_values() {
        let cases = [
            (
                NuqtaError::CollectionNotFound("c".into()),
                "collection not found: c",
            ),
            (
                NuqtaError::SpecMismatch("c".into()),
                "collection c exists with a different spec",
            ),
            (
                NuqtaError::InvalidSpec("dimension"),
                "invalid collection spec: dimension",
            ),
            (NuqtaError::InvalidCollectionName, "invalid collection name"),
            (
                NuqtaError::DimensionMismatch {
                    index: 2,
                    expected: 3,
                    got: 4,
                },
                "point 2: dimension 4, expected 3",
            ),
            (
                NuqtaError::NonFinite { index: 1, pos: 7 },
                "point 1: non-finite component at 7",
            ),
            (
                NuqtaError::BadNorm { index: 0 },
                "point 0: zero or out-of-range norm",
            ),
            (
                NuqtaError::InvalidPayload {
                    index: 3,
                    reason: "key",
                },
                "point 3: invalid payload: key",
            ),
            (
                NuqtaError::DuplicateId { index: 5 },
                "duplicate point id at index 5",
            ),
            (
                NuqtaError::BatchTooLarge {
                    got: 5000,
                    max: 4096,
                },
                "batch of 5000 exceeds limit 4096",
            ),
            (NuqtaError::InvalidFilter("depth"), "invalid filter: depth"),
            (NuqtaError::InvalidQuery("k"), "invalid query: k"),
            (
                NuqtaError::Unsupported("prefix"),
                "unsupported by this backend: prefix",
            ),
            (
                NuqtaError::CapacityExceeded("slots"),
                "capacity exceeded: slots",
            ),
            (NuqtaError::Corrupt("tag"), "corrupt stored data: tag"),
            (
                NuqtaError::IncarnationChanged("c".into()),
                "collection c was dropped or recreated",
            ),
            (
                NuqtaError::ReplayGap { floor: 9 },
                "replay below pruned floor 9",
            ),
            (
                NuqtaError::Poisoned,
                "index lock poisoned; reopen the store",
            ),
            (
                NuqtaError::Storage("io".into()),
                "storage backend error: io",
            ),
        ];
        for (e, text) in cases {
            assert_eq!(e.to_string(), text);
        }
    }
}
