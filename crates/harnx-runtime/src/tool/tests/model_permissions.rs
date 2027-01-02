//! Model permissions follow completion selection, not provider capabilities.
use super::*;
use harnx_core::{
    abort::{create_abort_signal, AbortSignal},
    tool::{ToolError, ToolProviderOutput, Tools},
};
use std::sync::atomic::{AtomicUsize, Ordering};

struct CatalogProvider(AtomicUsize);

#[async_trait::async_trait]
impl ToolProvider for CatalogProvider {
    fn name(&self) -> &str {
        "catalog"
    }

    fn has_tool(&self, name: &str) -> bool {
        matches!(
            name,
            "fs_read" | "fs_write" | "read" | "other__fs_read" | "bash"
        )
    }

    async fn call_tool(
        &self,
        _name: &str,
        _args: Value,
        _abort: &AbortSignal,
    ) -> Result<ToolProviderOutput, ToolError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(ToolProviderOutput::new(json!({"ok": true})))
    }
}

fn selected_config(bash_only: bool) -> GlobalConfig {
    let mut agent = harnx_core::agent_config::AgentConfig::from_prompt("test");
    if bash_only {
        agent.set_bash_tools(Some(vec!["fs_read".into()]));
    } else {
        agent.set_use_tools(Some(vec!["fs_read".into()]));
    }
    Arc::new(ConfigLock::new(Config {
        tools: Tools::init_from_mcp(Some(vec![
            make_decl_with_templates("fs_read", None, None),
            make_decl_with_templates("fs_write", None, None),
        ])),
        agent: Some(crate::config::agent::Agent::new(agent)),
        ..Config::default()
    }))
}

pub(super) async fn round_context(
    config: &GlobalConfig,
    input: &crate::config::Input,
) -> ToolEvalContext {
    let instance_id = harnx_core::instance::ServerScope::new();
    let abort = create_abort_signal();
    let context = build_round_eval_context(
        &ToolRoundParams {
            config,
            instance_id: &instance_id,
            input,
            completion: CompletionText {
                output: "",
                thought: None,
            },
            abort_signal: &abort,
            working_dir: None,
            prepare_handoff_fn: None,
            pending_async_context: None,
            tool_loop_guard: None,
        },
        None,
        None,
    )
    .await;
    Arc::try_unwrap(context).unwrap_or_else(|_| panic!("round context unexpectedly shared"))
}

async fn call(context: &ToolEvalContext, name: &str) -> ToolResult {
    harnx_engine::tool::eval_tool_calls(
        context,
        vec![ToolCall::new(name.into(), json!({}), None, None)],
        &create_abort_signal(),
    )
    .await
    .unwrap()
    .remove(0)
}

#[tokio::test]
async fn completion_snapshot_rejects_registered_tools_and_provider_aliases() {
    let config = selected_config(false);
    let mut input = crate::config::input::from_str(&config, "test", None);
    use crate::client::Client;
    let client = crate::test_utils::MockClient::builder().build();
    crate::config::input::prepare_completion_data(
        &mut input,
        &config,
        client.model(),
        false,
        &client,
    )
    .unwrap();
    // Selection changes after the request must not broaden this completion.
    config
        .write()
        .agent
        .as_mut()
        .unwrap()
        .set_use_tools(Some(vec!["*".into()]));
    let mut context = round_context(&config, &input).await;
    let provider = Arc::new(CatalogProvider(AtomicUsize::new(0)));
    context.providers.push(provider.clone());
    for name in [
        "fs_write",
        "read",
        "other__fs_read",
        "harnx_read_session_meta",
    ] {
        assert_eq!(
            call(&context, name).await.output["is_error"],
            true,
            "{name}"
        );
    }
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    assert_eq!(call(&context, "fs_read").await.output["ok"], true);
    assert_eq!(provider.0.load(Ordering::SeqCst), 1);
    assert!(context
        .render
        .as_ref()
        .unwrap()
        .decl_map
        .contains_key("fs_write"));
}

#[tokio::test]
async fn resumed_input_without_snapshot_uses_input_agent_selection() {
    let config = selected_config(false);
    let input = crate::config::input::from_str(&config, "test", None);
    assert!(input.resolved_tools.is_none());
    let mut context = round_context(&config, &input).await;
    context
        .providers
        .push(Arc::new(CatalogProvider(AtomicUsize::new(0))));
    assert_eq!(call(&context, "fs_write").await.output["is_error"], true);
    assert_eq!(call(&context, "fs_read").await.output["ok"], true);
}

