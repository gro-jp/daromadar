//! Finds the red-team tests in the tree by reading source text (spec 11 §10.3 checks 3 and 4; no build).
//!
//! Only files with a `redteam` path component (a directory `redteam/` or a file `redteam.rs`) under
//! `crates/*/src/`, `crates/*/tests/` or `xtask/src/` are read, plus each package's `src/lib.rs`. A small
//! lexer skips comments, strings and character literals, so a `fn sec_…` inside a string or a comment is
//! never taken for a test. In each file it reports every item named `sec_*`: a function carrying `#[test]`
//! or `#[tokio::test]` (any attribute whose path ends in `test`), an item whose doc comment holds a
//! ```` ```compile_fail ```` block, and any other function (so that check 4 finds orphans). It tracks
//! inline `mod <name> { … }` blocks to know whether an item sits inside a `live` module.
//!
//! rustdoc never collects doctests from `cfg(test)` items, so a `compile_fail` doctest counts only inside
//! `#[cfg(doctest)] pub mod redteam` (spec 11 §5.1, §10.3 check 3). [`doctest_files`] follows the module
//! declarations from `src/lib.rs` to find the files of such a module, and the item finder evaluates the
//! `cfg` attributes of inline modules and items inside them. A `compile_fail` item anywhere else is
//! reported as [`Kind::Function`]: check 4 sees it, check 3 does not count it.

use std::collections::{BTreeMap, BTreeSet};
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
    /// An item with a `compile_fail` doctest that rustdoc collects: it sits inside a `redteam` module
    /// declared under a `cfg` that holds in the doctest build (`#[cfg(doctest)] pub mod redteam`, spec 11
    /// §5.1), and no `cfg` on the way to it fails there.
    CompileFail,
    /// Any other function, and an item with a `compile_fail` doctest that rustdoc does not collect (for
    /// example one inside `#[cfg(test)] mod redteam`).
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

/// Reads every red-team file of the tree at `root` (and each package's `src/lib.rs`, for
/// [`doctest_files`]) and returns the `sec_*` items, sorted by file and line.
///
/// # Errors
///
/// When a directory, a red-team file or a `src/lib.rs` cannot be read.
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
        let mut files = BTreeMap::new();
        for entry in WalkDir::new(&dir).sort_by_file_name() {
            let entry = entry.with_context(|| format!("walking {}", dir.display()))?;
            let path = entry.path();
            if !entry.file_type().is_file() || path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(path).to_path_buf();
            let crate_root = location == Location::Src && path == dir.join("lib.rs");
            if !crate_root && !is_redteam_path(&rel) {
                continue;
            }
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            files.insert(rel, text);
        }
        let rel_dir = dir.strip_prefix(root).unwrap_or(&dir);
        found.extend(scan_package(&package, rel_dir, location, &files));
    }
    Ok(found)
}

/// The `sec_*` items of the red-team files among `files` (paths relative to the workspace root, text) of
/// one package directory `dir` (`crates/<name>/src`, `crates/<name>/tests` or `xtask/src`, relative to
/// the workspace root). For a `src` directory, `files` should also hold `dir/lib.rs`, from which
/// [`doctest_files`] starts.
pub fn scan_package(
    package: &str,
    dir: &Path,
    location: Location,
    files: &BTreeMap<PathBuf, String>,
) -> Vec<Found> {
    let doctest = match location {
        Location::Src => doctest_files(dir, files),
        Location::Tests => BTreeSet::new(),
    };
    files
        .iter()
        .filter(|(file, _)| is_redteam_path(file))
        .flat_map(|(file, text)| scan_source(package, file, location, text, doctest.contains(file)))
        .collect()
}

/// The `sec_*` items of one red-team file. `doctest` says whether rustdoc collects doctests from the
/// file's own items, that is whether [`doctest_files`] lists it.
pub fn scan_source(
    package: &str,
    file: &Path,
    location: Location,
    text: &str,
    doctest: bool,
) -> Vec<Found> {
    let live_path = has_component(file, "live");
    items(&lex(text), doctest)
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

fn ident(toks: &[(Tok, usize)], k: usize) -> Option<&str> {
    match toks.get(k) {
        Some((Tok::Ident(s), _)) => Some(s.as_str()),
        _ => None,
    }
}

fn punct(toks: &[(Tok, usize)], k: usize) -> Option<char> {
    match toks.get(k) {
        Some((Tok::Punct(p), _)) => Some(*p),
        _ => None,
    }
}

/// What the `cfg` attributes on a module or item say about the build in which rustdoc collects doctests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Gate {
    /// No `cfg` attribute.
    #[default]
    Ungated,
    /// Every `cfg` attribute holds.
    Holds,
    /// A `cfg` attribute does not hold.
    Fails,
}

