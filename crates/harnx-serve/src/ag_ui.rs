#![allow(dead_code)]
#[cfg(test)]
use crate::ag_ui_attach::snapshot_event;
use crate::history_projection::split_history_reasoning;
#[cfg(test)]
use crate::transcript_snapshot::history_messages_for_snapshot;
use crate::transcript_snapshot::{HistorySnapshot, SnapshotFeatures};

use std::collections::HashMap;
use std::sync::{atomic::AtomicBool, Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use crate::ag_ui_attach::{initial_attach_frame, keep_alive_frame, session_attach_boundary_frame};
pub use crate::ag_ui_events::frame_event;
pub(crate) use crate::ag_ui_events::frame_terminal_after_lifecycle_closes;
use crate::ag_ui_events::{
    append_event_frames, build_live_event_body, frame_run_finished_event, live_subscription_events,
    session_state_is_active, LiveEventContext,
};
#[cfg(test)]
use crate::ag_ui_events::{frame_guarded_live_event, frame_live_event, FirstRunState};
use crate::ag_ui_lifecycle::LiveStreamGuard;
use crate::ag_ui_sync::{frame_run_boundary_event, pending_user_prompt, wire_message_id};
use crate::ag_ui_usage::UsagePayloadInput;
use crate::interrupt_resume::{parse_resume_params, InterruptResume, InterruptResumeParam};
use crate::session_actor::{
    PromptResult, SessionCommand, SessionHandle, SessionPromptOptions, SessionRegistry,
    SubscribeResult,
};

#[cfg(test)]
use ag_ui_core::event::RunStartedEvent;
use ag_ui_core::{
    event::{
        BaseEvent, CustomEvent, Event, StepFinishedEvent, StepStartedEvent,
        TextMessageContentEvent, TextMessageEndEvent, TextMessageStartEvent, ThinkingEndEvent,
        ThinkingStartEvent, ThinkingTextMessageContentEvent, ThinkingTextMessageEndEvent,
        ThinkingTextMessageStartEvent, ToolCallArgsEvent, ToolCallEndEvent, ToolCallResultEvent,
        ToolCallStartEvent,
    },
    types::{
        context::Context,
        ids::{MessageId, RunId, ThreadId, ToolCallId},
        input::RunAgentInput,
        message::{Message as AgUiMessage, Role},
        tool::Tool,
    },
    JsonValue,
};
use bytes::Bytes;
#[cfg(test)]
use harnx_core::message::Message as HistoryMsg;
use harnx_core::{
    event::{
        AgentEvent, ContentBlock, ModelEvent, NoticeEvent, SessionEvent, ToolEvent, TurnEvent,
        TurnOutcome,
    },
    message::{MessageContent, MessageContentPart, MessageRole},
};
use harnx_runtime::{
    config::{Config, GlobalConfig},
    AgentCallFn,
};
use http::StatusCode;
use tokio::sync::{broadcast, mpsc::UnboundedSender};
#[cfg(test)]
use tokio_stream::wrappers::BroadcastStream;
use uuid::Uuid;

pub(crate) mod actor_calls;
use actor_calls::{attach_for_run, prompt};

#[derive(serde::Deserialize)]
struct RelaxedRunAgentInput<TState = JsonValue> {
    #[serde(rename = "threadId", default)]
    thread_id: Option<String>,
    #[serde(rename = "runId", default)]
    run_id: Option<String>,
    messages: Vec<RelaxedAgUiMessage>,
    #[serde(default)]
    state: TState,
    #[serde(default)]
    tools: Vec<Tool>,
    #[serde(default)]
    context: Vec<Context>,
    #[serde(default)]
    resume: Vec<InterruptResumeParam>,
    #[serde(rename = "forwardedProps", default)]
    forwarded_props: serde_json::Map<String, serde_json::Value>,
    /// Maximum run duration in seconds. Positive values can only shorten
    /// the target agent's configured run limits policy.
    #[serde(
        default,
        deserialize_with = "harnx_core::config_data::deserialize_timeout_override"
    )]
    timeout_secs: Option<u64>,
}

#[derive(serde::Deserialize)]
#[serde(tag = "role", rename_all = "camelCase")]
enum RelaxedAgUiMessage {
    User {
        #[serde(default)]
        id: Option<String>,
        content: String,
    },
    Assistant {
        content: Option<String>,
        name: Option<String>,
    },
    System {
        content: String,
    },
    Developer {
        content: String,
    },
    Tool {
        #[serde(rename = "toolCallId", default)]
        tool_call_id: Option<String>,
        content: String,
    },
    // AG-UI clients (assistant-ui react-ag-ui >= 0.0.63) echo the server's own
    // THINKING_* events back as `role:"reasoning"` messages; the spec also has
    // `activity`. The server only reads client messages for the trailing user
    // prompt (pending_user_prompt), so any unrecognized role is accepted at
    // parse time and dropped in `into_ag_ui` rather than failing the request
    // with 400 "unknown variant" (#2488).
    #[serde(other)]
    Unknown,
}

impl RelaxedAgUiMessage {
    fn into_ag_ui(self) -> Option<AgUiMessage> {
        Some(match self {
            RelaxedAgUiMessage::User { id, content } => AgUiMessage::User {
                // Preserve UUIDs and translate arbitrary assistant-ui IDs to a
                // deterministic UUID at the AG-UI wire boundary. Stable IDs let
                // promptless hydration distinguish an authoritative user message
                // from a newly composed one without constraining Harnx session IDs.
                id: id
                    .as_deref()
                    .map(wire_message_id)
                    .unwrap_or_else(MessageId::random),
                content,
                name: None,
            },
            RelaxedAgUiMessage::Assistant { content, name } => AgUiMessage::Assistant {
                id: MessageId::random(),
                content,
                name,
                tool_calls: None,
            },
            RelaxedAgUiMessage::System { content } => AgUiMessage::System {
                id: MessageId::random(),
                content,
                name: None,
            },
            RelaxedAgUiMessage::Developer { content } => AgUiMessage::Developer {
                id: MessageId::random(),
                content,
                name: None,
            },
            RelaxedAgUiMessage::Tool {
                tool_call_id,
                content,
            } => AgUiMessage::Tool {
                id: MessageId::random(),
                content,
                tool_call_id: tool_call_id
                    .as_deref()
                    .map(|id| {
                        serde_json::from_value(json!(id))
                            .expect("tool call id should deserialize from string")
                    })
                    .unwrap_or_else(ToolCallId::random),
                error: None,
            },
            RelaxedAgUiMessage::Unknown => return None,
        })
    }
}

const THREAD_ID_NAMESPACE: Uuid = Uuid::from_u128(0x9f1f_5b4f_8080_4c1a_9544_1ce1_4b63_1a2f);
const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
#[cfg(test)]
const TEST_SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_millis(50);

pub type AppResponse = crate::AppResponse;
pub(crate) type AgUiEventStream =
    std::pin::Pin<Box<dyn tokio_stream::Stream<Item = Bytes> + Send + Sync + 'static>>;
pub(crate) type SharedLiveStreamGuard = Arc<Mutex<LiveStreamGuard>>;

pub(crate) struct GuardedEventStream {
    pub(crate) stream: AgUiEventStream,
    pub(crate) guard: SharedLiveStreamGuard,
}

impl tokio_stream::Stream for GuardedEventStream {
    type Item = Bytes;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.stream.as_mut().poll_next(cx)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgUiError {
    BadRequest(String),
    NotFound(String),
    /// The agent does not exist, or access rules hide it from the caller.
    /// Same HTTP shape as `NotFound`, plus a stable `error.code` so clients
    /// can classify the refusal without matching the message text (#2955).
    AgentNotFound(String),
    Conflict(String),
    Internal(String),
    /// The session actor stopped or retired before answering; retrying can
    /// reach its replacement.
    Unavailable(String),
}

impl AgUiError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::NotFound(_) | Self::AgentNotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    /// Stable machine-readable discriminator rendered as `error.code`, or
    /// `None` for errors that carry no code.
    pub fn error_code(&self) -> Option<&'static str> {
        match self {
            Self::AgentNotFound(_) => Some(AGENT_NOT_FOUND_ERROR_CODE),
            Self::BadRequest(_)
            | Self::NotFound(_)
            | Self::Conflict(_)
            | Self::Internal(_)
            | Self::Unavailable(_) => None,
        }
    }
}

/// `error.code` for a missing or access-hidden agent. Hidden and unknown
/// agents must keep identical responses, so both share this code.
pub const AGENT_NOT_FOUND_ERROR_CODE: &str = "agent_not_found";

