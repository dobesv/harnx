//! Operator jaq patches on the MCP tool messages exchanged with the upstream,
//! shared by native mode and the stdio proxy.
//!
//! Each hook sits at harnx's own call site around the typed rmcp client. The
//! typed message is serialized to JSON, run through the flag's compiled
//! [`PatchPipeline`] and deserialized back into the same rmcp type; that
//! round trip is the only validation. A patch sees one message and nothing
//! else, and no state is kept between messages: a paginated listing is
//! patched one page at a time.

use harnx_jaq_patch::{PatchError, PatchLimits, PatchPipeline, PipelineCompileError};
use rmcp::model::{CallToolRequestParams, CallToolResult, ListToolsResult};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::cli::Cli;

const LIST_FLAG: &str = "--tools-list-patch";
const CALL_FLAG: &str = "--tool-call-patch";
const RESULT_FLAG: &str = "--tool-result-patch";

/// Compiled `--tools-list-patch`, `--tool-call-patch` and
/// `--tool-result-patch` pipelines. The default has no stages and passes
/// every message through without serializing it.
#[derive(Debug)]
pub struct MessagePatches {
    tools_list: PatchPipeline,
    tool_call: PatchPipeline,
    tool_result: PatchPipeline,
}

impl Default for MessagePatches {
    fn default() -> Self {
        Self {
            tools_list: PatchPipeline::empty(LIST_FLAG),
            tool_call: PatchPipeline::empty(CALL_FLAG),
            tool_result: PatchPipeline::empty(RESULT_FLAG),
        }
    }
}

