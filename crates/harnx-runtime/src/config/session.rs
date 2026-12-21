pub(crate) mod replay;
pub(crate) use replay::interrupted_tool_outputs;
#[cfg(test)]
pub(crate) use replay::load_from_log_for_test;
#[cfg(test)]
use replay::LOST_TOOL_RESPONSE_ERROR;
pub(crate) use replay::PENDING_TOOL_RESPONSE_ERROR;
pub use replay::{
    is_pending_tool_result, is_synthetic_tool_result, replay_log_entries_for_external,
    replay_nats_entries_into_session, INTERRUPTED_TOOL_RESPONSE_ERROR, RUNTIME_NOTE_PREFIX,
};

pub(crate) mod earlier_results;
mod input_append;
pub(crate) use input_append::prepare_input;
use input_append::{append_session_message, begin_turn};

pub(crate) use super::session_persistence::active_session_sink;
#[cfg(test)]
pub(crate) use super::session_persistence::attach_memory_log;
pub use super::session_persistence::{
    active_session_sink_with_storage_key, append_event, capture_title_target,
    install_session_sink_if_missing, persist_active_session_override, persist_session_overrides,
    record_title, record_title_captured, record_title_durably, session_overrides, CompactionFence,
    SessionAppendSink, TitleRecord, TitleWriteTarget,
};
use super::session_persistence::{
    append_event_seq, append_event_status, require_authoritative_appends, AppendStatus,
};
#[cfg(test)]
pub(crate) use super::session_persistence::{attach_shared_memory_log, MemorySessionLogSink};
pub use super::session_tool_results::add_tool_results;
pub(crate) use super::session_tool_results::{prepare_tool_results, prepare_tool_results_in_place};
use super::*;
use crate::nats_session::new_client_message_id;

pub use harnx_core::session::{Session, SessionLogEntry};

#[cfg(test)]
use std::sync::Arc;

use crate::client::{CompletionTokenUsage, Message, MessageContent, MessageRole};
use harnx_core::{
    event::{AgentEvent, SessionEvent},
    sink::emit_agent_event,
};

use anyhow::Result;
use chrono::Utc;

use crate::utils::session_name::{decode_timestamp_session_id, generate_session_id};

pub fn new(config: &Config, name: &str, working_dir: Option<&std::path::Path>) -> Result<Session> {
    let agent = config.extract_agent();
    let session_id = if uuid::Uuid::parse_str(name)
        .ok()
        .is_some_and(|uuid| uuid.get_version_num() == 7)
        || decode_timestamp_session_id(name).is_some()
    {
        name.to_string()
    } else {
        generate_session_id(|_| false)
    };
    let mut session = Session {
        id: name.to_string(),
        session_id: Some(session_id),
        working_dir: working_dir.map(|path| path.to_string_lossy().into_owned()),
        ..Default::default()
    };
    session.set_agent(&agent)?;
    if let Some((remote_agent, _)) = &config.remote_agent {
        session.agent_name = Some(remote_agent.clone());
    }
    session.dirty = false;
    Ok(session)
}

pub(crate) fn collect_raw_log_entries(
    content: &str,
    name: &str,
) -> Result<Vec<(usize, SessionLogEntry)>> {
    replay::LogSource { content, name }.entries()
}

pub fn render(session: &Session) -> Result<String> {
    let mut items = vec![];

    items.push((
        "model",
        format!(
            "{} (vision: {})",
            session.model().id(),
            session.model().supports_vision()
        ),
    ));

    let title = match session.title() {
        Some(title) if session.title_last_updated_tokens() == usize::MAX => {
            format!("{title} (manual)")
        }
        Some(title) => title.to_string(),
        None => "(none)".to_string(),
    };
    items.push(("title", title));

    if let Some(temperature) = session.temperature() {
        items.push(("temperature", temperature.to_string()));
    }
    if let Some(top_p) = session.top_p() {
        items.push(("top_p", top_p.to_string()));
    }

    if let Some(use_tools) = session.use_tools() {
        items.push(("use_tools", use_tools.join(",")));
    }
    if let Some(bash_tools) = session.bash_tools() {
        items.push(("bash_tools", bash_tools.join(",")));
    }

    if !session.model_fallbacks.is_empty() {
        items.push(("model_fallbacks", session.model_fallbacks.join(",")));
    }

    if let Some(compress_threshold) = session.compress_threshold {
        items.push(("compress_threshold", compress_threshold.to_string()));
    }

    if let Some(max_input_tokens) = session.model().max_input_tokens() {
        items.push(("max_input_tokens", max_input_tokens.to_string()));
    }

    let (tokens, percent) = session.tokens_usage();
    let tokens_str = if percent > 0.0 {
        format!("{tokens} ({percent}%)")
    } else {
        tokens.to_string()
    };
    items.push(("tokens", tokens_str));

    let message_count = session.messages.iter().filter(|m| m.role.is_user()).count();
    items.push(("turns", message_count.to_string()));

    let lines: Vec<String> = items
        .iter()
        .map(|(name, value)| format!("{name:<20}{value}"))
        .collect();

    Ok(lines.join("\n"))
}

/// Appends YAML log entry/entries for `msg` to `content`.
///
/// Tool-role messages containing `MessageContent::ToolCalls` are split
/// into a `tool_calls` entry (the LLM's request) followed by a
/// `tool_results` entry (the tool outputs), matching the format that
/// `replay_log_entries` expects. All other messages are written as a
/// single `message` entry.
fn persisted_message_id() -> String {
    new_client_message_id()
}

pub fn to_agent(session: &Session) -> Agent {
    Agent::new(
        session
            .to_agent_config()
            .expect("session agent config should always be valid"),
    )
}

// qual:api -- retained public materialized compaction helper; incremental replay applies its own action.
pub fn compress(session: &mut Session, prompt: String) {
    session.context_tokens = None;
    session.compressed_messages.append(&mut session.messages);
    session.compaction_summary = Some(prompt.clone());
    let marker = append_event_status(session, &SessionLogEntry::Compress { prompt });
    // Replay counts `Compress` entries, so the epoch only advances once the
    // marker is durable (or there is no log to disagree with).
    if marker.is_complete() || super::session_persistence::detached_sink(session).is_none() {
        session.compaction_count += 1;
        session.compactions_since_prompt += 1;
    }
    session.update_tokens();
    if !marker.is_complete() {
        session.dirty = true;
    }
}

/// Compact messages before `keep_from`, keeping `messages[keep_from..]` verbatim.
/// The dropped messages move to `compressed_messages`; the new message list is
/// the kept suffix, while summary stays in `session.compaction_summary`.
///
/// Log layout: `Compress` marker → re-logged kept messages → `CompactResult`.
/// The `Compress` entry is NOT the final entry; kept messages follow it so replay
/// can reconstruct the active transcript without stored indices. `CompactResult`
/// (manual) or `TurnEnd` (automatic) terminates the compaction span.
pub fn compress_keeping_recent(session: &mut Session, prompt: String, keep_from: usize) {
    let plan = super::compaction::KeepPlan {
        prompt_idx: None,
        tail_from: keep_from,
    };
    let appended = CompactionLog::plan(session, prompt, plan).append();
    appended.apply(session);
}

/// The log entries that record a compaction, planned from the session and
/// appended without borrowing it, so a caller holding the session under the
/// config lock can drop the guard for the NATS round trips.
pub(crate) struct CompactionLog {
    session_id: String,
    sink: Option<Arc<dyn SessionAppendSink>>,
    summary: String,
    /// Indices of messages to keep, in order (prompt first, then tail).
    /// May be non-contiguous when the latest prompt precedes the tail.
    kept_indices: Vec<usize>,
    message_count: usize,
    log_entry_count: usize,
    /// The entries that re-log each kept message, in kept order.
    entries: Vec<Vec<SessionLogEntry>>,
}

/// A [`CompactionLog`] after its entries were appended, ready to apply.
pub(crate) struct AppendedCompaction {
    summary: String,
    /// Indices of kept messages in the original message list, in kept order.
    kept_indices: Vec<usize>,
    message_count: usize,
    /// The log position of each kept message's first entry. Fenced
    /// compaction records acknowledged positions to match NATS replay.
    entry_seqs: Vec<Option<usize>>,
    log_entry_count: usize,
    all_appended: bool,
    /// Whether the `Compress` marker is in the log, or there's no log at
    /// all. Replay counts markers, so only then does the epoch advance.
    marker_durable: bool,
    checked_through: Option<usize>,
}

impl CompactionLog {
    pub(crate) fn plan(
        session: &Session,
        summary: String,
        keep_plan: super::compaction::KeepPlan,
    ) -> Self {
        let kept_indices = keep_plan.kept_indices(session.messages.len());
        let entries: Vec<Vec<SessionLogEntry>> = kept_indices
            .iter()
            .filter_map(|&idx| session.messages.get(idx).map(relog_entries))
            .collect();
        Self {
            session_id: session.id().to_string(),
            sink: super::session_persistence::detached_sink(session),
            summary,
            kept_indices,
            message_count: session.messages.len(),
            log_entry_count: session.log_entry_count,
            entries,
        }
    }

    /// Append `Compress`, then re-log the kept set in order (prompt, then tail).
    /// Replay archives the old window at the marker and rebuilds the active
    /// transcript from the fresh entries without any stored indices.
    pub(crate) fn append(self) -> AppendedCompaction {
        let mut log_entry_count = self.log_entry_count;
        let marker_appended = self.append_one(&self.marker(), &mut log_entry_count);
        self.append_kept(log_entry_count, marker_appended, None)
    }

    pub(crate) fn append_at_snapshot(self, fence: &CompactionFence) -> Result<AppendedCompaction> {
        let Some(sink) = &self.sink else {
            return Ok(self.append());
        };
        // Re-log only after the marker is confirmed. A rejected marker leaves
        // the original window active, where re-logging would duplicate entries.
        let seq = sink.append_compaction_marker(&self.marker(), fence)?;
        Ok(self.append_kept(seq as usize, true, Some(seq as usize)))
    }

    fn marker(&self) -> SessionLogEntry {
        SessionLogEntry::Compress {
            prompt: self.summary.clone(),
        }
    }

