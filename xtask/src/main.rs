//! `cargo xtask` entry point. All subcommands and their tests live in the library (`src/lib.rs`);
//! this file only hands control to it (spec 00 §2 row 33).
#![forbid(unsafe_code)]
// xtask is repository tooling, not shipped code: it spawns cargo, git, rustup and curl, reads the
// environment and may open sockets (spec 00 §9.1, spec 11 §3.1). The determinism bans of
// clippy.toml `disallowed-methods` therefore do not apply to it.
#![allow(clippy::disallowed_methods)]

fn main() -> std::process::ExitCode {
    xtask::main_entry()
}
