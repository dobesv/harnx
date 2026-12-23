//! Reconstruct model-facing session messages from durable log events.

pub(crate) mod assembly;
pub(crate) mod ordering;
mod runtime_note;

use super::{persisted_message_id, Message, MessageContent, MessageRole, Session, SessionLogEntry};
use anyhow::{Context, Result};
use serde::Deserialize;

struct PendingToolCalls {
    seq: usize,
    text: String,
    thought: Option<String>,
    calls: Vec<crate::tool::ToolCall>,
    timestamp: Option<chrono::DateTime<chrono::Utc>>,
}

/// Marks a message replay synthesizes as informational context for the
/// model, not a prompt the user typed. Public so callers replaying a
/// session (tests included) can tell runtime notes apart from real
/// user-authored history despite both carrying `MessageRole::User`.
pub use runtime_note::RUNTIME_NOTE_PREFIX;

pub(super) const LOST_TOOL_RESPONSE_ERROR: &str =
    "tool response lost (session was interrupted before results were persisted)";
pub(crate) const PENDING_TOOL_RESPONSE_ERROR: &str =
    "tool response pending (results not yet persisted)";
/// Public only so integration tests can name the placeholder a wind-up
/// writes instead of repeating its text; not part of the crate's API.
#[doc(hidden)]
pub const INTERRUPTED_TOOL_RESPONSE_ERROR: &str = "tool call interrupted by user";

/// Synthesize placeholder results for tool calls cut off by a user
/// interruption. The worker's wind-up persists these as the `ToolResults`
/// entry that closes out the round the `Cancel` entry terminated, for every
/// call the invocation journal has no real reply for.
pub(crate) fn interrupted_tool_outputs(
    calls: &[harnx_core::tool::ToolCall],
    cancellation_id: Option<&str>,
) -> Vec<harnx_core::session::ToolOutput> {
    calls
        .iter()
        .map(|call| harnx_core::session::ToolOutput {
            id: call.id.clone(),
            name: call.name.clone(),
            output: serde_json::json!({
                "error": INTERRUPTED_TOOL_RESPONSE_ERROR,
                "cancellation_id": cancellation_id,
            }),
            markdown: None,
            content: Vec::new(),
            user_surfaces: Vec::new(),
            switch_agent: None,
            coalesce_key: None,
        })
        .collect()
}

pub(super) struct LogSource<'a> {
    pub(super) content: &'a str,
    pub(super) name: &'a str,
}

impl LogSource<'_> {
    pub(super) fn entries(&self) -> Result<Vec<(usize, SessionLogEntry)>> {
        serde_yaml::Deserializer::from_str(self.content)
            .enumerate()
            .map(|(seq, document)| {
                let entry = SessionLogEntry::deserialize(document).with_context(|| {
                    format!("Invalid log entry #{seq} in session {}", self.name)
                })?;
                Ok((seq, entry))
            })
            .collect()
    }
}

fn build_effective_log_entries(
    raw_entries: &[(usize, SessionLogEntry)],
    name: &str,
) -> Vec<(usize, SessionLogEntry)> {
    // Delegate to the canonical implementation in harnx-core
    harnx_core::session_reconstruct::apply_log_mutations_with_name(raw_entries, name)
}

/// Replay a local-file transcript. Legacy Header/Title rows (which
/// deserialize as `Unknown`) are tolerated here for compatibility with older
/// logs. When `preserve_pending` is set, a trailing tool-call batch is kept as
/// pending placeholders instead of being closed out with interrupted results;
/// read-only observers pass `true` while a worker still holds the lease.
pub fn replay_log_entries_for_external(
    raw_entries: &[(usize, SessionLogEntry)],
    name: &str,
    preserve_pending: bool,
) -> Result<Session> {
    replay_log_entries_into_session(
        raw_entries,
        name,
        Session::default(),
        ReplayOptions::new(true, preserve_pending),
    )
}

/// Replay conversation-only NATS entries into state initialized from canonical
/// session metadata. Header and title rows are protocol violations in this
/// path: their state belongs in KV and must never be synthesized or repaired
/// from transcript contents. When `preserve_pending` is set, a trailing
/// tool-call batch is kept as pending placeholders instead of being closed out
/// with interrupted results; read-only observers pass `true` while a worker
/// still holds the lease.
pub fn replay_nats_entries_into_session(
    raw_entries: &[(usize, SessionLogEntry)],
    name: &str,
    session: Session,
    preserve_pending: bool,
) -> Result<Session> {
    let mut session = replay_log_entries_into_session(
        raw_entries,
        name,
        session,
        ReplayOptions::new(false, preserve_pending),
    )?;
    // Compaction fences against the last durable row, including control
    // entries that never become messages.
    session.log_entry_count = raw_entries.last().map_or(0, |(seq, _)| *seq);
    session.compaction_checked_through = session.log_entry_count;
    Ok(session)
}

