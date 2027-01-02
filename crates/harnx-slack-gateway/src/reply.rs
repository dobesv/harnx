// SPDX-License-Identifier: MIT OR Apache-2.0

//! Writing an agent's reply into a Slack thread.

mod cards;
mod error;
mod finish;
mod heading;
mod message;
mod patience;
mod place;
mod rows;
mod rows_retry;
mod split;
mod timings;

pub use error::ReplyError;
pub use place::Place;
pub use timings::Timings;

use crate::{
    records::{OpenMessage, ShownRow},
    rows::Rows,
    slack::{RowUpdate, Slack, SlackFailure, ThreadRef},
};
use chrono::Utc;
use heading::Fate;
use message::Piece;
pub(crate) use patience::Patience;
use rows::{chunks, is_worth_a_wait};
use rows_retry::RowsRetry;
use timings::NextFlush;
use tokio::time::Instant;

/// The Slack message an agent's reply is going into, and the text and rows that aren't in it yet.
///
/// They stay here until Slack has accepted them. So after an error, or when [`Self::flush`] was
/// dropped, the next flush sends them, a second time if only Slack's answer was lost.
///
/// When Slack refuses streams, the rest of the reply is posted in finished messages. When it
/// refuses a call with rows, the rest has only text.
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
    rows: Rows,
    /// The rows with [`ShownRow::earlier`] when they aren't in `open`.
    earlier_rows: Vec<ShownRow>,
    next_flush: NextFlush,
    rows_retry: RowsRetry,
    /// Whether Slack refused a stream for this reply.
    is_plain: bool,
    /// Whether Slack refused a call with rows for this reply.
    rows_refused: bool,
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
            rows: Rows::default(),
            earlier_rows: Vec::new(),
            next_flush: NextFlush::now(),
            rows_retry: RowsRetry::default(),
            is_plain: false,
            rows_refused: false,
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

    /// When to flush: when there is text or a row to send, or when the open message has to be
    /// finished. `None` while there is only blank text, which can wait for more. Text also waits
    /// when Slack takes no streams: each flush then posts a message, so flush only whole passages.
    pub fn next_flush(&self) -> Option<Instant> {
        let has_text = !self.is_plain && !self.buffer.trim().is_empty();
        let next = self.next_flush.time();
        if has_text {
            return Some(next);
        }
        let rows_are_unsent = self.has_unsent_rows();
        let rows = rows_are_unsent.then(|| self.rows_retry.time().unwrap_or(next));
        let first = rows.into_iter().chain(self.finish_time()).min();
        first.map(|time| time.max(next))
    }

    /// Whether each flush posts a message of its own.
    pub fn is_plain(&self) -> bool {
        self.is_plain
    }

    /// The text that Slack hasn't accepted yet.
    pub fn unsent(&self) -> &str {
        &self.buffer
    }

    /// Whether Slack has taken anything since this was last asked. Text that was dropped doesn't
    /// count, although it isn't unsent any more.
    pub fn got_on(&mut self) -> bool {
        std::mem::take(&mut self.got_on)
    }

    /// The message to go on with later, or in another replica.
    pub fn open_message(&self) -> Option<&OpenMessage> {
        self.open.as_ref()
    }

    /// Send the text and the rows. After success no text is unsent, and the open message, if there
    /// is one, has all that another replica needs to go on. After an error too, text is unsent only
    /// if [`Self::unsent`] has some: Slack may have had a problem with the rows alone. Those are
    /// then left out until they are due again.
    pub async fn flush(&mut self) -> Result<(), ReplyError> {
        self.rows_retry.begin_flush();
        self.flush_what_is_due().await
    }

    async fn flush_what_is_due(&mut self) -> Result<(), ReplyError> {
        // Set first too, in case this is dropped.
        self.next_flush = NextFlush::now();
        self.next_flush.postpone(self.timings.flush_interval);
        let sent = self.send().await;
        self.forget_rows();
        if !self.has_unsent_rows() {
            self.rows_retry = RowsRetry::default();
        }
        self.rows_retry.end_flush();
        self.next_flush.postpone(self.timings.flush_interval);
        if let Err(ReplyError::Slack(failure)) = &sent {
            self.next_flush.heed(failure);
        }
        sent
    }

    fn is_stopped(&self) -> bool {
        self.open.as_ref().is_some_and(|message| message.stopped)
    }

    /// Send the text and the rows in as many messages as they need.
    // qual:allow(iosp) — the order of the calls and when to skip one belong together.
    async fn send(&mut self) -> Result<(), ReplyError> {
        let thread = self.thread.clone();
        // Whether Slack starts messages now. If not, text is posted, and rows have to wait.
        let mut can_start = true;
        while !self.buffer.is_empty() || self.rows_need_a_call() {
            let mut patience = Patience::new(&thread, &self.timings);
            if self.append(&mut patience).await? {
                continue;
            }
            self.leave(true).await;
            if self.is_stopped() {
                break;
            }
            let rows = self.row_changes();
            let next = Piece::for_next(self.place(), &self.buffer);
            if rows.is_empty() && next.text.is_empty() {
                self.keep_place(next);
                continue;
            }
            if can_start && !self.is_plain {
                can_start = self.start(&next, &rows, &mut patience).await?;
                if can_start {
                    continue;
                }
            }
            if !next.text.is_empty() {
                self.post(next, &mut patience).await?;
            }
        }
        match self.rows_retry.failure() {
            Some(failure) if self.has_unsent_rows() => Err(failure.clone().into()),
            _ => Ok(()),
        }
    }

    /// Add to the open message what still goes into it. Returns `false` if the rest needs another
    /// message.
    // qual:allow(iosp) — what goes into the call and what its answer changes belong together.
    async fn append(&mut self, patience: &mut Patience<'_>) -> Result<bool, ReplyError> {
        let rows = self.row_changes();
        let heading = self.heading(Fate::GoesOn, &rows);
        let is_old = self.is_old();
        let Some(message) = appendable(&mut self.open, self.is_plain) else {
            return Ok(false);
        };
        let mut piece = Piece::for_open(message, &self.buffer, is_old);
        if rows.is_empty() && piece.text.is_empty() {
            message.place = piece.place;
            self.buffer.drain(..piece.used);
            return Ok(piece.used > 0);
        }
        let is_blank = !piece.has_text();
        if is_blank && !rows.is_empty() {
            // Slack may refuse blank text, which must not cost the rows. It goes in the next call.
            piece = Piece::none(&message.place);
        }
        let chunks = chunks(&rows, heading.as_deref(), &piece.text);
        let call = || self.slack.append_stream(&self.thread, &message.ts, &chunks);
        let is_worth_it = |failure: &_| is_worth_a_wait(&rows, failure);
        let sent = patience.attempt_while("chat.appendStream", is_worth_it, call);
        if let Err(failure) = sent.await {
            return self.go_on_after(failure, !rows.is_empty(), is_blank).await;
        }
        message.sent_chars += piece.text.chars().count();
        message.place = piece.place;
        cards::accept(&mut message.rows, &rows, &self.rows);
        self.take(piece.used);
        Ok(true)
    }

    /// The open message didn't take a call. Returns the same as [`Self::append`].
    async fn go_on_after(
        &mut self,
        failure: SlackFailure,
        had_rows: bool,
        is_blank: bool,
    ) -> Result<bool, ReplyError> {
        match failure {
            SlackFailure::StreamEnded => self.end_message(),
            SlackFailure::TooLong => self.leave(false).await,
            SlackFailure::StoppedByUser => {
                self.drop_the_rest();
                return Ok(true);
            }
            SlackFailure::Refused(_) if had_rows => {
                self.rows_refused = true;
                return Ok(true);
            }
            SlackFailure::Temporary(_) if had_rows => {
                self.postpone_rows(failure);
                return Ok(true);
            }
            // The limit is for the text too.
            SlackFailure::RateLimited { .. } if had_rows => {
                self.postpone_rows(failure.clone());
                return Err(failure.into());
            }
            // Slack takes no message without text, and may not count blanks as text.
            SlackFailure::Refused(_) if is_blank => {}
            SlackFailure::Refused(_) => self.is_plain = true,
            failure => return Err(failure.into()),
        }
        Ok(false)
    }

    /// Where the text that Slack has leaves off.
    fn place(&self) -> &Place {
        self.open.as_ref().map_or(&self.place, |open| &open.place)
    }

    /// Start a message with the text and the rows. Returns whether to go on starting messages, also
    /// for the text alone if the rows may be why this one didn't start.
    async fn start(
        &mut self,
        next: &Piece,
        rows: &[RowUpdate],
        patience: &mut Patience<'_>,
    ) -> Result<bool, ReplyError> {
        let heading = self.heading(Fate::GoesOn, rows);
        let chunks = chunks(rows, heading.as_deref(), &next.text);
        let call = || async {
            let started_at = Utc::now();
            let Self {
                thread, user, team, ..
            } = &*self;
            let started = self.slack.start_stream(thread, user, team, &chunks);
            Ok((started.await?, started_at))
        };
        use SlackFailure::{RateLimited, Refused, Temporary, ThreadGone};
        let is_worth_it = |failure: &_| is_worth_a_wait(rows, failure);
        let started = patience.attempt_while("chat.startStream", is_worth_it, call);
        match started.await {
            Ok((ts, started_at)) => {
                let mut shown = self.shown_rows().to_vec();
                cards::accept(&mut shown, rows, &self.rows);
                self.open = Some(next.started(ts, started_at, shown));
                self.take(next.used);
                Ok(true)
            }
            Err(ThreadGone) => Err(ReplyError::ThreadGone),
            Err(failure) => {
                if !rows.is_empty() && !matches!(failure, RateLimited { .. }) {
                    match failure {
                        Temporary(_) => self.postpone_rows(failure),
                        _ => self.rows_refused = true,
                    }
                    return Ok(true);
                }
                self.is_plain = matches!(failure, Refused(_));
                self.next_flush.heed(&failure);
                self.postpone_rows(failure);
                Ok(false)
            }
        }
    }

    /// Send no more rows with this flush.
    fn postpone_rows(&mut self, failure: SlackFailure) {
        self.rows_retry
            .wait_after(failure, self.timings.first_retry);
    }

    /// Post a finished message with the text.
    async fn post(&mut self, next: Piece, patience: &mut Patience<'_>) -> Result<(), ReplyError> {
        let text = format!("{}{}", next.text, next.place.closing());
        let call = || self.slack.post(&self.thread, &text);
        patience.attempt("chat.postMessage", call).await?;
        if let Some(message) = self.open.take() {
            self.earlier_rows = message.rows;
        }
        self.place = next.place;
        self.take(next.used);
        Ok(())
    }

    /// Slack has the first `length` bytes of the text now, and what was sent of the rows.
    fn take(&mut self, length: usize) {
        self.buffer.drain(..length);
        self.forget_rows();
        self.got_on = true;
    }
}

/// The message, if something can still be added to it.
fn appendable(open: &mut Option<OpenMessage>, is_plain: bool) -> Option<&mut OpenMessage> {
    open.as_mut().filter(|message| !message.ended && !is_plain)
}
