use super::*;
use harnx_core::tool::{
    ToolCall, ToolCallOrigin, ToolError, ToolProvider, ToolProviderOutput, ToolReplay,
};
use serde_json::json;

#[tokio::test]
async fn orphan_tool_context_preserves_lazy_handoff_preparation() {
    let config = Arc::new(crate::config::ConfigLock::new(
        crate::config::Config::default(),
    ));
    let scope = harnx_core::instance::ServerScope::new();
    let repair = build_tool_repair_context(&config);
    let prepare: Arc<crate::tool::PrepareHandoffFn> =
        Arc::new(|_, _, _| panic!("building a recovery context must not prepare a handoff"));

    let context =
        build_orphan_tool_eval_context(&config, &scope, &repair, Some(prepare.clone())).await;

    assert!(Arc::ptr_eq(
        context
            .prepare_handoff_fn
            .as_ref()
            .expect("recovery callback"),
        &prepare,
    ));
}

#[test]
fn repair_keeps_the_selectors_of_skills() {
    let mut agent = harnx_core::agent_config::AgentConfig::from_prompt("Orphan repair");
    agent.set_use_tools(Some(vec!["allowed_read".into()]));
    agent.set_resolved_skills(vec![harnx_core::skills::Skill {
        name: "release".into(),
        package: None,
        description: String::new(),
        use_tools: vec!["skill_read".into()],
        text: "Release.".into(),
    }]);
    let config: GlobalConfig = Arc::new(crate::config::ConfigLock::new(crate::config::Config {
        agent: Some(crate::config::agent::Agent::new(agent)),
        ..crate::config::Config::default()
    }));
    let repair = build_tool_repair_context(&config);
    assert_eq!(
        repair.agent_use_tools.as_deref(),
        Some("allowed_read,skill_read")
    );
}

#[derive(Default)]
struct SelectiveRerunProvider {
    dispatched: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl ToolProvider for SelectiveRerunProvider {
    fn name(&self) -> &str {
        "selective-rerun"
    }
    fn has_tool(&self, name: &str) -> bool {
        matches!(name, "allowed_read" | "unselected_read")
    }
    async fn call_tool(
        &self,
        name: &str,
        _: serde_json::Value,
        _: &AbortSignal,
    ) -> Result<ToolProviderOutput, ToolError> {
        self.dispatched.lock().unwrap().push(name.to_string());
        Ok(ToolProviderOutput::new(json!({"ok": name})))
    }
}

#[tokio::test]
async fn orphan_tool_context_denies_unselected_safe_reruns() -> Result<()> {
    let mut allowed_decl: harnx_core::tool::ToolDeclaration = serde_json::from_value(json!({
        "name": "allowed_read", "description": "", "parameters": {"type": "object", "properties": {}}
    }))?;
    allowed_decl.idempotent_hint = Some(true);
    let mut unselected_decl: harnx_core::tool::ToolDeclaration = serde_json::from_value(json!({
        "name": "unselected_read", "description": "", "parameters": {"type": "object", "properties": {}}
    }))?;
    unselected_decl.idempotent_hint = Some(true);

    let mut agent = harnx_core::agent_config::AgentConfig::from_prompt("Orphan repair");
    agent.set_use_tools(Some(vec!["allowed_read".into()]));
    let config: GlobalConfig = Arc::new(crate::config::ConfigLock::new(crate::config::Config {
        tools: harnx_core::tool::Tools::init_from_mcp(Some(vec![allowed_decl, unselected_decl])),
        agent: Some(crate::config::agent::Agent::new(agent)),
        ..crate::config::Config::default()
    }));
    let repair = build_tool_repair_context(&config);
    assert_eq!(repair.agent_use_tools.as_deref(), Some("allowed_read"));
    assert!(repair.decl_map.contains_key("allowed_read"));
    assert!(repair.decl_map.contains_key("unselected_read"));
    // The repair selectors, not the wider current config, own this rerun.
    // Omitting agent_use_tools at the orphan-builder seam must fail this test.
    config
        .write()
        .agent
        .as_mut()
        .unwrap()
        .set_use_tools(Some(vec!["*".into()]));

    let (_server, log) = recovery_fixture().await?;
    let scope = harnx_core::instance::ServerScope::new();
    let abort = crate::utils::create_abort_signal();
    let mut eval = build_orphan_tool_eval_context(&config, &scope, &repair, None).await;
    assert!(eval.allowed_tool_names.contains("allowed_read"));
    assert!(!eval.allowed_tool_names.contains("unselected_read"));
    assert!(eval
        .render
        .as_ref()
        .is_some_and(|render| render.decl_map.contains_key("unselected_read")));

    let provider = Arc::new(SelectiveRerunProvider::default());
    eval.providers.push(provider.clone());

    let calls = vec![
        ToolCall::new(
            "unselected_read".into(),
            json!({}),
            Some("u-1".into()),
            None,
        ),
        ToolCall::new("allowed_read".into(), json!({}), Some("a-2".into()), None),
    ];
    let seq = log
        .append_event_async(&SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls: calls.clone(),
            timestamp: None,
            fence_token: Some(1),
        })
        .await?;
    let orphan = PendingToolCalls {
        seq,
        text: String::new(),
        thought: None,
        calls,
        timestamp: None,
    };
    let args = RepairOrphanToolCallsArgs {
        prepare_handoff_fn: None,
        config: config.clone(),
        instance_id: &scope,
        fence_token: None,
        worker_id: None,
        session_id: "parent",
        abort_signal: &abort,
        lease: None,
    };

