// SPDX-License-Identifier: MIT OR Apache-2.0

//! Keeps the text about submissions within the 64 KiB prompt limit. Threads are shortened first,
//! then the reviewers' messages. The newest submissions always keep their reviewer and verdict,
//! and the counts and the arguments for reading everything always stay.

use super::Report;
use crate::{
    delivery::cut::{cut, fair_shares},
    reviews::projection::MACHINE_BYTES,
};

/// Submissions listed when the text is too long. Older ones are counted.
const LISTED_SUBMISSIONS: usize = 50;
/// Room a thread gets however many there are; those that still don't fit are counted.
const MIN_THREAD_BYTES: usize = 1024;
/// Room for the line that counts them.
const MORE_LINE_BYTES: usize = 64;
const SHORTENED: &str = "\nAll of it is larger than 64 KiB, so the text below is cut short. Read \
     the complete feedback with reviews_feedback before acting.\n";

impl Report<'_> {
    pub(super) fn fitted(&mut self) -> String {
        let threads: Vec<_> = self.sent.iter().map(|t| self.whole_thread(t)).collect();
        let messages = self.submissions.iter().map(|made| made.message.as_deref());
        let messages: Vec<_> = messages.map(|m| m.unwrap_or_default().to_owned()).collect();
        let text = self.whole(&messages, &threads);
        if text.len() <= MACHINE_BYTES {
            return text;
        }
        if let Some(brief) = self.brief.take() {
            let usual = std::mem::replace(&mut self.frame, brief);
            let text = self.whole(&messages, &threads);
            if text.len() <= MACHINE_BYTES {
                return text;
            }
            self.frame = usual;
        }
        let lengths: Vec<_> = threads.iter().map(String::len).collect();
        self.shortened(&messages, &lengths)
    }

    fn whole(&self, messages: &[String], threads: &[String]) -> String {
        let mut text = self.overview("", &self.submissions, messages);
        text.extend(threads.iter().map(String::as_str));
        self.push_instructions(&mut text);
        text
    }

    fn push_instructions(&self, text: &mut String) {
        if !self.sent.is_empty() {
            text.push_str(&self.frame.instructions);
        }
    }

    /// `messages` are those of all submissions, `threads` the lengths of all whole threads.
    fn shortened(&self, messages: &[String], threads: &[usize]) -> String {
        let older = self.submissions.len().saturating_sub(LISTED_SUBMISSIONS);
        let listed = &self.submissions[older..];
        let messages = &messages[older..];
        let limit = MACHINE_BYTES - self.frame.instructions.len() - MORE_LINE_BYTES;
        // Without any room a message is only a marker, so its share is what it gets beyond that.
        let least: Vec<_> = messages.iter().map(|message| cut(message, 0)).collect();
        let space = limit.saturating_sub(self.overview(SHORTENED, listed, &least).len());
        let threads_need: usize = threads.iter().map(|len| len.min(&MIN_THREAD_BYTES)).sum();
        let for_messages = space - threads_need.min(space / 2);
        let messages = longer_cuts(messages, &least, for_messages);

        let mut text = self.overview(SHORTENED, listed, &messages);
        let left_out = self.push_threads(&mut text, threads, limit);
        if left_out > 0 {
            text.push_str(&format!("\n... and {left_out} more thread(s)\n"));
        }
        self.push_instructions(&mut text);
        text
    }

    /// Adds the threads that fit until `text` is `limit` bytes long. Returns how many didn't.
    fn push_threads(&self, text: &mut String, lengths: &[usize], limit: usize) -> usize {
        let shares = fair_shares(lengths, limit.saturating_sub(text.len()));
        let mut left_out = 0;
        for ((thread, share), whole) in self.sent.iter().zip(shares).zip(lengths) {
            let piece = if share >= *whole {
                self.whole_thread(thread)
            } else {
                self.shortened_thread(thread, share.max(MIN_THREAD_BYTES))
            };
            if text.len() + piece.len() <= limit {
                text.push_str(&piece);
            } else {
                left_out += 1;
            }
        }
        left_out
    }
}

/// `messages` cut to the lengths in `least` plus `budget` bytes shared between them.
fn longer_cuts(messages: &[String], least: &[String], budget: usize) -> Vec<String> {
    let pairs = messages.iter().zip(least);
    let missing: Vec<_> = pairs.map(|(all, cut)| all.len() - cut.len()).collect();
    let shares = fair_shares(&missing, budget);
    let cuts = messages.iter().zip(least).zip(shares);
    cuts.map(|((message, least), share)| cut(message, least.len() + share))
        .collect()
}
