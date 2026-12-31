// SPDX-License-Identifier: MIT OR Apache-2.0

//! Writing what a session says to its thread, and saving how far that got.

use super::{session::Following, waits::Waits, Halt};
use crate::{
    metrics,
    passage::Passage,
    records::{Records, SyncRecord},
    reply::Reply,
    slack::ThreadRef,
};
use chrono::{DateTime, Utc};
use tokio::time::Instant;

/// The most that is sent of a text before that is saved, in bytes. A crash repeats at most this.
const PIECE: usize = 2_000;

/// A record is only stored for text that Slack has accepted. So after a crash the next replica
/// repeats what was sent since, and nothing is lost.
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
    /// The same after the last entry of which Slack has everything.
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
        let (user, team) = (done.user.clone(), done.team.clone());
        let reply = Reply::new(deps.slack.clone(), thread, user, team, message);
        Self {
            records: &deps.records,
            waits,
            got_on,
            reply: reply.with_timings(deps.timings.reply.clone()),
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

    /// Take the full text of a model call.
    pub async fn settle(&mut self, full: &str) -> Result<(), Halt> {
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
        if self.is_between_passages() && self.held.is_empty() {
            self.skip();
            return Ok(());
        }
        self.end_passage().await
    }

    /// Say something that isn't part of the agent's text, once the passage is over.
    pub async fn note(&mut self, text: String) -> Result<(), Halt> {
        self.held.push(text);
        if self.is_between_passages() {
            self.end_passage().await?;
        }
        Ok(())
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
        self.save().await
    }

    /// The same, and finish the message.
    pub async fn end_reply(&mut self) -> Result<(), Halt> {
        self.send_all().await?;
        self.waits.on(self.reply.end()).await?;
        self.save().await
    }

    /// Send the text so far.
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
    }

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
        self.done = self.seen.clone();
        Ok(())
    }

    async fn send(&mut self) -> Result<(), Halt> {
        let sent = self.waits.on(self.reply.flush()).await;
        if self.reply.unsent().is_empty() {
            if let Some(since) = self.waiting_since.take() {
                metrics::output_delay(since.elapsed());
            }
        }
        sent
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
