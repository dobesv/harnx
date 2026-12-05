use super::{io, stream};
use crate::ag_ui_events::LiveEventContext;
use ag_ui_core::event::Event;

struct ForwardUnit {
    terminal: bool,
    unit_end: bool,
    advisory: Option<(crate::local_events::AdvisoryStamp, u64)>,
}

impl stream::LocalOutput {
    // qual:allow(complexity, error_handling) reason: "A poisoned lifecycle guard cannot safely resume a partial SSE unit; panic aborts the producer body."
    async fn forward_unit(&mut self, event: Event, unit: ForwardUnit) -> io::Result<()> {
        let ForwardUnit {
            terminal,
            unit_end,
            advisory,
        } = unit;
        let previous_state = self.state;
        let previous_guard = self.projected_guard.clone();
        if let Some(bytes) = crate::ag_ui_events::frame_live_event(
            event,
            &mut self.state,
            &mut self.projected_guard,
            LiveEventContext {
                thread_id: &self.run.thread_id,
                run_id: &self.run.run_id,
            },
        ) {
            let next = self.projected_guard.clone();
            let delivered = self.delivery_guard.clone();
            let record_delivery = move || {
                *delivered.lock().expect("live stream guard") = next;
            };
            if let Some((stamp, delivered_seq)) = advisory {
                let admitted = self
                    .writer
                    .framed_checked(
                        bytes,
                        terminal,
                        unit_end,
                        move || {
                            stamp
                                .live
                                .should_render_after(stamp.after_seq, delivered_seq)
                        },
                        record_delivery,
                    )
                    .await?;
                if !admitted {
                    self.state = previous_state;
                    self.projected_guard = previous_guard;
                }
            } else {
                self.writer
                    .framed_on_delivery(bytes, terminal, unit_end, record_delivery)
                    .await?;
            }
        }
        Ok(())
    }
}

impl stream::LocalOutput {
    pub async fn forward(
        &mut self,
        event: Event,
        stamp: Option<crate::local_events::AdvisoryStamp>,
    ) -> io::Result<bool> {
        let terminal = matches!(event, Event::RunFinished(_) | Event::RunError(_));
        let expanded: Vec<_> = self.run.features.expand_live_event(event).collect();
        let count = expanded.len();
        for (index, event) in expanded.into_iter().enumerate() {
            self.forward_unit(
                event,
                ForwardUnit {
                    terminal,
                    unit_end: index + 1 == count,
                    advisory: stamp.clone().map(|stamp| (stamp, self.delivered_seq)),
                },
            )
            .await?;
        }
        Ok(terminal)
    }
}

#[cfg(test)]
mod tests;