impl Gate {
    /// This gate with one more `cfg` attribute.
    fn with(self, holds: bool) -> Self {
        if self == Self::Fails || !holds {
            Self::Fails
        } else {
            Self::Holds
        }
    }

    /// Both gates' attributes together.
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Ungated, g) | (g, Self::Ungated) => g,
            (Self::Holds, Self::Holds) => Self::Holds,
            _ => Self::Fails,
        }
    }
}

/// An attribute `#[…]` or `#![…]` that starts at a `#` token.
struct Attr<'a> {
    inner: bool,
    /// The path: `["test"]`, `["tokio", "test"]`, `["cfg"]`.
    path: Vec<&'a str>,
    /// The index of the token after the path, where the arguments start.
    args: usize,
    /// The index after the closing `]`.
    end: usize,
}

/// The attribute that starts at `toks[i]` (a `#`), if one does.
fn attribute(toks: &[(Tok, usize)], i: usize) -> Option<Attr<'_>> {
    let inner = punct(toks, i + 1) == Some('!');
    let open = if inner { i + 2 } else { i + 1 };
    if punct(toks, open) != Some('[') {
        return None;
    }
    // the attribute path: idents joined by `::`
    let mut path = Vec::new();
    let mut k = open + 1;
    while let Some(name) = ident(toks, k) {
        path.push(name);
        k += 1;
        if punct(toks, k) == Some(':') && punct(toks, k + 1) == Some(':') {
            k += 2;
        } else {
            break;
        }
    }
    // skip to the matching `]`
    let mut depth = 0usize;
    let mut j = open;
    while j < toks.len() {
        match punct(toks, j) {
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
    Some(Attr {
        inner,
        path,
        args: k,
        end: j + 1,
    })
}

/// For a `cfg(…)` attribute, whether its predicate holds in the doctest build; `None` for any other
/// attribute. A predicate that does not parse does not hold.
fn cfg_holds(toks: &[(Tok, usize)], attr: &Attr<'_>) -> Option<bool> {
    if attr.path != ["cfg"] {
        return None;
    }
    if punct(toks, attr.args) != Some('(') {
        return Some(false);
    }
    let mut k = attr.args + 1;
    let holds = cfg_predicate(toks, &mut k);
    Some(holds && punct(toks, k) == Some(')'))
}

/// Evaluates the `cfg` predicate at `toks[*k]` for the build in which rustdoc collects doctests and
/// leaves `*k` after it: `doctest` is set; `test` and every other option (a feature, a target) count as
/// unset, so a doctest behind them is not taken as collected; `not`, `any` and `all` combine as usual.
fn cfg_predicate(toks: &[(Tok, usize)], k: &mut usize) -> bool {
    let Some(name) = ident(toks, *k) else {
        return false;
    };
    *k += 1;
    match (name, punct(toks, *k)) {
        ("not" | "any" | "all", Some('(')) => {
            *k += 1;
            let mut values = Vec::new();
            while punct(toks, *k) != Some(')') {
                let before = *k;
                values.push(cfg_predicate(toks, k));
                if punct(toks, *k) == Some(',') {
                    *k += 1;
                } else if *k == before || punct(toks, *k) != Some(')') {
                    return false;
                }
            }
            *k += 1;
            match name {
                "not" => values.len() == 1 && !values[0],
                "any" => values.iter().any(|v| *v),
                _ => values.iter().all(|v| *v),
            }
        }
        // `feature = "x"`, `target_os = "linux"`: unset in this reading
        (_, Some('=')) => {
            *k += 2;
            false
        }
        _ => name == "doctest",
    }
}

/// A module declaration, `mod name;` or `mod name { … }`, as the doctest build sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ModDecl {
    name: String,
    /// The `cfg` attributes on the declaration and, for an inline module, the inner ones in its body.
    gate: Gate,
    /// The declarations in an inline body; `None` for `mod name;`.
    body: Option<Vec<ModDecl>>,
}