    let results = repair_single_orphan(&orphan, &args, &repair, &mut eval).await?;

    assert_eq!(results.len(), 2);
    assert_eq!(results[0].name, "unselected_read");
    assert_eq!(results[0].output["is_error"], true);
    assert!(results[0].output["error"]
        .as_str()
        .is_some_and(|err| err.contains("not allowed")));
    assert_eq!(results[1].name, "allowed_read");
    assert_eq!(results[1].output, json!({"ok": "allowed_read"}));
    assert_eq!(
        *provider.dispatched.lock().unwrap(),
        vec!["allowed_read".to_string()]
    );
    Ok(())
}

struct MixedRecovery;

#[async_trait::async_trait]
impl ToolProvider for MixedRecovery {
    fn name(&self) -> &str {
        "mixed-recovery"
    }
    fn has_tool(&self, name: &str) -> bool {
        name == "rerun"
    }
    async fn replay_tool_call(
        &self,
        replay: ToolReplay<'_>,
        _: &AbortSignal,
    ) -> Result<Option<ToolProviderOutput>, ToolError> {
        Ok((replay.call.name == "saved").then(|| ToolProviderOutput::new(json!("saved reply"))))
    }
    async fn call_tool(
        &self,
        _: &str,
        _: serde_json::Value,
        _: &AbortSignal,
    ) -> Result<ToolProviderOutput, ToolError> {
        Ok(ToolProviderOutput::new(json!("rerun reply")))
    }
}

fn mixed_context(scope: harnx_core::instance::ServerScope) -> crate::tool::ToolEvalContext {
    crate::tool::ToolEvalContext {
        structured_results: false,
        on_tool_call_completed: None,
        on_interaction: None,
        middleware_fn: None,
        work_boundary: None,
        instance_id: scope,
        tool_round: None,
        render: None,
        providers: vec![Arc::new(MixedRecovery)],
        allowed_tool_names: ["rerun".to_string()].into_iter().collect(),
        current_agent_package: None,
        handoff_targets: Default::default(),
        emit_tool_call_fn: Arc::new(|_, _| {}),
        emit_tool_result_fn: Arc::new(|_, _| {}),
        emit_tool_blocked_fn: Arc::new(|_, _| {}),
        emit_tool_update_fn: Arc::new(|_, _| {}),
        confirm_tool_use_fn: Arc::new(|_, _, _| crate::tool::ToolUseConfirmation::Approve),
        prepare_handoff_fn: None,
    }
}

#[tokio::test]
async fn mixed_recovery_preserves_original_positions_including_anonymous_calls() -> Result<()> {
    let f = RerunFixture::new(None).await?;
    let calls = ["saved", "rerun", "unknown", "saved", "rerun"]
        .map(|name| ToolCall::new(name.into(), json!({}), None, None))
        .to_vec();
    let orphan = f.orphan(calls).await?;
    let mut eval = mixed_context(f.scope.clone());
    let results = repair_single_orphan(&orphan, &f.args(), &f.repair, &mut eval).await?;
    assert_eq!(
        results
            .iter()
            .map(|result| result.name.as_str())
            .collect::<Vec<_>>(),
        ["saved", "rerun", "unknown", "saved", "rerun"]
    );
    assert_eq!(results[0].output, "saved reply");
    assert_eq!(results[1].output, "rerun reply");
    assert!(results[2].output["error"]
        .as_str()
        .unwrap()
        .contains("interrupted"));
    Ok(())
}

/// A rerun starts the call afresh, so it emits a keyed Started; the repaired
/// row must store that key or the run splits once the session reloads.
#[tokio::test]
async fn rerun_results_keep_the_key_their_started_event_carried() -> Result<()> {
    let rule = harnx_core::tool::CoalesceRule::new(Vec::<String>::new());
    let f = RerunFixture::new(Some(rule)).await?;
    let orphan = f.orphan(vec![rerun_call("rerun-1")]).await?;
    let decl_map = Arc::new(f.repair.decl_map.clone());
    let keys = harnx_engine::tool::StartedCoalesceKeys::default();
    let (emit_call, ..) = crate::tool::build_emit_fns(&decl_map, &keys);
    let mut eval = mixed_context(f.scope.clone());
    eval.render = Some(harnx_engine::tool::ToolEvalRenderContext {
        decl_map,
        started_coalesce_keys: keys.clone(),
    });
    eval.emit_tool_call_fn = emit_call;

    let results = repair_single_orphan(&orphan, &f.args(), &f.repair, &mut eval).await?;
    let started = keys.get("rerun-1");
    assert!(started.is_some(), "the rerun started with a key");
    assert_eq!(results[0].coalesce_key, started);
    Ok(())
}