#[tokio::test]
async fn empty_completion_snapshot_does_not_fall_back_to_current_selection() {
    let config = selected_config(false);
    let mut input = crate::config::input::from_str(&config, "test", None);
    use crate::client::Client;
    let client = crate::test_utils::MockClient::builder().build();
    config.write().tool_use = false;
    let data = crate::config::input::prepare_completion_data(
        &mut input,
        &config,
        client.model(),
        false,
        &client,
    )
    .unwrap();
    assert!(data.functions.is_none());
    config.write().tool_use = true;
    let mut context = round_context(&config, &input).await;
    context
        .providers
        .push(Arc::new(CatalogProvider(AtomicUsize::new(0))));
    assert_eq!(call(&context, "fs_read").await.output["is_error"], true);
    assert!(context.allowed_tool_names.is_empty());
}

#[tokio::test]
async fn synthesized_bash_requires_completion_advertisement() {
    let config = selected_config(true);
    let mut input = crate::config::input::from_str(&config, "test", None);
    // No snapshot is the resumed-input fallback: bash_tools still adds bash
    // even without use_tools, but does not admit direct inner-tool calls.
    let context = round_context(&config, &input).await;
    assert!(context.allowed_tool_names.contains("bash"));
    assert_eq!(call(&context, "fs_read").await.output["is_error"], true);
    // Build a fresh slot-backed Arc for the actual BashProvider call.
    let slot = crate::bash_provider::BashEvalContextSlot::new();
    let mut params = BuildToolEvalContextParams::new(&config, &context.instance_id);
    params.bash_context_slot = Some(slot.clone());
    let context = slot.install(build_tool_eval_context(params).await);
    let results = harnx_engine::tool::eval_tool_calls(
        &context,
        vec![ToolCall::new(
            "bash".into(),
            json!({"script": "echo selected"}),
            None,
            None,
        )],
        &create_abort_signal(),
    )
    .await
    .unwrap();
    assert_ne!(
        results[0].output["is_error"], true,
        "{:?}",
        results[0].output
    );
    input.resolved_tools = Some(vec![]);
    let context = round_context(&config, &input).await;
    assert_eq!(call(&context, "bash").await.output["is_error"], true);
}

#[tokio::test]
async fn unprepared_context_filters_render_catalog_and_honors_tool_use_false() {
    let config = selected_config(false);
    let instance_id = harnx_core::instance::ServerScope::new();
    let params = BuildToolEvalContextParams::new(&config, &instance_id)
        .with_agent_use_tools(Some("fs_read"));
    let mut context = build_tool_eval_context(params).await;
    context
        .providers
        .push(Arc::new(CatalogProvider(AtomicUsize::new(0))));
    assert_eq!(call(&context, "fs_write").await.output["is_error"], true);
    assert_eq!(call(&context, "fs_read").await.output["ok"], true);
    config.write().tool_use = false;
    let input = crate::config::input::from_str(&config, "test", None);
    let context = round_context(&config, &input).await;
    assert!(context.allowed_tool_names.is_empty());
    assert_eq!(call(&context, "fs_read").await.output["is_error"], true);
}

/// A prepared synthetic declaration owns its helper catalog even if the live
/// agent changes before dispatch; raw aliases must not take over that name.
#[tokio::test]
async fn prepared_synthetic_bash_keeps_catalog_and_dispatch_reservation() {
    use crate::client::Client;
    let config = selected_config(true);
    let mut input = crate::config::input::from_str(&config, "test", None);
    let client = crate::test_utils::MockClient::builder().build();
    crate::config::input::prepare_completion_data(
        &mut input,
        &config,
        client.model(),
        false,
        &client,
    )
    .unwrap();
    config
        .write()
        .agent
        .as_mut()
        .unwrap()
        .set_bash_tools(Some(vec![]));
    let slot = crate::bash_provider::BashEvalContextSlot::new();
    let instance = harnx_core::instance::ServerScope::new();
    let mut params = BuildToolEvalContextParams::new(&config, &instance);
    params.model_input = Some(&input);
    params.bash_context_slot = Some(slot.clone());
    let raw_bash = Arc::new(CatalogProvider(AtomicUsize::new(0)));
    params.extra_base_providers.push(raw_bash.clone());
    let context = slot.install(build_tool_eval_context(params).await);
    assert!(context.providers[0].has_tool("bash"));
    let results = harnx_engine::tool::eval_tool_calls(
        &context,
        vec![ToolCall::new(
            "bash".into(),
            json!({"script": "fs_read"}),
            None,
            None,
        )],
        &create_abort_signal(),
    )
    .await
    .unwrap();
    assert_ne!(results[0].output["is_error"], true, "{:?}", results[0]);
    assert_eq!(
        raw_bash.0.load(Ordering::SeqCst),
        1,
        "only inner fs_read ran"
    );
    assert!(results[0].output.to_string().contains("fs_read"));
}

