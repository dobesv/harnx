//! Which tool-output blocks are addressed to the user rather than the model.

use serde_json::Value;

/// MIME type of an A2UI surface envelope carried in an embedded resource.
pub(super) const A2UI_MIME_TYPE: &str = "application/a2ui+json";

/// Whether `block` is meant for the user only: its audience names `"user"`
/// but not `"assistant"`, or it is an A2UI resource addressed to the user.
pub(super) fn is_user_only_block(block: &Value) -> bool {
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
