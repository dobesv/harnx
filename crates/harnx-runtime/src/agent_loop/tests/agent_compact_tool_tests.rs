//! `harnx_agent_session_compact` end to end in the agent loop: the model
//! calls the real built-in tool, the loop carries its typed request to the
//! next preflight, and that preflight compacts once.
use super::agent_compaction_tests::CaptureLog;
use super::*;
use crate::config::session_persistence::SessionAppendSink;
use crate::config::Agent;
use crate::session_compact_tool::{SCHEDULED_TEXT, TOOL_NAME};
use crate::session_history::TOOL_NAME as HISTORY_READ;
use crate::test_utils::session_replay::{reload_session, replayed_session};
use crate::test_utils::{MockClient, MockTurn, MockTurnBuilder};
use harnx_core::compaction_summary::display_summary;
use harnx_core::message::{Message, MessageContent};
use harnx_core::session::SessionLogEntry;
use serde_json::Value;

const PROMPT: &str = "Rename the parser module and keep the public API.";
const NOTES: &str = "Goal: rename parser. Files: src/parser.rs. Next: update callers.";
const NOTES_POINTER: &str = "The earlier conversation was compacted at your request.";

struct Setup {
    notice: Option<usize>,
    threshold: usize,
    tools: Vec<&'static str>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            notice: Some(4_000),
            threshold: 1_000_000,
            tools: vec![TOOL_NAME, HISTORY_READ],
        }
    }
}

fn logged_message(role: MessageRole, text: String) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some(format!("{role:?}:{}", &text[..text.len().min(16)])),
        role,
        content: MessageContent::Text(text),
        timestamp: None,
        fence_token: None,
    }
}

