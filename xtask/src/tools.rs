//! `cargo xtask install-tools`: installs the cargo tools the gates need at the versions of
//! spec 00 §12, and the Rust 1.94 toolchain for the MSRV check (spec 00 §7, spec 11 §3.1).
//!
//! | tool | version | installed with |
//! |---|---|---|
//! | cargo-deny | 0.22.2 | `cargo install --locked cargo-deny --version 0.22.2` |
//! | cargo-llvm-cov | 0.9.2 | `cargo install --locked cargo-llvm-cov --version 0.9.2` |
//! | cargo-nextest | 0.9.152 | `cargo install --locked cargo-nextest --version 0.9.152` |
//! | Rust 1.94 | — | `rustup toolchain install 1.94 --profile minimal` |
//!
//! A tool whose `cargo <tool> --version` already reports the pinned version is not reinstalled, and
//! the 1.94 toolchain is only installed when `rustup toolchain list` does not show it, so the
//! command is quick on a machine (or CI cache) that has everything. The pinned toolchain of
//! `rust-toolchain.toml` and its components (clippy, rustfmt, llvm-tools-preview) are installed by
//! rustup itself on first use.
//!
//! CI caches the installed binaries keyed by this file's hash, so changing a version here refreshes
//! the cache.

use anyhow::Context as _;
use clap::Args;

use crate::output;
use crate::verify::exec::{Cmd, Exec, SystemExec, run_checked};

/// A cargo subcommand installed from crates.io at a fixed version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tool {
    /// The crate name (`cargo-deny`).
    pub krate: &'static str,
    /// The cargo subcommand (`deny`).
    pub subcommand: &'static str,
    /// The exact version of spec 00 §12.
    pub version: &'static str,
}

/// The tools of spec 00 §12's tooling rows.
pub const TOOLS: [Tool; 3] = [
    Tool {
        krate: "cargo-deny",
        subcommand: "deny",
        version: "0.22.2",
    },
    Tool {
        krate: "cargo-llvm-cov",
        subcommand: "llvm-cov",
        version: "0.9.2",
    },
    Tool {
        krate: "cargo-nextest",
        subcommand: "nextest",
        version: "0.9.152",
    },
];

/// The MSRV toolchain (`rust-version` of the workspace, spec 00 §7).
pub const MSRV_TOOLCHAIN: &str = "1.94";

/// Arguments of `cargo xtask install-tools` (none).
#[derive(Debug, Clone, Default, Args)]
pub struct InstallToolsArgs {}

/// `cargo <subcommand> --version`.
pub fn version_command(tool: &Tool) -> Cmd {
    Cmd::cargo([tool.subcommand, "--version"])
}

/// `cargo install --locked <crate> --version <v>`.
pub fn install_command(tool: &Tool) -> Cmd {
    Cmd::cargo(["install", "--locked", tool.krate, "--version", tool.version])
}

/// The version a `--version` line reports: the second word (`cargo-nextest 0.9.152 (abc 2026-…)`
/// gives `0.9.152`).
pub fn reported_version(stdout: &str) -> Option<&str> {
    stdout.lines().next()?.split_whitespace().nth(1)
}

/// True when `rustup toolchain list` output shows the `1.94` toolchain (`1.94-<host>`).
pub fn has_toolchain(list: &str, name: &str) -> bool {
    list.lines()
        .filter_map(|line| line.split_whitespace().next())
        .any(|toolchain| toolchain == name || toolchain.starts_with(&format!("{name}-")))
}

/// Installs whatever is missing or at another version.
///
/// # Errors
///
/// When an installer command fails or cannot start.
pub fn install(exec: &mut dyn Exec) -> anyhow::Result<()> {
    for tool in &TOOLS {
        let current = exec
            .output(&version_command(tool))
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| reported_version(&o.stdout).map(str::to_owned));
        match current.as_deref() {
            Some(v) if v == tool.version => {
                output::notice(&format!(
                    "install-tools: {} {v} already installed",
                    tool.krate
                ));
            }
            other => {
                output::notice(&format!(
                    "install-tools: installing {} {} (found: {})",
                    tool.krate,
                    tool.version,
                    other.unwrap_or("none")
                ));
                run_checked(exec, &install_command(tool))?;
            }
        }
    }
    let list = exec
        .output(&Cmd::new("rustup").args(["toolchain", "list"]))
        .context("running `rustup toolchain list` (is rustup installed?)")?;
    if has_toolchain(&list.stdout, MSRV_TOOLCHAIN) {
        output::notice(&format!(
            "install-tools: toolchain {MSRV_TOOLCHAIN} already installed"
        ));
    } else {
        run_checked(
            exec,
            &Cmd::new("rustup").args([
                "toolchain",
                "install",
                MSRV_TOOLCHAIN,
                "--profile",
                "minimal",
            ]),
        )?;
    }
    output::notice("install-tools: done");
    Ok(())
}

