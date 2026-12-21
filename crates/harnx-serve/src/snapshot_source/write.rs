//! Multiple metadata/refetch passes keep reasoning and attachments out of retention.

use super::SnapshotSource;
use crate::{
    ag_ui::SharedLiveStreamGuard,
    history_projection::project_message_with_ids,
    sse_output::SseWriter,
    transcript_snapshot::{compaction_event, SnapshotFeatures},
};
use anyhow::{Context, Result};
use harnx_runtime::observer_replay::{EntryKind, EntrySource};
use std::collections::{BTreeMap, HashMap};

impl SnapshotSource {
    pub(crate) async fn write(
        &self,
        writer: &SseWriter,
        features: SnapshotFeatures,
        guard: Option<SharedLiveStreamGuard>,
    ) -> Result<()> {
        self.write_replacement(writer, features, guard, true).await
    }

    pub(crate) async fn write_replacement(
        &self,
        writer: &SseWriter,
        features: SnapshotFeatures,
        guard: Option<SharedLiveStreamGuard>,
        unit_end: bool,
    ) -> Result<()> {
        let compaction = self.compaction().await?;
        self.write_replacement_with_compaction(writer, features, guard, unit_end, compaction)
            .await
    }

    pub(crate) async fn write_replacement_with_compaction(
        &self,
        writer: &SseWriter,
        features: SnapshotFeatures,
        guard: Option<SharedLiveStreamGuard>,
        unit_end: bool,
        compaction: Option<crate::transcript_snapshot::SessionCompaction>,
    ) -> Result<()> {
        if !features.runtime_notes {
            writer
                .event(compaction_event(compaction.as_ref()), false, false)
                .await?;
        }
        if let Some(guard) = guard {
            writer.delivered().await?;
            let closes = guard
                .lock()
                .map_err(|_| anyhow::anyhow!("live stream guard poisoned"))?
                .reset_after_snapshot();
            writer.framed(closes, false, false).await?;
        }
        if features.runtime_notes {
            writer.event(features.start_event(), false, false).await?;
        }
        writer
            .raw(b"data: {\"type\":\"MESSAGES_SNAPSHOT\",\"messages\":[")
            .await?;
        let first = match &compaction {
            Some(compaction) => {
                writer.json(compaction.message()).await?;
                false
            }
            None => true,
        };
        let companions = self.write_snapshot_rows(writer, features, first).await?;
        writer.raw(b"]}").await?;
        // The unit completes on its final frame: the last enabled companion.
        writer
            .end_event(false, unit_end && !features.has_companions())
            .await?;
        if features.runtime_notes {
            writer
                .event(compaction_event(compaction.as_ref()), false, false)
                .await?;
        }
        self.write_companions(writer, features, companions, unit_end)
            .await
    }

    /// Stream every projected row, collecting what the enabled companions
    /// need: reasoning group indexes and the tool call coalescing map.
    async fn write_snapshot_rows(
        &self,
        writer: &SseWriter,
        features: SnapshotFeatures,
        mut first: bool,
    ) -> Result<SnapshotCompanions> {
        let mut companions = SnapshotCompanions::default();
        let mut reader = self.projection.reader();
        for (index, group) in self.projection.groups().iter().enumerate() {
            let group = self.projection.read_group(*group, &mut reader).await?;
            let projected = project_message_with_ids(
                &group.message,
                index,
                Some(&group.generated),
                group.is_runtime_note,
            );
            drop(group);
            companions.collect(features, index, &projected);
            for row in projected.rows {
                if !first {
                    writer.raw(b",").await?;
                }
                first = false;
                writer.json(row).await?;
            }
        }
        reader.clear();
        self.projection.replay().cut().validate().await?;
        Ok(companions)
    }

    async fn write_companions(
        &self,
        writer: &SseWriter,
        features: SnapshotFeatures,
        companions: SnapshotCompanions,
        unit_end: bool,
    ) -> Result<()> {
        let SnapshotCompanions {
            reasoning,
            tool_coalesce,
            runtime_notes,
        } = companions;
        if features.history_reasoning {
            self.write_reasoning(
                writer,
                reasoning,
                unit_end && !features.tool_coalesce && !features.runtime_notes,
            )
            .await?;
        }
        if features.tool_coalesce {
            writer
                .event(
                    crate::transcript_snapshot::tool_coalesce_event(&tool_coalesce),
                    false,
                    unit_end && !features.runtime_notes,
                )
                .await?;
        }
        if features.runtime_notes {
            writer
                .event(
                    crate::transcript_snapshot::runtime_notes_event(&runtime_notes),
                    false,
                    unit_end,
                )
                .await?;
        }
        Ok(())
    }

