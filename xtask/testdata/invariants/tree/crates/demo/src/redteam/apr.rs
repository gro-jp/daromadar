// Fixture (never compiled).
#[tokio::test]
async fn sec_apr_02_first_write_wins() {}

#[test]
fn sec_zzz_99_orphan() {}

/// ```compile_fail
/// let _: u8 = "rustdoc never collects this: the module is cfg(test)";
/// ```
pub struct sec_apr_04_not_collected;
