// SPDX-License-Identifier: MIT OR Apache-2.0

//! The text of rows: what it says, escaped for Slack and within its limits.

use harnx_core::event::SubAgentProgress;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// In characters, before escaping.
const LINE_LIMIT: usize = 200;
/// In characters.
const TITLE_LIMIT: usize = 256;
/// In characters, after escaping.
const DETAILS_LIMIT: usize = 3_000;
const MILLIS_PER_SECOND: u64 = 1_000;
const SECONDS_PER_MINUTE: u64 = 60;
const MINUTES_PER_HOUR: u64 = 60;
const MORE: &str = "\u{2026}more calls not listed";

/// What Slack would read as Markdown in the details of a row.
const MARKDOWN: &str = r"\`*_~[]{}()#+-=.!|:";

/// The lines of a row, escaped for Slack. They only grow, because Slack appends what a row is sent
/// with.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Details {
    text: String,
    /// A line was left out, so all later ones are.
    full: bool,
}

impl Details {
    pub fn push(&mut self, line: &str) {
        if self.full {
            return;
        }
        let line = escape(line);
        let newline = if self.text.is_empty() { "" } else { "\n" };
        // A line must leave room to say that another one didn't fit.
        let room = DETAILS_LIMIT - MORE.chars().count() - 1;
        let length = self.text.chars().count() + newline.len() + line.chars().count();
        self.full = length > room;
        self.text.push_str(newline);
        self.text.push_str(if self.full { MORE } else { &line });
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

/// The title of a tool's calls. Only the tools that harnx ships have a friendly one.
pub fn title_of(tool: &str) -> &str {
    match tool {
        "attachments_attachment_create" => "Adding an attachment",
        "attachments_attachment_read" => "Reading an attachment",
        "bash_exec" => "Running a command",
        "bash_read_exec_log" => "Reading command output",
        "bash_spawn" => "Running a background command",
        "bash_status" => "Checking a background command",
        "bash_terminate" => "Stopping a background command",
        "bash_wait" => "Waiting on a background command",
        "fetch_fetch_html" | "fetch_fetch_markdown" => "Fetching a URL",
        "fs_edit" | "fs_insert" | "fs_re_replace" => "Editing a file",
        "fs_find" => "Finding files",
        "fs_grep" => "Searching files",
        "fs_ls" => "Listing a directory",
        "fs_read" => "Reading a file",
        "fs_write" => "Writing a file",
        other => other,
    }
}

/// A row's title, which Slack shows as it is, so nothing is escaped. `suffix` is never cut off.
pub fn title_with(text: &str, suffix: &str) -> String {
    let room = TITLE_LIMIT - suffix.len();
    if text.chars().count() <= room {
        return format!("{text}{suffix}");
    }
    let kept: String = text.chars().take(room - 1).collect();
    format!("{kept}\u{2026}{suffix}")
}

/// A call's line from its rendered summary. `None` for a blank one.
pub fn of_summary(summary: &str) -> Option<String> {
    let line = one_line(summary);
    (!line.is_empty()).then_some(line)
}

/// A call's line from its arguments. `None` if it has none.
pub fn of_arguments(tool: &str, arguments: &Value) -> Option<String> {
    let mut arguments = arguments.clone();
    arguments.sort_all_objects();
    let listed = match &arguments {
        Value::Null => String::new(),
        Value::Object(fields) => {
            let fields: Vec<String> = fields
                .iter()
                .map(|(key, value)| format!("{key}: {}", plain(value)))
                .collect();
            fields.join("; ")
        }
        other => plain(other),
    };
    (!listed.is_empty()).then(|| one_line(&format!("{tool}: {listed}")))
}

pub fn of_failure(line: &str) -> String {
    one_line(&format!("Failed: {line}"))
}

/// How a sub-agent ended, for example `done · 1m 5s · 3 tool calls`.
pub fn of_outcome(word: &str, progress: &SubAgentProgress) -> String {
    let mut parts = vec![word.to_owned()];
    let seconds = progress.elapsed_ms / MILLIS_PER_SECOND;
    let minutes = seconds / SECONDS_PER_MINUTE;
    let time = match (
        minutes / MINUTES_PER_HOUR,
        minutes % MINUTES_PER_HOUR,
        seconds % SECONDS_PER_MINUTE,
    ) {
        (0, 0, 0) => None,
        (0, 0, s) => Some(format!("{s}s")),
        (0, m, s) => Some(format!("{m}m {s}s")),
        (h, m, s) => Some(format!("{h}h {m}m {s}s")),
    };
    parts.extend(time);
    let calls = progress.tool_call_count;
    let plural = if calls == 1 { "" } else { "s" };
    parts.push(format!("{calls} tool call{plural}"));
    parts.join(" \u{b7} ")
}

/// A string without its quotes, anything else as JSON.
fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `text` with its runs of whitespace as single spaces, cut to the limit of a line. For lines and
/// for the names that go into a saved record.
pub fn one_line(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut line = words.join(" ");
    if line.chars().count() > LINE_LIMIT {
        line = line.chars().take(LINE_LIMIT - 1).collect();
        line.push('\u{2026}');
    }
    line
}

/// `text` so that Slack shows it as it is in the details of a row.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            _ => {
                if MARKDOWN.contains(character) {
                    escaped.push('\\');
                }
                escaped.push(character);
            }
        }
    }
    escaped
}
