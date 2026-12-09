use super::*;
use crate::local_events::LocalEvent;
use harnx_core::event::{AgentEvent, AgentEventSink, SessionEvent};

struct TurnEventSender {
    sink: Arc<BroadcastEventSender>,
    tx: crate::local_events::LocalEventSender,
    config: GlobalConfig,
    key: SessionKey,
}

impl AgentEventSink for TurnEventSender {
    fn emit(&self, event: AgentEvent) {
        if let AgentEvent::Session(completed @ SessionEvent::CompactingCompleted { .. }) = event {
            // Preserve the synchronous frontend boundary, including its empty
            // prefix on real-worker follows. A later broker tail isn't this receipt.
            let through_seq = self
                .config
                .read()
                .session
                .as_ref()
                .map(|s| s.next_seq() as u64);
            self.tx.output(LocalEvent::Compaction {
                key: self.key.clone(),
                config: self.config.clone(),
                through_seq,
                completed,
            });
        } else {
            self.sink.emit(event);
        }
    }
}

impl harnx_runtime::nats_session::ObservedEventSink for TurnEventSender {
    fn emit_observed(
        &self,
        envelope: harnx_runtime::nats_event_sink::AdvisoryEnvelope,
        live: harnx_runtime::nats_event_sink::LiveEventState,
    ) {
        let _scope = self
            .sink
            .tx
            .advisory_scope(crate::local_events::AdvisoryStamp {
                after_seq: envelope.after_seq,
                live,
            });
        self.emit(envelope.event);
    }
}

/// Ordinary output and lightweight barriers enter the same bounded broadcast
/// synchronously, before the actor can publish its terminal.
pub(super) fn turn_event_sink(
    params: &ActorTurnParams,
) -> Arc<dyn harnx_runtime::nats_session::ObservedEventSink> {
    Arc::new(TurnEventSender {
        sink: params.sink.clone(),
        tx: params.event_tx.clone(),
        config: params.prompt_config.clone(),
        key: params.key.clone(),
    })
}

#[cfg(test)]
mod tests;
