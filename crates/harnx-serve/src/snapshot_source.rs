//! Payload-light snapshot handle for observer attach and refresh writers.

mod controls;
pub(crate) use controls::ControlSource;
mod write;

use crate::{
    ag_ui::SharedLiveStreamGuard,
    sse_output::{self, OutputBudget, OutputStream},
    transcript_snapshot::{SessionCompaction, SnapshotFeatures},
};
use anyhow::{Context, Result};
use harnx_core::{compaction_summary::display_summary, session::SessionLogEntry};
use harnx_runtime::observer_replay::{EntrySource, ProjectionPlan, ReplayPlan};
use std::sync::Arc;

/// No Session, HistorySnapshot, messages, summaries or serialized bodies retained.
/// Clones share metadata. Callers authorize/capture the cut before construction.
// qual:allow(srp, god_struct) reason: "one-field handle owns preparation and streaming of the same immutable cut"
#[derive(Clone)]
pub(crate) struct SnapshotSource {
    projection: Arc<ProjectionPlan>,
}

impl SnapshotSource {
    pub(crate) async fn prepare(
        replay: Arc<ReplayPlan>,
        preserve_pending: bool,
        ignore_system: bool,
    ) -> Result<Self> {
        let projection =
            Arc::new(ProjectionPlan::prepare(replay, preserve_pending, ignore_system).await?);
        report_resources(&projection);
        let source = Self { projection };
        // Without a compaction summary read from the log, the replay's own
        // identity check was the last one needed.
        let Some(_) = source.check_projection().await? else {
            return Ok(source);
        };
        source.projection.replay().cut().validate().await?;
        Ok(source)
    }

    pub(crate) fn projection(&self) -> &Arc<ProjectionPlan> {
        &self.projection
    }

    /// Run before returning a response (or choosing a pre-event refresh fallback).
    /// Later read failures belong to the fallible body, even on its first poll.
    pub(crate) async fn preflight(&self) -> Result<()> {
        self.check_projection().await?;
        self.projection.replay().cut().validate().await
    }

    /// Returns the compaction summary, the one check that reads the log.
    async fn check_projection(&self) -> Result<Option<SessionCompaction>> {
        // Full observer loading rejects raw Unknown and invalid worker rows even
        // when default_view would hide them behind compaction.
        let _ = self.projection.warning_messages("")?;
        self.compaction().await
    }

    /// Remote refresh may reuse only the previous validated cut, never a newer
    /// tail. Select this before writing any replacement bytes. Local callers keep
    /// their existing completion-only error branch instead of using this helper.
    // qual:allow(iosp) — One pre-event decision validates candidate coverage and falls back only under the old identity and receipt prefix.
    pub(crate) async fn refresh_or_fallback(
        candidate: Result<Self>,
        previous: &Self,
        through_seq: u64,
    ) -> Result<Self> {
        let candidate = async {
            let source = candidate?;
            let old = previous.projection.replay().cut().identity();
            let new = source.projection.replay().cut().identity();
            anyhow::ensure!(old.admits(new), "Refresh changed observer incarnation");
            anyhow::ensure!(
                source.projection.replay().cut().upper_sequence() <= through_seq,
                "Refresh exceeds advisory cut"
            );
            source.preflight().await?;
            Ok(source)
        }
        .await;
        match candidate {
            Ok(source) => Ok(source),
            Err(error) => {
                let mut reader = previous.projection.reader();
                // Validate old references before rediscovery can reinterpret a
                // vanished row as a retention hole. Payloads are released here.
                for descriptor in previous
                    .projection
                    .replay()
                    .raw()
                    .iter()
                    .filter(|entry| entry.source.sequence() <= through_seq)
                {
                    reader.read_descriptor(descriptor).await.with_context(|| {
                        format!(
                            "Previous snapshot source unavailable after refresh failed: {error}"
                        )
                    })?;
                }
                if previous.projection.replay().cut().upper_sequence() > through_seq {
                    let cut = previous
                        .projection
                        .replay()
                        .cut()
                        .capture_prefix(through_seq)
                        .await?;
                    let replay = Arc::new(ReplayPlan::discover(cut).await?);
                    anyhow::ensure!(
                        replay.raw().iter().map(|entry| entry.source).eq(previous
                            .projection
                            .replay()
                            .raw()
                            .iter()
                            .filter(|entry| entry.source.sequence() <= through_seq)
                            .map(|entry| entry.source)),
                        "Previous snapshot prefix changed during fallback discovery"
                    );
                    return Self::prepare(
                        replay,
                        previous.projection.preserve_pending(),
                        previous.projection.ignore_system(),
                    )
                    .await;
                }
                previous.preflight().await?;
                Ok(previous.clone())
            }
        }
    }

