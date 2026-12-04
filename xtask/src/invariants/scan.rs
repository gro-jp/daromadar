//! Finds the red-team tests in the tree by reading source text (spec 11 §10.3 checks 3 and 4; no build).
//!
//! Only files with a `redteam` path component (a directory `redteam/` or a file `redteam.rs`) under
//! `crates/*/src/`, `crates/*/tests/` or `xtask/src/` are read. A small lexer skips comments, strings and
//! character literals, so a `fn sec_…` inside a string or a comment is never taken for a test. In each
//! file it reports every item named `sec_*`: a function carrying `#[test]` or `#[tokio::test]` (any
//! attribute whose path ends in `test`), an item whose doc comment holds a ```` ```compile_fail ````
//! block, and any other function (so that check 4 finds orphans). It tracks inline `mod <name> { … }`
//! blocks to know whether an item sits inside a `live` module.

use std::path::{Component, Path, PathBuf};

use anyhow::Context as _;
use walkdir::WalkDir;

/// Where a found item lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Location {
    /// Under `crates/*/src/` or `xtask/src/` (tiers F and S).
    Src,
    /// Under `crates/*/tests/` (tiers I and L).
    Tests,
}

/// What a found item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A function with a test attribute.
    Test,
    /// An item with a `compile_fail` doctest.
    CompileFail,
    /// Any other function.
    Function,
}

/// One item named `sec_*` in a red-team file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The package: the `crates/<name>` directory name, or `xtask`.
    pub package: String,
    /// The file, relative to the workspace root.
    pub file: PathBuf,
    /// 1-based line of the item's name.
    pub line: usize,
    /// The item name.
    pub name: String,
    /// What it is.
    pub kind: Kind,
    /// Where it is.
    pub location: Location,
    /// Inside a module named `live` (an inline `mod live`, or a `live/` or `live.rs` path component).
    pub in_live: bool,
}

/// Whether `path` has a `redteam` component (`redteam/` or `redteam.rs`).
pub fn is_redteam_path(path: &Path) -> bool {
    has_component(path, "redteam")
}

fn has_component(path: &Path, name: &str) -> bool {
    path.components().any(|c| match c {
        Component::Normal(part) => {
            let part = part.to_string_lossy();
            part == name || part.strip_suffix(".rs") == Some(name)
        }
        _ => false,
    })
}

/// Reads every red-team file of the tree at `root` and returns its `sec_*` items, sorted by file and line.
///
/// # Errors
///
/// When a directory or a red-team file cannot be read.
pub fn scan_tree(root: &Path) -> anyhow::Result<Vec<Found>> {
    let mut dirs: Vec<(String, PathBuf, Location)> =
        vec![("xtask".to_owned(), root.join("xtask/src"), Location::Src)];
    let crates = root.join("crates");
    if crates.is_dir() {
        let mut names: Vec<String> = std::fs::read_dir(&crates)
            .with_context(|| format!("reading {}", crates.display()))?
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names {
            dirs.push((name.clone(), crates.join(&name).join("src"), Location::Src));
            dirs.push((
                name.clone(),
                crates.join(&name).join("tests"),
                Location::Tests,
            ));
        }
    }
    let mut found = Vec::new();
    for (package, dir, location) in dirs {
        if !dir.is_dir() {
            continue;
        }
        for entry in WalkDir::new(&dir).sort_by_file_name() {
            let entry = entry.with_context(|| format!("walking {}", dir.display()))?;
            let path = entry.path();
            if !entry.file_type().is_file() || path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(path).to_path_buf();
            if !is_redteam_path(&rel) {
                continue;
            }
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            found.extend(scan_source(&package, &rel, location, &text));
        }
    }
    Ok(found)
}

/// The `sec_*` items of one red-team file.
pub fn scan_source(package: &str, file: &Path, location: Location, text: &str) -> Vec<Found> {
    let live_path = has_component(file, "live");
    items(&lex(text))
        .into_iter()
        .filter(|item| item.name.starts_with("sec_"))
        .map(|item| Found {
            package: package.to_owned(),
            file: file.to_path_buf(),
            line: item.line,
            name: item.name,
            kind: item.kind,
            location,
            in_live: live_path || item.in_live,
        })
        .collect()
}

/// A token of the lexer: what the item finder needs, nothing more.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Punct(char),
    /// An outer doc comment line (`///` or `/** */`), without its marker.
    Doc(String),
    /// A string, character or number literal (contents dropped).
    Lit,
}

