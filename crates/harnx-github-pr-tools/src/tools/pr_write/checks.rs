// SPDX-License-Identifier: MIT OR Apache-2.0

//! Argument checks for the write tools, run before any GitHub request.

use super::{invalid_request, MAX_GITHUB_BODY_CHARS};
use crate::tools::{
    fail,
    specs::{MAX_ARTIFACT_BODY_ENCODED_BYTES, MAX_ARTIFACT_NAME_CHARS},
};
use harnx_toolset::ToolInvokeError;
use unicode_general_category::{get_general_category, GeneralCategory};

fn invalid_artifact(message: impl std::fmt::Display) -> ToolInvokeError {
    fail(format!("invalid_artifact_input: {message}"))
}

/// A body GitHub limits to `MAX_GITHUB_BODY_CHARS` characters.
pub(super) fn check_github_body(body: &str) -> Result<(), ToolInvokeError> {
    let chars = body.chars().count();
    if chars > MAX_GITHUB_BODY_CHARS {
        return Err(invalid_request(format!(
            "body is {chars} characters; GitHub accepts at most {MAX_GITHUB_BODY_CHARS}"
        )));
    }
    Ok(())
}

/// What an artifact name may contain: GitHub's documented rule.
pub(super) fn check_artifact_name(name: &str) -> Result<(), ToolInvokeError> {
    use GeneralCategory as C;
    let class = |c: char| match get_general_category(c) {
        C::UppercaseLetter
        | C::LowercaseLetter
        | C::TitlecaseLetter
        | C::ModifierLetter
        | C::OtherLetter
        | C::DecimalNumber
        | C::LetterNumber
        | C::OtherNumber => Some(NameChar::Alphanumeric),
        C::NonspacingMark | C::SpacingMark | C::EnclosingMark => Some(NameChar::Mark),
        _ if matches!(c, ' ' | '.' | '-' | '_') => Some(NameChar::Punctuation),
        _ => None,
    };
    let chars = name.chars().count();
    if chars == 0 || chars > MAX_ARTIFACT_NAME_CHARS {
        return Err(invalid_artifact(format!(
            "name must be 1 to {MAX_ARTIFACT_NAME_CHARS} characters, got {chars}"
        )));
    }
    if let Some(bad) = name.chars().find(|&c| class(c).is_none()) {
        return Err(invalid_artifact(format!(
            "name may contain only letters, digits, combining marks, spaces, '.', '-' and '_', not {bad:?}"
        )));
    }
    let first = name.chars().next().and_then(class);
    let last = name.chars().next_back().and_then(class);
    if first != Some(NameChar::Alphanumeric) {
        return Err(invalid_artifact("name must start with a letter or digit"));
    }
    if last == Some(NameChar::Punctuation) {
        return Err(invalid_artifact(
            "name must end with a letter, digit or combining mark",
        ));
    }
    if name.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid_artifact(
            "name can't be all digits (GitHub reads that as an artifact number)",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NameChar {
    Alphanumeric,
    Mark,
    Punctuation,
}

/// The artifact body: present, no NUL, within the encoded-size cap.
pub(super) fn check_artifact_body(body: &str) -> Result<(), ToolInvokeError> {
    if body.trim().is_empty() {
        return Err(invalid_artifact("body is empty"));
    }
    if body.contains('\0') {
        return Err(invalid_artifact("body contains a NUL character"));
    }
    let encoded = serde_json::to_string(body).map_or(usize::MAX, |encoded| encoded.len());
    if encoded > MAX_ARTIFACT_BODY_ENCODED_BYTES {
        return Err(fail(format!(
            "artifact_too_large: the body is {encoded} bytes JSON-encoded ({} raw); the limit \
             is {MAX_ARTIFACT_BODY_ENCODED_BYTES} bytes JSON-encoded (quotes, backslashes and \
             control characters take two or more bytes each)",
            body.len()
        )));
    }
    Ok(())
}

pub(super) fn check_commit_oid(commit_oid: Option<&str>) -> Result<(), ToolInvokeError> {
    let Some(sha) = commit_oid else {
        return Ok(());
    };
    let hex = sha
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if hex && matches!(sha.len(), 40 | 64) {
        return Ok(());
    }
    Err(invalid_artifact(format!(
        "commit_oid must be a full lowercase commit SHA, got {sha:?}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(result: Result<(), ToolInvokeError>) -> String {
        match result {
            Err(ToolInvokeError::Recoverable(message)) => {
                message.split(':').next().unwrap().to_owned()
            }
            other => panic!("expected a recoverable error, got {other:?}"),
        }
    }

    #[test]
    fn artifact_names_follow_githubs_rule() {
        for good in [
            "Aristarchus review",
            "test-results_v2.1",
            "é",
            "레뷰",
            "e\u{301}",
            "1a",
            "a1",
            "x",
        ] {
            check_artifact_name(good).unwrap_or_else(|e| panic!("{good:?}: {e:?}"));
        }
        let long = "a".repeat(MAX_ARTIFACT_NAME_CHARS + 1);
        for bad in [
            "",
            "123",
            "0",
            long.as_str(),
            "-lead",
            " lead",
            "\u{301}lead",
            "trail.",
            "trail ",
            "a/b",
            "a:b",
            "a\tb",
            "emoji🎉",
        ] {
            assert_eq!(
                code(check_artifact_name(bad)),
                "invalid_artifact_input",
                "{bad:?}"
            );
        }
        check_artifact_name(&"é".repeat(MAX_ARTIFACT_NAME_CHARS)).unwrap();
    }

    #[test]
    fn artifact_bodies_are_measured_json_encoded() {
        assert_eq!(code(check_artifact_body("")), "invalid_artifact_input");
        assert_eq!(code(check_artifact_body(" \n\t")), "invalid_artifact_input");
        assert_eq!(code(check_artifact_body("a\0b")), "invalid_artifact_input");
        // Two bytes encoded per quote: under the raw limit, over the encoded one.
        let quotes = "\"".repeat(MAX_ARTIFACT_BODY_ENCODED_BYTES / 2);
        assert!(quotes.len() < MAX_ARTIFACT_BODY_ENCODED_BYTES);
        assert_eq!(code(check_artifact_body(&quotes)), "artifact_too_large");
        // Exactly at the limit, counting the enclosing quotes.
        let fits = "a".repeat(MAX_ARTIFACT_BODY_ENCODED_BYTES - 2);
        check_artifact_body(&fits).unwrap();
        assert_eq!(
            code(check_artifact_body(&format!("{fits}a"))),
            "artifact_too_large"
        );
    }

    #[test]
    fn commit_oids_are_full_lowercase_shas() {
        check_commit_oid(None).unwrap();
        check_commit_oid(Some(&"a".repeat(40))).unwrap();
        check_commit_oid(Some(&"0".repeat(64))).unwrap();
        for bad in ["abc", "current", &"A".repeat(40), &"g".repeat(40)] {
            assert_eq!(code(check_commit_oid(Some(bad))), "invalid_artifact_input");
        }
    }
}
