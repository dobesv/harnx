//! Agent-requested compaction (`compact_on_agent_request`): the threshold
//! pipeline with a pointer or summarizer summary and the compact round kept.
use super::super::compaction::compact_on_agent_request;
use super::*;
use crate::config::session_persistence::SessionAppendSink;
use crate::test_utils::session_replay::{reload_session, replayed_session};
use crate::test_utils::{MockClient, MockTurnBuilder};
use harnx_core::compaction_summary::display_summary;
use harnx_core::message::{Message, MessageContent};
use harnx_core::session::{AgentCompactMode, SessionLogEntry, ToolOutput};
use harnx_core::tool::AgentCompactRequest;
use serde_json::Value;

const COMPACT_ID: &str = "compact-1";
const PROMPT: &str = "Rename the parser module and keep the public API.";
const NOTES: &str = "Goal: rename parser. Files: src/parser.rs. Next: update callers.";
const POINTER: &str = "Your resumption notes are in your `harnx_agent_session_compact` call \
below (tool call id `compact-1`). If that call isn't shown below, read it with \
`harnx_agent_session_history_read` using call_id `compact-1`.";

#[derive(Default)]
pub(super) struct CaptureLog(pub(super) Mutex<Vec<(usize, SessionLogEntry)>>);

impl SessionAppendSink for CaptureLog {
    fn append(&self, entry: &SessionLogEntry) -> Result<u64> {
        let mut entries = self.0.lock().unwrap();
        let seq = entries.len() + 1;
        entries.push((seq, entry.clone()));
        Ok(seq as u64)
    }
}

impl CaptureLog {
    pub(super) fn entries(&self) -> Vec<SessionLogEntry> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(_, e)| e.clone())
            .collect()
    }

    pub(super) fn compress_prompts(&self) -> Vec<String> {
        self.entries()
            .into_iter()
            .filter_map(|entry| match entry {
                SessionLogEntry::Compress { prompt } => Some(prompt),
                _ => None,
            })
            .collect()
    }

    /// Entries appended after the last `Compress`, the re-logged kept set.
    pub(super) fn after_compress(&self) -> Vec<SessionLogEntry> {
        let entries = self.entries();
        let at = entries
            .iter()
            .rposition(|e| matches!(e, SessionLogEntry::Compress { .. }))
            .expect("a Compress entry");
        entries[at + 1..].to_vec()
    }
}

fn user(text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some(format!("user:{text}")),
        role: MessageRole::User,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}

fn assistant(text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: None,
        role: MessageRole::Assistant,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}

fn round(name: &str, id: &str, args: Value, output: Value) -> [SessionLogEntry; 2] {
    [
        SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls: vec![ToolCall::new(name.into(), args, Some(id.into()), None)],
            timestamp: None,
            fence_token: None,
        },
        SessionLogEntry::ToolResults {
            handoff_selection: None,
            results: vec![ToolOutput {
                user_surfaces: Vec::new(),
                id: Some(id.into()),
                name: name.into(),
                output,
                markdown: None,
                content: vec![],
                switch_agent: None,
                coalesce_key: None,
            }],
            timestamp: None,
        },
    ]
}

fn compact_args(notes: &str) -> Value {
    json!({"notes": notes, "mode": null})
}

fn compact_output() -> Value {
    json!({"text": "Compaction is scheduled before the next request."})
}

