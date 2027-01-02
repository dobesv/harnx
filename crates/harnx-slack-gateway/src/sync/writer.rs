// SPDX-License-Identifier: MIT OR Apache-2.0

//! Writing what a session says to its thread, and saving how far that got.

use super::{session::Following, waits::Waits, Halt};
use crate::{
    metrics,
    passage::Passage,
    records::{Records, SyncRecord},
    reply::Reply,
    rows::Rows,
    slack::{SlackFailure, ThreadRef},
};
use chrono::{DateTime, Utc};
use harnx_core::{event::SubAgentProgress, session::ToolOutput, tool::ToolCall};
use tokio::time::Instant;

/// The most that is sent of a text before that is saved, in bytes. A crash repeats at most this.
const PIECE: usize = 2_000;

/// A record is only stored for text that Slack has accepted. So after a crash the next replica
/// repeats what was sent since, and nothing is lost.
///
/// Rows are different, because text mustn't wait for them. What an entry changes about them is
/// saved together with the entry's position, whether Slack has it yet or not: the record also says
/// what Slack has of them, so the next replica knows what is missing.
pub struct Writer<'a> {
    records: &'a Records,
    waits: &'a Waits<'a>,
    got_on: &'a (dyn Fn() + Sync),
    reply: Reply,
    passage: Passage,
    /// The text of the unfinished passage, as far as it was given to `reply`.
    shown: String,
    /// What has to wait for the end of the passage.
    held: Vec<String>,
    /// When the oldest text that Slack doesn't have was read. What had to wait for the end of a
    /// passage counts from there.
    waiting_since: Option<Instant>,
    /// How things stand after the last entry that was read.
    pub seen: SyncRecord,
    /// The same after the last entry of which Slack has all text and `reply` has the rows. Its own
    /// rows are empty.
    done: SyncRecord,
    /// What NATS has.
    stored: SyncRecord,
}

impl<'a> Writer<'a> {
    /// Go on where the `stored` record says.
    pub fn new(following: &Following<'a>, thread: ThreadRef, stored: SyncRecord) -> Self {
        let Following {
            deps,
            waits,
            got_on,
        } = *following;
        let mut done = stored.clone();
        let message = done.message.take();
        let shown = std::mem::take(&mut done.passage);
        let rows = std::mem::take(&mut done.rows);
        let (user, team) = (done.user.clone(), done.team.clone());
        let reply = Reply::new(deps.slack.clone(), thread, user, team, message);
        let mut reply = reply.with_timings(deps.timings.reply.clone());
        reply.set_rows(rows);
        Self {
            records: &deps.records,
            waits,
            got_on,
            reply,
            passage: Passage::resumed(shown.clone()),
            shown,
            held: Vec::new(),
            waiting_since: None,
            seen: done.clone(),
            done,
            stored,
        }
    }

    /// Remember which session this is, in case another one gets its name.
    pub fn start(&mut self, created_at: DateTime<Utc>) {
        self.seen.session_created_at = Some(created_at);
        self.done.session_created_at = Some(created_at);
    }

    pub fn stored(&self) -> &SyncRecord {
        &self.stored
    }

    pub fn is_between_passages(&self) -> bool {
        self.shown.is_empty()
    }

    pub fn next_flush(&self) -> Option<Instant> {
        self.reply.next_flush()
    }

    /// Take a piece of text the model is saying.
    pub fn live(&mut self, chunk: &str) {
        if let Some(text) = self.passage.live(chunk) {
            self.show(&text);
        }
    }

    /// A tool call began.
    pub fn started(&mut self, call_id: &str, summary: Option<&str>) {
        self.reply
            .change_rows(|rows| rows.started(call_id, summary));
    }

    /// A sub-agent reported.
    pub fn child(&mut self, progress: &SubAgentProgress, link: Option<String>) {
        self.reply.change_rows(|rows| rows.child(progress, link));
    }

    /// Take the full text of a model call, and the tools it calls.
    pub async fn settle(&mut self, full: &str, calls: &[ToolCall]) -> Result<(), Halt> {
        let text = self.passage.settle(full);
        let mut rest = text.as_str();
        // Without streams each piece would be a message.
        while rest.len() > PIECE && !self.reply.is_plain() {
            let (piece, later) = rest.split_at(piece_length(rest));
            self.show(piece);
            self.flush().await?;
            rest = later;
        }
        if !rest.is_empty() {
            self.show(rest);
        }
        let has_text = !self.is_between_passages() || !self.held.is_empty();
        if has_text {
            self.send_all().await?;
        }
        self.pass_entry(|rows| rows.call(calls));
        if has_text || !calls.is_empty() {
            self.save().await?;
        }
        Ok(())
    }

    /// Tools ended. `link` gives the address of a session of an agent.
    pub async fn results(
        &mut self,
        results: &[ToolOutput],
        link: &(dyn Fn(&str, &str) -> Option<String> + Sync),
    ) -> Result<(), Halt> {
        // Compaction writes old results again, in the middle of a passage too. The rows take each
        // one only once, so it doesn't matter if the position stays behind.
        let before = self.reply.rows().clone();
        self.reply.change_rows(|rows| rows.settle(results, link));
        self.skip();
        if *self.reply.rows() != before {
            self.save().await?;
        }
        Ok(())
    }