    async fn write_reasoning(
        &self,
        writer: &SseWriter,
        reasoning: BTreeMap<String, usize>,
        unit_end: bool,
    ) -> Result<()> {
        writer
            .raw(b"data: {\"type\":\"CUSTOM\",\"name\":\"history_reasoning\",\"value\":{")
            .await?;
        let read_log = !reasoning.is_empty();
        let mut reader = self.projection.reader();
        for (ordinal, (id, index)) in reasoning.into_iter().enumerate() {
            let group = self
                .projection
                .read_group(self.projection.groups()[index], &mut reader)
                .await?;
            let projected = project_message_with_ids(
                &group.message,
                index,
                Some(&group.generated),
                group.is_runtime_note,
            );
            let (_, thoughts) = projected.reasoning.context("Missing fixed-cut reasoning")?;
            if ordinal > 0 {
                writer.raw(b",").await?;
            }
            writer.json(id).await?;
            writer.raw(b":").await?;
            writer.json(thoughts).await?;
        }
        // With no reasoning read, the check after the rows was the last one
        // needed.
        if read_log {
            self.projection.replay().cut().validate().await?;
        }
        writer.raw(b"}}").await?;
        writer.end_event(false, unit_end).await?;
        Ok(())
    }

    /// Preserve last-effective-persisted-ID lookup, not merely the source that
    /// supplied a displayed row (compaction copies and duplicate IDs matter).
    pub(crate) async fn write_attachments(&self, writer: &SseWriter) -> Result<()> {
        let mut last = HashMap::new();
        for entry in self.projection.replay().effective() {
            if let EntryKind::Message {
                id: Some(id),
                has_cid_attachments,
                ..
            } = &entry.kind
            {
                let id = crate::ag_ui_sync::wire_message_id(id);
                if *has_cid_attachments {
                    last.insert(id, entry.source);
                } else {
                    last.remove(&id);
                }
            }
        }
        if last.is_empty() {
            return Ok(());
        }
        let mut reader = self.projection.reader();
        if let Some(compaction) = self.compaction().await? {
            self.write_row_attachment(writer, compaction.message().id(), &last, &mut reader)
                .await?;
        }
        for (index, group) in self.projection.groups().iter().enumerate() {
            let group = self.projection.read_group(*group, &mut reader).await?;
            let projected = project_message_with_ids(
                &group.message,
                index,
                Some(&group.generated),
                group.is_runtime_note,
            );
            drop(group);
            for row in projected.rows {
                self.write_row_attachment(writer, row.id(), &last, &mut reader)
                    .await?;
            }
        }
        Ok(())
    }

    async fn write_row_attachment(
        &self,
        writer: &SseWriter,
        id: &ag_ui_core::types::ids::MessageId,
        last: &HashMap<ag_ui_core::types::ids::MessageId, EntrySource>,
        reader: &mut harnx_runtime::observer_replay::SourceReader,
    ) -> Result<()> {
        if let Some(source) = last.get(id) {
            if let harnx_core::session::SessionLogEntry::Message { content, .. } =
                self.projection.read_source(*source, reader).await?
            {
                if let Some(event) = crate::ag_ui::message_attachments_event(id.clone(), &content) {
                    writer.event(event, false, false).await?;
                }
            }
        }
        Ok(())
    }
}

/// Companion data gathered while snapshot rows stream. Coalescing keys are
/// short bounded digests, so the map grows only with the number of keyed calls.
#[derive(Default)]
struct SnapshotCompanions {
    reasoning: BTreeMap<String, usize>,
    tool_coalesce: crate::history_projection::HistoryToolCoalesce,
    runtime_notes: crate::history_projection::HistoryRuntimeNotes,
}

impl SnapshotCompanions {
    fn collect(
        &mut self,
        features: SnapshotFeatures,
        index: usize,
        projected: &crate::history_projection::ProjectedMessage,
    ) {
        if features.history_reasoning {
            if let Some((id, _)) = &projected.reasoning {
                self.reasoning.insert(id.clone(), index);
            }
        }
        if features.runtime_notes {
            self.runtime_notes
                .extend(projected.runtime_note.iter().cloned());
        }
        if features.tool_coalesce {
            self.tool_coalesce
                .extend(projected.tool_coalesce.iter().cloned());
        }
    }
}