/// Old history, the current prompt, a large ordinary tool round, then the
/// agent's compact round.
fn session_with_compact_round(notes: &str) -> (GlobalConfig, Arc<CaptureLog>) {
    let mut entries = vec![user("Earlier request")];
    entries.extend((0..3).map(|_| assistant(&"archived context ".repeat(1000))));
    entries.push(user(PROMPT));
    entries.extend(round(
        "fs_read",
        "read-1",
        json!({"path": "src/parser.rs"}),
        json!({"text": "parser source ".repeat(3000)}),
    ));
    entries.extend(round(
        "harnx_agent_session_compact",
        COMPACT_ID,
        compact_args(notes),
        compact_output(),
    ));

    let mut config = Config {
        data: harnx_core::config_data::ConfigData {
            stream: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let log = Arc::new(CaptureLog::default());
    for entry in &entries {
        log.append(entry).unwrap();
    }
    let session = replayed_session(
        &config,
        "agent-compaction",
        "You are a test agent.",
        &log.0.lock().unwrap(),
        log.clone(),
    );
    assert!(
        session
            .messages
            .iter()
            .any(|message| has_call(message, COMPACT_ID)),
        "compact round replayed"
    );
    config.session = Some(session);
    (Arc::new(ConfigLock::new(config)), log)
}

fn has_call(message: &Message, id: &str) -> bool {
    matches!(&message.content, MessageContent::ToolCalls(calls)
        if calls.tool_results.iter().any(|r| r.call.id.as_deref() == Some(id)))
}

fn request(mode: AgentCompactMode) -> AgentCompactRequest {
    AgentCompactRequest {
        mode,
        tool_call_id: COMPACT_ID.into(),
    }
}

fn context(config: &GlobalConfig) -> AgentLoopContext {
    let mut ctx = make_test_context(
        config.clone(),
        Arc::new(|_, _, _| unreachable!("no main model request expected")),
        no_op_tool_round(),
    );
    ctx.call_fn = None;
    ctx
}

async fn run(
    config: &GlobalConfig,
    request: &AgentCompactRequest,
) -> (Result<()>, Vec<&'static str>) {
    let ctx = context(config);
    let sink = Arc::new(CollectingSink::default());
    let result = harnx_core::sink::with_agent_event_sink(
        sink.clone(),
        compact_on_agent_request(&ctx, request, &Default::default()),
    )
    .await;
    let lifecycle = sink.compaction_lifecycle();
    (result, lifecycle)
}

/// The next request after compaction: a tool continuation of the compact round.
fn next_request(config: &GlobalConfig) -> Vec<Message> {
    let results = vec![ToolResult::new(
        ToolCall::new(
            "harnx_agent_session_compact".into(),
            compact_args(NOTES),
            Some(COMPACT_ID.into()),
            None,
        ),
        compact_output(),
    )];
    let input = crate::config::input::from_str(config, PROMPT, None).merge_tool_results(
        String::new(),
        None,
        results,
    );
    crate::config::input::build_messages(&input, config).unwrap()
}

fn summary_text(messages: &[Message]) -> String {
    let text = messages[1].content.to_text();
    let prefix = format!(
        "{}Earlier conversation summary:\n\n",
        crate::config::session::RUNTIME_NOTE_PREFIX
    );
    text.strip_prefix(&prefix)
        .unwrap_or_else(|| panic!("summary message expected, got {text:?}"))
        .to_owned()
}

/// system → summary → kept prompt → compact round (call with notes + result).
fn assert_request_shape(config: &GlobalConfig, notes: &str, summary: &str) {
    let messages = next_request(config);
    assert_eq!(messages.len(), 4, "{messages:#?}");
    assert_eq!(messages[0].role, MessageRole::System);
    assert_eq!(messages[0].content.to_text(), "You are a test agent.");
    // The request adds the list of large earlier results after the stored summary.
    let stored = config
        .read()
        .session
        .as_ref()
        .unwrap()
        .compaction_summary
        .clone()
        .unwrap();
    assert_eq!(display_summary(&stored), summary);
    assert!(summary_text(&messages).starts_with(&stored));
    assert_eq!(messages[2].role, MessageRole::User);
    assert_eq!(messages[2].content.to_text(), PROMPT);
    let MessageContent::ToolCalls(calls) = &messages[3].content else {
        panic!("compact round expected last, got {:?}", messages[3]);
    };
    assert_eq!(calls.tool_results.len(), 1);
    let result = &calls.tool_results[0];
    assert_eq!(result.call.id.as_deref(), Some(COMPACT_ID));
    assert_eq!(result.call.arguments["notes"], notes);
    assert_eq!(result.output, compact_output());
}

/// The log re-logs exactly the kept prompt and compact round after `Compress`.
fn assert_relogged_suffix(log: &CaptureLog, notes: &str) {
    let relogged = log.after_compress();
    assert!(
        matches!(&relogged[0], SessionLogEntry::Message { role: MessageRole::User, content: MessageContent::Text(t), .. } if t == PROMPT),
        "{relogged:#?}"
    );
    assert!(
        matches!(&relogged[1], SessionLogEntry::ToolCalls { calls, .. }
            if calls.len() == 1 && calls[0].id.as_deref() == Some(COMPACT_ID) && calls[0].arguments["notes"] == notes),
        "{relogged:#?}"
    );
    assert!(
        matches!(&relogged[2], SessionLogEntry::ToolResults { results, .. }
            if results.len() == 1 && results[0].id.as_deref() == Some(COMPACT_ID)),
        "{relogged:#?}"
    );
    assert_eq!(relogged.len(), 3, "{relogged:#?}");
}

fn reload(config: &GlobalConfig, log: &CaptureLog) {
    reload_session(config, "agent-compaction", &log.0.lock().unwrap());
}

#[tokio::test]
async fn notes_mode_writes_pointer_without_a_summarizer_request() {
    let (config, log) = session_with_compact_round(NOTES);
    let mock = Arc::new(MockClient::builder().build());
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, lifecycle) = run(&config, &request(AgentCompactMode::Notes)).await;

    result.unwrap();
    assert_eq!(lifecycle, ["started", "completed"]);
    assert_eq!(mock.conversation_history().conversation_history.len(), 0);
    let expected = format!("The earlier conversation was compacted at your request. {POINTER}");
    let prompts = log.compress_prompts();
    assert_eq!(prompts.len(), 1);
    assert_eq!(display_summary(&prompts[0]), expected);
    assert_relogged_suffix(&log, NOTES);
    for reloaded in [false, true] {
        if reloaded {
            reload(&config, &log);
        }
        assert_request_shape(&config, NOTES, &expected);
        let guard = config.read();
        let session = guard.session.as_ref().unwrap();
        assert_eq!(
            session.compaction_summary.as_deref(),
            Some(prompts[0].as_str())
        );
        assert!(!session.compressing());
    }
}

#[tokio::test]
async fn notes_mode_replaces_the_previous_summary() {
    let (config, log) = session_with_compact_round(NOTES);
    config.write().session.as_mut().unwrap().compaction_summary =
        Some("Older summary the notes already carried forward.".into());
    let mock = Arc::new(MockClient::builder().build());
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, _) = run(&config, &request(AgentCompactMode::Notes)).await;

    result.unwrap();
    let prompts = log.compress_prompts();
    assert_eq!(prompts.len(), 1);
    assert!(!prompts[0].contains("Older summary"), "{}", prompts[0]);
    assert!(!next_request(&config)
        .iter()
        .any(|message| message.content.to_text().contains("Older summary")));
}

