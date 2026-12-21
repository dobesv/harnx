//! `Input` — the composed user prompt for a turn: raw text, parsed
//! arguments, medias, tool-call context, session/agent bindings. Pure
//! data + pure accessors. Config-aware operations (from_str, stream,
//! create_client, build_messages, etc.) live in `harnx::config::input`
//! as free functions.

use crate::agent_config::AgentConfig;
use crate::crypto::sha256;
use crate::message::{ImageUrl, MessageContent, MessageContentPart, MessageContentToolCalls};
use crate::tool::{ToolDeclaration, ToolResult};

use std::collections::HashMap;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const SUMMARY_MAX_WIDTH: usize = 80;

#[derive(Debug, Clone)]
pub struct Input {
    text: String,
    pub raw: (String, Vec<String>),
    patched_text: Option<String>,
    pub last_reply: Option<String>,
    pub continue_output: Option<String>,
    pub regenerate: bool,
    pub medias: Vec<String>,
    pub attachment_refs: Vec<String>,
    pub data_urls: HashMap<String, String>,
    pub tool_calls: Option<MessageContentToolCalls>,
    pub resolved_tools: Option<Vec<ToolDeclaration>>,
    pub agent: AgentConfig,
    pub rag_name: Option<String>,
    pub with_session: bool,
    pub with_agent: bool,
    /// When true, `Session::build_messages` will prepend the agent's system
    /// prompt even though the session already has messages.  Set by
    /// `set_agent()` — the only path that swaps agents after construction
    /// (e.g. compaction).
    pub inject_system_prompt: bool,
    /// User text injected after tool-call results (pending message consumed
    /// mid-tool-loop).  Appended as a trailing User message in
    /// `build_messages()`.
    pub injected_user_text: Option<String>,
    /// When true, `begin_turn` must NOT append the turn's user message to the
    /// session log. Used by the NATS HA worker: in distributed mode clients
    /// append user `Message` entries to the durable log themselves, and the
    /// worker derives its turn input by reading those already-logged messages.
    /// Re-appending them would duplicate the user message AND reorder the
    /// assistant barrier past any concurrently-arrived messages (burying them
    /// before the barrier so they are never answered). The user messages are
    /// already present in the loaded `session.messages`, so the LLM still sees
    /// them; only the redundant durable append is suppressed.
    pub skip_user_log_append: bool,
    /// Durable user rows selected for this worker turn. Hydration restores any
    /// selected rows archived by concurrent compaction without appending them
    /// again to the log. Identity is the stable message ID (seq for legacy rows).
    pub durable_user_messages: Vec<crate::message::Message>,
    /// Durable user rows the mid-turn injection callback selected (already
    /// logged and admitted). The loop's input preparation pushes these into
    /// `session.messages` verbatim — ids and log seqs intact — instead of a
    /// fresh ID-less folded text message, so a later compaction re-logs them
    /// under their original identity instead of manufacturing unadmitted
    /// ID-less user rows. Empty for text-only injection (local modes).
    pub injected_user_messages: Vec<crate::message::Message>,
    /// History length before this round's input was persisted. Request building
    /// uses that prefix plus this Input, so request-only patches still reach the
    /// model without duplicating the durable user message. Runtime-local cursor,
    /// not execution authority; reset for a new tool round or injected message.
    pub session_input_start: Option<usize>,
    pub preferred_assistant_message_id: Option<String>,
    /// Durable timing context for this logical round. Request builders add it
    /// after user/tool context when the history prefix doesn't contain its receipt.
    /// Transport retries and fallback models retain it; the loop clears it only
    /// when advancing to the next logical round.
    pub timing_context: Option<TimingContext>,
    /// A harness note sent after everything else in a request. It belongs to
    /// the retry layer, which sets it only when a reply was stopped for
    /// repeating itself, to tell the model so. Every request of that call
    /// (the retry, backoff retries and fallback models) carries it until one
    /// succeeds. The retry layer clears it when a call starts, so a value set
    /// beforehand is discarded, and again after a successful model call. It is
    /// never persisted.
    pub transient_note: Option<String>,
    /// This round's context-size note (`config/context_size_notice.rs`).
    /// It is persisted before the request is built; request building adds
    /// this copy after the timing note when the history prefix doesn't
    /// already hold it. Cleared with the timing context between rounds.
    pub context_size_note: Option<crate::message::Message>,
    /// Context added by lifecycle event hooks and the pending context queue.
    /// Unlike `injected_user_text`, which on worker mid-turn rounds
    /// carries folded durable rows that only exist in memory — this text has
    /// no other durable copy, so `begin_turn` appends it to the session log
    /// even under `skip_user_log_append`, and request building adds it as a
    /// trailing user message. The agent loop clears it once per round (#2198).
    pub hook_context: Option<String>,
    /// The agent's accepted compact request from the round that just
    /// finished. The loop sets it when advancing past that round and the next
    /// preflight takes it, so it fires at most once and never outlives the
    /// in-memory turn (a cancelled round or a restart doesn't compact).
    pub agent_compaction: Option<crate::tool::AgentCompactRequest>,
    /// Whether this round delivers new outside input, which exempts it from
    /// the compaction-without-input limit. `None` lets the loop infer it from
    /// the input's shape (a fresh local prompt or folded steering counts);
    /// `Some(true)` marks a worker turn derived from newly admitted messages;
    /// `Some(false)` marks rounds that carry no new input (tool rounds,
    /// resumed turns, hook resumes).
    pub outside_input: Option<bool>,
    /// Set on the input a stop-hook or pending-context resume starts its new
    /// round with. `begin_turn` logs that round's user row under a
    /// turn-resume id (`runtime_note::TURN_RESUME_ID_PREFIX`), so a replay
    /// after a restart doesn't restart the compaction count at it.
    pub turn_resume: bool,
}

