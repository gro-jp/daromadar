//! `daromadar` command-line entry point: the milestone M0 skeleton (spec 11 §3.1, spec 00 §4).
//!
//! It answers `daromadar --version` with `daromadar <version>` and exit status 0, so every release
//! reports its version. Any other invocation prints a one-line notice to standard error and exits
//! with status 2 (USAGE). The crate's implementing milestone replaces this file with a thin caller
//! of the clap-based `src/lib.rs`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

/// Exit status for an invocation the skeleton does not handle (2, USAGE; spec 00 §4, spec 09 §9.2).
const EXIT_USAGE: u8 = 2;

// The skeleton has no output module yet, so its two output lines are allowed here.
#[allow(clippy::print_stdout, clippy::print_stderr)]
fn main() -> ExitCode {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--version")
    {
        println!("daromadar {}", env!("CARGO_PKG_VERSION"));
        ExitCode::SUCCESS
    } else {
        eprintln!("daromadar: not implemented yet; only `daromadar --version` works in this build");
        ExitCode::from(EXIT_USAGE)
    }
}
