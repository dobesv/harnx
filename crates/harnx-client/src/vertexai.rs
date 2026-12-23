use crate::access_token::*;
use crate::claude::*;
pub use crate::gemini_upload::GeminiAttachmentEncoder;
use crate::openai::*;
use crate::*;
use harnx_core::attachments::ExpandedAttachment;
use harnx_core::tool::ToolCall;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{Duration, Utc};
use reqwest::{Client as ReqwestClient, RequestBuilder};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashMap, path::PathBuf, str::FromStr};

pub const GEMINI_IMPORTED_HISTORY_PLACEHOLDER: &str = "skip_thought_signature_validator";

impl VertexAIClient {
    config_get_fn!(project_id, get_project_id);
    config_get_fn!(location, get_location);

    pub const PROMPTS: [PromptAction<'static>; 2] = [
        ("project_id", "Project ID", None),
        ("location", "Location", None),
    ];
}

#[async_trait::async_trait]
impl Client for VertexAIClient {
    client_common_fns!();

    async fn chat_completions_inner(
        &self,
        client: &ReqwestClient,
        data: ChatCompletionsData,
    ) -> Result<ChatCompletionsOutput> {
        prepare_gcloud_access_token(client, self.name(), &self.config.adc_file).await?;
        let model = self.model();
        let model_category = ModelCategory::from_str(model.real_name())?;
        let request_data = prepare_chat_completions(self, data, &model_category)?;
        let builder = self.request_builder(client, request_data)?;
        match model_category {
            ModelCategory::Gemini => gemini_chat_completions(builder, model).await,
            ModelCategory::Claude => claude_chat_completions(builder, model).await,
            ModelCategory::Mistral => openai_chat_completions(builder, model).await,
        }
    }

    async fn chat_completions_streaming_inner(
        &self,
        client: &ReqwestClient,
        handler: &mut SseHandler,
        data: ChatCompletionsData,
    ) -> Result<()> {
        prepare_gcloud_access_token(client, self.name(), &self.config.adc_file).await?;
        let model = self.model();
        let model_category = ModelCategory::from_str(model.real_name())?;
        let request_data = prepare_chat_completions(self, data, &model_category)?;
        let builder = self.request_builder(client, request_data)?;
        match model_category {
            ModelCategory::Gemini => {
                gemini_chat_completions_streaming(builder, handler, model).await
            }
            ModelCategory::Claude => {
                claude_chat_completions_streaming(builder, handler, model).await
            }
            ModelCategory::Mistral => {
                openai_chat_completions_streaming(builder, handler, model).await
            }
        }
    }

    async fn embeddings_inner(
        &self,
        client: &ReqwestClient,
        data: &EmbeddingsData,
    ) -> Result<Vec<Vec<f32>>> {
        prepare_gcloud_access_token(client, self.name(), &self.config.adc_file).await?;
        let request_data = prepare_embeddings(self, data)?;
        let builder = self.request_builder(client, request_data)?;
        embeddings(builder, self.model()).await
    }
}

fn prepare_chat_completions(
    self_: &VertexAIClient,
    data: ChatCompletionsData,
    model_category: &ModelCategory,
) -> Result<RequestData> {
    let project_id = self_.get_project_id()?;
    let location = self_.get_location()?;
    let access_token = get_access_token(self_.name())?;

    let base_url = if location == "global" {
        format!("https://aiplatform.googleapis.com/v1/projects/{project_id}/locations/global/publishers")
    } else {
        format!("https://{location}-aiplatform.googleapis.com/v1/projects/{project_id}/locations/{location}/publishers")
    };

    let model_name = self_.model.real_name();

    let url = match model_category {
        ModelCategory::Gemini => {
            let func = match data.stream {
                true => "streamGenerateContent",
                false => "generateContent",
            };
            format!("{base_url}/google/models/{model_name}:{func}")
        }
        ModelCategory::Claude => {
            format!("{base_url}/anthropic/models/{model_name}:streamRawPredict")
        }
        ModelCategory::Mistral => {
            let func = match data.stream {
                true => "streamRawPredict",
                false => "rawPredict",
            };
            format!("{base_url}/mistralai/models/{model_name}:{func}")
        }
    };

    let body = match model_category {
        // Vertex AI does NOT support Gemini Files API; images must be base64-inlined.
        // The runtime base64 pre-pass handles this (expands all cid: to data: URLs).
        ModelCategory::Gemini => {
            gemini_build_chat_completions_body(data, &self_.model, HashMap::new())?
        }
        ModelCategory::Claude => {
            let mut body = claude_build_chat_completions_body(data, &self_.model, &HashMap::new())?;
            if let Some(body_obj) = body.as_object_mut() {
                body_obj.remove("model");
            }
            body["anthropic_version"] = "vertex-2023-10-16".into();
            body
        }
        ModelCategory::Mistral => {
            let mut body = openai_build_chat_completions_body(data, &self_.model);
            if let Some(body_obj) = body.as_object_mut() {
                body_obj["model"] = strip_model_version(self_.model.real_name()).into();
            }
            body
        }
    };

    let mut request_data = RequestData::new(url, body);

    request_data.bearer_auth(access_token);

    Ok(request_data)
}

fn prepare_embeddings(self_: &VertexAIClient, data: &EmbeddingsData) -> Result<RequestData> {
    let project_id = self_.get_project_id()?;
    let location = self_.get_location()?;
    let access_token = get_access_token(self_.name())?;

    let base_url = if location == "global" {
        format!("https://aiplatform.googleapis.com/v1/projects/{project_id}/locations/global/publishers")
    } else {
        format!("https://{location}-aiplatform.googleapis.com/v1/projects/{project_id}/locations/{location}/publishers")
    };
    let url = format!(
        "{base_url}/google/models/{}:predict",
        self_.model.real_name()
    );

    let instances: Vec<_> = data.texts.iter().map(|v| json!({"content": v})).collect();

    let body = json!({
        "instances": instances,
    });

    let mut request_data = RequestData::new(url, body);

    request_data.bearer_auth(access_token);

    Ok(request_data)
}

pub async fn gemini_chat_completions(
    builder: RequestBuilder,
    model: &Model,
) -> Result<ChatCompletionsOutput> {
    let res = builder.send().await?;
    let status = res.status();
    let retry_after = parse_retry_after(res.headers());
    let data: Value = res.json().await?;
    if !status.is_success() {
        catch_error(&data, status.as_u16(), retry_after)?;
    }
    debug!("non-stream-data: {data}");
    harnx_core::llm_trace::response("vertexai", &data);
    gemini_extract_chat_completions_text(&data, model)
}

fn gemini_handle_part(
    handler: &mut SseHandler,
    part: &Value,
    index: usize,
    model: &Model,
) -> Result<()> {
    // String-valued `thought` was a local fixture format, not a Gemini wire part.
    if let (Some(true), Some(thought)) = (part["thought"].as_bool(), part["text"].as_str()) {
        handler.thought(thought)?;
    } else if let Some(text) = part["text"].as_str() {
        if index > 0 {
            handler.text("\n\n")?;
        }
        handler.text(text)?;
    } else if let (Some(name), Some(args)) = (
        part["functionCall"]["name"].as_str(),
        part["functionCall"]["args"].as_object(),
    ) {
        let thought_signature = part["thoughtSignature"]
            .as_str()
            .or_else(|| part["thought_signature"].as_str())
            .map(|v| v.to_string());
        // Tag provenance for Gemini thoughtSignature (issue #1804)
        let provenance = thought_signature.as_ref().map(|_| {
            use harnx_core::tool::{ReasoningProtocol, ReasoningProvenance};
            ReasoningProvenance {
                protocol: ReasoningProtocol::GeminiThoughtSignature,
                model: Some(model.real_name().to_string()),
            }
        });
        handler.tool_call(
            ToolCall::new(
                name.to_string(),
                json!(args),
                part["functionCall"]["id"].as_str().map(ToOwned::to_owned),
                thought_signature,
            )
            .with_provenance(provenance),
        )?;
    }
    Ok(())
}

