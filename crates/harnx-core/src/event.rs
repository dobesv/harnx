//! Canonical event stream emitted during an agent turn. Every front-end
//! (TUI, one-shot CLI, HTTP/SSE server, and future MCP/A2A servers)
//! consumes this type via an `AgentEventSink`. See the spec at
//! `docs/superpowers/specs/2026-04-19-monorepo-refactor-design.md` for the
//! full rationale; the quick version is that these events are the single
//! source of truth for what happened during a turn, and each front-end
//! reconstructs its protocol's types from event fields instead of passing
//! raw protocol structs through the bus.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::api_types::CompletionTokenUsage;
pub use crate::pending_interaction::{PendingInteractionRequest, PendingInteractionSummary};

// --- top-level ---------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AgentEvent {
    Model(ModelEvent),
    Tool(ToolEvent),
    Turn(TurnEvent),
    Session(SessionEvent),
    Notice(NoticeEvent),
    User(UserEvent),
    Status(StatusLine),
    Plan {
        entries: Vec<PlanEntry>,
    },
    SubAgent {
        source: AgentSource,
        event: Box<AgentEvent>,
    },
}

impl AgentEvent {
    /// Wraps an event from a sub-agent, preserving the innermost existing source.
    pub fn sub_agent(source: AgentSource, event: AgentEvent) -> AgentEvent {
        let mut source = source;
        let mut event = event;
        while let AgentEvent::SubAgent {
            source: existing,
            event: inner,
        } = event
        {
            source = existing;
            event = *inner;
        }
        AgentEvent::SubAgent {
            source,
            event: Box::new(event),
        }
    }
}

