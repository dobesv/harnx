// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finishing a message, at the end of the reply or because the text goes on in another one.

use super::{
    cards,
    heading::Fate,
    message::Piece,
    rows::{chunks, is_worth_a_wait},
    Patience, Place, Reply, ReplyError,
};
use crate::slack::{SlackFailure, ThreadRef};
use tokio::time::Instant;

const METHOD: &str = "chat.stopStream";

impl Reply {
    /// Send the text and the rows, and finish the message. A row that still runs is shown as
    /// waiting, and pauses. The processing status may stay. After an error this can be called
    /// again. If nothing but rows is unsent then, the message is finished.
    ///
    /// Often the last text comes with the last change of a row, and Slack would fail that row if the
    /// message was finished without it. So the rows are worth one short wait.
    pub async fn end(&mut self) -> Result<(), ReplyError> {
        self.rows_retry.begin_end();
        let mut sent = self.flush_what_is_due().await;
        if let Some(due) = self.short_wait_for_rows() {
            tokio::time::sleep_until(due).await;
            self.rows_retry.begin_flush();
            sent = self.flush_what_is_due().await;
        }
        if !self.buffer.is_empty() || sent == Err(ReplyError::ThreadGone) {
            self.rows_retry.take_failure();
            return sent;
        }
        let stopped = self.stop().await;
        let failure = self.rows_retry.take_failure();
        // Slack has them all, even if none could be shown as waiting. Without a pause, each try
        // would start another message for them.
        if !self.has_unsent_rows() {
            self.rows.pause();
        }
        self.open = None;
        self.place = Place::default();
        self.earlier_rows.clear();
        self.is_plain = false;
        self.rows_refused = false;
        self.rows.leave_message();
        stopped?;
        match failure {
            Some(failure) if self.has_unsent_rows() => Err(failure.into()),
            _ => Ok(()),
        }
    }

    /// When to try rows again that failed, if the end can wait for that. It can't if text is left.
    fn short_wait_for_rows(&self) -> Option<Instant> {
        let is_possible = self.buffer.is_empty() && self.has_unsent_rows();
        let due = self.rows_retry.due_within(self.timings.first_retry);
        due.filter(|_| is_possible)
    }

    /// End the code block that the text so far leaves open, so that what comes next isn't part of
    /// it.
    pub fn close_code(&mut self) {
        let mut place = self.place().clone();
        place.advance(&self.buffer);
        self.push(&place.closing());
    }

    /// Only remember what is left, which needs no other message.
    pub(super) fn keep_place(&mut self, rest: Piece) {
        let open = self.open.as_mut();
        *open.map_or(&mut self.place, |open| &mut open.place) = rest.place;
        self.buffer.clear();
    }

    /// Finish the open message, because the reply goes on in another one or its session is gone.
    /// Its rows get their last change, and those that run say that they go on below. The processing
    /// status stays. All that matters less than the text, so it is tried only once, and once more
    /// without the rows if Slack refuses them or the message has no room for them.
    pub async fn leave(&mut self, close_code: bool) {
        let changes = self.last_row_changes();
        let heading = self.heading(Fate::IsLeft, &changes);
        let Some(message) = self.open.as_mut().filter(|message| !message.ended) else {
            return;
        };
        let has_text = message.sent_chars > 0;
        let closing = if close_code && has_text {
            message.place.closing()
        } else {
            String::new()
        };
        let last_rows: Vec<_> = changes.iter().cloned().map(cards::continued).collect();
        let last = chunks(&last_rows, heading.as_deref(), &closing);
        let ts = message.ts.clone();
        let mut left = self.slack.leave_stream(&self.thread, &ts, &last).await;
        log_failure(&self.thread, &left);
        let had_rows = heading.is_some();
        match &left {
            Ok(()) => {
                cards::accept(&mut message.rows, &changes, &self.rows);
                self.got_on |= !changes.is_empty();
            }
            Err(failure @ (SlackFailure::Refused(_) | SlackFailure::TooLong)) if had_rows => {
                // Rows that made the call too long have room in the next message.
                self.rows_refused |= *failure != SlackFailure::TooLong;
                let last = chunks(&[], None, &closing);
                left = self.slack.leave_stream(&self.thread, &ts, &last).await;
                log_failure(&self.thread, &left);
            }
            // Only text can't wait for a second failure. Rows without text go on: each try would
            // start with the same rows, and never get to those that don't fit into one message.
            Err(failure @ SlackFailure::Temporary(_)) if had_rows && !self.buffer.is_empty() => {
                self.postpone_rows(failure.clone());
            }
            Err(_) => {}
        }
        self.forget_rows();
        self.end_message();
        if left == Err(SlackFailure::StoppedByUser) {
            self.drop_the_rest();
        }
    }

    /// The open message takes no more.
    pub(super) fn end_message(&mut self) {
        if let Some(message) = &mut self.open {
            cards::end(message);
        }
    }

    /// Finish the open message at the end of the reply, with what it lacks of its rows. It has all
    /// its text, and Slack finishes it anyway in a while, so of the failures only a lost thread
    /// matters.
    // qual:allow(iosp) — what goes into the call and what its answer changes belong together.
    async fn stop(&mut self) -> Result<(), ReplyError> {
        let changes = self.last_row_changes();
        let heading = self.heading(Fate::Ends, &changes);
        let open = self.open.as_mut();
        let Some(message) = open.filter(|message| !message.ended && !message.stopped) else {
            return Ok(());
        };
        let (thread, ts) = (self.thread.clone(), message.ts.clone());
        let last_rows: Vec<_> = changes.iter().cloned().map(cards::waiting).collect();
        let last = chunks(&last_rows, heading.as_deref(), "");
        let mut patience = Patience::new(&thread, &self.timings);
        let is_worth_it = |failure: &_| is_worth_a_wait(&changes, failure);
        let stop = || self.slack.stop_stream(&thread, &ts, &last);
        let mut stopped = patience.attempt_while(METHOD, is_worth_it, stop).await;
        use SlackFailure::{Refused, Temporary, ThreadGone, TooLong};
        match stopped {
            Ok(()) => {
                cards::accept(&mut message.rows, &changes, &self.rows);
                self.got_on |= !changes.is_empty();
            }
            // Not after a rate limit, which is for the method.
            Err(failure @ (Refused(_) | Temporary(_) | TooLong)) if !changes.is_empty() => {
                match failure {
                    Refused(_) => self.rows_refused = true,
                    Temporary(_) => self.postpone_rows(failure),
                    _ => {}
                }
                let stop = || self.slack.stop_stream(&thread, &ts, &[]);
                stopped = patience.attempt(METHOD, stop).await;
            }
            _ => {}
        }
        self.forget_rows();
        match stopped {
            Err(ThreadGone) => Err(ReplyError::ThreadGone),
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

fn log_failure(thread: &ThreadRef, left: &Result<(), SlackFailure>) {
    if let Err(failure) = left {
        let ThreadRef { channel, ts } = thread;
        log::warn!("{METHOD} failed for the thread {channel}/{ts}: {failure}");
    }
}
