use std::sync::Arc;

use async_trait::async_trait;
use harnx_core::cid_url::SessionRef;
use harnx_toolset::{
    ScriptOutput, ToolInvocation, ToolInvocationContext, ToolInvokeError, ToolProgressKind,
    ToolSpec, Toolset,
};
use harnx_toolset_server::output_policy::OutputPolicies;
use harnx_toolset_server::result_limits::ResultLimits;
use rmcp::model::{CallToolResult, ErrorData};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::server::{
    tool_schema, FetchParams, FetchServer, ResultStyle, YoutubeTranscriptParams, TOOL_DESCRIPTIONS,
};

#[derive(Clone)]
pub struct FetchToolset {
    server: FetchServer,
    /// Bounds model results, including explicitly selected excerpts.
    results: Arc<ResultLimits>,
}

impl FetchToolset {
    pub fn new() -> Self {
        let allow_private_ip = std::env::args().any(|argument| argument == "--allow-private-ip");
        Self::with_allow_private_ip(allow_private_ip)
    }

    pub fn with_allow_private_ip(allow_private_ip: bool) -> Self {
        Self {
            server: FetchServer::new(allow_private_ip),
            results: Arc::default(),
        }
    }

    /// Bound model results with `policies` instead of the default
    /// policy. Drops any storage set earlier, so set storage afterwards.
    pub fn with_output_policies(mut self, policies: OutputPolicies) -> Self {
        self.results = Arc::new(ResultLimits::from_policies(policies));
        self
    }

    /// Keep omitted model source text as attachments of the invoking
    /// session in this JetStream's attachment store. Calls without a trusted
    /// session get a bounded preview only.
    pub fn with_result_storage(
        mut self,
        jetstream: async_nats::jetstream::Context,
        replicas: usize,
    ) -> Self {
        let policies = self.results.policies().clone();
        self.results =
            Arc::new(ResultLimits::from_policies(policies).with_storage(jetstream, replicas));
        self
    }

    pub fn server(&self) -> &FetchServer {
        &self.server
    }
}

impl Default for FetchToolset {
    fn default() -> Self {
        Self::new()
    }
}

fn parse_args<T: DeserializeOwned>(args: Value) -> Result<T, ToolInvokeError> {
    serde_json::from_value(args)
        .map_err(|error| ToolInvokeError::Recoverable(format!("invalid tool arguments: {error}")))
}

/// Always preserve the transformed source until model presentation. Scripts
/// keep their independent stdout/stderr contract.
fn presentation(style: ResultStyle) -> ResultStyle {
    match style {
        ResultStyle::Model => ResultStyle::Presented,
        style => style,
    }
}

fn fetch_params(args: Value, style: ResultStyle) -> Result<FetchParams, ToolInvokeError> {
    let mut params: FetchParams = parse_args(args)?;
    params.style = presentation(style);
    Ok(params)
}

fn youtube_params(
    args: Value,
    style: ResultStyle,
) -> Result<YoutubeTranscriptParams, ToolInvokeError> {
    let mut params: YoutubeTranscriptParams = parse_args(args)?;
    params.fetch.style = presentation(style);
    Ok(params)
}

/// The attachment owner for retained results. A session that can't name an
/// owner only loses retention. No warning: the parse error quotes the
/// caller-supplied id, which must stay out of logs.
fn owning_session(context: &ToolInvocationContext) -> Option<SessionRef> {
    let session = context.invoking_session.as_ref()?;
    SessionRef::new(
        session.agent.clone().filter(|agent| !agent.is_empty()),
        session.session_id.clone(),
    )
    .ok()
}

/// The text of a successful single-text-block result.
fn sole_text(result: &CallToolResult) -> Option<&str> {
    match (result.is_error, result.content.as_slice()) {
        (Some(true), _) => None,
        (_, [block]) => block.as_text().map(|text| text.text.as_str()),
        _ => None,
    }
}

fn map_result(result: Result<CallToolResult, ErrorData>) -> Result<Value, ToolInvokeError> {
    match result {
        Ok(result) => serde_json::to_value(result).map_err(|error| {
            ToolInvokeError::Fatal(format!("failed to serialize tool result: {error}"))
        }),
        Err(error) => Err(ToolInvokeError::Recoverable(error.message.to_string())),
    }
}

fn tool_spec(name: &str, description: &str) -> ToolSpec {
    ToolSpec {
        cancellation_guarantee: Default::default(),
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema: Value::Object(tool_schema(name)),
        idempotent_hint: true,
        read_only_hint: true,
        timeout_secs: Some(35),
        meta: None,
    }
    .with_kind(ToolProgressKind::Fetch)
    .with_script_output(ScriptOutput {
        stdout: Some("text".to_string()),
        stderr: Some("notes".to_string()),
        summary: Some("the page text; notes about cut-off output on stderr".to_string()),
        ..Default::default()
    })
    .with_output_schema(crate::script_schema::page_schema())
}

