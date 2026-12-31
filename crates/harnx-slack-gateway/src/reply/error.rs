// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::slack::SlackFailure;

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum ReplyError {
    #[error("the thread is gone or takes no messages")]
    ThreadGone,
    #[error("{0}")]
    Slack(SlackFailure),
}

impl From<SlackFailure> for ReplyError {
    fn from(failure: SlackFailure) -> Self {
        match failure {
            SlackFailure::ThreadGone => Self::ThreadGone,
            failure => Self::Slack(failure),
        }
    }
}
