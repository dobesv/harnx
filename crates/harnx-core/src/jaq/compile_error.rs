//! Readable text for the errors jaq returns when a filter doesn't compile.
//!
//! jaq reports the piece of source each problem is about, not a position, and
//! its `Debug` output repeats the whole filter. These functions work out the
//! line and column from that piece and quote only the source around it.

use jaq_core::compile::{self, Undefined};
use jaq_core::load::{self, lex, parse};

/// Problems spelled out before the rest are only counted.
const MAX_PROBLEMS: usize = 3;
/// Characters of the offending line quoted on each side of the problem.
const EXCERPT_RADIUS: usize = 30;
/// Characters quoted of a token, which can be a whole bracketed block.
const MAX_FOUND: usize = 30;

/// Describe the errors from lexing, parsing and loading imports.
pub(super) fn describe_load_errors(errors: &load::Errors<&str, ()>) -> String {
    join_problems(errors.iter().flat_map(|(file, error)| {
        let source = Source(file.code);
        match error {
            load::Error::Io(imports) => imports
                .iter()
                .map(|(path, reason)| {
                    let problem = format!("cannot import {path:?} ({reason})");
                    source.locate(&problem, path)
                })
                .collect::<Vec<_>>(),
            load::Error::Lex(problems) => problems.iter().map(|p| source.lex_problem(p)).collect(),
            load::Error::Parse(problems) => {
                problems.iter().map(|p| source.parse_problem(p)).collect()
            }
        }
    }))
}

/// Describe names the filter uses without defining them.
pub(super) fn describe_compile_errors(errors: &compile::Errors<&str, ()>) -> String {
    join_problems(errors.iter().flat_map(|(file, undefined)| {
        let source = Source(file.code);
        undefined.iter().map(move |(name, kind)| {
            let problem = match kind {
                Undefined::Filter(arity) => format!("undefined filter `{name}/{arity}`"),
                other => format!("undefined {} `{name}`", other.as_str()),
            };
            source.locate(&problem, name)
        })
    }))
}

fn join_problems(problems: impl Iterator<Item = String>) -> String {
    let mut problems: Vec<String> = problems.collect();
    let hidden = problems.len().saturating_sub(MAX_PROBLEMS);
    problems.truncate(MAX_PROBLEMS);
    if problems.is_empty() {
        return "invalid filter".to_string();
    }
    let mut text = problems.join("; ");
    if hidden > 0 {
        text.push_str(&format!("; and {hidden} more"));
    }
    text
}

/// The filter text that jaq's errors borrow from.
#[derive(Clone, Copy)]
struct Source<'a>(&'a str);

impl Source<'_> {
    fn lex_problem(&self, (expected, rest): &lex::Error<&str>) -> String {
        // `rest` is everything the lexer had left, so only its first
        // character is the one it stopped at.
        let found = describe_found(rest.chars().next().map(String::from).as_deref());
        let expected = match expected {
            // `Expect::as_str` panics on a delimiter it doesn't know.
            lex::Expect::Delim(open) => match self.position(open) {
                Some(Position { line, column, .. }) => {
                    format!("a match for the `{open}` at line {line}, column {column}")
                }
                None => format!("a match for `{open}`"),
            },
            other => other.as_str().to_string(),
        };
        self.locate(&format!("expected {expected}, found {found}"), rest)
    }

    fn parse_problem(&self, (expected, token): &parse::Error<&str>) -> String {
        let expected = match expected {
            parse::Expect::Just(symbol) => format!("`{symbol}`"),
            other => other.as_str().to_string(),
        };
        let found = describe_found(Some(token).filter(|token| !token.is_empty()).copied());
        self.locate(&format!("expected {expected}, found {found}"), token)
    }

    /// `problem` followed by where `part` is, when it is part of the source.
    fn locate(&self, problem: &str, part: &str) -> String {
        match self.position(part) {
            Some(Position {
                line,
                column,
                excerpt,
            }) => format!("{problem} at line {line}, column {column}, near `{excerpt}`"),
            None => problem.to_string(),
        }
    }

    fn position(&self, part: &str) -> Option<Position> {
        let offset = (part.as_ptr() as usize).checked_sub(self.0.as_ptr() as usize)?;
        // The end of a filter written as a YAML block is an empty line, so
        // point just past the last character instead.
        let offset = if offset <= self.0.len() {
            offset.min(self.0.trim_end().len())
        } else {
            return None;
        };
        let (before, after) = (self.0.get(..offset)?, self.0.get(offset..)?);
        let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
        let before_on_line = &before[line_start..];
        Some(Position {
            line: before.matches('\n').count() + 1,
            column: before_on_line.chars().count() + 1,
            excerpt: excerpt(before_on_line, after.lines().next().unwrap_or_default()),
        })
    }
}