impl std::fmt::Display for AgUiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(msg)
            | Self::NotFound(msg)
            | Self::AgentNotFound(msg)
            | Self::Conflict(msg)
            | Self::Internal(msg)
            | Self::Unavailable(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for AgUiError {}

/// Sink that maps harnx `AgentEvent`s to ag-ui-core `Event`s.
///
/// Run lifecycle events are owned by the session actor. This adapter maps
/// streamed content and nested-agent steps, and records terminal errors for the
/// actor to publish after it closes any open content segments.
pub(crate) enum AgUiEventTx {
    Unbounded(UnboundedSender<Event>),
    Broadcast(broadcast::Sender<Event>),
    Local(crate::local_events::LocalEventSender),
}

impl AgUiEventTx {
    fn send(&self, event: Event) {
        match self {
            Self::Unbounded(tx) => {
                let _ = tx.send(event);
            }
            Self::Local(tx) => {
                let _ = tx.send(event);
            }
            Self::Broadcast(tx) => {
                let _ = tx.send(event);
            }
        }
    }
}

// qual:allow(dry, boilerplate) reason: "Sender variants are lightweight adapters; no derive dependency is needed for three explicit conversions."
impl From<UnboundedSender<Event>> for AgUiEventTx {
    fn from(value: UnboundedSender<Event>) -> Self {
        Self::Unbounded(value)
    }
}

impl From<broadcast::Sender<Event>> for AgUiEventTx {
    fn from(value: broadcast::Sender<Event>) -> Self {
        Self::Broadcast(value)
    }
}

// qual:allow(dry, boilerplate) reason: "Local sender conversion preserves existing generic event sink constructors."
impl From<crate::local_events::LocalEventSender> for AgUiEventTx {
    fn from(value: crate::local_events::LocalEventSender) -> Self {
        Self::Local(value)
    }
}

#[derive(PartialEq, Eq, Hash)]
enum ModelOutputSource {
    Parent,
    SubAgent {
        agent: String,
        session_id: Option<String>,
    },
}

/// Optional fields of a live `tool_summary` CUSTOM event.
struct ToolSummary {
    markdown: Option<String>,
    coalesce_key: Option<String>,
}

#[derive(Default)]
struct ModelOutputState {
    streamed_text: bool,
    streamed_thought: bool,
}

impl ModelOutputState {
    fn fallback_text<'a>(&self, output: &'a str) -> &'a str {
        if self.streamed_text {
            ""
        } else {
            output
        }
    }
}

pub struct AgUiSink {
    tx: AgUiEventTx,
    message_id: MessageId,
    open_text_message_id: Mutex<Option<MessageId>>,
    // Fallback state is per model call and source, not per wire segment.
    // Closing a thinking segment (e.g. on LogSeqAssigned) can precede Final.
    model_output: parking_lot::Mutex<HashMap<ModelOutputSource, ModelOutputState>>,
    history_snapshot: Option<Arc<dyn Fn() -> HistorySnapshot + Send + Sync>>,
    session_context: Option<Arc<dyn Fn() -> Option<UsageContextSnapshot> + Send + Sync>>,
    pending_run_error: Mutex<Option<String>>,
    in_thinking_segment: AtomicBool,
    turn_counter: std::sync::atomic::AtomicUsize,
}

pub use crate::ag_ui_usage::UsageContextSnapshot;

impl AgUiSink {
    pub fn new(tx: UnboundedSender<Event>, message_id: MessageId) -> Self {
        Self::with_snapshot_and_context(tx, message_id, true, None, None)
    }

    pub fn new_broadcast(tx: broadcast::Sender<Event>, message_id: MessageId) -> Self {
        Self::with_snapshot_and_context(tx, message_id, true, None, None)
    }

    /// Uses an unbounded internal channel; the bounded wire queue applies
    /// backpressure without discarding lifecycle events.
    pub(crate) fn new_for_remote_follow(tx: UnboundedSender<Event>, message_id: MessageId) -> Self {
        Self::with_snapshot_and_context(tx, message_id, false, None, None)
    }

    pub(crate) fn new_local_with_context(
        tx: crate::local_events::LocalEventSender,
        message_id: MessageId,
        session_context: Arc<dyn Fn() -> Option<UsageContextSnapshot> + Send + Sync>,
    ) -> Self {
        Self::with_snapshot_and_context(tx, message_id, true, None, Some(session_context))
    }

    #[cfg(test)]
    pub(crate) fn with_snapshot(
        tx: impl Into<AgUiEventTx>,
        message_id: MessageId,
        text_message_started: bool,
        history_snapshot: Option<Arc<dyn Fn() -> Vec<AgUiMessage> + Send + Sync>>,
    ) -> Self {
        let history_snapshot = history_snapshot
            .map(|provider| Arc::new(move || HistorySnapshot::from(provider())) as Arc<_>);
        Self::with_snapshot_and_context(
            tx,
            message_id,
            text_message_started,
            history_snapshot,
            None,
        )
    }

    fn with_snapshot_and_context(
        tx: impl Into<AgUiEventTx>,
        message_id: MessageId,
        text_message_started: bool,
        history_snapshot: Option<Arc<dyn Fn() -> HistorySnapshot + Send + Sync>>,
        session_context: Option<Arc<dyn Fn() -> Option<UsageContextSnapshot> + Send + Sync>>,
    ) -> Self {
        let open_message_id = text_message_started.then_some(message_id.clone());
        Self {
            tx: tx.into(),
            message_id,
            open_text_message_id: Mutex::new(open_message_id),
            model_output: parking_lot::Mutex::default(),
            history_snapshot,
            session_context,
            pending_run_error: Mutex::new(None),
            in_thinking_segment: AtomicBool::new(false),
            turn_counter: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn base_event() -> BaseEvent {
        BaseEvent {
            timestamp: None,
            raw_event: None,
        }
    }

    fn send(&self, event: Event) {
        self.tx.send(event);
    }

    fn tool_call_id(id: String) -> ToolCallId {
        serde_json::from_value(serde_json::Value::String(id))
            .expect("tool call id should deserialize from string")
    }

    fn ensure_text_message_started(&self) -> MessageId {
        let mut open = self.open_text_message_id.lock().expect("open text message");
        if let Some(message_id) = open.as_ref() {
            return message_id.clone();
        }

        let message_id = MessageId::random();
        self.send(Event::TextMessageStart(TextMessageStartEvent {
            base: Self::base_event(),
            message_id: message_id.clone(),
            role: Role::Assistant,
        }));
        *open = Some(message_id.clone());
        message_id
    }

    pub(crate) fn close_text_segment(&self) -> Option<MessageId> {
        let message_id = self
            .open_text_message_id
            .lock()
            .expect("open text message")
            .take()?;

        self.send(Event::TextMessageEnd(TextMessageEndEvent {
            base: Self::base_event(),
            message_id: message_id.clone(),
        }));
        Some(message_id)
    }

    pub(crate) fn has_open_text_segment(&self) -> bool {
        self.open_text_message_id
            .lock()
            .expect("open text message")
            .is_some()
    }

    fn close_thinking_segment(&self) {
        if self
            .in_thinking_segment
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.send(Event::ThinkingTextMessageEnd(ThinkingTextMessageEndEvent {
                base: Self::base_event(),
            }));
            self.send(Event::ThinkingEnd(ThinkingEndEvent {
                base: Self::base_event(),
            }));
        }
    }

    fn emit_text_delta(&self, delta: String) {
        if delta.is_empty() {
            return;
        }
        self.close_thinking_segment();
        let message_id = self.ensure_text_message_started();
        self.send(Event::TextMessageContent(TextMessageContentEvent {
            base: Self::base_event(),
            message_id,
            delta,
        }));
    }

    fn emit_thinking_delta(&self, delta: String) {
        if delta.is_empty() {
            return;
        }
        if !self
            .in_thinking_segment
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            self.send(Event::ThinkingStart(ThinkingStartEvent {
                base: Self::base_event(),
                title: None,
            }));
            self.send(Event::ThinkingTextMessageStart(
                ThinkingTextMessageStartEvent {
                    base: Self::base_event(),
                },
            ));
        }
        self.send(Event::ThinkingTextMessageContent(
            ThinkingTextMessageContentEvent {
                base: Self::base_event(),
                delta,
            },
        ));
    }

    /// Closes out the AG-UI step for a turn that just ended, however it
    /// ended. Shared by `Ended` and `Interrupted`: both stop the turn and,
    /// for a sub-agent, close the `StepStarted` they opened with a matching
    /// `StepFinished` — they differ only in what they emit afterward (a turn
    /// outcome vs. an interruption notice).
    fn finish_turn_step(&self, is_sub_agent: bool) {
        self.close_thinking_segment();
        if is_sub_agent {
            self.send(Event::StepFinished(StepFinishedEvent {
                base: Self::base_event(),
                step_name: self.step_name_for_turn(),
            }));
        }
    }

    fn record_run_error(&self, message: String) {
        *self.pending_run_error.lock().expect("pending run error") = Some(message);
    }

    pub(crate) fn take_run_error(&self) -> Option<String> {
        self.pending_run_error
            .lock()
            .expect("pending run error")
            .take()
    }

    fn emit_custom(&self, name: impl Into<String>, value: serde_json::Value) {
        self.send(Event::Custom(CustomEvent {
            base: Self::base_event(),
            name: name.into(),
            value,
        }));
    }

    fn step_name_for_turn(&self) -> String {
        let turn = self.turn_counter.load(std::sync::atomic::Ordering::SeqCst);
        format!("turn-{turn}")
    }

