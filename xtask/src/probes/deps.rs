//! Spec 00 §12 against the manifests: run by `cargo xtask probes list --check`.
//!
//! Spec 00 §12 ("Verified dependency lines") is the list of external crates the workspace may use;
//! a row whose "line to use" is still `**Probe**` has not been confirmed (version line, licence,
//! features) and must not be used yet. The check fails when
//!
//! 1. a root `[workspace.dependencies]` entry that is not an internal path crate has no §12 row;
//! 2. a workspace member depends (normal, dev, build or target-specific) on a crate whose §12 row
//!    still says `**Probe**` in the "line to use" column;
//! 3. a root `[workspace.dependencies]` entry names a crate of §12's "Not used" paragraph.
//!
//! The §12 crate column may name several crates in one cell (`serde / serde_json`, `sha1, base64,
//! hyper-util, http, tempfile`) and add a parenthetical (`subtle (direct: daromadar-mcp, spec 16)`);
//! both are understood.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context as _, bail};

/// The spec file that holds §12, relative to the workspace root.
pub const SPEC_00: &str = "specs/00-WORKSPACE-AND-CRATE-DAG.md";

/// What §12 says about the external crates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DependencyTable {
    /// Every crate named in a row, with `true` when its "line to use" is still `**Probe**`.
    pub rows: BTreeMap<String, bool>,
    /// The crates of the "Not used" paragraph.
    pub not_used: BTreeSet<String>,
}

/// Removes every `( … )` and `[ … ]` group (nesting allowed) from `text`.
fn strip_parentheticals(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0_usize;
    for c in text.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// The crate names of one item of the "Not used" list: `` `a` `` or `` `a`/`b` `` and nothing else
/// (an item such as `` `sqlx` macros `` names a feature, not a crate).
fn not_used_names(item: &str) -> Vec<String> {
    let item = item.trim().trim_end_matches('.').trim();
    let item = item.strip_prefix("and ").unwrap_or(item).trim();
    let names: Vec<&str> = item.split('/').map(str::trim).collect();
    let all_backticked = names.iter().all(|n| {
        n.len() > 2
            && n.starts_with('`')
            && n.ends_with('`')
            && n[1..n.len() - 1]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    });
    if all_backticked {
        names
            .iter()
            .map(|n| n.trim_matches('`').to_owned())
            .collect()
    } else {
        Vec::new()
    }
}

/// The crate names of one crate-column cell.
fn cell_names(cell: &str) -> Vec<String> {
    strip_parentheticals(cell)
        .split(['/', ','])
        .map(|name| name.trim().trim_matches('`').trim())
        .filter(|name| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
        .map(str::to_owned)
        .collect()
}

/// Parses spec 00 §12 out of the whole spec text.
///
/// # Errors
///
/// When the section or its table is missing.
pub fn parse_table(spec: &str) -> anyhow::Result<DependencyTable> {
    let start = spec
        .find("## 12. ")
        .context("spec 00 has no `## 12.` section")?;
    let section = &spec[start..];
    let section = section[3..]
        .find("\n## ")
        .map_or(section, |end| &section[..end + 3]);
    let mut table = DependencyTable::default();
    for line in section.lines() {
        let Some(row) = line.strip_prefix('|') else {
            continue;
        };
        let cells: Vec<&str> = row.split('|').map(str::trim).collect();
        let (Some(names), Some(version_line)) = (cells.first(), cells.get(1)) else {
            continue;
        };
        if *names == "crate" || names.starts_with("---") {
            continue;
        }
        let probe = version_line.starts_with("**Probe**");
        for name in cell_names(names) {
            table.rows.insert(name, probe);
        }
    }
    if table.rows.is_empty() {
        bail!("spec 00 §12 has no dependency table");
    }
    const NOT_USED: &str = "Not used, with reason:";
    if let Some(at) = section.find(NOT_USED) {
        let paragraph = section[at + NOT_USED.len()..]
            .split("\n\n")
            .next()
            .unwrap_or("")
            .replace('\n', " ");
        let paragraph = strip_parentheticals(&paragraph);
        let items = paragraph
            .split([',', ';'])
            .flat_map(|part| part.split(" and "));
        table.not_used.extend(items.flat_map(not_used_names));
    }
    Ok(table)
}

/// The external `[workspace.dependencies]` keys of a root manifest (entries with a `path` are
/// internal and skipped; a `package = "…"` rename is checked under the real crate name).
///
/// # Errors
///
/// When the manifest is not valid TOML.
pub fn workspace_dependencies(manifest: &str) -> anyhow::Result<BTreeSet<String>> {
    let doc: toml::Table = toml::from_str(manifest).context("root Cargo.toml is not valid TOML")?;
    let deps = doc
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table);
    Ok(deps
        .into_iter()
        .flatten()
        .filter(|(_, spec)| spec.get("path").is_none())
        .map(|(key, spec)| {
            spec.get("package")
                .and_then(toml::Value::as_str)
                .unwrap_or(key)
                .to_owned()
        })
        .collect())
}

/// Every dependency name of one member manifest: `[dependencies]`, `[dev-dependencies]`,
/// `[build-dependencies]` and their `[target.<cfg>.*]` forms, under the real crate name.
///
/// # Errors
///
/// When the manifest is not valid TOML.
pub fn member_dependencies(manifest: &str) -> anyhow::Result<BTreeSet<String>> {
    let doc: toml::Table =
        toml::from_str(manifest).context("member Cargo.toml is not valid TOML")?;
    let mut tables: Vec<&toml::Table> = Vec::new();
    let kinds = ["dependencies", "dev-dependencies", "build-dependencies"];
    for kind in kinds {
        tables.extend(doc.get(kind).and_then(toml::Value::as_table));
    }
    if let Some(targets) = doc.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() {
            for kind in kinds {
                tables.extend(target.get(kind).and_then(toml::Value::as_table));
            }
        }
    }
    Ok(tables
        .into_iter()
        .flatten()
        .map(|(key, spec)| {
            spec.get("package")
                .and_then(toml::Value::as_str)
                .unwrap_or(key)
                .to_owned()
        })
        .collect())
}

