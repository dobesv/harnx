//! The list of large tool results a compaction removed, added to the summary
//! the model is given.
//!
//! A summary keeps little of a large result, and a model that cannot tell
//! what it already fetched fetches it again. The list names each archived
//! result and where it sits in the log. It is rebuilt from the archived
//! messages for every request, so the log holds no copy of it, and it only
//! changes when a compaction archives more.

use harnx_core::loop_guard::{read_arguments, HISTORY_TOOL, RESULT_REPEAT_MIN_BYTES};
use harnx_core::message::{Message, MessageContent};
use harnx_core::safety::format_size;
use harnx_core::tool::ToolResult;
use std::collections::HashSet;
use std::fmt::Write as _;

/// At most this many results are listed, the most recent ones.
pub(crate) const LISTED_RESULTS_MAX: usize = 40;

/// The list never grows past this many bytes.
pub(crate) const LIST_MAX_BYTES: usize = 6 * 1024;

/// A call's arguments are cut to this many characters.
const ARGUMENTS_MAX_CHARS: usize = 160;

struct Listed<'a> {
    result: &'a ToolResult,
    entry: Option<usize>,
    bytes: usize,
}

impl Listed<'_> {
    // `history_tool`: the agent can read the result back, so say how.
    fn line(&self, history_tool: bool) -> String {
        let call = &self.result.call;
        let arguments = call.arguments.to_string();
        let shown: String = arguments.chars().take(ARGUMENTS_MAX_CHARS).collect();
        let cut = if shown.len() < arguments.len() {
            "…"
        } else {
            ""
        };
        let found = self.entry.is_some() || call.id.is_some();
        let read = if history_tool && found {
            let arguments = read_arguments(self.entry, call.id.as_deref());
            format!(": read with {arguments}")
        } else {
            String::new()
        };
        format!(
            "- {} {shown}{cut} ({}){read}\n",
            call.name,
            format_size(self.bytes)
        )
    }
}

struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// Size without building the string: the archive can hold megabytes.
pub(crate) fn json_len(value: &serde_json::Value) -> usize {
    let mut count = ByteCount(0);
    match serde_json::to_writer(&mut count, value) {
        Ok(()) => count.0,
        Err(_) => 0,
    }
}

// A result worth listing: large, the tool's own, and not itself a read of
// the log.
fn listable(result: &ToolResult) -> Option<usize> {
    if result.call.name == HISTORY_TOOL || result.output.get("loop_guard").is_some() {
        return None;
    }
    Some(json_len(&result.output)).filter(|bytes| *bytes >= RESULT_REPEAT_MIN_BYTES)
}

fn archived_results(archived: &[Message]) -> Vec<Listed<'_>> {
    // A round compaction kept once is archived again by the next one, under
    // the same call ids.
    let mut seen = HashSet::new();
    let mut listed: Vec<Listed<'_>> = Vec::new();
    for message in archived {
        let MessageContent::ToolCalls(round) = &message.content else {
            continue;
        };
        for result in &round.tool_results {
            if let Some(id) = &result.call.id {
                if !seen.insert(id.as_str()) {
                    continue;
                }
            }
            let Some(bytes) = listable(result) else {
                continue;
            };
            // The same call made again replaces its earlier line.
            listed.retain(|earlier| {
                earlier.result.call.name != result.call.name
                    || earlier.result.call.arguments != result.call.arguments
            });
            listed.push(Listed {
                result,
                entry: message.log_seq,
                bytes,
            });
        }
    }
    listed
}