    fn append_kept(
        self,
        mut log_entry_count: usize,
        marker_appended: bool,
        mut checked_through: Option<usize>,
    ) -> AppendedCompaction {
        let marker_durable = marker_appended || self.sink.is_none();
        let mut all_appended = marker_appended;
        let mut entry_seqs = Vec::with_capacity(self.entries.len());
        let use_durable_sequences = checked_through.is_some();
        for entries in &self.entries {
            let mut entry_seq = (!use_durable_sequences).then_some(log_entry_count);
            for (index, entry) in entries.iter().enumerate() {
                let appended = self.append_one(entry, &mut log_entry_count);
                all_appended &= appended;
                if use_durable_sequences && index == 0 {
                    entry_seq = appended.then_some(log_entry_count);
                }
                // Only our contiguous appends extend the checked prefix.
                // A gap can contain a user row this session has yet to load.
                if appended
                    && checked_through.is_some_and(|seq| seq.saturating_add(1) == log_entry_count)
                {
                    checked_through = Some(log_entry_count);
                }
            }
            entry_seqs.push(entry_seq);
        }
        AppendedCompaction {
            summary: self.summary,
            kept_indices: self.kept_indices,
            message_count: self.message_count,
            entry_seqs,
            log_entry_count,
            all_appended,
            marker_durable,
            checked_through,
        }
    }

    fn append_one(&self, entry: &SessionLogEntry, log_entry_count: &mut usize) -> bool {
        let seq =
            super::session_persistence::append_through(self.sink.as_ref(), &self.session_id, entry)
                .ok()
                .flatten();
        if let Some(seq) = seq {
            *log_entry_count = seq as usize;
        }
        seq.is_some()
    }
}

impl AppendedCompaction {
    pub(crate) fn apply(self, session: &mut Session) {
        if session.messages.len() != self.message_count {
            log::warn!(
                "session messages changed while compaction was being persisted: session_id={} planned={} now={}",
                session.id(),
                self.message_count,
                session.messages.len()
            );
        }
        let mut kept_indices = self.kept_indices.into_iter().peekable();
        for (index, message) in std::mem::take(&mut session.messages)
            .into_iter()
            .enumerate()
        {
            if kept_indices.peek() == Some(&index) {
                kept_indices.next();
                session.messages.push(message);
            } else if index >= self.message_count {
                // Don't archive input that arrived while the config lock was
                // released for persistence; it wasn't in the summarizer input.
                session.messages.push(message);
            } else {
                session.compressed_messages.push(message);
            }
        }
        session.compaction_summary = Some(self.summary);
        if self.marker_durable {
            session.compaction_count += 1;
            session.compactions_since_prompt += 1;
        }
        if let Some(seq) = self.checked_through {
            session.compaction_checked_through = seq;
        }
        session.context_tokens = None;
        for (message, seq) in session.messages.iter_mut().zip(self.entry_seqs) {
            message.log_seq = seq;
        }
        session.log_entry_count = session.log_entry_count.max(self.log_entry_count);
        if !self.all_appended {
            session.dirty = true;
        }
        session.update_tokens();
    }
}

/// The entry (or the `ToolCalls`+`ToolResults` pair) an in-memory message
/// round-trips from. Used to re-log kept messages after a `Compress`
/// event so the NATS log is self-describing (no stored index).
fn relog_entries(msg: &Message) -> Vec<SessionLogEntry> {
    if msg.role == MessageRole::Tool {
        if let MessageContent::ToolCalls(tc) = &msg.content {
            let calls: Vec<crate::tool::ToolCall> =
                tc.tool_results.iter().map(|r| r.call.clone()).collect();
            let results: Vec<harnx_core::session::ToolOutput> = tc
                .tool_results
                .iter()
                .map(harnx_core::session::ToolOutput::from)
                .collect();
            return vec![
                SessionLogEntry::ToolCalls {
                    text: tc.text.clone(),
                    thought: tc.thought.clone(),
                    calls,
                    timestamp: msg.log_timestamp,
                    fence_token: None,
                },
                SessionLogEntry::ToolResults {
                    handoff_selection: None,
                    results,
                    timestamp: msg.log_timestamp,
                },
            ];
        }
    }
    vec![SessionLogEntry::Message {
        id: msg.id.clone(),
        role: msg.role,
        content: msg.content.clone(),
        timestamp: msg.log_timestamp,
        fence_token: None,
    }]
}

/// Record an assistant turn that produced plain text (no tool calls).
/// Handles the first-turn agent setup, optional user-message push, and
/// continue/regenerate edit modes.  Exactly one `Message(Assistant,
/// Text)` log entry is appended.
pub fn add_assistant_text(
    session: &mut Session,
    input: &Input,
    output: &str,
    thought: Option<&str>,
) -> Result<()> {
    if input.continue_output().is_some() {
        if let Some(message) = session.messages.last_mut() {
            if let MessageContent::Text(text) = &mut message.content {
                *text = format!("{text}{output}");
            }
        }
        session.dirty = true;
    } else if input.regenerate() {
        if let Some(message) = session.messages.last_mut() {
            if let MessageContent::Text(text) = &mut message.content {
                *text = output.to_string();
            }
        }
        session.dirty = true;
    } else {
        let mut all_appended = begin_turn(session, input, output)?;
        let content = match thought {
            Some(v) => MessageContent::Text(format!("<think>\n{v}\n</think>\n{output}")),
            _ => MessageContent::Text(output.to_string()),
        };
        let seq = session.next_seq();
        let timestamp = Utc::now();
        let message_id = input
            .preferred_assistant_message_id()
            .map(ToOwned::to_owned)
            .unwrap_or_else(persisted_message_id);
        let assistant_msg = Message::new(MessageRole::Assistant, content)
            .with_id(message_id.clone())
            .with_log_seq(seq)
            .with_log_timestamp(timestamp);
        all_appended &= append_event_status(
            session,
            &SessionLogEntry::Message {
                id: Some(message_id),
                role: assistant_msg.role,
                content: assistant_msg.content.clone(),
                timestamp: Some(timestamp),
                fence_token: None,
            },
        );
        session.messages.push(assistant_msg);
        emit_agent_event(AgentEvent::Session(SessionEvent::LogSeqAssigned { seq }));
        session.dirty = !all_appended.is_complete();
        require_authoritative_appends(session, all_appended, "assistant response")?;
    }
    session.update_tokens();
    Ok(())
}

/// Record that the LLM issued tool calls.  Called BEFORE the tools
/// actually execute, so the transcript captures what was requested
/// even if the process is interrupted mid-round.  Writes a
/// `ToolCalls` log entry and pushes a pending in-memory `Tool`
/// message whose outputs are filled in by a matching
/// [`add_tool_results`] call.
///
/// Returns the entry's durable sequence, the round every call in it is
/// journaled under, or `None` when the entry was not appended.
pub fn add_tool_calls(
    session: &mut Session,
    input: &Input,
    output: &str,
    thought: Option<&str>,
    calls: &[crate::tool::ToolCall],
) -> Result<Option<u64>> {
    // Dedup matches what `eval_tool_calls` does before execution. Keeping
    // the two in sync means pending slots, the tool_calls log entry, and
    // the eventual tool_results all describe the same set of calls —
    // otherwise duplicate-id calls from the LLM leave orphan pending
    // slots that persist as "tool response pending" placeholders in the
    // log (issue: multiple results with the same id sent to the LLM).
    let calls = crate::tool::ToolCall::dedup(calls.to_vec());
    let mut all_appended = begin_turn(session, input, output)?;
    let tool_calls_seq = session.next_seq();
    let tool_message_id = persisted_message_id();
    let round = append_event_seq(
        session,
        &SessionLogEntry::ToolCalls {
            text: output.to_string(),
            thought: thought.map(str::to_string),
            calls: calls.clone(),
            timestamp: Some(Utc::now()),
            fence_token: None,
        },
    );
    let round_seq = round.as_ref().ok().copied().flatten();
    all_appended &= AppendStatus::from_result(round);
    emit_agent_event(AgentEvent::Session(SessionEvent::LogSeqAssigned {
        seq: tool_calls_seq,
    }));
    // Push a pending Tool message.  Outputs are filled in by
    // add_tool_results; synthetic error placeholders mean that if the
    // pending message ever leaks (e.g. a mid-round abort without a
    // matching add_tool_results call), the next LLM replay sees
    // well-formed content instead of nulls.
    let pending_results: Vec<crate::tool::ToolResult> = calls
        .into_iter()
        .map(|call| {
            crate::tool::ToolResult::new(
                call,
                serde_json::json!({
                    "error": PENDING_TOOL_RESPONSE_ERROR
                }),
            )
        })
        .collect();
    let content = MessageContent::ToolCalls(crate::client::MessageContentToolCalls::new(
        pending_results,
        output.to_string(),
        thought.map(str::to_string),
    ));
    session.messages.push(
        Message::new(MessageRole::Tool, content)
            .with_id(tool_message_id)
            .with_log_seq(tool_calls_seq),
    );
    session.dirty = !all_appended.is_complete();
    require_authoritative_appends(session, all_appended, "tool calls")?;
    session.update_tokens();
    Ok(round_seq)
}

/// Returns `true` when `input` is a genuine tool-call continuation of
/// `session`: the input carries accumulated results from `merge_tool_results`.
/// Compaction may have dropped the last round, or even all active messages;
/// the remaining history must not decide whether to repeat the original prompt.
///
/// Used in both `begin_turn` (persistence) and `build_messages` (wire
/// format) so that future edits to the heuristic only need to happen
/// in one place.  Fixes #390: without the `tool_calls.is_some()` guard,
/// a fresh user prompt arriving after an interrupted/resumed session that
/// ended with a `Tool` message was silently dropped.
///
/// M1 invariant: compaction can produce non-contiguous kept sets (prompt +
/// tail), so continuation detection must not depend on history tail. The
/// `tool_calls` flag on input is authoritative.
fn is_tool_continuation(input: &Input) -> bool {
    input.tool_calls.is_some()
}

pub fn append_message(session: &mut Session, role: MessageRole, content: MessageContent) -> bool {
    append_session_message(session, role, content)
}

fn clear_messages_in_memory(session: &mut Session) {
    session.context_tokens = None;
    session.messages.clear();
    session.compressed_messages.clear();
    session.data_urls.clear();
    // The compaction summary describes archived rows that no longer exist;
    // keep it around and build_messages would inject stale context.
    session.compaction_summary = None;
    session.compaction_count = 0;
    session.compactions_since_prompt = 0;
    session.completion_usage = CompletionTokenUsage::default();
    session.update_tokens();
}

pub fn clear_messages(session: &mut Session) -> Result<()> {
    if !append_event(session, &SessionLogEntry::Clear) {
        session.dirty = true;
        bail!("Failed to persist session clear")
    }
    clear_messages_in_memory(session);
    Ok(())
}

pub(crate) fn clear_messages_after_persisted_clear(session: &mut Session) {
    clear_messages_in_memory(session);
}

pub fn echo_messages(session: &Session, input: &Input) -> String {
    let messages = build_messages(session, input).unwrap_or_default();
    serde_yaml::to_string(&messages).unwrap_or_else(|_| "Unable to echo message".into())
}

