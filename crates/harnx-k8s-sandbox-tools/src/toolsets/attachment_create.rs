//! `create_attachment` for a file in a sandbox pod.
//!
//! A pod has neither NATS access nor the calling session, so the gateway reads
//! the file through the pod's private `read_bytes` tool and stores it itself.
//! Everything from the pod is untrusted: nothing is stored until the reply has
//! been checked in full.

use super::{recoverable, Gateway};
use crate::mcp::{McpCallError, McpCallErrorKind};
use harnx_blob_store::file_attachment::FileUpload;
use harnx_core::cid_url::SessionRef;
use harnx_core::execution_context::{ExecutionContextObservation, EXECUTION_CONTEXT_NAMESPACE};
use harnx_fs_tools::{
    created_attachment_result, decode_read_bytes_reply, CreateAttachmentParams, ResultStyle,
};
use harnx_toolset::{ToolInvocation, ToolInvocationContext, ToolInvokeError};
use rmcp::model::{CallToolResult, MetaObject};
use rmcp::service::ServiceError;
use rmcp::transport::streamable_http_client::StreamableHttpError;
use serde_json::{Map, Value};
use std::error::Error;
use tokio_util::sync::CancellationToken;

const UNSUPPORTED: &str = "sandbox fs server does not support read_bytes, so nothing was stored; update harnx-fs-tools in the sandbox image and start it with --sandbox-transport (HARNX_FS_SANDBOX_TRANSPORT=1)";

/// Enough for any path error. The reply limit on this connection is over
/// 100 MiB, too much to hand to a model.
const MAX_POD_ERROR_CHARS: usize = 2000;

/// Enough for paths, a branch and many remotes. It's kept in the session's
/// metadata, so a pod must not choose its size.
const MAX_EXECUTION_CONTEXT_BYTES: usize = 64 * 1024;

/// What to do with the file once the pod has sent it.
pub(super) struct PendingAttachment {
    session: SessionRef,
    path: String,
    mime_type: Option<String>,
    style: ResultStyle,
    wants_execution_context: bool,
    cancel: CancellationToken,
}

/// Turn a `create_attachment` call into the `read_bytes` call it needs,
/// checking everything that doesn't depend on the pod before one is woken.
pub(super) fn into_read(
    mut invocation: ToolInvocation,
) -> Result<(PendingAttachment, ToolInvocation), ToolInvokeError> {
    let session = caller_session(&invocation.context)?;
    let (params, args) = read_arguments(invocation.args)?;
    let pending = PendingAttachment {
        session,
        path: params.path,
        mime_type: params.mime_type,
        style: result_style(&invocation.context),
        wants_execution_context: invocation
            .context
            .capabilities
            .contains(EXECUTION_CONTEXT_NAMESPACE),
        cancel: invocation.cancel.clone(),
    };
    invocation.tool = "read_bytes".to_string();
    invocation.args = args;
    // The agent's reply is built here, so the pod's own reply has one shape.
    invocation
        .context
        .capabilities
        .retain(|capability| capability == EXECUTION_CONTEXT_NAMESPACE);
    Ok((pending, invocation))
}

fn result_style(context: &ToolInvocationContext) -> ResultStyle {
    if context.wants_structured_result() {
        ResultStyle::Script
    } else {
        ResultStyle::Model
    }
}

fn caller_session(context: &ToolInvocationContext) -> Result<SessionRef, ToolInvokeError> {
    let session = context.invoking_session.as_ref().ok_or_else(|| {
        recoverable(
            "create_attachment needs the caller's session identity, which this call doesn't carry.",
        )
    })?;
    SessionRef::new(session.agent.clone(), session.session_id.clone()).map_err(|error| {
        recoverable(format!(
            "create_attachment can't use the caller's session identity: {error:#}"
        ))
    })
}

/// The caller's parameters, and the pod arguments that keep only the sandbox
/// override and the path.
fn read_arguments(args: Value) -> Result<(CreateAttachmentParams, Value), ToolInvokeError> {
    let Value::Object(mut args) = args else {
        return Err(recoverable("tool arguments must be an object"));
    };
    let sandbox_id = args.remove("sandbox_id");
    let params: CreateAttachmentParams = serde_json::from_value(Value::Object(args))
        .map_err(|error| recoverable(format!("invalid create_attachment arguments: {error}")))?;
    let mut read = Map::from_iter([("path".to_string(), Value::String(params.path.clone()))]);
    read.extend(sandbox_id.map(|id| ("sandbox_id".to_string(), id)));
    Ok((params, Value::Object(read)))
}

/// Reading changes nothing in the pod and nothing has been stored yet, so a
/// dropped connection is safe to retry, unlike for the tools that are forwarded.
pub(super) fn remote_error(mut error: McpCallError) -> ToolInvokeError {
    if super::pod_lacks_tool(&error, "read_bytes") {
        return recoverable(UNSUPPORTED);
    }
    error.message = match transport_failure(&error) {
        Some(reason) => format!("call tool 'read_bytes' on sandbox: {reason}"),
        None => bounded(error.message.chars()),
    };
    if error.kind == McpCallErrorKind::TransportClosed {
        return recoverable(format!(
            "the sandbox fs server's connection closed before the file arrived, so nothing was stored: {error}"
        ));
    }
    super::remote_error(error)
}

