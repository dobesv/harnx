//! Model data types: the representation of a configured LLM model plus
//! its cost/capability metadata. Config-aware lookup (`retrieve_model`)
//! lives in `harnx/src/client/model.rs` because it uses macro-generated
//! provider enumeration.

use crate::api_types::CompletionTokenUsage;
use crate::message::{Message, MessageContent, MessageContentPart, MessageContentToolCalls};
use crate::text::{estimate_context_token_length, strip_think_tag};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt::Display;
use std::sync::{Mutex, OnceLock};

const PER_MESSAGES_TOKENS: usize = 5;
const BASIS_TOKENS: usize = 2;
/// Rough image token allowance for request-size estimation.
/// Compaction decisions use this instead of provider-specific vision tokenizers.
const ESTIMATED_IMAGE_TOKENS: usize = 1500;

#[derive(Debug, Clone)]
pub struct Model {
    client_name: String,
    data: ModelData,
}

impl Default for Model {
    fn default() -> Self {
        Model::new("", "")
    }
}

impl Model {
    pub fn new(client_name: &str, name: &str) -> Self {
        Self {
            client_name: client_name.into(),
            data: ModelData::new(name),
        }
    }

    pub fn from_config(client_name: &str, models: &[ModelData]) -> Vec<Self> {
        models
            .iter()
            .map(|v| Model {
                client_name: client_name.to_string(),
                data: v.clone(),
            })
            .collect()
    }

    pub fn id(&self) -> String {
        if self.data.name.is_empty() {
            self.client_name.to_string()
        } else {
            format!("{}:{}", self.client_name, self.data.name)
        }
    }

    pub fn client_name(&self) -> &str {
        &self.client_name
    }

    pub fn name(&self) -> &str {
        &self.data.name
    }

    pub fn real_name(&self) -> &str {
        self.data.real_name.as_deref().unwrap_or(&self.data.name)
    }

    pub fn endpoint(&self) -> Option<&str> {
        self.data.endpoint.as_deref()
    }

    pub fn model_type(&self) -> ModelType {
        if self.data.model_type.starts_with("embed") {
            ModelType::Embedding
        } else if self.data.model_type.starts_with("rerank") {
            ModelType::Reranker
        } else {
            ModelType::Chat
        }
    }

