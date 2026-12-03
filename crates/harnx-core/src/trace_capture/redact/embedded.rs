//! Tool values held as a string of JSON, as some providers return arguments.

use serde_json::Value;

use super::super::{omitted_placeholder, serialized_len};
use super::binary::replace_binary;
use super::unique_keys::has_unique_keys;
use super::{strip_hidden, Redacted, View};

/// What a string value holds when it looks like JSON.
pub(super) enum Embedded {
    /// A JSON object or array.
    Json(Value),
    /// A JSON object or array that repeats a key in some object, which a
    /// parsed [`Value`] can't represent. The parse keeps one value per key;
    /// it serves only to size the placeholder.
    Ambiguous(Value),
}

/// The JSON object or array a string value holds, if it holds one.
pub(super) fn embedded_json(value: &Value) -> Option<Embedded> {
    let Value::String(text) = value else {
        return None;
    };
    parse_embedded(text)
}

/// The JSON object or array `text` holds, if it holds one.
pub(super) fn parse_embedded(text: &str) -> Option<Embedded> {
    if !matches!(text.trim_start().as_bytes().first(), Some(b'{' | b'[')) {
        return None;
    }
    let parsed = serde_json::from_str::<Value>(text)
        .ok()
        .filter(|parsed| parsed.is_object() || parsed.is_array())?;
    if !has_unique_keys(text) {
        return Some(Embedded::Ambiguous(parsed));
    }
    Some(Embedded::Json(parsed))
}

/// The placeholder for a JSON string with a duplicate key, which is
/// replaced whole. Its size leaves out blocks `view` hides when the parse
/// finds any; the duplicate value serde dropped can't be measured then, so
/// the size is a lower bound rather than one that counts hidden content.
pub(super) fn redact_ambiguous_json(original: &Value, parsed: Value, view: View) -> Redacted {
    let mut stripped = parsed.clone();
    strip_hidden(&mut stripped, view);
    let (length, original_bytes) = if stripped == parsed {
        let text = original.as_str().unwrap_or_default();
        (text.len(), serialized_len(original))
    } else {
        let text = stripped.to_string();
        (text.len(), serialized_len(&Value::String(text)))
    };
    Redacted {
        value: Value::String(omitted_placeholder(length)),
        original_bytes,
    }
}

/// Redact `parsed`, the JSON that the string `original` holds. The string is
/// kept as written when the parsed value has nothing to remove or replace.
/// Its text is never searched for `data:` URIs: every URI in it is in one
/// of the parsed strings or keys, which [`replace_binary`] searches without
/// the JSON quoting around them.
pub(super) fn redact_embedded_json(original: &Value, parsed: Value, view: View) -> Redacted {
    let mut stripped = parsed.clone();
    strip_hidden(&mut stripped, view);
    let original_bytes = embedded_len(original, &parsed, &stripped);
    let mut redacted = stripped;
    replace_binary(&mut redacted);
    Redacted {
        value: kept_or_serialized(original, &parsed, redacted),
        original_bytes,
    }
}

/// The size to report for `original`: as written, or as `stripped` once
/// hidden blocks were removed from `parsed`.
fn embedded_len(original: &Value, parsed: &Value, stripped: &Value) -> usize {
    if stripped == parsed {
        serialized_len(original)
    } else {
        serialized_len(&stripped.to_string())
    }
}

/// `original` as written if redacting `parsed` changed nothing, else
/// `redacted` serialized into a string again.
fn kept_or_serialized(original: &Value, parsed: &Value, redacted: Value) -> Value {
    if &redacted == parsed {
        original.clone()
    } else {
        Value::String(redacted.to_string())
    }
}
