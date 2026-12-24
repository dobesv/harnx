//! Replies to one interaction decision, whichever send they answer.

use super::CONTROL_ACK_ATTEMPT_TIMEOUT;
use crate::interactions::InteractionDecisionOutcome;
use anyhow::Result;
use bytes::Bytes;
use futures_util::StreamExt;

/// The worker's answer to one send of a decision.
pub(super) struct DecisionReply {
    pub outcome: InteractionDecisionOutcome,
    /// Whether it answers a later send than the first.
    to_resend: bool,
}

impl DecisionReply {
    /// Whether an "already applied" or "after complete" may be about this
    /// call's own answer. The worker handles sends in order, so an earlier
    /// send may have recorded the answer, and the round may even have ended on
    /// it, without its reply arriving, for example because the worker was
    /// replaced in between.
    pub(super) fn may_name_own_answer(&self) -> bool {
        self.to_resend
            && matches!(
                self.outcome,
                InteractionDecisionOutcome::AlreadyApplied
                    | InteractionDecisionOutcome::AfterComplete
            )
    }
}

/// One inbox for every send of a decision. A worker that takes longer than
/// one attempt still gets its reply to the first send read, rather than only
/// its reply to the resend, which finds the first one's answer recorded.
pub(super) struct DecisionReplies {
    client: async_nats::Client,
    inbox: String,
    messages: async_nats::Subscriber,
    sends: u32,
}

impl DecisionReplies {
    pub(super) async fn subscribe(client: &async_nats::Client) -> Result<Self> {
        let inbox = client.new_inbox();
        Ok(Self {
            client: client.clone(),
            messages: client.subscribe(format!("{inbox}.*")).await?,
            inbox,
            sends: 0,
        })
    }

    fn reply_subject(&self, send: u32) -> String {
        format!("{}.{send}", self.inbox)
    }

    /// Send the command and wait one attempt for a reply to this or any
    /// earlier send. `None`: no reply yet, or nobody is listening.
    pub(super) async fn send(&mut self, subject: String, payload: Bytes) -> Option<DecisionReply> {
        self.sends += 1;
        let reply_to = self.reply_subject(self.sends);
        self.client
            .publish_with_reply(subject, reply_to, payload)
            .await
            .ok()?;
        tokio::time::timeout(CONTROL_ACK_ATTEMPT_TIMEOUT, self.next())
            .await
            .ok()?
    }

    async fn next(&mut self) -> Option<DecisionReply> {
        let message = self.messages.next().await?;
        // A no-responders status has no payload, so it reads as no reply.
        let outcome = serde_json::from_slice(&message.payload).ok()?;
        Some(DecisionReply {
            outcome,
            to_resend: message.subject.as_str() != self.reply_subject(1),
        })
    }
}