    /// Say something that isn't part of the agent's text, once the passage is over.
    pub async fn note(&mut self, text: String) -> Result<(), Halt> {
        self.held.push(text);
        if self.is_between_passages() {
            self.end_passage().await?;
        }
        Ok(())
    }

    /// The turn failed, and nothing else in the log says that it is over.
    pub async fn fail(&mut self, text: String) -> Result<(), Halt> {
        self.held.push(text);
        self.send_all().await?;
        self.pass_entry(Rows::end_turn);
        self.save().await
    }

    /// The turn waits for a person from here on, or no longer.
    pub fn set_waits(&mut self, waits: bool) {
        self.reply.change_rows(|rows| rows.waits = waits);
        self.skip();
    }

    /// Whether only a person's answer makes the turn go on. Text is from a turn that runs.
    pub fn waits(&self) -> bool {
        self.reply.rows().waits && self.is_between_passages()
    }

    /// Go on after an entry that shows nothing.
    pub fn skip(&mut self) {
        if self.is_between_passages() && self.held.is_empty() {
            self.done = self.seen.clone();
        }
    }

    /// Send what is left of the passage and what had to wait for it.
    pub async fn end_passage(&mut self) -> Result<(), Halt> {
        self.send_all().await?;
        self.pass_entry(|_| ());
        self.save().await
    }

    /// The same, and finish the message. While the turn isn't over, its rows go on later. Returns
    /// why Slack still lacks some of the rows, if it does. They stay in the record.
    pub async fn end_reply(&mut self, turn_is_over: bool) -> Result<Option<SlackFailure>, Halt> {
        self.send_all().await?;
        self.pass_entry(|rows| {
            if turn_is_over {
                rows.end_turn();
            }
        });
        let missing = match self.waits.on(self.reply.end()).await {
            Err(Halt::Slack(failure)) if self.has_sent_text() => Some(failure),
            ended => ended.map(|()| None)?,
        };
        self.save().await?;
        Ok(missing)
    }

    /// Send the text and the rows so far.
    pub async fn flush(&mut self) -> Result<(), Halt> {
        self.send().await?;
        self.save().await
    }

    /// Save what is certain after a call to Slack failed or was dropped.
    pub async fn save_last(&mut self) -> Result<(), Halt> {
        let waits = self.waits;
        waits.on_last(self.store()).await
    }

    fn show(&mut self, text: &str) {
        self.waiting_since.get_or_insert_with(Instant::now);
        if self.shown.is_empty() {
            self.reply.push("\n\n");
        }
        self.shown.push_str(text);
        self.reply.push(text);
        if !text.trim().is_empty() {
            self.reply.change_rows(Rows::close_group);
        }
    }

    /// Count the last entry as done. What it changes about the rows has to be saved with that.
    fn pass_entry(&mut self, change_rows: impl FnOnce(&mut Rows)) {
        self.reply.change_rows(change_rows);
        self.done = self.seen.clone();
    }

    /// Send the rest of the text. Then only [`Self::pass_entry`] is left to do for the entry.
    async fn send_all(&mut self) -> Result<(), Halt> {
        if !self.shown.is_empty() {
            self.reply.close_code();
        }
        if !self.held.is_empty() {
            self.waiting_since.get_or_insert_with(Instant::now);
        }
        for text in &self.held {
            self.reply.push("\n\n");
            self.reply.push(text);
        }
        self.send().await?;
        self.held.clear();
        self.shown.clear();
        self.passage = Passage::new();
        Ok(())
    }

    async fn send(&mut self) -> Result<(), Halt> {
        let sent = self.waits.on(self.reply.flush()).await;
        if !self.has_sent_text() {
            return sent;
        }
        if let Some(since) = self.waiting_since.take() {
            metrics::output_delay(since.elapsed());
        }
        match sent {
            // Only rows are missing. The text goes on, and they are tried again later.
            Err(Halt::Slack(_)) => Ok(()),
            sent => sent,
        }
    }

    fn has_sent_text(&self) -> bool {
        self.reply.unsent().is_empty()
    }

    async fn save(&mut self) -> Result<(), Halt> {
        let waits = self.waits;
        waits.on(self.store()).await
    }

    /// Store how far things got, if anyone can tell.
    async fn store(&mut self) -> Result<(), Halt> {
        // After a failure other text than the passage's can be unsent. Then only the last record
        // is certain.
        let Some(passage) = self.shown.strip_suffix(self.reply.unsent()) else {
            return Ok(());
        };
        let record = SyncRecord {
            message: self.reply.open_message().cloned(),
            passage: passage.to_owned(),
            rows: self.reply.rows().clone(),
            ..self.done.clone()
        };
        if record != self.stored {
            self.records.put_sync(&self.stored, &record).await?;
            self.stored = record;
            // Not before: text that Slack took but no record has is sent again.
            if self.reply.got_on() {
                (self.got_on)();
            }
        }
        Ok(())
    }
}

/// How much of a long text to send at once. It ends with a line or a word if there is one.
fn piece_length(text: &str) -> usize {
    let end = text.floor_char_boundary(PIECE);
    let piece = &text[..end];
    let last = piece.rfind('\n').or_else(|| piece.rfind(' '));
    last.map_or(end, |last| last + 1)
}
