//! Temporal views and the visibility predicate (spec 03 §5.1).

use crate::model::{EpochMs, FactVersion, Interval, Rev};

/// The transaction-time axis of a view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TxView {
    /// The head revision.
    Current,
    /// What revision `r` believed (`r > head` → `RevisionInFuture`).
    AsOfRev(Rev),
    /// What the store believed at a wall-clock time: `rev_at_time(t)` (§5.2).
    AsOfTime(EpochMs),
}

/// The valid-time axis of a view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValidView {
    /// True at one instant.
    At(EpochMs),
    /// True at some point of an interval.
    Overlapping(Interval),
    /// Every valid time.
    All,
}

/// A point or range on both axes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TemporalView {
    /// Transaction time.
    pub tx: TxView,
    /// Valid time.
    pub valid: ValidView,
}

impl TemporalView {
    /// `{ Current, At(now) }`; the caller supplies `now` (queries never read a clock).
    #[must_use]
    pub fn current(now: EpochMs) -> Self {
        Self {
            tx: TxView::Current,
            valid: ValidView::At(now),
        }
    }

    /// `{ Current, At(t) }`.
    #[must_use]
    pub fn valid_at(t: EpochMs) -> Self {
        Self::current(t)
    }

    /// `{ AsOfRev(r), valid }`.
    #[must_use]
    pub fn as_of_rev(r: Rev, valid: ValidView) -> Self {
        Self {
            tx: TxView::AsOfRev(r),
            valid,
        }
    }

    /// `{ AsOfTime(tx_time), valid }`.
    #[must_use]
    pub fn as_of_time(tx_time: EpochMs, valid: ValidView) -> Self {
        Self {
            tx: TxView::AsOfTime(tx_time),
            valid,
        }
    }
}

/// Edge direction for neighbour queries and PPR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Direction {
    /// Subject → object.
    Out,
    /// Object → subject.
    In,
    /// Both.
    Both,
}

/// The visibility predicate of spec 03 §5.1 on a stored version at the resolved revision `r`.
#[must_use]
pub fn visible(v: &FactVersion, r: Rev, valid: &ValidView) -> bool {
    tx_visible(v.body.tx_from, v.tx_to, r) && valid_visible(&v.body.valid, valid)
}

pub(crate) fn tx_visible(tx_from: Rev, tx_to: Option<Rev>, r: Rev) -> bool {
    tx_from <= r && tx_to.is_none_or(|to| r < to)
}

pub(crate) fn valid_visible(i: &Interval, valid: &ValidView) -> bool {
    match valid {
        ValidView::At(t) => i.contains(*t),
        ValidView::Overlapping(w) => i.overlaps(w),
        ValidView::All => true,
    }
}
