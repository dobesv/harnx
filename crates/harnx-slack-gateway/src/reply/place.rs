// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which code block a Markdown text is in, so that the next message can go on with it.

use serde::{Deserialize, Serialize};
use std::fmt;
use unicode_segmentation::UnicodeSegmentation;

/// A longer line counts as text. So what a message repeats of the last one is always short.
const LONGEST_FENCE_LINE: usize = 200;

/// Stands for the start of a line that is text.
const TEXT: char = 'x';

const SHORTEST_MARKER: usize = 3;

/// How a code block starts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fence {
    /// The backticks or tildes.
    marker: String,
    language: String,
}

impl Fence {
    /// Indentation doesn't matter, because code blocks in lists are indented.
    fn opened_by(line: &str) -> Option<Self> {
        let is_short = is_short(line);
        let line = line.trim();
        let sign = line.chars().next().filter(|sign| "`~".contains(*sign))?;
        let info = line.trim_start_matches(sign);
        let marker = &line[..line.len() - info.len()];
        let is_inline_code = sign == '`' && info.contains('`');
        let is_fence = marker.len() >= SHORTEST_MARKER && !is_inline_code && is_short;
        is_fence.then(|| Self {
            marker: marker.to_owned(),
            language: info
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_owned(),
        })
    }

    fn is_closed_by(&self, line: &str) -> bool {
        let is_short = is_short(line);
        let line = line.trim();
        is_short
            && line.starts_with(&self.marker)
            && line.trim_start_matches(&self.marker[..1]).is_empty()
    }

    /// The code block that is open after `line`, if `open` was before it.
    pub fn after(open: Option<Self>, line: &str) -> Option<Self> {
        match open {
            Some(fence) => (!fence.is_closed_by(line)).then_some(fence),
            None => Self::opened_by(line),
        }
    }

    /// The most characters it takes to close the block.
    pub fn closing_length(&self) -> usize {
        1 + self.marker.len()
    }
}

/// Where the text of a message leaves off.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Place {
    /// The code block that was open before `line`.
    pub code: Option<Fence>,
    /// The last line, unless it has ended. More text may still make it a fence. If it is text
    /// already, only its last grapheme is here, after [`TEXT`].
    pub line: String,
}

impl fmt::Debug for Place {
    /// Leaves out what the message says.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut shown = formatter.debug_struct("Place");
        shown.field("in_code", &self.code.is_some());
        shown.finish_non_exhaustive()
    }
}

/// How the next message goes on with the text.
#[derive(Debug, PartialEq)]
pub struct Continuation {
    /// How many bytes of the text to leave out: blank lines, or a fence that ends a code block
    /// that the last message has closed already.
    pub skip: usize,
    /// What to put before the text to open the code block again.
    pub opening: String,
}

impl Place {
    /// Add text to the message.
    pub fn advance(&mut self, text: &str) {
        let text = std::mem::take(&mut self.line) + text;
        for line in text.split_inclusive('\n') {
            if line.ends_with('\n') {
                self.code = Fence::after(self.code.take(), line);
            } else {
                self.line = shortened(line);
            }
        }
    }

    /// What ends the open code block, or nothing.
    pub fn closing(&self) -> String {
        let Some(fence) = Fence::after(self.code.clone(), &self.line) else {
            return String::new();
        };
        let line_end = if self.line.is_empty() { "" } else { "\n" };
        format!("{line_end}{}", fence.marker)
    }

    /// Whether the last grapheme is so long that it isn't kept, and may be cut anywhere.
    pub fn is_in_endless_grapheme(&self) -> bool {
        self.line == TEXT.to_string()
    }

    /// How another message goes on with `text`. `None` if that needs no message: it has only blank
    /// lines, or the end of a code block that the last message has closed.
    pub fn next_message(&self, text: &str) -> Option<Continuation> {
        let line = self.repeated(text);
        let (skip, opening) = match &self.code {
            Some(fence) => match self.closing_end(fence, text) {
                Some(end) => (end + blank_lines(&text[end..]), String::new()),
                None => {
                    let ends_line = !self.line.is_empty() && text.starts_with('\n');
                    let opening = format!("{}{}\n{line}", fence.marker, fence.language);
                    (usize::from(ends_line), opening)
                }
            },
            None if line.trim().is_empty() && blank_lines(text) > 0 => {
                (blank_lines(text), String::new())
            }
            None => (0, line.to_owned()),
        };
        let has_text = !text[skip..].trim().is_empty();
        has_text.then_some(Continuation { skip, opening })
    }

    /// The start of the unfinished line, if it shows nothing where it is: the start of a fence, or
    /// spaces. It may also have been left over, so that no message has it.
    fn repeated(&self, text: &str) -> &str {
        let line = format!("{}{}", self.line, first_line(text));
        let is_fence = self.code.is_none() && Fence::opened_by(&line).is_some();
        let is_open = !text.starts_with('\n') && is_blank_or_signs(&self.line);
        if is_fence || is_open {
            &self.line
        } else {
            ""
        }
    }

    /// Where the fence ends that closes the code block, if there is no code before it.
    fn closing_end(&self, fence: &Fence, text: &str) -> Option<usize> {
        let first = first_line(text);
        if fence.is_closed_by(&format!("{}{first}", self.line)) {
            return Some(first.len());
        }
        let start = blank_lines(text);
        let line = first_line(&text[start..]);
        (start > 0 && fence.is_closed_by(line)).then_some(start + line.len())
    }
}

fn is_short(line: &str) -> bool {
    line.trim_end_matches('\n').chars().count() <= LONGEST_FENCE_LINE
}

/// Whether the line is short and has nothing but spaces, or the same fence sign over and over.
fn is_blank_or_signs(line: &str) -> bool {
    let signs = line.trim_start();
    let sign = signs.chars().next().filter(|sign| "`~".contains(*sign));
    let rest = sign.map_or(signs, |sign| signs.trim_start_matches(sign));
    rest.is_empty() && is_short(line)
}

/// What [`Place::line`] keeps of an unfinished line.
fn shortened(line: &str) -> String {
    if is_blank_or_signs(line) || Fence::opened_by(line).is_some() {
        return line.to_owned();
    }
    let last = line.graphemes(true).next_back();
    // Without the start of such a long one, what follows still belongs to a grapheme.
    let last = last.filter(|last| is_short(last)).unwrap_or_default();
    format!("{TEXT}{last}")
}

fn first_line(text: &str) -> &str {
    text.split_inclusive('\n').next().unwrap_or_default()
}

/// The length of the blank lines that `text` starts with.
fn blank_lines(text: &str) -> usize {
    let blank = &text[..text.len() - text.trim_start().len()];
    blank.rfind('\n').map_or(0, |end| end + 1)
}

#[cfg(test)]
mod tests;