#[tokio::test]
async fn cold_discovery_excludes_script_colliding_with_raw_alias() -> anyhow::Result<()> {
    use anyhow::Context;
    let server = crate::nats_test_common::spawn_nats_server()
        .await?
        .context("nats-server required")?;
    let client = async_nats::connect(server.url()).await?;
    let provider = NatsToolProvider::snapshot_test_provider(
        &client,
        vec![("read", "fs", "read")],
        vec![make_decl_with_templates("fs_read", None, None)],
        Vec::new(),
    )
    .await?;
    assert!(provider.has_tool("read"));
    let config = config_with_script_tools(&["read", "probe_read"]);
    let mut agent = harnx_core::agent_config::AgentConfig::from_prompt("test");
    agent.set_use_tools(Some(vec!["*".into()]));
    config.write().agent = Some(crate::config::agent::Agent::new(agent));
    let input = crate::config::input::from_str(&config, "test", None);
    assert!(config.read().nats_served_tool_names.read().is_empty());
    assert!(config.read().nats_tool_declarations_snapshot().is_empty());
    let slot = crate::bash_provider::BashEvalContextSlot::new();
    let instance = harnx_core::instance::ServerScope::new();
    let mut params =
        BuildToolEvalContextParams::new(&config, &instance).with_agent_use_tools(Some("*"));
    params.model_input = Some(&input);
    params.bash_context_slot = Some(slot.clone());
    let context =
        slot.install(build_tool_eval_context_with_provider(params, Arc::new(provider)).await);
    assert!(!context.allowed_tool_names.contains("read"));
    assert!(context.allowed_tool_names.contains("probe_read"));
    assert!(!context
        .render
        .as_ref()
        .unwrap()
        .decl_map
        .contains_key("read"));
    assert_eq!(call(&context, "read").await.output["is_error"], true);
    assert!(config.read().nats_served_tool_names.read().is_empty());
    Ok(())
}

/// Collision-disabled local definitions must not hide the selected base tool.
#[tokio::test]
async fn bash_keeps_base_helper_when_local_script_collision_is_disabled() {
    use crate::client::Client;
    let config = selected_config(true);
    config
        .write()
        .set_script_tool_definitions(&[script_tool_definition("fs_read")])
        .unwrap();
    let mut input = crate::config::input::from_str(&config, "test", None);
    let client = crate::test_utils::MockClient::builder().build();
    crate::config::input::prepare_completion_data(
        &mut input,
        &config,
        client.model(),
        false,
        &client,
    )
    .unwrap();
    let instance = harnx_core::instance::ServerScope::new();
    for mode in ["prepared", "fallback", "operator"] {
        let mut round_input = input.clone();
        if mode == "fallback" {
            round_input.resolved_tools = None;
        }
        let slot = crate::bash_provider::BashEvalContextSlot::new();
        let mut params = BuildToolEvalContextParams::new(&config, &instance);
        params.model_input = Some(&round_input);
        params.bash_context_slot = Some(slot.clone());
        if mode == "operator" {
            params.command_bash = Some(crate::bash_provider::CommandBashInputs {
                inner_declarations: vec![make_decl_with_templates("fs_read", None, None)],
            });
        }
        let base = Arc::new(CatalogProvider(AtomicUsize::new(0)));
        params.extra_base_providers.push(base.clone());
        let context = slot.install(build_tool_eval_context(params).await);
        let results = harnx_engine::tool::eval_tool_calls(
            &context,
            vec![ToolCall::new(
                "bash".into(),
                json!({"script": "fs_read"}),
                None,
                None,
            )],
            &create_abort_signal(),
        )
        .await
        .unwrap();
        assert_ne!(
            results[0].output["is_error"], true,
            "{mode}: {:?}",
            results[0]
        );
        assert_eq!(base.0.load(Ordering::SeqCst), 1, "{mode}");
        assert!(
            results[0].output.to_string().contains("fs_read"),
            "{mode}: {:?}",
            results[0]
        );
    }
}
