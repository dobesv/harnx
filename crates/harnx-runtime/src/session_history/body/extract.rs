//! The text a tool result's body view and its compaction `bytes` handle
//! refer to: what the tool returned for the model, without the YAML log
//! wrapper, the MCP envelope or anything shown only to the user.

use fancy_regex::Regex;
use harnx_core::session::ToolOutput;
use serde_json::Value;
use std::borrow::Cow;
use std::sync::LazyLock;

static DATA_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:data):([^;,\s]*)(?:;[^;,\s]*)*;(?i:base64),([A-Za-z0-9+/_-]*={0,2})").unwrap()
});

/// Replace every base64 `data:` URL with a marker giving its MIME type and
/// decoded size. Counts the payload without decoding or allocating it.
/// Sanitize before taking excerpts: a tail slice alone no longer has a
/// `data:` prefix.
pub(crate) fn strip_data_urls(text: &str) -> Cow<'_, str> {
    DATA_URL.replace_all(text, |captures: &fancy_regex::Captures<'_, str>| {
        let mime = if captures[1].is_empty() {
            "text/plain"
        } else {
            &captures[1]
        };
        let bytes = captures[2].trim_end_matches('=').len() * 3 / 4;
        format!("[{mime} data: {bytes} bytes]")
    })
}

/// The body of one tool result, as the history tool's body view numbers it
/// and the compaction transcript sizes it.
///
/// 1. The `content` blocks the model saw (audience absent or including
///    `"assistant"`), text as is and any other block as a one-line marker,
///    joined with newlines, when at least one of them is text.
/// 2. Otherwise `structuredContent`, pretty-printed.
/// 3. Otherwise the output itself: a JSON string as is, or any value that
///    isn't an MCP envelope (no `content` array) pretty-printed.
/// 4. Otherwise the markers from step 1, possibly an empty body.
///
/// JSON fallbacks have base64 `data:` URLs replaced by size markers.
/// `markdown`, `user_surfaces` and `_meta` are never part of the body.
pub(crate) fn tool_result_body(result: &ToolOutput) -> String {
    let output = &result.output;
    let (parts, has_text) = assistant_parts(output);
    if has_text {
        return parts.join("\n");
    }
    if let Some(structured) = output.get("structuredContent").filter(|v| !v.is_null()) {
        return pretty(structured);
    }
    match output {
        Value::Null => parts.join("\n"),
        Value::String(text) => text.clone(),
        _ if !output.get("content").is_some_and(Value::is_array) => {
            let mut output = output.clone();
            if let Some(object) = output.as_object_mut() {
                object.remove("_meta");
                if object.is_empty() {
                    return String::new();
                }
            }
            pretty(&output)
        }
        _ => parts.join("\n"),
    }
}

/// The model-visible `content` blocks: text, or a marker for anything else,
/// and whether any of them was text.
fn assistant_parts(output: &Value) -> (Vec<String>, bool) {
    let Some(content) = output.get("content").and_then(Value::as_array) else {
        return (Vec::new(), false);
    };
    let mut has_text = false;
    let parts = content
        .iter()
        .filter(|item| assistant_visible(item))
        .map(|item| match item.get("text").and_then(Value::as_str) {
            Some(text) => {
                has_text = true;
                text.to_string()
            }
            None => block_marker(item),
        })
        .collect();
    (parts, has_text)
}

/// The audience filter of `harnx_core::tool::extract_assistant_text`: a block
/// is the model's unless its audience is a list without `"assistant"`.
fn assistant_visible(item: &Value) -> bool {
    item.pointer("/annotations/audience")
        .and_then(Value::as_array)
        .is_none_or(|audience| audience.iter().any(|a| a.as_str() == Some("assistant")))
}

/// One line standing in for a non-text block, e.g. `[image block omitted]`.
fn block_marker(item: &Value) -> String {
    let kind = item
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    match item.get("uri").and_then(Value::as_str) {
        Some(uri) => format!("[{kind} block omitted: {uri}]"),
        None => format!("[{kind} block omitted]"),
    }
}

fn pretty(value: &Value) -> String {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    strip_data_urls(&text).into_owned()
}
