//! Which tool-output blocks are addressed to the user rather than the model.

use serde_json::Value;

/// MIME type of an A2UI surface envelope carried in an embedded resource.
pub(super) const A2UI_MIME_TYPE: &str = "application/a2ui+json";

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

/// Whether any array in `value`, at any depth, holds a user-only block.
pub fn has_user_only_blocks(value: &Value) -> bool {
    match value {
        Value::Array(items) => items
            .iter()
            .any(|item| is_user_only_block(item) || has_user_only_blocks(item)),
        Value::Object(map) => map.values().any(has_user_only_blocks),
        _ => false,
    }
}

/// Whether `block` is an A2UI resource addressed to the user, which the
/// engine moves out of a tool's output before the model sees it.
pub(super) fn is_user_a2ui_resource(block: &Value) -> bool {
    is_a2ui_resource(block)
        && block
            .get("annotations")
            .and_then(|annotations| annotations.get("audience"))
            .and_then(Value::as_array)
            .is_some_and(|audience| audience.iter().any(|who| who == "user"))
}

fn is_a2ui_resource(block: &Value) -> bool {
    let Some(resource) = block.get("resource") else {
        return false;
    };
    let mime = resource
        .get("mimeType")
        .or_else(|| resource.get("mime_type"))
        .and_then(Value::as_str);
    mime == Some(A2UI_MIME_TYPE)
}

/// Remove every block `hidden` matches from every array, at any depth.
pub(super) fn strip_blocks(value: &mut Value, hidden: fn(&Value) -> bool) {
    match value {
        Value::Array(items) => {
            items.retain(|item| !hidden(item));
            items.iter_mut().for_each(|item| strip_blocks(item, hidden));
        }
        Value::Object(map) => map.values_mut().for_each(|item| strip_blocks(item, hidden)),
        _ => {}
    }
}
