//! Static checks on the SQL migrations of every crate (spec 13 §2, spec 13 Tests).
//!
//! PostgreSQL compiles a `CHECK` regular expression only when it evaluates it, so a repetition bound above
//! 255 (`RE_DUPMAX`) passes `CREATE TABLE` and then fails every non-NULL insert with SQLSTATE 2201B instead
//! of 23514. Spec 13 §2 therefore writes longer limits as `+`/`*` plus a separate `length(...)` predicate,
//! and the fast-tier test `check_regex_bounds_within_re_dupmax` (in this module's tests) reads every
//! `crates/*/migrations/*.sql` file of the workspace, daromadar's and the engines', extracts every
//! `~ '...'` literal (also an escape string `E'...'` or a Unicode string `U&'...'`, read to its value) and
//! fails on a `{m}`, `{m,}` or `{m,n}` bound above 255. It compiles no SQL. It lives in xtask because no
//! single crate owns every migration.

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
/// `--` and `/* */` comments and the contents of other string literals. A literal may be a plain string,
/// an escape string `E'...'` or a Unicode string `U&'...'` (see `Quoting`); its pattern is the string's
/// value, so `E'a\{300}'` yields `a{300}`.
pub fn regex_literals(sql: &str) -> Vec<RegexLiteral> {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut line = 1;
    let mut i = 0;
    // Set by `~` (or `~*`): the next string literal, after whitespace only, is a pattern.
    let mut after_operator = false;
    while i < chars.len() {
        if let Some((open, quoting)) = string_start(&chars, i) {
            let start_line = line;
            let (pattern, end) = read_string(&chars, open, quoting, &mut line);
            if after_operator {
                out.push(RegexLiteral {
                    line: start_line,
                    pattern,
                });
            }
            after_operator = false;
            i = end;
            continue;
        }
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

/// How a string constant treats a backslash (PostgreSQL documentation, "Lexical Structure", string
/// constants; checked on PostgreSQL 14.7: `E'x\{3}'` is `x{3}`, `E'\x7b'`, `E'\173'`, `E'\u007b'` and
/// `U&'\007b'` are `{`). Every kind takes `''` as a quote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quoting {
    /// `'...'`: a backslash is an ordinary character (`standard_conforming_strings`, on by default).
    Standard,
    /// `E'...'` or `e'...'`: C-style escapes `\b \f \n \r \t`, octal `\o` to `\ooo`, hex `\xh` and
    /// `\xhh`, `\uXXXX`, `\UXXXXXXXX`; a backslash before any other character (`\'` among them) stands
    /// for that character.
    Escape,
    /// `U&'...'` or `u&'...'`: `\XXXX`, `\+XXXXXX` and `\\` with the default escape character (a
    /// `UESCAPE` clause is not followed).
    Unicode,
}

/// Where a string constant starts at `chars[i]`, if one does: the index of its opening quote and how it
/// treats backslashes. A prefix letter that ends a longer word (`DATE'...'`, a typed literal) is no prefix.
fn string_start(chars: &[char], i: usize) -> Option<(usize, Quoting)> {
    let at = |k: usize| chars.get(k).copied();
    let word_before = i
        .checked_sub(1)
        .and_then(at)
        .is_some_and(|p| p.is_alphanumeric() || p == '_' || p == '$');
    match (at(i)?, at(i + 1), at(i + 2)) {
        ('\'', _, _) => Some((i, Quoting::Standard)),
        ('E' | 'e', Some('\''), _) if !word_before => Some((i + 1, Quoting::Escape)),
        ('U' | 'u', Some('&'), Some('\'')) if !word_before => Some((i + 2, Quoting::Unicode)),
        _ => None,
    }
}

/// Reads the string constant whose opening quote is `chars[open]`: its value and the index after the
/// closing quote. Counts the newlines it spans into `line`.
fn read_string(chars: &[char], open: usize, quoting: Quoting, line: &mut usize) -> (String, usize) {
    let mut text = String::new();
    let mut i = open + 1;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                text.push('\'');
                i += 2;
                continue;
            }
            return (text, i + 1);
        }
        let (value, len) = match (c, quoting) {
            ('\\', Quoting::Escape) => c_escape(&chars[i + 1..]),
            ('\\', Quoting::Unicode) => unicode_escape(&chars[i + 1..]),
            _ => (c, 0),
        };
        *line += chars[i..=i + len].iter().filter(|c| **c == '\n').count();
        text.push(value);
        i += 1 + len;
    }
    (text, i)
}

