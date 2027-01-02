// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a session's log entries and live events add to a Slack thread.

use chrono::{DateTime, Utc};
use harnx_core::event::{
    AgentEvent, ContentBlock, ModelEvent, SubAgentProgress, ToolEvent, TurnEvent,
};
use harnx_core::message::{MessageContent, MessageRole};
use harnx_core::runtime_note::{is_reserved_message_id, is_turn_resume_message_id};
use harnx_core::session::{SessionLogEntry, ToolOutput};
use harnx_core::tool::ToolCall;
use serde::{Deserialize, Serialize};

/// The IDs of prompts that came from Slack start with this. They are in the thread already.
pub const SLACK_PROMPT_PREFIX: &str = "slack-";

/// How much of another client's prompt or of an error is shown, in characters.
const EXCERPT_LIMIT: usize = 500;

/// What to do for a log entry.
#[derive(Debug, PartialEq)]
pub enum Output<'a> {
    /// Send this. It isn't part of the agent's reply.
    Text(String),
    /// The full text of a model call as the log has it, which may be empty or start with
    /// thoughts. [`Passage::settle`](crate::passage::Passage::settle) says what of it to send.
    Settle(String),
    /// The same, and the agent calls these tools.
    Calls {
        text: String,
        calls: Vec<ToolCall>,
    },
    /// Tools ended. Of what they returned nothing is shown.
    Results(&'a [ToolOutput]),
    /// The turn is over, and so is an unfinished passage: a cancelled model call gets no entry.
    EndReply,
    /// Whether the turn waits for a person from here on.
    Waits(bool),
    /// The session was cleared. A turn that waits is over, and the log says nothing more about it.
    /// One that runs goes on.
    Cleared,
    /// The conversation goes on in another session.
    HandedOff {
        agent: String,
        session_id: String,
    },
    Nothing,
}

/// What rendering depends on besides the entry.
#[derive(Clone, Copy, Debug)]
pub struct View<'a> {
    /// What the IDs of the thread's own prompts start with: [`SLACK_PROMPT_PREFIX`].
    pub own_prefix: &'a str,
    /// The session in the Web UI, if there is one.
    pub session_url: Option<&'a str>,
    /// The agent that wrote the prompt, if it handed the work off and the thread starts here.
    pub prompt_from: Option<&'a str>,
}

/// What `entry` adds to the thread. Leave out the entries [`CopyFilter`] calls copies.
pub fn render_entry<'a>(entry: &'a SessionLogEntry, view: &View<'_>) -> Output<'a> {
    match entry {
        SessionLogEntry::Message {
            role: MessageRole::Assistant,
            content,
            ..
        } => Output::Settle(content.to_text()),
        // Without text too, because a try that failed may have streamed some.
        SessionLogEntry::ToolCalls { text, calls, .. } => Output::Calls {
            text: text.clone(),
            calls: calls.clone(),
        },
        SessionLogEntry::ToolResults { results, .. } => Output::Results(results),
        SessionLogEntry::Message {
            id: Some(id),
            role: MessageRole::User,
            content,
            fence_token: None,
            ..
        } if is_from_another_client(id, view) => {
            quote(content, view.prompt_from.unwrap_or("another client"))
        }
        SessionLogEntry::Error { message, .. } => Output::Text(error(message)),
        SessionLogEntry::HitlApprovalRequested { .. }
        | SessionLogEntry::InteractionRequested { .. } => Output::Text(waiting(view.session_url)),
        SessionLogEntry::HandoffCommitted {
            target_agent,
            target_session_id,
            ..
        } => Output::HandedOff {
            agent: target_agent.clone(),
            session_id: target_session_id.clone(),
        },
        SessionLogEntry::TurnEnd { .. } | SessionLogEntry::Cancel { .. } => Output::EndReply,
        // Written once no call of the round runs any more, and again if an answer wasn't enough.
        SessionLogEntry::SuspensionReady { .. } => Output::Waits(true),
        SessionLogEntry::InteractionResponse { .. } => Output::Waits(false),
        SessionLogEntry::Clear => Output::Cleared,
        _ => Output::Nothing,
    }
}

/// Whether the ID is one of a prompt that was sent from elsewhere, not one of the notes harnx
/// adds under the user's role.
fn is_from_another_client(id: &str, view: &View<'_>) -> bool {
    !id.starts_with(view.own_prefix)
        && !is_reserved_message_id(id)
        && !is_turn_resume_message_id(id)
}

