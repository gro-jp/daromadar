//! Static checks on the SQL migrations of every crate (spec 13 §2, spec 13 Tests).
//!
//! PostgreSQL compiles a `CHECK` regular expression only when it evaluates it, so a repetition bound above
//! 255 (`RE_DUPMAX`) passes `CREATE TABLE` and then fails every non-NULL insert with SQLSTATE 2201B instead
//! of 23514. Spec 13 §2 therefore writes longer limits as `+`/`*` plus a separate `length(...)` predicate,
//! and the fast-tier test `check_regex_bounds_within_re_dupmax` (in this module's tests) reads every
//! `crates/*/migrations/*.sql` file of the workspace, daromadar's and the engines', extracts every
//! `~ '...'` literal and fails on a `{m}`, `{m,}` or `{m,n}` bound above 255. It compiles no SQL. It lives in
//! xtask because no single crate owns every migration.

use std::path::{Path, PathBuf};

/// PostgreSQL's `RE_DUPMAX`: the largest repetition count a regular expression may use.
pub const RE_DUPMAX: u32 = 255;

/// One regular-expression literal found after a `~` operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegexLiteral {
    /// 1-based line of the literal's opening quote.
    pub line: usize,
    /// The pattern, with `''` unescaped.
    pub pattern: String,
}

/// Every string literal that follows a regex match operator (`~`, `~*`, `!~`, `!~*`) in `sql`, skipping
/// `--` and `/* */` comments and the contents of other string literals.
pub fn regex_literals(sql: &str) -> Vec<RegexLiteral> {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut line = 1;
    let mut i = 0;
    // Set by `~` (or `~*`): the next string literal, after whitespace only, is a pattern.
    let mut after_operator = false;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            '\n' => {
                line += 1;
                i += 1;
            }
            '-' if next == Some('-') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                after_operator = false;
            }
            '/' if next == Some('*') => {
                let mut depth = 0usize;
                while i < chars.len() {
                    if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                        depth += 1;
                        i += 2;
                    } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        if chars[i] == '\n' {
                            line += 1;
                        }
                        i += 1;
                    }
                }
                after_operator = false;
            }
            '\'' => {
                let start_line = line;
                let mut text = String::new();
                i += 1;
                while i < chars.len() {
                    if chars[i] == '\'' {
                        if chars.get(i + 1) == Some(&'\'') {
                            text.push('\'');
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    if chars[i] == '\n' {
                        line += 1;
                    }
                    text.push(chars[i]);
                    i += 1;
                }
                if after_operator {
                    out.push(RegexLiteral {
                        line: start_line,
                        pattern: text,
                    });
                }
                after_operator = false;
            }
            '~' if next == Some('~') => {
                // `~~`, `~~*`, `!~~`, `!~~*` are LIKE and ILIKE: their patterns are not regular expressions
                after_operator = false;
                i += if chars.get(i + 2) == Some(&'*') { 3 } else { 2 };
            }
            '~' => {
                after_operator = true;
                i += if next == Some('*') { 2 } else { 1 };
            }
            c if c.is_whitespace() => i += 1,
            _ => {
                after_operator = false;
                i += 1;
            }
        }
    }
    out
}

/// Every repetition count in `pattern` above [`RE_DUPMAX`]. A bound is `{m}`, `{m,}` or `{m,n}`; braces
/// escaped with `\` and braces inside a bracket expression `[...]` are literal characters.
pub fn oversized_bounds(pattern: &str) -> Vec<u64> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 2,
            '[' => i = skip_bracket(&chars, i),
            '{' => {
                if let Some((counts, end)) = bound_at(&chars, i) {
                    out.extend(counts.into_iter().filter(|n| *n > u64::from(RE_DUPMAX)));
                    i = end;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// The index after the bracket expression that starts at `start` (`[`), honouring a leading `^`, a `]`
/// right after the opening (or after `^`), and the `[:class:]`, `[.coll.]` and `[=equiv=]` forms.
fn skip_bracket(chars: &[char], start: usize) -> usize {
    let mut i = start + 1;
    if chars.get(i) == Some(&'^') {
        i += 1;
    }
    if chars.get(i) == Some(&']') {
        i += 1;
    }
    while i < chars.len() {
        match chars[i] {
            ']' => return i + 1,
            '[' if matches!(chars.get(i + 1), Some(':' | '.' | '=')) => {
                let delim = chars[i + 1];
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == delim && chars[i + 1] == ']') {
                    i += 1;
                }
                i += 2;
            }
            _ => i += 1,
        }
    }
    chars.len()
}

/// Parses a bound `{m}`, `{m,}` or `{m,n}` at `start`; returns its counts and the index after `}`.
fn bound_at(chars: &[char], start: usize) -> Option<(Vec<u64>, usize)> {
    let mut i = start + 1;
    let mut counts = Vec::new();
    let mut digits = String::new();
    let mut commas = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_digit() {
            digits.push(c);
        } else if c == ',' && commas == 0 && !digits.is_empty() {
            counts.push(digits.parse().unwrap_or(u64::MAX));
            digits.clear();
            commas = 1;
        } else if c == '}' {
            if !digits.is_empty() {
                counts.push(digits.parse().unwrap_or(u64::MAX));
            }
            return (!counts.is_empty()).then_some((counts, i + 1));
        } else {
            return None;
        }
        i += 1;
    }
    None
}

/// One bound above [`RE_DUPMAX`] in a migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// The migration file, relative to the workspace root.
    pub file: PathBuf,
    /// The literal's line.
    pub line: usize,
    /// The pattern.
    pub pattern: String,
    /// The counts above 255.
    pub counts: Vec<u64>,
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}: '{}' uses repetition count(s) {:?} above RE_DUPMAX ({RE_DUPMAX}); write `+`/`*` plus a \
             length() predicate (spec 13 §2)",
            self.file.display(),
            self.line,
            self.pattern,
            self.counts
        )
    }
}

