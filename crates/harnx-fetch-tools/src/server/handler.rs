use harnx_core::safety::truncate_output;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    Tool, ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::ServerHandler;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::{client::FetchedPage, format};

use super::image::try_image_result;
use super::model::PlayerResponse;
use super::schema::tool_schema;
use super::script_result::{script_page, ResultStyle};
use super::{FetchParams, FetchServer, YoutubeTranscriptParams, TOOL_DESCRIPTIONS};

fn domain_error(message: impl Into<String>) -> ErrorData {
    ErrorData::internal_error(format!("❌ Error: {}", message.into()), None)
}

fn text_result(text: impl Into<String>) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(text.into())])
}

fn domain_result(result: Result<CallToolResult, ErrorData>) -> Result<CallToolResult, ErrorData> {
    match result {
        Ok(ok) => Ok(ok),
        Err(error) => Ok(CallToolResult::error(vec![ContentBlock::text(
            error.message,
        )])),
    }
}

fn tool_call_succeeded(result: &Result<CallToolResult, ErrorData>) -> bool {
    result
        .as_ref()
        .is_ok_and(|result| result.is_error != Some(true))
}

fn metric_tool_name(tool: &str) -> &'static str {
    TOOL_DESCRIPTIONS
        .iter()
        .find_map(|(name, _)| (*name == tool).then_some(*name))
        .unwrap_or("unknown")
}

fn output(value: &str, params: &FetchParams) -> String {
    let (window, _) = params.compatibility_window(value);
    truncate_output(&window, &params.truncation_opts())
}

fn json_output(value: &str, params: &FetchParams) -> String {
    let (window, compatibility_truncated) = params.compatibility_window(value);
    let preview = if compatibility_truncated {
        format!("[JSON preview: output truncated by max_length/start_index]\n{window}")
    } else {
        window
    };
    truncate_output(&preview, &params.truncation_opts())
}

/// Render a page's transformed text for the caller the params name.
/// Native model calls use Presented so the toolset retains the full source
/// before selecting/sanitizing an excerpt. The legacy Model renderer remains
/// available to direct FetchServer callers; scripts keep their own renderer.
fn finish(full: &str, page: &FetchedPage, params: &FetchParams, json: bool) -> CallToolResult {
    match params.style {
        ResultStyle::Script => script_page(full, page, params, json),
        ResultStyle::Model if json => text_result(json_output(full, params)),
        ResultStyle::Model => text_result(output(full, params)),
        ResultStyle::Presented => text_result(full),
    }
}

impl FetchServer {
    async fn fetch_page(&self, params: &FetchParams) -> Result<FetchedPage, ErrorData> {
        params.validate().map_err(domain_error)?;
        self.client
            .fetch(&params.url, &params.headers, params.proxy.as_deref())
            .await
            .map_err(domain_error)
    }

    async fn fetch_page_result(
        &self,
        params: &FetchParams,
        json: bool,
        render_text: impl FnOnce(&str, &str) -> Result<String, ErrorData>,
    ) -> Result<CallToolResult, ErrorData> {
        let page = self.fetch_page(params).await?;
        if let Some(image) = try_image_result(&page).map_err(domain_error)? {
            return Ok(image);
        }
        let body = String::from_utf8_lossy(&page.body);
        render_text(&body, page.final_url.as_str()).map(|full| finish(&full, &page, params, json))
    }

    pub async fn fetch_html_impl(&self, params: FetchParams) -> Result<CallToolResult, ErrorData> {
        self.fetch_page_result(&params, false, |body, _| Ok(body.to_owned()))
            .await
    }

    pub async fn fetch_markdown_impl(
        &self,
        params: FetchParams,
    ) -> Result<CallToolResult, ErrorData> {
        self.fetch_page_result(&params, false, |body, _| Ok(format::html_to_md(body)))
            .await
    }

    pub async fn fetch_txt_impl(&self, params: FetchParams) -> Result<CallToolResult, ErrorData> {
        self.fetch_page_result(&params, false, |body, _| {
            format::html_to_text(body).map_err(domain_error)
        })
        .await
    }

    pub async fn fetch_json_impl(&self, params: FetchParams) -> Result<CallToolResult, ErrorData> {
        self.fetch_page_result(&params, true, |body, _| {
            let parsed: Value = serde_json::from_str(body)
                .map_err(|error| domain_error(format!("response is not valid JSON: {error}")))?;
            let pretty = serde_json::to_string_pretty(&parsed)
                .map_err(|error| domain_error(format!("failed to serialize JSON: {error}")))?;
            Ok(pretty)
        })
        .await
    }

    pub async fn fetch_readable_impl(
        &self,
        params: FetchParams,
    ) -> Result<CallToolResult, ErrorData> {
        self.fetch_page_result(&params, false, |body, url| {
            format::readable_markdown(body, url).map_err(domain_error)
        })
        .await
    }

