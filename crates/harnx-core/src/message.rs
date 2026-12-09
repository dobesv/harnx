//! Chat message data types used across the client and engine. Pure data
//! types only — display helpers (`render_message_input`) and Model-aware
//! helpers (`patch_messages`) live in `harnx/src/client/message.rs` where
//! they have access to the terminal-color utilities and the `Model`
//! configuration type respectively.

use serde::{Deserialize, Serialize};

use crate::tool::ToolResult;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Message {
    pub role: MessageRole,
    pub content: MessageContent,
    /// Stable persisted message id from session log replay. `None` for
    /// pre-P1.5 session entries or messages not yet persisted.
    /// Never serialised — source of truth stays on `SessionLogEntry`.
    #[serde(skip)]
    pub id: Option<String>,
    /// 0-based index of the YAML document in the session log that produced
    /// this message. Set during log replay; `None` for messages created
    /// during a live session (before they are persisted and reloaded).
    /// Never serialised — not sent to the LLM.
    #[serde(skip)]
    pub log_seq: Option<usize>,
    /// Stored log timestamp for message-like entries. Seq is positional-only;
    /// timestamp is persisted in YAML and propagated for transcript rendering.
    #[serde(skip)]
    pub log_timestamp: Option<chrono::DateTime<chrono::Utc>>,
}

impl Default for Message {
    fn default() -> Self {
        Self {
            role: MessageRole::User,
            content: MessageContent::Text(String::new()),
            id: None,
            log_seq: None,
            log_timestamp: None,
        }
    }
}

impl Message {
    pub fn new(role: MessageRole, content: MessageContent) -> Self {
        Self {
            role,
            content,
            id: None,
            log_seq: None,
            log_timestamp: None,
        }
    }

