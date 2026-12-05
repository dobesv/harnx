use super::SessionActor;
use harnx_runtime::{ApprovalRef, HitlDecisionOutcome};

type Reply = tokio::sync::oneshot::Sender<Result<HitlDecisionOutcome, String>>;

impl SessionActor {
    pub(super) fn answer_hitl_exact(
        &self,
        request: ApprovalRef,
        approved: bool,
        note: Option<String>,
        reply: Reply,
    ) {
        let context = self.control_context();
        // Waiting for worker control acknowledgements must not hold the actor
        // mailbox or block cancellation/subscriptions on the child session.
        tokio::spawn(async move {
            let result = async {
                let session = context.open().await?;
                session
                    .decide_hitl_approval_for(&request, approved, note)
                    .await
            }
            .await
            .map_err(|error: anyhow::Error| format!("{error:#}"));
            let _ = reply.send(result);
        });
    }
}
