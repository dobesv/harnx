//! The `ToolProvider` half of the session-history tool: its declaration and
//! the provider that reads the active session's NATS log at call time. The
//! request itself is parsed and fitted in the sibling `read` module.

use super::body::{replay_round, RoundCheck};
use super::budget::ContextHeadroom;
use super::read::HistoryRead;
use super::TOOL_NAME;
use crate::nats_worker::session_read::{self, LoadedWindow, ResolvedRead};
use crate::{config::GlobalConfig, ScriptShape};
use async_trait::async_trait;
use harnx_core::abort::AbortSignal;
use harnx_core::tool::{
    JsonSchema, NoopToolProgress, ToolCallOrigin, ToolDeclaration, ToolError, ToolProgress,
    ToolProvider, ToolProviderOutput,
};
use serde_json::{json, Value};
use std::sync::Arc;

const DESCRIPTION: &str = "Read this session's own history log, including detail dropped by \
compaction. Filter by entry index range, types, tool name or a text regex, or pass call_id to read \
one earlier tool call or its result on its own; jaq can reshape the page's events. The result is \
bounded: one page {events: [{index, type, text, complete}], truncated, next_index, omitted_ranges, \
...} that fits max_output_bytes (default 32768) as returned, where text is the entry as YAML and a \
long entry is cut to its first and last lines. Near the session's compaction threshold a read is \
held to max(4096, 25% of the room left) bytes, and the page's budget field {requested, applied, \
reason} says so; narrow such reads rather than raising max_output_bytes. When truncated is true, \
continue with index_min set to next_index. To read \
text an entry left out, pass entry_index and byte_offset from an omitted_ranges item (its \
entry_index and start) or from continuation, with the same call_id if the page was read with one. \
For discovery, add view=outline: chronological rows identify entries, roles and compaction \
boundaries without returning their bodies. Read one with its session-bound select ID. Add \
content_pointer to address an exact JSON field in that projected entry (string = original text, \
other value = serialized JSON), then view=outline for structural discovery or section for an \
original section/symbol/data block. Keep call_id unchanged. Navigation rejects jaq/head/tail \
controls and fits the whole model/script response to max_output_bytes. Navigation byte_offset \
addresses the selected entry, field or section; follow the returned continuation arguments. \
To search inside one earlier result, pass its call_id with view=body: the reply is that result's \
text, not YAML, e.g. {\"call_id\": \"c1\", \"view\": \"body\", \"grep\": \"error|warn\", \"context\": 2} \
returns matching lines as `n: text` with context lines as `n- text`, and offset/limit read body \
lines (n: text). A line over the budget continues by byte_offset/byte_limit. The reply ends with \
the exact arguments to continue with; send them unchanged.";

// qual:api — re-exported as crate::session_history::tool_declaration for callers building the tool's declaration (tests and the tool wiring).
/// Build the tool declaration (name, description, JSON-schema parameters).
pub fn tool_declaration() -> ToolDeclaration {
    ToolDeclaration {
        // Consecutive history reads fold into one row whatever they read.
        coalesce: Some(harnx_core::tool::CoalesceRule::new(Vec::<String>::new())),
        prompt: None,
        name: TOOL_NAME.to_string(),
        description: DESCRIPTION.to_string(),
        parameters: JsonSchema::new(parameters_schema()),
        mcp_tool_name: None,
        mcp_server_name: None,
        call_template: None,
        result_template: None,
        idempotent_hint: None,
        read_only_hint: None,
        kind: None,
    }
}

