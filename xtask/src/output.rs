//! The only place in xtask that writes to the terminal. The workspace denies `print_stdout` and
//! `print_stderr` (spec 00 §4); binaries allow them in one output module, and this is xtask's.

/// Writes one line, and forgets it when nobody takes it.
fn write_lossy(mut to: impl std::io::Write, text: &str) {
    let _ = writeln!(to, "{text}").and_then(|()| to.flush());
}

/// Writes one line of result output to standard output, for values other programs read (for example
/// the tag printed by `next-version`).
#[allow(clippy::print_stdout)]
pub fn line(text: &str) {
    println!("{text}");
}

/// [`line`] for a command that must not stop when nobody reads its output any more (`probes run ... | head`):
/// `println!` panics then.
pub fn line_lossy(text: &str) {
    write_lossy(std::io::stdout().lock(), text);
}

/// Writes one diagnostic line (progress, notices, errors) to standard error, so that standard output
/// stays clean for results. Never panics: a notice is also written by drop guards and between a paid turn and
/// its capture, when a closed standard error must not stop anything.
pub fn notice(text: &str) {
    write_lossy(std::io::stderr().lock(), text);
}

#[cfg(test)]
mod tests {
    /// A stream that nobody reads any more, or whose disk is full.
    struct Broken;

    impl std::io::Write for Broken {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }

    #[test]
    fn a_line_that_nobody_reads_is_lost_and_nothing_else_happens() {
        super::write_lossy(Broken, "x");
        let mut out = Vec::new();
        super::write_lossy(&mut out, "a line");
        assert_eq!(out, b"a line\n");
    }
}
