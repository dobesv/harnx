//! Known binary fields and whole-value inline image URIs.

use serde_json::{Map, Value};

use super::super::omitted_placeholder;

const DATA_PREFIX: &str = "data:";
const IMAGE_PREFIX: &str = "image/";

/// MIME type and payload of a whole `data:` URI, without decoding.
pub fn split_data_uri(url: &str) -> Option<(Option<&str>, &str)> {
    if !url
        .get(..DATA_PREFIX.len())?
        .eq_ignore_ascii_case(DATA_PREFIX)
    {
        return None;
    }
    let (meta, payload) = url[DATA_PREFIX.len()..].split_once(',')?;
    let mime = meta.split(';').next().filter(|mime| !mime.is_empty());
    Some((mime, payload))
}

/// Replace known media recursively in structured values. Strings aren't
/// searched for URI substrings or parsed as JSON, and keys never change.
// qual:allow(iosp) — Recursive traversal keeps media recognition next to its in-place replacement.
pub(super) fn replace_binary(value: &mut Value) -> bool {
    match value {
        Value::String(text) => {
            let Some((Some(mime), payload)) = split_data_uri(text) else {
                return false;
            };
            if !mime
                .get(..IMAGE_PREFIX.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(IMAGE_PREFIX))
            {
                return false;
            }
            // Untyped leaves must be whole URIs, not prose starting with a MIME example.
            if text.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
                return false;
            }
            *text = omitted_placeholder(payload.len());
            true
        }
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |changed, item| replace_binary(item) | changed),
        Value::Object(map) => replace_fields(map),
        _ => false,
    }
}

// qual:allow(iosp) — Field context determines whether to replace a payload or recurse into it.
fn replace_fields(map: &mut Map<String, Value>) -> bool {
    let media = matches!(
        map.get("type").and_then(Value::as_str),
        Some("image" | "audio")
    );
    let encoded = map
        .get("encoding")
        .or_else(|| map.get("content_encoding"))
        .and_then(Value::as_str)
        .is_some_and(|encoding| encoding.eq_ignore_ascii_case("base64"));
    let mut changed = false;
    for (key, value) in map {
        if matches!(key.as_str(), "blob" | "base64")
            || (key == "data" && media)
            || (matches!(key.as_str(), "content" | "data") && encoded)
        {
            if let Value::String(payload) = value {
                *payload = omitted_placeholder(payload.len());
                changed = true;
                continue;
            }
        }
        changed |= replace_binary(value);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inline_images_are_placeholders_but_remote_urls_stay_intact() {
        let mut value = json!([
            "DATA:image/png;base64,QUJD",
            "data:,ordinary literal",
            "data:text/plain;base64,QUJD",
            "data:image/png is the type, see attached",
            "data:image/png;base64,QUJD followed by prose",
            "data:image/png;base64,QUJD\n",
            "data:image/png;base64,QUJD\u{0}",
            "https://x/?u=data:image/png;base64,QUJD",
            "see data:image/png;base64,QUJD"
        ]);
        assert!(replace_binary(&mut value));
        assert_eq!(
            value,
            json!([
                "[omitted 4 bytes]",
                "data:,ordinary literal",
                "data:text/plain;base64,QUJD",
                "data:image/png is the type, see attached",
                "data:image/png;base64,QUJD followed by prose",
                "data:image/png;base64,QUJD\n",
                "data:image/png;base64,QUJD\u{0}",
                "https://x/?u=data:image/png;base64,QUJD",
                "see data:image/png;base64,QUJD"
            ])
        );
    }
}