    pub(crate) async fn compaction(&self) -> Result<Option<SessionCompaction>> {
        let Some(layout) = &self.projection.replay().metadata().compaction else {
            return Ok(None);
        };
        let mut reader = self.projection.reader();
        let entry = self
            .projection
            .read_source(EntrySource::Raw(layout.compaction_seq), &mut reader)
            .await?;
        let SessionLogEntry::Compress { prompt } = entry else {
            anyhow::bail!("Observer compaction source changed");
        };
        Ok(Some(SessionCompaction {
            message_id: crate::ag_ui_sync::wire_message_id(&format!(
                "compaction:{}",
                layout.compaction_seq
            ))
            .to_string(),
            compaction_seq: layout.compaction_seq,
            summary: display_summary(&prompt).to_owned(),
            from_seq: layout.from_seq,
            to_seq: layout.to_seq,
            kept_count: layout.kept_count,
            earlier_compaction: layout.earlier_compaction,
        }))
    }

    /// One writer owns the entire replacement and negotiated companion decision.
    /// Initial attach passes no guard; live replacement closes forwarded opens
    /// before start/snapshot when runtime-notes is enabled; legacy streams close
    /// after session_compaction and before MESSAGES_SNAPSHOT.
    pub(crate) fn stream(
        &self,
        features: SnapshotFeatures,
        guard: Option<SharedLiveStreamGuard>,
        budget: OutputBudget,
    ) -> OutputStream {
        let source = self.clone();
        sse_output::produce(budget, move |writer| async move {
            source
                .write(&writer, features, guard)
                .await
                .map_err(std::io::Error::other)
        })
    }

    /// Initial/completion hydration adds existing attachment and control sidecars.
    /// Compaction refreshes use `stream` and do not replay unrelated controls.
    /// Keep all hydration obligations in one shutdown decision, matching the
    /// previous atomic attach frame. A snapshot alone doesn't deliver controls.
    // qual:test_helper -- tested staged interface; T4/T5 add production callers.
    pub(crate) fn hydration_stream(
        &self,
        features: SnapshotFeatures,
        tokens: Option<crate::ag_ui::UsageContextSnapshot>,
        warning_session: Option<String>,
        budget: OutputBudget,
    ) -> OutputStream {
        let source = self.clone();
        sse_output::produce(budget, move |writer| async move {
            source
                .write_hydration(&writer, features, tokens, warning_session)
                .await
        })
    }

    pub(crate) async fn write_hydration(
        &self,
        writer: &crate::sse_output::SseWriter,
        features: SnapshotFeatures,
        tokens: Option<crate::ag_ui::UsageContextSnapshot>,
        warning_session: Option<String>,
    ) -> std::io::Result<()> {
        self.write_hydration_with(writer, features, warning_session, || async { Ok(tokens) })
            .await
    }

    /// Like `write_hydration`, but counts the context tokens after the
    /// snapshot rows and attachments are written, so the token pass doesn't
    /// delay the first snapshot byte. Only the controls need the figure.
    pub(crate) async fn write_hydration_for_model(
        &self,
        writer: &crate::sse_output::SseWriter,
        features: SnapshotFeatures,
        model: &harnx_core::model::Model,
        warning_session: Option<String>,
    ) -> std::io::Result<()> {
        self.write_hydration_with(writer, features, warning_session, || async {
            let usage = self
                .context_usage(model)
                .await
                .map_err(std::io::Error::other)?;
            // The token pass read the log after the rows were checked.
            self.projection
                .replay()
                .cut()
                .validate()
                .await
                .map_err(std::io::Error::other)?;
            Ok(Some(usage))
        })
        .await
    }

