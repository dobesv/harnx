//! `CodexConfig` — per-provider config for the ChatGPT/Codex subscription client.
//!
//! Authenticates with an existing ChatGPT Pro/Plus/Team subscription via the
//! credentials the official `codex` CLI writes to `~/.codex/auth.json`, instead
//! of a metered `OPENAI_API_KEY`. Requests go to OpenAI's Codex backend using
//! the Responses API.

use serde::{Deserialize, Serialize};

use super::openai::ResponsesInstructions;
use crate::api_types::ExtraConfig;
use crate::model::{ModelData, RequestPatches};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CodexConfig {
    #[serde(skip)]
    pub name: String,

    /// Path to the Codex CLI `auth.json`. Defaults to `~/.codex/auth.json`
    /// when unset.
    pub auth_file: Option<String>,

    /// Optional API base override (advanced/testing). Defaults to the Codex
    /// backend base URL when unset.
    pub api_base: Option<String>,
    /// Placement of reusable guidance; the backend still receives a small,
    /// nonempty top-level instruction when developer input is selected.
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