/// Build the outgoing message list and expand any `cid:` attachment references
/// back into inline `data:` URIs for transmission. Expansion is transient —
/// it affects only the returned messages, never the stored session.
pub fn build_messages(session: &Session, input: &Input) -> Result<Vec<Message>> {
    build_request_messages(session, input, None)
}

/// [`build_messages`], with the large tool results compaction removed listed
/// after the summary when `list_results` is set. Its value says whether the
/// agent has the tool that reads one back.
pub(crate) fn build_request_messages(
    session: &Session,
    input: &Input,
    list_results: Option<bool>,
) -> Result<Vec<Message>> {
    let mut messages = build_messages_inner(session, input)?;
    if let Some(summary) = session
        .compaction_summary
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        let earlier = list_results
            .and_then(|history_tool| {
                earlier_results::earlier_results_note(&session.compressed_messages, history_tool)
            })
            .map(|note| format!("\n\n{note}"))
            .unwrap_or_default();
        // Request-only context, before the exact live suffix, including edit modes.
        // Archived rows differ before/after replay and must never be resurrected.
        let index = messages
            .iter()
            .take_while(|m| m.role == MessageRole::System)
            .count();
        messages.insert(
            index,
            Message::new(
                MessageRole::User,
                MessageContent::Text(format!(
                    "{RUNTIME_NOTE_PREFIX}Earlier conversation summary:\n\n{summary}{earlier}"
                )),
            ),
        );
    }
    Ok(messages)
}

fn expand_message(
    encoder: &dyn crate::config::attachments::AttachmentEncoder,
    dir: &std::path::Path,
    content: &mut MessageContent,
) {
    let result = match content {
        MessageContent::Array(parts) => {
            crate::config::attachments::expand_parts(encoder, dir, parts)
        }
        MessageContent::ToolCalls(tool_calls) => {
            for tool_result in &mut tool_calls.tool_results {
                if let Err(error) =
                    crate::config::attachments::expand_parts(encoder, dir, &mut tool_result.content)
                {
                    log::warn!("attachment expansion failed: {error}");
                }
            }
            Ok(())
        }
        MessageContent::Text(_) => Ok(()),
    };
    if let Err(error) = result {
        log::warn!("attachment expansion failed: {error}");
    }
}

pub(crate) fn expand_message_attachments(session: &Session, messages: &mut [Message]) {
    let Some(dir) = super::session_externalize::attachments_dir(session) else {
        return;
    };
    let encoder = crate::config::attachments::Base64Encoder;
    for message in messages {
        expand_message(&encoder, &dir, &mut message.content);
    }
}

/// Drop the trailing assistant/tool messages so a regenerate re-answers from
/// the last user message.
fn trim_trailing_non_user(messages: &mut Vec<Message>) {
    while messages.last().is_some_and(|last| !last.role.is_user()) {
        messages.pop();
    }
}

/// Whether the trailing `input.message_content()` user message must be
/// suppressed because the history already carries that text.
fn history_already_has_input_text(input: &Input) -> bool {
    // Mid-tool-round: the pending call/result pair is already in the history.
    is_tool_continuation(input)
        // The NATS worker folds its user text out of the durable log, so the
        // session loaded for this turn already ends with those messages.
        // Pushing them again would send the prompt to the model twice — once
        // per turn, since every worker turn derives its input the same way.
        || input.skip_user_log_append
}

/// Replace any persisted leading system message with a freshly rendered one, so
/// each turn sees current agent variables, resolved tools, and the active model
/// selection (including fallbacks). Agent swaps after construction (e.g.
/// compaction) also flow through here.
fn inject_fresh_system_prompt(messages: &mut Vec<Message>, input: &Input) -> Result<()> {
    if !input.inject_system_prompt() {
        return Ok(());
    }
    let system_text = input
        .agent()
        .system_text_with_tools(input.resolved_tools.as_deref().unwrap_or_default())?;
    // Drop leading system message(s) so only the freshly rendered prompt
    // survives — including when a legacy transcript stored one but the current
    // render is empty.
    while matches!(messages.first().map(|m| m.role), Some(MessageRole::System)) {
        messages.remove(0);
    }
    if !system_text.is_empty() {
        messages.insert(
            0,
            Message::new(MessageRole::System, MessageContent::Text(system_text)),
        );
    }
    Ok(())
}

fn build_messages_inner(session: &Session, input: &Input) -> Result<Vec<Message>> {
    let mut messages = session.messages.clone();
    if input.continue_output().is_some() {
        return Ok(messages);
    }
    if input.regenerate() {
        trim_trailing_non_user(&mut messages);
        return Ok(messages);
    }
    // Compose prepared input from Input so request-only patches still reach the
    // model once. Edit modes above reuse full history, not this old round cursor.
    if let Some(history_end) = input.session_input_start {
        anyhow::ensure!(
            history_end <= messages.len(),
            "session history changed after input persistence"
        );
        messages.truncate(history_end);
    }
    let need_add_msg = if messages.is_empty() && !is_tool_continuation(input) {
        messages = input.agent().build_messages(input)?;
        false
    } else {
        !history_already_has_input_text(input)
    };
    inject_fresh_system_prompt(&mut messages, input)?;
    if need_add_msg {
        messages.push(Message::new(MessageRole::User, input.message_content()));
    }
    Ok(messages)
}

