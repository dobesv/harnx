pub(crate) mod model_list;
mod strict_read;
use crate::script_result::{empty_read_result, script_read_result, ReadSelection, ResultStyle};
use crate::script_search::{
    path_prefix, script_find, script_grep, script_ls, strip_search_root, without_verbatim_prefix,
    GrepCut, LsListing,
};
use crate::summary::{
    apply_search_notices, find_summary, ls_summary, render_read_result, search_summary,
    SearchTruncation,
};

use harnx_core::execution_context::{
    ExecutionContextObservation, ToolObservationProvenance, EXECUTION_CONTEXT_NAMESPACE,
};
use harnx_core::safety::{
    format_size, is_binary_content, sanitize_output_text, truncate_line, DEFAULT_FIND_LIMIT,
    DEFAULT_GREP_LIMIT, DEFAULT_LS_LIMIT, DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES,
    GREP_MAX_LINE_LENGTH, LS_SCAN_HARD_LIMIT, READ_MAX_FILE_BYTES, SEARCH_FILE_MAX_BYTES,
    WRITE_MAX_BYTES,
};
use harnx_git_history::{DiffLevel, HistoryManager, RollbackPreflightError};
use harnx_tool_allow::{validate_path, validate_write_path, ResolvedAllowlist};
use harnx_toolset_server::schema::object_schema_with_desc;

use fancy_regex::Regex;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    Implementation, ListToolsResult, MetaObject, PaginatedRequestParams, Role, ServerCapabilities,
    ServerConfig, Tool, ToolAnnotations,
};
use rmcp::schemars::{generate::SchemaGenerator, JsonSchema, Schema};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::ServerHandler;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{Mutex as AsyncMutex, RwLock};

#[cfg(test)]
mod allowlist_tests;
mod attachment;
pub use attachment::created_attachment_result;
pub(crate) use attachment::{Staging, LOCAL_STAGING, SANDBOX_STAGING};
mod handler;
mod handlers;
mod mutation_result;
mod overflow;
mod params;
mod ranked;
mod ranking;
mod regular_file;
mod sandbox_transport;
mod search_input;
mod structural_read;
pub(crate) use handlers::ROLLBACK_FILE_DESCRIPTION;
pub use sandbox_transport::{
    decode_read_bytes_reply, SANDBOX_HTTP_MAX_BODY_BYTES, SANDBOX_PAYLOAD_TRACE_TARGETS,
};
pub(crate) use sandbox_transport::{
    location_args, READ_BYTES_DESCRIPTION, WRITE_BYTES_DESCRIPTION,
};
#[cfg(test)]
pub(crate) mod tests;
mod walk;
mod write;
mod write_params;

pub use params::*;
pub(crate) use walk::*;
pub use write_params::*;

use crate::tool_templates;

#[derive(Clone)]
pub struct FsServer {
    allowlist: Arc<ResolvedAllowlist>,
    attachment_resolver: Option<Arc<dyn crate::AttachmentResolver>>,
    attachment_store: Option<harnx_blob_store::FileAttachmentStore>,
    /// The session a dispatch runs for. Only the per-call clone that
    /// `with_invoking_session` makes has one.
    invoking_session: Option<Result<harnx_core::cid_url::SessionRef, String>>,
    sandbox_transport: bool,
    history: Arc<HistoryManager>,
    repo_locks: Arc<Mutex<HashMap<PathBuf, Weak<RwLock<()>>>>>,
    file_locks: Arc<Mutex<HashMap<PathBuf, Weak<AsyncMutex<()>>>>>,
    structure_cache: Arc<Mutex<crate::structure::IndexCache>>,
}

/// Build a `_meta` block with only the call template. We deliberately
/// omit `result_template` so the MCP client falls back to its generic
/// audience-aware renderer (`extract_user_display_text`), which surfaces
/// every user-audience and unaudienced content block. That includes the
/// history diff that mutating tools append after the summary.
fn make_tool_meta(call_template: &str) -> MetaObject {
    MetaObject(
        json!({ "call_template": call_template })
            .as_object()
            .unwrap()
            .clone(),
    )
}

fn parse_arguments<T: DeserializeOwned>(
    arguments: Option<Map<String, Value>>,
) -> Result<T, ErrorData> {
    serde_json::from_value(Value::Object(arguments.unwrap_or_default()))
        .map_err(|err| ErrorData::invalid_params(format!("invalid tool arguments: {err}"), None))
}

fn tool_error(msg: impl Into<String>) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::error(vec![ContentBlock::text(msg.into())]))
}

fn invalid_params(msg: impl Into<Cow<'static, str>>) -> ErrorData {
    ErrorData::invalid_params(msg, None)
}

fn internal_error(msg: impl Into<Cow<'static, str>>) -> ErrorData {
    ErrorData::internal_error(msg, None)
}

fn default_search_path(allowlist: &ResolvedAllowlist) -> Result<PathBuf, ErrorData> {
    let current_dir = std::env::current_dir().ok();
    allowlist
        .default_read_directory(current_dir.as_deref())
        .ok_or_else(|| {
            invalid_params(
                "No readable directories configured; provide an allowlist directory or search path",
            )
        })
}

fn request_wants_execution_context(request: &CallToolRequestParams) -> bool {
    request
        .meta
        .as_ref()
        .and_then(|meta| meta.0 .0.get(EXECUTION_CONTEXT_NAMESPACE))
        .is_some()
}

fn finalize_direct_mcp_context(
    mut result: CallToolResult,
    enabled: bool,
    tool_name: &str,
    call_id: String,
) -> CallToolResult {
    let raw = result
        .meta
        .as_mut()
        .and_then(|meta| meta.0.remove(EXECUTION_CONTEXT_NAMESPACE));
    if result.meta.as_ref().is_some_and(|meta| meta.0.is_empty()) {
        result.meta = None;
    }
    if !enabled {
        return result;
    }
    let Some(raw) = raw else {
        return result;
    };
    let Ok(mut observation) = serde_json::from_value::<ExecutionContextObservation>(raw) else {
        log::warn!("stripping malformed filesystem execution-context metadata");
        return result;
    };
    observation.provenance = Some(ToolObservationProvenance::new(
        "mcp",
        "harnx-fs-tools",
        tool_name,
        call_id,
    ));
    result.meta.get_or_insert_with(MetaObject::new).0.insert(
        EXECUTION_CONTEXT_NAMESPACE.to_string(),
        serde_json::to_value(observation).expect("execution context serializes"),
    );
    result
}
