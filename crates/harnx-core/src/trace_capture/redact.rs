//! Storage-focused placeholders for known binary fields, not secret scanning.
//!
//! Ordinary text, object keys, URLs and JSON held inside strings stay unchanged.
//! Only root string-form tool arguments are parsed, to recognize media fields.

mod audience;
mod binary;

use serde_json::Value;

use audience::is_user_only_block;
use binary::replace_binary;
pub use binary::split_data_uri;

use super::serialized_len;

/// A projected value and its serialized size before binary placeholders.
#[derive(Debug, Clone, PartialEq)]
pub struct Redacted {
    pub value: Value,
    pub original_bytes: usize,
}

/// Prepare an actual tool result for its execution span. UI handling is
/// restricted to top-level `content` and `user_surfaces`, never nested lookalikes.
pub fn redact_tool_value(value: &Value) -> Redacted {
    let mut value = value.clone();
    if let Some(map) = value.as_object_mut() {
        map.remove("user_surfaces");
        if let Some(Value::Array(content)) = map.get_mut("content") {
            content.retain(|block| !is_user_only_block(block));
        }
    }
    project(value)
}

/// Prepare structured model-visible content. Visibility is already resolved
/// by runtime materialization; keep summaries and nested values as received.
pub fn redact_model_value(value: &Value) -> Redacted {
    project(value.clone())
}

/// Prepare issued arguments, including providers' root JSON-string form.
/// Never interpret JSON inside a nested string or apply result UI rules here.
// qual:allow(iosp) — Parse only root arguments and reserialize only when binary fields changed.
pub fn redact_tool_arguments(value: &Value) -> Redacted {
    if let Value::String(text) = value {
        if !matches!(text.trim_start().as_bytes().first(), Some(b'{' | b'[')) {
            return redact_model_value(value);
        }
        if let Ok(mut parsed @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str(text) {
            if replace_binary(&mut parsed) {
                return Redacted {
                    value: Value::String(parsed.to_string()),
                    original_bytes: serialized_len(value),
                };
            }
        }
    }
    redact_model_value(value)
}

/// Size of actual result content, excluding execution-view UI carriage.
pub fn visible_len(value: &Value) -> usize {
    redact_tool_value(value).original_bytes
}

fn project(mut value: Value) -> Redacted {
    let original_bytes = serialized_len(&value);
    replace_binary(&mut value);
    Redacted {
        value,
        original_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn known_binary_fields_have_original_byte_counts() {
        let value = json!({"encoding": "base64", "content": "A".repeat(100_000),
            "parts": [{"type": "image", "data": "QUJD"}, {"blob": "AAAA"},
                {"base64": "BBBB"}, {"type": "text", "data": "kept"},
                {"type": "audio", "data": "QVVESU8="},
                {"content_encoding": "base64", "data": "RU5DT0RFRA=="}]});
        let shown = redact_model_value(&value);
        assert_eq!(shown.original_bytes, serialized_len(&value));
        assert_eq!(shown.value["content"], "[omitted 100000 bytes]");
        assert_eq!(shown.value["parts"][0]["data"], "[omitted 4 bytes]");
        assert_eq!(shown.value["parts"][1]["blob"], "[omitted 4 bytes]");
        assert_eq!(shown.value["parts"][2]["base64"], "[omitted 4 bytes]");
        assert_eq!(shown.value["parts"][3]["data"], "kept");
        assert_eq!(shown.value["parts"][4]["data"], "[omitted 8 bytes]");
        assert_eq!(shown.value["parts"][5]["data"], "[omitted 12 bytes]");
    }

    #[test]
    fn ordinary_text_keys_urls_and_nested_json_stay_as_written() {
        let value = json!({"data:,key": "see data:image/png;base64,QUJD in prose",
            "url": "https://example.com/?image=data:image/png;base64,QUJD#data:,x",
            "text": "{ \"blob\": \"AAAA\" }", "duplicate": "{\"k\":1,\"k\":2}",
            "content": "hello", "encoding": "utf-8"});
        assert_eq!(redact_model_value(&value).value, value);
        assert_eq!(redact_tool_arguments(&value).value, value);
    }

    #[test]
    fn only_root_argument_json_is_interpreted_for_media() {
        let value = Value::String("{ \"blob\": \"AAAA\" }".into());
        assert_eq!(redact_model_value(&value).value, value);
        assert_eq!(redact_tool_value(&value).value, value);
        let shown = redact_tool_arguments(&value);
        assert_eq!(shown.original_bytes, serialized_len(&value));
        let parsed: Value = serde_json::from_str(shown.value.as_str().unwrap()).unwrap();
        assert_eq!(parsed["blob"], "[omitted 4 bytes]");
        let plain = json!("{ \"url\": \"data:,sample\" }");
        assert_eq!(redact_tool_arguments(&plain).value, plain);
    }

    #[test]
    fn ui_filtering_only_applies_to_actual_result_carriage() {
        let block =
            json!({"type": "text", "text": "summary", "annotations": {"audience": ["user"]}});
        let value = json!({"content": [block], "nested": {"content": [block]},
            "text": json!({"content": [block]}).to_string(), "user_surfaces": ["surface"]});
        assert_eq!(redact_tool_arguments(&value).value, value);
        assert_eq!(redact_model_value(&value).value, value);
        let shown = redact_tool_value(&value);
        assert_eq!(shown.value["content"], json!([]));
        assert_eq!(shown.value["nested"], value["nested"]);
        assert_eq!(shown.value["text"], value["text"]);
        assert!(shown.value.get("user_surfaces").is_none());
        assert_eq!(shown.original_bytes, serialized_len(&shown.value));
    }
}

#[cfg(test)]
mod shared_audience_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shared_a2ui_resources_are_omitted_but_shared_text_is_preserved() {
        let resource = json!({"type": "resource", "annotations": {"audience": ["user", "assistant"]},
            "resource": {"mimeType": "application/a2ui+json", "text": "surface"}});
        let text = json!({"type": "text", "text": "shared summary",
            "annotations": {"audience": ["user", "assistant"]}});
        let mut mime_lookalike = resource.clone();
        mime_lookalike["type"] = json!("text");
        let value = json!({"content": [resource, text, mime_lookalike]});
        let shown = redact_tool_value(&value);
        assert_eq!(shown.value, json!({"content": [text, mime_lookalike]}));
        assert_eq!(shown.original_bytes, serialized_len(&shown.value));
    }
}