/// Why the HTTP exchange failed, if that is what went wrong. RMCP's own text
/// can't be passed on: it quotes the start of a reply it can't parse, which here
/// may be the file.
// qual:allow(coupling, deh) reason: "RMCP's typed cause is the only way to tell its quoted replies from safe text"
fn transport_failure(error: &McpCallError) -> Option<String> {
    let ServiceError::TransportSend(cause) = error.source()?.downcast_ref()? else {
        return None;
    };
    let cause: Option<&StreamableHttpError<reqwest::Error>> = cause.error.downcast_ref();
    Some(match cause {
        Some(StreamableHttpError::UnexpectedServerResponse(text)) => http_status(text)
            .unwrap_or("the reply is not a valid MCP message")
            .to_string(),
        Some(
            safe @ (StreamableHttpError::Client(_)
            | StreamableHttpError::HttpStatus(_)
            | StreamableHttpError::ResponseBodyTooLarge { .. }
            | StreamableHttpError::UnexpectedEndOfStream
            | StreamableHttpError::SessionExpired
            | StreamableHttpError::SessionRecoveryTimeout),
        ) => safe.to_string(),
        _ => "the reply could not be read".to_string(),
    })
}

/// `HTTP 502` from RMCP's `HTTP 502 Bad Gateway: <body>`.
fn http_status(text: &str) -> Option<&str> {
    let status = text.get(.."HTTP 000".len())?;
    let code = status.strip_prefix("HTTP ")?;
    code.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then_some(status)
}

impl PendingAttachment {
    pub(super) async fn store(
        self,
        gateway: &Gateway,
        reply: Value,
    ) -> Result<Value, ToolInvokeError> {
        let wants_context = self.wants_execution_context;
        let (execution_context, bytes) =
            tokio::task::spawn_blocking(move || open_reply(reply, wants_context))
                .await
                .map_err(super::fatal)??;
        if self.cancel.is_cancelled() {
            return Err(ToolInvokeError::Fatal("tool call cancelled".into()));
        }
        let upload = FileUpload {
            path: self.path.into(),
            mime_type: self.mime_type,
            bytes,
        };
        let stored = gateway
            .attachments
            .store(&self.session, upload)
            .await
            .map_err(recoverable)?;
        let mut result = created_attachment_result(&stored, self.style);
        carry_execution_context(&mut result, execution_context);
        serde_json::to_value(result).map_err(super::fatal)
    }
}

/// Where the file is, as the pod reported it, and its bytes. The location is
/// left out unless the caller wants it.
fn open_reply(
    mut reply: Value,
    wants_context: bool,
) -> Result<(Option<Value>, Vec<u8>), ToolInvokeError> {
    if reply["isError"] == Value::Bool(true) {
        return Err(recoverable(pod_error_text(&reply)));
    }
    let structured = reply.get_mut("structuredContent").map(Value::take);
    let bytes = decode_read_bytes_reply(structured).map_err(|error| {
        recoverable(format!(
            "the sandbox fs server sent an unusable read_bytes reply, so nothing was stored: {error}"
        ))
    })?;
    if !wants_context {
        return Ok((None, bytes));
    }
    let execution_context = reply
        .pointer_mut(&format!("/_meta/{EXECUTION_CONTEXT_NAMESPACE}"))
        .map(Value::take)
        .and_then(checked_execution_context);
    Ok((execution_context, bytes))
}

/// The pod's observation, or `None` if it isn't one. The toolset server that
/// sends the agent's reply adds the provenance, so the pod's own is dropped.
fn checked_execution_context(raw: Value) -> Option<Value> {
    let observation = serde_json::from_value::<ExecutionContextObservation>(raw)
        .ok()
        .map(|observation| ExecutionContextObservation {
            provenance: None,
            ..observation
        })
        .and_then(|observation| serde_json::to_value(observation).ok())
        .filter(|observation| observation.to_string().len() <= MAX_EXECUTION_CONTEXT_BYTES);
    if observation.is_none() {
        log::warn!("dropped an unusable execution context from a sandbox read_bytes reply");
    }
    observation
}

fn bounded(text: impl Iterator<Item = char>) -> String {
    text.take(MAX_POD_ERROR_CHARS).collect()
}

fn pod_error_text(reply: &Value) -> String {
    let blocks = reply["content"].as_array().into_iter().flatten();
    let text = bounded(
        blocks
            .filter_map(|block| block["text"].as_str())
            .flat_map(|text| text.chars().chain(['\n'])),
    );
    match text.trim() {
        "" => "the sandbox fs server failed to read the file without saying why".to_string(),
        text => text.to_string(),
    }
}

fn carry_execution_context(result: &mut CallToolResult, execution_context: Option<Value>) {
    if let Some(context) = execution_context {
        result
            .meta
            .get_or_insert_with(MetaObject::new)
            .0
            .insert(EXECUTION_CONTEXT_NAMESPACE.to_string(), context);
    }
}
