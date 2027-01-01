//! Attachment toolset implementation.

use async_trait::async_trait;
use harnx_blob_store::{create_or_open_attachments_bucket, touch_activity};
use harnx_nats_common::connect::NatsConnection;
use harnx_nats_common::lazy_connection::LazyNatsConnection;
use harnx_toolset::{ToolInvocation, ToolInvokeError, ToolProgressKind, ToolSpec, Toolset};

use crate::handlers::{
    attachment_create, attachment_read, AttachmentCreateParams, AttachmentReadParams,
};
use crate::script_result::ResultStyle;

const ATTACHMENT_READ_DESCRIPTION: &str = "Read an attachment or plan by its cid: URL.

Returns image content as image blocks, text and rendered plans as truncated
text, and errors for non-displayable binary content.

For supported text use view=outline to discover sections, symbols or JSON/YAML
paths, then select an outline ID or qualified path to read original source.
MIME metadata identifies Markdown, Rust, TypeScript/TSX, Python, JSON, YAML or
NDJSON. text/plain content is checked for JSON, NDJSON, YAML, Markdown and
mixed (prose with JSON values starting on their own lines); pass language when
that guess is wrong (CID storage has no filenames). Markdown json, yaml and
ndjson code fences are outlined too: select code[N]#/pointer, e.g.
code[2]#/items/0. Rendered plans are Markdown. max_depth limits outline
nesting; offset/limit page outline rows or lines relative to selected source.
max_output_bytes caps structural output at 120 KiB. Structural input is bounded to 4 MiB UTF-8 without NUL bytes.
Selection byte_offset is relative to selected source: repeat select and language
to continue. Without select, byte_offset keeps its absolute attachment meaning.
Structural reads reject grep/head_lines/tail_lines/byte_limit; select also rejects
view=outline/max_depth. IDs become stale when resolved content changes.

Two ordinary content paging modes are available - line-based (default) or byte-based:

**Line-based paging** (default):
- head_lines: return only the first N lines
- tail_lines: return only the last N lines (combined with head_lines shows both ends)
- offset: start reading at this line (1-indexed)
- limit: maximum number of lines
- max_output_bytes: maximum output size in bytes
- grep: filter lines by regex pattern before truncation

**Byte-based paging** (alternative to line selectors):
- byte_offset: zero-based byte position to start reading
- byte_limit: maximum number of bytes to return

Cannot combine line selectors with byte selectors.

Note: Whole object is downloaded into memory before paging is applied.
Streaming is not supported; large attachments consume memory proportional
to their size. For text larger than 5 MiB, use byte_offset/byte_limit to
read in bounded pages. Binary content that is not a supported image type
will return an error.
";

const ATTACHMENT_CREATE_DESCRIPTION: &str =
    "Create an attachment in the NATS object store from content passed in the call.

To attach a file on disk, use the filesystem server's create_attachment tool
(usually named fs_create_attachment) if you have it. It takes a path, so the
file's bytes don't have to fit in the request.

Returns the cid: URL for the created attachment. Optional encoding is 'utf-8'
(default, text MIME types only) or 'base64' (strict base64 input, any MIME type).
Text MIME types require UTF-8 decoded content, including in base64 mode.
The handler allows up to 5 MiB decoded, but the complete JSON request must fit
NATS max_payload (default 1 MiB). Base64 uses 4*ceil(decoded_bytes/3) bytes;
with the default broker, binary content must be smaller than 768 KiB, minus
request/header overhead (script mode also reserves 1 KiB). Requests are not
chunked; larger attachments need a higher broker limit.

Requires caller session identity; returns an error when invoked via
MCP stdio/HTTP bridges that do not provide session context.
";

/// Attachment toolset for reading and creating NATS-backed blobs.
/// Clones share one NATS connection: the tool server's hosting client in NATS
/// mode, otherwise one opened by the first call.
#[derive(Clone)]
pub struct AttachmentToolset {
    connection: LazyNatsConnection,
}

impl AttachmentToolset {
    /// Create a new attachment toolset.
    pub fn new() -> Self {
        Self {
            connection: LazyNatsConnection::from_env(),
        }
    }

    /// Create with a custom NATS URL (for testing).
    pub fn with_nats_url(url: impl Into<String>) -> Self {
        Self {
            connection: LazyNatsConnection::with_url(url),
        }
    }