/// The start of a prompt that `sender` wrote. One with only images has nothing to show.
fn quote(content: &MessageContent, sender: &str) -> Output<'static> {
    let text = content.to_text();
    let text = text.trim();
    if text.is_empty() {
        return Output::Nothing;
    }
    let shown = excerpt(text);
    let lines: Vec<&str> = shown.lines().collect();
    Output::Text(format!("> *From {sender}:* {}", lines.join("\n> ")))
}

/// On one line, because italics end at a blank one. They could end at an underscore too.
fn error(message: &str) -> String {
    let words: Vec<&str> = message.split_whitespace().collect();
    let shown = excerpt(&words.join(" "));
    let escaped = shown.replace('\\', "\\\\").replace('_', "\\_");
    format!("_(error: {escaped})_")
}

fn excerpt(text: &str) -> String {
    let mut shown: String = text.chars().take(EXCERPT_LIMIT).collect();
    if shown.len() < text.len() {
        shown.push('\u{2026}');
    }
    shown
}

fn waiting(session_url: Option<&str>) -> String {
    let link = session_url.map(|url| format!(" [Open the session]({url})"));
    format!(
        "_Waiting for an answer in the session._{}",
        link.unwrap_or_default()
    )
}

/// The piece of the agent's answer that `event` carries. Thoughts and what sub-agents say
/// aren't part of it.
pub fn live_text(event: &AgentEvent) -> Option<String> {
    let AgentEvent::Model(ModelEvent::MessageChunk { blocks }) = event else {
        return None;
    };
    let text: String = blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    (!text.is_empty()).then_some(text)
}

/// What a live event says about the rows of tools and sub-agents.
#[derive(Debug, PartialEq)]
pub enum LiveRow<'a> {
    Started {
        id: &'a str,
        /// What the tool does, if it has a template for that.
        summary: Option<&'a str>,
    },
    Child(&'a SubAgentProgress),
}

/// The news for a row that `event` carries. What a sub-agent does itself isn't shown.
pub fn live_row(event: &AgentEvent) -> Option<LiveRow<'_>> {
    match event {
        AgentEvent::Tool(ToolEvent::Started { id, markdown, .. }) => Some(LiveRow::Started {
            id,
            summary: markdown.as_deref(),
        }),
        AgentEvent::Turn(TurnEvent::SubAgentProgress(progress)) => Some(LiveRow::Child(progress)),
        AgentEvent::SubAgent { event, .. } => {
            live_row(event).filter(|row| matches!(row, LiveRow::Child(_)))
        }
        _ => None,
    }
}

/// Finds the messages compaction wrote to the log a second time.
///
/// After its marker, compaction adds the messages it keeps to the log again. Prompts from
/// clients may land between them, but the worker writes nothing else until all copies are there.
/// So the copies are over with a new reply, the end of the turn or the result of a compaction
/// that was asked for. Only its timestamp tells a new reply from a copy. The state is saved with
/// the position in the log, so that whoever takes over knows the copies too.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CopyFilter {
    /// Whether copies may come, because of a compaction that isn't over for sure.
    pub compacted: bool,
    /// The newest timestamp of a reply, with or without tool calls.
    pub newest_reply: Option<DateTime<Utc>>,
}

impl CopyFilter {
    /// Whether `entry` is a copy. Call this once for each entry, in order.
    ///
    /// A copied reply has its original timestamp or none, while a new one always has its own.
    /// Prompts can't be told apart like that, because clients add them without a timestamp. But
    /// only a worker's entries have a fence token, and after a compaction the user rows it writes
    /// are copies or notes of its own.
    pub fn is_copy(&mut self, entry: &SessionLogEntry) -> bool {
        match entry {
            SessionLogEntry::Compress { .. } => {
                self.compacted = true;
                false
            }
            SessionLogEntry::CompactResult { .. } | SessionLogEntry::TurnEnd { .. } => {
                self.compacted = false;
                false
            }
            SessionLogEntry::Message {
                role: MessageRole::User,
                fence_token,
                ..
            } => self.compacted && fence_token.is_some(),
            SessionLogEntry::Message {
                role: MessageRole::Assistant,
                timestamp,
                ..
            }
            | SessionLogEntry::ToolCalls { timestamp, .. } => self.is_copied_reply(*timestamp),
            _ => false,
        }
    }

    fn is_copied_reply(&mut self, timestamp: Option<DateTime<Utc>>) -> bool {
        let is_new = timestamp.is_some() && timestamp > self.newest_reply;
        self.newest_reply = self.newest_reply.max(timestamp);
        // The worker has written all copies before it goes on.
        self.compacted &= !is_new;
        self.compacted
    }
}

#[cfg(test)]
mod copy_tests;
#[cfg(test)]
mod tests;
