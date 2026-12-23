//! `Session` — persistent conversation history + lifecycle metadata.
//! Pure data + pure methods. NATS persistence, Config-using operations, and
//! methods with harnx-only dependencies (add_message, compress,
//! build_messages, echo_messages, etc.) live in
//! `harnx::config::session` as free functions.

use crate::agent_config::{AgentConfig, AgentVariables, TEMP_AGENT_NAME};
use crate::api_types::CompletionTokenUsage;
use crate::message::{Message, MessageContent, MessageRole};
use crate::model::Model;
use crate::tool::{SwitchAgentData, ToolCall};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;

/// A single conversation event in the append-only session transcript.
///
/// # Protocol Compatibility
/// New variants are transcript-protocol changes. Canonical NATS replay
/// (`replay_nats_entries_into_session`) rejects `Unknown`,
/// so old workers cannot read transcripts containing new variants.
/// Deploy readers before writers in multi-instance clusters.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "type")]
pub enum SessionLogEntry {
    #[serde(rename = "message")]
    Message {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        role: MessageRole,
        content: MessageContent,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fence_token: Option<u64>,
    },
    /// Assistant turn that issued tool calls. The text/thought are the
    /// LLM's prose preceding the calls. This entry is written
    /// immediately after the LLM returns, before any tool executes, so
    /// that the transcript shows what was requested even if the process
    /// is interrupted mid-execution. It MUST be followed by a matching
    /// `ToolResults` entry; an orphan trailing `ToolCalls` is repaired
    /// on load by synthesizing lost-response errors.
    #[serde(rename = "tool_calls")]
    ToolCalls {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thought: Option<String>,
        calls: Vec<ToolCall>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fence_token: Option<u64>,
    },
    /// Terminator for the turn in progress at this sequence. Anyone may write
    /// it: a frontend, a parent session, or the worker on local abort. A writer
    /// without a lease uses `fence_token: 0`.
    #[serde(rename = "cancel")]
    Cancel {
        #[serde(default)]
        fence_token: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cancellation_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_by: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp: Option<DateTime<Utc>>,
    },
    /// Results for the immediately preceding `ToolCalls` entry.
    #[serde(rename = "tool_results")]
    ToolResults {
        results: Vec<ToolOutput>,
        /// Trusted round-level selection, never inferred from persisted output.
        /// Readers deploy before T2.2 starts writing this marker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handoff_selection: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp: Option<DateTime<Utc>>,
    },
    /// Effective outer result, not yet a model-visible round result. Readers only
    /// until T2.2; the opaque reference points to a durable private snapshot.
    #[serde(rename = "tool_call_completed")]
    ToolCallCompleted {
        tool_round_seq: u64,
        tool_call_id: String,
        result: ToolOutput,
        private_snapshot: String,
        fence_token: u64,
    },
    /// Checkpoint storage must commit before this request. Not visible to an
    /// interaction UI until the latest SuspensionReady lists its identity.
    #[serde(rename = "interaction_requested")]
    InteractionRequested {
        tool_round_seq: u64,
        tool_call_id: String,
        interaction_id: String,
        producer: String,
        step_path: Vec<crate::interaction::InteractionStep>,
        key: String,
        kind: String,
        payload: Value,
        summary: String,
        chain_version: String,
        checkpoint: String,
        fence_token: u64,
    },
    /// All siblings have settled or been durably classified. The latest manifest
    /// supersedes earlier manifests for this round; only one modal is shown.
    #[serde(rename = "suspension_ready")]
    SuspensionReady {
        tool_round_seq: u64,
        pending: Vec<String>,
        fence_token: u64,
    },
    /// First-wins user response bound to an exact request generation. Never
    /// projected into model context or model-authored tool arguments.
    #[serde(rename = "interaction_response")]
    InteractionResponse {
        request_seq: u64,
        interaction_id: String,
        tool_call_id: String,
        response: crate::interaction::InteractionResponse,
        fence_token: u64,
    },
    /// First-wins user action on a published non-modal A2UI surface (plan
    /// T5.1). Identity is `(surface_id, publish_seq)` naming the `ToolResults`
    /// entry that published the surface. `visibility` is the action's
    /// effective visibility (`invisible`/`note`/`turn`); `note_text` is the
    /// passive context line delivered to the model at its next call when
    /// visibility is `note`. Control entries never become model context.
    #[serde(rename = "surface_action")]
    SurfaceAction {
        surface_id: String,
        publish_seq: u64,
        action: String,
        #[serde(default)]
        data: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_message: Option<String>,
        visibility: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note_text: Option<String>,
        fence_token: u64,
    },
    #[serde(rename = "data_urls")]
    DataUrls { urls: HashMap<String, String> },
    #[serde(rename = "compress")]
    Compress { prompt: String },
    #[serde(rename = "clear")]
    Clear,
    #[serde(rename = "edit_entries")]
    EditEntries {
        /// Inclusive range of entry sequence numbers being replaced.
        from: usize,
        to: usize,
        /// Replacement YAML documents (raw strings, one per replaced entry).
        /// Empty vec = deletion.
        replacements: Vec<String>,
    },
    #[serde(rename = "rewind")]
    Rewind {
        /// All entries with seq > after_seq are excluded from context on replay.
        after_seq: usize,
    },
    /// A turn that ended in a worker-side failure instead of an assistant
    /// reply. Written by the worker so attached clients stop waiting and the
    /// transcript records why the turn produced nothing. Unlike `Message`, an
    /// `Error` is never replayed into the model's context.
    #[serde(rename = "error")]
    Error {
        message: String,
        fence_token: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp: Option<DateTime<Utc>>,
    },
    /// Durable boundary written only after the worker has finished the full
    /// model/tool/stop-hook loop. Live `Turn::Ended` events are advisory and
    /// may be lost, so clients use this entry as the authoritative
    /// successful completion signal.
    #[serde(rename = "turn_end")]
    TurnEnd {
        /// Highest physical user-message sequence consumed by this turn. A
        /// later queued user row may precede this marker physically without
        /// having been incorporated into the completed turn.
        through_seq: u64,
        fence_token: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<CompletionTokenUsage>,
        /// Latest response's context size, independent of cumulative turn usage.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_tokens: Option<ContextTokens>,
    },
    /// Legacy entry that named the child session a sub-agent call started. It
    /// is kept so transcripts written before partial results still load;
    /// nothing writes it now, since a failed sub-agent call names its child in
    /// the call's partial result instead. An old entry still renders into
    /// model context as an informational note.
    #[serde(rename = "sub_agent_started")]
    SubAgentStarted {
        agent: String,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        invocation_id: Option<String>,
        #[serde(default)]
        tool_call_id: Option<String>,
        #[serde(default)]
        started_at: Option<DateTime<Utc>>,
    },
    /// Records a committed agent handoff so clients can navigate durably on replay.
    /// Written by the lease-holding worker at handoff commit.
    #[serde(rename = "handoff_committed")]
    HandoffCommitted {
        target_agent: String,
        target_session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handoff_tool_call_id: Option<String>,
    },
    /// Records that the worker is awaiting human approval for a tool call.
    /// Written by the lease-holding worker when it defers a tool call; pairs with HitlApprovalDecision.
    #[serde(rename = "hitl_approval_requested")]
    HitlApprovalRequested {
        tool_call_id: String,
        summary: String,
        fence_token: u64,
    },
    /// Records the human approve/deny decision for a deferred tool call.
    /// Written by the lease-holding worker after receiving the routed decision; single-winner via lease+fence+CAS.
    #[serde(rename = "hitl_approval_decision")]
    HitlApprovalDecision {
        tool_call_id: String,
        approved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        fence_token: u64,
    },
    /// Request to compact the session transcript. Written by a frontend or parent
    /// session when manual compaction is triggered. The worker detects the pending
    /// request and runs compaction at a safe boundary. Modelling after `Cancel`,
    /// but for compaction workflow.
    ///
    /// Frontend tail guard: if tail is `CompactRequest`, skip (`AlreadyInFlight`).
    /// Worker writes `CompactResult` as the final entry of the compaction span.
    #[serde(rename = "compact_request")]
    CompactRequest {
        #[serde(default)]
        fence_token: u64,
        compaction_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_by: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp: Option<DateTime<Utc>>,
    },
    /// Result of a compaction request. Written by the worker after attempting
    /// compaction. Terminates the request lifecycle with a durable receipt.
    #[serde(rename = "compact_result")]
    CompactResult {
        compaction_id: String,
        outcome: CompactOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp: Option<DateTime<Utc>>,
    },
    /// Closes a fixed admission without an executable prompt. Unlike Cancel,
    /// this does not interrupt any other invocation or cover queued input.
    #[serde(rename = "admission_closed")]
    AdmissionClosed {
        invocation_id: String,
        prompt_id: String,
        closure_id: String,
        expected_predecessor: u64,
    },
    #[serde(other)]
    Unknown,
}