    /// Reuse an open connection, such as the tool server's hosting client,
    /// instead of opening one on the first call.
    pub fn with_client(client: async_nats::Client, replicas: usize) -> Self {
        Self {
            connection: LazyNatsConnection::connected(NatsConnection { client, replicas }),
        }
    }
}

impl Default for AttachmentToolset {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Toolset for AttachmentToolset {
    fn name(&self) -> &str {
        "attachments"
    }

    fn default_mcp_http_port(&self) -> u16 {
        3007
    }

    fn tools(&self) -> Vec<ToolSpec> {
        vec![
            crate::script_schema::read_tool(ToolSpec {
                name: "attachment_read".to_string(),
                description: ATTACHMENT_READ_DESCRIPTION.to_string(),
                input_schema: attachment_read_schema(),
                cancellation_guarantee: harnx_toolset::CancellationGuarantee::HardOnDrop,
                idempotent_hint: true,
                read_only_hint: true,
                timeout_secs: None,
                meta: None,
            })
            .with_kind(ToolProgressKind::Read),
            crate::script_schema::create_tool(ToolSpec {
                name: "attachment_create".to_string(),
                description: ATTACHMENT_CREATE_DESCRIPTION.to_string(),
                input_schema: attachment_create_schema(),
                cancellation_guarantee: harnx_toolset::CancellationGuarantee::HardOnDrop,
                idempotent_hint: false,
                read_only_hint: false,
                timeout_secs: None,
                meta: None,
            })
            .with_kind(ToolProgressKind::Edit),
        ]
    }

    async fn invoke(
        &self,
        tool: &str,
        args: serde_json::Value,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        self.invoke_with_context(ToolInvocation {
            tool: tool.to_string(),
            args,
            context: harnx_toolset::ToolInvocationContext::default(),
            cancel,
        })
        .await
    }

    async fn invoke_with_context(
        &self,
        invocation: ToolInvocation,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        let connection = self
            .connection
            .get()
            .await
            .map_err(|e| ToolInvokeError::Recoverable(e.to_string()))?;
        let jetstream = async_nats::jetstream::new(connection.client.clone());

        invoke_with_context_tool(invocation, &jetstream, connection.replicas).await
    }
}

async fn touch_for_session(
    js: &async_nats::jetstream::Context,
    session: Option<&harnx_toolset::SessionRef>,
) {
    if let Some(session) = session {
        let owner = harnx_core::session_identity::session_key(
            session.agent.as_deref(),
            &session.session_id,
        );
        let _ = touch_activity(js, &owner).await;
    }
}

/// A script's inner call asks for a structured result; a model round gets
/// the original text blocks.
fn requested_style(context: &harnx_toolset::ToolInvocationContext) -> ResultStyle {
    if context.wants_structured_result() {
        ResultStyle::Script
    } else {
        ResultStyle::Model
    }
}

async fn invoke_with_context_tool(
    invocation: ToolInvocation,
    jetstream: &async_nats::jetstream::Context,
    replicas: usize,
) -> Result<serde_json::Value, ToolInvokeError> {
    let style = requested_style(&invocation.context);
    match invocation.tool.as_str() {
        "attachment_read" => {
            let params: AttachmentReadParams = serde_json::from_value(invocation.args)
                .map_err(|e| ToolInvokeError::Recoverable(format!("invalid parameters: {}", e)))?;
            let result = attachment_read(jetstream, params, style)
                .await
                .map_err(|e| ToolInvokeError::Recoverable(e.to_string()))?;
            serde_json::to_value(result).map_err(|e| ToolInvokeError::Recoverable(e.to_string()))
        }
        "attachment_create" => {
            let params: AttachmentCreateParams = serde_json::from_value(invocation.args)
                .map_err(|e| ToolInvokeError::Recoverable(format!("invalid parameters: {}", e)))?;
            // Opened per create on purpose, unlike the plans store: it
            // recreates a bucket that was deleted while the server ran.
            let store = create_or_open_attachments_bucket(jetstream, replicas)
                .await
                .map_err(|e| ToolInvokeError::Recoverable(format!("{e:#}")))?;
            let caller_session = invocation.context.invoking_session.as_ref();
            let result = attachment_create(&store, caller_session, params, style)
                .await
                .map_err(|e| ToolInvokeError::Recoverable(e.to_string()))?;
            touch_for_session(jetstream, caller_session).await;
            serde_json::to_value(result).map_err(|e| ToolInvokeError::Recoverable(e.to_string()))
        }
        _ => Err(ToolInvokeError::Recoverable(format!(
            "unknown attachment tool: {}",
            invocation.tool
        ))),
    }
}

fn attachment_read_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "url": {
                "type": "string",
                "description": "The cid: URL to read"
            },
            "view": { "type": "string", "enum": ["content", "outline"],
                "description": "Content (default) or structural outline of supported text" },
            "select": { "type": "string",
                "description": "Outline ID, section/symbol path, or JSON Pointer. YAML paths start /0 for the first document. Returns original source; cannot combine view=outline or max_depth." },
            "language": { "type": "string", "enum": ["markdown", "rust", "typescript", "tsx", "python", "json", "yaml", "ndjson", "mixed"],
                "description": "Parser hint for structural reads or automatic overflow when MIME metadata is insufficient (mixed: prose with JSON values starting on their own lines); repeat on selection/continuation" },
            "max_depth": { "type": "integer", "minimum": 1,
                "description": "Maximum nesting depth of outline entries" },
            "on_overflow": harnx_structure::overflow::schema(),
            "offset": { "type": "integer", "minimum": 1,
                "description": "Start reading at this line number, or outline row (1-indexed); relative to selection with select" },
            "limit": { "type": "integer",
                "description": "Maximum number of lines to return from offset" },
            "head_lines": {
                "type": "integer",
                "description": "Return only the first N lines"
            },
            "tail_lines": {
                "type": "integer",
                "description": "Return only the last N lines"
            },
            "max_output_bytes": {
                "type": "integer",
                "description": "Maximum output bytes"
            },
            "grep": {
                "type": "string",
                "description": "Filter lines by regex pattern"
            },
            "byte_offset": {
                "type": "integer",
                "minimum": 0,
                "description": "Zero-based absolute attachment byte offset for ordinary reads, relative to selected source with select. Cannot combine with line selectors. Must be a UTF-8 boundary."
            },
            "byte_limit": {
                "type": "integer",
                "minimum": 1,
                "description": "Maximum bytes to return from byte_offset. Defaults to 128 KiB when byte_offset is provided without byte_limit."
            }
        },
        "required": ["url"]
    })
}