/// Process one parsed chunk from a Gemini streaming response. Extracted
/// so per-chunk handling is testable in isolation. Unlike Claude/Bedrock
/// /OpenAI, Gemini has no accumulator state — each chunk carries complete
/// parts — so no state struct is needed.
fn gemini_handle_stream_chunk(handler: &mut SseHandler, data: &Value, model: &Model) -> Result<()> {
    if let Some(_err) = data["error"].as_object() {
        return crate::catch_stream_error(data);
    }
    if let Some(parts) = data["candidates"][0]["content"]["parts"].as_array() {
        // Thought and tool-call parts must not add leading answer separators.
        let mut text_index = 0;
        for part in parts {
            gemini_handle_part(handler, part, text_index, model)?;
            if part["text"].is_string() && part["thought"].as_bool() != Some(true) {
                text_index += 1;
            }
        }
    } else if let Some("SAFETY") = data["promptFeedback"]["blockReason"]
        .as_str()
        .or_else(|| data["candidates"][0]["finishReason"].as_str())
    {
        bail!("Blocked due to safety")
    }
    handler.set_usage(StreamingUsage {
        input_tokens: data["usageMetadata"]["promptTokenCount"].as_u64(),
        output_tokens: data["usageMetadata"]["candidatesTokenCount"].as_u64(),
        cached_tokens: data["usageMetadata"]["cachedContentTokenCount"].as_u64(),
        cache_write_tokens: None,
    });

    Ok(())
}

pub async fn gemini_chat_completions_streaming(
    builder: RequestBuilder,
    handler: &mut SseHandler,
    model: &Model,
) -> Result<()> {
    let model = model.clone();
    let res = builder.send().await?;
    let status = res.status();
    if !status.is_success() {
        let retry_after = parse_retry_after(res.headers());
        let data: Value = res.json().await?;
        catch_error(&data, status.as_u16(), retry_after)?;
    } else {
        let handle = |value: &str| -> Result<bool> {
            if handler.aborted() {
                return Ok(true);
            }
            let data: Value = serde_json::from_str(value)?;
            debug!("stream-data: {data}");
            harnx_core::llm_trace::stream_event("vertexai", &data);
            gemini_handle_stream_chunk(handler, &data, &model)?;
            Ok(false)
        };
        json_stream(res.bytes_stream(), handle).await?;
    }
    Ok(())
}

async fn embeddings(builder: RequestBuilder, _model: &Model) -> Result<EmbeddingsOutput> {
    let res = builder.send().await?;
    let status = res.status();
    let data: Value = res.json().await?;
    if !status.is_success() {
        catch_error(&data, status.as_u16(), None)?;
    }
    let res_body: EmbeddingsResBody =
        serde_json::from_value(data).context("Invalid embeddings data")?;
    let output = res_body
        .predictions
        .into_iter()
        .map(|v| v.embeddings.values)
        .collect();
    Ok(output)
}

#[derive(Deserialize)]
struct EmbeddingsResBody {
    predictions: Vec<EmbeddingsResBodyPrediction>,
}

#[derive(Deserialize)]
struct EmbeddingsResBodyPrediction {
    embeddings: EmbeddingsResBodyPredictionEmbeddings,
}

#[derive(Deserialize)]
struct EmbeddingsResBodyPredictionEmbeddings {
    values: Vec<f32>,
}

fn gemini_extract_chat_completions_text(
    data: &Value,
    model: &Model,
) -> Result<ChatCompletionsOutput> {
    let mut text_parts = vec![];
    let mut thought_parts = vec![];
    let mut tool_calls = vec![];
    if let Some(parts) = data["candidates"][0]["content"]["parts"].as_array() {
        for part in parts {
            if let (Some(true), Some(thought)) = (part["thought"].as_bool(), part["text"].as_str())
            {
                thought_parts.push(thought);
            } else if let Some(text) = part["text"].as_str() {
                text_parts.push(text);
            }
            if let (Some(name), Some(args)) = (
                part["functionCall"]["name"].as_str(),
                part["functionCall"]["args"].as_object(),
            ) {
                let thought_signature = part["thoughtSignature"]
                    .as_str()
                    .or_else(|| part["thought_signature"].as_str())
                    .map(|v| v.to_string());
                // Tag provenance for Gemini thoughtSignature (issue #1804)
                let provenance = thought_signature.as_ref().map(|_| {
                    use harnx_core::tool::{ReasoningProtocol, ReasoningProvenance};
                    ReasoningProvenance {
                        protocol: ReasoningProtocol::GeminiThoughtSignature,
                        model: Some(model.real_name().to_string()),
                    }
                });
                tool_calls.push(
                    ToolCall::new(
                        name.to_string(),
                        json!(args),
                        part["functionCall"]["id"].as_str().map(ToOwned::to_owned),
                        thought_signature,
                    )
                    .with_provenance(provenance),
                );
            }
        }
    }

    let text = text_parts.join("\n\n");
    let thought = if thought_parts.is_empty() {
        None
    } else {
        Some(thought_parts.join("\n\n"))
    };
    if text.is_empty() && tool_calls.is_empty() && thought.is_none() {
        if let Some("SAFETY") = data["promptFeedback"]["blockReason"]
            .as_str()
            .or_else(|| data["candidates"][0]["finishReason"].as_str())
        {
            bail!("Blocked due to safety")
        } else {
            bail!("Invalid response data: {data}");
        }
    }
    let output = ChatCompletionsOutput {
        text,
        tool_calls,
        thought,
        id: None,
        input_tokens: data["usageMetadata"]["promptTokenCount"].as_u64(),
        output_tokens: data["usageMetadata"]["candidatesTokenCount"].as_u64(),
        cached_tokens: data["usageMetadata"]["cachedContentTokenCount"].as_u64(),
        cache_write_tokens: None,
    };
    Ok(output)
}

