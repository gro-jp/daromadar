//! T-3 fixture integration test: spawns the `tbin` binary through `CARGO_BIN_EXE_tbin`.
#![forbid(unsafe_code)]

#[test]
fn answer() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tbin"))
        .arg("--answer")
        .output()
        .expect("tbin runs");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "42");
}
