// SPDX-License-Identifier: MIT OR Apache-2.0

//! Writing an agent's reply into a Slack thread.

mod error;
mod finish;
mod message;
mod patience;
mod place;
mod split;
mod timings;

pub use error::ReplyError;
pub use place::Place;
pub use timings::Timings;

use crate::{
    records::OpenMessage,
    slack::{Slack, SlackFailure, ThreadRef},
};
use chrono::Utc;
use message::{fitting_length, NextMessage};
pub(crate) use patience::Patience;
use timings::NextFlush;
use tokio::time::Instant;

/// The Slack message an agent's reply is going into, and the text that isn't in it yet.
///
/// Text stays here until Slack has accepted it. So after an error, or when [`Self::flush`] was
/// dropped, the next flush sends it, a second time if only Slack's answer was lost.
///
/// When Slack refuses streams, the rest of the reply is posted in finished messages.
pub struct Reply {
    slack: Slack,
    thread: ThreadRef,
    user: String,
    team: String,
    timings: Timings,
    open: Option<OpenMessage>,
    /// Where the text left off when it isn't in `open`.
    place: Place,
    buffer: String,
    next_flush: NextFlush,
    /// Whether Slack refused a stream for this reply.
    is_plain: bool,
    /// See [`Self::got_on`].
    got_on: bool,
}

impl Reply {
    /// A reply to `user` of `team`, which goes on in the message `open`.
    pub fn new(
        slack: Slack,
        thread: ThreadRef,
        user: String,
        team: String,
        open: Option<OpenMessage>,
    ) -> Self {
        Self {
            slack,
            thread,
            user,
            team,
            timings: Timings::default(),
            open,
            place: Place::default(),
            buffer: String::new(),
            next_flush: NextFlush::now(),
            is_plain: false,
            got_on: false,
        }
    }

    pub fn with_timings(mut self, timings: Timings) -> Self {
        self.timings = timings;
        self
    }

    /// Add text to send with the next flush.
    pub fn push(&mut self, text: &str) {
        if !self.is_stopped() {
            self.buffer.push_str(text);
        }
    }

    /// When to flush. `None` while there is only blank text, which can wait for more, and when
    /// Slack takes no streams: each flush then posts a message, so flush only whole passages.
    pub fn next_flush(&self) -> Option<Instant> {
        let is_due = !self.is_plain && !self.buffer.trim().is_empty();
        is_due.then(|| self.next_flush.time())
    }

    /// Whether each flush posts a message of its own.
    pub fn is_plain(&self) -> bool {
        self.is_plain
    }

    /// The text that Slack hasn't accepted yet.
    pub fn unsent(&self) -> &str {
        &self.buffer
    }

    /// Whether Slack has taken text since this was last asked. Text that was dropped doesn't
    /// count, although it isn't unsent any more.
    pub fn got_on(&mut self) -> bool {
        std::mem::take(&mut self.got_on)
    }

    /// The message to go on with later, or in another replica.
    pub fn open_message(&self) -> Option<&OpenMessage> {
        self.open.as_ref()
    }

    /// Send the text. After success nothing is unsent, and the open message, if there is one, has
    /// all that another replica needs to go on.
    pub async fn flush(&mut self) -> Result<(), ReplyError> {
        // Set first too, in case this is dropped.
        self.next_flush = NextFlush::now();
        self.next_flush.postpone(self.timings.flush_interval);
        let sent = self.send().await;
        self.next_flush.postpone(self.timings.flush_interval);
        if let Err(ReplyError::Slack(failure)) = &sent {
            self.next_flush.heed(failure);
        }
        sent
    }

    fn is_stopped(&self) -> bool {
        self.open.as_ref().is_some_and(|message| message.stopped)
    }