#[derive(Clone, Copy)]
enum TrailingToolCallPolicy {
    Interrupted,
    Pending,
}

struct ReplayOptions {
    allow_embedded_metadata: bool,
    trailing_tool_calls: TrailingToolCallPolicy,
}

impl ReplayOptions {
    fn new(allow_embedded_metadata: bool, preserve_pending: bool) -> Self {
        Self {
            allow_embedded_metadata,
            trailing_tool_calls: if preserve_pending {
                TrailingToolCallPolicy::Pending
            } else {
                TrailingToolCallPolicy::Interrupted
            },
        }
    }
}

fn replay_log_entries_into_session(
    raw_entries: &[(usize, SessionLogEntry)],
    name: &str,
    session: Session,
    options: ReplayOptions,
) -> Result<Session> {
    // `apply_log_mutations_with_name` intentionally ignores unknown rows for
    // tolerant local-file replay. Canonical NATS transcripts are a hard
    // protocol boundary, so reject legacy Header/Title rows (which deserialize
    // as `Unknown`) before mutation resolution can discard them.
    if !options.allow_embedded_metadata {
        anyhow::ensure!(
            !raw_entries
                .iter()
                .any(|(_, entry)| matches!(entry, SessionLogEntry::Unknown)),
            "unsupported or legacy entry found in canonical NATS transcript '{name}'"
        );
    }
    let effective_entries = build_effective_log_entries(raw_entries, name);
    let mut replay = ReplayState::new(session, name);
    for (seq, entry) in effective_entries {
        replay.apply_entry(seq, entry, options.allow_embedded_metadata)?;
    }
    let mut session = replay.finish(options.trailing_tool_calls)?;
    // Mutation resolution drops TurnEnd because it is not a logical transcript
    // row. Read its accounting from the raw log, stopping at any window rewrite.
    session.context_tokens = raw_entries
        .iter()
        .rev()
        .find_map(|(_, entry)| match entry {
            SessionLogEntry::TurnEnd { context_tokens, .. } => Some(context_tokens.clone()),
            SessionLogEntry::Compress { .. }
            | SessionLogEntry::Clear
            | SessionLogEntry::EditEntries { .. }
            | SessionLogEntry::Rewind { .. } => Some(None),
            _ => None,
        })
        .flatten();
    session.update_tokens();
    Ok(session)
}

struct ReplayState<'a> {
    session: Session,
    name: &'a str,
    ordering: ordering::Ordering<(usize, SessionLogEntry)>,
    /// Prompt ids seen since the last `Clear`; a re-logged copy of a kept
    /// prompt reuses its id and must not reset `compactions_since_prompt`.
    seen_prompt_ids: std::collections::HashSet<String>,
}

impl<'a> ReplayState<'a> {
    fn new(session: Session, name: &'a str) -> Self {
        let ordering = ordering::Ordering::new(!session.agent_instructions.is_empty());
        Self {
            session,
            name,
            ordering,
            seen_prompt_ids: std::collections::HashSet::new(),
        }
    }

    fn apply_entry(
        &mut self,
        seq: usize,
        entry: SessionLogEntry,
        allow_legacy: bool,
    ) -> Result<()> {
        self.count_compactions_since_prompt(&entry);
        let kind = assembly::classify(&entry, self.name, allow_legacy)?;
        let actions = self.ordering.accept_row((seq, entry), kind);
        Self::apply_actions(&mut self.session, self.name, actions)
    }

