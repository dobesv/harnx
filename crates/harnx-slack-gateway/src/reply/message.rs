// SPDX-License-Identifier: MIT OR Apache-2.0

//! What part of the text goes into which message.

use super::{place::Place, split};
use crate::records::OpenMessage;
use chrono::{DateTime, Utc};
use std::time::Duration;

/// Slack takes 12,000 characters. The rest is room for what can't be divided.
const MAX_CHARACTERS: usize = 11_000;

/// How many bytes of `text` the message still takes.
pub fn fitting_length(message: &OpenMessage, text: &str, longest_age: Duration) -> usize {
    let age = Utc::now() - message.started_at;
    if age.to_std().is_ok_and(|age| age >= longest_age) {
        return split::for_finished_message(&message.place, text);
    }
    let room = MAX_CHARACTERS.saturating_sub(message.sent_chars);
    split::for_open_message(&message.place, text, room)
}

/// How many bytes of `text` come before the first visible character.
fn blank_start(text: &str) -> usize {
    text.len() - text.trim_start().len()
}

/// What another message starts with.
pub struct NextMessage {
    pub text: String,
    /// How much of the waiting text that takes care of, in bytes.
    pub used: usize,
}

impl NextMessage {
    /// The message that goes on with `text` after one that leaves off at `place`. `None` if
    /// `text` doesn't need one yet.
    pub fn after(place: &Place, text: &str) -> Option<Self> {
        let next = place.next_message(text)?;
        let message = Some(Self::starting(next.opening, text, next.skip));
        message.filter(Self::has_text).or_else(|| {
            // Slack takes no message without text, however many spaces come first.
            let blank = blank_start(text);
            Some(Self::starting(String::new(), text, blank))
        })
    }

    fn has_text(&self) -> bool {
        !self.text.trim().is_empty()
    }

    /// The message with `opening` and what fits of `text` without its first `skip` bytes.
    fn starting(opening: String, text: &str, skip: usize) -> Self {
        let added = opening.len();
        let mut message = opening + &text[skip..];
        message.truncate(split::for_new_message(&message, added, MAX_CHARACTERS));
        Self {
            used: skip + message.len() - added,
            text: message,
        }
    }

    /// Where the message leaves off.
    pub fn place(&self) -> Place {
        let mut place = Place::default();
        place.advance(&self.text);
        place
    }

    /// The message once Slack has it.
    pub fn started(&self, ts: String, started_at: DateTime<Utc>) -> OpenMessage {
        OpenMessage {
            ts,
            started_at,
            sent_chars: self.text.chars().count(),
            stopped: false,
            ended: false,
            place: self.place(),
        }
    }
}