    fn emit_history_snapshot(&self, snapshot: Option<HistorySnapshot>) {
        for event in snapshot.into_iter().flat_map(HistorySnapshot::live_events) {
            self.send(event);
        }
    }

    pub(crate) fn emit_compacting_completed(
        &self,
        event: SessionEvent,
        snapshot: Option<HistorySnapshot>,
    ) {
        let SessionEvent::CompactingCompleted {
            compaction_id,
            outcome,
        } = event
        else {
            return;
        };
        let mut payload = json!({ "outcome": outcome });
        if let Some(id) = compaction_id {
            payload["compaction_id"] = json!(id);
        }
        if let Some(compaction) = snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.compaction.as_ref())
        {
            compaction.extend_completed(&mut payload);
        }
        self.emit_custom("session_compacting_completed", payload);
        self.emit_history_snapshot(snapshot);
    }

    fn emit_tool_result(&self, tool_call_id: String, content: String) {
        self.close_thinking_segment();
        self.send(Event::ToolCallEnd(ToolCallEndEvent {
            base: Self::base_event(),
            tool_call_id: Self::tool_call_id(tool_call_id.clone()),
        }));
        self.send(Event::ToolCallResult(ToolCallResultEvent {
            base: Self::base_event(),
            message_id: MessageId::random(),
            tool_call_id: Self::tool_call_id(tool_call_id),
            content,
            role: Role::Tool,
        }));
    }

    pub(super) fn session_usage_context(&self) -> Option<UsageContextSnapshot> {
        self.session_context
            .as_ref()
            .and_then(|session_context| session_context())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_tool_update(
        &self,
        id: String,
        markdown: Option<String>,
        status: Option<harnx_core::event::ToolStatus>,
        title: Option<String>,
        kind: Option<harnx_core::event::ToolKind>,
        locations: Option<Vec<harnx_core::event::ToolLocation>>,
        usage: Option<harnx_core::api_types::CompletionTokenUsage>,
    ) {
        let mut payload = json!({
            "tool_call_id": id,
        });
        if let Some(markdown) = markdown {
            payload["markdown"] = json!(markdown);
        }
        if let Some(status) = status {
            payload["status"] = serde_json::to_value(status).expect("status serializes");
        }
        if let Some(title) = title {
            payload["title"] = json!(title);
        }
        if let Some(kind) = kind {
            payload["kind"] = serde_json::to_value(kind).expect("kind serializes");
        }
        if let Some(locations) = locations {
            payload["locations"] = serde_json::to_value(locations).expect("locations serializes");
        }
        if let Some(usage) = usage {
            payload["usage"] = serde_json::to_value(usage).expect("usage serializes");
        }
        self.emit_custom("tool_update", payload);
    }

    /// Project subagent progress into a unified tool_update event.
    ///
    /// This bridges the legacy SubAgentProgress path with the shared tool-call
    /// rendering path introduced in Phase 6 (Issue #2096). Updates key on the
    /// parent's `tool_call_id`, falling back to `invocation_id` for legacy events.
    /// The title incorporates child session title and compact usage, matching ACP projection.
    fn emit_subagent_progress_update(&self, progress: &harnx_core::event::SubAgentProgress) {
        // Build title: agent name + child title (if present) + compact usage
        let mut title_parts = vec![format!("@ {}", progress.agent)];
        if let Some(ref child_title) = progress.title {
            let trimmed = child_title.trim();
            if !trimmed.is_empty() {
                title_parts.push(trimmed.to_string());
            }
        }
        let usage = &progress.usage;
        if usage.input_tokens > 0 || usage.output_tokens > 0 {
            title_parts.push(format!("({}→{})", usage.input_tokens, usage.output_tokens));
        }
        let title = title_parts.join(" — ");

        let status = match progress.status {
            harnx_core::event::SubAgentProgressStatus::Running
            | harnx_core::event::SubAgentProgressStatus::Cancelling
            | harnx_core::event::SubAgentProgressStatus::Unconfirmed
            | harnx_core::event::SubAgentProgressStatus::Done => {
                harnx_core::event::ToolStatus::InProgress
            }
            harnx_core::event::SubAgentProgressStatus::Cancelled
            | harnx_core::event::SubAgentProgressStatus::Failed => {
                harnx_core::event::ToolStatus::Failed
            }
        };

        // Parent transcript id is what clients use to look up tool-call updates.
        let tool_call_id = progress
            .tool_call_id
            .clone()
            .unwrap_or_else(|| progress.invocation_id.clone());
        self.emit_tool_update(
            tool_call_id,
            None, // markdown
            Some(status),
            Some(title),
            None, // kind - subagent tools don't have kind
            None, // locations
            Some(progress.usage.clone()),
        );
    }

    fn emit_tool_event(&self, event: ToolEvent, source: &ModelOutputSource) {
        self.close_thinking_segment();
        match event {
            ToolEvent::Started {
                id,
                name,
                markdown,
                input,
                coalesce_key,
                ..
            } => {
                // A tool round ends its model call without emitting Final.
                self.take_model_output(source);
                self.emit_tool_start(
                    id,
                    name,
                    ToolSummary {
                        markdown,
                        coalesce_key,
                    },
                    input,
                );
            }
            ToolEvent::Completed {
                id,
                output,
                markdown,
            } => {
                let content = markdown.unwrap_or_else(|| {
                    output
                        .as_str()
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| output.to_string())
                });
                self.emit_tool_result(id, content);
            }
            ToolEvent::Failed { id, error } => {
                self.emit_tool_result(id, error);
            }
            ToolEvent::Blocked { id, reason, .. } => {
                self.emit_tool_result(id, reason);
            }
            ToolEvent::Progress { .. } => {}
            ToolEvent::Update {
                id,
                markdown,
                status,
                content: _,
                title,
                kind,
                locations,
                usage,
            } => {
                self.emit_tool_update(id, markdown, status, title, kind, locations, usage);
            }
        }
    }

    fn emit_tool_start(&self, id: String, name: String, summary: ToolSummary, input: JsonValue) {
        self.close_text_segment();
        self.send(Event::ToolCallStart(ToolCallStartEvent {
            base: Self::base_event(),
            tool_call_id: Self::tool_call_id(id.clone()),
            tool_call_name: name,
            parent_message_id: Some(self.message_id.clone()),
        }));
        self.emit_optional_tool_summary(&id, summary);
        self.send(Event::ToolCallArgs(ToolCallArgsEvent {
            base: Self::base_event(),
            tool_call_id: Self::tool_call_id(id),
            delta: input.to_string(),
        }));
    }

    /// `tool_summary` carries the call template's markdown and the call's
    /// coalesce key; either may be absent. Without both, nothing is sent, so
    /// calls with neither keep the traffic they had before keys existed.
    fn emit_optional_tool_summary(&self, id: &str, summary: ToolSummary) {
        if summary.markdown.is_none() && summary.coalesce_key.is_none() {
            return;
        }
        let mut value = json!({ "tool_call_id": id });
        if let Some(markdown) = summary.markdown {
            value["markdown"] = json!(markdown);
        }
        if let Some(coalesce_key) = summary.coalesce_key {
            value["coalesce_key"] = json!(coalesce_key);
        }
        self.emit_custom("tool_summary", value);
    }

    fn content_text(blocks: &[ContentBlock]) -> String {
        blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn emit_model_event(&self, event: ModelEvent, source: ModelOutputSource) {
        match event {
            ModelEvent::MessageChunk { blocks } => {
                self.emit_model_chunk(Self::content_text(&blocks), source, false);
            }
            ModelEvent::ThoughtChunk { blocks } => {
                self.emit_model_chunk(Self::content_text(&blocks), source, true);
            }
            ModelEvent::Final { output, .. } => self.emit_model_final(output, &source),
            ModelEvent::Usage {
                input,
                output,
                cached,
                cache_write,
                session_label,
            } => self.emit_custom(
                "usage",
                self.build_usage_payload(UsagePayloadInput {
                    input,
                    output,
                    cached,
                    cache_write,
                    session_label,
                }),
            ),
            ModelEvent::Error(message) => self.record_model_error(message, &source),
        }
    }

    fn emit_model_chunk(&self, delta: String, source: ModelOutputSource, thinking: bool) {
        let emit = if thinking {
            Self::emit_thinking_delta
        } else {
            Self::emit_text_delta
        };
        self.record_model_chunk(&delta, source, thinking);
        emit(self, delta);
    }

    fn record_model_chunk(&self, delta: &str, source: ModelOutputSource, thinking: bool) {
        if delta.is_empty() {
            return;
        }
        let mut calls = self.model_output.lock();
        let state = calls.entry(source).or_default();
        state.streamed_thought |= thinking;
        state.streamed_text |= !thinking;
    }

    fn take_model_output(&self, source: &ModelOutputSource) -> ModelOutputState {
        self.model_output.lock().remove(source).unwrap_or_default()
    }

    fn emit_model_final(&self, output: String, source: &ModelOutputSource) {
        let streamed = self.take_model_output(source);
        // Thought chunks take precedence even if Final has more reasoning.
        // Final has no offsets to reliably distinguish replay from a suffix.
        self.emit_final_content(streamed.fallback_text(&output), !streamed.streamed_thought);
        self.close_thinking_segment();
    }

    fn emit_final_content(&self, output: &str, include_thoughts: bool) {
        let (answer, thoughts) = split_history_reasoning(output);
        for thought in thoughts.into_iter().filter(|_| include_thoughts) {
            self.emit_thinking_delta(thought.to_owned());
        }
        self.emit_text_delta(answer.to_owned());
    }

    fn record_model_error(&self, message: String, source: &ModelOutputSource) {
        self.take_model_output(source);
        self.close_thinking_segment();
        self.record_parent_run_error(message, source);
    }

    fn record_parent_run_error(&self, message: String, source: &ModelOutputSource) {
        if matches!(source, ModelOutputSource::Parent) {
            self.record_run_error(message);
        }
    }

    fn emit_notice(&self, notice: NoticeEvent) {
        let (level, message) = match notice {
            NoticeEvent::Info(_) => return,
            NoticeEvent::Warning(message) => ("warning", message),
            NoticeEvent::Error(message) => ("error", message),
        };
        self.emit_custom("notice", json!({ "level": level, "message": message }));
    }

    fn emit_turn_event(&self, event: TurnEvent, source: &ModelOutputSource) {
        self.reset_model_output_at_turn_boundary(&event, source);
        let is_sub_agent = !matches!(source, ModelOutputSource::Parent);
        match event {
            TurnEvent::Started if is_sub_agent => {
                let turn = self
                    .turn_counter
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                    + 1;
                self.send(Event::StepStarted(StepStartedEvent {
                    base: Self::base_event(),
                    step_name: format!("turn-{turn}"),
                }));
            }
            TurnEvent::Ended { outcome } => {
                self.finish_turn_step(is_sub_agent);
                self.emit_turn_outcome(outcome);
            }
            TurnEvent::Interrupted { cancellation_id } => {
                self.finish_turn_step(is_sub_agent);
                self.emit_custom(
                    "turn_interrupted",
                    json!({ "cancellation_id": cancellation_id }),
                );
            }
            TurnEvent::RetryAttempt { attempt, reason } => self.emit_custom(
                "turn_retry_attempt",
                json!({ "attempt": attempt, "reason": reason }),
            ),
            TurnEvent::ModelFallback { from, to } => {
                self.emit_custom("turn_model_fallback", json!({ "from": from, "to": to }));
            }
            TurnEvent::HandoffRequested { agent, session_id } => self.emit_custom(
                "turn_handoff_requested",
                json!({ "agent": agent, "session_id": session_id }),
            ),
            TurnEvent::SubAgentProgress(progress) => {
                // Emit both the legacy sub_agent_progress custom event AND the projected
                // tool_update so clients can transition incrementally. The projected
                // update uses the shared tool-call rendering path with title+usage.
                self.emit_custom(
                    "sub_agent_progress",
                    serde_json::to_value(&progress).expect("sub-agent progress should serialize"),
                );
                // Project into unified tool-call update for ACP/IDE parity (Phase 6).
                self.emit_subagent_progress_update(&progress);
            }
            TurnEvent::Started => {}
        }
    }

    fn reset_model_output_at_turn_boundary(&self, event: &TurnEvent, source: &ModelOutputSource) {
        if matches!(
            event,
            TurnEvent::Started
                | TurnEvent::Ended { .. }
                | TurnEvent::Interrupted { .. }
                | TurnEvent::RetryAttempt { .. }
                | TurnEvent::ModelFallback { .. }
        ) {
            self.take_model_output(source);
        }
    }

    fn emit_turn_outcome(&self, outcome: TurnOutcome) {
        let outcome_is_empty = [
            outcome.output.is_empty(),
            outcome.thought.is_none(),
            outcome.handoff.is_none(),
            outcome.usage.input_tokens == 0,
            outcome.usage.output_tokens == 0,
            outcome.usage.cached_tokens == 0,
        ]
        .into_iter()
        .all(std::convert::identity);
        if outcome_is_empty {
            return;
        }
        self.emit_custom(
            "turn_outcome",
            serde_json::to_value(outcome).expect("turn outcome should serialize"),
        );
    }

    // qual:allow(iosp) — Keep session event routing and its wire mappings in one match.
    fn emit_session_event(&self, event: SessionEvent) {
        match event {
            SessionEvent::HandoffCommitted {
                agent,
                session_id,
                handoff_tool_call_id,
                after_seq,
            } => {
                let mut value = json!({ "agent": agent, "session_id": session_id });
                if let Some(tool_call_id) = handoff_tool_call_id {
                    value["handoff_tool_call_id"] = json!(tool_call_id);
                }
                if let Some(after_seq) = after_seq {
                    value["after_seq"] = json!(after_seq);
                }
                self.emit_custom("session_handoff", value);
            }
            SessionEvent::CompactingStarted { compaction_id } => {
                let mut payload = json!({});
                if let Some(id) = compaction_id {
                    payload["compaction_id"] = json!(id);
                }
                self.emit_custom("session_compacting_started", payload);
            }
            event @ SessionEvent::CompactingCompleted { .. } => {
                let snapshot = self.history_snapshot.as_ref().map(|provider| provider());
                self.emit_compacting_completed(event, snapshot);
            }
            SessionEvent::CompactingFailed {
                compaction_id,
                error,
            } => {
                let mut payload = json!({ "error": error });
                if let Some(id) = compaction_id {
                    payload["compaction_id"] = json!(id);
                }
                self.emit_custom("session_compacting_failed", payload);
            }
            SessionEvent::TitleGenerationFailed(error) => {
                self.emit_custom("session_title_generation_failed", json!({ "error": error }));
            }
            SessionEvent::Saved { path } => {
                self.emit_custom("session_saved", json!({ "path": path }));
            }
            SessionEvent::AgentInitializing { agent } => {
                self.emit_custom("session_agent_initializing", json!({ "agent": agent }));
            }
            SessionEvent::ModelChanged { from, to } => {
                self.emit_custom("session_model_changed", json!({ "from": from, "to": to }));
            }
            SessionEvent::RagIndexing { url, index, total } => self.emit_custom(
                "session_rag_indexing",
                json!({ "url": url, "index": index, "total": total }),
            ),
            SessionEvent::TitleUpdated(title) => {
                self.emit_custom("session_title_updated", json!({ "title": title }));
            }
            SessionEvent::Generic { text } => {
                self.close_thinking_segment();
                self.emit_custom("session_generic", json!({ "text": text }));
            }
            SessionEvent::LogSeqAssigned { .. } => self.close_thinking_segment(),
        }
    }
}