/// Builds the request body for Gemini chat completions.
///
/// For Gemini native (API key auth): expands `cid:` refs to `fileData` (via pre-expansion)
/// or `inlineData` (fallback). The caller pre-expands cid: refs and passes the map.
///
/// For Vertex AI: empty map is passed; runtime pre-pass already inlined all images.
pub fn gemini_build_chat_completions_body(
    data: ChatCompletionsData,
    model: &Model,
    expanded_attachments: HashMap<String, ExpandedAttachment>,
) -> Result<Value> {
    let ChatCompletionsData {
        mut messages,
        temperature,
        top_p,
        functions,
        stream: _,
        attachments_dir: _, // Already used for expansion, don't need it here
    } = data;

    // Use ExpandedAttachment to emit proper JSON
    use harnx_core::attachments::CID_PREFIX;

    let system_message = extract_system_message(&mut messages);

    let attachment_placeholder = |_url: &str| {
        json!({
            "text": "[attachment unavailable: missing expanded attachment]"
        })
    };
    let attachment_part = |url: &str| {
        if let Some(expanded) = expanded_attachments.get(url) {
            match expanded {
                ExpandedAttachment::RemoteRef {
                    ref_id, mime_type, ..
                } => json!({ "fileData": { "mimeType": mime_type, "fileUri": ref_id } }),
                ExpandedAttachment::DataUri { data, mime_type } => {
                    json!({ "inlineData": { "mimeType": mime_type, "data": data } })
                }
            }
        } else {
            attachment_placeholder(url)
        }
    };

    let mut network_image_urls = vec![];
    let contents: Vec<Value> = messages
        .into_iter()
        .flat_map(|message| {
            let Message { role, content, .. } = message;
            let role = match role {
                MessageRole::User => "user",
                _ => "model",
            };
               match content {
                    MessageContent::Text(text) => vec![json!({
                        "role": role,
                        "parts": [{ "text": text }]
                    })],
                    MessageContent::Array(list) => {
                        let parts: Vec<Value> = list
                            .into_iter()
                            .map(|item| match item {
                                MessageContentPart::Text { text } => json!({"text": text}),
                                MessageContentPart::ImageUrl { image_url: ImageUrl { url } } => {
                                    if url.starts_with(CID_PREFIX) {
                                        attachment_part(&url)
                                    } else if let Some((mime_type, data)) = url.strip_prefix("data:").and_then(|v| v.split_once(";base64,")) {
                                        json!({ "inlineData": { "mimeType": mime_type, "data": data } })
                                    } else {
                                        network_image_urls.push(url.clone());
                                        json!({ "url": url })
                                    }
                                },
                            })
                            .collect();
                        vec![json!({ "role": role, "parts": parts })]
                    },
                    MessageContent::ToolCalls(MessageContentToolCalls {
                        tool_results,
                        text,
                        thought,
                        ..
                    }) => {
                        let mut model_parts = vec![];
                        // Only emit thought text part for native Gemini reasoning (issue #1804)
                        // Foreign thought text must not be promoted to a native reasoning part.
                        let is_gemini_native = tool_results.first().map(|r| {
                            r.call.compatible_signature(
                                harnx_core::tool::ReasoningProtocol::GeminiThoughtSignature,
                                model.real_name(),
                            ).is_some()
                        }).unwrap_or(false);
                        if let Some(thought) = thought.filter(|thought| !thought.is_empty()) {
                            if is_gemini_native {
                                model_parts.push(json!({ "text": thought, "thought": true }));
                            }
                        }
                        if !text.is_empty() {
                            model_parts.push(json!({ "text": text }));
                        }
                        for (idx, tool_result) in tool_results.iter().enumerate() {
                            let mut call_obj = json!({
                                "name": tool_result.call.name,
                                "args": tool_result.call.arguments,
                            });
                            if let Some(id) = &tool_result.call.id {
                                call_obj["id"] = id.clone().into();
                            }
                            let mut part_obj = json!({ "functionCall": call_obj });
                            // Check signature compatibility (issue #1804)
                            let compatible_sig = tool_result.call.compatible_signature(
                                harnx_core::tool::ReasoningProtocol::GeminiThoughtSignature,
                                model.real_name(),
                            );
                            if let Some(signature) = compatible_sig {
                                if let Some(obj) = part_obj.as_object_mut() {
                                    obj.insert(
                                        "thoughtSignature".to_string(),
                                        signature.to_string().into(),
                                    );
                                }
                            } else if idx == 0 {
                                // First functionCall of each step must carry a signature when
                                // importing foreign/unknown history (Google FAQ).
                                // Use placeholder for incompatible/unknown signatures.
                                if let Some(obj) = part_obj.as_object_mut() {
                                    obj.insert(
                                        "thoughtSignature".to_string(),
                                        GEMINI_IMPORTED_HISTORY_PLACEHOLDER.into(),
                                    );
                                }
                            }
                            model_parts.push(part_obj);
                        }
                        let mut function_parts: Vec<Value> = Vec::new();
                for tool_result in &tool_results {
                    let mut function_part = json!({
                        "functionResponse": {
                            "name": tool_result.call.name,
                            "response": {
                                "name": tool_result.call.name,
                                "content": tool_result.output,
                            }
                        }
                    });
                    if let Some(id) = &tool_result.call.id {
                        function_part["functionResponse"]["id"] = id.clone().into();
                    }
                    function_parts.push(function_part);
                }
                for tool_result in &tool_results {
                    for part in &tool_result.content {
                        if let MessageContentPart::ImageUrl {
                            image_url: ImageUrl { url },
                        } = part
                        {
                            if url.starts_with(CID_PREFIX)
                                || url.strip_prefix("data:")
                                    .and_then(|v| v.split_once(";base64,"))
                                    .is_some()
                            {
                                function_parts.push(
                                    json!({ "text": format!("[Tool {} returned image]", tool_result.call.name) }),
                                );
                                function_parts.push(if url.starts_with(CID_PREFIX) {
                                    attachment_part(url)
                                } else if let Some((mime_type, data)) =
                                    url.strip_prefix("data:").and_then(|v| v.split_once(";base64,"))
                                {
                                    json!({
                                        "inlineData": { "mimeType": mime_type, "data": data }
                                    })
                                } else {
                                    unreachable!()
                                });
                            }
                        }
                    }
                }
                vec![
                    json!({ "role": "model", "parts": model_parts }),
                    json!({ "role": "user", "parts": function_parts }),
                        ]
                    }
                }
        })
        .collect();

    if !network_image_urls.is_empty() {
        bail!(
            "The model does not support network images: {:?}",
            network_image_urls
        );
    }

    let mut body = json!({ "contents": contents, "generationConfig": {} });

    if let Some(parts) = system_message {
        let gemini_parts: Vec<Value> = parts.iter().map(|text| json!({"text": text})).collect();
        body["systemInstruction"] = json!({"parts": gemini_parts});
    }

    if let Some(v) = model.max_tokens_param() {
        body["generationConfig"]["maxOutputTokens"] = v.into();
    }
    if let Some(v) = temperature {
        body["generationConfig"]["temperature"] = v.into();
    }
    if let Some(v) = top_p {
        body["generationConfig"]["topP"] = v.into();
    }

    if let Some(functions) = functions {
        // A function without parameters is declared without a schema.
        // `parametersJsonSchema` takes the schema as the tool declared it;
        // the older `parameters` field accepts only an OpenAPI-style subset.
        let function_declarations: Vec<_> = functions
            .into_iter()
            .map(|function| {
                if function.parameters.is_empty_properties() {
                    json!({
                        "name": function.name,
                        "description": function.description,
                    })
                } else {
                    json!({
                        "name": function.name,
                        "description": function.description,
                        "parametersJsonSchema": function.parameters,
                    })
                }
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": function_declarations }]);
    }

    Ok(body)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelCategory {
    Gemini,
    Claude,
    Mistral,
}

impl FromStr for ModelCategory {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        if s.starts_with("gemini") {
            Ok(ModelCategory::Gemini)
        } else if s.starts_with("claude") {
            Ok(ModelCategory::Claude)
        } else if s.starts_with("mistral") || s.starts_with("codestral") {
            Ok(ModelCategory::Mistral)
        } else {
            unsupported_model!(s)
        }
    }
}

pub async fn prepare_gcloud_access_token(
    client: &reqwest::Client,
    client_name: &str,
    adc_file: &Option<String>,
) -> Result<()> {
    if !is_valid_access_token(client_name) {
        let (token, expires_in) = fetch_access_token(client, adc_file)
            .await
            .with_context(|| "Failed to fetch access token")?;
        let expires_at = Utc::now()
            + Duration::try_seconds(expires_in)
                .ok_or_else(|| anyhow!("Failed to parse expires_in of access_token"))?;
        set_access_token(client_name, token, expires_at.timestamp())
    }
    Ok(())
}

async fn fetch_access_token(
    client: &reqwest::Client,
    file: &Option<String>,
) -> Result<(String, i64)> {
    let credentials = load_adc(file).await?;
    let value: Value = client
        .post("https://oauth2.googleapis.com/token")
        .json(&credentials)
        .send()
        .await?
        .json()
        .await?;

    if let (Some(access_token), Some(expires_in)) =
        (value["access_token"].as_str(), value["expires_in"].as_i64())
    {
        Ok((access_token.to_string(), expires_in))
    } else if let Some(err_msg) = value["error_description"].as_str() {
        bail!("{err_msg}")
    } else {
        bail!("Invalid response data: {value}")
    }
}

async fn load_adc(file: &Option<String>) -> Result<Value> {
    let adc_file = file
        .as_ref()
        .map(PathBuf::from)
        .or_else(default_adc_file)
        .ok_or_else(|| anyhow!("No application_default_credentials.json"))?;
    let data = tokio::fs::read_to_string(adc_file).await?;
    let data: Value = serde_json::from_str(&data)?;
    if let (Some(client_id), Some(client_secret), Some(refresh_token)) = (
        data["client_id"].as_str(),
        data["client_secret"].as_str(),
        data["refresh_token"].as_str(),
    ) {
        Ok(json!({
            "client_id": client_id,
            "client_secret": client_secret,
            "refresh_token": refresh_token,
            "grant_type": "refresh_token",
        }))
    } else {
        bail!("Invalid application_default_credentials.json")
    }
}

#[cfg(not(windows))]
fn default_adc_file() -> Option<PathBuf> {
    let mut path = dirs::home_dir()?;
    path.push(".config");
    path.push("gcloud");
    path.push("application_default_credentials.json");
    Some(path)
}

#[cfg(windows)]
fn default_adc_file() -> Option<PathBuf> {
    let mut path = dirs::config_dir()?;
    path.push("gcloud");
    path.push("application_default_credentials.json");
    Some(path)
}

fn strip_model_version(name: &str) -> &str {
    match name.split_once('@') {
        Some((v, _)) => v,
        None => name,
    }
}

/// A tool-result turn is serialized as a `user` role turn whose parts carry
/// `functionResponse` objects (Gemini only accepts `user`/`model` roles).
/// Tests locate that turn by its payload rather than a role string.
#[cfg(test)]
fn content_has_function_response(content: &serde_json::Value) -> bool {
    content["parts"]
        .as_array()
        .is_some_and(|parts| parts.iter().any(|p| p.get("functionResponse").is_some()))
}

#[cfg(test)]
mod tests {
    fn assert_output_usage(actual: &ChatCompletionsOutput, expected: &CompletionTokenUsage) {
        assert_eq!(
            (
                actual.input_tokens,
                actual.output_tokens,
                actual.cached_tokens,
                actual.cache_write_tokens,
            ),
            (
                Some(expected.input_tokens),
                Some(expected.output_tokens),
                Some(expected.cached_tokens),
                // Gemini has no cache write count to report.
                None,
            )
        );
        assert!(expected.input_tokens >= expected.cached_tokens + expected.cache_write_tokens);
    }

    fn assert_usage(actual: &CompletionTokenUsage, expected: &CompletionTokenUsage) {
        assert_eq!(actual, expected);
        assert!(actual.input_tokens >= actual.cached_tokens + actual.cache_write_tokens);
    }

    #[test]
    fn gemini_usage_keeps_cache_read_as_subset_on_both_paths() {
        let response = json!({
            "candidates": [{"content": {"parts": [{"text": "Hello"}]}}],
            "usageMetadata": {
                "promptTokenCount": 100,
                "candidatesTokenCount": 10,
                "cachedContentTokenCount": 30
            }
        });
        let model = Model::new("vertexai", "gemini-2.0-flash");
        let output = gemini_extract_chat_completions_text(&response, &model)
            .expect("non-streaming Gemini response should parse");
        let expected = CompletionTokenUsage {
            input_tokens: 100,
            output_tokens: 10,
            cached_tokens: 30,
            cache_write_tokens: 0,
        };
        assert_output_usage(&output, &expected);

        let (tx, _rx) = unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());
        gemini_handle_stream_chunk(&mut handler, &response, &model)
            .expect("streaming Gemini chunk should parse");
        let (_, _, _, usage) = handler.take();
        assert_usage(&usage, &expected);
    }

    #[test]
    fn gemini_without_usage_metadata_reports_no_counts_on_both_paths() {
        let response = json!({"candidates": [{"content": {"parts": [{"text": "Hello"}]}}]});
        let model = Model::new("vertexai", "gemini-2.0-flash");
        let output = gemini_extract_chat_completions_text(&response, &model)
            .expect("usage-less Gemini response should parse");
        assert_eq!(
            (
                output.input_tokens,
                output.output_tokens,
                output.cached_tokens,
                output.cache_write_tokens,
            ),
            (None, None, None, None)
        );

        let (tx, _rx) = unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());
        gemini_handle_stream_chunk(&mut handler, &response, &model)
            .expect("usage-less Gemini chunk should parse");
        let reported = handler.usage();
        assert_eq!(
            (
                reported.input_tokens,
                reported.output_tokens,
                reported.cached_tokens,
                reported.cache_write_tokens,
            ),
            (None, None, None, None)
        );
    }

    #[test]
    fn gemini_serializer_appends_tool_images_after_function_responses() {
        let mut first_tool_call = ToolCall::new(
            "first_tool".to_string(),
            json!({"arg": 1}),
            Some("call_1".to_string()),
            None,
        );
        first_tool_call.thought_signature = Some("sig_1".to_string());
        let mut first_tool_result =
            harnx_core::tool::ToolResult::new(first_tool_call, json!({"status": "ok"}));
        first_tool_result.content = vec![MessageContentPart::ImageUrl {
            image_url: ImageUrl {
                url: "data:image/png;base64,aGVsbG8=".to_string(),
            },
        }];

        let second_tool_call = ToolCall::new(
            "second_tool".to_string(),
            json!({"arg": 2}),
            Some("call_2".to_string()),
            None,
        );
        let second_tool_result =
            harnx_core::tool::ToolResult::new(second_tool_call, json!({"status": "ok2"}));

        let messages = vec![
            Message::new(
                MessageRole::User,
                MessageContent::Text("Run tools".to_string()),
            ),
            Message::new(
                MessageRole::Tool,
                MessageContent::ToolCalls(MessageContentToolCalls::new(
                    vec![first_tool_result, second_tool_result],
                    "Calling tools".to_string(),
                    None,
                )),
            ),
        ];
        let body = gemini_build_chat_completions_body(
            ChatCompletionsData {
                messages,
                temperature: None,
                top_p: None,
                functions: None,
                stream: true,
                attachments_dir: None,
            },
            &Model::new("gemini", "gemini-2.5-pro"),
            HashMap::new(),
        )
        .unwrap();

        let contents = body["contents"].as_array().unwrap();
        let function_turn = contents
            .iter()
            .find(|content| content_has_function_response(content))
            .expect("tool results must serialize to a functionResponse turn");
        assert_eq!(function_turn["role"], "user");
        let parts = function_turn["parts"].as_array().unwrap();
        assert_gemini_tool_image_parts(parts);
    }

    fn assert_gemini_tool_image_parts(parts: &[Value]) {
        assert_eq!(parts.len(), 4);
        let response_names = [
            &parts[0]["functionResponse"]["name"],
            &parts[1]["functionResponse"]["name"],
        ];
        assert_eq!(
            response_names,
            [&json!("first_tool"), &json!("second_tool")]
        );
        let image_fields = [
            &parts[2]["text"],
            &parts[3]["inlineData"]["mimeType"],
            &parts[3]["inlineData"]["data"],
        ];
        assert_eq!(
            image_fields,
            [
                &json!("[Tool first_tool returned image]"),
                &json!("image/png"),
                &json!("aGVsbG8=")
            ]
        );
    }

    #[test]
    fn gemini_serializer_leaves_no_image_tool_turn_unchanged() {
        let tool_call = ToolCall::new(
            "plain_tool".to_string(),
            json!({"arg": 1}),
            Some("call_plain".to_string()),
            None,
        );
        let tool_result = harnx_core::tool::ToolResult::new(tool_call, json!({"status": "ok"}));
        let messages = vec![
            Message::new(
                MessageRole::User,
                MessageContent::Text("Run tool".to_string()),
            ),
            Message::new(
                MessageRole::Tool,
                MessageContent::ToolCalls(MessageContentToolCalls::new(
                    vec![tool_result],
                    "Calling tool".to_string(),
                    None,
                )),
            ),
        ];
        let body = gemini_build_chat_completions_body(
            ChatCompletionsData {
                messages,
                temperature: None,
                top_p: None,
                functions: None,
                stream: true,
                attachments_dir: None,
            },
            &Model::new("gemini", "gemini-2.5-pro"),
            HashMap::new(),
        )
        .unwrap();

        let contents = body["contents"].as_array().unwrap();
        let function_turn = contents
            .iter()
            .find(|content| content_has_function_response(content))
            .expect("tool results must serialize to a functionResponse turn");
        assert_eq!(function_turn["role"], "user");
        let parts = function_turn["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["functionResponse"]["name"], "plain_tool");
        assert!(parts[0]["inlineData"].is_null());
    }

    use super::*;
    use harnx_core::abort::create_abort_signal;
    use tokio::sync::mpsc::unbounded_channel;

    /// Regression guard: two functionCalls in one Gemini streaming
    /// response (arriving as two separate chunks) must emit each
    /// exactly once. Unlike Claude/Bedrock, Gemini chunks are
    /// self-contained so there's no accumulator to leak between
    /// calls — this test locks that invariant in.
    #[test]
    fn two_function_calls_in_one_response_do_not_double_emit() {
        let (tx, _rx) = unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());

        let chunks = [
            json!({
                "candidates": [{"content": {"parts": [{
                    "functionCall": {"name": "Bash", "args": {"cmd": "pwd"}}
                }]}}]
            }),
            json!({
                "candidates": [{"content": {"parts": [{
                    "functionCall": {"name": "Bash", "args": {"cmd": "ls"}}
                }]}}]
            }),
        ];

        for chunk in &chunks {
            let model = Model::new("vertexai", "gemini-2.0-flash");
            gemini_handle_stream_chunk(&mut handler, chunk, &model)
                .expect("stream chunk should process");
        }

        let calls = handler.tool_calls();
        assert_eq!(
            calls.len(),
            2,
            "each functionCall chunk must be emitted exactly once"
        );
        assert_eq!(calls[0].arguments, json!({"cmd": "pwd"}));
        assert_eq!(calls[1].arguments, json!({"cmd": "ls"}));
    }

    /// Regression guard: two functionCalls delivered in the SAME chunk
    /// (Gemini sometimes batches parts) must still emit as two distinct
    /// calls.
    #[test]
    fn two_function_calls_in_one_chunk_do_not_double_emit() {
        let (tx, _rx) = unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());

        let chunk = json!({
            "candidates": [{"content": {"parts": [
                {"functionCall": {"name": "Bash", "args": {"cmd": "pwd"}}},
                {"functionCall": {"name": "Bash", "args": {"cmd": "ls"}}}
            ]}}]
        });
        let model = Model::new("vertexai", "gemini-2.0-flash");
        gemini_handle_stream_chunk(&mut handler, &chunk, &model)
            .expect("stream chunk should process");

        let calls = handler.tool_calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].arguments, json!({"cmd": "pwd"}));
        assert_eq!(calls[1].arguments, json!({"cmd": "ls"}));
    }

    #[test]
    fn boolean_thought_flag_does_not_hide_function_call_signature() {
        let (tx, _rx) = unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());
        let response = json!({
            "candidates": [{"content": {"parts": [{
                "functionCall": {"name": "Bash", "args": {"cmd": "pwd"}},
                "thought": true,
                "thoughtSignature": "sig_gemini_xyz"
            }]}}]
        });
        let model = Model::new("gemini", "gemini-2.5-pro");

        gemini_handle_stream_chunk(&mut handler, &response, &model).unwrap();
        let (_, _, tool_calls, _) = handler.take();
        let output = gemini_extract_chat_completions_text(&response, &model).unwrap();

        for calls in [tool_calls, output.tool_calls] {
            assert_eq!(calls.len(), 1);
            assert_eq!(
                calls[0].thought_signature.as_deref(),
                Some("sig_gemini_xyz")
            );
            assert!(calls[0].reasoning_provenance.is_some());
        }
    }

    #[test]
    fn streaming_boolean_thought_parts_are_separate_from_answer() {
        let (tx, _rx) = unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());
        let response = json!({
            "candidates": [{"content": {"parts": [
                {"text": "plan A", "thought": true},
                {"text": "answer"}
            ]}}]
        });
        let model = Model::new("gemini", "gemini-2.5-pro");

        gemini_handle_stream_chunk(&mut handler, &response, &model).unwrap();

        let (text, thought, tool_calls, _) = handler.take();
        assert_eq!(thought.as_deref(), Some("plan A"));
        assert_eq!(text, "answer");
        assert!(tool_calls.is_empty());
    }

    #[test]
    fn non_streaming_boolean_thought_parts_are_separate_from_answer() {
        let response = json!({
            "candidates": [{"content": {"parts": [
                {"text": "plan A", "thought": true},
                {"text": "answer"}
            ]}}]
        });
        let model = Model::new("gemini", "gemini-2.5-pro");

        let output = gemini_extract_chat_completions_text(&response, &model).unwrap();

        assert_eq!(output.thought.as_deref(), Some("plan A"));
        assert_eq!(output.text, "answer");
        assert!(output.tool_calls.is_empty());
    }

    #[test]
    fn false_thought_flag_is_answer_text_in_streaming_and_non_streaming() {
        let (tx, _rx) = unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());
        let response = json!({
            "candidates": [{"content": {"parts": [
                {"text": "x", "thought": false}
            ]}}]
        });
        let model = Model::new("gemini", "gemini-2.5-pro");

        gemini_handle_stream_chunk(&mut handler, &response, &model).unwrap();
        let (text, thought, _, _) = handler.take();
        assert_eq!(text, "x");
        assert_eq!(thought, None);

        let output = gemini_extract_chat_completions_text(&response, &model).unwrap();
        assert_eq!(output.text, "x");
        assert_eq!(output.thought, None);
    }

    #[test]
    fn streaming_separates_answer_parts_without_counting_thought_parts() {
        let (tx, _rx) = unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());
        let response = json!({
            "candidates": [{"content": {"parts": [
                {"text": "plan A", "thought": true},
                {"text": "answer"},
                {"text": "plan B", "thought": true},
                {"text": "x", "thought": false}
            ]}}]
        });
        let model = Model::new("gemini", "gemini-2.5-pro");

        gemini_handle_stream_chunk(&mut handler, &response, &model).unwrap();

        let (text, thought, _, _) = handler.take();
        assert_eq!(text, "answer\n\nx");
        assert_eq!(thought.as_deref(), Some("plan Aplan B"));
    }

    fn streaming_thought_output() -> (String, Option<String>, Vec<ToolCall>, Model) {
        let (tx, _rx) = unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());
        let chunk = json!({
            "candidates": [{"content": {"parts": [
                {"text": "Plan the call.", "thought": true},
                {"text": "Running ls."},
                {
                    "functionCall": {"id": "gemini-call-17", "name": "Bash", "args": {"cmd": "ls"}},
                    "thoughtSignature": "sig_gemini_xyz"
                }
            ]}}]
        });
        let model = Model::new("gemini", "gemini-2.5-pro");
        gemini_handle_stream_chunk(&mut handler, &chunk, &model).unwrap();
        let non_stream = gemini_extract_chat_completions_text(&chunk, &model).unwrap();
        assert_gemini_streamed_thought(
            &non_stream.text,
            non_stream.thought.as_deref(),
            &non_stream.tool_calls,
        );
        assert_eq!(
            non_stream.tool_calls[0].id.as_deref(),
            Some("gemini-call-17")
        );
        let (text, thought, tool_calls, _) = handler.take();
        assert_eq!(tool_calls[0].id.as_deref(), Some("gemini-call-17"));
        (text, thought, tool_calls, model)
    }

    fn assert_gemini_streamed_thought(text: &str, thought: Option<&str>, tool_calls: &[ToolCall]) {
        assert_eq!(text, "Running ls.");
        assert_eq!(
            thought,
            Some("Plan the call."),
            "thought part must reach the dedicated thought buffer (not text)"
        );
        assert!(
            !text.contains("Plan the call."),
            "thought must not leak into text buffer; got {text:?}"
        );
        assert_gemini_signed_call(tool_calls);
    }

    fn assert_gemini_signed_call(tool_calls: &[ToolCall]) {
        assert_eq!(tool_calls.len(), 1);
        assert_eq!(
            tool_calls[0].thought_signature.as_deref(),
            Some("sig_gemini_xyz"),
            "thoughtSignature on functionCall must reach ToolCall.thought_signature"
        );
    }

    fn assert_gemini_replayed_text(parts: &[Value]) {
        assert_eq!(parts.len(), 3);
        assert_eq!(
            (&parts[0], parts[0].get("thoughtSignature"), &parts[1]),
            (
                &json!({"text": "Plan the call.", "thought": true}),
                None,
                &json!({"text": "Running ls."})
            )
        );
    }

    /// End-to-end thought + thoughtSignature round-trip for Gemini/Vertex AI.
    ///
    /// Verifies Gemini's boolean thought flag and that `thoughtSignature` on a
    /// functionCall survives parsing and replay.
    #[test]
    fn gemini_streaming_thought_roundtrips_into_next_request_body() {
        use harnx_core::message::{Message, MessageContent, MessageContentToolCalls, MessageRole};
        use harnx_core::tool::ToolResult;

        let (text, thought, tool_calls, mut model) = streaming_thought_output();
        assert_gemini_streamed_thought(&text, thought.as_deref(), &tool_calls);

        // Now feed it back through the serialiser and confirm the next
        // request body carries thought + thoughtSignature on the model turn.
        let tool_result = ToolResult::new(tool_calls.into_iter().next().unwrap(), json!("ok"));
        let messages = vec![
            Message::new(
                MessageRole::User,
                MessageContent::Text("Run a command".to_string()),
            ),
            Message::new(
                MessageRole::Tool,
                MessageContent::ToolCalls(MessageContentToolCalls::new(
                    vec![tool_result],
                    text,
                    thought,
                )),
            ),
        ];
        model.set_max_tokens(Some(4096), true);
        let body = gemini_build_chat_completions_body(
            test_streaming_completion_data(messages),
            &model,
            HashMap::new(),
        )
        .unwrap();

        let contents = body["contents"].as_array().unwrap();
        let model_turn = contents
            .iter()
            .find(|c| c["role"] == "model")
            .expect("must have a model role turn after the user message");
        let parts = model_turn["parts"].as_array().unwrap();
        assert_gemini_replayed_text(parts);
        let fcall_part = &parts[2];
        assert!(fcall_part["functionCall"].is_object());
        assert_eq!(fcall_part["functionCall"]["id"], "gemini-call-17");
        let response = contents
            .iter()
            .flat_map(|c| c["parts"].as_array().unwrap())
            .find_map(|p| p.get("functionResponse"))
            .unwrap();
        assert_eq!(response["id"], "gemini-call-17");
        assert_eq!(
            fcall_part["thoughtSignature"], "sig_gemini_xyz",
            "thoughtSignature must be echoed verbatim alongside the functionCall"
        );
    }

    #[test]
    fn gemini_producers_tag_provenance_on_streaming_and_non_streaming() {
        use harnx_core::abort::create_abort_signal;
        use harnx_core::tool::{ReasoningProtocol, ReasoningProvenance};
        use tokio::sync::mpsc::unbounded_channel;

        let model = Model::new("gemini", "gemini-provenance-model");
        let response = json!({
            "candidates": [{"content": {"parts": [{
                "functionCall": {"name": "Bash", "args": {"command": "pwd"}},
                "thoughtSignature": "non-stream-sig"
            }]}}]
        });
        let output = gemini_extract_chat_completions_text(&response, &model).unwrap();
        assert_eq!(
            output.tool_calls[0].reasoning_provenance,
            Some(ReasoningProvenance {
                protocol: ReasoningProtocol::GeminiThoughtSignature,
                model: Some("gemini-provenance-model".to_string()),
            })
        );

        let (tx, _rx) = unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());
        let chunk = json!({
            "candidates": [{"content": {"parts": [{
                "functionCall": {"name": "Bash", "args": {"command": "pwd"}},
                "thoughtSignature": "stream-sig"
            }]}}]
        });
        gemini_handle_stream_chunk(&mut handler, &chunk, &model).unwrap();
        assert_eq!(
            handler.tool_calls()[0].reasoning_provenance,
            Some(ReasoningProvenance {
                protocol: ReasoningProtocol::GeminiThoughtSignature,
                model: Some("gemini-provenance-model".to_string()),
            })
        );
    }

    fn anthropic_test_call() -> ToolCall {
        use harnx_core::tool::{ReasoningProtocol, ReasoningProvenance};

        ToolCall::new(
            "ClaudeTool".to_string(),
            json!({"value": 1}),
            Some("toolu_claude".to_string()),
            Some("claude-signature".to_string()),
        )
        .with_provenance(Some(ReasoningProvenance {
            protocol: ReasoningProtocol::AnthropicThinking,
            model: Some("claude-sonnet".to_string()),
        }))
    }

    fn reasoning_tool_message(call: ToolCall, thought: &str) -> Message {
        use harnx_core::tool::ToolResult;

        Message::new(
            MessageRole::Tool,
            MessageContent::ToolCalls(MessageContentToolCalls::new(
                vec![ToolResult::new(call, json!({"ok": true}))],
                String::new(),
                Some(thought.to_string()),
            )),
        )
    }

    fn test_completion_data(messages: Vec<Message>) -> ChatCompletionsData {
        ChatCompletionsData {
            messages,
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        }
    }

    fn test_streaming_completion_data(messages: Vec<Message>) -> ChatCompletionsData {
        let mut data = test_completion_data(messages);
        data.stream = true;
        data
    }

    fn gemini_model_parts(body: &Value) -> Vec<&Value> {
        body["contents"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|content| content["role"] == "model")
            .flat_map(|content| content["parts"].as_array().unwrap())
            .collect()
    }

    #[test]
    fn gemini_builder_replays_native_thought_before_signed_function_call() {
        use harnx_core::tool::{ReasoningProtocol, ReasoningProvenance};

        let model = Model::new("gemini", "gemini-2.5-pro");
        let call = ToolCall::new(
            "Bash".to_string(),
            json!({"cmd": "ls"}),
            Some("native-call".to_string()),
            Some("native-signature".to_string()),
        )
        .with_provenance(Some(ReasoningProvenance {
            protocol: ReasoningProtocol::GeminiThoughtSignature,
            model: Some(model.real_name().to_string()),
        }));
        let body = gemini_build_chat_completions_body(
            test_completion_data(vec![reasoning_tool_message(call, "Plan the call.")]),
            &model,
            HashMap::new(),
        )
        .unwrap();
        let parts = gemini_model_parts(&body);

        assert_eq!(parts.len(), 2);
        assert_eq!(
            *parts[0],
            json!({"text": "Plan the call.", "thought": true})
        );
        assert_eq!(
            *parts[1],
            json!({
                "functionCall": {"name": "Bash", "args": {"cmd": "ls"}, "id": "native-call"},
                "thoughtSignature": "native-signature"
            })
        );
    }

    #[test]
    fn gemini_builder_omits_empty_or_missing_thought_without_losing_signature() {
        use harnx_core::tool::{ReasoningProtocol, ReasoningProvenance, ToolResult};

        let model = Model::new("gemini", "gemini-2.5-pro");
        let call = ToolCall::new(
            "Bash".to_string(),
            json!({"cmd": "ls"}),
            None,
            Some("native-signature".to_string()),
        )
        .with_provenance(Some(ReasoningProvenance {
            protocol: ReasoningProtocol::GeminiThoughtSignature,
            model: Some(model.real_name().to_string()),
        }));
        for thought in [None, Some(String::new())] {
            let history = vec![Message::new(
                MessageRole::Tool,
                MessageContent::ToolCalls(MessageContentToolCalls::new(
                    vec![ToolResult::new(call.clone(), json!({"ok": true}))],
                    String::new(),
                    thought,
                )),
            )];
            let body = gemini_build_chat_completions_body(
                test_completion_data(history),
                &model,
                HashMap::new(),
            )
            .unwrap();
            let parts = gemini_model_parts(&body);

            assert_eq!(parts.len(), 1);
            let part = parts[0];
            assert_eq!(
                (
                    part["functionCall"].is_object(),
                    &part["thoughtSignature"],
                    part.get("thought")
                ),
                (true, &json!("native-signature"), None)
            );
        }
    }

    #[test]
    fn gemini_builder_imports_anthropic_and_legacy_history() {
        let legacy: ToolCall = serde_json::from_str(
            r#"{"name":"LegacyTool","arguments":{},"id":"legacy-call","thought_signature":"legacy-signature"}"#,
        )
        .unwrap();
        let history = vec![
            reasoning_tool_message(anthropic_test_call(), "claude thought"),
            reasoning_tool_message(legacy.clone(), "legacy thought"),
        ];
        let body = gemini_build_chat_completions_body(
            test_completion_data(history),
            &Model::new("gemini", "gemini-2.5-pro"),
            HashMap::new(),
        )
        .unwrap();
        let parts = gemini_model_parts(&body);
        assert!(parts.iter().all(|part| part.get("thought").is_none()));
        let function_calls: Vec<&&Value> = parts
            .iter()
            .filter(|part| part["functionCall"].is_object())
            .collect();
        assert_eq!(function_calls.len(), 2);
        assert!(function_calls.iter().all(|part| {
            part["thoughtSignature"] == GEMINI_IMPORTED_HISTORY_PLACEHOLDER
                && part["thoughtSignature"] != "claude-signature"
                && part["thoughtSignature"] != "legacy-signature"
        }));

        let saved_legacy = serde_json::to_string(&legacy).unwrap();
        assert!(!saved_legacy.contains("reasoning_provenance"));
        let restored: ToolCall = serde_json::from_str(&saved_legacy).unwrap();
        assert_eq!(
            restored.thought_signature.as_deref(),
            Some("legacy-signature")
        );
        assert_eq!(restored.reasoning_provenance, None);
    }

    #[test]
    fn gemini_imported_parallel_calls_placeholder_only_first_part() {
        use harnx_core::tool::ToolResult;

        let first_call = anthropic_test_call();
        let mut second_call = anthropic_test_call();
        second_call.name = "SecondClaudeTool".to_string();
        let history = vec![Message::new(
            MessageRole::Tool,
            MessageContent::ToolCalls(MessageContentToolCalls::new(
                vec![
                    ToolResult::new(first_call, json!({"first": true})),
                    ToolResult::new(second_call, json!({"second": true})),
                ],
                String::new(),
                Some("claude thought".to_string()),
            )),
        )];

        let body = gemini_build_chat_completions_body(
            test_completion_data(history),
            &Model::new("gemini", "gemini-2.5-pro"),
            HashMap::new(),
        )
        .unwrap();
        let parts = gemini_model_parts(&body);
        assert!(parts.iter().all(|part| part.get("thought").is_none()));
        let function_calls: Vec<_> = parts
            .into_iter()
            .filter(|part| part["functionCall"].is_object())
            .collect();

        assert_eq!(function_calls.len(), 2);
        assert_eq!(
            function_calls[0]["thoughtSignature"],
            GEMINI_IMPORTED_HISTORY_PLACEHOLDER
        );
        assert!(function_calls[1].get("thoughtSignature").is_none());
    }

    #[test]
    fn gemini_import_build_does_not_mutate_anthropic_history() {
        use harnx_core::tool::ReasoningProtocol;

        let call = anthropic_test_call();
        let history = vec![reasoning_tool_message(call.clone(), "claude thought")];
        gemini_build_chat_completions_body(
            test_completion_data(history.clone()),
            &Model::new("gemini", "gemini-2.5-pro"),
            HashMap::new(),
        )
        .unwrap();
        assert_eq!(call.thought_signature.as_deref(), Some("claude-signature"));
        assert_eq!(
            call.reasoning_provenance.as_ref().map(|p| p.protocol),
            Some(ReasoningProtocol::AnthropicThinking)
        );

        let claude_body = crate::claude::claude_build_chat_completions_body(
            test_completion_data(history),
            &Model::new("claude", "claude-sonnet"),
            &HashMap::new(),
        )
        .unwrap();
        let replayed_signature = claude_body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| message["content"].as_array().into_iter().flatten())
            .find_map(|part| part["signature"].as_str());
        assert_eq!(replayed_signature, Some("claude-signature"));
    }

    #[test]
    fn tools_are_declared_with_their_full_json_schema() {
        let declaration =
            |name: &str, parameters: serde_json::Value| harnx_core::tool::ToolDeclaration {
                coalesce: None,
                prompt: None,
                name: name.into(),
                description: format!("{name} tool"),
                parameters: harnx_core::tool::JsonSchema::new(parameters),
                mcp_tool_name: None,
                mcp_server_name: None,
                call_template: None,
                result_template: None,
                idempotent_hint: None,
                read_only_hint: None,
                kind: None,
            };
        let schema = json!({
            "type": "object",
            "properties": {"issue": {"type": ["integer", "null"], "minimum": 0}},
            "additionalProperties": false
        });
        let body = gemini_build_chat_completions_body(
            ChatCompletionsData {
                messages: vec![Message::new(
                    MessageRole::User,
                    MessageContent::Text("Hi".into()),
                )],
                temperature: None,
                top_p: None,
                functions: Some(vec![
                    declaration("link", schema.clone()),
                    declaration("ping", json!({"type": "object", "properties": {}})),
                ]),
                stream: false,
                attachments_dir: None,
            },
            &Model::new("gemini", "gemini-2.5-pro"),
            HashMap::new(),
        )
        .unwrap();
        assert_eq!(
            body["tools"],
            json!([{"functionDeclarations": [
                {"name": "link", "description": "link tool", "parametersJsonSchema": schema},
                {"name": "ping", "description": "ping tool"}
            ]}])
        );
    }
}

