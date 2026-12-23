//! Tool data types (schemas and invocations) shared across the client,
//! engine, and future external tool layers. The engine-level logic that
//! actually evaluates tool calls lives in `harnx/src/tool.rs`; this
//! module is deliberately side-effect-free so it can be linked into any
//! crate that needs to speak the schema.

use std::sync::Arc;

use crate::abort::AbortSignal;
pub use crate::coalesce::{coalesce_key, CoalesceRule};
use crate::execution_context::ExecutionContextObservation;
use crate::message::MessageContentPart;
use async_trait::async_trait;
use minijinja::value::Serde;
use minijinja::{Environment, Error, UndefinedBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

// ================================================================
// Reasoning Protocol Provenance (issue #1804)
// ================================================================

/// The protocol that produced a `thought_signature`.
///
/// Each provider has its own opaque reasoning-signature format. A signature
/// from one protocol MUST NOT be replayed to an incompatible provider —
/// doing so causes HTTP 400 errors that halt the fallback chain.
///
/// This enum tags each stored signature with its producing protocol so
/// the request builders can determine compatibility before replaying.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningProtocol {
    /// Anthropic Claude thinking-block `signature` (also used by Bedrock Claude)
    AnthropicThinking,
    /// Google Gemini `thoughtSignature`
    GeminiThoughtSignature,
    /// OpenAI Responses API `encrypted_content` (also used by Codex)
    #[serde(rename = "openai_encrypted_reasoning")]
    OpenAiEncryptedReasoning,
}

/// Provenance metadata for a stored `thought_signature`.
///
/// Captured at the point where the signature is extracted from a provider
/// response. Used by request builders to determine whether a signature can
/// be safely replayed to a destination provider.
///
/// For OpenAI `encrypted_content`, the `model` field is required because
/// the encrypted content is bound to both org and model identity.
/// For Anthropic and Gemini, `model` is optional but recorded for telemetry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningProvenance {
    /// The protocol that produced this signature.
    pub protocol: ReasoningProtocol,
    /// The producing model's stable API identifier (`Model::real_name()`).
    /// Required for OpenAI; optional but recorded for Anthropic/Gemini.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ToolResult {
    pub call: ToolCall,
    pub output: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<MessageContentPart>,
    /// User-audience A2UI surface envelopes extracted from `output` at
    /// materialization (non-modal surfaces, plan T5.1). They are removed from
    /// `output` so the model never sees them, and no request builder reads
    /// this field; it exists for transcript persistence and frontends.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_surfaces: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_agent: Option<SwitchAgentData>,
    /// The coalescing key the runtime emitted on this call's
    /// `ToolEvent::Started`, if any. Set only for calls that started; refused,
    /// unparsable and interrupted calls stay `None`. Persisted so replay and
    /// history read it instead of recomputing from current declarations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coalesce_key: Option<String>,
    /// Private execution observation removed from protocol result metadata
    /// before hooks, rendering, model input, or transcript persistence.
    #[serde(skip)]
    pub execution_context: Option<ExecutionContextObservation>,
    /// Set only by the built-in `harnx_agent_session_compact` provider on a
    /// call it accepted. It is in-memory only: never parsed from the output,
    /// never persisted, so no other tool can produce it.
    #[serde(skip)]
    pub agent_compact: Option<AgentCompactRequest>,
}

/// An agent's accepted request to compact its context before the next model
/// request, carried from the built-in compact tool to the agent loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCompactRequest {
    pub mode: crate::session::AgentCompactMode,
    /// The compact call's id; the loop keeps that call's round verbatim.
    pub tool_call_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwitchAgentData {
    pub agent: String,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The tool call ID that triggered this handoff.
    /// Used as marker identity for deduplication between live and hydrated events.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl ToolResult {
    pub fn new(call: ToolCall, output: Value) -> Self {
        Self {
            call,
            output,
            markdown: None,
            content: Vec::new(),
            user_surfaces: Vec::new(),
            switch_agent: None,
            coalesce_key: None,
            execution_context: None,
            agent_compact: None,
        }
    }

    /// Returns true if this result has media content (images, etc.).
    pub fn has_media(&self) -> bool {
        !self.content.is_empty()
    }

    /// Returns an iterator over image content parts in this result.
    pub fn images(&self) -> impl Iterator<Item = &MessageContentPart> {
        self.content
            .iter()
            .filter(|part| matches!(part, MessageContentPart::ImageUrl { .. }))
    }
}

/// A tool asking the user for input before it can finish — the native
/// mapping of MCP MRTR `input_required` (SEP-2322).
///
/// The provider fills `producer` from its infrastructure identity
/// (`tool:<server>/<tool>`); everything else is tool-supplied. The runtime
/// completes the D6 identity (session, round, call, chain version, step
/// path), validates the requested surface, and stores `request_state` in
/// the call's checkpoint. Answers reach the tool through the runtime-owned
/// invocation context, never through `ToolCall::arguments`.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolInputRequired {
    /// `tool:<server>/<tool>`, derived by the provider from its registration.
    pub producer: String,
    /// The tool's own request key (the MRTR `inputRequests` key). Distinct
    /// challenges need distinct keys: an exact repeat of an answered
    /// (key, kind, payload) gets its previous answer back.
    pub key: String,
    /// Interaction kind: [`ToolInputRequired::KIND_CONFIRM`],
    /// [`ToolInputRequired::KIND_A2UI`] or [`ToolInputRequired::KIND_URL`].
    pub kind: String,
    /// The question text for `confirm` and `url` challenges.
    pub message: Option<String>,
    /// The A2UI envelope for `a2ui` challenges (validated before suspending).
    pub surface: Option<serde_json::Value>,
    /// The link URL for `url` challenges. Only `https:` and loopback `http:`
    /// are valid; the provider validates before mapping a wire challenge here.
    pub url: Option<String>,
    pub summary: String,
    /// Opaque tool state stored in the call's checkpoint and resent beside
    /// the responses on the rerun, never inside `arguments`.
    pub request_state: serde_json::Value,
}

impl ToolInputRequired {
    /// Frontends route on this kind with their confirm UI.
    pub const KIND_CONFIRM: &'static str = "confirm";
    /// Frontends route on this kind with their A2UI rendering.
    pub const KIND_A2UI: &'static str = "a2ui";
    /// Frontends route on this kind with their link UI (decision 6).
    pub const KIND_URL: &'static str = "url";
    /// `url` challenge action: proceed after opening the link.
    pub const URL_ACTION_CONTINUE: &'static str = "continue";
    /// `url` challenge action: abort the flow.
    pub const URL_ACTION_CANCEL: &'static str = "cancel";