/// One-based, with columns counted in characters.
struct Position {
    line: usize,
    column: usize,
    excerpt: String,
}

fn excerpt(before: &str, after: &str) -> String {
    let before = before.trim_start();
    let skipped = before.chars().count().saturating_sub(EXCERPT_RADIUS);
    let head: String = before.chars().skip(skipped).collect();
    let ellipsis = if skipped > 0 { "…" } else { "" };
    format!("{ellipsis}{head}{}", shorten(after, EXCERPT_RADIUS))
}

fn describe_found(found: Option<&str>) -> String {
    match found {
        Some(token) if token.trim().is_empty() => "whitespace".to_string(),
        Some(token) => {
            let first_line = token.lines().next().unwrap_or_default();
            format!("`{}`", shorten(first_line, MAX_FOUND))
        }
        None => "the end of the filter".to_string(),
    }
}

/// The first `limit` characters of `text`, marked when that cuts it.
fn shorten(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.trim_end().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use crate::jaq::eval_filter_checked;
    use serde_json::Value;

    fn compile_error(expression: &str) -> String {
        eval_filter_checked(expression, Value::Null).expect_err("the filter must not compile")
    }

    #[track_caller]
    fn assert_error(expression: &str, tokens: &[&str]) {
        let error = compile_error(expression);
        for token in tokens {
            assert!(error.contains(token), "{expression:?}: {token:?}: {error}");
        }
    }

    #[test]
    fn unescaped_quotes_in_a_string_point_at_the_line_and_column() {
        let expression = r#"if (.name == "bash") then
  .hooks.entries += [{ "command": "hook-server --event PreToolUse --matcher "bash_exec|bash_spawn" --persistent -- creds --profile dev"}]
end
"#;
        let error = compile_error(expression);

        let line = expression.lines().nth(1).unwrap();
        let column = line.find("bash_exec").unwrap() + 1;
        for token in [
            "expected comma or right brace",
            "found `bash_exec`",
            &format!("line 2, column {column}"),
            r#"--matcher "bash_exec|bash_spawn""#,
        ] {
            assert!(error.contains(token), "{token:?}: {error}");
        }
        for unrelated in ["if (.name", "--profile dev", "CommaOrRBrace"] {
            assert!(!error.contains(unrelated), "{unrelated:?}: {error}");
        }
    }

    #[test]
    fn parse_errors_name_the_expected_and_found_tokens() {
        assert_error("if . then 1", &["else or end", "end of the filter"]);
        assert_error("if .\n1 end", &["`then`", "found `1`", "line 2, column 1"]);
        assert_error(". as", &["expected pattern", "line 1, column 5"]);
        assert_error(".a = \n\n", &["expected term", "line 1, column 5"]);
        assert_error(". )", &["found `)`", "line 1, column 3"]);
    }

    #[test]
    fn lex_errors_name_the_character_and_the_open_delimiter() {
        assert_error(
            ".a = \"open",
            &[
                "match for the `\"` at line 1, column 6",
                "end of the filter",
            ],
        );
        assert_error("{a: 1", &["match for the `{` at line 1, column 1"]);
        assert_error("(1]", &["match for the `(`", "found `]`"]);
        assert_error(r#""\d""#, &["string escape sequence", "found `d`"]);
        assert_error(r#""\ux""#, &["hexadecimal", "found `x`"]);
        assert_error("1.", &["expected digit"]);
        assert_error(
            "$ x",
            &[
                "expected identifier",
                "found whitespace",
                "line 1, column 2",
            ],
        );
        assert_error(". &", &["expected token", "found `&`", "line 1, column 3"]);
    }

    #[test]
    fn undefined_names_are_located() {
        assert_error(
            ".a |\nnope(1)",
            &["undefined filter `nope/1`", "line 2, column 1"],
        );
        assert_error("$who", &["undefined variable `$who`", "line 1, column 1"]);
        assert_error("break $out", &["undefined label `$out`"]);
        assert_error("m::f", &["undefined module `m`"]);
    }

    #[test]
    fn imports_say_modules_are_not_supported() {
        assert_error(
            r#"import "lib" as lib; ."#,
            &["cannot import \"lib\"", "not supported", "line 1, column"],
        );
    }

    #[test]
    fn long_lists_of_problems_are_cut() {
        let error = compile_error("a1, a2, a3, a4, a5");
        assert!(error.contains("`a3/0`"), "{error}");
        assert!(!error.contains("`a4/0`"), "{error}");
        assert!(error.contains("2 more"), "{error}");
    }

    #[test]
    fn columns_count_characters_and_long_lines_are_cut_between_them() {
        let padding = "é".repeat(200);
        let expression = format!("\"{padding}\" | nope | \"{padding}\"");
        let error = compile_error(&expression);
        assert!(error.contains("line 1, column 206"), "{error}");
        assert!(error.chars().count() < 200, "{error}");
    }
}