/// The reader's own properties, flat, plus the two this tool adds. Scalars
/// and arrays of scalars only, so the schema has a strict-mode form and every
/// parameter is a plain flag in a script.
fn parameters_schema() -> Value {
    let mut properties = session_read::read_properties();
    properties.insert(
        "call_id".to_string(),
        json!({
            "type": "string",
            "description": "Keep only the tool_calls and tool_results entries that reference \
this tool call id, each reduced to that one call or result. Pass index_min as well when you know \
where the call is. With entry_index and byte_offset, the offset refers to the reduced entry's text. \
With view=body, the reply is the earliest result logged under this id at or after index_min, and its \
header names that entry; if a later call reused the id, pass an index_min past that entry."
        }),
    );
    properties.insert(
        "jaq".to_string(),
        json!({
            "type": "string",
            "description": "jq/jaq expression applied to the page's events array; its output \
replaces events. An invalid expression is an error, and so is output that takes the result over \
max_output_bytes. Cannot be combined with entry_index and byte_offset."
        }),
    );
    properties.extend(super::navigation::properties());
    properties.extend(super::body::properties());
    // The schema keeps the reader's 1-500 bound: one JSON schema can't vary a
    // maximum by view, and advertising the body's larger cap would invite
    // event reads the reader rejects. The body range is checked in body::args.
    properties["limit"]["description"] = json!(format!("Maximum number of matched events per page, 1-{}, default 100. With view=body, the number of body lines to read or search instead (default all that fit); the body view also accepts up to {} lines.", session_read::MAX_READ_LIMIT, super::body::MAX_BODY_LIMIT));
    properties["entry_index"]["description"] = json!("Without select, choose one durable entry: pair with byte_offset for legacy canonical-YAML continuation, or with view=outline alone to discover that entry. Cannot combine filters or index ranges.");
    properties["max_output_bytes"]["description"] = json!(format!("Serialized budget of the whole response as returned, metadata included. Default {}. Near this session's compaction threshold the read is also held to max({}, {}% of the room left) bytes, reported in the response's budget field.", super::budget::HISTORY_DEFAULT_MAX_OUTPUT_BYTES, super::budget::HEADROOM_FLOOR_BYTES, super::budget::HEADROOM_SHARE_PERCENT));
    properties["byte_offset"]["description"] = json!("Zero-based UTF-8 byte offset. With entry_index, addresses canonical YAML (after call_id projection). With select, addresses only the selected entry, content_pointer value or section. With view=body, a position in the result body. Follow returned continuation arguments; cannot combine view=outline.");
    json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false
    })
}

/// `ToolProvider` for the session-history tool. Resolves the active session's
/// NATS log from the captured config at call time (own session only).
pub struct SessionHistoryProvider {
    config: GlobalConfig,
}

impl SessionHistoryProvider {
    pub fn new(config: GlobalConfig) -> Self {
        Self { config }
    }

    pub(crate) fn script_shape() -> ScriptShape {
        // No field list: a jaq projection can put any JSON value in `events`,
        // and a continuation returns one entry's text instead of a page.
        ScriptShape {
            output: Some(harnx_toolset::ScriptOutput {
                summary: Some(
                    "JSON object: one bounded page of matching entries, with events (index, \
                     type, text, complete), truncated, next_index and omitted_ranges. --jaq \
                     replaces events with its output. With --entry-index and --byte-offset, \
                     one entry's text and where to continue. --view outline discovers entry \
                     IDs; --select reads one. --content-pointer explicitly chooses embedded \
                     text/JSON, then --view outline or --section navigates its structure. A \
                     budget field {requested, applied, reason} appears when the read was held \
                     below max_output_bytes to leave room before compaction. With --view body \
                     and --call-id: {status: \"found\", call_id, tool, entry_index, \
                     total_lines, total_bytes, mode (lines|grep|bytes), rows [{n, kind \
                     (line|match|context), text}], breaks_before (grep: lines starting a new \
                     block), matches and context_truncated (grep), text, byte_offset, byte_end \
                     and start_line (bytes), truncated, next}; next is the complete arguments of \
                     the following page, or null at the end. A scan that stopped before \
                     reaching the result returns {status: \"scanning\", call_id, \
                     scanned_through, call_seen_at, next}: call again with next."
                        .to_string(),
                ),
                ..Default::default()
            }),
            output_schema: None,
        }
    }

