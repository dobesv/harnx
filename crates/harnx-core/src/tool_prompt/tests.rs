use super::*;
use crate::agent_config::AgentConfig;
use serde_json::json;

fn tool(name: &str, server: &str, template: &str) -> ToolDeclaration {
    let mut declaration: ToolDeclaration = serde_json::from_value(json!({
        "name": name, "description": "Canonical help", "parameters": {"type": "object"}
    }))
    .unwrap();
    declaration.prompt = Some(ToolPrompt {
        server: server.into(),
        template: template.into(),
        ..Default::default()
    });
    declaration
}

#[test]
fn renders_once_per_selected_server_without_content_deduplication() {
    let agent = AgentConfig::from_prompt("Agent instructions");
    let mut tools = vec![
        tool("z_first", "z", "Shared"),
        tool("a_only", "a", "Shared"),
        tool("z_second", "z", "Shared"),
    ];
    assert_eq!(
        agent.system_text_with_tools(&tools).unwrap(),
        "Agent instructions\n\nShared\n\nShared"
    );
    tools.reverse();
    assert_eq!(instructions(&tools).unwrap(), "Shared\n\nShared");
    assert_eq!(
        agent.system_text_with_tools(&[]).unwrap(),
        "Agent instructions"
    );
    assert_eq!(agent.system_text().unwrap(), "Agent instructions");
}

#[test]
fn templates_see_only_selected_tools_and_bash_commands_with_reserved_context() {
    let mut agent = AgentConfig::from_prompt("Base");
    agent.set_shared_variables(crate::agent_config::AgentVariables::from_iter([(
        "tools".into(),
        "wrong".into(),
    )]));
    let template = "{% for t in server_tools %}{{ t.name }} {% endfor %}|{% for t in tools %}{{ t.name }} {% endfor %}|{% for t in bash_tools %}{{ t.name }} {% endfor %}";
    let command = tool("pkg_read", "fs", template);
    let mut bash = tool("bash", "bash", "Bash guide");
    bash.prompt.as_mut().unwrap().inner_tools.push(command);
    let selected = vec![tool("pkg_write", "fs", template), bash];
    let rendered = agent.system_text_with_tools(&selected).unwrap();
    assert_eq!(
        rendered,
        "Base\n\nBash guide\n\npkg_write pkg_read |pkg_write bash |pkg_read"
    );
}

#[test]
fn ordering_is_by_server_and_failures_identify_the_server() {
    let mut tools = vec![tool("z", "z", "Last"), tool("a", "a", "First")];
    assert_eq!(instructions(&tools).unwrap(), "First\n\nLast");
    tools.reverse();
    assert_eq!(instructions(&tools).unwrap(), "First\n\nLast");
    let error = instructions(&[tool("broken", "broken-server", "{{ missing }}")]).unwrap_err();
    assert!(format!("{error:#}").contains("broken-server"));
    let conflict = [tool("a", "same", "First"), tool("b", "same", "Second")];
    assert!(instructions(&conflict)
        .unwrap_err()
        .to_string()
        .contains("Inconsistent"));
    assert_eq!(
        instructions(&[tool("a", "a", "{% if false %}unused{% endif %}")]).unwrap(),
        ""
    );
}

#[test]
fn server_tool_lists_do_not_repeat_commands_also_available_directly() {
    let direct = tool(
        "fs_read",
        "fs",
        "{% for tool in server_tools %}{{ tool.name }} {% endfor %}",
    );
    let mut bash = tool("bash", "bash", "Bash guide");
    bash.prompt
        .as_mut()
        .unwrap()
        .inner_tools
        .push(direct.clone());
    assert_eq!(
        instructions(&[direct, bash]).unwrap(),
        "Bash guide\n\nfs_read"
    );
}