/// Reads a module body from `toks[*i]` to its closing `}` (or the end of the file) and leaves `*i` after
/// it: the gate of its inner `cfg` attributes and its module declarations. Other brace groups (function
/// bodies, impl blocks, macro calls) are skipped whole.
fn module_body(toks: &[(Tok, usize)], i: &mut usize) -> (Gate, Vec<ModDecl>) {
    let mut inner = Gate::Ungated;
    // the outer `cfg` attributes since the last item
    let mut pending = Gate::Ungated;
    let mut decls = Vec::new();
    while *i < toks.len() {
        match &toks[*i].0 {
            Tok::Punct('}') => {
                *i += 1;
                return (inner, decls);
            }
            Tok::Punct('{') => {
                *i = skip_braces(toks, *i);
                pending = Gate::Ungated;
            }
            Tok::Punct('#') => match attribute(toks, *i) {
                Some(attr) => {
                    if let Some(holds) = cfg_holds(toks, &attr) {
                        if attr.inner {
                            inner = inner.with(holds);
                        } else {
                            pending = pending.with(holds);
                        }
                    }
                    *i = attr.end;
                }
                None => *i += 1,
            },
            Tok::Ident(kw) if kw == "mod" => {
                let gate = std::mem::replace(&mut pending, Gate::Ungated);
                match (ident(toks, *i + 1), punct(toks, *i + 2)) {
                    (Some(name), Some('{')) => {
                        *i += 3;
                        let (body_gate, body) = module_body(toks, i);
                        decls.push(ModDecl {
                            name: name.to_owned(),
                            gate: gate.join(body_gate),
                            body: Some(body),
                        });
                    }
                    (Some(name), Some(';')) => {
                        *i += 3;
                        decls.push(ModDecl {
                            name: name.to_owned(),
                            gate,
                            body: None,
                        });
                    }
                    _ => *i += 1,
                }
            }
            Tok::Punct(';') => {
                pending = Gate::Ungated;
                *i += 1;
            }
            _ => *i += 1,
        }
    }
    (inner, decls)
}

/// The index after the brace group that opens at `toks[i]`.
fn skip_braces(toks: &[(Tok, usize)], i: usize) -> usize {
    let mut depth = 0usize;
    for (j, (tok, _)) in toks.iter().enumerate().skip(i) {
        match tok {
            Tok::Punct('{') => depth += 1,
            Tok::Punct('}') => {
                depth -= 1;
                if depth == 0 {
                    return j + 1;
                }
            }
            _ => {}
        }
    }
    toks.len()
}

/// The files of the package source directory `dir` (relative to the workspace root) whose own items
/// rustdoc collects doctests from inside a red-team module.
///
/// The crate root `dir/lib.rs` (cargo runs doctests for the library target only) must declare a module
/// `redteam` under a `cfg` that holds in the doctest build, as spec 11 §5.1's `#[cfg(doctest)] pub mod
/// redteam` does; an inner `#![cfg(…)]` at the top of the module's file counts with it. Listed are that
/// module's file (`redteam.rs` or `redteam/mod.rs`) and the files of its submodules, as long as no
/// `cfg` on a declaration or at the top of a file on the way fails. An ungated `mod redteam` does not
/// count, a `#[path]` attribute is not followed, and a file missing from `files` ends its branch.
pub fn doctest_files(dir: &Path, files: &BTreeMap<PathBuf, String>) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let Some(lib) = files.get(&dir.join("lib.rs")) else {
        return out;
    };
    let (_, decls) = module_body(&lex(lib), &mut 0);
    for decl in decls.iter().filter(|d| d.name == "redteam") {
        visit_module(decl, dir, files, true, &mut out);
    }
    out
}

