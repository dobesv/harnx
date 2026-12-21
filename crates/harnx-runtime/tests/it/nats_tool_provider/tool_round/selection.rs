//! Prepared and resumed Bash catalogs must agree with script dispatch.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Default)]
struct BashCollisionToolset {
    helper_calls: Arc<AtomicUsize>,
    raw_bash_calls: Arc<AtomicUsize>,
    raw_wrap_calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl Toolset for BashCollisionToolset {
    fn name(&self) -> &str {
        "probe"
    }

    fn tools(&self) -> Vec<harnx_toolset::ToolSpec> {
        ["helper", "bash", "wrap"]
            .into_iter()
            .map(|name| harnx_toolset::ToolSpec {
                name: name.into(),
                description: "Record which tool ran".into(),
                input_schema: json!({"type": "object", "properties": {}}),
                idempotent_hint: true,
                read_only_hint: true,
                timeout_secs: None,
                meta: None,
                cancellation_guarantee: Default::default(),
            })
            .collect()
    }

    async fn invoke(
        &self,
        name: &str,
        _arguments: serde_json::Value,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<serde_json::Value, harnx_toolset::ToolInvokeError> {
        match name {
            "helper" => self.helper_calls.fetch_add(1, Ordering::SeqCst),
            "bash" => self.raw_bash_calls.fetch_add(1, Ordering::SeqCst),
            "wrap" => self.raw_wrap_calls.fetch_add(1, Ordering::SeqCst),
            _ => unreachable!(),
        };
        Ok(json!({"ran": name}))
    }
}

async fn cold_bash_harness() -> Result<Option<(RoundHarness, BashCollisionToolset)>> {
    let toolset = BashCollisionToolset::default();
    let Some(harness) = RoundHarness::start_with_toolset(toolset.clone(), "____probe").await?
    else {
        return Ok(None);
    };
    {
        let mut config = harness.config.write();
        let session = config.session.as_mut().unwrap();
        session.set_use_tools(Some(vec![]));
        session.set_bash_tools(Some(vec!["probe_helper".into()]));
        assert!(config.nats_tool_declarations.read().is_empty());
        assert!(config.nats_served_tool_names.read().is_empty());
        assert!(!config.bash_tools_active(), "live config is still cold");
    }
    assert!(harness.input().resolved_tools.is_none());
    Ok(Some((harness, toolset)))
}

fn synthetic_bash_call() -> ToolCall {
    ToolCall::new(
        "bash".into(),
        json!({"script": "probe_helper"}),
        Some("synthetic-bash".into()),
        None,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn cold_resume_synthetic_bash_runs_discovered_helper_not_raw_alias() -> Result<()> {
    let Some((harness, toolset)) = cold_bash_harness().await? else {
        return Ok(());
    };
    harness
        .run_round(
            vec![synthetic_bash_call()],
            ToolRoundPersistence::AppendCalls,
        )
        .await?;
    assert_eq!(toolset.helper_calls.load(Ordering::SeqCst), 1);
    assert_eq!(toolset.raw_bash_calls.load(Ordering::SeqCst), 0);
    assert!(harness.journaled_round("synthetic-bash").await?.is_none());
    let entries = harness.log().load_events_async().await?;
    let result = entries
        .iter()
        .find_map(|(_, entry)| match entry {
            SessionLogEntry::ToolResults { results, .. } => results.first(),
            _ => None,
        })
        .context("persisted synthetic Bash result")?;
    assert_ne!(result.output["is_error"], true, "{result:?}");
    assert!(result.output.to_string().contains("helper"), "{result:?}");
    // Building the round must not warm or alter the live config's catalog.
    assert!(harness
        .config
        .read()
        .nats_tool_declarations
        .read()
        .is_empty());
    harness.stop().await;
    Ok(())
}

/// Missing execution state must return an error, never hand the reserved name
/// to a later provider, even though that provider really serves the raw alias.
#[tokio::test(flavor = "multi_thread")]
async fn cold_resume_without_script_slot_never_falls_through_to_raw_bash() -> Result<()> {
    let Some((harness, toolset)) = cold_bash_harness().await? else {
        return Ok(());
    };
    let input = harness.input();
    let mut params =
        harnx_runtime::tool::BuildToolEvalContextParams::new(&harness.config, &harness.instance_id);
    params.model_input = Some(&input);
    let context = harnx_runtime::tool::build_tool_eval_context(params).await;
    assert!(context.allowed_tool_names.contains("bash"));
    assert!(context.providers[0].has_tool("bash"));
    assert!(context.providers[1..]
        .iter()
        .any(|provider| provider.has_tool("bash")));
    let results = harnx_runtime::tool::eval_tool_calls(
        &context,
        vec![synthetic_bash_call()],
        &create_abort_signal(),
    )
    .await?;
    assert_eq!(results[0].output["is_error"], true, "{:?}", results[0]);
    assert_eq!(toolset.helper_calls.load(Ordering::SeqCst), 0);
    assert_eq!(toolset.raw_bash_calls.load(Ordering::SeqCst), 0);
    harness.stop().await;
    Ok(())
}

/// Capture local helpers before round discovery introduces a raw `wrap` alias.
/// Keep another local helper to exercise both partial and total displacement.
async fn prepared_bash_helper_drift(keep_report: bool) -> Result<()> {
    let toolset = BashCollisionToolset::default();
    let harness = RoundHarness::start_with_toolset(toolset.clone(), "____probe")
        .await?
        .context("nats-server required")?;
    let names = if keep_report {
        vec!["wrap", "wrap_report"]
    } else {
        vec!["wrap"]
    };
    {
        let mut config = harness.config.write();
        let definitions = names
            .iter()
            .map(|name| {
                serde_json::from_value(json!({
                    "name": name,
                    "description": "Local helper",
                    "parameters": {"type": "object", "properties": {}},
                    "bash": "echo local-helper-ran"
                }))
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        config.set_script_tool_definitions(&definitions)?;
        let session = config.session.as_mut().unwrap();
        session.set_use_tools(Some(vec![]));
        session.set_bash_tools(Some(names.iter().map(|name| (*name).to_owned()).collect()));
        assert!(config.nats_tool_declarations.read().is_empty());
        assert!(config.nats_served_tool_names.read().is_empty());
    }
    let mut input = harness.input();
    // Same snapshot captured by prepare_completion_data, before tool discovery.
    input.resolved_tools = Some(harness.config.read().select_tools(input.agent()).unwrap());
    let captured = &input.resolved_tools.as_ref().unwrap()[0];
    assert_eq!(captured.name, "bash");
    assert_eq!(
        captured
            .prompt
            .as_ref()
            .unwrap()
            .inner_tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        names
    );
    let slot = harnx_runtime::bash_provider::BashEvalContextSlot::new();
    let mut params =
        harnx_runtime::tool::BuildToolEvalContextParams::new(&harness.config, &harness.instance_id);
    params.model_input = Some(&input);
    params.bash_context_slot = Some(slot.clone());
    let context = slot.install(harnx_runtime::tool::build_tool_eval_context(params).await);
    assert!(context.allowed_tool_names.contains("bash"));
    assert!(context.providers[0].has_tool("bash"));
    assert!(context.providers[1..]
        .iter()
        .any(|provider| provider.has_tool("wrap")));
    assert!(context.providers[1..]
        .iter()
        .any(|provider| provider.has_tool("bash")));
    for (script, succeeds) in [
        ("wrap", false),
        ("echo reserved-shell", true),
        ("wrap_report", keep_report),
    ] {
        let results = harnx_runtime::tool::eval_tool_calls(
            &context,
            vec![ToolCall::new(
                "bash".into(),
                json!({"script": script}),
                Some(format!("drift-{script}")),
                None,
            )],
            &create_abort_signal(),
        )
        .await?;
        assert_eq!(
            results[0].output["is_error"] == true,
            !succeeds,
            "{script}: {:?}",
            results[0]
        );
        if succeeds {
            let marker = if script == "wrap_report" {
                "local-helper-ran"
            } else {
                "reserved-shell"
            };
            assert!(
                results[0].output.to_string().contains(marker),
                "{:?}",
                results[0]
            );
        }
    }
    assert_eq!(toolset.raw_wrap_calls.load(Ordering::SeqCst), 0);
    assert_eq!(toolset.raw_bash_calls.load(Ordering::SeqCst), 0);
    harness.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_bash_rejects_displaced_local_helper() -> Result<()> {
    prepared_bash_helper_drift(true).await
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_bash_reserves_dispatch_when_all_helpers_displaced() -> Result<()> {
    prepared_bash_helper_drift(false).await
}