/// The character an `E'...'` escape stands for, given the text after its backslash, and how many
/// characters of that text it takes.
fn c_escape(rest: &[char]) -> (char, usize) {
    let Some(&first) = rest.first() else {
        return ('\\', 0);
    };
    let simple = match first {
        'b' => Some('\u{8}'),
        'f' => Some('\u{c}'),
        'n' => Some('\n'),
        'r' => Some('\r'),
        't' => Some('\t'),
        _ => None,
    };
    if let Some(value) = simple {
        return (value, 1);
    }
    let coded = match first {
        '0'..='7' => digits(rest, 0, 8, 1, 3),
        'x' => digits(rest, 1, 16, 1, 2),
        'u' => digits(rest, 1, 16, 4, 4),
        'U' => digits(rest, 1, 16, 8, 8),
        _ => None,
    };
    coded.unwrap_or((first, 1))
}

/// The character a `U&'...'` escape stands for, given the text after its backslash, and how many
/// characters of that text it takes. A backslash that starts no escape stands for itself.
fn unicode_escape(rest: &[char]) -> (char, usize) {
    match rest.first() {
        Some('\\') => Some(('\\', 1)),
        Some('+') => digits(rest, 1, 16, 6, 6),
        Some(_) => digits(rest, 0, 16, 4, 4),
        None => None,
    }
    .unwrap_or(('\\', 0))
}

/// Reads `min..=max` digits of `radix` from `rest[skip..]` as one character code: the character (U+FFFD
/// for a code that is none) and the characters taken, counting the `skip` ones; `None` when fewer than
/// `min` digits follow.
fn digits(rest: &[char], skip: usize, radix: u32, min: usize, max: usize) -> Option<(char, usize)> {
    let taken: String = rest
        .iter()
        .skip(skip)
        .take(max)
        .take_while(|c| c.is_digit(radix))
        .collect();
    if taken.len() < min {
        return None;
    }
    let code = u32::from_str_radix(&taken, radix).ok()?;
    Some((
        char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER),
        skip + taken.len(),
    ))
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
    fn escape_and_unicode_strings_are_read_to_their_value() {
        let got = |sql: &str| -> Vec<String> {
            regex_literals(sql).into_iter().map(|l| l.pattern).collect()
        };
        let counts = |sql: &str| -> Vec<Vec<u64>> {
            check_sql(Path::new("f.sql"), sql)
                .into_iter()
                .map(|v| v.counts)
                .collect()
        };
        assert_eq!(counts("a ~ E'x{300}'"), [vec![300]]);
        assert_eq!(counts("a ~* e'x{256}'"), [vec![256]], "lower-case prefix");
        // `\'` does not end an escape string, so the next literal pairs correctly
        let sql = r"a ~ E'it\'s' AND b ~ 'y{999}'";
        assert_eq!(got(sql), ["it's", "y{999}"]);
        let v = check_sql(Path::new("f.sql"), sql);
        assert_eq!(v.len(), 1, "{v:?}");
        assert_eq!(
            (v[0].pattern.as_str(), v[0].counts.clone()),
            ("y{999}", vec![999])
        );
        // a backslash before another character stands for it; `\\` is one backslash, which the regex reads
        assert_eq!(got(r"a ~ E'a\{300}'"), ["a{300}"]);
        assert_eq!(counts(r"a ~ E'a\{300}'"), [vec![300]]);
        assert_eq!(got(r"a ~ E'a\\{300}'"), [r"a\{300}"]);
        assert!(
            counts(r"a ~ E'a\\{300}'").is_empty(),
            "an escaped brace in the regex"
        );
        // coded escapes: octal takes at most three digits, hex at most two
        assert_eq!(
            got(
                r"a ~ E'a\173300}' AND b ~ E'a\x7b300}' AND c ~ E'\u007b\U0000007d\b\f\n\r\t\q\xg'"
            ),
            ["a{300}", "a{300}", "{}\u{8}\u{c}\n\r\tqxg"]
        );
        assert_eq!(got(r"a ~ E'\uD800' AND b ~ E'\u12'"), ["\u{fffd}", "u12"]);
        assert_eq!(
            got(r"a ~ U&'a\007b300}' AND b ~ u&'\+00007b\\it''s\zz'"),
            ["a{300}", r"{\it's\zz"]
        );
        assert_eq!(counts(r"a ~ U&'a\007b300}'"), [vec![300]]);
        // a typed literal whose type ends in `e` is a plain string: its backslash ends nothing early
        assert_eq!(got(r"d <> DATE'2026\' AND b ~ 'y{999}'"), ["y{999}"]);
        // an escaped newline still counts as a line; an unterminated string ends the text
        let lits = regex_literals("a ~ E'x\\\ny' AND\nb ~ 'z'");
        let lines: Vec<usize> = lits.iter().map(|l| l.line).collect();
        assert_eq!(lines, [1, 3]);
        assert_eq!(got(r"a ~ E'open\"), ["open\\"]);
        assert_eq!(got("a ~ U&'\\"), ["\\"]);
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
