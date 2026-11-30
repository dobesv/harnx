//! One instruction owner across the per-target subagent registrations.

use super::{allowance_description, TargetRunPolicy};
use harnx_core::tool_prompt::ToolPrompt;
use harnx_toolset::{ToolSpec, SUBAGENT_MODEL_DESCRIPTION_META_KEY};
use serde_json::Value;

pub(super) fn annotate(
    mut spec: ToolSpec,
    agent: &str,
    policy: Option<&TargetRunPolicy>,
) -> ToolSpec {
    let action = match spec.name.as_str() {
        "session_prompt" => "Send a prompt and wait for the reply",
        "session_send" => "Dispatch a prompt asynchronously, optionally soft-waiting",
        "session_wait" => "Soft-wait for a dispatched prompt's result",
        "session_load" => "Read a bounded transcript page, metadata or prompt status",
        "session_new" => "Create an empty session",
        "session_cancel" => "Cancel a running prompt",
        _ => return spec,
    };
    let mut description = format!("{action} on agent '{agent}'. See shared subagent instructions.");
    if matches!(
        spec.name.as_str(),
        "session_new" | "session_prompt" | "session_send"
    ) {
        description.push(' ');
        description.push_str(&allowance_description(policy));
    }
    spec.meta.get_or_insert_default().insert(
        SUBAGENT_MODEL_DESCRIPTION_META_KEY.into(),
        Value::String(description),
    );
    spec
}

pub(crate) fn subagent_tool_prompt(spec: &ToolSpec) -> Option<ToolPrompt> {
    let description = spec
        .meta
        .as_ref()?
        .get(SUBAGENT_MODEL_DESCRIPTION_META_KEY)?
        .as_str()?;
    Some(ToolPrompt {
        server: "builtin:subagent-delegation".into(),
        template: include_str!("instructions.jinja").into(),
        model_description: Some(description.into()),
        compact_parameters: true,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_launchers_preserve_target_specific_allowances() {
        let policy = TargetRunPolicy {
            timeout_secs: 1800,
            source: crate::nats_session_metadata::RunLimitsPolicySource::GlobalDefault,
        };
        let specs = super::super::tool_specs_with_policy("helper", Some(&policy));
        for spec in specs {
            let prompt =
                subagent_tool_prompt(&spec).expect("every session tool has shared instructions");
            let description = prompt.model_description.unwrap();
            assert!(description.contains("agent 'helper'"));
            assert_eq!(
                description.contains("1800 seconds"),
                matches!(
                    spec.name.as_str(),
                    "session_new" | "session_prompt" | "session_send"
                )
            );
        }
    }
}
