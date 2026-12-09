//! Which tool-output blocks are addressed to the user rather than the model.
//!
//! Trace capture and the result-size limits both use this so a span, a
//! bounded preview or a retained original never shows the model content the
//! tool addressed only to the user.

use std::borrow::Cow;

use serde_json::Value;

/// MIME type of an A2UI surface envelope carried in an embedded resource.
pub const A2UI_MIME_TYPE: &str = "application/a2ui+json";

/// Whether `block` is meant for the user only: its audience names `"user"`
/// but not `"assistant"`, or it is an A2UI resource addressed to the user.
pub fn is_user_only_block(block: &Value) -> bool {
    let Some(audience) = block
        .get("annotations")
        .and_then(|annotations| annotations.get("audience"))
        .and_then(Value::as_array)
    else {
        return false;
    };
    let names = |who: &str| audience.iter().any(|entry| entry == who);
    if !names("user") {
        return false;
    }
    !names("assistant") || is_a2ui_resource(block)
}

fn is_a2ui_resource(block: &Value) -> bool {
    let resource_mime = block.get("resource").and_then(|resource| {
        resource
            .get("mimeType")
            .or_else(|| resource.get("mime_type"))
    });
    block.get("type").and_then(Value::as_str) == Some("resource")
        && resource_mime.and_then(Value::as_str) == Some(A2UI_MIME_TYPE)
}

/// Whether `result`'s top-level `content` holds any user-only block.
pub fn has_user_only_blocks(result: &Value) -> bool {
    result
        .get("content")
        .and_then(Value::as_array)
        .is_some_and(|content| content.iter().any(is_user_only_block))
}

/// `result` without its top-level user-only `content` blocks. Borrowed when
/// there is nothing to remove. Nested lookalikes are left alone.
pub fn without_user_only_blocks(result: &Value) -> Cow<'_, Value> {
    if !has_user_only_blocks(result) {
        return Cow::Borrowed(result);
    }
    let mut projected = result.clone();
    if let Some(Value::Array(content)) = projected.get_mut("content") {
        content.retain(|block| !is_user_only_block(block));
    }
    Cow::Owned(projected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn removes_only_top_level_user_only_blocks() {
        let result = json!({
            "content": [
                {"type": "text", "text": "both", "annotations": {"audience": ["user", "assistant"]}},
                {"type": "text", "text": "plain"},
                {"type": "text", "text": "private", "annotations": {"audience": ["user"]}},
                {"type": "resource", "resource": {"uri": "a2ui://s", "mimeType": A2UI_MIME_TYPE, "text": "{}"},
                 "annotations": {"audience": ["user", "assistant"]}},
            ],
            "structuredContent": {"content": [{"annotations": {"audience": ["user"]}}]},
        });
        let projected = without_user_only_blocks(&result);
        let texts: Vec<_> = projected["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|block| block["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, ["both", "plain"]);
        assert_eq!(projected["structuredContent"], result["structuredContent"]);
        let clean = json!({"content": [{"type": "text", "text": "x"}]});
        assert!(matches!(without_user_only_blocks(&clean), Cow::Borrowed(_)));
    }
}
