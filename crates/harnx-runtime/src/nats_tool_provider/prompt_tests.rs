use super::*;
use crate::client::Client;
use harnx_core::{
    agent_config::AgentConfig,
    tool_prompt::{instructions, model_tools},
};
use std::sync::Arc;

fn delegates(count: usize) -> Vec<ToolDeclaration> {
    let scope = ServerScope::new();
    let registrations = (0..count)
        .map(|i| {
            let mut registration =
                crate::nats_worker::subagent_registration_for_test(&format!("pantheon/helper{i}"));
            registration.tools.retain(|spec| {
                matches!(
                    spec.name.as_str(),
                    "session_prompt" | "session_send" | "session_wait" | "session_load"
                )
            });
            registration
        })
        .collect();
    build_registered_tools(&scope, Some("pantheon"), registrations).1
}

#[test]
fn subagent_prompt_payload_saves_space_including_shared_instructions() {
    for count in [1, 18] {
        let tools = delegates(count);
        let guide = instructions(&tools).unwrap();
        let compact = model_tools(&tools);
        let before = serde_json::to_vec(&tools).unwrap().len();
        let definitions = serde_json::to_vec(&compact).unwrap().len();
        let after = definitions + guide.len();
        eprintln!("{count} delegates: {before} bytes before; {definitions} compact definitions + {} guide = {after} bytes", guide.len());
        assert_eq!(guide.matches("# Subagent session tools").count(), 1);
        assert!(after < before, "{count}: {after} >= {before}");
        if count == 18 {
            assert!(
                after * 100 < before * 30,
                "expected at least 70% reduction: {after}/{before}"
            );
        }
        for (full, small) in tools.iter().zip(&compact) {
            assert_eq!(full.name, small.name);
            assert_eq!(full.call_template, small.call_template);
            assert_eq!(full.result_template, small.result_template);
            assert_eq!(
                full.parameters.as_value()["required"],
                small.parameters.as_value()["required"]
            );
            assert!(full.description.len() > small.description.len());
        }
    }
}

#[test]
fn only_selected_delegation_operations_contribute_guidance() {
    let tools: Vec<_> = delegates(2)
        .into_iter()
        .filter(|t| t.name.ends_with("_session_load"))
        .collect();
    let guide = instructions(&tools).unwrap();
    assert!(guide.contains("## Reading sessions"));
    assert!(!guide.contains("## Starting and steering work"));
    assert!(!guide.contains("## Observation and results"));
    assert!(!guide.contains("session_cancel"));
}

#[test]
fn shared_delegation_guide_keeps_argument_and_result_safety_rules() {
    let guide = instructions(&delegates(1)).unwrap();
    for rule in [
        "Do not invent a session ID",
        "Omit session_id",
        "timeout_secs never extends that turn",
        "forever: true",
        "cannot combine with seconds",
        "never consume the result",
        "stopped_by: \"caller_deadline\"",
        "terminal: true",
        "Do other work or report the required input",
        "read.entry_index plus read.byte_offset",
        "Revision conflicts are recoverable",
        "metadata.variables is an array of {name, value} strings, each name once",
        "a supplied list replaces them wholesale, and [] clears them",
        "Completed session_new/session_prompt replies fit 131072 serialized bytes",
        "using only the returned session_id",
        "never treat sub_agent_progress.invocation_id as one",
        "Synthetic termination text is not recoverable verbatim",
        "inspect history before retrying, not rerun the turn",
    ] {
        assert!(guide.contains(rule), "missing delegation rule: {rule}");
    }
}

#[test]
fn session_new_only_guide_does_not_advertise_prompt_arguments() {
    let mut registration = crate::nats_worker::subagent_registration_for_test("helper");
    registration.tools.retain(|spec| spec.name == "session_new");
    let (_, tools) = build_registered_tools(&ServerScope::new(), None, vec![registration]);
    let guide = instructions(&tools).unwrap();
    assert!(guide.contains("metadata.title"));
    assert!(guide.contains("target policy and inherited deadlines"));
    assert!(guide.contains("response_truncated: true"));
    assert!(guide.contains("Synthetic termination text is not recoverable verbatim"));
    assert!(guide.contains("inspect history before retrying, not rerun the turn"));
    assert!(!guide.contains("timeout_secs"));
    assert!(!guide.contains("attachments"));
}