    /// Bind `request` to the active session: hold it to that session's room
    /// before compaction, pair id-less results by its replay rule, and name
    /// its log. All three come from one read of the config, so a session
    /// switch mid-call can't mix one session's clamp or rule with another's
    /// log. Measuring the session serializes its live history under the
    /// lock, so a budget at or under the clamp's floor, which it can't lower,
    /// skips that.
    fn bind_active_session(&self, request: &mut HistoryRead) -> Result<ActiveLog, ToolError> {
        let guard = self.config.read();
        let session = guard
            .session
            .as_ref()
            .ok_or_else(|| ToolError::Recoverable(anyhow::anyhow!("no active session")))?;
        if request.headroom_can_lower_budget() {
            request.limit_to_headroom(Some(ContextHeadroom::of_session(
                session,
                guard.default_compress_threshold(),
            )));
        }
        // Replay skips system messages when it pairs tool results in a
        // session with agent instructions.
        request.set_agent_instructions(!session.agent_instructions.is_empty());
        let cluster = guard
            .remote_agent
            .as_ref()
            .map(|(_, cluster)| cluster.clone())
            .unwrap_or_else(|| guard.default_cluster_key().to_string());
        Ok(ActiveLog {
            config: guard.clone(),
            name: session.storage_key(),
            cluster,
        })
    }

    /// Load only the part of the active session's log the request addresses:
    /// one physically capped scan, or the single entry a continuation names,
    /// plus the replay that checks a body read's `open_round` when given.
    async fn load_window(
        active: ActiveLog,
        read: &ResolvedRead,
        round: Option<RoundCheck>,
        abort: &AbortSignal,
    ) -> Result<(String, LoadedWindow, Option<RoundCheck>), ToolError> {
        let ActiveLog {
            config,
            name,
            cluster,
        } = active;
        let operation = async {
            let jetstream = config.nats_jetstream(&cluster).await?;
            let log = crate::nats_session_log::NatsSessionLog::new(jetstream, name.clone());
            let window = session_read::load_read_window(&log, read)
                .await
                .map_err(|message| anyhow::anyhow!(message))?;
            let round = match round {
                Some(check) => Some(
                    replay_round(check, |from, through| {
                        log.load_window_async(Some(from), Some(through))
                    })
                    .await?,
                ),
                None => None,
            };
            Ok::<_, anyhow::Error>((json!([cluster, name]).to_string(), window, round))
        };
        tokio::select! {
            _ = harnx_core::abort::wait_abort_signal(abort) => {
                Err(ToolError::Recoverable(anyhow::anyhow!("session history request aborted")))
            }
            result = tokio::time::timeout(std::time::Duration::from_secs(30), operation) => {
                result
                    .map_err(|_| ToolError::Recoverable(anyhow::anyhow!("session history request timed out")))?
                    .map_err(ToolError::Recoverable)
            }
        }
    }
}

/// The log of the session a request was bound to, and the config to reach
/// its cluster.
struct ActiveLog {
    config: crate::config::Config,
    name: String,
    cluster: String,
}

fn recoverable(message: String) -> ToolError {
    ToolError::Recoverable(anyhow::anyhow!(message))
}

#[async_trait]
impl ToolProvider for SessionHistoryProvider {
    fn name(&self) -> &str {
        "session_history"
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
        abort: &AbortSignal,
        _progress: Arc<dyn ToolProgress>,
    ) -> Result<ToolProviderOutput, ToolError> {
        let mut request = HistoryRead::parse(arguments).map_err(recoverable)?;
        let active = self.bind_active_session(&mut request)?;
        let (session, window, round) =
            Self::load_window(active, request.resolved(), request.round_check(), abort).await?;
        request.confirm_open_round(round).map_err(recoverable)?;
        let page = tokio::select! {
            _ = harnx_core::abort::wait_abort_signal(abort) => return Err(recoverable("session history request aborted".into())),
            result = request.respond(window, &session, origin.structured_result) => result.map_err(recoverable)?,
        };
        Ok(page)
    }
}

#[cfg(test)]
mod tests;