    /// Match a persisted selection by its stable ID, or its log sequence for
    /// legacy selections without an ID. Unpersisted messages have no identity.
    pub fn same_identity(&self, selected: &Self) -> bool {
        if let Some(id) = selected.id.as_ref() {
            self.id.as_ref() == Some(id)
        } else {
            selected.log_seq.is_some() && self.log_seq == selected.log_seq
        }
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn with_log_seq(mut self, seq: usize) -> Self {
        self.log_seq = Some(seq);
        self
    }

    pub fn with_log_timestamp(mut self, timestamp: chrono::DateTime<chrono::Utc>) -> Self {
        self.log_timestamp = Some(timestamp);
        self
    }

    pub fn merge_system(&mut self, system: MessageContent) {
        match (&mut self.content, system) {
            (MessageContent::Text(text), MessageContent::Text(system_text)) => {
                self.content = MessageContent::Array(vec![
                    MessageContentPart::Text { text: system_text },
                    MessageContentPart::Text {
                        text: text.to_string(),
                    },
                ])
            }
            (MessageContent::Array(list), MessageContent::Text(system_text)) => {
                list.insert(0, MessageContentPart::Text { text: system_text })
            }
            (MessageContent::Text(text), MessageContent::Array(mut system_list)) => {
                system_list.push(MessageContentPart::Text {
                    text: text.to_string(),
                });
                self.content = MessageContent::Array(system_list);
            }
            (MessageContent::Array(list), MessageContent::Array(mut system_list)) => {
                system_list.append(list);
                self.content = MessageContent::Array(system_list);
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    System,
    Assistant,
    User,
    Tool,
}

#[allow(dead_code)]
impl MessageRole {
    pub fn is_system(&self) -> bool {
        matches!(self, MessageRole::System)
    }

    pub fn is_user(&self) -> bool {
        matches!(self, MessageRole::User)
    }

    pub fn is_assistant(&self) -> bool {
        matches!(self, MessageRole::Assistant)
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Array(Vec<MessageContentPart>),
    // Note: This type is primarily for convenience and does not exist in OpenAI's API.
    ToolCalls(MessageContentToolCalls),
}

impl MessageContent {
    /// Extract text content from this message.
    ///
    /// Returns an empty string for `ToolCalls` content, which carries tool results,
    /// assistant text, and optional thought — not raw text. Callers that need to
    /// summarize `ToolCalls` (e.g., transcript builders, compaction) should match
    /// on `MessageContent::ToolCalls` directly and extract `calls.text`,
    /// `calls.thought`, and `result.call.name` rather than using this method.
    pub fn to_text(&self) -> String {
        match self {
            MessageContent::Text(text) => text.to_string(),
            MessageContent::Array(list) => {
                let mut parts = vec![];
                for item in list {
                    if let MessageContentPart::Text { text } = item {
                        parts.push(text.clone())
                    }
                }
                parts.join("\n\n")
            }
            MessageContent::ToolCalls(_) => String::new(),
        }
    }

    /// Format message content for human-readable transcripts.
    ///
    /// Unlike [`Self::to_text`], this preserves image references as visible
    /// attachment markers. Model-facing callers should continue using `to_text`.
    pub fn to_transcript_text(&self) -> String {
        match self {
            MessageContent::Text(text) => text.to_string(),
            MessageContent::Array(list) => list
                .iter()
                .map(|item| match item {
                    MessageContentPart::Text { text } => text.clone(),
                    MessageContentPart::ImageUrl { image_url } => {
                        format!("[image attachment: {}]", image_url.url)
                    }
                })
                .collect::<Vec<_>>()
                .join("\n\n"),
            MessageContent::ToolCalls(_) => String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MessageContentPart {
    Text { text: String },
    ImageUrl { image_url: ImageUrl },
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ImageUrl {
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct MessageContentToolCalls {
    pub tool_results: Vec<ToolResult>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thought: Option<String>,
    pub sequence: bool,
    /// Generation boundaries for merged non-session tool rounds. Aggregate
    /// text/thought remain available to older readers and rendering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rounds: Vec<ToolCallRound>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ToolCallRound {
    pub tool_count: usize,
    pub text: String,
    pub thought: Option<String>,
}

impl MessageContentToolCalls {
    /// Whether `rounds` splits `tool_results` exactly: every round has calls
    /// and the counts add up. Replays fall back to one combined round
    /// otherwise.
    pub fn has_consistent_rounds(&self) -> bool {
        !self.rounds.is_empty()
            && self.rounds.iter().all(|round| round.tool_count > 0)
            && self
                .rounds
                .iter()
                .try_fold(0usize, |total, round| total.checked_add(round.tool_count))
                == Some(self.tool_results.len())
    }

    pub fn new(tool_results: Vec<ToolResult>, text: String, thought: Option<String>) -> Self {
        Self {
            tool_results,
            text,
            thought,
            sequence: false,
            rounds: Vec::new(),
        }
    }

    pub fn merge(&mut self, tool_results: Vec<ToolResult>, text: String, thought: Option<String>) {
        if self.rounds.is_empty() && !self.sequence {
            self.rounds.push(ToolCallRound {
                tool_count: self.tool_results.len(),
                text: self.text.clone(),
                thought: self.thought.clone(),
            });
        }
        if !self.rounds.is_empty() {
            self.rounds.push(ToolCallRound {
                tool_count: tool_results.len(),
                text: text.clone(),
                thought: thought.clone(),
            });
        }
        self.tool_results.extend(tool_results);
        if !text.is_empty() {
            if !self.text.is_empty() {
                self.text.push_str("\n\n");
            }
            self.text.push_str(&text);
        }
        if let Some(new_thought) = thought {
            if let Some(old_thought) = self.thought.as_mut() {
                old_thought.push_str("\n\n");
                old_thought.push_str(&new_thought);
            } else {
                self.thought = Some(new_thought);
            }
        }
        self.sequence = true;
    }
}

pub fn extract_system_message(messages: &mut Vec<Message>) -> Option<Vec<String>> {
    if messages[0].role.is_system() {
        let system_message = messages.remove(0);
        let parts = match system_message.content {
            MessageContent::Text(s) => vec![s],
            MessageContent::Array(list) => list
                .into_iter()
                .filter_map(|p| {
                    if let MessageContentPart::Text { text } = p {
                        Some(text)
                    } else {
                        None
                    }
                })
                .collect(),
            MessageContent::ToolCalls(_) => vec![],
        };
        if parts.is_empty() {
            return None;
        }
        return Some(parts);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{ImageUrl, Message, MessageContent, MessageContentPart};

    fn text(text: &str) -> MessageContentPart {
        MessageContentPart::Text {
            text: text.to_string(),
        }
    }

    fn image(url: &str) -> MessageContentPart {
        MessageContentPart::ImageUrl {
            image_url: ImageUrl {
                url: url.to_string(),
            },
        }
    }

    #[test]
    fn same_identity_prefers_selected_id_and_falls_back_to_legacy_sequence() {
        let message = |id: Option<&str>, log_seq| Message {
            id: id.map(str::to_owned),
            log_seq,
            ..Default::default()
        };
        for (live_id, live_seq, selected_id, selected_seq, expected) in [
            (Some("prompt"), Some(10), Some("prompt"), Some(1), true),
            (Some("other"), Some(1), Some("prompt"), Some(1), false),
            (None, Some(1), Some("prompt"), Some(1), false),
            (None, Some(1), None, Some(1), true),
            (Some("new-id"), Some(1), None, Some(1), true),
            (None, Some(2), None, Some(1), false),
            (None, None, None, None, false),
            (None, Some(1), None, None, false),
            (Some("prompt"), None, Some("prompt"), None, true),
        ] {
            let live = message(live_id, live_seq);
            let selected = message(selected_id, selected_seq);
            assert_eq!(
                live.same_identity(&selected),
                expected,
                "live: {live:?}, selected: {selected:?}"
            );
        }
    }

    #[test]
    fn transcript_text_matches_to_text_for_text_only_array() {
        let content = MessageContent::Array(vec![text("first"), text("second")]);

        assert_eq!(content.to_transcript_text(), content.to_text());
        assert_eq!(content.to_transcript_text(), "first\n\nsecond");
    }

    #[test]
    fn transcript_text_marks_image_after_text() {
        let content = MessageContent::Array(vec![text("describe this"), image("cid:abc123")]);

        assert_eq!(
            content.to_transcript_text(),
            "describe this\n\n[image attachment: cid:abc123]"
        );
    }

    #[test]
    fn transcript_text_for_image_only_is_non_empty() {
        let content = MessageContent::Array(vec![image("cid:image-only")]);
        let transcript = content.to_transcript_text();

        assert_eq!(transcript, "[image attachment: cid:image-only]");
        assert!(!transcript.is_empty());
    }

    #[test]
    fn transcript_text_preserves_multiple_image_order() {
        let content = MessageContent::Array(vec![
            image("cid:first"),
            text("between"),
            image("cid:second"),
        ]);

        assert_eq!(
            content.to_transcript_text(),
            "[image attachment: cid:first]\n\nbetween\n\n[image attachment: cid:second]"
        );
    }
}
