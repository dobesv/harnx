mod hydration;
mod live;
#[cfg(test)]
mod tests;
use super::{queue, remote_terminal_frame, Delivery, Run};
use crate::{ag_ui::SharedLiveStreamGuard, local_observer::LocalObserver};
use crate::{
    ag_ui_events::frame_guarded_live_event, ag_ui_lifecycle::LiveStreamGuard,
    snapshot_source::SnapshotSource, sse_output::SseWriter,
};
use ag_ui_core::event::Event;
use harnx_core::event::SessionEvent;
use harnx_runtime::nats_event_sink::LiveEventState;
use hydration::{compacted, hydrate, refresh};
use std::io;
use std::sync::{Arc, Mutex};

pub(super) struct Output {
    pub writer: SseWriter,
    pub rx: tokio::sync::mpsc::Receiver<queue::Envelope>,
    pub initial: Arc<LocalObserver>,
    pub run: Arc<Run>,
    pub delivery: Arc<Mutex<Delivery>>,
    pub live: LiveEventState,
    pub guard: SharedLiveStreamGuard,
    pub already_settled: bool,
}

impl Output {
    pub async fn write(mut self) -> io::Result<()> {
        self.initial().await?;
        self.drain().await?;
        self.finish().await
    }

    // qual:allow(complexity, error_handling) reason: "Poisoned delivery or credit state is fatal; never continue with a partially changed output fence."
    async fn initial(&self) -> io::Result<()> {
        self.writer
            .framed(
                crate::ag_ui_sync::frame_run_boundary_event(
                    "RUN_STARTED",
                    &self.run.thread_id,
                    &self.run.run_id,
                )
                .into(),
                false,
                true,
            )
            .await?;
        self.writer
            .event(
                crate::ag_ui_attach::session_attach_boundary_event(
                    self.initial.replay.cut().retained_tail(),
                ),
                false,
                true,
            )
            .await?;
        if !self.already_settled {
            hydrate(&self.writer, &self.initial, &self.run, None, false).await?;
            self.writer.delivered().await?;
            self.delivery
                .lock()
                .expect("remote delivery")
                .delivered_sequence = self.initial.replay.cut().retained_tail();
        }
        Ok(())
    }

    // qual:allow(complexity, error_handling) reason: "Poisoned delivery or credit state is fatal; never continue with a partially changed output fence."
    async fn compaction(
        &self,
        completed: SessionEvent,
        after: u64,
        fence: Fence,
        previous: &mut Option<SnapshotSource>,
    ) -> io::Result<()> {
        let candidate = compacted(&self.run, &self.initial, after).await;
        let replacement = match refresh(candidate, previous.as_ref(), after).await {
            Ok(source) => Some(source),
            Err(error) => {
                log::warn!("Failed to refresh compacted transcript: {error:#}");
                None
            }
        };
        let compaction = replacement.as_ref().and_then(|(_, marker)| marker.as_ref());
        let event = crate::ag_ui::compacting_completed_event(completed, compaction);
        if !forward(&self.writer, event, &self.guard, &mut Some(fence)).await? {
            return Ok(());
        }
        if let Some((source, compaction)) = replacement {
            // Pre-event reads chose source and marker. Later failures belong
            // to the body, never a second successful fallback replacement.
            source
                .write_replacement_with_compaction(
                    &self.writer,
                    self.run.features,
                    Some(self.guard.clone()),
                    false,
                    compaction,
                )
                .await
                .map_err(io::Error::other)?;
            self.writer.end_unit().await?;
            self.writer.delivered().await?;
            let mut state = self.delivery.lock().expect("remote delivery");
            state.delivered_sequence = state
                .delivered_sequence
                .max(source.projection().replay().cut().retained_tail());
            *previous = Some(source);
        } else {
            self.writer.end_unit().await?;
        }
        Ok(())
    }

    // qual:allow(complexity, error_handling) reason: "Poisoned delivery or credit state is fatal; never continue with a partially changed output fence."
    async fn finish(&self) -> io::Result<()> {
        let settlement = self
            .delivery
            .lock()
            .expect("remote delivery")
            .settlement
            .clone()
            .ok_or_else(|| io::Error::other("Remote arbiter stopped without a terminal"))?;
        if let Some(replay) = settlement.hydration {
            let read =
                LocalObserver::from_replay(replay, self.initial.base.clone(), false, None, None)
                    .await
                    .map_err(io::Error::other)?;
            hydrate(
                &self.writer,
                &read,
                &self.run,
                Some(self.guard.clone()),
                true,
            )
            .await?;
        }
        self.writer.delivered().await?;
        let closes = self
            .guard
            .lock()
            .expect("live stream guard")
            .finalize_open_lifecycles();
        self.writer.framed(closes, false, true).await?;
        self.writer
            .framed(
                remote_terminal_frame(settlement.terminal, &self.run.thread_id, &self.run.run_id),
                true,
                true,
            )
            .await
    }
}

type Fence = (Arc<Mutex<Delivery>>, LiveEventState, u64, u64);

/// Guard changes only on delimiter delivery. All frames mapped from an accepted
/// envelope finish in the same unit, even when cancellation arrives mid-unit.
// qual:allow(complexity, error_handling) reason: "Poisoned delivery or credit state is fatal; never continue with a partially changed output fence."
async fn forward(
    writer: &SseWriter,
    event: Event,
    guard: &SharedLiveStreamGuard,
    fence: &mut Option<Fence>,
) -> io::Result<bool> {
    if let Some((delivery, live, after, ordinal)) = fence.as_ref() {
        if !delivery
            .lock()
            .expect("remote delivery")
            .eligible(live, *after, *ordinal)
        {
            return Ok(false);
        }
    }
    let mut projected: LiveStreamGuard = guard.lock().expect("live stream guard").clone();
    let Some(bytes) = frame_guarded_live_event(event, &mut projected) else {
        return Ok(true);
    };
    let guard = guard.clone();
    let delivered = move || {
        *guard.lock().expect("live stream guard") = projected;
    };
    let accepted = if let Some((delivery, live, after, ordinal)) = fence.take() {
        writer
            .framed_checked(
                bytes,
                false,
                false,
                move || {
                    delivery
                        .lock()
                        .expect("remote delivery")
                        .eligible(&live, after, ordinal)
                },
                delivered,
            )
            .await?
    } else {
        writer
            .framed_on_delivery(bytes, false, false, delivered)
            .await?;
        true
    };
    writer.delivered().await?;
    Ok(accepted)
}