/// The call id and round of each rerun, in order.
type RecordedOrigins = Arc<std::sync::Mutex<Vec<(Option<String>, Option<u64>)>>>;

/// Records the transcript call and round each rerun was dispatched as.
struct RerunRecorder {
    origins: RecordedOrigins,
}

#[async_trait::async_trait]
impl ToolProvider for RerunRecorder {
    fn name(&self) -> &str {
        "rerun-recorder"
    }
    fn has_tool(&self, name: &str) -> bool {
        name == "rerun"
    }
    async fn call_tool(
        &self,
        _: &str,
        _: serde_json::Value,
        _: &AbortSignal,
    ) -> Result<ToolProviderOutput, ToolError> {
        unreachable!("the engine dispatches through call_tool_with_progress")
    }
    async fn call_tool_with_progress(
        &self,
        _: &str,
        _: serde_json::Value,
        origin: ToolCallOrigin<'_>,
        _: &AbortSignal,
        _: Arc<dyn harnx_core::tool::ToolProgress>,
    ) -> Result<ToolProviderOutput, ToolError> {
        self.origins
            .lock()
            .unwrap()
            .push((origin.tool_call_id.map(str::to_string), origin.tool_round));
        Ok(ToolProviderOutput::new(json!("rerun reply")))
    }
}

/// A rerun dispatches an orphan's call afresh, and it goes out under that
/// orphan's round: a replay after another restart looks for its journal row
/// there. One evaluation context serves every orphan a resume repairs.
#[tokio::test]
async fn each_orphans_reruns_are_dispatched_under_its_round() -> Result<()> {
    let f = RerunFixture::new(None).await?;
    let origins = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut eval = mixed_context(f.scope.clone());
    eval.providers = vec![Arc::new(RerunRecorder {
        origins: origins.clone(),
    })];

    let mut rounds = Vec::new();
    for call_id in ["first", "second"] {
        let orphan = f.orphan(vec![rerun_call(call_id)]).await?;
        rounds.push(orphan.seq);
        repair_single_orphan(&orphan, &f.args(), &f.repair, &mut eval).await?;
    }

    assert_eq!(
        *origins.lock().unwrap(),
        [
            (Some("first".to_string()), Some(rounds[0])),
            (Some("second".to_string()), Some(rounds[1])),
        ]
    );
    Ok(())
}

fn rerun_call(id: &str) -> ToolCall {
    ToolCall::new("rerun".into(), json!({}), Some(id.into()), None)
}

/// A session log with a repair context that may rerun the `rerun` tool.
struct RerunFixture {
    scope: harnx_core::instance::ServerScope,
    config: GlobalConfig,
    repair: ToolRepairContext,
    abort: AbortSignal,
    _server: crate::nats_test_common::NatsServerHandle,
    log: crate::nats_session_log::NatsSessionLog,
}

impl RerunFixture {
    async fn new(coalesce: Option<harnx_core::tool::CoalesceRule>) -> Result<Self> {
        let config: GlobalConfig = Arc::new(crate::config::ConfigLock::new(
            crate::config::Config::default(),
        ));
        let mut repair = build_tool_repair_context(&config);
        let mut declaration: harnx_core::tool::ToolDeclaration = serde_json::from_value(json!({
            "name": "rerun", "description": "", "parameters": {"type": "object", "properties": {}}
        }))?;
        declaration.idempotent_hint = Some(true);
        declaration.coalesce = coalesce;
        repair.decl_map.insert("rerun".into(), declaration);
        let (server, log) = recovery_fixture().await?;
        Ok(Self {
            scope: harnx_core::instance::ServerScope::new(),
            config,
            repair,
            abort: crate::utils::create_abort_signal(),
            _server: server,
            log,
        })
    }

    fn args(&self) -> RepairOrphanToolCallsArgs<'_> {
        RepairOrphanToolCallsArgs {
            prepare_handoff_fn: None,
            config: self.config.clone(),
            instance_id: &self.scope,
            fence_token: None,
            worker_id: None,
            session_id: "parent",
            abort_signal: &self.abort,
            lease: None,
        }
    }

    /// Log a round of `calls` and return it as an orphan awaiting repair.
    async fn orphan(&self, calls: Vec<ToolCall>) -> Result<PendingToolCalls> {
        let seq = self
            .log
            .append_event_async(&SessionLogEntry::ToolCalls {
                text: String::new(),
                thought: None,
                calls: calls.clone(),
                timestamp: None,
                fence_token: Some(1),
            })
            .await?;
        Ok(PendingToolCalls {
            seq,
            text: String::new(),
            thought: None,
            calls,
            timestamp: None,
        })
    }
}

async fn recovery_fixture() -> Result<(
    crate::nats_test_common::NatsServerHandle,
    crate::nats_session_log::NatsSessionLog,
)> {
    let server = crate::nats_test_common::spawn_nats_server()
        .await?
        .context("nats-server required")?;
    let js = async_nats::jetstream::new(async_nats::connect(server.url()).await?);
    let log = crate::nats_session_log::NatsSessionLog::new_with_replicas(js, "parent", 1);
    Ok((server, log))
}
