//! The `harnx_agent_session_compact` built-in tool: an agent asks to compact
//! its own context, leaving resumption notes in the call's `notes` argument.
//!
//! The tool only validates and schedules. A successful call returns a result
//! carrying a typed [`AgentCompactRequest`] that only this provider sets; the
//! agent loop picks it out of the finished round and the next preflight runs
//! the compaction, keeping this call's round verbatim (see
//! `agent_loop::compaction::preflight`). Calls that wouldn't help are refused
//! with an error result, which never schedules anything.

use crate::agent_loop::compaction::tool_round_index;
use crate::config::GlobalConfig;
use anyhow::anyhow;
use async_trait::async_trait;
use harnx_core::abort::AbortSignal;
use harnx_core::event::ToolKind;
use harnx_core::message::MessageContent;
use harnx_core::session::AgentCompactMode;
use harnx_core::tool::{
    AgentCompactRequest, JsonSchema, NoopToolProgress, ToolCallOrigin, ToolDeclaration, ToolError,
    ToolProgress, ToolProvider, ToolProviderOutput,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub const TOOL_NAME: &str = "harnx_agent_session_compact";

/// Longest `notes` accepted, in characters. Matches the compaction
/// transcript's per-result cap, `config::compaction::DEFAULT_TOOL_OUTPUT_MAX_CHARS`.
pub const MAX_NOTES_CHARS: usize = 32_000;

/// Compaction must free at least 1/N of the current context to be worth
/// running; less than a fifth leaves too little room to justify the reload.
const MIN_RECLAIM_DIVISOR: usize = 5;

/// What the agent reads after a successful call. Compaction hasn't run yet
/// and may still fail, so this only says it's scheduled.
pub const SCHEDULED_TEXT: &str = "Compaction is scheduled to run before your next request. \
The user request shown above has already been read and acted on; don't start it over. \
Continue from the next step in your notes, without re-reading what they already cover.";

// qual:api — passed by path to the use_tools wiring in config/mod.rs, which call-graph analysis doesn't follow.
pub fn tool_declaration() -> ToolDeclaration {
    let description = format!(
        "Compact your own context before your next request, keeping your resumption notes. \
Only this call's round is always kept verbatim; the keep plan may also retain the latest user \
prompt and recent turns. Call it alone in its \
round. With mode `notes` (the default) your notes replace the summary of the dropped history; \
with `summarize` the compaction agent summarizes that history first and your notes follow it. \
It's refused when the context is still small, when compacting would free little, or when \
`{history}` isn't enabled (it's how you read the call back if a reload loses it).",
        history = crate::session_history::TOOL_NAME,
    );
    ToolDeclaration {
        coalesce: None,
        prompt: None,
        name: TOOL_NAME.to_string(),
        description,
        parameters: JsonSchema::new(tool_schema()),
        mcp_tool_name: None,
        mcp_server_name: None,
        call_template: None,
        result_template: None,
        idempotent_hint: Some(false),
        read_only_hint: Some(false),
        kind: Some(ToolKind::Other),
    }
}

fn tool_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "notes": {
                "type": "string",
                "description": format!(
                    "Resumption notes, at most {MAX_NOTES_CHARS} characters: the goal and the \
    user's constraints, the files and facts that matter, decisions with reasons, and the next step."
                ),
            },
            "mode": {
                "type": ["string", "null"],
                "enum": ["notes", "summarize", null],
                "description": "`notes` (the default, also when omitted or null) uses your \
    notes in place of a summary; `summarize` also runs the compaction agent over the dropped history.",
            },
        },
        // `mode` is optional; strict providers get it as required and nullable
        // from `openai_strict::strict_parameters`, which is why null is allowed.
        "required": ["notes"],
        "additionalProperties": false,
    })
}

/// `ToolProvider` for the compact tool, acting on whichever session is active
/// in the captured config when a call arrives.
pub struct SessionCompactProvider {
    config: GlobalConfig,
}

impl SessionCompactProvider {
    pub fn new(config: GlobalConfig) -> Self {
        Self { config }
    }
}

fn refuse(message: String) -> ToolError {
    ToolError::Recoverable(anyhow!(message))
}

fn parse_arguments(arguments: &Value) -> Result<(String, AgentCompactMode), ToolError> {
    let object = arguments
        .as_object()
        .ok_or_else(|| refuse("arguments must be an object".into()))?;
    if let Some(key) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "notes" | "mode"))
    {
        return Err(refuse(format!("unknown argument `{key}`")));
    }
    let notes = match object.get("notes") {
        Some(Value::String(notes)) => notes.clone(),
        _ => return Err(refuse("`notes` is required and must be a string".into())),
    };
    let mode = match object.get("mode") {
        None | Some(Value::Null) => AgentCompactMode::Notes,
        Some(Value::String(mode)) if mode == "notes" => AgentCompactMode::Notes,
        Some(Value::String(mode)) if mode == "summarize" => AgentCompactMode::Summarize,
        Some(other) => {
            return Err(refuse(format!(
                "invalid mode {other}; use \"notes\", \"summarize\" or null"
            )))
        }
    };
    if notes.trim().is_empty() {
        return Err(refuse(
            "`notes` is empty; write the notes you'll continue from".into(),
        ));
    }
    let length = notes.chars().count();
    if length > MAX_NOTES_CHARS {
        return Err(refuse(format!(
            "`notes` is {length} characters, over the {MAX_NOTES_CHARS}-character cap; \
shorten them"
        )));
    }
    Ok((notes, mode))
}

