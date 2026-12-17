//! A research turn that fetches the same large source again after every
//! compaction: the body comes back once more, then as a pointer, and the turn
//! ends instead of cycling between fetching and compacting.

use super::*;
use crate::client::MessageContent;
use crate::test_utils::{MockClient, MockTurnBuilder};
use harnx_core::loop_guard::{RepetitionSource, RepetitionStop};

const SOURCE_TOOL: &str = "read_source";

/// A session whose every tool round is followed by a compaction, with a tool
/// that returns the same large text on every call.
fn research_config() -> GlobalConfig {
    let source: harnx_core::script_tool::ScriptToolDefinition = serde_json::from_value(json!({
        "name": SOURCE_TOOL,
        "description": "Returns a pinned source file.",
        "parameters": {
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"],
            "additionalProperties": false
        },
        "bash": "for i in $(seq 1 300); do echo \"line $i of a source file pinned to one commit\"; done"
    }))
    .unwrap();
    let mut config = Config::default();
    config
        .set_script_tool_definitions(&[source])
        .expect("the test tool resolves");
    config.use_tools = Some(vec![
        SOURCE_TOOL.to_string(),
        crate::session_history::TOOL_NAME.to_string(),
    ]);
    config.stream = false;
    config.compress_threshold = 1;
    let mut session = crate::config::session::new(&config, "research", None).unwrap();
    crate::config::session::attach_memory_log(&mut session);
    config.session = Some(session);
    Arc::new(ConfigLock::new(config))
}

/// A model that asks for the same source on every call, up to `limit`.
fn refetching_model(calls: &Arc<AtomicUsize>, limit: usize) -> AgentCallFn {
    let counter = calls.clone();
    Arc::new(move |_input, _config, _abort| {
        let counter = counter.clone();
        Box::pin(async move {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let calls = if n < limit {
                vec![ToolCall::new(
                    SOURCE_TOOL.to_string(),
                    json!({"path": "src/lib.rs"}),
                    Some(format!("fetch_{n}")),
                    None,
                )]
            } else {
                vec![]
            };
            Ok((String::new(), None, calls, CompletionTokenUsage::default()))
        })
    })
}

fn summarizer(turns: usize) -> Arc<MockClient> {
    let mut builder = MockClient::builder();
    for _ in 0..turns {
        builder = builder.add_turn(MockTurnBuilder::new().add_text_chunk("Summary.").build());
    }
    Arc::new(builder.build())
}

/// Checks that `error` is the result guard's stop, reached after six model
/// calls with compactions between them: two full results, then four marked
/// `mark`. Returns every result the source call got, oldest first.
fn assert_stopped_after(
    error: &anyhow::Error,
    config: &GlobalConfig,
    mark: &str,
    model_calls: &AtomicUsize,
    summaries: &MockClient,
) -> Vec<serde_json::Value> {
    let stop = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<RepetitionStop>())
        .unwrap_or_else(|| panic!("unexpected error: {error:#}"));
    assert_eq!(stop.0.source, RepetitionSource::RepeatedResults);
    let outputs = source_outputs(config);
    let marked = outputs
        .iter()
        .filter(|output| output["loop_guard"] == json!(mark))
        .count();
    assert_eq!(
        (outputs.len() - marked, marked),
        (2, 4),
        "two full results, then only `{mark}` markers: {outputs:#?}"
    );
    assert_eq!(model_calls.load(Ordering::SeqCst), 6);
    assert!(
        summaries.conversation_history().conversation_history.len() >= 2,
        "the scenario must compact between calls"
    );
    outputs
}

