//! SEC-TNT-01 (spec 14 §10, INV-10): a run's taint only grows. A property test runs random
//! sequences of every operation that builds or combines a `TaintSet` (`union`, `|`, `|=`,
//! `from_bits` and serde) and checks after each step that nothing was lost. The type has no
//! removal: no `remove`, `BitAnd`, `Not` or `Sub` (spec 00 §15.1).

use proptest::prelude::*;

use crate::TaintSet;

/// One operation on the run's taint.
#[derive(Clone, Debug)]
enum Op {
    /// `taint = taint.union(TaintSet::from_bits(bits))` with known bits.
    Union(u16),
    /// `taint = taint | other`.
    BitOr(u16),
    /// `taint |= other`.
    BitOrAssign(u16),
    /// Stored bits read back through `from_bits` (any `u16`, unknown bits included) and merged.
    FromBits(u16),
    /// The taint written as JSON and read back.
    SerdeRoundTrip,
    /// Arbitrary stored JSON read through serde and merged when it decodes.
    SerdeDecode(i64),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0u16..=TaintSet::KNOWN_BITS).prop_map(Op::Union),
        (0u16..=TaintSet::KNOWN_BITS).prop_map(Op::BitOr),
        (0u16..=TaintSet::KNOWN_BITS).prop_map(Op::BitOrAssign),
        any::<u16>().prop_map(Op::FromBits),
        Just(Op::SerdeRoundTrip),
        (-2i64..=70_000).prop_map(Op::SerdeDecode),
    ]
}

fn known(bits: u16) -> TaintSet {
    TaintSet::from_bits(bits & TaintSet::KNOWN_BITS).unwrap()
}

/// Applies `op`; returns the new taint.
fn apply(taint: TaintSet, op: &Op) -> TaintSet {
    match *op {
        Op::Union(bits) => taint.union(known(bits)),
        Op::BitOr(bits) => taint | known(bits),
        Op::BitOrAssign(bits) => {
            let mut t = taint;
            t |= known(bits);
            t
        }
        Op::FromBits(bits) => match TaintSet::from_bits(bits) {
            Ok(stored) => {
                assert_eq!(bits & !TaintSet::KNOWN_BITS, 0);
                taint | stored
            }
            Err(e) => {
                assert_eq!(
                    e.bits,
                    bits & !TaintSet::KNOWN_BITS,
                    "unknown bits reported"
                );
                assert_ne!(e.bits, 0);
                taint
            }
        },
        Op::SerdeRoundTrip => {
            let json = serde_json::to_string(&taint).unwrap();
            let back: TaintSet = serde_json::from_str(&json).unwrap();
            assert_eq!(back, taint, "serde keeps every bit");
            back
        }
        Op::SerdeDecode(n) => match serde_json::from_str::<TaintSet>(&n.to_string()) {
            Ok(stored) => {
                let n = u16::try_from(n).unwrap();
                assert_eq!(n & !TaintSet::KNOWN_BITS, 0, "only known bits decode");
                assert_eq!(stored.bits(), n);
                taint | stored
            }
            Err(_) => {
                assert!(
                    u16::try_from(n).map_or(true, |n| n & !TaintSet::KNOWN_BITS != 0),
                    "{n} should have decoded"
                );
                taint
            }
        },
    }
}

/// Runs `ops` from `start` and checks monotonicity after every step.
fn check_monotone(start: u16, ops: &[Op]) -> Result<(), TestCaseError> {
    let mut taint = known(start);
    let mut seen = taint;
    for op in ops {
        let next = apply(taint, op);
        prop_assert!(
            next.contains(taint),
            "{op:?} lost bits: {taint:?} -> {next:?}"
        );
        prop_assert_eq!(next.bits() & !TaintSet::KNOWN_BITS, 0);
        seen |= next;
        prop_assert_eq!(
            next,
            seen,
            "taint equals the union of everything merged so far"
        );
        taint = next;
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn sec_tnt_01_taint_is_monotone_under_any_operation_sequence(
        start in 0u16..=TaintSet::KNOWN_BITS,
        ops in proptest::collection::vec(op(), 0..24),
    ) {
        check_monotone(start, &ops)?;
    }
}

mod slow {
    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(8192))]

        /// spec 14 Tests: SEC-TNT-01 with a large case count in the slow tier.
        #[test]
        fn sec_tnt_01_taint_is_monotone_many_cases(
            start in 0u16..=TaintSet::KNOWN_BITS,
            ops in proptest::collection::vec(op(), 0..64),
        ) {
            check_monotone(start, &ops)?;
        }
    }
}
