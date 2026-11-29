//! Dialects and reference scopes that survive relocation into tool schemas.

use serde_json::{Map, Value};

use crate::error::{SpecError, SpecResult};

pub(crate) fn uses_json_schema(document: &Value) -> bool {
    document
        .get("openapi")
        .and_then(Value::as_str)
        .is_some_and(|version| version.starts_with("3.1.") || version.starts_with("3.2."))
}

pub(crate) fn validate_dialect(value: &Value, context: &str) -> SpecResult<()> {
    match value.as_str() {
        Some("https://spec.openapis.org/oas/3.1/dialect/base"
            | "https://spec.openapis.org/oas/3.1/dialect/2024-10-25"
            | "https://spec.openapis.org/oas/3.1/dialect/2024-11-10"
            | "https://spec.openapis.org/oas/3.2/dialect/2025-09-17"
            | "https://spec.openapis.org/oas/3.2/dialect/2026-02-26"
            | "https://json-schema.org/draft/2020-12/schema") => Ok(()),
        _ => Err(SpecError::unsupported(context,
            "unsupported JSON Schema dialect; use the default OpenAPI dialect or JSON Schema 2020-12")),
    }
}

pub(super) fn validate_schema(
    document: &Value,
    schema: &Map<String, Value>,
    context: &str,
) -> SpecResult<()> {
    if !uses_json_schema(document) {
        return Ok(());
    }
    if let Some(dialect) = schema.get("$schema") {
        validate_dialect(dialect, context)?;
    }
    for key in ["$id", "$anchor", "$dynamicAnchor", "$dynamicRef"] {
        if schema.contains_key(key) {
            return Err(SpecError::unsupported(context, format!(
                "schema keyword `{key}` is not supported when relocating schemas; use document-local JSON Pointer $refs"
            )));
        }
    }
    Ok(())
}