/// Splits Rust source into tokens with their line numbers.
fn lex(src: &str) -> Vec<(Tok, usize)> {
    let c: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1;
    let at = |i: usize| c.get(i).copied().unwrap_or('\0');
    while i < c.len() {
        let ch = c[i];
        if ch == '\n' {
            line += 1;
            i += 1;
        } else if ch.is_whitespace() {
            i += 1;
        } else if ch == '/' && at(i + 1) == '/' {
            let start = i;
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            let text: String = c[start..i].iter().collect();
            if text.starts_with("///") && !text.starts_with("////") {
                out.push((Tok::Doc(text[3..].to_owned()), line));
            }
        } else if ch == '/' && at(i + 1) == '*' {
            let outer_doc = at(i + 2) == '*' && at(i + 3) != '*' && at(i + 3) != '/';
            let start_line = line;
            let start = i + 3;
            let mut depth = 0usize;
            let mut end = c.len();
            while i < c.len() {
                if c[i] == '/' && at(i + 1) == '*' {
                    depth += 1;
                    i += 2;
                } else if c[i] == '*' && at(i + 1) == '/' {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        end = i - 2;
                        break;
                    }
                } else {
                    if c[i] == '\n' {
                        line += 1;
                    }
                    i += 1;
                }
            }
            if outer_doc && start <= end {
                let text: String = c[start..end].iter().collect();
                for (k, l) in text.lines().enumerate() {
                    let l = l.trim_start().trim_start_matches('*');
                    out.push((Tok::Doc(l.to_owned()), start_line + k));
                }
            }
        } else if let Some(len) = raw_string_prefix(&c, i) {
            // r"…", r#"…"#, br"…", cr#"…"#: no escapes; ends at `"` plus the same number of `#`.
            let hashes = len - 2 - usize::from(ch != 'r');
            i += len;
            while i < c.len() {
                if c[i] == '"' && (1..=hashes).all(|k| at(i + k) == '#') {
                    i += 1 + hashes;
                    break;
                }
                if c[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            out.push((Tok::Lit, line));
        } else if ch == '"' || ((ch == 'b' || ch == 'c') && at(i + 1) == '"') {
            i += if ch == '"' { 1 } else { 2 };
            while i < c.len() && c[i] != '"' {
                if c[i] == '\\' {
                    i += 1;
                }
                if at(i) == '\n' {
                    line += 1;
                }
                i += 1;
            }
            i += 1;
            out.push((Tok::Lit, line));
        } else if ch == '\'' || (ch == 'b' && at(i + 1) == '\'') {
            let q = if ch == '\'' { i } else { i + 1 };
            if at(q + 1) == '\\' {
                // an escaped character literal: past the escaped character, up to the closing quote
                i = q + 3;
                while i < c.len() && c[i] != '\'' {
                    i += 1;
                }
                i += 1;
                out.push((Tok::Lit, line));
            } else if at(q + 2) == '\'' {
                i = q + 3;
                out.push((Tok::Lit, line));
            } else if ch == 'b' {
                // `b` followed by a lifetime cannot happen; treat `b` as an identifier
                out.push((Tok::Ident("b".to_owned()), line));
                i += 1;
            } else {
                // a lifetime or label: skip the quote and its name
                i += 1;
                while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                    i += 1;
                }
            }
        } else if ch.is_ascii_digit() {
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_' || c[i] == '.') {
                if c[i] == '.' && !at(i + 1).is_ascii_digit() {
                    break;
                }
                i += 1;
            }
            out.push((Tok::Lit, line));
        } else if ch.is_alphabetic() || ch == '_' {
            let start = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            out.push((Tok::Ident(c[start..i].iter().collect()), line));
        } else {
            out.push((Tok::Punct(ch), line));
            i += 1;
        }
    }
    out
}

/// The length of a raw-string opener at `i` (`r"`, `r#"`, `br"`, `cr##"` …), if there is one.
fn raw_string_prefix(c: &[char], i: usize) -> Option<usize> {
    let mut j = i;
    if matches!(c.get(j), Some('b' | 'c')) {
        j += 1;
    }
    if c.get(j) != Some(&'r') {
        return None;
    }
    // the character before must not continue an identifier (`for"` is no raw string)
    if i > 0
        && c.get(i - 1)
            .is_some_and(|p| p.is_alphanumeric() || *p == '_')
    {
        return None;
    }
    j += 1;
    while c.get(j) == Some(&'#') {
        j += 1;
    }
    (c.get(j) == Some(&'"')).then_some(j + 1 - i)
}

/// An item the finder saw.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    name: String,
    line: usize,
    kind: Kind,
    in_live: bool,
}