#[test]
fn schema_annotations_are_removed_across_drafts_without_editing_dependency_data() {
    let child = json!({"type": "string", "description": "help"});
    let mut schema = json!({
        "type": "array", "items": [child.clone()], "additionalItems": child.clone(),
        "unevaluatedItems": child.clone(), "unevaluatedProperties": child.clone(),
        "contentSchema": child.clone(),
        "dependencies": {"schema": child.clone(), "names": ["description"]},
        "dependentSchemas": {"schema": child}
    });
    strip_descriptions(&mut schema);
    for path in [
        "/items/0",
        "/additionalItems",
        "/unevaluatedItems",
        "/unevaluatedProperties",
        "/contentSchema",
        "/dependencies/schema",
        "/dependentSchemas/schema",
    ] {
        let child = schema.pointer(path).unwrap();
        assert_eq!(child["type"], "string");
        assert!(child.get("description").is_none(), "{path}");
    }
    assert_eq!(schema["dependencies"]["names"], json!(["description"]));
}

#[test]
fn server_templates_cannot_read_agent_variables_or_caller_identity() {
    let mut agent = AgentConfig::from_prompt("Base");
    agent.set_shared_variables(crate::agent_config::AgentVariables::from_iter([(
        "secret".into(),
        "private-value".into(),
    )]));
    for expression in [
        "{{ secret }}",
        "{{ __user__.user_id }}",
        "{{ __cwd__ }}",
        "{{ agent.name }}",
    ] {
        let error = agent
            .system_text_with_tools(&[tool("read", "external", expression)])
            .unwrap_err();
        assert!(format!("{error:#}").contains("external"));
        assert!(!format!("{error:#}").contains("private-value"));
    }
}

#[test]
fn compact_presentation_without_instructions_needs_no_template_owner() {
    let mut declaration = tool("read", "", "");
    declaration.prompt.as_mut().unwrap().model_description = Some("Short".into());
    assert_eq!(
        instructions(std::slice::from_ref(&declaration)).unwrap(),
        ""
    );
    assert_eq!(model_tools(&[declaration])[0].description, "Short");
    let error = instructions(&[tool("read", "", "Instructions")]).unwrap_err();
    assert!(error.to_string().contains("server identity"));
}

#[test]
fn compact_model_projection_preserves_schema_contract_and_canonical_help() {
    let mut declaration = tool("helper", "helpers", "Shared instructions");
    let schema = json!({
        "type": "object", "description": "Long schema help",
        "properties": {
            "description": {"type": "string", "description": "Field help", "default": "Literal description"},
            "metadata": {"type": "object", "additionalProperties": {"type": "string", "description": "Value help"}},
            "wait": {"anyOf": [{"type": "null"}, {"type": "object", "properties": {
                "seconds": {"type": "integer", "minimum": 1, "maximum": 240, "description": "Wait help"}
            }, "additionalProperties": false}]},
            "literal": {"const": {"description": "Must survive"}}
        }, "required": ["description"], "additionalProperties": false
    });
    declaration.parameters = crate::tool::JsonSchema::new(schema.clone());
    let prompt = declaration.prompt.as_mut().unwrap();
    prompt.model_description = Some("Short help".into());
    prompt.compact_parameters = true;
    let compact = model_tools(std::slice::from_ref(&declaration)).remove(0);
    assert_eq!(compact.description, "Short help");
    assert_eq!(declaration.description, "Canonical help");
    assert_eq!(declaration.parameters.as_value(), &schema);
    let parameters = compact.parameters.as_value();
    assert_eq!(parameters["properties"]["description"]["type"], "string");
    assert_eq!(
        parameters["properties"]["literal"]["const"]["description"],
        "Must survive"
    );
    assert_eq!(
        parameters["properties"]["wait"]["anyOf"][1]["properties"]["seconds"]["maximum"],
        240
    );
    assert!(parameters["properties"]["metadata"]["additionalProperties"]
        .get("description")
        .is_none());
    assert_eq!(parameters["required"], json!(["description"]));
    assert_eq!(parameters["additionalProperties"], false);
    let mut canonical_args = json!({"description":"value", "wait":null, "metadata":null});
    let mut compact_args = canonical_args.clone();
    declaration
        .parameters
        .drop_omitted_nulls(&mut canonical_args);
    compact.parameters.drop_omitted_nulls(&mut compact_args);
    assert_eq!(canonical_args, compact_args);
    let serialized = serde_json::to_value(&compact).unwrap();
    assert!(serialized.get("prompt").is_none());
}
