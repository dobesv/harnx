// SPDX-License-Identifier: MIT OR Apache-2.0

//! Compactions made by the runtime's own functions, read as a follower reads them.

use super::*;
use harnx_core::message::{MessageContent, MessageRole};
use harnx_core::session::{CompactOutcome, Session};
use harnx_core::tool::{ToolCall, ToolResult};
use harnx_runtime::config::session::{
    add_assistant_text, add_tool_calls, add_tool_results, compress_keeping_recent,
    replay_nats_entries_into_session, SessionAppendSink,
};
use harnx_runtime::config::{input, Config, ConfigLock, GlobalConfig, Input};
use serde_json::json;
use std::sync::{Arc, Mutex};

const VIEW: View<'static> = View {
    own_prefix: SLACK_PROMPT_PREFIX,
    session_url: None,
    prompt_from: None,
};

/// A session's log. What goes through the sink gets a fence token, as in a worker.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<SessionLogEntry>>>);

impl SessionAppendSink for Log {
    fn append(&self, entry: &SessionLogEntry) -> anyhow::Result<u64> {
        let mut entry = entry.clone();
        entry.set_fence_token(7);
        Ok(self.push(entry))
    }
}

impl Log {
    fn push(&self, entry: SessionLogEntry) -> u64 {
        let mut entries = self.0.lock().unwrap();
        entries.push(entry);
        entries.len() as u64
    }

    /// Clients add prompts without a timestamp or a fence token.
    fn prompt(&self, id: &str, text: &str) {
        self.push(prompt(id, text));
    }

    fn entries(&self) -> Vec<SessionLogEntry> {
        self.0.lock().unwrap().clone()
    }

    /// The session as a worker loads it.
    fn load(&self) -> Session {
        let numbered: Vec<_> = (1..).zip(self.entries()).collect();
        let session = Session::default();
        let mut session =
            replay_nats_entries_into_session(&numbered, "s1", session, false).unwrap();
        let sink: Arc<dyn SessionAppendSink> = Arc::new(self.clone());
        session.runtime = Some(Arc::new(sink));
        session
    }
}

fn prompt(id: &str, text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some(id.to_owned()),
        role: MessageRole::User,
        content: MessageContent::Text(text.to_owned()),
        timestamp: None,
        fence_token: None,
    }
}

/// A worker's input: the prompt itself is in the log already.
fn turn() -> Input {
    let config: GlobalConfig = Arc::new(ConfigLock::new(Config::default()));
    let agent = config.read().extract_agent();
    let mut input = input::from_str(&config, "Hi", Some(agent));
    input.skip_user_log_append = true;
    input
}

/// The start of a turn, up to the results of its first tool call.
async fn run_tool_round(log: &Log) -> Session {
    log.prompt("p1", "Look");
    let mut session = log.load();
    let call = ToolCall::new("look".to_owned(), json!({}), Some("c1".to_owned()), None);
    let calls = std::slice::from_ref(&call);
    add_tool_calls(&mut session, &turn(), "Let me look.", None, calls).unwrap();
    let results = [ToolResult::new(call.clone(), json!("a tree"))];
    add_tool_results(&mut session, &results).await.unwrap();
    session
}

/// A turn with a tool call. The session it returns has not been loaded again since.
async fn run_turn(log: &Log) -> Session {
    let mut session = run_tool_round(log).await;
    add_assistant_text(&mut session, &turn(), "A tree.", Some("Hmm.")).unwrap();
    session
}

fn answer(session: &mut Session, text: &str) {
    add_assistant_text(session, &turn(), text, None).unwrap();
}

/// What a thread is sent for `entries`, when each is handled by another replica.
fn sent(entries: &[SessionLogEntry]) -> Vec<String> {
    let mut record = serde_json::to_string(&CopyFilter::default()).unwrap();
    let mut sent = vec![];
    for entry in entries {
        let mut copies: CopyFilter = serde_json::from_str(&record).unwrap();
        let is_copy = copies.is_copy(entry);
        record = serde_json::to_string(&copies).unwrap();
        match render_entry(entry, &VIEW) {
            Output::Text(text) | Output::Settle(text) | Output::Calls { text, .. } if !is_copy => {
                sent.push(text);
            }
            _ => {}
        }
    }
    sent
}

fn quoted(text: &str) -> String {
    format!("> *From another client:* {text}")
}

fn first_turn() -> Vec<String> {
    let answer = "<think>\nHmm.\n</think>\nA tree.";
    vec![quoted("Look"), "Let me look.".to_owned(), answer.to_owned()]
}

#[tokio::test]
async fn without_a_compaction_nothing_is_a_copy() {
    let log = Log::default();
    run_turn(&log).await;
    assert_eq!(sent(&log.entries()), first_turn());
}