/// A session whose earlier work (about 13K estimated tokens) is all that
/// compaction can drop, logged to a capture sink like a durable session.
fn harness(setup: Setup) -> (GlobalConfig, Arc<CaptureLog>) {
    let mut front = String::from("---\n");
    if let Some(notice) = setup.notice {
        front.push_str(&format!("compact_notice_tokens: {notice}\n"));
    }
    front.push_str(&format!("compress_threshold: {}\n", setup.threshold));
    front.push_str("use_tools:\n");
    for tool in &setup.tools {
        front.push_str(&format!("  - {tool}\n"));
    }
    front.push_str("---\nYou are a test agent.\n");
    let agent = harnx_core::agent_config::AgentConfig::from_markdown("compactor", &front).unwrap();
    let mut config = Config {
        agent: Some(Agent::new(agent)),
        data: harnx_core::config_data::ConfigData {
            stream: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let log = Arc::new(CaptureLog::default());
    log.append(&logged_message(MessageRole::User, "Earlier request".into()))
        .unwrap();
    for n in 0..3 {
        log.append(&logged_message(
            MessageRole::Assistant,
            format!("{n} {}", "archived context ".repeat(1000)),
        ))
        .unwrap();
    }
    config.session = Some(replayed_session(
        &config,
        "agent-compact-tool",
        "You are a test agent.",
        &log.0.lock().unwrap(),
        log.clone(),
    ));
    (Arc::new(ConfigLock::new(config)), log)
}

fn compact_call(id: &str, mode: Value) -> MockTurn {
    MockTurnBuilder::new()
        .add_tool_call_with_id(TOOL_NAME, json!({"notes": NOTES, "mode": mode}), id)
        .build()
}

/// A tool no provider answers. Calling it makes an ordinary round with an
/// error result, entirely in process: the real history-read tool would open
/// the session's NATS log and could start or reach a local broker, which this
/// in-memory harness doesn't have.
const ORDINARY_TOOL: &str = "test_ordinary_tool";

/// An ordinary tool round whose call names the compact call and echoes its
/// notes, but never schedules anything.
fn ordinary_call(id: &str) -> MockTurn {
    MockTurnBuilder::new()
        .add_tool_call_with_id(
            ORDINARY_TOOL,
            json!({"call_id": "compact-1", "notes": NOTES}),
            id,
        )
        .build()
}

fn rejection(message: &str) -> MockTurn {
    MockTurnBuilder::new()
        .add_error(
            harnx_core::error::LlmError {
                status: 400,
                message: message.into(),
                retry_after: None,
            }
            .into(),
        )
        .build()
}

fn mock(turns: Vec<MockTurn>) -> Arc<MockClient> {
    let mut builder = MockClient::builder();
    for turn in turns {
        builder = builder.add_turn(turn);
    }
    Arc::new(builder.build())
}

fn context(config: &GlobalConfig) -> AgentLoopContext {
    let mut ctx = make_test_context(
        config.clone(),
        Arc::new(|_, _, _| unreachable!("MockClient answers")),
        no_op_tool_round(),
    );
    ctx.call_fn = None;
    ctx
}

/// Runs one turn; returns its result and the compaction lifecycle events.
async fn run_turn(ctx: &AgentLoopContext, prompt: &str) -> (Result<LoopResult>, Vec<&'static str>) {
    let input = crate::config::input::from_str(&ctx.config, prompt, None);
    let sink = Arc::new(CollectingSink::default());
    let result =
        harnx_core::sink::with_agent_event_sink(sink.clone(), run_agent_loop(ctx, input)).await;
    let lifecycle = sink.compaction_lifecycle();
    (result, lifecycle)
}

fn requests(mock: &MockClient) -> Vec<Vec<Message>> {
    mock.conversation_history()
        .conversation_history
        .iter()
        .map(|data| data.messages.clone())
        .collect()
}

/// The request without the turn's persisted timing and context-size notes,
/// which sit between the prompt and the compact round (a compaction keeps
/// them along with the prompt).
fn without_runtime_notes(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .filter(|message| {
            !message.id.as_deref().is_some_and(|id| {
                id.starts_with("timing-v1-")
                    || harnx_core::runtime_note::parse_context_size_note_id(id).is_some()
            })
        })
        .cloned()
        .collect()
}

fn text_of(messages: &[Message]) -> String {
    messages
        .iter()
        .map(|message| message.content.to_text())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The output the session log recorded for a call, from its latest
/// `ToolResults` entry (re-logged copies included).
fn logged_output(log: &CaptureLog, id: &str) -> Value {
    log.entries()
        .into_iter()
        .rev()
        .find_map(|entry| match entry {
            SessionLogEntry::ToolResults { results, .. } => results
                .into_iter()
                .find(|result| result.id.as_deref() == Some(id))
                .map(|result| result.output),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no logged result for {id}"))
}

fn assert_refused(log: &CaptureLog, id: &str, reason: &str) {
    let output = logged_output(log, id).to_string();
    assert!(output.contains(reason), "{output}");
    assert!(!output.contains(SCHEDULED_TEXT), "{output}");
}

/// A request's compact round: the last message, holding only that call
/// with the notes verbatim and the scheduled result.
fn assert_ends_with_compact_round(messages: &[Message], id: &str) {
    let MessageContent::ToolCalls(calls) = &messages.last().unwrap().content else {
        panic!("compact round expected last, got {messages:#?}");
    };
    assert_eq!(calls.tool_results.len(), 1);
    let result = &calls.tool_results[0];
    assert_eq!(result.call.id.as_deref(), Some(id));
    assert_eq!(result.call.arguments["notes"], NOTES);
    assert!(
        result.output.to_string().contains(SCHEDULED_TEXT),
        "{:?}",
        result.output
    );
}

/// (a) and (j): notes mode compacts once with no summarizer request; the next
/// request is system → pointer → kept prompt → compact round, and a reload
/// from the log reproduces it.
#[tokio::test]
async fn notes_mode_compacts_before_the_next_request() {
    let (config, log) = harness(Setup::default());
    let mock = mock(vec![
        compact_call("compact-1", Value::Null),
        MockTurn::with_text("done"),
    ]);
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, lifecycle) = run_turn(&context(&config), PROMPT).await;

    assert!(matches!(result.unwrap(), LoopResult::Completed));
    assert_eq!(lifecycle, ["started", "completed"]);
    let requests = requests(&mock);
    assert_eq!(requests.len(), 2, "no summarizer request in notes mode");
    assert!(text_of(&requests[0]).contains("archived context"));
    let prompts = log.compress_prompts();
    assert_eq!(prompts.len(), 1);
    let pointer = display_summary(&prompts[0]);
    assert!(pointer.starts_with(NOTES_POINTER), "{pointer}");
    assert!(pointer.contains("`compact-1`"), "{pointer}");

    let next = without_runtime_notes(&requests[1]);
    assert_eq!(next.len(), 4, "{next:#?}");
    assert_eq!(next[0].role, MessageRole::System);
    assert!(next[1].content.to_text().contains(pointer));
    assert_eq!(next[2].role, MessageRole::User);
    assert_eq!(next[2].content.to_text(), PROMPT);
    assert_ends_with_compact_round(&next, "compact-1");
    assert!(!text_of(&next).contains("archived context"));

    // Reloading the captured log gives the same next request.
    let follow_up = |config: &GlobalConfig| {
        let input = crate::config::input::from_str(config, "next question", None);
        let messages = crate::config::input::build_messages(&input, config).unwrap();
        messages
            .iter()
            .map(|message| (message.role, message.content.clone()))
            .collect::<Vec<_>>()
    };
    let before = follow_up(&config);
    reload(&config, &log);
    let after = follow_up(&config);
    assert_eq!(after, before);
    assert!(after[1].1.to_text().contains(pointer));
    assert!(after.iter().any(
        |(_, content)| matches!(content, MessageContent::ToolCalls(calls)
            if calls.tool_results.iter().any(|r| r.call.id.as_deref() == Some("compact-1")))
    ));
}

fn reload(config: &GlobalConfig, log: &CaptureLog) {
    reload_session(config, "agent-compact-tool", &log.0.lock().unwrap());
}

/// (b): summarize mode makes exactly one summarizer request and the compact
/// call with the notes follows the summary.
#[tokio::test]
async fn summarize_mode_runs_one_summarizer_request() {
    let (config, log) = harness(Setup::default());
    let mock = mock(vec![
        compact_call("compact-1", json!("summarize")),
        MockTurnBuilder::new()
            .add_text_chunk("Summary of earlier work.")
            .build(),
        MockTurn::with_text("done"),
    ]);
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, lifecycle) = run_turn(&context(&config), PROMPT).await;

    result.unwrap();
    assert_eq!(lifecycle, ["started", "completed"]);
    let requests = requests(&mock);
    assert_eq!(requests.len(), 3, "main, summarizer, main");
    assert!(text_of(&requests[1]).contains("archived context"));
    let prompts = log.compress_prompts();
    assert_eq!(prompts.len(), 1);
    let summary = display_summary(&prompts[0]);
    assert!(summary.starts_with("Summary of earlier work."), "{summary}");
    assert!(summary.contains("`compact-1`"), "{summary}");
    let next = &requests[2];
    assert!(next[1]
        .content
        .to_text()
        .contains("Summary of earlier work."));
    assert_eq!(next[2].content.to_text(), PROMPT);
    assert_ends_with_compact_round(next, "compact-1");
}

/// `request_tokens`, preflight's accounting, over the session as the
/// compact call saw it.
fn tokens_at_call(config: &GlobalConfig, id: &str) -> usize {
    // The live session cut back to the round holding the call, as the tool
    // saw it: nothing else is added between logging the calls and running
    // them.
    let mut session = config.read().session.clone().expect("a session");
    let end = super::super::compaction::tool_round_index(&session.messages, id)
        .expect("the compact call is in the session");
    session.messages.truncate(end + 1);
    // Results go back to the pending placeholders add_tool_calls set.
    if let harnx_core::message::MessageContent::ToolCalls(calls) =
        &mut session.messages[end].content
    {
        for result in &mut calls.tool_results {
            result.output = json!({ "error": crate::config::session::PENDING_TOOL_RESPONSE_ERROR });
        }
    }
    let current = config.write().session.replace(session);
    let mut input = crate::config::input::from_str(config, "", None);
    input.tool_calls = Some(harnx_core::message::MessageContentToolCalls::new(
        Vec::new(),
        String::new(),
        None,
    ));
    // Resolves the agent's tools, whose schemas the estimate counts.
    super::super::compaction::hard_threshold(config, &mut input).unwrap();
    let (tokens, _) = super::super::compaction::request_tokens(config, &input).unwrap();
    config.write().session = current;
    tokens
}

/// (c): under half the notice threshold the call is refused with the size
/// preflight's accounting gives for the session at tool time; no `Compress`.
#[tokio::test]
async fn small_context_is_refused_without_compacting() {
    let (config, log) = harness(Setup {
        notice: Some(1_000_000),
        ..Default::default()
    });
    let mock = mock(vec![
        compact_call("compact-1", Value::Null),
        MockTurn::with_text("done"),
    ]);
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, lifecycle) = run_turn(&context(&config), PROMPT).await;

    result.unwrap();
    assert!(lifecycle.is_empty(), "{lifecycle:?}");
    assert!(log.compress_prompts().is_empty());
    assert_eq!(requests(&mock).len(), 2);
    let tokens = tokens_at_call(&config, "compact-1");
    assert!(tokens > 10_000, "{tokens}");
    assert_refused(
        &log,
        "compact-1",
        &format!("context is about {tokens} tokens, well under the 1000000-token notice threshold"),
    );
}

/// (c2): the request is one-shot. After a successful compaction, an ordinary
/// round whose result echoes the compact call doesn't compact again.
#[tokio::test]
async fn an_ordinary_round_after_compacting_does_not_compact_again() {
    let (config, log) = harness(Setup::default());
    let mock = mock(vec![
        compact_call("compact-1", Value::Null),
        ordinary_call("read-1"),
        MockTurn::with_text("done"),
    ]);
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, lifecycle) = run_turn(&context(&config), PROMPT).await;

    result.unwrap();
    assert_eq!(lifecycle, ["started", "completed"]);
    assert_eq!(log.compress_prompts().len(), 1);
    assert_eq!(requests(&mock).len(), 3, "no summarizer request either");
    let ordinary = logged_output(&log, "read-1").to_string();
    assert!(!ordinary.contains(SCHEDULED_TEXT), "{ordinary}");
}

/// (d) and (e): a second call right after an agent compaction, and a call
/// sharing its round with another call, are refused; neither compacts.
#[tokio::test]
async fn a_second_call_right_after_compacting_is_refused() {
    let (config, log) = harness(Setup::default());
    let mock = mock(vec![
        compact_call("compact-1", Value::Null),
        compact_call("compact-2", Value::Null),
        MockTurn::with_text("done"),
    ]);
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, lifecycle) = run_turn(&context(&config), PROMPT).await;

    result.unwrap();
    assert_eq!(lifecycle, ["started", "completed"]);
    assert_eq!(log.compress_prompts().len(), 1);
    assert_refused(&log, "compact-2", "compacting now would free about");
}