#[async_trait]
impl Toolset for FetchToolset {
    fn name(&self) -> &str {
        "fetch"
    }

    fn default_mcp_http_port(&self) -> u16 {
        3006
    }

    fn tools(&self) -> Vec<ToolSpec> {
        TOOL_DESCRIPTIONS
            .iter()
            .map(|(name, description)| tool_spec(name, description))
            .collect()
    }

    async fn invoke(
        &self,
        tool: &str,
        args: Value,
        _cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        self.invoke_styled(tool, args, ResultStyle::Model, None)
            .await
    }

    async fn invoke_with_context(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Value, ToolInvokeError> {
        let style = if invocation.context.wants_structured_result() {
            ResultStyle::Script
        } else {
            ResultStyle::Model
        };
        let session = owning_session(&invocation.context);
        self.invoke_styled(&invocation.tool, invocation.args, style, session.as_ref())
            .await
    }
}

impl FetchToolset {
    async fn invoke_styled(
        &self,
        tool: &str,
        args: Value,
        style: ResultStyle,
        session: Option<&SessionRef>,
    ) -> Result<Value, ToolInvokeError> {
        let server = &self.server;
        let (result, window) = match tool {
            "fetch_html" => {
                let params = fetch_params(args, style)?;
                let window = params.clone();
                (server.fetch_html_impl(params).await, window)
            }
            "fetch_markdown" => {
                let params = fetch_params(args, style)?;
                let window = params.clone();
                (server.fetch_markdown_impl(params).await, window)
            }
            "fetch_txt" => {
                let params = fetch_params(args, style)?;
                let window = params.clone();
                (server.fetch_txt_impl(params).await, window)
            }
            "fetch_json" => {
                let params = fetch_params(args, style)?;
                let window = params.clone();
                (server.fetch_json_impl(params).await, window)
            }
            "fetch_readable" => {
                let params = fetch_params(args, style)?;
                let window = params.clone();
                (server.fetch_readable_impl(params).await, window)
            }
            "fetch_youtube_transcript" => {
                let params = youtube_params(args, style)?;
                let window = params.fetch.clone();
                (server.fetch_youtube_transcript_impl(params).await, window)
            }
            _ => {
                return Err(ToolInvokeError::Recoverable(format!(
                    "unknown fetch tool: {tool}"
                )))
            }
        };
        match (window.style, result) {
            (ResultStyle::Presented, Ok(result)) => {
                self.bound(tool, result, &window, session).await
            }
            (_, result) => map_result(result),
        }
    }

    /// `result` unchanged when it fits the tool's policy; otherwise a
    /// preview of its text, retained when the call has a session and
    /// storage. Images and error results pass through as before.
    async fn bound(
        &self,
        tool: &str,
        result: CallToolResult,
        window: &FetchParams,
        session: Option<&SessionRef>,
    ) -> Result<Value, ToolInvokeError> {
        if window.has_window() {
            if let Some(text) = sole_text(&result) {
                return Ok(crate::model_output::present(
                    &self.results,
                    tool,
                    text,
                    window,
                    session,
                )
                .await);
            }
        }
        let max_bytes = self.results.policies().for_tool(tool).max_bytes;
        let fits = serde_json::to_vec(&result).is_ok_and(|bytes| bytes.len() <= max_bytes);
        match sole_text(&result) {
            Some(text) if !fits => {
                let mime = output_mime(tool);
                Ok(self
                    .results
                    .preview_tool_text(tool, text, mime, session)
                    .await)
            }
            _ => map_result(Ok(result)),
        }
    }
}

/// The MIME type of each tool's text output, when the tool fixes one.
pub(crate) fn output_mime(tool: &str) -> Option<&'static str> {
    match tool {
        "fetch_html" => Some("text/html"),
        "fetch_markdown" | "fetch_readable" => Some("text/markdown"),
        "fetch_json" => Some("application/json"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exposes_exact_drop_in_tool_specs() {
        let toolset = FetchToolset::with_allow_private_ip(false);
        assert_eq!(toolset.name(), "fetch");
        assert_eq!(toolset.default_mcp_http_port(), 3006);
        let tools = toolset.tools();
        assert_eq!(tools.len(), 6);
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            [
                "fetch_html",
                "fetch_markdown",
                "fetch_txt",
                "fetch_json",
                "fetch_readable",
                "fetch_youtube_transcript"
            ]
        );
        assert!(tools.iter().all(|tool| {
            tool.input_schema["required"] == json!(["url"])
                && tool.idempotent_hint
                && tool.read_only_hint
        }));
    }

    #[tokio::test]
    async fn unknown_tool_is_recoverable() {
        let result = FetchToolset::with_allow_private_ip(false)
            .invoke("missing", json!({}), CancellationToken::new())
            .await;
        assert!(matches!(result, Err(ToolInvokeError::Recoverable(_))));
    }
}
