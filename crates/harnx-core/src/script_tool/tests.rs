use super::*;
use serde_json::{json, Value};

fn definition() -> Value {
    json!({
        "name": "issue_brief",
        "description": "Summarize an issue.",
        "parameters": {"type": "object"},
        "bash": "echo ok"
    })
}

#[test]
fn script_tool_defaults_and_config_data() {
    let value = definition();
    let tool: ScriptToolDefinition = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(tool.timeout, Duration::from_secs(300));
    assert_eq!(tool.output, ScriptToolOutput::Text);
    assert!(tool.tools.is_empty());
    assert_eq!(
        tool.source,
        ScriptToolSource::Bash {
            bash: "echo ok".into()
        }
    );
    let config: crate::config_data::ConfigData =
        serde_json::from_value(json!({"script_tools": [value]})).unwrap();
    assert_eq!(config.script_tools, [tool]);
    assert!(crate::config_data::ConfigData::default()
        .script_tools
        .is_empty());
}

#[test]
fn script_tool_python_duration_output_and_round_trip() {
    let mut value = definition();
    value.as_object_mut().unwrap().remove("bash");
    value["python"] = json!("print(tool_input())");
    value["timeout"] = json!("1m 250ms");
    value["output"] = json!("json");
    value["tools"] = json!(["fs_read", "fs_*", "toolset"]);
    let tool: ScriptToolDefinition = serde_json::from_value(value).unwrap();
    assert_eq!(tool.timeout, Duration::from_millis(60_250));
    assert_eq!(tool.output, ScriptToolOutput::Json);
    assert!(matches!(tool.source, ScriptToolSource::Python { .. }));
    let yaml = serde_yaml::to_string(&tool).unwrap();
    assert_eq!(tool, serde_yaml::from_str(&yaml).unwrap());
}

#[test]
fn script_tool_rejects_invalid_fields_with_name() {
    let cases = [
        ("python", json!("print('also')"), "exactly one"),
        ("unknown", json!(true), "unknown field"),
        ("script", json!("tool.sh"), "unknown field"),
        ("enabled", json!(false), "unknown field"),
        ("output", json!("yaml"), "unknown variant"),
        ("timeout", json!("0s"), "greater than zero"),
        ("timeout", json!("not a duration"), "invalid timeout"),
        ("timeout", json!(300), "expected a string"),
        ("bash", Value::Null, "must not be null"),
        ("tools", Value::Null, "invalid type"),
    ];
    for (field, bad_value, expected) in cases {
        let mut value = definition();
        value[field] = bad_value;
        let error = serde_json::from_value::<ScriptToolDefinition>(value)
            .unwrap_err()
            .to_string();
        assert!(error.contains("issue_brief"), "{field}: {error}");
        assert!(error.contains(expected), "{field}: {error}");
    }
    let mut value = definition();
    value.as_object_mut().unwrap().remove("bash");
    let error = serde_json::from_value::<ScriptToolDefinition>(value)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("issue_brief") && error.contains("exactly one"),
        "{error}"
    );
}

#[test]
fn script_tool_names_use_portable_charset_and_length() {
    for name in [
        "",
        "white space",
        "with.dot",
        "pkg/tool",
        "café",
        &"a".repeat(65),
    ] {
        assert!(validate_script_tool_name(name).is_err(), "{name}");
    }
    for name in ["AZaz09_-", "0", "-", &"a".repeat(64)] {
        assert!(validate_script_tool_name(name).is_ok(), "{name}");
    }
}

#[test]
fn script_tool_declares_result_fields_and_mapping() {
    let mut value = definition();
    value["output"] = json!("mcp");
    value["output_schema"] = json!({
        "type": "object",
        "properties": {"lines": {"type": "array", "items": {"type": "string"}}}
    });
    value["script_output"] = json!({"stdout": "lines", "exit_code": "status"});
    let tool: ScriptToolDefinition = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(tool.output, ScriptToolOutput::Mcp);
    assert_eq!(tool.output_schema.as_ref(), Some(&value["output_schema"]));
    let mapping = tool.script_output.clone().unwrap();
    assert_eq!(mapping.stdout.as_deref(), Some("lines"));
    assert_eq!(mapping.exit_code.as_deref(), Some("status"));
    let yaml = serde_yaml::to_string(&tool).unwrap();
    assert_eq!(tool, serde_yaml::from_str(&yaml).unwrap());

    let plain: ScriptToolDefinition = serde_json::from_value(definition()).unwrap();
    let serialized = serde_json::to_value(&plain).unwrap();
    assert!(serialized.get("output_schema").is_none());
    assert!(serialized.get("script_output").is_none());
}