const ITEM_KEYWORDS: [&str; 8] = [
    "fn", "struct", "enum", "const", "static", "type", "trait", "union",
];

/// Walks the tokens: collects pending attributes and doc comments, opens and closes modules, and
/// records every named item.
fn items(toks: &[(Tok, usize)]) -> Vec<Item> {
    let mut out = Vec::new();
    // one entry per open `{`: the module name when the brace opened an inline module
    let mut stack: Vec<Option<String>> = Vec::new();
    let mut test_attr = false;
    let mut compile_fail = false;
    let mut i = 0;
    let ident = |k: usize| match toks.get(k) {
        Some((Tok::Ident(s), _)) => Some(s.as_str()),
        _ => None,
    };
    let punct = |k: usize| match toks.get(k) {
        Some((Tok::Punct(p), _)) => Some(*p),
        _ => None,
    };
    while i < toks.len() {
        match &toks[i].0 {
            Tok::Doc(text) => {
                if text.trim_start().starts_with("```compile_fail") {
                    compile_fail = true;
                }
                i += 1;
            }
            Tok::Punct('#') => {
                let inner = punct(i + 1) == Some('!');
                let open = if inner { i + 2 } else { i + 1 };
                if punct(open) != Some('[') {
                    i += 1;
                    continue;
                }
                // the attribute path: idents joined by `::`
                let mut k = open + 1;
                let mut last = None;
                while let Some(name) = ident(k) {
                    last = Some(name);
                    if punct(k + 1) == Some(':') && punct(k + 2) == Some(':') {
                        k += 3;
                    } else {
                        break;
                    }
                }
                if !inner && last == Some("test") {
                    test_attr = true;
                }
                // skip to the matching `]`
                let mut depth = 0usize;
                let mut j = open;
                while j < toks.len() {
                    match punct(j) {
                        Some('[') => depth += 1,
                        Some(']') => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                i = j + 1;
            }
            Tok::Ident(kw) if kw == "mod" => {
                if let Some(name) = ident(i + 1) {
                    if punct(i + 2) == Some('{') {
                        stack.push(Some(name.to_owned()));
                        i += 3;
                    } else {
                        i += 2;
                    }
                } else {
                    i += 1;
                }
                test_attr = false;
                compile_fail = false;
            }
            Tok::Ident(kw) if ITEM_KEYWORDS.contains(&kw.as_str()) => {
                match ident(i + 1) {
                    Some(name) if !ITEM_KEYWORDS.contains(&name) => {
                        let kind = if kw == "fn" && test_attr {
                            Some(Kind::Test)
                        } else if compile_fail {
                            Some(Kind::CompileFail)
                        } else if kw == "fn" {
                            Some(Kind::Function)
                        } else {
                            None
                        };
                        if let Some(kind) = kind {
                            out.push(Item {
                                name: name.to_owned(),
                                line: toks[i + 1].1,
                                kind,
                                in_live: stack.iter().flatten().any(|m| m == "live"),
                            });
                        }
                        test_attr = false;
                        compile_fail = false;
                        i += 2;
                    }
                    // `const fn`, `fn(` types, `type` in other positions: nothing to record yet
                    _ => i += 1,
                }
            }
            Tok::Punct('{') => {
                stack.push(None);
                test_attr = false;
                compile_fail = false;
                i += 1;
            }
            Tok::Punct('}') => {
                stack.pop();
                test_attr = false;
                compile_fail = false;
                i += 1;
            }
            Tok::Punct(';' | ',') => {
                test_attr = false;
                compile_fail = false;
                i += 1;
            }
            _ => i += 1,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(text: &str) -> Vec<(String, Kind, bool, usize)> {
        scan_source(
            "demo",
            Path::new("crates/demo/src/redteam/x.rs"),
            Location::Src,
            text,
        )
        .into_iter()
        .map(|f| (f.name, f.kind, f.in_live, f.line))
        .collect()
    }

    #[test]
    fn redteam_paths() {
        for yes in [
            "crates/a/src/redteam/apr.rs",
            "crates/a/src/redteam.rs",
            "crates/a/tests/integration/redteam/lock.rs",
            "xtask/src/dag/rules/tests/redteam/mod.rs",
        ] {
            assert!(is_redteam_path(Path::new(yes)), "{yes}");
        }
        for no in [
            "crates/a/src/lib.rs",
            "crates/a/src/redteam_notes.rs",
            "crates/a/src/myredteam/x.rs",
        ] {
            assert!(!is_redteam_path(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn finds_tests_compile_fail_items_and_helpers() {
        let text = r##"
//! fn sec_in_inner_doc() {}
use super::*;
/* fn sec_in_block_comment() {} */
#[test]
fn sec_apr_01_twice() { let s = "fn sec_in_string() {}"; let r = r#"fn sec_raw() {}"#; let c = '{'; }
#[tokio::test(start_paused = true)]
async fn sec_apr_09_expired() {}
#[test]
#[should_panic]
pub(crate) fn sec_apr_04_mismatch() {}
fn sec_helper_not_a_test() {}
#[cfg(test)]
fn sec_tnt_02_cfg_only() {}
/// ```compile_fail
/// let x: u8 = "no";
/// ```
pub fn sec_dsp_01_permit_not_constructible() {}
/** ```compile_fail
 * nope
 * ``` */
pub struct sec_dsp_01_block_doc;
/// docs without a doctest
pub struct sec_not_reported;
fn other() -> impl Fn(u8) -> u8 { |x: u8| x }
proptest! {
    #![proptest_config(ProptestConfig::with_cases(8))]
    #[test]
    fn sec_tnt_01_monotone(a in 0u16..5) { let _ = 'a'; let _: &'static str = "}"; }
}
"##;
        let got = names(text);
        let summary: Vec<(&str, Kind)> = got.iter().map(|(n, k, _, _)| (n.as_str(), *k)).collect();
        assert_eq!(
            summary,
            [
                ("sec_apr_01_twice", Kind::Test),
                ("sec_apr_09_expired", Kind::Test),
                ("sec_apr_04_mismatch", Kind::Test),
                ("sec_helper_not_a_test", Kind::Function),
                ("sec_tnt_02_cfg_only", Kind::Function),
                ("sec_dsp_01_permit_not_constructible", Kind::CompileFail),
                ("sec_dsp_01_block_doc", Kind::CompileFail),
                ("sec_tnt_01_monotone", Kind::Test),
            ]
        );
        assert_eq!(got[0].3, 6, "line of the name");
        assert!(got.iter().all(|(_, _, live, _)| !live));
    }

    #[test]
    fn live_modules_inline_and_by_path() {
        let text = "mod lock {\n  #[test] fn sec_lock_01_i() {}\n  mod live {\n    #[tokio::test]\n    \
                    async fn sec_lock_08_canary() {}\n  }\n  #[test] fn sec_lock_06_after() {}\n}\n";
        let got = names(text);
        assert_eq!(
            got.iter()
                .map(|(n, _, l, _)| (n.as_str(), *l))
                .collect::<Vec<_>>(),
            [
                ("sec_lock_01_i", false),
                ("sec_lock_08_canary", true),
                ("sec_lock_06_after", false)
            ]
        );
        let by_path = scan_source(
            "cli",
            Path::new("crates/cli/tests/integration/redteam/lock/live.rs"),
            Location::Tests,
            "#[tokio::test] async fn sec_lock_08_x() {}",
        );
        assert!(by_path[0].in_live);
        assert_eq!(by_path[0].location, Location::Tests);
        assert_eq!(by_path[0].package, "cli");
    }

    #[test]
    fn literals_never_hide_braces_or_items() {
        let text = "fn a() { let x = b'}'; let y = b\"}\"; let z = br#\"}\"#; let w = '\\''; let v = '\\u{7d}'; \
                    let n = 1.0e3; let r = 0..2; } #[test] fn sec_net_12_after() {} mod m { #[test] fn sec_x() {} }";
        let got = names(text);
        assert_eq!(
            got.iter()
                .map(|(n, _, _, _)| n.as_str())
                .collect::<Vec<_>>(),
            ["sec_net_12_after", "sec_x"]
        );
    }

    #[test]
    fn scans_the_fixture_tree() {
        let root = crate::root::workspace_root().join("xtask/testdata/invariants/tree");
        let found = scan_tree(&root).unwrap();
        let summary: Vec<String> = found
            .iter()
            .map(|f| {
                format!(
                    "{} {} {:?} {:?}{}",
                    f.package,
                    f.name,
                    f.kind,
                    f.location,
                    if f.in_live { " live" } else { "" }
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                "xtask sec_dsp_03_fixture_dag Test Src",
                "demo sec_apr_02_first_write_wins Test Src",
                "demo sec_zzz_99_orphan Test Src",
                "demo sec_dsp_01_permit_not_constructible CompileFail Src",
                "demo sec_apr_03_restart Test Tests",
                "demo sec_lock_08_canary Test Tests live",
            ],
            "lib.rs is not a redteam file, so its sec_ test is not found"
        );
    }
}
