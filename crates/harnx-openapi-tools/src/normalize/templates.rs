//! Operation-level display templates (`x-harnx-call-template`,
//! `x-harnx-result-template`).
//!
//! They are read from the operation object after `--spec-patch`, so an
//! operator can add them to a third-party spec. A value that is not a string
//! or does not compile is dropped for that key only: the operation stays
//! listed and renders with the client's default display. The drop is recorded
//! as a catalog diagnostic that names the tool and the key but never the
//! template text; the CLI reduces those diagnostics to a count when the spec
//! was patched (see `cli/diagnostics.rs`).

use serde_json::{Map, Value};

/// Operation extension holding the tool's call template.
pub const CALL_TEMPLATE_EXTENSION: &str = "x-harnx-call-template";
/// Operation extension holding the tool's result template.
pub const RESULT_TEMPLATE_EXTENSION: &str = "x-harnx-result-template";

/// The validated call and result templates of one operation.
pub(super) struct DisplayTemplates {
    pub(super) call: Option<String>,
    pub(super) result: Option<String>,
}

/// Read both template extensions, dropping (and reporting) each invalid one
/// independently.
pub(super) fn display_templates(
    operation: &Map<String, Value>,
    tool_name: &str,
    context: &str,
    diagnostics: &mut Vec<String>,
) -> DisplayTemplates {
    let mut read = |key| display_template(operation, key, tool_name, context, diagnostics);
    DisplayTemplates {
        call: read(CALL_TEMPLATE_EXTENSION),
        result: read(RESULT_TEMPLATE_EXTENSION),
    }
}

fn display_template(
    operation: &Map<String, Value>,
    key: &str,
    tool_name: &str,
    context: &str,
    diagnostics: &mut Vec<String>,
) -> Option<String> {
    let value = operation.get(key)?;
    // The MiniJinja error is not included: its message can quote pieces of
    // the template, and the template may come from a spec patch.
    let problem = match value {
        Value::String(template) => match harnx_core::tool::validate_tool_template(template) {
            Ok(()) => return Some(template.clone()),
            Err(_) => "it does not compile as a MiniJinja template",
        },
        _ => "it is not a string",
    };
    diagnostics.push(format!(
        "API tool {tool_name} ({context}): dropped {key} because {problem}; \
         the tool keeps its default display"
    ));
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(operation: Value) -> (DisplayTemplates, Vec<String>) {
        let mut diagnostics = Vec::new();
        let templates = display_templates(
            operation.as_object().unwrap(),
            "searchMessages",
            "GET /search",
            &mut diagnostics,
        );
        (templates, diagnostics)
    }

    #[test]
    fn absent_extensions_yield_no_templates_and_no_diagnostics() {
        harnx_core::require_nextest();
        let (templates, diagnostics) = read(json!({"operationId": "searchMessages"}));
        assert!(templates.call.is_none() && templates.result.is_none());
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn non_string_value_is_dropped_with_a_diagnostic_naming_tool_and_key() {
        harnx_core::require_nextest();
        let (templates, diagnostics) = read(json!({
            "x-harnx-call-template": {"text": "nested-sentinel"},
            "x-harnx-result-template": "{{ result.status }}"
        }));
        assert!(templates.call.is_none());
        assert_eq!(templates.result.as_deref(), Some("{{ result.status }}"));
        assert_eq!(
            diagnostics,
            vec![
                "API tool searchMessages (GET /search): dropped x-harnx-call-template because \
                 it is not a string; the tool keeps its default display"
                    .to_string()
            ]
        );
    }

    #[test]
    fn uncompilable_template_is_dropped_without_echoing_its_text() {
        harnx_core::require_nextest();
        let (templates, diagnostics) = read(json!({
            "x-harnx-call-template": "Searched {{ args.query.query }}",
            "x-harnx-result-template": "{{ broken-sentinel"
        }));
        assert_eq!(
            templates.call.as_deref(),
            Some("Searched {{ args.query.query }}")
        );
        assert!(templates.result.is_none());
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].contains("x-harnx-result-template"));
        assert!(diagnostics[0].contains("does not compile"));
        assert!(!diagnostics[0].contains("broken-sentinel"));
    }
}