#[tokio::test]
async fn summarize_mode_appends_the_pointer_after_the_summary() {
    let (config, log) = session_with_compact_round(NOTES);
    let mock = Arc::new(
        MockClient::builder()
            .add_turn(
                MockTurnBuilder::new()
                    .add_text_chunk("Summary of earlier work.")
                    .build(),
            )
            .build(),
    );
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, lifecycle) = run(&config, &request(AgentCompactMode::Summarize)).await;

    result.unwrap();
    assert_eq!(lifecycle, ["started", "completed"]);
    let history = mock.conversation_history();
    assert_eq!(
        history.conversation_history.len(),
        1,
        "one summarizer request"
    );
    let summarizer_input = history.conversation_history[0]
        .messages
        .iter()
        .map(|message| message.content.to_text())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(summarizer_input.contains("archived context"));
    drop(history);
    let expected = format!("Summary of earlier work.\n\n{POINTER}");
    let prompts = log.compress_prompts();
    assert_eq!(prompts.len(), 1);
    assert_eq!(display_summary(&prompts[0]), expected);
    assert_relogged_suffix(&log, NOTES);
    assert_request_shape(&config, NOTES, &expected);
}

/// The compact round is kept even when the normal keep budget would summarize
/// it: here the notes alone are over the 8K-token recent-suffix budget.
#[tokio::test]
async fn compact_round_is_kept_even_over_the_keep_budget() {
    let notes = "carry this forward ".repeat(3000);
    for (mode, turns) in [
        (AgentCompactMode::Notes, vec![]),
        (
            AgentCompactMode::Summarize,
            vec![MockTurnBuilder::new().add_text_chunk("Summary.").build()],
        ),
    ] {
        let (config, log) = session_with_compact_round(&notes);
        let mut builder = MockClient::builder();
        for turn in turns {
            builder = builder.add_turn(turn);
        }
        let mock = Arc::new(builder.build());
        let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

        let (result, _) = run(&config, &request(mode)).await;

        result.unwrap();
        assert_eq!(log.compress_prompts().len(), 1, "{mode:?}");
        assert_relogged_suffix(&log, &notes);
        let messages = next_request(&config);
        assert!(has_call(messages.last().unwrap(), COMPACT_ID), "{mode:?}");
    }
}

