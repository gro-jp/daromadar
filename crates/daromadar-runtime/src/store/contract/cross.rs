//! Contract cases of cases that span several groups (spec 12 §18's list).
//!
//! Each case is `pub async fn <case>(env: &ContractEnv)` in this file and one line
//! `$crate::__control_store_case!($ctor, cross::<case>);` in the macro below.

#[allow(unused_imports)]
use super::ContractEnv;

/// Expands one `#[tokio::test]` per case of this group (used by `assert_control_store_contract!`).
#[doc(hidden)]
#[macro_export]
macro_rules! __control_store_contract_cross {
    ($ctor:expr) => {};
}