// Unit tests for attachment expansion emission
#[cfg(test)]
mod attachment_emission_tests {
    use super::*;
    use chrono::{Duration, Utc};
    use harnx_core::attachments::ExpandedAttachment;
    use harnx_core::message::{
        ImageUrl, Message, MessageContent, MessageContentPart, MessageContentToolCalls, MessageRole,
    };
    use harnx_core::tool::{ToolCall, ToolResult};

    #[test]
    fn gemini_body_emits_file_data_for_cached_remote_ref() {
        // Pre-seed expanded attachments with a RemoteRef
        let mut expanded = HashMap::new();
        let cid = "cid:abc123".to_string();
        let ref_id = "https://files.googleapis.com/v1/files/xyz789".to_string();
        expanded.insert(
            cid.clone(),
            ExpandedAttachment::RemoteRef {
                ref_id: ref_id.clone(),
                mime_type: "image/png".to_string(),
                expires_at: Some(Utc::now() + Duration::hours(48)),
            },
        );

        // Build message referencing the cid
        let messages = vec![Message {
            role: MessageRole::User,
            content: MessageContent::Array(vec![
                MessageContentPart::Text {
                    text: "Describe this image".to_string(),
                },
                MessageContentPart::ImageUrl {
                    image_url: ImageUrl { url: cid.clone() },
                },
            ]),
            ..Default::default()
        }];

        let body = gemini_build_chat_completions_body(
            ChatCompletionsData {
                messages,
                temperature: None,
                top_p: None,
                functions: None,
                stream: false,
                attachments_dir: Some(std::path::PathBuf::from("/tmp/attachments")),
            },
            &Model::new("gemini", "gemini-2.5-pro"),
            expanded,
        )
        .unwrap();

        // Verify fileData emission
        let contents = body["contents"].as_array().unwrap();
        let user_turn = contents.iter().find(|c| c["role"] == "user").unwrap();
        let parts = user_turn["parts"].as_array().unwrap();

        // Find the fileData part
        let file_data_part = parts
            .iter()
            .find(|p| p.get("fileData").is_some())
            .expect("should have fileData");
        let file_data = file_data_part["fileData"].as_object().unwrap();

        assert_eq!(file_data["fileUri"], ref_id);
        assert_eq!(file_data["mimeType"], "image/png");
    }

