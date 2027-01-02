use super::{
    internal_error, invalid_params, validate_write_path, FsServer, ReadBytesParams,
    WriteBytesParams,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use harnx_core::safety::WRITE_MAX_BYTES;
use rmcp::model::{CallToolResult, ErrorData};
use serde_json::{Map, Value};

pub(crate) const WRITE_MAX_BASE64_BYTES: usize = WRITE_MAX_BYTES.div_ceil(3) * 4;
/// Room for a maximum-size base64 file plus the MCP envelope and path. Bounds
/// `write_bytes` requests at the pod and `read_bytes` replies at the gateway.
pub const SANDBOX_HTTP_MAX_BODY_BYTES: usize = WRITE_MAX_BASE64_BYTES + 1024 * 1024;
/// Tracing targets to keep out of both OTLP export and the process log on
/// either end of the sandbox transport. RMCP traces whole messages, which here
/// hold file contents.
pub const SANDBOX_PAYLOAD_TRACE_TARGETS: &[&str] = &["rmcp"];
pub(crate) const WRITE_BYTES_DESCRIPTION: &str =
    "Sandbox transport only: decode standard base64 and create or overwrite a file with the exact bytes. Maximum decoded size: 100 MiB.";
pub(crate) const READ_BYTES_DESCRIPTION: &str =
    "Sandbox transport only: return the exact bytes of a regular file as standard base64 in structuredContent.data_base64. Maximum file size: 100 MiB.";

/// The gateway's view of a `read_bytes` reply: one field, and only in
/// `structuredContent`, because a second copy of the payload in a text block
/// would not fit the response limit.
const READ_BYTES_FIELD: &str = "data_base64";

/// Take the file out of the `structuredContent` of a `read_bytes` reply. Errors
/// describe the problem without quoting the payload.
pub fn decode_read_bytes_reply(structured_content: Option<Value>) -> Result<Vec<u8>, String> {
    let Some(Value::Object(mut fields)) = structured_content else {
        return Err("reply has no structured content".to_string());
    };
    match fields.remove(READ_BYTES_FIELD) {
        Some(Value::String(encoded)) => decode_payload(&encoded),
        Some(_) => Err(format!("{READ_BYTES_FIELD} is not a string")),
        None => Err(format!("reply has no {READ_BYTES_FIELD}")),
    }
}

// Not `CallToolResult::structured`, which copies the payload into a text block.
fn read_bytes_reply(encoded: String) -> CallToolResult {
    let mut reply = CallToolResult::success(Vec::new());
    let field = (READ_BYTES_FIELD.to_string(), Value::String(encoded));
    reply.structured_content = Some(Value::Object(Map::from_iter([field])));
    reply
}

/// Observations and progress need locations, never file contents or base64 payloads.
pub(crate) fn location_args(args: &Value) -> Value {
    Value::Object(
        ["path", "repo_path"]
            .into_iter()
            .filter_map(|key| {
                args.get(key)
                    .and_then(Value::as_str)
                    .map(|path| (key.to_string(), Value::String(path.to_string())))
            })
            .collect::<Map<_, _>>(),
    )
}

impl FsServer {
    /// Enable the private byte tools used by the sandbox gateway.
    pub fn with_sandbox_transport(mut self) -> Self {
        self.sandbox_transport = true;
        self
    }

    pub fn sandbox_transport_enabled(&self) -> bool {
        self.sandbox_transport
    }

    pub(crate) async fn write_base64_impl(
        &self,
        params: WriteBytesParams,
    ) -> Result<CallToolResult, ErrorData> {
        let WriteBytesParams { path, data_base64 } = params;
        validate_write_path(&path, &self.allowlist).map_err(invalid_params)?;
        let bytes = decode_payload(&data_base64).map_err(invalid_params)?;
        drop(data_base64);
        self.write_bytes_impl(&path, &bytes).await
    }

    pub(crate) async fn read_base64_impl(
        &self,
        params: ReadBytesParams,
    ) -> Result<CallToolResult, ErrorData> {
        let bytes = self
            .read_regular_file(&params.path, WRITE_MAX_BYTES)
            .await?;
        let encoded = tokio::task::spawn_blocking(move || STANDARD.encode(bytes))
            .await
            .map_err(|error| internal_error(format!("file encoding task failed: {error}")))?;
        Ok(read_bytes_reply(encoded))
    }
}

fn decode_payload(encoded: &str) -> Result<Vec<u8>, String> {
    if encoded.len() > WRITE_MAX_BASE64_BYTES {
        return Err(format!(
            "Encoded content too large ({} bytes, max {WRITE_MAX_BASE64_BYTES} bytes)",
            encoded.len()
        ));
    }
    let bytes = STANDARD
        .decode(encoded)
        // The decoder's own message quotes a symbol of the payload.
        .map_err(|_| "Invalid base64 data".to_string())?;
    // Up to two extra decoded bytes can fit in the same encoded-length bound.
    if bytes.len() > WRITE_MAX_BYTES {
        return Err(format!(
            "Decoded content too large ({} bytes, max {WRITE_MAX_BYTES} bytes)",
            bytes.len()
        ));
    }
    Ok(bytes)
}
