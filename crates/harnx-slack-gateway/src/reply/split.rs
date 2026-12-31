// SPDX-License-Identifier: MIT OR Apache-2.0

//! Dividing a long text among messages.

use super::place::{Fence, Place};
use unicode_segmentation::GraphemeCursor;

/// More combining characters than this in one place are noise, which may be cut anywhere.
const LONGEST_GRAPHEME: usize = 500;

/// A text of which a message takes the first part.
struct Page<'a> {
    text: &'a str,
    /// The code block that is open where `text` starts.
    code: Option<Fence>,
    /// How much of `text`, in bytes, the message has already.
    taken: usize,
    /// The first position where `text` may be cut.
    earliest: usize,
    /// How many characters the message can still take.
    room: usize,
}

/// How many bytes of `text` still go into a message that leaves off at `place` and has room for
/// `room` more characters.
pub fn for_open_message(place: &Place, text: &str, room: usize) -> usize {
    let taken = place.line.len();
    let text = format!("{}{text}", place.line);
    let page = Page {
        code: place.code.clone(),
        taken,
        earliest: end_of_last_grapheme(place, &text),
        room,
        text: &text,
    };
    page.cut() - taken
}

/// How many bytes of `text` go into a message of which nothing should be sent any more: the rest
/// of a grapheme, or nothing.
pub fn for_finished_message(place: &Place, text: &str) -> usize {
    let taken = place.line.len();
    end_of_last_grapheme(place, &format!("{}{text}", place.line)) - taken
}

/// The end of the grapheme that a message left off in. `text` starts with the line at `place`. An
/// endless one ends right there, or each new piece of it would go in beyond the message's limit.
fn end_of_last_grapheme(place: &Place, text: &str) -> usize {
    let taken = place.line.len();
    if place.is_in_endless_grapheme() {
        taken
    } else {
        grapheme_end(text, taken)
    }
}

/// How many bytes of `text`, which starts with `opening` bytes of fence, go into a new message.
/// That is always more than the fence.
pub fn for_new_message(text: &str, opening: usize, room: usize) -> usize {
    let first = text[opening..].chars().next().map_or(0, char::len_utf8);
    let page = Page {
        code: None,
        taken: 0,
        earliest: grapheme_end(text, opening + first),
        room,
        text,
    };
    page.cut()
}

impl Page<'_> {
    /// Where the message ends: after a paragraph, else a line, a space or a character, or at the
    /// end of the text. There is room to close a code block.
    fn cut(&self) -> usize {
        let (mut paragraph, mut other_line) = (None, None);
        let mut code = self.code.clone();
        let (mut start, mut used) = (0, 0);
        let (mut after_blank, mut after_opening) = (false, false);
        for line in self.text.split_inclusive('\n') {
            let is_blank = line.trim().is_empty();
            // A code block that starts at the end of a message would be empty there.
            if start >= self.earliest && !after_opening {
                let kind = if is_blank || after_blank {
                    &mut paragraph
                } else {
                    &mut other_line
                };
                *kind = Some(start);
            }
            let end = start + line.len();
            let used_after = used + self.new_characters(start, end);
            let code_after = Fence::after(code.clone(), line);
            if used_after + closing_length(&code_after) > self.room {
                let is_fence = code.is_some() != code_after.is_some();
                let room = self.room.saturating_sub(used + closing_length(&code));
                return paragraph.or(other_line).unwrap_or_else(|| {
                    if is_fence {
                        self.earliest
                    } else {
                        self.cut_line(start, room)
                    }
                });
            }
            after_opening = code.is_none() && code_after.is_some();
            after_blank = is_blank;
            (start, used, code) = (end, used_after, code_after);
        }
        self.text.len()
    }

    /// The characters between two positions that the message doesn't have yet.
    fn new_characters(&self, start: usize, end: usize) -> usize {
        self.text[start.max(self.taken).min(end)..end]
            .chars()
            .count()
    }

    /// Cut the line at `start`, of which `room` characters fit.
    fn cut_line(&self, start: usize, room: usize) -> usize {
        let new = start.max(self.taken);
        let mut characters = self.text[new..].char_indices();
        let end = characters
            .nth(room)
            .map_or(self.text.len(), |(index, _)| new + index);
        let earliest = self.earliest.max(start);
        self.after_space(start, earliest, end)
            .or_else(|| last_boundary(self.text, end).filter(|cut| *cut > earliest))
            // Otherwise this grapheme is one of the endless ones.
            .unwrap_or_else(|| {
                if is_boundary(self.text, earliest) {
                    earliest
                } else {
                    end.max(earliest)
                }
            })
    }

    /// The last position up to `end` that follows a space, but not one before the line's text.
    fn after_space(&self, start: usize, earliest: usize, end: usize) -> Option<usize> {
        let line = self.text.get(start..end)?;
        let spaces = line.rmatch_indices([' ', '\t']);
        spaces
            .map(|(index, _)| start + index + 1)
            .take_while(|cut| *cut >= earliest)
            .find(|cut| is_boundary(self.text, *cut))
            .filter(|cut| !self.text[start..*cut].trim().is_empty())
    }
}

fn closing_length(code: &Option<Fence>) -> usize {
    code.as_ref().map_or(0, Fence::closing_length)
}

fn is_boundary(text: &str, position: usize) -> bool {
    let mut cursor = GraphemeCursor::new(position, text.len(), true);
    cursor.is_boundary(text, 0).unwrap_or(true)
}

/// The last position up to `position` that isn't inside a grapheme.
fn last_boundary(text: &str, position: usize) -> Option<usize> {
    if is_boundary(text, position) {
        return Some(position);
    }
    let mut cursor = GraphemeCursor::new(position, text.len(), true);
    cursor.prev_boundary(text, 0).unwrap_or_default()
}

/// `position`, or the end of the grapheme it is inside.
fn grapheme_end(text: &str, position: usize) -> usize {
    if is_boundary(text, position) {
        return position;
    }
    let mut cursor = GraphemeCursor::new(position, text.len(), true);
    let end = cursor.next_boundary(text, 0).ok().flatten();
    let mut characters = text[position..].char_indices();
    let latest = characters
        .nth(LONGEST_GRAPHEME)
        .map_or(text.len(), |(index, _)| position + index);
    end.unwrap_or(latest).min(latest)
}

#[cfg(test)]
mod tests;
