//! AG-UI projection of the shared default transcript view.

use crate::history_projection::{
    project_message, HistoryReasoning, HistoryRuntimeNotes, HistoryToolCoalesce, StableIds,
};
use ag_ui_core::{
    event::{BaseEvent, CustomEvent, Event},
    types::message::Message as AgUiMessage,
};
use harnx_core::{
    message::Message,
    session::{Session, SessionLogEntry},
    transcript_view::{default_view, CompactionMarker},
};
use serde::Serialize;
use serde_json::{json, Value};

/// Display metadata linking a compaction marker to its synthetic AG-UI row.
/// Archive bounds are inclusive; `from_seq > to_seq` denotes an empty archive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SessionCompaction {
    pub message_id: String,
    pub compaction_seq: u64,
    pub summary: String,
    pub from_seq: u64,
    pub to_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earlier_compaction: Option<u64>,
}

impl From<CompactionMarker> for SessionCompaction {
    fn from(marker: CompactionMarker) -> Self {
        Self {
            message_id: crate::ag_ui_sync::wire_message_id(&format!(
                "compaction:{}",
                marker.compaction_seq
            ))
            .to_string(),
            compaction_seq: marker.compaction_seq,
            summary: marker.summary,
            from_seq: marker.from_seq,
            to_seq: marker.to_seq,
            kept_count: marker.kept_count,
            earlier_compaction: marker.earlier_compaction,
        }
    }
}

impl SessionCompaction {
    pub(crate) fn message(&self) -> AgUiMessage {
        AgUiMessage::Assistant {
            id: self
                .message_id
                .parse()
                .expect("compaction message ID is a UUID"),
            content: Some(self.summary.clone()),
            name: None,
            tool_calls: None,
        }
    }

