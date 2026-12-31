// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finishing a message, at the end of the reply or because the text goes on in another one.

use super::{Patience, Place, Reply, ReplyError};
use crate::slack::{SlackFailure, ThreadRef};

impl Reply {
    /// Send the text and finish the message. After an error this can be called again. The
    /// processing status may stay.
    pub async fn end(&mut self) -> Result<(), ReplyError> {
        self.flush().await?;
        let stopped = self.stop().await;
        self.open = None;
        self.place = Place::default();
        self.is_plain = false;
        stopped
    }

    /// End the code block that the text so far leaves open, so that what comes next isn't part of
    /// it.
    pub fn close_code(&mut self) {
        let mut place = self.place().clone();
        place.advance(&self.buffer);
        self.push(&place.closing());
    }

    /// Finish the open message, and only remember what is left, which needs no other message.
    pub(super) async fn keep_place(&mut self) {
        self.leave(true).await;
        let open = self.open.as_mut();
        let place = open.map_or(&mut self.place, |open| &mut open.place);
        place.advance(&self.buffer);
        self.buffer.clear();
    }

    /// Finish the open message, because the text goes on in another one or its session is gone. The
    /// processing status stays. That matters less than the text, so it is tried only once.
    pub async fn leave(&mut self, close_code: bool) {
        let Some(message) = self.open.as_mut().filter(|message| !message.ended) else {
            return;
        };
        let closing = if close_code {
            message.place.closing()
        } else {
            String::new()
        };
        let left = self
            .slack
            .leave_stream(&self.thread, &message.ts, &closing)
            .await;
        message.ended = true;
        if let Err(failure) = &left {
            let ThreadRef { channel, ts } = &self.thread;
            log::warn!("chat.stopStream failed for the thread {channel}/{ts}: {failure}");
        }
        if left == Err(SlackFailure::StoppedByUser) {
            self.drop_the_rest();
        }
    }

    /// Finish the open message at the end of the reply. It has all its text, and Slack finishes
    /// it anyway in a while, so of the failures only a lost thread matters.
    async fn stop(&self) -> Result<(), ReplyError> {
        let open = self.open.as_ref();
        let Some(message) = open.filter(|message| !message.ended && !message.stopped) else {
            return Ok(());
        };
        let mut patience = Patience::new(&self.thread, &self.timings);
        let call = || self.slack.stop_stream(&self.thread, &message.ts);
        match patience.attempt("chat.stopStream", call).await {
            Err(SlackFailure::ThreadGone) => Err(ReplyError::ThreadGone),
            _ => Ok(()),
        }
    }

    /// The person pressed Stop.
    pub(super) fn drop_the_rest(&mut self) {
        self.buffer.clear();
        if let Some(message) = &mut self.open {
            message.stopped = true;
        }
    }
}