/// The problems of rules 1–3 (see the module documentation), sorted.
pub fn problems(
    table: &DependencyTable,
    workspace_deps: &BTreeSet<String>,
    members: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<String> {
    let mut out = Vec::new();
    for name in workspace_deps {
        if !table.rows.contains_key(name) {
            out.push(format!(
                "Cargo.toml [workspace.dependencies] `{name}` has no spec 00 §12 row (a dependency \
                 not in that table needs a spec 00 change first)"
            ));
        }
        if table.not_used.contains(name) {
            out.push(format!(
                "Cargo.toml [workspace.dependencies] `{name}` is listed as not used in spec 00 §12"
            ));
        }
    }
    for (member, deps) in members {
        for dep in deps {
            if table.rows.get(dep) == Some(&true) {
                out.push(format!(
                    "{member} depends on `{dep}`, whose spec 00 §12 line is still **Probe**: \
                     settle the probe (line, licence, features) before using it"
                ));
            }
        }
    }
    out.sort();
    out
}

/// Runs the check on the workspace at `root`: its spec 00, root manifest and every member manifest.
///
/// # Errors
///
/// When a file cannot be read or parsed; rule violations are returned as problems.
pub fn check(root: &Path) -> anyhow::Result<Vec<String>> {
    let read = |rel: &str| {
        let path = root.join(rel);
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))
    };
    let table = parse_table(&read(SPEC_00)?)?;
    let manifest = read("Cargo.toml")?;
    let workspace_deps = workspace_dependencies(&manifest)?;
    let doc: toml::Table =
        toml::from_str(&manifest).context("root Cargo.toml is not valid TOML")?;
    let member_paths: Vec<&str> = doc
        .get("workspace")
        .and_then(|w| w.get("members"))
        .and_then(toml::Value::as_array)
        .context("root Cargo.toml has no [workspace] members")?
        .iter()
        .filter_map(toml::Value::as_str)
        .collect();
    let mut members = BTreeMap::new();
    for path in member_paths {
        let text = read(&format!("{path}/Cargo.toml"))?;
        let deps = member_dependencies(&text).with_context(|| format!("in {path}/Cargo.toml"))?;
        members.insert(path.to_owned(), deps);
    }
    Ok(problems(&table, &workspace_deps, &members))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = "\
# spec\n\n## 12. Verified dependency lines\n\n\
| crate | line to use | licence | MSRV | note |\n\
|---|---|---|---|---|\n\
| serde / serde_json | 1.0 / 1.0 | MIT | — | x |\n\
| subtle (direct: daromadar-mcp, spec 16) | **Probe** | BSD-3-Clause | — | x |\n\
| sha1, base64, hyper-util | **Probe** | **Probe** | — | x |\n\
| cargo-deny (tool) | 0.22 | MIT | 1.95 | x |\n\
| tokio | 1 (≥ 1.54.1) | MIT | 1.85 | x |\n\n\
Not used, with reason: `chrono`, `dirs`/`directories`, `tokio-test` (tokio `test-util` covers it),\n\
`sqlx` macros [research: x]; `bitflags` (`TaintSet`, §15.1) and `globset` (spec 06).\n\n\
## 13. Next\n\n| notacrate | 1 | | | |\n";

    #[test]
    fn the_table_and_the_not_used_paragraph_are_parsed() {
        let table = parse_table(SPEC).unwrap();
        let names: Vec<&str> = table.rows.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "base64",
                "cargo-deny",
                "hyper-util",
                "serde",
                "serde_json",
                "sha1",
                "subtle",
                "tokio"
            ]
        );
        assert!(table.rows["subtle"]);
        assert!(!table.rows["serde"]);
        assert!(table.not_used.contains("dirs") && table.not_used.contains("directories"));
        assert!(table.not_used.contains("chrono") && table.not_used.contains("tokio-test"));
        assert!(
            !table.not_used.contains("test-util"),
            "{:?}",
            table.not_used
        );
        assert!(
            !table.not_used.contains("sqlx"),
            "`sqlx` macros is a feature"
        );
        assert!(table.not_used.contains("globset") && table.not_used.contains("bitflags"));
        assert!(parse_table("no section").is_err());
    }

    #[test]
    fn an_unlisted_workspace_dependency_fails() {
        let table = parse_table(SPEC).unwrap();
        let manifest = "[workspace]\nmembers = []\n[workspace.dependencies]\n\
            serde = \"1\"\nwalkdir = \"2\"\nzaamin-core = { path = \"crates/zaamin-core\" }\n";
        let deps = workspace_dependencies(manifest).unwrap();
        let found = problems(&table, &deps, &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("`walkdir` has no spec 00 §12 row"));
    }

    #[test]
    fn a_member_using_a_probe_row_fails_until_it_is_settled() {
        let member = "[package]\nname = \"m\"\n[dependencies]\nserde = { workspace = true }\n\
            [target.'cfg(unix)'.dev-dependencies]\nhash = { package = \"sha1\", version = \"0.11\" }\n";
        let members: BTreeMap<String, BTreeSet<String>> =
            [("crates/m".to_owned(), member_dependencies(member).unwrap())].into();
        let table = parse_table(SPEC).unwrap();
        let found = problems(&table, &BTreeSet::new(), &members);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("crates/m depends on `sha1`"), "{found:?}");
        let settled = parse_table(&SPEC.replace(
            "| sha1, base64, hyper-util | **Probe** |",
            "| sha1, base64, hyper-util | 0.11 |",
        ))
        .unwrap();
        assert!(problems(&settled, &BTreeSet::new(), &members).is_empty());
    }

    #[test]
    fn a_not_used_crate_in_the_workspace_fails() {
        let table = parse_table(SPEC).unwrap();
        let deps: BTreeSet<String> = ["chrono".to_owned()].into();
        let found = problems(&table, &deps, &BTreeMap::new());
        assert!(
            found.iter().any(|p| p.contains("listed as not used")),
            "{found:?}"
        );
    }

    #[test]
    fn the_repository_follows_spec_00_section_12() {
        let found = check(&crate::verify::exec::workspace_root()).unwrap();
        assert!(found.is_empty(), "{}", found.join("\n"));
    }
}
