//! Filter AST, point-wise evaluation and validation (spec 02 §7).

mod eval;

pub use eval::{Evaluator, KeyIndexes, KeywordKey, SlotSource};

use crate::error::NuqtaError;
use crate::types::{Payload, PayloadValue, PointId, is_valid_payload_key};

/// A boolean payload filter. The empty filter matches every live point.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct Filter {
    /// Every condition true (empty → true).
    pub must: Vec<Condition>,
    /// At least `min_should` conditions true (empty → true).
    pub should: Vec<Condition>,
    /// `None` = 1 when `should` is non-empty.
    pub min_should: Option<u32>,
    /// No condition true (empty → true).
    pub must_not: Vec<Condition>,
}

/// One condition (§7.2).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Condition {
    /// `v == x`, or a list containing `x`.
    Eq {
        /// Payload key.
        key: String,
        /// The value.
        value: Scalar,
    },
    /// `Eq` true for at least one value.
    In {
        /// Payload key.
        key: String,
        /// 1..=1024 values.
        values: Vec<Scalar>,
    },
    /// An `Int` (or an `IntList` element) within all given bounds.
    RangeI64 {
        /// Payload key.
        key: String,
        /// Exclusive lower bound.
        gt: Option<i64>,
        /// Inclusive lower bound.
        gte: Option<i64>,
        /// Exclusive upper bound.
        lt: Option<i64>,
        /// Inclusive upper bound.
        lte: Option<i64>,
    },
    /// A `Float` within all given bounds.
    RangeF64 {
        /// Payload key.
        key: String,
        /// Exclusive lower bound.
        gt: Option<f64>,
        /// Inclusive lower bound.
        gte: Option<f64>,
        /// Exclusive upper bound.
        lt: Option<f64>,
        /// Inclusive upper bound.
        lte: Option<f64>,
    },
    /// A `Str` (or a `StrList` element) starting with `prefix` (byte prefix, not text search).
    Prefix {
        /// Payload key.
        key: String,
        /// ≤ 8192 bytes.
        prefix: String,
    },
    /// The value is `Null`.
    IsNull {
        /// Payload key.
        key: String,
    },
    /// The key is present (any value, including `Null` and empty lists).
    HasKey {
        /// Payload key.
        key: String,
    },
    /// The point id is one of `ids`.
    HasId {
        /// 1..=4096 ids.
        ids: Vec<PointId>,
    },
    /// A nested filter.
    Nested(Box<Filter>),
}

/// A value for `Eq` / `In`. There is no Float equality: use `RangeF64`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Scalar {
    /// A boolean.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A string.
    Str(String),
}

/// Limits of §7.3.
pub mod limits {
    /// Maximum nesting depth (the top-level filter is depth 1).
    pub const MAX_DEPTH: usize = 8;
    /// Maximum total number of conditions, nested ones included.
    pub const MAX_CONDITIONS: usize = 256;
    /// Maximum `In.values`.
    pub const MAX_IN_VALUES: usize = 1024;
    /// Maximum `HasId.ids`.
    pub const MAX_HAS_ID: usize = 4096;
    /// Maximum `Prefix.prefix` bytes.
    pub const MAX_PREFIX_BYTES: usize = 8192;
}

/// Whether `filter` matches the point (§7.2).
#[must_use]
pub fn matches(filter: &Filter, payload: &Payload, id: &PointId) -> bool {
    let must = filter.must.iter().all(|c| cond_matches(c, payload, id));
    if !must {
        return false;
    }
    if !filter.should.is_empty() {
        let need = filter
            .min_should
            .map_or(1, |n| usize::try_from(n).unwrap_or(usize::MAX));
        let mut hit = 0usize;
        for c in &filter.should {
            if cond_matches(c, payload, id) {
                hit += 1;
                if hit >= need {
                    break;
                }
            }
        }
        if hit < need {
            return false;
        }
    }
    !filter.must_not.iter().any(|c| cond_matches(c, payload, id))
}

/// Whether one condition is true for the point (§7.2 table).
#[must_use]
pub fn cond_matches(c: &Condition, payload: &Payload, id: &PointId) -> bool {
    match c {
        Condition::Eq { key, value } => payload.get(key).is_some_and(|v| eq_matches(v, value)),
        Condition::In { key, values } => payload
            .get(key)
            .is_some_and(|v| values.iter().any(|x| eq_matches(v, x))),
        Condition::RangeI64 {
            key,
            gt,
            gte,
            lt,
            lte,
        } => match payload.get(key) {
            Some(PayloadValue::Int(n)) => in_i64(*n, *gt, *gte, *lt, *lte),
            Some(PayloadValue::IntList(l)) => l.iter().any(|n| in_i64(*n, *gt, *gte, *lt, *lte)),
            _ => false,
        },
        Condition::RangeF64 {
            key,
            gt,
            gte,
            lt,
            lte,
        } => match payload.get(key) {
            Some(PayloadValue::Float(x)) => in_f64(*x, *gt, *gte, *lt, *lte),
            _ => false,
        },
        Condition::Prefix { key, prefix } => {
            let p = prefix.as_bytes();
            match payload.get(key) {
                Some(PayloadValue::Str(s)) => s.as_bytes().starts_with(p),
                Some(PayloadValue::StrList(l)) => l.iter().any(|s| s.as_bytes().starts_with(p)),
                _ => false,
            }
        }
        Condition::IsNull { key } => matches!(payload.get(key), Some(PayloadValue::Null)),
        Condition::HasKey { key } => payload.contains_key(key),
        Condition::HasId { ids } => ids.contains(id),
        Condition::Nested(f) => matches(f, payload, id),
    }
}