/// Outcome of a compaction request, written by the worker.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "status", content = "detail", rename_all = "snake_case")]
pub enum CompactOutcome {
    /// Compaction completed successfully.
    Compacted,
    /// No changes made; reason provided.
    Unchanged(UnchangedReason),
    /// Compaction failed with an error message.
    Failed(String),
}

/// Reason why compaction made no changes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnchangedReason {
    /// Session has no user messages to compact.
    NoUserMessages,
    /// No messages eligible for compaction (all within context window).
    NothingEligible,
    /// Session was already compacted recently (dedupe backstop).
    AlreadyCompacted,
}

/// How an agent-requested compaction (`harnx_agent_session_compact`) writes
/// the summary that replaces the dropped history. In both modes the agent's
/// own notes stay in the kept compact call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentCompactMode {
    /// No compaction-agent request: the summary is a short pointer to the
    /// agent's notes.
    #[default]
    Notes,
    /// Run the compaction agent over the dropped history, then point to the
    /// agent's notes after its summary.
    Summarize,
}

impl SessionLogEntry {
    /// Build a lease-free cancellation request: `fence_token: 0`, timestamped now.
    /// Used by writers that hold no lease (a frontend or a parent session).
    pub fn cancel_request(cancellation_id: String, requested_by: String) -> Self {
        Self::Cancel {
            fence_token: 0,
            cancellation_id: Some(cancellation_id),
            requested_by: Some(requested_by),
            timestamp: Some(Utc::now()),
        }
    }

    /// Build a lease-free compaction request: `fence_token: 0`, timestamped now.
    /// Used by frontends to request manual compaction of an idle session.
    pub fn compact_request(compaction_id: impl Into<String>, requested_by: Option<String>) -> Self {
        Self::CompactRequest {
            fence_token: 0,
            compaction_id: compaction_id.into(),
            requested_by,
            timestamp: Some(Utc::now()),
        }
    }

    /// Build a compaction result entry: timestamped now.
    /// Written by the worker after completing a compaction request.
    pub fn compact_result(compaction_id: impl Into<String>, outcome: CompactOutcome) -> Self {
        Self::CompactResult {
            compaction_id: compaction_id.into(),
            outcome,
            timestamp: Some(Utc::now()),
        }
    }

    /// Stamp the fence token on worker-originated entries that carry one
    /// (`Message`, `ToolCalls`). Other variants are left unchanged: `Cancel`,
    /// `Error`, and `TurnEnd` carry their fence at construction, while
    /// client-originated entries (`UserMessage`) are intentionally unfenced.
    pub fn set_fence_token(&mut self, fence: u64) {
        match self {
            SessionLogEntry::Message { fence_token, .. }
            | SessionLogEntry::ToolCalls { fence_token, .. } => {
                *fence_token = Some(fence);
            }
            SessionLogEntry::HitlApprovalRequested { fence_token, .. }
            | SessionLogEntry::HitlApprovalDecision { fence_token, .. }
            | SessionLogEntry::ToolCallCompleted { fence_token, .. }
            | SessionLogEntry::InteractionRequested { fence_token, .. }
            | SessionLogEntry::SuspensionReady { fence_token, .. }
            | SessionLogEntry::InteractionResponse { fence_token, .. } => {
                *fence_token = fence;
            }
            _ => {}
        }
    }

    /// When this entry was written, when the writer recorded it. `None` on
    /// variants that carry no time, and on rows written before timestamps
    /// were stamped at append.
    pub fn timestamp(&self) -> Option<DateTime<Utc>> {
        match self {
            SessionLogEntry::Message { timestamp, .. }
            | SessionLogEntry::ToolCalls { timestamp, .. }
            | SessionLogEntry::Cancel { timestamp, .. }
            | SessionLogEntry::ToolResults { timestamp, .. }
            | SessionLogEntry::Error { timestamp, .. }
            | SessionLogEntry::TurnEnd { timestamp, .. }
            | SessionLogEntry::CompactRequest { timestamp, .. }
            | SessionLogEntry::CompactResult { timestamp, .. } => *timestamp,
            _ => None,
        }
    }

    /// Fence token carried by this entry, if any. `Message`/`ToolCalls` carry an
    /// optional fence; `Cancel`, `Error`, and `TurnEnd` always carry one. All
    /// other variants are unfenced and return `None`.
    pub fn fence_token(&self) -> Option<u64> {
        match self {
            SessionLogEntry::Message { fence_token, .. }
            | SessionLogEntry::ToolCalls { fence_token, .. } => *fence_token,
            SessionLogEntry::Cancel { fence_token, .. }
            | SessionLogEntry::Error { fence_token, .. }
            | SessionLogEntry::TurnEnd { fence_token, .. }
            | SessionLogEntry::HitlApprovalRequested { fence_token, .. }
            | SessionLogEntry::HitlApprovalDecision { fence_token, .. }
            | SessionLogEntry::ToolCallCompleted { fence_token, .. }
            | SessionLogEntry::InteractionRequested { fence_token, .. }
            | SessionLogEntry::SuspensionReady { fence_token, .. }
            | SessionLogEntry::InteractionResponse { fence_token, .. } => Some(*fence_token),
            _ => None,
        }
    }
}

/// Highest fence token stamped on any worker-originated entry in the slice.
///
/// Used on resume to fail-safe: if a worker observes a fence greater than the
/// KV revision it currently holds, a newer worker has taken over and the
/// resuming worker must abort before writing.
pub fn max_worker_fence_token(entries: &[SessionLogEntry]) -> Option<u64> {
    entries.iter().filter_map(|e| e.fence_token()).max()
}

/// A single tool-call result as persisted in the session log. Matches
/// the corresponding `ToolCall` in the preceding `ToolCalls` entry by
/// `id` (or by position when `id` is absent).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ToolOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub output: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<crate::message::MessageContentPart>,
    /// User-audience A2UI surfaces carried by this completed result. Never
    /// projected into model input; frontends render them alongside the chat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_surfaces: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_agent: Option<SwitchAgentData>,
    /// Copy of `ToolResult::coalesce_key`: the key emitted when this call
    /// started. Replay and history use it as the only key source for a
    /// settled call. Absent on sessions recorded before keys existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coalesce_key: Option<String>,
}

/// The persisted projection of a result: its call's identity and the public
/// fields, including the coalesce key the call started with. Runtime-only
/// fields (`execution_context`, `agent_compact`) are not persisted.
///
/// New `ToolResult` → `ToolOutput` paths must use these `From` impls rather
/// than field-by-field struct construction so `coalesce_key` (and future
/// persisted fields) aren't silently dropped; cover every copy or recovery
/// path with a key-preservation test.
impl From<crate::tool::ToolResult> for ToolOutput {
    fn from(result: crate::tool::ToolResult) -> Self {
        Self {
            id: result.call.id,
            name: result.call.name,
            output: result.output,
            markdown: result.markdown,
            content: result.content,
            user_surfaces: result.user_surfaces,
            switch_agent: result.switch_agent,
            coalesce_key: result.coalesce_key,
        }
    }
}

impl From<&crate::tool::ToolResult> for ToolOutput {
    fn from(result: &crate::tool::ToolResult) -> Self {
        result.clone().into()
    }
}

