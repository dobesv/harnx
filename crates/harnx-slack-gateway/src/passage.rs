// SPDX-License-Identifier: MIT OR Apache-2.0

//! Working out what is still to be sent of the text a model is writing.

mod answer;

use crate::reply::Place;

const REPAIR: &str = "\n\n_(Some of that was incomplete. Here it is in full.)_\n\n";

/// The text of one model call: what was sent of it, and what is still to be sent.
///
/// The text comes live in chunks, any of which may be missed, and then once more in full with
/// the log entry. What was sent can't be taken back. Thoughts are left out where `answer` can
/// tell them from the answer.
#[derive(Debug)]
pub struct Passage {
    sent: String,
    /// The live text so far, with any thoughts.
    streamed: String,
    /// Whether live text is sent.
    live: bool,
}

impl Default for Passage {
    fn default() -> Self {
        Self::resumed(String::new())
    }
}

impl Passage {
    pub fn new() -> Self {
        Self::default()
    }

    /// Continue a passage of which someone else sent `sent`.
    ///
    /// Live text that came in between was missed, so none is sent before the passage settles.
    /// If nothing was sent yet, live text is sent. When some of it was missed, [`Self::settle`]
    /// repairs that.
    pub fn resumed(sent: String) -> Self {
        Self {
            live: sent.is_empty(),
            streamed: String::new(),
            sent,
        }
    }

    /// Take the next chunk of live text. Returns the text to send now, which counts as sent.
    /// Text that may turn out to be a thought is held back.
    pub fn live(&mut self, chunk: &str) -> Option<String> {
        if !self.live {
            return None;
        }
        self.streamed.push_str(chunk);
        let answer = answer::so_far(&self.streamed);
        let new = answer.strip_prefix(self.sent.as_str())?.to_owned();
        self.sent = answer;
        (!new.is_empty()).then_some(new)
    }

    /// Take the full text from the log entry. Returns what is still to be sent, which may be
    /// nothing, and starts the next passage.
    pub fn settle(&mut self, full: &str) -> String {
        let sent = std::mem::take(&mut self.sent);
        self.streamed.clear();
        self.live = true;
        let full = answer::of(full);
        // Another replica may have stopped in the middle of a repair.
        let repaired = sent.rsplit_once(REPAIR).map(|(_, again)| again);
        let rest = full.strip_prefix(sent.as_str());
        if let Some(rest) = rest.or_else(|| full.strip_prefix(repaired?)) {
            rest.to_owned()
        } else if sent.ends_with(&full) {
            // The model call was retried, and the last try streamed all of it.
            String::new()
        } else {
            // What was sent may end in a code block, which the rest isn't part of.
            let mut place = Place::default();
            place.advance(&sent);
            format!("{}{REPAIR}{full}", place.closing())
        }
    }
}

#[cfg(test)]
mod tests;