    fn cached_image_ref(ref_id: &str) -> ExpandedAttachment {
        ExpandedAttachment::RemoteRef {
            ref_id: ref_id.to_string(),
            mime_type: "image/png".to_string(),
            expires_at: None,
        }
    }

    #[test]
    fn gemini_body_emits_file_data_for_tool_result_cid_image() {
        let top_level_cid = "cid:top-level".to_string();
        let tool_cid = "cid:tool-result".to_string();
        let ref_id = "https://files.example/tool-result";
        let expanded = HashMap::from([
            (
                top_level_cid.clone(),
                cached_image_ref("https://files.example/top-level"),
            ),
            (tool_cid.clone(), cached_image_ref(ref_id)),
        ]);

        let tool_call = ToolCall::new("show_image".to_string(), json!({}), None, None);
        let mut tool_result = ToolResult::new(tool_call, json!({"status": "ok"}));
        tool_result.content = vec![MessageContentPart::ImageUrl {
            image_url: ImageUrl {
                url: tool_cid.clone(),
            },
        }];

        let messages = vec![
            Message::new(
                MessageRole::User,
                MessageContent::Array(vec![MessageContentPart::ImageUrl {
                    image_url: ImageUrl { url: top_level_cid },
                }]),
            ),
            Message::new(
                MessageRole::Tool,
                MessageContent::ToolCalls(MessageContentToolCalls::new(
                    vec![tool_result],
                    String::new(),
                    None,
                )),
            ),
        ];

        let body = gemini_build_chat_completions_body(
            ChatCompletionsData {
                messages,
                temperature: None,
                top_p: None,
                functions: None,
                stream: false,
                attachments_dir: Some(std::path::PathBuf::from("/tmp/attachments")),
            },
            &Model::new("gemini", "gemini-2.5-pro"),
            expanded,
        )
        .unwrap();

        let contents = body["contents"].as_array().unwrap();
        let function_turn = contents
            .iter()
            .find(|c| content_has_function_response(c))
            .expect("should have a functionResponse turn");
        assert_eq!(function_turn["role"], "user");
        let parts = function_turn["parts"].as_array().unwrap();

        assert!(parts
            .iter()
            .any(|p| p["text"] == "[Tool show_image returned image]"));
        let file_data = parts
            .iter()
            .find_map(|p| p.get("fileData"))
            .expect("should have tool-result fileData");
        assert_eq!(file_data["fileUri"], ref_id);
        assert_eq!(file_data["mimeType"], "image/png");
    }