fn attachment_create_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "content": {
                "type": "string",
                "description": "Content to store: text for utf-8, strict standard base64 for base64 encoding"
            },
            "mime_type": {
                "type": "string",
                "description": "MIME type of decoded content; non-text types require encoding=base64"
            },
            "encoding": {
                "type": "string",
                "enum": ["utf-8", "base64"],
                "default": "utf-8",
                "description": "Content encoding; base64 allows binary MIME types"
            }
        },
        "required": ["content", "mime_type"]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exposes_tool_specs() {
        let toolset = AttachmentToolset::new();
        assert_eq!(
            (toolset.name(), toolset.default_mcp_http_port()),
            ("attachments", 3007)
        );
        let tools = toolset.tools();
        let names: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, ["attachment_read", "attachment_create"]);
        let create_schema = &tools[1].input_schema;
        assert_eq!(
            create_schema["properties"]["encoding"]["enum"],
            json!(["utf-8", "base64"])
        );
        assert_eq!(create_schema["properties"]["encoding"]["default"], "utf-8");
        for (tool, read_only) in tools.iter().zip([true, false]) {
            assert_eq!(
                (tool.idempotent_hint, tool.read_only_hint),
                (read_only, read_only)
            );
        }
    }

    #[test]
    fn read_schema_registers_byte_and_line_selectors() {
        let tools = AttachmentToolset::new().tools();
        let schema = &tools[0].input_schema;
        assert_eq!(schema["required"], json!(["url"]));
        for (name, kind, minimum) in [
            ("url", "string", None),
            ("offset", "integer", Some(1)),
            ("limit", "integer", None),
            ("head_lines", "integer", None),
            ("tail_lines", "integer", None),
            ("max_output_bytes", "integer", None),
            ("grep", "string", None),
            ("byte_offset", "integer", Some(0)),
            ("byte_limit", "integer", Some(1)),
        ] {
            let property = &schema["properties"][name];
            assert_eq!(property["type"], kind, "{name}");
            assert_eq!(property["minimum"].as_u64(), minimum, "{name}");
            assert!(!property["description"].as_str().unwrap().is_empty());
        }
        assert!(schema["properties"]["byte_limit"]["description"]
            .as_str()
            .unwrap()
            .contains(&format!(
                "{} KiB",
                crate::handlers::DEFAULT_BYTE_LIMIT / 1024
            )));
    }
}