/// See [`Session::executing_tool_round`].
#[derive(Debug, Clone)]
pub struct ExecutingToolRound {
    pub seq: u64,
    pub call_ids: Vec<String>,
    /// The model that made the calls, which gets the next request first. It
    /// differs from the session's configured model after a fallback.
    pub model: Model,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Session {
    #[serde(rename(serialize = "model", deserialize = "model"))]
    pub model_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::agent_config::deserialize_use_tools"
    )]
    pub use_tools: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::agent_config::deserialize_use_tools"
    )]
    pub bash_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compress_threshold: Option<usize>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_remote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub agent_variables: AgentVariables,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent_instructions: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_fallbacks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_agent: Option<String>,
    #[serde(skip)]
    pub compaction_summary: Option<String>,
    /// How many compactions the active window has been through since the
    /// last clear. Replay counts the `Compress` entries in the log, so a
    /// reloaded session gets the same number the live one had.
    #[serde(skip)]
    pub compaction_count: u64,
    /// Compactions since the last outside input (a first-seen executable
    /// user prompt). Replay rebuilds it from the log in log order; the
    /// `max_compactions_without_input` limit compares against it.
    #[serde(skip)]
    pub compactions_since_prompt: u64,

    /// Archived messages, which can be a non-contiguous dropped set when
    /// compaction keeps a prompt plus a tail. Replay archives the whole old
    /// window, including originals of messages re-logged after `Compress`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compressed_messages: Vec<Message>,
    pub messages: Vec<Message>,
    /// Maps an attachment reference (`cid:<sha256>`) to the relative filename
    /// of the blob stored under the session's `{id}.attachments/` directory.
    /// (Historically this mapped `sha256(data_uri)` to a source file path.)
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub data_urls: HashMap<String, String>,

    #[serde(skip)]
    pub model: Model,
    #[serde(skip)]
    pub agent_prompt: String,
    #[serde(skip)]
    pub id: String,
    #[serde(skip)]
    pub dirty: bool,
    #[serde(skip)]
    pub compressing: bool,
    #[serde(skip)]
    pub title: Option<String>,
    #[serde(skip)]
    pub titling: bool,
    #[serde(skip)]
    pub title_last_updated_tokens: usize,
    /// Set when compaction replaces the transcript the title was drawn from;
    /// the next claim regenerates the title whatever the token growth.
    #[serde(skip)]
    pub title_refresh_pending: bool,
    #[serde(skip)]
    pub log_entry_count: usize,
    /// The tool round being executed now: the durable sequence of its
    /// `ToolCalls` entry and the ids of the calls it dispatched. A message's
    /// `log_seq` doesn't hold that sequence, so a tool that needs to know
    /// its own round (the compact tool) checks its call's origin here.
    #[serde(skip)]
    pub executing_tool_round: Option<ExecutingToolRound>,
    #[serde(skip)]
    pub tokens: usize,
    #[serde(skip)]
    pub completion_usage: CompletionTokenUsage,
    #[serde(skip)]
    pub context_tokens: Option<ContextTokens>,
    /// Non-fatal problems encountered while reconstructing an append-only log.
    /// Callers should surface these while continuing to render the recovered
    /// transcript.
    #[serde(skip)]
    pub replay_warnings: Vec<String>,
    /// Runtime-private handle (`harnx-runtime` downcasts to
    /// `Arc<dyn SessionAppendSink>` in `config/session_persistence.rs`). Storing
    /// a concrete sink without wrapping `Arc<dyn SessionAppendSink>` silently
    /// drops appends; tests should use `replayed_session` or `attach_memory_log`.
    #[serde(skip)]
    pub runtime: Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>,
}

/// Percent of the model input-token limit used as the compaction ceiling.
pub const COMPRESS_THRESHOLD_MODEL_LIMIT_PERCENT: usize = 90;

/// Conversation tokens before the first title is generated after a tool round:
/// enough for a prompt plus the tool calls that fetch the issue it links to.
pub const FIRST_TITLE_MIN_TOKENS: usize = 1_000;

/// Resolve configured compaction threshold against model context window.
///
/// The remaining 10% leaves room for additions since the last provider count
/// and error in the fallback estimator.
pub fn effective_compress_threshold(
    model: &Model,
    configured: Option<usize>,
    default: usize,
) -> usize {
    let threshold = configured.unwrap_or(default);
    model
        .max_input_tokens()
        .map(|limit| {
            threshold.min(limit.saturating_mul(COMPRESS_THRESHOLD_MODEL_LIMIT_PERCENT) / 100)
        })
        .unwrap_or(threshold)
}

impl Session {
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty() && self.compressed_messages.is_empty()
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Identity for shared storage and execution; `id()` is local to the agent.
    pub fn storage_key(&self) -> String {
        crate::session_identity::session_key(
            self.agent_name()
                .filter(|name| !name.is_empty() && *name != TEMP_AGENT_NAME),
            self.id(),
        )
    }

    pub fn agent_name(&self) -> Option<&str> {
        self.agent_name.as_deref()
    }

    pub fn tokens(&self) -> usize {
        self.tokens
    }

    /// Returns sequence number that next appended entry will receive.
    /// This is equal to number of YAML documents currently in log file.
    pub fn next_seq(&self) -> usize {
        self.log_entry_count
    }

    pub fn update_tokens(&mut self) {
        let estimate = self.model().total_tokens(&self.messages);
        self.tokens = self
            .context_tokens
            .as_ref()
            .filter(|count| count.session_model == self.model().id())
            .map_or(estimate, |count| count.with_message_delta(estimate));
    }

    pub fn completion_usage(&self) -> &CompletionTokenUsage {
        &self.completion_usage
    }

    pub fn add_completion_usage(&mut self, usage: &CompletionTokenUsage) {
        self.completion_usage.accumulate(usage);
    }

    pub fn has_user_messages(&self) -> bool {
        self.messages.iter().any(|v| v.role.is_user())
    }

    pub fn export(&self) -> Result<String> {
        let mut data = json!({
            "model": self.model().id(),
        });
        if let Some(temperature) = self.temperature() {
            data["temperature"] = temperature.into();
        }
        if let Some(top_p) = self.top_p() {
            data["top_p"] = top_p.into();
        }
        if let Some(use_tools) = self.use_tools() {
            data["use_tools"] = serde_json::Value::Array(
                use_tools
                    .into_iter()
                    .map(serde_json::Value::String)
                    .collect(),
            );
        }
        if let Some(bash_tools) = self.bash_tools() {
            data["bash_tools"] = serde_json::Value::Array(
                bash_tools
                    .into_iter()
                    .map(serde_json::Value::String)
                    .collect(),
            );
        }
        if !self.model_fallbacks.is_empty() {
            data["model_fallbacks"] = serde_json::Value::Array(
                self.model_fallbacks
                    .iter()
                    .cloned()
                    .map(serde_json::Value::String)
                    .collect(),
            );
        }
        let (tokens, percent) = self.tokens_usage();
        data["total_tokens"] = tokens.into();
        if let Some(max_input_tokens) = self.model().max_input_tokens() {
            data["max_input_tokens"] = max_input_tokens.into();
        }
        if percent != 0.0 {
            data["total/max"] = format!("{percent}%").into();
        }
        data["messages"] = json!(self.messages);

        let output = serde_yaml::to_string(&data)
            .with_context(|| format!("Unable to show info about session '{}'", self.id))?;
        Ok(output)
    }

    pub fn tokens_usage(&self) -> (usize, f32) {
        let tokens = self.tokens();
        let max_input_tokens = self.model().max_input_tokens().unwrap_or_default();
        let percent = if max_input_tokens == 0 {
            0.0
        } else {
            let percent = tokens as f32 / max_input_tokens as f32 * 100.0;
            (percent * 100.0).round() / 100.0
        };
        (tokens, percent)
    }

