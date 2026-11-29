//! The planted-violation check of `cargo xtask verify --full` (spec 00 §Tests, spec 11 §7.2).
//!
//! It proves that the two independent guards against an I/O crate in an engine core really fire:
//!
//! 1. copy the workspace (without `target/` and `.git/`) into a temporary directory;
//! 2. add `reqwest = { workspace = true }` to `crates/zaamin-core/Cargo.toml` and let cargo record
//!    the new dependency in the copy's `Cargo.lock` (`cargo metadata`, without `--locked`);
//! 3. `cargo xtask dag` in the copy must exit 1 and report rule R2;
//! 4. `cargo deny check bans` in the copy must fail on `reqwest` (its `[bans]` wrapper list does not
//!    include zaamin-core).
//!
//! The step fails if either guard lets the violation through. The copy builds xtask against the same
//! target directory as the original (`CARGO_TARGET_DIR`, defaulting to `<root>/target`), so only the
//! xtask crate itself is recompiled.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use toml_edit::{DocumentMut, InlineTable, Item, Table, Value};

use crate::output;
use crate::verify::exec::{Cmd, EnvView, Exec, Output};

/// The crate that receives the planted dependency.
pub const VICTIM: &str = "crates/zaamin-core/Cargo.toml";

/// Directory names never copied.
const SKIPPED_DIRS: [&str; 2] = ["target", ".git"];

/// Runs the check.
///
/// # Errors
///
/// When the copy cannot be prepared, a command cannot run, or a guard does not fire.
pub fn run(exec: &mut dyn Exec, root: &Path, env: &EnvView) -> anyhow::Result<()> {
    let copy = std::env::temp_dir().join(format!("daromadar-planted-{}", std::process::id()));
    let result = run_in(exec, root, &copy, env);
    let _ = std::fs::remove_dir_all(&copy);
    result
}

fn run_in(exec: &mut dyn Exec, root: &Path, copy: &Path, env: &EnvView) -> anyhow::Result<()> {
    let _ = std::fs::remove_dir_all(copy);
    let files = copy_workspace(root, copy)?;
    output::notice(&format!(
        "planted violation: copied {files} files to {}",
        copy.display()
    ));
    let manifest = copy.join(VICTIM);
    let text = std::fs::read_to_string(&manifest)
        .with_context(|| format!("reading {}", manifest.display()))?;
    std::fs::write(&manifest, plant_reqwest(&text)?)
        .with_context(|| format!("writing {}", manifest.display()))?;

    let target_dir = env
        .get("CARGO_TARGET_DIR")
        .map_or_else(|| root.join("target"), PathBuf::from);
    let in_copy = |cmd: Cmd| {
        cmd.current_dir(copy)
            .env("CARGO_TARGET_DIR", target_dir.display().to_string())
    };

    let refresh = in_copy(Cmd::cargo(["metadata", "--format-version", "1"]));
    let out = exec
        .output(&refresh)
        .with_context(|| format!("running `{refresh}`"))?;
    if !out.status.success() {
        bail!(
            "planted violation: `{refresh}` could not record reqwest in the copy's Cargo.lock: {}",
            out.stderr.trim()
        );
    }
    let dag_cmd = in_copy(Cmd::cargo(["xtask", "dag"]));
    let dag = exec
        .output(&dag_cmd)
        .with_context(|| format!("running `{dag_cmd}`"))?;
    let deny_cmd = in_copy(Cmd::cargo(["deny", "check", "bans"]));
    let deny = exec
        .output(&deny_cmd)
        .with_context(|| format!("running `{deny_cmd}`"))?;
    evaluate(&dag, &deny)
}

/// Judges the two guard runs: `dag` must exit 1 mentioning R2, `deny` must fail mentioning reqwest.
///
/// # Errors
///
/// Names each guard that did not fire as expected.
pub fn evaluate(dag: &Output, deny: &Output) -> anyhow::Result<()> {
    let text = |o: &Output| format!("{}\n{}", o.stdout, o.stderr);
    let mut problems = Vec::new();
    if dag.status.code != Some(1) || !text(dag).contains("R2") {
        problems.push(format!(
            "`cargo xtask dag` should exit 1 reporting R2 for zaamin-core -> reqwest, but ended with {}",
            dag.status
        ));
    }
    if deny.status.success() || !text(deny).contains("reqwest") {
        problems.push(format!(
            "`cargo deny check bans` should fail on the reqwest wrapper rule, but ended with {}",
            deny.status
        ));
    }
    if problems.is_empty() {
        output::notice(
            "planted violation: dag (R2) and cargo-deny (bans) both rejected reqwest in zaamin-core",
        );
        Ok(())
    } else {
        bail!("planted violation not caught:\n  {}", problems.join("\n  "))
    }
}

/// Adds `reqwest = { workspace = true }` to a manifest's `[dependencies]`, creating the table.
///
/// # Errors
///
/// When the manifest is not valid TOML or `dependencies` is not a table.
pub fn plant_reqwest(manifest: &str) -> anyhow::Result<String> {
    let mut doc: DocumentMut = manifest.parse().context("manifest is not valid TOML")?;
    if doc.get("dependencies").is_none() {
        doc.insert("dependencies", Item::Table(Table::new()));
    }
    let deps = doc
        .get_mut("dependencies")
        .and_then(Item::as_table_like_mut)
        .context("[dependencies] is not a table")?;
    let mut entry = InlineTable::new();
    entry.insert("workspace", Value::from(true));
    deps.insert("reqwest", Item::Value(Value::InlineTable(entry)));
    Ok(doc.to_string())
}

