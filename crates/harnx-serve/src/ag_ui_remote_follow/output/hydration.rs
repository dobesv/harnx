use super::{forward, LocalObserver, Run, SharedLiveStreamGuard, SnapshotSource, SseWriter};
use crate::transcript_snapshot::SessionCompaction;
use anyhow::Result;
use std::io;

pub(super) async fn hydrate(
    writer: &SseWriter,
    read: &LocalObserver,
    run: &Run,
    guard: Option<SharedLiveStreamGuard>,
    completion: bool,
) -> io::Result<()> {
    if completion {
        read.source().map_err(io::Error::other)?;
    }
    if let Ok(source) = read.source() {
        source
            .write_replacement(writer, run.features, guard, false)
            .await
            .map_err(io::Error::other)?;
        if !completion {
            warnings(writer, read, run).await?;
        }
        source
            .write_attachments(writer)
            .await
            .map_err(io::Error::other)?;
        // Counted after the snapshot rows so the pass doesn't delay them.
        let usage = if completion {
            let usage = source
                .context_usage(&read.base.model)
                .await
                .map_err(io::Error::other)?;
            // The token pass read the log after the rows were checked.
            read.replay
                .cut()
                .validate()
                .await
                .map_err(io::Error::other)?;
            Some(usage)
        } else {
            None
        };
        source
            .write_controls(writer, usage.as_ref())
            .await
            .map_err(io::Error::other)?;
    } else {
        for event in crate::transcript_snapshot::HistorySnapshot::default().events_for(run.features)
        {
            if let Some(guard) = &guard {
                forward(writer, event, guard, &mut None).await?;
            } else {
                writer.ag_ui_event(event, false, false).await?;
            }
        }
        if !completion {
            warnings(writer, read, run).await?;
        }
        read.controls()
            .write_controls(writer, None)
            .await
            .map_err(io::Error::other)?;
    }
    writer.end_unit().await
}

async fn warnings(writer: &SseWriter, read: &LocalObserver, run: &Run) -> io::Result<()> {
    for warning in read.warnings(run.key.session()) {
        writer
            .event(
                crate::ag_ui_sync::history_warning_event(warning),
                false,
                false,
            )
            .await?;
    }
    Ok(())
}

pub(super) async fn compacted(
    run: &Run,
    initial: &LocalObserver,
    through: u64,
) -> Result<SnapshotSource> {
    initial.replay.cut().validate().await?;
    let read = LocalObserver::load(&run.config, &run.key, Some(through)).await?;
    crate::ag_ui_local::same_incarnation(Some(initial), &read)?;
    SnapshotSource::prepare(read.replay, true, !read.base.agent_instructions.is_empty()).await
}

// qual:allow(iosp) — Candidate and marker fallback form one pre-event transaction under the old validated cut.
pub(super) async fn refresh(
    candidate: Result<SnapshotSource>,
    previous: Option<&SnapshotSource>,
    through: u64,
) -> Result<(SnapshotSource, Option<SessionCompaction>)> {
    let source = if let Some(previous) = previous {
        SnapshotSource::refresh_or_fallback(candidate, previous, through).await?
    } else {
        candidate?
    };
    match source.compaction().await {
        Ok(marker) => Ok((source, marker)),
        Err(error) => {
            let previous = previous.ok_or(error)?;
            let source = SnapshotSource::refresh_or_fallback(
                Err(anyhow::anyhow!("Compaction marker unavailable")),
                previous,
                through,
            )
            .await?;
            let marker = source.compaction().await?;
            Ok((source, marker))
        }
    }
}