#[derive(Debug, Clone)]
pub struct TimingContext {
    pub receipt: crate::timing_identity::TimingReceipt,
    pub message: crate::message::Message,
}

impl Input {
    /// Construct a new `Input` with the given `text`, `raw` (original user
    /// input + any file paths), and `agent`. All other fields start at their
    /// defaults (`patched_text: None`, empty medias/data_urls, etc.); callers
    /// set further fields through the remaining `pub` fields as needed.
    pub fn new(text: String, raw: (String, Vec<String>), agent: AgentConfig) -> Self {
        Self {
            text,
            raw,
            patched_text: None,
            last_reply: None,
            continue_output: None,
            regenerate: false,
            medias: Vec::new(),
            attachment_refs: Vec::new(),
            data_urls: HashMap::new(),
            tool_calls: None,
            resolved_tools: None,
            agent,
            rag_name: None,
            with_session: false,
            with_agent: false,
            inject_system_prompt: true,
            injected_user_text: None,
            skip_user_log_append: false,
            durable_user_messages: Vec::new(),
            injected_user_messages: Vec::new(),
            session_input_start: None,
            preferred_assistant_message_id: None,
            timing_context: None,
            transient_note: None,
            context_size_note: None,
            hook_context: None,
            agent_compaction: None,
            outside_input: None,
            turn_resume: false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.medias.is_empty()
    }

    pub fn data_urls(&self) -> HashMap<String, String> {
        self.data_urls.clone()
    }

    pub fn tool_calls(&self) -> &Option<MessageContentToolCalls> {
        &self.tool_calls
    }

    pub fn text(&self) -> String {
        match self.patched_text.clone() {
            Some(text) => text,
            None => self.text.clone(),
        }
    }

    /// Return the unpatched original text without applying `patched_text`.
    /// Use this when the caller specifically needs the user's raw input
    /// (e.g. as a RAG search query that populates `patched_text`).
    pub fn raw_text(&self) -> &str {
        &self.text
    }

    pub fn clear_patch(&mut self) {
        self.patched_text = None;
    }

    pub fn set_patched_text(&mut self, patched_text: Option<String>) {
        self.patched_text = patched_text;
    }

    pub fn set_text(&mut self, text: String) {
        self.text = text;
    }

    pub fn continue_output(&self) -> Option<&str> {
        self.continue_output.as_deref()
    }

    pub fn set_continue_output(&mut self, output: &str) {
        let output = match &self.continue_output {
            Some(v) => format!("{v}{output}"),
            None => output.to_string(),
        };
        self.continue_output = Some(output);
    }

    pub fn regenerate(&self) -> bool {
        self.regenerate
    }

    pub fn rag_name(&self) -> Option<&str> {
        self.rag_name.as_deref()
    }

    pub fn merge_tool_results(
        mut self,
        output: String,
        thought: Option<String>,
        tool_results: Vec<ToolResult>,
    ) -> Self {
        self.session_input_start = None;
        // Only the round advance that produced a request may set it.
        self.agent_compaction = None;
        match self.tool_calls.as_mut() {
            Some(exist_tool_results) => {
                exist_tool_results.merge(tool_results, output, thought);
            }
            None => {
                self.tool_calls = Some(MessageContentToolCalls::new(tool_results, output, thought))
            }
        }
        self
    }

    pub fn set_injected_user_text(&mut self, text: String) {
        self.session_input_start = None;
        self.injected_user_text = Some(text);
        // A plain-text injection replaces any prior message-based injection:
        // keeping stale messages would append them (with their durable
        // identity) on top of the new text.
        self.injected_user_messages.clear();
    }

    /// Set mid-turn injection from the durable user rows the callback
    /// selected: the folded text the loop consumes plus the messages
    /// themselves, so input preparation can preserve their admission
    /// identity in session memory. Replaces any prior injection.
    pub fn set_injected_user_messages(&mut self, messages: Vec<crate::message::Message>) {
        self.session_input_start = None;
        self.injected_user_text = Some(
            messages
                .iter()
                .map(|message| message.content.to_text())
                .collect::<Vec<_>>()
                .join("\n\n"),
        );
        self.injected_user_messages = messages;
    }

    pub fn injected_user_text(&self) -> Option<&str> {
        self.injected_user_text.as_deref()
    }

    /// Queue hook-added context for the next model call. It becomes a trailing
    /// user message in both the durable log and the request, then the loop
    /// clears it when the round advances. Empty text is ignored.
    pub fn push_hook_context(&mut self, context: &str) {
        if context.trim().is_empty() {
            return;
        }
        match &mut self.hook_context {
            Some(existing) if !existing.is_empty() => {
                existing.push_str("\n\n");
                existing.push_str(context);
            }
            _ => self.hook_context = Some(context.to_string()),
        }
    }

    pub fn hook_context(&self) -> Option<&str> {
        self.hook_context.as_deref()
    }

    pub fn agent(&self) -> &AgentConfig {
        &self.agent
    }

    pub fn agent_mut(&mut self) -> &mut AgentConfig {
        &mut self.agent
    }

    pub fn with_session(&self) -> bool {
        self.with_session
    }

    pub fn set_preferred_assistant_message_id(&mut self, message_id: String) {
        self.preferred_assistant_message_id = Some(message_id);
    }

    pub fn preferred_assistant_message_id(&self) -> Option<&str> {
        self.preferred_assistant_message_id.as_deref()
    }

    pub fn with_agent(&self) -> bool {
        self.with_agent
    }

    pub fn inject_system_prompt(&self) -> bool {
        self.inject_system_prompt
    }

    pub fn summary(&self) -> String {
        let text: String = self
            .text
            .trim()
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if text.width_cjk() > SUMMARY_MAX_WIDTH {
            let mut sum_width = 0;
            let mut chars = vec![];
            for c in text.chars() {
                sum_width += c.width_cjk().unwrap_or(1);
                if sum_width > SUMMARY_MAX_WIDTH - 3 {
                    chars.extend(['.', '.', '.']);
                    break;
                }
                chars.push(c);
            }
            chars.into_iter().collect()
        } else {
            text
        }
    }

    pub fn raw(&self) -> String {
        let (text, files) = &self.raw;
        let mut segments = files.to_vec();
        if !segments.is_empty() {
            segments.insert(0, ".file".into());
        }
        if !text.is_empty() {
            if !segments.is_empty() {
                segments.push("--".into());
            }
            segments.push(text.clone());
        }
        segments.join(" ")
    }

    pub fn render(&self) -> String {
        let text = self.text();
        if self.medias.is_empty() {
            return text;
        }
        let tail_text = if text.is_empty() {
            String::new()
        } else {
            format!(" -- {text}")
        };
        let files: Vec<String> = self
            .medias
            .iter()
            .cloned()
            .map(|url| resolve_data_url(&self.data_urls, url))
            .collect();
        format!(".file {}{}", files.join(" "), tail_text)
    }

    pub fn message_content(&self) -> MessageContent {
        if self.medias.is_empty() && self.attachment_refs.is_empty() {
            MessageContent::Text(self.text())
        } else {
            let mut list: Vec<MessageContentPart> = self
                .medias
                .iter()
                .chain(self.attachment_refs.iter())
                .cloned()
                .map(|url| MessageContentPart::ImageUrl {
                    image_url: ImageUrl { url },
                })
                .collect();
            if !self.text.is_empty() {
                list.insert(0, MessageContentPart::Text { text: self.text() });
            }
            MessageContent::Array(list)
        }
    }

    pub fn set_attachment_refs(&mut self, attachment_refs: Vec<String>) {
        self.attachment_refs = attachment_refs;
    }
}

pub fn resolve_data_url(data_urls: &HashMap<String, String>, data_url: String) -> String {
    if data_url.starts_with("data:") {
        let hash = sha256(&data_url);
        if let Some(path) = data_urls.get(&hash) {
            return path.to_string();
        }
        data_url
    } else {
        data_url
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// set_injected_user_text replaces a prior message-based injection: stale
    /// messages must not survive to be appended with their durable identity.
    #[test]
    fn set_injected_user_text_clears_injected_user_messages() {
        let mut input = Input::new(
            String::new(),
            (String::new(), Vec::new()),
            crate::agent_config::AgentConfig::default(),
        );
        let message = crate::message::Message::new(
            crate::message::MessageRole::User,
            crate::message::MessageContent::Text("queued".into()),
        )
        .with_id("admitted-1");
        input.set_injected_user_messages(vec![message]);
        assert_eq!(input.injected_user_messages.len(), 1);

        input.set_injected_user_text("plain injection".to_string());
        assert_eq!(
            input.injected_user_text(),
            Some("plain injection"),
            "plain-text setter must keep the folded text"
        );
        assert!(
            input.injected_user_messages.is_empty(),
            "plain-text setter must clear stale injected messages"
        );
    }
}
