//! Pooling, L2 normalisation, prefix application and batch checks shared by every runner (spec 02 §20.4), so the
//! feature-gated runner files keep only model loading, tokenizer calls and the forward pass.

use nuqta_core::{EmbedError, Vector};

/// Most texts in one `embed_passages` call.
pub const MAX_BATCH: usize = 256;

/// Rejects batches above [`MAX_BATCH`] and empty or whitespace-only texts.
///
/// # Errors
///
/// `BatchTooLarge(n)` or `EmptyInput(index)`.
pub fn check_batch(texts: &[&str]) -> Result<(), EmbedError> {
    if texts.len() > MAX_BATCH {
        return Err(EmbedError::BatchTooLarge(texts.len()));
    }
    if let Some(i) = texts.iter().position(|t| t.trim().is_empty()) {
        return Err(EmbedError::EmptyInput(i));
    }
    Ok(())
}

/// `prefix + text`.
#[must_use]
pub fn apply_prefix(prefix: &str, text: &str) -> String {
    let mut s = String::with_capacity(prefix.len() + text.len());
    s.push_str(prefix);
    s.push_str(text);
    s
}

/// L2-normalises in place (norm computed in f64); `false` for a zero or non-finite vector (left unchanged).
pub fn l2_normalize(v: &mut [f32]) -> bool {
    nuqta_core::score::normalize(v)
}

/// The first row (CLS token) of a row-major `seq_len × dims` hidden-state matrix.
#[must_use]
pub fn cls_pool(hidden: &[f32], dims: usize) -> Option<Vec<f32>> {
    hidden.get(..dims).map(<[f32]>::to_vec)
}

/// The mean of the rows `ids` of a row-major `vocab × dims` table; `None` when no id is in range.
#[must_use]
pub fn mean_of_rows(table: &[f32], dims: usize, ids: &[u32]) -> Option<Vec<f32>> {
    if dims == 0 {
        return None;
    }
    let rows = table.len() / dims;
    let mut acc = vec![0.0f64; dims];
    let mut n = 0u32;
    for &id in ids {
        let r = usize::try_from(id).unwrap_or(usize::MAX);
        if r >= rows {
            continue;
        }
        for (a, x) in acc.iter_mut().zip(&table[r * dims..(r + 1) * dims]) {
            *a += f64::from(*x);
        }
        n += 1;
    }
    if n == 0 {
        return None;
    }
    Some(
        acc.into_iter()
            .map(|a| nuqta_core::quant::f64_to_f32(a / f64::from(n)))
            .collect(),
    )
}

/// Finishes one output vector: checks length and finiteness, then normalises when `normalize` is set.
///
/// # Errors
///
/// `Inference` for a wrong length, a non-finite component or a zero vector that must be normalised.
pub fn finish(mut v: Vec<f32>, dims: usize, normalize: bool) -> Result<Vector, EmbedError> {
    if v.len() != dims {
        return Err(EmbedError::Inference(format!(
            "output length {} (expected {dims})",
            v.len()
        )));
    }
    if v.iter().any(|x| !x.is_finite()) {
        return Err(EmbedError::Inference("non-finite output".into()));
    }
    if normalize && !l2_normalize(&mut v) {
        return Err(EmbedError::Inference("zero output vector".into()));
    }
    Ok(Vector(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_limits_and_empty_inputs() {
        let many = vec!["x"; 257];
        assert!(matches!(
            check_batch(&many),
            Err(EmbedError::BatchTooLarge(257))
        ));
        assert!(check_batch(&vec!["x"; 256]).is_ok());
        assert!(matches!(
            check_batch(&["a", " \t\n", "b"]),
            Err(EmbedError::EmptyInput(1))
        ));
        assert!(matches!(check_batch(&[""]), Err(EmbedError::EmptyInput(0))));
        assert!(check_batch(&[]).is_ok());
    }

    #[test]
    fn prefixes_and_pooling() {
        assert_eq!(apply_prefix("query: ", "x"), "query: x");
        assert_eq!(apply_prefix("", "x"), "x");
        let hidden = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        assert_eq!(cls_pool(&hidden, 2), Some(vec![1.0, 2.0]));
        assert_eq!(cls_pool(&hidden, 7), None);
        let table = [1.0, 0.0, 3.0, 4.0, 0.0, 2.0];
        assert_eq!(mean_of_rows(&table, 2, &[0, 1]), Some(vec![2.0, 2.0]));
        assert_eq!(
            mean_of_rows(&table, 2, &[2, 9]),
            Some(vec![0.0, 2.0]),
            "out-of-range ids are skipped"
        );
        assert_eq!(mean_of_rows(&table, 2, &[9]), None);
        assert_eq!(mean_of_rows(&table, 0, &[0]), None);
    }

    #[test]
    fn finishing_checks_and_normalises() {
        assert_eq!(finish(vec![3.0, 4.0], 2, true).unwrap().0, vec![0.6, 0.8]);
        assert_eq!(finish(vec![3.0, 4.0], 2, false).unwrap().0, vec![3.0, 4.0]);
        assert!(matches!(
            finish(vec![1.0], 2, true),
            Err(EmbedError::Inference(_))
        ));
        assert!(matches!(
            finish(vec![f32::NAN, 1.0], 2, true),
            Err(EmbedError::Inference(_))
        ));
        assert!(matches!(
            finish(vec![0.0, 0.0], 2, true),
            Err(EmbedError::Inference(_))
        ));
        let mut z = [0.0f32];
        assert!(!l2_normalize(&mut z));
    }
}