    /// URL policy for `url` challenges (decision 6): only `https:` and
    /// loopback `http:` are valid. Everything else makes the challenge
    /// invalid; callers degrade it to a recoverable error, never to a
    /// suspended interaction. The rule lives in `harnx-toolset` (the
    /// wire-side contract this crate builds on); delegate to it so the
    /// two can never drift.
    pub fn validate_url(raw: &str) -> Result<(), String> {
        harnx_toolset::ToolInputRequired::validate_url(raw)
    }
}

#[derive(Debug, Clone)]
pub struct ToolProviderOutput {
    pub value: Value,
    pub execution_context: Option<ExecutionContextObservation>,
    /// The tool suspended waiting for user input. When set, `value` carries
    /// no result and must be ignored.
    pub input_required: Option<ToolInputRequired>,
    /// Only the built-in compact tool sets this; see
    /// [`ToolResult::agent_compact`].
    pub agent_compact: Option<AgentCompactRequest>,
}

impl ToolProviderOutput {
    pub fn new(value: Value) -> Self {
        Self {
            value,
            execution_context: None,
            input_required: None,
            agent_compact: None,
        }
    }

    pub fn into_parts(self) -> (Value, Option<ExecutionContextObservation>) {
        (self.value, self.execution_context)
    }
}

impl From<Value> for ToolProviderOutput {
    fn from(value: Value) -> Self {
        Self::new(value)
    }
}

impl std::ops::Deref for ToolProviderOutput {
    type Target = Value;

    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

impl std::fmt::Display for ToolProviderOutput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.value.fmt(formatter)
    }
}

#[async_trait::async_trait]
pub trait ReplayAuthorization: Send + Sync {
    /// Revalidate the caller's live ownership immediately before replay dispatch.
    async fn revalidate(&self) -> anyhow::Result<()>;
}

#[derive(Clone, Copy)]
pub struct ToolReplay<'a> {
    pub session_id: &'a str,
    pub tool_round: u64,
    pub call: &'a ToolCall,
    pub worker_id: Option<&'a str>,
    pub fence_token: Option<u64>,
    pub authorization: Option<&'a dyn ReplayAuthorization>,
}

/// Which transcript call a dispatch answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToolCallOrigin<'a> {
    /// The call's id: the model's, or one the engine assigned.
    pub tool_call_id: Option<&'a str>,
    /// Sequence of the session log's `ToolCalls` entry that made the call,
    /// or `None` when no transcript round made it, as for a tool an operator
    /// invoked directly. A provider that journals calls keys its row by this,
    /// which is how recovery finds the row again.
    pub tool_round: Option<u64>,
    /// The caller is a script that can take the tool's data as
    /// `structuredContent`.
    pub structured_result: bool,
}

pub enum ToolError {
    Recoverable(anyhow::Error),
    Fatal(anyhow::Error),
}

/// Dispatch interface for external tool providers (MCP or any
/// future transport). Implementations encapsulate their own client
/// lookup, abort-racing, and UI plumbing — the tool-call loop only
/// asks "do you handle this tool?" and "call it".
#[async_trait]
pub trait ToolProvider: Send + Sync {
    /// Reissue a durable invocation during worker recovery. None means this
    /// provider has no replay record; it must never imply a fresh invocation.
    async fn replay_tool_call(
        &self,
        _replay: ToolReplay<'_>,
        _abort: &AbortSignal,
    ) -> Result<Option<ToolProviderOutput>, ToolError> {
        Ok(None)
    }

    /// Short provider identifier used for logging/diagnostics.
    fn name(&self) -> &str;

    /// Returns true if this provider knows how to dispatch `tool_name`.
    /// Used by the routing loop to decide which provider gets the call.
    fn has_tool(&self, tool_name: &str) -> bool;

    /// Whether dispatching `tool_name` may return
    /// [`ToolProviderOutput::input_required`] (MRTR `input_required`). The
    /// runtime uses this to open the durable interaction path for rounds
    /// that contain such a call even when no middleware is configured.
    fn may_request_input(&self, _tool_name: &str) -> bool {
        false
    }

    /// Dispatches the tool. Races the call against `abort`. On success
    /// returns the tool's result JSON. On abort, returns a
    /// `ToolError::Fatal` so the outer batch short-circuits. On other
    /// failures (timeouts, bad args, connection errors) returns
    /// `ToolError::Recoverable` so the LLM sees the error and can retry.
    async fn call_tool(
        &self,
        tool_name: &str,
        arguments: Value,
        abort: &AbortSignal,
    ) -> Result<ToolProviderOutput, ToolError>;

    /// Dispatches a tool with its parent model tool-call ID. Providers that
    /// don't need call identity can use the default `call_tool` path.
    async fn call_tool_with_id(
        &self,
        tool_name: &str,
        arguments: Value,
        tool_call_id: Option<&str>,
        abort: &AbortSignal,
    ) -> Result<ToolProviderOutput, ToolError> {
        let _ = tool_call_id;
        self.call_tool(tool_name, arguments, abort).await
    }

    /// Dispatches a tool with a progress sink for live updates.
    ///
    /// Tools can call `progress.update(patch)` to emit incremental state changes
    /// (title, status, kind, locations, usage) during execution. The default
    /// implementation delegates to `call_tool_with_id` (no progress), keeping
    /// existing implementors working unchanged.
    ///
    /// Engine dispatch must call this method to enable progress; legacy calls
    /// to `call_tool` or `call_tool_with_id` silently swallow updates.
    async fn call_tool_with_progress(
        &self,
        tool_name: &str,
        arguments: Value,
        origin: ToolCallOrigin<'_>,
        abort: &AbortSignal,
        _progress: Arc<dyn ToolProgress>,
    ) -> Result<ToolProviderOutput, ToolError> {
        self.call_tool_with_id(tool_name, arguments, origin.tool_call_id, abort)
            .await
    }
}

// ================================================================
// Tool Progress Sink (issue #2096)
// ================================================================

/// Patch payload for tool progress updates.
///
/// All fields are optional. Semantics:
/// - `None` (omitted) = unchanged
/// - `Some(vec![])` for collections = clear
/// - Collections replace (never append)
/// - Usage snapshots replace (never summed)
///
/// Patches cannot set terminal status (Completed/Failed); runtime owns that truth.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolUpdatePatch {
    /// Rendered body content (markdown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    /// Concise activity label for the tool call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Current tool status (non-terminal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<crate::event::ToolStatus>,
    /// Content blocks for structured output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<crate::event::ContentBlock>>,
    /// Dynamic kind refinement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<crate::event::ToolKind>,
    /// Affected locations. Replace on each update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locations: Option<Vec<crate::event::ToolLocation>>,
    /// Per-call usage snapshot. Replaces previous.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<crate::api_types::CompletionTokenUsage>,
}