    /// Send the text in as many messages as it needs.
    // qual:allow(iosp) — the order of the calls and when to skip one belong together.
    async fn send(&mut self) -> Result<(), ReplyError> {
        let thread = self.thread.clone();
        let mut can_stream = true;
        while !self.buffer.is_empty() {
            let mut patience = Patience::new(&thread, &self.timings);
            if self.append(&mut patience).await? {
                continue;
            }
            let Some(next) = self.next_message() else {
                self.keep_place().await;
                break;
            };
            self.leave(true).await;
            if self.is_stopped() {
                break;
            }
            can_stream = can_stream && self.start(&next, &mut patience).await?;
            if !can_stream {
                self.post(&next, &mut patience).await?;
            }
        }
        Ok(())
    }

    /// Add to the open message what still goes into it. Returns whether that was anything.
    async fn append(&mut self, patience: &mut Patience<'_>) -> Result<bool, ReplyError> {
        let Some(message) = appendable(&mut self.open, self.is_plain) else {
            return Ok(false);
        };
        let length = fitting_length(message, &self.buffer, self.timings.message_age);
        let text = &self.buffer[..length];
        let is_blank = text.trim().is_empty();
        if is_blank && length < self.buffer.len() || length == 0 {
            return Ok(false);
        }
        let call = || self.slack.append_stream(&self.thread, &message.ts, text);
        match patience.attempt("chat.appendStream", call).await {
            Ok(()) => {
                message.sent_chars += text.chars().count();
                message.place.advance(text);
                self.take(length);
                return Ok(true);
            }
            Err(SlackFailure::StreamEnded) => message.ended = true,
            Err(SlackFailure::TooLong) => self.leave(false).await,
            Err(SlackFailure::StoppedByUser) => {
                self.drop_the_rest();
                return Ok(true);
            }
            // Slack takes no message without text, and may not count blanks as text.
            Err(SlackFailure::Refused(_)) if is_blank => {}
            Err(SlackFailure::Refused(_)) => self.is_plain = true,
            Err(failure) => return Err(failure.into()),
        }
        Ok(false)
    }

    fn next_message(&self) -> Option<NextMessage> {
        NextMessage::after(self.place(), &self.buffer)
    }

    /// Where the text that Slack has leaves off.
    fn place(&self) -> &Place {
        self.open.as_ref().map_or(&self.place, |open| &open.place)
    }

    /// Start a message with the text. Returns `false` if Slack doesn't do that now.
    async fn start(
        &mut self,
        next: &NextMessage,
        patience: &mut Patience<'_>,
    ) -> Result<bool, ReplyError> {
        if self.is_plain {
            return Ok(false);
        }
        let call = || async {
            let started_at = Utc::now();
            let Self {
                thread, user, team, ..
            } = &*self;
            let started = self.slack.start_stream(thread, user, team, &next.text);
            Ok((started.await?, started_at))
        };
        match patience.attempt("chat.startStream", call).await {
            Ok((ts, started_at)) => {
                self.open = Some(next.started(ts, started_at));
                self.take(next.used);
                Ok(true)
            }
            Err(SlackFailure::ThreadGone) => Err(ReplyError::ThreadGone),
            Err(failure) => {
                self.is_plain = matches!(failure, SlackFailure::Refused(_));
                self.next_flush.heed(&failure);
                Ok(false)
            }
        }
    }

    /// Post a finished message with the text.
    async fn post(
        &mut self,
        next: &NextMessage,
        patience: &mut Patience<'_>,
    ) -> Result<(), ReplyError> {
        let place = next.place();
        let text = format!("{}{}", next.text, place.closing());
        let call = || self.slack.post(&self.thread, &text);
        patience.attempt("chat.postMessage", call).await?;
        self.open = None;
        self.place = place;
        self.take(next.used);
        Ok(())
    }

    /// Slack has the first `length` bytes of the text now.
    fn take(&mut self, length: usize) {
        self.buffer.drain(..length);
        self.got_on = true;
    }
}

/// The message, if text can still be added to it.
fn appendable(open: &mut Option<OpenMessage>, is_plain: bool) -> Option<&mut OpenMessage> {
    open.as_mut().filter(|message| !message.ended && !is_plain)
}
