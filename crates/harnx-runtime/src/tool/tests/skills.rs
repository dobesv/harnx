//! Confirmation middleware applies to tools that only a skill selects.
use super::model_permissions::round_context;
use super::*;
use harnx_core::abort::create_abort_signal;
use harnx_engine::tool::ToolRoundOutcome;

/// An agent whose only tools are the ones its skill selects, and middleware
/// that asks before each tool matching `confirm`.
fn config(skill_tool: &str, confirm: &str) -> GlobalConfig {
    let config = config_with_script_tools(&["release_report"]);
    {
        let mut guard = config.write();
        guard.data.middleware = serde_json::from_value(json!([
            {"name": "ask", "match": confirm, "bash": "confirm --id gate 'Proceed?'; next"}
        ]))
        .unwrap();
        guard
            .nats_tool_declarations
            .write()
            .extend(["git_push", "git_log"].map(|name| make_decl_with_templates(name, None, None)));
        let mut agent = harnx_core::agent_config::AgentConfig::from_prompt("test");
        agent.set_resolved_skills(vec![harnx_core::skills::Skill {
            name: "release".into(),
            package: None,
            description: String::new(),
            use_tools: vec![skill_tool.into()],
            text: "Release.".into(),
        }]);
        guard.agent = Some(crate::config::agent::Agent::new(agent));
    }
    config
}

async fn outcome(config: &GlobalConfig, tool: &str) -> ToolRoundOutcome {
    let input = crate::config::input::from_str(config, "test", None);
    let mut context = round_context(config, &input).await;
    context.on_interaction = Some(Arc::new(|_| Box::pin(async { Ok(()) })));
    let call = ToolCall::new(tool.into(), json!({}), Some("call".into()), None);
    harnx_engine::tool::eval_tool_round(&context, vec![call], vec![], &create_abort_signal())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_only_a_skill_selects_still_asks_for_confirmation() {
    // A server tool, and a script tool matched by its own name.
    for tool in ["git_push", "release_report"] {
        let outcome = outcome(&config(tool, &format!("^{tool}$")), tool).await;
        let ToolRoundOutcome::InputRequired(suspension) = outcome else {
            panic!("{tool} ran without confirmation: {outcome:?}");
        };
        assert_eq!(suspension.pending[0].interaction.kind, "confirm");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_skill_allows_only_the_tools_it_selects() {
    let outcome = outcome(&config("git_push", "^git_"), "git_log").await;
    let ToolRoundOutcome::Completed(results) = outcome else {
        panic!("an unselected tool must be refused, not confirmed: {outcome:?}");
    };
    assert_eq!(results[0].output["is_error"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handoff_only_a_skill_selects_has_a_target() {
    let _lock = crate::test_environment::env_lock_async().await;
    let temp = tempfile::tempdir().unwrap();
    let _config_dir = crate::test_environment::EnvGuard::new("HARNX_CONFIG_DIR", temp.path());
    std::fs::create_dir(temp.path().join("agents")).unwrap();
    for agent in ["beta", "gamma"] {
        let file = temp.path().join("agents").join(format!("{agent}.md"));
        std::fs::write(file, "Help.").unwrap();
    }
    let config = config("beta_session_handoff", "^$");
    let input = crate::config::input::from_str(&config, "test", None);

    let context = round_context(&config, &input).await;

    assert_eq!(
        context.handoff_targets,
        [("beta".to_string(), "beta".to_string())].into()
    );
}
