//! Context-size notes: a `[Runtime note]` telling the agent how large its
//! context has grown, sent each time the request crosses a new multiple of
//! the agent's `compact_notice_tokens`.
//!
//! The note runs at the same pre-model boundary as the timing notice, after
//! it, so a round that gets both sends the timing note first and this one
//! last. Like the timing note it is persisted to the session log and then
//! appended at the request tail, leaving the cached prefix alone.
//!
//! Dedup is a high-water mark per epoch, read back from the notes already in
//! the session: a note is sent only for a multiple above the highest one noted
//! in the epoch. The epoch is the session's compaction count, which replay
//! rebuilds by counting `Compress` entries, together with the notice
//! threshold. So dedup survives a restart, notes kept across a compaction
//! belong to the old epoch and don't hold back notes in the new one, and a
//! changed threshold starts counting afresh.

use super::session_persistence::{detached_sink, SessionAppendSink};
use super::{GlobalConfig, Input};
use crate::agent_loop::compaction::{hard_threshold, measure_request};
use anyhow::{Context, Result};
use harnx_core::message::{Message, MessageContent, MessageRole};
use harnx_core::runtime_note::{
    context_size_note_id, parse_context_size_note_id, CONTEXT_SIZE_NOTE_HEADER, RUNTIME_NOTE_PREFIX,
};
use harnx_core::session::SessionLogEntry;
use std::sync::Arc;

/// How many of the largest tool results the note lists.
const LARGEST_RESULTS: usize = 3;

const PERCENT: usize = 100;

/// Persist a context-size note for the request `input` is about to send, when
/// that request has crossed a new multiple of the notice threshold, and
/// attach it to `input` so request building puts it at the tail.
pub(crate) fn prepare_notice(config: &GlobalConfig, input: &mut Input) -> Result<()> {
    // Continue and regenerate edit the session's last message in place, so a
    // note appended after it would take the edit instead.
    if input.context_size_note.is_some()
        || !input.with_session()
        || input.continue_output().is_some()
        || input.regenerate()
    {
        return Ok(());
    }
    let Some(soft) = input.agent().compact_notice_tokens() else {
        return Ok(());
    };
    let Some(state) = NoticeState::read(config, soft) else {
        return Ok(());
    };
    // Measure a copy: resolving tools for the estimate must not change what
    // the round itself carries.
    let mut probe = input.clone();
    let hard = hard_threshold(config, &mut probe).unwrap_or_default();
    let size = measure_request(config, &probe)?;
    let multiple = (size.tokens / soft) as u64;
    if multiple == 0 || multiple <= state.noted {
        return Ok(());
    }
    let text = note_text(&NoteFacts {
        tokens: size.tokens,
        multiple,
        soft,
        hard,
        tool_results: tool_result_sizes(&size.messages),
        estimate: size.estimate,
        compact_enabled: offers_compact_tool(&probe),
    });
    let id = context_size_note_id(&state.epoch, multiple);
    input.context_size_note = Some(persist_note(config, &state.sink, id, text)?);
    Ok(())
}

/// What the notice needs from the session before measuring.
struct NoticeState {
    sink: Arc<dyn SessionAppendSink>,
    epoch: String,
    /// Highest multiple already noted in `epoch`.
    noted: u64,
}

impl NoticeState {
    /// `None` when there's no persisted session to note into (or a dry run).
    fn read(config: &GlobalConfig, soft: usize) -> Option<Self> {
        let guard = config.read();
        if guard.dry_run {
            return None;
        }
        let session = guard.session.as_ref()?;
        let sink = detached_sink(session)?;
        // The threshold is part of the epoch: notes counted in multiples of
        // another threshold don't hold back crossings of this one.
        let epoch = format!("{}.{soft}", session.compaction_count);
        let noted = highest_noted_multiple(&session.messages, &epoch);
        Some(Self { sink, epoch, noted })
    }
}

/// Whether the round offers the agent a compact tool it can use: the tool
/// refuses every call unless history_read is selected too, so the note only
/// points at it when both are.
fn offers_compact_tool(input: &Input) -> bool {
    let selected = |name: &str| {
        input
            .resolved_tools
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|tool| tool.name == name)
    };
    selected(crate::session_compact_tool::TOOL_NAME) && selected(crate::session_history::TOOL_NAME)
}