/// Object-safe progress sink for tool implementations.
///
/// Tools receive an `Arc<dyn ToolProgress>` and call `update(patch)` to emit
/// live state changes. The runtime supplies the tool-call ID; tools don't.
pub trait ToolProgress: Send + Sync {
    /// Emit a progress update. Patches merge per-field; see [`ToolUpdatePatch`].
    fn update(&self, patch: ToolUpdatePatch);
}

/// No-op progress sink used as default when progress is not required.
#[derive(Debug, Clone, Default)]
pub struct NoopToolProgress;

impl ToolProgress for NoopToolProgress {
    fn update(&self, _patch: ToolUpdatePatch) {
        // Intentionally no-op.
    }
}

// ================================================================
// ToolDisplayState — patch-merge reducer (issue #2096)
// ================================================================

/// Accumulator for tool-call display state, updated by applying patches.
///
/// Implements pure merge semantics:
/// - `None`/omitted = unchanged
/// - `Some(vec![])` for collections = clear
/// - Collections replace (never append)
/// - Usage replaces (never summed)
///
/// Does NOT track terminal status (Completed/Failed); runtime owns that truth.
#[derive(Debug, Clone, Default)]
pub struct ToolDisplayState {
    pub markdown: Option<String>,
    pub title: Option<String>,
    pub status: Option<crate::event::ToolStatus>,
    pub content: Option<Vec<crate::event::ContentBlock>>,
    pub kind: Option<crate::event::ToolKind>,
    pub locations: Option<Vec<crate::event::ToolLocation>>,
    pub usage: Option<crate::api_types::CompletionTokenUsage>,
}