    /// Counts in log order, before row ordering: a first-seen executable
    /// prompt with an id resets the count, `Compress` adds one, `Clear` resets
    /// the count and the seen ids. ID-less prompts never reset it, because
    /// re-logged copies and legacy rows carry no id, and neither do the rows
    /// a stop-hook or pending-context resume logs (turn-resume ids), because
    /// the live count doesn't reset there either.
    fn count_compactions_since_prompt(&mut self, entry: &SessionLogEntry) {
        match entry {
            SessionLogEntry::Message {
                id: Some(id),
                role,
                content,
                ..
            } if harnx_core::runtime_note::is_executable_user_prompt(Some(id), role, content)
                && !harnx_core::runtime_note::is_turn_resume_message_id(id) =>
            {
                if self.seen_prompt_ids.insert(id.clone()) {
                    self.session.compactions_since_prompt = 0;
                }
            }
            SessionLogEntry::Compress { .. } => self.session.compactions_since_prompt += 1,
            SessionLogEntry::Clear => {
                self.session.compactions_since_prompt = 0;
                self.seen_prompt_ids.clear();
            }
            _ => {}
        }
    }

    fn apply_actions(
        session: &mut Session,
        name: &str,
        actions: Vec<ordering::Action<(usize, SessionLogEntry)>>,
    ) -> Result<()> {
        use ordering::Action;
        for action in actions {
            match action {
                Action::Message((seq, entry)) => {
                    session.messages.push(assembly::message(seq, entry)?)
                }
                Action::Round {
                    calls: (seq, entry),
                    results,
                    pending,
                } => {
                    session.messages.push(assembly::round(
                        seq,
                        entry,
                        results.map(|(_, entry)| entry),
                        pending,
                    )?);
                }
                Action::Orphan {
                    row: (seq, _),
                    duplicate,
                } => {
                    if duplicate {
                        log::debug!(
                            "Ignored duplicate tool results at log entry {seq} in session {name}"
                        );
                    } else {
                        let warning = assembly::orphan_warning(seq, name);
                        log::warn!("{warning}");
                        session.replay_warnings.push(warning);
                    }
                }
                Action::Compress((_, SessionLogEntry::Compress { prompt })) => {
                    session.context_tokens = None;
                    session.compressed_messages.append(&mut session.messages);
                    session.compaction_summary = Some(prompt);
                    session.compaction_count += 1;
                }
                Action::Clear => {
                    session.context_tokens = None;
                    session.messages.clear();
                    session.compressed_messages.clear();
                    session.data_urls.clear();
                    session.compaction_summary = None;
                    session.compaction_count = 0;
                }
                Action::DataUrls((_, SessionLogEntry::DataUrls { urls })) => {
                    session.data_urls.extend(urls)
                }
                Action::Compress(_) | Action::DataUrls(_) => {
                    anyhow::bail!("Invalid classified replay action")
                }
            }
        }
        Ok(())
    }

    fn finish(mut self, trailing: TrailingToolCallPolicy) -> Result<Session> {
        let actions = self
            .ordering
            .finish(matches!(trailing, TrailingToolCallPolicy::Pending));
        Self::apply_actions(&mut self.session, self.name, actions)?;
        Ok(self.session)
    }
}

/// Test-only log parser — runs full load pipeline (including replay and
/// orphan-ToolCalls repair) but skips model-catalog lookup that
/// `super::super::load` performs, so it works against minimal `Config::default`
/// used in unit tests.
#[cfg(test)]
pub(crate) fn load_from_log_for_test(content: &str) -> Session {
    let raw_entries = LogSource {
        content,
        name: "test",
    }
    .entries()
    .expect("valid log entries");
    let mut session = replay_log_entries_for_external(&raw_entries, "test", false)
        .expect("replay should succeed");
    session.log_entry_count = raw_entries.len();
    session
}

fn repair_orphan_tool_calls(pending: PendingToolCalls, _name: &str) -> Result<Message> {
    Ok(assemble_synthetic_tool_message(
        pending,
        LOST_TOOL_RESPONSE_ERROR,
    ))
}

fn preserve_pending_tool_calls(pending: PendingToolCalls) -> Message {
    assemble_synthetic_tool_message(pending, PENDING_TOOL_RESPONSE_ERROR)
}

fn assemble_synthetic_tool_message(pending: PendingToolCalls, error: &str) -> Message {
    let PendingToolCalls {
        seq,
        text,
        thought,
        calls,
        timestamp,
    } = pending;
    let lost = harnx_core::session::ToolOutput {
        id: None,
        name: String::new(),
        output: serde_json::json!({ "error": error }),
        markdown: None,
        content: Vec::new(),
        user_surfaces: Vec::new(),
        switch_agent: None,
        coalesce_key: None,
    };
    // Fabricate one lost-response per call, matched by id/position.
    let results: Vec<_> = calls
        .iter()
        .map(|c| harnx_core::session::ToolOutput {
            id: c.id.clone(),
            name: c.name.clone(),
            ..lost.clone()
        })
        .collect();
    let mut message = assemble_tool_message(text, thought, calls, results)
        .with_id(persisted_message_id())
        .with_log_seq(seq);
    if let Some(timestamp) = timestamp {
        message = message.with_log_timestamp(timestamp);
    }
    message
}