/// Installs the development tools.
///
/// # Errors
///
/// When an installer command fails.
pub fn run(args: InstallToolsArgs) -> anyhow::Result<()> {
    let InstallToolsArgs {} = args;
    install(&mut SystemExec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::exec::fake::FakeExec;

    #[test]
    fn versions_are_spec_00_section_12() {
        let pinned: Vec<(&str, &str)> = TOOLS.iter().map(|t| (t.krate, t.version)).collect();
        assert_eq!(
            pinned,
            [
                ("cargo-deny", "0.22.2"),
                ("cargo-llvm-cov", "0.9.2"),
                ("cargo-nextest", "0.9.152"),
            ]
        );
        assert_eq!(
            install_command(&TOOLS[2]).display(),
            "cargo install --locked cargo-nextest --version 0.9.152"
        );
        assert_eq!(version_command(&TOOLS[0]).display(), "cargo deny --version");
    }

    #[test]
    fn version_lines_are_parsed() {
        assert_eq!(reported_version("cargo-deny 0.22.2\n"), Some("0.22.2"));
        assert_eq!(
            reported_version("cargo-nextest 0.9.152 (abcdef 2026-11-01)\nrelease: 0.9.152"),
            Some("0.9.152")
        );
        assert_eq!(reported_version(""), None);
        assert_eq!(reported_version("odd"), None);
    }

    #[test]
    fn toolchain_listing() {
        let list = "1.100.1-x86_64-apple-darwin (active)\n1.94-x86_64-apple-darwin\n";
        assert!(has_toolchain(list, "1.94"));
        assert!(!has_toolchain(
            "1.94.1-x86_64-apple-darwin\n1.100.1-x86_64-apple-darwin\n",
            "1.94"
        ));
        assert!(has_toolchain("1.94\n", "1.94"));
    }

    #[test]
    fn up_to_date_machine_installs_nothing() {
        let mut exec = FakeExec::new();
        exec.reply(0, "cargo-deny 0.22.2\n", "")
            .reply(0, "cargo-llvm-cov 0.9.2\n", "")
            .reply(0, "cargo-nextest 0.9.152 (x 2026-11-01)\n", "")
            .reply(0, "1.94-x86_64-apple-darwin\n", "");
        install(&mut exec).unwrap();
        assert!(
            exec.lines().iter().all(|l| !l.contains("install ")),
            "{:?}",
            exec.lines()
        );
    }

    #[test]
    fn missing_or_outdated_tools_and_toolchain_are_installed() {
        let mut exec = FakeExec::new();
        exec.not_found() // cargo deny --version: no cargo-deny
            .reply(0, "", "") // cargo install cargo-deny
            .reply(0, "cargo-llvm-cov 0.9.1\n", "")
            .reply(0, "", "") // cargo install cargo-llvm-cov
            .reply(0, "cargo-nextest 0.9.152\n", "")
            .reply(0, "1.100.1-x86_64-apple-darwin (active)\n", "")
            .reply(0, "", ""); // rustup toolchain install
        install(&mut exec).unwrap();
        let lines = exec.lines();
        assert_eq!(
            lines[1],
            "cargo install --locked cargo-deny --version 0.22.2"
        );
        assert_eq!(
            lines[3],
            "cargo install --locked cargo-llvm-cov --version 0.9.2"
        );
        assert_eq!(
            lines.last().map(String::as_str),
            Some("rustup toolchain install 1.94 --profile minimal")
        );
    }

    #[test]
    fn a_failed_install_is_an_error() {
        let mut exec = FakeExec::new();
        exec.reply(1, "", "no such command").reply(101, "", "");
        let err = install(&mut exec).unwrap_err();
        assert!(
            err.to_string()
                .contains("cargo install --locked cargo-deny")
        );
    }
}
