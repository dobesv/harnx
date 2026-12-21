//! `max_compactions_without_input` (#319): a turn that keeps compacting
//! without new outside input stops before its next model call, and new input
//! (a fresh prompt or text folded into the running turn) starts the count
//! again.

use super::*;
use crate::client::MessageContent;
use crate::test_utils::{MockClient, MockTurnBuilder};
use harnx_core::message::Message;

const TOOL: &str = "stamp";

/// A session that compacts before every tool-continuation round, with a
/// tool whose output differs on every call so no repetition guard fires.
fn compacting_config(limit: usize) -> GlobalConfig {
    compacting_config_with_log(limit).0
}

fn compacting_config_with_log(
    limit: usize,
) -> (
    GlobalConfig,
    Arc<crate::config::session::MemorySessionLogSink>,
) {
    let tool: harnx_core::script_tool::ScriptToolDefinition = serde_json::from_value(json!({
        "name": TOOL,
        "description": "Prints a timestamp.",
        "parameters": {"type": "object", "properties": {}, "additionalProperties": false},
        // Script tools run in-process under BashKit, whose `date` builtin
        // maps GNU `%N` to nanoseconds on every OS; the host `date` is never
        // invoked.
        "bash": "date +%s%N"
    }))
    .unwrap();
    let mut config = Config::default();
    config
        .set_script_tool_definitions(&[tool])
        .expect("the test tool resolves");
    config.use_tools = Some(vec![TOOL.to_string()]);
    config.stream = false;
    config.compress_threshold = 1;
    config.max_compactions_without_input = limit;
    let mut session = crate::config::session::new(&config, "compaction-limit", None).unwrap();
    let log = crate::config::session::attach_shared_memory_log(&mut session);
    config.session = Some(session);
    (Arc::new(ConfigLock::new(config)), log)
}

/// Model requests seen so far: every message's text, per call.
type Requests = Arc<Mutex<Vec<Vec<String>>>>;