/// The text to add after the summary, or `None` when no large result was
/// archived. `history_tool` says whether the agent can read one back.
pub(crate) fn earlier_results_note(archived: &[Message], history_tool: bool) -> Option<String> {
    let listed = archived_results(archived);
    if listed.is_empty() {
        return None;
    }
    let total = listed.len();
    let mut lines: Vec<String> = Vec::new();
    let mut used = 0;
    // Newest first while filling the budget, oldest first on the page.
    for item in listed.iter().rev().take(LISTED_RESULTS_MAX) {
        let line = item.line(history_tool);
        if used + line.len() > LIST_MAX_BYTES {
            break;
        }
        used += line.len();
        lines.push(line);
    }
    lines.reverse();
    let mut note = String::from(
        "Large tool results from before this summary, oldest first. The summary holds little \
         of each, and calling the tool again returns the same content, so look here before \
         fetching something again.\n",
    );
    if lines.len() < total {
        let _ = writeln!(
            note,
            "({} older results are not listed.)",
            total - lines.len()
        );
    }
    note.extend(lines);
    if history_tool {
        let _ = write!(
            note,
            "Read with `{HISTORY_TOOL}` and the shown args; add `view=outline` to discover IDs, \
             then `select` + `content_pointer` for blocks. Add `view=result`, `grep`/`context` \
             to search bodies. Follow continuation. Repeated bodies become pointers."
        );
    }
    Some(note)
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_core::message::{MessageContentToolCalls, MessageRole};
    use harnx_core::tool::ToolCall;
    use serde_json::{json, Value};

    fn large(seed: &str) -> Value {
        json!({"content": [{"type": "text", "text": seed.repeat(RESULT_REPEAT_MIN_BYTES)}]})
    }

    fn round(entry: Option<usize>, results: Vec<(&str, &str, Value, Value)>) -> Message {
        let results = results
            .into_iter()
            .map(|(id, tool, arguments, output)| {
                ToolResult::new(
                    ToolCall::new(tool.to_string(), arguments, Some(id.to_string()), None),
                    output,
                )
            })
            .collect();
        let content =
            MessageContent::ToolCalls(MessageContentToolCalls::new(results, String::new(), None));
        let mut message = Message::new(MessageRole::Tool, content);
        message.log_seq = entry;
        message
    }

    fn fetch(id: &str, entry: usize, url: &str) -> Message {
        round(
            Some(entry),
            vec![(id, "fetch", json!({"url": url}), large("f"))],
        )
    }

    #[test]
    fn lists_each_large_result_with_the_arguments_that_read_it_back() {
        let archived = vec![
            fetch("c1", 4, "https://example.test/a"),
            round(None, vec![("c2", "grep", json!({"q": "x"}), large("g"))]),
        ];
        let note = earlier_results_note(&archived, true).unwrap();
        assert!(
            note.contains(
                "- fetch {\"url\":\"https://example.test/a\"} (8.0KB): read with \
                 {\"index_min\":3,\"limit\":2,\"call_id\":\"c1\"}\n"
            ),
            "{note}"
        );
        // A message that never got a log entry is found by its call id.
        assert!(note.contains("read with {\"call_id\":\"c2\"}\n"), "{note}");
        assert!(note.contains(HISTORY_TOOL));
    }

    #[test]
    fn leaves_out_small_results_guard_pointers_and_history_reads() {
        let pointer = json!({"loop_guard": "unchanged", "note": "x".repeat(20_000)});
        let archived = vec![round(
            Some(1),
            vec![
                ("c1", "poll", json!({}), json!({"status": "running"})),
                ("c2", "fetch", json!({"url": "a"}), pointer),
                ("c3", HISTORY_TOOL, json!({"limit": 5}), large("h")),
            ],
        )];
        assert_eq!(earlier_results_note(&archived, true), None);
    }

    #[test]
    fn a_round_archived_twice_and_a_call_made_twice_are_listed_once() {
        let archived = vec![
            fetch("c1", 4, "a"),
            // Kept by one compaction, then archived by the next.
            fetch("c1", 9, "a"),
            // The model fetched it again later.
            fetch("c2", 15, "a"),
        ];
        let note = earlier_results_note(&archived, true).unwrap();
        assert_eq!(note.matches("- fetch ").count(), 1, "{note}");
        assert!(note.contains("\"call_id\":\"c2\""), "{note}");
    }

    #[test]
    fn the_list_is_bounded_and_keeps_the_most_recent() {
        let archived: Vec<Message> = (0..200)
            .map(|i| fetch(&format!("c{i}"), i, &format!("https://example.test/{i}")))
            .collect();
        let note = earlier_results_note(&archived, false).unwrap();
        let listed = note.matches("- fetch ").count();
        assert!(listed <= LISTED_RESULTS_MAX, "{listed}");
        assert!(note.len() <= LIST_MAX_BYTES + 512, "{}", note.len());
        assert!(note.contains(&format!("({} older results are not listed.)", 200 - listed)));
        assert!(note.contains("https://example.test/199\""), "{note}");
        assert!(!note.contains("https://example.test/0\""), "{note}");
        // Without the history tool the note does not send the agent to it,
        // or hand it arguments for a tool it cannot call.
        assert!(!note.contains(HISTORY_TOOL));
        assert!(!note.contains("read with"), "{note}");
    }

    #[test]
    fn long_arguments_are_cut() {
        let script = "x".repeat(1_000);
        let archived = vec![round(
            Some(2),
            vec![("c1", "bash", json!({"script": script}), large("o"))],
        )];
        let note = earlier_results_note(&archived, true).unwrap();
        assert!(note.contains("…"), "{note}");
        assert!(!note.contains(&"x".repeat(ARGUMENTS_MAX_CHARS)), "{note}");
    }
}