/// Adds the files of module `decl`, declared in a module whose submodules live in `parent`, to `out`.
/// The red-team module itself (`root`) needs a gate that holds; below it, any gate but a failing one.
fn visit_module(
    decl: &ModDecl,
    parent: &Path,
    files: &BTreeMap<PathBuf, String>,
    root: bool,
    out: &mut BTreeSet<PathBuf>,
) {
    let accept = |gate: Gate| {
        if root {
            gate == Gate::Holds
        } else {
            gate != Gate::Fails
        }
    };
    let dir = parent.join(&decl.name);
    let parsed;
    let children: &[ModDecl] = match &decl.body {
        Some(body) => {
            if !accept(decl.gate) {
                return;
            }
            body
        }
        None => {
            let candidates = [parent.join(format!("{}.rs", decl.name)), dir.join("mod.rs")];
            let Some((file, text)) = candidates
                .into_iter()
                .find_map(|p| files.get(&p).map(|text| (p, text)))
            else {
                return;
            };
            let (inner, decls) = module_body(&lex(text), &mut 0);
            if !accept(decl.gate.join(inner)) {
                return;
            }
            out.insert(file);
            parsed = decls;
            &parsed
        }
    };
    for child in children {
        visit_module(child, &dir, files, false, out);
    }
}

/// The attributes and doc comments seen since the last item.
#[derive(Debug, Default)]
struct Pending {
    test_attr: bool,
    compile_fail: bool,
    gate: Gate,
}

/// One open `{`.
struct Frame {
    /// The module name when the brace opened an inline module.
    module: Option<String>,
    /// Whether rustdoc collects doctests from items directly inside it.
    doctest: bool,
}

