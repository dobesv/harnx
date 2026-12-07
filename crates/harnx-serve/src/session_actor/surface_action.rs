//! Surface action routing for the serve session actor (plan T5.1).

use super::SessionActor;
use harnx_runtime::surfaces::{SurfaceActionOutcome, SurfaceActionSubmission};

type SurfaceActionReply = tokio::sync::oneshot::Sender<Result<SurfaceActionOutcome, String>>;

impl SessionActor {
    pub(super) fn answer_surface_action(
        &self,
        submission: SurfaceActionSubmission,
        reply: SurfaceActionReply,
    ) {
        let context = self.control_context();
        // A direct tool target runs through the operator RPC inside the
        // worker, which can take minutes; the actor mailbox must stay
        // responsive to prompts and cancels meanwhile.
        tokio::spawn(async move {
            let result = route_surface_action(&context, &submission)
                .await
                .map_err(|error| format!("{error:#}"));
            let _ = reply.send(result);
        });
    }
}

async fn route_surface_action(
    context: &super::control::ControlContext,
    submission: &SurfaceActionSubmission,
) -> anyhow::Result<SurfaceActionOutcome> {
    context
        .open()
        .await?
        .submit_surface_action(submission)
        .await
}

#[cfg(test)]
mod tests;
