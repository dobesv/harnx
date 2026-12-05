//! Local output owns event delivery; actors and broadcasts carry only source handles.

mod forward;
mod refresh;
mod stream;

use crate::{
    ag_ui::{AgUiError, SharedLiveStreamGuard},
    ag_ui_lifecycle::LiveStreamGuard,
    local_observer::LocalObserver,
    session_actor_types::{SessionCommand, SessionHandle, SessionState, SubscribeResult},
    sse_output::{self, OutputBudget, OutputStream, SseWriter},
    transcript_snapshot::SnapshotFeatures,
};
use std::{
    io,
    sync::{Arc, Mutex},
};

pub(crate) struct LocalRun {
    pub prompted: bool,
    pub watched_message: Option<String>,
    pub features: SnapshotFeatures,
    pub run_id: String,
    pub thread_id: String,
}

pub(crate) async fn build(
    handle: SessionHandle,
    subscription: SubscribeResult,
    run: LocalRun,
) -> Result<(OutputStream, SharedLiveStreamGuard), AgUiError> {
    preflight_subscription(&subscription).await?;
    let guard = Arc::new(Mutex::new(LiveStreamGuard::default()));
    let delivery_guard = guard.clone();
    let output = sse_output::produce(OutputBudget::default(), move |writer| async move {
        let delivered_seq = initial_delivery_sequence(&subscription, run.prompted);
        let watched_seq = subscription
            .observer
            .as_ref()
            .and_then(|read| read.pending_prompt_seq);
        stream::LocalOutput {
            handle,
            writer,
            run,
            delivered_seq,
            watched_seq,
            previous: subscription.observer.clone(),
            state: crate::ag_ui_events::FirstRunState::AwaitingStarted,
            projected_guard: LiveStreamGuard::default(),
            delivery_guard,
        }
        .run(subscription)
        .await
    });
    Ok((output, guard))
}

fn initial_delivery_sequence(subscription: &SubscribeResult, prompted: bool) -> u64 {
    if prompted {
        0
    } else {
        stream::attached_sequence(subscription)
    }
}

async fn preflight_subscription(subscription: &SubscribeResult) -> Result<(), AgUiError> {
    if let Some(error) = &subscription.observer_error {
        return Err(AgUiError::Internal(error.clone()));
    }
    if let Some(read) = &subscription.observer {
        preflight(read)
            .await
            .map_err(|e| AgUiError::Internal(format!("{e:#}")))?;
    }
    Ok(())
}

async fn preflight(read: &LocalObserver) -> anyhow::Result<()> {
    read.replay.cut().validate().await?;
    if let Ok(source) = read.source() {
        source.preflight().await?;
    }
    Ok(())
}

pub(crate) fn same_incarnation(
    previous: Option<&LocalObserver>,
    read: &LocalObserver,
) -> anyhow::Result<()> {
    if let Some(previous) = previous {
        let old = previous.replay.cut().identity();
        let new = read.replay.cut().identity();
        anyhow::ensure!(
            old.storage_key == new.storage_key
                && old.metadata_created_at == new.metadata_created_at
                && (old.stream_created_at.is_none()
                    || old.stream_created_at == new.stream_created_at),
            harnx_runtime::nats_session_log::ObserverIdentityLost::SessionChanged
        );
    }
    Ok(())
}

async fn hydrate(
    read: &LocalObserver,
    writer: &SseWriter,
    features: SnapshotFeatures,
) -> io::Result<()> {
    if let Ok(source) = read.source() {
        let tokens = source
            .context_usage(&read.base.model)
            .await
            .map_err(io::Error::other)?;
        source
            .write_hydration(writer, features, Some(tokens), Some(read.base.id.clone()))
            .await
    } else {
        for event in crate::transcript_snapshot::HistorySnapshot::default().events_for(features) {
            writer.event(event, false, false).await?;
        }
        write_warnings(writer, &read.warnings(&read.base.id)).await?;
        read.controls()
            .write_controls(writer, None)
            .await
            .map_err(io::Error::other)?;
        writer.end_unit().await
    }
}

async fn write_warnings(writer: &SseWriter, warnings: &[String]) -> io::Result<()> {
    for warning in warnings {
        writer
            .event(
                crate::ag_ui_sync::history_warning_event(warning.clone()),
                false,
                false,
            )
            .await?;
    }
    Ok(())
}

async fn finish(
    writer: &SseWriter,
    state: &SessionState,
    thread_id: &str,
    run_id: &str,
) -> io::Result<()> {
    let result = match state {
        SessionState::AwaitingApproval { pending } => {
            Some(serde_json::json!({ "outcome": pending.metadata }))
        }
        _ => None,
    };
    writer
        .framed(
            crate::ag_ui_events::frame_run_finished_event(thread_id, run_id, result),
            true,
            true,
        )
        .await
}

async fn observe(handle: &SessionHandle) -> io::Result<SubscribeResult> {
    let (reply, response) = tokio::sync::oneshot::channel();
    handle
        .tx
        .send(SessionCommand::Observe { reply })
        .await
        .map_err(io::Error::other)?;
    response.await.map_err(io::Error::other)
}
