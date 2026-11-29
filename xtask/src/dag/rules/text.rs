//! Text rules: R10 (manifests and crate roots), R11 (`deny.toml` licence exceptions), R12b (`ToolRegistry::new`
//! call sites) and R12c (`clippy.toml`), plus the `deny.toml` content check of spec 11 §3.1 Exit.

use std::collections::BTreeSet;

use super::{
    LICENCE_ALLOWLIST, LICENSE, REGISTRY_CALL_SITES, REGISTRY_DISALLOWED_PATH,
    REGISTRY_TEST_UTIL_SITES, REQUIRED_DENIES,
};
use crate::dag::model::{Member, SourceFile, Workspace};
use crate::dag::report::Violation;

/// The text searched for by R12b.
pub const REGISTRY_CALL: &str = "ToolRegistry::new";

/// Runs R10, R11, R12b and R12c.
#[must_use]
pub fn check_text(ws: &Workspace) -> Vec<Violation> {
    let mut out = Vec::new();
    for member in &ws.members {
        r10(member, &mut out);
    }
    match &ws.deny_toml {
        Some(text) => out.extend(r11(text)),
        None => out.push(Violation::error("R11", "workspace", "deny.toml is missing")),
    }
    out.extend(r12b(&ws.registry_scan));
    match &ws.clippy_toml {
        Some(text) => out.extend(r12c(text)),
        None => out.push(Violation::error(
            "R12",
            "workspace",
            "clippy.toml is missing",
        )),
    }
    out
}

/// Whether a manifest table key is inherited from the workspace (`key.workspace = true`).
fn inherited(table: Option<&toml::Table>, key: &str) -> bool {
    table
        .and_then(|t| t.get(key))
        .and_then(toml::Value::as_table)
        .and_then(|t| t.get("workspace"))
        .and_then(toml::Value::as_bool)
        == Some(true)
}

/// R10 for one member. `version` is inherited too (spec 00 §4.1: members take `version.workspace = true`), so
/// `cargo xtask set-version` stamps every member through the one workspace key; a literal member version, even
/// `0.0.0`, would keep its old value in the manifest while the stamped lockfile row moves on.
fn r10(member: &Member, out: &mut Vec<Violation>) {
    let name = member.name.as_str();
    let manifest = member.manifest_path.as_str();
    let fail = |message: String| {
        Violation::error("R10", name, message).with_path(vec![manifest.to_owned()])
    };
    if member.license.as_deref() != Some(LICENSE) {
        out.push(fail(format!(
            "license is {:?}; every member declares `{LICENSE}`",
            member.license.as_deref().unwrap_or("absent")
        )));
    }
    match toml::from_str::<toml::Table>(&member.manifest_text) {
        Err(err) => out.push(fail(format!("{manifest} does not parse: {err}"))),
        Ok(doc) => {
            let package = doc.get("package").and_then(toml::Value::as_table);
            for key in ["version", "rust-version", "edition", "license"] {
                if !inherited(package, key) {
                    out.push(fail(format!(
                        "`{key}` must come from the workspace (`{key}.workspace = true`)"
                    )));
                }
            }
            let lints = doc
                .get("lints")
                .and_then(toml::Value::as_table)
                .and_then(|t| t.get("workspace"))
                .and_then(toml::Value::as_bool);
            if lints != Some(true) {
                out.push(fail("manifest lacks `[lints] workspace = true`".to_owned()));
            }
        }
    }
    if (name.starts_with("daromadar-") || name == "xtask") && member.publishable {
        out.push(fail(format!("{name} must set `publish = false`")));
    }
    for root in &member.roots {
        if !forbids_unsafe_code(&root.text) {
            out.push(
                Violation::error(
                    "R10",
                    name,
                    format!(
                        "crate root {} lacks `#![forbid(unsafe_code)]` before any item",
                        root.path
                    ),
                )
                .with_path(vec![root.path.clone()]),
            );
        }
    }
}