/// Every result the session holds for the source tool, oldest first.
fn source_outputs(config: &GlobalConfig) -> Vec<serde_json::Value> {
    let config = config.read();
    let session = config.session.as_ref().unwrap();
    let mut seen = std::collections::HashSet::new();
    session
        .compressed_messages
        .iter()
        .chain(&session.messages)
        .filter_map(|message| match &message.content {
            MessageContent::ToolCalls(round) => Some(&round.tool_results),
            _ => None,
        })
        .flatten()
        .filter(|result| seen.insert(result.call.id.clone()))
        .map(|result| result.output.clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn refetching_one_source_after_every_compaction_ends_the_turn() {
    let _sink_guard = SINK_LOCK.lock().await;
    let summaries = summarizer(40);
    let _mock = crate::client::TestStateGuard::new(Some(summaries.clone())).await;
    let config = research_config();
    let model_calls = Arc::new(AtomicUsize::new(0));
    // A backstop so a broken guard fails the assertions instead of hanging.
    let call_fn = refetching_model(&model_calls, 30);

    let ctx = make_test_context(config.clone(), call_fn, no_op_tool_round());
    let input = crate::config::input::from_str(&config, "research the source", None);
    let Err(error) = run_agent_loop(&ctx, input).await else {
        panic!("the guard must end a turn that only refetches what it has");
    };

    // The body is sent once, once more after a compaction, then only
    // pointed to.
    let outputs = assert_stopped_after(&error, &config, "unchanged", &model_calls, &summaries);

    // The second body says it is a repeat; the pointers say how to read it.
    let reread = outputs[1].to_string();
    assert!(
        reread.contains("[harnx] Same result as before compaction"),
        "{reread}"
    );
    let note = harnx_core::loop_guard::pointer_note(&outputs[2]).unwrap();
    assert!(note.contains(crate::session_history::TOOL_NAME), "{note}");
    assert!(
        note.contains("\\\"call_id\\\":\\\"fetch_1\\\"")
            || note.contains("\"call_id\":\"fetch_1\""),
        "{note}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn with_the_setting_off_every_fetch_returns_the_body() {
    let _sink_guard = SINK_LOCK.lock().await;
    let summaries = summarizer(40);
    let _mock = crate::client::TestStateGuard::new(Some(summaries)).await;
    let config = research_config();
    {
        let mut guard = config.write();
        guard.loop_detection.repeated_results = false;
        // The call guard would stop this loop on its own.
        guard.loop_detection.tool_calls = false;
    }
    let call_fn = refetching_model(&Arc::default(), 6);

    let ctx = make_test_context(config.clone(), call_fn, no_op_tool_round());
    let input = crate::config::input::from_str(&config, "research the source", None);
    run_agent_loop(&ctx, input)
        .await
        .expect("no guard, no stop");

    let outputs = source_outputs(&config);
    assert_eq!(outputs.len(), 6);
    assert!(outputs.iter().all(
        |output| output.get("loop_guard").is_none() && !output.to_string().contains("[harnx]")
    ));
}

/// A research session whose log lives on `broker`, seeded with one large
/// result (call id `seed`) the model can read back with the history tool.
async fn history_research_config(
    broker: &crate::nats_test_common::NatsServerHandle,
) -> anyhow::Result<GlobalConfig> {
    let mut config = Config {
        nats_routing: crate::config::NatsRouting::Cluster("history-test".into()),
        nats_servers: vec![serde_json::from_value(
            json!({"name": "history-test", "url": broker.url()}),
        )?],
        ..Default::default()
    };
    config.use_tools = Some(vec![crate::session_history::TOOL_NAME.to_string()]);
    config.stream = false;
    config.compress_threshold = 1;
    let mut session = crate::config::session::new(&config, "research", None)?;
    crate::config::session::attach_memory_log(&mut session);
    let js = config.nats_jetstream("history-test").await?;
    // A session log needs its canonical metadata record first, as session
    // startup creates it; without one the log reads as orphaned.
    let metadata = crate::nats_session_metadata::SessionMetadata::new(
        session.id(),
        crate::nats_session_metadata::SessionInitializer::inline(
            "test",
            Default::default(),
            Default::default(),
        ),
    );
    metadata.validate_storage_key(&session.storage_key())?;
    crate::nats_session_metadata::SessionMetadataStore::ensure(&js, 1)
        .await?
        .create(&metadata)
        .await?
        .ok_or_else(|| anyhow::anyhow!("create test session"))?;
    let log =
        crate::nats_session_log::NatsSessionLog::new_with_replicas(js, metadata.storage_key(), 1);
    let body: String = (0..400)
        .map(|number| format!("line {number:05} of a source file pinned to one commit\n"))
        .collect();
    log.append_event_async(&harnx_core::session::SessionLogEntry::ToolCalls {
        text: String::new(),
        thought: None,
        calls: vec![ToolCall::new(
            SOURCE_TOOL.into(),
            json!({"path": "src/lib.rs"}),
            Some("seed".into()),
            None,
        )],
        timestamp: None,
        fence_token: None,
    })
    .await?;
    log.append_event_async(&harnx_core::session::SessionLogEntry::ToolResults {
        handoff_selection: None,
        results: vec![harnx_core::session::ToolOutput {
            id: Some("seed".into()),
            name: SOURCE_TOOL.into(),
            output: json!(body),
            markdown: None,
            content: Vec::new(),
            user_surfaces: Vec::new(),
            switch_agent: None,
            coalesce_key: None,
        }],
        timestamp: None,
    })
    .await?;
    config.session = Some(session);
    Ok(Arc::new(ConfigLock::new(config)))
}

/// Sets the active session's compaction threshold.
fn set_session_threshold(config: &GlobalConfig, threshold: usize) {
    if let Some(session) = config.write().session.as_mut() {
        session.compress_threshold = Some(threshold);
    }
}

/// A model that reads the seeded result back from history on every call.
/// Each call lifts the session's threshold, so the read it asks for isn't
/// held to the 4 KiB floor of a session past its threshold; the tool round
/// hook in the test lowers it again so the session compacts after the round.
fn history_rereading_model(
    config: &GlobalConfig,
    calls: &Arc<AtomicUsize>,
    limit: usize,
) -> AgentCallFn {
    let counter = calls.clone();
    let config = config.clone();
    Arc::new(move |_input, _config, _abort| {
        let counter = counter.clone();
        set_session_threshold(&config, 1_000_000);
        Box::pin(async move {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let calls = if n < limit {
                vec![ToolCall::new(
                    crate::session_history::TOOL_NAME.to_string(),
                    json!({"call_id": "seed", "index_min": 0}),
                    Some(format!("history_{n}")),
                    None,
                )]
            } else {
                vec![]
            };
            Ok((String::new(), None, calls, CompletionTokenUsage::default()))
        })
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_rereading_one_history_result_after_every_compaction_ends_the_turn(
) -> anyhow::Result<()> {
    let _sink_guard = SINK_LOCK.lock().await;
    let Some(broker) = crate::nats_test_common::spawn_nats_server().await? else {
        anyhow::bail!("nats-server required");
    };
    let summaries = summarizer(40);
    let _mock = crate::client::TestStateGuard::new(Some(summaries.clone())).await;
    let config = history_research_config(&broker).await?;
    let model_calls = Arc::new(AtomicUsize::new(0));
    // A backstop so a broken guard fails the assertions instead of hanging.
    let call_fn = history_rereading_model(&config, &model_calls, 30);
    let compact_after: OnToolRoundFn = {
        let config = config.clone();
        Arc::new(move |_merged, _results| {
            set_session_threshold(&config, 1);
            Box::pin(async { Ok(()) })
        })
    };

    let ctx = make_test_context(config.clone(), call_fn, compact_after);
    let input = crate::config::input::from_str(&config, "research the source", None);
    let Err(error) = run_agent_loop(&ctx, input).await else {
        anyhow::bail!("the guard must end a turn that only rereads what it has");
    };
    // The rows are sent once, once more after a compaction, then withheld.
    let outputs = assert_stopped_after(&error, &config, "withheld", &model_calls, &summaries);
    assert!(outputs
        .iter()
        .all(|output| output["loop_guard"] != json!("unchanged")));
    let reread = outputs[1].to_string();
    assert!(
        reread.contains("[harnx] Same history read as before compaction"),
        "{reread}"
    );
    assert!(outputs[1].to_string().contains("line 00100"));
    assert!(!outputs[2].to_string().contains("line 00100"));
    Ok(())
}