fn eq_matches(v: &PayloadValue, x: &Scalar) -> bool {
    match (v, x) {
        (PayloadValue::Bool(a), Scalar::Bool(b)) => a == b,
        (PayloadValue::Int(a), Scalar::Int(b)) => a == b,
        (PayloadValue::IntList(l), Scalar::Int(b)) => l.contains(b),
        (PayloadValue::Str(a), Scalar::Str(b)) => a == b,
        (PayloadValue::StrList(l), Scalar::Str(b)) => l.iter().any(|s| s == b),
        _ => false,
    }
}

pub(crate) fn in_i64(
    n: i64,
    gt: Option<i64>,
    gte: Option<i64>,
    lt: Option<i64>,
    lte: Option<i64>,
) -> bool {
    gt.is_none_or(|b| n > b)
        && gte.is_none_or(|b| n >= b)
        && lt.is_none_or(|b| n < b)
        && lte.is_none_or(|b| n <= b)
}

fn in_f64(x: f64, gt: Option<f64>, gte: Option<f64>, lt: Option<f64>, lte: Option<f64>) -> bool {
    gt.is_none_or(|b| x > b)
        && gte.is_none_or(|b| x >= b)
        && lt.is_none_or(|b| x < b)
        && lte.is_none_or(|b| x <= b)
}

/// Validates a filter (§7.3).
///
/// # Errors
///
/// [`NuqtaError::InvalidFilter`] with the rule that failed: `depth`, `conditions`, `in`, `has_id`, `min_should`,
/// `range`, `key` or `prefix`.
pub fn validate_filter(filter: &Filter) -> Result<(), NuqtaError> {
    let mut count = 0usize;
    validate_at(filter, 1, &mut count)
}

fn validate_at(f: &Filter, depth: usize, count: &mut usize) -> Result<(), NuqtaError> {
    if depth > limits::MAX_DEPTH {
        return Err(NuqtaError::InvalidFilter("depth"));
    }
    if let Some(n) = f.min_should {
        let n = usize::try_from(n).unwrap_or(usize::MAX);
        if f.should.is_empty() || n == 0 || n > f.should.len() {
            return Err(NuqtaError::InvalidFilter("min_should"));
        }
    }
    for c in f.must.iter().chain(&f.should).chain(&f.must_not) {
        *count += 1;
        if *count > limits::MAX_CONDITIONS {
            return Err(NuqtaError::InvalidFilter("conditions"));
        }
        validate_condition(c, depth, count)?;
    }
    Ok(())
}

fn key_ok(key: &str) -> Result<(), NuqtaError> {
    if is_valid_payload_key(key) {
        Ok(())
    } else {
        Err(NuqtaError::InvalidFilter("key"))
    }
}

fn validate_condition(c: &Condition, depth: usize, count: &mut usize) -> Result<(), NuqtaError> {
    match c {
        Condition::Eq { key, .. } | Condition::IsNull { key } | Condition::HasKey { key } => {
            key_ok(key)
        }
        Condition::In { key, values } => {
            key_ok(key)?;
            if values.is_empty() || values.len() > limits::MAX_IN_VALUES {
                return Err(NuqtaError::InvalidFilter("in"));
            }
            Ok(())
        }
        Condition::RangeI64 {
            key,
            gt,
            gte,
            lt,
            lte,
        } => {
            key_ok(key)?;
            range_shape(gt.is_some(), gte.is_some(), lt.is_some(), lte.is_some())
        }
        Condition::RangeF64 {
            key,
            gt,
            gte,
            lt,
            lte,
        } => {
            key_ok(key)?;
            if [gt, gte, lt, lte]
                .iter()
                .any(|b| b.is_some_and(|x| !x.is_finite()))
            {
                return Err(NuqtaError::InvalidFilter("range"));
            }
            range_shape(gt.is_some(), gte.is_some(), lt.is_some(), lte.is_some())
        }
        Condition::Prefix { key, prefix } => {
            key_ok(key)?;
            if prefix.len() > limits::MAX_PREFIX_BYTES {
                return Err(NuqtaError::InvalidFilter("prefix"));
            }
            Ok(())
        }
        Condition::HasId { ids } => {
            if ids.is_empty() || ids.len() > limits::MAX_HAS_ID {
                return Err(NuqtaError::InvalidFilter("has_id"));
            }
            Ok(())
        }
        Condition::Nested(f) => validate_at(f, depth + 1, count),
    }
}

fn range_shape(gt: bool, gte: bool, lt: bool, lte: bool) -> Result<(), NuqtaError> {
    if !(gt || gte || lt || lte) || (gt && gte) || (lt && lte) {
        return Err(NuqtaError::InvalidFilter("range"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
