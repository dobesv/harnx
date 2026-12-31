//! Large tool results compact inside the shared loop, not after losing a turn.
use super::*;
use harnx_core::event::{AgentEvent, AgentEventSink, ContentBlock, ModelEvent, SessionEvent};
use harnx_core::message::{Message, MessageContent, MessageRole};
use harnx_runtime::agent_loop::{run_agent_loop, AgentCallFn};
use harnx_runtime::test_utils::{MockClient, MockTurnBuilder};
use std::sync::Mutex;

struct LargeOutput;

#[async_trait]
impl Toolset for LargeOutput {
    fn name(&self) -> &str {
        "large"
    }

    fn tools(&self) -> Vec<ToolSpec> {
        vec![ToolSpec {
            name: "large_output".into(),
            description: "Return a large test result".into(),
            input_schema: json!({"type": "object"}),
            cancellation_guarantee: Default::default(),
            idempotent_hint: true,
            read_only_hint: true,
            timeout_secs: None,
            meta: None,
        }]
    }

    async fn invoke(
        &self,
        _: &str,
        args: serde_json::Value,
        _: tokio_util::sync::CancellationToken,
    ) -> std::result::Result<serde_json::Value, ToolInvokeError> {
        let repeat = args["repeat"].as_u64().unwrap_or(2500) as usize;
        let text = format!("round {} ", args["round"]).repeat(repeat);
        Ok(json!({"content": [{"type": "text", "text": text}]}))
    }
}

#[derive(Default)]
struct Events(Mutex<Vec<AgentEvent>>);

impl AgentEventSink for Events {
    fn emit(&self, event: AgentEvent) {
        self.0.lock().unwrap().push(event);
    }
}

type Requests = Arc<Mutex<Vec<Vec<Message>>>>;

fn model(requests: &Requests) -> AgentCallFn {
    let requests = requests.clone();
    Arc::new(move |input, config, _| {
        let messages = harnx_runtime::config::input::build_messages(input, config);
        let requests = requests.clone();
        Box::pin(async move {
            let mut requests = requests.lock().unwrap();
            let round = requests.len();
            requests.push(messages?);
            let calls = if round < 2 {
                vec![ToolCall::new(
                    "large_large_output".into(),
                    json!({"round": round}),
                    Some(format!("call-{round}")),
                    None,
                )]
            } else {
                vec![]
            };
            Ok(("Finished".into(), None, calls, Default::default()))
        })
    })
}