#[tokio::test]
async fn a_call_sharing_its_round_is_refused() {
    let (config, log) = harness(Setup::default());
    let mock = mock(vec![
        MockTurnBuilder::new()
            .add_tool_call_with_id(ORDINARY_TOOL, json!({"call_id": "x"}), "read-1")
            .add_tool_call_with_id(
                TOOL_NAME,
                json!({"notes": NOTES, "mode": null}),
                "compact-1",
            )
            .build(),
        MockTurn::with_text("done"),
    ]);
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, lifecycle) = run_turn(&context(&config), PROMPT).await;

    result.unwrap();
    assert!(lifecycle.is_empty(), "{lifecycle:?}");
    assert!(log.compress_prompts().is_empty());
    assert_refused(&log, "compact-1", "must be the only tool call in its round");
}

/// (g): a failed summarizer emits the failed event, the round goes on with
/// the uncompacted context, and nothing fires on the following round.
#[tokio::test]
async fn summarizer_failure_continues_uncompacted_and_does_not_retry() {
    let (config, log) = harness(Setup::default());
    let mock = mock(vec![
        compact_call("compact-1", json!("summarize")),
        rejection("invalid summarizer request"),
        ordinary_call("read-1"),
        MockTurn::with_text("done"),
    ]);
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, lifecycle) = run_turn(&context(&config), PROMPT).await;

    assert!(matches!(result.unwrap(), LoopResult::Completed));
    assert_eq!(lifecycle, ["started", "failed"]);
    assert!(log.compress_prompts().is_empty());
    let requests = requests(&mock);
    assert_eq!(
        requests.len(),
        4,
        "one summarizer attempt, three main requests"
    );
    assert!(text_of(&requests[2]).contains("archived context"));
    assert_ends_with_compact_round(&requests[2], "compact-1");
    assert!(text_of(&requests[3]).contains("archived context"));
    assert!(!config.read().session.as_ref().unwrap().compressing());
}

