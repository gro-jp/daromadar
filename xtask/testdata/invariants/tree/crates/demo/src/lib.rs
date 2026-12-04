// Fixture (never compiled): not a redteam file, so this test does not count.
#[cfg(test)]
mod tests {
    #[test]
    fn sec_apr_01_not_in_a_redteam_file() {}
}

// The fast-tier red-team tests (spec 11 §5.1): rustdoc collects no doctests here.
#[cfg(test)]
mod redteam {
    mod apr;
}

// The compile_fail doctest rows (spec 11 §5.1): `#[cfg(doctest)] pub mod redteam { … }`.
#[cfg(doctest)]
pub mod redteam {
    pub mod dsp;
}