    #[test]
    fn gemini_body_degrades_missing_expanded_tool_result_cid_image() {
        let cid = "cid:missing-tool-result".to_string();
        let tool_call = ToolCall::new("show_image".to_string(), json!({}), None, None);
        let mut tool_result = ToolResult::new(tool_call, json!({"status": "ok"}));
        tool_result.content = vec![MessageContentPart::ImageUrl {
            image_url: ImageUrl { url: cid.clone() },
        }];

        let body = gemini_build_chat_completions_body(
            ChatCompletionsData {
                messages: vec![Message::new(
                    MessageRole::Tool,
                    MessageContent::ToolCalls(MessageContentToolCalls::new(
                        vec![tool_result],
                        String::new(),
                        None,
                    )),
                )],
                temperature: None,
                top_p: None,
                functions: None,
                stream: false,
                attachments_dir: Some(std::path::PathBuf::from("/tmp/attachments")),
            },
            &Model::new("gemini", "gemini-2.5-pro"),
            HashMap::new(),
        )
        .expect("missing expanded attachment should degrade, not bail");

        let body_text = body.to_string();
        assert!(!body_text.contains(&cid));

        let contents = body["contents"].as_array().unwrap();
        let function_turn = contents
            .iter()
            .find(|c| content_has_function_response(c))
            .expect("should have a functionResponse turn");
        assert_eq!(function_turn["role"], "user");
        let parts = function_turn["parts"].as_array().unwrap();
        assert!(parts
            .iter()
            .any(|p| p["text"] == "[Tool show_image returned image]"));
        assert!(parts.iter().any(|p| {
            p["text"]
                .as_str()
                .is_some_and(|text| text.contains("attachment unavailable"))
        }));
    }

