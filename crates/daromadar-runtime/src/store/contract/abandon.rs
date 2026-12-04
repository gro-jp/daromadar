//! Contract cases of `abandon_turn`: the recovery repair and the decertification of a violating provider (spec 12 §10.1).
//!
//! Each case is `pub async fn <case>(env: &ContractEnv)` in this file and one line
//! `$crate::__control_store_case!($ctor, abandon::<case>);` in the macro below.

#[allow(unused_imports)]
use super::ContractEnv;

/// Expands one `#[tokio::test]` per case of this group (used by `assert_control_store_contract!`).
#[doc(hidden)]
#[macro_export]
macro_rules! __control_store_contract_abandon {
    ($ctor:expr) => {};
}
