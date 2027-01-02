//! A skill selector that matches no tool is logged once per turn.

use super::*;
use harnx_core::agent_config::AgentConfig;
use harnx_core::skills::Skill;
use harnx_core::tool::Tools;

struct SkillWarnings(Mutex<Vec<String>>);

impl log::Log for SkillWarnings {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() == log::Level::Warn
    }

    fn log(&self, record: &log::Record<'_>) {
        let message = record.args().to_string();
        if self.enabled(record.metadata()) && message.contains("no tool matches") {
            self.0.lock().unwrap().push(message);
        }
    }

    fn flush(&self) {}
}

static WARNINGS: SkillWarnings = SkillWarnings(Mutex::new(Vec::new()));

fn config_with_skill(use_tools: &[&str]) -> GlobalConfig {
    let noop = serde_json::from_value(json!({
        "name": "noop", "description": "", "parameters": {"type": "object", "properties": {}}
    }))
    .unwrap();
    let mut agent = AgentConfig::from_markdown("coder", "Code.").unwrap();
    agent.set_resolved_skills(vec![Skill {
        name: "release".into(),
        package: Some("pkg".into()),
        description: String::new(),
        use_tools: use_tools.iter().map(|tool| tool.to_string()).collect(),
        text: "Release.".into(),
    }]);
    let config = replay_test_config(&TempDir::new().unwrap());
    {
        let mut guard = config.write();
        guard.tools = Tools::init_from_mcp(Some(vec![noop]));
        guard.agent = Some(crate::config::agent::Agent::new(agent));
    }
    config
}

#[tokio::test]
async fn an_unmatched_skill_tool_is_logged_once_per_turn() {
    harnx_core::require_nextest();
    log::set_logger(&WARNINGS).expect("nextest isolates the logger per test");
    log::set_max_level(log::LevelFilter::Warn);
    let model_calls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&model_calls);
    let call_fn: AgentCallFn = Arc::new(move |_, _, _| {
        let round = count.fetch_add(1, Ordering::SeqCst);
        let calls = match round {
            0 | 1 => vec![ToolCall::new(
                "noop".into(),
                json!({}),
                Some(format!("call-{round}")),
                None,
            )],
            _ => vec![],
        };
        Box::pin(async move { Ok(("text".into(), None, calls, usage(1, 1, 0, 0))) })
    });
    let config = config_with_skill(&["noop", "missing_tool"]);
    let ctx = make_test_context(config, call_fn, no_op_tool_round());
    let input = crate::config::input::from_str(&ctx.config, "do work", None);

    let result = run_agent_loop(&ctx, input).await.unwrap();

    assert!(matches!(result, LoopResult::Completed));
    assert_eq!(model_calls.load(Ordering::SeqCst), 3);
    assert_eq!(
        *WARNINGS.0.lock().unwrap(),
        ["agent 'coder': no tool matches `missing_tool` in `use_tools` of skill 'pkg/release'"]
    );
}