fn assert_compacted_request(requests: &Requests) {
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let last = requests.last().unwrap();
    assert_eq!(
        last.iter()
            .filter(|m| m.content.to_text() == "what time is it")
            .count(),
        1
    );
    let rounds: Vec<_> = last
        .iter()
        .filter_map(|m| match &m.content {
            MessageContent::ToolCalls(calls) => {
                Some(calls.tool_results[0].call.id.as_deref().unwrap())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        rounds,
        ["call-1"],
        "dropped results must not return from Input.tool_calls"
    );
}

fn assert_single_compaction(events: &Events) {
    let events = events.0.lock().unwrap();
    let lifecycle: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Session(SessionEvent::CompactingStarted { .. }) => Some("started"),
            AgentEvent::Session(SessionEvent::CompactingCompleted { .. }) => Some("completed"),
            AgentEvent::Session(SessionEvent::CompactingFailed { .. }) => Some("failed"),
            _ => None,
        })
        .collect();
    assert_eq!(lifecycle, ["started", "completed"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn large_tool_results_compact_mid_turn_and_finish_without_post_turn_compaction() -> Result<()>
{
    let Some(harness) = RoundHarness::start_with_toolset(LargeOutput, "____large").await? else {
        return Ok(());
    };
    let summarizer = Arc::new(
        MockClient::builder()
            .add_turn(MockTurnBuilder::new().add_text_chunk("Summary.").build())
            .build(),
    );
    let _mock = harnx_runtime::client::TestStateGuard::new(Some(summarizer.clone())).await;
    harness.config.write().stream = false;
    // Keep one canonical tool round below the threshold and two above it.
    harness.config.write().compress_threshold = 15_000;
    let requests = Requests::default();
    let mut ctx = harness.loop_context();
    ctx.call_fn = Some(model(&requests));
    let events = Arc::new(Events::default());
    let result = harnx_core::sink::with_agent_event_sink(
        events.clone(),
        run_agent_loop(&ctx, harness.input()),
    )
    .await?;
    assert!(matches!(result, LoopResult::Completed));
    assert_compacted_request(&requests);
    assert_single_compaction(&events);
    assert_finished_session(&harness.config, &summarizer);
    Ok(())
}

fn assert_finished_session(config: &GlobalConfig, summarizer: &MockClient) {
    assert_eq!(
        summarizer.conversation_history().conversation_history.len(),
        1
    );
    let guard = config.read();
    let session = guard.session.as_ref().unwrap();
    assert!(!session.need_compress(guard.compress_threshold));
    assert_eq!(
        session.messages.last().unwrap().role,
        MessageRole::Assistant
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_overflow_after_tool_round_compacts_then_retries_without_restoring_results(
) -> Result<()> {
    let Some(harness) = RoundHarness::start_with_toolset(LargeOutput, "____large").await? else {
        return Ok(());
    };
    let mock = overflow_client();
    let _mock = harnx_runtime::client::TestStateGuard::new(Some(mock.clone())).await;
    harness.config.write().stream = false;
    harness.config.write().compress_threshold = 0;
    let mut ctx = harness.loop_context();
    ctx.call_fn = None;
    let events = Arc::new(Events::default());
    let result = harnx_core::sink::with_agent_event_sink(
        events.clone(),
        run_agent_loop(&ctx, harness.input()),
    )
    .await?;
    assert!(matches!(result, LoopResult::Completed));
    assert_single_compaction(&events);
    assert_overflow_retry(&mock);
    Ok(())
}

/// The live text of the turn, in order: what frontends show as the agent's reply.
fn live_reply(events: &Events) -> String {
    let events = events.0.lock().unwrap();
    let blocks = events.iter().filter_map(|event| match event {
        AgentEvent::Model(ModelEvent::MessageChunk { blocks })
        | AgentEvent::Model(ModelEvent::ThoughtChunk { blocks }) => Some(blocks),
        _ => None,
    });
    blocks
        .flatten()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// The reply and the summary come from the same client through the same loop.
#[tokio::test(flavor = "multi_thread")]
async fn a_compaction_summary_is_not_part_of_the_live_reply() -> Result<()> {
    for stream in [true, false] {
        let Some(harness) = RoundHarness::start_with_toolset(LargeOutput, "____large").await?
        else {
            return Ok(());
        };
        let mock = overflow_client();
        let _mock = harnx_runtime::client::TestStateGuard::new(Some(mock.clone())).await;
        harness.config.write().stream = stream;
        harness.config.write().compress_threshold = 0;
        let mut ctx = harness.loop_context();
        ctx.call_fn = None;
        let events = Arc::new(Events::default());
        let result = harnx_core::sink::with_agent_event_sink(
            events.clone(),
            run_agent_loop(&ctx, harness.input()),
        )
        .await?;
        assert!(matches!(result, LoopResult::Completed));
        assert_single_compaction(&events);
        assert_overflow_retry(&mock);

        assert_eq!(live_reply(&events), if stream { "Finished" } else { "" });
        assert_only_the_cost_of_the_summary_shows(&events);
        harness.stop().await;
    }
    Ok(())
}

fn assert_only_the_cost_of_the_summary_shows(events: &Events) {
    let events = events.0.lock().unwrap();
    let text_of_summary = events
        .iter()
        .find(|event| format!("{event:?}").contains("Summar"));
    assert!(text_of_summary.is_none(), "{text_of_summary:?}");
    let costs = events.iter().filter(|event| {
        matches!(event, AgentEvent::Model(ModelEvent::Usage { input, .. }) if *input == SUMMARY_INPUT_TOKENS)
    });
    assert_eq!(costs.count(), 1);
}

const SUMMARY_INPUT_TOKENS: u64 = 4321;

fn summary_turn() -> harnx_runtime::test_utils::MockTurn {
    MockTurnBuilder::new()
        .add_thought_chunk("Summarizing. ")
        .add_text_chunk("Summary.")
        .add_usage(harnx_client::StreamingUsage {
            input_tokens: Some(SUMMARY_INPUT_TOKENS),
            output_tokens: Some(2),
            ..Default::default()
        })
        .build()
}

fn overflow_client() -> Arc<MockClient> {
    Arc::new(
        MockClient::builder()
            .add_turn(
                MockTurnBuilder::new()
                    .add_tool_call_with_id(
                        "large_large_output",
                        json!({"round": 0}),
                        "overflow-call-0",
                    )
                    .build(),
            )
            .add_turn(
                MockTurnBuilder::new()
                    .add_tool_call_with_id(
                        "large_large_output",
                        json!({"round": 1}),
                        "overflow-call-1",
                    )
                    .build(),
            )
            .add_turn(
                MockTurnBuilder::new()
                    .add_error(
                        harnx_core::error::LlmError {
                            status: 400,
                            message: "prompt is too long".into(),
                            retry_after: None,
                        }
                        .into(),
                    )
                    .build(),
            )
            .add_turn(summary_turn())
            .add_turn(MockTurnBuilder::new().add_text_chunk("Finished").build())
            .build(),
    )
}

fn assert_overflow_retry(mock: &MockClient) {
    let history = mock.conversation_history();
    assert_eq!(history.conversation_history.len(), 5);
    let retry = &history.conversation_history[4].messages;
    assert_eq!(
        retry
            .iter()
            .filter(|message| message.content.to_text() == "what time is it")
            .count(),
        1
    );
    let rounds: Vec<_> = retry
        .iter()
        .filter_map(|message| match &message.content {
            MessageContent::ToolCalls(calls) => calls.tool_results[0].call.id.as_deref(),
            _ => None,
        })
        .collect();
    assert_eq!(
        rounds,
        ["overflow-call-1"],
        "archived round must not return from Input.tool_calls"
    );
}

const COMPACT_TOOL: &str = "harnx_agent_session_compact";
const COMPACT_NOTES: &str = "Goal: report the time. Both large reads are done. Next: answer.";

/// Two reads, each over the default 8000-token recent allowance so neither
/// stays verbatim, then the agent compacts in `notes` mode on its own and
/// finishes.
fn compacting_model(requests: &Requests) -> AgentCallFn {
    compacting_model_in(requests, json!(null))
}

/// [`compacting_model`], compacting in `mode`.
fn compacting_model_in(requests: &Requests, mode: serde_json::Value) -> AgentCallFn {
    let requests = requests.clone();
    Arc::new(move |input, config, _| {
        let messages = harnx_runtime::config::input::build_messages(input, config);
        let requests = requests.clone();
        let mode = mode.clone();
        Box::pin(async move {
            let mut requests = requests.lock().unwrap();
            let round = requests.len();
            requests.push(messages?);
            let calls = match round {
                0 | 1 => vec![ToolCall::new(
                    "large_large_output".into(),
                    json!({"round": round, "repeat": 10_000}),
                    Some(format!("call-{round}")),
                    None,
                )],
                2 => vec![ToolCall::new(
                    COMPACT_TOOL.into(),
                    json!({"notes": COMPACT_NOTES, "mode": mode}),
                    Some("compact-1".into()),
                    None,
                )],
                _ => vec![],
            };
            Ok(("Finished".into(), None, calls, Default::default()))
        })
    })
}

/// An agent that may compact itself: a soft threshold low enough for two
/// large reads to pass the tool's gate, a hard one far above them.
fn compacting_agent() -> harnx_runtime::config::agent::Agent {
    let front = format!(
        "---\ncompact_notice_tokens: 4000\ncompress_threshold: 1000000\nuse_tools:\n  \
         - large_large_output\n  - {COMPACT_TOOL}\n  - harnx_agent_session_history_read\n---\nYou time things.\n"
    );
    harnx_runtime::config::agent::Agent::new(
        harnx_core::agent_config::AgentConfig::from_markdown("timer", &front).unwrap(),
    )
}

fn holds_call(entry: &SessionLogEntry, id: &str) -> bool {
    match entry {
        SessionLogEntry::ToolCalls { calls, .. } => {
            calls.iter().any(|call| call.id.as_deref() == Some(id))
        }
        SessionLogEntry::ToolResults { results, .. } => results
            .iter()
            .any(|result| result.id.as_deref() == Some(id)),
        _ => false,
    }
}

/// The compact tool through the real provider stack on a broker log: the
/// call's results are durable before `Compress`, the compact round is
/// re-logged after it, and replaying the log rebuilds the session the turn
/// ended with.
#[tokio::test(flavor = "multi_thread")]
async fn agent_compaction_logs_results_then_compress_then_the_kept_round() -> Result<()> {
    let harness = RoundHarness::start_with_toolset(LargeOutput, "____large")
        .await?
        .context("nats-server is required for this test")?;
    harness.config.write().stream = false;
    harness.config.write().compress_threshold = 1_000_000;
    harness.config.write().agent = Some(compacting_agent());
    let requests = Requests::default();
    let mut ctx = harness.loop_context();
    ctx.call_fn = Some(compacting_model(&requests));
    let events = Arc::new(Events::default());
    let result = harnx_core::sink::with_agent_event_sink(
        events.clone(),
        run_agent_loop(&ctx, harness.input()),
    )
    .await?;
    assert!(matches!(result, LoopResult::Completed));
    assert_single_compaction(&events);

    // The request after the compaction: the archived reads are gone and the
    // compact round closes it.
    let requests = requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 4);
    let next = &requests[3];
    let text: Vec<String> = next.iter().map(|m| m.content.to_text()).collect();
    assert!(!text.iter().any(|t| t.contains("round ")), "{text:#?}");
    let MessageContent::ToolCalls(last) = &next.last().unwrap().content else {
        panic!("the request ends with the compact round: {next:#?}");
    };
    assert_eq!(last.tool_results.len(), 1);
    assert_eq!(last.tool_results[0].call.id.as_deref(), Some("compact-1"));
    assert_eq!(last.tool_results[0].call.arguments["notes"], COMPACT_NOTES);

    // Durable order: ToolResults → Compress → re-logged prompt and round.
    let entries = harness.log().load_events_async().await?;
    let kinds: Vec<&SessionLogEntry> = entries.iter().map(|(_, entry)| entry).collect();
    let compress = kinds
        .iter()
        .position(|entry| matches!(entry, SessionLogEntry::Compress { .. }))
        .context("a Compress entry")?;
    assert_eq!(
        kinds
            .iter()
            .filter(|entry| matches!(entry, SessionLogEntry::Compress { .. }))
            .count(),
        1
    );
    let results = kinds
        .iter()
        .position(|entry| {
            matches!(entry, SessionLogEntry::ToolResults { .. }) && holds_call(entry, "compact-1")
        })
        .context("the compact call's results")?;
    assert!(results < compress, "{kinds:#?}");
    let relogged: Vec<&&SessionLogEntry> = kinds[compress + 1..]
        .iter()
        .filter(|entry| {
            matches!(
                entry,
                SessionLogEntry::ToolCalls { .. } | SessionLogEntry::ToolResults { .. }
            )
        })
        .collect();
    assert!(
        matches!(relogged.as_slice(), [calls, results]
            if matches!(calls, SessionLogEntry::ToolCalls { .. }) && holds_call(calls, "compact-1")
                && matches!(results, SessionLogEntry::ToolResults { .. })
                && holds_call(results, "compact-1")),
        "{relogged:#?}"
    );
    let SessionLogEntry::Compress { prompt } = kinds[compress] else {
        unreachable!();
    };
    assert!(prompt.contains("`compact-1`"), "{prompt}");

    // Replay rebuilds the transcript the turn ended with.
    let replayed = harnx_runtime::nats_session_log::load_session_from_entries(&entries, "replay")?;
    let shape = |messages: &[Message]| -> Vec<(MessageRole, serde_json::Value)> {
        messages
            .iter()
            .filter(|m| {
                !m.id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("timing-v1-"))
            })
            .map(|m| (m.role, serde_json::to_value(&m.content).unwrap()))
            .collect()
    };
    let live = harness.config.read().session.clone().unwrap();
    // The round record only lives while its round executes, so a finished
    // round's call can't pass the compact tool's live-round check later.
    assert!(live.executing_tool_round.is_none());
    assert_eq!(shape(&replayed.messages), shape(&live.messages));
    assert!(shape(&replayed.messages)
        .iter()
        .all(|(_, content)| !content.to_string().contains("round 1")));
    // Replay archives the whole old window (including originals of the
    // re-logged prompt and round), so it holds everything the live run
    // archived, among them both large reads.
    let archived = shape(&replayed.compressed_messages);
    for message in shape(&live.compressed_messages) {
        assert!(archived.contains(&message), "{message:#?}");
    }
    for round in ["round 0", "round 1"] {
        assert!(
            archived.iter().any(|(_, c)| c.to_string().contains(round)),
            "{round} archived"
        );
    }
    harness.stop().await;
    Ok(())
}

/// Forwards appends to the broker log until `Compress` lands, then fails
/// every later one: a crash between the barrier and re-logging what
/// compaction kept.
struct FailAfterCompress {
    inner: Arc<dyn SessionAppendSink>,
    compressed: std::sync::atomic::AtomicBool,
}

impl SessionAppendSink for FailAfterCompress {
    fn append(&self, entry: &SessionLogEntry) -> Result<u64> {
        use std::sync::atomic::Ordering;
        anyhow::ensure!(
            !self.compressed.load(Ordering::SeqCst),
            "injected failure: append after Compress"
        );
        let seq = self.inner.append(entry)?;
        if matches!(entry, SessionLogEntry::Compress { .. }) {
            self.compressed.store(true, Ordering::SeqCst);
        }
        Ok(seq)
    }

    fn interaction_session(
        &self,
    ) -> Option<harnx_runtime::interaction_checkpoint::live::InteractionSession> {
        self.inner.interaction_session()
    }

    fn validate_output(&self) -> Result<()> {
        self.inner.validate_output()
    }

    fn failure_is_fatal(&self) -> bool {
        self.inner.failure_is_fatal()
    }
}

/// An agent compaction whose re-log of the kept compact round fails after
/// `Compress` is durable. Reloading the broker log gives a pointer naming the
/// call, and reading the history by that call id returns the notes.
async fn recovers_notes_after_a_failure_past_compress(mode: serde_json::Value) -> Result<()> {
    let harness = RoundHarness::start_with_toolset(LargeOutput, "____large")
        .await?
        .context("nats-server is required for this test")?;
    harness.config.write().stream = false;
    harness.config.write().compress_threshold = 1_000_000;
    harness.config.write().agent = Some(compacting_agent());
    {
        let mut guard = harness.config.write();
        let session = guard.session.as_mut().unwrap();
        let inner = session
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.downcast_ref::<Arc<dyn SessionAppendSink>>())
            .context("the broker sink")?
            .clone();
        let failing: Arc<dyn SessionAppendSink> = Arc::new(FailAfterCompress {
            inner,
            compressed: Default::default(),
        });
        session.runtime = Some(Arc::new(failing));
    }
    let summarizer = Arc::new(
        MockClient::builder()
            .add_turn(
                MockTurnBuilder::new()
                    .add_text_chunk("Summary of the reads.")
                    .build(),
            )
            .build(),
    );
    let _mock = harnx_runtime::client::TestStateGuard::new(Some(summarizer.clone())).await;
    let requests = Requests::default();
    let mut ctx = harness.loop_context();
    ctx.call_fn = Some(compacting_model_in(&requests, mode.clone()));
    // The turn may end in error once the log stops taking appends; what
    // matters is what the broker holds.
    let _ = run_agent_loop(&ctx, harness.input()).await;

    let entries = harness.log().load_events_async().await?;
    let compress = entries
        .iter()
        .position(|(_, entry)| matches!(entry, SessionLogEntry::Compress { .. }))
        .context("Compress reached the broker")?;
    assert!(
        entries[compress + 1..].iter().all(|(_, entry)| !matches!(
            entry,
            SessionLogEntry::ToolCalls { .. } | SessionLogEntry::ToolResults { .. }
        )),
        "the kept round was not re-logged: {:#?}",
        &entries[compress..]
    );
    let summarized = summarizer.conversation_history().conversation_history.len();
    assert_eq!(
        summarized,
        usize::from(mode == json!("summarize")),
        "{mode}"
    );

    // Reload: the compaction summary sent ahead of the kept transcript names
    // the call (the re-logged round itself never made it to the log).
    let reloaded = harnx_runtime::nats_session_log::load_session_from_entries(&entries, "reload")?;
    let pointer = reloaded
        .compaction_summary
        .as_deref()
        .context("a compaction summary after reload")?;
    assert!(pointer.contains("`compact-1`"), "{pointer}");
    assert!(
        pointer.contains("harnx_agent_session_history_read"),
        "{pointer}"
    );
    if mode == json!("summarize") {
        assert!(pointer.contains("Summary of the reads."), "{pointer}");
    }
    assert!(!reloaded
        .messages
        .iter()
        .any(|message| message.content.to_text().contains("round 1 round 1")));

    // The history tool, reading the broker log by that call id, has the notes.
    let history =
        harnx_runtime::session_history::SessionHistoryProvider::new(harness.config.clone());
    let output = history
        .call_tool(
            harnx_runtime::session_history::TOOL_NAME,
            json!({"call_id": "compact-1"}),
            &create_abort_signal(),
        )
        .await
        .map_err(|error| match error {
            ToolError::Recoverable(error) | ToolError::Fatal(error) => error,
        })
        .context("history read")?;
    let text = output.value.to_string();
    assert!(text.contains(COMPACT_NOTES), "{text}");
    harness.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn notes_mode_recovers_the_notes_after_a_failure_past_compress() -> Result<()> {
    recovers_notes_after_a_failure_past_compress(json!(null)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn summarize_mode_recovers_the_notes_after_a_failure_past_compress() -> Result<()> {
    recovers_notes_after_a_failure_past_compress(json!("summarize")).await
}
