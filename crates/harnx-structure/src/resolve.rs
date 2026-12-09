//! Shared format resolution. Overflow previews and structural reads must agree
//! on a format, or IDs and paths shown in a preview would not resolve on readback.
use crate::{segments, Format, MAX_SOURCE_BYTES};
use std::path::Path;

/// Explicit format evidence a caller has besides the content itself.
///
/// Precedence is `language`, then `mime`, then `path`. Generic text MIME types
/// (`text/plain`, unknown `text/*`) and unknown extensions are not evidence;
/// content detection decides for them.
#[derive(Clone, Copy, Debug, Default)]
pub struct FormatHint<'a> {
    /// A language name such as `json`, `ndjson`, `mixed` (see [`named_format`]).
    pub language: Option<&'a str>,
    /// The stored or declared MIME type (parameters such as `charset` are ignored).
    pub mime: Option<&'a str>,
    /// A file path whose extension may identify the format.
    pub path: Option<&'a Path>,
}

/// Resolve the structural format of `source`.
///
/// An explicit hint wins. Otherwise [`detect`] runs in this order: strict JSON,
/// YAML, Markdown, NDJSON, then mixed prose with line-start JSON values.
/// `Ok(None)` means nothing identified a supported structure. An unknown
/// `language` name is an error rather than a silent fallback.
pub fn resolve_format(hint: &FormatHint<'_>, source: &str) -> Result<Option<Format>, String> {
    if let Some(name) = hint.language {
        return named_format(name).map(Some).ok_or_else(|| {
            "Unsupported language; use markdown, rust, typescript, tsx, python, json, yaml, ndjson or mixed".to_string()
        });
    }
    if let Some(format) = hint.mime.and_then(mime_format) {
        return Ok(Some(format));
    }
    if let Some(format) = hint.path.and_then(|path| Format::for_path(path).ok()) {
        return Ok(Some(format));
    }
    Ok(detect(source))
}

/// Map a MIME type to a format. Generic text types return `None`.
pub fn mime_format(mime: &str) -> Option<Format> {
    let base = mime.split(';').next()?.trim().to_ascii_lowercase();
    match base.as_str() {
        "text/markdown" | "text/x-markdown" => Some(Format::Markdown),
        "application/json" | "text/json" => Some(Format::Json),
        "application/yaml" | "application/x-yaml" | "text/yaml" | "text/x-yaml" => {
            Some(Format::Yaml)
        }
        "application/x-ndjson"
        | "application/ndjson"
        | "application/jsonl"
        | "application/x-jsonlines" => Some(Format::Ndjson),
        "text/rust" | "text/x-rust" | "application/x-rust" => Some(Format::Rust),
        "text/typescript" | "application/typescript" | "text/x-typescript" => {
            Some(Format::TypeScript)
        }
        "text/tsx" => Some(Format::Tsx),
        "text/x-python" | "text/python" | "application/x-python" => Some(Format::Python),
        _ => None,
    }
}

/// Map a `language` argument to a format (case-insensitive).
pub fn named_format(name: &str) -> Option<Format> {
    match name.to_ascii_lowercase().as_str() {
        "markdown" => Some(Format::Markdown),
        "rust" => Some(Format::Rust),
        "typescript" => Some(Format::TypeScript),
        "tsx" => Some(Format::Tsx),
        "python" => Some(Format::Python),
        "json" => Some(Format::Json),
        "yaml" => Some(Format::Yaml),
        "ndjson" | "jsonl" => Some(Format::Ndjson),
        "mixed" => Some(Format::Mixed),
        _ => None,
    }
}

/// Content check given the trimmed text and the original source.
type Check = fn(&str, &str) -> bool;

/// Conservative content detection when extension/MIME/language is unavailable.
/// In particular, a successful YAML scalar parse is not evidence of YAML, and
/// a line such as `[INFO] started` is not JSON.
pub fn detect(source: &str) -> Option<Format> {
    if source.len() > MAX_SOURCE_BYTES {
        return None;
    }
    let text = source.trim_start();
    // Ordered from strictest to loosest evidence.
    let checks: &[(Check, Format)] = &[
        (|text, source| strict_json(text, source), Format::Json),
        (|text, _| frontmatter_markdown(text), Format::Markdown),
        (|text, _| marked_yaml(text), Format::Yaml),
        (|text, _| heading_markdown(text), Format::Markdown),
        (|_, source| segments::is_ndjson(source), Format::Ndjson),
        (
            |_, source| segments::has_json_segment(source),
            Format::Mixed,
        ),
    ];
    checks
        .iter()
        .find(|(check, _)| check(text, source))
        .map(|(_, format)| *format)
}

fn strict_json(text: &str, source: &str) -> bool {
    text.starts_with(['{', '[']) && serde_json::from_str::<serde::de::IgnoredAny>(source).is_ok()
}

/// An explicit document marker followed by at least two top-level mappings.
fn marked_yaml(text: &str) -> bool {
    (text.starts_with("---\n") || text.starts_with("---\r\n"))
        && text
            .lines()
            .filter(|line| {
                !line.starts_with(char::is_whitespace) && line.split_once(": ").is_some()
            })
            .take(2)
            .count()
            >= 2
}

fn heading_markdown(text: &str) -> bool {
    text.lines().next().is_some_and(is_heading)
        && text.lines().filter(|line| is_heading(line)).take(2).count() >= 2
}

fn frontmatter_markdown(text: &str) -> bool {
    let mut lines = text.lines();
    if lines.next() != Some("---") {
        return false;
    }
    if !lines.by_ref().any(|line| line == "---") {
        return false;
    }
    if lines.clone().any(|line| {
        line == "---" || (!line.starts_with(char::is_whitespace) && line.contains(": "))
    }) {
        return false;
    }
    lines
        .find(|line| !line.trim().is_empty())
        .is_some_and(is_heading)
        && lines.any(is_heading)
}

/// An ATX heading line (`#` to `######` followed by a space or tab).
pub(crate) fn is_heading(line: &str) -> bool {
    const MAX_ATX_DEPTH: usize = 6;
    let hashes = line.bytes().take_while(|byte| *byte == b'#').count();
    (1..=MAX_ATX_DEPTH).contains(&hashes)
        && line
            .as_bytes()
            .get(hashes)
            .is_some_and(|byte| b" \t".contains(byte))
}