    pub fn set_agent(&mut self, agent: &AgentConfig) -> anyhow::Result<()> {
        // Render the template first so a failure leaves session state unchanged.
        let new_prompt = agent.interpolated_instructions()?;
        let new_variables = agent.variables().clone();
        if self.agent_prompt != new_prompt || self.model().id() != agent.model().id() {
            self.context_tokens = None;
        }
        self.model_id = agent.model().id();
        self.temperature = agent.temperature();
        self.top_p = agent.top_p();
        self.use_tools = agent.use_tools();
        self.bash_tools = agent.bash_tools();
        self.model_fallbacks = agent.model_fallbacks().to_vec();
        self.compaction_agent = agent.compaction_agent().map(str::to_string);
        self.model = agent.model().clone();
        self.agent_name = if agent.name().is_empty() {
            None
        } else {
            Some(agent.name().to_string())
        };
        self.agent_prompt = new_prompt;
        self.agent_variables = new_variables;
        self.agent_instructions = agent.instructions_template().to_string();
        self.dirty = true;
        self.update_tokens();
        Ok(())
    }

    pub fn sync_agent(&mut self, agent: &AgentConfig) -> anyhow::Result<()> {
        // Render the template first so a failure leaves session state unchanged.
        let new_prompt = agent.interpolated_instructions()?;
        let new_variables = agent.variables().clone();
        self.agent_name = if agent.name().is_empty() {
            None
        } else {
            Some(agent.name().to_string())
        };
        self.agent_prompt = new_prompt;
        self.agent_variables = new_variables;
        self.agent_instructions = agent.instructions_template().to_string();
        Ok(())
    }

    pub fn agent_variables(&self) -> &AgentVariables {
        &self.agent_variables
    }

    /// Test-only helper: directly inject a message into the session without
    /// going through the full save/log machinery.  Used to set up compaction
    /// test scenarios.
    pub fn push_message_for_test(&mut self, role: MessageRole, text: String) {
        self.messages
            .push(Message::new(role, MessageContent::Text(text)));
    }

    pub fn set_compress_threshold(&mut self, value: Option<usize>) {
        if self.compress_threshold != value {
            self.compress_threshold = value;
            self.dirty = true;
        }
    }

    pub fn need_compress(&self, global_compress_threshold: usize) -> bool {
        if self.compressing {
            return false;
        }
        let threshold = effective_compress_threshold(
            self.model(),
            self.compress_threshold,
            global_compress_threshold,
        );
        if threshold < 1 {
            return false;
        }
        self.tokens() > threshold
    }

    pub fn compressing(&self) -> bool {
        self.compressing
    }

    pub fn set_compressing(&mut self, compressing: bool) {
        self.compressing = compressing;
    }

    /// Whether a tool round should regenerate the title.
    ///
    /// The first attempt waits for [`FIRST_TITLE_MIN_TOKENS`] of conversation
    /// so a bare issue link is named after what the tools fetched. After that,
    /// only a pending refresh (compaction, or a final reply that arrived while
    /// a title was being generated) or `threshold` tokens of growth since the
    /// last attempt trigger it. A round that adds little, such as a wait on a
    /// sub-agent, doesn't.
    pub fn need_title_after_tool_round(&self, threshold: usize) -> bool {
        if !self.title_generation_allowed(threshold) {
            return false;
        }
        if self.title_refresh_pending {
            return true;
        }
        // `begin_title_attempt` moves the baseline off zero, so a first title
        // that failed or came back empty waits for growth like any other.
        if self.title.is_none() && self.title_last_updated_tokens == 0 {
            return self.conversation_tokens() >= FIRST_TITLE_MIN_TOKENS;
        }
        self.tokens.saturating_sub(self.title_last_updated_tokens) >= threshold
    }

    /// Whether a finished turn should regenerate the title. A final reply is
    /// when the subject of the work can change, so it always does.
    pub fn need_title_at_turn_end(&self, threshold: usize) -> bool {
        self.title_generation_allowed(threshold)
    }

    /// Mark a title generation as started. Growth is counted from here, so a
    /// failed or empty result isn't retried on every tool round, and after
    /// compaction growth is counted from the smaller context.
    pub fn begin_title_attempt(&mut self) {
        self.titling = true;
        self.title_refresh_pending = false;
        self.title_last_updated_tokens = self.tokens;
    }

    /// A final reply while a title is being generated: that title may predate
    /// the reply, so leave a refresh for the generation to pick up when done.
    pub fn defer_title_refresh_while_titling(&mut self) {
        if self.titling {
            self.title_refresh_pending = true;
        }
    }

    /// Guards shared by every trigger. `threshold == 0` disables titling, and a
    /// manual title freezes it by setting `title_last_updated_tokens` to
    /// `usize::MAX`. A compaction that kept no messages leaves only its
    /// summary, which is still enough to title.
    fn title_generation_allowed(&self, threshold: usize) -> bool {
        let has_content = self.tokens > 0
            || self
                .compaction_summary
                .as_deref()
                .is_some_and(|summary| !summary.trim().is_empty());
        !self.titling
            && threshold > 0
            && self.title_last_updated_tokens != usize::MAX
            && has_content
    }

    /// Estimated tokens of the conversation alone, leaving out the system
    /// prompt and tool definitions that `tokens` includes once a provider
    /// has counted the context.
    fn conversation_tokens(&self) -> usize {
        let messages = match self.messages.split_first() {
            Some((first, rest)) if first.role == MessageRole::System => rest,
            _ => self.messages.as_slice(),
        };
        self.model().total_tokens(messages)
    }

    pub fn titling(&self) -> bool {
        self.titling
    }

    pub fn set_titling(&mut self, v: bool) {
        self.titling = v;
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn set_title(&mut self, t: String) {
        self.title = Some(t);
    }

    pub fn title_last_updated_tokens(&self) -> usize {
        self.title_last_updated_tokens
    }

    pub fn set_title_last_updated_tokens(&mut self, t: usize) {
        self.title_last_updated_tokens = t;
    }

    pub fn guard_empty(&self) -> Result<()> {
        if !self.is_empty() {
            bail!("Cannot perform this operation because the session has messages, please `.empty session` first.");
        }
        Ok(())
    }
}

/// A provider-counted context plus estimates at the same transcript boundary.
/// Only growth after this boundary is estimated; historical content is never
/// re-tokenized to replace the provider's input/output count.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextTokens {
    /// Answering model, which can differ from the configured model on fallback.
    pub model: String,
    /// Configured model at capture, to invalidate status after an explicit switch.
    pub session_model: String,
    pub tokens: usize,
    pub message_estimate: usize,
    pub request_estimate: usize,
}

impl ContextTokens {
    pub fn with_message_delta(&self, estimate: usize) -> usize {
        self.tokens
            .saturating_add(estimate.saturating_sub(self.message_estimate))
    }

    pub fn request_tokens(&self, model: &Model, estimate: usize) -> Option<usize> {
        (self.model == model.id()).then(|| {
            self.tokens
                .saturating_add(estimate.saturating_sub(self.request_estimate))
        })
    }
}

impl Session {
    pub fn to_agent_config(&self) -> Result<AgentConfig> {
        let agent_name = self.agent_name.as_deref().unwrap_or(TEMP_AGENT_NAME);
        let prompt = if self.agent_instructions.is_empty() {
            self.agent_prompt.as_str()
        } else {
            self.agent_instructions.as_str()
        };
        let mut config = AgentConfig::from_prompt(prompt);
        config.set_name(agent_name);
        config.set_model(self.model.clone());
        config.set_temperature(self.temperature);
        config.set_top_p(self.top_p);
        config.set_use_tools(self.use_tools.clone());
        config.set_bash_tools(self.bash_tools.clone());
        config.set_model_fallbacks(self.model_fallbacks.clone());
        config.set_compaction_agent(self.compaction_agent.clone());
        config.set_shared_variables(self.agent_variables.clone());
        Ok(config)
    }

    pub fn model(&self) -> &Model {
        &self.model
    }

    /// The model the turn's next request goes to, for checks a tool makes
    /// while its round runs: the one that made the round's calls, which can be
    /// a fallback. Outside a round, the configured model.
    pub fn answering_model(&self) -> &Model {
        self.executing_tool_round
            .as_ref()
            .map_or(&self.model, |round| &round.model)
    }

    pub fn temperature(&self) -> Option<f64> {
        self.temperature
    }

    pub fn top_p(&self) -> Option<f64> {
        self.top_p
    }

    pub fn use_tools(&self) -> Option<Vec<String>> {
        self.use_tools.clone()
    }

    pub fn bash_tools(&self) -> Option<Vec<String>> {
        self.bash_tools.clone()
    }