/// (h): a round interrupted after the compact call ran doesn't compact on a
/// later turn, even one that reaches a tool-round preflight.
#[tokio::test]
async fn an_interrupted_round_does_not_compact_later() {
    let (config, log) = harness(Setup::default());
    let mock = mock(vec![
        compact_call("compact-1", Value::Null),
        ordinary_call("read-1"),
        MockTurn::with_text("done"),
    ]);
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let mut interrupted = context(&config);
    let abort = interrupted.abort_signal.clone();
    interrupted.on_tool_round = Some(Arc::new(move |_, _| {
        abort.set_ctrlc();
        Box::pin(async { Ok(()) })
    }));
    let (result, lifecycle) = run_turn(&interrupted, PROMPT).await;
    assert!(result.is_err(), "the interrupt ends the turn");
    assert!(lifecycle.is_empty(), "{lifecycle:?}");
    assert!(logged_output(&log, "compact-1")
        .to_string()
        .contains(SCHEDULED_TEXT));

    let (result, lifecycle) = run_turn(&context(&config), "Continue.").await;
    result.unwrap();
    assert!(lifecycle.is_empty(), "{lifecycle:?}");
    assert!(log.compress_prompts().is_empty());
    assert_eq!(requests(&mock).len(), 3);
}

/// (i): with the hard threshold also exceeded, the preflight makes one
/// attempt, the agent's (notes pointer, no summarizer request).
#[tokio::test]
async fn agent_request_wins_over_the_hard_threshold() {
    let (config, log) = harness(Setup {
        threshold: 3_000,
        ..Default::default()
    });
    let mock = mock(vec![
        compact_call("compact-1", Value::Null),
        MockTurn::with_text("done"),
    ]);
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, lifecycle) = run_turn(&context(&config), PROMPT).await;

    result.unwrap();
    assert_eq!(lifecycle, ["started", "completed"]);
    assert_eq!(requests(&mock).len(), 2, "no summarizer request");
    let prompts = log.compress_prompts();
    assert_eq!(prompts.len(), 1);
    assert!(display_summary(&prompts[0]).starts_with(NOTES_POINTER));
}

