//! Small map operations used by the schema compactor.

use serde_json::{json, Map, Value};

use super::materialization::is_dropped_key;

/// A collected definition is cloned for sibling semantics; cycle re-entry keeps a reference.
pub(super) fn expanded_reference(definitions: &Map<String, Value>, name: &str) -> Value {
    match definitions.get(name) {
        Some(collected) => collected.clone(),
        None => json!({"$ref": format!("#/$defs/{name}")}),
    }
}

/// Merge owned maps without another clone; materialization was charged upstream.
pub(super) fn merge_objects(base: Value, overriding: Value) -> Value {
    match (base, overriding) {
        (Value::Object(mut merged), Value::Object(overriding)) => {
            for (key, value) in overriding {
                merged.insert(key, value);
            }
            Value::Object(merged)
        }
        (base, _) => base,
    }
}

pub(super) fn has_no_retained_siblings(object: &Map<String, Value>) -> bool {
    object
        .keys()
        .all(|key| key == "$ref" || is_dropped_key(key))
}