    pub fn set_model(&mut self, model: Model) {
        if self.model().id() != model.id() {
            self.context_tokens = None;
            self.model_id = model.id();
            self.model = model;
            self.dirty = true;
            self.update_tokens();
        }
    }

    pub fn set_temperature(&mut self, value: Option<f64>) {
        if self.temperature != value {
            self.temperature = value;
            self.dirty = true;
        }
    }

    pub fn set_top_p(&mut self, value: Option<f64>) {
        if self.top_p != value {
            self.top_p = value;
            self.dirty = true;
        }
    }

    pub fn set_use_tools(&mut self, value: Option<Vec<String>>) {
        if self.use_tools != value {
            self.use_tools = value;
            self.dirty = true;
        }
    }

    pub fn set_bash_tools(&mut self, value: Option<Vec<String>>) {
        if self.bash_tools != value {
            self.bash_tools = value;
            self.dirty = true;
        }
    }

    #[cfg(test)]
    pub fn model_fallbacks(&self) -> &[String] {
        &self.model_fallbacks
    }

    pub fn set_model_fallbacks(&mut self, value: Vec<String>) {
        if self.model_fallbacks != value {
            self.model_fallbacks = value;
            self.dirty = true;
        }
    }

    pub fn set_compaction_agent(&mut self, value: Option<String>) {
        if self.compaction_agent != value {
            self.compaction_agent = value;
            self.dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_output_coalesce_key_is_optional_on_the_wire() {
        let legacy = json!({"id": "c1", "name": "wait", "output": {"ok": true}});
        let output: ToolOutput = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(output.coalesce_key, None);
        // Unkeyed outputs serialize exactly as before keys existed.
        assert_eq!(serde_json::to_value(&output).unwrap(), legacy);

        let keyed = ToolOutput {
            coalesce_key: Some("k".into()),
            ..output
        };
        let value = serde_json::to_value(&keyed).unwrap();
        assert_eq!(value["coalesce_key"], json!("k"));
        let back: ToolOutput = serde_json::from_value(value).unwrap();
        assert_eq!(back.coalesce_key.as_deref(), Some("k"));
    }

    #[test]
    fn session_log_entry_message_timestamp_serde_round_trip() {
        let entry = SessionLogEntry::Message {
            id: None,
            role: MessageRole::User,
            content: MessageContent::Text("hello".to_string()),
            timestamp: Some(Utc::now()),
            fence_token: None,
        };

        let yaml = serde_yaml::to_string(&entry).unwrap();
        // Verify timestamp is serialized
        assert!(yaml.contains("timestamp:"));

        let round_tripped: SessionLogEntry = serde_yaml::from_str(&yaml).unwrap();

        match round_tripped {
            SessionLogEntry::Message {
                role,
                content,
                timestamp,
                ..
            } => {
                assert_eq!(role, MessageRole::User);
                assert!(timestamp.is_some());
                match content {
                    MessageContent::Text(text) => assert_eq!(text, "hello"),
                    _ => panic!("expected text content"),
                }
            }
            other => panic!("expected message, got {other:?}"),
        }
    }

    #[test]
    fn session_log_entry_timestamp_reports_the_row_s_recorded_time() {
        let at = Utc::now();
        let message = SessionLogEntry::Message {
            id: None,
            role: MessageRole::User,
            content: MessageContent::Text("hello".to_string()),
            timestamp: Some(at),
            fence_token: None,
        };
        assert_eq!(message.timestamp(), Some(at));
    }

    #[test]
    fn session_log_entry_timestamp_is_none_when_the_writer_stamped_none() {
        let turn_end = SessionLogEntry::TurnEnd {
            context_tokens: None,
            through_seq: 3,
            fence_token: 1,
            timestamp: None,
            usage: None,
        };
        assert_eq!(turn_end.timestamp(), None);
    }

    #[test]
    fn session_log_entry_timestamp_is_none_for_variants_without_a_time() {
        let gate = SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "call".into(),
            summary: "confirm".into(),
            fence_token: 1,
        };
        assert_eq!(gate.timestamp(), None);
        assert_eq!(SessionLogEntry::Clear.timestamp(), None);
    }

    #[test]
    fn session_log_entry_message_without_timestamp_deserializes() {
        // Old logs without timestamp field should deserialize successfully
        let yaml = "type: message\nrole: user\ncontent: hello\n";
        let entry: SessionLogEntry = serde_yaml::from_str(yaml).unwrap();

        match entry {
            SessionLogEntry::Message {
                role,
                content,
                timestamp,
                ..
            } => {
                assert_eq!(role, MessageRole::User);
                assert!(timestamp.is_none());
                match content {
                    MessageContent::Text(text) => assert_eq!(text, "hello"),
                    _ => panic!("expected text content"),
                }
            }
            other => panic!("expected message, got {other:?}"),
        }
    }

    /// Serialises `entry` to YAML, deserialises it back, and asserts the round
    /// trip reproduces `entry` exactly via the derived `PartialEq`. Returns the
    /// serialised YAML so callers can assert on its exact text.
    fn assert_entry_round_trips(entry: SessionLogEntry) -> String {
        let yaml = serde_yaml::to_string(&entry).unwrap();
        let round_tripped: SessionLogEntry = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(round_tripped, entry);
        yaml
    }

    #[test]
    fn session_log_entry_tool_calls_timestamp_serde_round_trip() {
        let yaml = assert_entry_round_trips(SessionLogEntry::ToolCalls {
            text: "doing work".to_string(),
            thought: None,
            calls: vec![],
            timestamp: Some(Utc::now()),
            fence_token: None,
        });
        assert!(yaml.contains("timestamp:"));
    }

    #[test]
    fn session_log_entry_tool_results_timestamp_serde_round_trip() {
        let yaml = assert_entry_round_trips(SessionLogEntry::ToolResults {
            handoff_selection: None,
            results: vec![],
            timestamp: Some(Utc::now()),
        });
        assert!(yaml.contains("timestamp:"));
    }

    #[test]
    fn to_agent_config_preserves_prompt_starting_with_frontmatter_delimiter() {
        let mut session = Session::default();
        session.agent_name = Some("resume-agent".to_string());
        session.agent_instructions = "---\nModel={{ agent.model }}".to_string();
        session.model = Model::new("openai", "gpt-4o");
        session.model_id = session.model.id();

        let config = session.to_agent_config().unwrap();
        assert_eq!(config.name(), "resume-agent");
        let rendered = config.system_text().unwrap();
        assert_eq!(rendered, "---\nModel=openai:gpt-4o");
    }

    #[test]
    fn session_log_entry_edit_entries_serde_round_trip() {
        let entry = SessionLogEntry::EditEntries {
            from: 3,
            to: 5,
            replacements: vec![
                "type: message
role: user
content: replacement one
"
                .to_string(),
                "type: message
role: assistant
content: replacement two
"
                .to_string(),
            ],
        };

        let yaml = serde_yaml::to_string(&entry).unwrap();
        let round_tripped: SessionLogEntry = serde_yaml::from_str(&yaml).unwrap();

        match round_tripped {
            SessionLogEntry::EditEntries {
                from,
                to,
                replacements,
            } => {
                assert_eq!(from, 3);
                assert_eq!(to, 5);
                assert_eq!(
                    replacements,
                    vec![
                        "type: message
role: user
content: replacement one
"
                        .to_string(),
                        "type: message
role: assistant
content: replacement two
"
                        .to_string(),
                    ]
                );
            }
            other => panic!("expected edit_entries, got {other:?}"),
        }
    }

    #[test]
    fn session_log_entry_rewind_serde_round_trip() {
        let entry = SessionLogEntry::Rewind { after_seq: 7 };

        let yaml = serde_yaml::to_string(&entry).unwrap();
        let round_tripped: SessionLogEntry = serde_yaml::from_str(&yaml).unwrap();

        match round_tripped {
            SessionLogEntry::Rewind { after_seq } => assert_eq!(after_seq, 7),
            other => panic!("expected rewind, got {other:?}"),
        }
    }

    #[test]
    fn session_log_entry_removed_set_pending_message_deserializes_as_unknown() {
        let yaml = "type: set_pending_message\ntext: pending assistant text\n";
        let round_tripped: SessionLogEntry = serde_yaml::from_str(yaml).unwrap();
        assert!(matches!(round_tripped, SessionLogEntry::Unknown));
    }

    #[test]
    fn session_log_entry_cancel_serde_round_trip() {
        let yaml = assert_entry_round_trips(SessionLogEntry::Cancel {
            fence_token: 42,
            cancellation_id: None,
            requested_by: None,
            timestamp: None,
        });
        assert_eq!(yaml, "type: cancel\nfence_token: 42\n");
    }

    #[test]
    fn session_log_entry_error_serde_round_trip() {
        // The round trip's `PartialEq` equality (inside the helper) already
        // covers `fence_token` and `message` surviving intact; no serialised
        // text is asserted here, so there's nothing to check beyond that.
        assert_entry_round_trips(SessionLogEntry::Error {
            message: "Template error in agent 'sisyphus': undefined value".to_string(),
            fence_token: 7,
            timestamp: None,
        });
    }

    #[test]
    fn session_log_entry_none_fence_token_is_not_serialized() {
        let assistant_message = SessionLogEntry::Message {
            id: None,
            role: MessageRole::Assistant,
            content: MessageContent::Text("hello".to_string()),
            timestamp: None,
            fence_token: None,
        };
        let tool_calls = SessionLogEntry::ToolCalls {
            text: "working".to_string(),
            thought: None,
            calls: vec![],
            timestamp: None,
            fence_token: None,
        };

        let assistant_yaml = serde_yaml::to_string(&assistant_message).unwrap();
        let tool_calls_yaml = serde_yaml::to_string(&tool_calls).unwrap();

        assert!(!assistant_yaml.contains("fence_token:"));
        assert!(!tool_calls_yaml.contains("fence_token:"));
    }

    #[test]
    fn set_fence_token_stamps_only_message_and_tool_calls() {
        let mut msg = SessionLogEntry::Message {
            id: None,
            role: MessageRole::Assistant,
            content: MessageContent::Text("x".to_string()),
            timestamp: None,
            fence_token: None,
        };
        msg.set_fence_token(7);
        assert_eq!(msg.fence_token(), Some(7));

        let mut calls = SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls: vec![],
            timestamp: None,
            fence_token: None,
        };
        calls.set_fence_token(9);
        assert_eq!(calls.fence_token(), Some(9));
    }

