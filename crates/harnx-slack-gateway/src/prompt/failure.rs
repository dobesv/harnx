// SPDX-License-Identifier: MIT OR Apache-2.0

//! Why a DM couldn't be handled, and what the person hears about it.

use super::DmHandler;
use crate::{
    causes::causes,
    inbox::{Attempt, DmEvent, Handled},
    sign::{self, SignTimings},
    slack::SlackFailure,
};

const NOT_STORED: &str = "I couldn't pass your message on. Please send it again.";
const STORED: &str =
    "I saved your message, but couldn't start the agent. Send me another message to try again.";
const UNKNOWN: &str =
    "I'm not sure your message got through. Check the thread before you send it again.";

/// Its text is for the log, and has nothing from a message.
#[derive(Debug, thiserror::Error)]
pub(super) enum Failure {
    /// This run didn't add the prompt, or doesn't know that it did.
    #[error("{}", causes(.0))]
    Unstored(#[from] anyhow::Error),
    /// The prompt is in the session, but no worker was told. It runs with the session's next
    /// prompt, so sending it again would give it to the agent twice.
    #[error("{}", causes(.0))]
    Unstarted(anyhow::Error),
    /// Slack didn't take the answer to a message that isn't for an agent.
    #[error("can't post the answer: {0}")]
    Unanswered(SlackFailure),
}

impl DmHandler {
    pub(super) async fn give_up(
        &self,
        event: &DmEvent,
        attempt: Attempt,
        failure: Failure,
    ) -> Handled {
        log::warn!("can't handle the DM {}: {failure}", event.event_id);
        if attempt == Attempt::Normal {
            return Handled::Retry;
        }
        if let Some(notice) = self.last_words(event, &failure).await {
            self.notify(event, notice).await;
            sign::end(&self.slack, &event.thread, &SignTimings::DEFAULT).await;
        }
        Handled::GivenUp
    }

    /// What to tell the person when nothing more is tried.
    async fn last_words(&self, event: &DmEvent, failure: &Failure) -> Option<&'static str> {
        match failure {
            Failure::Unstored(_) => Some(self.whether_stored(event).await),
            Failure::Unstarted(_) => Some(STORED),
            Failure::Unanswered(_) => None,
        }
    }

    /// An earlier run may have stored the prompt. Sending it again would give it to the agent
    /// twice.
    async fn whether_stored(&self, event: &DmEvent) -> &'static str {
        match self
            .step("look for the prompt", self.is_stored(event))
            .await
        {
            Ok(true) => STORED,
            Ok(false) => NOT_STORED,
            Err(error) => {
                log::warn!("the DM {} may be lost: {}", event.event_id, causes(&error));
                UNKNOWN
            }
        }
    }
}
