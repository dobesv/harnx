//! The `ToolProvider` half of the session-history tool: its declaration and
//! the provider that reads the active session's NATS log at call time. The
//! request itself is parsed and fitted in the sibling `read` module.

use super::read::HistoryRead;
use super::TOOL_NAME;
use crate::nats_worker::session_read::{self, LoadedWindow, ResolvedRead};
use crate::{config::GlobalConfig, tool::session_json_output, ScriptShape};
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
...} that fits max_output_bytes, where text is the entry as YAML and a long entry is cut to its \
first and last lines. When truncated is true, continue with index_min set to next_index. To read \
text an entry left out, pass entry_index and byte_offset from an omitted_ranges item (its \
entry_index and start) or from continuation, with the same call_id if the page was read with one. \
For discovery, add view=outline: chronological rows identify entries, roles and compaction \
boundaries without returning their bodies. Read one with its session-bound select ID. Add \
content_pointer to address an exact JSON field in that projected entry (string = original text, \
other value = serialized JSON), then view=outline for structural discovery or section for an \
original section/symbol/data block. Keep call_id unchanged. Navigation rejects jaq/head/tail \
controls and fits the whole model/script response to max_output_bytes. Navigation byte_offset \
addresses the selected entry, field or section; follow the returned continuation arguments. \
Use view=result with call_id for plain result bodies and offset/limit in original lines. \
Add grep and context to search within bodies; without call_id search across results in the \
bounded index range. Results group by entry and call, one result per page. Long matching lines \
return a byte-addressed excerpt around the first match; read_arguments recovers the full line. \
Follow continuation unchanged, including empty scan pages.";

// qual:api — re-exported as crate::session_history::tool_declaration for callers building the tool's declaration (tests and the tool wiring).
/// Build the tool declaration (name, description, JSON-schema parameters).
pub fn tool_declaration() -> ToolDeclaration {
    ToolDeclaration {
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

/// The reader's flat properties plus this tool's body/navigation controls. Scalars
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
where the call is. With entry_index and byte_offset, the offset refers to the reduced entry's text."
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
    properties.extend(super::result::properties());
    properties["view"]["enum"] = json!(["content", "outline", "result"]);
    properties["view"]["description"] = json!("content keeps legacy YAML entry reads; outline discovers entries or explicit embedded structure; result reads tool bodies as original lines (text blocks joined, non-text as pretty JSON), with optional grep/context. Result reads return one tool result per page, preserving call identity and continuations.");
    properties["offset"]["description"] = json!("One-based original source line in view=result (or with grep); implies result view without select. With select and content_pointer, one-based structural outline row in view=outline.");
    properties["limit"]["description"] = json!("Maximum original lines per result page (view=result), or entries/outline rows in other views; 1 to 500. Byte budgets may reduce the page; follow continuation.");
    properties["entry_index"]["description"] = json!("Without select, choose one durable entry: pair with byte_offset for legacy canonical-YAML continuation, or with view=outline alone to discover that entry. Cannot combine filters or index ranges.");
    properties["byte_offset"]["description"] = json!("Zero-based UTF-8 byte offset. With entry_index, addresses canonical YAML (after call_id projection). With select, addresses only the selected entry, content_pointer value or section. Follow returned continuation arguments; cannot combine view=outline.");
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
                     text/JSON, then --view outline or --section navigates its structure."
                        .to_string(),
                ),
                ..Default::default()
            }),
            output_schema: None,
        }
    }

    /// Load only the part of the active session's log the request addresses:
    /// one physically capped scan, or the single entry a continuation names.
    async fn load_window(
        &self,
        read: &ResolvedRead,
        abort: &AbortSignal,
    ) -> Result<(String, LoadedWindow), ToolError> {
        let (config, name, cluster) = {
            let guard = self.config.read();
            let session = guard
                .session
                .as_ref()
                .ok_or_else(|| ToolError::Recoverable(anyhow::anyhow!("no active session")))?;
            let cluster = guard
                .remote_agent
                .as_ref()
                .map(|(_, cluster)| cluster.clone())
                .unwrap_or_else(|| guard.default_cluster_key().to_string());
            (guard.clone(), session.storage_key(), cluster)
        };
        let operation = async {
            let jetstream = config.nats_jetstream(&cluster).await?;
            let log = crate::nats_session_log::NatsSessionLog::new(jetstream, name.clone());
            let window = session_read::load_read_window(&log, read)
                .await
                .map_err(|message| anyhow::anyhow!(message))?;
            Ok::<_, anyhow::Error>((json!([cluster, name]).to_string(), window))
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
        let request = HistoryRead::parse(arguments).map_err(recoverable)?;
        let (session, window) = self.load_window(request.resolved(), abort).await?;
        let page = tokio::select! {
            _ = harnx_core::abort::wait_abort_signal(abort) => return Err(recoverable("session history request aborted".into())),
            result = request.render(window, &session, origin.structured_result) => result.map_err(recoverable)?,
        };
        Ok(session_json_output(page, origin.structured_result))
    }
}

#[cfg(test)]
mod tests;