#[tokio::test]
async fn summarizer_failure_emits_failed_and_leaves_the_session_alone() {
    let (config, log) = session_with_compact_round(NOTES);
    let before = serde_json::to_value(&config.read().session.as_ref().unwrap().messages).unwrap();
    let failure = MockTurnBuilder::new()
        .add_error(anyhow::anyhow!("summarizer unavailable"))
        .build();
    let mock = Arc::new(MockClient::builder().add_turn(failure).build());
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;

    let (result, lifecycle) = run(&config, &request(AgentCompactMode::Summarize)).await;

    assert!(result.is_err());
    assert_eq!(lifecycle, ["started", "failed"]);
    assert!(log.compress_prompts().is_empty());
    let guard = config.read();
    let session = guard.session.as_ref().unwrap();
    assert_eq!(serde_json::to_value(&session.messages).unwrap(), before);
    assert!(session.compaction_summary.is_none());
    assert!(!session.compressing());
}

#[tokio::test]
async fn agent_request_is_rejected_while_another_compaction_runs() {
    let (config, log) = session_with_compact_round(NOTES);
    config
        .write()
        .session
        .as_mut()
        .unwrap()
        .set_compressing(true);

    let (result, lifecycle) = run(&config, &request(AgentCompactMode::Notes)).await;

    assert_eq!(
        result.unwrap_err().to_string(),
        "session compaction already in progress"
    );
    assert!(lifecycle.is_empty());
    assert!(log.compress_prompts().is_empty());
    assert!(
        config.read().session.as_ref().unwrap().compressing(),
        "the running compaction still owns the flag"
    );
}

#[tokio::test]
async fn missing_compact_call_fails_after_the_started_event() {
    let (config, log) = session_with_compact_round(NOTES);
    let before = serde_json::to_value(&config.read().session.as_ref().unwrap().messages).unwrap();
    let mock = Arc::new(MockClient::builder().build());
    let _mock = crate::client::TestStateGuard::new(Some(mock.clone())).await;
    let missing = AgentCompactRequest {
        mode: AgentCompactMode::Notes,
        tool_call_id: "compact-gone".into(),
    };

    let (result, lifecycle) = run(&config, &missing).await;

    assert_eq!(
        result.unwrap_err().to_string(),
        "the compact call compact-gone is no longer in the session"
    );
    assert_eq!(lifecycle, ["started", "failed"]);
    assert!(log.compress_prompts().is_empty());
    let guard = config.read();
    let session = guard.session.as_ref().unwrap();
    assert_eq!(serde_json::to_value(&session.messages).unwrap(), before);
    assert!(!session.compressing(), "the flight released the flag");
}
