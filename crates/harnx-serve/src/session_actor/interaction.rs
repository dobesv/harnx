use super::{control::ControlContext, SessionActor};
use harnx_core::interaction::InteractionResponse;
use harnx_runtime::interactions::InteractionDecisionOutcome;

type DecisionReply = tokio::sync::oneshot::Sender<Result<InteractionDecisionOutcome, String>>;

impl SessionActor {
    pub(super) fn broadcast_pending_interaction(&self) {
        if let Some(read) = &self.observer {
            self.broadcast_tx
                .output(crate::local_events::LocalEvent::Interaction(read.clone()));
        }
    }

    pub(super) fn answer_interaction(
        &self,
        interaction_id: String,
        request_seq: u64,
        response: InteractionResponse,
        reply: DecisionReply,
    ) {
        let context = self.control_context();
        let events = self.broadcast_tx.clone();
        // Worker startup/control acknowledgements must not hold the actor mailbox:
        // Cancel, attach and other decisions remain responsive during this wait.
        tokio::spawn(async move {
            let result = route_decision(&context, &interaction_id, request_seq, &response)
                .await
                .map_err(|error| format!("{error:#}"));
            if result.as_ref().is_ok_and(|outcome| outcome.is_applied()) {
                broadcast_latest(&context, &events).await;
            }
            let _ = reply.send(result);
        });
    }
}

async fn route_decision(
    context: &ControlContext,
    interaction_id: &str,
    request_seq: u64,
    response: &InteractionResponse,
) -> anyhow::Result<InteractionDecisionOutcome> {
    let session = context.open().await?;
    session
        .decide_interaction(interaction_id, request_seq, response)
        .await
}

async fn broadcast_latest(
    context: &ControlContext,
    events: &crate::local_events::LocalEventSender,
) {
    let result = async {
        if let Some(read) = &context.observer {
            read.replay.cut().validate().await?;
        }
        let read = crate::local_observer::LocalObserver::load(
            &context.config.base_config,
            &context.key,
            None,
        )
        .await?;
        crate::ag_ui_local::same_incarnation(context.observer.as_deref(), &read)?;
        Ok::<_, anyhow::Error>(read)
    }
    .await;
    match result {
        Ok(read) => events.output(crate::local_events::LocalEvent::Interaction(
            std::sync::Arc::new(read),
        )),
        Err(error) => log::warn!("cannot refresh interaction after response: {error:#}"),
    }
}
