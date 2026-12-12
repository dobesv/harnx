use super::fixture;
use crate::BashToolset;
use harnx_toolset::{
    ToolInvocation, ToolInvocationContext, ToolInvokeError, Toolset, CAPABILITY_STRUCTURED_RESULT,
};
use serde_json::{json, Value};
use std::ops::RangeInclusive;
use tokio_util::sync::CancellationToken;

#[cfg(test)]
mod helpers {
    use super::*;
    const SECTION_COUNT: usize = 6;

    pub(super) async fn invoke_tool(
        toolset: &BashToolset,
        tool: &str,
        args: Value,
        script: bool,
    ) -> Result<Value, ToolInvokeError> {
        let mut context = ToolInvocationContext::default();
        if script {
            context
                .capabilities
                .insert(CAPABILITY_STRUCTURED_RESULT.to_string());
        }
        toolset
            .invoke_with_context(ToolInvocation {
                tool: tool.to_string(),
                args,
                context,
                cancel: CancellationToken::new(),
            })
            .await
    }

    pub(super) async fn call_tool(
        toolset: &BashToolset,
        tool: &str,
        args: Value,
        script: bool,
    ) -> Value {
        invoke_tool(toolset, tool, args, script)
            .await
            .expect("tool invocation result")
    }

    pub(super) fn result_text(result: &Value) -> &str {
        result["content"][0]["text"].as_str().unwrap_or_default()
    }

    pub(super) fn is_error(result: &Value) -> bool {
        result.get("isError").and_then(Value::as_bool) == Some(true)
    }

    pub(super) fn execution_id(result: &Value) -> String {
        if let Some(id) = result["structuredContent"]["execution_id"].as_str() {
            return id.to_string();
        }
        result_text(result)
            .lines()
            .find_map(|line| line.strip_prefix("execution_id: "))
            .map(|value| value.trim_matches('\'').to_string())
            .unwrap_or_else(|| panic!("missing execution_id in {result}"))
    }

    pub(super) async fn make_log(
        toolset: &BashToolset,
        dir: &std::path::Path,
        command: &str,
    ) -> String {
        let args = json!({ "command": command, "working_dir": dir });
        let result = call_tool(toolset, "exec", args, true).await;
        assert!(!is_error(&result), "{result}");
        execution_id(&result)
    }

    pub(super) fn line_range(range: RangeInclusive<usize>) -> String {
        range.map(|n| format!("{n}\n")).collect()
    }

    pub(super) fn stdout_frame(text: &str) -> String {
        format!("<!-- start stdout -->\n```\n{text}\n```\n<!-- end stdout -->")
    }

    pub(super) async fn make_markdown_log(toolset: &BashToolset, dir: &std::path::Path) -> String {
        let doc: String = (1..=SECTION_COUNT)
            .map(|i| {
                format!(
                    "# Section {i}\nline 1 of section {i} payload\nline 2 of section {i} payload\nline 3 of section {i} payload\nline 4 of section {i} payload\n\n"
                )
            })
            .collect();
        std::fs::write(dir.join("log.md"), &doc).unwrap();
        make_log(toolset, dir, "cat log.md").await
    }
}

use helpers::{
    call_tool, execution_id, invoke_tool, is_error, line_range, make_log, make_markdown_log,
    result_text, stdout_frame,
};

mod integrity;
mod retained;
mod selection;
mod source_ceiling;
mod structural;

mod selected_integrity;