impl ToolDisplayState {
    /// Apply a patch in place, merging per-field.
    pub fn apply(&mut self, patch: ToolUpdatePatch) {
        if let Some(v) = patch.markdown {
            self.markdown = Some(v);
        }
        if let Some(v) = patch.title {
            self.title = Some(v);
        }
        if let Some(v) = patch.status {
            // Patches cannot set terminal status (Completed/Failed); runtime owns that truth.
            if !matches!(
                v,
                crate::event::ToolStatus::Completed | crate::event::ToolStatus::Failed
            ) {
                self.status = Some(v);
            }
        }
        if let Some(v) = patch.content {
            self.content = Some(v);
        }
        if let Some(v) = patch.kind {
            self.kind = Some(v);
        }
        if let Some(v) = patch.locations {
            self.locations = Some(v);
        }
        if let Some(v) = patch.usage {
            self.usage = Some(v);
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Tools {
    declarations: Vec<ToolDeclaration>,
}

impl Tools {
    pub fn init_from_mcp(mcp_tools: Option<Vec<ToolDeclaration>>) -> Self {
        Self {
            declarations: mcp_tools.unwrap_or_default(),
        }
    }

    pub fn declarations(&self) -> Vec<ToolDeclaration> {
        self.declarations.clone()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDeclaration {
    /// Request-only instructions and compact model presentation. Full help and
    /// parameter schemas remain authoritative on this declaration.
    #[serde(skip, default)]
    pub prompt: Option<crate::tool_prompt::ToolPrompt>,
    pub name: String,
    pub description: String,
    pub parameters: JsonSchema,
    #[serde(skip, default)]
    pub mcp_tool_name: Option<String>,
    #[serde(skip, default)]
    pub mcp_server_name: Option<String>,
    #[serde(skip, default)]
    pub call_template: Option<String>,
    #[serde(skip, default)]
    pub result_template: Option<String>,
    /// MCP tool annotation: if true, calling this tool repeatedly with the same
    /// arguments has no additional effect. Runtime metadata only (not persisted).
    #[serde(skip, default)]
    pub idempotent_hint: Option<bool>,
    /// MCP tool annotation: if true, the tool does not modify its environment.
    /// Runtime metadata only (not persisted).
    #[serde(skip, default)]
    pub read_only_hint: Option<bool>,
    /// Static kind declaration carried from tool registration.
    /// Presentation-only, not authorization evidence.
    #[serde(skip, default)]
    pub kind: Option<crate::event::ToolKind>,
    /// Display-folding rule from the tool's `harnx:coalesce` metadata. Runtime
    /// metadata only: never serialized to the model or persisted.
    #[serde(skip, default)]
    pub coalesce: Option<CoalesceRule>,
}

/// Map a shebang interpreter name to a Markdown code-fence language label.
///
/// Handles both `#!/usr/bin/env INTERP` and `#!/path/to/INTERP` forms.
/// Returns `"sh"` for plain (non-shebang) commands and unknown interpreters.
pub fn shebang_fence_lang(command: &str) -> &'static str {
    let Some(shebang_line) = command
        .strip_prefix("#!")
        .and_then(|rest| rest.lines().next())
    else {
        return "sh";
    };

    let mut parts = shebang_line.split_whitespace();
    let Some(first) = parts.next() else {
        return "sh";
    };

    // Resolve `#!/usr/bin/env [flags...] INTERP` — the real interpreter is the
    // first non-flag token after `env` (flags start with `-`).
    let interp_name = if first == "/usr/bin/env" {
        parts.find(|t| !t.starts_with('-')).unwrap_or("")
    } else {
        // Extract the last path component of a direct path.
        first.rsplit('/').next().unwrap_or(first)
    };

    match interp_name {
        "python" | "python3" => "python",
        "node" | "nodejs" => "javascript",
        "ruby" => "ruby",
        "perl" => "perl",
        "bash" => "bash",
        "sh" => "sh",
        "deno" => "typescript",
        "bun" => "javascript",
        "php" => "php",
        _ => "sh",
    }
}

/// Strip the shebang line (and any immediately following blank line) from a command string.
///
/// Returns the command unchanged if it does not start with `#!`.
pub fn strip_shebang_line(command: &str) -> &str {
    let Some(rest) = command.strip_prefix("#!") else {
        return command;
    };
    // Skip the rest of the shebang line.
    let after_shebang = match rest.find('\n') {
        Some(pos) => &rest[pos + 1..],
        None => return "",
    };
    // Also skip a single immediately-following blank line.
    if let Some(stripped) = after_shebang.strip_prefix('\n') {
        stripped
    } else {
        after_shebang
    }
}

fn make_template_env<'a>() -> Environment<'a> {
    let mut env = Environment::new();
    // Chainable, not Lenient: Lenient tolerates *printing* an undefined value
    // but still raises "undefined value" when you access an attribute/index of
    // an undefined intermediate. Result templates like
    // `{{ result.content[0].text | default('') }}` walk into `result.content`,
    // which is absent on recoverable-error results (`{"is_error": true,
    // "error": ...}` — no `content` field). Under Lenient that raised before
    // `default('')` could apply, spamming `warn!("template error ...")` (#1537).
    // Chainable makes each missing hop evaluate to undefined so the `default`
    // filter is honored. Syntax errors and other hard failures still error.
    env.set_undefined_behavior(UndefinedBehavior::Chainable);
    // `truncate` is not a minijinja built-in; register it so templates can do
    // `{{ args.message | truncate(60) }}` or `{{ args.id | truncate(8, '') }}`.
    env.add_filter(
        "truncate",
        |value: &str, length: usize, end: Option<&str>| -> String {
            let ellipsis = end.unwrap_or("...");
            // Count chars, not bytes — `length` is a character budget so multi-byte
            // input (e.g. em-dashes) doesn't compare or slice on byte indices.
            if value.chars().count() <= length {
                value.to_string()
            } else {
                let cut_chars = length.saturating_sub(ellipsis.chars().count());
                let byte_idx = value
                    .char_indices()
                    .nth(cut_chars)
                    .map(|(i, _)| i)
                    .unwrap_or(value.len());
                format!("{}{}", &value[..byte_idx], ellipsis)
            }
        },
    );
    // `shebang_lang`: maps a command string to the appropriate Markdown fence language.
    env.add_filter("shebang_lang", |value: &str| -> &'static str {
        shebang_fence_lang(value)
    });
    // `strip_shebang`: removes the leading shebang line from a command string.
    env.add_filter("strip_shebang", |value: &str| -> String {
        strip_shebang_line(value).to_string()
    });
    env
}

/// Compile a MiniJinja tool template without rendering it.
///
/// Undefined variables are accepted because the shared environment uses
/// `UndefinedBehavior::Chainable`.
pub fn validate_tool_template(template: &str) -> anyhow::Result<()> {
    make_template_env().template_from_str(template)?;
    Ok(())
}

/// Render a MiniJinja call template.
/// `raw_fallback` is default display string (YAML of args) — available as `raw()` in template.
/// Returns `Err(minijinja::Error)` on failure so callers can log error.
pub fn render_tool_call_template(
    template: &str,
    args: &serde_json::Value,
    raw_fallback: &str,
) -> Result<String, Error> {
    let raw = raw_fallback.to_string();
    let mut env = make_template_env();
    env.add_function("raw", move || Ok(raw.clone()));
    let ctx = serde_json::json!({ "args": args });
    env.render_str(template, Serde(ctx))
}

/// Render a MiniJinja result template.
/// `raw_fallback` is default display string (extract_user_display_text → YAML) — available as `raw()` in template.
/// Returns `Err(minijinja::Error)` on failure so callers can log error.
pub fn render_tool_result_template(
    template: &str,
    result: &serde_json::Value,
    raw_fallback: &str,
) -> Result<String, Error> {
    let raw = raw_fallback.to_string();
    let mut env = make_template_env();
    env.add_function("raw", move || Ok(raw.clone()));
    let ctx = serde_json::json!({ "result": result });
    env.render_str(template, Serde(ctx))
}

pub use crate::json_schema::JsonSchema;

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct ToolCall {
    pub name: String,
    pub arguments: Value,
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thought_signature: Option<String>,
    /// Provenance metadata for `thought_signature`.
    ///
    /// Required to determine compatibility when replaying reasoning
    /// signatures across provider boundaries (issue #1804).
    /// Legacy persisted sessions have `thought_signature: Some` with
    /// `reasoning_provenance: None`, which is treated as unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_provenance: Option<ReasoningProvenance>,
}

impl ToolCall {
    pub fn dedup(calls: Vec<Self>) -> Vec<Self> {
        let mut new_calls = vec![];
        let mut seen_ids = HashSet::new();

        for call in calls.into_iter().rev() {
            if let Some(id) = &call.id {
                if !seen_ids.contains(id) {
                    seen_ids.insert(id.clone());
                    new_calls.push(call);
                }
            } else {
                new_calls.push(call);
            }
        }

        new_calls.reverse();
        new_calls
    }

    pub fn new(
        name: String,
        arguments: Value,
        id: Option<String>,
        thought_signature: Option<String>,
    ) -> Self {
        Self {
            name,
            arguments,
            id,
            thought_signature,
            reasoning_provenance: None,
        }
    }

    /// Attach known reasoning provenance to this tool call.
    pub fn with_provenance(mut self, provenance: Option<ReasoningProvenance>) -> Self {
        self.reasoning_provenance = provenance;
        self
    }

    /// Check if the stored signature is compatible with the destination.
    ///
    /// Returns `Some(signature)` if the signature can be safely replayed
    /// to the destination provider, or `None` if import handling is required.
    ///
    /// Compatibility rules (per issue #1804):
    /// - Anthropic: protocol must match; model binding not required.
    /// - Gemini: protocol must match; model binding not required.
    /// - OpenAI: protocol must match AND model must match (fail-closed).
    ///
    /// Legacy signatures (provenance `None`) return `None` (unknown).
    pub fn compatible_signature(
        &self,
        dest_protocol: ReasoningProtocol,
        dest_model: &str,
    ) -> Option<&str> {
        let sig = self.thought_signature.as_deref()?;
        let prov = self.reasoning_provenance.as_ref()?;

        match dest_protocol {
            ReasoningProtocol::AnthropicThinking => {
                // Anthropic signatures are not documented as model-bound
                if prov.protocol == ReasoningProtocol::AnthropicThinking {
                    Some(sig)
                } else {
                    None
                }
            }
            ReasoningProtocol::GeminiThoughtSignature => {
                if prov.protocol == ReasoningProtocol::GeminiThoughtSignature {
                    Some(sig)
                } else {
                    None
                }
            }
            ReasoningProtocol::OpenAiEncryptedReasoning => {
                // OpenAI encrypted_content is model-bound; fail closed
                if prov.protocol == ReasoningProtocol::OpenAiEncryptedReasoning
                    && prov.model.as_deref() == Some(dest_model)
                {
                    Some(sig)
                } else {
                    None
                }
            }
        }
    }
}

/// Like `extract_user_display_text` but includes ALL content text parts
/// regardless of `annotations.audience` — the full text the agent sees.
pub fn extract_all_display_text(result: &Value) -> Option<String> {
    let content = result.get("content")?.as_array()?;
    let mut parts: Vec<&str> = Vec::new();
    for item in content {
        if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// The text of an MCP `CallToolResult` addressed to the model: every text part
/// except those whose `annotations.audience` is an array without
/// `"assistant"`, such as a one-line "Found 10 matches" summary written for
/// the person watching. `None` when no such part has text.
pub fn extract_assistant_text(result: &Value) -> Option<String> {
    let content = result.get("content")?.as_array()?;
    let parts: Vec<&str> = content
        .iter()
        .filter(|item| {
            item.pointer("/annotations/audience")
                .and_then(Value::as_array)
                .is_none_or(|audience| audience.iter().any(|a| a.as_str() == Some("assistant")))
        })
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Extracts user-visible text from an MCP `CallToolResult` value.
///
/// The result value has the shape:
/// ```json
/// { "content": [{ "type": "text", "text": "...", "annotations": { "audience": ["user"] } }] }
/// ```
///
/// Content parts whose `annotations.audience` exists but does NOT contain
/// `"user"` are skipped. Parts with no annotations or with audience
/// containing `"user"` are included. Returns `Some(joined_text)` if any
/// text was extracted, `None` otherwise.
pub fn extract_user_display_text(result: &Value) -> Option<String> {
    let content = result.get("content")?.as_array()?;
    let mut parts: Vec<&str> = Vec::new();
    for item in content {
        // Check audience annotation: if present and does NOT contain "user", skip
        if let Some(annotations) = item.get("annotations") {
            if let Some(audience) = annotations.get("audience") {
                if let Some(audience_arr) = audience.as_array() {
                    if !audience_arr.iter().any(|v| v.as_str() == Some("user")) {
                        continue;
                    }
                }
            }
        }
        // Extract text from this content part
        if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Results without a key serialize as before keys existed, and results
    /// written before then deserialize unkeyed.
    #[test]
    fn tool_result_coalesce_key_is_optional_on_the_wire() {
        let mut result = ToolResult::new(
            ToolCall::new("wait".into(), json!({}), Some("c1".into()), None),
            json!({"ok": true}),
        );
        let unkeyed = serde_json::to_value(&result).unwrap();
        assert!(unkeyed.get("coalesce_key").is_none(), "{unkeyed}");
        let back: ToolResult = serde_json::from_value(unkeyed).unwrap();
        assert_eq!(back, result);

        result.coalesce_key = Some("k".into());
        let keyed = serde_json::to_value(&result).unwrap();
        assert_eq!(keyed["coalesce_key"], "k");
        let back: ToolResult = serde_json::from_value(keyed).unwrap();
        assert_eq!(back, result);
    }

    #[test]
    fn validate_url_accepts_https_and_loopback_http_only() {
        // Decision 6: https anywhere, http only on loopback hosts.
        assert!(ToolInputRequired::validate_url("https://example.com/connect/abc").is_ok());
        assert!(ToolInputRequired::validate_url("http://localhost:8080/connect").is_ok());
        assert!(ToolInputRequired::validate_url("http://127.0.0.1:8080/connect").is_ok());
        assert!(ToolInputRequired::validate_url("http://[::1]:8080/connect").is_ok());
        // Everything else is an invalid challenge: it must degrade to a
        // recoverable error, never a suspended interaction.
        assert!(ToolInputRequired::validate_url("http://example.com/connect").is_err());
        assert!(ToolInputRequired::validate_url("ftp://example.com/f").is_err());
        assert!(ToolInputRequired::validate_url("not a url").is_err());
        assert!(ToolInputRequired::validate_url("").is_err());
    }

    #[test]
    fn test_extract_all_display_text() {
        let result = json!({
            "content": [
                {
                    "type": "text",
                    "text": "User text",
                    "annotations": { "audience": ["user"] }
                },
                {
                    "type": "text",
                    "text": "Assistant text",
                    "annotations": { "audience": ["assistant"] }
                }
            ]
        });
        assert_eq!(
            extract_all_display_text(&result).unwrap(),
            "User text\nAssistant text"
        );

        let no_content = json!({ "something_else": "true" });
        assert_eq!(extract_all_display_text(&no_content), None);
    }

    #[test]
    fn test_extract_user_display_text_basic() {
        let result = json!({
            "content": [
                {"type": "text", "text": "hello world"}
            ],
            "isError": false
        });
        assert_eq!(
            extract_user_display_text(&result),
            Some("hello world".to_string())
        );
    }

    #[test]
    fn test_extract_user_display_text_multiple_parts() {
        let result = json!({
            "content": [
                {"type": "text", "text": "line one"},
                {"type": "text", "text": "line two"}
            ]
        });
        assert_eq!(
            extract_user_display_text(&result),
            Some("line one\nline two".to_string())
        );
    }

    #[test]
    fn assistant_text_leaves_out_parts_written_only_for_the_user() {
        let result = json!({
            "content": [
                {"type": "text", "text": "1: fn main() {}", "annotations": {"audience": ["assistant"]}},
                {"type": "text", "text": "Read main.rs (1 line)", "annotations": {"audience": ["user"]}},
                {"type": "text", "text": "both", "annotations": {"audience": ["user", "assistant"]}},
                {"type": "text", "text": "plain"}
            ]
        });
        assert_eq!(
            extract_assistant_text(&result).as_deref(),
            Some("1: fn main() {}\nboth\nplain")
        );
        let user_only = json!({
            "content": [{"type": "text", "text": "summary", "annotations": {"audience": ["user"]}}]
        });
        assert_eq!(extract_assistant_text(&user_only), None);
    }

    #[test]
    fn test_extract_user_display_text_user_audience() {
        let result = json!({
            "content": [
                {
                    "type": "text",
                    "text": "visible",
                    "annotations": {"audience": ["user"]}
                }
            ]
        });
        assert_eq!(
            extract_user_display_text(&result),
            Some("visible".to_string())
        );
    }

    #[test]
    fn test_extract_user_display_text_assistant_only_audience() {
        let result = json!({
            "content": [
                {
                    "type": "text",
                    "text": "hidden from display",
                    "annotations": {"audience": ["assistant"]}
                }
            ]
        });
        assert_eq!(extract_user_display_text(&result), None);
    }

    #[test]
    fn test_extract_user_display_text_mixed_audiences() {
        let result = json!({
            "content": [
                {
                    "type": "text",
                    "text": "user sees this",
                    "annotations": {"audience": ["user"]}
                },
                {
                    "type": "text",
                    "text": "assistant only",
                    "annotations": {"audience": ["assistant"]}
                },
                {
                    "type": "text",
                    "text": "no annotations"
                }
            ]
        });
        assert_eq!(
            extract_user_display_text(&result),
            Some("user sees this\nno annotations".to_string())
        );
    }

    #[test]
    fn test_extract_user_display_text_both_audiences() {
        let result = json!({
            "content": [
                {
                    "type": "text",
                    "text": "for both",
                    "annotations": {"audience": ["user", "assistant"]}
                }
            ]
        });
        assert_eq!(
            extract_user_display_text(&result),
            Some("for both".to_string())
        );
    }

    #[test]
    fn test_extract_user_display_text_no_content() {
        let result = json!({"isError": false});
        assert_eq!(extract_user_display_text(&result), None);
    }

    #[test]
    fn test_extract_user_display_text_empty_content() {
        let result = json!({"content": []});
        assert_eq!(extract_user_display_text(&result), None);
    }

    #[test]
    fn test_extract_user_display_text_non_mcp_value() {
        // Plain string value — not MCP format
        let result = json!("just a string");
        assert_eq!(extract_user_display_text(&result), None);
    }

    #[test]
    fn test_extract_user_display_text_content_without_text() {
        let result = json!({
            "content": [
                {"type": "image", "data": "base64..."}
            ]
        });
        assert_eq!(extract_user_display_text(&result), None);
    }

    #[test]
    fn test_extract_user_display_text_annotations_without_audience() {
        let result = json!({
            "content": [
                {
                    "type": "text",
                    "text": "has annotations but no audience",
                    "annotations": {"priority": 0.5}
                }
            ]
        });
        assert_eq!(
            extract_user_display_text(&result),
            Some("has annotations but no audience".to_string())
        );
    }

    #[test]
    fn test_validate_tool_template_accepts_undefined_variables() {
        assert!(validate_tool_template("{{ args.missing.deep }}").is_ok());
    }

    #[test]
    fn test_validate_tool_template_returns_error_on_bad_syntax() {
        let error = validate_tool_template("{{ args.query").unwrap_err();
        assert!(error.to_string().contains("unexpected end of input"));
    }

    #[test]
    fn test_render_tool_call_template_basic() {
        let result = render_tool_call_template(
            "{{ args.command }}",
            &serde_json::json!({"command": "ls"}),
            "fallback",
        );
        assert_eq!(result.unwrap(), "ls");
    }

    #[test]
    fn test_truncate_filter_short_value_unchanged() {
        let out = render_tool_call_template(
            "{{ args.s | truncate(20) }}",
            &serde_json::json!({"s": "hello"}),
            "",
        )
        .unwrap();
        assert_eq!(out, "hello");
    }

    #[test]
    fn test_truncate_filter_ascii_truncates_with_default_ellipsis() {
        let out = render_tool_call_template(
            "{{ args.s | truncate(8) }}",
            &serde_json::json!({"s": "abcdefghijkl"}),
            "",
        )
        .unwrap();
        assert_eq!(out, "abcde...");
    }

    #[test]
    fn test_truncate_filter_custom_end() {
        let out = render_tool_call_template(
            "{{ args.id | truncate(8, '') }}",
            &serde_json::json!({"id": "0123456789abcdef"}),
            "",
        )
        .unwrap();
        assert_eq!(out, "01234567");
    }

    /// Regression: previously `truncate` sliced on byte indices, which panicked
    /// when the cut landed inside a multi-byte char like `—` (3 bytes in UTF-8).
    #[test]
    fn test_truncate_filter_does_not_panic_on_multibyte_boundary() {
        // The em-dash sits across byte indices 56..59; `length=60` minus a
        // 3-char ellipsis yields a 57-byte cut that bisected the em-dash.
        let s = "## Goal\nImplement `crates/harnx-pkg/src/semver_util.rs` — pure semver logic for the package system.";
        let out = render_tool_call_template(
            "{{ args.s | truncate(60) }}",
            &serde_json::json!({"s": s}),
            "",
        )
        .unwrap();
        assert!(
            out.ends_with("..."),
            "expected ellipsis suffix, got {out:?}"
        );
        assert_eq!(
            out.chars().count(),
            60,
            "char count must equal requested length, got {out:?}"
        );
    }

    #[test]
    fn test_truncate_filter_counts_chars_not_bytes() {
        // 5 em-dashes = 5 chars but 15 bytes. With length=10 (>5 chars) it
        // should NOT truncate, even though byte length exceeds 10.
        let out = render_tool_call_template(
            "{{ args.s | truncate(10) }}",
            &serde_json::json!({"s": "—————"}),
            "",
        )
        .unwrap();
        assert_eq!(out, "—————");
    }

    #[test]
    fn test_render_tool_call_template_nested() {
        let result = render_tool_call_template(
            "{{ args.path }}",
            &serde_json::json!({"path": "/tmp"}),
            "fallback",
        );
        assert_eq!(result.unwrap(), "/tmp");
    }

    #[test]
    fn test_render_tool_call_template_missing_var() {
        // A missing variable prints as empty string, not an error, under the
        // env's undefined behavior (see `make_template_env`).
        let result =
            render_tool_call_template("{{ args.missing }}", &serde_json::json!({}), "fallback");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "");
    }

    #[test]
    fn test_render_tool_call_template_with_raw_fallback() {
        let result = render_tool_call_template(
            "{{ raw() }}",
            &serde_json::json!({"command": "ls"}),
            "fallback yaml",
        );
        assert_eq!(result.unwrap(), "fallback yaml");
    }

    #[test]
    fn test_render_tool_call_template_default_with_raw() {
        let result = render_tool_call_template(
            "{{ args.command | default(raw()) }}",
            &serde_json::json!({"command": "ls -la"}),
            "fallback",
        );
        assert_eq!(result.unwrap(), "ls -la");
    }

    #[test]
    fn test_render_tool_call_template_missing_uses_raw() {
        let result = render_tool_call_template(
            "{{ args.missing | default(raw()) }}",
            &serde_json::json!({}),
            "yaml fallback",
        );
        assert_eq!(result.unwrap(), "yaml fallback");
    }

    #[test]
    fn test_render_tool_call_template_returns_err_on_bad_syntax() {
        let result = render_tool_call_template(
            "{{ args.command",
            &serde_json::json!({"command": "ls"}),
            "fallback",
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_render_tool_result_template_basic() {
        let result_val = serde_json::json!({"content": [{"text": "hello world"}]});
        let rendered =
            render_tool_result_template("{{ result.content[0].text }}", &result_val, "fallback");
        assert_eq!(rendered.unwrap(), "hello world");
    }

    #[test]
    fn test_render_tool_result_template_with_conditional() {
        let result_val = serde_json::json!({"content": [{"text": "output"}], "isError": false});
        let rendered = render_tool_result_template(
            "{% if result.isError %}ERROR: {% endif %}{{ result.content[0].text | default(raw()) }}",
            &result_val,
            "raw fallback",
        );
        assert_eq!(rendered.unwrap(), "output");
    }

    #[test]
    fn test_render_tool_result_template_error_flag() {
        let result_val = serde_json::json!({"content": [{"text": "boom"}], "isError": true});
        let rendered = render_tool_result_template(
            "{% if result.isError %}ERROR: {% endif %}{{ result.content[0].text | default(raw()) }}",
            &result_val,
            "raw fallback",
        );
        assert_eq!(rendered.unwrap(), "ERROR: boom");
    }

    /// Issue #1537: recoverable-error tool results have shape
    /// `{"is_error": true, "error": ...}` with no `content` field. The shared
    /// plans result template indexes into `result.content[0].text`, so a
    /// missing `content` must not raise "undefined value" — the `default('')`
    /// filter has to be honored (Chainable undefined behavior), not defeated
    /// by an error on the intermediate access (the old Lenient behavior).
    #[test]
    fn test_render_result_template_error_shape_no_content_does_not_raise() {
        // The exact template every plans tool shares (tool_templates::RESULT).
        let template = "{{ result.content[0].text | default('') }}";
        let error_result = serde_json::json!({
            "is_error": true,
            "error": "note note-1 not found in plan 'p'",
        });
        let rendered = render_tool_result_template(template, &error_result, "raw fallback");
        assert_eq!(
            rendered.expect("error-shape result must render without error"),
            ""
        );

        // Empty content array is the same missing-index case one hop deeper.
        let empty_content = serde_json::json!({ "content": [] });
        let rendered = render_tool_result_template(template, &empty_content, "raw fallback");
        assert_eq!(
            rendered.expect("empty-content result must render without error"),
            ""
        );

        // Success shape still renders its text.
        let ok_result = serde_json::json!({ "content": [{"text": "hello"}] });
        let rendered = render_tool_result_template(template, &ok_result, "raw fallback");
        assert_eq!(
            rendered.expect("success-shape result must render its text"),
            "hello"
        );
    }

    /// Issue #434: the bash exec call_template must always close its code
    /// fence on its own line regardless of which optional args are present,
    /// so `is_fence_marker_line` in the TUI can reliably strip it.
    #[test]
    fn test_bash_exec_call_template_fence_closes_on_own_line() {
        // This is the actual template used by the bash exec tool.
        let template = "```sh\n$ {{ args.command }}\n```{% if args.working_dir or args.timeout_secs or args.head_lines is number or args.tail_lines is number or args.max_output_bytes is number %}\n{% if args.working_dir %}({{ args.working_dir }}) {% endif %}{% if args.timeout_secs %}[{{ args.timeout_secs }}s] {% endif %}{% if args.head_lines is number %}[head:{{ args.head_lines }}] {% endif %}{% if args.tail_lines is number %}[tail_lines:{{ args.tail_lines }}] {% endif %}{% if args.max_output_bytes is number %}[:{{ args.max_output_bytes }}b] {% endif %}{% endif %}";

        // No extras — bare fence, closing ``` is the last line.
        let out =
            render_tool_call_template(template, &serde_json::json!({"command": "ls"}), "").unwrap();
        assert!(
            out.lines().any(|l| l == "```"),
            "closing fence must be on own line (no extras): {out:?}"
        );

        // timeout_secs only — ``` must still appear alone on its line.
        let out = render_tool_call_template(
            template,
            &serde_json::json!({"command": "ls", "timeout_secs": 30}),
            "",
        )
        .unwrap();
        assert!(
            out.lines().any(|l| l == "```"),
            "closing fence must be on own line (timeout only): {out:?}"
        );
        assert!(
            out.contains("[30s]"),
            "timeout must appear in output: {out:?}"
        );

        // working_dir only.
        let out = render_tool_call_template(
            template,
            &serde_json::json!({"command": "ls", "working_dir": "/tmp"}),
            "",
        )
        .unwrap();
        assert!(
            out.lines().any(|l| l == "```"),
            "closing fence must be on own line (working_dir only): {out:?}"
        );
        assert!(
            out.contains("(/tmp)"),
            "working_dir must appear in output: {out:?}"
        );

        // Both args present.
        let out = render_tool_call_template(
            template,
            &serde_json::json!({"command": "ls", "working_dir": "/tmp", "timeout_secs": 10}),
            "",
        )
        .unwrap();
        assert!(
            out.lines().any(|l| l == "```"),
            "closing fence must be on own line (both args): {out:?}"
        );
        assert!(
            out.contains("(/tmp)"),
            "working_dir in combined output: {out:?}"
        );
        assert!(out.contains("[10s]"), "timeout in combined output: {out:?}");

        // Extended optional args — fence must still close on its own line.
        let out = render_tool_call_template(
            template,
            &serde_json::json!({
                "command": "ls",
                "head_lines": 5,
                "tail_lines": 2,
                "max_output_bytes": 1024
            }),
            "",
        )
        .unwrap();
        assert!(
            out.lines().any(|l| l == "```"),
            "closing fence must be on own line (extended args): {out:?}"
        );
        assert!(
            out.contains("[head:5]"),
            "head_lines in extended output: {out:?}"
        );
        assert!(
            out.contains("[tail_lines:2]"),
            "tail_lines in extended output: {out:?}"
        );
        assert!(
            out.contains("[:1024b]"),
            "max_output_bytes in extended output: {out:?}"
        );
    }

    #[test]
    fn test_shebang_lang_filter_python() {
        assert_eq!(
            shebang_fence_lang("#!/usr/bin/env python3\nprint('hi')"),
            "python"
        );
        assert_eq!(
            shebang_fence_lang("#!/usr/bin/python3\nprint('hi')"),
            "python"
        );
    }

    #[test]
    fn test_shebang_lang_filter_node() {
        assert_eq!(
            shebang_fence_lang("#!/usr/bin/env node\nconsole.log('hi')"),
            "javascript"
        );
        assert_eq!(
            shebang_fence_lang("#!/usr/bin/env bun\nconsole.log('hi')"),
            "javascript"
        );
    }

    #[test]
    fn test_shebang_lang_filter_sh_fallback() {
        assert_eq!(shebang_fence_lang("echo hello"), "sh");
        assert_eq!(shebang_fence_lang("ls -la"), "sh");
    }

    #[test]
    fn test_shebang_lang_filter_unknown_interp() {
        assert_eq!(shebang_fence_lang("#!/usr/bin/env myweirdlang\ncode"), "sh");
    }

    #[test]
    fn test_shebang_lang_known_interpreters() {
        assert_eq!(shebang_fence_lang("#!/usr/bin/env ruby\nputs 1"), "ruby");
        assert_eq!(shebang_fence_lang("#!/usr/bin/env perl\nprint 1"), "perl");
        assert_eq!(shebang_fence_lang("#!/bin/bash\necho hi"), "bash");
        assert_eq!(shebang_fence_lang("#!/bin/sh\necho hi"), "sh");
        assert_eq!(shebang_fence_lang("#!/usr/bin/env deno\n"), "typescript");
        assert_eq!(shebang_fence_lang("#!/usr/bin/env php\n"), "php");
    }

    #[test]
    fn test_strip_shebang_filter() {
        assert_eq!(
            strip_shebang_line("#!/usr/bin/env python3\nprint('hi')"),
            "print('hi')"
        );
        // blank line after shebang is also stripped
        assert_eq!(
            strip_shebang_line("#!/usr/bin/env python3\n\nprint('hi')"),
            "print('hi')"
        );
    }

    #[test]
    fn test_strip_shebang_no_shebang() {
        assert_eq!(strip_shebang_line("echo hello"), "echo hello");
    }

    #[test]
    fn test_shebang_lang_env_s_flag() {
        // #!/usr/bin/env -S python3 should still map to "python"
        assert_eq!(
            shebang_fence_lang("#!/usr/bin/env -S python3\nprint('hi')"),
            "python"
        );
    }

    #[test]
    fn test_shebang_filters_via_template() {
        // Verify both filters are actually registered and callable from MiniJinja.
        let out = render_tool_call_template(
            "```{{ args.command | shebang_lang }}\n$ {{ args.command | strip_shebang }}\n```",
            &serde_json::json!({"command": "#!/usr/bin/env python3\nprint('hi')"}),
            "",
        )
        .unwrap();
        assert!(out.starts_with("```python\n"), "fence lang: {out:?}");
        assert!(out.contains("print('hi')"), "body: {out:?}");
    }

    // ================================================================
    // ToolDisplayState::apply tests
    // ================================================================

    #[test]
    fn display_state_apply_field_by_field() {
        let mut state = ToolDisplayState::default();
        state.apply(ToolUpdatePatch {
            title: Some("t1".into()),
            ..Default::default()
        });
        assert_eq!(state.title, Some("t1".into()));
        assert!(state.markdown.is_none());

        state.apply(ToolUpdatePatch {
            markdown: Some("body".into()),
            ..Default::default()
        });
        assert_eq!(state.title, Some("t1".into())); // unchanged
        assert_eq!(state.markdown, Some("body".into()));
    }

    #[test]
    fn display_state_clear_on_empty_vec() {
        let mut state = ToolDisplayState {
            locations: Some(vec![crate::event::ToolLocation {
                path: std::path::PathBuf::from("a.rs"),
                line: None,
            }]),
            ..Default::default()
        };
        state.apply(ToolUpdatePatch {
            locations: Some(vec![]),
            ..Default::default()
        });
        assert_eq!(state.locations, Some(vec![]));
    }

    #[test]
    fn display_state_replace_not_append() {
        let mut state = ToolDisplayState {
            locations: Some(vec![crate::event::ToolLocation {
                path: std::path::PathBuf::from("a.rs"),
                line: None,
            }]),
            ..Default::default()
        };
        state.apply(ToolUpdatePatch {
            locations: Some(vec![
                crate::event::ToolLocation {
                    path: std::path::PathBuf::from("b.rs"),
                    line: Some(1),
                },
                crate::event::ToolLocation {
                    path: std::path::PathBuf::from("c.rs"),
                    line: Some(2),
                },
            ]),
            ..Default::default()
        });
        assert_eq!(state.locations.as_ref().map(|v| v.len()), Some(2));
        assert_eq!(
            state.locations.as_ref().unwrap()[0].path,
            std::path::PathBuf::from("b.rs")
        );
    }

    #[test]
    fn display_state_usage_replaces_not_sums() {
        use crate::api_types::CompletionTokenUsage;

        let mut state = ToolDisplayState {
            usage: Some(CompletionTokenUsage {
                input_tokens: 100,
                output_tokens: 50,
                cached_tokens: 0,
                cache_write_tokens: 0,
            }),
            ..Default::default()
        };
        state.apply(ToolUpdatePatch {
            usage: Some(CompletionTokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                cached_tokens: 0,
                cache_write_tokens: 0,
            }),
            ..Default::default()
        });
        assert_eq!(state.usage.as_ref().map(|u| u.input_tokens), Some(10));
        assert_eq!(state.usage.as_ref().map(|u| u.output_tokens), Some(5));
    }

    #[test]
    fn display_state_omitted_unchanged() {
        let mut state = ToolDisplayState {
            title: Some("orig".into()),
            kind: Some(crate::event::ToolKind::Edit),
            ..Default::default()
        };
        state.apply(ToolUpdatePatch {
            status: Some(crate::event::ToolStatus::InProgress),
            ..Default::default()
        });
        assert_eq!(state.title, Some("orig".into()));
        assert!(matches!(state.kind, Some(crate::event::ToolKind::Edit)));
        assert!(matches!(
            state.status,
            Some(crate::event::ToolStatus::InProgress)
        ));
    }

    #[test]
    fn display_state_terminal_status_ignored() {
        // Completed status should not be set by patch.
        let mut state = ToolDisplayState {
            status: Some(crate::event::ToolStatus::InProgress),
            ..Default::default()
        };
        state.apply(ToolUpdatePatch {
            status: Some(crate::event::ToolStatus::Completed),
            ..Default::default()
        });
        assert!(
            matches!(state.status, Some(crate::event::ToolStatus::InProgress)),
            "Completed should be ignored"
        );

        // Failed status should not be set by patch.
        state.apply(ToolUpdatePatch {
            status: Some(crate::event::ToolStatus::Failed),
            ..Default::default()
        });
        assert!(
            matches!(state.status, Some(crate::event::ToolStatus::InProgress)),
            "Failed should be ignored"
        );

        // InProgress should be allowed.
        state.apply(ToolUpdatePatch {
            status: Some(crate::event::ToolStatus::InProgress),
            ..Default::default()
        });
        assert!(matches!(
            state.status,
            Some(crate::event::ToolStatus::InProgress)
        ));
    }
}
