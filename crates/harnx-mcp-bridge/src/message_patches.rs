//! Operator jaq patches on the MCP tool messages the bridge exchanges with
//! its wrapped server.
//!
//! Each flag rewrites one message at harnx's own call site around the typed
//! rmcp client: the typed value is serialized to JSON, run through the flag's
//! compiled [`PatchPipeline`], and deserialized back into the same rmcp type.
//! That round trip is the only validation. A patch sees exactly one message,
//! with no variables or other context, and the bridge keeps no state between
//! messages.

use harnx_jaq_patch::{PatchError, PatchLimits, PatchPipeline, PipelineCompileError};
use rmcp::model::{CallToolRequestParams, CallToolResult, ListToolsResult};
use serde::de::DeserializeOwned;
use serde::Serialize;

/// Flag that rewrites each `tools/list` result page.
pub const TOOLS_LIST_PATCH_FLAG: &str = "--tools-list-patch";
/// Flag that rewrites each outgoing `tools/call` request params object.
pub const TOOL_CALL_PATCH_FLAG: &str = "--tool-call-patch";
/// Flag that rewrites each completed `tools/call` result.
pub const TOOL_RESULT_PATCH_FLAG: &str = "--tool-result-patch";

/// The compiled pipelines of the three message patch flags. The default has
/// no stages, so every message passes through untouched.
#[derive(Debug)]
pub struct MessagePatches {
    list: PatchPipeline,
    call: PatchPipeline,
    result: PatchPipeline,
}

impl Default for MessagePatches {
    fn default() -> Self {
        Self {
            list: PatchPipeline::empty(TOOLS_LIST_PATCH_FLAG),
            call: PatchPipeline::empty(TOOL_CALL_PATCH_FLAG),
            result: PatchPipeline::empty(TOOL_RESULT_PATCH_FLAG),
        }
    }
}

/// A message patch failed or produced a message of the wrong shape. The
/// text names the flag, the stage and the failure kind only: never the
/// expression, the message or serde's error text, which can quote values.
#[derive(Debug, thiserror::Error)]
pub enum MessagePatchError {
    /// A pipeline stage failed.
    #[error(transparent)]
    Patch(#[from] PatchError),
    /// The message could not be serialized for the patch.
    #[error("{flag} input could not be serialized as JSON")]
    NotSerializable {
        /// The flag whose pipeline was about to run.
        flag: &'static str,
    },
    /// The pipeline's output does not deserialize into the message type.
    #[error("{flag} output is not a valid MCP {message}")]
    WrongShape {
        /// The flag whose pipeline produced the output.
        flag: &'static str,
        /// The MCP message the output had to be.
        message: &'static str,
    },
}

impl MessagePatches {
    /// Compile the expressions of each flag, in order. Errors name the flag
    /// and the failing expression's 1-based index, never its text.
    pub fn compile(
        list: &[String],
        call: &[String],
        result: &[String],
    ) -> Result<Self, PipelineCompileError> {
        Ok(Self {
            list: PatchPipeline::compile(TOOLS_LIST_PATCH_FLAG, list, PatchLimits::default())?,
            call: PatchPipeline::compile(TOOL_CALL_PATCH_FLAG, call, PatchLimits::default())?,
            result: PatchPipeline::compile(TOOL_RESULT_PATCH_FLAG, result, PatchLimits::default())?,
        })
    }

    /// Rewrite one `tools/list` result page as received.
    pub(crate) fn patch_list(
        &self,
        page: ListToolsResult,
    ) -> Result<ListToolsResult, MessagePatchError> {
        apply_typed(&self.list, page, "tools/list result")
    }

    /// Rewrite the params of one outgoing `tools/call`.
    pub(crate) fn patch_call(
        &self,
        params: CallToolRequestParams,
    ) -> Result<CallToolRequestParams, MessagePatchError> {
        apply_typed(&self.call, params, "tools/call request params")
    }

    /// Rewrite one completed `tools/call` result.
    pub(crate) fn patch_result(
        &self,
        result: CallToolResult,
    ) -> Result<CallToolResult, MessagePatchError> {
        apply_typed(&self.result, result, "tools/call result")
    }
}

fn apply_typed<T: Serialize + DeserializeOwned>(
    pipeline: &PatchPipeline,
    message: T,
    message_name: &'static str,
) -> Result<T, MessagePatchError> {
    if pipeline.is_empty() {
        return Ok(message);
    }
    let flag = pipeline.flag();
    let value =
        serde_json::to_value(message).map_err(|_| MessagePatchError::NotSerializable { flag })?;
    let patched = pipeline.apply(value)?;
    serde_json::from_value(patched).map_err(|_| MessagePatchError::WrongShape {
        flag,
        message: message_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call_patches(call: &[&str]) -> MessagePatches {
        let call: Vec<String> = call.iter().map(|value| value.to_string()).collect();
        MessagePatches::compile(&[], &call, &[]).expect("patches compile")
    }

    fn params(arguments: serde_json::Value) -> CallToolRequestParams {
        CallToolRequestParams::new("search")
            .with_arguments(arguments.as_object().expect("object").clone())
    }

    #[test]
    fn default_patches_leave_messages_untouched() {
        let patches = MessagePatches::default();
        let original = params(json!({"q": "x"}));
        assert_eq!(patches.patch_call(original.clone()).unwrap(), original);
    }

    #[test]
    fn call_patch_runs_in_order() {
        let patches = call_patches(&[r#".arguments.subId = "a""#, r#".arguments.subId += "b""#]);
        let patched = patches.patch_call(params(json!({"q": "x"}))).unwrap();
        assert_eq!(
            serde_json::to_value(patched.arguments).unwrap(),
            json!({"q": "x", "subId": "ab"})
        );
    }

    #[test]
    fn wrong_shape_names_flag_without_values() {
        let patches = call_patches(&[r#".name = {"secret": "sentinel-value"}"#]);
        let error = patches
            .patch_call(params(json!({"q": "sentinel-value"})))
            .unwrap_err();
        let text = error.to_string();
        assert_eq!(
            text,
            "--tool-call-patch output is not a valid MCP tools/call request params"
        );
        assert!(!format!("{error:?}").contains("sentinel"));
    }

    #[test]
    fn runtime_failure_is_sanitized() {
        let patches = call_patches(&["error(.arguments.q)"]);
        let error = patches
            .patch_call(params(json!({"q": "sentinel-value"})))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "--tool-call-patch patch 1 of 1 failed during evaluation"
        );
        assert!(!format!("{error:?}").contains("sentinel"));
    }

    #[test]
    fn compile_failure_names_flag_and_index_only() {
        let error = MessagePatches::compile(&[], &[], &[".".into(), "secret-expr((".into()])
            .unwrap_err()
            .to_string();
        assert_eq!(error, "--tool-result-patch patch 2 of 2 did not compile");
    }

    #[test]
    fn list_patch_may_drop_a_property() {
        let patches = MessagePatches::compile(
            &[r#".tools |= map(del(.inputSchema.properties.subId))"#.into()],
            &[],
            &[],
        )
        .unwrap();
        let tool = rmcp::model::Tool::new(
            "t",
            "d",
            json!({"type": "object", "properties": {"subId": {"type": "string"}}})
                .as_object()
                .unwrap()
                .clone(),
        );
        let page = patches
            .patch_list(ListToolsResult::with_all_items(vec![tool]))
            .unwrap();
        assert_eq!(
            serde_json::to_value(&page.tools[0].input_schema).unwrap(),
            json!({"type": "object", "properties": {}})
        );
    }
}