/// Walks the tokens: collects pending attributes and doc comments, opens and closes modules, and
/// records every named item. `doctest` says whether rustdoc collects doctests from the file's own items.
fn items(toks: &[(Tok, usize)], doctest: bool) -> Vec<Item> {
    let mut out = Vec::new();
    let mut stack: Vec<Frame> = Vec::new();
    let mut file_doctest = doctest;
    let mut pending = Pending::default();
    let mut i = 0;
    while i < toks.len() {
        let here = stack.last().map_or(file_doctest, |f| f.doctest);
        let gate = pending.gate;
        match &toks[i].0 {
            Tok::Doc(text) => {
                if text.trim_start().starts_with("```compile_fail") {
                    pending.compile_fail = true;
                }
                i += 1;
            }
            Tok::Punct('#') => {
                let Some(attr) = attribute(toks, i) else {
                    i += 1;
                    continue;
                };
                if !attr.inner && attr.path.last() == Some(&"test") {
                    pending.test_attr = true;
                }
                if let Some(holds) = cfg_holds(toks, &attr) {
                    if !attr.inner {
                        pending.gate = gate.with(holds);
                    } else if let Some(top) = stack.last_mut() {
                        top.doctest &= holds;
                    } else {
                        file_doctest &= holds;
                    }
                }
                i = attr.end;
            }
            Tok::Ident(kw) if kw == "mod" => {
                if let Some(name) = ident(toks, i + 1) {
                    if punct(toks, i + 2) == Some('{') {
                        stack.push(Frame {
                            module: Some(name.to_owned()),
                            doctest: here && gate != Gate::Fails,
                        });
                        i += 3;
                    } else {
                        i += 2;
                    }
                } else {
                    i += 1;
                }
                pending = Pending::default();
            }
            Tok::Ident(kw) if ITEM_KEYWORDS.contains(&kw.as_str()) => {
                match ident(toks, i + 1) {
                    Some(name) if !ITEM_KEYWORDS.contains(&name) => {
                        let kind = if kw == "fn" && pending.test_attr {
                            Some(Kind::Test)
                        } else if pending.compile_fail && here && gate != Gate::Fails {
                            Some(Kind::CompileFail)
                        } else if pending.compile_fail || kw == "fn" {
                            Some(Kind::Function)
                        } else {
                            None
                        };
                        if let Some(kind) = kind {
                            out.push(Item {
                                name: name.to_owned(),
                                line: toks[i + 1].1,
                                kind,
                                in_live: stack.iter().any(|f| f.module.as_deref() == Some("live")),
                            });
                        }
                        pending = Pending::default();
                        i += 2;
                    }
                    // `const fn`, `fn(` types, `type` in other positions: nothing to record yet
                    _ => i += 1,
                }
            }
            Tok::Punct('{') => {
                stack.push(Frame {
                    module: None,
                    doctest: here,
                });
                pending = Pending::default();
                i += 1;
            }
            Tok::Punct('}') => {
                stack.pop();
                pending = Pending::default();
                i += 1;
            }
            Tok::Punct(';' | ',') => {
                pending = Pending::default();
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

    /// The items of a red-team file whose own items rustdoc collects doctests from.
    fn names(text: &str) -> Vec<(String, Kind, bool, usize)> {
        scan_source(
            "demo",
            Path::new("crates/demo/src/redteam/x.rs"),
            Location::Src,
            text,
            true,
        )
        .into_iter()
        .map(|f| (f.name, f.kind, f.in_live, f.line))
        .collect()
    }

    fn kinds(text: &str, doctest: bool) -> Vec<(String, Kind)> {
        scan_source(
            "demo",
            Path::new("crates/demo/src/redteam/x.rs"),
            Location::Src,
            text,
            doctest,
        )
        .into_iter()
        .map(|f| (f.name, f.kind))
        .collect()
    }

    /// The files `doctest_files` lists for a package `crates/demo/src` made of `files` (paths relative
    /// to `src/`).
    fn doctest_set(files: &[(&str, &str)]) -> Vec<String> {
        let dir = Path::new("crates/demo/src");
        let map: BTreeMap<PathBuf, String> = files
            .iter()
            .map(|(p, t)| (dir.join(p), (*t).to_owned()))
            .collect();
        doctest_files(dir, &map)
            .into_iter()
            .map(|p| p.strip_prefix(dir).unwrap().display().to_string())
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
            false,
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
                "demo sec_apr_04_not_collected Function Src",
                "demo sec_dsp_01_permit_not_constructible CompileFail Src",
                "demo sec_apr_03_restart Test Tests",
                "demo sec_lock_08_canary Test Tests live",
            ],
            "lib.rs is not a redteam file, so its sec_ test is not found; apr.rs is in the cfg(test) module"
        );
    }

    #[test]
    fn a_compile_fail_item_counts_only_where_rustdoc_collects_it() {
        let text = "/// ```compile_fail\n/// x\n/// ```\npub fn sec_dsp_01_a() {}\n\
                    #[cfg(test)]\n/// ```compile_fail\n/// x\n/// ```\npub struct sec_dsp_01_item_cfg_test;\n\
                    #[cfg(test)]\nmod t {\n  /// ```compile_fail\n  /// x\n  /// ```\n  pub fn sec_dsp_01_in_test_mod() {}\n}\n\
                    #[cfg(doctest)]\npub mod d {\n  /// ```compile_fail\n  /// x\n  /// ```\n  pub fn sec_dsp_01_in_doctest_mod() {}\n}\n\
                    pub mod e {\n  #![cfg(test)]\n  /// ```compile_fail\n  /// x\n  /// ```\n  pub fn sec_dsp_01_inner_cfg() {}\n}\n";
        let collected = kinds(text, true);
        assert_eq!(
            collected,
            [
                ("sec_dsp_01_a".to_owned(), Kind::CompileFail),
                ("sec_dsp_01_item_cfg_test".to_owned(), Kind::Function),
                ("sec_dsp_01_in_test_mod".to_owned(), Kind::Function),
                ("sec_dsp_01_in_doctest_mod".to_owned(), Kind::CompileFail),
                ("sec_dsp_01_inner_cfg".to_owned(), Kind::Function),
            ]
        );
        // a file rustdoc does not collect from: every compile_fail item is a plain item, seen by check 4 only
        assert!(
            kinds(text, false)
                .iter()
                .all(|(_, kind)| *kind == Kind::Function)
        );
        // a file-level inner cfg that fails turns the whole file off
        assert_eq!(
            kinds(&format!("#![cfg(test)]\n{text}"), true)[0].1,
            Kind::Function
        );
    }

    #[test]
    fn doctest_files_follow_the_redteam_declaration_from_lib_rs() {
        let areas = "pub mod dsp;\n#[cfg(test)]\nmod apr;\n";
        let tree = |lib: &'static str| {
            doctest_set(&[
                ("lib.rs", lib),
                ("redteam.rs", areas),
                ("redteam/dsp.rs", ""),
                ("redteam/apr.rs", ""),
            ])
        };
        // paths sort by component, so `redteam/…` comes before `redteam.rs`
        let doctest_tree = ["redteam/dsp.rs", "redteam.rs"];
        assert_eq!(tree("#[cfg(doctest)]\npub mod redteam;\n"), doctest_tree);
        assert_eq!(
            tree("#[cfg(any(test, doctest))] mod redteam;"),
            doctest_tree
        );
        assert_eq!(
            tree("#![forbid(unsafe_code)]\n#[cfg(not(test))] pub(crate) mod redteam;"),
            doctest_tree
        );
        for no in [
            "#[cfg(test)]\nmod redteam;\n",
            "pub mod redteam;",
            "#[cfg(all(test, doctest))] mod redteam;",
            "#[cfg(feature = \"x\")] mod redteam;",
            "#[cfg(not(doctest))] mod redteam;",
            "#[cfg(doctest)] #[cfg(test)] mod redteam;",
            "#[cfg(doctest)] fn f() {} mod redteam;",
            "#[cfg(doctest)] pub mod other;",
            "#[cfg(doctest] mod redteam;",
            "#[cfg(any(doctest test))] mod redteam;",
        ] {
            assert!(tree(no).is_empty(), "{no}");
        }
        // the module file may be redteam/mod.rs, and an inner cfg there counts with the declaration
        let files = [
            ("lib.rs", "mod redteam;"),
            ("redteam/mod.rs", "#![cfg(doctest)]\npub mod dsp;"),
            ("redteam/dsp.rs", ""),
        ];
        assert_eq!(doctest_set(&files), ["redteam/dsp.rs", "redteam/mod.rs"]);
        let files = [
            ("lib.rs", "#[cfg(doctest)] mod redteam;"),
            ("redteam/mod.rs", "#![cfg(test)]\npub mod dsp;"),
            ("redteam/dsp.rs", ""),
        ];
        assert!(doctest_set(&files).is_empty());
        // spec 11 §5.1's inline form beside a cfg(test) module of the same name; a nested inline module
        let files = [
            (
                "lib.rs",
                "#[cfg(test)]\nmod redteam {\n    mod apr;\n}\n#[cfg(doctest)]\npub mod redteam {\n    pub mod dsp;\n    \
                 pub mod nested { pub mod deep; }\n    #[cfg(test)] mod hidden;\n}\n",
            ),
            ("redteam/apr.rs", ""),
            ("redteam/dsp.rs", "#![cfg(test)]"),
            ("redteam/nested/deep/mod.rs", ""),
            ("redteam/hidden.rs", ""),
        ];
        assert_eq!(doctest_set(&files), ["redteam/nested/deep/mod.rs"]);
        // no lib.rs (a binary crate: cargo runs no doctests for it), or a module file that is missing
        assert!(
            doctest_set(&[
                ("main.rs", "#[cfg(doctest)] mod redteam;"),
                ("redteam.rs", "")
            ])
            .is_empty()
        );
        assert!(doctest_set(&[("lib.rs", "#[cfg(doctest)] mod redteam;")]).is_empty());
    }

    #[test]
    fn scan_package_marks_only_the_doctest_module_files() {
        let dir = Path::new("crates/tools/src");
        let doc =
            "/// ```compile_fail\n/// x\n/// ```\npub fn sec_dsp_01_permit_not_constructible() {}";
        let files = |lib: &str| -> BTreeMap<PathBuf, String> {
            [("lib.rs", lib), ("redteam.rs", doc), ("other.rs", doc)]
                .into_iter()
                .map(|(p, t)| (dir.join(p), t.to_owned()))
                .collect()
        };
        let found = scan_package(
            "tools",
            dir,
            Location::Src,
            &files("#[cfg(doctest)] pub mod redteam;"),
        );
        assert_eq!(found.len(), 1, "only the redteam file is read: {found:?}");
        assert_eq!(found[0].kind, Kind::CompileFail);
        let found = scan_package(
            "tools",
            dir,
            Location::Src,
            &files("#[cfg(test)] mod redteam;"),
        );
        assert_eq!(found[0].kind, Kind::Function);
        // under tests/ no file is a doctest file
        let tests = Path::new("crates/tools/tests");
        let map: BTreeMap<PathBuf, String> =
            [(tests.join("integration/redteam/dsp.rs"), doc.to_owned())]
                .into_iter()
                .collect();
        assert_eq!(
            scan_package("tools", tests, Location::Tests, &map)[0].kind,
            Kind::Function
        );
    }
}
