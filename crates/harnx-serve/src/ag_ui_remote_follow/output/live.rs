use super::{forward, Fence, Output};
use crate::ag_ui::AgUiSink;
use ag_ui_core::event::Event;
use harnx_core::event::{AgentEvent, AgentEventSink, SessionEvent};
use std::io;

impl Output {
    // qual:allow(complexity, error_handling) reason: "Poisoned delivery or credit state is fatal; never continue with a partially changed output fence."
    pub(super) async fn drain(&mut self) -> io::Result<()> {
        let (tx, mut mapped) = tokio::sync::mpsc::unbounded_channel();
        // Synchronous mapping is drained after EACH envelope, never a producer
        // hop. Its payload floor is one mapped envelope, not the transcript.
        let sink = AgUiSink::new_for_remote_follow(tx, ag_ui_core::types::ids::MessageId::random());
        let mut previous = self.initial.source().ok().cloned();
        while let Some(item) = self.rx.recv().await {
            let fence = (
                self.delivery.clone(),
                self.live.clone(),
                item.advisory.after_seq,
                item.ordinal,
            );
            let (state, live, after, ordinal) = fence.clone();
            if !self
                .writer
                .admit_unit(move || {
                    state
                        .lock()
                        .expect("remote delivery")
                        .eligible(&live, after, ordinal)
                })
                .await?
            {
                continue;
            }
            match item.advisory.event {
                AgentEvent::Session(completed @ SessionEvent::CompactingCompleted { .. }) => {
                    self.compaction(completed, item.advisory.after_seq, fence, &mut previous)
                        .await?;
                }
                event => {
                    self.envelope(event, item.advisory.after_seq, fence, &sink, &mut mapped)
                        .await?;
                }
            }
            // Credit includes mapping, companions and delimiter delivery.
            drop(item._credit);
        }
        Ok(())
    }

    // qual:allow(complexity, error_handling) reason: "Poisoned delivery or credit state is fatal; never continue with a partially changed output fence."
    async fn envelope(
        &self,
        event: AgentEvent,
        after: u64,
        fence: Fence,
        sink: &AgUiSink,
        mapped: &mut tokio::sync::mpsc::UnboundedReceiver<Event>,
    ) -> io::Result<()> {
        sink.emit(event);
        let mut fence = Some(fence);
        let mut accepted = true;
        while let Ok(event) = mapped.try_recv() {
            if !accepted {
                continue;
            }
            for event in self.run.features.expand_live_event(event) {
                // Suppressed orphans don't consume first-frame
                // admission for later events from this envelope.
                accepted = forward(&self.writer, event, &self.guard, &mut fence).await?;
                if !accepted {
                    break;
                }
            }
        }
        if accepted {
            self.writer.end_unit().await?;
            self.writer.delivered().await?;
            if fence.is_none() {
                let mut state = self.delivery.lock().expect("remote delivery");
                state.delivered_sequence = state.delivered_sequence.max(after);
            }
        }
        Ok(())
    }
}