/// Copies the workspace tree from `root` to `dest`, skipping `target/` and `.git/` directories and
/// symbolic links. Returns the number of files copied.
///
/// # Errors
///
/// Any I/O error, naming the path.
pub fn copy_workspace(root: &Path, dest: &Path) -> anyhow::Result<usize> {
    let mut files = 0;
    let walker = walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|entry| {
            !(entry.file_type().is_dir()
                && entry.depth() > 0
                && SKIPPED_DIRS.iter().any(|d| entry.file_name() == *d))
        });
    for entry in walker {
        let entry = entry.context("walking the workspace")?;
        let relative = entry
            .path()
            .strip_prefix(root)
            .context("walked outside the workspace")?;
        let target = dest.join(relative);
        let kind = entry.file_type();
        if kind.is_dir() {
            std::fs::create_dir_all(&target)
                .with_context(|| format!("creating {}", target.display()))?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)
                .with_context(|| format!("copying {}", entry.path().display()))?;
            files += 1;
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::exec::Status;
    use crate::verify::exec::fake::FakeExec;
    use crate::verify::exec::scratch_dir;

    fn out(code: i32, text: &str) -> Output {
        Output {
            status: Status::code(code),
            stdout: text.to_owned(),
            stderr: String::new(),
        }
    }

    #[test]
    fn both_guards_must_fire() {
        let dag_ok = out(
            1,
            "DAG-R2 zaamin-core [x86_64-apple-darwin] normal: forbidden crate `reqwest`",
        );
        let deny_ok = out(
            1,
            "error[banned]: crate 'reqwest = 0.13.5' is explicitly banned",
        );
        assert!(evaluate(&dag_ok, &deny_ok).is_ok());
        let err = evaluate(&out(0, ""), &deny_ok).unwrap_err();
        assert!(err.to_string().contains("cargo xtask dag"));
        let err = evaluate(&out(1, "DAG-R1 something else"), &deny_ok).unwrap_err();
        assert!(err.to_string().contains("R2"));
        let err = evaluate(&out(2, "R2"), &deny_ok).unwrap_err();
        assert!(err.to_string().contains("exit status 2"));
        let err = evaluate(&dag_ok, &out(0, "")).unwrap_err();
        assert!(err.to_string().contains("cargo deny check bans"));
        assert!(evaluate(&dag_ok, &out(1, "unrelated failure")).is_err());
    }

    #[test]
    fn reqwest_is_planted_into_dependencies() {
        let planted = plant_reqwest("[package]\nname = \"zaamin-core\"\n").unwrap();
        let doc: toml::Table = toml::from_str(&planted).unwrap();
        assert_eq!(
            doc["dependencies"]["reqwest"]["workspace"].as_bool(),
            Some(true)
        );
        let planted = plant_reqwest("[dependencies]\nserde = { workspace = true }\n").unwrap();
        assert!(planted.contains("serde = { workspace = true }"));
        assert!(planted.contains("reqwest = { workspace = true }"));
        assert!(plant_reqwest("= =").is_err());
        assert!(plant_reqwest("dependencies = 3\n").is_err());
    }

    #[test]
    fn copy_skips_target_and_git() {
        let src = scratch_dir("planted-src");
        std::fs::create_dir_all(src.join("crates/a/src")).unwrap();
        std::fs::create_dir_all(src.join("target/debug")).unwrap();
        std::fs::create_dir_all(src.join(".git")).unwrap();
        std::fs::write(src.join("Cargo.toml"), "[workspace]\n").unwrap();
        std::fs::write(src.join("crates/a/src/lib.rs"), "").unwrap();
        std::fs::write(src.join("target/debug/big"), "x").unwrap();
        std::fs::write(src.join(".git/HEAD"), "x").unwrap();
        let dest = src.with_extension("copy");
        let _ = std::fs::remove_dir_all(&dest);
        assert_eq!(copy_workspace(&src, &dest).unwrap(), 2);
        assert!(dest.join("crates/a/src/lib.rs").is_file());
        assert!(!dest.join("target").exists());
        assert!(!dest.join(".git").exists());
        std::fs::remove_dir_all(&src).unwrap();
        std::fs::remove_dir_all(&dest).unwrap();
    }

    #[test]
    fn run_plants_refreshes_and_runs_both_guards_in_the_copy() {
        let root = scratch_dir("planted-root");
        std::fs::create_dir_all(root.join("crates/zaamin-core")).unwrap();
        std::fs::write(
            root.join(VICTIM),
            "[package]\nname = \"zaamin-core\"\n[dependencies]\n",
        )
        .unwrap();
        let mut exec = FakeExec::new();
        exec.reply(0, "{}", "")
            .reply(1, "DAG-R2 zaamin-core ... reqwest", "")
            .reply(1, "", "error[banned]: reqwest");
        let env = EnvView::isolated([("CARGO_TARGET_DIR", "/shared/target")]);
        run(&mut exec, &root, &env).unwrap();
        let lines = exec.lines();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("CARGO_TARGET_DIR=/shared/target cargo metadata"));
        assert!(lines[1].ends_with("cargo xtask dag"));
        assert!(lines[2].ends_with("cargo deny check bans"));
        let copy = exec.seen[1].cwd.clone().unwrap();
        assert!(!copy.exists(), "the copy is removed afterwards");
        // A failed lockfile refresh stops the check.
        let mut exec = FakeExec::new();
        exec.reply(101, "", "no network");
        let err = run(
            &mut exec,
            &root,
            &EnvView::isolated(Vec::<(String, String)>::new()),
        )
        .unwrap_err();
        assert!(err.to_string().contains("Cargo.lock"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