    pub(crate) fn extend_completed(&self, payload: &mut Value) {
        payload["summary"] = json!(self.summary);
        payload["from_seq"] = json!(self.from_seq);
        payload["to_seq"] = json!(self.to_seq);
        payload["compaction_seq"] = json!(self.compaction_seq);
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct HistorySnapshot {
    pub messages: Vec<AgUiMessage>,
    pub reasoning: HistoryReasoning,
    pub tool_coalesce: HistoryToolCoalesce,
    pub runtime_notes: HistoryRuntimeNotes,
    pub compaction: Option<SessionCompaction>,
}

impl From<Vec<AgUiMessage>> for HistorySnapshot {
    fn from(messages: Vec<AgUiMessage>) -> Self {
        Self {
            messages,
            ..Self::default()
        }
    }
}

impl HistorySnapshot {
    pub(crate) fn from_messages(history: &[Message]) -> Self {
        Self::project(history.to_vec(), StableIds::for_messages())
    }

    fn project(history: Vec<Message>, mut ids: StableIds) -> Self {
        let mut snapshot = Self::from(Vec::with_capacity(history.len()));
        for (ordinal, mut message) in history.into_iter().enumerate() {
            let projected = project_message(&mut message, ordinal, &mut ids);
            snapshot.messages.extend(projected.rows);
            snapshot.reasoning.extend(projected.reasoning);
            snapshot.tool_coalesce.extend(projected.tool_coalesce);
            snapshot.runtime_notes.extend(projected.runtime_note);
        }
        snapshot
    }

    pub(crate) fn from_entries(
        entries: &[(u64, SessionLogEntry)],
        base: &Session,
        preserve_pending: bool,
    ) -> anyhow::Result<Self> {
        let view = default_view(entries)?;
        let session = replay_history(&view.entries, base, preserve_pending)?;
        let ids = StableIds::for_replay(&view.entries);
        Ok(Self::project(session.messages, ids).with_compaction(view.compaction))
    }

    fn with_compaction(mut self, marker: Option<CompactionMarker>) -> Self {
        self.compaction = marker.map(SessionCompaction::from);
        if let Some(compaction) = &self.compaction {
            self.messages.insert(0, compaction.message());
        }
        self
    }

    /// Queue one replacement, including compaction. Admission may discard the
    /// event, but cannot separate its prelude, rows or display companions.
    pub(crate) fn live_events(self) -> [Event; 1] {
        let mut snapshot = crate::ag_ui_attach::messages_snapshot(self.messages);
        snapshot.base.raw_event = Some(json!({
            RAW_REASONING: self.reasoning,
            RAW_TOOL_COALESCE: self.tool_coalesce,
            RAW_RUNTIME_NOTES: self.runtime_notes,
            RAW_COMPACTION: self.compaction,
        }));
        [Event::MessagesSnapshot(snapshot)]
    }

    pub(crate) fn events_for(self, features: SnapshotFeatures) -> Vec<Event> {
        self.live_events()
            .into_iter()
            .flat_map(|event| features.expand_live_event(event))
            .collect()
    }
}

fn replay_history(
    entries: &[(u64, SessionLogEntry)],
    base: &Session,
    preserve_pending: bool,
) -> anyhow::Result<Session> {
    use harnx_runtime::nats_session_log::{
        load_session_from_entries_with_metadata as replay,
        load_session_from_entries_with_metadata_preserving_pending as replay_active,
    };
    let replay = if preserve_pending {
        replay_active
    } else {
        replay
    };
    replay(entries, base.id(), base.clone())
}

#[cfg(test)]
pub(crate) fn history_messages_for_snapshot(history: &[Message]) -> Vec<AgUiMessage> {
    HistorySnapshot::from_messages(history).messages
}

pub(crate) const HISTORY_REASONING: &str = "history_reasoning";
pub(crate) const HISTORY_TOOL_COALESCE: &str = "history_tool_coalesce";
const RAW_REASONING: &str = "reasoning";
const RAW_TOOL_COALESCE: &str = "tool_coalesce";
const RAW_RUNTIME_NOTES: &str = "runtime_notes";
const RAW_COMPACTION: &str = "compaction";
pub(crate) const HISTORY_RUNTIME_NOTES: &str = "history_runtime_notes";
pub(crate) const HISTORY_SNAPSHOT_START: &str = "history_snapshot_start";
// Internal encoding carrier, never serialized as AG-UI rawEvent.
pub(crate) const RAW_SNAPSHOT_UNIT: &str = "harnx_snapshot_unit";

/// `x-harnx-snapshot-features` opts an SSE request into companion CUSTOM
/// events. `runtime-notes` keeps the entire replacement in one guarded
/// encoding unit; legacy feature combinations keep their original wire order.
#[derive(Clone, Copy, Default)]
pub(crate) struct SnapshotFeatures {
    pub(crate) history_reasoning: bool,
    pub(crate) tool_coalesce: bool,
    pub(crate) runtime_notes: bool,
}

impl SnapshotFeatures {
    #[cfg(test)]
    pub(crate) const WITH_HISTORY_REASONING: Self = Self {
        history_reasoning: true,
        tool_coalesce: false,
        runtime_notes: false,
    };
    #[cfg(test)]
    pub(crate) const WITH_TOOL_COALESCE: Self = Self {
        history_reasoning: false,
        tool_coalesce: true,
        runtime_notes: false,
    };
    #[cfg(test)]
    pub(crate) const ALL: Self = Self {
        history_reasoning: true,
        tool_coalesce: true,
        runtime_notes: false,
    };

    #[cfg(test)]
    pub(crate) const WITH_RUNTIME_NOTES: Self = Self {
        history_reasoning: true,
        tool_coalesce: true,
        runtime_notes: true,
    };

    pub(crate) fn from_headers(headers: &http::HeaderMap) -> Self {
        let tokens: Vec<&str> = headers
            .get_all("x-harnx-snapshot-features")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .map(str::trim)
            .collect();
        Self {
            history_reasoning: tokens.contains(&"history-reasoning"),
            tool_coalesce: tokens.contains(&"tool-coalesce"),
            runtime_notes: tokens.contains(&"runtime-notes"),
        }
    }

    /// Whether any companion frame follows a snapshot.
    pub(crate) fn has_companions(self) -> bool {
        self.history_reasoning || self.tool_coalesce || self.runtime_notes
    }

    pub(crate) fn start_event(self) -> Event {
        let mut companions = vec!["session_compaction"];
        if self.history_reasoning {
            companions.push(HISTORY_REASONING);
        }
        if self.tool_coalesce {
            companions.push(HISTORY_TOOL_COALESCE);
        }
        companions.push(HISTORY_RUNTIME_NOTES);
        companion_event(HISTORY_SNAPSHOT_START, json!({ "companions": companions }))
    }

    pub(crate) fn expand_live_event(self, mut event: Event) -> std::vec::IntoIter<Event> {
        let raw = match &mut event {
            Event::MessagesSnapshot(snapshot) => snapshot.base.raw_event.take(),
            _ => return vec![event].into_iter(),
        };
        if raw.is_none() && !self.runtime_notes {
            return vec![event].into_iter();
        }
        let value = |field: &str| raw.as_ref().and_then(|raw| raw.get(field)).cloned();
        let mut companions = Vec::new();
        // Unadorned snapshots still form complete explicit units, including null.
        if self.runtime_notes || value(RAW_COMPACTION).is_some() {
            companions.push(companion_event(
                "session_compaction",
                json!({ "compaction": value(RAW_COMPACTION).unwrap_or(Value::Null) }),
            ));
        }
        for (enabled, field, name) in [
            (self.history_reasoning, RAW_REASONING, HISTORY_REASONING),
            (self.tool_coalesce, RAW_TOOL_COALESCE, HISTORY_TOOL_COALESCE),
            (self.runtime_notes, RAW_RUNTIME_NOTES, HISTORY_RUNTIME_NOTES),
        ] {
            if enabled {
                companions.push(companion_event(
                    name,
                    value(field).unwrap_or_else(|| json!({})),
                ));
            }
        }
        if self.runtime_notes {
            // The guard must close lifecycles BEFORE the start. Keep this as a
            // single event until encoding, also giving admission one decision.
            if let Event::MessagesSnapshot(snapshot) = &mut event {
                snapshot.base.raw_event = Some(json!({ RAW_SNAPSHOT_UNIT: companions }));
            }
            vec![event].into_iter()
        } else {
            let mut events = Vec::new();
            if companions.first().is_some_and(|event| matches!(event, Event::Custom(custom) if custom.name == "session_compaction")) {
                events.push(companions.remove(0));
            }
            events.push(event);
            events.extend(companions);
            events.into_iter()
        }
    }
}

pub(crate) fn compaction_event(compaction: Option<&SessionCompaction>) -> Event {
    Event::Custom(CustomEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        name: "session_compaction".to_string(),
        value: json!({ "compaction": compaction }),
    })
}

pub(crate) fn tool_coalesce_event(tool_coalesce: &HistoryToolCoalesce) -> Event {
    companion_event(HISTORY_TOOL_COALESCE, json!(tool_coalesce))
}

pub(crate) fn runtime_notes_event(runtime_notes: &HistoryRuntimeNotes) -> Event {
    companion_event(HISTORY_RUNTIME_NOTES, json!(runtime_notes))
}

fn companion_event(name: &str, value: Value) -> Event {
    Event::Custom(CustomEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        name: name.to_owned(),
        value,
    })
}

#[cfg(test)]
pub(crate) mod tests;