/// (j3): without the history-read tool the call is refused with the reason.
#[tokio::test]
async fn refused_without_history_read() {
    let (config, log) = harness(Setup {
        tools: vec![TOOL_NAME],
        ..Default::default()
    });
    let mock = mock(vec![
        compact_call("compact-1", Value::Null),
        MockTurn::with_text("done"),
    ]);
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, lifecycle) = run_turn(&context(&config), PROMPT).await;

    result.unwrap();
    assert!(lifecycle.is_empty(), "{lifecycle:?}");
    assert!(log.compress_prompts().is_empty());
    assert_refused(
        &log,
        "compact-1",
        "needs `harnx_agent_session_history_read` enabled",
    );
}

/// Context-size notes in the loop: a fresh prompt already past the notice
/// threshold (about 13K tokens against 4,000) gets a note as the request's
/// last message, right after the timing note. The tool continuation at the
/// same multiple carries that note once, in history, and adds none.
#[tokio::test]
async fn context_size_note_is_sent_last_after_the_timing_note() {
    let (config, log) = harness(Setup::default());
    let mock = mock(vec![ordinary_call("read-1"), MockTurn::with_text("done")]);
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, _) = run_turn(&context(&config), PROMPT).await;

    assert!(matches!(result.unwrap(), LoopResult::Completed));
    let requests = requests(&mock);
    assert_eq!(requests.len(), 2);
    let first = &requests[0];
    let n = first.len();
    assert_eq!(first[n - 3].content.to_text(), PROMPT);
    assert!(harnx_core::timing_identity::is_timing_notice(
        &first[n - 2].content.to_text()
    ));
    let note = &first[n - 1];
    let id = note.id.clone().expect("note keeps its reserved id");
    let (epoch, multiple) = harnx_core::runtime_note::parse_context_size_note_id(&id).unwrap();
    assert_eq!(
        epoch, "0.4000",
        "compaction count 0, notice threshold 4,000"
    );
    assert!(multiple >= 2, "about 13K tokens is past 2× of 4,000: {id}");
    let text = note.content.to_text();
    assert!(
        text.starts_with("[Runtime note] Context size: about "),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "past {multiple}× the 4,000-token notice threshold."
        )),
        "{text}"
    );
    assert!(
        text.contains("at least twice the notice threshold"),
        "{text}"
    );
    assert!(text.contains(TOOL_NAME), "{text}");

    let second = &requests[1];
    assert_eq!(
        second
            .iter()
            .filter(|m| m.id.as_deref() == Some(&id))
            .count(),
        1
    );
    assert!(matches!(
        second.last().unwrap().content,
        MessageContent::ToolCalls(_)
    ));
    let logged_notes = log
        .entries()
        .into_iter()
        .filter(|entry| {
            matches!(entry, SessionLogEntry::Message { id: Some(id), .. }
                if harnx_core::runtime_note::parse_context_size_note_id(id).is_some())
        })
        .count();
    assert_eq!(logged_notes, 1, "one note per multiple");
}

