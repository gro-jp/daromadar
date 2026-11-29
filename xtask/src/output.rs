//! The only place in xtask that writes to the terminal. The workspace denies `print_stdout` and
//! `print_stderr` (spec 00 §4); binaries allow them in one output module, and this is xtask's.

/// Writes one line of result output to standard output, for values other programs read (for example
/// the tag printed by `next-version`).
#[allow(clippy::print_stdout)]
pub fn line(text: &str) {
    println!("{text}");
}

/// Writes one diagnostic line (progress, notices, errors) to standard error, so that standard output
/// stays clean for results.
#[allow(clippy::print_stderr)]
pub fn notice(text: &str) {
    eprintln!("{text}");
}