impl harnx_core::event::AgentEventSink for AgUiSink {
    fn emit(&self, event: AgentEvent) {
        let (event, source) = match event {
            AgentEvent::SubAgent { source, event } => (
                *event,
                ModelOutputSource::SubAgent {
                    agent: source.agent,
                    session_id: source.session_id,
                },
            ),
            event => (event, ModelOutputSource::Parent),
        };
        match event {
            AgentEvent::Model(event) => self.emit_model_event(event, source),
            AgentEvent::Tool(event) => self.emit_tool_event(event, &source),
            AgentEvent::Turn(event) => self.emit_turn_event(event, &source),
            AgentEvent::Session(SessionEvent::HandoffCommitted { .. })
                if !matches!(source, ModelOutputSource::Parent) => {}
            AgentEvent::Session(event) => self.emit_session_event(event),
            AgentEvent::Notice(notice) => self.emit_notice(notice),
            AgentEvent::Plan { entries } => {
                self.emit_custom(
                    "plan",
                    serde_json::to_value(entries).expect("plan entries should serialize"),
                );
            }
            AgentEvent::Status(status) => {
                self.emit_custom("status", json!({ "text": status.text }));
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewMsg {
    pub role: Role,
    pub content: String,
}

fn initial_attach_frame_with_attachment_metadata(
    snapshot: HistorySnapshot,
    history_warnings: Vec<String>,
    log_entries: Option<&[(u64, harnx_core::session::SessionLogEntry)]>,
    hydrate_history: bool,
    features: SnapshotFeatures,
) -> Option<Bytes> {
    let attachment_events = if hydrate_history {
        log_entries
            .map(|entries| message_attachment_snapshot_events(&snapshot.messages, entries))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    append_event_frames(
        initial_attach_frame(snapshot, history_warnings, hydrate_history, features),
        attachment_events,
    )
}

fn keep_alive_stream(interval: Duration) -> impl tokio_stream::Stream<Item = Bytes> {
    tokio_stream::StreamExt::map(
        tokio_stream::StreamExt::skip(
            tokio_stream::wrappers::IntervalStream::new({
                let mut ticker = tokio::time::interval(interval);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                ticker
            }),
            1,
        ),
        |_| Bytes::from_static(keep_alive_frame().as_bytes()),
    )
}

pub fn parse_run_input(body: &[u8]) -> Result<RunAgentInput<JsonValue, JsonValue>, AgUiError> {
    let value: serde_json::Value = serde_json::from_slice(body)
        .map_err(|err| AgUiError::BadRequest(format!("invalid AG-UI request body: {err}")))?;
    let obj = value
        .as_object()
        .ok_or_else(|| AgUiError::BadRequest("AG-UI body must be a JSON object".to_string()))?;
    let messages_value = obj.get("messages").cloned().ok_or_else(|| {
        AgUiError::BadRequest("AG-UI request must include a messages field".to_string())
    })?;
    let messages: Vec<AgUiMessage> =
        serde_json::from_value::<Vec<RelaxedAgUiMessage>>(messages_value)
            .map_err(|err| AgUiError::BadRequest(format!("invalid AG-UI messages: {err}")))?
            .into_iter()
            .filter_map(RelaxedAgUiMessage::into_ag_ui)
            .collect();

    let mut relaxed_value = value.clone();
    let relaxed_obj = relaxed_value
        .as_object_mut()
        .ok_or_else(|| AgUiError::BadRequest("AG-UI body must be a JSON object".to_string()))?;
    relaxed_obj.insert("messages".to_string(), serde_json::Value::Array(vec![]));
    relaxed_obj
        .entry("state".to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    relaxed_obj
        .entry("tools".to_string())
        .or_insert_with(|| serde_json::Value::Array(vec![]));
    relaxed_obj
        .entry("context".to_string())
        .or_insert_with(|| serde_json::Value::Array(vec![]));
    relaxed_obj
        .entry("forwardedProps".to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));

    let relaxed: RelaxedRunAgentInput<JsonValue> = serde_json::from_value(relaxed_value)
        .map_err(|err| AgUiError::BadRequest(format!("invalid AG-UI request body: {err}")))?;

    Ok(RunAgentInput {
        thread_id: relaxed
            .thread_id
            .as_deref()
            .and_then(|value| Uuid::parse_str(value).ok())
            .map(ThreadId::from)
            .unwrap_or_else(ThreadId::random),
        run_id: relaxed
            .run_id
            .as_deref()
            .and_then(|value| Uuid::parse_str(value).ok())
            .map(RunId::from)
            .unwrap_or_else(RunId::random),
        messages,
        state: relaxed.state,
        tools: relaxed.tools,
        context: relaxed.context,
        forwarded_props: JsonValue::Object(relaxed.forwarded_props),
    })
}

/// Classify an AG-UI run body as a creating prompt for a deferred session
/// claim (plan design step 3, rows b, d, e): the body must parse as run
/// input with valid resume params, carry no resume decisions (nothing can
/// be pending on a missing session, decision D6), and end in a genuinely
/// new nonblank user message, classified against the empty snapshot a
/// missing session would have. Anything else stays hidden behind the
/// guard's 404.
pub(crate) fn run_input_qualifies_as_creating_prompt(body: &[u8]) -> bool {
    let relaxed: RelaxedRunAgentInput<JsonValue> = match serde_json::from_slice(body) {
        Ok(relaxed) => relaxed,
        Err(_) => return false,
    };
    let resume = match parse_resume_params(&relaxed.resume) {
        Ok(resume) => resume,
        Err(_) => return false,
    };
    if !resume.is_empty() {
        return false;
    }
    let run_input = match parse_run_input(body) {
        Ok(run_input) => run_input,
        Err(_) => return false,
    };
    pending_user_prompt(&run_input, &[]).is_some()
}

struct UnsubscribeOnDrop {
    handle: SessionHandle,
}

impl Drop for UnsubscribeOnDrop {
    fn drop(&mut self) {
        let handle = self.handle.clone();
        tokio::spawn(async move {
            let _ = handle.tx.send(SessionCommand::Unsubscribe).await;
        });
    }
}

/// Build a prompted run stream with one start boundary and terminal live body.
fn build_prompted_event_stream(
    run_id: &str,
    thread_id_text: &str,
    initial_attach: (Option<Bytes>, u64),
    live_stream: impl tokio_stream::Stream<Item = Event> + Send + Sync + 'static,
    guard: SharedLiveStreamGuard,
) -> AgUiEventStream {
    let (snapshot_frame, attached_seq) = initial_attach;
    let body = build_live_event_body(
        LiveEventContext {
            thread_id: thread_id_text,
            run_id,
        },
        snapshot_frame,
        live_stream,
        guard,
    );
    let started = tokio_stream::once(Bytes::from(frame_run_boundary_event(
        "RUN_STARTED",
        thread_id_text,
        run_id,
    )));
    let attached = tokio_stream::StreamExt::chain(
        started,
        tokio_stream::once(session_attach_boundary_frame(attached_seq)),
    );
    // No keep_alive for prompted runs — the stream must terminate so the client's
    // runAgent() promise resolves. Multiplayer/persistent watch is a separate endpoint.
    Box::pin(tokio_stream::StreamExt::chain(attached, body))
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn build_promptless_event_stream(
    run_id: &str,
    thread_id_text: &str,
    snapshot_frame: Option<Bytes>,
    live_stream: impl tokio_stream::Stream<Item = Event> + Send + Sync + 'static,
    is_active: bool,
    interrupt_outcome: Option<JsonValue>,
    log_entries: Option<&[(u64, harnx_core::session::SessionLogEntry)]>,
    tokens_usage: Option<UsageContextSnapshot>,
) -> AgUiEventStream {
    build_promptless_event_stream_with_guard(
        run_id,
        thread_id_text,
        snapshot_frame,
        live_stream,
        is_active,
        interrupt_outcome,
        log_entries,
        tokens_usage,
        Arc::new(Mutex::new(LiveStreamGuard::default())),
    )
}

#[allow(clippy::too_many_arguments)]
fn build_promptless_event_stream_with_guard(
    run_id: &str,
    thread_id_text: &str,
    snapshot_frame: Option<Bytes>,
    live_stream: impl tokio_stream::Stream<Item = Event> + Send + Sync + 'static,
    is_active: bool,
    interrupt_outcome: Option<JsonValue>,
    log_entries: Option<&[(u64, harnx_core::session::SessionLogEntry)]>,
    tokens_usage: Option<UsageContextSnapshot>,
    guard: SharedLiveStreamGuard,
) -> AgUiEventStream {
    let attached_seq = log_entries
        .and_then(|entries| entries.last().map(|(seq, _)| *seq))
        .unwrap_or(0);
    // Control-state hydration: emit hydrated CUSTOM events for control entries
    let control_events = log_entries
        .map(|entries| control_snapshot_events(entries, tokens_usage.as_ref()))
        .unwrap_or_default();
    let control_frames: Vec<Bytes> = control_events
        .into_iter()
        .filter_map(|e| frame_event(&e).ok().map(Bytes::from))
        .collect();

    let started = tokio_stream::once(Bytes::from(frame_run_boundary_event(
        "RUN_STARTED",
        thread_id_text,
        run_id,
    )));
    let attached = tokio_stream::StreamExt::chain(
        started,
        tokio_stream::once(session_attach_boundary_frame(attached_seq)),
    );

    if let Some(outcome) = interrupt_outcome {
        // An approval interrupt is terminal for this AG-UI run. Replay durable pending
        // events before RUN_FINISHED so reconnecting clients can render the gate.
        let hydrated = tokio_stream::StreamExt::chain(attached, tokio_stream::iter(snapshot_frame));
        return Box::pin(tokio_stream::StreamExt::chain(
            tokio_stream::StreamExt::chain(hydrated, tokio_stream::iter(control_frames)),
            tokio_stream::once(frame_run_finished_event(
                thread_id_text,
                run_id,
                Some(json!({ "outcome": outcome })),
            )),
        ));
    }

    if !is_active {
        // Idle session: hydrate history then emit a synthetic RUN_FINISHED so the
        // client's stream terminates cleanly.
        let hydrated = tokio_stream::StreamExt::chain(attached, tokio_stream::iter(snapshot_frame));
        return Box::pin(tokio_stream::StreamExt::chain(
            tokio_stream::StreamExt::chain(hydrated, tokio_stream::iter(control_frames)),
            tokio_stream::once(Bytes::from(frame_run_boundary_event(
                "RUN_FINISHED",
                thread_id_text,
                run_id,
            ))),
        ));
    }

    // Running session (e.g. page reload mid-run): emit exactly one RUN_STARTED,
    // hydrate history and durable control state, then follow the live broadcast body
    // until the real terminal event.
    let hydrated = tokio_stream::StreamExt::chain(attached, tokio_stream::iter(snapshot_frame));
    let hydrated = tokio_stream::StreamExt::chain(hydrated, tokio_stream::iter(control_frames));
    let body = build_live_event_body(
        LiveEventContext {
            thread_id: thread_id_text,
            run_id,
        },
        None,
        live_stream,
        guard,
    );
    Box::pin(tokio_stream::StreamExt::chain(hydrated, body))
}

fn build_ag_ui_event_stream(
    handle: &SessionHandle,
    context: LiveEventContext<'_>,
    subscription: SubscribeResult,
    prompted: bool,
    features: SnapshotFeatures,
) -> GuardedEventStream {
    let LiveEventContext { run_id, thread_id } = context;
    let is_active = session_state_is_active(&subscription.state);
    let guard = Arc::new(Mutex::new(LiveStreamGuard::default()));
    let SubscribeResult {
        snapshot,
        history_warnings,
        state,
        events,
        log_entries,
        tokens_usage,
        ..
    } = subscription;
    let attached_seq = log_entries
        .as_deref()
        .and_then(|entries| entries.last().map(|(seq, _)| *seq))
        .unwrap_or(0);
    let interrupt_outcome = match state {
        crate::session_actor::SessionState::AwaitingApproval { pending, .. } => {
            Some(pending.metadata)
        }
        crate::session_actor::SessionState::Idle
        | crate::session_actor::SessionState::Pending
        | crate::session_actor::SessionState::Stalled { .. }
        | crate::session_actor::SessionState::Running { .. }
        | crate::session_actor::SessionState::Interrupting
        | crate::session_actor::SessionState::Interrupted { .. } => None,
    };
    let initial_frame = initial_attach_frame_with_attachment_metadata(
        snapshot,
        history_warnings,
        log_entries.as_deref(),
        !prompted,
        features,
    );
    let live_stream = live_subscription_events(handle, events, features);
    let stream = match prompted {
        // A prompted run is a pure delta stream (RUN_STARTED -> TEXT_MESSAGE_*/... ->
        // RUN_FINISHED). We deliberately do NOT emit MESSAGES_SNAPSHOT here: the
        // snapshot is captured before the new prompt is recorded, so it would not
        // contain the just-sent user message, and a client that applies it mid-run
        // (assistant-ui's applyExternalMessages is a full replace) would wipe the
        // optimistically-appended user message and the streaming reply. Clients
        // hydrate via their own promptless subscribe stream instead (multiplayer-safe).
        true => build_prompted_event_stream(
            run_id,
            thread_id,
            (initial_frame, attached_seq),
            live_stream,
            guard.clone(),
        ),
        false => build_promptless_event_stream_with_guard(
            run_id,
            thread_id,
            initial_frame,
            live_stream,
            is_active,
            interrupt_outcome,
            log_entries.as_deref(),
            tokens_usage,
            guard.clone(),
        ),
    };
    GuardedEventStream { stream, guard }
}

fn ag_ui_event_response(
    stream: crate::sse_output::ByteStream,
    unsubscribe_guard: UnsubscribeOnDrop,
    thread_id: ThreadId,
) -> Result<AppResponse, AgUiError> {
    crate::sse_output::response(stream, &thread_id.to_string(), unsubscribe_guard)
        .map_err(|err| AgUiError::Internal(format!("failed to build AG-UI response: {err}")))
}

pub async fn ag_ui_run_with_call_fn(
    base_config: &Config,
    registry: &SessionRegistry,
    agent_ref: &str,
    session: &str,
    req_body: &[u8],
    _call_fn: Option<AgentCallFn>,
) -> Result<AppResponse, AgUiError> {
    let (target, _) = crate::resolve_agent_target(base_config, agent_ref).await?;
    let request = AgUiRunRequest {
        target: &target,
        session,
        body: req_body,
        web_base_url: None,
        user_id: None,
        user_principals: None,
        snapshot_features: SnapshotFeatures::default(),
        authorized_incarnation: None,
    };
    ag_ui_run_for_target(
        base_config,
        registry,
        request,
        crate::serve_shutdown::ServeShutdown::default(),
    )
    .await
}

/// One AG-UI run request addressed to a session.
pub(crate) struct AgUiRunRequest<'a> {
    pub(crate) target: &'a crate::session_actor::ResolvedAgentTarget,
    pub(crate) session: &'a str,
    pub(crate) body: &'a [u8],
    pub(crate) snapshot_features: SnapshotFeatures,
    /// The Web UI base inferred from the request; see
    /// [`SessionPromptOptions::web_base_url`].
    pub(crate) web_base_url: Option<String>,
    pub(crate) user_id: Option<String>,
    /// Caller principals resolved from the request; recorded read-only when
    /// the prompt creates the session's metadata.
    pub(crate) user_principals: Option<harnx_core::user_principals::UserPrincipals>,
    /// Session incarnation the access guard authorized; see
    /// [`crate::session_access::AuthorizedIncarnation`].
    pub(crate) authorized_incarnation: Option<chrono::DateTime<chrono::Utc>>,
}

impl AgUiRunRequest<'_> {
    fn into_prompt_options(mut self, timeout_secs: Option<u64>) -> SessionPromptOptions {
        SessionPromptOptions {
            web_base_url: self.web_base_url.take(),
            user_id: self.user_id.take(),
            user_principals: self.user_principals.take(),
            timeout_secs,
            ..Default::default()
        }
    }
}

struct ParsedRunBody {
    timeout_secs: Option<u64>,
    run_id: String,
    resume: Vec<InterruptResume>,
    run_input: RunAgentInput<JsonValue>,
}

fn parse_run_body(req_body: &[u8]) -> Result<ParsedRunBody, AgUiError> {
    let relaxed: RelaxedRunAgentInput<JsonValue> = serde_json::from_slice(req_body)
        .map_err(|err| AgUiError::BadRequest(format!("invalid AG-UI request body: {err}")))?;
    let resume = parse_resume_params(&relaxed.resume)
        .map_err(|err| AgUiError::BadRequest(format!("invalid AG-UI resume: {err}")))?;
    Ok(ParsedRunBody {
        timeout_secs: relaxed.timeout_secs,
        run_id: relaxed.run_id.unwrap_or_else(|| Uuid::new_v4().to_string()),
        resume,
        run_input: parse_run_input(req_body)?,
    })
}

// qual:allow(complexity, max_function_lines=80) reason: "Route performs shared admission before selecting local or remote source output."
pub(crate) async fn ag_ui_run_for_target(
    base_config: &Config,
    registry: &SessionRegistry,
    request: AgUiRunRequest<'_>,
    shutdown: crate::serve_shutdown::ServeShutdown,
) -> Result<AppResponse, AgUiError> {
    let (target, session, req_body) = (request.target, request.session, request.body);
    let ParsedRunBody {
        timeout_secs,
        run_id,
        resume,
        run_input,
    } = parse_run_body(req_body)?;
    let features = request.snapshot_features;
    let authorized_incarnation = request.authorized_incarnation;
    let prompt_options = request.into_prompt_options(timeout_secs);
    let key = crate::session_actor::SessionKey::new(target.clone(), session);
    let is_resume = !resume.is_empty();
    let (handle, subscription, unsubscribe_guard) =
        attach_for_run(registry, &key, authorized_incarnation, resume).await?;
    let local_is_active = session_state_is_active(&subscription.state);
    let requested_prompt = requested_user_prompt(is_resume, &run_input, &subscription).await?;
    let watched_message = if let Some(text) = requested_prompt.as_deref() {
        admit_run_prompt(&handle, text, prompt_options, target.agent(), session).await?
    } else {
        None
    };

    let thread_id = derive_thread_id(session);
    let thread_id_text = thread_id.to_string();
    let local_run = crate::ag_ui_local::LocalRun {
        prompted: requested_prompt.is_some(),
        watched_message,
        features,
        run_id: run_id.clone(),
        thread_id: thread_id_text.clone(),
    };
    if target.cluster() == harnx_runtime::config::LOCAL_CLUSTER_KEY {
        return local_run_response(
            handle.clone(),
            subscription,
            local_run,
            shutdown,
            unsubscribe_guard,
        )
        .await;
    }
    if let Some((stream, guard)) = Box::pin(crate::ag_ui_remote_follow::resolve_event_stream(
        crate::ag_ui_remote_follow::EventStreamParams {
            config: base_config,
            key: &crate::session_actor::SessionKey::new(target.clone(), session),
            run_id: &run_id,
            thread_id: &thread_id_text,
            subscription: &subscription,
            features,
            eligible: requested_prompt.is_none() && !local_is_active,
        },
    ))
    .await?
    {
        let stream = crate::serve_shutdown::close_output_on_shutdown(
            stream,
            guard,
            shutdown,
            &thread_id_text,
            &run_id,
        );
        return ag_ui_event_response(stream, unsubscribe_guard, thread_id);
    }
    local_run_response(
        handle.clone(),
        subscription,
        local_run,
        shutdown,
        unsubscribe_guard,
    )
    .await
}

async fn local_run_response(
    handle: SessionHandle,
    subscription: SubscribeResult,
    run: crate::ag_ui_local::LocalRun,
    shutdown: crate::serve_shutdown::ServeShutdown,
    unsubscribe_guard: UnsubscribeOnDrop,
) -> Result<AppResponse, AgUiError> {
    let thread_id = derive_thread_id(&run.thread_id);
    let thread_text = run.thread_id.clone();
    let run_id = run.run_id.clone();
    let (stream, guard) = crate::ag_ui_local::build(handle, subscription, run).await?;
    let stream = crate::serve_shutdown::close_output_on_shutdown(
        stream,
        guard,
        shutdown,
        &thread_text,
        &run_id,
    );
    ag_ui_event_response(stream, unsubscribe_guard, thread_id)
}

async fn requested_user_prompt(
    is_resume: bool,
    run_input: &RunAgentInput<JsonValue>,
    subscription: &SubscribeResult,
) -> Result<Option<String>, AgUiError> {
    let prompt = if is_resume {
        None
    } else if let Some(error) = &subscription.observer_error {
        // Without a usable observer the transcript can't say whether this
        // message is already admitted, so admitting it could duplicate it.
        return Err(AgUiError::Internal(error.clone()));
    } else if let Some(observer) = &subscription.observer {
        match run_input.messages.last() {
            Some(AgUiMessage::User { id, content, .. }) if !content.trim().is_empty() => {
                (!observer
                    .source()
                    .map_err(|e| AgUiError::Internal(format!("{e:#}")))?
                    .contains_message_id(id)
                    .await
                    .map_err(|e| AgUiError::Internal(format!("{e:#}")))?)
                .then(|| content.clone())
            }
            _ => None,
        }
    } else {
        pending_user_prompt(run_input, &subscription.snapshot.messages)
    };
    Ok(prompt)
}

async fn admit_run_prompt(
    handle: &SessionHandle,
    text: &str,
    options: SessionPromptOptions,
    agent: &str,
    session: &str,
) -> Result<Option<String>, AgUiError> {
    match prompt(handle, text, options).await? {
        // An actor that retired during admission (its session was deleted
        // and recreated) rejects the prompt; a retry reaches the replacement.
        PromptResult::Rejected { .. } if handle.tx.is_closed() => {
            Err(actor_calls::actor_unavailable())
        }
        PromptResult::Rejected { reason } => {
            log::warn!("AG-UI prompt rejected for agent {agent} session {session}: {reason}");
            Err(AgUiError::Conflict(reason))
        }
        PromptResult::Accepted { message_id, .. } | PromptResult::Enqueued { message_id, .. } => {
            Ok(message_id)
        }
    }
}

#[cfg(test)]
async fn emit_test_event(handle: &SessionHandle, event: Event) {
    handle
        .tx
        .send(SessionCommand::EmitTestEvent { event })
        .await
        .expect("send test event");
}

pub fn derive_thread_id(session_id: &str) -> ThreadId {
    let uuid = Uuid::parse_str(session_id)
        .unwrap_or_else(|_| Uuid::new_v5(&THREAD_ID_NAMESPACE, session_id.as_bytes()));
    ThreadId::from(uuid)
}

pub fn build_local_input(
    prompt_config: &GlobalConfig,
    agent_name: &str,
    _session_key: &str,
    prompt_text: &str,
) -> Result<harnx_runtime::config::Input, AgUiError> {
    let mut agent = prompt_config
        .read()
        .retrieve_agent(agent_name)
        .map_err(|e| AgUiError::Internal(format!("failed to retrieve agent: {e}")))?;
    if let Err(e) = harnx_runtime::config::agent::resolve_variables(&mut agent) {
        log::warn!("Failed to resolve variables for agent '{agent_name}': {e}");
    }
    harnx_runtime::config::Config::resolve_agent_skills(&mut agent)
        .map_err(|e| AgUiError::Internal(e.to_string()))?;

    let mut input = harnx_runtime::config::input::from_str(prompt_config, prompt_text, None);
    harnx_runtime::config::input::set_agent(&mut input, prompt_config, agent.into_config());
    Ok(input)
}

fn image_attachment_values(content: &MessageContent) -> Vec<JsonValue> {
    let MessageContent::Array(parts) = content else {
        return Vec::new();
    };
    parts
        .iter()
        .enumerate()
        .filter_map(|(part_index, part)| match part {
            // Only emit references the attachment GET route can serve. Durable
            // NATS content is externalized to `cid:` before persistence; skip any
            // other URL (e.g. an un-externalized `data:` or `https:` image) so the
            // client never requests a blob the route rejects.
            MessageContentPart::ImageUrl { image_url }
                if image_url
                    .url
                    .starts_with(harnx_core::attachments::CID_PREFIX) =>
            {
                Some(json!({
                    "partIndex": part_index,
                    "cid": image_url.url,
                    "kind": "image",
                }))
            }
            MessageContentPart::ImageUrl { .. } | MessageContentPart::Text { .. } => None,
        })
        .collect()
}

pub(crate) fn message_attachments_event(
    message_id: MessageId,
    content: &MessageContent,
) -> Option<Event> {
    let attachments = image_attachment_values(content);
    message_attachments_event_from_values(message_id, attachments)
}

fn message_attachments_event_from_values(
    message_id: MessageId,
    attachments: Vec<JsonValue>,
) -> Option<Event> {
    (!attachments.is_empty()).then(|| {
        Event::Custom(CustomEvent {
            base: BaseEvent {
                timestamp: None,
                raw_event: None,
            },
            name: "message_attachments".to_string(),
            value: json!({
                "messageId": message_id,
                "attachments": attachments,
            }),
        })
    })
}

fn history_role_for_client(role: &Role) -> MessageRole {
    match role {
        Role::Developer | Role::System => MessageRole::System,
        Role::Assistant => MessageRole::Assistant,
        Role::User => MessageRole::User,
        Role::Tool => MessageRole::Tool,
    }
}

pub(crate) fn message_attachment_snapshot_events(
    snapshot: &[AgUiMessage],
    entries: &[(u64, harnx_core::session::SessionLogEntry)],
) -> Vec<Event> {
    let Ok(effective_entries) = harnx_core::session_reconstruct::apply_log_mutations_nats(entries)
    else {
        log::warn!("failed to resolve session mutations for attachment hydration");
        return Vec::new();
    };

    snapshot
        .iter()
        .filter_map(|snapshot_message| {
            let snapshot_id = snapshot_message.id().clone();
            effective_entries
                .iter()
                .rev()
                .find_map(|(_, entry)| match entry {
                    harnx_core::session::SessionLogEntry::Message {
                        id: Some(persisted_id),
                        content,
                        ..
                    } if wire_message_id(persisted_id) == snapshot_id => Some(content),
                    _ => None,
                })
                .and_then(|content| message_attachments_event(snapshot_id, content))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Control-state hydration for promptless subscribe
// ---------------------------------------------------------------------------

/// Emit CUSTOM events for control entries found in the durable log.
///
/// This function scans the durable session log and emits AG-UI CUSTOM events
/// for control entries (HandoffCommitted, TurnEnd with usage)
/// so clients can reconstruct control state on promptless attach.
///
/// Verticals (t2-handoff, t3-usage) plug in by adding their
/// SessionLogEntry → Event::Custom mappings here.
///
/// # Marker identity
///
/// Each emitted CUSTOM event MUST carry a marker-identity field so clients
/// can dedupe hydrated vs live events. Hydrated events replay the same shapes
/// the live path uses, plus the marker id.
///
/// - `session_handoff`: optional `handoff_tool_call_id` when provider identity is available
/// - `usage`: (emitted with same shape as live path; context computed by caller)
///
/// Legacy `SubAgentStarted` entries emit nothing; a running child reappears
/// through its next live progress snapshot.
pub(crate) fn control_snapshot_events(
    entries: &[(u64, harnx_core::session::SessionLogEntry)],
    tokens_usage: Option<&UsageContextSnapshot>,
) -> Vec<Event> {
    // Durable non-modal A2UI surfaces and their accepted actions hydrate
    // frontends on promptless attach (plan T5.1).
    let mut events = crate::ag_ui_surfaces::surface_snapshot_events(entries);
    let last_turn_end_seq = entries.iter().rev().find_map(|(seq, entry)| {
        matches!(entry, harnx_core::session::SessionLogEntry::TurnEnd { .. }).then_some(*seq)
    });
    for (seq, entry) in entries {
        match entry {
            harnx_core::session::SessionLogEntry::HandoffCommitted {
                target_agent,
                target_session_id,
                handoff_tool_call_id,
            } => {
                let mut value = json!({
                    "agent": target_agent,
                    "session_id": target_session_id,
                });
                if let Some(tool_call_id) = handoff_tool_call_id {
                    value["handoff_tool_call_id"] = json!(tool_call_id);
                }
                value["after_seq"] = json!(*seq);
                events.push(Event::Custom(CustomEvent {
                    base: BaseEvent {
                        timestamp: None,
                        raw_event: None,
                    },
                    name: "session_handoff".to_string(),
                    value,
                }));
            }
            harnx_core::session::SessionLogEntry::TurnEnd {
                usage: Some(usage), ..
            } => {
                // Final context belongs only with the final replayed turn.
                let final_turn = Some(*seq) == last_turn_end_seq;
                events.push(turn_end_usage_event(usage, final_turn, tokens_usage));
            }
            // Extension point for additional SessionLogEntry variants handled here.
            _ => {}
        }
    }
    // Derive pending HITL approvals by pairing each decision with the latest
    // preceding unmatched request occurrence for that provider tool-call ID.
    events.extend(derive_pending_hitl_approvals(entries));
    events.extend(crate::ag_ui_interactions::pending_event(entries));

    events
}

/// Hydrate a `TurnEnd` usage record as a "usage" CUSTOM event matching the
/// live path's shape. Context fields (context_tokens, max_context_tokens,
/// context_percent) are recomputed server-side from the reconstructed session
/// state, and belong only to the final replayed turn.
fn turn_end_usage_event(
    usage: &harnx_core::api_types::CompletionTokenUsage,
    final_turn: bool,
    tokens_usage: Option<&UsageContextSnapshot>,
) -> Event {
    let mut value = json!({
        "input": usage.input_tokens,
        "output": usage.output_tokens,
        "cached": usage.cached_tokens,
        "cache_write": usage.cache_write_tokens,
    });
    if final_turn {
        if let Some(context) = tokens_usage {
            value["context_tokens"] = json!(context.context_tokens);
            if let Some(max) = context.max_context_tokens {
                value["max_context_tokens"] = json!(max);
            }
            if let Some(percent) = context.context_percent {
                value["context_percent"] = json!(percent);
            }
        }
    }
    Event::Custom(CustomEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        name: "usage".to_string(),
        value,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingHitlApproval {
    tool_call_id: String,
    summary: String,
}

fn pending_hitl_approvals(
    entries: &[(u64, harnx_core::session::SessionLogEntry)],
) -> Vec<PendingHitlApproval> {
    use harnx_core::session::SessionLogEntry;

    let mut pending = Vec::new();
    for (_, entry) in entries {
        match entry {
            SessionLogEntry::HitlApprovalRequested {
                tool_call_id,
                summary,
                ..
            } => pending.push(PendingHitlApproval {
                tool_call_id: tool_call_id.clone(),
                summary: summary.clone(),
            }),
            SessionLogEntry::HitlApprovalDecision { tool_call_id, .. } => {
                if let Some(index) = pending
                    .iter()
                    .rposition(|request| request.tool_call_id == *tool_call_id)
                {
                    pending.remove(index);
                }
            }
            // A `Cancel` ends the turn those requests belong to. Nobody is
            // waiting on a decision about work that was stopped, so entries
            // before it leave nothing pending.
            SessionLogEntry::Cancel { .. } => pending.clear(),
            _ => {}
        }
    }
    pending
}

/// Build minimal AG-UI interrupt outcome from unmatched durable approval requests.
pub(crate) fn derive_hitl_interrupt_outcome(
    entries: &[(u64, harnx_core::session::SessionLogEntry)],
) -> Option<JsonValue> {
    let interrupts = pending_hitl_approvals(entries)
        .into_iter()
        .map(|pending| {
            json!({
                "id": pending.tool_call_id,
                "reason": "tool_call",
                "toolCallId": pending.tool_call_id,
                "message": pending.summary,
                "responseSchema": {
                    "type": "object",
                    "properties": {
                        "approved": { "type": "boolean" },
                        "reason": { "type": "string" }
                    },
                    "required": ["approved"]
                }
            })
        })
        .collect::<Vec<_>>();
    (!interrupts.is_empty()).then(|| {
        json!({
            "type": "interrupt",
            "interrupts": interrupts,
        })
    })
}

/// Derive pending HITL approval events from unmatched durable approval requests.
fn derive_pending_hitl_approvals(
    entries: &[(u64, harnx_core::session::SessionLogEntry)],
) -> Vec<Event> {
    pending_hitl_approvals(entries)
        .into_iter()
        .map(|pending| {
            Event::Custom(CustomEvent {
                base: BaseEvent {
                    timestamp: None,
                    raw_event: None,
                },
                name: "hitl_pending_approval".to_string(),
                value: json!({
                    "tool_call_id": pending.tool_call_id,
                    "summary": pending.summary,
                }),
            })
        })
        .collect()
}

#[cfg(test)]
mod message_attachment_tests {
    use super::*;
    use harnx_core::message::ImageUrl;
    use harnx_core::session::SessionLogEntry;

    const CID_A: &str = "cid:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const CID_B: &str = "cid:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn history_message(id: Option<&str>, content: MessageContent) -> HistoryMsg {
        HistoryMsg {
            role: MessageRole::User,
            content,
            id: id.map(str::to_string),
            log_seq: None,
            log_timestamp: None,
        }
    }

    fn image(cid: &str) -> MessageContentPart {
        MessageContentPart::ImageUrl {
            image_url: ImageUrl {
                url: cid.to_string(),
            },
        }
    }

    fn text(value: &str) -> MessageContentPart {
        MessageContentPart::Text {
            text: value.to_string(),
        }
    }

    fn durable_entries(history: &[HistoryMsg]) -> Vec<(u64, SessionLogEntry)> {
        history
            .iter()
            .enumerate()
            .map(|(index, message)| {
                (
                    index as u64 + 1,
                    SessionLogEntry::Message {
                        id: message.id.clone(),
                        role: message.role,
                        content: message.content.clone(),
                        timestamp: message.log_timestamp,
                        fence_token: None,
                    },
                )
            })
            .collect()
    }

    fn attachment_events(history: &[HistoryMsg]) -> (Vec<AgUiMessage>, Vec<Event>) {
        let snapshot = history_messages_for_snapshot(history);
        let events = message_attachment_snapshot_events(&snapshot, &durable_entries(history));
        (snapshot, events)
    }

    fn custom_value(event: &Event) -> &JsonValue {
        match event {
            Event::Custom(CustomEvent { name, value, .. }) => {
                assert_eq!(name, "message_attachments");
                value
            }
            other => panic!("expected message_attachments CUSTOM event, got {other:?}"),
        }
    }

    #[test]
    fn snapshot_attachment_event_has_same_user_message_id() {
        let persisted_id = "client-message-one";
        let content = MessageContent::Array(vec![text("caption"), image(CID_A)]);
        let history = vec![history_message(Some(persisted_id), content)];
        let (snapshot, events) = attachment_events(&history);

        assert_eq!(events.len(), 1);
        let snapshot_id = match &snapshot[0] {
            AgUiMessage::User { id, .. } => id,
            other => panic!("expected user snapshot message, got {other:?}"),
        };
        let value = custom_value(&events[0]);
        assert_eq!(value["messageId"], json!(snapshot_id));
        assert_eq!(
            value["attachments"],
            json!([{ "partIndex": 1, "cid": CID_A, "kind": "image" }])
        );
    }

    #[test]
    fn snapshot_without_image_has_no_attachment_event() {
        let history = vec![history_message(
            Some("client-message-text"),
            MessageContent::Array(vec![text("text only")]),
        )];
        let (_, events) = attachment_events(&history);
        assert!(events.is_empty());
    }

    #[test]
    fn snapshot_emits_one_ordered_replacement_event_for_two_images() {
        let history = vec![history_message(
            Some("client-message-two-images"),
            MessageContent::Array(vec![
                text("first"),
                image(CID_A),
                text("middle"),
                image(CID_B),
            ]),
        )];
        let (_, events) = attachment_events(&history);

        assert_eq!(events.len(), 1);
        assert_eq!(
            custom_value(&events[0])["attachments"],
            json!([
                { "partIndex": 1, "cid": CID_A, "kind": "image" },
                { "partIndex": 3, "cid": CID_B, "kind": "image" }
            ])
        );
    }

    #[test]
    fn snapshot_skips_attachment_event_without_persisted_message_id() {
        let history = vec![history_message(
            None,
            MessageContent::Array(vec![image(CID_A)]),
        )];
        let (_, events) = attachment_events(&history);
        assert!(events.is_empty());
    }

    #[test]
    fn snapshot_skips_non_cid_image_urls() {
        // The GET route only serves canonical `cid:` blobs, so metadata for a
        // non-externalized URL (data:/https:) would be unservable. Keep the
        // cid image in the same message so the event is still emitted for it.
        let history = vec![history_message(
            Some("client-message-mixed-urls"),
            MessageContent::Array(vec![
                image("data:image/png;base64,AAAA"),
                image("https://example.com/pic.png"),
                image(CID_A),
            ]),
        )];
        let (_, events) = attachment_events(&history);

        assert_eq!(events.len(), 1);
        assert_eq!(
            custom_value(&events[0])["attachments"],
            json!([{ "partIndex": 2, "cid": CID_A, "kind": "image" }])
        );
    }
}

#[cfg(test)]
#[path = "ag_ui_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "ag_ui_subagent_tests.rs"]
mod subagent_tests;

#[cfg(test)]
#[path = "ag_ui_timeout_tests.rs"]
mod timeout_tests;

// qual:allow(complexity, error_handling) reason: "Private compaction tickets are constructed only from CompactingCompleted; another variant is an internal invariant violation."
pub(crate) fn compacting_completed_event(
    event: SessionEvent,
    compaction: Option<&crate::transcript_snapshot::SessionCompaction>,
) -> Event {
    let SessionEvent::CompactingCompleted {
        compaction_id,
        outcome,
    } = event
    else {
        unreachable!("compaction ticket")
    };
    let mut payload = json!({ "outcome": outcome });
    if let Some(id) = compaction_id {
        payload["compaction_id"] = json!(id);
    }
    if let Some(compaction) = compaction {
        compaction.extend_completed(&mut payload);
    }
    Event::Custom(CustomEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        name: "session_compacting_completed".into(),
        value: payload,
    })
}