/// The violations in one migration's text.
pub fn check_sql(file: &Path, sql: &str) -> Vec<Violation> {
    regex_literals(sql)
        .into_iter()
        .filter_map(|lit| {
            let counts = oversized_bounds(&lit.pattern);
            (!counts.is_empty()).then(|| Violation {
                file: file.to_path_buf(),
                line: lit.line,
                pattern: lit.pattern,
                counts,
            })
        })
        .collect()
}

/// Every `crates/*/migrations/*.sql` file under `root`, sorted, relative to `root`.
///
/// # Errors
///
/// When `crates/` or a migrations directory cannot be read.
pub fn migration_files(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for krate in std::fs::read_dir(root.join("crates"))? {
        let dir = krate?.path().join("migrations");
        if !dir.is_dir() {
            continue;
        }
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "sql") {
                files.push(path.strip_prefix(root)?.to_path_buf());
            }
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::root::workspace_root;

    /// spec 13 Tests: every CHECK regex in every migration of the workspace keeps its repetition bounds at
    /// or below 255.
    #[test]
    fn check_regex_bounds_within_re_dupmax() {
        let root = workspace_root();
        let files = migration_files(&root).unwrap();
        assert!(
            files.iter().any(|f| f.starts_with("crates/zaamin-pg")),
            "the scan finds the migrations: {files:?}"
        );
        let mut violations = Vec::new();
        for file in &files {
            let sql = std::fs::read_to_string(root.join(file)).unwrap();
            violations.extend(check_sql(file, &sql));
        }
        let report: Vec<String> = violations.iter().map(ToString::to_string).collect();
        assert!(report.is_empty(), "{}", report.join("\n"));
    }

    #[test]
    fn literals_after_match_operators_only() {
        let sql = "CREATE TABLE t (\n  a text CHECK (a ~ '^[a-z]{1,64}$'),\n  b text CHECK (b ~*  'x{2}'),\n  \
                   c text CHECK (c !~ 'y'), d text CHECK (d !~* 'z'),\n  e text DEFAULT 'not{300}a regex',\n  \
                   f text CHECK (f IN ('a{999}')),\n  g text CHECK (g ~~ '%{300}%' AND g !~~* 'x{999}')\n);";
        let lits = regex_literals(sql);
        let got: Vec<(usize, &str)> = lits.iter().map(|l| (l.line, l.pattern.as_str())).collect();
        assert_eq!(got, [(2, "^[a-z]{1,64}$"), (3, "x{2}"), (4, "y"), (4, "z")]);
    }

    #[test]
    fn comments_and_quotes_are_skipped() {
        let sql = "-- a ~ '[a-z]{999}' in a comment\n/* b ~ 'c{999}' /* nested */ still comment */\n\
                   x ~ 'it''s{2}' -- trailing ~ 'q{999}'\ny ~\n  'multi\nline{3}'";
        let lits = regex_literals(sql);
        let got: Vec<(usize, &str)> = lits.iter().map(|l| (l.line, l.pattern.as_str())).collect();
        assert_eq!(got, [(3, "it's{2}"), (5, "multi\nline{3}")]);
    }

    #[test]
    fn bound_limits() {
        assert!(oversized_bounds("^[a-z0-9][a-z0-9-]{0,62}$").is_empty());
        assert!(oversized_bounds("a{255}").is_empty());
        assert!(oversized_bounds("a{255,}").is_empty());
        assert!(oversized_bounds("a{0,255}").is_empty());
        assert_eq!(oversized_bounds("a{256}"), [256]);
        assert_eq!(oversized_bounds("a{1,256}"), [256]);
        assert_eq!(oversized_bounds("a{300,}"), [300]);
        assert_eq!(oversized_bounds("a{256,300}"), [256, 300]);
        assert_eq!(
            oversized_bounds("a{99999999999999999999999}"),
            [u64::MAX],
            "an overflowing count is too large"
        );
    }

    #[test]
    fn literal_braces_are_not_bounds() {
        assert!(oversized_bounds(r"a\{300}").is_empty(), "escaped brace");
        assert!(oversized_bounds("[{300}]").is_empty(), "inside a bracket");
        assert!(
            oversized_bounds("[]{300}]x").is_empty(),
            "] first in a bracket"
        );
        assert!(oversized_bounds("[^]{300}]x").is_empty(), "] after ^");
        assert!(
            oversized_bounds("[[:alpha:]{300}]").is_empty(),
            "class inside"
        );
        assert!(oversized_bounds("{a}").is_empty() && oversized_bounds("{,5}").is_empty());
        assert!(oversized_bounds("a{12").is_empty(), "unterminated");
        assert_eq!(
            oversized_bounds("[[:alpha:]]{300}"),
            [300],
            "a bound after a class"
        );
        assert_eq!(oversized_bounds("[a-z]{0,300}"), [300]);
        assert_eq!(oversized_bounds("[unterminated{300}"), Vec::<u64>::new());
    }

    #[test]
    fn violations_name_file_line_and_counts() {
        let sql = "CREATE TABLE t (\n  name text CHECK (name ~ '^[a-z]{1,300}$')\n);";
        let v = check_sql(Path::new("crates/x/migrations/0001_init.sql"), sql);
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].line, v[0].counts.clone()), (2, vec![300]));
        let text = v[0].to_string();
        assert!(
            text.starts_with("crates/x/migrations/0001_init.sql:2: '^[a-z]{1,300}$'"),
            "{text}"
        );
        assert!(text.contains("RE_DUPMAX (255)"));
        assert!(check_sql(Path::new("f.sql"), "x ~ '^.{1,255}$'").is_empty());
    }
}