#[cfg(test)]
#[path = "session/continuation_tests.rs"]
mod continuation_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    struct FailingAuthoritativeSink;

    impl SessionAppendSink for FailingAuthoritativeSink {
        fn append(&self, _entry: &SessionLogEntry) -> Result<u64> {
            anyhow::bail!("simulated durable append failure")
        }

        fn persist_title(&self, _title: &str, _manual: bool, _tokens: usize) -> Result<()> {
            anyhow::bail!("simulated durable metadata failure")
        }

        fn failure_is_fatal(&self) -> bool {
            true
        }
    }

    fn test_session() -> Session {
        let mut session = new(&Config::default(), "test", None).unwrap();
        attach_memory_log(&mut session);
        session
    }

    async fn add_ok_tool_result(session: &mut Session, call: harnx_core::tool::ToolCall) {
        super::add_tool_results(session, &[ToolResult::new(call, json!({"ok": true}))])
            .await
            .unwrap();
    }

    fn message_view(messages: &[Message]) -> Vec<(MessageRole, String)> {
        messages
            .iter()
            .map(|m| (m.role, m.content.to_text()))
            .collect()
    }

    #[test]
    fn authoritative_assistant_append_failure_fails_the_turn() {
        let config = Config::default();
        let global_config = Arc::new(crate::config::ConfigLock::new(config.clone()));
        let input = crate::config::input::from_str(
            &global_config,
            "question",
            Some(config.extract_agent()),
        );
        let mut session = new(&config, "authoritative-failure", None).unwrap();
        session.runtime = Some(Arc::new(
            Arc::new(FailingAuthoritativeSink) as Arc<dyn SessionAppendSink>
        ));

        let error = add_assistant_text(&mut session, &input, "answer", None)
            .expect_err("authoritative persistence failure must fail the turn");

        assert!(error
            .to_string()
            .contains("failed to durably persist assistant response"));
        assert!(session.dirty);
    }

    #[test]
    fn authoritative_title_append_failure_does_not_publish_an_in_memory_title() {
        let mut config = Config::default();
        let mut session = new(&config, "title-failure", None).unwrap();
        session.runtime = Some(Arc::new(
            Arc::new(FailingAuthoritativeSink) as Arc<dyn SessionAppendSink>
        ));
        let session_id = session.id.clone();
        config.session = Some(session);
        let config = Arc::new(crate::config::ConfigLock::new(config));

        let error = record_title(
            &config,
            &session_id,
            TitleRecord {
                title: "Unpersisted title".to_string(),
                manual: false,
                tokens: 42,
            },
        )
        .expect_err("authoritative title persistence failure must be visible");

        assert!(error.to_string().contains("durably persist session title"));
        let guard = config.read();
        let session = guard.session.as_ref().unwrap();
        assert_eq!(session.title(), None);
        assert_eq!(session.title_last_updated_tokens(), 0);
    }

    #[test]
    fn canonical_nats_replay_rejects_legacy_header_before_mutation_resolution() {
        let raw_entries = collect_raw_log_entries(
            "---\ntype: header\nmodel_id: legacy-model\n---\ntype: message\nrole: user\ncontent: hello\n",
            "legacy-session",
        )
        .expect("legacy YAML remains syntactically readable");
        assert!(matches!(raw_entries[0].1, SessionLogEntry::Unknown));

        let error = replay_nats_entries_into_session(
            &raw_entries,
            "legacy-session",
            Session::default(),
            false,
        )
        .expect_err("canonical NATS replay must reject embedded legacy metadata");

        assert!(error.to_string().contains("unsupported or legacy entry"));
    }

    #[test]
    fn compact_entries_do_not_mutate_messages_on_replay() {
        // Build entries including CompactRequest and CompactResult
        let entries: Vec<(usize, SessionLogEntry)> = vec![
            (
                1,
                SessionLogEntry::Message {
                    id: None,
                    role: MessageRole::User,
                    content: MessageContent::Text("hello world".to_string()),
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                2,
                SessionLogEntry::compact_request("comp-1", Some("test".into())),
            ),
            (
                3,
                SessionLogEntry::compact_result(
                    "comp-1",
                    harnx_core::session::CompactOutcome::Compacted,
                ),
            ),
        ];

        let session = super::replay_nats_entries_into_session(
            &entries,
            "test-session",
            Session::default(),
            false,
        )
        .expect("replay should succeed");

        // Session should have exactly one message (the original user message)
        assert_eq!(session.messages.len(), 1);
        assert!(matches!(
            &session.messages[0].content,
            MessageContent::Text(t) if t == "hello world"
        ));
    }

    #[test]
    fn canonical_nats_replay_accepts_pre_schema_change_transcript() {
        let content = r#"---
type: message
role: user
content: delegate this
---
type: tool_calls
text: delegating
calls:
  - name: plato_session_prompt
    arguments: {}
    id: call-1
---
type: sub_agent_started
agent: pantheon/plato
session_id: child-old
invocation_id: invocation-old
---
type: tool_results
results:
  - id: call-1
    name: plato_session_prompt
    output:
      response: done
---
type: message
role: assistant
content: delegation complete
---
type: turn_end
through_seq: 1
fence_token: 7
"#;
        let raw_entries = collect_raw_log_entries(content, "pre-schema-session")
            .expect("pre-schema rows should deserialize");

        let loaded = replay_nats_entries_into_session(
            &raw_entries,
            "pre-schema-session",
            Session::default(),
            false,
        )
        .expect("canonical replay should accept pre-schema variants");

        assert_eq!(
            loaded
                .messages
                .iter()
                .map(|message| message.role)
                .collect::<Vec<_>>(),
            vec![
                MessageRole::User,
                MessageRole::Tool,
                MessageRole::User,
                MessageRole::Assistant,
            ]
        );
        assert!(loaded.replay_warnings.is_empty());
    }

    #[test]
    fn load_from_log_enumerates_document_sequence_numbers() {
        let content = r#"---
type: message
role: user
content: first
---
type: rewind
after_seq: 1
---
type: edit_entries
from: 1
to: 1
replacements: []
---
type: message
role: assistant
content: second
"#;

        let seqs: Vec<_> = serde_yaml::Deserializer::from_str(content)
            .enumerate()
            .map(|(seq, document)| {
                let entry = SessionLogEntry::deserialize(document).expect("valid entry");
                (seq, entry)
            })
            .collect();

        assert_eq!(seqs.len(), 4);
        assert!(matches!(
            seqs[0],
            (
                0,
                SessionLogEntry::Message {
                    timestamp: None,
                    ..
                }
            )
        ));
        assert!(matches!(
            seqs[1],
            (1, SessionLogEntry::Rewind { after_seq: 1 })
        ));
        assert!(matches!(
            seqs[2],
            (2, SessionLogEntry::EditEntries { from: 1, to: 1, .. })
        ));
        assert!(matches!(
            seqs[3],
            (
                3,
                SessionLogEntry::Message {
                    timestamp: None,
                    ..
                }
            )
        ));

        let session = super::load_from_log_for_test(content);
        assert_eq!(session.messages.len(), 2);
        assert_eq!(session.messages[0].content.to_text(), "first");
        assert_eq!(session.messages[1].content.to_text(), "second");
        assert_eq!(session.log_entry_count, 4);
        assert_eq!(session.next_seq(), 4);
    }

    #[test]
    fn compress_hard_cut_layout_preserves_recent_suffix_on_reload() {
        // Hard-cut log layout: header + prefix message entries + a compress
        // entry (archives the prefix, carries the summary) + the preserved
        // suffix re-logged as fresh message entries after it. Replay must
        // archive the prefix into compressed_messages, push the summary system
        // message, then replay the repeated suffix entries as live messages —
        // no stored index required.
        let content = r#"---
type: header
model: openai:gpt-4o
---
type: message
role: system
content: old system prompt
---
type: message
role: user
content: prefix question
---
type: message
role: assistant
content: prefix answer
---
type: compress
prompt: summary of earlier conversation
---
type: message
role: user
content: recent question
---
type: message
role: assistant
content: recent answer
"#;

        let session = super::load_from_log_for_test(content);

        // Live messages: kept suffix only; summary stays on runtime field.
        assert_eq!(
            message_view(&session.messages),
            vec![
                (MessageRole::User, "recent question".to_string()),
                (MessageRole::Assistant, "recent answer".to_string()),
            ]
        );
        assert_eq!(
            session.compaction_summary.as_deref(),
            Some("summary of earlier conversation")
        );

        // The prefix entries before the compress event must have been archived.
        assert_eq!(
            message_view(&session.compressed_messages),
            vec![
                (MessageRole::System, "old system prompt".to_string()),
                (MessageRole::User, "prefix question".to_string()),
                (MessageRole::Assistant, "prefix answer".to_string()),
            ]
        );
    }

    #[test]
    fn compress_bare_moves_all_messages_on_reload() {
        // Legacy/move-all layout (and the full `compress`): a bare compress
        // entry with no suffix re-logged after it archives every preceding
        // message; only the summary survives.
        let content = r#"---
type: header
model: openai:gpt-4o
---
type: message
role: user
content: first
---
type: message
role: assistant
content: second
---
type: compress
prompt: summary
"#;

        let session = super::load_from_log_for_test(content);

        assert!(session.messages.is_empty());
        assert_eq!(session.compaction_summary.as_deref(), Some("summary"));
        assert_eq!(
            message_view(&session.compressed_messages),
            vec![
                (MessageRole::User, "first".to_string()),
                (MessageRole::Assistant, "second".to_string()),
            ]
        );
    }

    #[test]
    fn set_agent_to_agent_round_trip_preserves_model_fallbacks() {
        let agent = Agent::new(AgentConfig::from_markdown(
            "test",
            "---\nmodel: openai:gpt-4o\nmodel_fallbacks:\n  - anthropic:claude\n  - google:gemini\n---\nYou are a test agent.",
        ).unwrap());
        let mut session = test_session();

        session.set_agent(&agent).unwrap();
        let round_tripped_agent = to_agent(&session);

        assert_eq!(
            round_tripped_agent.model_fallbacks(),
            agent.model_fallbacks()
        );
    }

    #[test]
    fn export_shows_model_fallbacks() {
        let mut session = test_session();
        session.set_model_fallbacks(vec![
            "anthropic:claude".to_string(),
            "google:gemini".to_string(),
        ]);

        let output = session.export().unwrap();

        assert!(output.contains("model_fallbacks:"));
        assert!(output.contains("- anthropic:claude"));
        assert!(output.contains("- google:gemini"));
    }

    /// Regression test for #390: a fresh user message sent after a
    /// session that ended with a Tool message (e.g. Ctrl-C mid-round,
    /// then resume) must NOT be dropped.
    ///
    /// Old code: `build_messages` checked only `last.role == Tool` →
    /// treated a fresh prompt as a continuation and suppressed the
    /// user message entirely.
    ///
    /// Fixed: also requires `input.tool_calls.is_some()`.
    #[tokio::test]
    async fn fresh_message_after_tool_tail_is_included_in_build_messages() {
        use crate::tool::{ToolCall, ToolResult};
        use serde_json::json;
        use tempfile::TempDir;

        let _tmp = TempDir::new().unwrap();
        let mut session = test_session();

        let config = Config::default();
        let agent = config.extract_agent();
        let global_config = std::sync::Arc::new(crate::config::ConfigLock::new(config.clone()));

        // Build a session that ends with a Tool message (simulates
        // an interrupted session or one resumed after Ctrl-C).
        let input1 =
            crate::config::input::from_str(&global_config, "original query", Some(agent.clone()));
        let call = ToolCall::new(
            "Bash".to_string(),
            json!({"command": "ls"}),
            Some("c1".to_string()),
            None,
        );
        let result = ToolResult::new(call.clone(), json!({"stdout": "file1\n"}));
        super::add_tool_calls(&mut session, &input1, "running bash", None, &[call]).unwrap();
        super::add_tool_results(&mut session, &[result])
            .await
            .unwrap();
        assert_eq!(
            session.messages.last().unwrap().role,
            MessageRole::Tool,
            "session tail must be Tool to exercise the regression"
        );

        // Now simulate a fresh user message (no tool_calls on the input —
        // this is the post-interrupt / post-resume scenario from #390).
        let fresh_input = crate::config::input::from_str(
            &global_config,
            "new message after interrupt",
            Some(agent),
        );
        assert!(
            fresh_input.tool_calls.is_none(),
            "fresh input must have no tool_calls"
        );

        let messages = super::build_messages(&session, &fresh_input).unwrap();

        // The fresh user message must appear in the built message list.
        let user_messages: Vec<_> = messages.iter().filter(|m| m.role.is_user()).collect();
        assert!(
            user_messages
                .iter()
                .any(|m| m.content.to_text().contains("new message after interrupt")),
            "fresh user message must be included; got messages: {messages:#?}"
        );
    }

    /// Regression test for #390 (persistence side): `begin_turn` must
    /// persist a fresh user message even when the session tail is Tool.
    #[tokio::test]
    async fn fresh_message_after_tool_tail_is_saved_by_begin_turn() {
        use crate::tool::{ToolCall, ToolResult};
        use serde_json::json;
        use tempfile::TempDir;

        let _tmp = TempDir::new().unwrap();
        let mut session = test_session();

        let config = Config::default();
        let agent = config.extract_agent();
        let global_config = std::sync::Arc::new(crate::config::ConfigLock::new(config.clone()));

        // Build a session ending in a Tool message.
        let input1 =
            crate::config::input::from_str(&global_config, "original query", Some(agent.clone()));
        let call = ToolCall::new(
            "Bash".to_string(),
            json!({"command": "ls"}),
            Some("c2".to_string()),
            None,
        );
        let result = ToolResult::new(call.clone(), json!({"stdout": "file1\n"}));
        super::add_tool_calls(&mut session, &input1, "running bash", None, &[call]).unwrap();
        super::add_tool_results(&mut session, &[result])
            .await
            .unwrap();

        // Fresh message (no tool_calls) — `add_assistant_text` calls
        // `begin_turn` internally.
        let fresh_input =
            crate::config::input::from_str(&global_config, "follow-up after resume", Some(agent));
        super::add_assistant_text(&mut session, &fresh_input, "here is my reply", None).unwrap();

        // The follow-up user message must have been saved to the session.
        let user_messages: Vec<_> = session
            .messages
            .iter()
            .filter(|m| m.role.is_user())
            .collect();
        assert!(
            user_messages
                .iter()
                .any(|m| m.content.to_text().contains("follow-up after resume")),
            "fresh user message must be persisted; messages: {:#?}",
            session.messages
        );
    }

    #[test]
    fn load_from_log_accepts_old_message_entries_without_ids() {
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("old-session.yaml");
        let content = r#"---
type: header
model: openai:gpt-4o
---
type: message
role: user
content: legacy prompt
---
type: message
role: assistant
content: legacy reply
"#;
        std::fs::write(&path, content).unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        let loaded = load_from_log_for_test(&content);

        assert_eq!(
            loaded.messages.len(),
            2,
            "both legacy messages must reconstruct"
        );
        assert!(
            loaded.messages.iter().all(|message| message.id.is_none()),
            "pre-P1.5 messages without id fields must reconstruct with id == None"
        );
        assert_eq!(
            loaded.messages[0].log_seq,
            Some(1),
            "legacy user message should still get seq fallback coordinate"
        );
        assert_eq!(
            loaded.messages[1].log_seq,
            Some(2),
            "legacy assistant message should still get seq fallback coordinate"
        );
        assert_eq!(loaded.messages[0].content.to_text(), "legacy prompt");
        assert_eq!(loaded.messages[1].content.to_text(), "legacy reply");
    }

    #[test]
    fn replay_skips_orphan_tool_results_and_preserves_the_rest_of_the_transcript() {
        let content = r#"---
type: header
model: openai:gpt-4o
---
type: message
role: user
content: before corruption
---
type: tool_results
results:
  - id: missing-call
    name: time
    output: ignored orphan result
---
type: message
role: assistant
content: recovered reply
"#;

        let loaded = load_from_log_for_test(content);

        assert_eq!(
            message_view(&loaded.messages),
            vec![
                (MessageRole::User, "before corruption".to_string()),
                (MessageRole::Assistant, "recovered reply".to_string()),
            ]
        );
        assert_eq!(loaded.replay_warnings.len(), 1);
        assert!(loaded.replay_warnings[0].contains("orphan tool results"));
        assert!(loaded.replay_warnings[0].contains("log entry 2"));
    }

    #[test]
    fn replay_pairs_tool_results_across_a_queued_user_message() {
        let content = r#"---
type: message
role: user
content: original request
---
type: tool_calls
text: working
calls:
  - name: search
    arguments: {}
    id: call-1
---
type: message
role: user
content: queued correction
---
type: tool_results
results:
  - id: call-1
    name: search
    output:
      answer: found
"#;

        let loaded = load_from_log_for_test(content);

        assert_eq!(
            loaded
                .messages
                .iter()
                .map(|message| message.role)
                .collect::<Vec<_>>(),
            vec![MessageRole::User, MessageRole::Tool, MessageRole::User],
            "the tool result must precede input queued while that tool was running"
        );
        let MessageContent::ToolCalls(tool_calls) = &loaded.messages[1].content else {
            panic!("expected reconstructed tool message");
        };
        assert_eq!(
            tool_calls.tool_results[0].output,
            serde_json::json!({"answer": "found"})
        );
        assert!(loaded.replay_warnings.is_empty());
    }

    #[test]
    fn replay_ignores_durable_control_entries_inside_tool_round() {
        let content = r#"---
type: message
role: user
content: perform controlled work
---
type: tool_calls
text: working
calls:
  - name: write
    arguments: {}
    id: call-1
---
type: handoff_committed
target_agent: pantheon/plato
target_session_id: target-123
handoff_tool_call_id: handoff-call
---
type: hitl_approval_requested
tool_call_id: call-1
summary: Approve write
fence_token: 7
---
type: hitl_approval_decision
tool_call_id: call-1
approved: true
fence_token: 7
---
type: tool_results
results:
  - id: call-1
    name: write
    output:
      status: done
---
type: message
role: assistant
content: work complete
"#;

        let loaded = load_from_log_for_test(content);

        assert_eq!(
            loaded
                .messages
                .iter()
                .map(|message| message.role)
                .collect::<Vec<_>>(),
            vec![MessageRole::User, MessageRole::Tool, MessageRole::Assistant,]
        );
        let MessageContent::ToolCalls(tool_calls) = &loaded.messages[1].content else {
            panic!("expected reconstructed tool message");
        };
        assert_eq!(tool_calls.text, "working");
        assert_eq!(tool_calls.tool_results[0].output["status"], "done");
        assert!(loaded.replay_warnings.is_empty());
    }

    fn sub_agent_start_entries(child_session_id: &str) -> Vec<(usize, SessionLogEntry)> {
        vec![
            (
                0,
                SessionLogEntry::ToolCalls {
                    text: "delegating".to_string(),
                    thought: None,
                    calls: vec![crate::tool::ToolCall::new(
                        "plato_session_prompt".to_string(),
                        serde_json::json!({}),
                        Some("call-1".to_string()),
                        None,
                    )],
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                1,
                SessionLogEntry::SubAgentStarted {
                    agent: "pantheon/plato".to_string(),
                    session_id: child_session_id.to_string(),
                    invocation_id: Some("invocation-456".to_string()),
                    tool_call_id: None,
                    started_at: None,
                },
            ),
        ]
    }

    fn assert_sub_agent_start_replay(
        loaded: &Session,
        child_session_id: &str,
        expected_output: serde_json::Value,
    ) {
        let roles = loaded
            .messages
            .iter()
            .map(|message| message.role)
            .collect::<Vec<_>>();
        let MessageContent::ToolCalls(tool_calls) = &loaded.messages[0].content else {
            panic!("expected reconstructed tool message");
        };
        assert_eq!(
            (
                roles,
                tool_calls.tool_results[0].call.id.as_deref(),
                tool_calls.tool_results[0].output.clone(),
                loaded.messages[1].content.to_text(),
                loaded.messages[1].log_seq,
            ),
            (
                vec![MessageRole::Tool, MessageRole::User],
                Some("call-1"),
                expected_output,
                format!(
                    "[Runtime note] Started sub-agent 'pantheon/plato' in session {child_session_id}."
                ),
                Some(1),
            )
        );
    }

    #[test]
    fn replay_queues_sub_agent_start_note_after_completed_tool_result() {
        let mut entries = sub_agent_start_entries("child-123");
        entries.push((
            2,
            SessionLogEntry::ToolResults {
                handoff_selection: None,
                results: vec![harnx_core::session::ToolOutput {
                    user_surfaces: Vec::new(),
                    id: Some("call-1".to_string()),
                    name: "plato_session_prompt".to_string(),
                    output: serde_json::json!({"response": "done"}),
                    markdown: None,
                    content: Vec::new(),
                    switch_agent: None,
                    coalesce_key: None,
                }],
                timestamp: None,
            },
        ));

        let loaded = replay_log_entries_for_external(&entries, "completed-parent", false).unwrap();

        assert_sub_agent_start_replay(
            &loaded,
            "child-123",
            serde_json::json!({"response": "done"}),
        );
    }

    #[test]
    fn external_replay_queues_sub_agent_start_note_after_interrupted_tool_result() {
        let entries = sub_agent_start_entries("child-interrupted");

        let loaded =
            replay_log_entries_for_external(&entries, "interrupted-parent", false).unwrap();

        assert_sub_agent_start_replay(
            &loaded,
            "child-interrupted",
            serde_json::json!({"error": LOST_TOOL_RESPONSE_ERROR}),
        );
    }

    #[test]
    fn replay_renders_sub_agent_start_note_without_pending_tool_round() {
        let content = r#"---
type: message
role: user
content: original request
---
type: sub_agent_started
agent: pantheon/plato
session_id: child-direct
invocation_id: invocation-direct
"#;

        let loaded = load_from_log_for_test(content);

        assert_eq!(
            message_view(&loaded.messages),
            vec![
                (MessageRole::User, "original request".to_string()),
                (
                    MessageRole::User,
                    "[Runtime note] Started sub-agent 'pantheon/plato' in session child-direct."
                        .to_string(),
                ),
            ]
        );
    }

    #[test]
    fn cancel_note_is_rendered_into_model_context_after_placeholder_results() {
        let calls = vec![crate::tool::ToolCall::new(
            "bash".to_string(),
            serde_json::json!({}),
            Some("c1".to_string()),
            None,
        )];
        let entries = vec![
            (
                0,
                SessionLogEntry::Message {
                    id: None,
                    role: MessageRole::User,
                    content: MessageContent::Text("go".to_string()),
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                1,
                SessionLogEntry::ToolCalls {
                    text: String::new(),
                    thought: None,
                    calls: calls.clone(),
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                2,
                SessionLogEntry::cancel_request("x".to_string(), "tui:t".to_string()),
            ),
            (
                3,
                SessionLogEntry::ToolResults {
                    handoff_selection: None,
                    results: interrupted_tool_outputs(&calls, Some("x")),
                    timestamp: None,
                },
            ),
        ];

        let loaded = replay_log_entries_for_external(&entries, "interrupted", false).unwrap();

        let note_index = loaded
            .messages
            .iter()
            .position(|message| {
                message
                    .content
                    .to_text()
                    .contains("[Runtime note] The user interrupted this turn")
            })
            .expect("note present");
        // The Tool-role message's `to_text()` is intentionally blank (see
        // `MessageContent::to_text` doc comment), so the placeholder error is
        // read from the reconstructed tool results rather than from text.
        let results_index = loaded
            .messages
            .iter()
            .position(|message| match &message.content {
                MessageContent::ToolCalls(tool_calls) => tool_calls
                    .tool_results
                    .iter()
                    .any(|result| result.output["error"] == INTERRUPTED_TOOL_RESPONSE_ERROR),
                _ => false,
            })
            .expect("interrupted placeholder present");

        assert!(
            results_index < note_index,
            "note should follow the interrupted round's results"
        );
    }

    #[test]
    fn replay_ignores_duplicate_results_for_a_completed_tool_call() {
        let content = r#"---
type: message
role: user
content: original request
---
type: tool_calls
text: working
calls:
  - name: search
    arguments: {}
    id: call-1
---
type: message
role: user
content: queued correction
---
type: tool_results
results:
  - id: call-1
    name: search
    output:
      error: tool response lost
---
type: turn_end
through_seq: 3
fence_token: 7
---
type: tool_results
results:
  - id: call-1
    name: search
    output:
      error: tool response lost
---
type: turn_end
through_seq: 3
fence_token: 8
---
type: tool_results
results:
  - id: call-1
    name: search
    output:
      error: tool response lost
"#;

        let loaded = load_from_log_for_test(content);

        assert_eq!(
            loaded
                .messages
                .iter()
                .map(|message| message.role)
                .collect::<Vec<_>>(),
            vec![MessageRole::User, MessageRole::Tool, MessageRole::User]
        );
        assert!(loaded.replay_warnings.is_empty());
    }

    #[test]
    fn leased_observer_replay_preserves_a_trailing_tool_call_as_pending() {
        let content = r#"---
type: message
role: user
content: original request
---
type: tool_calls
text: still working
calls:
  - name: search
    arguments: {}
    id: call-pending
---
type: message
role: user
content: queued correction
"#;
        let raw = collect_raw_log_entries(content, "leased-session").unwrap();

        let loaded =
            replay_nats_entries_into_session(&raw, "leased-session", Session::default(), true)
                .unwrap();

        assert_eq!(
            loaded
                .messages
                .iter()
                .map(|message| message.role)
                .collect::<Vec<_>>(),
            vec![MessageRole::User, MessageRole::Tool, MessageRole::User]
        );
        let MessageContent::ToolCalls(tool_calls) = &loaded.messages[1].content else {
            panic!("expected pending tool-call message");
        };
        assert_eq!(tool_calls.tool_results.len(), 1);
        assert!(is_pending_tool_result(&tool_calls.tool_results[0]));
        assert!(loaded.replay_warnings.is_empty());
    }

    #[test]
    fn legacy_tool_result_without_content_loads_with_empty_content() {
        use serde_json::json;

        let content = r#"---
type: header
model: test:model
agent: default
---
type: user
text: find test
---
type: tool_calls
text: searching...
calls:
  - name: search
    arguments:
      query: test
    id: c1
---
type: tool_results
results:
  - id: c1
    name: search
    output:
      results:
        - a
        - b
"#;

        let reloaded = super::load_from_log_for_test(content);
        let tool_msg = reloaded
            .messages
            .iter()
            .find(|m| m.role == MessageRole::Tool)
            .expect("session should contain a Tool message");
        let MessageContent::ToolCalls(tc) = &tool_msg.content else {
            panic!("expected ToolCalls content on Tool message");
        };

        assert_eq!(tc.tool_results[0].output, json!({"results": ["a", "b"]}));
        assert!(
            tc.tool_results[0].content.is_empty(),
            "legacy sessions without content field should load as empty Vec"
        );
    }

    #[test]
    fn load_old_tool_results_without_content_defaults_to_empty_content() {
        let content = r#"type: header
model: test
---
type: message
role: user
content: inspect image
---
type: tool_calls
text: reading...
calls:
  - name: read
    arguments:
      path: chart.png
    id: c1
---
type: tool_results
results:
  - id: c1
    name: read
    output:
      content:
        - type: image
          mime_type: image/png
          data: "<image: image/png, 4 base64 chars>"
"#;

        let session = super::load_from_log_for_test(content);
        let MessageContent::ToolCalls(tool_calls) = &session
            .messages
            .iter()
            .find(|message| message.role == MessageRole::Tool)
            .expect("tool message should load")
            .content
        else {
            panic!("expected tool-call message");
        };
        assert_eq!(tool_calls.tool_results.len(), 1);
        assert!(tool_calls.tool_results[0].content.is_empty());
    }

    #[test]
    fn load_replays_rewind_entries() {
        let content = r#"type: header
model: test
---
type: message
role: user
content: zero
---
type: message
role: assistant
content: one
---
type: message
role: user
content: two
---
type: message
role: assistant
content: three
---
type: message
role: user
content: four
---
type: rewind
after_seq: 2
"#;

        let session = super::load_from_log_for_test(content);
        let texts: Vec<_> = session
            .messages
            .iter()
            .map(|m| m.content.to_text())
            .collect();

        assert_eq!(texts, vec!["zero", "one"]);
    }

    #[test]
    fn load_replays_edit_entries_replace() {
        let content = r#"type: header
model: test
---
type: message
role: user
content: before
---
type: message
role: assistant
content: replace me
---
type: message
role: user
content: after
---
type: edit_entries
from: 2
to: 2
replacements:
  - |
    type: message
    role: assistant
    content: replaced
"#;

        let session = super::load_from_log_for_test(content);
        let texts: Vec<_> = session
            .messages
            .iter()
            .map(|m| m.content.to_text())
            .collect();

        assert_eq!(texts, vec!["before", "replaced", "after"]);
    }

    #[test]
    fn load_replays_edit_entries_delete() {
        let content = r#"type: header
model: test
---
type: message
role: user
content: keep one
---
type: message
role: assistant
content: delete me
---
type: message
role: user
content: keep two
---
type: edit_entries
from: 2
to: 2
replacements: []
"#;

        let session = super::load_from_log_for_test(content);
        let texts: Vec<_> = session
            .messages
            .iter()
            .map(|m| m.content.to_text())
            .collect();

        assert_eq!(texts, vec!["keep one", "keep two"]);
    }

    #[test]
    fn load_replays_stacked_mutations_edit_then_rewind() {
        let content = r#"type: header
model: test
---
type: message
role: user
content: zero
---
type: message
role: assistant
content: one
---
type: message
role: user
content: two
---
type: edit_entries
from: 2
to: 2
replacements:
  - |
    type: message
    role: assistant
    content: one edited
---
type: rewind
after_seq: 3
"#;

        let session = super::load_from_log_for_test(content);
        let texts: Vec<_> = session
            .messages
            .iter()
            .map(|m| m.content.to_text())
            .collect();

        assert_eq!(texts, vec!["zero", "two"]);
    }

    #[test]
    fn load_replays_stacked_mutations_rewind_then_edit() {
        let content = r#"type: header
model: test
---
type: message
role: user
content: zero
---
type: message
role: assistant
content: one
---
type: message
role: user
content: two
---
type: message
role: assistant
content: three
---
type: rewind
after_seq: 2
---
type: edit_entries
from: 1
to: 1
replacements:
  - |
    type: message
    role: user
    content: zero edited
"#;

        let session = super::load_from_log_for_test(content);
        let texts: Vec<_> = session
            .messages
            .iter()
            .map(|m| m.content.to_text())
            .collect();

        assert_eq!(texts, vec!["zero edited", "one"]);
    }

    #[test]
    fn load_replays_stacked_mutations_edit_one_to_many_then_edit_later_entry() {
        let content = r#"type: header
model: test
---
type: message
role: user
content: original 1
---
type: message
role: assistant
content: original 2
---
type: edit_entries
from: 1
to: 1
replacements:
  - |
    type: message
    role: user
    content: 1a
  - |
    type: message
    role: assistant
    content: 1b
---
type: edit_entries
from: 2
to: 2
replacements:
  - |
    type: message
    role: assistant
    content: 2x
"#;

        let session = super::load_from_log_for_test(content);
        let texts: Vec<_> = session
            .messages
            .iter()
            .map(|m| m.content.to_text())
            .collect();

        assert_eq!(texts, vec!["1a", "1b", "2x"]);
    }

    #[test]
    fn load_replays_stacked_mutations_reedit_expanded_mutation_seq() {
        let content = r#"type: header
model: test
---
type: message
role: user
content: msg1
---
type: message
role: assistant
content: msg2
---
type: edit_entries
from: 1
to: 1
replacements:
  - |
    type: message
    role: user
    content: expanded_a
  - |
    type: message
    role: assistant
    content: expanded_b
---
type: edit_entries
from: 3
to: 3
replacements:
  - |
    type: message
    role: user
    content: re-edited
"#;

        let session = super::load_from_log_for_test(content);
        let texts: Vec<_> = session
            .messages
            .iter()
            .map(|m| m.content.to_text())
            .collect();

        assert_eq!(texts, vec!["re-edited", "msg2"]);
    }

    #[test]
    fn render_shows_session_title_and_manual_state() {
        let mut session = test_session();

        let output = super::render(&session).unwrap();
        assert!(output.contains("title               (none)"), "{output}");

        session.set_title("User chosen title".to_string());
        session.set_title_last_updated_tokens(usize::MAX);
        let output = super::render(&session).unwrap();
        assert!(
            output.contains("title               User chosen title (manual)"),
            "{output}"
        );
    }

    #[test]
    fn render_shows_model_fallbacks() {
        let mut session = test_session();
        session.set_model_fallbacks(vec![
            "anthropic:claude".to_string(),
            "google:gemini".to_string(),
        ]);

        let output = super::render(&session).unwrap();

        assert!(
            output.contains("model_fallbacks"),
            "render output should contain model_fallbacks key: {output}"
        );
        assert!(
            output.contains("anthropic:claude,google:gemini"),
            "render output should contain comma-separated fallback values: {output}"
        );
    }

    #[test]
    fn render_shows_turns_count_for_user_messages() {
        use harnx_core::message::MessageRole;

        let mut session = test_session();
        session.push_message_for_test(MessageRole::User, "hello".to_string());
        session.push_message_for_test(MessageRole::Assistant, "hi there".to_string());
        session.push_message_for_test(MessageRole::User, "thanks".to_string());
        session.update_tokens();

        let output = super::render(&session).unwrap();

        assert!(
            output.contains("turns               2"),
            "render output should show 2 user turns: {output}"
        );
        assert!(
            output.contains("tokens"),
            "render output should show tokens line: {output}"
        );
    }

    /// `begin_turn` writes `input.injected_user_text` to the session log on
    /// every call where the field is set — it does not clear the field. The
    /// agent loop is responsible for resetting `injected_user_text` between
    /// iterations; if it forgets, the same user message is appended on every
    /// tool round and the LLM sees N copies of one user message.
    #[tokio::test]
    async fn injected_user_text_appended_once_per_begin_turn_call() {
        use crate::tool::ToolCall;
        use serde_json::json;
        use tempfile::TempDir;

        let _tmp = TempDir::new().unwrap();
        let mut session = test_session();

        let config = Config::default();
        let agent = config.extract_agent();
        let global_config = std::sync::Arc::new(crate::config::ConfigLock::new(config.clone()));

        let mut input =
            crate::config::input::from_str(&global_config, "do work", Some(agent.clone()));
        input.set_injected_user_text("queued message".to_string());

        let call_a = ToolCall::new(
            "tool_a".to_string(),
            json!({}),
            Some("a1".to_string()),
            None,
        );
        super::add_tool_calls(
            &mut session,
            &input,
            "round 1",
            None,
            std::slice::from_ref(&call_a),
        )
        .unwrap();
        add_ok_tool_result(&mut session, call_a).await;

        // Without the agent_loop clearing `injected_user_text` between rounds,
        // the SAME `input` reused for round 2 reapplies the injection.
        let call_b = ToolCall::new(
            "tool_b".to_string(),
            json!({}),
            Some("b1".to_string()),
            None,
        );
        super::add_tool_calls(
            &mut session,
            &input,
            "round 2",
            None,
            std::slice::from_ref(&call_b),
        )
        .unwrap();
        add_ok_tool_result(&mut session, call_b).await;

        let injected_count = session
            .messages
            .iter()
            .filter(|m| m.role == MessageRole::User && m.content.to_text() == "queued message")
            .count();
        assert_eq!(
            injected_count, 2,
            "begin_turn appends injected_user_text every call when the field stays set; \
             callers (the agent loop) must clear it between rounds to avoid duplicates"
        );

        // Mirror of the agent_loop fix: clearing the field between rounds
        // restores the desired one-copy-per-injection behavior.
        let mut input_cleared = input.clone();
        input_cleared.injected_user_text = None;
        let call_c = ToolCall::new(
            "tool_c".to_string(),
            json!({}),
            Some("c1".to_string()),
            None,
        );
        super::add_tool_calls(
            &mut session,
            &input_cleared,
            "round 3",
            None,
            std::slice::from_ref(&call_c),
        )
        .unwrap();
        add_ok_tool_result(&mut session, call_c).await;

        let injected_count_after_clear = session
            .messages
            .iter()
            .filter(|m| m.role == MessageRole::User && m.content.to_text() == "queued message")
            .count();
        assert_eq!(
            injected_count_after_clear, 2,
            "after clearing injected_user_text, no further duplicates are appended"
        );
    }

    /// Regression test: during multi-round tool execution, the agent
    /// loop reuses the same `Input` per round. `session.messages`
    /// already contains the user's original query (saved by
    /// `begin_turn` on round 1), so `build_messages` must NOT append
    /// another copy of `input.message_content()` at the end. The
    /// continuation marker is the last in-memory message being a
    /// `Tool`-role pending tool round — same heuristic `begin_turn`
    /// uses to skip its own user-message push.
    ///
    /// Original symptom: every multi-round request ended with the
    /// user's original question appended after the tool_result, so the
    /// model treated each round as if the user had re-asked the same
    /// question and looped emitting "Let me look at the current state…"
    /// forever.
    #[tokio::test]
    async fn build_messages_does_not_append_duplicate_user_during_tool_round() {
        use crate::tool::{ToolCall, ToolResult};
        use serde_json::json;
        use tempfile::TempDir;

        let _tmp = TempDir::new().unwrap();
        let mut session = test_session();

        let config = Config::default();
        let agent = config.extract_agent();
        let global_config = std::sync::Arc::new(crate::config::ConfigLock::new(config));
        let user_text =
            "I noticed something in the agent prompts and want to look at it".to_string();
        let input = crate::config::input::from_str(&global_config, &user_text, Some(agent));

        // Round 1: save a tool round to the session as the agent loop would.
        let call = ToolCall::new(
            "Read".to_string(),
            json!({"path": "/tmp/x"}),
            Some("toolu_round1".to_string()),
            None,
        );
        super::add_tool_calls(
            &mut session,
            &input,
            "Let me look at the directory.",
            None,
            std::slice::from_ref(&call),
        )
        .unwrap();
        super::add_tool_results(
            &mut session,
            &[ToolResult::new(call, json!({"content": "file body"}))],
        )
        .await
        .unwrap();

        // session.messages now ends with a Tool message — that's the
        // signal that we're mid-tool-round. The next agent_loop iteration
        // calls `merge_tool_results` on the input to carry the tool-call
        // context, then calls `build_messages` with that merged input.
        assert_eq!(session.messages.last().unwrap().role, MessageRole::Tool);

        let result = ToolResult::new(
            ToolCall::new(
                "Read".to_string(),
                json!({"path": "/tmp/x"}),
                Some("toolu_round1".to_string()),
                None,
            ),
            json!({"content": "file body"}),
        );
        let merged_input = input.merge_tool_results(
            "Let me look at the directory.".to_string(),
            None,
            vec![result],
        );

        let messages = super::build_messages(&session, &merged_input).unwrap();

        let user_text_count = messages
            .iter()
            .filter(|m| m.role == MessageRole::User && m.content.to_text() == user_text)
            .count();
        assert_eq!(
            user_text_count, 1,
            "user's original question should appear exactly once in the wire-format \
             request; appending it again after the tool round makes the model think \
             the user re-asked and loops on 'Let me look at the current state…'. \
             messages: {messages:#?}"
        );
    }

    #[test]
    fn compaction_apply_preserves_messages_added_after_planning() {
        let mut session = test_session();
        session.messages = vec![
            Message::new(MessageRole::User, MessageContent::Text("prompt".into())),
            Message::new(
                MessageRole::Assistant,
                MessageContent::Text("dropped".into()),
            ),
            Message::new(MessageRole::Assistant, MessageContent::Text("reply".into())),
            Message::new(MessageRole::User, MessageContent::Text("new input".into())),
        ];
        session.messages[3].log_seq = Some(30);
        super::AppendedCompaction {
            summary: "summary".into(),
            kept_indices: vec![0, 2],
            message_count: 3,
            entry_seqs: vec![Some(20), Some(21)],
            log_entry_count: 22,
            all_appended: true,
            marker_durable: true,
            checked_through: Some(22),
        }
        .apply(&mut session);
        let active: Vec<_> = session
            .messages
            .iter()
            .map(|m| (m.content.to_text(), m.log_seq))
            .collect();
        assert_eq!(
            active,
            vec![
                ("prompt".into(), Some(20)),
                ("reply".into(), Some(21)),
                ("new input".into(), Some(30))
            ]
        );
        let archived: Vec<_> = session
            .compressed_messages
            .iter()
            .map(|m| m.content.to_text())
            .collect();
        assert_eq!(archived, vec!["dropped"]);
        assert_eq!(session.compaction_checked_through, 22);
    }

    /// Accepts every entry except the `Compress` marker.
    struct RejectsCompressMarker(std::sync::Mutex<u64>);

    impl SessionAppendSink for RejectsCompressMarker {
        fn append(&self, entry: &SessionLogEntry) -> Result<u64> {
            if matches!(entry, SessionLogEntry::Compress { .. }) {
                anyhow::bail!("simulated Compress append failure")
            }
            let mut seq = self.0.lock().unwrap();
            *seq += 1;
            Ok(*seq)
        }
    }

    /// #319 (e, f, m): replay rebuilds `compactions_since_prompt`. A
    /// re-logged copy of a kept prompt (same id) and an ID-less user row
    /// leave the count alone; a new prompt id and `Clear` reset it.
    #[test]
    fn replay_counts_compactions_since_the_last_new_prompt() {
        let prompt = |id: &str, text: &str| {
            format!("---\ntype: message\nrole: user\nid: {id}\ncontent: {text}\n")
        };
        let compress = "---\ntype: compress\nprompt: summary\n";
        let idless = "---\ntype: message\nrole: user\ncontent: folded without id\n";
        let count = |log: String| super::load_from_log_for_test(&log).compactions_since_prompt;

        let base = format!(
            "{}{compress}{}{compress}",
            prompt("p1", "go"),
            prompt("p1", "go")
        );
        assert_eq!(
            count(base.clone()),
            2,
            "the re-logged copy is not new input"
        );
        assert_eq!(
            count(format!("{base}{idless}")),
            2,
            "ID-less rows never reset"
        );
        assert_eq!(
            count(format!(
                "{base}{}{compress}",
                prompt("turn-resume-v1-abc", "stop hook says continue")
            )),
            3,
            "a stop-hook or pending-context resume row is not new input"
        );
        assert_eq!(count(format!("{base}{}", prompt("p2", "next"))), 0);
        assert_eq!(
            count(format!("{base}{}{compress}", prompt("p2", "next"))),
            1
        );
        assert_eq!(count(format!("{base}---\ntype: clear\n")), 0);
        // After a clear the same id counts as new again.
        assert_eq!(
            count(format!(
                "{base}---\ntype: clear\n{compress}{}",
                prompt("p1", "go")
            )),
            0
        );
    }

    /// Replay counts `Compress` entries to rebuild the epoch, so a compaction
    /// whose marker never reached the log mustn't advance it in memory, even
    /// when the kept rows after it were appended.
    #[test]
    fn compaction_epoch_advances_only_with_a_durable_marker() {
        use harnx_core::message::{Message, MessageContent, MessageRole};
        let messages = || {
            vec![
                Message::new(MessageRole::User, MessageContent::Text("old u".into())),
                Message::new(MessageRole::Assistant, MessageContent::Text("old a".into())),
                Message::new(MessageRole::User, MessageContent::Text("recent u".into())),
            ]
        };
        let rejecting = || {
            let mut session = new(&Config::default(), "marker-failure", None).unwrap();
            session.runtime = Some(Arc::new(
                Arc::new(RejectsCompressMarker(std::sync::Mutex::new(0)))
                    as Arc<dyn SessionAppendSink>,
            ));
            session.messages = messages();
            session
        };

        let mut planned = rejecting();
        super::compress_keeping_recent(&mut planned, "SUMMARY".into(), 2);
        assert_eq!(planned.compaction_count, 0, "kept row appended, marker not");
        assert_eq!(planned.compactions_since_prompt, 0);
        assert!(planned.dirty);

        let mut direct = rejecting();
        super::compress(&mut direct, "SUMMARY".into());
        assert_eq!(direct.compaction_count, 0);
        assert_eq!(direct.compactions_since_prompt, 0);
        assert!(direct.dirty);

        // A durable marker, or no log at all, advances it.
        let mut logged = test_session();
        logged.messages = messages();
        super::compress_keeping_recent(&mut logged, "SUMMARY".into(), 2);
        super::compress(&mut logged, "SUMMARY 2".into());
        assert_eq!(logged.compaction_count, 2);
        assert_eq!(logged.compactions_since_prompt, 2);

        let mut unlogged = new(&Config::default(), "no-log", None).unwrap();
        unlogged.messages = messages();
        super::compress_keeping_recent(&mut unlogged, "SUMMARY".into(), 2);
        super::compress(&mut unlogged, "SUMMARY 2".into());
        assert_eq!(unlogged.compaction_count, 2);
    }

    /// A compaction re-logs kept tool rounds; the key each call started with
    /// must survive into the re-logged result and back out on reload, or a
    /// fold run splits at the compaction.
    #[test]
    fn compaction_relog_keeps_coalesce_keys_through_reload() {
        use harnx_core::message::MessageContentToolCalls;
        let mut result = crate::tool::ToolResult::new(
            crate::tool::ToolCall::new(
                "metis_session_wait".into(),
                serde_json::json!({"session_id": "s", "prompt_id": "p"}),
                Some("call-1".into()),
                None,
            ),
            serde_json::json!({"status": "pending"}),
        );
        result.coalesce_key = Some("wait-key".into());
        let mut session = test_session();
        session.messages = vec![
            Message::new(MessageRole::User, MessageContent::Text("wait".into())),
            Message::new(
                MessageRole::Tool,
                MessageContent::ToolCalls(MessageContentToolCalls {
                    tool_results: vec![result],
                    text: "checking".into(),
                    thought: None,
                    sequence: false,
                    rounds: Vec::new(),
                }),
            ),
        ];

        let plan = CompactionLog::plan(
            &session,
            "SUMMARY".into(),
            super::super::compaction::KeepPlan {
                prompt_idx: None,
                tail_from: 1,
            },
        );
        let relogged: Vec<_> = plan.entries.into_iter().flatten().collect();
        let keys: Vec<_> = relogged
            .iter()
            .filter_map(|entry| match entry {
                SessionLogEntry::ToolResults { results, .. } => Some(results),
                _ => None,
            })
            .flatten()
            .map(|output| output.coalesce_key.clone())
            .collect();
        assert_eq!(keys, [Some("wait-key".to_string())]);

        let mut content = "---\ntype: compress\nprompt: SUMMARY\n".to_string();
        for entry in &relogged {
            content.push_str("---\n");
            content.push_str(&serde_yaml::to_string(entry).unwrap());
        }
        let reloaded = super::load_from_log_for_test(&content);
        let MessageContent::ToolCalls(calls) = &reloaded.messages[0].content else {
            panic!("expected the kept tool round: {:?}", reloaded.messages);
        };
        assert_eq!(
            calls.tool_results[0].coalesce_key.as_deref(),
            Some("wait-key")
        );
    }

    #[test]
    fn compress_keeping_recent_preserves_suffix() {
        use harnx_core::message::{Message, MessageContent, MessageRole};
        let mut session = test_session();
        session.messages = vec![
            Message::new(MessageRole::System, MessageContent::Text("sys".into())),
            Message::new(MessageRole::User, MessageContent::Text("old u".into())),
            Message::new(MessageRole::Assistant, MessageContent::Text("old a".into())),
            Message::new(MessageRole::User, MessageContent::Text("recent u".into())),
            Message::new(
                MessageRole::Assistant,
                MessageContent::Text("recent a".into()),
            ),
        ];
        super::compress_keeping_recent(&mut session, "SUMMARY".to_string(), 3);

        assert_eq!(session.compressed_messages.len(), 3);
        assert_eq!(session.compaction_summary.as_deref(), Some("SUMMARY"));
        assert_eq!(session.messages.len(), 2);
        assert!(session
            .messages
            .iter()
            .all(|message| message.role != MessageRole::System));
        assert_eq!(session.messages[0].content.to_text(), "recent u");
        assert_eq!(session.messages[1].content.to_text(), "recent a");
    }

    #[test]
    fn clearing_session_drops_compaction_summary() {
        // Live `/empty`: the summary describes archived rows that are gone.
        let mut session = test_session();
        session.compaction_summary = Some("stale summary".to_string());
        session.compactions_since_prompt = 3;
        session.messages = vec![Message::new(
            MessageRole::User,
            MessageContent::Text("live question".to_string()),
        )];
        clear_messages_in_memory(&mut session);
        assert!(session.messages.is_empty());
        assert!(session.compaction_summary.is_none());
        // Nothing is left to have compacted, so the count starts again.
        assert_eq!(session.compactions_since_prompt, 0);

        // Replay of a persisted clear must do the same, or a reloaded session
        // would inject the stale summary into its next model request.
        let content = r#"---
type: message
role: user
content: old question
---
type: compress
prompt: summary of earlier conversation
---
type: clear
"#;
        let session = super::load_from_log_for_test(content);
        assert!(session.messages.is_empty());
        assert!(session.compressed_messages.is_empty());
        assert!(session.compaction_summary.is_none());
    }

    #[test]
    fn build_messages_provides_compaction_summary_instead_of_archived_tail() {
        let mut session = test_session();
        session.compressed_messages = vec![
            Message::new(
                MessageRole::User,
                MessageContent::Text("archived question".to_string()),
            ),
            Message::new(
                MessageRole::Assistant,
                MessageContent::Text("archived answer".to_string()),
            ),
        ];
        session.messages = vec![Message::new(
            MessageRole::User,
            MessageContent::Text("live question".to_string()),
        )];
        session.compaction_summary = Some("PRIOR WORK SUMMARY".to_string());

        let input = Input::new(
            "next question".to_string(),
            ("next question".to_string(), vec![]),
            harnx_core::agent_config::AgentConfig::from_prompt(""),
        );
        let messages = super::build_messages(&session, &input).unwrap();

        assert_eq!(
            message_view(&messages),
            vec![
                (
                    MessageRole::User,
                    format!(
                        "{RUNTIME_NOTE_PREFIX}Earlier conversation summary:\n\nPRIOR WORK SUMMARY"
                    )
                ),
                (MessageRole::User, "live question".into()),
                (MessageRole::User, "next question".into()),
            ]
        );
    }

    #[test]
    fn a_request_lists_archived_large_results_after_the_summary() {
        let large = "x".repeat(harnx_core::loop_guard::RESULT_REPEAT_MIN_BYTES);
        let call = crate::tool::ToolCall::new(
            "fetch".to_string(),
            serde_json::json!({"url": "https://example.test/a"}),
            Some("call-1".to_string()),
            None,
        );
        let round = crate::client::MessageContentToolCalls::new(
            vec![crate::tool::ToolResult::new(call, serde_json::json!(large))],
            String::new(),
            None,
        );
        let mut session = test_session();
        session.compressed_messages =
            vec![Message::new(MessageRole::Tool, MessageContent::ToolCalls(round)).with_log_seq(7)];
        session.compaction_summary = Some("PRIOR WORK SUMMARY".to_string());
        let input = Input::new(
            "next question".to_string(),
            ("next question".to_string(), vec![]),
            harnx_core::agent_config::AgentConfig::from_prompt(""),
        );
        let first_text = |list_results| {
            let messages = super::build_request_messages(&session, &input, list_results).unwrap();
            messages[0].content.to_text()
        };

        let listed = first_text(Some(true));
        assert!(
            listed.starts_with(&format!(
                "{RUNTIME_NOTE_PREFIX}Earlier conversation summary:\n\nPRIOR WORK SUMMARY\n\n\
                 Large tool results from before this summary"
            )),
            "{listed}"
        );
        assert!(
            listed.contains(
                r#"search with {"call_id":"call-1","index_min":6,"view":"body","grep":"<regex>"}, or bounded read of the call and result with {"index_min":6,"limit":2,"call_id":"call-1"}"#
            ),
            "{listed}"
        );
        // The same archive gives the same text, so the prompt cache holds.
        assert_eq!(listed, first_text(Some(true)));
        // With the setting off the summary stands alone, as before.
        assert_eq!(
            first_text(None),
            format!("{RUNTIME_NOTE_PREFIX}Earlier conversation summary:\n\nPRIOR WORK SUMMARY")
        );
        assert_eq!(
            first_text(None),
            super::build_messages(&session, &input).unwrap()[0]
                .content
                .to_text()
        );
    }

    #[test]
    fn build_messages_injects_summary_after_system_prompt() {
        let mut session = test_session();
        session.agent_instructions = "Agent prompt with {{ agent.model }}".to_string();
        session.model_id = "openai:gpt-4o-mini".to_string();
        session.model = harnx_core::model::Model::new("openai", "gpt-4o-mini");
        session.messages = vec![Message::new(
            MessageRole::User,
            MessageContent::Text("recent question".to_string()),
        )];
        session.compaction_summary = Some("summary".to_string());

        let input = Input::new(
            "next question".to_string(),
            ("next question".to_string(), vec![]),
            to_agent(&session).into_config(),
        );
        let messages = super::build_messages(&session, &input).unwrap();

        assert_eq!(
            message_view(&messages),
            vec![
                (
                    MessageRole::System,
                    "Agent prompt with openai:gpt-4o-mini".into()
                ),
                (
                    MessageRole::User,
                    format!("{RUNTIME_NOTE_PREFIX}Earlier conversation summary:\n\nsummary")
                ),
                (MessageRole::User, "recent question".into()),
                (MessageRole::User, "next question".into()),
            ]
        );
    }

    #[test]
    fn to_agent_prefers_raw_agent_instructions_over_stale_agent_prompt_on_resume() {
        let mut session = test_session();
        session.agent_instructions = "Model={{ agent.model }}".to_string();
        session.agent_prompt = "Model=openai:gpt-4o-mini".to_string();
        session.model_id = "openai:gpt-4o-mini".to_string();
        session.model = harnx_core::model::Model::new("openai", "gpt-4o-mini");

        let input = Input::new(
            "question".to_string(),
            ("question".to_string(), vec![]),
            to_agent(&session).into_config(),
        );
        let messages = super::build_messages(&session, &input).unwrap();
        assert_eq!(messages[0].content.to_text(), "Model=openai:gpt-4o-mini");

        session.model_id = "openai:gpt-4o".to_string();
        session.model = harnx_core::model::Model::new("openai", "gpt-4o");
        let input = Input::new(
            "question".to_string(),
            ("question".to_string(), vec![]),
            to_agent(&session).into_config(),
        );
        let messages = super::build_messages(&session, &input).unwrap();
        assert_eq!(messages[0].content.to_text(), "Model=openai:gpt-4o");
    }

    #[test]
    fn build_messages_replaces_legacy_stored_system_prompt_with_fresh_render() {
        let mut session = test_session();
        session.agent_instructions = String::new();
        session.agent_name = Some("legacy-agent".to_string());
        session.messages = vec![
            Message::new(
                MessageRole::System,
                MessageContent::Text("old stored prompt".to_string()),
            ),
            Message::new(
                MessageRole::User,
                MessageContent::Text("earlier user".to_string()),
            ),
        ];

        let mut agent = harnx_core::agent_config::AgentConfig::from_prompt("fresh rendered prompt");
        agent.set_name("legacy-agent");
        let input = Input::new(
            "follow up".to_string(),
            ("follow up".to_string(), vec![]),
            agent,
        );
        let messages = super::build_messages(&session, &input).unwrap();

        let system_messages: Vec<_> = messages
            .iter()
            .enumerate()
            .filter(|(_, message)| message.role == MessageRole::System)
            .collect();
        assert_eq!(system_messages.len(), 1, "messages: {messages:#?}");
        assert_eq!(system_messages[0].0, 0, "messages: {messages:#?}");
        assert_eq!(messages[0].content.to_text(), "fresh rendered prompt");
    }

    #[test]
    fn build_messages_tool_continuation_still_injects_system_prompt() {
        use crate::tool::{ToolCall, ToolResult};
        use serde_json::json;

        let mut session = test_session();
        session.messages = vec![
            Message::new(MessageRole::User, MessageContent::Text("q".to_string())),
            Message::new(
                MessageRole::Tool,
                MessageContent::ToolCalls(crate::client::MessageContentToolCalls::new(
                    vec![ToolResult::new(
                        ToolCall::new(
                            "fs_read".to_string(),
                            json!({"path": "README.md"}),
                            Some("call_1".to_string()),
                            None,
                        ),
                        json!({"content": "ok"}),
                    )],
                    "tool round".to_string(),
                    None,
                )),
            ),
        ];

        let mut input = Input::new(
            "follow up".to_string(),
            ("follow up".to_string(), vec![]),
            harnx_core::agent_config::AgentConfig::from_prompt("fresh tool continuation prompt"),
        );
        input.tool_calls = Some(crate::client::MessageContentToolCalls::new(
            vec![],
            "continuation".to_string(),
            None,
        ));

        let messages = super::build_messages(&session, &input).unwrap();
        assert_eq!(
            messages[0].role,
            MessageRole::System,
            "messages: {messages:#?}"
        );
        assert_eq!(
            messages[0].content.to_text(),
            "fresh tool continuation prompt"
        );
        assert_eq!(
            messages
                .iter()
                .filter(|message| message.role == MessageRole::User)
                .count(),
            1,
            "messages: {messages:#?}"
        );
        assert_eq!(messages[1].content.to_text(), "q");
    }
}