// --- sub-enums ---------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ModelEvent {
    MessageChunk {
        blocks: Vec<ContentBlock>,
    },
    ThoughtChunk {
        blocks: Vec<ContentBlock>,
    },
    Final {
        output: String,
        /// Per-turn total: the summed usage of every model completion in this turn's tool loop,
        /// not just the final response's usage.
        usage: CompletionTokenUsage,
    },
    Error(String),
    Usage {
        input: u64,
        output: u64,
        cached: u64,
        cache_write: u64,
        session_label: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ToolEvent {
    Started {
        id: String,
        name: String,
        kind: ToolKind,
        markdown: Option<String>,
        input: serde_json::Value,
        locations: Vec<ToolLocation>,
        /// Opaque key from the tool's `harnx:coalesce` rule. Consecutive calls
        /// with the same key can be folded into one row. `None` when the tool
        /// declares no rule or a key argument is missing. Live emission
        /// computes it once; replay copies the key persisted on the call's
        /// result and never recomputes it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coalesce_key: Option<String>,
    },
    Progress {
        id: String,
        text: String,
    },
    Update {
        id: String,
        markdown: Option<String>,
        status: Option<ToolStatus>,
        content: Option<Vec<ContentBlock>>,
        /// Concise activity label for the tool call (human-readable).
        /// Distinct from `markdown` which is the rendered body content.
        /// See historical lesson `5960f7d0a` for why these are separate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// Dynamic kind refinement. Allows tools to declare or update their
        /// categorization during execution. Presentation-only, not authorization.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<ToolKind>,
        /// Affected file/location snapshots. Replaced on each update, never appended.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        locations: Option<Vec<ToolLocation>>,
        /// Per-call display usage snapshot. Replaces previous, never summed.
        /// This is display-only and separate from session cumulative totals.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<CompletionTokenUsage>,
    },
    Completed {
        id: String,
        output: serde_json::Value,
        /// Pre-rendered display text for the result. `Some(text)` when an
        /// MCP `result_template` (or per-tool config override) has been
        /// rendered against `output`; `None` when no template applied,
        /// in which case consumers fall back to extracting text from
        /// `output` themselves. Mirrors `markdown` on `Started`/`Update`.
        markdown: Option<String>,
    },
    Failed {
        id: String,
        error: String,
    },
    Blocked {
        id: String,
        name: String,
        input: serde_json::Value,
        reason: String,
    },
}

// Keep the existing event API: pending summaries grow progress without requiring
// every producer and consumer to box the SubAgentProgress variant.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TurnEvent {
    Started,
    RetryAttempt {
        attempt: u32,
        reason: String,
    },
    ModelFallback {
        from: String,
        to: String,
    },
    HandoffRequested {
        agent: String,
        session_id: Option<String>,
    },
    SubAgentProgress(SubAgentProgress),
    Ended {
        outcome: TurnOutcome,
    },
    /// The turn ended because the session was interrupted. Frontends treat it
    /// like `Ended` for busy state; no `TurnEnd` log entry follows.
    Interrupted {
        cancellation_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SessionEvent {
    /// Emitted after a handoff prompt has been durably appended to the target
    /// session and its worker activation has been published.
    HandoffCommitted {
        agent: String,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handoff_tool_call_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_seq: Option<u64>,
    },
    Saved {
        path: PathBuf,
    },
    CompactingStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compaction_id: Option<String>,
    },
    CompactingCompleted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compaction_id: Option<String>,
        outcome: crate::session::CompactOutcome,
    },
    CompactingFailed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compaction_id: Option<String>,
        error: String,
    },
    AgentInitializing {
        agent: String,
    },
    ModelChanged {
        from: String,
        to: String,
    },
    RagIndexing {
        url: String,
        index: usize,
        total: usize,
    },
    Generic {
        text: String,
    },
    /// Emitted after a message or tool-calls entry has been written to the
    /// session log. The TUI uses this to patch the `seq` field on the
    /// most-recently-pushed `AssistantText` or `ToolCall` transcript item.
    /// NATS clients suppress worker-emitted events and regenerate logical seq
    /// from JetStream history, so this event is still load-bearing for live
    /// TUI mutation commands (edit/delete/rewind) — do not remove.
    LogSeqAssigned {
        seq: usize,
    },
    /// Emitted after a session title has been generated or manually set.
    /// Carries the new title text.
    TitleUpdated(String),
    /// Emitted when automatic session-title generation fails. Carries the
    /// full error chain for display.
    TitleGenerationFailed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum NoticeEvent {
    Info(String),
    Warning(String),
    Error(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UserEvent {
    Message { content: String },
}

// --- supporting types --------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ContentBlock {
    Text(String),
    Image {
        data: Vec<u8>,
        mime: String,
    },
    ResourceLink {
        uri: String,
        name: Option<String>,
    },
    /// Forward-compat passthrough for protocol content kinds this crate
    /// doesn't model directly. The `kind` is the originating protocol's
    /// discriminator; `value` is the original structured payload. Protocol adapters
    /// use this to round-trip unknown content variants without loss.
    Opaque {
        kind: String,
        value: serde_json::Value,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    #[default]
    Other,
}

impl From<harnx_toolset::ToolProgressKind> for ToolKind {
    fn from(kind: harnx_toolset::ToolProgressKind) -> Self {
        match kind {
            harnx_toolset::ToolProgressKind::Read => ToolKind::Read,
            harnx_toolset::ToolProgressKind::Edit => ToolKind::Edit,
            harnx_toolset::ToolProgressKind::Delete => ToolKind::Delete,
            harnx_toolset::ToolProgressKind::Move => ToolKind::Move,
            harnx_toolset::ToolProgressKind::Search => ToolKind::Search,
            harnx_toolset::ToolProgressKind::Execute => ToolKind::Execute,
            harnx_toolset::ToolProgressKind::Think => ToolKind::Think,
            harnx_toolset::ToolProgressKind::Fetch => ToolKind::Fetch,
            harnx_toolset::ToolProgressKind::SwitchMode => ToolKind::SwitchMode,
            harnx_toolset::ToolProgressKind::Other => ToolKind::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum ToolStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolLocation {
    pub path: PathBuf,
    pub line: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatusLine {
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentSource {
    pub agent: String,
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub model: Option<String>,
}

/// Per-delegation progress shared by every frontend.
///
/// A child session can be prompted more than once, so `invocation_id` rather
/// than session identity is the correlation key. Usage and tool counts cover
/// only work performed directly by this invocation; nested agents report their
/// own snapshots.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubAgentProgress {
    pub invocation_id: String,
    pub agent: String,
    pub session_id: String,
    pub status: SubAgentProgressStatus,
    pub elapsed_ms: u64,
    pub usage: CompletionTokenUsage,
    pub tool_call_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The parent transcript's id for the call that started this invocation,
    /// so an interface that reloaded the parent can place the child under the
    /// message that made the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Input owned by this direct child. Blocked progress stays `Running`;
    /// older readers can ignore this field without losing the progress event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_interaction: Option<PendingInteractionSummary>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SubAgentProgressStatus {
    Running,
    Cancelling,
    Cancelled,
    Unconfirmed,
    Done,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlanEntry {
    pub status: String,
    pub content: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TurnOutcome {
    pub output: String,
    pub thought: Option<String>,
    pub usage: CompletionTokenUsage,
    pub handoff: Option<AgentHandoff>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentHandoff {
    pub agent: String,
    pub session_id: Option<String>,
}

// --- sink trait --------------------------------------------------------------

/// Every crate that emits agent-visible events does so through an
/// `AgentEventSink`. Implementations are typically built by each front-end
/// and installed on the `SessionCtx`. The trait is object-safe so the
/// sink can be held as `Arc<dyn AgentEventSink>`.
pub trait AgentEventSink: Send + Sync {
    fn emit(&self, event: AgentEvent);
}

/// A no-op sink useful for tests or code paths that run before a real sink
/// has been installed. Prefer a real sink when possible.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullSink;

impl AgentEventSink for NullSink {
    fn emit(&self, _event: AgentEvent) {}
}

impl AgentSource {
    pub fn heading(&self) -> String {
        let mut parts = vec![self.agent.as_str()];
        if let Some(model) = &self.model {
            if !model.is_empty() {
                parts.push(model);
            }
        }
        if let Some(session_id) = &self.session_id {
            if !session_id.is_empty() {
                parts.push(session_id);
            }
        }
        format!("> {}", parts.join(" ▸ "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Old readers and writers never see `coalesce_key` unless a call has one.
    #[test]
    fn started_coalesce_key_is_optional_on_the_wire() {
        let started = |coalesce_key: Option<&str>| ToolEvent::Started {
            id: "c1".into(),
            name: "metis_session_wait".into(),
            kind: ToolKind::Other,
            markdown: None,
            input: serde_json::json!({"session_id": "s"}),
            locations: vec![],
            coalesce_key: coalesce_key.map(str::to_string),
        };
        let unkeyed = serde_json::to_value(started(None)).unwrap();
        assert!(
            unkeyed["Started"].get("coalesce_key").is_none(),
            "{unkeyed}"
        );
        let back: ToolEvent = serde_json::from_value(unkeyed).unwrap();
        assert!(matches!(
            back,
            ToolEvent::Started {
                coalesce_key: None,
                ..
            }
        ));

        let keyed = serde_json::to_value(started(Some("k"))).unwrap();
        assert_eq!(keyed["Started"]["coalesce_key"], "k");
        let back: ToolEvent = serde_json::from_value(keyed).unwrap();
        assert!(matches!(
            back,
            ToolEvent::Started { coalesce_key: Some(key), .. } if key == "k"
        ));
    }

    #[test]
    fn agent_event_constructs_and_serializes() {
        let event = AgentEvent::Notice(NoticeEvent::Warning("hello".into()));
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("Warning"));
        assert!(json.contains("hello"));
    }

    #[test]
    fn sub_agent_progress_round_trips_with_stable_status_names() {
        let event = AgentEvent::Turn(TurnEvent::SubAgentProgress(SubAgentProgress {
            pending_interaction: None,
            invocation_id: "invocation-1".into(),
            agent: "researcher".into(),
            session_id: "session-1".into(),
            status: SubAgentProgressStatus::Running,
            elapsed_ms: 12_345,
            usage: CompletionTokenUsage::new(Some(11), Some(7), Some(3)),
            tool_call_count: 2,
            title: None,
            tool_call_id: None,
        }));

        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(
            value["Turn"]["SubAgentProgress"]["status"],
            serde_json::json!("running")
        );
        assert!(value["Turn"]["SubAgentProgress"].get("title").is_none());
        assert!(value["Turn"]["SubAgentProgress"]
            .get("tool_call_id")
            .is_none());
        let decoded: AgentEvent = serde_json::from_value(value).unwrap();
        assert!(matches!(
            decoded,
            AgentEvent::Turn(TurnEvent::SubAgentProgress(SubAgentProgress {
                invocation_id,
                elapsed_ms: 12_345,
                tool_call_count: 2,
                ..
            })) if invocation_id == "invocation-1"
        ));
    }

    #[test]
    fn sub_agent_progress_names_the_parent_tool_call_when_known() {
        let progress = SubAgentProgress {
            pending_interaction: None,
            invocation_id: "invocation-1".into(),
            agent: "researcher".into(),
            session_id: "session-1".into(),
            status: SubAgentProgressStatus::Running,
            elapsed_ms: 0,
            usage: CompletionTokenUsage::default(),
            tool_call_count: 0,
            title: None,
            tool_call_id: Some("call-1".into()),
        };
        assert_eq!(
            serde_json::to_value(&progress).unwrap()["tool_call_id"],
            serde_json::json!("call-1")
        );

        let older: SubAgentProgress = serde_json::from_value(serde_json::json!({
            "invocation_id": "invocation-1",
            "agent": "researcher",
            "session_id": "session-1",
            "status": "running",
            "elapsed_ms": 0,
            "usage": {"input_tokens": 0, "output_tokens": 0, "cached_tokens": 0},
            "tool_call_count": 0
        }))
        .unwrap();
        assert_eq!(older.tool_call_id, None);
    }

    #[test]
    fn sub_agent_wraps_bare_event() {
        let source = AgentSource {
            agent: "argus".into(),
            session_id: Some("session-1".into()),
            model: None,
        };

        match AgentEvent::sub_agent(
            source.clone(),
            AgentEvent::Model(ModelEvent::Error("failed".into())),
        ) {
            AgentEvent::SubAgent {
                source: actual,
                event,
            } => {
                assert_eq!(actual, source);
                assert!(matches!(*event, AgentEvent::Model(ModelEvent::Error(_))));
            }
            other => panic!("expected sub-agent event, got {other:?}"),
        }
    }

    #[test]
    fn sub_agent_flattens_repeated_wrapping_preserving_innermost_source() {
        let inner_source = AgentSource {
            agent: "inner".into(),
            session_id: None,
            model: None,
        };
        let outer_source = AgentSource {
            agent: "outer".into(),
            session_id: Some("session-2".into()),
            model: Some("model".into()),
        };
        let model_event = AgentEvent::Model(ModelEvent::Error("failed".into()));
        let event = AgentEvent::sub_agent(
            outer_source,
            AgentEvent::sub_agent(inner_source.clone(), model_event),
        );

        match event {
            AgentEvent::SubAgent { source, event } => {
                assert_eq!(source, inner_source);
                assert!(matches!(*event, AgentEvent::Model(ModelEvent::Error(_))));
            }
            other => panic!("expected flattened sub-agent event, got {other:?}"),
        }
    }

    #[test]
    fn sub_agent_preserves_analyst_source_when_researcher_wraps_final() {
        let analyst_source = AgentSource {
            agent: "analyst".into(),
            session_id: Some("analyst-session".into()),
            model: None,
        };
        let researcher_source = AgentSource {
            agent: "researcher".into(),
            session_id: Some("researcher-session".into()),
            model: None,
        };
        let event = AgentEvent::sub_agent(
            researcher_source,
            AgentEvent::sub_agent(
                analyst_source.clone(),
                AgentEvent::Model(ModelEvent::Final {
                    output: "Analyst complete".into(),
                    usage: CompletionTokenUsage::default(),
                }),
            ),
        );

        match event {
            AgentEvent::SubAgent { source, event } => {
                assert_eq!(source, analyst_source);
                assert!(matches!(
                    *event,
                    AgentEvent::Model(ModelEvent::Final { .. })
                ));
            }
            other => panic!("expected flattened analyst event, got {other:?}"),
        }
    }

    #[test]
    fn null_sink_accepts_events() {
        let sink: Box<dyn AgentEventSink> = Box::new(NullSink);
        sink.emit(AgentEvent::Turn(TurnEvent::Started));
    }

    #[test]
    fn tool_kind_default_is_other() {
        assert!(matches!(ToolKind::default(), ToolKind::Other));
    }

    #[test]
    fn content_block_opaque_round_trips() {
        let value = serde_json::json!({"custom": "payload"});
        let block = ContentBlock::Opaque {
            kind: "custom_kind".into(),
            value: value.clone(),
        };
        let json = serde_json::to_string(&block).unwrap();
        let back: ContentBlock = serde_json::from_str(&json).unwrap();
        match back {
            ContentBlock::Opaque { kind, value: v } => {
                assert_eq!(kind, "custom_kind");
                assert_eq!(v, value);
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn agent_source_round_trips_through_serde() {
        let source = AgentSource {
            agent: "argus".to_string(),
            session_id: Some("session-1".to_string()),
            model: None,
        };
        let json = serde_json::to_string(&source).unwrap();
        let decoded: AgentSource = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.agent, "argus");
        assert_eq!(decoded.session_id.as_deref(), Some("session-1"));
    }

    #[test]
    fn user_event_round_trips_through_serde() {
        let event = AgentEvent::User(UserEvent::Message {
            content: "hello from user".into(),
        });
        let json = serde_json::to_string(&event).unwrap();
        let decoded: AgentEvent = serde_json::from_str(&json).unwrap();
        match decoded {
            AgentEvent::User(UserEvent::Message { content }) => {
                assert_eq!(content, "hello from user");
            }
            other => panic!("wrong variant after round-trip: {other:?}"),
        }
    }

    #[test]
    fn tool_event_update_new_fields_round_trip() {
        use crate::api_types::CompletionTokenUsage;

        // All new fields present.
        let event = AgentEvent::Tool(ToolEvent::Update {
            id: "tc-123".into(),
            markdown: Some("body".into()),
            status: Some(ToolStatus::InProgress),
            content: None,
            title: Some("concise title".into()),
            kind: Some(ToolKind::Edit),
            locations: Some(vec![ToolLocation {
                path: std::path::PathBuf::from("src/lib.rs"),
                line: Some(42),
            }]),
            usage: Some(CompletionTokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                cached_tokens: 0,
                cache_write_tokens: 0,
            }),
        });
        let json = serde_json::to_string(&event).unwrap();
        let decoded: AgentEvent = serde_json::from_str(&json).unwrap();
        match decoded {
            AgentEvent::Tool(ToolEvent::Update {
                id,
                title,
                kind,
                locations,
                usage,
                ..
            }) => {
                assert_eq!(id, "tc-123");
                assert_eq!(title.as_deref(), Some("concise title"));
                assert!(matches!(kind, Some(ToolKind::Edit)));
                assert_eq!(locations.as_ref().map(|v| v.len()), Some(1));
                assert_eq!(usage.as_ref().map(|u| u.input_tokens), Some(10));
            }
            other => panic!("wrong variant after round-trip: {other:?}"),
        }
    }

    #[test]
    fn tool_event_update_omitted_fields_deserialize_as_none() {
        // Old-format JSON (missing new fields) should deserialize with None.
        let json =
            r#"{"Tool":{"Update":{"id":"tc-456","markdown":"body","status":null,"content":null}}}"#;
        let decoded: AgentEvent = serde_json::from_str(json).unwrap();
        match decoded {
            AgentEvent::Tool(ToolEvent::Update {
                id,
                title,
                kind,
                locations,
                usage,
                ..
            }) => {
                assert_eq!(id, "tc-456");
                assert!(title.is_none());
                assert!(kind.is_none());
                assert!(locations.is_none());
                assert!(usage.is_none());
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn tool_event_update_empty_vec_clears_locations() {
        // Explicit empty vec should deserialize as Some(vec![]), not None.
        let json = r#"{"Tool":{"Update":{"id":"tc-789","markdown":null,"status":null,"content":null,"title":null,"kind":null,"locations":[],"usage":null}}}"#;
        let decoded: AgentEvent = serde_json::from_str(json).unwrap();
        match decoded {
            AgentEvent::Tool(ToolEvent::Update { locations, .. }) => {
                assert_eq!(locations, Some(vec![]));
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }
}
