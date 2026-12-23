//! A round that fails partway keeps the results its calls already recorded.
use super::*;

const FAILURE: &str = "probe server broke";

/// `work` succeeds and `broken` fails its whole round.
struct PartlyBroken;

#[async_trait]
impl Toolset for PartlyBroken {
    fn name(&self) -> &str {
        "probe"
    }

    fn tools(&self) -> Vec<ToolSpec> {
        ["work", "broken"]
            .into_iter()
            .map(|name| ToolSpec {
                name: name.into(),
                description: "Do some work".into(),
                input_schema: json!({"type": "object"}),
                cancellation_guarantee: Default::default(),
                idempotent_hint: true,
                read_only_hint: true,
                timeout_secs: None,
                meta: None,
            })
            .collect()
    }

    async fn invoke(
        &self,
        name: &str,
        args: serde_json::Value,
        _: tokio_util::sync::CancellationToken,
    ) -> std::result::Result<serde_json::Value, ToolInvokeError> {
        match name {
            "work" => Ok(json!({"done": args["item"]})),
            _ => Err(ToolInvokeError::Fatal(FAILURE.into())),
        }
    }
}

fn call(name: &str, id: &str) -> ToolCall {
    ToolCall::new(name.into(), json!({"item": id}), Some(id.into()), None)
}

/// Run a round of `calls` that fails, and return its `ToolResults` entry's
/// outputs by call ID with its handoff selection. The round is one the
/// durable interaction path owns, so each call records its own completion.
async fn failed_round_results(
    harness: &RoundHarness,
    calls: Vec<ToolCall>,
) -> Result<(
    std::collections::HashMap<String, serde_json::Value>,
    Option<String>,
)> {
    let lease = no_middleware::install_worker_sink(harness).await?;
    let input = harness.input();
    let seq = harness
        .config
        .write()
        .append_session_tool_calls(&input, "working", None, &calls)?
        .context("persisted ToolCalls sequence")?;
    harness
        .log()
        .append_event_async(&SessionLogEntry::SuspensionReady {
            tool_round_seq: seq,
            pending: vec![],
            fence_token: lease.fence_token(),
        })
        .await?;
    let error = harness
        .run_round(calls, ToolRoundPersistence::ExistingCalls { seq })
        .await
        .expect_err("the broken call fails its round");
    assert!(format!("{error:#}").contains(FAILURE), "{error:#}");
    lease.release().await?;
    let entries = harness.log().load_events_async().await?;
    entries
        .into_iter()
        .find_map(|(_, entry)| match entry {
            SessionLogEntry::ToolResults {
                results,
                handoff_selection,
                ..
            } => Some((
                results
                    .into_iter()
                    .map(|result| (result.id.unwrap_or_default(), result.output))
                    .collect(),
                handoff_selection,
            )),
            _ => None,
        })
        .context("the failed round has a ToolResults entry")
}

fn assert_failed(output: &serde_json::Value) {
    let error = output["error"].as_str().unwrap_or_default();
    assert!(error.contains(FAILURE), "{output}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_round_keeps_the_results_already_recorded() -> Result<()> {
    let Some(harness) = RoundHarness::start_with_toolset(PartlyBroken, "____probe").await? else {
        return Ok(());
    };

    let (outputs, _) = failed_round_results(
        &harness,
        vec![
            call("probe_work", "first"),
            call("probe_broken", "broken"),
            call("probe_work", "last"),
        ],
    )
    .await?;

    assert_eq!(outputs.len(), 3, "one result per call: {outputs:?}");
    for id in ["first", "last"] {
        assert_eq!(outputs[id], json!({"done": id}), "{outputs:?}");
    }
    assert_failed(&outputs["broken"]);
    harness.stop().await;
    Ok(())
}

/// The failure ends the turn before a handoff in the same round transfers
/// control, so the transcript must not say it did, nor select it for recovery
/// to dispatch later.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_round_does_not_commit_a_recorded_handoff() -> Result<()> {
    // The handoff tool exists only for an agent the config directory holds.
    let config_dir = tempfile::tempdir()?;
    let agents = config_dir.path().join("agents");
    std::fs::create_dir(&agents)?;
    std::fs::write(agents.join("target.md"), "---\n---\nTake over.\n")?;
    let _config_dir = crate::worker::EnvGuard::set(
        "HARNX_CONFIG_DIR",
        config_dir.path().to_str().context("UTF-8 temp dir")?,
    );
    let Some(harness) = RoundHarness::start_with_toolset(PartlyBroken, "____probe").await? else {
        return Ok(());
    };

    let (outputs, handoff_selection) = failed_round_results(
        &harness,
        vec![
            ToolCall::new(
                "target_session_handoff".into(),
                json!({"prompt": "take over", "session_id": "next"}),
                Some("handoff".into()),
                None,
            ),
            call("probe_broken", "broken"),
        ],
    )
    .await?;

    assert!(
        harness
            .log()
            .load_events_async()
            .await?
            .iter()
            .any(|(_, entry)| matches!(entry,
                SessionLogEntry::ToolCallCompleted { tool_call_id, result, .. }
                    if tool_call_id == "handoff" && result.output["is_error"] != true)),
        "the handoff must have been recorded as a success"
    );
    assert_eq!(handoff_selection, None);
    assert_failed(&outputs["handoff"]);
    assert_failed(&outputs["broken"]);
    harness.stop().await;
    Ok(())
}