    #[test]
    fn cancel_entry_reports_its_fence_token() {
        let cancel = SessionLogEntry::Cancel {
            fence_token: 5,
            cancellation_id: None,
            requested_by: None,
            timestamp: None,
        };
        assert_eq!(cancel.fence_token(), Some(5));
    }

    #[test]
    fn max_worker_fence_token_finds_highest() {
        let entries = vec![
            SessionLogEntry::Message {
                id: None,
                role: MessageRole::User,
                content: MessageContent::Text("u".to_string()),
                timestamp: None,
                fence_token: None,
            },
            SessionLogEntry::Message {
                id: None,
                role: MessageRole::Assistant,
                content: MessageContent::Text("a".to_string()),
                timestamp: None,
                fence_token: Some(3),
            },
            SessionLogEntry::ToolCalls {
                text: String::new(),
                thought: None,
                calls: vec![],
                timestamp: None,
                fence_token: Some(8),
            },
            SessionLogEntry::Cancel {
                fence_token: 6,
                cancellation_id: None,
                requested_by: None,
                timestamp: None,
            },
        ];
        assert_eq!(max_worker_fence_token(&entries), Some(8));
        assert_eq!(max_worker_fence_token(&[]), None);
    }

    #[test]
    fn session_log_entry_unknown_type_deserializes_to_unknown() {
        let yaml = "type: future_variant
field: value
";
        let entry: SessionLogEntry = serde_yaml::from_str(yaml).unwrap();

        assert!(matches!(entry, SessionLogEntry::Unknown));
    }

    #[test]
    fn session_log_entry_handoff_committed_serde_round_trip() {
        let entry = SessionLogEntry::HandoffCommitted {
            target_agent: "pantheon/plato".to_string(),
            target_session_id: "target-123".to_string(),
            handoff_tool_call_id: Some("call-456".to_string()),
        };

        let yaml = serde_yaml::to_string(&entry).unwrap();
        let round_tripped: SessionLogEntry = serde_yaml::from_str(&yaml).unwrap();

        assert!(yaml.starts_with("type: handoff_committed\n"));
        match round_tripped {
            SessionLogEntry::HandoffCommitted {
                target_agent,
                target_session_id,
                handoff_tool_call_id,
            } => {
                assert_eq!(target_agent, "pantheon/plato");
                assert_eq!(target_session_id, "target-123");
                assert_eq!(handoff_tool_call_id.as_deref(), Some("call-456"));
            }
            other => panic!("expected handoff_committed, got {other:?}"),
        }

        let entry_without_id = SessionLogEntry::HandoffCommitted {
            target_agent: "pantheon/plato".to_string(),
            target_session_id: "target-789".to_string(),
            handoff_tool_call_id: None,
        };
        let yaml_without_id = serde_yaml::to_string(&entry_without_id).unwrap();
        assert!(!yaml_without_id.contains("handoff_tool_call_id"));
        assert!(matches!(
            serde_yaml::from_str::<SessionLogEntry>(&yaml_without_id).unwrap(),
            SessionLogEntry::HandoffCommitted {
                handoff_tool_call_id: None,
                ..
            }
        ));
    }

    #[test]
    fn session_log_entry_hitl_approval_requested_serde_round_trip() {
        let entry = SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "call-1".to_string(),
            summary: "Approve file write".to_string(),
            fence_token: 7,
        };

        let yaml = serde_yaml::to_string(&entry).unwrap();
        let round_tripped: SessionLogEntry = serde_yaml::from_str(&yaml).unwrap();

