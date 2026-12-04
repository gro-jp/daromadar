// Fixture (never compiled): a compile_fail doctest row inside `#[cfg(doctest)] pub mod redteam`.
/// ```compile_fail
/// let permit = demo::DispatchPermit { call_id: 1 };
/// ```
pub fn sec_dsp_01_permit_not_constructible() {}