/// Whether a reconstructed tool result is a placeholder replay made up for
/// a call with no persisted result (lost or still pending). The log holds
/// no result for it, so nothing can be read back by its call id.
pub fn is_synthetic_tool_result(result: &crate::tool::ToolResult) -> bool {
    placeholder_error(result).is_some_and(|error| {
        error == LOST_TOOL_RESPONSE_ERROR || error == PENDING_TOOL_RESPONSE_ERROR
    })
}

/// Whether a reconstructed tool result is only the placeholder for a call
/// that an active lease holder has not finished yet.
pub fn is_pending_tool_result(result: &crate::tool::ToolResult) -> bool {
    placeholder_error(result) == Some(PENDING_TOOL_RESPONSE_ERROR)
}

/// The error of a result whose whole output is `{"error": <text>}`, the
/// shape replay's placeholders take.
fn placeholder_error(result: &crate::tool::ToolResult) -> Option<&str> {
    let output = result.output.as_object()?;
    (output.len() == 1)
        .then(|| output.get("error").and_then(serde_json::Value::as_str))
        .flatten()
}

fn assemble_tool_message(
    text: String,
    thought: Option<String>,
    calls: Vec<crate::tool::ToolCall>,
    results: Vec<harnx_core::session::ToolOutput>,
) -> Message {
    use crate::client::MessageContentToolCalls;
    use crate::tool::ToolResult;

    // Match each call to its result by id (falling back to position).
    let mut by_id: std::collections::HashMap<String, harnx_core::session::ToolOutput> = results
        .iter()
        .filter_map(|r| r.id.clone().map(|id| (id, r.clone())))
        .collect();
    let mut positional = results.into_iter().filter(|r| r.id.is_none());

    let tool_results: Vec<ToolResult> = calls
        .into_iter()
        .map(|call| {
            let output = match call
                .id
                .as_ref()
                .and_then(|id| by_id.remove(id))
                .or_else(|| positional.next())
            {
                Some(out) => ToolResult {
                    call,
                    output: out.output,
                    markdown: out.markdown,
                    content: out.content,
                    user_surfaces: out.user_surfaces,
                    switch_agent: out.switch_agent,
                    execution_context: None,
                    agent_compact: None,
                    coalesce_key: out.coalesce_key,
                },
                None => ToolResult::new(
                    call,
                    serde_json::json!({
                        "error": LOST_TOOL_RESPONSE_ERROR
                    }),
                ),
            };
            output
        })
        .collect();

    Message::new(
        MessageRole::Tool,
        MessageContent::ToolCalls(MessageContentToolCalls::new(tool_results, text, thought)),
    )
}

#[cfg(test)]
mod placeholder_tests {
    use super::*;
    use crate::tool::{ToolCall, ToolResult};
    use serde_json::{json, Value};

    fn result(output: Value) -> ToolResult {
        ToolResult::new(
            ToolCall::new("bash".into(), json!({}), Some("c1".into()), None),
            output,
        )
    }

    #[test]
    fn only_a_bare_lost_or_pending_error_is_a_placeholder() {
        let lost = result(json!({"error": LOST_TOOL_RESPONSE_ERROR}));
        let pending = result(json!({"error": PENDING_TOOL_RESPONSE_ERROR}));
        assert!(is_synthetic_tool_result(&lost));
        assert!(!is_pending_tool_result(&lost));
        assert!(is_synthetic_tool_result(&pending));
        assert!(is_pending_tool_result(&pending));
        // A real result that happens to carry the same error text has
        // something else in it, and other errors aren't placeholders.
        for output in [
            json!({"error": PENDING_TOOL_RESPONSE_ERROR, "detail": "x"}),
            json!({"error": LOST_TOOL_RESPONSE_ERROR, "detail": "x"}),
            json!({"error": "tool failed"}),
            json!({"error": 1}),
            json!({}),
            json!(PENDING_TOOL_RESPONSE_ERROR),
        ] {
            let real = result(output.clone());
            assert!(!is_synthetic_tool_result(&real), "{output}");
            assert!(!is_pending_tool_result(&real), "{output}");
        }
    }
}