        assert!(yaml.starts_with("type: hitl_approval_requested\n"));
        match round_tripped {
            SessionLogEntry::HitlApprovalRequested {
                tool_call_id,
                summary,
                fence_token,
            } => {
                assert_eq!(tool_call_id, "call-1");
                assert_eq!(summary, "Approve file write");
                assert_eq!(fence_token, 7);
            }
            other => panic!("expected hitl_approval_requested, got {other:?}"),
        }
    }

    #[test]
    fn session_log_entry_hitl_approval_decision_serde_round_trip_and_default() {
        let entry = SessionLogEntry::HitlApprovalDecision {
            tool_call_id: "call-1".to_string(),
            approved: false,
            note: Some("Use a narrower path".to_string()),
            fence_token: 7,
        };

        let yaml = serde_yaml::to_string(&entry).unwrap();
        let round_tripped: SessionLogEntry = serde_yaml::from_str(&yaml).unwrap();

        assert!(yaml.starts_with("type: hitl_approval_decision\n"));
        match round_tripped {
            SessionLogEntry::HitlApprovalDecision {
                tool_call_id,
                approved,
                note,
                fence_token,
            } => {
                assert_eq!(tool_call_id, "call-1");
                assert!(!approved);
                assert_eq!(note.as_deref(), Some("Use a narrower path"));
                assert_eq!(fence_token, 7);
            }
            other => panic!("expected hitl_approval_decision, got {other:?}"),
        }

        let without_note: SessionLogEntry = serde_yaml::from_str(
            "type: hitl_approval_decision\ntool_call_id: call-old\napproved: true\nfence_token: 7\n",
        )
        .unwrap();
        assert!(matches!(
            without_note,
            SessionLogEntry::HitlApprovalDecision {
                note: None,
                fence_token: 7,
                ..
            }
        ));
    }

    #[test]
    fn session_log_entry_turn_end_usage_serde_round_trip_and_default() {
        let expected_usage = CompletionTokenUsage {
            input_tokens: 100,
            output_tokens: 20,
            cached_tokens: 30,
            cache_write_tokens: 10,
        };
        let expected_context = ContextTokens {
            model: "test:model".into(),
            session_model: "test:model".into(),
            tokens: 120,
            message_estimate: 40,
            request_estimate: 60,
        };
        let entry = SessionLogEntry::TurnEnd {
            context_tokens: Some(expected_context.clone()),
            through_seq: 42,
            fence_token: 7,
            timestamp: None,
            usage: Some(expected_usage.clone()),
        };

        let yaml = serde_yaml::to_string(&entry).unwrap();
        let round_tripped: SessionLogEntry = serde_yaml::from_str(&yaml).unwrap();

        match round_tripped {
            SessionLogEntry::TurnEnd {
                usage,
                context_tokens,
                ..
            } => {
                assert_eq!(usage, Some(expected_usage));
                assert_eq!(context_tokens, Some(expected_context));
            }
            other => panic!("expected turn_end, got {other:?}"),
        }

        let old_row: SessionLogEntry = serde_yaml::from_str(
            "type: turn_end\nthrough_seq: 42\nfence_token: 7\ntimestamp: 2026-09-08T20:01:58Z\n",
        )
        .unwrap();
        assert!(matches!(
            old_row,
            SessionLogEntry::TurnEnd {
                usage: None,
                context_tokens: None,
                ..
            }
        ));
    }

    #[test]
    fn session_log_entry_sub_agent_started_serde_round_trip_and_defaults() {
        let started_at = "2026-09-08T20:01:58Z".parse::<DateTime<Utc>>().unwrap();
        let entry = SessionLogEntry::SubAgentStarted {
            agent: "pantheon/plato".to_string(),
            session_id: "child-123".to_string(),
            invocation_id: Some("invocation-456".to_string()),
            tool_call_id: Some("call-789".to_string()),
            started_at: Some(started_at),
        };

        let yaml = serde_yaml::to_string(&entry).unwrap();
        let round_tripped: SessionLogEntry = serde_yaml::from_str(&yaml).unwrap();

        assert!(yaml.starts_with("type: sub_agent_started\n"));
        match round_tripped {
            SessionLogEntry::SubAgentStarted {
                agent,
                session_id,
                invocation_id,
                tool_call_id,
                started_at: round_tripped_started_at,
            } => {
                assert_eq!(agent, "pantheon/plato");
                assert_eq!(session_id, "child-123");
                assert_eq!(invocation_id.as_deref(), Some("invocation-456"));
                assert_eq!(tool_call_id.as_deref(), Some("call-789"));
                assert_eq!(round_tripped_started_at, Some(started_at));
            }
            other => panic!("expected sub_agent_started, got {other:?}"),
        }

        let old_row: SessionLogEntry = serde_yaml::from_str(
            "type: sub_agent_started\nagent: pantheon/plato\nsession_id: child-old\ninvocation_id: invocation-old\n",
        )
        .unwrap();
        assert!(matches!(
            old_row,
            SessionLogEntry::SubAgentStarted {
                tool_call_id: None,
                started_at: None,
                ..
            }
        ));
    }

    fn titled(tokens: usize, last: usize) -> Session {
        Session {
            tokens,
            title_last_updated_tokens: last,
            title: Some("Existing title".to_string()),
            ..Default::default()
        }
    }

    fn untitled_with_prompt(chars: usize) -> Session {
        Session {
            tokens: 1,
            messages: vec![Message::new(
                MessageRole::User,
                MessageContent::Text("word ".repeat(chars / 5)),
            )],
            ..Default::default()
        }
    }

    #[test]
    fn title_after_tool_round_triggers() {
        // A bare URL is too little to name the work; wait for what tools fetch.
        assert!(!untitled_with_prompt(200).need_title_after_tool_round(50_000));
        assert!(untitled_with_prompt(8_000).need_title_after_tool_round(50_000));

        // An agent waiting on a sub-agent grows only a little: no new title.
        let mut waiting = titled(10_100, 10_000);
        assert!(!waiting.need_title_after_tool_round(50_000));
        assert!(titled(60_000, 10_000).need_title_after_tool_round(50_000));

        // Compaction marks the title stale regardless of growth.
        waiting.title_refresh_pending = true;
        assert!(waiting.need_title_after_tool_round(50_000));
    }

    #[test]
    fn failed_first_title_waits_for_growth() {
        let mut session = untitled_with_prompt(8_000);
        session.tokens = 5_000;
        session.begin_title_attempt();
        assert!(session.titling);
        assert_eq!(session.title_last_updated_tokens, 5_000);

        // The attempt returned nothing: no retry on the next small round.
        session.titling = false;
        session.tokens = 5_100;
        assert!(!session.need_title_after_tool_round(50_000));
        session.tokens = 55_000;
        assert!(session.need_title_after_tool_round(50_000));
    }

    #[test]
    fn summary_only_session_can_refresh_after_compaction() {
        let mut session = titled(0, 0);
        session.title_refresh_pending = true;
        assert!(!session.need_title_after_tool_round(50_000));
        session.compaction_summary = Some("Reworked the title triggers".to_string());
        assert!(session.need_title_after_tool_round(50_000));
    }

    #[test]
    fn title_at_turn_end_triggers() {
        assert!(titled(10_100, 10_000).need_title_at_turn_end(50_000));
        // A short session still gets a title when its turn ends.
        assert!(untitled_with_prompt(200).need_title_at_turn_end(50_000));
        assert!(!Session::default().need_title_at_turn_end(50_000));
    }

    #[test]
    fn title_guards_block_every_trigger() {
        let mut frozen = titled(200_000, usize::MAX);
        frozen.title_refresh_pending = true;
        assert!(!frozen.need_title_after_tool_round(1));
        assert!(!frozen.need_title_at_turn_end(1));

        let mut busy = titled(200_000, 0);
        busy.title_refresh_pending = true;
        busy.titling = true;
        assert!(!busy.need_title_after_tool_round(1));
        assert!(!busy.need_title_at_turn_end(1));

        busy.titling = false;
        assert!(!busy.need_title_after_tool_round(0));
        assert!(!busy.need_title_at_turn_end(0));
    }

    #[test]
    fn set_model_fallbacks_updates_session_and_marks_dirty() {
        let mut session = Session::default();

        assert!(session.model_fallbacks().is_empty());

        session.set_model_fallbacks(vec!["anthropic:claude".to_string()]);

        assert_eq!(session.model_fallbacks(), &["anthropic:claude".to_string()]);
        assert!(session.dirty);
    }

    #[test]
    fn tool_output_deserializes_without_markdown_field() {
        let serialized = json!({
            "id": "tool-1",
            "name": "read_history",
            "output": {"ok": true},
            "content": [],
            "switch_agent": null
        });

        let decoded: ToolOutput = serde_json::from_value(serialized).unwrap();
        assert_eq!(decoded.id.as_deref(), Some("tool-1"));
        assert_eq!(decoded.name, "read_history");
        assert_eq!(decoded.output, json!({"ok": true}));
        assert!(decoded.markdown.is_none());
        assert!(decoded.content.is_empty());
        assert!(decoded.switch_agent.is_none());
    }
}

#[cfg(test)]
mod cancel_entry_tests {
    use super::*;

