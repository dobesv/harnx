//! Payload schemas for ordered form fields and multipart parts.

use serde_json::{json, Map, Value};

use crate::compact::{is_binary_schema, object_property_names, schema_chain};

pub(super) fn text_schema(source: &Value, defs: &Map<String, Value>) -> Value {
    let mut types = schema_chain(source, defs).filter_map(|schema| schema.get("type"));
    if !is_binary_schema(source, defs) && types.clone().any(|kind| kind == "string") {
        // Plain text with a string source has the same shape. Object and
        // binary sources on a wildcard cannot describe the text payload.
        source.clone()
    } else if !is_binary_schema(source, defs)
        && types.any(|kind| {
            kind.as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "string"))
        })
    {
        json!({"type": "string", "allOf": [source]})
    } else {
        json!({"type": "string"})
    }
}

fn name_schema(source: &Value, defs: &Map<String, Value>) -> Value {
    match object_property_names(source, defs) {
        Some(names) => json!({"type": "string", "enum": names}),
        None => json!({"type": "string"}),
    }
}

pub(super) fn fields_schema(source: &Value, defs: &Map<String, Value>) -> Value {
    let items = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {"name": name_schema(source, defs), "value": {"type": "string"}},
        "required": ["name", "value"]
    });
    named_items(
        items,
        source,
        defs,
        "Ordered URL-encoded fields; repeat a name to send repeated values.",
    )
}

pub(super) fn parts_schema(source: &Value, defs: &Map<String, Value>) -> Value {
    let items = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "name": name_schema(source, defs),
            "text": {"type": "string"},
            "base64": {"type": "string", "description": "Base64-encoded part bytes."},
            "filename": {"type": "string"},
            "content_type": {"type": "string"}
        },
        "required": ["name"],
        "oneOf": [{"required": ["text"]}, {"required": ["base64"]}]
    });
    named_items(
        items,
        source,
        defs,
        "Ordered multipart parts; repeat a name to send repeated parts.",
    )
}

fn named_items(
    items: Value,
    source: &Value,
    defs: &Map<String, Value>,
    description: &str,
) -> Value {
    let mut array =
        json!({"type": "array", "minItems": 1, "items": items, "description": description});
    let required: std::collections::BTreeSet<_> = schema_chain(source, defs)
        .filter_map(|schema| schema.get("required").and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    // Express required object fields as presence in the ordered list. Do not
    // use uniqueness: repeated names are needed for collections and uploads.
    let constraints: Vec<_> = required
        .into_iter()
        .map(|name| {
            json!({
                "contains": {"properties": {"name": {"const": name}}}
            })
        })
        .collect();
    if !constraints.is_empty() {
        array["allOf"] = json!(constraints);
    }
    array
}
