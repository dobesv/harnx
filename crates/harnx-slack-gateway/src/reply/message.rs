// SPDX-License-Identifier: MIT OR Apache-2.0

//! What part of the text goes into which message.

use super::{place::Place, split};
use crate::records::{OpenMessage, ShownRow};
use chrono::{DateTime, Utc};
use std::time::Duration;

/// Slack takes 12,000 characters. The rest is room for what can't be divided.
const MAX_CHARACTERS: usize = 11_000;

/// How long ago the message was started.
pub fn age(message: &OpenMessage) -> Duration {
    let age = Utc::now() - message.started_at;
    age.to_std().unwrap_or_default()
}

/// How many bytes of `text` come before the first visible character.
fn blank_start(text: &str) -> usize {
    text.len() - text.trim_start().len()
}

/// Where a message leaves off that gets `text` after `place`.
fn after(place: &Place, text: &str) -> Place {
    let mut place = place.clone();
    place.advance(text);
    place
}

/// The text of one call.
pub struct Piece {
    /// Empty if the message gets none now.
    pub text: String,
    /// How much of the waiting text that takes care of, in bytes.
    pub used: usize,
    /// Where the message leaves off after it.
    pub place: Place,
}

impl Piece {
    /// What the message still takes of `text`.
    // qual:allow(iosp) — one choice between what an open, an old and an empty message take.
    pub fn for_open(message: &OpenMessage, text: &str, is_old: bool) -> Self {
        let OpenMessage {
            place, sent_chars, ..
        } = message;
        let length = match (is_old, *sent_chars) {
            (false, 0) => return Self::for_next(place, text),
            (true, 0) => 0,
            (true, _) => split::for_finished_message(place, text),
            (false, sent) => {
                split::for_open_message(place, text, MAX_CHARACTERS.saturating_sub(sent))
            }
        };
        let fitting = &text[..length];
        // Blank text goes with what follows it.
        if length < text.len() && fitting.trim().is_empty() {
            return Self::none(place);
        }
        Self {
            text: fitting.to_owned(),
            used: length,
            place: after(place, fitting),
        }
    }

    /// What the message that goes on with `text` after one that leaves off at `place` starts with.
    /// If `text` needs no message yet, it is only remembered in the place.
    pub fn for_next(place: &Place, text: &str) -> Self {
        let Some(next) = place.next_message(text) else {
            return Self {
                text: String::new(),
                used: text.len(),
                place: after(place, text),
            };
        };
        let piece = Some(Self::starting(next.opening, text, next.skip));
        piece.filter(Self::has_text).unwrap_or_else(|| {
            // Slack takes no message without text, however many spaces come first.
            Self::starting(String::new(), text, blank_start(text))
        })
    }

    pub fn has_text(&self) -> bool {
        !self.text.trim().is_empty()
    }

    /// Nothing for a message that leaves off at `place`.
    pub fn none(place: &Place) -> Self {
        Self {
            text: String::new(),
            used: 0,
            place: place.clone(),
        }
    }

    /// The start of a message with `opening` and what fits of `text` without its first `skip`
    /// bytes.
    fn starting(opening: String, text: &str, skip: usize) -> Self {
        let added = opening.len();
        let mut message = opening + &text[skip..];
        message.truncate(split::for_new_message(&message, added, MAX_CHARACTERS));
        Self {
            used: skip + message.len() - added,
            place: after(&Place::default(), &message),
            text: message,
        }
    }

    /// The message that starts with this once Slack has it.
    pub fn started(
        &self,
        ts: String,
        started_at: DateTime<Utc>,
        rows: Vec<ShownRow>,
    ) -> OpenMessage {
        OpenMessage {
            ts,
            started_at,
            sent_chars: self.text.chars().count(),
            stopped: false,
            ended: false,
            place: self.place.clone(),
            rows,
        }
    }
}