/// Append the note to the session log through `sink`, then to the in-memory
/// session, which must still be the one `sink` belongs to.
fn persist_note(
    config: &GlobalConfig,
    sink: &Arc<dyn SessionAppendSink>,
    id: String,
    text: String,
) -> Result<Message> {
    let content = MessageContent::Text(text);
    let seq = sink
        .append(&SessionLogEntry::Message {
            id: Some(id.clone()),
            role: MessageRole::User,
            content: content.clone(),
            timestamp: Some(chrono::Utc::now()),
            fence_token: None,
        })
        .context("persist context-size note")?;
    let mut message = Message::new(MessageRole::User, content).with_id(id);
    message.log_seq = Some(seq as usize);
    let mut guard = config.write();
    let session = guard
        .session
        .as_mut()
        .context("context-size note session detached during append")?;
    let current = detached_sink(session).context("context-size note sink detached")?;
    anyhow::ensure!(
        Arc::ptr_eq(sink, &current),
        "context-size note session changed during append"
    );
    session.log_entry_count = session.log_entry_count.max(seq as usize);
    session.messages.push(message.clone());
    session.update_tokens();
    Ok(message)
}

/// The highest multiple a note in `messages` already covered in `epoch`.
fn highest_noted_multiple(messages: &[Message], epoch: &str) -> u64 {
    messages
        .iter()
        .filter_map(|message| parse_context_size_note_id(message.id.as_deref()?))
        .filter(|(noted_epoch, _)| *noted_epoch == epoch)
        .map(|(_, multiple)| multiple)
        .max()
        .unwrap_or(0)
}

/// One tool result's name, call id and byte-estimated tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolResultSize {
    pub name: String,
    pub call_id: String,
    pub tokens: usize,
}

/// Every tool result in the request, largest first (ties keep request order).
fn tool_result_sizes(messages: &[Message]) -> Vec<ToolResultSize> {
    let mut sizes: Vec<ToolResultSize> = messages
        .iter()
        .filter_map(|message| match &message.content {
            MessageContent::ToolCalls(calls) => Some(calls.tool_results.iter()),
            _ => None,
        })
        .flatten()
        .map(|result| ToolResultSize {
            name: result.call.name.clone(),
            call_id: result.call.id.clone().unwrap_or_default(),
            tokens: harnx_core::model::estimate_tool_output_tokens(result),
        })
        .collect();
    sizes.sort_by_key(|size| std::cmp::Reverse(size.tokens));
    sizes
}

struct NoteFacts {
    tokens: usize,
    multiple: u64,
    soft: usize,
    /// 0 when automatic compaction is off.
    hard: usize,
    tool_results: Vec<ToolResultSize>,
    /// Byte-derived estimate of the whole request, the base of the share.
    estimate: usize,
    compact_enabled: bool,
}

fn note_text(facts: &NoteFacts) -> String {
    let mut lines = vec![format!(
        "{RUNTIME_NOTE_PREFIX}{CONTEXT_SIZE_NOTE_HEADER}{} tokens in use, past {}× the {}-token \
notice threshold.",
        grouped(facts.tokens),
        facts.multiple,
        grouped(facts.soft)
    )];
    lines.push(match facts.hard {
        0 => format!(
            "Thresholds: notice {} tokens; automatic compaction is off.",
            grouped(facts.soft)
        ),
        hard => format!(
            "Thresholds: notice {} tokens; automatic compaction at {} tokens.",
            grouped(facts.soft),
            grouped(hard)
        ),
    });
    let total: usize = facts.tool_results.iter().map(|size| size.tokens).sum();
    let share = (total * PERCENT)
        .checked_div(facts.estimate)
        .unwrap_or(0)
        .min(PERCENT);
    lines.push(format!(
        "Tool results are about {share}% of the context (approximate, estimated from their size)."
    ));
    if !facts.tool_results.is_empty() {
        lines.push("Largest tool results (approximate tokens):".to_string());
        for size in facts.tool_results.iter().take(LARGEST_RESULTS) {
            lines.push(format!(
                "- {} (call {}): ~{} tokens",
                size.name,
                size.call_id,
                grouped(size.tokens)
            ));
        }
    }
    if facts.multiple >= 2 {
        lines.push(
            "The context is at least twice the notice threshold. Compact at the next natural \
boundary, such as when the current step is done."
                .to_string(),
        );
    } else {
        lines.push(
            "Consider compacting at the next natural boundary, such as when the current step is \
done."
                .to_string(),
        );
    }
    if facts.compact_enabled {
        lines.push(format!(
            "To compact, call `{}` with notes on where the work stands and what comes next.",
            crate::session_compact_tool::TOOL_NAME
        ));
    }
    lines.join("\n")
}

/// `190000` → `190,000`.
fn grouped(n: usize) -> String {
    harnx_core::text::group_digits(n as u64)
}

#[cfg(test)]
#[path = "context_size_notice_tests.rs"]
mod tests;