    async fn write_hydration_with<F, Fut>(
        &self,
        writer: &crate::sse_output::SseWriter,
        features: SnapshotFeatures,
        warning_session: Option<String>,
        tokens: F,
    ) -> std::io::Result<()>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<
            Output = std::io::Result<Option<crate::ag_ui::UsageContextSnapshot>>,
        >,
    {
        self.write_replacement(writer, features, None, false)
            .await
            .map_err(std::io::Error::other)?;
        if let Some(name) = warning_session {
            for warning in self
                .projection
                .warning_messages(&name)
                .map_err(std::io::Error::other)?
            {
                writer
                    .event(
                        crate::ag_ui_sync::history_warning_event(warning),
                        false,
                        false,
                    )
                    .await?;
            }
        }
        self.write_attachments(writer)
            .await
            .map_err(std::io::Error::other)?;
        let tokens = tokens().await?;
        self.write_controls(writer, tokens.as_ref())
            .await
            .map_err(std::io::Error::other)?;
        writer.end_unit().await
    }

    pub(crate) async fn context_usage(
        &self,
        model: &harnx_core::model::Model,
    ) -> Result<crate::ag_ui::UsageContextSnapshot> {
        let tokens = self
            .projection
            .context_tokens(model)
            .await
            .context("Observer token context")?;
        Ok(crate::ag_ui::UsageContextSnapshot::from_tokens(
            tokens,
            model.max_input_tokens(),
        ))
    }
}

#[cfg(test)]
mod tests;

impl SnapshotSource {
    pub(crate) async fn contains_message_id(
        &self,
        id: &ag_ui_core::types::ids::MessageId,
    ) -> Result<bool> {
        use harnx_runtime::observer_replay::{EntryKind, MessageGroup};
        let mut reader = self.projection.reader();
        for (index, group) in self.projection.groups().iter().enumerate() {
            let candidates: &[usize] = match group {
                MessageGroup::Message(row) => std::slice::from_ref(row),
                MessageGroup::Round { calls, .. } => std::slice::from_ref(calls),
            };
            let possible = candidates.iter().any(|row| {
                let descriptor = &self.projection.entries()[*row];
                let persisted = match &descriptor.kind {
                    EntryKind::Message { id, .. } => id.as_deref(),
                    _ => None,
                };
                persisted
                    .into_iter()
                    .chain(std::iter::once(descriptor.generated.message.as_str()))
                    .chain(std::iter::once(descriptor.generated.runtime_note.as_str()))
                    .chain(descriptor.generated.tool_results.iter().map(String::as_str))
                    .any(|candidate| crate::ag_ui_sync::wire_message_id(candidate) == *id)
            });
            if possible {
                let group = self.projection.read_group(*group, &mut reader).await?;
                if crate::history_projection::project_message_with_ids(
                    &group.message,
                    index,
                    Some(&group.generated),
                    group.is_runtime_note,
                )
                .rows
                .iter()
                .any(|row| row.id() == id)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

fn report_resources(projection: &ProjectionPlan) {
    if log::log_enabled!(target: "harnx_observer_resources", log::Level::Debug) {
        let replay = projection.replay();
        let replay_bytes = replay.metadata_bytes();
        let projection_bytes = projection.metadata_bytes();
        let control_identity_bytes = replay.control_identity_bytes();
        let control_bytes =
            harnx_runtime::observer_replay::resources::serialized_bytes(replay.metadata())
                .unwrap_or_default();
        log::debug!(target: "harnx_observer_resources", "observer_resource raw_rows={} metadata_bytes={replay_bytes} projection_bytes={projection_bytes} serialized_metadata_bytes={control_bytes} control_identity_bytes={control_identity_bytes}", replay.raw().len());
    }
}
