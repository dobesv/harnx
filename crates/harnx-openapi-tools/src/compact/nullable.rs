use serde_json::{json, Map, Value};

/// JSON Schema ignores OpenAPI 3.0's `nullable`. Widen the declared type,
/// preserving the annotation and other constraints such as enum/composition.
pub(super) fn apply(document: &Value, schema: &mut Map<String, Value>) {
    if !document
        .get("openapi")
        .and_then(Value::as_str)
        .is_some_and(|version| version.starts_with("3.0."))
        || schema.get("nullable").and_then(Value::as_bool) != Some(true)
    {
        return;
    }
    if let Some(kind) = schema
        .get("type")
        .and_then(Value::as_str)
        .filter(|kind| *kind != "null")
    {
        schema.insert("type".into(), json!([kind, "null"]));
    }
}
