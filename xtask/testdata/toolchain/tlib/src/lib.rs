//! T-2/T-3 fixture library: `a` and `b` are reached only by their own unit tests, `only_via_bin` only
//! through the `tbin` binary that `tbin`'s integration test spawns.
#![forbid(unsafe_code)]

/// Reached by `tests::a` only.
pub fn a() -> u32 {
    1
}

/// Reached by `tests::b` only.
pub fn b() -> u32 {
    2
}

/// Reached only through the `tbin` binary.
pub fn only_via_bin() -> u32 {
    42
}

#[cfg(test)]
mod tests {
    #[test]
    fn a() {
        assert_eq!(super::a(), 1);
    }

    #[test]
    fn b() {
        assert_eq!(super::b(), 2);
    }
}