/// Why a message patch could not produce a message. `Display` carries the
/// flag, the stage and the failure kind only, never the expression, the
/// message or serde's error text (which can quote message values).
#[derive(Debug, thiserror::Error)]
pub enum MessagePatchError {
    #[error(transparent)]
    Patch(#[from] PatchError),
    #[error("{flag} input could not be serialized as JSON")]
    NotSerializable { flag: &'static str },
    #[error("{flag} output is not a valid MCP {message}")]
    WrongShape {
        flag: &'static str,
        message: &'static str,
    },
}

impl MessagePatches {
    /// Compile the three flags from the CLI. Run at startup: an error names
    /// the flag and the 1-based expression index, never the expression.
    pub fn from_flags(cli: &Cli) -> Result<Self, PipelineCompileError> {
        let compile = |flag, expressions: &[String]| {
            PatchPipeline::compile(flag, expressions, PatchLimits::default())
        };
        Ok(Self {
            tools_list: compile(LIST_FLAG, &cli.tools_list_patch)?,
            tool_call: compile(CALL_FLAG, &cli.tool_call_patch)?,
            tool_result: compile(RESULT_FLAG, &cli.tool_result_patch)?,
        })
    }

    /// Rewrite one upstream `tools/list` page as received.
    pub fn tools_list(&self, page: ListToolsResult) -> Result<ListToolsResult, MessagePatchError> {
        patch_message(&self.tools_list, page, "tools/list result")
    }

    /// Rewrite one outgoing `tools/call` request's params.
    pub fn tool_call(
        &self,
        params: CallToolRequestParams,
    ) -> Result<CallToolRequestParams, MessagePatchError> {
        patch_message(&self.tool_call, params, "tools/call request params")
    }

    /// Rewrite one completed upstream `tools/call` result.
    pub fn tool_result(&self, result: CallToolResult) -> Result<CallToolResult, MessagePatchError> {
        patch_message(&self.tool_result, result, "tools/call result")
    }

    /// Whether `--tool-result-patch` has any stages. Native mode checks this
    /// to skip its pre-patch redaction pass when there is nothing to run.
    pub fn has_tool_result_patch(&self) -> bool {
        !self.tool_result.is_empty()
    }

    /// Rewrite a completed `tools/call` result that the caller already
    /// serialized (native mode redacts credentials in it first).
    pub fn tool_result_value(&self, result: Value) -> Result<CallToolResult, MessagePatchError> {
        patch_value(&self.tool_result, result, "tools/call result")
    }
}

fn patch_message<T>(
    pipeline: &PatchPipeline,
    message: T,
    name: &'static str,
) -> Result<T, MessagePatchError>
where
    T: serde::Serialize + DeserializeOwned,
{
    if pipeline.is_empty() {
        return Ok(message);
    }
    let value = serde_json::to_value(message).map_err(|_| MessagePatchError::NotSerializable {
        flag: pipeline.flag(),
    })?;
    patch_value(pipeline, value, name)
}

fn patch_value<T: DeserializeOwned>(
    pipeline: &PatchPipeline,
    value: Value,
    name: &'static str,
) -> Result<T, MessagePatchError> {
    let patched = pipeline.apply(value)?;
    serde_json::from_value(patched).map_err(|_| MessagePatchError::WrongShape {
        flag: pipeline.flag(),
        message: name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use serde_json::json;

    const SENTINEL: &str = "remote-patch-sentinel-5521";

    fn patches(extra: &[&str]) -> Result<MessagePatches, PipelineCompileError> {
        let mut args = vec!["harnx-mcp-remote", "--url", "http://127.0.0.1:1/mcp"];
        args.extend_from_slice(extra);
        MessagePatches::from_flags(&Cli::parse_from(args))
    }

    fn sentinel_result() -> CallToolResult {
        CallToolResult::success(vec![rmcp::model::ContentBlock::text(SENTINEL)])
    }

    #[test]
    fn flags_repeat_and_run_in_order() {
        let patches = patches(&[
            "--tool-result-patch",
            r#".content[0].text = "a""#,
            "--tool-result-patch",
            r#".content[0].text += "b""#,
        ])
        .unwrap();
        let patched = patches.tool_result(sentinel_result()).unwrap();
        assert_eq!(
            patched.content[0].as_text().map(|text| text.text.as_str()),
            Some("ab")
        );
    }

    #[test]
    fn list_patch_sees_and_can_drop_the_page_cursor() {
        let patches = patches(&[
            "--tools-list-patch",
            r#".tools[0].description = (.nextCursor // "none") | del(.nextCursor)"#,
        ])
        .unwrap();
        let page: ListToolsResult = serde_json::from_value(json!({
            "tools": [{ "name": "search", "inputSchema": { "type": "object" } }],
            "nextCursor": "page-2",
        }))
        .unwrap();
        let patched = patches.tools_list(page).unwrap();
        assert_eq!(patched.next_cursor, None);
        assert_eq!(patched.tools[0].description.as_deref(), Some("page-2"));
    }

    #[test]
    fn no_flags_pass_messages_through() {
        let patches = patches(&[]).unwrap();
        assert!(!patches.has_tool_result_patch());
        assert_eq!(
            patches.tool_result(sentinel_result()).unwrap(),
            sentinel_result()
        );
    }

    #[test]
    fn compile_error_names_flag_and_index_only() {
        let error = patches(&["--tools-list-patch", ".", "--tools-list-patch", SENTINEL])
            .unwrap_err()
            .to_string();
        assert_eq!(error, "--tools-list-patch patch 2 of 2 did not compile");
    }

    #[test]
    fn failures_never_quote_the_message() {
        let failing = patches(&["--tool-result-patch", "error(.content[0].text)"]).unwrap();
        let reshaped = patches(&["--tool-result-patch", ".content = .content[0].text"]).unwrap();
        for patches in [failing, reshaped] {
            let error = patches.tool_result(sentinel_result()).unwrap_err();
            assert!(!error.to_string().contains(SENTINEL), "{error}");
            assert!(!format!("{error:?}").contains(SENTINEL), "{error:?}");
        }
        let reshaped = patches(&["--tool-call-patch", ".name = 7"]).unwrap();
        assert_eq!(
            reshaped
                .tool_call(CallToolRequestParams::new("search"))
                .unwrap_err()
                .to_string(),
            "--tool-call-patch output is not a valid MCP tools/call request params"
        );
    }
}