/// A model that calls the tool on each of its first `tool_calls` requests,
/// then answers.
fn tool_calling_model(requests: &Requests, tool_calls: usize) -> AgentCallFn {
    let requests = Arc::clone(requests);
    Arc::new(move |input, config, _abort| {
        let requests = Arc::clone(&requests);
        let texts = crate::config::input::build_messages(input, config).map(|messages| {
            messages
                .iter()
                .map(|message| message.content.to_text())
                .collect::<Vec<_>>()
        });
        Box::pin(async move {
            let texts = texts?;
            let n = {
                let mut requests = requests.lock().unwrap();
                requests.push(texts);
                requests.len() - 1
            };
            let calls = if n < tool_calls {
                vec![ToolCall::new(
                    TOOL.to_string(),
                    json!({}),
                    Some(format!("stamp_{n}")),
                    None,
                )]
            } else {
                vec![]
            };
            Ok(("".into(), None, calls, CompletionTokenUsage::default()))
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

fn summarizer_calls(mock: &MockClient) -> usize {
    mock.conversation_history().conversation_history.len()
}

fn count(config: &GlobalConfig) -> u64 {
    config
        .read()
        .session
        .as_ref()
        .unwrap()
        .compactions_since_prompt
}

fn set_count(config: &GlobalConfig, value: u64) {
    config
        .write()
        .session
        .as_mut()
        .unwrap()
        .compactions_since_prompt = value;
}

fn assert_limit_stop(error: &anyhow::Error, limit: u64, compactions: u64) {
    let text = format!("{error:#}");
    let terminal = crate::terminated_result::parse_compaction_limit_terminal(&text)
        .unwrap_or_else(|| panic!("not a compaction-limit stop: {text}"));
    assert_eq!((terminal.limit, terminal.compactions), (limit, compactions));
}

/// The session replayed from its own log, as a resumed worker would load it.
fn replayed_count(log: &crate::config::session::MemorySessionLogSink) -> u64 {
    crate::config::session::replay_log_entries_for_external(&log.entries(), "replayed", false)
        .expect("the log replays")
        .compactions_since_prompt
}

/// A tool-round continuation: the turn resumes with no new outside input.
fn resumed_input(config: &GlobalConfig) -> Input {
    let mut input = crate::config::input::from_str(config, "keep researching", None)
        .merge_tool_results("tool prose".into(), None, vec![]);
    input.outside_input = Some(false);
    input
}

async fn run(ctx: &AgentLoopContext, input: Input) -> Result<LoopResult> {
    harnx_core::sink::with_agent_event_sink(
        Arc::new(CollectingSink::default()),
        run_agent_loop(ctx, input),
    )
    .await
}

/// (a) With limit 2 the call after the first compaction goes through and
/// the round that compacts a second time stops before its model call. The
/// count survives the compactions' re-logged prompt rows, live and replayed.
#[tokio::test]
async fn stops_before_the_model_call_after_the_nth_compaction() {
    let (config, log) = compacting_config_with_log(2);
    let mock = summarizer(4);
    let _mock = TestStateGuard::new(Some(mock.clone())).await;
    let requests = Requests::default();
    let ctx = make_test_context(
        config.clone(),
        tool_calling_model(&requests, 10),
        no_op_tool_round(),
    );
    let input = crate::config::input::from_str(&config, "keep researching", None);

    let error = run(&ctx, input).await.err().expect("the turn stops");

    assert_limit_stop(&error, 2, 2);
    assert_eq!(
        requests.lock().unwrap().len(),
        2,
        "fresh round + one after 1st"
    );
    assert_eq!(summarizer_calls(&mock), 2);
    assert_eq!(count(&config), 2);
    assert_eq!(replayed_count(&log), 2);
}

/// (b) An unset (zero) limit never stops a turn.
#[tokio::test]
async fn zero_limit_never_stops() {
    {
        let config = compacting_config(0);
        let mock = summarizer(4);
        let _mock = TestStateGuard::new(Some(mock.clone())).await;
        let requests = Requests::default();
        let ctx = make_test_context(
            config.clone(),
            tool_calling_model(&requests, 3),
            no_op_tool_round(),
        );
        let input = crate::config::input::from_str(&config, "keep researching", None);

        let result = run(&ctx, input).await.expect("no limit applies");

        assert!(matches!(result, LoopResult::Completed));
        assert_eq!(requests.lock().unwrap().len(), 4);
        assert_eq!(count(&config), 3);
    }
}

/// (d), (p) A fresh local prompt at the limit isn't rejected: it resets the
/// count before any check and reaches the model.
#[tokio::test]
async fn fresh_prompt_at_the_limit_resets_and_reaches_the_model() {
    let config = compacting_config(1);
    let mock = summarizer(0);
    let _mock = TestStateGuard::new(Some(mock.clone())).await;
    set_count(&config, 5);
    let requests = Requests::default();
    let ctx = make_test_context(
        config.clone(),
        tool_calling_model(&requests, 0),
        no_op_tool_round(),
    );
    let input = crate::config::input::from_str(&config, "a new question", None);

    let result = run(&ctx, input).await.expect("new input runs");

    assert!(matches!(result, LoopResult::Completed));
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert_eq!(count(&config), 0);
}

/// Folds `text` into the round after the `after`-th tool round, the way a
/// frontend delivers a message typed while the turn runs.
fn injecting_tool_round(
    after: usize,
    inject: impl Fn(&mut Input) + Send + Sync + 'static,
) -> OnToolRoundFn {
    let rounds = Arc::new(AtomicUsize::new(0));
    let inject = Arc::new(inject);
    Arc::new(move |input, _results| {
        let round = rounds.fetch_add(1, Ordering::SeqCst) + 1;
        let inject = Arc::clone(&inject);
        Box::pin(async move {
            if round == after {
                inject(input);
            }
            Ok(())
        })
    })
}

/// (d), (p) Local text injected mid-turn resets the count when the next
/// round logs it. The fold round's own preflight compaction is logged before
/// the injected row, so it counts toward the old input, live as in replay;
/// the turn then gets two more compactions, so it makes four model calls
/// instead of two.
#[tokio::test]
async fn injected_local_text_resets_the_count() {
    let (config, log) = compacting_config_with_log(2);
    let mock = summarizer(5);
    let _mock = TestStateGuard::new(Some(mock.clone())).await;
    let requests = Requests::default();
    let ctx = make_test_context(
        config.clone(),
        tool_calling_model(&requests, 10),
        injecting_tool_round(2, |input| {
            input.set_injected_user_text("also check the tests".into())
        }),
    );
    let input = crate::config::input::from_str(&config, "keep researching", None);

    let error = run(&ctx, input).await.err().expect("the turn stops");

    assert_limit_stop(&error, 2, 2);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests[2]
        .iter()
        .any(|text| text == "also check the tests"));
    // Without the reset the turn would stop at the next round's start after
    // two compactions. With it, the fold round compacts (counted before the
    // injected row) and so do the two rounds after it.
    assert_eq!(summarizer_calls(&mock), 4);
    // Resetting at round start instead would count the fold round's
    // compaction live (stopping one call earlier) while replay, which sees
    // its `Compress` before the injected row, would not.
    assert_eq!(count(&config), replayed_count(&log));
}

/// Injected local text that arrives once the count already sits at the limit
/// still reaches the model: the round that folds it is a delivery round, so
/// the start-of-round check lets it through and resets the count. The same
/// continuation without the text stops before the model call
/// (`exhausted_resumed_turn_stops_without_summarizer_or_model_call`).
#[tokio::test]
async fn injected_local_text_at_the_limit_reaches_the_model() {
    let config = compacting_config(1);
    let mock = summarizer(0);
    let _mock = TestStateGuard::new(Some(mock.clone())).await;
    set_count(&config, 1);
    config.write().compress_threshold = 0;
    let requests = Requests::default();
    let ctx = make_test_context(
        config.clone(),
        tool_calling_model(&requests, 0),
        no_op_tool_round(),
    );
    let mut input = resumed_input(&config);
    input.set_injected_user_text("look at the failing test".into());

    run(&ctx, input)
        .await
        .expect("the injected text reaches the model");

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0]
        .iter()
        .any(|text| text == "look at the failing test"));
    assert_eq!(count(&config), 0, "the injected text resets the count");
}

/// (d) Steering a worker folds with its durable id resets the count too;
/// (m) the same row without an id does not.
#[tokio::test]
async fn folded_steering_resets_only_with_a_durable_id() {
    for (id, expected_calls, expected_compactions) in [(Some("steer-1"), 3, 3), (None, 2, 2)] {
        let config = compacting_config(2);
        let mock = summarizer(5);
        let _mock = TestStateGuard::new(Some(mock.clone())).await;
        let requests = Requests::default();
        let ctx = make_test_context(
            config.clone(),
            tool_calling_model(&requests, 10),
            injecting_tool_round(2, move |input| {
                let mut message =
                    Message::new(MessageRole::User, MessageContent::Text("steer here".into()));
                message.id = id.map(str::to_string);
                input.set_injected_user_messages(vec![message]);
                // As a worker folds them: the rows are already in the log,
                // so the round doesn't append them again.
                input.skip_user_log_append = true;
            }),
        );
        let input = crate::config::input::from_str(&config, "keep researching", None);

        let error = run(&ctx, input).await.err().expect("the turn stops");

        assert_limit_stop(&error, 2, 2);
        assert_eq!(requests.lock().unwrap().len(), expected_calls, "id={id:?}");
        assert_eq!(summarizer_calls(&mock), expected_compactions, "id={id:?}");
    }
}

/// (j), (f) A resumed turn (no new input) that is already at the limit
/// stops before preflight compaction calls the summarizer and before any
/// model call.
#[tokio::test]
async fn exhausted_resumed_turn_stops_without_summarizer_or_model_call() {
    let config = compacting_config(2);
    let mock = summarizer(0);
    let _mock = TestStateGuard::new(Some(mock.clone())).await;
    set_count(&config, 2);
    let requests = Requests::default();
    let ctx = make_test_context(
        config.clone(),
        tool_calling_model(&requests, 10),
        no_op_tool_round(),
    );
    let input = resumed_input(&config);

    let error = run(&ctx, input).await.err().expect("the turn stops");

    assert_limit_stop(&error, 2, 2);
    assert_eq!(summarizer_calls(&mock), 0, "no summarizer call");
    assert!(requests.lock().unwrap().is_empty(), "no turn-model call");
    assert_eq!(count(&config), 2);
}

/// (f) An approval continuation gets no fresh allowance, even when the
/// turn input it resumes was derived from newly admitted messages.
#[tokio::test]
async fn hitl_continuation_at_the_limit_stops() {
    let config = compacting_config(1);
    config.write().compress_threshold = 0;
    let call = ToolCall::new(TOOL.to_string(), json!({}), Some("call-1".into()), None);
    {
        let mut guard = config.write();
        let session = guard.session.as_mut().unwrap();
        session.compactions_since_prompt = 1;
        session.messages.push(
            Message::new(MessageRole::User, MessageContent::Text("prompt".into())).with_log_seq(1),
        );
        session.messages.push(
            Message::new(
                MessageRole::Tool,
                MessageContent::ToolCalls(harnx_core::message::MessageContentToolCalls::new(
                    vec![ToolResult::new(call.clone(), json!({}))],
                    "calling tool".into(),
                    None,
                )),
            )
            .with_log_seq(2),
        );
    }
    let requests = Requests::default();
    let ctx = make_test_context(
        config.clone(),
        tool_calling_model(&requests, 0),
        no_op_tool_round(),
    );
    let mut input = crate::config::input::from_str(&config, "prompt", None);
    input.outside_input = Some(true);
    let round = PendingToolRound {
        seq: 2,
        output: "calling tool".into(),
        thought: None,
        calls: vec![call],
    };
    let decisions = vec![ToolApprovalDecision {
        tool_call_id: "call-1".into(),
        approved: false,
        reason: Some("denied".into()),
    }];

    let error = harnx_core::sink::with_agent_event_sink(
        Arc::new(CollectingSink::default()),
        continue_agent_loop_from_tool_round(&ctx, input, round, decisions, Default::default()),
    )
    .await
    .err()
    .expect("the continuation stops");

    assert_limit_stop(&error, 1, 1);
    assert!(requests.lock().unwrap().is_empty());
}

/// Before stopping, the loop asks the transport whether admitted input is
/// waiting unfolded; if so it lets this call through so the next round can
/// fold it.
#[tokio::test]
async fn unfolded_input_reported_by_the_probe_defers_the_stop() {
    let config = compacting_config(1);
    let mock = summarizer(0);
    let _mock = TestStateGuard::new(Some(mock.clone())).await;
    set_count(&config, 1);
    let requests = Requests::default();
    let mut ctx = make_test_context(
        config.clone(),
        tool_calling_model(&requests, 0),
        no_op_tool_round(),
    );
    let probes = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&probes);
    ctx.pending_input_probe = Some(Arc::new(move || {
        seen.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { true })
    }));
    config.write().compress_threshold = 0;
    let input = resumed_input(&config);

    run(&ctx, input).await.expect("the call goes through");

    assert_eq!(requests.lock().unwrap().len(), 1);
    assert!(probes.load(Ordering::SeqCst) >= 1);
}