/// Whether `#![forbid(unsafe_code)]` (or a `forbid` list naming `unsafe_code`) is among the inner attributes
/// at the top of a crate root, that is before any item. Comments, doc comments and other inner attributes may
/// precede it.
#[must_use]
pub fn forbids_unsafe_code(text: &str) -> bool {
    let mut rest = text.trim_start_matches('\u{feff}');
    if rest.starts_with("#!") && !rest.starts_with("#![") {
        // shebang line
        rest = rest.split_once('\n').map_or("", |(_, r)| r);
    }
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("//") {
            rest = after.split_once('\n').map_or("", |(_, r)| r);
        } else if rest.starts_with("/*") {
            match skip_block_comment(rest) {
                Some(after) => rest = after,
                None => return false,
            }
        } else if let Some(after) = rest.strip_prefix("#![") {
            let Some((body, after)) = split_attribute(after) else {
                return false;
            };
            if is_forbid_unsafe(body) {
                return true;
            }
            rest = after;
        } else {
            return false;
        }
    }
}

/// Skips one (possibly nested) block comment at the start of `text`.
fn skip_block_comment(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i + 1 < bytes.len() {
        match (bytes[i], bytes[i + 1]) {
            (b'/', b'*') => {
                depth += 1;
                i += 2;
            }
            (b'*', b'/') => {
                depth -= 1;
                i += 2;
                if depth == 0 {
                    return text.get(i..);
                }
            }
            _ => i += 1,
        }
    }
    None
}

