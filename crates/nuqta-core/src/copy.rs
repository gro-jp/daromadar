//! `copy_collection` (spec 02 §5.5): moves a collection between backends unchanged, with a parity report.

use sha2::{Digest, Sha256};

use crate::error::NuqtaError;
use crate::store::VectorStore;
use crate::types::{CollectionName, Point, ReadOptions};

/// The outcome of [`copy_collection`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyReport {
    /// Points upserted into the destination.
    pub copied: u64,
    /// `count(None)` on the source after the copy.
    pub src_count: u64,
    /// `count(None)` on the destination after the copy.
    pub dst_count: u64,
    /// Counts equal and the SHA-256 digests of the ascending id sets equal.
    pub parity: bool,
}

/// Copies collection `name` from `src` to `dst` in pages of `batch` points (1..=1000).
///
/// `ensure_collection` on `dst` with the source's spec (an equal existing spec is upserted into, so a re-run after a
/// crash is idempotent; a different spec → `SpecMismatch`), then a scroll of the source with vectors and payloads
/// upserted into `dst`, then a parity check over counts and the id-set digest. Vectors copied are the source's
/// stored form (§6.3). Never drops anything.
///
/// # Errors
///
/// `CollectionNotFound` if the source lacks it, `InvalidQuery("limit")` for a bad batch, and any store error.
pub async fn copy_collection(
    src: &dyn VectorStore,
    dst: &dyn VectorStore,
    name: &CollectionName,
    batch: u32,
) -> Result<CopyReport, NuqtaError> {
    crate::validate::scroll_limit(batch)?;
    let spec = src
        .collection(name)
        .await?
        .ok_or_else(|| NuqtaError::CollectionNotFound(name.to_string()))?;
    dst.ensure_collection(spec).await?;
    let mut copied = 0u64;
    let mut after = None;
    loop {
        let page = src
            .scroll(name, None, after, batch, ReadOptions::ALL)
            .await?;
        let points: Vec<Point> = page
            .points
            .into_iter()
            .filter_map(|r| {
                Some(Point {
                    id: r.id,
                    vector: r.vector?,
                    payload: r.payload?,
                })
            })
            .collect();
        copied += u64::try_from(points.len()).unwrap_or(u64::MAX);
        if !points.is_empty() {
            dst.upsert(name, points).await?;
        }
        match page.next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    let src_count = src.count(name, None).await?;
    let dst_count = dst.count(name, None).await?;
    let parity = src_count == dst_count
        && id_digest(src, name, batch).await? == id_digest(dst, name, batch).await?;
    Ok(CopyReport {
        copied,
        src_count,
        dst_count,
        parity,
    })
}

/// SHA-256 over the collection's ascending ids (16 bytes each).
async fn id_digest(
    s: &dyn VectorStore,
    name: &CollectionName,
    batch: u32,
) -> Result<[u8; 32], NuqtaError> {
    let mut h = Sha256::new();
    let mut after = None;
    loop {
        let page = s
            .scroll(name, None, after, batch, ReadOptions::NONE)
            .await?;
        for p in &page.points {
            h.update(p.id.as_bytes());
        }
        match page.next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    Ok(h.finalize().into())
}