    #[test]
    fn gemini_body_degrades_missing_expanded_top_level_array_cid_image() {
        let cid = "cid:missing-top-level".to_string();
        let body = gemini_build_chat_completions_body(
            ChatCompletionsData {
                messages: vec![Message::new(
                    MessageRole::User,
                    MessageContent::Array(vec![
                        MessageContentPart::Text {
                            text: "describe this".to_string(),
                        },
                        MessageContentPart::ImageUrl {
                            image_url: ImageUrl { url: cid.clone() },
                        },
                    ]),
                )],
                temperature: None,
                top_p: None,
                functions: None,
                stream: false,
                attachments_dir: Some(std::path::PathBuf::from("/tmp/attachments")),
            },
            &Model::new("gemini", "gemini-2.5-pro"),
            HashMap::new(),
        )
        .expect("missing expanded top-level attachment should degrade, not bail");

        let body_text = body.to_string();
        assert!(!body_text.contains(&cid));

        let contents = body["contents"].as_array().unwrap();
        let user_turn = contents
            .iter()
            .find(|c| c["role"] == "user")
            .expect("should have user turn");
        let parts = user_turn["parts"].as_array().unwrap();
        assert!(parts.iter().any(|p| p["text"] == "describe this"));
        assert!(parts.iter().any(|p| {
            p["text"]
                .as_str()
                .is_some_and(|text| text.contains("attachment unavailable"))
        }));
    }