/// (k) Manual compaction and post-turn maintenance compaction share the
/// pipeline and both count; the next fresh prompt resets before any check.
#[tokio::test]
async fn manual_and_maintenance_compactions_count_and_a_new_prompt_resets() {
    let config = compacting_config(1);
    let mock = summarizer(2);
    let _mock = TestStateGuard::new(Some(mock.clone())).await;
    let seed = |config: &GlobalConfig| {
        let mut guard = config.write();
        let session = guard.session.as_mut().unwrap();
        for text in ["old question", "old answer"] {
            session.messages.push(Message::new(
                MessageRole::User,
                MessageContent::Text(text.repeat(200)),
            ));
        }
    };
    seed(&config);
    Config::compact_session(&config).await.unwrap();
    assert_eq!(count(&config), 1, "manual compaction counts");

    seed(&config);
    Config::maybe_compact_session(config.clone());
    for _ in 0..200 {
        if !config.read().session.as_ref().unwrap().compressing() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(count(&config), 2, "maintenance compaction counts");

    let requests = Requests::default();
    let ctx = make_test_context(
        config.clone(),
        tool_calling_model(&requests, 0),
        no_op_tool_round(),
    );
    let input = crate::config::input::from_str(&config, "next question", None);
    run(&ctx, input).await.expect("new prompt runs");
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert_eq!(count(&config), 0);
}

const RESUME_TEXT: &str = "background task finished";

/// A model that calls the tool once, then answers. With `queue` set it
/// queues pending async context while answering, so the turn resumes with it.
fn answering_model(
    requests: &Requests,
    queue: Option<Arc<tokio::sync::Mutex<Option<String>>>>,
) -> AgentCallFn {
    let requests = Arc::clone(requests);
    Arc::new(move |_input, _config, _abort| {
        let requests = Arc::clone(&requests);
        let queue = queue.clone();
        Box::pin(async move {
            let n = {
                let mut requests = requests.lock().unwrap();
                requests.push(vec![]);
                requests.len() - 1
            };
            if n == 0 {
                let call = ToolCall::new(TOOL.to_string(), json!({}), Some("stamp_0".into()), None);
                return Ok(("".into(), None, vec![call], CompletionTokenUsage::default()));
            }
            if n == 1 {
                if let Some(queue) = queue {
                    *queue.lock().await = Some(RESUME_TEXT.to_string());
                }
            }
            Ok(("done".into(), None, vec![], CompletionTokenUsage::default()))
        })
    })
}

/// A Stop-hook or pending-context resume brings no outside input, so neither
/// the live count nor a replay after a restart starts again at the user row
/// the resume logs. Replay must never count lower than the live turn did, or
/// a crash would hand the turn a fresh allowance.
async fn assert_resume_row_keeps_the_replayed_count(stop_hook: bool) {
    let (config, log) = compacting_config_with_log(10);
    if stop_hook {
        let mut hooks = harnx_core::hooks::HooksConfig::default();
        hooks.stop = harnx_core::hooks::EventHooksList {
            entries: vec![harnx_core::hooks::EventHookEntry::Full(
                harnx_core::hooks::EventHookDefinition {
                    name: "keep-going".into(),
                    source: harnx_core::middleware::MiddlewareSourceConfig::Bash {
                        bash: format!("resume \"{RESUME_TEXT}\""),
                    },
                    tools: vec![],
                    fetch: vec![],
                    timeout: std::time::Duration::from_secs(30),
                    on_error: harnx_core::hooks::EventHookOnError::Allow,
                },
            )],
        };
        config.write().data.hooks = Some(Box::new(hooks));
    }
    let mock = summarizer(6);
    let _mock = TestStateGuard::new(Some(mock.clone())).await;
    let requests = Requests::default();
    let queue = (!stop_hook).then(|| Arc::new(tokio::sync::Mutex::new(None)));
    let mut ctx = make_test_context(
        config.clone(),
        answering_model(&requests, queue.clone()),
        no_op_tool_round(),
    );
    ctx.max_resume = Some(1);
    ctx.pending_async_context = queue;
    let input = crate::config::input::from_str(&config, "keep researching", None);

    run(&ctx, input).await.expect("the turn finishes");

    assert_eq!(
        requests.lock().unwrap().len(),
        3,
        "tool round, answer, resume"
    );
    let resume_ids: Vec<String> = log
        .entries()
        .iter()
        .filter_map(|(_, entry)| match entry {
            harnx_core::session::SessionLogEntry::Message {
                id: Some(id),
                content,
                ..
            } if content.to_text() == RESUME_TEXT => Some(id.clone()),
            _ => None,
        })
        .collect();
    assert!(
        !resume_ids.is_empty()
            && resume_ids
                .iter()
                .all(|id| harnx_core::runtime_note::is_turn_resume_message_id(id)),
        "the resume row carries a turn-resume id: {resume_ids:?}"
    );
    let live = count(&config);
    assert_eq!(live, 1, "the tool round compacted before the resume");
    assert_eq!(replayed_count(&log), live);
}

#[tokio::test]
async fn pending_context_resume_row_keeps_the_replayed_count() {
    assert_resume_row_keeps_the_replayed_count(false).await;
}

#[tokio::test]
async fn stop_hook_resume_row_keeps_the_replayed_count() {
    let _guard = SINK_LOCK.lock().await;
    assert_resume_row_keeps_the_replayed_count(true).await;
}