fn model_with_limit(name: &str, limit: usize) -> harnx_core::model::Model {
    let mut model = harnx_core::model::Model::new("test", name);
    model.data_mut().max_input_tokens = Some(limit);
    model
}

/// Runs the real retry chain for each model call. `test:primary` always
/// fails; `test:fallback`, with a 30,000-token window, calls the compact tool
/// on its first answer and finishes on its second.
fn fallback_answers(answered: Arc<std::sync::Mutex<Vec<String>>>) -> AgentCallFn {
    use harnx_engine::retry::{call_with_retry_and_fallback_custom, TurnContext};
    let mut client: crate::client::ClientConfig = serde_yaml::from_str(
        "type: openai-compatible\napi_base: http://127.0.0.1:9\nmodels:\n  - name: fallback\n    max_input_tokens: 30000\n",
    )
    .unwrap();
    client.set_name("test".into());
    Arc::new(move |input, _, abort| {
        let answered = answered.clone();
        let turn = TurnContext {
            default_model_id: "test:primary".into(),
            clients: vec![client.clone()],
            model_cooldowns: Default::default(),
            warn_fn: Arc::new(|_| {}),
            event_fn: Arc::new(|_| {}),
            init_client_fn: Arc::new(|_, model| {
                Ok(Box::new(MockClient::builder().model(model.clone()).build()))
            }),
            select_model_fn: Arc::new(|input, model| input.agent_mut().set_model(model.clone())),
        };
        Box::pin(async move {
            call_with_retry_and_fallback_custom(input, &turn, abort, move |_, client, _| {
                let answered = answered.clone();
                Box::pin(async move {
                    let id = client.model().id();
                    if id == "test:primary" {
                        return Err(harnx_core::error::LlmError {
                            status: 401,
                            message: "no credentials".into(),
                            retry_after: None,
                        }
                        .into());
                    }
                    let mut answered = answered.lock().unwrap();
                    answered.push(id);
                    let calls = match answered.len() {
                        1 => vec![ToolCall::new(
                            TOOL_NAME.into(),
                            json!({"notes": NOTES, "mode": null}),
                            Some("compact-1".into()),
                            None,
                        )],
                        _ => vec![],
                    };
                    Ok(("answer".into(), None, calls, Default::default()))
                })
            })
            .await
        })
    })
}

/// About 20K tokens is small for the configured model's window but over half
/// of the fallback's, and the fallback is what the next request goes to. The
/// compact call is judged against the fallback and accepted.
#[tokio::test]
async fn a_compact_call_is_judged_against_the_fallback_that_answered() {
    let (config, log) = harness(Setup {
        notice: None,
        ..Default::default()
    });
    {
        let mut guard = config.write();
        let primary = model_with_limit("primary", 1_000_000);
        guard.session.as_mut().unwrap().set_model(primary.clone());
        let agent = guard.agent.as_mut().unwrap();
        agent.set_model(primary);
        agent.set_model_fallbacks(vec!["test:fallback".into()]);
    }
    let answered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut ctx = context(&config);
    ctx.call_fn = Some(fallback_answers(answered.clone()));

    let (result, lifecycle) = run_turn(&ctx, PROMPT).await;

    assert!(matches!(result.unwrap(), LoopResult::Completed));
    assert_eq!(
        *answered.lock().unwrap(),
        ["test:fallback", "test:fallback"]
    );
    let output = logged_output(&log, "compact-1").to_string();
    assert!(output.contains(SCHEDULED_TEXT), "{output}");
    assert_eq!(lifecycle, ["started", "completed"]);
    assert_eq!(
        config.read().session.as_ref().unwrap().model().id(),
        "test:primary",
        "a fallback doesn't change the configured model"
    );
}