    pub async fn fetch_youtube_transcript_impl(
        &self,
        params: YoutubeTranscriptParams,
    ) -> Result<CallToolResult, ErrorData> {
        params.validate().map_err(domain_error)?;
        let watch_page = self.fetch_page(&params.fetch).await?;
        let watch_text = String::from_utf8_lossy(&watch_page.body);
        let player_json = format::player_response_json(&watch_text).map_err(domain_error)?;
        let player: PlayerResponse = serde_json::from_str(player_json)
            .map_err(|error| domain_error(format!("invalid YouTube player response: {error}")))?;
        let tracks = player
            .captions
            .ok_or_else(|| domain_error("YouTube video has no captions"))?
            .player_captions_tracklist_renderer
            .caption_tracks;
        let track = tracks
            .iter()
            .find(|track| track.language_code.eq_ignore_ascii_case(params.lang.trim()))
            .ok_or_else(|| {
                let languages = tracks
                    .iter()
                    .map(|track| track.language_code.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                domain_error(format!(
                    "no YouTube caption track for language '{}'; available: {}",
                    params.lang,
                    if languages.is_empty() {
                        "none"
                    } else {
                        &languages
                    }
                ))
            })?;
        let mut captions_url = reqwest::Url::parse(&track.base_url)
            .map_err(|error| domain_error(format!("invalid YouTube caption URL: {error}")))?;
        captions_url.query_pairs_mut().append_pair("fmt", "srv1");
        let captions = self
            .client
            .fetch(
                captions_url.as_str(),
                &params.fetch.headers,
                params.fetch.proxy.as_deref(),
            )
            .await
            .map_err(domain_error)?;
        let transcript = format::transcript_lines(&String::from_utf8_lossy(&captions.body))
            .map_err(domain_error)?;
        Ok(finish(&transcript, &watch_page, &params.fetch, false))
    }
}

impl ServerHandler for FetchServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "harnx-fetch-tools",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions("Fetch and transform public HTTP and HTTPS resources.")
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let annotations = || {
            ToolAnnotations::new()
                .read_only(true)
                .destructive(false)
                .idempotent(true)
                .open_world(true)
        };
        Ok(ListToolsResult::with_all_items(
            TOOL_DESCRIPTIONS
                .iter()
                .map(|(name, description)| {
                    Tool::new(*name, *description, tool_schema(name)).annotate(annotations())
                })
                .collect(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let metric_tool = metric_tool_name(&request.name);
        let start = std::time::Instant::now();
        let result = self.dispatch_call_tool(request, context).await;
        harnx_metrics::record_tool_call(metric_tool, tool_call_succeeded(&result), start.elapsed());
        result.map(Into::into)
    }
}

impl FetchServer {
    async fn dispatch_call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        self.dispatch(request).await
    }

    /// Bad arguments, such as a header named twice, are recoverable tool
    /// errors like a failed fetch, not JSON-RPC errors.
    async fn dispatch(&self, request: CallToolRequestParams) -> Result<CallToolResult, ErrorData> {
        let arguments = request.arguments;
        match request.name.as_ref() {
            "fetch_html" => domain_result(
                async { self.fetch_html_impl(parse_arguments(arguments)?).await }.await,
            ),
            "fetch_markdown" => domain_result(
                async { self.fetch_markdown_impl(parse_arguments(arguments)?).await }.await,
            ),
            "fetch_txt" => domain_result(
                async { self.fetch_txt_impl(parse_arguments(arguments)?).await }.await,
            ),
            "fetch_json" => domain_result(
                async { self.fetch_json_impl(parse_arguments(arguments)?).await }.await,
            ),
            "fetch_readable" => domain_result(
                async { self.fetch_readable_impl(parse_arguments(arguments)?).await }.await,
            ),
            "fetch_youtube_transcript" => domain_result(
                async {
                    self.fetch_youtube_transcript_impl(parse_arguments(arguments)?)
                        .await
                }
                .await,
            ),
            name => Err(ErrorData::invalid_params(
                format!("unknown tool: {name}"),
                None,
            )),
        }
    }
}

fn parse_arguments<T: DeserializeOwned>(
    arguments: Option<Map<String, Value>>,
) -> Result<T, ErrorData> {
    serde_json::from_value(Value::Object(arguments.unwrap_or_default())).map_err(|error| {
        ErrorData::invalid_params(format!("invalid tool arguments: {error}"), None)
    })
}

#[cfg(test)]
mod tests {
    use super::super::params::DEFAULT_MAX_LENGTH;
    use super::*;
    use serde_json::json;

    #[test]
    fn all_schemas_require_url_and_expose_truncation() {
        for (name, _) in TOOL_DESCRIPTIONS {
            let schema = Value::Object(tool_schema(name));
            assert_eq!(schema["required"], json!(["url"]));
            assert_eq!(DEFAULT_MAX_LENGTH, 131_072);
            assert_eq!(
                schema["properties"]["max_length"]["default"],
                DEFAULT_MAX_LENGTH
            );
            assert!(schema["properties"].get("max_output_bytes").is_some());
        }
    }

    #[tokio::test]
    async fn bad_arguments_are_recoverable_tool_errors() {
        for name in TOOL_DESCRIPTIONS.iter().map(|(name, _)| *name) {
            let arguments = json!({
                "url": "https://example.com",
                "headers": [
                    {"name": "Accept", "value": "a"},
                    {"name": "accept", "value": "b"},
                ],
            });
            let result = FetchServer::new(false)
                .dispatch(
                    CallToolRequestParams::new(name)
                        .with_arguments(arguments.as_object().unwrap().clone()),
                )
                .await
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_eq!(result.is_error, Some(true), "{name}");
            let text = &result.content[0].as_text().unwrap().text;
            assert!(
                text.contains("duplicate header name `accept`"),
                "{name}: {text}"
            );
        }
        let unknown = FetchServer::new(false)
            .dispatch(CallToolRequestParams::new("missing"))
            .await;
        assert!(unknown.is_err());
    }

    #[test]
    fn headers_schema_is_a_closed_name_value_list() {
        for (name, _) in TOOL_DESCRIPTIONS {
            let schema = Value::Object(tool_schema(name));
            let headers = &schema["properties"]["headers"];
            assert_eq!(headers["type"], "array");
            assert!(headers["description"].is_string());
            let items = &headers["items"];
            assert_eq!(items["type"], "object");
            assert_eq!(items["required"], json!(["name", "value"]));
            assert_eq!(items["additionalProperties"], false);
            assert_eq!(items["properties"]["name"]["type"], "string");
            assert_eq!(items["properties"]["value"]["type"], "string");
        }
    }
}