    pub fn data(&self) -> &ModelData {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut ModelData {
        &mut self.data
    }

    pub fn description(&self) -> String {
        match self.model_type() {
            ModelType::Chat => {
                let ModelData {
                    max_input_tokens,
                    max_output_tokens,
                    input_price,
                    output_price,
                    supports_vision,
                    supports_tool_use,
                    ..
                } = &self.data;
                let max_input_tokens = stringify_option_value(max_input_tokens);
                let max_output_tokens = stringify_option_value(max_output_tokens);
                let input_price = stringify_option_value(input_price);
                let output_price = stringify_option_value(output_price);
                let mut capabilities = vec![];
                if *supports_vision {
                    capabilities.push('👁');
                };
                if *supports_tool_use {
                    capabilities.push('⚒');
                };
                let capabilities: String = capabilities
                    .into_iter()
                    .map(|v| format!("{v} "))
                    .collect::<Vec<String>>()
                    .join("");
                format!(
                    "{max_input_tokens:>8} / {max_output_tokens:>8}  |  {input_price:>6} / {output_price:>6}  {capabilities:>6}"
                )
            }
            ModelType::Embedding => {
                let ModelData {
                    input_price,
                    max_tokens_per_chunk,
                    max_batch_size,
                    ..
                } = &self.data;
                let max_tokens = stringify_option_value(max_tokens_per_chunk);
                let max_batch = stringify_option_value(max_batch_size);
                let price = stringify_option_value(input_price);
                format!("max-tokens:{max_tokens};max-batch:{max_batch};price:{price}")
            }
            ModelType::Reranker => String::new(),
        }
    }

    pub fn patches(&self) -> Option<&Vec<String>> {
        self.data.patches.as_ref()
    }

    pub fn max_input_tokens(&self) -> Option<usize> {
        self.data.max_input_tokens
    }

    pub fn max_output_tokens(&self) -> Option<isize> {
        self.data.max_output_tokens
    }

    pub fn no_stream(&self) -> bool {
        self.data.no_stream
    }

    pub fn no_system_message(&self) -> bool {
        self.data.no_system_message
    }

    pub fn supports_vision(&self) -> bool {
        self.data.supports_vision
    }

    pub fn supports_tool_use(&self) -> bool {
        self.data.supports_tool_use
    }

    pub fn input_price(&self) -> Option<f64> {
        self.data.input_price
    }

    pub fn output_price(&self) -> Option<f64> {
        self.data.output_price
    }

    pub fn cache_read_price(&self) -> Option<f64> {
        self.data.cache_read_price
    }

    pub fn cache_write_price(&self) -> Option<f64> {
        self.data.cache_write_price
    }

    pub fn cache_accounting(&self) -> CacheAccounting {
        self.data.cache_accounting.unwrap_or_default()
    }

    /// Dollar cost for a call, with all prices expressed per million tokens.
    ///
    /// Cost is uncached input, cache-read input, cache-write input, and output at
    /// their respective prices. Returns `None` when input/output pricing is unknown
    /// or a nonzero cache bucket has no matching cache price.
    pub fn cost_usd(&self, usage: &CompletionTokenUsage) -> Option<f64> {
        let input_price = self.input_price()?;
        let output_price = self.output_price()?;
        let uncached = usage.uncached_input_tokens();
        let cache_read_cost = if usage.cached_tokens > 0 {
            usage.cached_tokens as f64 * self.cache_read_price()?
        } else {
            0.0
        };
        let cache_write_cost = if usage.cache_write_tokens > 0 {
            usage.cache_write_tokens as f64 * self.cache_write_price()?
        } else {
            0.0
        };
        let cost = (uncached as f64 * input_price
            + cache_read_cost
            + cache_write_cost
            + usage.output_tokens as f64 * output_price)
            / 1_000_000.0;
        Some(cost)
    }

    pub fn system_prompt_prefix(&self) -> Option<&[String]> {
        self.data.system_prompt_prefix.as_deref()
    }

    pub fn max_tokens_per_chunk(&self) -> Option<usize> {
        self.data.max_tokens_per_chunk
    }

    pub fn default_chunk_size(&self) -> usize {
        self.data.default_chunk_size.unwrap_or(1000)
    }

    pub fn max_batch_size(&self) -> Option<usize> {
        self.data.max_batch_size
    }

    pub fn max_tokens_param(&self) -> Option<isize> {
        if self.data.require_max_tokens {
            self.data.max_output_tokens
        } else {
            None
        }
    }

    pub fn set_max_tokens(
        &mut self,
        max_output_tokens: Option<isize>,
        require_max_tokens: bool,
    ) -> &mut Self {
        match max_output_tokens {
            None | Some(0) => self.data.max_output_tokens = None,
            _ => self.data.max_output_tokens = max_output_tokens,
        }
        self.data.require_max_tokens = require_max_tokens;
        self
    }

    pub fn messages_tokens(&self, messages: &[Message]) -> usize {
        messages
            .iter()
            .enumerate()
            .map(|(index, message)| Self::message_tokens(message, index + 1 == messages.len()))
            .sum()
    }

    /// Per-message estimate with explicit tail status for incremental replay.
    pub fn message_tokens(message: &Message, is_last: bool) -> usize {
        match &message.content {
            MessageContent::Text(text) => {
                if message.role.is_assistant() && !is_last {
                    estimate_context_token_length(&strip_think_tag(text))
                } else {
                    estimate_context_token_length(text)
                }
            }
            MessageContent::Array(list) => list
                .iter()
                .map(|v| match v {
                    MessageContentPart::Text { text } => estimate_context_token_length(text),
                    MessageContentPart::ImageUrl { .. } => 0,
                })
                .sum(),
            MessageContent::ToolCalls(MessageContentToolCalls {
                tool_results,
                text,
                thought,
                ..
            }) => {
                estimate_context_token_length(text)
                        // Conservative fallback: clients decide which reasoning
                        // is replayable; a provider count supersedes this estimate.
                        + thought.as_deref().map_or(0, estimate_context_token_length)
                        + tool_results
                            .iter()
                            .map(|v| {
                                serde_json::to_string(&v.call)
                                    .map(|v| estimate_context_token_length(&v))
                                    .unwrap_or_default()
                                    + estimate_tool_output_tokens(v)
                            })
                            .sum::<usize>()
            }
        }
    }

    /// Rough request size for mid-turn compaction decisions.
    ///
    /// Includes: assembled messages (with system prompt), serialized tool definitions,
    /// images at `ESTIMATED_IMAGE_TOKENS` each, and a 10% margin. Not a provider
    /// tokenization bound — use `messages_tokens` for per-message accounting.
    pub fn estimate_request_tokens(
        &self,
        messages: &[Message],
        tools: &[crate::tool::ToolDeclaration],
    ) -> usize {
        let tools = serde_json::to_string(tools)
            .map(|json| estimate_context_token_length(&json))
            .unwrap_or_default();
        let tokens = self
            .messages_tokens_with_images(messages)
            .saturating_add(tools);
        tokens.saturating_add(tokens.div_ceil(10))
    }

    /// [`Self::messages_tokens`] plus `ESTIMATED_IMAGE_TOKENS` for each image
    /// part in a message, as [`Self::estimate_request_tokens`] counts them.
    /// Images in tool results are already counted by `messages_tokens`.
    pub fn messages_tokens_with_images(&self, messages: &[Message]) -> usize {
        let images = messages
            .iter()
            .filter_map(|message| match &message.content {
                MessageContent::Array(parts) => Some(
                    parts
                        .iter()
                        .filter(|part| matches!(part, MessageContentPart::ImageUrl { .. }))
                        .count(),
                ),
                _ => None,
            })
            .sum::<usize>();
        self.messages_tokens(messages)
            .saturating_add(images.saturating_mul(ESTIMATED_IMAGE_TOKENS))
    }

    pub fn total_tokens(&self, messages: &[Message]) -> usize {
        Self::total_tokens_from_parts(
            messages.len(),
            self.messages_tokens(messages),
            messages
                .last()
                .is_some_and(|message| message.role.is_user()),
        )
    }

    /// Apply the same per-row overhead after payloads have been released.
    pub fn total_tokens_from_parts(
        count: usize,
        message_tokens: usize,
        last_is_user: bool,
    ) -> usize {
        let overhead_rows = if last_is_user {
            count
        } else {
            count.saturating_sub(1)
        };
        overhead_rows * PER_MESSAGES_TOKENS + message_tokens
    }

    pub fn guard_max_input_tokens(&self, messages: &[Message]) -> Result<()> {
        let total_tokens = self.total_tokens(messages) + BASIS_TOKENS;
        if let Some(max_input_tokens) = self.data.max_input_tokens {
            if total_tokens >= max_input_tokens {
                bail!("Exceed max_input_tokens limit")
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CacheAccounting {
    #[default]
    Subset,
    Disjoint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawCacheUsage {
    pub input: u64,
    pub output: u64,
    pub read: u64,
    pub write: u64,
}

static WARNED_CACHE_ACCOUNTING_MODELS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

/// Converts parsed token counts to the canonical OTel-subset representation.
///
/// The canonical convention is `input_tokens >= cached_tokens + cache_write_tokens`.
/// - `Subset` keeps input unchanged because it already includes cache tokens.
/// - `Disjoint` adds cache reads and writes to input.
///
/// Invalid subset counts (input < cache) are preserved and warned once per model,
/// so provider quirks cannot trigger double-counting. The `uncached_input_tokens`
/// method clamps negative results to zero.
pub fn normalize_cache_usage(
    usage: RawCacheUsage,
    accounting: CacheAccounting,
    model_name: &str,
) -> CompletionTokenUsage {
    let RawCacheUsage {
        input,
        output,
        read,
        write,
    } = usage;
    let cache_tokens = read.saturating_add(write);
    let input_tokens = match accounting {
        CacheAccounting::Disjoint => input.saturating_add(cache_tokens),
        CacheAccounting::Subset => {
            if input < cache_tokens {
                let should_warn = WARNED_CACHE_ACCOUNTING_MODELS
                    .get_or_init(|| Mutex::new(HashSet::new()))
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(model_name.to_owned());
                if should_warn {
                    log::warn!(
                        "input_tokens ({input}) < cache tokens (read {read} + write {write}) for model '{model_name}'; set cache_accounting: disjoint"
                    );
                }
            }
            input
        }
    };

    CompletionTokenUsage {
        input_tokens,
        output_tokens: output,
        cached_tokens: read,
        cache_write_tokens: write,
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelData {
    pub name: String,
    #[serde(default = "default_model_type", rename = "type")]
    pub model_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub real_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_price: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_price: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_price: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_price: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_accounting: Option<CacheAccounting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patches: Option<Vec<String>>,

    // chat-only properties
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<isize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_max_tokens: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_vision: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_tool_use: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    no_stream: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    no_system_message: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt_prefix: Option<Vec<String>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_cooldown_secs: Option<u64>,

    // embedding-only properties
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens_per_chunk: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_chunk_size: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_batch_size: Option<usize>,

    // llama-server local provider properties
    /// Path to the GGUF model file (passed to llama-server via `-m`).
    /// Optional; if unset, `hf_repo` or the model name is used as the source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_path: Option<String>,

    /// HuggingFace repo spec for `-hf` auto-download (e.g. `unsloth/gemma-4-E4B-it-GGUF:UD-Q4_K_XL`).
    /// Optional; used when `model_path` is unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hf_repo: Option<String>,

    /// Context size in tokens (`-c` flag). Defaults to llama-server's default
    /// (typically 512) if unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctx_size: Option<u32>,

    /// Number of GPU layers to offload (`-ngl` flag). Zero means CPU-only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n_gpu_layers: Option<u32>,

    /// Number of threads (`-t` flag). Defaults to llama-server's default if unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<u32>,

    /// Raw passthrough arguments to llama-server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_args: Option<Vec<String>>,

    /// Override Unix socket path. If unset, runtime uses
    /// `~/.local/share/harnx/llama-server-<pid>-<hash>.sock`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub socket_path: Option<String>,
}

impl ModelData {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            model_type: default_model_type(),
            ..Default::default()
        }
    }

    // llama-server per-model builder methods
    pub fn with_model_path(mut self, path: String) -> Self {
        self.model_path = Some(path);
        self
    }

    pub fn with_hf_repo(mut self, repo: String) -> Self {
        self.hf_repo = Some(repo);
        self
    }

    pub fn with_ctx_size(mut self, size: u32) -> Self {
        self.ctx_size = Some(size);
        self
    }

    pub fn with_n_gpu_layers(mut self, layers: u32) -> Self {
        self.n_gpu_layers = Some(layers);
        self
    }

    pub fn with_threads(mut self, threads: u32) -> Self {
        self.threads = Some(threads);
        self
    }

    pub fn with_extra_args(mut self, args: Vec<String>) -> Self {
        self.extra_args = Some(args);
        self
    }

    pub fn with_socket_path(mut self, path: String) -> Self {
        self.socket_path = Some(path);
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderModels {
    pub provider: String,
    pub models: Vec<ModelData>,
}

fn default_model_type() -> String {
    "chat".into()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ModelType {
    Chat,
    Embedding,
    Reranker,
}

impl Display for ModelType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModelType::Chat => write!(f, "chat"),
            ModelType::Embedding => write!(f, "embedding"),
            ModelType::Reranker => write!(f, "reranker"),
        }
    }
}

impl ModelType {
    pub fn can_create_from_name(self) -> bool {
        match self {
            ModelType::Chat => true,
            ModelType::Embedding => false,
            ModelType::Reranker => true,
        }
    }

    pub fn api_name(self) -> &'static str {
        match self {
            ModelType::Chat => "chat_completions",
            ModelType::Embedding => "embeddings",
            ModelType::Reranker => "rerank",
        }
    }

    pub fn extract_patches(self, request_patches: &RequestPatches) -> Option<&Vec<String>> {
        self.extract_patches_for(request_patches, None)
    }

    pub fn extract_patches_for<'a>(
        self,
        request_patches: &'a RequestPatches,
        endpoint: Option<&str>,
    ) -> Option<&'a Vec<String>> {
        match (self, endpoint) {
            (ModelType::Chat, Some("responses")) => request_patches.responses.as_ref(),
            (ModelType::Chat, _) => request_patches.chat_completions.as_ref(),
            (ModelType::Embedding, _) => request_patches.embeddings.as_ref(),
            (ModelType::Reranker, _) => request_patches.rerank.as_ref(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct RequestPatches {
    pub chat_completions: Option<Vec<String>>,
    pub responses: Option<Vec<String>>,
    pub embeddings: Option<Vec<String>>,
    pub rerank: Option<Vec<String>>,
}

fn stringify_option_value<T>(value: &Option<T>) -> String
where
    T: std::fmt::Display,
{
    match value {
        Some(value) => value.to_string(),
        None => "-".to_string(),
    }
}

/// User-provided override file (models-override.yaml) that can add or
/// replace entries in the built-in provider-model catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelsOverride {
    pub version: String,
    pub list: Vec<ProviderModels>,
}

/// Count images in a message, including images returned by tools.
pub fn request_image_count(content: &MessageContent) -> usize {
    let count = |parts: &[MessageContentPart]| {
        parts
            .iter()
            .filter(|part| matches!(part, MessageContentPart::ImageUrl { .. }))
            .count()
    };
    match content {
        MessageContent::Text(_) => 0,
        MessageContent::Array(parts) => count(parts),
        MessageContent::ToolCalls(calls) => calls
            .tool_results
            .iter()
            .map(|result| count(&result.content))
            .sum(),
    }
}

/// Estimate only newly appended tool output, excluding calls and their reasoning
/// signatures (already covered by the preceding response's provider usage).
pub fn estimate_tool_output_tokens(result: &crate::tool::ToolResult) -> usize {
    estimate_context_token_length(&result.output.to_string())
        + result
            .content
            .iter()
            .map(|part| match part {
                MessageContentPart::Text { text } => estimate_context_token_length(text),
                MessageContentPart::ImageUrl { .. } => ESTIMATED_IMAGE_TOKENS,
            })
            .sum::<usize>()
}

#[cfg(test)]
#[path = "model/request_estimate_tests.rs"]
mod request_estimate_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn model_with_prices(
        input: Option<f64>,
        output: Option<f64>,
        cache_read: Option<f64>,
        cache_write: Option<f64>,
    ) -> Model {
        let mut data = ModelData::new("test-model");
        data.input_price = input;
        data.output_price = output;
        data.cache_read_price = cache_read;
        data.cache_write_price = cache_write;
        Model::from_config("test", &[data]).remove(0)
    }

    #[test]
    fn model_endpoint_accessor_reflects_yaml_endpoint() {
        let with_endpoint: ModelData =
            serde_yaml::from_str("name: x\nendpoint: responses\n").unwrap();
        let without_endpoint: ModelData = serde_yaml::from_str("name: x\n").unwrap();
        let models = Model::from_config("openai", &[with_endpoint, without_endpoint]);

        assert_eq!(models[0].endpoint(), Some("responses"));
        assert_eq!(models[1].endpoint(), None);
    }

    #[test]
    fn normalize_cache_usage_handles_disjoint_and_subset_inputs() {
        for (input, accounting, model_name) in [
            (700, CacheAccounting::Disjoint, "disjoint-model"),
            (1_000, CacheAccounting::Subset, "subset-model"),
        ] {
            let usage = normalize_cache_usage(
                RawCacheUsage {
                    input,
                    output: 50,
                    read: 200,
                    write: 100,
                },
                accounting,
                model_name,
            );

            assert_eq!(
                usage,
                CompletionTokenUsage {
                    input_tokens: 1_000,
                    output_tokens: 50,
                    cached_tokens: 200,
                    cache_write_tokens: 100,
                }
            );
        }
    }

    #[test]
    fn normalize_cache_usage_warns_once_and_preserves_invalid_subset_input() {
        let model_name = "invalid-subset-model";
        let raw_usage = RawCacheUsage {
            input: 100,
            output: 50,
            read: 200,
            write: 0,
        };
        let usage = normalize_cache_usage(raw_usage, CacheAccounting::Subset, model_name);

        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.cached_tokens, 200);
        assert_eq!(usage.cache_write_tokens, 0);
        assert_eq!(usage.uncached_input_tokens(), 0);

        let warned_models = WARNED_CACHE_ACCOUNTING_MODELS
            .get()
            .expect("warning set should be initialized");
        let warned_count = warned_models
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len();
        assert!(warned_models
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(model_name));

        normalize_cache_usage(raw_usage, CacheAccounting::Subset, model_name);

        assert_eq!(
            warned_models
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len(),
            warned_count
        );
    }

    #[test]
    fn cache_accounting_round_trips_and_defaults_to_subset() {
        for (accounting, serialized) in [
            (CacheAccounting::Subset, r#""subset""#),
            (CacheAccounting::Disjoint, r#""disjoint""#),
        ] {
            assert_eq!(serde_json::to_string(&accounting).unwrap(), serialized);
            assert_eq!(
                serde_json::from_str::<CacheAccounting>(serialized).unwrap(),
                accounting
            );
        }
        assert_eq!(CacheAccounting::default(), CacheAccounting::Subset);

        let data: ModelData = serde_yaml::from_str("name: default-accounting\n").unwrap();
        let model = Model::from_config("test", &[data])
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(model.cache_accounting(), CacheAccounting::Subset);
    }

    #[test]
    fn extract_patches_for_selects_chat_or_responses_by_endpoint() {
        let request_patches = RequestPatches {
            chat_completions: Some(vec![".body.chat = true".to_string()]),
            responses: Some(vec![".body.store = true".to_string()]),
            embeddings: Some(vec![".body.embedding = true".to_string()]),
            rerank: Some(vec![".body.rerank = true".to_string()]),
        };

        assert_eq!(
            ModelType::Chat
                .extract_patches_for(&request_patches, Some("responses"))
                .map(Vec::as_slice),
            Some([".body.store = true".to_string()].as_slice())
        );
        assert_eq!(
            ModelType::Chat
                .extract_patches_for(&request_patches, None)
                .map(Vec::as_slice),
            Some([".body.chat = true".to_string()].as_slice())
        );
        assert_eq!(
            ModelType::Embedding
                .extract_patches_for(&request_patches, Some("responses"))
                .map(Vec::as_slice),
            Some([".body.embedding = true".to_string()].as_slice())
        );
        assert_eq!(
            ModelType::Reranker
                .extract_patches_for(&request_patches, Some("responses"))
                .map(Vec::as_slice),
            Some([".body.rerank = true".to_string()].as_slice())
        );
    }

    #[test]
    fn cost_usd_without_cache_matches_input_output_formula() {
        // 1_000_000 input @ $3/M + 1_000_000 output @ $15/M == $18.0
        let model = model_with_prices(Some(3.0), Some(15.0), None, None);
        let usage = CompletionTokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            ..Default::default()
        };

        assert_eq!(model.cost_usd(&usage), Some(18.0));
    }

    #[test]
    fn cost_usd_prices_uncached_read_write_and_output_tokens() {
        let model = model_with_prices(Some(3.0), Some(15.0), Some(0.30), Some(3.75));
        let usage = CompletionTokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 100_000,
            cached_tokens: 200_000,
            cache_write_tokens: 100_000,
        };

        // $2.10 uncached + $0.06 read + $0.375 write + $1.50 output = $4.035.
        let cost = model.cost_usd(&usage).unwrap();
        assert!((cost - 4.035).abs() < f64::EPSILON);
    }

    #[test]
    fn cost_usd_returns_none_when_cache_read_price_missing() {
        let model = model_with_prices(Some(3.0), Some(15.0), None, None);
        let usage = CompletionTokenUsage {
            input_tokens: 1_000_000,
            cached_tokens: 100_000,
            ..Default::default()
        };

        assert_eq!(model.cost_usd(&usage), None);
    }

    #[test]
    fn cost_usd_returns_none_when_cache_write_price_missing() {
        let model = model_with_prices(Some(3.0), Some(15.0), None, None);
        let usage = CompletionTokenUsage {
            input_tokens: 1_000_000,
            cache_write_tokens: 100_000,
            ..Default::default()
        };

        assert_eq!(model.cost_usd(&usage), None);
    }

    #[test]
    fn cost_usd_returns_none_when_input_price_missing() {
        let model = model_with_prices(None, Some(15.0), None, None);
        let usage = CompletionTokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            ..Default::default()
        };

        assert_eq!(model.cost_usd(&usage), None);
    }

    #[test]
    fn cost_usd_returns_none_when_output_price_missing() {
        let model = model_with_prices(Some(3.0), None, None, None);
        let usage = CompletionTokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            ..Default::default()
        };

        assert_eq!(model.cost_usd(&usage), None);
    }
}