#[test]
fn registration_template_survives_discovery_and_old_wire_records() {
    let mut registration = crate::nats_worker::subagent_registration_for_test("helper");
    registration.instructions_template =
        Some("Tools: {% for tool in server_tools %}{{ tool.name }} {% endfor %}".into());
    for spec in &mut registration.tools {
        spec.meta = None;
    }
    let mut wire = serde_json::to_value(&registration).unwrap();
    let decoded: Registration = serde_json::from_value(wire.clone()).unwrap();
    let (_, tools) = build_registered_tools(&ServerScope::new(), None, vec![decoded]);
    let guide = instructions(&tools).unwrap();
    assert_eq!(guide.matches("Tools:").count(), 1);
    for tool in &tools {
        assert!(guide.contains(&tool.name));
    }
    wire.as_object_mut()
        .unwrap()
        .remove("instructions_template");
    let old: Registration = serde_json::from_value(wire).unwrap();
    assert!(old.instructions_template.is_none());
}

#[test]
fn ordinary_server_metadata_cannot_override_its_own_instruction_template() {
    let mut registration = crate::nats_worker::subagent_registration_for_test("helper");
    registration.instructions_template = Some("Own server instructions".into());
    let (_, tools) = build_registered_tools(&ServerScope::new(), None, vec![registration.clone()]);
    assert_eq!(instructions(&tools).unwrap(), "Own server instructions");
    assert!(tools
        .iter()
        .all(|tool| tool.prompt.as_ref().unwrap().model_description.is_none()));
    registration.instructions_template = None;
    registration.config = "configured-server".into();
    let (_, tools) = build_registered_tools(&ServerScope::new(), None, vec![registration]);
    assert!(tools.iter().all(|tool| tool.prompt.is_none()));
}

#[test]
fn bash_only_server_instructions_are_injected_without_duplicate_bash_guide() {
    let tools = delegates(1);
    let bash = crate::config::synthesize_bash_declaration(&tools);
    let agent = AgentConfig::from_prompt("Use scripts");
    let guide = agent
        .system_text_with_tools(std::slice::from_ref(&bash))
        .unwrap();
    assert_eq!(guide.matches("# Subagent session tools").count(), 1);
    assert_eq!(guide.matches(&bash.description).count(), 1);
    let projected = model_tools(std::slice::from_ref(&bash));
    assert!(projected[0].description.len() < bash.description.len());
    assert_eq!(projected[0].parameters, bash.parameters);
}

#[test]
fn completion_requests_use_compact_tools_but_keep_full_help_on_input() {
    use crate::{
        config::{Config, ConfigLock},
        test_utils::MockClient,
    };
    let config = Arc::new(ConfigLock::new(Config::default()));
    *config.read().nats_tool_declarations.write() = delegates(2);
    let mut agent = AgentConfig::from_prompt("Orchestrate");
    agent.set_use_tools(Some(vec!["helper*_session_*".into()]));
    let mut input = crate::config::Input::new("Work".into(), ("Work".into(), vec![]), agent);
    let client = MockClient::builder().build();
    let data = crate::config::input::prepare_completion_data(
        &mut input,
        &config,
        client.model(),
        false,
        &client,
    )
    .unwrap();
    assert_eq!(
        data.messages[0]
            .content
            .to_text()
            .matches("# Subagent session tools")
            .count(),
        1
    );
    let full = input.resolved_tools.as_ref().unwrap();
    let compact = data.functions.unwrap();
    assert_eq!(full.len(), 8);
    assert!(serde_json::to_vec(&compact).unwrap().len() < serde_json::to_vec(full).unwrap().len());
}