/// Splits `body] rest` at the bracket that closes an inner attribute opened just before `text`.
fn split_attribute(text: &str) -> Option<(&str, &str)> {
    let mut depth = 1usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        if in_string {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&text[..i], &text[i + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

fn is_forbid_unsafe(body: &str) -> bool {
    let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    compact
        .strip_prefix("forbid(")
        .and_then(|r| r.strip_suffix(')'))
        .is_some_and(|list| list.split(',').any(|lint| lint == "unsafe_code"))
}

/// Whether one licence-expression token is a GPL/LGPL/AGPL, BUSL-1.1 or SSPL-1.0 identifier.
fn is_copyleft_or_source_available(token: &str) -> bool {
    let t = token.trim_end_matches('+').to_ascii_uppercase();
    ["GPL", "LGPL", "AGPL"]
        .iter()
        .any(|family| t == *family || t.starts_with(&format!("{family}-")))
        || t == "BUSL-1.1"
        || t == "SSPL-1.0"
}

fn licence_tokens(expression: &str) -> impl Iterator<Item = &str> {
    expression
        .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .filter(|t| !t.is_empty())
}

/// One `[[licenses.exceptions]]` entry.
#[derive(Debug)]
struct Exception {
    name: Option<String>,
    allow: Vec<String>,
    reason_key: bool,
}

fn exceptions(doc: &toml::Table) -> Vec<Exception> {
    doc.get("licenses")
        .and_then(toml::Value::as_table)
        .and_then(|t| t.get("exceptions"))
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(toml::Value::as_table)
                .map(|t| Exception {
                    name: t
                        .get("crate")
                        .or_else(|| t.get("name"))
                        .and_then(toml::Value::as_str)
                        .map(str::to_owned),
                    allow: t
                        .get("allow")
                        .and_then(toml::Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(toml::Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default(),
                    reason_key: t
                        .get("reason")
                        .and_then(toml::Value::as_str)
                        .is_some_and(|r| !r.trim().is_empty()),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Whether the text line just before the `index`-th exception entry is a comment containing `reason`. Table
/// form (`[[licenses.exceptions]]` headers) is located by header; the inline form by the line holding the
/// entry's crate name.
fn has_reason_comment(text: &str, index: usize, name: Option<&str>) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    let headers: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.trim() == "[[licenses.exceptions]]")
        .map(|(i, _)| i)
        .collect();
    let entry_line = headers.get(index).copied().or_else(|| {
        let quoted = format!("\"{}\"", name?);
        lines
            .iter()
            .position(|l| !l.trim_start().starts_with('#') && l.contains(&quoted))
    });
    entry_line
        .and_then(|i| i.checked_sub(1))
        .and_then(|i| lines.get(i))
        .is_some_and(|l| {
            let l = l.trim_start();
            l.starts_with('#') && l.to_ascii_lowercase().contains("reason")
        })
}

/// Whether one licence-expression token is `0BSD` (any case).
fn is_0bsd(token: &str) -> bool {
    token.trim_end_matches('+').eq_ignore_ascii_case("0BSD")
}

/// R11: no `[[licenses.exceptions]]` entry allows a GPL/LGPL/AGPL, BUSL-1.1, SSPL-1.0 or `0BSD` identifier,
/// and an `MPL-2.0` exception names one crate and has a `reason` comment on the preceding line.
///
/// `0BSD` is refused because owner decision D9 accepts it only for vendored front-end assets, which
/// `cargo xtask asset-licences` checks; a Rust crate under 0BSD stays denied. Other identifiers outside the
/// allowlist (for example `CDLA-Permissive-2.0`) may get a reasoned exception (spec 00 §6).
#[must_use]
pub fn r11(text: &str) -> Vec<Violation> {
    let fail = |message: String| {
        Violation::error("R11", "workspace", message).with_path(vec!["deny.toml".to_owned()])
    };
    let doc = match toml::from_str::<toml::Table>(text) {
        Ok(doc) => doc,
        Err(err) => return vec![fail(format!("deny.toml does not parse: {err}"))],
    };
    let mut out = Vec::new();
    for (index, exception) in exceptions(&doc).iter().enumerate() {
        let label = exception.name.as_deref().unwrap_or("<unnamed>");
        for id in &exception.allow {
            if licence_tokens(id).any(is_copyleft_or_source_available) {
                out.push(fail(format!(
                    "licence exception for `{label}` allows `{id}`; GPL/LGPL/AGPL, BUSL-1.1 and SSPL-1.0 never get one"
                )));
            }
            if licence_tokens(id).any(is_0bsd) {
                out.push(fail(format!(
                    "licence exception for `{label}` allows `0BSD`; D9 accepts 0BSD only for vendored front-end \
                     assets (asset-licences), never a Rust crate"
                )));
            }
            if licence_tokens(id).any(|t| t.trim_end_matches('+') == "MPL-2.0") {
                let named = exception
                    .name
                    .as_deref()
                    .is_some_and(|n| !n.trim().is_empty() && !n.contains(['*', ' ', ',']));
                if !named {
                    out.push(fail(format!(
                        "MPL-2.0 licence exception `{label}` must name exactly one crate"
                    )));
                }
                if !exception.reason_key
                    && !has_reason_comment(text, index, exception.name.as_deref())
                {
                    out.push(fail(format!(
                        "MPL-2.0 licence exception `{label}` needs a `# reason: …` comment on the preceding line"
                    )));
                }
            }
        }
    }
    out
}

/// The `deny.toml` content check of spec 11 §3.1 Exit and §Tests: every required `[bans] deny` entry is
/// present, the licence allowlist equals brief §11's list exactly, no denied licence family is allowed
/// globally, every licence exception has a reason, and R11 holds (so no exception allows a denied family or
/// `0BSD`). Returns one message per problem.
#[must_use]
pub fn deny_content_problems(text: &str) -> Vec<String> {
    let doc = match toml::from_str::<toml::Table>(text) {
        Ok(doc) => doc,
        Err(err) => return vec![format!("deny.toml does not parse: {err}")],
    };
    let mut problems = Vec::new();
    let denied: BTreeSet<String> = doc
        .get("bans")
        .and_then(toml::Value::as_table)
        .and_then(|t| t.get("deny"))
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|e| match e {
                    toml::Value::String(s) => Some(s.clone()),
                    toml::Value::Table(t) => t
                        .get("crate")
                        .or_else(|| t.get("name"))
                        .and_then(toml::Value::as_str)
                        .map(str::to_owned),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    for required in REQUIRED_DENIES {
        if !denied.contains(*required) {
            problems.push(format!("[bans] deny lacks `{required}`"));
        }
    }
    let allow: Vec<String> = doc
        .get("licenses")
        .and_then(toml::Value::as_table)
        .and_then(|t| t.get("allow"))
        .and_then(toml::Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(toml::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let allow_set: BTreeSet<&str> = allow.iter().map(String::as_str).collect();
    let expected: BTreeSet<&str> = LICENCE_ALLOWLIST.iter().copied().collect();
    if allow_set != expected || allow.len() != LICENCE_ALLOWLIST.len() {
        problems.push(format!(
            "[licenses] allow is {allow:?}; it must equal exactly {LICENCE_ALLOWLIST:?} (brief §11)"
        ));
    }
    for id in &allow {
        if licence_tokens(id)
            .any(|t| is_copyleft_or_source_available(t) || t.trim_end_matches('+') == "MPL-2.0")
        {
            problems.push(format!("[licenses] allow lists the denied licence `{id}`"));
        }
    }
    for (index, exception) in exceptions(&doc).iter().enumerate() {
        if !exception.reason_key && !has_reason_comment(text, index, exception.name.as_deref()) {
            problems.push(format!(
                "licence exception `{}` has no reason",
                exception.name.as_deref().unwrap_or("<unnamed>")
            ));
        }
    }
    problems.extend(r11(text).into_iter().map(|v| v.message));
    problems
}

/// The crate directory name of a path `crates/<name>/…`, or `workspace`.
fn crate_of(path: &str) -> &str {
    path.strip_prefix("crates/")
        .and_then(|p| p.split('/').next())
        .unwrap_or("workspace")
}

fn under(path: &str, sites: &[&str]) -> bool {
    sites.iter().any(|site| {
        if site.ends_with('/') {
            path.starts_with(site)
        } else {
            path == *site
        }
    })
}

/// R12b: `ToolRegistry::new` occurs outside `crates/daromadar-tools/src/` only in the daemon's `wiring`
/// module, and inside `daromadar-tools` only in the file that defines `ToolRegistry` and in its `test_util`
/// module. Occurrences inside `//` comments (including doc comments) do not count.
#[must_use]
pub fn r12b(files: &[SourceFile]) -> Vec<Violation> {
    let mut out = Vec::new();
    for file in files {
        let path = file.path.as_str();
        let in_tools = path.starts_with("crates/daromadar-tools/src/");
        let allowed = if in_tools {
            under(path, REGISTRY_TEST_UTIL_SITES) || file.text.contains("struct ToolRegistry")
        } else {
            under(path, REGISTRY_CALL_SITES)
        };
        if allowed {
            continue;
        }
        for (number, line) in file.text.lines().enumerate() {
            let code = line.split_once("//").map_or(line, |(code, _)| code);
            if code.contains(REGISTRY_CALL) {
                out.push(
                    Violation::error(
                        "R12",
                        crate_of(path),
                        format!(
                            "`{REGISTRY_CALL}` at {path}:{}; only crates/daromadar-daemon/src/wiring.rs (or src/wiring/) \
                             and daromadar-tools' own definition and test_util module may name it",
                            number + 1
                        ),
                    )
                    .with_path(vec![format!("{path}:{}", number + 1)]),
                );
            }
        }
    }
    out
}

/// R12c: `clippy.toml` lists `daromadar_tools::ToolRegistry::new` in `disallowed-methods`, without
/// `allow-invalid = true`. That option makes clippy accept a path it cannot resolve without a word, so a
/// renamed or moved constructor would silently leave the guard checking nothing.
#[must_use]
pub fn r12c(text: &str) -> Vec<Violation> {
    let fail = |message: String| {
        Violation::error("R12", "workspace", message).with_path(vec!["clippy.toml".to_owned()])
    };
    let doc = match toml::from_str::<toml::Table>(text) {
        Ok(doc) => doc,
        Err(err) => return vec![fail(format!("clippy.toml does not parse: {err}"))],
    };
    let entries: Vec<&toml::Value> = doc
        .get("disallowed-methods")
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter(|e| match e {
                    toml::Value::String(s) => s == REGISTRY_DISALLOWED_PATH,
                    toml::Value::Table(t) => {
                        t.get("path").and_then(toml::Value::as_str)
                            == Some(REGISTRY_DISALLOWED_PATH)
                    }
                    _ => false,
                })
                .collect()
        })
        .unwrap_or_default();
    let mut out = Vec::new();
    if entries.is_empty() {
        out.push(fail(format!(
            "clippy.toml `disallowed-methods` lacks `{REGISTRY_DISALLOWED_PATH}`"
        )));
    }
    let silenced = entries.iter().any(|e| {
        e.as_table()
            .and_then(|t| t.get("allow-invalid"))
            .and_then(toml::Value::as_bool)
            == Some(true)
    });
    if silenced {
        out.push(fail(format!(
            "clippy.toml `disallowed-methods` entry `{REGISTRY_DISALLOWED_PATH}` sets `allow-invalid = true`; \
             `allow-invalid` would hide a broken R12 guard"
        )));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forbid_scanner_accepts_the_skeleton_layout() {
        assert!(forbids_unsafe_code(
            "//! Crate docs.\n#![forbid(unsafe_code)]\n"
        ));
        assert!(forbids_unsafe_code(
            "//! docs\n//! more\n#![allow(clippy::x)]\n/* note */\n#![forbid(\n    unsafe_code,\n)]\nfn main() {}"
        ));
        assert!(forbids_unsafe_code(
            "#![doc = \"a ] b\"]\n#![forbid(missing_docs, unsafe_code)]\n"
        ));
        assert!(forbids_unsafe_code(
            "/* a /* nested */ c */\n#![forbid(unsafe_code)]"
        ));
    }

    #[test]
    fn forbid_scanner_rejects_missing_late_or_wrong_attributes() {
        assert!(!forbids_unsafe_code("//! docs\n"));
        assert!(!forbids_unsafe_code(
            "//! docs\nuse std::fmt;\n#![forbid(unsafe_code)]\n"
        ));
        assert!(!forbids_unsafe_code("#![deny(unsafe_code)]\n"));
        assert!(!forbids_unsafe_code("#![forbid(unsafe_op_in_unsafe_fn)]\n"));
        assert!(!forbids_unsafe_code("// #![forbid(unsafe_code)]\n"));
        assert!(!forbids_unsafe_code("/* unterminated"));
        assert!(!forbids_unsafe_code("#![forbid(unsafe_code"));
    }

    #[test]
    fn licence_family_detection() {
        for id in [
            "GPL-3.0",
            "GPL-2.0-only",
            "LGPL-2.1-or-later",
            "AGPL-3.0",
            "GPL-2.0+",
            "BUSL-1.1",
            "SSPL-1.0",
            "gpl-3.0",
        ] {
            assert!(is_copyleft_or_source_available(id), "{id}");
        }
        for id in [
            "MIT",
            "MPL-2.0",
            "Apache-2.0",
            "GPLv",
            "CDLA-Permissive-2.0",
        ] {
            assert!(!is_copyleft_or_source_available(id), "{id}");
        }
    }

    #[test]
    fn r11_mpl_exception_needs_one_crate_and_a_reason() {
        let ok = "[licenses]\nallow = [\"MIT\"]\n# reason: CA data\n[[licenses.exceptions]]\ncrate = \"webpki-roots\"\nallow = [\"MPL-2.0\"]\n";
        assert!(r11(ok).is_empty());
        let no_reason =
            "[[licenses.exceptions]]\ncrate = \"webpki-roots\"\nallow = [\"MPL-2.0\"]\n";
        assert_eq!(r11(no_reason).len(), 1);
        let inline = "[licenses]\nexceptions = [\n  # reason: data\n  { crate = \"a\", allow = [\"MPL-2.0\"] },\n]\n";
        assert!(r11(inline).is_empty());
        let unnamed = "# reason: x\n[[licenses.exceptions]]\nallow = [\"MPL-2.0\"]\n";
        assert_eq!(r11(unnamed).len(), 1);
        let key_reason =
            "[[licenses.exceptions]]\ncrate = \"a\"\nreason = \"data\"\nallow = [\"MPL-2.0\"]\n";
        assert!(r11(key_reason).is_empty());
        assert_eq!(r11("not = [toml").len(), 1);
    }

    #[test]
    fn r12c_accepts_string_and_table_entries() {
        assert!(r12c("disallowed-methods = [\"daromadar_tools::ToolRegistry::new\"]").is_empty());
        assert!(r12c("disallowed-methods = [{ path = \"daromadar_tools::ToolRegistry::new\", reason = \"r\" }]").is_empty());
        assert_eq!(r12c("disallowed-methods = []").len(), 1);
        assert_eq!(r12c("= nope").len(), 1);
    }

    #[test]
    fn r12c_rejects_allow_invalid_on_the_registry_entry() {
        let silenced = r12c(
            "disallowed-methods = [{ path = \"daromadar_tools::ToolRegistry::new\", reason = \"x\", allow-invalid = true }]",
        );
        assert_eq!(silenced.len(), 1);
        assert_eq!(silenced[0].rule, "R12");
        assert!(
            silenced[0].message.contains("allow-invalid"),
            "{}",
            silenced[0].message
        );
        assert!(
            r12c("disallowed-methods = [{ path = \"daromadar_tools::ToolRegistry::new\", reason = \"x\" }]")
                .is_empty()
        );
        assert!(
            r12c("disallowed-methods = [{ path = \"daromadar_tools::ToolRegistry::new\", reason = \"x\", allow-invalid = false }]")
                .is_empty()
        );
        // `allow-invalid` on another entry is that entry's business.
        assert!(
            r12c("disallowed-methods = [\"daromadar_tools::ToolRegistry::new\", { path = \"rand::rng\", allow-invalid = true }]")
                .is_empty()
        );
    }

    #[test]
    fn r11_rejects_0bsd_exception() {
        assert_eq!(
            r11("# reason: x\n[[licenses.exceptions]]\ncrate = \"a\"\nallow = [\"0BSD\"]\n").len(),
            1
        );
        let inline = "[licenses]\nexceptions = [\n  # reason: x\n  { crate = \"a\", allow = [\"0BSD\"] },\n]\n";
        assert_eq!(r11(inline).len(), 1);
        for expression in ["MIT AND 0BSD", "(MIT AND 0bsd)"] {
            let text = format!(
                "# reason: x\n[[licenses.exceptions]]\ncrate = \"a\"\nallow = [\"{expression}\"]\n"
            );
            assert_eq!(r11(&text).len(), 1, "{expression}");
        }
        assert!(
            r11("# reason: x\n[[licenses.exceptions]]\ncrate = \"a\"\nallow = [\"CDLA-Permissive-2.0\"]\n")
                .is_empty()
        );
    }

    #[test]
    fn r12b_ignores_comments_and_allowed_files() {
        let file = |path: &str, text: &str| SourceFile {
            path: path.to_owned(),
            text: text.to_owned(),
        };
        let files = vec![
            file(
                "crates/daromadar-mcp/src/lib.rs",
                "/// never calls `ToolRegistry::new`\nfn f() {}\n",
            ),
            file(
                "crates/daromadar-daemon/src/wiring/tools.rs",
                "let r = ToolRegistry::new(a);\n",
            ),
            file(
                "crates/daromadar-tools/src/registry.rs",
                "pub struct ToolRegistry;\nToolRegistry::new()\n",
            ),
            file(
                "crates/daromadar-tools/src/test_util.rs",
                "ToolRegistry::new()\n",
            ),
        ];
        assert!(r12b(&files).is_empty());
        let bad = vec![
            file(
                "crates/daromadar-tools/src/handlers.rs",
                "x\nlet r = ToolRegistry::new(a);\n",
            ),
            file(
                "crates/daromadar-daemon/src/wiring_extra.rs",
                "ToolRegistry::new()\n",
            ),
        ];
        let found = r12b(&bad);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].path, ["crates/daromadar-tools/src/handlers.rs:2"]);
        assert_eq!(found[0].krate, "daromadar-tools");
    }
}