#[tokio::test]
async fn messages_kept_by_compaction_are_not_sent_again() {
    for reloaded in [false, true] {
        let log = Log::default();
        let mut session = run_turn(&log).await;
        if reloaded {
            session = log.load();
        }
        let before = log.entries().len();
        compress_keeping_recent(&mut session, "Summary".to_owned(), 0);
        // The marker, the prompt, the calls, their results and the answer.
        assert_eq!(log.entries().len(), before + 5);
        assert_eq!(sent(&log.entries()), first_turn(), "reloaded: {reloaded}");

        compress_keeping_recent(&mut log.load(), "Summary".to_owned(), 0);
        assert_eq!(sent(&log.entries()), first_turn(), "reloaded: {reloaded}");
    }
}

#[tokio::test]
async fn a_prompt_between_two_copies_is_sent() {
    let log = Log::default();
    let mut session = run_turn(&log).await;
    let marker = log.entries().len();
    compress_keeping_recent(&mut session, "Summary".to_owned(), 0);
    let entries = log.entries();
    for place in marker + 1..=entries.len() {
        let mut entries = entries.clone();
        entries.insert(place, prompt("p2", "And now?"));
        let mut expected = first_turn();
        expected.push(quoted("And now?"));
        assert_eq!(sent(&entries), expected, "prompt as entry {place}");
    }
}

#[tokio::test]
async fn the_reply_after_a_compaction_is_sent() {
    let log = Log::default();
    let mut session = run_turn(&log).await;
    compress_keeping_recent(&mut session, "Summary".to_owned(), 1);
    log.prompt("p2", "And now?");
    let mut session = log.load();
    answer(&mut session, "A bird.");
    let mut expected = first_turn();
    expected.extend([quoted("And now?"), "A bird.".to_owned()]);
    assert_eq!(sent(&log.entries()), expected);
}

#[tokio::test]
async fn the_first_reply_is_sent_when_a_compaction_came_before_it() {
    let log = Log::default();
    log.prompt("p1", "Look");
    let mut session = log.load();
    compress_keeping_recent(&mut session, "Summary".to_owned(), 0);
    answer(&mut session, "A tree.");
    assert_eq!(sent(&log.entries()), [quoted("Look"), "A tree.".to_owned()]);
}

#[tokio::test]
async fn copied_prompts_are_copies_themselves() {
    let log = Log::default();
    let mut session = run_turn(&log).await;
    let marker = log.entries().len();
    compress_keeping_recent(&mut session, "Summary".to_owned(), 0);
    let mut copies = CopyFilter::default();
    let found: Vec<bool> = log
        .entries()
        .iter()
        .map(|entry| copies.is_copy(entry))
        .collect();
    assert!(found[..=marker].iter().all(|is_copy| !is_copy));
    // The prompt, the calls and the answer. Tool results are never shown.
    assert_eq!(found[marker + 1..], [true, true, false, true]);
}

/// Most compactions happen here, before the turn's next model call.
#[tokio::test]
async fn a_compaction_after_a_tool_round_repeats_and_loses_nothing() {
    for keep_from in [0, 1] {
        let log = Log::default();
        let mut session = run_tool_round(&log).await;
        compress_keeping_recent(&mut session, "Summary".to_owned(), keep_from);
        answer(&mut session, "A tree.");
        let expected = [
            quoted("Look"),
            "Let me look.".to_owned(),
            "A tree.".to_owned(),
        ];
        assert_eq!(sent(&log.entries()), expected, "keeping from {keep_from}");
    }
}

fn turn_end() -> SessionLogEntry {
    SessionLogEntry::TurnEnd {
        through_seq: 1,
        fence_token: 7,
        timestamp: None,
        usage: None,
        context_tokens: None,
    }
}

/// The worker that writes it may have a clock that is behind.
fn dated_reply(text: &str, year: i32) -> SessionLogEntry {
    use chrono::TimeZone;
    SessionLogEntry::Message {
        id: None,
        role: MessageRole::Assistant,
        content: MessageContent::Text(text.to_owned()),
        timestamp: Some(Utc.with_ymd_and_hms(year, 1, 1, 0, 0, 0).unwrap()),
        fence_token: Some(7),
    }
}

#[tokio::test]
async fn once_a_compaction_is_over_a_replys_date_does_not_matter() {
    let result = SessionLogEntry::compact_result("c1".to_owned(), CompactOutcome::Compacted);
    for (end, answer) in [
        (turn_end(), None),
        (result, None),
        (dated_reply("A nest.", 2100), Some("A nest.")),
    ] {
        let log = Log::default();
        let mut session = run_turn(&log).await;
        compress_keeping_recent(&mut session, "Summary".to_owned(), 0);
        log.push(end);
        log.push(dated_reply("A bird.", 2001));
        let mut expected = first_turn();
        expected.extend(answer.map(str::to_owned));
        expected.push("A bird.".to_owned());
        assert_eq!(sent(&log.entries()), expected);
    }
}