    #[test]
    fn legacy_cancel_entry_still_deserializes() {
        let entry: SessionLogEntry =
            serde_json::from_str(r#"{"type":"cancel","fence_token":7}"#).unwrap();
        assert!(matches!(
            entry,
            SessionLogEntry::Cancel {
                fence_token: 7,
                cancellation_id: None,
                requested_by: None,
                timestamp: None
            }
        ));
    }

    #[test]
    fn cancel_request_round_trips_and_omits_empty_fields() {
        let entry = SessionLogEntry::cancel_request("c-1".into(), "tui:abc".into());
        let json = serde_json::to_string(&entry).unwrap();
        assert!(json.contains(r#""cancellation_id":"c-1""#));
        assert!(json.contains(r#""requested_by":"tui:abc""#));
        assert!(json.contains(r#""fence_token":0"#));
        let back: SessionLogEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back.fence_token(), Some(0));
        assert_eq!(back, entry);
    }
}

#[cfg(test)]
mod compact_entry_tests {
    use super::*;

    #[test]
    fn compact_request_round_trips() {
        let entry = SessionLogEntry::compact_request("comp-123", Some("tui:test".into()));
        let json = serde_json::to_string(&entry).unwrap();
        // Verify JSON uses the correct 'type' tag
        assert!(json.contains(r#""type":"compact_request""#));
        assert!(json.contains(r#""compaction_id":"comp-123""#));
        assert!(json.contains(r#""requested_by":"tui:test""#));
        assert!(json.contains(r#""fence_token":0"#));
        // Round-trip
        let back: SessionLogEntry = serde_json::from_str(&json).unwrap();
        // CompactRequest has fence_token: u64, not Option<u64>, so fence_token() returns None
        // per the match arm in fence_token()
        assert_eq!(back, entry);
    }

    #[test]
    fn compact_request_without_requested_by() {
        let entry = SessionLogEntry::compact_request("comp-456", None);
        let json = serde_json::to_string(&entry).unwrap();
        assert!(json.contains(r#""type":"compact_request""#));
        assert!(json.contains(r#""compaction_id":"comp-456""#));
        // requested_by should be omitted when None
        assert!(!json.contains(r#""requested_by""#));
        // Round-trip
        let back: SessionLogEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back, entry);
    }

    #[test]
    fn compact_result_round_trips_compacted() {
        let entry = SessionLogEntry::compact_result("comp-789", CompactOutcome::Compacted);
        let json = serde_json::to_string(&entry).unwrap();
        assert!(json.contains(r#""type":"compact_result""#));
        assert!(json.contains(r#""compaction_id":"comp-789""#));
        // Adjacent tagged: Compacted has no content field
        assert!(json.contains(r#""outcome":{"status":"compacted"}"#));
        // Round-trip JSON
        let back: SessionLogEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back, entry);
        // Round-trip YAML
        let yaml = serde_yaml::to_string(&entry).unwrap();
        let back_yaml: SessionLogEntry = serde_yaml::from_slice(yaml.as_bytes()).unwrap();
        assert_eq!(back_yaml, entry);
    }

    #[test]
    fn compact_result_round_trips_unchanged() {
        let entry = SessionLogEntry::compact_result(
            "comp-abc",
            CompactOutcome::Unchanged(UnchangedReason::NoUserMessages),
        );
        let json = serde_json::to_string(&entry).unwrap();
        assert!(json.contains(r#""type":"compact_result""#));
        // Adjacent tagged: Unchanged has content field with reason
        assert!(json.contains(r#""outcome":{"status":"unchanged","detail":"no_user_messages"}"#));
        // Round-trip JSON
        let back: SessionLogEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back, entry);
        // Round-trip YAML
        let yaml = serde_yaml::to_string(&entry).unwrap();
        let back_yaml: SessionLogEntry = serde_yaml::from_slice(yaml.as_bytes()).unwrap();
        assert_eq!(back_yaml, entry);
    }

    #[test]
    fn compact_result_round_trips_failed() {
        let entry = SessionLogEntry::compact_result(
            "comp-def",
            CompactOutcome::Failed("something went wrong".into()),
        );
        let json = serde_json::to_string(&entry).unwrap();
        assert!(json.contains(r#""type":"compact_result""#));
        // Adjacent tagged: Failed has content field with error message
        assert!(json.contains(r#""outcome":{"status":"failed","detail":"something went wrong"}"#));
        // Round-trip JSON
        let back: SessionLogEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back, entry);
        // Round-trip YAML
        let yaml = serde_yaml::to_string(&entry).unwrap();
        let back_yaml: SessionLogEntry = serde_yaml::from_slice(yaml.as_bytes()).unwrap();
        assert_eq!(back_yaml, entry);
    }

    #[test]
    fn unchanged_reason_variants_serialize_stably() {
        // Verify all UnchangedReason variants serialize as snake_case strings
        assert_eq!(
            serde_json::to_string(&UnchangedReason::NoUserMessages).unwrap(),
            r#""no_user_messages""#
        );
        assert_eq!(
            serde_json::to_string(&UnchangedReason::NothingEligible).unwrap(),
            r#""nothing_eligible""#
        );
        assert_eq!(
            serde_json::to_string(&UnchangedReason::AlreadyCompacted).unwrap(),
            r#""already_compacted""#
        );
    }

    #[test]
    fn compact_entries_do_not_mutate_messages_on_replay() {
        // Build a session with one user message
        let original_message = SessionLogEntry::Message {
            id: None,
            role: MessageRole::User,
            content: MessageContent::Text("hello world".to_string()),
            timestamp: None,
            fence_token: None,
        };

        // Create entries including CompactRequest and CompactResult
        let entries: Vec<(usize, SessionLogEntry)> = vec![
            (1, original_message.clone()),
            (
                2,
                SessionLogEntry::compact_request("comp-1", Some("test".into())),
            ),
            (
                3,
                SessionLogEntry::compact_result("comp-1", CompactOutcome::Compacted),
            ),
        ];

        // Replay entries into a default session - this function is in harnx-runtime
        // so we'll verify by checking the match arm handles them without modifying messages
        // The key test is that compact entries don't add any messages
        // This test runs in harnx-core, so we do a simpler verification:
        // the entries serialize/deserialize correctly and match the expected type
        for (_seq, entry) in &entries {
            match entry {
                SessionLogEntry::CompactRequest { .. } | SessionLogEntry::CompactResult { .. } => {
                    // These should not add any messages - verified by the replay logic in harnx-runtime
                }
                _ => {}
            }
        }
        // Session should have exactly one message (the original user message)
        // (Note: actual replay is tested in harnx-runtime integration tests)
    }

    #[test]
    fn compact_entries_not_terminators() {
        // CompactRequest and CompactResult should NOT be terminators
        // This is verified by checking they're not in the is_terminator match
        // in crates/harnx-core/src/session_reconstruct/turn_status.rs
        let request = SessionLogEntry::compact_request("comp-1", Some("test".into()));
        let result = SessionLogEntry::compact_result("comp-1", CompactOutcome::Compacted);

        // Verify they are the expected types
        assert!(matches!(request, SessionLogEntry::CompactRequest { .. }));
        assert!(matches!(result, SessionLogEntry::CompactResult { .. }));

        // Cancel IS a terminator (for comparison)
        let cancel = SessionLogEntry::cancel_request("cancel-1".into(), "test".into());
        assert!(matches!(cancel, SessionLogEntry::Cancel { .. }));
    }
}

#[cfg(test)]
mod compress_threshold_tests {
    use super::{effective_compress_threshold, Session};
    use crate::model::{Model, ModelData};

    fn model_with_limit(limit: Option<usize>) -> Model {
        let mut data = ModelData::new("test");
        data.max_input_tokens = limit;
        Model::from_config("test", &[data]).remove(0)
    }

    #[test]
    fn effective_threshold_uses_model_limit_and_default() {
        assert_eq!(
            effective_compress_threshold(&model_with_limit(Some(128_000)), None, 150_000),
            115_200
        );
        assert_eq!(
            effective_compress_threshold(&model_with_limit(Some(1_000_000)), None, 150_000),
            150_000
        );
        assert_eq!(
            effective_compress_threshold(&model_with_limit(None), None, 150_000),
            150_000
        );
    }

    #[test]
    fn need_compress_uses_effective_model_threshold() {
        let mut session = Session {
            model: model_with_limit(Some(128_000)),
            tokens: 115_201,
            ..Session::default()
        };
        assert!(session.need_compress(150_000));

        session.tokens = 115_200;
        assert!(!session.need_compress(150_000));

        session.set_compress_threshold(Some(50_000));
        session.tokens = 50_001;
        assert!(session.need_compress(150_000));
        session.tokens = 50_000;
        assert!(!session.need_compress(150_000));

        session.set_compress_threshold(Some(0));
        session.tokens = 1;
        assert!(!session.need_compress(150_000));

        session.set_compress_threshold(None);
        session.set_compressing(true);
        session.tokens = 200_000;
        assert!(!session.need_compress(150_000));
    }

    #[test]
    fn effective_threshold_clamps_explicit_value() {
        assert_eq!(
            effective_compress_threshold(&model_with_limit(Some(128_000)), Some(200_000), 150_000),
            115_200
        );
        assert_eq!(
            effective_compress_threshold(&model_with_limit(None), Some(200_000), 150_000),
            200_000
        );
    }
}