/// Index of the call's `ToolCalls` message after checking it's alone there.
///
/// `tool_round` is the durable sequence of the round's `ToolCalls` entry,
/// while a live message's `log_seq` counts log entries differently, so the
/// round is matched against the session's record of the round executing now
/// (which must hold this call), and the message is then found by call id,
/// newest first, the same way preflight finds it again. A call replayed
/// outside a live round (orphan repair after a restart) has no such record
/// and is refused rather than told compaction was scheduled.
fn locate_round(
    config: &GlobalConfig,
    tool_round: u64,
    tool_call_id: &str,
) -> Result<usize, ToolError> {
    let guard = config.read();
    let session = guard
        .session
        .as_ref()
        .ok_or_else(|| refuse("there's no session to compact".into()))?;
    if session.compressing() {
        return Err(refuse(
            "the session is already compacting; continue working".into(),
        ));
    }
    let in_round = session.executing_tool_round.as_ref().is_some_and(|round| {
        round.seq == tool_round && round.call_ids.iter().any(|id| id == tool_call_id)
    });
    if !in_round {
        return Err(refuse(format!(
            "this call ({tool_call_id}) isn't part of the session's current tool round \
({tool_round}); compaction can only be requested from a live round"
        )));
    }
    let index = tool_round_index(&session.messages, tool_call_id).ok_or_else(|| {
        refuse(format!(
            "couldn't find this call ({tool_call_id}) in the session's history"
        ))
    })?;
    let MessageContent::ToolCalls(calls) = &session.messages[index].content else {
        unreachable!("tool_round_index only returns ToolCalls messages");
    };
    if calls.tool_results.len() > 1 {
        return Err(refuse(format!(
            "{TOOL_NAME} must be the only tool call in its round, and this round made {} calls; \
call it again on its own once the other results are in",
            calls.tool_results.len()
        )));
    }
    Ok(index)
}

/// Refuse when the arguments this provider got differ from the recorded
/// call's. Tool middleware can rewrite a call's arguments before dispatch,
/// but the round keeps the call as the model sent it, and that kept call is
/// where the agent reads its notes after compaction. Compacting on notes
/// other than the kept ones would leave the agent with notes nobody checked.
/// Rewrites that leave `notes` and the effective `mode` alone still pass.
fn check_recorded_arguments(
    config: &GlobalConfig,
    index: usize,
    tool_call_id: &str,
    notes: &str,
    mode: AgentCompactMode,
) -> Result<(), ToolError> {
    let guard = config.read();
    let recorded = guard
        .session
        .as_ref()
        .and_then(|session| session.messages.get(index))
        .and_then(|message| match &message.content {
            MessageContent::ToolCalls(calls) => calls
                .tool_results
                .iter()
                .find(|result| result.call.id.as_deref() == Some(tool_call_id))
                .map(|result| parse_arguments(&result.call.arguments)),
            _ => None,
        });
    match recorded {
        Some(Ok((recorded_notes, recorded_mode)))
            if recorded_notes == notes && recorded_mode == mode =>
        {
            Ok(())
        }
        _ => Err(refuse(format!(
            "a tool middleware changed this call's `notes` or `mode` before it reached \
{TOOL_NAME}, but the session keeps the call as you sent it, so compacting would keep notes \
that weren't checked. Call {TOOL_NAME} again with notes the middleware leaves unchanged."
        ))),
    }
}

#[async_trait]
impl ToolProvider for SessionCompactProvider {
    fn name(&self) -> &str {
        "session_compact"
    }

    fn has_tool(&self, tool_name: &str) -> bool {
        tool_name == TOOL_NAME
    }

    async fn call_tool(
        &self,
        tool_name: &str,
        arguments: Value,
        abort: &AbortSignal,
    ) -> Result<ToolProviderOutput, ToolError> {
        self.call_tool_with_progress(
            tool_name,
            arguments,
            ToolCallOrigin::default(),
            abort,
            Arc::new(NoopToolProgress),
        )
        .await
    }

    async fn call_tool_with_progress(
        &self,
        _tool_name: &str,
        arguments: Value,
        origin: ToolCallOrigin<'_>,
        _abort: &AbortSignal,
        _progress: Arc<dyn ToolProgress>,
    ) -> Result<ToolProviderOutput, ToolError> {
        let (notes, mode) = parse_arguments(&arguments)?;
        let (Some(tool_call_id), Some(tool_round)) = (origin.tool_call_id, origin.tool_round)
        else {
            return Err(refuse(format!(
                "{TOOL_NAME} must be called by the model in a recorded tool round"
            )));
        };
        let protected_from = locate_round(&self.config, tool_round, tool_call_id)?;
        check_recorded_arguments(&self.config, protected_from, tool_call_id, &notes, mode)?;
        // Notes mode's summary is known now; summarize mode's isn't until the
        // compaction agent runs, so only the dropped messages count there.
        let notes_call_id = matches!(mode, AgentCompactMode::Notes).then_some(tool_call_id);
        check_worth_compacting(&self.config, protected_from, notes_call_id)?;
        let mut output = ToolProviderOutput::new(json!({
            "content": [{"type": "text", "text": SCHEDULED_TEXT}],
        }));
        output.agent_compact = Some(AgentCompactRequest {
            mode,
            tool_call_id: tool_call_id.to_string(),
        });
        Ok(output)
    }
}

#[path = "session_compact_tool_worth.rs"]
mod worth;
use worth::check_worth_compacting;

#[cfg(test)]
#[path = "session_compact_tool_tests.rs"]
mod tests;
