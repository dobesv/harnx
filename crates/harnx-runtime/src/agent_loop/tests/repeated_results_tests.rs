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

    let stop = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<RepetitionStop>())
        .unwrap_or_else(|| panic!("unexpected error: {error:#}"));
    assert_eq!(stop.0.source, RepetitionSource::RepeatedResults);

    let outputs = source_outputs(&config);
    let is_pointer = |output: &serde_json::Value| output["loop_guard"] == json!("unchanged");
    let bodies = outputs.iter().filter(|output| !is_pointer(output)).count();
    let pointers = outputs.iter().filter(|output| is_pointer(output)).count();
    assert_eq!(
        (bodies, pointers),
        (2, 4),
        "the body is sent once, once more after a compaction, and then only pointed to: {outputs:#?}"
    );
    assert_eq!(model_calls.load(Ordering::SeqCst), 6);
    assert!(
        summaries.conversation_history().conversation_history.len() >= 2,
        "the scenario must compact between fetches"
    );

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
