//! Existing raw/effective control hydration, fetched one source record at a time.

use super::SnapshotSource;
use crate::{ag_ui::UsageContextSnapshot, sse_output::SseWriter};
use anyhow::{Context, Result};
use harnx_core::session::SessionLogEntry;
use harnx_runtime::observer_replay::{EntryKind, EntrySource};

impl SnapshotSource {
    pub(crate) async fn write_controls(
        &self,
        writer: &SseWriter,
        tokens: Option<&UsageContextSnapshot>,
    ) -> Result<()> {
        ControlSource {
            replay: self.projection.replay(),
        }
        .write_controls(writer, tokens)
        .await
    }
}

/// Controls remain available if canonical transcript projection fails.
pub(crate) struct ControlSource<'a> {
    pub replay: &'a harnx_runtime::observer_replay::ReplayPlan,
}

impl ControlSource<'_> {
    pub(crate) async fn read_source(
        &self,
        source: EntrySource,
        reader: &mut harnx_runtime::observer_replay::SourceReader,
    ) -> Result<SessionLogEntry> {
        let descriptor = self
            .replay
            .raw()
            .iter()
            .chain(self.replay.effective())
            .find(|row| row.source == source)
            .context("Observer control source missing")?;
        reader.read_descriptor(descriptor).await
    }

    pub(crate) async fn write_controls(
        &self,
        writer: &SseWriter,
        tokens: Option<&UsageContextSnapshot>,
    ) -> Result<()> {
        let plan = self.replay;
        let mut reader = self.replay.reader();
        self.write_surfaces(writer, &mut reader).await?;
        let last_turn = plan
            .raw()
            .iter()
            .rev()
            .find(|entry| matches!(entry.kind, EntryKind::TurnEnd { .. }))
            .map(|entry| entry.source);
        for descriptor in plan.raw().iter().filter(|entry| {
            matches!(
                entry.kind,
                EntryKind::HandoffCommitted
                    | EntryKind::TurnEnd {
                        has_usage: true,
                        ..
                    }
            )
        }) {
            let row = (
                descriptor.source.sequence(),
                reader.read_descriptor(descriptor).await?,
            );
            let tokens = tokens.filter(|_| last_turn == Some(descriptor.source));
            for event in crate::ag_ui::control_snapshot_events(std::slice::from_ref(&row), tokens) {
                writer.event(event, false, false).await?;
            }
        }
        for source in plan.pending_approval_sources() {
            let row = (
                source.sequence(),
                self.read_source(source, &mut reader).await?,
            );
            for event in crate::ag_ui::control_snapshot_events(std::slice::from_ref(&row), None) {
                writer.event(event, false, false).await?;
            }
        }
        self.write_pending_interaction(writer, &mut reader).await?;
        Ok(())
    }

    async fn write_surfaces(
        &self,
        writer: &SseWriter,
        reader: &mut harnx_runtime::observer_replay::SourceReader,
    ) -> Result<()> {
        // Surface history precedes handoffs/usage, regardless of raw interleaving.
        for descriptor in self.replay.raw().iter().filter(|entry| {
            matches!(
                entry.kind,
                EntryKind::ToolResults {
                    has_surfaces: true,
                    ..
                } | EntryKind::SurfaceAction
            )
        }) {
            let row = (
                descriptor.source.sequence(),
                reader.read_descriptor(descriptor).await?,
            );
            for event in crate::ag_ui_surfaces::surface_snapshot_events(std::slice::from_ref(&row))
            {
                writer.event(event, false, false).await?;
            }
        }
        Ok(())
    }

    async fn write_pending_interaction(
        &self,
        writer: &SseWriter,
        reader: &mut harnx_runtime::observer_replay::SourceReader,
    ) -> Result<()> {
        if self.replay.has_raw_suspension_ready() {
            let sources = self.replay.pending_interaction_sources();
            let value = if let Some(source) = sources.first() {
                self.pending_interaction_value(*source, sources.len() - 1, reader)
                    .await?
            } else {
                serde_json::Value::Null
            };
            writer
                .event(
                    ag_ui_core::event::Event::<serde_json::Value>::Custom(
                        ag_ui_core::event::CustomEvent {
                            base: ag_ui_core::event::BaseEvent {
                                timestamp: None,
                                raw_event: None,
                            },
                            name: "pending_interaction".into(),
                            value,
                        },
                    ),
                    false,
                    false,
                )
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn pending_interaction_value(
        &self,
        source: EntrySource,
        pending_count: usize,
        reader: &mut harnx_runtime::observer_replay::SourceReader,
    ) -> Result<serde_json::Value> {
        let entry = self.read_source(source, reader).await?;
        let SessionLogEntry::InteractionRequested {
            tool_round_seq,
            tool_call_id,
            interaction_id,
            ..
        } = &entry
        else {
            anyhow::bail!("Observer pending interaction source changed");
        };
        let request = harnx_runtime::interactions::interaction_request_from_entry(&entry)
            .context("Invalid observer interaction request")?;
        let first = harnx_runtime::interactions::PendingInteraction {
            request_seq: source.sequence(),
            tool_round_seq: *tool_round_seq,
            tool_call_id: tool_call_id.clone(),
            interaction_id: interaction_id.clone(),
            request,
        };
        Ok(crate::ag_ui_interactions::pending_value_from_first(
            &first,
            pending_count,
        ))
    }
}
