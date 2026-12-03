//! Remove inline media from the summarizer's view of tool values and text,
//! not from stored tool results.
//!
//! Values and text go through the trace redactor's walk
//! ([`harnx_core::trace_capture::walk_data_uris`]) with the summarizer's own
//! rules. A value's strings and keys are searched for `data:` URLs; a
//! string (or text) that parses as a JSON object or array is searched through its parsed strings and keys instead
//! of its serialized text. Text that doesn't parse, including JSON that is
//! malformed, is searched as plain text by [`strip_data_urls`]. The rules
//! differ from the trace redactor's in what they put in place of the data:
//!
//! - A URL becomes `[<mime> data: N bytes]` rather than keeping its
//!   metadata with an `[omitted N bytes]` payload, so the summarizer can
//!   still tell an image from a PDF.
//! - Only MCP `image`/`audio` `data` fields are replaced whole. `blob`,
//!   `base64` and `encoding: base64` fields reach the summarizer as the
//!   model saw them.
//! - JSON in a string that repeats a key is sent as its parsed, sanitized
//!   value (the last value of each key) instead of being dropped: the
//!   summarizer loses the earlier duplicate, never sees a payload, and keeps
//!   the rest of the content to summarize.

use std::borrow::Cow;

use harnx_core::trace_capture::{
    contains_data_scheme, find_data_uris, is_mime_token, walk_data_uri_text, walk_data_uris,
    DataUriRules,
};
use serde_json::{Map, Value};

/// Base64 encodes each group of 3 bytes as 4 symbols.
const BASE64_GROUP_BYTES: usize = 3;
const BASE64_GROUP_SYMBOLS: usize = 4;

/// `output` serialized for the summarizer, with inline media replaced.
pub(super) fn sanitized_json(output: &Value) -> String {
    let serialized = serde_json::to_string(output).unwrap_or_default();
    if !may_hold_media(&serialized) {
        return serialized;
    }
    let mut sanitized = output.clone();
    if !walk_data_uris(&mut sanitized, &Summarizer) {
        return serialized;
    }
    serde_json::to_string(&sanitized).unwrap_or_default()
}

/// Whether the compact JSON `serialized` could hold something the walk
/// replaces: a `data:` URL (serializing escapes neither letter nor `:`) or
/// an MCP `image`/`audio` block. Saves copying a value that has neither.
fn may_hold_media(serialized: &str) -> bool {
    contains_data_scheme(serialized)
        || serialized.contains(r#""type":"image""#)
        || serialized.contains(r#""type":"audio""#)
}

/// `text` with its `data:` URLs replaced (see [`strip_data_urls`]). Text
/// holding a JSON object or array is sanitized through its parsed strings
/// and keys, then serialized again if anything in it changed.
pub(super) fn sanitize_text(text: &str) -> Cow<'_, str> {
    walk_data_uri_text(text, &Summarizer)
}

/// Replace each `data:` URL (see [`find_data_uris`]) with
/// `[<mime> data: N bytes]`. Counts bytes without allocating or decoding a
/// potentially huge payload. Sanitize before taking excerpts: a tail slice
/// alone no longer has a `data:` prefix. This scans `text` as text; JSON
/// goes through [`sanitize_text`] or [`sanitized_json`], which call this on
/// each string separately.
pub(super) fn strip_data_urls(text: &str) -> Cow<'_, str> {
    if !contains_data_scheme(text) {
        return Cow::Borrowed(text);
    }
    let uris = find_data_uris(text);
    if uris.is_empty() {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for uri in uris {
        out.push_str(&text[copied..uri.range.start]);
        let mime = if uri.mime_type.is_empty() {
            "text/plain"
        } else {
            uri.mime_type.as_str()
        };
        let bytes = payload_bytes(&text[uri.payload], uri.base64);
        out.push_str(&format!("[{mime} data: {bytes} bytes]"));
        copied = uri.range.end;
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

/// The size a payload stands for, from its text as written: the decoded
/// size of base64, otherwise its length. Percent escapes are not decoded, so
/// each counts as three symbols.
fn payload_bytes(payload: &str, base64: bool) -> usize {
    if !base64 {
        return payload.len();
    }
    let symbols = payload.len() - payload.matches('=').count();
    symbols * BASE64_GROUP_BYTES / BASE64_GROUP_SYMBOLS
}

/// The summarizer's rules for the shared walk; see the module docs.
struct Summarizer;

impl DataUriRules for Summarizer {
    fn text<'a>(&self, text: &'a str) -> Cow<'a, str> {
        strip_data_urls(text)
    }

    fn fields(&self, map: &mut Map<String, Value>) -> bool {
        let Some(marker) = media_data_marker(map) else {
            return false;
        };
        map.insert("data".to_owned(), Value::String(marker));
        true
    }

    fn ambiguous(&self, _text: &str, mut parsed: Value) -> String {
        walk_data_uris(&mut parsed, self);
        parsed.to_string()
    }
}

/// `[<mime> data: N bytes]` for the `data` of an MCP `image` or `audio`
/// block. The block's `mimeType` is untrusted text: it is shown only when
/// it is a plain MIME token, otherwise the block's type stands in for it.
fn media_data_marker(object: &Map<String, Value>) -> Option<String> {
    let kind = object.get("type")?.as_str()?;
    if !matches!(kind, "image" | "audio") {
        return None;
    }
    let data = object.get("data")?.as_str()?;
    let bytes = decoded_base64_bytes(data)?;
    let mime = object
        .get("mimeType")
        .or_else(|| object.get("mime_type"))
        .and_then(Value::as_str)
        .filter(|mime| is_mime_token(mime))
        .unwrap_or(kind);
    Some(format!("[{mime} data: {bytes} bytes]"))
}

fn decoded_base64_bytes(data: &str) -> Option<usize> {
    let mut length = 0;
    for byte in data.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' | b'-' | b'_' => length += 1,
            b'=' | b' ' | b'\t' | b'\r' | b'\n' => {}
            // Already-redacted placeholders and external references stay readable.
            _ => return None,
        }
    }
    Some(length / 4 * 3 + length % 4 * 3 / 4)
}