    #[test]
    fn gemini_body_emits_inline_data_for_data_uri_fallback() {
        // Pre-seed expanded attachments with a DataUri (base64 fallback)
        let mut expanded = HashMap::new();
        let cid = "cid:deadbeef".to_string();
        expanded.insert(
            cid.clone(),
            ExpandedAttachment::DataUri {
                data: "QUJDREVGR0g=".to_string(),
                mime_type: "image/jpeg".to_string(),
            },
        );

        // Build message referencing the cid
        let messages = vec![Message {
            role: MessageRole::User,
            content: MessageContent::Array(vec![
                MessageContentPart::Text {
                    text: "What's in this image?".to_string(),
                },
                MessageContentPart::ImageUrl {
                    image_url: ImageUrl { url: cid.clone() },
                },
            ]),
            ..Default::default()
        }];

        let body = gemini_build_chat_completions_body(
            ChatCompletionsData {
                messages,
                temperature: None,
                top_p: None,
                functions: None,
                stream: false,
                attachments_dir: Some(std::path::PathBuf::from("/tmp/attachments")),
            },
            &Model::new("gemini", "gemini-2.5-pro"),
            expanded,
        )
        .unwrap();

        // Verify inlineData emission
        let contents = body["contents"].as_array().unwrap();
        let user_turn = contents.iter().find(|c| c["role"] == "user").unwrap();
        let parts = user_turn["parts"].as_array().unwrap();

        // Find the inlineData part
        let inline_data_part = parts
            .iter()
            .find(|p| p.get("inlineData").is_some())
            .expect("should have inlineData");
        let inline_data = inline_data_part["inlineData"].as_object().unwrap();

        assert_eq!(inline_data["data"], "QUJDREVGR0g=");
        assert_eq!(inline_data["mimeType"], "image/jpeg");
    }

    #[test]
    fn gemini_streaming_context_overflow_is_not_transient() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut handler = SseHandler::new(tx, harnx_core::abort::create_abort_signal());
        let data = json!({"error": {"code": 400, "status": "INVALID_ARGUMENT", "message": "The input token count exceeds the maximum number of tokens allowed (1048576)."}});
        let error = gemini_handle_stream_chunk(&mut handler, &data, &Model::default()).unwrap_err();
        assert!(error.downcast_ref::<harnx_core::error::LlmError>().unwrap().is_context_overflow());
    }

    #[test]
    fn gemini_streaming_error_event_fails() {
        use harnx_core::abort::create_abort_signal;
        use harnx_core::error::LlmError;
        use tokio::sync::mpsc::unbounded_channel;

        let (tx, _rx) = unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());

        let event = json!({
            "error": {
                "code": 400,
                "message": "User location is not supported for the API use.",
                "status": "FAILED_PRECONDITION"
            }
        });

        let model = Model::new("vertexai", "gemini-2.0-flash");
        let result = gemini_handle_stream_chunk(&mut handler, &event, &model);
        assert!(result.is_err(), "Stream error event should return an error");
        let err = result.unwrap_err();
        let llm_err = err
            .downcast_ref::<LlmError>()
            .expect("Should be an LlmError");
        assert_eq!(llm_err.status, 500);
        assert!(llm_err.is_retryable());
        assert!(llm_err.message.contains("User location is not supported"));
    }
}