#[test]
fn script_tool_rejects_bad_result_declarations() {
    let schema = json!({"type": "object"});
    let cases = [
        (
            "text",
            json!({"output_schema": schema}),
            "output_schema requires output: json or output: mcp",
        ),
        (
            "text",
            json!({"script_output": {"stdout": "text"}}),
            "script_output requires output: json or output: mcp",
        ),
        (
            "json",
            json!({"output_schema": "object"}),
            "output_schema must be a JSON Schema object",
        ),
        (
            "json",
            json!({"script_output": {"stdot": "text"}}),
            "unknown field `stdot`",
        ),
        (
            "json",
            json!({"script_output": {"stdout": null}}),
            "stdout must not be null",
        ),
        (
            "json",
            json!({"script_output": {"stdout": 1}}),
            "invalid type",
        ),
    ];
    for (output, fields, expected) in cases {
        let mut value = definition();
        value["output"] = json!(output);
        for (key, field) in fields.as_object().unwrap() {
            value[key] = field.clone();
        }
        let error = serde_json::from_value::<ScriptToolDefinition>(value)
            .unwrap_err()
            .to_string();
        assert!(error.contains("issue_brief"), "{fields}: {error}");
        assert!(error.contains(expected), "{fields}: {error}");
    }
}

#[test]
fn script_tool_parses_call_and_result_templates_from_yaml() {
    let yaml = r#"
name: jira_issue_search
description: Search Jira.
parameters: {type: object}
bash: echo ok
call_template: 'Searched Jira: {{ args.jql }}'
result_template: '{{ result.issues | length }} issues'
"#;
    let tool: ScriptToolDefinition = serde_yaml::from_str(yaml).unwrap();
    assert_eq!(
        tool.call_template.as_deref(),
        Some("Searched Jira: {{ args.jql }}")
    );
    assert_eq!(
        tool.result_template.as_deref(),
        Some("{{ result.issues | length }} issues")
    );
    let round_trip: ScriptToolDefinition =
        serde_yaml::from_str(&serde_yaml::to_string(&tool).unwrap()).unwrap();
    assert_eq!(tool, round_trip);
}

#[test]
fn script_tool_templates_default_to_none_and_are_not_serialized() {
    let tool: ScriptToolDefinition = serde_json::from_value(definition()).unwrap();
    assert_eq!(tool.call_template, None);
    assert_eq!(tool.result_template, None);
    let serialized = serde_json::to_value(&tool).unwrap();
    assert!(serialized.get("call_template").is_none());
    assert!(serialized.get("result_template").is_none());
}

#[test]
fn script_tool_rejects_invalid_templates_with_name_and_key() {
    for key in ["call_template", "result_template"] {
        let mut value = definition();
        value[key] = json!("{{ args.query");
        let error = serde_json::from_value::<ScriptToolDefinition>(value)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with(&format!("script tool 'issue_brief': {key}: ")),
            "{key}: {error}"
        );
    }
    let mut value = definition();
    value["call_template"] = json!(7);
    let error = serde_json::from_value::<ScriptToolDefinition>(value)
        .unwrap_err()
        .to_string();
    assert!(error.contains("issue_brief"), "{error}");
}

#[test]
fn script_tool_accepts_templates_referencing_undefined_variables() {
    let mut value = definition();
    value["call_template"] = json!("{{ args.missing.deeper | default('none') }}");
    value["result_template"] = json!("{{ result.content[0].text | default('') }}");
    assert!(serde_json::from_value::<ScriptToolDefinition>(value).is_ok());
}
