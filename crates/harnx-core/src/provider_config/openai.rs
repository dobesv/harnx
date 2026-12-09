//! `OpenAIConfig` — per-provider config for the OpenAI client.

use serde::{Deserialize, Serialize};

use crate::api_types::ExtraConfig;
use crate::model::{ModelData, RequestPatches};

/// Placement of reusable system guidance in Responses requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponsesInstructions {
    TopLevel,
    Developer,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenAIConfig {
    #[serde(skip)]
    pub name: String,
    pub api_key: Option<String>,
    pub api_base: Option<String>,
    pub organization_id: Option<String>,
    /// Omit for model- and endpoint-aware defaults. Custom endpoints keep the
    /// legacy top-level field unless explicitly opted into developer input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub responses_instructions: Option<ResponsesInstructions>,
    /// Catalog block in `models.yaml` to inherit models from, by provider
    /// name (e.g. `bedrock`). Omit it and the client's filename decides,
    /// which is the older behaviour kept for compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_catalog: Option<String>,
    #[serde(default)]
    pub models: Vec<ModelData>,
    pub patches: Option<RequestPatches>,
    pub extra: Option<ExtraConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt_prefix: Option<Vec<String>>,

    /// Runtime-only: the package this client was loaded from, if any.
    /// Not persisted to YAML (serde skip).
    #[serde(skip)]
    pub package: Option<String>,
}
